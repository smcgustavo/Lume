//! Servo rendering engine integration behind `--features servo`.
//!
//! When a native Win32 child `HWND` (`CS_OWNDC`) is attached via `attach_surface`,
//! Servo renders directly on the **GPU** using `WindowRenderingContext` — zero CPU
//! pixel readback, zero RGBA buffer copies, native high-refresh smoothness.
//! Otherwise it gracefully falls back to `SoftwareRenderingContext`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use browser_core::TabId;
use dpi::PhysicalSize;
use euclid::Scale;
use servo::{
    Code, ConsoleLogLevel, Cursor, DeviceIntPoint, DeviceIntRect, DeviceIntSize, DevicePoint,
    EventLoopWaker, InputEvent, JSValue, Key, KeyState, KeyboardEvent, LoadStatus, Location,
    Modifiers, MouseButton, MouseButtonAction, MouseButtonEvent, MouseMoveEvent, NamedKey, Opts,
    PixelFormat, Preferences, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext,
    UserAgentPlatform, UserContentManager, UserScript, WebView, WebViewBuilder, WebViewDelegate,
    WheelDelta, WheelEvent, WheelMode, WindowRenderingContext,
};
use url::Url;

use crate::{
    EngineBackend, EngineEvent, FrameBuffer, KeyInput, PageCursor, PointerButton, ViewportSize,
};

/// Saves and restores the calling thread's current WGL context/DC on Windows so
/// Servo's `surfman` WGL calls never unbind Slint's `femtovg`/`glutin` WGL context.
#[cfg(windows)]
struct WglContextGuard {
    prev_dc: isize,
    prev_glrc: isize,
}

#[cfg(windows)]
impl WglContextGuard {
    fn save() -> Self {
        unsafe extern "system" {
            fn wglGetCurrentDC() -> isize;
            fn wglGetCurrentContext() -> isize;
        }
        unsafe {
            Self {
                prev_dc: wglGetCurrentDC(),
                prev_glrc: wglGetCurrentContext(),
            }
        }
    }
}

#[cfg(windows)]
impl Drop for WglContextGuard {
    fn drop(&mut self) {
        unsafe extern "system" {
            fn wglGetCurrentContext() -> isize;
            fn wglMakeCurrent(hdc: isize, hglrc: isize) -> i32;
        }
        unsafe {
            if self.prev_glrc != 0 && wglGetCurrentContext() != self.prev_glrc {
                let _ = wglMakeCurrent(self.prev_dc, self.prev_glrc);
            }
        }
    }
}

#[cfg(not(windows))]
struct WglContextGuard;

#[cfg(not(windows))]
impl WglContextGuard {
    fn save() -> Self {
        Self
    }
}

