import { useEffect, useMemo, useRef, useState } from "react";
import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { isLocalEndpoint } from "./endpoint";
import { initialUiLanguage, MESSAGES, rememberUiLanguage, type Messages } from "./i18n";
import { renderMarkdown } from "./markdown";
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
  ui_language: "auto",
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

function formatProviderBadge(cfg: AppConfig, t: Messages): string {
  switch (cfg.provider) {
    case "agy_cli":
      return `agy CLI · ${cfg.agy_model || t.defaultModel}`;
    case "claude_cli":
      return `Claude CLI · ${cfg.claude_model.trim() || t.defaultModel}`;
    case "codex_cli":
      return `Codex CLI · ${cfg.codex_model.trim() || t.defaultModel}`;
    default:
      return `API · ${cfg.model}`;
  }
}

function formatStreamingStatus(cfg: AppConfig, hasShots: boolean, t: Messages): string {
  switch (cfg.provider) {
    case "agy_cli":
      return t.waitingForCli("agy CLI", cfg.agy_model || t.defaultModel, hasShots);
    case "claude_cli":
      return t.waitingForCli("Claude CLI", cfg.claude_model.trim() || t.defaultModel, hasShots);
    case "codex_cli":
      return t.waitingForCli("Codex CLI", cfg.codex_model.trim() || t.defaultModel, hasShots);
    default:
      return t.waitingForModel(cfg.model);
  }
}

/** Streamed tokens are batched and committed at most this often, so markdown + highlighting
 *  run ~12x/s instead of once per token (which is O(n²) over a long answer). */
const STREAM_FLUSH_MS = 80;

type UpdateStep = { state: "preparing" | "installing" } | UpdateProgressEvent;

