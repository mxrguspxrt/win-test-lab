//! End-to-end test of `wtl` without KVM or Windows.
//!
//! This one binary plays three parts:
//!   * the test driver (no args / cargo's args): builds a throwaway win-test-lab tree in a
//!     temp dir and runs `wtl ...` against it, checking exit codes, messages and files;
//!   * a fake `qemu-system-x86_64` (argv has `-machine`): serves QMP (unix socket or TCP)
//!     and simulates guest/lab.ps1 by reading the control disc's LAB/lab.json and the mount
//!     discs, writing the WTL serial events a real guest sends;
//!   * a fake `qemu-img` (argv starts with `create`, `commit` or `rebase`). Its disks have a
//!     real qcow2 header (so `wtl::layers` reads their backing file) followed by content lines
//!     `key=value`: the fake QEMU adds `boot.N=...` at each boot and `exec.ID=...` at each
//!     exec to the disk it runs on, and `commit` merges an overlay's lines into its backing
//!     file. [`disk_content`] is a machine's disk as the guest would see it (the whole chain).
//!
//! Scripts on a mounted folder steer the fake guest: a file containing FAKE_EXIT=N exits N,
//! FAKE_LAB_FAIL makes the guest report LAB_FAIL, FAKE_HANG stops the guest after the step's
//! output (a step) or runs until the request's timeout or a cancel (a `wtl exec`; others run
//! beside it, except with FAKE_OLD_EXEC=1 in the environment: an old guest), FAKE_CRASH
//! kills the VM, FAKE_SHOW_DISK adds the content keys of the disk the guest runs on to its
//! output, FAKE_SLOW_OUTPUT sends a step's output a line at a time, FAKE_SLEEP_MS=N (default
//! 1000) apart, before its LAB_STEP, and FAKE_STDERR gives a step a stderr stream. Each step
//! starts with LAB_STEP_START, except with FAKE_NO_STEP_START=1 in the environment (an old
//! guest). FAKE_REBOOT_ONCE reboots the machine half way through the step's output, the first
//! time, and its guest runs every step again. FAKE_MEMBER_LATE=<machine> in the environment
//! makes that member 3 s late to be ready, FAKE_MEMBER_FAIL=<machine> also fails it then
//! (LAB_FAIL). A name without a drive is a cmd built-in when the control disc's lab.ps1 lists it
//! in $LabBuiltins, else a program on the PATH, except a name starting with `nosuch` (not on
//! the PATH: the launch fails as in lab.ps1's Resolve-LabRun). FAKE_VNC_STEAL=1 in the
//! environment takes the asked VNC display before the fake QEMU binds it (another program won
//! the race), so `-vnc ...,to=N` must move on.

use base64::Engine;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wtl::mkiso::IsoReader;

fn b64encode(b: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(b)
}

/// The guest's ConvertTo-WtlValue: keep `[A-Za-z0-9._~:\\/+,@()-]+`, else
/// `[Uri]::EscapeDataString` (RFC 3986 unreserved kept, everything else %XX).
fn wtl_value(v: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"._~:\\/+,@()-".contains(&b);
    if !v.is_empty() && v.bytes().all(plain) {
        return v.to_string();
    }
    v.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{:02X}", b) })
        .collect()
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = if matches!(args.first().map(String::as_str), Some("create" | "commit" | "rebase")) {
        fake_qemu_img(&args)
    } else if args.iter().any(|a| a == "-machine") {
        fake_qemu(&args)
    } else {
        driver(&args)
    };
    std::process::exit(code);
}

// =====================================================================================
// fake qemu-img

fn fake_qemu_img(args: &[String]) -> i32 {
    log_argv("qemu-img", args);
    let sub = args[0].as_str();
    // FAKE_IMG_FAIL=commit fails every commit (as when the disk is full); FAKE_IMG_SLEEP=commit:500
    // makes each one take that long
    if std::env::var("FAKE_IMG_FAIL").is_ok_and(|v| v.split(',').any(|x| x == sub)) {
        eprintln!("qemu-img: Could not write: No space left on device");
        return 1;
    }
    if let Some(ms) = std::env::var("FAKE_IMG_SLEEP").ok().and_then(|v| v.strip_prefix(&format!("{}:", sub)).and_then(|m| m.parse().ok())) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    let (mut backing, mut file, mut unsafe_) = (None, None, false);
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-q" | "-d" => i += 1,
            "-u" => {
                unsafe_ = true;
                i += 1;
            }
            "-f" | "-F" | "-o" => i += 2,
            "-b" => {
                backing = args.get(i + 1).map(PathBuf::from);
                i += 2;
            }
            a if file.is_none() => {
                file = Some(PathBuf::from(a));
                i += 1;
            }
            _ => i += 1, // size
        }
    }
    let Some(file) = file else {
        eprintln!("qemu-img: Expecting image file name");
        return 1;
    };
    match sub {
        "create" => {
            if let Some(b) = &backing {
                if !b.is_file() {
                    eprintln!("qemu-img: {}: Could not open '{}': No such file or directory", file.display(), b.display());
                    return 1;
                }
            }
            if std::fs::write(&file, wtl::layers::fake_qcow2(backing.as_deref(), b"")).is_err() {
                eprintln!("qemu-img: {}: Could not create image", file.display());
                return 1;
            }
            0
        }
        "rebase" => {
            if !unsafe_ {
                eprintln!("qemu-img: fake: only rebase -u");
                return 1;
            }
            let Some(b) = backing else { return 1 };
            let (_, data) = fake_disk(&file);
            if std::fs::write(&file, wtl::layers::fake_qcow2(Some(&b), &data)).is_err() {
                return 1;
            }
            0
        }
        _ => {
            // commit: the overlay's lines into its backing file
            let Ok(Some(b)) = wtl::layers::backing_of(&file) else {
                eprintln!("qemu-img: {}: no backing file to commit into", file.display());
                return 1;
            };
            let (bb, bdata) = fake_disk(&b);
            let (_, data) = fake_disk(&file);
            let mut merged = lines_of(&bdata);
            for (k, v) in lines_of(&data) {
                merged.insert(k, v);
            }
            let text: String = merged.iter().map(|(k, v)| format!("{}={}\n", k, v)).collect();
            if std::fs::write(&b, wtl::layers::fake_qcow2(bb.as_deref(), text.as_bytes())).is_err() {
                return 1;
            }
            0
        }
    }
}

/// A fake (or base) disk's backing file and its content after the header.
fn fake_disk(p: &Path) -> (Option<PathBuf>, Vec<u8>) {
    let raw = std::fs::read(p).unwrap_or_default();
    if raw.len() < 64 || raw[..4] != [b'Q', b'F', b'I', 0xfb] {
        return (None, raw);
    }
    let off = u64::from_be_bytes(raw[8..16].try_into().unwrap()) as usize;
    let size = u32::from_be_bytes(raw[16..20].try_into().unwrap()) as usize;
    let start = if off == 0 { 64 } else { off + size };
    let backing = (off != 0).then(|| PathBuf::from(String::from_utf8_lossy(&raw[off..off + size]).into_owned()));
    (backing, raw.get(start..).unwrap_or_default().to_vec())
}

/// `key=value` lines, in order (a later key replaces an earlier one).
fn lines_of(data: &[u8]) -> indexmap::IndexMap<String, String> {
    String::from_utf8_lossy(data).lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

/// Add a `key=value` line to a fake disk (what the guest wrote).
fn disk_append(p: &Path, key: &str, value: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(p) {
        let _ = writeln!(f, "{}={}", key, value);
    }
}

/// A disk as its machine sees it: the content lines of its whole chain, the top one winning.
fn disk_content(p: &Path) -> indexmap::IndexMap<String, String> {
    let mut layers = Vec::new();
    let mut cur = Some(p.to_path_buf());
    while let Some(d) = cur {
        if !d.is_file() || layers.len() > 20 {
            break;
        }
        let (b, data) = fake_disk(&d);
        layers.push(data);
        cur = b;
    }
    let mut out = indexmap::IndexMap::new();
    for data in layers.iter().rev() {
        for (k, v) in lines_of(data) {
            out.insert(k, v);
        }
    }
    out
}

fn log_argv(prog: &str, args: &[String]) {
    if let Ok(p) = std::env::var("FAKE_LOG") {
        if let Ok(mut f) = std::fs::OpenOptions::new().append(true).create(true).open(p) {
            let _ = writeln!(f, "{}\t{}", prog, args.join("\u{1f}"));
        }
    }
}

// =====================================================================================
// fake qemu-system-x86_64

/// Split a qemu option string on ',' honouring ',,' escapes.
fn split_opts(s: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == ',' {
            if it.peek() == Some(&',') {
                it.next();
                parts.last_mut().unwrap().push(',');
            } else {
                parts.push(String::new());
            }
        } else {
            parts.last_mut().unwrap().push(c);
        }
    }
    parts
}

fn kv(s: &str) -> BTreeMap<String, String> {
    split_opts(s)
        .into_iter()
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (k.to_string(), v.to_string()),
            None => (p, "on".to_string()),
        })
        .collect()
}

#[derive(Default)]
struct Machine {
    name: String,
    disk: Option<PathBuf>,
    cds: BTreeMap<usize, PathBuf>,
    serial: Option<PathBuf>,
    qmp: Option<String>,
    no_shutdown: bool,
    /// the VM has a lab LAN NIC (-netdev dgram,id=lan0; stream,id=lan0 with WTL_LAN=hub)
    lan: bool,
    /// -machine (pc, q35, virt)
    machine: String,
    /// the writable pflash drive (UEFI variables)
    vars: Option<PathBuf>,
}

