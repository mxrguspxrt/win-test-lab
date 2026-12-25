// Scenarios included into main() of tests/fake_lab.rs; they run in file order.
//
// The command line's fixes: the 0.8.0 forms' replacement lines (run-file targets, options
// they dropped), the option combinations 0.8.0 refused, deleting an original whose lab file is
// gone, and lab names (`--lab` takes every name `wtl list` shows; hints name a lab the way it
// can be typed before it is built).
{
    /// Exactly one deprecation line, `wtl: deprecated, use: WANT`, and only on stderr.
    fn fc_dep(c: &mut Check, o: &Out, want: &str) {
        let lines: Vec<&str> = o.text.lines().filter(|l| l.contains("deprecated, use:")).collect();
        let line = format!("wtl: deprecated, use: {}", want);
        c.ok(lines.len() == 1 && lines[0] == line, format!("deprecation lines {:?} (want exactly {:?})", lines, line));
        c.ok(!o.stdout.contains("deprecated"), "the deprecation line is on stderr only");
    }
    fn fc_no_dep(c: &mut Check, o: &Out) {
        c.ok(!o.text.contains("deprecated, use:"), "no deprecation line expected");
    }
    fn fc_q(s: &str) -> String {
        wtl::qemu::shell_quote(s)
    }
    /// A single-machine workgroup lab file at P (machine WS1 on 2019), with `"name": NAME`.
    fn fc_lab_at(p: &Path, name: Option<&str>) {
        let n = name.map(|n| format!("\"name\": \"{}\", ", n)).unwrap_or_default();
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(
            p,
            format!(
                r#"{{ {}"machines": {{ "WS1": {{ "os": "2019", "logon": "tester" }} }}, "users": {{ "tester": {{ "password": "Test!2026" }} }} }}
"#,
                n
            ),
        )
        .unwrap();
    }
    /// A run file in cfg/ for LAB: mounts ../app as X:, runs X:/setup.bat as system.
    fn fc_run_file(cx: &Ctx, name: &str, lab: &str) -> String {
        cx.cfg(name, &format!("{{ \"lab\": \"{}\", \"mount\": {{ \"X\": \"../app\" }}, \"steps\": [ {{ \"as\": \"system\", \"run\": \"X:/setup.bat\" }} ] }}\n", lab))
    }
    /// The fake QEMUs that run for lab NAME or one of its `NAME-*` copies.
    fn fc_running(cx: &Ctx, name: &str) -> Vec<String> {
        cx.live_fakes().into_iter().filter(|f| f.contains(&format!("(lab-{}-", name))).collect()
    }

    scenario(&mut cx, "fix-cli: 0.8.0 forms on a run file name its lab; their lines keep every option", &|cx, c, outs| {
        fc_lab_at(&cx.root.join("labs/fcl.json"), None);
        let conf = fc_run_file(cx, "fcl-run.json", "fcl");
        let st = cx.state("fcl");
        let _ = std::fs::remove_dir_all(&st);

        // prepare CONFIG = build the lab the run file names: the line says --lab, not --config
        let i = run(cx, outs, &["prepare", &conf], &[]);
        c.code(&outs[i].1, 0);
        fc_dep(c, &outs[i].1, "wtl build --lab fcl");
        c.file(&st.join("0-state.json"));
        let i = run(cx, outs, &["prepare", &conf, "--updates", "--timeout-min", "45"], &[]);
        c.code(&outs[i].1, 0);
        fc_dep(c, &outs[i].1, "wtl build --lab fcl --updates --timeout 45m");
        // the printed line works
        let i = run(cx, outs, &["build", "--lab", "fcl", "--updates", "--timeout", "45m"], &[]);
        c.code(&outs[i].1, 0);

        // restore CONFIG = reset the lab it names
        let i = run(cx, outs, &["start", "--lab", "fcl"], &[]);
        c.code(&outs[i].1, 0);
        c.file(&st.join("WS1.qcow2"));
        let i = run(cx, outs, &["restore", &conf], &[]);
        c.code(&outs[i].1, 0);
        fc_dep(c, &outs[i].1, "wtl reset --lab fcl");
        c.no_file(&st.join("WS1.qcow2"));
        c.ok(fc_running(cx, "fcl").is_empty(), "restore powers the lab off");

        // rebuild CONFIG: 0.8.0 took a run file here too
        let i = run(cx, outs, &["rebuild", &conf], &[]);
        c.code(&outs[i].1, 0);
        fc_dep(c, &outs[i].1, "wtl rebuild --lab fcl");
        c.has(&outs[i].1, "now also builds");
        c.file(&st.join("0-state.json"));
        // rebuild LAB with its options: they are in the line, in the new units
        let i = run(cx, outs, &["rebuild", "fcl", "--updates", "--timeout-min", "90"], &[]);
        c.code(&outs[i].1, 0);
        fc_dep(c, &outs[i].1, "wtl rebuild --lab fcl --updates --timeout 90m");
        let i = run(cx, outs, &["rebuild", "fcl", "--timeout", "2h", "--delete-copies"], &[]);
        c.code(&outs[i].1, 0);
        fc_dep(c, &outs[i].1, "wtl rebuild --lab fcl --timeout 2h --delete-copies");
        // the old unit only in the old form
        let i = run(cx, outs, &["rebuild", "--lab", "fcl", "--timeout-min", "90"], &[]);
        c.code(&outs[i].1, 2);
        fc_no_dep(c, &outs[i].1);
        c.has(&outs[i].1, "--timeout-min is the 0.8.0 form: --timeout takes a time with its unit (90m)");
        let i = run(cx, outs, &["rebuild", "fcl", "--timeout", "2h", "--timeout-min", "90"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "give the time limit once");
        // --timeout-min 0 (0.8.0: timed out at once) has no new form: refused
        for cmd in ["run", "up", "prepare"] {
            let i = run(cx, outs, &[cmd, &conf, "--timeout-min", "0"], &[]);
            c.code(&outs[i].1, 2);
            fc_no_dep(c, &outs[i].1);
            c.has(&outs[i].1, "must be a positive integer");
        }
        let i = run(cx, outs, &["rebuild", "fcl", "--timeout-min", "0"], &[]);
        c.code(&outs[i].1, 2);
        fc_no_dep(c, &outs[i].1);

        // check-iso FILE --sha256 HASH: the line still checks the hash
        let iso = cx.tmp.join("cfg/fc-not-windows.iso");
        std::fs::write(&iso, vec![0u8; 4096]).unwrap();
        let isos = iso.to_string_lossy().into_owned();
        let i = run(cx, outs, &["check-iso", &isos, "--sha256", "abc"], &[]);
        fc_dep(c, &outs[i].1, &format!("wtl check-iso --file {} --sha256 abc", fc_q(&isos)));
        let j = run(cx, outs, &["check-iso", "--file", &isos, "--sha256", "abc"], &[]);
        fc_no_dep(c, &outs[j].1);
        c.ok(
            outs[i].1.code == outs[j].1.code && outs[i].1.stdout == outs[j].1.stdout,
            "check-iso FILE --sha256 does what check-iso --file FILE --sha256 does",
        );

        // build-image OS with the new options mixed in: they are in the line (the fake suite
        // has no ISO, so nothing is installed)
        let i = run(cx, outs, &["build-image", "2016", "--name", "fcimg", "--timeout", "1h", "--replace", "--delete-labs"], &[]);
        fc_dep(c, &outs[i].1, "wtl build-image --os 2016 --name fcimg --updates --timeout 1h --replace --delete-labs");
        c.no_file(&cx.root.join("images/fcimg.qcow2"));
        let i = run(cx, outs, &["build-image", "2016", "--name", "fcimg", "--timeout-h", "1.5"], &[]);
        fc_dep(c, &outs[i].1, "wtl build-image --os 2016 --name fcimg --updates --timeout 90m");

        let i = run(cx, outs, &["delete", "--lab", "fcl"], &[]);
        c.code(&outs[i].1, 0);
    });

    scenario(&mut cx, "fix-cli: 0.8.0 forms refuse the options 0.8.0 refused; run --new --rm --rename names the delete", &|cx, c, outs| {
        fc_lab_at(&cx.root.join("labs/fcr.json"), None);
        let conf = fc_run_file(cx, "fcr-run.json", "fcr");
        let st = cx.state("fcr");
        let _ = std::fs::remove_dir_all(&st);
        let i = run(cx, outs, &["build", "--lab", "fcr"], &[]);
        c.code(&outs[i].1, 0);
        // unsaved changes, which a wrongly accepted up/restore would discard
        let i = run(cx, outs, &["start", "--lab", "fcr"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["stop", "--lab", "fcr"], &[]);
        c.code(&outs[i].1, 0);
        let unsaved = st.join("WS1.qcow2");
        c.file(&unsaved);
        let before = std::fs::read(&unsaved).unwrap_or_default();

        let refused: &[(&[&str], &str)] = &[
            (&["up", "fcr", "--lab", "zzz"], "--lab works with wtl run (the other commands take the lab or environment itself)"),
            (&["up", "fcr", "--new", "--rm", "--name", "q1"], "--rm works with wtl run --new (wtl rm ENV deletes an environment)"),
            (&["restore", "fcr", "--new"], "--new works with wtl up and wtl run"),
            (&["restore", "fcr", "--lab", "fcr"], "--lab works with wtl run"),
            (&["prepare", "fcr", "--new"], "--new works with wtl up and wtl run"),
            (&["prepare", "fcr", "--lab", "fcr"], "--lab works with wtl run"),
            (&["down", "fcr", "--new"], "--new works with wtl up and wtl run"),
            (&["down", "fcr", "--lab", "fcr"], "--lab works with wtl run"),
        ];
        for (args, msg) in refused {
            let i = run(cx, outs, args, &[]);
            c.code(&outs[i].1, 2);
            fc_no_dep(c, &outs[i].1);
            c.has(&outs[i].1, msg);
        }
        c.ok(fc_running(cx, "fcr").is_empty(), format!("nothing was started: {:?}", fc_running(cx, "fcr")));
        c.ok(std::fs::read(&unsaved).unwrap_or_default() == before, "the unsaved changes are untouched");
        c.no_file(&cx.state("fcr-q1"));

        // run CONFIG --new --rm --rename: the copy is deleted afterwards, and the line says so
        let i = run(cx, outs, &["run", &conf, "--new", "--rm", "--name", "r1", "--rename", "WS1=FCRX"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        fc_dep(
            c,
            o,
            &format!(
                "wtl build --lab fcr && wtl copy-thin --lab fcr --name fcr-r1 --expires never --rename-machine WS1=FCRX && wtl test --config {} --lab fcr-r1 && wtl delete --lab fcr-r1",
                fc_q(&conf)
            ),
        );
        c.has(o, "fcr-r1's results are moved into fcr's runs/test, then fcr-r1 is deleted");
        c.has(o, "lab fcr-r1 deleted");
        c.no_file(&cx.state("fcr-r1"));
        let kept = std::fs::read_dir(st.join("runs/test"))
            .map(|rd| rd.flatten().filter(|e| e.file_name().to_string_lossy().ends_with("-fcr-r1")).count())
            .unwrap_or(0);
        c.ok(kept == 1, format!("the copy's results are in fcr's runs/test: {}", kept));

        let i = run(cx, outs, &["delete", "--lab", "fcr"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(fc_running(cx, "fcr").is_empty(), format!("left running: {:?}", fc_running(cx, "fcr")));
    });

    scenario(&mut cx, "fix-cli: delete --lab works on an original whose lab file is gone", &|cx, c, outs| {
        let lf = cx.root.join("labs/fco.json");
        fc_lab_at(&lf, None);
        let st = cx.state("fco");
        let _ = std::fs::remove_dir_all(&st);
        let _ = std::fs::remove_dir_all(cx.state("fco-c1"));
        let i = run(cx, outs, &["build", "--lab", "fco"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["copy-thin", "--lab", "fco", "--name", "fco-c1"], &[]);
        c.code(&outs[i].1, 0);
        let aside = cx.tmp.join("fco.json.aside");
        std::fs::rename(&lf, &aside).unwrap();

        // wtl list still shows it
        let i = run(cx, outs, &["list"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(outs[i].1.stdout.lines().any(|l| l.starts_with("fco ")), "list shows fco");
        // a copy reads from it: refused, nothing deleted
        let i = run(cx, outs, &["delete", "--lab", "fco"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "has thin copies that read from it: fco-c1");
        c.file(&st.join("WS1-0.qcow2"));
        c.file(&cx.state("fco-c1").join("env.json"));
        // --delete-copies: both go
        let i = run(cx, outs, &["delete", "--lab", "fco", "--delete-copies"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, &format!("lab fco: its lab file {} is gone", lf.display()));
        c.has(o, "lab fco deleted");
        c.no_file(&st);
        c.no_file(&cx.state("fco-c1"));
        let i = run(cx, outs, &["list"], &[]);
        c.ok(!outs[i].1.stdout.lines().any(|l| l.starts_with("fco")), "list no longer shows fco");

        // a lab file that is there but broken is not an orphan: its error, nothing deleted
        std::fs::rename(&aside, &lf).unwrap();
        let i = run(cx, outs, &["build", "--lab", "fco"], &[]);
        c.code(&outs[i].1, 0);
        std::fs::write(&lf, "{ not json").unwrap();
        let i = run(cx, outs, &["delete", "--lab", "fco"], &[]);
        c.code(&outs[i].1, 2);
        c.lacks(&outs[i].1, "lab fco deleted");
        c.file(&st.join("0-state.json"));
        fc_lab_at(&lf, None);
        let i = run(cx, outs, &["delete", "--lab", "fco"], &[]);
        c.code(&outs[i].1, 0);
        c.no_file(&st);
    });

    scenario(&mut cx, "fix-cli: every name wtl list shows works as test --lab; hints name an unbuilt lab by its path", &|cx, c, outs| {
        let dir = cx.tmp.join("fcout");
        let named = dir.join("outlab.json");
        let hashed = dir.join("fchash.json");
        fc_lab_at(&named, Some("fcouter"));
        fc_lab_at(&hashed, None);
        let _ = std::fs::remove_dir_all(cx.state("fcouter"));
        let conf = fc_run_file(cx, "fcout-run.json", &named.to_string_lossy());
        let by_name = fc_run_file(cx, "fcname-run.json", "fcouter");

        // not built: the hint is a command that works now (the name finds it only once built)
        let i = run(cx, outs, &["test", "--config", &conf], &[]);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, &format!("lab fcouter is not built: run wtl build --lab {}", named.display()));
        c.lacks(o, "wtl build --lab fcouter");
        let i = run(cx, outs, &["start", "--lab", &named.to_string_lossy()], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, &format!("run wtl build --lab {}", named.display()));
        // labs/NAME.json with another "name", not built: its file name finds it
        fc_lab_at(&cx.root.join("labs/fcfile.json"), Some("fcalias"));
        let _ = std::fs::remove_dir_all(cx.state("fcalias"));
        let in_labs = fc_run_file(cx, "fcfile-run.json", "fcfile");
        let i = run(cx, outs, &["test", "--config", &in_labs], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "lab fcalias is not built: run wtl build --lab fcfile");
        let _ = std::fs::remove_file(cx.root.join("labs/fcfile.json"));
        let i = run(cx, outs, &["build", "--lab", &named.to_string_lossy()], &[]);
        c.code(&outs[i].1, 0);

        // built: its state name works in test --lab and in a run file's "lab", as in status
        let i = run(cx, outs, &["status", "--lab", "fcouter"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["test", "--config", &conf, "--lab", "fcouter"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "ALL STEPS OK");
        let i = run(cx, outs, &["test", "--config", &by_name, "--reset"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "ALL STEPS OK");
        let i = run(cx, outs, &["stop", "--lab", "fcouter"], &[]);
        c.code(&outs[i].1, 0);

        // a hashed state name (a lab file elsewhere without "name") too
        let i = run(cx, outs, &["build", "--lab", &hashed.to_string_lossy()], &[]);
        c.code(&outs[i].1, 0);
        let hname = std::fs::read_dir(cx.root.join("labs/state"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .find(|n| n.starts_with("fchash-"))
            .unwrap_or_default();
        c.ok(!hname.is_empty(), "fchash's state folder");
        let i = run(cx, outs, &["list"], &[]);
        c.ok(outs[i].1.stdout.lines().any(|l| !hname.is_empty() && l.starts_with(&format!("{} ", hname))), format!("list shows {}", hname));
        let i = run(cx, outs, &["test", "--config", &conf, "--lab", &hname], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "ALL STEPS OK");
        let i = run(cx, outs, &["stop", "--lab", &hname], &[]);
        c.code(&outs[i].1, 0);

        for l in ["fcouter", hname.as_str()] {
            let i = run(cx, outs, &["delete", "--lab", l], &[]);
            c.code(&outs[i].1, 0);
        }
        c.ok(fc_running(cx, "fcouter").is_empty() && fc_running(cx, "fchash").is_empty(), format!("left running: {:?}", cx.live_fakes()));
    });
}
