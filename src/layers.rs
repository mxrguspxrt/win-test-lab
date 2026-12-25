//! Disk layers: qcow2 backing chains, which lab depends on which file, and making one disk
//! out of a chain's upper layers (`wtl save`, `wtl copy-thin`).
//!
//! A machine's disk is a chain of qcow2 files, each backed by the next: its unsaved changes
//! (`<vm>.qcow2`), its saved state (`<vm>-0.qcow2`), for a thin copy its original's saved
//! state, and at the bottom the Windows base image (`images/<os>.qcow2`). The backing file of a
//! qcow2 image is read from its header here, never by asking QEMU (a running lab's disks are
//! locked) and never worked out from file names. See the design in SPEC.md, "Saved state".

use anyhow::{anyhow, bail, Context, Result};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The qcow2 magic, `QFI\xfb`.
const MAGIC: [u8; 4] = [b'Q', b'F', b'I', 0xfb];

/// The longest backing file name QEMU writes (and we read).
const MAX_BACKING: u32 = 4096;

/// The backing file named in a qcow2 image's header, made absolute (a relative name is
/// relative to the image's folder). None: no backing file, or not a qcow2 image (a raw disk,
/// a base image that is the bottom of its chain).
pub fn backing_of(disk: &Path) -> Result<Option<PathBuf>> {
    let mut f = std::fs::File::open(disk).with_context(|| format!("cannot open {}", disk.display()))?;
    let mut h = [0u8; 20];
    if f.read_exact(&mut h).is_err() || h[..4] != MAGIC {
        return Ok(None);
    }
    let offset = u64::from_be_bytes(h[8..16].try_into().unwrap());
    let size = u32::from_be_bytes(h[16..20].try_into().unwrap());
    if offset == 0 || size == 0 {
        return Ok(None);
    }
    if size > MAX_BACKING {
        bail!("{}: backing file name of {} bytes (corrupt header?)", disk.display(), size);
    }
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if offset.saturating_add(size as u64) > len {
        bail!("{}: backing file name past the end of the file (corrupt header?)", disk.display());
    }
    f.seek(SeekFrom::Start(offset))?;
    let mut name = vec![0u8; size as usize];
    f.read_exact(&mut name)?;
    let name = String::from_utf8(name).map_err(|_| anyhow!("{}: backing file name is not UTF-8", disk.display()))?;
    let p = PathBuf::from(&name);
    Ok(Some(if p.is_absolute() { p } else { disk.parent().unwrap_or(Path::new(".")).join(p) }))
}

/// A disk and its backing files, top first. A backing file that is missing ends the chain
/// there and is reported in [`Chain::missing`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chain {
    pub files: Vec<PathBuf>,
    pub missing: Option<PathBuf>,
}

/// The chain of `disk` (which must exist).
pub fn chain(disk: &Path) -> Result<Chain> {
    let mut files = vec![disk.to_path_buf()];
    loop {
        let cur = files.last().unwrap().clone();
        match backing_of(&cur)? {
            None => return Ok(Chain { files, missing: None }),
            Some(b) if !b.exists() => return Ok(Chain { files, missing: Some(b) }),
            Some(b) => {
                if files.len() > 64 || files.iter().any(|f| same_file(f, &b)) {
                    bail!("{}: backing chain loops or is too long (at {})", disk.display(), b.display());
                }
                files.push(b);
            }
        }
    }
}

/// A file's identity: device and inode where there are any (a hard link is the same file),
/// else its canonical path.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FileId {
    Inode(u64, u64),
    Path(PathBuf),
}

pub fn file_id(p: &Path) -> Option<FileId> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let md = std::fs::metadata(p).ok()?;
        Some(FileId::Inode(md.dev(), md.ino()))
    }
    #[cfg(not(unix))]
    {
        std::fs::canonicalize(p).ok().map(FileId::Path)
    }
}

/// What identifies a file across a rename: its inode (0 where there are none) and size, with
/// its device for information. A swap records it for each staged file, so that finishing the
/// swap after a crash can tell "already moved into place" from "lost".
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Stamp {
    pub dev: u64,
    pub ino: u64,
    pub len: u64,
}

pub fn stamp(p: &Path) -> Option<Stamp> {
    let md = std::fs::metadata(p).ok()?;
    #[cfg(unix)]
    let (dev, ino) = {
        use std::os::unix::fs::MetadataExt;
        (md.dev(), md.ino())
    };
    #[cfg(not(unix))]
    let (dev, ino) = (0, 0);
    Some(Stamp { dev, ino, len: md.len() })
}

