//! AG-P4-R5 Task 01：R4 真实故障回归基线（隔离合成样本，RED）。
use crate::services::antigravity_remote::service_health::{
    diagnose, Announcement, AuthProbe, Diagnosis, Observation, ServiceDiagnosis as S, ServiceProbe,
    WindowObservation as W,
};

fn installed() -> (String, String) {
    ("1.6.1".to_string(), "/Applications/agy".to_string())
}

fn healthy_announcement() -> Announcement {
    let (version, path) = installed();
    Announcement {
        version,
        executable: path,
        pid: 4000,
        status: "running".into(),
        mode: "local".into(),
    }
}

fn healthy_observation() -> Observation {
    let (_, path) = installed();
    Observation {
        announcement: Some(healthy_announcement()),
        installed_version: Some(installed().0),
        installed_path: Some(path.clone()),
        service_pid: Some(4000),
        service_born: Some(1_700_000_000_000_000),
        service_exe: Some(path),
        service_exe_matches_installed: Some(true),
        client_connected: Some(true),
        auth_probe: AuthProbe::Ok,
        service_probe: ServiceProbe::Running,
        window: W::Connected,
        registered_actions: Some(0),
        authorization_enabled: true,
    }
}

/// E01：旧程序共享服务（升级前保留的 .old 程序仍在驻留）。
fn old_service_observation() -> Observation {
    let (_, path) = installed();
    Observation {
        announcement: Some(Announcement {
            version: "1.5.31".into(),
            executable: "/tmp/agy.old".into(),
            pid: 30421,
            status: "running".into(),
            mode: "local".into(),
        }),
        installed_version: Some(installed().0),
        installed_path: Some(path),
        service_pid: Some(30421),
        service_born: Some(1_700_000_000_000_000),
        service_exe: Some("/tmp/agy.old".into()),
        service_exe_matches_installed: Some(false),
        client_connected: Some(false),
        auth_probe: AuthProbe::Timeout,
        service_probe: ServiceProbe::Running,
        window: W::Connected,
        registered_actions: Some(0),
        authorization_enabled: true,
    }
}

fn assert_all_four(d: &Diagnosis) {
    assert_eq!(d.service, S::ProgramStale, "旧程序服务应单独识别");
    assert_eq!(d.window, W::OldWindow, "配置前旧窗应单独识别");
    assert!(!d.connected, "当前没有有效服务连接");
    assert_eq!(d.send_actions, Some(0), "发送授权开启但尚无动作");
    assert!(d.authorization_enabled);
}

#[test]
fn agy_r5_t01_old_service_program_not_collapsed() {
    let d = diagnose(&old_service_observation());
    assert_eq!(d.service, S::ProgramStale);
    assert_eq!(d.window, W::Connected);
    assert!(!d.connected);
}

#[test]
fn agy_r5_t01_window_started_before_config() {
    // E02：19:08 启动的窗口早于 19:10 完成的配置；无窗口身份记录与状态帧。
    let mut obs = healthy_observation();
    obs.announcement = None;
    obs.service_pid = None;
    obs.service_born = None;
    obs.service_exe = None;
    obs.service_exe_matches_installed = None;
    obs.client_connected = None;
    obs.service_probe = ServiceProbe::Inactive;
    obs.window = W::OldWindow;
    let d = diagnose(&obs);
    assert_eq!(d.window, W::OldWindow, "旧窗不能永远显示正在连接");
    assert_eq!(d.service, S::NotStarted);
    assert!(!d.connected);
    assert_eq!(d.send_actions, Some(0));
}

#[test]
fn agy_r5_t01_no_service_connection_distinct() {
    // 服务健康但该窗口未加入：连接结论必须与服务健康分开。
    let mut obs = healthy_observation();
    obs.client_connected = Some(false);
    let d = diagnose(&obs);
    assert_eq!(d.service, S::Healthy);
    assert_eq!(d.window, W::Connected);
    assert!(!d.connected, "服务存在但没有客户端连接不能判为原窗已连接");
    assert_eq!(d.send_actions, Some(0));
}

#[test]
fn agy_r5_t01_authorized_but_zero_actions_distinct() {
    // E02 尾项：开发实测授权已开启，已登记发送动作数量为 0。
    let d = diagnose(&healthy_observation());
    assert_eq!(d.service, S::Healthy);
    assert!(d.connected);
    assert!(d.authorization_enabled);
    assert_eq!(
        d.send_actions,
        Some(0),
        "不能把未采集动作账本与确认为 0 混为一谈"
    );
}

