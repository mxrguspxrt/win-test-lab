//! The MCP tools: each is a `wtl` command (run as a job, see [`super::jobs`]) or one of the
//! few the server answers itself (lab_files and the job tools).

use serde_json::{json, Map, Value};

/// How a tool's parameter becomes `wtl` arguments.
#[derive(Clone, Copy)]
pub enum Ty {
    /// `--flag=VALUE`
    Str,
    /// `--flag=VALUE`, any number of lines
    Text,
    /// `--flag` when true
    Bool,
    /// `--flag=V` for each item
    List,
    /// a number of seconds (server side: `wait`)
    Secs,
}

pub struct Param {
    pub name: &'static str,
    /// the wtl option it becomes (None: the server uses it itself)
    pub flag: Option<&'static str>,
    pub ty: Ty,
    pub required: bool,
    pub doc: &'static str,
}

/// What a tool does.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `wtl WORDS... --flags`, as a job
    Wtl(&'static [&'static str]),
    LabFiles,
    ListJobs,
    JobStatus,
    CancelJob,
}

pub struct Tool {
    pub name: &'static str,
    pub title: &'static str,
    pub doc: &'static str,
    pub kind: Kind,
    pub params: Vec<Param>,
    /// how long a call waits for its job by default, in seconds
    pub wait: u64,
    pub read_only: bool,
    pub destructive: bool,
    pub idempotent: bool,
}

const fn p(name: &'static str, flag: &'static str, ty: Ty, doc: &'static str) -> Param {
    Param { name, flag: Some(flag), ty, required: false, doc }
}

const fn req(name: &'static str, flag: &'static str, ty: Ty, doc: &'static str) -> Param {
    Param { name, flag: Some(flag), ty, required: true, doc }
}

/// The most a call may wait for its job (then it answers "running" with the job id).
pub const MAX_WAIT: u64 = 3600;

/// `wait`, which every tool that runs a job takes (its doc gets the tool's default in
/// [`Tool::describe`]).
fn wait_param() -> Param {
    Param {
        name: "wait",
        flag: None,
        ty: Ty::Secs,
        required: false,
        doc: "seconds to wait for the command to finish before answering (the default is the tool's own; at most 3600; \
              keep it under your client's request timeout, often 60). If it is still running, the answer says so and \
              gives the job id: call job_status with it",
    }
}

const LAB: &str = "the lab: a lab name (list_labs shows the built ones, lab_files the lab files) or the path of a lab .json";

