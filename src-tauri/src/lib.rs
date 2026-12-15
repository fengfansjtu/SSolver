pub mod agy;
pub mod capture;
pub mod config;
pub mod focus;
pub mod http_api;
pub mod llm;

use capture::CapturedImage;
use config::{
    config_file_path, detect_desktop_env, detect_session_type, load_config, save_config, AppConfig,
    LoadedConfig, SessionInfo,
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

/// Every status carries the request it belongs to. Request ids only grow, so the UI simply drops
/// anything older than the newest id it has seen (late chunks of an aborted/cleared request).
#[derive(Debug, Clone, Serialize)]
struct SolveStatusPayload {
    request_id: u64,
    state: String,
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

/// Snapshot of both screenshot lists. `version` grows with every change, so the UI can drop a
/// snapshot that arrives after a newer one (e.g. a late append racing a clear).
#[derive(Debug, Clone, Serialize)]
struct ShotsPayload {
    version: u64,
    pending: Vec<CapturedImage>,
    solved: Vec<CapturedImage>,
    error: Option<String>,
}

/// Both screenshot lists sit behind one lock, so clear / append / solve each check and change
/// them in a single step: nothing can slip in between "is this still valid?" and the change.
#[derive(Default)]
pub struct ShotQueues {
    /// Added with "append" and not sent to the model yet; the next solve sends them.
    pub pending: Vec<CapturedImage>,
    /// Sent with the most recent solve; "regenerate" and the language switch reuse exactly these.
    /// Kept apart from `pending` so a solve started while another is still streaming never drags
    /// the previous question's screenshots into the new request.
    pub solved: Vec<CapturedImage>,
    pub version: u64,
    /// Bumped by "clear": an append whose capture started before it is discarded.
    pub clear_epoch: u64,
}

impl ShotQueues {
    /// Records a change and emits the new snapshot. Called with the lock held, so snapshots go
    /// out in version order.
    fn publish(&mut self, app: &AppHandle, error: Option<String>) {
        self.version += 1;
        let _ = app.emit(
            "shots-updated",
            ShotsPayload {
                version: self.version,
                pending: self.pending.clone(),
                solved: self.solved.clone(),
                error,
            },
        );
    }
}

pub struct AppState {
    pub config: Arc<RwLock<AppConfig>>,
    pub shots: Mutex<ShotQueues>,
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
    /// Startup problem with the config file (unreadable / partly invalid), shown in the UI.
    pub config_warning: std::sync::Mutex<Option<String>>,
    /// False while an unreadable config file must not be overwritten by implicit saves.
    pub config_persist: AtomicBool,
}

/// The single write path for the config: mutate under the write lock and save before releasing
/// it, so concurrent opacity / always-on-top / language changes cannot overwrite each other.
async fn update_config<F>(state: &AppState, mutate: F) -> Result<AppConfig, String>
where
    F: FnOnce(&mut AppConfig),
{
    let mut guard = state.config.write().await;
    let mut next = guard.clone();
    mutate(&mut next);
    if state.config_persist.load(Ordering::SeqCst) {
        save_config(&next).map_err(|e| format!("保存配置失败：{e:#}"))?;
    }
    *guard = next.clone();
    Ok(next)
}

fn emit_status(
    app: &AppHandle,
    request_id: u64,
    state: &str,
    language: &str,
    error: Option<String>,
) {
    let _ = app.emit(
        "solve-status",
        SolveStatusPayload {
            request_id,
            state: state.to_string(),
            language: language.to_string(),
            error,
        },
    );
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

/// How the overlay should come back when it is shown.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ShowMode {
    /// The user asked to see it (toggle hotkey / HTTP): bring it up and give it keyboard focus.
    Activate,
    /// Re-shown after a capture: appear on top but leave focus where the user was, so the
    /// screenshot does not pull focus away from the page or trigger an attention notification.
    Passive,
}

/// How long the overlay stays non-focusable after a passive show: long enough for the window
/// manager to finish mapping it without activating it, short enough that a deliberate click on
/// the overlay right afterwards still focuses it.
const PASSIVE_SHOW_NOFOCUS: Duration = Duration::from_millis(400);

/// Applies window opacity via the OS compositor (`gtk::WidgetExt::set_opacity` on Linux,
/// `SetLayeredWindowAttributes` on Windows) so the WebView itself stays opaque and never suffers
/// from WebKitGTK transparent-scroll ghosting.
fn apply_native_window_opacity(win: &WebviewWindow, opacity: f32) {
    let alpha = opacity.clamp(0.15, 1.0);
    #[cfg(target_os = "linux")]
    {
        let win_clone = win.clone();
        let _ = win.run_on_main_thread(move || {
            if let Ok(gtk_win) = win_clone.gtk_window() {
                use gtk::prelude::WidgetExt;
                gtk_win.set_opacity(f64::from(alpha));
            }
        });
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(hwnd) = win.hwnd() {
            use windows_sys::Win32::Foundation::HWND;
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                GetWindowLongW, SetLayeredWindowAttributes, SetWindowLongW, GWL_EXSTYLE, LWA_ALPHA,
                WS_EX_LAYERED,
            };
            let raw_hwnd = hwnd.0 as HWND;
            let byte = (alpha * 255.0).round() as u8;
            unsafe {
                let ex = GetWindowLongW(raw_hwnd, GWL_EXSTYLE);
                if (ex & WS_EX_LAYERED as i32) == 0 {
                    SetWindowLongW(raw_hwnd, GWL_EXSTYLE, ex | WS_EX_LAYERED as i32);
                }
                SetLayeredWindowAttributes(raw_hwnd, 0, byte, LWA_ALPHA);
            }
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    let _ = (win, alpha);
}

/// Shows the overlay at the position it had when it was hidden (or wherever the user dragged it).
fn show_overlay(
    app: &AppHandle,
    win: &WebviewWindow,
    always_on_top: bool,
    click_through: bool,
    opacity: f32,
    mode: ShowMode,
) {
    let saved = app
        .state::<AppState>()
        .last_position
        .lock()
        .ok()
        .and_then(|slot| *slot);
    if mode == ShowMode::Passive {
        // Non-focusable while it is mapped: X11 window managers (GNOME/Mutter) then neither focus
        // it nor flag it "ready"/demanding attention, and on Windows the window gets
        // WS_EX_NOACTIVATE so showing it does not activate it.
        let _ = win.set_focusable(false);
    }
    let _ = win.show();
    // On GTK, deiconify is also what lets an explicit show actually take focus; a passive show
    // only needs it when the window really was minimized.
    if mode == ShowMode::Activate || win.is_minimized().unwrap_or(false) {
        let _ = win.unminimize();
    }
    if let Some(pos) = saved {
        let _ = win.set_position(pos);
    }
    let _ = win.set_always_on_top(always_on_top);
    // Re-applied on every show: the X11 input shape is not guaranteed to survive unmap/map.
    let _ = win.set_ignore_cursor_events(click_through);
    apply_native_window_opacity(win, opacity);
    match mode {
        ShowMode::Activate => {
            if !click_through {
                let _ = win.set_focus();
            }
        }
        ShowMode::Passive => {
            let win = win.clone();
            let app_clone = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(PASSIVE_SHOW_NOFOCUS).await;
                let _ = win.set_focusable(true);
                // Changing focusability on Windows makes tao recompute WS_EX_* styles; re-apply
                // native layered opacity afterwards so WS_EX_LAYERED is never dropped.
                let opacity = app_clone
                    .state::<AppState>()
                    .config
                    .read()
                    .await
                    .clamped_opacity();
                apply_native_window_opacity(&win, opacity);
            });
        }
    }
}

/// Turns mouse click-through on/off, persists it and tells the UI.
async fn set_click_through_state(app: &AppHandle, enabled: bool) -> Result<(), String> {
    let state = app.state::<AppState>();
    let cfg = update_config(&state, |c| c.click_through = enabled).await?;
    if let Some(win) = app.get_webview_window("main") {
        win.set_ignore_cursor_events(enabled)
            .map_err(|e| format!("设置鼠标穿透失败: {e}"))?;
        apply_native_window_opacity(&win, cfg.clamped_opacity());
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

/// Starts a new request: every earlier request becomes stale (its stream loop stops and the UI
/// ignores its events) and the in-flight generation task is aborted. Returns the new id.
async fn begin_request_parts(
    request_counter: &AtomicU64,
    active_task: &Mutex<Option<JoinHandle<()>>>,
) -> u64 {
    let id = request_counter.fetch_add(1, Ordering::SeqCst) + 1;
    if let Some(handle) = active_task.lock().await.take() {
        handle.abort();
    }
    id
}

async fn begin_request(state: &AppState) -> u64 {
    begin_request_parts(&state.request_counter, &state.active_task).await
}

/// Atomically snapshots `solved` shots and allocates a new request ID while holding `shots`,
/// preventing `clear_session` from racing in between reading `solved` and bumping `request_counter`.
async fn begin_regenerate_locked(
    shots_mutex: &Mutex<ShotQueues>,
    request_counter: &AtomicU64,
    active_task: &Mutex<Option<JoinHandle<()>>>,
) -> Option<(Vec<CapturedImage>, u64)> {
    let q = shots_mutex.lock().await;
    if q.solved.is_empty() {
        return None;
    }
    let shots = q.solved.clone();
    let req_id = begin_request_parts(request_counter, active_task).await;
    Some((shots, req_id))
}

async fn clear_session_locked<F>(
    shots_mutex: &Mutex<ShotQueues>,
    request_counter: &AtomicU64,
    active_task: &Mutex<Option<JoinHandle<()>>>,
    on_cleared: F,
) -> u64
where
    F: FnOnce(&mut ShotQueues),
{
    let mut q = shots_mutex.lock().await;
    let req_id = begin_request_parts(request_counter, active_task).await;
    q.clear_epoch += 1;
    q.pending.clear();
    q.solved.clear();
    on_cleared(&mut q);
    req_id
}

fn is_current_request(state: &AppState, id: u64) -> bool {
    state.request_counter.load(Ordering::SeqCst) == id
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
    let foreground = focus::ForegroundGuard::capture();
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
        show_overlay(
            app,
            w,
            cfg.always_on_top,
            cfg.click_through,
            cfg.clamped_opacity(),
            ShowMode::Passive,
        );
        #[cfg(target_os = "windows")]
        let overlay_hwnd = w.hwnd().map(|h| h.0 as isize).unwrap_or(0);
        #[cfg(not(target_os = "windows"))]
        let overlay_hwnd = 0;
        foreground.restore(overlay_hwnd);
    }

    match capture_res {
        Ok(Ok(img)) => Ok(img),
        Ok(Err(e)) => Err(e),
        Err(e) => Err(e),
    }
}

async fn run_solve_pipeline(
    app: AppHandle,
    screenshots: Vec<CapturedImage>,
    cfg: AppConfig,
    req_id: u64,
) {
    let state = app.state::<AppState>();
    // Hold the task slot for the whole check -> abort -> spawn -> store sequence. Releasing it in
    // between let two concurrent solves both see an empty slot, and one task's handle was then
    // overwritten without ever being aborted.
    let mut task_slot = state.active_task.lock().await;
    if !is_current_request(&state, req_id) {
        return; // superseded (cleared / stopped / newer solve) before it could start
    }
    if let Some(handle) = task_slot.take() {
        handle.abort();
    }

    emit_status(&app, req_id, "streaming", &cfg.language, None);

    let counter = state.request_counter.clone();
    let app_for_task = app.clone();
    let handle = tauri::async_runtime::spawn(async move {
        let app_for_delta = app_for_task.clone();
        let mut seq: u64 = 0;
        let emit_delta = move |kind: llm::DeltaKind, delta: String| {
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
        };
        let res = match cfg.provider.as_str() {
            "agy_cli" => {
                agy::stream_solve_agy(&cfg, &screenshots, req_id, &counter, emit_delta).await
            }
            _ => llm::stream_solve(&cfg, &screenshots, req_id, &counter, emit_delta).await,
        };

        if counter.load(Ordering::SeqCst) != req_id {
            return;
        }
        match res {
            Ok(()) => emit_status(&app_for_task, req_id, "done", &cfg.language, None),
            Err(err) => emit_status(
                &app_for_task,
                req_id,
                "error",
                &cfg.language,
                Some(format!("{err:#}")),
            ),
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

    // A new question starts now: the previous answer (possibly still streaming) is cancelled
    // before the screen is grabbed, and nothing it emits afterwards reaches the UI.
    let req_id = begin_request(&state).await;
    emit_status(&app, req_id, "capturing", &cfg.language, None);

    let captured = capture_with_hidden_overlay(&app, &cfg).await;
    drop(capture_guard);

    let img = match captured {
        Ok(img) => img,
        Err(err) => {
            if is_current_request(&state, req_id) {
                emit_status(
                    &app,
                    req_id,
                    "error",
                    &cfg.language,
                    Some(format!("截屏失败：{err:#}")),
                );
            }
            return;
        }
    };

    // This question = the appended pages + this capture; the append queue is consumed.
    let shots = {
        let mut q = state.shots.lock().await;
        if !is_current_request(&state, req_id) {
            return; // cleared or superseded while the screen was being captured
        }
        let mut shots = std::mem::take(&mut q.pending);
        shots.push(img);
        q.solved = shots.clone();
        q.publish(&app, None);
        shots
    };
    run_solve_pipeline(app, shots, cfg, req_id).await;
}

/// Sends the appended screenshots as a new question, without taking another capture.
pub async fn solve_pending_shots(app: AppHandle) {
    let state = app.state::<AppState>();
    let cfg = state.config.read().await.clone();
    let (shots, req_id) = {
        let mut q = state.shots.lock().await;
        if q.pending.is_empty() {
            return;
        }
        let req_id = begin_request(&state).await;
        let shots = std::mem::take(&mut q.pending);
        q.solved = shots.clone();
        q.publish(&app, None);
        (shots, req_id)
    };
    run_solve_pipeline(app, shots, cfg, req_id).await;
}

pub async fn trigger_append_capture(app: AppHandle) {
    let state = app.state::<AppState>();
    let Some(capture_guard) = try_begin_capture(&state) else {
        return;
    };
    let cfg = state.config.read().await.clone();
    let epoch = state.shots.lock().await.clear_epoch;

    let captured = capture_with_hidden_overlay(&app, &cfg).await;
    drop(capture_guard);

    // Checked and changed under the same lock, so a clear cannot slip in between.
    let mut q = state.shots.lock().await;
    if q.clear_epoch != epoch {
        return; // "clear" was pressed while capturing
    }
    // Appending never touches the answer that may still be streaming for the previous question.
    match captured {
        Ok(img) => {
            q.pending.push(img);
            q.publish(&app, None);
        }
        Err(err) => q.publish(&app, Some(format!("追加截屏失败：{err:#}"))),
    }
}

pub async fn perform_clear_session(app: &AppHandle) {
    let state = app.state::<AppState>();
    let req_id = clear_session_locked(
        &state.shots,
        &state.request_counter,
        &state.active_task,
        |q| q.publish(app, None),
    )
    .await;
    let lang = state.config.read().await.language.clone();
    emit_status(app, req_id, "idle", &lang, None);
}

pub fn trigger_toggle_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let visible = win.is_visible().unwrap_or(false);
        if visible {
            hide_overlay(app, &win);
        } else {
            let (always_on_top, click_through, opacity) = app
                .state::<AppState>()
                .config
                .try_read()
                .map(|c| (c.always_on_top, c.click_through, c.clamped_opacity()))
                .unwrap_or((true, false, 0.85));
            show_overlay(
                app,
                &win,
                always_on_top,
                click_through,
                opacity,
                ShowMode::Activate,
            );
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
        let res =
            app.global_shortcut()
                .on_shortcut(shortcut_str, move |app_handle, _shortcut, event| {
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
                });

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
    // An explicit save is the user's decision, so it is written even if the original file could
    // not be read at startup; afterwards normal saving resumes.
    state.config_persist.store(true, Ordering::SeqCst);
    let config = update_config(&state, |c| *c = config).await?;
    if let Ok(mut w) = state.config_warning.lock() {
        *w = None;
    }
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.set_always_on_top(config.always_on_top);
        let _ = win.set_ignore_cursor_events(config.click_through);
        apply_native_window_opacity(&win, config.clamped_opacity());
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
    let cfg = update_config(&state, |c| c.always_on_top = enabled).await?;
    if let Some(win) = app.get_webview_window("main") {
        win.set_always_on_top(enabled)
            .map_err(|e| format!("设置置顶失败: {e}"))?;
        apply_native_window_opacity(&win, cfg.clamped_opacity());
    }
    Ok(())
}

#[tauri::command]
async fn set_click_through(app: AppHandle, enabled: bool) -> Result<(), String> {
    set_click_through_state(&app, enabled).await
}

#[tauri::command]
async fn preview_window_opacity(app: AppHandle, opacity: f32) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("main") {
        apply_native_window_opacity(&win, opacity);
    }
    Ok(())
}

#[tauri::command]
async fn set_window_opacity(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    opacity: f32,
) -> Result<f32, String> {
    let cfg = update_config(&state, |c| {
        c.window_opacity = opacity;
        c.window_opacity = c.clamped_opacity();
    })
    .await?;
    if let Some(win) = app.get_webview_window("main") {
        apply_native_window_opacity(&win, cfg.window_opacity);
    }
    Ok(cfg.window_opacity)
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

    let agy_resolved_path =
        agy::resolve_agy_binary(&cfg.agy_cli_path).map(|p| p.to_string_lossy().to_string());
    let agy_available = agy_resolved_path.is_some();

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
        config_warning: state.config_warning.lock().ok().and_then(|w| w.clone()),
        agy_available,
        agy_resolved_path,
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
    let cfg = update_config(&state, |c| c.language = language).await?;

    let Some((shots, req_id)) =
        begin_regenerate_locked(&state.shots, &state.request_counter, &state.active_task).await
    else {
        return Ok(());
    };

    tauri::async_runtime::spawn(async move {
        run_solve_pipeline(app, shots, cfg, req_id).await;
    });
    Ok(())
}

#[tauri::command]
async fn solve_pending(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn(solve_pending_shots(app));
    Ok(())
}

#[tauri::command]
async fn stop_generation(app: AppHandle, state: tauri::State<'_, AppState>) -> Result<(), String> {
    // A new id marks the stopped stream stale; "done" under that id keeps the partial answer.
    let req_id = begin_request(&state).await;
    let lang = state.config.read().await.language.clone();
    emit_status(&app, req_id, "done", &lang, None);
    Ok(())
}

#[tauri::command]
async fn clear_session(app: AppHandle) -> Result<(), String> {
    perform_clear_session(&app).await;
    Ok(())
}

#[tauri::command]
async fn test_api_connection(config: AppConfig) -> Result<String, String> {
    let res = match config.provider.as_str() {
        "agy_cli" => agy::test_agy_connection(&config).await,
        _ => llm::test_connection(&config).await,
    };
    res.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn list_agy_models(agy_cli_path: Option<String>) -> Result<Vec<agy::AgyModelInfo>, String> {
    let path = agy_cli_path.unwrap_or_else(|| "agy".to_string());
    agy::list_agy_models(&path)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn switch_provider(
    state: tauri::State<'_, AppState>,
    provider: String,
) -> Result<AppConfig, String> {
    update_config(&state, |c| {
        c.provider = if provider == "agy_cli" {
            "agy_cli".to_string()
        } else {
            "openai".to_string()
        };
    })
    .await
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
    win.set_size(tauri::Size::Logical(tauri::LogicalSize::new(
        cur_w, target_h,
    )))
    .map_err(|e| format!("调整窗口高度失败: {e}"))?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let LoadedConfig {
        config: mut initial_config,
        warning: config_warning,
        persist: config_persist,
    } = load_config();
    if config_warning.is_some() {
        eprintln!(
            "[ScreenSolver] {}",
            config_warning.as_deref().unwrap_or_default()
        );
    }
    if initial_config.ensure_http_token() && config_persist {
        if let Err(e) = save_config(&initial_config) {
            eprintln!("[ScreenSolver] Failed to persist generated HTTP token: {e:#}");
        }
    }
    let shared_config = Arc::new(RwLock::new(initial_config.clone()));

    let app_state = AppState {
        config: shared_config.clone(),
        shots: Mutex::new(ShotQueues::default()),
        capturing: Arc::new(AtomicBool::new(false)),
        request_counter: Arc::new(AtomicU64::new(0)),
        active_task: Arc::new(Mutex::new(None)),
        registered_hotkeys: Arc::new(RwLock::new(Vec::new())),
        hotkey_warnings: Arc::new(RwLock::new(Vec::new())),
        last_position: std::sync::Mutex::new(None),
        config_warning: std::sync::Mutex::new(config_warning),
        config_persist: AtomicBool::new(config_persist),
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
            solve_pending,
            stop_generation,
            clear_session,
            test_api_connection,
            list_agy_models,
            switch_provider,
            hide_window,
            set_always_on_top,
            set_click_through,
            preview_window_opacity,
            set_window_opacity,
            set_window_height
        ])
        .setup(move |app| {
            let handle = app.handle().clone();
            let cfg_for_shortcuts = initial_config.clone();
            let port = initial_config.http_port;

            if let Some(win) = app.get_webview_window("main") {
                let _ = win.set_always_on_top(initial_config.always_on_top);
                let _ = win.set_ignore_cursor_events(initial_config.click_through);
                apply_native_window_opacity(&win, initial_config.clamped_opacity());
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

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_shot(label: &str) -> CapturedImage {
        CapturedImage {
            data_url: "data:image/jpeg;base64,SGVsbG8=".to_string(),
            width: 100,
            height: 100,
            monitor_label: label.to_string(),
        }
    }

    #[tokio::test]
    async fn clear_prevents_concurrent_regenerate_from_reviving_stale_shots() {
        let shots = Arc::new(Mutex::new(ShotQueues {
            pending: vec![],
            solved: vec![dummy_shot("s1")],
            version: 1,
            clear_epoch: 0,
        }));
        let counter = Arc::new(AtomicU64::new(0));
        let active: Arc<Mutex<Option<JoinHandle<()>>>> = Arc::new(Mutex::new(None));

        let shots_c = shots.clone();
        let counter_c = counter.clone();
        let active_c = active.clone();

        let shots_r = shots.clone();
        let counter_r = counter.clone();
        let active_r = active.clone();

        // Hold shots lock in clear, spawn regenerate concurrently, then release.
        let guard = shots.lock().await;
        let regen_fut =
            tokio::spawn(
                async move { begin_regenerate_locked(&shots_r, &counter_r, &active_r).await },
            );
        tokio::task::yield_now().await;
        drop(guard);

        let clear_id = clear_session_locked(&shots_c, &counter_c, &active_c, |_| {}).await;
        let regen_res = regen_fut.await.unwrap();

        // Either clear finished first (regen sees None), or regen finished first and clear
        // allocated a strictly newer request ID that supersedes regen's ID.
        match regen_res {
            None => assert!(shots.lock().await.solved.is_empty()),
            Some((_s, regen_id)) => {
                assert!(clear_id > regen_id);
                assert_eq!(counter.load(Ordering::SeqCst), clear_id);
                assert!(shots.lock().await.solved.is_empty());
            }
        }
    }
}
