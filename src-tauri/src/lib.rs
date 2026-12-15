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
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, WebviewWindow};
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
    /// "content" (answer markdown) or "reasoning" (model thinking, shown collapsed).
    kind: &'static str,
    delta: String,
}

#[derive(Debug, Clone, Serialize)]
struct ClickThroughPayload {
    enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
struct QueueUpdatedPayload {
    screenshots: Vec<CapturedImage>,
}

pub struct AppState {
    pub config: Arc<RwLock<AppConfig>>,
    pub screenshots: Arc<RwLock<Vec<CapturedImage>>>,
    pub last_solved: Arc<AtomicBool>,
    /// Set while the overlay is hidden for a screen grab; a second trigger in that window would
    /// re-show the overlay mid-capture (and get it into the screenshot), so it is ignored.
    pub capturing: Arc<AtomicBool>,
    pub request_counter: Arc<AtomicU64>,
    pub active_task: Arc<Mutex<Option<JoinHandle<()>>>>,
    pub registered_hotkeys: Arc<RwLock<Vec<String>>>,
    pub hotkey_warnings: Arc<RwLock<Vec<String>>>,
    /// Where the user last left the overlay. Some window managers re-place a window when it is
    /// mapped again after hide(), so every show puts it back here explicitly.
    pub last_position: std::sync::Mutex<Option<PhysicalPosition<i32>>>,
    /// Serializes `refresh_transparency` so two overlapping 1px resize nudges cannot leave the
    /// window permanently 1px taller.
    pub repaint_lock: Mutex<()>,
}

/// Hides the overlay, remembering its current position for the next `show_overlay`.
fn hide_overlay(app: &AppHandle, win: &WebviewWindow) {
    // inner_position, not outer_position: on Linux the outer rect includes the WM frame offset
    // while set_position places the client area, so saving the outer rect made the overlay
    // creep upwards by the frame height on every capture / toggle.
    if let Ok(pos) = win.inner_position() {
        if let Ok(mut slot) = app.state::<AppState>().last_position.lock() {
            *slot = Some(pos);
        }
    }
    let _ = win.hide();
}

/// Shows the overlay at the position it had when it was hidden (or wherever the user dragged it).
fn show_overlay(app: &AppHandle, win: &WebviewWindow, always_on_top: bool, click_through: bool) {
    let saved = app
        .state::<AppState>()
        .last_position
        .lock()
        .ok()
        .and_then(|slot| *slot);
    let _ = win.show();
    let _ = win.unminimize();
    if let Some(pos) = saved {
        let _ = win.set_position(pos);
    }
    let _ = win.set_always_on_top(always_on_top);
    // Re-applied on every show: the X11 input shape is not guaranteed to survive unmap/map.
    let _ = win.set_ignore_cursor_events(click_through);
    if !click_through {
        let _ = win.set_focus();
    }
}

/// Turns mouse click-through on/off, persists it and tells the UI.
async fn set_click_through_state(app: &AppHandle, enabled: bool) -> Result<(), String> {
    let state = app.state::<AppState>();
    {
        let mut cfg = state.config.write().await;
        cfg.click_through = enabled;
        save_config(&cfg).map_err(|e| format!("{e:#}"))?;
    }
    if let Some(win) = app.get_webview_window("main") {
        win.set_ignore_cursor_events(enabled)
            .map_err(|e| format!("设置鼠标穿透失败: {e}"))?;
    }
    let _ = app.emit("click-through-changed", ClickThroughPayload { enabled });
    Ok(())
}

pub async fn toggle_click_through(app: &AppHandle) {
    let current = app.state::<AppState>().config.read().await.click_through;
    if let Err(e) = set_click_through_state(app, !current).await {
        eprintln!("[ScreenSolver] {e}");
    }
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

    fn trigger_click_through(&self) {
        let app = self.app.clone();
        tauri::async_runtime::spawn(async move {
            toggle_click_through(&app).await;
        });
    }
}

/// Clears `AppState::capturing` when dropped, so every exit path (incl. errors) releases it.
struct CaptureGuard(Arc<AtomicBool>);

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn try_begin_capture(state: &AppState) -> Option<CaptureGuard> {
    if state.capturing.swap(true, Ordering::SeqCst) {
        None
    } else {
        Some(CaptureGuard(state.capturing.clone()))
    }
}

/// Invalidates the in-flight request (its stream loop checks the counter) and aborts its task.
async fn cancel_active_generation(state: &AppState) {
    state.request_counter.fetch_add(1, Ordering::SeqCst);
    if let Some(handle) = state.active_task.lock().await.take() {
        handle.abort();
    }
}

fn wayland_hint(cfg: &AppConfig) -> String {
    format!(
        "curl -s \"http://127.0.0.1:{}/solve?token={}\"",
        cfg.http_port, cfg.http_token
    )
}

async fn capture_with_hidden_overlay(
    app: &AppHandle,
    cfg: &AppConfig,
) -> anyhow::Result<CapturedImage> {
    let main_win = app.get_webview_window("main");
    let was_visible = main_win
        .as_ref()
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false);

    if was_visible {
        if let Some(w) = &main_win {
            hide_overlay(app, w);
        }
        // Allow compositor to repaint without the overlay before grabbing the screen
        tokio::time::sleep(Duration::from_millis(180)).await;
    }

    let mode = cfg.capture_mode.clone();
    let capture_res = tauri::async_runtime::spawn_blocking(move || capture::capture_screen(&mode))
        .await
        .map_err(|e| anyhow::anyhow!("Capture task panicked: {e}"));

    if let Some(w) = &main_win {
        show_overlay(app, w, cfg.always_on_top, cfg.click_through);
    }

