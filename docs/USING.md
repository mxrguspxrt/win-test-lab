# Use win-test-lab from your own project

Keep a small `wintest/` folder in your project, describing which Windows machines you need and
what to run on them, and test every build on real Windows with one command:

    wtl test --config wintest/run-2019.json --reset

(after building the lab once: `wtl build --lab wintest/lab.json`). Coming from `wtl` 0.8.0:
[UPGRADING.md](UPGRADING.md).

## Install once

On a Linux machine with KVM (a desktop, a server, or a self-hosted CI runner):

    sudo apt install qemu-system-x86 qemu-utils ovmf     # Fedora: qemu-kvm qemu-img edk2-ovmf
    sudo usermod -aG kvm $USER                           # then log in again
    cargo install win-test-lab                           # needs Rust: https://rustup.rs
    wtl doctor

Then put the Windows evaluation ISOs you need into the ISO folder (`wtl home` shows it; see
[ISOS.md](ISOS.md)). `wtl` keeps its ISOs, base images and labs in one folder, the home,
wherever you call it from: by default the per-user data folder (`~/.local/share/win-test-lab`
on Linux). To keep everything somewhere else, set `WTL_HOME`, put `"home"` in the user config
file, or run `wtl init` in a folder (see the README, "Where the data lives").

**Building a lab is slow, testing in it is fast:**

| what | when | time |
|------|------|------|
| install Windows into a base image (one per OS: `2019`, `win11`, ...) | once per OS, by the first `wtl build` that needs it | 10-30 min each, in parallel (hours with `--updates`) |
| build the lab's saved state (rename, domain, join, users, autologon) | `wtl build`: once per lab, and `wtl rebuild` | 3-5 min (workgroup) to ~20 min (AD) |
| a test: boot from the saved state, run your steps | `wtl test`, every time | 1-3 min + your steps |

## A project layout

    myapp/
      wintest/
        lab.json            # optional: the machines this project needs (or use a lab built into wtl)
        run-2019.json       # one run file per thing to test
        install.ps1         # your own scripts, run inside Windows
        smoke.ps1
      build/out/            # your build output, mounted into Windows as a drive

A run file names its lab and mounts folders as drives. Paths are relative to the run file:

```json
{
  "lab": "./lab.json",
  "mount": { "X": "../build/out", "Y": "." },
  "steps": [
    { "as": "system", "run": "Y:/install.ps1", "args": "-Source X:\\myapp.msi" },
    { "run": "Y:/smoke.ps1" }
  ]
}
```

`"lab"` is either a path to a lab file (`"./lab.json"`, `"../labs/ad.json"`) or the name of a
lab: `labs/<name>.json` in the home, else one built into `wtl` (`"single-2019"`, `"mixed"`,
`"school"`; `wtl status --lab nope` lists them), or a thin copy of a lab (below). Each lab file
gets its own saved state: a project lab is stored in the state folder as
`<file name>-<hash of its path>/` (set `"name": "myapp"` in the lab file for a nicer folder
name; then keep it unique across your projects). `wtl list` shows every lab's name.

A step's exit code decides pass/fail: write your scripts so they exit non-zero on failure (in
PowerShell: `exit 1`, or `$ErrorActionPreference = 'Stop'` and let it throw). Each step's
stdout/stderr is collected.

## Saved state and unsaved changes

A lab has two layers:

- its **saved state**: what `wtl build`, `wtl copy-thin` or the last `wtl save` made.
- its **unsaved changes**: everything since then. A lab has them once it was started (booting
  Windows already changes the disk). `wtl stop` and `wtl start` keep them, `wtl save` makes
  them part of the saved state, `wtl reset` discards them.

Only `reset`, `test --reset`, `rebuild` and `delete` (and the expiry of a thin copy, after a
warning) throw changes away. So a test is repeated like this:

    wtl build --lab wintest/lab.json                  # once: the saved state
    wtl test  --config wintest/run-2019.json          # boots it, runs the steps, stays on
    wtl test  --config wintest/run-2019.json --reset  # again, from the saved state

`wtl test` without a flag refuses when the lab has unsaved changes (a running lab always has
them). `--throwaway` tests in a temporary copy of the saved state instead, deleted afterwards,
and leaves the lab and its unsaved changes alone (it also works while the lab runs).

