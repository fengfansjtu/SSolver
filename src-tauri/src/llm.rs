use crate::capture::CapturedImage;
use crate::config::AppConfig;
use anyhow::{anyhow, Context, Result};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseEvent {
    Delta(String),
    Done,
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
        "你是一位精通算法竞赛与计算机笔试/面试题的助教。用户会给你发来一张或多张屏幕截图（可能是同一道长题目的分段截屏）。\n\
请自动定位并忽略浏览器标签栏、桌面背景、侧边栏或无关窗口，只聚焦截图中的题目内容。\n\n\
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
使用一个带语言标识的 Markdown 代码块给出完整、规范、带简明关键注释的 {lang} 参考代码。\n\n\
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

pub fn parse_sse_line(raw_line: &str) -> Option<SseEvent> {
    let line = raw_line.trim();
    if line.is_empty() || line.starts_with(':') {
        return None;
    }
    let data = line.strip_prefix("data:")?.trim();
    if data == "[DONE]" {
        return Some(SseEvent::Done);
    }
    let parsed: Value = serde_json::from_str(data).ok()?;
    let delta = parsed
        .get("choices")?
        .get(0)?
        .get("delta")?;

    if let Some(content) = delta.get("content").and_then(|v| v.as_str()) {
        if !content.is_empty() {
            return Some(SseEvent::Delta(content.to_string()));
        }
    }
    None
}

pub async fn stream_solve<F>(
    cfg: &AppConfig,
    screenshots: &[CapturedImage],
    request_id: u64,
    active_counter: &Arc<AtomicU64>,
    mut on_delta: F,
) -> Result<()>
where
    F: FnMut(String),
{
    if screenshots.is_empty() {
        return Err(anyhow!("没有可用的题目截图，请先截屏"));
    }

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

    let mut user_content = Vec::with_capacity(screenshots.len() + 1);
    let intro = if screenshots.len() == 1 {
        format!(
            "请识别以下屏幕截图中的编程题目，并给出解题思路与 {} 参考代码。",
            cfg.language
        )
    } else {
        format!(
            "以下 {} 张按顺序截取的屏幕图片包含同一道编程题目的不同部分，请综合识别并给出解题思路与 {} 参考代码。",
            screenshots.len(),
            cfg.language
        )
    };
    user_content.push(json!({
        "type": "text",
        "text": intro
    }));
    for shot in screenshots {
        user_content.push(json!({
            "type": "image_url",
            "image_url": {
                "url": shot.data_url,
                "detail": "high"
            }
        }));
    }

    let payload = json!({
        "model": model,
        "stream": true,
        "temperature": 0.2,
        "messages": [
            {
                "role": "system",
                "content": build_system_prompt(&cfg.language, &cfg.extra_instruction)
            },
            {
                "role": "user",
                "content": user_content
            }
        ]
    });

    let url = build_chat_completions_url(base_url);
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(180))
        .build()
        .context("Failed to build HTTP client")?;

    let mut req = client.post(&url).json(&payload);
    if !api_key.is_empty() {
        req = req.bearer_auth(&api_key);
    }

    let resp = req
        .send()
        .await
        .with_context(|| format!("请求模型接口失败: {url}"))?;

    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        let preview: String = body.chars().take(400).collect();
        return Err(anyhow!("模型接口返回错误 HTTP {status}: {preview}"));
    }

    let mut stream = resp.bytes_stream();
    let mut byte_buf: Vec<u8> = Vec::new();
    let mut received_any = false;

    while let Some(chunk_res) = stream.next().await {
        if active_counter.load(Ordering::SeqCst) != request_id {
            return Ok(());
        }
        let chunk = chunk_res.context("读取模型流式响应失败")?;
        byte_buf.extend_from_slice(&chunk);

        while let Some(pos) = byte_buf.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = byte_buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line_bytes);
            match parse_sse_line(&line) {
                Some(SseEvent::Delta(text)) => {
                    received_any = true;
                    on_delta(text);
                }
                Some(SseEvent::Done) => return Ok(()),
                None => {}
            }
        }
    }

    if !byte_buf.is_empty() {
        let tail = String::from_utf8_lossy(&byte_buf);
        for line in tail.lines() {
            if let Some(SseEvent::Delta(text)) = parse_sse_line(line) {
                received_any = true;
                on_delta(text);
            }
        }
        // Handle non-streaming JSON fallback if a proxy ignored stream=true
        if !received_any {
            if let Ok(json_val) = serde_json::from_str::<Value>(tail.trim()) {
                if let Some(content) = json_val
                    .get("choices")
                    .and_then(|c| c.get(0))
                    .and_then(|c| c.get("message"))
                    .and_then(|m| m.get("content"))
                    .and_then(|v| v.as_str())
                {
                    if !content.is_empty() {
                        on_delta(content.to_string());
                    }
                }
            }
        }
    }

    Ok(())
}

