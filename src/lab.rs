//! The `wtl` commands (build, start, exec, stop, save, copy-thin, reset, test, list, status,
//! ...; see [`crate::labrun::ops`]) and their 0.8.0 forms (`run`, `up`, `exec LAB -- PROGRAM`,
//! ...), which keep working, hidden, each with one deprecation line naming its replacement.
//! Also the helpers the runner ([`crate::labrun`]) is built from: ports, files, and installing
//! the Windows base images ([`crate::build`]).

use crate::assets;
use crate::home::Home;
use crate::labrun::ops::{self, CopyReq, Found, TestMode};
use crate::labrun::{self, ExecReq, RunOpts};
use crate::logx::{err, log, ok, warn};
use crate::util;
use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

pub const AFTER_HELP: &str = r#"A lab is built from a lab file (--lab NAME: labs/NAME.json in the home, or a lab built
into wtl; or the path of a lab .json): the domain, the machines, the users. A run file
(--config FILE) names its lab, the host folders it mounts and the steps it runs.
Formats: https://github.com/mxrguspxrt/win-test-lab/blob/main/docs/CONFIG.md

A lab has a saved state (what build, copy-thin or the last save made) and, once started,
unsaved changes: stop keeps them, save keeps them for good, reset discards them. A thin
copy (copy-thin) stores only what differs from its original. Times take a unit: 30s 15m 2h 30d.

  wtl build --lab office
  wtl start --lab office --mount X=./app
  wtl exec  --lab office --on PC1 --as system --run X:/install.bat
  wtl save  --lab office
  wtl test  --config office-run.json --reset

Exit: 0 ok, 1 a step failed (or stop could not power a machine off), 2 error, 3 timeout;
wtl exec: the command's exit code."#;

/// The lab commands.
#[derive(clap::Subcommand, Debug)]
pub enum Cmd {
    /// build a lab from its lab file: install Windows where a base image is missing, create
    /// the domain, join the machines (already built: nothing to do)
    Build(BuildArgs),
    /// delete a lab and build it again from its lab file
    Rebuild(RebuildArgs),
    /// delete a lab: its disks, unsaved changes and results
    Delete(DeleteArgs),
    /// power a lab on where it was, with its unsaved changes; machines that run are left alone
    Start(StartArgs),
    /// run one command on a machine of a running lab; the mounted folders are refreshed first,
    /// the output and exit code also kept in the lab's runs/exec/
    Exec(ExecArgs),
    /// shut a lab down cleanly, members first, the DC last; its unsaved changes are kept
    Stop(StopArgs),
    /// make a lab's unsaved changes part of its saved state (stops it first)
    Save(SaveArgs),
    /// a new lab from a lab's current state, unsaved changes included, storing only what
    /// differs from its original (stops it first); prints the new lab's name
    CopyThin(CopyThinArgs),
    /// power a lab off and go back to its saved state, discarding its unsaved changes
    Reset(ResetArgs),
    /// set a lab's note, or when a thin copy expires
    Set(SetArgs),
    /// run a run file's steps on its lab and report pass or fail (never builds)
    Test(TestArgs),
    /// every lab: its original, running or off, unsaved changes, size, expiry, note
    List(ListArgs),
    /// one lab: its state, machines, copies and last test
    Status(StatusArgs),
    /// check this host: QEMU and acceleration per CPU, UEFI firmware, disk space, and which
    /// ISO serves which OS (by the Windows build and CPU inside it)
    Doctor,
    /// show the home (where the ISOs, base images and labs are), how it was found, and where
    /// each folder's setting comes from
    Home,
    /// make a folder a home: writes DIR/wtl.json, so `wtl` run in DIR or below keeps its
    /// ISOs, images and labs there
    Init(Init),
    /// check ISOs you downloaded by hand: the Windows build and CPU inside, and with --sha256
    /// the file's SHA-256 (from Microsoft's download page)
    CheckIso(CheckIso),
    #[command(hide = true)]
    Run(Target),
    #[command(hide = true)]
    Up(Target),
    #[command(hide = true)]
    Restore(Target),
    #[command(hide = true)]
    Prepare(Target),
    #[command(hide = true)]
    Down(Target),
    #[command(hide = true)]
    Rm(Rm),
    #[command(hide = true)]
    Ls,
}

fn dur(s: &str) -> Result<Duration, String> {
    util::parse_duration(s)
}

/// `wtl build`
#[derive(clap::Args, Debug)]
pub struct BuildArgs {
    /// the lab: a lab name (labs/NAME.json, a built-in lab) or the path of a lab .json
    #[arg(long, value_name = "LAB")]
    pub lab: Option<String>,
    /// also install Windows Update when a base image has to be installed (hours)
    #[arg(long)]
    pub updates: bool,
    /// give up after this long, counted from when the base images exist (default 2h)
    #[arg(long, value_name = "TIME", value_parser = dur)]
    pub timeout: Option<Duration>,
    /// open the machines' windows (default: headless, VNC addresses printed)
    #[arg(long)]
    pub show: bool,
}

/// `wtl rebuild`
#[derive(clap::Args, Debug)]
pub struct RebuildArgs {
    /// the lab (not a thin copy)
    #[arg(long, value_name = "LAB")]
    pub lab: Option<String>,
    /// also install Windows Update when a base image has to be installed (hours)
    #[arg(long)]
    pub updates: bool,
    /// give up after this long, counted from when the base images exist (default 2h)
    #[arg(long, value_name = "TIME", value_parser = dur)]
    pub timeout: Option<Duration>,
    /// open the machines' windows
    #[arg(long)]
    pub show: bool,
    /// delete the thin copies that read from the lab first (refused if one runs)
    #[arg(long)]
    pub delete_copies: bool,
    #[arg(hide = true, value_name = "LAB")]
    pub target: Option<String>,
    #[arg(long, hide = true, value_name = "M", value_parser = positive_int)]
    pub timeout_min: Option<i64>,
}

/// `wtl delete`
#[derive(clap::Args, Debug)]
pub struct DeleteArgs {
    /// the lab or thin copy
    #[arg(long, value_name = "LAB")]
    pub lab: Option<String>,
    /// delete the thin copies that read from it first (refused if one runs)
    #[arg(long)]
    pub delete_copies: bool,
}

/// `wtl start`
#[derive(clap::Args, Debug)]
pub struct StartArgs {
    /// the lab or thin copy
    #[arg(long, value_name = "LAB", conflicts_with = "config")]
    pub lab: Option<String>,
    /// the lab a run file names, with the run file's mounts on the machines that have steps
    /// (as wtl test puts them; the steps do not run)
    #[arg(long, value_name = "FILE")]
    pub config: Option<PathBuf>,
    /// mount a host folder as a read-only drive on every machine: LETTER=FOLDER (not C or D);
    /// repeat it for more. Not remembered: give them on every start
    #[arg(long, value_name = "L=DIR", conflicts_with = "config")]
    pub mount: Vec<String>,
    /// open the machines' windows (default: headless, VNC addresses printed)
    #[arg(long)]
    pub show: bool,
    /// give up after this long (default 30m; 3h when an emulated machine boots)
    #[arg(long, value_name = "TIME", value_parser = dur)]
    pub timeout: Option<Duration>,
}

/// `wtl exec`
#[derive(clap::Args, Debug)]
#[command(after_help = "--run starts a path in the guest by its type (.exe, .ps1, .bat/.cmd, .msi), a cmd built-in (dir, \
copy, ...), or a program on the guest's PATH (ipconfig). --args is given to it as one command line, unchanged.
--powershell (or --powershell-file) runs PowerShell instead, in the root of the first mounted drive, up to its \
first error (exit 1); without one it exits with the code of its last program.

