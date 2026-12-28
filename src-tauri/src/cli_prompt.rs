//! The prompt every local CLI backend sends; they only differ in how the screenshots get to the model.

use crate::config::AppConfig;
use crate::i18n::{tr, Lang};
use crate::llm::{build_system_prompt, multi_shot_note, ConversationTurn};
use anyhow::{anyhow, Result};
use std::path::PathBuf;

/// `image_section` tells the model where to find the screenshots; it is only called when there
/// are any.
pub(crate) fn build_cli_prompt(
    cfg: &AppConfig,
    image_paths: &[PathBuf],
    prior_turns: &[ConversationTurn],
    user_text: Option<&str>,
    image_section: impl FnOnce(&[PathBuf]) -> String,
) -> Result<String> {
    let clean_text = user_text.map(str::trim).filter(|s| !s.is_empty());
    if image_paths.is_empty() && prior_turns.is_empty() && clean_text.is_none() {
        return Err(anyhow!(tr!(
            "没有可用的题目截图或文字内容",
            "There is no screenshot or text to answer"
        )));
    }

    let lang = cfg.ui_lang();
    let system_prompt = build_system_prompt(lang, &cfg.language, &cfg.extra_instruction);
    let mut sections = vec![system_prompt];

    if !image_paths.is_empty() {
        sections.push(image_section(image_paths));
    } else {
        let note = lang.pick(
            "本次没有截图文件，禁止调用任何工具、禁止读取或修改任何文件或执行任何 shell 命令，请直接依据下方文字内容作答：",
            "There are no screenshots this time. Do not call any tools, read or modify any files, or run any shell commands. Answer directly from the text below:",
        );
        sections.push(note.to_string());
    }

    if !prior_turns.is_empty() {
        let mut history_lines = Vec::new();
        for (idx, turn) in prior_turns.iter().enumerate() {
            let question = turn
                .user_text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(lang.pick("[题目截图]", "[screenshots of the problem]"));
            history_lines.push(tr!(
                in lang,
                "第 {} 轮用户：{question}",
                "User, round {}: {question}",
                idx + 1
            ));
            if !turn.answer.trim().is_empty() {
                history_lines.push(tr!(
                    in lang,
                    "第 {} 轮助手解答：\n{}",
                    "Assistant's answer, round {}:\n{}",
                    idx + 1,
                    turn.answer.trim()
                ));
            }
        }
        sections.push(tr!(
            in lang,
            "【已有对话上下文】\n{}",
            "[Conversation so far]\n{}",
            history_lines.join("\n\n")
        ));
    }

    if let Some(text) = clean_text {
        if !prior_turns.is_empty() {
            sections.push(tr!(
                in lang,
                "【用户最新追问】\n{text}\n\n请基于以上原题（含截图与已有对话上下文）继续回答用户追问，直接输出简洁的中文 Markdown（若涉及参考代码且用户未指定其他语言，请默认使用 {}）。",
                "[The user's follow-up]\n{text}\n\nAnswer this follow-up on the basis of the original problem above (including its screenshots and the conversation so far), directly in concise English Markdown (for reference code, use {} unless the user asked for another language).",
                cfg.language
            ));
        } else {
            sections.push(tr!(
                in lang,
                "【题目内容】\n{text}\n\n请直接按上述格式输出中文 Markdown 解答（若为编程题，请使用 {} 给出完整参考代码）。",
                "[The problem]\n{text}\n\nAnswer directly in English Markdown, in the format above (for a programming problem, give complete reference code in {}).",
                cfg.language
            ));
        }
    }

    Ok(sections.join("\n\n"))
}

/// Image section for CLIs whose model opens the screenshots itself with its file-reading tool.
pub(crate) fn read_files_section(lang: Lang, tool: &str, paths: &[PathBuf]) -> String {
    let list = paths
        .iter()
        .enumerate()
        .map(|(i, p)| format!("{}. {}", i + 1, p.display()))
        .collect::<Vec<_>>()
        .join("\n");
    tr!(
        in lang,
        "{}请立刻使用 {tool} 工具依次读取以下全部屏幕截图文件，禁止修改任何文件或执行任何 shell 命令，读取完成后按格式输出中文 Markdown 解答：\n{list}",
        "{}Now use the {tool} tool to read all of the following screenshot files in order. Do not modify any files or run any shell commands. After reading them, answer in English Markdown, in the format above:\n{list}",
        multi_shot_note(lang, paths.len())
    )
}