pub async fn test_connection(cfg: &AppConfig) -> Result<String> {
    let base_url = cfg.api_base_url.trim();
    if base_url.is_empty() {
        return Err(anyhow!("请填写 API Base URL"));
    }
    let api_key = cfg.resolved_api_key();
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()
        .context("Failed to build HTTP client")?;

    let models_url = build_models_url(base_url);
    let mut req = client.get(&models_url);
    if !api_key.is_empty() {
        req = req.bearer_auth(&api_key);
    }

    if let Ok(resp) = req.send().await {
        let status = resp.status();
        if status.is_success() {
            let body: Value = resp.json().await.unwrap_or(Value::Null);
            let count = body
                .get("data")
                .and_then(|d| d.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            return Ok(if count > 0 {
                format!("连接成功（/models 返回 {count} 个可用模型）")
            } else {
                "连接成功（HTTP 200）".to_string()
            });
        }
        // Some OpenAI-compatible relays disallow GET /models (404/405); fall back to chat/completions probe
        if status.as_u16() == 401 || status.as_u16() == 403 {
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("鉴权失败 HTTP {status}: {}", text.chars().take(200).collect::<String>()));
        }
    }

    let chat_url = build_chat_completions_url(base_url);
    let probe = json!({
        "model": cfg.model.trim(),
        "max_tokens": 8,
        "messages": [{"role": "user", "content": "ping"}]
    });
    let mut req = client.post(&chat_url).json(&probe);
    if !api_key.is_empty() {
        req = req.bearer_auth(&api_key);
    }
    let resp = req
        .send()
        .await
        .with_context(|| format!("无法连接到 {chat_url}"))?;
    let status = resp.status();
    if status.is_success() {
        Ok(format!("连接成功，模型 {} 可响应", cfg.model.trim()))
    } else {
        let body = resp.text().await.unwrap_or_default();
        Err(anyhow!(
            "接口返回 HTTP {status}: {}",
            body.chars().take(260).collect::<String>()
        ))
    }
}

fn is_local_endpoint(base_url: &str) -> bool {
    let lower = base_url.to_lowercase();
    lower.contains("127.0.0.1") || lower.contains("localhost") || lower.contains("0.0.0.0")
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

    #[test]
    fn parse_sse_line_parses_delta_and_done() {
        let chunk = r#"data: {"id":"1","choices":[{"index":0,"delta":{"content":"Hello "}}]}"#;
        assert_eq!(parse_sse_line(chunk), Some(SseEvent::Delta("Hello ".into())));

        let empty_delta = r#"data: {"id":"1","choices":[{"index":0,"delta":{"role":"assistant"}}]}"#;
        assert_eq!(parse_sse_line(empty_delta), None);

        assert_eq!(parse_sse_line("data: [DONE]"), Some(SseEvent::Done));
        assert_eq!(parse_sse_line(": keep-alive"), None);
        assert_eq!(parse_sse_line(""), None);
    }

    #[test]
    fn system_prompt_contains_selected_language() {
        let cpp = build_system_prompt("C++", "");
        assert!(cpp.contains("参考代码 (C++)"));
        assert!(cpp.contains("C++ 参考代码"));

        let py = build_system_prompt("Python", "只用标准库");
        assert!(py.contains("参考代码 (Python)"));
        assert!(py.contains("只用标准库"));
    }
}
