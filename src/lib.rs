//! win-test-lab: test Windows software on real Windows machines in QEMU. The `wtl` program
//! and the pieces it is built from.
//!
//! * [`cli`]: the `wtl` command line ([`cli::main`]).
//! * [`lab`]: the lab commands (run, up, restore, status, ...) and installing the Windows base
//!   images.
//! * [`home`]: where the data lives (ISOs, base images, 0 states) and the config files.
//! * [`assets`]: the guest scripts, the OS table and the example labs built into the program.
//! * [`labdef`]: the typed JSON lab and run formats, their validation and JSON Schema.
//! * [`runconf`]: reading a run file: `extends`, `vars` and `${WTL_NAME}`.
//! * [`envs`]: environments, copies of a lab spawned from its 0 state (`wtl up LAB --new`).
//! * [`labrun`]: the runner: builds a lab's 0 state, boots its machines on a private
//!   LAN, runs a config's steps on each machine and collects the results.
//! * [`build`]: an unattended Windows install into a base image.
//! * [`mcp`]: `wtl mcp`, the lab commands as an MCP server for AI agents (HTTP or stdio).
//! * [`jobrec`]: the job records (`<runs>/jobs/<id>/job.json`) of the commands that change
//!   something and of every command `wtl mcp` runs.
//! * The building blocks: [`qemu`] (settings + command line), [`qmp`] (the QEMU monitor),
//!   [`lanhub`] (the lab LAN where QEMU has no multicast: Windows),
//!   [`serialwait`] / [`outputs`] (the guest's serial event protocol), [`mkiso`] (the
//!   control and mount discs), [`winiso`] (reading Windows ISOs), [`oslist`] (the OS table),
//!   [`sys`] (processes, Ctrl-C), [`schema`], [`sha256`], [`logx`], [`pyjson`], [`util`].

pub mod assets;
pub mod build;
pub mod cli;
pub mod envs;
pub mod home;
pub mod jobrec;
pub mod lab;
pub mod labdef;
pub mod labrun;
pub mod lanhub;
pub mod layers;
pub mod lock;
pub mod logx;
pub mod mcp;
pub mod mkiso;
pub mod oslist;
pub mod outputs;
pub mod pyjson;
pub mod qemu;
pub mod qmp;
pub mod runconf;
pub mod schema;
pub mod serialwait;
pub mod sha256;
pub mod sys;
pub mod util;
pub mod vhd;
pub mod winiso;
