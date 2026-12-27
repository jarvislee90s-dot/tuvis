//! AG-P4-R4 WP1 Task 01–03 后端红测试：接管意愿、状态派生与独立修复配置。
//! 全部使用纯内存 SQLite 与临时 home，不触碰全局 `database::connection::DB` 写入。

use super::*;
use crate::monitor::antigravity::statusline::{self, write_config_pretty};
use crate::services::antigravity_remote::CliDiagnosticStatus as D;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};

fn mem_conn() -> rusqlite::Connection {
    let c = rusqlite::Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL)")
        .unwrap();
    c
}

fn settings_path(home: &Path) -> PathBuf {
    statusline::statusline_config_path(home)
}

fn write_settings(home: &Path, doc: &Value) {
    let path = settings_path(home);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_string_pretty(doc).unwrap()).unwrap();
}

fn read_settings(home: &Path) -> Value {
    let raw = fs::read_to_string(settings_path(home)).unwrap();
    serde_json::from_str(&raw).unwrap()
}

/// 创建假 helper 脚本并返回路径。
fn make_helper(home: &Path) -> PathBuf {
    let helper = home.join(".tuvis/bin/tuvis-hook-listener");
    fs::create_dir_all(helper.parent().unwrap()).unwrap();
    fs::write(&helper, b"#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
    }
    helper
}

/// 在临时 home 中把共享档位、托管状态行、Hook 与 listener 都配置完整。
fn setup_complete_config(home: &Path, mode: &str) -> PathBuf {
    let helper = make_helper(home);
    write_settings(home, &json!({ "sharedServer": mode }));
    crate::monitor::hooks::register_antigravity_hooks_in_file(
        &crate::monitor::hooks::antigravity_hooks_config_path(home),
        crate::adapter::antigravity::ANTIGRAVITY_DEFAULT_HOOK_EVENTS,
        &helper,
    )
    .unwrap();
    statusline::install_statusline_in_file(&settings_path(home), &helper, false).unwrap();
    assert_eq!(
        crate::services::antigravity_remote::listener_state(&helper, None),
        "present"
    );
    helper
}

#[test]
fn agy_r4_repro_statusline_missing_auto_start_not_treated_as_takeover_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let helper = make_helper(home);
    // Task 01 现场：shared=auto-start，listener 存在，但 statusLine 缺失、无 hooks.json。
    write_settings(home, &json!({ "sharedServer": "auto-start" }));

    let s = status_full_in(home, &helper, None, None, None, true, None, false);
    assert_eq!(
        s.shared, "auto-start",
        "official sharedServer is auto-start"
    );
    assert!(
        s.shared_enabled,
        "shared_enabled reflects official shared mode"
    );
    assert_eq!(s.shared_mode, "auto-start", "shared_mode mirrors shared");
    assert!(
        !s.takeover_enabled,
        "takeover intent must default to false when statusLine is missing, even with auto-start"
    );
    assert_eq!(
        s.config_integrity, "incomplete",
        "config integrity must be incomplete without managed statusLine"
    );
    assert_eq!(
        takeover_state_label(&s),
        "disabled",
        "state label must be disabled when takeover intent is off"
    );
    assert_ne!(s.send, "dev_test", "unverified window must not be sendable");

    // 用户显式开启接管意愿，但配置仍不完整：开关勾选并提示需要修复。
    let want_on = status_full_in(home, &helper, None, None, None, true, Some(true), false);
    assert!(
        want_on.takeover_enabled,
        "explicit takeover_pref=true must check takeover_enabled"
    );
    assert_eq!(want_on.shared, "auto-start");
    assert_eq!(
        takeover_state_label(&want_on),
        "needsAction",
        "enabled intent with incomplete config must surface needsAction for repair entry"
    );

    // 显式关闭意愿时，即使后续配置补齐也保持未勾选。
    let want_off = status_full_in(home, &helper, None, None, None, true, Some(false), false);
    assert!(!want_off.takeover_enabled);
    assert_eq!(takeover_state_label(&want_off), "disabled");
}

