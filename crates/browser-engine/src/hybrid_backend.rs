//! Hybrid Engine Coordinator (`Servo 0.9` 100% default + manual `Compat` WebView2 opt-in).
//!
//! - **100% of websites open in Servo 0.9 GPU by default** (zero automatic routing to WebView2).
//! - Both engines remain lazily initialized (0 engine RAM on the Start Page).
//! - `Compat (WebView2)` is strictly opt-in when the user explicitly clicks the `Servo` -> `Compat`
//!   button in the toolbar (e.g. for commercial Widevine/PlayReady DRM sites) or sets `LUME_FORCE_COMPAT=1`.

use std::collections::{HashMap, HashSet};

use browser_core::TabId;
use url::Url;

use crate::servo_backend::ServoBackend;
use crate::webview2_backend::WebView2Backend;
use crate::{
    EngineBackend, EngineEvent, FrameBuffer, KeyInput, PointerButton, TabEngineKind, ViewportSize,
};

/// Automatic domain routing to WebView2 is disabled so 100% of sites run natively on Servo
/// unless explicitly overridden via `LUME_FORCE_COMPAT=1` or the manual toolbar toggle.
pub fn url_prefers_compat(_raw_url: &str) -> bool {
    std::env::var("LUME_FORCE_COMPAT").as_deref() == Ok("1")
}

pub struct HybridBackend {
    servo: Option<ServoBackend>,
    compat: WebView2Backend,
    surface_hwnd: Option<isize>,
    scale_factor: f32,
    tab_kinds: HashMap<TabId, TabEngineKind>,
    manual_overrides: HashMap<TabId, TabEngineKind>,
    tab_urls: HashMap<TabId, String>,
    muted_tabs: HashSet<TabId>,
    viewport: ViewportSize,
}

impl HybridBackend {
    pub fn new() -> Self {
        Self {
            servo: None,
            compat: WebView2Backend::new(),
            surface_hwnd: None,
            scale_factor: 1.0,
            tab_kinds: HashMap::new(),
            manual_overrides: HashMap::new(),
            tab_urls: HashMap::new(),
            muted_tabs: HashSet::new(),
            viewport: ViewportSize {
                width: 1260,
                height: 697,
            },
        }
    }

    fn ensure_servo(&mut self) -> &mut ServoBackend {
        let surface_hwnd = self.surface_hwnd;
        let viewport = self.viewport;
        let scale_factor = self.scale_factor;
        self.servo.get_or_insert_with(|| {
            let mut s = ServoBackend::new();
            s.set_scale_factor(scale_factor);
            if let Some(hwnd) = surface_hwnd {
                s.attach_surface(hwnd, viewport);
            }
            s
        })
    }

    fn resolve_kind(&self, tab_id: TabId, url: &str) -> TabEngineKind {
        if let Some(&forced) = self.manual_overrides.get(&tab_id) {
            return forced;
        }
        if url_prefers_compat(url) {
            TabEngineKind::Compat
        } else {
            TabEngineKind::Servo
        }
    }
}