pub fn all() -> Vec<Tool> {
    use Kind::*;
    use Ty::*;
    let mut t = vec![
        Tool {
            name: "list_labs",
            title: "List labs",
            doc: "Every built lab and thin copy: its original, running or off, unsaved changes, size, expiry, note (wtl list --json).",
            kind: Wtl(&["list", "--json"]),
            params: vec![],
            wait: 25,
            read_only: true,
            destructive: false,
            idempotent: true,
        },
        Tool {
            name: "lab_status",
            title: "Lab status",
            doc: "One lab: its state, machines (addresses, running or off), copies and last test (wtl status --json).",
            kind: Wtl(&["status", "--json"]),
            params: vec![req("lab", "--lab", Str, LAB), p("machine", "--on", Str, "only this machine")],
            wait: 25,
            read_only: true,
            destructive: false,
            idempotent: true,
        },
        Tool {
            name: "lab_files",
            title: "Lab files",
            doc: "The labs build_lab can build: the home's labs/*.json and the labs built into wtl, each with its domain \
                  (null: a workgroup) and its machines' OS and role.",
            kind: LabFiles,
            params: vec![],
            wait: 0,
            read_only: true,
            destructive: false,
            idempotent: true,
        },
        Tool {
            name: "doctor",
            title: "Check the host",
            doc: "Check this host: QEMU and acceleration, UEFI firmware, disk space, and which ISO serves which OS (wtl doctor). \
                  Lists the OS keys build_image takes.",
            kind: Wtl(&["doctor"]),
            params: vec![],
            wait: 25,
            read_only: true,
            destructive: false,
            idempotent: true,
        },
        Tool {
            name: "build_lab",
            title: "Build a lab",
            doc: "Build a lab from its lab file: install Windows where a base image is missing (10-30 min each, hours with updates), \
                  create the domain, join the machines. Already built: nothing to do.",
            kind: Wtl(&["build"]),
            params: vec![
                req("lab", "--lab", Str, LAB),
                p("updates", "--updates", Bool, "also install Windows Update when a base image has to be installed (hours)"),
                p("timeout", "--timeout", Str, "give up after this long, counted from when the base images exist (default 2h)"),
            ],
            wait: 20,
            read_only: false,
            destructive: false,
            idempotent: true,
        },
        Tool {
            name: "rebuild_lab",
            title: "Rebuild a lab",
            doc: "Delete a lab (its disks, unsaved changes and results) and build it again from its lab file.",
            kind: Wtl(&["rebuild"]),
            params: vec![
                req("lab", "--lab", Str, "the lab (not a thin copy)"),
                p("updates", "--updates", Bool, "also install Windows Update when a base image has to be installed"),
                p("timeout", "--timeout", Str, "give up after this long, counted from when the base images exist (default 2h)"),
                p("delete_copies", "--delete-copies", Bool, "delete the thin copies that read from the lab first (refused if one runs)"),
            ],
            wait: 20,
            read_only: false,
            destructive: true,
            idempotent: false,
        },
        Tool {
            name: "delete_lab",
            title: "Delete a lab",
            doc: "Delete a lab or thin copy: its disks, unsaved changes and results.",
            kind: Wtl(&["delete"]),
            params: vec![
                req("lab", "--lab", Str, "the lab or thin copy"),
                p("delete_copies", "--delete-copies", Bool, "delete the thin copies that read from it first (refused if one runs)"),
            ],
            wait: 25,
            read_only: false,
            destructive: true,
            idempotent: true,
        },
        Tool {
            name: "start_lab",
            title: "Start a lab",
            doc: "Power a lab on where it was, with its unsaved changes; machines that run are left alone. \
                  Give lab, or config (a run file: its lab, with its mounts on the machines that have steps).",
            kind: Wtl(&["start"]),
            params: vec![
                p("lab", "--lab", Str, LAB),
                p("config", "--config", Str, "a run file (path on the wtl mcp host)"),
                p(
                    "mount",
                    "--mount",
                    List,
                    "host folders to mount as read-only drives on every machine, each LETTER=FOLDER (not C or D), e.g. X=/srv/app",
                ),
                p("timeout", "--timeout", Str, "give up after this long (default 30m; 3h when an emulated machine boots)"),
            ],
            wait: 25,
            read_only: false,
            destructive: false,
            idempotent: true,
        },
        Tool {
            name: "stop_lab",
            title: "Stop a lab",
            doc: "Shut a lab down cleanly, members first, the DC last; its unsaved changes are kept.",
            kind: Wtl(&["stop"]),
            params: vec![
                p("lab", "--lab", Str, LAB),
                p("config", "--config", Str, "the lab a run file names"),
                p("kill", "--kill", Bool, "cut the power instead: the changes are kept, but the lab is not cleanly stopped"),
            ],
            wait: 25,
            read_only: false,
            destructive: false,
            idempotent: true,
        },
        Tool {
            name: "reset_lab",
            title: "Reset a lab",
            doc: "Power a lab off and go back to its saved state, discarding its unsaved changes.",
            kind: Wtl(&["reset"]),
            params: vec![req("lab", "--lab", Str, "the lab or thin copy")],
            wait: 25,
            read_only: false,
            destructive: true,
            idempotent: true,
        },
        Tool {
            name: "save_lab",
            title: "Save a lab",
            doc: "Make a lab's unsaved changes part of its saved state (stops it first).",
            kind: Wtl(&["save"]),
            params: vec![
                req("lab", "--lab", Str, "the lab or thin copy"),
                p("delete_copies", "--delete-copies", Bool, "delete the thin copies that read from it first (refused if one runs)"),
            ],
            wait: 25,
            read_only: false,
            destructive: true,
            idempotent: false,
        },
        Tool {
            name: "copy_thin",
            title: "Thin copy of a lab",
            doc: "A new lab from a lab's current state, unsaved changes included, storing only what differs from its original \
                  (stops it first). The output is the new lab's name.",
            kind: Wtl(&["copy-thin"]),
            params: vec![
                req("lab", "--lab", Str, "the lab to copy (an original or a thin copy)"),
                p("name", "--name", Str, "the new lab's name (default: the original's name and 4 random characters)"),
                p("note", "--note", Str, "a one-line description, shown by list_labs and lab_status"),
                p("expires", "--expires", Str, "delete it after this long without use (default 30d), or never"),
                p(
                    "rename_machine",
                    "--rename-machine",
                    List,
                    "give machines new Windows computer names in the copy, each KEY=NAME (the copy boots, renames and shuts down: minutes)",
                ),
            ],
            wait: 25,
            read_only: false,
            destructive: false,
            idempotent: false,
        },
        Tool {
            name: "set_lab",
            title: "Set a lab's note or expiry",
            doc: "Set a lab's note, or when a thin copy expires.",
            kind: Wtl(&["set"]),
            params: vec![
                req("lab", "--lab", Str, "the lab or thin copy"),
                p("note", "--note", Str, "a one-line description (\"\" removes it)"),
                p("expires", "--expires", Str, "a thin copy: delete it after this long without use, or never"),
            ],
            wait: 25,
            read_only: false,
            destructive: false,
            idempotent: true,
        },
        Tool {
            name: "exec",
            title: "Run a command on a machine",
            doc: "Run one command on a machine of a running lab: a program (run, args), or PowerShell (powershell). Commands \
                  run side by side. The mounted folders are refreshed first; where one changed, that waits until no other \
                  command runs on the machine. output is the \
                  program's stdout; its stderr is in log, among wtl's lines (whole in the lab's runs/exec/<id>/stderr.txt, \
                  which the log names); exit_code is its exit code (124: it ran past timeout; 125: wtl exec itself failed; \
                  127: it could not be started).",
            kind: Wtl(&["exec"]),
            params: vec![
                p("lab", "--lab", Str, "the lab (running)"),
                p("config", "--config", Str, "the lab a run file names (its variables are set for the command too)"),
                p("machine", "--on", Str, "the machine (not needed when the lab has one)"),
                p(
                    "run",
                    "--run",
                    Str,
                    "the program: a path in the guest (X:/app/test.exe, .ps1, .bat, .msi), a cmd built-in (dir) or a program on the guest's PATH (ipconfig)",
                ),
                p("args", "--args", Str, "the program's arguments, one string, given to it unchanged"),
                p(
                    "powershell",
                    "--powershell",
                    Text,
                    "PowerShell to run instead of a program, any number of lines; it stops at its first error (exit code 1)",
                ),
                p("as", "--as", Str, "who runs it: logon (the logged-on user; the default), system, or a lab user"),
                p("timeout", "--timeout", Str, "how long it may run, then it is stopped (default 10m)"),
                p("no_refresh", "--no-refresh", Bool, "do not refresh the mounted folders first"),
            ],
            wait: 25,
            read_only: false,
            destructive: false,
            idempotent: false,
        },
        Tool {
            name: "run_test",
            title: "Run a test",
            doc: "Run a run file's steps on its lab and report pass or fail (exit_code 0 pass, 1 a step failed, 2 error, 3 timeout). \
                  Never builds.",
            kind: Wtl(&["test"]),
            params: vec![
                req("config", "--config", Str, "the run file (path on the wtl mcp host)"),
                p("lab", "--lab", Str, "test in this lab instead of the one the run file names"),
                p("reset", "--reset", Bool, "discard the lab's unsaved changes first (without: refuse when it has any)"),
                p(
                    "throwaway",
                    "--throwaway",
                    Bool,
                    "run in a temporary copy of the lab's saved state, deleted afterwards (also while the lab runs)",
                ),
                p("step_wait", "--wait", Str, "how long a step may run unless it sets its own wait (default: the run file's, else 60s)"),
                p("timeout", "--timeout", Str, "the limit for the whole test (default: the run file's, else 60m)"),
            ],
            wait: 25,
            read_only: false,
            destructive: false,
            idempotent: false,
        },
        Tool {
            name: "build_image",
            title: "Install a base image",
            doc: "Install Windows into a base image (images/NAME.qcow2), unattended: 10-30 min, hours with updates. \
                  build_lab does this by itself for a missing image; doctor lists the OS keys.",
            kind: Wtl(&["build-image"]),
            params: vec![
                req("os", "--os", Str, "the OS key (doctor lists them), e.g. 2022, win11"),
                p("name", "--name", Str, "the image name, images/NAME.qcow2 (default: the OS key)"),
                p("computer_name", "--computer-name", Str, "the Windows computer name (default WTL-<os>, at most 15 characters)"),
                p("updates", "--updates", Bool, "run Windows Update during the install (hours)"),
                p("iso", "--iso", Str, "use this ISO or .vhd (path on the wtl mcp host)"),
                p("timeout", "--timeout", Str, "give up after this long (default 12h)"),
                p("replace", "--replace", Bool, "install again over an image that exists (refused while labs are built on it)"),
                p("delete_labs", "--delete-labs", Bool, "with replace: delete the labs built on the old image, and their copies"),
            ],
            wait: 20,
            read_only: false,
            destructive: true,
            idempotent: false,
        },
        Tool {
            name: "list_jobs",
            title: "List jobs",
            doc: "Every job of this wtl home, newest first (at most 200): the ones this server and earlier or other wtl mcp \
                  servers started, and the lab commands (build, start, test, exec, ...) run in a terminal. Each with its tool, \
                  command, source (mcp or terminal), state (running, done, failed, cancelled; lost: its wtl ended without \
                  recording how, e.g. killed), exit code, lab and result folder (run_dir).",
            kind: ListJobs,
            params: vec![
                Param { name: "lab", flag: None, ty: Str, required: false, doc: "only the jobs of this lab (as the command named it)" },
                Param {
                    name: "state",
                    flag: None,
                    ty: Str,
                    required: false,
                    doc: "only the jobs in this state: running, done, failed, cancelled or lost",
                },
                Param { name: "source", flag: None, ty: Str, required: false, doc: "only the jobs from here: mcp or terminal" },
                Param {
                    name: "include_children",
                    flag: None,
                    ty: Bool,
                    required: false,
                    doc: "also the jobs another job started (a build's base-image installs); default false",
                },
            ],
            wait: 0,
            read_only: true,
            destructive: false,
            idempotent: true,
        },
        Tool {
            name: "job_status",
            title: "Job status",
            doc: "A job's state, exit code, output and log; waits for it to finish up to wait seconds first. Any job list_jobs \
                  shows; one run in a terminal has no output here (it went to the terminal), but its result folder (run_dir).",
            kind: JobStatus,
            params: vec![
                Param { name: "job", flag: None, ty: Str, required: true, doc: "the job id a tool call answered" },
                Param {
                    name: "log_lines",
                    flag: None,
                    ty: Secs,
                    required: false,
                    doc: "how many of the log's last lines to show (default 20 while it runs, 60 once it ended; at most 5000)",
                },
            ],
            wait: 25,
            read_only: true,
            destructive: false,
            idempotent: true,
        },
        Tool {
            name: "cancel_job",
            title: "Cancel a job",
            doc: "Stop a running job and what it started, as Ctrl-C in a terminal would: wtl stops cleanly where it can \
                  (an exec's command is stopped in the guest, a test's throwaway copy deleted). With force: at once, no \
                  clean-up (Windows hosts: the wtl process only). A job this server did not start (another server's, a \
                  terminal's) is stopped while it runs: its wtl process only, as SIGTERM; on a Windows host only with force. \
                  Such a call waits up to 10 s (or wait, when longer) for that process to end, so its end is recorded. A job \
                  that ended or is lost is left as it is.",
            kind: CancelJob,
            params: vec![
                Param { name: "job", flag: None, ty: Str, required: true, doc: "the job id" },
                Param { name: "force", flag: None, ty: Bool, required: false, doc: "kill it at once (SIGKILL), no clean-up" },
            ],
            wait: 10,
            read_only: false,
            destructive: true,
            idempotent: true,
        },
    ];
    for tool in t.iter_mut() {
        if !matches!(tool.kind, LabFiles | ListJobs) {
            tool.params.push(wait_param());
        }
    }
    t
}

