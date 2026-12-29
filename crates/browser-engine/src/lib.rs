use browser_core::TabId;

#[cfg(feature = "servo")]
pub mod servo_backend;

#[cfg(all(windows, feature = "webview2"))]
pub mod webview2_backend;

#[cfg(all(windows, feature = "servo", feature = "webview2"))]
pub mod hybrid_backend;

/// Identifies which rendering engine currently powers a given tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TabEngineKind {
    /// Primary ultra-lean Rust/WebRender GPU engine (Servo 0.9).
    #[default]
    Servo,
    /// On-demand system WebView2 compatibility engine (MSE/EME video, DRM, complex SPAs).
    Compat,
}

impl TabEngineKind {
    pub fn badge_label(self) -> &'static str {
        match self {
            Self::Servo => "Servo",
            Self::Compat => "Compat",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerButton {
    Primary,
    Auxiliary,
    Secondary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PageCursor {
    #[default]
    Default,
    Pointer,
    Text,
    Grab,
    Grabbing,
    Wait,
    Crosshair,
    NotAllowed,
}

#[derive(Debug, Clone)]
pub struct KeyInput {
    pub text: String,
    pub pressed: bool,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewportSize {
    pub width: u32,
    pub height: u32,
}

/// Raw RGBA pixel buffer produced by a software rendering fallback.
#[derive(Debug, Clone)]
pub struct FrameBuffer {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadState {
    InProgress,
    Paused,
    Completed,
    Canceled,
    Interrupted,
}

/// Events emitted asynchronously by a rendering backend back to the shell.
#[derive(Debug, Clone)]
pub enum EngineEvent {
    TitleChanged { tab_id: TabId, title: String },
    UrlChanged { tab_id: TabId, url: String },
    LoadStateChanged { tab_id: TabId, loading: bool },
    CursorChanged { tab_id: TabId, cursor: PageCursor },
    ScrollPositionChanged { tab_id: TabId, scroll_y: f32 },
    FaviconChanged { tab_id: TabId, image: FrameBuffer },
    ThumbnailCaptured {
        tab_id: TabId,
        url: String,
        image: FrameBuffer,
    },
    AudioStateChanged { tab_id: TabId, playing: bool },
    DownloadStarted {
        id: u64,
        file_name: String,
        path: String,
        url: String,
        total_bytes: Option<u64>,
    },
    DownloadProgress {
        id: u64,
        received_bytes: u64,
        total_bytes: Option<u64>,
    },
    DownloadStateChanged {
        id: u64,
        state: DownloadState,
        received_bytes: u64,
        total_bytes: Option<u64>,
        path: String,
    },
    OpenNewTab { url: String },
    ClearUrlFocus,
    ShortcutNewTab,
    ShortcutCloseTab,
    ShortcutCycleTab { delta: i32 },
    ShortcutToggleMute,
    FrameReady { tab_id: TabId },
    Crashed { tab_id: TabId, reason: String },
}

/// Downsamples an RGBA8 image buffer to `dst_w × dst_h` using nearest-neighbor sampling.
#[cfg(any(feature = "servo", all(windows, feature = "webview2")))]
pub(crate) fn downsample_rgba(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> FrameBuffer {
    let dst_w = dst_w.max(1);
    let dst_h = dst_h.max(1);
    let mut out = vec![0u8; (dst_w * dst_h * 4) as usize];
    for y in 0..dst_h {
        let sy = ((y as u64 * src_h as u64) / dst_h as u64).min(src_h.saturating_sub(1) as u64) as u32;
        for x in 0..dst_w {
            let sx = ((x as u64 * src_w as u64) / dst_w as u64).min(src_w.saturating_sub(1) as u64) as u32;
            let si = ((sy * src_w + sx) * 4) as usize;
            let di = ((y * dst_w + x) * 4) as usize;
            if si + 4 <= src.len() && di + 4 <= out.len() {
                out[di..di + 4].copy_from_slice(&src[si..si + 4]);
            }
        }
    }
    FrameBuffer {
        width: dst_w,
        height: dst_h,
        rgba: out,
    }
}

/// Engine-agnostic contract so the Slint shell and `browser-core` never depend
/// directly on a single rendering engine.
pub trait EngineBackend {
    fn name(&self) -> &'static str;
    /// Optional: attach a native OS child window handle (HWND on Windows) for
    /// zero-copy GPU rendering via Servo's `WindowRenderingContext`.
    fn attach_surface(&mut self, _hwnd: isize, _viewport: ViewportSize) {}
    /// Optional: attach the top-level parent window handle + top chrome offset in physical pixels
    /// so on-demand child engines (like WebView2) can position native child surfaces cleanly.
    fn attach_parent_window(&mut self, _parent_hwnd: isize, _top_px: i32, _viewport: ViewportSize) {
    }
    /// Updates the physical top offset and viewport dimensions when the parent window resizes.
    fn set_viewport_bounds(&mut self, _top_px: i32, _viewport: ViewportSize) {}
    /// Hides all native engine views (e.g. when displaying Slint's Start Page).
    fn hide_all_views(&mut self) {}
    /// Shows an already-created native engine view for `tab_id` (e.g. when closing Settings/Downloads).
    fn show_view(&mut self, _tab_id: TabId) {}
    /// Returns which engine currently backs `tab_id`.
    fn tab_engine_kind(&self, _tab_id: TabId) -> TabEngineKind {
        TabEngineKind::Servo
    }
    /// Returns true when per-tab engine switching (`Servo` <-> `Compat`) is available.
    fn supports_engine_toggle(&self) -> bool {
        false
    }
    /// Switches `tab_id` between `Servo` and `Compat` on the fly, preserving URL and `scroll_y`.
    fn toggle_tab_engine(
        &mut self,
        _tab_id: TabId,
        _url: &str,
        _viewport: ViewportSize,
        _scroll_y: f32,
    ) -> TabEngineKind {
        TabEngineKind::Servo
    }
    /// Updates the HiDPI scale factor (physical pixels per logical CSS pixel).
    fn set_scale_factor(&mut self, _scale_factor: f32) {}
    /// Requests an immediate repaint of `tab_id` (e.g. on Win32 `WM_PAINT` expose).
    fn request_repaint(&mut self, _tab_id: TabId) {}
    /// Returns true when the backend presents directly to a GPU surface (no CPU readback).
    fn uses_native_surface(&self) -> bool {
        false
    }
    fn create_view(&mut self, tab_id: TabId, initial_url: &str, viewport: ViewportSize);
    fn navigate(&mut self, tab_id: TabId, url: &str);
    fn reload(&mut self, tab_id: TabId);
    fn resize(&mut self, tab_id: TabId, viewport: ViewportSize);
    /// Destroys the engine view for a tab to immediately reclaim RAM (hibernation).
    fn destroy_view(&mut self, tab_id: TabId);
    fn spin_event_loop(&mut self) -> Vec<EngineEvent>;
    /// Takes the latest rendered RGBA frame for `tab_id` when using software fallback.
    fn take_frame(&mut self, _tab_id: TabId) -> Option<FrameBuffer> {
        None
    }
    fn mouse_move(&mut self, _tab_id: TabId, _x: f32, _y: f32) {}
    fn mouse_button(
        &mut self,
        _tab_id: TabId,
        _button: PointerButton,
        _pressed: bool,
        _x: f32,
        _y: f32,
    ) {
    }
    fn wheel_scroll(&mut self, _tab_id: TabId, _dx: f64, _dy: f64, _x: f32, _y: f32) {}
    fn key_event(&mut self, _tab_id: TabId, _input: KeyInput) {}
    /// Requests the current vertical scroll offset (`window.scrollY`) asynchronously.
    fn poll_scroll_y(&mut self, _tab_id: TabId) {}
    /// Queues a vertical scroll position to restore once the tab finishes loading.
    fn set_pending_scroll_y(&mut self, _tab_id: TabId, _scroll_y: f32) {}
    /// Requests a lightweight downscaled thumbnail screenshot for Start Page previews.
    fn capture_thumbnail(&mut self, _tab_id: TabId, _url: &str) {}
    /// Mutes or unmutes audio output for `tab_id`.
    fn set_tab_muted(&mut self, _tab_id: TabId, _muted: bool) {}
    /// Pauses an active download by ID.
    fn pause_download(&mut self, _id: u64) {}
    /// Resumes a paused download by ID.
    fn resume_download(&mut self, _id: u64) {}
    /// Cancels an active or paused download by ID.
    fn cancel_download(&mut self, _id: u64) {}
}

/// Lightweight stub backend used when compiling without `--features servo`,
/// allowing instant iteration on the Slint UI and `browser-core`.
#[derive(Debug, Default)]
pub struct StubBackend {
    active_views: usize,
    pending_events: Vec<EngineEvent>,
}

impl StubBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active_views(&self) -> usize {
        self.active_views
    }
}

impl EngineBackend for StubBackend {
    fn name(&self) -> &'static str {
        "stub (UI shell mode — build with --features servo to attach Servo)"
    }

    fn create_view(&mut self, tab_id: TabId, initial_url: &str, _viewport: ViewportSize) {
        self.active_views += 1;
        tracing::info!(?tab_id, url = initial_url, "stub: create_view");
        self.pending_events.push(EngineEvent::LoadStateChanged {
            tab_id,
            loading: false,
        });
    }

    fn navigate(&mut self, tab_id: TabId, url: &str) {
        tracing::info!(?tab_id, url, "stub: navigate");
        self.pending_events.push(EngineEvent::UrlChanged {
            tab_id,
            url: url.to_string(),
        });
        self.pending_events.push(EngineEvent::LoadStateChanged {
            tab_id,
            loading: false,
        });
    }

    fn reload(&mut self, tab_id: TabId) {
        tracing::info!(?tab_id, "stub: reload");
    }

    fn resize(&mut self, tab_id: TabId, viewport: ViewportSize) {
        tracing::debug!(?tab_id, ?viewport, "stub: resize");
    }

    fn destroy_view(&mut self, tab_id: TabId) {
        self.active_views = self.active_views.saturating_sub(1);
        tracing::info!(?tab_id, "stub: destroy_view (RAM released)");
    }

    fn spin_event_loop(&mut self) -> Vec<EngineEvent> {
        std::mem::take(&mut self.pending_events)
    }
}
