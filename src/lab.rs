//! The lab commands of `wtl` (run, up, restore, stop, status, prepare, rebuild, doctor,
//! check-iso, home, init), and the helpers the runner ([`crate::labrun`]) is built from:
//! ports, files, and installing the Windows base images ([`crate::build`]).
//!
//! A lab is `labs/<name>.json` (see [`crate::labdef`]); a run is a `.json` run config that
//! names its lab. `wtl run CONFIG` builds the lab's 0 state once (installing Windows first if
//! a base image is missing), then every run starts from it.

use crate::assets;
use crate::home::Home;
use crate::labrun::{self, RunOpts};
use crate::logx::{err, log, ok};
use crate::util;
use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const AFTER_HELP: &str = r#"A LAB is a lab file: the domain, the machines, the users. A name (school, 2019,
single-win11, ...) is labs/NAME.json in the home, else the lab of that name built into wtl.
A CONFIG is a run file: the lab it boots, the host folders it mounts as read-only drives, and
the steps it runs on which machine as whom. The formats, with JSON Schemas (`wtl schema`):
https://github.com/mxrguspxrt/win-test-lab/blob/main/docs/CONFIG.md

The 0 state = Windows installed, the domain created, every member joined and its user
logging on automatically, all shut down cleanly. It is built once (by the first run, or
`wtl prepare LAB`) and frozen in the state folder; every run writes only to throwaway disks
on top of it, so a run starts from the 0 state and `wtl restore` takes a second.

`wtl up LAB --new` spawns an environment: a copy of the lab's 0 state, made in seconds, on
its own private network, so copies of one lab run side by side. It is addressed by its name
like a lab (`wtl status school-k7q3`, `wtl run CONFIG --lab school-k7q3`; LAB/MACHINE for one
machine); `wtl list` shows them, `wtl rm` deletes one.

The data (ISOs, base images, 0 states) lives in the home: `wtl home` shows where, and how
to move it (--home, WTL_HOME, a wtl.json, the user config file).

Exit: 0 all steps passed, 1 a step failed, 2 lab error, 3 timeout."#;

/// The lab commands.
#[derive(clap::Subcommand, Debug)]
pub enum Cmd {
    /// run a config: restore the lab it names to its 0 state, boot it, mount the host
    /// folders, run the steps and report each one (builds the 0 state the first time)
    Run(Target),
    /// stop the VMs and throw away everything since the 0 state (~1 s)
    Restore(Target),
    /// boot the lab from its 0 state without running anything (the VMs stay up); with a
    /// CONFIG, its lab with the CONFIG's folders mounted (for wtl exec)
    Up(Target),
    /// run one command on a machine of a lab that is up (after wtl up or wtl run) and print its
    /// output; the mounted drives are refreshed from their host folders first, so a file you
    /// changed or added there is what runs. Exit: the command's own exit code
    Exec(Exec),
    /// power the VMs off (changes kept until the next run / restore)
    #[command(visible_alias = "down")]
    Stop(Target),
    /// show the lab's 0 state, machines and last run
    Status(Target),
    /// build the 0 state (run does this automatically the first time)
    Prepare(Target),
    /// delete the 0 state; the next run builds a new domain (the Windows installs stay). An
    /// environment: make it fresh again from its lab's current 0 state
    #[command(visible_alias = "reset")]
    Rebuild(Target),
    /// list every lab with a 0 state and every environment: id, running or off, note
    #[command(visible_alias = "ls")]
    List,
    /// delete an environment (`wtl up LAB --new`): its VMs, disks and results
    Rm(Rm),
    /// check this host: QEMU and acceleration per CPU, UEFI firmware, disk space, and which
    /// ISO serves which OS (by the Windows build and CPU inside it)
    Doctor,
    /// check the ISOs you downloaded by hand: the Windows build and CPU inside each one, and
    /// with --sha256 HASH that one file's SHA-256 (from Microsoft's download page)
    CheckIso(CheckIso),
    /// show the home (where the ISOs, base images and 0 states are), how it was found, and
    /// where each folder's setting comes from
    Home,
    /// make DIR (default: the current folder) a home: writes DIR/wtl.json, so `wtl` run in
    /// DIR or below keeps its ISOs, images and 0 states there
    Init(Init),
}

