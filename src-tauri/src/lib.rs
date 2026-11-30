//! Margin Notes: a screen-edge notebook. This is the Tauri port of the
//! Electron main process (`app/main.mjs`): the floating panel and its slide,
//! the screen-edge tabs, the menu-bar icon, ⌘⇧Space, `margin://` links, and
//! every notebook action the renderer calls.
//!
//! The renderer talks to Rust through one `call(channel, args)` command whose
//! channels are the old `ipcMain.handle` names, so `renderer/bridge.mjs` can
//! give the React app the same `window.margin` API it always had.

pub mod features;
pub mod folders;
pub mod links;
pub mod mcp;
pub mod model;
pub mod native;
mod smoke;
pub mod store;
mod updater;
pub mod vault;

use model::{Palette, Settings, State};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};
use store::Store;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, RunEvent, Theme, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_deep_link::DeepLinkExt;
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

const PANEL: &str = "panel";
const PANEL_WIDTH: f64 = 380.0;
const EDGE_WIDTH: f64 = 12.0;
const EDGE_HEIGHT: f64 = 88.0;
const SHORTCUT: &str = "CommandOrControl+Shift+Space";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    Closed,
    Preparing,
    Opening,
    Closing,
    Open,
}

/// The slide in and out (`app/panel-motion.mjs`). The renderer moves the whole
/// panel inside a transparent window that never moves, so motion is clipped at
/// this display's edge. The native shadow returns on arrival.
struct Motion {
    visible: bool,
    phase: Phase,
    id: u64,
    /// The window is ordered in but transparent and click-through (`native::park`).
    parked: bool,
    /// This open activated Margin while preparing, before its slide.
    activated: bool,
}

/// Desktop blur or vibrancy behind the panel (`app/window-material.mjs`).
#[derive(Default)]
struct Material {
    suspended: bool,
    moving: bool,
    key: Option<String>,
    backend: &'static str,
    radius: i32,
}

struct Inner {
    settings: Settings,
    vault_palette: Option<Palette>,
    vault_status: Value,
    revision: Option<u64>,
    stamp: Option<(SystemTime, u64)>,
    panel_ready: bool,
    quitting: bool,
    quit_requested: bool,
    display: Option<(i32, i32)>,
    edge_entered: Option<Instant>,
    last_hide: Instant,
    error_reported: bool,
    pending_link: Option<String>,
    reduced_transparency: bool,
    dark: bool,
    zoom: f64,
    monitors: Vec<MonitorBox>,
    link_menu: Option<(String, String)>,
}

#[derive(Clone, PartialEq, Debug)]
struct MonitorBox {
    /// Logical (point) frame and work area: x, y, width, height.
    frame: (f64, f64, f64, f64),
    work: (f64, f64, f64, f64),
    scale: f64,
}

pub struct Margin {
    store: Arc<Store>,
    inner: Mutex<Inner>,
    motion: Mutex<Motion>,
    material: Mutex<Material>,
    previews: links::Previews,
    flushes: Mutex<HashMap<u64, tokio::sync::oneshot::Sender<bool>>>,
    flush_id: AtomicU64,
    backups: Mutex<HashMap<String, (features::BackupPlan, u64)>>,
    vault_busy: Mutex<()>,
    publish_turn: Mutex<()>,
    edge_turn: Mutex<()>,
}

fn margin(app: &AppHandle) -> tauri::State<'_, Margin> {
    app.state::<Margin>()
}

fn panel(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window(PANEL)
}

pub fn log(app: &AppHandle, file: &str, line: &str) {
    let Ok(dir) = app.path().app_log_dir() else { return };
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(file);
    if std::fs::metadata(&path).map(|m| m.len() > 256 * 1024).unwrap_or(false) {
        let _ = std::fs::rename(&path, dir.join(format!("{file}.1")));
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{} {line}", model::now());
    }
    eprintln!("[margin] {line}");
}

/// A lock that outlives a panic in another holder. Electron caught errors per
/// request; here a panic while holding a lock would otherwise poison it, and
/// every later `lock().unwrap()` would panic too: an app that answers nothing.
pub(crate) trait Locked<T> {
    fn locked(&self) -> MutexGuard<'_, T>;
}

impl<T> Locked<T> for Mutex<T> {
    fn locked(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Say why Margin can't start, as Electron's "Margin could not start" did, then quit.
fn fatal(title: &str, message: &str) -> ! {
    eprintln!("{title}: {message}");
    let _ = std::process::Command::new("/usr/bin/osascript").arg("-e").arg(format!("display alert {} message {}", json!(title), json!(message))).status();
    std::process::exit(1);
}

/// Panics go to ~/Library/Logs/local.margin.notes/margin.log, not only stderr.
fn log_panics() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(home) = std::env::var_os("HOME") {
            let dir = PathBuf::from(home).join("Library/Logs/local.margin.notes");
            let _ = std::fs::create_dir_all(&dir);
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("margin.log")) {
                use std::io::Write;
                let _ = writeln!(f, "{} panic: {info}", model::now());
            }
        }
        previous(info);
    }));
}

fn smoke() -> bool {
    std::env::var_os("MARGIN_SMOKE_TEST").is_some()
}

// ---------- focus ----------

pub fn activate(app: &AppHandle) {
    let _ = app.run_on_main_thread(native::activate);
}
pub fn restore_focus(app: &AppHandle) {
    let _ = app.run_on_main_thread(|| {
        native::restore();
    });
}

// ---------- displays and geometry ----------

fn monitors(app: &AppHandle) -> Vec<MonitorBox> {
    app.available_monitors()
        .unwrap_or_default()
        .iter()
        .map(|m| {
            let s = m.scale_factor();
            let (p, z, wa) = (m.position(), m.size(), m.work_area());
            MonitorBox {
                frame: (p.x as f64 / s, p.y as f64 / s, z.width as f64 / s, z.height as f64 / s),
                work: (wa.position.x as f64 / s, wa.position.y as f64 / s, wa.size.width as f64 / s, wa.size.height as f64 / s),
                scale: s,
            }
        })
        .collect()
}

/// The display under the cursor, in logical coordinates.
fn cursor_monitor(app: &AppHandle) -> Option<(MonitorBox, (f64, f64))> {
    let c = app.cursor_position().ok()?;
    // tao turns NSEvent.mouseLocation (points) into pixels with the PRIMARY
    // display's scale, whichever display the cursor is on; monitor frames are
    // already in points. Undo that one factor, or a mixed-DPI setup misses.
    let primary = app.primary_monitor().ok().flatten().map(|m| m.scale_factor()).unwrap_or(1.0);
    pick_monitor(&monitors(app), (c.x / primary, c.y / primary))
}

/// The display containing a point (logical coordinates), else the first one.
fn pick_monitor(list: &[MonitorBox], (x, y): (f64, f64)) -> Option<(MonitorBox, (f64, f64))> {
    list.iter()
        .find(|m| {
            let (fx, fy, fw, fh) = m.frame;
            x >= fx && x < fx + fw && y >= fy && y < fy + fh
        })
        .or(list.first())
        .map(|m| (m.clone(), (x, y)))
}

fn position(app: &AppHandle, display: Option<(i32, i32)>) {
    let Some(win) = panel(app) else { return };
    let list = monitors(app);
    let chosen = display.and_then(|d| list.iter().find(|m| (m.frame.0 as i32, m.frame.1 as i32) == d).cloned()).or_else(|| cursor_monitor(app).map(|c| c.0)).or_else(|| list.first().cloned());
    let Some(m) = chosen else { return };
    let m_state = margin(app);
    let edge = {
        let mut inner = m_state.inner.locked();
        inner.display = Some((m.frame.0 as i32, m.frame.1 as i32));
        inner.settings.edge.clone()
    };
    let (ax, ay, aw, ah) = m.work;
    let width = PANEL_WIDTH.min(aw);
    let x = if edge == "right" { ax + aw - width - 8.0 } else { ax + 8.0 };
    let _ = win.set_size(LogicalSize::new(width, (ah - 16.0).max(100.0)));
    let _ = win.set_position(LogicalPosition::new(x, ay + 8.0));
}

// ---------- the panel ----------

fn show(app: &AppHandle, display: Option<(i32, i32)>) {
    let m = margin(app);
    if !m.inner.locked().panel_ready {
        return;
    }
    let display = display.or_else(|| cursor_monitor(app).map(|c| (c.0.frame.0 as i32, c.0.frame.1 as i32)));
    if margin(app).motion.locked().phase == Phase::Closed {
        position(app, display);
    }
    for (label, w) in app.webview_windows() {
        if label.starts_with("edge-") {
            let _ = w.hide();
        }
    }
    request_motion(app, true);
}

fn hide(app: &AppHandle) {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        flush_editor(&handle).await;
    });
    margin(app).inner.locked().last_hide = Instant::now();
    request_motion(app, false);
}

fn toggle(app: &AppHandle) {
    let visible = margin(app).motion.locked().visible;
    if visible {
        hide(app)
    } else {
        show(app, None)
    }
}

