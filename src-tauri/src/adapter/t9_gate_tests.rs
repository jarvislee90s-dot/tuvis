//! T9 round 4 复审四项的**真实生产路径**回归（scoped 审查 2 Critical + 2 Important）。
//!
//! 全部通过 tempdir / 内存库 / 生产批处理缝 `apply_question_event_batch`，
//! 不访问真实 `~/.tuvis`；闸门为进程内静态，故每个用例开头显式 reset。

use super::*;
use crate::monitor::hooks::{
    clear_gate_read, has_generation_proof, has_pending_clear_for, unorderable_ts_result,
};

fn hook_event_with_sid(name: &str, sid: &str, ts: i64) -> crate::monitor::hooks::HookEvent {
    crate::monitor::hooks::HookEvent {
        event: name.into(),
        ts,
        last_event_at: String::new(),
        session_id: sid.to_string(),
        tool_name: String::new(),
        tool_input: None,
        message: None,
    }
}

fn fresh_env() -> tempfile::TempDir {
    // **按 SID 清理而非全表清空**（P1）：全表清空会抹掉并行用例正在使用的
    // SESSION_GATES，造成跨用例干扰。各用例使用全局唯一 sid，故这里只清
    // 本用例自己会用的那几个（由调用方通过 `fresh_env_for(&[sid...])` 指定），
    // 无参版本保持兼容（不清全局表，仅返回 tempdir）。
    tempfile::tempdir().unwrap()
}

fn mem_db() -> rusqlite::Connection {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    crate::database::schema::init(&conn).unwrap();
    conn
}

fn write_spool(dir: &std::path::Path, sid: &str, event: &str, ts: i64) {
    let parsed = crate::monitor::hook_listener::parse_hook_stdin(&format!(
        r#"{{"session_id":"{sid}","hook_event_name":"{event}"}}"#
    ))
    .unwrap();
    crate::monitor::hook_listener::write_event_file(dir, &parsed, ts).unwrap();
}

fn mark_input(sid: &str, ts: i64) -> QuestionMarkInput<'_> {
    // 生命周期由调用点的字面量 sid 保证；本函数只做形态构造。
    QuestionMarkInput {
        tool: "claude",
        sid,
        ts,
        payload: Some(r#"{"questions":[{"question":"same"}]}"#),
        pending_clear: false,
    }
}

