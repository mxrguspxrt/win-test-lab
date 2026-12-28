# wtl mcp: labs for AI agents

`wtl mcp` serves the lab commands over the
[Model Context Protocol](https://modelcontextprotocol.io), so an AI agent (Claude Code,
Claude Desktop, any MCP client) can build labs, start them, run commands and tests on their
machines, save, copy and reset them, with typed tools instead of a shell.

    wtl mcp                                  HTTP on http://127.0.0.1:8737/mcp
    wtl mcp --port 9000                      another port (0: any free one)
    wtl mcp --ip 0.0.0.0 --allow 192.168.1.0/24
    wtl mcp --stdio                          stdin/stdout, for an agent that starts the server itself

`wtl --home DIR mcp` serves the labs of that home. The server runs until you stop it (Ctrl-C).

## Which one: stdio or HTTP

- **One agent on this machine: `--stdio`.** The agent starts the server and stops it; there is
  no port, so nothing else can reach it. If the agent restarts, running commands still
  finish, and the new server finds them in their records (see [Jobs](#jobs)); only cancelling
  one it did not start is limited.
- **HTTP**, when the server should outlive the agent's sessions, several clients should share
  it and see the same jobs, or the agent runs on another machine (`--ip`, `--allow`).

## Connect a client

Claude Code:

```bash
claude mcp add --transport http wtl http://127.0.0.1:8737/mcp
```

```bash
claude mcp add wtl -- wtl mcp --stdio
```

Claude Desktop (`claude_desktop_config.json`), or any client that starts stdio servers:

```json
{ "mcpServers": { "wtl": { "command": "wtl", "args": ["mcp", "--stdio"] } } }
```

## Tools

| tool | wtl command | |
|---|---|---|
| `list_labs` | `wtl list --json` | every built lab and thin copy |
| `lab_status` | `wtl status --json` | one lab: machines, addresses, copies, last test |
| `lab_files` | | the labs `build_lab` can build: domain, machines' OS and role |
| `doctor` | `wtl doctor` | what this host can run; the OS keys |
| `build_lab` | `wtl build` | build a lab (installs missing base images) |
| `rebuild_lab` | `wtl rebuild` | delete and build again |
| `delete_lab` | `wtl delete` | delete a lab or thin copy |
| `start_lab` | `wtl start` | power on, with `mount: ["X=/host/folder"]` |
| `stop_lab` | `wtl stop` | shut down cleanly (or `kill`) |
| `reset_lab` | `wtl reset` | back to the saved state |
| `save_lab` | `wtl save` | keep the unsaved changes for good |
| `copy_thin` | `wtl copy-thin` | a cheap copy to experiment in |
| `set_lab` | `wtl set` | note, expiry |
| `exec` | `wtl exec` | one command on a machine, a program or PowerShell; its stdout, exit code (stderr in the log) |
| `run_test` | `wtl test` | a run file's steps, pass or fail |
| `build_image` | `wtl build-image` | install one base image |
| `list_jobs` | | every job: this server's, other and earlier servers', the terminal's |
| `job_status` | | a job's state, output and log (waits for it) |
| `cancel_job` | | stop a job and what it started, as Ctrl-C would (`force`: at once) |

The parameters are the commands' options (`lab`, `machine` for `--on`, `run`, `args`, `as`,
`timeout`, ...); `tools/list` describes each one. Times take a unit as on the command line
(`30s`, `15m`, `2h`). Paths (`config`, `mount`, `iso`) are paths on the host `wtl mcp` runs on,
relative ones from the folder it was started in.

Every tool marks itself read-only or destructive (MCP tool annotations), so a client can ask
before a `delete_lab` or `reset_lab` and not before a `lab_status`.

## Jobs

Every tool that runs a `wtl` command starts a **job**: the command runs as a child process of
the server and the call waits for it up to `wait` seconds (20 or 25 by default, under the 60
seconds many clients give up after; at most 3600).
A command that ends in time is answered with its result:

    wtl exec --lab=office --on=PC1 --run=X:/smoke.exe: done, exit 0 (12.4s), job 20261227-131322-4711
    --- output ---
    ...
    --- log ---
    ...

The same is in `structuredContent`: `job`, `state` (`running`, `done`, `failed`,
`cancelled`, `lost`), `exit_code`, `output` (the command's stdout: an `exec`'s program output,
`copy_thin`'s new name; parsed into `result` when it is JSON, as for `list_labs` and
`lab_status`), `log` (the end of wtl's progress log, stderr) and the files both are in. A
failed, cancelled or lost job is an error result (`isError`), with the exit code wtl gives on the
command line (`wtl --help`: 1 a step failed, 2 error, 3 timeout; `exec`: the command's own).

A command still running when `wait` is up (a build takes 10 minutes to hours, a start
minutes) is answered with `state: running` and its job id; `job_status` with that id waits
again, and answers with the result once it has ended. Many clients give up on a call after a
minute or so, which is why the defaults are short and the agent polls.

wtl's own locks keep jobs that touch the same lab from clashing: the second one is refused, as
on the command line. At most 32 jobs run at once.

### Job records

Every job has a folder `<runs>/jobs/<id>/` (`wtl home` shows the runs folder; the id is
`<YYYYmmdd-HHMMSS>-<pid>`, `-2`, `-3`... for another in the same second):

- `job.json`: `id`, `argv` and `command` (the `wtl` command line), `cwd`, `home`, `source`
  (`mcp` or `terminal`; a job another one started has that one's), `tool`, `parent` (the job
  that started it: a build's base-image install, whose output goes into the parent's log),
  `pid`, `lab`, `config` and `image` as the command named them, `started`, `state`,
  `ended`, `seconds`, `exit_code`, `cancelled`, `stdout` / `stderr` (the files below, or null)
  and `run_dir` (a test's `runs/test/<id>/` or an exec's `runs/exec/<id>/`, with its
  `result.json`);
- `job.lock`: held by the job's `wtl` process for as long as it runs (always empty);
- `stdout.txt` and `stderr.txt`: a job of `wtl mcp`, its output and wtl's log.

The commands that change something get a record when they are typed in a terminal too
(`build`, `rebuild`, `delete`, `start`, `stop`, `save`, `copy-thin`, `reset`, `set`, `test`,
`exec`, `build-image`, and the 0.8.0 forms); `list`, `status`, `doctor` and the like only when
`wtl mcp` runs them. A terminal job has no output files: its output went to the terminal, and
`job_status` points at its `run_dir` instead.

So the records are shared: `list_jobs` shows the jobs of this server, of other and earlier
servers on the same home, and of the terminal, newest first, at most 200, without the jobs
another job started. Its filters: `lab`, `state`, `source` (`mcp`, `terminal`) and
`include_children`. `job_status` works for each of them (a job of another process is followed
through its record, read every 500 ms). A job whose record says `running` while no process
holds its lock is **lost**: its `wtl` ended without recording how (it was killed, crashed, or
the host went down). A record whose `job.lock` cannot be probed at all (not readable, a file
system without locks) is shown as lost too, but it is never deleted and `cancel_job` refuses
it. Lost is an end state: `job_status` answers it at once.

A record is deleted 14 days after its job ended (a lost one: after it started), and beyond
the newest 1000; never while its job runs. `wtl mcp` checks at startup, the commands at most
once an hour. Older versions kept a server's job output in `<runs>/mcp/<server start>-<pid>/`;
those folders are deleted 14 days after that server started, once it no longer runs.

Each job runs in its own process group. `cancel_job` interrupts the whole group, as Ctrl-C in a
terminal would: wtl stops cleanly where it can, and the programs it waits for (a build's base
image installs) stop too; `force` kills at once. Stopping the server (Ctrl-C, or the stdio
client going away) does not stop its jobs: they run to their end, and their output stays in
the files. On a Windows host the interrupt is a CTRL_BREAK, which needs the server to have a
console; a server started without one (by an app) ends the job's wtl process at once instead,
as `force` always does there.

`cancel_job` also stops a job this server did not start (another server's, an earlier one's,
a terminal's), while its `wtl` holds its record's lock, which proves the pid is still that
process: SIGTERM to that process alone, so it stops as on Ctrl-C (`force`: SIGKILL), not to
the programs it started (a terminal `wtl build`'s base-image installs). On a Windows host that
is a TerminateProcess, with no clean-up, so it is done only with `force`. The call then waits
up to 10 s (or its `wait`, when longer) for that process to end, and records the end the process could
not write itself (it was killed, or it does not catch SIGTERM): `cancelled`, exit 143 for
SIGTERM, 137 for SIGKILL, 1 on Windows. A process that catches it stops as on Ctrl-C
and writes its own end: `cancelled`, exit 130 for `wtl exec`, 2 for the other commands.
A job that has already ended or is lost is left as it is: `cancel_job` only reports it.

## Security

There is **no password or token**. Whoever can connect may use every tool: build and delete
labs, run any command on their machines, and mount any folder of this host into them
(`start_lab` with `mount`).

- **Who may connect:** only this host's loopback addresses (127.0.0.1, ::1), unless `--allow`
  names more (`--allow 192.168.1.20`, `--allow 192.168.1.0/24`; repeat it). Others are refused
  before anything is read. Loopback means this machine, not this user: on a machine others log
  into, they can use it too. Use `--stdio` there.
- **The lab machines can reach it too.** A lab machine's network to the outside is QEMU's user
  networking, which takes the guest's 10.0.2.2 to this host's 127.0.0.1: a program in a lab
  (the software under test, a script a step runs) can connect to `10.0.2.2:8737` and is seen as
  this host. With HTTP, whatever runs in a lab can use every tool, including mounting this
  host's folders into a lab and reading them. Use `--stdio` while labs run software you do not
  trust.
- **Web pages:** a page in your browser could otherwise POST to 127.0.0.1. A request with an
  `Origin` header is refused (403) unless the origin is this host (`localhost`, a loopback
  address, the address listened on), and on a loopback address the `Host` header must name this
  host too, which stops DNS rebinding. A page on localhost (an MCP inspector) is let in, with
  CORS.
- **Arguments** are passed to `wtl` as `--option=value`, never through a shell, so a value that
  starts with `-` stays a value.

## Protocol

Streamable HTTP on one endpoint, `/mcp`: POST only (GET and DELETE: 405; no event stream, no
sessions), JSON answers. Both protocol eras are served:

- **2026-07-28** (modern): no handshake; each request carries its version in
  `params._meta["io.modelcontextprotocol/protocolVersion"]`, with the `MCP-Protocol-Version`,
  `Mcp-Method` and `Mcp-Name` headers checked against the body (400, -32020 on a mismatch);
  `server/discover`; an unsupported version is -32022 with the supported list.
- **2025-11-25, 2025-06-18, 2025-03-26, 2024-11-05** (legacy): `initialize` negotiates the
  version, later requests carry it in `MCP-Protocol-Version` (2025-03-26 when they do not);
  `ping`; JSON-RPC batches.

`--stdio` speaks the same, one JSON message per line; logs go to stderr.
