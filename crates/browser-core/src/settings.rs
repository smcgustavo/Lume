use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[default]
    Light,
    Dark,
    Gray,
}

impl ThemeMode {
    pub fn as_code(self) -> i32 {
        match self {
            Self::Light => 0,
            Self::Dark => 1,
            Self::Gray => 2,
        }
    }

    pub fn from_code(code: i32) -> Self {
        match code {
            1 => Self::Dark,
            2 => Self::Gray,
            _ => Self::Light,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::Gray => "gray",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "dark" => Self::Dark,
            "gray" => Self::Gray,
            _ => Self::Light,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MemorySaverMode {
    Light,
    #[default]
    Moderate,
    Aggressive,
}

impl MemorySaverMode {
    pub fn as_code(self) -> i32 {
        match self {
            Self::Light => 0,
            Self::Moderate => 1,
            Self::Aggressive => 2,
        }
    }

    pub fn from_code(code: i32) -> Self {
        match code {
            0 => Self::Light,
            2 => Self::Aggressive,
            _ => Self::Moderate,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Moderate => "moderate",
            Self::Aggressive => "aggressive",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "light" => Self::Light,
            "aggressive" => Self::Aggressive,
            _ => Self::Moderate,
        }
    }

    /// Maximum number of non-newtab pages kept alive in memory simultaneously.
    pub fn max_live_tabs(self) -> usize {
        match self {
            Self::Light => 5,
            Self::Moderate => 2,
            Self::Aggressive => 1,
        }
    }

    /// Duration after which an idle background tab becomes eligible for suspension.
    pub fn idle_suspend_after(self) -> Duration {
        match self {
            Self::Light => Duration::from_secs(30 * 60),
            Self::Moderate => Duration::from_secs(10 * 60),
            Self::Aggressive => Duration::from_secs(2 * 60),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchEngine {
    #[default]
    DuckDuckGo,
    Google,
    Bing,
    Brave,
    Startpage,
}

impl SearchEngine {
    pub fn as_code(self) -> i32 {
        match self {
            Self::DuckDuckGo => 0,
            Self::Google => 1,
            Self::Bing => 2,
            Self::Brave => 3,
            Self::Startpage => 4,
        }
    }

    pub fn from_code(code: i32) -> Self {
        match code {
            1 => Self::Google,
            2 => Self::Bing,
            3 => Self::Brave,
            4 => Self::Startpage,
            _ => Self::DuckDuckGo,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::DuckDuckGo => "duckduckgo",
            Self::Google => "google",
            Self::Bing => "bing",
            Self::Brave => "brave",
            Self::Startpage => "startpage",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "google" => Self::Google,
            "bing" => Self::Bing,
            "brave" => Self::Brave,
            "startpage" => Self::Startpage,
            _ => Self::DuckDuckGo,
        }
    }

    pub fn query_url(self, encoded_query: &str) -> String {
        match self {
            Self::DuckDuckGo => format!("https://duckduckgo.com/?q={encoded_query}"),
            Self::Google => format!("https://www.google.com/search?q={encoded_query}"),
            Self::Bing => format!("https://www.bing.com/search?q={encoded_query}"),
            Self::Brave => format!("https://search.brave.com/search?q={encoded_query}"),
            Self::Startpage => format!("https://www.startpage.com/sp/search?query={encoded_query}"),
        }
    }
}

/// Lightweight, dependency-free persistent settings store (`%LOCALAPPDATA%\Lume\settings.tsv`).
#[derive(Debug, Clone)]
pub struct BrowserSettings {
    pub theme: ThemeMode,
    pub memory_saver: MemorySaverMode,
    pub search_engine: SearchEngine,
    pub show_ram_meter: bool,
    pub rounded_corners: bool,
    path: Option<PathBuf>,
}

impl Default for BrowserSettings {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Light,
            memory_saver: MemorySaverMode::Moderate,
            search_engine: SearchEngine::DuckDuckGo,
            show_ram_meter: true,
            rounded_corners: true,
            path: None,
        }
    }
}

impl BrowserSettings {
    pub fn load_default() -> Self {
        match default_settings_path() {
            Some(p) => Self::load_from(p),
            None => Self::default(),
        }
    }

    pub fn load_from(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let mut settings = Self {
            path: Some(path.clone()),
            ..Self::default()
        };
        if let Ok(contents) = std::fs::read_to_string(&path) {
            for line in contents.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let Some((key, value)) = line.split_once('\t') else {
                    continue;
                };
                match key {
                    "theme" => settings.theme = ThemeMode::parse(value),
                    "memory_saver" => settings.memory_saver = MemorySaverMode::parse(value),
                    "search_engine" => settings.search_engine = SearchEngine::parse(value),
                    "show_ram_meter" => settings.show_ram_meter = value != "0" && value != "false",
                    "rounded_corners" => {
                        settings.rounded_corners = value != "0" && value != "false"
                    }
                    _ => {}
                }
            }
        }
        settings
    }

    pub fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let out = format!(
            "theme\t{}\nmemory_saver\t{}\nsearch_engine\t{}\nshow_ram_meter\t{}\nrounded_corners\t{}\n",
            self.theme.as_str(),
            self.memory_saver.as_str(),
            self.search_engine.as_str(),
            if self.show_ram_meter { "1" } else { "0" },
            if self.rounded_corners { "1" } else { "0" },
        );
        let _ = std::fs::write(path, out);
    }
}

fn default_settings_path() -> Option<PathBuf> {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        return Some(Path::new(&local).join("Lume").join("settings.tsv"));
    }
    if let Ok(home) = std::env::var("HOME") {
        return Some(
            Path::new(&home)
                .join(".config")
                .join("lume")
                .join("settings.tsv"),
        );
    }
    None
}