Commands run side by side. One whose mounted folder changed waits until no other runs on the machine.

Exit: the command's exit code; 124 it ran past --timeout and was stopped, 125 wtl exec itself failed (the lab \
is not running, a bad option, ...), 127 the command could not be started, 130 stopped with Ctrl-C.

  wtl exec --lab office --on PC1 --run X:/smoke.exe --args \"--fast\"
  wtl exec --lab office --on PC1 --as system --run ipconfig --args /all
  wtl exec --lab office --on PC1 --powershell 'Get-Service WinRM | Select-Object Status'
  wtl exec --lab office --on PC1 --powershell-file check.ps1")]
pub struct ExecArgs {
    /// the lab (running)
    #[arg(long, value_name = "LAB", conflicts_with = "config")]
    pub lab: Option<String>,
    /// the lab a run file names (its variables are set for the command too)
    #[arg(long, value_name = "FILE")]
    pub config: Option<PathBuf>,
    /// the machine (not needed when the lab has one)
    #[arg(long, value_name = "MACHINE")]
    pub on: Option<String>,
    /// the program: a path in the guest (X:/app/test.exe), a cmd built-in or a program on
    /// the guest's PATH
    #[arg(long, value_name = "PROGRAM")]
    pub run: Option<String>,
    /// its arguments, one string, as in a run file's step
    #[arg(long, value_name = "ARGS", allow_hyphen_values = true)]
    pub args: Option<String>,
    /// PowerShell to run instead of a program, any number of lines
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    pub powershell: Option<String>,
    /// the same, from a file on this computer (it need not be on a mounted folder)
    #[arg(long, value_name = "FILE")]
    pub powershell_file: Option<PathBuf>,
    /// who runs it: logon (the machine's logged-on user; the default), system, or a lab user
    #[arg(long = "as", value_name = "WHO")]
    pub as_: Option<String>,
    /// how long it may run; then it is stopped and wtl exec exits 124 (default 10m)
    #[arg(long, value_name = "TIME")]
    pub timeout: Option<String>,
    /// do not refresh the mounted folders first
    #[arg(long)]
    pub no_refresh: bool,
    /// keep stdout.txt, stderr.txt and result.json in this folder (default: the lab's
    /// runs/exec/<id>, of which the oldest are deleted)
    #[arg(long, value_name = "DIR")]
    pub results: Option<PathBuf>,
    #[arg(hide = true, value_name = "LAB[/MACHINE]")]
    pub target: Option<String>,
    #[arg(hide = true, value_name = "PROGRAM [ARGS]")]
    pub command: Vec<String>,
}

/// `wtl stop`
#[derive(clap::Args, Debug)]
pub struct StopArgs {
    /// the lab
    #[arg(long, value_name = "LAB", conflicts_with = "config")]
    pub lab: Option<String>,
    /// the lab a run file names
    #[arg(long, value_name = "FILE")]
    pub config: Option<PathBuf>,
    /// cut the power instead: the changes are kept, but the lab is not cleanly stopped
    #[arg(long)]
    pub kill: bool,
    #[arg(hide = true, value_name = "LAB")]
    pub target: Option<String>,
}

/// `wtl save`
#[derive(clap::Args, Debug)]
pub struct SaveArgs {
    /// the lab or thin copy
    #[arg(long, value_name = "LAB")]
    pub lab: Option<String>,
    /// delete the thin copies that read from it first (refused if one runs)
    #[arg(long)]
    pub delete_copies: bool,
}

/// `wtl copy-thin`
#[derive(clap::Args, Debug)]
pub struct CopyThinArgs {
    /// the lab to copy (an original or a thin copy; the new one sits on the original)
    #[arg(long, value_name = "LAB")]
    pub lab: Option<String>,
    /// the new lab's name (default: the original's name and 4 random characters)
    #[arg(long, value_name = "NAME")]
    pub name: Option<String>,
    /// a one-line description, shown by wtl list and wtl status
    #[arg(long, value_name = "TEXT")]
    pub note: Option<String>,
    /// delete it after this long without use (default 30d), or never
    #[arg(long, value_name = "TIME", value_parser = ops::check_expires)]
    pub expires: Option<String>,
    /// give a machine a new Windows computer name in the copy, KEY=NAME (repeat it for more);
    /// the copy boots, renames and shuts down, which takes minutes
    #[arg(long, value_name = "KEY=NAME")]
    pub rename_machine: Vec<String>,
}

/// `wtl reset`
#[derive(clap::Args, Debug)]
pub struct ResetArgs {
    /// the lab or thin copy
    #[arg(long, value_name = "LAB")]
    pub lab: Option<String>,
    #[arg(hide = true, value_name = "LAB")]
    pub target: Option<String>,
}

/// `wtl set`
#[derive(clap::Args, Debug)]
pub struct SetArgs {
    /// the lab or thin copy
    #[arg(long, value_name = "LAB")]
    pub lab: Option<String>,
    /// a one-line description ("" removes it)
    #[arg(long, value_name = "TEXT")]
    pub note: Option<String>,
    /// a thin copy: delete it after this long without use, or never
    #[arg(long, value_name = "TIME", value_parser = ops::check_expires)]
    pub expires: Option<String>,
}

/// `wtl test`
#[derive(clap::Args, Debug)]
pub struct TestArgs {
    /// the run file
    #[arg(long, value_name = "FILE")]
    pub config: Option<PathBuf>,
    /// discard the lab's unsaved changes first (without: refuse when it has any)
    #[arg(long, conflicts_with = "throwaway")]
    pub reset: bool,
    /// run in a temporary copy of the lab's saved state, deleted afterwards (also while the
    /// lab runs; its unsaved changes are not used)
    #[arg(long)]
    pub throwaway: bool,
    /// test in this lab instead of the one the run file names
    #[arg(long, value_name = "LAB")]
    pub lab: Option<String>,
    /// how long a step may run unless it sets its own wait (default: the run file's, else 60s)
    #[arg(long, value_name = "TIME", value_parser = dur)]
    pub wait: Option<Duration>,
    /// the limit for the whole test (default: the run file's timeout_min, which is 60 when it sets none)
    #[arg(long, value_name = "TIME", value_parser = dur)]
    pub timeout: Option<Duration>,
    /// open the machines' windows
    #[arg(long)]
    pub show: bool,
}

/// `wtl list`
#[derive(clap::Args, Debug)]
pub struct ListArgs {
    /// print JSON, for scripts
    #[arg(long)]
    pub json: bool,
}

/// `wtl status`
#[derive(clap::Args, Debug)]
pub struct StatusArgs {
    /// the lab
    #[arg(long, value_name = "LAB", conflicts_with = "config")]
    pub lab: Option<String>,
    /// the lab a run file names
    #[arg(long, value_name = "FILE")]
    pub config: Option<PathBuf>,
    /// only this machine
    #[arg(long, value_name = "MACHINE")]
    pub on: Option<String>,
    /// print JSON, for scripts
    #[arg(long)]
    pub json: bool,
    #[arg(hide = true, value_name = "LAB[/MACHINE]|FILE")]
    pub target: Option<String>,
}

/// `wtl rm ENV` (0.8.0)
#[derive(clap::Args, Debug)]
pub struct Rm {
    #[arg(value_name = "ENV")]
    pub name: String,
}

/// `wtl init [--dir DIR]`
#[derive(clap::Args, Debug)]
pub struct Init {
    /// the folder (default: the current one)
    #[arg(long, value_name = "DIR")]
    pub dir: Option<PathBuf>,
    #[arg(hide = true, value_name = "DIR", conflicts_with = "dir")]
    pub positional: Option<PathBuf>,
}

