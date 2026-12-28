<p align="center">
  <img src="src-tauri/icons/icon.png" alt="SSolver icon" width="128" height="128">
</p>

<h1 align="center">SSolver</h1>

<p align="center"><a href="README.md">简体中文</a> | English</p>

<p align="center"><a href="https://ssolver.cc.cd/en/"><b>Website and live demo</b></a> · <a href="https://github.com/fengfansjtu/SSolver/releases/latest">Download the latest version</a></p>

A cross-platform (**Windows + Linux X11 / Wayland**) always-on-top overlay that reads problems off your screen and solves them, built with **Tauri v2 + Rust + React**.

Press a global hotkey and SSolver hides its overlay, captures the current screen (or several captures for a long problem), and streams an answer from an **OpenAI-compatible vision model API**:
1. What the problem asks and its key constraints
2. The approach
3. Complexity analysis
4. Reference code (**`C++` by default**; switch to `Python` / `Java` / `Go` / `Rust` / `TypeScript` in the drop-down at any time and regenerate with one click)

> The interface and the answers are available in English and Chinese. A new installation follows the language of your system; to change it, use the first entry in the settings. Installations that were updated from version 0.2.0 or earlier, which were in Chinese only, stay in Chinese until you do.

---

## Features

- **Translucent, always-on-top overlay**: a borderless window that stays on top by default (toggle with "Pin" in the title bar), with **opacity adjustable from 15% to 100%** (85% by default). Its height follows the content; if you resize it by hand it keeps your height until you click "Auto height" in the title bar. On Windows 10/11, `WDA_EXCLUDEFROMCAPTURE` is on by default and hides the overlay from screenshots and screen recordings, so captures do not flicker. You can turn it off in the settings, and SSolver falls back to briefly hiding the window where it is not supported.
- **System tray, no taskbar button**: the main window uses `skipTaskbar` and lives in the system tray only. Left-click the tray icon to show or hide the overlay; right-click it to solve, add a screenshot, toggle click-through, or quit completely ("Quit SSolver"). The title bar also has a "Quit" button. Starting SSolver again brings up the running overlay instead of opening a second copy.
- **Windows and Linux**
  - **Linux X11**: captures the screen directly through pure-Rust `x11rb` + `randr` and picks the monitor the mouse is on. With "All monitors", each monitor is sent as its own picture so that text stays sharp.
  - **Linux Wayland**: falls back to `grim` / `spectacle` / `gnome-screenshot`, and offers a local HTTP control API (`127.0.0.1:18765` by default) that system shortcuts can call with `curl`.
  - **Windows**: uses `xcap` + Win32 `GetCursorPos` to capture the monitor the mouse is on (or all monitors, one picture each).
- **Long problems**: press `Alt+Shift+S` to capture and solve the first screen. If the problem continues, scroll down and press `Alt+Shift+A` to add another screenshot; all of them are then analyzed together.
- **Typed questions and follow-ups**: use the input box at the bottom to type a problem, or to ask follow-up questions about the current screenshots or answer.
- **Several model backends**
  - **OpenAI-compatible API**: OpenAI, Gemini (through its OpenAI-compatible endpoint), OpenRouter, OneAPI/NewAPI relays, or local multimodal models on Ollama / vLLM.
  - **Local `agy` CLI (no API key)**: uses the Antigravity CLI (`agy`) you are already logged in to, and its Gemini quota, to read the screenshots and stream the answer.
  - **Local `claude` CLI (no API key)**: uses your Claude Code CLI (`claude`) with its existing subscription login or environment variables. Only the `Read` tool is enabled, for opening the screenshots (it cannot run commands or modify files), and no session is saved. Both the thinking and the answer are streamed.
  - **Local `codex` CLI (no API key)**: uses your OpenAI Codex CLI (`codex`) and its logged-in quota. Screenshots are passed with `--image` in a read-only sandbox, and no session is saved.
  - **Model drop-down**: with a local CLI backend, the settings panel asks the CLI itself which models are available and lists them (this uses no quota). Click "Refresh" to ask again. You can also pick "CLI default model", or "Custom model ID…" to type one in.
