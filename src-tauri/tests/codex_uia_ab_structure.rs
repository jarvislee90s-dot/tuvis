use multi_agents_manager_lib::services::codex_desktop_uia_ab_structure::{
    analyze_ab_structure, AbCheckStatus, AbEvidenceStatus, AbFormalHistoryStatus, AbFrameAdmission,
    AbNode, AbScopeRootOrigin, AbScrollCandidateSource, AbScrollReadStatus, AbStructureObservation,
    AbVersionStatus,
};
use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
    classify_content_tail, ContentGapState, ContentRole, ContentTailObservation, ListChildKind,
    MessageContainerObservation, RoleEvidenceSource, TailBoundaryObservation,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf};

const AWAY: f64 = 72.00488997555013;

fn archive() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../docs/engineering/evidence/codex-desktop-uia-windows/2026-12-03-store-26.1123.13983.0-ab-structure.json");
    let bytes = fs::read(path).expect("archive exists");
    assert_eq!(
        Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>(),
        "d81d07b0b9a7ab8a583fa21fb9b61b65c4c7bfb440110ee865872aa006ee1302"
    );
    String::from_utf8(bytes).expect("UTF-8 archive")
}

fn observation() -> AbStructureObservation {
    serde_json::from_str(&archive()).unwrap()
}

fn analyze_value(
    value: &Value,
) -> Result<
    multi_agents_manager_lib::services::codex_desktop_uia_ab_structure::AbAnalysis,
    multi_agents_manager_lib::services::codex_desktop_uia_ab_structure::AbRefusal,
> {
    analyze_ab_structure(&serde_json::to_string(value).unwrap())
}

#[test]
fn four_frame_archive_recomputes_structural_evidence() {
    let analysis = analyze_ab_structure(&archive()).unwrap();
    assert_eq!(analysis.source.version, "26.1123.13983.0");
    assert_eq!(analysis.source.official_package, "OpenAI.Codex");
    assert_eq!(analysis.source.frame_count, 4);
    assert_eq!(
        analysis.source.scope_root_origin,
        AbScopeRootOrigin::DeclaredByCapture
    );
    let scroll = &analysis.scroll;
    assert_eq!(scroll.status, AbCheckStatus::Passed);
    assert!(scroll.same_window && scroll.timestamps_strictly_increasing);
    for (actual, expected) in scroll
        .selected_percents
        .iter()
        .zip([100.0, 100.0, 100.0, AWAY])
    {
        assert!((actual.unwrap() - expected).abs() < 1e-6);
    }
    assert_eq!(scroll.selected_percents.len(), 4);
    assert_eq!(
        scroll.per_frame_at_bottom,
        vec![Some(true), Some(true), Some(true), Some(false)]
    );
    assert!(scroll.fourth_off_bottom);
    assert_eq!(
        scroll.fourth_rejection_basis,
        "scroll_percent_below_bottom_threshold"
    );
    let content = &analysis.content_repetition;
    assert_eq!(content.status, AbCheckStatus::Passed);
    assert_eq!(content.body_tag_counts, vec![48, 64, 48, 58]);
    assert!(
        content.counts_match_expected
            && content.frame1_equals_frame3_ordered
            && content.frame1_differs_from_frame2_ordered
    );
    assert_eq!(content.frame4_intersects_frame3, 42);
    assert_eq!(content.frame4_intersects_frame2, 0);
    assert_eq!(analysis.frames.len(), 4);
    for (index, frame) in analysis.frames.iter().enumerate() {
        assert_eq!(frame.selection.node, 3);
        assert_eq!(frame.selection.depth, 3);
        assert_eq!(frame.selection.body_children, [22, 16, 22, 30][index]);
        let root = frame
            .scroll_candidates
            .iter()
            .find(|c| c.node == 0)
            .unwrap();
        assert_eq!(root.source, AbScrollCandidateSource::ScopeRoot);
        assert_eq!(root.read, AbScrollReadStatus::Ok);
        assert!((root.percent.unwrap() - if index == 3 { AWAY } else { 100.0 }).abs() < 1e-6);
        let other_node = if index == 3 { 5 } else { 4 };
        assert!(frame
            .scroll_candidates
            .iter()
            .any(|c| c.node == other_node && c.source == AbScrollCandidateSource::Other));
    }
    assert_eq!(analysis.role_basis.status, AbEvidenceStatus::Unproven);
    assert_eq!(
        analysis.formal_history.status,
        AbFormalHistoryStatus::Unproven
    );
    assert_eq!(
        analysis.version.status,
        AbVersionStatus::ArchiveRecordedOnly
    );
    assert!(analysis.structural_regression_passed);
    assert!(!analysis.t6_ready);
    assert!(analysis
        .minimal_missing_evidence
        .iter()
        .any(|s| s.starts_with("role:")));
    assert!(analysis
        .minimal_missing_evidence
        .iter()
        .any(|s| s.starts_with("history:")));
}

