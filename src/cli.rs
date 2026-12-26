//! The `wtl` command line, shared by this crate's `wtl` binary and the `wtl` crate (which is
//! only this, so `cargo install wtl` and `cargo install win-test-lab` give the same program).
//!
//! ```text
//! wtl build|rebuild|delete|start|stop|reset|save --lab NAME     a lab's saved state and its machines
//! wtl copy-thin --lab NAME --name NEW    a copy that shares the original's saved disks
//! wtl test --config FILE      run a run file's steps on its lab (reset first, or --throwaway)
//! wtl exec --lab NAME --on MACHINE --run P [--args A]   one command on a running machine
//! wtl set --lab NAME ...      a copy's note and expiry
//! wtl list | status           the labs; one lab's machines
//! wtl doctor | check-iso | home | init
//! wtl build-image --os OS ... install Windows into a base image (what `build` does for a
//!                             missing one)
//! wtl schema [--dir DIR]      write the JSON Schema of the lab and run files
//! wtl mcp [--ip IP] [--port PORT] [--allow NET] | --stdio   serve the lab commands to AI
//!                             agents over MCP (HTTP on 127.0.0.1:8737 by default)
//! wtl tool mkiso|qmp|serialwait|outputs|lan-hub ...   the building blocks, for debugging
//! ```
//!
//! The 0.8 forms (`run`, `up`, `restore`, `prepare`, `down`, `rm`, `ls`, positional
//! arguments) still work and print the new form on stderr.

use crate::{lab, lanhub, mcp, mkiso, outputs, qmp, schema, serialwait};
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(name = "wtl", version, about = "win-test-lab: test Windows software on real Windows in QEMU", after_help = lab::AFTER_HELP)]
struct Cli {
    /// use DIR as the home (where the ISOs, base images and labs are); same as WTL_HOME
    #[arg(long, global = true, value_name = "DIR")]
    home: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Top,
}

#[derive(Subcommand, Debug)]
enum Top {
    #[command(flatten)]
    Lab(lab::Cmd),
    BuildImage(lab::BuildCli),
    Schema(schema::Cli),
    Mcp(mcp::Cli),
    /// the building blocks `wtl` is made of, for debugging
    #[command(subcommand)]
    Tool(Tool),
}

#[derive(Subcommand, Debug)]
enum Tool {
    Mkiso(mkiso::Cli),
    Qmp(qmp::Cli),
    Serialwait(serialwait::Cli),
    Outputs(outputs::Cli),
    LanHub(lanhub::Cli),
}

/// Print a clap error / help and exit: help and --version exit 0; a usage error exits 2
/// (64 for `wtl tool ...`, whose exit codes 1-4 mean other things; 125 for `wtl exec`, whose
/// 1-124 are the program's own).
fn usage_exit(e: clap::Error) -> ! {
    let _ = e.print();
    std::process::exit(if !e.use_stderr() {
        0
    } else {
        match subcommand(std::env::args().skip(1)).as_deref() {
            Some("tool") => 64,
            Some("exec") => 125,
            _ => 2,
        }
    })
}

/// The subcommand word of a command line: the first word that is not an option, skipping
/// the value of `--home`.
fn subcommand(mut args: impl Iterator<Item = String>) -> Option<String> {
    while let Some(a) = args.next() {
        if a == "--home" {
            args.next();
        } else if !a.starts_with('-') {
            return Some(a);
        }
    }
    None
}

/// Run a tool that reports problems as an error: print it (prefixed with NAME unless the
/// message already starts with it), exit 1.
fn report(name: &str, r: anyhow::Result<()>) -> i32 {
    match r {
        Ok(()) => 0,
        Err(e) => {
            let msg = format!("{:#}", e);
            if msg.starts_with(&format!("{}: ", name)) {
                eprintln!("{}", msg);
            } else {
                eprintln!("{}: {}", name, msg);
            }
            1
        }
    }
}

/// Parse the process's arguments, run the command, exit with its code.
pub fn main() -> ! {
    let cli = Cli::try_parse().unwrap_or_else(|e| usage_exit(e));
    if let Some(h) = &cli.home {
        // set before anything resolves the home; child `wtl build-image` runs inherit it
        std::env::set_var("WTL_HOME", crate::util::abspath(h));
    }
    let code = match &cli.cmd {
        Top::Lab(c) => lab::main(c),
        Top::BuildImage(a) => lab::build_main(a),
        Top::Schema(a) => match schema::cli(a) {
            Err(e) if e.downcast_ref::<lab::Usage>().is_some() => {
                eprintln!("wtl: {}", e);
                2
            }
            r => report("schema", r),
        },
        Top::Mcp(a) => mcp::main(a),
        Top::Tool(Tool::Mkiso(a)) => report("mkiso", mkiso::cli(a)),
        Top::Tool(Tool::Qmp(a)) => qmp::cli(a),
        Top::Tool(Tool::Serialwait(a)) => serialwait::cli(a),
        Top::Tool(Tool::Outputs(a)) => report("outputs", outputs::cli(a)),
        Top::Tool(Tool::LanHub(a)) => report("lan-hub", lanhub::cli(a)),
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    #[test]
    fn subcommand_word() {
        let w = |a: &[&str]| super::subcommand(a.iter().map(|s| s.to_string()));
        assert_eq!(w(&["exec", "--lab", "x"]).as_deref(), Some("exec"));
        assert_eq!(w(&["--home", "exec", "tool"]).as_deref(), Some("tool"));
        assert_eq!(w(&["-q"]), None);
    }
}
