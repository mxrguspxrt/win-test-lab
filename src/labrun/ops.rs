//! The lab commands: `build`, `rebuild`, `delete`, `start`, `stop`, `reset`, `save`,
//! `copy-thin`, `set`, `test`, `list`, `status` and the lab side of `exec`.
//!
//! A lab has two layers per machine: its **saved state** (`<vm>-0.qcow2` and the saved UEFI
//! variables `<vm>-0-OVMF_VARS.fd`), made by `build`, `copy-thin` or the last `save`, and its
//! **unsaved changes** (`<vm>.qcow2`, an overlay on the saved disk, and the current variables
//! `<vm>-OVMF_VARS.fd`). `start` boots on the unsaved changes (making them when missing), `stop`
//! keeps them, `save` merges them into the saved state, `reset` throws them away.
//!
//! A **thin copy** is a lab whose saved disks are overlays on its original's saved disks. Every
//! copy sits directly on its original, also when made from another copy, so a copy never
//! depends on another copy. Which file a disk reads from is always read from the disk itself
//! ([`crate::layers`]), and nothing another lab still reads from is deleted or replaced.
//!
//! Disks are only ever merged in staged copies (`<state_dir>/+wtl/tmp/`); `save` swaps the
//! staged files in with renames listed in a journal (`+wtl/journal/<lab>.json`), which the next
//! command on that lab finishes when `wtl` was killed halfway. Commands lock the labs they use
//! ([`crate::lock`]).

use super::*;
use crate::layers::{self, QemuImg};
use crate::lock::{self, Lock, Mode, Part};
use serde::Deserialize;
use serde_json::{json, Value};

/// A failed step (and a `stop` that could not power a machine off).
pub const EXIT_FAILED: i32 = 1;

// ------------------------------------------------------------------ names

/// What `--lab` (or a run file's `lab`) names: the lab file, the resolved lab, and the copy
/// when it is a thin copy.
#[derive(Clone)]
pub struct Found {
    pub lab_file: PathBuf,
    pub lab: Lab,
    pub env: Option<EnvTarget>,
}

/// A lab by name: a thin copy (`<state_dir>/NAME/env.json`), a lab file (`labs/NAME.json`, a
/// built-in lab), or the state name of a lab built from a lab file elsewhere (its 0-state.json
/// says which). A name that is both a copy and a lab file is an error.
pub(super) fn lookup_name(home: &Home, name: &str) -> Result<Option<Found>> {
    let copy = open_env(home, name)?;
    let file = assets::lab_file(home, name)?;
    match (copy, file) {
        (Some(_), Some(f)) => bail!(
            "{} is both a thin copy (in {}) and a lab file ({}): rename the lab file, or wtl delete --lab {} deletes the copy",
            name,
            home.state_dir.join(name).display(),
            f.display(),
            name
        ),
        (Some((lab_file, lab, t)), None) => Ok(Some(Found { lab_file, lab, env: Some(t) })),
        (None, Some(f)) => Ok(Some(Found { lab: load_lab(&f).context("lab error")?, lab_file: f, env: None })),
        (None, None) => {
            let z = read_zero(&home.state_dir.join(name).join("0-state.json"));
            let f = PathBuf::from(&z.lab_file);
            if !z.lab_file.is_empty() && f.is_file() {
                let lab = load_lab(&f).context("lab error")?;
                if state_name(home, &f, &lab) == name {
                    return Ok(Some(Found { lab_file: f, lab, env: None }));
                }
            }
            Ok(None)
        }
    }
}

/// `--lab ARG`: a lab name (what `wtl list` shows, a lab file's name, a built-in lab) or the
/// path of a lab `.json`.
pub fn resolve_lab(arg: &str) -> Result<Found> {
    let home = Home::resolve()?;
    let p = Path::new(arg);
    if labdef::lab_is_path(arg) || p.is_file() {
        if !p.is_file() {
            bail!("--lab {}: no such lab file", arg);
        }
        let f = util::canon(p);
        if is_run_config(&f) {
            bail!("--lab {}: this is a run file; give it as --config {}", arg, arg);
        }
        return Ok(Found { lab: load_lab(&f).context("lab error")?, lab_file: f, env: None });
    }
    if !util::is_safe_name(arg) {
        bail!("--lab {:?}: a lab name (A-Z a-z 0-9 . _ -) or the path of a lab .json", arg);
    }
    lookup_name(&home, arg)?.ok_or_else(|| {
        anyhow!(
            "no lab {} (wtl list shows the labs; lab files: {}, built in: {})",
            arg,
            home.labs_dir().display(),
            assets::lab_names(&home).join(" ")
        )
    })
}

/// Does this JSON file look like a run file (a `lab` or `extends` key, no `machines`)?
pub fn is_run_config(p: &Path) -> bool {
    let v: Option<Value> = std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str(&t).ok());
    v.as_ref()
        .and_then(|v| v.as_object())
        .is_some_and(|m| (m.contains_key("lab") || m.contains_key("extends")) && !m.contains_key("machines"))
}

/// `--config FILE`: the run file, and the lab it names (or `lab`, which overrides it).
pub fn resolve_config(config: &Path, lab: Option<&str>) -> Result<(Found, PathBuf, Run)> {
    if !config.is_file() {
        bail!("--config {}: no such run file", config.display());
    }
    let c = util::canon(config);
    let looks_like_lab =
        std::fs::read_to_string(&c).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).is_some_and(|v| v.get("machines").is_some());
    if looks_like_lab {
        bail!("--config {}: this is a lab file; give it as --lab {}", config.display(), config.display());
    }
    let (lab_file, lab, run, env) = load_run(&c, lab).context("config error")?;
    Ok((Found { lab_file, lab, env }, c, run))
}

fn open(cmd: &'static str, f: &Found, config: Option<(PathBuf, Run)>, opts: &RunOpts) -> Result<MultiLab> {
    let (path, run) = match config {
        Some((p, r)) => (Some(p), Some(r)),
        None => (None, None),
    };
    MultiLab::new(cmd, &f.lab_file, path, run, f.lab.clone(), opts, f.env.clone())
}

/// A new lab name: `A-Z a-z 0-9 . _ -`, and no lab, lab file or built-in lab has it.
fn check_new_name(home: &Home, name: &str) -> Result<()> {
    if !util::is_safe_name(name) || name.starts_with('.') {
        bail!("--name {:?}: a lab name is A-Z a-z 0-9 . _ - (not starting with .)", name);
    }
    let dir = home.state_dir.join(name);
    let built = dir.join("0-state.json").is_file() || dir.join(envs::ENV_JSON).is_file();
    if built {
        bail!("there is a lab {} already (wtl list; wtl delete --lab {} deletes it)", name, name);
    }
    if let Some(f) = assets::lab_file_named(home, name) {
        bail!("{} is the name of a lab file ({}): pick another --name", name, f);
    }
    if dir.exists() {
        bail!("{} is in use: {} exists (not a lab wtl knows; delete it by hand)", name, dir.display());
    }
    Ok(())
}

// ------------------------------------------------------------------ time

/// Now, in UTC (`WTL_TEST_NOW`, RFC 3339, sets it in tests).
fn now() -> chrono::DateTime<chrono::Utc> {
    std::env::var("WTL_TEST_NOW")
        .ok()
        .and_then(|v| chrono::DateTime::parse_from_rfc3339(&v).ok())
        .map(|t| t.with_timezone(&chrono::Utc))
        .unwrap_or_else(chrono::Utc::now)
}

