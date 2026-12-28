//! Job records: `<runs>/jobs/<id>/job.json` for every `wtl` command that changes something
//! (build, start, test, exec, ...) and for every command `wtl mcp` runs, so another process
//! (`wtl mcp`'s list_jobs and job_status, a GUI) can list and follow them.
//!
//! The process that runs the command holds an exclusive OS lock on `<id>/job.lock` for its
//! whole life. A record that says `running` while its lock is free belongs to a process that
//! ended without writing its end (killed, crashed, the host went down): a reader reports it
//! as `lost`. A lock cannot outlive its process and has no pid-reuse problem. The lock file
//! stays empty: on Windows a locked range cannot be read by another process. A reader probes
//! the lock by holding it shared for a moment, so a writer that wants it exclusive tries again
//! for a while before it gives up.
//!
//! `job.json` has one writer at a time and is always replaced whole (a temporary file, then a
//! rename): the command while it holds the lock, then whoever holds the lock exclusively (the
//! `wtl mcp` that started it once it saw the process end, or the one that killed it). A reader
//! should read it in one short call: on Windows an open handle without delete sharing holds
//! the rename up (the writer tries again for half a second).
//!
//! Recording never changes what a command prints or the code it exits with: every error here
//! is swallowed, with one warning at most.

use anyhow::{bail, Context, Result};
use chrono::{DateTime, FixedOffset, Local, SecondsFormat};
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The record folder a command started by `wtl mcp` writes into (set by the server).
pub const JOB_DIR: &str = "WTL_JOB_DIR";
/// The MCP tool that started it.
pub const JOB_TOOL: &str = "WTL_JOB_TOOL";
/// The job of the `wtl` that started this one (a build's `wtl build-image`).
pub const JOB_PARENT: &str = "WTL_JOB_PARENT";
/// That job's source (terminal or mcp): a child job has the same.
pub const JOB_SOURCE: &str = "WTL_JOB_SOURCE";

/// Records are deleted this long after their job ended.
const KEEP: Duration = Duration::from_secs(14 * 24 * 3600);
/// At most this many records are kept (the oldest go first).
const KEEP_MAX: usize = 1000;
/// `begin` prunes at most this often (the mtime of `<root>/.pruned`).
const PRUNE_EVERY: Duration = Duration::from_secs(3600);
/// A job `wtl mcp` has just started has no lock until its process takes it: it is not lost
/// in that time.
const START_GRACE_S: i64 = 60;
/// How long a writer tries to take a record's lock while a reader probes it (a probe holds
/// it shared for a moment), or the OS has not yet let a dead process's lock go.
const LOCK_RETRY: Duration = Duration::from_secs(2);
const LOCK_PAUSE: Duration = Duration::from_millis(25);

/// Set where wtl gives up on a Ctrl-C / SIGTERM ([`mark_cancelled`]).
static CANCELLED: AtomicBool = AtomicBool::new(false);

/// This process stops its command because of a Ctrl-C / SIGTERM: its record says cancelled,
/// whatever its exit code. (An exit code of 130 alone is no cancel: `wtl exec` passes the
/// guest program's own code on.)
pub fn mark_cancelled() {
    CANCELLED.store(true, Ordering::SeqCst);
}

/// `job.json`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct JobFile {
    pub format: u32,
    pub id: String,
    /// the arguments after `wtl`, as given
    pub argv: Vec<String>,
    /// `wtl ARGV`, quoted for a shell
    pub command: String,
    pub cwd: Option<String>,
    pub home: Option<String>,
    /// terminal or mcp
    pub source: String,
    /// the MCP tool (source mcp)
    pub tool: Option<String>,
    /// the job of the `wtl` that started this one
    pub parent: Option<String>,
    pub pid: Option<u32>,
    /// `--lab`, `--config` and the image, as given
    pub lab: Option<String>,
    pub config: Option<String>,
    pub image: Option<String>,
    pub started: String,
    /// running, done, failed or cancelled (a reader may see a running one as lost)
    pub state: String,
    pub ended: Option<String>,
    pub seconds: Option<f64>,
    pub exit_code: Option<i32>,
    pub cancelled: bool,
    /// the files its stdout and stderr went to (source mcp; a terminal job has none)
    pub stdout: Option<String>,
    pub stderr: Option<String>,
    /// the test's or exec's result folder (`runs/test/<id>/`, `runs/exec/<id>/`)
    pub run_dir: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub panicked: bool,
}

