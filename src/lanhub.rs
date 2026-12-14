//! The lab LAN where QEMU has no multicast: a small Ethernet hub in `wtl` itself.
//!
//! On Linux and macOS every VM of a lab joins one UDP multicast group on loopback (`-netdev
//! dgram`). QEMU for Windows cannot: it binds its socket to the multicast address, which
//! Windows refuses ("can't bind ip=239.77.30.1 to socket"). There each VM connects over
//! loopback TCP to this hub instead (`-netdev stream,server=off`, port `network.lan_port`),
//! and the hub sends every Ethernet frame it gets from one VM to all the others, as the
//! multicast group does. `WTL_LAN=hub` uses it on any host.
//!
//! The hub is a process of its own (`wtl tool lan-hub --port P`), so like the VMs it outlives
//! the `wtl` that started it (`wtl up`). `wtl` starts it before a lab's VMs ([`ensure`]) and
//! stops it once they are off ([`stop`]); left with no VM connected it exits by itself after a
//! while (`--idle-min`).
//!
//! The wire format is QEMU's stream netdev's: a 4-byte big-endian length, then the frame. A VM
//! that does not take its frames now (its NIC not up yet, the VM paused) loses them, as on a
//! real switch port: the hub never waits on one VM.

use crate::sys;
use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::io::{BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The largest frame QEMU sends or takes on a stream netdev (its NET_BUFSIZE, 4096 + 65536).
const MAX_FRAME: usize = 4096 + 65536;
/// Frames waiting for one VM; more than that and the hub drops new ones for it.
const QUEUE: usize = 256;
/// The hub's pid and port, in the lab's state folder.
const PIDFILE: &str = "lan-hub.pid";
/// Its output, in the lab's state folder.
const LOGFILE: &str = "lan-hub.log";
/// On Windows, the copy of `wtl` it runs as, in the lab's state folder (see [`hub_exe`]).
const HUB_EXE: &str = "lan-hub.exe";

/// `wtl tool lan-hub --port P`
#[derive(clap::Args, Debug)]
#[command(
    about = "The lab LAN for QEMU without multicast (Windows): a hub on 127.0.0.1:PORT that forwards every frame one VM sends to all others",
    after_help = "VMs connect with -netdev stream,server=off,addr.type=inet,addr.host=127.0.0.1,addr.port=PORT. `wtl` starts and stops it itself."
)]
pub struct Cli {
    /// the loopback TCP port the VMs connect to (the lab's network.lan_port)
    #[arg(long)]
    pub port: u16,
    /// exit after this many minutes with no VM connected (0: never)
    #[arg(long, value_name = "M", default_value_t = 10)]
    pub idle_min: u64,
}

pub fn cli(a: &Cli) -> Result<()> {
    let l = listen(a.port)?;
    note(&ready_line(a.port, std::process::id()));
    serve(l, (a.idle_min > 0).then(|| Duration::from_secs(a.idle_min * 60)))
}

/// What the hub logs once it listens: [`ensure`] waits for it (that the port answers does not
/// tell our hub from another program on it).
fn ready_line(port: u16, pid: u32) -> String {
    format!("lab LAN hub on 127.0.0.1:{} (pid {})", port, pid)
}

/// The hub's listening socket on 127.0.0.1:PORT.
pub fn listen(port: u16) -> Result<TcpListener> {
    TcpListener::bind(("127.0.0.1", port)).with_context(|| {
        format!("cannot listen on 127.0.0.1:{} (another lab or program uses that port: give the lab another network.lan_port)", port)
    })
}

fn note(msg: &str) {
    eprintln!("[{}] {}", chrono::Local::now().format("%H:%M:%S"), msg);
}

/// One VM's side of the hub: where its frames go, and how many it lost.
struct Port {
    tx: SyncSender<Arc<[u8]>>,
    dropped: Arc<AtomicU64>,
}

#[derive(Default)]
struct Hub {
    ports: Mutex<HashMap<u64, Port>>,
    /// since when no VM is connected (None: some are), for the idle exit
    empty_since: Mutex<Option<Instant>>,
}