/// Is P the file STAMP was taken of? Its inode and size say so; its device is not compared.
/// A journal is replayed after a crash, often after a reboot, and the device number is not
/// stable across one where the kernel hands it out at mount time (btrfs subvolumes, NFS,
/// overlayfs). Leaving it out loses nothing: a rename never crosses file systems, and P is
/// the fixed path the file was renamed to, so on P's file system the inode and size name the
/// file. (The modification time is not compared either: it would add nothing to that, and a
/// file's mtime can be touched without it becoming another file.)
pub fn is_stamped(p: &Path, want: &Stamp) -> bool {
    stamp(p).is_some_and(|s| s.len == want.len && (want.ino == 0 || s.ino == want.ino))
}

/// A directory entry's identity: its folder's file identity and its name. Unlike
/// [`file_id`] it tells two hard links of one file apart, and like it, it does not depend on
/// how the folder's path is spelled (symlinks).
pub fn entry_id(p: &Path) -> Option<(FileId, std::ffi::OsString)> {
    let name = p.file_name()?.to_os_string();
    let dir = match p.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    Some((file_id(dir)?, name))
}

/// Are A and B the same file (one path, or hard links of one file)?
pub fn same_file(a: &Path, b: &Path) -> bool {
    match (file_id(a), file_id(b)) {
        (Some(x), Some(y)) => x == y,
        _ => crate::util::canon(a) == crate::util::canon(b),
    }
}

/// Every `.qcow2` file under DIR, at any depth (symlinks not followed).
pub fn qcow2_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            let p = e.path();
            if ft.is_dir() {
                todo.push(p);
            } else if ft.is_file() && p.extension().is_some_and(|x| x == "qcow2") {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// One disk in the home and its chain, with the state folder (lab) it lies in.
#[derive(Debug, Clone)]
pub struct Disk {
    /// the state folder's name (a lab, a copy, or `+wtl` for wtl's own staging folders)
    pub owner: String,
    pub path: PathBuf,
    pub chain: Vec<PathBuf>,
}

/// Every qcow2 file under every folder of `state_dir`, with its chain. A disk whose header
/// cannot be read is listed with just itself.
pub fn scan(state_dir: &Path) -> Vec<Disk> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(state_dir) else { return out };
    let mut dirs: Vec<(String, PathBuf)> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect();
    dirs.sort();
    for (owner, dir) in dirs {
        for path in qcow2_files(&dir) {
            let chain = chain(&path).map(|c| c.files).unwrap_or_else(|_| vec![path.clone()]);
            out.push(Disk { owner: owner.clone(), path, chain });
        }
    }
    out
}

/// The labs (state folder names, sorted, without duplicates) other than `except` with a disk
/// whose chain contains FILE (or a hard link of it).
pub fn users_of(disks: &[Disk], file: &Path, except: &str) -> Vec<String> {
    let id = file_id(file);
    let mut out: Vec<String> = disks
        .iter()
        .filter(|d| d.owner != except)
        .filter(|d| d.chain.iter().any(|c| c == file || (id.is_some() && file_id(c) == id)))
        .map(|d| d.owner.clone())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The labs other than `lab` that depend on a file in `lab`'s folder.
pub fn dependants(disks: &[Disk], lab: &str) -> Vec<String> {
    let mut out = Vec::new();
    for d in disks.iter().filter(|d| d.owner == lab) {
        out.extend(users_of(disks, &d.path, lab));
    }
    out.sort();
    out.dedup();
    out
}

/// Bytes a file takes on disk (its allocated blocks), 0 if it is missing.
pub fn allocated(p: &Path) -> u64 {
    if std::fs::symlink_metadata(p).is_err() {
        return 0;
    }
    crate::util::disk_usage(p)
}

/// The `qemu-img` this program runs, with the output it needs for error messages.
pub struct QemuImg<'a> {
    pub exe: &'a Path,
}

