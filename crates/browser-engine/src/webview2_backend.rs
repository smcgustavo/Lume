//! On-demand WebView2 compatibility backend (`--features webview2` on Windows).
//!
//! Zero startup overhead: no WebView2 environment or browser process is created until
//! a tab actually requests `Compat` mode (e.g. YouTube MSE/EME video, Instagram, DRM,
//! or manual toolbar toggle). When the tab hibernates or closes, dropping `wry::WebView`
//! tears down the controller and releases its memory back to the OS.

use std::collections::HashMap;
use std::num::NonZeroIsize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use browser_core::TabId;
use wry::dpi::{PhysicalPosition, PhysicalSize};
use wry::raw_window_handle::{
    HandleError, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle,
};
use wry::{
    MemoryUsageLevel, NewWindowResponse, PageLoadEvent, Rect, WebContext, WebView, WebViewBuilder,
    WebViewBuilderExtWindows, WebViewExtWindows,
};

use crate::{EngineBackend, EngineEvent, TabEngineKind, ViewportSize};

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
    events: Arc<Mutex<Vec<EngineEvent>>>,
    pending_scroll_restore: Arc<Mutex<HashMap<TabId, f32>>>,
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
            let data_dir = std::env::var("LOCALAPPDATA")
                .ok()
                .map(|local| PathBuf::from(local).join("Lume").join("webview2_profile"));
            if let Some(ref dir) = data_dir {
                let _ = std::fs::create_dir_all(dir);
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
}
