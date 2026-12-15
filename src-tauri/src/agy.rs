use crate::capture::CapturedImage;
use crate::config::AppConfig;
use crate::llm::{build_system_prompt, ConversationTurn, DeltaKind};
use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;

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

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Resolves the `agy` executable path from user config, `PATH`, or `~/.local/bin`.
pub fn resolve_agy_binary(configured: &str) -> Option<PathBuf> {
    let raw = configured.trim();
    let candidate = if raw.is_empty() { "agy" } else { raw };

    let direct = Path::new(candidate);
    if candidate.contains('/') || candidate.contains('\\') {
        if direct.is_file() {
            return Some(direct.to_path_buf());
        }
        #[cfg(target_os = "windows")]
        if direct.extension().is_none() {
            for ext in ["exe", "cmd", "bat"] {
                let with_ext = direct.with_extension(ext);
                if with_ext.is_file() {
                    return Some(with_ext);
                }
            }
        }
        return None;
    }

    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let p = dir.join(candidate);
            if p.is_file() {
                return Some(p);
            }
            #[cfg(target_os = "windows")]
            if Path::new(candidate).extension().is_none() {
                for ext in ["exe", "cmd", "bat"] {
                    let pe = dir.join(format!("{candidate}.{ext}"));
                    if pe.is_file() {
                        return Some(pe);
                    }
                }
            }
        }
    }

    #[cfg(unix)]
    if let Some(home) = dirs::home_dir() {
        let fallback = home.join(".local").join("bin").join(candidate);
        if fallback.is_file() {
            return Some(fallback);
        }
    }

    None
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
        let is_valid_id = id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.');
        if !is_valid_id {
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

/// Decodes a `data:image/...;base64,...` URL into raw bytes.
pub fn decode_data_url(data_url: &str) -> Result<Vec<u8>> {
    let b64 = match data_url.split_once(";base64,") {
        Some((_, payload)) => payload,
        None => data_url,
    };
    BASE64
        .decode(b64.trim())
        .context("Failed to decode screenshot base64 payload")
}

/// Normalizes an optional proxy setting (e.g. `127.0.0.1:7897` -> `http://127.0.0.1:7897`).
pub fn normalize_proxy_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("://") {
        Some(trimmed.to_string())
    } else {
        Some(format!("http://{trimmed}"))
    }
}

fn merged_no_proxy(existing: Option<&str>) -> String {
    let mut items: Vec<String> = existing
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    for host in ["localhost", "127.0.0.1", "::1"] {
        if !items
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(host))
        {
            items.push(host.to_string());
        }
    }
    items.join(",")
}

fn configure_command(bin: &Path, proxy: &str) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(bin);
    if let Some(proxy_url) = normalize_proxy_url(proxy) {
        for key in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            cmd.env(key, &proxy_url);
        }
        let existing_no_proxy = std::env::var("NO_PROXY")
            .ok()
            .or_else(|| std::env::var("no_proxy").ok());
        let no_proxy = merged_no_proxy(existing_no_proxy.as_deref());
        cmd.env("NO_PROXY", &no_proxy).env("no_proxy", &no_proxy);
    }
    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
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
    let models = parse_agy_models_output(&stdout);

    if !output.status.success() && models.is_empty() {
        let msg = stderr.trim();
        if msg.to_lowercase().contains("authentication") || msg.to_lowercase().contains("login") {
            return Err(anyhow!(
                "本机 agy CLI 尚未登录，请先在终端运行 `agy login` 完成认证"
            ));
        }
        return Err(anyhow!(
            "agy models 执行失败 (exit {:?}): {}",
            output.status.code(),
            msg.chars().take(240).collect::<String>()
        ));
    }

    Ok(models)
}

