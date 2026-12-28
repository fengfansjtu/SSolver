import { fileURLToPath } from "node:url";
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { katexWoff2Only } from "../vite.katex.ts";
import tauri from "../src-tauri/tauri.conf.json" with { type: "json" };

const here = (path: string) => fileURLToPath(new URL(path, import.meta.url));

export default defineConfig({
  root: here("."),
  // Relative, so that the site works at a domain root as well as under /SSolver/.
  base: "./",
  plugins: [react(), katexWoff2Only()],
  define: { __APP_VERSION__: JSON.stringify(tauri.version) },
  build: {
    outDir: here("../dist-site"),
    emptyOutDir: true,
    rollupOptions: { input: ["index.html", "en/index.html", "overlay.html"].map(here) },
  },
});
