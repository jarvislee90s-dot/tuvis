//! 同一测试程序在各自的隔离 home 重新启动，不修改 cargo 或其他测试线程的环境。
use super::super::{receipt, transport};
use super::{status_command, ConfigRoot};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

#[test]
fn agy_r6_t06_03_root_env() {
    cases(&[
        "same",
        "default",
        "same-app",
        "CFFIXED_USER_HOME",
        "USERPROFILE",
        "GEMINI_HOME",
        "ANTIGRAVITY_GEMINI_DIR",
        "ANTIGRAVITY_APP_DATA_DIR",
    ]);
}

#[test]
fn agy_r6_t06_03_fix1_events() {
    cases(&["events"]);
}

#[test]
fn agy_r6_t06_03_fix1_exit() {
    cases(&["exit"]);
}

fn cases(cases: &[&str]) {
    let sandbox = tempfile::Builder::new()
        .prefix("agy-r6-root-")
        .tempdir()
        .unwrap();
    let base = sandbox.path().canonicalize().unwrap();
    let other = base.join("B/.gemini");
    fs::create_dir_all(other.join("antigravity-cli")).unwrap();
    for &case in cases {
        let home = base.join(case).join("A");
        let gemini = home.join(".gemini");
        fs::create_dir_all(gemini.join("antigravity-cli")).unwrap();
        fs::create_dir_all(home.join(".tuvis/events")).unwrap();
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.current_dir(&home)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("R6_ENV_CHILD_HOME", &home)
            .env("HOME", &home)
            .env("CFFIXED_USER_HOME", &home)
            .env("USERPROFILE", &home)
            .env("TUVIS_HOME", &home)
            .env("TMPDIR", &home)
            .env("R6_ENV_CASE", case)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .args([
                "--exact",
                "services::antigravity_control::peer::root_tests::shadow_env",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ]);
        if case != "default" {
            cmd.env("GEMINI_HOME", &gemini)
                .env("ANTIGRAVITY_GEMINI_DIR", &gemini);
        }
        if case == "same-app" {
            cmd.env("ANTIGRAVITY_APP_DATA_DIR", gemini.join("antigravity-cli"));
        }
        if matches!(case, "CFFIXED_USER_HOME" | "USERPROFILE") {
            cmd.env(case, other.parent().unwrap());
        }
        if case.starts_with("ANTIGRAVITY") || case == "GEMINI_HOME" {
            cmd.env(
                case,
                if case == "ANTIGRAVITY_APP_DATA_DIR" {
                    other.join("antigravity-cli")
                } else {
                    other.clone()
                },
            );
        }
        assert!(cmd.status().unwrap().success(), "case {case}");
        assert!(
            home.join("checked").is_file(),
            "case {case} did not execute"
        );
    }
}

fn shadow_home() -> PathBuf {
    let home =
        PathBuf::from(std::env::var_os("R6_ENV_CHILD_HOME").expect("仅供本测试的影子子进程"));
    let base = home.parent().unwrap().parent().unwrap();
    assert!(base
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("agy-r6-root-"));
    assert!(home.is_absolute() && dirs::home_dir().as_ref() == Some(&home));
    assert_eq!(std::env::var_os("TUVIS_HOME").unwrap(), home.as_os_str());
    home
}

