//! `wtl exec`: run one command on a machine of a lab that is up, and get its output and exit
//! code back.
//!
//! The host has no write channel into a booted guest except its discs, so a run or `wtl up`
//! gives every machine one more CD drive, the **exec drive** (label `WTLEXEC`, last of its
//! CD-ROMs), holding a disc whose `WTLEXEC.JSON` has no request. `wtl exec` refreshes the
//! machine's mounted drives from their host folders (a new ISO, put in its drive with QMP
//! `blockdev-change-medium`, only when the folder changed), then writes the request on a new
//! exec disc and puts that in the exec drive. guest/lab.ps1, which waits for requests once its
//! steps are done (`LAB_EXEC_READY`), runs the command like a step and reports `LAB_EXEC_START`,
//! its output as `OUTPUT stream=x<id>out|x<id>err` while it runs, and `LAB_EXEC_DONE`. Ctrl-C
//! puts a cancel request in the drive. See SPEC.md, "wtl exec".
//!
//! `<state>/<machine>.exec.json` ([`ExecState`]) says which disc is in the exec drive and in
//! each mounted drive, and the host folder behind each.

use super::{Exit, MultiLab, Vm};
use crate::lab::{read_trim, write_file};
use crate::logx::{err, log, ok, warn};
use crate::outputs::{self, Event};
use crate::qemu::Arch;
use crate::{envs, mkiso, pyjson, sys, util};
use anyhow::{anyhow, bail, Context, Result};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// What `wtl exec` runs: the program (a path in the guest, or a command on its PATH), its
/// arguments, as whom, and for how long.
pub struct ExecReq {
    /// "system", "logon" or a lab user (None: logon, the machine's logged-on user)
    pub as_: Option<String>,
    pub program: String,
    /// its arguments: one command line, given to the program as it is (as a step's `args`)
    pub args: String,
    /// seconds the command may run before it is stopped
    pub timeout: i64,
    /// refresh the mounted drives from their host folders first
    pub refresh: bool,
}

/// The exit code `wtl exec` gives when the command ran past its timeout (as GNU `timeout`).
pub const EXIT_TIMEOUT: i32 = 124;
/// ... when `wtl exec` itself failed (the lab is not up, a bad option, no answer).
pub const EXIT_ERROR: i32 = 125;
/// ... when the command could not be started (not found, not a program).
pub const EXIT_LAUNCH: i32 = 127;
/// ... when it was stopped with Ctrl-C.
pub const EXIT_CANCELLED: i32 = 130;

/// `<machine>.exec.json` in the lab's state folder.
#[derive(Serialize, Deserialize, Default)]
struct ExecState {
    /// the disc in the exec drive (a file name in the state folder)
    drive: String,
    mounts: Vec<ExecMount>,
}

#[derive(Serialize, Deserialize)]
struct ExecMount {
    letter: String,
    /// the host folder (absolute)
    host: String,
    /// the disc in its drive (a file name in the state folder)
    iso: String,
    /// [`fingerprint`] of the host folder when that disc was made
    stamp: String,
}

/// `WTLEXEC.JSON` on an exec disc: one command (guest/lab.ps1, Invoke-LabExec).
#[derive(Serialize)]
struct Request<'a> {
    id: &'a str,
    path: &'a str,
    args: &'a str,
    /// "logon" | "system" | "user"
    as_: &'a str,
    user: &'a str,
    password: &'a str,
    timeout: i64,
    /// drive letters to assign again (their discs were just changed)
    letters: Vec<&'a str>,
    env: IndexMap<String, String>,
}

/// The state file of machine `vm`, in the lab's state folder.
pub(super) fn state_file(vm: &str) -> String {
    format!("{}.exec.json", vm)
}

/// A host folder's fingerprint: every file's path, size and modification time, hashed
/// (FNV-1a). A changed, added or removed file changes it.
fn fingerprint(dir: &Path) -> String {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(md) = std::fs::metadata(&p) else { continue };
            let rel = p.strip_prefix(base).unwrap_or(&p).to_string_lossy().into_owned();
            if md.is_dir() {
                out.push(format!("{}/", rel));
                walk(base, &p, out);
            } else {
                let mtime =
                    md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0);
                out.push(format!("{}\0{}\0{}", rel, md.len(), mtime));
            }
        }
    }
    let mut items = Vec::new();
    walk(dir, dir, &mut items);
    items.sort();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in items.join("\n").bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{:016x}", h)
}

