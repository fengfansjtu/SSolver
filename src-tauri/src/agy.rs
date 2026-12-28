use crate::capture::CapturedImage;
use crate::cli_process::{
    configure_command, format_cli_missing_error, normalize_proxy_url, resolve_cli_binary,
    run_cli_query, run_streaming_cli, write_temp_screenshots, BlockStream, CliModelInfo, CliRun,
    CliStream, CliTimeouts, LineAction,
};
use crate::cli_prompt::{build_cli_prompt, read_files_section};
use crate::config::{write_private, AppConfig};
use crate::i18n::{self, tr};
use crate::llm::{ConversationTurn, DeltaKind};
use anyhow::{anyhow, Context, Result};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;

const AGY_LABEL: &str = "agy CLI";

fn agy_login_hint() -> &'static str {
    i18n::current().pick(
        "请先在终端运行 `agy login` 完成认证",
        "run `agy login` in a terminal to log in first",
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgyStreamEvent {
    Delta {
        /// Every message and every tool call of a run is a step of its own.
        step: Option<u64>,
        text: String,
    },
    Done(Option<String>),
    Error(String),
}

/// Resolves the `agy` executable path from user config, `PATH`, or `~/.local/bin`, always
/// returning an absolute path when possible so `current_dir` overrides in child spawns still work.
pub fn resolve_agy_binary(configured: &str) -> Option<PathBuf> {
    resolve_cli_binary(configured, "agy")
}

/// Parses `agy models` stdout (cleaning terminal `\r` spinner frames) into `(id, label)` entries.
pub fn parse_agy_models_output(raw: &str) -> Vec<CliModelInfo> {
    let mut out = Vec::new();
    for raw_line in raw.lines() {
        let after_cr = raw_line.rsplit('\r').next().unwrap_or(raw_line).trim();
        if after_cr.is_empty() || after_cr.contains("Fetching available models") {
            continue;
        }
        let mut parts = after_cr.splitn(2, char::is_whitespace);
        let Some(id) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let has_model_chars = id.chars().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.' | '/')
        });
        let looks_like_id = !id.starts_with('-')
            && id
                .chars()
                .any(|c| matches!(c, '-' | '_' | '.' | '/') || c.is_ascii_digit());
        if !has_model_chars || !looks_like_id {
            continue;
        }
        let label = parts
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_string();
        if !out.iter().any(|m: &CliModelInfo| m.id == id) {
            out.push(CliModelInfo {
                id: id.to_string(),
                label,
            });
        }
    }
    out
}

/// Parses one NDJSON line emitted by `agy --output-format stream-json`.
pub fn parse_agy_stream_line(raw_line: &str) -> Option<AgyStreamEvent> {
    let line = raw_line.trim();
    if line.is_empty() || !line.starts_with('{') {
        return None;
    }
    let v: Value = serde_json::from_str(line).ok()?;
    let event = v.get("event").and_then(|e| e.as_str())?;

    match event {
        "step_update" => {
            let su = v.get("step_update")?;
            if su.get("step_type").and_then(|s| s.as_str()) != Some("agent_response") {
                return None;
            }
            let delta = su.get("text_delta").and_then(|d| d.as_str())?;
            if delta.is_empty() {
                None
            } else {
                Some(AgyStreamEvent::Delta {
                    step: su.get("step_index").and_then(Value::as_u64),
                    text: delta.to_string(),
                })
            }
        }
        "result" => {
            let res = v.get("result")?;
            let status = res
                .get("status")
                .and_then(|s| s.as_str())
                .unwrap_or("UNKNOWN");
            if status != "SUCCESS" {
                let err = res
                    .get("error")
                    .and_then(|e| e.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        tr!(
                            "agy CLI 返回状态: {status}",
                            "agy CLI returned status {status}"
                        )
                    });
                Some(AgyStreamEvent::Error(err))
            } else {
                let final_resp = res
                    .get("response")
                    .and_then(|r| r.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                Some(AgyStreamEvent::Done(final_resp))
            }
        }
        _ => None,
    }
}