#[test]
fn agy_r4_takeover_state_matrix_covers_all_rows() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let helper = setup_complete_config(home, "auto-start");

    // 1. 用户未启用 Tuvis，官方共享已开启 → 未开启。
    let row1 = status_full_in(home, &helper, None, None, None, true, Some(false), false);
    assert!(!row1.takeover_enabled);
    assert_eq!(row1.config_integrity, "complete");
    assert_eq!(takeover_state_label(&row1), "disabled");

    // 1b. 旧库未写意愿键但配置完整且 owned → 回退规则视为开启。
    let legacy_default = status_full_in(home, &helper, None, None, None, true, None, false);
    assert!(
        legacy_default.takeover_enabled,
        "legacy default rule enables takeover when complete and owned"
    );

    // 2. 已启用，缺少状态行 → 需要修复。
    let broken_home = tempfile::tempdir().unwrap();
    let broken_helper = setup_complete_config(broken_home.path(), "auto-start");
    let mut doc = read_settings(broken_home.path());
    doc.as_object_mut().unwrap().remove("statusLine");
    write_settings(broken_home.path(), &doc);
    let row2 = status_full_in(
        broken_home.path(),
        &broken_helper,
        None,
        None,
        None,
        true,
        Some(true),
        false,
    );
    assert!(row2.takeover_enabled);
    assert_eq!(row2.statusline, "missing");
    assert_eq!(row2.config_integrity, "incomplete");
    assert_eq!(takeover_state_label(&row2), "needsAction");

    // 3. 配置完整，尚未启动 CLI（diag=None）→ 已配置，不是连接失败。
    let row3 = status_full_in(home, &helper, None, None, None, true, Some(true), false);
    assert!(row3.takeover_enabled);
    assert_eq!(row3.config_integrity, "complete");
    assert_eq!(row3.window, "unselected");
    assert_eq!(row3.observer_state, "unobserved");
    assert_eq!(takeover_state_label(&row3), "configured");

    // 4. 新窗已启动，正在取得身份 → 正在连接，观察器尚未产出有效帧。
    let row4 = status_full_in(
        home,
        &helper,
        None,
        Some(D::FrameWaiting),
        None,
        true,
        Some(true),
        false,
    );
    assert_eq!(takeover_state_label(&row4), "connecting");
    assert_eq!(row4.observer_state, "unobserved");

    // 5. 身份核实且完整正文可读取 → 已连接（ready）。
    let row5 = status_full_in(
        home,
        &helper,
        None,
        Some(D::Shared),
        None,
        true,
        Some(true),
        false,
    );
    assert_eq!(takeover_state_label(&row5), "ready");
    assert_eq!(row5.window, "verified");
    assert_eq!(row5.body, "readable");
    assert_eq!(row5.observer_state, "observed");
    assert_eq!(row5.diag_stage, None);

    // 6. 观察器明确失败阶段 → not_running。
    let origin_failed = status_full_in(
        home,
        &helper,
        None,
        Some(D::FrameUnavailable),
        Some("origin_failed"),
        true,
        Some(true),
        false,
    );
    assert_eq!(origin_failed.observer_state, "not_running");
    assert_eq!(origin_failed.diag_stage.as_deref(), Some("origin_failed"));

    let parse_failed = status_full_in(
        home,
        &helper,
        None,
        Some(D::FrameUnavailable),
        Some("parse_failed"),
        true,
        Some(true),
        false,
    );
    assert_eq!(parse_failed.observer_state, "not_running");
    assert_eq!(parse_failed.diag_stage.as_deref(), Some("parse_failed"));

    // 7. 已撤权/关闭接管意愿但窗口观察仍可读 → 开关关闭、label disabled，可信正文保留。
    let revoked = status_full_in(
        home,
        &helper,
        None,
        Some(D::Shared),
        Some("published"),
        true,
        Some(false),
        false,
    );
    assert!(!revoked.takeover_enabled);
    assert_eq!(takeover_state_label(&revoked), "disabled");
    assert_eq!(
        revoked.body, "readable",
        "readable body is preserved when revoked"
    );

    // 已连接 + published 阶段 → observed。
    let published = status_full_in(
        home,
        &helper,
        None,
        Some(D::Shared),
        Some("published"),
        true,
        Some(true),
        false,
    );
    assert_eq!(published.observer_state, "observed");
    assert_eq!(published.diag_stage.as_deref(), Some("published"));

    // 8. 动作等待标记透传。
    let pending = status_full_in(home, &helper, None, None, None, true, Some(true), true);
    assert!(
        pending.action_pending,
        "action_pending must reflect argument"
    );
}

