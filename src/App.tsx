import { useEffect, useMemo, useRef, useState } from "react";
import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { isLocalEndpoint } from "./endpoint";
import { COPY_CODE_LABEL, renderMarkdown } from "./markdown";
import { RequestGate } from "./requestGate";
import {
  CLI_TIMEOUT_BOUNDS,
  HTTP_PORT_BOUNDS,
  normalizeSettings,
  withinBounds,
  type Bounds,
} from "./settings";
import {
  FALLBACK_CLI_MODELS,
  SUPPORTED_LANGUAGES,
  type AppConfig,
  type CliModelInfo,
  type CliProvider,
  type ClickThroughEvent,
  type ConversationTurn,
  type HeightModeEvent,
  type ShotsUpdatedEvent,
  type SessionInfo,
  type ShotPreview,
  type SolveChunkEvent,
  type SolveState,
  type SolveStatusEvent,
  type UpdateInfo,
  type UpdateProgressEvent,
} from "./types";

const DEFAULT_CONFIG: AppConfig = {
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
  window_opacity: 0.85,
  click_through: false,
  http_token: "",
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
  check_updates: true,
};

const RELEASES_URL = "https://github.com/fengfansjtu/SSolver/releases/latest";
const UPDATE_CHECK_INTERVAL_MS = 24 * 60 * 60 * 1000;

interface CliBackendMeta {
  label: string;
  binaryName: string;
  modelField: "agy_model" | "claude_model" | "codex_model";
  proxyField: "agy_proxy" | "claude_proxy" | "codex_proxy";
  pathField: "agy_cli_path" | "claude_cli_path" | "codex_cli_path";
  availableField: "agy_available" | "claude_available" | "codex_available";
  resolvedPathField: "agy_resolved_path" | "claude_resolved_path" | "codex_resolved_path";
}

const CLI_BACKEND_META: Record<CliProvider, CliBackendMeta> = {
  agy_cli: {
    label: "agy CLI",
    binaryName: "agy",
    modelField: "agy_model",
    proxyField: "agy_proxy",
    pathField: "agy_cli_path",
    availableField: "agy_available",
    resolvedPathField: "agy_resolved_path",
  },
  claude_cli: {
    label: "Claude Code CLI",
    binaryName: "claude",
    modelField: "claude_model",
    proxyField: "claude_proxy",
    pathField: "claude_cli_path",
    availableField: "claude_available",
    resolvedPathField: "claude_resolved_path",
  },
  codex_cli: {
    label: "Codex CLI",
    binaryName: "codex",
    modelField: "codex_model",
    proxyField: "codex_proxy",
    pathField: "codex_cli_path",
    availableField: "codex_available",
    resolvedPathField: "codex_resolved_path",
  },
};

function isCliProvider(provider: string): provider is CliProvider {
  return provider in CLI_BACKEND_META;
}

function formatProviderBadge(cfg: AppConfig): string {
  switch (cfg.provider) {
    case "agy_cli":
      return `agy CLI · ${cfg.agy_model || "默认"}`;
    case "claude_cli":
      return `Claude CLI · ${cfg.claude_model.trim() || "默认"}`;
    case "codex_cli":
      return `Codex CLI · ${cfg.codex_model.trim() || "默认"}`;
    default:
      return `API · ${cfg.model}`;
  }
}

function formatStreamingStatus(cfg: AppConfig, hasShots: boolean): string {
  switch (cfg.provider) {
    case "agy_cli": {
      const m = cfg.agy_model || "默认";
      return hasShots
        ? `正在通过本机 agy CLI (${m}) 读取截图并推理…`
        : `正在通过本机 agy CLI (${m}) 推理…`;
    }
    case "claude_cli": {
      const m = cfg.claude_model.trim() || "默认";
      return hasShots
        ? `正在通过本机 Claude CLI (${m}) 读取截图并推理…`
        : `正在通过本机 Claude CLI (${m}) 推理…`;
    }
    case "codex_cli": {
      const m = cfg.codex_model.trim() || "默认";
      return hasShots
        ? `正在通过本机 Codex CLI (${m}) 识别截图并推理…`
        : `正在通过本机 Codex CLI (${m}) 推理…`;
    }
    default:
      return `正在等待模型 (${cfg.model}) 响应…`;
  }
}

/** Streamed tokens are batched and committed at most this often, so markdown + highlighting
 *  run ~12x/s instead of once per token (which is O(n²) over a long answer). */
const STREAM_FLUSH_MS = 80;

const STATUS_LABELS: Record<SolveState, string> = {
  idle: "就绪",
  capturing: "正在截屏...",
  streaming: "识别与解题中...",
  done: "已完成",
  error: "出错",
};

/** Elements that keep their own mouse behaviour (clicking, typing, selecting answer text to copy).
 *  A press anywhere else moves the window. */
const NO_DRAG_SELECTOR = [
  "button",
  "input",
  "select",
  "textarea",
  "option",
  "label",
  "summary",
  "a",
  "code",
  "pre",
  ".markdown-body",
  ".reasoning-block",
  ".user-question-bubble",
  ".test-result",
  ".banner-error span",
  ".banner-update span",
  ".cli-box",
  ".composer",
  "[data-no-drag]",
].join(",");

/** True when the press lands on an element's own scrollbar (which must keep scrolling, not drag). */
function isOnScrollbar(el: HTMLElement, e: React.MouseEvent): boolean {
  const rect = el.getBoundingClientRect();
  const onVertical = el.scrollHeight > el.clientHeight && e.clientX >= rect.left + el.clientLeft + el.clientWidth;
  const onHorizontal = el.scrollWidth > el.clientWidth && e.clientY >= rect.top + el.clientTop + el.clientHeight;
  return onVertical || onHorizontal;
}

function handleWindowDragStart(e: React.MouseEvent<HTMLDivElement>) {
  if (e.button !== 0 || e.detail > 1) return;
  const target = e.target as HTMLElement | null;
  if (!target || target.closest(NO_DRAG_SELECTOR)) return;
  if (isOnScrollbar(target, e)) return;
  e.preventDefault();
  void getCurrentWindow().startDragging();
}

const copyLabelTimers = new WeakMap<HTMLElement, number>();

/** Shows the outcome of a copy on its button for a moment. */
function flashCopyResult(btn: HTMLElement, result: string) {
  window.clearTimeout(copyLabelTimers.get(btn));
  btn.textContent = result;
  const timer = window.setTimeout(() => {
    btn.textContent = COPY_CODE_LABEL;
  }, 1500);
  copyLabelTimers.set(btn, timer);
}

const OPACITY_PREVIEW_MS = 30;
let lastOpacityPreview = 0;
let opacityPreviewTimer: number | null = null;
let pendingOpacityValue = 0.85;

function applyNativeOpacity(alpha: number) {
  const clamped = Math.min(1, Math.max(0.15, Number.isFinite(alpha) ? alpha : 0.85));
  pendingOpacityValue = clamped;
  const run = () => {
    opacityPreviewTimer = null;
    lastOpacityPreview = Date.now();
    void invoke("preview_window_opacity", { opacity: pendingOpacityValue });
  };
  const wait = OPACITY_PREVIEW_MS - (Date.now() - lastOpacityPreview);
  if (wait <= 0 && opacityPreviewTimer === null) {
    run();
  } else if (opacityPreviewTimer === null) {
    opacityPreviewTimer = window.setTimeout(run, Math.max(wait, 0));
  }
}

