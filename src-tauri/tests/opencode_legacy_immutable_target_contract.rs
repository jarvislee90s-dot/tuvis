//! 旧路不可变目标契约。仅使用内存数据库及真实迁移、队列 DAO。
use multi_agents_manager_lib::database::{
    dao::{inject_queue, opencode_action_arbitration as arbitration},
    migration, schema,
};
use rusqlite::{params, Connection};

fn target() -> arbitration::LegacyTarget {
    arbitration::LegacyTarget {
        service_id: "service-original".into(),
        runtime_pid: 101,
        runtime_started_at_ms: 1001,
        service_creation: 1002,
        window_pid: 202,
        window_started_at_ms: 2001,
        window_creation: 2002,
        window_boot: Some("boot-original".into()),
        launch_form: "managed".into(),
        topology: "registered".into(),
        directory: "/contract/original".into(),
        project_id: Some("project-original".into()),
        route_state: Some("route-original".into()),
        route_version: Some(7),
    }
}

fn queue() -> arbitration::LegacyEnqueue<'static> {
    arbitration::LegacyEnqueue {
        agent_type: "opencode",
        device_name: "phone",
        content: "contract message",
        enqueued_at: 123,
    }
}

fn assert_target(actual: &arbitration::LegacyTarget, expected: &arbitration::LegacyTarget) {
    assert_eq!(actual.service_id, expected.service_id);
    assert_eq!(actual.runtime_pid, expected.runtime_pid);
    assert_eq!(actual.runtime_started_at_ms, expected.runtime_started_at_ms);
    assert_eq!(actual.service_creation, expected.service_creation);
    assert_eq!(actual.window_pid, expected.window_pid);
    assert_eq!(actual.window_started_at_ms, expected.window_started_at_ms);
    assert_eq!(actual.window_creation, expected.window_creation);
    assert_eq!(actual.window_boot, expected.window_boot);
    assert_eq!(actual.launch_form, expected.launch_form);
    assert_eq!(actual.topology, expected.topology);
    assert_eq!(actual.directory, expected.directory);
    assert_eq!(actual.project_id, expected.project_id);
    assert_eq!(actual.route_state, expected.route_state);
    assert_eq!(actual.route_version, expected.route_version);
}

fn reserve_target(
    conn: &Connection,
    action: &str,
    target: &arbitration::LegacyTarget,
) -> rusqlite::Result<arbitration::Outcome> {
    arbitration::reserve_legacy_with_target(conn, "device", "session", action, &queue(), target)
}

fn queue_id(conn: &Connection, action: &str) -> i64 {
    arbitration::legacy_queue_id(conn, "device", "session", action)
        .unwrap()
        .unwrap()
}

fn old_database() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE inject_queue (
            id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, agent_type TEXT NOT NULL,
            device_id TEXT NOT NULL, device_name TEXT NOT NULL, content TEXT NOT NULL,
            enqueued_at INTEGER NOT NULL, sent_at INTEGER, failed_reason TEXT
        );
        CREATE TABLE opencode_action_arbitration (
            device_id TEXT NOT NULL, session_id TEXT NOT NULL, action_id TEXT NOT NULL,
            channel TEXT NOT NULL CHECK(channel IN ('native','legacy')), payload_hash TEXT,
            state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ('reserved','dispatching','unconfirmed')),
            legacy_queue_id INTEGER, created_at INTEGER NOT NULL,
            PRIMARY KEY(device_id,session_id,action_id)
        );",
    ).unwrap();
    conn
}

fn upgrade(conn: &Connection) {
    schema::init(conn).unwrap();
    migration::migrate(conn).unwrap();
}