/// Phase-1 Web Compatibility & HTML5 `<video>` Stream Bridge injected natively via Servo's
/// `UserContentManager` before page scripts execute:
/// 1. Polyfills `requestIdleCallback`, `scrollIntoViewIfNeeded`, and `navigator.mediaCapabilities`
///    so modern SPAs (YouTube Polymer, Instagram Comet, React 18/19) don't stall or throw.
/// 2. Bridges YouTube `/watch` and `/shorts` pages onto Servo's native GStreamer `<video>` pipeline
///    using progressive H.264+AAC MP4 streams whenever `window.MediaSource` (MSE) is absent.
const LUME_SERVO_COMPAT_SCRIPT: &str = r#"
(function() {
  if (window.__lumeServoCompat) return;
  window.__lumeServoCompat = true;

  // 1. Workaround for Servo 0.9 `SVGSVGElement::serialize_and_cache_subtree` bug:
  //    HTML5 stores `xmlns="http://www.w3.org/2000/svg"` in the `http://www.w3.org/2000/xmlns/`
  //    namespace, causing Servo's `xml5ever` serializer to emit `xmlns` TWICE and `usvg` to reject
  //    inline SVGs (Google logo, YouTube logo/icons) with "default namespace is already defined".
  const XMLNS_NS = 'http://www.w3.org/2000/xmlns/';

  function sanitizeSvg(svg) {
    if (!svg || svg.nodeType !== 1 || svg.__lumeSvgFixed) return;
    svg.__lumeSvgFixed = true;
    let mutated = false;

    if (svg.hasAttribute('xmlns')) {
      svg.removeAttribute('xmlns');
      mutated = true;
    }
    if (svg.hasAttributeNS && svg.hasAttributeNS(XMLNS_NS, 'xmlns')) {
      svg.removeAttributeNS(XMLNS_NS, 'xmlns');
      mutated = true;
    }
    if (svg.attributes) {
      for (let i = svg.attributes.length - 1; i >= 0; i--) {
        const a = svg.attributes[i];
        if (a && (a.name === 'xmlns' || a.localName === 'xmlns')) {
          try {
            svg.removeAttributeNode(a);
            mutated = true;
          } catch (_) {}
        }
      }
    }

    let resolvedColor = null;
    const resolveColor = function() {
      if (resolvedColor === null) {
        try {
          resolvedColor = (window.getComputedStyle(svg).color) || '#1d1d1f';
        } catch (_) {
          resolvedColor = '#1d1d1f';
        }
      }
      return resolvedColor;
    };

    const nodes = [svg].concat(svg.querySelectorAll ? Array.from(svg.querySelectorAll('*')) : []);
    for (let i = 0; i < nodes.length; i++) {
      const el = nodes[i];
      if (el !== svg && el.tagName && el.tagName.toLowerCase() === 'svg') {
        sanitizeSvg(el);
      }
      const fill = el.getAttribute && el.getAttribute('fill');
      if (fill && fill.toLowerCase() === 'currentcolor') {
        el.setAttribute('fill', resolveColor());
        mutated = true;
      }
      const stroke = el.getAttribute && el.getAttribute('stroke');
      if (stroke && stroke.toLowerCase() === 'currentcolor') {
        el.setAttribute('stroke', resolveColor());
        mutated = true;
      }
    }

    if (!svg.hasAttribute('fill')) {
      try {
        const csFill = window.getComputedStyle(svg).fill;
        if (csFill && csFill !== 'none' && csFill.indexOf('rgb') === 0 && csFill !== 'rgb(0, 0, 0)') {
          svg.setAttribute('fill', csFill);
          mutated = true;
        }
      } catch (_) {}
    }

    if (mutated) {
      const vb = svg.getAttribute('viewBox');
      if (vb !== null) {
        svg.setAttribute('viewBox', vb);
      } else {
        svg.setAttribute('data-lume-svg', '1');
      }
    }
  }

  function observeSvgRoot(root) {
    if (!root || root.__lumeSvgObserved || typeof MutationObserver !== 'function') return;
    root.__lumeSvgObserved = true;
    const obs = new MutationObserver(function(mutations) {
      for (let i = 0; i < mutations.length; i++) {
        const added = mutations[i].addedNodes;
        for (let j = 0; j < added.length; j++) {
          if (added[j].nodeType === 1) sanitizeSubtreeSvgs(added[j]);
        }
      }
    });
    obs.observe(root, { childList: true, subtree: true });
  }

  function sanitizeSubtreeSvgs(root) {
    if (!root) return;
    if (root.nodeType === 1) {
      if (root.tagName && root.tagName.toLowerCase() === 'svg') {
        sanitizeSvg(root);
      }
      if (root.shadowRoot) {
        observeSvgRoot(root.shadowRoot);
        sanitizeSubtreeSvgs(root.shadowRoot);
      }
    }
    if (root.querySelectorAll) {
      const list = root.querySelectorAll('svg');
      for (let i = 0; i < list.length; i++) sanitizeSvg(list[i]);
      const all = root.querySelectorAll('*');
      for (let k = 0; k < all.length; k++) {
        if (all[k].shadowRoot) {
          observeSvgRoot(all[k].shadowRoot);
          sanitizeSubtreeSvgs(all[k].shadowRoot);
        }
      }
    }
  }

  if (typeof Element !== 'undefined' && Element.prototype.attachShadow) {
    const origAttachShadow = Element.prototype.attachShadow;
    Element.prototype.attachShadow = function(init) {
      const sr = origAttachShadow.call(this, init);
      try {
        observeSvgRoot(sr);
      } catch (_) {}
      return sr;
    };
  }

  if (document.documentElement) {
    observeSvgRoot(document.documentElement);
    sanitizeSubtreeSvgs(document.documentElement);
  }
  window.addEventListener('DOMContentLoaded', function() {
    if (document.documentElement) {
      observeSvgRoot(document.documentElement);
      sanitizeSubtreeSvgs(document.documentElement);
    }
  });
  window.addEventListener('load', function() {
    if (document.documentElement) sanitizeSubtreeSvgs(document.documentElement);
  });

  // 2. Standard scheduler & DOM convenience polyfills expected by modern SPAs
  if (typeof window.requestIdleCallback !== 'function') {
    window.requestIdleCallback = function(cb) {
      const start = Date.now();
      return setTimeout(function() {
        cb({
          didTimeout: false,
          timeRemaining: function() { return Math.max(0, 50 - (Date.now() - start)); }
        });
      }, 1);
    };
    window.cancelIdleCallback = function(id) { clearTimeout(id); };
  }

  if (typeof Element !== 'undefined' && !Element.prototype.scrollIntoViewIfNeeded) {
    Element.prototype.scrollIntoViewIfNeeded = function() {
      if (this.scrollIntoView) this.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    };
  }

  if (typeof navigator !== 'undefined' && !navigator.mediaCapabilities) {
    navigator.mediaCapabilities = {
      decodingInfo: function() {
        return Promise.resolve({ supported: true, smooth: true, powerEfficient: true });
      }
    };
  }

  // 2. YouTube progressive HTML5 <video> bridge for Servo + GStreamer (while native MSE is absent)
  const host = (location && location.hostname) ? location.hostname.toLowerCase() : '';
  if ((host === 'www.youtube.com' || host === 'm.youtube.com' || host === 'youtube.com')
      && typeof window.MediaSource === 'undefined') {

    let activeVideoId = null;
    let attemptedVideoId = null;
    let resolvingId = null;
    let candidateQueue = [];
    let currentCandidateIdx = 0;

    function ensureYouTubeBridgeStyles() {
      if (document.getElementById('__lume_yt_style')) return;
      const head = document.head || document.documentElement;
      if (!head) return;
      const style = document.createElement('style');
      style.id = '__lume_yt_style';
      style.textContent =
        '#__lume_yt_video {' +
        '  visibility: visible !important;' +
        '  opacity: 1 !important;' +
        '  display: block !important;' +
        '  pointer-events: auto !important;' +
        '  width: 100% !important;' +
        '  height: 100% !important;' +
        '  max-height: 78vh !important;' +
        '  background: #000 !important;' +
        '  position: relative !important;' +
        '  z-index: 9999 !important;' +
        '  object-fit: contain !important;' +
        '}' +
        'ytd-watch-flexy #movie_player,' +
        'ytd-watch-flexy #player-container-inner,' +
        'ytd-watch-flexy #player-container,' +
        'ytd-watch-flexy ytd-player {' +
        '  visibility: visible !important;' +
        '}';
      head.appendChild(style);
    }

    function extractVideoId() {
      try {
        const u = new URL(location.href);
        if (u.pathname === '/watch') return u.searchParams.get('v');
        if (u.pathname.startsWith('/shorts/')) return u.pathname.split('/')[2] || null;
      } catch (_) {}
      return null;
    }

    function pickBestStreams(streamingData, profileName) {
      if (!streamingData) return null;
      const fmts = Array.isArray(streamingData.formats) ? streamingData.formats : [];
      const muxed = fmts
        .filter(f => f && typeof f.url === 'string' && f.url.length > 0
          && (!f.mimeType || f.mimeType.indexOf('video/mp4') !== -1 || f.mimeType.indexOf('video/webm') !== -1))
        .sort((a, b) => (b.height || 0) - (a.height || 0));
      if (muxed.length > 0) {
        return {
          videoUrl: muxed[0].url,
          audioUrl: null,
          contentLength: Number(muxed[0].contentLength || 0) || 0,
          label: profileName + ':muxed-' + (muxed[0].height || 'sd')
        };
      }

      // Fallback to direct unencrypted adaptiveFormats (720p/480p H.264/VP9 video + AAC/Opus audio)
      const adaptive = Array.isArray(streamingData.adaptiveFormats) ? streamingData.adaptiveFormats : [];
      const videos = adaptive
        .filter(f => f && typeof f.url === 'string' && f.url.length > 0 && f.mimeType
          && (f.mimeType.indexOf('video/mp4; codecs="avc1') === 0 || f.mimeType.indexOf('video/webm; codecs="vp9') === 0 || f.mimeType.indexOf('video/webm; codecs="vp8') === 0)
          && (f.height || 0) <= 720)
        .sort((a, b) => (b.height || 0) - (a.height || 0));
      const audios = adaptive
        .filter(f => f && typeof f.url === 'string' && f.url.length > 0 && f.mimeType
          && (f.mimeType.indexOf('audio/mp4') === 0 || f.mimeType.indexOf('audio/webm') === 0))
        .sort((a, b) => (b.bitrate || 0) - (a.bitrate || 0));

      if (videos.length > 0) {
        return {
          videoUrl: videos[0].url,
          audioUrl: audios.length > 0 ? audios[0].url : null,
          contentLength: Number(videos[0].contentLength || 0) || 0,
          label: profileName + ':adaptive-' + (videos[0].height || 'hd')
        };
      }

      if (typeof streamingData.hlsManifestUrl === 'string' && streamingData.hlsManifestUrl.length > 0) {
        return {
          videoUrl: streamingData.hlsManifestUrl,
          audioUrl: null,
          contentLength: 0,
          label: profileName + ':hls'
        };
      }
      return null;
    }

    async function probeStreamPlayable(url, contentLength) {
      if (!url) return false;
      try {
        // Test past the ~512 KiB gate when possible so PO-token-blocked URLs are rejected early.
        const rangeHeader = (contentLength && contentLength > 1048576)
          ? 'bytes=524288-525311'
          : 'bytes=0-1023';
        const resp = await fetch(url, {
          method: 'GET',
          credentials: 'omit',
          headers: { Range: rangeHeader }
        });
        const ok = resp.status === 200 || resp.status === 206;
        if (resp.body && typeof resp.body.cancel === 'function') {
          resp.body.cancel().catch(function() {});
        }
        if (!ok) {
          console.warn('[LumeVideo] Probe rejected status=' + resp.status + ' range=' + rangeHeader);
        }
        return ok;
      } catch (e) {
        // On network/CORS probe failure, don't hard-block GStreamer from attempting direct playback.
        console.warn('[LumeVideo] Probe skipped err=' + e);
        return true;
      }
    }

    async function fetchDirectStreams(videoId) {
      const candidates = [];

      // 1. Check initial embedded player response first (only if it matches the active videoId)
      const initial = window.ytInitialPlayerResponse;
      if (initial && initial.videoDetails && initial.videoDetails.videoId === videoId) {
        const direct = pickBestStreams(initial.streamingData, 'INITIAL');
        if (direct) candidates.push(direct);
      }

      // 2. Same-origin InnerTube fallback using progressive/unencrypted-capable client profiles.
      //    Omit web visitorData to avoid cross-client session mismatch on SPA navigations.
      const apiKeyMatch = document.documentElement && document.documentElement.innerHTML
        ? document.documentElement.innerHTML.match(/"INNERTUBE_API_KEY":"([^"]+)"/)
        : null;
      const endpoint = apiKeyMatch
        ? ('/youtubei/v1/player?key=' + encodeURIComponent(apiKeyMatch[1]) + '&prettyPrint=false')
        : '/youtubei/v1/player?prettyPrint=false';

      const profiles = [
        {
          id: '3',
          ver: '20.10.38',
          client: {
            clientName: 'ANDROID',
            clientVersion: '20.10.38',
            androidSdkVersion: 34,
            osName: 'Android',
            osVersion: '14'
          }
        },
        {
          id: '5',
          ver: '20.10.4',
          client: {
            clientName: 'IOS',
            clientVersion: '20.10.4',
            deviceMake: 'Apple',
            deviceModel: 'iPhone16,2',
            osName: 'iPhone',
            osVersion: '18.3.2.22D82'
          }
        },
        {
          id: '28',
          ver: '1.60.19',
          client: {
            clientName: 'ANDROID_VR',
            clientVersion: '1.60.19',
            deviceMake: 'Oculus',
            deviceModel: 'Quest 3',
            osName: 'Android',
            osVersion: '12L',
            androidSdkVersion: 32
          }
        }
      ];

      for (const p of profiles) {
        try {
          const resp = await fetch(endpoint, {
            method: 'POST',
            credentials: 'omit',
            headers: {
              'Content-Type': 'application/json',
              'X-YouTube-Client-Name': p.id,
              'X-YouTube-Client-Version': p.ver
            },
            body: JSON.stringify({
              videoId: videoId,
              context: { client: Object.assign({ hl: 'pt', gl: 'BR' }, p.client) },
              contentCheckOk: true,
              racyCheckOk: true
            })
          });
          if (!resp.ok) {
            console.warn('[LumeVideo] InnerTube profile=' + p.client.clientName + ' status=' + resp.status);
            continue;
          }
          const data = await resp.json();
          const st = data && data.playabilityStatus && data.playabilityStatus.status;
          const sd = data && data.streamingData;
          const fLen = (sd && Array.isArray(sd.formats)) ? sd.formats.length : 0;
          const aLen = (sd && Array.isArray(sd.adaptiveFormats)) ? sd.adaptiveFormats.length : 0;
          console.warn('[LumeVideo] InnerTube profile=' + p.client.clientName + ' playability=' + st + ' formats=' + fLen + ' adaptive=' + aLen);
          const picked = pickBestStreams(sd, p.client.clientName);
          if (picked) {
            const playable = await probeStreamPlayable(picked.videoUrl, picked.contentLength);
            if (playable) {
              candidates.unshift(picked);
              break;
            }
            candidates.push(picked);
          }
        } catch (e) {
          console.warn('[LumeVideo] InnerTube err=' + e);
        }
      }
      return candidates;
    }

    function getActivePlayerContainer() {
      return document.querySelector('ytd-watch-flexy #movie_player')
        || document.querySelector('ytd-watch-flexy #player-container-inner')
        || document.querySelector('ytd-watch-flexy #player-container')
        || document.querySelector('ytd-watch-flexy ytd-player')
        || document.querySelector('#movie_player')
        || document.querySelector('#player-container-inner')
        || document.querySelector('#player-container')
        || document.querySelector('ytd-player')
        || document.querySelector('#player');
    }

    function mountNativeVideo(videoId, streams) {
      ensureYouTubeBridgeStyles();
      const container = getActivePlayerContainer();
      if (!container) return false;

      let player = document.getElementById('__lume_yt_video');
      let audio = document.getElementById('__lume_yt_audio');
      if (!player || player.parentElement !== container) {
        if (player) player.remove();
        if (audio) { audio.pause(); audio.remove(); audio = null; }
        player = document.createElement('video');
        player.id = '__lume_yt_video';
        player.controls = true;
        player.autoplay = true;
        player.playsInline = true;
        player.style.setProperty('width', '100%', 'important');
        player.style.setProperty('height', '100%', 'important');
        player.style.setProperty('max-height', '78vh', 'important');
        player.style.setProperty('background', '#000', 'important');
        player.style.setProperty('display', 'block', 'important');
        player.style.setProperty('visibility', 'visible', 'important');
        player.style.setProperty('opacity', '1', 'important');
        player.style.setProperty('position', 'relative', 'important');
        player.style.setProperty('z-index', '9999', 'important');
        player.style.setProperty('object-fit', 'contain', 'important');
        while (container.firstChild) container.removeChild(container.firstChild);
        container.appendChild(player);
      } else {
        player.style.setProperty('visibility', 'visible', 'important');
        player.style.setProperty('opacity', '1', 'important');
      }

      if (streams.audioUrl && !audio) {
        audio = document.createElement('audio');
        audio.id = '__lume_yt_audio';
        audio.autoplay = true;
        audio.style.display = 'none';
        container.appendChild(audio);
        player.addEventListener('play', function() {
          const a = document.getElementById('__lume_yt_audio');
          if (a) a.play().catch(function(){});
        });
        player.addEventListener('pause', function() {
          const a = document.getElementById('__lume_yt_audio');
          if (a) a.pause();
        });
        player.addEventListener('seeking', function() {
          const a = document.getElementById('__lume_yt_audio');
          if (a) a.currentTime = player.currentTime;
        });
        player.addEventListener('ratechange', function() {
          const a = document.getElementById('__lume_yt_audio');
          if (a) a.playbackRate = player.playbackRate;
        });
        player.addEventListener('volumechange', function() {
          const a = document.getElementById('__lume_yt_audio');
          if (a) { a.volume = player.volume; a.muted = player.muted; }
        });
        player.addEventListener('timeupdate', function() {
          const a = document.getElementById('__lume_yt_audio');
          if (a && !player.paused && Math.abs(a.currentTime - player.currentTime) > 0.35) {
            a.currentTime = player.currentTime;
          }
        });
      } else if (!streams.audioUrl && audio) {
        audio.pause();
        audio.remove();
        audio = null;
      }

      const streamKey = videoId + '|' + streams.label;
      if (player.dataset.streamKey !== streamKey) {
        player.dataset.vid = videoId;
        player.dataset.streamKey = streamKey;
        player.src = streams.videoUrl;
        if (audio && streams.audioUrl) {
          audio.src = streams.audioUrl;
        }
        player.addEventListener('loadeddata', function() {
          console.warn('[LumeVideo] Servo+GStreamer YouTube PLAYING (' + streams.label + ') readyState=' + player.readyState + ' ' + player.videoWidth + 'x' + player.videoHeight);
        }, { once: true });
        player.addEventListener('error', function() {
          const code = player.error ? player.error.code : 'unknown';
          console.error('[LumeVideo] Servo+GStreamer video error (' + streams.label + ') code=' + code);
          if (extractVideoId() === videoId && currentCandidateIdx + 1 < candidateQueue.length) {
            currentCandidateIdx++;
            const fallback = candidateQueue[currentCandidateIdx];
            console.warn('[LumeVideo] Retrying with fallback stream (' + fallback.label + ')');
            mountNativeVideo(videoId, fallback);
          }
        }, { once: true });
        const p = player.play();
        if (p && typeof p.catch === 'function') p.catch(function() {});
        if (audio && streams.audioUrl) {
          const ap = audio.play();
          if (ap && typeof ap.catch === 'function') ap.catch(function() {});
        }
      }
      return true;
    }

    async function syncYouTubeVideo() {
      const vid = extractVideoId();
      if (!vid) {
        const old = document.getElementById('__lume_yt_video');
        if (old) {
          old.pause();
          old.removeAttribute('src');
          old.remove();
        }
        const oldA = document.getElementById('__lume_yt_audio');
        if (oldA) {
          oldA.pause();
          oldA.removeAttribute('src');
          oldA.remove();
        }
        activeVideoId = null;
        attemptedVideoId = null;
        candidateQueue = [];
        currentCandidateIdx = 0;
        return;
      }
      if (vid === activeVideoId || vid === attemptedVideoId || vid === resolvingId) return;
      resolvingId = vid;
      const candidates = await fetchDirectStreams(vid);
      resolvingId = null;
      attemptedVideoId = vid;
      if (!candidates || candidates.length === 0) {
        console.warn('[LumeVideo] No progressive/adaptive stream found for videoId=' + vid);
        return;
      }
      candidateQueue = candidates;
      currentCandidateIdx = 0;
      const chosen = candidateQueue[0];
      let attempts = 0;
      const timer = setInterval(function() {
        attempts++;
        if (mountNativeVideo(vid, chosen) || attempts > 25) {
          clearInterval(timer);
          if (attempts <= 25) activeVideoId = vid;
        }
      }, 200);
    }

    function unhideStuckYouTubeContainers() {
      const path = location.pathname || '/';
      let selector = '';
      if (path === '/results') {
        selector = 'ytd-search[hidden], ytd-search ytd-two-column-search-results-renderer[hidden], ytd-search ytd-section-list-renderer[hidden]';
      } else if (path === '/watch' || path.startsWith('/shorts/')) {
        selector = 'ytd-watch-flexy[hidden], ytd-shorts[hidden], ytd-watch-flexy #movie_player[hidden], ytd-watch-flexy #player-container-inner[hidden], ytd-watch-flexy #player-container[hidden]';
      } else {
        selector = 'ytd-browse:not([hidden]) ytd-two-column-browse-results-renderer[hidden], ytd-browse:not([hidden]) ytd-rich-grid-renderer[hidden], ytd-browse:not([hidden]) ytd-section-list-renderer[hidden]';
        const browses = document.querySelectorAll('ytd-browse');
        if (browses.length > 0 && Array.from(browses).every(b => b.hasAttribute('hidden'))) {
          for (let i = browses.length - 1; i >= 0; i--) {
            if (browses[i].children.length > 0) {
              browses[i].removeAttribute('hidden');
              break;
            }
          }
        }
      }
      if (!selector) return;
      const stuck = document.querySelectorAll(selector);
      for (let i = 0; i < stuck.length; i++) {
        if (stuck[i].children.length > 0) {
          stuck[i].removeAttribute('hidden');
        }
      }
    }

    function syncYouTubeRoute() {
      if (document.documentElement) sanitizeSubtreeSvgs(document.documentElement);
      unhideStuckYouTubeContainers();
      syncYouTubeVideo();
    }

    window.addEventListener('DOMContentLoaded', syncYouTubeRoute);
    window.addEventListener('load', syncYouTubeRoute);
    window.addEventListener('yt-navigate-finish', syncYouTubeRoute);
    window.addEventListener('popstate', syncYouTubeRoute);
    if (document.readyState !== 'loading') {
      setTimeout(syncYouTubeRoute, 100);
    }
    setInterval(syncYouTubeRoute, 1200);
  }
})();
"#;