/// When a command is recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    /// always (it changes something)
    Always,
    /// only when `wtl mcp` started it (list, status, doctor, ...)
    Mcp,
    /// never (`wtl mcp` itself, `wtl tool ...`: the LAN hub runs as long as its lab)
    Never,
}

/// What `begin` needs to know about the command.
#[derive(Clone, Debug)]
pub struct What {
    pub when: When,
    pub lab: Option<String>,
    pub config: Option<String>,
    pub image: Option<String>,
}

/// `<runs>/jobs`
pub fn root(runs_dir: &Path) -> PathBuf {
    runs_dir.join("jobs")
}

/// A record folder's name: it starts with a digit, then letters, digits and `-` (never `.`
/// or a separator, so a job id from a client cannot leave the folder).
pub fn is_id(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_digit) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A new, empty record folder `<root>/<YYYYmmdd-HHMMSS>-<pid>` (`-2`, `-3`, ... for another
/// one in the same second): its id and path.
pub fn new_dir(root: &Path) -> Result<(String, PathBuf)> {
    let base = format!("{}-{}", Local::now().format("%Y%m%d-%H%M%S"), std::process::id());
    std::fs::create_dir_all(root).with_context(|| format!("cannot create {}", root.display()))?;
    for n in 1.. {
        let id = if n == 1 { base.clone() } else { format!("{}-{}", base, n) };
        let p = root.join(&id);
        match std::fs::create_dir(&p) {
            Ok(()) => return Ok((id, p)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("cannot create {}", p.display())),
        }
    }
    unreachable!()
}

/// A time as the records write it: `2026-12-27T13:13:22+02:00`.
pub fn stamp(t: &DateTime<Local>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, false)
}

fn parse_time(s: &str) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(s).ok()
}

/// `wtl ARGS` as one line: an argument of several (a script) has spaces for its line breaks, and
/// is whole in the record's `argv`.
pub fn command_line(args: &[String]) -> String {
    let mut s = String::from("wtl");
    for a in args {
        let a: String = a.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        s.push(' ');
        s.push_str(&crate::qemu::shell_quote(&a));
    }
    s
}

/// The state of an ended job: cancelled, done (exit 0) or failed.
pub fn state_of(exit: Option<i32>, cancelled: bool) -> &'static str {
    match (exit, cancelled) {
        (None, _) => "running",
        (Some(_), true) => "cancelled",
        (Some(0), false) => "done",
        (Some(_), false) => "failed",
    }
}

pub fn write(dir: &Path, f: &JobFile) -> Result<()> {
    let text = serde_json::to_string_pretty(f)?;
    crate::envs::write_atomic(&dir.join("job.json"), format!("{}\n", text).as_bytes())
}

/// The record in `dir` (None: none, or not readable).
pub fn load(dir: &Path) -> Option<JobFile> {
    let text = std::fs::read(dir.join("job.json")).ok()?;
    serde_json::from_slice(&text).ok()
}

fn open_lock(dir: &Path, create: bool) -> std::io::Result<File> {
    OpenOptions::new().read(true).write(true).create(create).truncate(false).open(dir.join("job.lock"))
}

/// What a probe of a record's lock found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockState {
    /// a process holds it: its job runs
    Held,
    /// nobody holds it, or there is no lock file
    Free,
    /// it cannot be opened or probed (no access, a file system without locks)
    Unknown,
}

/// Probe the record's lock with a shared lock for a moment, on a read-only handle (a lock
/// needs no write access: a root-owned record can still be probed).
pub fn lock_state(dir: &Path) -> LockState {
    let f = match File::open(dir.join("job.lock")) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return LockState::Free,
        Err(_) => return LockState::Unknown,
    };
    match f.try_lock_shared() {
        Ok(()) => {
            let _ = f.unlock();
            LockState::Free
        }
        Err(TryLockError::WouldBlock) => LockState::Held,
        Err(TryLockError::Error(_)) => LockState::Unknown,
    }
}

