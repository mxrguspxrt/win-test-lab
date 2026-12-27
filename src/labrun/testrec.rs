//! A test's record in its results folder while it runs: result.json is written again after
//! each step (by [`MultiLab`](super::MultiLab)), events.jsonl gets one line per thing that
//! happens, and each step's output goes to `<machine>/step<n>out.txt` / `step<n>err.txt`
//! (and to stderr) as the guest sends it. The output files are decoded again from the
//! serial log when the steps end, so they come out the same as without this.

use super::StepResult;
use crate::labdef::{self, RunVar};
use crate::logx::log;
use crate::{outputs, util};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// A step the guest started (LAB_STEP_START) and has not reported done (LAB_STEP) yet.
struct Started {
    at: Instant,
    who: String,
    script: String,
}

/// One output stream of one machine, as far as it came.
#[derive(Default)]
struct Stream {
    /// the chunks written (a chunk read again is not written twice)
    seen: HashSet<i64>,
    /// the last line, until its end comes
    part: Vec<u8>,
}

pub(super) struct TestRec {
    /// the results folder (`runs/test/<id>/`)
    pub dir: PathBuf,
    /// the run's variables: secret values are masked
    vars: Vec<RunVar>,
    /// the bytes each secret can be in a program's output, longest first
    secret_bytes: Vec<Vec<u8>>,
    /// the steps that ended, in the order they did
    steps: Vec<StepResult>,
    /// (machine, n) -> the step that started and did not end
    started: BTreeMap<(String, i64), Started>,
    /// (machine, stream) -> what came of it
    streams: BTreeMap<(String, String), Stream>,
}

/// `step<n>out` -> (n, false), `step<n>err` -> (n, true); None for any other stream.
fn step_stream(stream: &str) -> Option<(i64, bool)> {
    let rest = stream.strip_prefix("step")?;
    let (n, err) = match (rest.strip_suffix("out"), rest.strip_suffix("err")) {
        (Some(n), _) => (n, false),
        (_, Some(n)) => (n, true),
        _ => return None,
    };
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((n.parse().ok()?, err))
}

/// The bytes 0x80-0xFF of Windows-1252, and of the console code pages 850 and 437
/// (U+FFFD: no character).
const CP1252: &str = concat!(
    "€\u{fffd}‚ƒ„…†‡ˆ‰Š‹Œ\u{fffd}Ž\u{fffd}\u{fffd}‘’“”•–—˜™š›œ\u{fffd}žŸ",
    "\u{a0}¡¢£¤¥¦§¨©ª«¬\u{ad}®¯°±²³´µ¶·¸¹º»¼½¾¿",
    "ÀÁÂÃÄÅÆÇÈÉÊËÌÍÎÏÐÑÒÓÔÕÖ×ØÙÚÛÜÝÞß",
    "àáâãäåæçèéêëìíîïðñòóôõö÷øùúûüýþÿ",
);
const CP850: &str = concat!(
    "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜø£Ø×ƒ",
    "áíóúñÑªº¿®¬½¼¡«»░▒▓│┤ÁÂÀ©╣║╗╝¢¥┐",
    "└┴┬├─┼ãÃ╚╔╩╦╠═╬¤ðÐÊËÈıÍÎÏ┘┌█▄¦Ì▀",
    "ÓßÔÒõÕµþÞÚÛÙýÝ¯´\u{ad}±‗¾¶§÷¸°¨·¹³²■\u{a0}",
);
const CP437: &str = concat!(
    "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒ",
    "áíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐",
    "└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀",
    "αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}",
);

/// The bytes SECRET can be in a Windows program's output: UTF-8, UTF-16LE, and one byte a
/// character in Windows-1252, 850 or 437 (each where every character of it has a byte).
fn secret_forms(secret: &str) -> Vec<Vec<u8>> {
    let mut forms = vec![secret.as_bytes().to_vec(), secret.encode_utf16().flat_map(u16::to_le_bytes).collect()];
    for high in [CP1252, CP850, CP437] {
        let byte = |c: char| match c {
            _ if c.is_ascii() => Some(c as u8),
            '\u{fffd}' => None,
            _ => high.chars().position(|h| h == c).map(|i| 0x80 + i as u8),
        };
        if let Some(b) = secret.chars().map(byte).collect::<Option<Vec<u8>>>() {
            forms.push(b);
        }
    }
    forms
}

