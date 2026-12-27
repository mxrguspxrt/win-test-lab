//! `wtl mcp`: an MCP (Model Context Protocol) server, so an AI agent can build, start, test
//! and run commands in labs. Over HTTP (Streamable HTTP, JSON answers, no sessions) on
//! 127.0.0.1 by default, or over stdio.
//!
//! Both protocol eras are served:
//! * modern (2026-07-28): no handshake, each request carries its version in
//!   `params._meta["io.modelcontextprotocol/protocolVersion"]`; `server/discover`;
//! * legacy (2024-11-05 .. 2025-11-25): `initialize` first, then the version in the
//!   `MCP-Protocol-Version` header (assumed 2025-03-26 without one).
//!
//! Each tool that runs a `wtl` command starts a job (a child `wtl` process, see `mcp/jobs.rs`) and
//! waits for it up to the call's `wait` seconds; a job that is still running is answered with
//! its id, and `job_status` waits for it again. There is no authentication: anything that
//! can connect may use every tool, which is why only this host's loopback addresses may
//! connect unless `--allow` says otherwise.

mod http;
mod jobs;
mod tools;

use crate::home::Home;
use crate::jobrec;
use crate::logx::{err, log};
use anyhow::Result;
use serde_json::{json, Map, Value};
use std::io::{BufRead, Write};
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub use http::Net;

/// The modern revision this server speaks.
pub const MODERN: &str = "2026-07-28";
/// The legacy revisions an `initialize` may ask for, newest first.
pub const LEGACY: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_SERVER: &str = "io.modelcontextprotocol/serverInfo";
/// The most messages one JSON-RPC batch (2025-03-26) may hold.
const MAX_BATCH: usize = 100;
/// The default port of `wtl mcp`.
pub const DEFAULT_PORT: u16 = 8737;

/// JSON-RPC and MCP error codes.
pub mod code {
    pub const PARSE: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL: i64 = -32603;
    pub const HEADER_MISMATCH: i64 = -32020;
    pub const UNSUPPORTED_VERSION: i64 = -32022;
}

/// `wtl mcp`
#[derive(clap::Args, Debug)]
#[command(
    about = "serve the lab commands to AI agents over MCP (HTTP on 127.0.0.1, or stdio); no authentication",
    after_help = "Every tool is a wtl command (list_labs, lab_status, build_lab, start_lab, exec, run_test, save_lab, \
copy_thin, reset_lab, delete_lab, ...). A call waits up to its `wait` seconds; a longer command answers with a job id, \
and job_status waits for it again. Every job has a record in <runs>/jobs/<id>/ (job.json, and stdout.txt and stderr.txt \
for the ones wtl mcp ran; wtl home shows the runs folder); list_jobs also shows the earlier servers' jobs and the lab \
commands run in a terminal.

There is no password or token: whoever can connect can build, delete and run commands in your labs, and mount this \
host's folders into them. By default only this host may connect (127.0.0.1 and ::1); --allow lets others in.

  wtl mcp                                  http://127.0.0.1:8737/mcp
  wtl mcp --port 9000
  wtl mcp --ip 0.0.0.0 --allow 192.168.1.0/24
  wtl mcp --stdio                          for an agent that starts the server itself

  claude mcp add --transport http wtl http://127.0.0.1:8737/mcp"
)]
pub struct Cli {
    /// the address to listen on (default 127.0.0.1; 0.0.0.0 or :: for every interface)
    #[arg(long, value_name = "IP")]
    pub ip: Option<IpAddr>,
    /// the port to listen on (default 8737; 0 picks a free one)
    #[arg(long, value_name = "PORT")]
    pub port: Option<u16>,
    /// also let these addresses connect: an IP or a network (192.168.1.0/24); repeat it for
    /// more. Default: only this host's loopback addresses
    #[arg(long, value_name = "IP[/BITS]", value_parser = Net::parse)]
    pub allow: Vec<Net>,
    /// speak MCP on stdin/stdout instead of HTTP (the agent starts `wtl mcp --stdio` itself)
    #[arg(long, conflicts_with_all = ["ip", "port", "allow"])]
    pub stdio: bool,
}

/// `wtl mcp ...`; returns the exit code.
pub fn main(a: &Cli) -> i32 {
    let server = match Server::new() {
        Ok(s) => Arc::new(s),
        Err(e) => {
            err(&format!("wtl mcp: {:#}", e));
            return 2;
        }
    };
    let r = if a.stdio {
        stdio(server)
    } else {
        let ip = a.ip.unwrap_or(IpAddr::from([127, 0, 0, 1]));
        http::serve(server, ip, a.port.unwrap_or(DEFAULT_PORT), &a.allow)
    };
    match r {
        Ok(()) => 0,
        Err(e) => {
            err(&format!("wtl mcp: {:#}", e));
            2
        }
    }
}