/// `wtl check-iso [--file FILE] [--sha256 HASH]`
#[derive(clap::Args, Debug)]
pub struct CheckIso {
    /// one ISO (default: every ISO in the ISO folder, see wtl home)
    #[arg(long, value_name = "FILE")]
    pub file: Option<PathBuf>,
    /// the SHA-256 the download page lists for --file; the file must match it
    #[arg(long, value_name = "HASH")]
    pub sha256: Option<String>,
    #[arg(hide = true, value_name = "FILE", conflicts_with = "file")]
    pub positional: Option<PathBuf>,
}

/// The 0.8.0 lab commands' target and options (`run`, `up`, `restore`, `prepare`, `down`).
#[derive(clap::Args, Debug)]
pub struct Target {
    #[arg(value_name = "LAB|CONFIG")]
    pub target: String,
    #[arg(long)]
    pub new: bool,
    #[arg(long, value_name = "NAME", requires = "new")]
    pub name: Option<String>,
    #[arg(long, value_name = "TEXT", requires = "new")]
    pub note: Option<String>,
    #[arg(long, value_name = "ITEMS", requires = "new")]
    pub rename: Vec<String>,
    #[arg(long, requires = "new")]
    pub rm: bool,
    #[arg(long, value_name = "LAB", conflicts_with = "new")]
    pub lab: Option<String>,
    #[arg(long)]
    pub show: bool,
    #[arg(long)]
    pub updates: bool,
    #[arg(long, value_name = "S", value_parser = positive_int)]
    pub wait: Option<i64>,
    #[arg(long, value_name = "M", value_parser = positive_int)]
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

/// A usage error found after parsing (a missing --lab, ...): exit 2 (125 for exec).
#[derive(Debug)]
pub struct Usage(pub String);
impl std::fmt::Display for Usage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Usage {}

fn usage<T>(msg: impl Into<String>) -> Result<T> {
    Err(Usage(msg.into()).into())
}

/// One deprecation line: the 0.8.0 form works, this is what to write instead.
fn deprecated(replacement: &str) {
    eprintln!("wtl: deprecated, use: {}", replacement);
}

/// A word for a shell command line, quoted when it needs it.
fn q(s: &str) -> String {
    crate::qemu::shell_quote(s)
}

/// `wtl CMD ...`; returns the exit code.
pub fn main(cmd: &Cmd) -> i32 {
    match run_cli(cmd) {
        Ok(code) => code,
        Err(e) => {
            if let Some(u) = e.downcast_ref::<Usage>() {
                eprintln!("error: {}", u);
                return if matches!(cmd, Cmd::Exec(_)) { labrun::EXIT_ERROR } else { 2 };
            }
            labrun::exit_code(Err(e))
        }
    }
}

fn need_lab(lab: &Option<String>, cmd: &str) -> Result<String> {
    match lab {
        Some(l) => Ok(l.clone()),
        None => usage(format!("wtl {} needs --lab LAB", cmd)),
    }
}

/// `--lab` or `--config` (start, stop, status, exec): the lab, and the run file if given.
fn lab_or_config(lab: &Option<String>, config: &Option<PathBuf>, cmd: &str) -> Result<(Found, Option<(PathBuf, labdef_run::Run)>)> {
    match (lab, config) {
        (Some(l), None) => Ok((ops::resolve_lab(l)?, None)),
        (None, Some(c)) => {
            let (f, p, r) = ops::resolve_config(c, None)?;
            Ok((f, Some((p, r))))
        }
        _ => usage(format!("wtl {} needs --lab LAB or --config FILE", cmd)),
    }
}

mod labdef_run {
    pub use crate::labdef::Run;
}

fn secs(d: Option<Duration>) -> Option<u64> {
    d.map(|d| d.as_secs())
}

/// `--mount L=DIR` items: (letter, absolute folder).
fn parse_mounts(items: &[String]) -> Result<Vec<(String, String)>> {
    let mut out: Vec<(String, String)> = Vec::new();
    for it in items {
        let Some((l, d)) = it.split_once('=') else { return usage(format!("--mount {}: LETTER=FOLDER, e.g. X=./app", it)) };
        let l = l.trim().to_ascii_uppercase();
        if l.len() != 1 || !l.as_bytes()[0].is_ascii_uppercase() {
            return usage(format!("--mount {}: the drive is one letter A-Z", it));
        }
        if l == "C" || l == "D" {
            return usage(format!("--mount {}: {}: is taken (C: the system, D: the lab disc)", it, l));
        }
        if out.iter().any(|(x, _)| *x == l) {
            return usage(format!("--mount: drive {}: is given twice", l));
        }
        let p = util::abspath(Path::new(d.trim()));
        if !p.is_dir() {
            bail!("--mount {}: no folder {}", it, p.display());
        }
        out.push((l, p.to_string_lossy().into_owned()));
    }
    Ok(out)
}

fn run_cli(cmd: &Cmd) -> Result<i32> {
    match cmd {
        Cmd::Doctor => doctor(),
        Cmd::CheckIso(c) => {
            if let Some(p) = &c.positional {
                let sha = c.sha256.as_ref().map(|h| format!(" --sha256 {}", q(h))).unwrap_or_default();
                deprecated(&format!("wtl check-iso --file {}{}", q(&p.to_string_lossy()), sha));
            }
            let file = c.file.clone().or_else(|| c.positional.clone());
            if c.sha256.is_some() && file.is_none() {
                return usage("--sha256 needs --file FILE");
            }
            check_iso(file.as_deref(), c.sha256.as_deref())
        }
        Cmd::Home => {
            print!("{}", Home::resolve()?.describe());
            Ok(0)
        }
        Cmd::Init(i) => {
            if let Some(p) = &i.positional {
                deprecated(&format!("wtl init --dir {}", q(&p.to_string_lossy())));
            }
            let dir = i.dir.clone().or_else(|| i.positional.clone()).unwrap_or_else(|| PathBuf::from("."));
            let p = crate::home::init(&dir)?;
            ok(&format!("wrote {}: wtl run in {} or below keeps its ISOs, images and labs there", p.display(), util::canon(&dir).display()));
            Ok(0)
        }
        Cmd::Build(a) => {
            let f = ops::resolve_lab(&need_lab(&a.lab, "build")?)?;
            ops::build(&f, &RunOpts { show: a.show, updates: a.updates, timeout: secs(a.timeout), ..Default::default() })
        }
        Cmd::Rebuild(a) => {
            if a.timeout.is_some() && a.timeout_min.is_some() {
                return usage("wtl rebuild: give the time limit once, as --timeout (90m)");
            }
            let o = RunOpts {
                show: a.show,
                updates: a.updates,
                timeout: secs(a.timeout).or(a.timeout_min.map(|m| m as u64 * 60)),
                ..Default::default()
            };
            match (&a.lab, &a.target) {
                (Some(_), None) if a.timeout_min.is_some() => {
                    usage("--timeout-min is the 0.8.0 form: --timeout takes a time with its unit (90m)")
                }
                (Some(l), None) => ops::rebuild(&ops::resolve_lab(l)?, &o, a.delete_copies, false),
                (None, Some(t)) => {
                    // 0.8.0 took any target: a lab, a copy, a lab file or a run file
                    let (f, config, _, shown) = legacy_target(t, false)?;
                    if let Some((n, e)) = &f.env {
                        let renames: String = e.renamed.iter().map(|(k, v)| format!(" --rename-machine {}", q(&format!("{}={}", k, v)))).collect();
                        deprecated(&format!("wtl delete --lab {} && wtl copy-thin --lab {} --name {}{}", q(n), q(e.parent()), q(n), renames));
                        bail!(
                            "{} is a thin copy: wtl rebuild works on labs now. A fresh copy: wtl delete --lab {} && wtl copy-thin --lab {} --name {}",
                            n,
                            n,
                            e.parent(),
                            n
                        );
                    }
                    let mut line = format!("wtl rebuild {}", lab_shown(&f, &config, &shown));
                    if a.updates {
                        line += " --updates";
                    }
                    if a.show {
                        line += " --show";
                    }
                    if let Some(s) = o.timeout {
                        line += &format!(" --timeout {}", util::format_duration(Duration::from_secs(s)));
                    }
                    if a.delete_copies {
                        line += " --delete-copies";
                    }
                    deprecated(&line);
                    warn("wtl rebuild now also builds the lab again (0.8.0 only deleted it)");
                    ops::rebuild(&f, &o, a.delete_copies, true)
                }
                (Some(_), Some(_)) => usage("wtl rebuild: give the lab once, as --lab LAB"),
                (None, None) => usage("wtl rebuild needs --lab LAB"),
            }
        }
        Cmd::Delete(a) => {
            let name = need_lab(&a.lab, "delete")?;
            match ops::resolve_lab(&name) {
                Ok(f) => ops::delete(&f, a.delete_copies, false),
                // a copy whose lab file is gone can still be deleted
                // a lab whose lab file is gone (wtl list still shows it) can still be deleted
                Err(e) if util::is_safe_name(&name) => {
                    let home = Home::resolve()?;
                    if home.state_dir.join(&name).join("env.json").is_file() {
                        warn(&format!("{:#}", e));
                    } else if let Some(why) = orphan_original(&home, &name) {
                        warn(&format!("lab {}: {}", name, why));
                    } else {
                        return Err(e);
                    }
                    ops::delete_orphan(&name, a.delete_copies, false)
                }
                Err(e) => Err(e),
            }
        }
        Cmd::Start(a) => {
            let (f, config) = lab_or_config(&a.lab, &a.config, "start")?;
            let mounts = parse_mounts(&a.mount)?;
            ops::start(&f, config, &mounts, &RunOpts { show: a.show, timeout: secs(a.timeout), ..Default::default() })
        }
        Cmd::Stop(a) => {
            let (f, _) = match &a.target {
                Some(t) if a.lab.is_none() && a.config.is_none() => {
                    let (f, config, _, shown) = legacy_target(t, false)?;
                    deprecated(&format!("wtl stop {}{}", shown, if a.kill { " --kill" } else { "" }));
                    (f, config)
                }
                Some(_) => return usage("wtl stop: give the lab once, as --lab LAB"),
                None => lab_or_config(&a.lab, &a.config, "stop")?,
            };
            ops::stop(&f, a.kill)
        }
        Cmd::Save(a) => ops::save(&ops::resolve_lab(&need_lab(&a.lab, "save")?)?, a.delete_copies),
        Cmd::CopyThin(a) => {
            let f = ops::resolve_lab(&need_lab(&a.lab, "copy-thin")?)?;
            for r in a.rename_machine.iter().flat_map(|r| r.split(',')).map(str::trim).filter(|r| !r.is_empty()) {
                if !r.contains('=') {
                    return usage(format!("--rename-machine {}: KEY=NAME, e.g. CL1=CL9", r));
                }
            }
            let req = CopyReq {
                name: a.name.clone(),
                note: a.note.clone().unwrap_or_default(),
                expires: a.expires.clone(),
                renames: a.rename_machine.clone(),
                suffix: None,
            };
            let name = ops::copy_thin(&f, &req)?;
            println!("{}", name);
            Ok(0)
        }
        Cmd::Reset(a) => match (&a.lab, &a.target) {
            (Some(l), None) => ops::reset(&ops::resolve_lab(l)?),
            (None, Some(t)) => usage(format!(
                "wtl reset {} was 0.8.0's name for rebuild. Now: wtl reset --lab {} goes back to the saved state, wtl rebuild --lab {} builds the lab again",
                t,
                q(t),
                q(t)
            )),
            _ => usage("wtl reset needs --lab LAB"),
        },
        Cmd::Set(a) => ops::set(&ops::resolve_lab(&need_lab(&a.lab, "set")?)?, a.note.as_deref(), a.expires.as_deref()),
        Cmd::Test(a) => {
            let Some(config) = &a.config else { return usage("wtl test needs --config FILE (a run file)") };
            let mode = if a.reset {
                TestMode::Reset
            } else if a.throwaway {
                TestMode::Throwaway
            } else {
                TestMode::InPlace
            };
            let o = RunOpts { show: a.show, wait: a.wait.map(|w| w.as_secs() as i64), timeout: secs(a.timeout), ..Default::default() };
            ops::test(config, a.lab.as_deref(), mode, &o)
        }
        Cmd::List(a) => ops::list(a.json),
        Cmd::Ls => {
            deprecated("wtl list");
            ops::list(false)
        }
        Cmd::Status(a) => match &a.target {
            Some(t) if a.lab.is_none() && a.config.is_none() => {
                let (f, config, machine, shown) = legacy_target(t, true)?;
                let on = a.on.clone().or(machine);
                deprecated(&format!("wtl status {}{}{}", shown, on.as_ref().map(|m| format!(" --on {}", m)).unwrap_or_default(), if a.json { " --json" } else { "" }));
                ops::status(&f, config, on.as_deref(), a.json)
            }
            Some(_) => usage("wtl status: give the lab once, as --lab LAB"),
            None => {
                let (f, config) = lab_or_config(&a.lab, &a.config, "status")?;
                ops::status(&f, config, a.on.as_deref(), a.json)
            }
        },
        Cmd::Exec(x) => Ok(exec(x)),
        Cmd::Rm(r) => {
            let home = Home::resolve()?;
            if envs_load(&home, &r.name).is_none() {
                if home.state_dir.join(&r.name).join("0-state.json").is_file() {
                    bail!("{} is a lab, not a copy: wtl rm deleted only copies (wtl delete --lab {} deletes a lab)", r.name, r.name);
                }
                bail!("no copy {} (wtl list shows them)", r.name);
            }
            deprecated(&format!("wtl delete --lab {}", q(&r.name)));
            match ops::resolve_lab(&r.name) {
                Ok(f) => ops::delete(&f, false, true),
                Err(e) => {
                    warn(&format!("{:#}", e));
                    ops::delete_orphan(&r.name, false, true)
                }
            }
        }
        Cmd::Restore(t) => {
            check_legacy("restore", t)?;
            let (f, config, _, shown) = legacy_target(&t.target, false)?;
            deprecated(&format!("wtl reset {}", lab_shown(&f, &config, &shown)));
            ops::reset(&f)
        }
        Cmd::Prepare(t) => {
            check_legacy("prepare", t)?;
            let (f, config, _, shown) = legacy_target(&t.target, false)?;
            deprecated(&format!("wtl build {}{}", lab_shown(&f, &config, &shown), opt_words(t, true, false)));
            ops::build(&f, &legacy_opts(t))
        }
        Cmd::Down(t) => {
            check_legacy("down", t)?;
            let (f, _, _, shown) = legacy_target(&t.target, false)?;
            deprecated(&format!("wtl stop {}", shown));
            ops::stop(&f, false)
        }
        Cmd::Run(t) => legacy_run(t),
        Cmd::Up(t) => legacy_up(t),
    }
}

/// A built original (`<state_dir>/NAME/0-state.json`) that `--lab NAME` cannot find any more:
/// the lab file its 0-state.json names is gone, or now builds a lab of another name. Returns
/// which (naming that lab file). None when a lab file called NAME (or a built-in lab) exists:
/// its errors are the lab file's to fix.
fn orphan_original(home: &Home, name: &str) -> Option<String> {
    let dir = home.state_dir.join(name);
    let zero: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("0-state.json")).ok()?).ok()?;
    if dir.join("env.json").exists() || assets::lab_file_named(home, name).is_some() {
        return None;
    }
    let lf = zero.get("lab_file").and_then(|v| v.as_str()).unwrap_or("");
    if lf.is_empty() {
        // built by 0.8.0, which did not record it: it was labs/NAME.json
        return Some(format!("its lab file {} is gone", home.labs_dir().join(format!("{}.json", name)).display()));
    }
    let p = Path::new(lf);
    if !p.is_file() {
        return Some(format!("its lab file {} is gone", lf));
    }
    match labrun::load_lab(p) {
        Ok(lab) if labrun::state_name(home, p, &lab) != name => {
            Some(format!("its lab file {} builds lab {} now", lf, labrun::state_name(home, p, &lab)))
        }
        _ => None,
    }
}

