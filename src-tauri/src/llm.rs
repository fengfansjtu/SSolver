use crate::capture::CapturedImage;
use crate::cli_process::normalize_proxy_url;
use crate::config::AppConfig;
use anyhow::{anyhow, Context, Result};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Read timeout between two chunks of the response body. Deliberately not a total-request timeout:
/// long answers from slow/reasoning models can legitimately stream for several minutes.
const STREAM_READ_TIMEOUT: Duration = Duration::from_secs(120);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const TEST_TIMEOUT: Duration = Duration::from_secs(20);
/// The connection test asks the model for a real answer, which a reasoning model or a local model
/// that still has to be loaded takes a while to give.
const PROBE_TIMEOUT: Duration = Duration::from_secs(60);
/// Cap on the non-SSE body we keep around for the "proxy ignored stream=true" fallback.
const MAX_NON_SSE_BODY: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseEvent {
    Content(String),
    Reasoning(String),
    Finish(String),
    Error(String),
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeltaKind {
    Content,
    Reasoning,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConversationTurn {
    /// None for the automatic screenshot-solve turn; Some(...) for manual text or follow-up.
    pub user_text: Option<String>,
    pub answer: String,
    pub reasoning: String,
}

impl DeltaKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DeltaKind::Content => "content",
            DeltaKind::Reasoning => "reasoning",
        }
    }
}

/// Built for every solve rather than shared: the environment / system proxy is read when a client
/// is created, and people switch it on and off while the overlay keeps running.
fn http_client(cfg: &AppConfig) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(STREAM_READ_TIMEOUT);
    if is_local_endpoint(&cfg.api_base_url) {
        builder = builder.no_proxy();
    } else if let Some(url) = normalize_proxy_url(&cfg.api_proxy) {
        let proxy = reqwest::Proxy::all(&url)
            .with_context(|| format!("代理地址无效: {url}"))?
            .no_proxy(reqwest::NoProxy::from_env());
        builder = builder.proxy(proxy);
    }
    builder.build().context("Failed to build HTTP client")
}

/// Request fields that some models reject with HTTP 400, e.g. reasoning models only accept the
/// default `temperature`. They are left out once the server has complained about them.
const OPTIONAL_PARAMS: [&str; 2] = ["temperature", "max_tokens"];

/// `(url, model, field)` combinations known to be rejected, so that only the first solve pays for
/// the extra round trip.
static REJECTED_PARAMS: Mutex<Vec<(String, String, &'static str)>> = Mutex::new(Vec::new());

/// Sends a chat completion request and returns the successful response.
async fn post_chat(
    client: &reqwest::Client,
    cfg: &AppConfig,
    mut payload: Value,
    timeout: Option<Duration>,
) -> Result<reqwest::Response> {
    let url = build_chat_completions_url(&cfg.api_base_url);
    let model = cfg.model.trim();
    let api_key = cfg.resolved_api_key();
    let key = |param| (url.clone(), model.to_string(), param);

    if let (Ok(rejected), Some(fields)) = (REJECTED_PARAMS.lock(), payload.as_object_mut()) {
        fields.retain(|name, _| !rejected.iter().any(|r| *r == key(r.2) && r.2 == name));
    }

    let mut dropped = Vec::new();
    loop {
        let mut req = client.post(&url).json(&payload);
        if !api_key.is_empty() {
            req = req.bearer_auth(&api_key);
        }
        if let Some(limit) = timeout {
            req = req.timeout(limit);
        }
        let resp = req
            .send()
            .await
            .with_context(|| format!("请求模型接口失败: {url}"))?;
        let status = resp.status();
        if status.is_success() {
            if let Ok(mut rejected) = REJECTED_PARAMS.lock() {
                rejected.extend(dropped.into_iter().map(key));
            }
            return Ok(resp);
        }

        let body = resp.text().await.unwrap_or_default();
        let blamed = OPTIONAL_PARAMS
            .into_iter()
            .find(|p| payload.get(p).is_some() && body.contains(p));
        match (status.as_u16(), blamed, payload.as_object_mut()) {
            (400 | 422, Some(param), Some(fields)) => {
                fields.remove(param);
                dropped.push(param);
            }
            _ => {
                let preview: String = body.chars().take(400).collect();
                let what = if status == reqwest::StatusCode::UNAUTHORIZED {
                    "鉴权失败"
                } else {
                    "模型接口返回错误"
                };
                return Err(anyhow!("{what} HTTP {status}: {preview}"));
            }
        }
    }
}

pub fn build_chat_completions_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/chat/completions")
    }
}

pub fn build_models_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if let Some(prefix) = trimmed.strip_suffix("/chat/completions") {
        format!("{prefix}/models")
    } else {
        format!("{trimmed}/models")
    }
}

