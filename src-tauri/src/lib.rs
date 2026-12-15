pub mod capture;
pub mod config;
pub mod http_api;
pub mod llm;

use capture::CapturedImage;
use config::{
    config_file_path, detect_desktop_env, detect_session_type, load_config, save_config,
    AppConfig, SessionInfo,
};
use http_api::{spawn_http_server, ActionDispatcher, HttpState};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::async_runtime::JoinHandle;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
use tokio::sync::{Mutex, RwLock};

#[derive(Debug, Clone, Serialize)]
struct SolveStatusPayload {
    state: String,
    screenshots: Vec<CapturedImage>,
    language: String,
    error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct SolveChunkPayload {
    request_id: u64,
    seq: u64,
    delta: String,
}

#[derive(Debug, Clone, Serialize)]
struct QueueUpdatedPayload {
    screenshots: Vec<CapturedImage>,
}

pub struct AppState {
    pub config: Arc<RwLock<AppConfig>>,
    pub screenshots: Arc<RwLock<Vec<CapturedImage>>>,
    pub last_solved: Arc<AtomicBool>,
    pub request_counter: Arc<AtomicU64>,
    pub active_task: Arc<Mutex<Option<JoinHandle<()>>>>,
    pub registered_hotkeys: Arc<RwLock<Vec<String>>>,
    pub hotkey_warnings: Arc<RwLock<Vec<String>>>,
}

struct TauriDispatcher {
    app: AppHandle,
}

impl ActionDispatcher for TauriDispatcher {
    fn trigger_solve(&self) {
        let app = self.app.clone();
        tauri::async_runtime::spawn(async move {
            trigger_capture_and_solve(app).await;
        });
    }

    fn trigger_append(&self) {
        let app = self.app.clone();
        tauri::async_runtime::spawn(async move {
            trigger_append_capture(app).await;
        });
    }

    fn trigger_clear(&self) {
        let app = self.app.clone();
        tauri::async_runtime::spawn(async move {
            perform_clear_session(&app).await;
        });
    }

    fn trigger_toggle(&self) {
        let app = self.app.clone();
        tauri::async_runtime::spawn(async move {
            trigger_toggle_window(&app);
        });
    }
}

async fn capture_with_hidden_overlay(
    app: &AppHandle,
    capture_mode: &str,
    always_on_top: bool,
) -> anyhow::Result<CapturedImage> {
    let main_win = app.get_webview_window("main");
    let was_visible = main_win
        .as_ref()
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false);

    if was_visible {
        if let Some(w) = &main_win {
            let _ = w.hide();
        }
        // Allow compositor to repaint without the overlay before grabbing the screen
        tokio::time::sleep(Duration::from_millis(180)).await;
    }

    let mode = capture_mode.to_string();
    let capture_res = tauri::async_runtime::spawn_blocking(move || capture::capture_screen(&mode))
        .await
        .map_err(|e| anyhow::anyhow!("Capture task panicked: {e}"));

    if let Some(w) = &main_win {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_always_on_top(always_on_top);
        let _ = w.set_focus();
    }

    match capture_res {
        Ok(Ok(img)) => Ok(img),
        Ok(Err(e)) => Err(e),
        Err(e) => Err(e),
    }
}

async fn run_solve_pipeline(app: AppHandle, screenshots: Vec<CapturedImage>, cfg: AppConfig) {
    let state = app.state::<AppState>();
    let req_id = state.request_counter.fetch_add(1, Ordering::SeqCst) + 1;

    // Abort any previous in-flight generation
    {
        let mut guard = state.active_task.lock().await;
        if let Some(handle) = guard.take() {
            handle.abort();
        }
    }

    let _ = app.emit(
        "solve-status",
        SolveStatusPayload {
            state: "streaming".to_string(),
            screenshots: screenshots.clone(),
            language: cfg.language.clone(),
            error: None,
        },
    );

    let counter = state.request_counter.clone();
    let app_for_task = app.clone();
    let handle = tauri::async_runtime::spawn(async move {
        let app_for_delta = app_for_task.clone();
        let mut seq: u64 = 0;
        let res = llm::stream_solve(&cfg, &screenshots, req_id, &counter, move |delta| {
            seq += 1;
            let _ = app_for_delta.emit(
                "solve-chunk",
                SolveChunkPayload {
                    request_id: req_id,
                    seq,
                    delta,
                },
            );
        })
        .await;

        if counter.load(Ordering::SeqCst) != req_id {
            return;
        }

        let state = app_for_task.state::<AppState>();
        state.last_solved.store(true, Ordering::SeqCst);

        match res {
            Ok(()) => {
                let _ = app_for_task.emit(
                    "solve-status",
                    SolveStatusPayload {
                        state: "done".to_string(),
                        screenshots,
                        language: cfg.language,
                        error: None,
                    },
                );
            }
            Err(err) => {
                let _ = app_for_task.emit(
                    "solve-status",
                    SolveStatusPayload {
                        state: "error".to_string(),
                        screenshots,
                        language: cfg.language,
                        error: Some(format!("{err:#}")),
                    },
                );
            }
        }
    });

    let mut guard = state.active_task.lock().await;
    *guard = Some(handle);
}

