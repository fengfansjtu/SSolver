pub mod agy;
mod auto_height;
pub mod capture;
mod cli_process;
mod cli_prompt;
pub mod cli_providers;
pub mod config;
pub mod focus;
pub mod http_api;
mod i18n;
pub mod llm;
pub mod updates;

use auto_height::AutoHeight;
use capture::{CapturedImage, ShotPreview};
use cli_process::CliTimeouts;
use config::{
    config_file_path, detect_desktop_env, detect_session_type, load_config, save_config, AppConfig,
    LoadedConfig, SessionInfo,
};
use http_api::{bind_local, spawn_http_server, ActionDispatcher, BindError, HttpState};
use i18n::tr;
use llm::ConversationTurn;
use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::async_runtime::JoinHandle;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewWindow, WindowEvent,
};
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

#[derive(Debug, Clone, Serialize)]
struct HeightModePayload {
    /// True while the window keeps the height the user gave it.
    manual: bool,
}

/// Snapshot of the current question's screenshots and conversation turns. `version` grows with
/// every change, so the UI can drop a snapshot that arrives after a newer one.
#[derive(Debug, Clone, Serialize)]
struct ShotsPayload {
    version: u64,
    solved: Vec<ShotPreview>,
    /// Completed turns prior to the active turn.
    history: Vec<ConversationTurn>,
    /// User prompt of the active (latest) turn, if any.
    active_user_text: Option<String>,
}

/// Accumulates streamed chunks for the active request so follow-ups and stop-then-follow-up have
/// the complete (or partial) assistant text without needing a round-trip from the frontend.
#[derive(Default)]
pub struct StreamBuffer {
    pub request_id: u64,
    pub answer: String,
    pub reasoning: String,
}

/// Screenshots and conversation turns of the current question sit behind one lock, so
/// clear / solve / append / text follow-up each check and update them atomically.
#[derive(Default)]
pub struct ShotQueues {
    /// Screenshots belonging to the current question. A fresh solve (`Alt+Shift+S`) replaces
    /// this list; an append (`Alt+Shift+A`) pushes the next screenshot onto it and re-solves;
    /// text follow-ups, "regenerate", and language switching keep these as context.
    pub solved: Vec<CapturedImage>,
    /// Ordered conversation turns for the current question (`turns[0]` is the initial question,
    /// subsequent entries are follow-ups).
    pub turns: Vec<ConversationTurn>,
    pub active_turn_req_id: Option<u64>,
    pub version: u64,
}

impl ShotQueues {
    /// Applies the captured screenshots (one per monitor) to the current question: replaces when `append` is false
    /// (new question) or appends when `append` is true (follow-up screenshot), resetting the
    /// turn list to a fresh single-turn solve and returning the full screenshot list. An append
    /// keeps the text of a question that was typed in: the screenshot only adds to it.
    fn apply_capture(
        &mut self,
        shots: Vec<CapturedImage>,
        append: bool,
        req_id: u64,
    ) -> Vec<CapturedImage> {
        let user_text = if append {
            self.solved.extend(shots);
            self.turns.first().and_then(|t| t.user_text.clone())
        } else {
            self.solved = shots;
            None
        };
        self.turns = vec![ConversationTurn {
            user_text,
            answer: String::new(),
            reasoning: String::new(),
        }];
        self.active_turn_req_id = Some(req_id);
        self.solved.clone()
    }

    /// Saves streamed text into the active turn if it still matches `req_id`.
    fn commit_active_stream(&mut self, req_id: u64, answer: &str, reasoning: &str) {
        if self.active_turn_req_id != Some(req_id) {
            return;
        }
        if let Some(last) = self.turns.last_mut() {
            last.answer = answer.to_string();
            last.reasoning = reasoning.to_string();
        }
    }

    /// Starts either a fresh text question (`follow_up = false`) or a follow-up turn on top of
    /// existing screenshots and prior turns (`follow_up = true`).
    fn apply_text_prompt(
        &mut self,
        text: String,
        follow_up: bool,
        req_id: u64,
    ) -> (Vec<CapturedImage>, Vec<ConversationTurn>, String) {
        if !follow_up || (self.solved.is_empty() && self.turns.is_empty()) {
            self.solved.clear();
            self.turns.clear();
        }
        let prior_turns = self.turns.clone();
        self.turns.push(ConversationTurn {
            user_text: Some(text.clone()),
            answer: String::new(),
            reasoning: String::new(),
        });
        self.active_turn_req_id = Some(req_id);
        (self.solved.clone(), prior_turns, text)
    }

    /// Re-runs the latest turn (screenshot or text/follow-up), keeping any earlier turns intact.
    fn prepare_regenerate(
        &mut self,
        req_id: u64,
    ) -> Option<(Vec<CapturedImage>, Vec<ConversationTurn>, Option<String>)> {
        if self.solved.is_empty() && self.turns.is_empty() {
            return None;
        }
        if self.turns.is_empty() {
            self.turns.push(ConversationTurn {
                user_text: None,
                answer: String::new(),
                reasoning: String::new(),
            });
        }
        let last_idx = self.turns.len() - 1;
        let user_text = {
            let last = &mut self.turns[last_idx];
            last.answer.clear();
            last.reasoning.clear();
            last.user_text.clone()
        };
        let prior_turns = self.turns[..last_idx].to_vec();
        self.active_turn_req_id = Some(req_id);
        Some((self.solved.clone(), prior_turns, user_text))
    }

    fn clear(&mut self) {
        self.solved.clear();
        self.turns.clear();
        self.active_turn_req_id = None;
    }

    /// Records a change and emits the new snapshot. Called with the lock held, so snapshots go
    /// out in version order.
    fn publish(&mut self, app: &AppHandle) {
        self.version += 1;
        let split = self.turns.len().saturating_sub(1);
        let history = self.turns[..split].to_vec();
        let active_user_text = self.turns.last().and_then(|t| t.user_text.clone());
        let _ = app.emit(
            "shots-updated",
            ShotsPayload {
                version: self.version,
                solved: self.solved.iter().map(CapturedImage::preview).collect(),
                history,
                active_user_text,
            },
        );
    }
}

fn flush_stream_buffer_into_shots(buf: &std::sync::Mutex<StreamBuffer>, q: &mut ShotQueues) {
    if let Ok(b) = buf.lock() {
        if b.request_id != 0 {
            q.commit_active_stream(b.request_id, &b.answer, &b.reasoning);
        }
    }
}