impl Tool {
    /// The tool as `tools/list` shows it.
    pub fn describe(&self) -> Value {
        let mut props = Map::new();
        let mut required = Vec::new();
        for p in &self.params {
            let doc = if p.name == "wait" { format!("{} (default here: {})", p.doc, self.wait) } else { p.doc.to_string() };
            let schema = match p.ty {
                Ty::Str | Ty::Text => json!({"type": "string", "description": doc}),
                Ty::Bool => json!({"type": "boolean", "description": doc}),
                Ty::List => json!({"type": "array", "items": {"type": "string"}, "description": doc}),
                Ty::Secs => json!({"type": "integer", "minimum": 0, "description": doc}),
            };
            props.insert(p.name.to_string(), schema);
            if p.required {
                required.push(p.name);
            }
        }
        let mut schema = json!({"type": "object", "properties": props, "additionalProperties": false});
        if !required.is_empty() {
            schema["required"] = json!(required);
        }
        json!({
            "name": self.name,
            "title": self.title,
            "description": self.doc,
            "inputSchema": schema,
            "annotations": {
                "title": self.title,
                "readOnlyHint": self.read_only,
                "destructiveHint": self.destructive,
                "idempotentHint": self.idempotent,
                "openWorldHint": false,
            },
        })
    }

    /// Check ARGS against the parameters: the unknown, the missing and the wrongly typed
    /// are errors (said so the model can correct the call).
    pub fn check(&self, args: &Map<String, Value>) -> Result<(), String> {
        for k in args.keys() {
            if !self.params.iter().any(|p| p.name == k) {
                let names: Vec<&str> = self.params.iter().map(|p| p.name).collect();
                return Err(format!("{} has no parameter {:?} (it takes: {})", self.name, k, names.join(", ")));
            }
        }
        for p in &self.params {
            let v = match args.get(p.name) {
                None | Some(Value::Null) => {
                    if p.required {
                        return Err(format!("{} needs {}: {}", self.name, p.name, p.doc));
                    }
                    continue;
                }
                Some(v) => v,
            };
            // one line of text: no control characters (they would also reach the server's log)
            let text = |s: &str| !s.chars().any(|c| c.is_control() && c != '\t');
            let ok = match p.ty {
                Ty::Str => v.as_str().is_some_and(|s| text(s) && (!s.is_empty() || p.name == "note")),
                Ty::Text => v.as_str().is_some_and(|s| !s.is_empty() && s.split(['\r', '\n']).all(text)),
                Ty::Bool => v.is_boolean(),
                Ty::List => v.as_array().is_some_and(|a| a.iter().all(|x| x.as_str().is_some_and(|s| !s.is_empty() && text(s)))),
                Ty::Secs => v.as_u64().is_some(),
            };
            if !ok {
                let want = match p.ty {
                    Ty::Str => "a non-empty string on one line (no control characters)",
                    Ty::Text => "a non-empty string (no control characters but line breaks and tabs)",
                    Ty::Bool => "true or false",
                    Ty::List => "a list of non-empty one-line strings",
                    Ty::Secs => "a whole number of seconds, 0 or more",
                };
                return Err(format!("{}: {} must be {}", self.name, p.name, want));
            }
        }
        Ok(())
    }

