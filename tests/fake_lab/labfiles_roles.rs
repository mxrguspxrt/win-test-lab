// Scenarios included into main() of tests/fake_lab.rs; they run in file order.
{
    scenario(&mut cx, "a project's own lab file: a 2012 DC + a 2019 member server", &|cx, c, outs| {
        let conf = cx.tmp.join("proj/wintest/run.json").to_string_lossy().into_owned();
        let labf = cx.tmp.join("proj/wintest/lab.json").to_string_lossy().into_owned();
        // test never builds: it says what to run (the lab file's path is what --lab takes)
        let i = run(cx, outs, &["test", "--config", &conf], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, &format!("is not built: run wtl build --lab {}", labf));
        c.ok(cx.live_fakes().is_empty(), "test booted a lab that is not built");
        let i = run(cx, outs, &["build", "--lab", &labf], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "(domain corp.test; 2 machines, once)");
        let i = run(cx, outs, &["test", "--config", &conf], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "[SRV1 system] X:\\smoke.ps1 -> exit 0");
        c.has(o, "[DC1 system] X:\\smoke.ps1 -> exit 0");
        // a member without a logon user logs on as the domain Administrator
        c.has(o, "SRV1            10.77.96.20");
        c.has(o, "CORP\\Administrator");
        // the state is named after the file + a hash of its path (not just "lab")
        let states: Vec<String> = std::fs::read_dir(cx.root.join("labs/state"))
            .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        let st = states.iter().find(|n| n.starts_with("lab-") && n.len() == 12).cloned();
        c.ok(st.is_some(), format!("no lab-<hash> state dir: {:?}", states));
        if let Some(st) = st {
            let dir = cx.root.join("labs/state").join(&st);
            c.file(&dir.join("DC1-0.qcow2"));
            // the hints name the lab file (what --lab takes for a project lab)
            c.has(o, &format!("wtl stop --lab {}", labf));
            c.has(o, &format!("lab {}: domain corp.test", st));
            // the steps only name X:, but Y: (the build output) is mounted too
            c.file(&dir.join("mount-SRV1-Y.iso"));
            // a 2012 DC and a 2019 member: the per-role images an older wtl built (2012-dc,
            // 2019-client) are used while there is no 2012 / 2019 image
            c.backing(&dir.join("DC1-0.qcow2"), &cx.root.join("images/2012-dc.qcow2"));
            c.backing(&dir.join("SRV1-0.qcow2"), &cx.root.join("images/2019-client.qcow2"));
            // 0-state.json records the lab file, so the hashed state name works as --lab too
            let i = run(cx, outs, &["status", "--lab", &st], &[]);
            c.code(&outs[i].1, 0);
            c.has(&outs[i].1, &format!("lab {} ({}): domain corp.test, 2 machines", st, labf));
            c.has(&outs[i].1, "running (it has unsaved changes)");
        }
        // the run file is accepted where the lab it names goes (start, stop, status, exec)
        let i = run(cx, outs, &["status", "--config", &conf], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "domain corp.test, 2 machines");
        let i = run(cx, outs, &["stop", "--config", &conf], &[]);
        c.code(&outs[i].1, 0);
        c.ok(cx.live_fakes().is_empty(), format!("still running after stop --config: {:?}", cx.live_fakes()));
        // and the lab file's path where a lab goes
        let i = run(cx, outs, &["reset", "--lab", &labf], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "is back at its saved state (off); its unsaved changes are gone");
        c.ok(cx.live_fakes().is_empty(), format!("still running: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "domain set without a DC is rejected before boot", &|cx, c, outs| {
        let lab = cx.tmp.join("proj/nodc.json");
        std::fs::write(&lab, r#"{ "domain": "x.test", "netbios": "X", "machines": { "A": { "os": "2019" } } }"#).unwrap();
        let labs = lab.to_string_lossy().into_owned();
        let i = run(cx, outs, &["build", "--lab", &labs], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "domain/netbios is set but no machine has the \"ad-ds\" role");
        let conf = cx.cfg(
            "nodc-run.json",
            &format!("{{ \"lab\": \"{}\", \"steps\": [ {{ \"as\": \"system\", \"run\": \"C:/x.bat\" }} ] }}", lab.display()),
        );
        let i = run(cx, outs, &["test", "--config", &conf], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "domain/netbios is set but no machine has the \"ad-ds\" role");
        let missing =
            cx.cfg("missing-run.json", "{ \"lab\": \"./nope/lab.json\", \"steps\": [ { \"as\": \"system\", \"run\": \"C:/x.bat\" } ] }");
        let i = run(cx, outs, &["test", "--config", &missing], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "lab \"./nope/lab.json\" not found");
        let i = run(cx, outs, &["build", "--lab", "./nope/lab.json"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "--lab ./nope/lab.json: no such lab file");
        c.ok(cx.live_fakes().is_empty(), "a VM was started");
    });

    scenario(&mut cx, "JSON lab: unknown field is rejected before boot", &|cx, c, outs| {
        // in a run file
        let bad = cx.cfg("unk.json", "{ \"lab\": \"tri\", \"frobnicate\": 1, \"steps\": [] }");
        let i = run(cx, outs, &["test", "--config", &bad], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "unknown field");
        let i = run(cx, outs, &["start", "--config", &bad], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "unknown field");
        // in a lab file
        let badlab = cx.tmp.join("proj/unklab.json");
        std::fs::write(&badlab, r#"{ "machines": { "S": { "os": "2019", "frobnicate": 1 } } }"#).unwrap();
        let i = run(cx, outs, &["build", "--lab", &badlab.to_string_lossy()], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "unknown field");
        c.ok(cx.live_fakes().is_empty(), "a VM was started");
    });

    scenario(&mut cx, "roles: role+roles clash, ad-cs in a workgroup, features on a client", &|cx, c, outs| {
        // setting both role and roles is an error
        let both = cx.tmp.join("proj/both.json");
        std::fs::write(&both, r#"{ "domain": "d.test", "netbios": "D", "network": {"subnet":"10.1.1","lan_port":41111}, "machines": { "DC": { "os": "2019", "role": "dc", "roles": ["ad-ds"] } } }"#).unwrap();
        let conf = cx.cfg(
            "both-run.json",
            &format!(
                "{{ \"lab\": \"{}\", \"steps\": [ {{ \"on\": \"DC\", \"as\": \"system\", \"run\": \"C:/x.bat\" }} ] }}",
                both.display()
            ),
        );
        let i = run(cx, outs, &["test", "--config", &conf], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "set either \"role\" or \"roles\"");
        let i = run(cx, outs, &["build", "--lab", &both.to_string_lossy()], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "set either \"role\" or \"roles\"");
        // ad-cs needs an AD lab (a standalone CA is not supported yet)
        let wg = cx.tmp.join("proj/wgca.json");
        std::fs::write(&wg, r#"{ "machines": { "S": { "os": "2019", "roles": ["ad-cs"] } } }"#).unwrap();
        let i = run(cx, outs, &["build", "--lab", &wg.to_string_lossy()], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "the \"ad-cs\" role needs an AD lab");
        // a client OS cannot carry a server role or a feature
        let cl = cx.tmp.join("proj/clientrole.json");
        std::fs::write(&cl, r#"{ "domain": "d.test", "netbios": "D", "network": {"subnet":"10.1.2","lan_port":41112}, "machines": { "DC": { "os": "2019", "role": "dc" }, "W": { "os": "win11", "roles": ["iis"] } } }"#).unwrap();
        let i = run(cx, outs, &["build", "--lab", &cl.to_string_lossy()], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "role needs a server OS");
        c.ok(cx.live_fakes().is_empty(), "a VM was started for an invalid roles lab");
    });

    scenario(&mut cx, "roles: build the saved state with dhcp/ad-cs/iis, features and ordered setup", &|cx, c, outs| {
        let st = cx.state("roles");
        // from scratch, whatever an earlier scenario left
        let _ = run(cx, outs, &["delete", "--lab", "roles", "--delete-copies"], &[]);
        let i = run(cx, outs, &["build", "--lab", "roles"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        for needle in [
            "=== building lab roles (domain pki.test; 3 machines, once) ===",
            // the DC installs ad-ds (inline) + dhcp; the CA member configures ad-cs + iis
            "[guest] WTL LAB_CONFIGURE machine=DC role=dc",
            "[guest] WTL LAB_ROLE machine=DC name=dhcp state=ready",
            "[guest] WTL LAB_CONFIGURE machine=CA role=member",
            // the resolved option values the build disc carried, echoed back by the fake guest
            "[guest] WTL LAB_ROLE machine=DC name=dhcp state=ready scope=10.77.95.100-10.77.95.199 router=10.77.95.10",
            "[guest] WTL LAB_ROLE machine=CA name=ad-cs state=ready ca=PKI-ROOT-CA",
            "[guest] WTL LAB_ROLE machine=CA name=iis state=ready",
            "[guest] WTL LAB_FEATURE machine=CA name=Telnet-Client",
            // setup scripts staged on the control disc, run in order, the second as operator
            "[guest] WTL LAB_SETUP machine=CA n=1 as=system script=setup/first.ps1 state=ok",
            "[guest] WTL LAB_SETUP machine=CA n=2 as=user script=setup/second.bat state=ok",
            "lab roles is built (3 machines)",
        ] {
            c.has(o, needle);
        }
        // first.ps1 before second.bat
        c.ok(
            o.text.find("script=setup/first.ps1 state=ok").unwrap_or(usize::MAX)
                < o.text.find("script=setup/second.bat state=running").unwrap_or(0),
            "setup scripts out of order",
        );
        c.file(&st.join("0-state.json"));
        // the plain member CL carries no build config: no configure event for it
        c.lacks(o, "LAB_CONFIGURE machine=CL");
        // the build leaves it off, cleanly stopped, with nothing unsaved
        c.ok(cx.live_fakes().is_empty(), format!("build left VMs running: {:?}", cx.live_fakes()));
        for vm in ["DC", "CA", "CL"] {
            c.file(&st.join(format!("{}.clean", vm)));
            c.no_file(&st.join(format!("{}.qcow2", vm)));
        }
        // a start boots the built machines without configuring them again
        let i = run(cx, outs, &["start", "--lab", "roles"], &[]);
        c.code(&outs[i].1, 0);
        c.lacks(&outs[i].1, "LAB_CONFIGURE");
        let _ = run(cx, outs, &["reset", "--lab", "roles"], &[]);
    });

    scenario(&mut cx, "roles: a failing setup script fails the build", &|cx, c, outs| {
        let st = cx.state("roles");
        let _ = run(cx, outs, &["build", "--lab", "roles"], &[]);
        // point second.bat at a FAKE_LAB_FAIL body for this run; rebuild builds again at once
        std::fs::write(cx.root.join("labs/setup/second.bat"), "FAKE_LAB_FAIL\r\n").unwrap();
        let i = run(cx, outs, &["rebuild", "--lab", "roles"], &[]);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, "lab roles: deleted (its results stay); building it again");
        c.has(o, "CA: setup script setup/second.bat failed");
        std::fs::write(cx.root.join("labs/setup/second.bat"), "@echo off\r\necho step two\r\n").unwrap();
        c.no_file(&st.join("0-state.json"));
        // the machines keep running for a look, and the hint says how to end them
        // (reset needs a built lab, so the hint does not name it)
        c.has(o, "the VMs keep running - wtl stop --lab roles --kill ends them, wtl build --lab roles starts the build over");
        c.ok(cx.live_fakes().len() == 3, format!("a failed build keeps its VMs for inspection: {:?}", cx.live_fakes()));
        let i = run(cx, outs, &["reset", "--lab", "roles"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "lab roles is not built: run wtl build --lab roles");
        let i = run(cx, outs, &["stop", "--lab", "roles", "--kill"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(cx.live_fakes().is_empty(), format!("VMs of the failed build left running: {:?}", cx.live_fakes()));
        // not built: start refuses, status says so
        let i = run(cx, outs, &["start", "--lab", "roles"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "lab roles is not built: run wtl build --lab roles");
        let i = run(cx, outs, &["status", "--lab", "roles"], &[]);
        c.has(&outs[i].1, "  not built (wtl build --lab roles)");
        // with the script fixed, build starts over and succeeds
        let i = run(cx, outs, &["build", "--lab", "roles"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "lab roles is built (3 machines)");
        c.file(&st.join("0-state.json"));
        c.ok(cx.live_fakes().is_empty(), format!("VMs left running: {:?}", cx.live_fakes()));
    });

}
