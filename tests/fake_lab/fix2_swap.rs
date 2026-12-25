// Scenarios included into main() of tests/fake_lab.rs; they run in file order.
//
// The second review of `build-image --replace`: one build-image of an image at a time (a second
// one never deletes the first one's staged set), `--delete-labs` looking at the image's labs
// again once it holds every lab's locks (a copy made just before), and rerunning a build-image
// killed halfway through its swap (the swap is finished, nothing is installed again). Each
// scenario has its own lab files (labs/f2s-*.json) and uses base image 2022 (the fix engine
// scenarios before these leave no lab on it), which it leaves with no lab on it.
{
    // ---------------------------------------------------------------- helpers

    /// Write labs/NAME.json: one workgroup machine PC on OS.
    fn f2s_lab(cx: &Ctx, name: &str, os: &str) {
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

    /// Wait for a `wtl` started with spawn_lab: its exit code and output.
    fn f2s_finish(mut child: std::process::Child) -> Out {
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

    fn f2s_images(cx: &Ctx) -> PathBuf {
        cx.root.join("images")
    }

    /// A complete new install of IMAGE staged next to it (`swap.json` "ready"), for OS with the
    /// default computer name and no updates; TAG marks its content.
    fn f2s_ready(cx: &Ctx, image: &str, os: &str, tag: &str) {
        use std::os::unix::fs::MetadataExt;
        let d = f2s_images(cx);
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

    /// The old set of IMAGE in place, marked TAG, and nothing staged.
    fn f2s_image(cx: &Ctx, image: &str, os: &str, tag: &str) {
        let d = f2s_images(cx);
        for ext in ["qcow2.partial", "vars.fd.partial", "json.partial", "swap.json"] {
            let _ = std::fs::remove_file(d.join(format!("{}.{}", image, ext)));
        }
        std::fs::write(d.join(format!("{}.qcow2", image)), wtl::layers::fake_qcow2(None, format!("base=old {}\n", tag).as_bytes())).unwrap();
        std::fs::write(d.join(format!("{}.vars.fd", image)), format!("vars {}", tag)).unwrap();
        std::fs::write(d.join(format!("{}.json", image)), json!({ "os": os, "built_at": tag }).to_string()).unwrap();
    }

    /// Which install each file of IMAGE is: the (image, vars, json) tags.
    fn f2s_set(cx: &Ctx, image: &str) -> (String, String, String) {
        let d = f2s_images(cx);
        let img = disk_content(&d.join(format!("{}.qcow2", image))).get("base").cloned().unwrap_or_default();
        let img = img.rsplit(' ').next().unwrap_or_default().to_string();
        let vars = std::fs::read_to_string(d.join(format!("{}.vars.fd", image))).unwrap_or_default();
        let vars = vars.strip_prefix("vars ").unwrap_or_default().to_string();
        let meta = s(&f2s_json(&d.join(format!("{}.json", image))), "built_at").to_string();
        (img, vars, meta)
    }

    fn f2s_t(tag: &str) -> (String, String, String) {
        (tag.to_string(), tag.to_string(), tag.to_string())
    }

    const F2S_STAGED: [&str; 4] = ["qcow2.partial", "vars.fd.partial", "json.partial", "swap.json"];

    // ---------------------------------------------------------------- r2-swap#0

    scenario(&mut cx, "fix2 swap#0: a second build-image of an image refuses at once, the first one's staged set is kept", &|cx, c, outs| {
        let img = f2s_images(cx).join("2022.qcow2");
        f2s_image(cx, "2022", "2022", "s0o");
        f2s_lab(cx, "f2s-a", "2022");
        let i = run(cx, outs, &["build", "--lab", "f2s-a"], &[]);
        c.code(&outs[i].1, 0);
        c.backing(&cx.state("f2s-a").join("PC-0.qcow2"), &img);
        f2s_ready(cx, "2022", "2022", "s0n");
        // A: swaps the kept install in (and deletes f2s-a); held just before it takes the image's
        // lock for the swap
        let gate = cx.tmp.join("f2s-gate0");
        let _ = std::fs::remove_file(&gate);
        let child = cx.spawn_lab(
            &["build-image", "--os", "2022", "--replace", "--delete-labs"],
            &[("WTL_TEST_WAIT_AT", &format!("image:ready={}", gate.display()))],
        );
        c.ok(f2s_wait(30, &|| gate.is_file()), "build-image A reached the swap");
        // B, for other options, would have discarded A's set as "for other options": refused at
        // once, nothing touched
        let i = run(cx, outs, &["build-image", "--os", "2022", "--replace", "--delete-labs", "--updates"], &[]);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, "base image 2022 is in use: wtl build-image (pid");
        c.has(o, "is installing a new one now; try again when it is done");
        c.lacks(o, "installing again");
        c.lacks(o, "no ISO");
        for ext in F2S_STAGED {
            c.file(&f2s_images(cx).join(format!("2022.{}", ext)));
        }
        c.ok(f2s_json(&f2s_images(cx).join("2022.swap.json"))["state"] == json!("ready"), "A's set is still ready");
        // a build-image without --replace only looks: not refused
        let i = run(cx, outs, &["build-image", "--os", "2022"], &[]);
        c.code(&outs[i].1, 0);
        c.has(&outs[i].1, "already exists");
        let _ = std::fs::remove_file(&gate);
        outs.push(("wtl build-image --os 2022 --replace --delete-labs (A, in the background)".into(), f2s_finish(child)));
        let o = &outs[outs.len() - 1].1;
        c.code(o, 0);
        c.has(o, "deleted lab f2s-a");
        c.has(o, &format!("built {}", img.display()));
        c.lacks(o, "cannot finish swapping");
        c.ok(f2s_set(cx, "2022") == f2s_t("s0n"), format!("A's set is in place: {:?}", f2s_set(cx, "2022")));
        for ext in F2S_STAGED {
            c.no_file(&f2s_images(cx).join(format!("2022.{}", ext)));
        }
        // the image is usable: a lab builds on it
        let i = run(cx, outs, &["build", "--lab", "f2s-a"], &[]);
        c.code(&outs[i].1, 0);
        c.backing(&cx.state("f2s-a").join("PC-0.qcow2"), &img);
        let i = run(cx, outs, &["delete", "--lab", "f2s-a"], &[]);
        c.code(&outs[i].1, 0);
    });

    // ---------------------------------------------------------------- r2-swap#1

    scenario(&mut cx, "fix2 swap#1: a copy made just before --delete-labs locks the labs refuses the swap, nothing deleted", &|cx, c, outs| {
        let img = f2s_images(cx).join("2022.qcow2");
        f2s_image(cx, "2022", "2022", "s1o");
        f2s_lab(cx, "f2s-c", "2022");
        let i = run(cx, outs, &["build", "--lab", "f2s-c"], &[]);
        c.code(&outs[i].1, 0);
        f2s_ready(cx, "2022", "2022", "s1n");
        // held after the labs on the image were looked at again, before they are locked
        let gate = cx.tmp.join("f2s-gate1");
        let _ = std::fs::remove_file(&gate);
        let child = cx.spawn_lab(
            &["build-image", "--os", "2022", "--replace", "--delete-labs"],
            &[("WTL_TEST_WAIT_AT", &format!("image:rescanned={}", gate.display()))],
        );
        c.ok(f2s_wait(30, &|| gate.is_file()), "build-image reached the delete");
        let i = run(cx, outs, &["copy-thin", "--lab", "f2s-c", "--name", "f2s-c-k"], &[]);
        c.code(&outs[i].1, 0);
        let _ = std::fs::remove_file(&gate);
        outs.push(("wtl build-image --os 2022 --replace --delete-labs (in the background)".into(), f2s_finish(child)));
        let o = &outs[outs.len() - 1].1;
        c.code(o, 2);
        c.has(o, &format!("--delete-labs: lab f2s-c-k reads from {} too", img.display()));
        c.has(o, "nothing was deleted");
        c.has(o, "The new image was not swapped in");
        c.lacks(o, "deleted lab");
        c.file(&cx.state("f2s-c").join("PC-0.qcow2"));
        c.file(&cx.state("f2s-c-k").join("env.json"));
        c.ok(f2s_set(cx, "2022") == f2s_t("s1o"), format!("the old set stays: {:?}", f2s_set(cx, "2022")));
        c.file(&f2s_images(cx).join("2022.qcow2.partial"));
        // the copy is a thin copy of f2s-c still, whose disk is there
        c.backing(&cx.state("f2s-c-k").join("PC-0.qcow2"), &cx.state("f2s-c").join("PC-0.qcow2"));
        // run again: the copy is among the labs confirmed, and goes first
        let i = run(cx, outs, &["build-image", "--os", "2022", "--replace", "--delete-labs"], &[]);
        let o = &outs[i].1;
        c.code(o, 0);
        let pos = |n: &str| o.text.find(n);
        c.ok(
            pos("deleted lab f2s-c-k").is_some() && pos("deleted lab f2s-c\n").is_some() && pos("deleted lab f2s-c-k") < pos("deleted lab f2s-c\n"),
            "the copy is deleted before its original",
        );
        c.no_file(&cx.state("f2s-c"));
        c.no_file(&cx.state("f2s-c-k"));
        c.ok(f2s_set(cx, "2022") == f2s_t("s1n"), format!("the new set is in place: {:?}", f2s_set(cx, "2022")));
    });

    // ---------------------------------------------------------------- r2-swap#2

    scenario(&mut cx, "fix2 swap#2: rerunning a build-image --replace killed in its swap finishes it, installs nothing", &|cx, c, outs| {
        let img = f2s_images(cx).join("2022.qcow2");
        let swap = f2s_images(cx).join("2022.swap.json");
        for (n, at) in ["image:journal", "image:swapped-vars", "image:swapped-json", "image:swapped-image"].iter().enumerate() {
            let (old, new) = (format!("s2o{}", n), format!("s2n{}", n));
            f2s_image(cx, "2022", "2022", &old);
            f2s_ready(cx, "2022", "2022", &new);
            let i = run(cx, outs, &["build-image", "--os", "2022", "--replace"], &[("WTL_TEST_CRASH_AT", at)]);
            c.code(&outs[i].1, 99);
            c.ok(f2s_json(&swap)["state"] == json!("swapping"), format!("{}: journal {}", at, f2s_json(&swap)));
            // the same command again
            let i = run(cx, outs, &["build-image", "--os", "2022", "--replace"], &[]);
            let o = &outs[i].1;
            c.code(o, 0);
            c.has(o, "finishing the swap of its new install that was interrupted");
            c.has(o, &format!("built {} (the swap of its new install that was interrupted is finished; nothing is installed again)", img.display()));
            c.lacks(o, "no ISO");
            c.lacks(o, "installing again");
            c.ok(f2s_set(cx, "2022") == f2s_t(&new), format!("{}: the new set {:?}", at, f2s_set(cx, "2022")));
            for ext in F2S_STAGED {
                c.no_file(&f2s_images(cx).join(format!("2022.{}", ext)));
            }
        }
        // a rerun for other options finishes the swap, then says why it installs again (here:
        // no ISO, exit 2); the set swapped in stays
        f2s_image(cx, "2022", "2022", "s2o9");
        f2s_ready(cx, "2022", "2022", "s2n9");
        let i = run(cx, outs, &["build-image", "--os", "2022", "--replace"], &[("WTL_TEST_CRASH_AT", "image:swapped-vars")]);
        c.code(&outs[i].1, 99);
        let i = run(cx, outs, &["build-image", "--os", "2022", "--replace", "--updates"], &[]);
        let o = &outs[i].1;
        c.code(o, 2);
        c.has(o, "finishing the swap of its new install that was interrupted");
        c.has(o, &format!("the install just swapped into {} is for other options (--updates, --computer-name): installing again", img.display()));
        c.has(o, "no ISO");
        c.ok(f2s_set(cx, "2022") == f2s_t("s2n9"), format!("the swap was finished: {:?}", f2s_set(cx, "2022")));
        c.no_file(&swap);
        f2s_image(cx, "2022", "2022", "s2end");
    });

    scenario(&mut cx, "fix2 swap#3: a build-image whose wtl was killed keeps its QEMU: the next one refuses, the .partial is kept", &|cx, c, outs| {
        // a stand-in for the orphaned install QEMU: a live process with the argument wtl-build-2022
        let mut q = std::process::Command::new("sh").args(["-c", "sleep 30; :", "wtl-build-2022"]).spawn().unwrap();
        let rd = cx.root.join("runs/build-2022");
        std::fs::create_dir_all(&rd).unwrap();
        std::fs::write(rd.join("qemu.pid"), format!("{}\n", q.id())).unwrap();
        let partial = cx.root.join("images/2022.qcow2.partial");
        std::fs::write(&partial, b"being installed").unwrap();
        let i = run(cx, outs, &["build-image", "--os", "2022", "--replace"], &[]);
        c.code(&outs[i].1, 2);
        c.has(&outs[i].1, &format!("an earlier install of 2022 is still running (QEMU pid {}", q.id()));
        c.ok(std::fs::read(&partial).ok().as_deref() == Some(&b"being installed"[..]), "the .partial it installs into is kept");
        c.file(&rd.join("qemu.pid"));
        let _ = q.kill();
        let _ = q.wait();
        let _ = std::fs::remove_file(&partial);
        let _ = std::fs::remove_dir_all(&rd);
    });
}