fn stamp(t: chrono::DateTime<chrono::Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn parse_stamp(s: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(s).ok().map(|t| t.with_timezone(&chrono::Utc))
}

fn day(t: chrono::DateTime<chrono::Utc>) -> String {
    t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string()
}

/// How long an expired copy stays after the warning before it may be deleted.
const EXPIRY_GRACE_DAYS: i64 = 7;
/// What a new copy's `--expires` is when none is given.
pub const DEFAULT_EXPIRES: &str = "30d";

/// `--expires`: a time (`30d`) or `never`.
pub fn check_expires(v: &str) -> Result<String, String> {
    if v == "never" {
        return Ok(v.to_string());
    }
    util::parse_duration(v).map(|_| v.to_string()).map_err(|e| format!("{} (or never)", e))
}

// ------------------------------------------------------------------ +wtl: tmp, journal

fn wtl_tmp(home: &Home) -> PathBuf {
    lock::wtl_dir(&home.state_dir).join("tmp")
}

fn journal_path(home: &Home, name: &str) -> PathBuf {
    lock::wtl_dir(&home.state_dir).join("journal").join(format!("{}.json", name))
}

/// `owner.json` of a staging folder: the `wtl` that made it.
#[derive(Serialize, Deserialize)]
struct Owner {
    pid: u32,
    lab: String,
    op: String,
    /// a throwaway test's QEMU tag: its QEMUs are called `lab-<tag>-<machine>`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tag: Option<String>,
}

/// A new staging folder `+wtl/tmp/<op>-<lab>-<random>/` (on the state folders' file system,
/// so its files are renamed into place). TAG: the QEMU tag of the machines that run from it.
fn make_tmp(home: &Home, op: &str, lab: &str, tag: Option<&str>) -> Result<PathBuf> {
    let d = wtl_tmp(home).join(format!("{}-{}-{}", op, lab, envs::random_hex(6)));
    std::fs::create_dir_all(&d).with_context(|| format!("cannot create {}", d.display()))?;
    let o = Owner { pid: std::process::id(), lab: lab.to_string(), op: op.to_string(), tag: tag.map(str::to_string) };
    write_file(&d.join("owner.json"), serde_json::to_string(&o)?)?;
    if let Some(p) = d.parent() {
        layers::sync_dir(p);
    }
    Ok(d)
}

/// The journal of a `save`: every file it swaps, per machine.
#[derive(Serialize, Deserialize)]
struct Journal {
    lab: String,
    tmp: PathBuf,
    machines: Vec<JournalMachine>,
    /// the save of a copy-thin `--rename-machine`: finishing it also marks the copy's rename
    /// "done" (the saved disks hold the new names from then on, whoever finishes the swap)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    rename: bool,
}

#[derive(Serialize, Deserialize)]
struct JournalMachine {
    vm: String,
    /// the merged saved disk in the staging folder, and the saved disk it replaces
    staged_disk: PathBuf,
    disk: PathBuf,
    /// the unsaved changes, deleted once every disk is swapped
    overlay: PathBuf,
    /// the staged saved UEFI variables, the saved ones they replace, the current ones (made
    /// a copy of the new saved ones)
    #[serde(default)]
    staged_vars: Option<PathBuf>,
    #[serde(default)]
    saved_vars: Option<PathBuf>,
    #[serde(default)]
    cur_vars: Option<PathBuf>,
    /// what the staged files are (so a staged file that is gone is known to be in place, not
    /// lost)
    #[serde(default)]
    staged_disk_stamp: Option<layers::Stamp>,
    #[serde(default)]
    staged_vars_stamp: Option<layers::Stamp>,
}

/// `WTL_TEST_CRASH_AT=AT`: end `wtl` right here, as a kill would (tests).
pub(crate) fn crash_point(at: &str) {
    if std::env::var("WTL_TEST_CRASH_AT").is_ok_and(|v| v == at) {
        eprintln!("wtl: test crash at {}", at);
        std::process::exit(99);
    }
}

/// `WTL_TEST_WAIT_AT=AT=FILE`: here, create FILE and wait (up to 2 minutes) until it is
/// deleted, so a test can do something in between (tests).
pub(crate) fn wait_point(at: &str) {
    let Ok(v) = std::env::var("WTL_TEST_WAIT_AT") else { return };
    let Some(file) = v.strip_prefix(&format!("{}=", at)) else { return };
    let file = Path::new(file);
    if std::fs::write(file, std::process::id().to_string()).is_err() {
        return;
    }
    let end = Instant::now() + Duration::from_secs(120);
    while file.exists() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Can STAGED be put in place of TARGET: it is there, or it is gone because it was swapped in
/// already, which TARGET shows (it is the file STAMP was taken of)?
fn check_staged(staged: &Path, target: &Path, stamp: Option<&layers::Stamp>) -> Result<()> {
    if staged.exists() || stamp.is_some_and(|s| layers::is_stamped(target, s)) {
        return Ok(());
    }
    bail!(
        "{} is missing, and {} is not that file{}",
        staged.display(),
        target.display(),
        if stamp.is_none() { " (the journal does not say what it was)" } else { "" }
    )
}

/// Put STAGED in place of TARGET (moved to ASIDE first); nothing to do when it was swapped in
/// already ([`check_staged`] said so).
fn swap_in(staged: &Path, target: &Path, aside: &Path) -> Result<()> {
    if !staged.exists() {
        return Ok(());
    }
    if target.exists() {
        let _ = std::fs::remove_file(aside);
        std::fs::rename(target, aside).with_context(|| format!("cannot move {} to {}", target.display(), aside.display()))?;
    }
    std::fs::rename(staged, target).with_context(|| format!("cannot move {} to {}", staged.display(), target.display()))?;
    if let Some(d) = target.parent() {
        layers::sync_dir(d);
    }
    Ok(())
}

/// Finish a save from its journal: swap every staged file in, delete the overlays, make the
/// current UEFI variables the new saved ones, then delete the journal and the staging folder.
/// Doing it again after a crash halfway is safe.
fn roll_forward(home: &Home, j: &Journal) -> Result<()> {
    let jp = journal_path(home, &j.lab);
    let lost = |e: anyhow::Error| {
        anyhow!(
            "{:#}. wtl cannot finish the save of lab {}: a file it merged is lost. Nothing more was changed and its unsaved changes are kept; deleting {} gives that save up",
            e,
            j.lab,
            jp.display()
        )
    };
    // every staged file is there or in place already, before anything is moved
    for m in &j.machines {
        check_staged(&m.staged_disk, &m.disk, m.staged_disk_stamp.as_ref()).map_err(lost)?;
        if let (Some(s), Some(d)) = (&m.staged_vars, &m.saved_vars) {
            check_staged(s, d, m.staged_vars_stamp.as_ref()).map_err(lost)?;
        }
    }
    for m in &j.machines {
        let aside = j.tmp.join(format!("old-{}", util::basename(&m.disk.to_string_lossy())));
        swap_in(&m.staged_disk, &m.disk, &aside)?;
        crash_point(&format!("save:swapped-disk-{}", m.vm));
        if let (Some(s), Some(d)) = (&m.staged_vars, &m.saved_vars) {
            let aside = j.tmp.join(format!("old-{}", util::basename(&d.to_string_lossy())));
            swap_in(s, d, &aside)?;
        }
        crash_point(&format!("save:swapped-{}", m.vm));
    }
    for m in &j.machines {
        let _ = std::fs::remove_file(&m.overlay);
        if let (Some(s), Some(c)) = (&m.saved_vars, &m.cur_vars) {
            if s.is_file() {
                layers::copy_file(s, c)?;
            }
        }
    }
    if j.rename {
        rename_saved(home, &j.lab)?;
    }
    std::fs::remove_file(&jp).with_context(|| format!("cannot delete {}", jp.display()))?;
    if let Some(d) = jp.parent() {
        layers::sync_dir(d);
    }
    let _ = std::fs::remove_dir_all(&j.tmp);
    Ok(())
}

/// The save of copy NAME's rename is in place: its rename is "done". Written before the
/// journal goes, so a crash in between does it again. Also over "failed": the rename's save
/// is written only once the machines are renamed, so that failure was in the swap, which is
/// now finished.
fn rename_saved(home: &Home, name: &str) -> Result<()> {
    if let Some(mut f) = envs::load(home, name)? {
        if matches!(f.rename_state.as_deref(), Some("pending" | "failed")) {
            f.rename_state = Some("done".into());
            f.rename_from = None;
            envs::save(&home.state_dir.join(name), &f)?;
        }
    }
    Ok(())
}

/// Before a command changes lab NAME (holding its exclusive lock): finish its save that was
/// interrupted, and delete what dead `wtl` processes left in `+wtl/tmp`.
fn recover(home: &Home, name: &str, held: bool) -> Result<()> {
    let jp = journal_path(home, name);
    if jp.is_file() {
        // the swap rewrites the saved disks: it runs under the saved state's exclusive lock
        // (the caller's, or taken here; refused while a copy-thin or a throwaway test reads it)
        let _s = if held { None } else { Some(lock_other(home, name, Part::Saved, Mode::Exclusive, "recover")?) };
        if jp.is_file() {
            let text = std::fs::read_to_string(&jp).with_context(|| format!("cannot read {}", jp.display()))?;
            let j: Journal = serde_json::from_str(&text).with_context(|| format!("bad {}", jp.display()))?;
            warn(&format!("lab {}: finishing its save that was interrupted", name));
            roll_forward(home, &j).with_context(|| format!("finishing the interrupted save of lab {}", name))?;
        }
    }
    sweep_tmp(home);
    Ok(())
}

/// Delete the staging folders whose `wtl` is gone (and no journal needs): a copy-thin or a
/// save that did not finish, a throwaway test whose `wtl` was killed (its QEMUs stopped first).
fn sweep_tmp(home: &Home) {
    let Ok(rd) = std::fs::read_dir(wtl_tmp(home)) else { return };
    let journals: Vec<PathBuf> = std::fs::read_dir(lock::wtl_dir(&home.state_dir).join("journal"))
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| std::fs::read_to_string(e.path()).ok())
                .filter_map(|t| serde_json::from_str::<Journal>(&t).ok())
                .map(|j| j.tmp)
                .collect()
        })
        .unwrap_or_default();
    for e in rd.flatten() {
        let d = e.path();
        let owner: Option<Owner> = std::fs::read_to_string(d.join("owner.json")).ok().and_then(|t| serde_json::from_str(&t).ok());
        // a save's staging folder its journal still needs: the same folder however the home is
        // spelled now (symlinks), or any save folder of a lab with a journal
        if journals.iter().any(|t| layers::same_file(t, &d))
            || owner.as_ref().is_some_and(|o| o.op == "save" && journal_path(home, &o.lab).is_file())
        {
            continue;
        }
        let young = || e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a < Duration::from_secs(60)));
        match &owner {
            Some(o) if o.pid == std::process::id() || sys::pid_alive(o.pid) => continue,
            None if young() => continue,
            _ => {}
        }
        // only the throwaway's own QEMUs (by their name: after a reboot a pid in a file left
        // behind can be any process's)
        for pid in owner.as_ref().map(|o| throwaway_qemus(&d, o)).unwrap_or_default() {
            sys::kill_hard(pid);
        }
        lanhub::stop(&d);
        if std::fs::remove_dir_all(&d).is_ok() {
            log(&format!("deleted {} (left by a wtl that did not finish)", d.display()));
        }
    }
}

/// The QEMUs of the throwaway test whose staging folder is DIR that still run: those called
/// `lab-<tag>-<machine>` (an owner.json without the tag: `lab-<lab>-t<hex>-<machine>`).
fn throwaway_qemus(dir: &Path, o: &Owner) -> Vec<u32> {
    if o.op != "throwaway" {
        return Vec::new();
    }
    if let Some(t) = &o.tag {
        return qemus_in(dir, Some(t)).into_iter().map(|(_, p)| p).collect();
    }
    let prefix = format!("lab-{}-t", o.lab);
    live_pids(dir)
        .into_iter()
        .filter(|(vm, pid)| {
            let suffix = format!("-{}", vm);
            cmdline_has(*pid, &|a| a.len() > prefix.len() + suffix.len() && a.starts_with(&prefix) && a.ends_with(&suffix))
        })
        .map(|(_, p)| p)
        .collect()
}

/// The QEMU processes started from state folder DIR that still run: (machine, pid), by their
/// pid files. With TAG, only those called `lab-<TAG>-<machine>`.
fn qemus_in(dir: &Path, tag: Option<&str>) -> Vec<(String, u32)> {
    live_pids(dir)
        .into_iter()
        .filter(|(vm, pid)| match tag {
            Some(t) => is_qemu_named(*pid, &format!("lab-{}-{}", t, vm)),
            None => true,
        })
        .collect()
}

/// The live processes named by the `<machine>.pid` files in DIR: (machine, pid), sorted.
fn live_pids(dir: &Path) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        let Some(vm) = n.strip_suffix(".pid") else { continue };
        let Some(pid) = read_trim(&e.path()).and_then(|p| p.trim().parse::<u32>().ok()) else { continue };
        if sys::pid_alive(pid) {
            out.push((vm.to_string(), pid));
        }
    }
    out.sort();
    out
}

/// Is process PID a QEMU called NAME (`-name NAME`)? Where the command line cannot be read,
/// yes.
pub(super) fn is_qemu_named(pid: u32, name: &str) -> bool {
    cmdline_has(pid, &|a| a == name)
}

/// Does process PID's command line have an argument ARG accepts? Where the command line
/// cannot be read, yes.
fn cmdline_has(pid: u32, arg: &dyn Fn(&str) -> bool) -> bool {
    #[cfg(target_os = "linux")]
    if let Ok(c) = std::fs::read(format!("/proc/{}/cmdline", pid)) {
        return c.split(|&b| b == 0).any(|a| std::str::from_utf8(a).is_ok_and(arg));
    }
    // ps separates the arguments with spaces only; a machine's name has none
    #[cfg(target_os = "macos")]
    if let Ok(o) = std::process::Command::new("/bin/ps").args(["-ww", "-o", "args=", "-p", &pid.to_string()]).output() {
        if o.status.success() {
            return String::from_utf8_lossy(&o.stdout).split_whitespace().any(arg);
        }
    }
    let _ = (pid, arg);
    true
}

/// Lock part of another lab (one this command reads from or deletes).
fn lock_other(home: &Home, name: &str, part: Part, mode: Mode, cmd: &str) -> Result<Lock> {
    lock::try_lock(&home.state_dir, name, part, mode, cmd)
}

// ------------------------------------------------------------------ dependencies

/// The labs (other than `lab`) with a disk that reads from a file in `lab`'s folder, from
/// the disks' own backing files.
fn dependants_of(home: &Home, lab: &str) -> Vec<String> {
    layers::dependants(&layers::scan(&home.state_dir), lab).into_iter().filter(|d| !d.starts_with('+')).collect()
}

/// Delete the `frozen/` folders (0.8.0 copies' hard links) no disk reads from any more.
fn gc_frozen(home: &Home) {
    let disks = layers::scan(&home.state_dir);
    let Ok(rd) = std::fs::read_dir(&home.state_dir) else { return };
    for e in rd.flatten() {
        let frozen = e.path().join("frozen");
        let Ok(fd) = std::fs::read_dir(&frozen) else { continue };
        for f in fd.flatten() {
            let dir = f.path();
            // a disk outside this folder whose chain names one of its files: by the link
            // itself (its folder's identity and its name), not by how its path is spelled
            // (0.8.0 wrote the canonical path into the copy's disk; the home may be reached
            // through a symlink now), and not by the file's inode (the link is a hard link of
            // the lab's own saved disk, which the lab's own disks read from)
            let files: std::collections::HashSet<_> = layers::qcow2_files(&dir).iter().filter_map(|f| layers::entry_id(f)).collect();
            let used = disks
                .iter()
                .filter(|d| !d.path.starts_with(&dir))
                .any(|d| d.chain.iter().skip(1).any(|c| layers::entry_id(c).is_some_and(|id| files.contains(&id))));
            if !used {
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
        let _ = std::fs::remove_dir(&frozen); // only when empty
    }
}

/// Delete lab NAME's folder: its QEMUs (stopped hard), LAN hub, disks and results. The caller
/// checked that nothing reads from it.
fn delete_folder(home: &Home, name: &str) -> Result<()> {
    let _s = lock_other(home, name, Part::Saved, Mode::Exclusive, "delete")?;
    let _l = lock_other(home, name, Part::Live, Mode::Exclusive, "delete")?;
    delete_locked(home, name)
}

/// Both locks of every lab in NAMES (exclusive), or none: a command that deletes several labs
/// fails before it deletes any.
fn lock_all(home: &Home, names: &[String], cmd: &str) -> Result<Vec<Lock>> {
    let mut out = Vec::new();
    for n in names {
        out.push(lock_other(home, n, Part::Saved, Mode::Exclusive, cmd)?);
        out.push(lock_other(home, n, Part::Live, Mode::Exclusive, cmd)?);
    }
    Ok(out)
}

/// NAMES in an order to delete them in: a lab after every lab among NAMES that reads from it
/// (the copies before their originals), so that a failure halfway leaves no disk whose
/// backing file is gone.
fn deletion_order(home: &Home, names: &[String]) -> Vec<String> {
    let disks = layers::scan(&home.state_dir);
    let deps: Vec<(String, Vec<String>)> = names.iter().map(|n| (n.clone(), layers::dependants(&disks, n))).collect();
    let mut left: Vec<String> = names.to_vec();
    let mut out = Vec::new();
    while !left.is_empty() {
        let free = |n: &String| deps.iter().find(|(m, _)| m == n).is_none_or(|(_, ds)| ds.iter().all(|d| d == n || !left.contains(d)));
        let i = left.iter().position(free).unwrap_or(0);
        out.push(left.remove(i));
    }
    out
}

/// Delete lab NAME's folder (the caller holds both its locks).
fn delete_locked(home: &Home, name: &str) -> Result<()> {
    let dir = home.state_dir.join(name);
    for (_, pid) in qemus_in(&dir, Some(name)) {
        sys::kill_hard(pid);
    }
    lanhub::stop(&dir);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).with_context(|| format!("cannot delete {}", dir.display()))?;
    }
    let _ = std::fs::remove_file(journal_path(home, name));
    Ok(())
}

