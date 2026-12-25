// Scenarios included into main() of tests/fake_lab.rs; they run in file order.
//
// The runner fixes: a pid file is trusted only when it names this machine's QEMU, a failed
// throwaway test points at its results (not at stop/reset of the lab it ran on), `wtl start`'s
// default limit grows for an emulated machine, `start --config` puts the run file's mounts
// where `wtl test` does, and the guests' evaluation reports (sent after the ready event, kept
// when they come late; none kept from the 2003 / 2008 R2 images).
{
    /// A JSON file (Null when missing or bad).
    fn fr_json(p: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(p).unwrap_or_default()).unwrap_or(Value::Null)
    }

    /// T0 + DAYS days + HOURS hours (T0 = the next midnight UTC), as wtl writes times.
    fn fr_at(days: i64, hours: i64) -> String {
        let now = chrono::Utc::now().timestamp();
        let t0 = (now / 86400 + 1) * 86400;
        chrono::DateTime::from_timestamp(t0 + days * 86400 + hours * 3600, 0).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    }

    /// One row of `wtl list --json` output.
    fn fr_row(o: &Out, name: &str) -> Value {
        let v: Value = serde_json::from_str(&o.stdout).unwrap_or(Value::Null);
        v.as_array().and_then(|a| a.iter().find(|r| r["name"] == json!(name)).cloned()).unwrap_or(Value::Null)
    }

    /// The mount letters a machine was booted with (its `<vm>.boot.json`).
    fn fr_mounts(st: &Path, vm: &str) -> Vec<String> {
        fr_json(&st.join(format!("{}.boot.json", vm)))["mounts"]
            .as_array()
            .map(|a| a.iter().filter_map(|m| m[0].as_str().map(str::to_string)).collect())
            .unwrap_or_default()
    }

    /// guest/FILE of this source tree.
    fn fr_guest(file: &str) -> String {
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("guest").join(file)).unwrap_or_default()
    }

    const FR_OK: &str = "{ \"lab\": \"solo\", \"mount\": { \"X\": \"../app\" }, \"steps\": [ { \"as\": \"system\", \"run\": \"X:/setup.bat\" } ] }\n";
    const FR_LABFAIL: &str =
        "{ \"lab\": \"solo\", \"mount\": { \"X\": \"../app\" }, \"steps\": [ { \"as\": \"system\", \"run\": \"X:/labfail.bat\" } ] }\n";

    scenario(&mut cx, "runner: a pid file naming another program is not signalled (reset, test --reset)", &|cx, c, outs| {
        let st = cx.state("solo");
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        // the machine's QEMU died (a host reboot) and its pid went to an unrelated program
        let mut other = Command::new("sleep").arg("300").spawn().expect("sleep");
        let stale = format!("{}\n", other.id());
        std::fs::write(st.join("WS1.pid"), &stale).unwrap();
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        std::thread::sleep(Duration::from_millis(300));
        c.ok(matches!(other.try_wait(), Ok(None)), "reset signalled the program the stale WS1.pid names");
        c.no_file(&st.join("WS1.pid"));
        // test --reset stops the lab first: the same
        std::fs::write(st.join("WS1.pid"), &stale).unwrap();
        let i = run(cx, outs, &["test", "--config", &cx.cfg("fr-ok.json", FR_OK), "--reset"], &[]);
        c.code(&outs[i].1, 0);
        std::thread::sleep(Duration::from_millis(300));
        c.ok(matches!(other.try_wait(), Ok(None)), "test --reset signalled the program the stale WS1.pid names");
        // its own QEMU is still stopped as before
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(!cx.live_fakes().iter().any(|l| l.contains("(lab-solo-WS1)")), "solo left running");
        c.ok(matches!(other.try_wait(), Ok(None)), "the program is gone");
        let _ = other.kill();
        let _ = other.wait();
    });

    scenario(&mut cx, "runner: a failed throwaway test points at its results, never at stop/reset of its lab", &|cx, c, outs| {
        let st = cx.state("solo");
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        // the lab runs with unsaved changes the throwaway must not touch
        let i = run(cx, outs, &["start", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let conf = cx.cfg("fr-labfail.json", FR_LABFAIL);
        let i = run(cx, outs, &["test", "--config", &conf, "--throwaway"], &[]);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, "config run: WS1 reported");
        c.lacks(o, "keep running");
        c.lacks(o, "wtl reset --lab solo");
        c.lacks(o, "wtl stop --lab solo");
        c.has(o, "the throwaway copy is stopped and deleted; lab solo is untouched");
        // the log it names is in the lab's results, there after the throwaway is gone
        let line = o.text.lines().find(|l| l.contains("logs: ")).unwrap_or("").to_string();
        let log = line.split("logs: ").nth(1).and_then(|r| r.split(" (guest").next()).unwrap_or("").to_string();
        c.ok(log.contains("/runs/test/") && log.ends_with("/WS1/serial.log"), format!("logs line {:?}", line));
        c.ok(Path::new(&log).is_file(), format!("the log it names is gone: {}", log));
        c.ok(std::fs::read_to_string(&log).unwrap_or_default().contains("LAB_FAIL"), "the kept serial log has the failure");
        c.ok(!o.text.contains("+wtl/tmp"), "names the deleted throwaway folder");
        // the lab still runs, its unsaved changes there
        c.ok(cx.live_fakes().iter().any(|l| l.contains("(lab-solo-WS1)")), "solo is no longer running");
        c.file(&st.join("WS1.qcow2"));
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(!cx.live_fakes().iter().any(|l| l.contains("(lab-solo")), format!("left running: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "runner: wtl start waits 30m x the emulated slowdown by default, --timeout as given", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        // WTL_NO_KVM=1: the machine is emulated (TCG); without WTL_TEST_FAST its waits scale
        let slow = [("WTL_TEST_FAST", "0")];
        let i = run(cx, outs, &["start", "--lab", "solo"], &slow);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "an emulated machine boots (no hardware virtualization for it): waiting up to 3h");
        let i = run(cx, outs, &["stop", "--lab", "solo", "--kill"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["start", "--lab", "solo", "--timeout", "45m"], &slow);
        c.code(&outs[i].1, 0);
        c.lacks(&outs[i].1, "waiting up to");
        let i = run(cx, outs, &["stop", "--lab", "solo", "--kill"], &[]);
        c.code(&outs[i].1, 0);
        // as fast as on the hypervisor (WTL_TEST_FAST): the plain 30m, said nowhere
        let i = run(cx, outs, &["start", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        c.lacks(&outs[i].1, "waiting up to");
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
    });

    scenario(&mut cx, "runner: start --config puts the run file's mounts where test does (right after a test it matches)", &|cx, c, outs| {
        let st = cx.state("tri");
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["reset", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        let conf = cx.cfg(
            "fr-tri.json",
            "{ \"lab\": \"tri\", \"mount\": { \"X\": \"../app\" }, \"steps\": [ { \"on\": \"CL1\", \"as\": \"system\", \"run\": \"X:/setup.bat\" } ] }\n",
        );
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(fr_mounts(&st, "CL1") == ["X"] && fr_mounts(&st, "DC").is_empty(), "test: X only on CL1");
        // the lab runs as the run file has it: start --config agrees
        let i = run(cx, outs, &["start", "--config", &conf], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab tri is running already");
        c.lacks(&outs[i].1, "runs already, with other mounts");
        let i = run(cx, outs, &["stop", "--lab", "tri", "--kill"], &[]);
        c.code(&outs[i].1, 0);
        // booted by start --config: the same placement
        let i = run(cx, outs, &["start", "--config", &conf], &[]);
        c.code(&outs[i].1, 0);
        c.ok(
            fr_mounts(&st, "CL1") == ["X"] && fr_mounts(&st, "DC").is_empty() && fr_mounts(&st, "CL2").is_empty(),
            format!("start --config: DC {:?} CL1 {:?} CL2 {:?}", fr_mounts(&st, "DC"), fr_mounts(&st, "CL1"), fr_mounts(&st, "CL2")),
        );
        let i = run(cx, outs, &["stop", "--lab", "tri", "--kill"], &[]);
        c.code(&outs[i].1, 0);
        // --mount: every machine
        let app = cx.tmp.join("app").to_string_lossy().into_owned();
        let i = run(cx, outs, &["start", "--lab", "tri", "--mount", &format!("X={}", app)], &[]);
        c.code(&outs[i].1, 0);
        c.ok(
            ["DC", "CL1", "CL2"].iter().all(|m| fr_mounts(&st, m) == ["X"]),
            format!("start --mount: DC {:?} CL1 {:?} CL2 {:?}", fr_mounts(&st, "DC"), fr_mounts(&st, "CL1"), fr_mounts(&st, "CL2")),
        );
        // ... after which start --config wants the DC without it: refused, by name
        let i = run(cx, outs, &["start", "--config", &conf], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "DC runs already, with other mounts or display");
        let i = run(cx, outs, &["reset", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(!cx.live_fakes().iter().any(|l| l.contains("(lab-tri-")), format!("left running: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "runner: LAB_LICENSE after the ready event is kept when it comes late (list, start, next boot)", &|cx, c, outs| {
        let st = cx.state("solo");
        let lic = st.join("WS1.license.json");
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let _ = std::fs::remove_file(&lic);
        // the guest's licensing query answers 1.5 s after the machine is ready: start is done by then
        let t0 = fr_at(0, 0);
        let late = [("FAKE_LICENSE_MINUTES", "3000"), ("FAKE_LICENSE_DELAY_MS", "1500"), ("WTL_TEST_NOW", t0.as_str())];
        let i = run(cx, outs, &["start", "--lab", "solo"], &late);
        c.code(&outs[i].1, 0);
        c.lacks(&outs[i].1, "evaluation");
        c.no_file(&lic);
        std::thread::sleep(Duration::from_millis(2500));
        // list picks it up, as reported when the machine was ready
        let i = run(cx, outs, &["list", "--json"], &[]);
        c.ok(fr_row(&outs[i].1, "solo")["eval_expires_at"] == json!(fr_at(2, 2)), format!("eval_expires_at {}", fr_row(&outs[i].1, "solo")));
        let lj = fr_json(&lic);
        c.ok(lj["minutes"] == json!(3000) && lj["reported_at"] == json!(t0), format!("WS1.license.json {}", lj));
        // start on the running lab warns from it
        let i = run(cx, outs, &["start", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab solo is running already");
        c.has(&outs[i].1, "WS1: its Windows evaluation runs out in 2 day(s)");
        let i = run(cx, outs, &["stop", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        // a late report nothing looked at before the machine stopped: the next boot keeps it
        // before its serial log starts over
        let _ = std::fs::remove_file(&lic);
        let i = run(cx, outs, &["start", "--lab", "solo"], &[("FAKE_LICENSE_MINUTES", "0"), ("FAKE_LICENSE_DELAY_MS", "1500")]);
        c.code(&outs[i].1, 0);
        std::thread::sleep(Duration::from_millis(2500));
        let i = run(cx, outs, &["stop", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        c.no_file(&lic);
        let i = run(cx, outs, &["start", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(fr_json(&lic)["minutes"] == json!(0), format!("WS1.license.json {}", fr_json(&lic)));
        c.has(&outs[i].1, "WS1: its Windows evaluation has expired");
        let _ = std::fs::remove_file(&lic);
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        // the guest: the report follows each ready event, and its query has a time limit
        let ps = fr_guest("lab.ps1");
        let follows = |ready: &str| {
            ps.match_indices(ready).all(|(r, _)| ps[r..].find('\n').is_some_and(|e| ps[r + e + 1..].trim_start().starts_with("Send-LabLicense")))
        };
        c.ok(ps.contains("'LAB_DC_READY'") && follows("'LAB_DC_READY'"), "lab.ps1: Send-LabLicense right after LAB_DC_READY");
        c.ok(ps.contains("'LAB_CLIENT_READY'") && follows("'LAB_CLIENT_READY'"), "lab.ps1: Send-LabLicense right after LAB_CLIENT_READY");
        c.ok(ps.contains("-OperationTimeoutSec 20") && !ps.contains("Get-WmiObject -Class SoftwareLicensingProduct"), "lab.ps1: the licensing query has a time limit");
    });

    scenario(&mut cx, "runner: a 2008 R2 machine's expired-evaluation report is not kept or warned about", &|cx, c, outs| {
        let st = cx.state("solo2008");
        let lic = st.join("WS2008.license.json");
        let i = run(cx, outs, &["build", "--lab", "solo2008"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["reset", "--lab", "solo2008"], &[]);
        c.code(&outs[i].1, 0);
        let _ = std::fs::remove_file(&lic);
        // the Test Drive VHD's grace ran out by design: 0 minutes
        let i = run(cx, outs, &["start", "--lab", "solo2008"], &[("FAKE_LICENSE_MINUTES", "0")]);
        c.code(&outs[i].1, 0);
        std::thread::sleep(Duration::from_millis(500));
        let i = run(cx, outs, &["list", "--json"], &[]);
        c.ok(fr_row(&outs[i].1, "solo2008")["eval_expires_at"].is_null(), format!("eval end: {}", fr_row(&outs[i].1, "solo2008")));
        c.no_file(&lic);
        c.no_file(&st.join("WS2008.license.wait"));
        // a report an older wtl kept: no warning (a new image is the same expired VHD)
        std::fs::write(&lic, "{\"minutes\":0,\"reported_at\":\"2026-01-01T00:00:00Z\",\"expires_at\":\"2026-01-01T00:00:00Z\"}\n").unwrap();
        let i = run(cx, outs, &["start", "--lab", "solo2008"], &[]);
        c.code(&outs[i].1, 0);
        c.lacks(&outs[i].1, "evaluation");
        c.lacks(&outs[i].1, "--delete-labs");
        let _ = std::fs::remove_file(&lic);
        let i = run(cx, outs, &["reset", "--lab", "solo2008"], &[]);
        c.code(&outs[i].1, 0);
        // the 2008 R2 guest sends none
        let ps = fr_guest("2008/lab.ps1");
        c.ok(!ps.is_empty() && !ps.contains("Send-LabLicense") && !ps.contains("'LAB_LICENSE'"), "guest/2008/lab.ps1 still sends LAB_LICENSE");
    });
}
