<p align="center">
  <img src="src-tauri/icons/icon.png" alt="SSolver 图标" width="128" height="128">
</p>

<h1 align="center">SSolver</h1>

<p align="center">简体中文 | <a href="README.en.md">English</a></p>

<p align="center"><a href="https://ssolver.cc.cd/"><b>官网与在线演示</b></a> · <a href="https://github.com/fengfansjtu/SSolver/releases/latest">下载最新版</a></p>

基于 **Tauri v2 + Rust + React** 构建的跨平台（**Windows + Linux X11 / Wayland**）置顶浮窗识题助手。

按下全局快捷键后自动隐藏浮窗、截取当前所在屏幕（或长题多次截图），通过 **OpenAI 兼容视觉大模型 API** 流式输出：
1. 题目理解与关键约束
2. 解题思路
3. 复杂度分析
4. 参考代码（**默认 `C++`**，可在界面下拉框随时切换 `Python` / `Java` / `Go` / `Rust` / `TypeScript` 并一键重新生成）

---

## 核心特性

- **半透明始终置顶浮窗**：无边框悬浮窗默认开启 Always-on-Top（可随时在标题栏点击「置顶」切换）并支持 **15%–100% 透明度实时调节**（默认 85%），窗口高度随内容自动伸缩（手动拖动调整高度后保持不变，点标题栏「自动高度」恢复）；Windows 10/11 下默认开启 `WDA_EXCLUDEFROMCAPTURE` 截屏/录屏隐身（截屏全程不闪烁，亦可在设置中关闭或自动回退临时隐藏）。
- **系统托盘与隐藏任务栏**：主窗口开启 `skipTaskbar` 不在任务栏占位，仅常驻系统托盘图标；左键点击托盘图标可快速显示/隐藏浮窗，右键菜单支持全屏解题、追加后续截图、切换鼠标穿透与「彻底退出 SSolver」，标题栏右上角亦提供「退出」按钮。重复启动不会开出第二个实例，而是唤出已在运行的浮窗。
- **Windows & Linux 双端支持**
  - **Linux X11**：纯 Rust `x11rb` + `randr` 直连 X11 截屏，自动识别鼠标所在显示器；选择「全部显示器」时每个显示器各发一张截图，保证文字清晰。
  - **Linux Wayland**：自动回退 `grim` / `spectacle` / `gnome-screenshot`，并内置本地 HTTP 控制接口（默认 `127.0.0.1:18765`）供系统快捷键通过 `curl` 触发。
  - **Windows**：基于 `xcap` + Win32 `GetCursorPos` 自动截取鼠标所在显示器（或全部显示器，每个一张截图）。
- **无痛处理长题**：先按 `Alt+Shift+S` 截取首屏解题，发现题目还有下文时滚屏按 `Alt+Shift+A`，自动追加后续截图并与前序截图合并重新分析。
- **直接输入与多轮追问**：底部内置输入窗口，既可直接输入文字题目求解，也可在当前截图或文字解答的基础上继续追问。
- **多模型后端支持**：
  - **OpenAI 兼容 API**：支持 OpenAI、Gemini（OpenAI 兼容端点）、OpenRouter、OneAPI/NewAPI 中转或本地 Ollama / vLLM 多模态模型。
  - **本机 `agy` CLI（免 API Key）**：直接复用本机已登录的 Antigravity CLI（`agy`）及其 Gemini 模型额度，流式读取截图并输出解答。
  - **本机 `claude` CLI（免 API Key）**：复用本机 Claude Code CLI（`claude`）及已登录订阅/环境变量，只开放读取截图的 `Read` 工具（不能执行命令或修改文件）、不保存会话记录，并流式输出思考过程与解答。
  - **本机 `codex` CLI（免 API Key）**：复用本机 OpenAI Codex CLI（`codex`）及已登录额度，在只读沙箱中通过 `--image` 识图并输出解答，不保存会话记录。
  - **模型下拉选择**：选用本机 CLI 后端时，设置面板会直接向该 CLI 查询当前可用的模型并列在下拉框中（不消耗额度），可点「刷新列表」重新获取；也可选「CLI 默认模型」，或选「自定义模型 ID…」手动填写。