- **English and Chinese**: the interface, the tray menu, messages and the answers of the model are all in the language chosen in the settings.
- **Updates from within the app**: SSolver checks the latest GitHub release at startup and once a day, and shows a notice at the top of the overlay when there is a new version. "Update and restart" downloads it, verifies its signature and installs it (`.deb` / `.rpm` packages ask for your system password). The check uses the proxy address of the current backend, or the system proxy if that is empty. You can turn it off in the settings, or check by hand with "Check now".
- **One-click copy**: streaming Markdown with syntax highlighting; copy a single code block ("Copy code") or the full answer ("Copy all").

---

## Default hotkeys

| Hotkey | Action | Description |
| :--- | :--- | :--- |
| `Alt+Shift+S` | **Solve the screen** | Starts a new problem: hides the overlay → captures the current monitor → recognizes the problem and gives the approach and code |
| `Alt+Shift+A` | **Add a screenshot** | After scrolling, adds the current screen to the same problem and immediately analyzes all screenshots together |
| `Alt+Shift+H` | **Show / hide** | Shows or hides the overlay (`Esc` also hides it while it has focus) |
| `Alt+Shift+T` | **Click-through** | Turns click-through on or off: while it is on, the overlay is display-only, and clicks and scrolling go to the window below |

> While click-through is on, the overlay cannot be clicked or dragged. Turn it off with `Alt+Shift+T`, the tray menu or the `/click-through` HTTP endpoint. You can also turn it on with "Click-thru" in the title bar or in the settings; the state is saved in the configuration.

### System shortcuts on Linux Wayland

Wayland's security model stops background programs from registering global hotkeys. Bind the commands below in the system shortcut settings of GNOME / KDE / Hyprland instead.

All endpoints except `/health` require an **access token**, so that no web page can secretly trigger a capture with something like `<img src="http://127.0.0.1:18765/solve">`. The token is generated on first start and stored in the `http_token` field of the configuration file. The bottom of the settings panel shows the full commands with your token, ready to copy:

```bash
# Solve the screen
curl -s "http://127.0.0.1:18765/solve?token=<http_token>"

# Add a screenshot and solve again (for long problems)
curl -s "http://127.0.0.1:18765/append?token=<http_token>"

# Show / hide the overlay
curl -s "http://127.0.0.1:18765/toggle?token=<http_token>"

# Turn click-through on / off
curl -s "http://127.0.0.1:18765/click-through?token=<http_token>"
```

The token can also be sent as a header: `curl -s -H "X-SSolver-Token: <http_token>" http://127.0.0.1:18765/solve`. Requests with an `Origin` header, meaning those from web pages, are always rejected. Restart SSolver after changing the port. If another program is using the port, a warning appears at the top of the overlay.

> On Wayland, install the screenshot command for your desktop: `grim` (wlroots / Hyprland / Sway), `spectacle` (KDE Plasma) or `gnome-screenshot` (GNOME).

---

## Build and run

### 1. Prerequisites

- **Rust** (`rustc` / `cargo`) and **Node.js** (`>=22.12.0`: Vite 8 requires it, and `--experimental-strip-types`, which `npm test` uses, is not available in Node 20; `.nvmrc` in the repository root already selects 22)
- **System packages on Linux (Ubuntu / Debian)**:
  ```bash
  sudo apt-get update
  sudo apt-get install -y libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev libssl-dev pkg-config build-essential
  ```
- **Windows**: Microsoft Visual Studio C++ Build Tools and WebView2 (usually preinstalled on Windows 10/11).

### 2. Run in development mode

```bash
npm install
npm run tauri:dev
```

### 3. Build installers

```bash
npm install
npm run tauri:build
```

### 4. Release with GitHub Actions

Push a tag that matches `version` in `src-tauri/tauri.conf.json`. GitHub Actions then builds for Linux and Windows and creates a draft release with the installers, which you review and publish on the Releases page:

```bash
git tag v0.1.0
git push origin v0.1.0
```

Releases need a signing key, which you create once. The app only installs updates signed with it:

```bash
npx @tauri-apps/cli signer generate -w ~/.tauri/ssolver.key
```

- Put the content of `~/.tauri/ssolver.key.pub` into `plugins.updater.pubkey` in `src-tauri/tauri.conf.json`.
- Store the content of `~/.tauri/ssolver.key` and the password you chose as the repository secrets `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.
- Keep a backup of the private key. Without it, installed copies can no longer update themselves and have to be reinstalled by hand.

Installed copies can only read releases of a public repository. Drafts and pre-releases are not offered to users.

---

## Configuration

Open **Settings** in the top right corner, or edit the configuration file directly:
- Linux: `~/.config/ssolver/config.json`
- Windows: `%APPDATA%\ssolver\config.json`

Configurations from older versions (the `screen-solver-mvp/` directory, or `ssovler/` from v0.1.3) are read automatically at startup and written to the new location the first time you save the settings. The old `X-ScreenSolver-Token` / `X-SSovler-Token` headers still work.

If no API key is set in the interface, SSolver uses the `OPENAI_API_KEY` environment variable.

If the proxy address of the API backend is empty, SSolver follows environment variables such as `HTTP_PROXY` / `HTTPS_PROXY`, and on Windows also the system proxy. Local addresses such as `localhost` / `127.0.0.1` are always reached directly.

A local CLI may take up to 600 seconds per answer by default, and is also stopped after half of that time without any output. For models that think for a long time, raise "Local CLI timeout" in the settings (60–3600 seconds).

Example configurations:
- **Local `agy` CLI (no API key)**: choose the local agy CLI under Settings → Model backend and make sure you have logged in with `agy login` in a terminal. Models such as `gemini-4-hydrogen-medium` / `gemini-4-carbon-medium` / `gemini-4-neon-high` are then ready to use. If no system-wide proxy is active, you can enter a Clash proxy address in the settings (such as `http://127.0.0.1:7897` or `http://127.0.0.1:7890`).
- **Local `claude` / `codex` CLI (no API key)**: choose the local Claude Code CLI or Codex CLI under Settings → Model backend, and make sure you are logged in to that CLI in a terminal (`claude` / `codex login`). A model name (such as `sonnet`, `opus`, `gpt-6.2-sol`, `gpt-6.3-astra`, `gpt-6.1-terra`) and a proxy address are optional.
- **Gemini OpenAI-compatible endpoint**: Base URL `https://generativelanguage.googleapis.com/v1beta/openai`, Model `gemini-2.5-flash`
- **OpenAI**: Base URL `https://api.openai.com/v1`, Model `gpt-4o`
- **OpenRouter**: Base URL `https://openrouter.ai/api/v1`, Model `google/gemini-2.5-flash` or `openai/gpt-4o`
- **Local Ollama**: Base URL `http://127.0.0.1:11434/v1`, Model `qwen2.5vl:7b` (the API key may be left empty for local addresses)

---

## License

The source code of SSolver is publicly available, but **commercial use requires a separate license**:

- **Noncommercial use is free** under the [PolyForm Noncommercial License 1.0.0](LICENSE.md). Personal study, research and hobby projects, as well as schools, charities, public research organizations, government institutions and the like, may use, modify and distribute it free of charge. When you distribute it, include the full license text or its URL and keep the Required Notice line below.
- **Commercial use requires a commercial license**, for example to use SSolver in a company's business (including internally) or to integrate it into paid products and services. Please [open an issue](https://github.com/fengfansjtu/SSolver/issues/new) with "Commercial license" in the title.

Required Notice: Copyright 2026 fengfansjtu (https://github.com/fengfansjtu/SSolver)

This is a summary for convenience; the text of [LICENSE.md](LICENSE.md) is what applies. Third-party dependencies are covered by their own licenses.

Before contributing, please read the contribution terms in [CONTRIBUTING.en.md](CONTRIBUTING.en.md).