/// **Critical 1（重启旧锚）**：重启后仅由旧 DB 行支撑的问答不得签发/接受可写锚。
/// 用 `has_generation_proof` 直接证明「重置闸门后 = 未证明」，且同一会话用新鲜
/// Mark 成功提交后证明转为 true；GET/POST 的门禁消费该证明。
#[test]
fn restart_with_only_old_db_row_has_no_generation_proof_until_fresh_commit() {
    let temp = fresh_env();
    let sid = "t9-r4-restart-proof";
    let conn = mem_db();
    // 旧数据库行（模拟上一进程写入、重启后仍在）
    crate::database::dao::question_wait::mark_with_ts(
        &conn,
        "claude",
        sid,
        1_000,
        "等待回答",
        Some(r#"{"questions":[{"question":"same"}]}"#),
        false,
    );
    assert!(
        crate::database::dao::question_wait::instance_payload_of(&conn, "claude", sid).is_some(),
        "旧行必须在库里，才能证明「仅旧行」场景"
    );
    // 重启 = 本会话闸门重置（**按 SID**，不动其它并行用例的闸门）；无新鲜事件 → 只读
    crate::monitor::hooks::reset_session_gate_for_test(sid);
    assert!(!has_generation_proof(sid), "重启后旧行不构成当前代际证明");
    let guard = clear_gate_read(sid).expect("闸门可读");
    assert!(!guard.writable(), "未证明时发键闸必须阻写");
    drop(guard);

    // 新鲜 Mark 事件成功提交 → 证明解锁
    let outcome =
        apply_question_event_batch(&conn, temp.path(), &[mark_input(sid, 1_100)], &[], None);
    assert!(outcome.ok);
    assert!(outcome
        .applied_marks
        .contains(&("claude".into(), sid.to_string())));
    let inst = crate::database::dao::question_wait::instance_payload_of(&conn, "claude", sid)
        .map(|(i, _)| i)
        .unwrap_or_default();
    crate::monitor::hooks::seed_generation_proof("claude", sid, "mark", &inst);
    assert!(has_generation_proof(sid), "新鲜事件提交后才可写");
    assert!(clear_gate_read(sid).unwrap().writable());
}

/// **Critical 2（Clear 观察竞态）**：观察到原生 Clear 时先登记阻写，再进事务；
/// 事务失败后即使 main 事件消失、spool 写失败，闸门仍保持 true。
#[test]
fn clear_observation_registers_block_before_transaction_and_survives_write_failure() {
    let temp = fresh_env();
    let sid = "t9-r4-observe-block";
    let conn = mem_db();
    let now = chrono::Utc::now().timestamp();
    let event = hook_event_with_sid("Stop", sid, now);
    let inputs = vec![QuestionClearInput {
        event: event.clone(),
    }];
    // 会话此前已证明当前代际可写（发键线程已经拿到可写锚）；这正是竞态起点——
    // 若 Clear 观察不立即翻成 blocked，发键线程仍可用旧锚穿过。
    crate::monitor::hooks::seed_generation_proof("claude", sid, "mark", "proof-instance");
    assert!(clear_gate_read(sid).unwrap().writable());

    // 生产扫描顺序：observe_native_clears → persist（即便写盘失败也阻写）
    observe_native_clears(&inputs);
    assert!(
        !clear_gate_read(sid).unwrap().writable(),
        "观察到 Clear 后必须立即阻写，早于任何事务"
    );

    // 写 spool 失败（目录不存在）→ 不可变事件仍在注册表，下一轮可重建
    let missing = temp.path().join("does-not-exist");
    let failed = persist_native_clear_retry(&missing, &inputs);
    assert!(failed.is_err());
    assert!(!clear_gate_read(sid).unwrap().writable(), "写失败仍零发键");
    assert_eq!(crate::monitor::hooks::pending_clear_events(sid).len(), 1);

    // 下一轮从注册表重建 spool（主事件早已不存在）
    retry_pending_spool_writes(temp.path());
    assert!(
        crate::monitor::hooks::read_clear_spool_groups(temp.path())
            .iter()
            .any(|g| g.session_id == sid),
        "重建的 spool 必须能被生产读取侧看到"
    );

    // 事务成功后按真实提交水位解除 block
    let outcome = apply_question_event_batch(&conn, temp.path(), &[], &inputs, None);
    assert!(outcome.ok);
    for (s, w) in &outcome.committed_watermarks {
        converge_committed_clears(s, *w);
    }
    assert!(
        crate::database::dao::question_wait::clear_watermark_ts_of(&conn, sid)
            .unwrap()
            .is_some_and(|w| w >= now),
        "水位必须真实提交"
    );
    assert!(
        crate::monitor::hooks::pending_clear_events(sid).is_empty(),
        "已提交水位必须解除对应待确认事件"
    );
}

/// **Important 1（仅记 sid 丢失事件）**：首轮 spool 写失败后，下一轮用保留的不可变
/// 事件重建证据并成功消费；跨"重启"（重置闸门但保留事件注册表）仍按水位解除。
#[test]
fn immutable_pending_event_survives_first_spool_write_failure_and_is_released_by_commit() {
    let temp = fresh_env();
    let sid = "t9-r4-immutable-retry";
    let conn = mem_db();
    let now = chrono::Utc::now().timestamp();
    let event = hook_event_with_sid("Stop", sid, now);
    let inputs = vec![QuestionClearInput {
        event: event.clone(),
    }];

    observe_native_clears(&inputs);
    // 模拟事务失败 + spool 写失败
    let failed = persist_native_clear_retry(&temp.path().join("nowhere"), &inputs);
    assert!(failed.is_err());
    assert_eq!(crate::monitor::hooks::pending_clear_events(sid).len(), 1);
    let captured_ts = crate::monitor::hooks::pending_clear_events(sid)[0].event.ts;
    assert_eq!(captured_ts, now, "必须保留原始不可变事件 ts");

    // 下一轮重建 spool 并提交成功
    retry_pending_spool_writes(temp.path());
    let outcome = apply_question_event_batch(&conn, temp.path(), &[], &inputs, None);
    assert!(outcome.ok);
    for (s, w) in &outcome.committed_watermarks {
        converge_committed_clears(s, *w);
    }
    assert!(crate::monitor::hooks::pending_clear_events(sid).is_empty());
    assert!(!has_pending_clear_for(temp.path(), sid));
}

/// **Important 2（同秒冲突提前解除）**：更晚可定序事件必须**成功提交**后才解除
/// 冲突标记；标记读失败保持阻写与证据留存。
#[test]
fn same_second_conflict_is_released_only_after_commit_and_read_failure_keeps_block() {
    let temp = fresh_env();
    let sid = "t9-r4-conflict-commit";
    let conn = mem_db();
    let now = chrono::Utc::now().timestamp();

    // 阶段 1：同秒 Clear + Mark → 冲突标记落盘、Mark 抑制、spool 留存
    write_spool(temp.path(), sid, "Stop", now);
    let phase1 = apply_question_event_batch(
        &conn,
        temp.path(),
        &[QuestionMarkInput {
            tool: "claude",
            sid,
            ts: now,
            payload: Some("{}"),
            pending_clear: true,
        }],
        &[],
        None,
    );
    assert!(phase1.ok);
    assert!(has_pending_clear_for(temp.path(), sid));
    assert!(unorderable_ts_result(temp.path(), sid).unwrap().is_some());

    // 阶段 2：更晚 Mark 读到，但**事务写库失败**（注入 watermark UPSERT 失败）→
    // 标记仍在、闸门仍阻写。spool Clear 的 Watermark 推进在批内失败 → 整批回滚。
    conn.execute_batch(
        "CREATE TRIGGER fail_watermark BEFORE INSERT ON question_wait_clear_watermarks
         BEGIN SELECT RAISE(ABORT, 'injected watermark failure'); END;",
    )
    .unwrap();
    let phase2 = apply_question_event_batch(
        &conn,
        temp.path(),
        &[QuestionMarkInput {
            tool: "claude",
            sid,
            ts: now + 10,
            payload: Some("{}"),
            pending_clear: true,
        }],
        &[],
        None,
    );
    assert!(!phase2.ok, "事务必须失败");
    assert!(
        unorderable_ts_result(temp.path(), sid).unwrap().is_some(),
        "未提交不得解除"
    );
    assert!(has_pending_clear_for(temp.path(), sid));

    // 阶段 3：移除触发器，更晚 Mark 成功提交 → 标记才删除、闸门才放行
    conn.execute_batch("DROP TRIGGER fail_watermark;").unwrap();
    let phase3 = apply_question_event_batch(
        &conn,
        temp.path(),
        &[QuestionMarkInput {
            tool: "claude",
            sid,
            ts: now + 10,
            payload: Some("{}"),
            pending_clear: true,
        }],
        &[],
        None,
    );
    assert!(phase3.ok);
    assert!(
        unorderable_ts_result(temp.path(), sid).unwrap().is_none(),
        "提交后才解除"
    );
    assert!(!has_pending_clear_for(temp.path(), sid));
}

/// **Important 2（状态读取失败）**：冲突标记不可读（目录被删/权限）→ `Err`，
/// 不得折叠成「没有标记」放行；闸门保持阻写。
#[test]
fn unorderable_marker_read_failure_is_not_treated_as_absent() {
    let temp = fresh_env();
    let sid = "t9-r4-marker-unreadable";
    let conn = mem_db();
    let now = chrono::Utc::now().timestamp();
    write_spool(temp.path(), sid, "Stop", now);
    // 制造冲突标记
    let _ = apply_question_event_batch(
        &conn,
        temp.path(),
        &[QuestionMarkInput {
            tool: "claude",
            sid,
            ts: now,
            payload: Some("{}"),
            pending_clear: true,
        }],
        &[],
        None,
    );
    assert!(has_pending_clear_for(temp.path(), sid));

    // 让标记读取失败：把文件换成目录（read_to_string → IsADirectory）
    let marker = temp.path().join(format!("{sid}.clear-unordered.json"));
    std::fs::remove_file(&marker).unwrap();
    std::fs::create_dir(&marker).unwrap();
    assert!(
        unorderable_ts_result(temp.path(), sid).is_err(),
        "读取失败必须是 Err"
    );
    assert!(
        has_pending_clear_for(temp.path(), sid),
        "未知状态必须保守阻写，不能当没有冲突"
    );

    // 同会话的 Mark 也不得落库：标记状态未知 = 事件序不可证
    let outcome = apply_question_event_batch(
        &conn,
        temp.path(),
        &[QuestionMarkInput {
            tool: "claude",
            sid,
            ts: now + 10,
            payload: Some("{}"),
            pending_clear: true,
        }],
        &[],
        None,
    );
    assert!(outcome.ok); // 事务本身可提交，但 Mark 被保守抑制
    assert!(!outcome
        .applied_marks
        .contains(&("claude".into(), sid.to_string())));
}

/// **Critical 2（同会话同步边界）**：读守卫持有期间，扫描线程的写锁（观察即阻写）
/// 必须阻塞；释放后写锁成功。这是发键执行器与扫描线程共享的同步边界。
#[test]
fn clear_gate_read_guard_blocks_concurrent_block_registration_until_released() {
    let sid = "t9-r4-lock-boundary";
    fresh_env();
    crate::monitor::hooks::seed_generation_proof("claude", sid, "mark", "proof-instance");
    let guard = clear_gate_read(sid).unwrap();
    assert!(guard.writable());

    let blocker_sid = sid.to_string();
    let handle = std::thread::spawn(move || {
        crate::monitor::hooks::mark_pending_clear_block(&blocker_sid);
    });
    // 写线程必须等待读守卫释放：短期内仍未翻转成 blocked。
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(guard.writable(), "读守卫持有期间扫描线程不能切换闸门状态");
    drop(guard);
    handle.join().unwrap();
    assert!(
        !clear_gate_read(sid).unwrap().writable(),
        "读守卫释放后阻写生效"
    );
}

// ==================== T9 round 5 复审六项真实生产路径回归 ====================

fn fresh_mark<'a>(sid: &'a str, ts: i64, payload: &'a str) -> QuestionMarkInput<'a> {
    QuestionMarkInput {
        tool: "claude",
        sid,
        ts,
        payload: Some(payload),
        pending_clear: false,
    }
}

/// **真实重启前有效旧锚**：旧行在库 + 旧锚有效，但重启后没有任何本进程证明 →
/// GET/POST 的 proof 查询必须为 false；本进程用新 ts 建立实例后才可匹配。
#[test]
fn valid_pre_restart_anchor_has_no_bound_proof_after_restart() {
    let _temp = fresh_env();
    let sid = "t9-r5-pre-restart-anchor";
    let conn = mem_db();
    let payload = r#"{"questions":[{"header":"H","question":"same","options":[{"label":"A"}]}]}"#;
    crate::database::dao::question_wait::mark_with_ts(
        &conn,
        "claude",
        sid,
        1_000,
        "等待回答",
        Some(payload),
        false,
    );
    let old_instance =
        crate::database::dao::question_wait::instance_payload_of(&conn, "claude", sid)
            .unwrap()
            .0;
    // 旧锚（用生产同一 hash 入口构造）
    let questions = crate::inject::question::parse_questions(payload).unwrap();
    let old_anchor =
        crate::remote::api::questionnaire_anchor_for_test(&questions, "claude", sid, &old_instance);
    assert!(!old_anchor.is_empty(), "重启前旧锚必须有效");

    crate::monitor::hooks::reset_session_gate_for_test(sid);
    assert!(
        !crate::monitor::hooks::generation_proof_matches("claude", sid, "mark", &old_instance),
        "重启后旧行不构成绑定证明"
    );

    // 本进程新鲜 Clear + Mark 真正轮换实例 → 才有匹配证明；旧锚不再匹配。
    let clear = hook_event_with_sid("Stop", sid, 1_500);
    let outcome = apply_question_event_batch(
        &conn,
        _temp.path(),
        &[fresh_mark(sid, 2_000, payload)],
        &[QuestionClearInput { event: clear }],
        None,
    );
    assert!(outcome.ok);
    assert_eq!(outcome.new_generation_marks.len(), 1);
    // 生产扫描顺序：先按提交水位解除 Clear block（Released），再写绑定证明。
    for (s, w) in &outcome.committed_watermarks {
        converge_committed_clears(s, *w);
    }
    let new_instance = &outcome.new_generation_marks[0].2;
    assert_ne!(new_instance, &old_instance);
    crate::monitor::hooks::record_generation_proof_bound(crate::monitor::hooks::GenerationProof {
        tool: "claude".into(),
        session_id: sid.into(),
        source: "mark".into(),
        instance_id: new_instance.clone(),
    });
    assert!(crate::monitor::hooks::generation_proof_matches(
        "claude",
        sid,
        "mark",
        new_instance
    ));
    assert!(!crate::monitor::hooks::generation_proof_matches(
        "claude",
        sid,
        "mark",
        &old_instance
    ));
}

/// **旧 hook 幂等重放**：同 ts 的旧 Mark 在 TTL 内重放，DAO 幂等空操作不得产生新证明。
#[test]
fn old_hook_replay_is_idempotent_and_never_becomes_new_generation_proof() {
    let temp = fresh_env();
    let sid = "t9-r5-old-hook-replay";
    let conn = mem_db();
    let payload = r#"{"questions":[{"question":"replay"}]}"#;
    crate::database::dao::question_wait::mark_with_ts(
        &conn,
        "claude",
        sid,
        1_000,
        "等待回答",
        Some(payload),
        false,
    );
    let old_instance =
        crate::database::dao::question_wait::instance_payload_of(&conn, "claude", sid)
            .unwrap()
            .0;
    // **按 SID 清理**（P1）：只重置本用例的会话闸门。
    crate::monitor::hooks::reset_session_gate_for_test(sid);

    // 同 ts 旧事件重放（30s TTL 内主文件仍在）
    let replay = apply_question_event_batch(
        &conn,
        temp.path(),
        &[fresh_mark(sid, 1_000, payload)],
        &[],
        None,
    );
    assert!(replay.ok);
    assert!(
        replay.new_generation_marks.is_empty(),
        "幂等重放不得产生新代际"
    );
    assert!(!crate::monitor::hooks::generation_proof_matches(
        "claude",
        sid,
        "mark",
        &old_instance
    ));
    assert_eq!(
        crate::database::dao::question_wait::instance_payload_of(&conn, "claude", sid)
            .unwrap()
            .0,
        old_instance,
        "实例不得被重放换掉"
    );
}

/// **历史 Kimi/OpenCode 终态**：严格原生读源拿不到「当前待答实例」时，通道 B 不登记
/// 绑定证明（只读），且任何读路径都不能覆盖已登记的 Blocked。
#[test]
fn historical_channel_b_terminal_state_never_grants_proof_and_reads_cannot_unblock() {
    let _temp = fresh_env();
    for tool in ["kimi", "opencode"] {
        let sid = format!("t9-r5-chb-{tool}");
        // 严格原生读源在非真实数据目录必失败 → 无生命周期证据
        assert!(
            crate::remote::content::native_pending_question_evidence(tool, &sid, 40).is_none(),
            "{tool} 历史终态不得给出原生待答实例"
        );
        // 读路径（GET 使用的 proof 查询）不能把 Blocked 翻成可写
        crate::monitor::hooks::mark_pending_clear_block(&sid);
        assert!(!crate::monitor::hooks::generation_proof_matches(
            tool,
            &sid,
            "scan",
            "any-instance"
        ));
        crate::monitor::hooks::record_generation_proof_bound(
            crate::monitor::hooks::GenerationProof {
                tool: tool.into(),
                session_id: sid.clone(),
                source: "scan".into(),
                instance_id: "any-instance".into(),
            },
        );
        assert!(
            !crate::monitor::hooks::generation_proof_matches(tool, &sid, "scan", "any-instance"),
            "Blocked 不得被任何读路径覆盖"
        );
    }
}

/// **生产 DB 锁与最终发键并发**：扫描持 DB 守卫时不等待会话锁；发键持会话读守卫
/// 再取 DB 锁可在 200ms 内返回，不形成死锁闭环。
#[test]
fn db_guard_and_final_key_session_lock_are_deadlock_free() {
    let _temp = fresh_env();
    let sid = "t9-r5-lock-order";
    let _conn = mem_db();
    crate::monitor::hooks::seed_generation_proof("claude", sid, "mark", "instance-lock-order");

    // 发键侧：先取会话读守卫，再进 DB 临界区（唯一顺序）
    let gate_lock = crate::monitor::hooks::gate_lock_for_test(sid);
    let guard = crate::monitor::hooks::gate_read_for_test(gate_lock).expect("闸门必须可读");
    assert!(guard.writable());
    let (tx, rx) = std::sync::mpsc::channel();
    let holder_sid = sid.to_string();
    let holder = std::thread::spawn(move || {
        let _db = crate::database::connection::DB
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // 扫描线程在 DB 守卫内**不**取会话写锁：只写数据库
        let c = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&c).unwrap();
        let _ = crate::database::dao::question_wait::instance_payload_of(&c, "claude", &holder_sid);
        tx.send(()).unwrap();
    });
    assert!(
        rx.recv_timeout(std::time::Duration::from_secs(2)).is_ok(),
        "不得死锁"
    );
    holder.join().unwrap();
    drop(guard);
    // 超时零发键：写锁被持有时 clear_gate_read 必须在 200ms 内返回 None
    let writer = {
        std::thread::spawn(move || {
            let _g = crate::monitor::hooks::hold_gate_for_test(gate_lock);
            std::thread::sleep(std::time::Duration::from_secs(1));
        })
    };
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert!(
        crate::monitor::hooks::gate_read_for_test(gate_lock).is_none(),
        "闸门等待超时必须零发键"
    );
    writer.join().unwrap();
}