#[test]
fn agy_r4_takeover_intent_persistence_and_grant_gate() {
    let c = mem_conn();
    assert_eq!(TAKEOVER_ENABLED_KEY, "antigravity.takeover.enabled.v1");
    assert_eq!(read_takeover_enabled(&c), None);
    assert!(
        !takeover_enabled_for_grant(&c),
        "unset takeover key must default conservatively false without config derivation"
    );
    assert!(takeover_enabled_effective(&c, Some(true)));

    write_takeover_enabled(&c, true).unwrap();
    assert_eq!(read_takeover_enabled(&c), Some(true));
    assert!(takeover_enabled_for_grant(&c));

    write_takeover_enabled(&c, false).unwrap();
    assert_eq!(read_takeover_enabled(&c), Some(false));
    assert!(!takeover_enabled_for_grant(&c));

    // 开发实测授权本身保持有效，但接管关闭时必须阻断发送资格。
    let grant = DevTestGrant {
        device_key: "dk".into(),
        host_id: "h".into(),
        session_id: "s1".into(),
        enabled: true,
        updated_ms: 1,
        host_wide: false,
    };
    write_dev_grant(&c, &grant).unwrap();
    write_takeover_enabled(&c, false).unwrap();
    assert_eq!(
        dev_grant_allowed_with_takeover(&c, "dk", "h", "s1"),
        dev_authorized(&c, "dk", "h", "s1") && false,
        "explicitly disabled takeover must block dev grant issuance"
    );
    if dev_test_build_allowed() {
        assert!(dev_authorized(&c, "dk", "h", "s1"));
        assert!(
            !dev_grant_allowed_with_takeover(&c, "dk", "h", "s1"),
            "dev grant must not be allowed while takeover is off"
        );
        write_takeover_enabled(&c, true).unwrap();
        assert!(
            dev_grant_allowed_with_takeover(&c, "dk", "h", "s1"),
            "re-enabling takeover restores dev grant without rewriting the grant"
        );
        assert!(dev_authorized(&c, "dk", "h", "s1"));
    }

    // Task 03：修复期间共享配置被外部改动（apply_shared 返回 stale）→ 停止对过期配置写入。
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let helper = make_helper(home);
    write_settings(
        home,
        &json!({ "sharedServer": "off", "userCustomField": "keep-external" }),
    );
    let bytes_before = fs::read(settings_path(home)).unwrap();
    let apply_called = Cell::new(false);
    let res = repair_in_with(
        home,
        &helper,
        false,
        || true,
        true,
        |expected, mode| {
            apply_called.set(true);
            assert_eq!(mode, "auto-start", "enable_if_unset requests auto-start");
            let _ = expected;
            Err("stale")
        },
        |p| p.to_path_buf(),
        write_config_pretty,
        |_, _, _| true,
    );
    assert!(
        apply_called.get(),
        "apply_shared must be called when shared is off"
    );
    assert_eq!(res.shared_outcome, "stale");
    assert_eq!(
        fs::read(settings_path(home)).unwrap(),
        bytes_before,
        "settings.json bytes must stay untouched when shared revision is stale"
    );
}

