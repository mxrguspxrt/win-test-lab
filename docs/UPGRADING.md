# Upgrading from 0.8

`wtl` has a new command line. Each command does one thing, every value has a named flag
(`--lab`, `--config`, `--run`, ...), times are written with a unit (`30s`, `15m`, `2h`, `30d`),
and changes made in a running lab are no longer thrown away behind your back: a lab has a
**saved state** and **unsaved changes**, and only `reset`, `test --reset`, `rebuild`, `delete`
and expiry (after a warning) discard them. 0.8.0's environments became **thin copies**
(`wtl copy-thin`), and `wtl run` became `wtl test`.

The 0.8.0 commands keep working, with the changes listed under
[Breaking changes](#breaking-changes). Each one prints one line on stderr with the command that
replaces it, names filled in:

```
$ wtl up school --new --name exp42
wtl: deprecated, use: wtl build --lab school && wtl copy-thin --lab school --name school-exp42 --expires never && wtl start --lab school-exp42 --timeout 2h
```

Building `wtl` now needs Rust 1.89 or newer.

## Saved state and unsaved changes

A lab has two layers:

- **Saved state:** what `wtl build`, `wtl copy-thin` or the last `wtl save` made. This is what
  0.8.0 called the "0 state".
- **Unsaved changes:** everything since then. A lab has them once it was started after its
  last `build`, `save` or `reset` (booting Windows changes the disk already). `wtl stop` keeps
  them, `wtl start` continues with them, `wtl save` makes them part of the saved state, and
  `wtl reset` discards them.

`wtl save` and `wtl copy-thin` need a lab that is **cleanly stopped**: Windows shut down on
every machine. After `wtl stop --kill`, or when a VM ended any other way, start and stop the
lab once, or `wtl reset` it.

## Breaking changes

- **`wtl rebuild` now builds.** In 0.8.0 `wtl rebuild LAB` only deleted the 0 state and the
  next run built it; now `wtl rebuild --lab LAB` deletes the lab and builds it again at once
  (which takes as long as a build). It refuses while the lab is running, and on a thin copy.
- **Copies no longer survive a rebuild of their lab.** In 0.8.0 environments kept the 0 state
  they were made from. Now `rebuild`, `delete` and `save` on a lab that has thin copies list
  the copies and refuse; `--delete-copies` deletes them first (and refuses if one runs). This
  also holds for environments made by 0.8.0.
- **`wtl stop` no longer cuts the power** of a machine that does not shut down. It shuts
  Windows down (members first, the DC last), and if a machine is not off within 6 minutes
  (longer when emulated), it fails, leaves that machine running and suggests `--kill`.
  `wtl stop --kill` cuts the power: the changes are kept, but the lab is not cleanly stopped.
- **Fewer mounted folders per machine.** One limit now holds for run files and
  `wtl start --mount`: 4 on UEFI machines (Windows 11, Windows 11 on Arm), 2 on BIOS machines
  (every Server, 2003 R2 to 2025, and Windows 10). 0.8.0 allowed 3 in a run file. More is an
  error before anything boots.
- **`wtl reset LAB` is an error.** In 0.8.0 `reset` was another name for `rebuild`; now
  `wtl reset --lab LAB` goes back to the saved state. The old form says which of the two you
  want.
- **`wtl rebuild ENV` is an error** for a copy: `wtl delete --lab E && wtl copy-thin --lab SRC
  --name E` makes it fresh.
- **Times need a unit** in the new forms: `--timeout 90m`, not `--timeout-min 90`;
  `wtl exec --timeout 30s`, not `--timeout 30`. A bare number is a usage error there (the 0.8.0
  forms still take their old units).
- **`wtl build-image --os OS` installs no updates** unless `--updates` is given. The 0.8.0 form
  `wtl build-image OS` still installs them, as it did.
- **The 0.8.0 `wtl exec LAB -- PROGRAM ARGS` no longer takes a mistyped option as the program.**
  A program or argument that starts with `-` must come after `--`.
- **Results moved.** A test's results are in the lab's `runs/test/<id>/` (0.8.0:
  `runs/<id>/`), and `wtl exec` keeps its output and exit code in `runs/exec/<id>/`. Only the
  last 20 test runs (plus the latest failed one) and the last 20 exec results are kept. A test's
  id (and `WTL_RUN_ID`) is still `<YYYYmmdd-HHMMSS>-<the lab's id>`; a second test of the lab in
  the same second gets `-2` after it, a third `-3`.
- **`wtl reset` also restores the UEFI variables** of the saved state; 0.8.0 restored only the
  disks.
- **The 0.8.0 `--new` now goes through `wtl copy-thin`.** `wtl up LAB --new` and
  `wtl run CONFIG --new` shut a running source lab down first (it stays off), and the new copy
  gets the source's current state, its unsaved changes included. 0.8.0 copied only the 0 state
  and left the source running. For a copy of the saved state, `wtl reset --lab L` first (which
  discards the unsaved changes); `wtl run CONFIG --new --rm` (without `--rename`) became
  `wtl test --throwaway`, which tests the saved state and leaves a running lab alone.
- **`wtl rebuild LAB` and `wtl rm ENV` still stop a running lab hard, the new forms do not.**
  The line they print (`wtl rebuild --lab L`, `wtl delete --lab E`) refuses a running lab;
  `wtl stop --lab L --kill && wtl rebuild --lab L` (or `&& wtl delete --lab E`) does what the
  old form did.
- **`--timeout-min 0` is refused** in the 0.8.0 forms: it takes a whole number of minutes
  above 0.
- **`wtl exec` usage errors exit 125** (0.8.0: 2), like every other failure of `wtl exec`
  itself, so they cannot be mistaken for the command's own exit code 2.
- **The text of `wtl list` (and `wtl ls`) and `wtl status` changed.** `list` has the columns
  `NAME ORIGINAL STATE CHANGES SIZE EXPIRES NOTE`, and `status` has new lines (`last test:`,
  the saved state, the copies). Scripts should read `wtl list --json` and
  `wtl status --lab L --json`.
- **`wtl.json` has a new key, `auto_delete_expired`.** `wtl` 0.8.0 refuses a `wtl.json` (or a
  user config) with a key it does not know, so a file that 0.8.0 also reads must not set it:
  use `WTL_AUTO_DELETE=0` there instead.

`wtl run` and `wtl up` still discard the lab's unsaved changes, as in 0.8.0, and now say so on
stderr.

## Old and new commands

| 0.8.0 | what it does now | new form |
|---|---|---|
| `wtl run CONFIG` | builds the lab if needed, discards its unsaved changes, runs the steps; the lab stays on | `wtl build --lab L && wtl test --config C --reset` |
| `wtl run CONFIG --lab X` | the same in X | `wtl test --config C --lab X --reset` |
| `wtl run CONFIG --new [--name N] [--note T] [--rename ...]` | builds, shuts a running lab down, makes a copy of its current state that never expires, runs in it | `wtl build --lab L && wtl copy-thin --lab L --name L-N --expires never ... && wtl test --config C --lab L-N` |
| `wtl run CONFIG --new --rm` | runs in a temporary copy of the saved state, deleted afterwards; results go to the lab | `wtl test --config C --throwaway` |
| `wtl run CONFIG --new --rm --rename ...` | the same, in a copy with the new names: made, tested, its results moved to the lab, deleted | `wtl build --lab L && wtl copy-thin --lab L --name L-N --expires never --rename-machine ... && wtl test --config C --lab L-N && wtl delete --lab L-N` |
| `wtl up LAB` / `wtl up CONFIG` | builds if needed (time limit: `--timeout-min`, else 2 hours), discards the unsaved changes, starts (time limit: `--timeout-min`, else 120 minutes; `up CONFIG`: the run file's `timeout_min`) | `wtl build --lab L && wtl reset --lab L && wtl start --lab L --timeout 2h` (`--config C --timeout` its `timeout_min`) |
| `wtl up LAB --new ...` | builds, shuts a running LAB down, makes a copy of its current state, starts it (time limits as above) | `wtl build --lab L && wtl copy-thin --lab L ... && wtl start --lab NEW --timeout 2h` |
| `wtl restore LAB` | back to the saved state | `wtl reset --lab L` |
| `wtl prepare LAB` | builds | `wtl build --lab L` |
| `wtl rebuild LAB` | stops it hard, deletes it, **builds** | `wtl rebuild --lab L` (refuses a running lab: `wtl stop --lab L --kill` first) |
| `wtl rebuild ENV` | error | `wtl delete --lab E && wtl copy-thin --lab SRC --name E` |
| `wtl reset LAB` | error, naming both | `wtl reset --lab L` or `wtl rebuild --lab L` |
| `wtl stop LAB`, `wtl down LAB` | shuts down cleanly (**no hard power-off**) | `wtl stop --lab L` (`--kill` to cut the power) |
| `wtl status LAB[/M]` / `wtl status FILE` | status | `wtl status --lab L [--on M]` / `--config F` |
| `wtl exec LAB[/M] [--as WHO] [--timeout S] -- P A...` | exec; the arguments are joined with Windows quoting | `wtl exec --lab L [--on M] [--as WHO] [--timeout Ss] --run P --args "A..."` |
| `wtl rm ENV` | stops it hard, deletes it | `wtl delete --lab E` (refuses a running lab: `wtl stop --lab E --kill` first) |
| `wtl ls` | list | `wtl list` |
| `wtl check-iso FILE`, `wtl init DIR`, `wtl schema DIR` | the same | `--file FILE`, `--dir DIR`, `--dir DIR` |
| `wtl build-image OS` | installs, with updates | `wtl build-image --os OS --updates` |
| `--timeout-min M`, `--wait S` | the old units (whole numbers above 0) | `--timeout Mm`, `--wait Ss` |

Names: 0.8.0's `--new --name exp42` on lab `school` still makes `school-exp42`. With
`wtl copy-thin`, `--name` is the whole name (`--name exp42` makes `exp42`), and without it the
copy is called after its original plus 4 random characters (`school-k7q3`). `--rename` keeps
its 0.8.0 forms (`KEY=NAME`, `KEY`, `all`, commas); `--rename-machine` takes `KEY=NAME`, once
per machine.

## Labs and environments made by 0.8.0

They keep working, with no step to take:

- A lab built by 0.8.0 is an original: its 0 state is its saved state. It starts, tests, saves
  and copies as any other.
- An environment made by 0.8.0 is a thin copy and keeps its name. Copies of it, and copies of
  environments that read from 0.8.0's `frozen/` folders, work too: which file a disk reads
  from is read from the disk itself, so nothing a lab still needs is deleted.
- Environments made by 0.8.0, and copies made through the 0.8.0 `--new`, never expire. Copies
  made by `wtl copy-thin` expire after 30 days without use, unless `--expires` says otherwise
  (see [the README](../README.md#thin-copies-more-labs-from-one)).
- A lab that 0.8.0 left stopped with changes counts as not cleanly stopped, so `save` and
  `copy-thin` refuse it. Start and stop it once, or `wtl reset` it.
- Run files and lab files do not change. A step's `run` may now also be a program on the PATH
  or a `cmd` built-in (`ipconfig`, `dir`), not only a path with a drive (Server 2012 R2 and
  newer).
- Labs built before keep their SYSTEM worker (it is part of the saved state); the new ways of
  starting a program still work on them. On Server 2012 R2 and newer it starts the current one
  at each boot; `wtl rebuild --lab L` gives a lab the current worker.

Two 0.8.0 bugs are gone with this: rebuilding an environment could make the copies made from
it unreadable, and a copy of an environment that had changed could get its old contents.