fn request_motion(app: &AppHandle, visible: bool) {
    let Some(win) = panel(app) else { return };
    let m = margin(app);
    // Window getters wait for the main thread, which takes these locks too:
    // read the window first, and never hold a lock across a window call.
    enum Next {
        Refocus,
        Nothing,
        Move(u64),
    }
    let (next, from_closed) = {
        let mut motion = m.motion.locked();
        let from_closed = motion.phase == Phase::Closed;
        let next = if visible == motion.visible && motion.phase != Phase::Closed {
            if visible && !motion.parked {
                Next::Refocus
            } else {
                Next::Nothing
            }
        } else if !visible && motion.phase == Phase::Closed {
            Next::Nothing
        } else {
            motion.visible = visible;
            motion.activated = visible && from_closed;
            motion.phase = Phase::Preparing;
            motion.id += 1;
            Next::Move(motion.id)
        };
        (next, from_closed)
    };
    // The lock is released first: set_focus fires WindowEvent::Focused(true)
    // synchronously, and its handler takes the motion lock.
    let id = match next {
        Next::Refocus => {
            activate(app);
            let _ = win.set_focus();
            return;
        }
        Next::Nothing => return,
        Next::Move(id) => id,
    };
    set_shadow(app, false);
    {
        m.material.locked().moving = true;
    }
    render_material(app, false);
    let edge = m.inner.locked().settings.edge.clone();
    let duration = if native::reduce_motion() { 0 } else if visible { 280 } else { 220 };
    let _ = app.emit_to(PANEL, "panel:motion-prepare", json!({ "id": id, "visible": visible, "edge": edge, "fromHidden": from_closed, "duration": duration }));
    if visible && from_closed {
        // Activating Margin and making the panel key are slow, on the main
        // thread that also applies WebKit's frames. Do them now, while the page
        // prepares and the window is still transparent, as Electron did before
        // its slide, so they never land in the middle of one.
        let h = app.clone();
        let _ = app.run_on_main_thread(move || {
            activate(&h);
            if let Some(w) = panel(&h) {
                let _ = w.set_focus();
            }
        });
    }
    // A renderer reload or an interrupted animation must not strand the panel.
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1200)).await;
        motion_finish(&handle, id);
    });
}

fn motion_ready(app: &AppHandle, id: u64) {
    let m_state = margin(app);
    let (visible, activated) = {
        let mut motion = m_state.motion.locked();
        if id != motion.id || motion.phase != Phase::Preparing {
            return;
        }
        motion.phase = if motion.visible { Phase::Opening } else { Phase::Closing };
        (motion.visible, motion.activated)
    };
    // Start first: the page is already drawn with the panel off screen, so
    // revealing the window shows nothing until the slide's first frame.
    let _ = app.emit_to(PANEL, "panel:motion-start", id);
    if visible {
        park(app, false);
        if let Some(w) = panel(app) {
            if !w.is_visible().unwrap_or(true) {
                let _ = w.show();
            }
            // Reversing a close: Margin may have lost focus meanwhile.
            if !activated {
                activate(app);
                let _ = w.set_focus();
            }
        }
    }
    // Only the desktop blur stays on while the panel moves; any other
    // material waits for the arrival, so there is nothing to redraw now.
    let glass = margin(app).inner.locked().settings.theme_id == "cxtasks-glass";
    margin(app).material.locked().suspended = false;
    if glass && native::blur_available() {
        render_material(app, false);
    }
}

/// Order the panel in, transparent and click-through, or reveal it.
fn park(app: &AppHandle, parked: bool) {
    let Some(w) = panel(app) else { return };
    margin(app).motion.locked().parked = parked;
    if parked {
        let _ = w.show();
    }
    let Ok(ptr) = w.ns_window() else { return };
    let ptr = ptr as usize;
    let _ = app.run_on_main_thread(move || native::park(ptr as *mut _, parked));
}

fn motion_finish(app: &AppHandle, id: u64) {
    let m_state = margin(app);
    let visible = {
        let mut motion = m_state.motion.locked();
        if id != motion.id || motion.phase == Phase::Open || motion.phase == Phase::Closed {
            return;
        }
        motion.phase = if motion.visible { Phase::Open } else { Phase::Closed };
        motion.visible
    };
    let _ = app.emit_to(PANEL, "panel:motion-settle", json!({ "id": id, "visible": visible }));
    if visible {
        // Normally revealed at the start; this covers a renderer that never answered.
        if margin(app).motion.locked().parked {
            park(app, false);
        }
        set_shadow(app, true);
    } else {
        park(app, true);
        restore_focus(app);
    }
    {
        let m = margin(app);
        let mut material = m.material.locked();
        material.suspended = !visible;
        material.moving = false;
    }
    render_material(app, false);
    if !visible {
        sync_edge_bars(app);
    }
}

fn set_shadow(app: &AppHandle, on: bool) {
    let Some(w) = panel(app) else { return };
    let Ok(ptr) = w.ns_window() else { return };
    let ptr = ptr as usize;
    let _ = app.run_on_main_thread(move || native::set_shadow(ptr as *mut _, on));
}

/// Glass radius for the transparency slider (`glassAlphas`), 0 when opaque.
pub fn glass_radius(transparency: f64, reduced: bool) -> i32 {
    let t = if reduced || !transparency.is_finite() { 0.0 } else { transparency.clamp(0.0, 1.0) };
    if t == 0.0 {
        0
    } else {
        (10.0 + t * 38.0).round() as i32
    }
}

fn render_material(app: &AppHandle, force: bool) {
    let Some(win) = panel(app) else { return };
    let m = margin(app);
    let (glass, transparency, reduced) = {
        let inner = m.inner.locked();
        (inner.settings.theme_id == "cxtasks-glass", inner.settings.glass_transparency, inner.reduced_transparency)
    };
    let blur = native::blur_available();
    let (key, radius, suspended, moving) = {
        let material = m.material.locked();
        let radius = if glass && !material.suspended { glass_radius(transparency, reduced) } else { 0 };
        let key = format!("{glass}/{radius}/{}/{reduced}/{}", material.suspended, if radius > 0 && blur { false } else { material.moving });
        if !force && material.key.as_deref() == Some(key.as_str()) {
            return;
        }
        (key, radius, material.suspended, material.moving)
    };
    let Ok(ptr) = win.ns_window() else { return };
    let ptr = ptr as usize;
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(win) = panel(&handle) else { return };
        let _ = win.set_effects(None);
        let applied = blur && native::set_blur(ptr as *mut _, radius) == 0;
        let backend = if radius > 0 && applied {
            "desktop-blur"
        } else if !suspended && !moving && !reduced && (!glass || radius > 0) {
            let effects = tauri::utils::config::WindowEffectsConfig { effects: vec![tauri::window::Effect::Sidebar], state: Some(tauri::window::EffectState::Active), radius: None, color: None, interactive: false };
            let _ = win.set_effects(effects);
            "vibrancy"
        } else {
            "none"
        };
        let m = margin(&handle);
        let mut material = m.material.locked();
        // A window has no WindowServer number until first shown: retry then.
        material.key = if blur && !applied { None } else { Some(key) };
        material.backend = backend;
        material.radius = if backend == "desktop-blur" { radius } else { 0 };
    });
}

fn theme_for(settings: &Settings, vault: &Option<Palette>) -> Option<Theme> {
    let source = if settings.theme_id == "vault" && vault.is_some() {
        vault.as_ref().unwrap().mode.clone()
    } else if settings.theme_id == "monokai-soda" {
        "dark".into()
    } else {
        settings.theme.clone()
    };
    match source.as_str() {
        "dark" => Some(Theme::Dark),
        "light" => Some(Theme::Light),
        _ => None,
    }
}

fn apply_settings(app: &AppHandle) {
    let Some(win) = panel(app) else { return };
    let m_state = margin(app);
    let (settings, vault) = {
        let inner = m_state.inner.locked();
        (inner.settings.clone(), inner.vault_palette.clone())
    };
    let _ = win.set_theme(theme_for(&settings, &vault));
    let _ = win.set_always_on_top(settings.always_on_top);
    if let Ok(ptr) = win.ns_window() {
        let ptr = ptr as usize;
        let _ = app.run_on_main_thread(move || native::float_everywhere(ptr as *mut _));
    }
    render_material(app, false);
}

// ---------- edge tabs ----------

fn sync_edge_bars(app: &AppHandle) {
    let handle = app.clone();
    // Windows are built off the event loop's callbacks, which hold the lock
    // that building needs (txt's landmine).
    std::thread::spawn(move || sync_edge_bars_now(&handle));
}

