//! 仅在独立 Windows 影子环境执行，子进程固定为本测试映像。
#![cfg(all(windows, debug_assertions, feature = "agy-r6-harness"))]
#[path = "../src/services/antigravity_control/transport/windows/console.rs"]
mod console;
#[path = "../src/services/antigravity_control/transport/windows/environment.rs"]
mod environment;
#[path = "../src/services/antigravity_control/transport/windows/native.rs"]
mod native;
#[path = "../src/services/antigravity_control/transport/windows/reap.rs"]
mod reap;
#[path = "../src/services/antigravity_control/transport/windows/argv.rs"]
mod windows_argv;

// 原样编译 Client 析构与转交；只替换公共层的两个内存资源，以析构计数观察归还。
#[allow(dead_code, unused_imports)]
#[path = "../src/services/antigravity_control/transport/windows.rs"]
mod platform;
mod adapter {
    pub mod antigravity {
        pub mod launch {
            pub type DeliveryGuard = crate::Permit;
        }
    }
}
struct Permit(std::sync::Arc<std::sync::atomic::AtomicUsize>);
impl Drop for Permit {
    fn drop(&mut self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}
// 本目标不能构造正式发送参数，专用入口只接受 current_exe。
fn cli_args(_: &str, _: &str) -> Option<Vec<String>> {
    None
}

use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{System::Console::*, UI::WindowsAndMessaging::GetForegroundWindow};

const SPECIAL: &[&str] = &["空间 😀", "a b\\", "a\\\"b", "x\ty", "plain\\", ""];

fn shadow() -> PathBuf {
    let root = PathBuf::from(env::var_os("TUVIS_P4_ROOT").expect("explicit shadow root"));
    assert!(root.is_absolute());
    let home = root.join("home").canonicalize().unwrap();
    for name in ["HOME", "USERPROFILE", "TUVIS_HOME"] {
        assert_eq!(
            PathBuf::from(env::var_os(name).unwrap())
                .canonicalize()
                .unwrap(),
            home
        );
    }
    // Windows 已知用户目录不服从 HOME，禁止把普通用户目录当影子根。
    let profile = dirs::home_dir().unwrap().canonicalize().unwrap();
    assert_ne!(home, profile);
    assert_eq!(home.parent(), Some(root.canonicalize().unwrap().as_path()));
    home
}

fn command(cwd: &Path) -> Command {
    let mut cmd = Command::new(env::current_exe().unwrap());
    cmd.current_dir(cwd)
        .args(["--exact", "--ignored", "--nocapture", "isolated_client"])
        .args(SPECIAL)
        .env("R6_T13_CHILD", cwd)
        .env("R6_T13_TEXT", "值=😀")
        .env_remove("cArGo_MaNiFeSt_DiR");
    cmd
}

#[test]
#[ignore = "只由本目标通过本次独占 ConPTY 启动"]
fn isolated_client() {
    let cwd = env::current_dir().unwrap().canonicalize().unwrap();
    assert_eq!(cwd.parent(), Some(shadow().as_path()));
    assert_eq!(
        cwd,
        PathBuf::from(env::var_os("R6_T13_CHILD").unwrap())
            .canonicalize()
            .unwrap()
    );
    assert_eq!(env::var("R6_T13_TEXT").unwrap(), "值=😀");
    assert!(env::var_os("CARGO_MANIFEST_DIR").is_none());
    let args = env::args().skip(5).collect::<Vec<_>>();
    assert_eq!(&args[..SPECIAL.len()], SPECIAL);
    if args.len() > SPECIAL.len() {
        let all = env::args().skip(1).collect::<Vec<_>>();
        let program = env::args_os().next().unwrap();
        assert_eq!(
            windows_argv::encode(Path::new(&program), &all)
                .unwrap()
                .len(),
            32767
        );
    }
    // SAFETY: 只查询本次进程自己的标准流与当前独占控制台，绝不向输入端写入。
    unsafe {
        for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            let mut mode = CONSOLE_MODE::default();
            GetConsoleMode(GetStdHandle(which).unwrap(), &mut mode).unwrap();
        }
        let mut pids = [0; 2];
        assert_eq!(GetConsoleProcessList(&mut pids), 1);
        assert_eq!(pids[0], std::process::id());
    }
    // 大于管道容量；排空线程若未独立工作，父进程不会看到 ready。
    io::stdout()
        .lock()
        .write_all(&vec![b'x'; 1024 * 1024])
        .unwrap();
    io::stdout().flush().unwrap();
    fs::write(cwd.join("ready.tmp"), std::process::id().to_string()).unwrap();
    fs::rename(cwd.join("ready.tmp"), cwd.join("ready")).unwrap();
    let start = Instant::now();
    while !cwd.join("release").exists() && start.elapsed() < Duration::from_secs(20) {
        thread::sleep(Duration::from_millis(10));
    }
    fs::write(cwd.join("natural"), b"ok").unwrap();
}