function formatUpdateStep(step: UpdateStep, t: Messages): string {
  if ("state" in step) return step.state === "preparing" ? t.updatePreparing : t.updateInstalling;
  return t.updateDownloading(step.percent);
}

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
function flashCopyResult(btn: HTMLElement, result: string, label: string) {
  window.clearTimeout(copyLabelTimers.get(btn));
  btn.textContent = result;
  const timer = window.setTimeout(() => {
    btn.textContent = label;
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
  t,
  value,
  emptyMeans,
  onChange,
}: {
  t: Messages;
  value: string;
  emptyMeans: string;
  onChange: (value: string) => void;
}) {
  return (
    <div className="form-group">
      <label>{t.proxy}</label>
      <div className="input-with-btn">
        <input
          type="text"
          value={value}
          onChange={(e) => onChange(e.target.value)}
          placeholder={t.proxyPlaceholder(emptyMeans)}
        />
        <button
          type="button"
          className="btn"
          onClick={() => onChange("http://127.0.0.1:7897")}
          title={t.proxy7897Title}
        >
          7897
        </button>
        <button
          type="button"
          className="btn"
          onClick={() => onChange("http://127.0.0.1:7890")}
          title={t.proxy7890Title}
        >
          7890
        </button>
        {value && (
          <button type="button" className="btn" onClick={() => onChange("")}>
            {t.clear}
          </button>
        )}
      </div>
      <span className="field-hint">{t.proxyHint}</span>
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
  t,
  provider,
  value,
  list,
  onChange,
  onRefresh,
}: {
  t: Messages;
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
  if (loading) hint = t.cliModelsLoading(binaryName);
  else if (list?.error) {
    hint = t.cliModelsFailed(Boolean(list.models), list.error);
  } else if (list?.models) hint = t.cliModelsLoaded(binaryName, list.models.length);

  return (
    <div className="form-group">
      <label>{t.cliModel(label)}</label>
      <div className="input-with-btn">
        <select
          value={custom ? CUSTOM_MODEL : current}
          onChange={(e) => {
            const picked = e.target.value;
            setCustom(picked === CUSTOM_MODEL);
            if (picked !== CUSTOM_MODEL) onChange(picked);
          }}
        >
          <option value="">{t.cliModelDefault}</option>
          {!isListed && !custom && <option value={current}>{current}</option>}
          {models.map((m) => (
            <option key={m.id} value={m.id}>
              {m.label === m.id ? m.id : `${m.label} (${m.id})`}
            </option>
          ))}
          <option value={CUSTOM_MODEL}>{t.cliModelCustom}</option>
        </select>
        <button type="button" className="btn" onClick={onRefresh} disabled={loading}>
          {loading ? t.cliModelsRefreshing : t.cliModelsRefresh}
        </button>
      </div>
      {custom && (
        <input
          type="text"
          autoFocus
          value={value}
          onChange={(e) => onChange(e.target.value)}
          placeholder={t.cliModelCustomPlaceholder}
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
  const [updateStep, setUpdateStep] = useState<UpdateStep | null>(null);
  const [updateCheck, setUpdateCheck] = useState<{ ok: boolean; msg: string } | null>(null);
  const [cliModels, setCliModels] = useState<Partial<Record<CliProvider, CliModelList>>>({});

  const [startLanguage] = useState(initialUiLanguage);
  const uiLanguage = sessionInfo?.ui_language ?? startLanguage;
  const t = MESSAGES[uiLanguage];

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
    document.documentElement.lang = uiLanguage === "zh" ? "zh-CN" : "en";
    if (sessionInfo) rememberUiLanguage(uiLanguage);
  }, [sessionInfo, uiLanguage]);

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
        setErrorMsg(t.loadFailed(String(err)));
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
          setUpdateStep(percent === 100 ? { state: "installing" } : { percent });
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
    () => historyTurns.map((turn) => renderMarkdown(turn.answer, uiLanguage)),
    [historyTurns, uiLanguage],
  );
  const renderedHtml = useMemo(
    () => renderMarkdown(answerText, uiLanguage, solveState === "streaming"),
    [answerText, uiLanguage, solveState],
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
      flashCopyResult(btn, t.copied, t.copyCode);
    } catch {
      flashCopyResult(btn, t.copyFailed, t.copyCode);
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
      setErrorMsg(t.languageFailed(String(err)));
    }
  };

  const handleResumeAutoHeight = async () => {
    try {
      await invoke("resume_auto_height");
      // Heights sent in the meantime were ignored, so the next one has to go out in any case.
      lastSentHeightRef.current = 0;
      scheduleAutoResize();
    } catch (err) {
      setErrorMsg(t.autoHeightFailed(String(err)));
    }
  };

  // Once enabled the overlay can no longer be clicked, so it is only ever turned off from outside:
  // the global hotkey, or `/click-through` on the local HTTP API (Wayland).
  const handleEnableClickThrough = async () => {
    try {
      await invoke("set_click_through", { enabled: true });
    } catch (err) {
      setErrorMsg(t.clickThroughFailed(String(err)));
    }
  };

  const handleToggleAlwaysOnTop = async () => {
    const next = !config.always_on_top;
    showSetting({ always_on_top: next });
    try {
      await invoke("set_always_on_top", { enabled: next });
    } catch (err) {
      showSetting({ always_on_top: !next });
      setErrorMsg(t.pinFailed(String(err)));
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
      setErrorMsg(t.opacityFailed(String(err)));
    }
  };

  const openSettings = () => {
    setDraftConfig(config);
    setTestResult(null);
    setUpdateCheck(null);
    setShowSettings(true);
  };

  const closeSettings = () => {
    applyNativeOpacity(config.window_opacity);
    setShowSettings(false);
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
      // The backend's notes and errors in there are in the previous language.
      if (updatedInfo.ui_language !== uiLanguage) setCliModels({});
      setShowSettings(false);
    } catch (err) {
      setTestResult({ ok: false, msg: t.saveFailed(String(err)) });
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

  // Ask a CLI for its models the first time its settings are shown; the refresh button asks again.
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
    setUpdateCheck({ ok: true, msg: t.checkingUpdate });
    try {
      const found = await findUpdate();
      setDismissedUpdate(null);
      setUpdateCheck({
        ok: true,
        msg: found ? t.updateFound(found.version) : t.upToDate,
      });
    } catch (err) {
      setUpdateCheck({ ok: false, msg: t.checkUpdateFailed(String(err)) });
    }
  };

  const handleInstallUpdate = async () => {
    setErrorMsg(null);
    setUpdateStep({ state: "preparing" });
    try {
      await invoke("install_update");
    } catch (err) {
      setUpdateStep(null);
      setErrorMsg(t.updateFailed(String(err)));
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
      setErrorMsg(t.providerFailed(String(err)));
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
      if (turn.user_text) parts.push(`${t.copiedQuestion}\n${turn.user_text}`);
      if (turn.answer) parts.push(turn.answer);
    }
    if (activeUserText) parts.push(`${t.copiedQuestion}\n${activeUserText}`);
    if (answerText) parts.push(answerText);
    const fullText = parts.join("\n\n---\n\n");
    if (!fullText) return;
    try {
      await navigator.clipboard.writeText(fullText);
      setCopiedFull(true);
      setTimeout(() => setCopiedFull(false), 1500);
    } catch (err) {
      setErrorMsg(t.copyFullFailed(String(err)));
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
      setErrorMsg(t.sendFailed(String(err)));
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
    sessionInfo.registered_hotkeys.includes("click_through");
  let clickThroughExitHint = t.exitByTray;
  if (clickThroughHotkeyActive) {
    clickThroughExitHint = t.exitByHotkey(config.hotkey_click_through);
  } else if (sessionInfo?.http_port) {
    clickThroughExitHint = t.exitByCurl(
      `curl "http://127.0.0.1:${sessionInfo.http_port}/click-through?token=${config.http_token}"`,
    );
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
            <span className="status-text">{t.status[solveState]}</span>
          </div>

          <div className="titlebar-actions">
            {manualHeight && (
              <button
                type="button"
                className="btn btn-icon"
                onClick={() => void handleResumeAutoHeight()}
                title={t.autoHeightTitle}
              >
                {t.autoHeight}
              </button>
            )}

            <button
              type="button"
              className="btn btn-icon"
              onClick={showSettings ? closeSettings : openSettings}
              title={t.settings}
            >
              {t.settings}
            </button>

            <button
              type="button"
              className="btn btn-icon"
              onClick={() => void invoke("hide_window")}
              title={t.hideTitle(config.hotkey_toggle)}
            >
              {t.hide}
            </button>

            <button
              type="button"
              className="btn btn-icon btn-danger"
              onClick={() => void invoke("quit_app")}
              title={t.quitTitle}
            >
              {t.quit}
            </button>
          </div>
        </div>

        <div className="titlebar-row-controls">
          <div className="titlebar-controls-left">
            <select
              className="lang-select"
              title={t.codeLanguageTitle}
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
              title={t.solveTitle(config.hotkey_solve)}
            >
              {t.solve}
            </button>

            <button
              type="button"
              className="btn"
              onClick={() => void invoke("append_capture")}
              disabled={solveState === "capturing"}
              title={t.appendTitle(config.hotkey_append)}
            >
              {t.append}
            </button>

            <button
              type="button"
              className={`btn btn-icon ${config.always_on_top ? "btn-pinned" : ""}`}
              onClick={() => void handleToggleAlwaysOnTop()}
              title={config.always_on_top ? t.pinnedTitle : t.unpinnedTitle}
            >
              {t.pin}
            </button>

            <button
              type="button"
              className="btn btn-icon"
              onClick={() => void handleEnableClickThrough()}
              title={t.clickThroughTitle(clickThroughExitHint)}
            >
              {t.clickThrough}
            </button>
          </div>

          <div className="opacity-control" title={t.opacityTitle(Math.round(activeOpacity * 100))}>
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
            <span>{t.clickThroughOn(clickThroughExitHint)}</span>
          </div>
        )}

        {/* Config file could not be read / was partly invalid at startup */}
        {sessionInfo?.config_warning && !configWarningDismissed && !showSettings && (
          <div className="banner banner-warning">
            <span>{sessionInfo.config_warning}</span>
            <button type="button" className="btn" onClick={() => setConfigWarningDismissed(true)}>
              {t.gotIt}
            </button>
          </div>
        )}

        {update && (update.version !== dismissedUpdate || updateStep) && (
          <div className="banner banner-update">
            <span>
              {updateStep
                ? t.updateProgress(formatUpdateStep(updateStep, t), update.version)
                : t.updateAvailable(update.version, appVersion)}
              {!update.installable && t.updateByHand(RELEASES_URL)}
            </span>
            {!updateStep && (
              <div className="banner-actions">
                {update.installable && (
                  <button
                    type="button"
                    className="btn btn-primary"
                    onClick={() => void handleInstallUpdate()}
                  >
                    {t.updateAndRestart}
                  </button>
                )}
                <button
                  type="button"
                  className="btn"
                  onClick={() => setDismissedUpdate(update.version)}
                >
                  {t.later}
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
                t.moreWarnings(sessionInfo.hotkey_warnings.length - 1)}
            </span>
            <button
              type="button"
              className="btn"
              onClick={openSettings}
            >
              {t.showDetails}
            </button>
          </div>
        )}

        {/* Error Banner */}
        {errorMsg && (
          <div className="banner banner-error">
            <span>{errorMsg}</span>
            <button type="button" className="btn" onClick={() => setErrorMsg(null)}>
              {t.close}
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
                title={t.shotTitle(shot.monitor_label)}
              >
                <img src={shot.thumbnail_url} alt={t.shotAlt(idx + 1)} draggable={false} />
                <div className="shot-meta">
                  <div>{t.shot(idx + 1)}</div>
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
                {t.stop}
              </button>
            ) : (
              <button
                type="button"
                className="btn"
                onClick={() => void invoke("regenerate_with_language", { language: config.language })}
                title={t.regenerateShotsTitle(config.language)}
              >
                {t.regenerate}
              </button>
            )}
            <button
              type="button"
              className="btn"
              onClick={() => {
                void invoke("clear_session");
              }}
            >
              {t.clear}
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
            <h2>{t.settingsTitle}</h2>

            {sessionInfo?.hotkey_warnings.map((warning) => (
              <div className="field-hint warn" key={warning}>
                {warning}
              </div>
            ))}

            <div className="form-group">
              <label>{t.uiLanguage}</label>
              <select
                // The backend takes anything else, which only a file edited by hand has, for "auto".
                value={["zh", "en"].includes(draftConfig.ui_language) ? draftConfig.ui_language : "auto"}
                onChange={(e) => setDraftConfig({ ...draftConfig, ui_language: e.target.value })}
              >
                <option value="auto">{t.uiLanguageAuto}</option>
                <option value="zh">简体中文</option>
                <option value="en">English</option>
              </select>
            </div>

            <div className="form-group">
              <label>{t.backend}</label>
              <select
                value={draftConfig.provider}
                onChange={(e) => {
                  setTestResult(null);
                  setDraftConfig({ ...draftConfig, provider: e.target.value });
                }}
              >
                <option value="openai">{t.backendApi}</option>
                <option value="agy_cli">{t.backendAgy}</option>
                <option value="claude_cli">{t.backendClaude}</option>
                <option value="codex_cli">{t.backendCodex}</option>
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
                      t={t}
                      provider={provider}
                      value={draftConfig[meta.modelField]}
                      list={cliModels[provider]}
                      onChange={(model) =>
                        setDraftConfig({ ...draftConfig, [meta.modelField]: model })
                      }
                      onRefresh={() => void loadCliModels(provider)}
                    />

                    <ProxyField
                      t={t}
                      value={currentProxy}
                      emptyMeans={t.proxyEmptyCli}
                      onChange={(proxy) => setDraftConfig({ ...draftConfig, [meta.proxyField]: proxy })}
                    />

                    <NumberField
                      label={t.cliTimeout}
                      hint={t.cliTimeoutHint(CLI_TIMEOUT_BOUNDS.min, CLI_TIMEOUT_BOUNDS.max)}
                      bounds={CLI_TIMEOUT_BOUNDS}
                      step={60}
                      value={draftConfig.cli_timeout_secs}
                      emptyValue={config.cli_timeout_secs}
                      onChange={(secs) => setDraftConfig({ ...draftConfig, cli_timeout_secs: secs })}
                    />

                    <div className="form-row">
                      <div className="form-group">
                        <label>{t.cliPath(meta.binaryName)}</label>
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
                            ? t.cliFound(resolvedPath ?? "")
                            : t.cliNotFound(meta.binaryName)}
                        </span>
                      </div>

                      <div className="form-group">
                        <label>{t.codeLanguage}</label>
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
                  <label>{t.baseUrl}</label>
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
                  <label>{t.apiKey}</label>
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
                      {showApiKey ? t.hide : t.show}
                    </button>
                  </div>
                </div>

                <ProxyField
                  t={t}
                  value={draftConfig.api_proxy}
                  emptyMeans={t.proxyEmptyApi}
                  onChange={(proxy) => setDraftConfig({ ...draftConfig, api_proxy: proxy })}
                />

                <div className="form-row">
                  <div className="form-group">
                    <label>{t.model}</label>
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
                    <label>{t.codeLanguage}</label>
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
                <label>{t.captureMode}</label>
                <select
                  value={draftConfig.capture_mode}
                  onChange={(e) =>
                    setDraftConfig({ ...draftConfig, capture_mode: e.target.value })
                  }
                >
                  <option value="active_monitor">{t.captureActive}</option>
                  <option value="all_monitors">{t.captureAll}</option>
                </select>
              </div>

              <NumberField
                label={t.httpPort}
                bounds={HTTP_PORT_BOUNDS}
                value={draftConfig.http_port}
                emptyValue={config.http_port}
                onChange={(port) => setDraftConfig({ ...draftConfig, http_port: port })}
              />
            </div>

            <div className="form-row">
              <div className="form-group">
                <label>{t.hotkeySolve}</label>
                <input
                  type="text"
                  value={draftConfig.hotkey_solve}
                  onChange={(e) =>
                    setDraftConfig({ ...draftConfig, hotkey_solve: e.target.value })
                  }
                />
              </div>
              <div className="form-group">
                <label>{t.hotkeyAppend}</label>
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
                <label>{t.hotkeyToggle}</label>
                <input
                  type="text"
                  value={draftConfig.hotkey_toggle}
                  onChange={(e) =>
                    setDraftConfig({ ...draftConfig, hotkey_toggle: e.target.value })
                  }
                />
              </div>
              <div className="form-group">
                <label>{t.hotkeyClickThrough}</label>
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
                <label>{t.opacity(Math.round(draftConfig.window_opacity * 100))}</label>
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
                <label>{t.windowLayer}</label>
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
                  <span>{t.alwaysOnTop}</span>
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
                  <span>{t.clickThroughSetting(draftConfig.hotkey_click_through)}</span>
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
                  <span>{t.excludeFromCapture}</span>
                </label>
              </div>
            </div>

            <div className="form-group">
              <label>{t.extraPrompt}</label>
              <textarea
                rows={2}
                value={draftConfig.extra_instruction}
                onChange={(e) =>
                  setDraftConfig({
                    ...draftConfig,
                    extra_instruction: e.target.value,
                  })
                }
                placeholder={t.extraPromptPlaceholder}
              />
            </div>

            <div className="form-group">
              <label>{t.updates(appVersion)}</label>
              <div className="update-row">
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={draftConfig.check_updates}
                    onChange={(e) =>
                      setDraftConfig({ ...draftConfig, check_updates: e.target.checked })
                    }
                  />
                  <span>{t.autoUpdateCheck}</span>
                </label>
                <button
                  type="button"
                  className="btn"
                  onClick={() => void handleCheckUpdate()}
                  disabled={updateStep !== null}
                >
                  {t.checkUpdate}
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
                {testingConn ? t.testing : t.testConnection}
              </button>

              <div style={{ display: "flex", gap: "6px" }}>
                <button
                  type="button"
                  className="btn"
                  onClick={closeSettings}
                >
                  {t.cancel}
                </button>
                <button
                  type="button"
                  className="btn btn-primary"
                  onClick={() => void handleSaveSettings()}
                >
                  {t.save}
                </button>
              </div>
            </div>

            <div className="cli-box">
              <div>
                {sessionInfo &&
                  t.environment(
                    `${sessionInfo.os} / ${sessionInfo.session_type} (${sessionInfo.desktop})`,
                    sessionInfo.config_path,
                  )}
              </div>
              <div style={{ marginTop: "6px" }}>{t.curlHint}</div>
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
                {t.answerBadge(formatProviderBadge(config, t), config.language)}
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
                        {t.stop}
                      </button>
                    ) : (
                      <button
                        type="button"
                        className="btn"
                        onClick={() =>
                          void invoke("regenerate_with_language", { language: config.language })
                        }
                        title={t.regenerateTextTitle(config.language)}
                      >
                        {t.regenerate}
                      </button>
                    )}
                    <button
                      type="button"
                      className="btn"
                      onClick={() => void invoke("clear_session")}
                    >
                      {t.clear}
                    </button>
                  </>
                )}
                {(answerText || historyTurns.some((t) => Boolean(t.answer))) && (
                  <button
                    type="button"
                    className="btn"
                    onClick={() => void handleCopyFull()}
                  >
                    {copiedFull ? t.copiedFull : t.copyFull}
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
                    <summary>{t.thoughts(turn.reasoning.length)}</summary>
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
                  {answerText ? t.thoughts(reasoningText.length) : t.thinking(reasoningText.length)}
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
                <span>{formatStreamingStatus(config, solvedShots.length > 0, t)}</span>
              </div>
            ) : null}
          </div>
        ) : (
          <div className="welcome-card">
            <h2>{t.welcomeTitle}</h2>
            <p>
              {t.welcomeBefore}
              <strong>{config.language}</strong>
              {t.welcomeAfter}
            </p>

            <div className="shortcut-grid">
              <kbd>{config.hotkey_solve}</kbd>
              <span>{t.solveHotkey}</span>

              <kbd>{config.hotkey_append}</kbd>
              <span>{t.appendHotkey}</span>

              <kbd>{config.hotkey_toggle}</kbd>
              <span>{t.toggleHotkey}</span>

              <kbd>{config.hotkey_click_through}</kbd>
              <span>{t.clickThroughHotkey}</span>
            </div>

            {needsApiKey && (
              <div className="api-callout">
                <span>{t.noApiKey}</span>
                <div className="callout-actions">
                  {sessionInfo?.agy_available && (
                    <button
                      type="button"
                      className="btn"
                      onClick={() => void handleSwitchProvider("agy_cli")}
                    >
                      {t.useCli("agy CLI")}
                    </button>
                  )}
                  {sessionInfo?.claude_available && (
                    <button
                      type="button"
                      className="btn"
                      onClick={() => void handleSwitchProvider("claude_cli")}
                    >
                      {t.useCli("Claude CLI")}
                    </button>
                  )}
                  {sessionInfo?.codex_available && (
                    <button
                      type="button"
                      className="btn"
                      onClick={() => void handleSwitchProvider("codex_cli")}
                    >
                      {t.useCli("Codex CLI")}
                    </button>
                  )}
                  <button
                    type="button"
                    className="btn btn-primary"
                    onClick={openSettings}
                  >
                    {t.configureNow}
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
                ? t.followUpPlaceholder
                : t.questionPlaceholder
            }
            title={hasConversation ? t.followUpInputTitle : t.questionInputTitle}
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
                title={t.asNewTitle}
              >
                {t.asNew}
              </button>
            )}
            <button
              type="button"
              className="btn btn-primary"
              disabled={!composerText.trim() || solveState === "capturing"}
              onClick={() => void handleSubmitComposer(hasConversation)}
              title={hasConversation ? t.followUpTitle : t.sendTitle}
            >
              {hasConversation ? t.followUp : t.send}
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
