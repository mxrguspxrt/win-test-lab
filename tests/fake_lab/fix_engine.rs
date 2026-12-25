// Scenarios included into main() of tests/fake_lab.rs; they run in file order.
//
// Fixes in the saved-state engine: frozen/ folders kept by the link's identity, the sweep of a
// dead throwaway test, a rename that never finished, expiry under the copy's lock, a save whose
// staged disk is lost, deleting an orphan copy, and `build-image --replace` (the image lock, the
// labs on the image looked at again just before the swap, copies deleted before their originals,
// a swap that is crash-safe). Each scenario has its own lab files (labs/fe-*.json); the image
// scenarios use base image 2022, which no other scenario uses.
{
    // ---------------------------------------------------------------- helpers

    /// Write labs/NAME.json: one workgroup machine PC on OS.
    fn fe_lab(cx: &Ctx, name: &str, os: &str) {
        std::fs::write(
            cx.root.join(format!("labs/{}.json", name)),
            format!(
                r#"{{ "machines": {{ "PC": {{ "os": "{}", "logon": "tester" }} }}, "users": {{ "tester": {{ "password": "Test!2026" }} }} }}
"#,
                os
            ),
        )
        .unwrap();
    }

    fn fe_json(p: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(p).unwrap_or_default()).unwrap_or(Value::Null)
    }

    fn fe_wait(secs: u64, f: &dyn Fn() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        f()
    }

    /// Wait for a `wtl` started with spawn_lab: its exit code and output (a VM it left running
    /// keeps the pipes open: they are read for a moment after it ends, no more).
    fn fe_finish(mut child: std::process::Child) -> Out {
        let pump = |mut r: Box<dyn std::io::Read + Send>| {
            let buf = Arc::new(Mutex::new(Vec::new()));
            let b = buf.clone();
            let t = std::thread::spawn(move || {
                let mut chunk = [0u8; 4096];
                while let Ok(n) = r.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    b.lock().unwrap().extend_from_slice(&chunk[..n]);
                }
            });
            (buf, t)
        };
        let (out, t1) = pump(Box::new(child.stdout.take().unwrap()));
        let (err, t2) = pump(Box::new(child.stderr.take().unwrap()));
        let code = child.wait().map(|s| s.code().unwrap_or(-1)).unwrap_or(-1);
        let end = Instant::now() + Duration::from_secs(2);
        while !(t1.is_finished() && t2.is_finished()) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        let stdout = String::from_utf8_lossy(&out.lock().unwrap()).into_owned();
        let text = format!("{}{}", stdout, String::from_utf8_lossy(&err.lock().unwrap()));
        Out { code, text, stdout }
    }

    /// A process that just sleeps; with NAME its command line says it is the QEMU `-name NAME`
    /// (as the fake QEMU's does).
    fn fe_sleeper(name: Option<&str>) -> std::process::Child {
        let mut c = Command::new("sh");
        c.args(["-c", "sleep 60; true"]);
        if let Some(n) = name {
            c.args(["-name", n]);
        }
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
    }

    /// A pid no process has (one that just ended).
    fn fe_dead_pid() -> u32 {
        let mut c = Command::new("true").spawn().unwrap();
        let pid = c.id();
        let _ = c.wait();
        pid
    }

    fn fe_images(cx: &Ctx) -> PathBuf {
        cx.root.join("images")
    }

    /// A new install of base image IMAGE (OS, the default computer name, no updates) that is
    /// complete but not swapped in: what a `wtl build-image --replace` whose swap was refused
    /// leaves (`<image>.qcow2.partial`, `.vars.fd.partial`, `.json.partial`, `<image>.swap.json`
    /// "ready"). TAG marks its content.
    fn fe_ready(cx: &Ctx, image: &str, os: &str, tag: &str) {
        use std::os::unix::fs::MetadataExt;
        let d = fe_images(cx);
        let partial = d.join(format!("{}.qcow2.partial", image));
        let vars = d.join(format!("{}.vars.fd.partial", image));
        let meta = d.join(format!("{}.json.partial", image));
        std::fs::write(&partial, wtl::layers::fake_qcow2(None, format!("base=new {}\n", tag).as_bytes())).unwrap();
        std::fs::write(&vars, format!("vars {}", tag)).unwrap();
        std::fs::write(&meta, json!({ "os": os, "updates": false, "computer_name": format!("WTL-{}", os), "built_at": tag }).to_string())
            .unwrap();
        let st = |p: &Path| {
            let m = std::fs::metadata(p).unwrap();
            json!({ "dev": m.dev(), "ino": m.ino(), "len": m.len() })
        };
        let j = json!({ "state": "ready", "image": st(&partial), "vars": st(&vars), "json": st(&meta) });
        std::fs::write(d.join(format!("{}.swap.json", image)), j.to_string()).unwrap();
    }

    /// The old set of base image IMAGE in place (image, UEFI variables, metadata), marked TAG,
    /// and no new install staged.
    fn fe_image(cx: &Ctx, image: &str, os: &str, tag: &str) {
        let d = fe_images(cx);
        for ext in ["qcow2.partial", "vars.fd.partial", "json.partial", "swap.json"] {
            let _ = std::fs::remove_file(d.join(format!("{}.{}", image, ext)));
        }
        std::fs::write(d.join(format!("{}.qcow2", image)), wtl::layers::fake_qcow2(None, format!("base=old {}\n", tag).as_bytes())).unwrap();
        std::fs::write(d.join(format!("{}.vars.fd", image)), format!("vars {}", tag)).unwrap();
        std::fs::write(d.join(format!("{}.json", image)), json!({ "os": os, "built_at": tag }).to_string()).unwrap();
    }

    /// Which install each file of base image IMAGE is: the (image, vars, json) tags.
    fn fe_set(cx: &Ctx, image: &str) -> (String, String, String) {
        let d = fe_images(cx);
        let img = disk_content(&d.join(format!("{}.qcow2", image))).get("base").cloned().unwrap_or_default();
        let img = img.rsplit(' ').next().unwrap_or_default().to_string();
        let vars = std::fs::read_to_string(d.join(format!("{}.vars.fd", image))).unwrap_or_default();
        let vars = vars.strip_prefix("vars ").unwrap_or_default().to_string();
        let meta = s(&fe_json(&d.join(format!("{}.json", image))), "built_at").to_string();
        (img, vars, meta)
    }

    fn fe_t(tag: &str) -> (String, String, String) {
        (tag.to_string(), tag.to_string(), tag.to_string())
    }

    // ---------------------------------------------------------------- engine#1

    scenario(&mut cx, "fix engine#1: a 0.8.0 copy's frozen disk is kept when its disk names it through a symlink", &|cx, c, outs| {
        let sd = cx.root.join("labs/state");
        // the home's state folder reached through a symlink, as 0.8.0 may have written it
        let alias = cx.tmp.join("fe-state-alias");
        let _ = std::fs::remove_file(&alias);
        std::os::unix::fs::symlink(&sd, &alias).unwrap();
        fe_lab(cx, "fe-gc", "2019");
        fe_lab(cx, "fe-gc2", "2019");
        let lab_json = cx.root.join("labs/fe-gc.json");
        let base = fe_images(cx).join("2019-client.qcow2");
        for n in ["fe-gc", "fe-gc-e1"] {
            let _ = std::fs::remove_dir_all(sd.join(n));
        }
        let zero = |name: &str, id: &str| {
            format!(r#"{{"lab": "{}", "built_at": "2026-11-01 10:00", "machines": ["PC"], "guest": ["step-env"], "id": "{}"}}"#, name, id)
        };
        let l = sd.join("fe-gc");
        std::fs::create_dir_all(l.join("frozen/a1b2c3d4")).unwrap();
        std::fs::write(l.join("0-state.json"), zero("fe-gc", "a1b2c3d4")).unwrap();
        std::fs::write(l.join("PC-0.qcow2"), wtl::layers::fake_qcow2(Some(&base), b"built=080\n")).unwrap();
        std::fs::hard_link(l.join("PC-0.qcow2"), l.join("frozen/a1b2c3d4/PC-0.qcow2")).unwrap();
        let e1 = sd.join("fe-gc-e1");
        std::fs::create_dir_all(&e1).unwrap();
        let frozen_as_written = alias.join("fe-gc/frozen/a1b2c3d4");
        std::fs::write(
            e1.join("env.json"),
            json!({ "lab": "fe-gc", "lab_file": lab_json, "id": "e1e1e1e1", "note": "made by 0.8.0", "created_at": "2026-11-02 09:00",
                    "zero_id": "a1b2c3d4", "frozen": frozen_as_written, "lan_port": null, "parent": "fe-gc" })
            .to_string(),
        )
        .unwrap();
        std::fs::write(e1.join("0-state.json"), zero("fe-gc-e1", "e1e1e1e1")).unwrap();
        std::fs::write(e1.join("PC-0.qcow2"), wtl::layers::fake_qcow2(Some(&frozen_as_written.join("PC-0.qcow2")), b"zero.e1=080\n")).unwrap();
        let chain_ok = |p: &Path| wtl::layers::chain(p).map(|ch| ch.missing.is_none()).unwrap_or(false);
        c.ok(chain_ok(&e1.join("PC-0.qcow2")), "the 0.8.0 copy's chain is complete to begin with");
        // deleting an unrelated lab collects the frozen/ folders no disk reads from: not this one
        let i = run(cx, outs, &["build", "--lab", "fe-gc2"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["delete", "--lab", "fe-gc2"], &[]);
        c.code(&outs[i].1, 0);
        c.file(&l.join("frozen/a1b2c3d4/PC-0.qcow2"));
        c.ok(chain_ok(&e1.join("PC-0.qcow2")), "the 0.8.0 copy still reads its frozen disk");
        // once the copy goes, nothing reads that link (the lab's own disk is the same file, but
        // another link): it goes
        let i = run(cx, outs, &["delete", "--lab", "fe-gc-e1"], &[]);
        c.code(&outs[i].1, 0);
        c.no_file(&l.join("frozen"));
        c.file(&l.join("PC-0.qcow2"));
        let i = run(cx, outs, &["delete", "--lab", "fe-gc"], &[]);
        c.code(&outs[i].1, 0);
        let _ = std::fs::remove_file(&alias);
    });

    // ---------------------------------------------------------------- engine#2

    scenario(&mut cx, "fix engine#2: the sweep of a dead throwaway test stops only its own QEMUs", &|cx, c, outs| {
        fe_lab(cx, "fe-sw", "2019");
        let i = run(cx, outs, &["build", "--lab", "fe-sw"], &[]);
        c.code(&outs[i].1, 0);
        let tmp = cx.root.join("labs/state/+wtl/tmp");
        // one with the QEMU tag in owner.json, one from before the tag was kept there
        let a = tmp.join("throwaway-fe-x-aaaaaa");
        let b = tmp.join("throwaway-fe-y-bbbbbb");
        for (d, owner) in [
            (&a, json!({ "pid": fe_dead_pid(), "lab": "fe-x", "op": "throwaway", "tag": "fe-x-t1234" })),
            (&b, json!({ "pid": fe_dead_pid(), "lab": "fe-y", "op": "throwaway" })),
        ] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join("owner.json"), owner.to_string()).unwrap();
        }
        // pids left behind: now an unrelated process's (after a reboot), or still the QEMU's
        let mut other_a = fe_sleeper(None);
        let mut other_b = fe_sleeper(Some("lab-fe-x-t1234-PC"));
        let mut qemu_a = fe_sleeper(Some("lab-fe-x-t1234-PC"));
        let mut qemu_b = fe_sleeper(Some("lab-fe-y-t9f9f-PC"));
        std::fs::write(a.join("PC.pid"), qemu_a.id().to_string()).unwrap();
        std::fs::write(a.join("DC.pid"), other_a.id().to_string()).unwrap();
        std::fs::write(b.join("PC.pid"), qemu_b.id().to_string()).unwrap();
        std::fs::write(b.join("DC.pid"), other_b.id().to_string()).unwrap();
        // any command that recovers a lab sweeps +wtl/tmp
        let i = run(cx, outs, &["reset", "--lab", "fe-sw"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "(left by a wtl that did not finish)");
        c.no_file(&a);
        c.no_file(&b);
        std::thread::sleep(Duration::from_millis(300));
        c.ok(qemu_a.try_wait().unwrap().is_some(), "the throwaway's QEMU (by its tag) is stopped");
        c.ok(qemu_b.try_wait().unwrap().is_some(), "the throwaway's QEMU (by its lab, older owner.json) is stopped");
        c.ok(other_a.try_wait().unwrap().is_none(), "an unrelated process named in a left pid file is not killed");
        c.ok(other_b.try_wait().unwrap().is_none(), "another machine's QEMU name is not this throwaway's");
        for mut p in [other_a, other_b, qemu_a, qemu_b] {
            let _ = p.kill();
            let _ = p.wait();
        }
        let i = run(cx, outs, &["delete", "--lab", "fe-sw"], &[]);
        c.code(&outs[i].1, 0);
    });

    // ---------------------------------------------------------------- engine#4

    scenario(&mut cx, "fix engine#4: reset repairs a copy whose rename never finished (its wtl was killed)", &|cx, c, outs| {
        fe_lab(cx, "fe-rn", "2019");
        let i = run(cx, outs, &["build", "--lab", "fe-rn"], &[]);
        c.code(&outs[i].1, 0);
        let st = cx.state("fe-rn-c");
        let i = run(
            cx,
            outs,
            &["copy-thin", "--lab", "fe-rn", "--name", "fe-rn-c", "--rename-machine", "PC=FERNC"],
            &[("WTL_TEST_CRASH_AT", "copy:rename-pending")],
        );
        c.code(&outs[i].1, 99);
        let ej = fe_json(&st.join("env.json"));
        c.ok(ej["rename_state"] == json!("pending") && ej["hostnames"]["PC"] == json!("FERNC"), format!("env.json {}", ej));
        let i = run(cx, outs, &["save", "--lab", "fe-rn-c"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "rename failed");
        // reset brings back the source's names, and the copy is usable again
        let i = run(cx, outs, &["reset", "--lab", "fe-rn-c"], &[]);
        c.code(&outs[i].1, 0);
        let ej = fe_json(&st.join("env.json"));
        c.ok(
            ej.get("rename_state").is_none() && ej["hostnames"].get("PC").is_none_or(|h| h == "PC") && ej.get("rename_from").is_none(),
            format!("env.json after reset {}", ej),
        );
        let i = run(cx, outs, &["save", "--lab", "fe-rn-c"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "nothing to save");
        let i = run(cx, outs, &["delete", "--lab", "fe-rn", "--delete-copies"], &[]);
        c.code(&outs[i].1, 0);
    });

    // ---------------------------------------------------------------- engine#6

    scenario(&mut cx, "fix engine#6: the expiry warning is written under the copy's lock (skipped while another wtl has it)", &|cx, c, outs| {
        fe_lab(cx, "fe-ex", "2019");
        let i = run(cx, outs, &["build", "--lab", "fe-ex"], &[]);
        c.code(&outs[i].1, 0);
        let t0 = "2030-01-01T10:00:00Z";
        let t2 = "2030-01-03T10:00:00Z";
        let i = run(cx, outs, &["copy-thin", "--lab", "fe-ex", "--name", "fe-ex-c", "--expires", "1d"], &[("WTL_TEST_NOW", t0)]);
        c.code(&outs[i].1, 0);
        let ej_path = cx.state("fe-ex-c").join("env.json");
        let before = std::fs::read(&ej_path).unwrap_or_default();
        // another wtl (this driver) holds the copy's live lock: its env.json is not written
        let hold = wtl::lock::try_lock(&cx.root.join("labs/state"), "fe-ex-c", wtl::lock::Part::Live, wtl::lock::Mode::Exclusive, "fake-lab");
        c.ok(hold.is_ok(), format!("lock fe-ex-c: {:?}", hold.as_ref().err()));
        let i = run(cx, outs, &["copy-thin", "--lab", "fe-ex", "--name", "fe-ex-d", "--expires", "never"], &[("WTL_TEST_NOW", t2)]);
        c.code(&outs[i].1, 0);
        c.lacks(&outs[i].1, "lab fe-ex-c expired");
        c.ok(std::fs::read(&ej_path).unwrap_or_default() == before, "env.json of a locked copy is untouched");
        drop(hold);
        // free: warned now, read again under the lock (its last_used kept)
        let i = run(cx, outs, &["copy-thin", "--lab", "fe-ex", "--name", "fe-ex-e", "--expires", "never"], &[("WTL_TEST_NOW", t2)]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab fe-ex-c expired: not used since");
        let ej = fe_json(&ej_path);
        c.ok(ej["expiry_warned_at"] == json!(t2) && ej["last_used"] == json!(t0), format!("env.json {}", ej));
        let i = run(cx, outs, &["delete", "--lab", "fe-ex", "--delete-copies"], &[]);
        c.code(&outs[i].1, 0);
    });

    // ---------------------------------------------------------------- engine#7

    scenario(&mut cx, "fix engine#7: a save's staging folder survives another spelling of the home; a lost one is refused", &|cx, c, outs| {
        let sd = cx.root.join("labs/state");
        let alias = cx.tmp.join("fe-state-alias7");
        let _ = std::fs::remove_file(&alias);
        std::os::unix::fs::symlink(&sd, &alias).unwrap();
        fe_lab(cx, "fe-rf", "2019");
        fe_lab(cx, "fe-rf2", "2019");
        let st = cx.state("fe-rf");
        let jp = sd.join("+wtl/journal/fe-rf.json");
        let staging = || -> Vec<PathBuf> {
            std::fs::read_dir(sd.join("+wtl/tmp"))
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("save-fe-rf-")))
                .collect()
        };
        for n in ["fe-rf", "fe-rf2"] {
            let i = run(cx, outs, &["build", "--lab", n], &[]);
            c.code(&outs[i].1, 0);
        }
        let i = run(cx, outs, &["start", "--lab", "fe-rf"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["stop", "--lab", "fe-rf"], &[]);
        c.code(&outs[i].1, 0);
        let want = disk_content(&st.join("PC.qcow2"));
        let i = run(cx, outs, &["save", "--lab", "fe-rf"], &[("WTL_TEST_CRASH_AT", "save:journal")]);
        c.code(&outs[i].1, 99);
        c.ok(staging().len() == 1 && jp.is_file(), format!("staged: {:?}", staging()));
        // a command on another lab, with the state folder spelled through a symlink: the folder
        // the journal needs stays
        let alias_s = alias.to_string_lossy().into_owned();
        let i = run(cx, outs, &["reset", "--lab", "fe-rf2"], &[("WTL_STATE_DIR", &alias_s)]);
        c.code(&outs[i].1, 0);
        c.ok(staging().len() == 1, format!("the journaled staging folder was deleted: {:?}", staging()));
        let i = run(cx, outs, &["stop", "--lab", "fe-rf"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab fe-rf: finishing its save that was interrupted");
        c.ok(disk_content(&st.join("PC-0.qcow2")) == want, "rolled forward: the saved disk has the unsaved changes");
        c.no_file(&st.join("PC.qcow2"));
        c.no_file(&jp);

        // the staging folder is lost before the swap: nothing is thrown away, it is refused
        let i = run(cx, outs, &["start", "--lab", "fe-rf"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["stop", "--lab", "fe-rf"], &[]);
        c.code(&outs[i].1, 0);
        let saved_before = std::fs::read(st.join("PC-0.qcow2")).unwrap_or_default();
        let unsaved = disk_content(&st.join("PC.qcow2"));
        let i = run(cx, outs, &["save", "--lab", "fe-rf"], &[("WTL_TEST_CRASH_AT", "save:journal")]);
        c.code(&outs[i].1, 99);
        for d in staging() {
            let _ = std::fs::remove_dir_all(d);
        }
        let i = run(cx, outs, &["stop", "--lab", "fe-rf"], &[]);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, "wtl cannot finish the save of lab fe-rf: a file it merged is lost");
        c.has(o, "its unsaved changes are kept");
        c.ok(disk_content(&st.join("PC.qcow2")) == unsaved, "the unsaved changes are kept");
        c.ok(std::fs::read(st.join("PC-0.qcow2")).unwrap_or_default() == saved_before, "the saved disk is unchanged");
        c.file(&jp);
        // giving that save up (deleting the journal): the lab is as before it, and saves again
        let _ = std::fs::remove_file(&jp);
        let i = run(cx, outs, &["save", "--lab", "fe-rf"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(disk_content(&st.join("PC-0.qcow2")) == unsaved, "saved after giving the lost save up");
        for n in ["fe-rf", "fe-rf2"] {
            let i = run(cx, outs, &["delete", "--lab", n], &[]);
            c.code(&outs[i].1, 0);
        }
        let _ = std::fs::remove_file(&alias);
    });

    // ---------------------------------------------------------------- engine#8

    scenario(&mut cx, "fix engine#8: delete of a copy whose lab file is gone refuses while it runs; rm stops it hard", &|cx, c, outs| {
        fe_lab(cx, "fe-or", "2019");
        let i = run(cx, outs, &["build", "--lab", "fe-or"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["copy-thin", "--lab", "fe-or", "--name", "fe-or-c"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["start", "--lab", "fe-or-c"], &[]);
        c.code(&outs[i].1, 0);
        let qemu = || cx.live_fakes().iter().any(|f| f.contains("lab-fe-or-c-PC"));
        c.ok(qemu(), format!("the copy runs: {:?}", cx.live_fakes()));
        let lf = cx.root.join("labs/fe-or.json");
        let moved = cx.root.join("labs/fe-or.json.moved");
        std::fs::rename(&lf, &moved).unwrap();
        let i = run(cx, outs, &["delete", "--lab", "fe-or-c"], &[]);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, "lab fe-or-c is running (PC), and wtl stop cannot open it");
        c.file(&cx.state("fe-or-c").join("env.json"));
        c.ok(qemu(), "the running copy was not touched");
        // the 0.8.0 rm stops it hard, as 0.8.0 did
        let i = run(cx, outs, &["rm", "fe-or-c"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "lab fe-or-c is running: stopping it hard");
        c.no_file(&cx.state("fe-or-c"));
        c.ok(fe_wait(5, &|| !qemu()), format!("its QEMU is stopped: {:?}", cx.live_fakes()));
        std::fs::rename(&moved, &lf).unwrap();
        let i = run(cx, outs, &["delete", "--lab", "fe-or"], &[]);
        c.code(&outs[i].1, 0);
    });

    // ---------------------------------------------------------------- engine#5, #3, #9

    scenario(&mut cx, "fix engine#5: build-image --replace --delete-labs locks every lab first, deletes copies before originals", &|cx, c, outs| {
        let img = fe_images(cx).join("2022.qcow2");
        fe_image(cx, "2022", "2022", "o1");
        fe_lab(cx, "fe-del", "2022");
        let i = run(cx, outs, &["build", "--lab", "fe-del"], &[]);
        c.code(&outs[i].1, 0);
        c.backing(&cx.state("fe-del").join("PC-0.qcow2"), &img);
        let i = run(cx, outs, &["copy-thin", "--lab", "fe-del", "--name", "fe-del-c"], &[]);
        c.code(&outs[i].1, 0);
        fe_ready(cx, "2022", "2022", "n1");
        // another wtl holds the copy's live lock: nothing is deleted, the new install is kept
        let hold = wtl::lock::try_lock(&cx.root.join("labs/state"), "fe-del-c", wtl::lock::Part::Live, wtl::lock::Mode::Exclusive, "fake-lab");
        c.ok(hold.is_ok(), "lock fe-del-c");
        let i = run(cx, outs, &["build-image", "--os", "2022", "--replace", "--delete-labs"], &[]);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, "a new install of 2022 is ready");
        c.has(o, "lab fe-del-c is in use");
        c.has(o, "nothing was deleted");
        c.has(o, "The new image was not swapped in: it is installed and kept as");
        c.has(o, "wtl build-image --os 2022 --replace --delete-labs swaps it in without installing again");
        c.lacks(o, "deleted lab");
        c.file(&cx.state("fe-del").join("0-state.json"));
        c.file(&cx.state("fe-del-c").join("env.json"));
        c.ok(fe_set(cx, "2022") == fe_t("o1"), format!("the old set stays: {:?}", fe_set(cx, "2022")));
        c.file(&fe_images(cx).join("2022.qcow2.partial"));
        drop(hold);
        // free: the copy goes first, then its original, then the new set is swapped in
        let i = run(cx, outs, &["build-image", "--os", "2022", "--replace", "--delete-labs"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        let pos = |n: &str| o.text.find(n);
        c.ok(
            pos("deleted lab fe-del-c").is_some()
                && pos("deleted lab fe-del\n").is_some()
                && pos("deleted lab fe-del-c") < pos("deleted lab fe-del\n"),
            "the copy is deleted before its original",
        );
        c.has(o, &format!("built {}", img.display()));
        c.no_file(&cx.state("fe-del"));
        c.no_file(&cx.state("fe-del-c"));
        c.ok(fe_set(cx, "2022") == fe_t("n1"), format!("the new set is in place: {:?}", fe_set(cx, "2022")));
        for ext in ["qcow2.partial", "vars.fd.partial", "json.partial", "swap.json"] {
            c.no_file(&fe_images(cx).join(format!("2022.{}", ext)));
        }
    });

    scenario(&mut cx, "fix engine#3: build-image --replace refuses a lab built during the install, or a build holding the image", &|cx, c, outs| {
        let img = fe_images(cx).join("2022.qcow2");
        fe_image(cx, "2022", "2022", "o2");
        for n in ["fe-new", "fe-new2"] {
            fe_lab(cx, n, "2022");
            let _ = run(cx, outs, &["delete", "--lab", n], &[]);
        }
        fe_ready(cx, "2022", "2022", "n2");
        // no lab is on the image when it starts; one is built while the new one installs
        let gate = cx.tmp.join("fe-gate");
        let _ = std::fs::remove_file(&gate);
        let child = cx.spawn_lab(&["build-image", "--os", "2022", "--replace"], &[("WTL_TEST_WAIT_AT", &format!("image:ready={}", gate.display()))]);
        c.ok(fe_wait(30, &|| gate.is_file()), "build-image reached the swap");
        let i = run(cx, outs, &["build", "--lab", "fe-new"], &[]);
        c.code(&outs[i].1, 0);
        let _ = std::fs::remove_file(&gate);
        outs.push(("wtl build-image --os 2022 --replace (in the background)".into(), fe_finish(child)));
        let o = &outs[outs.len() - 1].1;
        c.code(o, 2);
        c.has(o, &format!("a lab was built on {} while the new one was installed: fe-new; replacing it would break it", img.display()));
        c.has(o, "The new image was not swapped in");
        c.ok(fe_set(cx, "2022") == fe_t("o2"), format!("the old set stays: {:?}", fe_set(cx, "2022")));
        c.backing(&cx.state("fe-new").join("PC-0.qcow2"), &img);
        c.file(&fe_images(cx).join("2022.qcow2.partial"));
        let i = run(cx, outs, &["delete", "--lab", "fe-new"], &[]);
        c.code(&outs[i].1, 0);

        // a lab build holds the image (shared) while it makes its disks on it: the swap does not
        // wait, it is refused, and the new install is kept
        let calls = cx.fake_log.clone();
        let child = cx.spawn_lab(&["build", "--lab", "fe-new2"], &[("FAKE_IMG_SLEEP", "create:4000")]);
        let creating =
            || std::fs::read_to_string(&calls).unwrap_or_default().lines().any(|l| l.starts_with("qemu-img") && l.contains("fe-new2/PC-0.qcow2"));
        c.ok(fe_wait(30, &creating), "the build makes its disk");
        let i = run(cx, outs, &["build-image", "--os", "2022", "--replace"], &[]);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, "base image 2022 is in use: another wtl is using it now");
        c.has(o, "The new image was not swapped in");
        c.ok(fe_set(cx, "2022") == fe_t("o2"), format!("the old set stays: {:?}", fe_set(cx, "2022")));
        outs.push(("wtl build --lab fe-new2 (in the background)".into(), fe_finish(child)));
        c.code(&outs[outs.len() - 1].1, 0);
        // now fe-new2 is on the image: refused at once; --delete-labs deletes it, then swaps
        let i = run(cx, outs, &["build-image", "--os", "2022", "--replace"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "labs are built on");
        c.file(&fe_images(cx).join("2022.qcow2.partial"));
        let i = run(cx, outs, &["build-image", "--os", "2022", "--replace", "--delete-labs"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "deleted lab fe-new2");
        c.ok(fe_set(cx, "2022") == fe_t("n2"), format!("the new set is in place: {:?}", fe_set(cx, "2022")));
    });

    scenario(&mut cx, "fix engine#9: a build-image swap killed at any point is finished by the next build-image or build", &|cx, c, outs| {
        fe_lab(cx, "fe-cr", "2022");
        let _ = run(cx, outs, &["delete", "--lab", "fe-cr"], &[]);
        let swap = fe_images(cx).join("2022.swap.json");
        let mut built = false;
        for (n, at) in ["image:ready", "image:journal", "image:swapped-vars", "image:swapped-json", "image:swapped-image"].iter().enumerate() {
            let (old, new) = (format!("o9{}", n), format!("n9{}", n));
            fe_image(cx, "2022", "2022", &old);
            fe_ready(cx, "2022", "2022", &new);
            // --delete-labs: fe-cr, once built, is on the image
            let i = run(cx, outs, &["build-image", "--os", "2022", "--replace", "--delete-labs"], &[("WTL_TEST_CRASH_AT", at)]);
            c.code(&outs[i].1, 99);
            if *at == "image:ready" {
                // before the swap began: the old set, the new install still ready
                c.ok(fe_set(cx, "2022") == fe_t(&old), format!("{}: {:?}", at, fe_set(cx, "2022")));
                let i = run(cx, outs, &["build-image", "--os", "2022"], &[]);
                c.code(&outs[i].1, 0);
                c.has(&outs[i].1, "already exists");
                c.has(&outs[i].1, "a new install of it is ready");
                c.ok(fe_set(cx, "2022") == fe_t(&old), format!("{}: {:?}", at, fe_set(cx, "2022")));
                continue;
            }
            c.ok(fe_json(&swap)["state"] == json!("swapping"), format!("{}: journal {}", at, fe_json(&swap)));
            if *at == "image:swapped-vars" {
                c.ok(fe_set(cx, "2022") == (old.clone(), new.clone(), old.clone()), format!("halfway: {:?}", fe_set(cx, "2022")));
            }
            // the next build-image (any) or a lab build on the image finishes it
            let by_build = n % 2 == 1;
            let i = if by_build {
                built = true;
                run(cx, outs, &["build", "--lab", "fe-cr"], &[])
            } else {
                run(cx, outs, &["build-image", "--os", "2022"], &[])
            };
            let o = &outs[i].1;
            c.code(o, 0);
            c.has(o, "finishing the swap of its new install that was interrupted");
            c.ok(fe_set(cx, "2022") == fe_t(&new), format!("{}: the new set {:?}", at, fe_set(cx, "2022")));
            c.no_file(&swap);
            for ext in ["qcow2.partial", "vars.fd.partial", "json.partial"] {
                c.no_file(&fe_images(cx).join(format!("2022.{}", ext)));
            }
            if by_build {
                // the lab was built on the new image
                c.backing(&cx.state("fe-cr").join("PC-0.qcow2"), &fe_images(cx).join("2022.qcow2"));
                let i = run(cx, outs, &["delete", "--lab", "fe-cr"], &[]);
                c.code(&outs[i].1, 0);
            }
        }
        c.ok(built, "a lab build finished one");
        // a staged file lost while swapping: refused loudly, nothing moved
        fe_image(cx, "2022", "2022", "o99");
        fe_ready(cx, "2022", "2022", "n99");
        let i = run(cx, outs, &["build-image", "--os", "2022", "--replace"], &[("WTL_TEST_CRASH_AT", "image:journal")]);
        c.code(&outs[i].1, 99);
        let _ = std::fs::remove_file(fe_images(cx).join("2022.qcow2.partial"));
        let i = run(cx, outs, &["build-image", "--os", "2022"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "cannot finish swapping in the new image");
        c.ok(fe_set(cx, "2022") == fe_t("o99"), format!("nothing moved: {:?}", fe_set(cx, "2022")));
        let i = run(cx, outs, &["build", "--lab", "fe-cr"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "cannot finish swapping in the new image");
        c.no_file(&cx.state("fe-cr").join("PC-0.qcow2"));
        fe_image(cx, "2022", "2022", "o100");
        let _ = run(cx, outs, &["delete", "--lab", "fe-cr"], &[]);
    });
}
