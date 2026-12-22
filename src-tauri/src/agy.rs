use crate::capture::CapturedImage;
use crate::cli_process::{
    configure_command, format_cli_missing_error, friendly_cli_error, normalize_proxy_url,
    resolve_cli_binary, run_streaming_cli, write_temp_screenshots, CliRun, CliStream, CliTimeouts,
    LineAction,
};
use crate::cli_prompt::{build_cli_prompt, read_files_section};
use crate::config::AppConfig;
use crate::llm::{ConversationTurn, DeltaKind};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

const AGY_LABEL: &str = "agy CLI";
const AGY_LOGIN_HINT: &str = "请先在终端运行 `agy login` 完成认证";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgyModelInfo {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgyStreamEvent {
    Delta(String),
    Done(Option<String>),
    Error(String),
}

/// Resolves the `agy` executable path from user config, `PATH`, or `~/.local/bin`, always
/// returning an absolute path when possible so `current_dir` overrides in child spawns still work.
pub fn resolve_agy_binary(configured: &str) -> Option<PathBuf> {
    resolve_cli_binary(configured, "agy")
}

/// Parses `agy models` stdout (cleaning terminal `\r` spinner frames) into `(id, label)` entries.
pub fn parse_agy_models_output(raw: &str) -> Vec<AgyModelInfo> {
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
        if !out.iter().any(|m: &AgyModelInfo| m.id == id) {
            out.push(AgyModelInfo {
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
                Some(AgyStreamEvent::Delta(delta.to_string()))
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
                    .unwrap_or_else(|| format!("agy CLI 返回状态: {status}"));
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

pub async fn list_agy_models(configured_path: &str, proxy: &str) -> Result<Vec<AgyModelInfo>> {
    let bin = resolve_agy_binary(configured_path).ok_or_else(|| {
        anyhow!("未找到本机 agy CLI（请确认已安装 Antigravity CLI 或填写正确的可执行文件路径）")
    })?;

    let mut cmd = configure_command(&bin, proxy);
    cmd.arg("models")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let output = tokio::time::timeout(Duration::from_secs(20), cmd.output())
        .await
        .map_err(|_| anyhow!("执行 agy models 超时"))?
        .with_context(|| format!("启动 agy CLI 失败: {}", bin.display()))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    if !output.status.success() {
        let combined = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        return Err(friendly_cli_error(
            AGY_LABEL,
            AGY_LOGIN_HINT,
            combined,
            output.status.code(),
        ));
    }

    let models = parse_agy_models_output(&stdout);
    if models.is_empty() {
        return Err(anyhow!(
            "agy models 未返回任何可用模型，请确认已完成 `agy login` 认证"
        ));
    }

    Ok(models)
}

pub async fn test_agy_connection(cfg: &AppConfig) -> Result<String> {
    let bin = resolve_agy_binary(&cfg.agy_cli_path)
        .ok_or_else(|| anyhow!("未找到本机 agy CLI（当前路径配置：{}）", cfg.agy_cli_path))?;
    let models = list_agy_models(&cfg.agy_cli_path, &cfg.agy_proxy).await?;
    let selected = cfg.agy_model.trim();
    if !selected.is_empty() && !models.iter().any(|m| m.id == selected) {
        return Err(anyhow!(
            "本机 agy CLI 可用 ({})，但未找到所选模型「{selected}」，请点击「刷新列表」重新选择",
            bin.display()
        ));
    }
    let proxy_note = normalize_proxy_url(&cfg.agy_proxy)
        .map(|p| format!("，代理: {p}"))
        .unwrap_or_default();
    Ok(format!(
        "本机 agy CLI 可用 ({})，已获取 {} 个模型{proxy_note}",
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
        read_files_section("read_file", paths)
    })
}

#[derive(Default)]
struct AgyStreamState {
    answered: bool,
}

impl CliStream for AgyStreamState {
    fn handle_line(
        &mut self,
        line: &str,
        on_delta: &mut impl FnMut(DeltaKind, String),
    ) -> LineAction {
        match parse_agy_stream_line(line) {
            Some(AgyStreamEvent::Delta(delta)) => {
                self.answered = true;
                on_delta(DeltaKind::Content, delta);
                LineAction::Continue
            }
            Some(AgyStreamEvent::Done(fallback)) => {
                if let Some(text) = fallback.filter(|_| !self.answered) {
                    self.answered = true;
                    on_delta(DeltaKind::Content, text);
                }
                LineAction::Done
            }
            Some(AgyStreamEvent::Error(err)) => LineAction::Error(err),
            None => LineAction::Continue,
        }
    }

    fn answered(&self) -> bool {
        self.answered
    }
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

    let mut cmd = configure_command(&bin, &cfg.agy_proxy);
    cmd.current_dir(tmp_dir.path())
        .args(["-p", &prompt, "--add-dir"])
        .arg(tmp_dir.path())
        .args([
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
        login_hint: AGY_LOGIN_HINT,
        bin: &bin,
        cmd,
        stdin: None,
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
    fn parse_agy_stream_line_parses_deltas_and_results() {
        let init = r#"{"event":"init","conversation_id":"abc","init":{"cwd":"/tmp"}}"#;
        assert_eq!(parse_agy_stream_line(init), None);

        let tool_step = r#"{"event":"step_update","step_update":{"step_index":2,"state":"DONE","step_type":"tool","tool_name":"read_file"}}"#;
        assert_eq!(parse_agy_stream_line(tool_step), None);

        let delta = r#"{"event":"step_update","step_update":{"step_index":3,"state":"ACTIVE","step_type":"agent_response","text_delta":"答案：C"}}"#;
        assert_eq!(
            parse_agy_stream_line(delta),
            Some(AgyStreamEvent::Delta("答案：C".into()))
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
