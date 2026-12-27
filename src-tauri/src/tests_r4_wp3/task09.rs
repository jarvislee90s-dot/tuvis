//! Task 09: shared JSONL normalization (`normalize_jsonl` + `new_completed_inputs`) and
//! cross-compatibility with the body reader `remote::content::antigravity::read_form`.
//!
//! Types & functions referenced here must be `pub(crate)` in
//! `crate::monitor::antigravity::transcript` (already also referenced by the pre-existing
//! `src/monitor/antigravity/transcript/tests_r4_wp3.rs`). Field table for
//! `NormalizedRecord` / `CompletedInput` is specified in the WP3 backend test report.

use crate::monitor::antigravity::transcript::{
    new_completed_inputs, normalize_jsonl, CompletedInput, NormalizedRecord, RecordError,
    RecordScope, ScanLimits,
};
use crate::remote::content::antigravity::read_form;
use crate::session::ProcessForm;
use serde_json::{json, Value};

const ROOT: &str = "root-r4";

fn scope<'a>(root: &'a str, form: ProcessForm) -> RecordScope<'a> {
    RecordScope { root, form }
}

fn limits() -> ScanLimits {
    ScanLimits::default()
}

fn line(v: Value, crlf: bool) -> Vec<u8> {
    let mut b = serde_json::to_vec(&v).unwrap();
    b.extend_from_slice(if crlf { b"\r\n" } else { b"\n" });
    b
}

fn user(step: u64, id: &str, content: &str) -> Value {
    json!({
        "step_index": step,
        "message_id": id,
        "type": "USER_INPUT",
        "status": "DONE",
        "conversation_id": ROOT,
        "execution_form": "cli",
        "content": content,
        "created_at": "2026-12-25T01:00:00Z"
    })
}

fn content_of(c: &CompletedInput<'_>) -> Option<String> {
    // Support implementations that expose `content: Option<String>` (contract default).
    c.content.clone()
}

#[test]
fn agy_r4_t09_crlf_header_and_internal_types_not_counted() {
    let header = line(
        json!({"type":"CONVERSATION_METADATA","conversation_id":ROOT,"execution_form":"cli"}),
        true,
    );
    let internal = line(
        json!({"step_index":0,"type":"SYSTEM_MESSAGE","status":"DONE","conversation_id":ROOT,"execution_form":"cli","content":"sys"}),
        true,
    );
    let baseline_end = header.len() as u64 + internal.len() as u64;
    let u1 = line(user(1, "m-u1", "hello"), true);
    let planner = line(
        json!({"step_index":2,"message_id":"m-a1","type":"PLANNER_RESPONSE","status":"DONE","conversation_id":ROOT,"execution_form":"cli","content":"reply"}),
        true,
    );
    let mut bytes = [header, internal, u1.clone(), planner].concat();

    let rec = normalize_jsonl(&bytes, 0, scope(ROOT, ProcessForm::Cli), limits()).unwrap();
    assert_eq!(rec.complete_end, bytes.len() as u64);
    assert!(!rec.partial_tail);

    let inputs = new_completed_inputs(&rec, baseline_end).unwrap();
    assert_eq!(
        inputs.len(),
        1,
        "only completed USER_INPUT after baseline counts"
    );
    assert_eq!(content_of(&inputs[0]).as_deref(), Some("hello"));
    assert_eq!(inputs[0].index, 1);

    // Running rows of USER_INPUT are not yet completed.
    bytes.extend(line(
        json!({"step_index":3,"message_id":"m-run","type":"USER_INPUT","status":"RUNNING","conversation_id":ROOT,"execution_form":"cli","content":"running"}),
        true,
    ));
    let rec2 = normalize_jsonl(&bytes, 0, scope(ROOT, ProcessForm::Cli), limits()).unwrap();
    assert_eq!(new_completed_inputs(&rec2, baseline_end).unwrap().len(), 1);
}

