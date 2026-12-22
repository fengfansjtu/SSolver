use crate::capture::CapturedImage;
use crate::cli_process::{write_temp_screenshots, DONE_EXIT_GRACE};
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

fn strip_windows_verbatim_prefix(p: PathBuf) -> PathBuf {
    #[cfg(target_os = "windows")]
    if let Some(s) = p.to_str() {
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    p
}

fn absolutize_file(p: &Path) -> PathBuf {
    let abs = std::fs::canonicalize(p).unwrap_or_else(|_| {
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(p))
                .unwrap_or_else(|_| p.to_path_buf())
        }
    });
    strip_windows_verbatim_prefix(abs)
}

#[cfg(target_os = "windows")]
fn is_windows_pe_binary(path: &Path) -> bool {
    use std::io::Read;
    if !path.is_file() {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 2];
    matches!(file.read_exact(&mut magic), Ok(())) && magic == *b"MZ"
}

fn resolve_candidate_path(path: &Path) -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        if path.extension().is_some() {
            return path.is_file().then(|| absolutize_file(path));
        }
        for ext in ["exe", "cmd", "bat", "com"] {
            let mut os = path.as_os_str().to_os_string();
            os.push(".");
            os.push(ext);
            let with_ext = PathBuf::from(os);
            if with_ext.is_file() {
                return Some(absolutize_file(&with_ext));
            }
        }
        is_windows_pe_binary(path).then(|| absolutize_file(path))
    }

    #[cfg(not(target_os = "windows"))]
    {
        path.is_file().then(|| absolutize_file(path))
    }
}

fn find_executable_in_dir(dir: &Path, candidate: &str) -> Option<PathBuf> {
    resolve_candidate_path(&dir.join(candidate))
}