/// Whether a process is known to hold the record's lock (its job runs).
pub fn lock_held(dir: &Path) -> bool {
    lock_state(dir) == LockState::Held
}

/// The record's lock, exclusive, if no process holds it (dropping the file releases it).
pub fn try_lock(dir: &Path) -> Option<File> {
    lock_within(dir, Duration::ZERO)
}

/// [`try_lock`], tried again for up to `total` while it is held: by a reader's probe, which
/// lets it go at once, or by a process that has just died.
fn lock_within(dir: &Path, total: Duration) -> Option<File> {
    let f = open_lock(dir, true).ok()?;
    let end = Instant::now() + total;
    loop {
        match f.try_lock() {
            Ok(()) => return Some(f),
            Err(TryLockError::WouldBlock) if Instant::now() < end => std::thread::sleep(LOCK_PAUSE),
            Err(_) => return None,
        }
    }
}

/// The state a reader reports: the record's, or `lost` for one that says running while no
/// process is known to hold its lock: free, or it cannot be probed ([`LockState::Unknown`]:
/// such a record is never deleted, and cancel_job refuses to signal its pid).
pub fn seen_state(dir: &Path, f: &JobFile) -> String {
    if f.state != "running" || lock_held(dir) {
        return f.state.clone();
    }
    // started by wtl mcp a moment ago, its process not yet there
    if f.pid.is_none() && parse_time(&f.started).is_some_and(|t| (Local::now().fixed_offset() - t).num_seconds() < START_GRACE_S) {
        return f.state.clone();
    }
    "lost".into()
}

/// How long the job ran (so far, while it runs; None for a lost one without an end).
pub fn seconds(f: &JobFile, state: &str) -> Option<f64> {
    if f.seconds.is_some() {
        return f.seconds;
    }
    let start = parse_time(&f.started)?;
    let end = match &f.ended {
        Some(e) => parse_time(e)?,
        None if state == "running" => Local::now().fixed_offset(),
        None => return None,
    };
    Some(round1((end - start).num_milliseconds().max(0) as f64 / 1000.0))
}

fn round1(s: f64) -> f64 {
    (s * 10.0).round() / 10.0
}

/// Every record under `root` (unreadable ones left out), in no order.
pub fn scan(root: &Path) -> Vec<(PathBuf, JobFile)> {
    let Ok(rd) = std::fs::read_dir(root) else { return Vec::new() };
    rd.flatten().filter(|e| is_id(&e.file_name().to_string_lossy())).filter_map(|e| load(&e.path()).map(|f| (e.path(), f))).collect()
}

/// The record of the command this process runs (for [`set_run_dir`]).
static ACTIVE: Mutex<Option<(PathBuf, JobFile)>> = Mutex::new(None);

fn active() -> std::sync::MutexGuard<'static, Option<(PathBuf, JobFile)>> {
    ACTIVE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The command's result folder (a test's `runs/test/<id>/`, an exec's `runs/exec/<id>/`),
/// into its record. Nothing when nothing is recorded.
pub fn set_run_dir(p: &Path) {
    if let Some((dir, f)) = active().as_mut() {
        f.run_dir = Some(crate::util::abspath(p).display().to_string());
        let _ = write(dir, f);
    }
}

/// The record of the command this process runs: held until [`Record::finish`]; dropped
/// without it (a panic unwinding), it says failed.
pub struct Record {
    lock: Option<File>,
    started: DateTime<Local>,
}

