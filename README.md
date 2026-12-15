# ScreenSolver MVP

基于 **Tauri v2 + Rust + React** 构建的跨平台（**Windows + Linux X11 / Wayland**）置顶浮窗识题助手。

按下全局快捷键后自动隐藏浮窗、截取当前所在屏幕（或长题多屏拼接），通过 **OpenAI 兼容视觉大模型 API** 流式输出：
1. 题目理解与关键约束
2. 解题思路
3. 复杂度分析
4. 参考代码（**默认 `C++`**，可在界面下拉框随时切换 `Python` / `Java` / `Go` / `Rust` / `TypeScript` 并一键重新生成）

---

## 核心特性

- **半透明始终置顶浮窗**：无边框悬浮窗默认开启 Always-on-Top（可随时在标题栏点击「置顶」切换）并支持 **15%–100% 透明度实时调节**（默认 85%），窗口高度随内容自动伸缩，截屏时自动临时隐藏自身并在完成后自动恢复置顶。
- **Windows & Linux 双端支持**
  - **Linux X11**：纯 Rust `x11rb` + `randr` 直连 X11 截屏，自动识别鼠标所在显示器，支持多屏。
  - **Linux Wayland**：自动回退 `grim` / `spectacle` / `gnome-screenshot`，并内置本地 HTTP 控制接口（默认 `127.0.0.1:18765`）供系统快捷键通过 `curl` 触发。
  - **Windows**：基于 `xcap` + Win32 `GetCursorPos` 自动截取鼠标所在显示器（或全部显示器拼接）。
- **无痛处理长题**：支持先按 `Alt+Shift+A` 追加截屏、滚屏后再按 `Alt+Shift+S` 合并发送分析。
- **OpenAI 兼容接口**：支持 OpenAI、Gemini（OpenAI 兼容端点）、OpenRouter、OneAPI/NewAPI 中转或本地 Ollama / vLLM 多模态模型。
- **一键复制**：流式 Markdown + 语法高亮渲染，支持单代码块「复制代码」与「复制全文」。

---

## 默认快捷键

| 快捷键 | 功能 | 说明 |
| :--- | :--- | :--- |
| `Alt+Shift+S` | **全屏解题** | 自动隐藏本窗口 → 截取当前显示器 → 识别并输出思路与代码 |
| `Alt+Shift+A` | **追加截屏** | 暂存当前屏幕截图，适合长题滚屏分段截取 |
| `Alt+Shift+H` | **显示 / 隐藏** | 切换浮窗显示状态（窗口聚焦时按 `Esc` 也可快速隐藏） |

### Linux Wayland 系统快捷键触发方式

Wayland 桌面安全策略会阻止后台程序直接注册全局快捷键。可在 GNOME / KDE / Hyprland 的「系统快捷键设置」中绑定以下命令：

```bash
# 全屏解题
curl -s http://127.0.0.1:18765/solve

# 追加截屏（长题拼接）
curl -s http://127.0.0.1:18765/append

# 显示 / 隐藏浮窗
curl -s http://127.0.0.1:18765/toggle
```

> Wayland 环境下请按桌面环境安装对应截屏命令之一：`grim`（wlroots / Hyprland / Sway）、`spectacle`（KDE Plasma）或 `gnome-screenshot`（GNOME）。

---

## 构建与运行

### 1. 环境准备

- **Rust**（`rustc` / `cargo`）与 **Node.js**（18+）
- **Linux（Ubuntu / Debian）系统依赖**：
  ```bash
  sudo apt-get update
  sudo apt-get install -y libwebkit2gtk-4.1-dev libgtk-3-dev libssl-dev pkg-config build-essential
  ```
- **Windows**：安装 Microsoft Visual Studio C++ Build Tools 与 WebView2（Windows 10/11 通常已自带）。

### 2. 开发模式运行

```bash
npm install
npm run tauri:dev
```

### 3. 打包构建

```bash
npm install
npm run tauri:build
```

---

## 接口配置说明

打开右上角 **「设置」**，或直接编辑配置文件：
- Linux: `~/.config/screen-solver-mvp/config.json`
- Windows: `%APPDATA%\screen-solver-mvp\config.json`

如果未在界面中填写 API Key，程序会自动回退读取环境变量 `OPENAI_API_KEY`。

常见 OpenAI 兼容配置示例：
- **OpenAI**：Base URL `https://api.openai.com/v1`，Model `gpt-4o`
- **OpenRouter**：Base URL `https://openrouter.ai/api/v1`，Model `google/gemini-2.5-flash` 或 `openai/gpt-4o`
- **本地 Ollama**：Base URL `http://127.0.0.1:11434/v1`，Model `qwen2.5vl:7b`（本地地址可留空 API Key）