/// The last part of a path, `/` or `\` separated (QEMU reports the path it was given).
fn file_name(p: &str) -> &str {
    p.rsplit(['/', '\\']).next().unwrap_or(p)
}

/// One argument on a Windows command line (the rules of CommandLineToArgvW).
pub fn win_quote(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"']) {
        return a.to_string();
    }
    let mut out = String::from("\"");
    let mut bs = 0;
    for c in a.chars() {
        match c {
            '\\' => bs += 1,
            '"' => {
                out.push_str(&"\\".repeat(bs * 2 + 1));
                out.push('"');
                bs = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(bs));
                out.push(c);
                bs = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(bs * 2));
    out.push('"');
    out
}

/// A program given as `X:/dir/a.exe` in the guest's own form, `X:\dir\a.exe`; anything else
/// (a command on the guest's PATH) as it is.
fn guest_path(p: &str) -> String {
    let b = p.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\') {
        p.replace('/', "\\")
    } else {
        p.to_string()
    }
}

/// The exit code of `wtl exec` for the guest's `exit=` value.
fn exit_status(exit: &str) -> i32 {
    match exit {
        "timeout" => EXIT_TIMEOUT,
        "cancelled" => EXIT_CANCELLED,
        "launchfail" => EXIT_LAUNCH,
        n => match n.parse::<i64>() {
            // Windows passes the whole 32-bit code on; elsewhere only 0-255 survive, so any
            // other failure is 1 (never 0)
            Ok(c) if cfg!(windows) => c as i32,
            Ok(c) if (0..=255).contains(&c) => c as i32,
            Ok(_) => 1,
            Err(_) => EXIT_ERROR,
        },
    }
}

/// Reads a growing serial log from an offset, one event at a time.
struct Tail {
    path: PathBuf,
    off: u64,
    part: Vec<u8>,
}

impl Tail {
    /// From the log's current end.
    fn at_end(path: &Path) -> Tail {
        let off = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        Tail { path: path.to_path_buf(), off, part: Vec::new() }
    }

    /// The events written since the last call (complete lines only).
    fn events(&mut self) -> Vec<Event> {
        let mut new = Vec::new();
        if let Ok(mut f) = std::fs::File::open(&self.path) {
            if f.seek(SeekFrom::Start(self.off)).is_ok() {
                let _ = f.read_to_end(&mut new);
            }
        }
        self.off += new.len() as u64;
        self.part.extend_from_slice(&new);
        let mut out = Vec::new();
        while let Some(i) = self.part.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.part.drain(..=i).collect();
            if let Some(e) = outputs::parse_event(&String::from_utf8_lossy(&line)) {
                out.push(e);
            }
        }
        out
    }
}

/// `runs/exec/<id>/` of one `wtl exec`: its output as it arrives, and `result.json` (written
/// when dropped: `status` "error" when the command's end was never seen).
struct ExecRecord {
    dir: PathBuf,
    out: Option<std::fs::File>,
    err: Option<std::fs::File>,
    result: Value,
}

impl ExecRecord {
    fn new(dir: PathBuf, id: &str, machine: &str, who: &str, program: &str, args: &str) -> ExecRecord {
        let _ = std::fs::create_dir_all(&dir);
        crate::jobrec::set_run_dir(&dir);
        let open = |n: &str| std::fs::File::create(dir.join(n)).ok();
        ExecRecord {
            out: open("stdout.txt"),
            err: open("stderr.txt"),
            result: json!({
                "id": id,
                "machine": machine,
                "as": who,
                "program": program,
                "args": args,
                "started_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                "status": "error",
                "exit": Value::Null,
                "exit_code": Value::Null,
                "wtl_exit": EXIT_ERROR,
                "secs": Value::Null,
            }),
            dir,
        }
    }