/// `wtl exec LAB[/MACHINE] [--as WHO] [--timeout S] -- PROGRAM [ARGS...]`
#[derive(clap::Args, Debug)]
#[command(after_help = "Exit: the command's exit code; 124 it ran past --timeout and was stopped, 125 wtl exec itself failed \
(the lab is not up, ...), 127 the command could not be started, 130 stopped with Ctrl-C.

  wtl run smoke.json                           # boot, mount ./build as X:, run the steps; the VMs stay up
  wtl exec single-win11 -- X:/smoke.exe --fast # after changing ./build: X: is refreshed, then smoke.exe runs
  wtl exec school/CL1 --as system -- ipconfig /all")]
pub struct Exec {
    /// LAB, an environment, or LAB/MACHINE (a lab with several machines needs the machine);
    /// also a run CONFIG (its lab)
    #[arg(value_name = "LAB[/MACHINE]")]
    pub target: String,
    /// who runs it: logon (the machine's logged-on user, its desktop; the default), system,
    /// or another lab user
    #[arg(long = "as", value_name = "WHO")]
    pub as_: Option<String>,
    /// seconds it may run; then it is stopped and wtl exec exits 124
    #[arg(long, value_name = "S", default_value_t = 600, value_parser = positive_int)]
    pub timeout: i64,
    /// do not refresh the mounted drives from their host folders first
    #[arg(long)]
    pub no_refresh: bool,
    /// the program: a path in the guest (X:/app/test.exe; .ps1, .bat, .cmd and .msi run as in a
    /// step) or a command on its PATH (ipconfig, cmd), then its arguments
    #[arg(value_name = "PROGRAM [ARGS]", required = true, num_args = 1.., trailing_var_arg = true, allow_hyphen_values = true)]
    pub command: Vec<String>,
}

/// `wtl rm ENV`
#[derive(clap::Args, Debug)]
pub struct Rm {
    /// the environment, e.g. school-k7q3 (`wtl list` shows them)
    #[arg(value_name = "ENV")]
    pub name: String,
}

/// `wtl init [DIR]`
#[derive(clap::Args, Debug)]
pub struct Init {
    /// the folder (default: the current one)
    pub dir: Option<PathBuf>,
}

/// `wtl check-iso [FILE] [--sha256 HASH]`
#[derive(clap::Args, Debug)]
pub struct CheckIso {
    /// one ISO (default: every ISO in the ISO folder, see `wtl home`)
    pub file: Option<PathBuf>,
    /// the SHA-256 the download page lists for FILE; the file must match it
    #[arg(long, value_name = "HASH", requires = "file")]
    pub sha256: Option<String>,
}

/// What a command acts on, and its options.
#[derive(clap::Args, Debug)]
pub struct Target {
    /// LAB (a lab name, e.g. school, a lab file, or an environment, e.g. school-k7q3) or a
    /// CONFIG run file; `run` needs a CONFIG. `status` also takes LAB/MACHINE
    #[arg(value_name = "LAB|CONFIG")]
    pub target: String,
    /// `up`, `run`: make a new environment of the lab, a copy of its 0 state on its own private
    /// network, and boot that (`wtl list` shows it, `wtl rm` deletes it)
    #[arg(long)]
    pub new: bool,
    /// with --new: the environment's name after the lab's (exp42 -> school-exp42; default: 4
    /// random characters)
    #[arg(long, value_name = "NAME", requires = "new")]
    pub name: Option<String>,
    /// with --new: a one-line description, shown by `wtl list` and `wtl status`
    #[arg(long, value_name = "TEXT", requires = "new")]
    pub note: Option<String>,
    /// with --new: give machines new Windows computer names (renamed for real, a few minutes):
    /// KEY=NAME, KEY (-> KEY-SUFFIX, the environment's suffix: CL1-EXP42), or all; repeat it or use
    /// commas. Machines not named keep theirs; a CA host named gets its CA reinstalled
    #[arg(long, value_name = "ITEMS", requires = "new")]
    pub rename: Vec<String>,
    /// `run --new`: delete the environment after the run (also when a step failed); its
    /// results are moved into the lab's runs/ first
    #[arg(long, requires = "new")]
    pub rm: bool,
    /// `run`: run in this lab or environment instead of the one the run file names
    #[arg(long, value_name = "LAB", conflicts_with = "new")]
    pub lab: Option<String>,
    /// open the VM windows (default: headless, VNC addresses printed)
    #[arg(long)]
    pub show: bool,
    /// include Windows Update when a base image has to be installed (hours)
    #[arg(long)]
    pub updates: bool,
    /// seconds a step may run before it counts as "still running" (default 60; overrides
    /// the config's own `wait`)
    #[arg(long, value_name = "S", value_parser = positive_int)]
    pub wait: Option<i64>,
    /// give up after M minutes (default: the config's `timeout_min`, else 120)
    #[arg(long, value_name = "M", value_parser = whole_number)]
    pub timeout_min: Option<i64>,
}