/** Proxy address input with one-click presets for the usual Clash ports. */
function ProxyField({
  value,
  emptyMeans,
  onChange,
}: {
  value: string;
  emptyMeans: string;
  onChange: (value: string) => void;
}) {
  return (
    <div className="form-group">
      <label>代理地址（可选，如 Clash 代理接口）</label>
      <div className="input-with-btn">
        <input
          type="text"
          value={value}
          onChange={(e) => onChange(e.target.value)}
          placeholder={`http://127.0.0.1:7897（留空则${emptyMeans}）`}
        />
        <button
          type="button"
          className="btn"
          onClick={() => onChange("http://127.0.0.1:7897")}
          title="填入 Clash Verge / 默认混合端口 7897"
        >
          7897
        </button>
        <button
          type="button"
          className="btn"
          onClick={() => onChange("http://127.0.0.1:7890")}
          title="填入 Clash 经典默认端口 7890"
        >
          7890
        </button>
        {value && (
          <button type="button" className="btn" onClick={() => onChange("")}>
            清空
          </button>
        )}
      </div>
      <span className="field-hint">
        支持 http:// / socks5:// 或直接填 127.0.0.1:7897，已自动放行 localhost / 127.0.0.1 本地回环。
      </span>
    </div>
  );
}

/** What a CLI answered when asked for its models; `models` stays null until it did. */
interface CliModelList {
  models: CliModelInfo[] | null;
  loading: boolean;
  error: string | null;
}

/** Select value of the "enter an ID by hand" entry; not a possible model ID. */
const CUSTOM_MODEL = "<custom>";

/** Model picker filled from the CLI. Models the CLI does not list (e.g. behind a relay) can still
 *  be entered by hand. */
function CliModelField({
  provider,
  value,
  list,
  onChange,
  onRefresh,
}: {
  provider: CliProvider;
  value: string;
  list: CliModelList | undefined;
  onChange: (value: string) => void;
  onRefresh: () => void;
}) {
  const [custom, setCustom] = useState(false);
  const { label, binaryName } = CLI_BACKEND_META[provider];
  const loading = list?.loading ?? false;
  const models = list?.models ?? FALLBACK_CLI_MODELS[provider];
  const current = value.trim();
  const isListed = !current || models.some((m) => m.id === current);

  let hint = "";
  if (loading) hint = `正在从本机 ${binaryName} 获取模型列表…`;
  else if (list?.error) {
    hint = `获取模型列表失败，当前显示${list.models ? "上次获取的" : "内置"}列表：${list.error}`;
  } else if (list?.models) hint = `已从本机 ${binaryName} 获取 ${list.models.length} 个模型`;

  return (
    <div className="form-group">
      <label>{label} 模型</label>
      <div className="input-with-btn">
        <select
          value={custom ? CUSTOM_MODEL : current}
          onChange={(e) => {
            const picked = e.target.value;
            setCustom(picked === CUSTOM_MODEL);
            if (picked !== CUSTOM_MODEL) onChange(picked);
          }}
        >
          <option value="">CLI 默认模型</option>
          {!isListed && !custom && <option value={current}>{current}</option>}
          {models.map((m) => (
            <option key={m.id} value={m.id}>
              {m.label === m.id ? m.id : `${m.label} (${m.id})`}
            </option>
          ))}
          <option value={CUSTOM_MODEL}>自定义模型 ID…</option>
        </select>
        <button type="button" className="btn" onClick={onRefresh} disabled={loading}>
          {loading ? "获取中..." : "刷新列表"}
        </button>
      </div>
      {custom && (
        <input
          type="text"
          autoFocus
          value={value}
          onChange={(e) => onChange(e.target.value)}
          placeholder="填写完整模型 ID（留空使用 CLI 默认模型）"
        />
      )}
      {hint && (
        <span className={`field-hint ${loading ? "" : list?.error ? "warn" : "ok"}`}>{hint}</span>
      )}
    </div>
  );
}

/** Input for a whole number. While typing it may be empty (0) or out of bounds; leaving it puts that
 *  right, with `emptyValue` for an empty one. */
function NumberField({
  label,
  hint,
  bounds,
  step,
  value,
  emptyValue,
  onChange,
}: {
  label: string;
  hint?: string;
  bounds: Bounds;
  step?: number;
  value: number;
  emptyValue: number;
  onChange: (value: number) => void;
}) {
  return (
    <div className="form-group">
      <label>{label}</label>
      <input
        type="number"
        min={bounds.min}
        max={bounds.max}
        step={step}
        value={value || ""}
        onChange={(e) => onChange(Math.max(0, Math.round(Number(e.target.value))))}
        onBlur={() => onChange(withinBounds(value, bounds, emptyValue))}
      />
      {hint && <span className="field-hint">{hint}</span>}
    </div>
  );
}

function hasUnsavedChanges(saved: AppConfig, draft: AppConfig): boolean {
  return (Object.keys(draft) as (keyof AppConfig)[]).some((key) => draft[key] !== saved[key]);
}