    /// The command ended: the guest's `exit=` (a number, "timeout", "launchfail", ...), the exit
    /// code `wtl exec` gives, and how long it ran.
    fn finish(&mut self, exit: &str, code: i32, secs: Option<f64>) {
        let real = exit.parse::<i64>().ok();
        self.result["status"] = Value::from(match (exit, real) {
            (_, Some(0)) => "ok",
            (_, Some(_)) => "failed",
            ("timeout", _) => "timeout",
            ("cancelled", _) => "cancelled",
            ("launchfail", _) => "launchfail",
            _ => "error",
        });
        self.result["exit"] = Value::from(exit);
        self.result["exit_code"] = real.map(Value::from).unwrap_or(Value::Null);
        self.result["wtl_exit"] = Value::from(code);
        self.result["secs"] = secs.map(Value::from).unwrap_or(Value::Null);
    }
}

impl Drop for ExecRecord {
    fn drop(&mut self) {
        self.out = None;
        self.err = None;
        if let Ok(j) = serde_json::to_string_pretty(&self.result) {
            let _ = write_file(&self.dir.join("result.json"), format!("{}\n", j));
        }
    }
}

/// `<machine>.exec.lock`: one `wtl exec` at a time per machine (the exec drive holds one
/// request). Removed when dropped.
struct Lock(PathBuf);