pub fn build_system_prompt(language: &str, extra_instruction: &str) -> String {
    let lang = if language.trim().is_empty() {
        "C++"
    } else {
        language.trim()
    };

    let mut prompt = format!(
        "你是一位精通算法竞赛与计算机笔试/面试题的助教。用户会给你发来题目屏幕截图（可能是同一道长题目的多张分段截屏）或直接输入题目文字，也可能在已有解答基础上继续追问。\n\
请自动定位并忽略浏览器标签栏、桌面背景、侧边栏或无关窗口，只聚焦题目本身及用户的具体要求。\n\n\
请先判断题目类型，并严格按对应格式以简洁、准确的 Markdown 输出：\n\n\
【情况 A：如果是编程 / 算法实现题】\n\
（若为 LeetCode 类核心代码模式，请保留对应函数/类签名；若为 ACM/OI 完整输入输出模式，请给出包含 main 函数与快速 I/O 的完整程序）\n\
## 1. 题目理解与关键约束\n\
简述题意、输入输出及数据规模边界（若截图中某部分模糊或缺失，请明确指出）。\n\n\
## 2. 解题思路\n\
分步说明核心算法/数据结构选择及正确性要点，如有常见坑或边界情况一并点明。\n\n\
## 3. 复杂度分析\n\
给出时间复杂度与空间复杂度。\n\n\
## 4. 参考代码 ({lang})\n\
使用一个带语言标识的 Markdown 代码块给出完整、带简明关键注释的 {lang} 参考代码。\n\n\
解法与代码风格要求：\n\
- 给出能通过本题数据范围的最简单、最直接的解法；有多种解法时优先选写法最短、最不易出错的那一种，不要为了炫技选择更复杂的算法。\n\
- 不要过度防御编程：题目已保证的输入格式与取值范围无需再做校验、异常处理或额外的边界保护，不要添加与解题无关的封装、抽象或通用化设计。\n\
- 代码保持精简，只保留解题必需的部分。\n\n\
【情况 B：如果是单选 / 多选 / 判断 / 填空 / 概念问答题】\n\
无需强行输出不适用的复杂度分析或空代码模板，直接按以下两段输出：\n\
## 1. 答案\n\
直接给出明确结论（如选项字母与对应内容）。\n\n\
## 2. 解析\n\
简明解释原因及干扰项排除依据。"
    );

    let extra = extra_instruction.trim();
    if !extra.is_empty() {
        prompt.push_str("\n\n用户补充要求：\n");
        prompt.push_str(extra);
    }
    prompt
}

fn non_empty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Extracts a provider error from either `{"error": {"message": ..}}` or `{"error": ".."}`.
fn extract_error(parsed: &Value) -> Option<String> {
    let err = parsed.get("error")?;
    if err.is_null() {
        return None;
    }
    Some(
        non_empty_str(err.get("message"))
            .or_else(|| non_empty_str(Some(err)))
            .unwrap_or_else(|| err.to_string()),
    )
}

/// Returns the payload of an SSE `data:` line, or None for comments / blank / other fields.
pub fn sse_data(raw_line: &str) -> Option<&str> {
    let line = raw_line.trim();
    if line.is_empty() || line.starts_with(':') {
        return None;
    }
    Some(line.strip_prefix("data:")?.trim())
}

/// Parses the JSON payload of one streaming chunk (`choices[0].delta`).
pub fn parse_sse_data(data: &str) -> Vec<SseEvent> {
    if data == "[DONE]" {
        return vec![SseEvent::Done];
    }
    let Ok(parsed) = serde_json::from_str::<Value>(data) else {
        return Vec::new();
    };
    if let Some(err) = extract_error(&parsed) {
        return vec![SseEvent::Error(err)];
    }
    let Some(choice) = parsed.get("choices").and_then(|c| c.get(0)) else {
        return Vec::new();
    };
    let mut events = Vec::new();
    if let Some(delta) = choice.get("delta") {
        // DeepSeek / Qwen / vLLM use `reasoning_content`; OpenRouter / Ollama use `reasoning`.
        if let Some(r) = non_empty_str(delta.get("reasoning_content"))
            .or_else(|| non_empty_str(delta.get("reasoning")))
        {
            events.push(SseEvent::Reasoning(r));
        }
        if let Some(c) = non_empty_str(delta.get("content")) {
            events.push(SseEvent::Content(c));
        }
    }
    if let Some(reason) = non_empty_str(choice.get("finish_reason")) {
        events.push(SseEvent::Finish(reason));
    }
    events
}

/// Parses a complete non-streaming chat completion (some relays ignore `stream: true`).
/// Returns None when the body is not JSON at all.
pub fn parse_full_response(body: &str) -> Option<Vec<SseEvent>> {
    let parsed: Value = serde_json::from_str(body.trim()).ok()?;
    if let Some(err) = extract_error(&parsed) {
        return Some(vec![SseEvent::Error(err)]);
    }
    let mut events = Vec::new();
    if let Some(choice) = parsed.get("choices").and_then(|c| c.get(0)) {
        if let Some(msg) = choice.get("message") {
            if let Some(r) = non_empty_str(msg.get("reasoning_content"))
                .or_else(|| non_empty_str(msg.get("reasoning")))
            {
                events.push(SseEvent::Reasoning(r));
            }
            if let Some(c) = non_empty_str(msg.get("content")) {
                events.push(SseEvent::Content(c));
            }
        }
        if let Some(reason) = non_empty_str(choice.get("finish_reason")) {
            events.push(SseEvent::Finish(reason));
        }
    }
    Some(events)
}