#[test]
fn agy_r5_t01_combination_reports_all_four_findings() {
    // 组合故障：旧服务 + 配置前旧窗 + 无连接 + 授权开着但零动作。
    let mut obs = old_service_observation();
    obs.window = W::OldWindow;
    obs.authorization_enabled = true;
    let d = diagnose(&obs);
    assert_all_four(&d);
    // 不能只取得四者中的第一条错误便结束诊断。
    assert!(
        serde_json::to_string(&d.service)
            .unwrap()
            .contains("program_stale")
            && serde_json::to_string(&d.window)
                .unwrap()
                .contains("old_window"),
        "组合诊断必须完整携带服务与窗口两类结论: {d:?}"
    );
}

// ---- Task 02：独立共享服务健康检查 ----

#[test]
fn agy_r5_t02_service_check_without_window_record() {
    // 没有窗口身份记录（window=Unknown）仍然独立检查共享服务。
    let mut obs = healthy_observation();
    obs.window = W::Unknown;
    obs.client_connected = Some(false);
    let d = diagnose(&obs);
    assert_eq!(d.service, S::Healthy);
    assert_eq!(d.window, W::Unknown);
    assert!(!d.connected);
    assert_eq!(d.send_actions, Some(0));
}

#[test]
fn agy_r5_t02_installed_upgrade_detects_old_service() {
    let d = diagnose(&old_service_observation());
    assert_eq!(d.service, S::ProgramStale);
    // 同版本但驻留的不同程序（例如 .old 文件）也不能判健康。
    let mut same_version = old_service_observation();
    same_version.announcement.as_mut().unwrap().version = installed().0;
    let d = diagnose(&same_version);
    assert_eq!(d.service, S::ProgramStale);
    assert!(!d.connected);
}

#[test]
fn agy_r5_t02_same_pid_different_program_not_healthy() {
    // 公告不可信/进程同名 PID 存活，但实际加载程序文件与安装文件不同。
    let mut obs = healthy_observation();
    obs.service_exe = Some("/tmp/agy.old".into());
    obs.service_exe_matches_installed = Some(false);
    assert_eq!(diagnose(&obs).service, S::ProgramStale);
    // 缺少实际加载文件证据时不得判健康。
    let mut unknown = healthy_observation();
    unknown.service_exe = None;
    unknown.service_exe_matches_installed = None;
    assert_eq!(diagnose(&unknown).service, S::Untrusted);
    // PID 不一致不得判健康。
    let mut pid_mismatch = healthy_observation();
    pid_mismatch.service_pid = Some(9999);
    assert_eq!(diagnose(&pid_mismatch).service, S::Untrusted);
}

#[test]
fn agy_r5_t02_healthy_service_without_clients_not_connected() {
    let mut obs = healthy_observation();
    obs.client_connected = Some(false);
    let d = diagnose(&obs);
    assert_eq!(d.service, S::Healthy);
    assert!(!d.connected, "服务存在但没有客户端连接不能判为原窗已连接");
    let mut none = healthy_observation();
    none.client_connected = None;
    assert!(!diagnose(&none).connected);
}

#[test]
fn agy_r5_t02_cold_start_transient_unreachable_recovers() {
    let mut obs = healthy_observation();
    obs.announcement = None;
    obs.service_pid = None;
    obs.service_born = None;
    obs.service_exe = None;
    obs.service_exe_matches_installed = None;
    obs.client_connected = None;
    obs.auth_probe = AuthProbe::Unavailable;
    obs.service_probe = ServiceProbe::Unreachable;
    assert_eq!(diagnose(&obs).service, S::Unreachable);
    obs.service_probe = ServiceProbe::Starting;
    assert_eq!(diagnose(&obs).service, S::Starting);
    obs.service_probe = ServiceProbe::Inactive;
    assert_eq!(diagnose(&obs).service, S::NotStarted);
    // 下一拍恢复健康，不被永久判死。
    assert_eq!(diagnose(&healthy_observation()).service, S::Healthy);
}

#[test]
fn agy_r5_t02_auth_timeout_and_rejection_distinct() {
    let mut timeout = healthy_observation();
    timeout.service_probe = ServiceProbe::AuthTimeout;
    assert_eq!(diagnose(&timeout).service, S::AuthTimeout);
    let mut rejected = healthy_observation();
    rejected.service_probe = ServiceProbe::AuthRejected;
    assert_eq!(diagnose(&rejected).service, S::AuthRejected);
    let mut auth_timeout = healthy_observation();
    auth_timeout.auth_probe = AuthProbe::Timeout;
    assert_eq!(diagnose(&auth_timeout).service, S::AuthTimeout);
    let mut auth_rejected = healthy_observation();
    auth_rejected.auth_probe = AuthProbe::Rejected;
    assert_eq!(diagnose(&auth_rejected).service, S::AuthRejected);
}