struct Shared {
    status: String,
}

const NO_ARG: [&str; 3] = ["-enable-kvm", "-usb", "-no-shutdown"];

fn die(msg: &str) -> ! {
    eprintln!("qemu-system-x86_64: {}", msg);
    std::process::exit(1)
}

/// The machine's control disc: the CD whose volume label is WTL_LAB, whatever its drive index.
/// (A real guest scans every CD drive; the index differs between AHCI and the IDE layout used
/// for imported VHDs.)
fn control_disc(m: &Machine) -> Option<PathBuf> {
    m.cds.values().find(|c| IsoReader::open(c, true).map(|iso| iso.volid == "WTL_LAB").unwrap_or(false)).cloned()
}

fn fake_qemu(args: &[String]) -> i32 {
    log_argv("qemu", args);
    // QEMU ends on a SIGTERM in its main loop: one that hangs (FAKE_HANG) does not
    #[cfg(unix)]
    if std::env::var_os("FAKE_HANG").is_some() {
        unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) };
    }
    let mut m = Machine::default();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if NO_ARG.contains(&a) {
            if a == "-no-shutdown" {
                m.no_shutdown = true;
            }
            i += 1;
            continue;
        }
        let v = args.get(i + 1).cloned().unwrap_or_else(|| die(&format!("{} requires an argument", a)));
        i += 2;
        match a {
            "-name" => m.name = v,
            "-drive" => {
                let d = kv(&v);
                let Some(file) = d.get("file") else { continue };
                if d.get("media").map(String::as_str) == Some("cdrom") {
                    // x64: index=N on IDE; arm64: id=cdN, attached as usb-storage
                    let idx: usize = d
                        .get("index")
                        .or_else(|| d.get("id").and_then(|i| i.strip_prefix("cd").map(|_| i)))
                        .and_then(|x| x.trim_start_matches("cd").parse().ok())
                        .unwrap_or(m.cds.len());
                    m.cds.insert(idx, PathBuf::from(file));
                } else if d.get("id").map(String::as_str) == Some("disk0") {
                    m.disk = Some(PathBuf::from(file));
                } else if d.get("if").map(String::as_str) == Some("pflash") && d.get("readonly").map(String::as_str) != Some("on") {
                    m.vars = Some(PathBuf::from(file));
                }
            }
            "-machine" => m.machine = v,
            // the serial port is a file chardev (arm64: shared with the guest's TCP channel)
            "-chardev" => {
                let d = kv(&v);
                if d.get("id").map(String::as_str) == Some("ser0") {
                    m.serial = d.get("path").map(PathBuf::from);
                }
            }
            "-serial" => {
                if let Some(f) = v.strip_prefix("file:") {
                    m.serial = Some(PathBuf::from(f));
                }
            }
            "-qmp" => m.qmp = Some(split_opts(&v)[0].clone()),
            "-vnc" => fake_vnc(&v),
            "-netdev" if v.starts_with("dgram,id=lan0") || v.starts_with("stream,id=lan0") => m.lan = true,
            _ => {}
        }
    }
    let disk = m.disk.clone().unwrap_or_else(|| die("no disk"));
    if !disk.is_file() {
        die(&format!("-drive id=disk0: Could not open '{}': No such file or directory", disk.display()));
    }
    // the whole backing chain must be there, as for the real one
    match wtl::layers::chain(&disk) {
        Ok(ch) => {
            if let Some(b) = ch.missing {
                die(&format!("-drive id=disk0: Could not open backing file: Could not open '{}': No such file or directory", b.display()));
            }
        }
        Err(e) => die(&format!("-drive id=disk0: {:#}", e)),
    }
    for c in m.cds.values() {
        if !c.is_file() {
            die(&format!("-drive file={}: Could not open: No such file or directory", c.display()));
        }
    }
    // what this boot leaves behind on the disk and in the UEFI variables
    let boots = disk_content(&disk).keys().filter(|k| k.starts_with("boot.")).count();
    disk_append(&disk, &format!("boot.{}", boots + 1), &format!("{} pid={}", m.name, std::process::id()));
    if let Some(v) = &m.vars {
        if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(v) {
            let _ = writeln!(f, "boot {}", m.name);
        }
    }
    let _ = DISK.set(disk.clone());
    let _ = QEMU_NAME.set(m.name.clone());
    let serial = m.serial.clone().unwrap_or_else(|| die("no -serial file:"));
    let qmp = m.qmp.clone().unwrap_or_else(|| die("no -qmp"));

    let pidfile = std::env::var("FAKE_PIDDIR").ok().map(|d| PathBuf::from(d).join(std::process::id().to_string()));
    if let Some(p) = &pidfile {
        let _ = std::fs::write(p, &m.name);
    }
    let _ = PIDFILE.set(pidfile);

    // watchdog: never outlive a broken test run by much
    let life: u64 = std::env::var("FAKE_QEMU_MAX_LIFETIME").ok().and_then(|s| s.parse().ok()).unwrap_or(180);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(life));
        fake_exit(9)
    });

    let _ = CDS.set(Mutex::new(m.cds.clone()));
    let shared = Arc::new(Mutex::new(Shared { status: "running".into() }));
    start_qmp(&qmp, shared.clone(), m.no_shutdown);

    let mut g = Guest { serial, name: m.name.clone() };
    g.raw("\u{0}\u{0}SeaBIOS (version fake)\r\nBooting from Hard Disk...\r\n");
    let r = g.run(&m);
    match r {
        Err(e) => {
            // like lab.ps1: the machine stays up for a look and still takes exec commands
            g.emit(&format!("WTL LAB_FAIL | fake guest: {}", e));
            g.exec_loop();
        }
        Ok(()) => g.exec_loop(),
    }
    // idle until quit / powerdown / the watchdog
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

static PIDFILE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();

/// the discs in the CD drives (index -> file); `blockdev-change-medium` changes them
/// the running machine's disk (an exec leaves `exec.ID=...` on it)
static DISK: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
static QEMU_NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
static CDS: std::sync::OnceLock<Mutex<BTreeMap<usize, PathBuf>>> = std::sync::OnceLock::new();

/// QEMU's name for the legacy IDE CD-ROM at -drive index=N
fn ide_name(i: usize) -> String {
    format!("ide{}-cd{}", i / 2, i % 2)
}

/// the VNC port this fake QEMU listens on (for query-vnc), and the listeners it holds
static VNC_PORT: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
static VNC_HELD: std::sync::OnceLock<Vec<std::net::TcpListener>> = std::sync::OnceLock::new();

/// `-vnc HOST:N[,to=L]` like QEMU: listen on the first free port 5900+N .. 5900+L, else die.
fn fake_vnc(v: &str) {
    let mut parts = v.split(',');
    let (host, disp) = parts.next().and_then(|hd| hd.rsplit_once(':')).unwrap_or_else(|| die(&format!("-vnc {}: bad address", v)));
    let disp: u16 = disp.parse().unwrap_or_else(|_| die(&format!("-vnc {}: bad display", v)));
    let to: u16 = parts.find_map(|p| p.strip_prefix("to=")).and_then(|x| x.parse().ok()).unwrap_or(disp).max(disp);
    let mut held = Vec::new();
    if std::env::var("FAKE_VNC_STEAL").is_ok() {
        if let Ok(l) = std::net::TcpListener::bind((host, 5900 + disp)) {
            held.push(l);
        }
    }
    for d in disp..=to {
        if let Ok(l) = std::net::TcpListener::bind((host, 5900 + d)) {
            held.push(l);
            let _ = VNC_PORT.set(5900 + d);
            let _ = VNC_HELD.set(held);
            return;
        }
    }
    die(&format!("-vnc {}: Failed to find an available port: Address already in use", v))
}

/// Exit the fake VM (unregistering it from the leak tracker first).
fn fake_exit(code: i32) -> ! {
    if let Some(Some(p)) = PIDFILE.get() {
        let _ = std::fs::remove_file(p);
    }
    std::process::exit(code)
}

fn start_qmp(addr: &str, shared: Arc<Mutex<Shared>>, no_shutdown: bool) {
    type Conn = Box<dyn ReadWrite>;
    let accept: Box<dyn FnMut() -> Option<Conn> + Send> = if let Some(hp) = addr.strip_prefix("tcp:") {
        let l = std::net::TcpListener::bind(hp).unwrap_or_else(|e| die(&format!("-qmp {}: {}", addr, e)));
        Box::new(move || l.accept().ok().map(|(s, _)| Box::new(s) as Conn))
    } else {
        unix_listener(addr)
    };
    let mut accept = accept;
    std::thread::spawn(move || {
        while let Some(c) = accept() {
            let shared = shared.clone();
            std::thread::spawn(move || qmp_conn(c, shared, no_shutdown));
        }
    });
}

#[cfg(unix)]
fn unix_listener(addr: &str) -> Box<dyn FnMut() -> Option<Box<dyn ReadWrite>> + Send> {
    let Some(p) = addr.strip_prefix("unix:") else { die(&format!("bad -qmp {}", addr)) };
    let _ = std::fs::remove_file(p);
    let l = std::os::unix::net::UnixListener::bind(p).unwrap_or_else(|e| die(&format!("-qmp {}: {}", addr, e)));
    Box::new(move || l.accept().ok().map(|(s, _)| Box::new(s) as Box<dyn ReadWrite>))
}