pub async fn list_agy_models(configured_path: &str, proxy: &str) -> Result<Vec<CliModelInfo>> {
    let bin = resolve_agy_binary(configured_path).ok_or_else(|| {
        anyhow!(tr!(
            "未找到本机 agy CLI（请确认已安装 Antigravity CLI 或填写正确的可执行文件路径）",
            "Local agy CLI not found (make sure the Antigravity CLI is installed, or enter the correct path of the executable)"
        ))
    })?;

    let mut cmd = configure_command(&bin, proxy);
    cmd.arg("models");
    let stdout = run_cli_query(AGY_LABEL, agy_login_hint(), &bin, cmd, None).await?;

    let models = parse_agy_models_output(&stdout);
    if models.is_empty() {
        return Err(anyhow!(tr!(
            "agy models 未返回任何可用模型，请确认已完成 `agy login` 认证",
            "agy models did not return any models; make sure you have logged in with `agy login`"
        )));
    }

    Ok(models)
}

pub async fn test_agy_connection(cfg: &AppConfig) -> Result<String> {
    let bin = resolve_agy_binary(&cfg.agy_cli_path).ok_or_else(|| {
        anyhow!(tr!(
            "未找到本机 agy CLI（当前路径配置：{}）",
            "Local agy CLI not found (configured path: {})",
            cfg.agy_cli_path
        ))
    })?;
    let models = list_agy_models(&cfg.agy_cli_path, &cfg.agy_proxy).await?;
    let selected = cfg.agy_model.trim();
    if !selected.is_empty() && !models.iter().any(|m| m.id == selected) {
        return Err(anyhow!(tr!(
            "本机 agy CLI 可用 ({})，但未找到所选模型「{selected}」，请点击「刷新列表」重新选择",
            "The local agy CLI works ({}), but it does not have the selected model \"{selected}\". Click \"Refresh\" and choose another one",
            bin.display()
        )));
    }
    let proxy_note = normalize_proxy_url(&cfg.agy_proxy)
        .map(|p| tr!("，代理: {p}", ", proxy: {p}"))
        .unwrap_or_default();
    Ok(tr!(
        "本机 agy CLI 可用 ({})，已获取 {} 个模型{proxy_note}",
        "The local agy CLI works ({}), models found: {}{proxy_note}",
        bin.display(),
        models.len()
    ))
}

pub fn build_agy_prompt(
    cfg: &AppConfig,
    image_paths: &[PathBuf],
    prior_turns: &[ConversationTurn],
    user_text: Option<&str>,
) -> Result<String> {
    build_cli_prompt(cfg, image_paths, prior_turns, user_text, |paths| {
        read_files_section(cfg.ui_lang(), "read_file", paths)
    })
}

#[derive(Default)]
struct AgyStreamState {
    content: BlockStream,
    step: Option<u64>,
}

impl CliStream for AgyStreamState {
    fn handle_line(
        &mut self,
        line: &str,
        on_delta: &mut impl FnMut(DeltaKind, String),
    ) -> LineAction {
        match parse_agy_stream_line(line) {
            Some(AgyStreamEvent::Delta { step, text }) => {
                if step != self.step {
                    self.step = step;
                    self.content.start_block();
                }
                on_delta(DeltaKind::Content, self.content.push(&text));
                LineAction::Continue
            }
            Some(AgyStreamEvent::Done(fallback)) => {
                if let Some(text) = fallback.filter(|_| !self.answered()) {
                    on_delta(DeltaKind::Content, self.content.push(&text));
                }
                LineAction::Done
            }
            Some(AgyStreamEvent::Error(err)) => LineAction::Error(err),
            None => LineAction::Continue,
        }
    }

    fn answered(&self) -> bool {
        self.content.started()
    }
}

/// Settings for one run, taking precedence over the user's own. Screenshots are untrusted input, and
/// a user who works with agy may have it approve every tool, so without these a page that tells the
/// model to run a command could get its way. What is left is reading files, and outside the
/// workspace (and the system's temp directory) not even that: agy refuses whatever it would have to
/// ask for. Neither `--sandbox` nor `toolPermission: strict` will do: the first leaves the approvals
/// as they are, the second refuses to read the screenshots as well. Sub-agents get the same rules.
/// The one tool without a permission is web search, which only tells Google what it looks for.
fn restricted_settings() -> Value {
    serde_json::json!({
        "toolPermission": "request-review",
        // The default "auto" mode reads files anywhere without asking.
        "agentMode": "",
        "allowNonWorkspaceAccess": false,
        // Deny rules win over the allow rules the user has saved. Those stay in force unless they
        // are replaced; the ones shared with the Antigravity app always do.
        "permissions": {
            "allow": [],
            "deny": ["command(*)", "write_file(*)", "mcp(*)", "read_url(*)", "execute_url(*)"]
        }
    })
}