fn run_client(force: bool, limit: bool) {
    let dir = tempfile::Builder::new()
        .prefix("R6 空间 ")
        .tempdir_in(shadow())
        .unwrap();
    let cwd = dir.path();
    let mut cmd = command(cwd);
    assert!(env::var_os("CARGO_MANIFEST_DIR").is_some());
    if limit {
        let args = cmd
            .get_args()
            .map(|a| a.to_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        let n = windows_argv::encode(Path::new(cmd.get_program()), &args)
            .unwrap()
            .len();
        let mut too_long = command(cwd);
        too_long.arg("x".repeat(32767 - n));
        assert!(
            matches!(native::Prepared::new(&too_long),Err(e) if e.kind()==io::ErrorKind::InvalidInput)
        );
        cmd.arg("x".repeat(32766 - n));
    }
    // SAFETY: 只读比较前台窗口，不发送事件或读取窗口内容。
    let foreground = unsafe { GetForegroundWindow() };
    let prepared = native::Prepared::new(&cmd).unwrap();
    let (pipes, threads) = prepared.lifetimes();
    thread::sleep(Duration::from_millis(100));
    assert!(pipes.upgrade().is_some());
    let mut process = prepared.spawn().unwrap();
    assert!(pipes.upgrade().is_none());
    let born = process.born().expect("original FILETIME and image");
    let ready = cwd.join("ready");
    while !ready.exists() && process.started_at.elapsed() < Duration::from_secs(15) {
        assert!(!process.poll().unwrap(), "client exited before ready");
        thread::sleep(Duration::from_millis(10));
    }
    if !ready.exists() {
        let _ = process.stop_once();
        panic!("ConPTY drain stalled");
    }
    assert_eq!(fs::read_to_string(ready).unwrap(), process.pid.to_string());
    assert!(process.working_set().is_some_and(|n| n > 0));
    assert!(native::working_set_for(process.pid, born).is_some_and(|n| n > 0));
    assert_eq!(native::working_set_for(process.pid, born + 1), None);
    assert!(!process.poll().unwrap());
    // SAFETY: 同上，只读前台窗口。
    assert_eq!(unsafe { GetForegroundWindow() }, foreground);
    if force {
        process.stop_once().unwrap();
        process.stop_once().unwrap();
        assert!(process.killed());
    } else {
        fs::write(cwd.join("release"), b"ok").unwrap();
    }
    while !process.poll().unwrap() {
        assert!(process.started_at.elapsed() < Duration::from_secs(30));
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(process.born(), Some(born));
    assert_eq!(process.working_set(), None);
    assert_eq!(cwd.join("natural").exists(), !force);
    drop(process);
    wait_for(|| threads.upgrade().is_none());
}

#[test]
fn agy_r6_t13_01_client_exit() {
    let dir = tempfile::tempdir_in(shadow()).unwrap();
    let missing = dir.path().join("missing cwd");
    let prepared = native::Prepared::new(&command(&missing)).unwrap();
    let (pipes, threads) = prepared.lifetimes();
    assert!(prepared.spawn().is_err());
    assert!(pipes.upgrade().is_none());
    wait_for(|| threads.upgrade().is_none());
    let cancelled = native::Prepared::new(&command(dir.path())).unwrap();
    let (pipes, threads) = cancelled.lifetimes();
    assert!(pipes.upgrade().is_some());
    drop(cancelled);
    assert!(pipes.upgrade().is_none());
    wait_for(|| threads.upgrade().is_none());
    assert!(!dir.path().join("ready").exists());
    assert!(!missing.exists());
    run_client(false, false);
    run_client(true, false);
}

#[test]
fn agy_r6_t13_03_platform_reap() {
    run_client(false, true);
}

#[test]
fn agy_r6_t13_02_lost_owner_original_handle() {
    let dir = tempfile::tempdir_in(shadow()).unwrap();
    let cwd = dir.path();
    let mut prepared = native::Prepared::new(&command(cwd)).unwrap();
    prepared.expect_other_image(tempfile::tempfile_in(cwd).unwrap());
    let mut process = prepared
        .spawn()
        .expect("post-create mismatch must retain the child");
    assert_eq!(process.born(), None);
    assert_eq!(
        process.stop_once().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(!process.killed());
    assert_eq!(process.working_set(), None);
    assert!(!process.poll().unwrap());
    fs::write(cwd.join("release"), b"ok").unwrap();
    while !process.poll().unwrap() {
        assert!(process.started_at.elapsed() < Duration::from_secs(30));
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        fs::read_to_string(cwd.join("ready")).unwrap(),
        process.pid.to_string()
    );
    assert!(cwd.join("natural").exists());
    assert!(!process.killed());
}

fn wait_for(mut check: impl FnMut() -> bool) {
    let start = Instant::now();
    while !check() {
        assert!(start.elapsed() < Duration::from_secs(15), "fixture timeout");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn agy_r6_t13_02_drop_waits_for_unverified_original() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    };
    for mismatch in [true, false] {
        let dir = tempfile::tempdir_in(shadow()).unwrap();
        let cwd = dir.path();
        let other = mismatch.then(|| tempfile::tempfile_in(cwd).unwrap());
        let prepared = platform::Prepared::fixture(&command(cwd), other).unwrap();
        let mut client = prepared.spawn().unwrap();
        let born = client.born();
        assert_eq!(born.is_none(), mismatch);
        wait_for(|| cwd.join("ready").exists());
        let returns = Arc::new(AtomicUsize::new(0));
        let verdict = Arc::new(Mutex::new(None));
        client.register(Permit(returns.clone()), born, Permit(returns.clone()));
        client.bind_verdict(verdict.clone());
        let confirmed = client.confirmed_arc();
        let forced = client.forced_arc();
        let observed = client.observe_handoff();
        drop(client);
        observed.recv_timeout(Duration::from_secs(5)).unwrap();
        if mismatch {
            assert_eq!(returns.load(Ordering::SeqCst), 0);
            assert!(confirmed.lock().unwrap().is_none());
            assert!(verdict.lock().unwrap().is_none());
            fs::write(cwd.join("release"), []).unwrap();
        }
        wait_for(|| verdict.lock().unwrap().is_some());
        assert_eq!(returns.load(Ordering::SeqCst), 2);
        assert_eq!(forced.load(Ordering::Acquire), !mismatch);
        assert_eq!(
            verdict.lock().unwrap().unwrap(),
            (confirmed.lock().unwrap().unwrap(), mismatch)
        );
        assert_eq!(cwd.join("natural").exists(), mismatch);
    }
}

// 控制进程只运行本测试映像，独立等待者保留原始客户端句柄。
// 从不把替代控制进程退出、旧报告、单独 PID 或标记文件视为客户端退出证据。
fn control(cwd: &Path, role: &str) -> Command {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    let mut cmd = Command::new(env::current_exe().unwrap());
    cmd.current_dir(cwd)
        .args(["--exact", "--ignored", "isolated_control"])
        .env("R6_T13_ROLE", role)
        .creation_flags(windows::Win32::System::Threading::CREATE_NO_WINDOW.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

#[test]
#[ignore = "只由本目标在隔离目录中启动"]
fn isolated_control() {
    let cwd = env::current_dir().unwrap().canonicalize().unwrap();
    assert_eq!(cwd.parent(), Some(shadow().as_path()));
    let running = cwd.join("running");
    match env::var("R6_T13_ROLE").unwrap().as_str() {
        "parent" => {
            let mut owner = control(&cwd, "owner").spawn().unwrap();
            wait_for(|| running.exists() || owner.try_wait().unwrap().is_some());
            assert!(owner.try_wait().unwrap().is_none());
            // 退出原控制进程。独立等待者和它创建的客户端都必须继续存活。
            drop(owner);
        }
        "owner" => {
            let client = platform::Prepared::fixture(&command(&cwd), None)
                .unwrap()
                .spawn()
                .unwrap();
            let born = client.born().unwrap();
            wait_for(|| cwd.join("ready").exists());
            assert!(!client.poll().unwrap());
            fs::write(cwd.join("running.tmp"), format!("{} {born}", client.pid())).unwrap();
            fs::rename(cwd.join("running.tmp"), running).unwrap();
            wait_for(|| cwd.join("replacement").exists());
            assert!(!client.poll().unwrap());
            assert_eq!(client.born(), Some(born));
            assert!(client.working_set().is_some());
            fs::write(cwd.join("release"), []).unwrap();
            wait_for(|| client.poll().unwrap());
            assert!(cwd.join("natural").exists());
            assert!(!client
                .forced_arc()
                .load(std::sync::atomic::Ordering::Acquire));
            drop(client);
            fs::write(cwd.join("confirmed"), []).unwrap();
        }
        "replacement" => {
            let record = fs::read_to_string(running).unwrap();
            let (pid, born) = record.split_once(' ').unwrap();
            let pid = pid.parse::<u32>().unwrap();
            let born = born.parse::<u64>().unwrap();
            assert_eq!(
                fs::read_to_string(cwd.join("ready")).unwrap(),
                pid.to_string()
            );
            assert_eq!(native::working_set_for(pid, born - 1), None);
            assert!(native::working_set_for(pid, born).is_some());
            assert!(!cwd.join("confirmed").exists());
            fs::write(cwd.join("replacement"), []).unwrap();
            wait_for(|| cwd.join("confirmed").exists());
        }
        _ => panic!("invalid test role"),
    }
}

#[test]
fn agy_r6_t13_04_parent_restart_keeps_original_handle() {
    let dir = tempfile::tempdir_in(shadow()).unwrap();
    for role in ["parent", "replacement"] {
        let mut child = control(dir.path(), role).spawn().unwrap();
        wait_for(|| child.try_wait().unwrap().is_some());
        assert!(child.wait().unwrap().success(), "{role}");
    }
    assert!(dir.path().join("natural").exists());
}

#[cfg(feature = "agy-r6-windows-flow")]
#[test]
#[ignore = "只供独立影子流程的原控制进程、等待者和替代控制进程使用"]
fn isolated_winflow_control() {
    multi_agents_manager_lib::r6_windows_flow::run();
}

#[cfg(feature = "agy-r6-windows-flow")]
#[test]
#[ignore = "只供本次独占 ConPTY 启动"]
fn isolated_winflow_client() {
    let dir = env::current_dir().unwrap().canonicalize().unwrap();
    assert_eq!(
        dir,
        shadow().join(format!("winflow-{}", env::var("R6_FLOW_ID").unwrap()))
    );
    // SAFETY: 仅核实新建客户端自己的三路终端和控制台归属。
    unsafe {
        for stream in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            let mut mode = CONSOLE_MODE::default();
            GetConsoleMode(GetStdHandle(stream).unwrap(), &mut mode).unwrap();
        }
        let mut pids = [0u32; 2];
        assert_eq!(GetConsoleProcessList(&mut pids), 1);
        assert_eq!(pids[0], std::process::id());
    }
    let mut started = fs::File::create_new(dir.join("started")).unwrap();
    write!(started, "{}", std::process::id()).unwrap();
    drop(started);
    fs::rename(dir.join("started"), dir.join("ready")).unwrap();
    wait_for(|| dir.join("release").exists());
    fs::write(dir.join("natural"), []).unwrap();
}

#[cfg(feature = "agy-r6-windows-flow")]
#[test]
fn agy_r6_winflow_13_04_14_restart_ledger() {
    use std::os::windows::process::CommandExt;
    for mode in ["before", "launching", "running", "lost"] {
        let id = format!("{:032x}", rand::random::<u128>());
        let dir = tempfile::Builder::new()
            .prefix(&format!("winflow-{id}"))
            .rand_bytes(0)
            .tempdir_in(shadow())
            .unwrap();
        for role in ["original", "replacement"] {
            let mut child = Command::new(env::current_exe().unwrap())
                .current_dir(dir.path())
                .args(["--exact", "--ignored", "isolated_winflow_control"])
                .env("R6_FLOW_ID", &id)
                .env("R6_FLOW_CASE", mode)
                .env("R6_FLOW_ROLE", role)
                .creation_flags(windows::Win32::System::Threading::CREATE_NO_WINDOW.0)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            wait_for(|| child.try_wait().unwrap().is_some());
            assert!(child.wait().unwrap().success(), "{mode} {role}");
        }
        assert_eq!(
            dir.path().join("ready").exists(),
            matches!(mode, "launching" | "running")
        );
    }
}
