# Guidance for coding agents (and contributors) working on win-test-lab

## What this is

A tool to test Windows software on QEMU/KVM: on one or more standalone Windows machines
(workgroup mode) or inside a small Active Directory domain (AD mode: one machine has the
`ad-ds` role, any Server version; the others join, any OS). Machines can carry extra server
roles (`ad-cs`, `dhcp`, `iis`), Windows features and per-machine setup scripts, all baked into
the 0 state. A lab is `labs/<name>.json` or a `lab.json` in another project, built once into a
frozen "0 state", and reset to it before every run. A run config (`examples/configs/*.json`,
or a project's `wintest/*.json`) names its lab by name or path, mounts host folders and runs
programs on chosen machines as chosen users. Keep it simple: 0 state, run the program, see
if it works, restore, deploy the new version. No snapshot juggling.

The host side is the Rust crate at the repository root (crate `win-test-lab` on crates.io,
binary `wtl`). The guest side is PowerShell in `guest/`, compiled into `wtl` (with
`lib/oslist.conf` and `labs/*.json`) so an installed `wtl` needs no checkout; run from a
checkout, `wtl` reads them from disk instead. They talk over a serial log (SPEC.md).

The top-level `guest/*.ps1` are the modern scripts (PowerShell 4.0, Server 2012 R2 and up). An
OS whose key has a folder `guest/<key>/` uses that folder INSTEAD, as its whole self-contained
guest side, whatever the language:

- `guest/2008/` is PowerShell **2.0** (Server 2008 R2): no `ConvertFrom-Json`/`ConvertTo-Json`
  (it carries its own JSON helpers) and no 2012+ cmdlets. Launch PowerShell from a `Run` key or a
  scheduled task through `cmd.exe /c` and without `-WindowStyle Hidden`, or it silently does not
  start. `tests/ps_lint.py` applies a PowerShell-2.0 rule set to it.
- `guest/2003/` is **VBScript + batch** (Server 2003 has no PowerShell): `setup.vbs`,
  `agent.vbs`, `lab.vbs`, `labsvc.vbs`, the shared `common.vbs` (VBScript has no include, so
  they `ExecuteGlobal` it), `sysprep.inf.tmpl`, `image.reg` and `firstrun.cmd`. ASCII only; CRLF
  line ends are added when they are staged. `tests/vbs_lint.py` checks them (there is no VBScript
  interpreter on the Linux host, so a real VM run is the test of the logic). Found on real VMs:
  an unquoted `[GuiRunOnce]` command keeps only its first word (so the launcher is a `Run` key
  from `image.reg` instead); a WMI property can be `Null` and `CStr(Null)` is an error; in a
  batch file `echo 0> file` redirects handle 0 and writes nothing (write `echo 0 > file`); the
  guest hangs at its second boot when QEMU gives it a USB controller (`+nousb` in the table).

`assets::guest_scripts_for(home, os_key)` picks the files to stage (the OS folder, else the shared
`*.ps1`), `assets::control_scripts_for` the control-disc ones; `embed.rs` walks `guest/`
recursively so the folders are built in. Add a new legacy OS by adding its `guest/<key>/` folder,
not by changing the modern scripts.

Those two OSes also have **no install ISO**: `lib/oslist.conf` gives them `source = vhd:<hint>`
(the VHD is found by the unique ID in its footer, listed in `lib/vhds.conf` with its Microsoft
download page - see `src/vhd.rs` - else by `<hint>` in its path), and `wtl build-image` imports
a pre-installed VHD (qemu-img convert) and drops an unattended-setup
answer file into it with libguestfs `virt-customize` instead of running Windows Setup
(`src/build.rs`, `inject_oobe`): `oobe.xml.tmpl` -> `unattend.xml` for 2008 R2,
`sysprep.inf.tmpl` -> `sysprep.inf` for 2003 (plus `image.reg` merged with `virt-win-reg`,
`merge_image_registry`). They boot from IDE and are standalone-only; `src/labrun.rs` refuses
AD / roles / LAN for them before boot. The `source` column of `lib/oslist.conf` takes options
after the hint: `+enter` (the build presses Enter until the guest reports) and `+nousb` (no
USB controller in the VM).

Read [SPEC.md](../SPEC.md) for the design and [docs/CONFIG.md](CONFIG.md) for the formats.

## Hard constraints

- **Guest PowerShell must be 4.0 / .NET 4.5 compatible** (Server 2012 R2 is the floor): no
  `Expand-Archive`, `::new()`, classes or `-AsHashtable`. Run `python3 tests/ps_lint.py
  guest/*.ps1` after editing any guest script.
- **Only the agent writes COM1.** The SYSTEM worker (`labsvc.ps1`) answers through files under
  `C:\WTL\svc`; output reaches the host as `OUTPUT` events sent by the agent's session.
- **No root and no Samba on the host.** Host folders reach the guests as read-only ISOs
  written by `src/mkiso.rs`; the lab LAN is QEMU `-netdev dgram` multicast on loopback (on
  Windows, where QEMU has no multicast, `-netdev stream` to `wtl`'s LAN hub, `src/lanhub.rs`).
- **Keep the formats strict.** `labdef.rs` uses `deny_unknown_fields` and validates before
  anything boots. A new field needs: the struct field with a doc comment (it becomes the
  schema description), validation in `resolve()`, `cargo run -- schema` to regenerate
  `schema/`, and a line in docs/CONFIG.md.
- **Use crates for generic work** (JSON, CLI parsing, errors, time, Ctrl-C, base64, per-user
  folders). The win-test-lab logic itself (ISO writer, QMP client, serial protocol, runner)
  is in-tree.
- **Nothing outside the crate at runtime.** A file `wtl` needs goes through `src/assets.rs`
  (compiled in by `embed.rs`) and the package's `include` list in Cargo.toml; data paths go
  through `src/home.rs`. Check with `cargo package --list` and a `cargo install --path .`
  run from an empty folder.
- Mind the host: each VM takes 3-4 GB of RAM and 2 vCPUs; a 3-machine lab wants ~12 GB free.

## Where things are

    src/main.rs              the `wtl` command line
    src/lab.rs               the lab commands (run/up/restore/stop/status/prepare/rebuild,
                             doctor, check-iso, home, init); build_base_images
    src/home.rs              the home: --home / WTL_HOME / wtl.json / user config / data folder
    src/assets.rs, embed.rs  guest/, lib/oslist.conf, labs/*.json built into the program
    src/build.rs             `wtl build-image`: an unattended Windows install
    src/labdef.rs            LabDef/RunDef (raw serde) -> Lab/Run (resolved, validated)
    src/labrun.rs            MultiLab: 0 state, boot, control + mount discs, steps, result.json
    src/labrun/exec.rs       `wtl exec`: the exec drive, refreshed mounts, QMP disc changes
    src/qemu.rs              Env (WTL_* settings) and the QEMU argv
    src/{qmp,serialwait,outputs,mkiso,winiso,oslist,sys,util,logx,pyjson,schema,sha256}.rs
    tests/fake_lab.rs        end-to-end suite; one binary that is the test driver, a fake
                             qemu-system-x86_64 (simulates guest/lab.ps1 from the control disc)
                             and a fake qemu-img
    guest/lab.ps1            rename, DC promotion, users/groups, join, autologon, the build-time
                             "configure" phase (roles ad-cs/dhcp/iis, features, setup), run steps
    guest/labsvc.ps1         SYSTEM worker: mounts, steps as system / as another user
    guest/agent.ps1          logon agent (COM1)
    guest/setup.ps1          base-image first logon
    labs/*.json, examples/configs/*.json, schema/*.json

State on disk (git-ignored, in the home; a checkout is its own home): `images/` (base
images), `labs/state/<lab>/` (0 state, overlays, serial logs, `runs/<id>/`), `iso-files/`,
`runs/` (base-image build scratch). `wtl home` shows where each one is.

## When you change things

- `guest/lab.ps1`: shipped on the control disc at every boot, so the next `wtl run` uses it,
  except what the 0-state build bakes in (rename, promotion, users, join, autologon, the
  `WTL-Svc` task): for those, `wtl rebuild <lab>` and run again.
- `guest/labsvc.ps1`: copied into the 0 state, so `wtl rebuild <lab>`.
- `guest/setup.ps1`, `guest/autounattend*.xml.tmpl`, `guest/reseal.xml.tmpl`: these make the
  base images; delete `images/<os>.qcow2` (and any older `images/<os>-*.qcow2`) and the lab's
  0 state.
- Base images are sysprep-generalized (one per OS, every role): a member made from an image
  that was not would share the DC's SID, which is the domain's, and could not join.
- `src/*`: `cargo build --release` (then `target/release/wtl`). A `wtl` built in a checkout
  uses that checkout's guest scripts; an installed one uses the copies built into it.
- The serial protocol, the control disc's `lab.json` and the `WTL_*` variables are the
  contract between host and guest: change both sides together, and SPEC.md.

## Before saying it works

    tests/all.sh                         # everything that needs no VM (cargo test, ps_lint,
                                         # clippy, fmt, lab/config checks)
    cargo clippy --all-targets && cargo fmt --check
    cargo check --target x86_64-pc-windows-gnu && cargo check --target x86_64-apple-darwin
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
    cargo package --list                 # what would be published

Anything touching the guest or the boot sequence also needs a real run, in each mode it
affects: `wtl rebuild single-2019 && WTL_OS=2019 wtl run examples/configs/single-smoke.json`
(workgroup, ~10 min) and `wtl rebuild mixed && wtl run examples/configs/mixed-smoke.json`
(AD, ~30 min).

Publishing to crates.io only after the maintainer has reviewed the package and said yes: a
published version can never be replaced, only yanked.

## Gotchas that cost time before

- Passwords containing the account name are rejected by Windows.
- Domain autologon needs the LSA secret `DefaultPassword`; it sometimes stops at the sign-in
  screen, so the host resets a member that does not log on within 5 min.
- AD Web Services is not up right after the DC boots (retry); 2016/2019 DCs need ~10 min after
  promotion before joins work (the join retries for 20 min).
- A plain domain user cannot call `Stop-Computer`: the host powers machines off over ACPI.
- `Add-ADGroupMember` needs the group to exist: `New-LabUser` creates missing groups.
- The 0-state build must boot the `-0.qcow2` disks themselves, not an overlay on them, or the
  domain ends up in a throwaway disk.
- `setup.ps1` must install the `WTL-Agent` autostart after `BUILD_DONE`: an agent started
  during the same logon holds COM1 and the host never sees `BUILD_DONE`.
- Steps "as" another user: `Process.Start` with credentials (CreateProcessWithLogonW) does not
  work from LocalSystem; labsvc.ps1 uses `LogonUser` + `CreateProcessAsUser`, with the output
  files opened by SYSTEM and inherited (the user has no rights on `C:\WTL`).
- A lab file outside the home's `labs/` (and not a built-in lab) gets a state name with a hash
  of its path: moving a project's `lab.json` means a new 0 state (or set `"name"`).
- Roles/features/setup are baked into the 0 state in a build-only `configure` phase, so they
  are on the **build** control disc only (empty on a run disc) and changing them needs
  `wtl rebuild`. A member with config stays the (domain) Administrator for that phase, because
  `ad-cs`/`dhcp`-in-AD need that token, then reboots into its `logon` user. `ad-cs` requires an
  AD lab; roles/features need a server OS (checked before boot). A member has no
  ActiveDirectory PowerShell module: `ad-cs` uses ADSI (RootDSE, the template and
  enrollment-service objects) and GroupPolicy, not `Get-ADDomain`. The built-in `User` template
  is v1 and never auto-enrolls: hence the v2 copy `WTLUser`. `Add-CATemplate` right after
  creating a template fails (the CA has not seen it); writing `certificateTemplates` directly
  and restarting certsvc works. `Add-Computer -NewName` can join and still throw ("directory
  service is busy" on the rename): the join loop checks `PartOfDomain`. The pki lab/smoke
  (`labs/pki.json`, `examples/configs/pki-smoke.json`, `examples/pki/`) is the worked example.