impl Default for HybridBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl EngineBackend for HybridBackend {
    fn name(&self) -> &'static str {
        match (&self.servo, self.compat.active_view_count() > 0) {
            (Some(_), true) => "Hybrid · Servo + Compat",
            (None, true) => "Compat · WebView2",
            (Some(s), false) => s.name(),
            (None, false) => "Hybrid · Ready",
        }
    }

    fn attach_surface(&mut self, hwnd: isize, viewport: ViewportSize) {
        self.surface_hwnd = Some(hwnd);
        self.viewport = viewport;
        if let Some(s) = &mut self.servo {
            s.attach_surface(hwnd, viewport);
        }
    }

    fn attach_parent_window(&mut self, parent_hwnd: isize, top_px: i32, viewport: ViewportSize) {
        self.viewport = viewport;
        self.compat
            .attach_parent_window(parent_hwnd, top_px, viewport);
    }

    fn set_viewport_bounds(&mut self, top_px: i32, viewport: ViewportSize) {
        self.viewport = viewport;
        self.compat.set_viewport_bounds(top_px, viewport);
    }

    fn hide_all_views(&mut self) {
        self.compat.hide_all_views();
    }

    fn show_view(&mut self, tab_id: TabId) {
        if self.tab_engine_kind(tab_id) == TabEngineKind::Compat {
            self.compat.show_view(tab_id);
        }
    }

    fn tab_engine_kind(&self, tab_id: TabId) -> TabEngineKind {
        if let Some(&kind) = self.tab_kinds.get(&tab_id) {
            return kind;
        }
        if let Some(url) = self.tab_urls.get(&tab_id) {
            return self.resolve_kind(tab_id, url);
        }
        TabEngineKind::Servo
    }

    fn supports_engine_toggle(&self) -> bool {
        true
    }

    fn toggle_tab_engine(
        &mut self,
        tab_id: TabId,
        url: &str,
        viewport: ViewportSize,
        scroll_y: f32,
    ) -> TabEngineKind {
        let current = self.tab_engine_kind(tab_id);
        let next = match current {
            TabEngineKind::Servo => TabEngineKind::Compat,
            TabEngineKind::Compat => TabEngineKind::Servo,
        };
        tracing::info!(?tab_id, ?current, ?next, url, "Toggling tab rendering engine");

        self.manual_overrides.insert(tab_id, next);
        self.tab_kinds.insert(tab_id, next);
        self.tab_urls.insert(tab_id, url.to_string());
        self.viewport = viewport;

        match current {
            TabEngineKind::Servo => {
                if let Some(s) = &mut self.servo {
                    s.destroy_view(tab_id);
                }
            }
            TabEngineKind::Compat => {
                self.compat.destroy_view(tab_id);
                self.compat.hide_all_views();
            }
        }

        self.set_pending_scroll_y(tab_id, scroll_y);
        let is_muted = self.muted_tabs.contains(&tab_id);
        match next {
            TabEngineKind::Servo => {
                self.compat.hide_all_views();
                let s = self.ensure_servo();
                s.set_tab_muted(tab_id, is_muted);
                s.create_view(tab_id, url, viewport);
            }
            TabEngineKind::Compat => {
                self.compat.set_tab_muted(tab_id, is_muted);
                self.compat.create_view(tab_id, url, viewport);
            }
        }
        next
    }

    fn set_scale_factor(&mut self, scale_factor: f32) {
        self.scale_factor = scale_factor;
        if let Some(s) = &mut self.servo {
            s.set_scale_factor(scale_factor);
        }
    }

    fn request_repaint(&mut self, tab_id: TabId) {
        if self.tab_engine_kind(tab_id) == TabEngineKind::Servo {
            if let Some(s) = &mut self.servo {
                s.request_repaint(tab_id);
            }
        }
    }

    fn uses_native_surface(&self) -> bool {
        self.servo
            .as_ref()
            .map(|s| s.uses_native_surface())
            .unwrap_or(self.surface_hwnd.is_some())
    }

    fn create_view(&mut self, tab_id: TabId, initial_url: &str, viewport: ViewportSize) {
        self.viewport = viewport;
        let url_to_use = self
            .tab_urls
            .get(&tab_id)
            .cloned()
            .unwrap_or_else(|| initial_url.to_string());
        let kind = self
            .tab_kinds
            .get(&tab_id)
            .copied()
            .unwrap_or_else(|| self.resolve_kind(tab_id, &url_to_use));

        self.tab_kinds.insert(tab_id, kind);
        self.tab_urls
            .entry(tab_id)
            .or_insert_with(|| initial_url.to_string());

        match kind {
            TabEngineKind::Servo => {
                self.compat.hide_all_views();
                self.ensure_servo()
                    .create_view(tab_id, initial_url, viewport);
            }
            TabEngineKind::Compat => {
                self.compat.create_view(tab_id, initial_url, viewport);
            }
        }
    }

    fn navigate(&mut self, tab_id: TabId, url: &str) {
        if let Some(prev_url) = self.tab_urls.get(&tab_id) {
            let prev_host = Url::parse(prev_url)
                .ok()
                .and_then(|u| u.host_str().map(|s| s.to_ascii_lowercase()));
            let next_host = Url::parse(url)
                .ok()
                .and_then(|u| u.host_str().map(|s| s.to_ascii_lowercase()));
            if prev_host != next_host {
                self.manual_overrides.remove(&tab_id);
            }
        }

        let prev_kind = self.tab_kinds.get(&tab_id).copied();
        let next_kind = self.resolve_kind(tab_id, url);
        self.tab_urls.insert(tab_id, url.to_string());
        self.tab_kinds.insert(tab_id, next_kind);

        if let Some(prev) = prev_kind {
            if prev != next_kind {
                tracing::info!(
                    ?tab_id,
                    ?prev,
                    ?next_kind,
                    url,
                    "Auto-switching engine for domain navigation"
                );
                match prev {
                    TabEngineKind::Servo => {
                        if let Some(s) = &mut self.servo {
                            s.destroy_view(tab_id);
                        }
                    }
                    TabEngineKind::Compat => self.compat.destroy_view(tab_id),
                }
            }
        }

        match next_kind {
            TabEngineKind::Servo => {
                self.compat.hide_all_views();
                self.ensure_servo().navigate(tab_id, url);
            }
            TabEngineKind::Compat => {
                self.compat.navigate(tab_id, url);
            }
        }
    }

    fn reload(&mut self, tab_id: TabId) {
        match self.tab_engine_kind(tab_id) {
            TabEngineKind::Servo => {
                if let Some(s) = &mut self.servo {
                    s.reload(tab_id);
                }
            }
            TabEngineKind::Compat => self.compat.reload(tab_id),
        }
    }

    fn resize(&mut self, tab_id: TabId, viewport: ViewportSize) {
        self.viewport = viewport;
        if let Some(s) = &mut self.servo {
            s.resize(tab_id, viewport);
        }
        self.compat.resize(tab_id, viewport);
    }

    fn destroy_view(&mut self, tab_id: TabId) {
        if let Some(s) = &mut self.servo {
            s.destroy_view(tab_id);
        }
        self.compat.destroy_view(tab_id);
    }

    fn spin_event_loop(&mut self) -> Vec<EngineEvent> {
        let mut events = if let Some(s) = &mut self.servo {
            s.spin_event_loop()
        } else {
            Vec::new()
        };
        events.extend(self.compat.spin_event_loop());

        let mut auto_failover: Vec<(TabId, String)> = Vec::new();
        for ev in &events {
            match ev {
                EngineEvent::UrlChanged { tab_id, url } => {
                    self.tab_urls.insert(*tab_id, url.clone());
                }
                EngineEvent::Crashed { tab_id, reason } => {
                    if std::env::var("LUME_AUTO_FAILOVER_COMPAT").as_deref() == Ok("1")
                        && self.tab_engine_kind(*tab_id) == TabEngineKind::Servo
                    {
                        if let Some(url) = self.tab_urls.get(tab_id).cloned() {
                            tracing::warn!(
                                ?tab_id,
                                %reason,
                                %url,
                                "Servo pipeline crashed; failing tab over to Compat (WebView2)"
                            );
                            auto_failover.push((*tab_id, url));
                        }
                    }
                }
                _ => {}
            }
        }

        for (tab_id, url) in auto_failover {
            if let Some(s) = &mut self.servo {
                s.destroy_view(tab_id);
            }
            self.manual_overrides.insert(tab_id, TabEngineKind::Compat);
            self.tab_kinds.insert(tab_id, TabEngineKind::Compat);
            self.compat.create_view(tab_id, &url, self.viewport);
        }

        events
    }

    fn take_frame(&mut self, tab_id: TabId) -> Option<FrameBuffer> {
        self.servo.as_mut().and_then(|s| s.take_frame(tab_id))
    }

    fn mouse_move(&mut self, tab_id: TabId, x: f32, y: f32) {
        if self.tab_engine_kind(tab_id) == TabEngineKind::Servo {
            if let Some(s) = &mut self.servo {
                s.mouse_move(tab_id, x, y);
            }
        }
    }

    fn mouse_button(
        &mut self,
        tab_id: TabId,
        button: PointerButton,
        pressed: bool,
        x: f32,
        y: f32,
    ) {
        if self.tab_engine_kind(tab_id) == TabEngineKind::Servo {
            if let Some(s) = &mut self.servo {
                s.mouse_button(tab_id, button, pressed, x, y);
            }
        }
    }

    fn wheel_scroll(&mut self, tab_id: TabId, dx: f64, dy: f64, x: f32, y: f32) {
        if self.tab_engine_kind(tab_id) == TabEngineKind::Servo {
            if let Some(s) = &mut self.servo {
                s.wheel_scroll(tab_id, dx, dy, x, y);
            }
        }
    }

    fn key_event(&mut self, tab_id: TabId, input: KeyInput) {
        if self.tab_engine_kind(tab_id) == TabEngineKind::Servo {
            if let Some(s) = &mut self.servo {
                s.key_event(tab_id, input);
            }
        }
    }

    fn poll_scroll_y(&mut self, tab_id: TabId) {
        match self.tab_engine_kind(tab_id) {
            TabEngineKind::Servo => {
                if let Some(s) = &mut self.servo {
                    s.poll_scroll_y(tab_id);
                }
            }
            TabEngineKind::Compat => self.compat.poll_scroll_y(tab_id),
        }
    }

    fn set_pending_scroll_y(&mut self, tab_id: TabId, scroll_y: f32) {
        match self.tab_engine_kind(tab_id) {
            TabEngineKind::Servo => {
                if scroll_y > 1.0 {
                    self.ensure_servo().set_pending_scroll_y(tab_id, scroll_y);
                } else if let Some(s) = &mut self.servo {
                    s.set_pending_scroll_y(tab_id, scroll_y);
                }
            }
            TabEngineKind::Compat => self.compat.set_pending_scroll_y(tab_id, scroll_y),
        }
    }

    fn capture_thumbnail(&mut self, tab_id: TabId, url: &str) {
        match self.tab_engine_kind(tab_id) {
            TabEngineKind::Servo => {
                if let Some(s) = &mut self.servo {
                    s.capture_thumbnail(tab_id, url);
                }
            }
            TabEngineKind::Compat => {
                self.compat.capture_thumbnail(tab_id, url);
            }
        }
    }

    fn set_tab_muted(&mut self, tab_id: TabId, muted: bool) {
        if muted {
            self.muted_tabs.insert(tab_id);
        } else {
            self.muted_tabs.remove(&tab_id);
        }
        if let Some(s) = &mut self.servo {
            s.set_tab_muted(tab_id, muted);
        }
        self.compat.set_tab_muted(tab_id, muted);
    }

    fn pause_download(&mut self, id: u64) {
        self.compat.pause_download(id);
    }

    fn resume_download(&mut self, id: u64) {
        self.compat.resume_download(id);
    }

    fn cancel_download(&mut self, id: u64) {
        self.compat.cancel_download(id);
    }
}

#[cfg(test)]
mod tests {
    use super::url_prefers_compat;

    #[test]
    fn defaults_all_domains_including_youtube_and_instagram_to_servo() {
        assert!(!url_prefers_compat("https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
        assert!(!url_prefers_compat("https://youtu.be/dQw4w9WgXcQ"));
        assert!(!url_prefers_compat("https://www.instagram.com/"));
        assert!(!url_prefers_compat("https://www.google.com/"));
        assert!(!url_prefers_compat("https://www.adrenaline.com.br/"));
        assert!(!url_prefers_compat("https://www.rust-lang.org/"));
    }
}
