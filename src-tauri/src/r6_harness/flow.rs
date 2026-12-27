//! T11 仅在已验证的隔离子进程注入外部错误与观察点。
use super::*;
static WORKERS: AtomicUsize = AtomicUsize::new(0);
static STARTS: AtomicUsize = AtomicUsize::new(0);
static FOLLOWERS: AtomicUsize = AtomicUsize::new(0);
static REVOKED_FOR_WAITER: AtomicBool = AtomicBool::new(false);
static RELEASE_LEADER: AtomicBool = AtomicBool::new(false);
static RELEASE_WAIT_TIMEOUT: AtomicBool = AtomicBool::new(false);
static FINAL_LAUNCH_HELD: AtomicBool = AtomicBool::new(false);
static ARM_VIEW_LOCK: AtomicBool = AtomicBool::new(false);
static VIEW_LOCK_READY: AtomicBool = AtomicBool::new(false);
static DEVAUTH_REVOKED_AFTER_AUTH: AtomicBool = AtomicBool::new(false);
static WORKER_PAUSED: AtomicBool = AtomicBool::new(false);
static RELEASE_WORKER: AtomicBool = AtomicBool::new(false);
static WORKER_RETURNED: AtomicBool = AtomicBool::new(false);
static SWEEP_HELD: AtomicBool = AtomicBool::new(false);
static SWEEP_RELEASED: AtomicBool = AtomicBool::new(false);
static CONFIG_DRIFT_ARMED: AtomicBool = AtomicBool::new(false);
static HANDOFF_DEADLINE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
static SPAWN_BUSY: std::sync::Mutex<Option<rusqlite::Connection>> = std::sync::Mutex::new(None);
static RESPONSE_LOST: std::sync::OnceLock<tokio::sync::Notify> = std::sync::OnceLock::new();
const HANDOFF_BUDGET: Duration = Duration::from_secs(12);

struct ReleaseWorker;
impl Drop for ReleaseWorker {
    fn drop(&mut self) {
        RELEASE_WORKER.store(true, Ordering::SeqCst);
    }
}
struct ReleaseSweep;
impl Drop for ReleaseSweep {
    fn drop(&mut self) {
        SWEEP_RELEASED.store(true, Ordering::SeqCst);
    }
}

/// 仅在 t11_lost 的 HTTP 应答出口设置屏障：dispatch 已接手并产出首包，但客户端尚未收到。
pub(crate) async fn response_lost_gate() {
    if !is("t11_lost") {
        return;
    }
    RESPONSE_LOST
        .get_or_init(tokio::sync::Notify::new)
        .notify_one();
    std::future::pending::<()>().await;
}
pub(crate) async fn wait_response_lost_ready() {
    RESPONSE_LOST
        .get_or_init(tokio::sync::Notify::new)
        .notified()
        .await;
}

/// 返回 true 表示本次 leader 在重叠屏障后应按零写失败退出（用于验证跟随者不晋升）。
pub(crate) fn flight_leader_wait() -> bool {
    if is("t11_double") {
        stage("coalesce.leader");
        let deadline = Instant::now() + Duration::from_secs(3);
        while FOLLOWERS.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            FOLLOWERS.load(Ordering::SeqCst) > 0,
            "follower did not overlap"
        );
        false
    } else if is("t11_follow_fail") {
        let deadline = Instant::now() + Duration::from_secs(3);
        while FOLLOWERS.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            FOLLOWERS.load(Ordering::SeqCst) > 0,
            "follower did not overlap"
        );
        stage("leader.abort.zero_write");
        true
    } else if is("t11_wait_revoke") {
        let deadline = Instant::now() + Duration::from_secs(5);
        while (!REVOKED_FOR_WAITER.load(Ordering::SeqCst)
            || FOLLOWERS.load(Ordering::SeqCst) == 0
            || !RELEASE_LEADER.load(Ordering::SeqCst))
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            REVOKED_FOR_WAITER.load(Ordering::SeqCst)
                && FOLLOWERS.load(Ordering::SeqCst) > 0
                && RELEASE_LEADER.load(Ordering::SeqCst),
            "waiter revocation barrier not reached"
        );
        stage("waiter.revoked");
        false
    } else if is("t11_wait_timeout") {
        let deadline = Instant::now() + Duration::from_secs(12);
        while (!RELEASE_WAIT_TIMEOUT.load(Ordering::SeqCst)
            || FOLLOWERS.load(Ordering::SeqCst) == 0)
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            RELEASE_WAIT_TIMEOUT.load(Ordering::SeqCst) && FOLLOWERS.load(Ordering::SeqCst) > 0,
            "timeout barrier not reached"
        );
        stage("leader.released.after.timeout");
        true
    } else {
        false
    }
}

pub(crate) fn flight_waiter_entered() {
    if is("t11_double") || is("t11_follow_fail") || is("t11_wait_revoke") || is("t11_wait_timeout")
    {
        FOLLOWERS.fetch_add(1, Ordering::SeqCst);
        stage("coalesce.follower");
    }
}

fn hold_external_write() {
    let c = rusqlite::Connection::open(shadow().home.join(".tuvis/tuvis.db")).unwrap();
    c.execute_batch("BEGIN IMMEDIATE").unwrap();
    *SPAWN_BUSY.lock().unwrap_or_else(|e| e.into_inner()) = Some(c);
}

pub(crate) fn read_first_failure() -> bool {
    if is("t11_read") {
        return true;
    }
    if is("t11_retry") || is("t11_settle_resume") {
        hold_external_write();
        return true;
    }
    false
}

pub(crate) fn fail_spawn() -> bool {
    if is("t11_spawn") {
        return true;
    }
    if is("t11_retry_spawn") {
        hold_external_write();
        return true;
    }
    false
}
pub(crate) fn fail_final_launch() -> bool {
    if !is("t11_retry_final") {
        return false;
    }
    FINAL_LAUNCH_HELD.store(true, Ordering::SeqCst);
    stage("final.launch.blocked");
    true
}
pub(crate) fn fail_external_spawn() -> bool {
    is("t11_launch_fail")
}
/// 仅替换命令映像为不存在路径，让 OS 创建调用真实失败；不得改写 trace 或返回伪造结果。
pub(crate) fn break_external_spawn(cmd: &mut std::process::Command) {
    assert!(is("t11_launch_fail"));
    *cmd = std::process::Command::new(shadow().home.join(".r6-missing-client"));
}
/// t11_settle_resume 观察期间拦住后台 2 秒巡检，确保恢复只能由真实 GET 入口触发。
/// 超时未收到 ReleaseSweep 时清除已验证标记并返回 false，绝不能让巡检继续恢复冒充 GET。
pub(crate) fn hold_sweep() -> bool {
    if !is("t11_settle_resume") {
        return true;
    }
    SWEEP_HELD.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(15);
    while !SWEEP_RELEASED.load(Ordering::SeqCst) {
        if Instant::now() >= deadline {
            SWEEP_HELD.store(false, Ordering::SeqCst);
            stage("sweep.barrier.timeout");
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    true
}
pub(crate) fn sweep_held() -> bool {
    SWEEP_HELD.load(Ordering::SeqCst)
}
pub(crate) fn worker_finished() {
    if is("t11_retry_final") || is("t11_reverse") || is("t11_t12") {
        WORKER_RETURNED.store(true, Ordering::SeqCst);
        stage("worker.returned");
    }
}
pub(crate) fn worker_returned() -> bool {
    WORKER_RETURNED.load(Ordering::SeqCst)
}
/// 仅在 t11_stored_fail 的登记事务前注入一条既有动作行，使 reserve 走 Stored 原回执复核分支；
/// 故意不写 HTTP 映射，原请求复核必须失败并留下受控 C2.01 结果。
pub(crate) fn before_stored_conflict(device: &str, host: &str, sid: &str, action: &str) {
    if !is("t11_stored_fail") {
        return;
    }
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    DB.lock()
        .unwrap()
        .execute(
            "INSERT INTO agy_actions(device,host,action,session,scope,view,kind,fingerprint,phase,created_ms)
             VALUES(?1,?2,?3,?4,?5,?6,'send',?7,'reserved',?8)",
            rusqlite::params![
                device,
                host,
                action,
                sid,
                "injected-stored-scope",
                "injected-stored-view",
                ledger::digest("injected", &[action]),
                chrono::Utc::now().timestamp_millis()
            ],
        )
        .unwrap();
}
fn handoff_deadline() -> Instant {
    *HANDOFF_DEADLINE.get_or_init(|| Instant::now() + HANDOFF_BUDGET)
}
pub(crate) fn client_allowed() -> bool {
    is("t11_real")
        || is("t11_t12")
        || is("t11_reverse")
        || is("t11_race")
        || is("t11_confirm")
        || is("t11_double")
        || is("t11_lost")
        || is("t11_retry_final")
        || is("t11_launch_fail")
}
pub(crate) fn release_external_write() {
    drop(SPAWN_BUSY.lock().unwrap_or_else(|e| e.into_inner()).take());
    FINAL_LAUNCH_HELD.store(false, Ordering::SeqCst);
}

/// 仅在 view 从首次 takeover_ok 进入第二段配置派生之前注入：此时显式键仍在，
/// 首次 `takeover_enabled_now` 已通过；删除键并让另一线程持 setup 锁后尝试启动门，
/// 若视图先取了启动门（旧错误顺序）则与持 setup 锁线程 ABBA；正确顺序不持门等待。
pub(crate) fn view_before_takeover_fallback() {
    if !is("t11_lock") || !ARM_VIEW_LOCK.load(Ordering::SeqCst) {
        return;
    }
    DB.lock()
        .unwrap()
        .execute(
            "DELETE FROM settings WHERE key=?1",
            [crate::services::antigravity_cli_setup::TAKEOVER_ENABLED_KEY],
        )
        .unwrap();
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _setup = crate::services::antigravity_cli_setup::lock_setup_op();
        let _ = locked_tx.send(());
        let gate = transport::lock_launch_gate();
        drop(gate);
    });
    locked_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("setup lock holder");
    VIEW_LOCK_READY.store(true, Ordering::SeqCst);
    stage("view.lock_holder.ready");
}

