//! The lab runner: a lab (`labs/<name>.json`) and a run config (`<app>.json`), see
//! [`crate::labdef`]. [`crate::lab`] is its command line.
//!
//! A lab is one DC plus one or more domain-joined members, all on one private LAN (a multicast
//! group, `-netdev dgram`, which joins N VMs with no root; on Windows `wtl`'s own hub, see
//! [`crate::lanhub`]). It is built once into a frozen 0 state
//! (`<state_dir>/<lab>/<machine>-0.qcow2`, see [`crate::home`]) and every run starts from
//! throwaway overlays on top.
//!
//! Steps are **guest-driven**: each machine gets its ordered step list on its control disc and
//! runs its own steps top to bottom, reporting each over its serial log. A step that targets
//! several machines runs on them in parallel; per-machine order is kept. The host has no write
//! channel into a booted guest (mounts are read-only ISOs), so there is no host-enforced
//! barrier *between* different steps across machines — the simple model the user asked for.

use crate::assets;
use crate::envs::{self, EnvFile, Instance};
use crate::home::Home;
use crate::lab::{bound_vnc_display, build_base_images, indent_file, pick_vnc_display, read_trim, sock_path, write_file, BaseBuild};
use crate::labdef::{self, Lab, Role, Run, RunStep, StepAs};
use crate::logx::{err, log, ok, warn};
use crate::oslist::{self, OsInfo};
use crate::qemu::{self, Arch, Env, Lan, Opts};
use crate::qmp::{Addr, Qmp};
use crate::serialwait::{self, Outcome, Wait};
use crate::{lanhub, mkiso, outputs, pyjson, sys, util};
use anyhow::{anyhow, bail, Context, Result};
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

mod exec;
pub mod ops;
mod testrec;
pub use exec::{script_name, win_quote, ExecReq, EXIT_CANCELLED, EXIT_ERROR, EXIT_LAUNCH, EXIT_TIMEOUT};

/// Administratively-scoped IPv4 multicast group for the lab LAN (239.0.0.0/8 is site-local
/// and never routed off the host). Labs are isolated by their unique `lan_port`, not the group.
const LAN_GROUP: &str = "239.77.30.1";

/// Ends `wtl` with this exit code; the reason has already been printed.
#[derive(Debug)]
struct Exit(i32);
impl std::fmt::Display for Exit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "exit {}", self.0)
    }
}
impl std::error::Error for Exit {}

// --------------------------------------------------------------- the control-disc lab.json

/// `LAB\lab.json` on a machine's control disc, read by guest/lab.ps1. `fmt: "multi"` names
/// this format; guest/lab.ps1 refuses anything else (e.g. a disc from an older `wtl`).
#[derive(Serialize)]
struct LabJson<'a> {
    fmt: &'a str,
    /// "domain" (AD: a DC, the others join) or "workgroup" (standalone machines, local users)
    mode: &'a str,
    role: &'a str,
    /// the machine's key in the lab file (what run files and events name it by)
    machine: &'a str,
    /// its Windows computer name (the key, a lab file's `hostname`, or an environment's own);
    /// the build renames the machine to it, and lab.ps1 checks the logon against it
    hostname: &'a str,
    /// the machine has a lab LAN NIC (false for a single workgroup machine)
    lan: bool,
    /// the static IP on the lab LAN ("" without one)
    ip: &'a str,
    prefix: i64,
    /// the DC's IP: the DNS server of every machine ("" in workgroup mode)
    dc_ip: &'a str,
    lan_mac: &'a str,
    /// AD mode only ("" in workgroup mode)
    domain: &'a str,
    netbios: &'a str,
    admin_password: &'a str,
    /// every lab user: created on the DC in AD mode, on every machine in workgroup mode
    users: Vec<LabUser<'a>>,
    logon_user: &'a str,
    logon_password: &'a str,
    shutdown_when_ready: bool,
    /// how much longer the guest's own fixed waits are: 1 on the hypervisor, more for a
    /// machine the host emulates (an x64 guest on an Arm Mac starts PowerShell in ~50 s)
    slow: u32,
    /// this machine's server roles (`ad-ds` `ad-cs` `dhcp` `iis`), baked in during the build
    roles: Vec<&'a str>,
    /// Windows feature names to install during the build
    features: Vec<&'a str>,
    /// role options the guest needs during the build (null when the role is absent)
    ad_cs: Option<LabAdCs<'a>>,
    dhcp: Option<LabDhcp>,
    iis: Option<LabIis<'a>>,
    /// setup scripts run once during the build (empty on a run); staged on the control disc
    setup: Vec<LabSetup<'a>>,
    /// the per-machine run (null during the 0-state build and for `up`)
    run: Option<LabRun<'a>>,
    /// the boot that renames an environment's machines (null otherwise)
    rename: Option<LabRename<'a>>,
    /// the machine has an exec drive (a run or `up`): once its steps are done, lab.ps1 waits
    /// for `wtl exec` requests on it (SPEC.md, "wtl exec")
    exec: bool,
}

/// One machine's part of renaming an environment (`wtl up LAB --new --rename`): from its
/// 0-state name to `to` (the same for a machine that only re-requests its certificates), and
/// what depends on the name. The guest's rename script does it; see SPEC.md, "Renames".
#[derive(Serialize)]
struct LabRename<'a> {
    from: &'a str,
    to: &'a str,
    /// this machine hosts the CA: uninstall it before the rename, install it again after
    ca: bool,
    /// the lab's CA name, whose certificates are requested again ("" without a CA)
    ca_name: &'a str,
    /// a member whose CA or DHCP server needs the domain Administrator's session after the
    /// rename (phase rename-admin)
    admin: bool,
    /// re-authorize this machine's DHCP server under the new name
    dhcp: bool,
    /// the IIS test page to write again with the new name ("" without IIS)
    iis_site_path: &'a str,
    /// the lab has an auto-enrolling CA: drop the old machine certificate, request a new one
    reenroll: bool,
    /// the CA was reinstalled: also drop the logon user's old certificates
    reenroll_user: bool,
    /// the DC only: the members being renamed (old -> new computer name), whose old DNS
    /// records it deletes once their new ones are registered
    peers: IndexMap<&'a str, &'a str>,
}

#[derive(Serialize)]
struct LabAdCs<'a> {
    ca_name: &'a str,
    key_length: u32,
    validity_years: u32,
    autoenroll: bool,
}

#[derive(Serialize)]
struct LabDhcp {
    /// first and last IPs of the scope (full addresses, built from the subnet)
    start: String,
    end: String,
    /// the scope's /24 mask
    mask: String,
    /// router + DNS for the scope (the DC's IP)
    router: String,
}

#[derive(Serialize)]
struct LabIis<'a> {
    site_path: &'a str,
}

/// One setup script as the guest sees it: its path on the control disc (D:\LAB\setup\..) and
/// how to run it.
#[derive(Serialize)]
struct LabSetup<'a> {
    /// path on the staged control disc, e.g. `setup/configure.ps1` (under LAB\)
    file: &'a str,
    args: &'a str,
    /// "system" or a user name
    as_: &'a str,
    user: &'a str,
    password: &'a str,
}

#[derive(Serialize)]
struct LabUser<'a> {
    name: &'a str,
    password: &'a str,
    groups: Vec<&'a str>,
}

#[derive(Serialize)]
struct LabRun<'a> {
    /// the test run's id (empty for `wtl start`): the guest writes `C:\WTL\run\<id>.done` once
    /// its steps are done and never runs the steps of a run id that is done again (a reboot)
    id: &'a str,
    /// the drive letters this machine mounts
    mounts: Vec<LabMount<'a>>,
    steps: Vec<LabStep<'a>>,
    wait: i64,
    /// set in every step's environment (`WTL_NAME` -> value): the run's variables, then
    /// WTL_ENVIRONMENT, WTL_ENVIRONMENT_ID, WTL_MACHINE, WTL_RUN_ID
    env: IndexMap<String, String>,
}

#[derive(Serialize)]
struct LabMount<'a> {
    host: &'a str,
    letter: &'a str,
}

/// One step as the guest sees it on a given machine.
#[derive(Serialize)]
struct LabStep<'a> {
    /// 1-based index within this machine's step list
    n: i64,
    /// "system" | "logon" | "user"
    as_: &'a str,
    /// for "user": the account to run as (and its password); empty otherwise
    user: &'a str,
    password: &'a str,
    path: &'a str,
    args: &'a str,
    keep_running: bool,
    wait: i64,
}

// --------------------------------------------------------------- VM bookkeeping

/// One machine's runtime identity (name == the QEMU/state id).
struct Vm {
    name: String,
    /// the Windows computer name: the lab's (`hostname`, else the key) or an environment's own
    hostname: String,
    role: Role,
    os: OsInfo,
    mem: String,
    cpus: String,
    /// static IP on the lab LAN; empty without one
    ip: String,
    mac: String,
    logon: Option<String>,
    /// server roles baked into the 0 state (in declaration order)
    roles: Vec<labdef::LabRole>,
    /// Windows features installed during the build
    features: Vec<String>,
    /// setup scripts run once during the build
    setup: Vec<labdef::Setup>,
    ad_cs: Option<labdef::AdCsOpts>,
    dhcp: Option<labdef::DhcpOpts>,
    iis: Option<labdef::IisOpts>,
    /// this machine's steps (host-side), in order, with their 1-based index
    steps: Vec<(i64, RunStep)>,
    /// drive letters this machine's steps use (host path, letter)
    mounts: Vec<(String, String)>,
}

/// 0-state marker, written when the build is complete.
#[derive(Serialize, serde::Deserialize, Default)]
struct ZeroState {
    #[serde(default)]
    lab: String,
    #[serde(default)]
    built_at: String,
    #[serde(default)]
    machines: Vec<String>,
    /// what the guest scripts baked into it can do (see [`GUEST_FEATURES`]); none for a 0
    /// state built by an older `wtl`
    #[serde(default)]
    guest: Vec<String>,
    /// random, made with the 0 state (an environment's: its own id); empty in one built by an
    /// older `wtl` until something needs it ([`MultiLab::zero_id`])
    #[serde(default)]
    id: String,
    /// the lab file it was built from (an original; empty in a copy and in one built by an
    /// older `wtl`): what makes a state name like `lab-3f9a1c2b` usable as `--lab`
    #[serde(default, skip_serializing_if = "String::is_empty")]
    lab_file: String,
    /// `wtl set --note` on an original (a copy keeps its note in env.json)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    note: String,
}