#[test]
fn agy_r5_t02_check_is_read_only_contract() {
    // 健康检查只允许官方只读状态子命令，不得启动发送客户端/停止服务/改会话。
    let args = crate::services::antigravity_control::peer::health_status_args();
    assert_eq!(args, ["server", "status"]);
    assert!(args.iter().all(|a| !a.contains("stop")
        && !a.contains("prompt")
        && !a.contains("conversation")
        && !a.contains("send")));
}

#[test]
fn agy_r5_t02_parse_health_status_distinguishes_states() {
    use crate::services::antigravity_control::peer::parse_health_status;
    let running = "Status: running\nPID: 40\nAddress: http://127.0.0.1:4100\nMode: local\nVersion: 1.6.1\nExecutable: /test/agy\n";
    let parsed = parse_health_status(running);
    assert_eq!(parsed.probe, ServiceProbe::Running);
    let ann = parsed.announcement.unwrap();
    assert_eq!(
        (ann.pid, ann.version.as_str(), ann.executable.as_str()),
        (40, "1.6.1", "/test/agy")
    );
    assert!(parsed.addr.is_some());

    assert_eq!(
        parse_health_status("Status: inactive\n").probe,
        ServiceProbe::Inactive
    );
    assert_eq!(
        parse_health_status("Status: starting\n").probe,
        ServiceProbe::Starting
    );
    let bad_cases: Vec<String> = vec![
        "Status: running\nPID: 0\nAddress: http://127.0.0.1:4100\nMode: local\nVersion: 1.6.1\nExecutable: /test/agy\n".into(),
        running.replace("127.0.0.1", "192.0.2.1"),
        running.replace("local", "remote"),
        format!("{running}Transport: pipe\n"),
        running.replace("Version: 1.6.1", "Version: not-a-version"),
    ];
    for bad in bad_cases {
        let out = parse_health_status(&bad);
        assert_eq!(out.probe, ServiceProbe::Malformed, "bad={bad}");
        assert!(out.announcement.is_none());
    }
}

#[test]
fn agy_r5_t02_auth_failure_text_maps_timeout_vs_rejection() {
    use crate::services::antigravity_control::peer::classify_failure_text;
    assert_eq!(
        classify_failure_text("Could not verify shared CLI server auth", false),
        (ServiceProbe::AuthTimeout, AuthProbe::Timeout)
    );
    assert_eq!(
        classify_failure_text("shared server auth timed out", false),
        (ServiceProbe::AuthTimeout, AuthProbe::Timeout)
    );
    assert_eq!(
        classify_failure_text("authentication rejected: invalid token", false),
        (ServiceProbe::AuthRejected, AuthProbe::Rejected)
    );
    assert_eq!(
        classify_failure_text("connection refused", false),
        (ServiceProbe::Unreachable, AuthProbe::Unavailable)
    );
    assert_eq!(
        classify_failure_text("shared server not running", false),
        (ServiceProbe::Inactive, AuthProbe::Unavailable)
    );
}

// ---- Task 03：共享服务换代恢复 ----

fn recovery_ctx() -> crate::services::antigravity_remote::service_health::RecoveryContext {
    Default::default()
}

#[test]
fn agy_r5_t03_stale_service_prompt_requires_restart() {
    use crate::services::antigravity_remote::service_health::plan_recovery;
    let obs = old_service_observation();
    let d = diagnose(&obs);
    let plan = plan_recovery(&obs, &d, &recovery_ctx());
    assert_eq!(plan.prompt, "stale_restart_required");
    assert!(plan.needs_recovery);
    assert!(plan.invalidates_service_identity);
    assert!(!plan.safe_stop_available);
    assert!(!plan.can_resume_send);
}

#[test]
fn agy_r5_t03_stale_with_active_turns_no_auto_stop() {
    use crate::services::antigravity_remote::service_health::plan_recovery;
    let obs = old_service_observation();
    let d = diagnose(&obs);
    let mut ctx = recovery_ctx();
    ctx.active_turns = Some(2);
    // 即便假设官方安全恢复已核实，仍有活动回合时不得提供停止。
    ctx.safe_official_recovery_verified = true;
    let plan = plan_recovery(&obs, &d, &ctx);
    assert_eq!(plan.prompt, "stale_active_turns");
    assert!(!plan.safe_stop_available);
    assert!(!plan.can_resume_send);
    for (clients, pending, prompt) in [
        (Some(1), 0, "stale_other_clients"),
        (None, 1, "stale_pending_actions"),
    ] {
        let mut ctx = recovery_ctx();
        ctx.other_connected_clients = clients;
        ctx.pending_or_unknown_actions = pending;
        ctx.safe_official_recovery_verified = true;
        let plan = plan_recovery(&obs, &d, &ctx);
        assert_eq!(plan.prompt, prompt);
        assert!(!plan.safe_stop_available);
    }
}

