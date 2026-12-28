# win-test-lab

**Test your software on real Windows, from Server 2003 to Windows 11, with one JSON file.**

`wtl` installs Windows for you, unattended, from Microsoft's own installers; builds each setup
into a lab with a saved state; boots it in QEMU; runs your program inside; and gives you back
every step's exit code and output. No clicking through installers, no forgotten setup steps, and
a fresh Windows whenever you want one.

- **Every Windows:** Server 2003 R2, 2008 R2, 2012 R2, 2016, 2019, 2022 and 2025, Windows 10 and
  Windows 11 (x64 and Arm64).
- **Clean when you want it:** a lab is built once into its saved state. `wtl reset` goes back
  to it in about a second, and `wtl save` keeps what you changed.
- **Real networks:** one machine, or an Active Directory domain with DHCP, a certificate
  authority (AD CS) and IIS.
- **Any user:** each step runs as SYSTEM, as the logged-on user or as any other lab user.
- **Many copies at once:** `wtl copy-thin` makes a new lab from a lab in seconds, on its own
  network, storing only what differs, and can give its machines new computer names.
- **VMs inside Windows:** a lab machine can run virtual machines of its own, on the hardware
  (nested virtualization).
- **Linux, macOS and Windows hosts:** one program plus QEMU. No root, Samba, bash or Python.
- **Made for coding agents:** Claude Code can build your program, `wtl test` it on every
  Windows you care about, read the results and fix what failed, on its own.

## Contents

