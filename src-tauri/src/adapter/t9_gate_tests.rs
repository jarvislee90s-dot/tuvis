//! T9 round 4 复审四项的**真实生产路径**回归（scoped 审查 2 Critical + 2 Important）。
//!
//! 全部通过 tempdir / 内存库 / 生产批处理缝 `apply_question_event_batch`，
//! 不访问真实 `~/.tuvis`；闸门为进程内静态，故每个用例开头显式 reset。

use super::*;
use crate::monitor::hooks::{
    clear_gate_read, has_generation_proof, has_pending_clear_for,
    reset_pending_clear_blocks_for_test, reset_pending_clear_events_for_test,
    unorderable_ts_result,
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
    reset_pending_clear_blocks_for_test();
    reset_pending_clear_events_for_test();
    tempfile::tempdir().unwrap()
}

fn mem_db() -> rusqlite::Connection {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    crate::database::schema::init(&conn);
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
    // 重启 = 闸门重置；没有新鲜事件 → 无证明 → 只读
    reset_pending_clear_blocks_for_test();
    assert!(!has_generation_proof(sid), "重启后旧行不构成当前代际证明");
    let guard = clear_gate_read(sid).expect("闸门可读");
    assert!(!guard.writable(), "未证明时发键闸必须阻写");
    drop(guard);

    // 新鲜 Mark 事件成功提交 → 证明解锁
    let outcome = apply_question_event_batch(&conn, temp.path(), &[mark_input(sid, 1_100)], &[]);
    assert!(outcome.ok);
    assert!(outcome
        .applied_marks
        .contains(&("claude".into(), sid.to_string())));
    crate::monitor::hooks::record_generation_proof(sid); // 生产扫描路径在成功提交后调用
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
    crate::monitor::hooks::record_generation_proof(sid);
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
    let outcome = apply_question_event_batch(&conn, temp.path(), &[], &inputs);
    assert!(outcome.ok);
    converge_committed_clears(&outcome, &inputs);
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
    let outcome = apply_question_event_batch(&conn, temp.path(), &[], &inputs);
    assert!(outcome.ok);
    converge_committed_clears(&outcome, &inputs);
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
    crate::monitor::hooks::record_generation_proof(sid);
    let guard = clear_gate_read(sid).unwrap();
    assert!(guard.writable());

    let blocker_sid = sid.to_string();
    let handle = std::thread::spawn(move || {
        crate::monitor::hooks::mark_pending_clear_block(&blocker_sid);
    });
    // 写线程必须等待读守卫释放：短期内仍未翻转成 blocked。
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(
        guard.writable(),
        "读守卫持有期间扫描线程不能切换闸门状态"
    );
    drop(guard);
    handle.join().unwrap();
    assert!(
        !clear_gate_read(sid).unwrap().writable(),
        "读守卫释放后阻写生效"
    );
}
