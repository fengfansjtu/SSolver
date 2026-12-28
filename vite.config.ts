import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { katexWoff2Only } from "./vite.katex.ts";

const host = process.env.TAURI_DEV_HOST;

export default defineConfig({
  plugins: [react(), katexWoff2Only()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    hmr: host
      ? {
          protocol: "ws",
          host,
          port: 1421,
        }
      : undefined,
    watch: {
      ignored: ["**/src-tauri/**"],
    },
  },
});
