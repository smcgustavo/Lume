use std::path::{Path, PathBuf};

use crate::model::{display_title_for_url, shorten_tab_title};
use crate::omnibox::resolve_omnibox_input;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedSite {
    pub url: String,
    pub title: String,
    pub monogram: String,
}

impl PinnedSite {
    pub fn new(raw_url: &str, title: Option<&str>) -> Self {
        let url = resolve_omnibox_input(raw_url);
        let fallback_title = display_title_for_url(&url);
        let title = title
            .map(shorten_tab_title)
            .filter(|t| !t.is_empty())
            .unwrap_or(fallback_title);
        let monogram = title
            .chars()
            .find(|c| c.is_alphanumeric())
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "·".to_string());
        Self {
            url,
            title,
            monogram,
        }
    }
}

/// Lightweight, dependency-free persistent store for Start Page pinned sites.
#[derive(Debug, Default)]
pub struct PinStore {
    pub sites: Vec<PinnedSite>,
    path: Option<PathBuf>,
}

impl PinStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads pinned sites from `%LOCALAPPDATA%\Lume\pins.tsv` (or platform equivalent).
    pub fn load_default() -> Self {
        let path = default_pins_path();
        match path {
            Some(p) => Self::load_from(p),
            None => Self::new(),
        }
    }

    pub fn load_from(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let mut sites = Vec::new();
        if let Ok(contents) = std::fs::read_to_string(&path) {
            for line in contents.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let mut parts = line.splitn(2, '\t');
                let Some(url) = parts.next() else {
                    continue;
                };
                if url == "about:newtab" {
                    continue;
                }
                let title = parts.next();
                sites.push(PinnedSite::new(url, title));
            }
        }
        Self {
            sites,
            path: Some(path),
        }
    }

    pub fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut out = String::new();
        for site in &self.sites {
            let clean_title = site.title.replace(['\t', '\n', '\r'], " ");
            out.push_str(&site.url);
            out.push('\t');
            out.push_str(&clean_title);
            out.push('\n');
        }
        let _ = std::fs::write(path, out);
    }

    pub fn is_pinned(&self, url: &str) -> bool {
        let target = normalize_key(url);
        self.sites.iter().any(|s| normalize_key(&s.url) == target)
    }

    /// Returns the pinned site URL matching `url` (exact normalized key first,
    /// or a root-domain pin sharing the same host when a site redirects to e.g. `/?hl=...` or `/home`).
    pub fn matching_pin_url(&self, url: &str) -> Option<String> {
        let target = normalize_key(url);
        if let Some(exact) = self.sites.iter().find(|s| normalize_key(&s.url) == target) {
            return Some(exact.url.clone());
        }
        let target_host = normalized_host(url)?;
        self.sites
            .iter()
            .find(|s| is_root_url(&s.url) && normalized_host(&s.url).as_deref() == Some(&target_host))
            .map(|s| s.url.clone())
    }

    pub fn pin(&mut self, raw_url: &str, title: Option<&str>) -> bool {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() || trimmed == "about:newtab" {
            return false;
        }
        let site = PinnedSite::new(trimmed, title);
        if site.url == "about:newtab" {
            return false;
        }
        let target = normalize_key(&site.url);
        if let Some(existing) = self.sites.iter_mut().find(|s| normalize_key(&s.url) == target) {
            existing.title = site.title;
            existing.monogram = site.monogram;
        } else {
            self.sites.push(site);
        }
        self.save();
        true
    }

    pub fn unpin(&mut self, url: &str) -> bool {
        let target = normalize_key(url);
        let before = self.sites.len();
        self.sites.retain(|s| normalize_key(&s.url) != target);
        let removed = self.sites.len() != before;
        if removed {
            self.save();
        }
        removed
    }

    pub fn toggle(&mut self, url: &str, title: Option<&str>) -> bool {
        if self.is_pinned(url) {
            self.unpin(url);
            false
        } else {
            self.pin(url, title)
        }
    }
}

pub fn normalize_key(raw: &str) -> String {
    if let Ok(parsed) = url::Url::parse(raw) {
        let mut s = parsed.as_str().trim_end_matches('/').to_lowercase();
        if let Some(rest) = s.strip_prefix("https://www.") {
            s = format!("https://{rest}");
        } else if let Some(rest) = s.strip_prefix("http://www.") {
            s = format!("http://{rest}");
        }
        return s;
    }
    raw.trim().trim_end_matches('/').to_lowercase()
}

fn normalized_host(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    Some(host.strip_prefix("www.").unwrap_or(&host).to_string())
}

fn is_root_url(raw: &str) -> bool {
    url::Url::parse(raw)
        .ok()
        .is_some_and(|u| (u.path().is_empty() || u.path() == "/") && u.query().is_none())
}

fn default_pins_path() -> Option<PathBuf> {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        return Some(Path::new(&local).join("Lume").join("pins.tsv"));
    }
    if let Ok(home) = std::env::var("HOME") {
        return Some(Path::new(&home).join(".config").join("lume").join("pins.tsv"));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_dedupes_and_unpins() {
        let mut store = PinStore::new();
        assert!(store.pin("rust-lang.org", Some("Rust")));
        assert!(!store.pin("about:newtab", None));
        assert!(store.is_pinned("https://www.rust-lang.org/"));
        assert_eq!(store.sites.len(), 1);
        assert_eq!(store.sites[0].monogram, "R");

        assert!(store.pin("https://rust-lang.org", Some("Rust Docs")));
        assert_eq!(store.sites.len(), 1);
        assert_eq!(store.sites[0].title, "Rust Docs");

        assert!(store.unpin("https://rust-lang.org/"));
        assert!(store.sites.is_empty());
    }

    #[test]
    fn matching_pin_url_handles_root_redirects() {
        let mut store = PinStore::new();
        store.pin("https://www.google.com/", Some("Google"));
        assert_eq!(
            store.matching_pin_url("https://google.com/?gws_rd=ssl").as_deref(),
            Some("https://www.google.com/")
        );
        assert_eq!(
            store.matching_pin_url("https://www.google.com/search?q=rust").as_deref(),
            Some("https://www.google.com/")
        );
        assert_eq!(store.matching_pin_url("https://example.com/"), None);
    }
}
