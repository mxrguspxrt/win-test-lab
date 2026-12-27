//! Thin copies of a lab (`wtl copy-thin`; "environments" in 0.8.0).
//!
//! A thin copy is a state folder of its own, `<state_dir>/<name>/`, whose saved disks hold only
//! what differs from its original's saved disks, which they are backed by. Inside, it is the
//! same lab (computer names, domain, IPs, CA); it differs by its name, a random id and its own
//! lab LAN port, so copies of one lab run side by side without seeing each other. `env.json` in
//! the folder says what it was made from.
//!
//! A copy made by 0.8.0 (`wtl up LAB --new`, env.json without `format`) is backed by a hard link
//! of its lab's saved disk under `<lab state>/frozen/<0-state id>/`, and keeps working: the
//! backing files of every disk are read from the disks themselves ([`crate::layers`]), never
//! derived from names, so nothing it still reads from is deleted.

use crate::home::Home;
use crate::util;
use anyhow::{anyhow, bail, Context, Result};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// `<state_dir>/<name>/env.json`
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct EnvFile {
    /// 2 once written by this `wtl`; absent (0) in one made by 0.8.0 that was not written since
    #[serde(default, skip_serializing_if = "is_zero")]
    pub format: u32,
    /// the lab's state name (`school`)
    pub lab: String,
    /// the lab file this is an environment of (absolute)
    pub lab_file: PathBuf,
    /// random, made with the environment
    pub id: String,
    #[serde(default)]
    pub note: String,
    pub created_at: String,
    /// 0.8.0 copies only: the id of the lab's 0 state it was made from, and the folder of its
    /// frozen disks
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub zero_id: String,
    #[serde(default, skip_serializing_if = "is_empty_path")]
    pub frozen: PathBuf,
    /// its own lab LAN port (a lab with a `network`)
    #[serde(default)]
    pub lan_port: Option<u16>,
    /// what it was copied from: the lab's state name, or the environment it is a copy of
    /// (`wtl up ENV --new`); empty in an older env.json (= the lab)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub parent: String,
    /// the machines with another Windows computer name than their lab's (`--rename`, or copied
    /// from a renamed parent): machine key -> computer name
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub hostnames: IndexMap<String, String>,
    /// the renames this environment did itself: "pending" while its machines are renamed,
    /// "done", or "failed" (then only status, exec, start, stop, reset and delete act on it; a
    /// reset also repairs a "pending" one whose wtl was killed); absent without any
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rename_state: Option<String>,
    /// while a rename is pending or failed: the computer names before it (key -> name), what
    /// `wtl reset` brings back
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rename_from: Option<IndexMap<String, String>>,
    /// the renames this environment did itself (machine key -> computer name), replayed by
    /// `wtl rebuild`
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub renamed: IndexMap<String, String>,
    /// how long it may go unused before it expires (`30d`), or `never`; absent: never (a copy
    /// made by 0.8.0)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<String>,
    /// when it was last used (RFC 3339, UTC)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used: Option<String>,
    /// when `wtl` warned that it expired (RFC 3339, UTC); it may be deleted 7 days later
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiry_warned_at: Option<String>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn is_empty_path(p: &Path) -> bool {
    p.as_os_str().is_empty()
}

impl EnvFile {
    /// What it was copied from (a lab, or an environment).
    pub fn parent(&self) -> &str {
        if self.parent.is_empty() {
            &self.lab
        } else {
            &self.parent
        }
    }

    /// Usable for boots and runs: not half renamed.
    pub fn usable(&self) -> bool {
        self.rename_state.as_deref().is_none_or(|s| s == "done")
    }
}

/// The file name of an environment's description in its state folder.
pub const ENV_JSON: &str = "env.json";

/// The environment called `name`, if there is one.
pub fn load(home: &Home, name: &str) -> Result<Option<EnvFile>> {
    if !util::is_safe_name(name) {
        return Ok(None);
    }
    let p = home.state_dir.join(name).join(ENV_JSON);
    if !p.is_file() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&p).with_context(|| format!("cannot read {}", p.display()))?;
    serde_json::from_str(&text).map(Some).map_err(|e| anyhow!("{}: {}", p.display(), e))
}

