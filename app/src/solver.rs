//! An optional FlareSolverr or Byparr the user runs somewhere. Nano tries it before its own window.

use serde_json::{Value, json};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Mutex;
use std::time::Duration;

static URL: Mutex<String> = Mutex::new(String::new());

pub fn set_url(url: &str) {
    *URL.lock().unwrap_or_else(|e| e.into_inner()) = url.trim().trim_end_matches('/').to_string();
}

/// The solver's address, if one is set.
pub fn url() -> Option<String> {
    Some(URL.lock().unwrap_or_else(|e| e.into_inner()).clone()).filter(|u| !u.is_empty())
}

/// Parses `base` into a `host:port` string suitable for `to_socket_addrs()`, handling IPv6 literals and userinfo.
fn parse_solver_hostport(base: &str) -> Option<String> {
    let trimmed = base.trim();
    let (default_port, after_scheme) = if let Some((scheme, rest)) = trimmed.split_once("://") {
        if scheme.eq_ignore_ascii_case("https") {
            (443u16, rest)
        } else if scheme.eq_ignore_ascii_case("http") {
            (80u16, rest)
        } else {
            return None;
        }
    } else {
        (80u16, trimmed)
    };
    let authority = after_scheme.split(['/', '?', '#']).next()?;
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp).trim();
    if hostport.is_empty() {
        return None;
    }
    if let Some(rest) = hostport.strip_prefix('[') {
        let (addr, tail) = rest.split_once(']')?;
        if addr.is_empty() {
            return None;
        }
        if tail.is_empty() {
            return Some(format!("[{addr}]:{default_port}"));
        }
        let port = tail.strip_prefix(':')?;
        if port.is_empty() || port.parse::<u16>().is_err() {
            return None;
        }
        return Some(format!("[{addr}]:{port}"));
    }
    if let Some((host, port)) = hostport.rsplit_once(':') {
        if host.is_empty() || host.contains(':') || port.parse::<u16>().is_err() {
            return None;
        }
        Some(format!("{host}:{port}"))
    } else {
        Some(format!("{hostport}:{default_port}"))
    }
}

/// Checks that something is listening. Byparr's /health runs a whole solve, so it's too slow for this.
pub fn running(base: &str) -> bool {
    let Some(hostport) = parse_solver_hostport(base) else {
        return false;
    };
    let Ok(addrs) = hostport.to_socket_addrs() else {
        return false;
    };
    addrs.into_iter().any(|addr| TcpStream::connect_timeout(&addr, Duration::from_millis(1500)).is_ok())
}

#[derive(Debug)]
pub struct Solved {
    pub cookies: Vec<String>,
    pub user_agent: String,
}

/// Asks the solver to open `url` and pass the check. Blocks for up to about 70 s.
pub fn solve(base: &str, url: &str) -> Result<Solved, String> {
    crate::net::check_remote_https(
        "Cloudflare solver",
        base,
        crate::net::url_has_userinfo(base),
        crate::net::allow_insecure_http(),
    )?;
    crate::net::ensure_proxy_valid_for(base)?;
    let body = json!({ "cmd": "request.get", "url": url, "maxTimeout": 60000, "returnOnlyCookies": true });
    let res = crate::net::agent(crate::net::Profile::Solver)
        .post(format!("{base}/v1"))
        .header("Content-Type", "application/json")
        .send(body.to_string())
        .map_err(|e| format!("Solver: {}", crate::net::redact_log(&e.to_string())))?;
    let status = res.status().as_u16();
    let text = crate::net::read_string_capped(res, 2 * 1024 * 1024)
        .map_err(|e| format!("Solver: {e}"))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("Solver: {e}"))?;
    parse(status, &v)
}

fn parse(status: u16, v: &Value) -> Result<Solved, String> {
    if status != 200 || v["status"] != "ok" {
        return Err(format!("Solver: {}", v["message"].as_str().or(v["detail"].as_str()).unwrap_or("failed")));
    }
    let s = &v["solution"];
    let user_agent = s["userAgent"].as_str().filter(|u| !u.is_empty()).ok_or("Solver: no user agent")?.to_string();
    let now = crate::store::now_ms() / 1000;
    let cookies = s["cookies"].as_array().into_iter().flatten().filter_map(|c| set_cookie(c, now)).collect::<Vec<_>>();
    // Accept non-Cloudflare cookies (e.g. DDoS-Guard `__ddg*` or session tokens) as long as cookies were returned.
    if cookies.is_empty() {
        return Err("Solver: no cookies returned".into());
    }
    Ok(Solved { cookies, user_agent })
}