fn sync_edge_bars_now(app: &AppHandle) {
    let m = margin(app);
    // One sync at a time: two could each build the same window, or show a tab
    // after the panel opened. Only spawned threads take this lock.
    let _turn = m.edge_turn.locked();
    let (quitting, show_tab, edge, ready) = {
        let inner = m.inner.locked();
        (inner.quitting, inner.settings.show_edge_tab, inner.settings.edge.clone(), inner.panel_ready)
    };
    if quitting {
        return;
    }
    let list = monitors(app);
    let wanted: Vec<String> = list.iter().map(|b| format!("edge-{}-{}", b.frame.0 as i64 + 100_000, b.frame.1 as i64 + 100_000)).collect();
    for (label, w) in app.webview_windows() {
        if label.starts_with("edge-") && !wanted.contains(&label) {
            let _ = w.destroy();
        }
    }
    let panel_visible = margin(app).motion.locked().phase != Phase::Closed;
    for (b, label) in list.iter().zip(wanted) {
        let (fx, _, fw, _) = b.frame;
        let (_, ay, _, ah) = b.work;
        let x = if edge == "right" { fx + fw - EDGE_WIDTH } else { fx };
        let y = (ay + (ah - EDGE_HEIGHT) / 2.0).round();
        let win = match app.get_webview_window(&label) {
            Some(w) => w,
            None => {
                if !show_tab {
                    continue;
                }
                let Ok(w) = WebviewWindowBuilder::new(app, &label, WebviewUrl::App("edge.html".into()))
                    .title("Open Margin")
                    .inner_size(EDGE_WIDTH, EDGE_HEIGHT)
                    .position(x, y)
                    .decorations(false)
                    .transparent(true)
                    .shadow(false)
                    .resizable(false)
                    .minimizable(false)
                    .maximizable(false)
                    .skip_taskbar(true)
                    .always_on_top(true)
                    .visible(false)
                    .focused(false)
                    .focusable(false)
                    .accept_first_mouse(true)
                    .disable_drag_drop_handler()
                    .on_navigation(app_page)
                    .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
                    .build()
                else {
                    continue;
                };
                if let Ok(ptr) = w.ns_window() {
                    let ptr = ptr as usize;
                    let _ = app.run_on_main_thread(move || native::float_everywhere(ptr as *mut _));
                }
                w
            }
        };
        let _ = win.set_position(LogicalPosition::new(x, y));
        let _ = app.emit_to(win.label(), "edge:side", &edge);
        let closed_now = m.motion.locked().phase == Phase::Closed;
        if show_tab && ready && !panel_visible && closed_now {
            let _ = win.show();
        } else {
            let _ = win.hide();
        }
    }
    m.inner.locked().monitors = list;
}

// ---------- the notebook ----------

/// Tell the renderer about a changed notebook, as the 700 ms poll in Electron
/// did. A stat comes first, so an idle notebook costs no reads.
fn publish(app: &AppHandle, force: bool) {
    let m = margin(app);
    // One publish at a time, so a slow poll that read an older notebook can't
    // land after a newer one and roll the settings or the renderer back.
    // Never called on the main thread, which its window calls wait for.
    let _turn = m.publish_turn.locked();
    let stamp = std::fs::metadata(&m.store.file).ok().and_then(|md| Some((md.modified().ok()?, md.len())));
    if !force && stamp.is_some() && m.inner.locked().stamp == stamp {
        return;
    }
    match m.store.read() {
        Ok(state) => {
            let (edge_changed, tab_changed, changed) = {
                let mut inner = m.inner.locked();
                inner.stamp = stamp;
                inner.error_reported = false;
                if inner.revision == Some(state.revision) {
                    (false, false, false)
                } else {
                    let (old_edge, old_tab) = (inner.settings.edge.clone(), inner.settings.show_edge_tab);
                    inner.revision = Some(state.revision);
                    inner.settings = state.settings.clone();
                    inner.vault_palette = state.vault_theme.palette.clone();
                    (inner.settings.edge != old_edge, inner.settings.show_edge_tab != old_tab, true)
                }
            };
            if changed {
                apply_settings(app);
                updater::set_automatic(app, state.settings.auto_update_check);
                if edge_changed {
                    position(app, None);
                }
                if edge_changed || tab_changed {
                    sync_edge_bars(app);
                }
                let _ = app.emit_to(PANEL, "notes:changed", &state);
            }
        }
        Err(e) => {
            let first = !std::mem::replace(&mut m.inner.locked().error_reported, true);
            if first {
                app.dialog().message(e.message).title("Margin could not read your notes").kind(MessageDialogKind::Error).show(|_| {});
            }
        }
    }
}

fn refresh_vault_theme(app: &AppHandle) -> Value {
    let m = margin(app);
    let _turn = m.vault_busy.locked();
    let address = m.inner.locked().settings.vault_address.clone();
    let palette = vault::fetch_vault_theme(&address).ok().flatten();
    let stale = {
        let inner = m.inner.locked();
        inner.quitting || inner.settings.vault_address != address
    };
    if stale {
        return m.inner.locked().vault_status.clone();
    }
    if let Some(p) = &palette {
        let _ = m.store.cache_vault_theme(p.clone(), &address);
    }
    let status = json!({ "connected": palette.is_some(), "checkedAt": model::now() });
    m.inner.locked().vault_status = status.clone();
    publish(app, false);
    let _ = app.emit_to(PANEL, "vault:status", &status);
    status
}

fn refresh_vault_later(app: &AppHandle) {
    if margin(app).inner.locked().settings.theme_id != "vault" {
        return;
    }
    let handle = app.clone();
    std::thread::spawn(move || {
        refresh_vault_theme(&handle);
    });
}

fn open_note_link(app: &AppHandle, value: &str) {
    let m = margin(app);
    let result = links::note_id_from_link(value).and_then(|id| {
        if !m.inner.locked().panel_ready {
            m.inner.locked().pending_link = Some(value.to_string());
            return Ok(None);
        }
        let state = m.store.read().map_err(|e| e.message)?;
        Store::find(&state, &id, true).map_err(|e| e.message)?;
        Ok(Some(id))
    });
    match result {
        Ok(Some(id)) => {
            show(app, None);
            let _ = app.emit_to(PANEL, "notes:open", id);
        }
        Ok(None) => {}
        Err(e) => app.dialog().message(e).title("Could not open note").kind(MessageDialogKind::Error).show(|_| {}),
    }
}

/// Ask the renderer to save the note being edited, as `flushEditor` did. False
/// when it can't be saved (a conflict) or the renderer doesn't answer in 3 s.
pub async fn flush_editor(app: &AppHandle) -> bool {
    let m = margin(app);
    if panel(app).is_none() || !m.inner.locked().panel_ready {
        return true;
    }
    let token = m.flush_id.fetch_add(1, Ordering::SeqCst) + 1;
    let (tx, rx) = tokio::sync::oneshot::channel();
    m.flushes.locked().insert(token, tx);
    let _ = app.emit_to(PANEL, "margin:flush", token);
    let result = tokio::time::timeout(Duration::from_secs(3), rx).await;
    m.flushes.locked().remove(&token);
    matches!(result, Ok(Ok(true)))
}

fn flush_blocking(app: &AppHandle) -> bool {
    tauri::async_runtime::block_on(flush_editor(app))
}

pub fn prepare_to_quit(app: &AppHandle) {
    margin(app).inner.locked().quitting = true;
    let _ = app.global_shortcut().unregister_all();
    for (label, w) in app.webview_windows() {
        if label.starts_with("edge-") {
            let _ = w.destroy();
        }
    }
}

fn request_quit(app: &AppHandle) {
    let m = margin(app);
    {
        let mut inner = m.inner.locked();
        if inner.quitting {
            drop(inner);
            app.exit(0);
            return;
        }
        if std::mem::replace(&mut inner.quit_requested, true) {
            return;
        }
    }
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        flush_editor(&handle).await;
        prepare_to_quit(&handle);
        handle.exit(0);
    });
}

fn new_note(app: &AppHandle) {
    show(app, None);
    let _ = app.emit_to(PANEL, "app:new", ());
}

fn capture_clipboard(app: &AppHandle) {
    let Ok(text) = app.clipboard().read_text() else { return };
    if text.trim().is_empty() {
        return;
    }
    let title = model::slice16(text.split('\n').next().unwrap_or(""), 80);
    if margin(app).store.create(&json!({ "title": model::js_trim(&title), "body": text, "source": "Clipboard" })).is_ok() {
        publish(app, true);
        show(app, None);
    }
}

// ---------- commands ----------

fn ok(value: Value) -> Value {
    json!({ "ok": true, "value": value })
}

fn err(e: store::Error) -> Value {
    json!({ "ok": false, "error": e.message, "conflict": e.conflict })
}

fn s(args: &[Value], i: usize) -> Result<String, store::Error> {
    args.get(i).and_then(Value::as_str).map(Into::into).ok_or_else(|| "Invalid request.".into())
}
fn opt_s(args: &[Value], i: usize) -> Option<String> {
    args.get(i).and_then(Value::as_str).map(Into::into)
}
fn int(args: &[Value], i: usize) -> Option<i64> {
    args.get(i).and_then(Value::as_i64)
}
fn to<T: serde::Serialize>(v: T) -> Value {
    serde_json::to_value(v).unwrap()
}

fn choose_file(app: &AppHandle, title: Option<&str>, filters: &[(&str, &[&str])], multiple: bool) -> Vec<PathBuf> {
    let mut d = app.dialog().file();
    if let Some(w) = panel(app) {
        d = d.set_parent(&w);
    }
    if let Some(t) = title {
        d = d.set_title(t);
    }
    for (name, ext) in filters {
        d = d.add_filter(*name, ext);
    }
    let picked = if multiple { d.blocking_pick_files().unwrap_or_default() } else { d.blocking_pick_file().into_iter().collect() };
    picked.into_iter().filter_map(|p| p.into_path().ok()).collect()
}