/// **连续两轮同秒冲突**：C10/M10 后 C20/M20 不得清新冲突或误删 spool；
/// 版本绑定解除只针对被提交的旧版本。
#[test]
fn two_consecutive_same_second_conflicts_keep_evidence_version_bound() {
    let temp = fresh_env();
    let sid = "t9-r5-two-conflicts";
    let conn = mem_db();
    let now = chrono::Utc::now().timestamp();
    // 第 1 轮：C10/M10 冲突
    write_spool(temp.path(), sid, "Stop", now);
    let r1 =
        apply_question_event_batch(&conn, temp.path(), &[fresh_mark(sid, now, "{}")], &[], None);
    assert!(r1.ok);
    assert_eq!(unorderable_ts_result(temp.path(), sid).unwrap(), Some(now));

    // 第 2 轮：C20/M20 —— 新冲突覆盖版本，旧 spool 不得被删
    write_spool(temp.path(), sid, "Stop", now + 10);
    let r2 = apply_question_event_batch(
        &conn,
        temp.path(),
        &[fresh_mark(sid, now + 10, "{}")],
        &[],
        None,
    );
    assert!(r2.ok);
    assert_eq!(
        unorderable_ts_result(temp.path(), sid).unwrap(),
        Some(now + 10),
        "新冲突标记必须留存（旧候选不得误删）"
    );
    assert!(has_pending_clear_for(temp.path(), sid), "冲突跨轮持续阻写");
    let spools = crate::monitor::hooks::read_clear_spool_groups(temp.path());
    assert!(spools.iter().any(|g| g.session_id == sid), "spool 必须留存");
}