pub async fn trigger_capture_and_solve(app: AppHandle) {
    let state = app.state::<AppState>();
    let cfg = state.config.read().await.clone();

    if state.last_solved.swap(false, Ordering::SeqCst) {
        state.screenshots.write().await.clear();
    }

    let _ = app.emit(
        "solve-status",
        SolveStatusPayload {
            state: "capturing".to_string(),
            screenshots: state.screenshots.read().await.clone(),
            language: cfg.language.clone(),
            error: None,
        },
    );

    match capture_with_hidden_overlay(&app, &cfg.capture_mode, cfg.always_on_top).await {
        Ok(img) => {
            let mut shots = state.screenshots.write().await;
            shots.push(img);
            let snapshot = shots.clone();
            drop(shots);
            run_solve_pipeline(app, snapshot, cfg).await;
        }
        Err(err) => {
            let shots = state.screenshots.read().await.clone();
            let _ = app.emit(
                "solve-status",
                SolveStatusPayload {
                    state: "error".to_string(),
                    screenshots: shots,
                    language: cfg.language,
                    error: Some(format!("截屏失败：{err:#}")),
                },
            );
        }
    }
}

pub async fn trigger_append_capture(app: AppHandle) {
    let state = app.state::<AppState>();
    let cfg = state.config.read().await.clone();

    if state.last_solved.swap(false, Ordering::SeqCst) {
        state.screenshots.write().await.clear();
    }

    match capture_with_hidden_overlay(&app, &cfg.capture_mode, cfg.always_on_top).await {
        Ok(img) => {
            let mut shots = state.screenshots.write().await;
            shots.push(img);
            let snapshot = shots.clone();
            drop(shots);
            let _ = app.emit(
                "queue-updated",
                QueueUpdatedPayload {
                    screenshots: snapshot,
                },
            );
        }
        Err(err) => {
            let shots = state.screenshots.read().await.clone();
            let _ = app.emit(
                "solve-status",
                SolveStatusPayload {
                    state: "error".to_string(),
                    screenshots: shots,
                    language: cfg.language,
                    error: Some(format!("追加截屏失败：{err:#}")),
                },
            );
        }
    }
}

pub async fn perform_clear_session(app: &AppHandle) {
    let state = app.state::<AppState>();
    state.request_counter.fetch_add(1, Ordering::SeqCst);
    {
        let mut guard = state.active_task.lock().await;
        if let Some(handle) = guard.take() {
            handle.abort();
        }
    }
    state.screenshots.write().await.clear();
    state.last_solved.store(false, Ordering::SeqCst);
    let lang = state.config.read().await.language.clone();
    let _ = app.emit(
        "solve-status",
        SolveStatusPayload {
            state: "idle".to_string(),
            screenshots: Vec::new(),
            language: lang,
            error: None,
        },
    );
}

pub fn trigger_toggle_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let visible = win.is_visible().unwrap_or(false);
        if visible {
            let _ = win.hide();
        } else {
            let always_on_top = app
                .state::<AppState>()
                .config
                .try_read()
                .map(|c| c.always_on_top)
                .unwrap_or(true);
            let _ = win.show();
            let _ = win.unminimize();
            let _ = win.set_always_on_top(always_on_top);
            let _ = win.set_focus();
        }
    }
}

