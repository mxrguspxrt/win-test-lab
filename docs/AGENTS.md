# Guidance for coding agents (and contributors) working on win-test-lab

## What this is

A tool to test Windows software on QEMU/KVM: on one or more standalone Windows machines
(workgroup mode) or inside a small Active Directory domain (AD mode: one machine has the
`ad-ds` role, any Server version; the others join, any OS). Machines can carry extra server
roles (`ad-cs`, `dhcp`, `iis`), Windows features and per-machine setup scripts, all baked into
the saved state. A lab is `labs/<name>.json` or a `lab.json` in another project, built once
(`wtl build`) into its **saved state**; everything a running lab changes is its **unsaved
changes**, which `wtl stop`/`start` keep, `wtl save` merges into the saved state and
`wtl reset` discards. A **thin copy** (`wtl copy-thin`) is a lab of its own whose disks hold
only what differs from its original's saved state. A run config (`examples/configs/*.json`, or
a project's `wintest/*.json`) names its lab by name or path, mounts host folders and runs
programs on chosen machines as chosen users (`wtl test`). Keep it simple: saved state, run the
program, see if it works, reset, deploy the new version. Two layers per lab, copies one level
deep on their original: no snapshot trees.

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
  `C:\WTL\svc`, each written under another name and renamed, a request hidden until that is
  over (`tests/svc_queue.ps1` checks both sides, with `pwsh` or on a lab machine); output
  reaches the host as `OUTPUT` events sent by the agent's session.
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
- **Only `reset`, `test --reset`, `rebuild`, `delete`, `build-image --delete-labs` and expiry
  discard unsaved changes.** `start`, `stop`, `exec` and `test` never do. A 0.8.0 form that
  still discards them (`run`, `up`) says so on stderr; the 0.8.0 `up/run --new` is now
  `copy-thin`, which shuts a running source down and takes its unsaved changes into the copy.
- **Never delete or replace a disk another lab reads from.** Which file a disk reads from comes
  from its qcow2 header (`src/layers.rs`), never from names, `env.json` or QEMU. Before deleting
  or replacing a disk, scan every lab's chains (including `frozen/**` of 0.8.0 copies and
  `+wtl/tmp/**`).
- **A lab is in its old or its new state, never a mix.** `save` stages every machine's disk and
  UEFI variables, writes a journal, then swaps; `copy-thin` builds in `+wtl/tmp/` and renames
  the folder when complete. The next command that locks the lab finishes or cleans up an
  interrupted one (a save's journal under the saved state's exclusive lock; a journal whose
  staged file is lost is refused loudly and the unsaved changes are kept). Both work on staged
  copies only, never on the lab's own files. A base image is one set too: `build-image` stages
  `<image>.qcow2.partial`, `.vars.fd.partial`, `.json.partial` and `<image>.swap.json`
  (`ready`, then `swapping`) and swaps them in under the image's exclusive lock
  (`+wtl/locks/image-<name>.lock`, which `wtl build` / `rebuild` hold shared while they make
  disks on the image); a swap killed half way is finished by the next `build-image` or `build`.
  `build-image` holds `+wtl/locks/image-<name>.build` exclusive for its whole run, so a second
  one of the same image is refused at once and never touches the first one's staged set.
- **Every command has named flags; the 0.8.0 forms stay** (hidden in `--help`, one
  `wtl: deprecated, use: ...` line on stderr with the exact replacement). stdout carries only a
  command's result; messages go to stderr. Times take a unit (`util::parse_duration`).
- Mind the host: each VM takes 3-4 GB of RAM and 2 vCPUs; a 3-machine lab wants ~12 GB free.

