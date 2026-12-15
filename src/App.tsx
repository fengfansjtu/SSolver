import { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { renderMarkdown } from "./markdown";
import {
  SUPPORTED_LANGUAGES,
  type AppConfig,
  type CapturedImage,
  type QueueUpdatedEvent,
  type SessionInfo,
  type SolveChunkEvent,
  type SolveState,
  type SolveStatusEvent,
} from "./types";

const DEFAULT_CONFIG: AppConfig = {
  api_base_url: "https://api.openai.com/v1",
  api_key: "",
  model: "gpt-4o",
  language: "C++",
  capture_mode: "active_monitor",
  hotkey_solve: "Alt+Shift+S",
  hotkey_append: "Alt+Shift+A",
  hotkey_toggle: "Alt+Shift+H",
  http_port: 18765,
  extra_instruction: "",
  always_on_top: true,
  window_opacity: 0.85,
};

const STATUS_LABELS: Record<SolveState, string> = {
  idle: "就绪",
  capturing: "正在截屏...",
  streaming: "识别与解题中...",
  done: "已完成",
  error: "出错",
};

function applyOpacityCss(alpha: number) {
  const a = Math.min(1, Math.max(0.15, Number.isFinite(alpha) ? alpha : 0.85));
  const style = document.documentElement.style;
  style.setProperty("--bg-alpha", a.toFixed(2));
  style.setProperty("--elevated-alpha", Math.min(1, a + 0.06).toFixed(2));
  style.setProperty("--card-alpha", Math.min(1, a + 0.04).toFixed(2));
  style.setProperty("--code-alpha", Math.min(1, a + 0.08).toFixed(2));
}

export default function App() {
  const [config, setConfig] = useState<AppConfig>(DEFAULT_CONFIG);
  const [draftConfig, setDraftConfig] = useState<AppConfig>(DEFAULT_CONFIG);
  const [sessionInfo, setSessionInfo] = useState<SessionInfo | null>(null);
  const [solveState, setSolveState] = useState<SolveState>("idle");
  const [screenshots, setScreenshots] = useState<CapturedImage[]>([]);
  const [answerText, setAnswerText] = useState("");
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [showSettings, setShowSettings] = useState(false);
  const [showApiKey, setShowApiKey] = useState(false);
  const [testResult, setTestResult] = useState<{ ok: boolean; msg: string } | null>(null);
  const [testingConn, setTestingConn] = useState(false);
  const [copiedFull, setCopiedFull] = useState(false);

  const activeReqIdRef = useRef<number>(0);
  const lastSeqRef = useRef<number>(0);
  const scrollContainerRef = useRef<HTMLDivElement | null>(null);
  const headerRef = useRef<HTMLElement | null>(null);
  const bannerAreaRef = useRef<HTMLDivElement | null>(null);
  const shotStripRef = useRef<HTMLDivElement | null>(null);
  const contentInnerRef = useRef<HTMLDivElement | null>(null);
  const lastSentHeightRef = useRef<number>(0);
  const resizeTimerRef = useRef<number | null>(null);
  const opacityTimerRef = useRef<number | null>(null);
  const stickToBottomRef = useRef(true);

  useEffect(() => {
    void (async () => {
      try {
        const [cfg, info] = await Promise.all([
          invoke<AppConfig>("get_config"),
          invoke<SessionInfo>("get_session_info"),
        ]);
        setConfig(cfg);
        setDraftConfig(cfg);
        setSessionInfo(info);
      } catch (err) {
        setErrorMsg(`初始化读取配置失败: ${String(err)}`);
      }
    })();
  }, []);

  useEffect(() => {
    let cancelled = false;
    const unlisteners: Array<() => void> = [];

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
          setSolveState(p.state);
          setScreenshots(p.screenshots || []);
          setErrorMsg(p.error);
          if (p.state === "capturing" || p.state === "idle") {
            lastSeqRef.current = 0;
            setAnswerText("");
            stickToBottomRef.current = true;
          }
          if (p.state === "streaming") {
            lastSeqRef.current = 0;
            setAnswerText("");
            setShowSettings(false);
            stickToBottomRef.current = true;
          }
        }),
        register<SolveChunkEvent>("solve-chunk", (event) => {
          const { request_id, seq, delta } = event.payload;
          if (request_id !== activeReqIdRef.current) {
            activeReqIdRef.current = request_id;
            lastSeqRef.current = 0;
          }
          if (seq <= lastSeqRef.current) {
            return;
          }
          lastSeqRef.current = seq;
          setAnswerText((prev) => prev + delta);
        }),
        register<QueueUpdatedEvent>("queue-updated", (event) => {
          setScreenshots(event.payload.screenshots || []);
          setErrorMsg(null);
        }),
      ]);
    })();

    return () => {
      cancelled = true;
      for (const unlisten of unlisteners) {
        unlisten();
      }
    };
  }, []);

  useEffect(() => {
    const el = scrollContainerRef.current;
    if (!el || !stickToBottomRef.current) return;
    el.scrollTop = el.scrollHeight;
  }, [answerText]);

  useEffect(() => {
    const activeOpacity = showSettings
      ? draftConfig.window_opacity
      : config.window_opacity;
    applyOpacityCss(activeOpacity);
  }, [config.window_opacity, draftConfig.window_opacity, showSettings]);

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
          const contentH = contentInnerRef.current?.scrollHeight ?? 160;
          const desired = Math.ceil(headerH + bannerH + shotStripH + contentH + 28);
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
    screenshots.length,
    errorMsg,
    solveState,
    sessionInfo,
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
      if (e.key === "Escape") {
        if (showSettings) {
          setShowSettings(false);
        } else {
          void invoke("hide_window");
        }
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [showSettings]);

  const renderedHtml = useMemo(() => renderMarkdown(answerText), [answerText]);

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
      const original = btn.textContent;
      btn.textContent = "已复制 ✓";
      setTimeout(() => {
        btn.textContent = original || "复制代码";
      }, 1500);
    } catch {
      btn.textContent = "复制失败";
    }
  };

  const handleLanguageChange = async (newLang: string) => {
    const next = { ...config, language: newLang };
    setConfig(next);
    setDraftConfig(next);
    try {
      await invoke("regenerate_with_language", { language: newLang });
    } catch (err) {
      setErrorMsg(`切换语言失败: ${String(err)}`);
    }
  };

  const handleToggleAlwaysOnTop = async () => {
    const next = !config.always_on_top;
    setConfig((prev) => ({ ...prev, always_on_top: next }));
    setDraftConfig((prev) => ({ ...prev, always_on_top: next }));
    try {
      await invoke("set_always_on_top", { enabled: next });
    } catch (err) {
      setErrorMsg(`切换置顶状态失败: ${String(err)}`);
    }
  };

  const handleOpacityInput = (val: number) => {
    applyOpacityCss(val);
    setConfig((prev) => ({ ...prev, window_opacity: val }));
    setDraftConfig((prev) => ({ ...prev, window_opacity: val }));
    if (opacityTimerRef.current !== null) {
      window.clearTimeout(opacityTimerRef.current);
    }
    opacityTimerRef.current = window.setTimeout(() => {
      opacityTimerRef.current = null;
      void handleOpacityCommit(val);
    }, 250);
  };

  const handleOpacityCommit = async (val: number) => {
    if (opacityTimerRef.current !== null) {
      window.clearTimeout(opacityTimerRef.current);
      opacityTimerRef.current = null;
    }
    try {
      const clamped = await invoke<number>("set_window_opacity", { opacity: val });
      applyOpacityCss(clamped);
      setConfig((prev) => ({ ...prev, window_opacity: clamped }));
      setDraftConfig((prev) => ({ ...prev, window_opacity: clamped }));
    } catch (err) {
      setErrorMsg(`保存透明度失败: ${String(err)}`);
    }
  };

  const handleSaveSettings = async () => {
    setErrorMsg(null);
    try {
      const updatedInfo = await invoke<SessionInfo>("save_config_cmd", {
        config: draftConfig,
      });
      setConfig(draftConfig);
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
        config: draftConfig,
      });
      setTestResult({ ok: true, msg });
    } catch (err) {
      setTestResult({ ok: false, msg: String(err) });
    } finally {
      setTestingConn(false);
    }
  };

  const handleCopyFull = async () => {
    if (!answerText) return;
    await navigator.clipboard.writeText(answerText);
    setCopiedFull(true);
    setTimeout(() => setCopiedFull(false), 1500);
  };

  const needsApiKey =
    !config.api_key.trim() &&
    !sessionInfo?.has_env_api_key &&
    !config.api_base_url.includes("127.0.0.1") &&
    !config.api_base_url.includes("localhost");

  const isBusy = solveState === "capturing" || solveState === "streaming";

  const activeOpacity = showSettings
    ? draftConfig.window_opacity
    : config.window_opacity;

  return (
    <div className="app-shell">
      {/* Draggable Titlebar: ONLY .titlebar-left carries data-tauri-drag-region so controls stay interactive */}
      <header className="titlebar" ref={headerRef}>
        <div className="titlebar-left" data-tauri-drag-region>
          <span className={`status-dot ${solveState}`} data-tauri-drag-region />
          <span className="brand" data-tauri-drag-region>
            ScreenSolver
          </span>
          {solveState !== "idle" && (
            <span className="status-text" data-tauri-drag-region>
              {STATUS_LABELS[solveState]}
            </span>
          )}
        </div>

        <div className="titlebar-actions">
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
            disabled={isBusy}
            title={`追加当前屏截图，用于长题滚屏拼接 (${config.hotkey_append})`}
          >
            +追加
          </button>

          <div className="opacity-control" title={`浮窗透明度 ${Math.round(activeOpacity * 100)}%`}>
            <input
              type="range"
              className="opacity-slider"
              min={0.15}
              max={1}
              step={0.01}
              value={activeOpacity}
              onInput={(e) => handleOpacityInput(Number((e.target as HTMLInputElement).value))}
              onChange={(e) => handleOpacityInput(Number(e.target.value))}
              onPointerUp={(e) =>
                void handleOpacityCommit(Number((e.target as HTMLInputElement).value))
              }
              onMouseUp={(e) =>
                void handleOpacityCommit(Number((e.target as HTMLInputElement).value))
              }
              onTouchEnd={(e) =>
                void handleOpacityCommit(Number((e.target as HTMLInputElement).value))
              }
            />
            <span className="opacity-label">{Math.round(activeOpacity * 100)}%</span>
          </div>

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
            onClick={() => {
              setDraftConfig(config);
              setTestResult(null);
              setShowSettings((v) => !v);
            }}
            title="设置"
          >
            设置
          </button>

          <button
            type="button"
            className="btn btn-icon"
            onClick={() => void invoke("hide_window")}
            title={`隐藏浮窗 (${config.hotkey_toggle} / Esc)`}
          >
            隐藏
          </button>
        </div>
      </header>

      <div ref={bannerAreaRef}>
        {/* Environment / Hotkey Warning */}
        {sessionInfo && sessionInfo.hotkey_warnings.length > 0 && !showSettings && (
          <div className="banner banner-warning">
            <span>{sessionInfo.hotkey_warnings[0]}</span>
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
      {screenshots.length > 0 && !showSettings && (
        <div className="shot-strip" ref={shotStripRef}>
          <div className="shot-thumbs">
            {screenshots.map((shot, idx) => (
              <div className="shot-chip" key={`${shot.monitor_label}-${idx}`}>
                <img src={shot.data_url} alt={`截图 ${idx + 1}`} />
                <div className="shot-meta">
                  <div>#{idx + 1}</div>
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
                title={`使用 ${config.language} 重新分析当前截图`}
              >
                重生成
              </button>
            )}
            <button
              type="button"
              className="btn"
              onClick={() => {
                setAnswerText("");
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
                  <option value="all_monitors">全部显示器</option>
                </select>
              </div>

              <div className="form-group">
                <label>本地 HTTP 端口 (Wayland/CLI 触发)</label>
                <input
                  type="number"
                  value={draftConfig.http_port}
                  onChange={(e) =>
                    setDraftConfig({
                      ...draftConfig,
                      http_port: Number(e.target.value) || 18765,
                    })
                  }
                />
              </div>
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
                <label>追加截屏快捷键（长题拼接）</label>
                <input
                  type="text"
                  value={draftConfig.hotkey_append}
                  onChange={(e) =>
                    setDraftConfig({ ...draftConfig, hotkey_append: e.target.value })
                  }
                />
              </div>
            </div>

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
                  onInput={(e) => {
                    const v = Number((e.target as HTMLInputElement).value);
                    applyOpacityCss(v);
                    setDraftConfig({ ...draftConfig, window_opacity: v });
                  }}
                  onChange={(e) => {
                    const v = Number(e.target.value);
                    applyOpacityCss(v);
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
                  onClick={() => setShowSettings(false)}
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
                Linux Wayland 系统快捷键可绑定以下触发命令：
              </div>
              <code>curl -s http://127.0.0.1:{draftConfig.http_port}/solve</code>
            </div>
          </div>
        ) : answerText ? (
          <div>
            <div className="answer-toolbar">
              <span className="answer-badge">
                模型：{config.model} · 默认语言：{config.language}
              </span>
              <button
                type="button"
                className="btn"
                onClick={() => void handleCopyFull()}
              >
                {copiedFull ? "已复制全文 ✓" : "复制全文"}
              </button>
            </div>
            <div
              className="markdown-body"
              dangerouslySetInnerHTML={{ __html: renderedHtml }}
              onClick={(e) => void handleMarkdownClick(e)}
            />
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
              <span>一键隐藏浮窗 → 截取当前屏 → 识别并输出思路与代码</span>

              <kbd>{config.hotkey_append}</kbd>
              <span>长题分屏追加截图（滚屏后多按一次再按 {config.hotkey_solve}）</span>

              <kbd>{config.hotkey_toggle}</kbd>
              <span>显示 / 隐藏悬浮窗（窗内按 Esc 也可快速隐藏）</span>
            </div>

            {needsApiKey && (
              <div className="api-callout">
                <span>尚未配置 API Key，请先填写 OpenAI 兼容接口信息。</span>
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
            )}
          </div>
        )}
        </div>
      </main>
    </div>
  );
}