#[test]
fn migrated_pending_legacy_without_original_target_is_frozen_and_cannot_dispatch() {
    let conn = old_database();
    conn.execute_batch(
        "INSERT INTO inject_queue VALUES(11,'s','opencode','d','phone','message',1,NULL,NULL);
         INSERT INTO opencode_action_arbitration VALUES('d','s','a','legacy',NULL,'reserved',11,1);",
    ).unwrap();
    upgrade(&conn);
    assert!(!inject_queue::is_dispatchable_conn(&conn, 11).unwrap());
    assert_ne!(
        arbitration::claim_legacy_for_queue(&conn, 11).unwrap(),
        arbitration::QueueClaim::Claimed
    );
    let frozen: Option<String> = conn
        .query_row(
            "SELECT frozen_reason FROM inject_queue WHERE id=11",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(frozen.is_some(), "缺失原目标的旧队列必须冻结");
}

#[test]
fn migrated_sent_legacy_history_remains_sent_without_original_target() {
    let conn = old_database();
    conn.execute_batch(
        "INSERT INTO inject_queue VALUES(12,'s','opencode','d','phone','sent message',1,42,NULL);
         INSERT INTO opencode_action_arbitration VALUES('d','s','a','legacy',NULL,'dispatching',12,1);",
    ).unwrap();
    upgrade(&conn);
    migration::migrate(&conn).unwrap();
    let history: (Option<i64>, Option<String>, String) = conn.query_row(
        "SELECT q.sent_at,q.failed_reason,a.state FROM inject_queue q JOIN opencode_action_arbitration a ON a.legacy_queue_id=q.id WHERE q.id=12", [],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
    ).unwrap();
    assert_eq!(history, (Some(42), None, "submitted".into()));
    assert!(!inject_queue::is_dispatchable_conn(&conn, 12).unwrap());
}

#[test]
fn migration_of_wrong_queue_association_preserves_unrelated_terminal_row() {
    let conn = old_database();
    conn.execute_batch(
        "INSERT INTO inject_queue VALUES(21,'other-session','opencode','other-device','phone','other message',2,99,NULL);
         INSERT INTO opencode_action_arbitration VALUES('d','s','a','legacy',NULL,'dispatching',21,1);",
    ).unwrap();
    upgrade(&conn);
    let row: (String, String, String, Option<i64>, Option<String>) = conn.query_row(
        "SELECT device_id,session_id,content,sent_at,failed_reason FROM inject_queue WHERE id=21", [],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)),
    ).unwrap();
    assert_eq!(
        row,
        (
            "other-device".into(),
            "other-session".into(),
            "other message".into(),
            Some(99),
            None
        )
    );
    assert_ne!(
        arbitration::claim_legacy_for_queue(&conn, 21).unwrap(),
        arbitration::QueueClaim::Claimed
    );
}

#[test]
fn fresh_database_rejects_managed_queue_without_original_target() {
    let conn = Connection::open_in_memory().unwrap();
    upgrade(&conn);
    let inserted = conn.execute_batch(
        "INSERT INTO inject_queue(id,session_id,agent_type,device_id,device_name,content,enqueued_at,action_id,identity_source)
         VALUES(31,'s','opencode','d','phone','message',1,'a','managed');
         INSERT INTO opencode_action_arbitration(device_id,session_id,action_id,channel,state,legacy_queue_id,created_at)
         VALUES('d','s','a','legacy','reserved',31,1);",
    );
    if inserted.is_err() {
        assert!(!inject_queue::is_dispatchable_conn(&conn, 31).unwrap());
        return;
    }
    assert!(!inject_queue::is_dispatchable_conn(&conn, 31).unwrap());
    assert_ne!(
        arbitration::claim_legacy_for_queue(&conn, 31).unwrap(),
        arbitration::QueueClaim::Claimed
    );
}

#[test]
fn target_round_trip_uses_real_queue_primary_key_and_identity() {
    let conn = Connection::open_in_memory().unwrap();
    upgrade(&conn);
    conn.execute("INSERT INTO inject_queue(id,session_id,agent_type,device_id,device_name,content,enqueued_at) VALUES(50,'other','claude','other','phone','earlier',1)", []).unwrap();
    let original = target();
    assert_eq!(
        reserve_target(&conn, "action", &original).unwrap(),
        arbitration::Outcome::Won
    );
    let id = queue_id(&conn, "action");
    assert!(id > 50);
    let key: (i64, String, String, String) = conn.query_row(
        "SELECT queue_id,device_id,session_id,action_id FROM opencode_legacy_targets WHERE queue_id=?1", [id],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
    ).unwrap();
    assert_eq!(
        key,
        (id, "device".into(), "session".into(), "action".into())
    );
    let actual = arbitration::legacy_target_for_queue(&conn, id)
        .unwrap()
        .unwrap();
    assert_target(&actual, &original);
}

