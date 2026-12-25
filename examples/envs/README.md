# envs: thin copies, and a program that knows where it runs

`whereami.exe` runs inside a lab machine and checks that it knows which lab and machine it is:
the computer name and the step's `WTL_*` variables must agree, and match what you expect. It
ends with `RESULT OK` (exit 0) or `RESULT FAIL` (exit 1), so a `wtl test` passes only if every
machine knows where it is.

Below, line by line, with what each command should show. `run-all.sh` does all of it with every
result checked, and stops at the first one that is wrong:

    examples/envs/build.sh
    examples/envs/run-all.sh single-2019      # single-2003, single-2022, ... or 2019 (an AD lab)
    examples/envs/run-all.sh 2019 --rename    # the same with every machine renamed (<KEY>-DEMO)

`run-all.sh` discards the lab's unsaved changes (`wtl test --reset`, and `wtl reset` at the
end), so do not point it at a lab you are using.

## 1. Build the program (once)

    examples/envs/build.sh

Needs `gcc-mingw-w64-x86-64` (and `gcc-mingw-w64-i686` for the 32-bit Server 2003). Writes
`out/whereami.exe` and `out32/whereami.exe`; the run files mount that folder as `X:`.

## 2. The lab, and a thin copy of it

    wtl build     --lab single-2019
    wtl copy-thin --lab single-2019 --name single-2019-demo --note "whereami demo"

`build` builds the lab the first time and does nothing after that. `copy-thin` prints the new
lab's name, `single-2019-demo`, and on stderr `lab single-2019-demo: a thin copy of single-2019
(its saved state)` and when it expires (after 30 days without use). The copy is off, with no
unsaved changes: its saved state is the lab's current state.

## 3. See it

    wtl list

A line `single-2019-demo   single-2019   off   none   ...   whereami demo`, and `single-2019`
itself, with `-` as its original.

    wtl status --lab single-2019-demo
    wtl status --lab single-2019-demo --on WS2019

`lab single-2019-demo (a thin copy of single-2019; id 1a2b3c4d)`, the note, `off, no unsaved
changes`, when it expires, and its machine (the second one: only `WS2019`).

## 4. Ask the machine where it is

    WTL_EXPECT_ENV=single-2019-demo WTL_EXPECT_ID=1a2b3c4d wtl test --config examples/envs/whereami.json --lab single-2019-demo

(`1a2b3c4d`: the id `wtl status` shows.) `ALL STEPS OK`. `WTL_RUN_ID` is the run's id: the
time and the lab's id (`-2` after it for a second test of the lab in the same second), which is
also the name of its results folder. `whereami.exe` checks that it ends in `-<id>`, so a run
that got `-2` is reported as a problem (`WTL_RUN_ID's end`). Each step's output (the test prints where
the results are, `<machine>/step1out.txt`) looks like:

    computer name   WS2019
    step variables  WTL_ENVIRONMENT=single-2019-demo WTL_ENVIRONMENT_ID=1a2b3c4d WTL_MACHINE=WS2019 WTL_HOSTNAME=WS2019 WTL_RUN_ID=20261225-101500-1a2b3c4d
    RESULT OK: this is WS2019 (WS2019) of single-2019-demo (id 1a2b3c4d)

Step 1 runs as the logged-on user; step 2 runs as SYSTEM. (A SYSTEM step sees the variables
only in a lab built by `wtl` 0.3 or newer: there, `WTL_SYSTEM_VARS=--vars` checks them as well;
without it, step 2 checks only the computer name.)

The lab itself, at the same time if you like (its id: `wtl status --lab single-2019` shows it,
`built <time> (id <id>)`): the computer is still `WS2019`, but `WTL_ENVIRONMENT=single-2019`. `--reset`
discards the lab's unsaved changes first; without it, `wtl test` refuses a lab that has any:

    WTL_EXPECT_ENV=single-2019 WTL_EXPECT_ID=<its id> wtl test --config examples/envs/whereami.json --lab single-2019 --reset

A wrong expectation fails the test, which is the point: `WTL_EXPECT_ENV=single-2019 ... --lab
single-2019-demo` ends with `PROBLEM: the lab is "single-2019-demo", expected "single-2019"`,
`RESULT FAIL` and `A STEP FAILED`.

## Renamed copies

The same with real new computer names:

    wtl copy-thin --lab single-2019 --name single-2019-ren --rename-machine WS2019=WS2019-REN

`=== renaming the machines of lab single-2019-ren: WS2019 -> WS2019-REN ===`, a reboot,
`WS2019: WTL LAB_RENAMED machine=WS2019 from=WS2019 to=WS2019-REN`, and the copy shuts down and
is saved under its new name. `wtl status --lab single-2019-ren --on WS2019` shows `computer name
WS2019-REN`. Then:

    WTL_EXPECT_ENV=single-2019-ren WTL_EXPECT_ID=<its id> WTL_EXPECT_HOST=WS2019-REN wtl test --config examples/envs/whereami.json --lab single-2019-ren

prints `computer name   WS2019-REN`, `WTL_HOSTNAME=WS2019-REN`, and `RESULT OK: this is WS2019
(WS2019-REN) of single-2019-ren (id ...)`. The lab itself, at the same time, still says
`WS2019`.

## 5. Back to the saved state, then gone

The test left the copy running, with unsaved changes:

    wtl stop   --lab single-2019-demo                    # off; its unsaved changes are kept
    wtl reset  --lab single-2019-demo                    # discard them: back to its saved state
    wtl set    --lab single-2019-demo --expires never    # keep it until you delete it
    wtl delete --lab single-2019-demo                    # its disks, unsaved changes and results
    wtl list                                             # no single-2019-demo

`wtl status --lab single-2019-demo` says `off, unsaved changes` after `stop` and `off, no unsaved
changes` after `reset`; a renamed copy keeps its new names, since they are its saved state.

## Other labs

- **Server 2003** (32-bit, no PowerShell): `examples/envs/whereami-2003.json` (mounts `out32/`),
  `run-all.sh single-2003`.
- **An AD lab**: `examples/envs/whereami-ad.json` checks the member `CL2019` and the DC `DC2019`
  of the lab `2019`; `run-all.sh 2019` tests the lab and its copy at the same time, so two
  copies of the same domain (same DC, IPs and names) are up at once on separate networks.
- Any other single-machine lab: `whereami.json` with `--lab`, e.g. `run-all.sh single-2022`.