impl Hub {
    fn join(&self, id: u64, port: Port) {
        lock(&self.ports).insert(id, port);
        *lock(&self.empty_since) = None;
    }

    fn leave(&self, id: u64) {
        let mut ports = lock(&self.ports);
        ports.remove(&id);
        if ports.is_empty() {
            *lock(&self.empty_since) = Some(Instant::now());
        }
    }

    /// Queue FRAME (length prefix included) for every VM but the one it came from.
    fn flood(&self, from: u64, frame: &Arc<[u8]>) {
        for (id, p) in lock(&self.ports).iter() {
            if *id != from {
                if let Err(TrySendError::Full(_)) = p.tx.try_send(frame.clone()) {
                    p.dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    fn idle_for(&self) -> Option<Duration> {
        lock(&self.empty_since).map(|t| t.elapsed())
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Forward frames between the VMs that connect to LISTENER, for ever; with IDLE, exit the
/// process once no VM has been connected for that long.
pub fn serve(listener: TcpListener, idle: Option<Duration>) -> Result<()> {
    let hub = Arc::new(Hub::default());
    *lock(&hub.empty_since) = Some(Instant::now());
    if let Some(idle) = idle {
        let h = hub.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(5).min(idle));
            if h.idle_for().is_some_and(|t| t >= idle) {
                note(&format!("no VM connected for {} s: exiting", idle.as_secs()));
                std::process::exit(0);
            }
        });
    }
    let mut next = 0u64;
    for conn in listener.incoming() {
        match conn {
            Ok(s) => {
                next += 1;
                let (h, id) = (hub.clone(), next);
                std::thread::spawn(move || port(&h, id, s));
            }
            Err(e) => note(&format!("accept: {}", e)),
        }
    }
    Ok(())
}

/// One VM's connection: read its frames and flood them; a writer thread sends it everyone
/// else's.
fn port(hub: &Hub, id: u64, s: TcpStream) {
    let peer = s.peer_addr().map(|a| a.to_string()).unwrap_or_else(|_| "?".into());
    let _ = s.set_nodelay(true);
    let Ok(mut w) = s.try_clone() else { return };
    let (tx, rx) = sync_channel::<Arc<[u8]>>(QUEUE);
    let dropped = Arc::new(AtomicU64::new(0));
    hub.join(id, Port { tx, dropped: dropped.clone() });
    let writer = std::thread::spawn(move || {
        let mut sent = 0u64;
        for f in rx {
            if w.write_all(&f).is_err() {
                // the reader below sees the socket end and takes the port off the hub
                let _ = w.shutdown(Shutdown::Both);
                break;
            }
            sent += 1;
        }
        sent
    });
    let mut r = BufReader::with_capacity(64 * 1024, &s);
    let mut got = 0u64;
    let why = loop {
        let mut len = [0u8; 4];
        if let Err(e) = r.read_exact(&mut len) {
            use std::io::ErrorKind::*;
            // a QEMU that quits or is killed (Windows resets the connection then)
            break if matches!(e.kind(), UnexpectedEof | ConnectionReset | ConnectionAborted) {
                "closed".to_string()
            } else {
                e.to_string()
            };
        }
        let n = u32::from_be_bytes(len) as usize;
        if n == 0 || n > MAX_FRAME {
            break format!("bad frame length {} (not a QEMU stream netdev?)", n);
        }
        let mut f = vec![0u8; 4 + n];
        f[..4].copy_from_slice(&len);
        if let Err(e) = r.read_exact(&mut f[4..]) {
            break e.to_string();
        }
        got += 1;
        if got == 1 && n >= 12 {
            let mac: Vec<String> = f[10..16].iter().map(|b| format!("{:02x}", b)).collect();
            note(&format!("VM {} ({}) is on the LAN: MAC {}", id, peer, mac.join(":")));
        }
        hub.flood(id, &f.into());
    };
    hub.leave(id);
    let _ = s.shutdown(Shutdown::Both);
    let sent = writer.join().unwrap_or(0);
    // a connection that never sent a frame is `wtl` checking that the hub is up
    if got > 0 {
        let lost = dropped.load(Ordering::Relaxed);
        note(&format!("VM {} ({}) left ({}): {} frames from it, {} to it, {} dropped", id, peer, why, got, sent, lost));
    }
}

fn answers(port: u16) -> bool {
    TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_secs(2)).is_ok()
}

/// The pid and port of the hub of the lab whose state folder is STATE, as [`ensure`] wrote them.
fn read_pidfile(state: &Path) -> Option<(u32, u16)> {
    let t = std::fs::read_to_string(state.join(PIDFILE)).ok()?;
    let mut it = t.split_whitespace();
    Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
}

/// Make sure the lab whose state folder is STATE has its hub on 127.0.0.1:PORT: the one its
/// pid file names if that is still up, else a new one (`wtl tool lan-hub`, in the background,
/// its output in `lan-hub.log`). Returns once the hub listens.
pub fn ensure(state: &Path, port: u16) -> Result<()> {
    if let Some((pid, p)) = read_pidfile(state) {
        if is_hub(pid, p) {
            if p == port {
                return Ok(());
            }
            // the lab file got another lan_port
            stop(state);
        }
    }
    let exe = hub_exe(state)?;
    let logf = state.join(LOGFILE);
    let out = std::fs::File::create(&logf).with_context(|| format!("cannot write {}", logf.display()))?;
    let err = out.try_clone()?;
    let mut cmd = Command::new(&exe);
    cmd.args(["tool", "lan-hub", "--port", &port.to_string()]).stdin(Stdio::null()).stdout(out).stderr(err);
    let pid = sys::spawn_detached(&mut cmd).with_context(|| format!("cannot run {} tool lan-hub", exe.display()))?;
    std::fs::write(state.join(PIDFILE), format!("{} {}\n", pid, port)).with_context(|| format!("cannot write {}", PIDFILE))?;
    let ready = ready_line(port, pid);
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(10) {
        let log = std::fs::read_to_string(&logf).unwrap_or_default();
        if log.contains(&ready) {
            return Ok(());
        }
        if !sys::pid_alive(pid) {
            let _ = std::fs::remove_file(state.join(PIDFILE));
            let log = std::fs::read_to_string(&logf).unwrap_or(log);
            bail!("the lab LAN hub did not start: {}", log.trim());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    bail!("the lab LAN hub (pid {}) did not start listening on 127.0.0.1:{} ({})", pid, port, logf.display())
}

/// The program the hub runs as: this `wtl`. On Windows a copy of it in the lab's state folder,
/// since Windows cannot replace a program file while it runs, and the hub runs as long as the
/// lab: `cargo install` / `cargo build` of `wtl` would fail all that time.
fn hub_exe(state: &Path) -> Result<std::path::PathBuf> {
    let exe = std::env::current_exe().context("cannot find the wtl program to start the lab LAN hub")?;
    if !cfg!(windows) {
        return Ok(exe);
    }
    let copy = state.join(HUB_EXE);
    match std::fs::copy(&exe, &copy) {
        Ok(_) => Ok(copy),
        // still held by an earlier hub nobody knows of: use wtl itself
        Err(_) => Ok(exe),
    }
}

/// Whether the hub of a pid file is still up: its process alive and its port taking
/// connections. A hub that exited by itself (`--idle-min`) leaves its pid file behind, and
/// Windows soon gives the pid to another process, which must not be taken for the hub.
fn is_hub(pid: u32, port: u16) -> bool {
    sys::pid_alive(pid) && answers(port)
}

/// Stop the hub of the lab whose state folder is STATE, if it has one (its VMs are off).
pub fn stop(state: &Path) {
    if let Some((pid, port)) = read_pidfile(state) {
        if is_hub(pid, port) {
            sys::terminate(pid);
            let t = Instant::now();
            while sys::pid_alive(pid) && t.elapsed() < Duration::from_secs(3) {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    let _ = std::fs::remove_file(state.join(PIDFILE));
    // Windows lets go of a program file a moment after its process has ended
    let exe = state.join(HUB_EXE);
    let t = Instant::now();
    while exe.exists() && std::fs::remove_file(&exe).is_err() && t.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(payload: &[u8]) -> Vec<u8> {
        let mut f = (payload.len() as u32).to_be_bytes().to_vec();
        f.extend_from_slice(payload);
        f
    }

    fn read_frame(s: &mut TcpStream) -> std::io::Result<Vec<u8>> {
        let mut len = [0u8; 4];
        s.read_exact(&mut len)?;
        let mut f = vec![0u8; u32::from_be_bytes(len) as usize];
        s.read_exact(&mut f)?;
        Ok(f)
    }

    /// An Ethernet frame from MAC 52:54:00:4c:41:SRC.
    fn eth(src: u8, body: &[u8]) -> Vec<u8> {
        let mut f = vec![0xff; 6];
        f.extend_from_slice(&[0x52, 0x54, 0x00, 0x4c, 0x41, src, 0x08, 0x00]);
        f.extend_from_slice(body);
        f
    }

    fn hub() -> u16 {
        let l = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || serve(l, None));
        port
    }

    fn vm(port: u16) -> TcpStream {
        let s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s
    }

    /// A frame from one VM reaches every other VM, not the sender; the length prefix is kept.
    #[test]
    fn floods_to_the_others() {
        let port = hub();
        let (mut a, mut b, mut c) = (vm(port), vm(port), vm(port));
        std::thread::sleep(Duration::from_millis(200)); // all three joined
        let f = eth(0x10, b"hello from the DC");
        a.write_all(&frame(&f)).unwrap();
        assert_eq!(read_frame(&mut b).unwrap(), f);
        assert_eq!(read_frame(&mut c).unwrap(), f);
        // two frames in one write, and a big one
        let (g, h) = (eth(0x11, b"from CL1"), eth(0x11, &[7u8; 9000]));
        let mut both = frame(&g);
        both.extend(frame(&h));
        b.write_all(&both).unwrap();
        assert_eq!(read_frame(&mut a).unwrap(), g);
        assert_eq!(read_frame(&mut a).unwrap(), h);
        assert_eq!(read_frame(&mut c).unwrap(), g);
        assert_eq!(read_frame(&mut c).unwrap(), h);
        // a sees nothing of its own
        a.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
        let mut one = [0u8; 1];
        assert!(a.read(&mut one).is_err(), "the sender got its own frame back");
    }

    /// A VM that leaves is off the hub; one that sends garbage is cut off; the rest go on.
    #[test]
    fn leavers_and_garbage() {
        let port = hub();
        let (mut a, mut b) = (vm(port), vm(port));
        let c = vm(port);
        let mut bad = vm(port);
        std::thread::sleep(Duration::from_millis(200));
        drop(c);
        bad.write_all(&u32::MAX.to_be_bytes()).unwrap();
        let mut rest = Vec::new();
        assert!(matches!(bad.read_to_end(&mut rest), Ok(0)), "a bad frame length must close the connection");
        std::thread::sleep(Duration::from_millis(200));
        let f = eth(0x10, b"still here");
        a.write_all(&frame(&f)).unwrap();
        assert_eq!(read_frame(&mut b).unwrap(), f);
    }

    /// The pid file names the hub; stop() of a lab without one is a no-op.
    #[test]
    fn pidfile() {
        let d = std::env::temp_dir().join(format!("wtl-lanhub-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(read_pidfile(&d), None);
        stop(&d);
        std::fs::write(d.join(PIDFILE), "4242 47030\n").unwrap();
        assert_eq!(read_pidfile(&d), Some((4242, 47030)));
        std::fs::write(d.join(PIDFILE), "junk").unwrap();
        assert_eq!(read_pidfile(&d), None);
        // a hub that exited by itself left its pid file, and the pid went to another process
        // (here: this test) that does not listen on the port: stop() must not touch it
        let free = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
        std::fs::write(d.join(PIDFILE), format!("{} {}\n", std::process::id(), free)).unwrap();
        assert!(!is_hub(std::process::id(), free));
        stop(&d);
        assert_eq!(read_pidfile(&d), None, "the stale pid file is gone, and this process still runs");
        let _ = std::fs::remove_dir_all(&d);
    }
}