fn choose_folder(app: &AppHandle, title: &str) -> Option<PathBuf> {
    let mut d = app.dialog().file().set_title(title).set_can_create_directories(true);
    if let Some(w) = panel(app) {
        d = d.set_parent(&w);
    }
    d.blocking_pick_folder().and_then(|p| p.into_path().ok())
}

fn choose_save(app: &AppHandle, name: &str, filter: (&str, &[&str])) -> Option<PathBuf> {
    let mut d = app.dialog().file().set_file_name(name).add_filter(filter.0, filter.1);
    if let Some(w) = panel(app) {
        d = d.set_parent(&w);
    }
    d.blocking_save_file().and_then(|p| p.into_path().ok())
}

fn open_path(path: &std::path::Path, reveal: bool) -> Result<(), String> {
    let mut c = std::process::Command::new("/usr/bin/open");
    if reveal {
        c.arg("-R");
    }
    let status = links::output_within(c.arg(path), Duration::from_secs(10)).map_err(|e| e.to_string())?.status;
    if status.success() {
        Ok(())
    } else {
        Err(format!("Could not open {}.", path.display()))
    }
}

fn mcp_binary() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    exe.with_file_name("margin-mcp")
}

fn shell_quote(v: &str) -> String {
    format!("'{}'", v.replace('\'', "'\\''"))
}

/// The commands and configuration that register this copy's MCP server.
pub fn connection_info(command: &str, data_dir: &str) -> Value {
    let env = format!("MARGIN_DATA_DIR={data_dir}");
    let env_args = format!("--env {}", shell_quote(&env));
    json!({
        "dataDir": data_dir,
        "serverPath": command,
        "codex": format!("codex mcp add margin {env_args} -- {}", shell_quote(command)),
        "claude": format!("claude mcp add {env_args} --transport stdio --scope user margin -- {}", shell_quote(command)),
        "codexToml": format!("[mcp_servers.margin]\ncommand = {}\nargs = []\n\n[mcp_servers.margin.env]\nMARGIN_DATA_DIR = {}", json!(command), json!(data_dir)),
        "claudeDesktop": serde_json::to_string_pretty(&json!({ "mcpServers": { "margin": { "command": command, "args": [], "env": { "MARGIN_DATA_DIR": data_dir } } } })).unwrap(),
    })
}

fn launch_status() -> Value {
    let supported = cfg!(target_os = "macos") && !cfg!(debug_assertions) && !smoke();
    if !supported {
        return json!({ "supported": false, "enabled": false, "requiresApproval": false });
    }
    let status = native::login_status();
    json!({ "supported": true, "enabled": status == 1 || status == 2, "requiresApproval": status == 2 })
}

fn preview_backup(app: &AppHandle, file: &std::path::Path) -> Result<Value, store::Error> {
    let m = margin(app);
    let plan = features::prepare_backup(&m.store, file)?;
    let revision = m.store.read()?.revision;
    let token = model::new_id();
    let nb = &plan.notebook;
    let result = json!({
        "token": token, "revision": revision, "name": plan.name, "count": nb.notes.len(),
        "trash": nb.notes.iter().filter(|n| n.deleted_at.is_some()).count(),
        "folders": nb.folders.iter().map(|f| f.name.clone()).collect::<Vec<_>>(),
        "titles": nb.notes.iter().take(50).map(|n| model::note_label(&n.title, &n.body)).collect::<Vec<_>>(),
    });
    let mut backups = m.backups.locked();
    backups.clear();
    backups.insert(token, (plan, revision));
    Ok(result)
}

