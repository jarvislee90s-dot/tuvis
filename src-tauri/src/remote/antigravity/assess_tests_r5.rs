//! R5 Task 07：独立可信记录归属与三级阅读准入回归。
use super::*;
use serde_json::json;

fn evidence(json: Value) -> RecordEvidence {
    serde_json::from_value(json).expect("RecordEvidence")
}

#[test]
fn agy_r5_t07_independent_record_distinguishes_missing_reasons() {
    let base = json!({
        "same_host": true, "scope_allows": true, "device_valid": true, "form_matches": true,
        "root_matches": true, "live_process_generation": false, "official_cli_identity": false,
        "current_root_witness": true, "record_writer_binding": true, "record_path_identity": true,
        "record_form_binding": true, "unique_live_owner": true, "declaration_conflict": false,
        "witness": "independent_native_record", "shared_peer_binding": false,
        "live_target_verified": false, "window_busy": false, "send_eligible": false
    });
    let ok = assess_record(&evidence(base.clone()));
    assert!(matches!(ok.level, ReadLevel::VerifiedRecord));
    // 写资格/发送资格不足不影响已可靠的只读权限。
    let no_send = evidence(json!({
        "same_host": true, "scope_allows": true, "device_valid": true, "form_matches": true,
        "root_matches": true, "live_process_generation": false, "official_cli_identity": false,
        "current_root_witness": true, "record_writer_binding": true, "record_path_identity": true,
        "record_form_binding": true, "unique_live_owner": true, "declaration_conflict": false,
        "witness": "independent_native_record", "shared_peer_binding": false,
        "live_target_verified": false, "window_busy": true, "send_eligible": false
    }));
    assert!(matches!(assess_record(&no_send).level, ReadLevel::VerifiedRecord));
    // 没有记录归属证据时不能猜测扩权，并列出具体缺项。
    let missing = evidence(json!({
        "same_host": true, "scope_allows": true, "device_valid": true, "form_matches": true,
        "root_matches": false, "live_process_generation": false, "official_cli_identity": false,
        "current_root_witness": false, "record_writer_binding": false, "record_path_identity": false,
        "record_form_binding": false, "unique_live_owner": false, "declaration_conflict": false,
        "witness": null, "shared_peer_binding": false, "live_target_verified": false,
        "window_busy": false, "send_eligible": false
    }));
    let a = assess_record(&missing);
    assert!(matches!(a.level, ReadLevel::Summary));
    assert!(a.missing.contains(&MissingEvidence::RecordWriterBinding));
    assert!(a.missing.contains(&MissingEvidence::RecordPathIdentity));
    assert!(a.missing.contains(&MissingEvidence::CurrentRootWitness));
    assert!(a.missing.contains(&MissingEvidence::UniqueLiveOwner));
}