#[allow(clippy::too_many_arguments)]
pub async fn stream_solve_agy(
    cfg: &AppConfig,
    screenshots: &[CapturedImage],
    prior_turns: &[ConversationTurn],
    user_text: Option<&str>,
    request_id: u64,
    active_counter: &AtomicU64,
    timeouts: CliTimeouts,
    on_delta: impl FnMut(DeltaKind, String),
) -> Result<()> {
    let bin = resolve_agy_binary(&cfg.agy_cli_path)
        .ok_or_else(|| format_cli_missing_error(AGY_LABEL, &cfg.agy_cli_path))?;

    let (tmp_dir, image_paths) = write_temp_screenshots("agy", screenshots)?;
    let prompt = build_agy_prompt(cfg, &image_paths, prior_turns, user_text)?;
    let settings = tmp_dir.path().join("agy_settings.json");
    write_private(&settings, restricted_settings().to_string().as_bytes()).with_context(|| {
        tr!(
            "写入 agy 临时设置失败",
            "Could not write the temporary agy settings"
        )
    })?;

    let mut cmd = configure_command(&bin, &cfg.agy_proxy);
    cmd.current_dir(tmp_dir.path())
        .arg("--settings")
        .arg(&settings)
        .arg("--add-dir")
        .arg(tmp_dir.path())
        .args([
            // A shared server would keep its own settings, and go on after this process is killed.
            "--no-server",
            "--output-format",
            "stream-json",
            "--disable-slash-commands",
            // agy's own limit; ours stops it at the same time if it does not.
            "--print-timeout",
            &format!("{}s", timeouts.total.as_secs()),
        ]);

    let model = cfg.agy_model.trim();
    if !model.is_empty() {
        cmd.args(["--model", model]);
    }

    let run = CliRun {
        label: AGY_LABEL,
        login_hint: agy_login_hint(),
        bin: &bin,
        cmd,
        // Not an argument: other users can read those, their length is limited, and Windows does
        // not allow line breaks in the arguments of a `.cmd` launcher.
        stdin: Some(prompt),
        request_id,
        active_counter,
        timeouts,
    };
    run_streaming_cli(run, AgyStreamState::default(), on_delta).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_agy_models_output_strips_spinner_and_parses_ids() {
        let raw = "\r⠋ Fetching available models...\r⠙ Fetching available models...\rgemini-4-neon-high             Gemini 4 Neon (High)\n\
                   gemini-4-hydrogen-medium       Gemini 4 Hydrogen (Medium)\n\
                   claude-sonnet-5-5-high         Claude Sonnet 5.5 (High)\n";
        let models = parse_agy_models_output(raw);
        assert_eq!(models.len(), 3);
        assert_eq!(models[0].id, "gemini-4-neon-high");
        assert_eq!(models[0].label, "Gemini 4 Neon (High)");
        assert_eq!(models[1].id, "gemini-4-hydrogen-medium");
        assert_eq!(models[2].id, "claude-sonnet-5-5-high");
    }

    #[test]
    fn a_message_after_a_tool_call_starts_a_new_paragraph() {
        // As recorded from agy 1.6.4, less the fields that are not used.
        let lines = [
            r#"{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"我先读取"}}"#,
            r#"{"event":"step_update","step_update":{"step_index":1,"state":"DONE","step_type":"agent_response","text_delta":"题目\n"}}"#,
            r#"{"event":"step_update","step_update":{"step_index":2,"state":"DONE","step_type":"tool","tool_name":"read_file"}}"#,
            r###"{"event":"step_update","step_update":{"step_index":3,"state":"ACTIVE","step_type":"agent_response","text_delta":"## 1"}}"###,
            r#"{"event":"step_update","step_update":{"step_index":3,"state":"DONE","step_type":"agent_response","text_delta":". 答案"}}"#,
        ];
        let mut state = AgyStreamState::default();
        let mut out = String::new();
        for line in lines {
            state.handle_line(line, &mut |_, text| out.push_str(&text));
        }
        assert_eq!(out, "我先读取题目\n\n## 1. 答案");
    }

    #[test]
    fn parse_agy_stream_line_parses_deltas_and_results() {
        let init = r#"{"event":"init","conversation_id":"abc","init":{"cwd":"/tmp"}}"#;
        assert_eq!(parse_agy_stream_line(init), None);

        let tool_step = r#"{"event":"step_update","step_update":{"step_index":2,"state":"DONE","step_type":"tool","tool_name":"read_file"}}"#;
        assert_eq!(parse_agy_stream_line(tool_step), None);

        let delta = r#"{"event":"step_update","step_update":{"step_index":3,"state":"ACTIVE","step_type":"agent_response","text_delta":"答案：C"}}"#;
        assert_eq!(
            parse_agy_stream_line(delta),
            Some(AgyStreamEvent::Delta {
                step: Some(3),
                text: "答案：C".into()
            })
        );

        let ok_res = r#"{"event":"result","result":{"status":"SUCCESS","response":"答案：C\n"}}"#;
        assert_eq!(
            parse_agy_stream_line(ok_res),
            Some(AgyStreamEvent::Done(Some("答案：C\n".into())))
        );

        let err_res = r#"{"event":"result","result":{"status":"ERROR","error":"quota exceeded"}}"#;
        assert_eq!(
            parse_agy_stream_line(err_res),
            Some(AgyStreamEvent::Error("quota exceeded".into()))
        );
    }

    #[test]
    fn parse_agy_models_output_rejects_prose_error_messages() {
        let prose = "Please login first\nError: authentication required\n\n";
        assert!(parse_agy_models_output(prose).is_empty());
    }

    #[cfg(unix)]
    mod mock_cli_tests {
        use super::*;
        use std::time::Duration;

        use crate::cli_process::mock::{make_mock_script, sample_shots, timeouts};

        async fn run_agy(name: &str, body: &str, idle: Duration) -> (Result<()>, String) {
            let (_dir, script) = make_mock_script(name, body);
            let cfg = AppConfig {
                agy_cli_path: script.to_string_lossy().to_string(),
                ..AppConfig::default()
            };
            let mut out = String::new();
            let res = stream_solve_agy(
                &cfg,
                &sample_shots(),
                &[],
                None,
                1,
                &AtomicU64::new(1),
                timeouts(idle),
                |_, d| out.push_str(&d),
            )
            .await;
            (res, out)
        }

        const IDLE: Duration = Duration::from_secs(5);

        #[tokio::test]
        async fn stream_solve_agy_succeeds_with_valid_output() {
            let (res, out) = run_agy(
                "ok",
                r#"echo '{"event":"step_update","step_update":{"step_type":"agent_response","text_delta":"int main() {}"}}'
echo '{"event":"result","result":{"status":"SUCCESS","response":"int main() {}"}}'"#,
                IDLE,
            )
            .await;
            res.expect("valid agy run should succeed");
            assert_eq!(out, "int main() {}");
        }

        #[tokio::test]
        async fn stream_solve_agy_errors_on_empty_output() {
            let (res, _) = run_agy("empty", "exit 0", IDLE).await;
            assert!(res.unwrap_err().to_string().contains("未返回任何内容"));
        }

        #[tokio::test]
        async fn stream_solve_agy_errors_on_truncated_delta_without_result() {
            let (res, out) = run_agy(
                "truncated",
                r#"echo '{"event":"step_update","step_update":{"step_type":"agent_response","text_delta":"int main() {"}}'
exit 0"#,
                IDLE,
            )
            .await;
            assert_eq!(out, "int main() {");
            assert!(res.unwrap_err().to_string().contains("中断"));
        }

        #[tokio::test]
        async fn stream_solve_agy_errors_on_success_with_empty_answer() {
            let (res, _) = run_agy(
                "empty_success",
                r#"echo '{"event":"result","result":{"status":"SUCCESS","response":""}}'"#,
                IDLE,
            )
            .await;
            assert!(res.unwrap_err().to_string().contains("没有给出最终答案"));
        }

        #[tokio::test]
        async fn stream_solve_agy_reports_a_missing_login() {
            let (res, _) = run_agy("login", "echo 'Not logged in' >&2\nexit 1", IDLE).await;
            assert!(res.unwrap_err().to_string().contains("agy login"));
        }

        #[tokio::test]
        async fn output_in_another_encoding_hides_neither_answer_nor_error() {
            let (res, out) = run_agy(
                "gbk_stdout",
                r#"printf '\xb2\xbb\xca\xc7\n'
echo '{"event":"result","result":{"status":"SUCCESS","response":"答案"}}'"#,
                IDLE,
            )
            .await;
            res.unwrap();
            assert_eq!(out, "答案");

            let (res, _) = run_agy(
                "gbk_stderr",
                r#"printf 'quota \xb2\xbb\xca\xc7\n' >&2
exit 1"#,
                IDLE,
            )
            .await;
            assert!(res.unwrap_err().to_string().contains("quota"));
        }

        #[tokio::test]
        async fn plenty_of_stderr_neither_blocks_nor_fails_the_cli() {
            // More than is kept and than fits into the pipe.
            let (res, out) = run_agy(
                "noisy",
                r#"set -e
head -c 300000 /dev/zero | tr '\0' x >&2
echo '{"event":"result","result":{"status":"SUCCESS","response":"答案"}}'"#,
                IDLE,
            )
            .await;
            res.unwrap();
            assert_eq!(out, "答案");
        }

        #[tokio::test]
        async fn output_after_the_answer_does_not_keep_the_cli_from_exiting() {
            // Prints more than fits into the pipe, then leaves a mark next to the script.
            let (dir, script) = make_mock_script(
                "chatty",
                r#"echo '{"event":"result","result":{"status":"SUCCESS","response":"答案"}}'
head -c 300000 /dev/zero && touch "$(dirname "$0")/finished""#,
            );
            let cfg = AppConfig {
                agy_cli_path: script.to_string_lossy().to_string(),
                ..AppConfig::default()
            };
            stream_solve_agy(
                &cfg,
                &sample_shots(),
                &[],
                None,
                1,
                &AtomicU64::new(1),
                timeouts(IDLE),
                |_, _| {},
            )
            .await
            .unwrap();
            assert!(dir.0.join("finished").exists());
        }

        #[tokio::test]
        async fn stream_solve_agy_times_out_when_cli_hangs() {
            let (res, _) = run_agy("hang", "sleep 5", Duration::from_millis(200)).await;
            assert!(res.unwrap_err().to_string().contains("无响应"));
        }

        #[tokio::test]
        async fn agy_gets_the_configured_time_limit() {
            let echo_args = r#"printf '{"event":"result","result":{"status":"SUCCESS","response":"%s"}}\n' "${*: -4}""#;
            let (res, out) = run_agy("args", echo_args, IDLE).await;
            res.unwrap();
            assert!(out.starts_with("--print-timeout 20s --model"), "{out}");
        }

        #[tokio::test]
        async fn agy_gets_the_prompt_on_stdin_and_may_only_read() {
            // Reports whether the prompt is among the arguments / on stdin, then the settings file.
            let body = r#"case "$*" in *截图*) in_args=yes;; *) in_args=no;; esac
case "$(cat)" in *screen_1.jpg*) in_stdin=yes;; *) in_stdin=no;; esac
while [ "$1" != --settings ]; do shift; done
settings=$(sed 's/"/\\"/g' "$2")
echo "{\"event\":\"result\",\"result\":{\"status\":\"SUCCESS\",\"response\":\"$in_args $in_stdin $settings\"}}""#;
            let (res, out) = run_agy("stdin", body, IDLE).await;
            res.unwrap();
            let settings = out.strip_prefix("no yes ").expect(&out);
            let settings: Value = serde_json::from_str(settings).unwrap();
            assert_eq!(settings["toolPermission"], "request-review");
            assert_eq!(settings["allowNonWorkspaceAccess"], false);
            assert_eq!(settings["permissions"]["allow"], serde_json::json!([]));
            let denied = settings["permissions"]["deny"].as_array().unwrap();
            for rule in ["command(*)", "write_file(*)", "mcp(*)"] {
                assert!(denied.iter().any(|d| d == rule), "{rule}");
            }
        }

        /// Uses the installed agy and its quota: `cargo test real_agy -- --ignored --nocapture`
        /// with `SSOLVER_TEST_IMAGE` set to a JPEG of a question and `SSOLVER_TEST_ANSWER` to what
        /// the answer has to contain.
        #[tokio::test]
        #[ignore]
        async fn real_agy_reads_a_screenshot_with_restricted_settings() {
            use base64::Engine;
            let image = std::fs::read(std::env::var("SSOLVER_TEST_IMAGE").unwrap()).unwrap();
            let encoded = base64::engine::general_purpose::STANDARD.encode(image);
            let mut shot = CapturedImage::for_test("real");
            shot.data_url = format!("data:image/jpeg;base64,{encoded}");
            let mut out = String::new();
            stream_solve_agy(
                &AppConfig::default(),
                &[shot],
                &[],
                None,
                1,
                &AtomicU64::new(1),
                CliTimeouts::from_config(&AppConfig::default()),
                |_, d| out.push_str(&d),
            )
            .await
            .unwrap();
            println!("{out}");
            assert!(out.contains(&std::env::var("SSOLVER_TEST_ANSWER").unwrap()));
        }

        #[tokio::test]
        async fn finished_agy_answer_is_not_held_back_by_an_open_pipe() {
            for (name, linger) in [("linger_self", "sleep 30"), ("linger_child", "sleep 30 &")] {
                let body = format!(
                    r#"echo '{{"event":"result","result":{{"status":"SUCCESS","response":"答案"}}}}'
{linger}"#
                );
                let started = std::time::Instant::now();
                let (res, out) = run_agy(name, &body, Duration::from_secs(10)).await;
                res.expect("the finished answer should be kept");
                assert_eq!(out, "答案");
                assert!(started.elapsed() < Duration::from_secs(8), "{name}");
            }
        }

        #[tokio::test]
        async fn list_agy_models_rejects_non_zero_exit_and_empty_list() {
            let (_dir1, bad_script) =
                make_mock_script("bad_models", "echo 'Please login first'\nexit 1");
            assert!(list_agy_models(&bad_script.to_string_lossy(), "")
                .await
                .is_err());

            let (_dir2, empty_script) = make_mock_script("empty_models", "exit 0");
            assert!(list_agy_models(&empty_script.to_string_lossy(), "")
                .await
                .is_err());
        }

        #[test]
        fn resolve_agy_binary_returns_absolute_path_for_relative_script() {
            let (_dir, script) = make_mock_script("rel", "exit 0");
            let parent = script.parent().unwrap();
            let file_name = script.file_name().unwrap().to_string_lossy();
            let prev_cwd = std::env::current_dir().unwrap();
            std::env::set_current_dir(parent).unwrap();
            let resolved = resolve_agy_binary(&format!("./{file_name}"));
            std::env::set_current_dir(prev_cwd).unwrap();
            let abs = resolved.expect("relative binary should resolve");
            assert!(abs.is_absolute());
        }
    }

    #[test]
    fn build_agy_prompt_for_text_only_question() {
        let cfg = AppConfig::default();
        let prompt = build_agy_prompt(&cfg, &[], &[], Some("求最长递增子序列长度")).unwrap();
        assert!(prompt.contains("禁止调用任何工具"));
        assert!(prompt.contains("【题目内容】"));
        assert!(prompt.contains("求最长递增子序列长度"));
    }

    #[test]
    fn build_agy_prompt_for_followup_with_screenshots_and_history() {
        let cfg = AppConfig::default();
        let paths = vec![PathBuf::from("screen_1.jpg")];
        let history = vec![ConversationTurn {
            user_text: None,
            answer: "使用动态规划求解。".into(),
            reasoning: String::new(),
        }];
        let prompt = build_agy_prompt(
            &cfg,
            &paths,
            &history,
            Some("时间复杂度能降到 O(n log n) 吗？"),
        )
        .unwrap();
        assert!(prompt.contains("screen_1.jpg"));
        assert!(prompt.contains("【已有对话上下文】"));
        assert!(prompt.contains("使用动态规划求解。"));
        assert!(prompt.contains("【用户最新追问】"));
        assert!(prompt.contains("时间复杂度能降到 O(n log n) 吗？"));
    }
}