/// The labs (originals and copies) with a disk whose chain reads from base image `image`
/// (`wtl build-image --replace` refuses while there are any).
pub fn image_users(home: &Home, image: &Path) -> Vec<String> {
    layers::users_of(&layers::scan(&home.state_dir), image, "").into_iter().filter(|d| !d.starts_with('+')).collect()
}

/// The labs among NAMES that run (any of their QEMUs).
pub fn running_labs(home: &Home, names: &[String]) -> Vec<String> {
    names.iter().filter(|n| !qemus_in(&home.state_dir.join(n), Some(n)).is_empty()).cloned().collect()
}

/// Delete labs NAMES, the labs on base image IMAGE, for `wtl build-image --replace
/// --delete-labs`: every one of them or (an error) none, when one is locked or runs, or when
/// another lab reads from IMAGE now (a copy of one that was made since NAMES was scanned); the
/// copies before their originals. Fails when a delete fails (the labs deleted before it stay
/// deleted; none of them is read by a lab left).
pub fn delete_labs(home: &Home, image: &Path, names: &[String]) -> Result<()> {
    let names: Vec<String> = names.iter().filter(|n| home.state_dir.join(n).exists()).cloned().collect();
    let locks = lock_all(home, &names, "build-image").context("--delete-labs: nothing was deleted")?;
    // looked at again under every lab's locks: a copy-thin (it holds its source's saved state
    // while it makes the copy) that finished since NAMES was scanned made a lab that reads
    // from one of them; none can be made now
    let now = image_users(home, image);
    let new: Vec<&str> = now.iter().filter(|n| !names.contains(n)).map(String::as_str).collect();
    if !new.is_empty() {
        bail!(
            "--delete-labs: {} {} {} from {} too, made since its labs were looked up (a copy-thin that just finished); nothing was deleted",
            if new.len() == 1 { "lab" } else { "labs" },
            new.join(" "),
            if new.len() == 1 { "reads" } else { "read" },
            image.display()
        );
    }
    let running = running_labs(home, &names);
    if !running.is_empty() {
        bail!("--delete-labs: lab {} running; stop {} first", running.join(" "), if running.len() == 1 { "it" } else { "them" });
    }
    for n in deletion_order(home, &names) {
        delete_locked(home, &n).with_context(|| format!("--delete-labs: deleting lab {}", n))?;
        log(&format!("deleted lab {}", n));
    }
    drop(locks);
    gc_frozen(home);
    Ok(())
}

// ------------------------------------------------------------------ the lab's state

/// A machine's mounts and window as it was booted (`<vm>.boot.json`).
#[derive(Serialize, Deserialize, PartialEq, Eq, Default)]
pub(super) struct BootInfo {
    pub mounts: Vec<(String, String)>,
    pub show: bool,
}

impl MultiLab {
    fn home(&self) -> Home {
        self.env.home.clone()
    }

    /// [`recover`] this lab. Finishing a rename's save marks the rename done in env.json,
    /// which is read again.
    fn recover_self(&mut self, held: bool) -> Result<()> {
        recover(&self.env.home, &self.name, held)?;
        if self.envf.is_some() {
            if let Some(f) = envs::load(&self.env.home, &self.name)? {
                self.envf = Some(f);
            }
        }
        Ok(())
    }

    fn lock(&self, part: Part, mode: Mode) -> Result<Lock> {
        lock::try_lock(&self.env.home.state_dir, &self.name, part, mode, self.cmd)
    }

    /// The original lab's name: a copy's, or its own.
    fn original(&self) -> String {
        self.envf.as_ref().map(|f| f.lab.clone()).unwrap_or_else(|| self.name.clone())
    }

    /// Shared locks on the base images the machines are made on: `wtl build` holds them while
    /// it makes the lab's disks on them, so `wtl build-image --replace` cannot swap a new image
    /// in under them (and a swap that was interrupted is finished first).
    pub(super) fn lock_base_images(&self) -> Result<Vec<Lock>> {
        let mut names: Vec<String> = self.vms.iter().map(|v| base_name(v, &self.env.images_dir)).collect();
        names.sort();
        names.dedup();
        names.iter().map(|n| crate::build::lock_image_for_use(&self.env.home.state_dir, &self.env.images_dir, n, self.cmd)).collect()
    }

    /// A copy reads from its original's saved state while it runs or is copied.
    fn lock_original(&self) -> Result<Option<Lock>> {
        let o = self.original();
        if o == self.name {
            return Ok(None);
        }
        recover(&self.env.home, &o, false)?;
        lock_other(&self.env.home, &o, Part::Saved, Mode::Shared, self.cmd).map(Some)
    }

    pub(super) fn boot_info_file(&self, vm: &str) -> PathBuf {
        self.st(&format!("{}.boot.json", vm))
    }

    /// Does `vm`'s QEMU run? Its pid file names a live process that is this machine's QEMU
    /// and whose guest has not powered off. A guest that powered off (QEMU waits with
    /// -no-shutdown) stopped cleanly: its QEMU is ended and the machine marked clean.
    pub(super) fn machine_running(&self, vm: &str) -> bool {
        let pidf = self.st(&format!("{}.pid", vm));
        let Some(pid) = self.read_pid(vm) else { return false };
        if !sys::pid_alive(pid) || !is_qemu_named(pid, &format!("lab-{}-{}", self.qemu_tag, vm)) {
            let _ = std::fs::remove_file(&pidf);
            return false;
        }
        if self.vm_status(vm) == "shutdown" {
            self.end_qemu(vm, pid);
            let _ = write_file(&self.clean_marker(vm), b"");
            let _ = std::fs::remove_file(&pidf);
            return false;
        }
        true
    }

