//! Control-plane guard: port of `LocalOnlyMiddleware` (`proxy_app.py:322`).
//! `/api` and `/ops` need the control token plus a loopback Origin/Host;
//! `/v1/*` stays open on purpose.

use std::net::IpAddr;

use axum::Json;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

pub const GUARDED_PREFIXES: [&str; 2] = ["/api", "/ops"];
pub const TOKEN_HEADER: &str = "x-openvidia-token";

#[derive(Clone)]
pub struct Guard {
    token: String,
    port: u16,
    token_path_hint: String,
    lan: bool,
}

impl std::fmt::Debug for Guard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Guard")
            .field("port", &self.port)
            .field("token", &"<hidden>")
            .finish()
    }
}

#[derive(Debug, PartialEq)]
pub struct Denied {
    pub status: u16,
    pub body: Value,
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                let hex = std::str::from_utf8(&b[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok());
                match hex {
                    Some(v) => {
                        out.push(v);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// First `<name>=` value of a query string, decoded.
pub fn query_param(query: Option<&str>, name: &str) -> Option<String> {
    query?
        .split('&')
        .filter_map(|p| p.split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| percent_decode(v))
}

/// First `token=` value of a query string, decoded.
pub fn query_token(query: Option<&str>) -> Option<String> {
    query_param(query, "token")
}

impl Guard {
    pub fn new(token: &str, port: u16, token_path_hint: &str) -> Self {
        Self {
            token: token.to_string(),
            port,
            token_path_hint: token_path_hint.to_string(),
            lan: false,
        }
    }

    /// Allow private LAN, Tailscale (`100.64.0.0/10`, `*.ts.net`), and mDNS (`*.local`)
    /// Host/Origin headers in addition to loopback. Control-plane token is still required.
    pub fn with_lan(mut self, lan: bool) -> Self {
        self.lan = lan;
        self
    }

    fn origins(&self) -> Vec<String> {
        ["localhost", "127.0.0.1", "[::1]"]
            .iter()
            .map(|h| format!("http://{h}:{}", self.port))
            .collect()
    }

    fn split_host_port(host: &str) -> Option<(&str, Option<u16>)> {
        if let Some(rest) = host.strip_prefix('[') {
            let (addr, tail) = rest.split_once(']')?;
            if tail.is_empty() {
                return Some((addr, None));
            }
            let port_str = tail.strip_prefix(':')?;
            let port = port_str.parse::<u16>().ok()?;
            return Some((addr, Some(port)));
        }
        if let Some((addr, port_str)) = host.rsplit_once(':')
            && !addr.contains(':')
        {
            let port = port_str.parse::<u16>().ok()?;
            return Some((addr, Some(port)));
        }
        Some((host, None))
    }

    fn is_lan_ip(ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(v4) => {
                let o = v4.octets();
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || (o[0] == 100 && (64..=127).contains(&o[1]))
            }
            IpAddr::V6(v6) => {
                let seg0 = v6.segments()[0];
                v6.is_loopback() || (seg0 & 0xfe00) == 0xfc00 || (seg0 & 0xffc0) == 0xfe80
            }
        }
    }

    fn is_lan_hostname(name: &str) -> bool {
        if name.is_empty()
            || name.starts_with('.')
            || name.ends_with('.')
            || name.contains("..")
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
        {
            return false;
        }
        name == "localhost"
            || !name.contains('.')
            || name.ends_with(".local")
            || name.ends_with(".ts.net")
    }

    fn is_lan_addr(addr: &str) -> bool {
        addr.parse::<IpAddr>()
            .map(Self::is_lan_ip)
            .unwrap_or_else(|_| Self::is_lan_hostname(addr))
    }

    fn origin_ok(&self, origin: &str) -> bool {
        if self.origins().iter().any(|a| a == origin) {
            return true;
        }
        if !self.lan {
            return false;
        }
        let lower = origin.to_lowercase();
        if let Some(rest) = lower.strip_prefix("http://") {
            let Some((addr, port)) = Self::split_host_port(rest) else {
                return false;
            };
            let port_ok = port == Some(self.port) || (port.is_none() && self.port == 80);
            return port_ok && Self::is_lan_addr(addr);
        }
        if let Some(rest) = lower.strip_prefix("https://") {
            let Some((addr, port)) = Self::split_host_port(rest) else {
                return false;
            };
            let port_ok = port.is_none() || port == Some(443) || port == Some(self.port);
            return port_ok && Self::is_lan_addr(addr);
        }
        false
    }

    fn host_ok(&self, host: &str) -> bool {
        let host = host.to_lowercase();
        if matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1" | "[::1]") {
            return true;
        }
        if ["localhost", "127.0.0.1", "[::1]"]
            .iter()
            .any(|h| host == format!("{h}:{}", self.port))
        {
            return true;
        }
        if !self.lan {
            return false;
        }
        let Some((addr, port)) = Self::split_host_port(&host) else {
            return false;
        };
        let port_ok = port.is_none_or(|p| p == self.port || p == 80 || p == 443);
        port_ok && Self::is_lan_addr(addr)
    }

    pub fn is_guarded(path: &str) -> bool {
        GUARDED_PREFIXES.iter().any(|p| path.starts_with(p))
    }

    /// Port of `dispatch`: `Ok` lets the request through.
    pub fn check(
        &self,
        path: &str,
        origin: Option<&str>,
        host: Option<&str>,
        header_token: Option<&str>,
        query: Option<&str>,
    ) -> Result<(), Denied> {
        if !Self::is_guarded(path) {
            return Ok(());
        }
        if let Some(o) = origin
            && !self.origin_ok(o)
        {
            return Err(Denied {
                status: 403,
                body: json!({"error": "cross-origin request denied"}),
            });
        }
        if let Some(h) = host.filter(|h| !h.is_empty())
            && !self.host_ok(h)
        {
            return Err(Denied {
                status: 403,
                body: json!({"error": "invalid host header"}),
            });
        }
        let supplied = header_token
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .or_else(|| query_token(query))
            .unwrap_or_default();
        if !bool::from(supplied.as_bytes().ct_eq(self.token.as_bytes())) {
            return Err(Denied {
                status: 401,
                body: json!({
                    "error": "control plane requires a token",
                    "hint": format!("send it as {TOKEN_HEADER} or ?token=; it lives in {}", self.token_path_hint),
                }),
            });
        }
        Ok(())
    }
}

/// The parts of a request the guard looks at, copied so nothing borrowed from
/// the request is held across an `.await` (a `Request` is `Send` but not `Sync`).
struct Seen {
    path: String,
    origin: Option<String>,
    host: Option<String>,
    token: Option<String>,
    query: Option<String>,
}

fn seen(req: &Request) -> Seen {
    let h = |name: &str| {
        req.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    Seen {
        path: req.uri().path().to_string(),
        origin: h("origin"),
        host: h("host"),
        token: h(TOKEN_HEADER),
        query: req.uri().query().map(str::to_string),
    }
}

/// axum middleware: `from_fn_with_state(guard, guard_middleware)`.
pub async fn guard_middleware(State(guard): State<Guard>, req: Request, next: Next) -> Response {
    let s = seen(&req);
    let verdict = guard.check(
        &s.path,
        s.origin.as_deref(),
        s.host.as_deref(),
        s.token.as_deref(),
        s.query.as_deref(),
    );
    match verdict {
        Ok(()) => next.run(req).await,
        Err(d) => {
            let status = StatusCode::from_u16(d.status).unwrap_or(StatusCode::FORBIDDEN);
            (status, Json(d.body)).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use axum::middleware::from_fn_with_state;
    use axum::routing::get;
    use tower::ServiceExt;

    const TOKEN: &str = "s3cret-token-value";

    fn guard() -> Guard {
        Guard::new(TOKEN, 1919, "~/.config/openvidia/control_token")
    }

    #[test]
    fn open_paths_need_nothing() {
        assert!(
            guard()
                .check(
                    "/v1/models",
                    Some("http://evil.example"),
                    Some("evil.example"),
                    None,
                    None
                )
                .is_ok()
        );
        assert!(guard().check("/health", None, None, None, None).is_ok());
    }

    #[test]
    fn guarded_paths_need_the_token() {
        let g = guard();
        let d = g
            .check("/api/keys", None, Some("localhost:1919"), None, None)
            .unwrap_err();
        assert_eq!(d.status, 401);
        assert!(
            g.check("/api/keys", None, Some("localhost:1919"), Some(TOKEN), None)
                .is_ok()
        );
        assert!(
            g.check(
                "/ops/stop",
                None,
                None,
                None,
                Some("a=1&token=s3cret-token-value")
            )
            .is_ok()
        );
        assert_eq!(
            g.check("/api/x", None, None, Some("wrong"), None)
                .unwrap_err()
                .status,
            401
        );
    }

    #[test]
    fn browser_checks_come_before_the_token() {
        let g = guard();
        let d = g
            .check(
                "/api/keys",
                Some("http://evil.example"),
                None,
                Some(TOKEN),
                None,
            )
            .unwrap_err();
        assert_eq!(
            d,
            Denied {
                status: 403,
                body: json!({"error": "cross-origin request denied"})
            }
        );
        let d = g
            .check("/ops/x", None, Some("evil.example"), Some(TOKEN), None)
            .unwrap_err();
        assert_eq!(d.body, json!({"error": "invalid host header"}));
        assert!(
            g.check(
                "/api/k",
                Some("http://[::1]:1919"),
                Some("[::1]:1919"),
                Some(TOKEN),
                None
            )
            .is_ok()
        );
    }

    #[test]
    fn query_token_is_percent_decoded() {
        assert_eq!(
            query_token(Some("token=a%2Bb+c")),
            Some("a+b c".to_string())
        );
        assert_eq!(query_token(Some("x=1")), None);
        assert_eq!(query_token(None), None);
    }

    #[test]
    fn debug_hides_the_token() {
        assert!(!format!("{:?}", guard()).contains(TOKEN));
    }

    #[tokio::test]
    async fn middleware_guards_api_and_leaves_v1_open() {
        let app = Router::new()
            .route("/api/ping", get(|| async { "pong" }))
            .route("/v1/models", get(|| async { "models" }))
            .layer(from_fn_with_state(guard(), guard_middleware));
        let call = |path: &str, token: Option<&str>| {
            let mut b = HttpRequest::builder()
                .uri(path)
                .header("host", "localhost:1919");
            if let Some(t) = token {
                b = b.header(TOKEN_HEADER, t);
            }
            app.clone().oneshot(b.body(Body::empty()).unwrap())
        };
        assert_eq!(call("/api/ping", None).await.unwrap().status(), 401);
        assert_eq!(call("/api/ping", Some(TOKEN)).await.unwrap().status(), 200);
        assert_eq!(call("/v1/models", None).await.unwrap().status(), 200);
    }

    #[test]
    fn lan_guard_allows_private_tailscale_and_mdns_only() {
        let g = guard().with_lan(true);
        for (origin, host) in [
            ("http://192.168.1.50:1919", "192.168.1.50:1919"),
            ("http://10.0.0.12:1919", "10.0.0.12:1919"),
            ("http://172.16.5.9:1919", "172.16.5.9:1919"),
            ("http://100.100.10.2:1919", "100.100.10.2:1919"),
            ("http://pi.local:1919", "pi.local:1919"),
            ("https://pi.tailnet.ts.net", "pi.tailnet.ts.net"),
        ] {
            assert!(
                g.check("/api/keys", Some(origin), Some(host), Some(TOKEN), None)
                    .is_ok(),
                "expected {origin} / {host} to be allowed"
            );
        }
        // Still rejects public IPs, external domains, wrong ports, and missing tokens.
        assert_eq!(
            g.check(
                "/api/keys",
                Some("http://8.8.8.8:1919"),
                Some("8.8.8.8:1919"),
                Some(TOKEN),
                None
            )
            .unwrap_err()
            .status,
            403
        );
        assert_eq!(
            g.check(
                "/api/keys",
                Some("http://evil.example:1919"),
                Some("evil.example:1919"),
                Some(TOKEN),
                None
            )
            .unwrap_err()
            .status,
            403
        );
        assert_eq!(
            g.check(
                "/api/keys",
                Some("http://192.168.1.50:9999"),
                Some("192.168.1.50:1919"),
                Some(TOKEN),
                None
            )
            .unwrap_err()
            .status,
            403
        );
        assert_eq!(
            g.check(
                "/api/keys",
                Some("http://192.168.1.50:1919"),
                Some("192.168.1.50:1919"),
                None,
                None
            )
            .unwrap_err()
            .status,
            401
        );
    }
}