/// 在 POST 首次授权通过后切换注册路径：撤权并推进票据代际，或为配置漂移窗口布防。
pub(crate) fn after_post_authorization() {
    if is("t11_config_drift") {
        CONFIG_DRIFT_ARMED.store(true, Ordering::SeqCst);
        stage("config.drift.armed");
        return;
    }
    if !is("t11_devauth") {
        return;
    }
    crate::commands::antigravity::clear_dev_test_authorization().unwrap();
    crate::remote::antigravity_control::runtime::advance_dev_grant();
    DEVAUTH_REVOKED_AFTER_AUTH.store(true, Ordering::SeqCst);
    stage("devauth.revoked.after.auth");
}
/// 在 verify_host 调用 host_source 前布防：后台线程先占住数据库锁，使 host_source 阻塞期间
/// 实际配置文件被外部改名；verify_host 返回后的配置复核必须看到已漂移并零写。
pub(crate) fn before_verify_host_drift() {
    if !is("t11_config_drift") || !CONFIG_DRIFT_ARMED.swap(false, Ordering::SeqCst) {
        return;
    }
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let home = shadow().home.clone();
    std::thread::spawn(move || {
        let _guard = DB.lock().unwrap_or_else(|e| e.into_inner());
        let _ = locked_tx.send(());
        std::thread::sleep(Duration::from_millis(60));
        let path = crate::monitor::antigravity::statusline::statusline_config_path(&home);
        let drift = path.with_extension("drift");
        std::fs::rename(&path, &drift).expect("external config drift during verify_host");
        stage("config.drifted.during.verify_host");
        std::thread::sleep(Duration::from_millis(60));
    });
    locked_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("hold database lock across verify_host window");
}
/// 在拒绝路径最后一次 still_current() 成功后、写事务前占住数据库写锁，并用 busy_handler
/// 屏障确认被测连接确实已尝试立即写事务且被阻塞；随后改名实际配置并释放写锁。
/// 写事务内的轻量身份复核必须据此零写拒绝。
pub(crate) fn after_still_current() {
    if !is("t11_config_drift_write") {
        return;
    }
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (busy_tx, busy_rx) = std::sync::mpsc::channel();
    let db_path = shadow().home.join(".tuvis/tuvis.db");
    let path = crate::monitor::antigravity::statusline::statusline_config_path(&shadow().home);
    let drift = path.with_extension("drift");
    std::thread::spawn(move || {
        let c = rusqlite::Connection::open(&db_path).unwrap();
        c.execute_batch("BEGIN IMMEDIATE").unwrap();
        let _ = locked_tx.send(());
        busy_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("request must attempt immediate write transaction before drift");
        std::fs::rename(&path, &drift).expect("external config drift after still_current");
        stage("config.drifted.after.still_current");
        let _ = c.execute_batch("ROLLBACK");
    });
    locked_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("hold database write lock across config drift window");
    {
        let mut conn = DB.lock().unwrap_or_else(|e| e.into_inner());
        let mut signalled = false;
        conn.busy_handler(Some(move |_| {
            if !signalled {
                signalled = true;
                let _ = busy_tx.send(());
            }
            std::thread::sleep(Duration::from_millis(80));
            true
        }))
        .unwrap();
    }
}
pub(crate) fn is(case: &str) -> bool {
    SHADOW.get().is_some_and(|s| s.case == ShadowCase::Flow)
        && env::var("R6_CHILD").as_deref() == Ok(case)
}
pub(crate) fn adapt(cmd: &mut std::process::Command, cwd: &Path, args: &[String]) {
    if browser::whole::selected() {
        assert!(is_host_image(Path::new(cmd.get_program())) && cwd == shadow().home);
        assert!(["r6-a-1", "r6-a-2"]
            .iter()
            .any(|text| browser::whole::allowed("window-a", text)
                && args == transport::cli_args("window-a", text).unwrap()));
        stage("b14.supervisor.activated");
        return;
    }
    assert!(
        client_allowed() && is_host_image(Path::new(cmd.get_program())) && cwd == shadow().home
    );
    assert!(args == transport::cli_args("window-a", "r6-probe").unwrap());
    assert!(
        STARTS.fetch_add(1, Ordering::SeqCst) <= usize::from(is("t11_t12") || is("t11_reverse"))
    );
    cmd.args([
        "--exact",
        "shadow_delivery",
        "--ignored",
        "--nocapture",
        "--test-threads=1",
        "--",
    ]);
    stage("client.boundary");
}
pub(crate) fn missed() {
    if active() {
        stage("registration.missed");
    }
}
pub(crate) fn worker(sid: &str) {
    if !SHADOW.get().is_some_and(|s| s.case == ShadowCase::Flow) {
        return;
    }
    WORKERS.fetch_add(1, Ordering::SeqCst);
    stage("worker.owned");
    if is("t11_generation_handoff") {
        WORKER_PAUSED.store(true, Ordering::SeqCst);
        stage("handoff.worker.paused");
        let deadline = handoff_deadline();
        while !RELEASE_WORKER.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        if !RELEASE_WORKER.load(Ordering::SeqCst) {
            stage("handoff.worker.timeout");
            return;
        }
        stage("handoff.worker.released");
    }
    if is("t11_revoke") {
        commands::clear_dev_test_authorization().unwrap();
    }
    if is("t11_root") {
        publish_frame("window-z", "idle");
    }
    if is("t11_turn") {
        publish_frame("window-a", "working");
    }
    if is("t11_hidden") {
        crate::database::dao::board_hidden::hide_conn(&DB.lock().unwrap(), sid);
    }
    if is("t11_changed") {
        FAULT.store(23, Ordering::SeqCst);
    }
}
async fn decode(r: axum::response::Response) -> Value {
    assert_eq!(r.status(), 200);
    serde_json::from_slice(&axum::body::to_bytes(r.into_body(), 65536).await.unwrap()).unwrap()
}
fn count(table: &str) -> i64 {
    let c = DB.lock().unwrap();
    if !c.table_exists(None, table).unwrap() {
        return 0;
    }
    c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}