#[cfg(not(unix))]
fn unix_listener(addr: &str) -> Box<dyn FnMut() -> Option<Box<dyn ReadWrite>> + Send> {
    die(&format!("bad -qmp {} (no unix sockets here)", addr))
}

trait ReadWrite: Read + Write + Send {
    fn dup(&self) -> Box<dyn ReadWrite>;
}

impl ReadWrite for std::net::TcpStream {
    fn dup(&self) -> Box<dyn ReadWrite> {
        Box::new(self.try_clone().unwrap())
    }
}

#[cfg(unix)]
impl ReadWrite for std::os::unix::net::UnixStream {
    fn dup(&self) -> Box<dyn ReadWrite> {
        Box::new(self.try_clone().unwrap())
    }
}

fn qmp_conn(c: Box<dyn ReadWrite>, shared: Arc<Mutex<Shared>>, no_shutdown: bool) {
    let mut w = c.dup();
    let send = |w: &mut Box<dyn ReadWrite>, j: &str| {
        let _ = w.write_all(j.as_bytes());
        let _ = w.write_all(b"\r\n");
        let _ = w.flush();
    };
    send(&mut w, r#"{"QMP": {"version": {"qemu": {"micro": 0, "minor": 1, "major": 10}, "package": "fake"}, "capabilities": ["oob"]}}"#);
    let old = std::env::var("FAKE_OLD_QEMU").is_ok();
    for line in BufReader::new(c).lines() {
        let Ok(line) = line else { return };
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            send(&mut w, r#"{"error": {"class": "GenericError", "desc": "JSON parse error"}}"#);
            continue;
        };
        let cmd = s(&msg, "execute").to_string();
        let args = msg.get("arguments").cloned().unwrap_or(json!({}));
        // FAKE_HANG=FILE: once FILE is there, a QEMU that hangs: it takes connections and says nothing
        while std::env::var_os("FAKE_HANG").is_some_and(|f| Path::new(&f).exists()) {
            std::thread::sleep(Duration::from_millis(100));
        }
        // an unsolicited event first, which a client must skip
        send(&mut w, r#"{"timestamp": {"seconds": 1, "microseconds": 2}, "event": "RTC_CHANGE", "data": {"offset": 0}}"#);
        match cmd.as_str() {
            "qmp_capabilities" => send(&mut w, r#"{"return": {}}"#),
            "query-status" => {
                let st = shared.lock().unwrap().status.clone();
                send(&mut w, &format!(r#"{{"return": {{"status": "{}", "singlestep": false, "running": {}}}}}"#, st, st == "running"));
            }
            "system_powerdown" => {
                send(&mut w, r#"{"return": {}}"#);
                // FAKE_IGNORE_POWERDOWN=WS1: a guest that never shuts down (a stuck update)
                if std::env::var("FAKE_IGNORE_POWERDOWN").is_ok_and(|v| !v.is_empty() && QEMU_NAME.get().is_some_and(|n| n.contains(&v))) {
                    continue;
                }
                let shared = shared.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(300));
                    if !no_shutdown {
                        fake_exit(0);
                    }
                    shared.lock().unwrap().status = "shutdown".into();
                });
            }
            "query-vnc" => match VNC_PORT.get() {
                Some(p) => send(
                    &mut w,
                    &format!(
                        r#"{{"return": {{"enabled": true, "host": "127.0.0.1", "family": "ipv4", "service": "{}", "auth": "none", "clients": []}}}}"#,
                        p
                    ),
                ),
                None => send(&mut w, r#"{"return": {"enabled": false}}"#),
            },
            "query-block" => {
                let cds = CDS.get().map(|c| c.lock().unwrap().clone()).unwrap_or_default();
                let list: Vec<Value> = cds
                    .iter()
                    .map(|(i, p)| {
                        json!({ "device": ide_name(*i), "qdev": format!("/machine/unattached/device[{}]", 20 + i),
                                "removable": true, "inserted": { "file": p.to_string_lossy(), "ro": true } })
                    })
                    .collect();
                send(&mut w, &json!({ "return": list }).to_string());
            }
            "blockdev-change-medium" => {
                let (dev, file) = (s(&args, "device").to_string(), s(&args, "filename").to_string());
                let mut cds = CDS.get().unwrap().lock().unwrap();
                match cds.keys().copied().find(|i| ide_name(*i) == dev) {
                    Some(i) if Path::new(&file).is_file() => {
                        cds.insert(i, PathBuf::from(file));
                        send(&mut w, r#"{"return": {}}"#);
                    }
                    Some(_) => send(&mut w, r#"{"error": {"class": "GenericError", "desc": "Could not open the file"}}"#),
                    None => send(&mut w, &format!(r#"{{"error": {{"class": "DeviceNotFound", "desc": "Device '{}' not found"}}}}"#, dev)),
                }
            }
            "system_reset" => {
                shared.lock().unwrap().status = "running".into();
                send(&mut w, r#"{"return": {}}"#);
            }
            "quit" => {
                send(&mut w, r#"{"return": {}}"#);
                fake_exit(0);
            }
            "screendump" => {
                let file = s(&args, "filename").to_string();
                let png_wanted = s(&args, "format") == "png";
                if png_wanted && old {
                    send(&mut w, r#"{"error": {"class": "GenericError", "desc": "Parameter 'format' is unexpected"}}"#);
                    continue;
                }
                let ppm = [b"P6\n4 2\n255\n".to_vec(), vec![200u8; 4 * 2 * 3]].concat();
                let data = if png_wanted { wtl::qmp::ppm_to_png(&ppm).unwrap() } else { ppm };
                if std::fs::write(&file, data).is_ok() {
                    send(&mut w, r#"{"return": {}}"#);
                } else {
                    send(&mut w, r#"{"error": {"class": "GenericError", "desc": "Could not open file"}}"#);
                }
            }
            _ => send(&mut w, &format!(r#"{{"error": {{"class": "CommandNotFound", "desc": "The command {} has not been found"}}}}"#, cmd)),
        }
    }
}

/// The cmd built-ins of the control disc's lab.ps1 (`$LabBuiltins = @('assoc', ...)`), lower case.
fn guest_builtins(lab_ps1: Option<&[u8]>) -> Vec<String> {
    let text = String::from_utf8_lossy(lab_ps1.unwrap_or_default()).into_owned();
    let Some(start) = text.find("$LabBuiltins = @(") else { return Vec::new() };
    let rest = &text[start + "$LabBuiltins = @(".len()..];
    let list = &rest[..rest.find(')').unwrap_or(0)];
    list.split(',').map(|w| w.trim().trim_matches('\'').to_ascii_lowercase()).filter(|w| !w.is_empty()).collect()
}

/// What a program the guest is asked to run without a drive is: Ok(its fake content), or Err(the
/// launch error lab.ps1's Resolve-LabRun gives for a name that is not on the PATH).
fn no_drive_program(path: &str, builtins: &[String]) -> Result<Vec<u8>, String> {
    let lower = path.to_ascii_lowercase();
    if builtins.contains(&lower) {
        Ok(b"(a cmd built-in)".to_vec())
    } else if lower.starts_with("nosuch") {
        Err(format!("'{}' is not a cmd built-in, and not found on the PATH (C:\\Windows\\system32;C:\\Windows)", path))
    } else {
        Ok(b"(a command on PATH)".to_vec())
    }
}

/// With FAKE_SHOW_DISK in a program: the content keys of the disk the guest runs on (its
/// whole chain), as one output line `disk: k1 k2 ...`.
fn show_disk(text: &str) -> String {
    if !text.contains("FAKE_SHOW_DISK") {
        return String::new();
    }
    let keys: Vec<String> = DISK.get().map(|d| disk_content(d).keys().cloned().collect()).unwrap_or_default();
    format!("\r\ndisk: {}\r\n", keys.join(" "))
}

struct Guest {
    serial: PathBuf,
    name: String,
}

impl Guest {
    fn raw(&mut self, s: &str) {
        let mut f = std::fs::OpenOptions::new().append(true).create(true).open(&self.serial).unwrap();
        let _ = f.write_all(s.as_bytes());
    }

    fn emit(&mut self, line: &str) {
        self.raw(&format!("{}\r\n", line));
        std::thread::sleep(Duration::from_millis(20));
    }

    fn run(&mut self, m: &Machine) -> Result<(), String> {
        // the control disc is whichever CD is labelled WTL_LAB (a real guest scans every CD
        // drive; its IDE/AHCI index varies - VHD-import OSes push it off index 0)
        let cd = control_disc(m).ok_or("no control disc")?;
        let iso = IsoReader::open(&cd, true).map_err(|e| e.to_string())?;
        // lab / labsvc / agent, in PowerShell (.ps1) or - for Server 2003 - VBScript (.vbs)
        for stem in ["LAB/lab", "LAB/labsvc", "LAB/agent"] {
            if iso.read(&format!("{}.ps1", stem)).is_none() && iso.read(&format!("{}.vbs", stem)).is_none() {
                return Err(format!("{}.ps1/.vbs missing on the control disc", stem));
            }
        }
        let cfg = iso.read("LAB/lab.json").ok_or("LAB/lab.json missing")?;
        if !cfg.is_ascii() {
            return Err("lab.json is not pure ASCII (PowerShell 4 would misread it)".into());
        }
        let cfg: Value = serde_json::from_slice(cfg).map_err(|e| e.to_string())?;
        if s(&cfg, "fmt") != "multi" {
            return Err(format!("lab.json fmt {:?} (want \"multi\")", s(&cfg, "fmt")));
        }
        self.run_multi(m, &cfg)
    }

    /// Simulate a multi-machine (fmt=multi) guest: DC promotes, a member joins/logs on, then
    /// each machine with a run runs its steps and reports LAB_STEP machine=.. .
    fn run_multi(&mut self, m: &Machine, cfg: &Value) -> Result<(), String> {
        let role = s(cfg, "role").to_string();
        let machine = s(cfg, "machine").to_string();
        // the Windows computer name (an environment's own, or the lab's)
        let host = if s(cfg, "hostname").is_empty() { machine.clone() } else { s(cfg, "hostname").to_string() };
        // like guest/lab.ps1: DOMAIN\user in AD mode, COMPUTER\user (a local account) in a
        // workgroup; Administrator when the machine has no logon user
        let realm = if s(cfg, "mode") == "workgroup" { host.clone() } else { s(cfg, "netbios").to_string() };
        let logon = if s(cfg, "logon_user").is_empty() { "Administrator" } else { s(cfg, "logon_user") };
        let user = format!("{}%5C{}", realm, logon);
        // a workgroup machine without a lab LAN must not get a lab NIC
        if !cfg.get("lan").and_then(Value::as_bool).unwrap_or(true) && m.lan {
            return Err(format!("{}: lab.json says lan=false but QEMU got a lab NIC", machine));
        }
        // build-time config (roles beyond ad-ds, features or setup) baked into the 0 state
        let arr = |k: &str| cfg.get(k).and_then(Value::as_array).map(|a| a.len()).unwrap_or(0);
        let roles_non_adds =
            cfg.get("roles").and_then(Value::as_array).map(|a| a.iter().filter(|r| r.as_str() != Some("ad-ds")).count()).unwrap_or(0);
        let has_config = roles_non_adds > 0 || arr("features") > 0 || arr("setup") > 0;
        self.emit(&format!("WTL AGENT_START os=fake build=17763 machine={}", machine));
        // the boot that renames an environment's machine: like guest/lab.ps1's Invoke-LabRename
        let rename = cfg.get("rename").filter(|r| !r.is_null()).cloned();
        if let Some(rn) = &rename {
            let (from, to) = (s(rn, "from").to_string(), s(rn, "to").to_string());
            // what the disc asked for, so the test can check every machine's part
            let flag = |k: &str| if rn[k] == json!(true) { "1" } else { "0" };
            let peers: Vec<String> = rn["peers"]
                .as_object()
                .map(|m| m.iter().map(|(o, n)| format!("{}>{}", o, n.as_str().unwrap_or(""))).collect())
                .unwrap_or_default();
            self.emit(&format!(
                "WTL LAB_PHASE | rename plan machine={} from={} to={} ca={} admin={} dhcp={} iis={} reenroll={} reenroll_user={} ca_name={} peers={}",
                machine, from, to, flag("ca"), flag("admin"), flag("dhcp"), wtl_value(s(rn, "iis_site_path")), flag("reenroll"), flag("reenroll_user"), wtl_value(s(rn, "ca_name")), peers.join(",")
            ));
            if std::env::var("FAKE_RENAME_FAIL").is_ok() && from != to {
                return Err(format!("{}: Rename-Computer {} failed (FAKE_RENAME_FAIL)", machine, to));
            }
            if from != to {
                self.emit(&format!("WTL LAB_PHASE | renaming this computer {} -> {}", from, to));
                if rn["ca"] == json!(true) {
                    self.emit("WTL LAB_PHASE | uninstalling the CA, to install it again under the new name");
                }
                // a DC: netdom add + make primary, reboot; a member: rename, reboot
                self.emit("WTL LAB_REBOOT phase=rename");
                self.raw("garbage after reboot \u{0}\r\n");
                self.emit(&format!("WTL AGENT_START os=fake build=17763 machine={}", machine));
                if rn["admin"] == json!(true) {
                    self.emit(&format!("WTL LAB_PHASE | renamed to {}; as the domain Administrator now", to));
                    self.emit("WTL LAB_REBOOT phase=rename-admin");
                    self.raw("garbage after reboot \u{0}\r\n");
                    self.emit(&format!("WTL AGENT_START os=fake build=17763 machine={}", machine));
                }
                if rn["ca"] == json!(true) {
                    self.emit(&format!("WTL LAB_ROLE machine={} name=ad-cs state=ready ca={}", machine, wtl_value(s(rn, "ca_name"))));
                }
            }
            self.emit(&format!("WTL LAB_RENAMED machine={} from={} to={}", machine, from, to));
        }
        if role == "dc" {
            let is_run = cfg.get("run").map(|r| !r.is_null()).unwrap_or(false);
            // like lab.ps1's C:\WTL\lab-state.json: the phase is on the disk, so a DC that
            // was built (a lab's or a copy's) boots straight to ready
            let built = DISK.get().is_some_and(|d| disk_content(d).get("lab.phase").is_some_and(|p| p == "ready"));
            if !is_run && rename.is_none() && !built {
                // 0-state build: rename to the machine key + reboot before promotion (the host's
                // wait_ev must ride through this extra reboot), then promote and report ready
                self.emit(&format!("WTL LAB_START role=dc machine={} phase=new user=DC2019%5CAdministrator", machine));
                self.emit(&format!("WTL LAB_PHASE | renaming this computer DC2019 -> {}, then reboot", machine));
                self.emit("WTL LAB_REBOOT phase=rename");
                self.raw("garbage after reboot \u{0}\r\n");
                self.emit(&format!("WTL AGENT_START os=fake build=17763 machine={}", machine));
                // the DC installs its own roles/features/setup inline before reporting ready
                if has_config {
                    self.do_configure(m, cfg, &machine, "dc")?;
                }
            }
            self.emit(&format!("WTL LAB_START role=dc machine={} phase=ready user=LAB%5CAdministrator", machine));
            self.emit(&format!("WTL LAB_DC_READY domain={} dc={} computer={} | {}", s(cfg, "domain"), host, host, self.name));
            self.license(&machine);
            if let Some(d) = DISK.get() {
                disk_append(d, "lab.phase", "ready");
            }
            let peers = rename.as_ref().and_then(|r| r["peers"].as_object().cloned()).unwrap_or_default();
            let own = rename.as_ref().is_some_and(|r| s(r, "from") != s(r, "to"));
            if !peers.is_empty() || own {
                let mut old: Vec<String> = peers.keys().cloned().collect();
                if own {
                    old.push(s(rename.as_ref().unwrap(), "from").to_string());
                }
                self.emit(&format!("WTL LAB_DNS_CLEAN removed={}", old.join(",")));
            }
            if is_run {
                return self.run_multi_steps(m, cfg, &machine);
            }
            return Ok(());
        }
        if role != "member" {
            return Err(format!("unknown role {}", role));
        }
        if rename.is_some() {
            // after a rename: logged on again, frozen like after a build
            self.emit(&format!("WTL LAB_START role=member machine={} phase=joined user={}", machine, user));
            self.emit(&format!("WTL LAB_CLIENT_READY user={} machine={} computer={}", user, machine, host));
            self.emit("WTL LAB_IDLE");
            return Ok(());
        }
        if cfg.get("shutdown_when_ready").and_then(Value::as_bool) == Some(true) {
            // 0-state build: rename+join in one reboot, autologon
            self.emit(&format!("WTL LAB_START role=member machine={} phase=join user={}%5CAdministrator", machine, s(cfg, "netbios")));
            self.emit(&format!("WTL LAB_JOINED domain={} machine={}", s(cfg, "domain"), machine));
            self.emit("WTL LAB_REBOOT | after the join (renamed)");
            self.raw("garbage after reboot \u{0}\r\n");
            self.emit(&format!("WTL AGENT_START os=fake build=17763 machine={}", machine));
            // a member with config logs on as Administrator for the configure phase, then reboots
            // into its logon user (one more reboot the host's wait_ev must ride through)
            if has_config {
                self.emit(&format!(
                    "WTL LAB_START role=member machine={} phase=configure user={}%5CAdministrator",
                    machine,
                    s(cfg, "netbios")
                ));
                self.do_configure(m, cfg, &machine, "member")?;
                self.emit(&format!("WTL LAB_CONFIGURED machine={} autologon={}", machine, user));
                self.emit("WTL LAB_REBOOT | after configure");
                self.raw("garbage after reboot \u{0}\r\n");
                self.emit(&format!("WTL AGENT_START os=fake build=17763 machine={}", machine));
            }
            self.emit(&format!("WTL LAB_START role=member machine={} phase=ready user={}", machine, user));
            self.emit(&format!("WTL LAB_CLIENT_READY user={} machine={} computer={}", user, machine, machine));
            self.emit("WTL LAB_IDLE");
            return Ok(());
        }
        self.emit(&format!("WTL LAB_START role=member machine={} phase=ready user={}", machine, user));
        // FAKE_MEMBER_LATE / FAKE_MEMBER_FAIL=<machine>: that member is 3 s late (with FAIL,
        // then it reports LAB_FAIL and is never ready)
        let named = |k: &str| std::env::var(k).is_ok_and(|v| v == machine);
        if named("FAKE_MEMBER_LATE") || named("FAKE_MEMBER_FAIL") {
            std::thread::sleep(Duration::from_millis(3000));
        }
        if named("FAKE_MEMBER_FAIL") {
            return Err(format!("{}: the domain join failed (FAKE_MEMBER_FAIL)", machine));
        }
        self.emit(&format!("WTL LAB_CLIENT_READY user={} machine={} computer={}", user, machine, host));
        self.license(&machine);
        if cfg.get("run").map(|r| !r.is_null()).unwrap_or(false) {
            return self.run_multi_steps(m, cfg, &machine);
        }
        Ok(())
    }

    /// FAKE_LICENSE_MINUTES=N: an evaluation edition with N minutes left reports it right
    /// after its ready event, like guest/lab.ps1's Send-LabLicense; FAKE_LICENSE_DELAY_MS=T
    /// makes the licensing query take that long.
    fn license(&mut self, machine: &str) {
        if let Ok(n) = std::env::var("FAKE_LICENSE_MINUTES") {
            if let Some(ms) = std::env::var("FAKE_LICENSE_DELAY_MS").ok().and_then(|v| v.parse().ok()) {
                std::thread::sleep(Duration::from_millis(ms));
            }
            self.emit(&format!("WTL LAB_LICENSE machine={} minutes={}", machine, n));
        }
    }

    /// The build-only "configure" phase: install roles (beyond ad-ds), features, then run the
    /// setup scripts staged on the control disc. Mirrors guest/lab.ps1's Invoke-LabConfigure;
    /// a setup script containing FAKE_LAB_FAIL fails the build.
    fn do_configure(&mut self, m: &Machine, cfg: &Value, machine: &str, role: &str) -> Result<(), String> {
        self.emit(&format!("WTL LAB_CONFIGURE machine={} role={}", machine, role));
        for r in cfg.get("roles").and_then(Value::as_array).into_iter().flatten() {
            let name = r.as_str().unwrap_or("");
            if name == "ad-ds" {
                continue;
            }
            // echo the resolved option values so the serial log proves what the build disc carried
            let detail = match name {
                "ad-cs" => format!(" ca={}", wtl_value(s(&cfg["ad_cs"], "ca_name"))),
                "dhcp" => format!(" scope={}-{} router={}", s(&cfg["dhcp"], "start"), s(&cfg["dhcp"], "end"), s(&cfg["dhcp"], "router")),
                _ => String::new(),
            };
            self.emit(&format!("WTL LAB_ROLE machine={} name={} state=installing", machine, name));
            self.emit(&format!("WTL LAB_ROLE machine={} name={} state=ready{}", machine, name, detail));
        }
        for f in cfg.get("features").and_then(Value::as_array).into_iter().flatten() {
            self.emit(&format!("WTL LAB_FEATURE machine={} name={}", machine, f.as_str().unwrap_or("")));
        }
        // setup scripts are staged under LAB\ on the control disc (the WTL_LAB-labelled CD)
        let cd = control_disc(m).ok_or("no control disc")?;
        let iso = IsoReader::open(&cd, true).map_err(|e| e.to_string())?;
        let setup = cfg.get("setup").and_then(Value::as_array).cloned().unwrap_or_default();
        for (i, st) in setup.iter().enumerate() {
            let n = i + 1;
            let file = s(st, "file");
            let as_ = if !s(st, "as_").is_empty() { s(st, "as_") } else { s(st, "as") };
            let body = iso
                .read(&format!("LAB/{}", file.replace('\\', "/")))
                .ok_or(format!("{}: setup script {} not staged on the control disc", machine, file))?;
            let text = String::from_utf8_lossy(body);
            self.emit(&format!("WTL LAB_SETUP machine={} n={} as={} script={} state=running", machine, n, as_, wtl_value(file)));
            if text.contains("FAKE_LAB_FAIL") {
                return Err(format!("{}: setup script {} failed (line 42)", machine, file));
            }
            self.emit(&format!("WTL LAB_SETUP machine={} n={} as={} script={} state=ok", machine, n, as_, wtl_value(file)));
        }
        Ok(())
    }

    /// After its steps, like guest/lab.ps1's Watch-LabExec: take `wtl exec` requests from the
    /// disc in the WTLEXEC drive. A program on a mounted drive "runs" by printing what it is and
    /// its content (from the disc in that drive now) and exits with FAKE_EXIT=N, else 0; a script
    /// (sent with the request) likewise. FAKE_HANG: it runs on until the request's timeout, or
    /// until a cancel request for it comes; others run beside it, except with FAKE_OLD_EXEC=1 in
    /// the environment (a guest of wtl 0.11.0 or older).
    fn exec_loop(&mut self) {
        let many = std::env::var_os("FAKE_OLD_EXEC").is_none();
        // the ones that hang: their id, since when, for how long
        let mut on: Vec<(String, Instant, Duration)> = Vec::new();
        let discs = || -> BTreeMap<String, IsoReader> {
            let cds = CDS.get().map(|c| c.lock().unwrap().clone()).unwrap_or_default();
            cds.values().filter_map(|p| IsoReader::open(p, true).ok()).map(|r| (r.volid.clone(), r)).collect()
        };
        let Some(cfg) = discs().get("WTL_LAB").and_then(|d| d.read("LAB/lab.json")).and_then(|b| serde_json::from_slice::<Value>(b).ok())
        else {
            return;
        };
        if cfg.get("exec").and_then(Value::as_bool) != Some(true) {
            return;
        }
        let machine = s(&cfg, "machine").to_string();
        self.emit(&format!("WTL LAB_EXEC_READY machine={}{}", machine, if many { " many=1" } else { "" }));
        let mut last = String::new();
        loop {
            std::thread::sleep(Duration::from_millis(100));
            while let Some(i) = on.iter().position(|(_, t0, limit)| t0.elapsed() >= *limit) {
                let (id, t0, _) = on.remove(i);
                self.emit(&format!("WTL LAB_EXEC_DONE id={} machine={} exit=timeout secs={:.1}", id, machine, t0.elapsed().as_secs_f64()));
            }
            let d = discs();
            let Some(req) = d.get("WTLEXEC").and_then(|x| x.read("WTLEXEC.JSON")).and_then(|b| serde_json::from_slice::<Value>(b).ok())
            else {
                continue;
            };
            let id = s(&req, "id").to_string();
            if id.is_empty() || id == last {
                last = id;
                continue;
            }
            let cancel = s(&req, "cancel");
            if !cancel.is_empty() {
                if many {
                    self.emit(&format!("WTL LAB_EXEC_CANCEL id={} machine={}", id, machine));
                }
                if let Some(i) = on.iter().position(|(x, _, _)| x == cancel) {
                    let (x, t0, _) = on.remove(i);
                    self.emit(&format!(
                        "WTL LAB_EXEC_DONE id={} machine={} exit=cancelled secs={:.1}",
                        x,
                        machine,
                        t0.elapsed().as_secs_f64()
                    ));
                }
                last = id;
                continue;
            }
            if !many && !on.is_empty() {
                continue; // it looks for a new request once its program ended
            }
            last = id.clone();
            let (who, path, args) = (s(&req, "as_").to_string(), s(&req, "path").to_string(), s(&req, "args").to_string());
            self.emit(&format!("WTL LAB_EXEC_START id={} machine={} as={} path={}", id, machine, who, wtl_value(&path)));
            let letters = req.get("letters").and_then(Value::as_array).cloned().unwrap_or_default();
            if let Some(l) = letters.iter().filter_map(Value::as_str).find(|l| !d.contains_key(&format!("WTL{}", l))) {
                self.emit(&format!("WTL LAB_EXEC_DONE id={} machine={} exit=launchfail secs=0.1 | mount {}: no disc", id, machine, l));
                continue;
            }
            let builtins = guest_builtins(d.get("WTL_LAB").and_then(|x| x.read("LAB/lab.ps1")));
            let script = s(&req, "script");
            let content = if !script.is_empty() {
                Some(format!("in {}\r\n{}", s(&req, "at"), script).into_bytes())
            } else if path.len() > 3 && path.as_bytes()[1] == b':' {
                d.get(&format!("WTL{}", &path[..1])).and_then(|x| x.read(&path[3..].replace('\\', "/")).map(<[u8]>::to_vec))
            } else {
                match no_drive_program(&path, &builtins) {
                    Ok(c) => Some(c),
                    Err(e) => {
                        self.emit(&format!("WTL LAB_EXEC_DONE id={} machine={} exit=launchfail secs=0.1 | {}", id, machine, e));
                        continue;
                    }
                }
            };
            let Some(content) = content else {
                self.emit(&format!(
                    "WTL LAB_EXEC_DONE id={} machine={} exit=launchfail secs=0.1 | The system cannot find the file specified",
                    id, machine
                ));
                continue;
            };
            let text = String::from_utf8_lossy(&content).into_owned();
            if let Some(disk) = DISK.get() {
                disk_append(disk, &format!("exec.{}", id), &format!("{} {}", path, args));
            }
            let code = text
                .split("FAKE_EXIT=")
                .nth(1)
                .map(|r| r.chars().take_while(|c| c.is_ascii_digit() || *c == '-').collect::<String>())
                .unwrap_or_else(|| "0".into());
            let out = format!(
                "ran {} [{}] as {} on {} (WTL_MACHINE={})\r\n{}{}",
                path,
                args,
                who,
                machine,
                s(&req["env"], "WTL_MACHINE"),
                text,
                show_disk(&text)
            )
            .into_bytes();
            for (seq, chunk) in out.chunks(768).enumerate() {
                self.emit(&format!("WTL OUTPUT stream=x{}out seq={} | {}", id, seq, b64encode(chunk)));
            }
            self.emit(&format!("WTL OUTPUT_END stream=x{}out bytes={} sent={} truncated=0", id, out.len(), out.len()));
            self.emit(&format!("WTL OUTPUT stream=x{}err seq=0 | {}", id, b64encode(b"to stderr\r\n")));
            self.emit(&format!("WTL OUTPUT_END stream=x{}err bytes=11 sent=11 truncated=0", id));
            if text.contains("FAKE_HANG") {
                on.push((id, Instant::now(), Duration::from_secs(req.get("timeout").and_then(Value::as_u64).unwrap_or(600))));
                continue;
            }
            self.emit(&format!("WTL LAB_EXEC_DONE id={} machine={} exit={} secs=0.3", id, machine, code));
        }
    }

    /// Send step N's output OUT as OUTPUT chunks of 768 bytes (then OUTPUT_END with END). With
    /// FAKE_SLOW_OUTPUT in the program (TEXT): one chunk per line, FAKE_SLEEP_MS=N (default
    /// 1000) apart, as a guest sends what a running program writes. With FAKE_STDERR: a
    /// `step<n>err` stream too.
    fn send_step_output(&mut self, n: i64, out: &[u8], text: &str, end: bool) {
        let chunks: Vec<&[u8]> = if text.contains("FAKE_SLOW_OUTPUT") {
            out.split_inclusive(|b| *b == b'\n').flat_map(|l| l.chunks(768)).collect()
        } else {
            out.chunks(768).collect()
        };
        let pause = text
            .split("FAKE_SLEEP_MS=")
            .nth(1)
            .and_then(|r| r.chars().take_while(char::is_ascii_digit).collect::<String>().parse().ok())
            .unwrap_or(1000);
        for (seq, chunk) in chunks.iter().enumerate() {
            if seq > 0 && text.contains("FAKE_SLOW_OUTPUT") {
                std::thread::sleep(Duration::from_millis(pause));
            }
            self.emit(&format!("WTL OUTPUT stream=step{}out seq={} | {}", n, seq, b64encode(chunk)));
        }
        let err: &[u8] = if text.contains("FAKE_STDERR") { b"to stderr\r\n" } else { b"" };
        if !err.is_empty() {
            self.emit(&format!("WTL OUTPUT stream=step{}err seq=0 | {}", n, b64encode(err)));
        }
        if end {
            self.emit(&format!("WTL OUTPUT_END stream=step{}out bytes={} sent={} truncated=0", n, out.len(), out.len()));
            if !err.is_empty() {
                self.emit(&format!("WTL OUTPUT_END stream=step{}err bytes={} sent={} truncated=0", n, err.len(), err.len()));
            }
        }
    }

    /// Run this machine's steps (fmt=multi): mount each disc, run each step, report the exit
    /// the step's script asks for (FAKE_EXIT=N, else 0), with machine= on every event.
    fn run_multi_steps(&mut self, m: &Machine, cfg: &Value, machine: &str) -> Result<(), String> {
        let run = cfg.get("run").cloned().unwrap_or(Value::Null);
        // mounts: each needs a disc labelled WTL<LETTER> (indices > 0)
        let mut discs: BTreeMap<String, IsoReader> = BTreeMap::new();
        for (idx, p) in &m.cds {
            if *idx == 0 {
                continue;
            }
            let r = IsoReader::open(p, true).map_err(|e| e.to_string())?;
            discs.insert(r.volid.clone(), r);
        }
        for mnt in run.get("mounts").and_then(Value::as_array).into_iter().flatten() {
            let letter = s(mnt, "letter");
            if !discs.contains_key(&format!("WTL{}", letter)) {
                return Err(format!("{}: mount {}: no disc labelled WTL{}", machine, letter, letter));
            }
            self.emit(&format!("WTL LAB_MOUNT machine={} letter={} host={}", machine, letter, wtl_value(s(mnt, "host"))));
        }
        let steps = run.get("steps").and_then(Value::as_array).cloned().unwrap_or_default();
        for st in steps {
            let n = st.get("n").and_then(Value::as_i64).unwrap_or(0);
            // the host writes the key as "as_" (serde rename) -> fall back to "as"
            let who = if !s(&st, "as_").is_empty() { s(&st, "as_") } else { s(&st, "as") }.to_string();
            let path = s(&st, "path").to_string();
            let script = wtl_value(&path);
            // the step's start, before its program is looked up (as lab.ps1); an old guest
            // (FAKE_NO_STEP_START) does not send it
            if std::env::var_os("FAKE_NO_STEP_START").is_none() {
                let wait = st.get("wait").and_then(Value::as_i64).unwrap_or(60);
                self.emit(&format!("WTL LAB_STEP_START machine={} as={} n={} script={} timeout={}", machine, who, n, script, wait));
            }
            // a path with a drive, else a cmd built-in or a program on the PATH (no drive)
            let drive = path.len() > 2 && path.as_bytes()[1] == b':';
            let content: Option<Vec<u8>> = if !drive {
                let builtins = guest_builtins(
                    control_disc(m).and_then(|c| IsoReader::open(&c, true).ok()).as_ref().and_then(|i| i.read("LAB/lab.ps1")),
                );
                match no_drive_program(&path, &builtins) {
                    Ok(c) => Some(c),
                    Err(e) => {
                        self.emit(&format!(
                            "WTL LAB_STEP machine={} as={} n={} script={} exit=launchfail | {}",
                            machine, who, n, script, e
                        ));
                        continue;
                    }
                }
            } else if &path[..1] == "C" {
                Some(b"(a C: program)".to_vec())
            } else {
                discs.get(&format!("WTL{}", &path[..1])).and_then(|d| d.read(&path[3..].replace('\\', "/")).map(<[u8]>::to_vec))
            };
            let Some(content) = content else {
                self.emit(&format!(
                    "WTL LAB_STEP machine={} as={} n={} script={} exit=launchfail | The system cannot find the file specified",
                    machine, who, n, script
                ));
                continue;
            };
            let text = String::from_utf8_lossy(&content).into_owned();
            let out = format!("ran {} as {} on {}\r\n{}{}", path, who, machine, text, show_disk(&text)).into_bytes();
            if text.contains("FAKE_HANG") {
                // what the program wrote before it hung is sent; its end never comes
                self.send_step_output(n, &out, &text, false);
                return Ok(());
            }
            if text.contains("FAKE_CRASH") {
                std::thread::sleep(Duration::from_millis(1500));
                fake_exit(1);
            }
            if text.contains("FAKE_LAB_FAIL") {
                return Err(format!("{}: step {} blew up (line 42)", machine, n));
            }
            if text.contains("FAKE_REBOOT_ONCE") && DISK.get().is_some_and(|d| !disk_content(d).contains_key("fake.rebooted")) {
                // half of its output (the last line not ended), then the machine reboots and
                // its guest runs every step again
                let half = &out[..out.len() - 3];
                for (seq, chunk) in half.chunks(16).enumerate() {
                    self.emit(&format!("WTL OUTPUT stream=step{}out seq={} | {}", n, seq, b64encode(chunk)));
                }
                if let Some(d) = DISK.get() {
                    disk_append(d, "fake.rebooted", "1");
                }
                self.emit("WTL LAB_REBOOT | the step rebooted the machine");
                self.raw("garbage after reboot \u{0}\r\n");
                self.emit(&format!("WTL AGENT_START os=fake build=17763 machine={}", machine));
                self.emit(&format!("WTL LAB_CLIENT_READY machine={}", machine));
                return self.run_multi_steps(m, cfg, machine);
            }
            let code = text
                .split("FAKE_EXIT=")
                .nth(1)
                .map(|r| r.chars().take_while(|c| c.is_ascii_digit() || *c == '-').collect::<String>())
                .unwrap_or_else(|| "0".into());
            self.send_step_output(n, &out, &text, true);
            self.emit(&format!("WTL LAB_STEP machine={} as={} n={} script={} exit={} secs=0.4", machine, who, n, script, code));
        }
        self.emit(&format!(
            "WTL LAB_RUN_DONE machine={} steps={}",
            machine,
            run.get("steps").and_then(Value::as_array).map(|a| a.len()).unwrap_or(0)
        ));
        Ok(())
    }
}

// =====================================================================================
// test driver

struct Ctx {
    tmp: PathBuf,
    root: PathBuf,
    piddir: PathBuf,
    fake_log: PathBuf,
    failures: Vec<String>,
    filter: Vec<String>,
}

struct Out {
    code: i32,
    /// stdout and stderr together, line by line in the order they came
    text: String,
    /// stdout alone (what a script would capture)
    stdout: String,
}

/// A fake base image: a qcow2 header without a backing file.
fn base_image() -> Vec<u8> {
    wtl::layers::fake_qcow2(None, b"base=image\n")
}

fn free_port() -> u16 {
    std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port()
}

impl Ctx {
    fn new(filter: Vec<String>) -> Ctx {
        let tmp = std::env::temp_dir().join(format!("wtl-fakelab-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let tmp = std::fs::canonicalize(&tmp).unwrap(); // paths below are compared as text
        let root = tmp.join("lab");
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf();
        for d in ["lib", "guest", "labs", "images"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for d in ["app/sub dir", "cfg", "pids"] {
            std::fs::create_dir_all(tmp.join(d)).unwrap();
        }
        for f in ["lib/oslist.conf", "guest/lab.ps1", "guest/labsvc.ps1", "guest/agent.ps1"] {
            std::fs::copy(src.join(f), root.join(f)).unwrap();
        }
        // the OS-specific guest folders (Server 2008 R2: PowerShell 2.0; Server 2003: VBScript)
        // so the control disc gets that OS's own scripts, not the shared ones
        for d in ["guest/2003", "guest/2008"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
            for e in std::fs::read_dir(src.join(d)).unwrap().flatten() {
                if e.path().is_file() {
                    std::fs::copy(e.path(), root.join(d).join(e.file_name())).unwrap();
                }
            }
        }
        // a workgroup single machine on Server 2003 (VBScript guest)
        std::fs::write(
            root.join("labs/solo2003.json"),
            r#"{ "machines": { "WS2003": { "os": "2003", "logon": "tester" } },
  "users": { "tester": { "password": "Test!2026" } } }
"#,
        )
        .unwrap();
        std::fs::write(root.join("images/2003-client.qcow2"), base_image()).unwrap();
        // a workgroup single machine on an imported-VHD OS (Server 2008 R2)
        std::fs::write(
            root.join("labs/solo2008.json"),
            r#"{ "machines": { "WS2008": { "os": "2008", "logon": "tester" } },
  "users": { "tester": { "password": "Test!2026" } } }
"#,
        )
        .unwrap();
        // an AD lab that (wrongly) puts a 2008 R2 member in a domain: wtl must refuse it
        std::fs::write(
            root.join("labs/ad2008.json"),
            format!(
                r#"{{ "domain": "lab.local", "netbios": "LAB", "network": {{ "subnet": "10.77.94", "lan_port": {port} }},
  "machines": {{ "DC": {{ "os": "2019", "role": "dc" }}, "M": {{ "os": "2008", "logon": "tester" }} }},
  "users": {{ "tester": {{ "password": "Test!2026" }} }} }}
"#,
                port = free_port()
            ),
        )
        .unwrap();
        // a fake base image for the 2008 workgroup run (the VHD import path is not exercised by
        // the fake builder; the real convert+virt-customize is covered by build.rs itself)
        std::fs::write(root.join("images/2008-client.qcow2"), base_image()).unwrap();
        // a 3-machine JSON lab: 2019 DC + a 2019 member + a win11 (UEFI) member
        let tri = format!(
            r#"{{
  "domain": "lab.local", "netbios": "LAB", "admin_password": "WinTest!2026",
  "network": {{ "subnet": "10.77.98", "lan_port": {port} }},
  "machines": {{
    "DC": {{ "os": "2019", "role": "dc" }},
    "CL1": {{ "os": "2019", "logon": "student1" }},
    "CL2": {{ "os": "win11", "logon": "student2", "cpus": 4 }}
  }},
  "users": {{
    "student1": {{ "password": "Pupil!2026", "groups": ["Students"] }},
    "student2": {{ "password": "Pupil!2026", "groups": ["Students"] }},
    "teacher":  {{ "password": "Teach!2026", "groups": ["Teachers"] }}
  }}
}}
"#,
            port = free_port()
        );
        std::fs::write(root.join("labs/tri.json"), tri).unwrap();
        // a JSON lab whose base images do not exist yet: the runner installs them with
        // `wtl build-image` (here a fake that writes the image and logs its arguments)
        let fresh = format!(
            r#"{{
  "domain": "lab.local", "netbios": "LAB", "admin_password": "WinTest!2026",
  "network": {{ "subnet": "10.77.97", "lan_port": {port} }},
  "machines": {{
    "DC": {{ "os": "2016", "role": "dc" }},
    "A": {{ "os": "2016", "logon": "s1" }},
    "B": {{ "os": "2016", "logon": "s2" }}
  }},
  "users": {{ "s1": {{ "password": "Pupil!2026" }}, "s2": {{ "password": "Pupil!2026" }} }}
}}
"#,
            port = free_port()
        );
        std::fs::write(root.join("labs/fresh.json"), fresh).unwrap();
        // a roles lab: DC (ad-ds + dhcp) + a CA server (ad-cs + iis + a feature + setup scripts)
        // + a plain member. Exercises the build-time "configure" phase and setup staging.
        let roles = format!(
            r#"{{
  "domain": "pki.test", "netbios": "PKI",
  "network": {{ "subnet": "10.77.95", "lan_port": {port} }},
  "machines": {{
    "DC": {{ "os": "2019", "roles": ["ad-ds", "dhcp"], "dhcp": {{ "range": ".100-.199" }} }},
    "CA": {{ "os": "2019", "roles": ["ad-cs", "iis"], "features": ["Telnet-Client"],
            "ad_cs": {{ "ca_name": "PKI-ROOT-CA" }},
            "setup": [ {{ "run": "./setup/first.ps1" }}, {{ "run": "setup/second.bat", "as": "operator" }} ] }},
    "CL": {{ "os": "2019", "logon": "operator" }}
  }},
  "users": {{ "operator": {{ "password": "Oper!2026", "groups": ["Domain Admins"] }} }}
}}
"#,
            port = free_port()
        );
        std::fs::write(root.join("labs/roles.json"), roles).unwrap();
        std::fs::create_dir_all(root.join("labs/setup")).unwrap();
        std::fs::write(root.join("labs/setup/first.ps1"), "Write-Host configuring\r\n").unwrap();
        std::fs::write(root.join("labs/setup/second.bat"), "@echo off\r\necho step two\r\n").unwrap();
        // workgroup mode: one machine, local users, no lab LAN
        std::fs::write(
            root.join("labs/solo.json"),
            r#"{ "machines": { "WS1": { "os": "2019", "logon": "tester" } },
  "users": { "tester": { "password": "Test!2026" }, "admin2": { "password": "Second!2026", "groups": ["Administrators"] } } }
"#,
        )
        .unwrap();
        // mixed CPUs: an x64 Server DC + a Windows 11 on Arm member
        std::fs::write(
            root.join("labs/armmix.json"),
            r#"{ "domain": "lab.local", "netbios": "LAB", "network": { "subnet": "10.77.125", "lan_port": 47125 },
  "machines": { "DC1": { "os": "2019", "role": "dc" }, "ARM1": { "os": "win11-arm64", "logon": "student" } },
  "users": { "student": { "password": "Pupil!2026" } } }
"#,
        )
        .unwrap();
        // a lab carried by a project, outside win-test-lab: a 2016 DC (any Server may be the
        // DC) + a 2019 member server, referred to by path from the project's run file
        let proj = tmp.join("proj/wintest");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("lab.json"),
            format!(
                r#"{{ "domain": "corp.test", "netbios": "CORP",
  "network": {{ "subnet": "10.77.96", "lan_port": {port} }},
  "machines": {{ "DC1": {{ "os": "2012", "role": "dc" }}, "SRV1": {{ "os": "2019" }} }} }}
"#,
                port = free_port()
            ),
        )
        .unwrap();
        std::fs::write(proj.join("smoke.ps1"), "Write-Host smoke\r\nFAKE_EXIT=0\r\n").unwrap();
        // the project's build output, mounted as a second drive the scripts read from
        std::fs::create_dir_all(tmp.join("proj/build")).unwrap();
        std::fs::write(tmp.join("proj/build/app.exe"), "MZ app\r\n").unwrap();
        std::fs::write(
            proj.join("run.json"),
            r#"{ "lab": "./lab.json", "mount": { "X": ".", "Y": "../build" },
  "steps": [ { "on": "SRV1", "as": "system", "run": "X:/smoke.ps1" }, { "on": "DC1", "as": "system", "run": "X:/smoke.ps1" } ] }
"#,
        )
        .unwrap();
        std::fs::write(root.join("images/2012-dc.qcow2"), base_image()).unwrap();
        let fake_build = "#!/bin/sh\n\
             # fake image builder (WTL_BUILDER): --os OS --name NAME --computer-name CN [--updates] [--show]\n\
             echo \"$*\" >> \"$WTL_IMAGES_DIR/build-calls.log\"\n\
             echo \"installing $2 into $4.qcow2\"\n\
             printf 'QFI\\373\\000\\000\\000\\003\\000\\000\\000\\000\\000\\000\\000\\000\\000\\000\\000\\000fake base image\\n' > \"$WTL_IMAGES_DIR/$4.qcow2\"\n";
        std::fs::write(tmp.join("fake-build-image"), fake_build).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(tmp.join("fake-build-image"), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        for img in ["2019-dc", "2019-client", "win11-dc", "win11-client", "win11-arm64-client"] {
            std::fs::write(root.join(format!("images/{}.qcow2", img)), base_image()).unwrap();
        }
        std::fs::write(tmp.join("OVMF_CODE.fd"), "code").unwrap();
        std::fs::write(tmp.join("OVMF_VARS.fd"), "vars").unwrap();
        // the program folder a config mounts
        let app = tmp.join("app");
        std::fs::write(app.join("setup.bat"), "@echo off\r\necho installing\r\nFAKE_EXIT=0\r\n").unwrap();
        std::fs::write(app.join("smoke.exe"), "MZ fake smoke.exe\r\n").unwrap();
        std::fs::write(app.join("fail.bat"), "exit /b 3\r\nFAKE_EXIT=3\r\n").unwrap();
        std::fs::write(app.join("labfail.bat"), "FAKE_LAB_FAIL\r\n").unwrap();
        std::fs::write(app.join("hang.bat"), "FAKE_HANG\r\n").unwrap();
        std::fs::write(app.join("crash.bat"), "FAKE_CRASH\r\n").unwrap();
        std::fs::write(app.join("sub dir/Long Name Script.ps1"), "Write-Host hi\r\n").unwrap();
        Ctx { piddir: tmp.join("pids"), fake_log: tmp.join("fake-argv.log"), tmp, root, failures: Vec::new(), filter }
    }

    fn cfg(&self, name: &str, text: &str) -> String {
        let p = self.tmp.join("cfg").join(name);
        std::fs::write(&p, text).unwrap();
        p.to_string_lossy().into_owned()
    }

    fn state(&self, lab: &str) -> PathBuf {
        self.root.join("labs/state").join(lab)
    }

    /// Run `wtl ARGS` with the fake QEMU; stdout+stderr combined.
    fn lab(&self, args: &[&str], env: &[(&str, &str)]) -> Out {
        let mut child = self.spawn_lab(args, env);
        let text = Arc::new(Mutex::new(String::new()));
        let stdout = Arc::new(Mutex::new(String::new()));
        let pump = |r: Box<dyn std::io::Read + Send>, also: Option<Arc<Mutex<String>>>| {
            let text = text.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(r).split(b'\n').map_while(Result::ok) {
                    let line = format!("{}\n", String::from_utf8_lossy(&line));
                    text.lock().unwrap().push_str(&line);
                    if let Some(a) = &also {
                        a.lock().unwrap().push_str(&line);
                    }
                }
            })
        };
        let t1 = pump(Box::new(child.stdout.take().unwrap()), Some(stdout.clone()));
        let t2 = pump(Box::new(child.stderr.take().unwrap()), None);
        let end = Instant::now() + Duration::from_secs(120);
        let code = loop {
            if let Some(st) = child.try_wait().unwrap() {
                break st.code().unwrap_or(-1);
            }
            if Instant::now() > end {
                let _ = child.kill();
                let _ = child.wait();
                break -999;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        // a VM the command started in the background keeps the pipes open: wait a moment, no more
        let wait_end = Instant::now() + Duration::from_secs(2);
        while !(t1.is_finished() && t2.is_finished()) && Instant::now() < wait_end {
            std::thread::sleep(Duration::from_millis(20));
        }
        let text = text.lock().unwrap().clone();
        let stdout = stdout.lock().unwrap().clone();
        Out { code, text, stdout }
    }

    /// `wtl ARGS` started with the test's environment, stdout and stderr piped.
    fn spawn_lab(&self, args: &[&str], env: &[(&str, &str)]) -> std::process::Child {
        let me = std::env::current_exe().unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_wtl"));
        cmd.args(args).current_dir(self.tmp.join("cfg"));
        for (k, _) in std::env::vars_os() {
            let ks = k.to_string_lossy();
            if ks.starts_with("WTL_") || ks.starts_with("FAKE_") {
                cmd.env_remove(&k);
            }
        }
        cmd.env("WTL_HOME", &self.root)
            .env("WTL_IMAGES_DIR", self.root.join("images"))
            .env("WTL_QEMU", &me)
            .env("WTL_QEMU_IMG", &me)
            .env("WTL_NO_KVM", "1")
            .env("WTL_TEST_FAST", "1")
            .env("WTL_OVMF_CODE", self.tmp.join("OVMF_CODE.fd"))
            .env("WTL_OVMF_VARS", self.tmp.join("OVMF_VARS.fd"))
            .env("WTL_AAVMF_CODE", self.tmp.join("OVMF_CODE.fd"))
            .env("WTL_AAVMF_VARS", self.tmp.join("OVMF_VARS.fd"))
            .env("WTL_QEMU_ARM64", &me)
            .env("WTL_BUILDER", self.tmp.join("fake-build-image"))
            .env("FAKE_PIDDIR", &self.piddir)
            .env("FAKE_LOG", &self.fake_log);
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        cmd.spawn().unwrap()
    }

    fn live_fakes(&self) -> Vec<String> {
        let mut v = Vec::new();
        for e in std::fs::read_dir(&self.piddir).unwrap().flatten() {
            let pid = e.file_name().to_string_lossy().into_owned();
            // an exited fake may be a zombie for a moment until init reaps it
            let alive = |p: &str| p.parse().is_ok_and(wtl::sys::pid_alive);
            if alive(&pid) {
                std::thread::sleep(Duration::from_millis(300));
                if alive(&pid) {
                    v.push(format!("{} ({})", pid, std::fs::read_to_string(e.path()).unwrap_or_default()));
                }
            }
        }
        v
    }

    fn kill_fakes(&self) {
        for e in std::fs::read_dir(&self.piddir).unwrap().flatten() {
            if let Ok(pid) = e.file_name().to_string_lossy().parse() {
                wtl::sys::kill_hard(pid);
            }
            let _ = std::fs::remove_file(e.path());
        }
    }

    fn want(&self, name: &str) -> bool {
        self.filter.is_empty() || self.filter.iter().any(|f| name.contains(f.as_str()))
    }
}

/// Collects the problems of one scenario.
struct Check<'a> {
    name: &'a str,
    problems: Vec<String>,
}

impl Check<'_> {
    fn ok(&mut self, cond: bool, what: impl Into<String>) {
        if !cond {
            self.problems.push(what.into());
        }
    }

    fn code(&mut self, o: &Out, want: i32) {
        self.ok(o.code == want, format!("exit {} (want {})", o.code, want));
    }

    fn has(&mut self, o: &Out, needle: &str) {
        self.ok(o.text.contains(needle), format!("output lacks {:?}", needle));
    }

    fn lacks(&mut self, o: &Out, needle: &str) {
        self.ok(!o.text.contains(needle), format!("output has {:?}", needle));
    }

    fn file(&mut self, p: &Path) {
        self.ok(p.exists(), format!("missing {}", p.display()));
    }

    fn no_file(&mut self, p: &Path) {
        self.ok(!p.exists(), format!("should not exist: {}", p.display()));
    }

    /// `p` is a qcow2 image backed by `want`.
    fn backing(&mut self, p: &Path, want: &Path) {
        let got = wtl::layers::backing_of(p);
        self.ok(
            matches!(&got, Ok(Some(b)) if b == want),
            format!("{}: backing file {:?} (want {})", p.display(), got.map_err(|e| e.to_string()), want.display()),
        );
    }

    fn content(&mut self, p: &Path, want: &[u8]) {
        let got = std::fs::read(p).unwrap_or_default();
        self.ok(got == want, format!("{}: {:?} (want {:?})", p.display(), String::from_utf8_lossy(&got), String::from_utf8_lossy(want)));
    }
}

fn driver(args: &[String]) -> i32 {
    if !cfg!(unix) {
        println!("fake_lab: skipped (the fake QEMU serves QMP on a unix socket)");
        return 0;
    }
    let filter: Vec<String> = args.iter().filter(|a| !a.starts_with('-')).cloned().collect();
    let mut cx = Ctx::new(filter);
    let mut out_of: Vec<(String, Out)> = Vec::new();
    let mut ran = 0;
    // a scenario gets the test tree, a checker, and the outputs of the `wtl` runs it makes
    // (printed when it fails)
    #[allow(clippy::type_complexity)]
    let mut scenario = |cx: &mut Ctx, name: &str, f: &dyn Fn(&Ctx, &mut Check, &mut Vec<(String, Out)>)| {
        if !cx.want(name) {
            return;
        }
        ran += 1;
        let t0 = Instant::now();
        let mut c = Check { name, problems: Vec::new() };
        out_of.clear();
        f(cx, &mut c, &mut out_of);
        let secs = t0.elapsed().as_secs_f64();
        if c.problems.is_empty() {
            println!("PASS {:<58} {:5.1}s", c.name, secs);
        } else {
            println!("FAIL {:<58} {:5.1}s", c.name, secs);
            for p in &c.problems {
                println!("     - {}", p);
            }
            for (label, o) in out_of.iter() {
                println!("     --- {} (exit {}) ---", label, o.code);
                for l in o.text.lines() {
                    println!("     | {}", l);
                }
            }
            cx.failures.push(c.name.to_string());
        }
    };
    let run = |cx: &Ctx, outs: &mut Vec<(String, Out)>, args: &[&str], env: &[(&str, &str)]| -> usize {
        outs.push((format!("wtl {}", args.join(" ")), cx.lab(args, env)));
        outs.len() - 1
    };

    include!("fake_lab/basics.rs");
    include!("fake_lab/lifecycle.rs");
    include!("fake_lab/exec_and_os.rs");
    include!("fake_lab/labfiles_roles.rs");
    include!("fake_lab/copies.rs");
    include!("fake_lab/renames.rs");
    include!("fake_lab/legacy_upgrade.rs");
    include!("fake_lab/layers_state.rs");
    include!("fake_lab/results_expiry.rs");
    include!("fake_lab/fix_engine.rs");
    include!("fake_lab/fix_cli.rs");
    include!("fake_lab/fix_runner.rs");
    include!("fake_lab/coverage.rs");
    include!("fake_lab/fix2_swap.rs");
    include!("fake_lab/fix2_state.rs");
    include!("fake_lab/mcp.rs");
    include!("fake_lab/progress.rs");
    include!("fake_lab/jobs.rs");

    let leaks = cx.live_fakes();
    if !leaks.is_empty() {
        println!("FAIL fake QEMUs left running: {:?}", leaks);
        cx.failures.push("leaks".into());
    }
    cx.kill_fakes();
    println!();
    if cx.failures.is_empty() {
        println!("fake_lab: {} scenarios passed", ran);
        let _ = std::fs::remove_dir_all(&cx.tmp);
        0
    } else {
        println!("fake_lab: {} of {} scenarios failed (temp dir kept: {})", cx.failures.len(), ran, cx.tmp.display());
        1
    }
}