- [Quick start](#quick-start)
- [Saved state and unsaved changes](#saved-state-and-unsaved-changes)
- [Run a command in a running lab: wtl exec](#run-a-command-in-a-running-lab-wtl-exec)
- [Drive it from an AI agent: wtl mcp](#drive-it-from-an-ai-agent-wtl-mcp)
- [Tested](#tested)
- [Lab files and run files](#lab-files-and-run-files)
- [Thin copies: more labs from one](#thin-copies-more-labs-from-one)
- [Virtual machines inside Windows](#virtual-machines-inside-windows)
- [Which host runs what](#which-host-runs-what)
- [Install](#install)
- [Download the Windows installers](#download-the-windows-installers)
- [Where the data lives](#where-the-data-lives)
- [Commands](#commands)
- [Upgrading from 0.8](https://github.com/mxrguspxrt/win-test-lab/blob/main/docs/UPGRADING.md)

## Quick start

1. [Install](#install) QEMU and `wtl`, then check what your computer can run:

   ```
   cargo install win-test-lab
   wtl doctor
   ```

2. [Download a Windows installer](#download-the-windows-installers) from Microsoft into the ISO
   folder (`wtl home` shows where it is).

3. Write a run file, `smoke.json`: one Windows 11 machine, your build folder as drive `X:`, two
   steps.

   ```json
   {
     "lab": "single-win11",
     "mount": { "X": "./build" },
     "steps": [
       { "as": "system", "run": "X:/setup.bat" },
       { "run": "X:/smoke.exe" }
     ]
   }
   ```

4. Build the lab once, then test:

   ```
   wtl build --lab single-win11
   wtl test --config smoke.json
   ```

The build installs Windows (10-50 minutes, once) and builds the lab's saved state. After that a
test takes a few minutes. What the bundled smoke test
([examples/configs/single-smoke.json](https://github.com/mxrguspxrt/win-test-lab/blob/main/examples/configs/single-smoke.json),
`WTL_OS=win11`) prints, without the guest's own report lines:

```
[03:00:58] lab single-win11: booting 1 machines from the saved state
[03:00:58]   WSWIN11 mount X: <- examples/smoke-test/out (256K)
[03:00:58]   WSWIN11 started (VNC 127.0.0.1:5916)
[03:02:59] WSWIN11 ready
[03:02:59] running single-smoke.json (steps on 1 machine(s))
[03:04:15] [WSWIN11 system] X:\setup.bat -> exit 0
[03:04:16] [WSWIN11 logon] X:\smoke.exe -> exit 0
[03:04:16] [WSWIN11] all steps done
  config: single-smoke.json  ->  ALL STEPS OK
  results: labs/state/single-win11/runs/test/20261126-030058-4b91d07c (per machine: <name>/step*.txt, screen.png; result.json = summary)

  lab single-win11: workgroup
    single WSWIN11         (NAT only)  VNC 127.0.0.1:5916  logon WSWIN11\tester
  the lab stays on with the run's mounts: wtl exec --lab single-win11 --on MACHINE --run ...; wtl stop --lab single-win11
```

The results are in the lab's state folder, `runs/test/<id>/` (the id is the time and the lab's
own id, `20261126-030058-4b91d07c`; it is also the steps' `WTL_RUN_ID`): `result.json` (every step with
its machine, user, exit code and duration), each step's output, and a screenshot of each
machine. The last 20 are kept, and the latest failed one however old it is. `wtl test` exits
with 0 when every step passed, 1 when a step failed, 2 on a lab error and 3 on a timeout, so it
fits in a script or CI.

The lab stays on after a test, with what the test changed. To test again from the saved state:

```
wtl test --config smoke.json --reset
```

## Saved state and unsaved changes

A lab has two layers:

- **Saved state:** what `wtl build`, `wtl copy-thin` or the last `wtl save` made. It is only
  read while the lab runs.
- **Unsaved changes:** everything since then. A lab has them once it was started after its last
  `build`, `save` or `reset` (booting Windows already changes the disk).

| command | what happens to the unsaved changes |
|---------|-------------------------------------|
| `wtl start --lab LAB` | powers the lab on where it was: they are used, and grow |
| `wtl stop --lab LAB` | shuts Windows down cleanly, members first, the DC last: they are kept |
| `wtl save --lab LAB` | they become part of the saved state (a running lab is stopped first) |
| `wtl reset --lab LAB` | powers the lab off and discards them: back to the saved state |
| `wtl test --config FILE` | refuses while there are any; `--reset` discards them first, `--throwaway` tests the saved state in a temporary copy and leaves them alone |

```
wtl start --lab single-win11 --mount X=./build
wtl exec  --lab single-win11 --as system --run X:/install.bat
wtl stop  --lab single-win11

wtl start --lab single-win11 --mount X=./build   # install.bat is still applied, but unsaved
wtl exec  --lab single-win11 --run X:/second.bat
wtl save  --lab single-win11                     # keep both; wtl reset would discard both
```

`start`, `stop`, `exec` and `test` never discard unsaved changes; only `reset`,
`test --reset`, `rebuild`, `delete` and the expiry of a copy (after a warning) do. `start`
never builds: a lab that is not built says to run `wtl build`. `--mount LETTER=FOLDER` gives a
host folder a drive letter, read-only, on every machine; repeat it for more (C and D are taken;
up to 4 on Windows 11 and Windows 11 on Arm, 2 on the Servers and Windows 10, the same in a run
file). Mounts are not remembered: give them on every `start`, or use `wtl start --config FILE`
for a run file's (on the machines that have steps, as `wtl test` puts them). `start` waits up
to 30 minutes for the logon (`--timeout`), 3 hours when a machine is emulated.

`save` and `copy-thin` need a lab that is **cleanly stopped**: Windows shut down on every
machine. If a machine does not power off within 6 minutes (longer when emulated), `wtl stop`
fails and leaves it running; `wtl stop --kill` cuts the power, which keeps the changes but is
not a clean stop. A lab that was killed or crashed is clean again after one `start` and
`stop`, or a `reset`.

## Run a command in a running lab: wtl exec

After `wtl test` the lab stays on with the run file's folders mounted (on the machines that
have steps), and `wtl start --config FILE` boots a lab with them mounted the same way without
running its steps. `wtl exec`
runs one command on a machine and prints its output as it comes. Before it runs, every mounted
drive whose host folder changed is made again, so a file you changed or added in `./build` is
what runs:

```
wtl test --config smoke.json --reset                              # or: wtl start --config smoke.json
# ... change ./build/smoke.exe, add ./build/extra.ps1 ...
wtl exec --lab single-win11 --run X:/smoke.exe --args "--fast"    # X: refreshed, then smoke.exe runs
wtl exec --lab single-win11 --run X:/extra.ps1
wtl exec --lab school --on CL1 --as system --run ipconfig --args /all
wtl exec --lab school --on CL1 --powershell 'Get-Service WinRM | Select-Object Status'
```

```
wtl exec --lab LAB [--on MACHINE] --run PROGRAM [--args "ARGS"] [--as logon|system|USER] [--timeout 10m] [--no-refresh] [--results DIR]
wtl exec --lab LAB [--on MACHINE] --powershell TEXT | --powershell-file FILE [the same options]
```

- `--lab` is a lab or a thin copy; `--config FILE` is the lab a run file names, and gives the
  command the run file's variables. A lab with several machines needs `--on MACHINE`.
- `--as`: the machine's logged-on user (`logon`, the default, on its desktop), `system`, or
  another lab user. `--timeout`: how long it may run (default `10m`).
- `--run` is a path in Windows, a `cmd` built-in or a program on the guest's PATH, started by
  its type:

  | `--run` | started as |
  |---|---|
  | `.exe` | directly, with `--args` as its command line |
  | `.ps1` | `powershell.exe -NoProfile -ExecutionPolicy Bypass -File "<path>" <args>` |
  | `.bat`, `.cmd` | `cmd.exe /d /c ""<path>" <args>"` |
  | `.msi` | `msiexec.exe /i "<path>" /qn /norestart <args>` |
  | a `cmd` built-in (`dir`, `copy`, `echo`, ...) | `cmd.exe /d /c <name> <args>` |
  | any other name without a drive (`ipconfig`) | looked up on the guest's PATH, then started as above by its type |

- `--args` is one string, the same as a step's `args`, and `wtl` does not change it. `cmd.exe`
  interprets `%`, `&`, `|`, `^` and quotes in it (for `.bat`, `.cmd` and built-ins). For
  anything with nested quotes, use `--powershell` or `--powershell-file`.
- `--powershell` runs the PowerShell you give it, any number of lines; `--powershell-file` a
  script from this computer, which need not be on a mounted folder. It starts in the root of the
  first mounted drive and stops at its first error (exit 1); without one, its exit code is that
  of the last program it ran.
- Commands run side by side, also on one machine. Only one whose mounted folder changed waits,
  until no other command runs on that machine, since those may be reading the old files
  (`--no-refresh` runs it at once, with the old files).
- The command's stdout and stderr go to `wtl`'s, and are kept with its exit code in the lab's
  `runs/exec/<id>/` (`stdout.txt`, `stderr.txt`, `result.json`; the last 20), or in the folder
  `--results` names. `wtl exec` exits
  with the command's exit code: 124 means it was still running at `--timeout` and was stopped,
  125 that `wtl exec` itself failed (e.g. the lab is not running), 127 that the command could
  not be started, 130 that it was stopped with Ctrl-C. Linux and macOS pass on only 0-255, so
  any other code becomes 1 there; the real one is printed and in `result.json`. `WTL_MACHINE`,
  `WTL_ENVIRONMENT`, ... are in the command's environment.
- `msiexec` exits 3010 when the install worked but needs a restart. That is not 0: a step that
  expects it says `"expect_exit": 3010`.

It works on Server 2012 R2 and newer (not on the 2003 and 2008 R2 machines), in a lab started by
this `wtl` (one an older `wtl` started: `wtl stop --lab LAB`, then `wtl start --lab LAB`). How it
gets into the running Windows:
[SPEC.md](https://github.com/mxrguspxrt/win-test-lab/blob/main/SPEC.md#wtl-exec).

## Drive it from an AI agent: wtl mcp

`wtl mcp` serves the lab commands as an [MCP](https://modelcontextprotocol.io) server, so an
agent gets typed tools (`build_lab`, `start_lab`, `exec`, `run_test`, `save_lab`, `copy_thin`,
`reset_lab`, `lab_status`, ...) instead of a shell. A long command (a build, a start) answers
with a job id that `job_status` waits on, so nothing hits the client's call timeout.

```bash
wtl mcp                                                    # http://127.0.0.1:8737/mcp
claude mcp add --transport http wtl http://127.0.0.1:8737/mcp
```

```bash
claude mcp add wtl -- wtl mcp --stdio                      # or: the agent starts it itself
```

There is no password: only this host may connect (`--allow` lets others in), and requests
from web pages are refused. The lab machines reach this host's 127.0.0.1 through QEMU's user
network, so with HTTP a program in a lab can use the tools too; `--stdio` has no port. Tools, jobs and security:
[docs/MCP.md](https://github.com/mxrguspxrt/win-test-lab/blob/main/docs/MCP.md).

## Tested

Every lab that comes with `wtl` passes on real VMs: on Linux with KVM (AMD Ryzen), on Windows
11 (AMD Threadripper) with WHPX, and Windows 11 on Arm on an Apple Silicon Mac. Each one was
installed from Microsoft's own installer, built into its saved state and then tested from it:
the bundled smoke test (a setup script as SYSTEM, then a program as the logged-on user), and in
`pki` also its certificates, DHCP and IIS. Copies and new computer names were tested with
0.8.0's environments, which thin copies replace.

| Windows | one machine | in an Active Directory domain | also tested |
|---------|-------------|-------------------------------|-------------|
| Server 2003 R2 (32-bit) | `single-2003` | (standalone only) | copies, new computer names |
| Server 2008 R2 | `single-2008` | (standalone only) | copies, new computer names |
| Server 2012 R2 | `single-2012` | `2012`; DC of `mixed`; CA + IIS host in `pki`; member in `school` | |
| Server 2016 | `single-2016` | `2016`; members in `pki` and `school` | |
| Server 2019 | `single-2019` | `2019`; DC of `pki`, `school`, `win10`, `win11`; member in `mixed` | copies side by side, new computer names for DC and member |
| Server 2022 | `single-2022` | | copies |
| Server 2025 | `single-2025` | DC of `ad-2025-win11` | Windows host (WHPX) |
| Windows 10 | `single-win10` | `win10` | |
| Windows 11 | `single-win11` | `win11`; member of `ad-2025-win11` | virtual machines inside it, hardware-accelerated; Windows host (WHPX) |
| Windows 11 on Arm | `single-win11-arm64` (Mac) | | x64 programs, translated by Windows |

## Lab files and run files

`wtl` reads two kinds of file: a **lab** file says which machines there are, and a **run** file
says what to run on them. An Active Directory lab: a 2019 DC with DHCP, a 2012 R2 server with an
Enterprise CA and IIS, and a 2016 member that a domain user logs on to:

```json
{
  "domain": "pki.local",
  "netbios": "PKI",
  "network": { "subnet": "10.77.60", "lan_port": 47060 },
  "machines": {
    "DC1": { "os": "2019", "roles": ["ad-ds", "dhcp"], "dhcp": { "range": ".100-.199" } },
    "CA1": { "os": "2012", "roles": ["ad-cs", "iis"], "ad_cs": { "ca_name": "PKI-ROOT-CA", "autoenroll": true } },
    "CL1": { "os": "2016", "logon": "student" }
  },
  "users": {
    "student": { "password": "Pupil!2026" }
  }
}
```

A run on it, each step on the machine and as the user it names:

```json
{
  "lab": "pki",
  "mount": { "X": "./pki" },
  "steps": [
    { "on": "DC1", "as": "system",  "run": "X:/dhcp-scope.ps1" },
    { "on": "CL1", "as": "system",  "run": "X:/computer-cert.ps1" },
    { "on": "CL1", "as": "student", "run": "X:/user-cert.ps1" },
    { "on": "CL1", "as": "student", "run": "X:/web.ps1" }
  ]
}
```

Both formats have JSON Schemas (`wtl schema`, or
[schema/](https://github.com/mxrguspxrt/win-test-lab/tree/main/schema)), so your editor completes
and checks them. Labs that come with `wtl`: one machine each (`single-2003`, `single-2008`,
`single-2012`, `single-2016`, `single-2019`, `single-2022`, `single-2025`, `single-win10`,
`single-win11`, `single-win11-arm64`) and AD labs (`2012`, `2016`, `2019`, `win10`, `win11`,
`mixed`, `school`, `pki`), in [labs/](https://github.com/mxrguspxrt/win-test-lab/tree/main/labs).

**Variables** make one run file serve every Windows and every build:

```json
{
  "vars": { "WTL_OS": "win11", "WTL_BUILD": null, "WTL_TOKEN": { "secret": true } },
  "lab": "single-${WTL_OS}",
  "mount": { "X": "${WTL_BUILD}" },
  "steps": [
    { "as": "system", "run": "X:/setup.ps1", "args": "-Token ${WTL_TOKEN}" },
    { "run": "X:/smoke.exe" }
  ]
}
```

```
for os in 2016 2019 2022 2025 win10 win11; do
  wtl build --lab single-$os && WTL_OS=$os WTL_BUILD=./out wtl test --config smoke.json --reset
done
```

- A variable has a default, `null` (you must set it) or `{ "secret": true }`; an environment
  variable of the same name wins. Only declared `WTL_` names exist, so a run file can never read
  anything else from your environment.
- Steps get every variable in their environment too (`$env:WTL_OS`, `%WTL_OS%`).
- Secrets show as `***` in `result.json` and in `wtl`'s output; Windows gets the real value.
- `extends` builds one run file on another and changes only what differs.

Every field of both files:
[docs/CONFIG.md](https://github.com/mxrguspxrt/win-test-lab/blob/main/docs/CONFIG.md).

## Thin copies: more labs from one

`wtl copy-thin` makes a new lab from a lab in seconds: every machine, the domain, the CA, on its
own private network, so copies with the same machine names and IPs run side by side. A **thin
copy** stores only what differs from its **original** (the lab built from the lab file) and
reads the rest from the original's saved state.

```
wtl copy-thin --lab school --name exp42 --note "new installer"   # a new lab: exp42
wtl list                                                         # every lab, running or off
wtl test --config school-smoke.json --lab exp42                  # a test in that copy
wtl test --config school-smoke.json --throwaway                  # ... or in a temporary copy, deleted afterwards
wtl copy-thin --lab school --rename-machine CL1=CL9              # real new computer names
wtl delete --lab exp42                                           # delete it
```

- **What it copies:** the lab's current state, unsaved changes included, which becomes the
  copy's saved state. A running lab is shut down first (and stays off); it keeps its own saved
  state and unsaved changes. `copy-thin` prints the new lab's name on stdout.
- **Names:** `--name exp42` makes exactly `exp42`; without it the copy gets its original's name
  plus 4 random characters (`school-k7q3`). A name used by a lab, a lab file or a built-in lab
  is refused: nothing is ever overwritten.
- **Flat:** every copy sits directly on its original, also when made from another copy, so
  changing or deleting one copy never affects another. While copies depend on it, an
  original's saved state cannot change: `save`, `rebuild` and `delete` on it list the copies and
  refuse, and `--delete-copies` deletes them first.
- **Expiry:** a copy expires after 30 days without use (`--expires 7d`, `--expires never`, or
  later `wtl set --lab exp42 --expires never`). It is never deleted without a warning: the
  first `start`, `test` or `copy-thin` that finds an expired copy warns (and says if it has
  unsaved changes); one at least 7 days later deletes it, unsaved changes and all. Using the
  copy cancels it. A running copy is never deleted. `"auto_delete_expired":
  false` in `wtl.json`, or `WTL_AUTO_DELETE=0`, turns deleting off. Originals never expire.
- **`--throwaway`** tests in a temporary thin copy of the lab's saved state, deleted afterwards,
  also while the lab runs; its unsaved changes are neither used nor touched. The results stay
  with the lab.
- **`--rename-machine KEY=NAME`** (repeat it for more) gives machines real new computer names
  in the copy. The copy boots, renames them and shuts down, which takes minutes; the new names
  are its saved state, so `reset` keeps them.

Every step knows where it runs: `WTL_ENVIRONMENT` (the lab's name), `WTL_MACHINE`,
`WTL_HOSTNAME`, `WTL_RUN_ID` and more are set in its environment. All of it, with renaming and
its rules:
[docs/ENVIRONMENTS.md](https://github.com/mxrguspxrt/win-test-lab/blob/main/docs/ENVIRONMENTS.md).

## Virtual machines inside Windows

A lab machine can run virtual machines of its own. `wtl` gives Windows the host CPU's
virtualization (AMD-V or VT-x; on Linux, KVM's `nested` option is on by default), so with the
Windows Hypervisor Platform turned on, QEMU for Windows runs VMs on the hardware
(`-accel whpx`), and QEMU's software CPU (`-accel tcg`) works in any lab machine.
[examples/nested](https://github.com/mxrguspxrt/win-test-lab/tree/main/examples/nested) builds a
Windows 11 lab with the Hypervisor Platform and QEMU baked in, and boots a tiny VM inside it
on each:

```
examples/nested/build.sh                          # once: the tiny VM and QEMU for Windows
wtl build --lab examples/nested/lab.json          # once: the lab
wtl test --config examples/nested/nested.json
```

Under whpx the tiny VM runs on Windows' Hyper-V on the host's KVM, three hypervisors deep, and
still at the hardware's speed: 6 to 14 times faster than on the software CPU, and it boots and
exits in 1-4 s. A whole Windows does not boot inside yet (Server 2003 stops at its boot screen).

## Which host runs what

Windows runs fast only where its CPU matches the host's, so the host decides which Windows you
can test:

| host | Windows | how |
|------|---------|-----|
| **Linux** (x64) | all of them | KVM. Tested. |
| **macOS** (Apple Silicon) | **Windows 11 on Arm only** | Apple's hypervisor. Tested. |
| **Windows** (x64) | all but Server 2003 R2 and 2008 R2 (they need libguestfs, Linux only) | Windows Hypervisor Platform. Tested on Windows 11 (QEMU 11.1): `single-2025`, and an AD lab of a Server 2025 DC and two Windows 11 members. Each reboot starts a fresh QEMU ([SPEC.md](https://github.com/mxrguspxrt/win-test-lab/blob/main/SPEC.md#cpus-and-acceleration)). QEMU for Windows has no multicast, so a lab's machines share their LAN through a small hub `wtl` runs ([SPEC.md](https://github.com/mxrguspxrt/win-test-lab/blob/main/SPEC.md#the-network)). |

An Apple Silicon Mac has an Arm CPU, and the only Windows with an Arm64 installer is Windows 11.
Any x64 Windows would be emulated there, much too slowly (a Server 2025 install took 73
minutes). Windows 11 on Arm still runs your **x64 programs**, translated by Windows, so you can
test an x64 build on a Mac as long as it needs Windows 11 and not a Server.
[examples/smoke-rs](https://github.com/mxrguspxrt/win-test-lab/tree/main/examples/smoke-rs) runs
one program built for Arm64 and for x64 there:

```
smoke.exe running as WSARM64\tester
exe built for arm64, machine CPU arm64
RESULT OK

smoke.exe running as WSARM64\tester
exe built for x64, machine CPU arm64 (running translated)
RESULT OK
```

On an M-series MacBook Air: installing Windows 11 on Arm takes 48 minutes (once), building a lab
2 minutes (once per lab), a test 3 minutes. It needs two drivers from virtio-win, see
[docs/ISOS.md](https://github.com/mxrguspxrt/win-test-lab/blob/main/docs/ISOS.md#drivers-for-arm64-machines-virtio-win).

## Install

`wtl` needs QEMU, and Rust 1.89 or newer (https://rustup.rs) to install it:

```
cargo install win-test-lab    # the `wtl` command (cargo install wtl is the same)
wtl doctor                    # what this computer can run, which installers you have
```

Or from a clone: `cargo build --release`, then use `target/release/wtl`. On Ubuntu or Debian,
[`install-deps.sh`](https://github.com/mxrguspxrt/win-test-lab/blob/main/install-deps.sh)
installs QEMU and the rest and adds you to the `kvm` group (`--all` adds the optional tools).
Or by hand:

| host | QEMU and firmware |
|------|-------------------|
| Debian / Ubuntu | `sudo apt install qemu-system-x86 qemu-utils ovmf` and `sudo usermod -aG kvm $USER` |
| Fedora | `sudo dnf install qemu-kvm qemu-img edk2-ovmf` |
| macOS | `brew install qemu` |
| Windows | `winget install SoftwareFreedomConservancy.QEMU`, and the Windows feature "Windows Hypervisor Platform" |

- Windows 11 on Arm also needs `qemu-system-arm qemu-efi-aarch64`.
- Server 2003 R2 and 2008 R2 also need **libguestfs** (`libguestfs-tools`; Fedora
  `guestfs-tools`), Linux only. On Debian and Ubuntu the kernel must be readable for it
  (`sudo chmod 0644 /boot/vmlinuz-*`; `install-deps.sh` does it).
- Optional: `gcc-mingw-w64-x86-64` (and `gcc-mingw-w64-i686` for the 32-bit Server 2003) to build
  the example programs, `unar` to unpack the 2003 and 2008 downloads.

## Download the Windows installers

`wtl` installs Windows from Microsoft's own files. They are not part of this project (they are
big, and Microsoft's terms do not allow passing them on), so you download them yourself from
Microsoft's pages below (no third-party mirrors) and put them in the **ISO folder** (`wtl home`
shows where; `iso-files/` by default). The file names do not matter: `wtl` recognises each file
by what is inside it.

| key | Windows | download | what to get |
|-----|---------|----------|-------------|
| `2003` | Server 2003 R2 Enterprise, 32-bit | [Test Drive VHD](https://www.microsoft.com/en-us/download/details.aspx?id=19727) | all 4 parts (`Win2k3R2EE.part01.exe` to `part04.rar`) |
| `2008` | Server 2008 R2 Enterprise, x64 | [Test Drive VHD](https://www.microsoft.com/en-us/download/details.aspx?id=2227) | all 3 parts (`WS2008R2Fullx64Ent.part01.exe` to `part03.rar`) |
| `2012` | Server 2012 R2 | [Evaluation Center](https://www.microsoft.com/en-us/evalcenter/evaluate-windows-server-2012-r2) | the ISO |
| `2016` | Server 2016 | [Evaluation Center](https://www.microsoft.com/en-us/evalcenter/evaluate-windows-server-2016) | the ISO |
| `2019` | Server 2019 | [Evaluation Center](https://www.microsoft.com/en-us/evalcenter/evaluate-windows-server-2019) | the ISO |
| `2022` | Server 2022 | [Evaluation Center](https://www.microsoft.com/en-us/evalcenter/evaluate-windows-server-2022) | the ISO |
| `2025` | Server 2025 | [Evaluation Center](https://www.microsoft.com/en-us/evalcenter/download-windows-server-2025) | the ISO |
| `win10` | Windows 10 Pro 22H2 | [Download Windows 10](https://www.microsoft.com/en-us/software-download/windows10ISO) | the 64-bit ISO |
| `win11` | Windows 11 Pro | [Download Windows 11](https://www.microsoft.com/en-us/software-download/windows11) | the "Disk Image (ISO)" for x64 |
| `win11-arm64` | Windows 11 Pro on Arm | [Download Windows 11 on Arm](https://www.microsoft.com/en-us/software-download/windows11arm64) | the Arm64 ISO |

- **Servers:** pick the **ISO** (not Azure or VHD), your language, and the Standard or
  Datacenter edition with *Desktop Experience*. The evaluations need no product key and run for
  180 days. Windows 10 and 11 install as Pro, not activated.
- **Server 2003 R2 and 2008 R2** have no install ISO, only Microsoft's pre-installed Test Drive
  VHDs, which `wtl` imports. Each is a split self-extracting archive: put its parts in one
  folder under the ISO folder and unpack the first (`unar Win2k3R2EE.part01.exe`, or run the
  `.exe` on Windows). They are evaluation copies: read the licence that comes with each.
- `wtl doctor` and `wtl check-iso` show what they found. More, with the CPU of each OS:
  [docs/ISOS.md](https://github.com/mxrguspxrt/win-test-lab/blob/main/docs/ISOS.md).

## Where the data lives

Installers, base images (20-30 GB each) and labs live in one folder, the **home**. `wtl home`
shows which folder it is and why. The first match wins:

1. `--home DIR`, or the `WTL_HOME` variable
2. the current folder or a parent with a `wtl.json` (`wtl init` writes one), or a win-test-lab
   checkout
3. `home` in the user config file (`~/.config/win-test-lab/config.json`; macOS
   `~/Library/Application Support/win-test-lab/config.json`; Windows
   `%APPDATA%\win-test-lab\config\config.json`)
4. the per-user data folder: `~/.local/share/win-test-lab`, macOS
   `~/Library/Application Support/win-test-lab`, Windows `%LOCALAPPDATA%\win-test-lab\data`

Each folder can also be moved on its own, e.g. the images to a bigger disk, with a variable or
a key in `wtl.json` or the user config file (paths there are relative to that file):

| folder | variable | config key | default |
|--------|----------|------------|---------|
| Windows installers | `WTL_ISO_DIR` | `iso_dir` | `iso-files/` |
| base images | `WTL_IMAGES_DIR` | `images_dir` | `images/` |
| labs: saved state, unsaved changes, results, logs | `WTL_STATE_DIR` | `state_dir` | `labs/state/` |
| image build scratch and job records (keep it while commands run) | `WTL_RUNS_DIR` | `runs_dir` | `runs/` |
| Arm64 drivers | `WTL_DRIVERS_DIR` | `drivers_dir` | `drivers/` |

## Commands

    wtl build --lab LAB         build a lab from its lab file, installing Windows where a base image is
                                missing (built already: nothing to do; --updates, --timeout 2h, --show)
    wtl rebuild --lab LAB       delete a lab and build it again (--delete-copies; --updates, --timeout, --show)
    wtl delete --lab LAB        delete a lab or thin copy: disks, unsaved changes, results (--delete-copies)
    wtl start --lab LAB         power on where it was, with its unsaved changes (--mount X=DIR, repeatable;
                                --show; --timeout 30m, 3h when emulated)
    wtl start --config FILE     the same for a run file's lab, its folders mounted where it has steps
                                (no steps run)
    wtl exec --lab LAB --run P  run one command on a machine of a running lab; mounted folders are
                                refreshed first; exit = the command's (--on MACHINE, --args "...",
                                --as WHO, --timeout 10m, --no-refresh; --config FILE instead of --lab)
    wtl stop --lab LAB          shut Windows down cleanly, members first, the DC last; unsaved changes are
                                kept (--kill: cut the power)
    wtl save --lab LAB          make the unsaved changes part of the saved state (stops it first;
                                --delete-copies)
    wtl copy-thin --lab LAB     a new lab from LAB's current state, storing only what differs; prints its
                                name (--name N, --note TEXT, --expires 30d|never, --rename-machine KEY=NAME)
    wtl reset --lab LAB         power off and go back to the saved state
    wtl set --lab LAB           --note TEXT ("" removes it); for a thin copy also --expires 30d|never
    wtl test --config FILE      run a run file's steps and report (exit 0 = all passed); never builds
                                (--reset, --throwaway, --lab LAB, --wait 60s, --timeout 60m, --show)
    wtl list                    every lab: original, running or off, unsaved changes, size, expiry, note
                                (--json)
    wtl status --lab LAB        one lab: its state, machines (running/off, VNC), copies, last test
                                (--on MACHINE, --json; --config FILE instead of --lab)
    wtl doctor                  what this host can run: QEMU per CPU, acceleration, firmware, ISOs
    wtl check-iso               the ISOs' Windows build, CPU and editions (--file FILE, --sha256 HASH)
    wtl home                    where the data is, and where each setting comes from
    wtl init                    make a folder a home (writes DIR/wtl.json; --dir DIR, default: here)
    wtl build-image --os OS     install one base image now (wtl build does it when one is missing;
                                --updates, --iso, --timeout 12h, ...; --replace installs it again,
                                refused while labs are built on it unless --delete-labs)
    wtl schema                  write the JSON Schemas of the lab and run files (--dir DIR)
    wtl mcp                     serve these commands to AI agents over MCP: HTTP on 127.0.0.1:8737
                                (--ip, --port, --allow NET) or --stdio; no authentication

`--lab` takes a lab's name (any name `wtl list` shows: a lab file `labs/NAME.json` in the home,
a built-in lab, a thin copy) or the path of a lab `.json`. Times take a unit: `30s`, `15m`, `2h`, `30d`. stdout carries
only a command's result (a new copy's name, the output of `exec`, `list`, `status`); everything
else goes to stderr. `--show` opens the VM windows instead of VNC. Several labs can run at once:
each VM finds a free VNC port, each copy gets its own LAN port, and labs with a network need
different `lan_port`s. `wtl --help` and `wtl COMMAND --help` show every option. The commands of
0.8.0 still work: [docs/UPGRADING.md](https://github.com/mxrguspxrt/win-test-lab/blob/main/docs/UPGRADING.md).

## More

- [docs/USING.md](https://github.com/mxrguspxrt/win-test-lab/blob/main/docs/USING.md): using win-test-lab from your own project, and in CI.
- [docs/CONFIG.md](https://github.com/mxrguspxrt/win-test-lab/blob/main/docs/CONFIG.md): every field of the lab and run files, and what a run produces.
- [docs/ENVIRONMENTS.md](https://github.com/mxrguspxrt/win-test-lab/blob/main/docs/ENVIRONMENTS.md): copies of a lab, new computer names, and what each step knows about where it runs.
- [docs/UPGRADING.md](https://github.com/mxrguspxrt/win-test-lab/blob/main/docs/UPGRADING.md): what changed since 0.8, and the 0.8.0 commands next to the new ones.
- [docs/ISOS.md](https://github.com/mxrguspxrt/win-test-lab/blob/main/docs/ISOS.md): getting and checking the Windows installers; the Arm64 drivers.
- [docs/MCP.md](https://github.com/mxrguspxrt/win-test-lab/blob/main/docs/MCP.md): `wtl mcp`, the labs as MCP tools for AI agents.
- [SPEC.md](https://github.com/mxrguspxrt/win-test-lab/blob/main/SPEC.md): how it works inside (QEMU, guest scripts, the report channel, settings).
- [docs/AGENTS.md](https://github.com/mxrguspxrt/win-test-lab/blob/main/docs/AGENTS.md): orientation for contributors and coding agents.

Tests that need no VM: `tests/all.sh` (in a clone). License: MIT.