/// Tunes Servo 0.9 `Preferences` specifically for a low-RAM desktop browser
/// while keeping real-world web compatibility intact.
fn low_ram_preferences() -> Preferences {
    let mut prefs = Preferences::default();

    // CRITICAL: `Preferences::default()` leaves `user_agent` EMPTY (`""`), which causes
    // major sites like YouTube and Instagram to reject requests or serve broken fallbacks.
    prefs.user_agent = match std::env::var("LUME_UA").as_deref() {
        Ok("firefox") => {
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:136.0) Gecko/20100101 Firefox/136.0"
                .to_string()
        }
        Ok(custom) if !custom.trim().is_empty() => custom.to_string(),
        _ => UserAgentPlatform::default().to_user_agent_string(),
    };

    // Enable safe, battle-tested web-compat APIs that Servo 0.9 leaves behind flags by default
    // (fixes lazy-loaded feeds, YouTube Web Components, SubtleCrypto, modern CSS layout).
    let compat_enabled = std::env::var("LUME_COMPAT_PREFS").as_deref() != Ok("0");
    if compat_enabled {
        prefs.dom_intersection_observer_enabled = true;
        prefs.dom_crypto_subtle_enabled = true;
        prefs.dom_fontface_enabled = true;
        prefs.dom_visual_viewport_enabled = true;
        prefs.layout_css_aspect_ratio_enabled = true;
        prefs.layout_css_container_queries_enabled = true;
        prefs.layout_css_webkit_text_fill_color_enabled = true;
        prefs.layout_css_columns_enabled = true;
    }

    // Keep riskier experimental DOM/CSS features off by default to prevent multi-tab crashes
    // (IndexedDB storage races, shared adoptedStyleSheets mutations, backdrop-filter passes).
    if std::env::var("LUME_EXPERIMENTAL_DOM").as_deref() == Ok("1") {
        prefs.dom_indexeddb_enabled = true;
        prefs.dom_adoptedstylesheet_enabled = true;
        prefs.dom_web_animations_enabled = true;
        prefs.layout_css_backdrop_filter_enabled = true;
    }

    // Default to 1 layout thread + serial CSS parsing: eliminates `StyleThread#1` access
    // violations on giant SPA stylesheets AND cuts idle worker threads significantly.
    prefs.layout_threads = 1;
    prefs.dom_parallel_css_parsing_enabled = false;
    // Prevent SpiderMonkey from spawning 8-12 off-thread JIT helper threads on multi-core CPUs.
    prefs.js_offthread_compilation_enabled = false;

    if let Some(n) = std::env::var("LUME_LAYOUT_THREADS").ok().and_then(|v| v.parse::<u64>().ok()) {
        prefs.layout_threads = n.max(1);
    }
    if std::env::var("LUME_DISABLE_STYLE_SHARING").as_deref() == Ok("1") {
        prefs.layout_style_sharing_cache_enabled = false;
    }
    if std::env::var("LUME_DISABLE_JIT").as_deref() == Ok("1") {
        prefs.js_disable_jit = true;
    }
    if std::env::var("LUME_DISABLE_WEBGL").as_deref() == Ok("1") {
        prefs.webgl_testing_context_creation_error = true;
    }
    tracing::info!(
        user_agent = %prefs.user_agent,
        layout_threads = prefs.layout_threads,
        parallel_css = prefs.dom_parallel_css_parsing_enabled,
        offthread_js = prefs.js_offthread_compilation_enabled,
        style_sharing = prefs.layout_style_sharing_cache_enabled,
        js_disable_jit = prefs.js_disable_jit,
        "Configured Servo preferences"
    );

    // Offload HTTP cache to a SQLite FILE on disk (not a directory!).
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let dir = std::path::Path::new(&local).join("Lume").join("http_cache");
        let _ = std::fs::create_dir_all(&dir);
        let db_file = dir.join("cache.sqlite");
        prefs.network_http_disk_cache = db_file.to_string_lossy().into_owned();
        prefs.network_http_disk_cache_size = 64 * 1024 * 1024;
    }

    // Do not hoard 20 live bfcache pipelines per tab in RAM; `browser-core`
    // already tracks back/forward URL history cleanly.
    prefs.session_history_max_length = 1;

    // Keep the in-memory HTTP cache weight small.
    prefs.network_http_cache_size = 64;

    // SpiderMonkey GC tuning:
    // - Keep incremental, compacting, AND per-zone GC disabled (`false`) as required by
    //   Servo 0.9's non-barriered multi-tab `ScriptThread` invariants (fixes crashes when
    //   opening Google + YouTube simultaneously across two JS zones).
    prefs.js_mem_gc_incremental_enabled = false;
    prefs.js_mem_gc_compacting_enabled = false;
    prefs.js_mem_gc_per_zone_enabled = false;
    prefs.js_mem_gc_empty_chunk_count_min = 0;
    prefs.js_mem_gc_malloc_threshold_base_mb = 24;
    prefs.js_mem_gc_urgent_threshold_mb = 16;
    prefs.js_mem_gc_high_frequency_low_limit_mb = 48;
    prefs.js_mem_gc_high_frequency_high_limit_mb = 128;
    prefs.js_mem_gc_low_frequency_heap_growth = 135;
    prefs.js_mem_gc_high_frequency_heap_growth_min = 120;
    prefs.js_mem_gc_high_frequency_heap_growth_max = 180;

    // Keep background worker pools ultra-lean to minimize thread stacks & allocator arenas.
    prefs.thread_pool_workers_max = 1;
    prefs.thread_pool_async_runtime_workers_max = 2;
    prefs.thread_pool_webrender_workers_max = 1;
    prefs.thread_pool_canvas_workers = 1;
    prefs.thread_pool_fallback_workers = 1;

    prefs
}

