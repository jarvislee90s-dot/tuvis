//! AG-P4-R4 WP2 Task 06 后端测试：三级阅读 `assess_record` 与正文/预览/历史接线。
use super::*;
use serde_json::{json, Map, Value};

const ORDERED_MISSING: &[&str] = &[
    "live_process_generation",
    "official_cli_identity",
    "current_root_witness",
    "record_writer_binding",
    "record_path_identity",
    "record_form_binding",
    "unique_live_owner",
    "shared_peer_binding",
];

fn full_record_evidence_json() -> Value {
    json!({
        "same_host": true,
        "scope_allows": true,
        "device_valid": true,
        "form_matches": true,
        "root_matches": true,
        "live_process_generation": true,
        "official_cli_identity": true,
        "current_root_witness": true,
        "record_writer_binding": true,
        "record_path_identity": true,
        "record_form_binding": true,
        "unique_live_owner": true,
        "declaration_conflict": false,
        "witness": "current_window_frame",
        "shared_peer_binding": false,
        "live_target_verified": false,
        "window_busy": false,
        "send_eligible": false
    })
}

fn assess_json(overrides: Value) -> Value {
    let mut base: Map<String, Value> = serde_json::from_value(full_record_evidence_json()).unwrap();
    for (k, v) in overrides.as_object().expect("overrides must be object") {
        base.insert(k.clone(), v.clone());
    }
    let evidence: RecordEvidence = serde_json::from_value(Value::Object(base))
        .expect("RecordEvidence must deserialize from snake_case JSON");
    let assessment = assess_record(&evidence);
    serde_json::to_value(&assessment).expect("RecordAssessment must serialize")
}

fn level_of(v: &Value) -> String {
    v.get("level")
        .or_else(|| v.get("readLevel"))
        .and_then(Value::as_str)
        .unwrap_or_else(|| {
            panic!("RecordAssessment must serialize `level` (or `readLevel`) as string, got {v}")
        })
        .to_owned()
}

fn missing_of(v: &Value) -> Vec<String> {
    let arr = v
        .get("missing")
        .or_else(|| v.get("missingEvidence"))
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("RecordAssessment must serialize `missing` array, got {v}"));
    arr.iter()
        .map(|m| {
            m.as_str()
                .expect("missing entries must be snake_case strings")
                .to_owned()
        })
        .collect()
}

fn assert_clean_missing(missing: &[String]) {
    for m in missing {
        assert!(
            ORDERED_MISSING.contains(&m.as_str()),
            "missing entry {m:?} not in contract snake_case vocabulary"
        );
    }
    let mut sorted_rank: Vec<usize> = missing
        .iter()
        .map(|m| ORDERED_MISSING.iter().position(|k| k == m).unwrap())
        .collect();
    let mut deduped = sorted_rank.clone();
    deduped.dedup();
    sorted_rank.sort_unstable();
    assert_eq!(
        sorted_rank, deduped,
        "missing must be in stable order and deduplicated: {missing:?}"
    );
}

#[test]
fn agy_r4_t06_assess_summary_when_no_witness_and_independent_record_allows_read() {
    // R5 Task 07：无任何可信见证仍只给摘要；独立可信原生记录允许读取已完成正文。
    let none = assess_json(json!({"witness": Value::Null}));
    assert_eq!(level_of(&none), "summary", "no witness must stay summary");
    let missing = missing_of(&none);
    assert_clean_missing(&missing);
    assert!(
        missing
            .iter()
            .any(|m| m == "current_root_witness" || m == "record_writer_binding"),
        "summary without witness must list missing evidence, got {missing:?}"
    );
    let raw = serde_json::to_string(&none).unwrap();
    assert!(
        !raw.contains("root-secret") && !raw.contains('/') && !raw.contains("pid"),
        "no SID/path/PID leak: {raw}"
    );
    let independent = assess_json(json!({
        "witness": "independent_native_record",
        "live_process_generation": false,
        "official_cli_identity": false
    }));
    assert_eq!(
        level_of(&independent),
        "verified_record",
        "independently verified native record must allow completed body: {independent}"
    );
    // 独立记录仍缺路径/归属证据时不得扩权。
    for bad in [
        json!({"witness": "independent_native_record", "record_path_identity": false}),
        json!({"witness": "independent_native_record", "record_writer_binding": false}),
        json!({"witness": "independent_native_record", "root_matches": false}),
        json!({"witness": "independent_native_record", "form_matches": false}),
    ] {
        assert_eq!(level_of(&assess_json(bad.clone())), "summary", "bad={bad}");
    }
}

#[test]
fn agy_r4_t06_assess_verified_record_allows_busy_no_peer_and_no_send_grant() {
    for (busy, peer, send_eligible) in [
        (false, false, false),
        (true, false, false),
        (true, true, false),
    ] {
        let out = assess_json(json!({
            "witness": "current_window_frame",
            "window_busy": busy,
            "shared_peer_binding": peer,
            "send_eligible": send_eligible,
            "live_target_verified": false
        }));
        assert_eq!(
            level_of(&out),
            "verified_record",
            "verified window frame must allow full completed body without peer/send/idle (busy={busy}, peer={peer}): {out}"
        );
        assert_clean_missing(&missing_of(&out));
    }
}

#[test]
fn agy_r4_t06_assess_verified_live_target_requires_record_and_control_evidence() {
    let live = assess_json(json!({
        "shared_peer_binding": true,
        "live_target_verified": true
    }));
    assert_eq!(level_of(&live), "verified_live_target");

    // Control flags alone cannot promote a missing/unproven record to live target.
    let no_frame = assess_json(json!({
        "witness": Value::Null,
        "shared_peer_binding": true,
        "live_target_verified": true
    }));
    assert_eq!(level_of(&no_frame), "summary");
}

#[test]
fn agy_r4_t06_assess_rejects_cross_host_form_root_path_and_declaration_mismatches() {
    for (override_json, expected_missing) in [
        (json!({"same_host": false}), None),
        (json!({"scope_allows": false}), None),
        (json!({"device_valid": false}), None),
        (json!({"form_matches": false}), Some("record_form_binding")),
        (json!({"root_matches": false}), Some("current_root_witness")),
        (
            json!({"live_process_generation": false}),
            Some("live_process_generation"),
        ),
        (
            json!({"official_cli_identity": false}),
            Some("official_cli_identity"),
        ),
        (
            json!({"record_writer_binding": false}),
            Some("record_writer_binding"),
        ),
        (
            json!({"record_path_identity": false}),
            Some("record_path_identity"),
        ),
        (
            json!({"record_form_binding": false}),
            Some("record_form_binding"),
        ),
        (
            json!({"unique_live_owner": false}),
            Some("unique_live_owner"),
        ),
        (json!({"declaration_conflict": true}), None),
        (
            json!({"current_root_witness": false}),
            Some("current_root_witness"),
        ),
    ] {
        let mut label = String::new();
        for (k, v) in override_json.as_object().unwrap() {
            label = format!("{k}={v}");
        }
        let out = assess_json(override_json);
        assert_eq!(
            level_of(&out),
            "summary",
            "must stay summary when {label}: {out}"
        );
        let missing = missing_of(&out);
        assert_clean_missing(&missing);
        if let Some(m) = expected_missing {
            assert!(
                missing.iter().any(|x| x == m),
                "expected {m} in missing for {label}, got {missing:?}"
            );
        }
    }
}
