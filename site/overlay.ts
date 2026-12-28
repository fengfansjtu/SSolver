// Runs the real SSolver interface from ../src against a stand-in for its Tauri backend.
import type {
  AppConfig,
  ConversationTurn,
  SessionInfo,
  ShotPreview,
  ShotsUpdatedEvent,
  SolveChunkEvent,
  SolveState,
  SolveStatusEvent,
} from "../src/types";
import { FALLBACK_CLI_MODELS, type CliProvider } from "../src/types";
import { rememberUiLanguage } from "../src/i18n";
import { reply, solution, type Locale } from "./answers";

const host = window.parent.demoHost;
if (!host) throw new Error("overlay.html only works inside the website's demo");

const pageLocale: Locale = new URLSearchParams(location.search).get("lang") === "en" ? "en" : "zh";

const CHUNK_MS = 30;
const CHUNK_CHARS = 5;
const THINKING_MS = 900;
const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;

let config: AppConfig = {
  api_base_url: "https://api.openai.com/v1",
  api_key: "",
  model: "gpt-4o",
  api_proxy: "",
  language: "C++",
  capture_mode: "active_monitor",
  hotkey_solve: "Alt+Shift+S",
  hotkey_append: "Alt+Shift+A",
  hotkey_toggle: "Alt+Shift+H",
  hotkey_click_through: "Alt+Shift+T",
  http_port: 18765,
  extra_instruction: "",
  always_on_top: true,
  // On a phone the overlay always lies on the text of the problem, which would shine through.
  window_opacity: window.innerWidth < 440 ? 1 : 0.94,
  click_through: false,
  http_token: "demo",
  provider: "openai",
  agy_cli_path: "agy",
  agy_model: "gemini-4-hydrogen-medium",
  agy_proxy: "",
  claude_cli_path: "claude",
  claude_model: "",
  claude_proxy: "",
  codex_cli_path: "codex",
  codex_model: "",
  codex_proxy: "",
  cli_timeout_secs: 600,
  exclude_from_capture: true,
  check_updates: false,
  ui_language: "auto",
};

/** Language of the interface and the answers; the "system" is the page around the demo. */
function uiLanguage(): Locale {
  const chosen = config.ui_language;
  return chosen === "zh" || chosen === "en" ? chosen : pageLocale;
}

const sessionInfo = (): SessionInfo => ({
  os: uiLanguage() === "en" ? "Web demo" : "网页演示",
  session_type: "browser",
  desktop: "demo",
  global_shortcut_supported: true,
  registered_hotkeys: ["click_through"],
  hotkey_warnings: [],
  http_port: 18765,
  config_path: "~/.config/ssolver/config.json",
  has_env_api_key: true,
  config_warning: null,
  agy_available: true,
  agy_resolved_path: "/usr/local/bin/agy",
  claude_available: true,
  claude_resolved_path: "/usr/local/bin/claude",
  codex_available: true,
  codex_resolved_path: "/usr/local/bin/codex",
  ui_language: uiLanguage(),
});

// --- Events -------------------------------------------------------------------------------------

let nextId = 1;
const callbacks = new Map<number, (event: unknown) => void>();
const listeners = new Map<number, { event: string; handler: number }>();

function emit(event: string, payload: unknown) {
  for (const [id, l] of listeners) {
    if (l.event === event) callbacks.get(l.handler)?.({ event, id, payload });
  }
}

let announced = false;
function announceWhenListening() {
  const heard = new Set([...listeners.values()].map((l) => l.event));
  if (announced || !["solve-status", "solve-chunk", "shots-updated"].every((e) => heard.has(e))) {
    return;
  }
  announced = true;
  host!.ready({ solve, append, toggleClickThrough, ask: (question) => submit(question, true) });
}

// --- Conversation -------------------------------------------------------------------------------

let shots = 0;
let history: ConversationTurn[] = [];
let question: string | null = null;
let answer = "";
let requestId = 0;
let shotsVersion = 0;
let timer = 0;

/** A drawing of the problem page, scrolled to its first or second screen. */
function thumbnail(page: number): string {
  const widths = page === 1 ? [46, 78, 82, 60, 30, 74, 80] : [30, 52, 48, 30, 64, 30, 40];
  const lines = widths
    .map((w, i) => `<rect x="10" y="${10 + i * 11}" width="${w}" height="${i ? 4 : 6}"/>`)
    .join("");
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 150 94"><rect width="150" height="94" fill="#fff"/><g fill="#5b6785">${lines}</g></svg>`;
  return `data:image/svg+xml,${encodeURIComponent(svg)}`;
}

function sendShots() {
  const solved: ShotPreview[] = Array.from({ length: shots }, (_, i) => ({
    thumbnail_url: thumbnail(i + 1),
    width: 1920,
    height: 1080,
    monitor_label: uiLanguage() === "en" ? "Demo screen" : "演示屏幕",
  }));
  const payload: ShotsUpdatedEvent = {
    version: ++shotsVersion,
    solved,
    history,
    active_user_text: question,
  };
  emit("shots-updated", payload);
}

function sendStatus(state: SolveState) {
  const payload: SolveStatusEvent = {
    request_id: requestId,
    state,
    language: config.language,
    error: null,
  };
  emit("solve-status", payload);
}

