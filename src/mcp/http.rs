//! The HTTP side of `wtl mcp`: a small HTTP/1.1 server (std only) with one endpoint, `/mcp`.
//!
//! Who may connect: the peer's address must be a loopback address or in `--allow`. A browser
//! page must not be able to drive the server (DNS rebinding, a page POSTing to
//! 127.0.0.1): a request with an `Origin` header is refused unless the origin is this host
//! (localhost, a loopback address, the address listened on), and on a loopback address the
//! `Host` header must name this host too.

use super::{code, rpc_error, Origin, Server};
use crate::logx::{log, warn};
use anyhow::{Context, Result};
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// The endpoint.
pub const PATH: &str = "/mcp";
const MAX_HEAD: usize = 64 * 1024;
const MAX_BODY: usize = 4 * 1024 * 1024;
const MAX_CONNECTIONS: usize = 64;
/// A request (head and body) must have come in whole this long after the connection or the
/// previous answer, else the connection is closed: an idle or trickling client does not
/// hold a connection for ever.
const IDLE: Duration = Duration::from_secs(120);

/// An address or network `--allow` lets in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Net {
    ip: IpAddr,
    bits: u8,
}

impl Net {
    pub fn parse(s: &str) -> std::result::Result<Net, String> {
        let (a, b) = match s.split_once('/') {
            Some((a, b)) => (a, Some(b)),
            None => (s, None),
        };
        let ip: IpAddr = a.trim().parse().map_err(|_| format!("{:?} is not an IP address or network (192.168.1.0/24)", s))?;
        let max = if ip.is_ipv4() { 32 } else { 128 };
        let bits = match b {
            None => max,
            Some(b) => match b.trim().parse::<u8>() {
                Ok(n) if n <= max => n,
                _ => return Err(format!("{:?}: the network size is /0 to /{}", s, max)),
            },
        };
        // ::ffff:a.b.c.d/N is the IPv4 network a.b.c.d/(N-96)
        if ip.is_ipv6() && normal(ip).is_ipv4() {
            if bits < 96 {
                return Err(format!("{:?}: an IPv4 address written as IPv6 takes /96 to /128", s));
            }
            return Ok(Net { ip: normal(ip), bits: bits - 96 });
        }
        Ok(Net { ip, bits })
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.ip, normal(ip)) {
            (IpAddr::V4(n), IpAddr::V4(a)) => {
                let mask = u32::MAX.checked_shl(32u32.saturating_sub(u32::from(self.bits))).unwrap_or(0);
                u32::from(n) & mask == u32::from(a) & mask
            }
            (IpAddr::V6(n), IpAddr::V6(a)) => {
                let mask = u128::MAX.checked_shl(128u32.saturating_sub(u32::from(self.bits))).unwrap_or(0);
                u128::from(n) & mask == u128::from(a) & mask
            }
            _ => false,
        }
    }
}

impl std::fmt::Display for Net {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.ip, self.bits)
    }
}