impl Lock {
    fn take(path: PathBuf, vm: &str) -> Result<Lock> {
        if let Some(pid) = read_trim(&path).and_then(|s| s.trim().parse::<u32>().ok()) {
            if pid != std::process::id() && sys::pid_alive(pid) {
                bail!("another wtl exec is running on {} (pid {}); wait for it, or stop it", vm, pid);
            }
        }
        write_file(&path, format!("{}\n", std::process::id()))?;
        Ok(Lock(path))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl MultiLab {
    /// Is there room for the exec drive on `vm`, which then has `cds` CD-ROMs? The 2003 and
    /// 2008 R2 guest scripts take no exec requests, so those machines get none.
    pub(super) fn exec_drive_fits(&self, vm: &Vm, cds: usize) -> bool {
        if vm.os.is_vhd() {
            return false;
        }
        // x64: legacy IDE has 4 slots (i440fx), q35's AHCI 6; arm64 CD-ROMs are USB
        let max = match vm.arch() {
            Arch::Arm64 => usize::MAX,
            Arch::X64 if vm.os.firmware == "uefi" => 6,
            Arch::X64 => 4,
        };
        if cds > max {
            warn(&format!(
                "{}: no CD-ROM slot left for the exec drive ({} mounted drives): wtl exec will not work on it",
                vm.name,
                cds - 2
            ));
            return false;
        }
        true
    }

    /// An exec disc for `vm`: `WTLEXEC.JSON` = `req`, in `<vm>.exec-<tag>.iso`.
    fn exec_disc(&self, vm: &str, tag: &str, req: &impl Serialize) -> Result<PathBuf> {
        let stage = self.st(&format!("exec-{}-{}", vm, tag));
        let _ = std::fs::remove_dir_all(&stage);
        std::fs::create_dir_all(&stage).with_context(|| format!("cannot create {}", stage.display()))?;
        write_file(&stage.join("WTLEXEC.JSON"), pyjson::dumps(req))?;
        let iso = self.st(&format!("{}.exec-{}.iso", vm, tag));
        let made = mkiso::make_iso(&stage, &iso, "WTLEXEC").with_context(|| format!("mkiso exec disc for {}", vm));
        let _ = std::fs::remove_dir_all(&stage);
        made?;
        Ok(iso)
    }

    /// At boot: the exec drive's first disc (no request) and the machine's exec state (its
    /// mounted drives, made by make_mount_isos just before). Returns the disc.
    pub(super) fn exec_boot(&self, vm: &Vm) -> Result<PathBuf> {
        let iso = self.exec_disc(&vm.name, "0", &json!({ "id": "" }))?;
        let mounts = vm
            .mounts
            .iter()
            .map(|(letter, host)| ExecMount {
                letter: letter.clone(),
                host: host.clone(),
                iso: format!("mount-{}-{}.iso", vm.name, letter),
                stamp: fingerprint(Path::new(host)),
            })
            .collect();
        let state = ExecState { drive: file_name(&iso.to_string_lossy()).to_string(), mounts };
        self.save_exec_state(&vm.name, &state)?;
        Ok(iso)
    }

    fn save_exec_state(&self, vm: &str, s: &ExecState) -> Result<()> {
        write_file(&self.st(&state_file(vm)), format!("{}\n", serde_json::to_string_pretty(s)?))
    }

    /// Put the disc `new` into the drive of `vm` that holds `current` (a file name in the state
    /// folder), with QMP; then delete `current`.
    fn change_disc(&self, vm: &str, current: &str, new: &Path) -> Result<()> {
        let mut q = self.qmp(vm).ok_or_else(|| anyhow!("cannot reach {}'s QEMU monitor", vm))?;
        let blocks = q.cmd("query-block", None)?;
        let dev = blocks
            .as_array()
            .and_then(|a| a.iter().find(|b| b["inserted"]["file"].as_str().is_some_and(|f| file_name(f).eq_ignore_ascii_case(current))))
            .cloned()
            .ok_or_else(|| anyhow!("{}: no drive holds {} (was it restarted by hand?)", vm, current))?;
        let mut args = json!({ "filename": new.to_string_lossy(), "format": "raw" });
        match dev["device"].as_str().filter(|d| !d.is_empty()) {
            Some(d) => args["device"] = Value::from(d),
            None => args["id"] = dev["qdev"].clone(),
        }
        if q.cmd("blockdev-change-medium", Some(args.clone())).is_err() {
            // the guest may have locked the tray: open it anyway
            args["force"] = Value::from(true);
            q.cmd("blockdev-change-medium", Some(args)).with_context(|| format!("{}: changing the disc {}", vm, current))?;
        }
        let _ = std::fs::remove_file(self.st(current));
        Ok(())
    }

    /// Wait until `vm` takes exec requests: a LAB_EXEC_READY after its last logon. A machine
    /// still running a run's steps sends it when they are done.
    fn wait_exec_ready(&self, vm: &str, serial: &Path) -> Result<()> {
        let mut ready = false;
        // the lab script's failure since the last logon: the machine still takes commands
        // right after it (lab.ps1 stays for a look), or it never will (an older guest)
        let mut failed: Option<String> = None;
        if let Ok(data) = std::fs::read(serial) {
            for line in data.split(|&b| b == b'\n') {
                match outputs::parse_event(&String::from_utf8_lossy(line)) {
                    Some(e) if e.name == "AGENT_START" => (ready, failed) = (false, None),
                    Some(e) if e.name == "LAB_EXEC_READY" => ready = true,
                    Some(e) if e.name == "LAB_FAIL" => failed = Some(e.text),
                    _ => {}
                }
            }
        }
        if ready {
            return Ok(());
        }
        let grace = Duration::from_secs(60 * self.slow(vm) as u64);
        let mut fail_by = failed.as_ref().map(|_| Instant::now() + grace);
        if failed.is_none() {
            log(&format!("waiting for {} to take commands (it is still starting or running its steps)", vm));
        }
        let mut tail = Tail::at_end(serial);
        let until = Instant::now() + Duration::from_secs(1800 * self.slow(vm) as u64);
        while Instant::now() < until {
            for e in tail.events() {
                match e.name.as_str() {
                    "LAB_EXEC_READY" => return Ok(()),
                    "AGENT_START" => (failed, fail_by) = (None, None),
                    "LAB_FAIL" => {
                        failed = Some(e.text.clone());
                        fail_by = Some(Instant::now() + grace);
                    }
                    _ => {}
                }
            }
            if let (Some(t), Some(msg)) = (fail_by, &failed) {
                if Instant::now() >= t {
                    bail!("{}: the lab script failed and the machine takes no commands: {}", vm, msg);
                }
            }
            if sys::interrupted() {
                crate::jobrec::mark_cancelled();
                return Err(Exit(EXIT_CANCELLED).into());
            }
            if self.vm_pid(vm).is_none() {
                bail!("{} is not running any more", vm);
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        bail!("{} did not get ready for commands within {} minutes", vm, 30 * self.slow(vm))
    }

    /// Refresh `vm`'s mounted drives whose host folder changed; returns their letters.
    fn refresh_mounts(&self, vm: &str, state: &mut ExecState, tag: &str) -> Result<Vec<String>> {
        let mut done = Vec::new();
        for m in &mut state.mounts {
            let src = PathBuf::from(&m.host);
            if !src.is_dir() {
                bail!("mount source is not a directory any more: {} (drive {}: on {})", m.host, m.letter, vm);
            }
            let stamp = fingerprint(&src);
            if stamp == m.stamp {
                continue;
            }
            let iso = self.st(&format!("mount-{}-{}.{}.iso", vm, m.letter, tag));
            mkiso::make_iso(&src, &iso, &format!("WTL{}", m.letter)).with_context(|| format!("mkiso drive {}: for {}", m.letter, vm))?;
            self.change_disc(vm, &m.iso, &iso)?;
            m.iso = file_name(&iso.to_string_lossy()).to_string();
            m.stamp = stamp;
            log(&format!("  {} mount {}: <- {} (refreshed, {})", vm, m.letter, m.host, util::human_size(util::disk_usage(&src))));
            done.push(m.letter.clone());
        }
        Ok(done)
    }
}

impl MultiLab {
    /// The machine `wtl exec` acts on: the one named, else the lab's only one.
    fn exec_machine(&self) -> Result<String> {
        if let Some(m) = &self.only {
            let v = self.vms.iter().find(|v| v.name.eq_ignore_ascii_case(m)).ok_or_else(|| anyhow!("no machine {}", m))?;
            return Ok(v.name.clone());
        }
        match self.vms.as_slice() {
            [v] => Ok(v.name.clone()),
            vs => bail!(
                "{} has {} machines: name one with --on ({})",
                self.name,
                vs.len(),
                vs.iter().map(|v| v.name.as_str()).collect::<Vec<_>>().join(" ")
            ),
        }
    }

    /// Who runs the command on `vm`: ("logon"|"system"|"user", user, password), as for a step.
    fn exec_identity(&self, vm: &Vm, as_: Option<&str>) -> Result<(String, String, String)> {
        Ok(match as_ {
            None | Some("logon") => ("logon".into(), String::new(), String::new()),
            Some("system") => ("system".into(), String::new(), String::new()),
            Some(u) => {
                let user = self.lab.users.iter().find(|x| x.name.eq_ignore_ascii_case(u)).ok_or_else(|| {
                    let names: Vec<&str> = self.lab.users.iter().map(|x| x.name.as_str()).collect();
                    anyhow!("--as {}: not a lab user (system, logon{}{})", u, if names.is_empty() { "" } else { ", " }, names.join(", "))
                })?;
                if vm.logon.as_deref().is_some_and(|l| l.eq_ignore_ascii_case(&user.name)) {
                    ("logon".into(), String::new(), String::new())
                } else {
                    ("user".into(), user.name.clone(), user.password.clone())
                }
            }
        })
    }

    /// `wtl exec`: see the module docs. The command's output and exit code are also kept in
    /// `runs/exec/<id>/` (stdout.txt, stderr.txt, result.json).
    pub(super) fn exec(&mut self, x: &ExecReq) -> Result<i32> {
        let name = self.exec_machine()?;
        let vm = self.vm(&name);
        if vm.os.is_vhd() {
            bail!("{}: wtl exec needs Windows Server 2012 R2 or newer ({} has no exec drive)", name, vm.os.display);
        }
        if x.timeout <= 0 {
            bail!("--timeout must be more than 0");
        }
        if let crate::labdef::RunKind::Bad(why) = crate::labdef::run_kind(&x.program) {
            bail!("program {:?} {}", x.program, why);
        }
        let (as_, user, password) = self.exec_identity(vm, x.as_.as_deref())?;
        if !self.machine_running(&name) {
            bail!("{} is not running (wtl start --lab {} starts it)", name, self.arg);
        }
        let sf = self.st(&state_file(&name));
        let mut state: ExecState = match std::fs::read_to_string(&sf) {
            Ok(t) => serde_json::from_str(&t).with_context(|| format!("bad {}", sf.display()))?,
            Err(_) => bail!(
                "{} has no exec drive: it was started by an older wtl, or had no CD-ROM slot left (wtl stop --lab {}, then wtl start --lab {})",
                name,
                self.arg,
                self.arg
            ),
        };
        let _lock = Lock::take(self.st(&format!("{}.exec.lock", name)), &name)?;
        sys::install_interrupt_handler();
        let serial = self.st(&format!("{}.serial.log", name));
        self.wait_exec_ready(&name, &serial)?;

        let id = envs::random_hex(8);
        let mut letters = if x.refresh { self.refresh_mounts(&name, &mut state, &id)? } else { Vec::new() };
        self.save_exec_state(&name, &state)?;
        // the drives' letters are set again on every exec: a cheap no-op when they are in place
        for m in &state.mounts {
            if !letters.contains(&m.letter) {
                letters.push(m.letter.clone());
            }
        }
        let path = guest_path(&x.program);
        let args = x.args.clone();
        let mut env = self.run_vars.iter().map(|v| (v.name.clone(), v.value.clone())).collect::<IndexMap<_, _>>();
        env.extend(self.instance_env(vm));
        env.shift_remove("WTL_RUN_ID");
        let req = Request {
            id: &id,
            path: &path,
            args: &args,
            as_: &as_,
            user: &user,
            password: &password,
            timeout: x.timeout,
            letters: letters.iter().map(String::as_str).collect(),
            env,
        };
        let who = if as_ == "user" { user.clone() } else { as_.clone() };
        let shown = if args.is_empty() { path.clone() } else { format!("{} {}", path, args) };

        let mut rec = ExecRecord::new(self.exec_results_dir(&id), &id, &name, &who, &path, &args);
        let mut tail = Tail::at_end(&serial);
        let disc = self.exec_disc(&name, &id, &req)?;
        self.change_disc(&name, &state.drive, &disc)?;
        state.drive = file_name(&disc.to_string_lossy()).to_string();
        self.save_exec_state(&name, &state)?;
        log(&format!("[{} {}] {}", name, who, shown));

        let slow = self.slow(&name) as u64;
        let (sout, serr) = (format!("x{}out", id), format!("x{}err", id));
        let mut started: Option<Instant> = None;
        let sent = Instant::now();
        let mut cancel_at: Option<Instant> = None;
        let (mut stdout, mut stderr) = (std::io::stdout(), std::io::stderr());
        loop {
            for e in tail.events() {
                if e.get("id").is_some_and(|i| i != id) {
                    continue;
                }
                match e.name.as_str() {
                    "LAB_EXEC_START" => started = Some(Instant::now()),
                    "OUTPUT" => {
                        let (to, keep): (&mut dyn Write, &mut Option<std::fs::File>) = match e.get("stream") {
                            Some(s) if s == sout => (&mut stdout, &mut rec.out),
                            Some(s) if s == serr => (&mut stderr, &mut rec.err),
                            _ => continue,
                        };
                        if let Some(b) = outputs::decode_chunk(&e.text) {
                            let _ = to.write_all(&b);
                            let _ = to.flush();
                            if let Some(f) = keep.as_mut() {
                                let _ = f.write_all(&b);
                            }
                        }
                    }
                    "OUTPUT_END"
                        if e.get("truncated") == Some("1") && [&sout, &serr].iter().any(|s| e.get("stream") == Some(s.as_str())) =>
                    {
                        warn(&format!(
                            "{}: output cut at {} of {} bytes",
                            e.get("stream").unwrap_or(""),
                            e.get("sent").unwrap_or("?"),
                            e.get("bytes").unwrap_or("?")
                        ))
                    }
                    "LAB_EXEC_DONE" if e.get("id") == Some(id.as_str()) => {
                        let exit = e.get("exit").unwrap_or("").to_string();
                        let secs = e.get("secs").unwrap_or("?");
                        let code = exit_status(&exit);
                        if exit == "cancelled" {
                            // lab.ps1 stopped it on our Ctrl-C (a program's own 130 is no cancel)
                            crate::jobrec::mark_cancelled();
                        }
                        let what = match exit.as_str() {
                            "timeout" => format!("still running after {} s: stopped", x.timeout),
                            "launchfail" => format!("could not start it: {}", e.text),
                            "cancelled" => "stopped (Ctrl-C)".to_string(),
                            n => {
                                let named = n.parse::<i64>().ok().and_then(|c| outputs::ntstatus_name(c as u32));
                                format!("exit {}{}", n, named.map(|s| format!(" = {}", s)).unwrap_or_default())
                            }
                        };
                        let line = format!("[{} {}] {} -> {} ({} s)", name, who, shown, what, secs);
                        if code == 0 {
                            ok(&line);
                        } else {
                            err(&line);
                        }
                        rec.finish(&exit, code, secs.parse().ok());
                        drop(rec);
                        self.prune_exec_results();
                        return Ok(code);
                    }
                    "AGENT_START" | "LAB_FAIL" if e.get("id").is_none() => {
                        bail!("{} restarted or failed while running the command ({})", name, e.name)
                    }
                    _ => {}
                }
            }
            if self.vm_pid(&name).is_none() {
                bail!("{} stopped while running the command", name);
            }
            // Ctrl-C: a cancel request in the exec drive; lab.ps1 stops the command
            if sys::interrupted() && cancel_at.is_none() {
                cancel_at = Some(Instant::now());
                warn("Ctrl-C: stopping the command (Ctrl-C again leaves it running)");
                let cid = format!("{}c", id);
                let disc = self.exec_disc(&name, &cid, &json!({ "id": cid, "cancel": id }))?;
                self.change_disc(&name, &state.drive, &disc)?;
                state.drive = file_name(&disc.to_string_lossy()).to_string();
                self.save_exec_state(&name, &state)?;
                crate::sys::reset_interrupted();
            }
            if let Some(t) = cancel_at {
                if sys::interrupted() || t.elapsed() > Duration::from_secs(30 * slow) {
                    warn(&format!("{}: left the command running in the guest", name));
                    crate::jobrec::mark_cancelled();
                    rec.finish("cancelled", EXIT_CANCELLED, None);
                    return Ok(EXIT_CANCELLED);
                }
            }
            match started {
                None if sent.elapsed() > Duration::from_secs(120 * slow) => {
                    // never taken: an empty request back in the drive, so it is not run later
                    let disc = self.exec_disc(&name, &format!("{}n", id), &json!({ "id": "" }))?;
                    self.change_disc(&name, &state.drive, &disc)?;
                    state.drive = file_name(&disc.to_string_lossy()).to_string();
                    self.save_exec_state(&name, &state)?;
                    bail!("{} did not take the command within {} s", name, 120 * slow);
                }
                Some(t) if t.elapsed() > Duration::from_secs(x.timeout as u64 + 300 * slow) => {
                    bail!("{} did not report the end of the command", name)
                }
                _ => {}
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(win_quote("plain"), "plain");
        assert_eq!(win_quote(""), "\"\"");
        assert_eq!(win_quote("a b"), "\"a b\"");
        assert_eq!(win_quote(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(win_quote(r"C:\dir with space\"), r#""C:\dir with space\\""#);
        assert_eq!(guest_path("X:/sub/a.exe"), r"X:\sub\a.exe");
        assert_eq!(guest_path("ipconfig"), "ipconfig");
        assert_eq!(file_name(r"C:\state\CL1.exec-0.iso"), "CL1.exec-0.iso");
        assert_eq!(file_name("/state/mount-CL1-X.iso"), "mount-CL1-X.iso");
    }

    #[test]
    fn exit_codes() {
        assert_eq!(exit_status("0"), 0);
        assert_eq!(exit_status("3"), 3);
        assert_eq!(exit_status("timeout"), EXIT_TIMEOUT);
        assert_eq!(exit_status("launchfail"), EXIT_LAUNCH);
        assert_eq!(exit_status("cancelled"), EXIT_CANCELLED);
        assert_ne!(exit_status("-1073741515"), 0);
        assert_ne!(exit_status("256"), 0);
    }

    #[test]
    fn fingerprints_see_changes() {
        let d = std::env::temp_dir().join(format!("wtl-fp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("a.txt"), "one").unwrap();
        let a = fingerprint(&d);
        assert_eq!(a, fingerprint(&d));
        std::fs::write(d.join("sub/b.txt"), "new file").unwrap();
        let b = fingerprint(&d);
        assert_ne!(a, b);
        std::fs::write(d.join("a.txt"), "changed").unwrap();
        assert_ne!(b, fingerprint(&d));
        let _ = std::fs::remove_dir_all(&d);
    }
}
