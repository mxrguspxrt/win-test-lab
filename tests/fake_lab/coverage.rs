// Scenarios included into main() of tests/fake_lab.rs; they run in file order.
//
// Coverage the review found missing (review-findings.md, tests#0..#9): which disk a throwaway
// test boots on, every row of the exec table as each identity, the original's saved-state lock
// a copy's start/test take, a mistyped option on the 0.8.0 exec, the --mount rules, exec
// --timeout and codes above 255, a crash between one machine's disk and UEFI variables swap,
// and 0.8.0 AD environments with their own LAN port. Each scenario has lab files of its own
// (labs/cv-*.json), so it runs alone or in any order.
{
    // ---------------------------------------------------------------- helpers

    /// Write labs/NAME.json: a one-machine workgroup lab (machine KEY on OS, logon tester, a
    /// second lab user admin2).
    fn cv_solo(cx: &Ctx, name: &str, key: &str, os: &str) {
        std::fs::write(
            cx.root.join(format!("labs/{}.json", name)),
            format!(
                r#"{{ "machines": {{ "{}": {{ "os": "{}", "logon": "tester" }} }},
  "users": {{ "tester": {{ "password": "Test!2026" }}, "admin2": {{ "password": "Second!2026", "groups": ["Administrators"] }} }} }}
"#,
                key, os
            ),
        )
        .unwrap();
    }

    /// Write labs/NAME.json: an AD lab, a BIOS 2019 DC + a UEFI win11 member CL; returns its LAN port.
    fn cv_ad(cx: &Ctx, name: &str, sub: u32) -> u16 {
        let port = free_port();
        std::fs::write(
            cx.root.join(format!("labs/{}.json", name)),
            format!(
                r#"{{ "domain": "lab.local", "netbios": "LAB", "network": {{ "subnet": "10.77.{}", "lan_port": {} }},
  "machines": {{ "DC": {{ "os": "2019", "role": "dc" }}, "CL": {{ "os": "win11", "logon": "tester" }} }},
  "users": {{ "tester": {{ "password": "Test!2026" }} }} }}
"#,
                sub, port
            ),
        )
        .unwrap();
        port
    }

    /// A folder tmp/NAME with these files.
    fn cv_dir(cx: &Ctx, name: &str, files: &[(&str, &str)]) -> PathBuf {
        let d = cx.tmp.join(name);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for (f, t) in files {
            std::fs::write(d.join(f), t).unwrap();
        }
        d
    }

    fn cv_json(p: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(p).unwrap_or_default()).unwrap_or(Value::Null)
    }

    fn cv_text(p: &Path) -> String {
        std::fs::read_to_string(p).unwrap_or_default()
    }

    /// The fake QEMUs of lab LAB (`lab-LAB-<vm>`) that run.
    fn cv_vms(cx: &Ctx, lab: &str) -> Vec<String> {
        cx.live_fakes().into_iter().filter(|f| f.contains(&format!("(lab-{}-", lab))).collect()
    }

    /// The fake argv log from byte FROM on: (program, argv) per line.
    fn cv_log(cx: &Ctx, from: usize) -> Vec<(String, Vec<String>)> {
        let log = std::fs::read_to_string(&cx.fake_log).unwrap_or_default();
        log.get(from..)
            .unwrap_or("")
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .map(|(p, a)| (p.to_string(), a.split('\u{1f}').map(str::to_string).collect()))
            .collect()
    }

    fn cv_log_len(cx: &Ctx) -> usize {
        std::fs::read(&cx.fake_log).map(|b| b.len()).unwrap_or(0)
    }

    /// The `qemu-img create -b BACKING FILE` calls in LOG whose FILE contains NEEDLE: (backing, file).
    fn cv_creates(log: &[(String, Vec<String>)], needle: &str) -> Vec<(String, String)> {
        log.iter()
            .filter(|(p, a)| p == "qemu-img" && a.first().map(String::as_str) == Some("create"))
            .filter_map(|(_, a)| {
                let b = a.iter().position(|x| x == "-b").and_then(|i| a.get(i + 1))?.clone();
                // the file: the first argument that is not an option or an option's value
                let mut i = 1;
                let mut file = None;
                while i < a.len() {
                    match a[i].as_str() {
                        "-q" | "-u" => i += 1,
                        "-f" | "-F" | "-o" | "-b" => i += 2,
                        x => {
                            file = Some(x.to_string());
                            break;
                        }
                    }
                }
                let file = file?;
                file.contains(needle).then_some((b, file))
            })
            .collect()
    }

    /// The newest `runs/exec/<time>-<id>/` of a lab, and its result.json.
    fn cv_last_exec(st: &Path) -> (PathBuf, Value) {
        let mut v: Vec<PathBuf> =
            std::fs::read_dir(st.join("runs/exec")).map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default();
        v.sort_by_key(|p| std::fs::metadata(p.join("result.json")).and_then(|m| m.modified()).ok());
        let d = v.pop().unwrap_or_default();
        let j = cv_json(&d.join("result.json"));
        (d, j)
    }

    /// The `disk: k1 k2 ...` line a FAKE_SHOW_DISK program printed (in TEXT): the keys.
    fn cv_disk_keys(text: &str) -> Option<Vec<String>> {
        text.lines().find_map(|l| l.trim_end().strip_prefix("disk: ")).map(|k| k.split_whitespace().map(str::to_string).collect())
    }

    fn cv_wait(secs: u64, f: &dyn Fn() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        f()
    }

    // ---------------------------------------------------------------- tests#0

    scenario(&mut cx, "cov: test --throwaway boots on the saved disk, never on the unsaved changes (running, and off)", &|cx, c, outs| {
        cv_solo(cx, "cv-tw", "WS", "2019");
        let st = cx.state("cv-tw");
        let app = cv_dir(cx, "cv-tw-app", &[("show.bat", "@echo off\r\nFAKE_SHOW_DISK\r\n")]);
        let conf = cx.cfg(
            "cv-tw.json",
            &format!(
                "{{ \"lab\": \"cv-tw\", \"mount\": {{ \"X\": {} }}, \"steps\": [ {{ \"as\": \"system\", \"run\": \"X:/show.bat\" }} ] }}\n",
                json!(app.to_string_lossy())
            ),
        );
        let i = run(cx, outs, &["build", "--lab", "cv-tw"], &[]);
        c.code(&outs[i].1, 0);
        let saved = std::fs::read(st.join("WS-0.qcow2")).unwrap_or_default();
        let saved_keys: Vec<String> = disk_content(&st.join("WS-0.qcow2")).keys().cloned().collect();
        let i = run(cx, outs, &["start", "--lab", "cv-tw"], &[]);
        c.code(&outs[i].1, 0);
        // an unsaved change: the exec's mark on WS.qcow2
        let i = run(cx, outs, &["exec", "--lab", "cv-tw", "--run", "hostname"], &[]);
        c.code(&outs[i].1, 0);
        let unsaved: Vec<String> = disk_content(&st.join("WS.qcow2")).keys().filter(|k| k.starts_with("exec.")).cloned().collect();
        c.ok(unsaved.len() == 1, format!("one unsaved exec mark: {:?}", unsaved));

        // what one throwaway test must show: its disk is a new overlay on WS-0.qcow2 (never on
        // WS.qcow2), and the guest sees the saved state and its own boot, nothing unsaved
        let check = |c: &mut Check, o: &Out, from: usize, what: &str| {
            c.code(o, 0);
            c.has(o, "lab cv-tw: its unsaved changes are not used (nor touched): the test runs on its saved state");
            c.has(o, "ALL STEPS OK");
            let creates = cv_creates(&cv_log(cx, from), "/+wtl/tmp/throwaway-cv-tw-");
            let want = st.join("WS-0.qcow2").to_string_lossy().into_owned();
            c.ok(
                creates.len() == 1 && creates[0].0 == want,
                format!("{}: the throwaway's disk {:?} (want one, on {})", what, creates, want),
            );
            let res = std::fs::canonicalize(st.join("last")).unwrap_or_default();
            let out = cv_text(&res.join("WS/step1out.txt"));
            match cv_disk_keys(&out) {
                Some(keys) => {
                    c.ok(!keys.iter().any(|k| unsaved.contains(k)), format!("{}: the throwaway saw the unsaved changes: {:?}", what, keys));
                    c.ok(
                        saved_keys.iter().all(|k| keys.contains(k)),
                        format!("{}: it lacks the saved state {:?}: {:?}", what, saved_keys, keys),
                    );
                    let boots = keys.iter().filter(|k| k.starts_with("boot.")).count();
                    let saved_boots = saved_keys.iter().filter(|k| k.starts_with("boot.")).count();
                    c.ok(boots == saved_boots + 1, format!("{}: one boot on the saved state: {:?}", what, keys));
                }
                None => c.ok(false, format!("{}: no disk line in {}: {:?}", what, res.display(), out)),
            }
        };

        // 1. the lab runs
        let disk = std::fs::read(st.join("WS.qcow2")).unwrap_or_default();
        let from = cv_log_len(cx);
        let i = run(cx, outs, &["test", "--config", &conf, "--throwaway"], &[]);
        check(c, &outs[i].1, from, "running");
        c.ok(cv_vms(cx, "cv-tw").len() == 1, format!("the lab still runs: {:?}", cv_vms(cx, "cv-tw")));
        // 2. off, its unsaved changes kept by stop
        let i = run(cx, outs, &["stop", "--lab", "cv-tw"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "(its unsaved changes are kept)");
        let disk_off = std::fs::read(st.join("WS.qcow2")).unwrap_or_default();
        c.ok(disk_content(&st.join("WS.qcow2")).keys().any(|k| unsaved.contains(k)), "stop kept the unsaved exec mark");
        let from = cv_log_len(cx);
        let i = run(cx, outs, &["test", "--config", &conf, "--throwaway"], &[]);
        check(c, &outs[i].1, from, "off");
        c.content(&st.join("WS.qcow2"), &disk_off);
        c.content(&st.join("WS-0.qcow2"), &saved);
        c.ok(disk.len() <= disk_off.len(), "the unsaved changes only grew by the lab's own use");
        c.ok(cv_vms(cx, "cv-tw").is_empty(), format!("the throwaway left VMs: {:?}", cv_vms(cx, "cv-tw")));
        let i = run(cx, outs, &["status", "--lab", "cv-tw"], &[]);
        c.has(&outs[i].1, "; off, unsaved changes");
        let i = run(cx, outs, &["delete", "--lab", "cv-tw"], &[]);
        c.code(&outs[i].1, 0);
    });

    // ---------------------------------------------------------------- tests#1

    scenario(
        &mut cx,
        "cov: every row of the exec table as the signed-in user, system and another lab user (exec and steps)",
        &|cx, c, outs| {
            // the guest's lab.ps1 (on every control disc) starts each row of the table as cli-spec
            // says; this pins its launch lines, and its built-ins to the host's list
            let ps1 = cv_text(&cx.root.join("guest/lab.ps1"));
            let resolve = ps1.find("function Resolve-LabRun(").map(|i| &ps1[i..]).unwrap_or("");
            let resolve = &resolve[..resolve.find("\n}\n").unwrap_or(resolve.len())];
            for (row, line) in [
                (".ps1", r#"$r.file = Join-Path $sys 'WindowsPowerShell\v1.0\powershell.exe'"#),
                (".ps1", r#"$r.argLine = '-NoProfile -ExecutionPolicy Bypass -File "' + $path + '"' + $tail"#),
                (".bat/.cmd", r#"} elseif ($ext -eq '.bat' -or $ext -eq '.cmd') {"#),
                (".bat/.cmd", r#"$r.file = $cmd; $r.argLine = '/d /c ""' + $path + '"' + $tail + '"'"#),
                (".msi", r#"$r.file = Join-Path $sys 'msiexec.exe'; $r.argLine = '/i "' + $path + '" /qn /norestart' + $tail"#),
                ("built-in", r#"$r.file = $cmd; $r.argLine = '/d /c ' + $Run + $tail"#),
                ("built-in", "if ($LabBuiltins -contains $Run.ToLowerInvariant()) {"),
                (".exe", "$r.file = $path; $r.argLine = $ArgsLine"),
                ("PATH", "$path = Find-LabOnPath $Run $dirs"),
                ("PATH miss", "is not a cmd built-in, and not found on the PATH"),
            ] {
                c.ok(resolve.contains(line), format!("guest/lab.ps1 Resolve-LabRun: the {} row lacks {:?}", row, line));
            }
            let mut guest_bi = guest_builtins(Some(ps1.as_bytes()));
            guest_bi.sort();
            let mut host_bi: Vec<String> = wtl::labdef::CMD_BUILTINS.iter().map(|s| s.to_string()).collect();
            host_bi.sort();
            c.ok(
                !guest_bi.is_empty() && guest_bi == host_bi,
                format!("lab.ps1's $LabBuiltins {:?} != labdef CMD_BUILTINS {:?}", guest_bi, host_bi),
            );
            for b in [
                "assoc", "copy", "date", "del", "dir", "echo", "erase", "for", "ftype", "if", "md", "mkdir", "mklink", "move", "path",
                "rd", "ren", "rename", "rmdir", "set", "start", "time", "type", "ver", "vol",
            ] {
                c.ok(host_bi.iter().any(|x| x == b), format!("the cli-spec built-in {} is missing", b));
            }

            cv_solo(cx, "cv-ex", "WS", "2019");
            let st = cx.state("cv-ex");
            let xt = cv_dir(
                cx,
                "cv-ex-app",
                &[
                    ("a.exe", "MZ a\r\n"),
                    ("b.ps1", "Write-Host b\r\n"),
                    ("c.bat", "@echo c\r\n"),
                    ("d.cmd", "@echo d\r\n"),
                    ("e.msi", "msi\r\n"),
                ],
            );
            let i = run(cx, outs, &["build", "--lab", "cv-ex"], &[]);
            c.code(&outs[i].1, 0);
            let mount = format!("X={}", xt.display());
            let i = run(cx, outs, &["start", "--lab", "cv-ex", "--mount", &mount], &[]);
            c.code(&outs[i].1, 0);
            // (run, args, what the guest gets as path, what it runs, exit)
            let rows: [(&str, &str, &str, &str, i32); 10] = [
                ("X:/a.exe", "/q 1", "X:\\a.exe", "MZ a", 0),
                ("X:/b.ps1", "-Name \"x y\"", "X:\\b.ps1", "Write-Host b", 0),
                ("X:/c.bat", "one two", "X:\\c.bat", "@echo c", 0),
                ("X:/d.cmd", "", "X:\\d.cmd", "@echo d", 0),
                ("X:/e.msi", "PROP=1", "X:\\e.msi", "msi", 0),
                ("dir", "/b", "dir", "(a cmd built-in)", 0),
                ("ECHO", "hi", "ECHO", "(a cmd built-in)", 0),
                ("hostname", "", "hostname", "(a command on PATH)", 0),
                ("whoami.exe", "/all", "whoami.exe", "(a command on PATH)", 0),
                ("nosuchprog", "x", "nosuchprog", "", 127),
            ];
            // (--as, the request's as_, its user, its password, who result.json names)
            let ids: [(Option<&str>, &str, &str, &str, &str); 4] = [
                (None, "logon", "", "", "logon"),
                (Some("system"), "system", "", "", "system"),
                (Some("admin2"), "user", "admin2", "Second!2026", "admin2"),
                // the machine's own logon user is the signed-in session
                (Some("TESTER"), "logon", "", "", "logon"),
            ];
            for (as_, want_as, want_user, want_pw, who) in ids {
                for (prog, args, gpath, body, code) in rows {
                    let mut a = vec!["exec", "--lab", "cv-ex", "--run", prog];
                    if !args.is_empty() {
                        a.extend(["--args", args]);
                    }
                    if let Some(x) = as_ {
                        a.extend(["--as", x]);
                    }
                    let what = format!("exec --as {:?} --run {} --args {:?}", as_, prog, args);
                    let i = run(cx, outs, &a, &[]);
                    let o = &outs[i].1;
                    c.ok(o.code == code, format!("{}: exit {} (want {})", what, o.code, code));
                    let (dir, rj) = cv_last_exec(&st);
                    c.ok(
                        rj["as"] == json!(who) && rj["program"] == json!(gpath) && rj["args"] == json!(args),
                        format!("{}: result.json {}", what, rj),
                    );
                    // the request on the exec disc: who, and the program and its arguments unchanged
                    let id = s(&rj, "id").to_string();
                    let req: Value = IsoReader::open(&st.join(format!("WS.exec-{}.iso", id)), true)
                        .ok()
                        .and_then(|iso| iso.read("WTLEXEC.JSON").and_then(|b| serde_json::from_slice(b).ok()))
                        .unwrap_or(Value::Null);
                    c.ok(
                        req["as_"] == json!(want_as)
                            && req["user"] == json!(want_user)
                            && req["password"] == json!(want_pw)
                            && req["path"] == json!(gpath)
                            && req["args"] == json!(args),
                        format!("{}: the exec request {}", what, req),
                    );
                    if code == 0 {
                        c.ok(rj["status"] == json!("ok") && rj["exit_code"] == json!(0), format!("{}: result.json {}", what, rj));
                        c.has(o, &format!("ran {} [{}] as {} on WS", gpath, args, want_as));
                        c.ok(cv_text(&dir.join("stdout.txt")).contains(body), format!("{}: stdout.txt lacks {:?}", what, body));
                    } else {
                        // not on the PATH: lab.ps1's launch error, exit 127, kept as launchfail
                        c.has(o, "could not start it: 'nosuchprog' is not a cmd built-in, and not found on the PATH");
                        c.ok(rj["status"] == json!("launchfail") && rj["wtl_exit"] == json!(127), format!("{}: result.json {}", what, rj));
                    }
                }
            }

            // the same rows as steps: the control disc carries each one as written, with its identity
            // (a run file names a user as the lab file does: the logon user as "tester")
            let ids: Vec<(Option<&str>, &str, &str, &str, &str)> =
                ids.iter().map(|&(a, b, c, d, e)| (if a == Some("TESTER") { Some("tester") } else { a }, b, c, d, e)).collect();
            let mut steps = Vec::new();
            for &(as_, _, _, _, _) in &ids {
                for (prog, args, _, _, code) in rows {
                    if code != 0 {
                        continue;
                    }
                    let mut st = json!({ "run": prog });
                    if !args.is_empty() {
                        st["args"] = json!(args);
                    }
                    if let Some(x) = as_ {
                        st["as"] = json!(x);
                    }
                    steps.push(st);
                }
            }
            let conf =
                cx.cfg("cv-ex-steps.json", &json!({ "lab": "cv-ex", "mount": { "X": xt.to_string_lossy() }, "steps": steps }).to_string());
            let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &[]);
            let o = &outs[i].1;
            c.code(o, 0);
            c.has(o, "ALL STEPS OK");
            let disc: Value = IsoReader::open(&st.join("WS.iso"), true)
                .ok()
                .and_then(|iso| iso.read("LAB/lab.json").and_then(|b| serde_json::from_slice(b).ok()))
                .unwrap_or(Value::Null);
            let got = disc["run"]["steps"].as_array().cloned().unwrap_or_default();
            c.ok(got.len() == steps.len(), format!("{} steps on the control disc (want {})", got.len(), steps.len()));
            let mut n = 0;
            for &(as_, want_as, want_user, want_pw, _) in &ids {
                for (prog, args, gpath, _, code) in rows {
                    if code != 0 {
                        continue;
                    }
                    let g = got.get(n).cloned().unwrap_or(Value::Null);
                    n += 1;
                    let gas = if s(&g, "as_").is_empty() { s(&g, "as") } else { s(&g, "as_") };
                    c.ok(
                        gas == want_as
                            && s(&g, "user") == want_user
                            && s(&g, "password") == want_pw
                            && s(&g, "path") == gpath
                            && s(&g, "args") == args,
                        format!("step {} (--as {:?} {} {:?}) on the control disc: {}", n, as_, prog, args, g),
                    );
                    c.has(o, &format!("[WS {}] {}", want_as, gpath));
                }
            }
            // a step whose program is not on the PATH: launchfail, the step fails
            let miss =
                cx.cfg("cv-ex-miss.json", "{ \"lab\": \"cv-ex\", \"steps\": [ { \"as\": \"system\", \"run\": \"nosuchprog\" } ] }\n");
            let i = run(cx, outs, &["test", "--config", &miss, "--reset"], &[]);
            let o = &outs[i].1;
            c.code(o, 1);
            c.has(o, "[WS system] nosuchprog -> exit launchfail (want 0)");
            c.has(o, "A STEP FAILED");

            // tests#3: the 0.8.0 positional exec with a mistyped option is an error, not the program
            let execs = |st: &Path| disk_content(&st.join("WS.qcow2")).keys().filter(|k| k.starts_with("exec.")).count();
            let before = (execs(&st), cv_last_exec(&st).0);
            for a in [
                vec!["exec", "cv-ex", "--tiemout", "30", "ipconfig"],
                vec!["exec", "cv-ex", "--tiemout=30", "ipconfig"],
                vec!["exec", "cv-ex", "--as", "system", "--tiemout", "30", "ipconfig"],
                vec!["exec", "cv-ex/WS", "-x", "ipconfig"],
            ] {
                let i = run(cx, outs, &a, &[]);
                let o = &outs[i].1;
                c.ok(o.code == 125, format!("wtl {}: exit {} (want 125)", a.join(" "), o.code));
                let bad = a.iter().find(|x| x.starts_with("--tiemout") || **x == "-x").unwrap();
                let bad = bad.split('=').next().unwrap();
                c.has(o, &format!("unexpected argument '{}' found", bad));
                c.lacks(o, "deprecated, use:");
                c.lacks(o, "ran ");
            }
            c.ok((execs(&st), cv_last_exec(&st).0) == before, "a mistyped option reached the guest");
            c.ok(cv_vms(cx, "cv-ex").len() == 1, "the lab runs on");
            // and the right spelling still works, with its deprecation line
            let i = run(cx, outs, &["exec", "cv-ex", "--timeout", "30", "--", "ipconfig"], &[]);
            c.code(&outs[i].1, 0);
            c.has(&outs[i].1, "ran ipconfig [] as logon on WS");
            c.has(&outs[i].1, "wtl: deprecated, use: wtl exec --lab cv-ex --timeout 30s --run ipconfig");
            let i = run(cx, outs, &["stop", "--lab", "cv-ex"], &[]);
            c.code(&outs[i].1, 0);
            let i = run(cx, outs, &["delete", "--lab", "cv-ex"], &[]);
            c.code(&outs[i].1, 0);
            c.ok(cv_vms(cx, "cv-ex").is_empty(), format!("left running: {:?}", cv_vms(cx, "cv-ex")));
        },
    );

    // ---------------------------------------------------------------- tests#5

    scenario(
        &mut cx,
        "cov: exec --timeout stops the command (124, status timeout); codes above 255 are 1, the real one kept",
        &|cx, c, outs| {
            cv_solo(cx, "cv-to", "WS", "2019");
            let st = cx.state("cv-to");
            let app = cv_dir(
                cx,
                "cv-to-app",
                &[
                    ("hang.bat", "@echo started\r\nFAKE_HANG\r\n"),
                    ("reboot.bat", "@echo needs a restart\r\nFAKE_EXIT=3010\r\n"),
                    ("neg.bat", "FAKE_EXIT=-1073741515\r\n"),
                ],
            );
            let i = run(cx, outs, &["build", "--lab", "cv-to"], &[]);
            c.code(&outs[i].1, 0);
            let i = run(cx, outs, &["start", "--lab", "cv-to", "--mount", &format!("X={}", app.display())], &[]);
            c.code(&outs[i].1, 0);

            // a command that runs past --timeout: stopped, 124, its output kept
            let t0 = Instant::now();
            let i = run(cx, outs, &["exec", "--lab", "cv-to", "--run", "X:/hang.bat", "--timeout", "2s"], &[]);
            let o = &outs[i].1;
            c.code(o, 124);
            c.has(o, "[WS logon] X:\\hang.bat -> still running after 2 s: stopped");
            c.ok(t0.elapsed() < Duration::from_secs(60), format!("the timeout took {:?}", t0.elapsed()));
            let (dir, rj) = cv_last_exec(&st);
            c.ok(
                rj["status"] == json!("timeout")
                    && rj["exit"] == json!("timeout")
                    && rj["exit_code"].is_null()
                    && rj["wtl_exit"] == json!(124),
                format!("result.json {}", rj),
            );
            c.ok(rj["secs"].as_f64().is_some_and(|x| x >= 2.0), format!("result.json secs {}", rj["secs"]));
            c.ok(cv_text(&dir.join("stdout.txt")).contains("started"), format!("stdout.txt {:?}", cv_text(&dir.join("stdout.txt"))));
            // the request said how long: the guest stops it itself
            let req: Value = IsoReader::open(&st.join(format!("WS.exec-{}.iso", s(&rj, "id"))), true)
                .ok()
                .and_then(|iso| iso.read("WTLEXEC.JSON").and_then(|b| serde_json::from_slice(b).ok()))
                .unwrap_or(Value::Null);
            c.ok(req["timeout"] == json!(2), format!("the request's timeout {}", req["timeout"]));
            // the machine takes the next one
            let i = run(cx, outs, &["exec", "--lab", "cv-to", "--run", "hostname"], &[]);
            c.code(&outs[i].1, 0);

            // msiexec's 3010: not 0-255, so 1 here; printed and stored as it is
            let i = run(cx, outs, &["exec", "--lab", "cv-to", "--run", "X:/reboot.bat"], &[]);
            let o = &outs[i].1;
            c.code(o, 1);
            c.has(o, "[WS logon] X:\\reboot.bat -> exit 3010");
            let (_, rj) = cv_last_exec(&st);
            c.ok(
                rj["status"] == json!("failed")
                    && rj["exit"] == json!("3010")
                    && rj["exit_code"] == json!(3010)
                    && rj["wtl_exit"] == json!(1),
                format!("result.json {}", rj),
            );
            // a negative NTSTATUS: 1 (never 0), named, the real code kept
            let i = run(cx, outs, &["exec", "--lab", "cv-to", "--run", "X:/neg.bat"], &[]);
            let o = &outs[i].1;
            c.code(o, 1);
            c.has(o, "-> exit -1073741515");
            let (_, rj) = cv_last_exec(&st);
            c.ok(rj["exit_code"] == json!(-1073741515i64) && rj["wtl_exit"] == json!(1), format!("result.json {}", rj));

            // Ctrl-C: a cancel request; the guest stops the command (130, status cancelled)
            let mut child = cx.spawn_lab(&["exec", "--lab", "cv-to", "--run", "X:/hang.bat", "--timeout", "10m"], &[]);
            let started = cv_wait(30, &|| cv_text(&st.join("WS.serial.log")).matches("path=X:\\hang.bat").count() >= 2);
            c.ok(started, "the second hang.bat never started");
            let _ = Command::new("kill").args(["-INT", &child.id().to_string()]).status();
            let end = Instant::now() + Duration::from_secs(60);
            let code = loop {
                if let Some(stt) = child.try_wait().unwrap() {
                    break stt.code().unwrap_or(-1);
                }
                if Instant::now() > end {
                    let _ = child.kill();
                    break -999;
                }
                std::thread::sleep(Duration::from_millis(50));
            };
            let mut err = String::new();
            if let Some(mut e) = child.stderr.take() {
                let _ = e.read_to_string(&mut err);
            }
            c.ok(code == 130, format!("Ctrl-C: exit {} (want 130): {}", code, err));
            c.ok(err.contains("stopped (Ctrl-C)"), format!("Ctrl-C: {}", err));
            let (_, rj) = cv_last_exec(&st);
            c.ok(rj["status"] == json!("cancelled") && rj["wtl_exit"] == json!(130), format!("result.json {}", rj));
            let i = run(cx, outs, &["stop", "--lab", "cv-to"], &[]);
            c.code(&outs[i].1, 0);
            let i = run(cx, outs, &["delete", "--lab", "cv-to"], &[]);
            c.code(&outs[i].1, 0);
            c.ok(cv_vms(cx, "cv-to").is_empty(), format!("left running: {:?}", cv_vms(cx, "cv-to")));
        },
    );

    // ---------------------------------------------------------------- tests#4

    scenario(
        &mut cx,
        "cov: --mount rules: C and D, a letter twice, a missing folder, too many mounts fail before anything boots",
        &|cx, c, outs| {
            cv_solo(cx, "cv-mb", "WS", "2019");
            cv_solo(cx, "cv-mu", "PC", "win11");
            let dirs: Vec<String> =
                (0..6).map(|n| cv_dir(cx, &format!("cv-m{}", n), &[("f.txt", "x")]).to_string_lossy().into_owned()).collect();
            for l in ["cv-mb", "cv-mu"] {
                let i = run(cx, outs, &["build", "--lab", l], &[]);
                c.code(&outs[i].1, 0);
            }
            let m = |l: &str, n: usize| format!("{}={}", l, dirs[n]);
            let gone = cx.tmp.join("cv-no-such-folder");
            let cases: Vec<(&str, Vec<String>, String)> = vec![
                ("cv-mb", vec![m("C", 0)], format!("--mount C={}: C: is taken (C: the system, D: the lab disc)", dirs[0])),
                ("cv-mb", vec![m("d", 0)], format!("--mount d={}: D: is taken", dirs[0])),
                ("cv-mb", vec![m("X", 0), m("x", 1)], "--mount: drive X: is given twice".to_string()),
                ("cv-mb", vec![format!("X={}", gone.display())], format!("no folder {}", gone.display())),
                ("cv-mb", vec![format!("XY={}", dirs[0])], "the drive is one letter A-Z".to_string()),
                ("cv-mb", vec![dirs[0].clone()], "LETTER=FOLDER".to_string()),
                ("cv-mb", vec![m("X", 0), m("Y", 1), m("Z", 2)], "WS: 3 mounted folders, but".to_string()),
                ("cv-mu", vec![m("T", 0), m("U", 1), m("V", 2), m("W", 3), m("X", 4)], "PC: 5 mounted folders, but".to_string()),
            ];
            for (lab, ms, want) in &cases {
                let mut a = vec!["start".to_string(), "--lab".to_string(), lab.to_string()];
                for x in ms {
                    a.push("--mount".into());
                    a.push(x.clone());
                }
                let a: Vec<&str> = a.iter().map(String::as_str).collect();
                let from = cv_log_len(cx);
                let i = run(cx, outs, &a, &[]);
                let o = &outs[i].1;
                c.ok(o.code == 2, format!("{}: exit {} (want 2)", a.join(" "), o.code));
                c.has(o, want);
                c.ok(!cv_log(cx, from).iter().any(|(p, _)| p == "qemu"), format!("{}: a QEMU started", a.join(" ")));
                c.ok(cv_vms(cx, lab).is_empty(), format!("{}: running {:?}", a.join(" "), cv_vms(cx, lab)));
                c.no_file(&cx.state(lab).join(format!("{}.qcow2", if *lab == "cv-mb" { "WS" } else { "PC" })));
            }
            let i = run(cx, outs, &["start", "--lab", "cv-mb", "--mount", &m("X", 0), "--mount", &m("Y", 1), "--mount", &m("Z", 2)], &[]);
            c.has(&outs[i].1, "has room for 2");
            c.has(&outs[i].1, "BIOS");
            let i = run(
                cx,
                outs,
                &[
                    "start",
                    "--lab",
                    "cv-mu",
                    "--mount",
                    &m("T", 0),
                    "--mount",
                    &m("U", 1),
                    "--mount",
                    &m("V", 2),
                    "--mount",
                    &m("W", 3),
                    "--mount",
                    &m("X", 4),
                ],
                &[],
            );
            c.has(&outs[i].1, "has room for 4");
            c.has(&outs[i].1, "UEFI");
            // the most each one takes: 2 on BIOS, 4 on UEFI
            let i = run(cx, outs, &["start", "--lab", "cv-mb", "--mount", &m("X", 0), "--mount", &m("Y", 1)], &[]);
            c.code(&outs[i].1, 0);
            let i = run(
                cx,
                outs,
                &["start", "--lab", "cv-mu", "--mount", &m("T", 0), "--mount", &m("U", 1), "--mount", &m("V", 2), "--mount", &m("W", 3)],
                &[],
            );
            c.code(&outs[i].1, 0);
            // running with other mounts (or --show): refused, the running machine untouched
            let pid = cv_text(&cx.state("cv-mb").join("WS.pid"));
            for extra in [vec!["--mount", &m("X", 0) as &str], vec!["--mount", &m("X", 0), "--mount", &m("Y", 2)], vec!["--show"]] {
                let mut a = vec!["start", "--lab", "cv-mb"];
                a.extend(extra.iter());
                let i = run(cx, outs, &a, &[]);
                let o = &outs[i].1;
                c.ok(o.code == 2, format!("{}: exit {} (want 2)", a.join(" "), o.code));
                c.has(o, "WS runs already, with other mounts or display: wtl stop --lab cv-mb, then start it with these (the mounts are not remembered)");
            }
            c.content(&cx.state("cv-mb").join("WS.pid"), pid.as_bytes());
            // the same mounts again, or none: it runs already
            let i = run(cx, outs, &["start", "--lab", "cv-mb", "--mount", &m("X", 0), "--mount", &m("Y", 1)], &[]);
            c.code(&outs[i].1, 0);
            c.has(&outs[i].1, "lab cv-mb is running already");
            let i = run(cx, outs, &["start", "--lab", "cv-mb"], &[]);
            c.code(&outs[i].1, 0);
            c.has(&outs[i].1, "lab cv-mb is running already");
            for l in ["cv-mb", "cv-mu"] {
                let i = run(cx, outs, &["stop", "--lab", l], &[]);
                c.code(&outs[i].1, 0);
                let i = run(cx, outs, &["delete", "--lab", l], &[]);
                c.code(&outs[i].1, 0);
                c.ok(cv_vms(cx, l).is_empty(), format!("left running: {:?}", cv_vms(cx, l)));
            }
        },
    );

    // ---------------------------------------------------------------- tests#2

    scenario(
        &mut cx,
        "cov: locks: a copy's start, test and test --throwaway share its original's saved state, and finish its save",
        &|cx, c, outs| {
            cv_solo(cx, "cv-lk", "WS", "2019");
            let (st, cst) = (cx.state("cv-lk"), cx.state("cv-lk-c"));
            let sd = cx.root.join("labs/state");
            let conf = cx.cfg("cv-lk.json", "{ \"lab\": \"cv-lk\", \"steps\": [ { \"as\": \"system\", \"run\": \"hostname\" } ] }\n");
            let i = run(cx, outs, &["build", "--lab", "cv-lk"], &[]);
            c.code(&outs[i].1, 0);
            let i = run(cx, outs, &["copy-thin", "--lab", "cv-lk", "--name", "cv-lk-c"], &[]);
            c.code(&outs[i].1, 0);
            // another wtl writes the original's saved state (as a save does): every command of the
            // copy that reads it is refused at once, naming it, and boots nothing
            {
                let held = wtl::lock::try_lock(&sd, "cv-lk", wtl::lock::Part::Saved, wtl::lock::Mode::Exclusive, "save");
                c.ok(held.is_ok(), format!("the test could not take the lock: {:?}", held.as_ref().err()));
                let holder = wtl::lock::holder_text("save");
                let t0 = Instant::now();
                for a in [
                    vec!["start", "--lab", "cv-lk-c"],
                    vec!["test", "--config", &conf, "--lab", "cv-lk-c"],
                    vec!["test", "--config", &conf, "--lab", "cv-lk-c", "--reset"],
                    vec!["test", "--config", &conf, "--lab", "cv-lk-c", "--throwaway"],
                    // and the original's own throwaway test reads it too
                    vec!["test", "--config", &conf, "--throwaway"],
                ] {
                    let from = cv_log_len(cx);
                    let i = run(cx, outs, &a, &[]);
                    let o = &outs[i].1;
                    c.ok(o.code == 2, format!("{}: exit {} (want 2)", a.join(" "), o.code));
                    c.has(o, &format!("lab cv-lk is in use: {} is using its saved state now; try again when it is done", holder));
                    c.ok(!cv_log(cx, from).iter().any(|(p, _)| p == "qemu"), format!("{}: a QEMU started", a.join(" ")));
                }
                c.ok(t0.elapsed() < Duration::from_secs(20), format!("the refusals waited for the lock ({:?})", t0.elapsed()));
                c.ok(cv_vms(cx, "cv-lk-c").is_empty() && cv_vms(cx, "cv-lk").is_empty(), "nothing runs");
                c.no_file(&cst.join("WS.qcow2"));
                // a shared holder (another copy's start or test) does not keep them out, but a
                // writer of the original's saved state is refused meanwhile
                drop(held);
                let shared = wtl::lock::try_lock(&sd, "cv-lk", wtl::lock::Part::Saved, wtl::lock::Mode::Shared, "start");
                c.ok(shared.is_ok(), "the shared lock");
                let i = run(cx, outs, &["test", "--config", &conf, "--lab", "cv-lk-c", "--throwaway"], &[]);
                c.code(&outs[i].1, 0);
                c.has(&outs[i].1, "ALL STEPS OK");
                let i = run(cx, outs, &["start", "--lab", "cv-lk-c"], &[]);
                c.code(&outs[i].1, 0);
                let i = run(cx, outs, &["stop", "--lab", "cv-lk-c"], &[]);
                c.code(&outs[i].1, 0);
                let i = run(cx, outs, &["delete", "--lab", "cv-lk", "--delete-copies"], &[]);
                c.code(&outs[i].1, 2);
                c.has(&outs[i].1, "lab cv-lk is in use: another wtl is using its saved state now; try again when it is done");
                c.file(&cst.join("env.json"));
            }

            // the original's save that was interrupted (its journal written, nothing swapped): the
            // copy's start finishes it before it reads the saved state. (A save of an original with
            // copies is refused, so the journal is set aside while the copy is made.)
            let i = run(cx, outs, &["delete", "--lab", "cv-lk-c"], &[]);
            c.code(&outs[i].1, 0);
            let i = run(cx, outs, &["start", "--lab", "cv-lk"], &[]);
            c.code(&outs[i].1, 0);
            let i = run(cx, outs, &["exec", "--lab", "cv-lk", "--run", "hostname"], &[]);
            c.code(&outs[i].1, 0);
            let i = run(cx, outs, &["stop", "--lab", "cv-lk"], &[]);
            c.code(&outs[i].1, 0);
            let want = disk_content(&st.join("WS.qcow2"));
            let i = run(cx, outs, &["save", "--lab", "cv-lk"], &[("WTL_TEST_CRASH_AT", "save:journal")]);
            c.code(&outs[i].1, 99);
            let jp = sd.join("+wtl/journal/cv-lk.json");
            c.file(&jp);
            let staging: Vec<PathBuf> = std::fs::read_dir(sd.join("+wtl/tmp"))
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("save-cv-lk-")))
                .collect();
            c.ok(staging.len() == 1, format!("the save's staging folder: {:?}", staging));
            let aside = cx.tmp.join("cv-lk-aside");
            let _ = std::fs::remove_dir_all(&aside);
            std::fs::create_dir_all(&aside).unwrap();
            let _ = std::fs::rename(&jp, aside.join("journal.json"));
            if let Some(sg) = staging.first() {
                let _ = std::fs::rename(sg, aside.join("staging"));
            }
            let i = run(cx, outs, &["copy-thin", "--lab", "cv-lk", "--name", "cv-lk-c"], &[]);
            c.code(&outs[i].1, 0);
            let _ = std::fs::rename(aside.join("journal.json"), &jp);
            if let Some(sg) = staging.first() {
                let _ = std::fs::rename(aside.join("staging"), sg);
            }
            let i = run(cx, outs, &["start", "--lab", "cv-lk-c"], &[]);
            let o = &outs[i].1;
            c.code(o, 0);
            c.has(o, "lab cv-lk: finishing its save that was interrupted");
            c.no_file(&jp);
            c.ok(
                disk_content(&st.join("WS-0.qcow2")) == want,
                format!("cv-lk's saved disk after the copy's start {:?}", disk_content(&st.join("WS-0.qcow2"))),
            );
            c.no_file(&st.join("WS.qcow2"));
            c.ok(staging.iter().all(|p| !p.exists()), "the staging folder is gone");
            let i = run(cx, outs, &["delete", "--lab", "cv-lk", "--delete-copies"], &[]);
            c.code(&outs[i].1, 2);
            c.has(&outs[i].1, "--delete-copies: a copy is still running (cv-lk-c)");
            let i = run(cx, outs, &["stop", "--lab", "cv-lk-c"], &[]);
            c.code(&outs[i].1, 0);
            let i = run(cx, outs, &["delete", "--lab", "cv-lk", "--delete-copies"], &[]);
            c.code(&outs[i].1, 0);
            c.ok(cv_vms(cx, "cv-lk").is_empty(), format!("left running: {:?}", cv_vms(cx, "cv-lk")));
        },
    );

    // ---------------------------------------------------------------- tests#8

    scenario(&mut cx, "cov: crash between a machine's disk and UEFI variables swap: the next command finishes both", &|cx, c, outs| {
        cv_ad(cx, "cv-cr", 161);
        let st = cx.state("cv-cr");
        let i = run(cx, outs, &["build", "--lab", "cv-cr"], &[]);
        c.code(&outs[i].1, 0);
        // the save's journal lists DC first, then CL (the UEFI machine)
        for at in ["save:swapped-DC", "save:swapped-disk-CL", "save:swapped-CL"] {
            let i = run(cx, outs, &["start", "--lab", "cv-cr"], &[]);
            c.code(&outs[i].1, 0);
            let i = run(cx, outs, &["stop", "--lab", "cv-cr"], &[]);
            c.code(&outs[i].1, 0);
            let old_disk = std::fs::read(st.join("CL-0.qcow2")).unwrap_or_default();
            let old_vars = cv_text(&st.join("CL-0-OVMF_VARS.fd"));
            let want_cl = disk_content(&st.join("CL.qcow2"));
            let want_vars = cv_text(&st.join("CL-OVMF_VARS.fd"));
            c.ok(want_vars != old_vars, format!("{}: the current UEFI variables differ from the saved ones", at));
            let i = run(cx, outs, &["save", "--lab", "cv-cr"], &[("WTL_TEST_CRASH_AT", at)]);
            c.code(&outs[i].1, 99);
            c.has(&outs[i].1, &format!("wtl: test crash at {}", at));
            // what the crash left: never seen by a command, which finishes the save first
            let (disk_new, vars_new) =
                (std::fs::read(st.join("CL-0.qcow2")).unwrap_or_default() != old_disk, cv_text(&st.join("CL-0-OVMF_VARS.fd")) != old_vars);
            let want_half = match at {
                "save:swapped-DC" => (false, false),
                "save:swapped-disk-CL" => (true, false),
                _ => (true, true),
            };
            c.ok(
                (disk_new, vars_new) == want_half,
                format!("{}: CL's saved disk new {} / UEFI variables new {} (want {:?})", at, disk_new, vars_new, want_half),
            );
            let i = run(cx, outs, &["status", "--lab", "cv-cr"], &[]);
            c.code(&outs[i].1, 0);
            let i = run(cx, outs, &["stop", "--lab", "cv-cr"], &[]);
            let o = &outs[i].1;
            c.code(o, 0);
            c.has(o, "lab cv-cr: finishing its save that was interrupted");
            c.ok(disk_content(&st.join("CL-0.qcow2")) == want_cl, format!("{}: CL-0 {:?}", at, disk_content(&st.join("CL-0.qcow2"))));
            c.content(&st.join("CL-0-OVMF_VARS.fd"), want_vars.as_bytes());
            c.ok(
                !st.join("CL-OVMF_VARS.fd").exists() || cv_text(&st.join("CL-OVMF_VARS.fd")) == want_vars,
                format!("{}: current vars", at),
            );
            c.no_file(&cx.root.join("labs/state/+wtl/journal/cv-cr.json"));
            let i = run(cx, outs, &["save", "--lab", "cv-cr"], &[]);
            c.has(&outs[i].1, "nothing to save");
        }
        let i = run(cx, outs, &["delete", "--lab", "cv-cr"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(cv_vms(cx, "cv-cr").is_empty(), format!("left running: {:?}", cv_vms(cx, "cv-cr")));
    });

    // ---------------------------------------------------------------- tests#9

    scenario(
        &mut cx,
        "cov: 0.8.0 AD environments: their own LAN port and names, an environment of one, a failed and a pending rename",
        &|cx, c, outs| {
            let lab_port = cv_ad(cx, "cv-o8", 162);
            let sd = cx.root.join("labs/state");
            let lab_json = cx.root.join("labs/cv-o8.json");
            let names = ["cv-o8", "cv-o8-e1", "cv-o8-e1-b", "cv-o8-rf", "cv-o8-rp"];
            for n in names {
                let _ = std::fs::remove_dir_all(sd.join(n));
            }
            let base = |vm: &str| cx.root.join("images").join(if vm == "DC" { "2019-dc.qcow2" } else { "win11-client.qcow2" });
            let disk = |p: &Path, backing: &Path, content: &str| {
                std::fs::write(p, wtl::layers::fake_qcow2(Some(backing), content.as_bytes())).unwrap()
            };
            let zero = |name: &str, id: &str| {
                format!(
                    r#"{{"lab": "{}", "built_at": "2026-11-01 10:00", "machines": ["DC", "CL"], "guest": ["step-env"], "id": "{}"}}"#,
                    name, id
                )
            };
            // the lab, as 0.8.0 built it (the DC promoted: lab.phase=ready on its disk)
            let l = sd.join("cv-o8");
            std::fs::create_dir_all(l.join("frozen/a0a0a0a0")).unwrap();
            std::fs::write(l.join("0-state.json"), zero("cv-o8", "a0a0a0a0")).unwrap();
            for vm in ["DC", "CL"] {
                disk(&l.join(format!("{}-0.qcow2", vm)), &base(vm), &format!("built.{}=080\nlab.phase=ready\n", vm));
                std::fs::hard_link(l.join(format!("{}-0.qcow2", vm)), l.join(format!("frozen/a0a0a0a0/{}-0.qcow2", vm))).unwrap();
            }
            std::fs::write(l.join("CL-OVMF_VARS.fd"), "vars\nlab vars\n").unwrap();
            // an environment (wtl up cv-o8 --new --name e1 --rename CL=E1CL): its own LAN port, CL renamed
            let (e1_port, b_port) = (free_port(), free_port());
            let env = |dir: &Path, id: &str, zero_id: &str, frozen: &Path, parent: &str, port: u16, extra: Value| {
                let mut j = json!({ "lab": "cv-o8", "lab_file": lab_json, "id": id, "note": "", "created_at": "2026-11-02 09:00",
                                "zero_id": zero_id, "frozen": frozen, "lan_port": port, "parent": parent });
                for (k, v) in extra.as_object().cloned().unwrap_or_default() {
                    j[k] = v;
                }
                std::fs::create_dir_all(dir).unwrap();
                std::fs::write(dir.join("env.json"), j.to_string()).unwrap();
            };
            let e1 = sd.join("cv-o8-e1");
            let fl = l.join("frozen/a0a0a0a0");
            env(
                &e1,
                "e1e1e1e1",
                "a0a0a0a0",
                &fl,
                "cv-o8",
                e1_port,
                json!({ "hostnames": { "CL": "E1CL" }, "renamed": { "CL": "E1CL" }, "rename_state": "done" }),
            );
            std::fs::write(e1.join("0-state.json"), zero("cv-o8-e1", "e1e1e1e1")).unwrap();
            std::fs::create_dir_all(e1.join("frozen/e1e1e1e1")).unwrap();
            for vm in ["DC", "CL"] {
                disk(&e1.join(format!("{}-0.qcow2", vm)), &fl.join(format!("{}-0.qcow2", vm)), &format!("zero.e1.{}=080\n", vm));
                std::fs::hard_link(e1.join(format!("{}-0.qcow2", vm)), e1.join(format!("frozen/e1e1e1e1/{}-0.qcow2", vm))).unwrap();
            }
            std::fs::write(e1.join("CL-OVMF_VARS.fd"), "vars\ne1 vars\n").unwrap();
            // an environment of that environment, with its names, and a LAN port of its own
            let b = sd.join("cv-o8-e1-b");
            let fe = e1.join("frozen/e1e1e1e1");
            env(&b, "bbbbbbbb", "e1e1e1e1", &fe, "cv-o8-e1", b_port, json!({ "hostnames": { "CL": "E1CL" } }));
            std::fs::write(b.join("0-state.json"), zero("cv-o8-e1-b", "bbbbbbbb")).unwrap();
            for vm in ["DC", "CL"] {
                disk(&b.join(format!("{}-0.qcow2", vm)), &fe.join(format!("{}-0.qcow2", vm)), &format!("zero.b.{}=080\n", vm));
            }
            std::fs::write(b.join("CL-OVMF_VARS.fd"), "vars\ne1 vars\n").unwrap();
            // a failed and a pending rename: no 0-state.json (0.8.0 wrote it once the rename was done)
            for (n, state, id) in [("cv-o8-rf", "failed", "f0f0f0f0"), ("cv-o8-rp", "pending", "p0p0p0p0")] {
                let d = sd.join(n);
                env(
                    &d,
                    id,
                    "a0a0a0a0",
                    &fl,
                    "cv-o8",
                    free_port(),
                    json!({ "hostnames": { "CL": "NEWCL" }, "renamed": { "CL": "NEWCL" },
                "rename_state": state, "rename_from": { "CL": "CL" } }),
                );
                for vm in ["DC", "CL"] {
                    disk(&d.join(format!("{}-0.qcow2", vm)), &fl.join(format!("{}-0.qcow2", vm)), "");
                    disk(&d.join(format!("{}.qcow2", vm)), &d.join(format!("{}-0.qcow2", vm)), "half.renamed=080\n");
                }
                std::fs::write(d.join("CL-OVMF_VARS.fd"), "vars\n").unwrap();
            }
            let conf = cx.cfg(
            "cv-o8.json",
            "{ \"lab\": \"cv-o8\", \"steps\": [ { \"on\": \"CL\", \"as\": \"system\", \"run\": \"hostname\" }, { \"on\": \"DC\", \"as\": \"system\", \"run\": \"hostname\" } ] }\n",
        );
            // the LAN port each QEMU got
            let ports = |from: usize| -> Vec<(String, String)> {
                cv_log(cx, from)
                    .into_iter()
                    .filter(|(p, _)| p == "qemu")
                    .map(|(_, a)| {
                        let name = a.iter().position(|x| x == "-name").and_then(|p| a.get(p + 1)).cloned().unwrap_or_default();
                        let port = a
                            .iter()
                            .find(|x| x.contains("id=lan0") && !x.contains("netdev=lan0"))
                            .and_then(|x| {
                                x.split(',').find_map(|p| p.strip_prefix("addr.port=").or_else(|| p.strip_prefix("remote.port=")))
                            })
                            .unwrap_or("")
                            .to_string();
                        (name, port)
                    })
                    .collect()
            };

            let i = run(cx, outs, &["list"], &[]);
            c.code(&outs[i].1, 0);
            for n in names {
                c.ok(outs[i].1.stdout.lines().any(|r| r.split_whitespace().next() == Some(n)), format!("list lacks {}", n));
            }
            // the environment and the environment of it start side by side with the lab, each on
            // its own LAN port, with its own computer names, and test
            for (name, port) in [("cv-o8", lab_port), ("cv-o8-e1", e1_port), ("cv-o8-e1-b", b_port)] {
                let from = cv_log_len(cx);
                let i = run(cx, outs, &["start", "--lab", name], &[]);
                c.code(&outs[i].1, 0);
                let got = ports(from);
                c.ok(
                    got.len() == 2 && got.iter().all(|(_, p)| *p == port.to_string()),
                    format!("{}: the LAN ports of its QEMUs {:?} (want {})", name, got, port),
                );
                let iso = IsoReader::open(&cx.state(name).join("CL.iso"), true);
                let j: Value =
                    iso.ok().and_then(|iso| iso.read("LAB/lab.json").and_then(|b| serde_json::from_slice(b).ok())).unwrap_or(Value::Null);
                let want_host = if name == "cv-o8" { "CL" } else { "E1CL" };
                c.ok(
                    s(&j, "hostname") == want_host,
                    format!("{}: CL's computer name on its control disc {:?} (want {:?})", name, j["hostname"], want_host),
                );
            }
            c.ok(cv_vms(cx, "cv-o8").len() == 6, format!("three labs of two machines run: {:?}", cv_vms(cx, "cv-o8")));
            for name in ["cv-o8-e1", "cv-o8-e1-b"] {
                let i = run(cx, outs, &["stop", "--lab", name], &[]);
                c.code(&outs[i].1, 0);
                let from = cv_log_len(cx);
                let i = run(cx, outs, &["test", "--config", &conf, "--lab", name, "--reset"], &[]);
                let o = &outs[i].1;
                c.code(o, 0);
                c.has(o, "[CL system] hostname -> exit 0");
                c.has(o, "[DC system] hostname -> exit 0");
                c.has(o, "ALL STEPS OK");
                let p = if name == "cv-o8-e1" { e1_port } else { b_port };
                c.ok(ports(from).iter().all(|(_, x)| *x == p.to_string()), format!("{}: test on its own LAN port {:?}", name, ports(from)));
                let cnt = disk_content(&cx.state(name).join("CL.qcow2"));
                c.ok(
                    cnt.contains_key("built.CL") && cnt.contains_key("zero.e1.CL"),
                    format!("{}: CL boots on its 0.8.0 layers {:?}", name, cnt),
                );
                c.ok(cv_json(&cx.state(name).join("env.json"))["lan_port"] == json!(p), format!("{}: env.json keeps its port", name));
            }
            // the half-renamed ones: listed and reported, refused by start and test, deleted by delete
            for (name, state) in [("cv-o8-rf", "failed"), ("cv-o8-rp", "pending")] {
                let i = run(cx, outs, &["status", "--lab", name], &[]);
                c.code(&outs[i].1, 0);
                c.has(&outs[i].1, &format!("lab {} (a thin copy of cv-o8", name));
                c.has(&outs[i].1, &format!("renamed ({}): CL -> NEWCL", state));
                let from = cv_log_len(cx);
                let i = run(cx, outs, &["start", "--lab", name], &[]);
                let o = &outs[i].1;
                c.ok(o.code == 2, format!("start {} ({}): exit {} (want 2)", name, state, o.code));
                c.has(
                    o,
                    &format!("thin copy {} has no saved state (its rename did not finish): wtl delete --lab {} deletes it", name, name),
                );
                let i = run(cx, outs, &["test", "--config", &conf, "--lab", name], &[]);
                c.ok(outs[i].1.code == 2, format!("test {} ({}): exit {} (want 2)", name, state, outs[i].1.code));
                c.has(&outs[i].1, &format!("wtl delete --lab {} deletes it", name));
                c.ok(!cv_log(cx, from).iter().any(|(p, _)| p == "qemu"), format!("{}: a QEMU started", name));
                let i = run(cx, outs, &["delete", "--lab", name], &[]);
                c.code(&outs[i].1, 0);
                c.no_file(&sd.join(name));
            }
            // the lab's frozen links stay while its 0.8.0 copies read them
            c.file(&fl.join("CL-0.qcow2"));
            let i = run(cx, outs, &["stop", "--lab", "cv-o8"], &[]);
            c.code(&outs[i].1, 0);
            for name in ["cv-o8-e1-b", "cv-o8-e1"] {
                let i = run(cx, outs, &["stop", "--lab", name], &[]);
                c.code(&outs[i].1, 0);
            }
            let i = run(cx, outs, &["delete", "--lab", "cv-o8", "--delete-copies"], &[]);
            c.code(&outs[i].1, 0);
            for n in names {
                c.no_file(&sd.join(n));
            }
            c.ok(cv_vms(cx, "cv-o8").is_empty(), format!("left running: {:?}", cv_vms(cx, "cv-o8")));
        },
    );
}
