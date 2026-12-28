use url::Url;

use crate::settings::SearchEngine;

/// Converts raw address/search bar input into a navigable URL using DuckDuckGo for queries.
pub fn resolve_omnibox_input(raw: &str) -> String {
    resolve_omnibox_input_with_engine(raw, SearchEngine::DuckDuckGo)
}

/// Converts raw address/search bar input into a navigable URL using `search_engine` for queries.
///
/// - Preserves explicit schemes (`https://`, `http://`, `about:`).
/// - Treats host-like inputs (`example.com`, `localhost:3000`, `127.0.0.1`) as URLs.
/// - Sends everything else to the selected search engine.
pub fn resolve_omnibox_input_with_engine(raw: &str, search_engine: SearchEngine) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "about:newtab" {
        return "about:newtab".to_string();
    }

    if trimmed.starts_with("about:") {
        return trimmed.to_string();
    }

    if let Ok(parsed) = Url::parse(trimmed) {
        if matches!(parsed.scheme(), "http" | "https" | "file" | "about") {
            return parsed.into();
        }
    }

    let looks_like_host = !trimmed.contains(' ')
        && (trimmed.contains('.')
            || trimmed.starts_with("localhost")
            || trimmed.parse::<std::net::IpAddr>().is_ok());

    if looks_like_host {
        let candidate = if trimmed.starts_with("localhost") || trimmed.starts_with("127.0.0.1") {
            format!("http://{trimmed}")
        } else {
            format!("https://{trimmed}")
        };
        if let Ok(parsed) = Url::parse(&candidate) {
            return parsed.into();
        }
    }

    let encoded: String = url::form_urlencoded::byte_serialize(trimmed.as_bytes()).collect();
    search_engine.query_url(&encoded)
}

#[cfg(test)]
mod tests {
    use super::resolve_omnibox_input;

    #[test]
    fn resolves_full_url() {
        assert_eq!(
            resolve_omnibox_input("https://servo.org/"),
            "https://servo.org/"
        );
    }

    #[test]
    fn adds_https_for_bare_domain() {
        assert_eq!(
            resolve_omnibox_input("rust-lang.org"),
            "https://rust-lang.org/"
        );
    }

    #[test]
    fn adds_http_for_localhost() {
        assert_eq!(
            resolve_omnibox_input("localhost:8080/app"),
            "http://localhost:8080/app"
        );
    }

    #[test]
    fn turns_plain_text_into_search() {
        assert_eq!(
            resolve_omnibox_input("servo browser rust"),
            "https://duckduckgo.com/?q=servo+browser+rust"
        );
    }

    #[test]
    fn empty_input_returns_newtab() {
        assert_eq!(resolve_omnibox_input("   "), "about:newtab");
    }
}