export default function App() {
  const [config, setConfig] = useState<AppConfig>(DEFAULT_CONFIG);
  const [draftConfig, setDraftConfig] = useState<AppConfig>(DEFAULT_CONFIG);
  const [configLoaded, setConfigLoaded] = useState(false);
  const [sessionInfo, setSessionInfo] = useState<SessionInfo | null>(null);
  const [solveState, setSolveState] = useState<SolveState>("idle");
  const [solvedShots, setSolvedShots] = useState<ShotPreview[]>([]);
  const [historyTurns, setHistoryTurns] = useState<ConversationTurn[]>([]);
  const [activeUserText, setActiveUserText] = useState<string | null>(null);
  const [composerText, setComposerText] = useState("");
  const shotsVersionRef = useRef(0);
  const [answerText, setAnswerText] = useState("");
  const [reasoningText, setReasoningText] = useState("");
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [showSettings, setShowSettings] = useState(false);
  const [showApiKey, setShowApiKey] = useState(false);
  const [testResult, setTestResult] = useState<{ ok: boolean; msg: string } | null>(null);
  const [testingConn, setTestingConn] = useState(false);
  const [copiedFull, setCopiedFull] = useState(false);
  const [configWarningDismissed, setConfigWarningDismissed] = useState(false);
  const [manualHeight, setManualHeight] = useState(false);
  const [appVersion, setAppVersion] = useState("");
  const [update, setUpdate] = useState<UpdateInfo | null>(null);
  /** The version the user does not want to hear about again until the next start. */
  const [dismissedUpdate, setDismissedUpdate] = useState<string | null>(null);
  const [updateStep, setUpdateStep] = useState<string | null>(null);
  const [updateCheck, setUpdateCheck] = useState<{ ok: boolean; msg: string } | null>(null);
  const [cliModels, setCliModels] = useState<Partial<Record<CliProvider, CliModelList>>>({});

  const requestGateRef = useRef(new RequestGate());
  const scrollContainerRef = useRef<HTMLDivElement | null>(null);
  const headerRef = useRef<HTMLElement | null>(null);
  const bannerAreaRef = useRef<HTMLDivElement | null>(null);
  const shotStripRef = useRef<HTMLDivElement | null>(null);
  const contentInnerRef = useRef<HTMLDivElement | null>(null);
  const composerRef = useRef<HTMLDivElement | null>(null);
  const composerInputRef = useRef<HTMLTextAreaElement | null>(null);
  const lastSentHeightRef = useRef<number>(0);
  const lastSavedOpacityRef = useRef<number>(0.85);
  const resizeTimerRef = useRef<number | null>(null);
  const opacityTimerRef = useRef<number | null>(null);
  const stickToBottomRef = useRef(true);
  const pendingContentRef = useRef("");
  const pendingReasoningRef = useRef("");
  const flushTimerRef = useRef<number | null>(null);
  const unsavedSettingsRef = useRef(false);

  useEffect(() => {
    unsavedSettingsRef.current = hasUnsavedChanges(config, draftConfig);
  }, [config, draftConfig]);

  useEffect(() => {
    void (async () => {
      try {
        const [cfg, info, version] = await Promise.all([
          invoke<AppConfig>("get_config"),
          invoke<SessionInfo>("get_session_info"),
          getVersion(),
        ]);
        lastSavedOpacityRef.current = Math.round(cfg.window_opacity * 100) / 100;
        setConfig(cfg);
        setDraftConfig(cfg);
        setSessionInfo(info);
        setAppVersion(version);
        setConfigLoaded(true);
      } catch (err) {
        setErrorMsg(`初始化读取配置失败: ${String(err)}`);
      }
    })();
  }, []);

  useEffect(() => {
    let cancelled = false;
    const unlisteners: Array<() => void> = [];

    const flushPending = () => {
      if (flushTimerRef.current !== null) {
        window.clearTimeout(flushTimerRef.current);
        flushTimerRef.current = null;
      }
      const content = pendingContentRef.current;
      const reasoning = pendingReasoningRef.current;
      pendingContentRef.current = "";
      pendingReasoningRef.current = "";
      if (content) setAnswerText((prev) => prev + content);
      if (reasoning) setReasoningText((prev) => prev + reasoning);
    };

    const scheduleFlush = () => {
      if (flushTimerRef.current === null) {
        flushTimerRef.current = window.setTimeout(flushPending, STREAM_FLUSH_MS);
      }
    };

    const resetAnswer = () => {
      if (flushTimerRef.current !== null) {
        window.clearTimeout(flushTimerRef.current);
        flushTimerRef.current = null;
      }
      pendingContentRef.current = "";
      pendingReasoningRef.current = "";
      requestGateRef.current.resetSeq();
      setAnswerText("");
      setReasoningText("");
      stickToBottomRef.current = true;
    };

    const gate = requestGateRef.current;

    const register = async <T,>(
      eventName: string,
      handler: (event: { payload: T }) => void,
    ) => {
      const unlisten = await listen<T>(eventName, handler);
      if (cancelled) {
        unlisten();
      } else {
        unlisteners.push(unlisten);
      }
    };

    void (async () => {
      await Promise.all([
        register<SolveStatusEvent>("solve-status", (event) => {
          const p = event.payload;
          const verdict = gate.onStatus(p.request_id, p.state);
          // Late status of an aborted / stopped / cleared request: ignore.
          if (verdict === "stale") return;
          setSolveState(p.state);
          setErrorMsg(p.error);
          if (verdict === "reset") {
            resetAnswer();
          }
          // Make room for the answer, but never at the cost of settings still being edited.
          if (p.state === "streaming" && !unsavedSettingsRef.current) {
            setShowSettings(false);
          }
          if (p.state === "done" || p.state === "error") {
            flushPending();
          }
        }),
        register<SolveChunkEvent>("solve-chunk", (event) => {
          const { request_id, seq, kind, delta } = event.payload;
          const verdict = gate.chunk(request_id, seq);
          if (verdict === "stale" || verdict === "duplicate") return;
          if (verdict === "new") {
            // A newer request whose status event has not arrived yet: start a fresh answer.
            resetAnswer();
            gate.chunk(request_id, seq);
          }
          if (kind === "reasoning") {
            pendingReasoningRef.current += delta;
          } else {
            pendingContentRef.current += delta;
          }
          scheduleFlush();
        }),
        register<ClickThroughEvent>("click-through-changed", (event) => {
          const enabled = event.payload.enabled;
          setConfig((prev) => ({ ...prev, click_through: enabled }));
          setDraftConfig((prev) => ({ ...prev, click_through: enabled }));
        }),
        register<HeightModeEvent>("height-mode-changed", (event) => {
          setManualHeight(event.payload.manual);
        }),
        register<UpdateProgressEvent>("update-progress", (event) => {
          const { percent } = event.payload;
          setUpdateStep(
            percent === 100 ? "正在安装" : `正在下载${percent === null ? "" : ` ${percent}%`}`,
          );
        }),
        register<ShotsUpdatedEvent>("shots-updated", (event) => {
          const p = event.payload;
          // A snapshot older than one already shown (e.g. a late event after clear): drop it.
          if (p.version <= shotsVersionRef.current) return;
          shotsVersionRef.current = p.version;
          setSolvedShots(p.solved || []);
          setHistoryTurns(p.history || []);
          setActiveUserText(p.active_user_text ?? null);
        }),
      ]);
    })();

    return () => {
      cancelled = true;
      if (flushTimerRef.current !== null) {
        window.clearTimeout(flushTimerRef.current);
        flushTimerRef.current = null;
      }
      for (const unlisten of unlisteners) {
        unlisten();
      }
    };
  }, []);

  useEffect(() => {
    const el = scrollContainerRef.current;
    if (!el || !stickToBottomRef.current) return;
    el.scrollTop = el.scrollHeight;
  }, [answerText, reasoningText, historyTurns.length, activeUserText]);

  useEffect(() => {
    if (!configLoaded) return;
    const activeOpacity = showSettings
      ? draftConfig.window_opacity
      : config.window_opacity;
    applyNativeOpacity(activeOpacity);
  }, [configLoaded, config.window_opacity, draftConfig.window_opacity, showSettings]);

  const scheduleAutoResize = useMemo(() => {
    return () => {
      if (resizeTimerRef.current !== null) {
        window.clearTimeout(resizeTimerRef.current);
      }
      resizeTimerRef.current = window.setTimeout(() => {
        resizeTimerRef.current = null;
        window.requestAnimationFrame(() => {
          const headerH = headerRef.current?.offsetHeight ?? 44;
          const bannerH = bannerAreaRef.current?.offsetHeight ?? 0;
          const shotStripH = shotStripRef.current?.offsetHeight ?? 0;
          const composerH = composerRef.current?.offsetHeight ?? 0;
          const contentH = contentInnerRef.current?.scrollHeight ?? 160;
          const availH = window.screen?.availHeight || 900;
          const maxAutoH = Math.max(240, Math.min(820, Math.floor(availH * 0.8)));
          const desired = Math.min(
            maxAutoH,
            Math.max(150, Math.ceil(headerH + bannerH + shotStripH + composerH + contentH + 28)),
          );
          if (Math.abs(desired - lastSentHeightRef.current) >= 6) {
            lastSentHeightRef.current = desired;
            void invoke("set_window_height", { height: desired });
          }
        });
      }, 50);
    };
  }, []);

  useEffect(() => {
    const inner = contentInnerRef.current;
    if (!inner) return;
    const observer = new ResizeObserver(() => {
      scheduleAutoResize();
    });
    observer.observe(inner);
    scheduleAutoResize();
    return () => {
      observer.disconnect();
      if (resizeTimerRef.current !== null) {
        window.clearTimeout(resizeTimerRef.current);
        resizeTimerRef.current = null;
      }
    };
  }, [scheduleAutoResize]);

  useEffect(() => {
    scheduleAutoResize();
  }, [
    scheduleAutoResize,
    showSettings,
    answerText,
    reasoningText,
    solvedShots.length,
    historyTurns.length,
    activeUserText,
    composerText,
    errorMsg,
    solveState,
    sessionInfo,
    config.click_through,
    update,
    dismissedUpdate,
  ]);

  useEffect(() => {
    return () => {
      if (opacityTimerRef.current !== null) {
        window.clearTimeout(opacityTimerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.isComposing) return;
      if (e.key === "Escape") {
        const active = document.activeElement as HTMLElement | null;
        if (active && active === composerInputRef.current) {
          active.blur();
          return;
        }
        if (showSettings) {
          applyNativeOpacity(config.window_opacity);
          setShowSettings(false);
        } else {
          void invoke("hide_window");
        }
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [showSettings, config.window_opacity]);

  const historyRenderedHtml = useMemo(
    () => historyTurns.map((turn) => renderMarkdown(turn.answer)),
    [historyTurns],
  );
  const renderedHtml = useMemo(
    () => renderMarkdown(answerText, solveState === "streaming"),
    [answerText, solveState],
  );

  const handleScroll = () => {
    const el = scrollContainerRef.current;
    if (!el) return;
    const distanceFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    stickToBottomRef.current = distanceFromBottom < 48;
  };

  const handleMarkdownClick = async (e: React.MouseEvent<HTMLDivElement>) => {
    const target = e.target as HTMLElement | null;
    const btn = target?.closest(".copy-code-btn") as HTMLButtonElement | null;
    if (!btn) return;
    const encoded = btn.getAttribute("data-code");
    if (!encoded) return;
    try {
      await navigator.clipboard.writeText(decodeURIComponent(encoded));
      flashCopyResult(btn, "已复制 ✓");
    } catch {
      flashCopyResult(btn, "复制失败");
    }
  };

  /** Shows a changed setting at once, without waiting for the backend. */
  const showSetting = (change: Partial<AppConfig>) => {
    setConfig((prev) => ({ ...prev, ...change }));
    setDraftConfig((prev) => ({ ...prev, ...change }));
  };

  const handleLanguageChange = async (newLang: string) => {
    const previous = config.language;
    showSetting({ language: newLang });
    try {
      await invoke("regenerate_with_language", { language: newLang });
    } catch (err) {
      showSetting({ language: previous });
      setErrorMsg(`切换语言失败: ${String(err)}`);
    }
  };

  const handleResumeAutoHeight = async () => {
    try {
      await invoke("resume_auto_height");
      // Heights sent in the meantime were ignored, so the next one has to go out in any case.
      lastSentHeightRef.current = 0;
      scheduleAutoResize();
    } catch (err) {
      setErrorMsg(`恢复自动高度失败: ${String(err)}`);
    }
  };

  // Once enabled the overlay can no longer be clicked, so it is only ever turned off from outside:
  // the global hotkey, or `/click-through` on the local HTTP API (Wayland).
  const handleEnableClickThrough = async () => {
    try {
      await invoke("set_click_through", { enabled: true });
    } catch (err) {
      setErrorMsg(`开启鼠标穿透失败: ${String(err)}`);
    }
  };

  const handleToggleAlwaysOnTop = async () => {
    const next = !config.always_on_top;
    showSetting({ always_on_top: next });
    try {
      await invoke("set_always_on_top", { enabled: next });
    } catch (err) {
      showSetting({ always_on_top: !next });
      setErrorMsg(`切换置顶状态失败: ${String(err)}`);
    }
  };

  const handleOpacityInput = (val: number) => {
    const rounded = Math.round(Math.min(1, Math.max(0.15, val)) * 100) / 100;
    applyNativeOpacity(rounded);
    setConfig((prev) => ({ ...prev, window_opacity: rounded }));
    setDraftConfig((prev) => ({ ...prev, window_opacity: rounded }));
    if (opacityTimerRef.current !== null) {
      window.clearTimeout(opacityTimerRef.current);
    }
    opacityTimerRef.current = window.setTimeout(() => {
      opacityTimerRef.current = null;
      void handleOpacityCommit(rounded);
    }, 300);
  };

  const handleOpacityCommit = async (val: number) => {
    if (opacityTimerRef.current !== null) {
      window.clearTimeout(opacityTimerRef.current);
      opacityTimerRef.current = null;
    }
    const rounded = Math.round(Math.min(1, Math.max(0.15, val)) * 100) / 100;
    if (Math.abs(rounded - lastSavedOpacityRef.current) < 0.005) {
      return;
    }
    try {
      const clamped = await invoke<number>("set_window_opacity", { opacity: rounded });
      lastSavedOpacityRef.current = Math.round(clamped * 100) / 100;
      setConfig((prev) => ({ ...prev, window_opacity: clamped }));
      setDraftConfig((prev) => ({ ...prev, window_opacity: clamped }));
    } catch (err) {
      setErrorMsg(`保存透明度失败: ${String(err)}`);
    }
  };

  const handleSaveSettings = async () => {
    setErrorMsg(null);
    const settings = normalizeSettings(draftConfig, config);
    setDraftConfig(settings);
    try {
      const updatedInfo = await invoke<SessionInfo>("save_config_cmd", { config: settings });
      lastSavedOpacityRef.current = Math.round(settings.window_opacity * 100) / 100;
      setConfig(settings);
      setSessionInfo(updatedInfo);
      setShowSettings(false);
    } catch (err) {
      setTestResult({ ok: false, msg: `保存失败: ${String(err)}` });
    }
  };

  const handleTestConnection = async () => {
    setTestingConn(true);
    setTestResult(null);
    try {
      const msg = await invoke<string>("test_api_connection", {
        config: normalizeSettings(draftConfig, config),
      });
      setTestResult({ ok: true, msg });
    } catch (err) {
      setTestResult({ ok: false, msg: String(err) });
    } finally {
      setTestingConn(false);
    }
  };

  const loadCliModels = async (provider: CliProvider) => {
    const meta = CLI_BACKEND_META[provider];
    const update = (change: Partial<CliModelList>) =>
      setCliModels((prev) => ({
        ...prev,
        [provider]: { models: null, error: null, ...prev[provider], loading: false, ...change },
      }));
    update({ loading: true });
    try {
      const models = await invoke<CliModelInfo[]>("list_cli_models", {
        provider,
        cliPath: draftConfig[meta.pathField],
        proxy: draftConfig[meta.proxyField],
      });
      update({ models, error: null });
    } catch (err) {
      update({ error: String(err) });
    }
  };

  // Ask a CLI for its models the first time its settings are shown; "刷新列表" asks again.
  useEffect(() => {
    const provider = draftConfig.provider;
    if (!showSettings || !isCliProvider(provider)) return;
    const known = cliModels[provider];
    if (!known?.models && !known?.loading) void loadCliModels(provider);
  }, [showSettings, draftConfig.provider]);

  const findUpdate = async () => {
    const found = await invoke<UpdateInfo | null>("check_for_update");
    setUpdate(found);
    return found;
  };

  // Nobody asked for this check, so a failure (offline, GitHub blocked) is not worth a message.
  useEffect(() => {
    if (!configLoaded || !config.check_updates) return;
    const check = () => void findUpdate().catch(() => {});
    check();
    const timer = window.setInterval(check, UPDATE_CHECK_INTERVAL_MS);
    return () => window.clearInterval(timer);
  }, [configLoaded, config.check_updates]);

  const handleCheckUpdate = async () => {
    setUpdateCheck({ ok: true, msg: "正在检查…" });
    try {
      const found = await findUpdate();
      setDismissedUpdate(null);
      setUpdateCheck({
        ok: true,
        msg: found ? `发现新版本 v${found.version}，见窗口上方的提示` : "当前已是最新版本",
      });
    } catch (err) {
      setUpdateCheck({ ok: false, msg: `检查更新失败：${String(err)}` });
    }
  };

  const handleInstallUpdate = async () => {
    setErrorMsg(null);
    setUpdateStep("正在准备下载");
    try {
      await invoke("install_update");
    } catch (err) {
      setUpdateStep(null);
      setErrorMsg(`更新失败：${String(err)}`);
    }
  };

  const handleSwitchProvider = async (
    provider: "openai" | "agy_cli" | "claude_cli" | "codex_cli"
  ) => {
    try {
      const updated = await invoke<AppConfig>("switch_provider", { provider });
      setConfig(updated);
      setDraftConfig(updated);
      setErrorMsg(null);
    } catch (err) {
      setErrorMsg(`切换后端失败: ${String(err)}`);
    }
  };

  const hasConversation =
    historyTurns.length > 0 ||
    activeUserText !== null ||
    Boolean(answerText || reasoningText) ||
    solvedShots.length > 0 ||
    solveState === "streaming";

  const handleCopyFull = async () => {
    const parts: string[] = [];
    for (const turn of historyTurns) {
      if (turn.user_text) parts.push(`【提问】\n${turn.user_text}`);
      if (turn.answer) parts.push(turn.answer);
    }
    if (activeUserText) parts.push(`【提问】\n${activeUserText}`);
    if (answerText) parts.push(answerText);
    const fullText = parts.join("\n\n---\n\n");
    if (!fullText) return;
    try {
      await navigator.clipboard.writeText(fullText);
      setCopiedFull(true);
      setTimeout(() => setCopiedFull(false), 1500);
    } catch (err) {
      setErrorMsg(`复制失败: ${String(err)}`);
    }
  };

  const handleSubmitComposer = async (followUp: boolean) => {
    const text = composerText.trim();
    if (!text || solveState === "capturing") return;
    setComposerText("");
    if (composerInputRef.current) {
      composerInputRef.current.style.height = "auto";
    }
    stickToBottomRef.current = true;
    setErrorMsg(null);
    try {
      await invoke("submit_text_prompt", { text, followUp });
    } catch (err) {
      setComposerText((typed) => typed || text);
      setErrorMsg(`发送失败: ${String(err)}`);
    }
  };

  const needsApiKey =
    config.provider === "openai" &&
    !config.api_key.trim() &&
    !sessionInfo?.has_env_api_key &&
    !isLocalEndpoint(config.api_base_url);

  const isBusy = solveState === "capturing" || solveState === "streaming";

  // On Wayland a hotkey can be registered and still not work: only X11 programs pass it on.
  const clickThroughHotkeyActive =
    !!config.hotkey_click_through.trim() &&
    !!sessionInfo?.global_shortcut_supported &&
    sessionInfo.registered_hotkeys.some((h) => h.startsWith("鼠标穿透:"));
  let clickThroughExitHint = "可在托盘菜单中关闭";
  if (clickThroughHotkeyActive) {
    clickThroughExitHint = `按 ${config.hotkey_click_through} 关闭`;
  } else if (sessionInfo?.http_port) {
    clickThroughExitHint = `可在托盘菜单中关闭，或运行 curl "http://127.0.0.1:${sessionInfo.http_port}/click-through?token=${config.http_token}"`;
  }

  const activeOpacity = showSettings
    ? draftConfig.window_opacity
    : config.window_opacity;

  return (
    // Any blank area of the overlay (title bar, banners, screenshot strip, welcome card, padding)
    // drags the window; controls and answer text keep their normal behaviour.
    <div className="app-shell" onMouseDown={handleWindowDragStart}>
      <header className="titlebar" ref={headerRef}>
        <div className="titlebar-row-top">
          <div className="titlebar-left">
            <span className={`status-dot ${solveState}`} />
            <span className="brand">SSolver</span>
            <span className="status-text">{STATUS_LABELS[solveState]}</span>
          </div>

          <div className="titlebar-actions">
            {manualHeight && (
              <button
                type="button"
                className="btn btn-icon"
                onClick={() => void handleResumeAutoHeight()}
                title="窗口高度已手动调整并保持不变，点击恢复随内容自动伸缩"
              >
                自动高度
              </button>
            )}

            <button
              type="button"
              className="btn btn-icon"
              onClick={() => {
                setDraftConfig(config);
                setTestResult(null);
                setUpdateCheck(null);
                setShowSettings((v) => {
                  if (v) applyNativeOpacity(config.window_opacity);
                  return !v;
                });
              }}
              title="设置"
            >
              设置
            </button>

            <button
              type="button"
              className="btn btn-icon"
              onClick={() => void invoke("hide_window")}
              title={`隐藏到托盘 (${config.hotkey_toggle} / Esc)`}
            >
              隐藏
            </button>

            <button
              type="button"
              className="btn btn-icon btn-danger"
              onClick={() => void invoke("quit_app")}
              title="彻底退出 SSolver（结束后台进程与快捷键监听）"
            >
              退出
            </button>
          </div>
        </div>

        <div className="titlebar-row-controls">
          <div className="titlebar-controls-left">
            <select
              className="lang-select"
              title="参考代码默认语言"
              value={config.language}
              onChange={(e) => void handleLanguageChange(e.target.value)}
              disabled={isBusy}
            >
              {SUPPORTED_LANGUAGES.map((lang) => (
                <option key={lang} value={lang}>
                  {lang}
                </option>
              ))}
            </select>

            <button
              type="button"
              className="btn btn-primary"
              onClick={() => void invoke("capture_and_solve")}
              disabled={solveState === "capturing"}
              title={`全屏截图并解题 (${config.hotkey_solve})`}
            >
              全屏解题
            </button>

            <button
              type="button"
              className="btn"
              onClick={() => void invoke("append_capture")}
              disabled={solveState === "capturing"}
              title={`追加当前屏截图到本题并自动重新解题 (${config.hotkey_append})`}
            >
              +追加
            </button>

            <button
              type="button"
              className={`btn btn-icon ${config.always_on_top ? "btn-pinned" : ""}`}
              onClick={() => void handleToggleAlwaysOnTop()}
              title={config.always_on_top ? "已开启始终置顶（点击取消）" : "未置顶（点击开启始终悬浮在最上方）"}
            >
              置顶
            </button>

            <button
              type="button"
              className="btn btn-icon"
              onClick={() => void handleEnableClickThrough()}
              title={`开启鼠标穿透：浮窗只做透明显示，点击和滚轮直接作用于下方窗口。开启后${clickThroughExitHint}`}
            >
              穿透
            </button>
          </div>

          <div className="opacity-control" title={`浮窗透明度 ${Math.round(activeOpacity * 100)}%`}>
            <input
              type="range"
              className="opacity-slider"
              min={0.15}
              max={1}
              step={0.01}
              value={activeOpacity}
              onChange={(e) => handleOpacityInput(Number(e.target.value))}
              onPointerUp={(e) =>
                void handleOpacityCommit(Number((e.target as HTMLInputElement).value))
              }
            />
            <span className="opacity-label">{Math.round(activeOpacity * 100)}%</span>
          </div>
        </div>
      </header>

      <div ref={bannerAreaRef}>
        {/* Click-through: the overlay cannot be clicked, so say clearly how to get out of it */}
        {config.click_through && (
          <div className="banner banner-click-through">
            <span>鼠标穿透中：点击和滚轮直接作用于下方窗口，{clickThroughExitHint}</span>
          </div>
        )}

        {/* Config file could not be read / was partly invalid at startup */}
        {sessionInfo?.config_warning && !configWarningDismissed && !showSettings && (
          <div className="banner banner-warning">
            <span>{sessionInfo.config_warning}</span>
            <button type="button" className="btn" onClick={() => setConfigWarningDismissed(true)}>
              知道了
            </button>
          </div>
        )}

        {update && (update.version !== dismissedUpdate || updateStep) && (
          <div className="banner banner-update">
            <span>
              {updateStep
                ? `${updateStep}（v${update.version}），完成后会自动重启`
                : `新版本 v${update.version} 已发布，当前为 v${appVersion}。`}
              {!update.installable && `请到 ${RELEASES_URL} 下载`}
            </span>
            {!updateStep && (
              <div className="banner-actions">
                {update.installable && (
                  <button
                    type="button"
                    className="btn btn-primary"
                    onClick={() => void handleInstallUpdate()}
                  >
                    更新并重启
                  </button>
                )}
                <button
                  type="button"
                  className="btn"
                  onClick={() => setDismissedUpdate(update.version)}
                >
                  以后再说
                </button>
              </div>
            )}
          </div>
        )}

        {/* Environment / Hotkey Warning */}
        {sessionInfo && sessionInfo.hotkey_warnings.length > 0 && !showSettings && (
          <div className="banner banner-warning">
            <span>
              {sessionInfo.hotkey_warnings[0]}
              {sessionInfo.hotkey_warnings.length > 1 &&
                `（另有 ${sessionInfo.hotkey_warnings.length - 1} 条警告）`}
            </span>
            <button
              type="button"
              className="btn"
              onClick={() => {
                setDraftConfig(config);
                setShowSettings(true);
              }}
            >
              查看详情
            </button>
          </div>
        )}

        {/* Error Banner */}
        {errorMsg && (
          <div className="banner banner-error">
            <span>{errorMsg}</span>
            <button type="button" className="btn" onClick={() => setErrorMsg(null)}>
              关闭
            </button>
          </div>
        )}
      </div>

      {/* Screenshot Queue Strip */}
      {solvedShots.length > 0 && !showSettings && (
        <div className="shot-strip" ref={shotStripRef}>
          <div className="shot-thumbs">
            {solvedShots.map((shot, idx) => (
              <div
                className="shot-chip"
                key={`solved-${idx}`}
                title={`当前题目已发送的截图：${shot.monitor_label}`}
              >
                <img src={shot.thumbnail_url} alt={`当前题截图 ${idx + 1}`} draggable={false} />
                <div className="shot-meta">
                  <div>截图 #{idx + 1}</div>
                  <div>
                    {shot.width}×{shot.height}
                  </div>
                </div>
              </div>
            ))}
          </div>
          <div className="shot-actions">
            {solveState === "streaming" ? (
              <button
                type="button"
                className="btn btn-danger"
                onClick={() => void invoke("stop_generation")}
              >
                停止生成
              </button>
            ) : (
              <button
                type="button"
                className="btn"
                onClick={() => void invoke("regenerate_with_language", { language: config.language })}
                title={`使用 ${config.language} 重新分析当前题目的全部截图`}
              >
                重生成
              </button>
            )}
            <button
              type="button"
              className="btn"
              onClick={() => {
                void invoke("clear_session");
              }}
            >
              清空
            </button>
          </div>
        </div>
      )}

      {/* Main Content Body */}
      <main
        className="main-content"
        ref={scrollContainerRef}
        onScroll={handleScroll}
      >
        <div className="main-content-inner" ref={contentInnerRef}>
        {showSettings ? (
          <div className="settings-panel">
            <h2>模型与快捷键设置</h2>

            {sessionInfo?.hotkey_warnings.map((warning) => (
              <div className="field-hint warn" key={warning}>
                {warning}
              </div>
            ))}

            <div className="form-group">
              <label>模型后端</label>
              <select
                value={draftConfig.provider}
                onChange={(e) => {
                  setTestResult(null);
                  setDraftConfig({ ...draftConfig, provider: e.target.value });
                }}
              >
                <option value="openai">OpenAI 兼容 API（需要 Base URL / API Key）</option>
                <option value="agy_cli">本机 agy CLI（免 API Key，复用 Gemini 登录额度）</option>
                <option value="claude_cli">本机 Claude Code CLI（免 API Key，复用 claude 登录）</option>
                <option value="codex_cli">本机 Codex CLI（免 API Key，复用 codex 登录）</option>
              </select>
            </div>

            {isCliProvider(draftConfig.provider) ? (
              (() => {
                const provider = draftConfig.provider;
                const meta = CLI_BACKEND_META[provider];
                const currentProxy = draftConfig[meta.proxyField];
                const currentPath = draftConfig[meta.pathField];
                const isAvailable = sessionInfo?.[meta.availableField] ?? false;
                const resolvedPath = sessionInfo?.[meta.resolvedPathField] ?? null;

                return (
                  <>
                    <CliModelField
                      key={provider}
                      provider={provider}
                      value={draftConfig[meta.modelField]}
                      list={cliModels[provider]}
                      onChange={(model) =>
                        setDraftConfig({ ...draftConfig, [meta.modelField]: model })
                      }
                      onRefresh={() => void loadCliModels(provider)}
                    />

                    <ProxyField
                      value={currentProxy}
                      emptyMeans="沿用系统环境"
                      onChange={(proxy) => setDraftConfig({ ...draftConfig, [meta.proxyField]: proxy })}
                    />

                    <NumberField
                      label="本机 CLI 超时（秒）"
                      hint={`单次解答的最长耗时（${CLI_TIMEOUT_BOUNDS.min}–${CLI_TIMEOUT_BOUNDS.max}）；连续一半时间没有任何输出也会终止。`}
                      bounds={CLI_TIMEOUT_BOUNDS}
                      step={60}
                      value={draftConfig.cli_timeout_secs}
                      emptyValue={config.cli_timeout_secs}
                      onChange={(secs) => setDraftConfig({ ...draftConfig, cli_timeout_secs: secs })}
                    />

                    <div className="form-row">
                      <div className="form-group">
                        <label>{meta.binaryName} CLI 路径</label>
                        <input
                          type="text"
                          value={currentPath}
                          onChange={(e) =>
                            setDraftConfig({
                              ...draftConfig,
                              [meta.pathField]: e.target.value,
                            })
                          }
                          placeholder={meta.binaryName}
                        />
                        <span className={`field-hint ${isAvailable ? "ok" : "warn"}`}>
                          {isAvailable
                            ? `已检测到: ${resolvedPath}`
                            : `未在默认路径检测到 ${meta.binaryName}，请确认已安装或填绝对路径`}
                        </span>
                      </div>

                      <div className="form-group">
                        <label>默认参考代码语言</label>
                        <select
                          value={draftConfig.language}
                          onChange={(e) =>
                            setDraftConfig({ ...draftConfig, language: e.target.value })
                          }
                        >
                          {SUPPORTED_LANGUAGES.map((lang) => (
                            <option key={lang} value={lang}>
                              {lang}
                            </option>
                          ))}
                        </select>
                      </div>
                    </div>
                  </>
                );
              })()
            ) : (
              <>
                <div className="form-group">
                  <label>OpenAI 兼容 API Base URL</label>
                  <input
                    type="text"
                    value={draftConfig.api_base_url}
                    onChange={(e) =>
                      setDraftConfig({ ...draftConfig, api_base_url: e.target.value })
                    }
                    placeholder="https://api.openai.com/v1"
                  />
                </div>

                <div className="form-group">
                  <label>API Key（留空时自动读取环境变量 OPENAI_API_KEY）</label>
                  <div className="input-with-btn">
                    <input
                      type={showApiKey ? "text" : "password"}
                      value={draftConfig.api_key}
                      onChange={(e) =>
                        setDraftConfig({ ...draftConfig, api_key: e.target.value })
                      }
                      placeholder="sk-..."
                    />
                    <button
                      type="button"
                      className="btn"
                      onClick={() => setShowApiKey((v) => !v)}
                    >
                      {showApiKey ? "隐藏" : "显示"}
                    </button>
                  </div>
                </div>

                <ProxyField
                  value={draftConfig.api_proxy}
                  emptyMeans="沿用环境变量或 Windows 系统代理"
                  onChange={(proxy) => setDraftConfig({ ...draftConfig, api_proxy: proxy })}
                />

                <div className="form-row">
                  <div className="form-group">
                    <label>视觉模型名称</label>
                    <input
                      type="text"
                      value={draftConfig.model}
                      onChange={(e) =>
                        setDraftConfig({ ...draftConfig, model: e.target.value })
                      }
                      placeholder="gpt-4o"
                    />
                  </div>

                  <div className="form-group">
                    <label>默认参考代码语言</label>
                    <select
                      value={draftConfig.language}
                      onChange={(e) =>
                        setDraftConfig({ ...draftConfig, language: e.target.value })
                      }
                    >
                      {SUPPORTED_LANGUAGES.map((lang) => (
                        <option key={lang} value={lang}>
                          {lang}
                        </option>
                      ))}
                    </select>
                  </div>
                </div>
              </>
            )}

            <div className="form-row">
              <div className="form-group">
                <label>截屏范围</label>
                <select
                  value={draftConfig.capture_mode}
                  onChange={(e) =>
                    setDraftConfig({ ...draftConfig, capture_mode: e.target.value })
                  }
                >
                  <option value="active_monitor">鼠标所在显示器</option>
                  <option value="all_monitors">全部显示器（每个显示器一张截图）</option>
                </select>
              </div>

              <NumberField
                label="本地 HTTP 端口 (Wayland/CLI 触发)"
                bounds={HTTP_PORT_BOUNDS}
                value={draftConfig.http_port}
                emptyValue={config.http_port}
                onChange={(port) => setDraftConfig({ ...draftConfig, http_port: port })}
              />
            </div>

            <div className="form-row">
              <div className="form-group">
                <label>全屏解题快捷键</label>
                <input
                  type="text"
                  value={draftConfig.hotkey_solve}
                  onChange={(e) =>
                    setDraftConfig({ ...draftConfig, hotkey_solve: e.target.value })
                  }
                />
              </div>
              <div className="form-group">
                <label>追加截屏快捷键（追加并自动解题）</label>
                <input
                  type="text"
                  value={draftConfig.hotkey_append}
                  onChange={(e) =>
                    setDraftConfig({ ...draftConfig, hotkey_append: e.target.value })
                  }
                />
              </div>
            </div>

            <div className="form-row">
              <div className="form-group">
                <label>显示 / 隐藏浮窗快捷键</label>
                <input
                  type="text"
                  value={draftConfig.hotkey_toggle}
                  onChange={(e) =>
                    setDraftConfig({ ...draftConfig, hotkey_toggle: e.target.value })
                  }
                />
              </div>
              <div className="form-group">
                <label>鼠标穿透开关快捷键</label>
                <input
                  type="text"
                  value={draftConfig.hotkey_click_through}
                  onChange={(e) =>
                    setDraftConfig({ ...draftConfig, hotkey_click_through: e.target.value })
                  }
                />
              </div>
            </div>

            <div className="form-row">
              <div className="form-group">
                <label>
                  浮窗透明度 ({Math.round(draftConfig.window_opacity * 100)}%)
                </label>
                <input
                  type="range"
                  min={0.15}
                  max={1}
                  step={0.01}
                  value={draftConfig.window_opacity}
                  onChange={(e) => {
                    const v = Number(e.target.value);
                    applyNativeOpacity(v);
                    setDraftConfig({ ...draftConfig, window_opacity: v });
                  }}
                />
              </div>
              <div className="form-group">
                <label>窗口层级</label>
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={draftConfig.always_on_top}
                    onChange={(e) =>
                      setDraftConfig({
                        ...draftConfig,
                        always_on_top: e.target.checked,
                      })
                    }
                  />
                  <span>始终悬浮在最上方 (Always on Top)</span>
                </label>
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={draftConfig.click_through}
                    onChange={(e) =>
                      setDraftConfig({
                        ...draftConfig,
                        click_through: e.target.checked,
                      })
                    }
                  />
                  <span>鼠标穿透（保存后浮窗不再响应鼠标，用 {draftConfig.hotkey_click_through || "快捷键"} 关闭）</span>
                </label>
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={draftConfig.exclude_from_capture}
                    onChange={(e) =>
                      setDraftConfig({
                        ...draftConfig,
                        exclude_from_capture: e.target.checked,
                      })
                    }
                  />
                  <span>截屏/录屏隐身（Windows 下排除捕获且截屏不闪烁，不支持时自动回退临时隐藏）</span>
                </label>
              </div>
            </div>

            <div className="form-group">
              <label>附加 Prompt 指令（可选）</label>
              <textarea
                rows={2}
                value={draftConfig.extra_instruction}
                onChange={(e) =>
                  setDraftConfig({
                    ...draftConfig,
                    extra_instruction: e.target.value,
                  })
                }
                placeholder="例如：代码请使用 C++20 语法，变量命名尽量简洁。"
              />
            </div>

            <div className="form-group">
              <label>软件更新（当前版本 v{appVersion}）</label>
              <div className="update-row">
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={draftConfig.check_updates}
                    onChange={(e) =>
                      setDraftConfig({ ...draftConfig, check_updates: e.target.checked })
                    }
                  />
                  <span>启动时及每天自动检查新版本（访问 github.com）</span>
                </label>
                <button
                  type="button"
                  className="btn"
                  onClick={() => void handleCheckUpdate()}
                  disabled={updateStep !== null}
                >
                  检查更新
                </button>
              </div>
              {updateCheck && (
                <span className={`field-hint ${updateCheck.ok ? "" : "warn"}`}>
                  {updateCheck.msg}
                </span>
              )}
            </div>

            {testResult && (
              <div className={`test-result ${testResult.ok ? "ok" : "fail"}`}>
                {testResult.msg}
              </div>
            )}

            <div className="settings-footer">
              <button
                type="button"
                className="btn"
                onClick={() => void handleTestConnection()}
                disabled={testingConn}
              >
                {testingConn ? "测试中..." : "测试连接"}
              </button>

              <div style={{ display: "flex", gap: "6px" }}>
                <button
                  type="button"
                  className="btn"
                  onClick={() => {
                    applyNativeOpacity(config.window_opacity);
                    setShowSettings(false);
                  }}
                >
                  取消
                </button>
                <button
                  type="button"
                  className="btn btn-primary"
                  onClick={() => void handleSaveSettings()}
                >
                  保存配置
                </button>
              </div>
            </div>

            <div className="cli-box">
              <div>
                系统环境：{sessionInfo?.os} / {sessionInfo?.session_type} (
                {sessionInfo?.desktop}) | 配置文件：{sessionInfo?.config_path}
              </div>
              <div style={{ marginTop: "6px" }}>
                Linux Wayland 系统快捷键可绑定以下触发命令（需携带访问令牌，修改端口后需重启应用生效）：
              </div>
              {(["solve", "append", "toggle", "click-through"] as const).map((action) => (
                <code key={action} style={{ display: "block" }}>
                  curl -s "http://127.0.0.1:{draftConfig.http_port || config.http_port}/{action}?token=
                  {draftConfig.http_token}"
                </code>
              ))}
            </div>
          </div>
        ) : hasConversation ? (
          <div>
            <div className="answer-toolbar">
              <span className="answer-badge">
                {formatProviderBadge(config)} · 默认语言：{config.language}
              </span>
              <div className="answer-toolbar-actions">
                {solvedShots.length === 0 && (
                  <>
                    {solveState === "streaming" ? (
                      <button
                        type="button"
                        className="btn btn-danger"
                        onClick={() => void invoke("stop_generation")}
                      >
                        停止生成
                      </button>
                    ) : (
                      <button
                        type="button"
                        className="btn"
                        onClick={() =>
                          void invoke("regenerate_with_language", { language: config.language })
                        }
                        title={`使用 ${config.language} 重新回答当前问题`}
                      >
                        重生成
                      </button>
                    )}
                    <button
                      type="button"
                      className="btn"
                      onClick={() => void invoke("clear_session")}
                    >
                      清空
                    </button>
                  </>
                )}
                {(answerText || historyTurns.some((t) => Boolean(t.answer))) && (
                  <button
                    type="button"
                    className="btn"
                    onClick={() => void handleCopyFull()}
                  >
                    {copiedFull ? "已复制全文 ✓" : "复制全文"}
                  </button>
                )}
              </div>
            </div>
            {historyTurns.map((turn, idx) => (
              <div className="history-turn" key={`turn-${idx}`}>
                {turn.user_text && (
                  <div className="user-question-bubble">{turn.user_text}</div>
                )}
                {turn.reasoning && (
                  <details className="reasoning-block">
                    <summary>思考过程（{turn.reasoning.length} 字）</summary>
                    <pre>{turn.reasoning}</pre>
                  </details>
                )}
                {turn.answer && (
                  <div
                    className="markdown-body"
                    dangerouslySetInnerHTML={{ __html: historyRenderedHtml[idx] ?? "" }}
                    onClick={(e) => void handleMarkdownClick(e)}
                  />
                )}
              </div>
            ))}
            {activeUserText && (
              <div className="user-question-bubble">{activeUserText}</div>
            )}
            {reasoningText && (
              <details className="reasoning-block" open={!answerText}>
                <summary>
                  {answerText ? "思考过程" : "思考中…"}（{reasoningText.length} 字）
                </summary>
                <pre>{reasoningText}</pre>
              </details>
            )}
            {answerText ? (
              <div
                className="markdown-body"
                dangerouslySetInnerHTML={{ __html: renderedHtml }}
                onClick={(e) => void handleMarkdownClick(e)}
              />
            ) : solveState === "streaming" ? (
              <div className="streaming-placeholder">
                <span className="status-dot streaming" />
                <span>{formatStreamingStatus(config, solvedShots.length > 0)}</span>
              </div>
            ) : null}
          </div>
        ) : (
          <div className="welcome-card">
            <h2>快捷键全屏识题助手</h2>
            <p>
              切到浏览器、IDE 或 PDF 题目页面后，直接按快捷键自动隐藏本窗口、截取全屏并识别题目，给出解题思路与{" "}
              <strong>{config.language}</strong> 参考代码。
            </p>

            <div className="shortcut-grid">
              <kbd>{config.hotkey_solve}</kbd>
              <span>开启新题：隐藏浮窗 → 截取当前屏 → 识别并输出思路与代码</span>

              <kbd>{config.hotkey_append}</kbd>
              <span>追加后续截图：滚屏后自动合并本题已有截图并立即重新解题</span>

              <kbd>{config.hotkey_toggle}</kbd>
              <span>显示 / 隐藏悬浮窗（窗内按 Esc 也可快速隐藏）</span>

              <kbd>{config.hotkey_click_through}</kbd>
              <span>开 / 关鼠标穿透（开启后点击直达下方窗口，浮窗只做透明显示）</span>
            </div>

            {needsApiKey && (
              <div className="api-callout">
                <span>尚未配置 API Key，可填写接口信息或直接复用本机已登录 CLI。</span>
                <div className="callout-actions">
                  {sessionInfo?.agy_available && (
                    <button
                      type="button"
                      className="btn"
                      onClick={() => void handleSwitchProvider("agy_cli")}
                    >
                      用 agy CLI
                    </button>
                  )}
                  {sessionInfo?.claude_available && (
                    <button
                      type="button"
                      className="btn"
                      onClick={() => void handleSwitchProvider("claude_cli")}
                    >
                      用 Claude CLI
                    </button>
                  )}
                  {sessionInfo?.codex_available && (
                    <button
                      type="button"
                      className="btn"
                      onClick={() => void handleSwitchProvider("codex_cli")}
                    >
                      用 Codex CLI
                    </button>
                  )}
                  <button
                    type="button"
                    className="btn btn-primary"
                    onClick={() => {
                      setDraftConfig(config);
                      setShowSettings(true);
                    }}
                  >
                    立即配置
                  </button>
                </div>
              </div>
            )}
          </div>
        )}
        </div>
      </main>

      {!showSettings && (
        <div className="composer" ref={composerRef}>
          <textarea
            ref={composerInputRef}
            className="composer-input"
            rows={1}
            value={composerText}
            placeholder={
              hasConversation
                ? "追问，或输入新题（Enter 追问）"
                : "输入题目或问题（Enter 发送，Shift+Enter 换行）"
            }
            title={
              hasConversation
                ? "继续追问上一个回答，或输入新题后点「作为新题」。Enter 追问，Shift+Enter 换行"
                : undefined
            }
            onChange={(e) => {
              setComposerText(e.target.value);
              const el = e.currentTarget;
              el.style.height = "auto";
              el.style.height = `${Math.min(el.scrollHeight, 96)}px`;
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
                e.preventDefault();
                void handleSubmitComposer(hasConversation);
              }
            }}
          />
          <div className="composer-actions">
            {hasConversation && (
              <button
                type="button"
                className="btn"
                disabled={!composerText.trim() || solveState === "capturing"}
                onClick={() => void handleSubmitComposer(false)}
                title="清空当前截图与对话上下文，作为一道新题发送"
              >
                作为新题
              </button>
            )}
            <button
              type="button"
              className="btn btn-primary"
              disabled={!composerText.trim() || solveState === "capturing"}
              onClick={() => void handleSubmitComposer(hasConversation)}
              title={
                hasConversation
                  ? "保留当前截图与历史回答上下文继续追问"
                  : "直接发送文字题目给模型解答"
              }
            >
              {hasConversation ? "继续追问" : "发送提问"}
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
