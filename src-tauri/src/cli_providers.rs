use crate::agy::{configure_command, decode_data_url, normalize_proxy_url, resolve_cli_binary};
use crate::capture::CapturedImage;
use crate::config::AppConfig;
use crate::llm::{build_system_prompt, ConversationTurn, DeltaKind};
use anyhow::{anyhow, Context, Result};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

const CLI_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const CLI_TOTAL_TIMEOUT: Duration = Duration::from_secs(180);
const CLI_EXIT_TIMEOUT: Duration = Duration::from_secs(10);

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

enum LineAction {
    Continue,
    Done,
    Error(String),
}

fn format_cli_missing_error(display_name: &str, configured_path: &str) -> anyhow::Error {
    if configured_path.trim().is_empty() {
        anyhow!("未找到本机 {display_name}（请确认已安装并在 PATH 中，或在设置中指定路径）")
    } else {
        anyhow!(
            "未找到本机 {display_name}（当前路径配置：{}），请先安装或在设置中指定正确路径",
            configured_path.trim()
        )
    }
}

fn prepare_temp_screenshots(
    prefix: &str,
    request_id: u64,
    screenshots: &[CapturedImage],
) -> Result<(TempDirGuard, PathBuf, Vec<PathBuf>)> {
    let tmp_dir =
        std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), request_id));
    std::fs::create_dir_all(&tmp_dir)
        .with_context(|| format!("创建临时截图目录失败: {}", tmp_dir.display()))?;
    let guard = TempDirGuard(tmp_dir.clone());

    let mut image_paths = Vec::with_capacity(screenshots.len());
    for (idx, shot) in screenshots.iter().enumerate() {
        let bytes = decode_data_url(&shot.data_url)?;
        let img_path = tmp_dir.join(format!("screen_{}.jpg", idx + 1));
        std::fs::write(&img_path, &bytes)
            .with_context(|| format!("写入临时截图失败: {}", img_path.display()))?;
        image_paths.push(img_path);
    }

    Ok((guard, tmp_dir, image_paths))
}