/// An IPv4 address written as IPv6 (`::ffff:1.2.3.4`, what a dual-stack socket reports) as
/// the IPv4 address.
fn normal(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

struct Access {
    bound: IpAddr,
    allow: Vec<Net>,
}

impl Access {
    fn peer_ok(&self, ip: IpAddr) -> bool {
        normal(ip).is_loopback() || self.allow.iter().any(|n| n.contains(ip))
    }

    /// A host name from a `Host` / `Origin`: this host's own (localhost, a loopback address,
    /// the address listened on)?
    fn is_self(&self, host: &str) -> bool {
        // only the name itself: a resolver that sends *.localhost to DNS could be rebound
        let h = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
        if h == "localhost" {
            return true;
        }
        match h.parse::<IpAddr>() {
            Ok(ip) => normal(ip).is_loopback() || normal(ip) == normal(self.bound),
            Err(_) => false,
        }
    }

    /// Check `Host`: on a loopback address it must name this host (a DNS-rebinding page has
    /// its own domain there). Listening elsewhere, a name or an address is fine: the
    /// `Origin` check keeps browsers out.
    fn host_ok(&self, host: Option<&str>) -> bool {
        match host {
            None => true,
            Some(h) => !normal(self.bound).is_loopback() || self.is_self(host_part(h)),
        }
    }

    /// Check `Origin`: absent (not a browser), or this host.
    fn origin_ok(&self, origin: Option<&str>) -> bool {
        let Some(o) = origin else { return true };
        let Some(rest) = o.strip_prefix("http://").or_else(|| o.strip_prefix("https://")) else { return false };
        let authority = rest.split('/').next().unwrap_or("");
        !authority.contains('@') && self.is_self(host_part(authority))
    }
}

/// `host:port`, `[::1]:port` or `host` -> the host.
fn host_part(authority: &str) -> &str {
    if let Some(r) = authority.strip_prefix('[') {
        return r.split(']').next().unwrap_or("");
    }
    match authority.rsplit_once(':') {
        Some((h, p)) if p.bytes().all(|b| b.is_ascii_digit()) && !h.contains(':') => h,
        _ => authority,
    }
}

pub fn serve(server: Arc<Server>, ip: IpAddr, port: u16, allow: &[Net]) -> Result<()> {
    let l = TcpListener::bind((ip, port)).with_context(|| format!("cannot listen on {}", sock(ip, port)))?;
    let addr = l.local_addr()?;
    let access = Arc::new(Access { bound: ip, allow: allow.to_vec() });
    log(&format!("wtl mcp: listening on http://{}{} (MCP, no authentication)", sock(ip, addr.port()), PATH));
    if allow.is_empty() {
        log("wtl mcp: only this host may connect (127.0.0.1, ::1)");
        if !ip.is_loopback() {
            warn(&format!("listening on {}, but only this host may connect: add --allow IP or --allow NETWORK for others", ip));
        }
    } else {
        let nets: Vec<String> = allow.iter().map(|n| n.to_string()).collect();
        warn(&format!("these may connect too, with no password: {} (they can run commands in your labs)", nets.join(" ")));
    }
    warn("the lab machines reach this host's 127.0.0.1 as 10.0.2.2 (QEMU user networking): a program in a lab can use these tools too (--stdio has no port)");
    log(&format!("wtl mcp: job records in {}", server.jobs.root.display()));
    let active = Arc::new(AtomicUsize::new(0));
    for s in l.incoming() {
        let Ok(s) = s else { continue };
        let Ok(peer) = s.peer_addr() else { continue };
        if !access.peer_ok(peer.ip()) {
            warn(&format!("refused a connection from {} (not allowed: wtl mcp --allow)", peer.ip()));
            let _ = respond(&s, 403, "text/plain; charset=utf-8", b"this address may not connect (wtl mcp --allow)\n", &[], true);
            continue;
        }
        if active.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
            let _ = respond(&s, 503, "text/plain; charset=utf-8", b"too many connections\n", &[], true);
            continue;
        }
        active.fetch_add(1, Ordering::SeqCst);
        let slot = Slot(active.clone());
        let (server, access) = (server.clone(), access.clone());
        std::thread::spawn(move || {
            let _slot = slot; // given back when the thread ends, also by a panic
            connection(&server, &access, s, &normal(peer.ip()).to_string());
        });
    }
    Ok(())
}

/// A connection's place among the [`MAX_CONNECTIONS`].
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The socket, read with a deadline for the whole request ([`IDLE`] from when the request
/// is begun to be waited for), not per read.
struct Deadline {
    s: TcpStream,
    until: std::time::Instant,
}

impl Read for Deadline {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.until.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "request took too long"));
        }
        self.s.set_read_timeout(Some(left))?;
        self.s.read(buf)
    }
}

fn sock(ip: IpAddr, port: u16) -> String {
    match ip {
        IpAddr::V6(v6) => format!("[{}]:{}", v6, port),
        v4 => format!("{}:{}", v4, port),
    }
}

