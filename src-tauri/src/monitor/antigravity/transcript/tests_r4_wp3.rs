//! AG-P4-R4 WP3 Task 09：正文与水位共用 `normalize_jsonl` 纯解析/逻辑归并规范测试。
//! 仅使用合成脱敏字节夹具，不访问真实 transcript。
use super::*;

fn scope<'a>(root: &'a str, form: ProcessForm) -> RecordScope<'a> {
    RecordScope { root, form }
}

fn limits() -> ScanLimits {
    ScanLimits::default()
}

fn row_json(v: Value, crlf: bool) -> Vec<u8> {
    let mut line = serde_json::to_vec(&v).unwrap();
    line.extend_from_slice(if crlf { b"\r\n" } else { b"\n" });
    line
}

fn user(step: u64, id: &str, content: &str) -> Value {
    serde_json::json!({
        "step_index": step,
        "message_id": id,
        "type": "USER_INPUT",
        "status": "DONE",
        "conversation_id": "root-r4",
        "execution_form": "cli",
        "content": content,
        "created_at": "2026-12-25T01:00:00Z"
    })
}

fn planner(step: u64, id: &str, content: &str) -> Value {
    serde_json::json!({
        "step_index": step,
        "message_id": id,
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "conversation_id": "root-r4",
        "execution_form": "cli",
        "content": content,
        "created_at": "2026-12-25T01:00:01Z"
    })
}

fn completed_inputs<'a>(
    record: &'a NormalizedRecord,
    baseline_end: u64,
) -> Result<Vec<CompletedInput<'a>>, RecordError> {
    new_completed_inputs(record, baseline_end)
}

#[test]
fn agy_r4_t09_normalize_accepts_crlf_and_ignores_header_and_internal_rows() {
    let mut bytes = Vec::new();
    // 头记录无 step_index，声明本文件归属；内部类型行不是用户输入。
    bytes.extend(row_json(
        serde_json::json!({
            "type": "CONVERSATION_METADATA",
            "conversation_id": "root-r4",
            "execution_form": "cli"
        }),
        true,
    ));
    bytes.extend(row_json(
        serde_json::json!({
            "step_index": 0,
            "type": "SYSTEM_MESSAGE",
            "status": "DONE",
            "conversation_id": "root-r4",
            "execution_form": "cli",
            "content": "internal"
        }),
        true,
    ));
    let baseline_end = bytes.len() as u64;
    bytes.extend(row_json(user(1, "msg-u1", "hello"), true));
    bytes.extend(row_json(planner(2, "msg-a1", "hi"), true));

    let record = normalize_jsonl(&bytes, 0, scope("root-r4", ProcessForm::Cli), limits())
        .expect("CRLF transcript with header and internal rows must normalize");
    assert_eq!(record.complete_end, bytes.len() as u64);
    assert!(!record.partial_tail);

    let new_inputs = completed_inputs(&record, baseline_end).unwrap();
    assert_eq!(new_inputs.len(), 1, "only USER_INPUT counts as user step");
    assert_eq!(new_inputs[0].index, 1);
    // row_offset 为逻辑步骤首次出现的绝对偏移（基线后第一行起点 = baseline_end）。
    assert_eq!(new_inputs[0].row_offset, baseline_end);
    assert_eq!(new_inputs[0].content.as_deref(), Some("hello"));

    // 无 step_index 的内部/非步骤行也不能计入用户输入，更不能因非严格递增报错。
    let mut extra = bytes.clone();
    extra.extend(row_json(
        serde_json::json!({
            "type": "EPHEMERAL_MESSAGE",
            "status": "DONE",
            "conversation_id": "root-r4",
            "content": "transient"
        }),
        false,
    ));
    let record2 = normalize_jsonl(&extra, 0, scope("root-r4", ProcessForm::Cli), limits())
        .expect("no-index internal row must be tolerated");
    assert_eq!(completed_inputs(&record2, baseline_end).unwrap().len(), 1);
}