pub async fn test_agy_connection(cfg: &AppConfig) -> Result<String> {
    let bin = resolve_agy_binary(&cfg.agy_cli_path)
        .ok_or_else(|| anyhow!("未找到本机 agy CLI（当前路径配置：{}）", cfg.agy_cli_path))?;
    let models = list_agy_models(&cfg.agy_cli_path, &cfg.agy_proxy).await?;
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
    let clean_text = user_text.map(str::trim).filter(|s| !s.is_empty());
    if image_paths.is_empty() && prior_turns.is_empty() && clean_text.is_none() {
        return Err(anyhow!("没有可用的题目截图或文字内容"));
    }

    let system_prompt = build_system_prompt(&cfg.language, &cfg.extra_instruction);
    let mut sections = vec![system_prompt];

    if !image_paths.is_empty() {
        let paths_list = image_paths
            .iter()
            .enumerate()
            .map(|(i, p)| format!("{}. {}", i + 1, p.display()))
            .collect::<Vec<_>>()
            .join("\n");
        let multi_note = if image_paths.len() > 1 {
            format!(
                "以下共 {} 张按顺序截取的屏幕图片属于同一道题目的连续分段，请务必全部读取后综合识别。\n",
                image_paths.len()
            )
        } else {
            String::new()
        };
        sections.push(format!(
            "{multi_note}请立刻使用 read_file 工具依次读取以下全部屏幕截图文件，禁止修改任何文件或执行任何 shell 命令，读取完成后按格式输出中文 Markdown 解答：\n{paths_list}"
        ));
    } else {
        sections.push(
            "本次没有截图文件，禁止调用任何工具、禁止读取文件或执行 shell 命令，请直接依据下方文字内容作答："
                .to_string(),
        );
    }

    if !prior_turns.is_empty() {
        let mut history_lines = Vec::new();
        for (idx, turn) in prior_turns.iter().enumerate() {
            let question = turn
                .user_text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("[题目截图]");
            history_lines.push(format!("第 {} 轮用户：{question}", idx + 1));
            if !turn.answer.trim().is_empty() {
                history_lines.push(format!(
                    "第 {} 轮助手解答：\n{}",
                    idx + 1,
                    turn.answer.trim()
                ));
            }
        }
        sections.push(format!(
            "【已有对话上下文】\n{}",
            history_lines.join("\n\n")
        ));
    }

    if let Some(text) = clean_text {
        if !prior_turns.is_empty() {
            sections.push(format!(
                "【用户最新追问】\n{text}\n\n请基于以上原题（含截图与已有对话上下文）继续回答用户追问，直接输出简洁的中文 Markdown（若涉及参考代码且用户未指定其他语言，请默认使用 {}）。",
                cfg.language
            ));
        } else {
            sections.push(format!(
                "【题目内容】\n{text}\n\n请直接按上述格式输出中文 Markdown 解答（若为编程题，请使用 {} 给出完整参考代码）。",
                cfg.language
            ));
        }
    }

    Ok(sections.join("\n\n"))
}