- **中英文界面**：界面、托盘菜单、提示信息和模型解答均支持简体中文与英文，在设置最上方的「界面与解答语言」中切换。全新安装默认跟随系统语言；从 v0.2.0 及更早版本升级的保持中文。
- **应用内更新**：启动时及每天自动检查 GitHub 上的最新 Release，有新版本时在浮窗顶部提示，点「更新并重启」即可下载、校验签名并安装（`.deb` / `.rpm` 需要输入系统密码）。检查时使用当前后端的「代理地址」，留空则沿用系统代理；可在设置中关闭自动检查，或点「检查更新」手动检查。
- **一键复制**：流式 Markdown + 语法高亮渲染，支持单代码块「复制代码」与「复制全文」。

---

## 默认快捷键

| 快捷键 | 功能 | 说明 |
| :--- | :--- | :--- |
| `Alt+Shift+S` | **全屏解题** | 开启新题：自动隐藏本窗口 → 截取当前显示器 → 识别并输出思路与代码 |
| `Alt+Shift+A` | **追加后续截图** | 滚屏后追加当前屏截图到本题，自动合并所有截图并立即重新发送分析 |
| `Alt+Shift+H` | **显示 / 隐藏** | 切换浮窗显示状态（窗口聚焦时按 `Esc` 也可快速隐藏） |
| `Alt+Shift+T` | **鼠标穿透** | 开 / 关鼠标穿透：开启后浮窗只做透明显示，点击与滚轮直接作用于下方窗口 |

> 鼠标穿透开启后浮窗无法再被点击（也无法拖动），只能用 `Alt+Shift+T`、托盘菜单或 HTTP 接口 `/click-through` 关闭。也可点标题栏「穿透」按钮或在设置中勾选开启，状态会保存到配置中。

### Linux Wayland 系统快捷键触发方式

Wayland 桌面安全策略会阻止后台程序直接注册全局快捷键。可在 GNOME / KDE / Hyprland 的「系统快捷键设置」中绑定以下命令。

为防止任意网页通过 `<img src="http://127.0.0.1:18765/solve">` 之类的请求在后台偷偷触发截屏，除 `/health` 外的接口都需要携带**访问令牌**。令牌在首次启动时自动生成并保存在配置文件的 `http_token` 字段，「设置」面板底部会直接给出带令牌的完整命令，复制即可：

```bash
# 全屏解题
curl -s "http://127.0.0.1:18765/solve?token=<http_token>"

# 追加后续截图并自动重新解题（长题拼接）
curl -s "http://127.0.0.1:18765/append?token=<http_token>"

# 显示 / 隐藏浮窗
curl -s "http://127.0.0.1:18765/toggle?token=<http_token>"

# 开 / 关鼠标穿透
curl -s "http://127.0.0.1:18765/click-through?token=<http_token>"
```

也可以用请求头传令牌：`curl -s -H "X-SSolver-Token: <http_token>" http://127.0.0.1:18765/solve`。带 `Origin` 头的请求（即来自浏览器网页的请求）一律拒绝。修改端口后需重启应用生效；如果端口被其他程序占用，浮窗顶部会显示警告。

> Wayland 环境下请按桌面环境安装对应截屏命令之一：`grim`（wlroots / Hyprland / Sway）、`spectacle`（KDE Plasma）或 `gnome-screenshot`（GNOME）。

---

## 构建与运行

### 1. 环境准备

- **Rust**（`rustc` / `cargo`）与 **Node.js**（`>=22.12.0`：Vite 8 的要求，且 `npm test` 用到的 `--experimental-strip-types` 在 Node 20 上不可用；仓库根目录的 `.nvmrc` 已指定 22）
- **Linux（Ubuntu / Debian）系统依赖**：
  ```bash
  sudo apt-get update
  sudo apt-get install -y libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev libssl-dev pkg-config build-essential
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

### 4. 通过 GitHub Actions 发布

推送与 `src-tauri/tauri.conf.json` 中 `version` 一致的标签即可在 Linux 与 Windows 上自动编译，并生成带安装包的 Release 草稿（在仓库 Releases 页面确认后发布）：

```bash
git tag v0.1.0
git push origin v0.1.0
```

发布前需要准备一次更新签名密钥，应用只安装用它签名的更新包：

```bash
npx @tauri-apps/cli signer generate -w ~/.tauri/ssolver.key
```

- 把 `~/.tauri/ssolver.key.pub` 的内容填入 `src-tauri/tauri.conf.json` 的 `plugins.updater.pubkey`。
- 把 `~/.tauri/ssolver.key` 的内容和生成时设置的密码，分别存为仓库 Secrets `TAURI_SIGNING_PRIVATE_KEY` 和 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`。
- 妥善备份私钥：丢失后，已安装的版本无法再自动更新，只能手动重装。