#[tokio::test]
#[ignore]
async fn shadow_env() {
    let case = std::env::var("R6_ENV_CASE").unwrap();
    let home = shadow_home();
    assert_eq!(
        crate::monitor::hook_listener::default_events_dir(),
        home.join(".tuvis/events")
    );
    if case == "events" || case == "exit" {
        let root = ConfigRoot::for_observer(&home.join(".tuvis/events")).unwrap();
        if case == "events" {
            check_events(&root, &home);
        } else {
            check_lock(&root, &home).await;
        }
        fs::write(home.join("checked"), []).unwrap();
        return;
    }
    let script = home.join("fake");
    fs::write(
        &script,
        r#"#!/bin/sh
echo started >> "$TUVIS_HOME/calls"
[ "$HOME" = "$TUVIS_HOME" ] || exit 5
if [ "$R6_ENV_CASE" = same-app ]; then
    [ "$ANTIGRAVITY_APP_DATA_DIR" = "$HOME/.gemini/antigravity-cli" ] || exit 6
else
    [ -z "${ANTIGRAVITY_APP_DATA_DIR+x}" ] || exit 6
fi
if [ "$R6_ENV_CASE" = default ]; then
    [ -z "${GEMINI_HOME+x}${ANTIGRAVITY_GEMINI_DIR+x}" ] || exit 7
else
    [ "$GEMINI_HOME" = "$HOME/.gemini" ] && [ "$ANTIGRAVITY_GEMINI_DIR" = "$GEMINI_HOME" ] || exit 8
fi
case "$1" in
--server)
  cd "$HOME/.gemini/antigravity-cli" || exit 9
  echo 'shadow-A' > brain/test-session/.system_generated/logs/transcript.jsonl
  echo ready > "$HOME/delivered"
  exec /bin/sleep 5 ;;
server) echo 'Status: running' ;;
--version) echo 1.6.4 ;;
*) exit 10 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let valid = matches!(case.as_str(), "same" | "default" | "same-app");
    let version = crate::services::antigravity_quota::cli_version(&script).await;
    let status = match ConfigRoot::current().and_then(|root| status_command(&script, &root)) {
        Some(mut cmd) => cmd.output().await.unwrap().status.success(),
        None => false,
    };
    assert_eq!(version.is_ok(), valid, "version");
    assert_eq!(status, valid, "status");
    let root = ConfigRoot::current();
    assert_eq!(root.is_some(), valid);
    assert_eq!(ConfigRoot::for_observer(&home.join(".tuvis/events")), root);
    assert!(ConfigRoot::for_observer(&home.join("other/.tuvis/events")).is_none());
    if let Some(root) = root {
        let dir = root.config_dir().unwrap();
        let fingerprint = root.fingerprint().unwrap();
        if case == "same" {
            check_lock(&root, &home).await;
        }
        fs::create_dir_all(dir.join("brain/test-session/.system_generated/logs")).unwrap();
        let guard = transport::shadow_root_client(&root, &script).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !home.join("delivered").is_file() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        guard.close();
        let target = receipt::Target {
            dir: &dir,
            root: "test-session",
            form: crate::session::ProcessForm::Cli,
            scope: "",
            view: "",
        };
        assert_eq!(receipt::read(&target).unwrap().1, "shadow-A\n");
        fs::rename(&dir, dir.with_file_name("old")).unwrap();
        fs::create_dir(&dir).unwrap();
        assert!(!root.matches_dir(&dir) && !root.is_current());
        assert_ne!(
            ConfigRoot::current().unwrap().fingerprint().unwrap(),
            fingerprint
        );
        assert!(transport::shadow_root_client(&root, &script).is_err());
    }
    assert_eq!(
        fs::read_to_string(home.join("calls"))
            .unwrap_or_default()
            .lines()
            .count(),
        if valid { 3 } else { 0 }
    );
    fs::write(home.join("checked"), []).unwrap();
}

#[test]
#[ignore]
fn shadow_lock_holder() {
    let home = shadow_home();
    let path = home.join(".gemini/antigravity-cli/daemon/cli-server.lock");
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    lock.try_lock().unwrap();
    fs::write(home.join("holding"), []).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(15));
}

