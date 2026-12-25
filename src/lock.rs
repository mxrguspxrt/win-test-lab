//! Locks on a lab, held as long as one `wtl` command runs: OS file locks on
//! `<state_dir>/+wtl/locks/<name>.saved` (the lab's saved state: its `-0` disks and saved UEFI
//! variables) and `<name>.live` (what runs: the overlays, current variables, mounts and QEMU).
//!
//! A lock is never waited for: a command that cannot have it fails at once and names the
//! `wtl` that holds it. The OS drops the lock when the process ends, so a killed `wtl` never
//! leaves one behind. Whether a lab runs is decided by its QEMU processes, never by a lock.
//!
//! A base image has two locks too. `+wtl/locks/image-<name>.lock`: `wtl build` holds it shared
//! while it makes a lab's disks on the image, `wtl build-image` exclusive while it swaps a new
//! image in. `+wtl/locks/image-<name>.build`: `wtl build-image` holds it exclusive for its whole
//! run (the install and the swap), so a second one of the same image refuses at once and never
//! touches the first one's staged files.

use anyhow::{bail, Context, Result};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};

/// Which part of a lab a lock is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Saved,
    Live,
}

/// Shared (readers) or exclusive (one writer).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Shared,
    Exclusive,
}

/// A held lock; dropping it releases it.
#[derive(Debug)]
pub struct Lock {
    file: File,
    mode: Mode,
    pub path: PathBuf,
}

impl Drop for Lock {
    fn drop(&mut self) {
        if self.mode == Mode::Exclusive {
            let _ = self.file.set_len(0);
        }
        let _ = self.file.unlock();
    }
}

/// `<state_dir>/+wtl`: wtl's own files next to the labs' state folders (a name no lab can
/// have).
pub fn wtl_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("+wtl")
}

fn lock_path(state_dir: &Path, name: &str, part: Part) -> PathBuf {
    let ext = match part {
        Part::Saved => "saved",
        Part::Live => "live",
    };
    wtl_dir(state_dir).join("locks").join(format!("{}.{}", name, ext))
}

/// What this process is, as another one sees it: `wtl save (pid 123)`.
pub fn holder_text(cmd: &str) -> String {
    format!("wtl {} (pid {})", cmd, std::process::id())
}

/// Lock `part` of lab `name` in `mode`, or fail at once naming who holds it. `cmd` is the
/// command name another `wtl` shows ("save").
pub fn try_lock(state_dir: &Path, name: &str, part: Part, mode: Mode, cmd: &str) -> Result<Lock> {
    let what = match part {
        Part::Saved => "using its saved state",
        Part::Live => "using it",
    };
    lock_file(lock_path(state_dir, name, part), &format!("lab {}", name), what, mode, cmd)
}

/// Lock base image `image` (`images/<image>.qcow2`) in `mode`, or fail at once naming who
/// holds it.
pub fn try_lock_image(state_dir: &Path, image: &str, mode: Mode, cmd: &str) -> Result<Lock> {
    let path = wtl_dir(state_dir).join("locks").join(format!("image-{}.lock", image));
    lock_file(path, &format!("base image {}", image), "using it", mode, cmd)
}

/// The lock `wtl build-image` holds (exclusive) on base image `image` for its whole run: one
/// install of an image at a time, so no run deletes or installs into another one's staged set.
pub fn try_lock_image_build(state_dir: &Path, image: &str, cmd: &str) -> Result<Lock> {
    let path = wtl_dir(state_dir).join("locks").join(format!("image-{}.build", image));
    lock_file(path, &format!("base image {}", image), "installing a new one", Mode::Exclusive, cmd)
}

fn lock_file(path: PathBuf, whose: &str, doing: &str, mode: Mode, cmd: &str) -> Result<Lock> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).with_context(|| format!("creating {}", d.display()))?;
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    let got = match mode {
        Mode::Shared => file.try_lock_shared(),
        Mode::Exclusive => file.try_lock(),
    };
    match got {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            let mut who = String::new();
            let _ = file.read_to_string(&mut who);
            let who = who.trim();
            if who.is_empty() {
                bail!("{} is in use: another wtl is {} now; try again when it is done", whose, doing);
            }
            bail!("{} is in use: {} is {} now; try again when it is done", whose, who, doing);
        }
        Err(TryLockError::Error(e)) => return Err(e).with_context(|| format!("locking {}", path.display())),
    }
    if mode == Mode::Exclusive {
        let _ = file.set_len(0);
        let _ = file.rewind();
        let _ = file.write_all(holder_text(cmd).as_bytes());
        let _ = file.flush();
    }
    Ok(Lock { file, mode, path })
}

/// Whether some process holds any lock on lab `name` (expiry never deletes such a lab).
pub fn in_use(state_dir: &Path, name: &str) -> bool {
    [Part::Saved, Part::Live].iter().any(|&p| {
        let path = lock_path(state_dir, name, p);
        let Ok(f) = OpenOptions::new().read(true).write(true).open(&path) else { return false };
        match f.try_lock() {
            Ok(()) => {
                let _ = f.unlock();
                false
            }
            Err(_) => true,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locks_conflict_and_name_the_holder() {
        let d = std::env::temp_dir().join(format!("wtl-lock-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let a = try_lock(&d, "office", Part::Saved, Mode::Shared, "start").unwrap();
        let b = try_lock(&d, "office", Part::Saved, Mode::Shared, "test").unwrap();
        // a file lock is per open file, so this process conflicts with itself as another would
        let e = try_lock(&d, "office", Part::Saved, Mode::Exclusive, "save").unwrap_err().to_string();
        assert!(e.contains("lab office is in use"), "{}", e);
        assert!(in_use(&d, "office"));
        drop((a, b));
        let x = try_lock(&d, "office", Part::Saved, Mode::Exclusive, "save").unwrap();
        let e = try_lock(&d, "office", Part::Saved, Mode::Shared, "start").unwrap_err().to_string();
        assert!(e.contains(&format!("wtl save (pid {})", std::process::id())), "{}", e);
        // the other part is free
        let _l = try_lock(&d, "office", Part::Live, Mode::Exclusive, "start").unwrap();
        drop(x);
        assert_eq!(lock_path(&d, "office", Part::Saved).metadata().unwrap().len(), 0);
        // an image's lock is apart from the labs'
        let i = try_lock_image(&d, "2019", Mode::Shared, "build").unwrap();
        let e = try_lock_image(&d, "2019", Mode::Exclusive, "build-image").unwrap_err().to_string();
        assert!(e.contains("base image 2019 is in use: another wtl is using it now"), "{}", e);
        drop(i);
        let _x = try_lock_image(&d, "2019", Mode::Exclusive, "build-image").unwrap();
        // the build-image lock is apart from the image's own
        let b = try_lock_image_build(&d, "2019", "build-image").unwrap();
        let e = try_lock_image_build(&d, "2019", "build-image").unwrap_err().to_string();
        assert!(
            e.contains(&format!("base image 2019 is in use: wtl build-image (pid {}) is installing a new one now", std::process::id())),
            "{}",
            e
        );
        drop(b);
        let _b = try_lock_image_build(&d, "2019", "build-image").unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}
