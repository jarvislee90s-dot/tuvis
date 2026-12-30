//! 只用合成证据与独立文件库；不接操作系统、真实用户会话或任何写通道。
use super::*;
use crate::remote::codex_native_queue_reader::protocol::{
    BusyBasis, BusyState, FileId, LocatedObject, MaybeAbsentObject, Nullable, Roots,
    SessionMetaExpectation, StopPending, StopTurnAnchor, Watermark,
};
use std::{
    sync::{Arc, Barrier},
    thread,
    time::Duration,
};
const HOST: &str = "a123456789abcdef0123456789abcdef";
const THREAD: &str = "0a921ec4-079e-4c9d-98f1-fa5cb3ee0001";
const OTHER: &str = "0a921ec4-079e-4c9d-98f1-fa5cb3ee0002";
fn identity(thread: &str, turn: &str) -> Target {
    Target {
        host_id: HOST.into(),
        session_id: thread.into(),
        thread_id: thread.into(),
        turn_id: turn.into(),
    }
}
fn fixture(target: Target, narrow: bool) -> Frozen {
    let id = FileId {
        volume: 1,
        index: 102,
    };
    let root = if cfg!(windows) {
        r"C:\test".to_owned()
    } else {
        "/test".into()
    };
    let sep = if cfg!(windows) { "\\" } else { "/" };
    let p = |s: &str| format!("{root}{sep}{s}");
    let expected = Expected {
        roots: Roots {
            data_root: root.clone(),
            codex_home: p("codex"),
        },
        root_id: FileId {
            volume: 1,
            index: 1,
        },
        state: LocatedObject {
            path: p("state_5.sqlite"),
            file_id: FileId {
                volume: 1,
                index: 2,
            },
        },
        history: MaybeAbsentObject {
            path: p("history.jsonl"),
            file_id: Nullable(None),
        },
        rollout: LocatedObject {
            path: p("rollout.jsonl"),
            file_id: id,
        },
        source: "vscode".into(),
        originator: "Codex Desktop".into(),
        session_meta: SessionMetaExpectation {
            id: target.thread_id.clone(),
            source: Nullable(Some("vscode".into())),
        },
    };
    let pre = StopPreProof {
        watermark: Watermark {
            file_id: id,
            file_created: 123,
            session_meta_id: target.thread_id.clone(),
            file_len: 210,
            record_count: 3,
            prefix_sha256: "a".repeat(64),
        },
        anchor: StopTurnAnchor {
            turn_id: target.turn_id.clone(),
            start_ordinal: 2,
            start_end: 132,
            sql_basis: BusyBasis::History,
            sql_ordinal: 1,
            pending: StopPending::Clear,
        },
        scope_sha256: StopPreProof::scope_digest(&expected).unwrap(),
    };
    let route = if narrow {
        EvidenceRoute::NarrowUiStop {
            pid: 8,
            creation: 11,
            login_session: 2,
            authentication_id: 14,
            hwnd: 3,
            package: "Codex_fixture".into(),
            culture: 1033,
            element_path: vec![vec![1, 2], vec![3, 4]],
        }
    } else {
        EvidenceRoute::Ipc {
            connection_epoch: 3,
            owner_epoch: 3,
            owner_generation: 4,
            write_generation: 6,
            policy_version: 7,
        }
    };
    Frozen {
        target,
        route,
        expected,
        pre,
        dispatcher: Dispatcher {
            pid: 300,
            process_created: 1007,
            boot_id: "1".repeat(16),
            permit_generation: 9,
        },
    }
}
fn post(f: &Frozen, term: StopTerminal) -> StopProof {
    StopProof {
        target_turn_id: f.target.turn_id.clone(),
        terminal: term,
        terminal_end: Nullable(Some(290)),
        current_turn_id: f.target.turn_id.clone(),
        current_sql_basis: BusyBasis::History,
        current_sql_ordinal: 1,
        busy_state: BusyState::Idle,
        pending: StopPending::Clear,
        complete: true,
        same_scope: true,
        prefix_verified: true,
        sample_len: 300,
        pre_binding_sha256: f.pre.binding_digest(&f.expected).unwrap(),
    }
}
fn db(root: &tempfile::TempDir) -> Connection {
    let c = Connection::open(root.path().join("stop.db")).unwrap();
    c.busy_timeout(Duration::from_secs(2)).unwrap();
    c
}
fn prepared() -> (tempfile::TempDir, Connection) {
    let d = tempfile::tempdir().unwrap();
    let c = db(&d);
    crate::database::schema::init(&c).unwrap();
    c.execute(
        "INSERT INTO settings(key,value) VALUES('remote.host_id',?)",
        [HOST],
    )
    .unwrap();
    (d, c)
}
fn start(c: &Connection, f: &Frozen) -> Claim {
    match begin_windows_stop_attempt(c, f, |commit| commit()).unwrap() {
        Begin::Claimed(t) => t,
        Begin::Existing(_) => panic!("expected sole dispatch claim"),
    }
}
fn hold_count(c: &Connection) -> i64 {
    c.query_row(
        "SELECT COUNT(*) FROM codex_queue_pause WHERE pause_reason='windows_stop_review'",
        [],
        |r| r.get(0),
    )
    .unwrap()
}
#[test]
fn stop239_two_routes_two_connections_one_winner_restart_does_not_rearm() {
    let (d, c) = prepared();
    let b = Arc::new(Barrier::new(2));
    let claims = thread::scope(|s| {
        let hs: Vec<_> = (0..2)
            .map(|i| {
                let c = db(&d);
                let b = b.clone();
                s.spawn(move || {
                    let mut f = fixture(identity(THREAD, "turn-1"), i == 1);
                    if i == 1 {
                        f.dispatcher.pid += 1;
                        f.dispatcher.boot_id = "b".repeat(16);
                    }
                    b.wait();
                    begin_windows_stop_attempt(&c, &f, |commit| commit()).unwrap()
                })
            })
            .collect();
        hs.into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        claims
            .iter()
            .filter(|r| matches!(r, Begin::Claimed(_)))
            .count(),
        1
    );
    assert_eq!(
        claims
            .iter()
            .filter(|r| matches!(r, Begin::Existing(_)))
            .count(),
        1
    );
    assert_eq!(hold_count(&c), 1);
    drop(c);
    let reopened = db(&d);
    let saved = read_pending_attempt(&reopened, HOST, THREAD)
        .unwrap()
        .unwrap();
    let f = fixture(identity(THREAD, "turn-1"), saved.route() == "ipc");
    assert!(
        matches!(begin_windows_stop_attempt(&reopened,&f,|commit|commit()).unwrap(),Begin::Existing(x) if x.reference==saved.reference)
    );
    assert!(begin_windows_stop_attempt(
        &reopened,
        &fixture(identity(THREAD, "new-turn"), false),
        |commit| commit()
    )
    .is_err());
    start(&reopened, &fixture(identity(OTHER, "turn-1"), false));
    assert_eq!(hold_count(&reopened), 2);
}
#[test]
fn stop239_hold_failure_rolls_back_attempt_and_deadline_rechecked_under_transaction() {
    let (_d, c) = prepared();
    let f = fixture(identity(THREAD, "turn"), false);
    c.execute_batch("CREATE TRIGGER refuse_hold BEFORE INSERT ON codex_queue_pause BEGIN SELECT RAISE(ABORT,'synthetic'); END;").unwrap();
    assert!(begin_windows_stop_attempt(&c, &f, |commit| commit()).is_err());
    assert_eq!(
        c.query_row("SELECT count(*) FROM codex_windows_stop_attempt", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    c.execute_batch("DROP TRIGGER refuse_hold").unwrap();
    assert!(begin_windows_stop_attempt(&c, &f, |_| Err(Refusal::NotEligible)).is_err());
    assert_eq!(hold_count(&c), 0);
    assert!(begin_windows_stop_attempt(&c, &f, |_| Ok(())).is_err());
    assert_eq!(hold_count(&c), 0);
    let claim = start(&c, &f);
    let reference = claim.record.reference.clone();
    let worker = claim.into_worker();
    release_known_not_sent(&c, worker.cancel_before_write(&reference).unwrap()).unwrap();
    assert_eq!(hold_count(&c), 0);
    start(&c, &f);
}
#[test]
fn stop239_terminal_is_not_dispatch_done_resume_only_own_hold_once_and_tombstone_stays() {
    let (_d, c) = prepared();
    let f = fixture(identity(THREAD, "turn"), false);
    c.execute("INSERT INTO codex_queue_pause(thread_id,pause_token,pause_reason,paused_at) VALUES(?,'manual','manual',0)",[THREAD]).unwrap();
    c.execute("INSERT INTO codex_queue_pause(thread_id,pause_token,pause_reason,paused_at,linked_pause_token) VALUES(?,'pr','priority_hold',1,'manual')",[THREAD]).unwrap();
    let claim = start(&c, &f);
    let orig = claim.record.reference.clone();
    let worker = claim.into_worker();
    let entered = worker
        .boundary()
        .try_enter(std::time::Instant::now() + Duration::from_secs(2))
        .unwrap();
    let r = record_dispatch(&c, &orig, &worker, DispatchObservation::MayHaveActed).unwrap();
    assert!(matches!(r.phase, Phase::Uncertain));
    assert!(!r.dispatch_done);
    let proof = post(&f, StopTerminal::OtherTerminal);
    let t = record_terminal_sample(&c, &r.reference, &proof).unwrap();
    assert_eq!(t.phase, Phase::TerminalVerified);
    assert!(resume_with_sample(&c, &t.reference, &proof, |commit| commit()).is_err());
    drop(entered);
    let t = mark_dispatch_finished(&c, &t.reference, &worker.completed().unwrap()).unwrap();
    assert!(resume_with_sample(&c, &t.reference, &proof, |_| Err(Refusal::NotEligible)).is_err());
    assert!(resume_with_sample(&c, &orig, &proof, |commit| commit()).is_err());
    let latest = resume_with_sample(&c, &t.reference, &proof, |commit| commit()).unwrap();
    assert_eq!(latest.phase, Phase::Resumed);
    assert_eq!(hold_count(&c), 0);
    assert_eq!(
        c.query_row("SELECT COUNT(*) FROM codex_queue_pause", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        2
    );
    assert!(read_pending_attempt(&c, HOST, THREAD).unwrap().is_none());
    assert!(
        matches!(begin_windows_stop_attempt(&c,&f,|commit|commit()).unwrap(),Begin::Existing(x) if x.phase==Phase::Resumed)
    );
    let next = start(&c, &fixture(identity(THREAD, "next"), false));
    let replay = resume_with_sample(&c, &t.reference, &proof, |commit| commit()).unwrap();
    assert_eq!(replay.reference, latest.reference);
    assert_eq!(
        read_pending_attempt(&c, HOST, THREAD)
            .unwrap()
            .unwrap()
            .reference,
        next.record.reference
    );
}
#[test]
fn stop239_cross_target_corrupt_evidence_and_new_round_never_confirm_or_resume() {
    let (_d, c) = prepared();
    let f = fixture(identity(THREAD, "turn"), false);
    let claim = start(&c, &f);
    let reference = claim.record.reference;
    let mut unbound = post(&f, StopTerminal::Interrupted);
    unbound.current_turn_id = "later".into();
    assert!(record_terminal_sample(&c, &reference, &unbound).is_err());
    unbound.current_turn_id = "turn".into();
    unbound.pending = StopPending::Unknown;
    assert!(record_terminal_sample(&c, &reference, &unbound).is_err());
    unbound.pending = StopPending::Clear;
    unbound.pre_binding_sha256 = "0".repeat(64);
    assert!(record_terminal_sample(&c, &reference, &unbound).is_err());
    let mut wrong = reference.clone();
    wrong.target.session_id = OTHER.into();
    assert!(record_terminal_sample(&c, &wrong, &post(&f, StopTerminal::Interrupted)).is_err());
    c.execute(
        "UPDATE codex_windows_stop_attempt SET pre_watermark_json='{}'",
        [],
    )
    .unwrap();
    assert!(read_pending_attempt(&c, HOST, THREAD).is_err());
    assert!(record_terminal_sample(&c, &reference, &post(&f, StopTerminal::Interrupted)).is_err());
    assert_eq!(hold_count(&c), 1);
}
#[test]
fn stop239_rearm_requires_cancel_winning_at_actual_writer_not_a_timeout() {
    let (_d, c) = prepared();
    let f = fixture(identity(THREAD, "one"), false);
    let a = start(&c, &f);
    let k = a.record.reference.clone();
    let worker = a.into_worker();
    let detached = worker.boundary();
    let not_sent = worker.cancel_before_write(&k).unwrap();
    release_known_not_sent(&c, not_sent).unwrap();
    assert!(detached
        .try_enter(std::time::Instant::now() + Duration::from_secs(1))
        .is_none());
    let a = start(&c, &f);
    let k = a.record.reference.clone();
    let w = a.into_worker();
    let edge = w.boundary();
    let guard = edge
        .try_enter(std::time::Instant::now() + Duration::from_secs(1))
        .unwrap();
    assert!(edge
        .try_enter(std::time::Instant::now() + Duration::from_secs(1))
        .is_none());
    let uncertain = record_dispatch(&c, &k, &w, DispatchObservation::MayHaveActed).unwrap();
    assert!(!uncertain.dispatch_done);
    assert!(w.cancel_before_write(&uncertain.reference).is_err());
    drop(guard);
    assert_eq!(hold_count(&c), 1);
    assert!(matches!(
        begin_windows_stop_attempt(&c, &f, |commit| commit()).unwrap(),
        Begin::Existing(_)
    ));
}
#[test]
fn stop239_interrupted_restart_keeps_original_pre_and_requires_fresh_scope_and_latest_revision() {
    let (d, c) = prepared();
    let f = fixture(identity(THREAD, "one"), false);
    let a = start(&c, &f);
    let k = a.record.reference.clone();
    let w = a.into_worker();
    let e = w
        .boundary()
        .try_enter(std::time::Instant::now() + Duration::from_secs(1))
        .unwrap();
    let accepted = record_dispatch(&c, &k, &w, DispatchObservation::Accepted).unwrap();
    assert_eq!(accepted.phase, Phase::Accepted);
    drop(e);
    let done = mark_dispatch_finished(&c, &accepted.reference, &w.completed().unwrap()).unwrap();
    let p = post(&f, StopTerminal::Interrupted);
    let t = record_terminal_sample(&c, &done.reference, &p).unwrap();
    assert_eq!(t.phase, Phase::Interrupted);
    drop(c);
    let c = db(&d);
    let mut wrong = f.clone();
    wrong.pre.watermark.prefix_sha256 = "e".repeat(64);
    let got = match begin_windows_stop_attempt(&c, &wrong, |commit| commit()).unwrap() {
        Begin::Existing(x) => x,
        _ => panic!("unexpected claim"),
    };
    assert_eq!(got.frozen.pre, f.pre);
    assert!(record_terminal_sample(&c, &k, &p).is_err());
    assert!(resume_with_sample(
        &c,
        &t.reference,
        &post(&wrong, StopTerminal::Interrupted),
        |commit| commit()
    )
    .is_err());
    assert_eq!(hold_count(&c), 1);
    let mut later = p.clone();
    later.current_turn_id = "new".into();
    assert!(resume_with_sample(&c, &t.reference, &later, |commit| commit()).is_err());
    let r = resume_with_sample(&c, &t.reference, &p, |commit| commit()).unwrap();
    assert_eq!(r.phase, Phase::Resumed);
}
#[test]
fn stop239_orphans_mismatched_host_and_wrong_worker_never_backfill_or_cross_update() {
    let (_d, c) = prepared();
    let f = fixture(identity(THREAD, "one"), false);
    let mut foreign = f.clone();
    foreign.target.host_id = "c".repeat(32);
    assert!(begin_windows_stop_attempt(&c, &foreign, |commit| commit()).is_err());
    let a = start(&c, &f);
    let k = a.record.reference.clone();
    let b = start(&c, &fixture(identity(OTHER, "two"), false)).into_worker();
    assert!(record_dispatch(&c, &k, &b, DispatchObservation::Accepted).is_err());
    c.execute("DELETE FROM codex_queue_pause WHERE thread_id=?", [THREAD])
        .unwrap();
    assert!(read_pending_attempt(&c, HOST, THREAD).is_err());
    assert!(begin_windows_stop_attempt(&c, &f, |commit| commit()).is_err());
    assert!(
        begin_windows_stop_attempt(&c, &fixture(identity(THREAD, "next"), true), |commit| {
            commit()
        })
        .is_err()
    );
    assert!(read_pending_attempt(&c, HOST, OTHER).unwrap().is_some());
}

#[test]
fn stop239_terminal_before_first_write_can_finish_zero_write_but_requires_explicit_resume() {
    let (d, writer) = prepared();
    let reader = db(&d);
    let f = fixture(identity(THREAD, "natural-race"), false);
    writer.execute("INSERT INTO codex_queue_pause(thread_id,pause_token,pause_reason,paused_at) VALUES(?,'manual','manual',0)",[THREAD]).unwrap();
    let claim = start(&writer, &f);
    let orig = claim.record.reference.clone();
    let worker = claim.into_worker();
    let boundary = worker.boundary();
    // 同一真实文件库的第二个连接先核实目标自然结束；未有写边界进入。
    let proof = post(&f, StopTerminal::OtherTerminal);
    let terminal = record_terminal_sample(&reader, &orig, &proof).unwrap();
    assert_eq!(terminal.phase, Phase::TerminalVerified);
    assert!(!terminal.dispatch_done);
    assert!(resume_with_sample(&reader, &terminal.reference, &proof, |commit| commit()).is_err());

    // 旧 revision 的明确零写凭证仍不得改写新终态。赢得取消后，原 worker
    // 用同一次尝试最新 revision 的凭证结案；不能再次派发或解除 hold。
    let stale = worker.cancel_before_write(&orig).unwrap();
    assert_eq!(release_known_not_sent(&writer, stale), Err(Refusal::Stale));
    assert!(boundary
        .try_enter(std::time::Instant::now() + Duration::from_secs(1))
        .is_none());
    assert!(
        worker.completed().is_err(),
        "从未进入 writer 不是已完成的实际发送"
    );
    let not_sent = worker.cancel_before_write(&terminal.reference).unwrap();
    release_known_not_sent(&writer, not_sent).unwrap();

    let done = read_pending_attempt(&reader, HOST, THREAD)
        .unwrap()
        .unwrap();
    assert_eq!(done.phase, Phase::TerminalVerified);
    assert!(done.dispatch_done);
    assert_eq!(done.reference.revision, terminal.reference.revision + 1);
    assert_eq!(done.pause_token, terminal.pause_token);
    assert_eq!(done.terminal.as_ref(), Some(&proof));
    assert_eq!(hold_count(&reader), 1);
    assert!(
        matches!(begin_windows_stop_attempt(&reader, &f, |commit| commit()).unwrap(), Begin::Existing(a) if a.reference == done.reference)
    );
    assert_eq!(
        release_known_not_sent(
            &writer,
            worker.cancel_before_write(&terminal.reference).unwrap()
        ),
        Err(Refusal::Stale)
    );
    assert!(resume_with_sample(&reader, &terminal.reference, &proof, |commit| commit()).is_err());
    let resumed = resume_with_sample(&reader, &done.reference, &proof, |commit| commit()).unwrap();
    assert_eq!(resumed.phase, Phase::Resumed);
    let manual: String = reader
        .query_row(
            "SELECT pause_reason FROM codex_queue_pause WHERE thread_id=? AND pause_token='manual'",
            [THREAD],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(manual, "manual");
    assert!(
        matches!(begin_windows_stop_attempt(&reader, &f, |commit| commit()).unwrap(), Begin::Existing(a) if a.phase==Phase::Resumed)
    );
}

#[test]
fn stop239_zero_write_old_worker_cannot_finish_replaced_pause_token() {
    let (d, writer) = prepared();
    let reader = db(&d);
    let f = fixture(identity(THREAD, "token-race"), false);
    let claim = start(&writer, &f);
    let orig = claim.record.reference.clone();
    let old_token = claim.record.pause_token.clone();
    let worker = claim.into_worker();
    let terminal =
        record_terminal_sample(&reader, &orig, &post(&f, StopTerminal::OtherTerminal)).unwrap();
    let replacement = new_uuid();
    // 模拟持久身份被意外改写；即使两处被改得内部一致，旧 worker 的凭证也不允许结案。
    reader
        .execute(
            "UPDATE codex_windows_stop_attempt SET pause_token=? WHERE pause_token=?",
            params![replacement, old_token],
        )
        .unwrap();
    reader
        .execute(
            "UPDATE codex_queue_pause SET pause_token=? WHERE pause_token=?",
            params![replacement, old_token],
        )
        .unwrap();
    let replacement_record = read_pending_attempt(&reader, HOST, THREAD)
        .unwrap()
        .unwrap();
    assert_eq!(replacement_record.reference, terminal.reference);
    assert_eq!(replacement_record.pause_token, replacement);
    let not_sent = worker.cancel_before_write(&terminal.reference).unwrap();
    assert_eq!(
        release_known_not_sent(&writer, not_sent),
        Err(Refusal::TargetMismatch)
    );
    let unchanged = read_pending_attempt(&reader, HOST, THREAD)
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.reference, terminal.reference);
    assert!(!unchanged.dispatch_done);
    assert_eq!(unchanged.pause_token, replacement);
}

#[test]
fn stop239_expired_terminal_read_cannot_persist() {
    use std::time::Instant;
    let (_d, c) = prepared();
    let f = fixture(identity(THREAD, "one"), false);
    let claim = start(&c, &f);
    let original = claim.record.reference.clone();
    let request = claim
        .record
        .stop_read_request(StopReadPurpose::ObserveTerminal)
        .unwrap();
    let stale = FreshStopProof::test_sample(
        post(&f, StopTerminal::Interrupted),
        Instant::now() - Duration::from_secs(4),
        request,
    );
    assert_eq!(
        record_terminal(&c, &original, stale).err(),
        Some(Refusal::NotEligible)
    );
    let saved = read_pending_attempt(&c, HOST, THREAD).unwrap().unwrap();
    assert_eq!(saved.reference, original);
    assert_eq!(saved.phase, Phase::Claimed);
    assert_eq!(hold_count(&c), 1);
}

#[test]
fn stop239_preterminal_reads_cannot_be_replayed_as_resume_and_later_pending_blocks() {
    use std::time::Instant;
    let (d, c) = prepared();
    let second = db(&d);
    let f = fixture(identity(THREAD, "one"), false);
    let claim = start(&c, &f);
    let k = claim.record.reference.clone();
    let w = claim.into_worker();
    let entered = w
        .boundary()
        .try_enter(Instant::now() + Duration::from_secs(1))
        .unwrap();
    drop(entered);
    let done = mark_dispatch_finished(&c, &k, &w.completed().unwrap()).unwrap();
    assert!(done.stop_read_request(StopReadPurpose::Resume).is_err());

    // Even two independently collected observations of the pre-terminal revision
    // are not resume reads. The observe proof is moved/consumed by record_terminal.
    let make_observation = || {
        FreshStopProof::test_sample(
            post(&f, StopTerminal::Interrupted),
            Instant::now(),
            done.stop_read_request(StopReadPurpose::ObserveTerminal)
                .unwrap(),
        )
    };
    let observation = make_observation();
    let other_preterminal_snapshot = make_observation();
    let terminal = record_terminal(&c, &done.reference, observation).unwrap();
    assert_eq!(terminal.phase, Phase::Interrupted);
    assert!(terminal
        .stop_read_request(StopReadPurpose::ObserveTerminal)
        .is_err());
    assert_eq!(
        resume_verified_attempt(
            &second,
            &terminal.reference,
            other_preterminal_snapshot,
            |commit| commit()
        )
        .err(),
        Some(Refusal::Stale)
    );

    let make_resume = |proof, when| {
        let actual = read_pending_attempt(&second, HOST, THREAD)
            .unwrap()
            .unwrap();
        FreshStopProof::test_sample(
            proof,
            when,
            actual.stop_read_request(StopReadPurpose::Resume).unwrap(),
        )
    };
    let mut pending = post(&f, StopTerminal::Interrupted);
    pending.pending = StopPending::Unknown;
    assert_eq!(
        resume_verified_attempt(
            &second,
            &terminal.reference,
            make_resume(pending, Instant::now()),
            |commit| commit()
        )
        .err(),
        Some(Refusal::InvalidEvidence)
    );
    let mut new_turn = post(&f, StopTerminal::Interrupted);
    new_turn.current_turn_id = "new".into();
    assert_eq!(
        resume_verified_attempt(
            &second,
            &terminal.reference,
            make_resume(new_turn, Instant::now()),
            |commit| commit()
        )
        .err(),
        Some(Refusal::InvalidEvidence)
    );
    assert_eq!(
        resume_verified_attempt(
            &second,
            &terminal.reference,
            make_resume(
                post(&f, StopTerminal::Interrupted),
                Instant::now() - Duration::from_secs(4)
            ),
            |commit| commit()
        )
        .err(),
        Some(Refusal::NotEligible)
    );
    assert_eq!(
        read_pending_attempt(&second, HOST, THREAD)
            .unwrap()
            .unwrap()
            .reference,
        terminal.reference
    );
    assert_eq!(hold_count(&second), 1);
    let resumed = resume_verified_attempt(
        &second,
        &terminal.reference,
        make_resume(post(&f, StopTerminal::Interrupted), Instant::now()),
        |commit| commit(),
    )
    .unwrap();
    assert_eq!(resumed.phase, Phase::Resumed);
    assert_eq!(hold_count(&second), 0);
    assert!(resumed.stop_read_request(StopReadPurpose::Resume).is_err());
}

#[test]
fn stop239_resume_read_cannot_release_a_replaced_hold() {
    use std::time::Instant;
    let (d, c) = prepared();
    let other = db(&d);
    let f = fixture(identity(THREAD, "turn"), false);
    let claim = start(&c, &f);
    let k = claim.record.reference.clone();
    let worker = claim.into_worker();
    let e = worker
        .boundary()
        .try_enter(Instant::now() + Duration::from_secs(1))
        .unwrap();
    drop(e);
    let done = mark_dispatch_finished(&c, &k, &worker.completed().unwrap()).unwrap();
    let proof = FreshStopProof::test_sample(
        post(&f, StopTerminal::Interrupted),
        Instant::now(),
        done.stop_read_request(StopReadPurpose::ObserveTerminal)
            .unwrap(),
    );
    let t = record_terminal(&c, &done.reference, proof).unwrap();
    let resume = FreshStopProof::test_sample(
        post(&f, StopTerminal::Interrupted),
        Instant::now(),
        t.stop_read_request(StopReadPurpose::Resume).unwrap(),
    );
    let new_token = new_uuid();
    let tx = Transaction::new_unchecked(&other, TransactionBehavior::Immediate).unwrap();
    tx.execute(
        "UPDATE codex_queue_pause SET pause_token=? WHERE thread_id=? AND pause_token=?",
        params![new_token, THREAD, t.pause_token],
    )
    .unwrap();
    tx.execute(
        "UPDATE codex_windows_stop_attempt SET pause_token=? WHERE attempt_id=? AND revision=?",
        params![new_token, t.reference.attempt_id, t.reference.revision],
    )
    .unwrap();
    tx.commit().unwrap();
    assert_eq!(
        resume_verified_attempt(&c, &t.reference, resume, |commit| commit()).err(),
        Some(Refusal::Stale)
    );
    assert_eq!(hold_count(&c), 1);
    assert_eq!(
        read_pending_attempt(&c, HOST, THREAD)
            .unwrap()
            .unwrap()
            .pause_token,
        new_token
    );
}

// A real independent SQLite writer holds our already-typed evidence past its shared deadline.
fn late_after_lock<T: Send>(
    d: &tempfile::TempDir,
    expires: std::time::Instant,
    job: impl FnOnce(Connection) -> T + Send,
) -> T {
    let blocking = db(d);
    let tx = Transaction::new_unchecked(&blocking, TransactionBehavior::Immediate).unwrap();
    let barrier = Arc::new(Barrier::new(2));
    thread::scope(|s| {
        let b = barrier.clone();
        let worker = s.spawn(move || {
            let conn = db(d);
            b.wait();
            job(conn)
        });
        barrier.wait();
        thread::sleep(
            expires.saturating_duration_since(std::time::Instant::now())
                + Duration::from_millis(50),
        );
        tx.commit().unwrap();
        worker.join().unwrap()
    })
}
#[test]
fn stop239_short_caller_budget_preclaim_rolls_back() {
    let (d, c) = prepared();
    let f = fixture(identity(THREAD, "one"), false);
    let started = std::time::Instant::now();
    let expires = started + Duration::from_millis(100);
    let pre = FreshStopPreProof::test_sample_before(f.pre.clone(), started, expires);
    let result = late_after_lock(&d, expires, |conn| {
        begin_with_fresh_pre(&conn, &f, pre, |commit| commit())
    });
    assert_eq!(
        result.err(),
        Some(Refusal::NotEligible),
        "preclaim committed after caller deadline"
    );
    assert_eq!(hold_count(&c), 0);
    assert!(read_pending_attempt(&c, HOST, THREAD).unwrap().is_none());
    let fresh = FreshStopPreProof::test_sample_before(
        f.pre.clone(),
        std::time::Instant::now(),
        std::time::Instant::now() + Duration::from_secs(1),
    );
    assert!(matches!(
        begin_with_fresh_pre(&c, &f, fresh, |commit| commit()).unwrap(),
        Begin::Claimed(_)
    ));
}
#[test]
fn stop239_short_caller_budget_terminal_rolls_back() {
    let (d, c) = prepared();
    let f = fixture(identity(THREAD, "one"), false);
    let claim = start(&c, &f);
    let k = claim.record.reference.clone();
    let started = std::time::Instant::now();
    let expires = started + Duration::from_millis(100);
    let read = FreshStopProof::test_sample_before(
        post(&f, StopTerminal::OtherTerminal),
        started,
        expires,
        claim
            .record
            .stop_read_request(StopReadPurpose::ObserveTerminal)
            .unwrap(),
    );
    let result = late_after_lock(&d, expires, |conn| record_terminal(&conn, &k, read));
    assert_eq!(
        result.err(),
        Some(Refusal::NotEligible),
        "terminal committed after caller deadline"
    );
    let saved = read_pending_attempt(&c, HOST, THREAD).unwrap().unwrap();
    assert_eq!(saved.reference, k);
    assert_eq!(saved.phase, Phase::Claimed);
    assert_eq!(hold_count(&c), 1);
}
#[test]
fn stop239_short_caller_budget_resume_rolls_back() {
    let (d, c) = prepared();
    let f = fixture(identity(THREAD, "one"), false);
    let claim = start(&c, &f);
    let k = claim.record.reference.clone();
    let w = claim.into_worker();
    let entered = w
        .boundary()
        .try_enter(std::time::Instant::now() + Duration::from_secs(1))
        .unwrap();
    drop(entered);
    let done = mark_dispatch_finished(&c, &k, &w.completed().unwrap()).unwrap();
    let t =
        record_terminal_sample(&c, &done.reference, &post(&f, StopTerminal::Interrupted)).unwrap();
    let started = std::time::Instant::now();
    let expires = started + Duration::from_millis(100);
    let read = FreshStopProof::test_sample_before(
        post(&f, StopTerminal::Interrupted),
        started,
        expires,
        t.stop_read_request(StopReadPurpose::Resume).unwrap(),
    );
    let result = late_after_lock(&d, expires, |conn| {
        resume_verified_attempt(&conn, &t.reference, read, |commit| commit())
    });
    assert_eq!(
        result.err(),
        Some(Refusal::NotEligible),
        "resume committed after caller deadline"
    );
    let saved = read_pending_attempt(&c, HOST, THREAD).unwrap().unwrap();
    assert_eq!(saved.reference, t.reference);
    assert_eq!(saved.phase, Phase::Interrupted);
    assert_eq!(hold_count(&c), 1);
    let started = std::time::Instant::now();
    let expires = started + Duration::from_millis(100);
    let proof = FreshStopProof::test_sample_before(
        post(&f, StopTerminal::Interrupted),
        started,
        expires,
        saved.stop_read_request(StopReadPurpose::Resume).unwrap(),
    );
    // Even the final fact gate itself can be delayed: commit must retain the same deadline.
    // The outer callback runs, but the proof-deadline wrapper prevents entry
    // into actual SQLite COMMIT. The receipt layer can only use the latter.
    let commit_entered = std::cell::Cell::new(false);
    assert_eq!(
        resume_verified_attempt_observed(&c, &saved.reference, proof, &commit_entered, |commit| {
            thread::sleep(
                expires.saturating_duration_since(std::time::Instant::now())
                    + Duration::from_millis(10),
            );
            commit()
        })
        .err(),
        Some(Refusal::NotEligible)
    );
    assert!(
        !commit_entered.get(),
        "wrapper entered but actual COMMIT did not"
    );
    assert_eq!(hold_count(&c), 1);
    assert_eq!(
        read_pending_attempt(&c, HOST, THREAD)
            .unwrap()
            .unwrap()
            .reference,
        saved.reference
    );
    let new_proof = FreshStopProof::test_sample(
        post(&f, StopTerminal::Interrupted),
        std::time::Instant::now(),
        saved.stop_read_request(StopReadPurpose::Resume).unwrap(),
    );
    let committed = std::cell::Cell::new(false);
    let resumed =
        resume_verified_attempt_observed(&c, &saved.reference, new_proof, &committed, |commit| {
            commit()
        })
        .unwrap();
    assert!(
        committed.get(),
        "actual COMMIT entered on verified explicit retry"
    );
    assert_eq!(resumed.phase, Phase::Resumed);
    assert_eq!(hold_count(&c), 0);
}

#[test]
fn stop239_existing_writer_and_stop_claim_are_mutually_exclusive() {
    use crate::database::dao::codex_actions::{
        claim_write_right_conn, clear_write_claim_conn, set_queue_pause_conn,
    };
    let (d, c) = prepared();
    let other = db(&d);
    for (id, thread) in [("old-writer", THREAD), ("other-writer", OTHER)] {
        c.execute(
            "INSERT INTO codex_actions(action_id,device_id,device_name,thread_id,kind,payload_hash,client_message_id,state,route,created_at,updated_at)
             VALUES (?1,'d','phone',?2,'send','hash','message','reserved','desktop_ipc',1,1)",
            params![id, thread],
        ).unwrap();
    }
    let f = fixture(identity(THREAD, "turn-1"), false);
    assert!(claim_write_right_conn(&other, "old-writer", 2).unwrap());
    assert!(matches!(
        begin_windows_stop_attempt(&c, &f, |commit| commit()),
        Err(Refusal::Held)
    ));
    assert_eq!(hold_count(&c), 0);
    clear_write_claim_conn(&other, "old-writer").unwrap();
    // The native local FIFO freeze uses this same claimed right. Its claim
    // winning before Stop must also prevent this hold from being acquired.
    c.execute(
        "UPDATE codex_actions SET route='desktop_native_queue' WHERE action_id='old-writer'",
        [],
    )
    .unwrap();
    assert!(claim_write_right_conn(&other, "old-writer", 3).unwrap());
    assert!(matches!(
        begin_windows_stop_attempt(&c, &f, |commit| commit()),
        Err(Refusal::Held)
    ));
    // An already finalized action is not an in-flight writer even if an old
    // claim timestamp remained; the Stop's current formal proof still controls.
    c.execute(
        "UPDATE codex_actions SET state='accepted' WHERE action_id='old-writer'",
        [],
    )
    .unwrap();
    // Unrelated manual hold precedes Stop; the old writer could historically bypass that hold.
    set_queue_pause_conn(&c, THREAD, "manual", "m", None, 1).unwrap();
    let _claim = start(&c, &f);
    // Both legacy IPC (including async/group answers) and native FIFO claim
    // lose against an existing Stop hold.
    c.execute("UPDATE codex_actions SET state='reserved', route='desktop_ipc', kind='async_question' WHERE action_id='old-writer'", []).unwrap();
    assert!(!claim_write_right_conn(&other, "old-writer", 4).unwrap());
    c.execute("UPDATE codex_actions SET route='desktop_native_queue', kind='send' WHERE action_id='old-writer'", []).unwrap();
    assert!(!claim_write_right_conn(&other, "old-writer", 4).unwrap());
    assert!(
        crate::database::dao::codex_actions::thread_has_stop_protection_conn(&c, THREAD).unwrap()
    );
    assert!(
        !crate::database::dao::codex_actions::thread_has_stop_protection_conn(&c, OTHER).unwrap()
    );
    assert!(
        crate::database::dao::codex_actions::stop_pause_rows_conn(&c, THREAD)
            .unwrap()
            .is_empty()
    );
    assert!(
        crate::database::dao::codex_actions::threads_with_stop_facts_conn(&c)
            .unwrap()
            .contains(&THREAD.to_string())
    );
    assert!(claim_write_right_conn(&other, "other-writer", 3).unwrap());
    assert_eq!(hold_count(&c), 1);
}

// #239 T4: authorization can disappear between HTTP admission and the
// actual authenticated transaction commit. Refusal must not commit either a
// terminal observation or the assertion that an old worker cannot late-write.
#[test]
fn stop239_guarded_reconcile_and_finish_roll_back_on_commit_refusal() {
    let (_root, c) = prepared();
    let f = fixture(identity(THREAD, "target"), false);
    let claim = start(&c, &f);
    let k = claim.record().reference().clone();
    let worker = claim.into_worker();
    drop(
        worker
            .boundary()
            .try_enter(std::time::Instant::now() + Duration::from_secs(1))
            .unwrap(),
    );
    let completed = worker.completed().unwrap();
    assert_eq!(
        mark_dispatch_finished_guarded(&c, &k, &completed, |_| Err(Refusal::NotEligible)).err(),
        Some(Refusal::NotEligible)
    );
    let unchanged = read_attempt(&c, &k.target).unwrap().unwrap();
    assert_eq!(unchanged.reference(), &k);
    assert!(!unchanged.dispatch_done());
    assert_eq!(hold_count(&c), 1);

    let proof = post(&f, StopTerminal::OtherTerminal);
    let sampled = FreshStopProof::test_sample(
        proof.clone(),
        std::time::Instant::now(),
        unchanged
            .stop_read_request(StopReadPurpose::ObserveTerminal)
            .unwrap(),
    );
    assert_eq!(
        record_terminal_guarded(&c, &k, sampled, |_| Err(Refusal::NotEligible)).err(),
        Some(Refusal::NotEligible)
    );
    let unchanged = read_attempt(&c, &k.target).unwrap().unwrap();
    assert_eq!(unchanged.reference(), &k);
    assert_eq!(unchanged.phase(), Phase::Claimed);
    assert_eq!(hold_count(&c), 1);

    let finished = mark_dispatch_finished_guarded(&c, &k, &completed, |commit| commit()).unwrap();
    let sampled = FreshStopProof::test_sample(
        proof,
        std::time::Instant::now(),
        finished
            .stop_read_request(StopReadPurpose::ObserveTerminal)
            .unwrap(),
    );
    let natural =
        record_terminal_guarded(&c, finished.reference(), sampled, |commit| commit()).unwrap();
    assert_eq!(natural.phase(), Phase::TerminalVerified);
    assert!(natural.dispatch_done());
    assert_eq!(hold_count(&c), 1);
}

/// Test-only cross-DAO fixture: real dedicated claim, terminal proof and worker
/// completion. It deliberately stops before the explicit scoped resume.
#[cfg(windows)]
pub(crate) fn prepare_native_fifo_review_fixture(
    c: &Connection,
    thread: &str,
) -> (AttemptRef, StopProof) {
    c.execute(
        "INSERT OR REPLACE INTO settings(key,value) VALUES('remote.host_id',?1)",
        [HOST],
    )
    .unwrap();
    let f = fixture(identity(thread, "native-fifo-stop-turn"), false);
    let claim = start(c, &f);
    let orig = claim.record().reference().clone();
    let worker = claim.into_worker();
    let entered = worker
        .boundary()
        .try_enter(std::time::Instant::now() + Duration::from_secs(2))
        .unwrap();
    let r = record_dispatch(c, &orig, &worker, DispatchObservation::MayHaveActed).unwrap();
    drop(entered);
    let r = mark_dispatch_finished(c, r.reference(), &worker.completed().unwrap()).unwrap();
    let proof = post(&f, StopTerminal::OtherTerminal);
    let sample = FreshStopProof::test_sample(
        proof.clone(),
        std::time::Instant::now(),
        r.stop_read_request(StopReadPurpose::ObserveTerminal)
            .unwrap(),
    );
    let terminal = record_terminal(c, r.reference(), sample).unwrap();
    assert_eq!(terminal.phase(), Phase::TerminalVerified);
    assert!(terminal.dispatch_done());
    (terminal.reference().clone(), proof)
}

#[cfg(windows)]
pub(crate) fn resume_native_fifo_review_fixture(
    c: &Connection,
    reference: &AttemptRef,
    proof: StopProof,
) {
    let a = read_attempt(c, &reference.target).unwrap().unwrap();
    let sample = FreshStopProof::test_sample(
        proof,
        std::time::Instant::now(),
        a.stop_read_request(StopReadPurpose::Resume).unwrap(),
    );
    let resumed = resume_verified_attempt(c, reference, sample, |commit| commit()).unwrap();
    assert_eq!(resumed.phase(), Phase::Resumed);
}