/// LINE with every match of each of FORMS replaced by `***`.
fn mask_bytes(forms: &[Vec<u8>], line: &[u8]) -> Vec<u8> {
    let mut out = line.to_vec();
    for f in forms {
        let mut i = 0;
        while i + f.len() <= out.len() {
            if out[i..].starts_with(f) {
                out.splice(i..i + f.len(), *b"***");
                i += 3;
            } else {
                i += 1;
            }
        }
    }
    out
}

/// Sorted as result.json lists them: by machine, then step number.
fn sort_steps(v: &mut [StepResult]) {
    v.sort_by(|a, b| a.machine.cmp(&b.machine).then(a.n.cmp(&b.n)));
}

impl TestRec {
    pub fn new(dir: &Path, vars: &[RunVar]) -> TestRec {
        let mut secret_bytes: Vec<Vec<u8>> =
            vars.iter().filter(|v| v.secret && !v.value.is_empty()).flat_map(|v| secret_forms(&v.value)).collect();
        secret_bytes.sort_by_key(|b| std::cmp::Reverse(b.len()));
        secret_bytes.dedup();
        TestRec {
            dir: dir.to_path_buf(),
            vars: vars.to_vec(),
            secret_bytes,
            steps: Vec::new(),
            started: BTreeMap::new(),
            streams: BTreeMap::new(),
        }
    }

    fn mask(&self, s: &str) -> String {
        labdef::mask_secrets(&self.vars, s)
    }