/// 同一程序、同名锁，只有实际持有当前目录对象的子进程可以归入公告。
async fn check_lock(root: &ConfigRoot, home: &std::path::Path) {
    let lock_path =
        |home: &std::path::Path| home.join(".gemini/antigravity-cli/daemon/cli-server.lock");
    let service = |dir: &std::path::Path| {
        let path = lock_path(dir);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, []).unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .current_dir(home)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("R6_ENV_CHILD_HOME", dir)
            .env("HOME", dir)
            .env("USERPROFILE", dir)
            .env("TUVIS_HOME", dir)
            .env("TMPDIR", dir)
            .env("CFFIXED_USER_HOME", dir)
            .env("XDG_CONFIG_HOME", dir.join(".config"))
            .env("XDG_CACHE_HOME", dir.join(".cache"))
            .env("XDG_DATA_HOME", dir.join(".local/share"))
            .env("XDG_STATE_HOME", dir.join(".local/state"))
            .env("GEMINI_HOME", dir.join(".gemini"))
            .env("ANTIGRAVITY_GEMINI_DIR", dir.join(".gemini"))
            .args([
                "--exact",
                "services::antigravity_control::peer::root_tests::shadow_lock_holder",
                "--ignored",
                "--test-threads=1",
            ])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !dir.join("holding").is_file() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(dir.join("holding").is_file());
        let pid = child.id();
        let born = crate::monitor::hook_listener::view::process(pid)
            .unwrap()
            .born;
        (child, super::ProcessKey { pid, born })
    };
    let (mut a, key_a) = service(home);
    let (mut b, key_b) = service(&home.with_file_name("other"));
    let first = super::service_lock::observe(root, &key_a).await;
    let other = super::service_lock::observe(root, &key_b).await;
    if std::env::var("R6_ENV_CASE").unwrap() == "exit" {
        let mut binding = super::PeerBinding::fixture();
        binding.config_identity = Some(root.clone());
        binding.config = root.config_dir().unwrap();
        binding.service_lock = first;
        let me = std::env::current_exe().unwrap();
        binding.mapped_path = me.clone();
        binding.exec = super::service_lock::execution_pair(key_b.pid, key_a.pid);
        binding.installed = crate::services::antigravity_quota::VerifiedCli::pin(me)
            .unwrap()
            .stamp;
        binding.mapped = binding.installed;
        let mut peer = super::Peer {
            binding,
            facts: Default::default(),
            root: "test-session".into(),
            cwd: home.to_owned(),
            view: key_b,
            service: key_a,
        };
        assert!(super::verify_write_root(&peer));
        b.kill().unwrap();
        b.wait().unwrap();
        let window_exit = super::lock_current(&peer);
        transport::assert_expired_at_spawn(&peer);
        let pid = std::process::id();
        peer.view = super::ProcessKey {
            pid,
            born: crate::monitor::hook_listener::view::process(pid)
                .unwrap()
                .born,
        };
        peer.binding.exec = super::service_lock::execution_pair(peer.view.pid, peer.service.pid);
        assert!(super::verify_write_root(&peer));
        a.kill().unwrap();
        a.wait().unwrap();
        let service_exit = super::lock_current(&peer);
        transport::assert_expired_at_spawn(&peer);
        assert_eq!((window_exit, service_exit), (false, false));
        return;
    }
    let lock = lock_path(home);
    fs::rename(&lock, lock.with_extension("old")).unwrap();
    fs::write(&lock, []).unwrap();
    let replaced = super::service_lock::observe(root, &key_a).await;
    for child in [&mut a, &mut b] {
        let _ = child.kill();
        let _ = child.wait();
    }
    assert!(first.is_some() && other.is_none() && replaced.is_none());
}

fn check_events(root: &ConfigRoot, home: &std::path::Path) {
    let events = home.join(".tuvis/events");
    let frame = events.join("ag-view-1-2.json");
    fs::write(&frame, b"{}").unwrap();
    for child in [&events, &home.join(".tuvis")] {
        let old = home.join("relocated");
        fs::rename(child, &old).unwrap();
        std::os::unix::fs::symlink(&old, child).unwrap();
        let observer = ConfigRoot::for_observer(&events).is_some();
        let readable = crate::monitor::hook_listener::view::read(&frame).is_some();
        assert_eq!(
            (observer, readable, root.is_current()),
            (false, false, false)
        );
        fs::remove_file(child).unwrap();
        fs::create_dir_all(&events).unwrap();
        assert!(!root.is_current());
        assert_ne!(
            root.fingerprint(),
            ConfigRoot::for_observer(&events).unwrap().fingerprint()
        );
        fs::remove_dir_all(child).unwrap();
        fs::rename(old, child).unwrap();
    }
}