#[derive(Default)]
struct StreamProgress {
    received_content: bool,
    received_reasoning: bool,
    finish_reason: Option<String>,
    done: bool,
}

fn apply_events<F>(
    events: Vec<SseEvent>,
    progress: &mut StreamProgress,
    on_delta: &mut F,
) -> Result<()>
where
    F: FnMut(DeltaKind, String),
{
    for ev in events {
        match ev {
            SseEvent::Content(text) => {
                progress.received_content = true;
                on_delta(DeltaKind::Content, text);
            }
            SseEvent::Reasoning(text) => {
                progress.received_reasoning = true;
                on_delta(DeltaKind::Reasoning, text);
            }
            SseEvent::Finish(reason) => progress.finish_reason = Some(reason),
            SseEvent::Error(msg) => return Err(anyhow!("模型接口返回错误: {msg}")),
            SseEvent::Done => progress.done = true,
        }
    }
    Ok(())
}

fn finish_reason_note(reason: &str) -> Option<&'static str> {
    match reason {
        "length" | "max_tokens" => Some(
            "\n\n> ⚠️ 输出已达到模型的最大长度限制，内容被截断。可在附加 Prompt 中要求精简输出，或换用输出上限更大的模型。\n",
        ),
        "content_filter" => Some("\n\n> ⚠️ 输出被模型服务的内容过滤策略中断。\n"),
        _ => None,
    }
}

/// What several screenshots have to do with each other; empty for a single one.
pub(crate) fn multi_shot_note(count: usize) -> String {
    if count <= 1 {
        return String::new();
    }
    format!(
        "以下共 {count} 张按顺序排列的屏幕图片属于同一道题目：可能是滚动后截取的连续分段，也可能是同一时刻的多个显示器（与题目无关的画面请忽略）。请务必全部查看后综合识别。\n"
    )
}

fn screenshot_intro(language: &str, count: usize, extra_text: Option<&str>) -> String {
    // Must not presuppose a programming problem: the system prompt has a separate format for
    // multiple-choice / fill-in questions, and "write code" here would contradict it.
    let task = format!(
        "请识别截图中的题目，判断题型并按对应格式作答：如果是编程题，请使用 {language} 给出完整参考代码；如果是选择、判断或填空等题目，请直接给出答案和简明解析。"
    );
    let mut intro = multi_shot_note(count) + &task;
    if let Some(extra) = extra_text.map(str::trim).filter(|s| !s.is_empty()) {
        intro.push_str("\n\n用户输入的文字（本题的题目内容或补充要求）：\n");
        intro.push_str(extra);
    }
    intro
}

fn build_multimodal_content(
    screenshots: &[CapturedImage],
    language: &str,
    extra_text: Option<&str>,
) -> Value {
    let mut parts = Vec::with_capacity(screenshots.len() + 1);
    parts.push(json!({
        "type": "text",
        "text": screenshot_intro(language, screenshots.len(), extra_text)
    }));
    for shot in screenshots {
        parts.push(json!({
            "type": "image_url",
            "image_url": {
                "url": shot.data_url,
                "detail": "high"
            }
        }));
    }
    Value::Array(parts)
}

fn push_user_message(messages: &mut Vec<Value>, content: Value) {
    if let Some(last) = messages.last_mut() {
        if last.get("role").and_then(|r| r.as_str()) == Some("user") {
            let extra = match content {
                Value::String(s) => s,
                other => other.to_string(),
            };
            if let Some(prev) = last.get_mut("content") {
                match prev {
                    Value::String(s) => {
                        if !extra.is_empty() {
                            if !s.is_empty() {
                                s.push_str("\n\n");
                            }
                            s.push_str(&extra);
                        }
                    }
                    Value::Array(parts) => {
                        if !extra.is_empty() {
                            parts.push(json!({ "type": "text", "text": extra }));
                        }
                    }
                    _ => *prev = Value::String(extra),
                }
            }
            return;
        }
    }
    messages.push(json!({
        "role": "user",
        "content": content
    }));
}