#[test]
fn exact_target_replay_does_not_add_or_modify_rows() {
    let conn = Connection::open_in_memory().unwrap();
    upgrade(&conn);
    let original = target();
    assert_eq!(
        reserve_target(&conn, "action", &original).unwrap(),
        arbitration::Outcome::Won
    );
    let id = queue_id(&conn, "action");
    assert_eq!(
        reserve_target(&conn, "action", &original).unwrap(),
        arbitration::Outcome::Existing(arbitration::Channel::Legacy)
    );
    assert_eq!(queue_id(&conn, "action"), id);
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM opencode_legacy_targets", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(count, 1);
    assert_target(
        &arbitration::legacy_target_for_queue(&conn, id)
            .unwrap()
            .unwrap(),
        &original,
    );
}

#[test]
fn different_target_replay_conflicts_and_preserves_original() {
    let conn = Connection::open_in_memory().unwrap();
    upgrade(&conn);
    let original = target();
    assert_eq!(
        reserve_target(&conn, "action", &original).unwrap(),
        arbitration::Outcome::Won
    );
    let id = queue_id(&conn, "action");
    let mut changed = target();
    changed.directory = "/contract/different".into();
    changed.runtime_pid = 999;
    let result = reserve_target(&conn, "action", &changed);
    assert!(
        result.is_err() || matches!(&result, Ok(arbitration::Outcome::PayloadConflict)),
        "不同目标必须拒绝，实际结果: {result:?}"
    );
    assert_eq!(queue_id(&conn, "action"), id);
    assert_target(
        &arbitration::legacy_target_for_queue(&conn, id)
            .unwrap()
            .unwrap(),
        &original,
    );
    let counts: (i64, i64, i64) = conn.query_row(
        "SELECT (SELECT COUNT(*) FROM inject_queue),(SELECT COUNT(*) FROM opencode_action_arbitration),(SELECT COUNT(*) FROM opencode_legacy_targets)", [],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
    ).unwrap();
    assert_eq!(counts, (1, 1, 1));
}

#[test]
fn target_write_failure_rolls_back_queue_and_arbitration() {
    let conn = Connection::open_in_memory().unwrap();
    upgrade(&conn);
    conn.execute_batch("CREATE TEMP TRIGGER fail_target_insert BEFORE INSERT ON main.opencode_legacy_targets BEGIN SELECT RAISE(ABORT,'target write failed'); END;").unwrap();
    assert!(reserve_target(&conn, "action", &target()).is_err());
    let counts: (i64, i64, i64) = conn.query_row(
        "SELECT (SELECT COUNT(*) FROM inject_queue),(SELECT COUNT(*) FROM opencode_action_arbitration),(SELECT COUNT(*) FROM opencode_legacy_targets)", [],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
    ).unwrap();
    assert_eq!(counts, (0, 0, 0));
    conn.execute_batch("DROP TRIGGER temp.fail_target_insert;")
        .unwrap();
    assert_eq!(
        reserve_target(&conn, "action", &target()).unwrap(),
        arbitration::Outcome::Won
    );
}