#[test]
fn agy_r4_t09_same_message_id_new_step_index_after_baseline_counts_once() {
    // Baseline has msg-0 (step 0). After baseline msg-new appears at step 1, then revises to step 3
    // and is duplicated at step 3: all three lines are one logical message first seen AFTER baseline.
    let base = line(user(0, "m-0", "prior"), false);
    let baseline_end = base.len() as u64;
    let l1 = line(user(1, "m-new", "draft"), false);
    let l2 = line(user(3, "m-new", "final"), false);
    let l3 = line(user(3, "m-new", "final"), false);
    let bytes = [base, l1, l2, l3].concat();

    let rec = normalize_jsonl(&bytes, 0, scope(ROOT, ProcessForm::Cli), limits()).unwrap();
    let inputs = new_completed_inputs(&rec, baseline_end).unwrap();
    assert_eq!(
        inputs.len(),
        1,
        "same message_id revised to a new step_index must still count once, not twice (avoids >1 -> unknown)"
    );
    assert_eq!(content_of(&inputs[0]).as_deref(), Some("final"));

    // Even if an earlier baseline message later changes step_index, it must NOT become new.
    let base_b = line(user(0, "m-rev", "draft"), false);
    let b_end = base_b.len() as u64;
    let revised = line(user(7, "m-rev", "final"), false);
    let rec_b = normalize_jsonl(
        &[base_b, revised].concat(),
        0,
        scope(ROOT, ProcessForm::Cli),
        limits(),
    )
    .unwrap();
    assert!(
        new_completed_inputs(&rec_b, b_end).unwrap().is_empty(),
        "revision of a baseline input must not count as a new post-baseline input"
    );
}

#[test]
fn agy_r4_t09_duplicate_rows_merge_and_conflicts_are_rejected() {
    let dup1 = line(user(4, "m-dup", "same"), false);
    let dup2 = line(user(4, "m-dup", "same"), false);
    let rec = normalize_jsonl(
        &[dup1, dup2].concat(),
        0,
        scope(ROOT, ProcessForm::Cli),
        limits(),
    )
    .expect("identical duplicate lines must merge into one logical step");
    assert_eq!(new_completed_inputs(&rec, 0).unwrap().len(), 1);

    // Different message_id competing for the same step_index -> conflict, not usable for watermark.
    let conflict = [
        line(user(5, "m-a", "x"), false),
        line(user(5, "m-b", "y"), false),
    ]
    .concat();
    assert_eq!(
        normalize_jsonl(&conflict, 0, scope(ROOT, ProcessForm::Cli), limits()),
        Err(RecordError::RevisionConflict)
    );

    // message_id and messageId disagreeing in one row -> conflict/invalid, never silently counted.
    let alias = line(
        json!({"step_index":6,"message_id":"m1","messageId":"m2","type":"USER_INPUT","status":"DONE","conversation_id":ROOT,"execution_form":"cli","content":"z"}),
        false,
    );
    assert!(normalize_jsonl(&alias, 0, scope(ROOT, ProcessForm::Cli), limits()).is_err());

    // messageId camelCase alias on its own works.
    let camel = line(
        json!({"step_index":6,"messageId":"m-camel","type":"USER_INPUT","status":"DONE","conversation_id":ROOT,"execution_form":"cli","content":"z"}),
        false,
    );
    assert_eq!(
        normalize_jsonl(&camel, 0, scope(ROOT, ProcessForm::Cli), limits())
            .map(|r| new_completed_inputs(&r, 0).map(|v| v.len())),
        Ok(Ok(1))
    );
}

#[test]
fn agy_r4_t09_partial_tail_excluded_from_complete_end_and_resolves() {
    let l1 = line(user(1, "m1", "one"), false);
    let full2 = line(user(2, "m2", "two"), false);
    let mut partial = l1.clone();
    partial.extend_from_slice(&full2[..full2.len() - 7]);

    let rec = normalize_jsonl(&partial, 0, scope(ROOT, ProcessForm::Cli), limits())
        .expect("unterminated tail must not produce InvalidRow");
    assert_eq!(rec.complete_end, l1.len() as u64);
    assert!(rec.partial_tail, "partial_tail must be flagged");
    assert_eq!(new_completed_inputs(&rec, 0).unwrap().len(), 1);

    let mut done_bytes = partial.clone();
    done_bytes.extend_from_slice(&full2[full2.len() - 7..]);
    let done = normalize_jsonl(&done_bytes, 0, scope(ROOT, ProcessForm::Cli), limits()).unwrap();
    assert!(!done.partial_tail);
    assert_eq!(done.complete_end, done_bytes.len() as u64);
    assert_eq!(
        new_completed_inputs(&done, rec.complete_end).unwrap().len(),
        1
    );
}

#[test]
fn agy_r4_t09_binding_conflict_and_non_monotonic_indices() {
    let mut wrong_root = user(1, "m1", "x");
    wrong_root["conversation_id"] = Value::String("other-root".into());
    assert_eq!(
        normalize_jsonl(
            &line(wrong_root, false),
            0,
            scope(ROOT, ProcessForm::Cli),
            limits()
        ),
        Err(RecordError::BindingConflict)
    );

    let mut wrong_form = user(1, "m1", "x");
    wrong_form["execution_form"] = Value::String("app".into());
    assert_eq!(
        normalize_jsonl(
            &line(wrong_form, false),
            0,
            scope(ROOT, ProcessForm::Cli),
            limits()
        ),
        Err(RecordError::BindingConflict)
    );

    // Non-monotonic arrival order without identity collision must still normalize.
    let bytes = [
        line(user(10, "m10", "ten"), false),
        line(user(8, "m8", "late eight"), false),
        line(user(9, "m9", "nine"), false),
    ]
    .concat();
    let rec = normalize_jsonl(&bytes, 0, scope(ROOT, ProcessForm::Cli), limits()).unwrap();
    assert_eq!(new_completed_inputs(&rec, 0).unwrap().len(), 3);
}