    /// End a machine's QEMU (QMP quit, else a signal) and wait for it.
    pub(super) fn end_qemu(&self, vm: &str, pid: u32) {
        if !self.qmp_quit(vm) && self.is_ours(vm, pid) {
            sys::terminate(pid);
        }
        let end = Instant::now() + Duration::from_secs(10);
        while self.is_ours(vm, pid) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(100));
        }
        if self.is_ours(vm, pid) {
            sys::kill_hard(pid);
        }
    }

    pub(super) fn running_vms(&self) -> Vec<String> {
        self.vm_names().into_iter().filter(|v| self.machine_running(v)).collect()
    }

    fn is_running(&self) -> bool {
        !self.running_vms().is_empty()
    }

    /// Some machine has unsaved changes (its overlay exists).
    fn has_unsaved(&self) -> bool {
        self.vm_names().iter().any(|v| self.run_disk(v).is_file())
    }

    /// The machines (all off) whose unsaved changes were not left by a clean stop.
    fn unclean(&self) -> Vec<String> {
        self.vm_names().into_iter().filter(|v| self.run_disk(v).is_file() && !self.clean_marker(v).is_file()).collect()
    }

    fn require_built(&self) -> Result<()> {
        if self.zero_done.is_file() {
            return Ok(());
        }
        if self.envf.is_some() {
            bail!("thin copy {} has no saved state (its rename did not finish): wtl delete --lab {} deletes it", self.name, self.name);
        }
        bail!("lab {} is not built: run wtl build --lab {}", self.name, self.arg)
    }

    /// A lab built by 0.8.0 has one UEFI variables file per machine: it becomes the saved one
    /// too.
    fn migrate_vars(&self) -> Result<()> {
        if !self.zero_done.is_file() {
            return Ok(());
        }
        for vm in self.vm_names() {
            if let (Some(cur), Some(saved)) = (self.cur_vars(&vm), self.saved_vars(&vm)) {
                if !saved.is_file() && cur.is_file() {
                    layers::copy_file(&cur, &saved)?;
                }
            }
        }
        Ok(())
    }

    fn check_tools_now(&self) -> Result<()> {
        let mut arches: Vec<Arch> = self.vms.iter().map(|v| v.arch()).collect();
        arches.sort_by_key(|a| a.as_str());
        arches.dedup();
        self.env.check_tools(&arches)?;
        sys::install_interrupt_handler();
        Ok(())
    }

    /// How many folders a machine can mount: its CD-ROM slots, less the control disc and
    /// the exec drive.
    fn mount_limit(vm: &Vm) -> usize {
        if vm.os.is_vhd() {
            return 2;
        }
        match vm.arch() {
            Arch::Arm64 => 4,
            Arch::X64 if vm.os.firmware == "uefi" => 4,
            Arch::X64 => 2,
        }
    }

    fn check_mount_limit(&self) -> Result<()> {
        for vm in self.vms.iter().filter(|v| !v.mounts.is_empty()) {
            let max = Self::mount_limit(vm);
            if vm.mounts.len() > max {
                bail!(
                    "{}: {} mounted folders, but {} on {} has room for {}",
                    vm.name,
                    vm.mounts.len(),
                    vm.os.display,
                    if vm.os.firmware == "uefi" { "UEFI" } else { "BIOS" },
                    max
                );
            }
        }
        Ok(())
    }

    /// A copy is used (start, exec, save, copy-thin, set, test): it expires that much later,
    /// and a warning that it expired is void.
    fn touch_use(&mut self) {
        let Some(mut f) = self.envf.clone() else { return };
        f.last_used = Some(stamp(now()));
        f.expiry_warned_at = None;
        if envs::save(&self.state, &f).is_ok() {
            self.envf = Some(f);
        }
    }

    // -------------------------------------------------------------- stopping

    /// Shut Windows down on the running machines among NAMES (in parallel): ACPI power-off,
    /// sent again after 60 s, for up to 6 minutes (longer emulated). Each that powers off is
    /// marked clean. Returns the machines that did not power off.
    fn power_off(&self, names: &[String]) -> Result<Vec<String>> {
        let mut left: Vec<String> = names.iter().filter(|n| self.machine_running(n)).cloned().collect();
        if left.is_empty() {
            return Ok(left);
        }
        log(&format!("shutting down {} (Windows, cleanly)", left.join(" ")));
        for n in &left {
            self.qmp_cmd(n, "system_powerdown");
        }
        let slow = left.iter().map(|n| self.slow(n)).max().unwrap_or(1) as u64;
        let limit = std::env::var("WTL_TEST_STOP_TIMEOUT")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(Duration::from_secs)
            .unwrap_or(Duration::from_secs(360 * slow));
        let again = Duration::from_secs(60).min(limit / 2);
        let t0 = Instant::now();
        let mut resent = false;
        loop {
            left.retain(|n| {
                let pid = self.read_pid(n);
                let alive = pid.is_some_and(|p| sys::pid_alive(p) && is_qemu_named(p, &format!("lab-{}-{}", self.qemu_tag, n)));
                if alive && self.vm_status(n) != "shutdown" {
                    return true;
                }
                if let (true, Some(p)) = (alive, pid) {
                    self.end_qemu(n, p);
                }
                let _ = write_file(&self.clean_marker(n), b"");
                let _ = std::fs::remove_file(self.st(&format!("{}.pid", n)));
                false
            });
            if left.is_empty() {
                return Ok(left);
            }
            if !resent && t0.elapsed() >= again {
                for n in &left {
                    self.qmp_cmd(n, "system_powerdown");
                }
                resent = true;
            }
            if t0.elapsed() >= limit {
                return Ok(left);
            }
            self.nap(0.3)?;
        }
    }

    /// Shut the lab down cleanly: the members, then (when they all are off) the DC. Returns
    /// the machines that did not power off (nothing else was touched after them).
    fn stop_clean(&self) -> Result<Vec<String>> {
        let stuck = self.power_off(&self.member_names())?;
        if !stuck.is_empty() {
            return Ok(stuck);
        }
        let dc: Vec<String> = self.dc_name().into_iter().collect();
        let stuck = self.power_off(&dc)?;
        if !stuck.is_empty() {
            return Ok(stuck);
        }
        if self.running_vms().is_empty() {
            lanhub::stop(&self.state);
        }
        Ok(Vec::new())
    }

    fn stop_limit_text(&self) -> String {
        match std::env::var("WTL_TEST_STOP_TIMEOUT").ok().and_then(|v| v.parse::<u64>().ok()) {
            Some(s) => util::format_duration(Duration::from_secs(s)),
            None => {
                util::format_duration(Duration::from_secs(360 * self.vm_names().iter().map(|n| self.slow(n)).max().unwrap_or(1) as u64))
            }
        }
    }

    /// Stop the lab cleanly before `save` / `copy-thin` touch its disks: when a machine does
    /// not shut down, fail (exit 1) with nothing touched.
    fn stop_for(&self, what: &str) -> Result<()> {
        if !self.is_running() {
            return Ok(());
        }
        log(&format!("lab {} is running: shutting it down first ({} needs it stopped; it stays off)", self.name, what));
        let stuck = self.stop_clean()?;
        if !stuck.is_empty() {
            err(&format!(
                "{} did not shut down within {}: nothing was {}, lab {} is untouched{} (wtl stop --lab {} --kill cuts the power, then wtl start and wtl stop it cleanly)",
                stuck.join(" "),
                self.stop_limit_text(),
                if what == "save" { "saved" } else { "copied" },
                self.name,
                if self.is_running() { " and still running" } else { "" },
                self.arg
            ));
            return Err(Exit(EXIT_FAILED).into());
        }
        Ok(())
    }

    /// A copy whose `--rename-machine` failed: only status, exec, start, stop, reset and
    /// delete work on it.
    fn require_usable(&self) -> Result<()> {
        if self.envf.as_ref().is_some_and(|e| !e.usable()) {
            bail!("lab {}'s rename failed or did not finish: only status, exec, start, stop, reset and delete work on it", self.name);
        }
        Ok(())
    }

    /// Every machine off: refuse when its unsaved changes come from a stop that was not clean.
    fn require_clean(&self, what: &str) -> Result<()> {
        let bad = self.unclean();
        if !bad.is_empty() {
            bail!(
                "lab {} was not stopped cleanly ({}: the power was cut, or QEMU ended): {} needs a clean stop. wtl start --lab {} and wtl stop --lab {} make it clean, wtl reset --lab {} discards the unsaved changes",
                self.name,
                bad.join(" "),
                what,
                self.arg,
                self.arg,
                self.arg
            );
        }
        Ok(())
    }

    /// Hard stop, then back to the saved state: the overlays, current UEFI variables and
    /// discs go.
    fn reset_now(&mut self) -> Result<()> {
        self.stop_vms()?;
        self.migrate_vars()?;
        for vm in self.vm_names() {
            let _ = std::fs::remove_file(self.run_disk(&vm));
            if let Some(c) = self.cur_vars(&vm) {
                let _ = std::fs::remove_file(c);
            }
            let _ = std::fs::remove_file(self.boot_info_file(&vm));
        }
        self.clear_discs(&self.vm_names());
        // a copy whose rename failed, or never finished (its wtl was killed; the reset holds
        // the live lock, so no rename runs now): back to the source's names. A rename whose
        // save got as far as its journal is "done" already (finishing that save, in
        // recover_self, marked it so): its saved disks hold the new names, which stay
        if let Some(mut f) = self.envf.clone() {
            if matches!(f.rename_state.as_deref(), Some("failed" | "pending")) {
                for k in f.renamed.keys() {
                    f.hostnames.shift_remove(k);
                }
                if let Some(from) = f.rename_from.take() {
                    f.hostnames.extend(from);
                }
                f.renamed.clear();
                f.rename_state = None;
                envs::save(&self.state, &f)?;
                for v in &mut self.vms {
                    v.hostname = f
                        .hostnames
                        .get(&v.name)
                        .cloned()
                        .unwrap_or_else(|| self.lab.machine(&v.name).map(|m| m.hostname.clone()).unwrap_or_default());
                }
                self.envf = Some(f);
            }
        }
        Ok(())
    }

    /// Bytes free where the staged disks go, checked against NEED.
    fn check_space(&self, need: u64, what: &str) -> Result<()> {
        let dir = &self.env.home.state_dir;
        if let Some(free) = util::free_bytes(dir) {
            if free < need {
                bail!(
                    "not enough disk space: {} needs up to {} in {}, {} is free (nothing was changed)",
                    what,
                    util::human_bytes(need),
                    dir.display(),
                    util::human_bytes(free)
                );
            }
        }
        Ok(())
    }

    // -------------------------------------------------------------- save

    /// Merge the unsaved changes into the saved state (every machine off and clean): stage
    /// the merged disks and variables, write the journal, swap. A failure before the journal
    /// changes nothing.
    fn save_now(&self) -> Result<()> {
        let home = self.home();
        let qi = QemuImg { exe: Path::new(&self.env.qemu_img) };
        let vms: Vec<String> = self.vm_names().into_iter().filter(|v| self.run_disk(v).is_file()).collect();
        let need: u64 = vms.iter().map(|v| layers::allocated(&self.zero_disk(v)) + layers::allocated(&self.run_disk(v))).sum();
        self.check_space(need, &format!("saving lab {}", self.name))?;
        let tmp = make_tmp(&home, "save", &self.name, None)?;
        let staged = (|| -> Result<Vec<JournalMachine>> {
            let mut out = Vec::new();
            for vm in &vms {
                let disk = self.zero_disk(vm);
                let bottom = layers::backing_of(&disk)?.ok_or_else(|| anyhow!("{}: not backed by a base image", disk.display()))?;
                let staged_disk = tmp.join(format!("{}-0.qcow2", vm));
                log(&format!("  {}: merging its unsaved changes into its saved disk", vm));
                qi.flatten(&[self.run_disk(vm), disk.clone()], &bottom, &staged_disk, &tmp)?;
                layers::sync_file(&staged_disk)?;
                let (cur, saved) = (self.cur_vars(vm), self.saved_vars(vm));
                let staged_vars = match (&cur, &saved) {
                    (Some(c), Some(s)) if c.is_file() || s.is_file() => {
                        let sv = tmp.join(format!("{}-vars.fd", vm));
                        layers::copy_file(if c.is_file() { c } else { s }, &sv)?;
                        Some(sv)
                    }
                    _ => None,
                };
                out.push(JournalMachine {
                    vm: vm.clone(),
                    staged_disk_stamp: layers::stamp(&staged_disk),
                    staged_vars_stamp: staged_vars.as_deref().and_then(layers::stamp),
                    staged_disk,
                    disk,
                    overlay: self.run_disk(vm),
                    staged_vars: staged_vars.clone(),
                    saved_vars: staged_vars.as_ref().and(saved),
                    cur_vars: staged_vars.as_ref().and(cur),
                });
            }
            Ok(out)
        })();
        let machines = match staged {
            Ok(m) => m,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&tmp);
                return Err(e.context(format!("saving lab {} failed; it is unchanged", self.name)));
            }
        };
        crash_point("save:staged");
        // the staged files' names on disk before the journal that names them
        layers::sync_dir(&tmp);
        // a copy's save while its rename is "pending" is the rename's own (`save` refuses a
        // copy that is not usable)
        let rename = self.envf.as_ref().is_some_and(|f| f.rename_state.as_deref() == Some("pending"));
        let j = Journal { lab: self.name.clone(), tmp: tmp.clone(), machines, rename };
        let jp = journal_path(&home, &self.name);
        if let Some(d) = jp.parent() {
            std::fs::create_dir_all(d).with_context(|| format!("cannot create {}", d.display()))?;
        }
        envs::write_atomic(&jp, serde_json::to_string_pretty(&j)?.as_bytes())?;
        if let Some(d) = jp.parent() {
            layers::sync_dir(d);
        }
        crash_point("save:journal");
        roll_forward(&home, &j)?;
        for vm in self.vm_names() {
            let _ = std::fs::remove_file(self.boot_info_file(&vm));
        }
        Ok(())
    }

    // -------------------------------------------------------------- copy-thin

    /// What a thin copy of `vm` is made of: the layers to merge (top first) and the file
    /// they go on (the original's saved disk), and the original's name. The layers are the
    /// unsaved changes and every saved layer above the original's disk (a copy's own, a
    /// 0.8.0 copy's links).
    fn copy_layers(&self, vm: &str) -> Result<(Vec<PathBuf>, PathBuf, String)> {
        let home = &self.env.home;
        let top = if self.run_disk(vm).is_file() { self.run_disk(vm) } else { self.zero_disk(vm) };
        let ch = layers::chain(&top)?;
        if let Some(m) = &ch.missing {
            bail!("{}: {} is missing (a disk of {} reads from it)", vm, m.display(), self.name);
        }
        let n = ch.files.len();
        if n < 2 {
            bail!("{}: {} is not backed by a base image", vm, top.display());
        }
        let mut bottom = ch.files[n - 2].clone();
        let layers_ = ch.files[..n - 2].to_vec();
        let sd = util::canon(&home.state_dir);
        let rel = util::canon(&bottom).strip_prefix(&sd).map(Path::to_path_buf).map_err(|_| {
            anyhow!("{}: {} (what its disk is made on) is not in a lab's folder under {}", vm, bottom.display(), sd.display())
        })?;
        let orig = rel.components().next().map(|c| c.as_os_str().to_string_lossy().into_owned()).unwrap_or_default();
        // a 0.8.0 copy reads from a hard link (<orig>/frozen/<id>/<vm>-0.qcow2) of the original's saved disk: while it is that
        // very file, the new copy reads from the disk itself
        if rel.components().count() > 2 {
            let own = home.state_dir.join(&orig).join(format!("{}-0.qcow2", vm));
            if layers::same_file(&bottom, &own) {
                bottom = own;
            }
        }
        Ok((layers_, bottom, orig))
    }

    /// The computer names that differ from the lab file's: key -> name.
    fn own_hostnames(&self) -> IndexMap<String, String> {
        self.vms
            .iter()
            .filter(|v| self.lab.machine(&v.name).is_none_or(|m| m.hostname != v.hostname))
            .map(|v| (v.name.clone(), v.hostname.clone()))
            .collect()
    }
}

// ------------------------------------------------------------------ commands

/// `wtl build --lab L`
pub fn build(f: &Found, o: &RunOpts) -> Result<i32> {
    if let Some((n, e)) = &f.env {
        bail!("{} is a thin copy of {}: wtl build makes a lab from its lab file", n, e.lab);
    }
    let mut l = open("build", f, None, o)?;
    let home = l.home();
    if envs::load(&home, &l.name)?.is_some() {
        bail!("a thin copy is called {} already: wtl build would make the lab {} from {}", l.name, l.name, l.lab_file.display());
    }
    let _s = l.lock(Part::Saved, Mode::Exclusive)?;
    let _v = l.lock(Part::Live, Mode::Exclusive)?;
    l.recover_self(true)?;
    if l.zero_done.is_file() {
        l.migrate_vars()?;
        ok(&format!("lab {} is built already", l.name));
        return Ok(0);
    }
    l.check_tools_now()?;
    l.prepare()?;
    Ok(0)
}

/// `wtl rebuild --lab L`: delete the lab, then build it again. `hard` (the 0.8.0 form): a
/// running lab is stopped hard first.
pub fn rebuild(f: &Found, o: &RunOpts, delete_copies: bool, hard: bool) -> Result<i32> {
    if let Some((n, e)) = &f.env {
        bail!(
            "{} is a thin copy: wtl rebuild makes a lab from its lab file again. A fresh copy: wtl delete --lab {} && wtl copy-thin --lab {} --name {}",
            n,
            n,
            e.parent(),
            n
        );
    }
    let mut l = open("rebuild", f, None, o)?;
    let _s = l.lock(Part::Saved, Mode::Exclusive)?;
    let _v = l.lock(Part::Live, Mode::Exclusive)?;
    l.recover_self(true)?;
    if l.is_running() && !hard {
        bail!("lab {} is running: wtl stop --lab {} first", l.name, l.arg);
    }
    delete_copies_of(&l, delete_copies, "rebuild")?;
    if l.is_running() {
        log(&format!("lab {} is running: stopping it hard (as wtl 0.8.0 did)", l.name));
    }
    l.restore()?;
    for vm in l.vm_names() {
        for p in [l.zero_disk(&vm), l.run_disk(&vm), l.clean_marker(&vm), l.boot_info_file(&vm)] {
            let _ = std::fs::remove_file(p);
        }
        for p in [l.cur_vars(&vm), l.saved_vars(&vm)].into_iter().flatten() {
            let _ = std::fs::remove_file(p);
        }
    }
    l.clear_discs(&l.vm_names());
    let _ = std::fs::remove_file(&l.zero_done);
    let _ = std::fs::remove_file(l.st("0-state.json.pending"));
    let _ = std::fs::remove_dir_all(l.st("frozen"));
    ok(&format!("lab {}: deleted (its results stay); building it again", l.name));
    l.check_tools_now()?;
    l.prepare()?;
    Ok(0)
}