#[test]
fn agy_r4_t09_same_message_id_revision_and_duplicate_collapse_to_one_logical_input() {
    let mut baseline = row_json(user(2, "msg-rev", "draft"), false);
    // 基线前已存在其它行，锁定基线字节偏移。
    let base = row_json(user(1, "msg-before", "prior"), false);
    baseline = [base.clone(), baseline].concat();
    let baseline_end = baseline.len() as u64;

    let mut bytes = baseline.clone();
    // 换号修订：同一 message_id 在更高 step_index 再次出现（修订完成）。
    bytes.extend(row_json(user(5, "msg-rev", "final"), false));
    // 同 ID 同索引完全重复的重行：也不能形成第二条逻辑步骤。
    bytes.extend(row_json(user(5, "msg-rev", "final"), false));
    // messageId 驼峰别名同样代表同一身份。
    bytes.extend(row_json(
        serde_json::json!({
            "step_index": 6,
            "messageId": "msg-new",
            "type": "USER_INPUT",
            "status": "DONE",
            "conversation_id": "root-r4",
            "execution_form": "cli",
            "content": "fresh"
        }),
        false,
    ));

    let record = normalize_jsonl(&bytes, 0, scope("root-r4", ProcessForm::Cli), limits())
        .expect("revision with same message_id and duplicate row must not fail validation");
    let inputs = completed_inputs(&record, baseline_end).unwrap();
    // msg-rev 首次出现在基线内（step_index=2），其在基线后的换号修订绝不能算新增；
    // 同索引重复行也合并。因此 baseline_end 下只应剩 msg-new 一条！
    assert_eq!(
        inputs.len(),
        1,
        "baseline input revised to new index plus one new input must count 1, not 2 or 3"
    );
    assert_eq!(inputs[0].content.as_deref(), Some("fresh"));
    assert!(inputs[0].row_offset >= baseline_end);

    // 基线为空（0）时，msg-before、msg-rev（合并）、msg-new 共 3 条逻辑输入。
    let all_inputs = completed_inputs(&record, 0).unwrap();
    assert_eq!(
        all_inputs.len(),
        3,
        "same message_id must merge into one logical input"
    );
}

#[test]
fn agy_r4_t09_non_strictly_increasing_indices_without_revision_still_count_once_per_logical_step() {
    let base = row_json(user(10, "m10", "ten"), false);
    let baseline_end = base.len() as u64;
    let mut bytes = base;
    // 乱序到达（step 8 晚于 step 10 落盘）：只要索引不冲突，不能因非严格递增拒绝水位。
    bytes.extend(row_json(user(8, "m8", "late-eight"), false));
    bytes.extend(row_json(user(11, "m11", "eleven"), false));

    let record = normalize_jsonl(&bytes, 0, scope("root-r4", ProcessForm::Cli), limits())
        .expect("non-monotonic arrival without index conflict must normalize");
    assert_eq!(completed_inputs(&record, baseline_end).unwrap().len(), 2);
}

#[test]
fn agy_r4_t09_conflicting_id_for_same_index_is_rejected_for_watermark() {
    let mut bytes = row_json(user(1, "m1", "first"), false);
    bytes.extend(row_json(user(1, "m2-different", "second"), false));
    let err = normalize_jsonl(&bytes, 0, scope("root-r4", ProcessForm::Cli), limits()).expect_err(
        "different message IDs occupying same step_index must not be usable for watermark",
    );
    assert_eq!(err, RecordError::RevisionConflict);

    // snake_case 与 camelCase 别名不一致同样属于身份别名冲突。
    let alias_conflict = b"{\"step_index\":3,\"message_id\":\"a\",\"messageId\":\"b\",\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"conversation_id\":\"root-r4\",\"execution_form\":\"cli\",\"content\":\"x\"}\n";
    assert!(normalize_jsonl(
        alias_conflict,
        0,
        scope("root-r4", ProcessForm::Cli),
        limits()
    )
    .is_err());
}