pub struct Server {
    tools: Vec<tools::Tool>,
    jobs: jobs::Jobs,
}

/// Where a request came from and what its transport said about it.
pub struct Origin<'a> {
    /// for the log: "127.0.0.1", "stdio"
    pub peer: &'a str,
    /// HTTP: the `MCP-Protocol-Version`, `Mcp-Method` and `Mcp-Name` headers (None: not
    /// sent); stdio: all None and `http` false
    pub http: bool,
    pub version_header: Option<&'a str>,
    pub method_header: Option<&'a str>,
    pub name_header: Option<&'a str>,
}

/// The answer to one message: a JSON-RPC response (None for a notification) and, for HTTP,
/// the status it goes with.
pub struct Reply {
    pub status: u16,
    pub body: Option<Value>,
}

/// The era of a request.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Era {
    Modern,
    Legacy,
}

fn rpc_error(id: &Value, code: i64, message: &str, data: Option<Value>) -> Value {
    let mut e = json!({"code": code, "message": message});
    if let Some(d) = data {
        e["data"] = d;
    }
    json!({"jsonrpc": "2.0", "id": id, "error": e})
}

/// The HTTP status of a JSON-RPC error: a legacy client gets 200 (the error is in the body),
/// a modern one the status the 2026-07-28 transport names.
fn error_status(era: Era, code: i64) -> u16 {
    match era {
        Era::Legacy => 200,
        Era::Modern => match code {
            code::METHOD_NOT_FOUND => 404,
            code::INTERNAL => 500,
            _ => 400,
        },
    }
}

/// `=?base64?...?=` (how a client sends a header value that is not plain ASCII), decoded.
fn header_value(v: &str) -> Option<String> {
    use base64::Engine;
    match v.strip_prefix("=?base64?").and_then(|r| r.strip_suffix("?=")) {
        Some(b) => base64::engine::general_purpose::STANDARD.decode(b).ok().and_then(|d| String::from_utf8(d).ok()),
        None => Some(v.to_string()),
    }
}

impl Server {
    pub fn new() -> Result<Server> {
        // Windows: our stdio (an agent's pipes, with --stdio) must not live on in the jobs'
        // QEMU and LAN hub
        crate::sys::no_inherit_std_handles();
        let home = Home::resolve()?;
        Ok(Server { tools: tools::all(), jobs: jobs::Jobs::new(&home.runs_dir, Some(&home.dir))? })
    }

    fn server_info() -> Value {
        json!({"name": "wtl", "title": "win-test-lab", "version": env!("CARGO_PKG_VERSION")})
    }