To prepare a lab by hand, start it, change it and keep the result:

    wtl start --lab wintest/lab.json --mount X=./build/out
    wtl exec  --lab wintest/lab.json --as system --run X:/install.bat
    wtl stop  --lab wintest/lab.json                  # off; the install is kept, unsaved
    wtl start --lab wintest/lab.json                  # on again, with the install
    wtl save  --lab wintest/lab.json                  # stops it; the install is now saved

`--mount` makes a host folder a read-only drive on every machine; it is not remembered, so give
it on every `start`. `--on MACHINE` picks the machine (not needed with one). `save` and
`copy-thin` stop a running lab first, cleanly: Windows shuts down, members first, the DC last.
(`wtl stop --kill` cuts the power instead; the changes stay, but `save` and `copy-thin` refuse
such a lab until it was started and stopped again, or reset.)

**Thin copies.** `wtl copy-thin` makes a new lab from a lab's current state, unsaved changes
included, storing only what differs from its original. The source is not changed:

    wtl build     --lab school
    wtl copy-thin --lab school --name golden      # prints: golden
    wtl start     --lab golden --mount X=./app
    wtl exec      --lab golden --on CL1 --as system --run X:/install.bat
    wtl save      --lab golden
    wtl test      --config smoke.json --lab golden --throwaway   # golden is not touched