pub struct AppState {
    pub config: Arc<RwLock<AppConfig>>,
    pub shots: Mutex<ShotQueues>,
    pub stream_buffer: Arc<std::sync::Mutex<StreamBuffer>>,
    /// Set while the overlay is hidden for a screen grab; a second trigger in that window would
    /// re-show the overlay mid-capture (and get it into the screenshot), so it is ignored.
    pub capturing: Arc<AtomicBool>,
    pub request_counter: Arc<AtomicU64>,
    pub active_task: Arc<Mutex<Option<JoinHandle<()>>>>,
    /// Set once the app is shutting down.
    pub quitting: AtomicBool,
    pub registered_hotkeys: Arc<RwLock<Vec<String>>>,
    pub hotkey_warnings: Arc<RwLock<Vec<String>>>,
    /// Where the user last left the overlay. Some window managers re-place a window when it is
    /// mapped again after hide(), so every show puts it back here explicitly.
    pub last_position: std::sync::Mutex<Option<PhysicalPosition<i32>>>,
    /// Counts how often the overlay was shown, so that what one show left for later does not
    /// interfere with the next one.
    pub show_counter: AtomicU64,
    /// Startup problem with the config file (unreadable / partly invalid), shown in the UI.
    pub config_warning: std::sync::Mutex<Option<String>>,
    /// False while an unreadable config file must not be overwritten by implicit saves.
    pub config_persist: AtomicBool,
    /// Port the local HTTP API listens on; None if it could not be opened, see `http_warning`.
    pub http_port: Option<u16>,
    /// Set when the local HTTP API could not be started, shown in the UI.
    pub http_warning: Option<BindError>,
    pub auto_height: std::sync::Mutex<AutoHeight>,
    /// True when Windows `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` succeeded on the overlay.
    pub capture_excluded: Arc<AtomicBool>,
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
        write_config(&next)?;
    }
    *guard = next.clone();
    Ok(next)
}

/// Saves what the user entered in the settings. That is their decision, so it is written even if
/// the original file could not be read at startup. Normal saving resumes only once this worked:
/// until then the file still is the one that must not be overwritten by accident.
async fn replace_config(state: &AppState, config: &AppConfig) -> Result<(), String> {
    let mut guard = state.config.write().await;
    write_config(config)?;
    state.config_persist.store(true, Ordering::SeqCst);
    *guard = config.clone();
    Ok(())
}

fn write_config(config: &AppConfig) -> Result<(), String> {
    save_config(config)
        .map_err(|e| tr!("保存配置失败：{e:#}", "Could not save the settings: {e:#}"))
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

/// Whether the user can see the overlay. A minimized window (Win+D) still counts as visible for
/// the system.
fn is_on_screen(win: &WebviewWindow) -> bool {
    win.is_visible().unwrap_or(false) && !win.is_minimized().unwrap_or(false)
}

/// Remembers where the overlay is for the next `show_overlay`. Only to be called while it is on
/// screen: Windows reports a position far outside for a minimized window.
fn remember_position(app: &AppHandle, win: &WebviewWindow) {
    // inner_position, not outer_position: on Linux the outer rect includes the WM frame offset
    // while set_position places the client area, so saving the outer rect made the overlay
    // creep upwards by the frame height on every capture / toggle.
    if let (Ok(pos), Ok(mut slot)) = (
        win.inner_position(),
        app.state::<AppState>().last_position.lock(),
    ) {
        *slot = Some(pos);
    }
}

fn hide_overlay(app: &AppHandle, win: &WebviewWindow) {
    if is_on_screen(win) {
        remember_position(app, win);
    }
    let _ = win.hide();
}

/// A monitor or window: position and size in physical pixels.
type Area = (PhysicalPosition<i32>, PhysicalSize<u32>);

/// Where to put the overlay so that it can be reached: where it was, unless hardly anything of its
/// title bar is on a monitor there, e.g. because that monitor was unplugged. It is then moved to
/// the closest place at which it is on one completely.
fn reachable_position((pos, size): Area, monitors: &[Area]) -> PhysicalPosition<i32> {
    /// What has to be visible to grab the overlay: a part of its title bar this wide and high.
    const GRIP: (i64, i64) = (80, 20);
    let (x, y) = (i64::from(pos.x), i64::from(pos.y));
    let (width, height) = (i64::from(size.width), i64::from(size.height));
    let bounds = |(at, size): &Area| {
        let (left, top) = (i64::from(at.x), i64::from(at.y));
        let (right, bottom) = (left + i64::from(size.width), top + i64::from(size.height));
        (left, top, right, bottom)
    };

    let reachable = monitors.iter().map(bounds).any(|(l, t, r, b)| {
        let visible_width = r.min(x + width) - l.max(x);
        visible_width >= GRIP.0.min(width) && y >= t && y + GRIP.1 <= b
    });
    if reachable {
        return pos;
    }
    monitors
        .iter()
        .map(bounds)
        .map(|(l, t, r, b)| (x.min(r - width).max(l), y.min(b - height).max(t)))
        .min_by_key(|(nx, ny)| (nx - x).pow(2) + (ny - y).pow(2))
        .map_or(pos, |(nx, ny)| PhysicalPosition::new(nx as i32, ny as i32))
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
        let win_clone = win.clone();
        let _ = win.run_on_main_thread(move || {
            if let Ok(hwnd) = win_clone.hwnd() {
                use windows_sys::Win32::Foundation::HWND;
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    GetWindowLongW, SetLayeredWindowAttributes, SetWindowLongW, GWL_EXSTYLE,
                    LWA_ALPHA, WS_EX_LAYERED,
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
        });
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    let _ = (win, alpha);
}

/// Applies or clears Windows `WDA_EXCLUDEFROMCAPTURE` on the overlay window and records whether
/// capture exclusion is active in `AppState::capture_excluded`.
fn apply_capture_exclusion(app: &AppHandle, win: &WebviewWindow, enabled: bool) {
    #[cfg(target_os = "windows")]
    {
        let flag = app.state::<AppState>().capture_excluded.clone();
        let win_clone = win.clone();
        let _ = win.run_on_main_thread(move || {
            let mut active = false;
            if let Ok(hwnd) = win_clone.hwnd() {
                use windows_sys::Win32::Foundation::HWND;
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
                };
                let affinity = if enabled {
                    WDA_EXCLUDEFROMCAPTURE
                } else {
                    WDA_NONE
                };
                let ok = unsafe { SetWindowDisplayAffinity(hwnd.0 as HWND, affinity) != 0 };
                active = enabled && ok;
                if enabled && !ok {
                    eprintln!("[SSolver] SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE) failed; falling back to hide-on-capture");
                }
            }
            flag.store(active, Ordering::SeqCst);
        });
    }
    #[cfg(not(target_os = "windows"))]
    let _ = (app, win, enabled);
}

/// Shows the overlay at the position it had when it was hidden (or wherever the user dragged it).
fn show_overlay(app: &AppHandle, win: &WebviewWindow, cfg: &AppConfig, mode: ShowMode) {
    let click_through = cfg.click_through;
    let state = app.state::<AppState>();
    let this_show = state.show_counter.fetch_add(1, Ordering::SeqCst) + 1;
    let saved = state.last_position.lock().ok().and_then(|slot| *slot);
    // Non-focusable while it is mapped passively: X11 window managers (GNOME/Mutter) then neither
    // focus it nor flag it "ready"/demanding attention, and on Windows the window gets
    // WS_EX_NOACTIVATE so showing it does not activate it. An explicit show may come before a
    // passive one has made the window focusable again.
    let _ = win.set_focusable(mode == ShowMode::Activate);
    let _ = win.show();
    let minimized = win.is_minimized().unwrap_or(false);
    // On GTK, deiconify is also what lets an explicit show actually take focus; a passive show
    // only needs it when the window really was minimized.
    if mode == ShowMode::Activate || minimized {
        let _ = win.unminimize();
    }
    // A minimized window goes back to its place by itself, and may have been moved since it was
    // last hidden.
    if let Some(pos) = saved.filter(|_| !minimized) {
        let monitors: Vec<Area> = win
            .available_monitors()
            .unwrap_or_default()
            .iter()
            .map(|m| (*m.position(), *m.size()))
            .collect();
        let size = win.inner_size().unwrap_or_default();
        let _ = win.set_position(reachable_position((pos, size), &monitors));
    }
    let _ = win.set_always_on_top(cfg.always_on_top);
    let _ = win.set_skip_taskbar(true);
    // Re-applied on every show on X11 (input shape may not survive unmap/map). On Windows,
    // tao's set_ignore_cursor_events(false) strips WS_EX_LAYERED and resets LWA_ALPHA, so
    // only re-apply when click_through is enabled.
    #[cfg(target_os = "windows")]
    if click_through {
        let _ = win.set_ignore_cursor_events(true);
    }
    #[cfg(not(target_os = "windows"))]
    let _ = win.set_ignore_cursor_events(click_through);
    apply_native_window_opacity(win, cfg.clamped_opacity());
    match mode {
        ShowMode::Activate => {
            if !click_through {
                let _ = win.set_focus();
            }
        }
        ShowMode::Passive => {
            let app = app.clone();
            let win = win.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(PASSIVE_SHOW_NOFOCUS).await;
                let state = app.state::<AppState>();
                if state.show_counter.load(Ordering::SeqCst) != this_show {
                    return; // Shown again since: that show takes care of it.
                }
                let _ = win.set_focusable(true);
                // Changing focusability on Windows makes tao recompute WS_EX_* styles; re-apply
                // native layered opacity afterwards so WS_EX_LAYERED is never dropped.
                let current_opacity = state.config.read().await.clamped_opacity();
                apply_native_window_opacity(&win, current_opacity);
            });
        }
    }
}