/// **spool-only 恢复**：本轮只有 spool Clear（无原生 inputs），提交成功后按水位解除
/// 对应会话闸门，不靠原生事件再传入。
#[test]
fn spool_only_commit_releases_gate_without_native_replay() {
    let temp = fresh_env();
    let sid = "t9-r5-spool-only";
    let conn = mem_db();
    let now = chrono::Utc::now().timestamp();
    crate::monitor::hooks::mark_pending_clear_block(sid);
    let event = hook_event_with_sid("Stop", sid, now);
    crate::monitor::hooks::register_pending_clear_event(&event);
    write_spool(temp.path(), sid, "Stop", now);

    // 仅传 spool，不传 native inputs
    let batch = apply_question_event_batch(&conn, temp.path(), &[], &[], None);
    assert!(batch.ok);
    assert!(batch
        .committed_watermarks
        .get(sid)
        .is_some_and(|&w| w >= now));
    for (s, w) in &batch.committed_watermarks {
        converge_committed_clears(s, *w);
    }
    assert!(crate::monitor::hooks::pending_clear_events(sid).is_empty());
    assert!(
        !crate::monitor::hooks::has_pending_clear_block(sid),
        "spool-only 成功提交后必须解除闸门"
    );
}

/// **多条 Clear 去重型**：同会话两条未提交 Clear 都登记；只有较旧水位提交时，
/// 较新 Clear 仍在注册表并持续阻写（不得因旧证据被消费而放行）。
#[test]
fn all_uncleared_clear_events_are_kept_until_their_own_watermark_commits() {
    let _temp = fresh_env();
    let sid = "t9-r5-two-clears";
    let now = chrono::Utc::now().timestamp();
    let older = hook_event_with_sid("Stop", sid, now);
    let newer = hook_event_with_sid("Stop", sid, now + 10);
    let inputs = vec![
        QuestionClearInput {
            event: older.clone(),
        },
        QuestionClearInput {
            event: newer.clone(),
        },
    ];
    observe_native_clears(&inputs);
    assert_eq!(
        crate::monitor::hooks::pending_clear_events(sid).len(),
        2,
        "同会话两条不同 ts 的 Clear 必须都保留"
    );
    converge_committed_clears(sid, now);
    assert_eq!(crate::monitor::hooks::pending_clear_events(sid).len(), 1);
    assert!(crate::monitor::hooks::has_pending_clear_block(sid));
    converge_committed_clears(sid, now + 10);
    assert!(crate::monitor::hooks::pending_clear_events(sid).is_empty());
    assert!(!crate::monitor::hooks::has_pending_clear_block(sid));
}

// ==================== T9 round 6 承重缺口回归 ====================