struct Request {
    method: String,
    path: String,
    /// lower-case names
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    keep_alive: bool,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

/// An HTTP error found while reading a request: the status and the reason.
struct Bad(u16, &'static str);

fn connection(server: &Server, access: &Access, s: TcpStream, peer: &str) {
    let _ = s.set_nodelay(true);
    let Ok(rs) = s.try_clone() else { return };
    let mut r = BufReader::new(Deadline { s: rs, until: std::time::Instant::now() + IDLE });
    loop {
        r.get_mut().until = std::time::Instant::now() + IDLE;
        let req = match read_request(&mut r, &s) {
            Ok(Some(req)) => req,
            Ok(None) => return,
            Err(Bad(status, why)) => {
                let _ = respond(&s, status, "text/plain; charset=utf-8", format!("{}\n", why).as_bytes(), &[], true);
                return;
            }
        };
        let close = !req.keep_alive;
        let (status, ctype, mut body, extra) = route(server, access, &req, peer);
        if req.method == "HEAD" {
            body.clear(); // a HEAD answer has no body (the connection would go out of step)
        }
        if respond(&s, status, ctype, &body, &extra, close).is_err() || close {
            return;
        }
    }
}

/// One request; None at the end of the connection.
fn read_request(r: &mut BufReader<Deadline>, w: &TcpStream) -> std::result::Result<Option<Request>, Bad> {
    let mut head = 0usize;
    let mut line = Vec::new();
    // the request line (blank lines before it are allowed)
    let start = loop {
        line.clear();
        match r.by_ref().take((MAX_HEAD - head) as u64).read_until(b'\n', &mut line) {
            Ok(0) => return Ok(None),
            Ok(n) => head += n,
            Err(_) => return Ok(None),
        }
        if !line.ends_with(b"\n") {
            return Err(Bad(431, "request head too large"));
        }
        let t = String::from_utf8_lossy(&line).trim().to_string();
        if !t.is_empty() {
            break t;
        }
    };
    let mut parts = start.split_whitespace();
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next()) else {
        return Err(Bad(400, "bad request line"));
    };
    if !version.starts_with("HTTP/1.") {
        return Err(Bad(505, "HTTP/1.x only"));
    }
    let mut headers = Vec::new();
    loop {
        line.clear();
        match r.by_ref().take((MAX_HEAD.saturating_sub(head)) as u64).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return Ok(None),
            Ok(n) => head += n,
        }
        if !line.ends_with(b"\n") {
            return Err(Bad(431, "request head too large"));
        }
        let t = String::from_utf8_lossy(&line);
        let t = t.trim_end_matches(['\r', '\n']);
        if t.is_empty() {
            break;
        }
        let Some((n, v)) = t.split_once(':') else { return Err(Bad(400, "bad header line")) };
        if headers.len() >= 100 {
            return Err(Bad(431, "too many headers"));
        }
        headers.push((n.trim().to_ascii_lowercase(), v.trim().to_string()));
    }
    let h = |name: &str| headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
    let conn = h("connection").unwrap_or_default().to_ascii_lowercase();
    let mut keep_alive = if version == "HTTP/1.0" { conn.contains("keep-alive") } else { !conn.contains("close") };
    if h("expect").is_some_and(|e| e.eq_ignore_ascii_case("100-continue")) {
        let _ = (&*w).write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
    }
    let chunked = h("transfer-encoding").is_some_and(|t| t.to_ascii_lowercase().contains("chunked"));
    if chunked && h("content-length").is_some() {
        keep_alive = false; // RFC 9112 6.1: chunked wins, and the connection is closed after
    }
    let body = if chunked {
        read_chunked(r, MAX_HEAD.saturating_sub(head))?
    } else {
        let n = match h("content-length") {
            None => 0,
            Some(v) => v.parse::<usize>().map_err(|_| Bad(400, "bad Content-Length"))?,
        };
        if n > MAX_BODY {
            return Err(Bad(413, "body too large (at most 4 MiB)"));
        }
        let mut b = vec![0u8; n];
        r.read_exact(&mut b).map_err(|_| Bad(400, "body shorter than Content-Length"))?;
        b
    };
    // origin-form (/mcp) or absolute-form (http://host:port/mcp)
    let target = match target.strip_prefix("http://").or_else(|| target.strip_prefix("https://")) {
        Some(rest) => rest.find('/').map(|i| &rest[i..]).unwrap_or("/"),
        None => target,
    };
    let path = target.split('?').next().unwrap_or("").to_string();
    Ok(Some(Request { method: method.to_string(), path, headers, body, keep_alive }))
}

/// A chunked body; its trailers may take up `trailer_room` bytes (what is left of
/// [`MAX_HEAD`]).
fn read_chunked(r: &mut BufReader<Deadline>, mut trailer_room: usize) -> std::result::Result<Vec<u8>, Bad> {
    let mut body = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        if r.by_ref().take(1024).read_line(&mut line).map_err(|_| Bad(400, "bad chunk"))? == 0 {
            return Err(Bad(400, "bad chunk"));
        }
        let size = line.trim().split(';').next().unwrap_or("").trim();
        let n = usize::from_str_radix(size, 16).map_err(|_| Bad(400, "bad chunk size"))?;
        if n == 0 {
            // trailers, up to the blank line
            loop {
                line.clear();
                let got = r.by_ref().take(trailer_room as u64 + 1).read_line(&mut line).map_err(|_| Bad(400, "bad trailer"))?;
                if got > trailer_room {
                    return Err(Bad(431, "trailers too large"));
                }
                trailer_room -= got;
                if got == 0 || line.trim().is_empty() {
                    return Ok(body);
                }
            }
        }
        if n > MAX_BODY - body.len() {
            return Err(Bad(413, "body too large (at most 4 MiB)"));
        }
        let at = body.len();
        body.resize(at + n, 0);
        r.read_exact(&mut body[at..]).map_err(|_| Bad(400, "chunk shorter than its size"))?;
        let mut crlf = [0u8; 2];
        r.read_exact(&mut crlf).map_err(|_| Bad(400, "bad chunk end"))?;
        if crlf != *b"\r\n" {
            return Err(Bad(400, "a chunk does not end with CRLF"));
        }
    }
}