/// Resolves a CLI executable path from user config, `PATH`, or common user-local install dirs,
/// always returning an absolute path when possible so `current_dir` overrides in child spawns still work.
pub fn resolve_cli_binary(configured: &str, default_name: &str) -> Option<PathBuf> {
    let raw = configured.trim();
    let candidate = if raw.is_empty() { default_name } else { raw };

    if candidate.contains('/') || candidate.contains('\\') {
        return resolve_candidate_path(Path::new(candidate));
    }

    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            if let Some(found) = find_executable_in_dir(&dir, candidate) {
                return Some(found);
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(app_data) = std::env::var_os("APPDATA") {
            let npm_dir = PathBuf::from(app_data).join("npm");
            if let Some(found) = find_executable_in_dir(&npm_dir, candidate) {
                return Some(found);
            }
        }
        if let Some(home) = dirs::home_dir() {
            let local_bin = home.join(".local").join("bin");
            if let Some(found) = find_executable_in_dir(&local_bin, candidate) {
                return Some(found);
            }
        }
    }

    #[cfg(unix)]
    if let Some(home) = dirs::home_dir() {
        for dir in [
            home.join(".local").join("bin"),
            home.join(".npm-global").join("bin"),
        ] {
            if let Some(found) = find_executable_in_dir(&dir, candidate) {
                return Some(found);
            }
        }
    }

    None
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

pub(crate) fn configure_command(bin: &Path, proxy: &str) -> Command {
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

    if !output.status.success() {
        let combined = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        let lower = combined.to_lowercase();
        if lower.contains("authentication")
            || lower.contains("login")
            || lower.contains("not logged in")
        {
            return Err(anyhow!(
                "本机 agy CLI 尚未登录，请先在终端运行 `agy login` 完成认证"
            ));
        }
        return Err(anyhow!(
            "agy models 执行失败 (exit {:?}): {}",
            output.status.code(),
            combined.chars().take(240).collect::<String>()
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

const AGY_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const AGY_TOTAL_TIMEOUT: Duration = Duration::from_secs(180);
const AGY_EXIT_TIMEOUT: Duration = Duration::from_secs(10);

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
    on_delta: F,
) -> Result<()>
where
    F: FnMut(DeltaKind, String),
{
    stream_solve_agy_with_timeouts(
        cfg,
        screenshots,
        prior_turns,
        user_text,
        request_id,
        active_counter,
        AGY_IDLE_TIMEOUT,
        AGY_TOTAL_TIMEOUT,
        AGY_EXIT_TIMEOUT,
        on_delta,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn stream_solve_agy_with_timeouts<F>(
    cfg: &AppConfig,
    screenshots: &[CapturedImage],
    prior_turns: &[ConversationTurn],
    user_text: Option<&str>,
    request_id: u64,
    active_counter: &Arc<AtomicU64>,
    idle_timeout: Duration,
    total_timeout: Duration,
    exit_timeout: Duration,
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

    let (tmp_dir, image_paths) = write_temp_screenshots("agy", screenshots)?;
    let prompt = build_agy_prompt(cfg, &image_paths, prior_turns, user_text)?;

    let tmp_dir_str = tmp_dir.path().to_string_lossy().to_string();
    let mut cmd = configure_command(&bin, &cfg.agy_proxy);
    cmd.current_dir(tmp_dir.path()).args([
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
    let deadline = tokio::time::Instant::now() + total_timeout;

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            let _ = child.kill().await;
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            return Err(anyhow!(
                "agy CLI 执行超时（总耗时超过 {}s），可点「重生成」重试",
                total_timeout.as_secs()
            ));
        }

        let wait_limit = idle_timeout.min(remaining);
        let hit_total = remaining <= idle_timeout;
        let next = match tokio::time::timeout(wait_limit, lines.next_line()).await {
            Ok(res) => res.context("读取 agy CLI 输出流失败")?,
            Err(_) => {
                let _ = child.kill().await;
                let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
                if hit_total {
                    return Err(anyhow!(
                        "agy CLI 执行超时（总耗时超过 {}s），可点「重生成」重试",
                        total_timeout.as_secs()
                    ));
                }
                return Err(anyhow!(
                    "agy CLI 长时间无响应（超过 {}s 无输出），已终止进程",
                    idle_timeout.as_secs()
                ));
            }
        };

        let Some(line) = next else {
            break;
        };

        if active_counter.load(Ordering::SeqCst) != request_id {
            let _ = child.kill().await;
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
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
                // The answer is final: do not wait for EOF, which a helper process that
                // inherited the pipe can hold back until the idle timeout turns it into an error.
                break;
            }
            Some(AgyStreamEvent::Error(err)) => {
                let _ = child.kill().await;
                let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
                return Err(anyhow!("agy CLI 执行失败：{err}"));
            }
            None => {}
        }
    }

    if got_success && !received_any {
        return Err(anyhow!("agy 未返回有效答案，请检查所选模型及截图读取情况"));
    }

    let exit_limit = if got_success {
        DONE_EXIT_GRACE.min(exit_timeout)
    } else {
        exit_timeout
    };
    let status = match tokio::time::timeout(exit_limit, child.wait()).await {
        Ok(res) => res.context("等待 agy CLI 退出失败")?,
        Err(_) => {
            let _ = child.kill().await;
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            if got_success {
                return Ok(());
            }
            return Err(anyhow!(
                "agy CLI 输出结束后未在 {}s 内退出，已强制终止",
                exit_timeout.as_secs()
            ));
        }
    };
    let stderr_text = tokio::time::timeout(Duration::from_secs(2), stderr_task)
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default();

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

    if !status.success() && got_success {
        eprintln!(
            "[SSolver] agy CLI exited with {:?} after reporting SUCCESS: {}",
            status.code(),
            stderr_text.trim()
        );
    }

    if !got_success {
        return Err(anyhow!(
            "agy 响应中断：未收到完成事件，上面的答案可能不完整，可点「重生成」重试"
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
    fn parse_agy_models_output_rejects_prose_error_messages() {
        let prose = "Please login first\nError: authentication required\n\n";
        assert!(parse_agy_models_output(prose).is_empty());
    }

    #[cfg(target_os = "windows")]
    mod windows_cli_tests {
        use super::*;

        struct TempWinDir(PathBuf);
        impl Drop for TempWinDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        fn make_temp_dir(tag: &str) -> TempWinDir {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "ssolver_win_cli_{}_{}_{}",
                tag,
                std::process::id(),
                nanos
            ));
            std::fs::create_dir_all(&dir).unwrap();
            TempWinDir(dir)
        }

        #[test]
        fn resolve_cli_binary_skips_posix_shim_and_strips_verbatim_prefix() {
            let dir = make_temp_dir("shim");
            let posix_shim = dir.0.join("codex");
            std::fs::write(&posix_shim, "#!/bin/sh\necho posix\n").unwrap();

            // A lone extensionless POSIX shell script is not a valid Win32 binary.
            assert_eq!(resolve_candidate_path(&posix_shim), None);

            // When `<name>.cmd` sits next to the POSIX shim (standard npm layout), pick `.cmd`
            // without a `\\?\` verbatim prefix.
            let cmd_shim = dir.0.join("codex.cmd");
            std::fs::write(&cmd_shim, "@echo off\necho 1.0\n").unwrap();
            let resolved = resolve_candidate_path(&posix_shim).expect("resolves .cmd");
            assert_eq!(resolved.extension().and_then(|e| e.to_str()), Some("cmd"));
            assert!(
                !resolved.to_string_lossy().starts_with(r"\\?\"),
                "unexpected verbatim prefix in {}",
                resolved.display()
            );

            // `.exe` takes precedence over `.cmd` when both exist.
            let exe_bin = dir.0.join("codex.exe");
            std::fs::write(&exe_bin, b"MZfake-exe").unwrap();
            let resolved_exe = resolve_candidate_path(&posix_shim).expect("resolves .exe");
            assert_eq!(
                resolved_exe.extension().and_then(|e| e.to_str()),
                Some("exe")
            );
        }

        #[tokio::test]
        async fn configure_command_executes_resolved_cmd_shim() {
            let dir = make_temp_dir("exec_cmd");
            std::fs::write(dir.0.join("tool"), "#!/bin/sh\necho bad\n").unwrap();
            std::fs::write(dir.0.join("tool.cmd"), "@echo off\necho mock-cli 1.0.0\n").unwrap();

            let direct_target = dir.0.join("tool");
            let resolved =
                resolve_cli_binary(&direct_target.to_string_lossy(), "tool").expect("cmd shim");
            let output = configure_command(&resolved, "")
                .arg("--version")
                .output()
                .await
                .expect("execute .cmd shim");
            assert!(output.status.success());
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                stdout.contains("mock-cli 1.0.0"),
                "unexpected stdout: {stdout}"
            );
        }
    }

    #[cfg(unix)]
    mod mock_cli_tests {
        use super::*;

        struct ScriptDir(PathBuf);
        impl Drop for ScriptDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        fn make_mock_script(name: &str, body: &str) -> (ScriptDir, PathBuf) {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "ssolver_mock_agy_{}_{}_{}",
                name,
                std::process::id(),
                nanos
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let source = dir.join("source.txt");
            std::fs::write(&source, format!("#!/usr/bin/env bash\n{body}\n")).unwrap();
            // Let another process write the executable: a write handle opened here can leak into a
            // child that a parallel test forks, and running the script then fails with ETXTBSY.
            let script = dir.join("mock_agy.sh");
            let installed = std::process::Command::new("install")
                .args(["-m", "755"])
                .args([&source, &script])
                .status()
                .unwrap();
            assert!(installed.success());
            (ScriptDir(dir), script)
        }

        fn sample_shots() -> Vec<CapturedImage> {
            vec![CapturedImage {
                data_url: "data:image/jpeg;base64,SGVsbG8=".to_string(),
                width: 100,
                height: 100,
                monitor_label: "Test".to_string(),
            }]
        }

        #[tokio::test]
        async fn stream_solve_agy_succeeds_with_valid_output() {
            let (_dir, script) = make_mock_script(
                "ok",
                r#"echo '{"event":"step_update","step_update":{"step_type":"agent_response","text_delta":"int main() {}"}}'
echo '{"event":"result","result":{"status":"SUCCESS","response":"int main() {}"}}'"#,
            );
            let cfg = AppConfig {
                agy_cli_path: script.to_string_lossy().to_string(),
                ..AppConfig::default()
            };
            let counter = Arc::new(AtomicU64::new(1));
            let mut out = String::new();
            stream_solve_agy_with_timeouts(
                &cfg,
                &sample_shots(),
                &[],
                None,
                1,
                &counter,
                Duration::from_secs(5),
                Duration::from_secs(10),
                Duration::from_secs(5),
                |_, d| out.push_str(&d),
            )
            .await
            .expect("valid agy run should succeed");
            assert_eq!(out, "int main() {}");
        }

        #[tokio::test]
        async fn stream_solve_agy_errors_on_empty_output() {
            let (_dir, script) = make_mock_script("empty", "exit 0");
            let cfg = AppConfig {
                agy_cli_path: script.to_string_lossy().to_string(),
                ..AppConfig::default()
            };
            let counter = Arc::new(AtomicU64::new(1));
            let err = stream_solve_agy_with_timeouts(
                &cfg,
                &sample_shots(),
                &[],
                None,
                1,
                &counter,
                Duration::from_secs(5),
                Duration::from_secs(10),
                Duration::from_secs(5),
                |_, _| {},
            )
            .await
            .unwrap_err();
            assert!(err.to_string().contains("中断"));
        }

        #[tokio::test]
        async fn stream_solve_agy_errors_on_truncated_delta_without_result() {
            let (_dir, script) = make_mock_script(
                "truncated",
                r#"echo '{"event":"step_update","step_update":{"step_type":"agent_response","text_delta":"int main() {"}}'
exit 0"#,
            );
            let cfg = AppConfig {
                agy_cli_path: script.to_string_lossy().to_string(),
                ..AppConfig::default()
            };
            let counter = Arc::new(AtomicU64::new(1));
            let mut out = String::new();
            let err = stream_solve_agy_with_timeouts(
                &cfg,
                &sample_shots(),
                &[],
                None,
                1,
                &counter,
                Duration::from_secs(5),
                Duration::from_secs(10),
                Duration::from_secs(5),
                |_, d| out.push_str(&d),
            )
            .await
            .unwrap_err();
            assert_eq!(out, "int main() {");
            assert!(err.to_string().contains("中断"));
        }

        #[tokio::test]
        async fn stream_solve_agy_errors_on_success_with_empty_answer() {
            let (_dir, script) = make_mock_script(
                "empty_success",
                r#"echo '{"event":"result","result":{"status":"SUCCESS","response":""}}'"#,
            );
            let cfg = AppConfig {
                agy_cli_path: script.to_string_lossy().to_string(),
                ..AppConfig::default()
            };
            let counter = Arc::new(AtomicU64::new(1));
            let err = stream_solve_agy_with_timeouts(
                &cfg,
                &sample_shots(),
                &[],
                None,
                1,
                &counter,
                Duration::from_secs(5),
                Duration::from_secs(10),
                Duration::from_secs(5),
                |_, _| {},
            )
            .await
            .unwrap_err();
            assert!(err.to_string().contains("未返回有效答案"));
        }

        #[tokio::test]
        async fn stream_solve_agy_times_out_when_cli_hangs() {
            let (_dir, script) = make_mock_script("hang", "sleep 5");
            let cfg = AppConfig {
                agy_cli_path: script.to_string_lossy().to_string(),
                ..AppConfig::default()
            };
            let counter = Arc::new(AtomicU64::new(1));
            let err = stream_solve_agy_with_timeouts(
                &cfg,
                &sample_shots(),
                &[],
                None,
                1,
                &counter,
                Duration::from_millis(200),
                Duration::from_secs(5),
                Duration::from_secs(2),
                |_, _| {},
            )
            .await
            .unwrap_err();
            assert!(err.to_string().contains("无响应"));
        }

        #[tokio::test]
        async fn finished_agy_answer_is_not_held_back_by_an_open_pipe() {
            for (name, linger) in [("linger_self", "sleep 30"), ("linger_child", "sleep 30 &")] {
                let (_dir, script) = make_mock_script(
                    name,
                    &format!(
                        r#"echo '{{"event":"result","result":{{"status":"SUCCESS","response":"答案"}}}}'
{linger}"#
                    ),
                );
                let cfg = AppConfig {
                    agy_cli_path: script.to_string_lossy().to_string(),
                    ..AppConfig::default()
                };
                let counter = Arc::new(AtomicU64::new(1));
                let mut out = String::new();
                let started = std::time::Instant::now();
                stream_solve_agy_with_timeouts(
                    &cfg,
                    &sample_shots(),
                    &[],
                    None,
                    1,
                    &counter,
                    Duration::from_secs(10),
                    Duration::from_secs(20),
                    Duration::from_secs(5),
                    |_, d| out.push_str(&d),
                )
                .await
                .expect("the finished answer should be kept");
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