pub async fn stream_solve_agy<F>(
    cfg: &AppConfig,
    screenshots: &[CapturedImage],
    prior_turns: &[ConversationTurn],
    user_text: Option<&str>,
    request_id: u64,
    active_counter: &Arc<AtomicU64>,
    mut on_delta: F,
) -> Result<()>
where
    F: FnMut(DeltaKind, String),
{
    let bin = resolve_agy_binary(&cfg.agy_cli_path).ok_or_else(|| {
        anyhow!(
            "未找到本机 agy CLI（当前路径配置：{}），请先安装或在设置中指定路径",
            cfg.agy_cli_path
        )
    })?;

    let tmp_dir =
        std::env::temp_dir().join(format!("ssovler_agy_{}_{}", std::process::id(), request_id));
    std::fs::create_dir_all(&tmp_dir)
        .with_context(|| format!("创建临时截图目录失败: {}", tmp_dir.display()))?;
    let _guard = TempDirGuard(tmp_dir.clone());

    let mut image_paths = Vec::with_capacity(screenshots.len());
    for (idx, shot) in screenshots.iter().enumerate() {
        let bytes = decode_data_url(&shot.data_url)?;
        let img_path = tmp_dir.join(format!("screen_{}.jpg", idx + 1));
        std::fs::write(&img_path, &bytes)
            .with_context(|| format!("写入临时截图失败: {}", img_path.display()))?;
        image_paths.push(img_path);
    }

    let prompt = build_agy_prompt(cfg, &image_paths, prior_turns, user_text)?;

    let tmp_dir_str = tmp_dir.to_string_lossy().to_string();
    let mut cmd = configure_command(&bin, &cfg.agy_proxy);
    cmd.current_dir(&tmp_dir).args([
        "-p",
        &prompt,
        "--add-dir",
        &tmp_dir_str,
        "--output-format",
        "stream-json",
        "--disable-slash-commands",
        "--print-timeout",
        "120s",
    ]);

    let model = cfg.agy_model.trim();
    if !model.is_empty() {
        cmd.args(["--model", model]);
    }

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .with_context(|| format!("启动本机 agy CLI 失败: {}", bin.display()))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("无法读取 agy CLI 标准输出"))?;
    let mut stderr = child.stderr.take();

    let stderr_task = tokio::spawn(async move {
        let mut buf = String::new();
        if let Some(ref mut err_pipe) = stderr {
            let _ = err_pipe.read_to_string(&mut buf).await;
        }
        buf
    });

    let mut lines = BufReader::new(stdout).lines();
    let mut received_any = false;
    let mut got_success = false;

    while let Some(line) = lines.next_line().await.context("读取 agy CLI 输出流失败")? {
        if active_counter.load(Ordering::SeqCst) != request_id {
            let _ = child.kill().await;
            return Ok(());
        }

        match parse_agy_stream_line(&line) {
            Some(AgyStreamEvent::Delta(delta)) => {
                received_any = true;
                on_delta(DeltaKind::Content, delta);
            }
            Some(AgyStreamEvent::Done(fallback)) => {
                got_success = true;
                if !received_any {
                    if let Some(text) = fallback {
                        if !text.is_empty() {
                            received_any = true;
                            on_delta(DeltaKind::Content, text);
                        }
                    }
                }
            }
            Some(AgyStreamEvent::Error(err)) => {
                let _ = child.kill().await;
                return Err(anyhow!("agy CLI 执行失败：{err}"));
            }
            None => {}
        }
    }

    let status = child.wait().await.context("等待 agy CLI 退出失败")?;
    let stderr_text = stderr_task.await.unwrap_or_default();

    if !status.success() && !got_success {
        let lower = stderr_text.to_lowercase();
        if lower.contains("authentication required")
            || lower.contains("not logged in")
            || lower.contains("agy login")
        {
            return Err(anyhow!(
                "本机 agy CLI 尚未登录，请先在终端运行 `agy login` 完成认证"
            ));
        }
        let preview: String = stderr_text.trim().chars().take(360).collect();
        return Err(anyhow!(
            "agy CLI 异常退出 (exit {:?}){}",
            status.code(),
            if preview.is_empty() {
                String::new()
            } else {
                format!(": {preview}")
            }
        ));
    }

    Ok(())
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
    fn decode_data_url_decodes_base64_payload() {
        let url = "data:image/jpeg;base64,SGVsbG8=";
        let bytes = decode_data_url(url).expect("decode base64");
        assert_eq!(bytes, b"Hello");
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

    #[test]
    fn normalize_proxy_url_handles_empty_bare_host_and_schemes() {
        assert_eq!(normalize_proxy_url("  "), None);
        assert_eq!(
            normalize_proxy_url("127.0.0.1:7897"),
            Some("http://127.0.0.1:7897".to_string())
        );
        assert_eq!(
            normalize_proxy_url("socks5://127.0.0.1:7891"),
            Some("socks5://127.0.0.1:7891".to_string())
        );
    }

    #[test]
    fn merged_no_proxy_ensures_loopback_entries_without_duplicates() {
        assert_eq!(
            merged_no_proxy(Some("localhost,example.com")),
            "localhost,example.com,127.0.0.1,::1"
        );
        assert_eq!(merged_no_proxy(None), "localhost,127.0.0.1,::1");
    }
}
