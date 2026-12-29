use std::time::{Duration, Instant};

use crate::model::{
    GroupColor, GroupId, Tab, TabGroup, TabId, TabStatus, display_title_for_url, shorten_tab_title,
};

/// Central, engine-agnostic state for tabs, tab groups and memory hibernation.
#[derive(Debug)]
pub struct BrowserStore {
    next_tab_id: u64,
    next_group_id: u64,
    pub tabs: Vec<Tab>,
    pub groups: Vec<TabGroup>,
    pub active_tab: Option<TabId>,
    /// Tabs idle longer than this duration are eligible for automatic suspension.
    pub idle_suspend_after: Duration,
}

impl Default for BrowserStore {
    fn default() -> Self {
        Self::new()
    }
}

impl BrowserStore {
    pub fn new() -> Self {
        Self {
            next_tab_id: 1,
            next_group_id: 1,
            tabs: Vec::new(),
            groups: Vec::new(),
            active_tab: None,
            idle_suspend_after: Duration::from_secs(10 * 60),
        }
    }

    /// Creates a pleasant default starter session showcasing tab groups.
    pub fn with_starter_session() -> Self {
        let mut store = Self::new();
        let research = store.create_group("Research", GroupColor::Blue);
        let work = store.create_group("Work", GroupColor::Purple);

        let t1 = store.open_tab("https://servo.org", Some(research));
        store.set_tab_title(t1, "Servo — The Parallel Browser Engine");

        let t2 = store.open_tab("https://slint.dev", Some(research));
        store.set_tab_title(t2, "Slint — Lightweight UI Toolkit");

        let t3 = store.open_tab("https://doc.rust-lang.org", Some(work));
        store.set_tab_title(t3, "The Rust Programming Language");

        store.open_tab("about:newtab", None);
        store.activate_tab(t1);
        store.suspend_tab(t2);
        store.suspend_tab(t3);
        store
    }

    pub fn create_group(&mut self, name: impl Into<String>, color: GroupColor) -> GroupId {
        let id = GroupId(self.next_group_id);
        self.next_group_id += 1;
        self.groups.push(TabGroup {
            id,
            name: name.into(),
            color,
            collapsed: false,
        });
        id
    }

    pub fn create_next_group(&mut self, name: impl Into<String>) -> GroupId {
        let color = GroupColor::cycle(self.groups.len());
        self.create_group(name, color)
    }

    pub fn toggle_group_collapsed(&mut self, group_id: GroupId) -> bool {
        if let Some(group) = self.groups.iter_mut().find(|g| g.id == group_id) {
            group.collapsed = !group.collapsed;
            return group.collapsed;
        }
        false
    }

    pub fn open_tab(&mut self, url: impl Into<String>, group_id: Option<GroupId>) -> TabId {
        let id = TabId(self.next_tab_id);
        self.next_tab_id += 1;
        let tab = Tab::new(id, url, group_id);
        self.tabs.push(tab);
        self.activate_tab(id);
        id
    }

    pub fn activate_tab(&mut self, tab_id: TabId) {
        let now = Instant::now();
        for tab in &mut self.tabs {
            if tab.id == tab_id {
                tab.status = TabStatus::Active;
                tab.last_active = now;
            } else if tab.status == TabStatus::Active {
                tab.status = TabStatus::Background;
            }
        }
        if self.tabs.iter().any(|t| t.id == tab_id) {
            self.active_tab = Some(tab_id);
        }
    }

    pub fn close_tab(&mut self, tab_id: TabId) -> Option<TabId> {
        let idx = self.tabs.iter().position(|t| t.id == tab_id)?;
        let was_active = self.active_tab == Some(tab_id);
        self.tabs.remove(idx);

        if self.tabs.is_empty() {
            let new_id = self.open_tab("about:newtab", None);
            return Some(new_id);
        }

        if was_active {
            let next_idx = idx.min(self.tabs.len() - 1);
            let next_id = self.tabs[next_idx].id;
            self.activate_tab(next_id);
            Some(next_id)
        } else {
            self.active_tab
        }
    }