/// The copies (and other labs) that read from lab L: none, or deleted with `delete_copies`
/// (when none of them runs); else refuse, listing them.
fn delete_copies_of(l: &MultiLab, delete_copies: bool, what: &str) -> Result<()> {
    let home = l.home();
    let deps = dependants_of(&home, &l.name);
    if deps.is_empty() {
        return Ok(());
    }
    if !delete_copies {
        bail!(
            "lab {} has thin copies that read from it: {}. wtl {} would break them: delete them first (wtl delete --lab NAME), or add --delete-copies",
            l.name,
            deps.join(" "),
            what
        );
    }
    delete_copy_set(&home, &deps)
}

/// Delete the copies DEPS (`--delete-copies`): all of them, or (one runs or is locked) none;
/// a copy of a copy (0.8.0) before the copy it reads from.
fn delete_copy_set(home: &Home, deps: &[String]) -> Result<()> {
    let locks = lock_all(home, deps, "delete").context("--delete-copies: nothing was deleted")?;
    let running = running_labs(home, deps);
    if !running.is_empty() {
        // wtl stop cannot open a copy whose original's lab file is gone: the pids always work
        let pids: Vec<String> =
            running.iter().flat_map(|n| qemus_in(&home.state_dir.join(n), Some(n))).map(|(_, p)| p.to_string()).collect();
        let one = running.len() == 1;
        bail!(
            "--delete-copies: {} still running ({}); stop {} first (wtl stop --lab NAME), or end {} QEMU (kill {})",
            if one { "a copy is" } else { "copies are" },
            running.join(" "),
            if one { "it" } else { "them" },
            if one { "its" } else { "their" },
            pids.join(" ")
        );
    }
    for d in deletion_order(home, deps) {
        delete_locked(home, &d)?;
        ok(&format!("deleted thin copy {}", d));
    }
    drop(locks);
    Ok(())
}

/// `wtl delete --lab L`. `hard` (the 0.8.0 `rm`): a running lab is stopped hard first.
pub fn delete(f: &Found, delete_copies: bool, hard: bool) -> Result<i32> {
    let l = open("delete", f, None, &RunOpts::default())?;
    let home = l.home();
    let _s = l.lock(Part::Saved, Mode::Exclusive)?;
    let _v = l.lock(Part::Live, Mode::Exclusive)?;
    recover(&home, &l.name, true)?;
    if l.is_running() {
        if !hard {
            bail!("lab {} is running: wtl stop --lab {} first (with --kill if it does not shut down)", l.name, l.arg);
        }
        l.stop_vms()?;
    }
    delete_copies_of(&l, delete_copies, "delete")?;
    drop((_s, _v));
    delete_folder(&home, &l.name)?;
    gc_frozen(&home);
    ok(&format!("lab {} deleted", l.name));
    Ok(0)
}

/// `wtl delete --lab NAME` of a lab or copy that cannot be opened any more (its lab file is
/// gone or has an error; the caller has said why). As `delete`: refused while it runs (`hard`,
/// the 0.8.0 `rm`: its QEMUs are stopped hard), and its interrupted save is finished first.
/// `wtl stop` cannot open it either, so a refusal names the QEMUs to end.
pub fn delete_orphan(name: &str, delete_copies: bool, hard: bool) -> Result<i32> {
    let home = Home::resolve()?;
    let dir = home.state_dir.join(name);
    if !util::is_safe_name(name) || !(dir.join(envs::ENV_JSON).is_file() || dir.join("0-state.json").is_file()) {
        bail!("no lab {} (wtl list shows the labs)", name);
    }
    let _s = lock_other(&home, name, Part::Saved, Mode::Exclusive, "delete")?;
    let _v = lock_other(&home, name, Part::Live, Mode::Exclusive, "delete")?;
    recover(&home, name, true)?;
    let running = qemus_in(&dir, Some(name));
    if !running.is_empty() && !hard {
        bail!(
            "lab {} is running ({}), and wtl stop cannot open it (above). End its QEMU first (kill {}), then run wtl delete --lab {} again (or repair the lab file named above: then wtl stop --lab {} works)",
            name,
            running.iter().map(|(vm, _)| vm.as_str()).collect::<Vec<_>>().join(" "),
            running.iter().map(|(_, p)| p.to_string()).collect::<Vec<_>>().join(" "),
            name,
            name
        );
    }
    let deps = dependants_of(&home, name);
    if !deps.is_empty() && !delete_copies {
        bail!("lab {} has thin copies that read from it: {} (--delete-copies deletes them first)", name, deps.join(" "));
    }
    if !deps.is_empty() {
        delete_copy_set(&home, &deps)?;
    }
    if !running.is_empty() {
        log(&format!("lab {} is running: stopping it hard (as wtl 0.8.0 did)", name));
    }
    log(&format!("lab {}: deleting what is left of it", name));
    delete_locked(&home, name)?;
    drop((_s, _v));
    gc_frozen(&home);
    ok(&format!("lab {} deleted", name));
    Ok(0)
}

/// `wtl start`'s limit without --timeout, for machines on the hypervisor (an emulated one gets
/// [`EMULATED_SLOWDOWN`] times as long).
const START_TIMEOUT_S: u64 = 1800;

/// `wtl start`: boot what is off, on its unsaved changes; with MOUNTS on every machine, or
/// with CONFIG the run file's mounts where `wtl test` puts them (on the machines with steps).
pub fn start(f: &Found, config: Option<(PathBuf, Run)>, mounts: &[(String, String)], o: &RunOpts) -> Result<i32> {
    let by_config = config.is_some();
    let mut l = open("start", f, config, o)?;
    let home = l.home();
    let _v = l.lock(Part::Live, Mode::Exclusive)?;
    let _o = l.lock_original()?;
    l.recover_self(false)?;
    l.require_built()?;
    l.migrate_vars()?;
    expiry_sweep(&home, std::slice::from_ref(&l.name));
    // a run file's mounts: MultiLab put them on the machines with steps, as for wtl test
    for vm in &mut l.vms {
        vm.steps.clear();
        if !by_config {
            vm.mounts = mounts.to_vec();
        }
    }
    let asked = l.vms.iter().any(|v| !v.mounts.is_empty());
    l.check_mount_limit()?;
    let running = l.running_vms();
    for vm in &running {
        let had: BootInfo =
            std::fs::read_to_string(l.boot_info_file(vm)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let want = BootInfo { mounts: l.vm(vm).mounts.clone(), show: l.show };
        if (asked || l.show) && had != want {
            bail!(
                "{} runs already, with other mounts or display: wtl stop --lab {}, then start it with these (the mounts are not remembered)",
                vm,
                l.arg
            );
        }
    }
    let todo: Vec<String> = l.vm_names().into_iter().filter(|v| !running.contains(v)).collect();
    if todo.is_empty() {
        ok(&format!("lab {} is running already", l.name));
        l.touch_use();
        l.take_late_licenses();
        l.license_report();
        l.summary();
        return Ok(0);
    }
    l.check_tools_now()?;
    // without --timeout: 30 minutes, times the slowdown of an emulated machine among them
    if o.timeout.is_none() {
        let slow = todo.iter().map(|v| l.slow(v)).max().unwrap_or(1);
        l.set_limit(START_TIMEOUT_S * slow as u64);
        if slow > 1 {
            log(&format!(
                "an emulated machine boots (no hardware virtualization for it): waiting up to {} (--timeout sets it)",
                util::format_duration(Duration::from_secs(l.timeout_s))
            ));
        }
    }
    let how = if todo.iter().any(|v| l.run_disk(v).is_file()) { "with its unsaved changes" } else { "from its saved state" };
    log(&format!("lab {}: starting {} ({})", l.name, todo.join(" "), how));
    l.boot_and_wait(&todo, false)?;
    l.touch_use();
    l.take_late_licenses();
    l.license_report();
    l.summary();
    Ok(0)
}

/// `wtl stop`: shut down cleanly (members first, the DC last), or with `kill` cut the power.
pub fn stop(f: &Found, kill: bool) -> Result<i32> {
    let mut l = open("stop", f, None, &RunOpts::default())?;
    let _v = l.lock(Part::Live, Mode::Exclusive)?;
    l.recover_self(false)?;
    let running = l.running_vms();
    if running.is_empty() {
        lanhub::stop(&l.state);
        ok(&format!("lab {} is off", l.name));
        return Ok(0);
    }
    if kill {
        l.stop_vms()?;
        ok(&format!(
            "lab {}: power cut on {}. Its changes are kept, but it is not cleanly stopped (save and copy-thin need a clean stop: wtl start and wtl stop, or wtl reset)",
            l.name,
            running.join(" ")
        ));
        return Ok(0);
    }
    let stuck = l.stop_clean()?;
    if !stuck.is_empty() {
        err(&format!(
            "{} did not shut down within {}; it keeps running (and so does what it needs). wtl stop --lab {} --kill cuts the power",
            stuck.join(" "),
            l.stop_limit_text(),
            l.arg
        ));
        return Ok(EXIT_FAILED);
    }
    ok(&format!("lab {} is off (its unsaved changes are kept)", l.name));
    Ok(0)
}

/// `wtl reset`: power off and go back to the saved state.
pub fn reset(f: &Found) -> Result<i32> {
    let mut l = open("reset", f, None, &RunOpts::default())?;
    let _v = l.lock(Part::Live, Mode::Exclusive)?;
    l.recover_self(false)?;
    l.require_built()?;
    let had = l.has_unsaved();
    l.reset_now()?;
    ok(&format!("lab {} is back at its saved state (off){}", l.name, if had { "; its unsaved changes are gone" } else { "" }));
    Ok(0)
}

/// `wtl save`
pub fn save(f: &Found, delete_copies: bool) -> Result<i32> {
    let mut l = open("save", f, None, &RunOpts::default())?;
    let _s = l.lock(Part::Saved, Mode::Exclusive)?;
    let _v = l.lock(Part::Live, Mode::Exclusive)?;
    let _o = l.lock_original()?;
    l.recover_self(true)?;
    l.require_built()?;
    l.require_usable()?;
    l.migrate_vars()?;
    delete_copies_of(&l, delete_copies, "save")?;
    l.stop_for("save")?;
    if !l.has_unsaved() {
        ok(&format!("lab {}: nothing to save (no unsaved changes)", l.name));
        l.touch_use();
        return Ok(0);
    }
    l.require_clean("save")?;
    l.save_now()?;
    l.touch_use();
    ok(&format!("lab {} saved: its unsaved changes are now part of its saved state (it is off)", l.name));
    Ok(0)
}

/// What `wtl copy-thin` makes.
#[derive(Default)]
pub struct CopyReq {
    /// the new lab's name (default: the original's name and 4 random characters)
    pub name: Option<String>,
    pub note: String,
    /// `30d` or `never` (default [`DEFAULT_EXPIRES`])
    pub expires: Option<String>,
    /// `--rename-machine KEY=NAME` (also the 0.8.0 `--rename` forms)
    pub renames: Vec<String>,
    /// the 0.8.0 `--rename` gives a machine named by its key alone `KEY-<suffix>`, the suffix
    /// being the part of the new name after the source's
    pub suffix: Option<String>,
}

/// `wtl copy-thin`: a new lab from the source's current state (with its unsaved changes),
/// sitting directly on the original. Returns the new lab's name.
pub fn copy_thin(f: &Found, r: &CopyReq) -> Result<String> {
    envs::check_note(&r.note)?;
    let mut src = open("copy-thin", f, None, &RunOpts::default())?;
    let home = src.home();
    let original = src.original();
    let name = match &r.name {
        Some(n) => {
            check_new_name(&home, n)?;
            n.clone()
        }
        None => {
            let mut pick = None;
            for _ in 0..50 {
                let n = format!("{}-{}", original, envs::random_suffix());
                if check_new_name(&home, &n).is_ok() {
                    pick = Some(n);
                    break;
                }
            }
            pick.ok_or_else(|| anyhow!("no free name for a copy of {}", original))?
        }
    };
    // the renames first: a bad --rename-machine fails before anything is made
    let current: Vec<(String, String)> = src.vms.iter().map(|v| (v.name.clone(), v.hostname.clone())).collect();
    let suffix = r.suffix.clone().unwrap_or_else(|| name.strip_prefix(&format!("{}-", original)).unwrap_or(&name).to_string());
    let renamed = envs::plan_renames(&src.name, &current, &suffix, &r.renames)?;
    if !r.renames.is_empty() && renamed.is_empty() {
        bail!("--rename-machine {}: nothing to rename (every name is already the machine's)", r.renames.join(","));
    }
    let _sv = src.lock(Part::Live, Mode::Exclusive)?;
    src.recover_self(false)?;
    let _ss = src.lock(Part::Saved, Mode::Shared)?;
    let _so = src.lock_original()?;
    let _ns = lock_other(&home, &name, Part::Saved, Mode::Exclusive, "copy-thin")?;
    let _nl = lock_other(&home, &name, Part::Live, Mode::Exclusive, "copy-thin")?;
    src.require_built()?;
    src.migrate_vars()?;
    src.require_usable()?;
    expiry_sweep(&home, std::slice::from_ref(&src.name));
    src.stop_for("copy-thin")?;
    src.require_clean("copy-thin")?;
    let qi = QemuImg { exe: Path::new(&src.env.qemu_img) };
    let mut plan = Vec::new();
    for vm in src.vm_names() {
        plan.push((vm.clone(), src.copy_layers(&vm)?));
    }
    let origs: Vec<&String> = plan.iter().map(|(_, (_, _, o))| o).collect();
    if origs.iter().any(|o| *o != origs[0]) {
        bail!(
            "{}'s machines are made on the disks of different labs ({}); copy the original instead",
            src.name,
            origs.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" ")
        );
    }
    let orig_name = origs.first().map(|s| s.to_string()).unwrap_or_else(|| original.clone());
    let need: u64 = plan.iter().flat_map(|(_, (ls, _, _))| ls.iter()).map(|p| layers::allocated(p)).sum();
    src.check_space(need, &format!("copying lab {}", src.name))?;
    let tmp = make_tmp(&home, "copy", &name, None)?;
    let made = (|| -> Result<EnvFile> {
        for (vm, (ls, bottom, _)) in &plan {
            if !ls.is_empty() {
                log(&format!("  {}: {} layer(s) onto {}'s saved disk", vm, ls.len(), orig_name));
            }
            let staged = tmp.join(format!("{}-0.qcow2", vm));
            qi.flatten(ls, bottom, &staged, &tmp)?;
            layers::sync_file(&staged)?;
            if let (Some(c), Some(s)) = (src.cur_vars(vm), src.saved_vars(vm)) {
                let from = if c.is_file() { c } else { s };
                if from.is_file() {
                    let k = src.fw_kind(src.vm(vm)).unwrap_or("OVMF_VARS");
                    layers::copy_file(&from, &tmp.join(format!("{}-0-{}.fd", vm, k)))?;
                }
            }
        }
        crash_point("copy:staged");
        let id = envs::random_hex(8);
        let mut z = read_zero(&src.zero_done);
        z.lab = name.clone();
        z.id = id.clone();
        z.lab_file = String::new();
        z.note = String::new();
        write_file(&tmp.join("0-state.json"), pyjson::dumps(&z))?;
        let lan_port = match &src.lab.network {
            Some(_) => Some(envs::pick_lan_port(&home, &lab_ports(&home))?),
            None => None,
        };
        let e = EnvFile {
            format: 2,
            lab: orig_name.clone(),
            lab_file: util::canon(&src.lab_file),
            id,
            note: r.note.clone(),
            created_at: chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(),
            zero_id: String::new(),
            frozen: PathBuf::new(),
            lan_port,
            parent: src.name.clone(),
            hostnames: src.own_hostnames(),
            rename_state: None,
            rename_from: None,
            renamed: IndexMap::new(),
            expires: Some(r.expires.clone().unwrap_or_else(|| DEFAULT_EXPIRES.to_string())),
            last_used: Some(stamp(now())),
            expiry_warned_at: None,
        };
        envs::save(&tmp, &e)?;
        crash_point("copy:before-rename");
        Ok(e)
    })();
    let e = match made {
        Ok(e) => e,
        Err(err) => {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(err.context(format!("copying lab {} failed; nothing was made, {} is unchanged", src.name, src.name)));
        }
    };
    let dst = home.state_dir.join(&name);
    if dst.exists() {
        let _ = std::fs::remove_dir_all(&tmp);
        bail!("there is a lab {} already", name);
    }
    std::fs::rename(&tmp, &dst).with_context(|| format!("cannot move {} to {}", tmp.display(), dst.display()))?;
    let _ = std::fs::remove_file(dst.join("owner.json"));
    layers::sync_dir(&home.state_dir);
    src.touch_use();
    ok(&format!(
        "lab {}: a thin copy of {}{} ({})",
        name,
        src.name,
        if src.name != orig_name { format!(", made on {}", orig_name) } else { String::new() },
        if src.has_unsaved() { "with its unsaved changes, as its saved state" } else { "its saved state" }
    ));
    if !renamed.is_empty() {
        drop((_ns, _nl));
        rename_copy(&name, renamed, &current)?;
    }
    match e.expires.as_deref() {
        Some("never") | None => log(&format!("lab {} never expires", name)),
        Some(d) => log(&format!("lab {} expires after {} without use (wtl set --lab {} --expires never keeps it)", name, d, name)),
    }
    Ok(name)
}