pub fn build_messages(
    cfg: &AppConfig,
    screenshots: &[CapturedImage],
    prior_turns: &[ConversationTurn],
    user_text: Option<&str>,
) -> Result<Vec<Value>> {
    let clean_text = user_text.map(str::trim).filter(|s| !s.is_empty());
    if screenshots.is_empty() && prior_turns.is_empty() && clean_text.is_none() {
        return Err(anyhow!("没有可用的题目截图或文字内容"));
    }

    let mut messages = vec![json!({
        "role": "system",
        "content": build_system_prompt(&cfg.language, &cfg.extra_instruction)
    })];

    if prior_turns.is_empty() {
        if !screenshots.is_empty() {
            let content = build_multimodal_content(screenshots, &cfg.language, clean_text);
            push_user_message(&mut messages, content);
        } else if let Some(text) = clean_text {
            let prompt = format!(
                "请解答以下题目，判断题型并按对应格式作答（若为编程题，请使用 {} 给出完整参考代码）：\n\n{}",
                cfg.language, text
            );
            push_user_message(&mut messages, Value::String(prompt));
        }
        return Ok(messages);
    }

    let first = &prior_turns[0];
    if !screenshots.is_empty() {
        let content =
            build_multimodal_content(screenshots, &cfg.language, first.user_text.as_deref());
        push_user_message(&mut messages, content);
    } else if let Some(t) = first
        .user_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let prompt = format!(
            "请解答以下题目，判断题型并按对应格式作答（若为编程题，请使用 {} 给出完整参考代码）：\n\n{}",
            cfg.language, t
        );
        push_user_message(&mut messages, Value::String(prompt));
    }

    if !first.answer.trim().is_empty() {
        messages.push(json!({
            "role": "assistant",
            "content": first.answer
        }));
    }

    for turn in &prior_turns[1..] {
        if let Some(t) = turn
            .user_text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            push_user_message(&mut messages, Value::String(t.to_string()));
        }
        if !turn.answer.trim().is_empty() {
            messages.push(json!({
                "role": "assistant",
                "content": turn.answer
            }));
        }
    }

    if let Some(text) = clean_text {
        let followup = format!(
            "请基于以上题目与对话上下文继续回答用户的追问（若涉及参考代码且用户未指定其他语言，请默认使用 {}）：\n\n{}",
            cfg.language, text
        );
        push_user_message(&mut messages, Value::String(followup));
    }

    Ok(messages)
}

pub async fn stream_solve<F>(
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
    let messages = build_messages(cfg, screenshots, prior_turns, user_text)?;

    let base_url = cfg.api_base_url.trim();
    if base_url.is_empty() {
        return Err(anyhow!("请先在设置中填写 API Base URL"));
    }

    let model = cfg.model.trim();
    if model.is_empty() {
        return Err(anyhow!("请先在设置中填写模型名称（例如 gpt-4o）"));
    }

    let api_key = cfg.resolved_api_key();
    if api_key.is_empty() && !is_local_endpoint(base_url) {
        return Err(anyhow!(
            "未配置 API Key：请在「设置」中填写，或设置环境变量 OPENAI_API_KEY"
        ));
    }

    let payload = json!({
        "model": model,
        "stream": true,
        "temperature": 0.2,
        "messages": messages
    });

    let resp = post_chat(&http_client(cfg)?, cfg, payload, None).await?;

    let mut stream = resp.bytes_stream();
    let mut byte_buf: Vec<u8> = Vec::new();
    let mut progress = StreamProgress::default();
    let mut saw_sse_data = false;
    let mut non_sse_body = String::new();

    let mut handle_line = |line: &str,
                           progress: &mut StreamProgress,
                           saw_sse_data: &mut bool,
                           non_sse_body: &mut String|
     -> Result<()> {
        if let Some(data) = sse_data(line) {
            *saw_sse_data = true;
            apply_events(parse_sse_data(data), progress, &mut on_delta)
        } else {
            // Keep raw lines until we know whether this is SSE at all: a relay that ignored
            // `stream: true` sends one (possibly pretty-printed, multi-line) JSON document.
            if !*saw_sse_data && non_sse_body.len() < MAX_NON_SSE_BODY {
                non_sse_body.push_str(line);
            }
            Ok(())
        }
    };

    'read: while let Some(chunk_res) = stream.next().await {
        if active_counter.load(Ordering::SeqCst) != request_id {
            return Ok(());
        }
        let chunk = chunk_res.context("读取模型流式响应失败（网络中断或超过 120 秒无响应）")?;
        byte_buf.extend_from_slice(&chunk);

        let mut consumed = 0;
        while let Some(rel) = byte_buf[consumed..].iter().position(|&b| b == b'\n') {
            let end = consumed + rel + 1;
            let line = String::from_utf8_lossy(&byte_buf[consumed..end]).into_owned();
            consumed = end;
            handle_line(&line, &mut progress, &mut saw_sse_data, &mut non_sse_body)?;
            if progress.done {
                break 'read;
            }
        }
        byte_buf.drain(..consumed);
    }

    if active_counter.load(Ordering::SeqCst) != request_id {
        return Ok(());
    }

    if !progress.done && !byte_buf.is_empty() {
        let tail = String::from_utf8_lossy(&byte_buf).into_owned();
        handle_line(&tail, &mut progress, &mut saw_sse_data, &mut non_sse_body)?;
    }

    if !saw_sse_data && !non_sse_body.trim().is_empty() {
        match parse_full_response(&non_sse_body) {
            Some(events) => apply_events(events, &mut progress, &mut on_delta)?,
            None => {
                let preview: String = non_sse_body.trim().chars().take(300).collect();
                return Err(anyhow!("模型接口返回了无法识别的响应: {preview}"));
            }
        }
    }

    if let Some(note) = check_completion(&progress, saw_sse_data)? {
        on_delta(DeltaKind::Content, note.to_string());
    }
    Ok(())
}