pub async fn apply_global_shortcuts(app: &AppHandle, cfg: &AppConfig) {
    let state = app.state::<AppState>();
    let mut registered = Vec::new();
    let mut warnings = Vec::new();

    if let Err(e) = app.global_shortcut().unregister_all() {
        warnings.push(format!("注销旧快捷键失败: {e}"));
    }

    let session = detect_session_type();
    if session == "wayland" {
        warnings.push(format!(
            "当前为 Wayland 会话，桌面安全策略会拦截后台全局快捷键；请在系统快捷键设置绑定 curl http://127.0.0.1:{}/solve",
            cfg.http_port
        ));
    }

    let bindings = [
        ("全屏解题", cfg.hotkey_solve.trim(), "solve"),
        ("追加截屏", cfg.hotkey_append.trim(), "append"),
        ("显示/隐藏", cfg.hotkey_toggle.trim(), "toggle"),
    ];

    for (label, shortcut_str, action) in bindings {
        if shortcut_str.is_empty() {
            continue;
        }
        let action_owned = action.to_string();
        let res = app.global_shortcut().on_shortcut(
            shortcut_str,
            move |app_handle, _shortcut, event| {
                if event.state() != ShortcutState::Pressed {
                    return;
                }
                let app_clone = app_handle.clone();
                match action_owned.as_str() {
                    "solve" => {
                        tauri::async_runtime::spawn(async move {
                            trigger_capture_and_solve(app_clone).await;
                        });
                    }
                    "append" => {
                        tauri::async_runtime::spawn(async move {
                            trigger_append_capture(app_clone).await;
                        });
                    }
                    "toggle" => {
                        trigger_toggle_window(&app_clone);
                    }
                    _ => {}
                }
            },
        );

        match res {
            Ok(()) => registered.push(format!("{label}: {shortcut_str}")),
            Err(e) => warnings.push(format!("快捷键 {shortcut_str} ({label}) 注册失败: {e}")),
        }
    }

    *state.registered_hotkeys.write().await = registered;
    *state.hotkey_warnings.write().await = warnings;
}

#[tauri::command]
async fn get_config(state: tauri::State<'_, AppState>) -> Result<AppConfig, String> {
    Ok(state.config.read().await.clone())
}

#[tauri::command]
async fn save_config_cmd(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    mut config: AppConfig,
) -> Result<SessionInfo, String> {
    config.window_opacity = config.clamped_opacity();
    save_config(&config).map_err(|e| format!("{e:#}"))?;
    {
        let mut guard = state.config.write().await;
        *guard = config.clone();
    }
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.set_always_on_top(config.always_on_top);
    }
    apply_global_shortcuts(&app, &config).await;
    get_session_info(state).await
}

#[tauri::command]
async fn set_always_on_top(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    enabled: bool,
) -> Result<(), String> {
    let mut cfg = state.config.read().await.clone();
    cfg.always_on_top = enabled;
    save_config(&cfg).map_err(|e| format!("{e:#}"))?;
    *state.config.write().await = cfg;
    if let Some(win) = app.get_webview_window("main") {
        win.set_always_on_top(enabled)
            .map_err(|e| format!("设置置顶失败: {e}"))?;
    }
    Ok(())
}

#[tauri::command]
async fn set_window_opacity(
    state: tauri::State<'_, AppState>,
    opacity: f32,
) -> Result<f32, String> {
    let mut cfg = state.config.read().await.clone();
    cfg.window_opacity = opacity;
    let clamped = cfg.clamped_opacity();
    cfg.window_opacity = clamped;
    save_config(&cfg).map_err(|e| format!("{e:#}"))?;
    *state.config.write().await = cfg;
    Ok(clamped)
}

#[tauri::command]
async fn get_session_info(state: tauri::State<'_, AppState>) -> Result<SessionInfo, String> {
    let cfg = state.config.read().await;
    let session_type = detect_session_type();
    let registered = state.registered_hotkeys.read().await.clone();
    let warnings = state.hotkey_warnings.read().await.clone();
    let has_env = !std::env::var("OPENAI_API_KEY")
        .unwrap_or_default()
        .trim()
        .is_empty();

    Ok(SessionInfo {
        os: std::env::consts::OS.to_string(),
        global_shortcut_supported: session_type != "wayland" && !registered.is_empty(),
        session_type,
        desktop: detect_desktop_env(),
        registered_hotkeys: registered,
        hotkey_warnings: warnings,
        http_port: cfg.http_port,
        config_path: config_file_path().to_string_lossy().to_string(),
        has_env_api_key: has_env,
    })
}