#[cfg(target_os = "macos")]
fn ensure_real_dir(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let mut path = root.to_path_buf();
    for part in rel.split('/').filter(|part| !part.is_empty()) {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err("ledger fixture path is not a real directory".into());
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&path).map_err(|e| e.to_string())?;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(path)
}

#[cfg(target_os = "macos")]
fn ledger_child_home() -> Result<PathBuf, String> {
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("no HOME")?);
    let expected =
        PathBuf::from(std::env::var_os("R6_LEDGER_HOME").ok_or("missing ledger home marker")?);
    if home != expected
        || std::env::var_os("TUVIS_HOME").map(PathBuf::from) != Some(home.clone())
        || !(home.starts_with("/private/tmp/") || home.starts_with("/tmp/"))
        || home.canonicalize().ok().as_ref() != Some(&home)
    {
        return Err("ledger child outside isolated home".into());
    }
    Ok(home)
}

#[cfg(target_os = "macos")]
#[test]
#[ignore]
fn ledger_lock_holder() {
    use std::os::unix::fs::OpenOptionsExt;
    let home = ledger_child_home().unwrap();
    let lock_path = PathBuf::from(std::env::var_os("R6_LEDGER_LOCK").unwrap());
    let holding = PathBuf::from(std::env::var_os("R6_LEDGER_HOLDING").unwrap());
    assert!(lock_path.starts_with(&home));
    assert!(holding.starts_with("/private/tmp/") || holding.starts_with("/tmp/"));
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lock_path)
        .unwrap();
    let meta = lock.metadata().unwrap();
    use std::os::unix::fs::MetadataExt;
    assert!(meta.is_file() && meta.nlink() == 1);
    let mut marker = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(holding)
        .unwrap();
    use std::io::Write;
    marker.write_all(b"ok").unwrap();
    let _lock = lock;
    std::thread::sleep(std::time::Duration::from_secs(30));
}

#[cfg(target_os = "macos")]
#[test]
#[ignore]
fn ledger_view_holder() {
    let _home = ledger_child_home().unwrap();
    std::thread::sleep(std::time::Duration::from_secs(30));
}

/// 真实同根锁持有者与在原工作区内的原窗进程占位。仅测试进程使用，不访问真实服务。
#[cfg(target_os = "macos")]
pub(crate) struct LedgerFixture {
    pub(crate) peer: super::Peer,
    pub(crate) dir: PathBuf,
    children: Vec<Child>,
}