/// Start the record of this process's command, before it runs. Reads and clears the
/// `WTL_JOB_*` variables (so the programs it starts do not take its record over) and sets
/// `WTL_JOB_PARENT` and `WTL_JOB_SOURCE` to its id and source for the `wtl` it starts. Call
/// it while the process has one thread. None: not recorded, or the record could not be made.
pub fn begin(what: What) -> Option<Record> {
    let take = |k: &str| {
        let v = std::env::var_os(k).filter(|v| !v.is_empty()).map(|v| v.to_string_lossy().into_owned());
        std::env::remove_var(k);
        v
    };
    // only a folder wtl mcp makes, `<runs>/jobs/<id>`: never write into (or prune next to)
    // anything else
    let job_dir = take(JOB_DIR).map(PathBuf::from).filter(|d| is_job_dir(d));
    let tool = take(JOB_TOOL);
    let parent = take(JOB_PARENT);
    let source = take(JOB_SOURCE).filter(|s| s == "mcp").unwrap_or_else(|| "terminal".into());
    let r = match (job_dir, what.when) {
        (_, When::Never) => return None,
        (Some(d), _) => start(Ok(d), &what, tool, parent),
        (None, When::Always) => match crate::home::Home::resolve() {
            Ok(home) => start(Err((home, source)), &what, None, parent),
            // the command says so itself
            Err(_) => return None,
        },
        (None, When::Mcp) => return None,
    };
    match r {
        Ok(r) => Some(r),
        Err(e) => {
            if what.when == When::Always {
                crate::logx::warn(&format!("no job record for this command: {:#}", e));
            }
            None
        }
    }
}

/// Whether `d` looks like a record folder: `<something>/jobs/<id>`.
fn is_job_dir(d: &Path) -> bool {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    is_id(&name(d)) && d.parent().is_some_and(|p| name(p) == "jobs")
}

/// `to`: the folder `wtl mcp` made for it, or the home to make one in (and the source).
fn start(
    to: std::result::Result<PathBuf, (crate::home::Home, String)>,
    what: &What,
    tool: Option<String>,
    parent: Option<String>,
) -> Result<Record> {
    let argv: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    let cwd = std::env::current_dir().ok().map(|d| d.display().to_string());
    let started = Local::now();
    let (dir, mut f) = match to {
        // wtl mcp made the folder and its first record: keep its id, tool, start and files
        Ok(dir) => {
            let id = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let f = load(&dir).unwrap_or_else(|| JobFile { id, source: "mcp".into(), started: stamp(&started), ..Default::default() });
            (dir, f)
        }
        Err((home, source)) => {
            let (id, dir) = new_dir(&root(&home.runs_dir))?;
            let f = JobFile { id, source, home: Some(home.dir.display().to_string()), started: stamp(&started), ..Default::default() };
            (dir, f)
        }
    };
    let lock = open_lock(&dir, true).with_context(|| format!("cannot open {}", dir.join("job.lock").display()))?;
    // a reader's probe holds it shared for a moment: try again for a while
    let end = Instant::now() + LOCK_RETRY;
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) if Instant::now() < end => std::thread::sleep(LOCK_PAUSE),
            Err(TryLockError::WouldBlock) => bail!("{} is held by another process", dir.join("job.lock").display()),
            Err(TryLockError::Error(e)) => return Err(e).with_context(|| format!("cannot lock {}", dir.join("job.lock").display())),
        }
    }
    f.format = 1;
    f.command = command_line(&argv);
    f.argv = argv;
    f.cwd = cwd;
    f.tool = f.tool.take().or(tool);
    f.parent = f.parent.take().or(parent);
    f.pid = Some(std::process::id());
    f.lab = what.lab.clone();
    f.config = what.config.clone();
    f.image = what.image.clone();
    f.state = "running".into();
    write(&dir, &f)?;
    let started = parse_time(&f.started).map(|t| t.with_timezone(&Local)).unwrap_or(started);
    std::env::set_var(JOB_PARENT, &f.id);
    std::env::set_var(JOB_SOURCE, &f.source);
    *active() = Some((dir.clone(), f));
    if let Some(r) = dir.parent() {
        prune_if_due(r);
    }
    Ok(Record { lock: Some(lock), started })
}

impl Record {
    /// The command ended with `code`: write its end, then let the lock go. It is cancelled
    /// when wtl gave up on a Ctrl-C / SIGTERM ([`mark_cancelled`], or the flag still set),
    /// not for an exit code.
    pub fn finish(mut self, code: i32) {
        let cancelled = CANCELLED.load(Ordering::SeqCst) || crate::sys::interrupted();
        self.end(Some(code), cancelled, false);
    }

