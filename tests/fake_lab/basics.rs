// Scenarios included into main() of tests/fake_lab.rs; they run in file order.
{
    // a test run's result.json (via the lab's `last` link)
    fn last_result(st: &Path) -> (PathBuf, Value) {
        let res = std::fs::canonicalize(st.join("last")).unwrap_or_default();
        let rj = serde_json::from_slice(&std::fs::read(res.join("result.json")).unwrap_or_default()).unwrap_or(Value::Null);
        (res, rj)
    }

    scenario(&mut cx, "usage + help", &|cx, c, outs| {
        let i = run(cx, outs, &["--help"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "--home <DIR>");
        // the model: saved state and unsaved changes
        c.has(o, "A lab has a saved state (what build, copy-thin or the last save made) and, once started,");
        c.has(o, "unsaved changes: stop keeps them, save keeps them for good, reset discards them.");
        c.has(o, "Times take a unit: 30s 15m 2h 30d.");
        c.has(o, "Exit: 0 ok, 1 a step failed (or stop could not power a machine off), 2 error, 3 timeout;");
        // the new commands are listed, the 0.8.0 forms are not
        for cmd in ["build", "rebuild", "delete", "start", "exec", "stop", "save", "copy-thin", "reset", "set", "test", "list", "status"] {
            c.ok(o.stdout.lines().any(|l| l.starts_with(&format!("  {} ", cmd))), format!("--help should list {}", cmd));
        }
        for old in ["run", "up", "restore", "prepare", "down", "rm", "ls"] {
            c.ok(!o.stdout.lines().any(|l| l.starts_with(&format!("  {} ", old))), format!("--help should not list the 0.8.0 form {}", old));
        }
        let i = run(cx, outs, &["test", "--help"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "--config <FILE>");
        c.has(&outs[i].1, "--timeout <TIME>");
        // test needs a run file, build a lab, status either
        let i = run(cx, outs, &["test"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "wtl test needs --config FILE (a run file)");
        let i = run(cx, outs, &["build"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "wtl build needs --lab LAB");
        let i = run(cx, outs, &["status"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "wtl status needs --lab LAB or --config FILE");
        let i = run(cx, outs, &["status", "--lab", "nope"], &[]);
        c.code(&outs[i].1, 2);
        // the home's own labs and the built-in ones
        c.has(&outs[i].1, &format!("no lab nope (wtl list shows the labs; lab files: {}, built in: ", cx.root.join("labs").display()));
        c.has(&outs[i].1, "armmix fresh mixed pki roles school single-2003 single-2008 single-2012");
        c.has(&outs[i].1, "solo solo2003 solo2008 tri win10 win11)");
        // a run file given as --lab, a lab file given as --config
        let conf = cx.cfg("usage.json", "{ \"lab\": \"tri\", \"steps\": [ { \"on\": \"CL1\", \"as\": \"system\", \"run\": \"C:/x.bat\" } ] }");
        let i = run(cx, outs, &["status", "--lab", &conf], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, &format!("--lab {}: this is a run file; give it as --config {}", conf, conf));
        let tri = cx.root.join("labs/tri.json").to_string_lossy().into_owned();
        let i = run(cx, outs, &["test", "--config", &tri], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, &format!("--config {}: this is a lab file; give it as --lab {}", tri, tri));
        // usage errors: clap's wording, exit 2
        let i = run(cx, outs, &["frobnicate", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "unrecognized subcommand 'frobnicate'");
        let i = run(cx, outs, &["status", "--lab", "tri", "--bogus"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "unexpected argument '--bogus'");
        // a mistyped option is an error with a tip, not a value
        let i = run(cx, outs, &["build", "--labb", "x"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "unexpected argument '--labb' found");
        c.has(&outs[i].1, "tip: a similar argument exists: '--lab'");
        // exec's own usage errors exit 125 (its other codes are the command's)
        let i = run(cx, outs, &["exec", "--bogus"], &[]);
        c.code(&outs[i].1, 125);
        c.has(&outs[i].1, "unexpected argument '--bogus' found");
        // times need a unit; a bare number is refused, so is 0
        let i = run(cx, outs, &["test", "--config", &conf, "--wait", "7"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "invalid value '7' for '--wait <TIME>': \"7\" needs a unit: s, m, h or d (30s, 15m, 2h, 30d)");
        let i = run(cx, outs, &["test", "--config", &conf, "--timeout", "30"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "invalid value '30' for '--timeout <TIME>': \"30\" needs a unit");
        let i = run(cx, outs, &["build", "--lab", "tri", "--timeout", "2"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "\"2\" needs a unit");
        let i = run(cx, outs, &["exec", "--lab", "tri", "--on", "CL1", "--run", "whoami", "--timeout", "5"], &[]);
        c.code(&outs[i].1, 125);
        c.has(&outs[i].1, "\"5\" needs a unit");
        let i = run(cx, outs, &["test", "--config", &conf, "--wait", "0s"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "\"0s\": the time must be more than 0");
        let i = run(cx, outs, &["test", "--config", &conf, "--timeout", "5x"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "\"5x\" is not a time: a whole number and s, m, h or d");
        // one lab, given once; flags that exclude each other
        let i = run(cx, outs, &["status", "--lab", "tri", "fresh"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "wtl status: give the lab once, as --lab LAB");
        let i = run(cx, outs, &["test", "--config", &conf, "--reset", "--throwaway"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "the argument '--reset' cannot be used with '--throwaway'");
        let i = run(cx, outs, &["status", "--lab", "tri", "--config", &conf], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "the argument '--lab <LAB>' cannot be used with '--config <FILE>'");
        c.ok(cx.live_fakes().is_empty(), "a usage error started a VM");
    });

    scenario(&mut cx, "config errors are reported before anything starts", &|cx, c, outs| {
        let syntax = cx.cfg("syntax.json", "{ \"lab\": \"tri\", ");
        let i = run(cx, outs, &["test", "--config", &syntax], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "config error");
        c.has(&outs[i].1, "syntax.json: EOF while parsing");
        let other = cx.cfg("other.json", "{ \"lab\": \"nolab\", \"steps\": [ { \"as\": \"system\", \"run\": \"C:/x.bat\" } ] }");
        let i = run(cx, outs, &["test", "--config", &other], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "lab \"nolab\" not found");
        let nostep = cx.cfg("nostep.json", "{ \"lab\": \"tri\", \"mount\": { \"X\": \"../app\" } }");
        let i = run(cx, outs, &["test", "--config", &nostep], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "nothing to do (no steps)");
        // the DC has no logon user, so a step on it needs an explicit `as`
        let dc_as = cx.cfg("dcas.json", "{ \"lab\": \"tri\", \"steps\": [ { \"on\": \"DC\", \"run\": \"C:/x.bat\" } ] }");
        let i = run(cx, outs, &["test", "--config", &dc_as], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "needs an explicit \"as\"");
        // a run file that does not exist
        let i = run(cx, outs, &["test", "--config", "missing.json"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "--config missing.json: no such run file");
        c.ok(cx.live_fakes().is_empty(), "a VM was started");
    });

    scenario(&mut cx, "status before the lab is built; test never builds", &|cx, c, outs| {
        let i = run(cx, outs, &["status", "--lab", "tri"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, &format!("lab tri ({}): domain lab.local, 3 machines", cx.root.join("labs/tri.json").display()));
        c.has(o, "  not built (wtl build --lab tri)");
        c.has(o, "  DC              dc     2019    10.77.98.10     off");
        c.has(o, "  CL2             member win11   10.77.98.21     off");
        c.lacks(o, "last test");
        // the result alone goes to stdout
        c.ok(o.stdout.contains("  not built (wtl build --lab tri)"), "status prints to stdout");
        let i = run(cx, outs, &["status", "--lab", "tri", "--json"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        let j: Value = serde_json::from_str(&o.stdout).unwrap_or(Value::Null);
        c.ok(j["name"] == json!("tri") && j["built"] == json!(false) && j["running"] == json!(false), format!("status --json {}", j));
        let keys: Vec<&str> = j["machines"].as_array().map(|a| a.iter().filter_map(|m| m["key"].as_str()).collect()).unwrap_or_default();
        c.ok(keys == ["DC", "CL1", "CL2"], format!("status --json machines {:?}", keys));
        // test never builds: it says how, and starts nothing
        let conf = cx.cfg(
            "unbuilt.json",
            "{ \"lab\": \"tri\", \"mount\": { \"X\": \"../app\" }, \"steps\": [ { \"on\": \"CL1\", \"as\": \"system\", \"run\": \"X:/setup.bat\" } ] }",
        );
        let i = run(cx, outs, &["test", "--config", &conf], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "lab tri is not built: run wtl build --lab tri");
        c.lacks(&outs[i].1, "=== building");
        let i = run(cx, outs, &["status", "--config", &conf], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "  not built (wtl build --lab tri)");
        c.no_file(&cx.state("tri").join("0-state.json"));
        c.ok(cx.live_fakes().is_empty(), "a VM was started");
    });

    scenario(&mut cx, "JSON 3-machine lab: build it, test per-machine steps", &|cx, c, outs| {
        let st = cx.state("tri");
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        for needle in
            ["=== building lab tri (domain lab.local; 3 machines, once) ===", "DC ready: WTL LAB_DC_READY domain=lab.local", "CL1 ready:", "CL2 ready:"]
        {
            c.has(o, needle);
        }
        c.file(&st.join("0-state.json"));
        for vm in ["DC", "CL1", "CL2"] {
            // a built lab: saved state, no unsaved changes, cleanly stopped
            c.file(&st.join(format!("{}-0.qcow2", vm)));
            c.no_file(&st.join(format!("{}.qcow2", vm)));
            c.file(&st.join(format!("{}.clean", vm)));
        }
        c.ok(o.stdout.is_empty(), format!("build wrote to stdout: {:?}", o.stdout));
        c.ok(cx.live_fakes().is_empty(), format!("build left VMs running: {:?}", cx.live_fakes()));
        let boots = |p: &Path| disk_content(p).keys().filter(|k| k.starts_with("boot.")).count();
        let saved_boots = boots(&st.join("CL1-0.qcow2"));
        // built already: nothing to do
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab tri is built already");
        c.lacks(&outs[i].1, "=== building");
        // a run file living next to the app folder; `on`, `as`, args, expect_exit all exercised
        let conf = cx.cfg(
            "school.json",
            "{\n  \"lab\": \"tri\", \"name\": \"tri-smoke\", \"wait\": 30,\n  \"mount\": { \"X\": \"../app\" },\n  \"steps\": [\n    { \"on\": \"all\", \"as\": \"system\", \"run\": \"X:/setup.bat\" },\n    { \"on\": \"CL1\", \"as\": \"student1\", \"run\": \"X:/smoke.exe\" },\n    { \"on\": [\"CL1\", \"CL2\"], \"run\": \"X:/smoke.exe\", \"args\": \"--quiet\" },\n    { \"on\": \"CL1\", \"as\": \"teacher\", \"run\": \"X:/smoke.exe\" },\n    { \"on\": \"DC\", \"as\": \"system\", \"run\": \"C:\\\\Windows\\\\System32\\\\whoami.exe\" }\n  ]\n}\n",
        );
        let i = run(cx, outs, &["test", "--config", &conf], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        for needle in [
            "lab tri: booting 3 machines from the saved state",
            // per-machine steps, with machine tags
            "[DC system] C:\\Windows\\System32\\whoami.exe -> exit 0",
            "[CL1 system] X:\\setup.bat -> exit 0",
            "[CL2 system] X:\\setup.bat -> exit 0",
            // step 2 is `as student1` on CL1, whose own logon user is student1 -> runs as "logon"
            "[CL1 logon] X:\\smoke.exe -> exit 0",
            "[CL2 logon] X:\\smoke.exe -> exit 0",
            // step 4 is `as teacher` on CL1 (not its logon user) -> the worker runs it as that user
            "[CL1 user] X:\\smoke.exe -> exit 0",
            "[DC] all steps done",
            "[CL1] all steps done",
            "[CL2] all steps done",
            "config: school.json  ->  ALL STEPS OK",
            // the lab stays on for a closer look
            "the lab stays on with the run's mounts: wtl exec --lab tri --on MACHINE --run ...; wtl stop --lab tri",
        ] {
            c.has(o, needle);
        }
        c.lacks(o, "=== building");
        // stdout carries only a command's result: test reports on stderr
        c.ok(o.stdout.is_empty(), format!("test wrote to stdout: {:?}", o.stdout));
        for vm in ["DC", "CL1", "CL2"] {
            // the test runs on unsaved changes over the saved state
            c.backing(&st.join(format!("{}.qcow2", vm)), &st.join(format!("{}-0.qcow2", vm)));
            c.no_file(&st.join(format!("{}.clean", vm)));
        }
        // the win11 member is UEFI -> its own OVMF vars (saved and current) in the state; the others are BIOS
        c.file(&st.join("CL2-OVMF_VARS.fd"));
        c.file(&st.join("CL2-0-OVMF_VARS.fd"));
        c.no_file(&st.join("DC-OVMF_VARS.fd"));
        c.no_file(&st.join("DC-0-OVMF_VARS.fd"));
        // per-machine results under runs/test/<id>/, `last` points at it
        let (res, rj) = last_result(&st);
        c.ok(res.parent() == Some(st.join("runs/test").as_path()), format!("last -> {}", res.display()));
        c.has(o, &format!("results: {}", res.display()));
        c.content(&res.join("CL1/step1out.txt"), b"ran X:\\setup.bat as system on CL1\r\n@echo off\r\necho installing\r\nFAKE_EXIT=0\r\n");
        c.file(&res.join("CL1/screen.png"));
        c.file(&res.join("CL2/serial.log"));
        c.file(&res.join("config.json"));
        // computer names in the serial logs are the machine keys (renamed), not base-image names
        for vm in ["DC", "CL1", "CL2"] {
            let log = std::fs::read_to_string(res.join(format!("{}/serial.log", vm))).unwrap_or_default();
            c.ok(log.contains(&format!("computer={}", vm)), format!("{} serial log should report computer={}", vm, vm));
        }
        // result.json: one record per step with machine/user/exit/expect/duration, status ok
        c.ok(s(&rj, "status") == "ok" && s(&rj, "lab") == "tri" && s(&rj, "config") == "school.json", format!("result.json head {}", rj));
        let steps = rj["steps"].as_array().cloned().unwrap_or_default();
        // DC(1) + CL1(4) + CL2(2) = 7 step records
        c.ok(steps.len() == 7, format!("result.json should have 7 steps, has {}", steps.len()));
        c.ok(steps.iter().all(|s| s["ok"] == json!(true)), "every step ok");
        let find = |m: &str, n: i64| steps.iter().find(|s| s["machine"] == json!(m) && s["n"] == json!(n)).cloned().unwrap_or(Value::Null);
        c.ok(
            find("CL1", 4)["user"] == json!("user") && find("CL1", 4)["script"] == json!("X:\\smoke.exe"),
            format!("CL1 step4 {}", find("CL1", 4)),
        );
        c.ok(find("DC", 1)["machine"] == json!("DC") && find("DC", 1)["exit"] == json!("0"), format!("DC step1 {}", find("DC", 1)));
        // the DC's control disc: fmt=multi, role=dc, and only its own step (whoami on C:)
        let dc_iso = IsoReader::open(&st.join("DC.iso"), true).unwrap();
        let dj: Value = serde_json::from_slice(dc_iso.read("LAB/lab.json").unwrap()).unwrap();
        c.ok(s(&dj, "fmt") == "multi" && s(&dj, "role") == "dc" && s(&dj, "ip") == "10.77.98.10", format!("DC lab.json {}", dj));
        c.ok(dj["run"]["steps"].as_array().map(|a| a.len()) == Some(1), format!("DC should have 1 step: {}", dj["run"]));
        // the run id goes on the control disc (the guest skips a run it has finished)
        let run_id = res.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        c.ok(!run_id.is_empty() && dj["run"]["id"] == json!(run_id), format!("DC run id {} (want {})", dj["run"]["id"], run_id));
        // every machine with steps gets every drive of the run (a step may read other drives)
        c.ok(dj["run"]["mounts"].as_array().map(|a| a.len()) == Some(1), format!("DC mounts: {}", dj["run"]["mounts"]));
        c.file(&st.join("mount-DC-X.iso"));
        // CL1's disc: 4 steps (setup, smoke student1, smoke logon, smoke teacher), one mount X
        let cl1_iso = IsoReader::open(&st.join("CL1.iso"), true).unwrap();
        let cj: Value = serde_json::from_slice(cl1_iso.read("LAB/lab.json").unwrap()).unwrap();
        c.ok(s(&cj, "role") == "member" && s(&cj, "logon_user") == "student1", format!("CL1 lab.json {}", cj));
        c.ok(cj["run"]["steps"].as_array().map(|a| a.len()) == Some(4), format!("CL1 steps {}", cj["run"]["steps"]));
        // the student1 step is its own logon user -> as_=logon; teacher is another user -> as_=user, with creds
        let step =
            |st: &Value, n: i64| st["run"]["steps"].as_array().unwrap().iter().find(|x| x["n"] == json!(n)).cloned().unwrap_or(Value::Null);
        let as_of = |st: &Value, n: i64| step(st, n)["as_"].as_str().unwrap_or("").to_string();
        c.ok(as_of(&cj, 1) == "system", format!("CL1 step1 as_ {}", as_of(&cj, 1)));
        c.ok(as_of(&cj, 2) == "logon", format!("CL1 step2 as_ {}", as_of(&cj, 2)));
        c.ok(
            as_of(&cj, 4) == "user" && step(&cj, 4)["user"] == json!("teacher") && step(&cj, 4)["password"] == json!("Teach!2026"),
            format!("CL1 step4 (teacher) {}", step(&cj, 4)),
        );
        // multicast LAN argv + per-VM cpus; CL2 is UEFI/q35
        let argv = std::fs::read_to_string(&cx.fake_log).unwrap_or_default();
        let line = |tag: &str| argv.lines().rfind(|l| l.contains(tag)).unwrap_or("").replace('\u{1f}', " ");
        let dc_line = line("lab-tri-DC");
        c.ok(
            dc_line.contains("-netdev dgram,id=lan0,remote.type=inet,remote.host=239.") && dc_line.contains("local.port="),
            format!("dc mcast argv: {}", dc_line),
        );
        c.ok(!dc_line.contains("user,id=net0"), "dc should be isolated (no user NAT)");
        let cl2_line = line("lab-tri-CL2");
        c.ok(cl2_line.contains("user,id=net0"), "members keep user NAT");
        c.ok(cl2_line.contains("-smp 4") && cl2_line.contains("-machine q35"), format!("CL2 cpus/uefi: {}", cl2_line));
        // the test booted the unsaved-changes disks, not the saved ones
        c.ok(cl2_line.contains(&format!("file={},", st.join("CL2.qcow2").display())), format!("CL2 boots its unsaved changes: {}", cl2_line));
        c.ok(boots(&st.join("CL1.qcow2")) == saved_boots + 1, "the test's boot is on CL1's unsaved changes");
        c.ok(cx.live_fakes().len() == 3, format!("running VMs: {:?}", cx.live_fakes()));
        let i = run(cx, outs, &["reset", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab tri is back at its saved state (off); its unsaved changes are gone");
        c.ok(cx.live_fakes().is_empty(), format!("still running after reset: {:?}", cx.live_fakes()));
        for vm in ["DC", "CL1", "CL2"] {
            c.no_file(&st.join(format!("{}.qcow2", vm)));
            c.file(&st.join(format!("{}-0.qcow2", vm)));
        }
        // the test's boot never reached the saved state
        c.ok(boots(&st.join("CL1-0.qcow2")) == saved_boots, "the saved disk changed");
    });

    scenario(&mut cx, "JSON lab: a failing step and a bad target", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        // expect_exit mismatch -> A STEP FAILED
        let conf = cx.cfg(
            "fail.json",
            "{\n  \"lab\": \"tri\", \"mount\": { \"X\": \"../app\" },\n  \"steps\": [\n    { \"on\": \"CL1\", \"as\": \"system\", \"run\": \"X:/fail.bat\" }\n  ]\n}\n",
        );
        let i = run(cx, outs, &["test", "--config", &conf], &[]);
        let o = &outs[i].1;
        c.code(o, 1);
        c.lacks(o, "=== building"); // test never builds
        c.has(o, "[CL1 system] X:\\fail.bat -> exit 3 (want 0)");
        c.has(o, "->  A STEP FAILED");
        let (_, rj) = last_result(&cx.state("tri"));
        c.ok(s(&rj, "status") == "failed", format!("result.json status {}", rj["status"]));
        // the lab stayed on: it has unsaved changes, so a plain test refuses; --reset repeats it
        let i = run(cx, outs, &["test", "--config", &conf], &[]);
        c.code(&outs[i].1, 2);
        c.has(
            &outs[i].1,
            "lab tri has unsaved changes (it is running): wtl test --reset discards them first, --throwaway tests its saved state in a temporary copy, wtl save --lab tri keeps them",
        );
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &[]);
        c.code(&outs[i].1, 1);
        c.has(&outs[i].1, "lab tri: discarding its unsaved changes (--reset)");
        c.has(&outs[i].1, "[CL1 system] X:\\fail.bat -> exit 3 (want 0)");
        let i = run(cx, outs, &["reset", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        // a run naming an unknown machine is rejected before boot
        let bad = cx.cfg(
            "bad.json",
            "{ \"lab\": \"tri\", \"mount\": {\"X\":\"../app\"}, \"steps\": [ { \"on\": \"NOPE\", \"as\": \"system\", \"run\": \"X:/setup.bat\" } ] }",
        );
        let i = run(cx, outs, &["test", "--config", &bad], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "is not a machine in lab tri");
        c.ok(cx.live_fakes().is_empty(), "a VM was started for an invalid config");
    });

    scenario(&mut cx, "steps run in order per machine; launchfail; --wait overrides", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        let conf = cx.cfg(
            "order.json",
            "{ \"lab\": \"tri\", \"wait\": 5, \"mount\": { \"x\": \"../app\" }, \"steps\": [\n\
               { \"on\": \"CL1\", \"as\": \"system\", \"run\": \"X:/setup.bat\" },\n\
               { \"on\": \"CL1\", \"run\": \"x:/fail.bat\", \"expect_exit\": 3 },\n\
               { \"on\": \"CL1\", \"run\": \"X:\\\\sub dir\\\\Long Name Script.ps1\" },\n\
               { \"on\": \"CL1\", \"as\": \"system\", \"run\": \"X:/missing.exe\" } ] }\n",
        );
        let i = run(cx, outs, &["test", "--config", &conf, "--reset", "--wait", "7s"], &[]);
        let o = &outs[i].1;
        c.code(o, 1);
        c.has(o, "[CL1 system] X:\\setup.bat -> exit 0");
        // expect_exit 3 makes exit 3 a pass
        c.has(o, "[CL1 logon] X:\\fail.bat -> exit 3");
        c.lacks(o, "fail.bat -> exit 3 (want");
        c.has(o, "[CL1 logon] X:\\sub dir\\Long Name Script.ps1 -> exit 0");
        c.has(o, "ERROR: [CL1 system] X:\\missing.exe -> exit launchfail (want 0)");
        c.has(o, "->  A STEP FAILED");
        let pos = |s: &str| o.text.find(s).unwrap_or(usize::MAX);
        c.ok(
            pos("setup.bat ->") < pos("fail.bat ->")
                && pos("fail.bat ->") < pos("Script.ps1 ->")
                && pos("Script.ps1 ->") < pos("missing.exe ->"),
            "steps out of order",
        );
        let st = cx.state("tri");
        let (res, rj) = last_result(&st);
        c.content(&res.join("CL1/step3out.txt"), b"ran X:\\sub dir\\Long Name Script.ps1 as logon on CL1\r\nWrite-Host hi\r\n");
        c.ok(s(&rj, "status") == "failed", format!("result.json status {}", rj["status"]));
        // only CL1 has steps: no results folder for the others
        c.no_file(&res.join("CL2"));
        let iso = IsoReader::open(&st.join("CL1.iso"), true).unwrap();
        let j: Value = serde_json::from_slice(iso.read("LAB/lab.json").unwrap()).unwrap();
        c.ok(j["run"]["wait"] == json!(7), format!("--wait 7s did not override the run file's wait: {}", j["run"]["wait"]));
        match IsoReader::open(&st.join("mount-CL1-X.iso"), true) {
            Ok(iso) => {
                c.ok(iso.volid == "WTLX", format!("mount disc label {}", iso.volid));
                c.ok(iso.read("sub dir/Long Name Script.ps1") == Some(b"Write-Host hi\r\n".as_slice()), "long name on the mount disc");
            }
            Err(e) => c.ok(false, format!("mount-CL1-X.iso: {}", e)),
        }
        c.no_file(&st.join("mount-CL2-X.iso"));
        // status of the lab a run file names
        let i = run(cx, outs, &["status", "--config", &conf], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "  built 20");
        c.has(o, "; running (it has unsaved changes)");
        c.has(o, "  CL1             member 2019    10.77.98.20     running VNC 127.0.0.1:");
        c.has(o, &format!("  last test: {}", res.display()));
        let i = run(cx, outs, &["status", "--config", &conf, "--json"], &[]);
        let j: Value = serde_json::from_str(&outs[i].1.stdout).unwrap_or(Value::Null);
        c.ok(j["running"] == json!(true) && j["unsaved"] == json!(true) && j["built"] == json!(true), format!("status --json {}", j));
        c.ok(j["last_test"] == json!(res.to_string_lossy()), format!("status --json last_test {}", j["last_test"]));
        // a clean stop keeps the unsaved changes
        let i = run(cx, outs, &["stop", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab tri is off (its unsaved changes are kept)");
        c.ok(cx.live_fakes().is_empty(), format!("still running after stop: {:?}", cx.live_fakes()));
        c.file(&st.join("CL1.qcow2"));
        let i = run(cx, outs, &["status", "--lab", "tri"], &[]);
        c.has(&outs[i].1, "; off, unsaved changes\n");
    });

    scenario(&mut cx, "QMP over TCP (the Windows path)", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        let conf = cx.cfg("tcp.json", "{ \"lab\": \"tri\", \"mount\": { \"Y\": \"../app\" }, \"steps\": [ { \"on\": \"CL2\", \"run\": \"Y:/smoke.exe\" } ] }");
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &[("WTL_QMP", "tcp")]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "[CL2 logon] Y:\\smoke.exe -> exit 0");
        let st = cx.state("tri");
        let addr = std::fs::read_to_string(st.join("CL2.qmp.addr")).unwrap_or_default();
        c.ok(addr.starts_with("tcp:127.0.0.1:"), format!("CL2.qmp.addr {:?}", addr));
        c.file(&last_result(&st).0.join("CL2/screen.png"));
        // status/reset find the TCP monitors without being told again
        let i = run(cx, outs, &["status", "--lab", "tri"], &[]);
        c.has(&outs[i].1, "  CL2             member win11   10.77.98.21     running");
        let i = run(cx, outs, &["reset", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(cx.live_fakes().is_empty(), format!("still running after reset: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "guest reports LAB_FAIL -> exit 2 + screenshot (old QEMU: PPM)", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        let conf = cx.cfg(
            "labfail.json",
            "{ \"lab\": \"tri\", \"mount\": { \"X\": \"../app\" }, \"steps\": [ { \"on\": \"CL1\", \"as\": \"system\", \"run\": \"X:/labfail.bat\" } ] }",
        );
        let st = cx.state("tri");
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &[("FAKE_OLD_QEMU", "1")]);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, "ERROR: config run: CL1 reported: WTL LAB_FAIL | fake guest: CL1: step 1 blew up (line 42)");
        c.has(o, "the VMs keep running - wtl stop --lab tri (--kill), wtl reset --lab tri");
        c.has(o, "screenshot: ");
        c.ok(std::fs::read(st.join("CL1-fail.png")).unwrap_or_default().starts_with(b"\x89PNG"), "CL1-fail.png is not a PNG");
        let (_, rj) = last_result(&st);
        c.ok(s(&rj, "status") == "error", format!("result.json status {}", rj["status"]));
        let i = run(cx, outs, &["reset", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(cx.live_fakes().is_empty(), format!("still running after reset: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "guest hangs -> timeout exit 3", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        // --timeout covers the whole test and beats the run file's timeout_min
        let conf = cx.cfg(
            "hang.json",
            "{ \"lab\": \"tri\", \"timeout_min\": 50, \"mount\": { \"X\": \"../app\" }, \"steps\": [ { \"on\": \"CL1\", \"run\": \"X:/hang.bat\" } ] }",
        );
        let i = run(cx, outs, &["test", "--config", &conf, "--reset", "--timeout", "8s"], &[]);
        let o = &outs[i].1;
        c.code(o, 3);
        // the lab came up; the hanging step ran into the limit
        c.has(o, "running hang.json (steps on 1 machine(s))");
        c.has(o, "ERROR: config run: timeout (--timeout 8s)");
        c.lacks(o, "timeout_min");
        let (_, rj) = last_result(&cx.state("tri"));
        c.ok(s(&rj, "status") == "timeout", format!("result.json status {}", rj["status"]));
        let i = run(cx, outs, &["reset", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(cx.live_fakes().is_empty(), format!("still running after reset: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "VM dies mid-test -> exit 2", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        let conf = cx.cfg(
            "crash.json",
            "{ \"lab\": \"tri\", \"mount\": { \"X\": \"../app\" }, \"steps\": [ { \"on\": \"CL1\", \"as\": \"system\", \"run\": \"X:/crash.bat\" } ] }",
        );
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "ERROR: config run: the CL1 VM exited");
        let st = cx.state("tri");
        let (_, rj) = last_result(&st);
        c.ok(s(&rj, "status") == "error", format!("result.json status {}", rj["status"]));
        // the dead machine is off and not cleanly stopped; the others still run
        let i = run(cx, outs, &["status", "--lab", "tri", "--json"], &[]);
        let j: Value = serde_json::from_str(&outs[i].1.stdout).unwrap_or(Value::Null);
        let m = |k: &str| j["machines"].as_array().and_then(|a| a.iter().find(|m| m["key"] == json!(k)).cloned()).unwrap_or(Value::Null);
        c.ok(m("CL1")["running"] == json!(false) && m("DC")["running"] == json!(true), format!("status after the crash {}", j));
        c.no_file(&st.join("CL1.clean"));
        let i = run(cx, outs, &["reset", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(cx.live_fakes().is_empty(), format!("still running after reset: {:?}", cx.live_fakes()));
    });
}