    /// The `wtl` arguments for a call (after [`Tool::check`]). Values are given as
    /// `--flag=VALUE`, so one starting with `-` is never read as an option.
    pub fn argv(&self, words: &[&str], args: &Map<String, Value>) -> Vec<String> {
        let mut out: Vec<String> = words.iter().map(|w| w.to_string()).collect();
        for p in &self.params {
            let (Some(flag), Some(v)) = (p.flag, args.get(p.name)) else { continue };
            match p.ty {
                Ty::Str | Ty::Text => {
                    if let Some(s) = v.as_str() {
                        out.push(format!("{}={}", flag, s));
                    }
                }
                Ty::Bool => {
                    if v.as_bool() == Some(true) {
                        out.push(flag.to_string());
                    }
                }
                Ty::List => {
                    for s in v.as_array().into_iter().flatten().filter_map(|x| x.as_str()) {
                        out.push(format!("{}={}", flag, s));
                    }
                }
                Ty::Secs => {
                    if let Some(n) = v.as_u64() {
                        out.push(format!("{}={}", flag, n));
                    }
                }
            }
        }
        out
    }

    /// The `wait` of a call, in seconds.
    pub fn wait_of(&self, args: &Map<String, Value>) -> u64 {
        args.get("wait").and_then(|v| v.as_u64()).unwrap_or(self.wait).min(MAX_WAIT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str) -> Tool {
        all().into_iter().find(|t| t.name == name).unwrap()
    }

    #[test]
    fn names_unique_and_schemas_objects() {
        let t = all();
        for (i, a) in t.iter().enumerate() {
            assert!(t[i + 1..].iter().all(|b| b.name != a.name), "{} twice", a.name);
            let d = a.describe();
            assert_eq!(d["inputSchema"]["type"], "object");
            assert!(a.name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'), "{}", a.name);
        }
    }

    #[test]
    fn argv_uses_equals_form() {
        let t = tool("exec");
        let args: Map<String, Value> = serde_json::from_value(
            json!({"lab": "office", "machine": "PC1", "run": "X:/t.exe", "args": "--fast -v", "no_refresh": true, "wait": 5}),
        )
        .unwrap();
        t.check(&args).unwrap();
        let Kind::Wtl(w) = t.kind else { panic!() };
        assert_eq!(t.argv(w, &args), ["exec", "--lab=office", "--on=PC1", "--run=X:/t.exe", "--args=--fast -v", "--no-refresh"]);
        assert_eq!(t.wait_of(&args), 5);
        let t = tool("start_lab");
        let args: Map<String, Value> = serde_json::from_value(json!({"lab": "-x", "mount": ["X=/a", "Y=/b"]})).unwrap();
        let Kind::Wtl(w) = t.kind else { panic!() };
        assert_eq!(t.argv(w, &args), ["start", "--lab=-x", "--mount=X=/a", "--mount=Y=/b"]);
    }

    #[test]
    fn check_reports_bad_calls() {
        let t = tool("build_lab");
        let m = |v: Value| -> Map<String, Value> { serde_json::from_value(v).unwrap() };
        assert!(t.check(&m(json!({}))).unwrap_err().contains("needs lab"));
        assert!(t.check(&m(json!({"lab": "x", "bogus": 1}))).unwrap_err().contains("no parameter \"bogus\""));
        assert!(t.check(&m(json!({"lab": 3}))).unwrap_err().contains("lab must be a non-empty string"));
        assert!(t.check(&m(json!({"lab": ""}))).is_err());
        assert!(t.check(&m(json!({"lab": "x\nwtl mcp: forged"}))).is_err());
        assert!(t.check(&m(json!({"lab": "x\u{1b}]0;t\u{7}"}))).is_err());
        assert!(t.check(&m(json!({"lab": "x", "updates": "yes"}))).is_err());
        assert!(t.check(&m(json!({"lab": "x", "wait": -1}))).is_err());
        assert!(t.check(&m(json!({"lab": "x", "wait": 99999}))).is_ok());
        assert_eq!(t.wait_of(&m(json!({"wait": 99999}))), MAX_WAIT);
        // a note may be "" (it removes the note)
        assert!(tool("set_lab").check(&m(json!({"lab": "x", "note": ""}))).is_ok());
    }
}