#[test]
fn agy_r5_t03_old_service_exited_rediscovers() {
    use crate::services::antigravity_remote::service_health::plan_recovery;
    let mut obs = healthy_observation();
    obs.announcement = None;
    obs.service_pid = None;
    obs.service_born = None;
    obs.service_exe = None;
    obs.service_exe_matches_installed = None;
    obs.client_connected = None;
    obs.auth_probe = AuthProbe::Unavailable;
    obs.service_probe = ServiceProbe::Inactive;
    let d = diagnose(&obs);
    let plan = plan_recovery(&obs, &d, &recovery_ctx());
    assert_eq!(plan.prompt, "rediscover_service");
    assert!(!plan.needs_recovery);
    assert!(!plan.invalidates_service_identity);
}

#[test]
fn agy_r5_t03_pid_change_invalidates_old_credentials() {
    use crate::services::antigravity_remote::service_health::plan_recovery;
    let obs = healthy_observation();
    let d = diagnose(&obs);
    let mut ctx = recovery_ctx();
    ctx.previous_service = Some((30421, 1_700_000_000_000_000));
    ctx.current_service = Some((4000, 1_700_000_100_000_000));
    let plan = plan_recovery(&obs, &d, &ctx);
    assert!(plan.invalidates_service_identity);

    // 旧服务代际下的 ticket scope 与新服务不同（旧操作凭证不能复用）。
    let mut old = crate::services::antigravity_control::evidence::fixture_target();
    old.peer.service.pid = 30421;
    old.peer.service.born = 1_700_000_000_000_000;
    let mut new = old.clone();
    new.peer.service.pid = 4000;
    new.peer.service.born = 1_700_000_100_000_000;
    let (old_scope, _, _) =
        crate::services::antigravity_control::transport::binding(&old, "hello", &[], false);
    let (new_scope, _, _) =
        crate::services::antigravity_control::transport::binding(&new, "hello", &[], false);
    assert_ne!(old_scope, new_scope);
}

#[test]
fn agy_r5_t03_reconnected_old_frame_not_ready() {
    use crate::services::antigravity_remote::service_health::plan_recovery;
    let obs = healthy_observation();
    let d = diagnose(&obs);
    let mut ctx = recovery_ctx();
    ctx.window_rejoined = true;
    ctx.old_frame_only = true;
    let plan = plan_recovery(&obs, &d, &ctx);
    assert_eq!(plan.prompt, "old_frame_wait");
    assert!(!plan.can_resume_send, "旧帧不能提前恢复发送");
}

#[test]
fn agy_r5_t03_new_service_new_window_resumes() {
    use crate::services::antigravity_remote::service_health::plan_recovery;
    let obs = healthy_observation();
    let d = diagnose(&obs);
    let mut ctx = recovery_ctx();
    ctx.window_rejoined = true;
    let plan = plan_recovery(&obs, &d, &ctx);
    assert_eq!(plan.prompt, "none");
    assert!(plan.can_resume_send);
    assert!(!plan.user_action_required);
}

#[test]
fn agy_r5_t03_window_never_rejoined_prompts_reopen() {
    use crate::services::antigravity_remote::service_health::plan_recovery;
    let mut obs = healthy_observation();
    obs.client_connected = Some(false);
    let d = diagnose(&obs);
    let ctx = recovery_ctx();
    let plan = plan_recovery(&obs, &d, &ctx);
    assert_eq!(plan.prompt, "reopen_window");
    assert!(plan.reopen_window);
    assert!(!plan.can_resume_send);
    assert!(plan.user_action_required);
}

// ---- Task 04：配置生效时间及旧窗口识别 ----

fn setup_install_record(home: &std::path::Path, helper_bytes: &[u8]) -> String {
    let helper = home.join(".tuvis").join("bin").join("tuvis-hook-listener");
    if let Some(parent) = helper.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&helper, helper_bytes).unwrap();
    let events = home.join(".tuvis").join("events");
    let id = crate::monitor::hook_listener::install_record::statusline_identity(&helper);
    let rec = crate::monitor::hook_listener::install_record::ensure(&events, &helper, &id).unwrap();
    rec.install_id
}