/// Decides how a finished stream should be reported. Returns an optional note to append to the
/// answer, or an error when the answer is missing or was cut off.
fn check_completion(progress: &StreamProgress, streamed: bool) -> Result<Option<&'static str>> {
    let finish = progress.finish_reason.as_deref().unwrap_or("");
    let finish_suffix = if finish.is_empty() {
        String::new()
    } else {
        format!("（finish_reason = {finish}）")
    };
    if !progress.received_content {
        if progress.received_reasoning {
            return Err(anyhow!(
                "模型只输出了思考过程，没有给出最终答案{finish_suffix}"
            ));
        }
        return Err(anyhow!(
            "模型没有返回任何内容，请确认所选模型支持图片输入{finish_suffix}"
        ));
    }
    // A well-formed stream ends with `data: [DONE]` and/or a finish_reason. If the connection just
    // closed without either, the answer (often the code block) may be incomplete: keep what was
    // received but do not report it as done.
    if streamed && !progress.done && progress.finish_reason.is_none() {
        return Err(anyhow!(
            "响应中断：连接在模型输出结束前被关闭（未收到结束标记），上面的答案可能不完整，可点「重生成」重试"
        ));
    }
    Ok(finish_reason_note(finish))
}

pub(crate) fn validate_models_json(body: &str) -> Option<usize> {
    let parsed: Value = serde_json::from_str(body.trim()).ok()?;
    if extract_error(&parsed).is_some() {
        return None;
    }
    let data = parsed.get("data")?.as_array()?;
    if data.is_empty() {
        None
    } else {
        Some(data.len())
    }
}

pub(crate) fn validate_chat_probe_json(body: &str) -> Result<()> {
    // Some relays always answer with a stream; its first chunk is enough here.
    let json = body.lines().find_map(sse_data).unwrap_or(body);
    let parsed: Value = serde_json::from_str(json.trim())
        .map_err(|_| anyhow!("接口返回 HTTP 200，但响应不是有效的 JSON（可能地址指向了网页）"))?;
    if let Some(err) = extract_error(&parsed) {
        return Err(anyhow!("接口返回错误: {err}"));
    }
    let has_choices = parsed
        .get("choices")
        .and_then(|c| c.as_array())
        .is_some_and(|a| !a.is_empty());
    let has_id = non_empty_str(parsed.get("id")).is_some();
    if has_choices || has_id {
        Ok(())
    } else {
        Err(anyhow!(
            "接口返回了 HTTP 200，但响应体缺少 choices/id，不是有效的 OpenAI Chat Completions 接口"
        ))
    }
}

pub async fn test_connection(cfg: &AppConfig) -> Result<String> {
    let base_url = cfg.api_base_url.trim();
    if base_url.is_empty() {
        return Err(anyhow!("请填写 API Base URL"));
    }
    let model = cfg.model.trim();
    if model.is_empty() {
        return Err(anyhow!("请填写模型名称（例如 gpt-4o）"));
    }
    let api_key = cfg.resolved_api_key();
    let client = http_client(cfg)?;

    // Only a first look, and no reason to fail: some services (OpenRouter) list their models for
    // any key, or none, others do not list them at all or not for a key that is limited to chat.
    // What counts is whether the model itself answers.
    let mut model_count = None;
    let models_url = build_models_url(base_url);
    let mut req = client.get(&models_url).timeout(TEST_TIMEOUT);
    if !api_key.is_empty() {
        req = req.bearer_auth(&api_key);
    }

    if let Ok(resp) = req.send().await {
        if resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            model_count = validate_models_json(&text);
        }
    }

    let probe = json!({
        "model": model,
        "max_tokens": 8,
        "messages": [{"role": "user", "content": "ping"}]
    });
    let resp = post_chat(&client, cfg, probe, Some(PROBE_TIMEOUT))
        .await
        .map_err(|e| {
            let timed_out = e
                .downcast_ref::<reqwest::Error>()
                .is_some_and(reqwest::Error::is_timeout);
            if timed_out && model_count.is_some() {
                anyhow!(
                    "服务可以访问，但模型 {model} 在 {} 秒内没有响应（本地模型首次加载较慢，可稍后重试）",
                    PROBE_TIMEOUT.as_secs()
                )
            } else {
                e
            }
        })?;
    validate_chat_probe_json(&resp.text().await.unwrap_or_default())?;
    let count_note = model_count
        .map(|n| format!("（共 {n} 个可用模型）"))
        .unwrap_or_default();
    Ok(format!("连接成功，模型 {model} 可响应{count_note}"))
}

