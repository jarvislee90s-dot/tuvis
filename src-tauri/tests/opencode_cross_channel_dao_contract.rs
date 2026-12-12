//! OpenCode 跨通道持久仲裁的待接入 DAO 契约。
//!
//! 当前缺少跨 native / legacy 的持久仲裁 DAO。实现后将 `seam` 中的函数接到
//! 真实 DAO、初始化真实 schema，并移除各测试的 ignore；禁止用测试内的模拟仲裁
//! 代替生产实现。每个测试使用独立临时文件，连接只共享该测试的 SQLite 文件。
//! `legacy` 的登记和 inject_queue 写入必须处于同一事务，错误须向调用方传播。
use rusqlite::Connection;
use std::path::Path;
use std::sync::{Arc, Barrier};
use std::time::Duration;
use tempfile::TempDir;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Channel {
    Native,
    Legacy,
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Won,
    Existing(Channel),
    PayloadConflict,
}

#[derive(Debug, PartialEq, Eq)]
enum LegacyState {
    Queued,
    Dispatching,
    Unconfirmed,
}

#[derive(Debug, PartialEq, Eq)]
enum QueueClaim {
    NotManaged,
    Claimed,
    Refused,
}

// 待实现接缝：所有方法必须直接调用生产 DAO；不可在此实现仲裁逻辑。
// reserve 的 identity 是 (device, session, action_id)，重复请求只返回原通道，
// 不再次入队；B2 无 action_id 使用现有入队路径，不产生仲裁登记。
mod seam {
    use super::{Channel, Connection, LegacyState, Outcome, QueueClaim};
    use multi_agents_manager_lib::database::dao::opencode_action_arbitration as arb;

    fn channel(value: Channel) -> arb::Channel {
        match value {
            Channel::Native => arb::Channel::Native,
            Channel::Legacy => arb::Channel::Legacy,
        }
    }

    fn outcome(value: arb::Outcome) -> Outcome {
        match value {
            arb::Outcome::Won => Outcome::Won,
            arb::Outcome::Existing(arb::Channel::Native) => Outcome::Existing(Channel::Native),
            arb::Outcome::Existing(arb::Channel::Legacy) => Outcome::Existing(Channel::Legacy),
            arb::Outcome::PayloadConflict => Outcome::PayloadConflict,
        }
    }

    pub fn init(conn: &Connection) {
        multi_agents_manager_lib::database::schema::init(conn).unwrap();
        multi_agents_manager_lib::database::migration::migrate(conn).unwrap();
    }

    fn legacy_target() -> arb::LegacyTarget {
        arb::LegacyTarget {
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

    pub fn reserve(
        conn: &mut Connection,
        device: &str,
        session: &str,
        id: &str,
        channel: Channel,
    ) -> Result<Outcome, String> {
        let enqueue = arb::LegacyEnqueue {
            agent_type: "opencode",
            device_name: device,
            content: "contract",
            enqueued_at: 1,
        };
        let result = if channel == Channel::Legacy {
            arb::reserve_legacy_with_target(conn, device, session, id, &enqueue, &legacy_target())
        } else {
            arb::reserve(
                conn,
                device,
                session,
                id,
                self::channel(channel),
                None,
                None,
            )
        };
        result.map(outcome).map_err(|error| error.to_string())
    }

    pub fn owner(conn: &Connection, device: &str, session: &str, id: &str) -> Option<Channel> {
        arb::owner(conn, device, session, id).map(|channel| match channel {
            arb::Channel::Native => Channel::Native,
            arb::Channel::Legacy => Channel::Legacy,
        })
    }

    pub fn queue_count(conn: &Connection, device: &str, session: &str) -> usize {
        arb::queue_count(conn, device, session)
    }

    pub fn fail_next_enqueue(conn: &Connection) {
        conn.execute_batch(
            "CREATE TEMP TRIGGER contract_fail_enqueue BEFORE INSERT ON main.inject_queue              BEGIN SELECT RAISE(ABORT, 'contract enqueue failure'); END;",
        )
        .unwrap();
    }

    pub fn clear_enqueue_failure(conn: &Connection) {
        conn.execute_batch("DROP TRIGGER temp.contract_fail_enqueue;")
            .unwrap();
    }

    pub fn fail_claim_update(conn: &Connection) {
        conn.execute_batch(
            "CREATE TEMP TRIGGER contract_fail_claim BEFORE UPDATE ON main.opencode_action_arbitration              BEGIN SELECT RAISE(ABORT, 'contract claim failure'); END;",
        )
        .unwrap();
    }

    pub fn clear_claim_failure(conn: &Connection) {
        conn.execute_batch("DROP TRIGGER temp.contract_fail_claim;")
            .unwrap();
    }

    pub fn legacy_state(conn: &Connection, device: &str, session: &str, id: &str) -> LegacyState {
        match arb::legacy_state(conn, device, session, id).unwrap() {
            Some(arb::LegacyState::Queued) => LegacyState::Queued,
            Some(arb::LegacyState::Dispatching) => LegacyState::Dispatching,
            Some(arb::LegacyState::Unconfirmed) => LegacyState::Unconfirmed,
            Some(other) => panic!("unexpected terminal state: {other:?}"),
            None => panic!("legacy arbitration row missing"),
        }
    }

    pub fn claim_legacy(
        conn: &mut Connection,
        device: &str,
        session: &str,
        id: &str,
    ) -> Result<bool, String> {
        arb::claim_legacy(conn, device, session, id).map_err(|error| error.to_string())
    }

    pub fn claim_for_queue(conn: &mut Connection, queue_id: i64) -> Result<QueueClaim, String> {
        arb::claim_legacy_for_queue(conn, queue_id)
            .map(|claim| match claim {
                arb::QueueClaim::NotManaged => QueueClaim::NotManaged,
                arb::QueueClaim::Claimed => QueueClaim::Claimed,
                arb::QueueClaim::Refused => QueueClaim::Refused,
            })
            .map_err(|error| error.to_string())
    }

    pub fn legacy_queue_id(
        conn: &Connection,
        device: &str,
        session: &str,
        id: &str,
    ) -> Result<Option<i64>, String> {
        arb::legacy_queue_id(conn, device, session, id).map_err(|error| error.to_string())
    }

    pub fn reserve_payload(
        conn: &mut Connection,
        device: &str,
        session: &str,
        id: &str,
        channel: Channel,
        payload: &str,
    ) -> Result<Outcome, String> {
        let enqueue = arb::LegacyEnqueue {
            agent_type: "opencode",
            device_name: device,
            content: payload,
            enqueued_at: 1,
        };
        let result = if channel == Channel::Legacy {
            arb::reserve_legacy_with_target(conn, device, session, id, &enqueue, &legacy_target())
        } else {
            arb::reserve(
                conn,
                device,
                session,
                id,
                self::channel(channel),
                Some(payload),
                None,
            )
        };
        result.map(outcome).map_err(|error| error.to_string())
    }

    pub fn mark_dispatching(conn: &mut Connection, device: &str, session: &str, id: &str) {
        match arb::owner(conn, device, session, id) {
            Some(arb::Channel::Legacy) => {
                assert!(arb::claim_legacy(conn, device, session, id).unwrap())
            }
            _ => arb::mark_dispatching(conn, device, session, id).unwrap(),
        }
    }

    pub fn recover_after_restart(conn: &mut Connection) {
        arb::recover_after_restart(conn).unwrap();
    }

    pub fn enqueue_without_id(
        conn: &mut Connection,
        device: &str,
        session: &str,
    ) -> Result<(), String> {
        arb::enqueue_without_id(conn, device, session, "opencode", device, "b2")
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

fn connect(path: &Path) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.busy_timeout(Duration::from_secs(5)).unwrap();
    conn
}

/// 模拟守卫触发器引入前的存量损坏数据：生产守卫会正确拒绝此类篡改，
/// 夹具需先卸仲裁守卫三触发器（及伴表不可变触发器）才能播种/清理损坏行
/// （测 DAO 对存量坏数据的拒绝面；伴表行清理走 DELETE 目标行，不绕 FK）。
fn drop_arbitration_guards(conn: &Connection) {
    conn.execute_batch(
        "DROP TRIGGER IF EXISTS main.opencode_arbitration_guard_insert;
         DROP TRIGGER IF EXISTS main.opencode_arbitration_no_delete;
         DROP TRIGGER IF EXISTS main.opencode_arbitration_no_identity_update;
         DROP TRIGGER IF EXISTS main.opencode_legacy_targets_no_update;
         DROP TRIGGER IF EXISTS main.opencode_legacy_targets_no_delete;
         DROP TRIGGER IF EXISTS main.opencode_legacy_targets_guard_insert;",
    )
    .unwrap();
}

fn fixture() -> (TempDir, Connection, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("contract.sqlite");
    let first = connect(&path);
    seam::init(&first);
    let second = connect(&path);
    (dir, first, second)
}

fn reserve(conn: &mut Connection, device: &str, channel: Channel) -> Outcome {
    seam::reserve(conn, device, "session", "action", channel).unwrap()
}

#[test]
fn migrated_missing_target_stays_readable_and_repeated_claims_leave_history_unchanged() {
    use multi_agents_manager_lib::database::{
        dao::{inject_queue, opencode_action_arbitration as arbitration},
        migration, schema,
    };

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
        );
        INSERT INTO inject_queue VALUES(13,'s','opencode','d','phone','frozen message',1,NULL,NULL);
        INSERT INTO opencode_action_arbitration VALUES('d','s','a','legacy',NULL,'reserved',13,1);",
    ).unwrap();
    schema::init(&conn).unwrap();
    migration::migrate(&conn).unwrap();
    let snapshot = || -> (String, Option<i64>, Option<String>, Option<String>, String) {
        conn.query_row(
            "SELECT q.content,q.sent_at,q.failed_reason,q.frozen_reason,a.state FROM inject_queue q JOIN opencode_action_arbitration a ON a.legacy_queue_id=q.id WHERE q.id=13",
            [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        ).unwrap()
    };
    let before = snapshot();
    assert_eq!(before.0, "frozen message");
    assert!(before.3.is_some(), "迁移后的缺证记录必须冻结");
    assert!(arbitration::legacy_target_for_queue(&conn, 13)
        .unwrap()
        .is_none());
    for _ in 0..2 {
        assert!(!inject_queue::is_dispatchable_conn(&conn, 13).unwrap());
        assert_ne!(
            arbitration::claim_legacy_for_queue(&conn, 13).unwrap(),
            arbitration::QueueClaim::Claimed
        );
        assert_eq!(snapshot(), before, "只读核对和重复认领不得改变历史或正文");
    }
}

#[test]
fn native_first_prevents_legacy_enqueue() {
    let (_dir, mut a, mut b) = fixture();
    assert_eq!(reserve(&mut a, "device", Channel::Native), Outcome::Won);
    assert_eq!(
        reserve(&mut b, "device", Channel::Legacy),
        Outcome::Existing(Channel::Native)
    );
    assert_eq!(seam::queue_count(&b, "device", "session"), 0);
}

#[test]
fn legacy_first_prevents_native_and_enqueues_once() {
    let (_dir, mut a, mut b) = fixture();
    assert_eq!(reserve(&mut a, "device", Channel::Legacy), Outcome::Won);
    assert_eq!(
        reserve(&mut b, "device", Channel::Native),
        Outcome::Existing(Channel::Legacy)
    );
    assert_eq!(
        reserve(&mut b, "device", Channel::Legacy),
        Outcome::Existing(Channel::Legacy)
    );
    assert_eq!(seam::queue_count(&b, "device", "session"), 1);
}

#[test]
fn queue_claim_uses_actual_queue_row_and_is_one_shot() {
    let (_dir, mut a, _b) = fixture();
    assert_eq!(reserve(&mut a, "device", Channel::Legacy), Outcome::Won);
    let queue_id = seam::legacy_queue_id(&a, "device", "session", "action")
        .unwrap()
        .expect("legacy 行必须记录实际 queue_id");
    assert_eq!(
        seam::claim_for_queue(&mut a, queue_id).unwrap(),
        QueueClaim::Claimed
    );
    assert_eq!(
        seam::claim_for_queue(&mut a, queue_id).unwrap(),
        QueueClaim::Refused,
        "同一实际队列行只允许一次认领"
    );
    assert_eq!(
        seam::claim_for_queue(&mut a, queue_id + 999).unwrap(),
        QueueClaim::Refused,
        "不存在的队列行不能被视为无 ID 兼容行"
    );
    assert_eq!(
        seam::legacy_state(&a, "device", "session", "action"),
        LegacyState::Dispatching
    );
}

#[test]
fn concurrent_channels_have_exactly_one_winner() {
    let (dir, a, b) = fixture();
    let path = dir.path().join("contract.sqlite");
    let barrier = Arc::new(Barrier::new(2));
    let workers: Vec<_> = [(Channel::Native, a), (Channel::Legacy, b)]
        .into_iter()
        .map(|(channel, mut conn)| {
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                (channel, reserve(&mut conn, "device", channel))
            })
        })
        .collect();
    let results: Vec<_> = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect();
    let winners: Vec<_> = results
        .iter()
        .filter(|(_, result)| *result == Outcome::Won)
        .collect();
    assert_eq!(winners.len(), 1, "两连接只能有一个获胜者: {results:?}");
    let winner = winners[0].0;
    assert!(results
        .iter()
        .any(|(channel, result)| *channel != winner && *result == Outcome::Existing(winner)));
    let conn = connect(&path);
    assert_eq!(
        seam::owner(&conn, "device", "session", "action"),
        Some(winner)
    );
    assert_eq!(
        seam::queue_count(&conn, "device", "session"),
        usize::from(winner == Channel::Legacy)
    );
}

#[test]
fn failed_legacy_enqueue_rolls_back_registration() {
    let (_dir, mut a, mut b) = fixture();
    seam::fail_next_enqueue(&a);
    assert!(seam::reserve(&mut a, "device", "session", "action", Channel::Legacy).is_err());
    assert_eq!(seam::owner(&b, "device", "session", "action"), None);
    assert_eq!(seam::queue_count(&b, "device", "session"), 0);
    seam::clear_enqueue_failure(&a);
    assert_eq!(reserve(&mut b, "device", Channel::Native), Outcome::Won);
}

#[test]
fn same_action_id_on_different_devices_is_isolated() {
    let (_dir, mut a, mut b) = fixture();
    assert_eq!(reserve(&mut a, "device-a", Channel::Native), Outcome::Won);
    assert_eq!(seam::owner(&b, "device-b", "session", "action"), None);
    assert_eq!(reserve(&mut b, "device-b", Channel::Legacy), Outcome::Won);
    assert_eq!(
        seam::owner(&a, "device-a", "session", "action"),
        Some(Channel::Native)
    );
    assert_eq!(
        seam::owner(&a, "device-b", "session", "action"),
        Some(Channel::Legacy)
    );
    assert_eq!(seam::queue_count(&a, "device-a", "session"), 0);
    assert_eq!(seam::queue_count(&a, "device-b", "session"), 1);
}

#[test]
fn same_action_id_on_different_sessions_is_isolated() {
    let (_dir, mut a, mut b) = fixture();
    assert_eq!(
        seam::reserve(&mut a, "device", "session-a", "action", Channel::Native).unwrap(),
        Outcome::Won
    );
    assert_eq!(
        seam::reserve(&mut b, "device", "session-b", "action", Channel::Legacy).unwrap(),
        Outcome::Won
    );
    assert_eq!(
        seam::owner(&a, "device", "session-a", "action"),
        Some(Channel::Native)
    );
    assert_eq!(
        seam::owner(&a, "device", "session-b", "action"),
        Some(Channel::Legacy)
    );
    assert_eq!(seam::queue_count(&a, "device", "session-a"), 0);
    assert_eq!(seam::queue_count(&a, "device", "session-b"), 1);
}

#[test]
fn changed_payload_conflicts_without_changing_owner_or_enqueueing() {
    for winner in [Channel::Native, Channel::Legacy] {
        let (_dir, mut a, mut b) = fixture();
        assert_eq!(
            seam::reserve_payload(&mut a, "device", "session", "action", winner, "first").unwrap(),
            Outcome::Won
        );
        for channel in [Channel::Native, Channel::Legacy] {
            assert_eq!(
                seam::reserve_payload(&mut b, "device", "session", "action", channel, "first")
                    .unwrap(),
                Outcome::Existing(winner)
            );
            assert_eq!(
                seam::reserve_payload(&mut b, "device", "session", "action", channel, "different")
                    .unwrap(),
                Outcome::PayloadConflict
            );
        }
        assert_eq!(seam::owner(&b, "device", "session", "action"), Some(winner));
        assert_eq!(
            seam::queue_count(&b, "device", "session"),
            usize::from(winner == Channel::Legacy)
        );
    }
}

#[test]
fn restart_before_legacy_claim_preserves_one_queued_action() {
    let (dir, mut a, b) = fixture();
    assert_eq!(reserve(&mut a, "device", Channel::Legacy), Outcome::Won);
    drop((a, b));
    let mut restarted = connect(&dir.path().join("contract.sqlite"));
    seam::recover_after_restart(&mut restarted);
    assert_eq!(
        seam::legacy_state(&restarted, "device", "session", "action"),
        LegacyState::Queued
    );
    for channel in [Channel::Native, Channel::Legacy] {
        assert_eq!(
            reserve(&mut restarted, "device", channel),
            Outcome::Existing(Channel::Legacy)
        );
    }
    assert_eq!(seam::queue_count(&restarted, "device", "session"), 1);
    assert!(seam::claim_legacy(&mut restarted, "device", "session", "action").unwrap());
    assert!(!seam::claim_legacy(&mut restarted, "device", "session", "action").unwrap());
}

#[test]
fn restart_after_legacy_claim_never_claims_or_enqueues_again() {
    let (dir, mut a, b) = fixture();
    assert_eq!(reserve(&mut a, "device", Channel::Legacy), Outcome::Won);
    assert!(seam::claim_legacy(&mut a, "device", "session", "action").unwrap());
    assert_eq!(
        seam::legacy_state(&a, "device", "session", "action"),
        LegacyState::Dispatching
    );
    drop((a, b));
    let mut restarted = connect(&dir.path().join("contract.sqlite"));
    seam::recover_after_restart(&mut restarted);
    assert_eq!(
        seam::legacy_state(&restarted, "device", "session", "action"),
        LegacyState::Unconfirmed
    );
    assert!(!seam::claim_legacy(&mut restarted, "device", "session", "action").unwrap());
    for channel in [Channel::Native, Channel::Legacy] {
        assert_eq!(
            reserve(&mut restarted, "device", channel),
            Outcome::Existing(Channel::Legacy)
        );
    }
    assert_eq!(seam::queue_count(&restarted, "device", "session"), 1);
}

