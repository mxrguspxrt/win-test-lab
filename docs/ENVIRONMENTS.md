# Thin copies: many labs from one, in seconds

A lab is built once from its lab file (`wtl build`). From it, `wtl copy-thin` makes as many
**thin copies** as you like, with no lab files of their own: each is a lab of its own (every
machine, the domain, the CA), made in seconds, running on its own private network.

```
wtl build     --lab school
wtl copy-thin --lab school
  school-k7q3
wtl copy-thin --lab school --name exp42 --note "new installer on the 2016 client"
  exp42
```

`copy-thin` prints only the new lab's name on stdout (`name=$(wtl copy-thin --lab school)` works
in a script); everything else goes to stderr, such as when the copy expires:

```
lab exp42: a thin copy of school (its saved state)
lab exp42 expires after 30d without use (wtl set --lab exp42 --expires never keeps it)
```

## Saved state and unsaved changes

Every lab, an original or a copy, has two layers:

- **Saved state:** what `build`, `copy-thin` or the last `save` made.
- **Unsaved changes:** everything since the lab was started after that. `stop` keeps them (the
  next `start` goes on with them), `save` makes them part of the saved state, `reset` discards
  them. Booting Windows already changes the disk, so a lab that was started has unsaved changes.

`copy-thin` takes both: the copy's saved state is the source's current state, unsaved changes
included. The source keeps its saved state and its unsaved changes; a source without unsaved
changes stays that way. A running source is shut down first (cleanly, the members first, the DC
last) and stays off. A source that was not cleanly stopped (`wtl stop --kill`, or QEMU or the
host died) is refused: start and stop it, or `wtl reset` it.

```
wtl start     --lab school --mount X=./app
wtl exec      --lab school --on CL1 --as system --run X:/install.bat
wtl copy-thin --lab school --name golden     # stops school; golden has the change, saved
wtl reset     --lab school                   # school still had it, unsaved; now it is clean
```

## A copy is a lab

Every command takes a copy's name as `--lab`, and `--on` picks one of its machines:

```
wtl start  --lab exp42 --mount X=./app        # power it on, with its unsaved changes
wtl exec   --lab exp42 --on CL1 --run X:/check.bat
wtl stop   --lab exp42                        # shut it down, keep its unsaved changes
wtl save   --lab exp42                        # make them its saved state
wtl test   --config smoke.json --lab exp42    # run a run file's steps in it; it stays on
wtl status --lab exp42                        # its machines, VNC addresses, last test
wtl status --lab exp42 --on CL1               # one machine
wtl reset  --lab exp42                        # power off, discard the test's changes
wtl delete --lab exp42                        # delete it: disks, unsaved changes, results
```

- **Fast and small.** A thin copy stores only the blocks that differ from its original and reads
  the rest from it: no reinstall, no build, and it takes only the disk space its own changes
  need.
- **Flat.** Every thin copy sits directly on its original, also when it is made from another
  copy: `wtl copy-thin --lab exp42` copies exp42's current state, and the new copy reads from
  `school`, not from exp42. Changing or deleting one copy never affects another.
- **Isolated.** Each copy of a lab with a network gets its own private LAN, so `school`, `school-k7q3` and `exp42` run
  side by side and never see each other, although their machines have the same names and IPs.
- **Named for you.** Without `--name`, the name is the original's plus 4 random characters
  (`school-k7q3`); with `--name exp42` it is exactly `exp42`. Names use `A-Z a-z 0-9 . _ -`. A
  name belongs to one lab: `copy-thin` refuses a name that a lab, a lab file or a built-in lab
  has, and `wtl build` refuses a lab whose name a copy already has. Nothing is ever overwritten.
  Every lab also has a random 8-character id, so two people's `exp42` never look the same.
- **The original stays put.** While copies read from it, an original's saved state can't
  change: `wtl rebuild`, `wtl delete` and `wtl save` on it list the copies and refuse.
  `--delete-copies` deletes them first and then goes on (refused if one of them runs). A copy
  itself has no lab file to build from, so `wtl rebuild` on it is an error: delete it and copy
  again.
- **Throwaway copies.** `wtl test --config FILE --throwaway` runs a run file in a temporary thin
  copy of the lab's saved state and deletes it afterwards. It also works while the lab runs; its
  unsaved changes are neither used nor touched. The results are kept with the lab it copied.