fn whole_number(s: &str) -> Result<i64, String> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err("must be a whole number".into());
    }
    s.parse().map_err(|_| "is too large".to_string())
}

fn positive_int(s: &str) -> Result<i64, String> {
    match whole_number(s) {
        Ok(n) if n > 0 => Ok(n),
        _ => Err("must be a positive integer".into()),
    }
}

/// `wtl CMD ...`; returns the exit code.
pub fn main(cmd: &Cmd) -> i32 {
    match run_cli(cmd) {
        Ok(code) => code,
        Err(e) => {
            err(&format!("{:#}", e));
            2
        }
    }
}

fn run_cli(cmd: &Cmd) -> Result<i32> {
    let (cmd, t) = match cmd {
        Cmd::Doctor => return doctor(),
        Cmd::CheckIso(c) => return check_iso(c),
        Cmd::Home => {
            print!("{}", Home::resolve()?.describe());
            return Ok(0);
        }
        Cmd::Init(i) => {
            let dir = i.dir.clone().unwrap_or_else(|| PathBuf::from("."));
            let p = crate::home::init(&dir)?;
            ok(&format!("wrote {}: wtl run in {} or below keeps its data there", p.display(), util::canon(&dir).display()));
            return Ok(0);
        }
        Cmd::List => return Ok(labrun::list()),
        Cmd::Rm(r) => return Ok(labrun::remove_env(&r.name)),
        Cmd::Exec(x) => return Ok(exec(x)),
        Cmd::Run(t) => ("run", t),
        Cmd::Restore(t) => ("restore", t),
        Cmd::Up(t) => ("up", t),
        Cmd::Stop(t) => ("stop", t),
        Cmd::Status(t) => ("status", t),
        Cmd::Prepare(t) => ("prepare", t),
        Cmd::Rebuild(t) => ("rebuild", t),
    };
    let mut opts = RunOpts { show: t.show, updates: t.updates, wait: t.wait, timeout_min: t.timeout_min, machine: None };
    let target = t.target.as_str();
    if t.new && cmd != "up" && cmd != "run" {
        bail!("--new works with wtl up and wtl run");
    }
    if t.rm && cmd != "run" {
        bail!("--rm works with wtl run --new (wtl rm ENV deletes an environment)");
    }
    if t.lab.is_some() && cmd != "run" {
        bail!("--lab works with wtl run (the other commands take the lab or environment itself)");
    }
    let note = t.note.as_deref().unwrap_or("");
    // a run config: an existing .json file that is not itself a lab
    let is_file = Path::new(target).is_file();
    if cmd == "run" {
        if !is_file {
            bail!("usage: wtl run CONFIG  (a run .json file, e.g. examples/configs/school-smoke.json; not found: {})", target);
        }
        let config = util::canon(Path::new(target));
        let (lab_file, lab, run, env) = labrun::load_run(&config, t.lab.as_deref()).context("config error")?;
        let (lab_file, lab, run, env) = if t.new {
            let made = match labrun::spawn(&lab_file, lab, &opts, env, t.name.as_deref(), note, &t.rename) {
                Ok((_, _, (n, _))) => n,
                Err(e) => return Ok(labrun::exit_code(Err(e))),
            };
            // the run file again, against the new environment: its computer names (${WTL_HOST_*})
            let (lf, l, r, e) = labrun::load_run(&config, Some(&made)).context("config error")?;
            (lf, l, r, e)
        } else {
            (lab_file, lab, run, env)
        };
        let made = env.as_ref().map(|(n, _)| n.clone());
        let code = labrun::run(cmd, &lab_file, Some(config), Some(run), lab, &opts, env);
        if let (true, Some(name)) = (t.rm, made) {
            let rm = labrun::keep_results_and_remove(&name);
            return Ok(if code == 0 { rm } else { code });
        }
        return Ok(code);
    }
    // the other commands take a LAB name, an environment, a lab .json file, or a run config
    // (which names its lab); `status` also LAB/MACHINE
    // `up CONFIG`: the run file too, for its mounts
    let mut up_config: Option<PathBuf> = None;
    let (lab_file, lab, env) = if is_file {
        let p = util::canon(Path::new(target));
        match labrun::load_run(&p, None) {
            Ok((lab_file, lab, _, env)) => {
                if cmd == "up" {
                    up_config = Some(p.clone());
                }
                (lab_file, Some(lab), env)
            }
            // a run config that does not load (e.g. a required var is not set): say why
            Err(e) if is_run_config(&p) => return Err(e.context("config error")),
            Err(_) => (p, None, None), // not a run config: treat it as a lab file
        }
    } else {
        let (name, machine) = match target.rsplit_once('/') {
            Some((n, m)) if !n.is_empty() && !m.is_empty() => (n, Some(m)),
            _ => (target, None),
        };
        if machine.is_some() && cmd != "status" {
            bail!("{}: LAB/MACHINE works with wtl status; wtl {} acts on the whole lab ({})", target, cmd, name);
        }
        opts.machine = machine.map(str::to_string);
        if !util::is_safe_name(name) {
            bail!("bad lab name {:?}", name);
        }
        let home = Home::resolve()?;
        match assets::lab_file(&home, name)? {
            Some(f) => (f, None, None),
            None => match labrun::open_env(&home, name)? {
                Some((lab_file, lab, env)) => (lab_file, Some(lab), Some(env)),
                None => bail!(
                    "no lab or environment {} (labs in {} or built in: {}; environments: wtl list)",
                    name,
                    home.labs_dir().display(),
                    assets::lab_names(&home).join(" ")
                ),
            },
        }
    };
    let lab = match lab {
        Some(l) => l,
        None => labrun::load_lab(&lab_file).context("lab error")?,
    };
    let (lab_file, lab, env) = if t.new {
        match labrun::spawn(&lab_file, lab, &opts, env, t.name.as_deref(), note, &t.rename) {
            Ok((lf, l, e)) => (lf, l, Some(e)),
            Err(e) => return Ok(labrun::exit_code(Err(e))),
        }
    } else {
        (lab_file, lab, env)
    };
    if let Some(config) = up_config {
        // the run file again, against the environment if one was made (its ${WTL_HOST_*})
        let made = env.as_ref().map(|(n, _)| n.clone());
        let (lab_file, lab, run, env) = labrun::load_run(&config, made.as_deref()).context("config error")?;
        return Ok(labrun::run(cmd, &lab_file, Some(config), Some(run), lab, &opts, env));
    }
    Ok(labrun::run(cmd, &lab_file, None, None, lab, &opts, env))
}

