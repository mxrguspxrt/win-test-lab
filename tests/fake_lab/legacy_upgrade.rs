// Scenarios included into main() of tests/fake_lab.rs; they run in file order.
//
// The 0.8.0 command line (hidden, one deprecation line each), state folders made by 0.8.0
// (env.json without `format`, copies backed by `frozen/` hard links), and the two 0.8.0 bugs
// the thin copies fix, reproduced through the old commands.
{
    /// Exactly one deprecation line, `wtl: deprecated, use: WANT`, and only on stderr.
    fn dep(c: &mut Check, o: &Out, want: &str) {
        let lines: Vec<&str> = o.text.lines().filter(|l| l.contains("deprecated, use:")).collect();
        let line = format!("wtl: deprecated, use: {}", want);
        c.ok(lines.len() == 1 && lines[0] == line, format!("deprecation lines {:?} (want exactly {:?})", lines, line));
        c.ok(!o.stdout.contains("deprecated"), "the deprecation line is on stderr only");
    }
    /// No deprecation line at all.
    fn no_dep(c: &mut Check, o: &Out) {
        c.ok(!o.text.contains("deprecated, use:"), "no deprecation line expected");
    }
    fn q(s: &str) -> String {
        wtl::qemu::shell_quote(s)
    }
    fn json_of(p: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(p).unwrap_or_default()).unwrap_or(Value::Null)
    }
    /// The fake QEMU named `lab-<tag>-<vm>` runs.
    fn up_vm(cx: &Ctx, vm_tag: &str) -> bool {
        cx.live_fakes()
            .iter()
            .any(|f| f.contains(&format!("({}", vm_tag)) || f.contains(&format!("{} ", vm_tag)) || f.ends_with(&format!("{})", vm_tag)))
    }
    /// The fake QEMUs that run for lab NAME or one of its `NAME-*` copies (other scenarios'
    /// VMs are theirs to stop).
    fn running_of(cx: &Ctx, name: &str) -> Vec<String> {
        cx.live_fakes().into_iter().filter(|f| f.contains(&format!("(lab-{}-", name))).collect()
    }
    /// The results folders of a lab's tests, oldest first.
    fn test_runs(cx: &Ctx, lab: &str) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> =
            std::fs::read_dir(cx.state(lab).join("runs/test")).map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default();
        v.sort();
        v
    }
    /// The `exec.*` keys a machine's disk (whole chain) has.
    fn execs(p: &Path) -> Vec<String> {
        disk_content(p).keys().filter(|k| k.starts_with("exec.")).cloned().collect()
    }
    /// A single-machine workgroup lab file `labs/NAME.json` (machine KEY on OS).
    fn lab_file(cx: &Ctx, name: &str, key: &str, os: &str) -> PathBuf {
        let p = cx.root.join("labs").join(format!("{}.json", name));
        std::fs::write(
            &p,
            format!(
                r#"{{ "machines": {{ "{}": {{ "os": "{}", "logon": "tester" }} }}, "users": {{ "tester": {{ "password": "Test!2026" }} }} }}
"#,
                key, os
            ),
        )
        .unwrap();
        p
    }
    /// A run file in cfg/ for LAB: mounts ../app as X:, runs X:/setup.bat as system.
    fn run_file(cx: &Ctx, name: &str, lab: &str) -> String {
        cx.cfg(name, &format!("{{ \"lab\": \"{}\", \"mount\": {{ \"X\": \"../app\" }}, \"steps\": [ {{ \"as\": \"system\", \"run\": \"X:/setup.bat\" }} ] }}\n", lab))
    }

    /// The disks, UEFI variables, markers and json files of lab NAME and its `NAME-*` copies
    /// (relative path -> content): what a refusal must leave alone.
    fn snapshot(cx: &Ctx, name: &str) -> BTreeMap<String, Vec<u8>> {
        fn walk(d: &Path, root: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
            for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, root, out);
                } else if ["qcow2", "json", "fd", "clean"].iter().any(|x| p.extension().is_some_and(|e| e == *x)) {
                    out.insert(p.strip_prefix(root).unwrap().to_string_lossy().into_owned(), std::fs::read(&p).unwrap_or_default());
                }
            }
        }
        let sd = cx.root.join("labs/state");
        let mut out = BTreeMap::new();
        for e in std::fs::read_dir(&sd).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n == name || n.starts_with(&format!("{}-", name)) {
                walk(&e.path(), &sd, &mut out);
            }
        }
        out
    }
    /// Lab NAME's `NAME-*` copies (state folders).
    fn copies_of(cx: &Ctx, name: &str) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(cx.root.join("labs/state"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(&format!("{}-", name)))
            .collect();
        v.sort();
        v
    }

    /// A lab as wtl 0.8.0 left it, made by hand: `<lab>/` built (0-state.json without
    /// lab_file, one UEFI variables file per machine, no clean markers), a copy `<lab>-e1`
    /// made by `wtl up LAB --new --name e1` (on a `frozen/` hard link of the lab's saved disk,
    /// with unsaved changes left by a VM that was not stopped cleanly), and a copy of that copy
    /// `<lab>-e1-b` (`wtl up LAB-e1 --new --name b`, on a link in `<lab>-e1/frozen/`).
    /// Machine KEY on base image IMAGE; `uefi`: the machines have UEFI variables.
    fn make_080(cx: &Ctx, lab: &str, key: &str, image: &str, uefi: bool) {
        let sd = cx.root.join("labs/state");
        let lab_json = cx.root.join("labs").join(format!("{}.json", lab));
        let base = cx.root.join("images").join(format!("{}.qcow2", image));
        let disk = |p: &Path, backing: &Path, content: &str| {
            std::fs::write(p, wtl::layers::fake_qcow2(Some(backing), content.as_bytes())).unwrap();
        };
        let zero = |name: &str, id: &str| {
            format!(
                r#"{{"lab": "{}", "built_at": "2026-11-01 10:00", "machines": ["{}"], "guest": ["step-env"], "id": "{}"}}"#,
                name, key, id
            )
        };
        let vars = |dir: &Path, text: &str| {
            if uefi {
                std::fs::write(dir.join(format!("{}-OVMF_VARS.fd", key)), text).unwrap();
            }
        };
        let env_json = |id: &str, zero_id: &str, frozen: &Path, parent: &str| {
            json!({ "lab": lab, "lab_file": lab_json, "id": id, "note": "made by 0.8.0", "created_at": "2026-11-02 09:00",
                    "zero_id": zero_id, "frozen": frozen, "lan_port": null, "parent": parent })
            .to_string()
        };
        for n in [lab.to_string(), format!("{}-e1", lab), format!("{}-e1-b", lab)] {
            let _ = std::fs::remove_dir_all(sd.join(n));
        }
        // the lab
        let l = sd.join(lab);
        std::fs::create_dir_all(&l).unwrap();
        std::fs::write(l.join("0-state.json"), zero(lab, "a1b2c3d4")).unwrap();
        disk(&l.join(format!("{}-0.qcow2", key)), &base, "built=080\n");
        vars(&l, "vars\nlab vars\n");
        let fl = l.join("frozen/a1b2c3d4");
        std::fs::create_dir_all(&fl).unwrap();
        std::fs::hard_link(l.join(format!("{}-0.qcow2", key)), fl.join(format!("{}-0.qcow2", key))).unwrap();
        // its copy e1, with unsaved changes and no clean marker
        let e1n = format!("{}-e1", lab);
        let e1 = sd.join(&e1n);
        std::fs::create_dir_all(&e1).unwrap();
        std::fs::write(e1.join("env.json"), env_json("e1e1e1e1", "a1b2c3d4", &fl, lab)).unwrap();
        std::fs::write(e1.join("0-state.json"), zero(&e1n, "e1e1e1e1")).unwrap();
        disk(&e1.join(format!("{}-0.qcow2", key)), &fl.join(format!("{}-0.qcow2", key)), "zero.e1=080\n");
        disk(&e1.join(format!("{}.qcow2", key)), &e1.join(format!("{}-0.qcow2", key)), "unsaved.e1=080\n");
        vars(&e1, "vars\ne1 vars\n");
        let fe = e1.join("frozen/e1e1e1e1");
        std::fs::create_dir_all(&fe).unwrap();
        std::fs::hard_link(e1.join(format!("{}-0.qcow2", key)), fe.join(format!("{}-0.qcow2", key))).unwrap();
        // the copy of the copy
        let bn = format!("{}-e1-b", lab);
        let b = sd.join(&bn);
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(b.join("env.json"), env_json("bbbbbbbb", "e1e1e1e1", &fe, &e1n)).unwrap();
        std::fs::write(b.join("0-state.json"), zero(&bn, "bbbbbbbb")).unwrap();
        disk(&b.join(format!("{}-0.qcow2", key)), &fe.join(format!("{}-0.qcow2", key)), "zero.b=080\n");
        vars(&b, "vars\ne1 vars\n");
    }

    scenario(&mut cx, "legacy forms: each 0.8.0 command prints its replacement once and does what it does", &|cx, c, outs| {
        lab_file(cx, "lg", "WS1", "2019");
        let conf = run_file(cx, "lg-run.json", "lg");
        let cq = q(&conf);
        let st = cx.state("lg");
        let _ = std::fs::remove_dir_all(&st);

        // prepare LAB = build
        let i = run(cx, outs, &["prepare", "lg"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, "wtl build --lab lg");
        c.file(&st.join("0-state.json"));
        c.file(&st.join("WS1-0.qcow2"));
        let i = run(cx, outs, &["prepare", "lg"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, "wtl build --lab lg");
        c.has(&outs[i].1, "lab lg is built already");
        // its options, in the new units
        let i = run(cx, outs, &["prepare", "lg", "--updates", "--timeout-min", "90"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, "wtl build --lab lg --updates --timeout 90m");

        // up LAB = build + reset + start
        let i = run(cx, outs, &["up", "lg"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, "wtl build --lab lg && wtl reset --lab lg && wtl start --lab lg --timeout 2h");
        c.ok(up_vm(cx, "lab-lg-WS1"), format!("lg runs after up: {:?}", cx.live_fakes()));
        c.file(&st.join("WS1.qcow2"));

        // exec LAB/M [--as] [--timeout S] -- PROGRAM ARGS (args joined with Windows quoting)
        let line = format!("wtl exec --lab lg --on WS1 --as system --timeout 30s --run ipconfig --args {}", q("/all \"a b\""));
        let i = run(cx, outs, &["exec", "lg/WS1", "--as", "system", "--timeout", "30", "--", "ipconfig", "/all", "a b"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, &line);
        c.has(&outs[i].1, "ran ipconfig [/all \"a b\"] as system on WS1");
        c.ok(!outs[i].1.stdout.contains("deprecated") && outs[i].1.stdout.contains("ran ipconfig"), "exec's output is on stdout");
        let ex = execs(&st.join("WS1.qcow2"));
        c.ok(ex.len() == 1, format!("one exec on the disk: {:?}", ex));
        let exec_runs = std::fs::read_dir(st.join("runs/exec")).map(|rd| rd.count()).unwrap_or(0);
        c.ok(exec_runs == 1, format!("the exec's results are kept: {} in runs/exec", exec_runs));
        // the same, as the new form: no deprecation line
        let i =
            run(cx, outs, &["exec", "--lab", "lg", "--on", "WS1", "--as", "system", "--run", "ipconfig", "--args", "/all \"a b\""], &[]);
        c.code(&outs[i].1, 0);
        no_dep(c, &outs[i].1);
        c.has(&outs[i].1, "ran ipconfig [/all \"a b\"] as system on WS1");

        // status LAB/M, status FILE, ls
        let i = run(cx, outs, &["status", "lg/WS1"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, "wtl status --lab lg --on WS1");
        c.has(&outs[i].1, "lab lg (");
        c.ok(outs[i].1.stdout.lines().any(|l| l.trim_start().starts_with("WS1 ") && l.contains("running")), "status shows WS1 running");
        let i = run(cx, outs, &["status", &conf], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, &format!("wtl status --config {}", cq));
        c.has(&outs[i].1, "lab lg (");
        let i = run(cx, outs, &["ls"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, "wtl list");
        c.ok(outs[i].1.stdout.lines().any(|l| l.starts_with("lg ") && l.contains("running")), "ls lists lg running");

        // up again: the unsaved changes (the exec) are discarded, and it says so
        let i = run(cx, outs, &["up", "lg"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, "wtl build --lab lg && wtl reset --lab lg && wtl start --lab lg --timeout 2h");
        c.has(&outs[i].1, "discarding the lab's unsaved changes");
        c.ok(execs(&st.join("WS1.qcow2")).is_empty(), format!("up starts from the saved state: {:?}", execs(&st.join("WS1.qcow2"))));

        // down LAB = stop: clean, the unsaved changes are kept
        let i = run(cx, outs, &["down", "lg"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, "wtl stop --lab lg");
        c.ok(!up_vm(cx, "lab-lg-WS1"), "lg is off after down");
        c.file(&st.join("WS1.qcow2"));
        c.file(&st.join("WS1.clean"));

        // restore LAB = reset
        let i = run(cx, outs, &["restore", "lg"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, "wtl reset --lab lg");
        c.no_file(&st.join("WS1.qcow2"));

        // reset LAB was 0.8.0's alias of rebuild: a usage error naming both, nothing done
        let i = run(cx, outs, &["reset", "lg"], &[]);
        c.code(&outs[i].1, 2);
        no_dep(c, &outs[i].1);
        c.has(&outs[i].1, "wtl reset --lab lg");
        c.has(&outs[i].1, "wtl rebuild --lab lg");
        c.file(&st.join("0-state.json"));

        // run CONFIG = build + test --reset; the lab stays on
        let before = test_runs(cx, "lg").len();
        let i = run(cx, outs, &["run", &conf], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, &format!("wtl build --lab lg && wtl test --config {} --reset", cq));
        c.has(&outs[i].1, "ALL STEPS OK");
        let runs = test_runs(cx, "lg");
        c.ok(runs.len() == before + 1, format!("one more test run: {:?}", runs));
        c.ok(runs.last().is_some_and(|r| json_of(&r.join("result.json"))["status"] == json!("ok")), "result.json status ok");
        c.ok(up_vm(cx, "lab-lg-WS1"), "the lab stays on after run");
        // old units: --wait in seconds, --timeout-min in minutes
        let i = run(cx, outs, &["run", &conf, "--wait", "90", "--timeout-min", "30"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, &format!("wtl build --lab lg && wtl test --config {} --reset --wait 90s --timeout 30m", cq));
        c.has(&outs[i].1, "discarding its unsaved changes");

        // stop LAB (positional)
        let i = run(cx, outs, &["stop", "lg"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, "wtl stop --lab lg");
        c.ok(!up_vm(cx, "lab-lg-WS1"), "lg is off after stop");

        // run CONFIG --new --name N: a copy lg-N (never expires), tested in place
        let i = run(cx, outs, &["run", &conf, "--new", "--name", "n1"], &[]);
        c.code(&outs[i].1, 0);
        dep(
            c,
            &outs[i].1,
            &format!("wtl build --lab lg && wtl copy-thin --lab lg --name lg-n1 --expires never && wtl test --config {} --lab lg-n1", cq),
        );
        let ej = json_of(&cx.state("lg-n1").join("env.json"));
        c.ok(ej["format"] == json!(2) && ej["expires"] == json!("never") && ej["lab"] == json!("lg"), format!("lg-n1 env.json {}", ej));
        c.backing(&cx.state("lg-n1").join("WS1-0.qcow2"), &st.join("WS1-0.qcow2"));
        c.ok(test_runs(cx, "lg-n1").len() == 1, "the test's results are lg-n1's");
        c.ok(up_vm(cx, "lab-lg-n1-WS1"), "lg-n1 stays on");
        // rm ENV = delete (a running copy is stopped hard, as 0.8.0 did)
        let i = run(cx, outs, &["rm", "lg-n1"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, "wtl delete --lab lg-n1");
        c.ok(!cx.state("lg-n1").exists(), "lg-n1 is deleted");
        c.ok(!up_vm(cx, "lab-lg-n1-WS1"), "lg-n1's VM is gone");
        let i = run(cx, outs, &["rm", "lg"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "is a lab, not a copy");
        c.file(&st.join("0-state.json"));

        // run CONFIG --new --rm = test --throwaway: results with the lab, nothing left
        let before = test_runs(cx, "lg").len();
        let i = run(cx, outs, &["run", &conf, "--new", "--rm"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, &format!("wtl build --lab lg && wtl test --config {} --throwaway", cq));
        c.ok(test_runs(cx, "lg").len() == before + 1, "the throwaway's results are lg's");
        c.ok(running_of(cx, "lg").is_empty(), format!("the throwaway is stopped: {:?}", running_of(cx, "lg")));
        let left: Vec<String> = std::fs::read_dir(cx.root.join("labs/state/+wtl/tmp"))
            .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        c.ok(left.is_empty(), format!("+wtl/tmp is empty: {:?}", left));
        c.has(&outs[i].1, "its unsaved changes are not used (nor touched)");
        c.file(&st.join("WS1.qcow2"));

        // run CONFIG --new (no --name): the copy's name is resolved in the line
        let i = run(cx, outs, &["run", &conf, "--new"], &[]);
        c.code(&outs[i].1, 0);
        let o = &outs[i].1;
        let made = o
            .text
            .lines()
            .find_map(|l| l.strip_prefix("wtl: deprecated, use: "))
            .and_then(|l| l.split("--name ").nth(1))
            .and_then(|r| r.split(' ').next())
            .unwrap_or("")
            .to_string();
        c.ok(
            made.starts_with("lg-") && made.len() == 7 && cx.state(&made).join("env.json").is_file(),
            format!("run --new made {:?}", made),
        );
        dep(
            c,
            o,
            &format!(
                "wtl build --lab lg && wtl copy-thin --lab lg --name {} --expires never && wtl test --config {} --lab {}",
                made, cq, made
            ),
        );
        if !made.is_empty() {
            let i = run(cx, outs, &["rm", &made], &[]);
            c.code(&outs[i].1, 0);
        }

        // up LAB --new --name N: a copy, started; its name on stdout
        let i = run(cx, outs, &["up", "lg", "--new", "--name", "n2", "--note", "two"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, "wtl build --lab lg && wtl copy-thin --lab lg --name lg-n2 --note two --expires never && wtl start --lab lg-n2 --timeout 2h");
        c.ok(outs[i].1.stdout == "lg-n2\n", format!("stdout {:?}", outs[i].1.stdout));
        c.ok(up_vm(cx, "lab-lg-n2-WS1"), "lg-n2 runs");
        c.ok(!up_vm(cx, "lab-lg-WS1"), "lg itself is not started");
        let ej = json_of(&cx.state("lg-n2").join("env.json"));
        c.ok(ej["note"] == json!("two") && ej["expires"] == json!("never"), format!("lg-n2 env.json {}", ej));
        // up LAB --new (no name)
        let i = run(cx, outs, &["up", "lg", "--new"], &[]);
        c.code(&outs[i].1, 0);
        let rnd = outs[i].1.stdout.trim().to_string();
        c.ok(rnd.starts_with("lg-") && rnd.len() == 7, format!("up --new made {:?}", rnd));
        dep(
            c,
            &outs[i].1,
            &format!("wtl build --lab lg && wtl copy-thin --lab lg --name {} --expires never && wtl start --lab {} --timeout 2h", rnd, rnd),
        );
        if !rnd.is_empty() {
            let i = run(cx, outs, &["rm", &rnd], &[]);
            c.code(&outs[i].1, 0);
        }

        // run CONFIG --lab COPY: test --reset in the copy (no build: it is a copy)
        let i = run(cx, outs, &["run", &conf, "--lab", "lg-n2"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, &format!("wtl test --config {} --lab lg-n2 --reset", cq));
        c.has(&outs[i].1, "ALL STEPS OK");
        c.ok(test_runs(cx, "lg-n2").len() == 1, "the results are lg-n2's");

        // rebuild COPY: an error naming the replacement; nothing is touched
        let i = run(cx, outs, &["rebuild", "lg-n2"], &[]);
        c.code(&outs[i].1, 2);
        dep(c, &outs[i].1, "wtl delete --lab lg-n2 && wtl copy-thin --lab lg --name lg-n2");
        c.file(&cx.state("lg-n2").join("WS1-0.qcow2"));
        c.ok(up_vm(cx, "lab-lg-n2-WS1"), "lg-n2 still runs");
        // rebuild LAB while a copy reads from it: refused, nothing deleted
        let i = run(cx, outs, &["rebuild", "lg"], &[]);
        c.code(&outs[i].1, 2);
        dep(c, &outs[i].1, "wtl rebuild --lab lg");
        c.has(&outs[i].1, "has thin copies that read from it: lg-n2.");
        c.file(&st.join("WS1-0.qcow2"));
        c.file(&st.join("0-state.json"));
        let i = run(cx, outs, &["rm", "lg-n2"], &[]);
        c.code(&outs[i].1, 0);

        // up CONFIG: the run file's mounts; exec CONFIG -- PROGRAM
        let i = run(cx, outs, &["up", &conf], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, &format!("wtl build --lab lg && wtl reset --lab lg && wtl start --config {} --timeout 1h", cq));
        let i = run(cx, outs, &["exec", &conf, "--", "X:/setup.bat"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, &format!("wtl exec --config {} --run X:/setup.bat", cq));
        c.has(&outs[i].1, "ran X:\\setup.bat [] as logon on WS1");
        c.has(&outs[i].1, "installing");
        // up CONFIG --new --name N: the copy starts with the run file's mounts
        let app = cx.tmp.join("app");
        let i = run(cx, outs, &["up", &conf, "--new", "--name", "n3"], &[]);
        c.code(&outs[i].1, 0);
        dep(
            c,
            &outs[i].1,
            &format!(
                "wtl build --lab lg && wtl copy-thin --lab lg --name lg-n3 --expires never && wtl start --lab lg-n3 --mount {} --timeout 1h",
                q(&format!("X={}", app.display()))
            ),
        );
        c.has(&outs[i].1, "lab lg is running: shutting it down first (copy-thin needs it stopped; it stays off)");
        c.ok(up_vm(cx, "lab-lg-n3-WS1") && !up_vm(cx, "lab-lg-WS1"), format!("lg-n3 runs, lg is off: {:?}", cx.live_fakes()));
        let i = run(cx, outs, &["exec", "lg-n3", "--", "X:/setup.bat"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, "wtl exec --lab lg-n3 --run X:/setup.bat");
        c.has(&outs[i].1, "installing");
        let i = run(cx, outs, &["rm", "lg-n3"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["up", "lg"], &[]);
        c.code(&outs[i].1, 0);

        // rebuild LAB (running): stopped hard, deleted and built again (0.8.0 only deleted);
        // its results stay
        let runs_before = test_runs(cx, "lg").len();
        let i = run(cx, outs, &["rebuild", "lg"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, "wtl rebuild --lab lg");
        c.has(&outs[i].1, "now also builds");
        c.has(&outs[i].1, "stopping it hard");
        c.ok(!up_vm(cx, "lab-lg-WS1"), "lg is off after rebuild");
        c.file(&st.join("0-state.json"));
        c.no_file(&st.join("WS1.qcow2"));
        c.ok(test_runs(cx, "lg").len() == runs_before, "rebuild keeps the results");

        // schema DIR, init DIR, check-iso FILE
        let sdir = cx.tmp.join("legacy-schema");
        let _ = std::fs::remove_dir_all(&sdir);
        let i = run(cx, outs, &["schema", &sdir.to_string_lossy()], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, &format!("wtl schema --dir {}", q(&sdir.to_string_lossy())));
        c.file(&sdir.join("lab.schema.json"));
        c.file(&sdir.join("run.schema.json"));
        let idir = cx.tmp.join("legacy-init");
        let _ = std::fs::remove_dir_all(&idir);
        std::fs::create_dir_all(&idir).unwrap();
        let i = run(cx, outs, &["init", &idir.to_string_lossy()], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, &format!("wtl init --dir {}", q(&idir.to_string_lossy())));
        c.file(&idir.join("wtl.json"));
        let iso = cx.tmp.join("cfg/not-windows.iso");
        std::fs::write(&iso, vec![0u8; 4096]).unwrap();
        let isos = iso.to_string_lossy().into_owned();
        let i = run(cx, outs, &["check-iso", &isos], &[]);
        dep(c, &outs[i].1, &format!("wtl check-iso --file {}", q(&isos)));
        let j = run(cx, outs, &["check-iso", "--file", &isos], &[]);
        no_dep(c, &outs[j].1);
        c.ok(
            outs[i].1.code == outs[j].1.code && outs[i].1.stdout == outs[j].1.stdout,
            "check-iso FILE does what check-iso --file FILE does",
        );

        let i = run(cx, outs, &["delete", "--lab", "lg"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(running_of(cx, "lg").is_empty(), format!("left running: {:?}", [running_of(cx, "lg")]));
    });
    scenario(&mut cx, "0.8.0 upgrade: list, status, start, test, save and copy-thin on a 0.8.0 state folder", &|cx, c, outs| {
        lab_file(cx, "old8", "PC", "win11");
        let conf = run_file(cx, "old8-run.json", "old8");
        make_080(cx, "old8", "PC", "win11-client", true);
        let (l, e1, b) = (cx.state("old8"), cx.state("old8-e1"), cx.state("old8-e1-b"));
        let link = l.join("frozen/a1b2c3d4/PC-0.qcow2");
        let elink = e1.join("frozen/e1e1e1e1/PC-0.qcow2");

        // list and status read it
        let i = run(cx, outs, &["list"], &[]);
        c.code(&outs[i].1, 0);
        let row = |o: &Out, n: &str| o.stdout.lines().find(|r| r.split_whitespace().next() == Some(n)).unwrap_or("").to_string();
        let o = &outs[i].1;
        c.ok(row(o, "old8").contains(" off ") && row(o, "old8").contains("none"), format!("old8 row {:?}", row(o, "old8")));
        c.ok(
            row(o, "old8-e1").contains(" old8 ") && row(o, "old8-e1").contains("unsaved, unclean"),
            format!("old8-e1 row {:?}", row(o, "old8-e1")),
        );
        c.ok(
            row(o, "old8-e1-b").contains(" old8 ") && row(o, "old8-e1-b").contains("made by 0.8.0"),
            format!("old8-e1-b row {:?}", row(o, "old8-e1-b")),
        );
        let i = run(cx, outs, &["list", "--json"], &[]);
        let rows: Value = serde_json::from_str(&outs[i].1.stdout).unwrap_or(Value::Null);
        let jrow = |n: &str| rows.as_array().and_then(|a| a.iter().find(|r| r["name"] == json!(n)).cloned()).unwrap_or(Value::Null);
        c.ok(
            jrow("old8-e1")["original"] == json!("old8")
                && jrow("old8-e1")["unsaved"] == json!(true)
                && jrow("old8-e1")["clean"] == json!(false)
                && jrow("old8-e1")["expires_at"].is_null(),
            format!("list --json old8-e1 {}", jrow("old8-e1")),
        );
        c.ok(jrow("old8")["original"].is_null() && jrow("old8")["unsaved"] == json!(false), format!("list --json old8 {}", jrow("old8")));
        let i = run(cx, outs, &["status", "--lab", "old8-e1"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab old8-e1 (a thin copy of old8; id e1e1e1e1)");
        c.has(&outs[i].1, "off, unsaved changes, not cleanly stopped");
        c.has(&outs[i].1, "never expires");
        let i = run(cx, outs, &["status", "--lab", "old8-e1-b"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab old8-e1-b (a thin copy of old8, copied from old8-e1; id bbbbbbbb)");
        let i = run(cx, outs, &["status", "--lab", "old8"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "built 2026-11-01 10:00 (id a1b2c3d4); off, no unsaved changes");
        c.has(&outs[i].1, "thin copies: old8-e1 old8-e1-b");

        // old8-e1-b reads from old8-e1's saved disk (the frozen link is that very file): saving
        // old8-e1 would replace it, so it is refused and nothing changes
        let i = run(cx, outs, &["save", "--lab", "old8-e1"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "lab old8-e1 has thin copies that read from it: old8-e1-b");
        c.file(&e1.join("PC.qcow2"));

        // copy-thin of the 0.8.0 copy of a copy: flat, directly on old8's saved disk (the link
        // is old8's current disk), with both copies' layers
        let i = run(cx, outs, &["copy-thin", "--lab", "old8-e1-b", "--name", "old8-nb"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(outs[i].1.stdout == "old8-nb\n", format!("copy-thin stdout {:?}", outs[i].1.stdout));
        let nb = cx.state("old8-nb");
        c.backing(&nb.join("PC-0.qcow2"), &l.join("PC-0.qcow2"));
        let cnt = disk_content(&nb.join("PC-0.qcow2"));
        c.ok(
            cnt.get("zero.b").is_some() && cnt.get("zero.e1").is_some() && cnt.get("built").is_some() && cnt.get("unsaved.e1").is_none(),
            format!("old8-nb's disk {:?}", cnt),
        );
        c.content(&nb.join("PC-0-OVMF_VARS.fd"), b"vars\ne1 vars\n");
        let ej = json_of(&nb.join("env.json"));
        c.ok(
            ej["format"] == json!(2) && ej["lab"] == json!("old8") && ej["parent"] == json!("old8-e1-b"),
            format!("old8-nb env.json {}", ej),
        );

        // the 0.8.0 copy of a copy goes: old8-e1's frozen/ is not read any more and goes too;
        // old8's stays (old8-e1 reads from it)
        let i = run(cx, outs, &["delete", "--lab", "old8-e1-b"], &[]);
        c.code(&outs[i].1, 0);
        c.no_file(&b);
        c.no_file(&elink);
        c.no_file(&e1.join("frozen"));
        c.file(&link);

        // old8-e1 was not stopped cleanly (0.8.0 has no marker): save refuses until start + stop
        let i = run(cx, outs, &["save", "--lab", "old8-e1"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "lab old8-e1 was not stopped cleanly (PC: the power was cut, or QEMU ended): save needs a clean stop");
        c.file(&e1.join("PC.qcow2"));
        let i = run(cx, outs, &["start", "--lab", "old8-e1"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab old8-e1: starting PC (with its unsaved changes)");
        c.ok(up_vm(cx, "lab-old8-e1-PC"), format!("old8-e1 runs: {:?}", cx.live_fakes()));
        let cnt = disk_content(&e1.join("PC.qcow2"));
        c.ok(
            cnt.get("unsaved.e1").is_some() && cnt.get("zero.e1").is_some() && cnt.get("built").is_some(),
            format!("old8-e1 boots on its 0.8.0 layers {:?}", cnt),
        );
        // its one UEFI variables file became the saved one too, and QEMU got the current one
        c.content(&e1.join("PC-0-OVMF_VARS.fd"), b"vars\ne1 vars\n");
        c.content(&e1.join("PC-OVMF_VARS.fd"), b"vars\ne1 vars\nboot lab-old8-e1-PC\n");
        // its env.json, rewritten: format 2, still never expires, the 0.8.0 fields kept
        let ej = json_of(&e1.join("env.json"));
        c.ok(
            ej["format"] == json!(2)
                && ej.get("expires").is_none()
                && ej["id"] == json!("e1e1e1e1")
                && ej["note"] == json!("made by 0.8.0")
                && ej["zero_id"] == json!("a1b2c3d4")
                && !s(&ej, "last_used").is_empty(),
            format!("old8-e1 env.json {}", ej),
        );
        let i = run(cx, outs, &["exec", "--lab", "old8-e1", "--run", "ipconfig"], &[]);
        c.code(&outs[i].1, 0);
        let ex = execs(&e1.join("PC.qcow2"));
        c.ok(ex.len() == 1, format!("one exec on old8-e1: {:?}", ex));
        let i = run(cx, outs, &["stop", "--lab", "old8-e1"], &[]);
        c.code(&outs[i].1, 0);
        c.file(&e1.join("PC.clean"));
        // save: onto the frozen link it was made on; old8-nb (on old8's own disk) is untouched
        let nb_before = disk_content(&nb.join("PC-0.qcow2"));
        let i = run(cx, outs, &["save", "--lab", "old8-e1"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab old8-e1 saved");
        c.no_file(&e1.join("PC.qcow2"));
        c.backing(&e1.join("PC-0.qcow2"), &link);
        let cnt = disk_content(&e1.join("PC-0.qcow2"));
        c.ok(cnt.get("unsaved.e1").is_some() && ex.iter().all(|k| cnt.contains_key(k)), format!("old8-e1's saved disk {:?}", cnt));
        c.content(&e1.join("PC-0-OVMF_VARS.fd"), b"vars\ne1 vars\nboot lab-old8-e1-PC\n");
        c.ok(disk_content(&nb.join("PC-0.qcow2")) == nb_before, "old8-nb is unchanged by old8-e1's save");

        // test in it (no unsaved changes now), then copy-thin it: on old8's disk, not the link
        let i = run(cx, outs, &["test", "--config", &conf, "--lab", "old8-e1"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "ALL STEPS OK");
        c.ok(test_runs(cx, "old8-e1").len() == 1, "the test's results are old8-e1's");
        let i = run(cx, outs, &["copy-thin", "--lab", "old8-e1", "--name", "old8-ne"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab old8-e1 is running: shutting it down first");
        let ne = cx.state("old8-ne");
        c.backing(&ne.join("PC-0.qcow2"), &l.join("PC-0.qcow2"));
        let cnt = disk_content(&ne.join("PC-0.qcow2"));
        c.ok(
            cnt.get("unsaved.e1").is_some() && ex.iter().all(|k| cnt.contains_key(k)) && cnt.keys().any(|k| k.starts_with("exec.")),
            format!("old8-ne has old8-e1's saved and unsaved state {:?}", cnt),
        );

        // the 0.8.0 lab itself starts, tests and stops
        let i = run(cx, outs, &["start", "--lab", "old8"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab old8: starting PC (from its saved state)");
        c.content(&l.join("PC-0-OVMF_VARS.fd"), b"vars\nlab vars\n");
        let i = run(cx, outs, &["stop", "--lab", "old8"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "ALL STEPS OK");
        let i = run(cx, outs, &["stop", "--lab", "old8"], &[]);
        c.code(&outs[i].1, 0);
        // its saved state cannot change while copies read from it
        let i = run(cx, outs, &["save", "--lab", "old8"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "lab old8 has thin copies that read from it: old8-e1 old8-nb old8-ne.");

        // the last 0.8.0 copy goes: old8's frozen/ goes with it; the new copies still read
        let i = run(cx, outs, &["delete", "--lab", "old8-e1"], &[]);
        c.code(&outs[i].1, 0);
        c.no_file(&l.join("frozen"));
        for d in [&nb, &ne] {
            let ch = wtl::layers::chain(&d.join("PC-0.qcow2"));
            c.ok(ch.as_ref().is_ok_and(|ch| ch.missing.is_none()), format!("{}: chain complete", d.display()));
        }
        let i = run(cx, outs, &["start", "--lab", "old8-nb"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["delete", "--lab", "old8", "--delete-copies"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "--delete-copies: a copy is still running (old8-nb)");
        let i = run(cx, outs, &["stop", "--lab", "old8-nb"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["delete", "--lab", "old8", "--delete-copies"], &[]);
        c.code(&outs[i].1, 0);
        for d in [&l, &nb, &ne] {
            c.no_file(d);
        }
        c.ok(running_of(cx, "old8").is_empty(), format!("left running: {:?}", [running_of(cx, "old8")]));
    });
    scenario(&mut cx, "bug 1 regression: rebuild through the 0.8.0 commands never breaks a copy of a copy", &|cx, c, outs| {
        // 0.8.0: up LAB --new --name a; up LAB-a --new --name b; rebuild LAB; prepare LAB;
        // rebuild LAB-a -> LAB-a-b could not boot any more (its frozen 0 state was deleted).
        // Now rebuild refuses while copies read from the lab, and --delete-copies deletes them.
        lab_file(cx, "b1", "WS1", "2019");
        for n in [cx.state("b1")].into_iter().chain(copies_of(cx, "b1").iter().map(|n| cx.state(n))) {
            let _ = std::fs::remove_dir_all(n);
        }
        let i = run(cx, outs, &["up", "b1", "--new", "--name", "a"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["up", "b1-a", "--new", "--name", "b"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, "wtl copy-thin --lab b1-a --name b1-a-b --expires never && wtl start --lab b1-a-b --timeout 2h");
        // every copy sits on the lab itself, also the copy of a copy
        c.backing(&cx.state("b1-a").join("WS1-0.qcow2"), &cx.state("b1").join("WS1-0.qcow2"));
        c.backing(&cx.state("b1-a-b").join("WS1-0.qcow2"), &cx.state("b1").join("WS1-0.qcow2"));
        c.ok(up_vm(cx, "lab-b1-a-b-WS1"), format!("b1-a-b runs: {:?}", cx.live_fakes()));
        let before = snapshot(cx, "b1");
        let i = run(cx, outs, &["rebuild", "b1"], &[]);
        c.code(&outs[i].1, 2);
        dep(c, &outs[i].1, "wtl rebuild --lab b1");
        c.has(&outs[i].1, "lab b1 has thin copies that read from it: b1-a b1-a-b.");
        let i = run(cx, outs, &["prepare", "b1"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab b1 is built already");
        let i = run(cx, outs, &["rebuild", "b1-a"], &[]);
        c.code(&outs[i].1, 2);
        dep(c, &outs[i].1, "wtl delete --lab b1-a && wtl copy-thin --lab b1 --name b1-a");
        c.has(&outs[i].1, "b1-a is a thin copy");
        let after = snapshot(cx, "b1");
        let changed: Vec<&String> = before.keys().chain(after.keys()).filter(|k| before.get(*k) != after.get(*k)).collect();
        c.ok(changed.is_empty(), format!("the refusals changed {:?}", changed));
        // b1-a-b still reads and runs
        let ch = wtl::layers::chain(&cx.state("b1-a-b").join("WS1.qcow2"));
        c.ok(
            ch.as_ref().is_ok_and(|ch| ch.missing.is_none() && ch.files.len() == 4),
            format!("b1-a-b's chain {:?}", ch.map(|c| c.files).ok()),
        );
        let i = run(cx, outs, &["exec", "b1-a-b", "--", "ipconfig"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "ran ipconfig []");
        // --delete-copies refuses while one runs, then deletes them and builds the lab again
        let i = run(cx, outs, &["rebuild", "b1", "--delete-copies"], &[]);
        c.code(&outs[i].1, 2);
        dep(c, &outs[i].1, "wtl rebuild --lab b1 --delete-copies");
        c.has(&outs[i].1, "--delete-copies: a copy is still running (b1-a-b); stop it first");
        c.ok(copies_of(cx, "b1") == ["b1-a", "b1-a-b"], format!("copies {:?}", copies_of(cx, "b1")));
        let i = run(cx, outs, &["down", "b1-a-b"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["rebuild", "b1", "--delete-copies"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "deleted thin copy b1-a");
        c.has(&outs[i].1, "deleted thin copy b1-a-b");
        c.ok(copies_of(cx, "b1").is_empty(), format!("copies left {:?}", copies_of(cx, "b1")));
        c.file(&cx.state("b1").join("0-state.json"));
        c.backing(&cx.state("b1").join("WS1-0.qcow2"), &cx.root.join("images/2019-client.qcow2"));
        let i = run(cx, outs, &["ls"], &[]);
        c.ok(!outs[i].1.stdout.contains("b1-a"), "ls shows no copy of b1");
        // and copies can be made again
        let i = run(cx, outs, &["up", "b1", "--new", "--name", "a"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["rm", "b1-a"], &[]);
        c.code(&outs[i].1, 0);

        // the same on a home 0.8.0 left: a copy and a copy of it on frozen/ hard links
        lab_file(cx, "b1old", "WS1", "2019");
        make_080(cx, "b1old", "WS1", "2019-client", false);
        let before = snapshot(cx, "b1old");
        let i = run(cx, outs, &["rebuild", "b1old"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "lab b1old has thin copies that read from it: b1old-e1 b1old-e1-b.");
        let i = run(cx, outs, &["rebuild", "b1old-e1"], &[]);
        c.code(&outs[i].1, 2);
        dep(c, &outs[i].1, "wtl delete --lab b1old-e1 && wtl copy-thin --lab b1old --name b1old-e1");
        let i = run(cx, outs, &["rm", "b1old-e1"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "lab b1old-e1 has thin copies that read from it: b1old-e1-b");
        let after = snapshot(cx, "b1old");
        let changed: Vec<&String> = before.keys().chain(after.keys()).filter(|k| before.get(*k) != after.get(*k)).collect();
        c.ok(changed.is_empty(), format!("the refusals changed {:?}", changed));
        let i = run(cx, outs, &["up", "b1old-e1-b"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, "wtl reset --lab b1old-e1-b && wtl start --lab b1old-e1-b --timeout 2h");
        let cnt = disk_content(&cx.state("b1old-e1-b").join("WS1.qcow2"));
        c.ok(
            cnt.get("zero.b").is_some() && cnt.get("zero.e1").is_some() && cnt.get("built").is_some(),
            format!("b1old-e1-b boots on its 0.8.0 chain {:?}", cnt),
        );
        let i = run(cx, outs, &["down", "b1old-e1-b"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["rebuild", "b1old", "--delete-copies"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(copies_of(cx, "b1old").is_empty(), format!("copies left {:?}", copies_of(cx, "b1old")));
        c.no_file(&cx.state("b1old").join("frozen"));
        let cnt = disk_content(&cx.state("b1old").join("WS1-0.qcow2"));
        c.ok(cnt.get("built").is_none(), format!("b1old is built again {:?}", cnt));
        for l in ["b1", "b1old"] {
            let i = run(cx, outs, &["delete", "--lab", l], &[]);
            c.code(&outs[i].1, 0);
        }
        c.ok(
            running_of(cx, "b1").is_empty() && running_of(cx, "b1old").is_empty(),
            format!("left running: {:?}", [running_of(cx, "b1"), running_of(cx, "b1old")]),
        );
    });

    scenario(&mut cx, "bug 2 regression: a copy made after its source changed gets the new contents", &|cx, c, outs| {
        // 0.8.0 kept a copy's frozen disks under its id, which does not change with its
        // contents: once a copy existed, later copies got the old contents. Now every copy
        // is made from the source's disks as they are.
        lab_file(cx, "b2", "WS1", "2019");
        for n in [cx.state("b2")].into_iter().chain(copies_of(cx, "b2").iter().map(|n| cx.state(n))) {
            let _ = std::fs::remove_dir_all(n);
        }
        let i = run(cx, outs, &["up", "b2", "--new", "--name", "a"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["up", "b2-a", "--new", "--name", "b"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["down", "b2-a-b"], &[]);
        c.code(&outs[i].1, 0);
        let b_saved = std::fs::read(cx.state("b2-a-b").join("WS1-0.qcow2")).unwrap_or_default();
        // b2-a changes: an exec, then save
        let i = run(cx, outs, &["up", "b2-a"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["exec", "b2-a", "--", "ipconfig", "/renew"], &[]);
        c.code(&outs[i].1, 0);
        let ex = execs(&cx.state("b2-a").join("WS1.qcow2"));
        c.ok(ex.len() == 1, format!("one exec on b2-a: {:?}", ex));
        let i = run(cx, outs, &["down", "b2-a"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["save", "--lab", "b2-a"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(ex.iter().all(|k| disk_content(&cx.state("b2-a").join("WS1-0.qcow2")).contains_key(k)), "b2-a's saved state has the exec");
        // the next copy has it; the earlier one is unchanged
        let i = run(cx, outs, &["up", "b2-a", "--new", "--name", "c"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, "wtl copy-thin --lab b2-a --name b2-a-c --expires never && wtl start --lab b2-a-c --timeout 2h");
        let cc = disk_content(&cx.state("b2-a-c").join("WS1-0.qcow2"));
        c.ok(!ex.is_empty() && ex.iter().all(|k| cc.contains_key(k)), format!("b2-a-c has b2-a's new contents {:?}", cc));
        c.backing(&cx.state("b2-a-c").join("WS1-0.qcow2"), &cx.state("b2").join("WS1-0.qcow2"));
        let bc = disk_content(&cx.state("b2-a-b").join("WS1-0.qcow2"));
        c.ok(ex.iter().all(|k| !bc.contains_key(k)), format!("b2-a-b does not get them {:?}", bc));
        c.ok(std::fs::read(cx.state("b2-a-b").join("WS1-0.qcow2")).unwrap_or_default() == b_saved, "b2-a-b's saved disk is unchanged");
        let i = run(cx, outs, &["down", "b2-a-c"], &[]);
        c.code(&outs[i].1, 0);

        // a copy 0.8.0 made, which has a copy (on a frozen link of its old saved disk): after
        // it changes, a new copy of it has the new contents, not the frozen ones
        lab_file(cx, "b2old", "WS1", "2019");
        make_080(cx, "b2old", "WS1", "2019-client", false);
        let i = run(cx, outs, &["start", "--lab", "b2old-e1"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["exec", "b2old-e1", "--", "ipconfig"], &[]);
        c.code(&outs[i].1, 0);
        let ex = execs(&cx.state("b2old-e1").join("WS1.qcow2"));
        let i = run(cx, outs, &["up", "b2old-e1", "--new", "--name", "c"], &[]);
        c.code(&outs[i].1, 0);
        dep(c, &outs[i].1, "wtl copy-thin --lab b2old-e1 --name b2old-e1-c --expires never && wtl start --lab b2old-e1-c --timeout 2h");
        let cc = disk_content(&cx.state("b2old-e1-c").join("WS1-0.qcow2"));
        c.ok(
            ex.len() == 1 && ex.iter().all(|k| cc.contains_key(k)) && cc.get("unsaved.e1").is_some() && cc.get("zero.e1").is_some(),
            format!("b2old-e1-c has b2old-e1's current contents {:?}", cc),
        );
        c.backing(&cx.state("b2old-e1-c").join("WS1-0.qcow2"), &cx.state("b2old").join("WS1-0.qcow2"));
        let bc = disk_content(&cx.state("b2old-e1-b").join("WS1-0.qcow2"));
        c.ok(bc.get("unsaved.e1").is_none() && ex.iter().all(|k| !bc.contains_key(k)), format!("b2old-e1-b is unchanged {:?}", bc));
        let i = run(cx, outs, &["down", "b2old-e1-c"], &[]);
        c.code(&outs[i].1, 0);
        for l in ["b2", "b2old"] {
            let i = run(cx, outs, &["delete", "--lab", l, "--delete-copies"], &[]);
            c.code(&outs[i].1, 0);
            c.ok(copies_of(cx, l).is_empty(), format!("copies of {} left {:?}", l, copies_of(cx, l)));
        }
        c.ok(
            running_of(cx, "b2").is_empty() && running_of(cx, "b2old").is_empty(),
            format!("left running: {:?}", [running_of(cx, "b2"), running_of(cx, "b2old")]),
        );
    });
}