fn envs_load(home: &Home, name: &str) -> Option<crate::envs::EnvFile> {
    crate::envs::load(home, name).ok().flatten()
}

/// How a 0.8.0 target reads on a command that takes only `--lab` (build, reset, rebuild): a
/// run file target (`--config F`) becomes the lab the file names.
fn lab_shown(f: &Found, config: &Option<(PathBuf, crate::labdef::Run)>, shown: &str) -> String {
    match config {
        Some(_) => format!("--lab {}", q(&lab_word(f))),
        None => shown.to_string(),
    }
}

/// The option combinations 0.8.0 refused on its lab commands (CMD: run, up, restore, prepare,
/// down), with 0.8.0's errors.
fn check_legacy(cmd: &str, t: &Target) -> Result<()> {
    if t.new && cmd != "up" && cmd != "run" {
        bail!("--new works with wtl up and wtl run");
    }
    if t.rm && cmd != "run" {
        bail!("--rm works with wtl run --new (wtl rm ENV deletes an environment)");
    }
    if t.lab.is_some() && cmd != "run" {
        bail!("--lab works with wtl run (the other commands take the lab or environment itself)");
    }
    Ok(())
}

/// The options of a 0.8.0 command, in their old units.
fn legacy_opts(t: &Target) -> RunOpts {
    RunOpts { show: t.show, updates: t.updates, wait: t.wait, timeout: t.timeout_min.map(|m| m as u64 * 60), ..Default::default() }
}

