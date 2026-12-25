//! `wtl schema [--dir DIR]` - write the JSON Schema of the lab and run files, generated from the
//! typed structs in [`crate::labdef`], to `DIR` (default `schema/` in the home).
//!
//! The schemas let an editor validate and autocomplete `labs/*.json` and run `*.json`.

use crate::labdef;
use anyhow::{Context, Result};
use std::path::PathBuf;

/// `wtl schema [--dir DIR]`
#[derive(clap::Args, Debug)]
#[command(about = "write the JSON Schema for the lab and run files (schema/lab.schema.json, run.schema.json)")]
pub struct Cli {
    /// where to write the schema files (default: schema/ in the home, see `wtl home`)
    #[arg(long, value_name = "DIR")]
    pub dir: Option<PathBuf>,
    /// legacy: DIR as a positional
    #[arg(hide = true, value_name = "DIR")]
    pub dir_pos: Option<PathBuf>,
}

pub fn cli(a: &Cli) -> Result<()> {
    let dir = match (&a.dir, &a.dir_pos) {
        (Some(_), Some(_)) => return Err(crate::lab::Usage("schema: give the folder once, with --dir".into()).into()),
        (Some(d), None) => d.clone(),
        (None, Some(d)) => {
            eprintln!("wtl: deprecated, use: wtl schema --dir {}", crate::qemu::shell_quote(&d.to_string_lossy()));
            d.clone()
        }
        (None, None) => crate::home::Home::resolve()?.dir.join("schema"),
    };
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let (lab, run) = labdef::schemas();
    for (name, body) in [("lab.schema.json", &lab), ("run.schema.json", &run)] {
        let p = dir.join(name);
        std::fs::write(&p, format!("{}\n", body)).with_context(|| format!("cannot write {}", p.display()))?;
        eprintln!("wrote {}", p.display());
    }
    Ok(())
}