    fn instructions() -> &'static str {
        "win-test-lab: Windows labs (domain controllers, members, workstations) in QEMU on this host. \
         list_labs shows the built labs, lab_files the ones that can be built. A lab has a saved state and, once \
         started, unsaved changes: stop_lab keeps them, save_lab keeps them for good, reset_lab discards them; \
         copy_thin makes a cheap copy to experiment in. exec runs a command on a machine of a running lab, run_test a \
         run file's steps. Every tool that runs a wtl command waits up to `wait` seconds; if the command is still \
         running the answer has state \"running\" and a job id: call job_status with it (it waits again) until the \
         state is done, failed, cancelled or lost (lost: its wtl ended without recording how). Building takes minutes to hours, starting a lab minutes. Paths (config, \
         mount, iso) are paths on the host wtl mcp runs on."
    }

    /// One HTTP body or stdio line, parsed: a message or (legacy 2025-03-26) a batch.
    pub fn handle(&self, msg: Value, from: &Origin) -> Reply {
        match msg {
            Value::Array(items) => {
                if items.is_empty() || items.len() > MAX_BATCH {
                    let why = if items.is_empty() {
                        "empty batch".to_string()
                    } else {
                        format!("a batch of {} messages (at most {})", items.len(), MAX_BATCH)
                    };
                    return Reply { status: 400, body: Some(rpc_error(&Value::Null, code::INVALID_REQUEST, &why, None)) };
                }
                let out: Vec<Value> = items.into_iter().filter_map(|m| self.handle_one(m, from).body).collect();
                if out.is_empty() {
                    Reply { status: 202, body: None }
                } else {
                    Reply { status: 200, body: Some(Value::Array(out)) }
                }
            }
            m => self.handle_one(m, from),
        }
    }

    fn handle_one(&self, msg: Value, from: &Origin) -> Reply {
        let Value::Object(obj) = msg else {
            return Reply { status: 400, body: Some(rpc_error(&Value::Null, code::INVALID_REQUEST, "not a JSON-RPC message", None)) };
        };
        let method = obj.get("method").and_then(|m| m.as_str()).map(str::to_string);
        let id = obj.get("id").cloned();
        let Some(method) = method else {
            // a response (we send no requests) or garbage: nothing to answer
            if obj.contains_key("result") || obj.contains_key("error") {
                return Reply { status: 202, body: None };
            }
            return Reply { status: 400, body: Some(rpc_error(&id.unwrap_or(Value::Null), code::INVALID_REQUEST, "no method", None)) };
        };
        let params = obj.get("params").cloned().unwrap_or(Value::Null);
        let Some(id) = id else {
            // a notification: notifications/initialized, notifications/cancelled, ... need no
            // answer (a cancelled call's job keeps running; cancel_job stops it)
            return Reply { status: 202, body: None };
        };
        if !(id.is_string() || id.is_i64() || id.is_u64()) {
            return Reply {
                status: 400,
                body: Some(rpc_error(&Value::Null, code::INVALID_REQUEST, "the id must be a string or an integer", None)),
            };
        }
        let meta_version = params.get("_meta").and_then(|m| m.get(META_VERSION)).and_then(|v| v.as_str()).map(str::to_string);
        let era = if meta_version.is_some() { Era::Modern } else { Era::Legacy };
        let fail = |code: i64, message: &str, data: Option<Value>| Reply {
            status: error_status(era, code),
            body: Some(rpc_error(&id, code, message, data)),
        };
        let supported = || {
            let mut v = vec![MODERN];
            v.extend(LEGACY);
            json!(v)
        };

        // the version and the headers that mirror the body
        match (&meta_version, from.version_header) {
            (Some(v), _) if v != MODERN => {
                return fail(
                    code::UNSUPPORTED_VERSION,
                    "Unsupported protocol version",
                    Some(json!({"supported": supported(), "requested": v})),
                );
            }
            (Some(v), h) if from.http => {
                if h != Some(v.as_str()) {
                    return fail(
                        code::HEADER_MISMATCH,
                        &format!("Header mismatch: MCP-Protocol-Version {:?}, the request's _meta says {:?}", h.unwrap_or(""), v),
                        None,
                    );
                }
                if from.method_header != Some(method.as_str()) {
                    return fail(
                        code::HEADER_MISMATCH,
                        &format!(
                            "Header mismatch: Mcp-Method {:?}, the request's method is {:?}",
                            from.method_header.unwrap_or(""),
                            method
                        ),
                        None,
                    );
                }
                if matches!(method.as_str(), "tools/call" | "resources/read" | "prompts/get") {
                    let body_name = params.get("name").or_else(|| params.get("uri")).and_then(|n| n.as_str());
                    let header = from.name_header.and_then(header_value);
                    if header.as_deref() != body_name {
                        return fail(
                            code::HEADER_MISMATCH,
                            &format!(
                                "Header mismatch: Mcp-Name {:?}, the request names {:?}",
                                from.name_header.unwrap_or(""),
                                body_name.unwrap_or("")
                            ),
                            None,
                        );
                    }
                }
            }
            (None, Some(h)) if method != "initialize" => {
                if h == MODERN {
                    // a modern request after all: 400, as the 2026-07-28 transport says
                    let message = format!("Header mismatch: MCP-Protocol-Version {} needs params._meta[\"{}\"]", h, META_VERSION);
                    return Reply {
                        status: error_status(Era::Modern, code::HEADER_MISMATCH),
                        body: Some(rpc_error(&id, code::HEADER_MISMATCH, &message, None)),
                    };
                }
                if !LEGACY.contains(&h) {
                    // legacy: an invalid or unsupported version header is a 400
                    return Reply {
                        status: 400,
                        body: Some(rpc_error(
                            &id,
                            code::INVALID_REQUEST,
                            &format!("unsupported MCP-Protocol-Version {:?} (supported: {})", h, supported()),
                            None,
                        )),
                    };
                }
            }
            _ => {}
        }

        let result = match method.as_str() {
            "initialize" => {
                let asked = params.get("protocolVersion").and_then(|v| v.as_str()).unwrap_or("");
                let v = if LEGACY.contains(&asked) { asked } else { LEGACY[0] };
                Ok(json!({
                    "protocolVersion": v,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": Self::server_info(),
                    "instructions": Self::instructions(),
                }))
            }
            "server/discover" => Ok(json!({
                "supportedVersions": supported(),
                "capabilities": {"tools": {}},
                "instructions": Self::instructions(),
                "ttlMs": 3_600_000,
                "cacheScope": "public",
            })),
            "ping" => Ok(json!({})),
            "tools/list" => {
                let mut r = json!({"tools": self.tools.iter().map(|t| t.describe()).collect::<Vec<_>>()});
                if era == Era::Modern {
                    r["ttlMs"] = json!(3_600_000);
                    r["cacheScope"] = json!("public");
                }
                Ok(r)
            }
            "tools/call" => self.call(&params, from),
            _ => Err((code::METHOD_NOT_FOUND, format!("Method not found: {}", method))),
        };
        match result {
            Ok(mut r) => {
                if era == Era::Modern || method == "server/discover" {
                    r["resultType"] = json!("complete");
                    let meta = r.as_object_mut().map(|o| o.entry("_meta").or_insert_with(|| json!({})));
                    if let Some(Value::Object(m)) = meta {
                        m.insert(META_SERVER.into(), Self::server_info());
                    }
                }
                Reply { status: 200, body: Some(json!({"jsonrpc": "2.0", "id": id, "result": r})) }
            }
            Err((c, m)) => fail(c, &m, None),
        }
    }

    /// `tools/call`: Err is a protocol error (unknown tool, malformed params); a bad
    /// argument or a failed command is a result with isError.
    fn call(&self, params: &Value, from: &Origin) -> std::result::Result<Value, (i64, String)> {
        let name = params.get("name").and_then(|n| n.as_str()).ok_or((code::INVALID_PARAMS, "tools/call needs params.name".to_string()))?;
        let tool = self.tools.iter().find(|t| t.name == name).ok_or_else(|| (code::INVALID_PARAMS, format!("Unknown tool: {}", name)))?;
        let empty = Map::new();
        let args = match params.get("arguments") {
            None | Some(Value::Null) => &empty,
            Some(Value::Object(m)) => m,
            Some(_) => return Err((code::INVALID_PARAMS, "params.arguments must be an object".into())),
        };
        if let Err(e) = tool.check(args) {
            return Ok(tool_error(&e));
        }
        let wait = Duration::from_secs(tool.wait_of(args));
        Ok(match tool.kind {
            tools::Kind::Wtl(words) => {
                let argv = tool.argv(words, args);
                match self.jobs.start(tool.name, argv) {
                    Err(e) => tool_error(&format!("{:#}", e)),
                    Ok(job) => {
                        log(&format!("job {}: {} (from {})", job.id, job.command(), from.peer));
                        job.wait(wait);
                        job_result(&job.view(), None, true)
                    }
                }
            }
            tools::Kind::LabFiles => match lab_files() {
                Ok(v) => structured(v.clone(), &serde_json::to_string_pretty(&v).unwrap_or_default()),
                Err(e) => tool_error(&format!("{:#}", e)),
            },
            tools::Kind::ListJobs => {
                let text = |k: &str| args.get(k).and_then(|v| v.as_str());
                if let Some(st) = text("state").filter(|s| !STATES.contains(s)) {
                    return Ok(tool_error(&format!("list_jobs: state {:?} is none of {}", st, STATES.join(", "))));
                }
                if let Some(so) = text("source").filter(|s| !["terminal", "mcp"].contains(s)) {
                    return Ok(tool_error(&format!("list_jobs: source {:?} is neither terminal nor mcp", so)));
                }
                let children = args.get("include_children").and_then(|v| v.as_bool()).unwrap_or(false);
                let jobs: Vec<Value> = self
                    .views()
                    .into_iter()
                    .filter(|v| {
                        let r = v.rec.as_ref();
                        text("lab").is_none_or(|l| r.and_then(|r| r.lab.as_deref()) == Some(l))
                            && text("state").is_none_or(|s| v.state == s)
                            && text("source").is_none_or(|s| v.source() == s)
                            && (children || r.is_none_or(|r| r.parent.is_none()))
                    })
                    .take(MAX_LISTED)
                    .map(|v| v.summary())
                    .collect();
                let v = json!({"jobs": jobs, "folder": self.jobs.root.display().to_string()});
                structured(v.clone(), &serde_json::to_string_pretty(&v).unwrap_or_default())
            }
            tools::Kind::JobStatus | tools::Kind::CancelJob => {
                let id = args.get("job").and_then(|v| v.as_str()).unwrap_or_default();
                let lines = args.get("log_lines").and_then(|v| v.as_u64()).map(|n| n.min(5000) as usize);
                let cancel = tool.kind == tools::Kind::CancelJob;
                let force = args.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
                if let Some(job) = self.jobs.get(id) {
                    if cancel && job.cancel(force) {
                        log(&format!("job {}: cancelled{} (from {})", job.id, if force { ", forced" } else { "" }, from.peer));
                    }
                    job.wait(wait);
                    return Ok(job_result(&job.view(), if cancel { Some(20) } else { lines }, false));
                }
                let dir = self.jobs.root.join(id);
                let Some(rec) = jobrec::is_id(id).then(|| jobrec::load(&dir)).flatten() else {
                    return Ok(tool_error(&format!(
                        "no job {:?} (list_jobs shows them; their records are in {})",
                        id,
                        self.jobs.root.display()
                    )));
                };
                let t0 = Instant::now();
                if cancel {
                    match cancel_other(&dir, &rec, force, from) {
                        Err(e) => return Ok(tool_error(&format!("job {}: {}", id, e))),
                        // signalled: its end is recorded once it is gone, whatever `wait` says
                        Ok(Some(exit)) => reap_other(&dir, exit, wait.max(REAP_WAIT)),
                        // it no longer runs (ended, or lost): only its state is reported
                        Ok(None) => {}
                    }
                }
                let Some(v) = wait_record(&dir, wait.saturating_sub(t0.elapsed())) else {
                    return Ok(tool_error(&format!("job {}: its record is gone from {}", id, dir.display())));
                };
                job_result(&v, if cancel { Some(20) } else { lines }, false)
            }
        })
    }
}