/// The options of a 0.8.0 command as the new command line writes them: `--updates` (with
/// `updates`), `--show`, `--wait 90s` (with `wait`), `--timeout 30m`.
fn opt_words(t: &Target, updates: bool, wait: bool) -> String {
    let mut s = String::new();
    if updates && t.updates {
        s += " --updates";
    }
    if t.show {
        s += " --show";
    }
    if let Some(w) = t.wait.filter(|_| wait) {
        s += &format!(" --wait {}", util::format_duration(Duration::from_secs(w as u64)));
    }
    if let Some(m) = t.timeout_min {
        s += &format!(" --timeout {}", util::format_duration(Duration::from_secs(m as u64 * 60)));
    }
    s
}

/// `wtl build --lab L[ --updates] && ` before a 0.8.0 run/up of an original; nothing for a copy.
fn build_words(f: &Found, t: &Target) -> String {
    if f.env.is_some() {
        return String::new();
    }
    format!("wtl build --lab {}{} && ", q(&lab_word(f)), if t.updates { " --updates" } else { "" })
}

/// The name a 0.8.0 `--new` copy of F gets: `<source>-<--name>`, else `<source>-<4 random>`
/// (picked now, so the deprecation line can name it). Returns it and its suffix.
fn legacy_copy_name(f: &Found, t: &Target) -> Result<(String, String)> {
    let home = Home::resolve()?;
    let base = match &f.env {
        Some((n, _)) => n.clone(),
        None => labrun::state_name(&home, &f.lab_file, &f.lab),
    };
    if let Some(n) = &t.name {
        if !util::is_safe_name(n) {
            bail!("--name {:?} must be A-Z a-z 0-9 . _ -", n);
        }
        return Ok((format!("{}-{}", base, n), n.clone()));
    }
    for _ in 0..50 {
        let s = crate::envs::random_suffix();
        let n = format!("{}-{}", base, s);
        if !home.state_dir.join(&n).exists() && crate::assets::lab_file_named(&home, &n).is_none() {
            return Ok((n, s));
        }
    }
    bail!("no free name for a copy of {}", base)
}

/// What a lab is called on the new command line: `--lab NAME`, or `--lab PATH` for a lab file
/// elsewhere.
fn lab_word(f: &Found) -> String {
    match &f.env {
        Some((n, _)) => n.clone(),
        None => match Home::resolve() {
            Ok(h) => {
                let n = labrun::state_name(&h, &f.lab_file, &f.lab);
                if ops::resolve_lab(&n).is_ok_and(|g| g.lab_file == f.lab_file) {
                    n
                } else {
                    f.lab_file.to_string_lossy().into_owned()
                }
            }
            Err(_) => f.lab_file.to_string_lossy().into_owned(),
        },
    }
}

type LegacyTarget = (Found, Option<(PathBuf, crate::labdef::Run)>, Option<String>, String);

/// A 0.8.0 target: `LAB`, `LAB/MACHINE` (with `machine_ok`), a run file or a lab file.
/// Returns the lab, the run file (when it is one), the machine, and how the new command line
/// names it (`--lab X` or `--config F`).
fn legacy_target(target: &str, machine_ok: bool) -> Result<LegacyTarget> {
    let p = Path::new(target);
    if p.is_file() {
        let c = util::canon(p);
        if ops::is_run_config(&c) {
            let (f, cp, r) = ops::resolve_config(&c, None)?;
            return Ok((f, Some((cp, r)), None, format!("--config {}", q(target))));
        }
        let f = ops::resolve_lab(target)?;
        return Ok((f, None, None, format!("--lab {}", q(target))));
    }
    let (name, machine) = match target.rsplit_once('/') {
        Some((n, m)) if !n.is_empty() && !m.is_empty() && util::is_safe_name(n) => (n, Some(m.to_string())),
        _ => (target, None),
    };
    if machine.is_some() && !machine_ok {
        bail!("{}: LAB/MACHINE works with wtl status; this command acts on the whole lab ({})", target, name);
    }
    let f = ops::resolve_lab(name)?;
    Ok((f, None, machine, format!("--lab {}", q(name))))
}

/// Build the lab (an original) if it is not built: what 0.8.0's run and up did first.
fn build_if_needed(f: &Found, o: &RunOpts) -> Result<()> {
    if f.env.is_some() {
        return Ok(());
    }
    let code = ops::build(f, o)?;
    if code != 0 {
        return Err(anyhow!("building the lab failed (exit {})", code));
    }
    Ok(())
}

/// 0.8.0 `--new [--name N] [--note] [--rename ...]`: a thin copy of F called NAME (never
/// expires).
fn legacy_copy(f: &Found, t: &Target, name: &str, suffix: &str) -> Result<String> {
    let req = CopyReq {
        name: Some(name.to_string()),
        note: t.note.clone().unwrap_or_default(),
        expires: Some("never".into()),
        renames: t.rename.clone(),
        suffix: Some(suffix.to_string()),
    };
    ops::copy_thin(f, &req)
}