#[tauri::command]
async fn capture_and_solve(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn(async move {
        trigger_capture_and_solve(app).await;
    });
    Ok(())
}

#[tauri::command]
async fn append_capture(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn(async move {
        trigger_append_capture(app).await;
    });
    Ok(())
}

#[tauri::command]
async fn regenerate_with_language(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    language: String,
) -> Result<(), String> {
    let mut cfg = state.config.read().await.clone();
    cfg.language = language;
    save_config(&cfg).map_err(|e| format!("{e:#}"))?;
    *state.config.write().await = cfg.clone();

    let shots = state.screenshots.read().await.clone();
    if shots.is_empty() {
        return Ok(());
    }

    tauri::async_runtime::spawn(async move {
        run_solve_pipeline(app, shots, cfg).await;
    });
    Ok(())
}

#[tauri::command]
async fn stop_generation(app: AppHandle, state: tauri::State<'_, AppState>) -> Result<(), String> {
    state.request_counter.fetch_add(1, Ordering::SeqCst);
    {
        let mut guard = state.active_task.lock().await;
        if let Some(handle) = guard.take() {
            handle.abort();
        }
    }
    let shots = state.screenshots.read().await.clone();
    let lang = state.config.read().await.language.clone();
    state.last_solved.store(!shots.is_empty(), Ordering::SeqCst);
    let _ = app.emit(
        "solve-status",
        SolveStatusPayload {
            state: "done".to_string(),
            screenshots: shots,
            language: lang,
            error: None,
        },
    );
    Ok(())
}

#[tauri::command]
async fn clear_session(app: AppHandle) -> Result<(), String> {
    perform_clear_session(&app).await;
    Ok(())
}

#[tauri::command]
async fn test_api_connection(config: AppConfig) -> Result<String, String> {
    llm::test_connection(&config)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn hide_window(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.hide();
    }
    Ok(())
}

#[tauri::command]
async fn set_window_height(app: AppHandle, height: f64) -> Result<(), String> {
    let Some(win) = app.get_webview_window("main") else {
        return Ok(());
    };
    let scale = win.scale_factor().unwrap_or(1.0).max(0.5);
    let cur_w = win
        .inner_size()
        .map(|s| (s.width as f64 / scale).max(440.0))
        .unwrap_or(520.0);
    let max_h = win
        .current_monitor()
        .ok()
        .flatten()
        .map(|m| ((m.size().height as f64 / scale) * 0.80).min(820.0))
        .unwrap_or(760.0)
        .max(240.0);
    let target_h = height.clamp(150.0, max_h);
    win.set_size(tauri::Size::Logical(tauri::LogicalSize::new(cur_w, target_h)))
        .map_err(|e| format!("调整窗口高度失败: {e}"))?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let initial_config = load_config();
    let shared_config = Arc::new(RwLock::new(initial_config.clone()));

    let app_state = AppState {
        config: shared_config.clone(),
        screenshots: Arc::new(RwLock::new(Vec::new())),
        last_solved: Arc::new(AtomicBool::new(false)),
        request_counter: Arc::new(AtomicU64::new(0)),
        active_task: Arc::new(Mutex::new(None)),
        registered_hotkeys: Arc::new(RwLock::new(Vec::new())),
        hotkey_warnings: Arc::new(RwLock::new(Vec::new())),
    };

    tauri::Builder::default()
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .manage(app_state)
        .invoke_handler(tauri::generate_handler![
            get_config,
            save_config_cmd,
            get_session_info,
            capture_and_solve,
            append_capture,
            regenerate_with_language,
            stop_generation,
            clear_session,
            test_api_connection,
            hide_window,
            set_always_on_top,
            set_window_opacity,
            set_window_height
        ])
        .setup(move |app| {
            let handle = app.handle().clone();
            let cfg_for_shortcuts = initial_config.clone();
            let port = initial_config.http_port;

            if let Some(win) = app.get_webview_window("main") {
                let _ = win.set_always_on_top(initial_config.always_on_top);
            }

            spawn_http_server(HttpState {
                dispatcher: Arc::new(TauriDispatcher {
                    app: handle.clone(),
                }),
                config: shared_config.clone(),
                port,
            });

            tauri::async_runtime::spawn(async move {
                apply_global_shortcuts(&handle, &cfg_for_shortcuts).await;
            });

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running ScreenSolver application");
}
