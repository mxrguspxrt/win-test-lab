// Scenarios included into main() of tests/fake_lab.rs; they run in file order.
//
// `wtl test` (in place, --reset, --throwaway), result cleanup, `wtl set`, the expiry of thin
// copies (warning, then deletion by the sweep after the grace), last_used, the JSON of
// `wtl list` / `wtl status`, and the evaluation warning. Everything runs on the one-machine
// workgroup lab `solo`; times move with WTL_TEST_NOW, counted from T0 = the next midnight UTC
// (so other groups' copies, made on the real clock with the default 30d, never expire here).
{
    /// A JSON file (Null when missing or bad).
    fn rx_json(p: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(p).unwrap_or_default()).unwrap_or(Value::Null)
    }

    /// T0 + DAYS days + HOURS hours, as wtl writes times (RFC 3339 UTC, whole seconds).
    fn rx_at(days: i64, hours: i64) -> String {
        let now = chrono::Utc::now().timestamp();
        let t0 = (now / 86400 + 1) * 86400;
        chrono::DateTime::from_timestamp(t0 + days * 86400 + hours * 3600, 0).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    }

    /// The `boot.N` lines a machine's disk has (its whole chain).
    fn rx_boots(p: &Path) -> usize {
        disk_content(p).keys().filter(|k| k.starts_with("boot.")).count()
    }

    /// The result folders under `<state>/runs/<kind>/`, sorted by name.
    fn rx_runs(st: &Path, kind: &str) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(st.join("runs").join(kind))
            .map(|rd| rd.flatten().filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        v.sort();
        v
    }

    /// The folder `<state>/last` points to (the newest test run).
    fn rx_last(st: &Path) -> PathBuf {
        std::fs::canonicalize(st.join("last")).unwrap_or_default()
    }

    /// One row of `wtl list --json` output.
    fn rx_row(o: &Out, name: &str) -> Value {
        let v: Value = serde_json::from_str(&o.stdout).unwrap_or(Value::Null);
        v.as_array().and_then(|a| a.iter().find(|r| r["name"] == json!(name)).cloned()).unwrap_or(Value::Null)
    }

    /// The line of O that contains NEEDLE ("" when none).
    fn rx_line(o: &Out, needle: &str) -> String {
        o.text.lines().find(|l| l.contains(needle)).unwrap_or("").to_string()
    }

    /// The fake QEMUs of the labs these scenarios use (solo, tri, the solo-rx* copies and the
    /// throwaways made from tri), so VMs other scenarios left behind do not count here (the
    /// suite's leak check still catches those).
    fn rx_live(cx: &Ctx) -> Vec<String> {
        cx.live_fakes().into_iter().filter(|l| l.contains("(lab-solo-WS1)") || l.contains("(lab-tri-") || l.contains("(lab-solo-rx")).collect()
    }

    /// Not warned: `expiry_warned_at` absent or null.
    fn rx_unwarned(e: &Value) -> bool {
        e.get("expiry_warned_at").is_none_or(Value::is_null)
    }

    const RX_OK: &str =
        "{ \"lab\": \"solo\", \"mount\": { \"X\": \"../app\" }, \"steps\": [ { \"as\": \"system\", \"run\": \"X:/setup.bat\" } ] }\n";
    const RX_FAIL: &str =
        "{ \"lab\": \"solo\", \"mount\": { \"X\": \"../app\" }, \"steps\": [ { \"as\": \"system\", \"run\": \"X:/fail.bat\" } ] }\n";
    const RX_HANG: &str =
        "{ \"lab\": \"solo\", \"mount\": { \"X\": \"../app\" }, \"steps\": [ { \"as\": \"system\", \"run\": \"X:/hang.bat\" } ] }\n";

    scenario(&mut cx, "test in place: refuses unsaved changes, --reset discards them, the lab stays on", &|cx, c, outs| {
        let st = cx.state("solo");
        let conf = cx.cfg("rx-ok.json", RX_OK);
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let saved = rx_boots(&st.join("WS1-0.qcow2"));
        let saved_bytes = std::fs::read(st.join("WS1-0.qcow2")).unwrap_or_default();

        // no unsaved changes: the test runs in the lab, from its saved state
        let i = run(cx, outs, &["test", "--config", &conf], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "booting 1 machines from the saved state");
        c.has(o, "ALL STEPS OK");
        c.has(o, "the lab stays on with the run's mounts: wtl exec --lab solo");
        let first = rx_last(&st);
        c.ok(first.parent() == Some(st.join("runs/test").as_path()), format!("last -> {}", first.display()));
        let rj = rx_json(&first.join("result.json"));
        c.ok(rj["status"] == json!("ok") && rj["lab"] == json!("solo"), format!("result.json {}", rj));
        // the run id is on the control disc (the guest never replays a run id it finished) and
        // in result.json; it is the result folder's name
        let run_id = first.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let disc: Value = IsoReader::open(&st.join("WS1.iso"), true)
            .ok()
            .and_then(|iso| iso.read("LAB/lab.json").and_then(|b| serde_json::from_slice(b).ok()))
            .unwrap_or(Value::Null);
        c.ok(!run_id.is_empty() && disc["run"]["id"] == json!(run_id), format!("control disc run {} (want id {})", disc["run"], run_id));
        c.ok(rj["run_id"] == json!(run_id), format!("result.json run_id {} (want {})", rj["run_id"], run_id));
        c.ok(rx_live(cx).len() == 1, format!("the lab stays on: {:?}", rx_live(cx)));
        c.ok(rx_boots(&st.join("WS1.qcow2")) == saved + 1, "the test booted once, on a new overlay of the saved state");
        c.content(&st.join("WS1-0.qcow2"), &saved_bytes);
        // the run's mount stays: exec can look closer
        let i = run(cx, outs, &["exec", "--lab", "solo", "--run", "X:/setup.bat"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "ran X:\\setup.bat");
        c.ok(disk_content(&st.join("WS1.qcow2")).keys().any(|k| k.starts_with("exec.")), "the exec left its mark on the unsaved changes");

        // a running lab always has unsaved changes: refused, nothing touched
        let before = std::fs::read(st.join("WS1.qcow2")).unwrap_or_default();
        let i = run(cx, outs, &["test", "--config", &conf], &[]);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, "lab solo has unsaved changes (it is running): wtl test --reset discards them first, --throwaway tests its saved state");
        c.has(o, "wtl save --lab solo keeps them");
        c.content(&st.join("WS1.qcow2"), &before);
        c.ok(rx_live(cx).len() == 1, format!("still running: {:?}", rx_live(cx)));
        c.ok(rx_last(&st) == first, "a refused test makes no result");
        let i = run(cx, outs, &["stop", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        // off, with unsaved changes: refused too
        let i = run(cx, outs, &["test", "--config", &conf], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "lab solo has unsaved changes: wtl test --reset");
        c.content(&st.join("WS1.qcow2"), &before);

        // --reset: the unsaved changes (the exec) are gone, the steps run on the saved state
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "lab solo: discarding its unsaved changes (--reset)");
        c.has(o, "ALL STEPS OK");
        c.ok(rx_boots(&st.join("WS1.qcow2")) == saved + 1, "--reset boots once on a fresh overlay");
        c.ok(!disk_content(&st.join("WS1.qcow2")).keys().any(|k| k.starts_with("exec.")), "--reset discarded the exec's change");
        c.content(&st.join("WS1-0.qcow2"), &saved_bytes);
        let second = rx_last(&st);
        c.ok(second != first && second.join("result.json").is_file(), format!("a new result: {}", second.display()));
        c.ok(rx_live(cx).len() == 1, format!("the lab stays on after --reset: {:?}", rx_live(cx)));
        // --reset while it runs: stopped first, then the same
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "discarding its unsaved changes (--reset)");
        c.ok(rx_live(cx).len() == 1, format!("one VM after a --reset on a running lab: {:?}", rx_live(cx)));
        // --reset and --throwaway together: a usage error
        let i = run(cx, outs, &["test", "--config", &conf, "--reset", "--throwaway"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "cannot be used with");
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(rx_live(cx).is_empty(), format!("left running: {:?}", rx_live(cx)));
    });

    scenario(&mut cx, "test --throwaway on a running lab: its own name, results in the lab's runs, the lab untouched", &|cx, c, outs| {
        let st = cx.state("solo");
        let conf = cx.cfg("rx-ok.json", RX_OK);
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["start", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        // an unsaved change in the running lab
        let i = run(cx, outs, &["exec", "--lab", "solo", "--run", "hostname"], &[]);
        c.code(&outs[i].1, 0);
        let disk = std::fs::read(st.join("WS1.qcow2")).unwrap_or_default();
        let saved = std::fs::read(st.join("WS1-0.qcow2")).unwrap_or_default();
        let pid = std::fs::read_to_string(st.join("WS1.pid")).unwrap_or_default();
        let runs_before = rx_runs(&st, "test");
        let log0 = std::fs::read_to_string(&cx.fake_log).unwrap_or_default().len();

        let i = run(cx, outs, &["test", "--config", &conf, "--throwaway"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "lab solo: its unsaved changes are not used (nor touched): the test runs on its saved state");
        c.has(o, "booting 1 machines in a throwaway copy of its saved state");
        c.has(o, "ALL STEPS OK");
        c.has(o, "the throwaway copy is deleted; lab solo is untouched");
        // its own QEMU name lab-solo-t<hex4>-WS1, its disks in +wtl/tmp/throwaway-solo-*
        let argv = std::fs::read_to_string(&cx.fake_log).unwrap_or_default();
        let new_argv = argv.get(log0..).unwrap_or("").to_string();
        let qline = new_argv.lines().find(|l| l.starts_with("qemu\t")).unwrap_or("").to_string();
        let args: Vec<&str> = qline.trim_start_matches("qemu\t").split('\u{1f}').collect();
        let qname = args.iter().position(|a| *a == "-name").and_then(|p| args.get(p + 1)).copied().unwrap_or("");
        let tag = qname.strip_prefix("lab-solo-t").and_then(|r| r.strip_suffix("-WS1")).unwrap_or("").to_string();
        c.ok(tag.len() == 4 && tag.bytes().all(|b| b.is_ascii_hexdigit()), format!("throwaway QEMU name {:?} (want lab-solo-t<hex4>-WS1)", qname));
        let disk0 = args.iter().find(|a| a.contains("id=disk0")).copied().unwrap_or("");
        c.ok(disk0.contains("/+wtl/tmp/throwaway-solo-"), format!("the throwaway's disk is in +wtl/tmp: {}", disk0));
        // results with the lab it copied
        let runs_after = rx_runs(&st, "test");
        let new: Vec<&String> = runs_after.iter().filter(|r| !runs_before.contains(r)).collect();
        c.ok(new.len() == 1, format!("one new result in solo/runs/test: {:?}", new));
        if let Some(n) = new.first() {
            let rj = rx_json(&st.join("runs/test").join(n).join("result.json"));
            c.ok(rj["status"] == json!("ok"), format!("result.json {}", rj));
            c.ok(rx_last(&st) == st.join("runs/test").join(n), format!("last -> {}", rx_last(&st).display()));
        }
        // the lab: same disks, same QEMU, still running; the throwaway is gone
        c.content(&st.join("WS1.qcow2"), &disk);
        c.content(&st.join("WS1-0.qcow2"), &saved);
        c.content(&st.join("WS1.pid"), pid.as_bytes());
        let live = rx_live(cx);
        c.ok(live.len() == 1 && live[0].contains("lab-solo-WS1"), format!("only the lab runs: {:?}", live));
        let tmp_left: Vec<String> = std::fs::read_dir(cx.root.join("labs/state/+wtl/tmp"))
            .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        c.ok(tmp_left.iter().all(|n| !n.starts_with("throwaway-")), format!("+wtl/tmp: {:?}", tmp_left));
        c.ok(!cx.state(&format!("solo-t{}", tag)).exists(), "no lab folder for the throwaway");
        c.ok(!cx.live_fakes().iter().any(|l| l.contains(&format!("(lab-solo-t{}-", tag))), "the throwaway's QEMU is gone");
        let i = run(cx, outs, &["list"], &[]);
        c.lacks(&outs[i].1, "solo-t");
        // a failing step in a throwaway: exit 1, status failed, still cleaned up
        let fail = cx.cfg("rx-fail.json", RX_FAIL);
        let i = run(cx, outs, &["test", "--config", &fail, "--throwaway"], &[]);
        c.code(&outs[i].1, 1);
        c.has(&outs[i].1, "A STEP FAILED");
        c.ok(rx_json(&rx_last(&st).join("result.json"))["status"] == json!("failed"), "the throwaway's failed result is the lab's last");
        c.content(&st.join("WS1.qcow2"), &disk);
        c.ok(rx_live(cx).len() == 1, format!("only the lab runs: {:?}", rx_live(cx)));
        let i = run(cx, outs, &["stop", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        // an off lab without unsaved changes: no line about them, and it stays without
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["test", "--config", &conf, "--throwaway"], &[]);
        c.code(&outs[i].1, 0);
        c.lacks(&outs[i].1, "unsaved changes are not used");
        c.no_file(&st.join("WS1.qcow2"));
        c.ok(rx_live(cx).is_empty(), format!("left running: {:?}", rx_live(cx)));
    });

    scenario(&mut cx, "test --throwaway on a running AD lab: its own LAN port, names and UEFI variables", &|cx, c, outs| {
        let st = cx.state("tri");
        let conf = cx.cfg(
            "rx-tri.json",
            "{ \"lab\": \"tri\", \"mount\": { \"X\": \"../app\" }, \"steps\": [ { \"on\": \"CL1\", \"as\": \"system\", \"run\": \"X:/setup.bat\" }, { \"on\": \"CL2\", \"as\": \"system\", \"run\": \"X:/setup.bat\" } ] }\n",
        );
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["reset", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        // the QEMU argv lines from the log, after byte offset FROM: (-name, the LAN port, the
        // writable UEFI variables file)
        let qemus = |from: usize| -> Vec<(String, String, String)> {
            let log = std::fs::read_to_string(&cx.fake_log).unwrap_or_default();
            log.get(from..)
                .unwrap_or("")
                .lines()
                .filter_map(|l| l.strip_prefix("qemu\t"))
                .map(|l| {
                    let a: Vec<&str> = l.split('\u{1f}').collect();
                    let name = a.iter().position(|x| *x == "-name").and_then(|p| a.get(p + 1)).unwrap_or(&"").to_string();
                    let lan = a
                        .iter()
                        .find(|x| x.contains("id=lan0") && !x.contains("netdev=lan0"))
                        .and_then(|x| x.split(',').find_map(|p| p.strip_prefix("addr.port=").or_else(|| p.strip_prefix("remote.port="))))
                        .unwrap_or("")
                        .to_string();
                    let vars = a
                        .iter()
                        .find(|x| x.contains("if=pflash") && !x.contains("readonly=on"))
                        .and_then(|x| x.split(',').find_map(|p| p.strip_prefix("file=")))
                        .unwrap_or("")
                        .to_string();
                    (name, lan, vars)
                })
                .collect()
        };
        let log0 = std::fs::read_to_string(&cx.fake_log).unwrap_or_default().len();
        let i = run(cx, outs, &["start", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        let lab_qemus = qemus(log0);
        let lab_port = lab_qemus.first().map(|q| q.1.clone()).unwrap_or_default();
        c.ok(lab_qemus.len() == 3 && !lab_port.is_empty(), format!("tri's QEMUs {:?}", lab_qemus));
        let vars_file = st.join("CL2-OVMF_VARS.fd");
        let vars = std::fs::read(&vars_file).unwrap_or_default();
        let saved_vars = std::fs::read(st.join("CL2-0-OVMF_VARS.fd")).unwrap_or_default();
        c.ok(!vars.is_empty() && !saved_vars.is_empty(), "CL2 has its current and saved UEFI variables");

        let log1 = std::fs::read_to_string(&cx.fake_log).unwrap_or_default().len();
        let i = run(cx, outs, &["test", "--config", &conf, "--throwaway"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "lab tri: its unsaved changes are not used (nor touched)");
        c.has(o, "ALL STEPS OK");
        let tq = qemus(log1);
        c.ok(tq.len() == 3, format!("the throwaway's QEMUs {:?}", tq));
        let tag = tq.first().and_then(|q| q.0.strip_prefix("lab-tri-t")).and_then(|r| r.split('-').next()).unwrap_or("").to_string();
        c.ok(tag.len() == 4, format!("throwaway tag {:?}", tq));
        for (name, lan, vfile) in &tq {
            c.ok(name.starts_with(&format!("lab-tri-t{}-", tag)), format!("one tag for all its machines: {}", name));
            c.ok(!lan.is_empty() && *lan != lab_port, format!("{}: LAN port {} (tri's is {})", name, lan, lab_port));
            if name.ends_with("-CL2") {
                c.ok(vfile.contains("/+wtl/tmp/throwaway-tri-"), format!("CL2's UEFI variables are the throwaway's own: {}", vfile));
            }
        }
        // tri: still running, its variables untouched
        c.content(&vars_file, &vars);
        c.content(&st.join("CL2-0-OVMF_VARS.fd"), &saved_vars);
        let live = rx_live(cx);
        c.ok(live.len() == 3 && live.iter().all(|l| !l.contains("lab-tri-t")), format!("only tri runs: {:?}", live));
        let rj = rx_json(&rx_last(&st).join("result.json"));
        c.ok(rj["status"] == json!("ok") && rx_last(&st).starts_with(st.join("runs/test")), format!("tri's last result {}", rj));
        let i = run(cx, outs, &["stop", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["reset", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(rx_live(cx).is_empty(), format!("left running: {:?}", rx_live(cx)));
    });

    scenario(&mut cx, "test results: the newest 20 and the newest failed one are kept; exec results apart", &|cx, c, outs| {
        let st = cx.state("solo");
        let conf = cx.cfg("rx-ok.json", RX_OK);
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        // 25 older runs; #2 and #4 failed
        let fake = |n: usize| format!("20200101-0000{:02}-abcd", n);
        let _ = std::fs::remove_dir_all(st.join("runs/test"));
        for n in 0..25 {
            let d = st.join("runs/test").join(fake(n));
            std::fs::create_dir_all(&d).unwrap();
            let status = if n == 2 || n == 4 { "failed" } else { "ok" };
            std::fs::write(d.join("result.json"), format!("{{ \"status\": \"{}\" }}\n", status)).unwrap();
        }
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(
            o,
            &format!("deleted 5 older test result(s) from {} (the newest 20 and the newest failed one are kept)", st.join("runs/test").display()),
        );
        let runs = rx_runs(&st, "test");
        c.ok(runs.len() == 21, format!("{} test results: {:?}", runs.len(), runs));
        for n in [0, 1, 2, 3, 5] {
            c.ok(!runs.contains(&fake(n)), format!("{} should be deleted", fake(n)));
        }
        for n in [4, 6, 24] {
            c.ok(runs.contains(&fake(n)), format!("{} should be kept", fake(n)));
        }
        c.ok(runs.last().is_some_and(|r| st.join("runs/test").join(r) == rx_last(&st)), "the new run is the newest");
        // a failed run is now the newest failed one: the old failed one goes too
        let fail = cx.cfg("rx-fail.json", RX_FAIL);
        let i = run(cx, outs, &["test", "--config", &fail, "--reset"], &[]);
        let o = &outs[i].1;
        c.code(o, 1);
        c.has(o, "A STEP FAILED");
        c.has(o, "deleted 2 older test result(s)");
        c.ok(rx_json(&rx_last(&st).join("result.json"))["status"] == json!("failed"), "result.json status failed");
        let runs = rx_runs(&st, "test");
        c.ok(
            runs.len() == 20 && !runs.contains(&fake(4)) && !runs.contains(&fake(6)) && runs.contains(&fake(7)),
            format!("{} test results: {:?}", runs.len(), runs),
        );
        // a test that runs out of time: status timeout
        let hang = cx.cfg("rx-hang.json", RX_HANG);
        let i = run(cx, outs, &["test", "--config", &hang, "--reset", "--timeout", "3s"], &[]);
        c.ok(outs[i].1.code != 0, format!("a timed-out test exits {}", outs[i].1.code));
        let rj = rx_json(&rx_last(&st).join("result.json"));
        c.ok(rj["status"] == json!("timeout"), format!("a timed-out test's result.json: {}", rj));
        c.ok(rx_runs(&st, "test").len() == 20, "still 20 test results");
        // a guest that reports a failure of its own (not a step's exit code): status error
        let labfail = cx.cfg(
            "rx-labfail.json",
            "{ \"lab\": \"solo\", \"mount\": { \"X\": \"../app\" }, \"steps\": [ { \"as\": \"system\", \"run\": \"X:/labfail.bat\" } ] }\n",
        );
        let i = run(cx, outs, &["test", "--config", &labfail, "--reset"], &[]);
        c.ok(outs[i].1.code != 0, format!("a guest failure exits {}", outs[i].1.code));
        let rj = rx_json(&rx_last(&st).join("result.json"));
        c.ok(rj["status"] == json!("error"), format!("a guest failure's result.json: {}", rj));

        // exec results: the newest 20, counted apart from the tests
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &[]);
        c.code(&outs[i].1, 0);
        let tests_before = rx_runs(&st, "test");
        let _ = std::fs::remove_dir_all(st.join("runs/exec"));
        for n in 0..22 {
            std::fs::create_dir_all(st.join("runs/exec").join(format!("20200101-0000{:02}-x{}", n, n))).unwrap();
        }
        let i = run(cx, outs, &["exec", "--lab", "solo", "--run", "X:/fail.bat"], &[]);
        let o = &outs[i].1;
        c.code(o, 3);
        c.has(o, "deleted 3 older exec result(s)");
        c.lacks(o, "the newest failed one");
        let ex = rx_runs(&st, "exec");
        c.ok(ex.len() == 20 && !ex.contains(&"20200101-000002-x2".to_string()) && ex.contains(&"20200101-000003-x3".to_string()), format!("{} exec results: {:?}", ex.len(), ex));
        if let Some(newest) = ex.last() {
            let d = st.join("runs/exec").join(newest);
            c.file(&d.join("stdout.txt"));
            c.file(&d.join("stderr.txt"));
            let rj = rx_json(&d.join("result.json"));
            c.ok(rj["exit_code"] == json!(3), format!("exec result.json has the code: {}", rj));
        }
        c.ok(rx_runs(&st, "test") == tests_before, "exec does not prune test results");
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(rx_live(cx).is_empty(), format!("left running: {:?}", rx_live(cx)));
    });

    scenario(&mut cx, "set: a note on any lab, --expires on copies only, clears the warning", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let t0 = rx_at(0, 0);
        let i = run(cx, outs, &["copy-thin", "--lab", "solo", "--name", "solo-rxs", "--note", "first"], &[("WTL_TEST_NOW", &t0)]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.ok(o.stdout == "solo-rxs\n", format!("copy-thin stdout {:?}", o.stdout));
        c.has(o, "lab solo-rxs expires after 30d without use (wtl set --lab solo-rxs --expires never keeps it)");
        let ej = rx_json(&cx.state("solo-rxs").join("env.json"));
        c.ok(
            ej["format"] == json!(2) && ej["expires"] == json!("30d") && ej["last_used"] == json!(t0) && ej["note"] == json!("first"),
            format!("env.json {}", ej),
        );
        c.ok(rx_unwarned(&ej), format!("not warned: {}", ej));
        // a warned copy: set clears the warning, counts as use
        let mut warned = ej.clone();
        warned["expiry_warned_at"] = json!(rx_at(0, 1));
        std::fs::write(cx.state("solo-rxs").join("env.json"), serde_json::to_string_pretty(&warned).unwrap()).unwrap();
        let t1 = rx_at(1, 0);
        let i = run(cx, outs, &["set", "--lab", "solo-rxs", "--note", "second", "--expires", "10d"], &[("WTL_TEST_NOW", &t1)]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab solo-rxs: note \"second\", expires 10d");
        let ej = rx_json(&cx.state("solo-rxs").join("env.json"));
        c.ok(ej["note"] == json!("second") && ej["expires"] == json!("10d") && ej["last_used"] == json!(t1), format!("env.json {}", ej));
        c.ok(rx_unwarned(&ej), format!("set clears the warning: {}", ej));
        let i = run(cx, outs, &["set", "--lab", "solo-rxs", "--expires", "never"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(rx_json(&cx.state("solo-rxs").join("env.json"))["expires"] == json!("never"), "expires never");
        // bad times: usage errors
        for bad in ["10", "0d", "3w", "soon"] {
            let i = run(cx, outs, &["set", "--lab", "solo-rxs", "--expires", bad], &[]);
            c.code(&outs[i].1, 2);
            c.has(&outs[i].1, "(or never)");
        }
        let i = run(cx, outs, &["set", "--lab", "solo-rxs"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "nothing to set: give --note or --expires");
        // an original: a note yes (in its 0-state.json), --expires no
        let i = run(cx, outs, &["set", "--lab", "solo", "--expires", "5d"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "--expires works on thin copies only; lab solo is an original");
        let i = run(cx, outs, &["set", "--lab", "solo", "--note", "the original"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(rx_json(&cx.state("solo").join("0-state.json"))["note"] == json!("the original"), "note in 0-state.json");
        let i = run(cx, outs, &["list", "--json"], &[]);
        c.ok(rx_row(&outs[i].1, "solo")["note"] == json!("the original"), "list shows the original's note");
        c.ok(rx_row(&outs[i].1, "solo-rxs")["note"] == json!("second"), "list shows the copy's note");
        let i = run(cx, outs, &["list"], &[]);
        let l = rx_line(&outs[i].1, "solo-rxs ");
        c.ok(l.contains("never") && l.contains("second"), format!("list line {:?}", l));
        let i = run(cx, outs, &["status", "--lab", "solo"], &[]);
        c.has(&outs[i].1, "  note: the original");
        // "" removes a note
        let i = run(cx, outs, &["set", "--lab", "solo", "--note", ""], &[]);
        c.code(&outs[i].1, 0);
        c.ok(rx_json(&cx.state("solo").join("0-state.json"))["note"].as_str().unwrap_or("").is_empty(), "note removed");
        // a note is one line
        let i = run(cx, outs, &["set", "--lab", "solo-rxs", "--note", "two\nlines"], &[]);
        c.ok(outs[i].1.code != 0, "a two-line note is refused");
        let i = run(cx, outs, &["delete", "--lab", "solo-rxs"], &[]);
        c.code(&outs[i].1, 0);
    });

    scenario(&mut cx, "expiry: an idle copy is warned, then deleted by the sweep 7 days later", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let t0 = rx_at(0, 0);
        for (n, exp) in [("solo-rxa", "1d"), ("solo-rxb", "1d"), ("solo-rxn", "never"), ("solo-rxl", "3d")] {
            let i = run(cx, outs, &["copy-thin", "--lab", "solo", "--name", n, "--expires", exp], &[("WTL_TEST_NOW", &t0)]);
            c.code(&outs[i].1, 0);
        }
        c.has(&outs[outs.len() - 2].1, "lab solo-rxn never expires");
        // rxb gets unsaved changes (it was started); rxa has none
        let i = run(cx, outs, &["start", "--lab", "solo-rxb"], &[("WTL_TEST_NOW", &t0)]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["stop", "--lab", "solo-rxb"], &[("WTL_TEST_NOW", &t0)]);
        c.code(&outs[i].1, 0);
        // the sweep runs on start, test and copy-thin; `start` of the running original is the
        // cheapest trigger
        let i = run(cx, outs, &["start", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);

        // T0+12h: nothing expired yet
        let i = run(cx, outs, &["start", "--lab", "solo"], &[("WTL_TEST_NOW", &rx_at(0, 12))]);
        c.code(&outs[i].1, 0);
        c.lacks(&outs[i].1, "expired");
        // T0+2d, list first: expired, not warned; list never warns nor deletes
        let t2 = rx_at(2, 0);
        let i = run(cx, outs, &["list", "--json"], &[("WTL_TEST_NOW", &t2)]);
        let r = rx_row(&outs[i].1, "solo-rxa");
        c.ok(r["expires_at"] == json!(rx_at(1, 0)) && r["deletable_from"].is_null(), format!("rxa row {}", r));
        let i = run(cx, outs, &["list"], &[("WTL_TEST_NOW", &t2)]);
        let l = rx_line(&outs[i].1, "solo-rxa ");
        c.ok(l.contains("expired, not warned"), format!("list line {:?}", l));
        c.ok(rx_unwarned(&rx_json(&cx.state("solo-rxa").join("env.json"))), "list does not warn");
        // the sweep warns, says which have unsaved changes, and remembers when
        let i = run(cx, outs, &["start", "--lab", "solo"], &[("WTL_TEST_NOW", &t2)]);
        let o = &outs[i].1;
        c.code(o, 0);
        let la = rx_line(o, "lab solo-rxa expired: not used since");
        let lb = rx_line(o, "lab solo-rxb expired: not used since");
        c.ok(la.contains("(it expires after 1d)") && !la.contains("unsaved"), format!("rxa warning {:?}", la));
        c.ok(lb.contains(", and it has unsaved changes"), format!("rxb warning {:?}", lb));
        c.ok(la.contains("It is deleted from ") && la.contains("wtl set --lab solo-rxa --expires never keeps it"), format!("rxa warning {:?}", la));
        c.lacks(o, "lab solo-rxn expired");
        c.lacks(o, "lab solo-rxl expired");
        c.lacks(o, "lab solo expired");
        for n in ["solo-rxa", "solo-rxb"] {
            let ej = rx_json(&cx.state(n).join("env.json"));
            c.ok(ej["expiry_warned_at"] == json!(t2), format!("{} env.json {}", n, ej));
        }
        let i = run(cx, outs, &["list", "--json"], &[("WTL_TEST_NOW", &t2)]);
        let r = rx_row(&outs[i].1, "solo-rxa");
        c.ok(r["deletable_from"] == json!(rx_at(9, 0)), format!("rxa row {}", r));
        let i = run(cx, outs, &["list"], &[("WTL_TEST_NOW", &t2)]);
        let l = rx_line(&outs[i].1, "solo-rxa ");
        c.ok(l.contains(&format!("deletable from {}", &rx_at(9, 0)[..10])), format!("list line {:?}", l));
        let i = run(cx, outs, &["status", "--lab", "solo-rxa"], &[("WTL_TEST_NOW", &t2)]);
        c.has(&outs[i].1, &format!("  expired: deletable from {}", rx_at(9, 0)));
        // warned once only: a later sweep (test sweeps too) keeps the first warning's time
        let conf = cx.cfg("rx-ok.json", RX_OK);
        let i = run(cx, outs, &["test", "--config", &conf, "--throwaway"], &[("WTL_TEST_NOW", &rx_at(5, 0))]);
        c.code(&outs[i].1, 0);
        c.lacks(&outs[i].1, "lab solo-rxa expired");
        c.ok(rx_json(&cx.state("solo-rxa").join("env.json"))["expiry_warned_at"] == json!(t2), "the warning time stays");
        // rxl expired at T0+3d: warned now (T0+5d)
        c.has(&outs[i].1, "lab solo-rxl expired: not used since");
        // T0+9d-1h: not yet 7 days after the warning
        let i = run(cx, outs, &["start", "--lab", "solo"], &[("WTL_TEST_NOW", &rx_at(8, 23))]);
        c.lacks(&outs[i].1, "deleted lab");
        c.file(&cx.state("solo-rxa").join("env.json"));
        // list never deletes, even long past the grace
        let i = run(cx, outs, &["list"], &[("WTL_TEST_NOW", &rx_at(20, 0))]);
        c.code(&outs[i].1, 0);
        c.file(&cx.state("solo-rxa").join("env.json"));
        // T0+9d: both are deleted, rxb with its unsaved changes; rxl (warned T0+5d) stays
        let i = run(cx, outs, &["start", "--lab", "solo"], &[("WTL_TEST_NOW", &rx_at(9, 0))]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "deleted lab solo-rxa: it expired (warned on ");
        c.has(o, "deleted lab solo-rxb: it expired (warned on ");
        c.lacks(o, "deleted lab solo-rxl");
        c.no_file(&cx.state("solo-rxa"));
        c.no_file(&cx.state("solo-rxb"));
        c.file(&cx.state("solo-rxl").join("env.json"));
        c.file(&cx.state("solo-rxn").join("env.json"));
        c.file(&cx.state("solo").join("WS1-0.qcow2"));
        let i = run(cx, outs, &["list"], &[("WTL_TEST_NOW", &rx_at(9, 0))]);
        c.lacks(&outs[i].1, "solo-rxa");
        c.lacks(&outs[i].1, "solo-rxb");
        // copy-thin sweeps too (rxl: warned T0+5d, deletable from T0+12d); a copy that never
        // expires is still there much later, never warned
        let i = run(cx, outs, &["copy-thin", "--lab", "solo-rxn", "--name", "solo-rxm"], &[("WTL_TEST_NOW", &rx_at(25, 0))]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "deleted lab solo-rxl: it expired");
        c.no_file(&cx.state("solo-rxl"));
        c.lacks(&outs[i].1, "solo-rxn expired");
        c.file(&cx.state("solo-rxn").join("env.json"));
        c.ok(rx_unwarned(&rx_json(&cx.state("solo-rxn").join("env.json"))), "a never-expiring copy is never warned");
        for n in ["solo-rxn", "solo-rxm"] {
            let i = run(cx, outs, &["delete", "--lab", n], &[]);
            c.code(&outs[i].1, 0);
        }
        let i = run(cx, outs, &["stop", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(rx_live(cx).is_empty(), format!("left running: {:?}", rx_live(cx)));
    });

    scenario(&mut cx, "expiry: never deletes a running, named or locked copy, or when auto-delete is off", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let t0 = rx_at(0, 0);
        let four = ["solo-rxr", "solo-rxk", "solo-rxq", "solo-rxo"];
        for n in four {
            let i = run(cx, outs, &["copy-thin", "--lab", "solo", "--name", n, "--expires", "1d"], &[("WTL_TEST_NOW", &t0)]);
            c.code(&outs[i].1, 0);
        }
        // rxr runs (started at T0)
        let i = run(cx, outs, &["start", "--lab", "solo-rxr"], &[("WTL_TEST_NOW", &t0)]);
        c.code(&outs[i].1, 0);
        // T0+2d: a copy-thin of the original warns all four (a running one too)
        let t2 = rx_at(2, 0);
        let i = run(cx, outs, &["copy-thin", "--lab", "solo", "--name", "solo-rxw", "--expires", "never"], &[("WTL_TEST_NOW", &t2)]);
        c.code(&outs[i].1, 0);
        for n in four {
            c.has(&outs[i].1, &format!("lab {} expired: not used since", n));
            c.ok(rx_json(&cx.state(n).join("env.json"))["expiry_warned_at"] == json!(t2), format!("{} warned", n));
        }
        let t9 = rx_at(9, 0);
        // automatic deletion off: WTL_AUTO_DELETE=0
        let i = run(
            cx,
            outs,
            &["copy-thin", "--lab", "solo-rxw", "--name", "solo-rx1", "--expires", "never"],
            &[("WTL_TEST_NOW", &t9), ("WTL_AUTO_DELETE", "0")],
        );
        c.code(&outs[i].1, 0);
        c.lacks(&outs[i].1, "deleted lab");
        for n in four {
            c.file(&cx.state(n).join("env.json"));
        }
        // ... and wtl.json "auto_delete_expired": false
        let wj = cx.root.join("wtl.json");
        std::fs::write(&wj, "{ \"auto_delete_expired\": false }\n").unwrap();
        let i = run(cx, outs, &["copy-thin", "--lab", "solo-rxw", "--name", "solo-rx2", "--expires", "never"], &[("WTL_TEST_NOW", &t9)]);
        c.code(&outs[i].1, 0);
        c.lacks(&outs[i].1, "deleted lab");
        for n in four {
            c.file(&cx.state(n).join("env.json"));
        }
        // the variable wins over wtl.json; now only the exceptions stay: rxr runs, rxk is named
        // in the command, rxq is locked by another process (this test driver holds the lock)
        let hold = wtl::lock::try_lock(&cx.root.join("labs/state"), "solo-rxq", wtl::lock::Part::Live, wtl::lock::Mode::Shared, "fake-lab");
        c.ok(hold.is_ok(), format!("lock solo-rxq: {:?}", hold.as_ref().err()));
        let i = run(
            cx,
            outs,
            &["copy-thin", "--lab", "solo-rxk", "--name", "solo-rx3", "--expires", "never"],
            &[("WTL_TEST_NOW", &t9), ("WTL_AUTO_DELETE", "1")],
        );
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "deleted lab solo-rxo: it expired");
        c.no_file(&cx.state("solo-rxo"));
        c.lacks(o, "deleted lab solo-rxr");
        c.lacks(o, "deleted lab solo-rxk");
        c.lacks(o, "deleted lab solo-rxq");
        c.file(&cx.state("solo-rxr").join("env.json"));
        c.file(&cx.state("solo-rxk").join("env.json"));
        c.file(&cx.state("solo-rxq").join("env.json"));
        c.ok(rx_live(cx).len() == 1, format!("rxr still runs: {:?}", rx_live(cx)));
        // rxk was used by the copy-thin: its warning is gone, last_used is now
        let ek = rx_json(&cx.state("solo-rxk").join("env.json"));
        c.ok(ek["last_used"] == json!(t9) && rx_unwarned(&ek), format!("rxk env.json {}", ek));
        drop(hold);
        let _ = std::fs::remove_file(&wj);
        // off and unlocked: the next sweep deletes them
        let i = run(cx, outs, &["stop", "--lab", "solo-rxr"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["copy-thin", "--lab", "solo-rxw", "--name", "solo-rx4", "--expires", "never"], &[("WTL_TEST_NOW", &t9)]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "deleted lab solo-rxr: it expired");
        c.has(&outs[i].1, "deleted lab solo-rxq: it expired");
        c.no_file(&cx.state("solo-rxr"));
        c.no_file(&cx.state("solo-rxq"));
        for n in ["solo-rxk", "solo-rxw", "solo-rx1", "solo-rx2", "solo-rx3", "solo-rx4"] {
            let i = run(cx, outs, &["delete", "--lab", n], &[]);
            c.code(&outs[i].1, 0);
        }
        c.ok(rx_live(cx).is_empty(), format!("left running: {:?}", rx_live(cx)));
    });

    scenario(&mut cx, "last_used: start, exec, save, test, set and copy-thin count as use and clear the warning", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let conf = cx.cfg("rx-ok.json", RX_OK);
        let st = cx.state("solo-rxu");
        let i = run(cx, outs, &["copy-thin", "--lab", "solo", "--name", "solo-rxu", "--expires", "5d"], &[("WTL_TEST_NOW", &rx_at(0, 0))]);
        c.code(&outs[i].1, 0);
        // pretend it was warned before each use: every use clears that
        let warn = |st: &Path| {
            let p = st.join("env.json");
            let mut e = rx_json(&p);
            e["expiry_warned_at"] = json!(rx_at(0, 1));
            std::fs::write(&p, serde_json::to_string_pretty(&e).unwrap()).unwrap();
        };
        let used = |c: &mut Check, what: &str, t: &str| {
            let e = rx_json(&st.join("env.json"));
            c.ok(e["last_used"] == json!(t), format!("after {}: last_used {} (want {})", what, e["last_used"], t));
            c.ok(rx_unwarned(&e), format!("after {}: the warning stays: {}", what, e));
        };
        used(c, "copy-thin", &rx_at(0, 0));
        let conf = conf.as_str();
        let steps: Vec<(&str, Vec<&str>, i32)> = vec![
            ("start", vec!["start", "--lab", "solo-rxu"], 0),
            ("exec", vec!["exec", "--lab", "solo-rxu", "--run", "hostname"], 0),
            ("save", vec!["save", "--lab", "solo-rxu"], 0),
            ("test --reset", vec!["test", "--config", conf, "--lab", "solo-rxu", "--reset"], 0),
            ("set", vec!["set", "--lab", "solo-rxu", "--note", "used"], 0),
            ("copy-thin of it", vec!["copy-thin", "--lab", "solo-rxu", "--name", "solo-rxv"], 0),
            ("test --throwaway", vec!["test", "--config", conf, "--lab", "solo-rxu", "--throwaway"], 0),
        ];
        for (n, (what, args, code)) in steps.iter().enumerate() {
            warn(&st);
            let t = rx_at(n as i64 + 1, 0);
            let i = run(cx, outs, args, &[("WTL_TEST_NOW", &t)]);
            c.code(&outs[i].1, *code);
            used(c, what, &t);
        }
        // stop, status and list do not count
        let before = rx_json(&st.join("env.json"))["last_used"].clone();
        let i = run(cx, outs, &["stop", "--lab", "solo-rxu"], &[("WTL_TEST_NOW", &rx_at(15, 0))]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["status", "--lab", "solo-rxu"], &[("WTL_TEST_NOW", &rx_at(15, 0))]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["list"], &[("WTL_TEST_NOW", &rx_at(15, 0))]);
        c.code(&outs[i].1, 0);
        c.ok(rx_json(&st.join("env.json"))["last_used"] == before, "stop, status and list do not count as use");
        // the copy's test results stay with it
        c.ok(rx_runs(&st, "test").len() == 2, format!("solo-rxu test results: {:?}", rx_runs(&st, "test")));
        for n in ["solo-rxv", "solo-rxu"] {
            let i = run(cx, outs, &["delete", "--lab", n], &[]);
            c.code(&outs[i].1, 0);
        }
        c.ok(rx_live(cx).is_empty(), format!("left running: {:?}", rx_live(cx)));
    });

    scenario(&mut cx, "list --json and status --json: the documented fields", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let t0 = rx_at(0, 0);
        let i = run(
            cx,
            outs,
            &["copy-thin", "--lab", "solo", "--name", "solo-rxj", "--note", "json note", "--expires", "3d"],
            &[("WTL_TEST_NOW", &t0)],
        );
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["start", "--lab", "solo-rxj"], &[("WTL_TEST_NOW", &t0)]);
        c.code(&outs[i].1, 0);
        let keys = ["name", "original", "running", "unsaved", "clean", "size_bytes", "expires_at", "deletable_from", "eval_expires_at", "note"];
        let i = run(cx, outs, &["list", "--json"], &[("WTL_TEST_NOW", &t0)]);
        let o = &outs[i].1;
        c.code(o, 0);
        let all: Value = serde_json::from_str(&o.stdout).unwrap_or(Value::Null);
        c.ok(all.is_array(), format!("list --json stdout is a JSON array: {:?}", o.stdout));
        for r in all.as_array().into_iter().flatten() {
            for k in keys {
                c.ok(r.get(k).is_some(), format!("list row {} has no {}", r["name"], k));
            }
        }
        let r = rx_row(o, "solo");
        c.ok(
            r["original"].is_null()
                && r["running"] == json!(false)
                && r["unsaved"] == json!(false)
                && r["clean"] == json!(true)
                && r["expires_at"].is_null()
                && r["deletable_from"].is_null()
                && r["size_bytes"].as_u64().is_some_and(|n| n > 0),
            format!("solo row {}", r),
        );
        let r = rx_row(o, "solo-rxj");
        c.ok(
            r["original"] == json!("solo")
                && r["running"] == json!(true)
                && r["unsaved"] == json!(true)
                && r["clean"] == json!(false)
                && r["expires_at"] == json!(rx_at(3, 0))
                && r["deletable_from"].is_null()
                && r["note"] == json!("json note")
                && r["size_bytes"].as_u64().is_some_and(|n| n > 0),
            format!("solo-rxj row {}", r),
        );
        // status --json: the row plus machines[]
        let i = run(cx, outs, &["status", "--lab", "solo-rxj", "--json"], &[("WTL_TEST_NOW", &t0)]);
        let o = &outs[i].1;
        c.code(o, 0);
        let sj: Value = serde_json::from_str(&o.stdout).unwrap_or(Value::Null);
        for k in keys {
            c.ok(sj.get(k).is_some(), format!("status --json has no {}", k));
        }
        c.ok(
            sj["name"] == json!("solo-rxj") && sj["original"] == json!("solo") && sj["copied_from"] == json!("solo") && sj["built"] == json!(true),
            format!("status --json {}", sj),
        );
        let m = sj["machines"].as_array().cloned().unwrap_or_default();
        c.ok(m.len() == 1, format!("machines {:?}", m));
        if let Some(m) = m.first() {
            for k in ["key", "computer_name", "running", "vnc"] {
                c.ok(m.get(k).is_some(), format!("machine has no {}", k));
            }
            c.ok(
                m["key"] == json!("WS1")
                    && m["computer_name"] == json!("WS1")
                    && m["running"] == json!(true)
                    && m["vnc"].as_str().is_some_and(|v| v.starts_with("VNC 127.0.0.1:")),
                format!("machine {}", m),
            );
        }
        let i = run(cx, outs, &["status", "--lab", "solo", "--json"], &[]);
        let sj: Value = serde_json::from_str(&outs[i].1.stdout).unwrap_or(Value::Null);
        c.ok(sj["copies"].as_array().is_some_and(|a| a.contains(&json!("solo-rxj"))), format!("solo's copies {}", sj["copies"]));
        c.ok(sj["machines"][0]["running"] == json!(false) && sj["machines"][0]["vnc"].is_null(), format!("solo's machine {}", sj["machines"]));
        let i = run(cx, outs, &["status", "--lab", "solo-rxj", "--on", "WS1", "--json"], &[]);
        let sj: Value = serde_json::from_str(&outs[i].1.stdout).unwrap_or(Value::Null);
        c.ok(sj["machines"].as_array().is_some_and(|a| a.len() == 1), format!("--on WS1: {}", sj["machines"]));
        // off cleanly: unsaved, clean
        let i = run(cx, outs, &["stop", "--lab", "solo-rxj"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["list", "--json"], &[]);
        let r = rx_row(&outs[i].1, "solo-rxj");
        c.ok(r["running"] == json!(false) && r["unsaved"] == json!(true) && r["clean"] == json!(true), format!("after stop {}", r));
        let i = run(cx, outs, &["list"], &[]);
        let l = rx_line(&outs[i].1, "solo-rxj ");
        c.ok(l.contains(" off ") && l.contains("unsaved") && !l.contains("unclean") && l.contains("json note"), format!("list line {:?}", l));
        // a power cut: not clean
        let i = run(cx, outs, &["start", "--lab", "solo-rxj"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["stop", "--lab", "solo-rxj", "--kill"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["list", "--json"], &[]);
        let r = rx_row(&outs[i].1, "solo-rxj");
        c.ok(r["running"] == json!(false) && r["unsaved"] == json!(true) && r["clean"] == json!(false), format!("after --kill {}", r));
        let i = run(cx, outs, &["list"], &[]);
        let l = rx_line(&outs[i].1, "solo-rxj ");
        c.ok(l.contains("unsaved, unclean"), format!("list line {:?}", l));
        let i = run(cx, outs, &["status", "--lab", "solo-rxj"], &[]);
        c.has(&outs[i].1, "off, unsaved changes, not cleanly stopped");
        // reset: no unsaved changes, clean
        let i = run(cx, outs, &["reset", "--lab", "solo-rxj"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["list", "--json"], &[]);
        let r = rx_row(&outs[i].1, "solo-rxj");
        c.ok(r["unsaved"] == json!(false) && r["clean"] == json!(true), format!("after reset {}", r));
        let i = run(cx, outs, &["delete", "--lab", "solo-rxj"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(rx_live(cx).is_empty(), format!("left running: {:?}", rx_live(cx)));
    });

    scenario(&mut cx, "evaluation: the guest's LAB_LICENSE is kept, start warns, list and status show the end", &|cx, c, outs| {
        let st = cx.state("solo");
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        // a licensed Windows reports nothing: no file, no warning, no end in list
        let lic = st.join("WS1.license.json");
        let _ = std::fs::remove_file(&lic);
        let i = run(cx, outs, &["start", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        c.lacks(&outs[i].1, "evaluation");
        c.no_file(&lic);
        let i = run(cx, outs, &["list", "--json"], &[]);
        c.ok(rx_row(&outs[i].1, "solo")["eval_expires_at"].is_null(), format!("no evaluation end: {}", rx_row(&outs[i].1, "solo")));
        let i = run(cx, outs, &["stop", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        // an evaluation with 2 days 2 hours left (LAB_LICENSE minutes=3000 right after the
        // ready event): kept in WS1.license.json, start warns, list and status show the end.
        // The report may come just after the booting start is done: the next start keeps it.
        let t0 = rx_at(0, 0);
        let i = run(cx, outs, &["start", "--lab", "solo"], &[("FAKE_LICENSE_MINUTES", "3000"), ("WTL_TEST_NOW", &t0)]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["start", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "WS1: its Windows evaluation runs out in 2 day(s)");
        let lj = rx_json(&lic);
        c.ok(
            lj["minutes"] == json!(3000) && lj["reported_at"] == json!(t0) && lj["expires_at"] == json!(rx_at(2, 2)),
            format!("WS1.license.json {}", lj),
        );
        let i = run(cx, outs, &["list", "--json"], &[]);
        c.ok(rx_row(&outs[i].1, "solo")["eval_expires_at"] == json!(rx_at(2, 2)), format!("eval_expires_at {}", rx_row(&outs[i].1, "solo")));
        let i = run(cx, outs, &["list"], &[]);
        let l = rx_line(&outs[i].1, "solo ");
        c.ok(l.contains(&format!("[evaluation ends {}]", &rx_at(2, 2)[..10])), format!("list line {:?}", l));
        let i = run(cx, outs, &["status", "--lab", "solo", "--json"], &[]);
        let sj: Value = serde_json::from_str(&outs[i].1.stdout).unwrap_or(Value::Null);
        c.ok(sj["eval_expires_at"] == json!(rx_at(2, 2)), format!("status eval_expires_at {}", sj["eval_expires_at"]));
        let i = run(cx, outs, &["stop", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        // run out: Windows says 0 minutes
        let i = run(cx, outs, &["start", "--lab", "solo"], &[("FAKE_LICENSE_MINUTES", "0")]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["start", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "WS1: its Windows evaluation has expired");
        c.ok(rx_json(&lic)["minutes"] == json!(0), format!("WS1.license.json {}", rx_json(&lic)));
        let i = run(cx, outs, &["stop", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        // plenty left: no warning
        let i = run(cx, outs, &["start", "--lab", "solo"], &[("FAKE_LICENSE_MINUTES", "200000")]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["start", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        c.lacks(&outs[i].1, "evaluation");
        c.ok(rx_json(&lic)["minutes"] == json!(200000), format!("WS1.license.json {}", rx_json(&lic)));
        let _ = std::fs::remove_file(&lic);
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(rx_live(cx).is_empty(), format!("left running: {:?}", rx_live(cx)));
    });
}
