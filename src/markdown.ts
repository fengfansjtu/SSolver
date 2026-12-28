import { MESSAGES, type Messages } from "./i18n.ts";
import type { UiLanguage } from "./types";
import { Marked, type RendererObject, type Tokens } from "marked";
import hljs from "highlight.js/lib/core";
import bash from "highlight.js/lib/languages/bash";
import c from "highlight.js/lib/languages/c";
import cpp from "highlight.js/lib/languages/cpp";
import go from "highlight.js/lib/languages/go";
import java from "highlight.js/lib/languages/java";
import javascript from "highlight.js/lib/languages/javascript";
import json from "highlight.js/lib/languages/json";
import plaintext from "highlight.js/lib/languages/plaintext";
import python from "highlight.js/lib/languages/python";
import rust from "highlight.js/lib/languages/rust";
import sql from "highlight.js/lib/languages/sql";
import typescript from "highlight.js/lib/languages/typescript";

// Only bundle the grammars the solver actually produces (full highlight.js is ~1 MB).
hljs.registerLanguage("bash", bash);
hljs.registerLanguage("c", c);
hljs.registerLanguage("cpp", cpp);
hljs.registerLanguage("go", go);
hljs.registerLanguage("java", java);
hljs.registerLanguage("javascript", javascript);
hljs.registerLanguage("json", json);
hljs.registerLanguage("plaintext", plaintext);
hljs.registerLanguage("python", python);
hljs.registerLanguage("rust", rust);
hljs.registerLanguage("sql", sql);
hljs.registerLanguage("typescript", typescript);

function escapeHtml(raw: string): string {
  return raw
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

/** Escapes markdown text but keeps entities such as `&lt;` that the model already wrote. */
function escapeText(raw: string): string {
  return escapeHtml(raw).replace(/&amp;(#\d{1,7}|#[xX][0-9a-fA-F]{1,6}|\w+);/g, "&$1;");
}

/** The highlight.js name or alias for the info string of a code fence, which models also write as
 *  `c++17`, `python3` or `cpp title="main.cpp"`. */
function normalizeLanguage(lang?: string): string {
  const [name] = (lang || "").trim().toLowerCase().split(/[\s,{]/);
  if (!name) return "plaintext";
  const withoutVersion = name.replace(/\d.*$/, "");
  return !hljs.getLanguage(name) && hljs.getLanguage(withoutVersion) ? withoutVersion : name;
}

/** Returns the href only when it is a plain http(s) URL; anything else (javascript:, data:, file:...) is dropped. */
function safeHttpUrl(href: string): string | null {
  try {
    const url = new URL(href);
    return url.protocol === "http:" || url.protocol === "https:" ? url.href : null;
  } catch {
    return null;
  }
}

// Model output is untrusted (a screenshot can carry prompt-injection text), so:
// - raw HTML is escaped,
// - links never navigate the overlay webview: they render as inert text with the URL in a tooltip,
// - images are never loaded (an external <img> would let the page exfiltrate data).
const createRenderer = (t: Messages): RendererObject => ({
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
          <button type="button" class="copy-code-btn" data-code="${encodedRaw}">${t.copyCode}</button>
        </div>
        <pre><code class="hljs language-${escapeHtml(normalized)}">${highlighted}</code></pre>
      </div>
    `;
  },
  html({ text }: Tokens.HTML | Tokens.Tag): string {
    return escapeHtml(text);
  },
  // marked passes text after an inline <code>/<pre>/<kbd>/<script> tag through unescaped, on the
  // assumption that such raw HTML is wanted. Here it never is, so ignore its `escaped` flag.
  text(token: Tokens.Text | Tokens.Escape): string {
    return "tokens" in token && token.tokens
      ? this.parser.parseInline(token.tokens)
      : escapeText(token.text);
  },
  link({ href, tokens }: Tokens.Link): string {
    const inner = this.parser.parseInline(tokens);
    const safe = safeHttpUrl(href);
    if (!safe) return inner;
    return `<span class="md-link" title="${escapeHtml(safe)}">${inner}</span>`;
  },
  image({ href, text }: Tokens.Image): string {
    const label = (text || href || "").trim();
    return `<span class="md-image-placeholder">${escapeHtml(t.image(label))}</span>`;
  },
});

function createMarked(language: UiLanguage): Marked {
  const marked = new Marked({ gfm: true, breaks: true });
  marked.use({ renderer: createRenderer(MESSAGES[language]) });
  return marked;
}

const MARKED: Record<UiLanguage, Marked> = { zh: createMarked("zh"), en: createMarked("en") };

/** Splits off a trailing unclosed fenced code block while streaming so highlight.js only runs
 *  on completed blocks, avoiding repeated full-block highlighting every 80ms. */
function splitTrailingUnclosedFence(text: string): { prefix: string; openLang: string; openBody: string } | null {
  const lines = text.split("\n");
  let openIdx = -1;
  let openLang = "";
  for (let i = 0; i < lines.length; i++) {
    const m = lines[i].match(/^```([^\n`]*)$/);
    if (!m) continue;
    if (openIdx === -1) {
      openIdx = i;
      openLang = m[1].trim();
    } else {
      openIdx = -1;
      openLang = "";
    }
  }
  if (openIdx === -1) return null;
  return {
    prefix: lines.slice(0, openIdx).join("\n"),
    openLang,
    openBody: lines.slice(openIdx + 1).join("\n"),
  };
}

/** `uiLanguage` is the one of the labels that are added, such as on the copy buttons. */
export function renderMarkdown(
  markdownText: string,
  uiLanguage: UiLanguage,
  streaming = false,
): string {
  if (!markdownText) return "";
  const marked = MARKED[uiLanguage];
  if (streaming) {
    const split = splitTrailingUnclosedFence(markdownText);
    if (split) {
      const prefixHtml = split.prefix ? (marked.parse(split.prefix) as string) : "";
      const displayLang = split.openLang || "text";
      const escapedBody = escapeHtml(split.openBody);
      return `${prefixHtml}
        <div class="code-block">
          <div class="code-header">
            <span class="code-lang">${escapeHtml(displayLang)}</span>
          </div>
          <pre><code class="hljs">${escapedBody}</code></pre>
        </div>
      `;
    }
  }
  return marked.parse(markdownText) as string;
}