impl QemuImg<'_> {
    fn run(&self, args: &[&std::ffi::OsStr]) -> Result<()> {
        let out = Command::new(self.exe)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .with_context(|| format!("cannot run {}", self.exe.display()))?;
        if !out.status.success() {
            let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let what: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
            bail!("qemu-img {} failed: {}", what.join(" "), if msg.is_empty() { "no message".into() } else { msg });
        }
        Ok(())
    }

    /// A new, empty qcow2 overlay OUT on BACKING.
    pub fn create(&self, backing: &Path, out: &Path) -> Result<()> {
        self.run(&[
            "create".as_ref(),
            "-f".as_ref(),
            "qcow2".as_ref(),
            "-F".as_ref(),
            "qcow2".as_ref(),
            "-b".as_ref(),
            backing.as_os_str(),
            out.as_os_str(),
        ])
    }

    /// Point OVERLAY at a new backing file without touching its data (`rebase -u`): the new
    /// backing must hold the same contents as the old one.
    pub fn rebase_unsafe(&self, overlay: &Path, backing: &Path) -> Result<()> {
        self.run(&[
            "rebase".as_ref(),
            "-u".as_ref(),
            "-f".as_ref(),
            "qcow2".as_ref(),
            "-F".as_ref(),
            "qcow2".as_ref(),
            "-b".as_ref(),
            backing.as_os_str(),
            overlay.as_os_str(),
        ])
    }

    /// Write OVERLAY's data into its backing file (`commit`); OVERLAY is then useless.
    pub fn commit(&self, overlay: &Path) -> Result<()> {
        self.run(&["commit".as_ref(), "-q".as_ref(), "-f".as_ref(), "qcow2".as_ref(), "-d".as_ref(), overlay.as_os_str()])
    }

    /// One disk STAGED made of LAYERS (top first, each backed by the next) whose lowest layer
    /// is backed by BOTTOM: the lowest layer is copied (keeping its backing), each higher one
    /// copied, pointed at the staged file and committed into it. With no layers, an empty
    /// overlay on BOTTOM. The layers themselves are only read. `work` is a folder for the
    /// intermediate copies (on the same file system).
    pub fn flatten(&self, layers: &[PathBuf], bottom: &Path, staged: &Path, work: &Path) -> Result<()> {
        let _ = std::fs::remove_file(staged);
        let Some((lowest, upper)) = layers.split_last() else {
            return self.create(bottom, staged);
        };
        match backing_of(lowest)? {
            Some(b) if same_file(&b, bottom) => {}
            other => bail!(
                "{}: backed by {} (expected {})",
                lowest.display(),
                other.map(|p| p.display().to_string()).unwrap_or_else(|| "nothing".into()),
                bottom.display()
            ),
        }
        copy_file(lowest, staged)?;
        if backing_of(staged)?.as_deref() != Some(bottom) {
            self.rebase_unsafe(staged, bottom)?;
        }
        for (i, layer) in upper.iter().rev().enumerate() {
            let tmp = work.join(format!("layer{}.qcow2", i));
            copy_file(layer, &tmp)?;
            self.rebase_unsafe(&tmp, staged)?;
            self.commit(&tmp)?;
            std::fs::remove_file(&tmp).with_context(|| format!("cannot delete {}", tmp.display()))?;
        }
        Ok(())
    }
}

/// Copy a file (sparse where the platform's copy keeps holes), fsync'd.
pub fn copy_file(from: &Path, to: &Path) -> Result<()> {
    std::fs::copy(from, to).with_context(|| format!("cannot copy {} to {}", from.display(), to.display()))?;
    sync_file(to)
}

/// Flush a file to disk.
pub fn sync_file(p: &Path) -> Result<()> {
    std::fs::OpenOptions::new().write(true).open(p).and_then(|f| f.sync_all()).with_context(|| format!("cannot sync {}", p.display()))
}

/// Flush a folder's entries (a rename into it) to disk; a no-op where folders cannot be opened.
pub fn sync_dir(p: &Path) {
    #[cfg(unix)]
    if let Ok(f) = std::fs::File::open(p) {
        let _ = f.sync_all();
    }
    #[cfg(not(unix))]
    let _ = p;
}