    fn end(&mut self, code: Option<i32>, cancelled: bool, panicked: bool) {
        let Some(lock) = self.lock.take() else { return };
        if let Some((dir, f)) = active().take() {
            let now = Local::now();
            let mut f = f;
            f.state = if panicked { "failed".into() } else { state_of(code, cancelled).into() };
            f.exit_code = code;
            f.cancelled = cancelled;
            f.panicked = panicked;
            f.ended = Some(stamp(&now));
            f.seconds = Some(round1((now - self.started).num_milliseconds().max(0) as f64 / 1000.0));
            let _ = write(&dir, &f);
        }
        let _ = lock.unlock();
    }
}

impl Drop for Record {
    fn drop(&mut self) {
        // only reached without finish: a panic unwinding out of the command
        self.end(None, false, true);
    }
}

/// The server's part once the process of a job it started has ended (`exit`, and whether the
/// server cancelled it): a record still running (the process was killed or crashed), without
/// an exit code (a panic) or not marked cancelled gets the real end. Under the exclusive
/// lock, so only one writer does it; tried for a while if it is held. False: the lock could
/// not be had.
pub fn finish_reaped(dir: &Path, exit: i32, cancelled: bool) -> bool {
    write_end(dir, exit, cancelled, |f| f.state == "running" || f.exit_code.is_none() || (cancelled && !f.cancelled))
}

/// The end of a job another process ran, which this one killed (`exit`: what the signal gives,
/// 137 for SIGKILL, 143 for SIGTERM, 1 on Windows) and which is gone: a record still running
/// (it could not write its end) says cancelled. So does one that another server's reaper
/// ended with that exit code, not knowing of the cancel. One the job wrote itself is kept.
pub fn finish_signalled(dir: &Path, exit: i32) -> bool {
    write_end(dir, exit, true, |f| f.state == "running" || (f.exit_code == Some(exit) && !f.cancelled))
}

fn write_end(dir: &Path, exit: i32, cancelled: bool, due: impl Fn(&JobFile) -> bool) -> bool {
    let Some(lock) = lock_within(dir, LOCK_RETRY) else { return false };
    if let Some(mut f) = load(dir) {
        if due(&f) {
            let now = Local::now();
            f.exit_code = Some(exit);
            f.cancelled |= cancelled;
            if !f.panicked {
                f.state = state_of(Some(exit), f.cancelled).into();
            }
            if f.ended.is_none() {
                f.ended = Some(stamp(&now));
                f.seconds = parse_time(&f.started).map(|t| round1((now.fixed_offset() - t).num_milliseconds().max(0) as f64 / 1000.0));
            }
            let _ = write(dir, &f);
        }
    }
    let _ = lock.unlock();
    true
}

/// [`prune`], unless it ran in the last hour (any process: `<root>/.pruned`).
pub fn prune_if_due(root: &Path) {
    let stamp = root.join(".pruned");
    let recent =
        std::fs::metadata(&stamp).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age < PRUNE_EVERY);
    if recent {
        return;
    }
    if std::fs::write(&stamp, b"").is_ok() {
        prune(root);
    }
}