#[test]
fn agy_r4_t09_corrupt_complete_line_and_budget_fail_closed() {
    let mut bytes = line(user(1, "m1", "x"), false);
    bytes.extend_from_slice(b"{broken-json\n");
    assert_eq!(
        normalize_jsonl(&bytes, 0, scope(ROOT, ProcessForm::Cli), limits()),
        Err(RecordError::InvalidRow)
    );

    let mut lim = limits();
    lim.max_bytes = 8;
    assert_eq!(
        normalize_jsonl(
            &line(user(1, "m1", "x"), false),
            0,
            scope(ROOT, ProcessForm::Cli),
            lim
        ),
        Err(RecordError::BudgetExceeded)
    );
}

#[test]
fn agy_r4_t09_normalize_compatible_with_body_reader_on_revisions() {
    // Body reader must still display content and watermark must agree on logical count
    // on the exact same byte fixture containing header, non-strict steps and same-ID revision.
    let dir = tempfile::tempdir().unwrap();
    let cli_root = dir.path().join(".gemini").join("antigravity-cli");
    let tpath = cli_root
        .join("brain")
        .join(ROOT)
        .join(".system_generated/logs/transcript.jsonl");
    std::fs::create_dir_all(tpath.parent().unwrap()).unwrap();

    let header = line(
        json!({"type":"CONVERSATION_METADATA","conversation_id":ROOT,"execution_form":"cli"}),
        false,
    );
    let baseline_end = header.len() as u64;
    let bytes = [
        header,
        line(user(2, "m-user-1", "revise me"), false),
        line(user(4, "m-user-1", "revised body"), false),
        line(user(3, "m-user-2", "second user"), false),
        line(
            json!({"step_index":5,"type":"PLANNER_RESPONSE","status":"DONE","conversation_id":ROOT,"execution_form":"cli","content":"assistant reply","model":"gemini","created_at":"2026-12-25T01:00:01Z","input_tokens":1,"output_tokens":1}),
            false,
        ),
    ]
    .concat();
    std::fs::write(&tpath, &bytes).unwrap();

    // Body reader called with home = dir, CLI form.
    let recorded = read_form(dir.path(), ROOT, Some("/tmp"), 50, 0, ProcessForm::Cli)
        .expect("body reader must parse the fixture");
    let texts: Vec<&str> = recorded
        .page
        .messages
        .iter()
        .filter(|m| m.kind == "user")
        .map(|m| m.content.as_str())
        .collect();
    // 正文展示沿用既有 MessageIndex 顺序（最终步骤索引序）；首次出现只决定水位成员，不改展示顺序。
    assert_eq!(
        texts,
        vec!["second user", "revised body"],
        "body reader retains legacy final-index order; watermark uses first-appearance membership"
    );

    let rec = normalize_jsonl(&bytes, 0, scope(ROOT, ProcessForm::Cli), limits())
        .expect("watermark normalizer must accept the same bytes that body reader accepts");
    assert_eq!(
        new_completed_inputs(&rec, baseline_end).unwrap().len(),
        2,
        "two distinct post-baseline user inputs must count 2 (not 3 from revision)"
    );
}

#[test]
fn agy_r4_t09_normalized_record_keeps_first_appearance_range() {
    // Contract check on first-appearance offsets: first_end (or first_offset..first_end) allows
    // `new_completed_inputs` to decide baseline membership by first appearance, not last revision.
    let base = line(user(0, "m0", "zero"), false);
    let baseline_end = base.len() as u64;
    let l_new = line(user(5, "m1", "new"), false);
    let l_rev = line(user(2, "m1", "new-revised"), false);
    let bytes = [base, l_new.clone(), l_rev].concat();
    let rec: NormalizedRecord =
        normalize_jsonl(&bytes, 0, scope(ROOT, ProcessForm::Cli), limits()).unwrap();
    assert_eq!(rec.complete_end, bytes.len() as u64);
    let inputs = new_completed_inputs(&rec, baseline_end).unwrap();
    assert_eq!(inputs.len(), 1);
    assert!(
        inputs[0].row_offset >= baseline_end,
        "row_offset must point at first appearance after baseline (or logical first row), got {}",
        inputs[0].row_offset
    );
}