fn phase() -> String {
    DB.lock()
        .unwrap()
        .query_row(
            "SELECT phase FROM agy_actions WHERE action='a11'",
            [],
            |r| r.get(0),
        )
        .unwrap()
}
fn debug_state() -> String {
    let db = DB.lock().unwrap();
    let phase: String = db
        .query_row(
            "SELECT phase FROM agy_actions WHERE action='a11'",
            [],
            |r| r.get(0),
        )
        .unwrap_or_else(|_| "missing".into());
    let reason: String = db
        .query_row(
            "SELECT coalesce(reason,'') FROM agy_actions WHERE action='a11'",
            [],
            |r| r.get(0),
        )
        .unwrap_or_default();
    let actions: i64 = db
        .query_row("SELECT count(*) FROM agy_actions", [], |r| r.get(0))
        .unwrap_or(-1);
    let mappings: i64 = db
        .query_row("SELECT count(*) FROM agy_http_actions", [], |r| r.get(0))
        .unwrap_or(-1);
    let holds: i64 = db
        .query_row("SELECT count(*) FROM agy_send_holds", [], |r| r.get(0))
        .unwrap_or(-1);
    format!("phase={phase} reason={reason} actions={actions} mappings={mappings} holds={holds}")
}
fn verify_trace_ok() {
    let all = super::trace_events();
    let first = all
        .iter()
        .find(|e| e["node"] == "C2.01" && e["event"] == "begin")
        .expect("C2.01 begin");
    let trace_id = first["traceId"].clone();
    let action_ref = first["actionRef"].clone();
    assert!(trace_id.is_string() && action_ref.is_string());
    let auth_events: Vec<Value> = all
        .iter()
        .filter(|e| e["node"] == "C1.04" && e["traceId"] == trace_id)
        .cloned()
        .collect();
    assert!(
        auth_events.iter().any(|e| e["event"] == "begin"),
        "missing begin C1.04"
    );
    let auth_end = auth_events
        .iter()
        .find(|e| e["event"] == "end")
        .expect("missing end C1.04");
    assert_eq!(auth_end["outcome"], "ok", "C1.04 not ok");
    for e in &auth_events {
        assert_eq!(e["actionRef"], action_ref, "C1.04 action mismatch");
    }
    for node in ["C2.01", "C2.02", "C2.04", "C2.05"] {
        let events: Vec<Value> = all.iter().filter(|e| e["node"] == node).cloned().collect();
        assert!(
            events.iter().any(|e| e["event"] == "begin"),
            "missing begin {node}"
        );
        let end = events
            .iter()
            .find(|e| e["event"] == "end")
            .unwrap_or_else(|| panic!("missing end {node}"));
        assert_eq!(end["outcome"], "ok", "{node} not ok");
        for e in events {
            assert_eq!(e["traceId"], trace_id, "{node} trace mismatch");
            assert_eq!(e["actionRef"], action_ref, "{node} action mismatch");
        }
    }
    let handoff = all
        .iter()
        .find(|e| e["node"] == "C2.02" && e["event"] == "begin")
        .unwrap();
    let worker = all
        .iter()
        .find(|e| e["node"] == "C2.04" && e["event"] == "begin")
        .unwrap();
    assert_eq!(worker["side"], "worker");
    assert_eq!(worker["parentSpanId"], handoff["spanId"]);
    let launch = all
        .iter()
        .find(|e| e["node"] == "C2.05" && e["event"] == "begin")
        .unwrap();
    assert_eq!(launch["side"], "worker");
    assert_eq!(launch["parentSpanId"], worker["spanId"]);
}
fn verify_trace_fail() {
    let all = super::trace_events();
    let first = all
        .iter()
        .find(|e| e["node"] == "C2.01" && e["event"] == "begin")
        .expect("C2.01 begin");
    let trace_id = first["traceId"].clone();
    let action_ref = first["actionRef"].clone();
    assert!(action_ref.is_string());
    let auth_end = all
        .iter()
        .find(|e| e["node"] == "C1.04" && e["event"] == "end")
        .expect("C1.04 end");
    assert_eq!(auth_end["outcome"], "ok");
    let reg_end = all
        .iter()
        .find(|e| e["node"] == "C2.01" && e["event"] == "end")
        .expect("C2.01 end");
    assert_eq!(reg_end["outcome"], "ok");
    let handoff_end = all
        .iter()
        .find(|e| e["node"] == "C2.02" && e["event"] == "end")
        .expect("C2.02 end");
    assert_eq!(handoff_end["outcome"], "blocked");
    assert_eq!(handoff_end["reason"], "spawn_uncertain");
    assert_eq!(handoff_end["traceId"], trace_id);
    assert_eq!(handoff_end["actionRef"], action_ref);
    assert!(
        !all.iter()
            .any(|e| e["node"] == "C2.04" && e["event"] == "begin"),
        "failed handoff started worker"
    );
    assert!(
        !all.iter()
            .any(|e| e["node"] == "C2.05" && e["event"] == "begin"),
        "failed handoff reached external launch"
    );
}
static SUPERVISOR_PREPARES: AtomicUsize = AtomicUsize::new(0);
pub(crate) fn observe_prepare() {
    if is("t11_generation_handoff") || is("t11_revoke") {
        SUPERVISOR_PREPARES.fetch_add(1, Ordering::SeqCst);
    }
}

async fn verify_preparation_rejected() {
    // 结算写库先于 span 关闭，不能用已落账代替诊断出口的到达。
    wait_for(|| {
        super::trace_events()
            .iter()
            .any(|e| e["node"] == "C2.04" && e["event"] == "end")
    })
    .await;
    verify_trace_final_blocked();
    assert_eq!(SUPERVISOR_PREPARES.load(Ordering::SeqCst), 0);
    let events = super::trace_events();
    let end = events
        .iter()
        .find(|e| e["node"] == "C2.04" && e["event"] == "end")
        .unwrap();
    if is("t11_generation_handoff") {
        assert_eq!(end["reason"], "ticket_stale");
    } else {
        // dev_grant_missing 不在公开短码白名单，精确原因由父测试重开账本核验。
        assert!(end["reason"].is_null());
    }
    stage("cut.C2.04.blocked.no-supervisor");
}