/// `wtl exec`: find the lab (or environment) and the machine, then run the command there.
fn exec(x: &Exec) -> i32 {
    let found = (|| -> Result<_> {
        let target = x.target.as_str();
        if Path::new(target).is_file() {
            let p = util::canon(Path::new(target));
            return match labrun::load_run(&p, None) {
                Ok((lab_file, lab, _, env)) => Ok((lab_file, lab, env, None)),
                Err(e) if is_run_config(&p) => Err(e.context("config error")),
                // not a run config: a lab file
                Err(_) => Ok((p.clone(), labrun::load_lab(&p).context("lab error")?, None, None)),
            };
        }
        let (name, machine) = match target.rsplit_once('/') {
            Some((n, m)) if !n.is_empty() && !m.is_empty() => (n, Some(m.to_string())),
            _ => (target, None),
        };
        if !util::is_safe_name(name) {
            bail!("bad lab name {:?}", name);
        }
        let home = Home::resolve()?;
        let (lab_file, lab, env) = match assets::lab_file(&home, name)? {
            Some(f) => {
                let lab = labrun::load_lab(&f).context("lab error")?;
                (f, lab, None)
            }
            None => match labrun::open_env(&home, name)? {
                Some((lab_file, lab, env)) => (lab_file, lab, Some(env)),
                None => bail!("no lab or environment {} (wtl list shows the ones with a 0 state)", name),
            },
        };
        Ok((lab_file, lab, env, machine))
    })();
    let (lab_file, lab, env, machine) = match found {
        Ok(f) => f,
        Err(e) => {
            err(&format!("{:#}", e));
            return labrun::EXIT_ERROR;
        }
    };
    let opts = RunOpts { machine, ..Default::default() };
    let req = labrun::ExecReq {
        as_: x.as_.clone(),
        program: x.command[0].clone(),
        args: x.command[1..].to_vec(),
        timeout: x.timeout,
        refresh: !x.no_refresh,
    };
    labrun::run_exec(&lab_file, lab, &opts, env, &req)
}

/// Does this JSON file look like a run config (a `lab` or `extends` key, no `machines`)?
fn is_run_config(p: &Path) -> bool {
    let v: Option<serde_json::Value> = std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str(&t).ok());
    v.as_ref()
        .and_then(|v| v.as_object())
        .is_some_and(|m| (m.contains_key("lab") || m.contains_key("extends")) && !m.contains_key("machines"))
}

