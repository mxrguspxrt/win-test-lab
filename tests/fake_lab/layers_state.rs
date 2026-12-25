// Scenarios included into main() of tests/fake_lab.rs; they run in file order.
//
// The saved-state engine: save, copy-thin (every row of the copy table), reset, stop and
// stop --kill, a VM that ignores the power button, names, delete --delete-copies, locks, crashes
// at each test point (the next command rolls forward), a full disk and too little free space.
// Each scenario has a lab file of its own (labs/ls-*.json), so it runs alone or in any order.
{
    // ---------------------------------------------------------------- helpers

    /// Write labs/NAME.json: an AD lab (a BIOS DC + a UEFI win11 member CL) or, without `ad`,
    /// one UEFI workgroup machine PC. Returns the lab LAN port (0 for the workgroup lab).
    fn mk_lab(cx: &Ctx, name: &str, ad: bool) -> u16 {
        let port = free_port();
        let text = if ad {
            format!(
                r#"{{ "domain": "lab.local", "netbios": "LAB", "network": {{ "subnet": "10.77.{sub}", "lan_port": {port} }},
  "machines": {{ "DC": {{ "os": "2019", "role": "dc" }}, "CL": {{ "os": "win11", "logon": "tester" }} }},
  "users": {{ "tester": {{ "password": "Test!2026" }} }} }}
"#,
                sub = 150 + name.len(),
                port = port
            )
        } else {
            r#"{ "machines": { "PC": { "os": "win11", "logon": "tester" } }, "users": { "tester": { "password": "Test!2026" } } }
"#
            .to_string()
        };
        std::fs::write(cx.root.join(format!("labs/{}.json", name)), text).unwrap();
        if ad {
            port
        } else {
            0
        }
    }

    fn sd(cx: &Ctx) -> PathBuf {
        cx.root.join("labs/state")
    }

    /// The disks and UEFI variable files of a state folder, with their bytes.
    fn snap(dir: &Path) -> BTreeMap<String, Vec<u8>> {
        let mut out = BTreeMap::new();
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.ends_with(".qcow2") || n.ends_with(".fd") {
                out.insert(n, std::fs::read(e.path()).unwrap_or_default());
            }
        }
        out
    }

    /// What is left in +wtl/tmp (staging folders).
    fn tmp_left(cx: &Ctx) -> Vec<String> {
        std::fs::read_dir(sd(cx).join("+wtl/tmp"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect()
    }

    fn journal(cx: &Ctx, lab: &str) -> PathBuf {
        sd(cx).join(format!("+wtl/journal/{}.json", lab))
    }

    fn json_of(p: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(p).unwrap_or_default()).unwrap_or(Value::Null)
    }

    /// The boot markers a disk's chain carries (`boot.N=lab-<lab>-<vm> pid=..`).
    fn boots(p: &Path) -> usize {
        disk_content(p).keys().filter(|k| k.starts_with("boot.")).count()
    }

    fn text(p: &Path) -> String {
        std::fs::read_to_string(p).unwrap_or_default()
    }

    fn wait_until(secs: u64, f: &dyn Fn() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        f()
    }

    /// The fake QEMUs of lab LAB that still run (other labs' are not this scenario's business;
    /// the suite checks for leaks at the end).
    fn vms_of(cx: &Ctx, lab: &str) -> Vec<String> {
        cx.live_fakes().into_iter().filter(|f| f.contains(&format!("(lab-{}-", lab))).collect()
    }

    /// `wtl list --json`'s row for LAB: (running, unsaved, clean).
    fn list_row(cx: &Ctx, lab: &str) -> Option<(bool, bool, bool)> {
        let o = cx.lab(&["list", "--json"], &[]);
        let v: Value = serde_json::from_str(&o.stdout).ok()?;
        let r = v.as_array()?.iter().find(|r| r["name"] == json!(lab))?.clone();
        Some((r["running"].as_bool()?, r["unsaved"].as_bool()?, r["clean"].as_bool()?))
    }

    /// Kill a machine's QEMU as a host crash would (no clean shutdown).
    fn kill_vm(cx: &Ctx, lab: &str, vm: &str) -> bool {
        let Some(pid) = text(&cx.state(lab).join(format!("{}.pid", vm))).trim().parse::<u32>().ok() else { return false };
        wtl::sys::kill_hard(pid);
        wait_until(10, &|| !wtl::sys::pid_alive(pid))
    }

    // ---------------------------------------------------------------- save

    scenario(&mut cx, "save: stops the lab, merges unsaved changes into <vm>-0, UEFI vars saved", &|cx, c, outs| {
        mk_lab(cx, "ls-save", true);
        let st = cx.state("ls-save");
        let i = run(cx, outs, &["build", "--lab", "ls-save"], &[]);
        c.code(&outs[i].1, 0);
        let built = snap(&st);
        let cl0 = st.join("CL-0.qcow2");
        c.backing(&cl0, &cx.root.join("images/win11-client.qcow2"));
        c.backing(&st.join("DC-0.qcow2"), &cx.root.join("images/2019-dc.qcow2"));
        c.ok(boots(&cl0) == 1, format!("built CL-0: {:?}", disk_content(&cl0)));
        c.file(&st.join("CL-0-OVMF_VARS.fd"));
        c.file(&st.join("CL.clean"));
        c.no_file(&st.join("DC-0-OVMF_VARS.fd")); // a BIOS machine has none
        let i = run(cx, outs, &["save", "--lab", "ls-save"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab ls-save: nothing to save (no unsaved changes)");
        c.ok(snap(&st) == built, "nothing to save changes nothing");

        let i = run(cx, outs, &["start", "--lab", "ls-save"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab ls-save: starting DC CL (from its saved state)");
        c.ok(vms_of(cx, "ls-save").len() == 2, format!("running: {:?}", vms_of(cx, "ls-save")));
        c.backing(&st.join("CL.qcow2"), &cl0);
        c.backing(&st.join("DC.qcow2"), &st.join("DC-0.qcow2"));
        c.no_file(&st.join("CL.clean")); // removed at boot
        // the guest writes its overlay only; the saved disk is untouched
        c.ok(boots(&st.join("CL.qcow2")) == 2 && boots(&cl0) == 1, format!("CL: {:?}", disk_content(&st.join("CL.qcow2"))));
        let i = run(cx, outs, &["exec", "--lab", "ls-save", "--on", "CL", "--run", "ipconfig"], &[]);
        c.code(&outs[i].1, 0);
        let execs = |p: &Path| disk_content(p).keys().filter(|k| k.starts_with("exec.")).count();
        c.ok(execs(&st.join("CL.qcow2")) == 1, format!("exec marker: {:?}", disk_content(&st.join("CL.qcow2"))));
        let want_cl = disk_content(&st.join("CL.qcow2"));
        let want_dc = disk_content(&st.join("DC.qcow2"));
        let cur_vars = text(&st.join("CL-OVMF_VARS.fd"));
        c.ok(cur_vars.matches("boot lab-ls-save-CL").count() == 2, format!("current vars {:?}", cur_vars));
        c.ok(snap(&st).get("CL-0.qcow2") == built.get("CL-0.qcow2"), "start does not touch the saved disk");
        c.ok(snap(&st).get("CL-0-OVMF_VARS.fd") == built.get("CL-0-OVMF_VARS.fd"), "start does not touch the saved vars");

        // save while running: says so, stops cleanly, merges, stays off
        let i = run(cx, outs, &["save", "--lab", "ls-save"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "lab ls-save is running: shutting it down first (save needs it stopped; it stays off)");
        c.has(o, "CL: merging its unsaved changes into its saved disk");
        c.has(o, "lab ls-save saved: its unsaved changes are now part of its saved state (it is off)");
        c.ok(o.stdout.is_empty(), format!("save prints nothing on stdout: {:?}", o.stdout));
        c.ok(vms_of(cx, "ls-save").is_empty(), format!("save left VMs running: {:?}", vms_of(cx, "ls-save")));
        c.no_file(&st.join("CL.qcow2"));
        c.no_file(&st.join("DC.qcow2"));
        // the saved disks: still on the base image, now with the changes (flattened, one layer)
        c.backing(&cl0, &cx.root.join("images/win11-client.qcow2"));
        c.backing(&st.join("DC-0.qcow2"), &cx.root.join("images/2019-dc.qcow2"));
        c.ok(disk_content(&cl0) == want_cl, format!("CL-0 after save {:?} (want {:?})", disk_content(&cl0), want_cl));
        c.ok(disk_content(&st.join("DC-0.qcow2")) == want_dc, format!("DC-0 after save {:?}", disk_content(&st.join("DC-0.qcow2"))));
        // the UEFI variables are part of the state: the current ones are now the saved ones
        c.content(&st.join("CL-0-OVMF_VARS.fd"), cur_vars.as_bytes());
        c.ok(!st.join("CL-OVMF_VARS.fd").exists() || text(&st.join("CL-OVMF_VARS.fd")) == cur_vars, "current vars = saved vars");
        c.no_file(&journal(cx, "ls-save"));
        c.ok(tmp_left(cx).iter().all(|t| !t.contains("ls-save")), format!("staging left: {:?}", tmp_left(cx)));
        let i = run(cx, outs, &["save", "--lab", "ls-save"], &[]);
        c.has(&outs[i].1, "nothing to save");

        // the next start boots from the new saved state; reset comes back to it
        let app = cx.tmp.join("app").to_string_lossy().into_owned();
        let i = run(cx, outs, &["start", "--lab", "ls-save", "--mount", &format!("X={}", app)], &[]);
        c.code(&outs[i].1, 0);
        let discs = || -> Vec<String> {
            std::fs::read_dir(&st)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("mount-") || n.contains(".exec"))
                .collect()
        };
        c.ok(discs().iter().any(|n| n.starts_with("mount-CL-X")), format!("mount discs: {:?}", discs()));
        c.ok(boots(&st.join("CL.qcow2")) == 3, format!("third boot: {:?}", disk_content(&st.join("CL.qcow2"))));
        let i = run(cx, outs, &["reset", "--lab", "ls-save"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab ls-save is back at its saved state (off); its unsaved changes are gone");
        c.ok(vms_of(cx, "ls-save").is_empty(), format!("reset left VMs running: {:?}", vms_of(cx, "ls-save")));
        c.no_file(&st.join("CL.qcow2"));
        c.ok(discs().is_empty(), format!("reset deletes the mount and exec discs: {:?}", discs()));
        c.ok(disk_content(&cl0) == want_cl, "reset keeps the saved state");
        c.content(&st.join("CL-0-OVMF_VARS.fd"), cur_vars.as_bytes());
        c.ok(!st.join("CL-OVMF_VARS.fd").exists() || text(&st.join("CL-OVMF_VARS.fd")) == cur_vars, "reset: saved vars over current");
    });

    // ---------------------------------------------------------------- stop, kill, died, reset

    scenario(&mut cx, "stop keeps unsaved changes; stop --kill and a VM that died are not clean; reset", &|cx, c, outs| {
        mk_lab(cx, "ls-stop", true);
        let st = cx.state("ls-stop");
        let i = run(cx, outs, &["build", "--lab", "ls-stop"], &[]);
        c.code(&outs[i].1, 0);
        let built = snap(&st);
        let i = run(cx, outs, &["start", "--lab", "ls-stop"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["stop", "--lab", "ls-stop"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab ls-stop is off (its unsaved changes are kept)");
        c.ok(vms_of(cx, "ls-stop").is_empty(), format!("stop left VMs running: {:?}", vms_of(cx, "ls-stop")));
        for vm in ["DC", "CL"] {
            c.file(&st.join(format!("{}.qcow2", vm)));
            c.file(&st.join(format!("{}.clean", vm)));
            c.no_file(&st.join(format!("{}.pid", vm)));
        }
        c.ok(list_row(cx, "ls-stop") == Some((false, true, true)), format!("list after a clean stop: {:?}", list_row(cx, "ls-stop")));
        let i = run(cx, outs, &["stop", "--lab", "ls-stop"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab ls-stop is off");
        // start continues on the unsaved changes
        let i = run(cx, outs, &["start", "--lab", "ls-stop"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab ls-stop: starting DC CL (with its unsaved changes)");
        c.ok(boots(&st.join("CL.qcow2")) == 3, format!("CL: {:?}", disk_content(&st.join("CL.qcow2"))));
        let i = run(cx, outs, &["start", "--lab", "ls-stop"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab ls-stop is running already");
        c.ok(boots(&st.join("CL.qcow2")) == 3, "a running machine is left alone");

        // --kill: power cut, changes kept, not clean: save and copy-thin refuse
        let i = run(cx, outs, &["stop", "--lab", "ls-stop", "--kill"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab ls-stop: power cut on DC CL. Its changes are kept, but it is not cleanly stopped");
        c.ok(vms_of(cx, "ls-stop").is_empty(), format!("--kill left VMs running: {:?}", vms_of(cx, "ls-stop")));
        c.file(&st.join("CL.qcow2"));
        c.no_file(&st.join("CL.clean"));
        c.no_file(&st.join("DC.clean"));
        c.ok(list_row(cx, "ls-stop") == Some((false, true, false)), format!("list after --kill: {:?}", list_row(cx, "ls-stop")));
        let before = snap(&st);
        let i = run(cx, outs, &["save", "--lab", "ls-stop"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "lab ls-stop was not stopped cleanly (DC CL: the power was cut, or QEMU ended): save needs a clean stop");
        let i = run(cx, outs, &["copy-thin", "--lab", "ls-stop", "--name", "ls-stop-c"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "copy-thin needs a clean stop");
        c.no_file(&cx.state("ls-stop-c"));
        c.ok(snap(&st) == before, "refused save/copy-thin touch nothing");
        // start + stop makes it clean again
        let i = run(cx, outs, &["start", "--lab", "ls-stop"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["stop", "--lab", "ls-stop"], &[]);
        c.code(&outs[i].1, 0);
        c.file(&st.join("CL.clean"));
        c.file(&st.join("DC.clean"));

        // a VM that died (QEMU killed): the rest stops cleanly, that machine is not clean
        let i = run(cx, outs, &["start", "--lab", "ls-stop"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(kill_vm(cx, "ls-stop", "CL"), "killed CL's QEMU");
        let i = run(cx, outs, &["status", "--lab", "ls-stop", "--json"], &[]);
        c.code(&outs[i].1, 0);
        let sj: Value = serde_json::from_str(&outs[i].1.stdout).unwrap_or(Value::Null);
        let cl_running = sj["machines"].as_array().and_then(|a| a.iter().find(|m| m["key"] == json!("CL"))).map(|m| m["running"].clone());
        c.ok(cl_running == Some(json!(false)), format!("status after CL died: {}", sj));
        let i = run(cx, outs, &["stop", "--lab", "ls-stop"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(vms_of(cx, "ls-stop").is_empty(), format!("stop left VMs running: {:?}", vms_of(cx, "ls-stop")));
        c.file(&st.join("DC.clean"));
        c.no_file(&st.join("CL.clean"));
        let i = run(cx, outs, &["save", "--lab", "ls-stop"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "lab ls-stop was not stopped cleanly (CL: ");
        // it died again while the DC runs: reset stops the rest hard and discards everything
        let i = run(cx, outs, &["start", "--lab", "ls-stop"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(kill_vm(cx, "ls-stop", "CL"), "killed CL's QEMU again");
        let i = run(cx, outs, &["reset", "--lab", "ls-stop"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab ls-stop is back at its saved state (off); its unsaved changes are gone");
        c.ok(vms_of(cx, "ls-stop").is_empty(), format!("reset left VMs running: {:?}", vms_of(cx, "ls-stop")));
        c.no_file(&st.join("CL.qcow2"));
        c.no_file(&st.join("DC.qcow2"));
        c.ok(list_row(cx, "ls-stop") == Some((false, false, true)), format!("list after reset: {:?}", list_row(cx, "ls-stop")));
        for f in ["CL-0.qcow2", "DC-0.qcow2", "CL-0-OVMF_VARS.fd"] {
            c.ok(snap(&st).get(f) == built.get(f), format!("{} is still as built", f));
        }
        c.ok(
            !st.join("CL-OVMF_VARS.fd").exists() || std::fs::read(st.join("CL-OVMF_VARS.fd")).ok().as_ref() == built.get("CL-0-OVMF_VARS.fd"),
            "reset: the current UEFI vars are the saved ones",
        );
        // clean again: nothing to save
        let i = run(cx, outs, &["save", "--lab", "ls-stop"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "nothing to save");
    });

    scenario(&mut cx, "a VM that ignores the power button: stop/save/copy-thin exit 1, lab untouched", &|cx, c, outs| {
        mk_lab(cx, "ls-stuck", true);
        let st = cx.state("ls-stuck");
        let i = run(cx, outs, &["build", "--lab", "ls-stuck"], &[]);
        c.code(&outs[i].1, 0);
        // the member's Windows never shuts down (a stuck update)
        let i = run(cx, outs, &["start", "--lab", "ls-stuck"], &[("FAKE_IGNORE_POWERDOWN", "ls-stuck-CL")]);
        c.code(&outs[i].1, 0);
        let before = snap(&st);
        let quick = [("WTL_TEST_STOP_TIMEOUT", "2")];
        let i = run(cx, outs, &["stop", "--lab", "ls-stuck"], &quick);
        let o = &outs[i].1;
        c.code(o, 1);
        c.has(o, "CL did not shut down within 2s; it keeps running (and so does what it needs). wtl stop --lab ls-stuck --kill cuts the power");
        // members go first: the DC was not touched
        c.ok(vms_of(cx, "ls-stuck").len() == 2, format!("both still running: {:?}", vms_of(cx, "ls-stuck")));
        c.lacks(o, "shutting down DC");
        c.no_file(&st.join("CL.clean"));
        let i = run(cx, outs, &["save", "--lab", "ls-stuck"], &quick);
        let o = &outs[i].1;
        c.code(o, 1);
        c.has(o, "CL did not shut down within 2s: nothing was saved, lab ls-stuck is untouched and still running");
        c.has(o, "wtl stop --lab ls-stuck --kill cuts the power");
        c.ok(vms_of(cx, "ls-stuck").len() == 2, format!("both still running: {:?}", vms_of(cx, "ls-stuck")));
        c.no_file(&journal(cx, "ls-stuck"));
        let i = run(cx, outs, &["copy-thin", "--lab", "ls-stuck", "--name", "ls-stuck-c"], &quick);
        let o = &outs[i].1;
        c.code(o, 1);
        c.has(o, "nothing was copied, lab ls-stuck is untouched and still running");
        c.ok(o.stdout.is_empty(), format!("no name on stdout: {:?}", o.stdout));
        c.no_file(&cx.state("ls-stuck-c"));
        c.ok(tmp_left(cx).iter().all(|t| !t.contains("ls-stuck")), format!("staging left: {:?}", tmp_left(cx)));
        // the disks and variables are as they were (a running guest writes only its own boot
        // marker, which it did before this)
        let now = snap(&st);
        for f in ["CL-0.qcow2", "DC-0.qcow2", "CL-0-OVMF_VARS.fd", "CL.qcow2", "DC.qcow2"] {
            c.ok(now.contains_key(f) && now.get(f) == before.get(f), format!("{} untouched", f));
        }
        let i = run(cx, outs, &["stop", "--lab", "ls-stuck", "--kill"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(vms_of(cx, "ls-stuck").is_empty(), format!("--kill left VMs running: {:?}", vms_of(cx, "ls-stuck")));
        let i = run(cx, outs, &["reset", "--lab", "ls-stuck"], &[]);
        c.code(&outs[i].1, 0);
        // a stuck DC: the members are off (cleanly), the DC goes last and is still running
        let i = run(cx, outs, &["start", "--lab", "ls-stuck"], &[("FAKE_IGNORE_POWERDOWN", "ls-stuck-DC")]);
        c.code(&outs[i].1, 0);
        let before = snap(&st);
        let i = run(cx, outs, &["save", "--lab", "ls-stuck"], &quick);
        let o = &outs[i].1;
        c.code(o, 1);
        c.has(o, "DC did not shut down within 2s: nothing was saved, lab ls-stuck is untouched and still running");
        c.ok(vms_of(cx, "ls-stuck").len() == 1, format!("the DC still runs: {:?}", vms_of(cx, "ls-stuck")));
        c.file(&st.join("CL.clean"));
        c.no_file(&st.join("DC.clean"));
        c.ok(snap(&st) == before, "nothing saved");
        c.no_file(&journal(cx, "ls-stuck"));
        let i = run(cx, outs, &["stop", "--lab", "ls-stuck"], &quick);
        c.code(&outs[i].1, 1);
        c.has(&outs[i].1, "DC did not shut down within 2s");
        let i = run(cx, outs, &["stop", "--lab", "ls-stuck", "--kill"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab ls-stuck: power cut on DC.");
        c.ok(vms_of(cx, "ls-stuck").is_empty(), format!("--kill left VMs running: {:?}", vms_of(cx, "ls-stuck")));
        let i = run(cx, outs, &["reset", "--lab", "ls-stuck"], &[]);
        c.code(&outs[i].1, 0);
    });

    // ---------------------------------------------------------------- copy-thin

    scenario(&mut cx, "copy-thin: every row of the copy table; save of a copy; save of an original with copies", &|cx, c, outs| {
        let port = mk_lab(cx, "ls-copy", true);
        let st = cx.state("ls-copy");
        let i = run(cx, outs, &["build", "--lab", "ls-copy"], &[]);
        c.code(&outs[i].1, 0);
        let orig = snap(&st);
        let orig_cl0 = st.join("CL-0.qcow2");
        let orig_dc0 = st.join("DC-0.qcow2");

        // (1) an original without unsaved changes: the copy is an empty layer on its saved disks
        let i = run(cx, outs, &["copy-thin", "--lab", "ls-copy", "--name", "ls-copy-a", "--note", "plain"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.ok(o.stdout == "ls-copy-a\n", format!("stdout {:?} (want only the name)", o.stdout));
        c.has(o, "lab ls-copy-a: a thin copy of ls-copy (its saved state)");
        c.has(o, "lab ls-copy-a expires after 30d without use (wtl set --lab ls-copy-a --expires never keeps it)");
        let a = cx.state("ls-copy-a");
        c.backing(&a.join("CL-0.qcow2"), &orig_cl0);
        c.backing(&a.join("DC-0.qcow2"), &orig_dc0);
        c.ok(disk_content(&a.join("CL-0.qcow2")) == disk_content(&orig_cl0), "copy a = the original's saved state");
        c.no_file(&a.join("CL.qcow2")); // a copy starts without unsaved changes
        c.no_file(&st.join("CL.qcow2")); // and so does the source that had none
        c.content(&a.join("CL-0-OVMF_VARS.fd"), orig.get("CL-0-OVMF_VARS.fd").map(Vec::as_slice).unwrap_or_default());
        let ej = json_of(&a.join("env.json"));
        c.ok(
            ej["format"] == json!(2)
                && ej["lab"] == json!("ls-copy")
                && ej["parent"] == json!("ls-copy")
                && ej["expires"] == json!("30d")
                && ej["note"] == json!("plain"),
            format!("env.json {}", ej),
        );
        c.ok(ej["lan_port"].as_u64().is_some_and(|p| p != port as u64), format!("copy's own LAN port: {} (lab {})", ej["lan_port"], port));
        let zj = json_of(&a.join("0-state.json"));
        let oz = json_of(&st.join("0-state.json"));
        c.ok(zj["lab"] == json!("ls-copy-a") && zj["id"] != oz["id"] && !s(&zj, "id").is_empty(), format!("copy 0-state.json {}", zj));
        c.ok(tmp_left(cx).iter().all(|t| !t.contains("ls-copy")), format!("staging left: {:?}", tmp_left(cx)));

        // (2) an original with unsaved changes, running: stopped first, the copy gets them as
        // its saved state, the source keeps them unsaved
        let i = run(cx, outs, &["start", "--lab", "ls-copy"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["exec", "--lab", "ls-copy", "--on", "CL", "--run", "ipconfig"], &[]);
        c.code(&outs[i].1, 0);
        let src_cl = disk_content(&st.join("CL.qcow2"));
        let src_vars = text(&st.join("CL-OVMF_VARS.fd"));
        let i = run(cx, outs, &["copy-thin", "--lab", "ls-copy", "--name", "ls-copy-b"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.ok(o.stdout == "ls-copy-b\n", format!("stdout {:?}", o.stdout));
        c.has(o, "lab ls-copy is running: shutting it down first (copy-thin needs it stopped; it stays off)");
        c.has(o, "lab ls-copy-b: a thin copy of ls-copy (with its unsaved changes, as its saved state)");
        c.ok(vms_of(cx, "ls-copy").is_empty(), format!("copy-thin left VMs running: {:?}", vms_of(cx, "ls-copy")));
        let b = cx.state("ls-copy-b");
        c.backing(&b.join("CL-0.qcow2"), &orig_cl0);
        c.backing(&b.join("DC-0.qcow2"), &orig_dc0);
        c.ok(disk_content(&b.join("CL-0.qcow2")) == src_cl, format!("copy b {:?} (want {:?})", disk_content(&b.join("CL-0.qcow2")), src_cl));
        c.no_file(&b.join("CL.qcow2"));
        c.content(&b.join("CL-0-OVMF_VARS.fd"), src_vars.as_bytes());
        // the source: its saved state as built, its unsaved changes still there, cleanly off
        c.file(&st.join("CL.qcow2"));
        c.file(&st.join("CL.clean"));
        c.ok(disk_content(&st.join("CL.qcow2")) == src_cl, "the source keeps its unsaved changes");
        for f in ["CL-0.qcow2", "DC-0.qcow2", "CL-0-OVMF_VARS.fd"] {
            c.ok(snap(&st).get(f) == orig.get(f), format!("ls-copy {} unchanged by copy-thin", f));
        }

        // (3) a copy with saved state + unsaved changes, copied: flat on the original
        let i = run(cx, outs, &["start", "--lab", "ls-copy-b"], &[]);
        c.code(&outs[i].1, 0);
        c.backing(&b.join("CL.qcow2"), &b.join("CL-0.qcow2"));
        let i = run(cx, outs, &["stop", "--lab", "ls-copy-b"], &[]);
        c.code(&outs[i].1, 0);
        let b_cl = disk_content(&b.join("CL.qcow2"));
        let b_snap = snap(&b);
        let i = run(cx, outs, &["copy-thin", "--lab", "ls-copy-b", "--name", "ls-copy-c", "--expires", "never"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.ok(o.stdout == "ls-copy-c\n", format!("stdout {:?}", o.stdout));
        c.has(o, "lab ls-copy-c: a thin copy of ls-copy-b, made on ls-copy (with its unsaved changes, as its saved state)");
        c.has(o, "lab ls-copy-c never expires");
        let cc = cx.state("ls-copy-c");
        c.backing(&cc.join("CL-0.qcow2"), &orig_cl0);
        c.backing(&cc.join("DC-0.qcow2"), &orig_dc0);
        c.ok(disk_content(&cc.join("CL-0.qcow2")) == b_cl, format!("copy c {:?} (want {:?})", disk_content(&cc.join("CL-0.qcow2")), b_cl));
        c.ok(snap(&b) == b_snap, "the copied copy is untouched (saved and unsaved)");
        let ej = json_of(&cc.join("env.json"));
        c.ok(ej["lab"] == json!("ls-copy") && ej["parent"] == json!("ls-copy-b") && ej["expires"] == json!("never"), format!("env.json {}", ej));
        // (4) a copy with only its saved state, copied: also flat on the original
        let i = run(cx, outs, &["copy-thin", "--lab", "ls-copy-c"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        let d = o.stdout.trim().to_string();
        c.ok(
            d.len() == "ls-copy-".len() + 4 && d.starts_with("ls-copy-") && d.chars().skip(8).all(|ch| ch.is_ascii_alphanumeric()),
            format!("default name {:?}: the original's name + 4 characters", d),
        );
        c.has(o, &format!("lab {}: a thin copy of ls-copy-c, made on ls-copy (its saved state)", d));
        let dd = cx.state(&d);
        c.backing(&dd.join("CL-0.qcow2"), &orig_cl0);
        c.ok(disk_content(&dd.join("CL-0.qcow2")) == b_cl, "copy d = c's saved state");
        c.no_file(&cc.join("CL.qcow2"));

        // save of a copy (its original has copies): merged onto the original's disk, nothing
        // else changes
        let c_snap = snap(&cc);
        let i = run(cx, outs, &["save", "--lab", "ls-copy-b"], &[("WTL_TEST_NOW", "2031-02-03T04:05:06Z")]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab ls-copy-b saved");
        c.ok(json_of(&b.join("env.json"))["last_used"] == json!("2031-02-03T04:05:06Z"), format!("save is use: {}", json_of(&b.join("env.json"))));
        c.backing(&b.join("CL-0.qcow2"), &orig_cl0);
        c.backing(&b.join("DC-0.qcow2"), &orig_dc0);
        c.ok(disk_content(&b.join("CL-0.qcow2")) == b_cl, "b's saved state now has its changes");
        c.no_file(&b.join("CL.qcow2"));
        c.ok(snap(&cc) == c_snap, "a copy made from b is not affected by b's save");
        for f in ["CL-0.qcow2", "DC-0.qcow2", "CL-0-OVMF_VARS.fd"] {
            c.ok(snap(&st).get(f) == orig.get(f), format!("ls-copy {} unchanged by a copy's save", f));
        }
        // the copies still boot (their chains are whole)
        let i = run(cx, outs, &["start", "--lab", "ls-copy-c"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["stop", "--lab", "ls-copy-c"], &[]);
        c.code(&outs[i].1, 0);

        // save of the original with copies: refused, listing them; --delete-copies refuses
        // while one runs, then deletes them and saves
        let names = ["ls-copy-a", "ls-copy-b", "ls-copy-c", d.as_str()];
        let i = run(cx, outs, &["save", "--lab", "ls-copy"], &[]);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, "lab ls-copy has thin copies that read from it: ");
        c.has(o, "wtl save would break them: delete them first (wtl delete --lab NAME), or add --delete-copies");
        let line = o.text.lines().find(|l| l.contains("thin copies that read from it")).unwrap_or("").to_string();
        for n in names {
            c.ok(line.split([' ', '.']).any(|w| w == n), format!("{} listed: {}", n, line));
        }
        let i = run(cx, outs, &["start", "--lab", "ls-copy-a"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["save", "--lab", "ls-copy", "--delete-copies"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "--delete-copies: a copy is still running (ls-copy-a); stop it first");
        for n in names {
            c.file(&cx.state(n).join("env.json"));
        }
        let i = run(cx, outs, &["stop", "--lab", "ls-copy-a"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["save", "--lab", "ls-copy", "--delete-copies"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        for n in names {
            c.has(o, &format!("deleted thin copy {}", n));
            c.no_file(&cx.state(n));
        }
        c.has(o, "lab ls-copy saved");
        c.ok(disk_content(&orig_cl0) == src_cl, "the original's saved state has its changes");
        c.no_file(&st.join("CL.qcow2"));
        c.ok(vms_of(cx, "ls-copy").is_empty(), format!("running: {:?}", vms_of(cx, "ls-copy")));
    });

    scenario(&mut cx, "copy-thin: names in use and bad names are refused; build refuses a copy's name", &|cx, c, outs| {
        mk_lab(cx, "ls-names", false);
        let i = run(cx, outs, &["build", "--lab", "ls-names"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["copy-thin", "--lab", "ls-names", "--name", "ls-names-x"], &[]);
        c.code(&outs[i].1, 0);
        let x = cx.state("ls-names-x");
        let x_before = snap(&x);
        let x_env = text(&x.join("env.json"));
        let refuse = |c: &mut Check, outs: &mut Vec<(String, Out)>, name: &str, want: &str| {
            let i = run(cx, outs, &["copy-thin", "--lab", "ls-names", "--name", name], &[]);
            let o = &outs[i].1;
            c.code(o, 2);
            c.has(o, want);
            c.ok(o.stdout.is_empty(), format!("--name {:?}: nothing on stdout: {:?}", name, o.stdout));
        };
        // a lab folder (an original, a copy), a lab file
        refuse(c, outs, "ls-names", "there is a lab ls-names already (wtl list; wtl delete --lab ls-names deletes it)");
        refuse(c, outs, "ls-names-x", "there is a lab ls-names-x already");
        std::fs::copy(cx.root.join("labs/ls-names.json"), cx.root.join("labs/ls-names-file.json")).unwrap();
        refuse(c, outs, "ls-names-file", "ls-names-file is the name of a lab file (");
        // a built-in lab
        let i = run(cx, outs, &["copy-thin", "--lab", "ls-names", "--name", "single-2019"], &[]);
        let o = &outs[i].1;
        c.code(o, 2);
        c.ok(
            o.text.contains("single-2019 is the name of a lab file") || o.text.contains("there is a lab single-2019 already"),
            "built-in name refused",
        );
        c.no_file(&cx.state("single-2019").join("env.json"));
        // bad characters
        for bad in ["bad name", "a/b", ".hidden", "x:y"] {
            let i = run(cx, outs, &["copy-thin", "--lab", "ls-names", "--name", bad], &[]);
            c.code(&outs[i].1, 2);
            c.has(&outs[i].1, "A-Z a-z 0-9 . _ -");
        }
        c.ok(snap(&x) == x_before && text(&x.join("env.json")) == x_env, "the existing copy is untouched");
        c.ok(tmp_left(cx).iter().all(|t| !t.contains("ls-names")), format!("staging left: {:?}", tmp_left(cx)));
        // a lab file with a copy's name: --lab is ambiguous, build of it refused
        let lf = cx.root.join("labs/ls-names-x.json");
        std::fs::copy(cx.root.join("labs/ls-names.json"), &lf).unwrap();
        let i = run(cx, outs, &["build", "--lab", "ls-names-x"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "ls-names-x is both a thin copy (in ");
        let lfs = lf.to_string_lossy().into_owned();
        let i = run(cx, outs, &["build", "--lab", &lfs], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "a thin copy is called ls-names-x already: wtl build would make the lab ls-names-x from");
        c.ok(snap(&x) == x_before && text(&x.join("env.json")) == x_env, "build did not touch the copy");
        c.no_file(&x.join("PC.qcow2"));
        std::fs::remove_file(&lf).unwrap();
        let i = run(cx, outs, &["delete", "--lab", "ls-names-x"], &[]);
        c.code(&outs[i].1, 0);
        c.no_file(&x);
        c.ok(vms_of(cx, "ls-names").is_empty(), format!("running: {:?}", vms_of(cx, "ls-names")));
    });

    // ---------------------------------------------------------------- delete

    scenario(&mut cx, "delete: refused with copies; --delete-copies refuses a running one, then deletes them", &|cx, c, outs| {
        mk_lab(cx, "ls-del", false);
        let st = cx.state("ls-del");
        let i = run(cx, outs, &["build", "--lab", "ls-del"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["copy-thin", "--lab", "ls-del", "--name", "ls-del-a"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["start", "--lab", "ls-del-a"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["stop", "--lab", "ls-del-a"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["copy-thin", "--lab", "ls-del-a", "--name", "ls-del-b"], &[]);
        c.code(&outs[i].1, 0);
        c.backing(&cx.state("ls-del-b").join("PC-0.qcow2"), &st.join("PC-0.qcow2"));
        let i = run(cx, outs, &["delete", "--lab", "ls-del"], &[]);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, "lab ls-del has thin copies that read from it: ");
        c.has(o, "ls-del-a");
        c.has(o, "ls-del-b");
        c.has(o, "or add --delete-copies");
        c.file(&st.join("PC-0.qcow2"));
        // deleting one copy never affects another (b sits on the original, not on a)
        let i = run(cx, outs, &["delete", "--lab", "ls-del-a"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab ls-del-a deleted");
        c.no_file(&cx.state("ls-del-a"));
        let i = run(cx, outs, &["start", "--lab", "ls-del-b"], &[]);
        c.code(&outs[i].1, 0);
        // a running copy is not deleted, and --delete-copies refuses while one runs
        let i = run(cx, outs, &["delete", "--lab", "ls-del-b"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "lab ls-del-b is running: wtl stop --lab ls-del-b first");
        let i = run(cx, outs, &["delete", "--lab", "ls-del", "--delete-copies"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "--delete-copies: a copy is still running (ls-del-b); stop it first");
        c.file(&cx.state("ls-del-b").join("PC-0.qcow2"));
        c.file(&st.join("PC-0.qcow2"));
        let i = run(cx, outs, &["stop", "--lab", "ls-del-b"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["delete", "--lab", "ls-del", "--delete-copies"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "deleted thin copy ls-del-b");
        c.has(o, "lab ls-del deleted");
        c.no_file(&cx.state("ls-del-b"));
        c.no_file(&st);
        c.ok(vms_of(cx, "ls-del").is_empty(), format!("running: {:?}", vms_of(cx, "ls-del")));
    });

    // ---------------------------------------------------------------- locks

    scenario(&mut cx, "locks: a busy save makes other commands fail at once, naming it", &|cx, c, outs| {
        mk_lab(cx, "ls-lock", true);
        let st = cx.state("ls-lock");
        let i = run(cx, outs, &["build", "--lab", "ls-lock"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["start", "--lab", "ls-lock"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["stop", "--lab", "ls-lock"], &[]);
        c.code(&outs[i].1, 0);
        // a save whose merge takes 5 s per machine
        let lockf = sd(cx).join("+wtl/locks/ls-lock.live");
        let child = cx.spawn_lab(&["save", "--lab", "ls-lock"], &[("FAKE_IMG_SLEEP", "commit:5000")]);
        let holder = format!("wtl save (pid {})", child.id());
        c.ok(wait_until(20, &|| text(&lockf).contains(&holder)), format!("the save's lock: {:?}", text(&lockf)));
        let t0 = Instant::now();
        let i = run(cx, outs, &["start", "--lab", "ls-lock"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, &format!("lab ls-lock is in use: {} is using it now; try again when it is done", holder));
        let i = run(cx, outs, &["copy-thin", "--lab", "ls-lock", "--name", "ls-lock-x"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, &format!("lab ls-lock is in use: {}", holder));
        c.no_file(&cx.state("ls-lock-x"));
        let i = run(cx, outs, &["reset", "--lab", "ls-lock"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, &format!("lab ls-lock is in use: {}", holder));
        let i = run(cx, outs, &["delete", "--lab", "ls-lock"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, &format!("lab ls-lock is in use: {} is using its saved state now", holder));
        // a read-only command still works
        let i = run(cx, outs, &["status", "--lab", "ls-lock"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(t0.elapsed() < Duration::from_secs(5), format!("refusals must not wait for the lock ({:?})", t0.elapsed()));
        let out = child.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        c.ok(out.status.code() == Some(0) && err.contains("lab ls-lock saved"), format!("the busy save: {:?} {}", out.status, err));
        c.no_file(&st.join("CL.qcow2"));
        c.ok(text(&lockf).is_empty(), format!("an exclusive lock's holder text is cleared on release: {:?}", text(&lockf)));
        // a save of a copy reads its original's saved state (shared): saving the original is
        // refused meanwhile, and so is deleting the copy
        let i = run(cx, outs, &["copy-thin", "--lab", "ls-lock", "--name", "ls-lock-c"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["start", "--lab", "ls-lock-c"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["stop", "--lab", "ls-lock-c"], &[]);
        c.code(&outs[i].1, 0);
        let clock = sd(cx).join("+wtl/locks/ls-lock-c.saved");
        let child = cx.spawn_lab(&["save", "--lab", "ls-lock-c"], &[("FAKE_IMG_SLEEP", "commit:5000")]);
        let holder = format!("wtl save (pid {})", child.id());
        c.ok(wait_until(20, &|| text(&clock).contains(&holder)), format!("the copy's save lock: {:?}", text(&clock)));
        let i = run(cx, outs, &["save", "--lab", "ls-lock", "--delete-copies"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "lab ls-lock is in use: another wtl is using its saved state now; try again when it is done");
        let i = run(cx, outs, &["delete", "--lab", "ls-lock-c"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, &format!("lab ls-lock-c is in use: {} is using its saved state now", holder));
        let out = child.wait_with_output().unwrap();
        c.ok(out.status.code() == Some(0), format!("the copy's save: {:?} {}", out.status, String::from_utf8_lossy(&out.stderr)));
        c.file(&cx.state("ls-lock-c").join("env.json"));
        let i = run(cx, outs, &["delete", "--lab", "ls-lock", "--delete-copies"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(vms_of(cx, "ls-lock").is_empty(), format!("running: {:?}", vms_of(cx, "ls-lock")));
    });

    // ---------------------------------------------------------------- crashes

    scenario(&mut cx, "crash during save at each point: the next command rolls forward, never a mix", &|cx, c, outs| {
        mk_lab(cx, "ls-crash", true);
        let st = cx.state("ls-crash");
        let i = run(cx, outs, &["build", "--lab", "ls-crash"], &[]);
        c.code(&outs[i].1, 0);
        for at in ["save:staged", "save:journal", "save:swapped-DC", "save:swapped-CL"] {
            let i = run(cx, outs, &["start", "--lab", "ls-crash"], &[]);
            c.code(&outs[i].1, 0);
            let i = run(cx, outs, &["stop", "--lab", "ls-crash"], &[]);
            c.code(&outs[i].1, 0);
            let old = snap(&st);
            // the state a finished save gives
            let (want_cl, want_dc) = (disk_content(&st.join("CL.qcow2")), disk_content(&st.join("DC.qcow2")));
            let want_vars = text(&st.join("CL-OVMF_VARS.fd"));
            let i = run(cx, outs, &["save", "--lab", "ls-crash"], &[("WTL_TEST_CRASH_AT", at)]);
            let o = &outs[i].1;
            c.code(o, 99);
            c.has(o, &format!("wtl: test crash at {}", at));
            let journaled = at != "save:staged";
            c.ok(journal(cx, "ls-crash").is_file() == journaled, format!("{}: journal there: {}", at, journal(cx, "ls-crash").is_file()));
            c.ok(tmp_left(cx).iter().any(|t| t.starts_with("save-ls-crash-")), format!("{}: staging folder {:?}", at, tmp_left(cx)));
            if at == "save:swapped-DC" {
                // halfway: DC's saved disk is the new one, CL's still the old one
                c.ok(disk_content(&st.join("DC-0.qcow2")) == want_dc, "DC swapped");
                c.ok(snap(&st).get("CL-0.qcow2") == old.get("CL-0.qcow2"), "CL not swapped yet");
            }
            // the next command that locks the lab finishes (or, before the journal, forgets) it
            let i = run(cx, outs, &["stop", "--lab", "ls-crash"], &[]);
            let o = &outs[i].1;
            c.code(o, 0);
            c.no_file(&journal(cx, "ls-crash"));
            c.ok(tmp_left(cx).iter().all(|t| !t.contains("ls-crash")), format!("{}: staging left {:?}", at, tmp_left(cx)));
            if journaled {
                c.has(o, "lab ls-crash: finishing its save that was interrupted");
                c.ok(disk_content(&st.join("CL-0.qcow2")) == want_cl, format!("{}: CL-0 {:?}", at, disk_content(&st.join("CL-0.qcow2"))));
                c.ok(disk_content(&st.join("DC-0.qcow2")) == want_dc, format!("{}: DC-0 is the new one", at));
                c.backing(&st.join("CL-0.qcow2"), &cx.root.join("images/win11-client.qcow2"));
                c.backing(&st.join("DC-0.qcow2"), &cx.root.join("images/2019-dc.qcow2"));
                c.no_file(&st.join("CL.qcow2"));
                c.no_file(&st.join("DC.qcow2"));
                c.content(&st.join("CL-0-OVMF_VARS.fd"), want_vars.as_bytes());
                c.ok(!st.join("CL-OVMF_VARS.fd").exists() || text(&st.join("CL-OVMF_VARS.fd")) == want_vars, format!("{}: current vars", at));
            } else {
                c.has(o, "(left by a wtl that did not finish)");
                c.ok(snap(&st) == old, format!("{}: the lab is as before (old state, unsaved changes kept)", at));
                // and a save now works
                let i = run(cx, outs, &["save", "--lab", "ls-crash"], &[]);
                c.code(&outs[i].1, 0);
                c.ok(disk_content(&st.join("CL-0.qcow2")) == want_cl, "saved after the crash");
            }
            let i = run(cx, outs, &["save", "--lab", "ls-crash"], &[]);
            c.has(&outs[i].1, "nothing to save");
        }
        // killed again while finishing the interrupted save: the one after that finishes it
        let i = run(cx, outs, &["start", "--lab", "ls-crash"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["stop", "--lab", "ls-crash"], &[]);
        c.code(&outs[i].1, 0);
        let want_cl = disk_content(&st.join("CL.qcow2"));
        let want_dc = disk_content(&st.join("DC.qcow2"));
        let i = run(cx, outs, &["save", "--lab", "ls-crash"], &[("WTL_TEST_CRASH_AT", "save:journal")]);
        c.code(&outs[i].1, 99);
        let i = run(cx, outs, &["stop", "--lab", "ls-crash"], &[("WTL_TEST_CRASH_AT", "save:swapped-DC")]);
        c.code(&outs[i].1, 99);
        c.has(&outs[i].1, "lab ls-crash: finishing its save that was interrupted");
        c.file(&journal(cx, "ls-crash"));
        let i = run(cx, outs, &["stop", "--lab", "ls-crash"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab ls-crash: finishing its save that was interrupted");
        c.no_file(&journal(cx, "ls-crash"));
        c.ok(disk_content(&st.join("CL-0.qcow2")) == want_cl && disk_content(&st.join("DC-0.qcow2")) == want_dc, "rolled forward twice: the new state");
        c.no_file(&st.join("CL.qcow2"));
        c.ok(tmp_left(cx).iter().all(|t| !t.contains("ls-crash")), format!("staging left {:?}", tmp_left(cx)));
        // it still boots on the result
        let i = run(cx, outs, &["start", "--lab", "ls-crash"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["reset", "--lab", "ls-crash"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(vms_of(cx, "ls-crash").is_empty(), format!("running: {:?}", vms_of(cx, "ls-crash")));
    });

    scenario(&mut cx, "crash during copy-thin: no half copy, the source unchanged, the next command cleans up", &|cx, c, outs| {
        mk_lab(cx, "ls-ccrash", true);
        let st = cx.state("ls-ccrash");
        let i = run(cx, outs, &["build", "--lab", "ls-ccrash"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["start", "--lab", "ls-ccrash"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["stop", "--lab", "ls-ccrash"], &[]);
        c.code(&outs[i].1, 0);
        let old = snap(&st);
        for at in ["copy:staged", "copy:before-rename"] {
            let i = run(cx, outs, &["copy-thin", "--lab", "ls-ccrash", "--name", "ls-ccrash-x"], &[("WTL_TEST_CRASH_AT", at)]);
            let o = &outs[i].1;
            c.code(o, 99);
            c.has(o, &format!("wtl: test crash at {}", at));
            c.ok(o.stdout.is_empty(), format!("{}: no name on stdout: {:?}", at, o.stdout));
            c.no_file(&cx.state("ls-ccrash-x"));
            c.ok(tmp_left(cx).iter().any(|t| t.starts_with("copy-ls-ccrash-x-")), format!("{}: staging folder {:?}", at, tmp_left(cx)));
            c.ok(snap(&st) == old, format!("{}: the source is unchanged", at));
            // `list` never sees the half copy
            let i = run(cx, outs, &["list"], &[]);
            c.code(&outs[i].1, 0);
            c.lacks(&outs[i].1, "ls-ccrash-x");
            // the next command that locks a lab deletes the dead wtl's staging folder
            let i = run(cx, outs, &["stop", "--lab", "ls-ccrash"], &[]);
            c.code(&outs[i].1, 0);
            c.has(&outs[i].1, "(left by a wtl that did not finish)");
            c.ok(tmp_left(cx).iter().all(|t| !t.contains("ls-ccrash")), format!("{}: staging left {:?}", at, tmp_left(cx)));
        }
        // the name is free: the copy can be made now
        let i = run(cx, outs, &["copy-thin", "--lab", "ls-ccrash", "--name", "ls-ccrash-x"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(outs[i].1.stdout == "ls-ccrash-x\n", format!("stdout {:?}", outs[i].1.stdout));
        c.ok(disk_content(&cx.state("ls-ccrash-x").join("CL-0.qcow2")) == disk_content(&st.join("CL.qcow2")), "copy has the unsaved changes");
        let i = run(cx, outs, &["delete", "--lab", "ls-ccrash", "--delete-copies"], &[]);
        c.code(&outs[i].1, 0);
    });

    // ---------------------------------------------------------------- disk space

    scenario(&mut cx, "a full disk (ENOSPC) or too little free space: save/copy-thin fail, the lab is as before", &|cx, c, outs| {
        mk_lab(cx, "ls-full", true);
        let st = cx.state("ls-full");
        let i = run(cx, outs, &["build", "--lab", "ls-full"], &[]);
        c.code(&outs[i].1, 0);
        // a copy with a saved state of its own and unsaved changes on top
        let i = run(cx, outs, &["copy-thin", "--lab", "ls-full", "--name", "ls-full-c"], &[]);
        c.code(&outs[i].1, 0);
        let cp = cx.state("ls-full-c");
        for _ in 0..2 {
            let i = run(cx, outs, &["start", "--lab", "ls-full-c"], &[]);
            c.code(&outs[i].1, 0);
            let i = run(cx, outs, &["save", "--lab", "ls-full-c"], &[]);
            c.code(&outs[i].1, 0);
        }
        let i = run(cx, outs, &["start", "--lab", "ls-full-c"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["stop", "--lab", "ls-full-c"], &[]);
        c.code(&outs[i].1, 0);
        let (old, old_c) = (snap(&st), snap(&cp));
        let unchanged = |c: &mut Check, what: &str| {
            c.ok(snap(&st) == old, format!("{}: ls-full is as before", what));
            c.ok(snap(&cp) == old_c, format!("{}: ls-full-c is as before", what));
            c.no_file(&journal(cx, "ls-full"));
            c.no_file(&journal(cx, "ls-full-c"));
            c.ok(tmp_left(cx).iter().all(|t| !t.contains("ls-full")), format!("{}: staging left {:?}", what, tmp_left(cx)));
            c.no_file(&cx.state("ls-full-n"));
        };
        // qemu-img runs out of space while merging: the save of a copy, a copy of a copy
        let full = [("FAKE_IMG_FAIL", "commit")];
        let i = run(cx, outs, &["save", "--lab", "ls-full-c"], &full);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, "saving lab ls-full-c failed; it is unchanged");
        c.has(o, "No space left on device");
        unchanged(c, "save ENOSPC");
        let i = run(cx, outs, &["copy-thin", "--lab", "ls-full-c", "--name", "ls-full-n"], &full);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, "copying lab ls-full-c failed; nothing was made, ls-full-c is unchanged");
        c.has(o, "No space left on device");
        c.ok(o.stdout.is_empty(), format!("no name on stdout: {:?}", o.stdout));
        unchanged(c, "copy-thin ENOSPC");
        // too little free space: refused before staging, with a message
        let low = [("WTL_TEST_FREE_BYTES", "1000")];
        let i = run(cx, outs, &["save", "--lab", "ls-full-c"], &low);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, "not enough disk space: saving lab ls-full-c needs up to ");
        c.has(o, "is free (nothing was changed)");
        unchanged(c, "save low space");
        let i = run(cx, outs, &["copy-thin", "--lab", "ls-full-c", "--name", "ls-full-n"], &low);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, "not enough disk space: copying lab ls-full-c needs up to ");
        c.has(o, "is free (nothing was changed)");
        unchanged(c, "copy-thin low space");
        // with enough, both work
        let plenty = [("WTL_TEST_FREE_BYTES", "100000000000")];
        let i = run(cx, outs, &["copy-thin", "--lab", "ls-full-c", "--name", "ls-full-n"], &plenty);
        c.code(&outs[i].1, 0);
        c.ok(disk_content(&cx.state("ls-full-n").join("CL-0.qcow2")) == disk_content(&cp.join("CL.qcow2")), "the copy of the copy");
        let i = run(cx, outs, &["save", "--lab", "ls-full-c"], &plenty);
        c.code(&outs[i].1, 0);
        c.no_file(&cp.join("CL.qcow2"));
        // the original's own save, out of space: unchanged too (its copies deleted first)
        let i = run(cx, outs, &["delete", "--lab", "ls-full-c"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["delete", "--lab", "ls-full-n"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["start", "--lab", "ls-full"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["stop", "--lab", "ls-full"], &[]);
        c.code(&outs[i].1, 0);
        let old = snap(&st);
        let i = run(cx, outs, &["save", "--lab", "ls-full"], &full);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "saving lab ls-full failed; it is unchanged");
        c.has(&outs[i].1, "No space left on device");
        c.ok(snap(&st) == old, "the original is as before");
        c.no_file(&journal(cx, "ls-full"));
        c.ok(tmp_left(cx).iter().all(|t| !t.contains("ls-full")), format!("staging left {:?}", tmp_left(cx)));
        let i = run(cx, outs, &["save", "--lab", "ls-full"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["delete", "--lab", "ls-full"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(vms_of(cx, "ls-full").is_empty(), format!("running: {:?}", vms_of(cx, "ls-full")));
    });
}
