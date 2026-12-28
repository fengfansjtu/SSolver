import katex from "katex";
import { MESSAGES, type Messages } from "./i18n.ts";
import type { UiLanguage } from "./types";
import {
  Marked,
  Tokenizer,
  type RendererObject,
  type TokenizerAndRendererExtension,
  type Tokens,
} from "marked";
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
  checkbox({ checked }: Tokens.Checkbox): string {
    return checked ? "☑" : "☐";
  },
});

interface MathToken extends Tokens.Generic {
  type: "blockMath" | "inlineMath";
  raw: string;
  text: string;
  displayMode: boolean;
}

/** Cap formula length and forbid TeX macro definitions so untrusted output cannot stall the UI
 *  via quadratic macro expansion (`\def\a{...}\a\a...`) or deep recursion (`RangeError`). */
const MAX_MATH_LENGTH = 2000;
const MACRO_DEF_RE = /\\(?:[gex]?def|let|futurelet|(?:re|provide)?newcommand)(?![A-Za-z])/;
/** Rejects closing `$` when followed by digits, `$`, `_`, or ASCII identifiers (e.g. `$5，复杂度为$O(n)$`,
 *  `$HOME/bin:$PATH`, `$FOO,$BAR`), while allowing English suffixes such as `$k$th` or `$O(n)$s`. */
const FORBIDDEN_AFTER_DOLLAR = /^(?:\d|\$|(?!(?:st|nd|rd|th|s)\b)[A-Za-z_])/;

const KATEX_OPTIONS = {
  // Model output is untrusted (prompt injection), so disallow \href, \url, \includegraphics and \html*.
  trust: false,
  strict: "ignore" as const,
  throwOnError: false,
  maxSize: 20,
  maxExpand: 1000,
  errorColor: "var(--text-muted)",
};

function renderMath(tex: string, displayMode: boolean): string | null {
  if (tex.length > MAX_MATH_LENGTH || MACRO_DEF_RE.test(tex)) return null;
  try {
    return katex.renderToString(tex, { ...KATEX_OPTIONS, displayMode });
  } catch {
    return null;
  }
}

function isEscaped(src: string, index: number): boolean {
  let backslashes = 0;
  for (let i = index - 1; i >= 0 && src[i] === "\\"; i--) backslashes++;
  return backslashes % 2 === 1;
}