#[test]
fn failed_claim_rolls_back_all_changes_and_can_be_claimed_once() {
    let (_dir, mut a, mut b) = fixture();
    assert_eq!(reserve(&mut a, "device", Channel::Legacy), Outcome::Won);
    seam::fail_claim_update(&a);
    assert!(seam::claim_legacy(&mut a, "device", "session", "action").is_err());
    assert_eq!(
        seam::legacy_state(&b, "device", "session", "action"),
        LegacyState::Queued
    );
    assert_eq!(
        seam::owner(&b, "device", "session", "action"),
        Some(Channel::Legacy)
    );
    assert_eq!(seam::queue_count(&b, "device", "session"), 1);
    seam::clear_claim_failure(&a);
    assert!(seam::claim_legacy(&mut b, "device", "session", "action").unwrap());
    assert!(!seam::claim_legacy(&mut a, "device", "session", "action").unwrap());
}

#[test]
fn unknown_dispatch_after_restart_cannot_be_replayed_on_either_channel() {
    for winner in [Channel::Native, Channel::Legacy] {
        let (dir, mut a, b) = fixture();
        assert_eq!(reserve(&mut a, "device", winner), Outcome::Won);
        seam::mark_dispatching(&mut a, "device", "session", "action");
        drop((a, b));
        let mut restarted = connect(&dir.path().join("contract.sqlite"));
        seam::recover_after_restart(&mut restarted);
        let before = seam::queue_count(&restarted, "device", "session");
        for channel in [Channel::Native, Channel::Legacy] {
            assert_eq!(
                reserve(&mut restarted, "device", channel),
                Outcome::Existing(winner)
            );
        }
        assert_eq!(seam::queue_count(&restarted, "device", "session"), before);
    }
}