/// `wtl doctor`: what this host can run, and which ISO serves which OS. Exit 0 if the host
/// can run at least one OS it has an ISO for, else 1.
fn doctor() -> Result<i32> {
    use crate::qemu::{Accel, Arch, Env};
    let home = Home::resolve()?;
    let vars = crate::qemu::seed_vars(&home);
    let env = Env::from_vars(&home, &vars)?;
    let mark = |good: bool| if good { "ok  " } else { "MISS" };
    println!("host: {} {}, wtl {}, home {}", std::env::consts::OS, std::env::consts::ARCH, env!("CARGO_PKG_VERSION"), home.dir.display());
    let mut runnable = Vec::new();
    for arch in [Arch::X64, Arch::Arm64] {
        let q = env.qemu_for(arch);
        let have = util::which(q).is_some();
        let accel = env.accel_for(arch);
        let how = match accel {
            Accel::Tcg => "emulated (TCG): works, several times slower".to_string(),
            a => format!("hardware-accelerated ({:?})", a).to_lowercase(),
        };
        println!(
            "{} {:5} guests: {} - {}",
            mark(have),
            arch.as_str(),
            q,
            if have { how } else { format!("not found (install QEMU: {})", crate::qemu::QEMU_HINT) }
        );
        let (code, vars_f) = match arch {
            Arch::X64 => (&env.ovmf_code, &env.ovmf_vars),
            Arch::Arm64 => (&env.aavmf_code, &env.aavmf_vars),
        };
        let fw = code.is_file() && vars_f.is_file();
        println!(
            "     {:5} UEFI firmware: {} {}",
            arch.as_str(),
            mark(fw),
            if fw { code.display().to_string() } else { format!("{} / {} not found", code.display(), vars_f.display()) }
        );
        if have {
            runnable.push(arch);
        }
    }
    if env.accel == Accel::Kvm {
        let kvm = std::fs::OpenOptions::new().read(true).write(true).open("/dev/kvm").is_ok();
        println!(
            "{} /dev/kvm {}",
            mark(kvm),
            if kvm { "is writable".to_string() } else { format!("missing or not writable ({})", crate::qemu::KVM_HINT) }
        );
    }
    let qi = util::which(&env.qemu_img).is_some();
    println!("{} qemu-img: {}", mark(qi), env.qemu_img);
    match util::free_gb(&env.images_dir) {
        Some(g) => println!(
            "{} {} GiB free for {} (an install needs 20-30 GiB, a lab's 0 state a few more)",
            mark(g >= 30),
            g,
            env.images_dir.display()
        ),
        None => println!("     free space for {}: unknown", env.images_dir.display()),
    }
    // the ISOs
    println!("ISOs in {}:", env.iso_dir.display());
    let mut isos: Vec<PathBuf> = std::fs::read_dir(&env.iso_dir)
        .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("iso"))).collect())
        .unwrap_or_default();
    isos.sort();
    for p in &isos {
        match crate::winiso::iso_build_arch(p) {
            Ok((b, a)) => println!("     {:6} {:5} {}", b, a, util::basename(&p.to_string_lossy())),
            Err(e) => println!("     -      -     {} ({:#})", util::basename(&p.to_string_lossy()), e),
        }
    }
    if isos.is_empty() {
        println!("     none (where to get them: https://github.com/mxrguspxrt/win-test-lab/blob/main/docs/ISOS.md)");
    }
    println!("OS keys:");
    let table = assets::oslist(&home)?;
    let mut usable = 0;
    for os in crate::oslist::parse_table(&table) {
        let arch = Arch::parse(&os.arch).unwrap_or_default();
        // a VHD-import OS (2003/2008 R2) is served by a .vhd, every other OS by an install ISO
        let src =
            if os.is_vhd() { crate::build::find_vhd(&home, &env.iso_dir, &os) } else { crate::build::find_iso(&home, &env.iso_dir, &os) };
        let image = env.images_dir.join(format!("{}-client.qcow2", os.key)).is_file()
            || env.images_dir.join(format!("{}-dc.qcow2", os.key)).is_file();
        let speed = if env.accel_for(arch) == Accel::Tcg { "emulated" } else { "native" };
        let ok_ = src.is_some() && runnable.contains(&arch);
        if ok_ {
            usable += 1;
        }
        let none = if os.is_vhd() {
            match crate::vhd::download_url(&crate::vhd::parse_catalog(&crate::assets::vhds(&home)), &os.key) {
                Some(u) => format!("no VHD - download it from {}", u),
                None => "no VHD".to_string(),
            }
        } else {
            "no ISO".to_string()
        };
        println!(
            "{} {:12} {:5} {:8} {}{}",
            mark(ok_),
            os.key,
            os.arch,
            speed,
            src.map(|p| util::basename(&p.to_string_lossy()).to_string()).unwrap_or(none),
            if image { "  (base image installed)" } else { "" }
        );
    }
    Ok(if usable > 0 { 0 } else { 1 })
}

