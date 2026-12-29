use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TabId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GroupId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabStatus {
    /// Currently visible tab with an active rendering surface.
    Active,
    /// Open in background and still alive in the engine.
    Background,
    /// Discarded from engine memory to save RAM; preserves URL, title and scroll offset.
    Suspended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupColor {
    Blue,
    Purple,
    Green,
    Amber,
    Rose,
    Slate,
}

impl GroupColor {
    pub fn hex(self) -> &'static str {
        match self {
            GroupColor::Blue => "#0A84FF",
            GroupColor::Purple => "#BF5AF2",
            GroupColor::Green => "#30D158",
            GroupColor::Amber => "#FF9F0A",
            GroupColor::Rose => "#FF375F",
            GroupColor::Slate => "#8E8E93",
        }
    }

    pub fn cycle(index: usize) -> Self {
        match index % 6 {
            0 => GroupColor::Blue,
            1 => GroupColor::Purple,
            2 => GroupColor::Green,
            3 => GroupColor::Amber,
            4 => GroupColor::Rose,
            _ => GroupColor::Slate,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Tab {
    pub id: TabId,
    pub group_id: Option<GroupId>,
    pub title: String,
    pub url: String,
    pub status: TabStatus,
    pub is_loading: bool,
    pub is_muted: bool,
    pub is_playing_audio: bool,
    pub scroll_y: f32,
    pub last_active: Instant,
    pub history: Vec<String>,
    pub history_index: usize,
}

impl Tab {
    pub fn new(id: TabId, url: impl Into<String>, group_id: Option<GroupId>) -> Self {
        let url = url.into();
        let title = if url.is_empty() || url == "about:newtab" {
            "Start Page".to_string()
        } else {
            display_title_for_url(&url)
        };
        let history = vec![url.clone()];
        Self {
            id,
            group_id,
            title,
            url,
            status: TabStatus::Background,
            is_loading: false,
            is_muted: false,
            is_playing_audio: false,
            scroll_y: 0.0,
            last_active: Instant::now(),
            history,
            history_index: 0,
        }
    }

    pub fn can_go_back(&self) -> bool {
        self.history_index > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.history_index + 1 < self.history.len()
    }

    pub fn push_history(&mut self, url: String) {
        if self.history.get(self.history_index) == Some(&url) {
            return;
        }
        self.history.truncate(self.history_index + 1);
        self.history.push(url);
        self.history_index = self.history.len() - 1;
    }

    pub fn is_new_tab(&self) -> bool {
        self.url.is_empty() || self.url == "about:newtab"
    }
}

#[derive(Debug, Clone)]
pub struct TabGroup {
    pub id: GroupId,
    pub name: String,
    pub color: GroupColor,
    pub collapsed: bool,
}

pub const MAX_TAB_TITLE_CHARS: usize = 20;

/// Produces a compact, Safari-style tab label capped at `MAX_TAB_TITLE_CHARS`.
///
/// Prefers the leading site segment before common title separators (` — `, ` | `, ` - `)
/// so headers like "Servo aims to empower..." or "Slint | Declarative GUI..." stay concise.
pub fn shorten_tab_title(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let segment = trimmed
        .split(" — ")
        .next()
        .and_then(|s| s.split(" | ").next())
        .and_then(|s| s.split(" - ").next())
        .and_then(|s| s.split(" · ").next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed);

    let char_count = segment.chars().count();
    if char_count <= MAX_TAB_TITLE_CHARS {
        return segment.to_string();
    }

    let mut out: String = segment.chars().take(MAX_TAB_TITLE_CHARS - 1).collect();
    out = out.trim_end().to_string();
    out.push('…');
    out
}

pub fn display_title_for_url(raw: &str) -> String {
    if let Ok(parsed) = url::Url::parse(raw) {
        if let Some(host) = parsed.host_str() {
            let short = host.strip_prefix("www.").unwrap_or(host);
            return shorten_tab_title(short);
        }
    }
    shorten_tab_title(raw)
}

#[cfg(test)]
mod tests {
    use super::{MAX_TAB_TITLE_CHARS, shorten_tab_title};

    #[test]
    fn shortens_long_page_headers() {
        let out = shorten_tab_title(
            "Servo aims to empower developers with a lightweight, high-performance alternative",
        );
        assert!(out.chars().count() <= MAX_TAB_TITLE_CHARS);
        assert!(out.ends_with('…'));
    }

    #[test]
    fn keeps_site_segment_before_separator() {
        assert_eq!(
            shorten_tab_title("Slint | Declarative GUI for Rust, C++, JavaScript"),
            "Slint"
        );
        assert_eq!(
            shorten_tab_title("Servo — The Parallel Browser Engine"),
            "Servo"
        );
    }
}
