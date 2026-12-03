//! Fragment navigations: a goto to the current document's URL with a
//! `#fragment`.
//!
//! Browsers scroll to the fragment then and load nothing, so no load
//! event comes for a goto to wait on. Each backend asks
//! [`fragment_navigation`] before it loads. For another fragment it
//! loads as usual and waits for the engine's same-document signal (or
//! for a real load, should the engine start one after all). For the URL
//! the page already shows it runs [`assign_location_js`].

use std::time::Duration;

/// How long a fragment navigation waits for the engine's same-document
/// signal or a real load to start. Past it, with no load started, the
/// scroll is done.
pub(crate) const FRAGMENT_GRACE: Duration = Duration::from_millis(500);

/// A goto that is a fragment navigation (HTML "navigate to a fragment").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FragmentNav {
    /// Another fragment of the current URL.
    Other,
    /// The very URL the page shows, fragment included.
    Current,
}

/// Whether loading `target` on a document at `current` is a fragment
/// navigation: `target` has a fragment and equals `current` with
/// fragments ignored. The same URL without a fragment is a reload.
pub(crate) fn fragment_navigation(current: &str, target: &str) -> Option<FragmentNav> {
    let (t_base, t_frag) = split_fragment(target);
    let (c_base, c_frag) = split_fragment(current);
    if t_frag.is_none() || !is_http(t_base) || normalize(c_base) != normalize(t_base) {
        return None;
    }
    if t_frag == c_frag {
        Some(FragmentNav::Current)
    } else {
        Some(FragmentNav::Other)
    }
}

/// Script that navigates the page to `url` as page script would, for
/// [`FragmentNav::Current`]: browsers scroll to the fragment again, but
/// an engine API load of the URL a page shows reloads it. A fragment
/// navigation runs synchronously, so it is done when the script returns.
pub(crate) fn assign_location_js(url: &str) -> String {
    let quoted = serde_json::to_string(url).unwrap_or_else(|_| "\"\"".into());
    format!("(function(){{location.href={quoted};return '';}})()")
}

fn split_fragment(url: &str) -> (&str, Option<&str>) {
    match url.split_once('#') {
        Some((base, frag)) => (base, Some(frag)),
        None => (url, None),
    }
}

fn is_http(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// The forms an engine may report for one URL: scheme and host
/// lowercased, the default port dropped, an empty path as `/`.
fn normalize(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let scheme = scheme.to_ascii_lowercase();
    let split = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(split);
    let mut authority = authority.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "http" => ":80",
        "https" => ":443",
        _ => "",
    };
    if !default_port.is_empty() && authority.ends_with(default_port) {
        authority.truncate(authority.len() - default_port.len());
    }
    let tail = if tail.starts_with('/') {
        tail.to_string()
    } else {
        format!("/{tail}")
    };
    format!("{scheme}://{authority}{tail}")
}

#[cfg(test)]
mod tests {
    use super::{fragment_navigation, FragmentNav};

    fn other(cur: &str, target: &str) -> bool {
        fragment_navigation(cur, target) == Some(FragmentNav::Other)
    }

    #[test]
    fn a_new_fragment_on_the_same_url_is_another_fragment() {
        let cur = "http://127.0.0.1:8080/page.html";
        assert!(other(cur, "http://127.0.0.1:8080/page.html#a"));
        assert!(other(
            "http://127.0.0.1:8080/page.html#a",
            "http://127.0.0.1:8080/page.html#b"
        ));
        assert!(other("http://h/", "http://h#x"));
        assert!(other("https://H:443/p?q=1", "HTTPS://h/p?q=1#x"));
        assert!(other("http://h/?q", "http://h?q#x"));
    }

    #[test]
    fn the_shown_url_with_its_fragment_is_current() {
        assert_eq!(
            fragment_navigation("http://h:80/p#a", "http://H/p#a"),
            Some(FragmentNav::Current)
        );
        assert_eq!(
            fragment_navigation("http://h/p#", "http://h/p#"),
            Some(FragmentNav::Current)
        );
    }

    #[test]
    fn a_reload_or_another_document_is_not_a_fragment_navigation() {
        let cur = "http://127.0.0.1:8080/page.html#a";
        for target in [
            "http://127.0.0.1:8080/page.html",
            "http://127.0.0.1:8080/other.html#a",
            "http://127.0.0.1:8080/page.html?x#a",
            "http://127.0.0.1:9090/page.html#a",
        ] {
            assert_eq!(fragment_navigation(cur, target), None, "{target}");
        }
        assert_eq!(fragment_navigation("about:blank", "about:blank#a"), None);
        assert_eq!(fragment_navigation("", "http://h/#a"), None);
    }
}
