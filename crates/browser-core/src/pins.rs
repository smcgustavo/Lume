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
}