/// Turns mouse click-through on/off, persists it and tells the UI.
async fn set_click_through_state(app: &AppHandle, enabled: bool) -> Result<(), String> {
    let state = app.state::<AppState>();
    let cfg = update_config(&state, |c| c.click_through = enabled).await?;
    if let Some(win) = app.get_webview_window("main") {
        win.set_ignore_cursor_events(enabled).map_err(|e| {
            tr!(
                "设置鼠标穿透失败: {e}",
                "Could not change click-through: {e}"
            )
        })?;
        apply_native_window_opacity(&win, cfg.clamped_opacity());
    }
    let _ = app.emit("click-through-changed", ClickThroughPayload { enabled });
    Ok(())
}

pub async fn toggle_click_through(app: &AppHandle) {
    let current = app.state::<AppState>().config.read().await.click_through;
    if let Err(e) = set_click_through_state(app, !current).await {
        eprintln!("[SSolver] {e}");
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

/// What a re-run of the latest turn sends: screenshots, earlier turns, and the turn's own text.
type TurnPlan = (Vec<CapturedImage>, Vec<ConversationTurn>, Option<String>);

/// Session changes take the session lock first and only then a new request id, so ids are handed
/// out in the same order as the changes they belong to. Without that, a regenerate / follow-up
/// that got its id just before a clear could still take the lock after it, revive the cleared
/// session, and leave the clear's "idle" event looking stale to the UI.
async fn begin_regenerate_locked<'a>(
    shots_mutex: &'a Mutex<ShotQueues>,
    request_counter: &AtomicU64,
    active_task: &Mutex<Option<JoinHandle<()>>>,
) -> Option<(tokio::sync::MutexGuard<'a, ShotQueues>, u64, TurnPlan)> {
    let mut q = shots_mutex.lock().await;
    if q.solved.is_empty() && q.turns.is_empty() {
        return None; // nothing to re-run: leave the current request alone
    }
    let req_id = begin_request_parts(request_counter, active_task).await;
    let plan = q.prepare_regenerate(req_id)?;
    Some((q, req_id, plan))
}

/// See `begin_regenerate_locked`: clears the session and supersedes every earlier request while
/// holding the session lock.
async fn clear_session_locked<'a>(
    shots_mutex: &'a Mutex<ShotQueues>,
    request_counter: &AtomicU64,
    active_task: &Mutex<Option<JoinHandle<()>>>,
) -> (tokio::sync::MutexGuard<'a, ShotQueues>, u64) {
    let mut q = shots_mutex.lock().await;
    let req_id = begin_request_parts(request_counter, active_task).await;
    q.clear();
    (q, req_id)
}

fn is_current_request(state: &AppState, id: u64) -> bool {
    state.request_counter.load(Ordering::SeqCst) == id
}

fn port_change_warning(listening: Option<u16>, configured: u16) -> Option<String> {
    let current = listening.filter(|port| *port != configured)?;
    Some(tr!(
        "HTTP 端口已改为 {configured}，重启 SSolver 后生效；在此之前接口仍在端口 {current}",
        "The HTTP port was changed to {configured}. Restart SSolver to use it; until then the API stays on port {current}"
    ))
}

/// Meant for a system shortcut, which has to go on working after a restart: hence the configured
/// port, even while the API still listens on another one.
fn wayland_hint(cfg: &AppConfig) -> String {
    format!(
        "curl -s \"http://127.0.0.1:{}/solve?token={}\"",
        cfg.http_port, cfg.http_token
    )
}

