// Scenarios included into main() of tests/fake_lab.rs; they run in file order.
{
    // One HTTP POST to wtl mcp; (status, the JSON body or Null).
    fn mcp_post(port: u16, body: &Value, headers: &[(&str, &str)]) -> (u16, Value) {
        let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", port)) else { return (0, Value::Null) };
        let _ = s.set_read_timeout(Some(Duration::from_secs(600)));
        let b = body.to_string();
        let mut req = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n",
            port,
            b.len()
        );
        for (k, v) in headers {
            req.push_str(&format!("{}: {}\r\n", k, v));
        }
        req.push_str("\r\n");
        req.push_str(&b);
        if s.write_all(req.as_bytes()).is_err() {
            return (0, Value::Null);
        }
        let mut resp = Vec::new();
        let _ = s.read_to_end(&mut resp);
        let text = String::from_utf8_lossy(&resp).into_owned();
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let status = head.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    }
    // tools/call as a legacy (2025-11-25) client: the result
    fn mcp_call(port: u16, tool: &str, args: Value) -> Value {
        let (_, b) = mcp_post(
            port,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": args}}),
            &[("MCP-Protocol-Version", "2025-11-25")],
        );
        b["result"].clone()
    }

    scenario(&mut cx, "mcp: an agent builds, starts, execs, cancels and stops a lab over HTTP", &|cx, c, outs| {
        let port = free_port();
        let mut srv = cx.spawn_lab(&["mcp", "--port", &port.to_string()], &[]);
        // the server's log (drained, or a full pipe would block it)
        let log = Arc::new(Mutex::new(String::new()));
        for r in [Box::new(srv.stdout.take().unwrap()) as Box<dyn Read + Send>, Box::new(srv.stderr.take().unwrap())] {
            let log = log.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(r).split(b'\n').map_while(Result::ok) {
                    log.lock().unwrap().push_str(&format!("{}\n", String::from_utf8_lossy(&line)));
                }
            });
        }
        let end = Instant::now() + Duration::from_secs(20);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }

        // the legacy handshake
        let (st, b) = mcp_post(
            port,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}),
            &[],
        );
        c.ok(st == 200 && b["result"]["protocolVersion"] == json!("2025-11-25"), format!("initialize: {} {}", st, b));
        let (st, _) = mcp_post(port, &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}), &[("MCP-Protocol-Version", "2025-11-25")]);
        c.ok(st == 202, format!("notifications/initialized: {}", st));

        // build and start (with a mount), each waited for
        let r = mcp_call(port, "build_lab", json!({"lab": "solo", "wait": 300}));
        c.ok(r["structuredContent"]["state"] == json!("done") && r["isError"] == json!(false), format!("build_lab: {}", r));
        let app = cx.tmp.join("app").display().to_string();
        let r = mcp_call(port, "start_lab", json!({"lab": "solo", "mount": [format!("X={}", app)], "wait": 300}));
        c.ok(r["structuredContent"]["state"] == json!("done"), format!("start_lab: {}", r));
        c.ok(r["structuredContent"]["command"] == json!(format!("wtl start --lab=solo --mount=X={}", app)), format!("start_lab command: {}", r["structuredContent"]["command"]));
        c.ok(cx.live_fakes().len() == 1, format!("running VMs: {:?}", cx.live_fakes()));
        let r = mcp_call(port, "lab_status", json!({"lab": "solo"}));
        c.ok(r["structuredContent"]["result"].is_object(), format!("lab_status parses wtl status --json: {}", r));

        // exec: the command's output and exit code
        let r = mcp_call(port, "exec", json!({"lab": "solo", "run": "X:/setup.bat", "wait": 120}));
        let sc = &r["structuredContent"];
        c.ok(sc["exit_code"] == json!(0) && sc["output"].as_str().is_some_and(|o| o.contains("installing")), format!("exec: {}", r));
        c.ok(std::path::Path::new(sc["output_file"].as_str().unwrap_or("")).is_file(), format!("output file {}", sc["output_file"]));
        // the job's id is its record folder: <runs>/jobs/<YYYYmmdd-HHMMSS>-<pid>[-N]/
        let jid = sc["job"].as_str().unwrap_or("").to_string();
        c.ok(wtl::jobrec::is_id(&jid) && jid.len() >= 17, format!("job id {:?}", jid));
        c.ok(sc["output_file"] == json!(cx.root.join("runs/jobs").join(&jid).join("stdout.txt").display().to_string()), format!("output file {}", sc["output_file"]));
        c.ok(sc["source"] == json!("mcp") && sc["tool"] == json!("exec") && sc["lab"] == json!("solo") && sc["run_dir"].is_string(), format!("exec's summary {}", sc));
        let r = mcp_call(port, "exec", json!({"lab": "solo", "run": "X:/fail.bat", "wait": 120}));
        c.ok(r["structuredContent"]["exit_code"] == json!(3) && r["isError"] == json!(true), format!("exec exit 3: {}", r));

        // a command that hangs: answered as running, then cancelled
        let r = mcp_call(port, "exec", json!({"lab": "solo", "run": "X:/hang.bat", "wait": 1}));
        let job = r["structuredContent"]["job"].as_str().unwrap_or("").to_string();
        c.ok(r["structuredContent"]["state"] == json!("running") && r["isError"] == json!(false), format!("hanging exec: {}", r));
        c.ok(r["content"][0]["text"].as_str().is_some_and(|t| t.contains(&format!("call job_status with job \"{}\"", job))), format!("says how to wait: {}", r["content"][0]["text"]));
        let r = mcp_call(port, "job_status", json!({"job": job, "wait": 1}));
        c.ok(r["structuredContent"]["state"] == json!("running"), format!("job_status while running: {}", r));
        let r = mcp_call(port, "list_jobs", json!({}));
        let jobs = r["structuredContent"]["jobs"].as_array().cloned().unwrap_or_default();
        c.ok(jobs.iter().any(|j| j["job"] == json!(job) && j["state"] == json!("running")), format!("list_jobs: {}", r));
        let r = mcp_call(port, "cancel_job", json!({"job": job, "wait": 60}));
        c.ok(r["structuredContent"]["state"] == json!("cancelled") && r["isError"] == json!(true), format!("cancel_job: {}", r));
        let r = mcp_call(port, "job_status", json!({"job": job}));
        c.ok(r["structuredContent"]["state"] == json!("cancelled"), format!("job_status after cancel: {}", r));

        // bad calls: a result with isError (the model can fix it), an unknown tool is a protocol error
        let r = mcp_call(port, "exec", json!({"lab": "solo"}));
        c.ok(r["isError"] == json!(true) && r["structuredContent"]["log"].as_str().is_some_and(|t| t.contains("wtl exec needs --run")), format!("exec without run: {}", r));
        let r = mcp_call(port, "exec", json!({"lab": "solo", "powershell": "'one'\n'two'"}));
        c.ok(r["isError"] == json!(false) && r["structuredContent"]["output"].as_str().is_some_and(|t| t.contains("'one'\n'two'")), format!("exec of a script: {}", r));
        let (_, b) = mcp_post(port, &json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "nope"}}), &[("MCP-Protocol-Version", "2025-11-25")]);
        c.ok(b["error"]["code"] == json!(-32602), format!("unknown tool: {}", b));
        // a value that looks like an option stays a value
        let r = mcp_call(port, "lab_status", json!({"lab": "--help"}));
        c.ok(r["isError"] == json!(true) && !r["structuredContent"]["log"].as_str().unwrap_or("").contains("Usage:"), format!("--lab=--help: {}", r));

        // a modern (2026-07-28) request: no handshake, the version in _meta and the headers
        let meta = json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientCapabilities": {}});
        let (st, b) = mcp_post(
            port,
            &json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "list_labs", "arguments": {}, "_meta": meta}}),
            &[("MCP-Protocol-Version", "2026-07-28"), ("Mcp-Method", "tools/call"), ("Mcp-Name", "list_labs")],
        );
        let labs = b["result"]["structuredContent"]["result"].to_string();
        c.ok(st == 200 && b["result"]["resultType"] == json!("complete") && labs.contains("\"solo\""), format!("modern list_labs: {} {}", st, b));

        // raw HTTP: a huge chunk size is refused (413) and the server keeps serving; HEAD has no
        // body; a big batch is refused in one error
        let raw = |req: &str| -> String {
            let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", port)) else { return String::new() };
            let _ = s.set_read_timeout(Some(Duration::from_secs(30)));
            let _ = s.write_all(req.as_bytes());
            let mut b = Vec::new();
            let _ = s.read_to_end(&mut b);
            String::from_utf8_lossy(&b).into_owned()
        };
        for _ in 0..70 {
            let r = raw("POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n1\r\nA\r\nffffffffffffffff\r\n");
            if !r.starts_with("HTTP/1.1 413") {
                c.ok(false, format!("a huge chunk: {:?}", r.lines().next()));
                break;
            }
        }
        let r = raw("HEAD /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        c.ok(r.starts_with("HTTP/1.1 405") && r.ends_with("\r\n\r\n"), format!("HEAD: {:?}", r));
        let r = raw(&format!("POST http://127.0.0.1:{}/mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: 40\r\nConnection: close\r\n\r\n{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}}", port));
        c.ok(r.starts_with("HTTP/1.1 200"), format!("absolute-form target: {:?}", r.lines().next()));
        let batch: Vec<Value> = (0..101).map(|i| json!({"jsonrpc": "2.0", "id": i, "method": "ping"})).collect();
        let (st, b) = mcp_post(port, &Value::Array(batch), &[]);
        c.ok(st == 400 && b["error"]["code"] == json!(-32600), format!("a batch of 101: {} {}", st, b));
        let (st, _) = mcp_post(port, &json!({"jsonrpc": "2.0", "id": 5, "method": "ping"}), &[]);
        c.ok(st == 200, format!("still serving after the bad requests: {}", st));

        // a web page may not use it
        let (st, _) = mcp_post(port, &json!({"jsonrpc": "2.0", "id": 4, "method": "ping"}), &[("Origin", "http://evil.example")]);
        c.ok(st == 403, format!("a foreign Origin: {}", st));

        let r = mcp_call(port, "stop_lab", json!({"lab": "solo", "wait": 300}));
        c.ok(r["structuredContent"]["state"] == json!("done"), format!("stop_lab: {}", r));
        c.ok(cx.live_fakes().is_empty(), format!("still running after stop_lab: {:?}", cx.live_fakes()));

        let _ = srv.kill();
        let _ = srv.wait();
        std::thread::sleep(Duration::from_millis(200));
        let text = log.lock().unwrap().clone();
        let o = Out { code: 0, text: text.clone(), stdout: String::new() };
        c.has(&o, &format!("wtl mcp: listening on http://127.0.0.1:{}/mcp (MCP, no authentication)", port));
        c.has(&o, "wtl mcp: only this host may connect (127.0.0.1, ::1)");
        c.has(&o, &format!("job {}: cancelled (from 127.0.0.1)", job));
        c.has(&o, "refused a request from 127.0.0.1 with Origin \"http://evil.example\"");
        outs.push(("wtl mcp (server log)".into(), o));
    });

    scenario(&mut cx, "mcp: --stdio, options and refusals", &|cx, c, outs| {
        // stdio: one message per line in, one answer per line out
        let me = env!("CARGO_BIN_EXE_wtl");
        let mut cmd = Command::new(me);
        cmd.args(["mcp", "--stdio"]).env("WTL_HOME", &cx.root).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut p = cmd.spawn().unwrap();
        {
            let mut i = p.stdin.take().unwrap();
            let _ = writeln!(i, "{}", json!({"jsonrpc": "2.0", "id": 1, "method": "server/discover", "params": {"_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28"}}}));
            let _ = writeln!(i, "{}", json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "lab_files"}}));
            let _ = writeln!(i, "not json");
        }
        let mut out = String::new();
        let _ = p.stdout.take().unwrap().read_to_string(&mut out);
        let _ = p.wait();
        let lines: Vec<Value> = out.lines().map(|l| serde_json::from_str(l).unwrap_or(Value::Null)).collect();
        c.ok(lines.len() == 3, format!("three answers: {:?}", out));
        let by_id = |id: Value| lines.iter().find(|l| l["id"] == id).cloned().unwrap_or(Value::Null);
        c.ok(by_id(json!(1))["result"]["supportedVersions"][0] == json!("2026-07-28"), format!("server/discover: {}", by_id(json!(1))));
        c.ok(by_id(json!(2))["result"]["structuredContent"]["labs"].to_string().contains("\"solo\""), format!("lab_files: {}", by_id(json!(2))));
        c.ok(by_id(Value::Null)["error"]["code"] == json!(-32700), format!("parse error: {}", out));

        // options: a bad --allow, --stdio with --port, a port in use
        let i = run(cx, outs, &["mcp", "--allow", "nope"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, "\"nope\" is not an IP address or network (192.168.1.0/24)");
        let i = run(cx, outs, &["mcp", "--stdio", "--port", "1"], &[]);
        c.code(&outs[i].1, 2);
        let busy = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = busy.local_addr().unwrap().port().to_string();
        let i = run(cx, outs, &["mcp", "--port", &port], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, &format!("wtl mcp: cannot listen on 127.0.0.1:{}", port));
        let i = run(cx, outs, &["mcp", "--help"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "There is no password or token");
    });
}
