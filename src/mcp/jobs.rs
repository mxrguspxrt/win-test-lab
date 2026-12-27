//! Jobs: the `wtl` command a tool call runs, as a child process of the server. Each has a
//! record folder `<runs>/jobs/<id>/` (see [`crate::jobrec`]): `job.json`, and the files its
//! stdout and stderr go to (`stdout.txt` / `stderr.txt`), never pipes: a lab's QEMU and LAN
//! hub outlive the command, and a pipe they held would never end.

use crate::{jobrec, sys};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// At most this many jobs run at once (wtl's own locks keep them from clashing; this only
/// keeps a runaway client from starting thousands of processes).
pub const MAX_RUNNING: usize = 32;
/// Finished jobs are forgotten (their records stay) once there are more than this many.
const KEEP_FINISHED: usize = 500;
/// The job folders of an older wtl mcp (`<runs>/mcp/<stamp>-<pid>/`) are deleted this long
/// after it started.
const KEEP_FOLDERS: Duration = Duration::from_secs(14 * 24 * 3600);

pub struct Jobs {
    /// what runs a job: this program
    exe: PathBuf,
    /// `<runs>/jobs`: every job's record, this server's and the others'
    pub root: PathBuf,
    /// the home, for the records
    home: Option<String>,
    list: Mutex<Vec<Arc<Job>>>,
}