## Where things are

    src/main.rs, cli.rs      the `wtl` binary; the command line (shared with the `wtl/` crate)
    src/lab.rs               the commands' flags (`Cmd`, `AFTER_HELP`) and the 0.8.0 forms
                             (`run`, `up`, `exec LAB -- ...`, ...) with their deprecation lines;
                             doctor, check-iso, home, init; build_base_images
    src/labrun/ops.rs        the commands: build, rebuild, delete, start, stop, reset, save,
                             copy-thin, set, test (--reset, --throwaway), list, status, exec;
                             recovery, expiry, results
    src/layers.rs            qcow2 backing chains, who depends on which file, flatten
    src/lock.rs              per-lab file locks (`+wtl/locks/<name>.saved|.live`) and base-image
                             locks (`+wtl/locks/image-<name>.lock`)
    src/envs.rs              thin copies' env.json (0.8.0's environments, `frozen/`)
    src/home.rs              the home: --home / WTL_HOME / wtl.json / user config / data folder
    src/assets.rs, embed.rs  guest/, lib/oslist.conf, labs/*.json built into the program
    src/build.rs             `wtl build-image`: an unattended Windows install, staged and
                             swapped in (`<image>.swap.json`)
    src/labdef.rs            LabDef/RunDef (raw serde) -> Lab/Run (resolved, validated)
    src/labrun.rs            MultiLab: the build, boot, control + mount discs, steps, result.json
    src/labrun/exec.rs       `wtl exec`: the exec drive, refreshed mounts, QMP disc changes
    src/qemu.rs              Env (WTL_* settings) and the QEMU argv
    src/mcp.rs, src/mcp/     `wtl mcp`: the MCP protocol (both eras: initialize and
                             server/discover), tools.rs (tool -> wtl argv), jobs.rs (a child
                             `wtl` per call, output in <runs>/jobs/<id>/), http.rs (HTTP/1.1,
                             the peer / Origin / Host checks)
    src/jobrec.rs            job records <runs>/jobs/<id>/job.json (+ job.lock, held while it
                             runs) of the commands that change something and of every `wtl
                             mcp` job; begun and finished in cli.rs
    src/{qmp,serialwait,outputs,mkiso,winiso,oslist,sys,util,logx,pyjson,schema,sha256}.rs
    tests/fake_lab.rs        end-to-end suite; one binary that is the test driver, a fake
                             qemu-system-x86_64 (simulates guest/lab.ps1 from the control disc)
                             and a fake qemu-img (real qcow2 headers, create/commit/rebase);
                             its scenarios are in tests/fake_lab/*.rs
    guest/lab.ps1            rename, DC promotion, users/groups, join, autologon, the build-time
                             "configure" phase (roles ad-cs/dhcp/iis, features, setup), run steps
    guest/labsvc.ps1         SYSTEM worker: mounts (Set-MountLetter), steps as system / as
                             another user
    guest/agent.ps1          logon agent (COM1)
    guest/setup.ps1          base-image first logon
    labs/*.json, examples/configs/*.json, schema/*.json

State on disk (git-ignored, in the home; a checkout is its own home): `images/` (base
images; a new install staged as `<image>.*.partial` + `<image>.swap.json`),
`labs/state/<lab>/` (per machine `<vm>-0.qcow2` = saved state, `<vm>.qcow2` = unsaved
changes, `<vm>-0-*.fd`/`<vm>-*.fd` = saved/current UEFI variables, `<vm>.clean` = its last stop
was clean, `<vm>.license.json` = its last `LAB_LICENSE` (`.license.wait` while one is still
due); `0-state.json` = built, `env.json` = a thin copy; serial logs; `runs/test/<id>/` with
id `<YYYYmmdd-HHMMSS>-<lab id>[-N]` (= `WTL_RUN_ID`), `runs/exec/<id>/`), `labs/state/+wtl/`
(locks, journal, tmp; no lab can be called `+...`), `iso-files/`, `runs/` (base-image build
scratch; `runs/jobs/<id>/` the job records). `wtl home` shows where each one is.

## When you change things

- `guest/lab.ps1`: shipped on the control disc at every boot, so the next `wtl start` or
  `wtl test` uses it, except what the build bakes in (rename, promotion, users, join,
  autologon, the `WTL-Svc` task): for those, `wtl rebuild --lab <lab>` (it builds again) and
  test again.
- `guest/labsvc.ps1`: copied into the saved state, so `wtl rebuild --lab <lab>`. A lab built
  before has its old worker start the control disc's one, once a boot (`Use-LabWorker` in
  lab.ps1), before steps and commands; test that on such a lab too. If that fails the old worker
  serves on, and a rename always asks it: what lab.ps1 asks must keep working with every version
  (an older worker ignores a request's `env` and `reserved`, and may take a clashing letter
  away from a wtl disc, where this one moves a `WTL...` disc - an earlier mount, `WTLEXEC`,
  `WTL_LAB` - to a free letter that is none of the run's).
- `guest/setup.ps1`, `guest/autounattend*.xml.tmpl`, `guest/reseal.xml.tmpl`: these make the
  base images; `wtl build-image --os <os> --replace --delete-labs` installs a new one and
  deletes the labs built on the old one (and their copies) just before it swaps it in, then
  `wtl build --lab <lab>`. It refuses while one of those labs runs (stop them first); a lab
  built on the old image during the install refuses the swap and keeps the new install, which
  the same command run again swaps in without installing again.
- Base images are sysprep-generalized (one per OS, every role): a member made from an image
  that was not would share the DC's SID, which is the domain's, and could not join.
- `src/*`: `cargo build --release` (then `target/release/wtl`). A `wtl` built in a checkout
  uses that checkout's guest scripts; an installed one uses the copies built into it.
- The serial protocol, the control disc's `lab.json` and the `WTL_*` variables are the
  contract between host and guest: change both sides together, and SPEC.md.

## Before saying it works

    tests/all.sh                         # everything that needs no VM (cargo test, ps_lint,
                                         # svc_queue with pwsh, clippy, fmt, lab/config checks)
    cargo clippy --all-targets && cargo fmt --check
    cargo check --target x86_64-pc-windows-gnu && cargo check --target x86_64-apple-darwin
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
    cargo package --list                 # what would be published

Anything touching the guest or the boot sequence also needs a real run, in each mode it
affects: `wtl rebuild --lab single-2019 && WTL_OS=2019 wtl test --config
examples/configs/single-smoke.json` (workgroup, ~10 min) and `wtl rebuild --lab mixed &&
wtl test --config examples/configs/mixed-smoke.json` (AD, ~30 min). Anything touching disks,
UEFI variables or copies: `save`, `copy-thin` and `reset` on one machine and on an AD lab.

The fake suite has hooks for what a real VM cannot do on demand. In `wtl`:
`WTL_TEST_CRASH_AT` (wtl exits 99 there: `save:staged`, `save:journal`,
`save:swapped-disk-<vm>`, `save:swapped-<vm>`, `copy:staged`, `copy:before-rename`,
`copy:rename-pending`, `image:ready`, `image:journal`, `image:swapped-vars`,
`image:swapped-json`, `image:swapped-image`), `WTL_TEST_WAIT_AT=<point>=<file>` (wtl creates
the file there and waits, up to 2 min, until it is deleted; the point is `image:ready` or
`image:rescanned`),
`WTL_TEST_FREE_BYTES` (free disk space), `WTL_TEST_NOW` (the clock, for expiry),
`WTL_TEST_STOP_TIMEOUT` (how long `stop` waits), `WTL_TEST_QMP_TIMEOUT` (how long QEMU's monitor
may take, in seconds), `WTL_TEST_FAST` (no settle sleeps). In the
environment of the fake QEMU and qemu-img: `FAKE_IGNORE_POWERDOWN=<vm>`, `FAKE_HANG=<file>` (once
the file is there, QEMU hangs: no answer, no end on SIGTERM), `FAKE_OLD_EXEC` (the guest of an
older wtl: one `wtl exec` at a time),
`FAKE_IMG_FAIL=<subcommand>[,...]`, `FAKE_IMG_SLEEP=<subcommand>:<ms>`,
`FAKE_LICENSE_MINUTES=<n>` (an evaluation edition reports n minutes left after its ready
event), `FAKE_LICENSE_DELAY_MS=<ms>` (its licensing query takes that long),
`FAKE_RENAME_FAIL` (`--rename-machine` fails), `FAKE_VNC_STEAL`, `FAKE_OLD_QEMU`,
`FAKE_QEMU_MAX_LIFETIME`, `FAKE_NO_STEP_START` (no `LAB_STEP_START`, as an older guest). In a
step's or `wtl exec`'s program (a file on a mounted folder): `FAKE_EXIT=<n>`, `FAKE_LAB_FAIL`,
`FAKE_HANG` (a step sends its output, then stops the guest; an exec runs until its timeout or
a cancel), `FAKE_CRASH` (kills the VM), `FAKE_SHOW_DISK` (adds the content keys of the disk
the guest runs on to the output), `FAKE_SLOW_OUTPUT` with `FAKE_SLEEP_MS=<ms>` (a step's
output a line at a time, that far apart), `FAKE_STDERR` (a step writes to stderr too).
tests/fake_lab.rs's header has the details.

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
- The build must boot the `-0.qcow2` (saved state) disks themselves, not an overlay on them,
  or the domain ends up in the unsaved changes, which `reset` throws away.
- `setup.ps1` must install the `WTL-Agent` autostart after `BUILD_DONE`: an agent started
  during the same logon holds COM1 and the host never sees `BUILD_DONE`.
- Steps "as" another user: `Process.Start` with credentials (CreateProcessWithLogonW) does not
  work from LocalSystem; labsvc.ps1 uses `LogonUser` + `CreateProcessAsUser`, with the output
  files opened by SYSTEM and inherited (the user has no rights on `C:\WTL`).
- A lab file outside the home's `labs/` (and not a built-in lab) gets a state name with a hash
  of its path: moving a project's `lab.json` means a new lab to build (or set `"name"`).
  `0-state.json` records the lab file, so `--lab lab-3f9a1c2b` (what `wtl list` shows) works,
  everywhere a lab is named (`ops::lookup_name`: `--lab`, a run file's `lab`, `wtl test
  --lab`). `wtl delete --lab` also takes a lab or copy whose lab file is gone (refused while it
  runs; the 0.8.0 `wtl rm` stops it hard).
- Roles/features/setup are baked into the saved state in a build-only `configure` phase, so
  they are on the **build** control disc only (empty on a run disc) and changing them needs
  `wtl rebuild --lab`. A member with config stays the (domain) Administrator for that phase, because
  `ad-cs`/`dhcp`-in-AD need that token, then reboots into its `logon` user. `ad-cs` requires an
  AD lab; roles/features need a server OS (checked before boot). A member has no
  ActiveDirectory PowerShell module: `ad-cs` uses ADSI (RootDSE, the template and
  enrollment-service objects) and GroupPolicy, not `Get-ADDomain`. The built-in `User` template
  is v1 and never auto-enrolls: hence the v2 copy `WTLUser`. `Add-CATemplate` right after
  creating a template fails (the CA has not seen it); writing `certificateTemplates` directly
  and restarting certsvc works. `Add-Computer -NewName` can join and still throw ("directory
  service is busy" on the rename): the join loop checks `PartOfDomain`. The pki lab/smoke
  (`labs/pki.json`, `examples/configs/pki-smoke.json`, `examples/pki/`) is the worked example.