fn dispatch(app: &AppHandle, channel: &str, a: &[Value]) -> Result<(Value, bool), store::Error> {
    let m = margin(app);
    let st = &m.store;
    let you = "You";
    let v = match channel {
        "appearance:preferences" => json!({ "reducedTransparency": m.inner.locked().reduced_transparency }),
        "notes:snapshot" => return Ok((to(st.read()?), false)),
        "notebook:demo" => to(st.set_demo_mode(a.first().and_then(Value::as_bool).ok_or("Choose whether demo mode is enabled.")?)?),
        "notebook:reset" => st.reset_notebook(int(a, 0).map(|r| r as u64))?,
        "notes:create" => to(st.create(a.first().unwrap_or(&Value::Null))?),
        "notes:update" => {
            let mut input = a.get(1).cloned().unwrap_or(json!({}));
            if let Some(o) = input.as_object_mut() {
                o.insert("source".into(), json!(you));
            }
            to(st.update(&s(a, 0)?, &input)?)
        }
        "notes:duplicate" => to(features::duplicate_note(st, &s(a, 0)?, you)?),
        "notes:history" => to(features::note_history(st, &s(a, 0)?)?),
        "notes:restore-version" => {
            let (Some(version), Some(revision)) = (int(a, 1), int(a, 2)) else { return Err("Reload note history before restoring.".into()) };
            if revision < 1 || version < 1 {
                return Err("Reload note history before restoring.".into());
            }
            to(features::restore_note_version(st, &s(a, 0)?, version as u64, revision as u64)?)
        }
        "notes:copy-link" => {
            let link = links::note_link(&s(a, 0)?)?;
            app.clipboard().write_text(link).map_err(|e| e.to_string())?;
            Value::Null
        }
        "notes:reorder" => to(st.reorder_note(&s(a, 0)?, &s(a, 1)?, &s(a, 2)?)?),
        "sections:appearance" => st.set_section_appearance(&s(a, 0)?, a.get(1).unwrap_or(&Value::Null))?,
        "icons:choose" => match choose_file(app, Some("Choose an icon"), &[("Images", &["png", "jpg", "jpeg"])], false).first() {
            None => Value::Null,
            Some(f) => to(native::icon_candidates(f)?),
        },
        "folders:reorder" => to(st.reorder_tab(&s(a, 0)?, &s(a, 1)?, &s(a, 2)?)?),
        "notes:trash" => to(st.trash(&s(a, 0)?, you)?),
        "notes:restore" => to(st.restore(&s(a, 0)?, you)?),
        "notes:task" => to(st.toggle_task(&s(a, 0)?, int(a, 1).ok_or("Task not found at this line. Read the note again.")?, a.get(2).and_then(Value::as_bool).unwrap_or(false), int(a, 3).map(|r| r as u64), you)?),
        "folders:create" => to(st.create_folder(&s(a, 0)?, &opt_s(a, 1).unwrap_or_else(|| "paper".into()), opt_s(a, 2).as_deref())?),
        "folders:rename" => to(st.update_folder(&s(a, 0)?, opt_s(a, 1).as_deref(), None)?),
        "folders:update" => {
            let parent = match a.get(2) {
                None => None,
                Some(Value::Null) => Some(None),
                Some(Value::String(p)) => Some(Some(p.as_str())),
                Some(_) => return Err("Choose a folder to move this into.".into()),
            };
            to(st.update_folder(&s(a, 0)?, opt_s(a, 1).as_deref(), parent)?)
        }
        "folders:move" => {
            let parent = match a.get(1) {
                Some(Value::Null) => None,
                Some(Value::String(p)) => Some(p.clone()),
                _ => return Err("Choose a folder to move this into.".into()),
            };
            to(st.move_folder(&s(a, 0)?, parent.as_deref(), opt_s(a, 2).as_deref(), &opt_s(a, 3).unwrap_or_else(|| "after".into()))?)
        }
        "dividers:create" => to(st.create_divider(&s(a, 0)?, &opt_s(a, 1).unwrap_or_default(), opt_s(a, 2).as_deref(), &opt_s(a, 3).unwrap_or_else(|| "before".into()))?),
        "dividers:rename" => to(st.rename_divider(&s(a, 0)?, &opt_s(a, 1).unwrap_or_default())?),
        "dividers:delete" => st.delete_divider(&s(a, 0)?)?,
        "folders:delete" => st.delete_folder(&s(a, 0)?)?,
        "settings:set" => {
            let patch = a.first().cloned().unwrap_or(json!({}));
            if patch["cxtasksLinks"] == true && !links::installed_apps(false).contains_key("cxtasks") {
                return Err("Install CXTasks to enable task links.".into());
            }
            let (old_edge, old_tab, old_address) = {
                let i = m.inner.locked();
                (i.settings.edge.clone(), i.settings.show_edge_tab, i.settings.vault_address.clone())
            };
            let settings = st.set_settings(&patch)?;
            {
                let mut i = m.inner.locked();
                i.settings = settings.clone();
                if old_address != settings.vault_address {
                    i.vault_palette = None;
                    i.vault_status = json!({ "connected": false, "checkedAt": null });
                }
            }
            if old_address != settings.vault_address {
                let _ = app.emit_to(PANEL, "vault:status", json!({ "connected": false, "checkedAt": null }));
            }
            apply_settings(app);
            updater::set_automatic(app, settings.auto_update_check);
            if settings.edge != old_edge {
                position(app, None);
            }
            if settings.edge != old_edge || settings.show_edge_tab != old_tab {
                sync_edge_bars(app);
            }
            refresh_vault_later(app);
            to(settings)
        }
        "startup:get" => launch_status(),
        "startup:set" => {
            let enabled = a.first().and_then(Value::as_bool).ok_or("Choose whether Margin should launch at startup.")?;
            if launch_status()["supported"] != true {
                return Err("Launch at startup is available in the installed Mac app.".into());
            }
            native::set_login(enabled).map_err(|e| format!("Could not change launch at startup. {e}"))?;
            let status = launch_status();
            if status["enabled"] != enabled {
                return Err("Could not change launch at startup. Try again from Applications or check System Settings → General → Login Items.".into());
            }
            status
        }
        "themes:vault" => {
            if a.first().and_then(Value::as_bool).unwrap_or(false) {
                refresh_vault_theme(app)
            } else {
                m.inner.locked().vault_status.clone()
            }
        }
        "themes:save" => to(st.save_vault_theme(&s(a, 0)?, opt_s(a, 1).as_deref())?),
        "themes:delete" => to(st.delete_theme(&s(a, 0)?)?),
        "app:connections" => connection_info(&mcp_binary().to_string_lossy(), &st.dir.to_string_lossy()),
        "notes:attach" => {
            let id = s(a, 0)?;
            let files = choose_file(app, None, &[], true);
            if files.is_empty() {
                Value::Null
            } else {
                let mut note = Value::Null;
                for f in files {
                    note = to(st.attach(&id, &f.to_string_lossy(), you)?);
                }
                note
            }
        }
        "app:attachment" => {
            let (path, _) = st.attachment_path(&s(a, 0)?)?;
            open_path(&path, false)?;
            Value::Null
        }
        "app:link" => {
            let value = s(a, 0)?;
            let link = links::parse_app_link(&value)?;
            if link.kind == "note" {
                let handle = app.clone();
                let href = link.href.clone();
                let _ = app.run_on_main_thread(move || open_note_link(&handle, &href));
                return Ok((Value::Null, true));
            }
            if link.kind == "task" && !m.inner.locked().settings.cxtasks_links {
                return Err("Enable CXTasks links in Preferences to open a task reference.".into());
            }
            links::open(&value, opt_s(a, 1).as_deref())?;
            Value::Null
        }
        "app:link-apps" => {
            let apps = links::installed_apps(true);
            json!({ "cxtasks": apps.contains_key("cxtasks"), "onyx": apps.contains_key("onyx"), "cxboards": apps.contains_key("cxboards"), "txt": apps.contains_key("txt") })
        }
        // Reading-only lookups; they change nothing, so skip re-reading the notebook.
        "app:link-preview" => {
            let tasks = m.inner.locked().settings.cxtasks_links;
            return Ok((m.previews.preview(&s(a, 0)?, tasks)?, false));
        }
        "app:link-menu" => {
            let value = s(a, 0)?;
            let info = links::describe(&value)?;
            if info["kind"] == "document" {
                show_link_menu(app, &value, &info);
            }
            info
        }
        "app:data" => {
            open_path(&st.dir, false)?;
            Value::Null
        }
        "app:copy" => {
            let text = a.first().and_then(Value::as_str).ok_or("Invalid clipboard text")?;
            app.clipboard().write_text(text).map_err(|e| e.to_string())?;
            Value::Null
        }
        "app:native-edit" => {
            let action = s(a, 0)?;
            if action != "undo" && action != "redo" {
                return Err("Invalid editing action.".into());
            }
            if let Some(w) = panel(app) {
                let _ = w.eval(format!("document.execCommand('{action}')"));
            }
            Value::Null
        }
        "app:hide" => {
            hide(app);
            Value::Null
        }
        "app:export" => {
            let name = format!("margin-notes-{}.json", &model::now()[..10]);
            match choose_save(app, &name, ("Margin backup", &["json"])) {
                None => Value::Null,
                Some(path) => {
                    let text = serde_json::to_string_pretty(&features::export_backup(st)?).unwrap();
                    let _ = std::fs::remove_file(&path);
                    store::write_new(&path, text.as_bytes())?;
                    json!(path)
                }
            }
        }
        "notebook:prepare-import" => {
            if !flush_blocking(app) {
                return Err("Finish or resolve your current edit before importing a backup.".into());
            }
            match choose_file(app, Some("Import a Margin backup"), &[("Margin backup", &["json"])], false).first() {
                None => Value::Null,
                Some(f) => preview_backup(app, f)?,
            }
        }
        "notebook:backups" => to(features::list_backups(st)?),
        "notebook:preview-backup" => {
            if !flush_blocking(app) {
                return Err("Finish or resolve your current edit before restoring a backup.".into());
            }
            let name = s(a, 0)?;
            if !features::is_backup_name(&name) {
                return Err("Invalid backup.".into());
            }
            preview_backup(app, &st.dir.join("backups").join(name))?
        }
        "notebook:apply-import" => {
            let token = s(a, 0)?;
            let entry = m.backups.locked().remove(&token).ok_or("Preview the backup again before importing.")?;
            match features::apply_backup(st, &entry.0, &opt_s(a, 1).unwrap_or_default(), entry.1) {
                Ok(v) => v,
                Err(e) => {
                    m.backups.locked().insert(token, entry);
                    return Err(e);
                }
            }
        }
        "markdown:import" => {
            let folder = opt_s(a, 0).unwrap_or_else(|| "inbox".into());
            let directory = a.get(1).and_then(Value::as_bool).unwrap_or(false);
            if directory {
                match choose_folder(app, "Import a Markdown folder") {
                    None => Value::Null,
                    Some(dir) => to(features::import_markdown(st, &features::collect_markdown(&dir)?, &folder, true)?),
                }
            } else {
                let files = choose_file(app, Some("Import Markdown notes"), &[("Markdown and text", &["md", "markdown", "txt"])], true);
                if files.is_empty() {
                    Value::Null
                } else {
                    let files: Vec<features::MarkdownFile> = files.into_iter().map(|file| features::MarkdownFile { file, folder_name: None }).collect();
                    to(features::import_markdown(st, &files, &folder, false)?)
                }
            }
        }
        "markdown:drop" => {
            let files: Vec<(String, String, u64)> = a.first().and_then(Value::as_array).map(|l| l.iter().filter_map(|f| Some((f["name"].as_str()?.to_string(), f["text"].as_str()?.to_string(), f["size"].as_u64().unwrap_or(0)))).collect()).unwrap_or_default();
            let folder = opt_s(a, 1).unwrap_or_else(|| "inbox".into());
            // As Electron did: import from the files themselves, which brings the
            // images in their attachments/ folder along, when the drag says where they are.
            match dropped_paths(&files) {
                Some(paths) => to(features::import_markdown(st, &paths, &folder, false)?),
                None => {
                    if files.iter().any(|f| f.2 > 1_000_000 || f.1.len() > 1_000_000) {
                        return Err("Choose regular text files smaller than 1 MB.".into());
                    }
                    let files: Vec<(String, String)> = files.into_iter().map(|(n, t, _)| (n, t)).collect();
                    to(features::import_markdown_texts(st, &files, &folder)?)
                }
            }
        }
        "markdown:export" => {
            flush_blocking(app);
            let o = a.first().cloned().unwrap_or(json!({}));
            if let Some(id) = o["noteId"].as_str() {
                let note = st.get(id)?;
                match choose_save(app, &format!("{}.md", features::safe_name(&model::note_label(&note.title, &note.body))), ("Markdown", &["md"])) {
                    None => Value::Null,
                    Some(path) => features::export_markdown(st, &path, Some(id), None)?,
                }
            } else {
                match choose_folder(app, "Choose where to export Markdown") {
                    None => Value::Null,
                    Some(dir) => {
                        let stamp = model::now().replace([':', '.'], "-");
                        features::export_markdown(st, &dir.join(format!("Margin-{stamp}")), None, o["folderId"].as_str())?
                    }
                }
            }
        }
        _ => return Err(format!("Unknown request: {channel}").into()),
    };
    Ok((v, true))
}

/// Navigation the panel and edge tabs allow: their own pages only, as
/// Electron's will-navigate guard did. Links open through `app:link`; a stray
/// link or drop must never replace the notebook with a web page.
fn app_page(url: &tauri::Url) -> bool {
    match url.scheme() {
        "tauri" => url.host_str() == Some("localhost"),
        "about" => true,
        "http" if cfg!(debug_assertions) => matches!(url.host_str(), Some("localhost" | "127.0.0.1")),
        _ => false,
    }
}

/// The dropped files' paths, when the drag pasteboard holds exactly the
/// files the page received (same names and sizes, in order).
fn dropped_paths(files: &[(String, String, u64)]) -> Option<Vec<features::MarkdownFile>> {
    let paths = native::dragged_files();
    let matches = |p: &PathBuf, (name, _, size): &(String, String, u64)| {
        p.file_name().map(|n| n.to_string_lossy() == name.as_str()).unwrap_or(false) && std::fs::metadata(p).map(|m| m.len() == *size).unwrap_or(false)
    };
    let markdown: Vec<&PathBuf> = paths.iter().filter(|p| files.iter().any(|f| matches(p, f))).collect();
    if files.is_empty() || markdown.len() != files.len() || !files.iter().zip(&markdown).all(|(f, p)| matches(p, f)) {
        return None;
    }
    Some(markdown.into_iter().map(|file| features::MarkdownFile { file: file.clone(), folder_name: None }).collect())
}