Inside, a copy is exactly its source: the same computer names (`DC1`, `CL1`), the same domain,
IPs and CA. What tells the copies apart is their name and id, which `wtl` and every machine in
them know ([below](#where-am-i-inside-windows)). If the computers need other names too,
`--rename-machine` gives them real ones.

## New computer names: `--rename-machine`

When the software under test reports its own computer name (to a server, in its logs), the
copies need names of their own. `--rename-machine` renames machines for real: `hostname`,
`%COMPUTERNAME%` and every Windows API answer with the new name.

```
wtl copy-thin --lab school --name exp42 --rename-machine CL1=CL9
wtl copy-thin --lab school --rename-machine DC1=DC9 --rename-machine CL1=CL9 --rename-machine CL2=CL10
wtl copy-thin --lab single-2019 --name b7 --rename-machine WS2019=BUILD7
```

- **What to rename:** `KEY=NAME`, where `KEY` is the machine's key in the lab file; repeat it for
  more machines. A machine you do not name keeps its name. Names are checked before anything is
  made: 1-15 of `A-Z 0-9 -`, and unique in the lab.
- **It takes minutes, once.** The new copy boots, renames its machines, shuts down cleanly and
  is saved: the new names are its saved state, so `wtl reset` keeps them and every start after
  that is as fast as any. A workgroup machine or a member reboots once, the DC twice (`netdom`:
  the new name is added, made primary, the old one removed; DHCP is authorized again under it).
- **Any source.** The source can be an original or a copy; the names it renames from are the
  source's current computer names, so a renamed copy of a renamed copy works too.
- **A CA host you rename gets its CA reinstalled** under the new name (Windows cannot rename a
  CA's host): the same CA name and templates, and the members' certificates are requested again
  from it. Leave the CA host out and it keeps its name and its CA, which is faster. A renamed
  member gets a new machine certificate under its new name either way, and the DC deletes the
  old names from DNS.
- **If the rename fails**, `copy-thin` fails and the copy keeps running for a look. `wtl status`,
  `exec`, `start`, `stop`, `reset` and `delete` work on it (and `wtl list` shows it); `save`,
  `set`, `copy-thin` from it and `test` in it (also with `--reset` or `--throwaway`) refuse.
  `wtl reset --lab NAME` goes back to the source's names, and the copy is a normal one again.
  The same holds for a rename that never finished because its `wtl` was killed (`wtl status`
  says `renamed (pending)`): `wtl reset` repairs it too. A rename killed while it was already
  saving its new names is finished instead: the next command on the copy completes that save,
  and the copy keeps the new names.
- **Run files stay the same**: `"on": "CL1"` is always the lab's key. `${WTL_HOST_CA1}` in a
  run file's `run`, `args` or `mount` is the machine's computer name, and every step gets
  `WTL_HOSTNAME` (its own) and `WTL_HOST_<KEY>` (every machine's), so a test reaches
  `http://${WTL_HOST_CA1}/` whatever the names are.
- A lab file can also give a machine another computer name from the start (`"hostname"`, see
  [CONFIG.md](CONFIG.md)): a full build under that name.

`wtl status` shows each machine's computer name next to its key (`computer name CL9`), and
which machines the copy renamed (`renamed (done): CL1 -> CL9`).

## Notes and expiry: `wtl set`

```
wtl set --lab exp42 --note "keep for the release"   # any lab; --note "" removes it
wtl set --lab exp42 --expires 90d                   # thin copies only
wtl set --lab exp42 --expires never
```

Only thin copies expire, never originals. A copy expires after 30 days without use, unless
`--expires` (on `copy-thin` or `set`) says otherwise: a time with a unit (`12h`, `30d`) or
`never`.

- **Use** is `start`, `exec`, `save`, `copy-thin` (of it), `set` and `test`: each starts the time
  again.
- **A warning first.** Expiry never deletes without a warning. The first `wtl start`, `wtl test`
  or `wtl copy-thin` (of any lab) that finds an expired copy warns about it, says whether it has
  unsaved changes, and from which day it can be deleted. A later one deletes it, at the earliest
  7 days after the warning, together with its unsaved changes. Using the copy, or `wtl set` on
  it, cancels the warning.
- **Never deleted:** a running lab, the lab named in the command, a lab another `wtl` is using,
  and a lab other labs read from.
- **Off:** `"auto_delete_expired": false` in `wtl.json` (or the user config), or
  `WTL_AUTO_DELETE=0`, turns the automatic deletion off; the variable wins. The warnings stay.
- Environments made by `wtl` 0.8.0, and copies made with its old commands, never expire. They
  keep working as labs like any other.

## Which labs there are: `wtl list`, `wtl status`

```
wtl list
  NAME                     ORIGINAL         STATE    CHANGES               SIZE  EXPIRES                    NOTE
  school                   -                off      none                  3.6G  -
  school-k7q3              school           off      unsaved               212M  2027-01-24
  exp42                    school           off      none                  1.1G  never                      new installer on the 2016 client
  school-old               school           off      unsaved               840M  deletable from 2027-01-02
```

- **ORIGINAL**: the lab a copy reads from (`-` for an original).
- **STATE**: `running` or `off`. **CHANGES**: `none`, `unsaved` (it has unsaved changes; a
  running lab always shows this), or `unsaved, unclean` (it is off, has unsaved changes, and was
  not cleanly stopped: `save` and `copy-thin` refuse it until it was started and stopped, or
  reset).
- **SIZE**: the disk space the lab's own files take.
- **EXPIRES**: the day a copy expires unless it is used, `never` (also a copy made by 0.8.0,
  which has no expiry), `expired, not warned`, or, once warned, `deletable from` that day; `-`
  for an original. `wtl list` never deletes anything.
- **NOTE** starts with `[evaluation ends DATE]` once a machine has reported when its Windows
  evaluation runs out (the earliest of the lab's machines). Each machine of an evaluation
  edition (Server 2012 R2 and newer) reports it right after it reports ready, at every boot (its
  query of Windows' licensing gets 20 seconds, so a slow licensing service cannot hold the lab
  up). `wtl` keeps the last report in `<machine>.license.json` in the lab's folder; one that
  came after the boot wait ended is picked up by the next `wtl list`, `wtl status` or
  `wtl start`. `wtl start` warns when an evaluation has run out or runs out within 7 days. Server 2003 R2 and 2008 R2 report nothing: their images'
  evaluation ran out long ago, and they keep working (with a watermark).

`wtl status --lab NAME` shows one lab: what it is a copy of and its id (an original: when it was
built, and its id: `built <time> (id <id>)`), the note, unsaved changes, the renames, when it
expires, every machine (its key, role, OS, IP, running with its VNC address or off, its computer
name when renamed), the thin copies of an original, and the last test. `--on MACHINE` shows one
machine. `wtl list --json` and `wtl status --lab NAME --json` print the same as JSON, for
scripts; the evaluation end is in both as `eval_expires_at` (in text: `wtl status`'s
`Windows evaluation ends` line and `wtl list`'s NOTE).

## Where am I? Inside Windows

Every step of a `wtl test` can tell which lab, machine and test run it is in, so your program or
test knows where it is running. `wtl` sets it in every step's environment: `WTL_ENVIRONMENT` (the
lab's name: the copy's own name in a copy), `WTL_ENVIRONMENT_ID` (its id), `WTL_MACHINE` (the
machine's key in the lab file), `WTL_HOSTNAME` (its computer name), `WTL_HOST_<KEY>` (every
machine's) and `WTL_RUN_ID` (the test run's id, `<YYYYmmdd-HHMMSS>-<the lab's id>`, with `-2`,
`-3` after it for another test of the lab in the same second: the name of its results folder; in
a thin copy the copy's own id):

```bat
echo I am %WTL_MACHINE% (%COMPUTERNAME%) in %WTL_ENVIRONMENT% (%WTL_ENVIRONMENT_ID%)
```

On the host, the run's `result.json` carries the same: `lab` (the original), `environment` (the
lab's own name), `id` and `run_id`.

[examples/envs](https://github.com/mxrguspxrt/win-test-lab/tree/main/examples/envs) walks
through all of it, one command at a time, with `whereami.exe`: a small program that checks
inside each machine that the computer name and the step variables say what you expect, and
`run-all.sh`, which runs the whole walkthrough with every result checked (on one machine,
Server 2003, or an AD lab running next to its own copy), with or without renamed machines.