/// `wtl check-iso`: what each ISO is (build, CPU, editions) and which OS key it serves; with
/// --sha256, that the file is byte-for-byte the one Microsoft published. Exit 1 on a mismatch
/// or an unreadable file.
fn check_iso(c: &CheckIso) -> Result<i32> {
    let home = Home::resolve()?;
    let vars = crate::qemu::seed_vars(&home);
    let env = crate::qemu::Env::from_vars(&home, &vars)?;
    let files: Vec<PathBuf> = match &c.file {
        Some(f) => vec![f.clone()],
        None => {
            let mut v: Vec<PathBuf> = std::fs::read_dir(&env.iso_dir)
                .with_context(|| format!("cannot read {}", env.iso_dir.display()))?
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("iso")))
                .collect();
            v.sort();
            v
        }
    };
    let table = crate::oslist::parse_table(&assets::oslist(&home)?);
    let mut bad = 0;
    for f in &files {
        println!("{}", f.display());
        match crate::winiso::Media::open(f).and_then(|mut m| m.images()) {
            Ok(imgs) => {
                let first = imgs.first();
                let (b, a) = (first.and_then(|i| i.build).unwrap_or(0), first.map(|i| i.arch_name()).unwrap_or_default());
                let keys: Vec<&str> = table.iter().filter(|o| !o.is_vhd() && o.served_by(&imgs)).map(|o| o.key.as_str()).collect();
                println!(
                    "  Windows build {}, {}; serves: {}",
                    b,
                    a,
                    if keys.is_empty() { "no OS key (not in the OS table)".to_string() } else { keys.join(" ") }
                );
                for i in &imgs {
                    println!("    {:2} {:24} {:12} {}", i.index, i.edition_id, i.installation_type, i.name);
                }
            }
            Err(e) => {
                println!("  not a Windows install disc: {:#}", e);
                bad += 1;
            }
        }
        if let Some(want) = &c.sha256 {
            print!("  SHA-256 ");
            let _ = std::io::stdout().flush();
            let got = crate::sha256::file_hex(f)?;
            if got.eq_ignore_ascii_case(want.trim()) {
                println!("{} matches", got);
            } else {
                println!("{} DOES NOT MATCH {}", got, want.trim());
                bad += 1;
            }
        }
    }
    Ok(if bad > 0 { 1 } else { 0 })
}

/// 127.0.0.1:PORT can be bound
fn port_free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}

/// an ephemeral free TCP port on 127.0.0.1
pub(crate) fn free_port() -> Option<u16> {
    std::net::TcpListener::bind(("127.0.0.1", 0)).ok()?.local_addr().ok().map(|a| a.port())
}

/// N (10..99, then 0..9) such that 127.0.0.1:(5900+N) is free: where QEMU starts looking (it
/// takes the next free one itself if another lab got there first, see [`bound_vnc_display`])
pub(crate) fn pick_vnc_display() -> Option<u16> {
    (10..100).chain(0..10).find(|n| port_free(5900 + n))
}

/// The VNC display a just-started QEMU actually took (it was asked for `asked` or the next free
/// one), read over its QMP socket; `asked` if QMP does not answer within a few seconds.
pub(crate) fn bound_vnc_display(qmp: &crate::qmp::Addr, asked: u16) -> u16 {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let port = crate::qmp::Qmp::connect(qmp, std::time::Duration::from_secs(5)).and_then(|mut q| q.vnc_port());
        match port {
            Ok(Some(p)) if p >= 5900 => return p - 5900,
            Ok(_) => return asked,
            Err(_) if std::time::Instant::now() < end => std::thread::sleep(std::time::Duration::from_millis(250)),
            Err(e) => {
                crate::logx::warn(&format!("cannot ask QEMU for its VNC port ({:#}); assuming 127.0.0.1:{}", e, 5900 + asked));
                return asked;
            }
        }
    }
}

