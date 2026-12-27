use super::*;

fn report(value: &str) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "@agy:{value}");
    let _ = out.flush();
}
#[cfg(target_os = "macos")]
fn control_live() -> bool {
    let mut fd = libc::pollfd {
        fd: 0,
        events: libc::POLLIN,
        revents: 0,
    };
    // 无后续授权消息。任何字节、错误或断管都使尚未消费的资格失效。
    unsafe { libc::poll(&mut fd, 1, 0) == 0 }
}
#[cfg(windows)]
fn control_live() -> bool {
    use ::windows::Win32::{Foundation::HANDLE, System::Pipes::PeekNamedPipe};
    use std::os::windows::io::AsRawHandle;
    let mut pending = 0;
    unsafe {
        PeekNamedPipe(
            HANDLE(io::stdin().as_raw_handle()),
            None,
            0,
            None,
            Some(&mut pending),
            None,
        )
        .is_ok()
            && pending == 0
    }
}
fn proof_current(r: &Request, cli: &VerifiedCli, root: &ConfigRoot) -> bool {
    #[cfg(windows)]
    if std::env::current_dir()
        .ok()
        .and_then(|p| crate::monitor::hook_listener::cli_root::workspace_id(&p))
        .and_then(|id| id.workspace_fingerprint())
        .as_ref()
        != Some(&r.workspace_object)
    {
        return false;
    }
    let live = |(pid, born)| view::process(pid).is_some_and(|p| p.born == born);
    let lock = root
        .config_dir()
        .and_then(|dir| {
            crate::monitor::jsonl::open_nofollow_under(&dir, &dir.join("daemon/cli-server.lock"))
                .ok()
        })
        .and_then(|f| program_stamp(&f).ok());
    root.is_current()
        && root.fingerprint().as_ref() == Some(&r.config)
        && lock == Some(r.lock)
        && live(r.window)
        && live(r.service)
        && cli.stamp == r.installed
        && std::env::current_dir()
            .ok()
            .and_then(|dir| identities(cli, &dir))
            == Some((r.program, r.workspace))
        && gate_file(false).and_then(|f| program_stamp(&f).ok()) == Some(r.gate)
        && check::pins(r.window, &r.root, root).as_ref() == Some(&r.pins)
        && check::tick_ms().is_some_and(|time| time < r.expires_ms)
        && view::same_image_parent(r.parent, r.parent_birth)
        && control_live()
}
pub(super) fn run(shadow: bool) -> i32 {
    if !cfg!(debug_assertions) {
        return 64;
    }
    match once(shadow) {
        Some(()) => 0,
        None => 65,
    }
}
fn once(shadow: bool) -> Option<()> {
    if !view::has_app_parent() {
        return None;
    }
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    if shadow && std::env::var("R6_CLIENT_CASE").as_deref() == Ok("unread") {
        thread::sleep(Duration::from_secs(12));
        return None;
    }
    let mut raw = String::new();
    let mut input = io::stdin().lock();
    (&mut input).take(262144).read_line(&mut raw).ok()?;
    let raw = raw.strip_suffix('\n')?;
    let r: Request = serde_json::from_str(raw).ok()?;
    if r.body.len() > 32768 || !view::same_image_parent(r.parent, r.parent_birth) || !control_live()
    {
        return None;
    }
    let args = cli_args(&r.root, &r.body)?;
    let root = ConfigRoot::current()?;
    if root.fingerprint()? != r.config || app_data_home() != dirs::home_dir()? {
        return None;
    }
    let program = crate::services::antigravity_quota::installed_path().ok()?;
    let cli = VerifiedCli::pin(program).ok()?;
    let mut cmd = Command::new(&cli.path);
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    let prepare_only = shadow
        && std::env::var("R6_CHILD").as_deref() == Ok("f1_hide_registered")
        && r.lease.action == "drift"
        && r.root == "window-a"
        && r.body == "probe";
    if shadow {
        #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
        {
            let home = app_data_home();
            let whole =
                crate::r6_harness::browser::whole::supervisor(&r.root, &r.body, r.parent, &home);
            if !home.parent()?.file_name()?.to_str()?.starts_with("agy-r6-")
                || std::env::current_dir().ok()? != home
                || std::env::current_exe().ok()? != cli.path
                || cli.path != home.join(".local/bin/agy")
                || (crate::r6_harness::browser::whole::selected() && !whole)
                || (!whole && !prepare_only && args != cli_args("window-a", "r6-probe")?)
            {
                return None;
            }
            if std::env::var("R6_CHILD").as_deref() == Ok("t11_launch_fail")
                || std::env::var("R6_CLIENT_CASE").as_deref() == Ok("decline")
            {
                cmd = Command::new(cli.path.join(".missing"));
            } else {
                cmd.args([
                    "--exact",
                    if whole {
                        "browser::whole::delivery"
                    } else {
                        "shadow_delivery"
                    },
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                    "--",
                ]);
            }
        }
        #[cfg(not(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos")))]
        return None;
    } else if std::env::current_exe().ok()? == cli.path {
        return None;
    }
    if !proof_current(&r, &cli, &root) {
        return None;
    }
    cmd.current_dir(std::env::current_dir().ok()?).args(&args);
    root.apply(&mut cmd);
    let prepared = Prepared::new(cmd).ok()?;
    let gate = gate_file(false)?;
    let db = database()?;
    let me = view::process(std::process::id())?;
    let proof = ledger::digest("client-proof", &[raw]);
    let start = Instant::now();
    drop(input);
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    if shadow
        && matches!(
            std::env::var("R6_CLIENT_CASE").as_deref(),
            Ok("ready-unread" | "ready-query")
        )
    {
        report("ready");
        thread::sleep(Duration::from_secs(7));
        return None;
    }
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("agy-owner-await".into())
        .spawn(move || {
            let mut go = [0];
            if io::stdin().lock().read_exact(&mut go).is_ok() {
                let _ = tx.send(go);
            }
        })
        .ok()?;
    report("ready");
    let received = rx.recv_timeout(Duration::from_secs(8));
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    if prepare_only {
        return Some(());
    }
    if received.ok()? != [1] {
        return None;
    }
    let claim = || -> Option<_> {
        // 先核对同代授权摘要，未经原连接批准不执行任何对端观察。
        let armed:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM agy_client_lease WHERE generation=?1 AND proof=?2 AND supervisor=?3 AND supervisor_birth=?4 AND phase='launching' AND consumed=0)",
            rusqlite::params![r.lease.generation,proof,me.pid,i64::try_from(me.born).ok()?],|row|row.get(0)).ok()?;
        if !armed || !control_live() {
            return None;
        }
        // 连接事实不能跨过一次排队。遇到争用先销毁快照，待门可用后放门重采。
        // 仍使用本次角色就绪时的截止，不重置责任或消费次数。
        let peers = loop {
            if start.elapsed() >= Duration::from_secs(8) || !control_live() {
                return None;
            }
            let snapshot = check::Peers::observe(&r)?;
            #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
            let contend = shadow
                && std::env::var("R6_CLIENT_CASE").is_ok_and(|s| s.starts_with("gate-"))
                && !app_data_home().join("gate.contended").exists();
            #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
            if contend {
                let home = app_data_home();
                std::fs::write(home.join("snapshot.saved"), []).ok()?;
                while !home.join("gate.held").exists() {
                    if start.elapsed() > Duration::from_secs(7) {
                        return None;
                    }
                    thread::sleep(Duration::from_millis(2));
                }
            }
            match gate.try_lock() {
                Ok(()) => break snapshot,
                Err(std::fs::TryLockError::WouldBlock) => {}
                Err(_) => return None,
            }
            drop(snapshot);
            #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
            if contend {
                std::fs::write(app_data_home().join("gate.contended"), []).ok()?;
            }
            loop {
                if start.elapsed() >= Duration::from_secs(8) || !control_live() {
                    return None;
                }
                match gate.try_lock() {
                    Ok(()) => {
                        gate.unlock().ok()?;
                        break;
                    }
                    Err(std::fs::TryLockError::WouldBlock) => {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(_) => return None,
                }
            }
        };
        if start.elapsed() > Duration::from_secs(8)
            || !peers.current()
            || !proof_current(&r, &cli, &root)
        {
            return None;
        }
        if !r
            .lease
            .consume(&db, &proof, me.born, &r.program, r.device_row)
            .ok()?
        {
            return None;
        }
        if !peers.current() || !proof_current(&r, &cli, &root) {
            return None;
        }
        let tick = check::tick_ms()?;
        Some((prepared.spawn().ok()?, tick))
    };
    let client = claim();
    drop(gate);
    let Some((mut client, tick)) = client else {
        #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
        if shadow && std::env::var("R6_CLIENT_CASE").as_deref() == Ok("decline") {
            std::fs::write(app_data_home().join("decline.pending"), []).unwrap();
            let end = Instant::now() + Duration::from_secs(15);
            while !app_data_home().join("continue.birth").exists() && Instant::now() < end {
                thread::sleep(Duration::from_millis(10));
            }
            // T14：故意丢失原监督者未创建的证明，验证重启不推定资源空闲。
            if app_data_home().join("cut.drop-proof").is_file() {
                return None;
            }
        }
        loop {
            if r.lease.decline(&db).is_ok() {
                let _ = r.lease.reconcile_declined(&db);
                report("declined");
                break;
            }
            match ledger::client::current(&db) {
                Ok(Some((current, _, _, _))) if current.generation == r.lease.generation => {}
                Ok(_) => break,
                Err(_) => {}
            }
            thread::sleep(Duration::from_millis(200));
        }
        return None;
    };
    let t0 = client.started_at();
    let elapsed = || {
        t0.elapsed().max(Duration::from_millis(
            check::tick_ms()
                .and_then(|now| now.checked_sub(tick))
                .unwrap_or(u64::MAX),
        ))
    };
    let pid = client.pid();
    #[cfg(windows)]
    let born = client.born();
    #[cfg(target_os = "macos")]
    let born = client.verified_birth(&cli);
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    let fault = if shadow {
        std::env::var("R6_CLIENT_CASE").unwrap_or_default()
    } else {
        String::new()
    };
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    let born = born.filter(|_| fault != "born");
    #[cfg(target_os = "macos")]
    client.bind_birth(born);
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    if shadow && std::env::var("R6_CLIENT_CASE").as_deref() == Ok("launching") {
        let until = Instant::now() + Duration::from_secs(15);
        while !app_data_home().join("continue.birth").exists() && Instant::now() < until {
            thread::sleep(Duration::from_millis(10))
        }
    }
    let mut registered = born.is_some_and(|b| r.lease.running(&db, pid, b).is_ok());
    let mut peak = sample(&client, born);
    report(&format!("running {pid} {} {tick}", born.unwrap_or(0)));
    let mut requested = false;
    let mut next_sample = t0 + Duration::from_millis(50);
    loop {
        #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
        if fault == "lost" && app_data_home().join("lose.wait").exists() {
            std::fs::write(app_data_home().join("owner.lost"), []).unwrap();
            std::process::exit(77);
        }
        match client.poll() {
            Ok(true) => break,
            Ok(false) => {
                let _ = client.pump();
                if !registered {
                    registered = born.is_some_and(|b| r.lease.running(&db, pid, b).is_ok())
                }
                if Instant::now() >= next_sample {
                    peak = peak.max(sample(&client, born));
                    next_sample = Instant::now() + Duration::from_millis(50);
                }
                if !requested
                    && born.is_some()
                    && elapsed() < TOTAL
                    && (elapsed() >= TOTAL - RESERVE
                        || (!control_live() && view::same_image_parent(r.parent, r.parent_birth)))
                {
                    requested = true;
                    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
                    if fault == "late" {
                        let mut log = std::fs::OpenOptions::new()
                            .append(true)
                            .create(true)
                            .open(app_data_home().join("stop.calls"))
                            .unwrap();
                        writeln!(log, "1").unwrap();
                        continue;
                    }
                    let _ = client.stop_once();
                }
            }
            #[cfg(target_os = "macos")]
            Err(e) if e.raw_os_error() == Some(libc::ECHILD) => {
                // 失去原等待权后绝不按 PID 停止。备用观察者只读收尾。
                std::mem::forget(client);
                return None;
            }
            Err(_) => {}
        }
        thread::sleep(Duration::from_millis(if elapsed() < TOTAL {
            10
        } else {
            250
        }));
    }
    let elapsed = u64::try_from(elapsed().as_millis())
        .ok()
        .filter(|t| *t < i64::MAX as u64);
    let forced = client.forced_arc().load(Ordering::Acquire);
    drop(client);
    let verdict = if forced { "terminated" } else { "natural" };
    loop {
        let persist = || -> rusqlite::Result<bool> {
            let tx = Transaction::new_unchecked(&db, TransactionBehavior::Immediate)?;
            let changed = r.lease.complete(&tx, verdict, elapsed, peak, requested)?;
            tx.commit()?;
            Ok(changed)
        };
        if persist().is_ok() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    Some(())
}
fn sample(client: &PlatformClient, born: Option<u64>) -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        crate::services::antigravity_control::metrics::rss((client.pid(), born?))
    }
    #[cfg(windows)]
    {
        born?;
        client.working_set().map(|bytes| bytes / 1024)
    }
}