/// The states list_jobs filters by.
const STATES: [&str; 5] = ["running", "done", "failed", "cancelled", "lost"];
/// The most jobs list_jobs shows.
const MAX_LISTED: usize = 200;

impl Server {
    /// Every job: this server's (from memory: it knows their state first) and every record in
    /// `<runs>/jobs` (other and earlier servers', the terminal's), newest first.
    fn views(&self) -> Vec<jobs::View> {
        let mut out: Vec<jobs::View> = self.jobs.all().iter().map(|j| j.view()).collect();
        let own: std::collections::HashSet<String> = out.iter().map(|v| v.id.clone()).collect();
        for (dir, rec) in jobrec::scan(&self.jobs.root) {
            let v = jobs::View::of_record(&dir, rec);
            if !own.contains(&v.id) {
                out.push(v);
            }
        }
        let key = |v: &jobs::View| chrono::DateTime::parse_from_rfc3339(&v.started).map(|t| t.timestamp()).unwrap_or(0);
        out.sort_by(|a, b| key(b).cmp(&key(a)).then_with(|| b.id.cmp(&a.id)));
        out
    }
}

/// A job's record, read again every 500 ms until the job no longer runs or `wait` is up.
fn wait_record(dir: &Path, wait: Duration) -> Option<jobs::View> {
    let end = Instant::now() + wait;
    loop {
        let v = jobs::View::of_record(dir, jobrec::load(dir)?);
        let now = Instant::now();
        if v.state != "running" || now >= end {
            return Some(v);
        }
        std::thread::sleep((end - now).min(Duration::from_millis(500)));
    }
}