#[test]
fn agy_r5_t04_window_before_config_repro_1908_1910() {
    use crate::monitor::hook_listener::install_record;
    use crate::services::antigravity_remote::service_health::WindowObservation as W;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    setup_install_record(home, b"helper-v1");
    let events = home.join(".tuvis").join("events");
    let rec = install_record::load(&events).unwrap();
    // 模拟现场：19:08:09 启动的窗口早于 19:10:26 完成的配置。
    let born_1908 = rec.installed_at_ms - 137_000;
    assert!(born_1908 < rec.installed_at_ms);
    let obs = crate::services::antigravity_cli_setup::observer_window_state(
        home,
        Some(born_1908),
        false,
        true,
    );
    assert_eq!(obs, W::OldWindow, "旧窗口不能再无限显示正在连接");
    // 配置完成后的新窗独立判断。
    let born_after = rec.installed_at_ms + 5_000;
    assert_eq!(
        crate::services::antigravity_cli_setup::observer_window_state(
            home,
            Some(born_after),
            false,
            true
        ),
        W::Connecting
    );
    assert_eq!(
        crate::services::antigravity_cli_setup::observer_window_state(
            home,
            Some(born_after),
            true,
            true
        ),
        W::ObserverMissing
    );
}

#[test]
fn agy_r5_t04_unrelated_config_change_keeps_record() {
    use crate::monitor::hook_listener::install_record;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    setup_install_record(home, b"helper-v1");
    let events = home.join(".tuvis").join("events");
    let before = install_record::load(&events).unwrap();
    // 用户后来修改配置文件的无关字段：配置文件 mtime 改变但生效记录不变。
    let cfg = home
        .join(".gemini")
        .join("antigravity-cli")
        .join("settings.json");
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    std::fs::write(&cfg, br#"{"theme":"dark","sharedServer":"auto-start"}"#).unwrap();
    let helper = home.join(".tuvis").join("bin").join("tuvis-hook-listener");
    let id = install_record::statusline_identity(&helper);
    let after = install_record::ensure(&events, &helper, &id).unwrap();
    assert_eq!(after, before, "无关设置变化不得令所有窗口失效");
    assert_eq!(after.epoch, before.epoch);
    assert_eq!(after.installed_at_ms, before.installed_at_ms);
}

#[test]
fn agy_r5_t04_listener_upgrade_does_not_claim_old_window_as_new() {
    use crate::monitor::hook_listener::install_record;
    use crate::services::antigravity_remote::service_health::WindowObservation as W;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    setup_install_record(home, b"helper-v1");
    let events = home.join(".tuvis").join("events");
    let before = install_record::load(&events).unwrap();
    let old_window_born = before.installed_at_ms + 1;
    // 监听器升级：helper 内容变化 → 新代际、新生效时间（稍等确保毫秒时间前进）。
    std::thread::sleep(std::time::Duration::from_millis(5));
    let helper = home.join(".tuvis").join("bin").join("tuvis-hook-listener");
    std::fs::write(&helper, b"helper-v2-longer").unwrap();
    let id = install_record::statusline_identity(&helper);
    let upgraded = install_record::ensure(&events, &helper, &id).unwrap();
    assert_ne!(upgraded.epoch, before.epoch);
    assert!(upgraded.installed_at_ms > old_window_born);
    // 升级前启动的正常旧窗不能被认领为升级后新窗；仍按旧窗提示重开。
    let obs = crate::services::antigravity_cli_setup::observer_window_state(
        home,
        Some(old_window_born),
        false,
        true,
    );
    assert_eq!(obs, W::OldWindow);
}

#[test]
fn agy_r5_t04_record_survives_restart_and_epoch_is_shared() {
    use crate::monitor::hook_listener::install_record;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let id = setup_install_record(home, b"helper-v1");
    let events = home.join(".tuvis").join("events");
    let rec = install_record::load(&events).unwrap();
    // 模拟 Tuvis 重启：重新从磁盘读取（无进程内静态状态）。
    let reloaded = install_record::load(&events).unwrap();
    assert_eq!(reloaded.install_id, id);
    assert_eq!(install_record::current_epoch(&events), Some(rec.epoch));
}

#[test]
fn agy_r5_t04_status_maps_before_config_and_no_record_reasons() {
    use crate::services::antigravity_cli_setup::status_full_in;
    use crate::services::antigravity_remote::CliDiagnosticStatus as D;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let helper = home.join(".tuvis/bin/tuvis-hook-listener");
    let s = status_full_in(
        home,
        &helper,
        None,
        Some(D::WindowBeforeConfig),
        None,
        false,
        Some(true),
        false,
    );
    assert_eq!(s.send_reason.as_deref(), Some("window_before_config"));
    assert_eq!(s.window, "unverified");
    let s2 = status_full_in(
        home,
        &helper,
        None,
        Some(D::ObserverNoRecord),
        None,
        false,
        Some(true),
        false,
    );
    assert_eq!(s2.send_reason.as_deref(), Some("observer_no_record"));
}

// ---- Task 05：真实监听器进程链与观察器配置完整性 ----

fn chain_lookup(
    agy_pid: u32,
    agy_born: u64,
    listener_pid: u32,
    offset: u64,
) -> impl Fn(u32) -> Option<crate::monitor::hook_listener::view::Process> {
    move |pid| match pid {
        p if p == listener_pid => Some(crate::monitor::hook_listener::view::Process::fixture(
            listener_pid,
            agy_born + offset,
            "listener",
            agy_pid,
        )),
        p if p == agy_pid => Some(crate::monitor::hook_listener::view::Process::fixture(
            agy_pid, agy_born, "agy", 1,
        )),
        _ => None,
    }
}

#[test]
fn agy_r5_t05_config_epoch_shared_between_desktop_and_helper() {
    use crate::monitor::hook_listener::{install_record, view};
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    setup_install_record(home, b"helper-v1");
    let events = home.join(".tuvis").join("events");
    let rec = install_record::load(&events).unwrap();
    let born = 1_700_000_000_000_000u64;
    let input = r#"{"conversation_id":"root-cli-1","agent_state":"idle"}"#;
    let sl = crate::monitor::hook_listener::parse_statusline_stdin(input);
    assert!(sl.is_some());
    view::observe_with_stage_for_test(
        &events,
        input,
        sl.as_ref(),
        1_700_000_100,
        1301,
        chain_lookup(1201, born, 1301, 5_000_000),
    );
    assert_eq!(
        view::window_stage_generation(&events, 1201, born),
        Some(rec.epoch),
        "helper 发布阶段必须写入与桌面共同可读的配置代际"
    );
    assert_eq!(
        view::read_window_stage(&events, 1201, born).as_deref(),
        Some("published")
    );
}

#[test]
fn agy_r5_t05_same_order_invalid_input_keeps_blocked_and_frame() {
    use crate::monitor::hook_listener::{parse_statusline_stdin, view};
    let dir = tempfile::tempdir().unwrap();
    setup_install_record(dir.path(), b"helper-v1");
    let events = dir.path().join(".tuvis").join("events");
    let born = 1_700_000_000_000_000u64;
    let valid = r#"{"conversation_id":"root-cli-2","agent_state":"idle"}"#;
    let sl = parse_statusline_stdin(valid);
    let offset = std::cell::Cell::new(5_000_000u64);
    let lookup = |pid| match pid {
        1302 => Some(view::Process::fixture(
            1302,
            born + offset.get(),
            "listener",
            1202,
        )),
        1202 => Some(view::Process::fixture(1202, born, "agy", 1)),
        _ => None,
    };
    view::observe_with_stage_for_test(&events, valid, sl.as_ref(), 1_700_000_100, 1302, &lookup);
    let slot = events.join(view::view_slot(1202, born).unwrap());
    assert!(view::read(&slot).is_some());
    let blocked = slot.with_extension("blocked");
    std::fs::write(&blocked, b"1").unwrap();
    // 同序无效输入（sl=None）不得清除阻断状态，也不得破坏已有有效帧。
    view::observe_with_stage_for_test(
        &events,
        r#"{"conversation_id":"root-cli-2"}"#,
        None,
        1_700_000_101,
        1302,
        &lookup,
    );
    assert!(blocked.exists(), "同序无效输入不得清除 .blocked");
    assert!(view::read(&slot).is_none(), "被阻断时不可读到帧");
    // 更晚来源顺序再次提交有效帧才解除阻断。
    offset.set(6_000_000);
    view::observe_with_stage_for_test(&events, valid, sl.as_ref(), 1_700_000_200, 1302, &lookup);
    assert!(!blocked.exists(), "有效新帧提交后应解除阻断");
    assert!(view::read(&slot).is_some());
}

#[test]
fn agy_r5_t05_slot_read_rejects_nonfile_and_oversize() {
    use crate::monitor::hook_listener::{parse_statusline_stdin, view};
    let dir = tempfile::tempdir().unwrap();
    setup_install_record(dir.path(), b"helper-v1");
    let events = dir.path().join(".tuvis").join("events");
    let born = 1_700_000_000_000_000u64;
    std::fs::create_dir_all(&events).unwrap();
    let slot = events.join(view::view_slot(1203, born).unwrap());
    std::fs::write(&slot, vec![b'x'; 8192]).unwrap();
    let input = r#"{"conversation_id":"root-cli-3","agent_state":"idle"}"#;
    let sl = parse_statusline_stdin(input);
    view::observe_with_stage_for_test(
        &events,
        input,
        sl.as_ref(),
        1_700_000_100,
        1303,
        chain_lookup(1203, born, 1303, 5_000_000),
    );
    assert!(view::read(&slot).is_none(), "超限槽文件不可作为有效帧读取");
    assert!(
        slot.with_extension("blocked").exists(),
        "受损槽文件应记录阻断"
    );
}

#[test]
fn agy_r5_t05_empty_session_id_does_not_publish_identity() {
    use crate::monitor::hook_listener::{parse_statusline_stdin, view};
    let dir = tempfile::tempdir().unwrap();
    setup_install_record(dir.path(), b"helper-v1");
    let events = dir.path().join(".tuvis").join("events");
    let born = 1_700_000_000_000_000u64;
    let input = r#"{"conversation_id":"","agent_state":"idle"}"#;
    let sl = parse_statusline_stdin(input);
    assert!(sl.is_none(), "空会话 ID 不得被解析为有效状态行");
    view::observe_with_stage_for_test(
        &events,
        input,
        sl.as_ref(),
        1_700_000_100,
        1304,
        chain_lookup(1204, born, 1304, 5_000_000),
    );
    let slot = events.join(view::view_slot(1204, born).unwrap());
    let frame = view::read(&slot).and_then(|v| v.get("frame").cloned());
    assert!(
        frame.is_none() || frame.as_ref().is_some_and(|f| f.is_null()),
        "空会话 ID 不得产生错误窗口身份"
    );
    assert_eq!(
        view::read_window_stage(&events, 1204, born).as_deref(),
        Some("statusline_fields_invalid")
    );
}

#[test]
fn agy_r5_t05_idle_over_300s_keeps_valid_identity() {
    use crate::monitor::hook_listener::{parse_statusline_stdin, view};
    let dir = tempfile::tempdir().unwrap();
    setup_install_record(dir.path(), b"helper-v1");
    let events = dir.path().join(".tuvis").join("events");
    let born = 1_700_000_000_000_000u64;
    let input = r#"{"conversation_id":"root-cli-4","agent_state":"idle"}"#;
    let sl = parse_statusline_stdin(input);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    view::observe_with_stage_for_test(
        &events,
        input,
        sl.as_ref(),
        now - 400,
        1305,
        chain_lookup(1205, born, 1305, 5_000_000),
    );
    let slot = events.join(view::view_slot(1205, born).unwrap());
    assert!(
        view::read(&slot).is_some(),
        "空闲超过 300 秒不得令有效窗口身份丢失"
    );
}

#[test]
fn agy_r5_t05_repair_none_snapshot_does_not_commit_intent_early() {
    use crate::monitor::hook_listener::install_record;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    setup_install_record(home, b"helper-v1");
    let events = home.join(".tuvis").join("events");
    let rec = install_record::load(&events).unwrap();
    // 修复/重启后，helper 与受管状态行身份一致时生效记录（含代际/生效时间）保持稳定。
    let helper = home.join(".tuvis").join("bin").join("tuvis-hook-listener");
    let id = install_record::statusline_identity(&helper);
    let same = install_record::ensure(&events, &helper, &id).unwrap();
    assert_eq!(same.epoch, rec.epoch);
    assert_eq!(same.installed_at_ms, rec.installed_at_ms);
}

// ---- Task 06：投递形态与统一目标绑定 ----

#[test]
fn agy_r5_t06_delivery_shape_counts_top_level_flags_and_ignores_consumed_values() {
    use crate::adapter::antigravity::launch::{classify, Launch};
    let v = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    // 自由正文含 "=" 或旗标形态不影响固定投递形态。
    assert_eq!(
        classify(&v(&[
            "--server",
            "--conversation=root",
            "--prompt-interactive=hello --server question?"
        ])),
        Launch::DeliveryShape
    );
    // 其他 flag 的已消费值恰为 --server，不否决投递形态，也不冒充顶层 flag。
    assert_eq!(
        classify(&v(&[
            "--project",
            "--server",
            "--server",
            "--conversation=root",
            "--prompt-interactive=hi"
        ])),
        Launch::DeliveryShape
    );
    // 重复顶层 --prompt-interactive（含独立值形式）必须判 Other，不能漏判。
    assert_eq!(
        classify(&v(&[
            "--server",
            "--conversation=root",
            "--prompt-interactive=a",
            "--prompt-interactive",
            "b"
        ])),
        Launch::Other
    );
    // 独立值形式内容像旗标字面量时不算有效投递首句。
    assert_eq!(
        classify(&v(&[
            "--server",
            "--conversation=root",
            "--prompt-interactive",
            "--server"
        ])),
        Launch::Shared
    );
    // 续接/无首句形态保持非投递。
    assert_eq!(
        classify(&v(&["--server", "--conversation=root"])),
        Launch::Shared
    );
}

// ---- Task 09/10/11 结构与边界测试 ----

#[test]
fn agy_r5_t09_t10_post_handover_and_claim_wait_wired() {
    let src = include_str!("remote/antigravity_control/dispatch.rs");
    // 首包读取失败后的未发结算、线程创建失败、数据库暂忙、落库丢失及暂态结算重试
    // 由 agy_r6_flow::agy_r6_t11_03_handoff_fault 的 t11_before/t11_read/t11_spawn/
    // t11_busy/t11_retry/t11_retry_spawn/t11_retry_final/t11_settle_resume 真实故障子用例断言；
    // t11_lost 单独断言应答丢失后只 GET 原动作得到 observed、不重发且只启动一次。
    // 单飞在途时短暂等待而非立即返回旧快照。
    assert!(src.contains("同一动作的完整核对已在途"));
    // 统一生命周期预算传给 close_and_wait。
    assert!(src.contains("close_and_wait(reclaim_budget)"));
    assert!(src.contains("std::time::Duration::from_secs(30).saturating_sub(started.elapsed())"));
}

#[test]
fn agy_r5_t08_launch_grant_prevents_naked_authorization_boolean() {
    use crate::services::antigravity_control::evidence::{
        dev_submit_authorized, fixture_target, LaunchGrant, Observation,
    };
    use crate::services::antigravity_control::Operation;
    let t = fixture_target();
    let grant = LaunchGrant::verified(t.clone());
    let observed = || Observation {
        current: &t,
        order: t.order,
        connected: true,
        authorized: true,
        eligible: true,
    };
    let mut ran = false;
    assert!(dev_submit_authorized(&grant, observed(), || {
        ran = true;
    })
    .is_ok());
    assert!(ran);
    // 凭证目标不是普通发送形态时不得执行效果。
    let mut wrong = fixture_target();
    wrong.op = Operation::Approve;
    let bad_grant = LaunchGrant::verified(wrong.clone());
    let obs = Observation {
        current: &wrong,
        order: wrong.order,
        connected: true,
        authorized: true,
        eligible: true,
    };
    let mut ran2 = false;
    assert!(dev_submit_authorized(&bad_grant, obs, || {
        ran2 = true;
    })
    .is_err());
    assert!(!ran2);
    let source = include_str!("services/antigravity_control/transport.rs");
    let launch = source
        .split("pub(crate) fn launch_dev(")
        .nth(1)
        .and_then(|s| s.split("pub(crate) fn release_owned_barrier").next())
        .unwrap_or("");
    assert!(launch.contains("grant: evidence::LaunchGrant"));
    assert!(!launch.contains("dev_authorized: bool"));
}

#[test]
fn agy_r5_t11_orphan_lost_ownership_retains_permit_until_generation_gone() {
    use crate::services::antigravity_control::transport::{
        park_lost_ownership_deferred_for_test, reap_orphans_for_test, Permit, TEST_LOCK,
    };
    let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // 清理可能残留的孤儿占用。
    let _ = reap_orphans_for_test(|_, _| true);
    // 若此前测试留下占用，释放一次后再获取。
    if let Some(stale) = Permit::take() {
        drop(stale);
    }
    let permit = Permit::take().expect("permit free");
    park_lost_ownership_deferred_for_test(permit, 424242, 1_700_000_000_000_000);
    assert!(
        Permit::take().is_none(),
        "未确认退出（失去等待归属）时不得归还全局客户端并发许可"
    );
    assert_eq!(reap_orphans_for_test(|pid, _| pid != 424242), 0);
    assert!(Permit::take().is_none());
    assert_eq!(
        reap_orphans_for_test(|pid, born| pid == 424242 && born == 1_700_000_000_000_000),
        1
    );
    let again = Permit::take();
    assert!(again.is_some(), "仅在精确出生核实消失后才释放许可");
    drop(again);
}

#[test]
fn agy_r5_t11_macos_echild_is_not_exit_evidence() {
    let src = include_str!("services/antigravity_control/transport/macos.rs");
    assert!(src.contains("R5 C1：ECHILD 表示失去等待归属，不是退出证据"));
    assert!(src.contains("park_lost_ownership"));
    assert!(src.contains("forced_arc"));
    // 不允许再次用登记守卫的 poll_child Ok(true) 在 ECHILD 分支写 confirmed_exit。
    let echid = src
        .split("Err(e) if e.raw_os_error() == Some(libc::ECHILD) =>")
        .nth(1)
        .and_then(|s| s.split("Err(e) => return Err(e),").next())
        .unwrap_or("");
    assert!(!echid.contains("confirmed_exit"));
}