#[test]
fn agy_r4_repair_auto_start_missing_statusline_no_snapshot_succeeds_idempotently() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let helper = make_helper(home);
    write_settings(
        home,
        &json!({ "sharedServer": "auto-start", "userCustomField": "keep" }),
    );

    // 用 Rc<RefCell<...>> 在 FnOnce 快照闭包多次调用间共享记录。
    let snapshots = RefCell::new(Vec::<(Option<Value>, Value)>::new());
    let snapshots_rc = std::rc::Rc::new(snapshots);
    let snapshots_for_closure = snapshots_rc.clone();

    let call_repair = || {
        let sink = snapshots_for_closure.clone();
        let helper_for_install = helper.clone();
        repair_in_with(
            home,
            &helper,
            false,
            || true,
            true,
            |exp, mode| {
                Ok(SharedView {
                    mode: mode.to_string(),
                    revision: exp.to_string(),
                    owned: true,
                    supported: true,
                })
            },
            move |default_p| {
                let _ = default_p;
                helper_for_install
            },
            write_config_pretty,
            move |_home, before, written| {
                sink.borrow_mut().push((before, written));
                true
            },
        )
    };

    let first = call_repair();
    assert!(first.cli_ok, "cli verification injected true");
    assert_eq!(first.shared, "auto-start");
    assert_eq!(first.shared_outcome, "preserved");
    assert_eq!(first.statusline_state, "managed");
    assert_eq!(first.hook_state, "managed");
    assert_eq!(first.listener, "present");
    assert_eq!(first.config_integrity, "complete");
    assert_eq!(first.statusline_snapshot, "saved");
    assert!(
        first.repaired,
        "repaired must be true when statusline fixed"
    );
    assert_eq!(read_settings(home)["userCustomField"], json!("keep"));

    let hooks_path = crate::monitor::hooks::antigravity_hooks_config_path(home);
    let hooks_first = fs::read_to_string(&hooks_path).unwrap();
    assert!(!hooks_first.contains("PreToolUse"));
    let count_first = hooks_first.matches("tuvis-hook-listener").count();
    assert!(count_first > 0);
    assert_eq!(
        snapshots_rc.borrow().len(),
        1,
        "first repair must save a snapshot once"
    );

    let second = call_repair();
    assert_eq!(second.hook_state, "managed");
    assert_eq!(second.statusline_state, "managed");
    assert_eq!(second.shared_outcome, "preserved");
    assert_eq!(
        second.statusline_snapshot, "none",
        "already-managed statusLine must not overwrite existing snapshot before-image"
    );
    assert_eq!(snapshots_rc.borrow().len(), 1, "snapshot not saved again");
    let hooks_second = fs::read_to_string(&hooks_path).unwrap();
    assert_eq!(
        hooks_second.matches("tuvis-hook-listener").count(),
        count_first,
        "repeated repair must not duplicate hooks"
    );

    let third = call_repair();
    assert!(third.repaired);
    assert_eq!(third.hook_state, "managed");
    let hooks_third = fs::read_to_string(&hooks_path).unwrap();
    assert_eq!(
        hooks_third.matches("tuvis-hook-listener").count(),
        count_first
    );

    // 用户随后手动删掉 statusLine（保留其他字段）→ 再次修复成功。
    let mut doc = read_settings(home);
    doc.as_object_mut().unwrap().remove("statusLine");
    write_settings(home, &doc);
    let fourth = call_repair();
    assert_eq!(fourth.statusline_state, "managed");
    assert_eq!(fourth.config_integrity, "complete");
    assert!(
        fourth.repaired,
        "repair after manual statusLine removal succeeds"
    );
    assert_eq!(read_settings(home)["userCustomField"], json!("keep"));
}

#[test]
fn agy_r4_repair_preserves_attach_and_custom_statusline_and_verifies_cli() {
    // A. shared="attach" 保持不变。
    let dir_a = tempfile::tempdir().unwrap();
    let home_a = dir_a.path();
    let helper_a = make_helper(home_a);
    write_settings(home_a, &json!({ "sharedServer": "attach" }));
    let res_a = repair_in_with(
        home_a,
        &helper_a,
        false,
        || true,
        true,
        |_, _| panic!("apply_shared must not be called when shared is already attach"),
        |p| p.to_path_buf(),
        write_config_pretty,
        |_, _, _| true,
    );
    assert_eq!(res_a.shared, "attach");
    assert_eq!(res_a.shared_outcome, "preserved");
    assert_eq!(read_settings(home_a)["sharedServer"], json!("attach"));

    // B. 自定义 statusLine 不被覆盖，PreToolUse 不注册。
    let dir_b = tempfile::tempdir().unwrap();
    let home_b = dir_b.path();
    let helper_b = make_helper(home_b);
    write_settings(
        home_b,
        &json!({
            "sharedServer": "auto-start",
            "statusLine": { "command": "/usr/bin/custom-sl" }
        }),
    );
    let res_b = repair_in_with(
        home_b,
        &helper_b,
        false,
        || true,
        true,
        |_, _| panic!("apply_shared must not be called when shared is auto-start"),
        |p| p.to_path_buf(),
        write_config_pretty,
        |_, _, _| true,
    );
    assert_eq!(res_b.statusline_state, "userCustom");
    assert_eq!(
        read_settings(home_b)["statusLine"]["command"],
        json!("/usr/bin/custom-sl"),
        "custom statusLine command must not be overwritten"
    );
    let hooks_b = fs::read_to_string(crate::monitor::hooks::antigravity_hooks_config_path(home_b))
        .expect("hooks.json still installed alongside custom statusLine");
    assert!(!hooks_b.contains("PreToolUse"));

    // C. verify_cli=false → 不写任何配置，apply_shared 不调用。
    let dir_c = tempfile::tempdir().unwrap();
    let home_c = dir_c.path();
    let helper_c = make_helper(home_c);
    write_settings(home_c, &json!({ "sharedServer": "off", "keepMe": 1 }));
    let settings_bytes_before = fs::read(settings_path(home_c)).unwrap();
    let apply_called = Cell::new(false);
    let res_c = repair_in_with(
        home_c,
        &helper_c,
        false,
        || false,
        true,
        |_, _| {
            apply_called.set(true);
            Err("unavailable")
        },
        |p| p.to_path_buf(),
        write_config_pretty,
        |_, _, _| panic!("save_snapshot must not run when cli verification fails"),
    );
    assert!(!res_c.cli_ok);
    assert!(!res_c.repaired);
    assert!(
        !apply_called.get(),
        "apply_shared must not be called when verify_cli fails"
    );
    assert_eq!(
        fs::read(settings_path(home_c)).unwrap(),
        settings_bytes_before,
        "settings.json must remain byte-identical when verify_cli fails"
    );
    assert!(
        !crate::monitor::hooks::antigravity_hooks_config_path(home_c).exists(),
        "hooks.json must not be created when verify_cli fails"
    );
}