#[test]
fn archive_checks_are_never_used_as_evidence() {
    let raw = archive();
    let expected = analyze_ab_structure(&raw).unwrap();
    let mut value: Value = serde_json::from_str(&raw).unwrap();
    value["checks"] =
        json!({"scroll": false, "content": false, "count": -999999, "arbitrary": [false, null]});
    let changed = analyze_value(&value).unwrap();
    assert_eq!(changed.scroll, expected.scroll);
    assert_eq!(changed.content_repetition, expected.content_repetition);
    value.as_object_mut().unwrap().remove("checks");
    let removed = analyze_value(&value).unwrap();
    assert_eq!(removed.scroll, expected.scroll);
    assert_eq!(removed.content_repetition, expected.content_repetition);
}

#[test]
fn malformed_archives_return_stable_refusal_codes() {
    let original: Value = serde_json::from_str(&archive()).unwrap();
    let mut value = original.clone();
    value["schema"] = json!("unsupported");
    assert_eq!(
        analyze_value(&value).unwrap_err().code(),
        "schema_unsupported"
    );
    value = original.clone();
    value["frames"].as_array_mut().unwrap().pop();
    assert_eq!(
        analyze_value(&value).unwrap_err().code(),
        "frames_incomplete"
    );
    value = original.clone();
    value["frames"][0]["nodes"][0]["textTag"] = json!("not-a-token!");
    assert_eq!(analyze_value(&value).unwrap_err().code(), "unsafe_token");
    value = original;
    value["frames"][0]["nodes"][1]["n"] = value["frames"][0]["nodes"][0]["n"].clone();
    assert_eq!(
        analyze_value(&value).unwrap_err().code(),
        "broken_structure"
    );
}

#[test]
fn nested_bottom_scroll_does_not_override_scope_root() {
    let mut obs = observation();
    let frame = &mut obs.frames[3];
    let id = frame.nodes.iter().map(|n| n.n).max().unwrap() + 1;
    let order = frame.nodes.iter().filter(|n| n.p == Some(3)).count() as u32;
    let mut node = blank_node(id, Some(3), order);
    node.vertical = Some(true);
    node.percent = Some(100.0);
    frame.nodes.push(node);
    let analysis = analyze_ab_structure(&serde_json::to_string(&obs).unwrap()).unwrap();
    assert!((analysis.scroll.selected_percents[3].unwrap() - AWAY).abs() < 1e-6);
    assert_eq!(analysis.scroll.per_frame_at_bottom[3], Some(false));
    assert!(analysis.frames[3]
        .scroll_candidates
        .iter()
        .any(|c| c.node == id
            && c.source == AbScrollCandidateSource::Other
            && c.percent == Some(100.0)));
}

#[test]
fn off_bottom_frame_is_rejected_even_when_old_content_overlaps() {
    let analysis = analyze_ab_structure(&archive()).unwrap();
    assert_eq!(
        analysis.frames[3].admission,
        AbFrameAdmission::RejectedOffBottom
    );
    assert_eq!(analysis.content_repetition.frame4_intersects_frame3, 42);
    assert!(!analysis.t6_ready);
}

