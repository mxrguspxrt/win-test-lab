// Scenarios included into main() of tests/fake_lab.rs; they run in file order.
{
    // the job records in the home (<runs>/jobs/<id>/), oldest first
    fn jb_records(cx: &Ctx) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(cx.root.join("runs/jobs"))
            .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect())
            .unwrap_or_default();
        v.sort();
        v
    }
    // the records that are not in `before`
    fn jb_new(cx: &Ctx, before: &[PathBuf]) -> Vec<PathBuf> {
        jb_records(cx).into_iter().filter(|p| !before.contains(p)).collect()
    }
    fn jb_json(dir: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(dir.join("job.json")).unwrap_or_default()).unwrap_or(Value::Null)
    }
    fn jb_wait(secs: u64, f: &dyn Fn() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        f()
    }
    // a tools/call to wtl mcp on PORT as a legacy (2025-11-25) client: the result
    fn jb_call(port: u16, tool: &str, args: Value) -> Value {
        let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", port)) else { return Value::Null };
        let _ = s.set_read_timeout(Some(Duration::from_secs(300)));
        let b = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": args}}).to_string();
        let req = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nAccept: application/json\r\nMCP-Protocol-Version: 2025-11-25\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            port,
            b.len(),
            b
        );
        if s.write_all(req.as_bytes()).is_err() {
            return Value::Null;
        }
        let mut resp = Vec::new();
        let _ = s.read_to_end(&mut resp);
        let text = String::from_utf8_lossy(&resp).into_owned();
        let body = text.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
        serde_json::from_str::<Value>(body).map(|v| v["result"].clone()).unwrap_or(Value::Null)
    }
    // `wtl mcp` on a free port, its log drained into the returned text
    fn jb_server(cx: &Ctx) -> (std::process::Child, u16, Arc<Mutex<String>>) {
        let port = free_port();
        let mut srv = cx.spawn_lab(&["mcp", "--port", &port.to_string()], &[]);
        let log = Arc::new(Mutex::new(String::new()));
        for r in [Box::new(srv.stdout.take().unwrap()) as Box<dyn Read + Send>, Box::new(srv.stderr.take().unwrap())] {
            let log = log.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(r).split(b'\n').map_while(Result::ok) {
                    log.lock().unwrap().push_str(&format!("{}\n", String::from_utf8_lossy(&line)));
                }
            });
        }
        jb_wait(20, &|| std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
        (srv, port, log)
    }
    fn jb_ids(r: &Value) -> Vec<String> {
        r["structuredContent"]["jobs"].as_array().into_iter().flatten().map(|j| s(j, "job").to_string()).collect()
    }

    scenario(&mut cx, "jobs: a command run in a terminal leaves its record; a read-only one none", &|cx, c, outs| {
        let before = jb_records(cx);
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let new = jb_new(cx, &before);
        c.ok(new.len() == 1, format!("build: new records {:?}", new));
        if let Some(d) = new.first() {
            let j = jb_json(d);
            let id = d.file_name().unwrap().to_string_lossy().into_owned();
            c.ok(
                j["format"] == json!(1)
                    && j["id"] == json!(id)
                    && j["state"] == json!("done")
                    && j["exit_code"] == json!(0)
                    && j["cancelled"] == json!(false)
                    && j["source"] == json!("terminal")
                    && j["tool"].is_null()
                    && j["argv"] == json!(["build", "--lab", "solo"])
                    && j["command"] == json!("wtl build --lab solo")
                    && j["lab"] == json!("solo")
                    && j["pid"].as_u64().is_some()
                    && j["ended"].is_string()
                    && j["seconds"].as_f64().is_some()
                    && j["stdout"].is_null()
                    && j["run_dir"].is_null()
                    && j["home"] == json!(cx.root.display().to_string())
                    && j["cwd"] == json!(cx.tmp.join("cfg").display().to_string()),
                format!("build's job.json {}", j),
            );
            c.ok(id.contains('-') && wtl::jobrec::is_id(&id), format!("id {}", id));
            c.ok(!wtl::jobrec::lock_held(d), "the lock is free once it ended");
            c.content(&d.join("job.lock"), b"");
        }

        // read-only commands from a terminal: no record
        let before = jb_records(cx);
        for args in [&["list"][..], &["status", "--lab", "solo"], &["home"], &["doctor"]] {
            run(cx, outs, args, &[]);
        }
        c.ok(jb_records(cx) == before, format!("read-only commands made records: {:?}", jb_new(cx, &before)));

        // a test: its record names the run folder, which has the result
        let conf = cx.cfg("jobs-solo.json", "{ \"lab\": \"solo\", \"mount\": { \"X\": \"../app\" }, \"steps\": [ { \"run\": \"X:/setup.bat\" } ] }\n");
        let st = cx.state("solo");
        let before = jb_records(cx);
        let i = run(cx, outs, &["test", "--config", &conf, "--reset"], &[]);
        c.code(&outs[i].1, 0);
        let new = jb_new(cx, &before);
        let j = new.first().map(|d| jb_json(d)).unwrap_or(Value::Null);
        let last = std::fs::canonicalize(st.join("last")).unwrap_or_default();
        c.ok(
            new.len() == 1
                && j["state"] == json!("done")
                && j["config"] == json!(conf)
                && j["run_dir"] == json!(last.display().to_string())
                && last.join("result.json").is_file(),
            format!("test's job.json {} (last {})", j, last.display()),
        );

        // an exec: the record names its runs/exec/<id>/ folder
        let i = run(cx, outs, &["start", "--config", &conf], &[]);
        c.code(&outs[i].1, 0);
        let before = jb_records(cx);
        let i = run(cx, outs, &["exec", "--lab", "solo", "--run", "X:/setup.bat"], &[]);
        c.code(&outs[i].1, 0);
        let new = jb_new(cx, &before);
        let j = new.first().map(|d| jb_json(d)).unwrap_or(Value::Null);
        let rd = PathBuf::from(s(&j, "run_dir"));
        c.ok(
            new.len() == 1 && j["state"] == json!("done") && rd.starts_with(st.join("runs/exec")) && rd.join("result.json").is_file(),
            format!("exec's job.json {}", j),
        );
        let i = run(cx, outs, &["stop", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);

        // a failed command; one started by another wtl names its parent
        let before = jb_records(cx);
        let i = run(cx, outs, &["build-image", "--os", "nosuchos"], &[("WTL_JOB_PARENT", "20200101-000000-1")]);
        c.code(&outs[i].1, 2);
        let new = jb_new(cx, &before);
        let j = new.first().map(|d| jb_json(d)).unwrap_or(Value::Null);
        c.ok(
            new.len() == 1
                && j["state"] == json!("failed")
                && j["exit_code"] == json!(2)
                && j["image"] == json!("nosuchos")
                && j["parent"] == json!("20200101-000000-1"),
            format!("build-image's job.json {}", j),
        );
    });

    scenario(&mut cx, "jobs: a killed wtl leaves its job running with a free lock, which list_jobs calls lost", &|cx, c, outs| {
        std::fs::write(
            cx.root.join("labs/jb-crash.json"),
            "{ \"machines\": { \"PC\": { \"os\": \"2019\", \"logon\": \"tester\" } }, \"users\": { \"tester\": { \"password\": \"Test!2026\" } } }\n",
        )
        .unwrap();
        for args in [&["build", "--lab", "jb-crash"][..], &["start", "--lab", "jb-crash"], &["stop", "--lab", "jb-crash"]] {
            let i = run(cx, outs, args, &[]);
            c.code(&outs[i].1, 0);
        }
        let before = jb_records(cx);
        let i = run(cx, outs, &["save", "--lab", "jb-crash"], &[("WTL_TEST_CRASH_AT", "save:journal")]);
        c.code(&outs[i].1, 99);
        let new = jb_new(cx, &before);
        let id = new.first().map(|d| d.file_name().unwrap().to_string_lossy().into_owned()).unwrap_or_default();
        let j = new.first().map(|d| jb_json(d)).unwrap_or(Value::Null);
        c.ok(new.len() == 1 && j["state"] == json!("running") && j["exit_code"].is_null() && j["ended"].is_null(), format!("crashed save's job.json {}", j));
        c.ok(new.first().is_some_and(|d| !wtl::jobrec::lock_held(d)), "the crashed save's lock is free");

        let (mut srv, port, _log) = jb_server(cx);
        let r = jb_call(port, "list_jobs", json!({"state": "lost"}));
        let lost = r["structuredContent"]["jobs"].as_array().cloned().unwrap_or_default();
        c.ok(
            lost.iter().any(|j| j["job"] == json!(id) && j["source"] == json!("terminal") && j["lab"] == json!("jb-crash")),
            format!("list_jobs state=lost: {}", r),
        );
        c.ok(lost.iter().all(|j| j["state"] == json!("lost")), format!("only lost ones: {}", r));
        let r = jb_call(port, "job_status", json!({"job": id, "wait": 1}));
        let text = r["content"][0]["text"].as_str().unwrap_or("");
        c.ok(
            r["structuredContent"]["state"] == json!("lost") && r["isError"] == json!(true) && text.contains("its output went to the terminal"),
            format!("job_status of the lost job: {}", r),
        );
        // a lost job cannot be cancelled, and is not touched
        let r = jb_call(port, "cancel_job", json!({"job": id, "wait": 1}));
        c.ok(r["structuredContent"]["state"] == json!("lost"), format!("cancel_job of a lost job: {}", r));
        // nor with force: nothing is signalled, and its record stays as the crash left it
        let r = jb_call(port, "cancel_job", json!({"job": id, "force": true, "wait": 1}));
        let after = new.first().map(|d| jb_json(d)).unwrap_or(Value::Null);
        c.ok(
            r["structuredContent"]["state"] == json!("lost") && r["structuredContent"]["exit_code"].is_null() && after == j,
            format!("forced cancel_job of a lost job: {} (job.json {})", r, after),
        );
        let r = jb_call(port, "list_jobs", json!({"state": "nope"}));
        c.ok(r["isError"] == json!(true), format!("list_jobs state=nope: {}", r));
        let _ = srv.kill();
        let _ = srv.wait();

        let i = run(cx, outs, &["delete", "--lab", "jb-crash"], &[]);
        c.code(&outs[i].1, 0);
        let _ = std::fs::remove_file(cx.root.join("labs/jb-crash.json"));
    });

    scenario(&mut cx, "jobs: a restarted wtl mcp knows the earlier server's jobs and the terminal's", &|cx, c, outs| {
        let app = cx.tmp.join("app").display().to_string();
        // a program that exits 130 by itself (on the mount, so before the start)
        std::fs::write(cx.tmp.join("app/exit130.bat"), "exit /b 130\r\nFAKE_EXIT=130\r\n").unwrap();
        let i = run(cx, outs, &["build", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);

        // the first server: two jobs, then it is killed
        let (mut srv, port, _log) = jb_server(cx);
        let r = jb_call(port, "list_labs", json!({"wait": 60}));
        let j1 = s(&r["structuredContent"], "job").to_string();
        c.ok(r["structuredContent"]["state"] == json!("done") && wtl::jobrec::is_id(&j1), format!("list_labs: {}", r));
        let r = jb_call(port, "start_lab", json!({"lab": "solo", "mount": [format!("X={}", app)], "wait": 120}));
        let j2 = s(&r["structuredContent"], "job").to_string();
        c.ok(r["structuredContent"]["state"] == json!("done"), format!("start_lab: {}", r));
        let rec = jb_json(&cx.root.join("runs/jobs").join(&j2));
        c.ok(
            rec["source"] == json!("mcp")
                && rec["tool"] == json!("start_lab")
                && rec["state"] == json!("done")
                && rec["lab"] == json!("solo")
                && rec["stdout"].as_str().is_some_and(|p| p.ends_with("stdout.txt")),
            format!("start_lab's job.json {}", rec),
        );
        let _ = srv.kill();
        let _ = srv.wait();

        // a command in a terminal
        let before = jb_records(cx);
        let i = run(cx, outs, &["exec", "--lab", "solo", "--run", "X:/setup.bat"], &[]);
        c.code(&outs[i].1, 0);
        let term = jb_new(cx, &before).first().map(|d| d.file_name().unwrap().to_string_lossy().into_owned()).unwrap_or_default();
        // its exit 130 is the program's: failed, not cancelled
        let before = jb_records(cx);
        let i = run(cx, outs, &["exec", "--lab", "solo", "--run", "X:/exit130.bat"], &[]);
        c.code(&outs[i].1, 130);
        let new = jb_new(cx, &before);
        let j = new.first().map(|d| jb_json(d)).unwrap_or(Value::Null);
        c.ok(
            new.len() == 1 && j["state"] == json!("failed") && j["exit_code"] == json!(130) && j["cancelled"] == json!(false),
            format!("exec of a program that exits 130: job.json {}", j),
        );

        // the second server on the same home
        let (mut srv, port, log) = jb_server(cx);
        let r = jb_call(port, "list_jobs", json!({}));
        let jobs = r["structuredContent"]["jobs"].as_array().cloned().unwrap_or_default();
        let ids = jb_ids(&r);
        c.ok(ids.contains(&j1) && ids.contains(&j2) && ids.contains(&term), format!("list_jobs has {} {} {}: {:?}", j1, j2, term, ids));
        c.ok(jobs.len() <= 200, format!("{} jobs listed", jobs.len()));
        let started: Vec<&str> = jobs.iter().map(|j| s(j, "started")).collect();
        let times: Vec<i64> = started.iter().map(|t| chrono::DateTime::parse_from_rfc3339(t).map(|t| t.timestamp()).unwrap_or(0)).collect();
        c.ok(times.windows(2).all(|w| w[0] >= w[1]), format!("newest first: {:?}", started));
        c.ok(jobs.iter().all(|j| j["parent"].is_null()), "no child jobs by default");
        let of = |id: &str| jobs.iter().find(|j| j["job"] == json!(id)).cloned().unwrap_or(Value::Null);
        c.ok(of(&j1)["state"] == json!("done") && of(&j1)["source"] == json!("mcp") && of(&j1)["tool"] == json!("list_labs"), format!("{}", of(&j1)));
        c.ok(
            of(&term)["source"] == json!("terminal") && of(&term)["state"] == json!("done") && of(&term)["run_dir"].is_string(),
            format!("{}", of(&term)),
        );
        // the earlier server's job: its output and parsed result
        let r = jb_call(port, "job_status", json!({"job": j1}));
        let sc = &r["structuredContent"];
        c.ok(sc["state"] == json!("done") && sc["exit_code"] == json!(0) && sc["result"].to_string().contains("\"solo\""), format!("job_status {}: {}", j1, r));
        // the terminal's: no output here, its results folder
        let r = jb_call(port, "job_status", json!({"job": term}));
        let text = r["content"][0]["text"].as_str().unwrap_or("");
        c.ok(
            r["structuredContent"]["state"] == json!("done") && r["structuredContent"]["output_file"].is_null() && text.contains("its output went to the terminal") && text.contains("results: "),
            format!("job_status {}: {}", term, r),
        );
        // filters
        let r = jb_call(port, "list_jobs", json!({"source": "terminal"}));
        c.ok(r["structuredContent"]["jobs"].as_array().is_some_and(|a| !a.is_empty() && a.iter().all(|j| j["source"] == json!("terminal"))), format!("source=terminal: {}", r));
        c.ok(jb_ids(&r).contains(&term) && !jb_ids(&r).contains(&j1), format!("source=terminal ids {:?}", jb_ids(&r)));
        let r = jb_call(port, "list_jobs", json!({"lab": "solo", "source": "mcp"}));
        c.ok(jb_ids(&r).contains(&j2) && !jb_ids(&r).contains(&j1), format!("lab=solo source=mcp: {:?}", jb_ids(&r)));

        // a child job (WTL_JOB_PARENT): hidden unless asked for
        let before = jb_records(cx);
        let i = run(cx, outs, &["build-image", "--os", "nosuchos"], &[("WTL_JOB_PARENT", &j2)]);
        c.code(&outs[i].1, 2);
        let child = jb_new(cx, &before).first().map(|d| d.file_name().unwrap().to_string_lossy().into_owned()).unwrap_or_default();
        c.ok(!jb_ids(&jb_call(port, "list_jobs", json!({}))).contains(&child), "a child job is hidden");
        let r = jb_call(port, "list_jobs", json!({"include_children": true}));
        c.ok(r["structuredContent"]["jobs"].as_array().into_iter().flatten().any(|j| j["job"] == json!(child) && j["parent"] == json!(j2)), format!("include_children: {:?}", jb_ids(&r)));
        // started by a job of wtl mcp (WTL_JOB_SOURCE from its parent): source mcp, and its
        // output is in the parent's log
        let before = jb_records(cx);
        let i = run(cx, outs, &["build-image", "--os", "nosuchos"], &[("WTL_JOB_PARENT", &j2), ("WTL_JOB_SOURCE", "mcp")]);
        c.code(&outs[i].1, 2);
        let mdir = jb_new(cx, &before).first().cloned().unwrap_or_default();
        let mchild = mdir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let rec = jb_json(&mdir);
        c.ok(
            rec["source"] == json!("mcp") && rec["parent"] == json!(j2) && rec["stdout"].is_null() && rec["tool"].is_null(),
            format!("an mcp job's child: job.json {}", rec),
        );
        c.ok(jb_json(&cx.root.join("runs/jobs").join(&child))["source"] == json!("terminal"), "a terminal job's child is terminal");
        let r = jb_call(port, "list_jobs", json!({"include_children": true, "source": "mcp"}));
        c.ok(jb_ids(&r).contains(&mchild) && !jb_ids(&r).contains(&child), format!("include_children source=mcp: {:?}", jb_ids(&r)));
        let r = jb_call(port, "job_status", json!({"job": mchild}));
        let text = r["content"][0]["text"].as_str().unwrap_or("");
        c.ok(text.contains(&format!("the log of job {} that started it", j2)) && !text.contains("went to the terminal"), format!("job_status of an mcp job's child: {}", r));

        // a terminal job this server did not start: cancel_job stops it as Ctrl-C would
        let serial = cx.state("solo").join("WS1.serial.log");
        let hangs = || std::fs::read_to_string(&serial).unwrap_or_default().matches("path=X:\\hang.bat").count();
        let n0 = hangs();
        let before = jb_records(cx);
        let mut ex = cx.spawn_lab(&["exec", "--lab", "solo", "--run", "X:/hang.bat", "--timeout", "10m"], &[]);
        let up = jb_wait(60, &|| hangs() > n0 && jb_new(cx, &before).first().is_some_and(|d| wtl::jobrec::lock_held(d)));
        c.ok(up, "the terminal's hang.bat never started");
        let hid = jb_new(cx, &before).first().map(|d| d.file_name().unwrap().to_string_lossy().into_owned()).unwrap_or_default();
        let r = jb_call(port, "job_status", json!({"job": hid, "wait": 1}));
        c.ok(r["structuredContent"]["state"] == json!("running") && r["isError"] == json!(false), format!("job_status while it runs: {}", r));
        let r = jb_call(port, "cancel_job", json!({"job": hid, "wait": 60}));
        c.ok(r["structuredContent"]["state"] == json!("cancelled") && r["structuredContent"]["exit_code"] == json!(130), format!("cancel_job of a terminal job: {}", r));
        let code = ex.wait().ok().and_then(|s| s.code()).unwrap_or(-1);
        c.ok(code == 130, format!("the terminal's wtl exec: exit {} (want 130)", code));
        c.ok(jb_json(&cx.root.join("runs/jobs").join(&hid))["exit_code"] == json!(130), "its own end is kept");

        // force with wait 0: killed, and its end is recorded all the same
        let n0 = hangs();
        let timeouts = || std::fs::read_to_string(&serial).unwrap_or_default().matches("exit=timeout").count();
        let t0 = timeouts();
        let before = jb_records(cx);
        let mut ex = cx.spawn_lab(&["exec", "--lab", "solo", "--run", "X:/hang.bat", "--timeout", "10s"], &[]);
        let up = jb_wait(60, &|| hangs() > n0 && jb_new(cx, &before).first().is_some_and(|d| wtl::jobrec::lock_held(d)));
        c.ok(up, "the second hang.bat never started");
        let kid = jb_new(cx, &before).first().map(|d| d.file_name().unwrap().to_string_lossy().into_owned()).unwrap_or_default();
        let r = jb_call(port, "cancel_job", json!({"job": kid, "force": true, "wait": 0}));
        let rec = jb_json(&cx.root.join("runs/jobs").join(&kid));
        c.ok(
            r["structuredContent"]["state"] == json!("cancelled")
                && r["structuredContent"]["exit_code"] == json!(137)
                && rec["state"] == json!("cancelled")
                && rec["exit_code"] == json!(137)
                && rec["cancelled"] == json!(true)
                && rec["ended"].is_string(),
            format!("forced cancel_job with wait 0: {} (job.json {})", r, rec),
        );
        let st = ex.wait().ok();
        c.ok(st.is_some_and(|s| s.code().is_none()), format!("the killed wtl exec: {:?}", st));
        // the guest gives up on it after its 10 s
        c.ok(
            jb_wait(60, &|| timeouts() > t0),
            "the killed exec's command never timed out in the guest",
        );

        let _ = srv.kill();
        let _ = srv.wait();
        let o = Out { code: 0, text: log.lock().unwrap().clone(), stdout: String::new() };
        c.has(&o, &format!("job {}: cancelled (pid ", hid));
        c.has(&o, &format!("job {}: cancelled, forced (pid ", kid));
        outs.push(("wtl mcp (server log)".into(), o));
        let i = run(cx, outs, &["stop", "--lab", "solo"], &[]);
        c.code(&outs[i].1, 0);
        let _ = std::fs::remove_file(cx.tmp.join("app/exit130.bat"));
    });
}
