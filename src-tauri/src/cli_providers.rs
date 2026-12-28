use crate::capture::CapturedImage;
use crate::cli_process::{
    configure_command, decode_output, format_cli_missing_error, normalize_proxy_url,
    resolve_cli_binary, run_cli_query, run_streaming_cli, write_temp_screenshots, BlockStream,
    CliModelInfo, CliRun, CliStream, CliTimeouts, LineAction,
};
use crate::cli_prompt::{build_cli_prompt, read_files_section};
use crate::config::AppConfig;
use crate::i18n::{self, tr};
use crate::llm::{multi_shot_note, ConversationTurn, DeltaKind};
use anyhow::{anyhow, Context, Result};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

const CLAUDE_LABEL: &str = "Claude Code CLI";
const CODEX_LABEL: &str = "Codex CLI";

fn claude_login_hint() -> &'static str {
    i18n::current().pick(
        "请先在终端运行 `claude` 完成登录或配置 ANTHROPIC_API_KEY",
        "run `claude` in a terminal to log in first, or set ANTHROPIC_API_KEY",
    )
}

fn codex_login_hint() -> &'static str {
    i18n::current().pick(
        "请先在终端运行 `codex login` 完成认证或配置 OPENAI_API_KEY",
        "run `codex login` in a terminal to log in first, or set OPENAI_API_KEY",
    )
}

pub fn build_claude_prompt(
    cfg: &AppConfig,
    image_paths: &[PathBuf],
    prior_turns: &[ConversationTurn],
    user_text: Option<&str>,
) -> Result<String> {
    build_cli_prompt(cfg, image_paths, prior_turns, user_text, |paths| {
        read_files_section(cfg.ui_lang(), "Read", paths)
    })
}

pub fn build_codex_prompt(
    cfg: &AppConfig,
    image_paths: &[PathBuf],
    prior_turns: &[ConversationTurn],
    user_text: Option<&str>,
) -> Result<String> {
    build_cli_prompt(cfg, image_paths, prior_turns, user_text, |paths| {
        let lang = cfg.ui_lang();
        tr!(
            in lang,
            "{}题目截图已随本请求通过 --image 参数直接附带，请仔细识别图片中的题目内容，禁止修改任何文件或执行任何 shell 命令，直接按格式输出中文 Markdown 解答。",
            "{}The screenshots of the problem are attached to this request with the --image option. Read the problem in them carefully. Do not modify any files or run any shell commands; answer directly in English Markdown, in the format above.",
            multi_shot_note(lang, paths.len())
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
    tr!(
        "claude CLI 返回未知错误",
        "claude CLI returned an unknown error"
    )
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

impl CliStream for ClaudeStreamState {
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

    fn answered(&self) -> bool {
        self.content.started()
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
                .unwrap_or_else(|| {
                    i18n::current().pick(
                        "codex CLI 返回未知错误",
                        "codex CLI returned an unknown error",
                    )
                });
            Some(CodexStreamEvent::Notice(msg.trim().to_string()))
        }
        "turn.failed" => {
            let msg = v
                .get("error")
                .and_then(|e| e.get("message").or(Some(e)))
                .and_then(|m| m.as_str())
                .or_else(|| v.get("message").and_then(|m| m.as_str()))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    i18n::current().pick("codex CLI 回合执行失败", "the turn failed")
                });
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
    content: BlockStream,
    thinking: BlockStream,
}

impl CliStream for CodexStreamState {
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
                // Either way the item is complete: deltas after it belong to the next one.
                let streamed =
                    std::mem::take(&mut self.delta_accumulated[usize::from(is_reasoning)]);
                match full_text.strip_prefix(streamed.as_str()) {
                    Some("") => {}
                    Some(suffix) if !streamed.is_empty() => on_delta(kind, block.push(suffix)),
                    _ => {
                        block.start_block();
                        on_delta(kind, block.push(&full_text));
                    }
                }
                self.emitted_snapshots.insert(key, full_text);
                LineAction::Continue
            }
            Some(CodexStreamEvent::TurnCompleted) => LineAction::Done,
            Some(CodexStreamEvent::Notice(msg)) => LineAction::Notice(msg),
            Some(CodexStreamEvent::Error(err)) => LineAction::Error(err),
            None => LineAction::Continue,
        }
    }

    fn answered(&self) -> bool {
        self.content.started()
    }
}