#[test]
fn agy_r4_restore_non_owned_shared_reports_not_owned_without_restoring() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let helper = make_helper(home);
    write_settings(
        home,
        &json!({ "sharedServer": "auto-start", "userCustomField": "keep" }),
    );
    let res = restore_in_with(
        home,
        &helper,
        || {
            Ok(SharedView {
                mode: "auto-start".into(),
                revision: "rev-user".into(),
                owned: false,
                supported: true,
            })
        },
        |expected| {
            assert_eq!(expected, "rev-user");
            // 模拟 apply_db 对无 journal 的 KeepUserShared 返回：视图原样不动。
            Err("stale")
        },
    );
    assert_eq!(res.shared_outcome, "notOwned");
    assert_eq!(res.shared, "auto-start");
    assert_eq!(read_settings(home)["userCustomField"], json!("keep"));
}

#[test]
fn agy_r4_task01_full_shadow_site_chain_reproduce_repair_and_restore() {
    use std::collections::HashMap;

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let conn = mem_conn();
    let expected_helper = home.join(".tuvis/bin/tuvis-hook-listener");

    // 1. Initial state: Tuvis writes auto-start (file absent → revision "missing"), owned=true.
    let initial = config::apply_test(&conn, home, Some(("missing", "auto-start"))).unwrap();
    assert_eq!(initial.mode, "auto-start");
    assert!(initial.owned, "fresh Tuvis write must own the shared entry");

    // 2. Simulate external edit / revision drift + statusLine missing + listener missing + no snapshot.
    let mut drifted = read_settings(home);
    drifted["userCustomField"] = json!("keep");
    drifted["userNumber"] = json!(42);
    drifted.as_object_mut().unwrap().remove("statusLine");
    write_settings(home, &drifted);
    assert!(
        !expected_helper.exists(),
        "listener must be missing at the reproduced site"
    );
    let (_, drifted_rev) = config::mode_and_revision_in(home).unwrap();
    assert_ne!(
        drifted_rev, initial.revision,
        "external write must change revision"
    );

    // 3. Valid DevTestGrant bound to a test device; legacy DB initially has no takeover intent key.
    let grant = DevTestGrant {
        device_key: "dev-1".into(),
        host_id: "host-1".into(),
        session_id: String::new(),
        enabled: true,
        updated_ms: 1_700_000_000_000,
        host_wide: false,
    };
    write_dev_grant(&conn, &grant).unwrap();
    assert_eq!(read_takeover_enabled(&conn), None);

    let legacy_status = status_full_in(
        home,
        &expected_helper,
        None,
        None,
        None,
        false,
        read_takeover_enabled(&conn),
        false,
    );
    assert!(
        !legacy_status.takeover_enabled,
        "legacy unset intent with incomplete config must fall back to takeover_enabled=false"
    );
    assert_eq!(takeover_state_label(&legacy_status), "disabled");

    write_takeover_enabled(&conn, true).unwrap();
    let pre = status_full_in(
        home,
        &expected_helper,
        None,
        None,
        None,
        false,
        read_takeover_enabled(&conn),
        false,
    );
    assert!(
        pre.takeover_enabled,
        "explicit intent true must check the switch"
    );
    assert_eq!(pre.shared, "auto-start");
    assert_eq!(pre.config_integrity, "incomplete");
    assert_eq!(takeover_state_label(&pre), "needsAction");

    // Isolated snapshot map (never touches global DB).
    let snapshots = RefCell::new(HashMap::<String, String>::new());
    let save_to_map = |helper_path: &Path, before: Option<Value>, written: Value| -> bool {
        let body = json!({
            "helper": helper_path.to_string_lossy(),
            "id": "shadow-test-snapshot-1",
            "before": before,
            "written": written,
        });
        snapshots.borrow_mut().insert(
            snapshot_key(helper_path),
            serde_json::to_string(&body).unwrap(),
        );
        true
    };

    let apply_shared_with = |expected: &str, mode: &str| -> Result<SharedView, &'static str> {
        let target = if mode == "restore" { "restore" } else { mode };
        config::apply_test(&conn, home, Some((expected, target)))
    };
    let install_fake_helper = |p: &Path| -> PathBuf {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b"#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
        }
        p.to_path_buf()
    };

    // 4. First repair.
    let first = repair_in_with(
        home,
        &expected_helper,
        false,
        || true,
        true,
        &apply_shared_with,
        install_fake_helper,
        write_config_pretty,
        &save_to_map,
    );
    assert!(first.cli_ok, "cli_ok must be true");
    assert!(first.repaired, "first repair must succeed: {first:?}");
    assert_eq!(first.config_integrity, "complete");
    assert!(
        matches!(first.statusline_snapshot.as_str(), "saved" | "none"),
        "statusline_snapshot must be saved or none, got {}",
        first.statusline_snapshot
    );
    assert_eq!(first.statusline_snapshot, "saved");
    assert_eq!(first.statusline_state, "managed");
    assert_eq!(first.hook_state, "managed");
    assert_eq!(first.listener, "present");

    let after_first = read_settings(home);
    assert_eq!(after_first["sharedServer"], json!("auto-start"));
    assert_eq!(after_first["userCustomField"], json!("keep"));
    assert_eq!(after_first["userNumber"], json!(42));
    let hooks_first =
        fs::read_to_string(crate::monitor::hooks::antigravity_hooks_config_path(home)).unwrap();
    assert!(!hooks_first.contains("PreToolUse"));

    // 5. Manually remove statusLine again and repair a second time.
    let mut broken = read_settings(home);
    broken.as_object_mut().unwrap().remove("statusLine");
    write_settings(home, &broken);
    let second = repair_in_with(
        home,
        &expected_helper,
        false,
        || true,
        true,
        apply_shared_with,
        |p: &Path| p.to_path_buf(),
        write_config_pretty,
        |_, _, _| true,
    );
    assert!(
        second.repaired,
        "second repair after statusLine removal must succeed"
    );
    assert_eq!(second.config_integrity, "complete");
    assert_eq!(second.statusline_state, "managed");
    let after_second = read_settings(home);
    assert_eq!(after_second["userCustomField"], json!("keep"));
    assert_eq!(after_second["sharedServer"], json!("auto-start"));

    // 6. Restore original configuration via restore_in_with_store with isolated snapshot store.
    let restored = restore_in_with_store(
        home,
        &expected_helper,
        || config::apply_test(&conn, home, None),
        |expected: &str| config::apply_test(&conn, home, Some((expected, "restore"))),
        |key| Ok(snapshots.borrow().get(key).cloned()),
        |key, raw| {
            let mut m = snapshots.borrow_mut();
            if m.get(key).is_some_and(|v| v == raw) {
                m.remove(key);
            }
        },
    );
    assert_eq!(
        restored.shared_outcome, "restored",
        "restore must report restored: {restored:?}"
    );
    assert_eq!(restored.shared, "unset");
    let after_restore = read_settings(home);
    assert_eq!(
        after_restore.get("sharedServer"),
        None,
        "sharedServer must be removed back to original state: {after_restore}"
    );
    assert_eq!(
        after_restore["userCustomField"],
        json!("keep"),
        "user custom fields must survive restore"
    );
    assert_eq!(after_restore["userNumber"], json!(42));
    assert!(
        restored.hook_removed > 0,
        "owned hooks must be removed on restore"
    );

    // 7. Disable takeover + revoke grant in one transaction on the in-memory connection.
    disable_takeover_and_revoke_grant_tx(&conn).unwrap();
    let grant_after = read_dev_grant(&conn).expect("grant row must still exist (cleared)");
    assert!(
        !grant_after.enabled,
        "grant enabled must be false after revoke"
    );
    assert_eq!(read_takeover_enabled(&conn), Some(false));
    assert!(
        !dev_grant_allowed_with_takeover(&conn, "dev-1", "host-1", ""),
        "dev grant must not be allowed after takeover disabled"
    );
}