    pub fn navigate_active(&mut self, resolved_url: String) -> Option<TabId> {
        let id = self.active_tab?;
        let tab = self.tabs.iter_mut().find(|t| t.id == id)?;
        tab.url = resolved_url.clone();
        tab.title = if tab.is_new_tab() {
            "Start Page".to_string()
        } else {
            display_title_for_url(&resolved_url)
        };
        tab.push_history(resolved_url);
        tab.status = TabStatus::Active;
        tab.last_active = Instant::now();
        tab.scroll_y = 0.0;
        Some(id)
    }

    pub fn go_back(&mut self) -> Option<(TabId, String)> {
        let id = self.active_tab?;
        let tab = self.tabs.iter_mut().find(|t| t.id == id)?;
        if !tab.can_go_back() {
            return None;
        }
        tab.history_index -= 1;
        let url = tab.history[tab.history_index].clone();
        tab.url = url.clone();
        tab.title = if tab.is_new_tab() {
            "Start Page".to_string()
        } else {
            display_title_for_url(&url)
        };
        Some((id, url))
    }

    pub fn go_forward(&mut self) -> Option<(TabId, String)> {
        let id = self.active_tab?;
        let tab = self.tabs.iter_mut().find(|t| t.id == id)?;
        if !tab.can_go_forward() {
            return None;
        }
        tab.history_index += 1;
        let url = tab.history[tab.history_index].clone();
        tab.url = url.clone();
        tab.title = if tab.is_new_tab() {
            "Start Page".to_string()
        } else {
            display_title_for_url(&url)
        };
        Some((id, url))
    }

