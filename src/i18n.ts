// The texts of the interface in both languages. What the backend says (errors, warnings, the tray
// menu) is in `src-tauri/src/i18n.rs` and next to where it comes up.
import type { SolveState, UiLanguage } from "./types";

const zh = {
  // Title bar
  status: {
    idle: "就绪",
    capturing: "正在截屏...",
    streaming: "识别与解题中...",
    done: "已完成",
    error: "出错",
  } as Record<SolveState, string>,
  autoHeight: "自动高度",
  autoHeightTitle: "窗口高度已手动调整并保持不变，点击恢复随内容自动伸缩",
  settings: "设置",
  hide: "隐藏",
  hideTitle: (hotkey: string) => `隐藏到托盘 (${hotkey} / Esc)`,
  quit: "退出",
  quitTitle: "彻底退出 SSolver（结束后台进程与快捷键监听）",
  codeLanguageTitle: "参考代码默认语言",
  solve: "全屏解题",
  solveTitle: (hotkey: string) => `全屏截图并解题 (${hotkey})`,
  append: "+追加",
  appendTitle: (hotkey: string) => `追加当前屏截图到本题并自动重新解题 (${hotkey})`,
  pin: "置顶",
  pinnedTitle: "已开启始终置顶（点击取消）",
  unpinnedTitle: "未置顶（点击开启始终悬浮在最上方）",
  clickThrough: "穿透",
  clickThroughTitle: (exitHint: string) =>
    `开启鼠标穿透：浮窗只做透明显示，点击和滚轮直接作用于下方窗口。开启后${exitHint}`,
  opacityTitle: (percent: number) => `浮窗透明度 ${percent}%`,

  // Banners
  clickThroughOn: (exitHint: string) => `鼠标穿透中：点击和滚轮直接作用于下方窗口，${exitHint}`,
  exitByTray: "可在托盘菜单中关闭",
  exitByHotkey: (hotkey: string) => `按 ${hotkey} 关闭`,
  exitByCurl: (command: string) => `可在托盘菜单中关闭，或运行 ${command}`,
  gotIt: "知道了",
  updateAvailable: (version: string, current: string) =>
    `新版本 v${version} 已发布，当前为 v${current}。`,
  updateByHand: (url: string) => `请到 ${url} 下载`,
  updatePreparing: "正在准备下载",
  updateDownloading: (percent: number | null) =>
    `正在下载${percent === null ? "" : ` ${percent}%`}`,
  updateInstalling: "正在安装",
  updateProgress: (step: string, version: string) => `${step}（v${version}），完成后会自动重启`,
  updateAndRestart: "更新并重启",
  later: "以后再说",
  moreWarnings: (count: number) => `（另有 ${count} 条警告）`,
  showDetails: "查看详情",
  close: "关闭",

  // Errors
  loadFailed: (error: string) => `初始化读取配置失败: ${error}`,
  languageFailed: (error: string) => `切换语言失败: ${error}`,
  autoHeightFailed: (error: string) => `恢复自动高度失败: ${error}`,
  clickThroughFailed: (error: string) => `开启鼠标穿透失败: ${error}`,
  pinFailed: (error: string) => `切换置顶状态失败: ${error}`,
  opacityFailed: (error: string) => `保存透明度失败: ${error}`,
  saveFailed: (error: string) => `保存失败: ${error}`,
  updateFailed: (error: string) => `更新失败：${error}`,
  providerFailed: (error: string) => `切换后端失败: ${error}`,
  copyFullFailed: (error: string) => `复制失败: ${error}`,
  sendFailed: (error: string) => `发送失败: ${error}`,

  // Screenshots
  shotTitle: (monitor: string) => `当前题目已发送的截图：${monitor}`,
  shotAlt: (n: number) => `当前题截图 ${n}`,
  shot: (n: number) => `截图 #${n}`,
  stop: "停止生成",
  regenerate: "重生成",
  regenerateShotsTitle: (language: string) => `使用 ${language} 重新分析当前题目的全部截图`,
  regenerateTextTitle: (language: string) => `使用 ${language} 重新回答当前问题`,
  clear: "清空",

  // Answer
  defaultModel: "默认",
  answerBadge: (provider: string, language: string) => `${provider} · 默认语言：${language}`,
  waitingForCli: (cli: string, model: string, hasShots: boolean) =>
    `正在通过本机 ${cli} (${model}) ${hasShots ? "读取截图并" : ""}推理…`,
  waitingForModel: (model: string) => `正在等待模型 (${model}) 响应…`,
  copyFull: "复制全文",
  copiedFull: "已复制全文 ✓",
  copiedQuestion: "【提问】",
  thoughts: (length: number) => `思考过程（${length} 字）`,
  thinking: (length: number) => `思考中…（${length} 字）`,
  copyCode: "复制代码",
  copied: "已复制 ✓",
  copyFailed: "复制失败",
  image: (label: string) => `[图片${label ? `: ${label}` : ""}]`,

  // Welcome card
  welcomeTitle: "快捷键全屏识题助手",
  welcomeBefore:
    "切到浏览器、IDE 或 PDF 题目页面后，直接按快捷键自动隐藏本窗口、截取全屏并识别题目，给出解题思路与 ",
  welcomeAfter: " 参考代码。",
  solveHotkey: "开启新题：隐藏浮窗 → 截取当前屏 → 识别并输出思路与代码",
  appendHotkey: "追加后续截图：滚屏后自动合并本题已有截图并立即重新解题",
  toggleHotkey: "显示 / 隐藏悬浮窗（窗内按 Esc 也可快速隐藏）",
  clickThroughHotkey: "开 / 关鼠标穿透（开启后点击直达下方窗口，浮窗只做透明显示）",
  noApiKey: "尚未配置 API Key，可填写接口信息或直接复用本机已登录 CLI。",
  useCli: (cli: string) => `用 ${cli}`,
  configureNow: "立即配置",

  // Input box
  followUpPlaceholder: "追问，或输入新题（Enter 追问）",
  questionPlaceholder: "输入题目或问题（Enter 发送，Shift+Enter 换行）",
  questionInputTitle: "Enter 发送，Shift+Enter 换行",
  followUpInputTitle:
    "继续追问上一个回答，或输入新题后点「作为新题」。Enter 追问，Shift+Enter 换行",
  asNew: "作为新题",
  asNewTitle: "清空当前截图与对话上下文，作为一道新题发送",
  followUp: "继续追问",
  followUpTitle: "保留当前截图与历史回答上下文继续追问",
  send: "发送提问",
  sendTitle: "直接发送文字题目给模型解答",

  // Settings
  settingsTitle: "模型与快捷键设置",
  uiLanguage: "界面与解答语言 (Language)",
  uiLanguageAuto: "跟随系统",
  backend: "模型后端",
  backendApi: "OpenAI 兼容 API（需要 Base URL / API Key）",
  backendAgy: "本机 agy CLI（免 API Key，复用 Gemini 登录额度）",
  backendClaude: "本机 Claude Code CLI（免 API Key，复用 claude 登录）",
  backendCodex: "本机 Codex CLI（免 API Key，复用 codex 登录）",
  proxy: "代理地址（可选，如 Clash 代理接口）",
  proxyPlaceholder: (emptyMeans: string) => `留空则${emptyMeans}`,
  proxyEmptyCli: "沿用系统环境",
  proxyEmptyApi: "沿用环境变量或 Windows 系统代理",
  proxy7897Title: "填入 Clash Verge / 默认混合端口 7897",
  proxy7890Title: "填入 Clash 经典默认端口 7890",
  proxyHint:
    "支持 http:// / socks5:// 或直接填 127.0.0.1:7897，已自动放行 localhost / 127.0.0.1 本地回环。",
  cliModel: (cli: string) => `${cli} 模型`,
  cliModelDefault: "CLI 默认模型",
  cliModelCustom: "自定义模型 ID…",
  cliModelCustomPlaceholder: "填写完整模型 ID（留空使用 CLI 默认模型）",
  cliModelsRefresh: "刷新列表",
  cliModelsRefreshing: "获取中...",
  cliModelsLoading: (binary: string) => `正在从本机 ${binary} 获取模型列表…`,
  cliModelsLoaded: (binary: string, count: number) =>
    `已从本机 ${binary} 获取 ${count} 个模型`,
  cliModelsFailed: (isPrevious: boolean, error: string) =>
    `获取模型列表失败，当前显示${isPrevious ? "上次获取的" : "内置"}列表：${error}`,
  cliTimeout: "本机 CLI 超时（秒）",
  cliTimeoutHint: (min: number, max: number) =>
    `单次解答的最长耗时（${min}–${max}）；连续一半时间没有任何输出也会终止。`,
  cliPath: (binary: string) => `${binary} CLI 路径`,
  cliFound: (path: string) => `已检测到: ${path}`,
  cliNotFound: (binary: string) => `未在默认路径检测到 ${binary}，请确认已安装或填绝对路径`,
  codeLanguage: "默认参考代码语言",
  baseUrl: "OpenAI 兼容 API Base URL",
  apiKey: "API Key（留空时自动读取环境变量 OPENAI_API_KEY）",
  show: "显示",
  model: "视觉模型名称",
  captureMode: "截屏范围",
  captureActive: "鼠标所在显示器",
  captureAll: "全部显示器（每个显示器一张截图）",
  httpPort: "本地 HTTP 端口 (Wayland/CLI 触发)",
  hotkeySolve: "全屏解题快捷键",
  hotkeyAppend: "追加截屏快捷键（追加并自动解题）",
  hotkeyToggle: "显示 / 隐藏浮窗快捷键",
  hotkeyClickThrough: "鼠标穿透开关快捷键",
  opacity: (percent: number) => `浮窗透明度 (${percent}%)`,
  windowLayer: "窗口层级",
  alwaysOnTop: "始终悬浮在最上方 (Always on Top)",
  clickThroughSetting: (hotkey: string) =>
    `鼠标穿透（保存后浮窗不再响应鼠标，用 ${hotkey || "快捷键"} 关闭）`,
  excludeFromCapture:
    "截屏/录屏隐身（Windows 下排除捕获且截屏不闪烁，不支持时自动回退临时隐藏）",
  extraPrompt: "附加 Prompt 指令（可选）",
  extraPromptPlaceholder: "例如：代码请使用 C++20 语法，变量命名尽量简洁。",
  updates: (version: string) => `软件更新（当前版本 v${version}）`,
  autoUpdateCheck: "启动时及每天自动检查新版本（访问 github.com）",
  checkUpdate: "检查更新",
  checkingUpdate: "正在检查…",
  updateFound: (version: string) => `发现新版本 v${version}，见窗口上方的提示`,
  upToDate: "当前已是最新版本",
  checkUpdateFailed: (error: string) => `检查更新失败：${error}`,
  testConnection: "测试连接",
  testing: "测试中...",
  cancel: "取消",
  save: "保存配置",
  environment: (system: string, configPath: string) =>
    `系统环境：${system} | 配置文件：${configPath}`,
  curlHint: "Linux Wayland 系统快捷键可绑定以下触发命令（需携带访问令牌，修改端口后需重启应用生效）：",
};

