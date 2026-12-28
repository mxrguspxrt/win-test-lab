// Scenarios included into main() of tests/fake_lab.rs; they run in file order.
{
    scenario(&mut cx, "start, stop (clean), start again with the unsaved changes, reset", &|cx, c, outs| {
        let st = cx.state("tri");
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(cx.live_fakes().is_empty(), format!("build left VMs running: {:?}", cx.live_fakes()));
        // a built lab starts on its saved state (start never builds, never runs steps)
        let i = run(cx, outs, &["start", "--lab", "tri"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "lab tri: starting DC CL1 CL2 (from its saved state)");
        c.has(o, "CL2 ready");
        c.has(o, "  lab tri: domain lab.local");
        c.lacks(o, "building lab");
        c.lacks(o, "running ");
        let iso = IsoReader::open(&st.join("CL1.iso"), true).unwrap();
        let j: Value = serde_json::from_slice(iso.read("LAB/lab.json").unwrap()).unwrap();
        c.ok(j.get("run").is_none_or(Value::is_null), "start must not carry a run");
        c.ok(!st.join("mount-CL1-X.iso").exists(), "old mount discs are removed");
        c.ok(cx.live_fakes().len() == 3, format!("running VMs: {:?}", cx.live_fakes()));
        for vm in ["DC", "CL1", "CL2"] {
            c.file(&st.join(format!("{}.qcow2", vm)));
            c.backing(&st.join(format!("{}.qcow2", vm)), &st.join(format!("{}-0.qcow2", vm)));
            c.no_file(&st.join(format!("{}.clean", vm))); // removed at boot
        }
        // a second start leaves the running machines alone
        let i = run(cx, outs, &["start", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab tri is running already");
        c.ok(cx.live_fakes().len() == 3, format!("running VMs after a second start: {:?}", cx.live_fakes()));
        let boots = |vm: &str| disk_content(&st.join(format!("{}.qcow2", vm))).keys().filter(|k| k.starts_with("boot.")).count();
        let cl1_boots = boots("CL1");
        // stop: cleanly, members first, the DC last; the changes are kept
        let i = run(cx, outs, &["stop", "--lab", "tri"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "lab tri is off (its unsaved changes are kept)");
        c.ok(
            o.text.find("shutting down CL1 CL2").unwrap_or(usize::MAX) < o.text.find("shutting down DC").unwrap_or(0),
            "the members shut down before the DC",
        );
        c.ok(cx.live_fakes().is_empty(), format!("still running after stop: {:?}", cx.live_fakes()));
        for vm in ["DC", "CL1", "CL2"] {
            c.file(&st.join(format!("{}.qcow2", vm))); // stop keeps the changes
            c.file(&st.join(format!("{}.clean", vm))); // Windows powered off
            c.no_file(&st.join(format!("{}.pid", vm)));
        }
        let i = run(cx, outs, &["status", "--lab", "tri"], &[]);
        c.has(&outs[i].1, "off, unsaved changes");
        // start again: on the same overlays (one more boot on the same disk)
        let i = run(cx, outs, &["start", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab tri: starting DC CL1 CL2 (with its unsaved changes)");
        c.ok(boots("CL1") == cl1_boots + 1, format!("CL1 boots on its overlay: {} then {}", cl1_boots, boots("CL1")));
        // reset: power off, back to the saved state
        let i = run(cx, outs, &["reset", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab tri is back at its saved state (off); its unsaved changes are gone");
        c.ok(cx.live_fakes().is_empty(), format!("still running after reset: {:?}", cx.live_fakes()));
        for vm in ["DC", "CL1", "CL2"] {
            c.no_file(&st.join(format!("{}.qcow2", vm)));
            c.file(&st.join(format!("{}-0.qcow2", vm)));
        }
        // the current UEFI vars go too; the saved ones stay (the next start copies them)
        c.no_file(&st.join("CL2-OVMF_VARS.fd"));
        c.file(&st.join("CL2-0-OVMF_VARS.fd"));
        let i = run(cx, outs, &["status", "--lab", "tri"], &[]);
        c.has(&outs[i].1, "off, no unsaved changes");
        // the 0.8.0 forms still work, each with its replacement
        let i = run(cx, outs, &["restore", "tri"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "wtl: deprecated, use: wtl reset --lab tri");
    });

    scenario(&mut cx, "VNC: a display taken after wtl picked it -> QEMU's next free one is shown", &|cx, c, outs| {
        // another program (another lab booting) takes the display between wtl's check and
        // QEMU's start: QEMU moves on (to=99), and wtl reports the port QEMU really has
        let _ = run(cx, outs, &["build", "--lab", "tri"], &[]);
        let i = run(cx, outs, &["start", "--lab", "tri"], &[("FAKE_VNC_STEAL", "1")]);
        let o = &outs[i].1;
        c.code(o, 0);
        let argv = std::fs::read_to_string(&cx.fake_log).unwrap_or_default();
        let line = argv.lines().rfind(|l| l.contains("lab-tri-CL1")).unwrap_or("").replace('\u{1f}', " ");
        let asked: Option<u16> = line.split("-vnc 127.0.0.1:").nth(1).and_then(|r| r.split(",to=99").next()).and_then(|n| n.parse().ok());
        c.ok(asked.is_some(), format!("CL1 argv should have -vnc 127.0.0.1:N,to=99: {}", line));
        let shown: Option<u16> =
            o.text.lines().find_map(|l| l.split("CL1 started (VNC 127.0.0.1:").nth(1)).and_then(|r| r.trim_end_matches(')').parse().ok());
        c.ok(
            matches!((asked, shown), (Some(a), Some(s)) if s > 5900 + a),
            format!("asked display {:?}, shown port {:?}: should be past the stolen one", asked, shown),
        );
        let vnc_file = std::fs::read_to_string(cx.state("tri").join("CL1.vnc")).unwrap_or_default();
        c.ok(shown.is_some_and(|p| vnc_file.trim() == format!("VNC 127.0.0.1:{}", p)), format!("CL1.vnc {:?}", vnc_file));
        let i = run(cx, outs, &["status", "--lab", "tri"], &[]);
        c.has(&outs[i].1, vnc_file.trim());
        // status --json carries it per machine too
        let i = run(cx, outs, &["status", "--lab", "tri", "--on", "CL1", "--json"], &[]);
        let j: Value = serde_json::from_str(&outs[i].1.stdout).unwrap_or(Value::Null);
        c.ok(j["machines"][0]["vnc"].as_str() == Some(vnc_file.trim()), format!("status --json: {}", j["machines"]));
        let i = run(cx, outs, &["reset", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
    });

    scenario(&mut cx, "rebuild deletes the saved state and builds it again; build of a built lab does nothing", &|cx, c, outs| {
        let st = cx.state("tri");
        let _ = run(cx, outs, &["build", "--lab", "tri"], &[]);
        let id0 = std::fs::read_to_string(st.join("0-state.json")).unwrap_or_default();
        // built already: nothing to do
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab tri is built already");
        c.lacks(&outs[i].1, "building lab");
        // rebuild refuses while the lab runs (the changes would go without a word)
        let _ = run(cx, outs, &["start", "--lab", "tri"], &[]);
        let i = run(cx, outs, &["rebuild", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "lab tri is running: wtl stop --lab tri first");
        c.ok(cx.live_fakes().len() == 3, "a refused rebuild left the lab running");
        c.file(&st.join("CL1.qcow2"));
        let _ = run(cx, outs, &["stop", "--lab", "tri"], &[]);
        let i = run(cx, outs, &["rebuild", "--lab", "tri"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "lab tri: deleted (its results stay); building it again");
        c.has(o, "=== building lab tri (domain lab.local; 3 machines, once) ===");
        c.has(o, "lab tri is built (3 machines)");
        c.file(&st.join("0-state.json"));
        c.ok(std::fs::read_to_string(st.join("0-state.json")).unwrap_or_default() != id0, "a rebuild writes a new 0-state.json");
        for vm in ["DC", "CL1", "CL2"] {
            c.no_file(&st.join(format!("{}.qcow2", vm))); // the unsaved changes are gone
            c.file(&st.join(format!("{}-0.qcow2", vm)));
            c.file(&st.join(format!("{}.clean", vm)));
            // a fresh saved disk: one build boot, nothing of the earlier starts
            let boots = disk_content(&st.join(format!("{}-0.qcow2", vm))).keys().filter(|k| k.starts_with("boot.")).count();
            c.ok(boots == 1, format!("{}-0.qcow2 has {} boots after the rebuild (want 1)", vm, boots));
        }
        c.file(&st.join("CL2-0-OVMF_VARS.fd"));
        c.ok(cx.live_fakes().is_empty(), format!("rebuild left VMs running: {:?}", cx.live_fakes()));
        // the 0.8.0 forms: `prepare` is build, `rebuild LAB` now builds too
        let i = run(cx, outs, &["prepare", "tri"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "wtl: deprecated, use: wtl build --lab tri");
        c.has(&outs[i].1, "lab tri is built already");
        // `reset LAB` was 0.8.0's alias of rebuild: now a usage error naming both
        let i = run(cx, outs, &["reset", "tri"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "wtl reset --lab tri");
        c.has(&outs[i].1, "wtl rebuild --lab tri");
        c.file(&st.join("0-state.json"));
    });

    scenario(&mut cx, "a home that is not a checkout: built-in labs + scripts, wtl.json", &|cx, c, outs| {
        // what `cargo install` users get: no checkout anywhere, only the program
        let h = cx.tmp.join("plain home");
        let _ = std::fs::remove_dir_all(&h);
        std::fs::create_dir_all(&h).unwrap();
        let hs = h.to_string_lossy().into_owned();
        let i = run(cx, outs, &["home"], &[("WTL_HOME", &hs)]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, &format!("home        {}", hs));
        c.has(&outs[i].1, "guest scripts and OS table built into wtl");
        c.has(&outs[i].1, &format!("state_dir   {}/labs/state", hs));
        // a built-in lab, written into its state folder
        let i = run(cx, outs, &["status", "--lab", "single-2019"], &[("WTL_HOME", &hs)]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab single-2019 (");
        c.has(&outs[i].1, "  not built (wtl build --lab single-2019)");
        c.file(&h.join("labs/state/single-2019/single-2019.json"));
        // start never builds: it says what to run
        let i = run(cx, outs, &["start", "--lab", "single-2019"], &[("WTL_HOME", &hs)]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "lab single-2019 is not built: run wtl build --lab single-2019");
        c.ok(cx.live_fakes().is_empty(), "start booted a lab that is not built");
        // wtl.json moves a folder, relative to itself; a WTL_* variable beats it
        std::fs::write(h.join("wtl.json"), "{ \"state_dir\": \"../plain state\" }\n").unwrap();
        let i = run(cx, outs, &["home"], &[("WTL_HOME", &hs)]);
        c.has(&outs[i].1, &format!("state_dir   {}  [{}]", cx.tmp.join("plain state").display(), h.join("wtl.json").display()));
        let i = run(cx, outs, &["home"], &[("WTL_HOME", &hs), ("WTL_STATE_DIR", "/elsewhere")]);
        c.has(&outs[i].1, "state_dir   /elsewhere  [WTL_STATE_DIR]");
        // a bad key in wtl.json is an error, not ignored
        std::fs::write(h.join("wtl.json"), "{ \"state_dirr\": \"x\" }\n").unwrap();
        let i = run(cx, outs, &["home"], &[("WTL_HOME", &hs)]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "unknown field `state_dirr`");
        let _ = std::fs::remove_file(h.join("wtl.json"));
        // --home is WTL_HOME
        let i = run(cx, outs, &["--home", &hs, "home"], &[]);
        c.has(&outs[i].1, &format!("home        {}", hs));
        // `wtl build-image` is what a build starts for a missing base image
        let i = run(cx, outs, &["build-image", "--help"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "install Windows into a base image");
        c.has(&outs[i].1, "--replace");
        c.has(&outs[i].1, "--delete-labs");
    });

    scenario(&mut cx, "JSON lab: missing base images are installed first; build-image --replace", &|cx, c, outs| {
        let img = cx.root.join("images/2016.qcow2");
        let calls_log = cx.root.join("images/build-calls.log");
        let calls = || -> Vec<String> { std::fs::read_to_string(&calls_log).unwrap_or_default().lines().map(str::to_string).collect() };
        // a lab of an earlier scenario run, so this one starts from no image
        let _ = run(cx, outs, &["delete", "--lab", "fresh", "--delete-copies"], &[]);
        let _ = std::fs::remove_file(&img);
        let _ = std::fs::remove_file(&calls_log);
        let i = run(cx, outs, &["build", "--lab", "fresh"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "installing Windows for: 2016 (unattended; no updates, ~10-30 min)");
        c.has(o, "[2016] installing 2016 into 2016.qcow2");
        c.has(o, "lab fresh is built (3 machines)");
        // the DC and both members share one (generalized) image: one build; no updates by default
        c.ok(calls() == ["--os 2016 --name 2016 --computer-name WTL-2016"], format!("image builder calls: {:?}", calls()));
        c.file(&cx.state("fresh").join("build-2016.log"));
        for vm in ["DC", "A", "B"] {
            c.backing(&cx.state("fresh").join(format!("{}-0.qcow2", vm)), &img);
        }
        // already there: a rebuild does not install again (and --updates changes nothing then)
        let i = run(cx, outs, &["rebuild", "--lab", "fresh", "--updates"], &[]);
        c.code(&outs[i].1, 0);
        c.lacks(&outs[i].1, "installing Windows");
        c.has(&outs[i].1, "lab fresh is built (3 machines)");
        c.ok(calls().len() == 1, format!("image builder calls: {:?}", calls()));

        // replacing the image: the labs built on it (and their thin copies) read from it
        let i = run(cx, outs, &["copy-thin", "--lab", "fresh", "--name", "fresh-img"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(outs[i].1.stdout.trim() == "fresh-img", format!("copy-thin stdout {:?}", outs[i].1.stdout));
        let img_before = std::fs::read(&img).unwrap_or_default();
        let i = run(cx, outs, &["build-image", "--os", "2016", "--replace"], &[]);
        let o = &outs[i].1;
        c.code(o, 2);
        // the original and its thin copy (which reads the image through the original's disks)
        c.has(o, &format!("labs are built on {}: fresh fresh-img; replacing it would break them", img.display()));
        c.has(o, "Add --delete-labs");
        c.lacks(o, "=== building");
        c.file(&cx.state("fresh").join("0-state.json"));
        c.file(&cx.state("fresh-img").join("env.json"));
        c.content(&img, &img_before);
        // --delete-labs needs --replace
        let i = run(cx, outs, &["build-image", "--os", "2016", "--delete-labs"], &[]);
        c.code(&outs[i].1, 2);
        // --delete-labs: the labs go only once the new image is installed. The fake suite cannot
        // install Windows (no ISO here): the install fails first, and nothing is deleted
        let i = run(cx, outs, &["build-image", "--os", "2016", "--replace", "--delete-labs"], &[]);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, "no ISO for");
        c.lacks(o, "deleted lab");
        c.file(&cx.state("fresh").join("0-state.json"));
        c.file(&cx.state("fresh-img").join("env.json"));
        c.content(&img, &img_before);
        // a running copy: --delete-labs refuses at once, naming it (before any install)
        let i = run(cx, outs, &["start", "--lab", "fresh-img"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["build-image", "--os", "2016", "--replace", "--delete-labs"], &[]);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, "--delete-labs: a lab built on ");
        c.has(o, "is running (fresh-img); stop it first");
        c.lacks(o, "=== building");
        c.ok(cx.live_fakes().len() == 3, format!("the running copy was touched: {:?}", cx.live_fakes()));
        let i = run(cx, outs, &["stop", "--lab", "fresh-img"], &[]);
        c.code(&outs[i].1, 0);

        // the 0.8.0 positional form: updates on, with its replacement named
        let i = run(cx, outs, &["build-image", "2016"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "wtl: deprecated, use: wtl build-image --os 2016 --updates");
        c.has(o, &format!("{} already exists", img.display()));
        c.content(&img, &img_before);

        // a fresh install with --updates passes it to the image builder
        let i = run(cx, outs, &["delete", "--lab", "fresh"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "fresh-img");
        let i = run(cx, outs, &["delete", "--lab", "fresh", "--delete-copies"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "deleted thin copy fresh-img");
        c.no_file(&cx.state("fresh"));
        c.no_file(&cx.state("fresh-img"));
        let _ = std::fs::remove_file(&img);
        let i = run(cx, outs, &["build", "--lab", "fresh", "--updates"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "installing Windows for: 2016 (unattended; with Windows Update, hours)");
        c.ok(calls().last().map(String::as_str) == Some("--os 2016 --name 2016 --computer-name WTL-2016 --updates"), format!("image builder calls: {:?}", calls()));
        c.ok(cx.live_fakes().is_empty(), format!("VMs left running: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "mixed CPUs: an x64 DC and an arm64 member in one domain", &|cx, c, outs| {
        let conf = cx.cfg(
            "armmix.json",
            "{ \"lab\": \"armmix\", \"mount\": { \"X\": \"../app\" }, \"steps\": [\n\
               { \"on\": \"ARM1\", \"run\": \"X:/smoke.exe\" } ] }\n",
        );
        let i = run(cx, outs, &["build", "--lab", "armmix"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "[ARM1 logon] X:\\smoke.exe -> exit 0");
        let argv = std::fs::read_to_string(&cx.fake_log).unwrap_or_default();
        let line = |vm: &str| argv.lines().rfind(|l| l.contains(vm)).unwrap_or("").replace('\u{1f}', " ");
        let arm = line("lab-armmix-ARM1");
        let dc = line("lab-armmix-DC1");
        // the arm64 machine: virt + aarch64 UEFI, NVMe, USB CDs, virtio NICs + the guest channel
        for want in [
            "-machine virt",
            "-device nvme,serial=wtl0,drive=disk0",
            "-device usb-storage,drive=cd0,removable=on",
            "virtio-net-pci,netdev=lan0,mac=52:54:00:4c:41:11",
            "name=org.wintestlab.0",
            "-serial chardev:ser0",
        ] {
            c.ok(arm.contains(want), format!("ARM1 argv lacks {:?}: {}", want, arm));
        }
        c.ok(!arm.contains("e1000") && !arm.contains("if=ide"), format!("ARM1 argv: {}", arm));
        // the x64 DC is unchanged: pc + IDE + e1000, on the same LAN port
        c.ok(
            dc.contains("-machine pc") && dc.contains("e1000,netdev=lan0") && dc.contains("local.port=47125"),
            format!("DC1 argv: {}", dc),
        );
        c.ok(arm.contains("local.port=47125"), "ARM1 on the lab LAN");
        // each machine's UEFI vars come from its own CPU's template: current and saved
        c.file(&cx.state("armmix").join("ARM1-AAVMF_VARS.fd"));
        c.file(&cx.state("armmix").join("ARM1-0-AAVMF_VARS.fd"));
        c.no_file(&cx.state("armmix").join("DC1-0-OVMF_VARS.fd"));
        let i = run(cx, outs, &["status", "--lab", "armmix"], &[]);
        c.has(&outs[i].1, "ARM1            member win11-arm64");
        let _ = run(cx, outs, &["reset", "--lab", "armmix"], &[]);
    });

    scenario(&mut cx, "workgroup mode: one machine, local users, no lab LAN", &|cx, c, outs| {
        let conf = cx.cfg(
            "solo.json",
            "{ \"lab\": \"solo\", \"mount\": { \"X\": \"../app\" }, \"steps\": [\n\
               { \"as\": \"system\", \"run\": \"X:/setup.bat\" },\n\
               { \"run\": \"X:/smoke.exe\" },\n\
               { \"as\": \"admin2\", \"run\": \"X:/smoke.exe\" } ] }\n",
        );
        let _ = run(cx, outs, &["delete", "--lab", "solo", "--delete-copies"], &[]);
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        for needle in [
            "=== building lab solo (workgroup; 1 machines, once) ===",
            "setting up WS1 (one reboot, then autologon)",
            "WS1 ready: WTL LAB_CLIENT_READY user=WS1%5Ctester",
            "lab solo is built (1 machines)",
        ] {
            c.has(o, needle);
        }
        c.lacks(o, "DC ready");
        let i = run(cx, outs, &["test", "--config", &conf], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        for needle in [
            "[WS1 system] X:\\setup.bat -> exit 0",
            "[WS1 logon] X:\\smoke.exe -> exit 0",
            "[WS1 user] X:\\smoke.exe -> exit 0",
            "  lab solo: workgroup",
            "    single WS1             (NAT only)",
            "logon WS1\\tester",
            "config: solo.json  ->  ALL STEPS OK",
        ] {
            c.has(o, needle);
        }
        c.lacks(o, "DC ready");
        let st = cx.state("solo");
        let iso = IsoReader::open(&st.join("WS1.iso"), true).unwrap();
        let j: Value = serde_json::from_slice(iso.read("LAB/lab.json").unwrap()).unwrap();
        c.ok(
            s(&j, "mode") == "workgroup" && j["lan"] == json!(false) && s(&j, "domain").is_empty() && s(&j, "dc_ip").is_empty(),
            format!("lab.json {}", j),
        );
        c.ok(s(&j, "admin_password") == "WinTest!2026", "default admin password");
        let step3 = j["run"]["steps"].as_array().unwrap().iter().find(|x| x["n"] == json!(3)).cloned().unwrap_or(Value::Null);
        c.ok(step3["as_"] == json!("user") && step3["user"] == json!("admin2"), format!("step 3 {}", step3));
        // QEMU: user-mode NAT, no lab NIC
        let argv = std::fs::read_to_string(&cx.fake_log).unwrap_or_default();
        let line = argv.lines().rfind(|l| l.contains("lab-solo-WS1")).unwrap_or("").replace('\u{1f}', " ");
        c.ok(line.contains("user,id=net0") && !line.contains("lan0"), format!("WS1 argv: {}", line));
        let i = run(cx, outs, &["status", "--lab", "solo"], &[]);
        c.has(&outs[i].1, "lab solo (");
        c.has(&outs[i].1, "workgroup, 1 machines");
        c.has(&outs[i].1, "  WS1             single 2019    -               running VNC 127.0.0.1:");
        c.has(&outs[i].1, "running (it has unsaved changes)");
        let i = run(cx, outs, &["reset", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
    });

    scenario(&mut cx, "a QEMU that hangs: a command says so, a reset kills it in seconds", &|cx, c, outs| {
        let hang = cx.tmp.join("hang");
        let _ = std::fs::remove_file(&hang);
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let i = run(cx, outs, &["start", "--lab", "solo"], &[("FAKE_HANG", hang.to_str().unwrap())]);
        c.code(&outs[i].1, 0);
        c.ok(cx.live_fakes().len() == 1, format!("running VMs: {:?}", cx.live_fakes()));
        std::fs::write(&hang, b"").unwrap();
        let quick = [("WTL_TEST_QMP_TIMEOUT", "1")];
        let i = run(cx, outs, &["exec", "--lab", "solo", "--run", "cmd.exe"], &quick);
        c.code(&outs[i].1, 125);
        c.has(&outs[i].1, "cannot reach WS1's QEMU monitor");
        c.has(&outs[i].1, "QEMU's monitor did not answer within 1 s");
        let t0 = Instant::now();
        let i = run(cx, outs, &["reset", "--lab", "solo"], &quick);
        c.code(&outs[i].1, 0);
        if cfg!(unix) {
            c.has(&outs[i].1, "WS1's QEMU does not stop, killing it");
        }
        c.has(&outs[i].1, "lab solo is back at its saved state (off)");
        c.ok(t0.elapsed() < Duration::from_secs(30), format!("the reset took {:?}", t0.elapsed()));
        c.ok(cx.live_fakes().is_empty(), format!("still running after reset: {:?}", cx.live_fakes()));
        c.no_file(&cx.state("solo").join("WS1.pid"));
        let _ = std::fs::remove_file(&hang);
    });
}