/// How the 0.8.0 `--new` options read on the new command line (the copy called NAME).
fn copy_words(f: &Found, t: &Target, name: &str, suffix: &str) -> String {
    let mut s = format!("wtl copy-thin --lab {} --name {}", q(&lab_word(f)), q(name));
    if let Some(n) = &t.note {
        s += &format!(" --note {}", q(n));
    }
    s += " --expires never";
    // the 0.8.0 forms (KEY alone, `all`) resolved to the KEY=NAME pairs they make
    let current: Vec<(String, String)> = f
        .lab
        .machines
        .iter()
        .map(|m| {
            (m.name.clone(), f.env.as_ref().and_then(|(_, e)| e.hostnames.get(&m.name).cloned()).unwrap_or_else(|| m.hostname.clone()))
        })
        .collect();
    let resolved = if t.rename.is_empty() { None } else { crate::envs::plan_renames(name, &current, suffix, &t.rename).ok() };
    match resolved {
        Some(map) => {
            for (k, n) in &map {
                s += &format!(" --rename-machine {}", q(&format!("{}={}", k, n)));
            }
        }
        None => {
            for r in t.rename.iter().flat_map(|r| r.split(',')).map(str::trim).filter(|r| !r.is_empty()) {
                if r.contains('=') {
                    s += &format!(" --rename-machine {}", q(r));
                } else if r.eq_ignore_ascii_case("all") {
                    for (k, _) in &current {
                        s += &format!(" --rename-machine {}=NAME", q(k));
                    }
                } else {
                    s += &format!(" --rename-machine {}=NAME", q(r));
                }
            }
        }
    }
    s
}

/// 0.8.0 `wtl run CONFIG`: build the lab if needed, discard its unsaved changes, run the
/// steps (in a new copy with --new; then delete it with --rm).
fn legacy_run(t: &Target) -> Result<i32> {
    check_legacy("run", t)?;
    if !Path::new(&t.target).is_file() {
        bail!("usage: wtl run CONFIG  (a run .json file, e.g. examples/configs/school-smoke.json; not found: {})", t.target);
    }
    let config = util::canon(Path::new(&t.target));
    let (f, _, _) = ops::resolve_config(&config, t.lab.as_deref())?;
    let o = legacy_opts(t);
    let c = q(&t.target);
    let build = build_words(&f, t);
    let opts = opt_words(t, false, true);
    let lab_flag = t.lab.as_ref().map(|l| format!(" --lab {}", q(l))).unwrap_or_default();
    if !t.new {
        deprecated(&format!("{}wtl test --config {}{} --reset{}", build, c, lab_flag, opts));
        build_if_needed(&f, &o)?;
        return ops::test(&config, t.lab.as_deref(), TestMode::Reset, &o);
    }
    if t.rm && t.rename.is_empty() {
        deprecated(&format!("{}wtl test --config {} --throwaway{}", build, c, opts));
        build_if_needed(&f, &o)?;
        return ops::test(&config, None, TestMode::Throwaway, &o);
    }
    let (new, suffix) = legacy_copy_name(&f, t)?;
    // --rm: the copy goes afterwards (its results moved into its source's runs/ first)
    let delete = if t.rm { format!(" && wtl delete --lab {}", q(&new)) } else { String::new() };
    deprecated(&format!("{}{} && wtl test --config {} --lab {}{}{}", build, copy_words(&f, t, &new, &suffix), c, q(&new), opts, delete));
    if t.rm {
        log(&format!(
            "--rm: after the test (also when a step fails) {}'s results are moved into {}'s runs/test, then {} is deleted",
            new,
            lab_word(&f),
            new
        ));
    }
    build_if_needed(&f, &o)?;
    let made = legacy_copy(&f, t, &new, &suffix)?;
    let code = ops::test(&config, Some(&made), TestMode::InPlace, &o)?;
    if t.rm {
        // the copy's results into its source's runs/, then the copy goes
        let home = Home::resolve()?;
        let from = home.state_dir.join(&made).join("runs").join("test");
        let src_name = match &f.env {
            Some((n, _)) => n.clone(),
            None => labrun::state_name(&home, &f.lab_file, &f.lab),
        };
        let to = home.state_dir.join(&src_name).join("runs").join("test");
        if let Ok(rd) = std::fs::read_dir(&from) {
            let _ = std::fs::create_dir_all(&to);
            for e in rd.flatten() {
                let dst = to.join(format!("{}-{}", e.file_name().to_string_lossy(), made));
                if std::fs::rename(e.path(), &dst).is_ok() {
                    ok(&format!("results kept: {}", dst.display()));
                }
            }
        }
        let g = ops::resolve_lab(&made)?;
        let rm = ops::delete(&g, false, true)?;
        return Ok(if code == 0 { rm } else { code });
    }
    Ok(code)
}

/// 0.8.0 `wtl up`'s time limit (seconds): `--timeout-min`, else the run file's `timeout_min`,
/// else 120 minutes (not `wtl start`'s default).
fn legacy_up_timeout(t: &Target, run: Option<&crate::labdef::Run>) -> u64 {
    match (t.timeout_min, run) {
        (Some(m), _) => m.max(0) as u64 * 60,
        (None, Some(r)) => (r.timeout_min.max(0) as u64).saturating_mul(60),
        (None, None) => 7200,
    }
}

/// `wtl up`'s options: the build's (its own limit, 2 hours or --timeout-min, as for `wtl run`
/// and the printed `wtl build`), the start's (0.8.0's limit, [`legacy_up_timeout`]), and the
/// words of the printed `wtl start` (which says that limit: without --timeout it would get 30
/// minutes).
fn legacy_up_opts(t: &Target, run: Option<&crate::labdef::Run>) -> (RunOpts, RunOpts, String) {
    let ob = legacy_opts(t);
    let mut o = legacy_opts(t);
    o.timeout = Some(legacy_up_timeout(t, run));
    let mut words = opt_words(t, false, false);
    if let Some(s) = o.timeout.filter(|&s| t.timeout_min.is_none() && s > 0) {
        words += &format!(" --timeout {}", util::format_duration(Duration::from_secs(s)));
    }
    (ob, o, words)
}

/// 0.8.0 `wtl up LAB|CONFIG`: build if needed, discard the unsaved changes, start (a new
/// copy with --new).
fn legacy_up(t: &Target) -> Result<i32> {
    check_legacy("up", t)?;
    let (f, config, _, shown) = legacy_target(&t.target, false)?;
    let (ob, o, opts) = legacy_up_opts(t, config.as_ref().map(|(_, r)| r));
    let lw = q(&lab_word(&f));
    let build = build_words(&f, t);
    if !t.new {
        deprecated(&format!("{}wtl reset --lab {} && wtl start {}{}", build, lw, shown, opts));
        build_if_needed(&f, &ob)?;
        let had = {
            let home = Home::resolve()?;
            let n = match &f.env {
                Some((n, _)) => n.clone(),
                None => labrun::state_name(&home, &f.lab_file, &f.lab),
            };
            std::fs::read_dir(home.state_dir.join(&n))
                .map(|rd| {
                    rd.flatten().any(|e| {
                        let s = e.file_name().to_string_lossy().into_owned();
                        s.ends_with(".qcow2") && !s.ends_with("-0.qcow2")
                    })
                })
                .unwrap_or(false)
        };
        if had {
            warn("discarding the lab's unsaved changes (wtl up always started from the saved state)");
        }
        ops::reset(&f)?;
        return ops::start(&f, config, &[], &o);
    }
    let (new, suffix) = legacy_copy_name(&f, t)?;
    // a run file's mounts go on the copy (wtl start --config starts the lab the file names)
    let mount_words: String = config
        .as_ref()
        .map(|(_, r)| r.mounts.iter().map(|(l, d)| format!(" --mount {}", q(&format!("{}={}", l, d)))).collect())
        .unwrap_or_default();
    deprecated(&format!("{}{} && wtl start --lab {}{}{}", build, copy_words(&f, t, &new, &suffix), q(&new), mount_words, opts));
    build_if_needed(&f, &ob)?;
    let made = legacy_copy(&f, t, &new, &suffix)?;
    let g = ops::resolve_lab(&made)?;
    // a run file's mounts, against the copy
    let config = match &config {
        Some((p, _)) => {
            let (_, cp, r) = ops::resolve_config(p, Some(&made))?;
            Some((cp, r))
        }
        None => None,
    };
    let mounts: Vec<(String, String)> = config.as_ref().map(|(_, r)| r.mounts.clone()).unwrap_or_default();
    let code = ops::start(&g, None, &mounts, &o)?;
    println!("{}", made);
    Ok(code)
}

