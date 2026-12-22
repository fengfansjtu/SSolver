use crate::agy::{configure_command, normalize_proxy_url, resolve_cli_binary};
use crate::capture::CapturedImage;
use crate::cli_process::{write_temp_screenshots, ProcessTree, DONE_EXIT_GRACE};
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
use tokio::process::{Child, Command};

const CLI_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const CLI_TOTAL_TIMEOUT: Duration = Duration::from_secs(180);
const CLI_EXIT_TIMEOUT: Duration = Duration::from_secs(10);

const CLAUDE_LABEL: &str = "Claude Code CLI";
const CLAUDE_LOGIN_HINT: &str = "请先在终端运行 `claude` 完成登录或配置 ANTHROPIC_API_KEY";
const CODEX_LABEL: &str = "Codex CLI";
const CODEX_LOGIN_HINT: &str = "请先在终端运行 `codex login` 完成认证或配置 OPENAI_API_KEY";

enum LineAction {
    Continue,
    /// A problem the CLI may still recover from; only reported if the run then fails.
    Notice(String),
    Done,
    Error(String),
}

/// Text of one kind (answer or thinking) as it is forwarded to the UI. Agent CLIs often send
/// several messages per run ("let me read the screenshot", then the answer); without a blank line
/// between them the second one's leading `## ` would no longer start a line.
#[derive(Default)]
struct BlockStream {
    /// Newlines at the end of the forwarded text; None while nothing was forwarded.
    trailing_newlines: Option<usize>,
    at_boundary: bool,
}

impl BlockStream {
    fn started(&self) -> bool {
        self.trailing_newlines.is_some()
    }

    /// The next text belongs to a new message.
    fn start_block(&mut self) {
        self.at_boundary = self.started();
    }