/// Write a qcow2 header naming BACKING (or none) followed by DATA: what a minimal image looks
/// like to [`backing_of`]. For tests.
pub fn fake_qcow2(backing: Option<&Path>, data: &[u8]) -> Vec<u8> {
    let mut h = vec![0u8; 64];
    h[..4].copy_from_slice(&MAGIC);
    h[4..8].copy_from_slice(&3u32.to_be_bytes());
    let name = backing.map(|b| b.to_string_lossy().into_owned()).unwrap_or_default();
    if !name.is_empty() {
        h[8..16].copy_from_slice(&64u64.to_be_bytes());
        h[16..20].copy_from_slice(&(name.len() as u32).to_be_bytes());
    }
    h.extend_from_slice(name.as_bytes());
    h.extend_from_slice(data);
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wtl-layers-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        crate::util::canon(&d)
    }

    #[test]
    fn reads_backing_and_chains() {
        let d = tmp("chain");
        let base = d.join("base.qcow2");
        std::fs::write(&base, fake_qcow2(None, b"")).unwrap();
        let zero = d.join("vm-0.qcow2");
        std::fs::write(&zero, fake_qcow2(Some(&base), b"x")).unwrap();
        // a relative name is relative to the image's folder
        let top = d.join("vm.qcow2");
        std::fs::write(&top, fake_qcow2(Some(Path::new("vm-0.qcow2")), b"")).unwrap();
        assert_eq!(backing_of(&base).unwrap(), None);
        assert_eq!(backing_of(&zero).unwrap(), Some(base.clone()));
        assert_eq!(backing_of(&top).unwrap(), Some(d.join("vm-0.qcow2")));
        let c = chain(&top).unwrap();
        assert_eq!(c.files, vec![top.clone(), d.join("vm-0.qcow2"), base.clone()]);
        assert_eq!(c.missing, None);
        // a raw file / a text file is the bottom
        let raw = d.join("raw.img");
        std::fs::write(&raw, "QFI not really").unwrap();
        assert_eq!(backing_of(&raw).unwrap(), None);
        // a missing backing ends the chain
        let lost = d.join("lost.qcow2");
        std::fs::write(&lost, fake_qcow2(Some(&d.join("gone.qcow2")), b"")).unwrap();
        assert_eq!(chain(&lost).unwrap().missing, Some(d.join("gone.qcow2")));
        // a corrupt header is an error, not a wrong answer
        let mut bad = fake_qcow2(Some(&base), b"");
        bad[16..20].copy_from_slice(&9999u32.to_be_bytes());
        std::fs::write(d.join("bad.qcow2"), bad).unwrap();
        assert!(backing_of(&d.join("bad.qcow2")).is_err());
        // a loop
        let a = d.join("a.qcow2");
        std::fs::write(&a, fake_qcow2(Some(&d.join("b.qcow2")), b"")).unwrap();
        std::fs::write(d.join("b.qcow2"), fake_qcow2(Some(&a), b"")).unwrap();
        assert!(chain(&a).is_err());
    }

    #[test]
    fn users_by_path_and_hard_link() {
        let sd = tmp("scan");
        let img = sd.join("img.qcow2");
        std::fs::write(&img, fake_qcow2(None, b"")).unwrap();
        for d in ["office", "golden", "old", "+wtl/tmp/x"] {
            std::fs::create_dir_all(sd.join(d)).unwrap();
        }
        let o0 = sd.join("office/vm-0.qcow2");
        std::fs::write(&o0, fake_qcow2(Some(&img), b"")).unwrap();
        std::fs::write(sd.join("golden/vm-0.qcow2"), fake_qcow2(Some(&o0), b"")).unwrap();
        // a 0.8.0 copy: backed by a hard link of office's disk in office/frozen/
        std::fs::create_dir_all(sd.join("office/frozen/z1")).unwrap();
        std::fs::hard_link(&o0, sd.join("office/frozen/z1/vm-0.qcow2")).unwrap();
        std::fs::write(sd.join("old/vm-0.qcow2"), fake_qcow2(Some(&sd.join("office/frozen/z1/vm-0.qcow2")), b"")).unwrap();
        std::fs::write(sd.join("+wtl/tmp/x/vm-0.qcow2"), fake_qcow2(Some(&o0), b"")).unwrap();
        let disks = scan(&sd);
        assert_eq!(users_of(&disks, &o0, "office"), vec!["+wtl", "golden", "old"]);
        assert_eq!(dependants(&disks, "office"), vec!["+wtl", "golden", "old"]);
        assert!(dependants(&disks, "golden").is_empty());
        assert!(same_file(&o0, &sd.join("office/frozen/z1/vm-0.qcow2")));
    }

    /// The real qemu-img, when this host has one: flatten keeps the data of every layer and
    /// leaves the inputs alone: every layer and the bottom disk (another lab's saved disk, which
    /// is never written) are byte for byte as before, and the staged image opens and reads.
    #[test]
    fn flatten_with_real_qemu_img() {
        let (Some(exe), Some(qio)) = (crate::util::which("qemu-img"), crate::util::which("qemu-io")) else { return };
        let d = tmp("flatten");
        let q = QemuImg { exe: &exe };
        let run = |args: &[&str]| {
            let s = Command::new(&exe).args(args).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap();
            assert!(s.success(), "{:?}", args);
        };
        let p = |n: &str| d.join(n).to_string_lossy().into_owned();
        run(&["create", "-q", "-f", "qcow2", &p("base.qcow2"), "4M"]);
        run(&["create", "-q", "-f", "qcow2", "-F", "qcow2", "-b", &p("base.qcow2"), &p("o0.qcow2")]);
        run(&["create", "-q", "-f", "qcow2", "-F", "qcow2", "-b", &p("o0.qcow2"), &p("c0.qcow2")]);
        run(&["create", "-q", "-f", "qcow2", "-F", "qcow2", "-b", &p("c0.qcow2"), &p("c.qcow2")]);
        // a pattern in each layer: offset 128k in the bottom (o0), 0 in c0, 64k in c; c also
        // overwrites part of c0's (the top layer wins)
        let io = |img: &str, cmd: &str| {
            let s = Command::new(&qio).args(["-c", cmd, &p(img)]).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap();
            assert!(s.success(), "qemu-io {}", cmd);
        };
        io("o0.qcow2", "write -P 0xcc 131072 512");
        io("c0.qcow2", "write -P 0xaa 0 512");
        io("c0.qcow2", "write -P 0xaa 196608 512");
        io("c.qcow2", "write -P 0xbb 65536 512");
        io("c.qcow2", "write -P 0xdd 196608 512");
        let inputs = ["base.qcow2", "o0.qcow2", "c0.qcow2", "c.qcow2"];
        let before: Vec<Vec<u8>> = inputs.iter().map(|n| std::fs::read(d.join(n)).unwrap()).collect();
        let work = d.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let staged = d.join("staged.qcow2");
        q.flatten(&[d.join("c.qcow2"), d.join("c0.qcow2")], &d.join("o0.qcow2"), &staged, &work).unwrap();
        assert_eq!(backing_of(&staged).unwrap(), Some(d.join("o0.qcow2")));
        // the inputs, the bottom disk included, are untouched
        for (n, b) in inputs.iter().zip(&before) {
            assert!(std::fs::read(d.join(n)).unwrap() == *b, "flatten changed {}", n);
        }
        // the staged image is sound, and one layer on o0 (no c0/c in its chain)
        let chk = Command::new(&exe).args(["check", "-q", &staged.to_string_lossy()]).output().unwrap();
        assert!(chk.status.success(), "qemu-img check: {}", String::from_utf8_lossy(&chk.stderr));
        assert_eq!(chain(&staged).unwrap().files, vec![staged.clone(), d.join("o0.qcow2"), d.join("base.qcow2")]);
        // each read must open the image and read the whole pattern (qemu-io prints nothing on
        // stdout and fails when it cannot open the image)
        let read = |pat: &str, off: u32| {
            let o = Command::new(&qio).args(["-c", &format!("read -P {} {} 512", pat, off), &staged.to_string_lossy()]).output().unwrap();
            let out = String::from_utf8_lossy(&o.stdout).into_owned();
            assert!(o.status.success(), "qemu-io read at {}: {} {}", off, out, String::from_utf8_lossy(&o.stderr));
            assert!(
                out.contains("read 512/512 bytes") && !out.contains("Pattern verification failed"),
                "pattern {} at {}: {}",
                pat,
                off,
                out
            );
        };
        read("0xaa", 0);
        read("0xbb", 65536);
        read("0xcc", 131072);
        read("0xdd", 196608);
        read("0x00", 262144);
        // the bottom itself has none of the layers' data
        let o = Command::new(&qio).args(["-c", "read -P 0x00 0 512", &p("o0.qcow2")]).output().unwrap();
        assert!(String::from_utf8_lossy(&o.stdout).contains("read 512/512 bytes") && o.status.success(), "o0 got c0's data");
        assert!(std::fs::read_dir(&work).unwrap().next().is_none(), "work folder left behind");
    }
}