fn show_link_menu(app: &AppHandle, value: &str, info: &Value) {
    let Some(win) = panel(app) else { return };
    let path = info["path"].as_str().unwrap_or("").to_string();
    margin(app).inner.locked().link_menu = Some((value.to_string(), path));
    let build = || -> tauri::Result<Menu<tauri::Wry>> {
        let menu = Menu::new(app)?;
        let choices = info["choices"].as_array().cloned().unwrap_or_default();
        for c in &choices {
            menu.append(&MenuItem::with_id(app, format!("link-open-{}", c["id"].as_str().unwrap_or("")), format!("Open in {}", c["name"].as_str().unwrap_or("")), true, None::<&str>)?)?;
        }
        if choices.is_empty() {
            menu.append(&MenuItem::with_id(app, "link-none", "Install Onyx or Obsidian to open", false, None::<&str>)?)?;
        }
        menu.append(&PredefinedMenuItem::separator(app)?)?;
        menu.append(&MenuItem::with_id(app, "link-copy", "Copy document path", true, None::<&str>)?)?;
        menu.append(&MenuItem::with_id(app, "link-reveal", "Reveal in Finder", true, None::<&str>)?)?;
        Ok(menu)
    };
    if smoke() {
        return;
    }
    if let Ok(menu) = build() {
        let _ = win.popup_menu(&menu);
    }
}

#[tauri::command]
async fn call(app: AppHandle, channel: String, args: Vec<Value>) -> Value {
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || match dispatch(&handle, &channel, &args) {
        Ok((value, refresh)) => {
            if refresh {
                publish(&handle, true);
            }
            ok(value)
        }
        Err(e) => err(e),
    })
    .await
    .unwrap_or_else(|e| err(e.to_string().into()))
}

