// Scenarios included into main() of tests/fake_lab.rs; they run in file order.
{
    scenario(&mut cx, "exec: a command on a started machine; changed and new files on its mount; results kept", &|cx, c, outs| {
        // the results of every `wtl exec` of a lab: runs/exec/<time>-<id>/, oldest first
        fn exec_runs(st: &Path) -> Vec<PathBuf> {
            let mut v: Vec<PathBuf> =
                std::fs::read_dir(st.join("runs/exec")).map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default();
            v.sort();
            v
        }
        // the one result folder that is not in `before`
        fn new_run(st: &Path, before: &[PathBuf]) -> Option<PathBuf> {
            let new: Vec<PathBuf> = exec_runs(st).into_iter().filter(|p| !before.contains(p)).collect();
            if new.len() == 1 { new.into_iter().next() } else { None }
        }
        fn result_of(dir: &Path) -> Value {
            serde_json::from_str(&std::fs::read_to_string(dir.join("result.json")).unwrap_or_default()).unwrap_or(Value::Null)
        }
        let app = cx.tmp.join("execapp");
        let _ = std::fs::remove_dir_all(&app);
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(app.join("t.bat"), "version one\r\nFAKE_EXIT=0\r\n").unwrap();
        let conf =
            cx.cfg("exec.json", "{ \"lab\": \"solo\", \"mount\": { \"X\": \"../execapp\" }, \"steps\": [ { \"run\": \"X:/t.bat\" } ] }\n");
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let st = cx.state("solo");
        let _ = std::fs::remove_dir_all(st.join("runs/exec"));
        // a lab that is off: exec says how to start it, before anything else
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["exec", "--lab", "solo", "--run", "X:/t.bat"], &[]);
        c.code(&outs[i].1, 125);
        c.has(&outs[i].1, "WS1 is not running (wtl start --lab solo starts it)");
        let i = run(cx, outs, &["exec", "--config", &conf, "--run", "X:/t.bat"], &[]);
        c.code(&outs[i].1, 125);
        c.has(&outs[i].1, "WS1 is not running (wtl start --lab solo starts it)");
        c.ok(exec_runs(&st).is_empty(), format!("an exec that did not run keeps no results: {:?}", exec_runs(&st)));
        // started with the run file's mounts (no steps): the control disc says exec
        let i = run(cx, outs, &["start", "--config", &conf], &[]);
        c.code(&outs[i].1, 0);
        let iso = IsoReader::open(&st.join("WS1.iso"), true).unwrap();
        let j: Value = serde_json::from_slice(iso.read("LAB/lab.json").unwrap()).unwrap();
        c.ok(j["exec"] == json!(true), "the control disc says exec");
        c.ok(j["run"]["steps"] == json!([]), format!("start carries no steps: {}", j["run"]));
        c.file(&st.join("WS1.exec.json"));
        // the files as they were: nothing refreshed, the program's output on stdout, its exit;
        // --args is one string, passed on unchanged; --on is case-insensitive
        let i = run(cx, outs, &["exec", "--lab", "solo", "--on", "ws1", "--run", "X:/t.bat", "--args", "\"a b\" c"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "ran X:\\t.bat [\"a b\" c] as logon on WS1 (WTL_MACHINE=WS1)");
        c.has(o, "version one");
        c.has(o, "to stderr");
        c.has(o, "[WS1 logon] X:\\t.bat \"a b\" c -> exit 0");
        c.lacks(o, "refreshed");
        c.ok(o.stdout.contains("version one") && !o.stdout.contains("to stderr"), format!("stdout is the program's stdout: {:?}", o.stdout));
        // its results: runs/exec/<time>-<id>/ with the output and result.json
        let runs = exec_runs(&st);
        c.ok(runs.len() == 1, format!("one exec result: {:?}", runs));
        if let Some(d) = runs.first() {
            let r = result_of(d);
            let name = d.file_name().unwrap().to_string_lossy().into_owned();
            c.ok(
                !s(&r, "id").is_empty() && name.ends_with(&format!("-{}", s(&r, "id"))) && name.len() > s(&r, "id").len() + 10,
                format!("folder {} is <time>-<id> of {}", name, r),
            );
            c.ok(
                s(&r, "machine") == "WS1"
                    && s(&r, "program") == "X:\\t.bat"
                    && s(&r, "args") == "\"a b\" c"
                    && s(&r, "as") == "logon"
                    && s(&r, "status") == "ok"
                    && r["exit_code"] == json!(0),
                format!("result.json {}", r),
            );
            let out = std::fs::read_to_string(d.join("stdout.txt")).unwrap_or_default();
            c.ok(out.contains("ran X:\\t.bat") && out.contains("version one") && !out.contains("to stderr"), format!("stdout.txt {:?}", out));
            c.content(&d.join("stderr.txt"), b"to stderr\r\n");
            // the disk the machine runs on got the command (the fake guest's mark)
            let disk = disk_content(&st.join("WS1.qcow2"));
            let id = s(&r, "id");
            c.ok(disk.get(&format!("exec.{}", id)).is_some_and(|v| v == "X:\\t.bat \"a b\" c"), format!("WS1's disk {:?}", disk));
        }
        // a changed file and a new one: X: is refreshed first; the exit code is the program's
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(app.join("t.bat"), "version two, longer\r\nFAKE_EXIT=4\r\n").unwrap();
        std::fs::write(app.join("new.bat"), "brand new\r\n").unwrap();
        let before = exec_runs(&st);
        let i = run(cx, outs, &["exec", "--config", &conf, "--as", "system", "--run", "X:/t.bat"], &[]);
        let o = &outs[i].1;
        c.code(o, 4);
        c.has(o, "WS1 mount X: <- ");
        c.has(o, "(refreshed");
        c.has(o, "version two, longer");
        c.has(o, "as system on WS1");
        c.has(o, "[WS1 system] X:\\t.bat -> exit 4");
        let d = new_run(&st, &before);
        c.ok(d.is_some(), format!("one more exec result: {:?}", exec_runs(&st)));
        if let Some(d) = &d {
            let r = result_of(d);
            c.ok(
                s(&r, "machine") == "WS1"
                    && s(&r, "program") == "X:\\t.bat"
                    && s(&r, "as") == "system"
                    && s(&r, "status") == "failed"
                    && r["exit_code"] == json!(4),
                format!("result.json {}", r),
            );
        }
        let i = run(cx, outs, &["exec", "--lab", "solo", "--as", "admin2", "--run", "X:/new.bat"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "brand new");
        c.has(&outs[i].1, "as user on WS1");
        c.lacks(&outs[i].1, "refreshed");
        // --no-refresh: a changed file is not seen
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(app.join("new.bat"), "newer still\r\n").unwrap();
        let i = run(cx, outs, &["exec", "--lab", "solo", "--no-refresh", "--run", "X:/new.bat"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "brand new");
        c.lacks(&outs[i].1, "newer still");
        c.lacks(&outs[i].1, "refreshed");
        // a file that is not there: 127, and the result says so
        let before = exec_runs(&st);
        let i = run(cx, outs, &["exec", "--lab", "solo", "--run", "X:/nope.exe"], &[]);
        c.code(&outs[i].1, 127);
        c.has(&outs[i].1, "could not start it: The system cannot find the file specified");
        let d = new_run(&st, &before);
        c.ok(d.is_some(), format!("one more exec result: {:?}", exec_runs(&st)));
        if let Some(d) = &d {
            let r = result_of(d);
            c.ok(
                s(&r, "program") == "X:\\nope.exe" && s(&r, "status") == "launchfail" && r["exit_code"].is_null(),
                format!("result.json of a program that did not start {}", r),
            );
        }
        let before = exec_runs(&st).len();
        // usage errors and what exec itself refuses: 125, nothing run, no results
        let i = run(cx, outs, &["exec", "--lab", "solo", "--as", "nobody", "--run", "cmd"], &[]);
        c.code(&outs[i].1, 125);
        c.has(&outs[i].1, "--as nobody: not a lab user (system, logon, tester, admin2)");
        let i = run(cx, outs, &["exec", "--lab", "solo", "--on", "WS9", "--run", "cmd"], &[]);
        c.code(&outs[i].1, 125);
        c.has(&outs[i].1, "solo has no machine WS9 (machines: WS1)");
        let i = run(cx, outs, &["exec", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 125);
        c.has(&outs[i].1, "wtl exec needs --run PROGRAM, --powershell TEXT or --powershell-file FILE");
        for (args, says) in [
            (vec!["--run", "cmd", "--powershell", "dir"], "either --run or a script, not both"),
            (vec!["--powershell", "dir", "--powershell-file", "x.ps1"], "either --powershell or --powershell-file, not both"),
            (vec!["--powershell", "dir", "--args", "x"], "--args goes with --run; a script takes none"),
            (vec!["--powershell", " \n"], "the script is empty"),
            (vec!["--powershell-file", "nosuch.ps1"], "--powershell-file nosuch.ps1"),
        ] {
            let i = run(cx, outs, &[vec!["exec", "--lab", "solo"], args].concat(), &[]);
            c.code(&outs[i].1, 125);
            c.has(&outs[i].1, says);
        }
        let i = run(cx, outs, &["exec", "--run", "cmd"], &[]);
        c.code(&outs[i].1, 125);
        c.has(&outs[i].1, "wtl exec needs --lab LAB or --config FILE");
        let i = run(cx, outs, &["exec", "--lab", "solo", "--config", &conf, "--run", "cmd"], &[]);
        c.code(&outs[i].1, 125);
        c.has(&outs[i].1, "cannot be used with");
        // a time is written with its unit; a bare number only in the 0.8.0 form
        for t in ["10", "0s", "ten"] {
            let i = run(cx, outs, &["exec", "--lab", "solo", "--timeout", t, "--run", "cmd"], &[]);
            c.code(&outs[i].1, 125);
            c.has(&outs[i].1, &format!("--timeout {:?}", t));
        }
        let i = run(cx, outs, &["exec", "--lab", "solo", "--bogus", "--run", "cmd"], &[]);
        c.code(&outs[i].1, 125);
        c.has(&outs[i].1, "unexpected argument '--bogus'");
        // no positional words in the new form
        let i = run(cx, outs, &["exec", "--lab", "solo", "--run", "cmd", "extra"], &[]);
        c.code(&outs[i].1, 125);
        c.has(&outs[i].1, "either --lab/--config with --run and --args, or the 0.8.0 form");
        c.ok(exec_runs(&st).len() == before, format!("refused execs keep no results: {:?}", exec_runs(&st)));
        // the old discs are deleted as new ones go in
        let isos: Vec<String> = std::fs::read_dir(&st)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".exec-") || n.starts_with("mount-"))
            .collect();
        c.ok(isos.len() == 2, format!("one exec disc and one mount disc left: {:?}", isos));
        // exec's changes are unsaved changes: stop keeps them, reset discards them
        let i = run(cx, outs, &["stop", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        c.file(&st.join("WS1.qcow2"));
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        c.no_file(&st.join("WS1.qcow2"));
        c.ok(!exec_runs(&st).is_empty(), "reset keeps the exec results");
        c.ok(cx.live_fakes().is_empty(), format!("still running: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "exec: commands side by side; changed files wait for them; scripts; --results", &|cx, c, outs| {
        // `wtl exec ARGS` in the background, once the guest has started it
        fn on(cx: &Ctx, c: &mut Check, serial: &Path, args: &[&str], mark: &str) -> std::process::Child {
            let seen = || std::fs::read_to_string(serial).unwrap_or_default().matches(mark).count();
            let before = seen();
            let child = cx.spawn_lab(&[&["exec", "--lab", "solo"], args].concat(), &[]);
            let end = Instant::now() + Duration::from_secs(30);
            while seen() == before && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(50));
            }
            c.ok(seen() > before, format!("{:?} never started", args));
            child
        }
        fn interrupt(child: &std::process::Child) {
            let _ = Command::new("kill").args(["-INT", &child.id().to_string()]).status();
        }
        // how it ended: its exit code, and all it said
        fn end_of(child: std::process::Child) -> (i32, String) {
            let o = child.wait_with_output().unwrap();
            (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&[o.stdout, o.stderr].concat()).into_owned())
        }
        let app = cx.tmp.join("sideapp");
        let _ = std::fs::remove_dir_all(&app);
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(app.join("hang.bat"), "FAKE_HANG\r\n").unwrap();
        std::fs::write(app.join("t.bat"), "version one\r\n").unwrap();
        let mount = format!("X={}", app.display());
        let st = cx.state("solo");
        let serial = st.join("WS1.serial.log");
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["start", "--lab", "solo", "--mount", &mount], &[]);
        c.code(&outs[i].1, 0);

        // two that run on, and a third beside them; its results where it was told to keep them
        let hang = "path=X:\\hang.bat";
        let one = on(cx, c, &serial, &["--run", "X:/hang.bat", "--timeout", "10m"], hang);
        let two = on(cx, c, &serial, &["--as", "system", "--run", "X:/hang.bat", "--timeout", "10m"], hang);
        let kept = cx.tmp.join("kept/one");
        let file = cx.tmp.join("cfg/check.ps1");
        std::fs::write(&file, "\u{feff}# what it is\r\nGet-Date\r\nFAKE_EXIT=3\r\n").unwrap();
        let i = run(cx, outs, &["exec", "--lab", "solo", "--powershell-file", "check.ps1", "--results", kept.to_str().unwrap()], &[]);
        let o = &outs[i].1;
        c.code(o, 3);
        c.has(o, "[WS1 logon] check.ps1 -> exit 3");
        c.ok(o.stdout.contains("in X:\\\r\n# what it is\r\nGet-Date"), format!("the script, in X:, without its mark: {:?}", o.stdout));
        let r: Value = serde_json::from_str(&std::fs::read_to_string(kept.join("result.json")).unwrap_or_default()).unwrap_or(Value::Null);
        c.ok(s(&r, "status") == "failed" && r["exit_code"] == json!(3) && s(&r, "program") == "check.ps1", format!("--results: {}", r));
        c.ok(std::fs::read_to_string(kept.join("stdout.txt")).is_ok_and(|t| t.contains("Get-Date")), "--results: stdout.txt");
        // the text itself: the log calls it by its first line
        let i = run(cx, outs, &["exec", "--lab", "solo", "--powershell", "# a note\n'first'\n'second'"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "[WS1 logon] 'first' ... -> exit 0");
        c.has(&outs[i].1, "'second'");
        // the results of those that run say so, with the pid of their wtl
        let running: Vec<Value> = std::fs::read_dir(st.join("runs/exec"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| serde_json::from_str::<Value>(&std::fs::read_to_string(e.path().join("result.json")).ok()?).ok())
            .filter(|r| s(r, "status") == "running")
            .collect();
        let pids: Vec<u64> = running.iter().filter_map(|r| r["pid"].as_u64()).collect();
        c.ok(
            pids.len() == 2 && [one.id(), two.id()].iter().all(|p| pids.contains(&(*p as u64))),
            format!("results that run: {:?}", running),
        );

        // a changed file: it waits for those two, and holds up no other
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(app.join("t.bat"), "version two, longer\r\n").unwrap();
        let waits = cx.spawn_lab(&["exec", "--lab", "solo", "--run", "X:/t.bat"], &[]);
        std::thread::sleep(Duration::from_millis(1500));
        let i = run(cx, outs, &["exec", "--lab", "solo", "--no-refresh", "--run", "X:/t.bat"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "version one");
        // one of them stopped, the other runs on
        interrupt(&one);
        let (code, said) = end_of(one);
        c.ok(code == 130 && said.contains("stopped (Ctrl-C)"), format!("the first stopped: {} {}", code, said));
        let ran = std::fs::read_to_string(&serial).unwrap_or_default().matches("path=X:\\t.bat").count();
        c.ok(ran == 1, format!("the one with changed files waited for the second: {} runs", ran));
        interrupt(&two);
        let (code, said) = end_of(two);
        c.ok(code == 130 && said.contains("stopped (Ctrl-C)"), format!("the second stopped: {} {}", code, said));
        let (code, said) = end_of(waits);
        c.ok(
            code == 0
                && said.contains("the files of X: changed, and a program that runs on WS1 may read from it: waiting for it to end")
                && said.contains("version two, longer"),
            format!("then it ran, with the new files: {} {}", code, said),
        );
        let left: Vec<String> = std::fs::read_dir(&st)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".exec-") || n.starts_with("mount-"))
            .collect();
        c.ok(left.len() == 2, format!("one exec disc and one mount disc left: {:?}", left));

        // a guest of an older wtl runs one at a time: the next waits, and it takes no script
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["start", "--lab", "solo", "--mount", &mount], &[("FAKE_OLD_EXEC", "1")]);
        c.code(&outs[i].1, 0);
        let one = on(cx, c, &serial, &["--run", "X:/hang.bat", "--timeout", "3s"], hang);
        let i = run(cx, outs, &["exec", "--lab", "solo", "--powershell", "dir"], &[]);
        c.code(&outs[i].1, 125);
        c.has(&outs[i].1, "WS1 was started by an older wtl, and takes no script");
        let i = run(cx, outs, &["exec", "--lab", "solo", "--run", "X:/t.bat"], &[]);
        c.code(&outs[i].1, 0);
        let log = std::fs::read_to_string(&serial).unwrap_or_default();
        let done = log.find("exit=timeout").unwrap_or(usize::MAX);
        c.ok(log.find("path=X:\\t.bat").is_some_and(|p| p > done), "it ran after the first had ended");
        c.ok(end_of(one).0 == 124, "the first ran to its timeout");
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        c.no_file(&st.join("WS1.exec.lock"));
        c.no_file(&st.join("WS1.exec.busy"));
        c.ok(cx.live_fakes().is_empty(), format!("still running: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "exec: --on is needed on a lab with more than one machine; it names them", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["exec", "--lab", "tri", "--run", "ipconfig"], &[]);
        c.code(&outs[i].1, 125);
        c.has(&outs[i].1, "tri has 3 machines: name one with --on (DC CL1 CL2)");
        c.ok(cx.live_fakes().is_empty(), format!("running: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "bug 3: steps and exec run a cmd built-in or a program on the PATH, no drive", &|cx, c, outs| {
        // 0.8.0 refused these with "must start with a drive"; the guest (lab.ps1) resolves them
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let conf = cx.cfg(
            "nodrive.json",
            "{ \"lab\": \"solo\", \"steps\": [\n\
               { \"run\": \"ipconfig\", \"args\": \"/all\" },\n\
               { \"as\": \"system\", \"run\": \"DIR\", \"args\": \"/b C:\\\\\" },\n\
               { \"as\": \"admin2\", \"run\": \"whoami.exe\" } ] }\n",
        );
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.lacks(o, "must start with a drive");
        c.has(o, "[WS1 logon] ipconfig -> exit 0");
        c.has(o, "[WS1 system] DIR -> exit 0");
        c.has(o, "[WS1 user] whoami.exe -> exit 0");
        c.has(o, "ALL STEPS OK");
        // the names reach the guest as written: lab.ps1 decides how to start them
        let st = cx.state("solo");
        let iso = IsoReader::open(&st.join("WS1.iso"), true).unwrap();
        let j: Value = serde_json::from_slice(iso.read("LAB/lab.json").unwrap()).unwrap();
        let paths: Vec<&str> = j["run"]["steps"].as_array().into_iter().flatten().map(|s| s["path"].as_str().unwrap_or("")).collect();
        c.ok(paths == ["ipconfig", "DIR", "whoami.exe"], format!("step paths on the control disc: {:?}", paths));
        let args: Vec<&str> = j["run"]["steps"].as_array().into_iter().flatten().map(|s| s["args"].as_str().unwrap_or("")).collect();
        c.ok(args == ["/all", "/b C:\\", ""], format!("step args on the control disc: {:?}", args));
        // exec (the lab stays on after the test): a built-in and a PATH program, as each
        // identity; the request carries them unchanged
        for (who, want) in [("logon", "logon"), ("system", "system"), ("admin2", "user")] {
            let i = run(cx, outs, &["exec", "--lab", "solo", "--as", who, "--run", "dir", "--args", "/b"], &[]);
            c.code(&outs[i].1, 0);
            c.has(&outs[i].1, &format!("ran dir [/b] as {} on WS1", want));
            let i = run(cx, outs, &["exec", "--lab", "solo", "--as", who, "--run", "ipconfig"], &[]);
            c.code(&outs[i].1, 0);
            c.has(&outs[i].1, &format!("ran ipconfig [] as {} on WS1", want));
        }
        // --args may start with a dash, and is not split or re-quoted
        let i = run(cx, outs, &["exec", "--lab", "solo", "--run", "ipconfig", "--args", "-all \"x y\""], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "ran ipconfig [-all \"x y\"] as logon on WS1");
        // a UNC path, as in 0.8.0 (the DC's NETLOGON share in an AD lab)
        let i = run(cx, outs, &["exec", "--lab", "solo", "--run", "//DC1/NETLOGON/logon.bat"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "ran //DC1/NETLOGON/logon.bat [] as logon on WS1");
        // a folder without a drive, or arguments in the name: refused on the host
        let i = run(cx, outs, &["exec", "--lab", "solo", "--run", "sub/a.bat"], &[]);
        c.code(&outs[i].1, 125);
        c.has(&outs[i].1, "program \"sub/a.bat\" must be a path with a drive (X:/setup.bat) or a program name without a folder");
        let i = run(cx, outs, &["exec", "--lab", "solo", "--run", "ipconfig /all"], &[]);
        c.code(&outs[i].1, 125);
        c.has(&outs[i].1, "put its arguments in \"args\"");
        let bad = cx.cfg("nodrive-bad.json", "{ \"lab\": \"solo\", \"steps\": [ { \"run\": \".\\\\a.exe\" } ] }\n");
        let i = run(cx, outs, &["test", "--config", &bad, "--reset"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "step 1: run \".\\\\a.exe\" must be a path with a drive");
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        // the 2003 / 2008 R2 guest scripts start only a path: refused before anything boots
        let old = cx.cfg("nodrive-2008.json", "{ \"lab\": \"solo2008\", \"steps\": [ { \"run\": \"ipconfig\" } ] }\n");
        let i = run(cx, outs, &["test", "--config", &old, "--reset"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "run \"ipconfig\" on WS2008: ");
        c.has(&outs[i].1, "starts only a path with a drive");
        c.ok(cx.live_fakes().is_empty(), format!("still running: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "test vars: extends, ${WTL_*}, the guest's env, secrets masked", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        std::fs::create_dir_all(cx.tmp.join("cfg/base")).unwrap();
        // the base file's mount is relative to the base file (cfg/base/ -> ../../app)
        cx.cfg(
            "base/vars-base.json",
            "{ \"vars\": { \"WTL_DIR\": \"../../app\", \"WTL_KEY\": { \"secret\": true }, \"WTL_TAG\": \"base\" },\n\
               \"lab\": \"solo\", \"mount\": { \"X\": \"${WTL_DIR}\" },\n\
               \"steps\": [ { \"as\": \"system\", \"run\": \"X:/setup.bat\", \"args\": \"-Key ${WTL_KEY} -Tag ${WTL_TAG} $env:PATH\" } ] }\n",
        );
        let conf = cx.cfg("vars.json", "{ \"extends\": \"./base/vars-base.json\", \"vars\": { \"WTL_TAG\": \"child\" } }\n");
        // a required var that is not set: refused before anything starts
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "WTL_KEY is not set");
        let i = run(cx, outs, &["status", "--config", &conf], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "WTL_KEY is not set");
        c.ok(cx.live_fakes().is_empty(), format!("running: {:?}", cx.live_fakes()));

        let env = [("WTL_KEY", "s3cr3t-value"), ("WTL_TAG", "fromenv")];
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &env);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "[WS1 system] X:\\setup.bat -> exit 0");
        c.lacks(o, "s3cr3t-value");
        c.lacks(o, "built before step variables");
        let st = cx.state("solo");
        let iso = IsoReader::open(&st.join("WS1.iso"), true).unwrap();
        let j: Value = serde_json::from_slice(iso.read("LAB/lab.json").unwrap()).unwrap();
        // the guest gets every var with its real value, in declaration order
        // ... then wtl's own: who and where the step runs
        let run_env = j["run"]["env"].as_object().cloned().unwrap_or_default();
        let names: Vec<&str> = run_env.keys().map(String::as_str).collect();
        c.ok(
            names
                == [
                    "WTL_DIR",
                    "WTL_KEY",
                    "WTL_TAG",
                    "WTL_ENVIRONMENT",
                    "WTL_ENVIRONMENT_ID",
                    "WTL_MACHINE",
                    "WTL_RUN_ID",
                    "WTL_HOSTNAME",
                    "WTL_HOST_WS1",
                ]
                && run_env["WTL_DIR"] == json!("../../app")
                && run_env["WTL_KEY"] == json!("s3cr3t-value")
                && run_env["WTL_TAG"] == json!("fromenv")
                && run_env["WTL_ENVIRONMENT"] == json!("solo")
                && run_env["WTL_MACHINE"] == json!("WS1"),
            format!("lab.json run.env {}", j["run"]["env"]),
        );
        let step1 = j["run"]["steps"][0].clone();
        c.ok(step1["args"] == json!("-Key s3cr3t-value -Tag fromenv $env:PATH"), format!("step 1 {}", step1));
        // result.json (the newest test run, runs/test/<id>/) lists the values used, the secret as ***
        let res = std::fs::canonicalize(st.join("last")).unwrap_or_default();
        c.ok(res.parent() == Some(st.join("runs/test").as_path()), format!("last -> {}", res.display()));
        let raw = std::fs::read_to_string(res.join("result.json")).unwrap_or_default();
        let rj: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        c.ok(s(&rj, "status") == "ok", format!("result.json status {}", rj["status"]));
        c.ok(
            rj["vars"] == json!({ "WTL_DIR": "../../app", "WTL_KEY": "***", "WTL_TAG": "fromenv" }),
            format!("result.json vars {}", rj["vars"]),
        );
        c.ok(!raw.contains("s3cr3t-value"), "result.json has no secret");
        // config.json is the run file as written
        c.content(&res.join("config.json"), std::fs::read(&conf).unwrap_or_default().as_slice());
        // exec --config: the run file's vars are set for the command too, the secret's real value
        let i = run(cx, outs, &["exec", "--config", &conf, "--run", "X:/setup.bat"], &env);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "installing");
        c.lacks(&outs[i].1, "s3cr3t-value");

        // a secret in an error message is masked too
        let bad = cx.cfg(
            "vars-bad.json",
            "{ \"extends\": \"./base/vars-base.json\", \"steps\": [ { \"as\": \"system\", \"run\": \"X:/${WTL_KEY}.zip\" } ] }\n",
        );
        let i = run(cx, outs, &["test", "--config", &bad, "--reset"], &env);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "X:/***.zip");
        c.lacks(&outs[i].1, "s3cr3t-value");

        // a saved state built before run vars: the SYSTEM worker cannot set them -> a warning
        let zp = st.join("0-state.json");
        let zero = std::fs::read_to_string(&zp).unwrap_or_default();
        let mut z: Value = serde_json::from_str(&zero).unwrap_or(Value::Null);
        c.ok(z["guest"] == json!(["step-env"]), format!("0-state.json {}", zero));
        if let Some(m) = z.as_object_mut() {
            m.remove("guest");
        }
        std::fs::write(&zp, z.to_string()).unwrap();
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &env);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "built before step variables");
        std::fs::write(&zp, zero).unwrap();
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(cx.live_fakes().is_empty(), format!("still running: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "Server 2008 R2 (VHD import): workgroup test uses its own PowerShell 2.0 scripts", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "solo2008"], &[]);
        c.code(&outs[i].1, 0);
        let build = outs[i].1.text.clone();
        let conf = cx.cfg(
            "s2008.json",
            "{ \"lab\": \"solo2008\", \"mount\": { \"X\": \"../app\" }, \"steps\": [\n\
               { \"as\": \"system\", \"run\": \"X:/setup.bat\" },\n\
               { \"run\": \"X:/smoke.exe\" } ] }\n",
        );
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "WS2008 ready");
        // the build (when this scenario made it) waited for the guest's own ready event
        c.ok(
            build.contains("is built already") || build.contains("WS2008 ready: WTL LAB_CLIENT_READY"),
            "the build saw WS2008's LAB_CLIENT_READY",
        );
        c.has(o, "ALL STEPS OK");
        // the control disc must carry the 2008 (PowerShell 2.0) guest scripts, not the shared
        // PS4 ones: guest_file_for picked guest/2008/ over guest/
        let st = cx.state("solo2008");
        let iso = IsoReader::open(&st.join("WS2008.iso"), true).unwrap();
        let lab = String::from_utf8_lossy(iso.read("LAB/lab.ps1").unwrap()).into_owned();
        c.ok(lab.contains("ConvertFrom-WtlJson"), "the 2008 control disc carries the PS2 lab.ps1");
        let svc = String::from_utf8_lossy(iso.read("LAB/labsvc.ps1").unwrap()).into_owned();
        c.ok(svc.contains("ConvertFrom-WtlJson"), "the 2008 control disc carries the PS2 labsvc.ps1");
        let j: Value = serde_json::from_slice(iso.read("LAB/lab.json").unwrap()).unwrap();
        c.ok(s(&j, "mode") == "workgroup", format!("lab.json {}", j));
        // an imported Hyper-V VHD boots from IDE, not AHCI (else old Windows 0x7Bs)
        let argv = std::fs::read_to_string(&cx.fake_log).unwrap_or_default();
        let line = argv.lines().rfind(|l| l.contains("lab-solo2008-WS2008")).unwrap_or("").replace('\u{1f}', " ");
        c.ok(line.contains("id=disk0,if=ide") && !line.contains("ich9-ahci"), format!("WS2008 argv: {}", line));
        c.ok(line.contains("usb-tablet"), format!("WS2008 keeps the USB tablet: {}", line));
        // its guest scripts take no exec requests: refused on the host, nothing run
        let i = run(cx, outs, &["exec", "--lab", "solo2008", "--run", "X:/setup.bat"], &[]);
        c.code(&outs[i].1, 125);
        c.has(&outs[i].1, "WS2008: wtl exec needs Windows Server 2012 R2 or newer");
        let i = run(cx, outs, &["reset", "--lab", "solo2008"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(cx.live_fakes().is_empty(), format!("still running: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "Server 2003 (VHD import, no PowerShell): workgroup test carries the VBScript guest", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "solo2003"], &[]);
        c.code(&outs[i].1, 0);
        let build = outs[i].1.text.clone();
        let conf = cx.cfg(
            "s2003.json",
            "{ \"lab\": \"solo2003\", \"mount\": { \"X\": \"../app\" }, \"steps\": [\n\
               { \"as\": \"system\", \"run\": \"X:/setup.bat\" },\n\
               { \"run\": \"X:/smoke.exe\" } ] }\n",
        );
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "WS2003 ready");
        // the build (when this scenario made it) waited for the guest's own ready event
        c.ok(
            build.contains("is built already") || build.contains("WS2003 ready: WTL LAB_CLIENT_READY"),
            "the build saw WS2003's LAB_CLIENT_READY",
        );
        c.has(o, "ALL STEPS OK");
        // the control disc carries the VBScript agent / lab / worker and their shared library,
        // and none of the PowerShell scripts
        let st = cx.state("solo2003");
        let iso = IsoReader::open(&st.join("WS2003.iso"), true).unwrap();
        for f in ["LAB/agent.vbs", "LAB/lab.vbs", "LAB/labsvc.vbs", "LAB/common.vbs", "LAB/lab.json"] {
            c.ok(iso.read(f).is_some(), format!("{} on the 2003 control disc", f));
        }
        for f in ["LAB/agent.ps1", "LAB/lab.ps1", "LAB/labsvc.ps1"] {
            c.ok(iso.read(f).is_none(), format!("{} must not be on the 2003 control disc", f));
        }
        // batch / VBScript files are staged with CRLF line ends
        let lab = String::from_utf8_lossy(iso.read("LAB/lab.vbs").unwrap()).into_owned();
        c.ok(
            lab.contains("InvokeLab") && lab.contains("\r\n") && !lab.replace("\r\n", "").contains('\n'),
            "2003 lab.vbs has CRLF line ends",
        );
        // booted from IDE like every imported VHD
        let argv = std::fs::read_to_string(&cx.fake_log).unwrap_or_default();
        let line = argv.lines().rfind(|l| l.contains("lab-solo2003-WS2003")).unwrap_or("").replace('\u{1f}', " ");
        c.ok(line.contains("id=disk0,if=ide") && !line.contains("ich9-ahci"), format!("WS2003 argv: {}", line));
        c.ok(!line.contains("usb"), format!("WS2003 gets no USB controller (it hangs at its second boot with one): {}", line));
        let i = run(cx, outs, &["exec", "--lab", "solo2003", "--run", "X:/setup.bat"], &[]);
        c.code(&outs[i].1, 125);
        c.has(&outs[i].1, "WS2003: wtl exec needs Windows Server 2012 R2 or newer");
        let i = run(cx, outs, &["reset", "--lab", "solo2003"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(cx.live_fakes().is_empty(), format!("still running: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "Server 2008 R2 is refused in an AD lab (standalone only for now)", &|cx, c, outs| {
        let i = run(cx, outs, &["status", "--lab", "ad2008"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "supported standalone only");
        let i = run(cx, outs, &["build", "--lab", "ad2008"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "supported standalone only");
        c.no_file(&cx.state("ad2008").join("0-state.json"));
        c.ok(cx.live_fakes().is_empty(), format!("running: {:?}", cx.live_fakes()));
    });

}
