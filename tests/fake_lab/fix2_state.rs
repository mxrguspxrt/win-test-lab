// Scenarios included into main() of tests/fake_lab.rs; they run in file order.
//
// Second-round fixes in the saved-state engine and the legacy `up`: a rename whose save was
// cut off after its journal keeps the new names, a journal replayed after the device number
// changed, the refusals of a delete of a running lab whose lab file is gone, and the time
// limits of `wtl up`. Each scenario has its own lab files (labs/f2s-*.json).
{
    // ---------------------------------------------------------------- helpers

    /// Write labs/NAME.json: one workgroup machine PC on 2019.
    fn f2s_lab(cx: &Ctx, name: &str) {
        std::fs::write(
            cx.root.join(format!("labs/{}.json", name)),
            r#"{ "machines": { "PC": { "os": "2019", "logon": "tester" } }, "users": { "tester": { "password": "Test!2026" } } }
"#,
        )
        .unwrap();
    }

    fn f2s_json(p: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(p).unwrap_or_default()).unwrap_or(Value::Null)
    }

    fn f2s_wait(secs: u64, f: &dyn Fn() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        f()
    }

    /// The pids in "(kill 123 456)" of a refusal.
    fn f2s_kill_pids(text: &str) -> Vec<u32> {
        let Some(at) = text.find("(kill ") else { return Vec::new() };
        let rest = &text[at + 6..];
        rest[..rest.find(')').unwrap_or(rest.len())].split_whitespace().filter_map(|p| p.parse().ok()).collect()
    }

    /// End PIDS as a user would (`kill PID`: SIGTERM) and wait until they are gone.
    fn f2s_kill(pids: &[u32]) -> bool {
        for p in pids {
            let _ = Command::new("kill").arg(p.to_string()).status();
        }
        f2s_wait(10, &|| pids.iter().all(|p| !wtl::sys::pid_alive(*p)))
    }

    /// A run file for lab LAB with time limit MIN minutes.
    fn f2s_run(cx: &Ctx, name: &str, lab: &str, min: u32) -> String {
        cx.cfg(
            name,
            &format!(
                "{{ \"lab\": \"{}\", \"timeout_min\": {}, \"mount\": {{ \"X\": \"../app\" }}, \"steps\": [ {{ \"as\": \"system\", \"run\": \"X:/setup.bat\" }} ] }}\n",
                lab, min
            ),
        )
    }

    // ---------------------------------------------------------------- r2-state#0

    scenario(&mut cx, "fix2 state#0: a rename killed after its save's journal keeps the new names (reset finishes it)", &|cx, c, outs| {
        f2s_lab(cx, "f2s-rn");
        let i = run(cx, outs, &["build", "--lab", "f2s-rn"], &[]);
        c.code(&outs[i].1, 0);
        let st = cx.state("f2s-rn-c");
        let jp = cx.root.join("labs/state/+wtl/journal/f2s-rn-c.json");
        // killed in the rename's save, after the renamed disk was swapped in
        let i = run(
            cx,
            outs,
            &["copy-thin", "--lab", "f2s-rn", "--name", "f2s-rn-c", "--rename-machine", "PC=F2SRNC"],
            &[("WTL_TEST_CRASH_AT", "save:swapped-PC")],
        );
        c.code(&outs[i].1, 99);
        let ej = f2s_json(&st.join("env.json"));
        c.ok(ej["rename_state"] == json!("pending") && ej["hostnames"]["PC"] == json!("F2SRNC"), format!("env.json {}", ej));
        c.file(&jp);
        let renamed_disk = disk_content(&st.join("PC-0.qcow2"));
        let i = run(cx, outs, &["reset", "--lab", "f2s-rn-c"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "lab f2s-rn-c: finishing its save that was interrupted");
        c.no_file(&jp);
        let ej = f2s_json(&st.join("env.json"));
        c.ok(
            ej["rename_state"] == json!("done")
                && ej["hostnames"]["PC"] == json!("F2SRNC")
                && ej["renamed"]["PC"] == json!("F2SRNC")
                && ej.get("rename_from").is_none(),
            format!("the copy keeps the new names its saved disk holds: env.json {}", ej),
        );
        c.ok(disk_content(&st.join("PC-0.qcow2")) == renamed_disk, "the saved disk is the renamed one");
        // usable again: save (refused while pending) works
        let i = run(cx, outs, &["save", "--lab", "f2s-rn-c"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "nothing to save");

        // finished by any command, not only reset: a copy-thin killed the same way, then start
        let st2 = cx.state("f2s-rn-d");
        let i = run(
            cx,
            outs,
            &["copy-thin", "--lab", "f2s-rn", "--name", "f2s-rn-d", "--rename-machine", "PC=F2SRND"],
            &[("WTL_TEST_CRASH_AT", "save:swapped-PC")],
        );
        c.code(&outs[i].1, 99);
        let i = run(cx, outs, &["start", "--lab", "f2s-rn-d"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "finishing its save that was interrupted");
        let ej = f2s_json(&st2.join("env.json"));
        c.ok(ej["rename_state"] == json!("done") && ej["hostnames"]["PC"] == json!("F2SRND"), format!("env.json {}", ej));
        let i = run(cx, outs, &["stop", "--lab", "f2s-rn-d", "--kill"], &[]);
        c.code(&outs[i].1, 0);

        // killed before its save wrote the journal: the saved disk is the source's, and reset
        // goes back to the source's names as before
        let st3 = cx.state("f2s-rn-e");
        let i = run(
            cx,
            outs,
            &["copy-thin", "--lab", "f2s-rn", "--name", "f2s-rn-e", "--rename-machine", "PC=F2SRNE"],
            &[("WTL_TEST_CRASH_AT", "save:staged")],
        );
        c.code(&outs[i].1, 99);
        let i = run(cx, outs, &["reset", "--lab", "f2s-rn-e"], &[]);
        c.code(&outs[i].1, 0);
        let ej = f2s_json(&st3.join("env.json"));
        c.ok(
            ej.get("rename_state").is_none() && ej["hostnames"].get("PC").is_none_or(|h| h == "PC") && ej.get("rename_from").is_none(),
            format!("a rename whose save never committed goes back to the source's names: env.json {}", ej),
        );
        let i = run(cx, outs, &["delete", "--lab", "f2s-rn", "--delete-copies"], &[]);
        c.code(&outs[i].1, 0);
    });

    // ---------------------------------------------------------------- r2-state#1

    scenario(&mut cx, "fix2 state#1: a save's journal is finished after a reboot gave its file system another device number", &|cx, c, outs| {
        f2s_lab(cx, "f2s-dev");
        let st = cx.state("f2s-dev");
        let jp = cx.root.join("labs/state/+wtl/journal/f2s-dev.json");
        let i = run(cx, outs, &["build", "--lab", "f2s-dev"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["start", "--lab", "f2s-dev"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["stop", "--lab", "f2s-dev"], &[]);
        c.code(&outs[i].1, 0);
        let want = disk_content(&st.join("PC.qcow2"));
        let i = run(cx, outs, &["save", "--lab", "f2s-dev"], &[("WTL_TEST_CRASH_AT", "save:swapped-PC")]);
        c.code(&outs[i].1, 99);
        // the reboot: the same files, another st_dev (btrfs subvolumes, NFS, overlayfs)
        let mut j = f2s_json(&jp);
        let dev = j["machines"][0]["staged_disk_stamp"]["dev"].as_u64();
        c.ok(dev.is_some(), format!("the journal has a stamp: {}", j));
        j["machines"][0]["staged_disk_stamp"]["dev"] = json!(dev.unwrap_or(0) + 1);
        if let Some(d) = j["machines"][0]["staged_vars_stamp"]["dev"].as_u64() {
            j["machines"][0]["staged_vars_stamp"]["dev"] = json!(d + 1);
        }
        std::fs::write(&jp, serde_json::to_vec_pretty(&j).unwrap()).unwrap();
        let i = run(cx, outs, &["stop", "--lab", "f2s-dev"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "lab f2s-dev: finishing its save that was interrupted");
        c.lacks(o, "a file it merged is lost");
        c.no_file(&jp);
        c.ok(disk_content(&st.join("PC-0.qcow2")) == want, "rolled forward: the saved disk has the unsaved changes");
        c.no_file(&st.join("PC.qcow2"));
        let i = run(cx, outs, &["delete", "--lab", "f2s-dev"], &[]);
        c.code(&outs[i].1, 0);
    });

    // ---------------------------------------------------------------- r2-state#2, r2-cli-runner-guest#0

    scenario(&mut cx, "fix2 state#2: delete of a running original whose lab file is gone names the QEMU to end; that works", &|cx, c, outs| {
        f2s_lab(cx, "f2s-oa");
        let i = run(cx, outs, &["build", "--lab", "f2s-oa"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["start", "--lab", "f2s-oa"], &[]);
        c.code(&outs[i].1, 0);
        let lf = cx.root.join("labs/f2s-oa.json");
        let moved = cx.root.join("labs/f2s-oa.json.moved");
        std::fs::rename(&lf, &moved).unwrap();
        let i = run(cx, outs, &["delete", "--lab", "f2s-oa"], &[]);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, &format!("lab f2s-oa: its lab file {} is gone", lf.display()));
        c.has(o, "lab f2s-oa is running (PC), and wtl stop cannot open it (above). End its QEMU first (kill ");
        c.has(o, "then run wtl delete --lab f2s-oa again");
        c.lacks(o, "lab file  and");
        c.lacks(o, "deleting what is left");
        c.file(&cx.state("f2s-oa").join("0-state.json"));
        // following it: end the QEMU named, delete again
        let pids = f2s_kill_pids(&o.text);
        c.ok(!pids.is_empty(), format!("the refusal names the pids: {}", o.text));
        c.ok(f2s_kill(&pids), format!("the named QEMU ended: {:?}", cx.live_fakes()));
        let i = run(cx, outs, &["delete", "--lab", "f2s-oa"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "lab f2s-oa: deleting what is left of it");
        c.no_file(&cx.state("f2s-oa"));
        let _ = std::fs::remove_file(&moved);
    });

    scenario(&mut cx, "fix2 cli#0: --delete-copies of an orphan whose copy runs names the copy's QEMU to end; that works", &|cx, c, outs| {
        f2s_lab(cx, "f2s-ob");
        let i = run(cx, outs, &["build", "--lab", "f2s-ob"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["copy-thin", "--lab", "f2s-ob", "--name", "f2s-ob-c"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["start", "--lab", "f2s-ob-c"], &[]);
        c.code(&outs[i].1, 0);
        let lf = cx.root.join("labs/f2s-ob.json");
        let moved = cx.root.join("labs/f2s-ob.json.moved");
        std::fs::rename(&lf, &moved).unwrap();
        let i = run(cx, outs, &["delete", "--lab", "f2s-ob", "--delete-copies"], &[]);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, "--delete-copies: a copy is still running (f2s-ob-c); stop it first (wtl stop --lab NAME), or end its QEMU (kill ");
        c.lacks(o, "deleting what is left");
        c.file(&cx.state("f2s-ob-c").join("env.json"));
        let pids = f2s_kill_pids(&o.text);
        c.ok(!pids.is_empty(), format!("the refusal names the pids: {}", o.text));
        // wtl stop cannot open the copy: the pids are the way out
        let i = run(cx, outs, &["stop", "--lab", "f2s-ob-c"], &[]);
        c.code(&outs[i].1, 2);
        c.ok(f2s_kill(&pids), format!("the named QEMU ended: {:?}", cx.live_fakes()));
        let i = run(cx, outs, &["delete", "--lab", "f2s-ob", "--delete-copies"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "deleted thin copy f2s-ob-c");
        c.no_file(&cx.state("f2s-ob-c"));
        c.no_file(&cx.state("f2s-ob"));
        // a running orphan copy itself: the same advice, with its pid
        f2s_lab(cx, "f2s-ob");
        let _ = std::fs::remove_file(&moved);
        let i = run(cx, outs, &["build", "--lab", "f2s-ob"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["copy-thin", "--lab", "f2s-ob", "--name", "f2s-ob-d"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["start", "--lab", "f2s-ob-d"], &[]);
        c.code(&outs[i].1, 0);
        std::fs::rename(&lf, &moved).unwrap();
        let i = run(cx, outs, &["delete", "--lab", "f2s-ob-d"], &[]);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, "lab f2s-ob-d is running (PC), and wtl stop cannot open it (above). End its QEMU first (kill ");
        let pids = f2s_kill_pids(&o.text);
        c.ok(!pids.is_empty() && f2s_kill(&pids), format!("the named QEMU ended: {:?} {:?}", pids, cx.live_fakes()));
        let i = run(cx, outs, &["delete", "--lab", "f2s-ob-d"], &[]);
        c.code(&outs[i].1, 0);
        c.no_file(&cx.state("f2s-ob-d"));
        std::fs::rename(&moved, &lf).unwrap();
        let i = run(cx, outs, &["delete", "--lab", "f2s-ob"], &[]);
        c.code(&outs[i].1, 0);
    });

    // ---------------------------------------------------------------- r2-cli-runner-guest#1

    scenario(&mut cx, "fix2 cli#1: the line wtl up prints carries the time limit its start gets", &|cx, c, outs| {
        // (the build's own limit, which the fake cannot show, is checked in lab.rs's unit tests)
        f2s_lab(cx, "f2s-up");
        // up LAB: 0.8.0's 120 minutes, and the printed wtl start says so
        let i = run(cx, outs, &["up", "f2s-up"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "wtl: deprecated, use: wtl build --lab f2s-up && wtl reset --lab f2s-up && wtl start --lab f2s-up --timeout 2h\n");
        // up CONFIG: the run file's timeout_min
        let conf = f2s_run(cx, "f2s-up-run45.json", "f2s-up", 45);
        let i = run(cx, outs, &["up", &conf], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, " --timeout 45m\n");
        // --timeout-min: as given, once
        let i = run(cx, outs, &["up", "f2s-up", "--timeout-min", "90"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "&& wtl start --lab f2s-up --timeout 90m\n");
        let i = run(cx, outs, &["stop", "--lab", "f2s-up", "--kill"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["delete", "--lab", "f2s-up"], &[]);
        c.code(&outs[i].1, 0);
    });
}
