# win-test-lab: how it works (SPEC)

The internal contract between the host program, the guest scripts and the files they share.
For using the lab see [README.md](README.md) and [docs/CONFIG.md](docs/CONFIG.md).

## Pieces

    Cargo.toml, src/       the Rust host program `wtl` (crate `win-test-lab`)
      src/main.rs          the `wtl` binary; src/cli.rs is its command line (also the `wtl` crate)
      src/lab.rs           the commands' flags and help, the 0.8.0 forms (hidden, with a
                           deprecation line), doctor/check-iso/home/init; running the base-image
                           builds in parallel
      src/labrun/ops.rs    the lab commands: build, rebuild, delete, start, stop, reset, save,
                           copy-thin, set, test, list, status; recovery, expiry, results
      src/layers.rs        disk chains: backing files read from qcow2 headers, which lab
                           depends on which file, merging layers with qemu-img
      src/lock.rs          the locks on a lab and on a base image (`+wtl/locks/`)
      src/envs.rs          thin copies: env.json, names, renames, LAN ports
      src/home.rs          the home: where ISOs, images and labs live, the config files
      src/assets.rs        guest/, lib/oslist.conf, labs/*.json built into the program
                           (listed by embed.rs, the build script)
      src/build.rs         unattended Windows install -> images/<name>.qcow2 (`wtl build-image`)
      src/winiso.rs        Windows ISO reader: UDF / ISO9660, WIM image list, build + CPU
      src/vhd.rs           recognise a Microsoft "Test Drive" .vhd (Server 2003 / 2008 R2)
      src/sha256.rs        SHA-256 for `wtl check-iso --sha256`
      src/labdef.rs        the JSON lab / run formats, validation, JSON Schema
      src/runconf.rs       reading a run file: `extends`, `vars`, `${WTL_NAME}`
      src/labrun.rs        the runner: building a lab, boot, control discs, steps, results
      src/labrun/exec.rs   `wtl exec`: a command on a machine that is up (the exec drive)
      src/qemu.rs          WTL_* settings and the QEMU command line (x64 and arm64)
      src/qmp.rs           QEMU monitor client (status, powerdown, quit, screendump -> PNG)
      src/lanhub.rs        the lab LAN where QEMU has no multicast (`wtl tool lan-hub`)
      src/serialwait.rs    wait for WTL events in a serial log
      src/outputs.rs       decode program output sent over serial
      src/mkiso.rs         ISO9660 + Joliet writer (control and mount discs) and reader
      src/oslist.rs        the OS table lib/oslist.conf
      src/sys.rs           process liveness / stop, detached spawn, Ctrl-C
      src/jobrec.rs        job records: `<runs>/jobs/<id>/job.json` of each command run
      src/mcp.rs, src/mcp/ `wtl mcp`: the MCP server, its tools and jobs
    schema/                generated JSON Schemas of the two formats (`wtl schema`)
    tests/fake_lab.rs      end-to-end suite: `wtl` against a fake QEMU + qemu-img (its parts in
                           tests/fake_lab/)
    labs/<name>.json       lab definitions; labs/state/<name>/ a lab's disks, logs and results
    examples/configs/      example run configs
    guest/lab.ps1          guest side of the lab (rename, DC promotion, join, run steps)
    guest/labsvc.ps1       SYSTEM worker on each machine (mounts, steps as system / as a user)
    guest/agent.ps1        logon agent: owns COM1, dot-sources lab.ps1 from the control disc
    guest/setup.ps1        first-logon setup of a base image (build phase)
    guest/autounattend*.xml.tmpl   unattended Windows Setup answer files (BIOS / UEFI)
    drivers/               virtio-win drivers for arm64 machines (git-ignored; docs/ISOS.md)
    lib/oslist.conf        the OS table: key, Windows build, edition, firmware, CPU
    images-list.conf       optional, in the home: which ISO file serves which OS key (else
                           found by the build and CPU inside each ISO)
    examples/              smoke-test (C) and smoke-rs (Rust, x64 + Arm64) test programs,
                           pki/ scripts for the pki lab, configs/ example run files
    tests/                 all.sh (every no-VM test), ps_lint.py (PowerShell 4 lint),
                           vbs_lint.py, check-labs.sh

Host requirements: QEMU (`qemu-system-x86_64` for x64 machines, `qemu-system-aarch64` for
arm64 machines, `qemu-img`) and its UEFI firmware; on Linux a writable `/dev/kvm`. Nothing
else: no bash, no Python, no root, no Samba, no xorriso/genisoimage, no checkout. `wtl` reads
the ISOs and writes its discs itself.

### CPUs and acceleration

Every OS key has a CPU (`arch` in lib/oslist.conf): `x64` or `arm64`. A machine whose CPU is
the host's own runs on the hypervisor (KVM / WHPX / HVF); any other runs emulated in QEMU's
TCG (`-accel tcg,thread=multi`), which works but is several times slower (see the measured
table in README.md). `wtl` scales its fixed waits (logon, power-off) by 6 for an emulated
machine. `WTL_ACCEL` forces one accelerator for every machine.

Under WHPX (a Windows host) a reset inside QEMU is broken (QEMU 11.1): once Windows has run,
the BIOS after a reboot either stops the VM ("WHPX: Unexpected VP exit code 4") or never gets
past its first instructions. So there every x64 machine boots cold each time: QEMU runs with
`-no-reboot`, a guest reboot ends it, and `wtl` starts a fresh QEMU on the same disk, its
serial log continuing (an image build until `BUILD_DONE`; a lab whenever it waits on the
machine). A machine left running after `wtl` is done (`wtl start`, `wtl test`) that reboots
stays off. WHPX keeps its default interrupt controller:
`kernel-irqchip=off` with two or more vCPUs hangs Windows at its boot spinner (QEMU issue
#3178).

| | x64 machine | arm64 machine |
|---|---|---|
| QEMU | `WTL_QEMU`, machine `pc` (BIOS) or `q35` (UEFI) | `WTL_QEMU_ARM64`, machine `virt`, always UEFI |
| disk | ich9-ahci | NVMe |
| CD-ROMs | IDE | USB mass storage (the arm64 UEFI firmware boots no AHCI CD-ROM) |
| NICs | `WTL_NIC` (e1000) | virtio-net (driver: virtio-win NetKVM) |
| guest -> host log | COM1 (16550 UART) | virtio-serial port `org.wintestlab.0` (virtio-win vioserial), appended to the same serial log file |
| display | std VGA | ramfb |

Every machine boots with `-rtc base=localtime`: the guest takes the host's clock at each
boot, also on a lab started again days after it was built.

Windows on Arm ships no driver for any NIC or UART QEMU emulates (tested: e1000e, rtl8139,
igb, vmxnet3, virtio-net, usb-net; PL011, pci-serial, usb-serial). The build therefore puts
virtio-win's ARM64 NetKVM and vioserial drivers under `\$WinPEDriver$` on the build disc,
which Windows Setup installs on its own, and refuses to start an arm64 build without them.

## Settings (environment)

| variable | default | meaning |
|----------|---------|---------|
| `WTL_HOME` (`--home`) | see below | the home: where the data lives (`WTL_ROOT` is an old name for it) |
| `WTL_CONFIG` | `config.json` in the per-user config folder | the user config file |
| `WTL_ISO_DIR` | `<home>/iso-files` | installer ISOs |
| `WTL_IMAGES_DIR` | `<home>/images` | base images `<os>.qcow2` (`<os>-dc` / `<os>-client` for a VHD import) |
| `WTL_STATE_DIR` | `<home>/labs/state` | each lab's folder: its saved state, unsaved changes, logs and results ([Saved state](#saved-state)); `+wtl/` in it is `wtl`'s own |
| `WTL_RUNS_DIR` | `<home>/runs` | base-image build scratch (`build-<image>/`) and the job records (`jobs/<id>/`: `job.json`, `job.lock` while it runs, `wtl mcp`'s `stdout.txt` / `stderr.txt`); keep it while commands run, not on a tmpfs |
| `WTL_DRIVERS_DIR` | `<home>/drivers` | virtio-win drivers for arm64 machines |
| `WTL_QEMU`, `WTL_QEMU_IMG` | `qemu-system-x86_64`, `qemu-img` | the QEMU programs |
| `WTL_QEMU_ARM64` | `qemu-system-aarch64` | the QEMU program for arm64 machines |
| `WTL_ACCEL` | kvm / whpx / hvf by host for the host's CPU, tcg for the other | `kvm`, `whpx`, `hvf` or `tcg` for every machine; `WTL_NO_KVM=1` = tcg |
| `WTL_CPU` | `host,hv_*` on KVM, `max` otherwise | the `-cpu` value |
| `WTL_CPUS` | 2 | vCPUs when a machine sets none |
| `WTL_NIC` | `e1000` | NIC model |
| `WTL_LAN` | `mcast` (`hub` on Windows) | the lab LAN: a multicast group, or `wtl`'s LAN hub over loopback TCP ([The network](#the-network)); `mcast` does not work on Windows |
| `WTL_QMP` | `unix` (`tcp` on Windows) | QEMU monitor transport |
| `WTL_OVMF_CODE`, `WTL_OVMF_VARS` | the first found: `/usr/share/OVMF/OVMF_{CODE,VARS}_4M.fd`, ..., Homebrew's `edk2-x86_64-code.fd` / `edk2-i386-vars.fd` | x64 UEFI firmware |
| `WTL_AAVMF_CODE`, `WTL_AAVMF_VARS` | the first found: `/usr/share/AAVMF/AAVMF_{CODE,VARS}.fd`, ..., Homebrew's `edk2-aarch64-code.fd` / `edk2-arm-vars.fd` | arm64 UEFI firmware |
| `WTL_BUILDER` | `wtl build-image` | what installs one base image (the tests use a fake) |
| `WTL_DISPLAY` | `gtk` (`cocoa` on macOS) | display used by `--show` |
| `WTL_PASSWORD` | `WinTest!2026` | local Administrator password baked into base images |
| `WTL_AUTO_DELETE` | `1` | `0` (or `false`, `no`): expired thin copies are only warned about, never deleted ([Expiry](#expiry)); wins over `auto_delete_expired` in `wtl.json` / the user config |
| `WTL_TEST_FAST=1` | | skip fixed settle sleeps (fake-QEMU tests only) |
| `WTL_TEST_NOW` | | the clock (RFC 3339) for expiry (tests only) |
| `WTL_TEST_FREE_BYTES` | | the free disk space `save` and `copy-thin` see (tests only) |
| `WTL_TEST_STOP_TIMEOUT` | | seconds `stop` waits for a machine to power off (tests only) |
| `WTL_TEST_CRASH_AT` | | end `wtl` (exit 99) at a point of `save` / `copy-thin` / `build-image` ([Saved state](#saved-state); tests only) |
| `WTL_TEST_WAIT_AT` | | `POINT=FILE`: at that point `wtl` creates FILE and waits (up to 2 min) until it is deleted (tests only) |

The home (`src/home.rs`) is, first match wins: `WTL_HOME`; the current folder or a parent of
it with a `wtl.json` or a checkout (`lib/oslist.conf` + `guest/lab.ps1`); the checkout the
program was built in; `home` in the user config file; the per-user data folder
(`directories` crate: XDG on Linux, Application Support on macOS, `%LOCALAPPDATA%` on
Windows). Each folder above is its variable, else its key in the home's `wtl.json`, else its
key in the user config file, else its default; config paths are relative to their file. A
home that is a checkout supplies `guest/`, `lib/oslist.conf` and its `labs/`; otherwise the
copies built into the program are used, and a built-in lab NAME is written to
`<state_dir>/NAME/NAME.json` when used. A child `wtl build-image` gets the resolved folders in
its environment.

## Base images

One unattended Windows install per OS: `images/<os>.qcow2`, shared by every machine of that OS
in any lab, domain controllers, members and workgroup machines alike. The build ends with
`sysprep /generalize /oobe` (`guest/setup.ps1`, with the rendered `guest/reseal.xml.tmpl`), so
each machine runs specialize + OOBE once, in its lab's build, and gets its own machine SID and
a random computer name that the lab then renames. Without that, a member made from the DC's
image would have the domain's SID and could not join. The reseal answer file keeps the installed
drivers (`PersistAllDeviceInstalls`), skips the licensing rearm (`SkipRearm`) and logs on as
the Administrator with the build password; HKLM Run `WTL-Agent` starts the agent there.
A VHD import (2003, 2008 R2) is not generalized and keeps an image per role,
`images/<os>-dc.qcow2` / `images/<os>-client.qcow2`; so does an image an older wtl built, which
is still used for its role while there is no `images/<os>.qcow2`.
`wtl build` (and `wtl rebuild`) runs itself as `wtl build-image --os <os> --name <image>
--computer-name WTL-<OS> [--updates] [--show]` (a VHD import: `DC<os>` / `CL<os>`) for every
missing image of a lab, in parallel,
logging to `labs/state/<lab>/build-<image>.log`. Without `--updates` there are no Windows
Update rounds; an image that exists is never changed by a lab's build.

The ISO: the home's `images-list.conf` entry for the OS key (`2019 = my-server-2019.iso`, a
path relative to the ISO folder) if its image 1 has the OS's build and CPU, else the newest ISO
in the ISO folder that does (read from the WIM inside; x64 and arm64
Windows 11 share build 26300, so the CPU matters). The build renders
`guest/autounattend*.xml.tmpl` (`@ARCH@` = amd64 / arm64), puts it with `guest/*.ps1`, a
`WTL/build.json` and, for arm64, the virtio-win drivers under `$WinPEDriver$` on a `WTL_BUILD`
disc, boots the installer ISO + that disc (UEFI: presses Enter for the "boot from CD" prompt
once the firmware starts a boot option), waits for `WTL BUILD_DONE` on the serial log and for
the guest to power off. The install is staged next to the image as `<image>.qcow2.partial`,
with the UEFI variable store as `<image>.vars.fd.partial` (the Windows Boot Manager entry
lives there; every machine made from the image starts from a copy) and `<image>.json.partial`
(`os`, `updates`, `computer_name`, `built_at`, `install_minutes`, `generalized`, ...); then
`<image>.swap.json` (`state` `ready`, and each staged file's device, inode and length) marks
the set complete, and it is swapped in ([below](#the-swap)) as `<image>.qcow2`,
`<image>.vars.fd` and `<image>.json`. In the guest,
`setup.ps1` runs at first logon: autologon, firewall off, power settings, optional Windows
Update rounds, the component cleanup, a restart if one is still pending, then (with
`WTL\reseal.xml` on the build disc: every ISO install) `sysprep /generalize /oobe /quit` with it,
retried after removing any app package a user has but that is not provisioned (Windows 10/11;
`BUILD_FAIL` with the end of `setuperr.log` if the image is not left generalized), then
`BUILD_DONE generalized=true|false`, then the agent autostart (HKLM Run `WTL-Agent` ->
`C:\WTL\agent.ps1`) **after** `BUILD_DONE` (an agent started earlier would hold COM1), and shuts
down. `<image>.json` records `"generalized"`.

An image that exists is installed again only with `wtl build-image --replace`. Every lab whose
disks read from it (found from the disks' backing files, [Saved state](#saved-state), thin
copies included) is listed and the replace refused unless `--delete-labs`. `--delete-labs`
refuses while one of those labs runs (it never stops one), before the install and again before
the swap; those labs are deleted only once the new image is installed, just before the swap.

### The swap

A base image has a lock, `+wtl/locks/image-<image>.lock`: `wtl build` and `wtl rebuild` hold
it shared while they make a lab's disks on the image (the rest of their build included), `wtl
build-image` exclusive for the swap. A second lock, `+wtl/locks/image-<image>.build`, is held
exclusive by `wtl build-image` for its whole run, the install and the swap: a second one of the
same image is refused at once and never touches the first one's staged set or the `.partial` it
installs into (one without `--replace` of an image that exists only looks, and is not refused).
An install whose `wtl` was killed can leave its QEMU running (it has its own session): while
`runs/build-<image>/qemu.pid` names a live QEMU called `wtl-build-<image>`, the next
`build-image` of that image refuses and names the pid to end.
Under the exclusive lock the image's users are scanned again: a lab that is not one of those
confirmed at the start (built on the old image during the install) refuses the swap. With
`--delete-labs` the confirmed labs are deleted then, copies before their originals, and none
unless every one of them could be locked and none runs (a lab that is locked or runs refuses
the swap too); once they are all locked the image's users are scanned once more, and a lab that
reads from the image and is not among them (a thin copy a `copy-thin` finished in between)
refuses the swap, nothing deleted. A refused swap (exit 2) keeps the staged install (`swap.json` `ready`) and says so: the
same `wtl build-image ... --replace` again swaps it in without installing again (an incomplete
set, or one for other `--updates` / `--computer-name`, is installed again; a `wtl build-image`
without `--replace` only says it is there). The swap writes `swap.json` `state: swapping`, then
renames the staged UEFI variables (or deletes the old ones when the new image has none), the
metadata and the image last into place, then deletes `swap.json`. A swap that a killed `wtl`
left half way is finished, under the exclusive lock, by the next `wtl build-image` of that
image or `wtl build` / `rebuild` on it (a staged file that is gone must be the one in place,
by its device and inode, else it stops and changes nothing). A `wtl build-image --replace`
that finishes such a swap, of an install for its own OS, `--updates` and `--computer-name`
(rerunning the command that was killed), reports the image built and installs nothing; for
other options it says so and installs again.

## Lab modes and names

A lab with one `role: "dc"` machine is an **AD lab**: that machine becomes the DC of a new
forest, the others join it, `users` are domain users. A lab without one is a **workgroup**:
no domain, `users` are local accounts on every machine. One workgroup machine needs no lab
LAN (it gets only QEMU user-mode NAT); every other lab has the lab LAN below.

The run file's `lab` is a name (`labs/<name>.json` in the home, else the built-in lab) or a
path relative to the run file. The lab's **state name** (`<state_dir>/<name>/`, VM names
`lab-<name>-<machine>`) is the lab's `name` field, else the lab name for a named lab, else the
file name plus an
FNV-1a hash of the lab file's absolute path (`lab-3f9a1c2b`), so labs from different
projects never collide.

`--lab ARG` takes a state name (what `wtl list` shows: a lab or a thin copy), a lab file's
name (`labs/NAME.json`, a built-in lab) or the path of a lab `.json`; `--config FILE` (start,
stop, status, exec, test) the lab its run file names. A name is looked up the same way
everywhere (`--lab`, a run file's `lab`, `wtl test --lab`): a thin copy, a lab file, else a
built lab's state name. A name that is both a thin copy and a lab file is refused, naming both.
`0-state.json` records the lab file of a lab built from one, so every name `wtl list` shows
works, a hashed state name (`lab-3f9a1c2b`) or a lab's `name` field included.

A new lab's name (`copy-thin --name`) is `A-Z a-z 0-9 . _ -`, not starting with `.`, and
must not be the name of a lab folder, a lab file or a built-in lab; `wtl build` refuses a name
a thin copy has. Nothing is ever overwritten. Names starting with `+` are `wtl`'s own
(`<state_dir>/+wtl/`) and are skipped wherever labs are listed.

Every time is a whole number with a unit, `30s`, `15m`, `2h`, `30d` (`--expires` also
`never`); a bare number is an error, except in the 0.8.0 forms, in their old unit.

## Building a lab

`wtl build --lab LAB` makes the lab's **saved state**: `labs/state/<lab>/<machine>-0.qcow2`, a
qcow2 overlay per machine on its base image, built by booting those disks themselves:

1. Each machine gets a control disc (`<machine>.iso`, label `WTL_LAB`, drive D:) with
   `LAB\lab.ps1`, `LAB\labsvc.ps1` and `LAB\lab.json` (below). The agent finds it at logon
   and dot-sources `lab.ps1`.
2. AD, the DC: set the local Administrator password (`admin_password`; it becomes the domain
   Administrator's); rename to the machine name + reboot; static IP; AD DS + new forest +
   reboot; create the groups and users; install its own roles/features/setup inline (it is
   already the domain Administrator) — e.g. `dhcp`; `LAB_DC_READY`; register the SYSTEM worker.
3. AD, the members (in parallel): static IP with the DC as DNS; register the SYSTEM worker;
   set the local Administrator password; wait for the DC; `Add-Computer -NewName <machine>`
   (join + rename, one reboot, retried for 20 min while the new DC finishes its first boot;
   an attempt that joined but failed the rename, e.g. "the directory service is busy", is
   detected from `Win32_ComputerSystem` and the rename is redone with `Rename-Computer`);
   autologon; `LAB_JOINED`; reboot. A member with roles/features/setup autologs on as the
   domain Administrator first (phase `configure`): install roles (`ad-cs`, `iis`, ...),
   features, then the setup scripts; switch autologon to its `logon` user; reboot. Then logged
   on as that user -> `LAB_CLIENT_READY`; `LAB_IDLE`.
3. Workgroup machines (in parallel): static IP on the lab LAN if there is one; register the
   SYSTEM worker; set the local Administrator password; create the lab's users as local
   accounts in their local groups (missing groups are created); rename to the machine name;
   a machine with roles/features/setup goes through the same `configure` phase as Administrator
   first; autologon as the machine's `logon` user (else Administrator); `LAB_JOINED`; reboot;
   logged on -> `LAB_CLIENT_READY`; `LAB_IDLE`.
4. The host powers every machine off with ACPI (members first, then the DC; a second press
   after 60 s if a user session delays it), keeps each UEFI machine's variables as its saved
   ones (`<machine>-0-OVMF_VARS.fd`), marks each machine clean (`<machine>.clean`) and writes
   `0-state.json` (`lab`, `built_at`, `machines`, `id`: random, made with the saved state,
   `lab_file`: the lab file it was built from, `guest`: what the baked guest scripts can do,
   `["step-env"]` = the SYSTEM worker sets the run's vars; a run with vars on a lab without it
   warns; `note`: `wtl set --note`). A lab built by an older `wtl` gets its `id` the first time
   one is needed.

The guest keeps its progress in `C:\WTL\lab-state.json` (`phase`: new, promoted, ready,
joined, configure), so every reboot continues where it stopped. Roles, features and setup
scripts (below) are applied here and are part of the saved state. `--timeout` (default 2h)
counts from when the base images exist. A lab that is built already is left alone (exit 0);
what an unfinished build left behind is deleted first.

`wtl rebuild --lab LAB` refuses a thin copy, a running lab, and (without `--delete-copies`) a
lab that thin copies read from. It deletes the lab's disks, UEFI variables, markers, discs,
`0-state.json` and 0.8.0 `frozen/` folder, keeps `runs/` and the base images, and builds it
again. `wtl delete --lab LAB` refuses a running lab and (without `--delete-copies`) one that
copies read from, and deletes its whole folder, results included; then every `frozen/` folder
no disk reads from any more. `--delete-copies` deletes those copies first, and refuses if one
of them runs. `delete --lab` also takes an original or a copy whose lab file is gone (or no
longer builds a lab of that name), which `wtl list` still shows: it warns and deletes what is
left, refusing while it runs (`wtl stop` cannot open it either, so the refusal names the
QEMU pids to end; so does `--delete-copies` for a copy that runs). The 0.8.0 `wtl rm ENV` and `wtl rebuild LAB` stop a running lab
hard, as 0.8.0 did; the `wtl delete --lab` / `wtl rebuild --lab` their deprecation line prints
refuse it instead.

## Saved state

A lab has two layers per machine `<vm>` (`FW` = `OVMF_VARS` on an x64 UEFI machine,
`AAVMF_VARS` on arm64; a BIOS machine has no variables file):

| file in `<state_dir>/<lab>/` | what it is |
|---|---|
| `<vm>-0.qcow2` | the **saved state** disk. An original's is backed by `images/<base>.qcow2`; a thin copy's by its original's `<vm>-0.qcow2`; a 0.8.0 copy's by a hard link in its lab's `frozen/` |
| `<vm>.qcow2` | the **unsaved changes**, an overlay backed by `<vm>-0.qcow2`. The lab has unsaved changes while any of these exists |
| `<vm>-0-FW.fd` | the saved UEFI variables, part of the saved state |
| `<vm>-FW.fd` | the current UEFI variables (what QEMU gets), made from the saved ones when missing |
| `<vm>.clean` | the machine's last stop was clean (`wtl` saw Windows power off); deleted at boot |

So the saved state is what `wtl build`, `wtl copy-thin` or the last `wtl save` made, and is
only read while the lab runs. Every boot runs on the unsaved changes: `start` and `test` make
an empty `<vm>.qcow2` on the saved disk when there is none, so a lab that was started once has
unsaved changes (booting Windows changes the disk) until `save` or `reset`.

- **Running** (a machine): its `<vm>.pid` names a live process, the process is its QEMU
  (Linux: `/proc/<pid>/cmdline` holds `lab-<name>-<vm>`; elsewhere a live pid is enough), and
  its QMP status is not `shutdown`. QEMU runs with `-no-shutdown`: a guest that powered off
  leaves its QEMU in status `shutdown`, which `wtl` then ends, writing `<vm>.clean`. Whether a
  lab runs is decided by its QEMU processes, never by a lock.
- **Cleanly stopped**: every machine is off and has no overlay, or has `<vm>.clean`. Not after
  `stop --kill`, nor when QEMU ended any other way. `save` and `copy-thin` refuse an unclean
  lab ("start and stop it, or reset"). A 0.8.0 lab with an overlay and no marker is not clean.
- A lab built by 0.8.0 has only `<vm>-FW.fd`: on first use it is copied to `<vm>-0-FW.fd`.

What a disk reads from is always read from its own qcow2 header (`src/layers.rs`: offset 8, a
u64 big-endian offset of the backing file name; offset 16, its u32 length), never by asking
QEMU (a running lab's disks are locked) and never worked out from file names. A disk's
**chain** is the disk and its backing files, down to the base image. A lab **depends on** a
file when the file (by path, or the same device and inode: a hard link) is in the chain of any
qcow2 under the lab's folder, `frozen/` included. Before a disk is deleted or replaced (delete,
rebuild, save, build-image `--replace`), every qcow2 under every lab folder and `+wtl/tmp/` is
scanned, and other labs that depend on it are listed and the command refused.

### The commands

- `start`: never builds ("run wtl build --lab ..."). Machines that run are left alone; with
  `--mount` or `--show`, a running machine booted with other mounts or display
  (`<vm>.boot.json`) is refused. Each other machine: overlay and current variables made when
  missing, `.clean` deleted, old mount and exec discs deleted, booted with its mounts and the
  exec drive: `--mount` goes on every machine; `--config` puts the run file's mounts only on the
  machines that have steps, as `wtl test` does (the steps do not run). The DC first, waiting for
  `LAB_DC_READY`, then each member's `AGENT_START` and `LAB_CLIENT_READY`, without
  power-cycling anything. `--timeout` default: 30m, times 6 when a machine to boot is emulated
  (3h; it says so); the 0.8.0 `wtl up` keeps its own: `--timeout-min`, else the run file's
  `timeout_min`, else 120 minutes. Mounts are not remembered. Then the evaluation warnings
  ([Evaluation editions](#evaluation-editions)).
- `stop`: ACPI power-off of the members, in parallel, sent again after 60 s, for up to 6
  minutes (times 6 when emulated). A machine that does not power off stops the command:
  nothing else is touched, the DC keeps running, exit 1, and it names the machine and `--kill`.
  Then the DC the same way. Each machine that powered off gets `<vm>.clean`; the LAN hub stops
  when all are off. `--kill` cuts the power (QMP `quit`, else SIGTERM; a QEMU that has not ended
  60 s later, or 5 s later when its monitor did not answer within 10 s, is killed) and writes no
  `.clean`. Both keep the unsaved changes.
- `reset`: hard stop, then delete the overlays, the current variables, `<vm>.boot.json` and the
  mount and exec discs: the lab is back at its saved state, off. (0.8.0 deleted only the
  overlays.) On a copy whose rename failed, or is still `pending` because its `wtl` was killed,
  it also goes back to the source's names ([Renames](#renames)).
- `save` (refused on an original that thin copies read from, without `--delete-copies`): a
  running lab is shut down first as `stop` does, saying so; when a machine does not power off,
  the save stops with exit 1 before touching any disk. No overlay: "nothing to save", exit 0.
  Then, for each machine with an overlay, its overlay and saved disk are merged into one new
  saved disk on the same backing file (an original's base image, a copy's original, a 0.8.0
  copy's `frozen/` link), and its current variables (else the saved ones) become the new saved
  ones. The lab stays off.
- `copy-thin`: see [Thin copies](#thin-copies).
- `list` (and `--json`): per lab NAME, ORIGINAL (a copy's), STATE (`running` / `off`), CHANGES
  (`none`; `unsaved`, which a running lab always shows; `unsaved, unclean` only for a lab that
  is off and was not stopped cleanly), SIZE, EXPIRES ([Expiry](#expiry)) and NOTE (with
  `[evaluation ends YYYY-MM-DD]` first when a machine reported one).
- `status`: the lab (a copy: its original, what it was copied from, its own id), its note,
  `built <time> (id <id>)` with the original's 0-state id (a copy: `built <time>`) and its
  state, a copy's renames and expiry, a line per machine, its copies and the last test.
  `--json` has the fields of `list --json` and more.

Merging happens only on staged copies, never on a lab's own files and never touching another
lab's disks (`src/layers.rs`, `flatten`): the lowest layer above the target backing file is
copied (it keeps its backing); each higher layer is copied, pointed at the staged file with
`qemu-img rebase -u` and written into it with `qemu-img commit`. No layers: `qemu-img create
-b <backing>`. Before staging, the allocated bytes of every file that is copied, summed over
all machines, must be free in the state folder, else nothing is changed.

### +wtl: locks, journal, staging

`<state_dir>/+wtl/` (a name no lab can have) holds `wtl`'s own files, on the same file system
as the labs, so files move into place with `rename()`:

    +wtl/locks/<lab>.saved     lock on the lab's saved state (-0 disks, saved variables)
    +wtl/locks/<lab>.live      lock on what runs (overlays, current variables, discs, QEMU)
    +wtl/locks/image-<image>.lock   lock on a base image ([The swap](#the-swap))
    +wtl/journal/<lab>.json    a save that is swapping files in
    +wtl/tmp/<op>-<lab>-<rand>/   staging: save-, copy-, throwaway-; owner.json = {pid, lab, op}

**Locks** (`src/lock.rs`) are OS file locks (`File::try_lock`, `try_lock_shared`), held while
the command runs, so a killed `wtl` never leaves one behind. A lock is never waited for: a
command that cannot have it fails at once and names the holder, which an exclusive holder
writes into the file (`wtl save (pid 123)`).

| command | saved | live | other labs |
|---|---|---|---|
| build, rebuild | exclusive | exclusive | the copies `--delete-copies` deletes: both exclusive; each base image the lab is made on: its image lock shared, for the build |
| delete | exclusive | exclusive | the copies `--delete-copies` deletes: both exclusive |
| save | exclusive | exclusive | a copy's original: saved shared |
| copy-thin | shared | exclusive (it may stop the lab) | the source's original: saved shared; the new name: both exclusive |
| start, test | - | exclusive | a copy's original: saved shared |
| stop, reset, set | - | exclusive | |
| test --throwaway | shared | - | the source's original: saved shared |
| exec | - | shared | |
| deleting a lab (expiry, build-image `--delete-labs`) | exclusive | exclusive | |
| build-image | - | - | its image: the build-image lock exclusive, for the whole run; the image lock exclusive, for the swap |

A command that finds an interrupted save of a lab it does not hold exclusively (Recovery,
below) takes that lab's saved state exclusive for the moment it finishes it.

`wtl exec` also locks two empty files in the lab's folder (the system's file locks, gone with
the process): `<vm>.exec.lock`, exclusive, while it changes the machine's discs, and
`<vm>.exec.busy`, shared, while its program runs ([wtl exec](#wtl-exec)).

**Save, step by step:** stage every machine's merged disk and variables in
`+wtl/tmp/save-<lab>-<rand>/`, flushed; write `+wtl/journal/<lab>.json` (`lab`, `tmp`, and per
machine `vm`, `staged_disk`, `disk`, `overlay`, `staged_vars`, `saved_vars`, `cur_vars`,
`staged_disk_stamp`, `staged_vars_stamp`) as a
new file renamed into place, then flush the folder; per machine move the old saved disk and
variables aside into the staging folder and the staged ones into place; delete the overlays;
copy the new saved variables over the current ones; delete the journal and the staging folder.
A failure before the journal leaves the lab as it was.

**Recovery**: build, rebuild, delete, start, stop, reset, save, copy-thin (on its source) and
test (every mode) first, and every command that locks a copy's original first on that
original: roll a journal forward, under the saved state's exclusive lock (the command's own,
or taken for the moment, so it is refused while a copy-thin or a throwaway test reads the saved
state), then delete every `+wtl/tmp/` folder whose owner is dead and that no journal names (one
without `owner.json` when older than a minute), hard-stopping any QEMU started from it. Rolling
forward first checks every staged file: one that is gone must be the file now in place (the
journal keeps each staged file's device, inode and length, `staged_disk_stamp` /
`staged_vars_stamp`), so repeating it is safe; a staged file that is lost is refused loudly,
nothing more is changed and the unsaved changes are kept (deleting the journal gives that save
up). So after a killed `save` the lab is in its old or its new state, never a mix of disks or
variables; a killed `copy-thin` leaves no lab.

`WTL_TEST_CRASH_AT` makes `wtl` exit 99 at `save:staged`, `save:journal`,
`save:swapped-disk-<vm>`, `save:swapped-<vm>`, `copy:staged`, `copy:before-rename`,
`copy:rename-pending`, `image:ready`, `image:journal`, `image:swapped-vars`,
`image:swapped-json` or `image:swapped-image` (the crash tests);
`WTL_TEST_WAIT_AT=image:ready=FILE` holds a `build-image` just before it takes the image's lock
for the swap, `image:rescanned=FILE` (`--delete-labs`) just before it locks the labs to delete.

## Thin copies

`wtl copy-thin --lab SRC [--name N] [--note TEXT] [--expires 30d|never] [--rename-machine
KEY=NAME]...` makes a new lab from SRC's current state, its unsaved changes included, as the
new lab's saved state. SRC keeps its saved state and its unsaved changes (one without unsaved
changes stays without). The new lab is `N`, else the original's name plus 4 random `a-z0-9`
(`office-k7q3`); stdout gets only its name, stderr when it expires.

A thin copy stores only changed blocks: each machine's `<vm>-0.qcow2` is backed directly by its
**original's** `<vm>-0.qcow2`, also when SRC is itself a copy, so a copy never depends on
another copy. Per machine:

| copy-thin from | the new `<vm>-0.qcow2` holds | backed by |
|---|---|---|
| an original | its unsaved changes (none: empty) | the original's `<vm>-0.qcow2` |
| a thin copy | its saved state + unsaved changes | the original's `<vm>-0.qcow2` |
| a 0.8.0 copy | its saved state + unsaved changes | the original's `<vm>-0.qcow2` while its `frozen/` link is that very file (same inode), else the link |

The original is the lab whose folder holds the file just above the base image in the
machine's chain (`env.json` `lab`); all machines must have the same one.

Steps: check the name and `--rename-machine` (before anything is made); refuse a SRC whose
rename failed (or is still `pending`); stop SRC if it runs,
saying so (a machine that does not power off: exit 1, nothing made, SRC untouched); refuse an
unclean SRC; check free space; build the lab in `+wtl/tmp/copy-<name>-<rand>/`: per machine the
merged disk and the saved variables (SRC's current, else its saved), a `0-state.json` (SRC's,
with the new `lab` and `id`, no `lab_file`, no `note`) and `env.json`; then rename the folder to
`<state_dir>/<name>` (refused if that exists). SRC stays off. A copy of a lab with a LAN gets a
lab LAN port of its own, free and not used by any lab or copy of the home (47100-47999): its
private LAN is its own, while the machines keep the lab's names, domain, IPs and CA. Its VMs
are `lab-<copy>-<machine>`.

`env.json` (format 2), written as a new file renamed over the old one:

| key | meaning |
|---|---|
| `format` | `2` (absent in a 0.8.0 copy) |
| `lab` | the original's state name |
| `lab_file` | the lab file (absolute) |
| `id` | 8 random hex digits, made with the copy |
| `note` | `--note` / `wtl set --note` |
| `created_at` | local time, `YYYY-MM-DD HH:MM` |
| `lan_port` | its lab LAN port (a lab with a `network`) |
| `parent` | what it was copied from (a lab or a copy) |
| `hostnames` | machines whose computer name differs from the lab file's: key -> name (inherited by its copies) |
| `renamed`, `rename_state`, `rename_from` | its own renames ([Renames](#renames)) |
| `expires` | idle time before it expires (`30d`, the default) or `never`; absent = never (a 0.8.0 copy, kept absent) |
| `last_used` | when it was last used (RFC 3339, UTC) |
| `expiry_warned_at` | when `wtl` warned that it expired (RFC 3339, UTC) |
| `zero_id`, `frozen` | 0.8.0 copies only: the lab's 0 state it was made from, and the folder of its hard links |

A copy made through the 0.8.0 `--new` gets `expires: never`.

An original's saved state never changes while copies depend on it: `rebuild`, `delete` and
`save` of that original list them and refuse, and `--delete-copies` deletes them first (refused
while one runs). `rebuild` of a copy is an error (`wtl delete` it and `copy-thin` again). A copy
is a lab like any other: `start`, `exec`, `stop`, `save`, `reset`, `test`, `set`, `status`,
`delete` and `copy-thin` take its name.

**0.8.0 copies** ("environments", `wtl up LAB --new`) keep working. Their `-0.qcow2` files are
backed by hard links of their lab's saved disks in `<lab state>/frozen/<0-state id>/`; the
links keep the data the copy needs, and a `frozen/` folder is deleted once no disk reads from
it. They do not expire.

### Expiry

Only thin copies expire, never originals: after `expires` without use, counted from
`last_used`. `start`, `exec`, `save`, `copy-thin`, `set` and `test` count as use (they set
`last_used` and clear `expiry_warned_at`); so does `wtl set --expires`.

`start`, `test` and `copy-thin` first look at every copy of the home. An expired copy not
warned about yet: a warning (saying whether it has unsaved changes, and from when it can be
deleted), and `expiry_warned_at` is set. An expired copy warned 7 days ago or more: deleted
with its unsaved changes, except the lab named in the command, a running lab, a lab another
`wtl` holds a lock on, one other labs read from, and when automatic deletion is off
(`"auto_delete_expired": false` in `wtl.json` or the user config, or `WTL_AUTO_DELETE=0`, the
variable winning). `list` never deletes; its EXPIRES column shows the date a copy expires,
`expired, not warned`, `deletable from <date>`, or `never` (`--expires never`, or a copy without
an expiry, made by 0.8.0); `-` for an original.

## Renames

A machine's Windows computer name (`hostname` on the control disc) is the lab file's `hostname`,
else its key; a thin copy can give machines other names: `copy-thin --rename-machine KEY=NAME`
(repeatable; the 0.8.0 `--rename` also takes `KEY`, which becomes `<KEY>-<the copy's suffix>`,
and `all`), checked up front (1-15 of `A-Z 0-9 -`, not only digits, unique, never truncated).
It works on a copy of any lab, also of a copy; the source's current computer names are the
names renamed from. env.json keeps `hostnames`, `renamed` (what this copy renamed itself),
`rename_from` (the names before, while the rename is pending or failed) and `rename_state`:
`pending`, `done` or `failed`.

The rename is one boot of the new copy on its unsaved changes (an overlay on its new saved
disks), with the exec drive, in tiers, each finished before the next boots: the DC (members
rename through it), the CA hosts (members get certificates from the CA under its new name),
the rest. Each machine's disc carries `rename`; the guest's Invoke-LabRename is driven by the
machine's actual state (its name, the phase), so every reboot continues:

- workgroup machine, member: `Rename-Computer` (members with the domain Administrator's
  credentials) as SYSTEM through the worker's `run` action, running `rename.ps1` from the
  control disc (2008 R2: WMI `Win32_ComputerSystem.Rename`; 2003: `rename.vbs`); a workgroup's
  autologon domain becomes the new name; one reboot.
- DC (its logon is the domain Administrator, so it does this itself): `netdom computername
  /add:` + `/makeprimary:`, reboot, `/remove:` the old name; DHCP authorized under the new name.
- a CA host (`rename.ca`): `Uninstall-AdcsCertificationAuthority` before the rename, then
  (`rename.admin`, phase `rename-admin`) a logon as the domain Administrator that installs the
  CA again with the build's `Install-LabAdCs -Again` (`-OverwriteExistingKey`,
  `-OverwriteExistingDatabase`, `-OverwriteExistingCAinDS`; templates and the auto-enrollment
  GPO as in the build), then back to the logon user; three reboots.
- afterwards: the IIS page written again; with an auto-enrolling CA, a member's machine
  certificates from the CA (`rename.ca_name`) are deleted and `certutil -pulse` requests them
  under the new name; when the CA was reinstalled, every member does that, and its logon user's
  certificates too (`reenroll_user`).
- the DC's disc lists the renamed members (`rename.peers`, old -> new): once each new name is in
  DNS it deletes the old A record and reports `LAB_DNS_CLEAN`.

Every machine with a `rename` reports `LAB_RENAMED machine= from= to=`; then all are shut down
cleanly and the copy is saved, so the new names are its saved state and `reset` keeps them.
This takes minutes. When the rename fails, `rename_state` is `failed` and the copy keeps
running for a look: `status`, `list`, `exec`, `start`, `stop`, `reset` and `delete` work on it;
`save`, `set`, `copy-thin` from it and `test` in it (every mode) refuse. `reset` goes back to the
source's names (`rename_from`), also for a rename left `pending` by a `wtl` that was killed
(`pending` is written once the copy's locks are held, so a reset, which needs the live lock,
never meets a rename that runs). A rename killed once its save had written its journal is
not undone: the journal says it is the rename's save, and finishing it (the next command on
the copy does) also sets `rename_state` to `done`, so the copy keeps the new names its saved
disks hold. Lab files keep their own names: `"on":
"CL1"`, `--on CL1` and `NAME/MACHINE` are keys; steps get `WTL_HOSTNAME` and `WTL_HOST_<KEY>`,
and a run file's `${WTL_HOST_<KEY>}` (in `run`, `args`, `mount`) is filled in once its lab is
known.

## A test

`wtl test --config CONFIG [--reset | --throwaway] [--lab L] [--wait 60s] [--timeout 2h]`: read
the run file (its `extends` chain merged, `${WTL_NAME}` replaced by the `vars`,
docs/CONFIG.md); `--lab` overrides its `lab`. It never builds. Without a flag it refuses a lab
with unsaved changes (a running lab always has them); `--reset` resets the lab first (as `wtl
reset`). Then: new overlays `<machine>.qcow2` on the saved disks, each machine's control disc
with `run` filled in (with the test's id), one mount disc per drive of the run for every
machine that has steps (`mount-<machine>-<letter>.iso`, label `WTL<LETTER>`, read-only), boot
all machines (DC first; each QEMU gets `-vnc 127.0.0.1:N,to=99`, takes the first free display
from N itself, and the host reads the port it bound with QMP `query-vnc`), wait for
`LAB_DC_READY` and every member's `LAB_CLIENT_READY`, then read the serial logs of all machines
that have steps, round-robin, until each sent `LAB_RUN_DONE`. A machine that powers itself off
while being waited for is reset; a member that does not log on within 5 min is reset (up to 3
times; domain autologon sometimes stops at the sign-in screen).

Each step is checked against its `expect_exit` (or `exit=running` with `keep_running`); a
step's `wait` is the step's own, else `--wait`, else the run file's, else 60s; `--timeout`
(else the run file's `timeout_min`, which is 60 when it sets none) covers the whole test. The
test's id (`run.id`, `WTL_RUN_ID`, its results folder) is `<YYYYmmdd-HHMMSS>-<the lab's id>`
(an original's 0-state id, a copy's own id); another test of the lab in the same second gets
`-2`, `-3`, ... The lab stays on with the run's mounts, so `wtl exec` can look closer. The
guest writes `C:\WTL\run\<test id>.done` once the steps ran, and never runs the steps of that
id again (a reboot of a machine that is still up), but still sets its mounts.

`--throwaway` runs in a temporary lab `+wtl/tmp/throwaway-<lab>-<rand>/` whose overlays sit
directly on the lab's saved disks, with a copy of the saved variables and a LAN port of its
own (VMs `lab-<lab>-t<4 hex>-<machine>`). It works while the lab runs; the lab's unsaved
changes are neither used nor touched, and a line says so. Afterwards its QEMUs are stopped hard
and the folder deleted; the results go to the lab's own `runs/test/`.

The mount limit, the same for `--mount` and a run file's mounts (no separate run-file cap):
per machine its CD-ROM slots less the control disc and the exec drive, 4 on x64 UEFI and
arm64, 2 on x64 BIOS and on 2003 / 2008 R2. Too many is an error before anything boots; `C`
and `D` are never mounted.

## Results

In the lab's folder (a throwaway test's go to the lab it copied):

    runs/test/<YYYYmmdd-HHMMSS>-<lab id>[-N]/   one test (its id: A test)
      result.json        status ok|failed|timeout|error, every step (machine, user, exit,
                         expect, duration), the vars used (a secret one as ***). Written
                         when the test starts (status running, no steps), again after each
                         step (still running), and at the end; each time whole (a temporary
                         file renamed over it). A test that breaks off (its time limit,
                         LAB_FAIL / ERROR, a VM gone, Ctrl-C, another error; also a boot
                         that fails while some machines run their steps) keeps the steps
                         that ended, as far as each guest sent, plus each step that started
                         and did not end, with exit "unfinished" and secs since its start. A
                         step run again (a reboot during the steps) is listed once: its last
                         run. status running at
                         the end: wtl itself was killed
      events.jsonl       one JSON object a line as things happen ("at", "event", ...):
                         test_start (with the planned steps), ready, step_start, step_end,
                         machine_done, guest (any other guest event while the steps run,
                         never OUTPUT chunks), test_end; see docs/CONFIG.md
      config.json        the run file
      <machine>/         stepN{out,err}.txt (written as the output comes, then decoded
                         again from the serial log at the end), serial.log, screen.png
    runs/exec/<YYYYmmdd-HHMMSS>-<id>/      one wtl exec
      stdout.txt, stderr.txt   its output, written as it arrives
      result.json        id, machine, as, program (a script's name), args, started_at, status
                         (running|ok|failed|timeout|cancelled|launchfail|error), exit (the
                         guest's), exit_code (the real code), wtl_exit (what wtl exec
                         returned), secs; while it runs, pid (of wtl exec) too
    last                 the newest test (a link, else a file naming it)
    <machine>-fail.png   the screen when a machine failed

The newest 20 tests are kept, plus the newest one whose status is not `ok` (nor `running`)
however old, and the newest 20 exec results, counted apart (and those of commands that still
run). Older ones are deleted after the current result is written, with a summary line. `wtl exec
--results DIR` writes its files to DIR instead, where nothing is ever deleted. 0.8.0 kept its
runs in `runs/<id>/`; they are left alone.

Apart from the lab's results, every command that changes something (`build`, `rebuild`,
`delete`, `start`, `stop`, `save`, `copy-thin`, `reset`, `set`, `test`, `exec`, `build-image`
and the 0.8.0 forms; not `list`, `status`, `doctor`, `home`, `init`, `check-iso`, `schema`,
`mcp`, `tool`) writes a job record, `<runs>/jobs/<id>/job.json` in the home's runs folder,
when it starts and when it ends; a test's or exec's names its result folder (`run_dir`). Its
fields and the lock that tells a running job from a lost one: [wtl mcp](#wtl-mcp). An error
writing it never changes what the command does or its exit code (one warning line).

## Exit codes

- `wtl test` (and the 0.8.0 `run`): 0 all steps passed, 1 a step failed, 2 lab error (bad
  config, `LAB_FAIL`, a VM exited, an `ERROR` event; a screenshot `<machine>-fail.png` is
  taken), 3 timeout.
- `wtl exec`: the command's exit code, 124 it ran past `--timeout` and was stopped, 125 `wtl
  exec` itself failed (a bad option, the lab not running, ...), 127 the program could not be
  started (`launchfail`), 130 Ctrl-C. On Linux and macOS only 0-255 pass, so any other code is
  1 there (never 0); the real code is printed and in `result.json`. `msiexec` returns 3010 for
  "done, restart needed": `wtl` does not take that as success; a run file step says
  `"expect_exit": 3010`.
- `wtl stop`, `wtl save`, `wtl copy-thin`: 1 when a machine did not power off in time.
- `wtl build-image`: 2 error, 3 timeout. `wtl doctor`: 1 when the host can run no OS it has an
  ISO for. `wtl tool ...`: 64 for a usage error.
- Every other error, a usage error included: 2.

## wtl exec

`wtl exec --lab LAB [--on MACHINE] --run PROGRAM [--args "..."] [--as WHO] [--timeout 10m]
[--no-refresh] [--results DIR]`, with `--powershell TEXT` or `--powershell-file FILE` in place of
`--run` and `--args`, runs one command on a machine that is up (`--on` is not needed when the lab
has one machine; `--config FILE` instead of `--lab` also sets the run's vars). The host can
reach a booted guest only through its discs, so `start` and `test` give every machine (not
the 2003 / 2008 R2 ones, whose guest scripts take no requests) one more CD drive after its
mount drives, the **exec drive**, with a disc labelled `WTLEXEC` (`<machine>.exec-0.iso`) whose
`WTLEXEC.JSON` is `{"id": ""}`, and set `exec: true` on its control disc. Where the CD-ROM
slots run out (legacy IDE: 4 in all, q35: 6) the drive is left out with a warning.
`<machine>.exec.json` in the state folder records the disc in the exec drive and, per mounted
drive, its letter, host folder, disc and a fingerprint of the folder (each file's path, size
and modification time).

lab.ps1, once its steps are done (or at once on `start`), does not return to the agent: it
sends `LAB_EXEC_READY many=1` and polls the CD drives every half second for a `WTLEXEC.JSON`
with a new id (the one in the drive when it starts, e.g. after a reboot, is not run again), also
while commands run. `wtl exec`:

1. checks the VM runs and has an exec drive; waits for `LAB_EXEC_READY` after the machine's last
   `AGENT_START`; then waits for its turn, the exclusive lock on `<machine>.exec.lock` (the exec
   drive holds one request);
2. unless `--no-refresh`, for each mounted drive whose folder's fingerprint changed: writes a
   new disc (`mount-<machine>-<L>.<id>.iso`) and puts it in that drive with QMP
   `blockdev-change-medium` (the drive found with `query-block` by the disc it holds; `force`
   if the guest locked the tray); the old disc file is deleted, a disc in use is never
   overwritten. A program that runs may read from the drive, so this waits (saying so) for the
   exclusive lock on `<machine>.exec.busy`, which every `wtl exec` holds shared while its
   program runs; the turn is given back meanwhile, so commands with nothing to refresh go on;
3. writes the request on a new exec disc (`<machine>.exec-<id>.iso`) and puts it in the exec
   drive: `{"id", "path", "args", "as_": "logon|system|user", "user", "password", "timeout",
   "letters": [every mounted drive], "env": {the run's vars, WTL_ENVIRONMENT, ..., WTL_HOST_*}}`
   (ASCII; `path` with `\` for a drive path; `args` the `--args` string, unchanged), for a
   script with `"script"`, its text, and `"at"`, the root of the first mounted drive; at most
   2,000,000 bytes, since Windows PowerShell reads no longer JSON;
4. follows the serial log: `LAB_EXEC_START` within 120 s (else an empty request goes back in,
   so the command is not run later), when it gives its turn to the next; then `OUTPUT
   stream=x<id>out|x<id>err` chunks written to its stdout / stderr as they come, and to
   `runs/exec/<id>/` (or `--results DIR`), then `LAB_EXEC_DONE`.

No two discs have the same volume descriptors: `mkiso.rs` puts 16 random characters in the
application-use bytes 884-899 of both. Windows tells one disc from the next by them, and reads
one whose descriptors it knows from its cache: of two discs written in the same second with files
of the same size it would never see the second.

A wait for the turn or for the drives ends after an hour, with exit 125. A guest started by wtl
0.11.0 or older sends `LAB_EXEC_READY` without `many=1`: it takes no script and one program at a
time, so `wtl exec` keeps its turn until the program ended.

The guest asks the SYSTEM worker to assign each drive letter again (`mount`; a CD-ROM keeps its
letter when its disc changes, so this is a check), then runs the command as a step runs: `logon`
in its own session, `system` and `user` through the worker, whose request it writes itself so it
can send the output files' new bytes every 250 ms while it waits (up to 8 MiB per stream). A
script is written to `C:\WTL\run\exec-<id>.ps1`, deleted at its end, and run by
`exec-runner.ps1` there: in `at`, output in UTF-8, `$ErrorActionPreference` `Stop`; an error
that ends it goes to stderr and is exit 1, else its exit code is that of its last program (0
without one). At `timeout` the command is stopped with everything it started. Ctrl-C in `wtl
exec` puts `{"id": "<id>c", "cancel": "<id>"}` in the exec drive: the guest says
`LAB_EXEC_CANCEL`, stops the command and ends it with `exit=cancelled`.
Exit codes: [Exit codes](#exit-codes).

**The worker's age.** `labsvc.ps1` is baked into a lab when it is built, `lab.ps1` comes with
every boot's control disc. The worker of wtl 0.11.0 and older runs one program at a time, stops
none when asked, and starts none after one it left running. So before it first needs the worker,
lab.ps1 compares `C:\WTL\svc\worker.ps1`, which a worker writes of itself as it starts, with the
`labsvc.ps1` on the control disc; where they differ it has the baked worker start that one
(`-Queue C:\WTL\svc2 -Detach`) and talks to it for the rest of the boot. If that fails, the baked
worker stays, one phase line says why, and a `system` / `user` command cannot be stopped early.

## wtl mcp

An MCP server ([docs/MCP.md](docs/MCP.md)) in `src/mcp.rs` and `src/mcp/`, std only: a small
HTTP/1.1 server (one endpoint, `/mcp`; POST, JSON answers, keep-alive, chunked bodies, at most
4 MiB, 64 connections) or `--stdio` (a line per message, each request on its own thread).
Every request is classified on its own: `params._meta["io.modelcontextprotocol/protocolVersion"]`
makes it modern (2026-07-28: the headers must mirror the body, results carry
`resultType` and `_meta` serverInfo, list results `ttlMs`/`cacheScope`, errors their HTTP
status), anything else legacy (the version from `initialize` or `MCP-Protocol-Version`; JSON-RPC
errors with 200). There are no sessions: the jobs are the only state.

A tool that runs a command builds its argv from its parameter table (`--flag=value`, so a value
is never an option) and starts `<this program> ARGS` as a job, stdin null, stdout and stderr to
`<runs>/jobs/<id>/stdout.txt|stderr.txt` (files, not pipes: QEMU outlives `wtl start`).
A job is the leader of its own process group (`sys::new_group`; Windows:
CREATE_NEW_PROCESS_GROUP), so the server's Ctrl-C does not reach it. A thread polls it
(`try_wait`, 100 ms) and wakes the calls waiting on it; `cancel_job` sends SIGTERM to the group
(wtl stops as on Ctrl-C, its `wtl build-image` children too) or SIGKILL (`force`); Windows:
CTRL_BREAK_EVENT to the group, TerminateProcess without a console or with `force`. Access: the peer must be loopback or in `--allow` (checked on accept); an `Origin`
must be this host (403), and with a loopback bind so must `Host` (`localhost` itself, a loopback
address, the bound one). A request must arrive whole within 120 s; a batch holds at most 100
messages. QEMU's user networking takes a guest's 10.0.2.2 to the host's 127.0.0.1, so a lab
machine passes the loopback check: HTTP without a token is open to the labs' programs.

**Job records** (`src/jobrec.rs`). A job's id is its folder `<runs>/jobs/<YYYYmmdd-HHMMSS>-<pid>`
(made with `create_dir`; `-2`, `-3`... when it exists), so ids are unique across processes and
sort by time. In it:

- `job.json`, always replaced whole (a temporary file, synced, renamed over it): `format` 1,
  `id`, `argv` (as typed, 0.8.0 forms too), `command`, `cwd`, `home`, `source`
  (`terminal|mcp`), `tool`, `parent`, `pid`, `lab`, `config`, `image` (as given, not
  resolved), `started`, `state` (`running|done|failed|cancelled`), `ended`, `seconds`,
  `exit_code`, `cancelled`, `stdout`, `stderr`, `run_dir` (and `panicked: true` when a panic
  unwound out of the command);
- `job.lock`, empty, held exclusive by the command's process for its life. A reader that sees
  `running` probes it with a shared `try_lock` on a read-only handle (`jobrec::lock_state`:
  held, free or unknown). Free means the process ended without writing its end (killed,
  `WTL_TEST_CRASH_AT`, power loss), reported as `lost` (never written). Unknown (it cannot be
  opened or locked) is reported as `lost` too, but prune skips the record and `cancel_job`
  refuses it. The OS drops the lock with the process, so there is no pid-reuse problem; files
  are opened close-on-exec / non-inheritable, so QEMU and the LAN hub do not keep it. A probe
  holds the lock for a moment, so the exclusive takers (`begin`, `finish_reaped`) try again
  for up to 2 s (every 25 ms) before they give up;
- `stdout.txt`, `stderr.txt`: a job of `wtl mcp`.

`cli::main` calls `jobrec::begin` before the dispatch and `finish(code)` before
`process::exit` (Drop runs only on a panic: `failed`). `state` is `cancelled` when wtl gave up
on a Ctrl-C / SIGTERM (`jobrec::mark_cancelled`: exec's cancel paths, serialwait's
`Interrupted`, the runner's `interrupted`) or the flag `sys::interrupted()` is still set; the
exit code alone decides nothing (`wtl exec` passes a program's own 130 on). Else `done` for 0,
`failed` for the rest. A command that never installs the Ctrl-C handler (`stop`, `save`, ...)
dies of a SIGTERM and writes no end; `cancel_job` records it (below). `begin` reads and clears
`WTL_JOB_DIR`, `WTL_JOB_TOOL`, `WTL_JOB_PARENT` and `WTL_JOB_SOURCE` (still one thread) and
sets `WTL_JOB_PARENT=<id>` and `WTL_JOB_SOURCE=<its source>`, so a `wtl build-image` that
`wtl build` starts records its parent and source and nothing it starts takes the record over.
`WTL_JOB_DIR` is taken only when it looks like `<something>/jobs/<id>`; `WTL_JOB_SOURCE` only
when it is `mcp` (else `terminal`). `job.json` is written with `envs::write_atomic`, whose
rename is tried again (10 times, 50 ms apart) on a Windows sharing violation or access denied
(a reader that opened it without delete sharing); on failure the temporary file is deleted. `wtl test` (`new_run_dir`) and `wtl exec` (its `runs/exec/<id>/`) report their
folder into `run_dir` with `jobrec::set_run_dir`.

`Jobs::start` makes the folder, `stdout.txt` / `stderr.txt` and the first `job.json`
(`source: mcp`, `tool`, `pid: null`, `running`; a reader gives it 60 s to take the lock
before calling it lost), then spawns the child with `WTL_JOB_DIR` and `WTL_JOB_TOOL`; the
child's `begin` locks and rewrites it with its pid, keeping id, tool, start and files. Once the
reaper sees the child end, the server takes the lock exclusive (`finish_reaped`, tried for up
to 2 s) and writes the real end where the record still says running, has no exit code
(killed, crashed, panicked) or lacks a cancel the server sent. `list_jobs` merges every record (skipping unreadable ones)
with the server's own jobs, whose in-memory state wins; newest first by `started`, at most 200,
filters `lab`, `state`, `source`, `include_children` (default false: no record with a
`parent`). `job_status` of a job another process runs rereads its record and probes its lock
every 500 ms. `cancel_job` of such a job requires its lock to be held (the pid is still that
process; an unknown lock is refused): `sys::terminate(pid)` (`kill_hard` with `force`); on
Windows only with `force`, as it is TerminateProcess there. Once it signalled, it polls the
lock for up to 10 s (or the call's `wait`, when longer), then `jobrec::finish_signalled` writes
`cancelled` with the signal's exit code (143 SIGTERM, 137 SIGKILL, 1 on Windows) if the record
still says running, or upgrades the end another server's reaper wrote with that code. A job
that has ended or is lost is not signalled and its record is left alone. A server's own job
whose record says cancelled once it ended is shown cancelled (another server cancelled it).

Retention: `wtl mcp` at startup and `begin` at most once an hour (the mtime of
`<runs>/jobs/.pruned`) delete the records ended (lost: started) more than 14 days ago, then
the oldest beyond 1000, never one whose lock is held. The `<runs>/mcp/<stamp>-<pid>/` folders of
older versions are deleted 14 days after that server started once its pid is gone.

## The control disc's lab.json

Pure ASCII (PowerShell 4 reads it without a BOM), one per machine:

```json
{
 "fmt": "multi", "mode": "domain|workgroup", "role": "dc|member", "machine": "CL1", "hostname": "CL1",
 "lan": true, "ip": "10.77.30.20", "prefix": 24, "dc_ip": "10.77.30.10", "lan_mac": "52:54:00:4c:41:11",
 "domain": "lab.local", "netbios": "LAB", "admin_password": "...",
 "users": [{"name": "student1", "password": "...", "groups": ["Students"]}],
 "logon_user": "student1", "logon_password": "...",
 "shutdown_when_ready": false,
 "roles": ["ad-cs", "iis"], "features": ["Telnet-Client"],
 "ad_cs": {"ca_name": "LAB-ROOT-CA", "key_length": 2048, "validity_years": 5, "autoenroll": true},
 "dhcp": {"start": "10.77.30.100", "end": "10.77.30.199", "mask": "255.255.255.0", "router": "10.77.30.10"},
 "iis": {"site_path": "C:\\inetpub\\wwwroot"},
 "setup": [{"file": "setup/x.ps1", "args": "", "as_": "system|user", "user": "", "password": ""}],
 "run": null | {
   "id": "20261124-101500-4b91d07c",
   "mounts": [{"host": "/abs/host/path", "letter": "X"}],
   "steps": [{"n": 1, "as_": "system|logon|user", "user": "", "password": "",
              "path": "X:\\setup.bat", "args": "", "keep_running": false, "wait": 120}],
   "wait": 120,
   "env": {"WTL_OS": "2019", "WTL_ENVIRONMENT": "school-k7q3", "WTL_ENVIRONMENT_ID": "4b91d07c",
           "WTL_MACHINE": "CL1", "WTL_RUN_ID": "20261124-101500-4b91d07c"} },
 "exec": true,
 "rename": null | {"from": "CL1", "to": "CL1-EXP42", "ca": false, "ca_name": "LAB-ROOT-CA", "admin": false,
                   "dhcp": false, "iis_site_path": "", "reenroll": true, "reenroll_user": false,
                   "peers": {"CL1": "CL1-EXP42"}}
}
```

In workgroup mode `domain`, `netbios` and `dc_ip` are empty; `lan` is false (and `ip`
empty) for a machine without a lab LAN. `run` is set for `wtl test` on machines that have
steps, and for `wtl start` on machines with mounts (`steps` empty, `id` empty: lab.ps1 assigns
the drive letters and sends `LAB_RUN_DONE steps=0`). `as_` is resolved per machine: a step `as`
the machine's own logon user, or with no `as`, is `logon` (its desktop session); another lab
user is `user` with that user's password (started by the SYSTEM worker with `LogonUser` +
`CreateProcessAsUser`, as `NETBIOS\user` in AD mode and `.\user` in a workgroup; no desktop);
`system` is the SYSTEM worker. `run.env` is the run's vars with their values (secrets too):
lab.ps1 sets them in its own process for the `logon` steps and sends them with every request to
the SYSTEM worker, which sets them for `system` steps and merges them into the user's
environment block for `user` steps. lab.ps1 (lab.vbs) comes from the control disc on every
boot, but the worker and the agent are baked into the saved state, so lab.ps1 must work with an
older worker (it ignores `env`). `wtl` adds `WTL_ENVIRONMENT` (the lab's name, a copy's own),
`WTL_ENVIRONMENT_ID` (its id), `WTL_MACHINE`, `WTL_RUN_ID` (the test's id, `<time>-<that id>`,
`-2`, `-3` for another test in the same second),
`WTL_HOSTNAME` and `WTL_HOST_<KEY>` to `run.env`.

lab.ps1 refuses a disc whose `fmt` is not `multi`.

`roles`, `features`, `ad_cs`/`dhcp`/`iis` and `setup` are present only on the **build** disc
(they are baked into the saved state; the guest acts on them in the `configure` phase) and
absent on any other disc. `dhcp` carries full addresses computed from the subnet; `router` is
the DC. Setup scripts are staged on the control disc under `LAB\<their relative path>` and run
by the SYSTEM worker.

`ad-cs` on a member (no ActiveDirectory module there) works through ADSI and the GroupPolicy
module (GPMC is installed if missing): `Install-AdcsCertificationAuthority -CAType
EnterpriseRootCA`; with `autoenroll`, create the template `WTLUser` (a schema-version-2 copy of
`User` with its own `msPKI-Enterprise-Oid`, auto-enroll flags, subject = directory path, UPN
in the SAN), grant Read/Enroll/AutoEnroll to Domain Users on it and to Domain Computers on
`Workstation`, add both names to the CA's `certificateTemplates` attribute
(`CN=<ca>,CN=Enrollment Services,...`; read back and retried, with the error text in the
`LAB_FAIL`), restart certsvc, and link the GPO with `AEPolicy = 7` (HKLM and HKCU) to the
domain root. At run start (AD labs) members run `gpupdate /force` + `certutil -pulse` before
their steps so auto-enrolled certificates are present.

## Privileges in the guest

The logged-on user runs `agent.ps1` (which owns COM1) and `lab.ps1`. A scheduled task
`WTL-Svc` (ONSTART, SYSTEM, registered while still Administrator) runs `C:\WTL\labsvc.ps1`,
which does what that user cannot: assign mount discs their drive letters, run `system`
steps and steps as another user. They talk through files: `C:\WTL\svc\<id>.req.json`
(`{"action":"run","path":..,"args":..,"cwd":..,"timeout":..,"out":..,"err":..,"env":{..}}`) ->
`C:\WTL\svc\<id>.res.json` (`{"ok":true,"exit":N,"secs":S}`, `{"ok":true,"timed_out":true}`,
`{"ok":true,"running":true}` or `{"ok":false,"error":"..."}`). Programs run side by side:
each `run` is answered when its program ended or had its time, any other request at once.
`{"action":"stop","id":"<id>"}` stops the program of a `run`, which is then answered with
`{"ok":true,"stopped":true}`; `{"action":"hello"}` asks whether the worker is up. (An older
worker: [The worker's age](#wtl-exec).) Each is written as `<name>.tmp` and renamed, because the
other side takes a file the moment it has its name. Windows also refuses to open a file while its
rename ends, so a request stays hidden until then (the worker lists no hidden file), and
`lab.ps1` reads an answer it cannot open or parse again for up to 5 s; the worker of a lab built
by wtl 0.9.0 or older writes its answer in place. Step output is captured to
`C:\WTL\run\stepN.out/err` and sent over serial by the agent's session. A drive letter is asked
with `{"action":"mount","letter":"X","reserved":"XYF"}` (`reserved`: every letter of the run's
mounts) -> `{"ok":true,"letter":"X:"}`: the disc labelled `WTL<LETTER>` gets that letter
(`Set-MountLetter`). When another volume has it, a worker of this version moves a wtl disc (a
label starting with `WTL`: an earlier mount `WTL<L>`, the exec drive `WTLEXEC`, the control
disc `WTL_LAB`) to a free letter that is none of the run's, so it stays reachable; any other
volume (or a wtl disc when no letter is free) gives its letter up. An older worker, baked into
a lab built before, ignores `reserved` and may take the letter away from a wtl disc too.

How a step's or exec's `run` is started (a path with a drive, a `cmd` built-in, or a name
looked up on the PATH; docs/CONFIG.md has the table) is decided by `Resolve-LabRun` in lab.ps1,
which comes from the control disc at every boot. labsvc.ps1 is part of the lab's disk: a lab
built by an older wtl keeps its worker (on a DC, which copies the disc's worker to `C:\WTL` at
every boot, the new one runs from the next boot). So lab.ps1 always sends the worker `path` = an
`.exe` with its full path (`cmd.exe`, `powershell.exe`, `msiexec.exe` from System32, or the
program itself) and `args` = the complete argument line: every worker version starts that
directly, without choosing a launcher by extension again. For `system` the request's `env` also
carries the machine PATH read fresh from the registry; another user's logon builds its own
environment. The 2003 and 2008 R2 guest scripts start only a path with a drive, which the host
checks before boot.

## The network

With a `network`, every machine of a lab has a second NIC on one private LAN. MAC
`52:54:00:4c:41:<10+i>`, static IPs from the lab file. In an AD lab the DC is the DNS server
of every NIC and has no other NIC (no internet); every other machine also has QEMU user-mode
NAT for internet access. A single workgroup machine without `network` has only the NAT NIC.

The LAN is one of two kinds, by `WTL_LAN`; either way any number of machines share it, and
labs are kept apart by their `network.lan_port` (a thin copy and a throwaway test each get a
free port of their own, 47100-47999):

- **mcast** (Linux, macOS; `-netdev dgram`): every VM joins UDP multicast group 239.77.30.1
  (administratively scoped, never routed off the host), port `network.lan_port`, local
  address 127.0.0.1. No root and no process of `wtl`'s.
- **hub** (Windows; `-netdev stream`): QEMU for Windows binds its socket to the multicast
  address itself, which Windows refuses (`can't bind ip=239.77.30.1 to socket`). So each VM
  connects over loopback TCP to `127.0.0.1:<lan_port>`, where the lab's **LAN hub** listens:
  `wtl tool lan-hub --port <lan_port>` (`src/lanhub.rs`), a background process that sends every
  Ethernet frame it gets from one VM to all the others, as the multicast group does. Frames
  are QEMU's stream format (4-byte big-endian length, then the frame); a VM that does not
  take its frames now (NIC not up yet, VM paused) loses them, as on a switch port, and the
  hub never waits on it. `wtl` starts the hub before a lab's VMs (`lan-hub.pid` = pid and
  port, `lan-hub.log` in the lab's state folder; on Windows it runs as a copy of `wtl`,
  `lan-hub.exe`, so `wtl` itself can still be replaced while a lab is up), and stops it when
  the lab's VMs are off (`stop`, `reset`, `delete`, the end of a build). Left with no
  VM connected it exits by itself after 10 minutes. A VM whose QEMU starts again (a WHPX
  reboot) just connects again; the others keep their connections.

## Serial protocol (guest -> host)

COM1 (on arm64: the virtio-serial port `\\.\Global\org.wintestlab.0`, which QEMU appends to
the same file), a file on the host (`labs/state/<lab>/<machine>.serial.log`), text lines.
Only administrators and SYSTEM may open the virtio-serial port, so on arm64 the logged-on lab
user's agent writes each line as a file into `C:\WTL\chan` and the SYSTEM worker
(`labsvc.ps1`) forwards them in order; the base-image build (Administrator) writes the port
directly. Lines look like:

    WTL <EVENT> [key=value ...] [| free text]

Values with characters outside `A-Za-z0-9._~:\/+,@()-` are URL-escaped. Lines without
`WTL ` are ignored (BIOS noise, reboots). Only the agent writes COM1.

| event | sent by | meaning |
|-------|---------|---------|
| `AGENT_START os=.. build=..` | agent.ps1 | someone logged on |
| `LAB_START role= phase= user=` | lab.ps1 | lab.ps1 started, with its saved phase |
| `LAB_PHASE \| text` | lab.ps1 | progress |
| `LAB_REBOOT phase=..` | lab.ps1 | about to reboot |
| `LAB_DC_READY domain= netbios= dc= ip=` | DC | domain up, users created |
| `LAB_JOINED domain=\|workgroup= autologon=` | member | joined (AD) / users made (workgroup), rebooting into the autologon |
| `LAB_CONFIGURE machine= role=` | lab.ps1 | build: starting the roles/features/setup of this machine |
| `LAB_ROLE machine= name= state=installing\|ready [..]` | lab.ps1 | a server role (`ad-cs`, `dhcp`, `iis`) is being / was installed |
| `LAB_FEATURE machine= name=` | lab.ps1 | a Windows feature was installed |
| `LAB_SETUP machine= n= as= script= state=running\|ok` | lab.ps1 | a setup script is running / succeeded |
| `LAB_CONFIGURED machine= autologon=` | member | build: configure done, rebooting into the logon user |
| `LAB_POLICY machine= state=refreshed` | lab.ps1 | run start (AD): gpupdate + certutil -pulse done |
| `LAB_LICENSE machine= minutes=` | lab.ps1 | an evaluation edition's time left (`SoftwareLicensingProduct.GracePeriodRemaining`), right after `LAB_DC_READY` / `LAB_CLIENT_READY` (2012 R2 and up; [Evaluation editions](#evaluation-editions)) |
| `LAB_CLIENT_READY user= domain=\|workgroup= computer= [dc=] ip=` | member | logged on as its logon user |
| `LAB_RENAMED machine= from= to=` | lab.ps1 | the rename of a copy's machine is done (see Renames) |
| `LAB_DNS_CLEAN removed=` | DC | the renamed members' old DNS records are deleted |
| `LAB_IDLE` | member | build: ready to be powered off |
| `LAB_MOUNT letter= host=` | lab.ps1 | a mount disc has its drive letter |
| `LAB_STEP_START machine= as= n= script= timeout=` | lab.ps1 | a step is about to start (before its program is looked up, so a step that fails to launch has one too); `as` and `script` as its `LAB_STEP` will say, `timeout` its wait in seconds. Older guests do not send it |
| `OUTPUT stream=stepNout\|stepNerr seq=N \| base64` | lab.ps1 | step output in chunks of at most 768 raw bytes, sent while the step runs (an older guest: all after it); `seq` from 0 up per stream, never sent again (max 256 KiB per stream) |
| `OUTPUT_END stream= bytes= sent= truncated=0\|1` | lab.ps1 | end of a stream, after the step ended (`bytes`: the file's size, `sent`: what was sent) |
| `LAB_STEP machine= as= n= script= exit=N\|running\|timeout\|launchfail secs=` | lab.ps1 | a step finished |
| `LAB_RUN_DONE machine= steps=` | lab.ps1 | all of this machine's steps finished (`steps=0`: none, or this run id ran already) |
| `LAB_FAIL \| message (line N)` | lab.ps1 | the lab script failed; ends the test with exit 2 |
| `LAB_EXEC_READY machine=` | lab.ps1 | waiting for `wtl exec` requests on the exec drive |
| `LAB_EXEC_START id= machine= as= path=` | lab.ps1 | took the request `id` |
| `OUTPUT stream=x<id>out\|x<id>err seq=N \| base64` | lab.ps1 | its output, sent while it runs |
| `LAB_EXEC_DONE id= machine= exit=N\|timeout\|launchfail\|cancelled secs= [\| text]` | lab.ps1 | it ended |

Build phase: `LOG`, `WU_ROUND`, `WU_GAVEUP`, `BUILD_DONE`, `BUILD_FAIL`.

### Evaluation editions

After its ready event, lab.ps1 (2012 R2 and up) asks for the Windows licensing product with a
CIM query limited to 20 s (the licensing service can be slow) and, for an edition whose
description says `EVAL`, sends `LAB_LICENSE`; nothing for a licensed Windows, nothing when the
query fails. The 2003 and 2008 R2 guests send none (their images' evaluation ran out by design)
and the host keeps no report for them. At the end of each boot wait the host keeps the last
`LAB_LICENSE` on the machine's serial log in `<machine>.license.json` in the lab's folder
(`minutes`, `reported_at`, `expires_at`). A report that has not come yet (the query still runs)
is waited for in `<machine>.license.wait` (when the machine was ready) and kept by the next
command that looks: `start`, `list`, `status`, the next boot. From that file `wtl start` warns
when a machine's evaluation has run out (`its Windows evaluation has expired`, with the
`build-image --replace --delete-labs` hint) or runs out within 7 days (`runs out in N
day(s)`); `wtl list` shows `[evaluation ends YYYY-MM-DD]` (the earliest machine's) first in its
NOTE column, `wtl status` a line `Windows evaluation ends YYYY-MM-DD`, and `list --json` /
`status --json` have it as `eval_expires_at`. A `test --throwaway` keeps its guests' reports for
the lab it tested.

## Guest PowerShell

All guest scripts must run on PowerShell 4.0 / .NET 4.5 (Server 2012 R2): no
`Expand-Archive`, no `::new()`, no classes, no `-AsHashtable`. `tests/ps_lint.py` checks a
subset. `lab.ps1` and `labsvc.ps1` are read from the control disc at every boot, but
`labsvc.ps1` is copied to `C:\WTL` (and the `WTL-Svc` task registered) during the lab's build,
so it is part of the saved state: changes to it need `wtl rebuild --lab LAB`.
