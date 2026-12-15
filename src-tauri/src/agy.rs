use crate::capture::CapturedImage;
use crate::config::AppConfig;
use crate::llm::{build_system_prompt, DeltaKind};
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

fn configure_command(bin: &Path) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(bin);
    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

pub async fn list_agy_models(configured_path: &str) -> Result<Vec<AgyModelInfo>> {
    let bin = resolve_agy_binary(configured_path).ok_or_else(|| {
        anyhow!("未找到本机 agy CLI（请确认已安装 Antigravity CLI 或填写正确的可执行文件路径）")
    })?;

    let mut cmd = configure_command(&bin);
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
    let models = list_agy_models(&cfg.agy_cli_path).await?;
    Ok(format!(
        "本机 agy CLI 可用 ({})，已获取 {} 个模型",
        bin.display(),
        models.len()
    ))
}

pub async fn stream_solve_agy<F>(
    cfg: &AppConfig,
    screenshots: &[CapturedImage],
    request_id: u64,
    active_counter: &Arc<AtomicU64>,
    mut on_delta: F,
) -> Result<()>
where
    F: FnMut(DeltaKind, String),
{
    if screenshots.is_empty() {
        return Err(anyhow!("没有可用的题目截图，请先截屏"));
    }

    let bin = resolve_agy_binary(&cfg.agy_cli_path).ok_or_else(|| {
        anyhow!(
            "未找到本机 agy CLI（当前路径配置：{}），请先安装或在设置中指定路径",
            cfg.agy_cli_path
        )
    })?;

    let tmp_dir = std::env::temp_dir().join(format!(
        "screensolver_agy_{}_{}",
        std::process::id(),
        request_id
    ));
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

    let system_prompt = build_system_prompt(&cfg.language, &cfg.extra_instruction);
    let paths_list = image_paths
        .iter()
        .enumerate()
        .map(|(i, p)| format!("{}. {}", i + 1, p.display()))
        .collect::<Vec<_>>()
        .join("\n");

    let prompt = format!(
        "{system_prompt}\n\n\
请立刻使用 read_file 工具依次读取以下全部屏幕截图文件，禁止修改任何文件或执行任何 shell 命令，读取完成后直接按上述格式输出中文 Markdown 解答：\n\
{paths_list}"
    );

    let tmp_dir_str = tmp_dir.to_string_lossy().to_string();
    let mut cmd = configure_command(&bin);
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
}