fn message(order: u32) -> MessageContainerObservation {
    MessageContainerObservation {
        container_id: format!("node-{order}"),
        parent_id: Some("list".into()),
        order,
        kind: ListChildKind::Message,
        role: Some(ContentRole::User),
        role_source: RoleEvidenceSource::StructuralControl,
        body_digest_hex: Some(format!("{:012x}", order + 1)),
        body_len: 10,
        offscreen: false,
        text_complete: true,
        text_anchor: None,
    }
}

fn complete_tail() -> ContentTailObservation {
    ContentTailObservation {
        document_recognized: true,
        list_container_id: Some("list".into()),
        list_children_complete: true,
        containers: vec![message(0), message(1)],
        gap: ContentGapState::Clean,
        boundary: TailBoundaryObservation {
            last_container_is_last_child: true,
            scroll_at_end: Some(true),
            messages_below_viewport: 0,
        },
        composer_excluded: true,
        enumeration_complete: true,
        host_pid: 1,
        window_generation: 1,
        sample_seq: 1,
    }
}

#[test]
fn unclassified_placeholder_between_messages_is_a_mid_gap() {
    for kind in [ListChildKind::Gap, ListChildKind::Unknown] {
        let mut tail = complete_tail();
        let mut placeholder = message(1);
        placeholder.kind = kind;
        placeholder.role = None;
        placeholder.role_source = RoleEvidenceSource::Unavailable;
        placeholder.body_digest_hex = None;
        placeholder.body_len = 0;
        tail.containers = vec![message(0), placeholder, message(2)];
        tail.gap = ContentGapState::Unclassified;
        assert_eq!(classify_content_tail(&tail).code(), "content_mid_gap");
    }
}

#[test]
fn complete_message_segment_off_bottom_is_not_tail() {
    let mut tail = complete_tail();
    tail.boundary.scroll_at_end = Some(false);
    assert_eq!(classify_content_tail(&tail).code(), "content_not_tail");
}

fn blank_node(n: u64, p: Option<u64>, order: u32) -> AbNode {
    AbNode {
        n,
        p,
        order,
        control_type: "Group".into(),
        offscreen: false,
        class_tokens: vec![],
        automation_id_token: String::new(),
        text_tag: None,
        text_len: None,
        display_label: None,
        vertical: None,
        percent: None,
    }
}

#[test]
fn sibling_content_candidates_select_their_shallower_common_ancestor() {
    let mut obs = observation();
    for frame in &mut obs.frames {
        let mut nodes = vec![
            blank_node(0, None, 0),
            blank_node(1, Some(0), 0),
            blank_node(2, Some(0), 1),
        ];
        for (id, parent, order) in [(3, 1, 0), (4, 1, 1), (5, 2, 0), (6, 2, 1)] {
            let mut node = blank_node(id, Some(parent), order);
            node.text_tag = Some("0123456789ABCDEF01234567".into());
            nodes.push(node);
        }
        frame.nodes = nodes;
    }
    // 合法单根树中并列候选的共同祖先必然更浅；并列分支仅作防御，不可达。
    let analysis = analyze_ab_structure(&serde_json::to_string(&obs).unwrap()).unwrap();
    for frame in analysis.frames {
        assert_eq!(frame.selection.node, 0);
        assert_eq!(frame.selection.depth, 0);
    }
}

#[test]
fn multiple_roots_including_sidebar_are_rejected() {
    let mut obs = observation();
    let frame = &mut obs.frames[0];
    let id = frame.nodes.iter().map(|n| n.n).max().unwrap() + 1;
    frame.nodes.push(blank_node(id, None, 0));
    let error = analyze_ab_structure(&serde_json::to_string(&obs).unwrap()).unwrap_err();
    assert_eq!(error.code(), "broken_structure");
    assert!(error.detail().contains("root_count"));
}
