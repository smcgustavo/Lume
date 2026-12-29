#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(all(windows, any(feature = "servo", feature = "webview2")))]
mod child_window;
mod memory;
mod thumb_cache;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use browser_core::{
    BrowserSettings, BrowserStore, MemorySaverMode, PinStore, SearchEngine, TabId, TabStatus,
    ThemeMode, model::display_title_for_url, normalize_key, resolve_omnibox_input_with_engine,
};
use browser_engine::{
    DownloadState, EngineBackend, EngineEvent, FrameBuffer, KeyInput, PageCursor, PointerButton,
    TabEngineKind, ViewportSize,
};
use slint::winit_030::WinitWindowAccessor;
use slint::{Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode, VecModel};

slint::include_modules!();

/// Combined logical height of toolbar (48px) + tab strip (34px) + divider (1px).
const CHROME_TOP_WITH_TABBAR_LOGICAL_PX: f32 = 83.0;
/// Combined logical height of toolbar (48px) + divider (1px) when the tab bar is hidden (1 tab).
const CHROME_TOP_NO_TABBAR_LOGICAL_PX: f32 = 49.0;

/// Number of pinned-site cards per row on the Start Page.
const PINS_PER_ROW: usize = 4;

#[cfg(windows)]
fn apply_window_corners(window: &BrowserWindow, rounded: bool) {
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWCP_DONOTROUND: i32 = 1;
    const DWMWCP_ROUND: i32 = 2;

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: isize,
            dw_attribute: u32,
            pv_attribute: *const i32,
            cb_attribute: u32,
        ) -> i32;
    }

    if let Some(hwnd) = extract_parent_hwnd(window) {
        let pref = if rounded {
            DWMWCP_ROUND
        } else {
            DWMWCP_DONOTROUND
        };
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &pref,
                std::mem::size_of::<i32>() as u32,
            );
        }
    }
}

#[cfg(not(windows))]
fn apply_window_corners(_window: &BrowserWindow, _rounded: bool) {}

fn map_slint_cursor(cursor: PageCursor) -> i32 {
    match cursor {
        PageCursor::Default => 0,
        PageCursor::Pointer => 1,
        PageCursor::Text => 2,
        PageCursor::Grab => 3,
        PageCursor::Grabbing => 4,
        PageCursor::Wait => 5,
        PageCursor::Crosshair => 6,
        PageCursor::NotAllowed => 7,
    }
}

fn write_bmp_rgba(path: &str, width: u32, height: u32, rgba: &[u8]) {
    let row_bytes = (width as usize) * 3;
    let pad = (4 - (row_bytes % 4)) % 4;
    let pixel_bytes = (row_bytes + pad) * (height as usize);
    let file_size = 54 + pixel_bytes;
    let mut out = Vec::with_capacity(file_size);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&(-(height as i32)).to_le_bytes()); // top-down
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);
    for y in 0..height as usize {
        for x in 0..width as usize {
            let i = (y * width as usize + x) * 4;
            if i + 3 <= rgba.len() {
                out.push(rgba[i + 2]);
                out.push(rgba[i + 1]);
                out.push(rgba[i]);
            }
        }
        out.resize(out.len() + pad, 0);
    }
    let _ = std::fs::write(path, out);
}

fn frame_to_slint_image(frame: &FrameBuffer) -> Image {
    let buffer =
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&frame.rgba, frame.width, frame.height);
    Image::from_rgba8(buffer)
}

fn create_engine() -> Box<dyn EngineBackend> {
    #[cfg(all(windows, feature = "servo", feature = "webview2"))]
    {
        Box::new(browser_engine::hybrid_backend::HybridBackend::new())
    }
    #[cfg(all(feature = "servo", not(all(windows, feature = "webview2"))))]
    {
        Box::new(browser_engine::servo_backend::ServoBackend::new())
    }
    #[cfg(all(windows, feature = "webview2", not(feature = "servo")))]
    {
        Box::new(browser_engine::webview2_backend::WebView2Backend::new())
    }
    #[cfg(not(any(feature = "servo", all(windows, feature = "webview2"))))]
    {
        Box::new(browser_engine::StubBackend::new())
    }
}