/// Delete the records whose job ended (or was lost) more than 14 days ago, then the oldest
/// beyond 1000. A record whose lock is held is never deleted.
pub fn prune(root: &Path) {
    let Ok(rd) = std::fs::read_dir(root) else { return };
    let now = Local::now().fixed_offset();
    let mut kept: Vec<(i64, String, PathBuf)> = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let dir = e.path();
        // held, or not known to be free
        if !is_id(&name) || !dir.is_dir() || lock_state(&dir) != LockState::Free {
            continue;
        }
        // its end, else its start; a folder without a readable record: its mtime
        let (end, start) = match load(&dir) {
            Some(f) => {
                if seen_state(&dir, &f) == "running" {
                    continue;
                }
                let start = parse_time(&f.started);
                (f.ended.as_deref().and_then(parse_time).or(start), start)
            }
            None => {
                let t = std::fs::metadata(&dir).and_then(|m| m.modified()).ok().map(|t| DateTime::<Local>::from(t).fixed_offset());
                (t, t)
            }
        };
        let Some(end) = end else { continue };
        if (now - end).to_std().is_ok_and(|age| age > KEEP) {
            let _ = std::fs::remove_dir_all(&dir);
        } else {
            kept.push((start.unwrap_or(end).timestamp(), name, dir));
        }
    }
    if kept.len() > KEEP_MAX {
        kept.sort();
        for (_, _, dir) in &kept[..kept.len() - KEEP_MAX] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wtl-jobrec-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn rec(root: &Path, id: &str, state: &str, started: &str, ended: Option<&str>) -> PathBuf {
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let f = JobFile {
            format: 1,
            id: id.into(),
            source: "terminal".into(),
            pid: Some(1),
            started: started.into(),
            state: state.into(),
            ended: ended.map(str::to_string),
            ..Default::default()
        };
        write(&dir, &f).unwrap();
        dir
    }

    #[test]
    fn ids_and_folders() {
        assert!(is_id("20261227-131322-4711"));
        assert!(is_id("20261227-131322-4711-2"));
        for bad in ["", "..", "../x", "a1", "1/2", "1\\2", "1.json"] {
            assert!(!is_id(bad), "{}", bad);
        }
        let root = tmp("ids");
        let (a, pa) = new_dir(&root).unwrap();
        let (b, pb) = new_dir(&root).unwrap();
        assert!(is_id(&a) && is_id(&b) && a != b, "{} {}", a, b);
        assert!(a.ends_with(&format!("-{}", std::process::id())));
        assert!(pa.is_dir() && pb.is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn states_and_locks() {
        assert_eq!(state_of(None, false), "running");
        assert_eq!(state_of(Some(0), false), "done");
        assert_eq!(state_of(Some(2), false), "failed");
        assert_eq!(state_of(Some(0), true), "cancelled");
        let root = tmp("locks");
        let dir = rec(&root, "20261227-131322-1", "running", &stamp(&Local::now()), None);
        // running with nobody holding its lock: lost
        assert!(!lock_held(&dir));
        let f = load(&dir).unwrap();
        assert_eq!(seen_state(&dir, &f), "lost");
        // a lock is per open file: this process holding it is seen as another would be
        let l = try_lock(&dir).unwrap();
        assert!(lock_held(&dir));
        assert_eq!(seen_state(&dir, &f), "running");
        assert!(try_lock(&dir).is_none());
        drop(l);
        assert_eq!(seen_state(&dir, &f), "lost");
        // just made by wtl mcp, its process not there yet
        let g = JobFile { pid: None, ..f.clone() };
        assert_eq!(seen_state(&dir, &g), "running");
        let g = JobFile { pid: None, started: "2020-01-01T00:00:00+00:00".into(), ..f };
        assert_eq!(seen_state(&dir, &g), "lost");
        assert_eq!(std::fs::metadata(dir.join("job.lock")).unwrap().len(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reaped_job_gets_its_end() {
        let root = tmp("reap");
        let dir = rec(&root, "20261227-131322-2", "running", "2026-12-27T13:13:22+02:00", None);
        finish_reaped(&dir, 137, true);
        let f = load(&dir).unwrap();
        assert_eq!((f.state.as_str(), f.exit_code, f.cancelled), ("cancelled", Some(137), true));
        assert!(f.ended.is_some() && f.seconds.is_some());
        // one that wrote its own end is left as it is
        let dir = rec(&root, "20261227-131322-3", "done", "2026-12-27T13:13:22+02:00", Some("2026-12-27T13:13:30+02:00"));
        let mut f = load(&dir).unwrap();
        f.exit_code = Some(0);
        write(&dir, &f).unwrap();
        finish_reaped(&dir, 0, false);
        assert_eq!(load(&dir).unwrap(), f);
        assert_eq!(seconds(&f, "done"), Some(8.0));
        // not while another holds the lock (it tries for LOCK_RETRY)
        let dir = rec(&root, "20261227-131322-4", "running", "2026-12-27T13:13:22+02:00", None);
        let l = try_lock(&dir).unwrap();
        assert!(!finish_reaped(&dir, 1, false));
        assert_eq!(load(&dir).unwrap().state, "running");
        drop(l);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cancel_comes_from_the_flag_not_the_code() {
        // the only test that uses ACTIVE and CANCELLED
        let root = tmp("flag");
        let end = |id: &str, code: i32| {
            let dir = rec(&root, id, "running", &stamp(&Local::now()), None);
            *active() = Some((dir.clone(), load(&dir).unwrap()));
            Record { lock: try_lock(&dir), started: Local::now() }.finish(code);
            load(&dir).unwrap()
        };
        // a guest program's own 130 (wtl exec passes it on): no cancel
        let f = end("20261227-131322-11", 130);
        assert_eq!((f.state.as_str(), f.exit_code, f.cancelled), ("failed", Some(130), false));
        mark_cancelled();
        let f = end("20261227-131322-12", 130);
        assert_eq!((f.state.as_str(), f.cancelled), ("cancelled", true));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn writers_wait_for_a_probe() {
        let root = tmp("retry");
        let dir = rec(&root, "20261227-131322-5", "running", "2026-12-27T13:13:22+02:00", None);
        // a reader holds the lock shared for a moment: the writer gets it once it is let go
        let probe = File::open(dir.join("job.lock")).or_else(|_| open_lock(&dir, true)).unwrap();
        probe.try_lock_shared().unwrap();
        assert!(try_lock(&dir).is_none());
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(probe);
        });
        let t0 = Instant::now();
        assert!(finish_reaped(&dir, 1, false));
        assert!(t0.elapsed() >= Duration::from_millis(150) && t0.elapsed() < LOCK_RETRY);
        t.join().unwrap();
        let f = load(&dir).unwrap();
        assert_eq!((f.state.as_str(), f.exit_code), ("failed", Some(1)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_kill_ends_only_what_it_killed() {
        let root = tmp("signalled");
        let t = "2026-12-27T13:13:22+02:00";
        // still running: it could not write its end
        let dir = rec(&root, "20261227-131322-6", "running", t, None);
        assert!(finish_signalled(&dir, 137));
        let f = load(&dir).unwrap();
        assert_eq!((f.state.as_str(), f.exit_code, f.cancelled), ("cancelled", Some(137), true));
        // another server's reaper saw the signal's exit code, not the cancel
        let dir = rec(&root, "20261227-131322-7", "failed", t, Some(t));
        let mut f = load(&dir).unwrap();
        f.exit_code = Some(137);
        write(&dir, &f).unwrap();
        finish_signalled(&dir, 137);
        let f = load(&dir).unwrap();
        assert_eq!((f.state.as_str(), f.cancelled, f.ended.as_deref()), ("cancelled", true, Some(t)));
        // it wrote its own end before the signal came: kept
        let dir = rec(&root, "20261227-131322-8", "done", t, Some(t));
        let mut f = load(&dir).unwrap();
        f.exit_code = Some(0);
        write(&dir, &f).unwrap();
        finish_signalled(&dir, 143);
        assert_eq!(load(&dir).unwrap(), f);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn a_lock_that_cannot_be_probed() {
        let root = tmp("unknown");
        let old = "2020-01-01T00:00:00+00:00";
        let dir = rec(&root, "20200101-000000-9", "running", old, None);
        assert_eq!(lock_state(&dir), LockState::Free);
        // a job.lock that cannot be opened (a symlink to itself: ELOOP, even for root)
        std::os::unix::fs::symlink("job.lock", dir.join("job.lock")).unwrap();
        assert_eq!(lock_state(&dir), LockState::Unknown);
        assert!(!lock_held(&dir));
        // not running for a reader, but never deleted for it
        assert_eq!(seen_state(&dir, &load(&dir).unwrap()), "lost");
        prune(&root);
        assert!(dir.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn lock_probe_needs_no_write_access() {
        let root = tmp("readonly");
        let dir = rec(&root, "20261227-131322-10", "running", &stamp(&Local::now()), None);
        let l = try_lock(&dir).unwrap();
        let mut perm = std::fs::metadata(dir.join("job.lock")).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(dir.join("job.lock"), perm.clone()).unwrap();
        assert_eq!(lock_state(&dir), LockState::Held);
        drop(l);
        assert_eq!(lock_state(&dir), LockState::Free);
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        let _ = std::fs::set_permissions(dir.join("job.lock"), perm);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn job_dir_must_look_like_one() {
        assert!(is_job_dir(Path::new("/home/u/runs/jobs/20261227-131322-4711")));
        assert!(!is_job_dir(Path::new("/home/u/work/20261227-131322-4711")));
        assert!(!is_job_dir(Path::new("/home/u/runs/jobs/x")));
        assert!(!is_job_dir(Path::new("/home/u/runs/jobs")));
        assert!(!is_job_dir(Path::new("20261227-131322-4711")));
    }

    #[test]
    fn prune_keeps_recent_running_and_locked() {
        let root = tmp("prune");
        let now = stamp(&Local::now());
        let old = "2020-01-01T00:00:00+00:00";
        let old_done = rec(&root, "20200101-000000-1", "done", old, Some(old));
        let old_lost = rec(&root, "20200101-000000-2", "running", old, None);
        let old_held = rec(&root, "20200101-000000-3", "running", old, None);
        let recent = rec(&root, "20261227-000000-4", "failed", &now, Some(&now));
        // ended recently, started long ago: kept
        let long = rec(&root, "20200101-000000-5", "done", old, Some(&now));
        let other = root.join("notours");
        std::fs::create_dir_all(&other).unwrap();
        let l = try_lock(&old_held).unwrap();
        prune(&root);
        assert!(!old_done.exists());
        assert!(!old_lost.exists());
        assert!(old_held.exists());
        assert!(recent.exists() && long.exists() && other.exists());
        drop(l);
        // the throttle: a fresh stamp, nothing happens
        std::fs::write(root.join(".pruned"), b"").unwrap();
        prune_if_due(&root);
        assert!(old_held.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prune_caps_the_count() {
        let root = tmp("cap");
        let now = Local::now();
        for i in 0..KEEP_MAX + 3 {
            let t = stamp(&(now - chrono::Duration::seconds((KEEP_MAX + 3 - i) as i64)));
            rec(&root, &format!("20261227-000000-{}", i), "done", &t, Some(&t));
        }
        prune(&root);
        let left = scan(&root);
        assert_eq!(left.len(), KEEP_MAX);
        // the oldest three went
        for i in 0..3 {
            assert!(!root.join(format!("20261227-000000-{}", i)).exists());
        }
        assert!(root.join("20261227-000000-3").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn format_round_trips() {
        let f = JobFile {
            format: 1,
            id: "20261227-131322-4711".into(),
            argv: vec!["build".into(), "--lab".into(), "office x".into()],
            command: command_line(&["build".into(), "--lab".into(), "office x".into()]),
            source: "terminal".into(),
            state: "running".into(),
            ..Default::default()
        };
        assert_eq!(f.command, "wtl build --lab office\\ x");
        let v = serde_json::to_value(&f).unwrap();
        for k in [
            "format",
            "id",
            "argv",
            "command",
            "cwd",
            "home",
            "source",
            "tool",
            "parent",
            "pid",
            "lab",
            "config",
            "image",
            "started",
            "state",
            "ended",
            "seconds",
            "exit_code",
            "cancelled",
            "stdout",
            "stderr",
            "run_dir",
        ] {
            assert!(v.get(k).is_some(), "{} missing in {}", k, v);
        }
        assert!(v.get("panicked").is_none());
        assert_eq!(serde_json::from_value::<JobFile>(v).unwrap(), f);
        // fields it does not know (a newer wtl) are no reason to skip a record
        let g: JobFile = serde_json::from_str(r#"{"format":2,"id":"1","state":"done","new":true}"#).unwrap();
        assert_eq!(g.state, "done");
    }
}