fn verify_trace_final_blocked() {
    let all = super::trace_events();
    let reg = all
        .iter()
        .find(|e| e["node"] == "C2.01" && e["event"] == "end")
        .expect("C2.01 end");
    assert_eq!(reg["outcome"], "ok");
    let final_begin = all
        .iter()
        .find(|e| e["node"] == "C2.04" && e["event"] == "begin")
        .expect("C2.04 begin");
    let final_end = all
        .iter()
        .find(|e| e["node"] == "C2.04" && e["event"] == "end")
        .expect("C2.04 end");
    assert_eq!(final_begin["side"], "worker");
    assert_eq!(final_end["outcome"], "blocked");
    assert_eq!(final_end["traceId"], reg["traceId"]);
    assert_eq!(final_end["actionRef"], reg["actionRef"]);
    let handoff = all
        .iter()
        .find(|e| e["node"] == "C2.02" && e["event"] == "begin")
        .expect("C2.02 begin");
    assert_eq!(final_begin["parentSpanId"], handoff["spanId"]);
    assert!(
        !all.iter()
            .any(|e| e["node"] == "C2.05" && e["event"] == "begin"),
        "blocked final check reached external launch"
    );
}
fn verify_trace_first_packet_skip() {
    let all = super::trace_events();
    let reg = all
        .iter()
        .find(|e| e["node"] == "C2.01" && e["event"] == "end")
        .expect("C2.01 end");
    assert_eq!(reg["outcome"], "ok");
    let auth = all
        .iter()
        .find(|e| e["node"] == "C1.04" && e["event"] == "end")
        .expect("C1.04 end");
    assert_eq!(auth["outcome"], "ok");
    assert_eq!(auth["traceId"], reg["traceId"]);
    assert_eq!(auth["actionRef"], reg["actionRef"]);
    let skip = all
        .iter()
        .find(|e| e["node"] == "C2.02" && e["event"] == "skip")
        .expect("C2.02 skip before handoff");
    assert_eq!(skip["reason"], "ledger_unavailable");
    assert!(!all
        .iter()
        .any(|e| e["node"] == "C2.02" && e["event"] == "begin"));
    assert!(!all
        .iter()
        .any(|e| e["node"] == "C2.04" && e["event"] == "begin"));
    assert!(!all
        .iter()
        .any(|e| e["node"] == "C2.05" && e["event"] == "begin"));
}
fn verify_trace_registration_blocked() {
    let all = super::trace_events();
    let auth = all
        .iter()
        .find(|e| e["node"] == "C1.04" && e["event"] == "end")
        .expect("C1.04 end");
    assert_eq!(auth["outcome"], "ok");
    let reg = all
        .iter()
        .find(|e| e["node"] == "C2.01" && e["event"] == "end")
        .expect("C2.01 end");
    assert_ne!(reg["outcome"], "ok");
    assert_ne!(reg["outcome"], "cancelled");
    assert_eq!(auth["traceId"], reg["traceId"]);
    assert_eq!(auth["actionRef"], reg["actionRef"]);
    assert!(!all
        .iter()
        .any(|e| e["node"] == "C2.02" && e["event"] == "begin"));
}
fn verify_trace_registration_reason(expected: &str) {
    let all = super::trace_events();
    let reg = all
        .iter()
        .find(|e| e["node"] == "C2.01" && e["event"] == "end")
        .expect("C2.01 end");
    assert_eq!(reg["outcome"], "blocked");
    assert_eq!(reg["reason"], expected);
    assert_ne!(reg["outcome"], "cancelled");
    assert!(!all
        .iter()
        .any(|e| e["node"] == "C2.02" && e["event"] == "begin"));
}
fn verify_trace_registration_reason_from(start: usize, expected: &str) {
    let all = super::trace_events();
    let slice = all.get(start..).unwrap_or(&[]);
    let reg = slice
        .iter()
        .find(|e| e["node"] == "C2.01" && e["event"] == "end")
        .expect("C2.01 end after baseline");
    assert_eq!(reg["outcome"], "blocked");
    assert_eq!(reg["reason"], expected);
    assert_ne!(reg["outcome"], "cancelled");
}
fn verify_trace_launch_fail() {
    let all = super::trace_events();
    let reg = all
        .iter()
        .find(|e| e["node"] == "C2.01" && e["event"] == "end")
        .expect("C2.01 end");
    assert_eq!(reg["outcome"], "ok");
    let final_begin = all
        .iter()
        .find(|e| e["node"] == "C2.04" && e["event"] == "begin")
        .expect("C2.04 begin");
    let final_end = all
        .iter()
        .find(|e| e["node"] == "C2.04" && e["event"] == "end")
        .expect("C2.04 end");
    assert_eq!(final_end["outcome"], "ok", "final check should pass");
    let handoff = all
        .iter()
        .find(|e| e["node"] == "C2.02" && e["event"] == "begin")
        .expect("C2.02 begin");
    assert_eq!(final_begin["parentSpanId"], handoff["spanId"]);
    let launch_begin = all
        .iter()
        .find(|e| e["node"] == "C2.05" && e["event"] == "begin")
        .expect("C2.05 begin");
    let launch_end = all
        .iter()
        .find(|e| e["node"] == "C2.05" && e["event"] == "end")
        .expect("C2.05 end");
    assert_eq!(launch_end["outcome"], "blocked");
    assert_eq!(launch_end["reason"], "worker_failed");
    assert_eq!(launch_begin["parentSpanId"], final_begin["spanId"]);
    assert_eq!(launch_end["traceId"], reg["traceId"]);
    assert_eq!(launch_end["actionRef"], reg["actionRef"]);
}
async fn connect_replacement(home: &std::path::Path, deadline: Instant) -> std::net::TcpStream {
    stage("service.replace");
    let rejoin = home.join("rejoin");
    while !rejoin.is_file() {
        assert!(Instant::now() < deadline, "replacement service not ready");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let raw = fs::read_to_string(&rejoin).unwrap();
    let mut parts = raw.split_whitespace();
    let pid: u32 = parts.next().expect("replacement pid").parse().unwrap();
    let addr: std::net::SocketAddr = parts.next().expect("replacement addr").parse().unwrap();
    assert!(addr.ip().is_loopback() && pid != shadow().service);
    let remaining = deadline.saturating_duration_since(Instant::now());
    assert!(
        !remaining.is_zero(),
        "replacement service connect budget exhausted"
    );
    let socket = std::net::TcpStream::connect_timeout(&addr, remaining.min(Duration::from_secs(2)))
        .expect("connect replacement service");
    super::set_replacement(pid, addr);
    socket
}
async fn wait_for(f: impl Fn() -> bool) {
    let dl = Instant::now() + Duration::from_secs(7);
    while !f() {
        assert!(Instant::now() < dl, "timed out at {}", debug_state());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
pub(super) async fn exercise(
    app: &Router,
    listener: &Listener,
    cookie: &str,
    host: &str,
    sid: &str,
    token: &str,
    view_path: &str,
) {
    let home = &shadow().home;
    if matches!(
        super::client::mode().as_str(),
        "repair" | "hold" | "different"
    ) {
        assert!(super::client::PAIR.set(app.clone()).is_ok());
    }
    if is("t11_real")
        || is("t11_t12")
        || is("t11_reverse")
        || is("t11_race")
        || is("t11_confirm")
        || is("t11_spawn")
        || is("t11_turn")
        || is("t11_generation_handoff")
        || is("t11_revoke")
        || is("t11_read")
        || is("t11_before")
        || is("t11_reject")
        || is("t11_devauth")
        || is("t11_config_drift")
        || is("t11_config_drift_write")
        || is("t11_stored_fail")
        || is("t11_launch_fail")
    {
        super::trace_capture_start();
    }
    let post = "antigravity/actions";
    let data = json!({"expectedHostId":host,"sessionId":sid,"binding":token,"actionId":"a11","kind":"send","text":"r6-probe","objectIds":[]});
    let send = |body| request(app, post, cookie, Some(body));
    let start_send = |body: Value| {
        let app = app.clone();
        let cookie = cookie.to_owned();
        tokio::spawn(async move { request(&app, post, &cookie, Some(body)).await })
    };
    let receipt =
        format!("antigravity/receipt?expected_host_id={host}&session_id={sid}&action_id=a11");
    if is("t11_match") || is("t11_compete") || is("t11_legacy") {
        check_prior(app, listener, cookie, host, sid, token, view_path).await;
        return;
    }
    let confirm_body =
        json!({"expectedHostId":host,"sessionId":sid,"actionId":"a11","kind":"observed"});
    if is("t11_confirm") {
        assert_eq!(request(app, &receipt, cookie, None).await.status(), 404);
        assert_eq!(
            request(
                app,
                "antigravity/confirm",
                cookie,
                Some(confirm_body.clone())
            )
            .await
            .status(),
            409
        );
        assert_eq!(count("agy_actions"), 0);
    }
    let mut data = data;
    if super::client::mode() == "unread" {
        data["text"] = json!("z".repeat(32768));
    }
    let mut alternate = None;
    if is("t11_reverse") || is("t11_t12") {
        let other = second_device(app, sid).await;
        assert!(other != cookie, "second device did not pair independently");
        let view = get(app, view_path, &other).await;
        assert_eq!(view["sendState"], "ready");
        alternate = Some((other, view["binding"].clone()));
        data["binding"] = get(app, view_path, cookie).await["binding"].clone();
        if is("t11_reverse") {
            fs::write(home.join("hold.exit"), []).unwrap();
        }
    }
    if is("t11_devauth") {
        let response = send(data.clone()).await;
        assert_eq!(response.status(), 403);
        assert!(DEVAUTH_REVOKED_AFTER_AUTH.load(Ordering::SeqCst));
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&body).contains("antigravity_read_only"));
        assert_eq!(
            (
                count("agy_actions"),
                count("agy_http_actions"),
                count("agy_send_holds"),
                WORKERS.load(Ordering::SeqCst),
                STARTS.load(Ordering::SeqCst)
            ),
            (0, 0, 0, 0, 0)
        );
        verify_trace_registration_reason("request_rejected");
        stage("devauth.zero_write");
        return;
    }
    if is("t11_config_drift") || is("t11_config_drift_write") {
        DB.lock()
            .unwrap()
            .execute(
                "DELETE FROM settings WHERE key=?1",
                [crate::services::antigravity_cli_setup::TAKEOVER_ENABLED_KEY],
            )
            .unwrap();
        let epoch = crate::services::antigravity_control::config::control_epoch();
        let config_path =
            crate::monitor::antigravity::statusline::statusline_config_path(&shadow().home);
        listener.0.expire_for_test(token);
        let response = send(data.clone()).await;
        assert_eq!(response.status(), 403);
        assert_eq!(
            crate::services::antigravity_control::config::control_epoch(),
            epoch,
            "external config drift must not bump the in-process epoch"
        );
        assert!(
            !config_path.exists(),
            "config drift must occur after still_current before write"
        );
        assert_eq!(
            (
                count("agy_actions"),
                count("agy_http_actions"),
                count("agy_send_holds"),
                WORKERS.load(Ordering::SeqCst),
                STARTS.load(Ordering::SeqCst)
            ),
            (0, 0, 0, 0, 0)
        );
        if is("t11_config_drift_write") {
            let mut conn = DB.lock().unwrap_or_else(|e| e.into_inner());
            conn.busy_handler(None::<fn(i32) -> bool>).unwrap();
            conn.busy_timeout(Duration::from_secs(5)).unwrap();
        }
        verify_trace_registration_reason("request_rejected");
        stage("config.drift.zero_write");
        return;
    }
    if is("t11_stored_fail") {
        let response = send(data.clone()).await;
        assert_eq!(response.status(), 403);
        assert_eq!(count("agy_actions"), 1);
        assert_eq!(count("agy_http_actions"), 0);
        assert_eq!(count("agy_send_holds"), 0);
        assert_eq!(WORKERS.load(Ordering::SeqCst), 0);
        assert_eq!(STARTS.load(Ordering::SeqCst), 0);
        verify_trace_registration_reason("device_unauthorized");
        stage("stored.verification.failed");
        return;
    }
    if is("t11_generation") {
        // 真实替换影子服务进程：旧服务退出释放同根锁，新进程取得锁并被原窗新连接核实为
        // 有效新一代服务；先证明新代独立可读，再证明旧票零启动拒绝。
        let deadline = handoff_deadline();
        let _socket = connect_replacement(home, deadline).await;
        // 新一代服务的进程出生晚于旧窗口原状态行；在真实服务换代时原窗会先得到
        // 新状态行。此处重发当前 window-a 帧，使订单序与新一代服务对齐后再读视图。
        let mut fresh_view = serde_json::json!(null);
        loop {
            tokio::time::sleep(Duration::from_millis(2)).await;
            publish_frame("window-a", "idle");
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                remaining > Duration::ZERO,
                "generation view budget exhausted"
            );
            fresh_view = tokio::time::timeout(
                remaining.min(Duration::from_millis(500)),
                get(app, view_path, cookie),
            )
            .await
            .unwrap_or_else(|_| {
                assert!(
                    Instant::now() < deadline,
                    "generation view GET exceeded shared deadline"
                );
                serde_json::json!(null)
            });
            if fresh_view["sendState"] == "ready" || Instant::now() >= deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30).min(remaining)).await;
        }
        assert_eq!(
            fresh_view["sendState"], "ready",
            "replacement service not independently readable: {:?}",
            fresh_view["reason"]
        );
        assert!(fresh_view["binding"].is_string());
        stage("generation.fresh.ready");
        let response = send(data.clone()).await;
        assert_eq!(response.status(), 409);
        assert_eq!(get(app, &receipt, cookie).await["state"], "notSent");
        assert_eq!(count("agy_actions"), 1);
        assert_eq!(count("agy_http_actions"), 1);
        assert_eq!(count("agy_send_holds"), 0);
        assert_eq!(WORKERS.load(Ordering::SeqCst), 0);
        assert_eq!(STARTS.load(Ordering::SeqCst), 0);
        stage("generation.old.ticket.rejected");
        stage("no.effect");
        return;
    }
    if is("t11_generation_handoff") {
        // 已登记并交接给后台 worker 后、最终检查前真实换代；旧动作必须 notSent 且零启动。
        let _ = HANDOFF_DEADLINE.set(Instant::now() + HANDOFF_BUDGET);
        let response = send(data.clone()).await;
        assert_eq!(response.status(), 200);
        assert_eq!(decode(response).await["state"], "checking");
        wait_for(|| WORKER_PAUSED.load(Ordering::SeqCst)).await;
        let _release = ReleaseWorker;
        let deadline = handoff_deadline();
        let _socket = connect_replacement(home, deadline).await;
        let mut view = serde_json::json!(null);
        loop {
            tokio::time::sleep(Duration::from_millis(2)).await;
            publish_frame("window-a", "idle");
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(remaining > Duration::ZERO, "handoff view budget exhausted");
            view = tokio::time::timeout(
                remaining.min(Duration::from_millis(500)),
                get(app, view_path, cookie),
            )
            .await
            .unwrap_or_else(|_| {
                assert!(
                    Instant::now() < deadline,
                    "handoff view GET exceeded shared deadline"
                );
                serde_json::json!(null)
            });
            if view["sendState"] == "action_pending" || Instant::now() >= deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30).min(remaining)).await;
        }
        assert_eq!(
            view["sendState"], "action_pending",
            "new generation with existing action hold not resolved: {:?}",
            view["reason"]
        );
        RELEASE_WORKER.store(true, Ordering::SeqCst);
        wait_for(|| phase() == "notSent").await;
        assert_eq!(count("agy_send_holds"), 0);
        assert_eq!(count("agy_actions"), 1);
        assert_eq!(count("agy_http_actions"), 1);
        assert_eq!(WORKERS.load(Ordering::SeqCst), 1);
        assert_eq!(STARTS.load(Ordering::SeqCst), 0);
        assert_eq!(get(app, &receipt, cookie).await["state"], "notSent");
        verify_preparation_rejected().await;
        stage("generation.handoff.notSent");
        return;
    }
    if is("t11_launch_fail") {
        let response = send(data.clone()).await;
        assert_eq!(response.status(), 200);
        assert_eq!(decode(response).await["state"], "checking");
        wait_for(|| phase() == "notSent").await;
        assert_eq!(count("agy_send_holds"), 0);
        assert_eq!(count("agy_actions"), 1);
        assert_eq!(count("agy_http_actions"), 1);
        assert_eq!(WORKERS.load(Ordering::SeqCst), 1);
        assert_eq!(STARTS.load(Ordering::SeqCst), 0);
        assert_eq!(get(app, &receipt, cookie).await["state"], "notSent");
        verify_trace_launch_fail();
        stage("trace.launch.failed");
        stage("launch.fail.notSent");
        return;
    }
    if is("t11_lock") {
        ARM_VIEW_LOCK.store(true, Ordering::SeqCst);
        let status = tokio::time::timeout(Duration::from_secs(3), async {
            request(app, view_path, cookie, None)
                .await
                .status()
                .as_u16()
        })
        .await
        .expect("view and restore-config lock order deadlocked");
        assert!(VIEW_LOCK_READY.load(Ordering::SeqCst));
        assert!(
            matches!(status, 200 | 403),
            "unexpected view status {status}"
        );
        assert_eq!((count("agy_actions"), count("agy_send_holds")), (0, 0));
        stage("view.lock_order.ok");
        return;
    }
    if is("t11_reject") {
        let mut bad = data.clone();
        bad["binding"] = json!("s-bad");
        assert_eq!(send(bad).await.status(), 409);
        assert_eq!(
            request(app, post, "", Some(data.clone())).await.status(),
            403
        );
        assert_eq!(request(app, &receipt, cookie, None).await.status(), 404);
        let confirm =
            json!({"expectedHostId":host,"sessionId":sid,"actionId":"a11","kind":"notObserved"});
        assert_eq!(
            request(app, "antigravity/confirm", cookie, Some(confirm))
                .await
                .status(),
            409
        );
        assert_eq!((count("agy_actions"), count("agy_http_actions")), (0, 0));
        listener.0.expire_for_test(token);
        let baseline = super::trace_events().len();
        assert_eq!(send(data.clone()).await.status(), 409);
        verify_trace_registration_reason_from(baseline, "ticket_stale");
        assert_eq!(get(app, &receipt, cookie).await["state"], "notSent");
        assert_eq!(decode(send(data).await).await["state"], "notSent");
        assert_eq!(
            (
                count("agy_actions"),
                count("agy_http_actions"),
                count("agy_lanes")
            ),
            (1, 1, 0)
        );
        assert_eq!(count("agy_send_holds"), 0);
        stage("rejected.checked");
        return;
    }
    if is("t11_limits") {
        for text in ["".to_owned(), " ".into(), "x".repeat(32769)] {
            let mut bad = data.clone();
            bad["text"] = json!(text);
            assert_eq!(send(bad).await.status(), 400);
        }
        let mut large = data.clone();
        large["text"] = json!("\n".repeat(32768));
        assert_eq!(send(large).await.status(), 413);
        assert_eq!(count("agy_actions"), 0);
        stage("limits.checked");
        return;
    }
    if is("t11_wait_timeout") {
        let mut first = start_send(data.clone());
        let mut second = start_send(data.clone());
        wait_for(|| FOLLOWERS.load(Ordering::SeqCst) > 0).await;
        let started = Instant::now();
        let mut first_done = false;
        let early = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::select! {
                result = &mut first => {
                    first_done = true;
                    result.expect("timeout follower join").status().as_u16()
                }
                result = &mut second => result.expect("timeout follower join").status().as_u16(),
            }
        })
        .await
        .expect("follower did not return after in-flight timeout");
        assert_eq!(early, 503);
        assert!(
            started.elapsed() >= Duration::from_millis(7500),
            "follower reported busy before the bounded wait elapsed"
        );
        RELEASE_WAIT_TIMEOUT.store(true, Ordering::SeqCst);
        let remaining = if first_done {
            second.await.expect("leader join").status().as_u16()
        } else {
            first.await.expect("leader join").status().as_u16()
        };
        assert_eq!(remaining, 503);
        assert_eq!(
            (
                count("agy_actions"),
                count("agy_http_actions"),
                count("agy_send_holds"),
                WORKERS.load(Ordering::SeqCst),
                STARTS.load(Ordering::SeqCst)
            ),
            (0, 0, 0, 0, 0)
        );
        stage("follower.timeout.busy");
        return;
    }
    if is("t11_follow_fail") {
        let first = start_send(data.clone());
        let second = start_send(data.clone());
        let (a, b) = tokio::join!(first, second);
        assert_eq!(a.unwrap().status(), 503);
        assert_eq!(b.unwrap().status(), 503);
        assert_eq!(
            (
                count("agy_actions"),
                count("agy_http_actions"),
                count("agy_send_holds")
            ),
            (0, 0, 0)
        );
        assert_eq!(WORKERS.load(Ordering::SeqCst), 0);
        stage("follower.not_promoted");
        return;
    }
    if is("t11_wait_revoke") {
        let mut first = start_send(data.clone());
        let mut second = start_send(data.clone());
        wait_for(|| FOLLOWERS.load(Ordering::SeqCst) > 0).await;
        DB.lock()
            .unwrap()
            .execute("UPDATE remote_devices SET revoked=1", [])
            .unwrap();
        REVOKED_FOR_WAITER.store(true, Ordering::SeqCst);
        // leader 仍被测试屏障阻塞时，follow 请求必须自行按撤权返回 403，而不是等满超时报 503。
        let mut first_done = false;
        let early_status = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::select! {
                result = &mut first => {
                    first_done = true;
                    result.expect("follower join").status().as_u16()
                }
                result = &mut second => result.expect("follower join").status().as_u16(),
            }
        })
        .await
        .expect("follower did not finish while leader remained blocked");
        assert_eq!(early_status, 403);
        stage("waiter.revoked.leader.still.blocked");
        RELEASE_LEADER.store(true, Ordering::SeqCst);
        let remaining = if first_done {
            second.await.expect("leader join").status().as_u16()
        } else {
            first.await.expect("leader join").status().as_u16()
        };
        assert_eq!(remaining, 403);
        assert_eq!(
            (
                count("agy_actions"),
                count("agy_http_actions"),
                count("agy_send_holds")
            ),
            (0, 0, 0)
        );
        assert_eq!(WORKERS.load(Ordering::SeqCst), 0);
        stage("waiter.revoked.no_write");
        return;
    }
    if is("t11_retry") || is("t11_retry_spawn") {
        let response = send(data.clone()).await;
        assert_eq!(response.status(), 503);
        assert_eq!((count("agy_actions"), count("agy_http_actions")), (1, 1));
        assert_eq!(count("agy_send_holds"), 1);
        assert_eq!(WORKERS.load(Ordering::SeqCst), 0);
        drop(SPAWN_BUSY.lock().unwrap_or_else(|e| e.into_inner()).take());
        wait_for(|| phase() == "notSent").await;
        assert_eq!(count("agy_send_holds"), 0);
        assert_eq!(count("agy_http_actions"), 1);
        assert_eq!(WORKERS.load(Ordering::SeqCst), 0);
        if is("t11_retry") {
            stage("settlement.recovered");
        } else {
            stage("spawn.settlement.recovered");
        }
        return;
    }
    if is("t11_settle_resume") {
        wait_for(sweep_held).await;
        let _release = ReleaseSweep;
        transport::fail_settle_spawn_once();
        let response = send(data.clone()).await;
        assert_eq!(response.status(), 503);
        assert_eq!((count("agy_actions"), count("agy_http_actions")), (1, 1));
        assert_eq!(count("agy_send_holds"), 1);
        assert_eq!(WORKERS.load(Ordering::SeqCst), 0);
        release_external_write();
        // 不再发第二个 POST，也不调用内部 ensure；只由真实 GET 回执触发生产恢复入口。
        let _ = get(app, &receipt, cookie).await;
        wait_for(|| phase() == "notSent").await;
        assert_eq!(count("agy_send_holds"), 0);
        assert_eq!(count("agy_actions"), 1);
        assert_eq!(count("agy_http_actions"), 1);
        assert_eq!(get(app, &receipt, cookie).await["state"], "notSent");
        assert_eq!(WORKERS.load(Ordering::SeqCst), 0);
        assert!(
            sweep_held(),
            "background sweep was not held during GET recovery"
        );
        drop(_release);
        stage("settle.resume.on.read");
        return;
    }
    if is("t11_retry_final") {
        DB.lock()
            .unwrap()
            .execute_batch(
                "CREATE TEMP TABLE IF NOT EXISTS settle_fault(v INTEGER);
                 DELETE FROM settle_fault;
                 INSERT INTO settle_fault VALUES(1);
                 CREATE TEMP TRIGGER IF NOT EXISTS block_not_sent_once
                 BEFORE UPDATE OF phase ON agy_actions
                 WHEN NEW.phase='notSent' AND (SELECT v FROM settle_fault)=1
                 BEGIN SELECT RAISE(ABORT,'block'); END;",
            )
            .unwrap();
        let response = send(data.clone()).await;
        assert_eq!(response.status(), 200);
        assert_eq!(decode(response).await["state"], "checking");
        wait_for(|| FINAL_LAUNCH_HELD.load(Ordering::SeqCst)).await;
        wait_for(|| transport::settle_queue_has_action("a11")).await;
        wait_for(worker_returned).await;
        // 只注入 notSent 写失败；unknown 路径仍可写。原执行者返回后仍不得写 unknown 或抢走
        // Fresh 责任，必须保持原 awaitingSubmit 并等待监督队列唯一结算。
        let reason = DB
            .lock()
            .unwrap()
            .query_row(
                "SELECT coalesce(reason,'') FROM agy_actions WHERE action='a11'",
                [],
                |r| r.get::<_, String>(0),
            )
            .unwrap();
        assert_eq!(phase(), "dispatching");
        assert_eq!(reason, "awaitingSubmit");
        assert_eq!(
            (
                count("agy_actions"),
                count("agy_http_actions"),
                count("agy_send_holds"),
                WORKERS.load(Ordering::SeqCst),
                STARTS.load(Ordering::SeqCst)
            ),
            (1, 1, 1, 1, 0)
        );
        DB.lock()
            .unwrap()
            .execute("UPDATE settle_fault SET v=0", [])
            .unwrap();
        wait_for(|| phase() == "notSent").await;
        assert_eq!(count("agy_send_holds"), 0);
        assert_eq!(count("agy_actions"), 1);
        assert_eq!(count("agy_http_actions"), 1);
        assert_eq!(WORKERS.load(Ordering::SeqCst), 1);
        assert_eq!(STARTS.load(Ordering::SeqCst), 0);
        stage("final.settlement.recovered");
        return;
    }
    if is("t11_before") {
        DB.lock().unwrap().execute_batch("CREATE TEMP TRIGGER refuse_http BEFORE INSERT ON agy_http_actions BEGIN SELECT RAISE(ABORT,'fault'); END;").unwrap();
    }
    let busy = if is("t11_busy") {
        let c = rusqlite::Connection::open(home.join(".tuvis/tuvis.db")).unwrap();
        c.execute_batch("BEGIN IMMEDIATE").unwrap();
        Some(c)
    } else {
        None
    };
    let response = if is("t11_lost") {
        let task = start_send(data.clone());
        tokio::time::timeout(Duration::from_secs(7), wait_response_lost_ready())
            .await
            .expect("response lost gate not reached");
        task.abort();
        let joined = task.await;
        assert!(
            matches!(&joined, Err(error) if error.is_cancelled()),
            "HTTP response task was not cancelled at response gate"
        );
        stage("response.lost");
        None
    } else if is("t11_double") {
        let (a, b) = tokio::join!(send(data.clone()), send(data.clone()));
        assert_eq!(decode(b).await["actionId"], "a11");
        let mut conflict = data.clone();
        conflict["text"] = json!("changed");
        assert_eq!(send(conflict).await.status(), 409);
        Some(a)
    } else {
        Some(send(data.clone()).await)
    };
    if is("t11_before") || busy.is_some() {
        drop(busy);
        let response = response.expect("response");
        assert_eq!(response.status(), 503);
        assert_eq!(
            (
                count("agy_actions"),
                count("agy_http_actions"),
                WORKERS.load(Ordering::SeqCst)
            ),
            (0, 0, 0)
        );
        assert_eq!(count("agy_send_holds"), 0);
        stage("rollback.checked");
        if is("t11_before") {
            verify_trace_registration_blocked();
            stage("trace.registration.blocked");
        }
        return;
    }
    assert_eq!((count("agy_actions"), count("agy_http_actions")), (1, 1));
    if is("t11_read") || is("t11_spawn") {
        assert_eq!(phase(), "notSent");
        assert_eq!(WORKERS.load(Ordering::SeqCst), 0);
        assert_eq!(get(app, &receipt, cookie).await["state"], "notSent");
        assert_eq!(count("agy_send_holds"), 0);
        if is("t11_read") {
            verify_trace_first_packet_skip();
            stage("trace.first_packet.blocked");
        }
        if is("t11_spawn") {
            verify_trace_fail();
            stage("trace.fail");
        }
        stage("handoff.failed.safe");
        return;
    }
    if let Some(response) = response {
        let first = decode(response).await;
        assert_eq!(first["state"], "checking");
        assert_eq!(first["actionId"], "a11");
        stage("first.checking");
    }
    if !client_allowed() {
        wait_for(|| phase() == "notSent").await;
        if is("t11_hidden") {
            crate::database::dao::board_hidden::unhide_conn(&DB.lock().unwrap(), sid);
        }
        assert_eq!(get(app, &receipt, cookie).await["state"], "notSent");
        assert_eq!(count("agy_send_holds"), 0);
        if is("t11_revoke") {
            verify_preparation_rejected().await;
        }
        if is("t11_turn") {
            verify_trace_final_blocked();
            stage("trace.final.blocked");
        }
        stage("no.effect");
        return;
    }
    if super::client::mode() == "ready-query" {
        let end = Instant::now() + Duration::from_secs(10);
        while count("agy_client_lease") != 0 && Instant::now() < end {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        assert_eq!(phase(), "notSent");
        assert_eq!(count("agy_client_lease"), 0);
        assert_eq!(count("agy_send_holds"), 0);
        assert!(!home.join("delivery.started").exists());
        let c = DB.lock().unwrap();
        assert_eq!(c.query_row("SELECT COUNT(*) FROM agy_client_history WHERE verdict='notCreated' AND action='a11'",[],|r|r.get::<_,i64>(0)).unwrap(),1);
        assert_eq!(
            c.query_row(
                "SELECT COUNT(*) FROM agy_lanes WHERE waiting_action IS NOT NULL",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        stage("safe.reconciled");
        return;
    }
    if matches!(super::client::mode().as_str(), "unread" | "ready-unread") {
        wait_for(|| phase() == "notSent").await;
        assert_eq!(count("agy_client_lease"), 0);
        assert_eq!(count("agy_send_holds"), 0);
        assert!(!home.join("delivery.started").exists());
        stage("handshake.expired");
        return;
    }
    if matches!(
        super::client::mode().as_str(),
        "root"
            | "busy"
            | "record"
            | "grant"
            | "listener"
            | "repair"
            | "hold"
            | "disconnect"
            | "same-root"
            | "gate-disconnect"
            | "gate-same"
    ) {
        wait_for(|| phase() == "notSent" || home.join("delivery.started").exists()).await;
        assert_eq!(phase(), "notSent", "批准后漂移仍越过实际创建");
        assert!(!home.join("delivery.started").exists());
        assert_eq!(count("agy_client_lease"), 0);
        stage("drift.notSent");
        return;
    }
    let starts = || {
        fs::read_to_string(home.join("delivery.started"))
            .unwrap_or_default()
            .lines()
            .count()
    };
    wait_for(|| starts() > 0).await;
    assert_eq!(starts(), 1);
    assert_eq!(WORKERS.load(Ordering::SeqCst), 1);
    stage("client.paused");
    if matches!(super::client::mode().as_str(), "running" | "launching") {
        tokio::time::sleep(Duration::from_secs(12)).await;
        return;
    }
    if matches!(
        super::client::mode().as_str(),
        "eof" | "lost" | "born" | "late"
    ) {
        let mode = super::client::mode();
        if mode == "lost" {
            wait_for(|| home.join("observer.ready").exists()).await;
            fs::write(home.join("lose.wait"), []).unwrap();
            wait_for(|| home.join("owner.lost").exists()).await;
        }
        if mode == "late" {
            tokio::time::sleep(Duration::from_millis(30500)).await;
            assert_eq!(
                fs::read_to_string(home.join("stop.calls"))
                    .unwrap()
                    .lines()
                    .count(),
                1
            );
        }
        assert_eq!(count("agy_client_lease"), 1);
        assert_eq!(count("agy_client_history"), 0);
        assert!(transport::Permit::take().is_none());
        assert_eq!(starts(), 1);
        assert!(!get(app, view_path, cookie).await["binding"].is_string());
        stage("loss.protected");
        fs::write(home.join("delivery.release"), []).unwrap();
        wait_for(|| count("agy_client_history") == 1 && count("agy_client_lease") == 0).await;
        assert_eq!(starts(), 1);
        return;
    }
    if super::client::mode() == "stop" {
        assert!(transport::cancel_client(None, Duration::from_secs(4)));
        assert_eq!(count("agy_client_lease"), 0);
        assert_eq!(starts(), 1);
        assert!(view::process(shadow().service).is_some());
        stage("stop.verified");
        return;
    }
    assert_ne!(get(app, view_path, cookie).await["sendState"], "ready");
    if is("t11_race") {
        use crate::services::antigravity_control::receipt as rec;
        wait_for(|| READS.load(Ordering::SeqCst) == 1).await;
        let (actor, scope, view): (String, String, String) = DB
            .lock()
            .unwrap()
            .query_row(
                "SELECT device,scope,view FROM agy_actions WHERE action='a11'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        let target = rec::Target {
            dir: &home.join(".gemini/antigravity-cli"),
            root: "window-a",
            form: crate::session::ProcessForm::Cli,
            scope: &scope,
            view: &view,
        };
        let test = rec::reconcile_observed_evidence(
            &crate::remote::native_state().store,
            (&actor, host, "a11"),
            &target,
            &ledger::digest("dev-body", &["r6-probe"]),
            false,
            || -> bool { panic!("second read") },
        )
        .unwrap();
        assert!(!test.confirmed);
        assert_eq!(get(app, &receipt, cookie).await["state"], "checking");
        assert_eq!(READS.load(Ordering::SeqCst), 1);
        RELEASE_READ.store(true, Ordering::SeqCst);
    }
    let holds = count("agy_send_holds");
    let cut = super::client::mode();
    if (is("t11_lost") && matches!(cut.as_str(), "cut-change" | "cut-late"))
        || (is("t11_real") && cut == "cut-stale")
    {
        assert_eq!(get(app, &receipt, cookie).await["state"], "checking");
        assert!(!home.join("delivery.written").exists());
        stage("cut.waiting.original");
        if cut == "cut-change" {
            let _socket = connect_replacement(home, Instant::now() + Duration::from_secs(3)).await;
            fs::write(home.join("delivery.release"), []).unwrap();
            wait_for(|| count("agy_client_history") == 1).await;
            super::cuts::other_root(app, &receipt, cookie).await;
            return;
        }
    }
    fs::write(home.join("delivery.release"), []).unwrap();
    wait_for(|| home.join("delivery.written").exists()).await;
    publish_frame("window-a", "idle");
    if is("t11_reverse") {
        wait_for(|| phase() == "observed").await;
        let (other, old) = alternate.as_ref().unwrap();
        assert_eq!(
            request(
                app,
                "antigravity/confirm",
                other,
                Some(confirm_body.clone())
            )
            .await
            .status(),
            409
        );
        assert_eq!(
            decode(
                request(
                    app,
                    "antigravity/confirm",
                    cookie,
                    Some(confirm_body.clone())
                )
                .await
            )
            .await["manualConfirmed"],
            true
        );
        assert_eq!(count("agy_send_holds"), 0);
        assert!(get(app, view_path, other).await["binding"].is_null());
        let mut blocked = data.clone();
        blocked["binding"] = old.clone();
        blocked["actionId"] = json!("old-ticket");
        let refused = request(app, post, other, Some(blocked)).await;
        if refused.status() == 200 {
            assert_eq!(decode(refused).await["state"], "checking");
            wait_for(|| {
                DB.lock()
                    .unwrap()
                    .query_row(
                        "SELECT phase='notSent' FROM agy_actions WHERE action='old-ticket'",
                        [],
                        |r| r.get::<_, bool>(0),
                    )
                    .unwrap()
            })
            .await;
        } else {
            assert_eq!(refused.status(), 409);
        }
        assert_eq!(starts(), 1);
        fs::write(home.join("allow.exit"), []).unwrap();
        wait_for(|| {
            !transport::permit_busy_for(&ledger::device_key(
                cookie.trim_start_matches("mam_device="),
            ))
        })
        .await;
        // 许可归还先于最后一次原窗核对，等待同一后台任务返回再取新票。
        wait_for(worker_returned).await;
        let ready = get(app, view_path, other).await;
        assert_eq!(ready["sendState"], "ready", "{:?}", ready["reason"]);
        let next = json!({"expectedHostId":host,"sessionId":sid,"binding":ready["binding"],"actionId":"a12","kind":"send","text":"r6-probe","objectIds":[]});
        assert_eq!(
            decode(request(app, post, other, Some(next)).await).await["state"],
            "checking"
        );
        wait_for(|| starts() == 2).await;
        publish_frame("window-a", "idle");
        wait_for(|| {
            DB.lock()
                .unwrap()
                .query_row(
                    "SELECT phase='observed' FROM agy_actions WHERE action='a12'",
                    [],
                    |r| r.get::<_, bool>(0),
                )
                .unwrap()
                && !transport::permit_busy_for(&ledger::device_key(
                    other.trim_start_matches("mam_device="),
                ))
        })
        .await;
        assert_eq!(
            get(
                app,
                &receipt.replace("action_id=a11", "action_id=a12"),
                other
            )
            .await["state"],
            "observed"
        );
        assert_eq!(count("agy_send_holds"), 1);
        stage("t12.reverse");
        return;
    }
    wait_for(|| {
        phase() == "observed"
            && !transport::permit_busy_for(&ledger::device_key(
                cookie.trim_start_matches("mam_device="),
            ))
    })
    .await;
    assert_eq!(get(app, &receipt, cookie).await["state"], "observed");
    if is("t11_real") && cut == "cut-stale" {
        super::cuts::stale(app, &receipt, cookie, confirm_body).await;
        assert_eq!(count("agy_send_holds"), 1);
        return;
    }
    if is("t11_race") {
        listener.0.close();
        let (_new, next) = replacement_listener().await;
        assert_eq!(get(&next, &receipt, cookie).await["state"], "observed");
        assert_eq!(starts(), 1);
        stage("t12.handoff");
        return;
    }
    if is("t11_confirm") {
        DB.lock()
            .unwrap()
            .execute_batch("CREATE TEMP VIEW agy_actions AS SELECT * FROM main.agy_actions WHERE 0")
            .unwrap();
        assert_eq!(request(app, &receipt, cookie, None).await.status(), 404);
        assert_eq!(
            request(
                app,
                "antigravity/confirm",
                cookie,
                Some(confirm_body.clone())
            )
            .await
            .status(),
            409
        );
        DB.lock()
            .unwrap()
            .execute_batch("DROP VIEW temp.agy_actions")
            .unwrap();
        assert_eq!(count("agy_send_holds"), 1);
        DB.lock().unwrap().execute_batch("CREATE TRIGGER fail_confirm BEFORE UPDATE OF reason ON agy_actions WHEN NEW.reason='manualConfirm' BEGIN SELECT RAISE(ABORT,'shadow'); END;").unwrap();
        assert_eq!(
            request(
                app,
                "antigravity/confirm",
                cookie,
                Some(confirm_body.clone())
            )
            .await
            .status(),
            503
        );
        assert_eq!(count("agy_send_holds"), 1);
        assert!(!super::trace_events()
            .iter()
            .any(|e| e["node"] == "D1.04" && e["outcome"] == "ok"));
        DB.lock()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_confirm")
            .unwrap();
        assert_eq!(decode(send(data).await).await["state"], "observed");
        let mut row = formal_input(2, chrono::Utc::now().timestamp_micros() as u64);
        row["content"] = json!("r6-probe");
        use std::io::Write;
        writeln!(
            fs::OpenOptions::new()
                .append(true)
                .open(
                    home.join(".gemini/antigravity-cli/brain/window-a")
                        .join(transcript::LOG)
                )
                .unwrap(),
            "{row}"
        )
        .unwrap();
        // 两个完整候选后正在写入第三行。跳过 GET，直接确认之前看到的 observed。
        fs::OpenOptions::new()
            .append(true)
            .open(
                home.join(".gemini/antigravity-cli/brain/window-a")
                    .join(transcript::LOG),
            )
            .unwrap()
            .write_all(b"{")
            .unwrap();
        stage("t12.partial.direct");
        publish_frame("window-a", "idle");
        assert_eq!(
            request(app, "antigravity/confirm", cookie, Some(confirm_body))
                .await
                .status(),
            409
        );
        assert_eq!(
            get(app, &receipt, cookie).await["reasonCode"],
            "evidence_conflict"
        );
        assert_eq!(count("agy_send_holds"), 1);
        assert_eq!(starts(), 1);
        let absent =
            json!({"expectedHostId":host,"sessionId":sid,"actionId":"a11","kind":"notObserved"});
        let settled = decode(request(app, "antigravity/confirm", cookie, Some(absent)).await).await;
        assert_eq!(settled["state"], "unknown");
        assert_eq!(settled["manualNotObserved"], true);
        assert_eq!(get(app, &receipt, cookie).await, settled);
        assert_eq!(count("agy_send_holds"), 0);
        assert_eq!(starts(), 1);
        stage("t12.transaction");
        return;
    }
    if is("t11_lost") {
        stage("lost.get.only");
    } else {
        assert_eq!(decode(send(data).await).await["state"], "observed");
    }
    assert_eq!(
        (
            starts(),
            STARTS.load(Ordering::SeqCst),
            WORKERS.load(Ordering::SeqCst)
        ),
        (1, 1, 1)
    );
    stage("delivery.once");
    assert_eq!(holds, 1, "missing stable root hold at creation");
    assert_eq!(count("agy_send_holds"), 1);
    if is("t11_t12") {
        wait_for(worker_returned).await;
        let (other, _) = alternate.as_ref().unwrap();
        assert!(get(app, view_path, other).await["binding"].is_null());
        assert_eq!(
            request(
                app,
                "antigravity/confirm",
                other,
                Some(confirm_body.clone())
            )
            .await
            .status(),
            409
        );
        let pending = get(app, view_path, cookie).await;
        assert_eq!(pending["sendState"], "action_pending");
        assert!(pending["binding"].is_null());
        let confirm =
            json!({"expectedHostId":host,"sessionId":sid,"actionId":"a11","kind":"observed"});
        let confirmed =
            decode(request(app, "antigravity/confirm", cookie, Some(confirm)).await).await;
        assert_eq!(confirmed["state"], "observed");
        assert_eq!(confirmed["manualConfirmed"], true);
        assert_eq!(get(app, &receipt, cookie).await, confirmed);
        assert_eq!((count("agy_send_holds"), starts()), (0, 1));
        stage("t12.confirmed");
        let next = get(app, view_path, cookie).await;
        assert_eq!(next["sendState"], "ready");
        let again = json!({"expectedHostId":host,"sessionId":sid,"binding":next["binding"],"actionId":"a12","kind":"send","text":"r6-probe","objectIds":[]});
        assert_eq!(decode(send(again).await).await["state"], "checking");
        wait_for(|| starts() == 2).await;
        publish_frame("window-a", "idle");
        wait_for(|| {
            DB.lock()
                .unwrap()
                .query_row(
                    "SELECT phase='observed' FROM agy_actions WHERE action='a12'",
                    [],
                    |r| r.get::<_, bool>(0),
                )
                .unwrap()
                && !transport::permit_busy_for(&ledger::device_key(
                    cookie.trim_start_matches("mam_device="),
                ))
        })
        .await;
        assert_eq!(
            get(
                app,
                &receipt.replace("action_id=a11", "action_id=a12"),
                cookie
            )
            .await["state"],
            "observed"
        );
        assert_eq!(get(app, &receipt, cookie).await, confirmed);
        assert_eq!(
            (
                count("agy_send_holds"),
                starts(),
                WORKERS.load(Ordering::SeqCst)
            ),
            (1, 2, 2)
        );
        assert_eq!(
            decode(request(app, "antigravity/confirm", cookie, Some(confirm_body)).await).await,
            confirmed
        );
        assert_eq!(count("agy_send_holds"), 1);
        stage("t12.second");
        let events = super::trace_events();
        for node in ["D1.01", "D1.02", "D1.03", "D1.04"] {
            assert!(
                events
                    .iter()
                    .any(|e| e["node"] == node && e["event"] == "end" && e["outcome"] == "ok"),
                "missing {node}"
            );
        }
        assert!(!events.iter().any(|e| e.to_string().contains("r6-probe")));
        stage("t12.trace");
    }
    if is("t11_real") {
        verify_trace_ok();
        stage("trace.ok");
        if super::client::mode() == "sampling" {
            let service = view::process(shadow().service).unwrap();
            let start = Instant::now();
            for t in [6, 31, 91, 151] {
                tokio::time::sleep(Duration::from_secs(t).saturating_sub(start.elapsed())).await;
                assert_eq!(view::process(service.pid), Some(service.clone()));
                assert_eq!(count("agy_client_lease"), 0);
                assert!(transport::Permit::take().is_some());
                assert_eq!(starts(), 1);
                stage("sample.free");
            }
        }
    }
}

static READS: AtomicUsize = AtomicUsize::new(0);
static RELEASE_READ: AtomicBool = AtomicBool::new(false);
pub(crate) fn receipt_barrier() {
    if is("t11_race") && READS.fetch_add(1, Ordering::SeqCst) == 0 {
        let stop = Instant::now() + Duration::from_secs(7);
        while !RELEASE_READ.load(Ordering::SeqCst) {
            assert!(Instant::now() < stop);
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

pub(super) async fn second_device(app: &Router, sid: &str) -> String {
    let value = pin::generate_pin();
    pin::set_pin(&value);
    // 独立 UA，避免配对端按同一设备重连并沿用原 ID。
    let req = Request::builder()
        .method("POST")
        .uri("/m/api/v1/pair/pin")
        .extension(ConnectInfo(
            "127.0.0.1:12346".parse::<SocketAddr>().unwrap(),
        ))
        .header("content-type", "application/json")
        .header("user-agent", "t12-secondary")
        .body(Body::from(
            json!({"pin":value,"name":"secondary"}).to_string(),
        ))
        .unwrap();
    let r = app.clone().oneshot(req).await.unwrap();
    assert_eq!(r.status(), 200);
    let cookie = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    commands::set_antigravity_dev_test(true, sid.to_owned(), None, Some(true))
        .await
        .unwrap();
    cookie
}

async fn replacement_listener() -> (Listener, Router) {
    let st = crate::remote::native_state();
    let next = Listener::new(true);
    let _task = next.start_bound(st.clone()).await.unwrap().unwrap();
    let app = server::static_with_runtime(st, next.0.clone());
    (next, app)
}

async fn check_prior(
    app: &Router,
    listener: &Listener,
    cookie: &str,
    host: &str,
    sid: &str,
    token: &str,
    view_path: &str,
) {
    use std::io::Write;
    let st = crate::remote::native_state();
    dispatch::shadow_pending(&st, &listener.0, sid, token);
    let path = shadow()
        .home
        .join(".gemini/antigravity-cli/brain/window-a")
        .join(transcript::LOG);
    let append = |i: u64, wrapped: bool| {
        let mut row = formal_input(i, chrono::Utc::now().timestamp_micros() as u64);
        if !wrapped {
            row["content"] = json!("probe");
        }
        writeln!(
            fs::OpenOptions::new().append(true).open(&path).unwrap(),
            "{row}"
        )
        .unwrap();
        publish_frame("window-a", "idle");
    };
    let url =
        format!("antigravity/receipt?expected_host_id={host}&session_id={sid}&action_id=prior");
    let confirm =
        json!({"expectedHostId":host,"sessionId":sid,"actionId":"prior","kind":"observed"});
    if is("t11_legacy") {
        // 关掉合成主库的原连接，按真实启动顺序重开落盘旧库，再正常重启一次。
        let reopen = || {
            let file = shadow().home.join(".tuvis/tuvis.db");
            let mut c = DB.lock().unwrap();
            assert!(Path::new(c.path().unwrap()) == file);
            let epoch = ledger::tool_epoch(&c).unwrap();
            *c = rusqlite::Connection::open_in_memory().unwrap();
            *c = crate::database::connection::open_and_init_once(
                &file,
                false,
                Duration::from_secs(2),
            )
            .unwrap_or_else(|_| panic!("shadow database startup failed"));
            drop(c);
            assert!(ledger::start_global(&DB).unwrap());
            let c = DB.lock().unwrap();
            assert!(ledger::tool_epoch(&c).unwrap() > epoch);
            assert!(c.query_row("SELECT binding_version=5 AND tool_epoch < (SELECT generation FROM agy_tool_epoch WHERE slot=1) FROM agy_delivery_identity",[],|r| r.get::<_,bool>(0)).unwrap());
        };
        reopen();
        let (first, first_app) = replacement_listener().await;
        assert_eq!(get(&first_app, &url, cookie).await["state"], "unknown");
        first.0.close();
        reopen();
        let (_new, next) = replacement_listener().await;
        assert_eq!(get(&next, &url, cookie).await["state"], "unknown");
        let stale = json!({"expectedHostId":host,"sessionId":sid,"binding":token,"actionId":"new-with-old-ticket","kind":"send","text":"probe","objectIds":[]});
        assert_eq!(
            request(&next, "antigravity/actions", cookie, Some(stale))
                .await
                .status(),
            409
        );
        append(1, true);
        let other = second_device(&next, sid).await;
        assert_eq!(request(&next, &url, &other, None).await.status(), 404);
        assert_eq!(
            request(&next, "antigravity/confirm", &other, Some(confirm))
                .await
                .status(),
            409
        );
        assert_eq!(get(&next, &url, cookie).await["state"], "observed");
        assert!(get(&next, view_path, cookie).await["binding"].is_null());
        stage("t12.upgraded");
    } else {
        if is("t11_compete") {
            let mut twin = Twin::join(false);
            twin.publish("window-a");
            assert_eq!(
                get(app, view_path, cookie).await["reason"],
                "multiple_owners"
            );
            append(1, true);
            let mut tail = formal_input(2, chrono::Utc::now().timestamp_micros() as u64);
            tail["content"] = json!("other");
            let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
            file.write_all(b"{").unwrap();
            stage("t12.partial.competing");
            assert_eq!(get(app, &url, cookie).await["state"], "unknown");
            twin.publish("window-b");
            drop(twin);
            writeln!(file, "{}", &tail.to_string()[1..]).unwrap();
            publish_frame("window-a", "idle");
        } else {
            append(1, true);
            assert_eq!(get(app, &url, cookie).await["state"], "observed");
            append(2, false);
            fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(b"{")
                .unwrap();
            stage("t12.partial.get");
        }
        let now = get(app, &url, cookie).await;
        assert_eq!(now["state"], "unknown");
        assert_eq!(now["reasonCode"], "evidence_conflict");
        assert_ne!(now["manualConfirmed"], true);
        assert_eq!(
            request(app, "antigravity/confirm", cookie, Some(confirm))
                .await
                .status(),
            409
        );
        assert_eq!(count("agy_send_holds"), 1);
        stage("t12.conflict");
    }
    assert_eq!(STARTS.load(Ordering::SeqCst), 0);
}