/// Bytes from the webview: a pasted image (`x-kind: paste`) or a dropped
/// file (`drop`). The note id, file name and revision come as headers.
#[tauri::command]
async fn attach_bytes(app: AppHandle, request: tauri::ipc::Request<'_>) -> Result<Value, String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else { return Ok(err("Expected file contents.".into())) };
    let header = |k: &str| request.headers().get(k).and_then(|v| v.to_str().ok()).map(|v| percent_encoding::percent_decode_str(v).decode_utf8_lossy().into_owned());
    let (kind, id, name, revision) = (header("x-kind").unwrap_or_default(), header("x-note-id").unwrap_or_default(), header("x-name"), header("x-revision").and_then(|r| r.parse::<u64>().ok()));
    let bytes = bytes.clone();
    let handle = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || -> Result<Value, store::Error> {
        let st = &margin(&handle).store;
        if bytes.is_empty() || bytes.len() as u64 > model::MAX_ATTACHMENT_BYTES {
            return Err(if kind == "paste" { "Images are limited to 25 MB." } else { "Attachments are limited to 25 MB." }.into());
        }
        if kind == "paste" {
            let png = native::to_png(&bytes)?;
            let (note, attachment) = st.attach_image(&id, &png, name.as_deref(), revision)?;
            return Ok(json!({ "note": note, "attachment": attachment }));
        }
        // Dropped files arrive as bytes, since the webview can't see their
        // paths; a private temporary copy keeps the store's one attach path.
        let name = name.filter(|n| !n.is_empty() && !n.contains('/')).unwrap_or_else(|| "Attachment".into());
        let dir = std::env::temp_dir().join(format!("margin-drop-{}", model::new_id()));
        std::fs::create_dir(&dir)?;
        let file = dir.join(&name);
        store::write_new(&file, &bytes)?;
        let result = st.attach(&id, &file.to_string_lossy(), "You");
        let _ = std::fs::remove_dir_all(&dir);
        Ok(to(result?))
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(match result {
        Ok(v) => {
            publish(&app, true);
            ok(v)
        }
        Err(e) => err(e),
    })
}

#[tauri::command]
fn flushed(app: AppHandle, token: u64, ok: bool) {
    if let Some(tx) = margin(&app).flushes.locked().remove(&token) {
        let _ = tx.send(ok);
    }
}

#[tauri::command]
fn panel_motion(app: AppHandle, step: String, id: u64) {
    match step.as_str() {
        "ready" => motion_ready(&app, id),
        "finished" => motion_finish(&app, id),
        _ => {}
    }
}

#[tauri::command]
fn edge_open(app: AppHandle, window: WebviewWindow) {
    if !window.label().starts_with("edge-") {
        return;
    }
    let display = window.outer_position().ok().and_then(|p| {
        let scale = window.scale_factor().unwrap_or(1.0);
        let (x, y) = (p.x as f64 / scale, p.y as f64 / scale);
        monitors(&app).into_iter().find(|m| x >= m.frame.0 - 1.0 && x < m.frame.0 + m.frame.2 + 1.0 && y >= m.frame.1 && y < m.frame.1 + m.frame.3).map(|m| (m.frame.0 as i32, m.frame.1 as i32))
    });
    show(&app, display);
}

#[tauri::command]
fn edge_side(app: AppHandle) -> String {
    margin(&app).inner.locked().settings.edge.clone()
}

/// The renderer has mounted and is listening: the panel can open now.
#[tauri::command]
fn renderer_ready(app: AppHandle) {
    let pending = {
        let m = margin(&app);
        let mut inner = m.inner.locked();
        if inner.panel_ready {
            return;
        }
        inner.panel_ready = true;
        inner.pending_link.take()
    };
    if smoke() {
        eprintln!("Smoke: renderer loaded");
    }
    // Ordered in from the start, so WebKit draws the page before the first open.
    park(&app, true);
    sync_edge_bars(&app);
    if std::env::args().any(|a| a == "--show-panel") {
        show(&app, None);
    }
    if let Some(link) = pending {
        open_note_link(&app, &link);
    }
}

/// What the smoke harness asks about the native side.
#[tauri::command]
fn panel_status(app: AppHandle) -> Value {
    panel_status_value(&app)
}

fn panel_status_value(app: &AppHandle) -> Value {
    let win = panel(app);
    let behaviour = win.as_ref().and_then(|w| w.ns_window().ok()).map(native::collection_behaviour).unwrap_or(0);
    let edges: Vec<Value> = app.webview_windows().into_iter().filter(|(l, _)| l.starts_with("edge-")).map(|(l, w)| json!({ "label": l, "visible": w.is_visible().unwrap_or(false) })).collect();
    let window = json!({
        "visible": win.as_ref().and_then(|w| w.is_visible().ok()).unwrap_or(false) && !margin(app).motion.locked().parked,
        "ordered": win.as_ref().and_then(|w| w.is_visible().ok()).unwrap_or(false),
        "occlusionVisible": win.as_ref().and_then(|w| w.ns_window().ok()).map(native::occlusion_visible),
        "resizable": win.as_ref().and_then(|w| w.is_resizable().ok()),
        "decorated": win.as_ref().and_then(|w| w.is_decorated().ok()),
        "alwaysOnTop": win.as_ref().and_then(|w| w.is_always_on_top().ok()),
        "allSpaces": behaviour & 1 == 1,
        "hiddenInMissionControl": behaviour & 8 == 8,
        "edges": edges,
        "monitors": monitors(app).len(),
    });
    let m = margin(app);
    let (phase, motion_visible) = {
        let motion = m.motion.locked();
        (format!("{:?}", motion.phase).to_lowercase(), motion.visible)
    };
    let (backend, radius) = {
        let material = m.material.locked();
        (material.backend, material.radius)
    };
    let mut v = window;
    v["phase"] = json!(phase);
    v["motionVisible"] = json!(motion_visible);
    v["backend"] = json!(backend);
    v["radius"] = json!(radius);
    v
}

#[tauri::command]
fn smoke_result(id: u64, value: Value) {
    if smoke() {
        smoke::result(id, value);
    }
}

fn smoke_action(app: &AppHandle, action: &str) {
    if !smoke() {
        return;
    }
    let h = app.clone();
    let action = action.to_string();
    let _ = app.run_on_main_thread(move || match action.as_str() {
        "show" => show(&h, None),
        "hide" => hide(&h),
        "toggle" => toggle(&h),
        "new-note" => new_note(&h),
        "quit" => request_quit(&h),
        _ => {}
    });
}

// ---------- app ----------

fn app_menu(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let item = |id: &str, label: &str, accel: Option<&str>| MenuItem::with_id(app, id, label, true, accel);
    let updates = updater::enabled();
    let margin_menu = Submenu::with_items(
        app,
        "Margin Notes",
        true,
        &[
            &PredefinedMenuItem::about(app, Some("About Margin Notes"), None)?,
            &MenuItem::with_id(app, "check-updates", "Check for Updates…", updates, None::<&str>)?,
            &PredefinedMenuItem::separator(app)?,
            &item("toggle", "Show / hide", Some("CmdOrCtrl+Shift+Space"))?,
            &PredefinedMenuItem::separator(app)?,
            &item("quit", "Quit Margin Notes", Some("CmdOrCtrl+Q"))?,
        ],
    )?;
    let file = Submenu::with_items(app, "File", true, &[&item("new-note", "New Note", Some("CmdOrCtrl+N"))?])?;
    let edit = Submenu::with_items(
        app,
        "Edit",
        true,
        &[
            &item("undo", "Undo", Some("CmdOrCtrl+Z"))?,
            &item("redo", "Redo", Some("Shift+CmdOrCtrl+Z"))?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::cut(app, None)?,
            &PredefinedMenuItem::copy(app, None)?,
            &PredefinedMenuItem::paste(app, None)?,
            &PredefinedMenuItem::select_all(app, None)?,
        ],
    )?;
    let view = Submenu::with_items(
        app,
        "View",
        true,
        &[
            &item("reload", "Reload", Some("CmdOrCtrl+R"))?,
            &item("devtools", "Toggle Developer Tools", Some("Alt+CmdOrCtrl+I"))?,
            &PredefinedMenuItem::separator(app)?,
            &item("zoom-reset", "Actual Size", Some("CmdOrCtrl+0"))?,
            &item("zoom-in", "Zoom In", Some("CmdOrCtrl+Plus"))?,
            &item("zoom-out", "Zoom Out", Some("CmdOrCtrl+-"))?,
        ],
    )?;
    Menu::with_items(app, &[&margin_menu, &file, &edit, &view])
}

fn tray_menu(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    Menu::with_items(
        app,
        &[
            &MenuItem::with_id(app, "toggle", "Show / hide Margin", true, None::<&str>)?,
            &MenuItem::with_id(app, "new-note", "New note", true, None::<&str>)?,
            &MenuItem::with_id(app, "capture", "Capture clipboard", true, None::<&str>)?,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(app, "check-updates", "Check for Updates…", updater::enabled(), None::<&str>)?,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(app, "quit", "Quit Margin", true, None::<&str>)?,
        ],
    )
}

fn zoom(app: &AppHandle, change: Option<f64>) {
    let z = {
        let m = margin(app);
        let mut inner = m.inner.locked();
        inner.zoom = match change {
            None => 1.0,
            Some(d) => (inner.zoom + d).clamp(0.5, 3.0),
        };
        inner.zoom
    };
    if let Some(w) = panel(app) {
        let _ = w.set_zoom(z);
    }
}

fn on_menu(app: &AppHandle, id: &str) {
    match id {
        "toggle" => toggle(app),
        "new-note" => new_note(app),
        "capture" => {
            let h = app.clone();
            std::thread::spawn(move || capture_clipboard(&h));
        }
        "check-updates" => {
            tauri::async_runtime::spawn(updater::check(app.clone(), true));
        }
        "quit" => request_quit(app),
        "undo" | "redo" => {
            let _ = app.emit_to(PANEL, "app:edit-command", id);
        }
        "reload" => {
            if let Some(w) = panel(app) {
                let _ = w.eval("location.reload()");
            }
        }
        "devtools" => {
            if let Some(w) = panel(app) {
                if w.is_devtools_open() {
                    w.close_devtools()
                } else {
                    w.open_devtools()
                }
            }
        }
        "zoom-reset" => zoom(app, None),
        "zoom-in" => zoom(app, Some(0.1)),
        "zoom-out" => zoom(app, Some(-0.1)),
        id if id.starts_with("link-") => {
            let Some((value, path)) = margin(app).inner.locked().link_menu.clone() else { return };
            let result = match id {
                "link-copy" => app.clipboard().write_text(path).map_err(|e| e.to_string()),
                "link-reveal" => open_path(std::path::Path::new(&path), true),
                _ => links::open(&value, id.strip_prefix("link-open-")),
            };
            if let Err(e) = result {
                app.dialog().message(e).title("Could not open document").kind(MessageDialogKind::Error).show(|_| {});
            }
        }
        _ => {}
    }
}

/// Serve `margin://attachment/<id>` images to the webview, as Electron's
/// `protocol.handle('margin')` did. Anything else is not found.
fn attachment_response(app: &AppHandle, uri: &str) -> tauri::http::Response<Vec<u8>> {
    let not_found = |status: u16, text: &str| tauri::http::Response::builder().status(status).header("Content-Type", "text/plain").body(text.as_bytes().to_vec()).unwrap();
    let Ok(url) = url::Url::parse(uri) else { return not_found(404, "Not found") };
    let id = url.path().trim_start_matches('/');
    let (host_ok, path_ok) = (url.host_str() == Some("attachment"), id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'));
    if !host_ok || !path_ok {
        return not_found(404, "Not found");
    }
    match margin(app).store.attachment_path(id) {
        Ok((path, mime)) if mime.starts_with("image/") => match std::fs::read(path) {
            Ok(bytes) => tauri::http::Response::builder().header("Content-Type", mime).header("Content-Security-Policy", "default-src 'none'").header("X-Content-Type-Options", "nosniff").body(bytes).unwrap(),
            Err(_) => not_found(404, "Not found"),
        },
        Ok(_) => not_found(403, "Not an image"),
        Err(_) => not_found(404, "Not found"),
    }
}

/// Links macOS hands a running Margin. Like Electron's open-url, every
/// margin:// link goes to the note opener, which reports one it can't open.
fn handle_links_later(app: &AppHandle, urls: Vec<String>) {
    let notes: Vec<String> = urls.into_iter().filter(|u| u.starts_with("margin://")).collect();
    if notes.is_empty() {
        return;
    }
    let handle = app.clone();
    // Never act inside the link callback: it runs within the event dispatch.
    std::thread::spawn(move || {
        for link in notes {
            let h = handle.clone();
            let _ = handle.run_on_main_thread(move || open_note_link(&h, &link));
        }
    });
}

fn background_loops(app: AppHandle) {
    // The 700 ms notebook poll: MCP and Alfred write while the panel is open.
    let h = app.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(700));
        if margin(&h).inner.locked().quitting {
            return;
        }
        publish(&h, false);
    });
    // Hot edge, display changes and appearance preferences.
    let h = app.clone();
    std::thread::spawn(move || {
        let mut tick = 0u64;
        loop {
            std::thread::sleep(Duration::from_millis(150));
            tick += 1;
            let m = margin(&h);
            if m.inner.locked().quitting {
                return;
            }
            // As Electron's workspace observer did: remember the last other app
            // in front, since clicking the edge tab activates Margin itself first.
            native::track_frontmost();
            hot_edge(&h);
            if tick % 7 == 0 {
                let list = monitors(&h);
                let changed = m.inner.locked().monitors != list;
                if changed {
                    position(&h, None);
                    sync_edge_bars(&h);
                }
                let reduced = native::reduce_transparency();
                let dark = panel(&h).and_then(|w| w.theme().ok()).map(|t| t == Theme::Dark).unwrap_or(false);
                let (appearance_changed, theme_changed) = {
                    let mut inner = m.inner.locked();
                    let a = std::mem::replace(&mut inner.reduced_transparency, reduced) != reduced;
                    let t = std::mem::replace(&mut inner.dark, dark) != dark;
                    (a, t)
                };
                if appearance_changed || theme_changed {
                    render_material(&h, true);
                    let _ = h.emit_to(PANEL, "appearance:preferences", json!({ "reducedTransparency": reduced }));
                }
            }
            if tick % 400 == 0 {
                refresh_vault_later(&h);
            }
        }
    });
}

fn hot_edge(app: &AppHandle) {
    let m = margin(app);
    let (hot, edge, since_hide) = {
        let inner = m.inner.locked();
        (inner.settings.hot_edge && inner.panel_ready, inner.settings.edge.clone(), inner.last_hide.elapsed())
    };
    let open = m.motion.locked().phase != Phase::Closed;
    if !hot || open || since_hide < Duration::from_millis(1500) {
        m.inner.locked().edge_entered = None;
        return;
    }
    let Some((mon, (x, _))) = cursor_monitor(app) else { return };
    let (fx, _, fw, _) = mon.frame;
    let at_edge = if edge == "right" { x >= fx + fw - 2.0 } else { x <= fx + 1.0 };
    let fire = {
        let mut inner = m.inner.locked();
        if !at_edge {
            inner.edge_entered = None;
            false
        } else {
            let entered = *inner.edge_entered.get_or_insert_with(Instant::now);
            let fire = entered.elapsed() >= Duration::from_millis(450);
            if fire {
                inner.edge_entered = None;
            }
            fire
        }
    };
    if fire {
        let h = app.clone();
        let _ = app.run_on_main_thread(move || show(&h, Some((mon.frame.0 as i32, mon.frame.1 as i32))));
    }
}

/// The app config, plus `dangerousInsecureTransportProtocol` only when a valid
/// loopback `MARGIN_UPDATE_FEED` is set: the updater refuses http endpoints in
/// release builds otherwise, so the local feed test could never run.
fn context() -> tauri::Context<tauri::Wry> {
    let mut context = tauri::generate_context!();
    if updater::enabled() && matches!(updater::feed_override(), Some(Ok(_))) {
        if let Some(Value::Object(updater)) = context.config_mut().plugins.0.get_mut("updater") {
            updater.insert("dangerousInsecureTransportProtocol".into(), Value::Bool(true));
        }
    }
    context
}