/** Finds the first unescaped `close` delimiter from `from`, refusing to cross blank lines or code fences. */
function findClosingDelimiter(src: string, from: number, close: string): number {
  for (let i = from; i <= src.length - close.length; i++) {
    if (src[i] === "\n") {
      if (src[i + 1] === "\n") return -1;
      if (/^[ \t]*(?:`{3,}|~{3,})/.test(src.slice(i + 1))) return -1;
    }
    if (src.startsWith(close, i) && !isEscaped(src, i)) return i;
  }
  return -1;
}

function tokenizeBlockMathDelimiter(src: string, openRe: RegExp, close: string): MathToken | undefined {
  const open = openRe.exec(src);
  if (!open) return undefined;
  const openEnd = open[0].length;
  const closeIdx = findClosingDelimiter(src, openEnd, close);
  if (closeIdx === -1) return undefined;
  const trailing = /^[ \t]*(?:\n|$)/.exec(src.slice(closeIdx + close.length));
  if (!trailing) return undefined;
  const body = src.slice(openEnd, closeIdx).trim();
  if (!body) return undefined;
  return {
    type: "blockMath",
    raw: src.slice(0, closeIdx + close.length + trailing[0].length),
    text: body,
    displayMode: true,
  };
}

const blockMathExtension: TokenizerAndRendererExtension = {
  name: "blockMath",
  level: "block",
  start(src: string) {
    return src.match(/^[ ]{0,3}(?:\$\$|\\\[)/m)?.index;
  },
  tokenizer(src: string) {
    return (
      tokenizeBlockMathDelimiter(src, /^[ ]{0,3}\$\$/, "$$") ??
      tokenizeBlockMathDelimiter(src, /^[ ]{0,3}\\\[/, "\\]")
    );
  },
  renderer(token) {
    const math = token as MathToken;
    const rendered = renderMath(math.text, true);
    return rendered ? `${rendered}\n` : `<p>${escapeHtml(math.raw.trim())}</p>\n`;
  },
};

function tokenizeDelimitedInlineMath(
  src: string,
  open: string,
  close: string,
  displayMode: boolean,
): MathToken | undefined {
  if (!src.startsWith(open)) return undefined;
  const closeIdx = findClosingDelimiter(src, open.length, close);
  if (closeIdx === -1) return undefined;
  const body = src.slice(open.length, closeIdx).trim();
  if (!body || body.includes("`")) return undefined;
  return {
    type: "inlineMath",
    raw: src.slice(0, closeIdx + close.length),
    text: body,
    displayMode,
  };
}

function matchInlineMath(src: string, prevChar: string): MathToken | undefined {
  const delimited =
    tokenizeDelimitedInlineMath(src, "$$", "$$", true) ??
    tokenizeDelimitedInlineMath(src, "\\[", "\\]", true) ??
    tokenizeDelimitedInlineMath(src, "\\(", "\\)", false);
  if (delimited) return delimited;

  // Single-dollar inline math: reject leading/trailing space, newlines, backticks, trailing currency
  // (`100$`), and currency/env-var pairs (`$5 ... $O(n)$`, `$HOME:$PATH`, `$FOO,$BAR`).
  if (src[0] !== "$" || src[1] === "$" || src.length < 3) return undefined;
  if (/\d/.test(prevChar) || /[\s`]/.test(src[1])) return undefined;
  for (let i = 1; i < src.length; i++) {
    if (src[i] === "\n" || src[i] === "`") return undefined;
    if (src[i] === "$" && !isEscaped(src, i)) {
      if (/\s/.test(src[i - 1])) return undefined;
      if (FORBIDDEN_AFTER_DOLLAR.test(src.slice(i + 1))) return undefined;
      return {
        type: "inlineMath",
        raw: src.slice(0, i + 1),
        text: src.slice(1, i),
        displayMode: false,
      };
    }
  }
  return undefined;
}

/** Replaces inline math spans in `maskedSrc` with equal-length placeholders so `emStrong` does not
 *  pair `*`/`_` inside a formula with outer text (e.g. `n*m 的矩阵，复杂度 $O(n*m)$` or `*$a^*$*`).
 *  Scans `src` because marked has already masked `\(`/`\[` escapes inside `maskedSrc`. */
function maskMath(src: string, maskedSrc: string): string {
  let out = "";
  let cursor = 0;
  let i = 0;
  while (i < src.length) {
    if (src[i] === "`") {
      let ticks = 1;
      while (src[i + ticks] === "`") ticks++;
      const close = src.indexOf("`".repeat(ticks), i + ticks);
      if (close !== -1) {
        let end = close + ticks;
        while (src[end] === "`") end++;
        if (end - close === ticks) {
          i = end;
          continue;
        }
      }
      i += ticks;
      continue;
    }
    if (
      src[i] === "\\" &&
      i + 1 < src.length &&
      !src.startsWith("\\(", i) &&
      !src.startsWith("\\[", i)
    ) {
      i += 2;
      continue;
    }
    const prevChar = i > 0 ? src[i - 1] : "";
    const math = matchInlineMath(src.slice(i), prevChar);
    if (math) {
      out += maskedSrc.slice(cursor, i) + "a".repeat(math.raw.length);
      i += math.raw.length;
      cursor = i;
      continue;
    }
    i++;
  }
  return out + maskedSrc.slice(cursor);
}

const inlineMathExtension: TokenizerAndRendererExtension = {
  name: "inlineMath",
  level: "inline",
  start(src: string) {
    return src.match(/\$|\\[\(\[]/)?.index;
  },
  tokenizer(src: string, tokens) {
    const prev = tokens[tokens.length - 1];
    const prevChar = prev?.raw ? prev.raw.slice(-1) : "";
    return matchInlineMath(src, prevChar);
  },
  renderer(token) {
    const math = token as MathToken;
    return renderMath(math.text, math.displayMode) ?? escapeHtml(math.raw);
  },
};

/** Caches `maskMath` results per `maskedSrc` during a single `renderMarkdown` call so repeated
 *  `*`/`_` delimiters in one paragraph do not trigger O(n^2) rescans. */
const maskCache = new Map<string, { src: string; masked: string }>();

function createMarked(language: UiLanguage): Marked {
  const marked = new Marked({ gfm: true, breaks: true });
  marked.use({
    renderer: createRenderer(MESSAGES[language]),
    // Loose list items hold inline-lexed `text` tokens that marked's parser renders once into HTML
    // and then passes through `text()` again with `escaped: true`. Our `text()` intentionally
    // ignores `escaped` to prevent HTML injection, so promote them to paragraphs before rendering.
    walkTokens(token) {
      if (token.type !== "list_item" || !token.loose) return;
      for (const child of token.tokens ?? []) {
        if (child.type === "text" && "tokens" in child && child.tokens) {
          child.type = "paragraph";
        }
      }
    },
    tokenizer: {
      emStrong(src, maskedSrc, prevChar) {
        if (src[0] !== "*" && src[0] !== "_") return undefined;
        let cached = maskCache.get(maskedSrc);
        if (!cached || !cached.src.endsWith(src)) {
          if (maskCache.size >= 16) maskCache.clear();
          const tail = maskedSrc.slice(maskedSrc.length - src.length);
          cached = { src, masked: maskMath(src, tail) };
          maskCache.set(maskedSrc, cached);
        }
        const masked = cached.masked.slice(cached.masked.length - src.length);
        return Tokenizer.prototype.emStrong.call(this, src, masked, prevChar);
      },
    },
    extensions: [blockMathExtension, inlineMathExtension],
  });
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
  try {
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
  } catch {
    return `<p>${escapeHtml(markdownText).replace(/\n/g, "<br>")}</p>`;
  } finally {
    maskCache.clear();
  }
}