fn build_cli_prompt(
    cfg: &AppConfig,
    image_paths: &[PathBuf],
    prior_turns: &[ConversationTurn],
    user_text: Option<&str>,
    image_section: impl FnOnce(&[PathBuf]) -> String,
) -> Result<String> {
    let clean_text = user_text.map(str::trim).filter(|s| !s.is_empty());
    if image_paths.is_empty() && prior_turns.is_empty() && clean_text.is_none() {
        return Err(anyhow!("没有可用的题目截图或文字内容"));
    }

    let system_prompt = build_system_prompt(&cfg.language, &cfg.extra_instruction);
    let mut sections = vec![system_prompt];

    if !image_paths.is_empty() {
        sections.push(image_section(image_paths));
    } else {
        sections.push(
            "本次没有截图文件，禁止调用任何工具、禁止读取或修改任何文件或执行任何 shell 命令，请直接依据下方文字内容作答："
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

pub fn build_claude_prompt(
    cfg: &AppConfig,
    image_paths: &[PathBuf],
    prior_turns: &[ConversationTurn],
    user_text: Option<&str>,
) -> Result<String> {
    build_cli_prompt(cfg, image_paths, prior_turns, user_text, |paths| {
        let paths_list = paths
            .iter()
            .enumerate()
            .map(|(i, p)| format!("{}. {}", i + 1, p.display()))
            .collect::<Vec<_>>()
            .join("\n");
        let multi_note = if paths.len() > 1 {
            format!(
                "以下共 {} 张按顺序截取的屏幕图片属于同一道题目的连续分段，请务必全部读取后综合识别。\n",
                paths.len()
            )
        } else {
            String::new()
        };
        format!(
            "{multi_note}请立刻使用 Read 工具依次读取以下全部屏幕截图文件，禁止修改任何文件或执行任何 shell 命令，读取完成后按格式输出中文 Markdown 解答：\n{paths_list}"
        )
    })
}

pub fn build_codex_prompt(
    cfg: &AppConfig,
    image_paths: &[PathBuf],
    prior_turns: &[ConversationTurn],
    user_text: Option<&str>,
) -> Result<String> {
    build_cli_prompt(cfg, image_paths, prior_turns, user_text, |paths| {
        let multi_note = if paths.len() > 1 {
            format!(
                "本次共附带 {} 张按顺序截取的屏幕图片，它们属于同一道题目的连续分段，请结合全部图片综合识别。\n",
                paths.len()
            )
        } else {
            String::new()
        };
        format!(
            "{multi_note}题目截图已随本请求通过 --image 参数直接附带，请仔细识别图片中的题目内容，禁止修改任何文件或执行任何 shell 命令，直接按格式输出中文 Markdown 解答。"
        )
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaudeStreamEvent {
    ContentDelta(String),
    ThinkingDelta(String),
    AssistantFallback { content: String, thinking: String },
    Result { fallback: Option<String> },
    Error(String),
}

fn extract_claude_error_message(v: &Value) -> String {
    if let Some(msg) = v
        .get("error")
        .and_then(|e| e.get("message").or(Some(e)))
        .and_then(|m| m.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        return msg.trim().to_string();
    }
    if let Some(msg) = v
        .get("result")
        .and_then(|r| r.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        return msg.trim().to_string();
    }
    if let Some(errs) = v.get("errors").and_then(|e| e.as_array()) {
        let joined: Vec<&str> = errs.iter().filter_map(|item| item.as_str()).collect();
        if !joined.is_empty() {
            return joined.join("; ");
        }
    }
    if let Some(msg) = v
        .get("message")
        .and_then(|m| m.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        return msg.trim().to_string();
    }
    "claude CLI 返回未知错误".to_string()
}

pub fn parse_claude_stream_line(line: &str) -> Option<ClaudeStreamEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.starts_with('{') {
        return None;
    }
    let v: Value = serde_json::from_str(trimmed).ok()?;
    let event_type = v.get("type").and_then(|t| t.as_str())?;

    match event_type {
        "stream_event" => {
            let ev = v.get("event")?;
            if ev.get("type").and_then(|t| t.as_str()) != Some("content_block_delta") {
                return None;
            }
            let delta = ev.get("delta")?;
            match delta.get("type").and_then(|t| t.as_str())? {
                "text_delta" => {
                    let text = delta.get("text").and_then(|t| t.as_str())?;
                    (!text.is_empty()).then(|| ClaudeStreamEvent::ContentDelta(text.to_string()))
                }
                "thinking_delta" => {
                    let thinking = delta.get("thinking").and_then(|t| t.as_str())?;
                    (!thinking.is_empty())
                        .then(|| ClaudeStreamEvent::ThinkingDelta(thinking.to_string()))
                }
                _ => None,
            }
        }
        "assistant" => {
            let blocks = v
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_array())?;
            let mut content = String::new();
            let mut thinking = String::new();
            for block in blocks {
                match block.get("type").and_then(|t| t.as_str()) {
                    Some("text") => {
                        if let Some(t) = block.get("text").and_then(|s| s.as_str()) {
                            content.push_str(t);
                        }
                    }
                    Some("thinking") => {
                        if let Some(t) = block.get("thinking").and_then(|s| s.as_str()) {
                            thinking.push_str(t);
                        }
                    }
                    _ => {}
                }
            }
            if content.is_empty() && thinking.is_empty() {
                None
            } else {
                Some(ClaudeStreamEvent::AssistantFallback { content, thinking })
            }
        }
        "result" => {
            let is_error = v.get("is_error").and_then(|b| b.as_bool()) == Some(true)
                || v.get("subtype").and_then(|s| s.as_str()) == Some("error");
            if is_error {
                Some(ClaudeStreamEvent::Error(extract_claude_error_message(&v)))
            } else {
                let fallback = v
                    .get("result")
                    .and_then(|r| r.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                Some(ClaudeStreamEvent::Result { fallback })
            }
        }
        "error" => Some(ClaudeStreamEvent::Error(extract_claude_error_message(&v))),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexStreamEvent {
    TextDelta {
        is_reasoning: bool,
        text: String,
    },
    ItemSnapshot {
        item_id: String,
        is_reasoning: bool,
        full_text: String,
    },
    TurnCompleted,
    Error(String),
}

fn extract_codex_item_text(item: &Value) -> String {
    if let Some(text) = item.get("text").and_then(|t| t.as_str()) {
        return text.to_string();
    }
    if let Some(parts) = item.get("content").and_then(|c| c.as_array()) {
        let mut out = String::new();
        for part in parts {
            if let Some(t) = part.get("text").and_then(|s| s.as_str()) {
                out.push_str(t);
            }
        }
        return out;
    }
    String::new()
}

pub fn parse_codex_stream_line(line: &str) -> Option<CodexStreamEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.starts_with('{') {
        return None;
    }
    let v: Value = serde_json::from_str(trimmed).ok()?;
    let event_type = v.get("type").and_then(|t| t.as_str())?;

    match event_type {
        "error" => {
            let msg = v
                .get("message")
                .and_then(|m| m.as_str())
                .or_else(|| {
                    v.get("error")
                        .and_then(|e| e.get("message").or(Some(e)))
                        .and_then(|m| m.as_str())
                })
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("codex CLI 返回未知错误");
            Some(CodexStreamEvent::Error(msg.trim().to_string()))
        }
        "turn.failed" => {
            let msg = v
                .get("error")
                .and_then(|e| e.get("message").or(Some(e)))
                .and_then(|m| m.as_str())
                .or_else(|| v.get("message").and_then(|m| m.as_str()))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("codex CLI 回合执行失败");
            Some(CodexStreamEvent::Error(msg.trim().to_string()))
        }
        "turn.completed" => Some(CodexStreamEvent::TurnCompleted),
        "response.output_text.delta" | "item.delta" => {
            let text = v
                .get("delta")
                .and_then(|d| d.as_str())
                .or_else(|| v.get("text").and_then(|t| t.as_str()))?;
            if text.is_empty() {
                return None;
            }
            let kind_hint = v
                .get("item_type")
                .or_else(|| v.get("delta_type"))
                .and_then(|s| s.as_str())
                .unwrap_or("");
            let is_reasoning = kind_hint.to_ascii_lowercase().contains("reasoning");
            Some(CodexStreamEvent::TextDelta {
                is_reasoning,
                text: text.to_string(),
            })
        }
        "item.added" | "item.updated" | "item.completed" => {
            let item = v.get("item")?;
            let item_type = item.get("type").and_then(|t| t.as_str())?;
            let is_reasoning = match item_type {
                "agent_message" | "message" | "assistant_message" => false,
                "reasoning" | "reasoning_summary" => true,
                _ => return None,
            };
            let full_text = extract_codex_item_text(item);
            if full_text.is_empty() {
                return None;
            }
            let item_id = item
                .get("id")
                .and_then(|i| i.as_str())
                .unwrap_or("default")
                .to_string();
            Some(CodexStreamEvent::ItemSnapshot {
                item_id,
                is_reasoning,
                full_text,
            })
        }
        _ => None,
    }
}

#[derive(Default)]
struct CodexStreamState {
    emitted_snapshots: HashMap<(String, bool), String>,
    delta_accumulated: [String; 2],
    snapshot_from_delta: HashSet<(String, bool)>,
    received_any: bool,
}

impl CodexStreamState {
    fn handle_line(
        &mut self,
        line: &str,
        on_delta: &mut impl FnMut(DeltaKind, String),
    ) -> LineAction {
        match parse_codex_stream_line(line) {
            Some(CodexStreamEvent::TextDelta { is_reasoning, text }) => {
                self.received_any = true;
                self.delta_accumulated[usize::from(is_reasoning)].push_str(&text);
                let kind = if is_reasoning {
                    DeltaKind::Reasoning
                } else {
                    DeltaKind::Content
                };
                on_delta(kind, text);
                LineAction::Continue
            }
            Some(CodexStreamEvent::ItemSnapshot {
                item_id,
                is_reasoning,
                full_text,
            }) => {
                let key = (item_id, is_reasoning);
                let kind = if is_reasoning {
                    DeltaKind::Reasoning
                } else {
                    DeltaKind::Content
                };

                if let Some(prev) = self.emitted_snapshots.get(&key) {
                    if let Some(suffix) = full_text.strip_prefix(prev.as_str()) {
                        if !suffix.is_empty() {
                            self.received_any = true;
                            on_delta(kind, suffix.to_string());
                        }
                    } else if full_text != *prev {
                        let sep = if prev.ends_with('\n') { "\n" } else { "\n\n" };
                        self.received_any = true;
                        on_delta(kind, format!("{sep}{full_text}"));
                    }
                    self.emitted_snapshots.insert(key, full_text);
                    return LineAction::Continue;
                }

                // If TextDelta already streamed this item's text before item.completed arrived,
                // only emit any remaining unstreamed suffix.
                let delta_buf = &mut self.delta_accumulated[usize::from(is_reasoning)];
                if !delta_buf.is_empty() && full_text.starts_with(delta_buf.as_str()) {
                    let suffix = &full_text[delta_buf.len()..];
                    if !suffix.is_empty() {
                        self.received_any = true;
                        on_delta(kind, suffix.to_string());
                    }
                    delta_buf.clear();
                    self.snapshot_from_delta.insert(key.clone());
                    self.emitted_snapshots.insert(key, full_text);
                    return LineAction::Continue;
                }

                self.received_any = true;
                on_delta(kind, full_text.clone());
                self.emitted_snapshots.insert(key, full_text);
                LineAction::Continue
            }
            Some(CodexStreamEvent::TurnCompleted) => LineAction::Done,
            Some(CodexStreamEvent::Error(err)) => LineAction::Error(err),
            None => LineAction::Continue,
        }
    }
}

fn friendly_cli_error(
    cli_label: &str,
    login_hint: &str,
    raw: &str,
    exit_code: Option<i32>,
) -> anyhow::Error {
    let lower = raw.to_lowercase();
    if lower.contains("not logged in")
        || lower.contains("authentication")
        || lower.contains("unauthorized")
        || lower.contains("api key")
        || lower.contains("login")
    {
        return anyhow!(
            "{cli_label} 认证失败，{login_hint}（{}）",
            raw.chars().take(180).collect::<String>()
        );
    }
    if raw.trim().is_empty() {
        anyhow!("{cli_label} 执行失败（exit {exit_code:?}）")
    } else {
        anyhow!(
            "{cli_label} 执行失败（exit {exit_code:?}）: {}",
            raw.trim().chars().take(260).collect::<String>()
        )
    }
}

async fn check_cli_version(
    bin: &Path,
    cli_label: &str,
    model: &str,
    proxy: &str,
) -> Result<String> {
    let mut cmd = configure_command(bin, proxy);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let output = tokio::time::timeout(Duration::from_secs(15), cmd.output())
        .await
        .map_err(|_| anyhow!("执行 {cli_label} --version 超时"))?
        .with_context(|| format!("启动 {cli_label} 失败: {}", bin.display()))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = if stdout.trim().is_empty() {
        stderr.trim()
    } else {
        stdout.trim()
    };

    if !output.status.success() {
        return Err(anyhow!(
            "{cli_label} 返回异常状态 (exit {:?}): {}",
            output.status.code(),
            combined.chars().take(220).collect::<String>()
        ));
    }

    let version_line = combined.lines().next().unwrap_or("已就绪").trim();
    let model_note = if model.trim().is_empty() {
        "默认模型".to_string()
    } else {
        format!("模型: {}", model.trim())
    };
    let proxy_note = normalize_proxy_url(proxy)
        .map(|p| format!("，代理: {p}"))
        .unwrap_or_default();

    Ok(format!(
        "本机 {cli_label} 可用 ({version_line}) · {model_note} · {}{proxy_note}",
        bin.display()
    ))
}

#[allow(clippy::too_many_arguments)]
async fn run_streaming_cli<F>(
    cli_label: &str,
    login_hint: &str,
    mut cmd: Command,
    bin: &Path,
    stdin_prompt: String,
    request_id: u64,
    active_counter: &Arc<AtomicU64>,
    idle_timeout: Duration,
    total_timeout: Duration,
    exit_timeout: Duration,
    mut on_line: F,
) -> Result<(bool, bool)>
where
    F: FnMut(&str) -> LineAction,
{
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .with_context(|| format!("启动本机 {cli_label} 失败: {}", bin.display()))?;

    if let Some(mut stdin_pipe) = child.stdin.take() {
        tokio::spawn(async move {
            let _ = stdin_pipe.write_all(stdin_prompt.as_bytes()).await;
            let _ = stdin_pipe.flush().await;
            drop(stdin_pipe);
        });
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("无法读取 {cli_label} 标准输出"))?;
    let mut stderr = child.stderr.take();

    let stderr_task = tokio::spawn(async move {
        let mut buf = String::new();
        if let Some(ref mut err_pipe) = stderr {
            let _ = err_pipe.read_to_string(&mut buf).await;
        }
        buf
    });

    let mut lines = BufReader::new(stdout).lines();
    let mut got_done = false;
    let deadline = tokio::time::Instant::now() + total_timeout;

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            let _ = child.kill().await;
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            return Err(anyhow!(
                "{cli_label} 执行超时（总耗时超过 {}s），可点「重生成」重试",
                total_timeout.as_secs()
            ));
        }

        let wait_limit = idle_timeout.min(remaining);
        let hit_total = remaining <= idle_timeout;
        let next = match tokio::time::timeout(wait_limit, lines.next_line()).await {
            Ok(res) => res.with_context(|| format!("读取 {cli_label} 输出流失败"))?,
            Err(_) => {
                let _ = child.kill().await;
                let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
                if hit_total {
                    return Err(anyhow!(
                        "{cli_label} 执行超时（总耗时超过 {}s），可点「重生成」重试",
                        total_timeout.as_secs()
                    ));
                }
                return Err(anyhow!(
                    "{cli_label} 长时间无响应（超过 {}s 无输出），已终止进程",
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
            return Ok((false, true));
        }

        match on_line(&line) {
            LineAction::Continue => {}
            LineAction::Done => {
                got_done = true;
            }
            LineAction::Error(err) => {
                let _ = child.kill().await;
                let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
                return Err(anyhow!("{cli_label} 执行失败：{err}"));
            }
        }
    }

    let status = match tokio::time::timeout(exit_timeout, child.wait()).await {
        Ok(res) => res.with_context(|| format!("等待 {cli_label} 退出失败"))?,
        Err(_) => {
            let _ = child.kill().await;
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            return Err(anyhow!(
                "{cli_label} 进程未在 {}s 内退出，已终止",
                exit_timeout.as_secs()
            ));
        }
    };

    let stderr_text = stderr_task.await.unwrap_or_default();

    if active_counter.load(Ordering::SeqCst) != request_id {
        return Ok((got_done, true));
    }

    if !status.success() {
        return Err(friendly_cli_error(
            cli_label,
            login_hint,
            &stderr_text,
            status.code(),
        ));
    }

    Ok((got_done, false))
}

pub async fn test_claude_connection(cfg: &AppConfig) -> Result<String> {
    let bin = resolve_cli_binary(&cfg.claude_cli_path, "claude")
        .ok_or_else(|| format_cli_missing_error("Claude Code CLI", &cfg.claude_cli_path))?;
    check_cli_version(
        &bin,
        "Claude Code CLI",
        &cfg.claude_model,
        &cfg.claude_proxy,
    )
    .await
}

pub async fn test_codex_connection(cfg: &AppConfig) -> Result<String> {
    let bin = resolve_cli_binary(&cfg.codex_cli_path, "codex")
        .ok_or_else(|| format_cli_missing_error("Codex CLI", &cfg.codex_cli_path))?;
    check_cli_version(&bin, "Codex CLI", &cfg.codex_model, &cfg.codex_proxy).await
}

pub async fn stream_solve_claude<F>(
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
    stream_solve_claude_with_timeouts(
        cfg,
        screenshots,
        prior_turns,
        user_text,
        request_id,
        active_counter,
        CLI_IDLE_TIMEOUT,
        CLI_TOTAL_TIMEOUT,
        CLI_EXIT_TIMEOUT,
        on_delta,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn stream_solve_claude_with_timeouts<F>(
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
    let bin = resolve_cli_binary(&cfg.claude_cli_path, "claude")
        .ok_or_else(|| format_cli_missing_error("Claude Code CLI", &cfg.claude_cli_path))?;

    let (_guard, tmp_dir, image_paths) =
        prepare_temp_screenshots("ssolver_claude", request_id, screenshots)?;
    let prompt = build_claude_prompt(cfg, &image_paths, prior_turns, user_text)?;

    let mut cmd = configure_command(&bin, &cfg.claude_proxy);
    cmd.current_dir(&tmp_dir).args([
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
    ]);

    if !image_paths.is_empty() {
        let tmp_dir_str = tmp_dir.to_string_lossy().to_string();
        cmd.args(["--allowedTools", "Read", "--add-dir", &tmp_dir_str]);
    }

    let model = cfg.claude_model.trim();
    if !model.is_empty() {
        cmd.args(["--model", model]);
    }

    let mut received_content = false;
    let mut received_thinking = false;

    let (got_done, cancelled) = run_streaming_cli(
        "Claude Code CLI",
        "请先在终端运行 `claude` 完成登录或配置 ANTHROPIC_API_KEY",
        cmd,
        &bin,
        prompt,
        request_id,
        active_counter,
        idle_timeout,
        total_timeout,
        exit_timeout,
        |line| match parse_claude_stream_line(line) {
            Some(ClaudeStreamEvent::ContentDelta(delta)) => {
                received_content = true;
                on_delta(DeltaKind::Content, delta);
                LineAction::Continue
            }
            Some(ClaudeStreamEvent::ThinkingDelta(delta)) => {
                received_thinking = true;
                on_delta(DeltaKind::Reasoning, delta);
                LineAction::Continue
            }
            Some(ClaudeStreamEvent::AssistantFallback { content, thinking }) => {
                if !received_thinking && !thinking.is_empty() {
                    received_thinking = true;
                    on_delta(DeltaKind::Reasoning, thinking);
                }
                if !received_content && !content.is_empty() {
                    received_content = true;
                    on_delta(DeltaKind::Content, content);
                }
                LineAction::Continue
            }
            Some(ClaudeStreamEvent::Result { fallback }) => {
                if !received_content {
                    if let Some(text) = fallback {
                        if !text.is_empty() {
                            received_content = true;
                            on_delta(DeltaKind::Content, text);
                        }
                    }
                }
                LineAction::Done
            }
            Some(ClaudeStreamEvent::Error(err)) => LineAction::Error(err),
            None => LineAction::Continue,
        },
    )
    .await?;

    if cancelled {
        return Ok(());
    }

    if !received_content && !got_done {
        return Err(anyhow!(
            "Claude Code CLI 未返回任何内容（请确认已在终端完成 `claude` 登录或检查网络代理设置）"
        ));
    }

    Ok(())
}

pub async fn stream_solve_codex<F>(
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
    stream_solve_codex_with_timeouts(
        cfg,
        screenshots,
        prior_turns,
        user_text,
        request_id,
        active_counter,
        CLI_IDLE_TIMEOUT,
        CLI_TOTAL_TIMEOUT,
        CLI_EXIT_TIMEOUT,
        on_delta,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn stream_solve_codex_with_timeouts<F>(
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
    let bin = resolve_cli_binary(&cfg.codex_cli_path, "codex")
        .ok_or_else(|| format_cli_missing_error("Codex CLI", &cfg.codex_cli_path))?;

    let (_guard, tmp_dir, image_paths) =
        prepare_temp_screenshots("ssolver_codex", request_id, screenshots)?;
    let prompt = build_codex_prompt(cfg, &image_paths, prior_turns, user_text)?;

    let mut cmd = configure_command(&bin, &cfg.codex_proxy);
    cmd.current_dir(&tmp_dir).args([
        "exec",
        "--json",
        "--skip-git-repo-check",
        "--sandbox",
        "read-only",
    ]);

    let model = cfg.codex_model.trim();
    if !model.is_empty() {
        cmd.args(["--model", model]);
    }

    for img_path in &image_paths {
        cmd.arg("--image").arg(img_path);
    }

    // Trailing `-` instructs `codex exec` to read the prompt from stdin.
    cmd.arg("-");

    let mut state = CodexStreamState::default();

    let (got_done, cancelled) = run_streaming_cli(
        "Codex CLI",
        "请先在终端运行 `codex login` 完成认证或配置 OPENAI_API_KEY",
        cmd,
        &bin,
        prompt,
        request_id,
        active_counter,
        idle_timeout,
        total_timeout,
        exit_timeout,
        |line| state.handle_line(line, &mut on_delta),
    )
    .await?;

    if cancelled {
        return Ok(());
    }

    if !state.received_any && !got_done {
        return Err(anyhow!(
            "Codex CLI 未返回任何内容（请确认已在终端完成 `codex login` 认证或检查网络代理设置）"
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_claude_stream_events_handles_text_thinking_and_result() {
        let text_delta = r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"答案："}}}"#;
        assert_eq!(
            parse_claude_stream_line(text_delta),
            Some(ClaudeStreamEvent::ContentDelta("答案：".to_string()))
        );

        let thinking_delta = r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"先分析复杂度"}}}"#;
        assert_eq!(
            parse_claude_stream_line(thinking_delta),
            Some(ClaudeStreamEvent::ThinkingDelta("先分析复杂度".to_string()))
        );

        let assistant = r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"思考"},{"type":"text","text":"最终答案"}]}}"#;
        assert_eq!(
            parse_claude_stream_line(assistant),
            Some(ClaudeStreamEvent::AssistantFallback {
                content: "最终答案".to_string(),
                thinking: "思考".to_string(),
            })
        );

        let ok_res =
            r#"{"type":"result","subtype":"success","is_error":false,"result":"最终答案"}"#;
        assert_eq!(
            parse_claude_stream_line(ok_res),
            Some(ClaudeStreamEvent::Result {
                fallback: Some("最终答案".to_string()),
            })
        );

        let err_res = r#"{"type":"result","subtype":"error","is_error":true,"result":"Authentication required"}"#;
        assert_eq!(
            parse_claude_stream_line(err_res),
            Some(ClaudeStreamEvent::Error(
                "Authentication required".to_string()
            ))
        );
    }

    #[test]
    fn parse_codex_stream_events_handles_items_deltas_and_errors() {
        let reasoning = r#"{"type":"item.completed","item":{"id":"item_0","type":"reasoning","text":"思路分析"}}"#;
        assert_eq!(
            parse_codex_stream_line(reasoning),
            Some(CodexStreamEvent::ItemSnapshot {
                item_id: "item_0".to_string(),
                is_reasoning: true,
                full_text: "思路分析".to_string(),
            })
        );

        let agent_msg = r#"{"type":"item.completed","item":{"id":"item_1","type":"agent_message","text":"O(n) 解法"}}"#;
        assert_eq!(
            parse_codex_stream_line(agent_msg),
            Some(CodexStreamEvent::ItemSnapshot {
                item_id: "item_1".to_string(),
                is_reasoning: false,
                full_text: "O(n) 解法".to_string(),
            })
        );

        let cmd_exec = r#"{"type":"item.completed","item":{"id":"item_2","type":"command_execution","command":"ls"}}"#;
        assert_eq!(parse_codex_stream_line(cmd_exec), None);

        let delta = r#"{"type":"response.output_text.delta","delta":"hello "}"#;
        assert_eq!(
            parse_codex_stream_line(delta),
            Some(CodexStreamEvent::TextDelta {
                is_reasoning: false,
                text: "hello ".to_string(),
            })
        );

        let done = r#"{"type":"turn.completed","usage":{"input_tokens":10}}"#;
        assert_eq!(
            parse_codex_stream_line(done),
            Some(CodexStreamEvent::TurnCompleted)
        );

        let failed = r#"{"type":"turn.failed","error":{"message":"Quota exceeded"}}"#;
        assert_eq!(
            parse_codex_stream_line(failed),
            Some(CodexStreamEvent::Error("Quota exceeded".to_string()))
        );
    }

    #[test]
    fn codex_stream_state_deduplicates_updated_and_completed_items() {
        let mut state = CodexStreamState::default();
        let mut out = Vec::new();
        let mut cb = |kind: DeltaKind, text: String| out.push((kind, text));

        state.handle_line(
            r#"{"type":"item.updated","item":{"id":"m1","type":"agent_message","text":"第一段"}}"#,
            &mut cb,
        );
        state.handle_line(
            r#"{"type":"item.completed","item":{"id":"m1","type":"agent_message","text":"第一段，第二段"}}"#,
            &mut cb,
        );
        state.handle_line(
            r#"{"type":"item.completed","item":{"id":"m1","type":"agent_message","text":"第一段，第二段"}}"#,
            &mut cb,
        );

        assert_eq!(
            out,
            vec![
                (DeltaKind::Content, "第一段".to_string()),
                (DeltaKind::Content, "，第二段".to_string()),
            ]
        );
    }

    #[test]
    fn prompt_builders_handle_text_only_and_followups() {
        let cfg = AppConfig::default();

        let err = build_claude_prompt(&cfg, &[], &[], Some("   ")).unwrap_err();
        assert!(err.to_string().contains("没有可用的题目截图或文字内容"));

        let text_only = build_claude_prompt(&cfg, &[], &[], Some("求两数之和的最优解")).unwrap();
        assert!(text_only.contains("本次没有截图文件"));
        assert!(text_only.contains("求两数之和的最优解"));

        let turns = vec![ConversationTurn {
            user_text: Some("原题如下".to_string()),
            reasoning: String::new(),
            answer: "第一轮答案".to_string(),
        }];
        let codex_followup = build_codex_prompt(
            &cfg,
            &[PathBuf::from("/tmp/screen_1.jpg")],
            &turns,
            Some("能再优化空间复杂度吗？"),
        )
        .unwrap();
        assert!(codex_followup.contains("--image"));
        assert!(codex_followup.contains("第 1 轮助手解答"));
        assert!(codex_followup.contains("第一轮答案"));
        assert!(codex_followup.contains("【用户最新追问】"));
    }

    #[cfg(unix)]
    mod mock_cli_tests {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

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
                "ssolver_mock_cli_{}_{}_{}",
                name,
                std::process::id(),
                nanos
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let script = dir.join("mock_cli.sh");
            std::fs::write(&script, format!("#!/usr/bin/env bash\n{body}\n")).unwrap();
            let mut perms = std::fs::metadata(&script).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&script, perms).unwrap();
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
        async fn stream_solve_claude_handles_partial_deltas() {
            let (_dir, script) = make_mock_script(
                "claude_ok",
                r#"cat >/dev/null
echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"想一想"}}}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"结论"}}}'
echo '{"type":"result","subtype":"success","is_error":false,"result":"结论"}'"#,
            );
            let cfg = AppConfig {
                claude_cli_path: script.to_string_lossy().to_string(),
                ..AppConfig::default()
            };
            let counter = Arc::new(AtomicU64::new(1));
            let mut content = String::new();
            let mut thinking = String::new();
            stream_solve_claude_with_timeouts(
                &cfg,
                &sample_shots(),
                &[],
                None,
                1,
                &counter,
                Duration::from_secs(5),
                Duration::from_secs(10),
                Duration::from_secs(2),
                |kind, delta| match kind {
                    DeltaKind::Content => content.push_str(&delta),
                    DeltaKind::Reasoning => thinking.push_str(&delta),
                },
            )
            .await
            .unwrap();
            assert_eq!(thinking, "想一想");
            assert_eq!(content, "结论");
        }

        #[tokio::test]
        async fn stream_solve_codex_handles_items_and_stdin() {
            let (_dir, script) = make_mock_script(
                "codex_ok",
                r#"cat >/dev/null
echo '{"type":"item.completed","item":{"id":"r1","type":"reasoning","text":"推理"}}'
echo '{"type":"item.completed","item":{"id":"m1","type":"agent_message","text":"代码"}}'
echo '{"type":"turn.completed"}'"#,
            );
            let cfg = AppConfig {
                codex_cli_path: script.to_string_lossy().to_string(),
                ..AppConfig::default()
            };
            let counter = Arc::new(AtomicU64::new(1));
            let mut content = String::new();
            let mut thinking = String::new();
            stream_solve_codex_with_timeouts(
                &cfg,
                &[],
                &[],
                Some("测试"),
                1,
                &counter,
                Duration::from_secs(5),
                Duration::from_secs(10),
                Duration::from_secs(2),
                |kind, delta| match kind {
                    DeltaKind::Content => content.push_str(&delta),
                    DeltaKind::Reasoning => thinking.push_str(&delta),
                },
            )
            .await
            .unwrap();
            assert_eq!(thinking, "推理");
            assert_eq!(content, "代码");
        }
    }
}