    /// One line in events.jsonl: `at` (local time, ms), `event`, then the keys of FIELDS.
    pub fn event(&self, event: &str, fields: Value) {
        let mut m = Map::new();
        m.insert("at".into(), json!(chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false)));
        m.insert("event".into(), json!(event));
        if let Value::Object(f) = fields {
            m.extend(f);
        }
        let line = format!("{}\n", Value::Object(m));
        if let Ok(mut f) = File::options().append(true).create(true).open(self.dir.join("events.jsonl")) {
            let _ = f.write_all(line.as_bytes());
        }
    }

    /// One event from machine VM's guest while the steps run (LINE = `WTL NAME ...`). Returns
    /// true when it was shown here (so the `[guest]` echo leaves it out).
    pub fn guest(&mut self, vm: &str, line: &str) -> bool {
        let Some(ev) = outputs::parse_event(line) else { return false };
        match ev.name.as_str() {
            "LAB_STEP_START" => {
                self.step_start(vm, &ev);
                true
            }
            "OUTPUT" => {
                self.output(vm, &ev);
                false
            }
            "OUTPUT_END" => {
                if let Some(s) = ev.get("stream") {
                    self.flush(vm, s);
                }
                false
            }
            // the step's end and the machine's are recorded by MultiLab (end_step, run_steps)
            "LAB_STEP" | "LAB_RUN_DONE" => false,
            name => {
                let fields: Map<String, Value> = ev.kv.iter().map(|(k, v)| (k.clone(), json!(self.mask(v)))).collect();
                self.event("guest", json!({ "machine": vm, "name": name, "fields": fields, "text": self.mask(&ev.text) }));
                false
            }
        }
    }

    fn step_start(&mut self, vm: &str, ev: &outputs::Event) {
        let Some(n) = ev.get("n").and_then(util::py_int) else { return };
        let who = ev.get("as").unwrap_or("").to_string();
        let script = self.mask(ev.get("script").unwrap_or(""));
        let mut fields = json!({ "machine": vm, "n": n, "as": who, "script": script });
        // the same step again: the machine rebooted and its guest runs its steps again
        let streams = [format!("step{}out", n), format!("step{}err", n)];
        let again = self.started.contains_key(&(vm.to_string(), n))
            || self.steps.iter().any(|s| s.machine == vm && s.n == n)
            || streams.iter().any(|s| self.streams.contains_key(&(vm.to_string(), s.clone())));
        if again {
            self.start_over(vm, n, &streams);
            fields["again"] = json!(true);
        }
        log(&format!("[{} {}] {}: started (step {}{})", vm, who, script, n, if again { ", again" } else { "" }));
        self.event("step_start", fields);
        self.started.insert((vm.to_string(), n), Started { at: Instant::now(), who, script });
    }

    /// Step N of VM starts over: what its last run showed is flushed, its output files are
    /// emptied, and its record goes.
    fn start_over(&mut self, vm: &str, n: i64, streams: &[String]) {
        for s in streams {
            self.flush(vm, s);
            self.streams.remove(&(vm.to_string(), s.clone()));
            let f = self.dir.join(vm).join(format!("{}.txt", s));
            if f.is_file() {
                let _ = File::create(&f);
            }
        }
        self.started.remove(&(vm.to_string(), n));
        self.steps.retain(|s| !(s.machine == vm && s.n == n));
    }

    /// An OUTPUT chunk of a step: appended to its file, its complete lines shown on stderr.
    fn output(&mut self, vm: &str, ev: &outputs::Event) {
        let Some(stream) = ev.get("stream") else { return };
        if step_stream(stream).is_none() {
            return;
        }
        let (Some(seq), Some(bytes)) = (ev.get("seq").and_then(util::py_int), outputs::decode_chunk(&ev.text)) else { return };
        let st = self.streams.entry((vm.to_string(), stream.to_string())).or_default();
        if !st.seen.insert(seq) {
            return;
        }
        let dir = self.dir.join(vm);
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(mut f) = File::options().append(true).create(true).open(dir.join(format!("{}.txt", stream))) {
            let _ = f.write_all(&bytes);
        }
        st.part.extend_from_slice(&bytes);
        let mut lines = Vec::new();
        while let Some(i) = st.part.iter().position(|b| *b == b'\n') {
            lines.push(st.part.drain(..=i).collect::<Vec<u8>>());
        }
        for l in lines {
            self.show(vm, stream, &l);
        }
    }

    /// One line of a step's output on stderr: `  [CL1 2] text` (`  [CL1 2 stderr] text`).
    fn show(&self, vm: &str, stream: &str, line: &[u8]) {
        let Some((n, err)) = step_stream(stream) else { return };
        // a secret is masked in the bytes the program wrote (its code page), then once more
        let line = mask_bytes(&self.secret_bytes, line);
        let text = String::from_utf8_lossy(&line);
        eprintln!("  [{} {}{}] {}", vm, n, if err { " stderr" } else { "" }, self.mask(text.trim_end_matches(['\r', '\n'])));
    }

    /// Show what is left of a stream's last line.
    fn flush(&mut self, vm: &str, stream: &str) {
        let Some(st) = self.streams.get_mut(&(vm.to_string(), stream.to_string())) else { return };
        if st.part.is_empty() {
            return;
        }
        let part = std::mem::take(&mut st.part);
        self.show(vm, stream, &part);
    }

    /// Show what is left of every stream of VM (None: of every machine).
    pub fn flush_all(&mut self, vm: Option<&str>) {
        let keys: Vec<(String, String)> = self.streams.keys().filter(|(m, _)| vm.is_none_or(|v| v == m)).cloned().collect();
        for (m, s) in keys {
            self.flush(&m, &s);
        }
    }

    /// A step's LAB_STEP: keep its record (in place of one of an earlier run of the step).
    pub fn step_end(&mut self, r: StepResult) {
        self.started.remove(&(r.machine.clone(), r.n));
        self.steps.retain(|s| !(s.machine == r.machine && s.n == r.n));
        self.event(
            "step_end",
            json!({ "machine": r.machine, "n": r.n, "as": r.user, "script": r.script, "exit": r.exit,
                    "expect_exit": r.expect_exit, "secs": r.secs, "ok": r.ok }),
        );
        self.steps.push(r);
    }

    /// The steps that ended, sorted.
    pub fn finished(&self) -> Vec<StepResult> {
        let mut v = self.steps.clone();
        sort_steps(&mut v);
        v
    }

    /// The steps that ended and those that started and did not (`exit: "unfinished"`, the
    /// time since they started), sorted. EXPECT gives a step's expect_exit.
    pub fn with_unfinished(&self, expect: impl Fn(&str, i64) -> i64) -> Vec<StepResult> {
        let mut v = self.steps.clone();
        for ((machine, n), s) in &self.started {
            v.push(StepResult {
                machine: machine.clone(),
                user: s.who.clone(),
                n: *n,
                script: s.script.clone(),
                exit: "unfinished".into(),
                expect_exit: expect(machine, *n),
                secs: (s.at.elapsed().as_secs_f64() * 10.0).round() / 10.0,
                ok: false,
            });
        }
        sort_steps(&mut v);
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    #[test]
    fn streams() {
        assert_eq!(step_stream("step1out"), Some((1, false)));
        assert_eq!(step_stream("step12err"), Some((12, true)));
        for s in ["stdout", "stepout", "x3out", "step1", "step-1out", "step1outx"] {
            assert_eq!(step_stream(s), None, "{}", s);
        }
    }

    #[test]
    fn live_output_and_unfinished() {
        let d = std::env::temp_dir().join(format!("wtl-testrec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let vars = vec![RunVar { name: "PW".into(), value: "s3cret".into(), secret: true }];
        let mut r = TestRec::new(&d, &vars);
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        assert!(r.guest("CL1", "WTL LAB_STEP_START machine=CL1 as=system n=2 script=X:%5Ca.bat timeout=60"));
        assert!(!r.guest("CL1", &format!("WTL OUTPUT stream=step2out seq=0 | {}", b64(b"one\r\ntw"))));
        // a chunk read again is not written again
        assert!(!r.guest("CL1", &format!("WTL OUTPUT stream=step2out seq=0 | {}", b64(b"one\r\ntw"))));
        assert!(!r.guest("CL1", &format!("WTL OUTPUT stream=step2out seq=1 | {}", b64(b"o\r\n"))));
        assert!(!r.guest("CL1", &format!("WTL OUTPUT stream=x5out seq=0 | {}", b64(b"exec"))));
        assert!(!r.guest("CL1", "WTL LOG | pw s3cret"));
        assert_eq!(std::fs::read(d.join("CL1/step2out.txt")).unwrap(), b"one\r\ntwo\r\n");
        assert!(!d.join("CL1/x5out.txt").exists());
        let steps = r.with_unfinished(|_, _| 3);
        assert_eq!(steps.len(), 1);
        assert_eq!(
            (steps[0].exit.as_str(), steps[0].script.as_str(), steps[0].expect_exit, steps[0].ok),
            ("unfinished", "X:\\a.bat", 3, false)
        );
        r.step_end(StepResult {
            machine: "CL1".into(),
            user: "system".into(),
            n: 2,
            script: "X:\\a.bat".into(),
            exit: "0".into(),
            expect_exit: 0,
            secs: 1.0,
            ok: true,
        });
        assert_eq!(r.with_unfinished(|_, _| 0).len(), 1);
        let ev = std::fs::read_to_string(d.join("events.jsonl")).unwrap();
        let names: Vec<String> =
            ev.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()["event"].as_str().unwrap_or("").to_string()).collect();
        assert_eq!(names, ["step_start", "guest", "step_end"]);
        assert!(!ev.contains("s3cret") && ev.contains("pw ***"), "{}", ev);
        assert!(ev.starts_with("{\"at\":\"20"), "{}", ev);
        let _ = std::fs::remove_dir_all(&d);
    }

    fn result(n: i64, exit: &str) -> StepResult {
        StepResult {
            machine: "CL1".into(),
            user: "system".into(),
            n,
            script: "X:\\a.bat".into(),
            exit: exit.into(),
            expect_exit: 0,
            secs: 1.0,
            ok: exit == "0",
        }
    }

    #[test]
    fn a_step_run_again_starts_over() {
        let d = std::env::temp_dir().join(format!("wtl-testrec-again-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let mut r = TestRec::new(&d, &[]);
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let start = |n: i64| format!("WTL LAB_STEP_START machine=CL1 as=system n={} script=X:%5Ca.bat timeout=60", n);
        // step 1 ends, step 2 sends a line and a half, then the machine reboots
        r.guest("CL1", &start(1));
        r.guest("CL1", &format!("WTL OUTPUT stream=step1out seq=0 | {}", b64(b"one\r\n")));
        r.step_end(result(1, "0"));
        r.guest("CL1", &start(2));
        r.guest("CL1", &format!("WTL OUTPUT stream=step2out seq=0 | {}", b64(b"old\r\nhal")));
        // the guest runs both again, with seq from 0
        r.guest("CL1", &start(1));
        let steps = r.with_unfinished(|_, _| 0);
        assert_eq!(steps.iter().map(|s| (s.n, s.exit.as_str())).collect::<Vec<_>>(), [(1, "unfinished"), (2, "unfinished")]);
        assert_eq!(std::fs::read(d.join("CL1/step1out.txt")).unwrap(), b"");
        r.guest("CL1", &format!("WTL OUTPUT stream=step1out seq=0 | {}", b64(b"uno\r\n")));
        r.step_end(result(1, "0"));
        r.guest("CL1", &start(2));
        assert_eq!(std::fs::read(d.join("CL1/step2out.txt")).unwrap(), b"");
        r.guest("CL1", &format!("WTL OUTPUT stream=step2out seq=0 | {}", b64(b"new\r\n")));
        r.step_end(result(2, "1"));
        assert_eq!(std::fs::read(d.join("CL1/step1out.txt")).unwrap(), b"uno\r\n");
        assert_eq!(std::fs::read(d.join("CL1/step2out.txt")).unwrap(), b"new\r\n");
        // one record a step: the last run's
        let steps = r.finished();
        assert_eq!(steps.iter().map(|s| (s.n, s.exit.as_str())).collect::<Vec<_>>(), [(1, "0"), (2, "1")]);
        let ev = std::fs::read_to_string(d.join("events.jsonl")).unwrap();
        let ev: Vec<Value> = ev.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        let starts: Vec<(i64, bool)> =
            ev.iter().filter(|e| e["event"] == "step_start").map(|e| (e["n"].as_i64().unwrap(), e["again"] == json!(true))).collect();
        assert_eq!(starts, [(1, false), (2, false), (1, true), (2, true)]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn secrets_masked_in_each_encoding() {
        let forms = secret_forms("Pässwort1");
        assert!(forms.contains(&"Pässwort1".as_bytes().to_vec()));
        assert!(forms.contains(&b"P\xe4sswort1".to_vec()), "cp1252");
        assert!(forms.contains(&b"P\x84sswort1".to_vec()), "cp850 / cp437");
        let utf16: Vec<u8> = "Pässwort1".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert!(forms.contains(&utf16));
        // a character no single-byte page has: UTF-8 and UTF-16 only
        assert_eq!(secret_forms("x\u{4e2d}").len(), 2);
        // 'ı' is in 850 only, '€' in 1252 only
        assert_eq!(secret_forms("aı").len(), 3);
        assert!(secret_forms("a€").contains(&b"a\x80".to_vec()));
        for (t, want) in [(CP1252, 'ÿ'), (CP850, '\u{a0}'), (CP437, '\u{a0}')] {
            assert_eq!(t.chars().count(), 128);
            assert_eq!(t.chars().last(), Some(want));
        }
        let forms = secret_forms("ab");
        assert_eq!(mask_bytes(&forms, b"xabyab"), b"x***y***");
        assert_eq!(mask_bytes(&forms, b"a\0b\0 ab"), b"*** ***");
        let d = std::env::temp_dir().join(format!("wtl-testrec-mask-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let vars = vec![RunVar { name: "PW".into(), value: "Pässwort1".into(), secret: true }];
        let r = TestRec::new(&d, &vars);
        let utf16_line: Vec<u8> = "pw Pässwort1\r\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        for line in [&b"pw P\x84sswort1\r\n"[..], b"pw P\xe4sswort1", "pw Pässwort1".as_bytes(), &utf16_line] {
            let m = mask_bytes(&r.secret_bytes, line);
            assert!(m.windows(3).any(|w| w == b"***") && !m.windows(3).any(|w| w == b"wor" || w == b"w\0o"), "{:?}", m);
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