    /// Returns `text` with the separator it needs in front.
    fn push(&mut self, text: &str) -> String {
        let before = self.trailing_newlines.unwrap_or(0);
        let mut out = String::new();
        if std::mem::take(&mut self.at_boundary) {
            out.push_str(&"\n".repeat(2usize.saturating_sub(before)));
        }
        out.push_str(text);
        let trailing = out.len() - out.trim_end_matches('\n').len();
        self.trailing_newlines = Some(if trailing == out.len() {
            before + trailing
        } else {
            trailing
        });
        out
    }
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
    /// The model starts a tool call: text after it is a new message.
    ToolUseStart,
    ThinkingStart,
    AssistantFallback {
        content: String,
        thinking: String,
    },
    Result {
        fallback: Option<String>,
    },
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
            match ev.get("type").and_then(|t| t.as_str())? {
                "content_block_delta" => {}
                "content_block_start" => {
                    let block_type = ev.get("content_block")?.get("type")?.as_str()?;
                    return match block_type {
                        "tool_use" | "server_tool_use" => Some(ClaudeStreamEvent::ToolUseStart),
                        "thinking" => Some(ClaudeStreamEvent::ThinkingStart),
                        _ => None,
                    };
                }
                _ => return None,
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
                || v.get("subtype")
                    .and_then(|s| s.as_str())
                    .is_some_and(|s| s.starts_with("error"));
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

#[derive(Default)]
struct ClaudeStreamState {
    content: BlockStream,
    thinking: BlockStream,
    /// Deltas received since the last `assistant` event, which repeats them in full.
    streamed_content: String,
    streamed_thinking: String,
}

impl ClaudeStreamState {
    fn handle_line(
        &mut self,
        line: &str,
        on_delta: &mut impl FnMut(DeltaKind, String),
    ) -> LineAction {
        match parse_claude_stream_line(line) {
            Some(ClaudeStreamEvent::ContentDelta(delta)) => {
                self.streamed_content.push_str(&delta);
                on_delta(DeltaKind::Content, self.content.push(&delta));
            }
            Some(ClaudeStreamEvent::ThinkingDelta(delta)) => {
                self.streamed_thinking.push_str(&delta);
                on_delta(DeltaKind::Reasoning, self.thinking.push(&delta));
            }
            Some(ClaudeStreamEvent::ToolUseStart) => self.content.start_block(),
            Some(ClaudeStreamEvent::ThinkingStart) => self.thinking.start_block(),
            Some(ClaudeStreamEvent::AssistantFallback { content, thinking }) => {
                let streamed = std::mem::take(&mut self.streamed_thinking);
                if let Some(rest) = unstreamed_part(&mut self.thinking, &streamed, &thinking) {
                    on_delta(DeltaKind::Reasoning, rest);
                }
                let streamed = std::mem::take(&mut self.streamed_content);
                if let Some(rest) = unstreamed_part(&mut self.content, &streamed, &content) {
                    on_delta(DeltaKind::Content, rest);
                }
            }
            Some(ClaudeStreamEvent::Result { fallback }) => {
                if let Some(text) = fallback.filter(|_| !self.content.started()) {
                    on_delta(DeltaKind::Content, self.content.push(&text));
                }
                return LineAction::Done;
            }
            Some(ClaudeStreamEvent::Error(err)) => return LineAction::Error(err),
            None => {}
        }
        LineAction::Continue
    }
}

/// What a complete message adds to the deltas already forwarded for it: all of it when none were
/// (the CLI fell back to a non-streaming request), otherwise only a missing tail.
fn unstreamed_part(block: &mut BlockStream, streamed: &str, full: &str) -> Option<String> {
    let rest = full.strip_prefix(streamed).filter(|r| !r.is_empty())?;
    if streamed.is_empty() {
        block.start_block();
    }
    Some(block.push(rest))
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
    /// Codex also reports each automatic reconnect ("Reconnecting... 1/4") as an `error` event and
    /// then carries on; only `turn.failed` means the turn is lost.
    Notice(String),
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
            Some(CodexStreamEvent::Notice(msg.trim().to_string()))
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
    content: BlockStream,
    thinking: BlockStream,
}

impl CodexStreamState {
    fn handle_line(
        &mut self,
        line: &str,
        on_delta: &mut impl FnMut(DeltaKind, String),
    ) -> LineAction {
        match parse_codex_stream_line(line) {
            Some(CodexStreamEvent::TextDelta { is_reasoning, text }) => {
                let (kind, block) = if is_reasoning {
                    (DeltaKind::Reasoning, &mut self.thinking)
                } else {
                    (DeltaKind::Content, &mut self.content)
                };
                let delta_buf = &mut self.delta_accumulated[usize::from(is_reasoning)];
                if delta_buf.is_empty() {
                    block.start_block();
                }
                delta_buf.push_str(&text);
                on_delta(kind, block.push(&text));
                LineAction::Continue
            }
            Some(CodexStreamEvent::ItemSnapshot {
                item_id,
                is_reasoning,
                full_text,
            }) => {
                let key = (item_id, is_reasoning);
                let (kind, block) = if is_reasoning {
                    (DeltaKind::Reasoning, &mut self.thinking)
                } else {
                    (DeltaKind::Content, &mut self.content)
                };

                if let Some(prev) = self.emitted_snapshots.get(&key) {
                    if let Some(suffix) = full_text.strip_prefix(prev.as_str()) {
                        if !suffix.is_empty() {
                            on_delta(kind, block.push(suffix));
                        }
                    } else {
                        block.start_block();
                        on_delta(kind, block.push(&full_text));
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
                        on_delta(kind, block.push(suffix));
                    }
                    delta_buf.clear();
                    self.snapshot_from_delta.insert(key.clone());
                    self.emitted_snapshots.insert(key, full_text);
                    return LineAction::Continue;
                }

                block.start_block();
                on_delta(kind, block.push(&full_text));
                self.emitted_snapshots.insert(key, full_text);
                LineAction::Continue
            }
            Some(CodexStreamEvent::TurnCompleted) => LineAction::Done,
            Some(CodexStreamEvent::Notice(msg)) => LineAction::Notice(msg),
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
    if lower.contains("unknown option") || lower.contains("unexpected argument") {
        return anyhow!(
            "{cli_label} 版本过旧，不支持所需参数，请升级后重试（{}）",
            raw.trim().chars().take(180).collect::<String>()
        );
    }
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
    ProcessTree::prepare(&mut cmd);

    let mut child = cmd
        .spawn()
        .with_context(|| format!("启动本机 {cli_label} 失败: {}", bin.display()))?;
    // Declared after `child` so that it is dropped first when the task is aborted: the tree has to
    // be killed before its leader is reaped.
    let mut tree = ProcessTree::attach(&child);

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
    let mut last_notice: Option<String> = None;
    let deadline = tokio::time::Instant::now() + total_timeout;

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            terminate(&mut child, &mut tree).await;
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
                terminate(&mut child, &mut tree).await;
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
            terminate(&mut child, &mut tree).await;
            return Ok((false, true));
        }

        match on_line(&line) {
            LineAction::Continue => {}
            LineAction::Notice(msg) => last_notice = Some(msg),
            LineAction::Done => {
                // The answer is final: do not wait for EOF, which a helper process that inherited
                // the pipe can hold back until the idle timeout turns it into an error.
                got_done = true;
                break;
            }
            LineAction::Error(err) => {
                terminate(&mut child, &mut tree).await;
                return Err(anyhow!("{cli_label} 执行失败：{err}"));
            }
        }
    }

    let exit_limit = if got_done {
        DONE_EXIT_GRACE.min(exit_timeout)
    } else {
        exit_timeout
    };
    let status = match tokio::time::timeout(exit_limit, child.wait()).await {
        Ok(res) => {
            tree.release();
            res.with_context(|| format!("等待 {cli_label} 退出失败"))?
        }
        Err(_) => {
            terminate(&mut child, &mut tree).await;
            if got_done {
                return Ok((true, false));
            }
            return Err(anyhow!(
                "{cli_label} 进程未在 {}s 内退出，已终止",
                exit_timeout.as_secs()
            ));
        }
    };

    if active_counter.load(Ordering::SeqCst) != request_id {
        return Ok((got_done, true));
    }
    if got_done {
        return Ok((true, false));
    }

    if !status.success() {
        // Bounded: a process the CLI left behind can keep stderr open indefinitely.
        let stderr_text = tokio::time::timeout(Duration::from_secs(2), stderr_task)
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or_default();
        let detail = match last_notice {
            Some(notice) => format!("{notice}\n{stderr_text}"),
            None => stderr_text,
        };
        return Err(friendly_cli_error(
            cli_label,
            login_hint,
            &detail,
            status.code(),
        ));
    }
    if let Some(notice) = last_notice {
        return Err(anyhow!("{cli_label} 执行失败：{notice}"));
    }

    Ok((false, false))
}

async fn terminate(child: &mut Child, tree: &mut ProcessTree) {
    tree.kill();
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
}

/// A run only counts as finished when the CLI said so and an actual answer arrived.
fn check_cli_answer(
    cli_label: &str,
    login_hint: &str,
    received_answer: bool,
    got_done: bool,
) -> Result<()> {
    match (received_answer, got_done) {
        (true, true) => Ok(()),
        (true, false) => Err(anyhow!(
            "{cli_label} 响应中断：未收到完成事件，上面的答案可能不完整，可点「重生成」重试"
        )),
        (false, true) => Err(anyhow!(
            "{cli_label} 没有给出最终答案，可点「重生成」重试或更换模型"
        )),
        (false, false) => Err(anyhow!(
            "{cli_label} 未返回任何内容（{login_hint}，或检查网络代理设置）"
        )),
    }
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

    let (tmp_dir, image_paths) = write_temp_screenshots("claude", screenshots)?;
    let prompt = build_claude_prompt(cfg, &image_paths, prior_turns, user_text)?;

    let mut cmd = configure_command(&bin, &cfg.claude_proxy);
    cmd.current_dir(tmp_dir.path()).args([
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        // Screenshots are untrusted input, so no tool that could act on instructions in them:
        // `Read` alone, and without `--allowedTools` it only reaches the working directory.
        "--tools",
        if image_paths.is_empty() { "" } else { "Read" },
        "--strict-mcp-config",
        // Session transcripts would keep a copy of every screenshot.
        "--no-session-persistence",
    ]);

    let model = cfg.claude_model.trim();
    if !model.is_empty() {
        cmd.args(["--model", model]);
    }

    let mut state = ClaudeStreamState::default();

    let (got_done, cancelled) = run_streaming_cli(
        CLAUDE_LABEL,
        CLAUDE_LOGIN_HINT,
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
    check_cli_answer(
        CLAUDE_LABEL,
        CLAUDE_LOGIN_HINT,
        state.content.started(),
        got_done,
    )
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

    let (tmp_dir, image_paths) = write_temp_screenshots("codex", screenshots)?;
    let prompt = build_codex_prompt(cfg, &image_paths, prior_turns, user_text)?;

    let mut cmd = configure_command(&bin, &cfg.codex_proxy);
    cmd.current_dir(tmp_dir.path()).args([
        "exec",
        "--json",
        "--skip-git-repo-check",
        "--sandbox",
        "read-only",
        // Session files would keep a copy of every screenshot.
        "--ephemeral",
    ]);

    let model = cfg.codex_model.trim();
    if !model.is_empty() {
        cmd.args(["--model", model]);
    }

    for img_path in &image_paths {
        cmd.arg("--image").arg(img_path);
    }

    // `-` makes `codex exec` read the prompt from stdin. `--image` takes any number of values, so
    // without the `--` it would swallow the `-` as one more image path.
    cmd.args(["--", "-"]);

    let mut state = CodexStreamState::default();

    let (got_done, cancelled) = run_streaming_cli(
        CODEX_LABEL,
        CODEX_LOGIN_HINT,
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
    check_cli_answer(
        CODEX_LABEL,
        CODEX_LOGIN_HINT,
        state.content.started(),
        got_done,
    )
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

    fn collect_claude(lines: &[&str]) -> (String, String) {
        let mut state = ClaudeStreamState::default();
        let (mut content, mut thinking) = (String::new(), String::new());
        for line in lines {
            state.handle_line(line, &mut |kind, text| match kind {
                DeltaKind::Content => content.push_str(&text),
                DeltaKind::Reasoning => thinking.push_str(&text),
            });
        }
        (content, thinking)
    }

    const CLAUDE_TOOL_START: &str = r#"{"type":"stream_event","event":{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"t1","name":"Read","input":{}}}}"#;

    #[test]
    fn claude_answer_after_a_tool_call_starts_on_its_own_line() {
        let (content, _) = collect_claude(&[
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"我先读取截图。"}}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"我先读取截图。"}]}}"#,
            CLAUDE_TOOL_START,
            r###"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"## 1. "}}}"###,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"答案"}}}"#,
            r###"{"type":"assistant","message":{"content":[{"type":"text","text":"## 1. 答案"}]}}"###,
            r###"{"type":"result","subtype":"success","is_error":false,"result":"## 1. 答案"}"###,
        ]);
        assert_eq!(content, "我先读取截图。\n\n## 1. 答案");
    }

    #[test]
    fn claude_message_without_deltas_is_still_forwarded() {
        // The CLI retries a broken stream as one non-streaming request, so the final answer can
        // arrive as a complete `assistant` message only, or complete a half-streamed one.
        let (content, _) = collect_claude(&[
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"看图"}}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"看图"}]}}"#,
            CLAUDE_TOOL_START,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"答案 B"}]}}"#,
        ]);
        assert_eq!(content, "看图\n\n答案 B");

        let (content, _) = collect_claude(&[
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"int main() {"}}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"int main() {}"}]}}"#,
        ]);
        assert_eq!(content, "int main() {}");
    }

    #[test]
    fn claude_error_subtypes_are_errors() {
        let line = r#"{"type":"result","subtype":"error_during_execution","is_error":false,"errors":["boom"]}"#;
        assert_eq!(
            parse_claude_stream_line(line),
            Some(ClaudeStreamEvent::Error("boom".to_string()))
        );
    }

    #[test]
    fn block_stream_only_adds_the_missing_newlines() {
        let mut block = BlockStream::default();
        block.start_block();
        assert_eq!(block.push("a\n"), "a\n");
        block.start_block();
        assert_eq!(block.push("b"), "\nb");
        assert_eq!(block.push("\n"), "\n");
        assert_eq!(block.push("\n"), "\n");
        block.start_block();
        assert_eq!(block.push("c"), "c");
    }

    #[test]
    fn outdated_cli_gets_an_upgrade_hint() {
        for raw in [
            "error: unknown option '--tools'",
            "error: unexpected argument '--ephemeral' found",
        ] {
            let msg = friendly_cli_error("X", "请登录", raw, Some(1)).to_string();
            assert!(msg.contains("版本过旧"), "{msg}");
        }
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
            let source = dir.join("source.txt");
            std::fs::write(&source, format!("#!/usr/bin/env bash\n{body}\n")).unwrap();
            // Let another process write the executable: a write handle opened here can leak into a
            // child that a parallel test forks, and running the script then fails with ETXTBSY.
            let script = dir.join("mock_cli.sh");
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

        const CLAUDE_TEXT: &str = r#"echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"int main() {"}}}'"#;
        const CLAUDE_RESULT: &str =
            r#"echo '{"type":"result","subtype":"success","is_error":false,"result":""}'"#;

        async fn run_claude(name: &str, body: &str, idle: Duration) -> (Result<()>, String) {
            let (_dir, script) = make_mock_script(name, &format!("cat >/dev/null\n{body}"));
            let cfg = AppConfig {
                claude_cli_path: script.to_string_lossy().to_string(),
                ..AppConfig::default()
            };
            let counter = Arc::new(AtomicU64::new(1));
            let mut content = String::new();
            let res = stream_solve_claude_with_timeouts(
                &cfg,
                &sample_shots(),
                &[],
                None,
                1,
                &counter,
                idle,
                Duration::from_secs(20),
                Duration::from_secs(5),
                |kind, delta| {
                    if kind == DeltaKind::Content {
                        content.push_str(&delta);
                    }
                },
            )
            .await;
            (res, content)
        }

        async fn run_codex(name: &str, body: &str) -> (Result<()>, String) {
            let (_dir, script) = make_mock_script(name, &format!("cat >/dev/null\n{body}"));
            let cfg = AppConfig {
                codex_cli_path: script.to_string_lossy().to_string(),
                ..AppConfig::default()
            };
            let counter = Arc::new(AtomicU64::new(1));
            let mut content = String::new();
            let res = stream_solve_codex_with_timeouts(
                &cfg,
                &sample_shots(),
                &[],
                None,
                1,
                &counter,
                Duration::from_secs(5),
                Duration::from_secs(20),
                Duration::from_secs(5),
                |kind, delta| {
                    if kind == DeltaKind::Content {
                        content.push_str(&delta);
                    }
                },
            )
            .await;
            (res, content)
        }

        #[tokio::test]
        async fn claude_answer_without_result_event_is_reported_as_cut_off() {
            let (res, content) = run_claude("cut", CLAUDE_TEXT, Duration::from_secs(5)).await;
            assert_eq!(content, "int main() {", "{res:?}");
            assert!(res.unwrap_err().to_string().contains("响应中断"));
        }

        #[tokio::test]
        async fn claude_result_without_answer_is_an_error() {
            let (res, content) = run_claude("blank", CLAUDE_RESULT, Duration::from_secs(5)).await;
            assert!(content.is_empty());
            assert!(res.unwrap_err().to_string().contains("没有给出最终答案"));
        }

        /// A helper started by the CLI inherits its pipes and outlives it, or the CLI itself hangs
        /// after answering: the finished answer must be reported as finished, and promptly.
        #[tokio::test]
        async fn finished_answer_is_not_held_back_by_lingering_processes() {
            for (name, linger) in [
                ("linger_self", "sleep 30"),
                ("linger_both", "sleep 30 &"),
                ("linger_stderr", "sleep 30 >/dev/null &"),
            ] {
                let started = std::time::Instant::now();
                let body = format!("{CLAUDE_TEXT}\n{CLAUDE_RESULT}\n{linger}");
                let (res, content) = run_claude(name, &body, Duration::from_secs(10)).await;
                assert!(res.is_ok(), "{name}: {res:?}");
                assert_eq!(content, "int main() {");
                assert!(started.elapsed() < Duration::from_secs(8), "{name}");
            }
        }

        #[tokio::test]
        async fn codex_survives_a_reconnect_notice() {
            let (res, content) = run_codex(
                "reconnect",
                r#"echo '{"type":"error","message":"Reconnecting... 1/4 (stream disconnected)"}'
sleep 0.1
echo '{"type":"item.completed","item":{"id":"i1","type":"agent_message","text":"答案"}}'
echo '{"type":"turn.completed"}'"#,
            )
            .await;
            res.unwrap();
            assert_eq!(content, "答案");
        }

        #[tokio::test]
        async fn codex_reports_the_last_notice_when_the_run_fails() {
            for (name, exit) in [("notice_exit1", 1), ("notice_exit0", 0)] {
                let body = format!(
                    r#"echo '{{"type":"error","message":"usage limit reached"}}'
exit {exit}"#
                );
                let (res, _) = run_codex(name, &body).await;
                let msg = res.unwrap_err().to_string();
                assert!(msg.contains("usage limit reached"), "{msg}");
            }
        }

        #[tokio::test]
        async fn codex_messages_are_separated_and_prompt_marker_is_not_an_image() {
            // Echoes its last two arguments back so the command line is covered as well.
            let (res, content) = run_codex(
                "separate",
                r###"echo '{"type":"item.completed","item":{"id":"i1","type":"agent_message","text":"我先看图。"}}'
echo '{"type":"item.completed","item":{"id":"i2","type":"agent_message","text":"## 1. 答案"}}'
echo "{\"type\":\"item.completed\",\"item\":{\"id\":\"i3\",\"type\":\"agent_message\",\"text\":\"args: ${*: -2}\"}}"
echo '{"type":"turn.completed"}'"###,
            )
            .await;
            res.unwrap();
            assert_eq!(content, "我先看图。\n\n## 1. 答案\n\nargs: -- -");
        }

        #[tokio::test]
        async fn claude_gets_no_tool_besides_read() {
            let echo_args = r#"echo "{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"$(printf '[%s]' "$@")\"}""#;
            let (res, args) = run_claude("args", echo_args, Duration::from_secs(5)).await;
            res.unwrap();
            assert!(
                args.contains("[--tools][Read][--strict-mcp-config]"),
                "{args}"
            );
            assert!(args.contains("[--no-session-persistence]"), "{args}");
            assert!(!args.contains("allowedTools"), "{args}");
        }

        #[cfg(target_os = "linux")]
        fn is_running(pid: i32) -> bool {
            // A killed process stays visible as a zombie until its new parent reaps it.
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|s| s.rsplit_once(") ").map(|(_, rest)| !rest.starts_with('Z')))
                .unwrap_or(false)
        }

        /// `codex` from npm is a node launcher around the real binary; stopping has to end both.
        #[cfg(target_os = "linux")]
        #[tokio::test]
        async fn aborting_a_run_kills_the_whole_process_tree() {
            let (dir, script) = make_mock_script(
                "tree",
                r#"sleep 30 &
cd "$(dirname "$0")" && echo $! >pid.tmp && mv pid.tmp grandchild.pid
wait"#,
            );
            let pid_file = dir.0.join("grandchild.pid");
            let cfg = AppConfig {
                claude_cli_path: script.to_string_lossy().to_string(),
                ..AppConfig::default()
            };
            let counter = Arc::new(AtomicU64::new(1));
            let task = tokio::spawn(async move {
                stream_solve_claude(&cfg, &sample_shots(), &[], None, 1, &counter, |_, _| {}).await
            });

            let mut pid = None;
            for _ in 0..200 {
                if let Ok(text) = std::fs::read_to_string(&pid_file) {
                    pid = text.trim().parse::<i32>().ok();
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            let pid = pid.expect("mock CLI should start its helper");
            assert!(is_running(pid));

            task.abort();
            let _ = task.await;
            for _ in 0..80 {
                if !is_running(pid) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            panic!("helper process {pid} survived the abort");
        }
    }
}