#[test]
fn migrations_preserve_legacy_rows_and_are_idempotent() {
    use multi_agents_manager_lib::database::migration::*;
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE opencode_action_arbitration (device_id TEXT NOT NULL, session_id TEXT NOT NULL, action_id TEXT NOT NULL, channel TEXT NOT NULL CHECK(channel IN ('native','legacy')), payload_hash TEXT, state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ('reserved','dispatching','unconfirmed')), legacy_queue_id INTEGER, created_at INTEGER NOT NULL, PRIMARY KEY(device_id,session_id,action_id)); CREATE INDEX arb_queue_idx ON opencode_action_arbitration(legacy_queue_id); INSERT INTO opencode_action_arbitration VALUES('d','s','a','legacy','hash','reserved',42,1); CREATE TABLE inject_queue(id INTEGER PRIMARY KEY,session_id TEXT NOT NULL,agent_type TEXT NOT NULL,device_id TEXT NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT);").unwrap();
    for _ in 0..2 {
        ensure_opencode_arbitration_terminal_states(&c).unwrap();
        ensure_inject_queue_identity_columns(&c).unwrap();
    }
    let row: (String, i64) = c
        .query_row(
            "SELECT payload_hash,legacy_queue_id FROM opencode_action_arbitration",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(row, ("hash".into(), 42));
    for state in ["sent", "submitted", "cancelled", "unconfirmed"] {
        c.execute("UPDATE opencode_action_arbitration SET state=?1", [state])
            .unwrap();
    }
    c.execute("INSERT INTO inject_queue(id,session_id,agent_type,device_id,device_name,content,enqueued_at) VALUES(1,'s','opencode','d','phone','message',1)", [])
        .unwrap();
    assert_eq!(
        c.query_row("SELECT identity_source FROM inject_queue", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "unknown"
    );
    assert_eq!(
        c.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name='arb_queue_idx'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
}

#[test]
fn queue_identity_requires_known_source_and_matching_owner() {
    use multi_agents_manager_lib::database::dao::opencode_action_arbitration as arb;
    let (_dir, mut c, _) = fixture();
    reserve(&mut c, "device", Channel::Legacy);
    let id = arb::legacy_queue_id(&c, "device", "session", "action")
        .unwrap()
        .unwrap();
    c.execute(
        "UPDATE inject_queue SET action_id='other' WHERE id=?1",
        [id],
    )
    .unwrap();
    assert_eq!(
        arb::claim_legacy_for_queue(&c, id).unwrap(),
        arb::QueueClaim::Refused
    );
    c.execute(
        "UPDATE inject_queue SET action_id='action',identity_source='unknown' WHERE id=?1",
        [id],
    )
    .unwrap();
    assert_eq!(
        arb::claim_legacy_for_queue(&c, id).unwrap(),
        arb::QueueClaim::Refused
    );
    c.execute(
        "UPDATE inject_queue SET identity_source='managed' WHERE id=?1",
        [id],
    )
    .unwrap();
    drop_arbitration_guards(&c);
    c.execute("DELETE FROM main.opencode_legacy_targets", [])
        .unwrap();
    c.execute("DELETE FROM opencode_action_arbitration", [])
        .unwrap();
    assert_eq!(
        arb::claim_legacy_for_queue(&c, id).unwrap(),
        arb::QueueClaim::Refused
    );
    let no_id =
        arb::enqueue_without_id(&c, "device", "session", "opencode", "device", "x").unwrap();
    assert_eq!(
        arb::claim_legacy_for_queue(&c, no_id).unwrap(),
        arb::QueueClaim::NotManaged
    );
    c.execute(
        "UPDATE inject_queue SET action_id='contradiction' WHERE id=?1",
        [no_id],
    )
    .unwrap();
    assert_eq!(
        arb::claim_legacy_for_queue(&c, no_id).unwrap(),
        arb::QueueClaim::Refused
    );
}

#[test]
fn settlement_is_atomic_and_replay_reports_terminal_states() {
    use multi_agents_manager_lib::database::dao::opencode_action_arbitration as arb;
    for (outcome, state, sent, failed) in [
        (arb::LegacySettle::Sent, arb::LegacyState::Sent, true, None),
        (
            arb::LegacySettle::Submitted,
            arb::LegacyState::Submitted,
            true,
            None,
        ),
        (
            arb::LegacySettle::Unknown,
            arb::LegacyState::Unconfirmed,
            false,
            None,
        ),
        (
            arb::LegacySettle::Cancelled,
            arb::LegacyState::Cancelled,
            false,
            Some("legacy_cancelled"),
        ),
    ] {
        let (_dir, mut c, _) = fixture();
        reserve(&mut c, "device", Channel::Legacy);
        let id = arb::legacy_queue_id(&c, "device", "session", "action")
            .unwrap()
            .unwrap();
        assert_eq!(
            arb::claim_legacy_for_queue(&c, id).unwrap(),
            arb::QueueClaim::Claimed
        );
        c.execute_batch("CREATE TEMP TRIGGER fail_settle BEFORE UPDATE ON main.opencode_action_arbitration BEGIN SELECT RAISE(ABORT,'settle failed'); END;").unwrap();
        assert!(arb::settle_legacy_for_queue(&c, id, outcome).is_err());
        assert!(
            multi_agents_manager_lib::database::dao::inject_queue::is_pending_conn(&c, id).unwrap()
        );
        c.execute_batch("DROP TRIGGER temp.fail_settle").unwrap();
        arb::settle_legacy_for_queue(&c, id, outcome).unwrap();
        assert!(arb::settle_legacy_for_queue(&c, id, outcome).is_err());
        let replay = arb::legacy_replay_state(&c, "device", "session", "action")
            .unwrap()
            .unwrap();
        assert_eq!(replay.state, state);
        assert_eq!(replay.queue_id, Some(id));
        assert_eq!(replay.queue_sent, sent);
        assert_eq!(replay.queue_failed_reason.as_deref(), failed);
        if outcome == arb::LegacySettle::Unknown {
            assert_eq!(replay.frozen_reason.as_deref(), Some("legacy_unknown"));
            assert!(
                multi_agents_manager_lib::database::dao::inject_queue::is_pending_conn(&c, id)
                    .unwrap()
            );
            assert!(
                !multi_agents_manager_lib::database::dao::inject_queue::is_dispatchable_conn(
                    &c, id
                )
                .unwrap()
            );
        }
        if outcome == arb::LegacySettle::Cancelled {
            assert_eq!(
                multi_agents_manager_lib::database::dao::inject_queue::get_conn(&c, id)
                    .unwrap()
                    .content,
                ""
            );
        }
    }
}

#[test]
fn restart_freezes_pending_but_not_sent_and_is_idempotent() {
    use multi_agents_manager_lib::database::dao::{
        inject_queue as queue, opencode_action_arbitration as arb,
    };
    let (_dir, mut c, _) = fixture();
    reserve(&mut c, "device", Channel::Legacy);
    let id = arb::legacy_queue_id(&c, "device", "session", "action")
        .unwrap()
        .unwrap();
    arb::claim_legacy_for_queue(&c, id).unwrap();
    assert_eq!(arb::freeze_legacy_after_restart(&c).unwrap(), 1);
    assert_eq!(arb::freeze_legacy_after_restart(&c).unwrap(), 0);
    assert!(queue::is_pending_conn(&c, id).unwrap());
    assert!(!queue::is_dispatchable_conn(&c, id).unwrap());
    let next =
        arb::enqueue_without_id(&c, "device", "session", "opencode", "device", "next").unwrap();
    assert_eq!(
        queue::next_dispatchable_pending_conn(&c, "session")
            .unwrap()
            .unwrap()
            .id,
        next
    );
    // 冻结行仍在待核对账本首位，实际派发只能选择其后的兼容行。
    assert_eq!(queue::pending_for_session_conn(&c, "session")[0].id, id);
    assert_eq!(queue::next_pending_conn(&c, "session").unwrap().id, next);
    assert_eq!(
        arb::legacy_replay_state(&c, "device", "session", "action")
            .unwrap()
            .unwrap()
            .frozen_reason
            .as_deref(),
        Some("legacy_unknown")
    );
    c.execute(
        "UPDATE inject_queue SET sent_at=1, frozen_reason=NULL WHERE id=?1",
        [id],
    )
    .unwrap();
    arb::freeze_legacy_after_restart(&c).unwrap();
    assert_eq!(queue::get_conn(&c, id).unwrap().frozen_reason, None);
}

#[test]
fn cancel_reserved_checks_full_identity_and_dispatch_state() {
    use multi_agents_manager_lib::database::dao::opencode_action_arbitration as arb;
    let (_dir, mut c, _) = fixture();
    reserve(&mut c, "device", Channel::Legacy);
    let id = arb::legacy_queue_id(&c, "device", "session", "action")
        .unwrap()
        .unwrap();
    assert!(!arb::cancel_legacy_reserved_for_queue(&c, "wrong", "session", "action", id).unwrap());
    assert!(
        !arb::cancel_legacy_reserved_for_queue(&c, "device", "session", "action", id + 1).unwrap()
    );
    assert!(arb::cancel_legacy_reserved_for_queue(&c, "device", "session", "action", id).unwrap());
    assert!(!arb::cancel_legacy_reserved_for_queue(&c, "device", "session", "action", id).unwrap());
    assert_eq!(
        arb::legacy_replay_state(&c, "device", "session", "action")
            .unwrap()
            .unwrap()
            .state,
        arb::LegacyState::Cancelled
    );
    seam::reserve(&mut c, "device", "session", "second", Channel::Legacy).unwrap();
    let other = arb::legacy_queue_id(&c, "device", "session", "second")
        .unwrap()
        .unwrap();
    arb::claim_legacy_for_queue(&c, other).unwrap();
    assert!(
        !arb::cancel_legacy_reserved_for_queue(&c, "device", "session", "second", other).unwrap()
    );
}

#[test]
fn migration_rejects_unknown_shapes_and_rolls_back_failed_swap() {
    use multi_agents_manager_lib::database::migration::*;
    for states in [
        "'reserved','dispatching','sent','unconfirmed'",
        "'reserved','dispatching','unconfirmed','extra'",
        "'reserved','dispatching','un confirmed'",
        "'reserved','dispatching','Unconfirmed'",
    ] {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(&format!("CREATE TABLE opencode_action_arbitration(device_id TEXT NOT NULL,session_id TEXT NOT NULL,action_id TEXT NOT NULL,channel TEXT NOT NULL CHECK(channel IN ('native','legacy')),payload_hash TEXT,state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ({states})),legacy_queue_id INTEGER,created_at INTEGER NOT NULL,PRIMARY KEY(device_id,session_id,action_id)); INSERT INTO opencode_action_arbitration VALUES('d','s','a','legacy',NULL,'reserved',NULL,1);")).unwrap();
        assert!(ensure_opencode_arbitration_terminal_states(&c).is_err());
        assert_eq!(
            c.query_row(
                "SELECT COUNT(*) FROM opencode_action_arbitration",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    }
    let extra = Connection::open_in_memory().unwrap();
    extra.execute_batch("CREATE TABLE opencode_action_arbitration(device_id TEXT NOT NULL,session_id TEXT NOT NULL,action_id TEXT NOT NULL,channel TEXT NOT NULL CHECK(channel IN ('native','legacy')),payload_hash TEXT,state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ('reserved','dispatching','unconfirmed')),legacy_queue_id INTEGER,created_at INTEGER NOT NULL,extra TEXT,PRIMARY KEY(device_id,session_id,action_id));").unwrap();
    assert!(ensure_opencode_arbitration_terminal_states(&extra).is_err());
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE inject_queue(id INTEGER PRIMARY KEY)")
        .unwrap();
    assert!(ensure_inject_queue_identity_columns(&c).is_err());
    c.execute_batch("CREATE TABLE opencode_action_arbitration(device_id TEXT NOT NULL,session_id TEXT NOT NULL,action_id TEXT NOT NULL,channel TEXT NOT NULL CHECK(channel IN ('native','legacy')),payload_hash TEXT,state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ('reserved','dispatching','unconfirmed')),legacy_queue_id INTEGER,created_at INTEGER NOT NULL,PRIMARY KEY(device_id,session_id,action_id)); INSERT INTO opencode_action_arbitration VALUES('d','s','a','legacy',NULL,'reserved',NULL,1); PRAGMA foreign_keys=ON; CREATE TABLE dependent(device TEXT,session TEXT,action TEXT, FOREIGN KEY(device,session,action) REFERENCES opencode_action_arbitration(device_id,session_id,action_id)); INSERT INTO dependent VALUES('d','s','a');").unwrap();
    assert!(ensure_opencode_arbitration_terminal_states(&c).is_err());
    assert_eq!(
        c.query_row("SELECT state FROM opencode_action_arbitration", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        "reserved"
    );
}

#[test]
fn migration_accepts_legacy_jumped_column_and_preserves_rows() {
    use multi_agents_manager_lib::database::migration::ensure_inject_queue_identity_columns;

    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE inject_queue(id INTEGER PRIMARY KEY,session_id TEXT NOT NULL,agent_type TEXT NOT NULL,device_id TEXT NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,jumped INTEGER NOT NULL DEFAULT 0,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT); INSERT INTO inject_queue VALUES(42,'s1','opencode','d1','phone','hello',0,11,12,NULL); INSERT INTO inject_queue VALUES(43,'s2','claude','d2','tablet','world',1,21,NULL,'failed'); CREATE INDEX idx_inject_queue_session ON inject_queue(session_id);").unwrap();

    let rows = || {
        let mut statement = c.prepare("SELECT id,session_id,agent_type,device_id,device_name,content,jumped,enqueued_at,sent_at,failed_reason FROM inject_queue ORDER BY id").unwrap();
        let result = statement
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, Option<i64>>(8)?,
                    r.get::<_, Option<String>>(9)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        result
    };
    let original_rows = rows();
    ensure_inject_queue_identity_columns(&c).unwrap();
    assert_eq!(rows(), original_rows);

    let columns = || {
        let mut statement = c.prepare("PRAGMA table_info(inject_queue)").unwrap();
        let result = statement
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        result
    };
    let migrated_columns = columns();
    assert!(migrated_columns.contains(&(
        "jumped".into(),
        "INTEGER".into(),
        1,
        Some("0".into()),
        0
    )));
    for name in [
        "action_id",
        "identity_source",
        "frozen_reason",
        "compat_delivery",
        "dispatch_hold",
    ] {
        assert!(
            migrated_columns.iter().any(|column| column.0 == name),
            "missing {name}"
        );
    }
    let mut statement = c
        .prepare("SELECT identity_source FROM inject_queue ORDER BY id")
        .unwrap();
    let sources = statement
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(sources, vec!["unknown", "unknown"]);
    assert_eq!(c.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_inject_queue_session'", [], |r| r.get::<_, i64>(0)).unwrap(), 1);

    ensure_inject_queue_identity_columns(&c).unwrap();
    assert_eq!(rows(), original_rows);
    assert_eq!(columns(), migrated_columns);
    assert_eq!(
        c.query_row("SELECT COUNT(*) FROM inject_queue", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        2
    );
}

#[test]
fn migration_rejects_jumped_with_wrong_shape() {
    use multi_agents_manager_lib::database::migration::ensure_inject_queue_identity_columns;

    for jumped in ["TEXT", "INTEGER NOT NULL DEFAULT 1", "INTEGER"] {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(&format!("CREATE TABLE inject_queue(id INTEGER PRIMARY KEY,session_id TEXT NOT NULL,agent_type TEXT NOT NULL,device_id TEXT NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,jumped {jumped},enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT);")).unwrap();
        assert!(
            ensure_inject_queue_identity_columns(&c).is_err(),
            "accepted jumped {jumped}"
        );
    }
}

#[test]
fn migration_preserves_full_row_and_maps_previously_sent_to_submitted() {
    use multi_agents_manager_lib::database::migration::*;
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE inject_queue(id INTEGER PRIMARY KEY,session_id TEXT NOT NULL,agent_type TEXT NOT NULL,device_id TEXT NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT); INSERT INTO inject_queue VALUES(42,'s','opencode','d','phone','hello',11,12,NULL); CREATE TABLE opencode_action_arbitration(device_id TEXT NOT NULL,session_id TEXT NOT NULL,action_id TEXT NOT NULL,channel TEXT NOT NULL CHECK(channel IN ('native','legacy')),payload_hash TEXT,state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ('reserved','dispatching','unconfirmed')),legacy_queue_id INTEGER,created_at INTEGER NOT NULL,PRIMARY KEY(device_id,session_id,action_id)); INSERT INTO opencode_action_arbitration VALUES('d','s','a','legacy','hash','dispatching',42,13);").unwrap();
    ensure_inject_queue_identity_columns(&c).unwrap();
    ensure_opencode_arbitration_terminal_states(&c).unwrap();
    ensure_inject_queue_identity_columns(&c).unwrap();
    ensure_opencode_arbitration_terminal_states(&c).unwrap();
    let row: (String,String,String,String,String,String,i64,i64) = c.query_row("SELECT device_id,session_id,action_id,channel,payload_hash,state,legacy_queue_id,created_at FROM opencode_action_arbitration", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?))).unwrap();
    assert_eq!(
        row,
        (
            "d".into(),
            "s".into(),
            "a".into(),
            "legacy".into(),
            "hash".into(),
            "submitted".into(),
            42,
            13
        )
    );
    let queue: (String,String,i64,i64,String) = c.query_row("SELECT device_name,content,enqueued_at,sent_at,identity_source FROM inject_queue WHERE id=42", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).unwrap();
    assert_eq!(
        queue,
        ("phone".into(), "hello".into(), 11, 12, "managed".into())
    );
    let replay =
        multi_agents_manager_lib::database::dao::opencode_action_arbitration::legacy_replay_state(
            &c, "d", "s", "a",
        )
        .unwrap()
        .unwrap();
    assert_eq!(replay.state, multi_agents_manager_lib::database::dao::opencode_action_arbitration::LegacyState::Submitted);
    assert_eq!(replay.queue_id, Some(42));
    assert!(replay.queue_sent);
}

#[test]
fn claim_settle_and_replay_reject_conflicting_associations() {
    use multi_agents_manager_lib::database::dao::{
        inject_queue as q, opencode_action_arbitration as a,
    };
    let (_dir, mut c, _) = fixture();
    reserve(&mut c, "device", Channel::Legacy);
    let id = a::legacy_queue_id(&c, "device", "session", "action")
        .unwrap()
        .unwrap();
    c.execute(
        "UPDATE inject_queue SET identity_source='no_id',action_id=NULL WHERE id=?1",
        [id],
    )
    .unwrap();
    assert_eq!(
        a::claim_legacy_for_queue(&c, id).unwrap(),
        a::QueueClaim::Refused
    );
    c.execute(
        "UPDATE inject_queue SET identity_source='managed',action_id='' WHERE id=?1",
        [id],
    )
    .unwrap();
    assert_eq!(
        a::claim_legacy_for_queue(&c, id).unwrap(),
        a::QueueClaim::Refused
    );
    c.execute(
        "UPDATE inject_queue SET action_id='action' WHERE id=?1",
        [id],
    )
    .unwrap();
    drop_arbitration_guards(&c);
    c.execute("INSERT INTO opencode_action_arbitration VALUES('other','session','other','native',NULL,'reserved',?1,1)", [id]).unwrap();
    assert_eq!(
        a::claim_legacy_for_queue(&c, id).unwrap(),
        a::QueueClaim::Refused
    );
    assert!(!a::cancel_legacy_reserved_for_queue(&c, "device", "session", "action", id).unwrap());
    assert!(a::legacy_replay_state(&c, "device", "session", "action").is_err());
    assert!(a::legacy_state_for_queue(&c, id).is_err());
    c.execute(
        "DELETE FROM opencode_action_arbitration WHERE channel='native'",
        [],
    )
    .unwrap();
    c.execute(
        "UPDATE opencode_action_arbitration SET channel='native' WHERE legacy_queue_id=?1",
        [id],
    )
    .unwrap();
    assert_eq!(
        a::claim_legacy_for_queue(&c, id).unwrap(),
        a::QueueClaim::Refused
    );
    c.execute(
        "UPDATE opencode_action_arbitration SET channel='legacy' WHERE legacy_queue_id=?1",
        [id],
    )
    .unwrap();
    assert_eq!(
        a::claim_legacy_for_queue(&c, id).unwrap(),
        a::QueueClaim::Claimed
    );
    c.execute(
        "UPDATE inject_queue SET device_id='wrong' WHERE id=?1",
        [id],
    )
    .unwrap();
    assert!(a::settle_legacy_for_queue(&c, id, a::LegacySettle::Sent).is_err());
    assert!(a::legacy_replay_state(&c, "device", "session", "action").is_err());
    assert!(q::is_pending_conn(&c, id).unwrap());
    drop_arbitration_guards(&c);
    c.execute(
        "DELETE FROM main.opencode_legacy_targets WHERE queue_id=?1",
        [id],
    )
    .unwrap();
    c.execute("DELETE FROM inject_queue WHERE id=?1", [id])
        .unwrap();
    assert!(a::legacy_replay_state(&c, "device", "session", "action").is_err());
    assert!(a::settle_legacy_for_queue(&c, id, a::LegacySettle::Sent).is_err());
}

#[test]
fn freeze_skips_dangling_or_wrong_owner_without_rolling_back_valid_pairs() {
    use multi_agents_manager_lib::database::dao::{
        inject_queue as q, opencode_action_arbitration as a,
    };
    let (_dir, mut c, _) = fixture();
    reserve(&mut c, "device", Channel::Legacy);
    let id = a::legacy_queue_id(&c, "device", "session", "action")
        .unwrap()
        .unwrap();
    a::claim_legacy_for_queue(&c, id).unwrap();
    seam::reserve(&mut c, "device", "session", "bad", Channel::Legacy).unwrap();
    let bad = a::legacy_queue_id(&c, "device", "session", "bad")
        .unwrap()
        .unwrap();
    a::claim_legacy_for_queue(&c, bad).unwrap();
    c.execute(
        "UPDATE inject_queue SET device_id='other' WHERE id=?1",
        [bad],
    )
    .unwrap();
    drop_arbitration_guards(&c);
    c.execute("INSERT INTO opencode_action_arbitration VALUES('d','s','missing','legacy',NULL,'dispatching',99999,1)",[]).unwrap();
    assert_eq!(a::freeze_legacy_after_restart(&c).unwrap(), 1);
    assert_eq!(
        q::get_conn(&c, id).unwrap().frozen_reason.as_deref(),
        Some("legacy_unknown")
    );
    assert_eq!(q::get_conn(&c, bad).unwrap().frozen_reason, None);
    assert_eq!(
        a::legacy_state(&c, "device", "session", "bad").unwrap(),
        Some(a::LegacyState::Dispatching)
    );
    assert_eq!(q::pending_for_session_conn(&c, "session").len(), 2);
    assert!(!q::is_dispatchable_conn(&c, id).unwrap());
}

#[test]
fn ledger_reservation_rejects_empty_action_and_rolls_back_ignored_writes() {
    use multi_agents_manager_lib::database::dao::opencode_action_arbitration as a;
    for ignored in [
        None,
        Some("inject_queue"),
        Some("opencode_action_arbitration"),
    ] {
        let (_dir, c, _) = fixture();
        let q = a::LegacyEnqueue {
            agent_type: "opencode",
            device_name: "phone",
            content: "hello",
            enqueued_at: 1,
        };
        let ledger = a::LegacyLedger {
            service_id: "service",
            runtime_pid: 1,
            runtime_started_at_ms: 1,
            directory: "dir",
        };
        if let Some(table) = ignored {
            // 两表写入均为 INSERT（队列行先行、仲裁后行），忽略触发器须挂在 INSERT 上
            // 才能真正模拟「写被静默吞掉」；挂 UPDATE 永远不会触发、测不到回滚面。
            let event = "INSERT";
            c.execute_batch(&format!("CREATE TEMP TRIGGER skip_write BEFORE {event} ON main.{table} BEGIN SELECT RAISE(IGNORE); END;")).unwrap();
        }
        let action = if ignored.is_none() { "" } else { "action" };
        assert!(
            a::reserve_legacy_with_ledger(&c, "device", "session", action, &q, &ledger).is_err()
        );
        assert_eq!(
            c.query_row("SELECT COUNT(*) FROM inject_queue", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            c.query_row(
                "SELECT COUNT(*) FROM opencode_action_arbitration",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        assert_eq!(
            c.query_row("SELECT COUNT(*) FROM opencode_native_actions", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}

#[test]
fn mark_dispatching_never_rewinds_terminal_state() {
    use multi_agents_manager_lib::database::dao::opencode_action_arbitration as a;
    let (_dir, mut c, _) = fixture();
    reserve(&mut c, "device", Channel::Native);
    a::mark_dispatching(&c, "device", "session", "action").unwrap();
    assert_eq!(
        c.query_row("SELECT state FROM opencode_action_arbitration", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        "dispatching"
    );
    c.execute(
        "UPDATE opencode_action_arbitration SET state='reserved'",
        [],
    )
    .unwrap();
    c.execute_batch("CREATE TEMP TRIGGER skip_native_dispatch BEFORE UPDATE ON main.opencode_action_arbitration BEGIN SELECT RAISE(IGNORE); END;").unwrap();
    assert!(a::mark_dispatching(&c, "device", "session", "action").is_err());
    assert_eq!(
        c.query_row("SELECT state FROM opencode_action_arbitration", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        "reserved"
    );
    c.execute_batch("DROP TRIGGER temp.skip_native_dispatch")
        .unwrap();
    for state in ["sent", "submitted", "cancelled", "unconfirmed"] {
        c.execute("UPDATE opencode_action_arbitration SET state=?1", [state])
            .unwrap();
        assert!(a::mark_dispatching(&c, "device", "session", "action").is_err());
        assert_eq!(
            c.query_row("SELECT state FROM opencode_action_arbitration", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
            state
        );
    }
}

#[test]
fn settlement_rolls_back_when_either_update_affects_zero_rows() {
    use multi_agents_manager_lib::database::dao::{
        inject_queue as q, opencode_action_arbitration as a,
    };
    for table in ["inject_queue", "opencode_action_arbitration"] {
        let (_dir, mut c, _) = fixture();
        reserve(&mut c, "device", Channel::Legacy);
        let id = a::legacy_queue_id(&c, "device", "session", "action")
            .unwrap()
            .unwrap();
        a::claim_legacy_for_queue(&c, id).unwrap();
        c.execute_batch(&format!("CREATE TEMP TRIGGER skip_update BEFORE UPDATE ON main.{table} BEGIN SELECT RAISE(IGNORE); END;")).unwrap();
        assert!(a::settle_legacy_for_queue(&c, id, a::LegacySettle::Sent).is_err());
        assert!(q::is_pending_conn(&c, id).unwrap());
        assert_eq!(
            a::legacy_state(&c, "device", "session", "action").unwrap(),
            Some(a::LegacyState::Dispatching)
        );
    }
}

#[test]
fn cancellation_rejects_frozen_nonmanaged_and_empty_identity() {
    use multi_agents_manager_lib::database::dao::{
        inject_queue as q, opencode_action_arbitration as a,
    };
    let (_dir, mut c, _) = fixture();
    reserve(&mut c, "device", Channel::Legacy);
    let id = a::legacy_queue_id(&c, "device", "session", "action")
        .unwrap()
        .unwrap();
    assert!(!a::cancel_legacy_reserved_for_queue(&c, "", "session", "action", id).unwrap());
    assert!(!a::cancel_legacy_reserved_for_queue(&c, "device", "", "action", id).unwrap());
    assert!(!a::cancel_legacy_reserved_for_queue(&c, "device", "session", "", id).unwrap());
    c.execute(
        "UPDATE inject_queue SET frozen_reason='legacy_unknown' WHERE id=?1",
        [id],
    )
    .unwrap();
    assert!(!a::cancel_legacy_reserved_for_queue(&c, "device", "session", "action", id).unwrap());
    c.execute(
        "UPDATE inject_queue SET frozen_reason=NULL,identity_source='unknown' WHERE id=?1",
        [id],
    )
    .unwrap();
    assert!(!a::cancel_legacy_reserved_for_queue(&c, "device", "session", "action", id).unwrap());
    c.execute(
        "UPDATE inject_queue SET identity_source='managed' WHERE id=?1",
        [id],
    )
    .unwrap();
    assert!(a::cancel_legacy_reserved_for_queue(&c, "device", "session", "action", id).unwrap());
    assert!(!q::is_pending_conn(&c, id).unwrap());
    assert_eq!(q::get_conn(&c, id).unwrap().content, "");
}

#[test]
fn identity_migration_rejects_invalid_queue_shapes_without_changes() {
    use multi_agents_manager_lib::database::migration::ensure_inject_queue_identity_columns;
    for (id, device, identity) in [
        (
            "INTEGER",
            "TEXT NOT NULL",
            "TEXT NOT NULL DEFAULT 'unknown'",
        ),
        (
            "INTEGER PRIMARY KEY",
            "BLOB NOT NULL",
            "TEXT NOT NULL DEFAULT 'unknown'",
        ),
        (
            "INTEGER PRIMARY KEY",
            "TEXT NOT NULL",
            "TEXT DEFAULT 'unknown'",
        ),
        (
            "INTEGER PRIMARY KEY",
            "TEXT NOT NULL",
            "TEXT NOT NULL DEFAULT 'managed'",
        ),
    ] {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(&format!("CREATE TABLE inject_queue(id {id},session_id TEXT NOT NULL,agent_type TEXT NOT NULL,device_id {device},device_name TEXT NOT NULL,content TEXT NOT NULL,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT,action_id TEXT,identity_source {identity},frozen_reason TEXT); INSERT INTO inject_queue VALUES(1,'s','opencode','d','p','x',1,NULL,NULL,NULL,'unknown',NULL);")).unwrap();
        assert!(ensure_inject_queue_identity_columns(&c).is_err());
        assert_eq!(
            c.query_row("SELECT COUNT(*) FROM inject_queue", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
    }
    for (action, frozen) in [("TEXT NOT NULL", "TEXT"), ("TEXT", "TEXT NOT NULL")] {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(&format!("CREATE TABLE inject_queue(id INTEGER PRIMARY KEY,session_id TEXT NOT NULL,agent_type TEXT NOT NULL,device_id TEXT NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT,action_id {action},identity_source TEXT NOT NULL DEFAULT 'unknown',frozen_reason {frozen});")).unwrap();
        assert!(ensure_inject_queue_identity_columns(&c).is_err());
    }
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE VIEW inject_queue AS SELECT 1 AS id")
        .unwrap();
    assert!(ensure_inject_queue_identity_columns(&c).is_err());
}

#[test]
fn queue_migration_requires_rowid_alias_and_handles_missing_table() {
    use multi_agents_manager_lib::database::migration::{
        ensure_inject_queue_identity_columns, migrate,
    };
    let bare = Connection::open_in_memory().unwrap();
    ensure_inject_queue_identity_columns(&bare).unwrap();
    migrate(&bare).unwrap();
    assert_eq!(
        bare.query_row(
            "SELECT COUNT(*) FROM main.sqlite_master WHERE type='table' AND name='inject_queue'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE inject_queue(id INTEGER PRIMARY KEY DESC,session_id TEXT NOT NULL,agent_type TEXT NOT NULL,device_id TEXT NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT); INSERT INTO inject_queue VALUES(3,'s','opencode','d','p','x',1,NULL,NULL);").unwrap();
    assert!(ensure_inject_queue_identity_columns(&c).is_err());
    assert_eq!(
        c.query_row("SELECT id FROM main.inject_queue", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        3
    );
    assert_eq!(
        c.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('inject_queue','main') WHERE name='action_id'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    let mixed = Connection::open_in_memory().unwrap();
    mixed.execute_batch("CREATE TABLE inject_queue(id INTEGER PRIMARY KEY,session_id TEXT NOT NULL,agent_type TEXT NOT NULL,device_id TEXT NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT,identity_source TEXT);").unwrap();
    assert!(ensure_inject_queue_identity_columns(&mixed).is_err());
    assert_eq!(mixed.query_row("SELECT COUNT(*) FROM pragma_table_info('inject_queue','main') WHERE name='action_id'",[],|r|r.get::<_,i64>(0)).unwrap(),0);
}

#[test]
fn main_foreign_keys_cannot_be_hidden_by_temp_tables() {
    use multi_agents_manager_lib::database::migration::ensure_opencode_arbitration_terminal_states;
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("PRAGMA foreign_keys=ON; CREATE TABLE main.inject_queue(id INTEGER PRIMARY KEY,session_id TEXT NOT NULL,agent_type TEXT NOT NULL,device_id TEXT NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT); CREATE TABLE main.opencode_action_arbitration(device_id TEXT NOT NULL,session_id TEXT NOT NULL,action_id TEXT NOT NULL,channel TEXT NOT NULL CHECK(channel IN ('native','legacy')),payload_hash TEXT,state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ('reserved','dispatching','unconfirmed')),legacy_queue_id INTEGER,created_at INTEGER NOT NULL,PRIMARY KEY(device_id,session_id,action_id)); INSERT INTO main.opencode_action_arbitration VALUES('d','s','a','legacy',NULL,'reserved',NULL,1); CREATE TABLE main.child(device TEXT,session TEXT,action TEXT, FOREIGN KEY(device,session,action) REFERENCES opencode_action_arbitration(device_id,session_id,action_id) ON DELETE CASCADE); INSERT INTO main.child VALUES('d','s','a'); CREATE TEMP TABLE child(x INTEGER); CREATE TEMP TABLE inject_queue(x INTEGER); CREATE TEMP TABLE opencode_action_arbitration(x INTEGER);").unwrap();
    assert!(ensure_opencode_arbitration_terminal_states(&c).is_err());
    assert_eq!(
        c.query_row("SELECT COUNT(*) FROM main.child", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        c.query_row(
            "SELECT COUNT(*) FROM main.opencode_action_arbitration",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
}

#[test]
fn migration_after_copy_write_failure_rolls_back_all_changes() {
    use multi_agents_manager_lib::database::migration::ensure_opencode_arbitration_terminal_states;
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE inject_queue(id INTEGER PRIMARY KEY,session_id TEXT NOT NULL,agent_type TEXT NOT NULL,device_id TEXT NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT); INSERT INTO inject_queue VALUES(42,'s','opencode','d','phone','hello',11,12,NULL); CREATE TABLE opencode_action_arbitration(device_id TEXT NOT NULL,session_id TEXT NOT NULL,action_id TEXT NOT NULL,channel TEXT NOT NULL CHECK(channel IN ('native','legacy')),payload_hash TEXT,state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ('reserved','dispatching','unconfirmed')),legacy_queue_id INTEGER,created_at INTEGER NOT NULL,PRIMARY KEY(device_id,session_id,action_id)); INSERT INTO opencode_action_arbitration VALUES('d','s','a','legacy','hash','dispatching',42,13); CREATE TEMP TRIGGER fail_queue BEFORE UPDATE ON main.inject_queue BEGIN SELECT RAISE(ABORT,'migration update failed'); END;").unwrap();
    let err = ensure_opencode_arbitration_terminal_states(&c)
        .unwrap_err()
        .to_string();
    assert!(err.contains("migration update failed"), "{err}");
    assert_eq!(
        c.query_row(
            "SELECT state FROM main.opencode_action_arbitration",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "dispatching"
    );
    assert_eq!(
        c.query_row("SELECT content FROM main.inject_queue", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "hello"
    );
    assert_eq!(
        c.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('inject_queue','main') WHERE name='action_id'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        c.query_row(
            "SELECT COUNT(*) FROM main.sqlite_master WHERE name='opencode_action_arbitration_new'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}

#[test]
fn migration_preserves_case_variant_indexes_and_rejects_case_variant_triggers() {
    use multi_agents_manager_lib::database::migration::ensure_opencode_arbitration_terminal_states;
    for with_trigger in [false, true] {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE InJeCt_QuEuE(id INTEGER PRIMARY KEY,session_id TEXT NOT NULL,agent_type TEXT NOT NULL,device_id TEXT NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT); CREATE TABLE OpEnCoDe_Action_Arbitration(device_id TEXT NOT NULL,session_id TEXT NOT NULL,action_id TEXT NOT NULL,channel TEXT NOT NULL CHECK(channel IN ('native','legacy')),payload_hash TEXT,state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ('reserved','dispatching','unconfirmed')),legacy_queue_id INTEGER,created_at INTEGER NOT NULL,PRIMARY KEY(device_id,session_id,action_id)); CREATE INDEX case_queue_idx ON OpEnCoDe_Action_Arbitration(legacy_queue_id); INSERT INTO OpEnCoDe_Action_Arbitration VALUES('d','s','a','legacy','hash','reserved',NULL,1);").unwrap();
        if with_trigger {
            c.execute_batch("CREATE TRIGGER case_trigger AFTER UPDATE ON opencode_action_arbitration BEGIN SELECT 1; END;").unwrap();
        }
        let result = ensure_opencode_arbitration_terminal_states(&c);
        if with_trigger {
            assert!(result.is_err());
            assert_eq!(c.query_row("SELECT COUNT(*) FROM main.sqlite_master WHERE type='table' AND name='OpEnCoDe_Action_Arbitration'", [], |r| r.get::<_,i64>(0)).unwrap(), 1);
            assert_eq!(
                c.query_row(
                    "SELECT state FROM main.OpEnCoDe_Action_Arbitration",
                    [],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
                "reserved"
            );
            assert_eq!(c.query_row("SELECT COUNT(*) FROM main.sqlite_master WHERE type='trigger' AND name='case_trigger'", [], |r| r.get::<_,i64>(0)).unwrap(), 1);
            assert_eq!(c.query_row("SELECT COUNT(*) FROM pragma_table_info('InJeCt_QuEuE','main') WHERE name='action_id'", [], |r| r.get::<_,i64>(0)).unwrap(), 0);
        } else {
            result.unwrap();
            assert_eq!(c.query_row("SELECT COUNT(*) FROM main.sqlite_master WHERE type='index' AND name='case_queue_idx'", [], |r| r.get::<_,i64>(0)).unwrap(), 1);
            c.execute(
                "UPDATE main.opencode_action_arbitration SET state='submitted'",
                [],
            )
            .unwrap();
        }
        assert_eq!(
            c.query_row(
                "SELECT COUNT(*) FROM main.opencode_action_arbitration",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    }
}

#[test]
fn queue_migration_rejects_unrecognized_columns_without_changes() {
    use multi_agents_manager_lib::database::migration::ensure_inject_queue_identity_columns;
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE inject_queue(id INTEGER PRIMARY KEY,session_id TEXT NOT NULL,agent_type TEXT NOT NULL,device_id TEXT NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT,extra TEXT NOT NULL); INSERT INTO inject_queue VALUES(7,'s','opencode','d','phone','hello',1,NULL,NULL,'retained');").unwrap();
    let before: String = c
        .query_row(
            "SELECT sql FROM main.sqlite_master WHERE name='inject_queue'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(ensure_inject_queue_identity_columns(&c).is_err());
    let after: String = c
        .query_row(
            "SELECT sql FROM main.sqlite_master WHERE name='inject_queue'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(before, after);
    assert_eq!(
        c.query_row("SELECT extra FROM inject_queue WHERE id=7", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "retained"
    );
    assert_eq!(
        c.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('inject_queue','main') WHERE name='action_id'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}

#[test]
fn migration_rejects_incoming_cascade_without_deleting_children() {
    use multi_agents_manager_lib::database::migration::ensure_opencode_arbitration_terminal_states;
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("PRAGMA foreign_keys=ON; CREATE TABLE inject_queue(id INTEGER PRIMARY KEY,session_id TEXT NOT NULL,agent_type TEXT NOT NULL,device_id TEXT NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT); CREATE TABLE opencode_action_arbitration(device_id TEXT NOT NULL,session_id TEXT NOT NULL,action_id TEXT NOT NULL,channel TEXT NOT NULL CHECK(channel IN ('native','legacy')),payload_hash TEXT,state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ('reserved','dispatching','unconfirmed')),legacy_queue_id INTEGER,created_at INTEGER NOT NULL,PRIMARY KEY(device_id,session_id,action_id)); INSERT INTO opencode_action_arbitration VALUES('d','s','a','legacy',NULL,'reserved',NULL,1); CREATE TABLE child(device TEXT,session TEXT,action TEXT,FOREIGN KEY(device,session,action) REFERENCES opencode_action_arbitration(device_id,session_id,action_id) ON DELETE CASCADE); INSERT INTO child VALUES('d','s','a');").unwrap();
    assert!(ensure_opencode_arbitration_terminal_states(&c).is_err());
    assert_eq!(
        c.query_row("SELECT COUNT(*) FROM child", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        c.query_row(
            "SELECT COUNT(*) FROM opencode_action_arbitration",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    assert_eq!(
        c.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('inject_queue') WHERE name='action_id'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}

#[test]
fn migration_keeps_conflicting_sent_association_unknown() {
    use multi_agents_manager_lib::database::{
        dao::opencode_action_arbitration as a,
        migration::ensure_opencode_arbitration_terminal_states,
    };
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE inject_queue(id INTEGER PRIMARY KEY,session_id TEXT NOT NULL,agent_type TEXT NOT NULL,device_id TEXT NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT); INSERT INTO inject_queue VALUES(42,'s','opencode','d','phone','hello',11,12,NULL); CREATE TABLE opencode_action_arbitration(device_id TEXT NOT NULL,session_id TEXT NOT NULL,action_id TEXT NOT NULL,channel TEXT NOT NULL CHECK(channel IN ('native','legacy')),payload_hash TEXT,state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ('reserved','dispatching','unconfirmed')),legacy_queue_id INTEGER,created_at INTEGER NOT NULL,PRIMARY KEY(device_id,session_id,action_id)); INSERT INTO opencode_action_arbitration VALUES('d','s','a','legacy',NULL,'dispatching',42,1),('d','s','b','native',NULL,'reserved',42,2);").unwrap();
    ensure_opencode_arbitration_terminal_states(&c).unwrap();
    let row: (String, Option<String>) = c
        .query_row(
            "SELECT identity_source,action_id FROM inject_queue WHERE id=42",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(row, ("unknown".into(), None));
    assert_eq!(
        a::legacy_state(&c, "d", "s", "a").unwrap(),
        Some(a::LegacyState::Dispatching)
    );
    assert!(a::legacy_replay_state(&c, "d", "s", "a").is_err());
}

#[test]
fn freeze_skips_noninteger_pointer_and_preserves_sent_dispatching() {
    use multi_agents_manager_lib::database::dao::{
        inject_queue as q, opencode_action_arbitration as a,
    };
    let (_dir, mut c, _) = fixture();
    reserve(&mut c, "device", Channel::Legacy);
    let good = a::legacy_queue_id(&c, "device", "session", "action")
        .unwrap()
        .unwrap();
    a::claim_legacy_for_queue(&c, good).unwrap();
    seam::reserve(&mut c, "device", "session", "sent", Channel::Legacy).unwrap();
    let sent = a::legacy_queue_id(&c, "device", "session", "sent")
        .unwrap()
        .unwrap();
    a::claim_legacy_for_queue(&c, sent).unwrap();
    c.execute("UPDATE inject_queue SET sent_at=42 WHERE id=?1", [sent])
        .unwrap();
    drop_arbitration_guards(&c);
    c.execute("INSERT INTO opencode_action_arbitration VALUES('d','s','bad','legacy',NULL,'dispatching','not-an-id',1)",[]).unwrap();
    c.execute("INSERT INTO opencode_action_arbitration VALUES('d','s','bad-utf8','legacy',NULL,'dispatching',CAST(x'80ff' AS TEXT),1)",[]).unwrap();
    assert_eq!(a::freeze_legacy_after_restart(&c).unwrap(), 1);
    assert_eq!(
        q::get_conn(&c, good).unwrap().frozen_reason.as_deref(),
        Some("legacy_unknown")
    );
    assert_eq!(q::get_conn(&c, sent).unwrap().frozen_reason, None);
    assert_eq!(
        a::legacy_state(&c, "device", "session", "sent").unwrap(),
        Some(a::LegacyState::Dispatching)
    );
}

#[test]
fn ignored_insert_never_reports_success_or_reuses_id() {
    use multi_agents_manager_lib::database::dao::opencode_action_arbitration as a;
    for target in [
        "opencode_action_arbitration",
        "opencode_native_actions",
        "inject_queue",
    ] {
        let (_dir, c, _) = fixture();
        c.execute_batch(&format!("CREATE TEMP TRIGGER skip_insert BEFORE INSERT ON main.{target} BEGIN SELECT RAISE(IGNORE); END;")).unwrap();
        let q = a::LegacyEnqueue {
            agent_type: "opencode",
            device_name: "p",
            content: "x",
            enqueued_at: 1,
        };
        let ledger = a::LegacyLedger {
            service_id: "svc",
            runtime_pid: 1,
            runtime_started_at_ms: 1,
            directory: "d",
        };
        if target == "opencode_action_arbitration" {
            assert!(a::reserve(&c, "d", "s", "a", a::Channel::Native, None, None).is_err());
            assert!(a::reserve_legacy_with_ledger(&c, "d", "s", "a", &q, &ledger).is_err());
        } else if target == "opencode_native_actions" {
            assert_eq!(
                a::reserve_legacy_with_ledger(&c, "d", "s", "a", &q, &ledger).unwrap(),
                a::Outcome::Won
            );
            assert_eq!(
                c.query_row("SELECT COUNT(*) FROM opencode_native_actions", [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                0
            );
            assert_eq!(
                c.query_row("SELECT COUNT(*) FROM inject_queue", [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                1
            );
            assert_eq!(
                c.query_row(
                    "SELECT COUNT(*) FROM opencode_action_arbitration",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
                1
            );
            continue;
        } else {
            assert!(a::enqueue_without_id(&c, "d", "s", "opencode", "p", "x").is_err());
        }
        for table in [
            "inject_queue",
            "opencode_action_arbitration",
            "opencode_native_actions",
        ] {
            assert_eq!(
                c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                0
            );
        }
    }
}

#[test]
fn legacy_production_reservation_isolated_by_device_and_session() {
    use multi_agents_manager_lib::database::dao::opencode_action_arbitration as a;
    let (_dir, c, _) = fixture();
    let q = a::LegacyEnqueue {
        agent_type: "opencode",
        device_name: "phone",
        content: "hello",
        enqueued_at: 1,
    };
    let ledger = a::LegacyLedger {
        service_id: "svc",
        runtime_pid: 1,
        runtime_started_at_ms: 1,
        directory: "dir",
    };
    c.execute("INSERT INTO opencode_native_actions(action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,reason_code,created_at,updated_at) VALUES('shared','other','else','svc',1,1,'dir','send','hash','not_sent','fixture',1,1)",[]).unwrap();
    assert_eq!(
        a::reserve_legacy_with_ledger(&c, "other", "else", "shared", &q, &ledger).unwrap(),
        a::Outcome::Existing(a::Channel::Native)
    );
    assert_eq!(a::queue_count(&c, "other", "else"), 0);
    for (device, session) in [
        ("Other", "else"),
        ("other", "Else"),
        ("d1", "s1"),
        ("d2", "s1"),
        ("d1", "s2"),
    ] {
        assert_eq!(
            a::reserve_legacy_with_ledger(&c, device, session, "shared", &q, &ledger).unwrap(),
            a::Outcome::Won
        );
        assert_eq!(
            a::reserve(
                &c,
                device,
                session,
                "shared",
                a::Channel::Native,
                None,
                None
            )
            .unwrap(),
            a::Outcome::Existing(a::Channel::Legacy)
        );
    }
    assert_eq!(
        c.query_row("SELECT COUNT(*) FROM inject_queue", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        5
    );
    assert_eq!(
        c.query_row(
            "SELECT COUNT(*) FROM opencode_native_actions WHERE action_id='shared'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
}

#[test]
fn legacy_association_rejects_other_agent_and_incoherent_replay() {
    use multi_agents_manager_lib::database::dao::opencode_action_arbitration as a;
    let (_dir, mut c, _) = fixture();
    reserve(&mut c, "device", Channel::Legacy);
    let id = a::legacy_queue_id(&c, "device", "session", "action")
        .unwrap()
        .unwrap();
    c.execute(
        "UPDATE inject_queue SET agent_type='claude' WHERE id=?1",
        [id],
    )
    .unwrap();
    assert_eq!(
        a::claim_legacy_for_queue(&c, id).unwrap(),
        a::QueueClaim::Refused
    );
    assert!(a::legacy_state_for_queue(&c, id).is_err());
    assert!(a::legacy_replay_state(&c, "device", "session", "action").is_err());
    assert!(!a::cancel_legacy_reserved_for_queue(&c, "device", "session", "action", id).unwrap());
    c.execute(
        "UPDATE inject_queue SET agent_type='opencode' WHERE id=?1",
        [id],
    )
    .unwrap();
    assert_eq!(
        a::claim_legacy_for_queue(&c, id).unwrap(),
        a::QueueClaim::Claimed
    );
    c.execute(
        "UPDATE inject_queue SET agent_type='codex' WHERE id=?1",
        [id],
    )
    .unwrap();
    assert!(a::settle_legacy_for_queue(&c, id, a::LegacySettle::Sent).is_err());
    assert_eq!(a::freeze_legacy_after_restart(&c).unwrap(), 0);
    c.execute(
        "UPDATE inject_queue SET agent_type='opencode' WHERE id=?1",
        [id],
    )
    .unwrap();
    for (state, sent, failed) in [
        ("sent", None, None),
        ("submitted", None, None),
        ("cancelled", Some(1), Some("legacy_cancelled")),
        ("dispatching", Some(1), None),
        ("sent", Some(1), Some("failure")),
    ] {
        c.execute(
            "UPDATE opencode_action_arbitration SET state=?1 WHERE legacy_queue_id=?2",
            rusqlite::params![state, id],
        )
        .unwrap();
        c.execute(
            "UPDATE inject_queue SET sent_at=?1,failed_reason=?2 WHERE id=?3",
            rusqlite::params![sent, failed, id],
        )
        .unwrap();
        assert!(a::legacy_replay_state(&c, "device", "session", "action").is_err());
        assert!(a::legacy_state_for_queue(&c, id).is_err());
    }
    assert!(a::legacy_replay_state(&c, "device", "session", "").is_err());
}

#[test]
fn migration_rejects_nocase_identity_and_noninteger_sent_evidence() {
    use multi_agents_manager_lib::database::migration::ensure_opencode_arbitration_terminal_states;
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE inject_queue(id INTEGER PRIMARY KEY,session_id TEXT COLLATE NOCASE NOT NULL,agent_type TEXT COLLATE NOCASE NOT NULL,device_id TEXT COLLATE NOCASE NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT); INSERT INTO inject_queue VALUES(1,'s','opencode','D','p','x',1,1,NULL),(2,'S','opencode','d','p','x',1,1,NULL),(3,'s','OpenCode','d','p','x',1,1,NULL),(4,'s','opencode','d','p','x',1,'not-an-integer',NULL); CREATE TABLE opencode_action_arbitration(device_id TEXT NOT NULL,session_id TEXT NOT NULL,action_id TEXT NOT NULL,channel TEXT NOT NULL CHECK(channel IN ('native','legacy')),payload_hash TEXT,state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ('reserved','dispatching','unconfirmed')),legacy_queue_id INTEGER,created_at INTEGER NOT NULL,PRIMARY KEY(device_id,session_id,action_id)); INSERT INTO opencode_action_arbitration VALUES('d','s','a1','legacy',NULL,'dispatching',1,1),('d','s','a2','legacy',NULL,'dispatching',2,1),('d','s','a3','legacy',NULL,'dispatching',3,1),('d','s','a4','legacy',NULL,'dispatching',4,1);").unwrap();
    ensure_opencode_arbitration_terminal_states(&c).unwrap();
    assert_eq!(c.query_row("SELECT COUNT(*) FROM inject_queue WHERE identity_source='unknown' AND action_id IS NULL",[],|r|r.get::<_,i64>(0)).unwrap(),4);
    assert_eq!(
        c.query_row(
            "SELECT COUNT(*) FROM opencode_action_arbitration WHERE state='dispatching'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        4
    );
}

#[test]
fn queue_insert_ignore_and_nonpositive_ids_do_not_create_rows() {
    use multi_agents_manager_lib::database::dao::{
        inject_queue as q, opencode_action_arbitration as a,
    };
    let (_dir, c, _) = fixture();
    let old = q::enqueue_conn(&c, "s", "claude", "d", "p", "one", 1);
    c.execute_batch("CREATE TEMP TRIGGER skip_queue BEFORE INSERT ON main.inject_queue BEGIN SELECT RAISE(IGNORE); END;").unwrap();
    assert_eq!(q::enqueue_conn(&c, "s", "claude", "d", "p", "two", 2), 0);
    assert_eq!(q::get_conn(&c, old).unwrap().content, "one");
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE inject_queue(id INTEGER PRIMARY KEY,session_id TEXT NOT NULL,agent_type TEXT NOT NULL,device_id TEXT NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT,action_id TEXT,identity_source TEXT NOT NULL DEFAULT 'unknown',frozen_reason TEXT); INSERT INTO inject_queue VALUES(-3,'s','opencode','d','p','old',1,NULL,NULL,NULL,'unknown',NULL);").unwrap();
    multi_agents_manager_lib::database::schema::init(&c).unwrap();
    assert_eq!(q::enqueue_conn(&c, "s", "claude", "d", "p", "new", 1), 0);
    assert!(a::enqueue_without_id(&c, "d", "s", "opencode", "p", "new").is_err());
    let enqueue = a::LegacyEnqueue {
        agent_type: "opencode",
        device_name: "p",
        content: "new",
        enqueued_at: 1,
    };
    assert!(a::reserve(&c, "d", "s", "a", a::Channel::Legacy, None, Some(&enqueue)).is_err());
    let ledger = a::LegacyLedger {
        service_id: "svc",
        runtime_pid: 1,
        runtime_started_at_ms: 1,
        directory: "dir",
    };
    assert!(a::reserve_legacy_with_ledger(&c, "d", "s", "b", &enqueue, &ledger).is_err());
    assert_eq!(
        c.query_row("SELECT COUNT(*) FROM inject_queue", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        c.query_row(
            "SELECT COUNT(*) FROM opencode_action_arbitration",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}

#[test]
fn migration_uses_same_fixed_candidates_for_both_updates() {
    use multi_agents_manager_lib::database::migration::ensure_opencode_arbitration_terminal_states;
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE inject_queue(id INTEGER PRIMARY KEY,session_id TEXT NOT NULL,agent_type TEXT NOT NULL,device_id TEXT NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT,action_id TEXT,identity_source TEXT NOT NULL DEFAULT 'unknown',frozen_reason TEXT); INSERT INTO inject_queue VALUES(1,'s','opencode','d','p','frozen',1,5,NULL,'a','managed','legacy_unknown'),(2,'s','opencode','d','p','empty',1,5,NULL,'','managed',NULL),(3,'s','opencode','d','p','valid',1,5,NULL,'v','managed',NULL); CREATE TABLE opencode_action_arbitration(device_id TEXT NOT NULL,session_id TEXT NOT NULL,action_id TEXT NOT NULL,channel TEXT NOT NULL CHECK(channel IN ('native','legacy')),payload_hash TEXT,state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ('reserved','dispatching','unconfirmed')),legacy_queue_id INTEGER,created_at INTEGER NOT NULL,PRIMARY KEY(device_id,session_id,action_id)); INSERT INTO opencode_action_arbitration VALUES('d','s','a','legacy',NULL,'dispatching',1,1),('d','s','','legacy',NULL,'dispatching',2,1),('d','s','v','legacy',NULL,'dispatching',3,1);").unwrap();
    ensure_opencode_arbitration_terminal_states(&c).unwrap();
    for (id, state) in [(1, "dispatching"), (2, "dispatching"), (3, "submitted")] {
        assert_eq!(
            c.query_row(
                "SELECT state FROM opencode_action_arbitration WHERE legacy_queue_id=?1",
                [id],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            state
        );
    }
    assert_eq!(
        c.query_row(
            "SELECT frozen_reason FROM inject_queue WHERE id=1",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "legacy_unknown"
    );
    assert_eq!(
        c.query_row("SELECT action_id FROM inject_queue WHERE id=2", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        ""
    );
}

#[test]
fn migration_ignores_blob_action_ids_but_preserves_valid_null_backfill() {
    use multi_agents_manager_lib::database::migration::ensure_opencode_arbitration_terminal_states;
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE inject_queue(id INTEGER PRIMARY KEY,session_id TEXT NOT NULL,agent_type TEXT NOT NULL,device_id TEXT NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT,action_id TEXT,identity_source TEXT NOT NULL DEFAULT 'unknown',frozen_reason TEXT); INSERT INTO inject_queue VALUES(1,'s','opencode','d','p','blob-arb',1,5,NULL,NULL,'unknown',NULL),(2,'s','opencode','d','p','blob-queue',1,5,NULL,x'61','managed',NULL),(3,'s','opencode','d','p','valid',1,5,NULL,NULL,'unknown',NULL); CREATE TABLE opencode_action_arbitration(device_id TEXT NOT NULL,session_id TEXT NOT NULL,action_id TEXT NOT NULL,channel TEXT NOT NULL CHECK(channel IN ('native','legacy')),payload_hash TEXT,state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ('reserved','dispatching','unconfirmed')),legacy_queue_id INTEGER,created_at INTEGER NOT NULL,PRIMARY KEY(device_id,session_id,action_id)); INSERT INTO opencode_action_arbitration VALUES('d','s',x'','legacy',NULL,'dispatching',1,1),('d','s','a','legacy',NULL,'dispatching',2,1),('d','s','valid','legacy',NULL,'dispatching',3,1);").unwrap();
    ensure_opencode_arbitration_terminal_states(&c).unwrap();
    for (id, state) in [(1, "dispatching"), (2, "dispatching"), (3, "submitted")] {
        assert_eq!(
            c.query_row(
                "SELECT state FROM opencode_action_arbitration WHERE legacy_queue_id=?1",
                [id],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            state
        );
    }
    assert_eq!(
        c.query_row(
            "SELECT typeof(action_id) FROM inject_queue WHERE id=2",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "blob"
    );
    assert_eq!(
        c.query_row("SELECT action_id FROM inject_queue WHERE id=3", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        "valid"
    );
}

#[test]
fn legacy_claim_entry_points_cannot_bypass_queue_identity_or_freeze() {
    use multi_agents_manager_lib::database::dao::opencode_action_arbitration as a;
    let (_dir, mut c, _) = fixture();
    reserve(&mut c, "device", Channel::Legacy);
    let id = a::legacy_queue_id(&c, "device", "session", "action")
        .unwrap()
        .unwrap();
    c.execute(
        "UPDATE inject_queue SET frozen_reason='legacy_unknown' WHERE id=?1",
        [id],
    )
    .unwrap();
    assert!(!a::claim_legacy(&c, "device", "session", "action").unwrap());
    assert!(a::mark_dispatching(&c, "device", "session", "action").is_err());
    c.execute(
        "UPDATE inject_queue SET frozen_reason=NULL,agent_type='claude' WHERE id=?1",
        [id],
    )
    .unwrap();
    assert!(!a::claim_legacy(&c, "device", "session", "action").unwrap());
    c.execute(
        "UPDATE inject_queue SET agent_type='opencode',action_id='other' WHERE id=?1",
        [id],
    )
    .unwrap();
    assert!(!a::claim_legacy(&c, "device", "session", "action").unwrap());
    assert_eq!(
        a::legacy_state(&c, "device", "session", "action").unwrap(),
        Some(a::LegacyState::Queued)
    );
}

#[test]
fn b2_without_action_id_keeps_independent_enqueue_behavior() {
    let (_dir, mut a, mut b) = fixture();
    assert_eq!(reserve(&mut a, "device", Channel::Native), Outcome::Won);
    seam::enqueue_without_id(&mut b, "device", "session").unwrap();
    seam::enqueue_without_id(&mut b, "device", "session").unwrap();
    assert_eq!(seam::queue_count(&a, "device", "session"), 2);
    assert_eq!(
        seam::owner(&a, "device", "session", "action"),
        Some(Channel::Native)
    );
}

mod legacy_immutable_target_contract {
    //! 旧路不可变目标契约。仅使用内存数据库及真实迁移、队列 DAO。
    use multi_agents_manager_lib::database::{
        dao::{inject_queue, opencode_action_arbitration as arbitration},
        migration, schema,
    };
    use rusqlite::Connection;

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

    #[derive(Debug, PartialEq, Eq)]
    struct SnapshotCounts {
        inject_queue: i64,
        opencode_action_arbitration: i64,
        opencode_legacy_targets: i64,
    }

    #[derive(Debug, PartialEq, Eq)]
    struct SnapshotQueue {
        content: String,
        identity_source: String,
        id: i64,
        sent_at: Option<i64>,
        failed_reason: Option<String>,
        frozen_reason: Option<String>,
    }

    #[derive(Debug, PartialEq, Eq)]
    struct SnapshotArbitration {
        channel: String,
        state: String,
        payload_hash: Option<String>,
    }

    #[derive(Debug, PartialEq, Eq)]
    struct Snapshot {
        counts: SnapshotCounts,
        queue: SnapshotQueue,
        arbitration: SnapshotArbitration,
    }

    fn snapshot(conn: &Connection) -> Snapshot {
        conn.query_row(
            "SELECT (SELECT COUNT(*) FROM inject_queue), (SELECT COUNT(*) FROM opencode_action_arbitration), (SELECT COUNT(*) FROM opencode_legacy_targets), q.content, q.identity_source, q.id, q.sent_at, q.failed_reason, q.frozen_reason, a.channel, a.state, a.payload_hash FROM inject_queue q JOIN opencode_action_arbitration a ON a.legacy_queue_id=q.id WHERE q.device_id='device' AND q.session_id='session' AND q.action_id='action'",
            [],
            |r| {
                Ok(Snapshot {
                    counts: SnapshotCounts {
                        inject_queue: r.get(0)?,
                        opencode_action_arbitration: r.get(1)?,
                        opencode_legacy_targets: r.get(2)?,
                    },
                    queue: SnapshotQueue {
                        content: r.get(3)?,
                        identity_source: r.get(4)?,
                        id: r.get(5)?,
                        sent_at: r.get(6)?,
                        failed_reason: r.get(7)?,
                        frozen_reason: r.get(8)?,
                    },
                    arbitration: SnapshotArbitration {
                        channel: r.get(9)?,
                        state: r.get(10)?,
                        payload_hash: r.get(11)?,
                    },
                })
            },
        )
        .unwrap()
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
        let frozen: Option<String> = conn
            .query_row(
                "SELECT frozen_reason FROM inject_queue WHERE id=11",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(frozen.is_some(), "缺失原目标的旧队列必须冻结");
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM opencode_legacy_targets WHERE queue_id=?1",
                [11],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        assert_eq!(
            arbitration::claim_legacy_for_queue(&conn, 11).unwrap(),
            arbitration::QueueClaim::Refused
        );
    }

    #[test]
    fn unfrozen_managed_queue_without_target_is_refused() {
        let conn = old_database();
        conn.execute_batch("INSERT INTO inject_queue VALUES(11,'session','opencode','device','phone','message',1,NULL,NULL); INSERT INTO opencode_action_arbitration VALUES('device','session','action','legacy',NULL,'reserved',11,1);").unwrap();
        upgrade(&conn);
        let id = 11;
        // 历史迁移产生真实缺证行；仅解除迁移冻结，隔离 DAO 的缺证判断。
        assert_eq!(conn.execute("UPDATE main.inject_queue SET frozen_reason=NULL WHERE id=?1 AND frozen_reason='legacy_target_missing'", [id]).unwrap(), 1);
        let frozen: Option<String> = conn
            .query_row(
                "SELECT frozen_reason FROM main.inject_queue WHERE id=?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(frozen.is_none(), "缺目标对照必须保持未冻结: {frozen:?}");
        assert_eq!(
            reserve_target(&conn, "control", &target()).unwrap(),
            arbitration::Outcome::Won
        );
        let control = queue_id(&conn, "control");
        #[derive(Debug, PartialEq, Eq)]
        struct ManagedQueueRow {
            device_id: String,
            session_id: String,
            action_id: String,
            agent_type: String,
            identity_source: String,
            sent_at: Option<i64>,
            failed_reason: Option<String>,
            frozen_reason: Option<String>,
            state: String,
        }

        let row: ManagedQueueRow = conn.query_row(
            "SELECT q.device_id,q.session_id,q.action_id,q.agent_type,q.identity_source,q.sent_at,q.failed_reason,q.frozen_reason,a.state FROM inject_queue q JOIN opencode_action_arbitration a ON a.legacy_queue_id=q.id AND a.device_id=q.device_id AND a.session_id=q.session_id AND a.action_id=q.action_id WHERE q.id=?1 AND a.channel='legacy'",
            [id],
            |r| {
                Ok(ManagedQueueRow {
                    device_id: r.get(0)?,
                    session_id: r.get(1)?,
                    action_id: r.get(2)?,
                    agent_type: r.get(3)?,
                    identity_source: r.get(4)?,
                    sent_at: r.get(5)?,
                    failed_reason: r.get(6)?,
                    frozen_reason: r.get(7)?,
                    state: r.get(8)?,
                })
            },
        )
        .unwrap();
        assert_eq!(
            row,
            ManagedQueueRow {
                device_id: "device".into(),
                session_id: "session".into(),
                action_id: "action".into(),
                agent_type: "opencode".into(),
                identity_source: "managed".into(),
                sent_at: None,
                failed_reason: None,
                frozen_reason: None,
                state: "reserved".into(),
            }
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM opencode_legacy_targets WHERE queue_id=?1",
                [id],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        assert!(!inject_queue::is_dispatchable_conn(&conn, id).unwrap());
        assert_eq!(
            arbitration::claim_legacy_for_queue(&conn, id).unwrap(),
            arbitration::QueueClaim::Refused
        );
        assert_eq!(
            conn.query_row(
                "SELECT state FROM opencode_action_arbitration WHERE legacy_queue_id=?1",
                [id],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "reserved"
        );
        assert_eq!(
            arbitration::claim_legacy_for_queue(&conn, control).unwrap(),
            arbitration::QueueClaim::Claimed
        );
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
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM opencode_legacy_targets WHERE queue_id=?1",
                [21],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        assert_eq!(
            arbitration::claim_legacy_for_queue(&conn, 21).unwrap(),
            arbitration::QueueClaim::Refused
        );
    }

    #[test]
    fn fresh_database_rejects_managed_queue_without_original_target() {
        let conn = Connection::open_in_memory().unwrap();
        upgrade(&conn);
        assert_eq!(conn.execute(
        "INSERT INTO inject_queue(id,session_id,agent_type,device_id,device_name,content,enqueued_at,action_id,identity_source) VALUES(31,'s','opencode','d','phone','message',1,'a','managed')", [],
    ).unwrap(), 1);
        assert_eq!(conn.execute(
        "INSERT INTO opencode_action_arbitration(device_id,session_id,action_id,channel,state,legacy_queue_id,created_at) VALUES('d','s','a','legacy','reserved',31,1)", [],
    ).unwrap(), 1);
        let mut stmt = conn
            .prepare("SELECT id, frozen_reason FROM inject_queue")
            .unwrap();
        let rows: Vec<(i64, Option<String>)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(rows.len(), 1);
        for (id, frozen) in &rows {
            assert_eq!(*id, 31);
            assert_eq!(frozen, &None, "实时缺目标行不依赖触发器冻结");
            assert!(!inject_queue::is_dispatchable_conn(&conn, *id).unwrap());
            assert_eq!(
                conn.query_row(
                    "SELECT COUNT(*) FROM opencode_legacy_targets WHERE queue_id=?1",
                    [id],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
                0
            );
            assert_eq!(
                arbitration::claim_legacy_for_queue(&conn, *id).unwrap(),
                arbitration::QueueClaim::Refused
            );
        }
        let orphaned: i64 = conn.query_row(
        "SELECT COUNT(*) FROM opencode_action_arbitration a LEFT JOIN inject_queue q ON q.id=a.legacy_queue_id WHERE q.id IS NULL", [], |r| r.get(0),
    ).unwrap();
        assert_eq!(orphaned, 0);
    }

    #[test]
    fn target_reservation_respects_historical_native_identity_and_case() {
        let conn = Connection::open_in_memory().unwrap();
        upgrade(&conn);
        conn.execute("INSERT INTO opencode_native_actions(action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,reason_code,created_at,updated_at) VALUES('shared','other','else','svc',1,1,'dir','send','hash','not_sent','fixture',1,1)", []).unwrap();
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM opencode_action_arbitration WHERE device_id='other' AND session_id='else' AND action_id='shared'", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        assert_eq!(
            arbitration::reserve_legacy_with_target(
                &conn,
                "other",
                "else",
                "shared",
                &queue(),
                &target()
            )
            .unwrap(),
            arbitration::Outcome::Existing(arbitration::Channel::Native)
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM inject_queue", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM opencode_legacy_targets", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        for (device, session, action) in [
            ("Other", "else", "shared"),
            ("other", "Else", "shared"),
            ("other", "else", "Shared"),
            ("d1", "s1", "shared"),
            ("d2", "s1", "shared"),
            ("d1", "s2", "shared"),
        ] {
            assert_eq!(
                arbitration::reserve_legacy_with_target(
                    &conn,
                    device,
                    session,
                    action,
                    &queue(),
                    &target()
                )
                .unwrap(),
                arbitration::Outcome::Won
            );
            assert_eq!(
                arbitration::reserve(
                    &conn,
                    device,
                    session,
                    action,
                    arbitration::Channel::Native,
                    None,
                    None
                )
                .unwrap(),
                arbitration::Outcome::Existing(arbitration::Channel::Legacy)
            );
        }
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM inject_queue", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            6
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM opencode_legacy_targets", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            6
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM opencode_native_actions WHERE action_id='shared'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    }

    #[test]
    fn incomplete_original_target_reservation_leaves_no_rows() {
        let conn = Connection::open_in_memory().unwrap();
        upgrade(&conn);
        let mut missing = target();
        missing.service_id.clear();
        assert!(reserve_target(&conn, "action", &missing).is_err());
        let counts: (i64, i64, i64) = conn.query_row(
        "SELECT (SELECT COUNT(*) FROM inject_queue),(SELECT COUNT(*) FROM opencode_action_arbitration),(SELECT COUNT(*) FROM opencode_legacy_targets)", [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).unwrap();
        assert_eq!(counts, (0, 0, 0));
    }

    #[test]
    fn audited_settlement_rejects_duplicate_without_another_audit() {
        let conn = Connection::open_in_memory().unwrap();
        upgrade(&conn);
        assert_eq!(
            reserve_target(&conn, "action", &target()).unwrap(),
            arbitration::Outcome::Won
        );
        let id = queue_id(&conn, "action");
        assert_eq!(
            arbitration::claim_legacy_for_queue(&conn, id).unwrap(),
            arbitration::QueueClaim::Claimed
        );
        let audit = inject_queue::SettlementAudit {
            ts: 123,
            device_id: "device",
            device_name: "phone",
            agent_type: "opencode",
            session_id: "session",
            channel: "legacy",
            action: "send",
            summary: "message",
            result: "sent",
        };
        arbitration::settle_legacy_for_queue_with_audit(
            &conn,
            id,
            arbitration::LegacySettle::Sent,
            &audit,
        )
        .unwrap();
        let before = snapshot(&conn);
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM write_audit", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert!(arbitration::settle_legacy_for_queue_with_audit(
            &conn,
            id,
            arbitration::LegacySettle::Sent,
            &audit
        )
        .is_err());
        assert_eq!(snapshot(&conn), before);
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM write_audit", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            arbitration::claim_legacy_for_queue(&conn, id).unwrap(),
            arbitration::QueueClaim::Refused
        );
    }

    #[test]
    fn restart_freeze_rejects_claim_and_audited_settlement() {
        let conn = Connection::open_in_memory().unwrap();
        upgrade(&conn);
        assert_eq!(
            reserve_target(&conn, "action", &target()).unwrap(),
            arbitration::Outcome::Won
        );
        let id = queue_id(&conn, "action");
        assert_eq!(
            arbitration::claim_legacy_for_queue(&conn, id).unwrap(),
            arbitration::QueueClaim::Claimed
        );
        assert_eq!(arbitration::freeze_legacy_after_restart(&conn).unwrap(), 1);
        arbitration::recover_after_restart(&conn).unwrap();
        let before = snapshot(&conn);
        let audit = inject_queue::SettlementAudit {
            ts: 123,
            device_id: "device",
            device_name: "phone",
            agent_type: "opencode",
            session_id: "session",
            channel: "legacy",
            action: "send",
            summary: "message",
            result: "sent",
        };
        assert!(!inject_queue::is_dispatchable_conn(&conn, id).unwrap());
        assert_eq!(
            arbitration::claim_legacy_for_queue(&conn, id).unwrap(),
            arbitration::QueueClaim::Refused
        );
        assert!(arbitration::settle_legacy_for_queue_with_audit(
            &conn,
            id,
            arbitration::LegacySettle::Sent,
            &audit
        )
        .is_err());
        assert_eq!(snapshot(&conn), before);
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM write_audit", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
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
        let before = snapshot(&conn);
        assert_eq!(
            reserve_target(&conn, "action", &original).unwrap(),
            arbitration::Outcome::Existing(arbitration::Channel::Legacy)
        );
        assert_eq!(snapshot(&conn), before);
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
        let before = snapshot(&conn);
        let result = reserve_target(&conn, "action", &changed);
        assert!(
            result.is_err() || matches!(&result, Ok(arbitration::Outcome::PayloadConflict)),
            "不同目标必须拒绝，实际结果: {result:?}"
        );
        assert_eq!(snapshot(&conn), before);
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
        let mut indexes = conn.prepare("SELECT name FROM pragma_index_list('opencode_legacy_targets') WHERE \"unique\"=1 AND partial=0").unwrap();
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
        // 队列与身份的关联约束可能同时拒绝重复行，仅验证非部分唯一索引结构。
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
        let error = conn
            .execute(
                "UPDATE opencode_legacy_targets SET action_id='unrelated-action' WHERE queue_id=?1",
                [id],
            )
            .unwrap_err();
        match error {
            rusqlite::Error::SqliteFailure(code, Some(message)) => {
                assert_eq!(code.extended_code, rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER);
                assert_eq!(message, "opencode_legacy_targets is immutable");
            }
            other => panic!("目标更新未被不可变触发器拒绝: {other:?}"),
        }
        assert_target(
            &arbitration::legacy_target_for_queue(&conn, id)
                .unwrap()
                .unwrap(),
            &original,
        );
        // 只改变队列身份关联，保留真实目标和相邻动作作为正对照。
        assert_eq!(
            conn.execute(
                "UPDATE inject_queue SET action_id='other-action' WHERE id=?1",
                [id]
            )
            .unwrap(),
            1
        );
        assert!(arbitration::legacy_target_for_queue(&conn, id)
            .unwrap()
            .is_none());
        assert_eq!(
            arbitration::claim_legacy_for_queue(&conn, id).unwrap(),
            arbitration::QueueClaim::Refused
        );
        assert_eq!(
            arbitration::claim_legacy_for_queue(&conn, other_id).unwrap(),
            arbitration::QueueClaim::Claimed
        );
        assert_eq!(queue_id(&conn, "action"), id);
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

    fn memory_with_fk(enabled: bool) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", enabled).unwrap();
        upgrade(&conn);
        assert_eq!(
            conn.pragma_query_value(None, "foreign_keys", |r| r.get::<_, bool>(0))
                .unwrap(),
            enabled
        );
        conn
    }

    // 将各表的完整行序列化，连同旁行一起比较，避免仅凭行数判断零写。
    fn rows(conn: &Connection, table: &str) -> Vec<Vec<rusqlite::types::Value>> {
        let mut stmt = conn
            .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
            .unwrap();
        let n = stmt.column_count();
        stmt.query_map([], |r| (0..n).map(|i| r.get(i)).collect())
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn temp_queue_cannot_redirect_managed_reservation() {
        for fk in [false, true] {
            let conn = memory_with_fk(fk);
            assert_eq!(
                reserve_target(&conn, "control", &target()).unwrap(),
                arbitration::Outcome::Won
            );
            // main 的旧行占用 id 1，TEMP 的自增 id 也从 1 开始。
            let main_before = rows(&conn, "main.inject_queue");
            let arb_before = rows(&conn, "main.opencode_action_arbitration");
            let targets_before = rows(&conn, "main.opencode_legacy_targets");
            conn.execute_batch(
                "CREATE TEMP TABLE inject_queue AS SELECT * FROM main.inject_queue WHERE 0;",
            )
            .unwrap();
            // CTAS 不保留主键自增，重建成与真实队列表相同的结构。
            conn.execute_batch("DROP TABLE temp.inject_queue; CREATE TEMP TABLE inject_queue(id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, agent_type TEXT NOT NULL, device_id TEXT NOT NULL, device_name TEXT NOT NULL, content TEXT NOT NULL, enqueued_at INTEGER NOT NULL, sent_at INTEGER, failed_reason TEXT, action_id TEXT, identity_source TEXT NOT NULL DEFAULT 'unknown', frozen_reason TEXT);").unwrap();
            let temp_before = rows(&conn, "temp.inject_queue");
            let result = reserve_target(&conn, "action", &target());
            // 生产 DAO 全程 main. 限定：TEMP 影子不得承载/劫持 managed 预约，
            // 预约应完整落在 main（TEMP 零行、main 三表各 +1 且与 control 同形）。
            assert_eq!(
                result.unwrap(),
                arbitration::Outcome::Won,
                "TEMP 影子不得阻断 main 限定预约，foreign_keys={fk}"
            );
            assert_eq!(rows(&conn, "temp.inject_queue"), temp_before);
            assert_eq!(
                rows(&conn, "main.inject_queue").len(),
                main_before.len() + 1
            );
            assert_eq!(
                rows(&conn, "main.inject_queue")[..main_before.len()],
                main_before[..]
            );
            assert_eq!(
                rows(&conn, "main.opencode_action_arbitration").len(),
                arb_before.len() + 1
            );
            assert_eq!(
                rows(&conn, "main.opencode_legacy_targets").len(),
                targets_before.len() + 1
            );
        }
    }

    #[test]
    fn temp_target_cannot_supply_missing_main_evidence() {
        for fk in [false, true] {
            let conn = old_database();
            conn.pragma_update(None, "foreign_keys", fk).unwrap();
            conn.execute_batch("INSERT INTO inject_queue VALUES(11,'session','opencode','device','phone','message',1,NULL,NULL); INSERT INTO opencode_action_arbitration VALUES('device','session','action','legacy',NULL,'reserved',11,1);").unwrap();
            upgrade(&conn);
            let id = 11;
            assert_eq!(conn.execute("UPDATE main.inject_queue SET frozen_reason=NULL WHERE id=?1 AND frozen_reason='legacy_target_missing'", [id]).unwrap(), 1);
            assert_eq!(
                reserve_target(&conn, "control", &target()).unwrap(),
                arbitration::Outcome::Won
            );
            let control = queue_id(&conn, "control");
            // TEMP 中伪造与历史行完全对位的证据，main 中仍确实缺证。
            conn.execute_batch("CREATE TEMP TABLE opencode_legacy_targets AS SELECT * FROM main.opencode_legacy_targets WHERE 0;").unwrap();
            conn.execute("INSERT INTO temp.opencode_legacy_targets SELECT * FROM main.opencode_legacy_targets WHERE queue_id=?1", [control]).unwrap();
            conn.execute(
                "UPDATE temp.opencode_legacy_targets SET queue_id=?1,action_id='action'",
                [id],
            )
            .unwrap();
            assert_eq!(
                conn.query_row(
                    "SELECT COUNT(*) FROM main.opencode_legacy_targets WHERE queue_id=?1",
                    [id],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
                0
            );
            let main_queue = rows(&conn, "main.inject_queue");
            let main_arb = rows(&conn, "main.opencode_action_arbitration");
            let main_targets = rows(&conn, "main.opencode_legacy_targets");
            let temp_targets = rows(&conn, "temp.opencode_legacy_targets");
            assert!(!inject_queue::is_dispatchable_conn(&conn, id).unwrap());
            assert_eq!(
                arbitration::claim_legacy_for_queue(&conn, id).unwrap(),
                arbitration::QueueClaim::Refused,
                "TEMP 目标不能作为证据，foreign_keys={fk}"
            );
            assert_eq!(rows(&conn, "main.inject_queue"), main_queue);
            assert_eq!(rows(&conn, "main.opencode_action_arbitration"), main_arb);
            assert_eq!(rows(&conn, "main.opencode_legacy_targets"), main_targets);
            assert_eq!(rows(&conn, "temp.opencode_legacy_targets"), temp_targets);
            conn.execute_batch("DROP TABLE temp.opencode_legacy_targets")
                .unwrap();
            assert_eq!(
                arbitration::claim_legacy_for_queue(&conn, control).unwrap(),
                arbitration::QueueClaim::Claimed
            );
        }
    }

    #[test]
    fn missing_target_table_does_not_block_unrelated_inserts() {
        for fk in [false, true] {
            let conn = memory_with_fk(fk);
            assert_eq!(
                reserve_target(&conn, "control", &target()).unwrap(),
                arbitration::Outcome::Won
            );
            let queue_before = rows(&conn, "main.inject_queue");
            let arb_before = rows(&conn, "main.opencode_action_arbitration");
            conn.execute_batch("DROP TABLE main.opencode_legacy_targets")
                .unwrap();
            let rejected = reserve_target(&conn, "missing", &target());
            assert!(!matches!(rejected, Ok(arbitration::Outcome::Won)));
            assert_eq!(rows(&conn, "main.inject_queue"), queue_before);
            assert_eq!(rows(&conn, "main.opencode_action_arbitration"), arb_before);
            let no_id = arbitration::enqueue_without_id(
                &conn, "device", "no-id", "opencode", "phone", "hello",
            )
            .unwrap();
            let other =
                inject_queue::enqueue_conn(&conn, "other", "claude", "device", "phone", "hello", 1);
            assert!(no_id > 0 && other > 0);
            assert!(inject_queue::is_dispatchable_conn(&conn, no_id).unwrap());
            assert!(inject_queue::is_dispatchable_conn(&conn, other).unwrap());
            assert_eq!(
                arbitration::reserve(
                    &conn,
                    "native-device",
                    "native-session",
                    "native-action",
                    arbitration::Channel::Native,
                    None,
                    None
                )
                .unwrap(),
                arbitration::Outcome::Won
            );
            assert_eq!(
                rows(&conn, "main.inject_queue").len(),
                queue_before.len() + 2
            );
            assert_eq!(
                rows(&conn, "main.opencode_action_arbitration").len(),
                arb_before.len() + 1
            );
        }
    }

    #[test]
    fn original_target_cannot_be_replaced_or_deleted_and_reinserted() {
        for fk in [false, true] {
            for replace in [false, true] {
                let conn = memory_with_fk(fk);
                assert_eq!(
                    reserve_target(&conn, "action", &target()).unwrap(),
                    arbitration::Outcome::Won
                );
                assert_eq!(
                    reserve_target(&conn, "control", &target()).unwrap(),
                    arbitration::Outcome::Won
                );
                let id = queue_id(&conn, "action");
                let before_queue = rows(&conn, "main.inject_queue");
                let before_arb = rows(&conn, "main.opencode_action_arbitration");
                let before_targets = rows(&conn, "main.opencode_legacy_targets");
                // 复制完整合法行，仅改变目标目录，避免其他约束先失败。
                conn.execute_batch("CREATE TEMP TABLE candidate AS SELECT * FROM main.opencode_legacy_targets WHERE 0").unwrap();
                conn.execute("INSERT INTO temp.candidate SELECT * FROM main.opencode_legacy_targets WHERE queue_id=?1", [id]).unwrap();
                conn.execute(
                    "UPDATE temp.candidate SET directory='/contract/changed'",
                    [],
                )
                .unwrap();
                conn.execute_batch("SAVEPOINT mutation").unwrap();
                let mutation = if replace {
                    conn.execute("INSERT OR REPLACE INTO main.opencode_legacy_targets SELECT * FROM temp.candidate", [])
                } else {
                    conn.execute(
                        "DELETE FROM main.opencode_legacy_targets WHERE queue_id=?1",
                        [id],
                    )
                    .and_then(|_| {
                        conn.execute(
                            "INSERT INTO main.opencode_legacy_targets SELECT * FROM temp.candidate",
                            [],
                        )
                    })
                };
                let after_targets = rows(&conn, "main.opencode_legacy_targets");
                conn.execute_batch("ROLLBACK TO mutation; RELEASE mutation")
                    .unwrap();
                assert!(
                    mutation.is_err(),
                    "目标改写必须拒绝，foreign_keys={fk}, replace={replace}"
                );
                assert_eq!(after_targets, before_targets, "拒绝必须保留原目标和旁行");
                assert_eq!(rows(&conn, "main.inject_queue"), before_queue);
                assert_eq!(rows(&conn, "main.opencode_action_arbitration"), before_arb);
                assert_target(
                    &arbitration::legacy_target_for_queue(&conn, id)
                        .unwrap()
                        .unwrap(),
                    &target(),
                );
            }
        }
    }
}

// 比较迁移不得改动的业务字段，包括原有终态与冻结原因。
fn queue_contract_rows(conn: &Connection) -> Vec<Vec<rusqlite::types::Value>> {
    let mut stmt = conn.prepare("SELECT id,agent_type,device_id,device_name,session_id,content,action_id,identity_source,sent_at,failed_reason,frozen_reason FROM main.inject_queue ORDER BY id").unwrap();
    stmt.query_map([], |row| (0..11).map(|i| row.get(i)).collect())
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn migration_persists_holds_for_mislabelled_ordinary_rows_across_side_table_loss() {
    use multi_agents_manager_lib::database::{
        dao::{inject_queue as q, opencode_action_arbitration as a},
        migration,
    };
    use rusqlite::{params, types::Value};

    // 每个历史异常独占数据库；故障注入连接不带 TEMP TRIGGER。
    for (state, duplicate, contradict_identity) in [
        ("reserved", false, false),
        ("dispatching", false, false),
        ("unconfirmed", false, false),
        ("reserved", true, false),
        ("reserved", false, true),
    ] {
        let (dir, mut conn, second) = fixture();
        let bad = q::enqueue_conn(&conn, "session", "claude", "device", "phone", "bad", 1);
        let healthy = ["codex", "kimi", "claude"]
            .map(|agent| q::enqueue_conn(&conn, "session", agent, "device", "phone", agent, 2));
        assert!(bad > 0 && healthy.iter().all(|id| *id > bad));
        assert_eq!(reserve(&mut conn, "device", Channel::Legacy), Outcome::Won);
        let original = a::legacy_queue_id(&conn, "device", "session", "action")
            .unwrap()
            .unwrap();
        drop((conn, second));

        let raw = connect(&dir.path().join("contract.sqlite"));
        drop_arbitration_guards(&raw);
        raw.execute("UPDATE main.opencode_action_arbitration SET legacy_queue_id=?1,state=?2 WHERE device_id='device' AND session_id='session' AND action_id='action'", params![bad, state]).unwrap();
        if duplicate {
            raw.execute("INSERT INTO main.opencode_action_arbitration(device_id,session_id,action_id,channel,state,legacy_queue_id,created_at) VALUES('other','session','duplicate','legacy','reserved',?1,1)", [bad]).unwrap();
        }
        if contradict_identity {
            raw.execute(
                "UPDATE main.inject_queue SET device_id='different',action_id='other' WHERE id=?1",
                [bad],
            )
            .unwrap();
        }
        // 原始托管队列行不应参与同 SID 的 FIFO 断言。
        raw.execute(
            "DELETE FROM main.opencode_legacy_targets WHERE queue_id=?1",
            [original],
        )
        .unwrap();
        raw.execute("DELETE FROM main.inject_queue WHERE id=?1", [original])
            .unwrap();
        let before = queue_contract_rows(&raw);
        drop(raw);

        let conn = connect(&dir.path().join("contract.sqlite"));
        migration::migrate(&conn).unwrap();
        migration::migrate(&conn).unwrap();
        let hold = |id| {
            conn.query_row(
                "SELECT dispatch_hold FROM main.inject_queue WHERE id=?1",
                [id],
                |r| r.get::<_, Value>(0),
            )
            .unwrap()
        };
        assert_eq!(queue_contract_rows(&conn), before, "迁移不得修改各行原有字段: {state}, duplicate={duplicate}, identity={contradict_identity}");
        let persisted_hold = hold(bad);
        assert_eq!(persisted_hold, Value::Text("legacy_arbitration_ref".into()), "异常行必须保存指定 hold: {state}, duplicate={duplicate}, identity={contradict_identity}");
        for id in healthy {
            assert_eq!(hold(id), Value::Null, "健康行不得被 hold: {id}");
        }
        assert!(!q::is_dispatchable_conn(&conn, bad).unwrap());
        assert_eq!(
            a::claim_legacy_for_queue(&conn, bad).unwrap(),
            a::QueueClaim::Refused
        );
        assert!(a::settle_legacy_for_queue(&conn, bad, a::LegacySettle::Sent).is_err());
        assert!(
            !a::cancel_legacy_reserved_for_queue(&conn, "device", "session", "action", bad)
                .unwrap()
        );
        conn.execute_batch("DROP TABLE main.opencode_action_arbitration")
            .unwrap();
        assert_eq!(hold(bad), persisted_hold);
        assert!(!q::is_dispatchable_conn(&conn, bad).unwrap());
        assert!(!q::retract_conn(&conn, "session", bad));
        // 隔离行没有通用派发令牌，任何非所有者都不得绕过 hold 结算。
        let foreign_token = q::new_compat_attempt_token();
        assert!(q::mark_sent_conn(&conn, bad, 10, &foreign_token).is_err());
        assert!(q::mark_failed_conn(&conn, bad, "failure", &foreign_token).is_err());
        assert!(q::mark_failed_unowned_conn(&conn, bad, "failure").is_err());
        assert!(q::is_pending_conn(&conn, bad).unwrap());
        for id in healthy {
            assert_eq!(
                q::next_dispatchable_pending_conn(&conn, "session")
                    .unwrap()
                    .unwrap()
                    .id,
                id
            );
            assert!(q::retract_conn(&conn, "session", id));
        }
        assert!(q::next_dispatchable_pending_conn(&conn, "session")
            .unwrap()
            .is_none());
    }
}

#[test]
fn migration_does_not_hold_valid_managed_or_unreferenced_rows() {
    use multi_agents_manager_lib::database::{
        dao::{inject_queue as q, opencode_action_arbitration as a},
        migration,
    };
    use rusqlite::types::Value;

    let (_dir, mut conn, _second) = fixture();
    assert_eq!(reserve(&mut conn, "device", Channel::Legacy), Outcome::Won);
    let managed = a::legacy_queue_id(&conn, "device", "session", "action")
        .unwrap()
        .unwrap();
    let ordinary = q::enqueue_conn(
        &conn,
        "other-session",
        "claude",
        "device",
        "phone",
        "unreferenced",
        2,
    );
    assert!(ordinary > 0);
    conn.execute_batch("INSERT INTO main.inject_queue(id,session_id,agent_type,device_id,device_name,content,enqueued_at) VALUES
        (0,'zero','claude','device','phone','zero',1),
        (-1,'negative','claude','device','phone','negative',1)").unwrap();
    // 非整数及非正整数不能作为队列的有效回指。
    drop_arbitration_guards(&conn);
    conn.execute_batch("INSERT INTO main.opencode_action_arbitration(device_id,session_id,action_id,channel,state,legacy_queue_id,created_at) VALUES
        ('d','s','text','legacy','reserved','1x',1),
        ('d','s','real','legacy','reserved',1.5,1),
        ('d','s','zero','legacy','reserved',0,1),
        ('d','s','negative','legacy','reserved',-1,1)").unwrap();
    let before = queue_contract_rows(&conn);
    migration::migrate(&conn).unwrap();
    migration::migrate(&conn).unwrap();
    assert_eq!(queue_contract_rows(&conn), before);
    for id in [managed, ordinary, 0, -1] {
        let hold: Value = conn
            .query_row(
                "SELECT dispatch_hold FROM main.inject_queue WHERE id=?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            hold,
            Value::Null,
            "合法配对、无引用或非正整数引用不得被 hold: {id}"
        );
    }
    for id in [managed, ordinary] {
        assert!(q::is_dispatchable_conn(&conn, id).unwrap());
    }
}

#[test]
fn ordinary_retraction_succeeds_with_target_foreign_keys_enabled() {
    use multi_agents_manager_lib::database::dao::{
        inject_queue as q, opencode_action_arbitration as a,
    };
    let (_dir, mut conn, _second) = fixture();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    assert_eq!(reserve(&mut conn, "device", Channel::Legacy), Outcome::Won);
    let managed = a::legacy_queue_id(&conn, "device", "session", "action")
        .unwrap()
        .unwrap();
    let ordinary = q::enqueue_conn(
        &conn,
        "ordinary-session",
        "claude",
        "device",
        "phone",
        "ordinary",
        1,
    );
    assert!(ordinary > 0);
    assert!(q::retract_conn(&conn, "ordinary-session", ordinary));
    assert!(q::is_pending_conn(&conn, managed).unwrap());
    let targets: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM main.opencode_legacy_targets WHERE queue_id=?1",
            [managed],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(targets, 1);
}

#[test]
fn migration_ignores_temp_only_arbitration_reference() {
    use multi_agents_manager_lib::database::{dao::inject_queue as q, migration};
    use rusqlite::types::Value;

    let (_dir, conn, _second) = fixture();
    let id = q::enqueue_conn(&conn, "session", "claude", "device", "phone", "ordinary", 1);
    assert!(id > 0);
    let before = queue_contract_rows(&conn);
    // 这是明确的遮蔽对抗负例；正常路径的正对照不使用 TEMP 表。
    conn.execute_batch("CREATE TEMP TABLE opencode_action_arbitration AS SELECT * FROM main.opencode_action_arbitration WHERE 0").unwrap();
    conn.execute("INSERT INTO temp.opencode_action_arbitration(device_id,session_id,action_id,channel,state,legacy_queue_id,created_at) VALUES('device','session','fake','legacy','reserved',?1,1)", [id]).unwrap();
    migration::migrate(&conn).unwrap();
    assert_eq!(queue_contract_rows(&conn), before);
    let hold: Value = conn
        .query_row(
            "SELECT dispatch_hold FROM main.inject_queue WHERE id=?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(hold, Value::Null);
    conn.execute_batch("DROP TABLE temp.opencode_action_arbitration")
        .unwrap();
    assert!(q::is_dispatchable_conn(&conn, id).unwrap());
    assert!(q::retract_conn(&conn, "session", id));
}

// Task 5a 证据伴表（opencode_rebind_evidence）迁移形状检查的隔离夹具。
// 只建内存库真实 schema，不触文件库、真实配置、会话或进程；TEMP 对象仅作
// 遮蔽对抗负例，不向 TEMP 伪造正常证据行。
fn rebind_evidence_schema_conn() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    multi_agents_manager_lib::database::schema::init(&conn).unwrap();
    conn
}

fn rebind_evidence_seed_unrelated_queue_row(conn: &Connection) {
    conn.execute(
        "INSERT INTO main.inject_queue(id,session_id,agent_type,device_id,device_name,content,enqueued_at) \
         VALUES(9001,'unrelated-session','claude','unrelated-device','phone','unrelated-content',1)",
        [],
    )
    .unwrap();
}

fn rebind_evidence_object(conn: &Connection) -> (String, Option<String>) {
    conn.query_row(
        "SELECT type,sql FROM main.sqlite_schema WHERE name='opencode_rebind_evidence'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .unwrap()
}

fn rebind_evidence_main_object_exists(conn: &Connection, name: &str) -> bool {
    let found: i64 = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE name=?1)",
            [name],
            |r| r.get(0),
        )
        .unwrap();
    found != 0
}

fn rebind_evidence_visible_column_count(conn: &Connection) -> i64 {
    conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_xinfo('opencode_rebind_evidence','main') WHERE hidden=0",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

// inject_queue 全列快照：必须包含 enqueued_at / compat_delivery / dispatch_hold，
// 否则 Shape 负例无法证明迁移没有改动这些列。
fn inject_queue_full_rows(conn: &Connection) -> Vec<Vec<rusqlite::types::Value>> {
    let mut stmt = conn
        .prepare(
            "SELECT id,session_id,agent_type,device_id,device_name,content,enqueued_at,sent_at,\
             failed_reason,action_id,identity_source,frozen_reason,compat_delivery,dispatch_hold \
             FROM main.inject_queue ORDER BY id",
        )
        .unwrap();
    stmt.query_map([], |row| (0..14).map(|index| row.get(index)).collect())
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn inject_queue_row(conn: &Connection, id: i64) -> Vec<rusqlite::types::Value> {
    conn.query_row(
        "SELECT id,session_id,agent_type,device_id,device_name,content,enqueued_at,sent_at,\
         failed_reason,action_id,identity_source,frozen_reason,compat_delivery,dispatch_hold \
         FROM main.inject_queue WHERE id=?1",
        [id],
        |row| (0..14).map(|index| row.get(index)).collect(),
    )
    .unwrap()
}

// 证据表八列整行快照：不得只挑部分列证明「保全」。
fn rebind_evidence_full_rows(conn: &Connection) -> Vec<Vec<rusqlite::types::Value>> {
    let mut stmt = conn
        .prepare(
            "SELECT rebind_action_id,source_action_id,format_version,source_frozen_json,\
             source_frozen_sha256,queued_frozen_json,queued_frozen_sha256,created_at \
             FROM main.opencode_rebind_evidence ORDER BY rebind_action_id",
        )
        .unwrap();
    stmt.query_map([], |row| (0..8).map(|index| row.get(index)).collect())
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

// 阶段 3 尾部 `freeze_legacy_compat_pending_in_tx` 的真实生产副作用标记：
// 满足冻结谓词的 opencode 旧 pending 行会被写成 frozen_reason='legacy_unknown'。
fn rebind_evidence_seed_stage3_pending_row(conn: &Connection, id: i64) {
    conn.execute(
        "INSERT INTO main.inject_queue(id,session_id,agent_type,device_id,device_name,content,enqueued_at,identity_source) \
         VALUES(?1,'stage3-session','opencode','stage3-device','phone','stage3-pending',7,'unknown')",
        [id],
    )
    .unwrap();
}

fn rebind_evidence_frozen_reason(conn: &Connection, id: i64) -> Option<String> {
    conn.query_row(
        "SELECT frozen_reason FROM main.inject_queue WHERE id=?1",
        [id],
        |row| row.get(0),
    )
    .unwrap()
}

// 阶段 3 中位于 evidence 检查之前的专属对象。先跑通一次完整迁移，证明这些
// 对象及其形状在本夹具上真实可达且已提交，排除「更早步骤先 Shape 失败」。
fn rebind_evidence_assert_stage3_prefix_committed(conn: &Connection) {
    for name in [
        "idx_opencode_arbitration_queue",
        "idx_opencode_windows_queue_actions_scope",
        "idx_opencode_outbox_session",
        "idx_opencode_native_creates_session",
        "idx_opencode_native_creates_first_action",
        "idx_opencode_native_actions_session",
        "idx_opencode_native_actions_device",
        "idx_opencode_native_claims_session",
    ] {
        let kind: String = conn
            .query_row(
                "SELECT type FROM main.sqlite_schema WHERE name=?1",
                [name],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(kind, "index", "阶段 3 前缀索引必须已提交: {name}");
    }
    let trigger: String = conn
        .query_row(
            "SELECT type FROM main.sqlite_schema WHERE name='opencode_windows_queue_revision'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(trigger, "trigger", "阶段 3 前缀触发器必须已提交");
}

// Shape 负例基线：先成功迁移一次，证明阶段 3 全链路（前缀与尾部冻结）可完成；
// 后续测试只替换 evidence 对象，并移除阶段 3 尾部对象作为「未重新提交」的观测点。
fn rebind_evidence_stage3_ready_conn() -> Connection {
    use multi_agents_manager_lib::database::migration;

    let conn = rebind_evidence_schema_conn();
    rebind_evidence_seed_unrelated_queue_row(&conn);
    rebind_evidence_seed_stage3_pending_row(&conn, 9101);
    migration::migrate(&conn).unwrap();
    assert!(
        rebind_evidence_main_object_exists(&conn, "opencode_legacy_targets"),
        "基线迁移必须完成阶段 3 并创建尾部对象"
    );
    assert_eq!(
        rebind_evidence_frozen_reason(&conn, 9101).as_deref(),
        Some("legacy_unknown"),
        "基线迁移必须执行阶段 3 尾部兼容冻结"
    );
    rebind_evidence_assert_stage3_prefix_committed(&conn);
    conn
}

#[test]
fn rebind_evidence_migration_accepts_valid_table_repeatedly_and_preserves_rows() {
    use multi_agents_manager_lib::database::migration;

    let conn = rebind_evidence_schema_conn();
    rebind_evidence_seed_unrelated_queue_row(&conn);
    rebind_evidence_seed_stage3_pending_row(&conn, 9101);
    migration::migrate(&conn).unwrap();
    assert!(
        rebind_evidence_main_object_exists(&conn, "opencode_legacy_targets"),
        "正例第一次迁移必须完成阶段 3"
    );
    assert_eq!(
        rebind_evidence_frozen_reason(&conn, 9101).as_deref(),
        Some("legacy_unknown"),
        "正例第一次迁移必须执行阶段 3 尾部冻结"
    );
    let before_object = rebind_evidence_object(&conn);
    assert_eq!(before_object.0, "table");
    assert_eq!(rebind_evidence_visible_column_count(&conn), 8);

    conn.execute(
        "INSERT INTO main.opencode_rebind_evidence VALUES(\
         'rebind-1','source-1',1,'{\"source\":1}','sha-source',\
         '{\"queued\":2}','sha-queued',123)",
        [],
    )
    .unwrap();
    let before_evidence = rebind_evidence_full_rows(&conn);
    assert_eq!(before_evidence.len(), 1);
    let before_queue = inject_queue_full_rows(&conn);
    for round in 0..2 {
        migration::migrate(&conn).unwrap();
        assert_eq!(
            rebind_evidence_object(&conn),
            before_object,
            "第 {round} 次重复迁移不得改写合法证据表"
        );
        assert_eq!(
            rebind_evidence_full_rows(&conn),
            before_evidence,
            "第 {round} 次重复迁移必须保全证据表八列整行"
        );
        assert_eq!(
            inject_queue_full_rows(&conn),
            before_queue,
            "第 {round} 次重复迁移必须保全 inject_queue 全列整行"
        );
        assert_eq!(
            rebind_evidence_frozen_reason(&conn, 9101).as_deref(),
            Some("legacy_unknown"),
            "第 {round} 次重复迁移不得解冻阶段 3 已冻结行"
        );
        assert!(
            rebind_evidence_main_object_exists(&conn, "opencode_legacy_targets"),
            "第 {round} 次重复迁移必须保持阶段 3 尾部对象"
        );
    }
}

#[test]
fn rebind_evidence_migration_treats_same_name_view_as_local_shape_fault() {
    use multi_agents_manager_lib::database::migration;

    // 基线已成功完成阶段 3；随后只替换 evidence 对象、移除阶段 3 尾部对象，
    // 并加入一条只有跑到阶段 3 尾部冻结才会被写入的 pending 行。
    // 这样第二次迁移若未在 evidence 处中止，尾部冻结与 legacy_targets 重建
    // 至少有一个会发生；不再可能被更早步骤的 Shape 失败假通过。
    let conn = rebind_evidence_stage3_ready_conn();
    conn.execute_batch("DROP TABLE main.opencode_legacy_targets;")
        .unwrap();
    rebind_evidence_seed_stage3_pending_row(&conn, 9201);
    conn.execute_batch(
        "DROP TABLE main.opencode_rebind_evidence;
         CREATE VIEW main.opencode_rebind_evidence AS SELECT 'view-shadow' AS rebind_action_id;",
    )
    .unwrap();
    let before_object = rebind_evidence_object(&conn);
    assert_eq!(before_object.0, "view");
    let before_queue = inject_queue_full_rows(&conn);

    let result = migration::migrate(&conn);
    assert!(
        result.is_ok(),
        "同名视图只能触发 OpenCode 局部 Shape，不得升级为致命错误: {result:?}"
    );
    assert_eq!(
        rebind_evidence_object(&conn),
        before_object,
        "形状故障不得删除或替换 main 同名视图"
    );
    assert_eq!(
        inject_queue_full_rows(&conn),
        before_queue,
        "Shape 故障不得改动 inject_queue 全列整行"
    );
    assert!(
        rebind_evidence_frozen_reason(&conn, 9201).is_none(),
        "阶段 3 应在 evidence 处中止，尾部兼容冻结不得发生"
    );
    assert!(
        !rebind_evidence_main_object_exists(&conn, "opencode_legacy_targets"),
        "阶段 3 尾部对象不得被重建，证明证据表 Shape 中止了阶段 3"
    );
    rebind_evidence_assert_stage3_prefix_committed(&conn);
}

#[test]
fn rebind_evidence_migration_treats_same_name_virtual_table_as_local_shape_fault() {
    use multi_agents_manager_lib::database::migration;

    // 同视图负例：基线阶段 3 已完整提交，随后只改 evidence；阶段 3 尾部的
    // pending 冻结与 legacy_targets 重建是否发生是可观测的故障域证据。
    let conn = rebind_evidence_stage3_ready_conn();
    conn.execute_batch("DROP TABLE main.opencode_legacy_targets;")
        .unwrap();
    rebind_evidence_seed_stage3_pending_row(&conn, 9201);
    conn.execute_batch(
        "DROP TABLE main.opencode_rebind_evidence;
         CREATE VIRTUAL TABLE main.opencode_rebind_evidence USING fts5(marker);",
    )
    .unwrap();
    let table_list_kind: String = conn
        .query_row(
            "SELECT type FROM pragma_table_list() WHERE schema='main' AND name='opencode_rebind_evidence'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(table_list_kind, "virtual");
    let before_object = rebind_evidence_object(&conn);
    assert_eq!(
        before_object.0, "table",
        "虚表在 sqlite_schema 中仍报告 type='table'"
    );
    let before_queue = inject_queue_full_rows(&conn);

    let result = migration::migrate(&conn);
    assert!(
        result.is_ok(),
        "同名虚表只能触发 OpenCode 局部 Shape，不得升级为致命错误: {result:?}"
    );
    assert_eq!(rebind_evidence_object(&conn), before_object);
    assert_eq!(
        inject_queue_full_rows(&conn),
        before_queue,
        "Shape 故障不得改动 inject_queue 全列整行"
    );
    assert!(
        rebind_evidence_frozen_reason(&conn, 9201).is_none(),
        "阶段 3 应在 evidence 处中止，尾部兼容冻结不得发生"
    );
    assert!(
        !rebind_evidence_main_object_exists(&conn, "opencode_legacy_targets"),
        "阶段 3 尾部对象不得被重建，证明虚表 Shape 中止了阶段 3"
    );
    rebind_evidence_assert_stage3_prefix_committed(&conn);
}

#[test]
fn rebind_evidence_migration_treats_without_rowid_as_local_shape_fault() {
    use multi_agents_manager_lib::database::migration;

    // 同视图负例：基线阶段 3 已完整提交，随后只改 evidence；阶段 3 尾部的
    // pending 冻结与 legacy_targets 重建是否发生是可观测的故障域证据。
    let conn = rebind_evidence_stage3_ready_conn();
    conn.execute_batch("DROP TABLE main.opencode_legacy_targets;")
        .unwrap();
    rebind_evidence_seed_stage3_pending_row(&conn, 9201);
    conn.execute_batch(
        "DROP TABLE main.opencode_rebind_evidence;
         CREATE TABLE main.opencode_rebind_evidence (
             rebind_action_id      TEXT PRIMARY KEY,
             source_action_id      TEXT NOT NULL,
             format_version        INTEGER NOT NULL,
             source_frozen_json    TEXT NOT NULL,
             source_frozen_sha256  TEXT NOT NULL,
             queued_frozen_json    TEXT NOT NULL,
             queued_frozen_sha256  TEXT NOT NULL,
             created_at            INTEGER NOT NULL
         ) WITHOUT ROWID;
         INSERT INTO main.opencode_rebind_evidence VALUES(
             'rebind-keep','source-keep',1,'{\"source\":\"keep\"}','sha-source',
             '{\"queued\":\"keep\"}','sha-queued',456);",
    )
    .unwrap();
    let before_object = rebind_evidence_object(&conn);
    let before_evidence = rebind_evidence_full_rows(&conn);
    assert_eq!(before_evidence.len(), 1);
    let before_queue = inject_queue_full_rows(&conn);

    let result = migration::migrate(&conn);
    assert!(
        result.is_ok(),
        "WITHOUT ROWID 证据表只能触发局部 Shape，不得升级为致命错误: {result:?}"
    );
    assert_eq!(
        rebind_evidence_object(&conn),
        before_object,
        "形状故障不得重建或替换既有 WITHOUT ROWID 表"
    );
    assert_eq!(
        rebind_evidence_full_rows(&conn),
        before_evidence,
        "形状故障必须保全证据表八列整行"
    );
    let wr: i64 = conn
        .query_row(
            "SELECT wr FROM pragma_table_list() WHERE schema='main' AND name='opencode_rebind_evidence'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(wr, 1, "既有 WITHOUT ROWID 表必须保持原形");
    assert_eq!(
        inject_queue_full_rows(&conn),
        before_queue,
        "Shape 故障不得改动 inject_queue 全列整行"
    );
    assert!(
        rebind_evidence_frozen_reason(&conn, 9201).is_none(),
        "阶段 3 应在 evidence 处中止，尾部兼容冻结不得发生"
    );
    assert!(
        !rebind_evidence_main_object_exists(&conn, "opencode_legacy_targets"),
        "阶段 3 尾部对象不得被重建，证明 WITHOUT ROWID Shape 中止了阶段 3"
    );
    rebind_evidence_assert_stage3_prefix_committed(&conn);
}

#[test]
fn rebind_evidence_temp_shadow_cannot_hide_valid_main_table() {
    use multi_agents_manager_lib::database::migration;

    let conn = rebind_evidence_schema_conn();
    rebind_evidence_seed_unrelated_queue_row(&conn);
    rebind_evidence_seed_stage3_pending_row(&conn, 9101);
    conn.execute_batch(
        "INSERT INTO main.opencode_rebind_evidence VALUES(\
         'rebind-1','source-1',1,'{\"source\":1}','sha-source',\
         '{\"queued\":2}','sha-queued',123);
         CREATE TEMP TABLE opencode_rebind_evidence(marker TEXT);",
    )
    .unwrap();
    let before_evidence = rebind_evidence_full_rows(&conn);
    assert_eq!(before_evidence.len(), 1);
    let before_unrelated = inject_queue_row(&conn, 9001);
    let before_temp: (String, Option<String>) = conn
        .query_row(
            "SELECT type,sql FROM temp.sqlite_schema WHERE name='opencode_rebind_evidence'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();

    migration::migrate(&conn).unwrap();
    assert_eq!(
        rebind_evidence_full_rows(&conn),
        before_evidence,
        "TEMP 遮蔽下 main 证据表八列整行必须保全"
    );
    assert_eq!(
        inject_queue_row(&conn, 9001),
        before_unrelated,
        "无关 inject_queue 行必须全列不变"
    );
    assert_eq!(
        rebind_evidence_frozen_reason(&conn, 9101).as_deref(),
        Some("legacy_unknown"),
        "TEMP 遮蔽不得阻止阶段 3 尾部兼容冻结"
    );
    assert!(
        rebind_evidence_main_object_exists(&conn, "opencode_legacy_targets"),
        "TEMP 遮蔽不得让阶段 3 提前中止"
    );
    let after_temp: (String, Option<String>) = conn
        .query_row(
            "SELECT type,sql FROM temp.sqlite_schema WHERE name='opencode_rebind_evidence'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(after_temp, before_temp, "对抗性 TEMP 对象必须原样保留");
    let temp_rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM temp.opencode_rebind_evidence",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(temp_rows, 0, "TEMP 对抗对象不得被填入正常证据数据");
}

#[test]
fn rebind_evidence_temp_shadow_cannot_prevent_main_table_creation() {
    use multi_agents_manager_lib::database::migration;

    let conn = rebind_evidence_schema_conn();
    rebind_evidence_seed_unrelated_queue_row(&conn);
    rebind_evidence_seed_stage3_pending_row(&conn, 9101);
    conn.execute_batch(
        "DROP TABLE main.opencode_rebind_evidence;
         CREATE TEMP TABLE opencode_rebind_evidence(marker TEXT);",
    )
    .unwrap();
    let before_unrelated = inject_queue_row(&conn, 9001);
    let before_temp: (String, Option<String>) = conn
        .query_row(
            "SELECT type,sql FROM temp.sqlite_schema WHERE name='opencode_rebind_evidence'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();

    migration::migrate(&conn).unwrap();
    let main = rebind_evidence_object(&conn);
    assert_eq!(main.0, "table", "TEMP 遮蔽不得阻止在 main 建证据表");
    assert_eq!(rebind_evidence_visible_column_count(&conn), 8);
    let wr: i64 = conn
        .query_row(
            "SELECT wr FROM pragma_table_list() WHERE schema='main' AND name='opencode_rebind_evidence'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(wr, 0, "main 新建证据表必须是普通 rowid 表");
    assert!(
        rebind_evidence_full_rows(&conn).is_empty(),
        "迁移不得伪造证据行"
    );
    assert_eq!(
        inject_queue_row(&conn, 9001),
        before_unrelated,
        "无关 inject_queue 行必须全列不变"
    );
    assert_eq!(
        rebind_evidence_frozen_reason(&conn, 9101).as_deref(),
        Some("legacy_unknown"),
        "main 建表成功后阶段 3 尾部兼容冻结必须完成"
    );
    assert!(
        rebind_evidence_main_object_exists(&conn, "opencode_legacy_targets"),
        "main 表创建成功后阶段 3 必须完整完成"
    );
    let after_temp: (String, Option<String>) = conn
        .query_row(
            "SELECT type,sql FROM temp.sqlite_schema WHERE name='opencode_rebind_evidence'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(after_temp, before_temp, "对抗性 TEMP 对象必须原样保留");
    let temp_rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM temp.opencode_rebind_evidence",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(temp_rows, 0, "不得向 TEMP 伪造或写入正常证据数据");
}

#[test]
fn six_state_sent_row_left_on_arbitration_ref_hold_is_repaired_on_next_upgrade() {
    use multi_agents_manager_lib::database::{migration, schema};

    let conn = Connection::open_in_memory().unwrap();
    // 第一跳产物（修复前版本迁移结果）：仲裁表已重建为六态，但已发送队列行仍挂
    // legacy_arbitration_ref hold 且仲裁未转 submitted。修复前阶段 1 回填候选
    // 要求 dispatch_hold IS NULL，而阶段 0 已先写入该 hold，故重建只换表形状、
    // 原样拷贝 dispatching 状态；队列行仍是补列默认值 unknown + action_id NULL。
    conn.execute_batch(
        "CREATE TABLE inject_queue(id INTEGER PRIMARY KEY,session_id TEXT NOT NULL,agent_type TEXT NOT NULL,device_id TEXT NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT); \
         INSERT INTO inject_queue VALUES(42,'s','opencode','d','phone','hello',11,12,NULL); \
         CREATE TABLE opencode_action_arbitration(device_id TEXT NOT NULL,session_id TEXT NOT NULL,action_id TEXT NOT NULL,channel TEXT NOT NULL CHECK(channel IN ('native','legacy')),payload_hash TEXT,state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ('reserved','dispatching','sent','submitted','unconfirmed','cancelled')),legacy_queue_id INTEGER,created_at INTEGER NOT NULL,PRIMARY KEY(device_id,session_id,action_id)); \
         INSERT INTO opencode_action_arbitration VALUES('d','s','a','legacy','hash','dispatching',42,13);",
    )
    .unwrap();
    migration::ensure_inject_queue_identity_columns(&conn).unwrap();
    conn.execute(
        "UPDATE main.inject_queue SET dispatch_hold='legacy_arbitration_ref' WHERE id=42",
        [],
    )
    .unwrap();

    // 前置状态：确为六态表，且已发送行卡在 hold 上、仲裁仍为 dispatching。
    let table_sql: String = conn
        .query_row(
            "SELECT sql FROM main.sqlite_schema WHERE type='table' AND name='opencode_action_arbitration'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        table_sql.contains("'submitted'") && table_sql.contains("'cancelled'"),
        "前置必须是六态表: {table_sql}"
    );
    let before: (String, String, Option<String>, Option<String>) = conn
        .query_row(
            "SELECT a.state,q.identity_source,q.dispatch_hold,q.action_id FROM main.opencode_action_arbitration a JOIN main.inject_queue q ON q.id=a.legacy_queue_id WHERE q.id=42",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        before,
        (
            "dispatching".to_string(),
            "unknown".to_string(),
            Some("legacy_arbitration_ref".to_string()),
            None,
        ),
        "前置必须是卡住的已发送行"
    );

    // 第二跳：当前版本升级（生产启动序 schema::init -> migrate）。与从三态库
    // 一跳升级同一已发送行应得到相同修复：清 hold、补 managed 身份、转 submitted。
    schema::init(&conn).unwrap();
    migration::migrate(&conn).unwrap();

    let queue: (Option<String>, String, Option<String>, Option<i64>) = conn
        .query_row(
            "SELECT action_id,identity_source,dispatch_hold,sent_at FROM main.inject_queue WHERE id=42",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        queue,
        (Some("a".to_string()), "managed".to_string(), None, Some(12)),
        "已发送行在再升级时必须清 hold 并补 managed 身份"
    );
    let state: String = conn
        .query_row(
            "SELECT state FROM main.opencode_action_arbitration WHERE device_id='d' AND session_id='s' AND action_id='a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(state, "submitted", "已发送行对应仲裁必须转 submitted");
}

#[test]
fn six_state_recovery_repairs_eligible_row_without_touching_submitted_conflict_row_and_is_idempotent(
) {
    use multi_agents_manager_lib::database::{migration, schema};
    use rusqlite::types::Value;

    let conn = Connection::open_in_memory().unwrap();
    // 混存两行：42 可恢复（dispatching + 小写 hold + unknown/无 action_id）；
    // 43 已 submitted 但队列 action_id='other' 与仲裁 'b' 冲突，属不可恢复的
    // 异常行——恢复不得仅凭 submitted/已发送就覆盖冲突身份或清除其 hold。
    conn.execute_batch(
        "CREATE TABLE inject_queue(id INTEGER PRIMARY KEY,session_id TEXT NOT NULL,agent_type TEXT NOT NULL,device_id TEXT NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT); \
         INSERT INTO inject_queue VALUES(42,'s','opencode','d','phone','hello',11,12,NULL); \
         INSERT INTO inject_queue VALUES(43,'s','opencode','d','phone','submitted-conflict',21,22,NULL); \
         CREATE TABLE opencode_action_arbitration(device_id TEXT NOT NULL,session_id TEXT NOT NULL,action_id TEXT NOT NULL,channel TEXT NOT NULL CHECK(channel IN ('native','legacy')),payload_hash TEXT,state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ('reserved','dispatching','sent','submitted','unconfirmed','cancelled')),legacy_queue_id INTEGER,created_at INTEGER NOT NULL,PRIMARY KEY(device_id,session_id,action_id)); \
         INSERT INTO opencode_action_arbitration VALUES('d','s','a','legacy','hash','dispatching',42,13); \
         INSERT INTO opencode_action_arbitration VALUES('d','s','b','legacy','hash-b','submitted',43,23);",
    )
    .unwrap();
    migration::ensure_inject_queue_identity_columns(&conn).unwrap();
    conn.execute(
        "UPDATE main.inject_queue SET dispatch_hold='legacy_arbitration_ref' WHERE id IN (42,43)",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE main.inject_queue SET action_id='other' WHERE id=43",
        [],
    )
    .unwrap();

    let arb_row = |action: &str| -> Vec<Value> {
        conn.query_row(
            "SELECT device_id,session_id,action_id,channel,payload_hash,state,legacy_queue_id,created_at \
             FROM main.opencode_action_arbitration WHERE action_id=?1",
            [action],
            |row| (0..8).map(|index| row.get(index)).collect(),
        )
        .unwrap()
    };
    let before_conflict_queue = inject_queue_row(&conn, 43);
    let before_conflict_arb = arb_row("b");
    let snapshot = || {
        (
            inject_queue_row(&conn, 42),
            inject_queue_row(&conn, 43),
            arb_row("a"),
            arb_row("b"),
        )
    };

    schema::init(&conn).unwrap();
    migration::migrate(&conn).unwrap();
    let after_first = snapshot();
    // 异常行整行与仲裁行在首轮后必须原样（先于可恢复行断言，区分误伤与漏修）。
    assert_eq!(
        inject_queue_row(&conn, 43),
        before_conflict_queue,
        "已 submitted 冲突行队列整行不得被恢复改动"
    );
    assert_eq!(
        arb_row("b"),
        before_conflict_arb,
        "已 submitted 冲突行仲裁不得被恢复改动"
    );

    // 重跑幂等：第二轮 migrate 不得再改任何一行（可恢复行已转 submitted 不得被重复处理）。
    migration::migrate(&conn).unwrap();
    assert_eq!(snapshot(), after_first, "六态恢复重跑必须幂等");

    let queue: (Option<String>, String, Option<String>, Option<i64>) = conn
        .query_row(
            "SELECT action_id,identity_source,dispatch_hold,sent_at FROM main.inject_queue WHERE id=42",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        queue,
        (Some("a".to_string()), "managed".to_string(), None, Some(12)),
        "混存时可恢复的已发送行仍必须清 hold 并补 managed 身份"
    );
    let state: String = conn
        .query_row(
            "SELECT state FROM main.opencode_action_arbitration WHERE action_id='a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(state, "submitted", "混存时可恢复行仲裁必须转 submitted");
}

#[test]
fn six_state_uppercase_hold_is_not_released_and_rerun_is_idempotent() {
    use multi_agents_manager_lib::database::{migration, schema};
    use rusqlite::types::Value;

    let conn = Connection::open_in_memory().unwrap();
    // 大写 hold 不是本实现写入的精确 token（legacy_arbitration_ref 小写），
    // 属未知 hold 值：恢复必须按二进制精确匹配，不得大小写折叠后误解除，
    // 该行仲裁也不得被转 submitted。
    conn.execute_batch(
        "CREATE TABLE inject_queue(id INTEGER PRIMARY KEY,session_id TEXT NOT NULL,agent_type TEXT NOT NULL,device_id TEXT NOT NULL,device_name TEXT NOT NULL,content TEXT NOT NULL,enqueued_at INTEGER NOT NULL,sent_at INTEGER,failed_reason TEXT); \
         INSERT INTO inject_queue VALUES(44,'s','opencode','d','phone','uppercase-hold',31,32,NULL); \
         CREATE TABLE opencode_action_arbitration(device_id TEXT NOT NULL,session_id TEXT NOT NULL,action_id TEXT NOT NULL,channel TEXT NOT NULL CHECK(channel IN ('native','legacy')),payload_hash TEXT,state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN ('reserved','dispatching','sent','submitted','unconfirmed','cancelled')),legacy_queue_id INTEGER,created_at INTEGER NOT NULL,PRIMARY KEY(device_id,session_id,action_id)); \
         INSERT INTO opencode_action_arbitration VALUES('d','s','c','legacy','hash-c','dispatching',44,33);",
    )
    .unwrap();
    migration::ensure_inject_queue_identity_columns(&conn).unwrap();
    conn.execute(
        "UPDATE main.inject_queue SET dispatch_hold='LEGACY_ARBITRATION_REF' WHERE id=44",
        [],
    )
    .unwrap();

    let arb_row = || -> Vec<Value> {
        conn.query_row(
            "SELECT device_id,session_id,action_id,channel,payload_hash,state,legacy_queue_id,created_at \
             FROM main.opencode_action_arbitration WHERE action_id='c'",
            [],
            |row| (0..8).map(|index| row.get(index)).collect(),
        )
        .unwrap()
    };
    let before_queue = inject_queue_row(&conn, 44);
    let before_arb = arb_row();

    schema::init(&conn).unwrap();
    migration::migrate(&conn).unwrap();
    assert_eq!(
        inject_queue_row(&conn, 44),
        before_queue,
        "大写 hold 行队列整行不得被解除或改写"
    );
    assert_eq!(arb_row(), before_arb, "大写 hold 行仲裁不得被转 submitted");
    let state: String = conn
        .query_row(
            "SELECT state FROM main.opencode_action_arbitration WHERE action_id='c'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(state, "dispatching", "大写 hold 行仲裁必须保持 dispatching");

    // 重跑幂等：第二轮结果必须与首轮及前置状态完全一致。
    migration::migrate(&conn).unwrap();
    assert_eq!(
        inject_queue_row(&conn, 44),
        before_queue,
        "大写 hold 行重跑后队列仍须原样"
    );
    assert_eq!(arb_row(), before_arb, "大写 hold 行重跑后仲裁仍须原样");
}