/// a unix socket path short enough (<= 100 chars; sun_path is ~108)
pub(crate) fn sock_path(preferred: PathBuf, name: &str) -> PathBuf {
    if preferred.as_os_str().len() <= 100 {
        return preferred;
    }
    let dir = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()).unwrap_or_else(|| "/tmp".into());
    PathBuf::from(dir).join(format!("wtl-{}.sock", name))
}

/// A small text file's content without its trailing newline.
pub(crate) fn read_trim(p: &Path) -> Option<String> {
    std::fs::read_to_string(p).ok().map(|s| s.trim_end_matches(['\r', '\n']).to_string())
}

/// Print a file to stderr, indented (e.g. QEMU's log after it died).
pub(crate) fn indent_file(p: &Path) {
    if let Ok(s) = std::fs::read(p) {
        for l in String::from_utf8_lossy(&s).lines() {
            eprintln!("    {}", l);
        }
    }
}

pub(crate) fn write_file(p: &Path, data: impl AsRef<[u8]>) -> Result<()> {
    std::fs::write(p, data).with_context(|| format!("cannot write {}", p.display()))
}

/// One base image (`images/<image>.qcow2`) to install with `wtl build-image`.
pub(crate) struct BaseBuild {
    /// short label for the log prefix and STATE/build-<tag>.log
    pub tag: String,
    /// OS key from the OS table
    pub os: String,
    /// image name: images/<image>.qcow2
    pub image: String,
    /// the Windows computer name baked into the image (the lab renames each machine later)
    pub computer: String,
}

impl BaseBuild {
    pub(crate) fn new(tag: &str, os: &str, image: &str, computer: &str) -> BaseBuild {
        BaseBuild { tag: tag.into(), os: os.into(), image: image.into(), computer: computer.into() }
    }
}

/// Install Windows into each base image (unattended, in parallel): each build is this program
/// again (`wtl build-image`, see [`crate::build`]), its output tee'd to
/// LOG_DIR/build-<tag>.log and shown prefixed with `[tag]`. `vars` supplies the WTL_* settings
/// passed on (the home and its folders included, so the build sees the same ones); `nap`
/// sleeps (and fails on Ctrl-C). The caller checks that the images exist afterwards.
pub(crate) fn build_base_images(
    vars: &HashMap<String, String>,
    log_dir: &Path,
    builds: &[BaseBuild],
    updates: bool,
    show: bool,
    nap: &dyn Fn(f64) -> Result<()>,
) -> Result<()> {
    if builds.is_empty() {
        return Ok(());
    }
    let names: Vec<&str> = builds.iter().map(|b| b.tag.as_str()).collect();
    log(&format!(
        "installing Windows for: {} (unattended; {})",
        names.join(" "),
        if updates { "with Windows Update, hours" } else { "no updates, ~10-30 min" }
    ));
    // WTL_BUILDER: what runs one build (the tests point it at a fake); default this program
    let me = std::env::current_exe().context("cannot find this program's path")?;
    let builder = vars.get("WTL_BUILDER").cloned().or_else(|| std::env::var("WTL_BUILDER").ok()).filter(|b| !b.is_empty());
    let mut kids = Vec::new();
    for (i, b) in builds.iter().enumerate() {
        let mut cmd = match &builder {
            Some(x) => Command::new(x),
            None => {
                let mut c = Command::new(&me);
                c.arg("build-image");
                c
            }
        };
        cmd.args([&b.os, "--name", &b.image, "--computer-name", &b.computer]);
        if !updates {
            cmd.arg("--no-updates");
        }
        if show {
            cmd.arg("--show");
        }
        for (k, v) in vars {
            if k.starts_with("WTL_") {
                cmd.env(k, v);
            }
        }
        let (reader, writer) = std::io::pipe().context("pipe")?;
        cmd.stdin(Stdio::null()).stdout(writer.try_clone().context("pipe")?).stderr(writer);
        let child =
            cmd.spawn().with_context(|| format!("cannot run the image builder ({})", builder.as_deref().unwrap_or("wtl build-image")))?;
        drop(cmd); // closes our copies of the pipe's write end
        let logf = log_dir.join(format!("build-{}.log", b.tag));
        let tag = b.tag.clone();
        let t = std::thread::spawn(move || {
            let mut lf = std::fs::File::create(logf).ok();
            for line in std::io::BufReader::new(reader).split(b'\n').map_while(Result::ok) {
                if let Some(f) = lf.as_mut() {
                    let _ = f.write_all(&line);
                    let _ = f.write_all(b"\n");
                }
                println!("[{}] {}", tag, String::from_utf8_lossy(&line));
            }
        });
        kids.push((child, t));
        if i + 1 < builds.len() {
            nap(10.0)?; // the builds pick their VNC displays one after the other
        }
    }
    for (mut child, t) in kids {
        while let Ok(None) = child.try_wait() {
            nap(0.5)?;
        }
        let _ = t.join();
    }
    Ok(())
}