function newRequest() {
  window.clearTimeout(timer);
  return ++requestId;
}

function stream(text: string) {
  const id = newRequest();
  answer = "";
  sendStatus("streaming");
  let seq = 0;
  const step = () => {
    if (id !== requestId) return;
    const delta = reducedMotion ? text : text.slice(answer.length, answer.length + CHUNK_CHARS);
    answer += delta;
    const payload: SolveChunkEvent = { request_id: id, seq: ++seq, kind: "content", delta };
    emit("solve-chunk", payload);
    if (answer.length < text.length) timer = window.setTimeout(step, CHUNK_MS);
    else sendStatus("done");
  };
  timer = window.setTimeout(step, reducedMotion ? 0 : THINKING_MS);
}

function answerCurrent() {
  stream(question === null ? solution(shots, config.language, uiLanguage()) : reply(question, uiLanguage()));
}

async function capture(count: number) {
  const id = newRequest();
  sendStatus("capturing");
  await host!.capture(count);
  if (id !== requestId) return;
  shots = count;
  history = [];
  question = null;
  sendShots();
  answerCurrent();
}

function solve() {
  void capture(1);
}

/** The problem on the page is two screens long, so there is never more than one to add. */
function append() {
  void capture(shots ? 2 : 1);
}

function submit(text: string, followUp: boolean) {
  if (followUp && answer) history = [...history, { user_text: question, answer, reasoning: "" }];
  if (!followUp) {
    history = [];
    shots = 0;
  }
  question = text;
  sendShots();
  answerCurrent();
}

function clear() {
  newRequest();
  shots = 0;
  history = [];
  question = null;
  answer = "";
  sendShots();
  sendStatus("idle");
}

function setClickThrough(enabled: boolean) {
  config = { ...config, click_through: enabled };
  host!.setClickThrough(enabled);
  emit("click-through-changed", { enabled });
}

function toggleClickThrough() {
  setClickThrough(!config.click_through);
}

// --- Commands -----------------------------------------------------------------------------------

// `any`: every command has its own arguments.
async function invoke(command: string, args: any = {}): Promise<unknown> {
  switch (command) {
    case "plugin:event|listen": {
      const id = nextId++;
      listeners.set(id, { event: args.event, handler: args.handler });
      window.setTimeout(announceWhenListening);
      return id;
    }
    case "plugin:event|unlisten":
      listeners.delete(args.eventId);
      return null;
    case "plugin:app|version":
      return __APP_VERSION__;
    case "plugin:window|start_dragging":
      host!.startDragging();
      return null;
    case "get_config":
      return config;
    case "get_session_info":
      return sessionInfo();
    case "capture_and_solve":
      solve();
      return null;
    case "append_capture":
      append();
      return null;
    case "submit_text_prompt":
      submit(args.text, args.followUp);
      return null;
    case "regenerate_with_language":
      config = { ...config, language: args.language };
      if (shots || question !== null) answerCurrent();
      return null;
    case "stop_generation":
      newRequest();
      sendStatus("done");
      return null;
    case "clear_session":
      clear();
      return null;
    case "save_config_cmd": {
      const saved: AppConfig = args.config;
      if (saved.click_through !== config.click_through) setClickThrough(saved.click_through);
      config = saved;
      return sessionInfo();
    }
    case "switch_provider":
      config = { ...config, provider: args.provider };
      return config;
    case "set_click_through":
      setClickThrough(args.enabled);
      return null;
    case "set_always_on_top":
      config = { ...config, always_on_top: args.enabled };
      return null;
    case "preview_window_opacity":
      host!.setOpacity(args.opacity);
      return null;
    case "set_window_opacity":
      host!.setOpacity(args.opacity);
      config = { ...config, window_opacity: args.opacity };
      return args.opacity;
    case "set_window_height":
      host!.setHeight(args.height);
      return null;
    case "hide_window":
    case "quit_app":
      host!.hide();
      return null;
    case "list_cli_models":
      return FALLBACK_CLI_MODELS[args.provider as CliProvider];
    case "test_api_connection":
      throw uiLanguage() === "en"
        ? "This demo has no model behind it. Install SSolver to test a connection."
        : "网页演示没有接入模型，安装后才能测试连接。";
    default:
      return null;
  }
}

Object.assign(window, {
  __TAURI_EVENT_PLUGIN_INTERNALS__: {
    unregisterListener: (_event: string, id: number) => listeners.delete(id),
  },
  __TAURI_INTERNALS__: {
    metadata: {
      currentWindow: { label: "main" },
      currentWebview: { label: "main", windowLabel: "main" },
    },
    transformCallback(callback: (event: unknown) => void) {
      const id = nextId++;
      callbacks.set(id, callback);
      return id;
    },
    unregisterCallback: (id: number) => callbacks.delete(id),
    invoke,
  },
});

// The app grows to at most 80% of the screen; here the screen is the demo's frame.
Object.defineProperty(window.screen, "availHeight", { get: () => host.maxHeight() / 0.8 });

window.addEventListener("keydown", (e) => {
  if (host.hotkey(e)) e.preventDefault();
});

// Both pages share their storage, and the other one may have been open before.
rememberUiLanguage(uiLanguage());

void import("../src/main");