struct DownloadRecord {
    id: u64,
    file_name: String,
    path: String,
    state: DownloadState,
    received_bytes: u64,
    total_bytes: Option<u64>,
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn download_state_code(state: DownloadState) -> i32 {
    match state {
        DownloadState::InProgress => 0,
        DownloadState::Paused => 1,
        DownloadState::Completed => 2,
        DownloadState::Canceled => 3,
        DownloadState::Interrupted => 4,
    }
}

fn format_download_status(rec: &DownloadRecord) -> String {
    match rec.state {
        DownloadState::InProgress => match rec.total_bytes {
            Some(total) if total > 0 => {
                let pct = ((rec.received_bytes as f64 / total as f64) * 100.0).clamp(0.0, 100.0);
                format!(
                    "{} / {} · {:.0}%",
                    format_bytes(rec.received_bytes),
                    format_bytes(total),
                    pct
                )
            }
            _ => format!("{} baixados...", format_bytes(rec.received_bytes)),
        },
        DownloadState::Paused => match rec.total_bytes {
            Some(total) if total > 0 => format!(
                "Pausado · {} / {}",
                format_bytes(rec.received_bytes),
                format_bytes(total)
            ),
            _ => format!("Pausado · {}", format_bytes(rec.received_bytes)),
        },
        DownloadState::Completed => {
            let size = rec.total_bytes.unwrap_or(rec.received_bytes);
            if size > 0 {
                format!("Concluído · {}", format_bytes(size))
            } else {
                "Concluído".to_string()
            }
        }
        DownloadState::Canceled => "Cancelado".to_string(),
        DownloadState::Interrupted => "Erro no download".to_string(),
    }
}

fn sync_downloads_ui(
    window: &BrowserWindow,
    records: &[DownloadRecord],
    has_unseen_complete: bool,
) {
    let mut active_count = 0usize;
    let mut known_received = 0u64;
    let mut known_total = 0u64;
    let mut single_known_pct: Option<u32> = None;

    let items: Vec<DownloadItem> = records
        .iter()
        .map(|rec| {
            let (progress, indeterminate) = match rec.total_bytes {
                Some(total) if total > 0 => (
                    (rec.received_bytes as f64 / total as f64).clamp(0.0, 1.0) as f32,
                    false,
                ),
                _ => (0.0, rec.state == DownloadState::InProgress),
            };
            if rec.state == DownloadState::InProgress {
                active_count += 1;
                if let Some(total) = rec.total_bytes.filter(|&t| t > 0) {
                    known_received = known_received.saturating_add(rec.received_bytes);
                    known_total = known_total.saturating_add(total);
                    single_known_pct =
                        Some(((rec.received_bytes as f64 / total as f64) * 100.0).clamp(0.0, 100.0).round() as u32);
                }
            }
            DownloadItem {
                id: rec.id as i32,
                file_name: rec.file_name.clone().into(),
                path: rec.path.clone().into(),
                status_text: format_download_status(rec).into(),
                state_code: download_state_code(rec.state),
                progress,
                indeterminate,
            }
        })
        .collect();

    let overall_progress = if known_total > 0 {
        (known_received as f64 / known_total as f64).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };

    let badge_text = if active_count == 1 {
        single_known_pct
            .map(|p| format!("{p}%"))
            .unwrap_or_else(|| "1".to_string())
    } else if active_count > 1 {
        if known_total > 0 {
            format!("{:.0}%", overall_progress * 100.0)
        } else {
            active_count.to_string()
        }
    } else {
        String::new()
    };

    window.set_downloads(ModelRc::new(VecModel::from(items)));
    window.set_active_downloads_count(active_count as i32);
    window.set_downloads_overall_progress(overall_progress);
    window.set_downloads_badge_text(badge_text.into());
    window.set_downloads_has_unseen_complete(has_unseen_complete);
}

#[cfg(windows)]
fn open_downloaded_file(path: &str) {
    if path.is_empty() {
        return;
    }
    let _ = std::process::Command::new("explorer").arg(path).spawn();
}

#[cfg(not(windows))]
fn open_downloaded_file(_path: &str) {}

#[cfg(windows)]
fn reveal_downloaded_file(path: &str) {
    if path.is_empty() {
        return;
    }
    let _ = std::process::Command::new("explorer")
        .arg(format!("/select,{path}"))
        .spawn();
}

#[cfg(not(windows))]
fn reveal_downloaded_file(_path: &str) {}

fn format_status_label(suspended: usize) -> String {
    match (memory::current_process_ram_mb(), suspended) {
        (Some(mb), 0) => format!("{mb:.0} MB"),
        (Some(mb), n) => format!("{mb:.0} MB · {n}"),
        (None, 0) => String::new(),
        (None, n) => format!("{n} zzz"),
    }
}

/// Returns `Some((x, y, width, height))` in physical pixels once the native window
/// has been realized with non-zero dimensions. Leaves a 1px outer frame when unmaximized
/// so the frameless window's hairline border remains crisp on all 4 sides.
fn compute_child_bounds(window: &BrowserWindow, show_tab_bar: bool) -> Option<(i32, i32, u32, u32)> {
    let phys = window.window().size();
    if phys.width < 64 || phys.height < 120 {
        return None;
    }
    let scale = window.window().scale_factor();
    let border = if window.window().is_maximized() { 0 } else { 1 };
    let top_logical = if show_tab_bar {
        CHROME_TOP_WITH_TABBAR_LOGICAL_PX
    } else {
        CHROME_TOP_NO_TABBAR_LOGICAL_PX
    };
    let top = (top_logical * scale).round() as i32;
    let w = (phys.width as i32 - border * 2).max(1) as u32;
    let h = (phys.height as i32 - top - border).max(1) as u32;
    Some((border, top, w, h))
}

#[cfg(windows)]
fn force_win32_focus(w: &BrowserWindow) {
    unsafe extern "system" {
        fn SetFocus(hwnd: isize) -> isize;
        fn GetFocus() -> isize;
        fn GetCurrentThreadId() -> u32;
        fn GetWindowThreadProcessId(hwnd: isize, lpdw_process_id: *mut u32) -> u32;
        fn AttachThreadInput(id_attach: u32, id_attach_to: u32, f_attach: i32) -> i32;
    }

    if let Some(parent_hwnd) = extract_parent_hwnd(w) {
        unsafe {
            let cur_focus = GetFocus();
            if cur_focus != parent_hwnd {
                let my_tid = GetCurrentThreadId();
                let focus_tid = if cur_focus != 0 {
                    GetWindowThreadProcessId(cur_focus, std::ptr::null_mut())
                } else {
                    0
                };
                if focus_tid != 0 && focus_tid != my_tid {
                    let _ = AttachThreadInput(my_tid, focus_tid, 1);
                    let _ = SetFocus(parent_hwnd);
                    let _ = AttachThreadInput(my_tid, focus_tid, 0);
                } else {
                    let _ = SetFocus(parent_hwnd);
                }
            }
        }
    }
}

#[cfg(not(windows))]
fn force_win32_focus(_w: &BrowserWindow) {}

fn focus_parent_and_address(w: &BrowserWindow) {
    w.window().with_winit_window(|ww| {
        ww.focus_window();
    });
    force_win32_focus(w);
    w.invoke_focus_address();
}

fn map_resize_direction(code: i32) -> Option<slint::winit_030::winit::window::ResizeDirection> {
    use slint::winit_030::winit::window::ResizeDirection;
    match code {
        1 => Some(ResizeDirection::North),
        2 => Some(ResizeDirection::South),
        3 => Some(ResizeDirection::West),
        4 => Some(ResizeDirection::East),
        5 => Some(ResizeDirection::NorthWest),
        6 => Some(ResizeDirection::NorthEast),
        7 => Some(ResizeDirection::SouthWest),
        8 => Some(ResizeDirection::SouthEast),
        _ => None,
    }
}

struct UiAssets {
    favicons: HashMap<TabId, Image>,
    thumbnails: HashMap<String, Image>,
}

impl UiAssets {
    fn new() -> Self {
        Self {
            favicons: HashMap::new(),
            thumbnails: HashMap::new(),
        }
    }
}

fn build_pinned_rows(pins: &PinStore, assets: &UiAssets) -> ModelRc<PinnedRow> {
    let mut items: Vec<PinnedSiteItem> = pins
        .sites
        .iter()
        .map(|s| {
            let key = normalize_key(&s.url);
            let thumb = assets.thumbnails.get(&key).cloned();
            PinnedSiteItem {
                is_add_tile: false,
                title: s.title.clone().into(),
                url: s.url.clone().into(),
                monogram: s.monogram.clone().into(),
                has_thumbnail: thumb.is_some(),
                thumbnail: thumb.unwrap_or_default(),
            }
        })
        .collect();

    // Always append the "+ Pin site" rounded-square card at the end of the grid.
    items.push(PinnedSiteItem {
        is_add_tile: true,
        title: String::new().into(),
        url: String::new().into(),
        monogram: String::new().into(),
        has_thumbnail: false,
        thumbnail: Image::default(),
    });

    let rows: Vec<PinnedRow> = items
        .chunks(PINS_PER_ROW)
        .map(|chunk| PinnedRow {
            items: ModelRc::new(VecModel::from(chunk.to_vec())),
        })
        .collect();

    ModelRc::new(VecModel::from(rows))
}

fn sync_ui(
    window: &BrowserWindow,
    store: &BrowserStore,
    pins: &PinStore,
    assets: &UiAssets,
    settings: &BrowserSettings,
    engine: &dyn EngineBackend,
) {
    let tabs: Vec<TabItem> = store
        .tabs
        .iter()
        .map(|t| {
            let fav = assets.favicons.get(&t.id).cloned();
            TabItem {
                id: t.id.0 as i32,
                title: t.title.clone().into(),
                url: t.url.clone().into(),
                active: t.status == TabStatus::Active,
                suspended: t.status == TabStatus::Suspended,
                loading: t.is_loading,
                muted: t.is_muted,
                playing_audio: t.is_playing_audio,
                is_new_tab: t.is_new_tab(),
                has_favicon: fav.is_some(),
                favicon: fav.unwrap_or_default(),
            }
        })
        .collect();

    let suspended = store.suspended_count();
    window.set_tabs(ModelRc::new(VecModel::from(tabs)));
    window.set_pinned_rows(build_pinned_rows(pins, assets));
    window.set_suspended_count(suspended as i32);
    window.set_status_label(format_status_label(suspended).into());
    window.set_engine_label(engine.name().into());
    window.set_is_maximized(window.window().is_maximized());
    window.set_theme_mode(settings.theme.as_code());
    window.set_memory_saver_mode(settings.memory_saver.as_code());
    window.set_search_engine_mode(settings.search_engine.as_code());
    window.set_show_ram_meter(settings.show_ram_meter);
    window.set_rounded_corners(settings.rounded_corners);

    if let Some(active) = store.active_tab() {
        let is_nt = active.is_new_tab();
        let tab_kind = engine.tab_engine_kind(active.id);
        window.set_active_title(active.title.clone().into());
        window.set_active_url(active.url.clone().into());
        window.set_active_host(
            if is_nt {
                String::new()
            } else {
                display_title_for_url(&active.url)
            }
            .into(),
        );
        window.set_active_is_pinned(!is_nt && pins.is_pinned(&active.url));
        window.set_active_is_muted(!is_nt && active.is_muted);
        window.set_can_toggle_engine(!is_nt && engine.supports_engine_toggle());
        window.set_active_is_compat(!is_nt && tab_kind == TabEngineKind::Compat);
        window.set_active_engine_badge(tab_kind.badge_label().into());
        window.set_is_new_tab(is_nt);
        window.set_address_text(
            if is_nt {
                String::new()
            } else {
                active.url.clone()
            }
            .into(),
        );
        window.set_can_go_back(active.can_go_back());
        window.set_can_go_forward(active.can_go_forward());
    }
}

/// Accumulates wheel deltas and releases them smoothly using frame-rate
/// independent exponential decay (`dt`-based), matching the monitor's Hz.
struct SmoothScroll {
    pending_dx: f64,
    pending_dy: f64,
    x: f32,
    y: f32,
    last_tick: std::time::Instant,
}

impl Default for SmoothScroll {
    fn default() -> Self {
        Self {
            pending_dx: 0.0,
            pending_dy: 0.0,
            x: 0.0,
            y: 0.0,
            last_tick: std::time::Instant::now(),
        }
    }
}

impl SmoothScroll {
    fn push(&mut self, dx: f64, dy: f64, x: f32, y: f32) {
        self.pending_dx += dx * 1.15;
        self.pending_dy += dy * 1.15;
        self.x = x;
        self.y = y;
    }

