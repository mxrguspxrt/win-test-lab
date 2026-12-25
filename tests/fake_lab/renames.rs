// Scenarios included into main() of tests/fake_lab.rs; they run in file order.
{
    scenario(&mut cx, "renames: copy-thin --rename-machine, saved names, copies of renamed copies, ${WTL_HOST_*}", &|cx, c, outs| {
        let env_json = |name: &str| -> Value {
            serde_json::from_slice(&std::fs::read(cx.state(name).join("env.json")).unwrap_or_default()).unwrap_or(Value::Null)
        };
        let disc = |name: &str| -> Value {
            IsoReader::open(&cx.state(name).join("WS1.iso"), true)
                .ok()
                .and_then(|iso| iso.read("LAB/lab.json").and_then(|b| serde_json::from_slice(b).ok()))
                .unwrap_or(Value::Null)
        };
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);

        // bad renames fail before anything is made
        let i = run(cx, outs, &["copy-thin", "--lab", "solo", "--name", "solo-nope", "--rename-machine", "NOPE=X1"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "has no machine NOPE");
        let i = run(cx, outs, &["copy-thin", "--lab", "solo", "--name", "solo-nope", "--rename-machine", "WS1"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "--rename-machine WS1: KEY=NAME");
        let i = run(cx, outs, &["copy-thin", "--lab", "solo", "--name", "solo-nope", "--rename-machine", "WS1=X1,all"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "--rename-machine all: KEY=NAME");
        let i = run(cx, outs, &["copy-thin", "--lab", "solo", "--name", "solo-nope", "--rename-machine", "WS1=AVERYVERYLONGNAME"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "AVERYVERYLONGNAME");
        let i = run(cx, outs, &["copy-thin", "--lab", "solo", "--name", "solo-nope", "--rename-machine", "WS1=WS1"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "nothing to rename");
        c.ok(!cx.state("solo-nope").exists(), "nothing made for a bad rename");

        // a workgroup machine: the copy boots, renames, stops cleanly and saves
        let i = run(cx, outs, &["copy-thin", "--lab", "solo", "--name", "solo-rn", "--rename-machine", "WS1=WS1-RN"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.ok(o.stdout.trim() == "solo-rn", format!("stdout is the new name: {:?}", o.stdout));
        c.has(o, "=== renaming the machines of lab solo-rn: WS1 -> WS1-RN ===");
        c.has(o, "WS1: WTL LAB_RENAMED machine=WS1 from=WS1 to=WS1-RN");
        c.has(o, "lab solo-rn: machines renamed");
        let ej = env_json("solo-rn");
        c.ok(
            ej["hostnames"] == json!({ "WS1": "WS1-RN" })
                && ej["rename_state"] == json!("done")
                && ej["renamed"] == json!({ "WS1": "WS1-RN" })
                && ej.get("rename_from").is_none(),
            format!("env.json {}", ej),
        );
        // the rename is the copy's saved state: off, clean, no unsaved changes
        let st = cx.state("solo-rn");
        c.no_file(&st.join("WS1.qcow2"));
        c.file(&st.join("WS1.clean"));
        c.backing(&st.join("WS1-0.qcow2"), &cx.state("solo").join("WS1-0.qcow2"));
        let saved = disk_content(&st.join("WS1-0.qcow2"));
        c.ok(saved.values().any(|v| v.starts_with("lab-solo-rn-WS1")), format!("the rename boot is in the saved disk: {:?}", saved));
        c.ok(
            !disk_content(&cx.state("solo").join("WS1-0.qcow2")).values().any(|v| v.contains("solo-rn")),
            "the source's saved disk is untouched",
        );
        c.no_file(&cx.state("solo").join("WS1.qcow2"));
        c.ok(cx.live_fakes().is_empty(), format!("the renamed copy is off: {:?}", cx.live_fakes()));
        let i = run(cx, outs, &["status", "--lab", "solo-rn"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "WS1-RN");
        c.has(&outs[i].1, "renamed (done): WS1 -> WS1-RN");
        let i = run(cx, outs, &["status", "--lab", "solo-rn", "--json"], &[]);
        let sj: Value = serde_json::from_str(&outs[i].1.stdout).unwrap_or(Value::Null);
        c.ok(
            sj["rename_state"] == json!("done") && sj["machines"][0]["computer_name"] == json!("WS1-RN"),
            format!("status --json {}", sj),
        );
        // reset keeps the new names: they are in the saved state
        let i = run(cx, outs, &["reset", "--lab", "solo-rn"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(env_json("solo-rn")["hostnames"] == json!({ "WS1": "WS1-RN" }), format!("after reset {}", env_json("solo-rn")));
        // start: the control disc names the machine WS1-RN and asks for no rename
        let i = run(cx, outs, &["start", "--lab", "solo-rn"], &[]);
        c.code(&outs[i].1, 0);
        let lj = disc("solo-rn");
        c.ok(lj["hostname"] == json!("WS1-RN") && lj["rename"].is_null(), format!("start disc {} {}", lj["hostname"], lj["rename"]));
        let i = run(cx, outs, &["stop", "--lab", "solo-rn"], &[]);
        c.code(&outs[i].1, 0);

        // run files use ${WTL_HOST_<KEY>}; steps get WTL_HOSTNAME
        let conf = cx.cfg(
            "hosts-run.json",
            "{ \"lab\": \"solo\", \"mount\": { \"X\": \"../app\" }, \"steps\": [ { \"as\": \"system\", \"run\": \"X:/setup.bat\", \"args\": \"--host ${WTL_HOST_WS1}\" } ] }\n",
        );
        let i = run(cx, outs, &["test", "--config", &conf, "--lab", "solo-rn", "--reset"], &[]);
        c.code(&outs[i].1, 0);
        let lj = disc("solo-rn");
        c.ok(lj["run"]["steps"][0]["args"] == json!("--host WS1-RN"), format!("step args {}", lj["run"]["steps"][0]["args"]));
        c.ok(
            lj["run"]["env"]["WTL_HOSTNAME"] == json!("WS1-RN") && lj["run"]["env"]["WTL_HOST_WS1"] == json!("WS1-RN"),
            format!("env {}", lj["run"]["env"]),
        );
        let res = std::fs::canonicalize(st.join("last")).unwrap_or_default();
        let rj: Value = serde_json::from_slice(&std::fs::read(res.join("result.json")).unwrap_or_default()).unwrap_or(Value::Null);
        c.ok(rj["hostnames"] == json!({ "WS1": "WS1-RN" }), format!("result.json hostnames {}", rj["hostnames"]));
        let i = run(cx, outs, &["stop", "--lab", "solo-rn"], &[]);
        c.code(&outs[i].1, 0);
        // the source keeps its own name
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &[]);
        c.code(&outs[i].1, 0);
        let lj = disc("solo");
        c.ok(lj["run"]["steps"][0]["args"] == json!("--host WS1"), format!("source step args {}", lj["run"]["steps"][0]["args"]));
        let i = run(cx, outs, &["stop", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);

        // a copy of a renamed copy keeps its names and needs no rename; it sits on the original
        let i = run(cx, outs, &["copy-thin", "--lab", "solo-rn", "--name", "solo-rn-c"], &[]);
        c.code(&outs[i].1, 0);
        c.lacks(&outs[i].1, "renaming the machines");
        c.ok(env_json("solo-rn-c")["hostnames"] == json!({ "WS1": "WS1-RN" }), format!("copy {}", env_json("solo-rn-c")));
        c.ok(env_json("solo-rn-c").get("rename_state").is_none(), format!("the copy renamed nothing itself {}", env_json("solo-rn-c")));
        c.backing(&cx.state("solo-rn-c").join("WS1-0.qcow2"), &cx.state("solo").join("WS1-0.qcow2"));
        // a renamed copy can be renamed again (from its current names)
        let i = run(cx, outs, &["copy-thin", "--lab", "solo-rn", "--name", "solo-rn-x", "--rename-machine", "WS1=X1"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "=== renaming the machines of lab solo-rn-x: WS1-RN -> X1 ===");
        c.has(o, "WS1: WTL LAB_RENAMED machine=WS1 from=WS1-RN to=X1");
        c.ok(env_json("solo-rn-x")["hostnames"] == json!({ "WS1": "X1" }), format!("renamed again {}", env_json("solo-rn-x")));
        c.backing(&cx.state("solo-rn-x").join("WS1-0.qcow2"), &cx.state("solo").join("WS1-0.qcow2"));
        c.ok(env_json("solo-rn")["hostnames"] == json!({ "WS1": "WS1-RN" }), "the source copy keeps its names");
        // rebuild is for originals: on a copy it is an error, and it is left alone
        let i = run(cx, outs, &["rebuild", "--lab", "solo-rn-c"], &[]);
        c.ok(outs[i].1.code != 0, "rebuild of a thin copy fails");
        c.has(&outs[i].1, "thin copy");
        c.file(&cx.state("solo-rn-c").join("WS1-0.qcow2"));
        for e in ["solo-rn-c", "solo-rn-x", "solo-rn"] {
            let i = run(cx, outs, &["delete", "--lab", e], &[]);
            c.code(&outs[i].1, 0);
            c.no_file(&cx.state(e));
        }
        c.ok(cx.live_fakes().is_empty(), format!("nothing left running: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "renames: a failed --rename-machine leaves the copy running and failed; reset restores the source names", &|cx, c, outs| {
        let env_json = |name: &str| -> Value {
            serde_json::from_slice(&std::fs::read(cx.state(name).join("env.json")).unwrap_or_default()).unwrap_or(Value::Null)
        };
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let i =
            run(cx, outs, &["copy-thin", "--lab", "solo", "--name", "solo-bad", "--rename-machine", "WS1=WS1-BAD"], &[("FAKE_RENAME_FAIL", "1")]);
        let o = &outs[i].1;
        c.ok(o.code != 0, format!("a failed rename fails copy-thin (exit {})", o.code));
        c.has(o, "renaming the machines of lab solo-bad failed");
        c.has(o, "wtl reset --lab solo-bad");
        c.ok(o.stdout.trim().is_empty(), format!("no name on stdout: {:?}", o.stdout));
        let ej = env_json("solo-bad");
        c.ok(ej["rename_state"] == json!("failed") && ej["hostnames"] == json!({ "WS1": "WS1-BAD" }), format!("{}", ej));
        c.ok(cx.live_fakes().len() == 1, format!("the copy keeps running for a look: {:?}", cx.live_fakes()));
        // status and exec work on it (the guest takes commands after a failed rename, for a look)
        let i = run(cx, outs, &["status", "--lab", "solo-bad"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "renamed (failed): WS1 -> WS1-BAD");
        let i = run(cx, outs, &["exec", "--lab", "solo-bad", "--run", "ipconfig", "--timeout", "1m"], &[]);
        c.code(&outs[i].1, 0);
        // everything that would keep or copy its state refuses
        let i = run(cx, outs, &["save", "--lab", "solo-bad"], &[]);
        c.ok(outs[i].1.code != 0, "save refuses");
        c.has(&outs[i].1, "rename failed");
        let i = run(cx, outs, &["copy-thin", "--lab", "solo-bad", "--name", "solo-bad2"], &[]);
        c.ok(outs[i].1.code != 0, "copy-thin refuses");
        c.has(&outs[i].1, "rename failed");
        c.ok(!cx.state("solo-bad2").exists(), "no copy of a failed rename");
        let conf = cx.cfg(
            "bad-run.json",
            "{ \"lab\": \"solo\", \"mount\": { \"X\": \"../app\" }, \"steps\": [ { \"as\": \"system\", \"run\": \"X:/setup.bat\" } ] }\n",
        );
        let i = run(cx, outs, &["test", "--config", &conf, "--lab", "solo-bad"], &[]);
        c.ok(outs[i].1.code != 0, "test refuses");
        c.has(&outs[i].1, "rename failed");
        let i = run(cx, outs, &["test", "--config", &conf, "--lab", "solo-bad", "--throwaway"], &[]);
        c.ok(outs[i].1.code != 0, "test --throwaway refuses");
        c.has(&outs[i].1, "rename failed");
        let i = run(cx, outs, &["set", "--lab", "solo-bad", "--note", "x"], &[]);
        c.ok(outs[i].1.code != 0, "set refuses");
        c.has(&outs[i].1, "rename failed");
        c.ok(cx.live_fakes().len() == 1, format!("the refusals left it running: {:?}", cx.live_fakes()));
        // reset: powered off, back to the source's state and names
        let i = run(cx, outs, &["reset", "--lab", "solo-bad"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(cx.live_fakes().is_empty(), format!("reset powered it off: {:?}", cx.live_fakes()));
        let ej = env_json("solo-bad");
        c.ok(
            ej.get("rename_state").is_none()
                && ej.get("renamed").is_none()
                && ej.get("rename_from").is_none()
                && ej["hostnames"].get("WS1").is_none_or(|h| *h == json!("WS1")),
            format!("after reset {}", ej),
        );
        c.no_file(&cx.state("solo-bad").join("WS1.qcow2"));
        let saved = disk_content(&cx.state("solo-bad").join("WS1-0.qcow2"));
        c.ok(!saved.values().any(|v| v.contains("solo-bad")), format!("the failed rename boot is not in the saved disk: {:?}", saved));
        // it is an ordinary copy of solo now
        let i = run(cx, outs, &["status", "--lab", "solo-bad"], &[]);
        c.lacks(&outs[i].1, "WS1-BAD");
        let i = run(cx, outs, &["start", "--lab", "solo-bad"], &[]);
        c.code(&outs[i].1, 0);
        let iso = IsoReader::open(&cx.state("solo-bad").join("WS1.iso"), true).unwrap();
        let lj: Value = serde_json::from_slice(iso.read("LAB/lab.json").unwrap()).unwrap();
        c.ok(s(&lj, "hostname") == "WS1" || s(&lj, "hostname").is_empty(), format!("start disc hostname {}", lj["hostname"]));
        let i = run(cx, outs, &["stop", "--lab", "solo-bad"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["delete", "--lab", "solo-bad"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(cx.live_fakes().is_empty(), format!("nothing left running: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "renames: a failed --rename-machine can be stopped and deleted", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let i =
            run(cx, outs, &["copy-thin", "--lab", "solo", "--name", "solo-bad3", "--rename-machine", "WS1=WS1-B3"], &[("FAKE_RENAME_FAIL", "1")]);
        c.ok(outs[i].1.code != 0, "the rename fails");
        let i = run(cx, outs, &["stop", "--lab", "solo-bad3"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(cx.live_fakes().is_empty(), format!("stopped: {:?}", cx.live_fakes()));
        let i = run(cx, outs, &["delete", "--lab", "solo-bad3"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(!cx.state("solo-bad3").exists(), "deleted");
    });

    scenario(&mut cx, "renames: test --throwaway in a renamed copy: results kept with the copy, ${WTL_HOST_*} its names", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["copy-thin", "--lab", "solo", "--name", "solo-hz", "--rename-machine", "WS1=WS1-HZ"], &[]);
        c.code(&outs[i].1, 0);
        let conf = cx.cfg(
            "hz-run.json",
            "{ \"lab\": \"solo\", \"mount\": { \"X\": \"../app\" }, \"steps\": [ { \"as\": \"system\", \"run\": \"X:/setup.bat\", \"args\": \"--host ${WTL_HOST_WS1}\" } ] }\n",
        );
        let i = run(cx, outs, &["test", "--config", &conf, "--lab", "solo-hz", "--throwaway"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.ok(cx.live_fakes().is_empty(), format!("the throwaway is gone: {:?}", cx.live_fakes()));
        let runs: Vec<PathBuf> = std::fs::read_dir(cx.state("solo-hz").join("runs/test"))
            .map(|rd| rd.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        c.ok(runs.len() == 1, format!("one test run kept with solo-hz: {:?}", runs));
        let rj: Value = runs
            .first()
            .and_then(|r| std::fs::read(r.join("result.json")).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null);
        c.ok(rj["hostnames"] == json!({ "WS1": "WS1-HZ" }) && rj["status"] == json!("ok"), format!("result.json {}", rj));
        // the copy itself is untouched: saved state only, off
        c.no_file(&cx.state("solo-hz").join("WS1.qcow2"));
        let tmp_left: Vec<String> = std::fs::read_dir(cx.root.join("labs/state/+wtl/tmp"))
            .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        c.ok(tmp_left.is_empty(), format!("no throwaway folder left: {:?}", tmp_left));
        let i = run(cx, outs, &["delete", "--lab", "solo-hz"], &[]);
        c.code(&outs[i].1, 0);
    });

    scenario(&mut cx, "renames: AD lab with a CA: tiers, CA reinstall plan, DNS cleanup, member-only rename", &|cx, c, outs| {
        let env_json = |name: &str| -> Value {
            serde_json::from_slice(&std::fs::read(cx.state(name).join("env.json")).unwrap_or_default()).unwrap_or(Value::Null)
        };
        let i = run(cx, outs, &["build", "--lab", "roles"], &[]);
        c.code(&outs[i].1, 0);
        // the DC first, then the CA host, then the member; each part right
        let i = run(
            cx,
            outs,
            &["copy-thin", "--lab", "roles", "--name", "roles-x1", "--rename-machine", "DC=DC-X1,CA=CA-X1", "--rename-machine", "CL=CL-X1"],
            &[],
        );
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "DC -> DC-X1, CA -> CA-X1, CL -> CL-X1");
        c.has(o, "CA hosts the CA PKI-ROOT-CA: it is reinstalled under its new name");
        c.has(o, "rename plan machine=DC from=DC to=DC-X1 ca=0 admin=0 dhcp=1 iis= reenroll=0 reenroll_user=0 ca_name=PKI-ROOT-CA peers=CA>CA-X1,CL>CL-X1");
        c.has(o, "rename plan machine=CA from=CA to=CA-X1 ca=1 admin=1 dhcp=0 iis=C:\\inetpub\\wwwroot reenroll=0 reenroll_user=0");
        c.has(o, "rename plan machine=CL from=CL to=CL-X1 ca=0 admin=0 dhcp=0 iis= reenroll=1 reenroll_user=1");
        c.has(o, "DC: WTL LAB_DNS_CLEAN removed=CA,CL,DC");
        let start = o.text.find("=== renaming the machines").unwrap_or(0);
        let pos = |needle: &str| o.text[start..].find(needle).unwrap_or(usize::MAX);
        c.ok(
            pos("DC: WTL LAB_RENAMED") < pos("CA started") && pos("CA: WTL LAB_RENAMED") < pos("CL started"),
            "tiers: the DC renamed before the CA boots, the CA before the member",
        );
        c.ok(
            env_json("roles-x1")["hostnames"] == json!({ "DC": "DC-X1", "CA": "CA-X1", "CL": "CL-X1" })
                && env_json("roles-x1")["rename_state"] == json!("done"),
            format!("env.json {}", env_json("roles-x1")),
        );
        for vm in ["DC", "CA", "CL"] {
            c.no_file(&cx.state("roles-x1").join(format!("{}.qcow2", vm)));
            c.file(&cx.state("roles-x1").join(format!("{}.clean", vm)));
            c.backing(&cx.state("roles-x1").join(format!("{}-0.qcow2", vm)), &cx.state("roles").join(format!("{}-0.qcow2", vm)));
        }
        c.ok(cx.live_fakes().is_empty(), format!("the renamed copy is off: {:?}", cx.live_fakes()));
        // the renamed AD copy starts on its saved state: no rename asked, the DC comes up ready
        let i = run(cx, outs, &["start", "--lab", "roles-x1"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.lacks(o, "rename plan");
        c.lacks(o, "LAB_RENAMED");
        // the DC was built: it boots straight to ready (its phase is on its disk)
        c.has(o, "WTL LAB_START role=dc machine=DC phase=ready");
        c.lacks(o, "phase=new");
        let i = run(cx, outs, &["stop", "--lab", "roles-x1"], &[]);
        c.code(&outs[i].1, 0);
        // only the member: the CA keeps its name (no reinstall), the member still re-enrolls
        let i = run(cx, outs, &["copy-thin", "--lab", "roles", "--name", "roles-x2", "--rename-machine", "CL=CL-X2"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.lacks(o, "is reinstalled under its new name");
        c.has(o, "rename plan machine=CL from=CL to=CL-X2 ca=0 admin=0 dhcp=0 iis= reenroll=1 reenroll_user=0");
        c.has(o, "peers=CL>CL-X2");
        c.ok(env_json("roles-x2")["hostnames"] == json!({ "CL": "CL-X2" }), format!("env.json {}", env_json("roles-x2")));
        for e in ["roles-x1", "roles-x2"] {
            let i = run(cx, outs, &["delete", "--lab", e], &[]);
            c.code(&outs[i].1, 0);
        }
        c.ok(cx.live_fakes().is_empty(), format!("nothing left running: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "renames: the 0.8.0 --new --rename forms still work and print their copy-thin --rename-machine", &|cx, c, outs| {
        let env_json = |name: &str| -> Value {
            serde_json::from_slice(&std::fs::read(cx.state(name).join("env.json")).unwrap_or_default()).unwrap_or(Value::Null)
        };
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        // bad names fail before anything is made
        let i = run(cx, outs, &["up", "solo", "--new", "--rename", "NOPE"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "has no machine NOPE");
        let i = run(cx, outs, &["up", "solo", "--new", "--name", "averyverylongname", "--rename", "WS1"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "characters (Windows allows 15)");
        c.ok(!cx.state("solo-averyverylongname").exists(), "nothing made for a bad name");
        let i = run(cx, outs, &["up", "solo", "--rename", "WS1"], &[]);
        c.code(&outs[i].1, 2); // --rename needs --new
        // `all`: every machine KEY-<name>; the deprecation line names the exact new form
        let i = run(cx, outs, &["up", "solo", "--new", "--name", "rn", "--rename", "all"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "deprecated, use: wtl build --lab solo && wtl copy-thin --lab solo --name solo-rn --expires never --rename-machine WS1=WS1-RN && wtl start --lab solo-rn");
        c.has(o, "=== renaming the machines of lab solo-rn: WS1 -> WS1-RN ===");
        let ej = env_json("solo-rn");
        c.ok(ej["hostnames"] == json!({ "WS1": "WS1-RN" }) && ej["rename_state"] == json!("done") && ej["expires"] == json!("never"), format!("env.json {}", ej));
        c.ok(cx.live_fakes().len() == 1, format!("up --new starts the renamed copy: {:?}", cx.live_fakes()));
        let i = run(cx, outs, &["rm", "solo-rn"], &[]);
        c.code(&outs[i].1, 0);
        // run --new --rename --rm: the steps see the new names, the results go to the source
        let conf = cx.cfg(
            "legacy-hosts-run.json",
            "{ \"lab\": \"solo\", \"mount\": { \"X\": \"../app\" }, \"steps\": [ { \"as\": \"system\", \"run\": \"X:/setup.bat\", \"args\": \"--host ${WTL_HOST_WS1}\" } ] }\n",
        );
        let i = run(cx, outs, &["run", &conf, "--new", "--rename", "WS1", "--rm"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        // the copy's name is picked before the line is printed, and the rename resolved with it
        let line = o.text.lines().find(|l| l.starts_with("wtl: deprecated, use: ")).unwrap_or("").to_string();
        let made = line.split("--name ").nth(1).and_then(|r| r.split(' ').next()).unwrap_or("").to_string();
        let suffix = made.strip_prefix("solo-").unwrap_or("").to_ascii_uppercase();
        c.ok(
            !suffix.is_empty()
                && line.contains(&format!("wtl copy-thin --lab solo --name {} --expires never --rename-machine WS1=WS1-{} && wtl test --config ", made, suffix)),
            format!("deprecation line {:?}", line),
        );
        c.has(o, "results kept: ");
        let kept = o.text.lines().find_map(|l| l.split("results kept: ").nth(1)).unwrap_or("").trim().to_string();
        let rj: Value =
            serde_json::from_slice(&std::fs::read(Path::new(&kept).join("result.json")).unwrap_or_default()).unwrap_or(Value::Null);
        let env = s(&rj, "environment").to_string();
        c.ok(kept.contains("/solo/runs/") && env.starts_with("solo-") && !cx.state(&env).exists(), format!("kept {} env {}", kept, env));
        c.ok(
            rj["hostnames"]["WS1"].as_str().is_some_and(|h| h.starts_with("WS1-") && h != "WS1"),
            format!("hostnames {}", rj["hostnames"]),
        );
        c.ok(cx.live_fakes().is_empty(), format!("nothing left running: {:?}", cx.live_fakes()));
    });
}
