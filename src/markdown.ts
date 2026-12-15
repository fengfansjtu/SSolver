import { Marked, type Tokens } from "marked";
import hljs from "highlight.js";

function escapeHtml(raw: string): string {
  return raw
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

function normalizeLanguage(lang?: string): string {
  const cleaned = (lang || "").trim().toLowerCase();
  if (!cleaned) return "plaintext";
  if (cleaned === "c++" || cleaned === "cc" || cleaned === "cxx") return "cpp";
  if (cleaned === "py") return "python";
  if (cleaned === "golang") return "go";
  if (cleaned === "rs") return "rust";
  if (cleaned === "ts") return "typescript";
  if (cleaned === "js") return "javascript";
  return cleaned;
}

const renderer = {
  code({ text, lang }: Tokens.Code): string {
    const normalized = normalizeLanguage(lang);
    const displayLang = (lang || "text").trim() || "text";
    let highlighted: string;
    if (normalized !== "plaintext" && hljs.getLanguage(normalized)) {
      highlighted = hljs.highlight(text, { language: normalized }).value;
    } else {
      highlighted = escapeHtml(text);
    }
    const encodedRaw = encodeURIComponent(text);
    return `
      <div class="code-block">
        <div class="code-header">
          <span class="code-lang">${escapeHtml(displayLang)}</span>
          <button type="button" class="copy-code-btn" data-code="${encodedRaw}">复制代码</button>
        </div>
        <pre><code class="hljs language-${escapeHtml(normalized)}">${highlighted}</code></pre>
      </div>
    `;
  },
  html({ text }: Tokens.HTML | Tokens.Tag): string {
    return escapeHtml(text);
  },
};

const markedInstance = new Marked({
  gfm: true,
  breaks: true,
});
markedInstance.use({ renderer });

export function renderMarkdown(markdownText: string): string {
  if (!markdownText) return "";
  return markedInstance.parse(markdownText) as string;
}
