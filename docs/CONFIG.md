# Labs and run configs

Two small JSON files describe everything:

- a **lab** (a lab built into `wtl`, `labs/<name>.json` in the home, or a `lab.json` in your
  own project): the machines, the users, and either an AD domain or a workgroup. `wtl build`
  builds it once into its **saved state** (Windows installed, machines named, the domain
  created and joined or the local users made, everyone logged on), which every test then
  starts from.
- a **run config** (run file), any `<something>.json`: which lab to boot, which host folders
  to mount as drives, and which programs to run on which machine as whom.

Using it from another project: [USING.md](USING.md).

```
wtl build --lab school
wtl test  --config examples/configs/school-smoke.json
```

`build` makes the lab's saved state (once; already built, it does nothing). `test` boots the
lab from it, mounts the folders, runs the steps and reports each one. The lab then stays on,
and everything since the saved state is its **unsaved changes** (booting Windows already makes
some). `wtl test --config ... --reset` discards them and tests from the saved state again;
`--throwaway` tests in a temporary copy and leaves the lab alone. The same lab is used by any
number of run configs. More in [Commands](#commands).

Both files are strict: an unknown field, a misspelt machine or user name, a step on a drive
that is not mounted, two machines on one IP and the like are reported with the file name
**before anything boots**.

## Editor support (JSON Schema)

The schemas are in `schema/lab.schema.json` and `schema/run.schema.json` of the repository;
`wtl schema --dir DIR` writes them into any folder (e.g. your project's `wintest/`). Point a file at
its schema with a `$schema` field and editors such as VS Code validate and autocomplete it:

```json
{ "$schema": "../schema/lab.schema.json", ... }          // in labs/
{ "$schema": "../../schema/run.schema.json", ... }       // in examples/configs/
{ "$schema": "https://raw.githubusercontent.com/mxrguspxrt/win-test-lab/main/schema/run.schema.json", ... }
```

`wtl` ignores `$schema`. A path is relative to the JSON file itself.

## The lab file

A lab has one of two **modes**, decided by its machines:

- **AD mode**: one machine has `"role": "dc"`. It becomes the domain controller of a new
  forest (`domain`, `netbios` required); the other machines join the domain; `users` are
  domain users; machines log on as `LAB\<user>`. Any Windows Server version can be the DC,
  and any OS a member (a member server, or a Windows 10/11 client), in any mix.
- **Workgroup mode** (single mode): no machine has `role: "dc"`. There is no domain
  (`domain`/`netbios` must be absent); `users` are local accounts created on every machine,
  `groups` are local groups; each machine logs on as `<MACHINE>\<user>`. One machine needs no
  `network`.

An AD lab, `labs/school.json`:

```json
{
  "domain": "lab.local",
  "netbios": "LAB",
  "admin_password": "WinTest!2026",
  "network": { "subnet": "10.77.30", "lan_port": 47030 },
  "machines": {
    "DC1": { "os": "2019", "role": "dc" },
    "CL1": { "os": "2012", "logon": "student1" },
    "CL2": { "os": "2016", "logon": "student2" }
  },
  "users": {
    "student1": { "password": "Pupil!2026", "groups": ["Students"] },
    "student2": { "password": "Pupil!2026", "groups": ["Students"] },
    "teacher":  { "password": "Teach!2026", "groups": ["Teachers"] }
  }
}
```

A workgroup lab with one machine, `labs/single-2019.json`:

```json
{
  "machines": { "WS2019": { "os": "2019", "logon": "tester" } },
  "users":    { "tester": { "password": "Test!2026" } }
}
```

**The lab's name** names its state folder (`labs/state/<name>/`) and its VMs, and is what
`--lab` takes (`--lab` also takes the path of a lab file). A lab in win-test-lab's `labs/` is
called by its file name (`labs/school.json` is `school`). A lab file anywhere else gets its
file name plus a hash of its full path (`/home/me/myapp/wintest/lab.json` becomes e.g.
`lab-3f9a1c2b`), so two projects' `lab.json` never share a saved state; set `"name"` to choose
it yourself (then keep it unique). `wtl status --lab ./lab.json` (or `--config` a run file)
shows it; `wtl list` lists every lab.

| field | required | meaning |
|-------|----------|---------|
| `name` | no | The state folder / VM name (see above). `A-Z a-z 0-9 . _ -`. |
| `domain` | AD mode | DNS name of the new AD forest, e.g. `lab.local`. Must be absent in workgroup mode. |
| `netbios` | AD mode | NetBIOS domain name (1-15 of `A-Z 0-9 . _ -`); users log on as `LAB\student1`. Must be absent in workgroup mode. |
| `admin_password` | no (default `WinTest!2026`) | Password of the `Administrator`: the domain Administrator (also the DSRM password) in AD mode, every machine's local Administrator in workgroup mode. Must meet Windows' complexity rules and must not contain the account name. |
| `network.subnet` | AD mode, or several machines | First three octets of the lab's private /24, e.g. `10.77.30`. |
| `network.lan_port` | with `network` | Port of the lab's private LAN on the host: its UDP multicast port, on Windows the TCP port of `wtl`'s LAN hub (any free port; two labs that run at the same time need different ports). |
| `machines` | yes | The machines, keyed by **name**. The name is also the Windows computer name (1-15 of `A-Z 0-9 . _ -`). At most one has `role: "dc"`. |
| `users` | no | Domain users (AD) or local users on every machine (workgroup), keyed by user name. Default: none. |

Without `network` (a single workgroup machine) the machine has only the host's NAT network
(internet, no lab LAN). With it, every machine gets a second NIC on the private lab LAN.

A **machine**:

| field | default | meaning |
|-------|---------|---------|
| `os` | (required) | OS key from `lib/oslist.conf`: `2012`, `2016`, `2019`, `2022`, `2025`, `win10`, `win11`, `win11-arm64` (aliases like `2012r2`, `ws2019` work too). `win11-arm64` is Windows 11 on Arm: native on an Apple Silicon Mac, emulated elsewhere; it needs the virtio-win drivers (docs/ISOS.md). A machine with the `ad-ds` role (the DC) must be a Windows Server. |
| `roles` | `[]` | The server roles baked into this machine's saved state: any of `ad-ds`, `ad-cs`, `dhcp`, `iis` (see **Roles** below). Servers only. Mutually exclusive with `role`. |
| `role` | `"member"` | The compact alias for `roles`: `"dc"` means `roles: ["ad-ds"]` (the domain controller; at most one, and it makes the lab an AD lab); `"member"` means no roles. Mutually exclusive with `roles`. |
| `features` | `[]` | Windows feature names installed during the build with `Install-WindowsFeature`, e.g. `["Telnet-Client"]`. Servers only; an unknown name fails the build with the list of available features. |
| `setup` | `[]` | Scripts run once during the build, after the join / roles / features (see **Setup scripts** below). |
| `ad_cs`, `dhcp`, `iis` | (defaults) | Options for the matching role (see **Roles**). Ignored when the role is absent. |
| `logon` | Administrator | A user from `users` that this machine logs on as automatically; without one it logs on as Administrator (domain or local). The DC cannot set one. Steps run as this user by default. |
| `mem` | 3072 (DC), 4096 (others) | RAM in MB. |
| `cpus` | 2 | Virtual CPUs. |
| `ip` | DC `.10`, the others `.20`, `.21`, ... in file order | Static IP on the lab LAN: a full `a.b.c.d`, or just the last octet (`"55"` = `<subnet>.55`). Needs `network`. |
| `hostname` | the machine's key | Its Windows computer name, when it is not the key: 1-15 of `A-Z 0-9 -`, unique, not the domain's NetBIOS name. Set during the build; run files still name the machine by its key. (For a copy with other names, `wtl copy-thin --lab LAB --rename-machine KEY=NAME`.) |

A machine's Windows install comes from a base image, `images/<os>.qcow2`, one per OS for every
role: the image is generalized (sysprep), so each machine gets its own SID when its saved state
is built and a DC and its members can share it. `wtl build` installs missing images first
(`--updates` also installs Windows Update into them, which takes hours). (The VHD-imported
2003 and 2008 R2, and images an older wtl built, use `images/<os>-dc.qcow2` /
`images/<os>-client.qcow2`.)

### Roles

A machine lists the server roles it runs in `roles` (or, for the common domain controller,
the `role: "dc"` alias). Roles are installed and configured **during the build** and are part
of the saved state, so a running lab starts with the CA, DHCP scope, IIS site and so on already
up. Changing a machine's roles, features or setup scripts means rebuilding: `wtl rebuild --lab
LAB` (with `--delete-copies` if it has thin copies), then test again.

| role | what the build does | options |
|------|---------------------|---------|
| `ad-ds` | AD Domain Services: promotes this machine to the domain controller of a new forest. Makes the lab an AD lab (needs `domain`/`netbios`). One per lab. (`role: "dc"` is the alias.) | — |
| `ad-cs` | AD Certificate Services: an Enterprise Root CA. Needs an AD lab; the machine joins the domain, then installs the CA as a domain admin. With `autoenroll`, a domain GPO ("WTL Certificate Auto-Enrollment") turns on computer and user certificate auto-enrollment, and two templates are published: `Workstation` (computers; Domain Computers may auto-enroll) and `WTLUser`, a version 2 copy of the built-in User template (Windows never auto-enrolls the version 1 User template), with the UPN in the subject alternative name and auto-enroll for Domain Users. Members get a computer and a user certificate shortly after logon. | `ad_cs`: `ca_name` (default `<NETBIOS>-ROOT-CA`), `key_length` (2048), `validity_years` (5), `autoenroll` (true) |
| `dhcp` | DHCP server: a scope for the lab subnet (router and DNS = the DC), authorized in AD when there is a domain. | `dhcp`: `range`, the scope as last octets within the subnet, `".<start>-.<end>"` (default `.100-.199`) |
| `iis` | IIS web server: `Web-Server` + the management console (and ASP.NET 4.5 where available), the default site serving a test page reachable at `http://<machine>/` from other lab machines. | `iis`: `site_path` (default `C:\inetpub\wwwroot`) |

`ad-cs` needs an AD lab; a standalone (workgroup) CA is not supported yet. A standalone CA
would be a reasonable follow-up.

### Setup scripts

`setup` runs your own scripts once during the build, in order, after the machine has joined,
installed its roles and installed its features:

```json
"setup": [
  { "run": "./setup/harden.ps1" },
  { "run": "setup/seed-data.bat", "args": "--demo", "as": "operator" }
]
```

| field | default | meaning |
|-------|---------|---------|
| `run` | (required) | The script, **relative to the lab file**: `./setup/x.ps1`, `setup/x.bat`. `.exe .bat .cmd .ps1 .msi`. It is staged onto the control disc and run during the build (not from a host mount). |
| `args` | none | Command-line arguments, as one string. |
| `as` | `"system"` | Who runs it: `"system"` (full rights) or a lab user (a domain user in AD mode). |

A setup script that exits non-zero (or times out) fails the build with its output, like a
failed step. Because setup scripts run while the saved state is being built, their effects are
baked in and every test starts with them already applied.

### Build order

The saved state is built in stages so dependencies line up: the **DC** first (AD DS + forest +
users, then its own roles such as `dhcp`); then the **other machines** join and, if they have
any, run their `configure` stage (roles like `ad-cs`/`iis`, then features, then setup scripts)
as the Administrator before switching to their logon user; finally each machine logs on as its
final user and the saved state is written. At the start of a **test**, members in an AD lab run
`gpupdate /force`, `certutil -pulse` and `certutil -user -pulse` before the steps. Enrollment
still finishes in the background, so a step that needs a certificate should wait for it for a
minute or two (as `examples/pki/*-cert.ps1` do).

A **user**:

| field | default | meaning |
|-------|---------|---------|
| `password` | (required) | Must meet Windows' complexity rules (8+ characters from 3 of: upper, lower, digit, symbol) and must not contain the user name (checked before boot). |
| `groups` | `[]` | AD mode: domain groups besides Domain Users (`"Domain Admins"` makes an administrator). Workgroup mode: local groups besides Users (`"Administrators"`). A group that does not exist yet is created. |

The labs in `labs/`:

| lab | mode | machines |
|-----|------|----------|
| `single-2012`, `single-2016`, `single-2019`, `single-2022`, `single-2025`, `single-win10`, `single-win11`, `single-win11-arm64` | workgroup | one machine of that version, logged on as the local user `tester` |
| `mixed` | AD | DC1 (Server 2012 R2) + SRV1 (Server 2019 member server, logs on as `LAB\operator`, a Domain Admin); also the user `appuser` |
| `school` | AD | DC1 (Server 2019) + CL1 (2012 R2, logs on as student1) + CL2 (2016, student2); users student1, student2, teacher |
| `2012`, `2016`, `2019` | AD | a DC + one member of that version, logged on as `student`; `labadmin` is a Domain Admin |
| `win10`, `win11` | AD | a 2019 DC + a Windows 10 / 11 member (win11 boots UEFI) |
| `pki` | AD | DC1 (2019, `ad-ds` + `dhcp`) + CA1 (2012 R2, `ad-cs` Enterprise Root CA with auto-enrollment + `iis`) + CL1 (2016, logs on as `student`). `examples/configs/pki-smoke.json` checks the certs, the web site and the DHCP scope. |

Another lab: copy one, change the machine names (and for a LAN `network.subnet` and
`network.lan_port`), `wtl build --lab` it and test a run file that names it.

## The run config

```json
{
  "lab": "school",
  "name": "school-smoke",
  "wait": 120,
  "timeout_min": 90,
  "mount": { "X": "../smoke-test/out" },
  "steps": [
    { "on": "all",          "as": "system",   "run": "X:/setup.bat" },
    { "on": "CL1",          "as": "student1", "run": "X:/smoke.exe" },
    { "on": ["CL1", "CL2"],                   "run": "X:/smoke.exe" },
    { "on": "DC1",          "as": "system",   "run": "X:/smoke.exe", "expect_exit": 0 }
  ]
}
```

| field | default | meaning |
|-------|---------|---------|
| `extends` | none | A run file this one builds on, relative to this file: see [Variables and extends](#variables-and-extends). |
| `vars` | `{}` | Variables for `${WTL_NAME}` in the file and for the steps' environment: see [Variables and extends](#variables-and-extends). |
| `lab` | (required, here or in the file it extends) | The lab to boot: a name (`"school"` = `labs/school.json` in the home, else the lab `school` built into `wtl`; or a thin copy, `"golden"`, `"school-k7q3"`, see [ENVIRONMENTS.md](ENVIRONMENTS.md)) or a path to a lab file, relative to this run file (`"./lab.json"`, `"../labs/ad.json"`). Anything with a `/` or `\`, or ending in `.json`, is a path. `wtl test --config FILE --lab NAME` overrides it; `--throwaway` tests in a temporary thin copy of it. |
| `name` | the file name without `.json` | A label for the run. |
| `wait` | 60 | Seconds a step may run before it counts as "still running" (see `keep_running`). `wtl test --wait 2m` overrides it (not a step's own `wait`). |
| `timeout_min` | 60 | Give up on the whole test after this many minutes. `wtl test --timeout 90m` overrides it. |
| `mount` | `{}` | Host folders as drives in the guests: `{ "X": "./app" }`. A relative path is relative to the run file. |
| `steps` | (at least one) | The programs to run, top to bottom. |

**Mounts.** Each folder becomes a read-only CD-ROM drive with exactly that letter, on every
machine that has a step (all the run's drives, so a script on `Y:` can install `X:\app.msi`);
a machine without steps gets none. `wtl start --config FILE` puts them on the same machines
(those with steps), while `wtl start --mount` puts its folders on every machine. Letters are
`A`-`Z`, but `C:` (system) and `D:` (the lab's control disc) are reserved. When Windows gave
the letter to another volume already, that volume moves: one of `wtl`'s own discs (a label
starting with `WTL`: another mount, `wtl exec`'s drive, the control disc) to a free letter that
none of the run's mounts uses, so it stays reachable; any other volume loses its letter (Server
2003 R2: every such volume loses it). Each machine has room for a number of folders, the same
for a run file and for `wtl start --mount`:

| machine | folders it can mount |
|---|---|
| x64, UEFI (`win11`) | 4 |
| x64, BIOS (Windows Server 2012 R2 to 2025, `win10`) | 2 |
| Server 2003 R2 and 2008 R2 (imported VHDs) | 2 |
| arm64 (`win11-arm64`) | 4 |

That is the machine's CD-ROM slots, less the control disc and `wtl exec`'s drive. More is an
error before anything boots. (`wtl` 0.8.0 allowed 3 on every machine.)

A mount is a **snapshot taken when the machine boots**: the guest cannot write to it, and host
edits after that are not seen by a test's steps. `wtl exec` refreshes the mounted folders
before its command, so it sees the host's current files. Mounts last until the lab is stopped
and are not remembered: give them again on every `wtl start`. (This is how folders reach the
guests without Samba or root on the host.)

A **step**:

| field | default | meaning |
|-------|---------|---------|
| `run` | (required) | The program. A path with a drive: `X:/setup.bat`, `X:\app\run.exe`, `C:\Windows\System32\whoami.exe`, on a mounted drive or `C:`, ending in `.exe`, `.bat`, `.cmd`, `.ps1` or `.msi`; `/` and `\` both work. Or a name without a folder: a `cmd` built-in (`dir`, `echo`, `del`, ...) or a program on the guest's PATH (`ipconfig`, `whoami.exe`, a program an earlier step installed). How each is started is in the table below. Names need Windows Server 2012 R2 or newer. |
| `on` | `"all"` | Where: a machine name, a list of names, or `"all"` (every machine except the DC). |
| `as` | the logged-on user | Who: `"system"` (the SYSTEM account: full rights, can install anything), or a user from the lab's `users` (a domain user in AD mode, a local user in workgroup mode). The machine's logged-on user (its `logon` user, else Administrator) runs in its desktop session; any other user is started with that user's password (no desktop). A step on the DC needs an explicit `as`. |
| `args` | none | Command-line arguments, as one string. |
| `expect_exit` | 0 | The exit code that counts as success. |
| `wait` | the run's `wait` | Seconds before this step counts as still running. |
| `keep_running` | `false` | If true, a program still running at `wait` counts as OK and is left running (servers, GUI apps). Otherwise it is stopped and the step fails with `timeout`. |

**How a program is started** (the same for `wtl exec`):

| `run` | started as |
|---|---|
| `.exe` (and a `.com` found on the PATH) | directly: `"<path>" <args>` |
| `.ps1` | `powershell.exe -NoProfile -ExecutionPolicy Bypass -File "<path>" <args>` |
| `.bat`, `.cmd` | `cmd.exe /d /c ""<path>" <args>"` |
| `.msi` | `msiexec.exe /i "<path>" /qn /norestart <args>` |
| a `cmd` built-in | `cmd.exe /d /c <name> <args>` |
| any other name | looked up on the PATH, then started as above by its type |

The built-ins are `assoc call cd chdir cls copy date del dir echo erase for ftype if md mkdir
mklink move path popd pushd rd ren rename rmdir set start time title type ver verify vol`, in
any case. As in `cmd`, they win over a program of the same name. Any other name is looked up as
given if it ends in `.exe .com .bat .cmd .ps1 .msi`, else with `.exe`, `.com`, `.bat`, `.cmd`
added, in each PATH folder in turn. The PATH is read from the registry when the step starts, so
a program an earlier step installed is found: the machine's PATH, and for the logged-on user
also that user's own, with each `%NAME%` in it expanded from the registry's variables. A
program not found fails the step with `launchfail`. A built-in, or a program found on the
PATH, starts in the user's profile folder (`C:\WTL\run` as `system`, the public profile
`C:\Users\Public` as another user); a path with a drive starts in its own folder. `wtl exec`
also takes a UNC path (`\\DC1\NETLOGON\logon.bat`), started like a path from the profile folder.

`args` reaches the program as written (after `${...}` in the run file is replaced). A `.bat`,
`.cmd` or built-in runs in `cmd.exe`, which interprets `%`, `&`, `|`, `<`, `>`, `^` and quotes in
it. For anything with nested quotes, put the command in a script on a mounted drive and run that.

`msiexec` exits 3010 when the install worked but needs a restart. That is not 0: a step that
expects it says `"expect_exit": 3010`.

**Order.** Each machine runs its own steps in the order they appear in the file. Different
machines run at the same time, so a step on CL2 does not wait for an earlier step on CL1.
`wtl test` exits 0 if every step returned its `expect_exit`, 1 if any did not.

### Variables and extends

One run file can serve several cases: its `vars` are its parameters, set from the host's
environment when you run it.

```json
{
  "vars": {
    "WTL_OS": "single-win11",
    "WTL_BUILD_DIR": null,
    "WTL_EXAMPLE_SECRET": { "secret": true }
  },
  "lab": "${WTL_OS}",
  "name": "smoke-${WTL_OS}",
  "mount": { "X": "${WTL_BUILD_DIR}" },
  "steps": [
    { "as": "system", "run": "X:/setup.ps1", "args": "-Secret ${WTL_EXAMPLE_SECRET}" }
  ]
}
```

```bash
wtl build --lab single-2022
WTL_OS=single-2022 WTL_BUILD_DIR=$PWD/out WTL_EXAMPLE_SECRET=s3cr3t wtl test --config smoke.json --reset
```

- **Declaring.** A name is `WTL_` + `A-Z 0-9 _`, and not one of `wtl`'s own settings
  (`WTL_HOME`, `WTL_MEM`, `WTL_PASSWORD`, ...). The value is the default: a string, `null` for
  one that must be set, or `{ "default": ..., "secret": true }`. A host environment variable of
  the same name wins. A value is one line (no line breaks).
- **Using.** `${WTL_NAME}` in any string value (not in keys, `vars` or `$schema`) is replaced by
  its value; the name must be declared. `$${` is a literal `${`, and any other `$`
  (`$env:PATH`, `${env:TEMP}`) is left alone. The value goes in as it is: quote it in `args`
  when it may contain spaces (`"args": "-Dir \"${WTL_DIR}\""`). The result is checked like
  anything typed into the file (lab names, mount letters, the `run` extensions). A relative
  `mount` folder from a variable is relative to the run file, as usual.
- **In the guest.** Every declared variable is also set in each step's environment, so a
  script can read `$env:WTL_OS` (or `%WTL_OS%`) as well as take it as an argument. Nothing
  else from the host's environment reaches the guest. `wtl` adds its own to every step:
  `WTL_ENVIRONMENT` (the lab's name; a thin copy's own name), `WTL_ENVIRONMENT_ID`, `WTL_MACHINE` (the
  machine's key in the lab file), `WTL_HOSTNAME` (its Windows computer name), `WTL_HOST_<KEY>`
  (every machine's computer name, e.g. `WTL_HOST_CA1`) and `WTL_RUN_ID`; these names cannot be
  declared.
- **Computer names in the run file.** `${WTL_HOST_<KEY>}` in a step's `run` or `args` or in a
  `mount` folder is that machine's computer name (the lab's, or a renamed copy's), so
  `"args": "http://${WTL_HOST_CA1}/"` works in every copy.
- **Secrets.** A `secret` variable is shown as `***` in `result.json`, in `wtl`'s output and in
  its error messages; once secret in a base file, it stays secret. The guest gets the real
  value, so a script that prints it puts it in its step output files (the output lines
  `wtl test` shows while a step runs have it as `***`, when the program writes it in UTF-8,
  UTF-16 or the code page 1252, 850 or 437). The value is also on the
  machine's control disc in the lab's state folder while the lab exists (as the lab users'
  passwords are).
- **Results.** `result.json` lists every variable with the value the run used.

A run file may build on another with `extends`:

```json
{ "extends": "./smoke-base.json", "vars": { "WTL_OS": "single-2022" } }
```

- The path is relative to the file, local files only, no variables in it; a base may extend
  another (at most 8 deep, no loops).
- The base's keys are the defaults. Objects (`mount`, `vars`) merge key by key, the child's key
  winning; anything else (`steps` included) is replaced whole.
- Paths in a base file (`lab` when it is a path, the `mount` folders) are relative to the base
  file, wherever the child is.
- `vars` merge too: the child's default wins, the host's environment wins over both, and every
  file's `${WTL_NAME}` gets the final values.

**A lab built before step variables** (by `wtl` 0.2 or older) still substitutes `${...}`,
and steps run as the logged-on user get the variables (and `WTL_ENVIRONMENT`...) in their
environment. Steps run as `"system"` or as another user do not, because the SYSTEM worker is
part of the saved state; `wtl test` warns, and `wtl rebuild --lab LAB` fixes it (for a thin
copy: `wtl rebuild --lab ORIGINAL --delete-copies`, then a new `wtl copy-thin`).

## What a test produces

`<state folder>/<lab>/runs/test/<YYYYmmdd-HHMMSS>-<the lab's id>/` (a thin copy's own id;
another test of the lab in the same second gets `-2`, `-3` after it), and
`<state folder>/<lab>/last` points at the newest; the state folder is `labs/state/` in the
home, see `wtl home`. That folder name is the run id (`WTL_RUN_ID`). A `--throwaway` test puts
its results with the lab it copied.

    result.json          the summary: lab (the original), environment (the lab tested: a
                         thin copy's own name) and its id, the machines' computer names,
                         config, run id (the folder's name), vars (a secret one as ***),
                         status ok|failed|timeout|error (running while the test runs), and
                         one record per step, by machine then n: machine, user
                         (system|logon|user), n, script, exit, expect_exit, secs, ok
    events.jsonl         what happened, one JSON object a line (below)
    config.json          a copy of the run config (as written: ${...} and extends unresolved)
    <machine>/step1out.txt, step1err.txt, ...   each step's stdout / stderr
    <machine>/stdout.txt, stderr.txt             empty (streams outside a step)
    <machine>/screen.png                         the machine's screen at the end
    <machine>/serial.log                         the full guest event log

`result.json` is there from the start, with status `running` and no steps; it is written
again after each step ends (still `running`) and when the test ends, each time whole (a
temporary file renamed over it, so a reader never sees half a file). A step's `exit` is the
program's exit code, `running` (`keep_running`, still running at its wait), `timeout` (it hit
its own `wait` and was stopped), `launchfail` (it could not be started), or `unfinished`: the
test broke off while the step ran (the test's time limit, the guest's `LAB_FAIL` / `ERROR`, a
VM that went away, Ctrl-C, another error). Such a test has status `timeout` (its time limit)
or `error`, keeps every step that ended (on every machine, as far as its guest had sent), and
lists each one that started and did not end as `unfinished`, with `secs` since it started and
`ok: false`. A machine runs its steps as soon as it is up, while the others still boot, so a
test whose boot fails (a member that does not join or log on) keeps the steps the machines
already up ran. A step that runs again (it rebooted the machine, and the guest runs the steps
again) starts over: it is listed once, with its last run, and its output files hold that run. An older guest does not say when
a step starts, so with it a step that did not end is not listed. A
`result.json` still `running` after the test: `wtl` itself was killed.

`events.jsonl` gets a line as each thing happens. Every line has `at` (local time with
milliseconds, `2026-12-27T13:13:22.123+02:00`) and `event`, then:

    test_start     id, lab, config, run_id (as in result.json), steps: the planned steps
                   [{machine, n, as, script, expect_exit}] by machine then n
    ready          (nothing more) every machine is up; a machine up before the others may
                   have begun its steps already (their events come before this one)
    step_start     machine, n, as, script: the guest started a step; again: true when it
                   runs the step again (it starts over)
    step_end       machine, n, as, script, exit, expect_exit, secs, ok: a step ended
    machine_done   machine, steps: a machine's steps are all done (steps = how many)
    guest          machine, name, fields {key: value}, text: any other guest event while the
                   steps run (LAB_MOUNT, LAB_POLICY, LAB_FAIL, ...; never the OUTPUT chunks)
    test_end       status (as in result.json), exit_code (wtl's), steps (how many listed)

Secret values are `***` in it, as in result.json.

While a step runs `wtl test` shows its output on stderr a line at a time as the guest sends
it, prefixed with the machine and step number (`  [CL1 2] installing...`, stderr as
`  [CL1 2 stderr] ...`), after a line `[CL1 system] X:\setup.bat: started (step 2)`, and
writes it to `<machine>/step<n>out.txt` / `step<n>err.txt` as it comes. At the end those files
are decoded once more from the serial log. Up to 256 KiB of each stream reaches the host. An
older guest sends a step's output only when the step has ended: the same, just later.

A lab keeps its newest 20 test results, and its newest failed one however old it is; older
ones are deleted after a test, with a line that says so. `wtl exec` keeps each command's
output in `<state folder>/<lab>/runs/exec/<time>-<id>/` (`stdout.txt`, `stderr.txt`, and
`result.json` with the real exit code), the newest 20.

After a test the lab stays on with the run's mounts, so you can look around over VNC (the
addresses are printed) or with `wtl exec`. `wtl stop --lab LAB` shuts it down and keeps its
unsaved changes; `wtl reset --lab LAB` discards them. A `--throwaway` test's copy is stopped
and deleted at its end.

## Commands

A lab has two layers:

- its **saved state**: what `wtl build`, `wtl copy-thin` or the last `wtl save` made. It is
  only read while the lab runs.
- its **unsaved changes**: everything since then. `stop` and `start` keep them, `save` makes
  them part of the saved state, `reset` discards them. A lab has unsaved changes once it was
  started after its last `build`, `save` or `reset` (booting Windows already changes the
  disk).

A lab is **cleanly stopped** when Windows shut down on every machine. It is not after
`stop --kill`, or when a VM ended any other way (QEMU crashed, the host restarted). `save` and
`copy-thin` need a cleanly stopped lab; starting and stopping it, or `reset`, makes it clean
again.

    wtl build     --lab LAB      build its saved state (already built: nothing to do)
    wtl start     --lab LAB      power it on where it was, with its unsaved changes
    wtl exec      --lab LAB --on M --run PROGRAM [--args "..."]   one command on a running lab
    wtl stop      --lab LAB      shut Windows down cleanly, members first, the DC last
    wtl save      --lab LAB      make its unsaved changes part of its saved state
    wtl reset     --lab LAB      power it off and go back to its saved state
    wtl test      --config FILE  run a run file's steps on its lab and report pass or fail
    wtl copy-thin --lab LAB      a new lab from LAB's current state, a thin copy
    wtl set       --lab LAB      its note, or when a thin copy expires
    wtl rebuild   --lab LAB      delete it and build it again
    wtl delete    --lab LAB      delete it: its disks, unsaved changes and results
    wtl list                     every lab: original, running or off, unsaved changes, size,
                                 expiry, note
    wtl status    --lab LAB      one lab: its state, machines (running / off, VNC), copies,
                                 last test

- `--lab` is a lab name (every name `wtl list` shows, `labs/NAME.json` in the home, a lab
  built into `wtl`) or the path of a lab `.json`. `start`, `stop`, `exec` and `status` also
  take `--config FILE` instead: the lab the run file names (`start` then mounts the run file's
  folders on the machines that have steps, and runs no steps).
- Times have a unit: `30s`, `15m`, `2h`, `30d`.
- stdout has only a command's result (the output of `exec`, `list` and `status`, the new
  lab's name from `copy-thin`); all other messages go to stderr. `list` and `status` take
  `--json`.
- `wtl <command> --help` lists every option.

**build, rebuild, delete.** `build` installs missing base images first; `--updates` also
installs Windows Update into them (hours). `--timeout` (default 2h) counts from when the base
images exist. `--show` opens the machines' windows instead of printing VNC addresses.
`rebuild` and `delete` refuse while the lab runs; `rebuild` of a thin copy is an error (delete
it and `copy-thin` again). `delete` also works on an original or a copy whose lab file is gone
(or no longer loads), as long as `wtl list` shows it: it refuses while that lab runs (and
names the QEMU pids to end, as `wtl stop` cannot open it), and `--delete-copies` works as usual.

**build-image.** `wtl build` installs a missing base image itself; `wtl build-image --os OS`
installs one now (`--updates`, `--iso`, `--name`, `--timeout`, default 12h). An image that
exists is kept unless `--replace` is given, which installs it again. Labs whose disks are built
on the old image would break, so `--replace` refuses while there are any, unless
`--delete-labs` is given: that deletes them and their copies once the new image is installed
(the copies before their originals, and nothing at all unless every one of them could be
locked). `--delete-labs` refuses while one of them runs, before the install and again before
the swap; it never stops a lab. The new install is staged next to the old image
(`<image>.qcow2.partial`, `<image>.vars.fd.partial`, `<image>.json.partial`, and
`<image>.swap.json`) and swapped in at the end, under the image's lock, which `wtl build` and
`wtl rebuild` hold while they make disks on the image. Just before the swap the labs on the
image are looked up again: one that was built on it during the install was not confirmed, so
the swap is refused and the new install is kept. Running the same `wtl build-image ...
--replace` again swaps the kept install in without installing again. A swap that was cut off
halfway is finished by the next `wtl build-image` or `wtl build` that uses the image; running
the same `wtl build-image ... --replace` again finishes it and installs nothing. One
`wtl build-image --replace` of an image runs at a time: a second one is refused at once.

**start.** Never builds. Machines that run already are left alone. The DC boots first, then
the members; `start` waits for their logon (`--timeout`, default 30m, or 3h when a machine it
boots is emulated, i.e. has no hardware virtualization for its CPU). `--mount X=./app` mounts
a host folder as drive `X:` on every machine; repeat it for more (the limit is under
[the run config](#the-run-config)'s mounts). `--config FILE` instead mounts the run file's
folders on the machines that have steps, as `wtl test` does. Mounts are not remembered: give
them on every `start`. `--show` opens the windows. `--mount`, `--config` or `--show` on a lab
whose machines run with other mounts or windows is refused: stop it first. It warns when a
machine's Windows evaluation has run out or runs out within 7 days (Server 2012 R2 and newer:
each one reports it after its logon, and `wtl` keeps it in `<machine>.license.json`).

**stop.** Waits up to 6 minutes (longer for an emulated machine) for each machine to power
off. If one does not, `stop` leaves it running, names it and exits 1; `stop --kill` cuts the
power (the changes are kept, but the lab is not cleanly stopped).

**save, copy-thin, reset.** `save` and `copy-thin` stop a running lab first (and say so; it
stays off), so the DC and its members are consistent. If a machine does not shut down in time,
they give up before touching any disk. UEFI variables are part of the state, like the disks.
A `save` that was cut off (`wtl` killed, the host lost power) is finished by the next command
on that lab (or on a copy of it), holding the saved state's exclusive lock, so it is refused
while a `copy-thin` or a `--throwaway` test reads that saved state. If a file the save had
merged is lost, `wtl` refuses to finish it and says so: nothing more is changed, the unsaved
changes are kept, and deleting the journal it names gives that save up.

- `copy-thin` makes a new lab, a **thin copy**, which stores only what differs from its
  original and reads the rest from it. Its saved state is LAB's current state, unsaved changes
  included; LAB keeps its saved state and its unsaved changes. `--name golden` names it
  (default: the original's name and 4 random characters, `school-k7q3`), and stdout gets the
  name. `--note` describes it. `--rename-machine CL1=CL9` gives a machine a new Windows
  computer name in the copy (it boots, renames and shuts down: minutes). More in
  [ENVIRONMENTS.md](ENVIRONMENTS.md).
- A thin copy expires after 30 days without use (`--expires 30d`, or `never`; `wtl set`
  changes it). The first `start`, `test` or `copy-thin` that finds it expired warns, and one
  at least 7 days later deletes it. Originals never expire.
- An original with thin copies cannot `save`, `rebuild` or `delete`, because its saved state
  is what they read: these list the copies and refuse. `--delete-copies` deletes them first.

**test.** Never builds.

- no flag: tests in the lab, and refuses when the lab has unsaved changes (a running lab
  always has them).
- `--reset`: discards the unsaved changes first. This is how to repeat a test.
- `--throwaway`: tests in a temporary thin copy of the lab's saved state, deleted afterwards.
  It works while the lab runs; its unsaved changes are neither used nor touched.
- `--lab` tests in another lab than the run file names; `--wait` and `--timeout` override the
  file's `wait` and `timeout_min`; `--show` opens the windows.

Exit codes: 0 ok (every step passed), 1 a step failed (or `stop` could not power a machine
off), 2 error, 3 timeout. `wtl exec`: below.

### wtl exec

    wtl exec --lab school --on CL1 --run X:/smoke.exe --args "--fast"
    wtl exec --lab school --on CL1 --as system --run ipconfig --args /all
    wtl exec --lab school --on CL1 --powershell 'Get-Service WinRM | Select-Object Status'
    wtl exec --lab school --on CL1 --powershell-file check.ps1

Runs one command on a machine of a running lab and prints its output (not on Server 2003 R2
and 2008 R2).
`--run` is started like a step's `run` (the table under [the run config](#the-run-config)).
`--on` can be left out when the lab has one machine. `--as` is `logon` (the machine's
logged-on user, the default), `system` or a lab user. `--timeout` (default 10m) stops the
command. The mounted folders are refreshed first, so the host's current files are used
(`--no-refresh` skips that). With `--config`, the run file's variables are set in the
command's environment. `--results DIR` keeps `stdout.txt`, `stderr.txt` and `result.json` in DIR
instead of the lab's `runs/exec/<id>/`.

`--powershell TEXT` (any number of lines) or `--powershell-file FILE` (a file on this computer;
it need not be on a mounted folder) runs PowerShell in place of `--run` and `--args`. It starts
in the root of the first mounted drive. Its first error ends it, with the error on stderr and
exit code 1 (`$ErrorActionPreference = 'Continue'` as its first line lets it go on); without one
its exit code is that of the last program it ran.

Commands run side by side, also on one machine, except in a lab started by wtl 0.11.0 or older.
One whose mounted folder changed waits until no other command runs on the machine, since those
may be reading the old files; `--no-refresh` runs it at once, with the old files.

`--args` is one string and reaches the program unchanged: `wtl` adds no quotes and replaces no
`${...}` (read a variable in the guest instead: `%WTL_MACHINE%`, `$env:WTL_MACHINE`). Quote it
once for the host's shell; in bash, single quotes keep everything inside as it is:

| the program should get | in bash |
|---|---|
| `/all` | `--args /all` |
| `-Verbose` | `--args -Verbose` |
| `-Name "My App" -Force` | `--args '-Name "My App" -Force'` |
| `"C:\Program Files\app"`, one argument with a space | `--args '"C:\Program Files\app"'` |
| a quote inside a quoted argument | `--powershell` or `--powershell-file` (above) |

A `.bat`, `.cmd` or built-in gets `--args` through `cmd.exe`, which interprets `%`, `&`, `|`,
`<`, `>`, `^` and quotes in it: `--args '%TEMP%'` is the guest's temp folder, and
`--run echo --args 'a & del x'` also runs `del x`. An `.exe`, `.ps1` or `.msi` gets the string
as its command line, which the program splits by the usual Windows rules (spaces separate,
`"..."` groups). For anything with nested quotes, use `--powershell` or `--powershell-file`.

Exit: the command's exit code; 124 when it ran past `--timeout` and was stopped, 125 when
`wtl exec` itself failed (the lab is not running, a bad option, ...), 127 when the program
could not be started, 130 after Ctrl-C. Linux and macOS pass on only 0-255, so any other code
(such as `msiexec`'s 3010) is 1 there; the real code is printed and kept in the result's
`result.json`.