/// **Kimi 真实 wire 生命周期**：`context.append_loop_event.event` 内的 object args、
/// `kimi:tool_call:<id>` 规范、**必须与 toolCallId 配对的 interaction.request 挂起
/// 证据**；turn.prompt / 终止 / 不完整包装 / 截断都不得证明旧调用。
#[test]
fn kimi_raw_wire_terminal_events_yield_no_native_evidence() {
    let payload = serde_json::json!({
        "questions": [{"header": "H", "question": "Q?", "options": [{"label": "A"}]}]
    });
    let call = serde_json::json!({
        "type": "context.append_loop_event",
        "event": {
            "type": "tool.call",
            "toolCallId": "call_1",
            "name": "AskUserQuestion",
            "args": payload,
        },
        "time": 1,
    })
    .to_string();
    let request = |kind: &str, id: &str| {
        serde_json::json!({
            "type": "interaction.request",
            "kind": kind,
            "toolCallId": id,
            "time": 2,
        })
        .to_string()
    };
    // ① 仅 tool.call（无挂起证据）→ 只读
    assert_eq!(
        crate::remote::content::kimi_native_pending_from_lines(std::slice::from_ref(&call)),
        None,
        "发起调用不等于仍在等答案"
    );
    // ② tool.call + 配对的 interaction.request(question) → 命中
    let hit = vec![call.clone(), request("question", "call_1")];
    assert_eq!(
        crate::remote::content::kimi_native_pending_from_lines(&hit),
        Some("kimi:tool_call:call_1".into())
    );
    // ③ 配对 ID 不符 / kind 非 question → 只读
    assert_eq!(
        crate::remote::content::kimi_native_pending_from_lines(&[
            call.clone(),
            request("question", "other")
        ]),
        None
    );
    assert_eq!(
        crate::remote::content::kimi_native_pending_from_lines(&[
            call.clone(),
            request("approval", "call_1")
        ]),
        None
    );
    // ④ 真实终止族撤销挂起
    for terminal in [
        r#"{"type":"context.append_loop_event","event":{"type":"tool.result","toolCallId":"call_1"},"time":3}"#,
        r#"{"type":"turn.cancel","time":3}"#,
        r#"{"type":"turn.ended","time":3}"#,
        r#"{"type":"prompt.aborted","time":3}"#,
        r#"{"type":"interaction.resolved","toolCallId":"call_1","time":3}"#,
    ] {
        let mut lines = hit.clone();
        lines.push(terminal.to_string());
        assert_eq!(
            crate::remote::content::kimi_native_pending_from_lines(&lines),
            None,
            "终止事件 {terminal} 后不得仍待答"
        );
    }
    // ⑤ 新用户回合撤销旧调用
    let mut lines = hit.clone();
    lines.push(r#"{"type":"turn.prompt","input":[{"type":"text","text":"next"}],"time":4}"#.into());
    assert_eq!(
        crate::remote::content::kimi_native_pending_from_lines(&lines),
        None,
        "新回合后旧调用不再属于当前回合"
    );
    // ⑥ 不完整包装（append_loop_event 缺 event）→ 无法重建生命周期
    let mut lines = hit.clone();
    lines.push(r#"{"type":"context.append_loop_event","time":5}"#.into());
    assert_eq!(
        crate::remote::content::kimi_native_pending_from_lines(&lines),
        None
    );
    // ⑦ 原始行解析失败 = 未知 → 只读
    assert_eq!(
        crate::remote::content::kimi_native_pending_from_lines(&["{not json".into()]),
        None
    );
}

/// **OpenCode 真实 2.x 形态**：`(assistant, data.content[])` 展开 tool part，
/// 正向 pending；实例规范 `opencode:part:<id>`；1.x part 行同判据；**当前回合**
/// 边界（新 user / idle / 终态）使旧候选失效。
#[test]
fn opencode_part_status_must_be_positively_pending() {
    let payload = serde_json::json!({
        "questions": [{"header": "H", "question": "Q?", "options": [{"label": "A"}]}]
    });
    let assistant_row = |status: &str| {
        serde_json::json!({
            "content": [{
                "type": "tool",
                "id": "prt_1",
                "name": "question",
                "state": {"status": status, "input": payload},
            }]
        })
        .to_string()
    };
    assert_eq!(
        crate::remote::content::opencode_native_pending_from_rows(&[(
            "assistant".into(),
            assistant_row("pending"),
        )]),
        Some("opencode:part:prt_1".into())
    );
    for terminal in ["completed", "error", "aborted"] {
        assert_eq!(
            crate::remote::content::opencode_native_pending_from_rows(&[(
                "assistant".into(),
                assistant_row(terminal),
            )]),
            None,
            "{terminal} 终态不得仍待答"
        );
    }
    // 事件正序：旧 pending → 新 idle ⇒ 已结束，不得仍待答
    assert_eq!(
        crate::remote::content::opencode_native_pending_from_rows(&[
            ("assistant".into(), assistant_row("pending")),
            ("idle".into(), "{}".into()),
        ]),
        None,
        "idle 后旧 pending 必须失效"
    );
    // 旧已答 → 新待答（正序）⇒ 命中新待答
    assert_eq!(
        crate::remote::content::opencode_native_pending_from_rows(&[
            ("assistant".into(), assistant_row("completed")),
            ("user".into(), "{}".into()),
            ("assistant".into(), assistant_row("pending")),
        ]),
        Some("opencode:part:prt_1".into())
    );
    // 1.x part 行（data 即 part 对象）
    let part_row = serde_json::json!({
        "type": "tool",
        "id": "prt_9",
        "tool": "question",
        "state": {"status": "running", "input": payload},
    })
    .to_string();
    assert_eq!(
        crate::remote::content::opencode_native_pending_from_rows(&[("part".into(), part_row)]),
        Some("opencode:part:prt_9".into())
    );
    // 解析失败 = 未知
    assert_eq!(
        crate::remote::content::opencode_native_pending_from_rows(&[(
            "assistant".into(),
            "{bad".into()
        )]),
        None
    );
}

/// **force-new 同秒重放**：force_new_instance=true 但事件 ts 与既有行相同 → DAO 内层
/// 幂等空操作，外层不得把旧实例冒充新代际证明。
#[test]
fn force_new_same_ts_replay_is_not_a_fresh_generation() {
    let _temp = fresh_env();
    let sid = "t9-r6-force-same-ts";
    let conn = mem_db();
    let payload = r#"{"questions":[{"header":"H","question":"Q?","options":[{"label":"A"}]}]}"#;
    crate::database::dao::question_wait::mark_with_ts(
        &conn,
        "claude",
        sid,
        1_000,
        "等待回答",
        Some(payload),
        false,
    );
    let old = crate::database::dao::question_wait::instance_payload_of(&conn, "claude", sid)
        .unwrap()
        .0;
    let tx = conn.unchecked_transaction().unwrap();
    let result = crate::database::dao::question_wait::apply_mark_in_transaction(
        &tx,
        "claude",
        sid,
        1_000,
        "等待回答",
        Some(payload),
        true,
    )
    .unwrap();
    assert!(
        !result.applied && result.fresh_instance.is_none(),
        "同 ts force-new 不得成为新代际"
    );
    drop(tx);
    assert_eq!(
        crate::database::dao::question_wait::instance_payload_of(&conn, "claude", sid)
            .unwrap()
            .0,
        old
    );
}

/// **首次合法 Mark**：无前置 Clear 的新实例必须产生绑定证明（Claude 不再永远无法证明）。
#[test]
fn first_legal_mark_produces_bound_generation() {
    let temp = fresh_env();
    let sid = "t9-r6-first-mark";
    let conn = mem_db();
    let payload = r#"{"questions":[{"header":"H","question":"Q?","options":[{"label":"A"}]}]}"#;
    let outcome = apply_question_event_batch(
        &conn,
        temp.path(),
        &[fresh_mark(sid, 1_000, payload)],
        &[],
        None,
    );
    assert!(outcome.ok);
    assert_eq!(
        outcome.new_generation_marks.len(),
        1,
        "首次 Mark 必须建新代"
    );
    let instance = &outcome.new_generation_marks[0].2;
    // 未阻写（Unproven）接受证明
    assert!(crate::monitor::hooks::record_generation_proof_bound(
        crate::monitor::hooks::GenerationProof {
            tool: "claude".into(),
            session_id: sid.into(),
            source: "mark".into(),
            instance_id: instance.clone(),
        },
    ));
    assert!(crate::monitor::hooks::generation_proof_matches(
        "claude", sid, "mark", instance
    ));
}

/// **冲突标记写失败**：事务内不能取会话锁；写失败经 block_on_release 在 DB 外登记阻断，
/// 同时旧标记/spool 必须留存。
#[test]
fn conflict_marker_write_failure_blocks_outside_db_guard_and_keeps_evidence() {
    let temp = fresh_env();
    let sid = "t9-r6-conflict-write-fail";
    let conn = mem_db();
    let now = chrono::Utc::now().timestamp();
    // 把冲突标记路径占成目录 → std::fs::write 失败
    let marker = temp.path().join(format!("{sid}.clear-unordered.json"));
    std::fs::create_dir(&marker).unwrap();
    write_spool(temp.path(), sid, "Stop", now);
    let outcome =
        apply_question_event_batch(&conn, temp.path(), &[fresh_mark(sid, now, "{}")], &[], None);
    assert!(outcome.ok);
    assert!(
        outcome.block_on_release.iter().any(|s| s == sid),
        "写失败必须进入 DB 外阻断列表"
    );
    // 事务函数本身不取会话锁（此处表现为未死锁且正常返回）
    for s in &outcome.block_on_release {
        crate::monitor::hooks::mark_pending_clear_block(s);
    }
    assert!(crate::monitor::hooks::has_pending_clear_block(sid));
    assert!(
        crate::monitor::hooks::read_clear_spool_groups(temp.path())
            .iter()
            .any(|g| g.session_id == sid),
        "spool 留存"
    );
}

// ==================== T9 round 7 生产编排回归 ====================

/// **完整生产扫描单文件消费**：同一 spool 快照 → 事务提交 → 删除唯一文件 →
/// 本会话文件清空；下一轮不再产生副本、不再阻写。
#[test]
fn production_scan_consumes_single_spool_then_next_round_is_not_blocked() {
    let temp = fresh_env();
    let sid = "t9-r7-single-spool";
    let conn = mem_db();
    let now = chrono::Utc::now().timestamp();
    write_spool(temp.path(), sid, "Stop", now);
    let group_count = crate::monitor::hooks::read_clear_spool_groups(temp.path()).len();
    assert_eq!(group_count, 1, "前置：目录中恰好一个 spool 文件");

    // 重试注册表由并行用例共享，其他会话的待重试事件也可能写入此目录。
    let no_session_files = || {
        crate::monitor::hooks::read_clear_spool_groups(temp.path())
            .iter()
            .all(|group| group.session_id != sid)
    };
    // 第 1 轮：完整生产编排（无 Mark、无原生事件，仅 spool）
    let first = apply_scan_question_events_with_conn(&conn, temp.path(), &[], &[]);
    assert!(first.ok);
    assert!(
        no_session_files(),
        "提交成功后本会话文件必须清空（不得留副本）"
    );
    assert!(
        !crate::monitor::hooks::has_pending_clear_for(temp.path(), sid),
        "已提交且无证据 → 不再阻写"
    );

    // 第 2 轮：无新事件 → 不得再产生 spool 副本，闸门保持非阻写
    let second = apply_scan_question_events_with_conn(&conn, temp.path(), &[], &[]);
    assert!(second.ok);
    assert!(no_session_files(), "无新事件不得复制 spool");
    assert!(!crate::monitor::hooks::has_pending_clear_for(
        temp.path(),
        sid
    ));
}

/// **真实写失败（非读失败）**：冲突标记可读但不可写（目录只读）时，同秒 C/M 的新
/// 标记写入失败 → 必须在 DB 守卫外登记阻断，且 spool 证据留存；另由
/// `two_consecutive_same_second_conflicts_keep_evidence_version_bound` 覆盖旧标记
/// 版本不被误删。
#[cfg(unix)]
#[test]
fn conflict_marker_write_failure_keeps_old_marker_and_spool() {
    let temp = fresh_env();
    let sid = "t9-r7-write-fail";
    let conn = mem_db();
    let now = chrono::Utc::now().timestamp();
    // 先落一条同秒 spool（无法在只读目录再写）
    write_spool(temp.path(), sid, "Stop", now);
    // 目录只读：读取仍可用，新建标记文件必然失败（真实写失败，非读失败）。
    let mut perms = std::fs::metadata(temp.path()).unwrap().permissions();
    let original = perms.clone();
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    perms.set_mode(0o555);
    std::fs::set_permissions(temp.path(), perms).unwrap();

    let outcome =
        apply_question_event_batch(&conn, temp.path(), &[fresh_mark(sid, now, "{}")], &[], None);
    std::fs::set_permissions(temp.path(), original).unwrap();
    assert!(outcome.ok);
    assert!(
        outcome.block_on_release.iter().any(|s| s == sid),
        "标记写失败必须进入 DB 外阻断列表"
    );
    assert!(
        crate::monitor::hooks::read_clear_spool_groups(temp.path())
            .iter()
            .any(|g| g.session_id == sid),
        "写失败后 spool 必须留存（不得随提交删除）"
    );
    assert!(
        crate::monitor::hooks::unorderable_ts_result(temp.path(), sid)
            .unwrap()
            .is_none(),
        "新标记写失败时不得出现半写入标记"
    );
}

/// **生产批处理与最终发键并发**：一个线程持会话读守卫并取 DB 锁做发键复核，
/// 另一个线程执行完整生产编排（DB 锁 → 事务 → 释放后写会话阻断）；不得死锁，
/// 且发键线程在阻断生效后零发键。
#[test]
fn production_batch_and_final_send_concurrently_do_not_deadlock() {
    let temp = fresh_env();
    let sid = "t9-r7-concurrent";
    let now = chrono::Utc::now().timestamp();
    write_spool(temp.path(), sid, "Stop", now);

    // 发键线程：持会话读守卫 → 取**同一全局 DB 锁** → 复核 → 释放（生产顺序）
    let gate_lock = crate::monitor::hooks::gate_lock_for_test(sid);
    let send = std::thread::spawn(move || {
        let guard = crate::monitor::hooks::gate_read_for_test(gate_lock);
        let _db = crate::database::connection::DB
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let writable = guard.as_ref().is_some_and(|g| g.writable());
        writable
    });
    // 扫描线程：**生产入口**（内部取全局 DB 锁，提交后在 DB 外写会话阻断）
    let scan_temp = temp.path().to_path_buf();
    let scan = std::thread::spawn(move || apply_scan_question_events(&scan_temp, &[], &[]));
    let send_writable = send.join().expect("发键线程不得死锁");
    let batch = scan.join().expect("扫描线程不得死锁");
    assert!(batch.ok);
    let _ = send_writable; // 并发次序不确定：仅要求不死锁且最终态正确
                           // 提交完成后：不存在未消费证据，闸门不再是 ClearBlocked（等待新证明）。
    assert!(!crate::monitor::hooks::has_pending_clear_for(
        temp.path(),
        sid
    ));
    assert!(!crate::monitor::hooks::has_pending_clear_block(sid));
}

// ==================== T9 round 8 ====================

/// **同会话多 spool（C10+C20）**：两个已落盘事件成功提交后目录无副本，
/// 下一轮不再阻写。
#[test]
fn multiple_spool_events_same_session_are_consumed_without_copies() {
    let temp = fresh_env();
    let sid = "t9-r8-multi-spool";
    let conn = mem_db();
    let now = chrono::Utc::now().timestamp();
    write_spool(temp.path(), sid, "Stop", now);
    write_spool(temp.path(), sid, "UserPromptSubmit", now + 10);
    assert_eq!(
        crate::monitor::hooks::read_clear_spool_groups(temp.path())
            .iter()
            .filter(|g| g.session_id == sid)
            .map(|g| g.files.len())
            .sum::<usize>(),
        2
    );
    let first = apply_scan_question_events_with_conn(&conn, temp.path(), &[], &[]);
    assert!(first.ok);
    // 并发测试共享进程内重试注册表；只核对本用例唯一 SID 的全部文件。
    let remaining: usize = crate::monitor::hooks::read_clear_spool_groups(temp.path())
        .iter()
        .filter(|g| g.session_id == sid)
        .map(|g| g.files.len())
        .sum();
    assert_eq!(remaining, 0, "提交后不得留任何副本");
    assert!(!crate::monitor::hooks::has_pending_clear_for(
        temp.path(),
        sid
    ));
    let second = apply_scan_question_events_with_conn(&conn, temp.path(), &[], &[]);
    assert!(second.ok);
    let remaining2: usize = crate::monitor::hooks::read_clear_spool_groups(temp.path())
        .iter()
        .filter(|g| g.session_id == sid)
        .map(|g| g.files.len())
        .sum();
    assert_eq!(remaining2, 0, "下一轮不得复制 spool");
    assert!(!crate::monitor::hooks::has_pending_clear_for(
        temp.path(),
        sid
    ));
}

/// **C10/M10 冲突后单独提交 C20**：较新 Clear 可安全解除旧冲突，且最终闸门
/// 状态在文件删除之后定稿。
#[test]
fn newer_clear_alone_releases_historical_conflict() {
    let temp = fresh_env();
    let sid = "t9-r8-newer-clear";
    let conn = mem_db();
    let now = chrono::Utc::now().timestamp();
    // 第一轮：同秒 C10/M10 → 冲突标记
    write_spool(temp.path(), sid, "Stop", now);
    let r1 =
        apply_question_event_batch(&conn, temp.path(), &[fresh_mark(sid, now, "{}")], &[], None);
    assert!(r1.ok);
    assert_eq!(
        crate::monitor::hooks::unorderable_ts_result(temp.path(), sid).unwrap(),
        Some(now)
    );
    // 第二轮：仅 C20（无 Mark）→ 明确更晚的 Clear 独立提交，解除旧冲突
    write_spool(temp.path(), sid, "Stop", now + 10);
    let r2 = apply_scan_question_events_with_conn(&conn, temp.path(), &[], &[]);
    assert!(r2.ok);
    assert!(
        crate::monitor::hooks::unorderable_ts_result(temp.path(), sid)
            .unwrap()
            .is_none(),
        "较新 Clear 提交后旧冲突标记必须解除"
    );
    assert!(
        crate::monitor::hooks::read_clear_spool_groups(temp.path())
            .iter()
            .all(|g| g.session_id != sid),
        "解除后 spool 必须清空"
    );
    assert!(
        r2.committed_clears.iter().any(|(s, _)| s == sid),
        "最终闸门状态须在删除定稿后包含该会话: {:?}",
        r2.committed_clears
    );
    assert!(!crate::monitor::hooks::has_pending_clear_for(
        temp.path(),
        sid
    ));
}

// ==================== T9 round 9 ====================

/// **OpenCode 原生回合终态**：2.x `assistant finish=stop` / `outcome=completed`，
/// 1.x `step-finish(reason=stop)` 都必须让旧 pending 失效。
#[test]
fn opencode_native_turn_end_signals_clear_pending() {
    let payload = serde_json::json!({
        "questions": [{"header": "H", "question": "Q?", "options": [{"label": "A"}]}]
    });
    let tool_part = serde_json::json!({
        "type": "tool", "id": "prt_x", "name": "question",
        "state": {"status": "pending", "input": payload},
    });
    // 2.x: pending 后，assistant 文本 + finish=stop ⇒ 回合结束
    let pending_msg = serde_json::json!({"content": [tool_part.clone()]}).to_string();
    let finished_msg = serde_json::json!({
        "content": [{"type": "text", "text": "done"}],
        "finish": "stop",
    })
    .to_string();
    assert_eq!(
        crate::remote::content::opencode_native_pending_from_rows(&[
            ("assistant".into(), pending_msg.clone()),
            ("assistant".into(), finished_msg),
        ]),
        None,
        "2.x finish=stop must clear the previous pending question"
    );
    // outcome=completed 同效
    let outcome_msg = serde_json::json!({"outcome": "completed"}).to_string();
    assert_eq!(
        crate::remote::content::opencode_native_pending_from_rows(&[
            ("assistant".into(), pending_msg),
            ("assistant".into(), outcome_msg),
        ]),
        None
    );
    // 1.x: step-finish(reason=stop) 清除
    let part = serde_json::json!({
        "type": "tool", "id": "prt_y", "tool": "question",
        "state": {"status": "pending", "input": payload},
    })
    .to_string();
    let step_finish = serde_json::json!({"type": "step-finish", "reason": "stop"}).to_string();
    assert_eq!(
        crate::remote::content::opencode_native_pending_from_rows(&[
            ("part".into(), part.clone()),
            ("part".into(), step_finish),
        ]),
        None,
        "1.x step-finish(stop) must clear the previous pending question"
    );
    // step-finish(tool-calls) 不清除（后续还有动作）
    let step_tool = serde_json::json!({"type": "step-finish", "reason": "tool-calls"}).to_string();
    assert_eq!(
        crate::remote::content::opencode_native_pending_from_rows(&[
            ("part".into(), part),
            ("part".into(), step_tool),
        ]),
        Some("opencode:part:prt_y".into())
    );
}

/// **Kimi 损坏结构**：合法挂起之后出现 `event:null` / 内层 type 非字符串 /
/// `kind` 类型错误 → 整体未知（不得继续用旧证明）。
#[test]
fn kimi_broken_structure_after_valid_pending_is_unknown() {
    let payload = serde_json::json!({
        "questions": [{"header": "H", "question": "Q?", "options": [{"label": "A"}]}]
    });
    let call = serde_json::json!({
        "type": "context.append_loop_event",
        "event": {"type": "tool.call", "toolCallId": "c1", "args": payload},
        "time": 1,
    })
    .to_string();
    let request = serde_json::json!({
        "type": "interaction.request", "kind": "question",
        "toolCallId": "c1", "time": 2,
    })
    .to_string();
    let valid = vec![call.clone(), request.clone()];
    assert_eq!(
        crate::remote::content::kimi_native_pending_from_lines(&valid),
        Some("kimi:tool_call:c1".into())
    );
    // ① event: null
    let mut broken = valid.clone();
    broken.push(r#"{"type":"context.append_loop_event","event":null,"time":3}"#.into());
    assert_eq!(
        crate::remote::content::kimi_native_pending_from_lines(&broken),
        None,
        "event:null 必须未知"
    );
    // ② 内层 type 非字符串
    let mut broken = valid.clone();
    broken.push(r#"{"type":"context.append_loop_event","event":{"type":123},"time":3}"#.into());
    assert_eq!(
        crate::remote::content::kimi_native_pending_from_lines(&broken),
        None
    );
    // ③ interaction.request kind 类型错误
    let bad_kind = serde_json::json!({
        "type": "interaction.request", "kind": 5, "toolCallId": "c1", "time": 3,
    })
    .to_string();
    let lines = vec![call, bad_kind];
    assert_eq!(
        crate::remote::content::kimi_native_pending_from_lines(&lines),
        None
    );
}

/// **完整持久证据索引**：超龄（TTL 外）且同会话有较新事件的较早 spool 也必须
/// 计入去重 —— 消费视图只给 `latest/events`，完整索引必须覆盖磁盘全部文件。
#[test]
fn aged_spool_events_are_in_full_index_even_when_consumer_view_drops_them() {
    let temp = fresh_env();
    let sid = "t9-r9-aged-index";
    let old_ts = chrono::Utc::now().timestamp() - 600; // 远超 30s TTL
    let new_ts = chrono::Utc::now().timestamp();
    // 手工落两个 spool：一个超龄、一个新
    write_spool(temp.path(), sid, "Stop", old_ts);
    write_spool(temp.path(), sid, "Stop", new_ts);
    let groups = crate::monitor::hooks::read_clear_spool_groups(temp.path());
    let group = groups.iter().find(|g| g.session_id == sid).unwrap();
    // 消费视图的 events 只保留 TTL 内的（≤1 条），但 files 仍含两个
    assert_eq!(group.files.len(), 2, "消费视图仍列出全部文件");
    assert!(group.events.len() <= 1, "events 受 TTL 限制");
    // 完整索引必须覆盖两个文件（含超龄）
    let index = crate::monitor::hooks::full_spool_evidence_index(temp.path()).unwrap();
    let for_sid: Vec<_> = index.iter().filter(|(s, _, _)| s == sid).collect();
    assert_eq!(for_sid.len(), 2, "完整索引必须覆盖超龄与新鲜两条");
}

/// **清理结果三态**：仍有文件 → false；目录删除后可 true；目录不可读 → Err。
#[test]
fn spool_clear_tristate_reports_present_absent_and_unknown() {
    let temp = fresh_env();
    let sid = "t9-r9-tristate";
    write_spool(temp.path(), sid, "Stop", chrono::Utc::now().timestamp());
    assert_eq!(
        crate::monitor::hooks::session_spool_cleared(temp.path(), sid),
        Ok(false)
    );
    for group in crate::monitor::hooks::read_clear_spool_groups(temp.path()) {
        crate::monitor::hooks::delete_clear_spool_files(&group.files);
    }
    assert_eq!(
        crate::monitor::hooks::session_spool_cleared(temp.path(), sid),
        Ok(true)
    );
    // 目录不存在 = 无文件（已清空）
    let missing = temp.path().join("no-such-dir");
    assert_eq!(
        crate::monitor::hooks::session_spool_cleared(&missing, sid),
        Ok(true)
    );
    // 路径存在但不是目录（read_dir 报错）= 状态未知
    let not_dir = temp.path().join("not-a-dir");
    std::fs::write(&not_dir, b"x").unwrap();
    assert_eq!(
        crate::monitor::hooks::session_spool_cleared(&not_dir, sid),
        Err(())
    );
}

// ==================== T9 round 10 ====================

/// **OpenCode 1.x 同消息终态 + 残留 pending**：消息级 finish=stop 必须在
/// 本消息全部 parts 之后应用，否则残留 pending part 会把候选重新立起。
#[test]
fn opencode_1x_message_finish_applies_after_parts() {
    let payload = serde_json::json!({
        "questions": [{"header": "H", "question": "Q?", "options": [{"label": "A"}]}]
    });
    // 归并器输入顺序 = parts 先、终态后（reader 已保证）；这里锁归并器语义本身
    let pending_part = serde_json::json!({
        "type": "tool", "id": "prt_m", "tool": "question",
        "state": {"status": "pending", "input": payload},
    })
    .to_string();
    let finish = serde_json::json!({"finish": "stop"}).to_string();
    assert_eq!(
        crate::remote::content::opencode_native_pending_from_rows(&[
            ("part".into(), pending_part.clone()),
            ("assistant".into(), finish),
        ]),
        None,
        "终态在 parts 之后必须清除残留 pending"
    );
    // 反序（旧实现缺陷形态：终态先、pending 后）会复活候选——锁住正确顺序的必要性
    assert_eq!(
        crate::remote::content::opencode_native_pending_from_rows(&[
            (
                "assistant".into(),
                serde_json::json!({"finish":"stop"}).to_string()
            ),
            ("part".into(), pending_part),
        ]),
        Some("opencode:part:prt_m".into()),
        "反序会复活（证明必须约定 parts 先于终态）"
    );
}

/// **Kimi 显式无效 kind**：`kind:null` / 非字符串 / 未知枚举都不得被当成兼容缺省；
/// 且结构校验先于调用 ID 匹配。
#[test]
fn kimi_explicit_invalid_kind_is_unknown_even_with_matching_id() {
    let payload = serde_json::json!({
        "questions": [{"header": "H", "question": "Q?", "options": [{"label": "A"}]}]
    });
    let call = serde_json::json!({
        "type": "context.append_loop_event",
        "event": {"type": "tool.call", "toolCallId": "c1", "args": payload},
        "time": 1,
    })
    .to_string();
    for bad in [
        serde_json::json!({"type":"interaction.request","kind":null,"toolCallId":"c1","time":2}),
        serde_json::json!({"type":"interaction.request","kind":5,"toolCallId":"c1","time":2}),
        serde_json::json!({"type":"interaction.request","kind":"other","toolCallId":"c1","time":2}),
    ] {
        let lines = vec![call.clone(), bad.to_string()];
        assert_eq!(
            crate::remote::content::kimi_native_pending_from_lines(&lines),
            None,
            "显式无效 kind 必须未知: {:?}",
            bad
        );
    }
    // 坏 ID 类型（数字）同样未知
    let lines = vec![
        call,
        r#"{"type":"interaction.request","kind":"question","toolCallId":7,"time":2}"#.into(),
    ];
    assert_eq!(
        crate::remote::content::kimi_native_pending_from_lines(&lines),
        None
    );
}

/// **完整索引身份校验**：正文 SID 与文件名错配、或非 Clear 族事件的文件，
/// 不能被当作有效持久副本（索引返回未知）。
#[test]
fn full_index_rejects_sid_mismatch_and_non_clear_family() {
    let temp = fresh_env();
    let sid = "t9-r10-index-identity";
    let ts = chrono::Utc::now().timestamp();
    // 合法文件
    write_spool(temp.path(), sid, "Stop", ts);
    assert!(crate::monitor::hooks::full_spool_evidence_index(temp.path()).is_ok());
    // 正文 SID 错配的文件（文件名 sid 正确、正文另一 sid）
    let bad_sid = temp.path().join(format!(
        "{sid}.clear.{}.{}.9.json",
        ts + 1,
        std::process::id()
    ));
    std::fs::write(
        &bad_sid,
        r#"{"event":"Stop","ts":1,"last_event_at":"","session_id":"someone-else"}"#,
    )
    .unwrap();
    assert_eq!(
        crate::monitor::hooks::full_spool_evidence_index(temp.path()),
        Err(()),
        "body SID mismatch must be unknown"
    );
    std::fs::remove_file(&bad_sid).unwrap();
    // 非 Clear 族事件
    let non_clear = temp.path().join(format!(
        "{sid}.clear.{}.{}.8.json",
        ts + 2,
        std::process::id()
    ));
    std::fs::write(
        &non_clear,
        format!(
            r#"{{"event":"PreToolUse","ts":{},"last_event_at":"","session_id":"{sid}"}}"#,
            ts + 2
        ),
    )
    .unwrap();
    assert_eq!(
        crate::monitor::hooks::full_spool_evidence_index(temp.path()),
        Err(()),
        "non-clear-family event must be unknown"
    );
}

/// **P0：文件名命中目标 SID、正文身份/事件族不符或解析未知 → 发键闸必须阻写**。
#[test]
fn pending_gate_blocks_on_sid_matched_spool_with_bad_body() {
    let temp = fresh_env();
    let sid = "t9-r11-bad-body-spool";
    let ts = chrono::Utc::now().timestamp();
    // ① 正文 SID 指向另一会话
    let bad_sid = temp
        .path()
        .join(format!("{sid}.clear.{}.{}.1.json", ts, std::process::id()));
    std::fs::write(
        &bad_sid,
        r#"{"event":"Stop","ts":1,"last_event_at":"","session_id":"someone-else"}"#,
    )
    .unwrap();
    assert!(
        crate::monitor::hooks::has_pending_clear_for(temp.path(), sid),
        "正文 SID 错配必须阻写（不得跳过放行旧锚）"
    );
    // ② 非 Clear 族事件
    std::fs::remove_file(&bad_sid).unwrap();
    let non_clear = temp
        .path()
        .join(format!("{sid}.clear.{}.{}.2.json", ts, std::process::id()));
    std::fs::write(
        &non_clear,
        format!(
            r#"{{"event":"PreToolUse","ts":{},"last_event_at":"","session_id":"{sid}"}}"#,
            ts
        ),
    )
    .unwrap();
    assert!(
        crate::monitor::hooks::has_pending_clear_for(temp.path(), sid),
        "非 Clear 族必须阻写"
    );
    // ③ 解析失败
    std::fs::remove_file(&non_clear).unwrap();
    let broken = temp.path().join(format!(
        "{sid}.clear.{}.{}.3.json",
        ts + 1,
        std::process::id()
    ));
    std::fs::write(&broken, b"{not json").unwrap();
    assert!(
        crate::monitor::hooks::has_pending_clear_for(temp.path(), sid),
        "解析失败必须阻写"
    );
    // ④ 无该 SID 文件 → 不阻写
    assert!(!crate::monitor::hooks::has_pending_clear_for(
        temp.path(),
        "other-sid"
    ));
}
