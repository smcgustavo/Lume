//! On-demand WebView2 compatibility backend (`--features webview2` on Windows).
//!
//! Zero startup overhead: no WebView2 environment or browser process is created until
//! a tab actually requests `Compat` mode (e.g. YouTube MSE/EME video, Instagram, DRM,
//! or manual toolbar toggle). When the tab hibernates or closes, dropping `wry::WebView`
//! tears down the controller and releases its memory back to the OS.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::num::NonZeroIsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use browser_core::TabId;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_CANCELED,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_PAUSED,
    COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED, COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED,
    COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG, COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN,
    COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN, ICoreWebView2_15, ICoreWebView2_4,
    ICoreWebView2_8, ICoreWebView2DownloadOperation,
};
use webview2_com::{
    AcceleratorKeyPressedEventHandler, BytesReceivedChangedEventHandler,
    CapturePreviewCompletedHandler, DownloadStartingEventHandler, FaviconChangedEventHandler,
    GetFaviconCompletedHandler, IsDocumentPlayingAudioChangedEventHandler,
    StateChangedEventHandler,
};
use windows::Win32::System::Com::{CoTaskMemFree, IStream, STREAM_SEEK_SET};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_CONTROL, VK_M, VK_MENU, VK_SHIFT, VK_T, VK_TAB, VK_W,
};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows_core::{BOOL, Interface, PWSTR};
use wry::dpi::{PhysicalPosition, PhysicalSize};
use wry::raw_window_handle::{
    HandleError, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle,
};
use wry::{
    MemoryUsageLevel, NewWindowResponse, PageLoadEvent, Rect, WebContext, WebView, WebViewBuilder,
    WebViewBuilderExtWindows, WebViewExtWindows,
};

use crate::{
    DownloadState, EngineBackend, EngineEvent, FrameBuffer, TabEngineKind, ViewportSize,
    downsample_rgba,
};

static NEXT_DOWNLOAD_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static ACTIVE_DOWNLOADS: RefCell<HashMap<u64, ICoreWebView2DownloadOperation>> =
        RefCell::new(HashMap::new());
}

unsafe fn take_pwstr(ptr: PWSTR) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let s = unsafe { ptr.to_string() }.unwrap_or_default();
    unsafe { CoTaskMemFree(Some(ptr.0 as *const core::ffi::c_void)) };
    s
}

fn file_name_from_path_or_url(path: &str, url: &str) -> String {
    if !path.is_empty() {
        if let Some(name) = Path::new(path).file_name().and_then(|n| n.to_str()) {
            if !name.is_empty() {
                return name.to_string();
            }
        }
    }
    if let Ok(parsed) = url::Url::parse(url) {
        if let Some(seg) = parsed.path_segments().and_then(|mut s| s.next_back()) {
            if !seg.is_empty() {
                return seg.to_string();
            }
        }
    }
    "download".to_string()
}

/// Telemetry, focus handoff, and browser shortcut script injected into Compat views.
const COMPAT_INIT_SCRIPT: &str = r#"
(function() {
  if (window.__lumeCompatHooked) return;
  window.__lumeCompatHooked = true;
  const post = (msg) => {
    try {
      if (window.ipc && window.ipc.postMessage) {
        window.ipc.postMessage(msg);
      }
    } catch (_) {}
  };

  // Clear Slint URL bar focus whenever the user clicks inside the page.
  window.addEventListener('pointerdown', () => {
    post('blur-url');
  }, { capture: true, passive: true });

  // Global browser shortcuts inside WebView2 (works even when typing or in iframes).
  window.addEventListener('keydown', (e) => {
    if (!e.ctrlKey || e.altKey || e.metaKey || e.repeat) return;
    const key = (e.key || '').toLowerCase();
    if (key === 't' && !e.shiftKey) {
      e.preventDefault();
      e.stopPropagation();
      post('shortcut:new-tab');
    } else if (key === 'w' && !e.shiftKey) {
      e.preventDefault();
      e.stopPropagation();
      post('shortcut:close-tab');
    } else if (key === 'm' && !e.shiftKey) {
      e.preventDefault();
      e.stopPropagation();
      post('shortcut:toggle-mute');
    } else if (e.key === 'Tab' || e.code === 'Tab') {
      e.preventDefault();
      e.stopPropagation();
      post(e.shiftKey ? 'shortcut:prev-tab' : 'shortcut:next-tab');
    }
  }, { capture: true });

  if (window !== window.top) return;

  let scrollTimer = null;
  window.addEventListener('scroll', () => {
    if (scrollTimer !== null) return;
    scrollTimer = setTimeout(() => {
      scrollTimer = null;
      post('scroll:' + Math.round(window.scrollY || 0));
    }, 120);
  }, { passive: true });

  let lastHref = location.href;
  const checkUrl = () => {
    if (location.href !== lastHref) {
      lastHref = location.href;
      post('url:' + lastHref);
    }
  };
  const wrap = (fn) => function() {
    const ret = fn.apply(this, arguments);
    checkUrl();
    return ret;
  };
  history.pushState = wrap(history.pushState);
  history.replaceState = wrap(history.replaceState);
  window.addEventListener('popstate', checkUrl);
  window.addEventListener('hashchange', checkUrl);
  window.addEventListener('DOMContentLoaded', () => {
    const mse = typeof MediaSource !== 'undefined'
      && MediaSource.isTypeSupported('video/mp4; codecs="avc1.42E01E"');
    post('media:' + (mse ? 'mse-h264-ready' : 'basic'));
  }, { once: true });
})();
"#;