#[test]
fn target_identity_is_unique_even_for_another_queue_primary_key() {
    let conn = Connection::open_in_memory().unwrap();
    upgrade(&conn);
    assert_eq!(
        reserve_target(&conn, "action", &target()).unwrap(),
        arbitration::Outcome::Won
    );
    let id = queue_id(&conn, "action");
    // 独立检查索引，避免其他约束的失败被误认为三元组唯一约束生效。
    let mut indexes = conn
        .prepare("SELECT name FROM pragma_index_list('opencode_legacy_targets') WHERE \"unique\"=1")
        .unwrap();
    let names: Vec<String> = indexes
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let has_identity_unique = names.iter().any(|name| {
        let mut columns = conn
            .prepare("SELECT name FROM pragma_index_info(?1) ORDER BY seqno")
            .unwrap();
        let values: Vec<String> = columns
            .query_map([name], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        values == ["device_id", "session_id", "action_id"]
    });
    assert!(
        has_identity_unique,
        "必须存在设备、会话、动作三元组唯一索引"
    );
    // 克隆列值，仅更换 queue_id；不同主键不得绕过三元组唯一约束。
    let inserted = conn.execute(
        "INSERT INTO opencode_legacy_targets(queue_id,device_id,session_id,action_id,service_id,runtime_pid,runtime_started_at_ms,service_creation,window_pid,window_started_at_ms,window_creation,window_boot,launch_form,topology,directory,project_id,route_state,route_version) SELECT ?1,device_id,session_id,action_id,service_id,runtime_pid,runtime_started_at_ms,service_creation,window_pid,window_started_at_ms,window_creation,window_boot,launch_form,topology,directory,project_id,route_state,route_version FROM opencode_legacy_targets WHERE queue_id=?2",
        params![id + 100, id],
    );
    assert!(inserted.is_err());
    assert_target(
        &arbitration::legacy_target_for_queue(&conn, id)
            .unwrap()
            .unwrap(),
        &target(),
    );
}

#[test]
fn cross_identity_target_is_rejected_without_changing_adjacent_action() {
    let conn = Connection::open_in_memory().unwrap();
    upgrade(&conn);
    let original = target();
    let mut other = target();
    other.service_id = "service-other".into();
    assert_eq!(
        reserve_target(&conn, "action", &original).unwrap(),
        arbitration::Outcome::Won
    );
    assert_eq!(
        reserve_target(&conn, "other-action", &other).unwrap(),
        arbitration::Outcome::Won
    );
    let id = queue_id(&conn, "action");
    let other_id = queue_id(&conn, "other-action");
    let changed = conn.execute(
        "UPDATE opencode_legacy_targets SET action_id='unrelated-action' WHERE queue_id=?1",
        [id],
    );
    if changed.is_ok() {
        let read = arbitration::legacy_target_for_queue(&conn, id);
        assert!(
            read.is_err() || matches!(read, Ok(None)),
            "错误身份不得返回可信目标"
        );
        assert_ne!(
            arbitration::claim_legacy_for_queue(&conn, id).unwrap(),
            arbitration::QueueClaim::Claimed
        );
    }
    assert_target(
        &arbitration::legacy_target_for_queue(&conn, other_id)
            .unwrap()
            .unwrap(),
        &other,
    );
    assert_eq!(queue_id(&conn, "other-action"), other_id);
}

#[test]
fn target_with_no_route_round_trips_as_proven_absence() {
    let conn = Connection::open_in_memory().unwrap();
    upgrade(&conn);
    let mut original = target();
    original.route_state = None;
    original.route_version = None;
    assert_eq!(
        reserve_target(&conn, "action", &original).unwrap(),
        arbitration::Outcome::Won
    );
    assert_target(
        &arbitration::legacy_target_for_queue(&conn, queue_id(&conn, "action"))
            .unwrap()
            .unwrap(),
        &original,
    );
}

#[test]
fn partial_route_evidence_is_rejected_without_leaving_records() {
    for missing_state in [true, false] {
        let conn = Connection::open_in_memory().unwrap();
        upgrade(&conn);
        let mut invalid = target();
        if missing_state {
            invalid.route_state = None;
        } else {
            invalid.route_version = None;
        }
        assert!(reserve_target(&conn, "action", &invalid).is_err());
        let counts: (i64, i64, i64) = conn.query_row(
            "SELECT (SELECT COUNT(*) FROM inject_queue),(SELECT COUNT(*) FROM opencode_action_arbitration),(SELECT COUNT(*) FROM opencode_legacy_targets)", [],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
        ).unwrap();
        assert_eq!(counts, (0, 0, 0));
    }
}
