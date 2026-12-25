// Scenarios included into main() of tests/fake_lab.rs; they run in file order.
{
    scenario(&mut cx, "thin copies: copy-thin --name, start, list, status, test in a copy, copy of a copy, delete, rebuild --delete-copies", &|cx, c, outs| {
        let env_json = |name: &str| -> Value {
            serde_json::from_slice(&std::fs::read(cx.state(name).join("env.json")).unwrap_or_default()).unwrap_or(Value::Null)
        };
        // the qcow2 chain of a disk is complete (every backing file is there)
        let chain_ok = |p: &Path| wtl::layers::chain(p).map(|ch| ch.missing.is_none()).unwrap_or(false);
        let boots_of = |p: &Path, vm_name: &str| disk_content(p).iter().filter(|(k, v)| k.starts_with("boot.") && v.starts_with(&format!("{} ", vm_name))).count();
        let solo_saved = cx.state("solo").join("WS1-0.qcow2");
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        // whatever an earlier scenario left in solo: back to its saved state
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        c.file(&solo_saved);
        c.no_file(&cx.state("solo").join("WS1.qcow2"));
        let solo_saved_before = std::fs::read(&solo_saved).unwrap_or_default();
        let solo_last = std::fs::read_link(cx.state("solo").join("last")).ok();

        // copy-thin --name: exactly that name, printed alone on stdout; when it expires on stderr
        let i = run(cx, outs, &["copy-thin", "--lab", "solo", "--name", "exp42", "--note", "first try: new installer"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.ok(o.stdout == "exp42\n", format!("copy-thin stdout {:?} (want only the name)", o.stdout));
        c.has(o, "lab exp42: a thin copy of solo (its saved state)");
        c.has(o, "lab exp42 expires after 30d without use");
        let ej = env_json("exp42");
        let id = s(&ej, "id").to_string();
        c.ok(
            ej["format"] == json!(2)
                && ej["lab"] == json!("solo")
                && ej["parent"] == json!("solo")
                && id.len() == 8
                && ej["note"] == json!("first try: new installer")
                && ej["expires"] == json!("30d")
                && !s(&ej, "last_used").is_empty()
                && ej.get("frozen").is_none_or(|f| f == "" || f.is_null()),
            format!("env.json {}", ej),
        );
        // flat on the original's saved disk, no frozen/ hard links; the source is untouched and
        // (it had none) still has no unsaved changes; the copy has none either
        c.backing(&cx.state("exp42").join("WS1-0.qcow2"), &solo_saved);
        c.no_file(&cx.state("solo").join("frozen"));
        c.no_file(&cx.state("exp42").join("frozen"));
        c.no_file(&cx.state("solo").join("WS1.qcow2"));
        c.no_file(&cx.state("exp42").join("WS1.qcow2"));
        c.ok(std::fs::read(&solo_saved).unwrap_or_default() == solo_saved_before, "solo's saved disk is unchanged by copy-thin");
        let zj: Value = serde_json::from_slice(&std::fs::read(cx.state("exp42").join("0-state.json")).unwrap_or_default()).unwrap_or(Value::Null);
        c.ok(zj["lab"] == json!("exp42") && zj["id"] == json!(id), format!("exp42's 0-state.json {}", zj));
        let tmp_left: Vec<String> = std::fs::read_dir(cx.root.join("labs/state/+wtl/tmp"))
            .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("copy-")).collect())
            .unwrap_or_default();
        c.ok(tmp_left.is_empty(), format!("staging folders left: {:?}", tmp_left));

        // start the copy: its VM is the copy's, on its own unsaved changes over its saved state
        let i = run(cx, outs, &["start", "--lab", "exp42"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "WS1 ready");
        c.has(o, "lab exp42 (a thin copy of solo)");
        let argv = std::fs::read_to_string(&cx.fake_log).unwrap_or_default();
        c.ok(argv.contains("lab-exp42-WS1"), "the VM is named after the copy");
        c.backing(&cx.state("exp42").join("WS1.qcow2"), &cx.state("exp42").join("WS1-0.qcow2"));
        c.ok(boots_of(&cx.state("exp42").join("WS1.qcow2"), "lab-exp42-WS1") == 1, format!("exp42's disk {:?}", disk_content(&cx.state("exp42").join("WS1.qcow2"))));
        c.ok(std::fs::read(&solo_saved).unwrap_or_default() == solo_saved_before, "solo's saved disk is unchanged by the copy's boot");
        // its control disc has no instance record (steps get who they are as variables)
        if let Ok(iso) = IsoReader::open(&cx.state("exp42").join("WS1.iso"), true) {
            let lj: Value = iso.read("LAB/lab.json").and_then(|b| serde_json::from_slice(b).ok()).unwrap_or(Value::Null);
            c.ok(lj["machine"] == json!("WS1") && lj.get("instance").is_none(), format!("start disc {}", lj));
        } else {
            c.ok(false, "exp42 has no control disc WS1.iso");
        }

        // the original runs next to it
        let i = run(cx, outs, &["start", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(cx.live_fakes().len() == 2, format!("solo + exp42 running: {:?}", cx.live_fakes()));
        // a random-named copy of the running original: copy-thin shuts it down first (it stays
        // off) and the copy gets its unsaved changes as its saved state; solo keeps them, unsaved
        let i = run(cx, outs, &["copy-thin", "--lab", "solo"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "lab solo is running: shutting it down first (copy-thin needs it stopped; it stays off)");
        let rnd = o.stdout.trim().to_string();
        c.ok(rnd.starts_with("solo-") && rnd.len() == 9 && !rnd.contains('\n'), format!("random copy name {:?}", rnd));
        c.has(o, &format!("lab {}: a thin copy of solo (with its unsaved changes, as its saved state)", rnd));
        c.ok(cx.live_fakes().len() == 1, format!("only exp42 still running: {:?}", cx.live_fakes()));
        let rnd_saved = cx.state(&rnd).join("WS1-0.qcow2");
        c.backing(&rnd_saved, &solo_saved);
        // what solo's start wrote (its overlay's own lines) is in the copy's saved state
        let solo_unsaved = lines_of(&fake_disk(&cx.state("solo").join("WS1.qcow2")).1);
        let rnd_has = disk_content(&rnd_saved);
        c.ok(
            !solo_unsaved.is_empty() && solo_unsaved.iter().all(|(k, v)| rnd_has.get(k) == Some(v)),
            format!("{}'s saved disk {:?} has solo's unsaved changes {:?}", rnd, rnd_has, solo_unsaved),
        );
        c.ok(boots_of(&rnd_saved, "lab-solo-WS1") == boots_of(&cx.state("solo").join("WS1.qcow2"), "lab-solo-WS1"), "the copy has solo's boots");
        c.file(&cx.state("solo").join("WS1.qcow2"));
        c.ok(solo_unsaved.keys().any(|k| k.starts_with("boot.")), "solo keeps its unsaved changes");
        c.ok(std::fs::read(&solo_saved).unwrap_or_default() == solo_saved_before, "solo's saved disk is unchanged");
        c.ok(env_json(&rnd)["id"] != json!(id), format!("{} has an id of its own", rnd));
        let i = run(cx, outs, &["start", "--lab", &rnd], &[]);
        c.code(&outs[i].1, 0);
        c.ok(cx.live_fakes().len() == 2, format!("exp42 + {} running: {:?}", rnd, cx.live_fakes()));

        // list: every lab, with its original and state
        let i = run(cx, outs, &["list"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        for needle in ["NAME", "ORIGINAL", "exp42", "first try: new installer", rnd.as_str()] {
            c.has(o, needle);
        }
        let row = |n: &str| o.stdout.lines().find(|l| l.split_whitespace().next() == Some(n)).unwrap_or("").to_string();
        let (r_exp, r_solo) = (row("exp42"), row("solo"));
        c.ok(r_exp.split_whitespace().nth(1) == Some("solo") && r_exp.contains("running"), format!("exp42 row {:?}", r_exp));
        c.ok(r_solo.split_whitespace().nth(1) == Some("-") && r_solo.contains(" off ") && r_solo.contains("unsaved"), format!("solo row {:?}", r_solo));
        let i = run(cx, outs, &["list", "--json"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        let rows: Value = serde_json::from_str(&o.stdout).unwrap_or(Value::Null);
        let jrow = |n: &str| rows.as_array().and_then(|a| a.iter().find(|r| r["name"] == json!(n))).cloned().unwrap_or(Value::Null);
        let (je, js) = (jrow("exp42"), jrow("solo"));
        for k in ["name", "original", "running", "unsaved", "clean", "size_bytes", "expires_at", "deletable_from", "eval_expires_at", "note"] {
            c.ok(je.get(k).is_some() && js.get(k).is_some(), format!("list --json lacks {:?}: {} / {}", k, je, js));
        }
        let want_exp = wtl::util::parse_duration("30d").ok().and_then(|d| chrono::Duration::from_std(d).ok()).and_then(|d| {
            chrono::DateTime::parse_from_rfc3339(s(&env_json("exp42"), "last_used")).ok().map(|t| (t.with_timezone(&chrono::Utc) + d).to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        });
        c.ok(
            je["original"] == json!("solo")
                && je["running"] == json!(true)
                && je["unsaved"] == json!(true)
                && je["clean"] == json!(false)
                && je["size_bytes"].as_u64().is_some_and(|b| b > 0)
                && je["expires_at"].as_str().is_some()
                && je["expires_at"].as_str().map(str::to_string) == want_exp
                && je["deletable_from"].is_null()
                && je["note"] == json!("first try: new installer"),
            format!("exp42 in list --json {} (expires_at want {:?})", je, want_exp),
        );
        c.ok(
            js["original"].is_null() && js["running"] == json!(false) && js["unsaved"] == json!(true) && js["clean"] == json!(true) && js["expires_at"].is_null(),
            format!("solo in list --json {}", js),
        );

        // status: one machine, a copy's identity and note; the original names its copies
        let i = run(cx, outs, &["status", "--lab", "exp42", "--on", "WS1"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, &format!("lab exp42 (a thin copy of solo; id {})", id));
        c.has(o, "note: first try: new installer");
        c.has(o, "expires ");
        let i = run(cx, outs, &["status", "--lab", "exp42", "--on", "NOPE"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "has no machine NOPE");
        let i = run(cx, outs, &["status", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "thin copies: ");
        c.has(&outs[i].1, "exp42");
        c.has(&outs[i].1, &rnd);
        let i = run(cx, outs, &["status", "--lab", "exp42", "--json"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        let sj: Value = serde_json::from_str(&o.stdout).unwrap_or(Value::Null);
        let m0 = sj["machines"].get(0).cloned().unwrap_or(Value::Null);
        c.ok(
            sj["name"] == json!("exp42")
                && sj["original"] == json!("solo")
                && sj["copied_from"] == json!("solo")
                && sj["running"] == json!(true)
                && sj["machines"].as_array().is_some_and(|a| a.len() == 1)
                && m0["key"] == json!("WS1")
                && m0["computer_name"] == json!("WS1")
                && m0["running"] == json!(true)
                && m0["vnc"].as_str().is_some_and(|v| !v.is_empty()),
            format!("status --json {}", sj),
        );
        let i = run(cx, outs, &["status", "--lab", "solo", "--json"], &[]);
        let sj: Value = serde_json::from_str(&outs[i].1.stdout).unwrap_or(Value::Null);
        c.ok(
            sj["copies"].as_array().is_some_and(|a| a.contains(&json!("exp42")) && a.contains(&json!(rnd.as_str())))
                && sj["machines"].get(0).is_some_and(|m| m["running"] == json!(false) && m["vnc"].is_null()),
            format!("solo status --json {}", sj),
        );

        // test in a copy: it runs, so it has unsaved changes; plain test refuses, --reset runs
        // there with the copy's identity
        let conf = cx.cfg(
            "copy-test.json",
            "{ \"lab\": \"solo\", \"mount\": { \"X\": \"../app\" }, \"steps\": [ { \"as\": \"system\", \"run\": \"X:/setup.bat\" } ] }\n",
        );
        let i = run(cx, outs, &["test", "--config", &conf, "--lab", "exp42"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "lab exp42 has unsaved changes (it is running)");
        let i = run(cx, outs, &["test", "--config", &conf, "--lab", "exp42", "--reset"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "ALL STEPS OK");
        c.has(o, "the lab stays on with the run's mounts");
        let res = std::fs::canonicalize(cx.state("exp42").join("last")).unwrap_or_default();
        c.ok(res.starts_with(std::fs::canonicalize(cx.state("exp42").join("runs/test")).unwrap_or_default()), format!("last test {}", res.display()));
        let rj: Value = serde_json::from_slice(&std::fs::read(res.join("result.json")).unwrap_or_default()).unwrap_or(Value::Null);
        c.ok(
            rj["lab"] == json!("solo") && rj["environment"] == json!("exp42") && rj["id"] == json!(id) && rj["status"] == json!("ok") && !s(&rj, "run_id").is_empty(),
            format!("result.json {} {} {} {} {}", rj["lab"], rj["environment"], rj["id"], rj["run_id"], rj["status"]),
        );
        c.ok(std::fs::read_link(cx.state("solo").join("last")).ok() == solo_last, "the copy's test results are not solo's");
        if let Ok(iso) = IsoReader::open(&cx.state("exp42").join("WS1.iso"), true) {
            let lj: Value = iso.read("LAB/lab.json").and_then(|b| serde_json::from_slice(b).ok()).unwrap_or(Value::Null);
            let env = &lj["run"]["env"];
            c.ok(
                env["WTL_ENVIRONMENT"] == json!("exp42") && env["WTL_ENVIRONMENT_ID"] == json!(id) && env["WTL_MACHINE"] == json!("WS1") && env["WTL_RUN_ID"] == rj["run_id"],
                format!("step env {}", env),
            );
        } else {
            c.ok(false, "exp42 has no control disc WS1.iso after the test");
        }
        let test_boot = boots_of(&cx.state("exp42").join("WS1.qcow2"), "lab-exp42-WS1");
        c.ok(test_boot == 1, format!("test --reset booted exp42 once from its saved state: {:?}", disk_content(&cx.state("exp42").join("WS1.qcow2"))));
        let steps_ran = disk_content(&cx.state("exp42").join("WS1.qcow2")).len();

        // a copy of a copy (stopping exp42 first): it sits flat on solo's saved disk too, with
        // exp42's state (its test included) as its saved state
        let i = run(cx, outs, &["copy-thin", "--lab", "exp42", "--name", "exp42-copy"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.ok(o.stdout == "exp42-copy\n", format!("copy-thin stdout {:?}", o.stdout));
        c.has(o, "lab exp42-copy: a thin copy of exp42, made on solo (with its unsaved changes, as its saved state)");
        let cj = env_json("exp42-copy");
        c.ok(cj["lab"] == json!("solo") && cj["parent"] == json!("exp42"), format!("copy env.json {}", cj));
        let copy_saved = cx.state("exp42-copy").join("WS1-0.qcow2");
        c.backing(&copy_saved, &solo_saved);
        c.ok(
            boots_of(&copy_saved, "lab-exp42-WS1") == 1 && disk_content(&copy_saved).len() >= steps_ran,
            format!("exp42-copy's saved disk has exp42's state: {:?}", disk_content(&copy_saved)),
        );
        c.no_file(&cx.state("exp42").join("frozen"));
        c.file(&cx.state("exp42").join("WS1.qcow2"));
        c.ok(cx.live_fakes().len() == 1, format!("exp42 stopped by copy-thin, {} runs: {:?}", rnd, cx.live_fakes()));
        // and a copy of that one: one level deep is no limit any more, still flat on solo
        let i = run(cx, outs, &["copy-thin", "--lab", "exp42-copy", "--name", "third", "--expires", "never"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab third never expires");
        c.backing(&cx.state("third").join("WS1-0.qcow2"), &solo_saved);
        c.ok(env_json("third")["parent"] == json!("exp42-copy") && env_json("third")["expires"] == json!("never"), format!("third env.json {}", env_json("third")));
        c.ok(boots_of(&cx.state("third").join("WS1-0.qcow2"), "lab-exp42-WS1") == 1, "third has exp42's state");

        // names in use are refused, nothing is overwritten
        for (name, msg) in [("exp42", "there is a lab exp42 already"), ("solo", "there is a lab solo already"), ("single-2022", "single-2022 is the name of a lab file"), ("bad/name", "a lab name is")] {
            let i = run(cx, outs, &["copy-thin", "--lab", "solo", "--name", name], &[]);
            c.code(&outs[i].1, 2);
            c.has(&outs[i].1, msg);
        }
        c.ok(env_json("exp42")["id"] == json!(id), "exp42 was not overwritten");
        // build refuses on a copy's name; rebuild a copy is an error
        let i = run(cx, outs, &["build", "--lab", "exp42"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "exp42 is a thin copy of solo");
        let i = run(cx, outs, &["rebuild", "--lab", "exp42-copy"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "exp42-copy is a thin copy: wtl rebuild makes a lab from its lab file again");
        c.has(&outs[i].1, "wtl delete --lab exp42-copy && wtl copy-thin --lab exp42 --name exp42-copy");

        // deleting a copy never affects another: exp42-copy and third do not read from exp42
        let i = run(cx, outs, &["delete", "--lab", "exp42"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab exp42 deleted");
        c.no_file(&cx.state("exp42"));
        c.ok(chain_ok(&copy_saved) && boots_of(&copy_saved, "lab-exp42-WS1") == 1, "exp42-copy still reads its state");
        c.ok(chain_ok(&cx.state("third").join("WS1-0.qcow2")), "third still reads its state");
        let i = run(cx, outs, &["start", "--lab", "third"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["stop", "--lab", "third"], &[]);
        c.code(&outs[i].1, 0);
        // a running copy is not deleted
        let i = run(cx, outs, &["delete", "--lab", &rnd], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, &format!("lab {} is running: wtl stop --lab {} first", rnd, rnd));

        // the original cannot go (nor be rebuilt) while copies read from it
        let copies_line = |o: &Out| {
            let t = &o.text;
            ["exp42-copy", "third", rnd.as_str()].iter().all(|n| t.contains(n)) && t.contains("lab solo has thin copies that read from it")
        };
        let i = run(cx, outs, &["delete", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 2);
        c.ok(copies_line(&outs[i].1), "delete lists solo's copies");
        let i = run(cx, outs, &["rebuild", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 2);
        c.ok(copies_line(&outs[i].1), "rebuild lists solo's copies");
        c.has(&outs[i].1, "add --delete-copies");
        // --delete-copies refuses while one runs
        let i = run(cx, outs, &["rebuild", "--lab", "solo", "--delete-copies"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, &format!("--delete-copies: a copy is still running ({})", rnd));
        c.file(&cx.state("third"));
        c.ok(std::fs::read(&solo_saved).unwrap_or_default() == solo_saved_before, "solo untouched by the refused rebuilds");
        let i = run(cx, outs, &["stop", "--lab", &rnd], &[]);
        c.code(&outs[i].1, 0);
        c.ok(cx.live_fakes().is_empty(), format!("nothing runs: {:?}", cx.live_fakes()));
        let i = run(cx, outs, &["rebuild", "--lab", "solo", "--delete-copies"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        for n in ["exp42-copy", "third", rnd.as_str()] {
            c.has(o, &format!("deleted thin copy {}", n));
            c.no_file(&cx.state(n));
        }
        c.has(o, "lab solo: deleted (its results stay); building it again");
        c.file(&solo_saved);
        c.no_file(&cx.state("solo").join("WS1.qcow2"));
        let i = run(cx, outs, &["list", "--json"], &[]);
        let rows: Value = serde_json::from_str(&outs[i].1.stdout).unwrap_or(Value::Null);
        let names: Vec<&str> = rows.as_array().map(|a| a.iter().filter_map(|r| r["name"].as_str()).collect()).unwrap_or_default();
        c.ok(names.iter().all(|n| !["exp42", "exp42-copy", "third", rnd.as_str()].contains(n)), format!("labs left: {:?}", names));
        c.ok(cx.live_fakes().is_empty(), format!("nothing left running: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "thin copies: an AD lab's copy gets its own LAN port and the UEFI variables", &|cx, c, outs| {
        let env_json = |name: &str| -> Value {
            serde_json::from_slice(&std::fs::read(cx.state(name).join("env.json")).unwrap_or_default()).unwrap_or(Value::Null)
        };
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["reset", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["copy-thin", "--lab", "tri", "--name", "tri-lan"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(outs[i].1.stdout == "tri-lan\n", format!("copy-thin stdout {:?}", outs[i].1.stdout));
        for vm in ["DC", "CL1", "CL2"] {
            c.backing(&cx.state("tri-lan").join(format!("{}-0.qcow2", vm)), &cx.state("tri").join(format!("{}-0.qcow2", vm)));
        }
        // the UEFI machine's variables come along (the source's current ones, else its saved ones)
        let src_vars = ["CL2-OVMF_VARS.fd", "CL2-0-OVMF_VARS.fd"].iter().map(|f| cx.state("tri").join(f)).find(|p| p.is_file());
        let want = src_vars.map(|p| std::fs::read(p).unwrap_or_default()).unwrap_or_default();
        c.ok(!want.is_empty(), "tri has CL2's UEFI variables");
        c.content(&cx.state("tri-lan").join("CL2-0-OVMF_VARS.fd"), &want);
        c.no_file(&cx.state("tri-lan").join("DC-0-OVMF_VARS.fd"));
        let i = run(cx, outs, &["start", "--lab", "tri-lan"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "DC ready");
        // the copy's CL2 boots on its own variables, not tri's
        c.file(&cx.state("tri-lan").join("CL2-OVMF_VARS.fd"));
        c.ok(
            std::fs::read_to_string(cx.state("tri-lan").join("CL2-OVMF_VARS.fd")).unwrap_or_default().contains("boot lab-tri-lan-CL2"),
            "tri-lan's CL2 booted on its own UEFI variables",
        );
        c.ok(
            std::fs::read(cx.state("tri").join("CL2-0-OVMF_VARS.fd")).map(|b| !String::from_utf8_lossy(&b).contains("lab-tri-lan")).unwrap_or(true),
            "tri's saved variables are not touched by the copy",
        );
        let argv = std::fs::read_to_string(&cx.fake_log).unwrap_or_default();
        let port_of = |vm: &str| -> String {
            let line = argv.lines().map(|l| l.replace('\u{1f}', " ")).rfind(|l| l.contains(vm)).unwrap_or_default();
            line.split("local.port=").nth(1).map(|r| r.chars().take_while(|ch| ch.is_ascii_digit()).collect()).unwrap_or_default()
        };
        let lab_port = serde_json::from_slice::<Value>(&std::fs::read(cx.root.join("labs/tri.json")).unwrap_or_default())
            .map(|v| v["network"]["lan_port"].to_string())
            .unwrap_or_default();
        let env_port = port_of("lab-tri-lan-DC ");
        c.ok(!env_port.is_empty() && env_port != lab_port, format!("tri port {:?}, tri-lan port {:?}", lab_port, env_port));
        c.ok(
            env_json("tri-lan")["lan_port"] == json!(env_port.parse::<u16>().unwrap_or(0)),
            format!("env.json lan_port {}", env_json("tri-lan")["lan_port"]),
        );
        let i = run(cx, outs, &["stop", "--lab", "tri-lan"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["delete", "--lab", "tri-lan"], &[]);
        c.code(&outs[i].1, 0);
        c.no_file(&cx.state("tri-lan"));
        c.ok(cx.live_fakes().is_empty(), format!("nothing left running: {:?}", cx.live_fakes()));
    });
}