/// Write `env.json` into a copy's state folder (a new file, then renamed over the old one),
/// always as format 2 (a 0.8.0 one is upgraded the first time it is written; its `zero_id`
/// and `frozen` stay).
pub fn save(state: &Path, e: &EnvFile) -> Result<()> {
    let e = EnvFile { format: 2, ..e.clone() };
    write_atomic(&state.join(ENV_JSON), format!("{}\n", serde_json::to_string_pretty(&e)?).as_bytes())
}

/// Write a file so that a reader sees the old or the new content, never a part: a temporary
/// file next to it, flushed, then renamed over it. If that fails, the temporary file is
/// deleted.
pub fn write_atomic(p: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let tmp = p.with_extension(format!("tmp{}", std::process::id()));
    let mut f = std::fs::File::create(&tmp).with_context(|| format!("cannot write {}", tmp.display()))?;
    if let Err(e) = f.write_all(data).and_then(|_| f.sync_all()) {
        drop(f);
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("cannot write {}", tmp.display()));
    }
    drop(f);
    rename_retrying(&tmp, p, 10, std::time::Duration::from_millis(50), &busy).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        anyhow::Error::new(e).context(format!("cannot write {}", p.display()))
    })
}

/// Whether a rename failed only because another program has the file open for now. On
/// Windows a reader that opened it without delete sharing (a scanner, a GUI) blocks the
/// rename until it lets go: a sharing violation (32) or access denied (5).
fn busy(e: &std::io::Error) -> bool {
    cfg!(windows) && matches!(e.raw_os_error(), Some(5) | Some(32))
}

/// Rename `from` over `to`; while that fails and `busy` says it is worth it, try again up
/// to `tries` times, `pause` apart.
fn rename_retrying(
    from: &Path,
    to: &Path,
    tries: u32,
    pause: std::time::Duration,
    busy: &dyn Fn(&std::io::Error) -> bool,
) -> std::io::Result<()> {
    let mut n = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(e) if n < tries && busy(&e) => {
                n += 1;
                std::thread::sleep(pause);
            }
            r => return r,
        }
    }
}