fn downsample_rgba(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> FrameBuffer {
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

fn convert_servo_image_to_rgba(img: &servo::Image) -> Option<FrameBuffer> {
    let w = img.width;
    let h = img.height;
    if w == 0 || h == 0 {
        return None;
    }
    let raw = img.data();
    let rgba = match img.format {
        PixelFormat::RGBA8 => {
            if raw.len() < (w * h * 4) as usize {
                return None;
            }
            raw[..(w * h * 4) as usize].to_vec()
        }
        PixelFormat::BGRA8 => {
            if raw.len() < (w * h * 4) as usize {
                return None;
            }
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for px in raw[..(w * h * 4) as usize].chunks_exact(4) {
                out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
            }
            out
        }
        PixelFormat::RGB8 => {
            if raw.len() < (w * h * 3) as usize {
                return None;
            }
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for px in raw[..(w * h * 3) as usize].chunks_exact(3) {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        }
        PixelFormat::KA8 => {
            if raw.len() < (w * h * 2) as usize {
                return None;
            }
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for px in raw[..(w * h * 2) as usize].chunks_exact(2) {
                out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
            out
        }
        PixelFormat::K8 => {
            if raw.len() < (w * h) as usize {
                return None;
            }
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for &g in &raw[..(w * h) as usize] {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
    };

    if w > 64 || h > 64 {
        let scale = (64.0 / w.max(h) as f32).min(1.0);
        let nw = (w as f32 * scale).round().max(1.0) as u32;
        let nh = (h as f32 * scale).round().max(1.0) as u32;
        Some(downsample_rgba(&rgba, w, h, nw, nh))
    } else {
        Some(FrameBuffer {
            width: w,
            height: h,
            rgba,
        })
    }
}

fn map_cursor(cursor: Cursor) -> PageCursor {
    match cursor {
        Cursor::Pointer => PageCursor::Pointer,
        Cursor::Text | Cursor::VerticalText => PageCursor::Text,
        Cursor::Grab => PageCursor::Grab,
        Cursor::Grabbing => PageCursor::Grabbing,
        Cursor::Wait | Cursor::Progress => PageCursor::Wait,
        Cursor::Crosshair => PageCursor::Crosshair,
        Cursor::NotAllowed | Cursor::NoDrop => PageCursor::NotAllowed,
        _ => PageCursor::Default,
    }
}

fn map_key(text: &str) -> Option<Key> {
    match text {
        "\u{8}" => Some(Key::Named(NamedKey::Backspace)),
        "\n" | "\r" => Some(Key::Named(NamedKey::Enter)),
        "\t" => Some(Key::Named(NamedKey::Tab)),
        "\u{1b}" => Some(Key::Named(NamedKey::Escape)),
        "\u{7f}" => Some(Key::Named(NamedKey::Delete)),
        "\u{F700}" => Some(Key::Named(NamedKey::ArrowUp)),
        "\u{F701}" => Some(Key::Named(NamedKey::ArrowDown)),
        "\u{F702}" => Some(Key::Named(NamedKey::ArrowLeft)),
        "\u{F703}" => Some(Key::Named(NamedKey::ArrowRight)),
        "\u{F729}" => Some(Key::Named(NamedKey::Home)),
        "\u{F72B}" => Some(Key::Named(NamedKey::End)),
        "\u{F72C}" => Some(Key::Named(NamedKey::PageUp)),
        "\u{F72D}" => Some(Key::Named(NamedKey::PageDown)),
        s if !s.is_empty() && !s.chars().any(|c| c.is_control()) => {
            Some(Key::Character(s.to_string()))
        }
        _ => None,
    }
}

#[derive(Clone, Default)]
struct NoopWaker;

impl EventLoopWaker for NoopWaker {
    fn clone_box(&self) -> Box<dyn EventLoopWaker> {
        Box::new(self.clone())
    }

    fn wake(&self) {
        // Driven by the monitor-Hz pump timer.
    }
}

struct TabDelegate {
    tab_id: TabId,
    events: Rc<RefCell<Vec<EngineEvent>>>,
    dirty_frames: Rc<RefCell<HashSet<TabId>>>,
    pending_scroll_restore: Rc<RefCell<HashMap<TabId, f32>>>,
}

impl WebViewDelegate for TabDelegate {
    fn notify_url_changed(&self, _webview: WebView, url: Url) {
        self.events.borrow_mut().push(EngineEvent::UrlChanged {
            tab_id: self.tab_id,
            url: url.into(),
        });
    }

    fn notify_page_title_changed(&self, _webview: WebView, title: Option<String>) {
        if let Some(title) = title.filter(|t| !t.trim().is_empty()) {
            self.events.borrow_mut().push(EngineEvent::TitleChanged {
                tab_id: self.tab_id,
                title,
            });
        }
    }

    fn notify_load_status_changed(&self, webview: WebView, status: LoadStatus) {
        let loading = !matches!(status, LoadStatus::Complete);
        if !loading {
            if let Some(saved_y) = self.pending_scroll_restore.borrow_mut().remove(&self.tab_id) {
                if saved_y > 1.0 {
                    let script = format!(
                        "window.scrollTo({{ top: {saved_y:.1}, behavior: 'instant' }});"
                    );
                    webview.evaluate_javascript(script, |_| {});
                }
            }
            self.dirty_frames.borrow_mut().insert(self.tab_id);
        }
        self.events
            .borrow_mut()
            .push(EngineEvent::LoadStateChanged {
                tab_id: self.tab_id,
                loading,
            });
    }

    fn notify_favicon_changed(&self, webview: WebView) {
        if let Some(fav) = webview.favicon() {
            if let Some(image) = convert_servo_image_to_rgba(&fav) {
                self.events.borrow_mut().push(EngineEvent::FaviconChanged {
                    tab_id: self.tab_id,
                    image,
                });
            }
        }
    }

    fn notify_cursor_changed(&self, _webview: WebView, cursor: Cursor) {
        self.events.borrow_mut().push(EngineEvent::CursorChanged {
            tab_id: self.tab_id,
            cursor: map_cursor(cursor),
        });
    }

    fn notify_new_frame_ready(&self, _webview: WebView) {
        self.dirty_frames.borrow_mut().insert(self.tab_id);
    }

    fn notify_crashed(&self, _webview: WebView, reason: String, backtrace: Option<String>) {
        tracing::error!(tab_id = ?self.tab_id, %reason, ?backtrace, "Servo WebView crashed");
        self.events.borrow_mut().push(EngineEvent::Crashed {
            tab_id: self.tab_id,
            reason,
        });
    }

    fn show_console_message(&self, _webview: WebView, level: ConsoleLogLevel, message: String) {
        match level {
            ConsoleLogLevel::Error => {
                tracing::error!(tab_id = ?self.tab_id, "[JS] {message}");
            }
            ConsoleLogLevel::Warn => {
                tracing::warn!(tab_id = ?self.tab_id, "[JS] {message}");
            }
            _ => {}
        }
    }
}

enum ViewContext {
    Gpu(Rc<WindowRenderingContext>),
    Software(Rc<SoftwareRenderingContext>),
}

struct ServoViewEntry {
    webview: WebView,
    context: ViewContext,
    viewport: ViewportSize,
    current_url: String,
}

pub struct ServoBackend {
    servo: Servo,
    user_content_manager: Rc<UserContentManager>,
    /// Shared GPU rendering context attached to our dedicated Win32 child HWND.
    gpu_context: Option<Rc<WindowRenderingContext>>,
    scale_factor: f32,
    views: HashMap<TabId, ServoViewEntry>,
    frames: HashMap<TabId, FrameBuffer>,
    events: Rc<RefCell<Vec<EngineEvent>>>,
    dirty_frames: Rc<RefCell<HashSet<TabId>>>,
    pending_scroll_restore: Rc<RefCell<HashMap<TabId, f32>>>,
}

impl ServoBackend {
    pub fn new() -> Self {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

        let mut opts = Opts::default();
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let profile_dir = std::path::Path::new(&local).join("Lume").join("profile");
            let _ = std::fs::create_dir_all(&profile_dir);
            let _ = std::fs::create_dir_all(profile_dir.join("clientstorage").join("default_v1"));
            opts.config_dir = Some(profile_dir);
        }

        let servo = ServoBuilder::default()
            .opts(opts)
            .preferences(low_ram_preferences())
            .event_loop_waker(Box::new(NoopWaker))
            .build();
        let user_content_manager = Rc::new(UserContentManager::new(&servo));
        user_content_manager.add_script(Rc::new(UserScript::from(LUME_SERVO_COMPAT_SCRIPT)));
        if let Ok(extra_path) = std::env::var("LUME_EXTRA_USERSCRIPT") {
            if let Ok(extra_js) = std::fs::read_to_string(&extra_path) {
                user_content_manager.add_script(Rc::new(UserScript::from(extra_js)));
            }
        }
        tracing::info!(
            "ServoBackend initialized (servo 0.9, low-RAM preferences + UserContentManager)"
        );

        Self {
            servo,
            user_content_manager,
            gpu_context: None,
            scale_factor: 1.0,
            views: HashMap::new(),
            frames: HashMap::new(),
            events: Rc::new(RefCell::new(Vec::new())),
            dirty_frames: Rc::new(RefCell::new(HashSet::new())),
            pending_scroll_restore: Rc::new(RefCell::new(HashMap::new())),
        }
    }

    fn parse_url(raw: &str) -> Url {
        Url::parse(raw).unwrap_or_else(|_| Url::parse("about:blank").expect("valid about:blank"))
    }

    fn clamp_viewport(viewport: ViewportSize) -> ViewportSize {
        ViewportSize {
            width: viewport.width.max(1),
            height: viewport.height.max(1),
        }
    }

    fn build_webview_entry(
        &self,
        tab_id: TabId,
        url_str: &str,
        viewport: ViewportSize,
    ) -> Option<ServoViewEntry> {
        let _guard = WglContextGuard::save();
        let phys = PhysicalSize::new(viewport.width, viewport.height);
        let delegate = Rc::new(TabDelegate {
            tab_id,
            events: self.events.clone(),
            dirty_frames: self.dirty_frames.clone(),
            pending_scroll_restore: self.pending_scroll_restore.clone(),
        });

        let (context, webview) = if let Some(gpu_ctx) = self.gpu_context.clone() {
            let _ = gpu_ctx.make_current();
            // IMPORTANT: If no WebView/Painter exists yet, ensure `gpu_ctx` starts at `phys`.
            // If a Painter already exists, do NOT mutate `gpu_ctx.resize(phys)` before
            // `webview.resize(phys)`, otherwise `Painter::resize_rendering_context` sees
            // `old_size == new_size` and skips resizing WebRender's document view!
            if self.views.is_empty() && gpu_ctx.size() != phys {
                gpu_ctx.resize(phys);
            }
            let wv = WebViewBuilder::new(&self.servo, gpu_ctx.clone())
                .url(Self::parse_url(url_str))
                .hidpi_scale_factor(Scale::new(self.scale_factor))
                .user_content_manager(self.user_content_manager.clone())
                .delegate(delegate)
                .build();
            if gpu_ctx.size() != phys {
                wv.resize(phys);
            }
            wv.show();
            (ViewContext::Gpu(gpu_ctx), wv)
        } else {
            let Ok(sw_ctx) = SoftwareRenderingContext::new(phys).map(Rc::new) else {
                tracing::error!(?tab_id, ?viewport, "Failed to create SoftwareRenderingContext");
                return None;
            };
            let _ = sw_ctx.make_current();
            let wv = WebViewBuilder::new(&self.servo, sw_ctx.clone())
                .url(Self::parse_url(url_str))
                .hidpi_scale_factor(Scale::new(self.scale_factor))
                .user_content_manager(self.user_content_manager.clone())
                .delegate(delegate)
                .build();
            wv.show();
            (ViewContext::Software(sw_ctx), wv)
        };

        Some(ServoViewEntry {
            webview,
            context,
            viewport,
            current_url: url_str.to_string(),
        })
    }
}

impl Default for ServoBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl EngineBackend for ServoBackend {
    fn name(&self) -> &'static str {
        if self.gpu_context.is_some() {
            "Servo 0.9 · GPU"
        } else {
            "Servo 0.9 · CPU"
        }
    }

    fn uses_native_surface(&self) -> bool {
        self.gpu_context.is_some()
    }

    fn set_scale_factor(&mut self, scale_factor: f32) {
        let sf = scale_factor.clamp(0.5, 4.0);
        if (self.scale_factor - sf).abs() > f32::EPSILON {
            self.scale_factor = sf;
            let _guard = WglContextGuard::save();
            for (tab_id, entry) in &self.views {
                entry.webview.set_hidpi_scale_factor(Scale::new(sf));
                self.dirty_frames.borrow_mut().insert(*tab_id);
            }
        }
    }

    fn request_repaint(&mut self, tab_id: TabId) {
        if self.views.contains_key(&tab_id) {
            self.dirty_frames.borrow_mut().insert(tab_id);
        }
    }

    #[cfg(windows)]
    fn attach_surface(&mut self, hwnd: isize, viewport: ViewportSize) {
        use std::num::NonZeroIsize;
        use raw_window_handle::{
            DisplayHandle, RawDisplayHandle, RawWindowHandle, Win32WindowHandle, WindowHandle,
            WindowsDisplayHandle,
        };

        let Some(nz) = NonZeroIsize::new(hwnd) else {
            tracing::error!("Cannot attach null HWND");
            return;
        };
        let _guard = WglContextGuard::save();
        let viewport = Self::clamp_viewport(viewport);
        let phys = PhysicalSize::new(viewport.width, viewport.height);

        let raw_display = RawDisplayHandle::Windows(WindowsDisplayHandle::new());
        let raw_window = RawWindowHandle::Win32(Win32WindowHandle::new(nz));

        let ctx = unsafe {
            let display_handle = DisplayHandle::borrow_raw(raw_display);
            let window_handle = WindowHandle::borrow_raw(raw_window);
            WindowRenderingContext::new(display_handle, window_handle, phys)
        };

        match ctx {
            Ok(context) => {
                let _ = context.make_current();
                tracing::info!(?viewport, "GPU WindowRenderingContext attached to child HWND");
                self.gpu_context = Some(Rc::new(context));
            }
            Err(err) => {
                tracing::error!(
                    ?err,
                    "Failed to create GPU WindowRenderingContext; falling back to CPU"
                );
            }
        }
    }

    fn create_view(&mut self, tab_id: TabId, initial_url: &str, viewport: ViewportSize) {
        let _guard = WglContextGuard::save();
        let viewport = Self::clamp_viewport(viewport);

        // Reuse existing WebView instead of reloading on tab switch.
        if let Some(existing) = self.views.get_mut(&tab_id) {
            if existing.viewport != viewport {
                existing.viewport = viewport;
                existing
                    .webview
                    .resize(PhysicalSize::new(viewport.width, viewport.height));
            }
            // Hide all other live views sharing the GPU surface before showing this one.
            let target_id = tab_id;
            for (other_id, other) in &self.views {
                if *other_id != target_id {
                    other.webview.hide();
                }
            }
            self.views
                .get(&target_id)
                .expect("checked exists")
                .webview
                .show();
            self.dirty_frames.borrow_mut().insert(target_id);
            self.servo.spin_event_loop();
            return;
        }

        // Hide any other live views sharing the GPU surface before showing the new one.
        for other in self.views.values() {
            other.webview.hide();
        }

        let Some(entry) = self.build_webview_entry(tab_id, initial_url, viewport) else {
            return;
        };

        tracing::info!(
            ?tab_id,
            url = initial_url,
            ?viewport,
            gpu = self.gpu_context.is_some(),
            "servo: create_view"
        );
        self.views.insert(tab_id, entry);
        self.dirty_frames.borrow_mut().insert(tab_id);
        self.servo.spin_event_loop();
    }

    fn navigate(&mut self, tab_id: TabId, url: &str) {
        let _guard = WglContextGuard::save();
        if let Some(entry) = self.views.get_mut(&tab_id) {
            tracing::info!(?tab_id, url, "servo: navigate");
            entry.current_url = url.to_string();
            entry.webview.load(Self::parse_url(url));
            self.servo.spin_event_loop();
        } else {
            let vp = self
                .gpu_context
                .as_ref()
                .map(|c| {
                    let s = c.size();
                    ViewportSize {
                        width: s.width,
                        height: s.height,
                    }
                })
                .unwrap_or(ViewportSize {
                    width: 1260,
                    height: 697,
                });
            self.create_view(tab_id, url, vp);
        }
    }

    fn reload(&mut self, tab_id: TabId) {
        let _guard = WglContextGuard::save();
        let Some((url, viewport)) = self
            .views
            .get(&tab_id)
            .map(|e| {
                let u = e
                    .webview
                    .url()
                    .map(|u| u.to_string())
                    .unwrap_or_else(|| e.current_url.clone());
                (u, e.viewport)
            })
        else {
            return;
        };

        tracing::info!(?tab_id, %url, "servo: clean reload (purging in-memory HTTP cache + old pipeline)");

        // 1. Purge Servo's 100%-in-memory HTTP cache so repeated refreshes don't accumulate bodies.
        self.servo.network_manager().clear_cache();

        // 2. Build the replacement WebView FIRST so `Painter` (and WebRender shaders/workers)
        //    stays alive via `Rc::ptr_eq`, then hide & drop the old WebView so Constellation
        //    sends `CloseWebView` and completely tears down the old DOM + JS realm + display list!
        if let Some(new_entry) = self.build_webview_entry(tab_id, &url, viewport) {
            if let Some(old_entry) = self.views.insert(tab_id, new_entry) {
                old_entry.webview.hide();
                drop(old_entry);
            }
            self.dirty_frames.borrow_mut().insert(tab_id);
            self.servo.spin_event_loop();
        }
    }

    fn resize(&mut self, tab_id: TabId, viewport: ViewportSize) {
        let _guard = WglContextGuard::save();
        let viewport = Self::clamp_viewport(viewport);
        if let Some(entry) = self.views.get_mut(&tab_id) {
            if entry.viewport != viewport {
                entry.viewport = viewport;
                let phys = PhysicalSize::new(viewport.width, viewport.height);
                // Let `webview.resize` call `Painter::resize_rendering_context` so BOTH
                // the underlying surface AND WebRender's document viewport resize together!
                entry.webview.resize(phys);
                self.dirty_frames.borrow_mut().insert(tab_id);
                self.servo.spin_event_loop();
            }
        } else if let Some(gpu_ctx) = &self.gpu_context {
            let phys = PhysicalSize::new(viewport.width, viewport.height);
            if gpu_ctx.size() != phys {
                let _ = gpu_ctx.make_current();
                gpu_ctx.resize(phys);
            }
        }
    }

    fn destroy_view(&mut self, tab_id: TabId) {
        let _guard = WglContextGuard::save();
        self.frames.remove(&tab_id);
        self.dirty_frames.borrow_mut().remove(&tab_id);
        if let Some(entry) = self.views.remove(&tab_id) {
            entry.webview.hide();
            drop(entry);
            // Always purge Servo's in-memory HTTP cache when closing/hibernating a tab
            // (previously gated on `self.views.is_empty()`, which stayed false during tab switches!).
            self.servo.network_manager().clear_cache();
            tracing::info!(?tab_id, "servo: destroy_view (WebView + HTTP cache purged)");
            self.servo.spin_event_loop();
        }
    }

    fn spin_event_loop(&mut self) -> Vec<EngineEvent> {
        let _guard = WglContextGuard::save();
        self.servo.spin_event_loop();

        // Keep track of URL updates in `current_url` so clean reloads always reload the latest URL.
        {
            let evs = self.events.borrow();
            for ev in evs.iter() {
                if let EngineEvent::UrlChanged { tab_id, url } = ev {
                    if let Some(entry) = self.views.get_mut(tab_id) {
                        entry.current_url = url.clone();
                    }
                }
            }
        }

        let dirty: Vec<TabId> = self.dirty_frames.borrow_mut().drain().collect();
        for tab_id in dirty {
            if let Some(entry) = self.views.get(&tab_id) {
                match &entry.context {
                    ViewContext::Gpu(ctx) => {
                        let _ = ctx.make_current();
                        entry.webview.paint();
                        ctx.present();
                    }
                    ViewContext::Software(ctx) => {
                        let _ = ctx.make_current();
                        entry.webview.paint();
                        ctx.present();

                        let rect = DeviceIntRect::from_origin_and_size(
                            DeviceIntPoint::zero(),
                            DeviceIntSize::new(
                                entry.viewport.width as i32,
                                entry.viewport.height as i32,
                            ),
                        );
                        if let Some(image) = ctx.read_to_image(rect) {
                            let (width, height) = image.dimensions();
                            self.frames.insert(
                                tab_id,
                                FrameBuffer {
                                    width,
                                    height,
                                    rgba: image.into_raw(),
                                },
                            );
                            self.events
                                .borrow_mut()
                                .push(EngineEvent::FrameReady { tab_id });
                        }
                    }
                }
            }
        }

        std::mem::take(&mut *self.events.borrow_mut())
    }

    fn take_frame(&mut self, tab_id: TabId) -> Option<FrameBuffer> {
        self.frames.remove(&tab_id)
    }

    fn mouse_move(&mut self, tab_id: TabId, x: f32, y: f32) {
        let _guard = WglContextGuard::save();
        if let Some(entry) = self.views.get(&tab_id) {
            entry.webview.notify_input_event(InputEvent::MouseMove(
                MouseMoveEvent::new(DevicePoint::new(x, y).into()),
            ));
            self.servo.spin_event_loop();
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
        let _guard = WglContextGuard::save();
        if let Some(entry) = self.views.get(&tab_id) {
            let action = if pressed {
                MouseButtonAction::Down
            } else {
                MouseButtonAction::Up
            };
            let btn = match button {
                PointerButton::Primary => MouseButton::Primary,
                PointerButton::Auxiliary => MouseButton::Auxiliary,
                PointerButton::Secondary => MouseButton::Secondary,
            };
            entry.webview.notify_input_event(InputEvent::MouseButton(
                MouseButtonEvent::new(action, btn, DevicePoint::new(x, y).into()),
            ));
            self.servo.spin_event_loop();
        }
    }

    fn wheel_scroll(&mut self, tab_id: TabId, dx: f64, dy: f64, x: f32, y: f32) {
        let _guard = WglContextGuard::save();
        if let Some(entry) = self.views.get(&tab_id) {
            entry.webview.notify_input_event(InputEvent::Wheel(
                WheelEvent::new(
                    WheelDelta {
                        x: dx,
                        y: dy,
                        z: 0.0,
                        mode: WheelMode::DeltaPixel,
                    },
                    DevicePoint::new(x, y).into(),
                    Modifiers::default(),
                ),
            ));
            self.servo.spin_event_loop();
        }
    }

    fn key_event(&mut self, tab_id: TabId, input: KeyInput) {
        let Some(key) = map_key(&input.text) else {
            return;
        };
        let _guard = WglContextGuard::save();
        if let Some(entry) = self.views.get(&tab_id) {
            let state = if input.pressed {
                KeyState::Down
            } else {
                KeyState::Up
            };
            let mut modifiers = Modifiers::empty();
            if input.shift {
                modifiers.insert(Modifiers::SHIFT);
            }
            if input.ctrl {
                modifiers.insert(Modifiers::CONTROL);
            }
            if input.alt {
                modifiers.insert(Modifiers::ALT);
            }
            if input.meta {
                modifiers.insert(Modifiers::META);
            }

            entry.webview.notify_input_event(InputEvent::Keyboard(
                KeyboardEvent::new_without_event(
                    state,
                    key,
                    Code::Unidentified,
                    Location::Standard,
                    modifiers,
                    false,
                    false,
                ),
            ));
            self.servo.spin_event_loop();
        }
    }

    fn poll_scroll_y(&mut self, tab_id: TabId) {
        let _guard = WglContextGuard::save();
        if let Some(entry) = self.views.get(&tab_id) {
            let events = self.events.clone();
            entry.webview.evaluate_javascript("window.scrollY || 0", move |result| {
                if let Ok(JSValue::Number(y)) = result {
                    events.borrow_mut().push(EngineEvent::ScrollPositionChanged {
                        tab_id,
                        scroll_y: y.max(0.0) as f32,
                    });
                }
            });
        }
    }

    fn set_pending_scroll_y(&mut self, tab_id: TabId, scroll_y: f32) {
        if scroll_y > 1.0 {
            self.pending_scroll_restore
                .borrow_mut()
                .insert(tab_id, scroll_y);
        } else {
            self.pending_scroll_restore.borrow_mut().remove(&tab_id);
        }
    }

    fn capture_thumbnail(&mut self, tab_id: TabId, url: &str) {
        let _guard = WglContextGuard::save();
        if let Some(entry) = self.views.get(&tab_id) {
            let events = self.events.clone();
            let url = url.to_string();
            entry.webview.take_screenshot(None, move |result| {
                if let Ok(img) = result {
                    let (sw, sh) = img.dimensions();
                    if sw > 0 && sh > 0 {
                        let raw = img.into_raw();
                        // Crop to a clean 16:10 top-of-page preview thumbnail (320×200)
                        let target_ratio = 16.0 / 10.0;
                        let crop_h = ((sw as f32 / target_ratio).round() as u32).min(sh).max(1);
                        let cropped_len = (sw * crop_h * 4) as usize;
                        let thumb = downsample_rgba(
                            &raw[..cropped_len.min(raw.len())],
                            sw,
                            crop_h,
                            320,
                            200,
                        );
                        events.borrow_mut().push(EngineEvent::ThumbnailCaptured {
                            tab_id,
                            url,
                            image: thumb,
                        });
                    }
                }
            });
        }
    }
}