fn set_cookie(c: &Value, now: i64) -> Option<String> {
    let mut s = format!("{}={}", c["name"].as_str()?, c["value"].as_str()?);
    if let Some(d) = c["domain"].as_str().map(|s| s.trim().trim_start_matches('.')).filter(|s| !s.is_empty()) {
        s += &format!("; Domain={d}");
    }
    s += &format!("; Path={}", c["path"].as_str().unwrap_or("/"));
    if let Some(exp) = c["expires"].as_f64().filter(|e| *e > 0.) {
        s += &format!("; Max-Age={}", (exp as i64 - now).max(0));
    }
    if c["secure"].as_bool() == Some(true) {
        s += "; Secure";
    }
    if c["httpOnly"].as_bool() == Some(true) {
        s += "; HttpOnly";
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_solution() {
        let v = json!({ "status": "ok", "message": "Success", "solution": {
            "userAgent": "Mozilla/5.0 Firefox/140.0",
            "cookies": [
                { "name": "cf_clearance", "value": "abc", "domain": ".example.com", "path": "/", "expires": 1_000_100.0, "secure": true, "httpOnly": true },
                { "name": "sid", "value": "1", "domain": "example.com", "path": "/", "expires": -1 }
            ]
        }});
        let solved = parse(200, &v).unwrap();
        assert_eq!(solved.user_agent, "Mozilla/5.0 Firefox/140.0");
        assert_eq!(solved.cookies[0], "cf_clearance=abc; Domain=example.com; Path=/; Max-Age=999000; Secure; HttpOnly".replace("999000", &(1_000_100 - crate::store::now_ms() / 1000).max(0).to_string()));
        assert_eq!(solved.cookies[1], "sid=1; Domain=example.com; Path=/");
        assert!(parse(408, &json!({ "detail": "Timed out" })).unwrap_err().contains("Timed out"));
        assert!(parse(200, &json!({ "status": "ok", "solution": { "userAgent": "x", "cookies": [] } })).is_err());

        // Non-cf_clearance solutions (e.g. DDoS-Guard) must be accepted.
        let ddos = json!({ "status": "ok", "solution": {
            "userAgent": "Mozilla/5.0 Chrome/142.0.0.0",
            "cookies": [{ "name": "__ddg1_", "value": "tok", "domain": "example.com", "path": "/" }]
        }});
        let s2 = parse(200, &ddos).unwrap();
        assert_eq!(s2.cookies[0], "__ddg1_=tok; Domain=example.com; Path=/");
    }

    #[test]
    fn parses_ipv6_and_userinfo_solver_urls() {
        assert_eq!(parse_solver_hostport("http://[::1]:8191/v1").as_deref(), Some("[::1]:8191"));
        assert_eq!(parse_solver_hostport("http://[::1]/").as_deref(), Some("[::1]:80"));
        assert_eq!(parse_solver_hostport("https://[::1]").as_deref(), Some("[::1]:443"));
        assert_eq!(parse_solver_hostport("https://user:pass@solver.example.com/path").as_deref(), Some("solver.example.com:443"));
        assert_eq!(parse_solver_hostport("http://127.0.0.1:8191"), Some("127.0.0.1:8191".into()));
        assert_eq!(parse_solver_hostport("Http://[::1]:8191/v1").as_deref(), Some("[::1]:8191"));
        assert_eq!(parse_solver_hostport("http://[::1]:bad"), None);
        assert_eq!(parse_solver_hostport("ftp://[::1]/"), None);
        assert_eq!(parse_solver_hostport("http://"), None);
        assert_eq!(set_cookie(&json!({ "name": "a", "value": "1", "domain": "" }), 0).as_deref(), Some("a=1; Path=/"));
    }
}
