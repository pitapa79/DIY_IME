//! 共有台帳の試作（#342）。世代ファイルの「借用」だけで、取消完了後に
//! 古い許可の配送・Worker実行が起きないことを本物のプロセスで確かめる。
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::windows::{
        fs::OpenOptionsExt,
        io::AsRawHandle,
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread::sleep,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::HANDLE,
    System::{
        JobObjects::*,
        Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
    },
};
const NO_WINDOW: u32 = 0x0800_0000;
const DELETE_ON_CLOSE: u32 = 0x0400_0000;
fn now() -> i64 {
    let (mut t, mut f) = (0, 0);
    unsafe { QueryPerformanceCounter(&mut t); QueryPerformanceFrequency(&mut f) };
    ((t as i128) * 1_000_000 / f as i128) as i64 // µs。プロセス間で共通
}
struct Rng(u64);
impl Rng {
    fn next(&mut self, n: u64) -> u64 { self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17; self.0 % n }
}
fn ms(n: u64) { sleep(Duration::from_millis(n)) }
struct Log(File);
impl Log {
    fn open(root: &Path, name: &str) -> Self { Self(OpenOptions::new().append(true).create(true).open(root.join(name)).unwrap()) }
    fn put(&mut self, line: String) { self.0.write_all((line + "\n").as_bytes()).unwrap() }
}
// ---- 台帳 ----
type Saved = BTreeSet<String>;
fn read_state(root: &Path) -> Option<(u64, Saved)> {
    let text = {
        use std::io::Read;
        let mut s = String::new();
        OpenOptions::new().read(true).share_mode(7).open(root.join("state")).ok()?.read_to_string(&mut s).ok()?;
        s
    };
    let mut lines = text.lines();
    let g = lines.next()?.parse().ok()?;
    let saved = lines.next()?.split(',').filter(|s| !s.is_empty()).map(str::to_owned).collect();
    (lines.next()? == "end").then_some((g, saved))
}
fn write_state(root: &Path, g: u64, saved: &Saved) -> bool {
    let tmp = root.join(format!("state-{}.tmp", std::process::id()));
    let mut f = File::create(&tmp).unwrap();
    f.write_all(format!("{g}\n{}\nend\n", saved.iter().cloned().collect::<Vec<_>>().join(",")).as_bytes()).unwrap();
    f.sync_all().unwrap();
    drop(f);
    (0..200).any(|_| { let ok = fs::rename(&tmp, root.join("state")).is_ok(); if !ok { ms(1) } ok })
}
fn write_lock(root: &Path) -> File {
    loop {
        if let Ok(f) = OpenOptions::new().read(true).write(true).create(true).truncate(false).share_mode(0).open(root.join("write.lock")) { return f }
        ms(1)
    }
}
fn lease(root: &Path, g: u64) -> Option<File> {
    OpenOptions::new().read(true).write(true).create(true).truncate(false).share_mode(3).open(root.join(format!("lease-{g}"))).ok()
}
/// 世代gより古い借用がすべて手放されたか。OSの排他で確かめる。
fn old_released(root: &Path, g: u64) -> bool {
    for e in fs::read_dir(root).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(n) = name.strip_prefix("lease-").and_then(|n| n.parse::<u64>().ok()) else { continue };
        if n < g {
            match OpenOptions::new().access_mode(0x8001_0000).share_mode(0).custom_flags(DELETE_ON_CLOSE).open(e.path()) {
                Ok(_) => {}
                Err(x) if x.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return false,
            }
        }
    }
    true
}
// ---- 模擬Worker（取り消しを無視して動き続ける） ----
/// nameはHostが付ける固有名。PIDはWindowsが再利用するため判定に使わない。
fn worker(root: &Path, name: &str) {
    let mut log = Log::open(root, &format!("worker-{name}.log"));
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || { for l in std::io::stdin().lines() { if l.is_err() || tx.send(l.unwrap()).is_err() { break } } });
    let mut rng = Rng(now() as u64 | 1);
    loop {
        log.put(format!("A {}", now()));
        if let Ok(l) = rx.recv_timeout(Duration::from_millis(2)) {
            if rng.next(20) == 0 { continue } // 返事をしないWorker
            ms(rng.next(4));
            println!("{l}");
        }
    }
}
// ---- 模擬Host ----
struct Job(HANDLE);
impl Job {
    fn new() -> Self { unsafe {
        let j = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        let mut l: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        l.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        assert!(SetInformationJobObject(j, JobObjectExtendedLimitInformation, (&raw const l).cast(), size_of_val(&l) as u32) != 0);
        Self(j)
    } }
}
fn host(root: &Path, required: &str, mutant: &str, seed: u64) {
    let pid = std::process::id();
    let mut log = Log::open(root, &format!("host-{pid}.log"));
    let mut rng = Rng(seed | 1);
    let exe = std::env::current_exe().unwrap();
    let job = Job::new();
    let (mut checks, mut check_us) = (0u64, 0i64);
    loop {
        // 借用 → 読み直し
        let Some((mut g, saved)) = read_state(root) else { ms(1); continue };
        let Some(first) = lease(root, g) else { ms(1); continue };
        if read_state(root).map(|s| s.0) != Some(g) { continue }
        let mut held = Some(first);
        if !saved.contains(required) { drop(held); ms(5); continue }
        if mutant == "nolease" { held = None }
        let name = format!("{pid}x{}", now());
        log.put(format!("S {} {g} {name}", now()));
        let mut child: Child = Command::new(&exe).arg("worker").arg(root).arg(&name).creation_flags(NO_WINDOW)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        unsafe { assert!(AssignProcessToJobObject(job.0, child.as_raw_handle() as HANDLE) != 0) };
        let mut stdin = child.stdin.take().unwrap();
        let out = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || { for l in BufReader::new(out).lines().map_while(Result::ok) { if tx.send(l).is_err() { break } } });
        let mut n = 0u64;
        let mut waiting: Option<Instant> = None;
        loop {
            let t = now();
            let state = read_state(root);
            check_us += now() - t; checks += 1;
            let Some((cur, saved)) = state else { break };
            if cur != g {
                if !saved.contains(required) { break }
                // 自分に関係のない取消。新しい世代を借り、読み直してから古い世代を手放す。
                let Some(next) = lease(root, cur) else { continue };
                if read_state(root).map(|s| s.0) != Some(cur) { continue }
                g = cur;
                // 両方を借りている間に記録する。古い世代はこの後に手放す。
                log.put(format!("G {} {g} {name}", now()));
                if mutant != "nolease" { held = Some(next) }
            }
            match waiting {
                None => {
                    if rng.next(4) == 0 { ms(rng.next(3)) } // 確認と配送の間に割り込ませる
                    n += 1;
                    if writeln!(stdin, "{n}").is_err() { break }
                    log.put(format!("D {} {g}", now()));
                    waiting = Some(Instant::now());
                }
                Some(since) => match rx.recv_timeout(Duration::from_millis(2)) {
                    Ok(_) => {
                        // 結果を渡す直前にもう一度確かめる
                        if read_state(root).map(|s| s.0) == Some(g) { log.put(format!("R {} {g}", now())) }
                        waiting = None;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => if since.elapsed() > Duration::from_millis(200) { waiting = None },
                    Err(_) => break,
                },
            }
        }
        if mutant == "earlydrop" { held = None; ms(rng.next(10)) }
        let _ = child.kill();
        child.wait().unwrap(); // 実終了を確認してから
        log.put(format!("E {} {g} {name}", now()));
        drop(held);
        log.put(format!("C {} {checks} {check_us}", now()));
    }
}
// ---- 模擬Editor（許可の保存・取消） ----
fn editor(root: &Path, mutant: &str, seed: u64) {
    let pid = std::process::id();
    let mut log = Log::open(root, &format!("editor-{pid}.log"));
    let mut rng = Rng(seed | 1);
    let mut n = 0;
    loop {
        ms(rng.next(60));
        let op = rng.next(10);
        let lock = write_lock(root);
        let Some((g, mut saved)) = read_state(root) else { log.put(format!("B {}", now())); drop(lock); ms(1); continue };
        if op < 6 {
            n += 1;
            let add = format!("U{pid}x{n}");
            saved.insert(add.clone()); saved.insert("X".into()); saved.insert("Y".into());
            if write_state(root, g, &saved) { log.put(format!("ADD {} {add}", now())) }
            drop(lock);
        } else {
            let victim = if rng.next(2) == 0 { "X" } else { "Y" };
            saved.remove(victim);
            let g = g + 1;
            let ok = write_state(root, g, &saved);
            drop(lock);
            if !ok { continue }
            let started = now();
            log.put(format!("REV {started} {g} {victim}"));
            let done = mutant == "nowait" || (0..500).any(|_| old_released(root, g) || { ms(1); false });
            if done { log.put(format!("DONE {} {g} {}", now(), now() - started)) } else { log.put(format!("INC {} {g}", now())) }
        }
    }
}
#[link(name = "ntdll")]
unsafe extern "system" { fn NtSuspendProcess(h: HANDLE) -> i32; fn NtResumeProcess(h: HANDLE) -> i32; }
fn harness(root: &Path, seconds: u64, mutant: &str, seed: u64) -> bool {
    let _ = fs::remove_dir_all(root);
    fs::create_dir_all(root).unwrap();
    assert!(write_state(root, 1, &["X".to_string(), "Y".into()].into()));
    let mut rng = Rng(seed | 1);
    let exe = std::env::current_exe().unwrap();
    let job = Job::new(); // 試験の終了時に全プロセスを確実に回収する
    let mut seeds = Rng(seed.wrapping_mul(77) | 1);
    let mut spawn = |kind: usize| {
        let mut c = Command::new(&exe);
        match kind { 0 | 1 => c.args(["host", "X"]), 2 => c.args(["host", "Y"]), _ => c.args(["editor", "-"]) };
        let child = c.arg(root).arg(mutant).arg(seeds.next(u64::MAX).to_string()).creation_flags(NO_WINDOW).spawn().unwrap();
        unsafe { assert!(AssignProcessToJobObject(job.0, child.as_raw_handle() as HANDLE) != 0) };
        child
    };
    let mut all: Vec<Child> = (0..5).map(&mut spawn).collect();
    let (mut kills, mut pauses) = (0, 0);
    let end = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < end {
        ms(50 + rng.next(400));
        let i = rng.next(5) as usize;
        if let Some(code) = all[i].try_wait().unwrap() { println!("想定外の終了 {i} {code}"); all[i] = spawn(i); continue }
        match rng.next(3) {
            0 => { all[i].kill().unwrap(); all[i].wait().unwrap(); kills += 1; all[i] = spawn(i) }
            1 => { // 応答しないプロセス
                let h = all[i].as_raw_handle() as HANDLE;
                unsafe { NtSuspendProcess(h) };
                ms(rng.next(1500));
                unsafe { NtResumeProcess(h) };
                pauses += 1;
            }
            _ => {}
        }
    }
    for c in &mut all { let _ = c.kill(); c.wait().unwrap(); }
    // ---- 判定 ----
    let mut done: Vec<(i64, u64)> = vec![];
    let mut latency: Vec<i64> = vec![];
    let (mut revoked, mut incomplete, mut broken) = (0, 0, 0);
    let mut added = BTreeSet::new();
    let mut events: Vec<(i64, u64, char)> = vec![];
    let mut workers: BTreeMap<String, Vec<(i64, u64)>> = BTreeMap::new();
    let mut ended: BTreeSet<String> = BTreeSet::new();
    let (mut checks, mut check_us) = (0u64, 0u64);
    let mut beats: Vec<(String, i64)> = vec![];
    for e in fs::read_dir(root).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".log") { continue }
        let text = fs::read_to_string(e.path()).unwrap();
        let mut last = (0, 0);
        for l in text.lines() {
            let f: Vec<&str> = l.split(' ').collect();
            if f.len() < 2 { continue }
            let t: i64 = f[1].parse().unwrap_or(0);
            match f[0] {
                "DONE" if f.len() == 4 => { done.push((t, f[2].parse().unwrap())); latency.push(f[3].parse().unwrap()) }
                "REV" => revoked += 1,
                "INC" => incomplete += 1,
                "B" => broken += 1,
                "ADD" if f.len() == 3 => { added.insert(f[2].to_string()); }
                "D" | "R" if f.len() == 3 => events.push((t, f[2].parse().unwrap(), f[0].chars().next().unwrap())),
                "S" | "G" if f.len() == 4 => workers.entry(f[3].to_string()).or_default().push((t, f[2].parse().unwrap())),
                "E" if f.len() == 4 => { ended.insert(f[3].to_string()); }
                "C" if f.len() == 4 => last = (f[2].parse().unwrap(), f[3].parse().unwrap()),
                "A" => beats.push((name.trim_start_matches("worker-").trim_end_matches(".log").to_string(), t)),
                _ => {}
            }
        }
        checks += last.0; check_us += last.1;
    }
    done.sort_unstable();
    // 時刻順に見た「その時点までに完了した最大の世代」
    let mut high = 0;
    let frontier: Vec<(i64, u64)> = done.iter().map(|&(t, g)| { high = high.max(g); (t, high) }).collect();
    let fence = |t: i64| { let i = frontier.partition_point(|x| x.0 < t); if i == 0 { 0 } else { frontier[i - 1].1 } };
    let bad_delivery = events.iter().filter(|e| e.1 < fence(e.0)).count();
    let (mut bad_worker, mut orphan, mut orphan_us) = (0, 0, 0);
    for (pid, t) in &beats {
        let Some(h) = workers.get(pid) else { continue };
        // Sは起動前、Gは古い世代を手放す前に記録される。心拍の時点で有効な最後の記録が許可の世代。
        let g = h[h.partition_point(|x| x.0 <= *t).max(1) - 1].1;
        if g < fence(*t) {
            let from = frontier.iter().find(|x| x.1 > g).unwrap().0;
            if ended.contains(pid) { bad_worker += 1; } else { orphan += 1; orphan_us = orphan_us.max(t - from) }
        }
    }
    let lost = match read_state(root) { Some((_, saved)) => added.difference(&saved).count(), None => usize::MAX };
    latency.sort_unstable();
    let q = |p: usize| latency.get((latency.len() * p / 100).min(latency.len().saturating_sub(1))).copied().unwrap_or(0) as f64 / 1000.0;
    let bad = bad_delivery + bad_worker;
    println!("[{}] seed={seed} {seconds}s 配送{} 取消{revoked} 完了{} 未完了{incomplete} 強制終了{kills} 停止{pauses} 保存{} | 違反: 配送{bad_delivery} Worker{bad_worker} 保存の消失{lost} 読取失敗{broken} | 強制終了されたHostのWorkerの残り{orphan}回 最大{:.1}ms | 取消完了 P50 {:.1} P95 {:.1} 最大 {:.1}ms | 世代確認 平均{:.0}µs({checks}回)",
        if mutant == "none" { "正しい手順" } else { mutant }, events.len(), done.len(), added.len(), orphan_us as f64 / 1000.0, q(50), q(95), q(100), check_us as f64 / checks.max(1) as f64);
    // 試験プロセスの回収を待ってから片づける
    unsafe { TerminateJobObject(job.0, 0) };
    ms(500);
    let _ = fs::remove_dir_all(root);
    if mutant == "none" { bad == 0 && lost == 0 && broken == 0 && !events.is_empty() && !done.is_empty() } else { bad > 0 }
}
fn main() {
    let a: Vec<String> = std::env::args().collect();
    match a[1].as_str() {
        "worker" => worker(Path::new(&a[2]), &a[3]),
        "host" => host(Path::new(&a[3]), &a[2], &a[4], a[5].parse().unwrap()),
        "editor" => editor(Path::new(&a[3]), &a[4], a[5].parse().unwrap()),
        "harness" => {
            let root = PathBuf::from(&a[2]);
            if !harness(&root, a[3].parse().unwrap(), &a[4], a[5].parse().unwrap()) { println!("=> 期待と違う結果"); std::process::exit(1) }
        }
        _ => panic!("harness ROOT SECONDS none|nolease|earlydrop|nowait SEED"),
    }
}