/// `--rename-machine` on a new copy: boot it on its unsaved changes, rename the machines,
/// stop it cleanly and save, so the new names are its saved state. On failure the copy keeps
/// running for a look, `rename_state` "failed" (only status, exec, start, stop, reset and
/// delete work on it; reset brings back the source's names).
fn rename_copy(name: &str, renamed: IndexMap<String, String>, current: &[(String, String)]) -> Result<()> {
    let home = Home::resolve()?;
    let (lf, lab, t) = open_env(&home, name)?.ok_or_else(|| anyhow!("lab {} was not saved", name))?;
    let (_, mut ef) = t.clone();
    ef.rename_from = Some(current.iter().filter(|(k, _)| renamed.contains_key(k)).cloned().collect());
    ef.hostnames.extend(renamed.clone());
    ef.renamed = renamed;
    ef.rename_state = Some("pending".into());
    let mut l = MultiLab::new("copy-thin", &lf, None, None, lab, &RunOpts::default(), Some((name.to_string(), ef.clone())))?;
    let _s = l.lock(Part::Saved, Mode::Exclusive)?;
    let _v = l.lock(Part::Live, Mode::Exclusive)?;
    let _o = l.lock_original()?;
    // "pending" only once the locks are held; from here on every failure ends "failed"
    envs::save(&home.state_dir.join(name), &ef)?;
    crash_point("copy:rename-pending");
    let r = l.check_tools_now().and_then(|_| l.rename_machines()).and_then(|_| {
        l.require_clean("the rename")?;
        l.save_now()
    });
    let Some(mut f) = l.envf.clone() else { bail!("not a copy") };
    f.rename_state = Some(if r.is_ok() { "done" } else { "failed" }.to_string());
    if r.is_ok() {
        f.rename_from = None;
    }
    envs::save(&l.state, &f)?;
    l.envf = Some(f);
    match r {
        Ok(()) => Ok(()),
        Err(e) => {
            err(&format!(
                "renaming the machines of lab {} failed. It keeps running for a look (wtl status, wtl exec); wtl reset --lab {} goes back to the names of the lab it was copied from, wtl delete --lab {} deletes it",
                name, name, name
            ));
            Err(e)
        }
    }
}

/// `wtl set`: a note on any lab, when a copy expires.
pub fn set(f: &Found, note: Option<&str>, expires: Option<&str>) -> Result<i32> {
    if note.is_none() && expires.is_none() {
        bail!("nothing to set: give --note or --expires");
    }
    if let Some(n) = note {
        envs::check_note(n)?;
    }
    let mut l = open("set", f, None, &RunOpts::default())?;
    let _v = l.lock(Part::Live, Mode::Exclusive)?;
    l.require_usable()?;
    match l.envf.clone() {
        Some(mut e) => {
            if let Some(n) = note {
                e.note = n.to_string();
            }
            if let Some(x) = expires {
                e.expires = Some(x.to_string());
            }
            e.last_used = Some(stamp(now()));
            e.expiry_warned_at = None;
            envs::save(&l.state, &e)?;
            l.envf = Some(e);
        }
        None => {
            if expires.is_some() {
                bail!(
                    "--expires works on thin copies only; lab {} is an original (built from {}), which never expires",
                    l.name,
                    l.lab_file.display()
                );
            }
            l.require_built()?;
            let mut z = read_zero(&l.zero_done);
            z.note = note.unwrap_or_default().to_string();
            envs::write_atomic(&l.zero_done, pyjson::dumps(&z).as_bytes())?;
        }
    }
    let what: Vec<String> =
        [note.map(|n| format!("note {:?}", n)), expires.map(|x| format!("expires {}", x))].into_iter().flatten().collect();
    ok(&format!("lab {}: {}", l.name, what.join(", ")));
    Ok(0)
}

/// How `wtl test` treats the lab's unsaved changes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TestMode {
    /// refuse when there are any
    InPlace,
    /// discard them first (`--reset`)
    Reset,
    /// test a temporary copy of the saved state (`--throwaway`)
    Throwaway,
}

/// A new results folder `<state>/runs/<kind>/<time>-<lab id>/` (`-2`, `-3`... for another one
/// in the same second): (its id, its path).
fn new_run_dir(state: &Path, kind: &str, lab_id: &str) -> Result<(String, PathBuf)> {
    // `<time>-<lab id>` (0.8.0's WTL_RUN_ID); `-2`, `-3`... for another one in the same second
    let base = format!("{}-{}", chrono::Local::now().format("%Y%m%d-%H%M%S"), lab_id);
    let dir = state.join("runs").join(kind);
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    for n in 1.. {
        let id = if n == 1 { base.clone() } else { format!("{}-{}", base, n) };
        let p = dir.join(&id);
        match std::fs::create_dir(&p) {
            Ok(()) => {
                crate::jobrec::set_run_dir(&p);
                return Ok((id, p));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("cannot create {}", p.display())),
        }
    }
    unreachable!()
}

/// The status a test's result.json says for an error that ended it.
fn error_status(e: &anyhow::Error) -> &'static str {
    match e.downcast_ref::<Exit>() {
        Some(Exit(3)) => "timeout",
        _ => "error",
    }
}

/// `wtl test --config FILE`
pub fn test(config: &Path, lab: Option<&str>, mode: TestMode, o: &RunOpts) -> Result<i32> {
    let (f, cpath, run) = resolve_config(config, lab)?;
    if mode == TestMode::Throwaway {
        return test_throwaway(&f, cpath, run, o);
    }
    let mut l = open("test", &f, Some((cpath, run)), o)?;
    let home = l.home();
    let _v = l.lock(Part::Live, Mode::Exclusive)?;
    let _o = l.lock_original()?;
    l.recover_self(false)?;
    l.require_built()?;
    l.migrate_vars()?;
    if let Some(e) = &l.envf {
        if !e.usable() {
            bail!("lab {}'s rename failed or did not finish: wtl reset --lab {} first", l.name, l.arg);
        }
    }
    expiry_sweep(&home, std::slice::from_ref(&l.name));
    l.check_mount_limit()?;
    if mode == TestMode::Reset {
        if l.has_unsaved() || l.is_running() {
            log(&format!("lab {}: discarding its unsaved changes (--reset)", l.name));
        }
        l.reset_now()?;
    } else if l.is_running() || l.has_unsaved() {
        bail!(
            "lab {} has unsaved changes{}: wtl test --reset discards them first, --throwaway tests its saved state in a temporary copy, wtl save --lab {} keeps them",
            l.name,
            if l.is_running() { " (it is running)" } else { "" },
            l.arg
        );
    }
    l.check_tools_now()?;
    let (id, res) = new_run_dir(&l.state, "test", &l.instance().id)?;
    l.run_id = id.clone();
    l.set_last_run(&format!("runs/test/{}", id));
    l.begin_record(&res);
    log(&format!("{}: booting {} machines from the saved state", l.what(), l.vms.len()));
    let r = l.boot_and_test(&res);
    let code = finish_test(&l, &res, r);
    l.touch_use();
    prune_results(&l.state, "test", 20, true);
    if code != 2 {
        l.summary();
        eprintln!("  the lab stays on with the run's mounts: wtl exec --lab {} --on MACHINE --run ...; wtl stop --lab {}", l.arg, l.arg);
    }
    Ok(code)
}

