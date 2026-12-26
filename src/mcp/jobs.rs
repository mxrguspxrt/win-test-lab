//! Jobs: the `wtl` command a tool call runs, as a child process of the server. Its stdout and
//! stderr go to files (`<runs>/mcp/<server>/<job>.out` / `.log`), never to pipes: a lab's
//! QEMU and LAN hub outlive the command, and a pipe they held would never end.

use crate::sys;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// At most this many jobs run at once (wtl's own locks keep them from clashing; this only
/// keeps a runaway client from starting thousands of processes).
pub const MAX_RUNNING: usize = 32;
/// Finished jobs are forgotten (their files stay) once there are more than this many.
const KEEP_FINISHED: usize = 500;
/// A server's job folders are deleted this long after it started.
const KEEP_FOLDERS: Duration = Duration::from_secs(14 * 24 * 3600);

pub struct Jobs {
    /// what runs a job: this program
    exe: PathBuf,
    /// `<runs>/mcp/<YYYYmmdd-HHMMSS>-<pid>/`: this server's job files
    pub dir: PathBuf,
    /// the job ids' suffix, so an id from an earlier server is not taken for a new job
    tag: String,
    next: AtomicU64,
    list: Mutex<Vec<Arc<Job>>>,
}

pub struct Job {
    pub id: String,
    pub tool: String,
    /// the command's arguments after `wtl`
    pub args: Vec<String>,
    pub started: chrono::DateTime<chrono::Local>,
    t0: Instant,
    pub out: PathBuf,
    pub log: PathBuf,
    pid: u32,
    state: Mutex<State>,
    done: Condvar,
}

struct State {
    child: Option<Child>,
    exit: Option<i32>,
    took: Option<Duration>,
    cancelled: bool,
}