struct Win32ParentHandle {
    hwnd: NonZeroIsize,
}

impl HasWindowHandle for Win32ParentHandle {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let raw = RawWindowHandle::Win32(Win32WindowHandle::new(self.hwnd));
        // SAFETY: `self.hwnd` is the live top-level Slint/winit Win32 HWND.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

struct CompatViewEntry {
    webview: WebView,
    viewport: ViewportSize,
    top_px: i32,
}

pub struct WebView2Backend {
    parent_hwnd: Option<NonZeroIsize>,
    top_px: i32,
    viewport: ViewportSize,
    /// Lazily initialized only when the first Compat tab is opened!
    web_context: Option<WebContext>,
    views: HashMap<TabId, CompatViewEntry>,
    muted_tabs: HashSet<TabId>,
    events: Arc<Mutex<Vec<EngineEvent>>>,
    pending_scroll_restore: Arc<Mutex<HashMap<TabId, f32>>>,
}

fn read_istream_all(stream: &IStream) -> Option<Vec<u8>> {
    unsafe {
        stream.Seek(0, STREAM_SEEK_SET, None).ok()?;
        let mut out = Vec::with_capacity(64 * 1024);
        let mut buf = [0u8; 16 * 1024];
        loop {
            let mut read = 0u32;
            let hr = stream.Read(
                buf.as_mut_ptr() as *mut core::ffi::c_void,
                buf.len() as u32,
                Some(&mut read),
            );
            if hr.is_err() {
                return None;
            }
            if read == 0 {
                break;
            }
            out.extend_from_slice(&buf[..read as usize]);
        }
        Some(out)
    }
}

fn decode_png_rgba(png_bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let buf_size = reader.output_buffer_size()?;
    let mut raw = vec![0u8; buf_size];
    let info = reader.next_frame(&mut raw).ok()?;
    let sw = info.width;
    let sh = info.height;
    if sw == 0 || sh == 0 {
        return None;
    }
    let data = &raw[..info.buffer_size()];
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => data.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((sw * sh * 4) as usize);
            for px in data.chunks_exact(3) {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((sw * sh * 4) as usize);
            for px in data.chunks_exact(2) {
                out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((sw * sh * 4) as usize);
            for &g in data {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::Indexed => return None,
    };
    Some((sw, sh, rgba))
}

fn decode_png_to_thumbnail(png_bytes: &[u8]) -> Option<FrameBuffer> {
    let (sw, sh, rgba) = decode_png_rgba(png_bytes)?;
    let target_ratio = 16.0 / 10.0;
    let crop_h = ((sw as f32 / target_ratio).round() as u32).min(sh).max(1);
    let cropped_len = (sw * crop_h * 4) as usize;
    Some(downsample_rgba(
        &rgba[..cropped_len.min(rgba.len())],
        sw,
        crop_h,
        320,
        200,
    ))
}

fn decode_png_to_favicon(png_bytes: &[u8]) -> Option<FrameBuffer> {
    let (sw, sh, rgba) = decode_png_rgba(png_bytes)?;
    let max_dim = 32u32;
    if sw <= max_dim && sh <= max_dim {
        Some(FrameBuffer {
            width: sw,
            height: sh,
            rgba,
        })
    } else {
        let scale = max_dim as f32 / sw.max(sh) as f32;
        let dw = (sw as f32 * scale).round().max(1.0) as u32;
        let dh = (sh as f32 * scale).round().max(1.0) as u32;
        Some(downsample_rgba(&rgba, sw, sh, dw, dh))
    }
}

impl WebView2Backend {
    pub fn new() -> Self {
        Self {
            parent_hwnd: None,
            top_px: 83,
            viewport: ViewportSize {
                width: 1260,
                height: 697,
            },
            web_context: None,
            views: HashMap::new(),
            muted_tabs: HashSet::new(),
            events: Arc::new(Mutex::new(Vec::new())),
            pending_scroll_restore: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn active_view_count(&self) -> usize {
        self.views.len()
    }

    pub fn has_view(&self, tab_id: TabId) -> bool {
        self.views.contains_key(&tab_id)
    }

    fn make_rect(top_px: i32, viewport: ViewportSize) -> Rect {
        Rect {
            position: PhysicalPosition::new(0, top_px).into(),
            size: PhysicalSize::new(viewport.width.max(1), viewport.height.max(1)).into(),
        }
    }

    fn ensure_web_context(&mut self) -> &mut WebContext {
        self.web_context.get_or_insert_with(|| {
            let data_dir = webview2_profile_dir();
            if let Some(ref dir) = data_dir {
                let _ = std::fs::create_dir_all(dir);
                clear_history_in_dir(dir);
            }
            tracing::info!(?data_dir, "Initializing on-demand WebView2 context");
            WebContext::new(data_dir)
        })
    }

    fn push_event(queue: &Arc<Mutex<Vec<EngineEvent>>>, ev: EngineEvent) {
        if let Ok(mut q) = queue.lock() {
            q.push(ev);
        }
    }
}

fn webview2_profile_dir() -> Option<PathBuf> {
    std::env::var("LOCALAPPDATA")
        .ok()
        .map(|local| PathBuf::from(local).join("Lume").join("webview2_profile"))
}

fn clear_history_in_dir(profile_dir: &Path) {
    let default_dir = profile_dir.join("EBWebView").join("Default");
    for name in [
        "History",
        "History-journal",
        "History-wal",
        "History-shm",
        "Visited Links",
    ] {
        let target = default_dir.join(name);
        if target.exists() {
            match std::fs::remove_file(&target) {
                Ok(()) => tracing::info!(path = %target.display(), "cleared WebView2 history file"),
                Err(err) => {
                    tracing::debug!(path = %target.display(), ?err, "could not remove WebView2 history file yet")
                }
            }
        }
    }
}

/// Removes Chromium/WebView2 browsing history files while keeping cookies, logins, and cache.
pub fn clear_webview2_history_files() {
    if let Some(dir) = webview2_profile_dir() {
        clear_history_in_dir(&dir);
    }
}

impl Drop for WebView2Backend {
    fn drop(&mut self) {
        self.views.clear();
        self.web_context.take();
        clear_webview2_history_files();
    }
}

impl Default for WebView2Backend {
    fn default() -> Self {
        Self::new()
    }
}

impl EngineBackend for WebView2Backend {
    fn name(&self) -> &'static str {
        "Compat · WebView2"
    }

    fn uses_native_surface(&self) -> bool {
        self.parent_hwnd.is_some()
    }

    fn tab_engine_kind(&self, _tab_id: TabId) -> TabEngineKind {
        TabEngineKind::Compat
    }

    fn attach_parent_window(&mut self, parent_hwnd: isize, top_px: i32, viewport: ViewportSize) {
        self.parent_hwnd = NonZeroIsize::new(parent_hwnd);
        self.top_px = top_px;
        self.viewport = viewport;
    }

    fn set_viewport_bounds(&mut self, top_px: i32, viewport: ViewportSize) {
        let changed = self.top_px != top_px || self.viewport != viewport;
        self.top_px = top_px;
        self.viewport = viewport;
        if changed {
            let rect = Self::make_rect(top_px, viewport);
            for entry in self.views.values_mut() {
                entry.top_px = top_px;
                entry.viewport = viewport;
                let _ = entry.webview.set_bounds(rect);
            }
        }
    }

    fn hide_all_views(&mut self) {
        for entry in self.views.values() {
            let _ = entry.webview.set_visible(false);
            let _ = entry.webview.set_memory_usage_level(MemoryUsageLevel::Low);
        }
    }

    fn show_view(&mut self, tab_id: TabId) {
        let top_px = self.top_px;
        let target_vp = self.viewport;
        for (other_id, other) in &mut self.views {
            if *other_id == tab_id {
                if other.viewport != target_vp || other.top_px != top_px {
                    other.viewport = target_vp;
                    other.top_px = top_px;
                    let _ = other.webview.set_bounds(Self::make_rect(top_px, target_vp));
                }
                let _ = other
                    .webview
                    .set_memory_usage_level(MemoryUsageLevel::Normal);
                let _ = other.webview.set_visible(true);
            } else {
                let _ = other.webview.set_visible(false);
                let _ = other.webview.set_memory_usage_level(MemoryUsageLevel::Low);
            }
        }
    }

    fn create_view(&mut self, tab_id: TabId, initial_url: &str, viewport: ViewportSize) {
        self.viewport = ViewportSize {
            width: viewport.width.max(1),
            height: viewport.height.max(1),
        };
        let top_px = self.top_px;
        let target_vp = self.viewport;

        // Reuse live Compat WebView on tab switch without reloading video/state!
        if self.views.contains_key(&tab_id) {
            for (other_id, other) in &mut self.views {
                if *other_id == tab_id {
                    if other.viewport != target_vp || other.top_px != top_px {
                        other.viewport = target_vp;
                        other.top_px = top_px;
                        let _ = other.webview.set_bounds(Self::make_rect(top_px, target_vp));
                    }
                    let _ = other
                        .webview
                        .set_memory_usage_level(MemoryUsageLevel::Normal);
                    let _ = other.webview.set_visible(true);
                    let _ = other.webview.focus();
                } else {
                    let _ = other.webview.set_visible(false);
                    let _ = other.webview.set_memory_usage_level(MemoryUsageLevel::Low);
                }
            }
            return;
        }

        let Some(parent_nz) = self.parent_hwnd else {
            tracing::warn!(?tab_id, "WebView2Backend::create_view called before parent HWND attached");
            return;
        };

        // Hide any background Compat views and drop their memory target level.
        self.hide_all_views();

        let parent = Win32ParentHandle { hwnd: parent_nz };
        let rect = Self::make_rect(top_px, target_vp);
        let events_title = self.events.clone();
        let events_load = self.events.clone();
        let events_ipc = self.events.clone();
        let events_popup = self.events.clone();
        let pending_scroll = self.pending_scroll_restore.clone();

        let ctx = self.ensure_web_context();
        let build_res = WebViewBuilder::new_with_web_context(ctx)
            .with_bounds(rect)
            .with_url(initial_url)
            .with_visible(true)
            .with_autoplay(true)
            .with_clipboard(true)
            .with_initialization_script(COMPAT_INIT_SCRIPT)
            .with_additional_browser_args(
                "--disable-background-networking --disable-component-update --disable-sync",
            )
            .with_document_title_changed_handler(move |title| {
                let trimmed = title.trim();
                if !trimmed.is_empty() {
                    Self::push_event(
                        &events_title,
                        EngineEvent::TitleChanged {
                            tab_id,
                            title: trimmed.to_string(),
                        },
                    );
                }
            })
            .with_on_page_load_handler(move |state, url| {
                if !url.is_empty() && url != "about:blank" {
                    Self::push_event(
                        &events_load,
                        EngineEvent::UrlChanged {
                            tab_id,
                            url: url.clone(),
                        },
                    );
                }
                let loading = matches!(state, PageLoadEvent::Started);
                Self::push_event(
                    &events_load,
                    EngineEvent::LoadStateChanged { tab_id, loading },
                );
            })
            .with_ipc_handler(move |req| {
                let body = req.body();
                if let Some(rest) = body.strip_prefix("scroll:") {
                    if let Ok(y) = rest.parse::<f32>() {
                        Self::push_event(
                            &events_ipc,
                            EngineEvent::ScrollPositionChanged {
                                tab_id,
                                scroll_y: y.max(0.0),
                            },
                        );
                    }
                } else if let Some(url) = body.strip_prefix("url:") {
                    if !url.is_empty() && url != "about:blank" {
                        Self::push_event(
                            &events_ipc,
                            EngineEvent::UrlChanged {
                                tab_id,
                                url: url.to_string(),
                            },
                        );
                    }
                } else if body == "blur-url" {
                    Self::push_event(&events_ipc, EngineEvent::ClearUrlFocus);
                } else if body == "shortcut:new-tab" {
                    Self::push_event(&events_ipc, EngineEvent::ShortcutNewTab);
                } else if body == "shortcut:close-tab" {
                    Self::push_event(&events_ipc, EngineEvent::ShortcutCloseTab);
                } else if body == "shortcut:toggle-mute" {
                    Self::push_event(&events_ipc, EngineEvent::ShortcutToggleMute);
                } else if body == "shortcut:next-tab" {
                    Self::push_event(&events_ipc, EngineEvent::ShortcutCycleTab { delta: 1 });
                } else if body == "shortcut:prev-tab" {
                    Self::push_event(&events_ipc, EngineEvent::ShortcutCycleTab { delta: -1 });
                } else if let Some(media_status) = body.strip_prefix("media:") {
                    tracing::info!(?tab_id, media_status, "compat: media pipeline capability");
                }
            })
            .with_new_window_req_handler(move |url, _features| {
                if url.starts_with("http://") || url.starts_with("https://") {
                    Self::push_event(&events_popup, EngineEvent::OpenNewTab { url });
                }
                NewWindowResponse::Deny
            })
            .build_as_child(&parent);

        match build_res {
            Ok(webview) => {
                tracing::info!(
                    ?tab_id,
                    url = initial_url,
                    ?target_vp,
                    "compat: WebView2 child created on demand"
                );
                // Intercept browser shortcuts natively at WebView2 accelerator level so
                // Ctrl+W never falls through to WebView2's default window-close handler.
                unsafe {
                    let controller = webview.controller();
                    let events_accel = self.events.clone();
                    let mut accel_token = 0i64;
                    let accel_handler = AcceleratorKeyPressedEventHandler::create(Box::new(
                        move |_sender, args| {
                            let Some(args) = args else {
                                return Ok(());
                            };
                            let mut kind = Default::default();
                            args.KeyEventKind(&mut kind)?;
                            if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                                && kind != COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN
                            {
                                return Ok(());
                            }
                            let mut vkey = 0u32;
                            args.VirtualKey(&mut vkey)?;
                            let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                            let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
                            let alt = (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
                            if ctrl && !alt {
                                if vkey == VK_W.0 as u32 && !shift {
                                    let _ = args.SetHandled(true);
                                    Self::push_event(&events_accel, EngineEvent::ShortcutCloseTab);
                                } else if vkey == VK_T.0 as u32 && !shift {
                                    let _ = args.SetHandled(true);
                                    Self::push_event(&events_accel, EngineEvent::ShortcutNewTab);
                                } else if vkey == VK_M.0 as u32 && !shift {
                                    let _ = args.SetHandled(true);
                                    Self::push_event(&events_accel, EngineEvent::ShortcutToggleMute);
                                } else if vkey == VK_TAB.0 as u32 {
                                    let _ = args.SetHandled(true);
                                    Self::push_event(
                                        &events_accel,
                                        EngineEvent::ShortcutCycleTab {
                                            delta: if shift { -1 } else { 1 },
                                        },
                                    );
                                }
                            }
                            Ok(())
                        },
                    ));
                    let _ = controller.add_AcceleratorKeyPressed(&accel_handler, &mut accel_token);

                    // Attach audio playback indicator & restore persisted muted state.
                    if let Ok(wv8) = webview.webview().cast::<ICoreWebView2_8>() {
                        if self.muted_tabs.contains(&tab_id) {
                            let _ = wv8.SetIsMuted(true);
                        }
                        let events_audio = self.events.clone();
                        let mut audio_token = 0i64;
                        let audio_handler = IsDocumentPlayingAudioChangedEventHandler::create(
                            Box::new(move |sender, _| {
                                if let Some(wv) = sender {
                                    if let Ok(wv8) = wv.cast::<ICoreWebView2_8>() {
                                        let mut playing = BOOL(0);
                                        if wv8.IsDocumentPlayingAudio(&mut playing).is_ok() {
                                            Self::push_event(
                                                &events_audio,
                                                EngineEvent::AudioStateChanged {
                                                    tab_id,
                                                    playing: playing.as_bool(),
                                                },
                                            );
                                        }
                                    }
                                }
                                Ok(())
                            }),
                        );
                        let _ = wv8
                            .add_IsDocumentPlayingAudioChanged(&audio_handler, &mut audio_token);
                    }

                    // Attach native favicon loader so tab strips display the site's real icon.
                    if let Ok(wv15) = webview.webview().cast::<ICoreWebView2_15>() {
                        let events_fav = self.events.clone();
                        let mut fav_token = 0i64;
                        let fav_handler = FaviconChangedEventHandler::create(Box::new(
                            move |sender, _| {
                                let Some(wv) = sender else {
                                    return Ok(());
                                };
                                let Ok(wv15) = wv.cast::<ICoreWebView2_15>() else {
                                    return Ok(());
                                };
                                let events_cb = events_fav.clone();
                                let cb = GetFaviconCompletedHandler::create(Box::new(
                                    move |hr, stream| {
                                        if hr.is_ok() {
                                            if let Some(stream) = stream {
                                                if let Some(bytes) = read_istream_all(&stream) {
                                                    if let Some(image) =
                                                        decode_png_to_favicon(&bytes)
                                                    {
                                                        Self::push_event(
                                                            &events_cb,
                                                            EngineEvent::FaviconChanged {
                                                                tab_id,
                                                                image,
                                                            },
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                        Ok(())
                                    },
                                ));
                                let _ = wv15.GetFavicon(COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG, &cb);
                                Ok(())
                            },
                        ));
                        let _ = wv15.add_FaviconChanged(&fav_handler, &mut fav_token);
                    }

                    // Attach native download lifecycle hooks so downloads show progress in Lume's toolbar & panel.
                    if let Ok(wv4) = webview.webview().cast::<ICoreWebView2_4>() {
                        let events_dl = self.events.clone();
                        let mut dl_token = 0i64;
                        let dl_handler = DownloadStartingEventHandler::create(Box::new(
                            move |_sender, args| {
                                let Some(args) = args else {
                                    return Ok(());
                                };
                                // Suppress Edge's floating default download dialog; Lume displays its own UI.
                                let _ = args.SetHandled(true);

                                let Ok(op) = args.DownloadOperation() else {
                                    return Ok(());
                                };
                                let id = NEXT_DOWNLOAD_ID.fetch_add(1, Ordering::Relaxed);

                                let mut path_pwstr = PWSTR::null();
                                let path = if args.ResultFilePath(&mut path_pwstr).is_ok() {
                                    take_pwstr(path_pwstr)
                                } else {
                                    String::new()
                                };

                                let mut uri_pwstr = PWSTR::null();
                                let url = if op.Uri(&mut uri_pwstr).is_ok() {
                                    take_pwstr(uri_pwstr)
                                } else {
                                    String::new()
                                };

                                let mut total_raw = 0i64;
                                let total_bytes = if op.TotalBytesToReceive(&mut total_raw).is_ok()
                                    && total_raw > 0
                                {
                                    Some(total_raw as u64)
                                } else {
                                    None
                                };

                                let file_name = file_name_from_path_or_url(&path, &url);
                                tracing::info!(id, %file_name, %path, ?total_bytes, "compat: download started");

                                ACTIVE_DOWNLOADS.with(|map| {
                                    map.borrow_mut().insert(id, op.clone());
                                });

                                Self::push_event(
                                    &events_dl,
                                    EngineEvent::DownloadStarted {
                                        id,
                                        file_name,
                                        path,
                                        url,
                                        total_bytes,
                                    },
                                );

                                // Bytes received progress updates
                                let events_prog = events_dl.clone();
                                let mut bytes_token = 0i64;
                                let bytes_handler = BytesReceivedChangedEventHandler::create(
                                    Box::new(move |sender, _| {
                                        let Some(dl_op) = sender else {
                                            return Ok(());
                                        };
                                        let mut received_raw = 0i64;
                                        let received_bytes =
                                            if dl_op.BytesReceived(&mut received_raw).is_ok() {
                                                received_raw.max(0) as u64
                                            } else {
                                                0
                                            };
                                        let mut total_raw = 0i64;
                                        let total_bytes = if dl_op
                                            .TotalBytesToReceive(&mut total_raw)
                                            .is_ok()
                                            && total_raw > 0
                                        {
                                            Some(total_raw as u64)
                                        } else {
                                            None
                                        };
                                        Self::push_event(
                                            &events_prog,
                                            EngineEvent::DownloadProgress {
                                                id,
                                                received_bytes,
                                                total_bytes,
                                            },
                                        );
                                        Ok(())
                                    }),
                                );
                                let _ =
                                    op.add_BytesReceivedChanged(&bytes_handler, &mut bytes_token);

                                // State transitions (InProgress / Paused / Completed / Canceled / Interrupted)
                                let events_state = events_dl.clone();
                                let mut state_token = 0i64;
                                let state_handler = StateChangedEventHandler::create(Box::new(
                                    move |sender, _| {
                                        let Some(dl_op) = sender else {
                                            return Ok(());
                                        };
                                        let mut raw_state = Default::default();
                                        if dl_op.State(&mut raw_state).is_err() {
                                            return Ok(());
                                        }
                                        let mut received_raw = 0i64;
                                        let received_bytes =
                                            if dl_op.BytesReceived(&mut received_raw).is_ok() {
                                                received_raw.max(0) as u64
                                            } else {
                                                0
                                            };
                                        let mut total_raw = 0i64;
                                        let total_bytes = if dl_op
                                            .TotalBytesToReceive(&mut total_raw)
                                            .is_ok()
                                            && total_raw > 0
                                        {
                                            Some(total_raw as u64)
                                        } else {
                                            None
                                        };
                                        let mut path_pwstr = PWSTR::null();
                                        let path = if dl_op.ResultFilePath(&mut path_pwstr).is_ok()
                                        {
                                            take_pwstr(path_pwstr)
                                        } else {
                                            String::new()
                                        };

                                        let mapped_state =
                                            if raw_state == COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED {
                                                ACTIVE_DOWNLOADS.with(|map| {
                                                    map.borrow_mut().remove(&id);
                                                });
                                                DownloadState::Completed
                                            } else if raw_state
                                                == COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED
                                            {
                                                let mut reason = Default::default();
                                                let _ = dl_op.InterruptReason(&mut reason);
                                                if reason
                                                    == COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_PAUSED
                                                {
                                                    DownloadState::Paused
                                                } else if reason
                                                    == COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_CANCELED
                                                {
                                                    ACTIVE_DOWNLOADS.with(|map| {
                                                        map.borrow_mut().remove(&id);
                                                    });
                                                    DownloadState::Canceled
                                                } else {
                                                    ACTIVE_DOWNLOADS.with(|map| {
                                                        map.borrow_mut().remove(&id);
                                                    });
                                                    DownloadState::Interrupted
                                                }
                                            } else {
                                                DownloadState::InProgress
                                            };

                                        tracing::info!(
                                            id,
                                            state = ?mapped_state,
                                            received_bytes,
                                            ?total_bytes,
                                            "compat: download state changed"
                                        );

                                        Self::push_event(
                                            &events_state,
                                            EngineEvent::DownloadStateChanged {
                                                id,
                                                state: mapped_state,
                                                received_bytes,
                                                total_bytes,
                                                path,
                                            },
                                        );
                                        Ok(())
                                    },
                                ));
                                let _ = op.add_StateChanged(&state_handler, &mut state_token);

                                Ok(())
                            },
                        ));
                        let _ = wv4.add_DownloadStarting(&dl_handler, &mut dl_token);
                    }
                }

                // If waking from hibernation with a saved scroll offset, schedule restore once loaded.
                if let Ok(mut map) = pending_scroll.lock() {
                    if let Some(saved_y) = map.remove(&tab_id) {
                        if saved_y > 1.0 {
                            let script = format!(
                                "window.addEventListener('load', () => {{ \
                                   window.scrollTo({{ top: {saved_y:.1}, behavior: 'instant' }}); \
                                   setTimeout(() => window.scrollTo({{ top: {saved_y:.1}, behavior: 'instant' }}), 180); \
                                 }}, {{ once: true }});"
                            );
                            let _ = webview.evaluate_script(&script);
                        }
                    }
                }
                self.views.insert(
                    tab_id,
                    CompatViewEntry {
                        webview,
                        viewport: target_vp,
                        top_px,
                    },
                );
            }
            Err(err) => {
                tracing::error!(?tab_id, ?err, "Failed to build on-demand WebView2 child");
            }
        }
    }

    fn navigate(&mut self, tab_id: TabId, url: &str) {
        if let Some(entry) = self.views.get(&tab_id) {
            tracing::info!(?tab_id, url, "compat: navigate");
            let _ = entry.webview.load_url(url);
        } else {
            self.create_view(tab_id, url, self.viewport);
        }
    }

    fn reload(&mut self, tab_id: TabId) {
        if let Some(entry) = self.views.get(&tab_id) {
            tracing::info!(?tab_id, "compat: reload");
            let _ = entry.webview.reload();
        }
    }

    fn resize(&mut self, tab_id: TabId, viewport: ViewportSize) {
        let viewport = ViewportSize {
            width: viewport.width.max(1),
            height: viewport.height.max(1),
        };
        self.viewport = viewport;
        if let Some(entry) = self.views.get_mut(&tab_id) {
            if entry.viewport != viewport {
                entry.viewport = viewport;
                let _ = entry
                    .webview
                    .set_bounds(Self::make_rect(self.top_px, viewport));
            }
        }
    }

    fn destroy_view(&mut self, tab_id: TabId) {
        if let Some(entry) = self.views.remove(&tab_id) {
            let _ = entry.webview.set_visible(false);
            drop(entry);
            tracing::info!(
                ?tab_id,
                remaining_compat_views = self.views.len(),
                "compat: destroy_view (WebView2 controller dropped, RAM released)"
            );
        }
    }

    fn spin_event_loop(&mut self) -> Vec<EngineEvent> {
        let Ok(mut q) = self.events.lock() else {
            return Vec::new();
        };
        std::mem::take(&mut *q)
    }

    fn poll_scroll_y(&mut self, tab_id: TabId) {
        if let Some(entry) = self.views.get(&tab_id) {
            let events = self.events.clone();
            let _ = entry.webview.evaluate_script_with_callback(
                "Math.round(window.scrollY || 0)",
                move |raw| {
                    let trimmed = raw.trim().trim_matches('"');
                    if let Ok(y) = trimmed.parse::<f32>() {
                        Self::push_event(
                            &events,
                            EngineEvent::ScrollPositionChanged {
                                tab_id,
                                scroll_y: y.max(0.0),
                            },
                        );
                    }
                },
            );
        }
    }

    fn set_pending_scroll_y(&mut self, tab_id: TabId, scroll_y: f32) {
        if let Ok(mut map) = self.pending_scroll_restore.lock() {
            if scroll_y > 1.0 {
                map.insert(tab_id, scroll_y);
            } else {
                map.remove(&tab_id);
            }
        }
    }

    fn capture_thumbnail(&mut self, tab_id: TabId, url: &str) {
        let Some(entry) = self.views.get(&tab_id) else {
            return;
        };
        let stream: Option<IStream> = unsafe { SHCreateMemStream(None) };
        let Some(stream) = stream else {
            tracing::warn!(?tab_id, "compat: SHCreateMemStream failed for thumbnail");
            return;
        };
        let events = self.events.clone();
        let url_owned = url.to_string();
        let stream_for_cb = stream.clone();
        let handler = CapturePreviewCompletedHandler::create(Box::new(move |res| {
            if res.is_ok() {
                if let Some(bytes) = read_istream_all(&stream_for_cb) {
                    if let Some(thumb) = decode_png_to_thumbnail(&bytes) {
                        Self::push_event(
                            &events,
                            EngineEvent::ThumbnailCaptured {
                                tab_id,
                                url: url_owned,
                                image: thumb,
                            },
                        );
                    }
                }
            }
            Ok(())
        }));
        let res = unsafe {
            entry.webview.webview().CapturePreview(
                COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
                &stream,
                &handler,
            )
        };
        if let Err(err) = res {
            tracing::warn!(?tab_id, ?err, "compat: CapturePreview failed");
        }
    }

    fn set_tab_muted(&mut self, tab_id: TabId, muted: bool) {
        if muted {
            self.muted_tabs.insert(tab_id);
        } else {
            self.muted_tabs.remove(&tab_id);
        }
        if let Some(entry) = self.views.get(&tab_id) {
            unsafe {
                if let Ok(wv8) = entry.webview.webview().cast::<ICoreWebView2_8>() {
                    if let Err(err) = wv8.SetIsMuted(muted) {
                        tracing::warn!(?tab_id, muted, ?err, "compat: SetIsMuted failed");
                    }
                }
            }
        }
    }

    fn pause_download(&mut self, id: u64) {
        ACTIVE_DOWNLOADS.with(|map| {
            if let Some(op) = map.borrow().get(&id) {
                unsafe {
                    if let Err(err) = op.Pause() {
                        tracing::warn!(id, ?err, "compat: download Pause failed");
                    }
                }
            }
        });
    }

    fn resume_download(&mut self, id: u64) {
        ACTIVE_DOWNLOADS.with(|map| {
            if let Some(op) = map.borrow().get(&id) {
                unsafe {
                    if let Err(err) = op.Resume() {
                        tracing::warn!(id, ?err, "compat: download Resume failed");
                    }
                }
            }
        });
    }

    fn cancel_download(&mut self, id: u64) {
        ACTIVE_DOWNLOADS.with(|map| {
            if let Some(op) = map.borrow().get(&id) {
                unsafe {
                    if let Err(err) = op.Cancel() {
                        tracing::warn!(id, ?err, "compat: download Cancel failed");
                    }
                }
            }
        });
    }
}