    match capture_res {
        Ok(Ok(img)) => Ok(img),
        Ok(Err(e)) => Err(e),
        Err(e) => Err(e),
    }
}

async fn run_solve_pipeline(app: AppHandle, screenshots: Vec<CapturedImage>, cfg: AppConfig) {
    let state = app.state::<AppState>();
    // Hold the task slot for the whole abort -> spawn -> store sequence. Releasing it in between
    // let two concurrent solves both see an empty slot, and one task's handle was then
    // overwritten without ever being aborted.
    let mut task_slot = state.active_task.lock().await;
    let req_id = state.request_counter.fetch_add(1, Ordering::SeqCst) + 1;
    if let Some(handle) = task_slot.take() {
        handle.abort();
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
        let res = llm::stream_solve(&cfg, &screenshots, req_id, &counter, move |kind, delta| {
            seq += 1;
            let _ = app_for_delta.emit(
                "solve-chunk",
                SolveChunkPayload {
                    request_id: req_id,
                    seq,
                    kind: kind.as_str(),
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

    *task_slot = Some(handle);
}

pub async fn trigger_capture_and_solve(app: AppHandle) {
    let state = app.state::<AppState>();
    let Some(capture_guard) = try_begin_capture(&state) else {
        return;
    };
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

    let captured = capture_with_hidden_overlay(&app, &cfg).await;
    drop(capture_guard);

    match captured {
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
    let Some(capture_guard) = try_begin_capture(&state) else {
        return;
    };
    let cfg = state.config.read().await.clone();

    if state.last_solved.swap(false, Ordering::SeqCst) {
        state.screenshots.write().await.clear();
    }

    let captured = capture_with_hidden_overlay(&app, &cfg).await;
    drop(capture_guard);

    match captured {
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
    cancel_active_generation(&state).await;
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
            hide_overlay(app, &win);
        } else {
            let (always_on_top, click_through) = app
                .state::<AppState>()
                .config
                .try_read()
                .map(|c| (c.always_on_top, c.click_through))
                .unwrap_or((true, false));
            show_overlay(app, &win, always_on_top, click_through);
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
            "当前为 Wayland 会话，桌面安全策略会拦截后台全局快捷键；请在系统快捷键设置绑定 {}",
            wayland_hint(cfg)
        ));
    }

    let bindings = [
        ("全屏解题", cfg.hotkey_solve.trim(), "solve"),
        ("追加截屏", cfg.hotkey_append.trim(), "append"),
        ("显示/隐藏", cfg.hotkey_toggle.trim(), "toggle"),
        ("鼠标穿透", cfg.hotkey_click_through.trim(), "click_through"),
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
                    "click_through" => {
                        tauri::async_runtime::spawn(async move {
                            toggle_click_through(&app_clone).await;
                        });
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
    config.ensure_http_token();
    save_config(&config).map_err(|e| format!("{e:#}"))?;
    {
        let mut guard = state.config.write().await;
        *guard = config.clone();
    }
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.set_always_on_top(config.always_on_top);
        let _ = win.set_ignore_cursor_events(config.click_through);
    }
    let _ = app.emit(
        "click-through-changed",
        ClickThroughPayload {
            enabled: config.click_through,
        },
    );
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
async fn set_click_through(app: AppHandle, enabled: bool) -> Result<(), String> {
    set_click_through_state(&app, enabled).await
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
    cancel_active_generation(&state).await;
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
        hide_overlay(&app, &win);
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

/// Forces the transparent overlay surface to be repainted from scratch.
///
/// WebKitGTK paints a transparent window without clearing the previous frame, so lowering the
/// background alpha (e.g. dragging the opacity slider down) leaves the old, more opaque pixels on
/// screen until the next resize. Nudging the height by 1px and back makes GTK reallocate the
/// surface. Other platforms repaint correctly, so this is a no-op there.
#[tauri::command]
async fn refresh_transparency(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        let _guard = state.repaint_lock.lock().await;
        let Some(win) = app.get_webview_window("main") else {
            return Ok(());
        };
        let size = win.inner_size().map_err(|e| format!("读取窗口尺寸失败: {e}"))?;
        let nudged = tauri::PhysicalSize::new(size.width, size.height + 1);
        let _ = win.set_size(tauri::Size::Physical(nudged));
        tokio::time::sleep(Duration::from_millis(30)).await;
        let _ = win.set_size(tauri::Size::Physical(size));
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (&app, &state);
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut initial_config = load_config();
    if initial_config.ensure_http_token() {
        if let Err(e) = save_config(&initial_config) {
            eprintln!("[ScreenSolver] Failed to persist generated HTTP token: {e:#}");
        }
    }
    let shared_config = Arc::new(RwLock::new(initial_config.clone()));

    let app_state = AppState {
        config: shared_config.clone(),
        screenshots: Arc::new(RwLock::new(Vec::new())),
        last_solved: Arc::new(AtomicBool::new(false)),
        capturing: Arc::new(AtomicBool::new(false)),
        request_counter: Arc::new(AtomicU64::new(0)),
        active_task: Arc::new(Mutex::new(None)),
        registered_hotkeys: Arc::new(RwLock::new(Vec::new())),
        hotkey_warnings: Arc::new(RwLock::new(Vec::new())),
        last_position: std::sync::Mutex::new(None),
        repaint_lock: Mutex::new(()),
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
            set_click_through,
            set_window_opacity,
            set_window_height,
            refresh_transparency
        ])
        .setup(move |app| {
            let handle = app.handle().clone();
            let cfg_for_shortcuts = initial_config.clone();
            let port = initial_config.http_port;

            if let Some(win) = app.get_webview_window("main") {
                let _ = win.set_always_on_top(initial_config.always_on_top);
                let _ = win.set_ignore_cursor_events(initial_config.click_through);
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