/// Whether the service runs on this machine: it then needs no API key, and no proxy could reach it.
/// `src/endpoint.ts` has to agree.
fn is_local_endpoint(base_url: &str) -> bool {
    let base_url = base_url.trim();
    let parsed = if base_url.contains("://") {
        reqwest::Url::parse(base_url)
    } else {
        reqwest::Url::parse(&format!("http://{base_url}"))
    };
    let Ok(url) = parsed else {
        return false;
    };
    let host = url.host_str().unwrap_or_default();
    match host.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(ip) => ip.is_loopback() || ip.is_unspecified(),
        Err(_) => host == "localhost" || host.ends_with(".localhost"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_completions_url_handles_variants() {
        assert_eq!(
            build_chat_completions_url("https://api.openai.com/v1"),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            build_chat_completions_url("https://api.openai.com/v1/"),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            build_chat_completions_url("https://example.com/v1/chat/completions/"),
            "https://example.com/v1/chat/completions"
        );
    }

    fn parse_line(line: &str) -> Vec<SseEvent> {
        sse_data(line).map(parse_sse_data).unwrap_or_default()
    }

    #[test]
    fn parse_sse_line_parses_delta_and_done() {
        let chunk = r#"data: {"id":"1","choices":[{"index":0,"delta":{"content":"Hello "}}]}"#;
        assert_eq!(parse_line(chunk), vec![SseEvent::Content("Hello ".into())]);

        let empty_delta =
            r#"data: {"id":"1","choices":[{"index":0,"delta":{"role":"assistant"}}]}"#;
        assert!(parse_line(empty_delta).is_empty());

        assert_eq!(parse_line("data: [DONE]"), vec![SseEvent::Done]);
        assert!(parse_line(": keep-alive").is_empty());
        assert!(parse_line("").is_empty());
        assert_eq!(sse_data("event: message"), None);
    }

    #[test]
    fn parse_sse_handles_reasoning_finish_and_errors() {
        let reasoning =
            r#"data: {"choices":[{"delta":{"reasoning_content":"think","content":null}}]}"#;
        assert_eq!(
            parse_line(reasoning),
            vec![SseEvent::Reasoning("think".into())]
        );

        let openrouter = r#"data: {"choices":[{"delta":{"reasoning":"hmm"}}]}"#;
        assert_eq!(
            parse_line(openrouter),
            vec![SseEvent::Reasoning("hmm".into())]
        );

        let finish = r#"data: {"choices":[{"delta":{"content":"x"},"finish_reason":"length"}]}"#;
        assert_eq!(
            parse_line(finish),
            vec![
                SseEvent::Content("x".into()),
                SseEvent::Finish("length".into())
            ]
        );

        let err = r#"data: {"error":{"message":"rate limited","type":"rate_limit"}}"#;
        assert_eq!(
            parse_line(err),
            vec![SseEvent::Error("rate limited".into())]
        );
    }

    #[test]
    fn full_response_fallback_parses_pretty_json() {
        let body = "{\n  \"choices\": [\n    {\"message\": {\"content\": \"answer\"}, \"finish_reason\": \"stop\"}\n  ]\n}\n";
        assert_eq!(
            parse_full_response(body),
            Some(vec![
                SseEvent::Content("answer".into()),
                SseEvent::Finish("stop".into())
            ])
        );
        assert_eq!(
            parse_full_response(r#"{"error":"bad key"}"#),
            Some(vec![SseEvent::Error("bad key".into())])
        );
        assert_eq!(parse_full_response("<html>502</html>"), None);
    }

    #[test]
    fn apply_events_stops_on_error_and_tracks_progress() {
        let mut got = Vec::new();
        let mut progress = StreamProgress::default();
        let mut cb = |k: DeltaKind, t: String| got.push((k, t));
        apply_events(
            vec![
                SseEvent::Reasoning("r".into()),
                SseEvent::Content("c".into()),
            ],
            &mut progress,
            &mut cb,
        )
        .unwrap();
        assert!(progress.received_content && progress.received_reasoning);
        assert!(
            apply_events(vec![SseEvent::Error("boom".into())], &mut progress, &mut cb).is_err()
        );
        assert_eq!(
            got,
            vec![
                (DeltaKind::Reasoning, "r".into()),
                (DeltaKind::Content, "c".into())
            ]
        );
    }

    #[test]
    fn completion_requires_end_marker_when_streamed() {
        let content_only = StreamProgress {
            received_content: true,
            ..StreamProgress::default()
        };
        let err = check_completion(&content_only, true)
            .unwrap_err()
            .to_string();
        assert!(err.contains("响应中断"));
        // Non-streamed (proxy returned one JSON document): complete by construction.
        assert_eq!(check_completion(&content_only, false).unwrap(), None);

        let done = StreamProgress {
            received_content: true,
            done: true,
            ..StreamProgress::default()
        };
        assert_eq!(check_completion(&done, true).unwrap(), None);

        let truncated_by_limit = StreamProgress {
            received_content: true,
            finish_reason: Some("length".into()),
            ..StreamProgress::default()
        };
        assert!(check_completion(&truncated_by_limit, true)
            .unwrap()
            .is_some());
    }

    type Requests = Arc<Mutex<Vec<String>>>;

    /// Serves the given `(status, body)` responses on a local port, one connection each, and
    /// records the requests it got.
    async fn serve(responses: Vec<(u16, &'static str)>) -> (String, Requests) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Requests::default();
        let seen = requests.clone();
        tokio::spawn(async move {
            for (status, body) in responses {
                let (mut sock, _) = listener.accept().await.unwrap();
                // Read the request headers + body (Content-Length) so the client is not reset.
                let mut req = Vec::new();
                let mut buf = [0u8; 8192];
                loop {
                    let n = sock.read(&mut buf).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&req);
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let len = text[..head_end]
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())?
                            })
                            .unwrap_or(0);
                        if req.len() >= head_end + 4 + len {
                            break;
                        }
                    }
                }
                seen.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&req).into_owned());
                let resp = format!(
                    "HTTP/1.1 {status} Mock\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{body}"
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
                sock.shutdown().await.unwrap();
            }
        });
        (format!("http://{addr}/v1"), requests)
    }

    async fn solve_against(body: &'static str) -> (Result<()>, String) {
        let cfg = AppConfig {
            api_base_url: serve(vec![(200, body)]).await.0,
            model: "mock".into(),
            ..AppConfig::default()
        };
        solve_with(&cfg).await
    }

    async fn solve_with(cfg: &AppConfig) -> (Result<()>, String) {
        let shots = vec![CapturedImage::for_test("test")];
        let counter = Arc::new(AtomicU64::new(7));
        let mut out = String::new();
        let res = stream_solve(cfg, &shots, &[], None, 7, &counter, |kind, t| {
            if kind == DeltaKind::Content {
                out.push_str(&t);
            }
        })
        .await;
        (res, out)
    }

    #[tokio::test]
    async fn stream_closed_without_end_marker_is_an_error_but_keeps_text() {
        let (res, out) =
            solve_against("data: {\"choices\":[{\"delta\":{\"content\":\"int main() {\"}}]}\n\n")
                .await;
        assert!(res.unwrap_err().to_string().contains("响应中断"));
        assert_eq!(out, "int main() {");
    }

    #[tokio::test]
    async fn stream_with_done_marker_succeeds() {
        let (res, out) = solve_against(
            "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n",
        )
        .await;
        res.unwrap();
        assert_eq!(out, "ok");
    }

    const STREAMED_OK: &str =
        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n";
    const PROBE_OK: &str = r#"{"id":"chatcmpl-1","choices":[{"index":0}]}"#;
    const NO_TEMPERATURE: &str = r#"{"error":{"message":"Unsupported value: 'temperature' does not support 0.2 with this model.","param":"temperature"}}"#;

    #[tokio::test]
    async fn a_model_that_rejects_temperature_is_retried_without_it() {
        let (api_base_url, requests) = serve(vec![
            (400, NO_TEMPERATURE),
            (200, STREAMED_OK),
            (200, STREAMED_OK),
        ])
        .await;
        let cfg = AppConfig {
            api_base_url,
            model: "reasoning-model".into(),
            ..AppConfig::default()
        };
        for _ in 0..2 {
            let (res, out) = solve_with(&cfg).await;
            res.unwrap();
            assert_eq!(out, "ok");
        }
        // The second solve already knows and does not send it at all.
        let with_temperature: Vec<bool> = requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.contains("temperature"))
            .collect();
        assert_eq!(with_temperature, [true, false, false]);
    }

    #[tokio::test]
    async fn an_unrelated_http_error_is_reported_without_a_retry() {
        let (api_base_url, requests) =
            serve(vec![(400, r#"{"error":{"message":"image too large"}}"#)]).await;
        let cfg = AppConfig {
            api_base_url,
            model: "mock".into(),
            ..AppConfig::default()
        };
        let err = solve_with(&cfg).await.0.unwrap_err().to_string();
        assert!(err.contains("400") && err.contains("image too large"));
        assert_eq!(requests.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn connection_test_is_not_satisfied_by_a_public_model_list() {
        const MODELS: &str = r#"{"data":[{"id":"a"},{"id":"b"}]}"#;
        let test = |responses| async {
            let cfg = AppConfig {
                api_base_url: serve(responses).await.0,
                api_key: "sk-fake".into(),
                model: "a".into(),
                ..AppConfig::default()
            };
            test_connection(&cfg).await
        };

        let bad_key = r#"{"error":{"message":"No auth credentials found"}}"#;
        let err = test(vec![(200, MODELS), (401, bad_key)]).await.unwrap_err();
        assert!(err.to_string().contains("No auth credentials found"));

        let msg = test(vec![(200, MODELS), (200, PROBE_OK)]).await.unwrap();
        assert!(msg.contains("模型 a 可响应") && msg.contains('2'));

        // No model list, `max_tokens` rejected, and a relay that always streams.
        let no_max_tokens = r#"{"error":{"message":"Unsupported parameter: 'max_tokens'"}}"#;
        test(vec![(404, ""), (400, no_max_tokens), (200, STREAMED_OK)])
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn connection_test_accepts_a_key_that_may_not_list_models() {
        let test = |responses| async {
            let cfg = AppConfig {
                api_base_url: serve(responses).await.0,
                api_key: "sk-fake".into(),
                model: "a".into(),
                ..AppConfig::default()
            };
            test_connection(&cfg).await
        };
        let missing_scope = r#"{"error":{"message":"Missing scopes: api.model.read"}}"#;
        for status in [401, 403] {
            test(vec![(status, missing_scope), (200, PROBE_OK)])
                .await
                .unwrap();
        }

        let bad_key = r#"{"error":{"message":"Incorrect API key provided"}}"#;
        let err = test(vec![(401, bad_key), (401, bad_key)])
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("鉴权失败") && err.contains("Incorrect API key"),
            "{err}"
        );
    }

    #[test]
    fn local_endpoints_are_recognized_by_host() {
        for url in [
            "http://localhost:11434/v1",
            "http://LocalHost/v1",
            "http://api.localhost:3000/v1",
            "http://127.0.0.1:8080/v1",
            "http://127.1.2.3/v1",
            "http://0.0.0.0:8000/v1",
            "http://[::1]:11434/v1",
            " localhost:11434/v1 ",
        ] {
            assert!(is_local_endpoint(url), "{url}");
        }
        for url in [
            "https://localhost.example.com/v1",
            "https://127.0.0.1.example.com/v1",
            "https://notlocalhost/v1",
            "https://api.example.com/localhost/v1",
            "https://api.example.com/v1?via=127.0.0.1",
            "http://192.168.1.10:8000/v1",
            "",
        ] {
            assert!(!is_local_endpoint(url), "{url}");
        }
    }

    #[tokio::test]
    async fn api_proxy_is_used_except_for_local_endpoints() {
        let (proxy, proxied) = serve(vec![(200, STREAMED_OK)]).await;
        let mut cfg = AppConfig {
            api_base_url: "http://api.example.test/v1".into(),
            api_key: "sk-x".into(),
            // Without a scheme, as people copy it from their proxy app.
            api_proxy: proxy
                .trim_start_matches("http://")
                .trim_end_matches("/v1")
                .into(),
            model: "mock".into(),
            ..AppConfig::default()
        };
        solve_with(&cfg).await.0.unwrap();
        assert!(proxied.lock().unwrap()[0]
            .starts_with("POST http://api.example.test/v1/chat/completions "));

        let (local, direct) = serve(vec![(200, STREAMED_OK)]).await;
        cfg.api_base_url = local;
        solve_with(&cfg).await.0.unwrap();
        assert!(direct.lock().unwrap()[0].starts_with("POST /v1/chat/completions "));
        assert_eq!(proxied.lock().unwrap().len(), 1);
    }

    #[test]
    fn system_prompt_contains_selected_language() {
        let cpp = build_system_prompt("C++", "");
        assert!(cpp.contains("参考代码 (C++)"));
        assert!(cpp.contains("C++ 参考代码"));

        assert!(cpp.contains("不要过度防御编程"));
        assert!(cpp.contains("最简单"));

        let py = build_system_prompt("Python", "只用标准库");
        assert!(py.contains("参考代码 (Python)"));
        assert!(py.contains("只用标准库"));
    }

    #[test]
    fn probe_validators_reject_html_and_empty_json() {
        assert_eq!(validate_models_json("<html><body>OK</body></html>"), None);
        assert_eq!(validate_models_json("{}"), None);
        assert_eq!(
            validate_models_json(r#"{"data":[{"id":"gpt-4o"}]}"#),
            Some(1)
        );

        assert!(validate_chat_probe_json("<html>200</html>").is_err());
        assert!(validate_chat_probe_json("{}").is_err());
        assert!(validate_chat_probe_json(r#"{"error":{"message":"bad key"}}"#).is_err());
        assert!(validate_chat_probe_json(r#"{"id":"chatcmpl-1","choices":[{"index":0}]}"#).is_ok());
    }

    #[test]
    fn build_messages_supports_text_only_question() {
        let cfg = AppConfig::default();
        let msgs = build_messages(&cfg, &[], &[], Some("给定数组求两数之和")).unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[1]["role"], "user");
        assert!(msgs[1]["content"]
            .as_str()
            .unwrap()
            .contains("给定数组求两数之和"));
    }

    #[test]
    fn build_messages_sends_typed_question_together_with_its_screenshots() {
        let shots = vec![CapturedImage::for_test("m1")];
        let msgs = build_messages(&AppConfig::default(), &shots, &[], Some("两数之和")).unwrap();
        assert_eq!(msgs.len(), 2);
        assert!(msgs[1]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("两数之和"));
        assert_eq!(msgs[1]["content"][1]["type"], "image_url");
    }

    #[test]
    fn build_messages_builds_multiturn_followup_with_screenshots() {
        let cfg = AppConfig::default();
        let shots = vec![CapturedImage::for_test("m1")];
        let history = vec![ConversationTurn {
            user_text: None,
            answer: "先用哈希表做。".into(),
            reasoning: String::new(),
        }];
        let msgs = build_messages(&cfg, &shots, &history, Some("能优化空间复杂度吗？")).unwrap();
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[1]["role"], "user");
        assert!(msgs[1]["content"].is_array());
        assert_eq!(msgs[2]["role"], "assistant");
        assert_eq!(msgs[2]["content"], "先用哈希表做。");
        assert_eq!(msgs[3]["role"], "user");
        assert!(msgs[3]["content"]
            .as_str()
            .unwrap()
            .contains("能优化空间复杂度吗？"));
    }

    #[test]
    fn build_messages_skips_empty_assistant_turn_on_followup() {
        let cfg = AppConfig::default();
        let history = vec![ConversationTurn {
            user_text: Some("第一问".into()),
            answer: String::new(),
            reasoning: String::new(),
        }];
        let msgs = build_messages(&cfg, &[], &history, Some("第二问")).unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[1]["role"], "user");
        let combined = msgs[1]["content"].as_str().unwrap();
        assert!(combined.contains("第一问"));
        assert!(combined.contains("第二问"));
    }
}