/// A 0-state.json, or the default when it is missing or unreadable.
fn read_zero(p: &Path) -> ZeroState {
    std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// What this program's guest scripts can do once baked into a 0 state: `step-env` = the
/// SYSTEM worker sets the run's vars in a step's environment.
const GUEST_FEATURES: &[&str] = &["step-env"];

/// One step's outcome, written into runs/<id>/result.json.
#[derive(Serialize, Clone)]
struct StepResult {
    machine: String,
    /// who ran it: "system", "logon" (the machine's own user), or a user name
    user: String,
    /// per-machine 1-based step index
    n: i64,
    script: String,
    /// the guest's reported exit: a number, or "running"/"timeout"/"launchfail"; "unfinished"
    /// for a step that started and had not ended when the run broke off
    exit: String,
    expect_exit: i64,
    secs: f64,
    ok: bool,
}

/// The whole run's summary, written as runs/<id>/result.json.
#[derive(Serialize)]
struct RunResult {
    lab: String,
    /// the environment it ran in (the lab's own name for the lab itself) and its id
    environment: String,
    id: String,
    /// every machine's Windows computer name (key -> hostname)
    hostnames: IndexMap<String, String>,
    config: String,
    run_id: String,
    /// the run's variables and the values used (a secret one as `***`)
    vars: IndexMap<String, String>,
    /// "ok" if every step met its expect_exit, else "failed"; "timeout"/"error" when the run
    /// broke off; "running" while it runs
    status: String,
    steps: Vec<StepResult>,
}

pub struct MultiLab {
    env: Env,
    /// the WTL_* settings (defaults + environment), passed on to `wtl build-image`
    vars: HashMap<String, String>,
    /// install base images with Windows Update (--updates)
    updates: bool,
    cmd: &'static str,
    /// the state name (`<state_dir>/<name>/`)
    name: String,
    /// what its QEMU processes are called: `lab-<qemu_tag>-<machine>` (the name, except in a
    /// throwaway test)
    qemu_tag: String,
    /// how to name this lab on the `wtl` command line in hints: the name for a lab in the
    /// home's labs/ or a built-in one, the lab file's path for one anywhere else
    arg: String,
    lab_file: PathBuf,
    lab: Lab,
    /// the run config file (absolute), if any
    config: Option<PathBuf>,
    /// the run's variables with their values (empty without a run)
    run_vars: Vec<labdef::RunVar>,
    /// set when this is an environment (`wtl up LAB --new`), not the lab itself
    envf: Option<EnvFile>,
    /// `status LAB/MACHINE`: the one machine to show
    only: Option<String>,
    /// this run's id (`<time>-<id>`); empty outside `wtl run`
    run_id: String,
    /// the boot that renames an environment's machines is under way (`rename_machines`)
    renaming: bool,
    /// the machines being renamed by it (key -> old computer name, the parent's)
    rename_from: IndexMap<String, String>,
    show: bool,
    wait_s: i64,
    /// the whole command's limit (seconds), shown in timeout messages
    timeout_s: u64,
    /// the lab's state folder: its overlays, current UEFI variables, discs, logs
    state: PathBuf,
    /// where its saved state is (`<vm>-0.qcow2`, saved variables, 0-state.json): the state
    /// folder, except for a throwaway test, which runs on its lab's saved state
    zero_dir: PathBuf,
    zero_done: PathBuf,
    deadline: Instant,
    vms: Vec<Vm>,
    /// serial-log offset per machine (each wait continues where the last stopped)
    offsets: HashMap<String, u64>,
    /// the disk and discs each machine booted with, to start it again after a reboot
    /// ([`MultiLab::restart_vm`])
    media: HashMap<String, (PathBuf, Vec<PathBuf>)>,
    qmp_tcp: bool,
    /// a throwaway test (`test --throwaway`): its folder, logs included, is deleted when it ends
    throwaway: bool,
    /// a throwaway test's results folder: where a failure's logs and screenshot are kept
    results: Option<PathBuf>,
    /// a test's record in its results folder, kept up to date while it runs
    rec: Option<testrec::TestRec>,
    /// a test's machines with steps that are up while the others still boot: their guests
    /// run their steps already, so the boot waits read them too ([`MultiLab::feed_steps`])
    feed: Vec<String>,
    /// how a machine's run ended (LAB_RUN_DONE, LAB_FAIL, ERROR) when that was read before
    /// run_steps began
    held: HashMap<String, Outcome>,
    /// the test's steps that ended, one record a step (the last run of it)
    ended: Vec<StepResult>,
}

impl Vm {
    fn has_steps(&self) -> bool {
        !self.steps.is_empty()
    }
    /// The machine's CPU, from its OS (`win11-arm64` is arm64).
    fn arch(&self) -> Arch {
        Arch::parse(&self.os.arch).unwrap_or_default()
    }
}

/// How much longer the fixed waits (logon, power-off) are for an emulated machine: TCG runs
/// a Windows guest of another CPU (x64 on an Apple Silicon Mac) several times slower.
const EMULATED_SLOWDOWN: u32 = 6;

/// The base image name for a machine (`<images>/<name>.qcow2`). An OS installed from an ISO
/// has one image, `<os>`, for every role: the build generalizes it (sysprep), so each machine
/// gets its own SID on its first boot, and a DC and its members can share it. A VHD import
/// (2003, 2008 R2) is not generalized and keeps an image per role, `<os>-dc` for a domain
/// controller and `<os>-client` for any other machine: a member whose SID is the domain's (the
/// DC's) cannot join. An `<os>-dc` / `<os>-client` image an older wtl built is still used for
/// its role while there is no `<os>` image, so it is not installed again.
fn base_name(vm: &Vm, images: &Path) -> String {
    let per_role = format!("{}-{}", vm.os.key, if vm.role == Role::Dc { "dc" } else { "client" });
    if vm.os.is_vhd() {
        return per_role;
    }
    let shared = vm.os.key.clone();
    let has = |n: &str| images.join(format!("{}.qcow2", n)).is_file();
    if !has(&shared) && has(&per_role) {
        return per_role;
    }
    shared
}

/// The lab's name if LAB_FILE is a named lab: `<home>/labs/NAME.json`, or a built-in lab's copy
/// `<state_dir>/NAME/NAME.json` (see [`assets::lab_file`]).
fn named_lab(home: &Home, lab_file: &Path) -> Option<String> {
    let stem = util::stem(util::basename(&lab_file.to_string_lossy())).to_string();
    let dir = util::canon(lab_file).parent()?.to_path_buf();
    let builtin = assets::builtin_lab(&stem).is_some() && dir == util::canon(&home.state_dir.join(&stem));
    (dir == util::canon(&home.labs_dir()) || builtin).then_some(stem)
}

/// The name of a lab's state folder (`<state_dir>/<name>/`) and VMs. An explicit `name` in the
/// lab file wins. Otherwise a named lab (`labs/school.json`, or the built-in `school`) is
/// called by its name, and a lab file anywhere else gets its file name plus a short hash of its
/// absolute path (`/proj/wintest/lab.json` -> `lab-3f9a1c2b`), so two projects' `lab.json`
/// never share a 0 state.
pub fn state_name(home: &Home, lab_file: &Path, lab: &Lab) -> String {
    if let Some(n) = &lab.name {
        return n.clone();
    }
    if let Some(n) = named_lab(home, lab_file) {
        return n;
    }
    let stem = util::stem(util::basename(&lab_file.to_string_lossy())).to_string();
    let abs = util::canon(lab_file);
    // FNV-1a: stable across runs and platforms (unlike std's DefaultHasher)
    let mut h: u32 = 0x811c_9dc5;
    for b in abs.to_string_lossy().bytes() {
        h = (h ^ b as u32).wrapping_mul(0x0100_0193);
    }
    let stem: String = stem.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' }).collect();
    format!("{}-{:08x}", stem, h)
}

/// An environment to act on instead of the lab itself: its name and `env.json`.
pub type EnvTarget = (String, EnvFile);

/// The exit code of a command's result: an error that is a known exit code carries it (the
/// reason was printed already), any other error is printed and is 2.
pub fn exit_code(r: Result<i32>) -> i32 {
    match r {
        Ok(code) => code,
        Err(e) => match e.downcast_ref::<Exit>() {
            Some(Exit(code)) => *code,
            None => {
                err(&format!("{:#}", e));
                2
            }
        },
    }
}

/// Command-line options that apply to a JSON lab.
#[derive(Default, Clone)]
pub struct RunOpts {
    /// open the VM windows instead of VNC
    pub show: bool,
    /// install missing base images with Windows Update (hours)
    pub updates: bool,
    /// --wait: overrides the run's `wait` (seconds)
    pub wait: Option<i64>,
    /// --timeout: the whole command's limit in seconds (overrides the run's `timeout_min`)
    pub timeout: Option<u64>,
    /// `--on MACHINE`: only this machine
    pub machine: Option<String>,
    /// a throwaway test: run as this lab name in this folder, on the saved state in `zero_dir`
    pub throwaway: Option<(String, PathBuf, PathBuf)>,
}

// --------------------------------------------------------------- environments

/// The environment `name` (`wtl up LAB --new`), with its lab file and its lab (whose LAN port is
/// the environment's own); None if there is no such environment.
pub fn open_env(home: &Home, name: &str) -> Result<Option<(PathBuf, Lab, EnvTarget)>> {
    let Some(f) = envs::load(home, name)? else { return Ok(None) };
    if !f.lab_file.is_file() {
        bail!("lab {}: the lab file of its original, {}, is gone (wtl delete --lab {} deletes the copy)", name, f.lab_file.display(), name);
    }
    let mut lab = load_lab(&f.lab_file)?;
    if let (Some(n), Some(p)) = (lab.network.as_mut(), f.lan_port) {
        n.lan_port = p;
    }
    Ok(Some((f.lab_file.clone(), lab, (name.to_string(), f))))
}

/// The id in a 0-state.json; one built by an older `wtl` gets one now, saved in the file.
/// Empty when there is no such file.
fn zero_id_at(zero_done: &Path) -> String {
    let Ok(text) = std::fs::read_to_string(zero_done) else { return String::new() };
    let mut z: ZeroState = serde_json::from_str(&text).unwrap_or_default();
    if z.id.is_empty() {
        z.id = envs::random_hex(8);
        let _ = write_file(zero_done, pyjson::dumps(&z));
    }
    z.id
}

/// A machine key as the end of a variable name: `CL1` -> `CL1` (`WTL_HOST_CL1`); anything but
/// A-Z 0-9 becomes `_` (`web.1` -> `WEB_1`).
pub fn host_var(key: &str) -> String {
    key.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect()
}

/// Every lab LAN port the home's own and the built-in labs use.
fn lab_ports(home: &Home) -> Vec<u16> {
    let mut out = Vec::new();
    for name in assets::lab_names(home) {
        if let Ok(Some(f)) = assets::lab_file(home, &name) {
            if let Ok(l) = load_lab(&f) {
                out.extend(l.network.map(|n| n.lan_port));
            }
        }
    }
    out
}

impl MultiLab {
    fn new(
        cmd: &'static str,
        lab_file: &Path,
        config: Option<PathBuf>,
        run: Option<Run>,
        lab: Lab,
        opts: &RunOpts,
        target: Option<EnvTarget>,
    ) -> Result<MultiLab> {
        let (show, updates, wait_override, timeout_override) = (opts.show, opts.updates, opts.wait, opts.timeout);
        let home = Home::resolve()?;
        let lab_name = match &target {
            Some((n, _)) => n.clone(),
            None => state_name(&home, lab_file, &lab),
        };
        let name = lab_name.clone();
        // the QEMU processes' name (`lab-<tag>-<machine>`): a throwaway test's are its own
        let qemu_tag = opts.throwaway.as_ref().map(|(n, _, _)| n.clone()).unwrap_or_else(|| lab_name.clone());
        if !util::is_safe_name(&name) {
            bail!("bad lab name {:?} (from {}; set \"name\" in the lab file)", name, lab_file.display());
        }
        let mut vars = qemu::seed_vars(&home);
        // the JSON lab carries its own admin password; keep WTL_PASSWORD only as the fallback
        // Env still needs the WTL_* machinery, so build it from the seeded vars.
        vars.insert("WTL_PASSWORD".into(), lab.admin_password.clone());
        let env = Env::from_vars(&home, &vars)?;
        let wtl_qmp = std::env::var("WTL_QMP").unwrap_or_default();
        let qmp_tcp = match wtl_qmp.as_str() {
            "tcp" => true,
            "unix" => false,
            "" => !cfg!(unix),
            other => bail!("WTL_QMP={} must be tcp or unix", other),
        };

        let oslist = assets::oslist(&home)?;
        let (state, zero_dir) = match &opts.throwaway {
            Some((_, s, z)) => (s.clone(), z.clone()),
            None => (home.state_dir.join(&name), home.state_dir.join(&name)),
        };
        std::fs::create_dir_all(&state).with_context(|| format!("cannot create {}", state.display()))?;

        let wait_s = wait_override.or_else(|| run.as_ref().map(|r| r.wait)).unwrap_or(60);
        let timeout_s = timeout_override.or_else(|| run.as_ref().map(|r| (r.timeout_min.max(0) as u64).saturating_mul(60))).unwrap_or(7200);
        if wait_s <= 0 {
            bail!("--wait must be a positive integer");
        }

        // one Vm per machine, in lab order, with its resolved OS and its steps/mounts
        let mut vms = Vec::new();
        for (i, m) in lab.machines.iter().enumerate() {
            let os = oslist::lookup(&oslist, &m.os)
                .ok_or_else(|| anyhow!("{}: machine {}: unknown os {:?} (see lib/oslist.conf)", lab_file.display(), m.name, m.os))?;
            // VHD-import OSes (Server 2003 / 2008 R2) run standalone only for now: no domain,
            // no roles/features/setup, no lab LAN. The guest scripts refuse these too; checking
            // here fails the lab cleanly before anything boots.
            if os.is_vhd() {
                if lab.mode != labdef::Mode::Workgroup {
                    bail!("{}: machine {}: {} is supported standalone only (not in an AD domain) yet", lab_file.display(), m.name, m.os);
                }
                if lab.network.is_some() {
                    bail!(
                        "{}: machine {}: {} is supported standalone only, so its lab cannot have a \"network\" yet",
                        lab_file.display(),
                        m.name,
                        m.os
                    );
                }
                for (what, empty) in [("roles", m.roles.is_empty()), ("features", m.features.is_empty()), ("setup", m.setup.is_empty())] {
                    if !empty {
                        bail!("{}: machine {}: {} does not support \"{}\" yet (standalone only)", lab_file.display(), m.name, m.os, what);
                    }
                }
            }
            if m.role == Role::Dc && os.kind != "server" {
                bail!("{}: machine {}: os {} is a client OS and cannot be the domain controller", lab_file.display(), m.name, m.os);
            }
            // server roles and Windows features need a server OS (Install-WindowsFeature is not
            // on a client)
            if os.kind != "server" {
                if let Some(r) = m.roles.first() {
                    bail!(
                        "{}: machine {}: the {:?} role needs a server OS, but {} is a client OS",
                        lab_file.display(),
                        m.name,
                        r.as_str(),
                        m.os
                    );
                }
                if let Some(f) = m.features.first() {
                    bail!(
                        "{}: machine {}: feature {:?} needs a server OS (Install-WindowsFeature), but {} is a client OS",
                        lab_file.display(),
                        m.name,
                        f,
                        m.os
                    );
                }
            }
            let idx = 0x10 + i; // MAC/host-id suffix, DC/first = 0x10
            vms.push(Vm {
                name: m.name.clone(),
                hostname: target.as_ref().and_then(|(_, f)| f.hostnames.get(&m.name).cloned()).unwrap_or_else(|| m.hostname.clone()),
                role: m.role,
                os,
                mem: m.mem.to_string(),
                cpus: m.cpus.to_string(),
                ip: m.ip.clone().unwrap_or_default(),
                mac: format!("52:54:00:4c:41:{:02x}", idx),
                logon: m.logon.clone(),
                roles: m.roles.clone(),
                features: m.features.clone(),
                setup: m.setup.clone(),
                ad_cs: m.ad_cs.clone(),
                dhcp: m.dhcp.clone(),
                iis: m.iis.clone(),
                steps: Vec::new(),
                mounts: Vec::new(),
            });
        }
        if let Some(m) = &opts.machine {
            if !vms.iter().any(|v| v.name.eq_ignore_ascii_case(m)) {
                let names: Vec<&str> = vms.iter().map(|v| v.name.as_str()).collect();
                bail!("{} has no machine {} (machines: {})", name, m, names.join(" "));
            }
        }
        // distribute the run's steps to the machines they target (keeping per-machine order)
        if let Some(r) = &run {
            let mut counter: HashMap<String, i64> = HashMap::new();
            for step in &r.steps {
                for mname in &step.on {
                    let n = counter.entry(mname.clone()).or_insert(0);
                    *n += 1;
                    let vm = vms.iter_mut().find(|v| &v.name == mname).expect("resolve checked targets");
                    // the 2003 / 2008 R2 guest scripts start only a file by its path
                    if vm.os.is_vhd() && labdef::run_kind(&step.run) != labdef::RunKind::Path {
                        bail!(
                            "{}: run {:?} on {}: {} starts only a path with a drive (X:/setup.bat, C:/Windows/System32/ipconfig.exe; a cmd built-in via a .bat)",
                            name,
                            step.run,
                            mname,
                            vm.os.display
                        );
                    }
                    vm.steps.push((*n, step.clone()));
                }
            }
            // every machine that runs steps gets all of the run's drives: a step's program may
            // read files from other mounted drives (an install script on Y: installing X:\app.msi)
            for vm in &mut vms {
                if !vm.steps.is_empty() {
                    vm.mounts = r.mounts.clone();
                }
            }
        }

        // how hints name the lab, as `--lab` finds it now: a "name" once it is built (a 0-state.json
        // leads that name to the lab file), a lab file's name in labs/ (or a built-in lab), else
        // the lab file's path
        let arg = match &target {
            Some((n, _)) => n.clone(),
            None => {
                let canon = util::canon(lab_file);
                let finds = |n: &str| {
                    ops::lookup_name(&home, n).ok().flatten().is_some_and(|g| g.env.is_none() && util::canon(&g.lab_file) == canon)
                };
                match named_lab(&home, lab_file) {
                    _ if lab.name.is_some() && finds(&lab_name) => lab_name.clone(),
                    Some(n) => n,
                    None => canon.to_string_lossy().into_owned(),
                }
            }
        };
        let now = Instant::now();
        let limit = Duration::from_secs(timeout_s);
        Ok(MultiLab {
            qemu_tag,
            zero_done: zero_dir.join("0-state.json"),
            zero_dir,
            env,
            vars,
            updates,
            cmd,
            arg,
            name,
            lab_file: lab_file.to_path_buf(),
            lab,
            config,
            run_vars: run.as_ref().map(|r| r.vars.clone()).unwrap_or_default(),
            envf: target.map(|(_, f)| f),
            only: opts.machine.clone(),
            run_id: String::new(),
            renaming: false,
            rename_from: IndexMap::new(),
            show,
            wait_s,
            timeout_s,
            state,
            deadline: now.checked_add(limit).unwrap_or(now + Duration::from_secs(100 * 365 * 86400)),
            vms,
            offsets: HashMap::new(),
            media: HashMap::new(),
            qmp_tcp,
            throwaway: opts.throwaway.is_some(),
            results: None,
            rec: None,
            feed: Vec::new(),
            held: HashMap::new(),
            ended: Vec::new(),
        })
    }

    fn st(&self, f: &str) -> PathBuf {
        self.state.join(f)
    }
    fn zero_disk(&self, vm: &str) -> PathBuf {
        self.zero_dir.join(format!("{}-0.qcow2", vm))
    }
    fn run_disk(&self, vm: &str) -> PathBuf {
        self.st(&format!("{}.qcow2", vm))
    }
    fn vm_names(&self) -> Vec<String> {
        self.vms.iter().map(|v| v.name.clone()).collect()
    }
    fn vm(&self, name: &str) -> &Vm {
        self.vms.iter().find(|v| v.name == name).expect("known vm")
    }
    /// 1 for a machine on the hypervisor, [`EMULATED_SLOWDOWN`] for an emulated one.
    fn slow(&self, name: &str) -> u32 {
        if self.env.accel_for(self.vm(name).arch()) == qemu::Accel::Tcg && !self.env.fast {
            EMULATED_SLOWDOWN
        } else {
            1
        }
    }
    /// The DC's name (None in workgroup mode).
    fn dc_name(&self) -> Option<String> {
        self.vms.iter().find(|v| v.role == Role::Dc).map(|v| v.name.clone())
    }
    /// The machines that are not the DC, in lab order.
    fn member_names(&self) -> Vec<String> {
        self.vms.iter().filter(|v| v.role == Role::Member).map(|v| v.name.clone()).collect()
    }
    /// "domain lab.local" or "workgroup", for log lines.
    fn mode_text(&self) -> String {
        if self.lab.is_ad() {
            format!("domain {}", self.lab.domain())
        } else {
            "workgroup".into()
        }
    }

    // ---------------------------------------------------------------- QMP (per machine)

    fn read_pid(&self, vm: &str) -> Option<u32> {
        read_trim(&self.st(&format!("{}.pid", vm)))?.trim().parse().ok()
    }
    /// The pid of `vm`'s QEMU while it runs: the pid file's process, alive and called
    /// `lab-<tag>-<vm>` (a pid file left by a QEMU that died can name another program by now).
    fn vm_pid(&self, vm: &str) -> Option<u32> {
        self.read_pid(vm).filter(|p| self.is_ours(vm, *p))
    }
    /// Is PID (still) `vm`'s QEMU? Checked before every signal: the pid may have been reused.
    fn is_ours(&self, vm: &str, pid: u32) -> bool {
        sys::pid_alive(pid) && ops::is_qemu_named(pid, &format!("lab-{}-{}", self.qemu_tag, vm))
    }

    fn qmp_addr(&self, vm: &str) -> Addr {
        if let Some(a) = read_trim(&self.st(&format!("{}.qmp.addr", vm))).filter(|a| !a.is_empty()) {
            return Addr::parse(&a);
        }
        Addr::Unix(sock_path(self.st(&format!("{}.qmp", vm)), &format!("lab-{}-{}", self.qemu_tag, vm)))
    }

    fn new_qmp_addr(&self, vm: &str) -> Result<Addr> {
        let addr_file = self.st(&format!("{}.qmp.addr", vm));
        if self.qmp_tcp {
            let port = crate::lab::free_port().context("no free TCP port for QMP")?;
            let a = Addr::Tcp(format!("127.0.0.1:{}", port));
            write_file(&addr_file, format!("{}\n", a))?;
            return Ok(a);
        }
        let _ = std::fs::remove_file(&addr_file);
        let a = self.qmp_addr(vm);
        if let Addr::Unix(p) = &a {
            let _ = std::fs::remove_file(p);
        }
        Ok(a)
    }

    fn qmp(&self, vm: &str) -> Option<Qmp> {
        self.qmp_within(vm, 10).ok()
    }
    /// The machine's monitor, every answer of which may take SECS (`WTL_TEST_QMP_TIMEOUT` caps
    /// it in tests).
    fn qmp_within(&self, vm: &str, secs: u64) -> Result<Qmp> {
        let cap = std::env::var("WTL_TEST_QMP_TIMEOUT").ok().and_then(|v| v.parse().ok()).unwrap_or(secs);
        Qmp::connect(&self.qmp_addr(vm), Duration::from_secs(secs.min(cap))).with_context(|| format!("cannot reach {}'s QEMU monitor", vm))
    }
    fn vm_status(&self, vm: &str) -> String {
        self.qmp(vm).and_then(|mut q| q.status().ok()).unwrap_or_default()
    }
    fn qmp_quit(&self, vm: &str) -> bool {
        self.qmp(vm).is_some_and(|mut q| q.quit().is_ok())
    }
    fn qmp_cmd(&self, vm: &str, name: &str) {
        if let Some(mut q) = self.qmp(vm) {
            let _ = q.cmd(name, None);
        }
    }
    fn screendump(&self, vm: &str, out: &Path) -> bool {
        self.qmp(vm).is_some_and(|mut q| q.screendump(out).is_ok())
    }

    // ---------------------------------------------------------------- waiting

    fn interrupted(&self) -> anyhow::Error {
        crate::jobrec::mark_cancelled();
        eprintln!();
        if self.throwaway {
            warn(&format!("interrupted; the throwaway copy is stopped and deleted (lab {} is untouched)", self.name));
        } else {
            warn(&format!("interrupted; VMs may still be running (wtl status --lab {} / wtl stop --lab {})", self.arg, self.arg));
        }
        Exit(2).into()
    }
    fn nap(&self, secs: f64) -> Result<()> {
        if sys::nap(secs) {
            Ok(())
        } else {
            Err(self.interrupted())
        }
    }
    fn settle(&self, secs: f64) -> Result<()> {
        if self.env.fast {
            Ok(())
        } else {
            self.nap(secs)
        }
    }
    /// The command's limit is SECS from now on.
    fn set_limit(&mut self, secs: u64) {
        let now = Instant::now();
        self.timeout_s = secs;
        self.deadline = now.checked_add(Duration::from_secs(secs)).unwrap_or(now + Duration::from_secs(100 * 365 * 86400));
    }
    fn remaining(&self) -> f64 {
        self.deadline.saturating_duration_since(Instant::now()).as_secs_f64()
    }

    // ---------------------------------------------------------------- stop / restore / status

    /// Cut every machine's power, the members' first and the DC's last: QMP `quit`, else a
    /// signal. One that heard it has a minute to write what it holds; one whose monitor is
    /// silent hangs, and has 5 s. Then it is killed.
    fn stop_vms(&self) -> Result<()> {
        let mut order = self.vm_names();
        order.sort_by_key(|n| if self.vm(n).role == Role::Dc { 1 } else { 0 });
        let mut going = Vec::new();
        for vm in &order {
            let Some(pid) = self.vm_pid(vm) else { continue };
            let heard = self.qmp_quit(vm);
            if !heard && self.is_ours(vm, pid) {
                sys::terminate(pid);
            }
            going.push((vm, pid, Instant::now() + Duration::from_secs(if heard { 60 } else { 5 })));
        }
        for (vm, pid, until) in going {
            while self.is_ours(vm, pid) && Instant::now() < until {
                self.nap(0.2)?;
            }
            if self.is_ours(vm, pid) {
                warn(&format!("{}'s QEMU does not stop, killing it", vm));
                sys::kill_hard(pid);
                let end = Instant::now() + Duration::from_secs(10);
                while self.is_ours(vm, pid) && Instant::now() < end {
                    self.nap(0.1)?;
                }
                if self.is_ours(vm, pid) {
                    bail!("{}'s QEMU (pid {}) could not be killed", vm, pid);
                }
            }
        }
        for vm in &order {
            let _ = std::fs::remove_file(self.st(&format!("{}.pid", vm)));
        }
        // every VM is off: the lab's LAN hub (WTL_LAN=hub) has nobody left to serve
        lanhub::stop(&self.state);
        Ok(())
    }

    fn restore(&self) -> Result<()> {
        self.stop_vms()?;
        for vm in self.vm_names() {
            let _ = std::fs::remove_file(self.run_disk(&vm));
        }
        Ok(())
    }

    fn freeze_off(&self, vm: &str) -> Result<bool> {
        let Some(pid) = self.vm_pid(vm) else {
            return Ok(true);
        };
        self.qmp_cmd(vm, "system_powerdown");
        // six minutes by the clock, asked again after one (longer emulated): a round is as long
        // as the monitor takes to answer
        let slow = self.slow(vm) as u64;
        let (limit, again) = (Duration::from_secs(360 * slow), Duration::from_secs(60 * slow));
        let (t0, mut asked) = (Instant::now(), false);
        while self.is_ours(vm, pid) && self.vm_status(vm) != "shutdown" {
            if t0.elapsed() >= limit {
                return Ok(!self.is_ours(vm, pid));
            }
            if !asked && t0.elapsed() >= again {
                self.qmp_cmd(vm, "system_powerdown");
                asked = true;
            }
            self.nap(0.2)?;
        }
        if self.is_ours(vm, pid) {
            self.end_qemu(vm, pid);
        }
        Ok(true)
    }

    /// A run on a 0 state whose SYSTEM worker predates step variables: its `system` and
    /// other-user steps run without the run's vars and WTL_ENVIRONMENT... in their environment
    /// (`${...}` still works).
    fn warn_old_worker(&self) {
        let runs_by_worker = self.vms.iter().any(|v| v.steps.iter().any(|(_, s)| s.as_ != StepAs::Logon));
        if !runs_by_worker {
            return;
        }
        let z: ZeroState = std::fs::read_to_string(&self.zero_done).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        if !z.guest.iter().any(|f| f == "step-env") {
            let fix = match &self.envf {
                Some(f) => format!("wtl rebuild --lab {} --delete-copies, then a new wtl copy-thin, fixes it", f.lab),
                None => format!("wtl rebuild --lab {} fixes it", self.arg),
            };
            warn(&format!(
                "{}'s saved state was built before step variables: steps run as \"system\" or another user will not see the run's vars or WTL_ENVIRONMENT, WTL_MACHINE... as environment variables (${{...}} in the config still works); {}",
                self.what(),
                fix
            ));
        }
    }

    /// This 0 state's id, made with it. A 0 state built by an older `wtl` gets one now, saved in
    /// its 0-state.json. Empty while there is no 0 state.
    fn zero_id(&self) -> String {
        zero_id_at(&self.zero_done)
    }

    /// The boot that renames a new copy's machines (`renamed` in its env.json), on its
    /// unsaved changes (saved by the caller once it worked). In tiers, each finished before the next
    /// boots: the DC (members can only rename through a DC that has its new name), then the CA
    /// hosts (members get their certificates from the CA under its new name), then the rest. A
    /// machine with a rename block reports LAB_RENAMED; the DC then waits until the renamed
    /// members registered their new names and deletes their old DNS records (LAB_DNS_CLEAN).
    /// Then every machine shuts down cleanly.
    fn rename_machines(&mut self) -> Result<()> {
        let Some(f) = self.envf.clone() else { bail!("not a copy") };
        let from = f.rename_from.clone().unwrap_or_default();
        self.rename_from = f
            .renamed
            .keys()
            .map(|k| {
                (
                    k.clone(),
                    from.get(k).cloned().unwrap_or_else(|| self.lab.machine(k).map(|m| m.hostname.clone()).unwrap_or_else(|| k.clone())),
                )
            })
            .collect();
        let plan: Vec<String> = f.renamed.iter().map(|(k, n)| format!("{} -> {}", self.rename_from[k], n)).collect();
        log(&format!("=== renaming the machines of lab {}: {} ===", self.name, plan.join(", ")));
        for (k, _) in &f.renamed {
            if self.vm(k).ad_cs.is_some() {
                log(&format!(
                    "{} hosts the CA {}: it is reinstalled under its new name, and the members get new certificates",
                    k,
                    self.vm(k).ad_cs.as_ref().map(|o| o.ca_name.as_str()).unwrap_or("")
                ));
            }
        }
        self.renaming = true;
        let r = self.rename_boot();
        self.renaming = false;
        r
    }

    fn rename_boot(&mut self) -> Result<()> {
        for vm in self.vm_names() {
            if !self.run_disk(&vm).is_file() {
                self.qemu_img_create(&self.zero_disk(&vm), &self.run_disk(&vm))?;
            }
            let _ = std::fs::remove_file(self.clean_marker(&vm));
        }
        self.clear_discs(&self.vm_names());
        self.offsets.clear();
        let names = self.vm_names();
        let tier = |l: &MultiLab, n: &str| match (l.vm(n).role, l.vm(n).ad_cs.is_some()) {
            (Role::Dc, _) => 0,
            (_, true) => 1,
            _ => 2,
        };
        let mut first = true;
        for t in 0..3 {
            let group: Vec<String> = names.iter().filter(|n| tier(self, n) == t).cloned().collect();
            for vm in &group {
                self.boot_vm(vm, false, first)?;
                first = false;
            }
            for vm in &group {
                let renamed = self.rename_block(self.vm(vm)).is_some();
                if renamed {
                    // its reboots ride along: LAB_RENAMED comes from the logon after the last one
                    let line = self.wait_ev(vm, "LAB_RENAMED", "LAB_FAIL,ERROR", &format!("{} rename", vm))?;
                    ok(&format!("{}: {}", vm, line));
                }
                if self.vm(vm).role == Role::Dc {
                    self.wait_ev(vm, "LAB_DC_READY", "LAB_FAIL,ERROR", "domain controller")?;
                } else {
                    // a machine that just boots: its logon, with the build's reset for a stuck one
                    if !renamed {
                        self.wait_logon(vm, &format!("{} logon", vm))?;
                    }
                    self.wait_ev(vm, "LAB_CLIENT_READY", "LAB_FAIL,ERROR", vm)?;
                    self.wait_ev(vm, "LAB_IDLE", "LAB_FAIL,ERROR", vm)?;
                }
            }
        }
        // the DC deletes the old DNS records (the renamed members', its own) once all are renamed
        if let Some(dc) = self.dc_name() {
            if self.rename_block(self.vm(&dc)).is_some_and(|r| !r.peers.is_empty() || r.from != r.to) {
                let line = self.wait_ev(&dc, "LAB_DNS_CLEAN", "LAB_FAIL,ERROR", "DNS cleanup")?;
                ok(&format!("{}: {}", dc, line));
            }
        }
        self.freeze_lab()?;
        for vm in self.vm_names() {
            write_file(&self.clean_marker(&vm), b"")?;
        }
        ok(&format!("lab {}: machines renamed", self.name));
        Ok(())
    }

    /// "lab school", for messages.
    fn what(&self) -> String {
        format!("lab {}", self.name)
    }

    /// Who this lab or environment is, for the machines inside it and for the results.
    fn instance(&self) -> Instance {
        let hostnames: IndexMap<String, String> = self.vms.iter().map(|v| (v.name.clone(), v.hostname.clone())).collect();
        match &self.envf {
            Some(e) => Instance { lab: e.lab.clone(), environment: self.name.clone(), id: e.id.clone(), hostnames },
            None => Instance { lab: self.name.clone(), environment: self.name.clone(), id: self.zero_id(), hostnames },
        }
    }

    fn last_run(&self) -> Option<PathBuf> {
        let p = self.st("last");
        let md = std::fs::symlink_metadata(&p).ok()?;
        if md.file_type().is_symlink() {
            return Some(util::canon(&p));
        }
        read_trim(&p).map(|t| util::canon(&self.state.join(t)))
    }

    fn set_last_run(&self, rel: &str) {
        let p = self.st("last");
        let _ = std::fs::remove_file(&p);
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(rel, &p).is_ok();
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_dir(rel, &p).is_ok();
        #[cfg(not(any(unix, windows)))]
        let made = false;
        if !made {
            let _ = std::fs::write(&p, format!("{}\n", rel));
        }
    }

    // ---------------------------------------------------------------- discs

    /// The Windows install a machine boots from: images/<os>.qcow2 (see [`base_name`]).
    fn base_image(&self, vm: &Vm) -> PathBuf {
        self.env.images_dir.join(format!("{}.qcow2", base_name(vm, &self.env.images_dir)))
    }

    /// Install Windows for every missing base image (`wtl build-image`, in parallel; one build
    /// per image even when several machines share it).
    fn build_bases(&self) -> Result<()> {
        let mut builds: Vec<BaseBuild> = Vec::new();
        for vm in &self.vms {
            let image = base_name(vm, &self.env.images_dir);
            if self.base_image(vm).is_file() || builds.iter().any(|b| b.image == image) {
                continue;
            }
            // the computer name of the build; the lab renames each machine to its own (a
            // generalized image gives each machine a random one first)
            let computer = if vm.os.is_vhd() {
                format!("{}{}", if vm.role == Role::Dc { "DC" } else { "CL" }, vm.os.key)
            } else {
                format!("WTL-{}", vm.os.key)
            };
            builds.push(BaseBuild::new(&image, &vm.os.key, &image, &computer.to_uppercase()));
        }
        build_base_images(&self.vars, &self.state, &builds, self.updates, self.show, &|s| self.nap(s))?;
        let missing: Vec<String> =
            self.vms.iter().map(|v| self.base_image(v)).filter(|b| !b.is_file()).map(|b| b.display().to_string()).collect();
        if !missing.is_empty() {
            bail!("Windows install failed, missing {} (logs: {}/build-*.log)", missing.join(", "), self.state.display());
        }
        Ok(())
    }

    /// One read-only ISO per drive letter a machine mounts, label WTL<LETTER>.
    fn make_mount_isos(&self, vm: &Vm) -> Result<Vec<PathBuf>> {
        let mut isos = Vec::new();
        for (letter, host) in &vm.mounts {
            let src = PathBuf::from(host);
            if !src.is_dir() {
                bail!("mount source is not a directory: {} (drive {}: on {})", host, letter, vm.name);
            }
            let iso = self.st(&format!("mount-{}-{}.iso", vm.name, letter));
            mkiso::make_iso(&src, &iso, &format!("WTL{}", letter)).with_context(|| format!("mkiso drive {}: for {}", letter, vm.name))?;
            isos.push(iso);
            log(&format!("  {} mount {}: <- {} ({})", vm.name, letter, host, util::human_size(util::disk_usage(&src))));
        }
        Ok(isos)
    }

    /// The control disc for one machine: LAB\lab.ps1 + LAB\labsvc.ps1 + LAB\lab.json.
    /// A machine's part of the rename boot (`rename_machines`), or None: a renamed machine gets
    /// its rename; when a CA is reinstalled, every other member re-requests its certificates
    /// under the new CA (a block with `from` = `to`).
    fn rename_block<'a>(&'a self, vm: &'a Vm) -> Option<LabRename<'a>> {
        if !self.renaming {
            return None;
        }
        let autoenroll = self.vms.iter().any(|v| v.ad_cs.as_ref().is_some_and(|o| o.autoenroll));
        let ca_reinstalled = self.vms.iter().any(|v| v.ad_cs.is_some() && self.rename_from.contains_key(&v.name));
        let members_renamed = self.vms.iter().any(|v| v.role != Role::Dc && self.rename_from.contains_key(&v.name));
        let from = match self.rename_from.get(&vm.name) {
            Some(old) => old.as_str(),
            // a member that only gets certificates from the reinstalled CA
            None if ca_reinstalled && autoenroll && vm.role != Role::Dc && vm.ad_cs.is_none() => vm.hostname.as_str(),
            // the DC deletes the renamed members' old DNS records, renamed itself or not
            None if vm.role == Role::Dc && members_renamed => vm.hostname.as_str(),
            None => return None,
        };
        let renamed = from != vm.hostname;
        let peers = if vm.role == Role::Dc {
            self.vms
                .iter()
                .filter(|v| v.role != Role::Dc)
                .filter_map(|v| self.rename_from.get(&v.name).map(|old| (old.as_str(), v.hostname.as_str())))
                .collect()
        } else {
            IndexMap::new()
        };
        let ca_name = self.vms.iter().find_map(|v| v.ad_cs.as_ref().map(|o| o.ca_name.as_str())).unwrap_or("");
        Some(LabRename {
            from,
            to: &vm.hostname,
            ca: renamed && vm.ad_cs.is_some(),
            ca_name,
            admin: renamed && vm.role != Role::Dc && (vm.ad_cs.is_some() || vm.dhcp.is_some()),
            dhcp: renamed && vm.dhcp.is_some(),
            iis_site_path: if renamed { vm.iis.as_ref().map(|o| o.site_path.as_str()).unwrap_or("") } else { "" },
            reenroll: autoenroll && vm.role != Role::Dc && vm.ad_cs.is_none() && (renamed || ca_reinstalled),
            reenroll_user: autoenroll && ca_reinstalled && vm.role != Role::Dc && vm.ad_cs.is_none(),
            peers,
        })
    }

    fn make_cd(&self, vm: &Vm, out: &Path, build: bool, exec: bool) -> Result<()> {
        let stage = self.st(&format!("cd-{}", vm.name));
        let _ = std::fs::remove_dir_all(&stage);
        let labdir = stage.join("LAB");
        std::fs::create_dir_all(&labdir).with_context(|| format!("cannot create {}", labdir.display()))?;
        // The control disc carries this machine's lab / labsvc / agent scripts (agent too: the
        // base image's baked copy may be older than this program's). An OS with its own guest
        // folder gets those - PowerShell for 2008 R2, VBScript for 2003 - so the file names and
        // language vary by OS; every other OS gets the shared lab.ps1 / labsvc.ps1 / agent.ps1.
        let control = assets::control_scripts_for(&self.env.home, &vm.os.key)?;
        if control.is_empty() {
            bail!("no control-disc scripts (agent/lab/labsvc) for os {}", vm.os.key);
        }
        for (name, data) in control {
            write_file(&labdir.join(&name), data)?;
        }
        let role = if vm.role == Role::Dc { "dc" } else { "member" };
        let (logon_user, logon_password) = match &vm.logon {
            Some(u) => (u.as_str(), self.lab.users.iter().find(|x| &x.name == u).map(|x| x.password.as_str()).unwrap_or("")),
            None => ("", ""),
        };
        let users: Vec<LabUser> = self
            .lab
            .users
            .iter()
            .map(|u| LabUser { name: &u.name, password: &u.password, groups: u.groups.iter().map(String::as_str).collect() })
            .collect();

        // who this machine is, for the step variables: on every disc but the build's and the
        // rename's (a 0 state stays anonymous)
        let anonymous = build || self.renaming;
        let rename = self.rename_block(vm);
        // the run block: a real run's steps and drives; `up CONFIG` only mounts the drives (never
        // during the build)
        let run = if !anonymous && matches!(self.cmd, "test" | "start") && (vm.has_steps() || !vm.mounts.is_empty()) {
            let mounts = vm.mounts.iter().map(|(l, h)| LabMount { host: h, letter: l }).collect();
            let steps = vm
                .steps
                .iter()
                .filter(|_| self.cmd == "test")
                .map(|(n, s)| {
                    let (as_, user, password) = self.step_identity(vm, s);
                    LabStep {
                        n: *n,
                        as_,
                        user,
                        password,
                        path: &s.run,
                        args: s.args.as_deref().unwrap_or(""),
                        keep_running: s.keep_running,
                        wait: s.wait.unwrap_or(self.wait_s),
                    }
                })
                .collect();
            let mut env: IndexMap<String, String> = self.run_vars.iter().map(|v| (v.name.clone(), v.value.clone())).collect();
            env.extend(self.instance_env(vm));
            Some(LabRun { id: &self.run_id, mounts, steps, wait: self.wait_s, env })
        } else {
            None
        };

        let dc_ip = self.dc_name().map(|d| self.vm(&d).ip.clone()).unwrap_or_default();
        // roles/features/options are baked into the 0 state, so they only matter on the build
        // disc; the guest acts on them in phase "new". Keep them off the run disc.
        let roles: Vec<&str> = if build { vm.roles.iter().map(|r| r.as_str()).collect() } else { Vec::new() };
        let features: Vec<&str> = if build { vm.features.iter().map(String::as_str).collect() } else { Vec::new() };
        // the CA's options: on the build disc, and on the rename disc of a CA host it reinstalls
        let ad_cs = if build || rename.as_ref().is_some_and(|r| r.ca) {
            vm.ad_cs.as_ref().map(|o| LabAdCs {
                ca_name: &o.ca_name,
                key_length: o.key_length,
                validity_years: o.validity_years,
                autoenroll: o.autoenroll,
            })
        } else {
            None
        };
        let subnet = self.lab.network.as_ref().map(|n| n.subnet.clone()).unwrap_or_default();
        let dhcp = if build {
            vm.dhcp.as_ref().map(|o| LabDhcp {
                start: format!("{}.{}", subnet, o.start),
                end: format!("{}.{}", subnet, o.end),
                mask: "255.255.255.0".into(),
                router: dc_ip.clone(),
            })
        } else {
            None
        };
        let iis = if build { vm.iis.as_ref().map(|o| LabIis { site_path: &o.site_path }) } else { None };
        // setup scripts: staged under LAB\setup\ on the build disc, with their identity resolved
        let setup = if build { self.stage_setup(vm, &labdir)? } else { Vec::new() };

        let j = LabJson {
            fmt: "multi",
            mode: if self.lab.is_ad() { "domain" } else { "workgroup" },
            role,
            machine: &vm.name,
            hostname: &vm.hostname,
            lan: self.lab.network.is_some(),
            ip: &vm.ip,
            prefix: 24,
            dc_ip: &dc_ip,
            lan_mac: &vm.mac,
            domain: self.lab.domain(),
            netbios: self.lab.netbios(),
            admin_password: &self.lab.admin_password,
            users,
            logon_user,
            logon_password,
            shutdown_when_ready: (build || self.renaming) && vm.role != Role::Dc,
            slow: self.slow(&vm.name),
            roles,
            features,
            ad_cs,
            dhcp,
            iis,
            setup,
            run,
            rename,
            exec,
        };
        write_file(&labdir.join("lab.json"), pyjson::dumps_indent(&j, 1))?;
        mkiso::make_iso(&stage, out, "WTL_LAB").with_context(|| format!("mkiso {} failed", vm.name))?;
        let _ = std::fs::remove_dir_all(&stage);
        Ok(())
    }

    /// Copy a machine's setup scripts (paths relative to the lab file) into the staged control
    /// disc under `LAB\<run>` and return the guest-side descriptors (`file`, args, identity).
    fn stage_setup<'a>(&'a self, vm: &'a Vm, labdir: &Path) -> Result<Vec<LabSetup<'a>>> {
        let lab_dir = util::abspath(&self.lab_file).parent().map(Path::to_path_buf).unwrap_or_default();
        let mut out = Vec::new();
        for s in &vm.setup {
            let src = lab_dir.join(&s.run);
            if !src.is_file() {
                bail!("{}: setup script {} not found ({})", vm.name, s.run, src.display());
            }
            let dst = labdir.join(&s.run);
            if let Some(p) = dst.parent() {
                std::fs::create_dir_all(p).with_context(|| format!("cannot create {}", p.display()))?;
            }
            std::fs::copy(&src, &dst).with_context(|| format!("cannot copy setup script {}", src.display()))?;
            let (as_, user, password) = match &s.as_ {
                StepAs::System | StepAs::Logon => ("system", "", ""),
                StepAs::User(u) => {
                    let pw = self.lab.users.iter().find(|x| &x.name == u).map(|x| x.password.as_str()).unwrap_or("");
                    ("user", u.as_str(), pw)
                }
            };
            out.push(LabSetup { file: &s.run, args: s.args.as_deref().unwrap_or(""), as_, user, password });
        }
        Ok(out)
    }

    /// What every step (and `wtl exec` command) on `vm` knows about where it runs:
    /// WTL_ENVIRONMENT, WTL_ENVIRONMENT_ID, WTL_MACHINE, WTL_RUN_ID (empty outside `wtl run`),
    /// WTL_HOSTNAME and WTL_HOST_<KEY> of every machine.
    fn instance_env(&self, vm: &Vm) -> IndexMap<String, String> {
        let i = self.instance();
        let mut env = IndexMap::new();
        env.insert("WTL_ENVIRONMENT".into(), i.environment.clone());
        env.insert("WTL_ENVIRONMENT_ID".into(), i.id.clone());
        env.insert("WTL_MACHINE".into(), vm.name.clone());
        env.insert("WTL_RUN_ID".into(), self.run_id.clone());
        env.insert("WTL_HOSTNAME".into(), vm.hostname.clone());
        for v in &self.vms {
            env.insert(format!("WTL_HOST_{}", host_var(&v.name)), v.hostname.clone());
        }
        env
    }

    /// How a step runs on a machine: ("system"|"logon"|"user", user, password). A user that
    /// equals the machine's own logon user is "logon" (its foreground session); any other is
    /// "user", launched by the SYSTEM worker with that account's credentials.
    fn step_identity<'a>(&'a self, vm: &'a Vm, s: &'a RunStep) -> (&'a str, &'a str, &'a str) {
        match &s.as_ {
            StepAs::System => ("system", "", ""),
            StepAs::Logon => ("logon", "", ""),
            StepAs::User(u) => {
                if vm.logon.as_deref() == Some(u.as_str()) {
                    ("logon", "", "")
                } else {
                    let pw = self.lab.users.iter().find(|x| &x.name == u).map(|x| x.password.as_str()).unwrap_or("");
                    ("user", u.as_str(), pw)
                }
            }
        }
    }

    /// The UEFI variables file kind of a machine: `OVMF_VARS` (x64 UEFI), `AAVMF_VARS`
    /// (arm64), None (x64 BIOS).
    fn fw_kind(&self, vm: &Vm) -> Option<&'static str> {
        match vm.arch() {
            Arch::X64 if vm.os.firmware != "uefi" => None,
            Arch::X64 => Some("OVMF_VARS"),
            Arch::Arm64 => Some("AAVMF_VARS"),
        }
    }

    /// A machine's current UEFI variables (what QEMU gets): `<vm>-OVMF_VARS.fd`.
    fn cur_vars(&self, vm: &str) -> Option<PathBuf> {
        self.fw_kind(self.vm(vm)).map(|k| self.st(&format!("{}-{}.fd", vm, k)))
    }

    /// A machine's saved UEFI variables, part of its saved state: `<vm>-0-OVMF_VARS.fd`.
    fn saved_vars(&self, vm: &str) -> Option<PathBuf> {
        self.fw_kind(self.vm(vm)).map(|k| self.zero_dir.join(format!("{}-0-{}.fd", vm, k)))
    }

    /// The current UEFI variables a machine boots with, made when missing: from the saved
    /// ones; during a build from the base image's (the install registered the Windows Boot
    /// Manager there), else the firmware's template.
    fn uefi_vars(&self, vm: &Vm) -> Result<Option<PathBuf>> {
        let (Some(cur), Some(saved)) = (self.cur_vars(&vm.name), self.saved_vars(&vm.name)) else { return Ok(None) };
        if cur.is_file() {
            return Ok(Some(cur));
        }
        if saved.is_file() {
            std::fs::copy(&saved, &cur).with_context(|| format!("cannot copy {} to {}", saved.display(), cur.display()))?;
            return Ok(Some(cur));
        }
        if self.zero_done.is_file() {
            bail!(
                "{}: {}'s saved UEFI variables ({}) are missing (wtl rebuild --lab {} builds it again)",
                self.what(),
                vm.name,
                saved.display(),
                self.arg
            );
        }
        let (tmpl, var) = match vm.arch() {
            Arch::X64 => (&self.env.ovmf_vars, "WTL_OVMF_VARS"),
            Arch::Arm64 => (&self.env.aavmf_vars, "WTL_AAVMF_VARS"),
        };
        let base = self.base_image(vm).with_extension("vars.fd");
        let src = if base.is_file() { &base } else { tmpl };
        std::fs::copy(src, &cur).with_context(|| {
            format!("cannot copy the UEFI vars template {} (install QEMU's UEFI firmware or set {})", src.display(), var)
        })?;
        Ok(Some(cur))
    }

    // ---------------------------------------------------------------- boot

    fn qemu_img_create(&self, backing: &Path, out: &Path) -> Result<()> {
        use std::process::{Command, Stdio};
        let st = Command::new(&self.env.qemu_img)
            .args(["create", "-f", "qcow2", "-F", "qcow2", "-b"])
            .arg(backing)
            .arg(out)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status();
        match st {
            Ok(s) if s.success() => Ok(()),
            _ => bail!("qemu-img create {} failed", out.display()),
        }
    }

    /// Start a machine's QEMU. `fresh`: a new serial log; else (a restart after a reboot) it
    /// goes on appending to the one it has.
    fn start_vm(&self, vm: &Vm, disk: PathBuf, cds: Vec<PathBuf>, fresh: bool) -> Result<()> {
        // an imported Hyper-V VHD boots from the legacy IDE controller: four slots in all, the
        // system disk plus at most three CD-ROMs (the control disc and one per mounted drive)
        if vm.os.is_vhd() && cds.len() > 3 {
            bail!(
                "{}: {} boots from IDE, which has room for the control disc and at most two mounted drives ({} discs needed)",
                vm.name,
                vm.os.display,
                cds.len()
            );
        }
        let mut o = Opts {
            name: format!("lab-{}-{}", self.qemu_tag, vm.name),
            mem: vm.mem.clone(),
            cpus: Some(vm.cpus.clone()),
            disk,
            cds,
            // the private lab LAN (none for a single workgroup machine)
            lan: self.lab.network.as_ref().map(|n| Lan { group: LAN_GROUP.into(), port: n.lan_port }),
            lan_mac: self.lab.network.as_ref().map(|_| vm.mac.clone()),
            // the DC is isolated (no internet); every other machine keeps user-mode NAT
            no_usernet: vm.role == Role::Dc,
            no_shutdown: true,
            // imported Hyper-V VHDs (Server 2003 / 2008 R2) boot from IDE, not AHCI
            disk_ide: vm.os.is_vhd(),
            no_usb: vm.os.no_usb(),
            uefi: self.uefi_vars(vm)?,
            arch: vm.arch(),
            ..Default::default()
        };
        o.qmp = Some(self.new_qmp_addr(&vm.name)?);
        let serial = self.st(&format!("{}.serial.log", vm.name));
        if fresh {
            write_file(&serial, b"")?;
        }
        o.serial = Some(serial);
        if self.show {
            o.show = true;
        } else {
            o.vnc = Some(pick_vnc_display().context("no free VNC display (ports 5900-5999 all in use)")?);
        }
        let argv = qemu::command(&self.env, &o)?;
        // where QEMU has no multicast (Windows), the VMs meet at the lab's hub: up before QEMU
        // connects to it
        if let (Some(n), true) = (&self.lab.network, self.env.lan_hub) {
            lanhub::ensure(&self.state, n.lan_port).context("lab LAN")?;
        }
        let pid = qemu::start(&argv, &self.st(&format!("{}.qemu.log", vm.name)))
            .with_context(|| format!("qemu ({}) failed to start", vm.name))?;
        write_file(&self.st(&format!("{}.pid", vm.name)), format!("{}\n", pid))?;
        let vnc = match (o.vnc, &o.qmp) {
            (Some(n), Some(qmp)) => format!("VNC 127.0.0.1:{}", 5900 + bound_vnc_display(qmp, n)),
            (Some(n), None) => format!("VNC 127.0.0.1:{}", 5900 + n),
            (None, _) => "window".to_string(),
        };
        write_file(&self.st(&format!("{}.vnc", vm.name)), format!("{}\n", vnc))?;
        log(&format!("  {} started{} ({})", vm.name, if fresh { "" } else { " again" }, vnc));
        Ok(())
    }

    /// Start a machine again on the disk and discs it booted with, its serial log continuing:
    /// a reboot where a reset inside QEMU is broken (qemu::Env::reboot_restarts_qemu). A QEMU
    /// still running is stopped first.
    fn restart_vm(&self, name: &str) -> Result<()> {
        if let Some(pid) = self.vm_pid(name) {
            if !self.qmp_quit(name) && self.is_ours(name, pid) {
                sys::terminate(pid);
            }
            let mut i = 0;
            while self.is_ours(name, pid) && i < 50 {
                self.nap(0.2)?;
                i += 1;
            }
            if self.is_ours(name, pid) {
                sys::kill_hard(pid);
            }
        }
        let (disk, cds) = self.media.get(name).cloned().ok_or_else(|| anyhow!("{} was not started by this command", name))?;
        // on the hub LAN (Windows) the others stay connected: a fresh QEMU just joins the hub again
        self.start_vm(self.vm(name), disk, cds, false)
    }

    /// Reset a machine: QMP system_reset, or a fresh QEMU where resets are broken.
    fn reset_vm(&self, name: &str) {
        if self.env.reboot_restarts_qemu(self.vm(name).arch()) {
            if let Err(e) = self.restart_vm(name) {
                warn(&format!("{}: could not start it again: {:#}", name, e));
            }
        } else {
            self.qmp_cmd(name, "system_reset");
        }
    }

    /// Boot every machine (DC first so its LAN endpoint and DNS come up before members).
    fn boot_lab(&mut self, build: bool) -> Result<()> {
        self.offsets.clear();
        // DC first, then members in lab order
        let mut order = self.vm_names();
        order.sort_by_key(|n| if self.vm(n).role == Role::Dc { 0 } else { 1 });
        for (i, name) in order.iter().enumerate() {
            self.boot_vm(name, build, i == 0)?;
        }
        Ok(())
    }

    /// Write one machine's control disc (and a run's mount discs) and start it. The build and
    /// the rename write straight into its 0-state disk; a run or `up` into a throwaway overlay.
    fn boot_vm(&mut self, name: &str, build: bool, first: bool) -> Result<()> {
        let vm_idx = self.vms.iter().position(|v| v.name == name).expect("known vm");
        let cd = self.st(&format!("{}.iso", name));
        let disk = if build { self.zero_disk(name) } else { self.run_disk(name) };
        let mut cds = vec![cd.clone()];
        // mount discs (wtl start, wtl test) and the exec drive (also while renaming)
        let live = !build && (self.renaming || matches!(self.cmd, "test" | "start"));
        if live && !self.renaming {
            cds.extend(self.make_mount_isos(&self.vms[vm_idx])?);
        }
        let info = ops::BootInfo { mounts: self.vms[vm_idx].mounts.clone(), show: self.show };
        write_file(&self.boot_info_file(name), serde_json::to_string(&info)?)?;
        // the exec drive, last (wtl exec)
        let exec = live && self.exec_drive_fits(&self.vms[vm_idx], cds.len() + 1);
        let _ = std::fs::remove_file(self.st(&exec::state_file(name)));
        if exec {
            cds.push(self.exec_boot(&self.vms[vm_idx])?);
        }
        self.make_cd(&self.vms[vm_idx], &cd, build, exec)?;
        self.media.insert(name.to_string(), (disk.clone(), cds.clone()));
        self.start_vm(&self.vms[vm_idx], disk, cds, true)?;
        if first {
            self.settle(1.0)?; // let the DC's LAN endpoint come up first
        }
        Ok(())
    }

    /// Let first logons finish, then power every machine off cleanly, members first, DC last:
    /// what is on their 0-state disks is then a 0 state.
    fn freeze_lab(&self) -> Result<()> {
        // let first logons finish (profile, group policy) before the freeze
        self.settle(20.0)?;
        let mut order = self.vm_names();
        order.sort_by_key(|n| if self.vm(n).role == Role::Dc { 1 } else { 0 });
        for vm in &order {
            log(&format!("shutting {} down cleanly", vm));
            if !self.freeze_off(vm)? {
                bail!("{} did not power off; the saved state was not written (wtl rebuild --lab {} tries again)", vm, self.arg);
            }
            let _ = std::fs::remove_file(self.st(&format!("{}.pid", vm)));
            let _ = std::fs::remove_file(self.st(&format!("{}.iso", vm)));
        }
        lanhub::stop(&self.state);
        Ok(())
    }

    fn serial_wait(&mut self, vm: &str, until: &[&str], fail: &[&str], timeout: f64) -> Result<Outcome> {
        self.serial_wait_in(vm, until, fail, timeout, false)
    }

    /// [`MultiLab::serial_wait`]; with LIVE every event read also goes to the test's record
    /// (a step's start, its output as it comes, the other guest events).
    fn serial_wait_in(&mut self, vm: &str, until: &[&str], fail: &[&str], timeout: f64, live: bool) -> Result<Outcome> {
        let mut restarts = 0;
        let mut end = Instant::now() + Duration::from_secs_f64(timeout.max(0.0));
        loop {
            // while a test's machines boot, those that are up are read every 2 s
            let left = end.saturating_duration_since(Instant::now()).as_secs_f64();
            let feeding = !self.feed.is_empty();
            let slice = if feeding { left.min(2.0) } else { left };
            let mut off = self.offsets.get(vm).copied().unwrap_or(0);
            let w = Wait { until, fail, timeout: Some(slice), pid: self.read_pid(vm), progress: true, events_file: None };
            let serial = self.st(&format!("{}.serial.log", vm));
            let o = match self.rec.as_mut().filter(|_| live) {
                Some(rec) => w.run_with(&serial, &mut off, &mut |_, line| rec.guest(vm, line)),
                None => w.run(&serial, &mut off),
            };
            self.offsets.insert(vm.to_string(), off);
            if o == Outcome::Interrupted {
                return Err(self.interrupted());
            }
            // the guest rebooted (or powered off) and its QEMU ended (-no-reboot): boot it again
            if o == Outcome::Exited && self.env.reboot_restarts_qemu(self.vm(vm).arch()) && restarts < 3 {
                restarts += 1;
                log(&format!("  {} rebooted: starting a fresh QEMU on its disk", vm));
                self.restart_vm(vm)?;
                end = Instant::now() + Duration::from_secs_f64(timeout.max(0.0));
                continue;
            }
            if o == Outcome::Timeout && feeding && Instant::now() < end {
                self.feed_steps();
                continue;
            }
            return Ok(o);
        }
    }

    fn reset_if_off(&self, vm: &str) -> bool {
        let st = self.vm_status(vm);
        if st == "shutdown" || st == "guest-panicked" {
            warn(&format!("{} powered off on a reboot request; resetting it", vm));
            self.reset_vm(vm);
            return true;
        }
        false
    }

    /// Wait for one event on a machine's serial log (polling the power state so a guest that
    /// powered off mid-wait is reset and the wait continues).
    fn wait_ev(&mut self, vm: &str, until: &str, fail: &str, label: &str) -> Result<String> {
        let u: Vec<&str> = until.split(',').collect();
        let f: Vec<&str> = fail.split(',').collect();
        loop {
            let r = self.remaining().clamp(1.0, 30.0);
            match self.serial_wait(vm, &u, &f, r)? {
                Outcome::Until(line) => return Ok(line),
                Outcome::Timeout => {
                    self.reset_if_off(vm);
                    if Instant::now() >= self.deadline {
                        return Err(self.fail(vm, Outcome::Timeout, label));
                    }
                }
                other => return Err(self.fail(vm, other, label)),
            }
        }
    }

    fn fail(&self, vm: &str, o: Outcome, label: &str) -> anyhow::Error {
        match &o {
            Outcome::Fail(line) => err(&format!("{}: {} reported: {}", label, vm, line)),
            Outcome::Timeout => {
                err(&format!("{}: timeout (--timeout {})", label, util::format_duration(Duration::from_secs(self.timeout_s))))
            }
            Outcome::Exited => {
                err(&format!("{}: the {} VM exited", label, vm));
                indent_file(&self.st(&format!("{}.qemu.log", vm)));
            }
            _ => err(&format!("{}: serial wait error", label)),
        }
        let serial = self.st(&format!("{}.serial.log", vm));
        if self.throwaway {
            // the throwaway's folder goes when the test ends: its logs and the screenshot are
            // kept in the results, and nothing is left to stop or reset (the lab it ran on is
            // untouched)
            let kept = self.results.as_ref().map(|r| r.join(vm));
            if let Some(d) = &kept {
                let _ = std::fs::create_dir_all(d);
                let _ = std::fs::copy(&serial, d.join("serial.log"));
                let _ = std::fs::copy(self.st(&format!("{}.qemu.log", vm)), d.join("qemu.log"));
                if self.vm_pid(vm).is_some() && self.screendump(vm, &d.join("fail.png")) {
                    log(&format!("screenshot: {}", d.join("fail.png").display()));
                }
            }
            log(&format!(
                "{}the throwaway copy is stopped and deleted; lab {} is untouched",
                kept.map(|d| format!("logs: {} (guest: C:\\WTL\\agent.log, deleted with the copy); ", d.join("serial.log").display()))
                    .unwrap_or_default(),
                self.name
            ));
            return Exit(if o == Outcome::Timeout { 3 } else { 2 }).into();
        }
        if self.vm_pid(vm).is_some() {
            let png = self.st(&format!("{}-fail.png", vm));
            if self.screendump(vm, &png) {
                log(&format!("screenshot: {}", png.display()));
            }
        }
        // a failed build: reset needs a built lab, so name what works on one that is not
        let next = if self.zero_done.is_file() {
            format!("wtl stop --lab {} (--kill), wtl reset --lab {}", self.arg, self.arg)
        } else {
            format!("wtl stop --lab {} --kill ends them, wtl build --lab {} starts the build over", self.arg, self.arg)
        };
        log(&format!("logs: {} (guest: C:\\WTL\\agent.log); the VMs keep running - {}", serial.display(), next));
        Exit(if o == Outcome::Timeout { 3 } else { 2 }).into()
    }

    fn wait_logon(&mut self, vm: &str, label: &str) -> Result<()> {
        let wait = 300.0 * self.slow(vm) as f64;
        for attempt in 1..=3 {
            let t = self.remaining().clamp(1.0, wait);
            match self.serial_wait(vm, &["AGENT_START"], &["LAB_FAIL"], t)? {
                Outcome::Until(_) => return Ok(()),
                Outcome::Timeout if Instant::now() >= self.deadline => return Err(self.fail(vm, Outcome::Timeout, label)),
                Outcome::Timeout => {}
                other => return Err(self.fail(vm, other, label)),
            }
            if !self.reset_if_off(vm) {
                warn(&format!("{}: no logon within {} min (autologon stuck?) - resetting it ({}/3)", vm, wait as u64 / 60, attempt));
                self.reset_vm(vm);
            }
        }
        self.wait_ev(vm, "AGENT_START", "LAB_FAIL", label).map(|_| ())
    }

    // ---------------------------------------------------------------- 0 state

    /// `<vm>.clean`: the machine's last stop was clean (wtl saw Windows power off).
    fn clean_marker(&self, vm: &str) -> PathBuf {
        self.st(&format!("{}.clean", vm))
    }

    /// Build the lab's saved state from its lab file (`wtl build`): install the missing base
    /// images, boot every machine on a new `<vm>-0.qcow2`, create the domain, join the members,
    /// shut everything down cleanly and keep each machine's UEFI variables as its saved ones.
    /// Nothing to do when it is built.
    fn prepare(&mut self) -> Result<()> {
        if self.zero_done.is_file() {
            return Ok(());
        }
        if self.envf.is_some() {
            bail!("{} is a thin copy without a saved state (its rename did not finish): wtl delete --lab {}", self.name, self.name);
        }
        log(&format!("=== building lab {} ({}; {} machines, once) ===", self.name, self.mode_text(), self.vms.len()));
        self.restore()?;
        // what an unfinished build left behind goes: the disks and variables start fresh
        for vm in self.vm_names() {
            let _ = std::fs::remove_file(self.zero_disk(&vm));
            for f in [self.cur_vars(&vm), self.saved_vars(&vm)].into_iter().flatten() {
                let _ = std::fs::remove_file(f);
            }
            let _ = std::fs::remove_file(self.clean_marker(&vm));
        }
        self.build_bases()?;
        // the base images stay as they are while the lab's disks are made on them
        let _images = self.lock_base_images()?;
        // --timeout counts from when the base images exist
        self.set_limit(self.timeout_s);
        for vm in self.vm_names() {
            // the saved disk is an overlay on the (read-only) base image; the build boots it
            // directly so the domain/join is part of the saved state
            let base = self.base_image(self.vm(&vm));
            self.qemu_img_create(&base, &self.zero_disk(&vm))?;
        }
        self.boot_lab(true)?;
        if let Some(dc) = self.dc_name() {
            log("creating the domain (DC: AD DS + forest + users, one reboot)");
            let line = self.wait_ev(&dc, "LAB_DC_READY", "LAB_FAIL,ERROR", "domain controller")?;
            ok(&format!("DC ready: {}", line));
        }
        // the other machines: join (AD) or set up local users (workgroup), reboot, autologon,
        // ready, then idle (shutdown_when_ready)
        let members = self.member_names();
        let (doing, label) = if self.lab.is_ad() { ("joining", "domain join") } else { ("setting up", "setup") };
        for m in &members {
            log(&format!("{} {} (one reboot, then autologon)", doing, m));
            self.wait_ev(m, "LAB_JOINED", "LAB_FAIL,ERROR", &format!("{} {}", m, label))?;
        }
        for m in &members {
            self.wait_logon(m, &format!("{} logon after the {}", m, label))?;
            let line = self.wait_ev(m, "LAB_CLIENT_READY", "LAB_FAIL,ERROR", m)?;
            ok(&format!("{} ready: {}", m, line));
            self.wait_ev(m, "LAB_IDLE", "LAB_FAIL,ERROR", m)?;
        }
        self.freeze_lab()?;
        self.keep_vars_as_saved()?;
        let done = ZeroState {
            lab: self.name.clone(),
            built_at: chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(),
            machines: self.vm_names(),
            guest: GUEST_FEATURES.iter().map(|f| f.to_string()).collect(),
            id: envs::random_hex(8),
            lab_file: util::canon(&self.lab_file).to_string_lossy().into_owned(),
            note: String::new(),
        };
        write_file(&self.zero_done, pyjson::dumps(&done))?;
        ok(&format!("lab {} is built ({} machines)", self.name, self.vms.len()));
        Ok(())
    }

    /// After every machine shut down cleanly on its saved disk (a build, a rename): its
    /// current UEFI variables become its saved ones, and it is marked clean.
    fn keep_vars_as_saved(&self) -> Result<()> {
        for vm in self.vm_names() {
            if let (Some(cur), Some(saved)) = (self.cur_vars(&vm), self.saved_vars(&vm)) {
                if cur.is_file() {
                    crate::layers::copy_file(&cur, &saved)?;
                }
            }
            write_file(&self.clean_marker(&vm), b"")?;
        }
        Ok(())
    }

    // ---------------------------------------------------------------- start / test

    fn summary(&self) {
        eprintln!();
        match &self.envf {
            Some(f) => eprintln!("  lab {} (a thin copy of {}): {}", self.name, f.lab, self.mode_text()),
            None => eprintln!("  lab {}: {}", self.name, self.mode_text()),
        }
        for v in &self.vms {
            // who is logged on: DOMAIN\user in AD mode, MACHINE\user (a local account) otherwise
            let realm = if self.lab.is_ad() { self.lab.netbios().to_string() } else { v.hostname.clone() };
            let who = match &v.logon {
                Some(u) => format!("logon {}\\{}", realm, u),
                None => format!("{}\\Administrator", realm),
            };
            let role = match (v.role, self.lab.is_ad()) {
                (Role::Dc, _) => "DC    ",
                (Role::Member, true) => "member",
                (Role::Member, false) => "single",
            };
            let ip = if v.ip.is_empty() { "(NAT only)" } else { v.ip.as_str() };
            eprintln!(
                "    {} {:<15} {}  {}  {}",
                role,
                if v.hostname != v.name { format!("{} ({})", v.name, v.hostname) } else { v.name.clone() },
                ip,
                read_trim(&self.st(&format!("{}.vnc", v.name))).unwrap_or_default(),
                who
            );
        }
    }

    /// Delete the mount and exec discs of these machines (a boot makes new ones).
    fn clear_discs(&self, names: &[String]) {
        let Ok(rd) = std::fs::read_dir(&self.state) else { return };
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            let disc = [".iso", ".exec.json", ".exec.lock", ".exec.busy"].iter().any(|e| n.ends_with(e));
            if disc && names.iter().any(|vm| n.starts_with(&format!("mount-{}-", vm)) || n.starts_with(&format!("{}.exec", vm))) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    /// Boot the machines NAMES (the DC first) on their overlays, made on the saved disks when
    /// missing, and wait until each is ready: the DC's domain, each member's logon. With
    /// `may_reset` (a test from the saved state), a member that does not log on is reset.
    fn boot_and_wait(&mut self, names: &[String], may_reset: bool) -> Result<()> {
        // a report the last boot's guests sent late is on the serial logs this boot starts over
        self.take_late_licenses();
        for vm in names {
            if !self.run_disk(vm).is_file() {
                self.qemu_img_create(&self.zero_disk(vm), &self.run_disk(vm))?;
            }
            let _ = std::fs::remove_file(self.clean_marker(vm));
        }
        self.clear_discs(names);
        self.offsets.clear();
        self.feed.clear();
        self.held.clear();
        let mut order = names.to_vec();
        order.sort_by_key(|n| if self.vm(n).role == Role::Dc { 0 } else { 1 });
        for (i, name) in order.iter().enumerate() {
            self.boot_vm(name, false, i == 0)?;
        }
        if let Some(dc) = self.dc_name().filter(|d| names.contains(d)) {
            self.wait_ev(&dc, "LAB_DC_READY", "LAB_FAIL,ERROR", "domain controller")?;
            ok("DC ready");
            self.now_up(&dc);
        }
        for m in self.member_names().iter().filter(|m| names.contains(m)) {
            if may_reset {
                self.wait_logon(m, &format!("{} logon", m))?;
            } else {
                self.wait_ev(m, "AGENT_START", "LAB_FAIL", &format!("{} logon", m))?;
            }
            self.wait_ev(m, "LAB_CLIENT_READY", "LAB_FAIL,ERROR", m)?;
            ok(&format!("{} ready", m));
            self.now_up(m);
        }
        self.store_license(names);
        Ok(())
    }

    /// Machine VM of a test is up: its guest starts its steps now, so the waits for the
    /// other machines read it too.
    fn now_up(&mut self, vm: &str) {
        if self.rec.is_some() && self.vm(vm).has_steps() && !self.feed.iter().any(|v| v == vm) {
            self.feed.push(vm.to_string());
        }
    }

    /// Read the machines that are up as far as their guests wrote ([`MultiLab::read_steps`]).
    /// A machine whose run ended is left for run_steps.
    fn feed_steps(&mut self) {
        for vm in self.feed.clone() {
            if let Some(o) = self.read_steps(&vm) {
                self.feed.retain(|v| *v != vm);
                self.held.insert(vm, o);
            }
        }
    }

    /// Read machine VM's serial log from where the last wait stopped to its end, now, through
    /// the test's record; each LAB_STEP is reported as run_steps does. Stops at the end of
    /// the machine's run (LAB_RUN_DONE, LAB_FAIL, ERROR) and returns it.
    fn read_steps(&mut self, vm: &str) -> Option<Outcome> {
        let serial = self.st(&format!("{}.serial.log", vm));
        let mut off = self.offsets.get(vm).copied().unwrap_or(0);
        let mut end = None;
        serialwait::read_now(&serial, &mut off, &mut |ev, line| {
            let shown = self.rec.as_mut().is_some_and(|r| r.guest(vm, line));
            if !shown && ev != "OUTPUT" {
                eprintln!("  [guest] {}", line);
            }
            match ev {
                "LAB_STEP" => self.end_step(vm, line),
                "LAB_RUN_DONE" => end = Some(Outcome::Until(line.to_string())),
                "LAB_FAIL" | "ERROR" => end = Some(Outcome::Fail(line.to_string())),
                _ => {}
            }
            end.is_some()
        });
        self.offsets.insert(vm.to_string(), off);
        end
    }

    /// A test broke off: what the machines VMS wrote up to now is read, so the steps that
    /// ended are kept as such.
    fn read_steps_left(&mut self, vms: &[String]) {
        for vm in vms {
            if !self.held.contains_key(vm) {
                self.read_steps(vm);
            }
        }
        if let Some(rec) = self.rec.as_mut() {
            rec.flush_all(None);
        }
    }

    /// Boot the test's lab and run its steps into RES ([`MultiLab::run_test`]). When the boot
    /// fails, the steps that the machines already up ran are kept.
    fn boot_and_test(&mut self, res: &Path) -> Result<(i32, Vec<StepResult>)> {
        let names = self.vm_names();
        if let Err(e) = self.boot_and_wait(&names, true) {
            // every machine with steps, not only those seen ready: the members are waited for
            // one after another, and a later one may be running its steps while an earlier
            // one fails. Each boot starts a new serial log, so offset 0 is this boot's start.
            self.feed.clear();
            let with_steps: Vec<String> = self.vms.iter().filter(|v| v.has_steps()).map(|v| v.name.clone()).collect();
            self.read_steps_left(&with_steps);
            return Err(e);
        }
        self.run_test(res)
    }

    /// Run a test's steps on the booted lab and write the results into RES; returns 0 when
    /// every step passed, else 1.
    fn run_test(&mut self, res: &Path) -> Result<(i32, Vec<StepResult>)> {
        let config = self.config.clone().unwrap_or_default();
        let config_name = config.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.warn_old_worker();
        log(&format!("running {} (steps on {} machine(s))", config_name, self.vms.iter().filter(|v| v.has_steps()).count()));
        self.record_event("ready", json!({}));
        let r = self.run_steps();
        if let Some(rec) = self.rec.as_mut() {
            rec.flush_all(None);
        }
        // each machine's output into <run>/<machine>/, also after a failure
        for v in &self.vms {
            if !v.has_steps() {
                continue;
            }
            let dir = res.join(&v.name);
            let _ = std::fs::create_dir_all(&dir);
            let serial = self.st(&format!("{}.serial.log", v.name));
            let _ = outputs::decode(&serial, &dir);
            let _ = std::fs::copy(&serial, dir.join("serial.log"));
            let _ = self.screendump(&v.name, &dir.join("screen.png"));
        }
        if !config.as_os_str().is_empty() {
            let _ = std::fs::copy(&config, res.join("config.json"));
        }
        let (status, steps) = r?;
        self.settle(2.0)?;
        Ok((status, steps))
    }

    /// Start the test's record in RES: result.json with status "running", events.jsonl with
    /// test_start and the steps planned.
    fn begin_record(&mut self, res: &Path) {
        let rec = testrec::TestRec::new(res, &self.run_vars);
        let mut planned: Vec<(&str, i64, serde_json::Value)> = Vec::new();
        for v in &self.vms {
            for (n, s) in &v.steps {
                let (who, _, _) = self.step_identity(v, s);
                let script = labdef::mask_secrets(&self.run_vars, &s.run);
                planned.push((
                    &v.name,
                    *n,
                    json!({ "machine": v.name, "n": n, "as": who, "script": script, "expect_exit": s.expect_exit }),
                ));
            }
        }
        planned.sort_by(|a, b| a.0.cmp(b.0).then(a.1.cmp(&b.1)));
        let inst = self.instance();
        let config = self.config.as_ref().and_then(|c| c.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let steps: Vec<serde_json::Value> = planned.into_iter().map(|p| p.2).collect();
        rec.event("test_start", json!({ "id": inst.id, "lab": inst.lab, "config": config, "run_id": self.run_id, "steps": steps }));
        self.rec = Some(rec);
        self.ended.clear();
        self.write_result(res, "running", Vec::new());
    }

    /// One line in the test's events.jsonl (none outside a test).
    fn record_event(&self, event: &str, fields: serde_json::Value) {
        if let Some(rec) = &self.rec {
            rec.event(event, fields);
        }
    }

    /// The steps to keep when a test breaks off: those that ended, and those that started and
    /// did not end (`exit: "unfinished"`).
    fn kept_steps(&self) -> Vec<StepResult> {
        let expect = |vm: &str, n: i64| {
            self.vms
                .iter()
                .find(|v| v.name == vm)
                .and_then(|v| v.steps.iter().find(|(i, _)| *i == n))
                .map(|(_, s)| s.expect_exit)
                .unwrap_or(0)
        };
        self.rec.as_ref().map(|r| r.with_unfinished(expect)).unwrap_or_default()
    }

    /// `<run>/result.json`: every step with machine, user, exit, expect, duration. Written
    /// whole each time (a temporary file renamed over it).
    fn write_result(&self, res: &Path, status: &str, steps: Vec<StepResult>) {
        let config = self.config.clone().unwrap_or_default();
        let config_name = config.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let inst = self.instance();
        let summary = RunResult {
            lab: inst.lab,
            environment: inst.environment,
            id: inst.id,
            hostnames: inst.hostnames,
            config: config_name,
            run_id: self.run_id.clone(),
            vars: self.run_vars.iter().map(|v| (v.name.clone(), if v.secret { "***".to_string() } else { v.value.clone() })).collect(),
            status: status.to_string(),
            steps,
        };
        if let Ok(j) = serde_json::to_string_pretty(&summary) {
            let _ = envs::write_atomic(&res.join("result.json"), format!("{}\n", j).as_bytes());
        }
    }

    /// Wait for every machine-with-steps to reach LAB_RUN_DONE, reporting LAB_STEP lines as
    /// they arrive. The machines run concurrently, so poll each in a short round-robin slice.
    /// A step that runs again (the machine rebooted) is listed once, with its last run.
    fn run_steps(&mut self) -> Result<(i32, Vec<StepResult>)> {
        self.feed.clear();
        let with_steps: Vec<String> = self.vms.iter().filter(|v| v.has_steps()).map(|v| v.name.clone()).collect();
        if with_steps.is_empty() {
            ok("no steps");
            return Ok((0, Vec::new()));
        }
        if let Err(e) = self.wait_steps(with_steps.clone()) {
            self.read_steps_left(&with_steps);
            return Err(e);
        }
        // stable order: by machine, then step number
        let mut results = self.ended.clone();
        results.sort_by(|a, b| a.machine.cmp(&b.machine).then(a.n.cmp(&b.n)));
        let status = if results.iter().all(|r| r.ok) { 0 } else { 1 };
        Ok((status, results))
    }

    /// [`MultiLab::run_steps`]' wait on the machines PENDING.
    fn wait_steps(&mut self, mut pending: Vec<String>) -> Result<()> {
        while !pending.is_empty() {
            let mut still = Vec::new();
            for vm in pending.clone() {
                if Instant::now() >= self.deadline {
                    return Err(self.fail(&vm, Outcome::Timeout, "config run"));
                }
                // what was read while the others booted first, then a short slice per
                // machine so all progress roughly together
                let o = match self.held.remove(&vm) {
                    Some(o) => o,
                    None => self.serial_wait_in(&vm, &["LAB_RUN_DONE", "LAB_STEP"], &["LAB_FAIL", "ERROR"], 2.0, true)?,
                };
                match o {
                    Outcome::Until(line) if line.contains("LAB_RUN_DONE") => {
                        ok(&format!("[{}] all steps done", vm));
                        let n = outputs::parse_event(&line).and_then(|e| e.get("steps").and_then(util::py_int));
                        self.record_event("machine_done", json!({ "machine": vm, "steps": n }));
                    }
                    Outcome::Until(line) => {
                        // a LAB_STEP line: report it, keep waiting on this machine
                        self.end_step(&vm, &line);
                        still.push(vm);
                    }
                    Outcome::Timeout => {
                        self.reset_if_off(&vm);
                        still.push(vm);
                    }
                    other => return Err(self.fail(&vm, other, "config run")),
                }
            }
            pending = still;
        }
        Ok(())
    }

    /// A LAB_STEP line of VM: reported, into the test's record and the steps that ended (in
    /// place of an earlier run of the same step).
    fn end_step(&mut self, vm: &str, line: &str) {
        if let Some(rec) = self.rec.as_mut() {
            rec.flush_all(Some(vm));
        }
        let r = self.report_step(vm, line);
        self.ended.retain(|s| !(s.machine == r.machine && s.n == r.n));
        self.ended.push(r.clone());
        self.step_done(r);
    }

    /// Report one LAB_STEP line and return its record (`ok`: exit is expect_exit).
    fn report_step(&self, vm: &str, line: &str) -> StepResult {
        let ev = outputs::parse_event(line);
        let g = |k: &str| ev.as_ref().and_then(|e| e.get(k)).unwrap_or("").to_string();
        let (n, script, exit) = (g("n"), labdef::mask_secrets(&self.run_vars, &g("script")), g("exit"));
        // which host-side step is this (per-machine 1-based index) -> its expect_exit
        let expect =
            util::py_int(&n).and_then(|idx| self.vm(vm).steps.iter().find(|(i, _)| *i == idx)).map(|(_, s)| s.expect_exit).unwrap_or(0);
        let who = g("as");
        let ok_exit = util::py_int(&exit) == Some(expect) || (exit == "running" && self.step_keeps_running(vm, &n));
        if ok_exit {
            ok(&format!("[{} {}] {} -> exit {}", vm, who, script, exit));
        } else {
            err(&format!("[{} {}] {} -> exit {} (want {})", vm, who, script, exit, expect));
        }
        StepResult {
            machine: vm.to_string(),
            user: who,
            n: util::py_int(&n).unwrap_or(0),
            script,
            exit,
            expect_exit: expect,
            secs: g("secs").parse().unwrap_or(0.0),
            ok: ok_exit,
        }
    }

    /// A step ended: into the test's record, and result.json written again.
    fn step_done(&mut self, r: StepResult) {
        let Some(rec) = self.rec.as_mut() else { return };
        rec.step_end(r);
        let (dir, steps) = (rec.dir.clone(), rec.finished());
        self.write_result(&dir, "running", steps);
    }

    fn step_keeps_running(&self, vm: &str, n: &str) -> bool {
        util::py_int(n).and_then(|idx| self.vm(vm).steps.iter().find(|(i, _)| *i == idx)).map(|(_, s)| s.keep_running).unwrap_or(false)
    }
}

// --------------------------------------------------------------- loading / routing

/// Load + resolve a lab JSON file.
pub fn load_lab(path: &Path) -> Result<Lab> {
    labdef::LabDef::load(path)
}

/// Resolve the run file against its lab: `"lab": "school"` is `labs/school.json` in the home
/// (else the built-in lab `school`), `"lab": "./lab.json"` (anything with a `/` or `\`, or
/// ending in `.json`) is a lab file relative to the run file; a name may also be an
/// environment (`school-k7q3`). `lab_override` (`wtl run --lab`) replaces the file's `lab` (a
/// path in it is relative to the current folder). `extends`, `vars` and `${WTL_NAME}` are
/// applied first ([`crate::runconf`]). Returns the lab file path, the resolved lab, the resolved
/// run, and the environment when the lab is one.
pub fn load_run(config: &Path, lab_override: Option<&str>) -> Result<(PathBuf, Lab, Run, Option<EnvTarget>)> {
    let (value, vars) = crate::runconf::load(config, |k| std::env::var(k).ok())?;
    // a secret's value never shows in an error message
    let (lab_file, lab, mut run, target) =
        resolve_run(config, value, lab_override).map_err(|e| anyhow!("{}", labdef::mask_secrets(&vars, &format!("{:#}", e))))?;
    run.vars = vars;
    Ok((lab_file, lab, run, target))
}

fn resolve_run(config: &Path, value: serde_json::Value, lab_override: Option<&str>) -> Result<(PathBuf, Lab, Run, Option<EnvTarget>)> {
    let mut def = labdef::RunDef::from_value(value, &config.display().to_string())?;
    if let Some(o) = lab_override {
        def.lab = if labdef::lab_is_path(o) { util::abspath(Path::new(o)).to_string_lossy().into_owned() } else { o.to_string() };
    }
    if def.lab.trim().is_empty() {
        bail!("{}: no lab (set \"lab\", here or in the file it extends)", config.display());
    }
    let base_dir = util::abspath(config).parent().unwrap_or(Path::new(".")).to_path_buf();
    let lab_file = if labdef::lab_is_path(&def.lab) {
        let p = Path::new(&def.lab);
        let p = if p.is_absolute() { p.to_path_buf() } else { base_dir.join(p) };
        util::canon(&util::normpath(&p))
    } else {
        if !util::is_safe_name(&def.lab) {
            bail!("{}: lab {:?} must be a lab name (A-Z 0-9 . _ -) or a path to a lab file", config.display(), def.lab);
        }
        // what --lab NAME finds everywhere: a copy, a lab file, or a built lab's state name
        let home = Home::resolve()?;
        match ops::lookup_name(&home, &def.lab)? {
            Some(ops::Found { lab_file, lab, env }) => return finish_run(config, def, lab_file, lab, env),
            None => home.labs_dir().join(format!("{}.json", def.lab)),
        }
    };
    if !lab_file.is_file() {
        bail!("{}: lab {:?} not found ({} missing)", config.display(), def.lab, lab_file.display());
    }
    let lab = labdef::LabDef::load(&lab_file)?;
    finish_run(config, def, lab_file, lab, None)
}

/// Resolve a run file's steps and mounts against the lab it boots.
fn finish_run(
    config: &Path,
    def: labdef::RunDef,
    lab_file: PathBuf,
    lab: Lab,
    target: Option<EnvTarget>,
) -> Result<(PathBuf, Lab, Run, Option<EnvTarget>)> {
    let base_dir = util::abspath(config).parent().unwrap_or(Path::new(".")).to_path_buf();
    let host_resolve = |h: &str| {
        let p = Path::new(h);
        if p.is_absolute() {
            util::normpath(p).to_string_lossy().into_owned()
        } else {
            util::normpath(&base_dir.join(p)).to_string_lossy().into_owned()
        }
    };
    // ${WTL_HOST_<KEY>}: a machine's computer name, known only now (the lab's, or the
    // environment's own)
    let mut def = def;
    let hosts: IndexMap<String, String> = lab
        .machines
        .iter()
        .map(|m| {
            let h = target.as_ref().and_then(|(_, f)| f.hostnames.get(&m.name).cloned()).unwrap_or_else(|| m.hostname.clone());
            (format!("WTL_HOST_{}", host_var(&m.name)), h)
        })
        .collect();
    let sub = |v: &str, what: &str| -> Result<String> {
        crate::runconf::substitute_hosts(v, &hosts).map_err(|e| anyhow!("{}: {}: {}", config.display(), what, e))
    };
    for (i, st) in def.steps.iter_mut().enumerate() {
        st.run = sub(&st.run, &format!("step {} run", i + 1))?;
        if let Some(a) = &st.args {
            st.args = Some(sub(a, &format!("step {} args", i + 1))?);
        }
    }
    for (letter, host) in def.mount.iter_mut() {
        *host = sub(host, &format!("mount {}", letter))?;
    }
    let default_name = util::stem(util::basename(&config.to_string_lossy())).to_string();
    let run = def.resolve(&config.display().to_string(), &default_name, &lab, host_resolve)?;
    Ok((lab_file, lab, run, target))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_group_is_admin_scoped() {
        assert!(LAN_GROUP.starts_with("239."));
    }

    #[test]
    fn state_names_do_not_collide() {
        let lab = |name: Option<&str>| Lab {
            name: name.map(str::to_string),
            mode: labdef::Mode::Workgroup,
            admin_password: "p".into(),
            network: None,
            machines: vec![],
            users: vec![],
        };
        let root = &Home::fixed(Path::new("/r"));
        // labs/ in the home: the file name
        assert_eq!(state_name(root, Path::new("/r/labs/school.json"), &lab(None)), "school");
        // a built-in lab's copy in its state folder: its name too
        assert_eq!(state_name(root, Path::new("/r/labs/state/school/school.json"), &lab(None)), "school");
        // elsewhere: the file name + a hash of the path, different per project
        let a = state_name(root, Path::new("/p1/wintest/lab.json"), &lab(None));
        let b = state_name(root, Path::new("/p2/wintest/lab.json"), &lab(None));
        assert!(a.starts_with("lab-") && a.len() == 12 && a != b, "{} {}", a, b);
        assert_eq!(a, state_name(root, Path::new("/p1/wintest/lab.json"), &lab(None)), "stable");
        // an explicit name wins
        assert_eq!(state_name(root, Path::new("/p1/wintest/lab.json"), &lab(Some("myapp"))), "myapp");
    }
}