type Answer = (u16, &'static str, Vec<u8>, Vec<(&'static str, String)>);

fn text(status: u16, msg: &str) -> Answer {
    (status, "text/plain; charset=utf-8", format!("{}\n", msg).into_bytes(), vec![])
}

fn json_answer(status: u16, v: &Value) -> Answer {
    (status, "application/json", serde_json::to_vec(v).unwrap_or_default(), vec![])
}

fn route(server: &Server, access: &Access, req: &Request, peer: &str) -> Answer {
    if !access.host_ok(req.header("host")) {
        warn(&format!("refused a request from {} for Host {:?} (not this host: DNS rebinding?)", peer, req.header("host").unwrap_or("")));
        return text(403, "the Host header does not name this host");
    }
    let origin = req.header("origin");
    if !access.origin_ok(origin) {
        warn(&format!("refused a request from {} with Origin {:?} (a web page may not use wtl mcp)", peer, origin.unwrap_or("")));
        let body = rpc_error(&Value::Null, code::INVALID_REQUEST, "Forbidden: this Origin may not use wtl mcp", None);
        let mut v = body;
        if let Some(o) = v.as_object_mut() {
            o.remove("id");
        }
        return json_answer(403, &v);
    }
    // a page on this host (localhost) may call it from a browser: CORS
    let mut cors: Vec<(&'static str, String)> = Vec::new();
    if let Some(o) = origin {
        cors.push(("Access-Control-Allow-Origin", o.to_string()));
        cors.push(("Vary", "Origin".into()));
        cors.push(("Access-Control-Expose-Headers", "MCP-Protocol-Version".into()));
    }
    let with = |mut a: Answer, extra: &[(&'static str, String)]| {
        a.3.extend(extra.iter().cloned());
        a
    };
    let path = req.path.trim_end_matches('/');
    if path != PATH {
        return with(text(404, &format!("not found: the MCP endpoint is {}", PATH)), &cors);
    }
    match req.method.as_str() {
        "POST" => {}
        "OPTIONS" => {
            let mut a: Answer = (204, "text/plain", Vec::new(), cors.clone());
            a.3.push(("Access-Control-Allow-Methods", "POST, OPTIONS".into()));
            a.3.push((
                "Access-Control-Allow-Headers",
                "Content-Type, Accept, MCP-Protocol-Version, Mcp-Method, Mcp-Name, Mcp-Session-Id, Last-Event-ID, Authorization".into(),
            ));
            a.3.push(("Access-Control-Max-Age", "600".into()));
            a.3.push(("Allow", "POST, OPTIONS".into()));
            return a;
        }
        // no event stream (GET) and no sessions (DELETE)
        _ => {
            let mut a = with(text(405, "wtl mcp takes POST (no event stream, no sessions)"), &cors);
            a.3.push(("Allow", "POST, OPTIONS".into()));
            return a;
        }
    }
    let ctype = req.header("content-type").unwrap_or("").to_ascii_lowercase();
    if !ctype.starts_with("application/json") {
        return with(text(415, "the body must be application/json"), &cors);
    }
    let msg: Value = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(e) => return with(json_answer(400, &rpc_error(&Value::Null, code::PARSE, &format!("Parse error: {}", e), None)), &cors),
    };
    let from = Origin {
        peer,
        http: true,
        version_header: req.header("mcp-protocol-version"),
        method_header: req.header("mcp-method"),
        name_header: req.header("mcp-name"),
    };
    let reply = server.handle(msg, &from);
    match reply.body {
        None => with((reply.status, "text/plain", Vec::new(), vec![]), &cors),
        Some(b) => with(json_answer(reply.status, &b), &cors),
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        200 => "OK",
        202 => "Accepted",
        204 => "No Content",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        505 => "HTTP Version Not Supported",
        _ => "",
    }
}

fn respond(mut s: &TcpStream, status: u16, ctype: &str, body: &[u8], extra: &[(&'static str, String)], close: bool) -> std::io::Result<()> {
    let mut head = format!("HTTP/1.1 {} {}\r\n", status, reason(status));
    if !body.is_empty() {
        head.push_str(&format!("Content-Type: {}\r\n", ctype));
    }
    head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    for (k, v) in extra {
        head.push_str(&format!("{}: {}\r\n", k, v));
    }
    head.push_str(if close { "Connection: close\r\n\r\n" } else { "Connection: keep-alive\r\n\r\n" });
    s.write_all(head.as_bytes())?;
    s.write_all(body)?;
    s.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access(bound: &str, allow: &[&str]) -> Access {
        Access { bound: bound.parse().unwrap(), allow: allow.iter().map(|a| Net::parse(a).unwrap()).collect() }
    }

    #[test]
    fn nets() {
        let n = Net::parse("192.168.1.0/24").unwrap();
        assert!(n.contains("192.168.1.77".parse().unwrap()));
        assert!(!n.contains("192.168.2.1".parse().unwrap()));
        assert!(n.contains("::ffff:192.168.1.5".parse().unwrap()));
        assert!(Net::parse("10.0.0.1").unwrap().contains("10.0.0.1".parse().unwrap()));
        assert!(!Net::parse("10.0.0.1").unwrap().contains("10.0.0.2".parse().unwrap()));
        assert!(Net::parse("0.0.0.0/0").unwrap().contains("8.8.8.8".parse().unwrap()));
        assert!(Net::parse("fd00::/8").unwrap().contains("fd12::1".parse().unwrap()));
        assert!(Net::parse("10.0.0.0/33").is_err());
        assert!(Net::parse("nope").is_err());
        assert_eq!(Net::parse("10.1.2.3/8").unwrap().to_string(), "10.1.2.3/8");
        // an IPv4 address written as IPv6: the IPv4 network
        assert_eq!(Net::parse("::ffff:10.9.9.9").unwrap(), Net::parse("10.9.9.9/32").unwrap());
        assert!(Net::parse("::ffff:10.9.0.0/112").unwrap().contains("10.9.200.1".parse().unwrap()));
        assert!(!Net::parse("::ffff:10.9.9.9").unwrap().contains("192.168.1.182".parse().unwrap()));
        assert!(Net::parse("::ffff:10.0.0.0/64").is_err());
    }

    #[test]
    fn peers() {
        let a = access("127.0.0.1", &[]);
        assert!(a.peer_ok("127.0.0.1".parse().unwrap()));
        assert!(a.peer_ok("::1".parse().unwrap()));
        assert!(a.peer_ok("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!a.peer_ok("192.168.1.5".parse().unwrap()));
        assert!(access("0.0.0.0", &["192.168.1.0/24"]).peer_ok("192.168.1.5".parse().unwrap()));
    }

    #[test]
    fn hosts_and_origins() {
        let a = access("127.0.0.1", &[]);
        for h in ["127.0.0.1:8737", "localhost:8737", "localhost", "[::1]:8737", "LocalHost:1"] {
            assert!(a.host_ok(Some(h)), "{}", h);
        }
        assert!(a.host_ok(None));
        for h in ["evil.example:8737", "192.168.1.5:8737", "127.0.0.1.evil.example", "app.localhost", "localhost."] {
            assert!(!a.host_ok(Some(h)), "{}", h);
        }
        assert!(a.origin_ok(None));
        for o in ["http://localhost:6274", "http://127.0.0.1:3000", "https://[::1]", "http://localhost"] {
            assert!(a.origin_ok(Some(o)), "{}", o);
        }
        for o in ["null", "http://evil.example", "http://1.2.3.4", "file://", "http://localhost@evil.example", "http://127.0.0.1.nip.io"] {
            assert!(!a.origin_ok(Some(o)), "{}", o);
        }
        // listening on a LAN address: any Host, but only this host's origins
        let a = access("192.168.1.10", &["192.168.1.0/24"]);
        assert!(a.host_ok(Some("labbox:8737")));
        assert!(a.origin_ok(Some("http://192.168.1.10:8737")));
        assert!(!a.origin_ok(Some("http://192.168.1.11:8737")));
    }
}