impl Jobs {
    pub fn new(runs_dir: &Path) -> Result<Jobs> {
        let exe = std::env::current_exe().context("cannot find this program's path")?;
        let root = runs_dir.join("mcp");
        prune(&root);
        let pid = std::process::id();
        let dir = root.join(format!("{}-{}", chrono::Local::now().format("%Y%m%d-%H%M%S"), pid));
        std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
        // 4 letters from the pid and the clock: ids differ between servers
        let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
        let mut n = (u64::from(pid) << 32) ^ u64::from(nanos);
        let mut tag = String::new();
        for _ in 0..4 {
            tag.push((b'a' + (n % 26) as u8) as char);
            n /= 26;
        }
        Ok(Jobs { exe, dir, tag, next: AtomicU64::new(1), list: Mutex::new(Vec::new()) })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Arc<Job>>> {
        self.list.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Start `wtl ARGS` as job of TOOL.
    pub fn start(&self, tool: &str, args: Vec<String>) -> Result<Arc<Job>> {
        let mut list = self.lock();
        let running = list.iter().filter(|j| j.exit_code().is_none()).count();
        if running >= MAX_RUNNING {
            bail!("{} jobs are running, the most wtl mcp runs at once: wait for one to end (list_jobs)", running);
        }
        let n = self.next.fetch_add(1, Ordering::SeqCst);
        let id = format!("{}-{}", n, self.tag);
        // (again: another server's prune, or a person, may have removed it)
        std::fs::create_dir_all(&self.dir).with_context(|| format!("cannot create {}", self.dir.display()))?;
        let out = self.dir.join(format!("{}.out", n));
        let log = self.dir.join(format!("{}.log", n));
        let fo = std::fs::File::create(&out).with_context(|| format!("cannot create {}", out.display()))?;
        let fl = std::fs::File::create(&log).with_context(|| format!("cannot create {}", log.display()))?;
        let mut cmd = Command::new(&self.exe);
        cmd.args(&args).stdin(Stdio::null()).stdout(fo).stderr(fl);
        // its own process group: cancel reaches the programs it starts and waits for (a
        // build's `wtl build-image` installs), and a Ctrl-C to the server does not reach it
        sys::new_group(&mut cmd);
        let child = cmd.spawn().with_context(|| format!("cannot run {}", self.exe.display()))?;
        let job = Arc::new(Job {
            id,
            tool: tool.to_string(),
            args,
            started: chrono::Local::now(),
            t0: Instant::now(),
            out,
            log,
            pid: child.id(),
            state: Mutex::new(State { child: Some(child), exit: None, took: None, cancelled: false }),
            done: Condvar::new(),
        });
        let j = job.clone();
        std::thread::spawn(move || j.reap());
        list.push(job.clone());
        // forget the oldest finished jobs beyond KEEP_FINISHED
        let finished = list.iter().filter(|j| j.exit_code().is_some()).count();
        if finished > KEEP_FINISHED {
            let mut drop_n = finished - KEEP_FINISHED;
            list.retain(|j| {
                if drop_n > 0 && j.exit_code().is_some() {
                    drop_n -= 1;
                    false
                } else {
                    true
                }
            });
        }
        Ok(job)
    }

    pub fn get(&self, id: &str) -> Option<Arc<Job>> {
        self.lock().iter().find(|j| j.id == id).cloned()
    }

    pub fn all(&self) -> Vec<Arc<Job>> {
        self.lock().clone()
    }
}

/// Delete the job folders of servers that started more than [`KEEP_FOLDERS`] ago and no
/// longer run (only folders named like ours: `YYYYmmdd-HHMMSS-PID`).
fn prune(root: &Path) {
    let Ok(rd) = std::fs::read_dir(root) else { return };
    let now = chrono::Local::now().naive_local();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(stamp) = name.get(..15) else { continue };
        let pid_ok = name.len() > 16 && name.as_bytes()[15] == b'-' && name[16..].bytes().all(|b| b.is_ascii_digit());
        let Ok(t) = chrono::NaiveDateTime::parse_from_str(stamp, "%Y%m%d-%H%M%S") else { continue };
        // a server that runs that long keeps its folder (its pid may be another program's by
        // now: then the folder stays until that one ends, which is harmless)
        let running = pid_ok && name[16..].parse::<u32>().is_ok_and(sys::pid_alive);
        if pid_ok && !running && e.path().is_dir() && (now - t).to_std().is_ok_and(|age| age > KEEP_FOLDERS) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

impl Job {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Wait for the child to end (polling, so `cancel` can still reach it), then record it.
    fn reap(&self) {
        loop {
            {
                let mut st = self.lock();
                let Some(c) = st.child.as_mut() else { return };
                let ended = match c.try_wait() {
                    Ok(Some(s)) => Some(exit_code(s)),
                    Ok(None) => None,
                    Err(_) => Some(-1),
                };
                if let Some(code) = ended {
                    st.child = None;
                    st.exit = Some(code);
                    st.took = Some(self.t0.elapsed());
                    self.done.notify_all();
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn exit_code(&self) -> Option<i32> {
        self.lock().exit
    }

    /// The job's state at one moment (one lock), so an answer cannot contradict itself.
    pub fn snap(&self) -> Snap {
        let st = self.lock();
        let d = st.took.unwrap_or_else(|| self.t0.elapsed());
        Snap { exit: st.exit, cancelled: st.cancelled, seconds: (d.as_secs_f64() * 10.0).round() / 10.0 }
    }

    /// Wait up to `d` for the job to end; true if it has.
    pub fn wait(&self, d: Duration) -> bool {
        let st = self.lock();
        let (st, _) = self.done.wait_timeout_while(st, d, |s| s.exit.is_none()).unwrap_or_else(|e| e.into_inner());
        st.exit.is_some()
    }

    /// Stop a running job and what it started in its group, as a terminal Ctrl-C would
    /// (SIGTERM; Windows: CTRL_BREAK), with `force` at once (SIGKILL; Windows: the wtl process
    /// itself). False if it had already ended or nothing could be signalled.
    pub fn cancel(&self, force: bool) -> bool {
        let mut st = self.lock();
        if st.exit.is_some() {
            return false;
        }
        // ended, not yet seen by the reaper: record it instead of calling it cancelled
        if let Some(c) = st.child.as_mut() {
            if let Ok(Some(s)) = c.try_wait() {
                st.child = None;
                st.exit = Some(exit_code(s));
                st.took = Some(self.t0.elapsed());
                self.done.notify_all();
                return false;
            }
        }
        // the child is not reaped, so its pid (= its group) is still ours
        let sent = if force { sys::kill_group(self.pid) } else { sys::interrupt_group(self.pid) };
        if sent {
            st.cancelled = true;
        }
        sent
    }

    /// `wtl ARGS` as one line, for the log and the answers.
    pub fn command(&self) -> String {
        let mut s = String::from("wtl");
        for a in &self.args {
            s.push(' ');
            s.push_str(&crate::qemu::shell_quote(a));
        }
        s
    }

    /// The job without its output (list_jobs), as of `s`.
    pub fn summary(&self, s: &Snap) -> Value {
        json!({
            "job": self.id,
            "tool": self.tool,
            "command": self.command(),
            "state": s.state_word(),
            "exit_code": s.exit,
            "started": self.started.to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
            "seconds": s.seconds,
        })
    }
}

/// A job's state at one moment ([`Job::snap`]).
pub struct Snap {
    pub exit: Option<i32>,
    pub cancelled: bool,
    pub seconds: f64,
}

impl Snap {
    /// running, done (exit 0), failed, or cancelled
    pub fn state_word(&self) -> &'static str {
        match (self.exit, self.cancelled) {
            (None, _) => "running",
            (Some(_), true) => "cancelled",
            (Some(0), false) => "done",
            (Some(_), false) => "failed",
        }
    }
}

fn exit_code(s: std::process::ExitStatus) -> i32 {
    if let Some(c) = s.code() {
        return c;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = s.signal() {
            return 128 + sig;
        }
    }
    -1
}

/// The end of a file: at most `max_bytes` and `max_lines` lines, cut at a line start; with a
/// first line saying how much came before, and where it is.
pub fn tail(p: &Path, max_bytes: u64, max_lines: usize) -> String {
    let Ok(mut f) = std::fs::File::open(p) else { return String::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let from = len.saturating_sub(max_bytes);
    // one byte more before the window: is its first line whole (that byte a newline)?
    let at = from.saturating_sub(1);
    if f.seek(SeekFrom::Start(at)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    let _ = f.take(max_bytes + (from - at)).read_to_end(&mut buf);
    let starts_line = from == 0 || buf.first() == Some(&b'\n');
    if from > 0 && !buf.is_empty() {
        buf.remove(0);
    }
    let mut cut = from > 0;
    if !starts_line {
        // drop the cut first line, unless it is all there is (one long line): then keep its end
        if let Some(i) = buf.iter().position(|&b| b == b'\n') {
            if i + 1 < buf.len() {
                buf.drain(..=i);
            }
        }
    }
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() > max_lines {
        cut = true;
        text = lines[lines.len() - max_lines..].join("\n");
        text.push('\n');
    }
    if cut {
        let shown = text.len() as u64;
        format!("[... {} earlier bytes in {}]\n{}", len.saturating_sub(shown), p.display(), text)
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_cuts_at_lines() {
        let d = std::env::temp_dir().join(format!("wtl-mcp-tail-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("t.log");
        std::fs::write(&p, "one\ntwo\nthree\nfour\n").unwrap();
        assert_eq!(tail(&p, 1000, 100), "one\ntwo\nthree\nfour\n");
        let t = tail(&p, 1000, 2);
        assert!(t.starts_with("[... "), "{}", t);
        assert!(t.ends_with("\nthree\nfour\n"), "{}", t);
        // 8 bytes from the end: "ee\nfour\n" -> the cut first line is dropped
        let t = tail(&p, 8, 100);
        assert!(t.ends_with("]\nfour\n"), "{}", t);
        assert_eq!(tail(&d.join("none"), 10, 10), "");
        // a window that starts at a line start keeps that line ("four\n" is the last 5 bytes)
        let t = tail(&p, 5, 100);
        assert!(t.ends_with("]\nfour\n"), "{}", t);
        let t = tail(&p, 11, 100);
        assert!(t.ends_with("]\nthree\nfour\n"), "{}", t);
        // one long line: its end, not nothing
        std::fs::write(&p, "x".repeat(100)).unwrap();
        let t = tail(&p, 10, 100);
        assert!(t.ends_with(&"x".repeat(10)), "{}", t);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn prune_keeps_recent_and_foreign() {
        let d = std::env::temp_dir().join(format!("wtl-mcp-prune-{}", std::process::id()));
        let old = d.join("20200101-000000-123");
        let new = d.join(format!("{}-9", chrono::Local::now().format("%Y%m%d-%H%M%S")));
        let other = d.join("20200101-000000-notmine");
        // an old folder of a server that still runs (this test's own pid) stays
        let live = d.join(format!("20200101-000000-{}", std::process::id()));
        for p in [&old, &new, &other, &live] {
            std::fs::create_dir_all(p).unwrap();
        }
        prune(&d);
        assert!(!old.exists());
        assert!(new.exists());
        assert!(other.exists());
        assert!(live.exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
