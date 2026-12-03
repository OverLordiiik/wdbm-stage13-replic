//! Разбор адресов загрузки. Допускается только HTTPS.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpsUrl {
    pub host: String,
    pub port: u16,
    /// Путь вместе со строкой запроса, всегда начинается с `/`.
    pub path: String,
}

impl HttpsUrl {
    pub fn parse(s: &str) -> Result<HttpsUrl, String> {
        let s = s.trim();
        let rest = match s.get(..8) {
            Some(p) if p.eq_ignore_ascii_case("https://") => &s[8..],
            _ => return Err("разрешены только адреса https://".into()),
        };
        if s.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("пробелы и управляющие символы в адресе".into());
        }
        // Фрагмент не отправляется на сервер.
        let rest = rest.split('#').next().unwrap_or_default();
        let (authority, path) = match rest.find(['/', '?']) {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        if authority.contains('@') {
            return Err("учётные данные в адресе не допускаются".into());
        }
        let (host, port) = match authority.rsplit_once(':') {
            Some((h, p)) => {
                let port: u16 = p.parse().map_err(|_| "неверный порт".to_string())?;
                if port == 0 {
                    return Err("неверный порт".into());
                }
                (h, port)
            }
            None => (authority, 443),
        };
        let valid_host = !host.is_empty()
            && host.len() <= 253
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
            && !host.starts_with(['.', '-'])
            && !host.ends_with('-');
        if !valid_host {
            return Err("неверное имя сервера".into());
        }
        let path = if path.starts_with('?') {
            format!("/{path}")
        } else {
            path.to_string()
        };
        Ok(HttpsUrl {
            host: host.to_ascii_lowercase(),
            port,
            path,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_github_release_url() {
        let u = HttpsUrl::parse(
            "https://github.com/owner/repo/releases/latest/download/wdbm-update.txt",
        )
        .unwrap();
        assert_eq!(u.host, "github.com");
        assert_eq!(u.port, 443);
        assert_eq!(
            u.path,
            "/owner/repo/releases/latest/download/wdbm-update.txt"
        );
    }

    #[test]
    fn port_query_and_bare_host() {
        let u = HttpsUrl::parse("HTTPS://Example.COM:8443/a?b=1#frag").unwrap();
        assert_eq!(
            (u.host.as_str(), u.port, u.path.as_str()),
            ("example.com", 8443, "/a?b=1")
        );
        assert_eq!(HttpsUrl::parse("https://example.com").unwrap().path, "/");
        assert_eq!(
            HttpsUrl::parse("https://example.com?x").unwrap().path,
            "/?x"
        );
    }

    #[test]
    fn rejects_insecure_and_odd_urls() {
        for s in [
            "http://example.com/a",
            "ftp://example.com",
            "file:///C:/x.exe",
            "https://",
            "https://user:pw@example.com/",
            "https://exa mple.com/",
            "https://example.com:0/",
            "https://example.com:99999/",
            "https://-bad.com/",
        ] {
            assert!(HttpsUrl::parse(s).is_err(), "{s}");
        }
    }
}
