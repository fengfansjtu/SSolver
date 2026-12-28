import type { Plugin } from "vite";

/** Drops legacy `.woff` / `.ttf` fallbacks from KaTeX CSS (every WebView/browser we target supports woff2). */
export function katexWoff2Only(): Plugin {
  return {
    name: "katex-woff2-only",
    enforce: "pre",
    transform(code, id) {
      if (!id.replace(/\\/g, "/").endsWith("/katex/dist/katex.min.css")) return null;
      return {
        code: code.replace(/,url\(fonts\/KaTeX_[^)]+\.(?:woff|ttf)\) format\("[^"]+"\)/g, ""),
        map: null,
      };
    },
  };
}