export type Messages = typeof zh;

const en: Messages = {
  status: {
    idle: "Ready",
    capturing: "Capturing…",
    streaming: "Solving…",
    done: "Done",
    error: "Error",
  },
  autoHeight: "Auto height",
  autoHeightTitle:
    "The window keeps the height you gave it. Click to let it follow its content again",
  settings: "Settings",
  hide: "Hide",
  hideTitle: (hotkey) => `Hide to the tray (${hotkey} / Esc)`,
  quit: "Quit",
  quitTitle: "Quit SSolver completely (ends the background process and the hotkeys)",
  codeLanguageTitle: "Default language of reference code",
  solve: "Solve",
  solveTitle: (hotkey) => `Capture the screen and solve the problem (${hotkey})`,
  append: "+ Add",
  appendTitle: (hotkey) => `Add the current screen to this problem and solve it again (${hotkey})`,
  pin: "Pin",
  pinnedTitle: "Always on top (click to turn off)",
  unpinnedTitle: "Not always on top (click to turn on)",
  // Short enough for the title bar to stay at two rows at the smallest width.
  clickThrough: "Click-thru",
  clickThroughTitle: (exitHint) =>
    `Turn on click-through: the overlay is display-only, and clicks and scrolling go to the window below. ${exitHint}`,
  opacityTitle: (percent) => `Overlay opacity ${percent}%`,

  clickThroughOn: (exitHint) =>
    `Click-through is on: clicks and scrolling go to the window below. ${exitHint}`,
  exitByTray: "Turn it off in the tray menu",
  exitByHotkey: (hotkey) => `Press ${hotkey} to turn it off`,
  exitByCurl: (command) => `Turn it off in the tray menu, or run ${command}`,
  gotIt: "Got it",
  updateAvailable: (version, current) => `Version ${version} is available. You have ${current}.`,
  updateByHand: (url) => ` Download it from ${url}`,
  updatePreparing: "Preparing the download",
  updateDownloading: (percent) => `Downloading${percent === null ? "" : ` ${percent}%`}`,
  updateInstalling: "Installing",
  updateProgress: (step, version) => `${step} (v${version}). SSolver will restart when it is done`,
  updateAndRestart: "Update and restart",
  later: "Later",
  moreWarnings: (count) => ` (and ${count} more)`,
  showDetails: "Details",
  close: "Close",

  loadFailed: (error) => `Could not load the settings: ${error}`,
  languageFailed: (error) => `Could not change the language: ${error}`,
  autoHeightFailed: (error) => `Could not turn auto height back on: ${error}`,
  clickThroughFailed: (error) => `Could not turn on click-through: ${error}`,
  pinFailed: (error) => `Could not change always-on-top: ${error}`,
  opacityFailed: (error) => `Could not save the opacity: ${error}`,
  saveFailed: (error) => `Could not save: ${error}`,
  updateFailed: (error) => `Update failed: ${error}`,
  providerFailed: (error) => `Could not change the backend: ${error}`,
  copyFullFailed: (error) => `Could not copy: ${error}`,
  sendFailed: (error) => `Could not send: ${error}`,

  shotTitle: (monitor) => `Screenshot sent for this problem: ${monitor}`,
  shotAlt: (n) => `Screenshot ${n} of this problem`,
  shot: (n) => `Shot #${n}`,
  stop: "Stop",
  regenerate: "Regenerate",
  regenerateShotsTitle: (language) =>
    `Analyze all screenshots of this problem again, using ${language}`,
  regenerateTextTitle: (language) => `Answer this question again, using ${language}`,
  clear: "Clear",

  defaultModel: "default",
  answerBadge: (provider, language) => `${provider} · ${language}`,
  waitingForCli: (cli, model, hasShots) =>
    `The local ${cli} (${model}) is ${hasShots ? "reading the screenshots and " : ""}thinking…`,
  waitingForModel: (model) => `Waiting for the model (${model})…`,
  copyFull: "Copy all",
  copiedFull: "Copied ✓",
  copiedQuestion: "[Question]",
  thoughts: (length) => `Thinking (${length} characters)`,
  thinking: (length) => `Thinking… (${length} characters)`,
  copyCode: "Copy code",
  copied: "Copied ✓",
  copyFailed: "Copy failed",
  image: (label) => `[Image${label ? `: ${label}` : ""}]`,

  welcomeTitle: "Solve what is on your screen",
  welcomeBefore:
    "Go to the problem in your browser, IDE or PDF viewer and press the hotkey. SSolver hides this window, captures the screen, reads the problem and gives you the approach and reference code in ",
  welcomeAfter: ".",
  solveHotkey: "New problem: hide the overlay → capture the screen → approach and code",
  appendHotkey: "Add a screenshot: scroll down first; all screenshots are then solved together",
  toggleHotkey: "Show / hide the overlay (Esc also hides it)",
  clickThroughHotkey: "Click-through on / off (clicks go to the window below the overlay)",
  noApiKey: "There is no API key yet. Enter one, or use a CLI you are logged in to.",
  useCli: (cli) => `Use ${cli}`,
  configureNow: "Set up",

  followUpPlaceholder: "Ask a follow-up, or enter a new problem",
  questionPlaceholder: "Enter a problem or question (Enter to send)",
  questionInputTitle: "Enter sends, Shift+Enter starts a new line",
  followUpInputTitle:
    'Ask about the last answer, or enter a new problem and click "New problem". Enter asks a follow-up, Shift+Enter starts a new line',
  asNew: "New problem",
  asNewTitle: "Clear the screenshots and the conversation, and send this as a new problem",
  followUp: "Follow up",
  followUpTitle: "Ask a follow-up, keeping the screenshots and earlier answers",
  send: "Send",
  sendTitle: "Send this text to the model",

  settingsTitle: "Settings",
  uiLanguage: "Language of the interface and answers (语言)",
  uiLanguageAuto: "Same as the system",
  backend: "Model backend",
  backendApi: "OpenAI-compatible API (needs a base URL and API key)",
  backendAgy: "Local agy CLI (no API key, uses your Gemini quota)",
  backendClaude: "Local Claude Code CLI (no API key, uses your claude login)",
  backendCodex: "Local Codex CLI (no API key, uses your codex login)",
  proxy: "Proxy address (optional, e.g. Clash)",
  proxyPlaceholder: (emptyMeans) => `Empty: ${emptyMeans}`,
  proxyEmptyCli: "as set in the environment",
  proxyEmptyApi: "environment or Windows proxy",
  proxy7897Title: "Fill in port 7897 (default of Clash Verge)",
  proxy7890Title: "Fill in port 7890 (classic default of Clash)",
  proxyHint:
    "http://, socks5:// or just 127.0.0.1:7897. Local addresses (localhost / 127.0.0.1) are always reached directly.",
  cliModel: (cli) => `${cli} model`,
  cliModelDefault: "CLI default model",
  cliModelCustom: "Custom model ID…",
  cliModelCustomPlaceholder: "Full model ID (empty: CLI default model)",
  cliModelsRefresh: "Refresh",
  cliModelsRefreshing: "Loading…",
  cliModelsLoading: (binary) => `Getting the models from the local ${binary}…`,
  cliModelsLoaded: (binary, count) => `Models found by the local ${binary}: ${count}`,
  cliModelsFailed: (isPrevious, error) =>
    `Could not get the models, so this is the ${isPrevious ? "previous" : "built-in"} list: ${error}`,
  cliTimeout: "Local CLI timeout (seconds)",
  cliTimeoutHint: (min, max) =>
    `Longest time for one answer (${min}–${max}). The CLI is also stopped after half of it without any output.`,
  cliPath: (binary) => `${binary} CLI path`,
  cliFound: (path) => `Found: ${path}`,
  cliNotFound: (binary) =>
    `${binary} was not found in the usual places. Install it, or enter its absolute path`,
  codeLanguage: "Reference code language",
  baseUrl: "Base URL of the OpenAI-compatible API",
  apiKey: "API key (empty: environment variable OPENAI_API_KEY)",
  show: "Show",
  model: "Vision model",
  captureMode: "Capture",
  captureActive: "Monitor with the mouse",
  captureAll: "All monitors (one screenshot each)",
  httpPort: "Local HTTP port (Wayland / CLI)",
  hotkeySolve: "Hotkey: solve",
  hotkeyAppend: "Hotkey: add and solve",
  hotkeyToggle: "Hotkey: show / hide the overlay",
  hotkeyClickThrough: "Hotkey: click-through",
  opacity: (percent) => `Overlay opacity (${percent}%)`,
  windowLayer: "Window",
  alwaysOnTop: "Always on top",
  clickThroughSetting: (hotkey) =>
    `Click-through (once saved, the overlay ignores the mouse; turn it off with ${hotkey || "the hotkey"})`,
  excludeFromCapture:
    "Hide from screenshots and recordings (Windows; otherwise the overlay is hidden briefly while capturing)",
  extraPrompt: "Additional prompt (optional)",
  extraPromptPlaceholder: "For example: use C++20 and short variable names.",
  updates: (version) => `Updates (this is version ${version})`,
  autoUpdateCheck: "Check for new versions at startup and once a day (on github.com)",
  checkUpdate: "Check now",
  checkingUpdate: "Checking…",
  updateFound: (version) => `Version ${version} is available, see the top of the window`,
  upToDate: "This is the latest version",
  checkUpdateFailed: (error) => `Could not check for updates: ${error}`,
  testConnection: "Test connection",
  testing: "Testing…",
  cancel: "Cancel",
  save: "Save",
  environment: (system, configPath) => `System: ${system} | Config file: ${configPath}`,
  curlHint:
    "On Linux Wayland, bind these commands in the shortcut settings of your system (they contain your access token; restart SSolver after changing the port):",
};

export const MESSAGES: Record<UiLanguage, Messages> = { zh, en };

const STORAGE_KEY = "ssolver-ui-language";

/** The language to start with. The backend decides which one it is (`SessionInfo.ui_language`), but
 *  only answers after the first frame, which should not be in the wrong one. */
export function initialUiLanguage(): UiLanguage {
  try {
    const last = localStorage.getItem(STORAGE_KEY);
    if (last === "zh" || last === "en") return last;
  } catch {
    // Browsers can deny a page its storage, which the demo on the website has to survive.
  }
  return navigator.language.toLowerCase().startsWith("zh") ? "zh" : "en";
}

export function rememberUiLanguage(language: UiLanguage) {
  try {
    localStorage.setItem(STORAGE_KEY, language);
  } catch {
    // See above: then the first frame has to rely on the language of the browser.
  }
}