/// Write a test's result.json and report it; returns the exit code. A test that broke off
/// keeps the steps that ended and those that started (`exit: "unfinished"`).
fn finish_test(l: &MultiLab, res: &Path, r: Result<(i32, Vec<StepResult>)>) -> i32 {
    let (status, code, steps) = match r {
        Ok((status, steps)) => {
            let n = steps.len();
            let word = if status == 0 { "ok" } else { "failed" };
            l.write_result(res, word, steps);
            let config = l.config.as_ref().and_then(|c| c.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            eprintln!("  config: {}  ->  {}", config, if status == 0 { "ALL STEPS OK" } else { "A STEP FAILED" });
            eprintln!("  results: {} (per machine: <name>/step*.txt, screen.png; result.json = summary)", res.display());
            (word, status, n)
        }
        Err(e) => {
            let steps = l.kept_steps();
            let n = steps.len();
            let word = error_status(&e);
            l.write_result(res, word, steps);
            eprintln!("  results: {}", res.display());
            (word, exit_code(Err(e)), n)
        }
    };
    l.record_event("test_end", json!({ "status": status, "exit_code": code, "steps": steps }));
    code
}

/// `wtl test --throwaway`: the steps in a temporary lab on the saved state of F, deleted
/// afterwards; the results go to F's runs/.
fn test_throwaway(f: &Found, cpath: PathBuf, run: Run, o: &RunOpts) -> Result<i32> {
    let mut src = open("test", f, None, &RunOpts::default())?;
    let home = src.home();
    // an interrupted save of the source is finished first: the test must not boot on
    // half-swapped saved disks (refused while another command holds the saved state)
    src.recover_self(false)?;
    let _ss = src.lock(Part::Saved, Mode::Shared)?;
    let _so = src.lock_original()?;
    src.require_built()?;
    src.require_usable()?;
    src.migrate_vars()?;
    expiry_sweep(&home, std::slice::from_ref(&src.name));
    if src.is_running() || src.has_unsaved() {
        log(&format!("lab {}: its unsaved changes are not used (nor touched): the test runs on its saved state", src.name));
    }
    let tag = format!("{}-t{}", src.name, envs::random_hex(4));
    let tmp = make_tmp(&home, "throwaway", &src.name, Some(&tag))?;
    let mut lab = f.lab.clone();
    if let Some(n) = lab.network.as_mut() {
        n.lan_port = envs::pick_lan_port(&home, &lab_ports(&home))?;
    }
    let mut opts = o.clone();
    opts.throwaway = Some((tag.clone(), tmp.clone(), src.state.clone()));
    let r = (|| -> Result<i32> {
        let mut l = MultiLab::new("test", &f.lab_file, Some(cpath), Some(run), lab, &opts, f.env.clone())?;
        l.check_mount_limit()?;
        l.check_tools_now()?;
        let (id, res) = new_run_dir(&src.state, "test", &l.instance().id)?;
        l.run_id = id.clone();
        l.results = Some(res.clone());
        src.set_last_run(&format!("runs/test/{}", id));
        l.begin_record(&res);
        log(&format!("{}: booting {} machines in a throwaway copy of its saved state", src.what(), l.vms.len()));
        let r = l.boot_and_test(&res);
        let code = finish_test(&l, &res, r);
        let names = l.vm_names();
        // the guests' evaluation reports belong to the lab tested (the same Windows installs)
        l.store_license(&names);
        for vm in &names {
            let f = format!("{}.license.json", vm);
            if let Ok(d) = std::fs::read(l.st(&f)) {
                let _ = write_file(&src.state.join(&f), d);
            }
        }
        let _ = l.stop_vms();
        Ok(code)
    })();
    for (_, pid) in qemus_in(&tmp, Some(&tag)) {
        sys::kill_hard(pid);
    }
    lanhub::stop(&tmp);
    let _ = std::fs::remove_dir_all(&tmp);
    prune_results(&src.state, "test", 20, true);
    // a test counts as use of the lab it tested (a thin copy's expiry)
    src.touch_use();
    log(&format!("the throwaway copy is deleted; lab {} is untouched", src.name));
    r
}

/// Keep the newest KEEP results in `<state>/runs/<kind>/` (and with `keep_failed` the newest
/// one whose status is not "ok" or "running"), and those a process that lives still writes;
/// delete the others.
fn prune_results(state: &Path, kind: &str, keep: usize, keep_failed: bool) {
    let dir = state.join("runs").join(kind);
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    let mut runs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    // newest first: by the time the name starts with (to the second), then by when the folder
    // was last written (several in one second)
    let key = |p: &PathBuf| {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let time: String = name.chars().take(15).collect();
        let m = std::fs::metadata(p).and_then(|m| m.modified()).ok();
        (time, m)
    };
    runs.sort_by_key(|p| std::cmp::Reverse(key(p)));
    if runs.len() <= keep {
        return;
    }
    // a test still running (or one that died without its end) is not a failed one
    let result = |p: &Path| {
        let text = std::fs::read_to_string(p.join("result.json")).ok()?;
        serde_json::from_str::<Value>(&text).ok()
    };
    let failed = |p: &Path| result(p).is_some_and(|v| !matches!(v["status"].as_str(), Some("ok" | "running")));
    let running = |p: &Path| {
        result(p).filter(|v| v["status"] == "running").and_then(|v| v["pid"].as_u64()).is_some_and(|pid| sys::pid_alive(pid as u32))
    };
    let newest_failed = if keep_failed { runs.iter().find(|p| failed(p)).cloned() } else { None };
    let mut gone = 0;
    for p in runs.iter().skip(keep) {
        if Some(p) == newest_failed.as_ref() || running(p) {
            continue;
        }
        if std::fs::remove_dir_all(p).is_ok() {
            gone += 1;
        }
    }
    if gone > 0 {
        log(&format!(
            "deleted {} older {} result(s) from {} (the newest {}{} are kept)",
            gone,
            kind,
            dir.display(),
            keep,
            if keep_failed { " and the newest failed one" } else { "" }
        ));
    }
}

impl MultiLab {
    /// Where one `wtl exec`'s results go.
    pub(super) fn exec_results_dir(&self, id: &str) -> PathBuf {
        self.state.join("runs").join("exec").join(format!("{}-{}", chrono::Local::now().format("%Y%m%d-%H%M%S"), id))
    }

    pub(super) fn prune_exec_results(&self) {
        prune_results(&self.state, "exec", 20, false);
    }

    /// Keep what the guests NAMES said about their Windows evaluation at this boot (`WTL
    /// LAB_LICENSE machine=.. minutes=N` on the serial log, evaluation editions only) in
    /// `<vm>.license.json`: the minutes left, when it was reported, and when it ends. The guest
    /// sends it right after its ready event, so it may not be there yet: then
    /// `<vm>.license.wait` remembers when the machine was ready, and the next command that
    /// looks ([`take_late_licenses`]: start, list, status, the next boot) keeps it.
    /// A 2003 / 2008 R2 machine's report is not kept: their images' evaluation ran out long
    /// ago by design (they keep working, with a watermark), and a new image does not help.
    pub(super) fn store_license(&self, names: &[String]) {
        let t = now();
        for vm in names {
            let wait = license_wait_file(&self.state, vm);
            let _ = std::fs::remove_file(&wait);
            if self.vm(vm).os.is_vhd() {
                continue;
            }
            if !take_license(&self.state, vm, t) {
                let _ = write_file(&wait, format!("{}\n", stamp(t)));
            }
        }
    }

    /// The evaluation reports that came after their machine's boot finished
    /// ([`take_late_licenses`]).
    pub(super) fn take_late_licenses(&self) {
        let running: Vec<String> = self.vm_names().into_iter().filter(|v| self.vm_pid(v).is_some()).collect();
        take_late_licenses(&self.state, &self.vm_names(), &running);
    }

    /// The guests' evaluation reports (`<vm>.license.json`): a warning for one that ran out
    /// or runs out within 7 days.
    fn license_report(&self) {
        for vm in self.vm_names() {
            let Some(v) =
                std::fs::read_to_string(self.st(&format!("{}.license.json", vm))).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok())
            else {
                continue;
            };
            let Some(min) = v["minutes"].as_i64() else { continue };
            if self.vm(&vm).os.is_vhd() {
                continue; // kept by an older wtl: see store_license
            }
            if min <= 0 {
                warn(&format!("{}: its Windows evaluation has expired (Windows shuts down every hour; a fresh base image: wtl build-image --os OS --replace --delete-labs)", vm));
            } else if min < 7 * 24 * 60 {
                warn(&format!("{}: its Windows evaluation runs out in {} day(s)", vm, min / (24 * 60)));
            }
        }
    }
}

// ------------------------------------------------------------------ evaluation reports

/// `<vm>.license.wait`: the machine was ready (at the time inside) before its LAB_LICENSE came.
fn license_wait_file(dir: &Path, vm: &str) -> PathBuf {
    dir.join(format!("{}.license.wait", vm))
}

/// The last `WTL LAB_LICENSE ... minutes=N` on VM's serial log in DIR into
/// `<vm>.license.json`, as reported at AT. False when there is none.
fn take_license(dir: &Path, vm: &str, at: chrono::DateTime<chrono::Utc>) -> bool {
    let Ok(raw) = std::fs::read(dir.join(format!("{}.serial.log", vm))) else { return false };
    let text = String::from_utf8_lossy(&raw);
    let Some(min) = text
        .lines()
        .rev()
        .filter(|l| l.contains("WTL LAB_LICENSE"))
        .find_map(|l| l.split_whitespace().find_map(|w| w.strip_prefix("minutes=")).and_then(|m| m.parse::<i64>().ok()))
    else {
        return false;
    };
    let v = json!({ "minutes": min, "reported_at": stamp(at), "expires_at": stamp(at + chrono::Duration::minutes(min.max(0))) });
    let _ = write_file(&dir.join(format!("{}.license.json", vm)), format!("{}\n", v));
    true
}

/// Keep the LAB_LICENSE reports of the machines VMS in DIR that came after their boot
/// finished (`<vm>.license.wait`), as reported when the machine was ready. A machine that is
/// off (not in RUNNING) sends nothing more: it stops waiting.
fn take_late_licenses(dir: &Path, vms: &[String], running: &[String]) {
    for vm in vms {
        let wait = license_wait_file(dir, vm);
        let Some(at) = read_trim(&wait) else { continue };
        let at = parse_stamp(at.trim()).unwrap_or_else(now);
        if take_license(dir, vm, at) || !running.contains(vm) {
            let _ = std::fs::remove_file(&wait);
        }
    }
}

// ------------------------------------------------------------------ expiry

/// Copies that went unused longer than their `expires`: warn the first time (and remember
/// it), delete when the warning is 7 days old, except a running lab, one in KEEP (named in
/// this command), one another `wtl` uses, one other labs read from, and when automatic
/// deletion is off.
fn expiry_sweep(home: &Home, keep: &[String]) {
    let t = now();
    // when copy E expired (None: it does not)
    let expired_at = |e: &EnvFile| -> Option<chrono::DateTime<chrono::Utc>> {
        let d = e.expires.as_deref().filter(|x| *x != "never").and_then(|x| util::parse_duration(x).ok())?;
        let last = e.last_used.as_deref().and_then(parse_stamp)?;
        let at = last + chrono::Duration::from_std(d).ok()?;
        (t >= at).then_some(at)
    };
    for (name, e) in envs::all(home) {
        if keep.contains(&name) || expired_at(&e).is_none() {
            continue;
        }
        let dir = home.state_dir.join(&name);
        match e.expiry_warned_at.as_deref().and_then(parse_stamp) {
            None => {
                // env.json is written under the copy's live lock: take it (skip a copy another
                // wtl uses now) and read it again under it
                let Ok(_l) = lock_other(home, &name, Part::Live, Mode::Exclusive, "expiry") else { continue };
                let Ok(Some(mut e)) = envs::load(home, &name) else { continue };
                let Some(last) = e.last_used.as_deref().and_then(parse_stamp) else { continue };
                if expired_at(&e).is_none() || e.expiry_warned_at.is_some() {
                    continue;
                }
                let unsaved = layers::qcow2_files(&dir)
                    .iter()
                    .any(|p| p.parent() == Some(dir.as_path()) && !util::basename(&p.to_string_lossy()).ends_with("-0.qcow2"));
                warn(&format!(
                    "lab {} expired: not used since {} (it expires after {}){}. It is deleted from {} on; wtl set --lab {} --expires never keeps it",
                    name,
                    day(last),
                    e.expires.as_deref().unwrap_or_default(),
                    if unsaved { ", and it has unsaved changes" } else { "" },
                    day(t + chrono::Duration::days(EXPIRY_GRACE_DAYS)),
                    name
                ));
                e.expiry_warned_at = Some(stamp(t));
                let _ = envs::save(&dir, &e);
            }
            Some(w) if t >= w + chrono::Duration::days(EXPIRY_GRACE_DAYS) => {
                let why_not = if !home.auto_delete_expired {
                    Some("automatic deletion is off")
                } else if !qemus_in(&dir, Some(&name)).is_empty() {
                    Some("it is running")
                } else if lock::in_use(&home.state_dir, &name) {
                    Some("another wtl uses it")
                } else if !dependants_of(home, &name).is_empty() {
                    Some("other labs read from it")
                } else {
                    None
                };
                if why_not.is_some() {
                    continue;
                }
                // under its locks, from env.json as it is now (a use or a `set` since the
                // first read voids the warning)
                let Ok(locks) = lock_all(home, std::slice::from_ref(&name), "expiry") else { continue };
                let still = envs::load(home, &name).ok().flatten().filter(|e| expired_at(e).is_some()).and_then(|e| e.expiry_warned_at);
                if still.as_deref().and_then(parse_stamp).is_none_or(|w| t < w + chrono::Duration::days(EXPIRY_GRACE_DAYS))
                    || !qemus_in(&dir, Some(&name)).is_empty()
                {
                    continue;
                }
                match delete_locked(home, &name) {
                    Ok(()) => log(&format!("deleted lab {}: it expired (warned on {})", name, day(w))),
                    Err(err) => warn(&format!("lab {} expired, but could not be deleted: {:#}", name, err)),
                }
                drop(locks);
            }
            _ => {}
        }
    }
}