仓库必须公开，已安装的应用才能读取 Release；草稿和预发布版本不会推送给用户。

---

## 接口配置说明

打开右上角 **「设置」**，或直接编辑配置文件：
- Linux: `~/.config/ssolver/config.json`
- Windows: `%APPDATA%\ssolver\config.json`

旧版本的配置（`screen-solver-mvp/` 或 v0.1.3 的 `ssovler/` 目录）会在启动时自动读取，首次保存设置后写入上面的新位置；旧的 `X-ScreenSolver-Token` / `X-SSovler-Token` 请求头也仍然有效。

如果未在界面中填写 API Key，程序会自动回退读取环境变量 `OPENAI_API_KEY`。

API 后端的「代理地址」留空时，沿用 `HTTP_PROXY` / `HTTPS_PROXY` 等环境变量，Windows 下还会读取系统代理；`localhost` / `127.0.0.1` 等本地地址始终直连。

本机 CLI 单次解答默认最长 600 秒，连续一半时间没有输出也会终止；使用思考较久的模型时可在设置中调大「本机 CLI 超时」（60–3600 秒）。

常见配置示例：
- **本机 `agy` CLI（免 API Key）**：在「设置 → 模型后端」选择「本机 agy CLI」，确保终端已登录 `agy login`，即可直接使用 `gemini-4-hydrogen-medium` / `gemini-4-carbon-medium` / `gemini-4-neon-high` 等模型；如本机未开启全局系统代理，可在设置中直接填入 Clash 代理地址（如 `http://127.0.0.1:7897` 或 `http://127.0.0.1:7890`）。
- **本机 `claude` / `codex` CLI（免 API Key）**：在「设置 → 模型后端」选择「本机 Claude Code CLI」或「本机 Codex CLI」，确保终端已完成对应 CLI 登录认证（`claude` / `codex login`）；可选填写模型名（如 `sonnet`、`opus`、`gpt-6.2-sol`、`gpt-6.3-astra`、`gpt-6.1-terra`）与代理地址。
- **Gemini OpenAI 兼容端点**：Base URL `https://generativelanguage.googleapis.com/v1beta/openai`，Model `gemini-2.5-flash`
- **OpenAI**：Base URL `https://api.openai.com/v1`，Model `gpt-4o`
- **OpenRouter**：Base URL `https://openrouter.ai/api/v1`，Model `google/gemini-2.5-flash` 或 `openai/gpt-4o`
- **本地 Ollama**：Base URL `http://127.0.0.1:11434/v1`，Model `qwen2.5vl:7b`（本地地址可留空 API Key）

---

## 许可协议

SSolver 的源码公开可见，但**未经授权不得商用**：

- **非商业用途免费**：按 [PolyForm Noncommercial License 1.0.0](LICENSE.md) 授权。个人学习、研究和兴趣项目，以及学校、公益组织、公共研究机构、政府机构等，可以免费使用、修改和分发。分发时须附上协议全文或其网址，并保留下面的 Required Notice 一行。
- **商业用途需购买商业授权**：例如在公司业务中使用（包括内部使用），或集成到收费的产品和服务中。请[提交 Issue](https://github.com/fengfansjtu/SSolver/issues/new) 并在标题注明「商业授权」。

Required Notice: Copyright 2026 fengfansjtu (https://github.com/fengfansjtu/SSolver)

以上是便于理解的说明，具体权利和义务以 [LICENSE.md](LICENSE.md) 原文为准。第三方依赖按各自的许可协议授权。

参与贡献前请先阅读 [CONTRIBUTING.md](CONTRIBUTING.md) 中的贡献授权条款。