    pub fn set_tab_title(&mut self, tab_id: TabId, title: impl Into<String>) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            let short = shorten_tab_title(&title.into());
            tab.title = if short.is_empty() {
                display_title_for_url(&tab.url)
            } else {
                short
            };
        }
    }

    pub fn set_tab_loading(&mut self, tab_id: TabId, is_loading: bool) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            tab.is_loading = is_loading;
        }
    }

    pub fn set_tab_scroll_y(&mut self, tab_id: TabId, scroll_y: f32) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            tab.scroll_y = scroll_y.max(0.0);
        }
    }

    pub fn toggle_tab_muted(&mut self, tab_id: TabId) -> Option<bool> {
        let tab = self.tabs.iter_mut().find(|t| t.id == tab_id)?;
        if tab.is_new_tab() {
            return None;
        }
        tab.is_muted = !tab.is_muted;
        Some(tab.is_muted)
    }

    pub fn set_tab_playing_audio(&mut self, tab_id: TabId, playing: bool) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            tab.is_playing_audio = playing;
        }
    }

    /// Suspends least-recently-active background tabs so at most `max_live_tabs`
    /// non-newtab pages remain loaded in engine memory at once.
    pub fn evict_lru_background_tabs(&mut self, max_live_tabs: usize) -> Vec<TabId> {
        let mut live_bg: Vec<(TabId, Instant)> = self
            .tabs
            .iter()
            .filter(|t| t.status == TabStatus::Background && !t.is_new_tab())
            .map(|t| (t.id, t.last_active))
            .collect();

        let active_is_live = self
            .active_tab()
            .map(|t| !t.is_new_tab())
            .unwrap_or(false);
        let max_bg = max_live_tabs.saturating_sub(usize::from(active_is_live));

        if live_bg.len() <= max_bg {
            return Vec::new();
        }

        // Oldest `last_active` first
        live_bg.sort_by_key(|(_, ts)| *ts);
        let to_suspend = live_bg.len() - max_bg;
        let mut suspended = Vec::new();
        for (id, _) in live_bg.into_iter().take(to_suspend) {
            if self.suspend_tab(id) {
                suspended.push(id);
            }
        }
        suspended
    }

    pub fn assign_tab_group(&mut self, tab_id: TabId, group_id: Option<GroupId>) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            tab.group_id = group_id;
        }
    }

    /// Manually discards a background tab from engine memory to free RAM.
    pub fn suspend_tab(&mut self, tab_id: TabId) -> bool {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            if tab.status == TabStatus::Background {
                tab.status = TabStatus::Suspended;
                tab.is_loading = false;
                return true;
            }
        }
        false
    }

    /// Suspends all background tabs belonging to a given group.
    pub fn suspend_group(&mut self, group_id: GroupId) -> Vec<TabId> {
        let mut suspended = Vec::new();
        for tab in &mut self.tabs {
            if tab.group_id == Some(group_id) && tab.status == TabStatus::Background {
                tab.status = TabStatus::Suspended;
                tab.is_loading = false;
                suspended.push(tab.id);
            }
        }
        suspended
    }

    /// Suspends every background tab whose idle time exceeds `idle_suspend_after`.
    pub fn suspend_idle_tabs(&mut self, now: Instant) -> Vec<TabId> {
        let threshold = self.idle_suspend_after;
        let mut suspended = Vec::new();
        for tab in &mut self.tabs {
            if tab.status == TabStatus::Background && now.duration_since(tab.last_active) >= threshold
            {
                tab.status = TabStatus::Suspended;
                tab.is_loading = false;
                suspended.push(tab.id);
            }
        }
        suspended
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        let id = self.active_tab?;
        self.tabs.iter().find(|t| t.id == id)
    }

    pub fn suspended_count(&self) -> usize {
        self.tabs
            .iter()
            .filter(|t| t.status == TabStatus::Suspended)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_activates_and_suspends_group_tabs() {
        let mut store = BrowserStore::new();
        let grp = store.create_group("Docs", GroupColor::Blue);
        let t1 = store.open_tab("https://servo.org", Some(grp));
        let t2 = store.open_tab("https://slint.dev", Some(grp));

        assert_eq!(store.active_tab, Some(t2));
        let suspended = store.suspend_group(grp);
        assert_eq!(suspended, vec![t1]);
        assert_eq!(store.suspended_count(), 1);
    }

    #[test]
    fn closing_last_tab_opens_new_tab() {
        let mut store = BrowserStore::new();
        let t1 = store.open_tab("https://servo.org", None);
        let next = store.close_tab(t1).unwrap();
        assert_ne!(next, t1);
        assert_eq!(store.tabs.len(), 1);
        assert!(store.active_tab().unwrap().is_new_tab());
    }

    #[test]
    fn history_back_and_forward() {
        let mut store = BrowserStore::new();
        store.open_tab("https://servo.org", None);
        store.navigate_active("https://slint.dev".to_string());
        let (_, back_url) = store.go_back().unwrap();
        assert_eq!(back_url, "https://servo.org");
        let (_, fwd_url) = store.go_forward().unwrap();
        assert_eq!(fwd_url, "https://slint.dev");
    }

    #[test]
    fn lru_eviction_keeps_most_recent_tabs_live() {
        let mut store = BrowserStore::new();
        let t1 = store.open_tab("https://a.example", None);
        let t2 = store.open_tab("https://b.example", None);
        let t3 = store.open_tab("https://c.example", None);
        store.set_tab_scroll_y(t1, 420.5);

        let evicted = store.evict_lru_background_tabs(2);
        assert_eq!(evicted, vec![t1]);
        assert_eq!(store.tabs.iter().find(|t| t.id == t1).unwrap().status, TabStatus::Suspended);
        assert_eq!(store.tabs.iter().find(|t| t.id == t1).unwrap().scroll_y, 420.5);
        assert_eq!(store.tabs.iter().find(|t| t.id == t2).unwrap().status, TabStatus::Background);
        assert_eq!(store.tabs.iter().find(|t| t.id == t3).unwrap().status, TabStatus::Active);
    }

    #[test]
    fn toggles_tab_mute_and_tracks_audio_state() {
        let mut store = BrowserStore::new();
        let nt = store.open_tab("about:newtab", None);
        assert_eq!(store.toggle_tab_muted(nt), None);

        let t1 = store.open_tab("https://youtube.com", None);
        assert!(!store.tabs.iter().find(|t| t.id == t1).unwrap().is_muted);
        assert_eq!(store.toggle_tab_muted(t1), Some(true));
        assert!(store.tabs.iter().find(|t| t.id == t1).unwrap().is_muted);
        assert_eq!(store.toggle_tab_muted(t1), Some(false));

        store.set_tab_playing_audio(t1, true);
        assert!(store.tabs.iter().find(|t| t.id == t1).unwrap().is_playing_audio);
    }
}
