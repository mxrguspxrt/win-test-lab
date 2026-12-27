// Scenarios included into main() of tests/fake_lab.rs; they run in file order.
// A test's progress: result.json kept up to date, events.jsonl, the step output as it comes.
{
    // the last test's results folder, its result.json and its events.jsonl (one value a line)
    fn pg_last(st: &Path) -> (PathBuf, Value, Vec<Value>) {
        let res = std::fs::canonicalize(st.join("last")).unwrap_or_default();
        let rj = serde_json::from_slice(&std::fs::read(res.join("result.json")).unwrap_or_default()).unwrap_or(Value::Null);
        let ev = std::fs::read_to_string(res.join("events.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap_or(Value::Null))
            .collect();
        (res, rj, ev)
    }
    fn pg_names(ev: &[Value]) -> Vec<String> {
        ev.iter().map(|e| e["event"].as_str().unwrap_or("?").to_string()).collect()
    }
    fn pg_step(rj: &Value, m: &str, n: i64) -> Value {
        rj["steps"].as_array().and_then(|a| a.iter().find(|s| s["machine"] == json!(m) && s["n"] == json!(n)).cloned()).unwrap_or(Value::Null)
    }
    // every line: "at" a local time with milliseconds (2026-12-27T13:13:22.123+02:00)
    fn pg_times_ok(ev: &[Value]) -> bool {
        !ev.is_empty()
            && ev.iter().all(|e| {
                let at = e["at"].as_str().unwrap_or("");
                at.len() == 29 && &at[10..11] == "T" && &at[19..20] == "." && matches!(&at[23..24], "+" | "-")
            })
    }

    scenario(&mut cx, "test broken off by --timeout: the finished step kept, the started one unfinished", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        let conf = cx.cfg(
            "partial.json",
            "{ \"lab\": \"tri\", \"mount\": { \"X\": \"../app\" }, \"steps\": [\n\
               { \"on\": \"CL1\", \"as\": \"system\", \"run\": \"X:/setup.bat\" },\n\
               { \"on\": \"CL1\", \"run\": \"X:/hang.bat\", \"expect_exit\": 4 } ] }\n",
        );
        let i = run(cx, outs, &["test", "--config", &conf, "--reset", "--timeout", "8s"], &[]);
        let o = &outs[i].1;
        c.code(o, 3);
        c.has(o, "[CL1 system] X:\\setup.bat: started (step 1)");
        c.has(o, "[CL1 system] X:\\setup.bat -> exit 0");
        c.has(o, "[CL1 logon] X:\\hang.bat: started (step 2)");
        // the output of each step on stderr as it came, the hung one's too
        c.has(o, "  [CL1 1] echo installing\n");
        c.has(o, "  [CL1 2] ran X:\\hang.bat as logon on CL1\n");
        c.has(o, "  [CL1 2] FAKE_HANG\n");
        c.lacks(o, "[guest] WTL LAB_STEP_START");
        c.has(o, "ERROR: config run: timeout (--timeout 8s)");
        c.ok(o.stdout.is_empty(), format!("test wrote to stdout: {:?}", o.stdout));
        let (res, rj, ev) = pg_last(&cx.state("tri"));
        c.ok(s(&rj, "status") == "timeout", format!("result.json status {}", rj["status"]));
        c.ok(rj["steps"].as_array().map(Vec::len) == Some(2), format!("result.json steps {}", rj["steps"]));
        let s1 = pg_step(&rj, "CL1", 1);
        c.ok(s1["exit"] == json!("0") && s1["ok"] == json!(true) && s1["user"] == json!("system"), format!("step 1 {}", s1));
        let s2 = pg_step(&rj, "CL1", 2);
        c.ok(
            s2["exit"] == json!("unfinished")
                && s2["ok"] == json!(false)
                && s2["expect_exit"] == json!(4)
                && s2["user"] == json!("logon")
                && s2["script"] == json!("X:\\hang.bat")
                && s2["secs"].as_f64().is_some_and(|x| x >= 0.0),
            format!("step 2 {}", s2),
        );
        c.content(&res.join("CL1/step1out.txt"), b"ran X:\\setup.bat as system on CL1\r\n@echo off\r\necho installing\r\nFAKE_EXIT=0\r\n");
        c.content(&res.join("CL1/step2out.txt"), b"ran X:\\hang.bat as logon on CL1\r\nFAKE_HANG\r\n");
        // events.jsonl: the plan, the machines up, each step's start and end, the end
        let names = pg_names(&ev);
        c.ok(pg_times_ok(&ev), format!("events.jsonl times: {:?}", ev.iter().map(|e| e["at"].clone()).collect::<Vec<_>>()));
        c.ok(names.first().map(String::as_str) == Some("test_start") && names.last().map(String::as_str) == Some("test_end"), format!("events {:?}", names));
        let count = |n: &str| names.iter().filter(|x| x.as_str() == n).count();
        c.ok(count("ready") == 1 && count("step_start") == 2 && count("step_end") == 1 && count("machine_done") == 0, format!("events {:?}", names));
        let pos = |f: &dyn Fn(&Value) -> bool| ev.iter().position(f).unwrap_or(usize::MAX);
        let (p_ready, p_start1, p_end1, p_start2) = (
            pos(&|e| e["event"] == json!("ready")),
            pos(&|e| e["event"] == json!("step_start") && e["n"] == json!(1)),
            pos(&|e| e["event"] == json!("step_end") && e["n"] == json!(1)),
            pos(&|e| e["event"] == json!("step_start") && e["n"] == json!(2)),
        );
        c.ok(p_ready < p_start1 && p_start1 < p_end1 && p_end1 < p_start2 && p_start2 < ev.len(), format!("events out of order {:?}", names));
        let start = ev.first().cloned().unwrap_or(Value::Null);
        c.ok(
            start["lab"] == json!("tri") && start["config"] == json!("partial.json") && start["run_id"] == rj["run_id"] && start["id"] == rj["id"],
            format!("test_start {}", start),
        );
        c.ok(
            start["steps"]
                == json!([
                    { "machine": "CL1", "n": 1, "as": "system", "script": "X:\\setup.bat", "expect_exit": 0 },
                    { "machine": "CL1", "n": 2, "as": "logon", "script": "X:\\hang.bat", "expect_exit": 4 }
                ]),
            format!("test_start steps {}", start["steps"]),
        );
        let end1 = &ev[p_end1.min(ev.len() - 1)];
        c.ok(
            end1["machine"] == json!("CL1") && end1["exit"] == json!("0") && end1["ok"] == json!(true) && end1["as"] == json!("system"),
            format!("step_end {}", end1),
        );
        let last = ev.last().cloned().unwrap_or(Value::Null);
        c.ok(last["status"] == json!("timeout") && last["exit_code"] == json!(3) && last["steps"] == json!(2), format!("test_end {}", last));
        // other guest events are there, output chunks are not
        c.ok(ev.iter().all(|e| !matches!(e["name"].as_str(), Some("OUTPUT" | "OUTPUT_END"))), "an OUTPUT event in events.jsonl");
        let i = run(cx, outs, &["reset", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(cx.live_fakes().is_empty(), format!("still running after reset: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "test: step output shown and written as it comes; result.json running", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        std::fs::write(cx.tmp.join("app/slow.bat"), "@echo off\r\necho first\r\necho second\r\nFAKE_SLOW_OUTPUT FAKE_SLEEP_MS=700\r\nFAKE_STDERR\r\n")
            .unwrap();
        let conf =
            cx.cfg("slow.json", "{ \"lab\": \"tri\", \"mount\": { \"X\": \"../app\" }, \"steps\": [ { \"on\": \"CL1\", \"as\": \"system\", \"run\": \"X:/slow.bat\" } ] }");
        let st = cx.state("tri");
        let before = std::fs::canonicalize(st.join("last")).ok();
        let mut child = cx.spawn_lab(&["test", "--config", &conf, "--reset"], &[]);
        let text = Arc::new(Mutex::new(String::new()));
        let stdout = Arc::new(Mutex::new(String::new()));
        let pump = |r: Box<dyn std::io::Read + Send>, also: Option<Arc<Mutex<String>>>| {
            let text = text.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(r).split(b'\n').map_while(Result::ok) {
                    let line = format!("{}\n", String::from_utf8_lossy(&line));
                    text.lock().unwrap().push_str(&line);
                    if let Some(a) = &also {
                        a.lock().unwrap().push_str(&line);
                    }
                }
            })
        };
        let t1 = pump(Box::new(child.stdout.take().unwrap()), Some(stdout.clone()));
        let t2 = pump(Box::new(child.stderr.take().unwrap()), None);
        // while it runs: the first chunk is in step1out.txt and on stderr before its LAB_STEP
        let mut seen: Option<(Vec<u8>, String, bool, String)> = None;
        let end = Instant::now() + Duration::from_secs(120);
        let code = loop {
            if let Some(stc) = child.try_wait().unwrap() {
                break stc.code().unwrap_or(-1);
            }
            if Instant::now() > end {
                let _ = child.kill();
                let _ = child.wait();
                break -999;
            }
            let res = std::fs::canonicalize(st.join("last")).ok().filter(|r| Some(r) != before.as_ref());
            if let (None, Some(res)) = (&seen, res) {
                let got = std::fs::read(res.join("CL1/step1out.txt")).unwrap_or_default();
                if !got.is_empty() {
                    let serial = std::fs::read_to_string(st.join("CL1.serial.log")).unwrap_or_default();
                    let rj: Value = serde_json::from_slice(&std::fs::read(res.join("result.json")).unwrap_or_default()).unwrap_or(Value::Null);
                    seen = Some((got, s(&rj, "status").to_string(), serial.contains("WTL LAB_STEP machine=CL1"), text.lock().unwrap().clone()));
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let wait_end = Instant::now() + Duration::from_secs(2);
        while !(t1.is_finished() && t2.is_finished()) && Instant::now() < wait_end {
            std::thread::sleep(Duration::from_millis(20));
        }
        let text = text.lock().unwrap().clone();
        let stdout = stdout.lock().unwrap().clone();
        outs.push(("wtl test --config slow.json --reset".into(), Out { code, text, stdout }));
        let o = &outs[outs.len() - 1].1;
        c.code(o, 0);
        c.ok(o.stdout.is_empty(), format!("test wrote to stdout: {:?}", o.stdout));
        let want: &[u8] =
            b"ran X:\\slow.bat as system on CL1\r\n@echo off\r\necho first\r\necho second\r\nFAKE_SLOW_OUTPUT FAKE_SLEEP_MS=700\r\nFAKE_STDERR\r\n";
        match seen {
            None => c.ok(false, "step1out.txt never had output while the test ran"),
            Some((got, status, step_done, err_then)) => {
                c.ok(want.starts_with(&got) && got.len() < want.len(), format!("step1out.txt while it ran: {:?}", String::from_utf8_lossy(&got)));
                c.ok(!step_done, "the step had ended already when its first output was seen");
                c.ok(status == "running", format!("result.json status while it ran: {:?}", status));
                c.ok(err_then.contains("  [CL1 1] ran X:\\slow.bat as system on CL1\n"), format!("not on stderr while it ran: {:?}", err_then));
                c.ok(!err_then.contains("slow.bat -> exit"), "the step's result was shown before its output");
            }
        }
        let p = |n: &str| o.text.find(n).unwrap_or(usize::MAX);
        c.ok(
            p("started (step 1)") < p("  [CL1 1] ran X:\\slow.bat")
                && p("  [CL1 1] ran X:\\slow.bat") < p("  [CL1 1] echo second")
                && p("  [CL1 1] FAKE_STDERR") < p("[CL1 system] X:\\slow.bat -> exit 0"),
            "the step's output lines out of order",
        );
        c.has(o, "  [CL1 1 stderr] to stderr\n");
        let (res, rj, ev) = pg_last(&st);
        c.content(&res.join("CL1/step1out.txt"), want);
        c.content(&res.join("CL1/step1err.txt"), b"to stderr\r\n");
        c.ok(s(&rj, "status") == "ok" && pg_step(&rj, "CL1", 1)["exit"] == json!("0"), format!("result.json {}", rj));
        let names = pg_names(&ev);
        c.ok(names.iter().any(|n| n == "machine_done") && names.last().map(String::as_str) == Some("test_end"), format!("events {:?}", names));
        let done = ev.iter().find(|e| e["event"] == json!("machine_done")).cloned().unwrap_or(Value::Null);
        c.ok(done["machine"] == json!("CL1") && done["steps"] == json!(1), format!("machine_done {}", done));
        let last = ev.last().cloned().unwrap_or(Value::Null);
        c.ok(last["status"] == json!("ok") && last["exit_code"] == json!(0) && last["steps"] == json!(1), format!("test_end {}", last));
        let i = run(cx, outs, &["reset", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
    });

    scenario(&mut cx, "LAB_FAIL mid-run keeps the finished steps (in place and --throwaway)", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        let conf = cx.cfg(
            "midfail.json",
            "{ \"lab\": \"tri\", \"mount\": { \"X\": \"../app\" }, \"steps\": [\n\
               { \"on\": \"CL1\", \"as\": \"system\", \"run\": \"X:/setup.bat\" },\n\
               { \"on\": \"CL1\", \"as\": \"system\", \"run\": \"X:/labfail.bat\" } ] }\n",
        );
        let st = cx.state("tri");
        for mode in ["--reset", "--throwaway"] {
            let i = run(cx, outs, &["test", "--config", &conf, mode], &[]);
            let o = &outs[i].1;
            c.code(o, 2);
            c.has(o, "ERROR: config run: CL1 reported: WTL LAB_FAIL | fake guest: CL1: step 2 blew up (line 42)");
            let (_, rj, ev) = pg_last(&st);
            c.ok(s(&rj, "status") == "error", format!("{}: result.json status {}", mode, rj["status"]));
            c.ok(pg_step(&rj, "CL1", 1)["exit"] == json!("0") && pg_step(&rj, "CL1", 1)["ok"] == json!(true), format!("{}: step 1 {}", mode, rj["steps"]));
            c.ok(pg_step(&rj, "CL1", 2)["exit"] == json!("unfinished"), format!("{}: step 2 {}", mode, rj["steps"]));
            // the LAB_FAIL itself is in events.jsonl
            let fail = ev.iter().find(|e| e["event"] == json!("guest") && e["name"] == json!("LAB_FAIL")).cloned().unwrap_or(Value::Null);
            c.ok(fail["machine"] == json!("CL1") && s(&fail, "text").contains("step 2 blew up"), format!("{}: LAB_FAIL event {}", mode, fail));
            let last = ev.last().cloned().unwrap_or(Value::Null);
            c.ok(last["event"] == json!("test_end") && last["status"] == json!("error") && last["exit_code"] == json!(2), format!("{}: test_end {}", mode, last));
        }
        let i = run(cx, outs, &["reset", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(cx.live_fakes().is_empty(), format!("still running after reset: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "a guest without LAB_STEP_START: steps as before, none made up", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        let conf = cx.cfg(
            "oldguest.json",
            "{ \"lab\": \"tri\", \"mount\": { \"X\": \"../app\" }, \"steps\": [\n\
               { \"on\": \"CL1\", \"as\": \"system\", \"run\": \"X:/setup.bat\" },\n\
               { \"on\": \"CL1\", \"run\": \"X:/hang.bat\" } ] }\n",
        );
        let i = run(cx, outs, &["test", "--config", &conf, "--reset", "--timeout", "8s"], &[("FAKE_NO_STEP_START", "1")]);
        let o = &outs[i].1;
        c.code(o, 3);
        c.has(o, "[CL1 system] X:\\setup.bat -> exit 0");
        c.lacks(o, "started (step");
        // its output still shows as it comes
        c.has(o, "  [CL1 2] FAKE_HANG\n");
        let (res, rj, ev) = pg_last(&cx.state("tri"));
        c.ok(s(&rj, "status") == "timeout", format!("result.json status {}", rj["status"]));
        c.ok(rj["steps"].as_array().map(Vec::len) == Some(1) && pg_step(&rj, "CL1", 1)["ok"] == json!(true), format!("result.json steps {}", rj["steps"]));
        c.content(&res.join("CL1/step2out.txt"), b"ran X:\\hang.bat as logon on CL1\r\nFAKE_HANG\r\n");
        let names = pg_names(&ev);
        c.ok(!names.iter().any(|n| n == "step_start") && names.iter().filter(|n| n.as_str() == "step_end").count() == 1, format!("events {:?}", names));
        let last = ev.last().cloned().unwrap_or(Value::Null);
        c.ok(last["status"] == json!("timeout") && last["steps"] == json!(1), format!("test_end {}", last));
        let i = run(cx, outs, &["reset", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(cx.live_fakes().is_empty(), format!("still running after reset: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "a member late: the steps of the machines up are read while it boots", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        let conf = cx.cfg(
            "late.json",
            "{ \"lab\": \"tri\", \"mount\": { \"X\": \"../app\" }, \"steps\": [\n\
               { \"on\": \"DC\", \"as\": \"system\", \"run\": \"X:/setup.bat\" },\n\
               { \"on\": \"CL1\", \"as\": \"system\", \"run\": \"X:/setup.bat\" } ] }\n",
        );
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &[("FAKE_MEMBER_LATE", "CL2")]);
        let o = &outs[i].1;
        c.code(o, 0);
        // the DC's step and its output while CL2 is still booting
        let p = |n: &str| o.text.find(n).unwrap_or(usize::MAX);
        c.ok(
            p("  [DC 1] echo installing") < p("CL2 ready") && p("[DC system] X:\\setup.bat -> exit 0") < p("CL2 ready"),
            "the DC's step was not shown before CL2 was ready",
        );
        let (res, rj, ev) = pg_last(&cx.state("tri"));
        c.ok(s(&rj, "status") == "ok" && rj["steps"].as_array().map(Vec::len) == Some(2), format!("result.json {}", rj));
        c.ok(pg_step(&rj, "DC", 1)["exit"] == json!("0") && pg_step(&rj, "CL1", 1)["exit"] == json!("0"), format!("result.json steps {}", rj["steps"]));
        c.content(&res.join("DC/step1out.txt"), b"ran X:\\setup.bat as system on DC\r\n@echo off\r\necho installing\r\nFAKE_EXIT=0\r\n");
        let pos = |f: &dyn Fn(&Value) -> bool| ev.iter().position(f).unwrap_or(usize::MAX);
        let p_ready = pos(&|e| e["event"] == json!("ready"));
        let p_dc_end = pos(&|e| e["event"] == json!("step_end") && e["machine"] == json!("DC"));
        c.ok(p_dc_end < p_ready && p_ready < ev.len(), format!("events {:?}", pg_names(&ev)));
        let names = pg_names(&ev);
        let count = |n: &str| names.iter().filter(|x| x.as_str() == n).count();
        c.ok(count("step_end") == 2 && count("machine_done") == 2 && count("ready") == 1, format!("events {:?}", names));
        let i = run(cx, outs, &["reset", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
    });

    scenario(&mut cx, "a member fails to boot: the steps the machines up ran are kept", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        let conf = cx.cfg(
            "memberfail.json",
            "{ \"lab\": \"tri\", \"mount\": { \"X\": \"../app\" }, \"steps\": [\n\
               { \"on\": \"DC\", \"as\": \"system\", \"run\": \"X:/setup.bat\" },\n\
               { \"on\": \"DC\", \"as\": \"system\", \"run\": \"X:/hang.bat\" },\n\
               { \"on\": \"CL1\", \"as\": \"system\", \"run\": \"X:/setup.bat\" } ] }\n",
        );
        let st = cx.state("tri");
        for mode in ["--reset", "--throwaway"] {
            let i = run(cx, outs, &["test", "--config", &conf, mode], &[("FAKE_MEMBER_FAIL", "CL2")]);
            let o = &outs[i].1;
            c.code(o, 2);
            c.has(o, "CL2 reported: WTL LAB_FAIL | fake guest: CL2: the domain join failed (FAKE_MEMBER_FAIL)");
            c.has(o, "  [DC 2] FAKE_HANG\n");
            let (res, rj, ev) = pg_last(&st);
            c.ok(s(&rj, "status") == "error" && rj["steps"].as_array().map(Vec::len) == Some(3), format!("{}: result.json {}", mode, rj));
            let (dc1, dc2, cl1) = (pg_step(&rj, "DC", 1), pg_step(&rj, "DC", 2), pg_step(&rj, "CL1", 1));
            c.ok(dc1["exit"] == json!("0") && dc1["ok"] == json!(true), format!("{}: DC step 1 {}", mode, dc1));
            c.ok(dc2["exit"] == json!("unfinished") && dc2["ok"] == json!(false), format!("{}: DC step 2 {}", mode, dc2));
            c.ok(cl1["exit"] == json!("0"), format!("{}: CL1 step 1 {}", mode, cl1));
            c.content(&res.join("DC/step1out.txt"), b"ran X:\\setup.bat as system on DC\r\n@echo off\r\necho installing\r\nFAKE_EXIT=0\r\n");
            c.content(&res.join("DC/step2out.txt"), b"ran X:\\hang.bat as system on DC\r\nFAKE_HANG\r\n");
            let names = pg_names(&ev);
            let count = |n: &str| names.iter().filter(|x| x.as_str() == n).count();
            c.ok(count("ready") == 0 && count("step_start") == 3 && count("step_end") == 2, format!("{}: events {:?}", mode, names));
            let last = ev.last().cloned().unwrap_or(Value::Null);
            c.ok(last["event"] == json!("test_end") && last["status"] == json!("error") && last["steps"] == json!(3), format!("{}: test_end {}", mode, last));
        }
        let i = run(cx, outs, &["reset", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        c.ok(cx.live_fakes().is_empty(), format!("still running after reset: {:?}", cx.live_fakes()));
    });

    scenario(&mut cx, "an earlier member fails to boot: a later member's steps are kept", &|cx, c, outs| {
        // the members are waited for in lab order: CL2 runs its step while the host still
        // waits for CL1, which then fails
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        let conf = cx.cfg(
            "laterfail.json",
            "{ \"lab\": \"tri\", \"mount\": { \"X\": \"../app\" }, \"steps\": [\n\
               { \"on\": \"CL2\", \"as\": \"system\", \"run\": \"X:/setup.bat\" } ] }\n",
        );
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &[("FAKE_MEMBER_FAIL", "CL1")]);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, "CL1 reported: WTL LAB_FAIL");
        let (_res, rj, ev) = pg_last(&cx.state("tri"));
        c.ok(s(&rj, "status") == "error" && rj["steps"].as_array().map(Vec::len) == Some(1), format!("result.json {}", rj));
        c.ok(pg_step(&rj, "CL2", 1)["exit"] == json!("0"), format!("CL2 step 1 {}", rj["steps"]));
        let names = pg_names(&ev);
        c.ok(names.iter().any(|n| n == "step_end"), format!("events {:?}", names));
        let i = run(cx, outs, &["reset", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
    });

    scenario(&mut cx, "a step reboots the machine and the steps run again: each starts over, listed once", &|cx, c, outs| {
        let i = run(cx, outs, &["build", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
        std::fs::write(cx.tmp.join("app/reboot.bat"), "@echo off\r\necho before the reboot\r\nFAKE_REBOOT_ONCE\r\n").unwrap();
        let conf = cx.cfg(
            "reboot.json",
            "{ \"lab\": \"tri\", \"mount\": { \"X\": \"../app\" }, \"steps\": [\n\
               { \"on\": \"CL1\", \"as\": \"system\", \"run\": \"X:/setup.bat\" },\n\
               { \"on\": \"CL1\", \"as\": \"system\", \"run\": \"X:/reboot.bat\" } ] }\n",
        );
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        c.has(o, "[CL1 system] X:\\setup.bat: started (step 1, again)");
        c.has(o, "[CL1 system] X:\\reboot.bat: started (step 2, again)");
        // the second run's output is shown too
        c.ok(o.text.matches("  [CL1 1] echo installing\n").count() == 2, "step 1's output not shown for each run");
        c.ok(o.text.matches("  [CL1 2] echo before the reboot\n").count() == 2, "step 2's output not shown for each run");
        let (res, rj, ev) = pg_last(&cx.state("tri"));
        c.ok(s(&rj, "status") == "ok" && rj["steps"].as_array().map(Vec::len) == Some(2), format!("result.json {}", rj));
        c.ok(pg_step(&rj, "CL1", 2)["exit"] == json!("0"), format!("result.json steps {}", rj["steps"]));
        c.content(&res.join("CL1/step2out.txt"), b"ran X:\\reboot.bat as system on CL1\r\n@echo off\r\necho before the reboot\r\nFAKE_REBOOT_ONCE\r\n");
        let again: Vec<(i64, bool)> = ev
            .iter()
            .filter(|e| e["event"] == json!("step_start"))
            .map(|e| (e["n"].as_i64().unwrap_or(0), e["again"] == json!(true)))
            .collect();
        c.ok(again == [(1, false), (2, false), (1, true), (2, true)], format!("step_start events {:?}", again));
        let last = ev.last().cloned().unwrap_or(Value::Null);
        c.ok(last["status"] == json!("ok") && last["steps"] == json!(2), format!("test_end {}", last));
        let i = run(cx, outs, &["reset", "--lab", "tri"], &[]);
        c.code(&outs[i].1, 0);
    });

    scenario(&mut cx, "guest scripts: a held stream is not read unless the worker replaced it, 2003 reads less while a step runs", &|cx, c, _outs| {
        // no interpreter for them here: this pins the lines that keep it so
        fn body<'a>(text: &'a str, start: &str, end: &str) -> &'a str {
            let b = text.find(start).map(|i| &text[i..]).unwrap_or("");
            &b[..b.find(end).unwrap_or(b.len())]
        }
        for f in ["guest/lab.ps1", "guest/2008/lab.ps1"] {
            let ps1 = std::fs::read_to_string(cx.root.join(f)).unwrap_or_default();
            // an old file that could not be deleted is not sent, not even at the end
            let send = body(&ps1, "function Send-LabStream(", "\n}\n");
            c.ok(send.contains("    if ($S.hold) { return }\n"), format!("{} Send-LabStream: a held stream is read", f));
            // only the worker's answer makes it this run's file
            let svc = body(&ps1, "function Invoke-LabSvcStep(", "\n}\n");
            c.ok(svc.contains("if ($res.ok) { $So.hold = $false; $Se.hold = $false }"), format!("{} Invoke-LabSvcStep: hold never cleared", f));
            c.ok(svc.matches(".hold = $false").count() == 2, format!("{} Invoke-LabSvcStep: hold cleared elsewhere", f));
            // at the deadline, a file the worker replaced (it took the request) is this run's
            let dl = body(svc, "if ([DateTime]::Now -ge $deadline) {", "throw ");
            c.ok(dl.find("Update-LabStreamHold $So") < dl.find("Send-LabStream $So $true") && dl.contains("Update-LabStreamHold $Se"), format!("{} the deadline does not look at a held file", f));
            let upd = body(&ps1, "function Update-LabStreamHold(", "\n}\n");
            c.ok(upd.contains("$i.LastWriteTimeUtc.Ticks -ne $S.oldw -or $i.Length -ne $S.oldn) { $S.hold = $false }"), format!("{} Update-LabStreamHold", f));
        }
        let vbs = std::fs::read_to_string(cx.root.join("guest/2003/lab.vbs")).unwrap_or_default();
        let svc = body(&vbs, "Function SvcRunStep(", "\nEnd Function");
        c.ok(
            svc.contains("If Not outS(\"old\") Then SendLabStream outS, True") && svc.contains("If Not errS(\"old\") Then SendLabStream errS, True"),
            "lab.vbs SvcRunStep: the deadline sends an old file",
        );
        c.ok(svc.contains("UpdateLabStreamOld outS") && svc.contains("UpdateLabStreamOld errS"), "lab.vbs SvcRunStep: the deadline does not look at an old file");
        c.ok(vbs.contains("Sub UpdateLabStreamOld(s)"), "lab.vbs: no UpdateLabStreamOld");
        let send = body(&vbs, "Sub SendLabStream(", "\nEnd Sub");
        for line in [
            // the size before any read, and no read above the bound
            "size = gFso.GetFile(s(\"path\")).Size",
            "If size > LabLiveMax Then",
            // a failed copy is not tried again every second
            "If st Is Nothing And Not final Then s(\"hold\") = True",
            "If Not final And total > LabLiveMax Then s(\"hold\") = True",
        ] {
            c.ok(send.contains(line), format!("lab.vbs SendLabStream lacks {:?}", line));
        }
        let open = body(&vbs, "Function OpenLabStreamFile(", "\nEnd Function");
        let (load, del) = (open.find("st.LoadFromFile snap"), open.find("DeleteIf snap"));
        c.ok(load.is_some() && del > load, "lab.vbs OpenLabStreamFile: the .snap stays after it was loaded");
        c.ok(vbs.contains("\nConst LabLiveMax = 4194304\n"), "lab.vbs: no LabLiveMax");
    });
}