/// `wtl build-image OS [--name NAME] [--computer-name CN] [--no-updates] [--show] [--iso PATH]`
#[derive(clap::Args, Debug)]
#[command(
    about = "Install Windows into a base image, unattended: images/<NAME>.qcow2",
    after_help = "OS is an OS key (2012 2016 2019 2022 2025 win10 win11 win11-arm64; `wtl doctor` lists them).\n\
                  The ISO is found in the ISO folder by the Windows build and CPU inside it (or\n\
                  the home's images-list.conf, or --iso). `wtl run` does this itself for a missing\n\
                  base image. Exit: 0 built (or already there), 2 error, 3 timeout."
)]
pub struct BuildCli {
    /// the OS key
    pub os: String,
    /// image file images/NAME.qcow2 (default: the OS key)
    #[arg(long)]
    pub name: Option<String>,
    /// the Windows computer name (default `WTL-<os>`, max 15 chars)
    #[arg(long, value_name = "CN")]
    pub computer_name: Option<String>,
    /// skip Windows Update
    #[arg(long)]
    pub no_updates: bool,
    /// open the VM window (default: headless, VNC address printed)
    #[arg(long)]
    pub show: bool,
    /// use this ISO
    #[arg(long, value_name = "PATH")]
    pub iso: Option<PathBuf>,
    /// give up after H hours (default 12)
    #[arg(long, value_name = "H", default_value_t = 12.0)]
    pub timeout_h: f64,
}

/// `wtl build-image ...`; returns the exit code.
pub fn build_main(a: &BuildCli) -> i32 {
    let r = (|| -> Result<()> {
        let home = Home::resolve()?;
        let table = assets::oslist(&home)?;
        let os = crate::oslist::lookup(&table, &a.os).ok_or_else(|| {
            let keys: Vec<String> = crate::oslist::parse_table(&table).into_iter().map(|o| o.key).collect();
            anyhow::anyhow!("unknown OS '{}' (known: {})", a.os, keys.join(" "))
        })?;
        let image = a.name.clone().unwrap_or_else(|| os.key.clone());
        if !util::is_safe_name(&image) {
            bail!("--name: letters, digits, . _ - only");
        }
        let computer = a.computer_name.clone().unwrap_or_else(|| format!("WTL-{}", os.key));
        if computer.is_empty() || computer.len() > 15 || !computer.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            bail!("--computer-name: 1-15 letters, digits, -");
        }
        let vars = crate::qemu::seed_vars(&home);
        let env = crate::qemu::Env::from_vars(&home, &vars)?;
        let qmp_tcp = match std::env::var("WTL_QMP").unwrap_or_default().as_str() {
            "tcp" => true,
            "unix" => false,
            _ => !cfg!(unix),
        };
        crate::sys::install_interrupt_handler();
        crate::build::build(
            &env,
            &crate::build::Build {
                os: &os,
                image: &image,
                computer: &computer,
                updates: !a.no_updates,
                show: a.show,
                iso: a.iso.clone(),
                timeout_h: a.timeout_h,
            },
            qmp_tcp,
        )
    })();
    match r {
        Ok(()) => 0,
        Err(e) => match e.downcast_ref::<crate::build::BuildError>() {
            Some(b) => b.0,
            None => {
                err(&format!("{:#}", e));
                2
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_socket_paths() {
        let long = PathBuf::from(format!("/{}/dc.qmp", "x".repeat(120)));
        let p = sock_path(long, "lab-2019-dc");
        assert!(p.as_os_str().len() <= 100, "{}", p.display());
        assert!(p.to_string_lossy().ends_with("wtl-lab-2019-dc.sock"));
        assert_eq!(sock_path(PathBuf::from("/s/dc.qmp"), "x"), PathBuf::from("/s/dc.qmp"));
    }

    #[test]
    fn option_values() {
        assert_eq!(positive_int("5"), Ok(5));
        assert!(positive_int("0").is_err());
        assert!(positive_int("-1").is_err());
        assert_eq!(whole_number("0"), Ok(0));
        assert!(whole_number("1.5").is_err());
    }
}