#[test]
fn agy_r4_t09_partial_tail_is_reported_not_parsed_and_resolves_when_completed() {
    let line1 = row_json(user(1, "m1", "one"), false);
    let full2 = row_json(user(2, "m2", "two"), false);
    let cut = full2.len() - 5;
    let mut partial = line1.clone();
    partial.extend_from_slice(&full2[..cut]);

    let record = normalize_jsonl(&partial, 0, scope("root-r4", ProcessForm::Cli), limits())
        .expect("unterminated trailing bytes are partial_tail, not InvalidRow");
    assert_eq!(record.complete_end, line1.len() as u64);
    assert!(record.partial_tail);
    assert_eq!(
        completed_inputs(&record, line1.len() as u64).unwrap().len(),
        0
    );

    let mut completed = partial.clone();
    completed.extend_from_slice(&full2[cut..]);
    let done =
        normalize_jsonl(&completed, 0, scope("root-r4", ProcessForm::Cli), limits()).unwrap();
    assert!(!done.partial_tail);
    assert_eq!(done.complete_end, completed.len() as u64);
    assert_eq!(
        completed_inputs(&done, line1.len() as u64).unwrap().len(),
        1
    );
}

#[test]
fn agy_r4_t09_explicit_root_or_form_conflict_and_base_offset_binding() {
    let mut wrong_root = user(1, "m1", "x");
    wrong_root["conversation_id"] = Value::String("other-root".into());
    let bytes = row_json(wrong_root, false);
    assert_eq!(
        normalize_jsonl(&bytes, 0, scope("root-r4", ProcessForm::Cli), limits()),
        Err(RecordError::BindingConflict)
    );

    let mut wrong_form = user(1, "m1", "x");
    wrong_form["execution_form"] = Value::String("app".into());
    assert!(normalize_jsonl(
        &row_json(wrong_form, false),
        0,
        scope("root-r4", ProcessForm::Cli),
        limits()
    )
    .is_err());

    // 尾窗/增量片段：base 非零时 complete_end 为绝对文件偏移（base + 已完整消费字节）。
    let mut slice = b"garbage-from-earlier-window".to_vec();
    slice.extend_from_slice(&row_json(user(1, "m1", "x"), false));
    let base = slice.len() as u64 - row_json(user(1, "m1", "x"), false).len() as u64;
    let r = normalize_jsonl(
        &slice[base as usize..],
        base,
        scope("root-r4", ProcessForm::Cli),
        limits(),
    )
    .expect("slice with non-zero base offset must parse complete JSONL bytes");
    assert_eq!(r.complete_end, slice.len() as u64);
    // 缺归属字段的行只有在 matches_root 允许（无显式冲突）时归一化，并由水位层核对根归属。
    let no_root_field =
        b"{\"step_index\":9,\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"content\":\"bare\"}\n";
    assert!(normalize_jsonl(
        no_root_field,
        0,
        scope("root-r4", ProcessForm::Cli),
        limits()
    )
    .is_ok());
}

#[test]
fn agy_r4_t09_corrupt_complete_line_and_budget_limits_fail_closed() {
    let mut bytes = row_json(user(1, "m1", "x"), false);
    bytes.extend_from_slice(b"{not-valid-json\n");
    assert_eq!(
        normalize_jsonl(&bytes, 0, scope("root-r4", ProcessForm::Cli), limits()),
        Err(RecordError::InvalidRow)
    );

    let mut tight = limits();
    tight.max_bytes = 16;
    assert_eq!(
        normalize_jsonl(
            &row_json(user(1, "m1", "x"), false),
            0,
            scope("root-r4", ProcessForm::Cli),
            tight
        ),
        Err(RecordError::BudgetExceeded)
    );
}