#[cfg(target_os = "macos")]
impl Drop for LedgerFixture {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn ledger_fixture(
    workspace: &Path,
    root_name: &str,
    installed: crate::services::antigravity_quota::ProgramStamp,
) -> Result<LedgerFixture, String> {
    let home = dirs::home_dir().ok_or("no home")?;
    if !(home.starts_with("/private/tmp/") || home.starts_with("/tmp/"))
        || std::env::var_os("TUVIS_HOME").map(PathBuf::from) != Some(home.clone())
        || home.canonicalize().ok().as_ref() != Some(&home)
        || fs::symlink_metadata(&home)
            .map(|m| m.file_type().is_symlink() || !m.is_dir())
            .unwrap_or(true)
    {
        return Err("ledger fixture requires isolated shadow HOME/TUVIS_HOME".into());
    }
    let cli_dir = ensure_real_dir(&home, ".gemini/antigravity-cli")?;
    let daemon = ensure_real_dir(&home, ".gemini/antigravity-cli/daemon")?;
    ensure_real_dir(&home, ".tuvis/events")?;
    let root = ConfigRoot::current().ok_or("no root")?;
    let dir = root.config_dir().ok_or("no config dir")?;
    if dir != cli_dir {
        return Err("config directory drifted".into());
    }
    let _ = daemon;
    let lock_path = dir.join("daemon/cli-server.lock");
    {
        use std::os::unix::fs::OpenOptionsExt;
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&lock_path)
            .map_err(|e| e.to_string())?;
        let meta = lock.metadata().map_err(|e| e.to_string())?;
        use std::os::unix::fs::MetadataExt;
        if !meta.is_file() || meta.nlink() != 1 {
            return Err("ledger lock file is not private regular file".into());
        }
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let holding = workspace.join(format!("ledger-holding-{}", std::process::id()));
    let _ = fs::remove_file(&holding);
    let home_env = home.to_string_lossy().into_owned();
    let lock_env = lock_path.to_string_lossy().into_owned();
    let holding_env = holding.to_string_lossy().into_owned();
    let mut service_child = Command::new(&exe)
        .current_dir(workspace)
        .env("R6_LEDGER_HOME", &home_env)
        .env("R6_LEDGER_LOCK", &lock_env)
        .env("R6_LEDGER_HOLDING", &holding_env)
        .args([
            "--exact",
            "services::antigravity_control::peer::root_tests::ledger_lock_holder",
            "--ignored",
            "--test-threads=1",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let wait_pid = |child: &mut Child| -> Result<super::ProcessKey, String> {
        let pid = child.id();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(p) = crate::monitor::hook_listener::view::process(pid) {
                return Ok(super::ProcessKey { pid, born: p.born });
            }
            if std::time::Instant::now() >= deadline {
                return Err("child did not start".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };
    let service = match wait_pid(&mut service_child) {
        Ok(key) => key,
        Err(e) => {
            let _ = service_child.kill();
            let _ = service_child.wait();
            return Err(e);
        }
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !holding.is_file() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    if !holding.is_file() {
        let _ = service_child.kill();
        let _ = service_child.wait();
        return Err("lock holder did not report".into());
    }
    let mut view_child = match Command::new(&exe)
        .current_dir(workspace)
        .env("R6_LEDGER_HOME", &home_env)
        .args([
            "--exact",
            "services::antigravity_control::peer::root_tests::ledger_view_holder",
            "--ignored",
            "--test-threads=1",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            let _ = service_child.kill();
            let _ = service_child.wait();
            return Err(e.to_string());
        }
    };
    let view = match wait_pid(&mut view_child) {
        Ok(key) => key,
        Err(e) => {
            for child in [&mut view_child, &mut service_child] {
                let _ = child.kill();
                let _ = child.wait();
            }
            return Err(e);
        }
    };
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            for child in [&mut view_child, &mut service_child] {
                let _ = child.kill();
                let _ = child.wait();
            }
            return Err(e.to_string());
        }
    };
    let lock = rt.block_on(super::service_lock::observe(&root, &service));
    let Some(lock) = lock else {
        for child in [&mut view_child, &mut service_child] {
            let _ = child.kill();
            let _ = child.wait();
        }
        return Err("service lock not observed".into());
    };
    let exec = super::service_lock::execution_pair(view.pid, service.pid);
    let mapped_path = exe.clone();
    let mapped = match crate::services::antigravity_quota::VerifiedCli::pin(mapped_path.clone()) {
        Ok(cli) => cli.stamp,
        Err(e) => {
            for child in [&mut view_child, &mut service_child] {
                let _ = child.kill();
                let _ = child.wait();
            }
            return Err(e.to_string());
        }
    };
    let mut binding = super::PeerBinding::fixture();
    binding.config = dir.clone();
    binding.config_identity = Some(root);
    binding.service_lock = Some(lock);
    binding.mapped_path = mapped_path;
    binding.mapped = mapped;
    binding.installed = installed;
    binding.exec = exec;
    let peer = super::Peer {
        view,
        service,
        binding,
        facts: Default::default(),
        root: root_name.into(),
        cwd: workspace.to_path_buf(),
    };
    if !super::verify_write_root(&peer) {
        for child in [&mut view_child, &mut service_child] {
            let _ = child.kill();
            let _ = child.wait();
        }
        return Err("ledger root not verified".into());
    }
    Ok(LedgerFixture {
        peer,
        dir,
        children: vec![view_child, service_child],
    })
}
