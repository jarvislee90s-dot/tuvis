//! 仅独立 Windows debug 测试映像。公开入口无命令、路径、凭据或目标参数。
//! 受控角色使用同一实现的文件库、回收决策、命令行、ConPTY 与原进程句柄。
#[path = "services/antigravity_control/transport/windows/console.rs"]
mod console;
#[path = "services/antigravity_control/transport/windows/environment.rs"]
mod environment;
mod ledger;
#[path = "services/antigravity_control/transport/windows/native.rs"]
mod native;
#[path = "services/antigravity_control/transport/windows/reap.rs"]
mod reap;
#[path = "services/antigravity_control/transport/windows/argv.rs"]
mod windows_argv;
use std::{
    env, fs,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn wait(check: impl Fn() -> bool) {
    let start = Instant::now();
    while !check() {
        assert!(start.elapsed() < Duration::from_secs(18));
        thread::sleep(Duration::from_millis(10));
    }
}
fn scope() -> PathBuf {
    let exe = env::current_exe().unwrap();
    let suffix = exe
        .file_stem()
        .unwrap()
        .to_str()
        .unwrap()
        .strip_prefix("agy_r6_flow_windows-")
        .unwrap();
    assert!(suffix.len() == 16 && suffix.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(
        env::args().skip(1).collect::<Vec<_>>(),
        ["--exact", "--ignored", "isolated_winflow_control"]
    );
    let root = PathBuf::from(env::var_os("TUVIS_P4_ROOT").unwrap())
        .canonicalize()
        .unwrap();
    let home = root.join("home").canonicalize().unwrap();
    assert_ne!(dirs::home_dir().unwrap().canonicalize().unwrap(), home);
    assert_eq!(home.parent(), Some(root.as_path()));
    for k in ["HOME", "TUVIS_HOME", "USERPROFILE"] {
        assert_eq!(
            PathBuf::from(env::var_os(k).unwrap())
                .canonicalize()
                .unwrap(),
            home
        );
    }
    let id = env::var("R6_FLOW_ID").unwrap();
    assert!(id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()));
    let dir = env::current_dir().unwrap().canonicalize().unwrap();
    assert_eq!(dir, home.join(format!("winflow-{id}")));
    assert!(!dir.join(".tuvis").exists());
    dir
}

/// 仅供 tests/agy_r6_flow_windows.rs 中受控的独立测试角色调用。
pub fn run() {
    let dir = scope();
    let mode = env::var("R6_FLOW_CASE").unwrap();
    assert!(matches!(
        mode.as_str(),
        "before" | "launching" | "running" | "lost"
    ));
    match env::var("R6_FLOW_ROLE").unwrap().as_str() {
        "original" => {
            ledger::prepare(&dir);
            let mut owner = Command::new(env::current_exe().unwrap())
                .args(["--exact", "--ignored", "isolated_winflow_control"])
                .env("R6_FLOW_ROLE", "owner")
                .creation_flags(windows::Win32::System::Threading::CREATE_NO_WINDOW.0)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            wait(|| dir.join("at-cut").exists());
            if mode == "lost" {
                assert!(owner.wait().unwrap().success());
            } else {
                assert!(owner.try_wait().unwrap().is_none());
            }
            // 原控制进程退出；仅 owner 持有合成客户端的原始等待句柄。
        }
        "owner" => own(&dir, &mode),
        "replacement" => {
            let old = ledger::recover(&dir, &mode);
            if mode == "lost" {
                assert!(!dir.join("ready").exists());
                assert!(old.verdict(&ledger::open(&dir)).unwrap().is_none());
                return;
            }
            fs::write(dir.join("replacement"), []).unwrap();
            wait(|| dir.join("finished").exists());
            let c = ledger::open(&dir);
            let verdict = old.verdict(&c).unwrap().unwrap();
            if mode == "before" {
                assert_eq!(verdict.0, "notCreated");
                assert!(!dir.join("ready").exists());
            } else {
                assert_eq!(verdict.0, "natural");
                assert!(verdict.1.is_some_and(|ms| ms < 30_000));
                assert!(verdict.2.is_some_and(|kib| kib > 0));
                assert!(dir.join("natural").exists());
            }
            ledger::check_late(&dir, &old);
        }
        _ => panic!("unexpected isolated role"),
    }
}

fn own(dir: &Path, mode: &str) {
    let c = ledger::open(dir);
    let lease = ledger::arm(&c);
    if mode == "before" {
        fs::write(dir.join("at-cut"), []).unwrap();
        wait(|| dir.join("replacement").exists());
        assert_eq!(lease.verdict(&c).unwrap().unwrap().0, "notCreated");
        fs::write(dir.join("finished"), []).unwrap();
        return;
    }
    let mut cmd = Command::new(env::current_exe().unwrap());
    cmd.current_dir(dir)
        .args(["--exact", "--ignored", "isolated_winflow_client"]);
    let prepared = native::Prepared::new(&cmd).unwrap();
    ledger::consume(&c, &lease);
    if mode == "lost" {
        // 模拟消费后失联，替代者不能据此推断未创建。
        fs::write(dir.join("at-cut"), []).unwrap();
        return;
    }
    let process = prepared.spawn().unwrap();
    let born = process.born().unwrap();
    wait(|| dir.join("ready").exists());
    assert_eq!(
        fs::read_to_string(dir.join("ready")).unwrap(),
        process.pid.to_string()
    );
    assert!(!process.poll().unwrap());
    let mut peak = process.working_set().unwrap();
    if mode == "running" {
        lease.running(&c, process.pid, born).unwrap();
    }
    fs::write(dir.join("at-cut"), []).unwrap();
    wait(|| dir.join("replacement").exists());
    assert!(!process.poll().unwrap());
    if mode == "launching" {
        lease.running(&c, process.pid, born).unwrap();
    }
    peak = peak.max(process.working_set().unwrap());
    fs::write(dir.join("release"), []).unwrap();
    wait(|| process.poll().unwrap());
    let elapsed = process.started_at.elapsed().as_millis() as u64;
    assert!(elapsed < 30_000 && dir.join("natural").exists());
    let tx = c.unchecked_transaction().unwrap();
    assert!(lease
        .complete(&tx, "natural", Some(elapsed), Some(peak / 1024), false)
        .unwrap());
    tx.commit().unwrap();
    drop(process);
    fs::write(dir.join("finished"), []).unwrap();
}