/// Every environment in the home, by name.
pub fn all(home: &Home) -> Vec<(String, EnvFile)> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(&home.state_dir) else { return out };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if let Ok(Some(f)) = load(home, &name) {
            out.push((name, f));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// `n` random lowercase hex digits (std only: the process's random hash keys, the time and a
/// counter; plenty for names and ids, not for secrets).
pub fn random_hex(n: usize) -> String {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut out = String::new();
    while out.len() < n {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        h.write_u32(std::process::id());
        h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out.truncate(n);
    out
}

/// A random environment suffix: 4 of `a-z 0-9`, starting with a letter.
pub fn random_suffix() -> String {
    const ALPHA: &[u8] = b"abcdefghijklmnopqrstuvwxyz";
    const ALNUM: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let hex = random_hex(16);
    let bytes = u64::from_str_radix(&hex, 16).unwrap_or(0);
    let mut s = String::new();
    s.push(ALPHA[(bytes % 26) as usize] as char);
    let mut rest = bytes / 26;
    for _ in 0..3 {
        s.push(ALNUM[(rest % 36) as usize] as char);
        rest /= 36;
    }
    s
}

/// A Windows computer name: 1-15 of `A-Z 0-9 -`, not only digits, not starting or ending with
/// `-` (what NetBIOS and DNS both accept).
pub fn check_computer_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 15
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.bytes().all(|b| b.is_ascii_digit());
    if !ok {
        bail!("{:?} is not a Windows computer name (1-15 of A-Z 0-9 -, not only digits, no - at either end)", name);
    }
    Ok(())
}

/// The new computer names from `--rename` items (each may hold several, comma-separated):
/// `KEY=NAME` that name, `KEY` the generated `<KEY>-<SUFFIX>`, `all` every machine generated.
/// `machines` are the keys with their current computer names; `suffix` is the environment's own
/// part of its name (`exp42` of `school-exp42`). A machine not named keeps its name; `KEY=NAME`
/// wins over `all`. Names are upper case, valid, unique and never cut short.
pub fn plan_renames(lab: &str, machines: &[(String, String)], suffix: &str, items: &[String]) -> Result<IndexMap<String, String>> {
    let key_of = |k: &str| machines.iter().find(|(m, _)| m.eq_ignore_ascii_case(k)).map(|(m, _)| m.clone());
    let keys = || machines.iter().map(|(m, _)| m.as_str()).collect::<Vec<_>>().join(" ");
    let generated = |k: &str| -> Result<String> {
        let n = format!("{}-{}", k, suffix).to_ascii_uppercase();
        if n.len() > 15 {
            bail!(
                "--rename-machine {}: {} would be {} characters (Windows allows 15): give it a name ({}=NAME) or the copy a shorter --name",
                k,
                n,
                n.len(),
                k
            );
        }
        Ok(n)
    };
    let mut generated_for: Vec<String> = Vec::new();
    let mut exact: IndexMap<String, String> = IndexMap::new();
    for item in items.iter().flat_map(|i| i.split(',')).map(str::trim).filter(|i| !i.is_empty()) {
        match item.split_once('=') {
            Some((k, n)) => {
                let key = key_of(k.trim())
                    .ok_or_else(|| anyhow!("--rename-machine {}: {} has no machine {} (machines: {})", item, lab, k, keys()))?;
                exact.insert(key, n.trim().to_ascii_uppercase());
            }
            None if item.eq_ignore_ascii_case("all") => generated_for.extend(machines.iter().map(|(m, _)| m.clone())),
            None => generated_for.push(
                key_of(item).ok_or_else(|| anyhow!("--rename-machine {}: {} has no machine {} (machines: {})", item, lab, item, keys()))?,
            ),
        }
    }
    let mut out: IndexMap<String, String> = IndexMap::new();
    for (k, _) in machines {
        if let Some(n) = exact.get(k) {
            out.insert(k.clone(), n.clone());
        } else if generated_for.contains(k) {
            out.insert(k.clone(), generated(k)?);
        }
    }
    // a name that is the machine's current one is no rename
    out.retain(|k, n| !machines.iter().any(|(m, cur)| m == k && cur.eq_ignore_ascii_case(n)));
    for n in out.values() {
        check_computer_name(n)?;
    }
    let finals: Vec<String> = machines.iter().map(|(k, cur)| out.get(k).cloned().unwrap_or_else(|| cur.to_ascii_uppercase())).collect();
    for (i, n) in finals.iter().enumerate() {
        if finals[..i].contains(n) {
            bail!("two machines of {} would both be called {}", lab, n);
        }
    }
    Ok(out)
}

/// A note is one line (it goes into env.json and the status table).
pub fn check_note(note: &str) -> Result<()> {
    if note.chars().any(|c| c.is_control()) {
        bail!("--note must be a single line (no line breaks or control characters)");
    }
    Ok(())
}

/// A lab LAN port no lab and no environment in this home uses, and that is free right now (for
/// UDP, the multicast LAN, and TCP, the LAN hub of WTL_LAN=hub).
pub fn pick_lan_port(home: &Home, labs_ports: &[u16]) -> Result<u16> {
    let mut used: Vec<u16> = labs_ports.to_vec();
    used.extend(all(home).iter().filter_map(|(_, e)| e.lan_port));
    (47100..48000)
        .find(|p| {
            !used.contains(p)
                && std::net::UdpSocket::bind(("127.0.0.1", *p)).is_ok()
                && std::net::TcpListener::bind(("127.0.0.1", *p)).is_ok()
        })
        .ok_or_else(|| anyhow!("no free lab LAN port in 47100-47999"))
}

/// The environments made from the lab whose state folder is `lab_state_name`.
pub fn of_lab(home: &Home, lab_state_name: &str) -> Vec<(String, EnvFile)> {
    all(home).into_iter().filter(|(_, e)| e.lab == lab_state_name).collect()
}

/// Who a running lab or environment is: the lab, the environment's name (the lab's own name for
/// the lab itself), its id, and every machine's computer name (key -> hostname).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Instance {
    pub lab: String,
    pub environment: String,
    pub id: String,
    pub hostnames: IndexMap<String, String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_names_and_ids() {
        let a = random_hex(8);
        let b = random_hex(8);
        assert!(a.len() == 8 && a.bytes().all(|c| c.is_ascii_hexdigit()) && a != b, "{} {}", a, b);
        let s = random_suffix();
        assert!(s.len() == 4 && s.as_bytes()[0].is_ascii_lowercase() && util::is_safe_name(&s), "{}", s);
        assert!(check_note("new installer on 2016").is_ok());
        assert!(check_note("two\nlines").is_err());
    }

    #[test]
    fn rename_plans() {
        let pki: Vec<(String, String)> = ["DC1", "CA1", "CL1"].iter().map(|k| (k.to_string(), k.to_string())).collect();
        let items = |v: &[&str]| -> Vec<String> { v.iter().map(|s| s.to_string()).collect() };
        let show = |p: IndexMap<String, String>| p.iter().map(|(k, v)| format!("{}={}", k, v)).collect::<Vec<_>>();
        assert_eq!(
            show(plan_renames("pki", &pki, "exp42", &items(&["all"])).unwrap()),
            ["DC1=DC1-EXP42", "CA1=CA1-EXP42", "CL1=CL1-EXP42"]
        );
        // only what is listed; KEY=NAME wins over all; commas; any case
        assert_eq!(show(plan_renames("pki", &pki, "k7q3", &items(&["cl1"])).unwrap()), ["CL1=CL1-K7Q3"]);
        assert_eq!(
            show(plan_renames("pki", &pki, "x", &items(&["all,cl1=alice-pc"])).unwrap()),
            ["DC1=DC1-X", "CA1=CA1-X", "CL1=ALICE-PC"]
        );
        let e = plan_renames("pki", &pki, "averyverylong", &items(&["CL1"])).unwrap_err().to_string();
        assert!(e.contains("would be 17 characters") && e.contains("CL1=NAME"), "{}", e);
        let e = plan_renames("pki", &pki, "x", &items(&["NOPE"])).unwrap_err().to_string();
        assert!(e.contains("has no machine NOPE"), "{}", e);
        let e = plan_renames("pki", &pki, "x", &items(&["CL1=DC1"])).unwrap_err().to_string();
        assert!(e.contains("both be called DC1"), "{}", e);
        // renaming to its current name is no rename
        assert!(plan_renames("pki", &pki, "x", &items(&["CL1=cl1"])).unwrap().is_empty());
        for bad in ["A_B", "-AB", "1234", "ABCDEFGHIJKLMNOP", ""] {
            assert!(check_computer_name(bad).is_err(), "{}", bad);
        }
        assert!(check_computer_name("CL1-EXP42").is_ok());
    }

    #[test]
    fn atomic_write_retries_a_busy_rename() {
        use std::cell::Cell;
        use std::time::Duration;
        let d = std::env::temp_dir().join(format!("wtl-envs-rename-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let (from, to) = (d.join("a.tmp"), d.join("a.json"));
        // a folder that is not empty is in the way: every rename fails
        std::fs::create_dir_all(to.join("x")).unwrap();
        std::fs::write(&from, b"new").unwrap();
        let n = Cell::new(0);
        let count = |_: &std::io::Error| {
            n.set(n.get() + 1);
            true
        };
        assert!(rename_retrying(&from, &to, 3, Duration::from_millis(1), &count).is_err());
        // asked after each failure but the last: four renames in all
        assert_eq!(n.get(), 3);
        // not busy: no second try
        n.set(0);
        let never = |_: &std::io::Error| {
            n.set(n.get() + 1);
            false
        };
        assert!(rename_retrying(&from, &to, 3, Duration::from_millis(1), &never).is_err());
        assert_eq!(n.get(), 1);
        // the reader lets go while it tries again: the rename then works
        let gone = to.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            std::fs::remove_dir_all(&gone).unwrap();
        });
        rename_retrying(&from, &to, 50, Duration::from_millis(20), &|_| true).unwrap();
        t.join().unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"new");
        // a write that fails leaves no temporary file behind
        let blocked = d.join("b.json");
        std::fs::create_dir_all(blocked.join("x")).unwrap();
        assert!(write_atomic(&blocked, b"x").is_err());
        let left: Vec<String> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert!(!left.iter().any(|n| n.contains("tmp")), "{:?}", left);
        let _ = std::fs::remove_dir_all(&d);
    }
}