/// cancel_job for a job this server did not start: only while its process holds the record's
/// lock (so the pid is still that process). SIGTERM to that process, as Ctrl-C would (the
/// programs a terminal `wtl build` started are not reached); `force`: SIGKILL. On Windows
/// both are TerminateProcess, no clean-up: only with `force`. Some(the exit code the signal
/// gives): it was signalled; None: it no longer runs (ended, or lost), nothing was sent.
fn cancel_other(dir: &Path, rec: &jobrec::JobFile, force: bool, from: &Origin) -> std::result::Result<Option<i32>, String> {
    if rec.state != "running" {
        return Ok(None);
    }
    let pid = match (jobrec::lock_state(dir), rec.pid) {
        // its pid may be another program's by now
        (jobrec::LockState::Unknown, _) => {
            return Err(format!("cannot probe its lock {}, so it is not known to run: not signalled", dir.join("job.lock").display()))
        }
        (jobrec::LockState::Held, Some(p)) => p,
        (jobrec::LockState::Free, _) if jobrec::seen_state(dir, rec) == "lost" => return Ok(None),
        _ => return Err("its process has not started yet; try again in a moment".into()),
    };
    if cfg!(windows) && !force {
        return Err(format!(
            "it was not started by this server, and on Windows another process can only be ended at once, with no clean-up \
             (TerminateProcess of pid {}): call cancel_job with force to do that",
            pid
        ));
    }
    let sent = if force { crate::sys::kill_hard(pid) } else { crate::sys::terminate(pid) };
    if !sent {
        return Err(format!("cannot signal its process (pid {})", pid));
    }
    log(&format!("job {}: cancelled{} (pid {}, from {})", rec.id, if force { ", forced" } else { "" }, pid, from.peer));
    // TerminateProcess(1); SIGKILL / SIGTERM as a shell shows them
    Ok(Some(if cfg!(windows) {
        1
    } else if force {
        128 + 9
    } else {
        128 + 15
    }))
}