async fn capture_with_hidden_overlay(
    app: &AppHandle,
    cfg: &AppConfig,
) -> anyhow::Result<Vec<CapturedImage>> {
    let main_win = app.get_webview_window("main");
    let excluded = cfg.exclude_from_capture
        && app
            .state::<AppState>()
            .capture_excluded
            .load(Ordering::SeqCst);
    let was_visible = main_win.as_ref().is_some_and(is_on_screen);
    let should_hide = was_visible && !excluded;
    let foreground = if !was_visible || should_hide {
        Some(focus::ForegroundGuard::capture())
    } else {
        None
    };

    if should_hide {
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

    if !was_visible || should_hide {
        if let Some(w) = &main_win {
            show_overlay(app, w, cfg, ShowMode::Passive);
            #[cfg(target_os = "windows")]
            let overlay_hwnd = w.hwnd().map(|h| h.0 as isize).unwrap_or(0);
            #[cfg(not(target_os = "windows"))]
            let overlay_hwnd = 0;
            if let Some(fg) = foreground {
                fg.restore(overlay_hwnd);
            }
        }
    }

    capture_res?
}

async fn run_solve_pipeline(
    app: AppHandle,
    screenshots: Vec<CapturedImage>,
    prior_turns: Vec<ConversationTurn>,
    user_text: Option<String>,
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

    if let Ok(mut buf) = state.stream_buffer.lock() {
        *buf = StreamBuffer {
            request_id: req_id,
            answer: String::new(),
            reasoning: String::new(),
        };
    }

    emit_status(&app, req_id, "streaming", &cfg.language, None);

    let counter = state.request_counter.clone();
    let buf_for_task = state.stream_buffer.clone();
    let app_for_task = app.clone();
    let handle = tauri::async_runtime::spawn(async move {
        let app_for_delta = app_for_task.clone();
        let buf_for_delta = buf_for_task.clone();
        let mut seq: u64 = 0;
        let emit_delta = move |kind: llm::DeltaKind, delta: String| {
            if let Ok(mut buf) = buf_for_delta.lock() {
                if buf.request_id == req_id {
                    match kind {
                        llm::DeltaKind::Content => buf.answer.push_str(&delta),
                        llm::DeltaKind::Reasoning => buf.reasoning.push_str(&delta),
                    }
                }
            }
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
        let timeouts = CliTimeouts::from_config(&cfg);
        let res = match cfg.provider.as_str() {
            "agy_cli" => {
                agy::stream_solve_agy(
                    &cfg,
                    &screenshots,
                    &prior_turns,
                    user_text.as_deref(),
                    req_id,
                    &counter,
                    timeouts,
                    emit_delta,
                )
                .await
            }
            "claude_cli" => {
                cli_providers::stream_solve_claude(
                    &cfg,
                    &screenshots,
                    &prior_turns,
                    user_text.as_deref(),
                    req_id,
                    &counter,
                    timeouts,
                    emit_delta,
                )
                .await
            }
            "codex_cli" => {
                cli_providers::stream_solve_codex(
                    &cfg,
                    &screenshots,
                    &prior_turns,
                    user_text.as_deref(),
                    req_id,
                    &counter,
                    timeouts,
                    emit_delta,
                )
                .await
            }
            _ => {
                llm::stream_solve(
                    &cfg,
                    &screenshots,
                    &prior_turns,
                    user_text.as_deref(),
                    req_id,
                    &counter,
                    emit_delta,
                )
                .await
            }
        };

        if counter.load(Ordering::SeqCst) != req_id {
            return;
        }
        {
            let task_state = app_for_task.state::<AppState>();
            let mut q = task_state.shots.lock().await;
            flush_stream_buffer_into_shots(&buf_for_task, &mut q);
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

async fn capture_and_dispatch(app: AppHandle, append: bool) {
    let state = app.state::<AppState>();
    let Some(capture_guard) = try_begin_capture(&state) else {
        return;
    };
    let cfg = state.config.read().await.clone();

    // A new request starts now: any previous answer (possibly still streaming) is cancelled
    // before the screen is grabbed, and nothing it emits afterwards reaches the UI.
    let req_id = begin_request(&state).await;
    emit_status(&app, req_id, "capturing", &cfg.language, None);

    let captured = capture_with_hidden_overlay(&app, &cfg).await;

    let captured = match captured {
        Ok(shots) => shots,
        Err(err) => {
            drop(capture_guard);
            if is_current_request(&state, req_id) {
                let message = if append {
                    tr!(
                        "追加截屏失败：{err:#}",
                        "Could not add a screenshot: {err:#}"
                    )
                } else {
                    tr!("截屏失败：{err:#}", "Could not capture the screen: {err:#}")
                };
                emit_status(&app, req_id, "error", &cfg.language, Some(message));
            }
            return;
        }
    };

    let (shots, user_text) = {
        let mut q = state.shots.lock().await;
        if !is_current_request(&state, req_id) {
            return; // cleared or superseded while the screen was being captured
        }
        let shots = q.apply_capture(captured, append, req_id);
        q.publish(&app);
        (shots, q.turns.last().and_then(|t| t.user_text.clone()))
    };
    drop(capture_guard);
    run_solve_pipeline(app, shots, Vec::new(), user_text, cfg, req_id).await;
}

pub async fn trigger_capture_and_solve(app: AppHandle) {
    capture_and_dispatch(app, false).await;
}

pub async fn trigger_append_capture(app: AppHandle) {
    capture_and_dispatch(app, true).await;
}

pub async fn perform_clear_session(app: &AppHandle) {
    let state = app.state::<AppState>();
    let req_id = {
        let (mut q, req_id) =
            clear_session_locked(&state.shots, &state.request_counter, &state.active_task).await;
        if let Ok(mut buf) = state.stream_buffer.lock() {
            *buf = StreamBuffer::default();
        }
        q.publish(app);
        req_id
    };
    let lang = state.config.read().await.language.clone();
    emit_status(app, req_id, "idle", &lang, None);
}

pub fn trigger_toggle_window(app: &AppHandle) {
    let Some(win) = app.get_webview_window("main") else {
        return;
    };
    if is_on_screen(&win) {
        hide_overlay(app, &win);
    } else {
        activate_overlay(app);
    }
}

/// Brings the overlay up because the user asked for it. Not during a screen grab: the overlay
/// would end up in the screenshot, and it comes back by itself right afterwards.
fn activate_overlay(app: &AppHandle) {
    let state = app.state::<AppState>();
    let Some(win) = app.get_webview_window("main") else {
        return;
    };
    if state.capturing.load(Ordering::SeqCst) {
        return;
    }
    if is_on_screen(&win) {
        // Showing it puts it back where it was hidden, which is not where it is now.
        remember_position(app, &win);
    }
    let cfg = state.config.try_read().map(|cfg| cfg.clone());
    if let Ok(cfg) = cfg {
        show_overlay(app, &win, &cfg, ShowMode::Activate);
        return;
    }
    // The settings are just being changed. This can be the main thread, so wait for them elsewhere.
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let cfg = app.state::<AppState>().config.read().await.clone();
        show_overlay(&app, &win, &cfg, ShowMode::Activate);
    });
}

pub async fn apply_global_shortcuts(app: &AppHandle, cfg: &AppConfig) {
    let state = app.state::<AppState>();
    let mut registered = Vec::new();
    let mut warnings = Vec::new();

    if let Err(e) = app.global_shortcut().unregister_all() {
        warnings.push(tr!(
            "注销旧快捷键失败: {e}",
            "Could not release the previous hotkeys: {e}"
        ));
    }

    let session = detect_session_type();
    if session == "wayland" {
        warnings.push(tr!(
            "当前为 Wayland 会话，桌面安全策略会拦截后台全局快捷键；请在系统快捷键设置绑定 {}",
            "This is a Wayland session, which does not let background programs use global hotkeys. In the shortcut settings of your system, bind a key to {}",
            wayland_hint(cfg)
        ));
    }

    let bindings = [
        (tr!("全屏解题", "solve"), cfg.hotkey_solve.trim(), "solve"),
        (
            tr!("追加截屏", "add a screenshot"),
            cfg.hotkey_append.trim(),
            "append",
        ),
        (
            tr!("显示/隐藏", "show / hide"),
            cfg.hotkey_toggle.trim(),
            "toggle",
        ),
        (
            tr!("鼠标穿透", "click-through"),
            cfg.hotkey_click_through.trim(),
            "click_through",
        ),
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
            Ok(()) => registered.push(action.to_string()),
            Err(e) => warnings.push(tr!(
                "快捷键 {shortcut_str} ({label}) 注册失败: {e}",
                "Could not register the hotkey {shortcut_str} ({label}): {e}"
            )),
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
    config.ensure_http_port();
    replace_config(&state, &config).await?;
    if let Ok(mut w) = state.config_warning.lock() {
        *w = None;
    }
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.set_always_on_top(config.always_on_top);
        let _ = win.set_ignore_cursor_events(config.click_through);
        apply_native_window_opacity(&win, config.clamped_opacity());
        apply_capture_exclusion(&app, &win, config.exclude_from_capture);
    }
    let _ = app.emit(
        "click-through-changed",
        ClickThroughPayload {
            enabled: config.click_through,
        },
    );
    i18n::set_current(config.ui_lang());
    if let Some(menu) = app.try_state::<TrayMenu>() {
        menu.translate();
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
    let cfg = update_config(&state, |c| c.always_on_top = enabled).await?;
    if let Some(win) = app.get_webview_window("main") {
        win.set_always_on_top(enabled)
            .map_err(|e| tr!("设置置顶失败: {e}", "Could not change always-on-top: {e}"))?;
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
    let mut warnings = state.hotkey_warnings.read().await.clone();
    warnings.extend(state.http_warning.as_ref().map(ToString::to_string));
    warnings.extend(port_change_warning(state.http_port, cfg.http_port));
    let has_env = !std::env::var("OPENAI_API_KEY")
        .unwrap_or_default()
        .trim()
        .is_empty();

    let agy_resolved_path =
        agy::resolve_agy_binary(&cfg.agy_cli_path).map(|p| p.to_string_lossy().to_string());
    let agy_available = agy_resolved_path.is_some();
    let claude_resolved_path = cli_process::resolve_cli_binary(&cfg.claude_cli_path, "claude")
        .map(|p| p.to_string_lossy().to_string());
    let claude_available = claude_resolved_path.is_some();
    let codex_resolved_path = cli_process::resolve_cli_binary(&cfg.codex_cli_path, "codex")
        .map(|p| p.to_string_lossy().to_string());
    let codex_available = codex_resolved_path.is_some();

    Ok(SessionInfo {
        os: std::env::consts::OS.to_string(),
        global_shortcut_supported: session_type != "wayland" && !registered.is_empty(),
        session_type,
        desktop: detect_desktop_env(),
        registered_hotkeys: registered,
        hotkey_warnings: warnings,
        http_port: state.http_port,
        config_path: config_file_path().to_string_lossy().to_string(),
        has_env_api_key: has_env,
        config_warning: state.config_warning.lock().ok().and_then(|w| w.clone()),
        agy_available,
        agy_resolved_path,
        claude_available,
        claude_resolved_path,
        codex_available,
        codex_resolved_path,
        ui_language: cfg.ui_lang().code().to_string(),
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

    let prepared = {
        let locked =
            begin_regenerate_locked(&state.shots, &state.request_counter, &state.active_task).await;
        locked.map(|(mut q, req_id, plan)| {
            q.publish(&app);
            (req_id, plan)
        })
    };
    let Some((req_id, (shots, prior_turns, user_text))) = prepared else {
        return Ok(());
    };

    tauri::async_runtime::spawn(async move {
        run_solve_pipeline(app, shots, prior_turns, user_text, cfg, req_id).await;
    });
    Ok(())
}

#[tauri::command]
async fn submit_text_prompt(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    text: String,
    follow_up: bool,
) -> Result<(), String> {
    let trimmed = text.trim().to_string();
    if trimmed.is_empty() {
        return Err(tr!("请输入题目或追问内容", "Enter a problem or a question"));
    }
    let cfg = state.config.read().await.clone();

    // Lock first, then take the id (see `begin_regenerate_locked`).
    let (req_id, (shots, prior_turns, prompt)) = {
        let mut q = state.shots.lock().await;
        let req_id = begin_request(&state).await;
        flush_stream_buffer_into_shots(&state.stream_buffer, &mut q);
        let res = q.apply_text_prompt(trimmed, follow_up, req_id);
        q.publish(&app);
        (req_id, res)
    };

    tauri::async_runtime::spawn(async move {
        run_solve_pipeline(app, shots, prior_turns, Some(prompt), cfg, req_id).await;
    });
    Ok(())
}

#[tauri::command]
async fn stop_generation(app: AppHandle, state: tauri::State<'_, AppState>) -> Result<(), String> {
    // Lock shots first so lock order matches `clear_session_locked` / `begin_regenerate_locked`.
    let req_id = {
        let mut q = state.shots.lock().await;
        let req_id = begin_request(&state).await;
        flush_stream_buffer_into_shots(&state.stream_buffer, &mut q);
        req_id
    };
    let lang = state.config.read().await.language.clone();
    emit_status(&app, req_id, "done", &lang, None);
    Ok(())
}

/// Stops the running request and waits until it is gone: that is what kills a running CLI and
/// removes its temporary screenshots, and ending the program first would leave both behind.
async fn end_active_request(state: &AppState) {
    state.request_counter.fetch_add(1, Ordering::SeqCst);
    let running = state.active_task.lock().await.take();
    if let Some(task) = running {
        task.abort();
        let _ = tokio::time::timeout(Duration::from_secs(1), task).await;
    }
}

fn quit_application(app: &AppHandle) {
    // A second request would find no task to wait for and exit while the first is cleaning up.
    if app
        .state::<AppState>()
        .quitting
        .swap(true, Ordering::SeqCst)
    {
        return;
    }
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.hide();
    }
    let app_clone = app.clone();
    tauri::async_runtime::spawn(async move {
        end_active_request(&app_clone.state::<AppState>()).await;
        let _ = app_clone.global_shortcut().unregister_all();
        app_clone.exit(0);
    });
}

#[tauri::command]
async fn quit_app(app: AppHandle) -> Result<(), String> {
    quit_application(&app);
    Ok(())
}

#[tauri::command]
async fn check_for_update(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<Option<updates::UpdateInfo>, String> {
    let proxy = state.config.read().await.active_proxy().to_string();
    updates::check(&app, &proxy)
        .await
        .map_err(|e| format!("{e:#}"))
}

/// Only returns if the update failed: otherwise the new version takes over.
#[tauri::command]
async fn install_update(app: AppHandle, state: tauri::State<'_, AppState>) -> Result<(), String> {
    let proxy = state.config.read().await.active_proxy().to_string();
    let (update, package) = updates::download(&app, &proxy)
        .await
        .map_err(|e| format!("{e:#}"))?;
    let is_solving =
        (state.active_task.lock().await.as_ref()).is_some_and(|task| !task.inner().is_finished());
    end_active_request(&state).await;
    if is_solving {
        // Keeps what there is of the answer, in case the installation fails.
        stop_generation(app.clone(), state).await?;
    }
    updates::install(update, package)
        .await
        .map_err(|e| format!("{e:#}"))?;
    app.request_restart();
    Ok(())
}

/// The entries of the tray menu, kept to change their language.
struct TrayMenu(Vec<MenuItem<tauri::Wry>>);

const TRAY_ACTIONS: [&str; 5] = ["toggle", "solve", "append", "click_through", "quit"];

fn tray_label(action: &str) -> &'static str {
    let lang = i18n::current();
    match action {
        "toggle" => lang.pick("显示 / 隐藏浮窗", "Show / hide the overlay"),
        "solve" => lang.pick("全屏解题", "Solve the screen"),
        "append" => lang.pick("追加后续截图", "Add a screenshot"),
        "click_through" => lang.pick("切换鼠标穿透", "Turn click-through on / off"),
        _ => lang.pick("彻底退出 SSolver", "Quit SSolver"),
    }
}

impl TrayMenu {
    fn translate(&self) {
        for (item, action) in self.0.iter().zip(TRAY_ACTIONS) {
            if let Err(e) = item.set_text(tray_label(action)) {
                eprintln!("[SSolver] Failed to translate the tray menu: {e}");
            }
        }
    }
}

fn setup_tray(app: &tauri::App) -> tauri::Result<()> {
    let menu = Menu::new(app)?;
    let mut items = Vec::new();
    for action in TRAY_ACTIONS {
        if action == "quit" {
            menu.append(&PredefinedMenuItem::separator(app)?)?;
        }
        let item = MenuItem::with_id(app, action, tray_label(action), true, None::<&str>)?;
        menu.append(&item)?;
        items.push(item);
    }
    app.manage(TrayMenu(items));

    let mut builder = TrayIconBuilder::with_id("main-tray")
        .menu(&menu)
        .tooltip("SSolver")
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "toggle" => trigger_toggle_window(app),
            "solve" => {
                let app_clone = app.clone();
                tauri::async_runtime::spawn(async move {
                    trigger_capture_and_solve(app_clone).await;
                });
            }
            "append" => {
                let app_clone = app.clone();
                tauri::async_runtime::spawn(async move {
                    trigger_append_capture(app_clone).await;
                });
            }
            "click_through" => {
                let app_clone = app.clone();
                tauri::async_runtime::spawn(async move {
                    toggle_click_through(&app_clone).await;
                });
            }
            "quit" => quit_application(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                trigger_toggle_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    builder.build(app)?;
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
        "claude_cli" => cli_providers::test_claude_connection(&config).await,
        "codex_cli" => cli_providers::test_codex_connection(&config).await,
        _ => llm::test_connection(&config).await,
    };
    res.map_err(|e| format!("{e:#}"))
}

/// Asks a local CLI which models it offers, using the path and proxy as currently entered in the
/// settings (saved or not).
#[tauri::command]
async fn list_cli_models(
    provider: String,
    cli_path: String,
    proxy: String,
) -> Result<Vec<cli_process::CliModelInfo>, String> {
    let res = match provider.as_str() {
        "agy_cli" => agy::list_agy_models(&cli_path, &proxy).await,
        "claude_cli" => cli_providers::list_claude_models(&cli_path, &proxy).await,
        "codex_cli" => cli_providers::list_codex_models(&cli_path, &proxy).await,
        other => {
            return Err(tr!(
                "后端 {other} 不支持获取模型列表",
                "The backend {other} cannot list its models"
            ))
        }
    };
    res.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn switch_provider(
    state: tauri::State<'_, AppState>,
    provider: String,
) -> Result<AppConfig, String> {
    update_config(&state, |c| {
        c.provider = match provider.as_str() {
            "agy_cli" | "claude_cli" | "codex_cli" => provider,
            _ => "openai".to_string(),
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

/// Fits the window height to the content, unless the user has resized the window by hand.
#[tauri::command]
async fn set_window_height(app: AppHandle, height: f64) -> Result<(), String> {
    let Some(win) = app.get_webview_window("main") else {
        return Ok(());
    };
    let scale = win.scale_factor().unwrap_or(1.0).max(0.5);
    let (cur_w, cur_h) = win
        .inner_size()
        .map(|s| ((s.width as f64 / scale).max(440.0), s.height as f64 / scale))
        .unwrap_or((520.0, 260.0));
    let max_h = win
        .current_monitor()
        .ok()
        .flatten()
        .map(|m| ((m.size().height as f64 / scale) * 0.80).min(820.0))
        .unwrap_or(760.0)
        .max(240.0);
    let target_h = height.clamp(150.0, max_h);
    let allowed = app
        .state::<AppState>()
        .auto_height
        .lock()
        .is_ok_and(|mut auto| auto.begin_resize(cur_h, target_h));
    if !allowed {
        return Ok(()); // the user has set a height of their own
    }
    win.set_size(tauri::Size::Logical(tauri::LogicalSize::new(
        cur_w, target_h,
    )))
    .map_err(|e| {
        tr!(
            "调整窗口高度失败: {e}",
            "Could not change the height of the window: {e}"
        )
    })?;
    Ok(())
}

fn emit_height_mode(app: &AppHandle, manual: bool) {
    let _ = app.emit("height-mode-changed", HeightModePayload { manual });
}

/// Lets the window follow its content again after the user had resized it.
#[tauri::command]
async fn resume_auto_height(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    if let Ok(mut auto) = state.auto_height.lock() {
        auto.resume();
    }
    emit_height_mode(&app, false);
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let LoadedConfig {
        config: mut initial_config,
        warning: config_warning,
        persist: config_persist,
    } = load_config();
    i18n::set_current(initial_config.ui_lang());
    if config_warning.is_some() {
        eprintln!(
            "[SSolver] {}",
            config_warning.as_deref().unwrap_or_default()
        );
    }
    initial_config.ensure_http_port();
    if initial_config.ensure_http_token() && config_persist {
        if let Err(e) = save_config(&initial_config) {
            eprintln!("[SSolver] Failed to persist generated HTTP token: {e:#}");
        }
    }
    let shared_config = Arc::new(RwLock::new(initial_config.clone()));
    let (http_listener, http_warning) = match bind_local(initial_config.http_port) {
        Ok(listener) => (Some(listener), None),
        Err(warning) => (None, Some(warning)),
    };

    let app_state = AppState {
        config: shared_config.clone(),
        shots: Mutex::new(ShotQueues::default()),
        stream_buffer: Arc::new(std::sync::Mutex::new(StreamBuffer::default())),
        capturing: Arc::new(AtomicBool::new(false)),
        request_counter: Arc::new(AtomicU64::new(0)),
        active_task: Arc::new(Mutex::new(None)),
        quitting: AtomicBool::new(false),
        registered_hotkeys: Arc::new(RwLock::new(Vec::new())),
        hotkey_warnings: Arc::new(RwLock::new(Vec::new())),
        last_position: std::sync::Mutex::new(None),
        show_counter: AtomicU64::new(0),
        config_warning: std::sync::Mutex::new(config_warning),
        config_persist: AtomicBool::new(config_persist),
        http_port: http_listener.is_some().then_some(initial_config.http_port),
        http_warning,
        auto_height: std::sync::Mutex::new(AutoHeight::default()),
        capture_excluded: Arc::new(AtomicBool::new(false)),
    };

    let mut builder = tauri::Builder::default();
    // Two copies would fight over the hotkeys, the HTTP port and the config file, so a second
    // start only brings up the one that is running. Development builds may run next to it.
    if !cfg!(debug_assertions) {
        // Has to be the first plugin, so that nothing else starts in the second copy.
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            activate_overlay(app);
        }));
    }
    builder
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(app_state)
        .invoke_handler(tauri::generate_handler![
            get_config,
            save_config_cmd,
            get_session_info,
            capture_and_solve,
            append_capture,
            regenerate_with_language,
            submit_text_prompt,
            stop_generation,
            clear_session,
            test_api_connection,
            list_cli_models,
            switch_provider,
            hide_window,
            quit_app,
            set_always_on_top,
            set_click_through,
            preview_window_opacity,
            set_window_opacity,
            set_window_height,
            resume_auto_height,
            check_for_update,
            install_update
        ])
        .setup(move |app| {
            let handle = app.handle().clone();
            let port = initial_config.http_port;

            if let Some(win) = app.get_webview_window("main") {
                let _ = win.set_always_on_top(initial_config.always_on_top);
                let _ = win.set_skip_taskbar(true);
                let _ = win.set_ignore_cursor_events(initial_config.click_through);
                apply_native_window_opacity(&win, initial_config.clamped_opacity());
                apply_capture_exclusion(&handle, &win, initial_config.exclude_from_capture);

                let app_handle = handle.clone();
                let resized_win = win.clone();
                win.on_window_event(move |event| match event {
                    WindowEvent::Resized(size) => {
                        let scale = resized_win.scale_factor().unwrap_or(1.0).max(0.5);
                        let taken_over =
                            app_handle.state::<AppState>().auto_height.lock().is_ok_and(
                                |mut auto| auto.on_resized(f64::from(size.height) / scale),
                            );
                        if taken_over {
                            emit_height_mode(&app_handle, true);
                        }
                    }
                    // Alt+F4 or the window manager. Left alone, closing the last window ends the
                    // process at once, with a running CLI and its screenshots left behind.
                    WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        quit_application(&app_handle);
                    }
                    _ => {}
                });
            }

            if let Err(e) = setup_tray(app) {
                eprintln!("[SSolver] Failed to set up the system tray: {e}");
            }

            if let Some(listener) = http_listener {
                let http_state = HttpState {
                    dispatcher: Arc::new(TauriDispatcher {
                        app: handle.clone(),
                    }),
                    config: shared_config.clone(),
                    port,
                };
                spawn_http_server(http_state, listener);
            } else if let Some(warning) = &app.state::<AppState>().http_warning {
                eprintln!("[SSolver] {warning}");
            }

            // Not in the background: the UI asks once, right after it has loaded, which hotkeys
            // work, and gets no answer before this function has returned.
            tauri::async_runtime::block_on(apply_global_shortcuts(&handle, &initial_config));

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running SSolver application");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_shot(label: &str) -> Vec<CapturedImage> {
        vec![CapturedImage::for_test(label)]
    }

    #[test]
    fn the_overlay_is_moved_only_when_it_cannot_be_reached() {
        let area = |x, y, w, h| (PhysicalPosition::new(x, y), PhysicalSize::new(w, h));
        let left = area(0, 0, 1920, 1080);
        let right = area(1920, 0, 2560, 1440);
        let place = |x, y, monitors: &[Area]| {
            let pos = reachable_position(area(x, y, 520, 700), monitors);
            (pos.x, pos.y)
        };

        // On either monitor, across both, and mostly pushed off the screen on purpose.
        for (x, y) in [
            (100, 50),
            (2400, 300),
            (1700, 80),
            (-400, 200),
            (1000, 1000),
        ] {
            assert_eq!(place(x, y, &[left, right]), (x, y));
        }
        // The right monitor is gone, or was the one to the left of the main one.
        assert_eq!(place(2400, 300, &[left]), (1400, 300));
        assert_eq!(place(2400, 1300, &[left]), (1400, 380));
        assert_eq!(place(-1500, 200, &[left]), (0, 200));
        // Title bar above the screen, or only its last pixels at the edge.
        assert_eq!(place(100, -300, &[left]), (100, 0));
        assert_eq!(place(1900, 100, &[left]), (1400, 100));
        // Position of a minimized window on Windows; a window larger than the monitor.
        assert_eq!(place(-32000, -32000, &[left, right]), (0, 0));
        assert_eq!(place(5000, 5000, &[area(0, 0, 400, 300)]), (0, 0));
        // Nothing known about the monitors.
        assert_eq!(place(2400, 300, &[]), (2400, 300));
    }

    #[test]
    fn a_changed_port_is_announced_until_the_restart() {
        assert_eq!(port_change_warning(Some(18765), 18765), None);
        let msg = port_change_warning(Some(18765), 20000).unwrap();
        assert!(msg.contains("18765") && msg.contains("20000"));
        // Not listening at all is what `http_warning` is about.
        assert_eq!(port_change_warning(None, 20000), None);
    }

    #[test]
    fn fresh_capture_replaces_existing_shots() {
        let mut q = ShotQueues::default();
        let first = q.apply_capture(mock_shot("p1"), false, 1);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].monitor_label, "p1");
        assert_eq!(q.turns.len(), 1);

        let second = q.apply_capture(mock_shot("q2"), false, 2);
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].monitor_label, "q2");
        assert_eq!(q.solved.len(), 1);
        assert_eq!(q.turns.len(), 1);
    }

    #[test]
    fn append_capture_accumulates_follow_up_shots_in_order() {
        let mut q = ShotQueues::default();
        q.apply_capture(mock_shot("s1"), false, 1);
        let after_second = q.apply_capture(mock_shot("s2"), true, 2);
        let after_third = q.apply_capture(mock_shot("s3"), true, 3);

        let labels: Vec<&str> = after_third
            .iter()
            .map(|s| s.monitor_label.as_str())
            .collect();
        assert_eq!(after_second.len(), 2);
        assert_eq!(labels, vec!["s1", "s2", "s3"]);
        assert_eq!(q.solved.len(), 3);
    }

    #[test]
    fn every_monitor_of_a_capture_belongs_to_the_question() {
        let both = || [mock_shot("left"), mock_shot("right")].concat();
        let mut q = ShotQueues::default();
        assert_eq!(q.apply_capture(both(), false, 1).len(), 2);
        let shots = q.apply_capture(both(), true, 2);
        let labels: Vec<&str> = shots.iter().map(|s| s.monitor_label.as_str()).collect();
        assert_eq!(labels, ["left", "right", "left", "right"]);
        assert_eq!(q.apply_capture(both(), false, 3).len(), 2);
    }

    #[test]
    fn append_capture_when_empty_starts_with_single_shot() {
        let mut q = ShotQueues::default();
        let shots = q.apply_capture(mock_shot("first"), true, 1);
        assert_eq!(shots.len(), 1);
        assert_eq!(shots[0].monitor_label, "first");
    }

    #[test]
    fn append_capture_keeps_a_typed_question() {
        let mut q = ShotQueues::default();
        q.apply_text_prompt("两数之和".into(), false, 1);
        q.commit_active_stream(1, "A1", "");
        q.apply_text_prompt("追问".into(), true, 2);

        let shots = q.apply_capture(mock_shot("s1"), true, 3);
        assert_eq!(shots.len(), 1);
        assert_eq!(q.turns.len(), 1);
        assert_eq!(q.turns[0].user_text.as_deref(), Some("两数之和"));
        assert!(q.turns[0].answer.is_empty());

        // A new screenshot question does not inherit it.
        q.apply_capture(mock_shot("s2"), false, 4);
        assert_eq!(q.turns[0].user_text, None);
    }

    #[test]
    fn clear_resets_shots_before_next_append() {
        let mut q = ShotQueues::default();
        q.apply_capture(mock_shot("old"), false, 1);
        q.clear();
        assert!(q.solved.is_empty());
        assert!(q.turns.is_empty());

        let shots = q.apply_capture(mock_shot("new"), true, 2);
        assert_eq!(shots.len(), 1);
        assert_eq!(shots[0].monitor_label, "new");
    }

    #[test]
    fn text_prompt_supports_new_and_screenshot_followup_turns() {
        let mut q = ShotQueues::default();
        q.apply_capture(mock_shot("screen"), false, 1);
        q.commit_active_stream(1, "初步解答", "思考");

        let (shots, prior, prompt) = q.apply_text_prompt("为什么不用双指针？".into(), true, 2);
        assert_eq!(shots.len(), 1);
        assert_eq!(prior.len(), 1);
        assert_eq!(prior[0].answer, "初步解答");
        assert_eq!(prompt, "为什么不用双指针？");
        assert_eq!(q.turns.len(), 2);

        q.commit_active_stream(2, "因为数组无序。", "");
        let (shots2, prior2, prompt2) = q.apply_text_prompt("排序后呢？".into(), true, 3);
        assert_eq!(shots2.len(), 1);
        assert_eq!(prior2.len(), 2);
        assert_eq!(prior2[1].answer, "因为数组无序。");
        assert_eq!(prompt2, "排序后呢？");

        let (fresh_shots, fresh_prior, fresh_prompt) =
            q.apply_text_prompt("新题：反转链表".into(), false, 4);
        assert!(fresh_shots.is_empty());
        assert!(fresh_prior.is_empty());
        assert_eq!(fresh_prompt, "新题：反转链表");
        assert_eq!(q.turns.len(), 1);
    }

    #[test]
    fn prepare_regenerate_preserves_history_and_clears_last_answer() {
        let mut q = ShotQueues::default();
        q.apply_capture(mock_shot("s1"), false, 1);
        q.commit_active_stream(1, "A1", "");
        q.apply_text_prompt("追问1".into(), true, 2);
        q.commit_active_stream(2, "A2", "");

        let (shots, prior, user_text) = q.prepare_regenerate(3).unwrap();
        assert_eq!(shots.len(), 1);
        assert_eq!(prior.len(), 1);
        assert_eq!(prior[0].answer, "A1");
        assert_eq!(user_text.as_deref(), Some("追问1"));
        assert!(q.turns[1].answer.is_empty());
    }

    #[tokio::test]
    async fn clear_prevents_concurrent_regenerate_from_reviving_stale_shots() {
        let mut initial = ShotQueues::default();
        initial.apply_capture(mock_shot("s1"), false, 0);
        let shots = Arc::new(Mutex::new(initial));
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
        let regen_fut = tokio::spawn(async move {
            begin_regenerate_locked(&shots_r, &counter_r, &active_r)
                .await
                .map(|(_q, req_id, _plan)| req_id)
        });
        tokio::task::yield_now().await;
        drop(guard);

        let clear_id = clear_session_locked(&shots_c, &counter_c, &active_c)
            .await
            .1;
        let regen_res = regen_fut.await.unwrap();

        // Either clear finished first (regen sees None), or regen finished first and clear
        // allocated a strictly newer request ID that supersedes regen's ID.
        match regen_res {
            None => assert!(shots.lock().await.solved.is_empty()),
            Some(regen_id) => {
                assert!(clear_id > regen_id);
                assert_eq!(counter.load(Ordering::SeqCst), clear_id);
                assert!(shots.lock().await.solved.is_empty());
            }
        }
    }
}