A thin copy expires after 30 days without use (`--expires 30d` or `never`; `wtl set` changes
it): a command warns about it, and it is deleted a week later at the earliest, unless it was
used again. `wtl delete --lab golden` deletes it at once. More, with renaming the machines of
a copy: [ENVIRONMENTS.md](ENVIRONMENTS.md). Every command: [CONFIG.md](CONFIG.md#commands).

## One machine (workgroup mode)

No domain, one Windows machine, logged on as a local user. This is the right default for
"does my program install and start on Windows Server 2019?":

```json
{
  "machines": {
    "WS2019": { "os": "2019", "logon": "tester" }
  },
  "users": {
    "tester": { "password": "Test!2026" },
    "admin2": { "password": "Second!2026", "groups": ["Administrators"] }
  }
}
```

- No `domain`, no `role: "dc"`: the lab is a workgroup. Users are local accounts; `groups` are
  local groups (`Administrators`, `Remote Desktop Users`, or new ones, which are created).
- One machine needs no `network`; it has internet through the host (NAT). For several
  workgroup machines that talk to each other, add `"network": { "subnet": "10.77.50",
  "lan_port": 47050 }` (they get .20, .21, ...).
- Steps: `"as": "system"` (full rights; installers), the default (the logged-on user, with a
  desktop), or `"as": "admin2"` (another local user, started with its password, no desktop).

`wtl` has `single-2012`, `single-2016`, `single-2019`, `single-2022`, `single-2025`,
`single-win10` and `single-win11` built in, so a project can also just say
`"lab": "single-2022"`.

## A domain (AD mode)

Give one Windows Server `"role": "dc"` and the lab becomes an Active Directory domain. Any
Server version can be the DC, and any OS a member. For example a Server 2012 R2 domain
controller with a Server 2019 member server:

```json
{
  "domain": "lab.local",
  "netbios": "LAB",
  "network": { "subnet": "10.77.40", "lan_port": 47040 },
  "machines": {
    "DC1":  { "os": "2012", "role": "dc" },
    "SRV1": { "os": "2019", "logon": "operator" }
  },
  "users": {
    "operator": { "password": "Oper!2026", "groups": ["Domain Admins"] },
    "appuser":  { "password": "Runs!2026app" }
  }
}
```

(that is the built-in lab `mixed`). `SRV1` joins `lab.local` and logs on as `LAB\operator`;
users are domain users; `"on": "DC1"` runs a step on the domain controller (with an explicit
`as`). Add more members (clients `win10`/`win11`, more servers) as more machines.

```json
{
  "lab": "mixed",
  "mount": { "X": "../build/out" },
  "steps": [
    { "on": "SRV1", "as": "system",  "run": "X:/install.bat" },
    { "on": "SRV1",                  "run": "X:/smoke.exe" },
    { "on": "SRV1", "as": "appuser", "run": "X:/smoke.exe" },
    { "on": "DC1",  "as": "system",  "run": "X:/check-ad.ps1" }
  ]
}
```

Every field of both files: [CONFIG.md](CONFIG.md).

## Roles and your own setup

A machine can carry server roles baked into the saved state, extra Windows features, and your own
setup scripts — so a test starts against a domain that already has a CA, a DHCP scope, a web
server, and whatever your scripts arranged. This is for testing against realistic infra, not
just a bare domain.

```json
{
  "domain": "pki.local", "netbios": "PKI",
  "network": { "subnet": "10.77.60", "lan_port": 47060 },
  "machines": {
    "DC1": { "os": "2019", "roles": ["ad-ds", "dhcp"], "dhcp": { "range": ".100-.199" } },
    "CA1": { "os": "2012", "roles": ["ad-cs", "iis"], "ad_cs": { "ca_name": "PKI-ROOT-CA" },
             "features": ["Telnet-Client"],
             "setup": [ { "run": "./setup/configure-ca.ps1" } ] },
    "CL1": { "os": "2016", "logon": "student" }
  },
  "users": { "student": { "password": "Pupil!2026" } }
}
```

- `roles`: `ad-ds` (the DC), `ad-cs` (an Enterprise Root CA; every member auto-enrolls a
  computer certificate and its users a user certificate), `dhcp`, `iis`. `role: "dc"` is still the short alias for `roles: ["ad-ds"]`.
- `features`: any `Install-WindowsFeature` name; an unknown one fails the build with the list.
- `setup`: your scripts (relative to the lab file), run once during the build after the join,
  roles and features, as `system` or a lab user.

Everything here is applied while the saved state is built and is part of it, so changing roles,
features or a setup script means `wtl rebuild --lab LAB` before the next test. `labs/pki.json` and
`examples/configs/pki-smoke.json` in win-test-lab are a worked example (a CA, DHCP, IIS, and
checks for the issued certificates, the web site and the scope). Full reference:
[CONFIG.md](CONFIG.md).

## Several Windows versions

One run file for every version, with the lab as a variable (see
[Variables and extends](CONFIG.md#variables-and-extends)):

```json
{
  "vars": { "WTL_OS": "single-win11" },
  "lab": "${WTL_OS}",
  "name": "smoke-${WTL_OS}",
  "mount": { "X": "./app" },
  "steps": [ { "as": "system", "run": "X:/setup.bat" }, { "run": "X:/smoke.exe" } ]
}
```

and a loop:

```bash
#!/usr/bin/env bash
# wintest/all.sh - run the smoke test on every Windows version, report each
set -u
cd "$(dirname "$0")"
rc=0
for v in 2012 2016 2019 win10 win11; do
    echo "=== $v"
    wtl build --lab "single-$v" || { rc=1; continue; }
    WTL_OS="single-$v" wtl test --config run.json --throwaway || rc=1
done
exit "$rc"
```

(`wtl build` does nothing for a lab that is built; `--throwaway` leaves each lab as it was.)

A version that needs something different can have its own file that `extends` the shared one
and changes only that: win-test-lab's `examples/configs/single-smoke.json` is such a shared file
(`WTL_OS=2022 wtl test --config examples/configs/single-smoke.json`, after
`wtl build --lab single-2022`), and `single-2003-smoke.json` extends
it with Server 2003's 32-bit build. The labs run one after the other; on a bigger host several
labs may run at once if their `lan_port`s differ (each VM gets the next free VNC display by
itself). (A `targets` matrix inside one run file does not exist yet.)

## Exit codes and results

| exit | meaning |
|------|---------|
| 0 | every step exited with its `expect_exit` (default 0) |
| 1 | at least one step did not |
| 2 | lab error: bad config, a machine failed to come up, a VM crashed |
| 3 | timeout (`timeout_min`, or `wtl test --timeout`) |

Results: `<state folder>/<lab>/runs/test/<YYYYmmdd-HHMMSS>-<the lab's id>/` (`-2`, `-3` after
it for another test of the lab in the same second; the name is also the steps' `WTL_RUN_ID`),
and `.../last` points at the newest; `wtl home` shows the state folder: `result.json` (every step with machine, user, exit
code, duration, ok, and the run's vars), `config.json`, and per machine `step<N>out.txt` /
`step<N>err.txt`, `screen.png`, `serial.log`. The test prints this path at the end. A lab keeps
its newest 20 results and its newest failed one. After `wtl test` (not `--throwaway`) the lab
stays up with the run's mounts, for a look over VNC or with `wtl exec`; `wtl stop --lab LAB`
stops it and keeps the changes, `wtl reset --lab LAB` discards them.

`wtl exec` returns the command's exit code (124: it ran past `--timeout`, 125: `wtl exec`
itself failed, 127: the program could not be started). Its output is also kept in
`<state folder>/<lab>/runs/exec/`.

## CI

Any CI system works if the runner is a Linux machine with KVM (cloud runners without nested
virtualization do not). A self-hosted GitHub Actions runner with `wtl` installed as above and
`WTL_HOME=/srv/wtl` in the runner's environment:

```yaml
jobs:
  windows-smoke:
    runs-on: [self-hosted, linux, kvm]
    timeout-minutes: 90
    steps:
      - uses: actions/checkout@v4
      - run: ./build.sh                          # produces build/out/
      - run: wtl build --lab single-2019         # nothing to do when it is built
      - run: wtl test --config wintest/run-2019.json --throwaway
      - if: always()
        run: cp -rL /srv/wtl/labs/state/single-2019/last wintest-results
      - if: always()
        uses: actions/upload-artifact@v4
        with: { name: wintest-results, path: wintest-results }
```

Build the base images and labs once on the runner beforehand (`wtl build --lab single-2019`),
so CI jobs only pay for the test itself. `--throwaway` tests in a temporary copy that is deleted
afterwards, so the lab stays as it was built. Tests of the same lab should not overlap: give the
job a `concurrency:` group per lab.

## Limits

- **ISOs are not redistributable**: every machine that runs labs downloads its own evaluation
  ISOs and builds its own base images; images and labs are never shared or checked in.
- **Evaluation licenses expire**: Windows Server evaluations (2012 R2 to 2025) run 180 days,
  counted from the base image's install (Windows 10 and 11 install as Pro, not activated: not
  an evaluation, so nothing is reported for them). Each machine reports the time left after its logon; `wtl list` shows when a
  lab's evaluation runs out (`[evaluation ends DATE]` in its NOTE; `wtl status` too, and
  `wtl status --json` as `eval_expires_at`), and `wtl start` warns a week ahead and once it has run out. Install the
  base image again before then (`wtl build-image --os 2019 --replace`; it refuses while labs are
  built on the old image, `--delete-labs` deletes them and their copies once the new image is
  installed, and refuses while one of them runs), then `wtl build` the labs again. Server 2003
  R2 and 2008 R2 report nothing: their images' evaluation ran out long ago, and they keep
  working with a watermark; a new image does not change that.
- **Disk**: about 10 GB per base image, a few GB per lab's saved state, a thin copy only what
  differs from its original, and the unsaved changes grow with use (`wtl reset` discards them);
  60 GB free is a comfortable minimum.
- **RAM and CPU**: 4 GB and 2 vCPUs per machine by default (3 GB for a DC), so a 3-machine lab
  wants 12 GB free; set `mem` / `cpus` per machine.
- **Getting files in and out**: mounted folders are read-only snapshots taken when a machine
  boots (a test's steps do not see later host edits; `wtl exec` refreshes them first), and the
  only way out is a step's stdout/stderr,
  at most 256 KiB per stream, over the serial line. Files a program writes (logs, dumps,
  reports) cannot be collected yet.
  - TODO: a small HTTP file exchange in `wtl`. Each test starts a server on the host; guests
    reach it at `10.0.2.2` through QEMU's NAT, with a per-run token. Steps upload files of any
    size into the run's results (`wtl-put C:\logs\app.log`, or `"collect": ["C:/logs/*.log"]`
    in the run file) and read the host's current files instead of the start-of-run copy. No
    root and no Samba, and it works the same on Linux, macOS and Windows hosts. An AD lab's DC
    has no NAT card, so it needs a second one or a member to relay.
- **Hosts**: see "Which host runs what" in the README. Linux + KVM is tested with every
  Windows; an Apple Silicon Mac is tested with Windows 11 on Arm; Windows hosts compile but
  are not tested.