/// How long cancel_job waits at least for a process it signalled to let its lock go (the
/// call's `wait` when that is longer).
const REAP_WAIT: Duration = Duration::from_secs(10);

/// The end of a job [`cancel_other`] signalled: once its process let the lock go (up to
/// `limit`), a record still running says cancelled with `exit` (it could not write its
/// end: SIGKILL, or a SIGTERM to a command that does not catch it). One still held after that
/// cleans up after a Ctrl-C and writes its own end.
fn reap_other(dir: &Path, exit: i32, limit: Duration) {
    let end = Instant::now() + limit;
    while jobrec::lock_state(dir) == jobrec::LockState::Held {
        if Instant::now() >= end {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if !jobrec::finish_signalled(dir, exit) {
        let id = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        log(&format!("job {}: cannot record its end, its lock is held", id));
    }
}

fn structured(v: Value, text: &str) -> Value {
    json!({"content": [{"type": "text", "text": text}], "structuredContent": v, "isError": false})
}

fn tool_error(msg: &str) -> Value {
    json!({"content": [{"type": "text", "text": msg}], "isError": true})
}

/// A job as a tool result: its state and, once it ended, its output; the end of its log
/// (`log_lines` lines; default 20 while it runs, 60 once it ended). A failed, cancelled or
/// lost job is an error result.
fn job_result(job: &jobs::View, log_lines: Option<usize>, first: bool) -> Value {
    let state = job.state.as_str();
    let running = state == "running";
    let output = match &job.out {
        Some(p) if !running => jobs::tail(p, 256 * 1024, usize::MAX),
        _ => String::new(),
    };
    let log_text =
        job.log.as_ref().map(|p| jobs::tail(p, 256 * 1024, log_lines.unwrap_or(if running { 20 } else { 60 }))).unwrap_or_default();
    let run_dir = job.rec.as_ref().and_then(|r| r.run_dir.clone());
    let mut v = job.summary();
    v["output"] = json!(output);
    v["log"] = json!(log_text);
    v["output_file"] = json!(job.out.as_ref().map(|p| p.display().to_string()));
    v["log_file"] = json!(job.log.as_ref().map(|p| p.display().to_string()));
    // list_labs / lab_status print JSON: hand it over parsed too (only theirs: an exec's or
    // copy_thin's output may happen to be JSON, like "123")
    if matches!(job.tool.as_deref(), Some("list_labs" | "lab_status")) {
        if let Ok(parsed) = serde_json::from_str::<Value>(output.trim()) {
            v["result"] = parsed;
        }
    }
    let mut text = format!("{}: {}", job.command, state);
    if let Some(c) = job.exit {
        text.push_str(&format!(", exit {}", c));
    }
    match job.seconds {
        Some(s) => text.push_str(&format!(" ({}s), job {}\n", s, job.id)),
        None => text.push_str(&format!(", job {}\n", job.id)),
    }
    if running {
        text.push_str(&format!(
            "still running: call job_status with job {:?} to wait for it{}\n",
            job.id,
            if first { "" } else { " again" }
        ));
    }
    if state == "lost" {
        text.push_str("its wtl ended without recording how (killed, crashed, or the host went down; or its job.lock cannot be probed)\n");
    }
    if job.out.is_none() {
        // a job another wtl started (a build's `wtl build-image`) writes into that one's output
        match job.rec.as_ref().and_then(|r| r.parent.as_deref()) {
            Some(p) if job.source() == "mcp" => text.push_str(&format!(
                "its output went to the log of job {} that started it (its lines prefixed with [image]): call job_status with job {:?}\n",
                p, p
            )),
            Some(p) => text.push_str(&format!("its output went to the terminal that job {}, which started it, ran in\n", p)),
            None => text.push_str("its output went to the terminal it ran in\n"),
        }
    }
    if let Some(d) = &run_dir {
        text.push_str(&format!("results: {}\n", d));
    }
    if !output.is_empty() {
        text.push_str("--- output ---\n");
        text.push_str(&output);
        if !output.ends_with('\n') {
            text.push('\n');
        }
    }
    if !log_text.is_empty() {
        text.push_str("--- log ---\n");
        text.push_str(&log_text);
    }
    json!({
        "content": [{"type": "text", "text": text}],
        "structuredContent": v,
        "isError": matches!(state, "failed" | "cancelled" | "lost"),
    })
}

/// lab_files: the lab names build_lab accepts, each with its domain (or none: a workgroup)
/// and its machines' OS and role, read from the lab file (not its passwords).
fn lab_files() -> Result<Value> {
    let home = Home::resolve()?;
    let labs: Vec<Value> = crate::assets::lab_names(&home)
        .into_iter()
        .map(|n| {
            let own = home.labs_dir().join(format!("{}.json", n));
            let (file, text) = if own.is_file() {
                (Value::from(own.display().to_string()), std::fs::read_to_string(&own).ok())
            } else {
                (Value::from("built into wtl"), crate::assets::builtin_lab(&n).map(str::to_string))
            };
            let def: Value = text.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
            let mut machines = Map::new();
            for (k, m) in def.get("machines").and_then(|m| m.as_object()).into_iter().flatten() {
                let mut e = Map::new();
                for f in ["os", "role"] {
                    if let Some(x) = m.get(f) {
                        e.insert(f.into(), x.clone());
                    }
                }
                machines.insert(k.clone(), Value::Object(e));
            }
            json!({
                "name": n,
                "domain": def.get("domain").cloned().unwrap_or(Value::Null),
                "machines": machines,
                "file": file,
            })
        })
        .collect();
    Ok(json!({"labs": labs, "folder": home.labs_dir().display().to_string()}))
}

/// MCP on stdin/stdout: one JSON-RPC message per line. Each request is answered on its own
/// thread (a tool call may wait for minutes), so answers can come out of order.
fn stdio(server: Arc<Server>) -> Result<()> {
    log("wtl mcp: serving MCP on stdin/stdout");
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let send = |out: &Arc<Mutex<std::io::Stdout>>, v: &Value| {
        let mut o = out.lock().unwrap_or_else(|e| e.into_inner());
        let _ = writeln!(o, "{}", v);
        let _ = o.flush();
    };
    let mut busy = Vec::new();
    let mut input = std::io::stdin().lock();
    let mut raw = Vec::new();
    loop {
        raw.clear();
        if input.read_until(b'\n', &mut raw)? == 0 {
            break;
        }
        if raw.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        // bytes, not a String: a line that is not UTF-8 is a parse error, not the end
        let msg: Value = match serde_json::from_slice(&raw) {
            Ok(v) => v,
            Err(e) => {
                send(&out, &rpc_error(&Value::Null, code::PARSE, &format!("Parse error: {}", e), None));
                continue;
            }
        };
        let (server, out) = (server.clone(), out.clone());
        busy.retain(|t: &std::thread::JoinHandle<()>| !t.is_finished());
        busy.push(std::thread::spawn(move || {
            let from = Origin { peer: "stdio", http: false, version_header: None, method_header: None, name_header: None };
            if let Some(b) = server.handle(msg, &from).body {
                send(&out, &b);
            }
        }));
    }
    // stdin closed: the client is gone. Answers being made get a moment to go out; the
    // jobs keep running to their end.
    let end = std::time::Instant::now() + Duration::from_secs(10);
    while busy.iter().any(|t| !t.is_finished()) && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> Server {
        let d = std::env::temp_dir().join(format!("wtl-mcp-unit-{}", std::process::id()));
        Server { tools: tools::all(), jobs: jobs::Jobs::new(&d, None).unwrap() }
    }

    fn http<'a>(v: Option<&'a str>, m: Option<&'a str>, n: Option<&'a str>) -> Origin<'a> {
        Origin { peer: "test", http: true, version_header: v, method_header: m, name_header: n }
    }

    #[test]
    fn legacy_initialize_negotiates() {
        let s = server();
        let from = http(None, None, None);
        let r = s.handle(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}), &from);
        let b = r.body.unwrap();
        assert_eq!(b["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(b["result"]["serverInfo"]["name"], "wtl");
        assert!(b["result"].get("resultType").is_none());
        // every state a job ends in, lost too, so an agent knows when to stop polling
        let ins = b["result"]["instructions"].as_str().unwrap_or("");
        assert!(["done", "failed", "cancelled", "lost"].iter().all(|w| ins.contains(w)), "{}", ins);
        // an unknown version: our newest legacy one
        let b = s
            .handle(json!({"jsonrpc": "2.0", "id": 2, "method": "initialize", "params": {"protocolVersion": "1999-01-01"}}), &from)
            .body
            .unwrap();
        assert_eq!(b["result"]["protocolVersion"], LEGACY[0]);
        // the notification that follows: 202, no body
        let r = s.handle(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}), &http(Some("2025-06-18"), None, None));
        assert_eq!(r.status, 202);
        assert!(r.body.is_none());
        // a bad version header: 400
        let r = s.handle(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}), &http(Some("1999-01-01"), None, None));
        assert_eq!(r.status, 400);
    }

    #[test]
    fn modern_requests() {
        let s = server();
        let meta = json!({META_VERSION: MODERN, "io.modelcontextprotocol/clientCapabilities": {}});
        let from = http(Some(MODERN), Some("tools/list"), None);
        let r = s.handle(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {"_meta": meta}}), &from);
        assert_eq!(r.status, 200);
        let b = r.body.unwrap();
        assert_eq!(b["result"]["resultType"], "complete");
        assert_eq!(b["result"]["cacheScope"], "public");
        assert_eq!(b["result"]["_meta"][META_SERVER]["name"], "wtl");
        assert!(b["result"]["tools"].as_array().unwrap().iter().any(|t| t["name"] == "exec"));
        // the method header must match
        let r = s.handle(
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {"_meta": meta}}),
            &http(Some(MODERN), Some("ping"), None),
        );
        assert_eq!(r.status, 400);
        assert_eq!(r.body.unwrap()["error"]["code"], code::HEADER_MISMATCH);
        // so must the name (base64 sentinel decoded)
        let call = json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"_meta": meta, "name": "list_jobs"}});
        let r = s.handle(call.clone(), &http(Some(MODERN), Some("tools/call"), Some("lab_files")));
        assert_eq!(r.body.unwrap()["error"]["code"], code::HEADER_MISMATCH);
        let r = s.handle(call, &http(Some(MODERN), Some("tools/call"), Some("=?base64?bGlzdF9qb2Jz?=")));
        let b = r.body.unwrap();
        assert_eq!(b["result"]["isError"], false, "{}", b);
        // an unknown version: -32022 with the supported list
        let r = s.handle(
            json!({"jsonrpc": "2.0", "id": 4, "method": "server/discover", "params": {"_meta": {META_VERSION: "2099-01-01"}}}),
            &http(Some("2099-01-01"), Some("server/discover"), None),
        );
        assert_eq!(r.status, 400);
        let b = r.body.unwrap();
        assert_eq!(b["error"]["code"], code::UNSUPPORTED_VERSION);
        assert_eq!(b["error"]["data"]["requested"], "2099-01-01");
        // an unknown method: 404
        let r = s.handle(
            json!({"jsonrpc": "2.0", "id": 5, "method": "nope", "params": {"_meta": meta}}),
            &http(Some(MODERN), Some("nope"), None),
        );
        assert_eq!(r.status, 404);
        // over stdio there are no headers to check
        let st = Origin { peer: "stdio", http: false, version_header: None, method_header: None, name_header: None };
        let b = s.handle(json!({"jsonrpc": "2.0", "id": 6, "method": "server/discover", "params": {"_meta": meta}}), &st).body.unwrap();
        assert_eq!(b["result"]["supportedVersions"][0], MODERN);
        assert_eq!(b["result"]["ttlMs"], 3_600_000);
    }

    #[test]
    fn tool_call_errors() {
        let s = server();
        let from = http(Some("2025-11-25"), None, None);
        let b = s.handle(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "nope"}}), &from).body.unwrap();
        assert_eq!(b["error"]["code"], code::INVALID_PARAMS);
        let b = s
            .handle(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "build_lab", "arguments": {}}}), &from)
            .body
            .unwrap();
        assert_eq!(b["result"]["isError"], true);
        assert!(b["result"]["content"][0]["text"].as_str().unwrap().contains("needs lab"));
        let b = s.handle(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "job_status", "arguments": {"job": "20200101-000000-9"}}}), &from).body.unwrap();
        assert!(b["result"]["content"][0]["text"].as_str().unwrap().starts_with("no job \"20200101-000000-9\""));
        // an id that would leave the records folder is no job
        let b = s.handle(json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "job_status", "arguments": {"job": "../../x"}}}), &from).body.unwrap();
        assert!(b["result"]["content"][0]["text"].as_str().unwrap().starts_with("no job \"../../x\""));
        // a batch of notifications only: 202
        assert_eq!(s.handle(json!([{"jsonrpc": "2.0", "method": "notifications/initialized"}]), &from).status, 202);
        // a null id is not an id
        assert_eq!(s.handle(json!({"jsonrpc": "2.0", "id": null, "method": "ping"}), &from).status, 400);
    }
}
