//! Cookies for `vs_request`: a response's `Set-Cookie` as a jar entry,
//! and the `Cookie` header a jar sends with a request (RFC 6265 domain,
//! path, secure and expiry rules). Plus joining a redirect's Location.

use std::time::{SystemTime, UNIX_EPOCH};

use vs_engine_webkit::CookieData;

/// Scheme, lowercase host, and path of an absolute URL.
pub(crate) fn url_parts(url: &str) -> Option<(String, String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = rest[..end]
        .rsplit_once('@')
        .map_or(&rest[..end], |(_, h)| h);
    let host = if authority.starts_with('[') {
        authority.split_inclusive(']').next().unwrap_or(authority)
    } else {
        authority.split(':').next().unwrap_or(authority)
    };
    let path_end = rest[end..].find(['?', '#']).map_or(rest.len(), |i| end + i);
    let path = if end == path_end {
        "/".to_string()
    } else {
        rest[end..path_end].to_string()
    };
    Some((scheme.to_ascii_lowercase(), host.to_ascii_lowercase(), path))
}

/// `location` against `base`, as a browser follows a redirect.
pub(crate) fn join(base: &str, location: &str) -> String {
    if location.contains("://") {
        return location.to_string();
    }
    let Some((scheme, rest)) = base.split_once("://") else {
        return location.to_string();
    };
    if let Some(r) = location.strip_prefix("//") {
        return format!("{scheme}://{r}");
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let origin = format!("{scheme}://{}", &rest[..end]);
    if location.starts_with('/') {
        return format!("{origin}{location}");
    }
    let path = &rest[end..];
    let path = &path[..path.find(['?', '#']).unwrap_or(path.len())];
    let dir = path.rfind('/').map_or("/", |i| &path[..=i]);
    format!("{origin}{dir}{location}")
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// An HTTP date (`Wed, 21 Oct 2015 07:28:00 GMT`, or with `-` between
/// the date parts) as Unix seconds.
fn http_date(s: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let (mut day, mut month, mut year, mut hms) = (None, None, None, None);
    for tok in s.split([' ', ',', '-']).filter(|t| !t.is_empty()) {
        let lower = tok.to_ascii_lowercase();
        if tok.contains(':') {
            let n: Vec<u8> = tok.split(':').filter_map(|p| p.parse().ok()).collect();
            if n.len() == 3 {
                hms = Some((n[0], n[1], n[2]));
            }
        } else if let Some(m) = MONTHS.iter().position(|m| lower.starts_with(m)) {
            month = Some(m);
        } else if let Ok(n) = tok.parse::<i32>() {
            if day.is_none() && n <= 31 {
                day = Some(n);
            } else {
                year = Some(if n < 70 {
                    2000 + n
                } else if n < 100 {
                    1900 + n
                } else {
                    n
                });
            }
        }
    }
    let month = time::Month::try_from(u8::try_from(month? + 1).ok()?).ok()?;
    let date = time::Date::from_calendar_date(year?, month, u8::try_from(day?).ok()?).ok()?;
    let (h, m, sec) = hms.unwrap_or((0, 0, 0));
    let t = time::Time::from_hms(h, m, sec).ok()?;
    Some(
        time::PrimitiveDateTime::new(date, t)
            .assume_utc()
            .unix_timestamp(),
    )
}

/// One `Set-Cookie` header of a response to `url`; `None` when it is not
/// valid for that URL.
pub(crate) fn parse_set_cookie(header: &str, url: &str) -> Option<CookieData> {
    let (_, host, path) = url_parts(url)?;
    let mut parts = header.split(';');
    let (name, value) = parts.next()?.split_once('=')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let mut c = CookieData {
        name: name.to_string(),
        value: value.trim().to_string(),
        domain: host.clone(),
        path: path.rfind('/').map_or("/".to_string(), |i| {
            if i == 0 {
                "/".into()
            } else {
                path[..i].to_string()
            }
        }),
        expires_unix: None,
        secure: false,
        http_only: false,
        same_site: None,
    };
    let mut max_age = None;
    for a in parts {
        let (k, v) = a
            .split_once('=')
            .map_or((a.trim(), ""), |(k, v)| (k.trim(), v.trim()));
        match k.to_ascii_lowercase().as_str() {
            "domain" if !v.is_empty() => {
                let d = v.trim_start_matches('.').to_ascii_lowercase();
                if host != d && !host.ends_with(&format!(".{d}")) {
                    return None;
                }
                c.domain = format!(".{d}");
            }
            "path" if v.starts_with('/') => c.path = v.to_string(),
            "expires" => c.expires_unix = http_date(v).or(c.expires_unix),
            "max-age" => max_age = v.parse::<i64>().ok(),
            "secure" => c.secure = true,
            "httponly" => c.http_only = true,
            "samesite" if !v.is_empty() => c.same_site = Some(v.to_string()),
            _ => {}
        }
    }
    if let Some(m) = max_age {
        c.expires_unix = Some(now() + m);
    }
    Some(c)
}

/// Whether `c` goes with a request to `url`.
pub(crate) fn goes_with(c: &CookieData, url: &str) -> bool {
    let Some((scheme, host, path)) = url_parts(url) else {
        return false;
    };
    let d = c.domain.to_ascii_lowercase();
    let domain_ok = match d.strip_prefix('.') {
        Some(bare) => host == bare || host.ends_with(&d),
        None => host == d,
    };
    let path_ok = path == c.path
        || (path.starts_with(&c.path)
            && (c.path.ends_with('/') || path[c.path.len()..].starts_with('/')));
    let loopback = host == "localhost" || host == "127.0.0.1" || host == "[::1]";
    let live = c.expires_unix.is_none_or(|e| e > now());
    domain_ok && path_ok && live && !(c.secure && scheme != "https" && !loopback)
}

/// The `Cookie` header `jar` sends to `url`, longest paths first.
pub(crate) fn header(jar: &[CookieData], url: &str) -> Option<String> {
    let mut picked: Vec<&CookieData> = jar.iter().filter(|c| goes_with(c, url)).collect();
    picked.sort_by_key(|c| std::cmp::Reverse(c.path.len()));
    (!picked.is_empty()).then(|| {
        picked
            .iter()
            .map(|c| format!("{}={}", c.name, c.value))
            .collect::<Vec<_>>()
            .join("; ")
    })
}

/// Put `c` in `jar`, replacing one with the same name, domain and path;
/// an expired one is removed instead.
pub(crate) fn store(jar: &mut Vec<CookieData>, c: CookieData) {
    jar.retain(|o| !(o.name == c.name && o.domain == c.domain && o.path == c.path));
    if c.expires_unix.is_none_or(|e| e > now()) {
        jar.push(c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_cookie_round_trips_to_a_header() {
        let c = parse_set_cookie(
            "lab=1; Path=/; HttpOnly; SameSite=Lax",
            "http://127.0.0.1:4173/set-cookie",
        )
        .unwrap();
        assert_eq!(
            (c.domain.as_str(), c.path.as_str(), c.http_only),
            ("127.0.0.1", "/", true)
        );
        let mut jar = Vec::new();
        store(&mut jar, c);
        assert_eq!(
            header(&jar, "http://127.0.0.1:4173/cookies").as_deref(),
            Some("lab=1")
        );
        assert_eq!(header(&jar, "http://other.test/"), None);
        store(
            &mut jar,
            parse_set_cookie("lab=; Max-Age=0; Path=/", "http://127.0.0.1:4173/").unwrap(),
        );
        assert!(jar.is_empty());
    }

    #[test]
    fn dates_and_foreign_domains() {
        assert_eq!(
            http_date("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some(1_445_412_480)
        );
        assert_eq!(
            http_date("Wed, 21-Oct-2015 07:28:00 GMT"),
            Some(1_445_412_480)
        );
        assert!(parse_set_cookie("a=1; Domain=evil.test", "http://h.test/").is_none());
        assert_eq!(
            parse_set_cookie("a=1; Domain=.h.test", "http://w.h.test/")
                .unwrap()
                .domain,
            ".h.test"
        );
    }

    #[test]
    fn redirects_join_like_a_browser() {
        assert_eq!(join("http://h.test/a/b?q", "c"), "http://h.test/a/c");
        assert_eq!(join("http://h.test/a/b", "/x"), "http://h.test/x");
        assert_eq!(join("https://h.test/a", "//o.test/y"), "https://o.test/y");
        assert_eq!(join("http://h.test/a", "http://z.test/"), "http://z.test/");
    }
}