/// Asks Claude Code for its start-up information, which lists the models of the logged-in account.
/// No prompt follows, so this uses no quota.
const CLAUDE_INIT_REQUEST: &str = concat!(
    r#"{"type":"control_request","request_id":"models","request":{"subtype":"initialize"}}"#,
    "\n"
);

/// Reads the models from the reply to `CLAUDE_INIT_REQUEST`.
fn parse_claude_models(stdout: &str) -> Vec<CliModelInfo> {
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .filter(|v| v["type"] == "control_response")
        .find_map(|v| v["response"]["response"]["models"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        // The UI has its own "CLI default" entry, which leaves out `--model` altogether.
        .filter(|m| m["value"] != "default")
        .filter_map(|m| model_info(&m["value"], &m["displayName"]))
        .collect()
}

/// Reads the catalog printed by `codex debug models`, without the models Codex itself hides.
fn parse_codex_models(stdout: &str) -> Vec<CliModelInfo> {
    let catalog: Value = serde_json::from_str(stdout.trim()).unwrap_or_default();
    let mut models: Vec<&Value> = catalog["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["visibility"].as_str().unwrap_or("list") == "list")
        .collect();
    models.sort_by_key(|m| m["priority"].as_i64().unwrap_or(i64::MAX));
    models
        .into_iter()
        .filter_map(|m| {
            let mut info = model_info(&m["slug"], &m["display_name"])?;
            let text_only = m["input_modalities"]
                .as_array()
                .is_some_and(|kinds| !kinds.iter().any(|k| k == "image"));
            if text_only {
                let note = i18n::current().pick("（不支持识图）", " (no image input)");
                info.label.push_str(note);
            }
            Some(info)
        })
        .collect()
}

fn model_info(id: &Value, label: &Value) -> Option<CliModelInfo> {
    let id = id.as_str().map(str::trim).filter(|s| !s.is_empty())?;
    let label = label.as_str().map(str::trim).filter(|s| !s.is_empty());
    Some(CliModelInfo {
        id: id.to_string(),
        label: label.unwrap_or(id).to_string(),
    })
}

fn require_models(cli_label: &str, models: Vec<CliModelInfo>) -> Result<Vec<CliModelInfo>> {
    if models.is_empty() {
        return Err(anyhow!(tr!(
            "{cli_label} 未返回模型列表，可能是版本过旧，请升级后重试或手动填写模型 ID",
            "{cli_label} did not return a list of models. It may be too old: upgrade it and try again, or enter a model ID by hand"
        )));
    }
    Ok(models)
}

pub async fn list_claude_models(configured_path: &str, proxy: &str) -> Result<Vec<CliModelInfo>> {
    let bin = resolve_cli_binary(configured_path, "claude")
        .ok_or_else(|| format_cli_missing_error(CLAUDE_LABEL, configured_path))?;
    let mut cmd = configure_command(&bin, proxy);
    cmd.args([
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--tools",
        "",
        "--strict-mcp-config",
        "--no-session-persistence",
    ]);
    let request = Some(CLAUDE_INIT_REQUEST);
    let stdout = run_cli_query(CLAUDE_LABEL, claude_login_hint(), &bin, cmd, request).await?;
    require_models(CLAUDE_LABEL, parse_claude_models(&stdout))
}

pub async fn list_codex_models(configured_path: &str, proxy: &str) -> Result<Vec<CliModelInfo>> {
    let bin = resolve_cli_binary(configured_path, "codex")
        .ok_or_else(|| format_cli_missing_error(CODEX_LABEL, configured_path))?;
    let mut cmd = configure_command(&bin, proxy);
    cmd.args(["debug", "models"]);
    let stdout = run_cli_query(CODEX_LABEL, codex_login_hint(), &bin, cmd, None).await?;
    require_models(CODEX_LABEL, parse_codex_models(&stdout))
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
        .map_err(|_| {
            anyhow!(tr!(
                "执行 {cli_label} --version 超时",
                "{cli_label} --version timed out"
            ))
        })?
        .with_context(|| {
            tr!(
                "启动 {cli_label} 失败: {}",
                "Could not start {cli_label}: {}",
                bin.display()
            )
        })?;

    let stdout = decode_output(&output.stdout);
    let stderr = decode_output(&output.stderr);
    let combined = if stdout.trim().is_empty() {
        stderr.trim()
    } else {
        stdout.trim()
    };

    if !output.status.success() {
        return Err(anyhow!(tr!(
            "{cli_label} 返回异常状态 (exit {:?}): {}",
            "{cli_label} failed (exit {:?}): {}",
            output.status.code(),
            combined.chars().take(220).collect::<String>()
        )));
    }

    let ready = i18n::current().pick("已就绪", "ready");
    let version_line = combined.lines().next().unwrap_or(ready).trim();
    let model_note = if model.trim().is_empty() {
        tr!("默认模型", "default model")
    } else {
        tr!("模型: {}", "model: {}", model.trim())
    };
    let proxy_note = normalize_proxy_url(proxy)
        .map(|p| tr!("，代理: {p}", ", proxy: {p}"))
        .unwrap_or_default();

    Ok(tr!(
        "本机 {cli_label} 可用 ({version_line}) · {model_note} · {}{proxy_note}",
        "The local {cli_label} works ({version_line}) · {model_note} · {}{proxy_note}",
        bin.display()
    ))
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

#[allow(clippy::too_many_arguments)]
pub async fn stream_solve_claude(
    cfg: &AppConfig,
    screenshots: &[CapturedImage],
    prior_turns: &[ConversationTurn],
    user_text: Option<&str>,
    request_id: u64,
    active_counter: &AtomicU64,
    timeouts: CliTimeouts,
    on_delta: impl FnMut(DeltaKind, String),
) -> Result<()> {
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

    let run = CliRun {
        label: CLAUDE_LABEL,
        login_hint: claude_login_hint(),
        bin: &bin,
        cmd,
        stdin: Some(prompt),
        request_id,
        active_counter,
        timeouts,
    };
    run_streaming_cli(run, ClaudeStreamState::default(), on_delta).await
}

#[allow(clippy::too_many_arguments)]
pub async fn stream_solve_codex(
    cfg: &AppConfig,
    screenshots: &[CapturedImage],
    prior_turns: &[ConversationTurn],
    user_text: Option<&str>,
    request_id: u64,
    active_counter: &AtomicU64,
    timeouts: CliTimeouts,
    on_delta: impl FnMut(DeltaKind, String),
) -> Result<()> {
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

    let run = CliRun {
        label: CODEX_LABEL,
        login_hint: codex_login_hint(),
        bin: &bin,
        cmd,
        stdin: Some(prompt),
        request_id,
        active_counter,
        timeouts,
    };
    run_streaming_cli(run, CodexStreamState::default(), on_delta).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(models: &[CliModelInfo]) -> Vec<&str> {
        models.iter().map(|m| m.id.as_str()).collect()
    }

    #[test]
    fn parse_claude_models_reads_the_initialize_reply() {
        let out = r#"{"type":"system","subtype":"hook_started"}
{"type":"control_response","response":{"subtype":"success","request_id":"models","response":{"commands":[],"models":[{"value":"default","displayName":"Default (recommended)"},{"value":"opus","displayName":"Opus 5.6"},{"value":"claude-opus-5-5"}]}}}
"#;
        let models = parse_claude_models(out);
        assert_eq!(ids(&models), ["opus", "claude-opus-5-5"]);
        assert_eq!(models[0].label, "Opus 5.6");
        assert_eq!(models[1].label, "claude-opus-5-5");

        let refused = r#"{"type":"control_response","response":{"subtype":"error","error":"x"}}"#;
        assert!(parse_claude_models(refused).is_empty());
        assert!(parse_claude_models("not json").is_empty());
    }

    #[test]
    fn parse_codex_models_sorts_and_skips_hidden_ones() {
        let out = r#"{"models":[
            {"slug":"gpt-b","display_name":"GPT-B","visibility":"list","priority":2,"input_modalities":["text"]},
            {"slug":"gpt-review","display_name":"Review","visibility":"hide","priority":0},
            {"slug":"gpt-a","display_name":"GPT-A","visibility":"list","priority":1,"input_modalities":["text","image"]}
        ]}"#;
        let models = parse_codex_models(out);
        assert_eq!(ids(&models), ["gpt-a", "gpt-b"]);
        assert_eq!(models[0].label, "GPT-A");
        assert_eq!(models[1].label, "GPT-B（不支持识图）");
        assert!(parse_codex_models("").is_empty());
        assert!(parse_codex_models("{}").is_empty());
    }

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
    fn codex_deltas_after_a_complete_message_start_a_new_one() {
        // The complete text may differ from what its deltas added up to.
        for (complete, shown) in [
            ("第一段", "第一段"),
            ("第一段。", "第一段。"),
            ("改写后的第一段", "第一段\n\n改写后的第一段"),
        ] {
            let mut state = CodexStreamState::default();
            let mut out = String::new();
            for line in [
                r#"{"type":"item.delta","delta":"第一"}"#.to_string(),
                r#"{"type":"item.delta","delta":"段"}"#.to_string(),
                format!(
                    r#"{{"type":"item.completed","item":{{"id":"m1","type":"agent_message","text":"{complete}"}}}}"#
                ),
                r###"{"type":"item.delta","delta":"## 第"}"###.to_string(),
                r#"{"type":"item.delta","delta":"二段"}"#.to_string(),
            ] {
                state.handle_line(&line, &mut |_, text| out.push_str(&text));
            }
            assert_eq!(out, format!("{shown}\n\n## 第二段"));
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

        use crate::cli_process::mock::{make_mock_script, sample_shots, timeouts};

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
            let counter = AtomicU64::new(1);
            let mut content = String::new();
            let mut thinking = String::new();
            stream_solve_claude(
                &cfg,
                &sample_shots(),
                &[],
                None,
                1,
                &counter,
                timeouts(Duration::from_secs(5)),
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
            let counter = AtomicU64::new(1);
            let mut content = String::new();
            let mut thinking = String::new();
            stream_solve_codex(
                &cfg,
                &[],
                &[],
                Some("测试"),
                1,
                &counter,
                timeouts(Duration::from_secs(5)),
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
            let counter = AtomicU64::new(1);
            let mut content = String::new();
            let res = stream_solve_claude(
                &cfg,
                &sample_shots(),
                &[],
                None,
                1,
                &counter,
                timeouts(idle),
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
            let counter = AtomicU64::new(1);
            let mut content = String::new();
            let res = stream_solve_codex(
                &cfg,
                &sample_shots(),
                &[],
                None,
                1,
                &counter,
                timeouts(Duration::from_secs(5)),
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

        #[tokio::test]
        async fn claude_models_are_listed_without_sending_a_prompt() {
            // Only answers when the initialize request is all that arrives on stdin.
            let (_dir, script) = make_mock_script(
                "claude_models",
                r#"input=$(cat)
[ "$(printf '%s\n' "$input" | wc -l)" = 1 ] || exit 1
case "$input" in *'"subtype":"initialize"'*) ;; *) exit 1 ;; esac
echo '{"type":"control_response","response":{"response":{"models":[{"value":"sonnet","displayName":"Sonnet"}]}}}'"#,
            );
            let models = list_claude_models(&script.to_string_lossy(), "")
                .await
                .unwrap();
            assert_eq!(ids(&models), ["sonnet"]);
        }

        #[tokio::test]
        async fn codex_without_a_model_catalog_asks_for_an_upgrade() {
            let (_dir, script) = make_mock_script(
                "codex_old",
                r#"[ "$*" = "debug models" ] || exit 0
echo "error: unrecognized subcommand 'models'" >&2
exit 2"#,
            );
            let err = list_codex_models(&script.to_string_lossy(), "")
                .await
                .unwrap_err();
            assert!(err.to_string().contains("版本过旧"), "{err}");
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
            let counter = AtomicU64::new(1);
            let task = tokio::spawn(async move {
                let limits = timeouts(Duration::from_secs(10));
                stream_solve_claude(
                    &cfg,
                    &sample_shots(),
                    &[],
                    None,
                    1,
                    &counter,
                    limits,
                    |_, _| {},
                )
                .await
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