pub fn run() {
    // A development build keeps its own notebook beside the source, as before.
    if cfg!(debug_assertions) && std::env::var_os("MARGIN_DATA_DIR").is_none() {
        std::env::set_var("MARGIN_DATA_DIR", PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.margin-data"));
    }
    log_panics();
    let store = match Store::open(store::default_data_dir()) {
        Ok(s) => Arc::new(s),
        Err(e) => fatal("Margin could not open your notes", &e.message),
    };
    let state: State = match store.read() {
        Ok(state) => state,
        Err(e) => fatal("Margin could not open your notes", &e.message),
    };
    let margin_state = Margin {
        store,
        inner: Mutex::new(Inner {
            settings: state.settings.clone(),
            vault_palette: state.vault_theme.palette.clone(),
            vault_status: json!({ "connected": false, "checkedAt": null }),
            revision: None,
            stamp: None,
            panel_ready: false,
            quitting: false,
            quit_requested: false,
            display: None,
            edge_entered: None,
            last_hide: Instant::now() - Duration::from_secs(10),
            error_reported: false,
            pending_link: std::env::args().find(|a| a.starts_with("margin://note/")),
            reduced_transparency: native::reduce_transparency(),
            dark: false,
            zoom: 1.0,
            monitors: vec![],
            link_menu: None,
        }),
        motion: Mutex::new(Motion { visible: false, phase: Phase::Closed, id: 0, parked: false, activated: false }),
        material: Mutex::new(Material { suspended: true, backend: "none", ..Default::default() }),
        previews: links::Previews::default(),
        flushes: Mutex::new(HashMap::new()),
        flush_id: AtomicU64::new(0),
        backups: Mutex::new(HashMap::new()),
        vault_busy: Mutex::new(()),
        publish_turn: Mutex::new(()),
        edge_turn: Mutex::new(()),
    };

    let (first_revision, automatic) = (state.revision, state.settings.auto_update_check);
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, argv, _| {
            // As Electron's second-instance: a note link opens the note, and
            // anything else (a plain relaunch, another margin:// link) shows the panel.
            let links: Vec<String> = argv.into_iter().filter(|a| a.starts_with("margin://note/")).collect();
            if links.is_empty() {
                let h = app.clone();
                let _ = app.run_on_main_thread(move || show(&h, None));
            } else {
                handle_links_later(app, links);
            }
        }))
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, event| {
                    if event.state() == ShortcutState::Pressed {
                        toggle(app);
                    }
                })
                .build(),
        )
        .manage(margin_state)
        .register_asynchronous_uri_scheme_protocol("margin", |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            let uri = request.uri().to_string();
            std::thread::spawn(move || responder.respond(attachment_response(&app, &uri)));
        })
        .menu(|app| app_menu(app))
        .on_menu_event(|app, event| on_menu(app, event.id().as_ref()))
        .on_window_event(|window, event| {
            if window.label() != PANEL {
                return;
            }
            let app = window.app_handle();
            match event {
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    if !margin(app).inner.locked().quitting {
                        api.prevent_close();
                        hide(app);
                    }
                }
                tauri::WindowEvent::Focused(true) => {
                    // Clicking back into the open panel makes Margin active again.
                    // An open activates before its slide, so not mid-slide too.
                    if margin(app).motion.locked().phase == Phase::Open {
                        native::activate();
                    }
                    refresh_vault_later(app);
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![call, attach_bytes, flushed, panel_motion, edge_open, edge_side, renderer_ready, panel_status, smoke_result])
        .setup(move |app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            let handle = app.handle().clone();

            let win = WebviewWindowBuilder::new(app, PANEL, WebviewUrl::App("index.html".into()))
                .title("Margin Notes")
                .inner_size(PANEL_WIDTH, 800.0)
                .decorations(false)
                .transparent(true)
                .shadow(true)
                .resizable(false)
                .minimizable(false)
                .maximizable(false)
                .skip_taskbar(true)
                .visible(false)
                .accept_first_mouse(true)
                .disable_drag_drop_handler()
                .on_navigation(app_page)
                .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
                .build()?;
            if let Ok(ptr) = win.ns_window() {
                native::float_everywhere(ptr);
                native::round_corners(ptr);
            }
            let _ = win.with_webview(|webview| {
                native::draw_at_display_rate(webview.inner());
            });
            {
                let m = margin(&handle);
                let mut inner = m.inner.locked();
                inner.dark = win.theme().map(|t| t == Theme::Dark).unwrap_or(false);
                inner.revision = Some(first_revision);
            }
            position(&handle, None);
            apply_settings(&handle);

            let tray_icon = tauri::image::Image::from_bytes(include_bytes!("../../assets/trayTemplate@2x.png"))?;
            TrayIconBuilder::with_id("margin")
                .icon(tray_icon)
                .icon_as_template(true)
                .tooltip("Margin Notes")
                .menu(&tray_menu(&handle)?)
                .show_menu_on_left_click(false)
                // No .on_menu_event here: it joins the same global listener list as
                // Builder::on_menu_event, and every tray item would run twice.
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                        toggle(tray.app_handle());
                    }
                })
                .build(app)?;

            if app.global_shortcut().register(SHORTCUT).is_err() {
                eprintln!("⌘ ⇧ Space is unavailable. Open Margin from the menu bar.");
            }

            let links_handle = handle.clone();
            app.deep_link().on_open_url(move |event| {
                handle_links_later(&links_handle, event.urls().iter().map(|u| u.to_string()).collect());
            });
            if let Ok(Some(urls)) = app.deep_link().get_current() {
                let first = urls.iter().map(|u| u.to_string()).find(|u| u.starts_with("margin://note/"));
                if let Some(link) = first {
                    margin(&handle).inner.locked().pending_link = Some(link);
                }
            }

            updater::set_automatic(&handle, automatic);
            background_loops(handle.clone());
            refresh_vault_later(&handle);
            if smoke() {
                eprintln!("Smoke: storage ready");
                smoke::start(handle.clone());
            }
            Ok(())
        })
        .build(context())
        .unwrap_or_else(|e| fatal("Margin could not start", &e.to_string()));

    app.run(|app, event| match event {
        RunEvent::ExitRequested { api, code, .. } => {
            let quitting = margin(app).inner.locked().quitting;
            // Every quit, ours (⌘Q, the tray) or the system's (AppleScript, the
            // Dock, logout and restart, which arrive with no code), first saves
            // the open note, then exits. The panel never closes, so no request
            // comes from a last window closing.
            let _ = code;
            if !quitting {
                api.prevent_exit();
                request_quit(app);
            }
        }
        RunEvent::Reopen { .. } => show(app, None),
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cursor_finds_its_display_in_points() {
        // A 2x Retina primary at the origin and a 1x display to its right.
        let retina = MonitorBox { frame: (0.0, 0.0, 1512.0, 982.0), work: (0.0, 25.0, 1512.0, 957.0), scale: 2.0 };
        let external = MonitorBox { frame: (1512.0, 0.0, 1920.0, 1080.0), work: (1512.0, 25.0, 1920.0, 1055.0), scale: 1.0 };
        let list = vec![retina, external];
        // tao reports a cursor at point (2000, 500) as pixels scaled by the primary's 2x.
        let (cursor_x, cursor_y) = (4000.0, 1000.0);
        let (m, (x, _)) = pick_monitor(&list, (cursor_x / 2.0, cursor_y / 2.0)).unwrap();
        assert_eq!(m.scale, 1.0, "the external display, not the fallback");
        assert_eq!(x, 2000.0);
    }

    #[test]
    fn only_the_apps_own_pages_can_load() {
        let ok = |u: &str| app_page(&tauri::Url::parse(u).unwrap());
        assert!(ok("tauri://localhost/index.html"));
        assert!(ok("about:blank"));
        assert!(!ok("https://example.com/"));
        assert!(!ok("file:///Users/me/notes.md"));
        assert!(!ok("tauri://elsewhere/"));
        assert!(!ok("margin://attachment/x"));
    }

    #[test]
    fn glass_radius_follows_the_slider() {
        assert_eq!(glass_radius(0.0, false), 0);
        assert_eq!(glass_radius(0.38, false), 24);
        assert_eq!(glass_radius(1.0, false), 48);
        assert_eq!(glass_radius(0.5, true), 0);
    }

    #[test]
    fn connection_commands_quote_paths() {
        let info = connection_info("/Apps/Margin Notes.app/Contents/MacOS/margin-mcp", "/a user's data");
        assert!(info["claude"].as_str().unwrap().contains("--transport stdio --scope user margin --"));
        assert!(info["codex"].as_str().unwrap().contains("'\\''"));
        let desktop: Value = serde_json::from_str(info["claudeDesktop"].as_str().unwrap()).unwrap();
        assert_eq!(desktop["mcpServers"]["margin"]["env"]["MARGIN_DATA_DIR"], "/a user's data");
    }
}