pub struct Job {
    /// its record folder's name
    pub id: String,
    pub tool: String,
    /// the command's arguments after `wtl`
    pub args: Vec<String>,
    pub started: chrono::DateTime<chrono::Local>,
    t0: Instant,
    /// the record folder
    pub dir: PathBuf,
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
    pub fn new(runs_dir: &Path, home: Option<&Path>) -> Result<Jobs> {
        let exe = std::env::current_exe().context("cannot find this program's path")?;
        prune_old(&runs_dir.join("mcp"));
        let root = jobrec::root(runs_dir);
        jobrec::prune(&root);
        let home = home.map(|h| h.display().to_string());
        Ok(Jobs { exe, root, home, list: Mutex::new(Vec::new()) })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Arc<Job>>> {
        self.list.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Start `wtl ARGS` as job of TOOL: its record first (so a child that dies at once still
    /// has one), then the child, which takes the record over (`WTL_JOB_DIR`).
    pub fn start(&self, tool: &str, args: Vec<String>) -> Result<Arc<Job>> {
        let mut list = self.lock();
        let running = list.iter().filter(|j| j.exit_code().is_none()).count();
        if running >= MAX_RUNNING {
            bail!("{} jobs are running, the most wtl mcp runs at once: wait for one to end (list_jobs)", running);
        }
        let (id, dir) = jobrec::new_dir(&self.root)?;
        let out = dir.join("stdout.txt");
        let log = dir.join("stderr.txt");
        let fo = std::fs::File::create(&out).with_context(|| format!("cannot create {}", out.display()))?;
        let fl = std::fs::File::create(&log).with_context(|| format!("cannot create {}", log.display()))?;
        let started = chrono::Local::now();
        let rec = jobrec::JobFile {
            format: 1,
            id: id.clone(),
            command: jobrec::command_line(&args),
            argv: args.clone(),
            cwd: std::env::current_dir().ok().map(|d| d.display().to_string()),
            home: self.home.clone(),
            source: "mcp".into(),
            tool: Some(tool.to_string()),
            started: jobrec::stamp(&started),
            state: "running".into(),
            stdout: Some(out.display().to_string()),
            stderr: Some(log.display().to_string()),
            ..Default::default()
        };
        jobrec::write(&dir, &rec)?;
        let mut cmd = Command::new(&self.exe);
        cmd.args(&args).stdin(Stdio::null()).stdout(fo).stderr(fl);
        cmd.env(jobrec::JOB_DIR, &dir).env(jobrec::JOB_TOOL, tool).env_remove(jobrec::JOB_PARENT).env_remove(jobrec::JOB_SOURCE);
        // its own process group: cancel reaches the programs it starts and waits for (a
        // build's `wtl build-image` installs), and a Ctrl-C to the server does not reach it
        sys::new_group(&mut cmd);
        let child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                // never ran: its record says so
                jobrec::finish_reaped(&dir, 127, false);
                return Err(e).with_context(|| format!("cannot run {}", self.exe.display()));
            }
        };
        let job = Arc::new(Job {
            id,
            tool: tool.to_string(),
            args,
            started,
            t0: Instant::now(),
            dir,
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

/// Delete the job folders an older wtl mcp made (`<runs>/mcp/YYYYmmdd-HHMMSS-PID`, no longer
/// made) more than [`KEEP_FOLDERS`] after it started, once that server no longer runs.
fn prune_old(root: &Path) {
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
    // the folder itself, once empty
    let _ = std::fs::remove_dir(root);
}

impl Job {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Wait for the child to end (polling, so `cancel` can still reach it), then record it:
    /// in memory, and in its record if the child could not (killed, crashed) or the server
    /// cancelled it.
    fn reap(&self) {
        loop {
            {
                let mut st = self.lock();
                let ended = match st.child.as_mut() {
                    // cancel saw it end
                    None => true,
                    Some(c) => match c.try_wait() {
                        Ok(Some(s)) => {
                            st.exit = Some(exit_code(s));
                            true
                        }
                        Ok(None) => false,
                        Err(_) => {
                            st.exit = Some(-1);
                            true
                        }
                    },
                };
                if ended {
                    st.child = None;
                    if st.took.is_none() {
                        st.took = Some(self.t0.elapsed());
                    }
                    let (exit, cancelled) = (st.exit.unwrap_or(-1), st.cancelled);
                    drop(st);
                    jobrec::finish_reaped(&self.dir, exit, cancelled);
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
        jobrec::command_line(&self.args)
    }

    /// The job as list_jobs and job_status show it: its state from memory (it may be newer
    /// than the record), the rest from its record. Once it ended, a cancel its record shows
    /// counts too (another server's cancel_job, or the job's own on a SIGTERM from there).
    pub fn view(&self) -> View {
        let s = self.snap();
        let rec = jobrec::load(&self.dir);
        let cancelled = s.cancelled || (s.exit.is_some() && rec.as_ref().is_some_and(|r| r.cancelled));
        View {
            id: self.id.clone(),
            tool: Some(self.tool.clone()),
            command: self.command(),
            state: jobrec::state_of(s.exit, cancelled).to_string(),
            exit: s.exit,
            seconds: Some(s.seconds),
            started: jobrec::stamp(&self.started),
            out: Some(self.out.clone()),
            log: Some(self.log.clone()),
            rec,
        }
    }
}

/// A job's state at one moment ([`Job::snap`]).
pub struct Snap {
    pub exit: Option<i32>,
    pub cancelled: bool,
    pub seconds: f64,
}

/// A job as the tools show it: one of this server's, or any job's record on disk (another
/// server's, an earlier one's, a command run in a terminal).
pub struct View {
    pub id: String,
    pub tool: Option<String>,
    pub command: String,
    /// running, done, failed, cancelled or lost
    pub state: String,
    pub exit: Option<i32>,
    pub seconds: Option<f64>,
    pub started: String,
    /// its stdout and stderr files (None: they went to the terminal it ran in)
    pub out: Option<PathBuf>,
    pub log: Option<PathBuf>,
    pub rec: Option<jobrec::JobFile>,
}

impl View {
    /// The job of the record in `dir`.
    pub fn of_record(dir: &Path, rec: jobrec::JobFile) -> View {
        let state = jobrec::seen_state(dir, &rec);
        // the files in its folder, whatever the record says
        let file = |has: bool, name: &str| if has { Some(dir.join(name)) } else { None };
        View {
            id: dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            tool: rec.tool.clone(),
            command: rec.command.clone(),
            exit: rec.exit_code,
            seconds: jobrec::seconds(&rec, &state),
            started: rec.started.clone(),
            out: file(rec.stdout.is_some(), "stdout.txt"),
            log: file(rec.stderr.is_some(), "stderr.txt"),
            state,
            rec: Some(rec),
        }
    }

    pub fn source(&self) -> &str {
        self.rec.as_ref().map(|r| r.source.as_str()).filter(|s| !s.is_empty()).unwrap_or("mcp")
    }

    /// The job without its output (list_jobs).
    pub fn summary(&self) -> Value {
        let r = self.rec.clone().unwrap_or_default();
        json!({
            "job": self.id,
            "tool": self.tool,
            "command": self.command,
            "source": self.source(),
            "state": self.state,
            "exit_code": self.exit,
            "started": self.started,
            "seconds": self.seconds,
            "lab": r.lab,
            "config": r.config,
            "image": r.image,
            "pid": r.pid,
            "parent": r.parent,
            "run_dir": r.run_dir,
        })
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
    fn prune_old_keeps_recent_and_foreign() {
        let d = std::env::temp_dir().join(format!("wtl-mcp-prune-{}", std::process::id()));
        let old = d.join("20200101-000000-123");
        let new = d.join(format!("{}-9", chrono::Local::now().format("%Y%m%d-%H%M%S")));
        let other = d.join("20200101-000000-notmine");
        // an old folder of a server that still runs (this test's own pid) stays
        let live = d.join(format!("20200101-000000-{}", std::process::id()));
        for p in [&old, &new, &other, &live] {
            std::fs::create_dir_all(p).unwrap();
        }
        prune_old(&d);
        assert!(!old.exists());
        assert!(new.exists());
        assert!(other.exists());
        assert!(live.exists());
        // emptied: the folder goes too
        for p in [&new, &other, &live] {
            std::fs::remove_dir(p).unwrap();
        }
        prune_old(&d);
        assert!(!d.exists());
    }
}