// ------------------------------------------------------------------ list, status

/// The allocated bytes of the files under DIR, each file once (hard links).
fn folder_size(dir: &Path) -> u64 {
    let mut seen = std::collections::HashSet::new();
    let mut total = 0;
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                todo.push(e.path());
            } else if ft.is_file() {
                if let Some(id) = layers::file_id(&e.path()) {
                    if !seen.insert(id) {
                        continue;
                    }
                }
                total += layers::allocated(&e.path());
            }
        }
    }
    total
}

/// One lab as `list` and `status` show it.
fn lab_row(home: &Home, name: &str) -> Value {
    let dir = home.state_dir.join(name);
    let e = envs::load(home, name).ok().flatten();
    let z = read_zero(&dir.join("0-state.json"));
    let running: Vec<String> = qemus_in(&dir, Some(name)).into_iter().map(|(m, _)| m).collect();
    take_late_licenses(&dir, &z.machines, &running);
    let unsaved = z.machines.iter().any(|m| dir.join(format!("{}.qcow2", m)).is_file());
    let clean = running.is_empty()
        && z.machines.iter().all(|m| !dir.join(format!("{}.qcow2", m)).is_file() || dir.join(format!("{}.clean", m)).is_file());
    let (expires_at, deletable_from) = match &e {
        Some(e) => {
            let d = e
                .expires
                .as_deref()
                .filter(|x| *x != "never")
                .and_then(|x| util::parse_duration(x).ok())
                .and_then(|d| chrono::Duration::from_std(d).ok());
            let last = e.last_used.as_deref().and_then(parse_stamp);
            let at = d.zip(last).map(|(d, l)| stamp(l + d));
            let del = e.expiry_warned_at.as_deref().and_then(parse_stamp).map(|w| stamp(w + chrono::Duration::days(EXPIRY_GRACE_DAYS)));
            (at, del)
        }
        None => (None, None),
    };
    let eval = z
        .machines
        .iter()
        .filter_map(|m| std::fs::read_to_string(dir.join(format!("{}.license.json", m))).ok())
        .filter_map(|t| serde_json::from_str::<Value>(&t).ok())
        .filter_map(|v| v["expires_at"].as_str().map(str::to_string))
        .min();
    json!({
        "name": name,
        "original": e.as_ref().map(|e| e.lab.clone()),
        "running": !running.is_empty(),
        "unsaved": unsaved,
        "clean": clean,
        "size_bytes": folder_size(&dir),
        "expires": e.as_ref().and_then(|e| e.expires.clone()),
        "expires_at": expires_at,
        "deletable_from": deletable_from,
        "eval_expires_at": eval,
        "note": e.as_ref().map(|e| e.note.clone()).unwrap_or(z.note.clone()),
    })
}

/// `wtl list`
pub fn list(json_out: bool) -> Result<i32> {
    let home = Home::resolve()?;
    let mut names: Vec<String> = std::fs::read_dir(&home.state_dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| !n.starts_with('+') && util::is_safe_name(n))
                .filter(|n| {
                    let d = home.state_dir.join(n);
                    d.join("0-state.json").is_file() || d.join(envs::ENV_JSON).is_file()
                })
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    let rows: Vec<Value> = names.iter().map(|n| lab_row(&home, n)).collect();
    if json_out {
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(0);
    }
    if rows.is_empty() {
        log("no labs yet (wtl build --lab LAB builds one)");
        return Ok(0);
    }
    println!("{:<24} {:<16} {:<8} {:<16} {:>9}  {:<26} NOTE", "NAME", "ORIGINAL", "STATE", "CHANGES", "SIZE", "EXPIRES");
    for r in &rows {
        // "unclean" only for a lab that is off: a running one is not stopped at all yet
        let running = r["running"].as_bool() == Some(true);
        let changes = match (r["unsaved"].as_bool() == Some(true), r["clean"].as_bool() == Some(true) || running) {
            (false, _) => "none",
            (true, true) => "unsaved",
            (true, false) => "unsaved, unclean",
        };
        let expires = match (r["deletable_from"].as_str(), r["expires_at"].as_str(), r["expires"].as_str()) {
            (Some(d), _, _) => format!("deletable from {}", &d[..10.min(d.len())]),
            (None, Some(a), _) if parse_stamp(a).is_some_and(|a| a <= now()) => "expired, not warned".to_string(),
            (None, Some(a), _) => a[..10.min(a.len())].to_string(),
            (None, None, Some("never")) => "never".to_string(),
            // a copy without an expiry (made by 0.8.0) never expires; an original has none
            _ if r["original"].is_string() => "never".to_string(),
            _ => "-".to_string(),
        };
        let mut note = r["note"].as_str().unwrap_or("").to_string();
        if let Some(ev) = r["eval_expires_at"].as_str() {
            note = format!("[evaluation ends {}] {}", &ev[..10.min(ev.len())], note).trim_end().to_string();
        }
        println!(
            "{:<24} {:<16} {:<8} {:<16} {:>9}  {:<26} {}",
            r["name"].as_str().unwrap_or(""),
            r["original"].as_str().unwrap_or("-"),
            if r["running"].as_bool() == Some(true) { "running" } else { "off" },
            changes,
            util::human_size(r["size_bytes"].as_u64().unwrap_or(0)),
            expires,
            note
        );
    }
    Ok(0)
}

/// `wtl status`
pub fn status(f: &Found, config: Option<(PathBuf, Run)>, on: Option<&str>, json_out: bool) -> Result<i32> {
    let o = RunOpts { machine: on.map(str::to_string), ..Default::default() };
    let l = open("status", f, config, &o)?;
    let home = l.home();
    let mut row = lab_row(&home, &l.name);
    let built = l.zero_done.is_file();
    let z = read_zero(&l.zero_done);
    let machines: Vec<Value> = l
        .vms
        .iter()
        .filter(|v| l.only.as_ref().is_none_or(|m| m.eq_ignore_ascii_case(&v.name)))
        .map(|v| {
            let running = l.machine_running(&v.name);
            json!({
                "key": v.name,
                "computer_name": v.hostname,
                "os": v.os.key,
                "ip": v.ip,
                "running": running,
                "unsaved": l.run_disk(&v.name).is_file(),
                "vnc": if running { read_trim(&l.st(&format!("{}.vnc", v.name))) } else { None },
            })
        })
        .collect();
    row["built"] = Value::from(built);
    row["built_at"] = if built { Value::from(z.built_at.clone()) } else { Value::Null };
    row["lab_file"] = Value::from(l.lab_file.to_string_lossy().into_owned());
    row["machines"] = Value::from(machines.clone());
    row["copies"] = Value::from(envs::all(&home).into_iter().filter(|(_, e)| e.lab == l.name).map(|(n, _)| n).collect::<Vec<_>>());
    row["last_test"] = l.last_run().map(|p| Value::from(p.to_string_lossy().into_owned())).unwrap_or(Value::Null);
    if let Some(e) = &l.envf {
        row["copied_from"] = Value::from(e.parent().to_string());
        row["rename_state"] = e.rename_state.clone().map(Value::from).unwrap_or(Value::Null);
    }
    if json_out {
        println!("{}", serde_json::to_string_pretty(&row)?);
        return Ok(0);
    }
    match &l.envf {
        Some(e) => println!(
            "lab {} (a thin copy of {}{}; id {}): {}, {} machines",
            l.name,
            e.lab,
            if e.parent() != e.lab { format!(", copied from {}", e.parent()) } else { String::new() },
            e.id,
            l.mode_text(),
            l.vms.len()
        ),
        None => println!("lab {} ({}): {}, {} machines", l.name, l.lab_file.display(), l.mode_text(), l.vms.len()),
    }
    if let Some(n) = row["note"].as_str().filter(|n| !n.is_empty()) {
        println!("  note: {}", n);
    }
    if built {
        let state =
            match (row["running"].as_bool() == Some(true), row["unsaved"].as_bool() == Some(true), row["clean"].as_bool() == Some(true)) {
                (true, _, _) => "running (it has unsaved changes)",
                (false, false, _) => "off, no unsaved changes",
                (false, true, true) => "off, unsaved changes",
                (false, true, false) => "off, unsaved changes, not cleanly stopped",
            };
        if l.envf.is_some() {
            println!("  built {}; {}", z.built_at, state);
        } else {
            println!("  built {} (id {}); {}", z.built_at, l.zero_id(), state);
        }
        if let Some(ev) = row["eval_expires_at"].as_str() {
            println!("  Windows evaluation ends {} (as the guests last reported)", &ev[..10.min(ev.len())]);
        }
    } else {
        println!("  not built (wtl build --lab {})", l.arg);
    }
    if let Some(e) = &l.envf {
        if let Some(st) = &e.rename_state {
            let r: Vec<String> = e.renamed.iter().map(|(k, n)| format!("{} -> {}", k, n)).collect();
            println!("  renamed ({}): {}", st, r.join(", "));
        }
        match (row["deletable_from"].as_str(), row["expires_at"].as_str()) {
            (Some(d), _) => println!("  expired: deletable from {}", d),
            (None, Some(a)) => println!("  expires {} unless used", a),
            _ => println!("  never expires"),
        }
    }
    for m in &machines {
        let v = l.vm(m["key"].as_str().unwrap_or(""));
        let role = match (v.role, l.lab.is_ad()) {
            (Role::Dc, _) => "dc",
            (Role::Member, true) => "member",
            (Role::Member, false) => "single",
        };
        let st =
            if m["running"].as_bool() == Some(true) { format!("running {}", m["vnc"].as_str().unwrap_or("")) } else { "off".to_string() };
        let host = if v.hostname != v.name { format!("  computer name {}", v.hostname) } else { String::new() };
        let ip = if v.ip.is_empty() { "-" } else { v.ip.as_str() };
        println!("  {:<15} {:<6} {:<7} {:<15} {}{}", v.name, role, v.os.key, ip, st, host);
    }
    if let Some(c) = row["copies"].as_array().filter(|c| !c.is_empty()) {
        let names: Vec<&str> = c.iter().filter_map(Value::as_str).collect();
        println!("  thin copies: {}", names.join(" "));
    }
    if let Some(t) = row["last_test"].as_str() {
        println!("  last test: {}", t);
    }
    Ok(0)
}

/// `wtl exec`: returns the exit code (the command's, or one of the EXIT_*).
pub fn exec(f: &Found, config: Option<(PathBuf, Run)>, on: Option<&str>, x: &ExecReq) -> i32 {
    let r = (|| -> Result<i32> {
        let o = RunOpts { machine: on.map(str::to_string), ..Default::default() };
        let mut l = open("exec", f, config, &o)?;
        let _v = l.lock(Part::Live, Mode::Shared)?;
        if !l.is_running() {
            l.require_built()?;
        }
        l.touch_use();
        l.exec(x)
    })();
    match r {
        Ok(code) => code,
        Err(e) => match e.downcast_ref::<Exit>() {
            Some(Exit(code)) => *code,
            None => {
                err(&format!("{:#}", e));
                EXIT_ERROR
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_keeps_the_newest_failed_not_a_running_one() {
        let st = std::env::temp_dir().join(format!("wtl-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&st);
        let dir = st.join("runs/test");
        // 5 runs, oldest first: failed, ok, ok, running, ok
        let runs = ["failed", "ok", "ok", "running", "ok"];
        for (i, status) in runs.iter().enumerate() {
            let p = dir.join(format!("20260101-00000{}-x", i));
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("result.json"), format!("{{\"status\": \"{}\"}}", status)).unwrap();
        }
        prune_results(&st, "test", 3, true);
        let mut left: Vec<String> =
            std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["20260101-000000-x", "20260101-000002-x", "20260101-000003-x", "20260101-000004-x"]);
        let _ = std::fs::remove_dir_all(&st);
    }
}