    fn step(&mut self) -> Option<(f64, f64, f32, f32)> {
        let now = std::time::Instant::now();
        let dt = now
            .duration_since(self.last_tick)
            .as_secs_f64()
            .clamp(0.001, 0.05);
        self.last_tick = now;

        if self.pending_dx.abs() < 0.25 && self.pending_dy.abs() < 0.25 {
            self.pending_dx = 0.0;
            self.pending_dy = 0.0;
            return None;
        }

        const DECAY_RATE: f64 = 16.0;
        let alpha = 1.0 - (-DECAY_RATE * dt).exp();
        let step_x = self.pending_dx * alpha;
        let step_y = self.pending_dy * alpha;
        self.pending_dx -= step_x;
        self.pending_dy -= step_y;
        Some((step_x, step_y, self.x, self.y))
    }
}

#[cfg(all(windows, any(feature = "servo", feature = "webview2")))]
fn extract_parent_hwnd(window: &BrowserWindow) -> Option<isize> {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let mut parent_hwnd: Option<isize> = None;
    window.window().with_winit_window(|ww| {
        if let Ok(handle) = ww.window_handle() {
            if let RawWindowHandle::Win32(win32) = handle.as_raw() {
                parent_hwnd = Some(win32.hwnd.get());
            }
        }
    });
    parent_hwnd
}

#[cfg(all(windows, any(feature = "servo", feature = "webview2")))]
fn try_attach_native_surfaces(
    window: &BrowserWindow,
    engine: &mut dyn EngineBackend,
    bounds: (i32, i32, u32, u32),
) -> Option<child_window::ChildWindow> {
    let parent = extract_parent_hwnd(window)?;
    let (x, y, w, h) = bounds;
    let vp = ViewportSize {
        width: w,
        height: h,
    };
    engine.set_scale_factor(window.window().scale_factor());
    engine.attach_parent_window(parent, y, vp);

    #[cfg(feature = "servo")]
    {
        let child = child_window::ChildWindow::new(parent, x, y, w as i32, h as i32)?;
        engine.attach_surface(child.hwnd(), vp);
        if engine.uses_native_surface() {
            Some(child)
        } else {
            None
        }
    }
    #[cfg(not(feature = "servo"))]
    {
        let _ = x;
        None
    }
}

fn main() -> Result<(), slint::PlatformError> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let window = BrowserWindow::new()?;
    let probe_urls: Vec<String> = if let Ok(multi) = std::env::var("LUME_PROBE_URLS") {
        multi
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    } else if let Ok(single) = std::env::var("LUME_PROBE_URL") {
        let trimmed = single.trim().to_string();
        if trimmed.is_empty() {
            Vec::new()
        } else {
            vec![trimmed]
        }
    } else {
        Vec::new()
    };
    let probe_secs = std::env::var("LUME_PROBE_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok());
    let probe_started = std::time::Instant::now();

    let settings = Rc::new(RefCell::new(BrowserSettings::load_default()));
    let store = Rc::new(RefCell::new(BrowserStore::with_starter_session()));
    // Start straight on the clean Start Page (or `LUME_PROBE_URL(S)` when probing).
    {
        let mut st = store.borrow_mut();
        st.idle_suspend_after = settings.borrow().memory_saver.idle_suspend_after();
        st.tabs.clear();
        st.active_tab = None;
        if probe_urls.is_empty() {
            st.open_tab("about:newtab", None);
        } else {
            for u in &probe_urls {
                st.open_tab(u.as_str(), None);
            }
            for _ in st.evict_lru_background_tabs(settings.borrow().memory_saver.max_live_tabs()) {}
        }
    }

    let pins = Rc::new(RefCell::new(PinStore::load_default()));
    thumb_cache::prune_expired();
    let assets = Rc::new(RefCell::new(UiAssets::new()));
    // Preload today's cached mini thumbnails from disk so the Start Page is instant.
    {
        let mut a = assets.borrow_mut();
        for site in &pins.borrow().sites {
            let key = normalize_key(&site.url);
            if let Some(frame) = thumb_cache::load(&key) {
                a.thumbnails.insert(key, frame_to_slint_image(&frame));
            }
        }
    }
    let engine: Rc<RefCell<Box<dyn EngineBackend>>> = Rc::new(RefCell::new(create_engine()));
    let current_viewport = Rc::new(Cell::new(ViewportSize {
        width: 1260,
        height: 697,
    }));
    let smooth_scroll = Rc::new(RefCell::new(SmoothScroll::default()));

    #[cfg(all(windows, any(feature = "servo", feature = "webview2")))]
    let gpu_child: Rc<RefCell<Option<child_window::ChildWindow>>> = Rc::new(RefCell::new(None));
    let surface_initialized = Rc::new(Cell::new(false));
    let current_top_px = Rc::new(Cell::new(83i32));

    let show_settings = Rc::new(Cell::new(false));
    let show_downloads = Rc::new(Cell::new(false));
    let downloads: Rc<RefCell<Vec<DownloadRecord>>> = Rc::new(RefCell::new(Vec::new()));
    let has_unseen_complete_download = Rc::new(Cell::new(false));

    // Synchronizes mutual exclusion between Slint's Settings/Downloads/Start Page, Servo's GPU child HWND,
    // and on-demand WebView2 Compat child HWNDs so surfaces never overlap or steal input.
    let sync_viewport_visibility = {
        #[cfg(all(windows, any(feature = "servo", feature = "webview2")))]
        let child = gpu_child.clone();
        let settings_open = show_settings.clone();
        let downloads_open = show_downloads.clone();
        move |st: &BrowserStore, eng: &mut dyn EngineBackend| {
            let active_state = if settings_open.get() || downloads_open.get() {
                None
            } else {
                st.active_tab()
                    .filter(|t| !t.is_new_tab())
                    .map(|t| (t.id, eng.tab_engine_kind(t.id)))
            };

            match active_state {
                None => {
                    eng.hide_all_views();
                    #[cfg(all(windows, any(feature = "servo", feature = "webview2")))]
                    if let Some(c) = child.borrow().as_ref() {
                        c.set_visible(false);
                    }
                }
                Some((tab_id, TabEngineKind::Servo)) => {
                    eng.hide_all_views();
                    #[cfg(all(windows, any(feature = "servo", feature = "webview2")))]
                    if let Some(c) = child.borrow().as_ref() {
                        c.set_visible(true);
                    }
                    eng.request_repaint(tab_id);
                }
                Some((tab_id, TabEngineKind::Compat)) => {
                    #[cfg(all(windows, any(feature = "servo", feature = "webview2")))]
                    if let Some(c) = child.borrow().as_ref() {
                        c.set_visible(false);
                    }
                    eng.show_view(tab_id);
                }
            }
        }
    };

    #[cfg(not(all(windows, any(feature = "servo", feature = "webview2"))))]
    surface_initialized.set(true);

    sync_ui(
        &window,
        &store.borrow(),
        &pins.borrow(),
        &assets.borrow(),
        &settings.borrow(),
        engine.borrow().as_ref(),
    );

    // Settings panel toggle & persisted preferences
    {
        let weak = window.as_weak();
        let store = store.clone();
        let engine = engine.clone();
        let show_settings = show_settings.clone();
        let show_downloads = show_downloads.clone();
        let vis = sync_viewport_visibility.clone();
        window.on_toggle_settings(move || {
            let next = !show_settings.get();
            show_settings.set(next);
            if next {
                show_downloads.set(false);
            }
            vis(&store.borrow(), engine.borrow_mut().as_mut());
            if let Some(w) = weak.upgrade() {
                w.set_show_settings(next);
                if next {
                    w.set_show_downloads(false);
                    w.invoke_clear_address_focus();
                }
            }
        });
    }

    // Downloads panel toggle & actions
    {
        let weak = window.as_weak();
        let store = store.clone();
        let engine = engine.clone();
        let show_settings = show_settings.clone();
        let show_downloads = show_downloads.clone();
        let downloads = downloads.clone();
        let unseen = has_unseen_complete_download.clone();
        let vis = sync_viewport_visibility.clone();
        window.on_toggle_downloads(move || {
            let next = !show_downloads.get();
            show_downloads.set(next);
            if next {
                show_settings.set(false);
                unseen.set(false);
            }
            vis(&store.borrow(), engine.borrow_mut().as_mut());
            if let Some(w) = weak.upgrade() {
                w.set_show_downloads(next);
                if next {
                    w.set_show_settings(false);
                    w.invoke_clear_address_focus();
                }
                sync_downloads_ui(&w, &downloads.borrow(), unseen.get());
            }
        });
    }

    {
        let engine = engine.clone();
        window.on_pause_download(move |id| {
            engine.borrow_mut().pause_download(id as u64);
        });
    }

    {
        let engine = engine.clone();
        window.on_resume_download(move |id| {
            engine.borrow_mut().resume_download(id as u64);
        });
    }

    {
        let engine = engine.clone();
        window.on_cancel_download(move |id| {
            engine.borrow_mut().cancel_download(id as u64);
        });
    }

    {
        let downloads = downloads.clone();
        window.on_open_download(move |id| {
            if let Some(rec) = downloads.borrow().iter().find(|r| r.id == id as u64) {
                open_downloaded_file(&rec.path);
            }
        });
    }

    {
        let downloads = downloads.clone();
        window.on_reveal_download(move |id| {
            if let Some(rec) = downloads.borrow().iter().find(|r| r.id == id as u64) {
                reveal_downloaded_file(&rec.path);
            }
        });
    }

    {
        let weak = window.as_weak();
        let downloads = downloads.clone();
        let unseen = has_unseen_complete_download.clone();
        window.on_remove_download(move |id| {
            downloads.borrow_mut().retain(|r| r.id != id as u64);
            if let Some(w) = weak.upgrade() {
                sync_downloads_ui(&w, &downloads.borrow(), unseen.get());
            }
        });
    }

    {
        let weak = window.as_weak();
        let downloads = downloads.clone();
        let unseen = has_unseen_complete_download.clone();
        window.on_clear_completed_downloads(move || {
            downloads.borrow_mut().retain(|r| {
                matches!(r.state, DownloadState::InProgress | DownloadState::Paused)
            });
            if let Some(w) = weak.upgrade() {
                sync_downloads_ui(&w, &downloads.borrow(), unseen.get());
            }
        });
    }

    {
        let weak = window.as_weak();
        let settings = settings.clone();
        window.on_set_theme(move |code| {
            let mode = ThemeMode::from_code(code);
            {
                let mut s = settings.borrow_mut();
                s.theme = mode;
                s.save();
            }
            if let Some(w) = weak.upgrade() {
                w.set_theme_mode(mode.as_code());
            }
        });
    }

    {
        let weak = window.as_weak();
        let store = store.clone();
        let engine = engine.clone();
        let settings = settings.clone();
        let pins = pins.clone();
        let assets = assets.clone();
        window.on_set_memory_saver(move |code| {
            let mode = MemorySaverMode::from_code(code);
            {
                let mut s = settings.borrow_mut();
                s.memory_saver = mode;
                s.save();
            }
            let mut st = store.borrow_mut();
            st.idle_suspend_after = mode.idle_suspend_after();
            let mut eng = engine.borrow_mut();
            for evicted_id in st.evict_lru_background_tabs(mode.max_live_tabs()) {
                eng.destroy_view(evicted_id);
            }
            if let Some(w) = weak.upgrade() {
                sync_ui(&w, &st, &pins.borrow(), &assets.borrow(), &settings.borrow(), eng.as_ref());
            }
        });
    }

    {
        let weak = window.as_weak();
        let settings = settings.clone();
        window.on_set_search_engine(move |code| {
            let eng = SearchEngine::from_code(code);
            {
                let mut s = settings.borrow_mut();
                s.search_engine = eng;
                s.save();
            }
            if let Some(w) = weak.upgrade() {
                w.set_search_engine_mode(eng.as_code());
            }
        });
    }

    {
        let weak = window.as_weak();
        let settings = settings.clone();
        window.on_set_show_ram_meter(move |show| {
            {
                let mut s = settings.borrow_mut();
                s.show_ram_meter = show;
                s.save();
            }
            if let Some(w) = weak.upgrade() {
                w.set_show_ram_meter(show);
            }
        });
    }

    {
        let weak = window.as_weak();
        let settings = settings.clone();
        window.on_set_rounded_corners(move |rounded| {
            {
                let mut s = settings.borrow_mut();
                s.rounded_corners = rounded;
                s.save();
            }
            if let Some(w) = weak.upgrade() {
                w.set_rounded_corners(rounded);
                apply_window_corners(&w, rounded);
            }
        });
    }

    // Frameless window controls (native OS drag + minimize + maximize/restore + close)
    {
        let weak = window.as_weak();
        window.on_claim_window_focus(move || {
            if let Some(w) = weak.upgrade() {
                force_win32_focus(&w);
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_drag_window(move || {
            if let Some(w) = weak.upgrade() {
                w.window().with_winit_window(|ww| {
                    let _ = ww.drag_window();
                });
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_start_resize_window(move |dir_code| {
            if let Some(dir) = map_resize_direction(dir_code) {
                if let Some(w) = weak.upgrade() {
                    w.window().with_winit_window(|ww| {
                        let _ = ww.drag_resize_window(dir);
                    });
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_minimize_window(move || {
            if let Some(w) = weak.upgrade() {
                w.window().set_minimized(true);
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_toggle_maximize(move || {
            if let Some(w) = weak.upgrade() {
                let next = !w.window().is_maximized();
                w.window().set_maximized(next);
                w.set_is_maximized(next);
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_close_window(move || {
            if let Some(w) = weak.upgrade() {
                let _ = w.hide();
            }
        });
    }

    // Pin / Unpin sites for the Start Page
    {
        let weak = window.as_weak();
        let store = store.clone();
        let pins = pins.clone();
        let assets = assets.clone();
        let settings = settings.clone();
        let engine = engine.clone();
        window.on_toggle_pin_active(move || {
            let (id, url, title) = {
                let st = store.borrow();
                let Some(active) = st.active_tab() else {
                    return;
                };
                if active.is_new_tab() {
                    return;
                }
                (active.id, active.url.clone(), active.title.clone())
            };
            let pinned_now = pins.borrow_mut().toggle(&url, Some(&title));
            if pinned_now {
                let key = normalize_key(&url);
                if let Some(frame) = thumb_cache::load(&key) {
                    assets
                        .borrow_mut()
                        .thumbnails
                        .insert(key, frame_to_slint_image(&frame));
                } else {
                    engine.borrow_mut().capture_thumbnail(id, &url);
                }
            } else {
                let key = normalize_key(&url);
                assets.borrow_mut().thumbnails.remove(&key);
                thumb_cache::remove(&key);
            }
            if let Some(w) = weak.upgrade() {
                sync_ui(
                    &w,
                    &store.borrow(),
                    &pins.borrow(),
                    &assets.borrow(),
                    &settings.borrow(),
                    engine.borrow().as_ref(),
                );
            }
        });
    }

    {
        let weak = window.as_weak();
        let store = store.clone();
        let pins = pins.clone();
        let assets = assets.clone();
        let settings = settings.clone();
        let engine = engine.clone();
        window.on_add_pin(move |raw| {
            let resolved =
                resolve_omnibox_input_with_engine(raw.as_str(), settings.borrow().search_engine);
            if resolved != "about:newtab" {
                pins.borrow_mut().pin(&resolved, None);
                if let Some(w) = weak.upgrade() {
                    sync_ui(
                        &w,
                        &store.borrow(),
                        &pins.borrow(),
                        &assets.borrow(),
                        &settings.borrow(),
                        engine.borrow().as_ref(),
                    );
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let store = store.clone();
        let pins = pins.clone();
        let assets = assets.clone();
        let settings = settings.clone();
        let engine = engine.clone();
        window.on_remove_pin(move |url| {
            let key = normalize_key(url.as_str());
            pins.borrow_mut().unpin(url.as_str());
            assets.borrow_mut().thumbnails.remove(&key);
            thumb_cache::remove(&key);
            if let Some(w) = weak.upgrade() {
                sync_ui(
                    &w,
                    &store.borrow(),
                    &pins.borrow(),
                    &assets.borrow(),
                    &settings.borrow(),
                    engine.borrow().as_ref(),
                );
            }
        });
    }

    // Switch active tab between Servo (lean Rust GPU) and Compat (on-demand WebView2)
    {
        let weak = window.as_weak();
        let store = store.clone();
        let pins = pins.clone();
        let assets = assets.clone();
        let settings = settings.clone();
        let engine = engine.clone();
        let vp = current_viewport.clone();
        let vis = sync_viewport_visibility.clone();
        window.on_toggle_tab_engine(move || {
            let Some((tab_id, url, scroll_y)) = store.borrow().active_tab().and_then(|t| {
                if t.is_new_tab() {
                    None
                } else {
                    Some((t.id, t.url.clone(), t.scroll_y))
                }
            }) else {
                return;
            };
            assets.borrow_mut().favicons.remove(&tab_id);
            {
                let mut eng = engine.borrow_mut();
                eng.toggle_tab_engine(tab_id, &url, vp.get(), scroll_y);
                vis(&store.borrow(), eng.as_mut());
            }
            if let Some(w) = weak.upgrade() {
                w.set_has_page_image(false);
                w.set_page_cursor_kind(0);
                sync_ui(
                    &w,
                    &store.borrow(),
                    &pins.borrow(),
                    &assets.borrow(),
                    &settings.borrow(),
                    engine.borrow().as_ref(),
                );
            }
        });
    }

    // Navigate from address/search bar or Start Page
    {
        let weak = window.as_weak();
        let store = store.clone();
        let pins = pins.clone();
        let assets = assets.clone();
        let settings = settings.clone();
        let show_settings = show_settings.clone();
        let show_downloads = show_downloads.clone();
        let engine = engine.clone();
        let vis = sync_viewport_visibility.clone();
        window.on_navigate(move |raw| {
            let resolved =
                resolve_omnibox_input_with_engine(raw.as_str(), settings.borrow().search_engine);
            show_settings.set(false);
            show_downloads.set(false);
            let mut st = store.borrow_mut();
            if let Some(tab_id) = st.navigate_active(resolved.clone()) {
                assets.borrow_mut().favicons.remove(&tab_id);
                let mut eng = engine.borrow_mut();
                if resolved == "about:newtab" {
                    eng.destroy_view(tab_id);
                } else {
                    eng.navigate(tab_id, &resolved);
                }
                vis(&st, eng.as_mut());
            }
            if let Some(w) = weak.upgrade() {
                w.set_show_settings(false);
                w.set_show_downloads(false);
                sync_ui(&w, &st, &pins.borrow(), &assets.borrow(), &settings.borrow(), engine.borrow().as_ref());
            }
        });
    }

    // Back / Forward / Reload
    {
        let weak = window.as_weak();
        let store = store.clone();
        let pins = pins.clone();
        let assets = assets.clone();
        let settings = settings.clone();
        let engine = engine.clone();
        let vis = sync_viewport_visibility.clone();
        window.on_go_back(move || {
            let mut st = store.borrow_mut();
            if let Some((tab_id, url)) = st.go_back() {
                assets.borrow_mut().favicons.remove(&tab_id);
                let mut eng = engine.borrow_mut();
                if url == "about:newtab" {
                    eng.destroy_view(tab_id);
                } else {
                    eng.navigate(tab_id, &url);
                }
                vis(&st, eng.as_mut());
            }
            if let Some(w) = weak.upgrade() {
                sync_ui(&w, &st, &pins.borrow(), &assets.borrow(), &settings.borrow(), engine.borrow().as_ref());
            }
        });
    }

    {
        let weak = window.as_weak();
        let store = store.clone();
        let pins = pins.clone();
        let assets = assets.clone();
        let settings = settings.clone();
        let engine = engine.clone();
        let vis = sync_viewport_visibility.clone();
        window.on_go_forward(move || {
            let mut st = store.borrow_mut();
            if let Some((tab_id, url)) = st.go_forward() {
                assets.borrow_mut().favicons.remove(&tab_id);
                let mut eng = engine.borrow_mut();
                if url == "about:newtab" {
                    eng.destroy_view(tab_id);
                } else {
                    eng.navigate(tab_id, &url);
                }
                vis(&st, eng.as_mut());
            }
            if let Some(w) = weak.upgrade() {
                sync_ui(&w, &st, &pins.borrow(), &assets.borrow(), &settings.borrow(), engine.borrow().as_ref());
            }
        });
    }

    {
        let store = store.clone();
        let engine = engine.clone();
        window.on_reload(move || {
            if let Some(id) = store.borrow().active_tab {
                engine.borrow_mut().reload(id);
            }
        });
    }

    // Shared tab actions (used by both Slint callbacks/shortcuts and WebView2 IPC shortcuts)
    let do_new_tab = {
        let weak = window.as_weak();
        let store = store.clone();
        let pins = pins.clone();
        let assets = assets.clone();
        let settings = settings.clone();
        let show_settings = show_settings.clone();
        let show_downloads = show_downloads.clone();
        let engine = engine.clone();
        let vis = sync_viewport_visibility.clone();
        move || {
            show_settings.set(false);
            show_downloads.set(false);
            let mut st = store.borrow_mut();
            st.open_tab("about:newtab", None);
            {
                let mut eng = engine.borrow_mut();
                for evicted_id in st.evict_lru_background_tabs(settings.borrow().memory_saver.max_live_tabs()) {
                    eng.destroy_view(evicted_id);
                }
                vis(&st, eng.as_mut());
            }
            if let Some(w) = weak.upgrade() {
                w.set_show_settings(false);
                w.set_show_downloads(false);
                w.set_has_page_image(false);
                w.set_page_cursor_kind(0);
                sync_ui(&w, &st, &pins.borrow(), &assets.borrow(), &settings.borrow(), engine.borrow().as_ref());
                focus_parent_and_address(&w);
            }
        }
    };

    let do_close_tab = {
        let weak = window.as_weak();
        let store = store.clone();
        let pins = pins.clone();
        let assets = assets.clone();
        let settings = settings.clone();
        let show_settings = show_settings.clone();
        let show_downloads = show_downloads.clone();
        let engine = engine.clone();
        let vp = current_viewport.clone();
        let vis = sync_viewport_visibility.clone();
        move |tab_id: TabId| {
            show_settings.set(false);
            show_downloads.set(false);
            assets.borrow_mut().favicons.remove(&tab_id);
            let mut st = store.borrow_mut();
            st.close_tab(tab_id);
            let active_is_new_tab = st.active_tab().map(|t| t.is_new_tab()).unwrap_or(false);
            {
                let mut eng = engine.borrow_mut();
                if let Some(active) = st.active_tab() {
                    if !active.is_new_tab() {
                        eng.create_view(active.id, &active.url, vp.get());
                    }
                }
                eng.destroy_view(tab_id);
                vis(&st, eng.as_mut());
            }
            if let Some(w) = weak.upgrade() {
                w.set_show_settings(false);
                w.set_show_downloads(false);
                w.invoke_clear_address_focus();
                sync_ui(&w, &st, &pins.borrow(), &assets.borrow(), &settings.borrow(), engine.borrow().as_ref());
                if active_is_new_tab {
                    focus_parent_and_address(&w);
                }
            }
        }
    };

    let do_activate_tab = {
        let weak = window.as_weak();
        let store = store.clone();
        let pins = pins.clone();
        let assets = assets.clone();
        let settings = settings.clone();
        let show_settings = show_settings.clone();
        let show_downloads = show_downloads.clone();
        let engine = engine.clone();
        let vp = current_viewport.clone();
        let vis = sync_viewport_visibility.clone();
        move |tab_id: TabId| {
            show_settings.set(false);
            show_downloads.set(false);
            let mut st = store.borrow_mut();
            if st.active_tab == Some(tab_id) {
                vis(&st, engine.borrow_mut().as_mut());
                if let Some(w) = weak.upgrade() {
                    w.set_show_settings(false);
                    w.set_show_downloads(false);
                }
                return;
            }
            let was_suspended = st
                .tabs
                .iter()
                .find(|t| t.id == tab_id)
                .map(|t| t.status == TabStatus::Suspended)
                .unwrap_or(false);
            st.activate_tab(tab_id);
            let active_is_new_tab = st.active_tab().map(|t| t.is_new_tab()).unwrap_or(false);

            {
                let mut eng = engine.borrow_mut();
                if let Some(active) = st.active_tab() {
                    if !active.is_new_tab() {
                        if was_suspended {
                            eng.set_pending_scroll_y(active.id, active.scroll_y);
                        }
                        eng.create_view(active.id, &active.url, vp.get());
                    }
                }
                for evicted_id in st.evict_lru_background_tabs(settings.borrow().memory_saver.max_live_tabs()) {
                    eng.destroy_view(evicted_id);
                }
                vis(&st, eng.as_mut());
            }

            if let Some(w) = weak.upgrade() {
                w.set_show_settings(false);
                w.set_show_downloads(false);
                w.set_has_page_image(false);
                w.set_page_cursor_kind(0);
                w.invoke_clear_address_focus();
                sync_ui(&w, &st, &pins.borrow(), &assets.borrow(), &settings.borrow(), engine.borrow().as_ref());
                if active_is_new_tab {
                    focus_parent_and_address(&w);
                }
            }
        }
    };

    let do_cycle_tab = {
        let store = store.clone();
        let activate = do_activate_tab.clone();
        move |delta: i32| {
            let next_id = {
                let st = store.borrow();
                if st.tabs.len() <= 1 {
                    return;
                }
                let cur_idx = st
                    .active_tab
                    .and_then(|aid| st.tabs.iter().position(|t| t.id == aid))
                    .unwrap_or(0) as isize;
                let len = st.tabs.len() as isize;
                let next_idx = ((cur_idx + delta as isize) % len + len) % len;
                st.tabs[next_idx as usize].id
            };
            activate(next_id);
        }
    };

    // Tabs (LRU hot cache + scroll_y restore on wake)
    {
        let f = do_new_tab.clone();
        window.on_new_tab(move || f());
    }

    {
        let f = do_activate_tab.clone();
        window.on_activate_tab(move |id| f(TabId(id as u64)));
    }

    {
        let f = do_close_tab.clone();
        window.on_close_tab(move |id| f(TabId(id as u64)));
    }

    let last_close_shortcut = Rc::new(Cell::new(None::<std::time::Instant>));
    let last_new_shortcut = Rc::new(Cell::new(None::<std::time::Instant>));
    let last_mute_shortcut = Rc::new(Cell::new(None::<std::time::Instant>));

    let do_toggle_mute_tab = {
        let weak = window.as_weak();
        let store = store.clone();
        let pins = pins.clone();
        let assets = assets.clone();
        let settings = settings.clone();
        let engine = engine.clone();
        move |tab_id: TabId| {
            let muted_now = store.borrow_mut().toggle_tab_muted(tab_id);
            if let Some(muted) = muted_now {
                engine.borrow_mut().set_tab_muted(tab_id, muted);
                if let Some(w) = weak.upgrade() {
                    sync_ui(
                        &w,
                        &store.borrow(),
                        &pins.borrow(),
                        &assets.borrow(),
                        &settings.borrow(),
                        engine.borrow().as_ref(),
                    );
                }
            }
        }
    };

    {
        let f = do_toggle_mute_tab.clone();
        window.on_toggle_mute_tab(move |id| f(TabId(id as u64)));
    }

    {
        let store = store.clone();
        let f = do_toggle_mute_tab.clone();
        let last_mute = last_mute_shortcut.clone();
        window.on_toggle_mute_active(move || {
            let now = std::time::Instant::now();
            if last_mute
                .get()
                .is_some_and(|prev| now.duration_since(prev).as_millis() < 200)
            {
                return;
            }
            last_mute.set(Some(now));
            let active_id = store.borrow().active_tab;
            if let Some(id) = active_id {
                f(id);
            }
        });
    }

    {
        let store = store.clone();
        let f = do_close_tab.clone();
        let last_close = last_close_shortcut.clone();
        window.on_close_active_tab(move || {
            let now = std::time::Instant::now();
            if last_close
                .get()
                .is_some_and(|prev| now.duration_since(prev).as_millis() < 250)
            {
                return;
            }
            last_close.set(Some(now));
            let active_id = store.borrow().active_tab;
            if let Some(id) = active_id {
                f(id);
            }
        });
    }

    {
        let f = do_cycle_tab.clone();
        window.on_cycle_tab(move |delta| f(delta));
    }

    // Dynamic viewport resize (software fallback path)
    {
        let store = store.clone();
        let engine = engine.clone();
        let vp = current_viewport.clone();
        window.on_page_resized(move |vw, vh| {
            if engine.borrow().uses_native_surface() {
                return;
            }
            let next = ViewportSize {
                width: vw.round().max(1.0) as u32,
                height: vh.round().max(1.0) as u32,
            };
            if next != vp.get() {
                vp.set(next);
                if let Some(id) = store.borrow().active_tab {
                    engine.borrow_mut().resize(id, next);
                }
            }
        });
    }

    // Software fallback coordinate mapping & input callbacks
    let map_coords = {
        let vp = current_viewport.clone();
        move |x: f32, y: f32, vw: f32, vh: f32| -> (f32, f32) {
            let cur = vp.get();
            let sx = if vw > 1.0 { cur.width as f32 / vw } else { 1.0 };
            let sy = if vh > 1.0 { cur.height as f32 / vh } else { 1.0 };
            (x * sx, y * sy)
        }
    };

    {
        let store = store.clone();
        let engine = engine.clone();
        let map = map_coords.clone();
        window.on_page_pointer_move(move |x, y, vw, vh| {
            if let Some(id) = store.borrow().active_tab {
                let (px, py) = map(x, y, vw, vh);
                engine.borrow_mut().mouse_move(id, px, py);
            }
        });
    }

    {
        let store = store.clone();
        let engine = engine.clone();
        let map = map_coords.clone();
        window.on_page_pointer_button(move |btn, pressed, x, y, vw, vh| {
            if let Some(id) = store.borrow().active_tab {
                let button = match btn {
                    0 => PointerButton::Primary,
                    1 => PointerButton::Auxiliary,
                    _ => PointerButton::Secondary,
                };
                let (px, py) = map(x, y, vw, vh);
                engine
                    .borrow_mut()
                    .mouse_button(id, button, pressed, px, py);
            }
        });
    }

    {
        let scroll = smooth_scroll.clone();
        let map = map_coords;
        window.on_page_scroll(move |dx, dy, x, y, vw, vh| {
            let (px, py) = map(x, y, vw, vh);
            scroll.borrow_mut().push(dx as f64, dy as f64, px, py);
        });
    }

    {
        let store = store.clone();
        let engine = engine.clone();
        window.on_page_key(move |text, pressed, shift, ctrl, alt, meta| {
            if let Some(id) = store.borrow().active_tab {
                engine.borrow_mut().key_event(
                    id,
                    KeyInput {
                        text: text.to_string(),
                        pressed,
                        shift,
                        ctrl,
                        alt,
                        meta,
                    },
                );
            }
        });
    }

    // Pump native GPU input, engine events, smooth scroll, favicons, thumbnails & RAM at monitor Hz
    let monitor_hz = memory::primary_monitor_hz();
    let tick_interval =
        std::time::Duration::from_micros((1_000_000.0 / monitor_hz as f64) as u64);
    tracing::info!(monitor_hz, ?tick_interval, "Frame pump configured");

    let ram_ticks = (monitor_hz as f64 * 1.5).round() as u32;
    let pump_timer = Timer::default();
    {
        let weak = window.as_weak();
        let store = store.clone();
        let pins = pins;
        let assets = assets;
        let settings = settings;
        let engine = engine.clone();
        let scroll = smooth_scroll;
        let vp = current_viewport;
        let top_px = current_top_px;
        let initialized = surface_initialized;
        let vis = sync_viewport_visibility;
        #[cfg(all(windows, any(feature = "servo", feature = "webview2")))]
        let child = gpu_child;
        let tick_counter = Cell::new(0u32);
        let was_scrolling = Cell::new(false);
        let probe_switched = Cell::new(false);
        let action_new_tab = do_new_tab;
        let action_close_tab = do_close_tab;
        let action_cycle_tab = do_cycle_tab;
        let action_toggle_mute = do_toggle_mute_tab;
        let pending_thumb_captures: RefCell<Vec<(std::time::Instant, TabId, String)>> =
            RefCell::new(Vec::new());
        pump_timer.start(TimerMode::Repeated, tick_interval, move || {
            // 0. Lazy-attach native child surfaces once the Slint window has real non-zero bounds.
            if !initialized.get() {
                if let Some(w) = weak.upgrade() {
                    let show_tab_bar = store.borrow().tabs.len() > 1;
                    if let Some(bounds) = compute_child_bounds(&w, show_tab_bar) {
                        initialized.set(true);
                        let init_vp = ViewportSize {
                            width: bounds.2,
                            height: bounds.3,
                        };
                        vp.set(init_vp);
                        top_px.set(bounds.1);

                        #[cfg(all(windows, any(feature = "servo", feature = "webview2")))]
                        {
                            let attached = try_attach_native_surfaces(
                                &w,
                                engine.borrow_mut().as_mut(),
                                bounds,
                            );
                            *child.borrow_mut() = attached;
                        }

                        // If launched with `LUME_PROBE_URL(S)`, instantiate all live non-newtab views
                        // (background live tabs first, active tab last so it displays on top).
                        let initial_tabs: Vec<(TabId, String, bool)> = {
                            let st = store.borrow();
                            let mut list: Vec<(TabId, String, bool)> = st
                                .tabs
                                .iter()
                                .filter(|t| !t.is_new_tab() && t.status != TabStatus::Suspended)
                                .map(|t| (t.id, t.url.clone(), st.active_tab == Some(t.id)))
                                .collect();
                            list.sort_by_key(|(_, _, is_active)| *is_active);
                            list
                        };

                        {
                            let mut eng = engine.borrow_mut();
                            for (tid, turl, is_active) in initial_tabs {
                                tracing::info!(?tid, url = %turl, is_active, "probe: loading initial URL");
                                eng.create_view(tid, &turl, init_vp);
                            }
                            vis(&store.borrow(), eng.as_mut());
                        }

                        sync_ui(
                            &w,
                            &store.borrow(),
                            &pins.borrow(),
                            &assets.borrow(),
                            &settings.borrow(),
                            engine.borrow().as_ref(),
                        );
                        apply_window_corners(&w, settings.borrow().rounded_corners);
                    }
                }
            }

            // Optional automated probe (`LUME_PROBE_SECS` + `LUME_PROBE_URL` / `LUME_PROBE_URLS`).
            if let Some(limit_secs) = probe_secs {
                let elapsed = probe_started.elapsed().as_secs();
                // Mid-probe multi-tab switch check: switch active tab halfway through to verify
                // live multi-tab switching + visibility handoff under load!
                if !probe_switched.get() && limit_secs >= 8 && elapsed >= limit_secs / 2 {
                    probe_switched.set(true);
                    let next_tab = {
                        let st = store.borrow();
                        if st.tabs.len() >= 2 {
                            st.tabs
                                .iter()
                                .find(|t| Some(t.id) != st.active_tab)
                                .map(|t| t.id)
                        } else {
                            None
                        }
                    };
                    if let Some(target_id) = next_tab {
                        tracing::info!(?target_id, "probe: switching active tab mid-run");
                        let mut st = store.borrow_mut();
                        st.activate_tab(target_id);
                        {
                            let mut eng = engine.borrow_mut();
                            if let Some(active) = st.active_tab() {
                                if !active.is_new_tab() {
                                    eng.create_view(active.id, &active.url, vp.get());
                                }
                            }
                            for evicted_id in st.evict_lru_background_tabs(settings.borrow().memory_saver.max_live_tabs()) {
                                eng.destroy_view(evicted_id);
                            }
                            vis(&st, eng.as_mut());
                        }
                        if let Some(w) = weak.upgrade() {
                            sync_ui(
                                &w,
                                &st,
                                &pins.borrow(),
                                &assets.borrow(),
                                &settings.borrow(),
                                engine.borrow().as_ref(),
                            );
                        }
                    }
                }

                if elapsed >= limit_secs.saturating_sub(4) && elapsed < limit_secs {
                    if let Some(active) = store.borrow().active_tab() {
                        if !active.is_new_tab() {
                            if let Ok(path) = std::env::var("LUME_PROBE_BMP") {
                                if !path.is_empty() && !std::path::Path::new(&path).exists() {
                                    engine.borrow_mut().capture_thumbnail(active.id, &active.url);
                                }
                            }
                        }
                    }
                }
                if probe_started.elapsed() >= std::time::Duration::from_secs(limit_secs) {
                    let st = store.borrow();
                    let eng = engine.borrow();
                    let ram = memory::current_process_ram_mb().unwrap_or(0.0);
                    for tab in &st.tabs {
                        let kind = eng.tab_engine_kind(tab.id).badge_label();
                        tracing::info!(
                            tab_id = tab.id.0,
                            engine = kind,
                            status = ?tab.status,
                            url = %tab.url,
                            title = %tab.title,
                            loading = tab.is_loading,
                            "probe: tab summary"
                        );
                    }
                    if let Some(active) = st.active_tab() {
                        tracing::info!(
                            url = %active.url,
                            title = %active.title,
                            loading = active.is_loading,
                            ram_mb = format_args!("{ram:.1}"),
                            "probe: complete"
                        );
                    }
                    std::process::exit(0);
                }
            }

            // 1. Keep native child HWNDs (Servo GPU & Compat WebView2) & DPI synced with Slint bounds.
            #[cfg(all(windows, any(feature = "servo", feature = "webview2")))]
            if let Some(w) = weak.upgrade() {
                let show_tab_bar = store.borrow().tabs.len() > 1;
                if let Some((x, y, width, height)) = compute_child_bounds(&w, show_tab_bar) {
                    engine
                        .borrow_mut()
                        .set_scale_factor(w.window().scale_factor());
                    let next_vp = ViewportSize { width, height };
                    if next_vp != vp.get() || y != top_px.get() {
                        vp.set(next_vp);
                        top_px.set(y);
                        engine.borrow_mut().set_viewport_bounds(y, next_vp);
                        if let Some(c) = child.borrow().as_ref() {
                            c.set_bounds(x, y, width as i32, height as i32);
                        }
                        if let Some(id) = store.borrow().active_tab {
                            engine.borrow_mut().resize(id, next_vp);
                        }
                    }
                }
            }

            // 2. Drain native Win32 input events from Servo's GPU child viewport.
            #[cfg(all(windows, any(feature = "servo", feature = "webview2")))]
            {
                let active_id = store.borrow().active_tab;
                if let Some(id) = active_id {
                    for ev in child_window::drain_child_events() {
                        match ev {
                            child_window::ChildInputEvent::Expose => {
                                engine.borrow_mut().request_repaint(id);
                            }
                            child_window::ChildInputEvent::StartResize(dir_code) => {
                                if let (Some(dir), Some(w)) =
                                    (map_resize_direction(dir_code), weak.upgrade())
                                {
                                    w.window().with_winit_window(|ww| {
                                        let _ = ww.drag_resize_window(dir);
                                    });
                                }
                            }
                            child_window::ChildInputEvent::MouseMove { x, y } => {
                                engine.borrow_mut().mouse_move(id, x, y);
                            }
                            child_window::ChildInputEvent::MouseButton {
                                button,
                                pressed,
                                x,
                                y,
                            } => {
                                engine.borrow_mut().mouse_button(id, button, pressed, x, y);
                            }
                            child_window::ChildInputEvent::Wheel { dx, dy, x, y } => {
                                scroll.borrow_mut().push(dx, dy, x, y);
                            }
                            child_window::ChildInputEvent::Key { text, pressed } => {
                                engine.borrow_mut().key_event(
                                    id,
                                    KeyInput {
                                        text,
                                        pressed,
                                        shift: false,
                                        ctrl: false,
                                        alt: false,
                                        meta: false,
                                    },
                                );
                            }
                        }
                    }
                }
            }

            // 3. Smooth scroll tick (dt-based for 60–360 Hz) + save scroll_y when settled.
            if let Some((dx, dy, x, y)) = scroll.borrow_mut().step() {
                was_scrolling.set(true);
                if let Some(id) = store.borrow().active_tab {
                    engine.borrow_mut().wheel_scroll(id, dx, dy, x, y);
                }
            } else if was_scrolling.replace(false) {
                if let Some(id) = store.borrow().active_tab {
                    engine.borrow_mut().poll_scroll_y(id);
                }
            }

            // 4. Periodically refresh live RAM readout (~every 1.5s).
            let tick = tick_counter.get().wrapping_add(1);
            tick_counter.set(tick);
            if ram_ticks > 0 && tick % ram_ticks == 0 {
                if let Some(w) = weak.upgrade() {
                    let suspended = store.borrow().suspended_count();
                    w.set_status_label(format_status_label(suspended).into());
                }
            }

            // 4b. Trigger any due delayed thumbnail captures once the page has had a moment to paint.
            {
                let now = std::time::Instant::now();
                let mut due = Vec::new();
                pending_thumb_captures.borrow_mut().retain(|(when, tid, url)| {
                    if *when <= now {
                        due.push((*tid, url.clone()));
                        false
                    } else {
                        true
                    }
                });
                let active_id = store.borrow().active_tab;
                for (tid, url) in due {
                    let key = normalize_key(&url);
                    if active_id == Some(tid) && !thumb_cache::is_fresh(&key) {
                        engine.borrow_mut().capture_thumbnail(tid, &url);
                    }
                }
            }

            // 5. Pump Servo & Compat events.
            let events = engine.borrow_mut().spin_event_loop();
            if events.is_empty() {
                return;
            }

            let mut ui_dirty = false;
            let mut downloads_dirty = false;
            let mut viewport_dirty = false;
            let mut active_frame_ready = false;
            let mut clear_url_focus = false;
            let mut shortcut_new_tab = false;
            let mut shortcut_close_tab = false;
            let mut shortcut_toggle_mute = false;
            let mut shortcut_cycle_delta: Option<i32> = None;
            let mut new_cursor = None;
            let mut thumbs_to_capture: Vec<(TabId, String)> = Vec::new();
            let mut tabs_to_open: Vec<String> = Vec::new();

            {
                let mut st = store.borrow_mut();
                let active_id = st.active_tab;
                for event in events {
                    match event {
                        EngineEvent::TitleChanged { tab_id, title } => {
                            st.set_tab_title(tab_id, title);
                            ui_dirty = true;
                        }
                        EngineEvent::UrlChanged { tab_id, url } => {
                            if let Some(tab) = st.tabs.iter_mut().find(|t| t.id == tab_id) {
                                tab.url = url;
                                ui_dirty = true;
                            }
                        }
                        EngineEvent::LoadStateChanged { tab_id, loading } => {
                            st.set_tab_loading(tab_id, loading);
                            if !loading {
                                if let Some(tab) = st.tabs.iter().find(|t| t.id == tab_id) {
                                    if let Some(pin_url) = pins.borrow().matching_pin_url(&tab.url) {
                                        let key = normalize_key(&pin_url);
                                        if !thumb_cache::is_fresh(&key) {
                                            thumbs_to_capture.push((tab_id, pin_url));
                                        }
                                    }
                                }
                            }
                            ui_dirty = true;
                        }
                        EngineEvent::AudioStateChanged { tab_id, playing } => {
                            st.set_tab_playing_audio(tab_id, playing);
                            ui_dirty = true;
                        }
                        EngineEvent::DownloadStarted {
                            id,
                            file_name,
                            path,
                            url: _,
                            total_bytes,
                        } => {
                            let mut list = downloads.borrow_mut();
                            list.insert(
                                0,
                                DownloadRecord {
                                    id,
                                    file_name,
                                    path,
                                    state: DownloadState::InProgress,
                                    received_bytes: 0,
                                    total_bytes,
                                },
                            );
                            downloads_dirty = true;
                        }
                        EngineEvent::DownloadProgress {
                            id,
                            received_bytes,
                            total_bytes,
                        } => {
                            let mut list = downloads.borrow_mut();
                            if let Some(rec) = list.iter_mut().find(|r| r.id == id) {
                                rec.received_bytes = received_bytes;
                                if total_bytes.is_some() {
                                    rec.total_bytes = total_bytes;
                                }
                                downloads_dirty = true;
                            }
                        }
                        EngineEvent::DownloadStateChanged {
                            id,
                            state,
                            received_bytes,
                            total_bytes,
                            path,
                        } => {
                            let mut list = downloads.borrow_mut();
                            if let Some(rec) = list.iter_mut().find(|r| r.id == id) {
                                rec.state = state;
                                rec.received_bytes = received_bytes;
                                if total_bytes.is_some() {
                                    rec.total_bytes = total_bytes;
                                }
                                if !path.is_empty() {
                                    rec.path = path;
                                }
                                if state == DownloadState::Completed && !show_downloads.get() {
                                    has_unseen_complete_download.set(true);
                                }
                                downloads_dirty = true;
                            }
                        }
                        EngineEvent::CursorChanged { tab_id, cursor } => {
                            if active_id == Some(tab_id) {
                                new_cursor = Some(cursor);
                            }
                        }
                        EngineEvent::ScrollPositionChanged { tab_id, scroll_y } => {
                            st.set_tab_scroll_y(tab_id, scroll_y);
                        }
                        EngineEvent::FaviconChanged { tab_id, image } => {
                            assets
                                .borrow_mut()
                                .favicons
                                .insert(tab_id, frame_to_slint_image(&image));
                            ui_dirty = true;
                        }
                        EngineEvent::ThumbnailCaptured {
                            tab_id: _,
                            url,
                            image,
                        } => {
                            if let Ok(path) = std::env::var("LUME_PROBE_BMP") {
                                if !path.is_empty() {
                                    write_bmp_rgba(&path, image.width, image.height, &image.rgba);
                                }
                            }
                            let key = normalize_key(&url);
                            thumb_cache::save(&key, &image);
                            assets
                                .borrow_mut()
                                .thumbnails
                                .insert(key, frame_to_slint_image(&image));
                            ui_dirty = true;
                        }
                        EngineEvent::OpenNewTab { url } => {
                            tabs_to_open.push(url);
                        }
                        EngineEvent::ClearUrlFocus => {
                            clear_url_focus = true;
                        }
                        EngineEvent::ShortcutNewTab => {
                            shortcut_new_tab = true;
                        }
                        EngineEvent::ShortcutCloseTab => {
                            shortcut_close_tab = true;
                        }
                        EngineEvent::ShortcutToggleMute => {
                            shortcut_toggle_mute = true;
                        }
                        EngineEvent::ShortcutCycleTab { delta } => {
                            shortcut_cycle_delta = Some(delta);
                        }
                        EngineEvent::FrameReady { tab_id } => {
                            if active_id == Some(tab_id) {
                                active_frame_ready = true;
                            }
                        }
                        EngineEvent::Crashed { tab_id, reason } => {
                            tracing::error!(?tab_id, %reason, "Tab crashed — recovering");
                            if !engine.borrow().supports_engine_toggle() {
                                st.set_tab_title(tab_id, "Tab crashed");
                            }
                            viewport_dirty = true;
                            ui_dirty = true;
                        }
                    }
                }
            }

            if !tabs_to_open.is_empty() {
                let mut st = store.borrow_mut();
                let mut eng = engine.borrow_mut();
                for url in tabs_to_open {
                    let new_id = st.open_tab(&url, None);
                    eng.create_view(new_id, &url, vp.get());
                    for evicted_id in st.evict_lru_background_tabs(settings.borrow().memory_saver.max_live_tabs()) {
                        eng.destroy_view(evicted_id);
                    }
                }
                viewport_dirty = true;
                ui_dirty = true;
            }

            if viewport_dirty {
                vis(&store.borrow(), engine.borrow_mut().as_mut());
            }

            if !thumbs_to_capture.is_empty() {
                let capture_at =
                    std::time::Instant::now() + std::time::Duration::from_millis(600);
                let mut pending = pending_thumb_captures.borrow_mut();
                for (tab_id, url) in thumbs_to_capture {
                    let key = normalize_key(&url);
                    if !pending
                        .iter()
                        .any(|(_, tid, u)| *tid == tab_id && normalize_key(u) == key)
                    {
                        pending.push((capture_at, tab_id, url));
                    }
                }
            }

            if let Some(w) = weak.upgrade() {
                if clear_url_focus {
                    w.invoke_clear_address_focus();
                }
                if let Some(cursor) = new_cursor {
                    w.set_page_cursor_kind(map_slint_cursor(cursor));
                    #[cfg(all(windows, any(feature = "servo", feature = "webview2")))]
                    child_window::ChildWindow::set_cursor(cursor);
                }
                if ui_dirty {
                    sync_ui(
                        &w,
                        &store.borrow(),
                        &pins.borrow(),
                        &assets.borrow(),
                        &settings.borrow(),
                        engine.borrow().as_ref(),
                    );
                }
                if downloads_dirty {
                    sync_downloads_ui(
                        &w,
                        &downloads.borrow(),
                        has_unseen_complete_download.get(),
                    );
                }
                if active_frame_ready && !engine.borrow().uses_native_surface() {
                    if let Some(active_id) = store.borrow().active_tab {
                        if let Some(frame) = engine.borrow_mut().take_frame(active_id) {
                            w.set_page_image(frame_to_slint_image(&frame));
                            w.set_has_page_image(true);
                        }
                    }
                }
            }

            if shortcut_new_tab {
                let now = std::time::Instant::now();
                let allowed = last_new_shortcut
                    .get()
                    .is_none_or(|prev| now.duration_since(prev).as_millis() >= 250);
                if allowed {
                    last_new_shortcut.set(Some(now));
                    action_new_tab();
                }
            } else if shortcut_close_tab {
                let now = std::time::Instant::now();
                let allowed = last_close_shortcut
                    .get()
                    .is_none_or(|prev| now.duration_since(prev).as_millis() >= 250);
                if allowed {
                    last_close_shortcut.set(Some(now));
                    let active_id = store.borrow().active_tab;
                    if let Some(id) = active_id {
                        action_close_tab(id);
                    }
                }
            } else if shortcut_toggle_mute {
                let now = std::time::Instant::now();
                let allowed = last_mute_shortcut
                    .get()
                    .is_none_or(|prev| now.duration_since(prev).as_millis() >= 200);
                if allowed {
                    last_mute_shortcut.set(Some(now));
                    let active_id = store.borrow().active_tab;
                    if let Some(id) = active_id {
                        action_toggle_mute(id);
                    }
                }
            } else if let Some(delta) = shortcut_cycle_delta {
                action_cycle_tab(delta);
            }
        });
    }

    window.run()
}