/// The script `wtl exec` was given, and what the log calls it: a file's name, else its first line.
fn exec_script(x: &ExecArgs) -> Result<Option<(String, String)>> {
    let (name, text) = match (&x.powershell, &x.powershell_file) {
        (None, None) => return Ok(None),
        (Some(_), Some(_)) => return usage("wtl exec: either --powershell or --powershell-file, not both"),
        (Some(text), None) => (labrun::script_name(text), text.clone()),
        (None, Some(file)) => {
            let text = std::fs::read_to_string(file).with_context(|| format!("--powershell-file {}", file.display()))?;
            (file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), text)
        }
    };
    if text.trim_start_matches('\u{feff}').trim().is_empty() {
        return usage("wtl exec: the script is empty");
    }
    Ok(Some((name, text)))
}

/// `wtl exec`: the new form (`--lab --run --args`) or 0.8.0's (`LAB[/MACHINE] -- PROGRAM
/// ARGS...`).
fn exec(x: &ExecArgs) -> i32 {
    let r = (|| -> Result<i32> {
        let legacy = x.target.is_some();
        let timeout = match &x.timeout {
            None => 600,
            Some(v) if legacy && !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) => match v.parse::<i64>() {
                Ok(n) if n > 0 => n,
                _ => return usage(format!("--timeout {}: must be more than 0", v)),
            },
            Some(v) => match util::parse_duration(v) {
                Ok(d) => d.as_secs() as i64,
                Err(e) => return usage(format!("--timeout {}", e)),
            },
        };
        let script = exec_script(x)?;
        let (f, config, on, program, args) = if legacy {
            if x.lab.is_some() || x.config.is_some() || x.run.is_some() || x.args.is_some() || script.is_some() {
                return usage("wtl exec: either --lab/--config with --run and --args, or the 0.8.0 form LAB -- PROGRAM ARGS");
            }
            let target = x.target.clone().unwrap_or_default();
            let Some((prog, rest)) = x.command.split_first() else {
                return usage("wtl exec needs --run PROGRAM");
            };
            let (f, config, machine, shown) = legacy_target(&target, true)?;
            let on = x.on.clone().or(machine);
            let args: Vec<String> = rest.iter().map(|a| labrun::win_quote(a)).collect();
            let args = args.join(" ");
            let mut line = format!("wtl exec {}", shown);
            if let Some(m) = &on {
                line += &format!(" --on {}", m);
            }
            if let Some(a) = &x.as_ {
                line += &format!(" --as {}", q(a));
            }
            if x.timeout.is_some() {
                line += &format!(" --timeout {}", util::format_duration(Duration::from_secs(timeout as u64)));
            }
            if x.no_refresh {
                line += " --no-refresh";
            }
            line += &format!(" --run {}", q(prog));
            if !args.is_empty() {
                line += &format!(" --args {}", q(&args));
            }
            deprecated(&line);
            (f, config, on, prog.clone(), args)
        } else {
            if !x.command.is_empty() {
                return usage(format!("unexpected {:?}: the program goes in --run, its arguments in --args", x.command.join(" ")));
            }
            let prog = match (&x.run, &script) {
                (Some(prog), None) => prog.clone(),
                (None, Some((name, _))) => name.clone(),
                (Some(_), Some(_)) => return usage("wtl exec: either --run or a script, not both"),
                (None, None) => return usage("wtl exec needs --run PROGRAM, --powershell TEXT or --powershell-file FILE"),
            };
            if script.is_some() && x.args.is_some() {
                return usage("wtl exec: --args goes with --run; a script takes none");
            }
            let (f, config) = lab_or_config(&x.lab, &x.config, "exec")?;
            (f, config, x.on.clone(), prog, x.args.clone().unwrap_or_default())
        };
        let results = match &x.results {
            Some(d) => Some(std::path::absolute(d).with_context(|| format!("--results {}", d.display()))?),
            None => None,
        };
        let script = script.map(|(_, text)| text);
        let req = ExecReq { as_: x.as_.clone(), program, args, script, timeout, refresh: !x.no_refresh, results };
        Ok(ops::exec(&f, config, on.as_deref(), &req))
    })();
    match r {
        Ok(c) => c,
        Err(e) => {
            if let Some(u) = e.downcast_ref::<Usage>() {
                eprintln!("error: {}", u);
            } else {
                err(&format!("{:#}", e));
            }
            labrun::EXIT_ERROR
        }
    }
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
            "{} {} GiB free for {} (an install needs 20-30 GiB, a built lab a few more)",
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
        let image = ["", "-client", "-dc"].iter().any(|r| env.images_dir.join(format!("{}{}.qcow2", os.key, r)).is_file());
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
fn check_iso(file: Option<&Path>, sha256: Option<&str>) -> Result<i32> {
    let home = Home::resolve()?;
    let vars = crate::qemu::seed_vars(&home);
    let env = crate::qemu::Env::from_vars(&home, &vars)?;
    let files: Vec<PathBuf> = match file {
        Some(f) => vec![f.to_path_buf()],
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
        if let Some(want) = sha256 {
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
    /// the Windows computer name of the build (the lab renames each machine later)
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
        cmd.args(["--os", &b.os, "--name", &b.image, "--computer-name", &b.computer]);
        if updates {
            cmd.arg("--updates");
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
                eprintln!("[{}] {}", tag, String::from_utf8_lossy(&line));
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

/// `wtl build-image --os OS [--name NAME] [--computer-name CN] [--updates] [--show] [--iso PATH]
/// [--timeout 12h] [--replace [--delete-labs]]`
#[derive(clap::Args, Debug)]
#[command(about = "install Windows into a base image (images/NAME.qcow2), unattended")]
pub struct BuildCli {
    /// the OS key (wtl doctor lists them)
    #[arg(long, value_name = "OS")]
    pub os: Option<String>,
    /// image file images/NAME.qcow2 (default: the OS key)
    #[arg(long)]
    pub name: Option<String>,
    /// the Windows computer name (default `WTL-<os>`, max 15 chars)
    #[arg(long, value_name = "CN")]
    pub computer_name: Option<String>,
    /// run Windows Update during the install (hours; default: no updates)
    #[arg(long)]
    pub updates: bool,
    /// open the VM window (default: headless, VNC address printed)
    #[arg(long)]
    pub show: bool,
    /// use this ISO (or .vhd)
    #[arg(long, value_name = "PATH")]
    pub iso: Option<PathBuf>,
    /// give up after this long (default 12h)
    #[arg(long, value_name = "DURATION", value_parser = dur)]
    pub timeout: Option<Duration>,
    /// install again over an image that exists (refused while labs are built on it)
    #[arg(long)]
    pub replace: bool,
    /// with --replace: delete the labs built on the old image (and their copies)
    #[arg(long, requires = "replace")]
    pub delete_labs: bool,
    /// legacy: the OS key as a positional (updates on)
    #[arg(hide = true, value_name = "OS")]
    pub os_pos: Option<String>,
    /// legacy: skip Windows Update
    #[arg(long, hide = true)]
    pub no_updates: bool,
    /// legacy: give up after H hours
    #[arg(long, hide = true, value_name = "H")]
    pub timeout_h: Option<f64>,
}

/// `wtl build-image ...`; returns the exit code.
pub fn build_main(a: &BuildCli) -> i32 {
    let r = (|| -> Result<()> {
        let (os_key, updates) = match (&a.os, &a.os_pos) {
            (Some(_), Some(_)) => return Err(Usage("build-image: give the OS once, with --os".into()).into()),
            (None, None) => return Err(Usage("build-image: name the OS with --os OS (wtl doctor lists them)".into()).into()),
            (Some(o), None) => (o.clone(), a.updates && !a.no_updates),
            (None, Some(o)) => {
                let updates = !a.no_updates;
                let mut words = vec!["wtl build-image --os".to_string(), q(o)];
                if let Some(n) = &a.name {
                    words.extend(["--name".into(), q(n)]);
                }
                if let Some(c) = &a.computer_name {
                    words.extend(["--computer-name".into(), q(c)]);
                }
                if updates {
                    words.push("--updates".into());
                }
                if a.show {
                    words.push("--show".into());
                }
                if let Some(i) = &a.iso {
                    words.extend(["--iso".into(), q(&i.to_string_lossy())]);
                }
                match (a.timeout, a.timeout_h) {
                    (Some(d), _) => words.extend(["--timeout".into(), util::format_duration(d)]),
                    (None, Some(h)) => words.extend(["--timeout".into(), format!("{}m", (h * 60.0).round() as u64)]),
                    (None, None) => {}
                }
                if a.replace {
                    words.push("--replace".into());
                }
                if a.delete_labs {
                    words.push("--delete-labs".into());
                }
                deprecated(&words.join(" "));
                (o.clone(), updates)
            }
        };
        if a.os.is_some() && (a.no_updates || a.timeout_h.is_some()) {
            return Err(Usage("build-image: --no-updates and --timeout-h are the old form; updates are off unless --updates, and --timeout takes a duration (12h)".into()).into());
        }
        let timeout_h = match (a.timeout, a.timeout_h) {
            (Some(d), _) => d.as_secs_f64() / 3600.0,
            (None, Some(h)) => h,
            (None, None) => 12.0,
        };
        let home = Home::resolve()?;
        let table = assets::oslist(&home)?;
        let os = crate::oslist::lookup(&table, &os_key).ok_or_else(|| {
            let keys: Vec<String> = crate::oslist::parse_table(&table).into_iter().map(|o| o.key).collect();
            anyhow::anyhow!("unknown OS '{}' (known: {})", os_key, keys.join(" "))
        })?;
        let image = a.name.clone().unwrap_or_else(|| os.key.clone());
        if !util::is_safe_name(&image) {
            bail!("--name: letters, digits, . _ - only");
        }
        let computer = a.computer_name.clone().unwrap_or_else(|| format!("WTL-{}", os.key));
        if computer.is_empty() || computer.len() > 15 || !computer.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            bail!("--computer-name: 1-15 letters, digits, -");
        }
        // --replace: the labs built on the old image read from it, so they go too (or the
        // replace is refused)
        let fin = home.images_dir.join(format!("{}.qcow2", image));
        let users = if a.replace && fin.is_file() { ops::image_users(&home, &fin) } else { Vec::new() };
        if !users.is_empty() && !a.delete_labs {
            bail!(
                "labs are built on {}: {}; replacing it would break them. Add --delete-labs to delete them (and their copies) once the new image is installed",
                fin.display(),
                users.join(" ")
            );
        }
        // --delete-labs refuses while one of them runs: before the install (hours), and again
        // when it is done (delete_labs)
        let running = ops::running_labs(&home, &users);
        if !running.is_empty() {
            let one = running.len() == 1;
            bail!(
                "--delete-labs: {} built on {} {} running ({}); stop {} first",
                if one { "a lab" } else { "labs" },
                fin.display(),
                if one { "is" } else { "are" },
                running.join(" "),
                if one { "it" } else { "them" }
            );
        }
        // just before the swap, under the image's exclusive lock (which `wtl build` holds
        // shared while it makes disks on the image): the labs on the old image now. One that
        // came during the install is not in the list confirmed above: refused (the new install
        // is kept)
        let before_swap = || -> Result<()> {
            if !fin.is_file() {
                return Ok(());
            }
            let now = ops::image_users(&home, &fin);
            let new: Vec<&str> = now.iter().filter(|n| !users.contains(n)).map(String::as_str).collect();
            if !new.is_empty() {
                bail!(
                    "{} built on {} while the new one was installed: {}; replacing it would break {}",
                    if new.len() == 1 { "a lab was" } else { "labs were" },
                    fin.display(),
                    new.join(" "),
                    if new.len() == 1 { "it" } else { "them" }
                );
            }
            ops::wait_point("image:rescanned");
            ops::delete_labs(&home, &fin, &now)
        };
        let mut again = vec!["wtl build-image --os".to_string(), q(&os.key)];
        if let Some(n) = &a.name {
            again.extend(["--name".into(), q(n)]);
        }
        if let Some(c) = &a.computer_name {
            again.extend(["--computer-name".into(), q(c)]);
        }
        if updates {
            again.push("--updates".into());
        }
        if fin.is_file() {
            again.push("--replace".into());
        }
        if a.delete_labs {
            again.push("--delete-labs".into());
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
                updates,
                show: a.show,
                iso: a.iso.clone(),
                timeout_h,
                replace: a.replace,
                before_swap: &before_swap,
                again: again.join(" "),
            },
            qmp_tcp,
        )
    })();
    match r {
        Ok(()) => 0,
        Err(e) => match e.downcast_ref::<crate::build::BuildError>() {
            Some(b) => b.0,
            None if e.downcast_ref::<Usage>().is_some() => {
                eprintln!("wtl: {}", e);
                2
            }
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

    #[test]
    fn legacy_up_keeps_its_time_limit() {
        #[derive(clap::Parser)]
        struct P {
            #[command(flatten)]
            t: Target,
        }
        let t = |args: &[&str]| <P as clap::Parser>::parse_from(std::iter::once("up").chain(args.iter().copied())).t;
        let run = |m: i64| crate::labdef::Run {
            lab: "x".into(),
            name: "x".into(),
            wait: 60,
            timeout_min: m,
            mounts: vec![],
            steps: vec![],
            vars: vec![],
        };
        // 0.8.0 up: 120 minutes, not start's 30
        assert_eq!(legacy_up_timeout(&t(&["lab"]), None), 7200);
        assert_eq!(legacy_up_timeout(&t(&["lab", "--timeout-min", "15"]), None), 900);
        // up CONFIG: the run file's timeout_min, unless --timeout-min
        assert_eq!(legacy_up_timeout(&t(&["c.json"]), Some(&run(45))), 2700);
        assert_eq!(legacy_up_timeout(&t(&["c.json", "--timeout-min", "15"]), Some(&run(45))), 900);
        // the build keeps its own limit (as for wtl run); the printed wtl start says the start's
        let (b, s, w) = legacy_up_opts(&t(&["c.json"]), Some(&run(45)));
        assert_eq!((b.timeout, s.timeout, w.as_str()), (None, Some(2700), " --timeout 45m"));
        let (b, s, w) = legacy_up_opts(&t(&["lab"]), None);
        assert_eq!((b.timeout, s.timeout, w.as_str()), (None, Some(7200), " --timeout 2h"));
        let (b, s, w) = legacy_up_opts(&t(&["lab", "--timeout-min", "15"]), None);
        assert_eq!((b.timeout, s.timeout, w.as_str()), (Some(900), Some(900), " --timeout 15m"));
    }
}
