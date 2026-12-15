use multi_agents_manager_lib::services::codex_desktop_uia_proof::RawProfileDeclaration;
use serde_json::{json, Value};
use std::{fs, process::Command};

const PACKAGE: &str = "OpenAI.Codex_2p2nqsd0c76g0:26.1123.13983.0";

fn generation(ch: char) -> Value {
    let hash = ch.to_string().repeat(64);
    let read = json!({"file_identity": format!("file-{ch}"), "file_created": 1, "record_count": 6, "prefix_sha256": hash, "record_boundary": true, "session_meta_digest": "aaaaaaaaaaaa"});
    let digest = multi_agents_manager_lib::services::codex_desktop_uia_proof::derived_prefix_digest_from_sha256_hex(&hash).unwrap();
    json!({"record_count": 6, "prefix_digest": digest, "bracket": {"pre": read, "post": read}})
}

fn bundle() -> Value {
    let mut b: Value = serde_json::from_str(include_str!("../../docs/engineering/evidence/codex-desktop-uia-windows/2026-12-03-raw-frame-samples/positive-tail.json")).unwrap();
    b["capture"]["package_version"] = json!("26.1123.13983.0");
    b["capture"]["tool"] = json!("uia_smoke/raw-capture");
    let proof =
        multi_agents_manager_lib::services::codex_desktop_uia_proof::scope_binding_digest(&[
            "01a17628-1111-7def-8123-000000000001".into(),
            "01a17628-1111-7def-8123-000000000002".into(),
        ]);
    b["capture"]["scope_binding"] = json!(proof);
    let executable = fs::read(env!("CARGO_BIN_EXE_uia_smoke")).expect("读取采集工具以计算摘要");
    b["capture"]["tool_sha256"] =
        json!(multi_agents_manager_lib::services::codex_desktop_uia_proof::sha256_hex(&executable));
    b["capture"]["exported_at_unix_ms"] = json!(1_700_000_000_000u64);
    b["profile"]["package_build"] = json!("26.1123.13983.0");
    let profile: RawProfileDeclaration = serde_json::from_value(b["profile"].clone()).unwrap();
    b["profile"]["rule_digest"] = json!(profile.compute_rule_digest());
    b["matrix"] = json!({"matrix_id":"synthetic", "required_proven_targets":["A","B"], "required_rejected_targets":["A"], "require_off_bottom_or_gap_rejection":true});
    b["history"]["expected_aliases"] = json!(["A", "B"]);
    b["history"]["index_completeness"] = json!("Complete");
    b["history"]["unverified_competitor_count"] = json!(0);
    let a = b["history"]["records"][0].clone();
    let mut side = a.clone();
    side["alias"] = json!("B");
    for (i, msg) in side["messages"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        msg["digest"] = json!(format!("{:012x}", i + 100));
    }
    for (record, ch) in [(0, 'a'), (1, 'b')] {
        let mut history = if record == 0 { a.clone() } else { side.clone() };
        history["generation"]["record_count"] = json!(6);
        history["generation"]["prefix_digest"] = generation(ch)["prefix_digest"].clone();
        b["history"]["records"][record] = history;
    }
    let base = b["frames"][0].clone();
    let mut frames = Vec::new();
    for (i, target) in ["A", "B", "A", "A"].iter().enumerate() {
        let mut f = base.clone();
        f["alias"] = json!(format!("f{}", i + 1));
        f["seq"] = json!(i + 1);
        f["captured_at_unix_ms"] = json!(1_700_000_000_000u64 + i as u64 * 1000);
        f["target_alias"] = json!(target);
        f["host_pid"] = json!(123);
        f["window_generation"] = json!(7);
        let (target_gen, side_gen) = if *target == "A" {
            (generation('a'), generation('b'))
        } else {
            (generation('b'), generation('a'))
        };
        f["formal_generation"] = target_gen;
        f["formal_generation"]["side"] = side_gen;
        if *target == "B" {
            for n in 1..=4 {
                f["nodes"][n]["body_digest"] = side["messages"][n]["digest"].clone();
            }
        }
        if i == 3 {
            f["expectation"] = json!("Rejected");
            f["scroll"]["at_end"] = json!(false);
            f["scroll"]["vertical_percent"] = json!(50);
            f["nodes"][1]["body_digest"] = json!("cccccccccccc");
        }
        frames.push(f);
    }
    b["frames"] = json!(frames);
    b
}

fn diagnostic(out: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn assemble_frames(
    frames: &[Value],
    dir: &std::path::Path,
) -> (std::process::Output, std::path::PathBuf) {
    assemble_with_profile(frames, &frames[0]["profile"], dir)
}

fn assemble_with_profile(
    frames: &[Value],
    profile: &Value,
    dir: &std::path::Path,
) -> (std::process::Output, std::path::PathBuf) {
    let out_path = dir.join("assembled.json");
    let profile_path = dir.join("profile.json");
    fs::write(&profile_path, serde_json::to_vec(profile).unwrap()).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_uia_smoke"));
    cmd.arg("--assemble-raw").arg(&out_path);
    for (i, frame) in frames.iter().enumerate() {
        let path = dir.join(format!("frame-{i}.json"));
        fs::write(&path, serde_json::to_vec(frame).unwrap()).unwrap();
        cmd.arg("--frame").arg(path);
    }
    cmd.arg("--profile")
        .arg(profile_path)
        .args(["--expect-package", PACKAGE]);
    (cmd.output().unwrap(), out_path)
}

fn single_frames() -> Vec<Value> {
    let b = bundle();
    b["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|frame| {
            let mut single = b.clone();
            single["frames"] = json!([frame]);
            single
        })
        .collect()
}

fn run_t6_w1(b: &Value, bound: bool, package: &str) -> (std::process::Output, Value) {
    run_t6_w1_with_capture(b, bound, package, None)
}

fn run_t6_w1_with_capture(
    b: &Value,
    bound: bool,
    package: &str,
    capture: Option<&str>,
) -> (std::process::Output, Value) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bundle.json");
    let bytes = serde_json::to_vec(b).unwrap();
    fs::write(&path, &bytes).unwrap();
    let mut profile = b["profile"].clone();
    profile["sample_digest_domain"] = json!("source_file_sha256_prefix12");
    profile["sample_digest"] = if bound {
        json!(
            &multi_agents_manager_lib::services::codex_desktop_uia_proof::sha256_hex(&bytes)[..12]
        )
    } else {
        json!("000000000000")
    };
    let profile_path = dir.path().join("profile.json");
    fs::write(&profile_path, serde_json::to_vec(&profile).unwrap()).unwrap();
    let report_path = dir.path().join("report.json");
    let mut command = Command::new(env!("CARGO_BIN_EXE_uia_smoke"));
    command
        .arg("--verify-t6-w1")
        .arg(&path)
        .arg("--profile")
        .arg(&profile_path)
        .args(["--expect-package", package])
        .arg("--report")
        .arg(&report_path);
    if let Some(capture) = capture {
        command.arg("--capture-tool-sha256").arg(capture);
    }
    let output = command.output().unwrap();
    let report = fs::read(report_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null);
    (output, report)
}

fn run_register(
    b: &Value,
    dir: &std::path::Path,
    package: &str,
) -> (std::process::Output, Vec<u8>) {
    let bytes = serde_json::to_vec(b).unwrap();
    let bundle_path = dir.join("bundle.json");
    fs::write(&bundle_path, &bytes).unwrap();
    let mut profile = b["profile"].clone();
    profile["sample_digest_domain"] = json!("source_file_sha256_prefix12");
    profile["sample_digest"] = json!(
        &multi_agents_manager_lib::services::codex_desktop_uia_proof::sha256_hex(&bytes)[..12]
    );
    let profile_path = dir.join("profile.json");
    fs::write(&profile_path, serde_json::to_vec(&profile).unwrap()).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_uia_smoke"))
        .arg("--register-profile")
        .arg(bundle_path)
        .arg("--profile")
        .arg(profile_path)
        .args(["--expect-package", package])
        .arg("--json-out")
        .arg(dir.join("registered.json"))
        .arg("--rust-out")
        .arg(dir.join("registered.rs"))
        .output()
        .unwrap();
    (out, bytes)
}

fn variant_bundle(variant: Option<&str>, origin: Option<&str>) -> Value {
    let mut b = bundle();
    b["profile"]["ui_variant"] = json!(variant);
    let profile: RawProfileDeclaration = serde_json::from_value(b["profile"].clone()).unwrap();
    b["profile"]["rule_digest"] = json!(profile.compute_rule_digest());
    for frame in b["frames"].as_array_mut().unwrap() {
        frame["scope_root_origin"] = json!(origin);
    }
    b
}

fn variant_bundle_with_expected(
    variant: Option<&str>,
    origin: Option<&str>,
    expected_origin: Option<&str>,
) -> Value {
    let mut b = variant_bundle(variant, origin);
    b["profile"]["expected_scope_origin"] = json!(expected_origin);
    let profile: RawProfileDeclaration = serde_json::from_value(b["profile"].clone()).unwrap();
    b["profile"]["rule_digest"] = json!(profile.compute_rule_digest());
    b
}

fn split_bundle(b: &Value) -> Vec<Value> {
    b["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|frame| {
            let mut one = b.clone();
            one["frames"] = json!([frame]);
            one
        })
        .collect()
}

fn bare_frames(b: &Value) -> Vec<Value> {
    let mut frames = split_bundle(b);
    for frame in &mut frames {
        frame["profile"] = serde_json::to_value(RawProfileDeclaration::empty()).unwrap();
    }
    frames
}

fn refresh_digest(profile: &mut Value) {
    let parsed: RawProfileDeclaration = serde_json::from_value(profile.clone()).unwrap();
    profile["rule_digest"] = json!(parsed.compute_rule_digest());
}

#[test]
fn assemble_rejects_conflicting_source_and_external_declarations() {
    let b = variant_bundle(None, Some("composer_ancestor"));
    let external = b["profile"].clone();
    let bare = bare_frames(&b);
    let dir = tempfile::tempdir().unwrap();
    let (out, path) = assemble_with_profile(&bare, &external, dir.path());
    assert!(out.status.success(), "{}", diagnostic(&out));
    let assembled: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(
        assembled["profile"]["expected_scope_origin"],
        "composer_ancestor"
    );

    let mut mixed = bare.clone();
    mixed[3]["profile"] = external.clone();
    let mut cases = vec![(mixed, external.clone(), "assemble_source_profile_conflict")];
    for field in ["ui_variant", "role_markers", "expected_scope_origin"] {
        let mut changed = external.clone();
        match field {
            "ui_variant" => changed[field] = json!("chat_gpt"),
            "role_markers" => changed[field]
                .as_array_mut()
                .unwrap()
                .pop()
                .map(|_| ())
                .unwrap(),
            _ => changed[field] = json!("composer_ancestor"),
        }
        refresh_digest(&mut changed);
        cases.push((
            split_bundle(&b),
            changed,
            "assemble_external_profile_conflict",
        ));
    }
    for (field, value, code) in [
        (
            "package_build",
            json!("99.0.0.0"),
            "profile_package_mismatch",
        ),
        (
            "expected_scope_digest",
            json!("f".repeat(64)),
            "profile_scope_binding_mismatch",
        ),
        (
            "rule_digest",
            json!("f".repeat(64)),
            "profile_rule_digest_mismatch",
        ),
        (
            "replay_version",
            json!(999),
            "profile_replay_version_mismatch",
        ),
    ] {
        let mut changed = external.clone();
        changed[field] = value;
        cases.push((bare.clone(), changed, code));
    }
    for (frames, profile, expected) in cases {
        let dir = tempfile::tempdir().unwrap();
        let (out, path) = assemble_with_profile(&frames, &profile, dir.path());
        assert!(!out.status.success(), "{expected}: {}", diagnostic(&out));
        assert!(
            diagnostic(&out).contains(expected),
            "expected {expected}: {}",
            diagnostic(&out)
        );
        assert!(!path.exists());
    }
}

fn verify_bundle(b: &Value, mode: &str) -> std::process::Output {
    let dir = tempfile::tempdir().unwrap();
    let bytes = serde_json::to_vec(b).unwrap();
    let path = dir.path().join("bundle.json");
    fs::write(&path, &bytes).unwrap();
    let mut profile = b["profile"].clone();
    profile["sample_digest_domain"] = json!("source_file_sha256_prefix12");
    profile["sample_digest"] = json!(
        &multi_agents_manager_lib::services::codex_desktop_uia_proof::sha256_hex(&bytes)[..12]
    );
    let profile_path = dir.path().join("profile.json");
    fs::write(&profile_path, serde_json::to_vec(&profile).unwrap()).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_uia_smoke"));
    cmd.arg(mode).arg(path).args(["--expect-package", PACKAGE]);
    if mode != "--verify-matrix" {
        cmd.arg("--profile").arg(profile_path);
    }
    cmd.output().unwrap()
}

#[test]
fn legacy_none_origin_evidence_passes_all_offline_entries() {
    let b = variant_bundle_with_expected(None, None, None);
    for mode in ["--verify-matrix", "--verify-same-source", "--verify-t6-w1"] {
        let out = verify_bundle(&b, mode);
        assert!(out.status.success(), "{mode}: {}", diagnostic(&out));
    }
    let dir = tempfile::tempdir().unwrap();
    let (out, _) = run_register(&b, dir.path(), PACKAGE);
    assert!(out.status.success(), "{}", diagnostic(&out));
    let codex = variant_bundle_with_expected(Some("codex"), None, Some("composer_ancestor"));
    for mode in ["--verify-matrix", "--verify-same-source", "--verify-t6-w1"] {
        let out = verify_bundle(&codex, mode);
        assert!(!out.status.success(), "{mode}");
        assert!(
            diagnostic(&out).contains("ui_variant_mismatch"),
            "{mode}: {}",
            diagnostic(&out)
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let (out, _) = run_register(&codex, dir.path(), PACKAGE);
    assert!(!out.status.success());
    assert!(
        diagnostic(&out).contains("ui_variant_mismatch"),
        "{}",
        diagnostic(&out)
    );
}

#[test]
fn codex_both_topologies_assemble_register_and_verify_independently() {
    for (origin, rust_origin, other) in [
        (
            "composer_ancestor",
            "ComposerAncestor",
            "composer_sibling_lca",
        ),
        (
            "composer_sibling_lca",
            "ComposerSiblingLca",
            "composer_ancestor",
        ),
    ] {
        let b = variant_bundle(Some("codex"), Some(origin));
        let dir = tempfile::tempdir().unwrap();
        let (out, path) = assemble_with_profile(&bare_frames(&b), &b["profile"], dir.path());
        assert!(out.status.success(), "{origin}: {}", diagnostic(&out));
        let assembled: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(assembled["profile"]["expected_scope_origin"], origin);
        let reg_dir = tempfile::tempdir().unwrap();
        let (out, _) = run_register(&assembled, reg_dir.path(), PACKAGE);
        assert!(out.status.success(), "{origin}: {}", diagnostic(&out));
        let rust = fs::read_to_string(reg_dir.path().join("registered.rs")).unwrap();
        assert!(rust.contains(&format!("expected_scope_origin: Some(crate::services::codex_desktop_uia_proof::RawScopeRootOrigin::{rust_origin})")), "{rust}");
        let out = Command::new(env!("CARGO_BIN_EXE_uia_smoke"))
            .arg("--verify-t6-w1")
            .arg(reg_dir.path().join("bundle.json"))
            .arg("--profile")
            .arg(reg_dir.path().join("registered.json"))
            .args(["--expect-package", PACKAGE])
            .output()
            .unwrap();
        assert!(out.status.success(), "{origin}: {}", diagnostic(&out));
        let mut crossed = assembled.clone();
        for frame in crossed["frames"].as_array_mut().unwrap() {
            frame["scope_root_origin"] = json!(other);
        }
        let out = verify_bundle(&crossed, "--verify-matrix");
        assert!(!out.status.success());
        assert!(
            diagnostic(&out).contains("ui_variant_mismatch"),
            "{}",
            diagnostic(&out)
        );
    }
}

#[test]
fn t6_variant_origin_matrix() {
    for (variant, origin, expected_origin, accepted) in [
        (None, None, None, true),
        (None, Some("composer_ancestor"), None, true),
        (None, Some("composer_sibling_lca"), None, false),
        (Some("chat_gpt"), None, None, true),
        (Some("chat_gpt"), Some("composer_ancestor"), None, true),
        (Some("chat_gpt"), Some("composer_sibling_lca"), None, false),
        // Codex 在严格 T6-W1 必须锁定具体拓扑；未锁定一律拒绝。
        (Some("codex"), Some("composer_sibling_lca"), None, false),
        (
            Some("codex"),
            Some("composer_sibling_lca"),
            Some("composer_sibling_lca"),
            true,
        ),
        (
            Some("codex"),
            Some("composer_ancestor"),
            Some("composer_ancestor"),
            true,
        ),
        (
            Some("codex"),
            Some("composer_sibling_lca"),
            Some("composer_ancestor"),
            false,
        ),
        (Some("codex"), None, Some("composer_sibling_lca"), false),
    ] {
        let (out, report) = run_t6_w1(
            &variant_bundle_with_expected(variant, origin, expected_origin),
            true,
            PACKAGE,
        );
        assert_eq!(
            out.status.success(),
            accepted,
            "{variant:?} {origin:?} {expected_origin:?}: {} {report}",
            diagnostic(&out)
        );
        if accepted {
            assert_eq!(report["uiVariant"], json!(variant));
        } else {
            assert!(format!("{}{report}", diagnostic(&out)).contains("ui_variant_mismatch"));
        }
    }
}

#[test]
fn mixed_origins_are_rejected_without_assembly_output() {
    for (first, second) in [
        (None, "composer_ancestor"),
        (Some("composer_ancestor"), "composer_sibling_lca"),
    ] {
        let mut b = variant_bundle(None, first);
        b["frames"][1]["scope_root_origin"] = json!(second);
        for mode in [
            "--verify-matrix",
            "--verify-same-source",
            "--register-profile",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let bytes = serde_json::to_vec(&b).unwrap();
            let path = dir.path().join("bundle.json");
            fs::write(&path, &bytes).unwrap();
            let mut profile = b["profile"].clone();
            profile["sample_digest_domain"] = json!("source_file_sha256_prefix12");
            profile["sample_digest"] = json!(
                &multi_agents_manager_lib::services::codex_desktop_uia_proof::sha256_hex(&bytes)
                    [..12]
            );
            let profile_path = dir.path().join("profile.json");
            fs::write(&profile_path, serde_json::to_vec(&profile).unwrap()).unwrap();
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_uia_smoke"));
            cmd.arg(mode).arg(&path).args(["--expect-package", PACKAGE]);
            if mode != "--verify-matrix" {
                cmd.arg("--profile").arg(&profile_path);
            }
            if mode == "--register-profile" {
                cmd.arg("--json-out")
                    .arg(dir.path().join("registered.json"))
                    .arg("--rust-out")
                    .arg(dir.path().join("registered.rs"));
            }
            let out = cmd.output().unwrap();
            assert!(!out.status.success(), "{mode}: {}", diagnostic(&out));
            assert!(
                diagnostic(&out).contains("mixed_ui_variant_in_bundle"),
                "{mode}: {}",
                diagnostic(&out)
            );
            assert!(!dir.path().join("registered.json").exists());
            assert!(!dir.path().join("registered.rs").exists());
        }
        let (out, report) = run_t6_w1(&b, true, PACKAGE);
        assert!(!out.status.success());
        assert!(format!("{}{report}", diagnostic(&out)).contains("mixed_ui_variant_in_bundle"));
        assert!(report["uiVariant"].is_null());
        let frames: Vec<Value> = b["frames"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| {
                let mut one = b.clone();
                one["frames"] = json!([f]);
                one
            })
            .collect();
        let dir = tempfile::tempdir().unwrap();
        let (out, path) = assemble_frames(&frames, dir.path());
        assert!(!out.status.success(), "{}", diagnostic(&out));
        assert!(diagnostic(&out).contains("mixed_ui_variant_in_bundle"));
        assert!(!path.exists());
    }
}

#[test]
fn registered_variants_emit_rust_and_verify_independently() {
    for (variant, origin, expected) in [
        (None, None, "ui_variant: None"),
        (
            Some("chat_gpt"),
            Some("composer_ancestor"),
            "RawUiVariant::ChatGpt",
        ),
        (
            Some("codex"),
            Some("composer_sibling_lca"),
            "RawUiVariant::Codex",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        // 与 assemble 产出一致：四帧登记档案已锁定同一来源。
        let (out, _) = run_register(
            &variant_bundle_with_expected(variant, origin, origin),
            dir.path(),
            PACKAGE,
        );
        assert!(out.status.success(), "{}", diagnostic(&out));
        assert!(fs::read_to_string(dir.path().join("registered.rs"))
            .unwrap()
            .contains(expected));
        let out = Command::new(env!("CARGO_BIN_EXE_uia_smoke"))
            .arg("--verify-t6-w1")
            .arg(dir.path().join("bundle.json"))
            .arg("--profile")
            .arg(dir.path().join("registered.json"))
            .args(["--expect-package", PACKAGE])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", diagnostic(&out));
    }
}

#[test]
fn discover_rejects_invalid_inputs_with_stable_errors() {
    let dir = tempfile::tempdir().unwrap();
    let corrupt = dir.path().join("broken.json");
    fs::write(&corrupt, "{").unwrap();
    let missing = dir.path().join("missing.json");
    for (args, expected) in [
        (vec![], "missing_discover_markers_path"),
        (vec!["--unknown"], "invalid_discover_markers_option"),
        (vec![""], "missing_discover_markers_path"),
        (vec![missing.to_str().unwrap()], "reason=read_failed"),
        (vec![corrupt.to_str().unwrap()], "reason=parse_failed"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_uia_smoke"))
            .arg("--discover-markers")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(diagnostic(&out).contains(expected), "{}", diagnostic(&out));
    }
}

#[test]
fn discover_multiple_files_is_deterministic_and_does_not_expose_input_paths() {
    let dir = tempfile::tempdir().unwrap();
    let mut frames = single_frames();
    for bundle in &mut frames[..2] {
        for node in &mut bundle["frames"][0]["nodes"].as_array_mut().unwrap()[1..=4] {
            node["class_tokens"]
                .as_array_mut()
                .unwrap()
                .push(json!("shared-role-token"));
        }
    }
    let paths: Vec<_> = frames[..2]
        .iter()
        .enumerate()
        .map(|(i, frame)| {
            let path = dir.path().join(format!("private-path-{i}.json"));
            fs::write(&path, serde_json::to_vec(frame).unwrap()).unwrap();
            path
        })
        .collect();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_uia_smoke"))
            .arg("--discover-markers")
            .args(&paths)
            .output()
            .unwrap()
    };
    let first = run();
    let second = run();
    assert!(first.status.success(), "{}", diagnostic(&first));
    assert_eq!(first.stdout, second.stdout);
    let text = String::from_utf8(first.stdout).unwrap();
    let report: Value = serde_json::from_str(
        text.lines()
            .find_map(|l| l.strip_prefix("DISCOVER_MARKERS_JSON: "))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(report["frames"].as_array().unwrap().len(), 2);
    let candidates = report["role_candidates"].as_array().unwrap();
    for (token, role) in [
        ("synthetic-user-turn", "User"),
        ("synthetic-assistant-turn", "Assistant"),
    ] {
        let candidate = candidates
            .iter()
            .find(|c| c["token"] == token)
            .unwrap_or_else(|| panic!("{report}"));
        assert_eq!(candidate["provisional_role"], role);
        assert_eq!(candidate["hits"], 4);
        assert_eq!(candidate["frames"].as_array().unwrap().len(), 2);
    }
    assert!(!candidates.iter().any(|c| c["token"] == "shared-role-token"));
    let shared = report["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["token"] == "shared-role-token")
        .unwrap();
    assert_eq!(shared["user_hits"], 4);
    assert_eq!(shared["assistant_hits"], 4);
    assert!(!report.to_string().contains("private-path"));
    assert!(!report.to_string().contains("01a17628-1111-7def"));
}

#[test]
fn changed_external_variant_rejects_embedded_profile_mismatch() {
    let dir = tempfile::tempdir().unwrap();
    let b = variant_bundle(None, None);
    let bytes = serde_json::to_vec(&b).unwrap();
    let bundle_path = dir.path().join("bundle.json");
    fs::write(&bundle_path, &bytes).unwrap();
    let mut profile = b["profile"].clone();
    profile["ui_variant"] = json!("chat_gpt");
    let parsed: RawProfileDeclaration = serde_json::from_value(profile.clone()).unwrap();
    profile["rule_digest"] = json!(parsed.compute_rule_digest());
    profile["sample_digest_domain"] = json!("source_file_sha256_prefix12");
    profile["sample_digest"] = json!(
        &multi_agents_manager_lib::services::codex_desktop_uia_proof::sha256_hex(&bytes)[..12]
    );
    let profile_path = dir.path().join("profile.json");
    fs::write(&profile_path, serde_json::to_vec(&profile).unwrap()).unwrap();
    let report_path = dir.path().join("report.json");
    let out = Command::new(env!("CARGO_BIN_EXE_uia_smoke"))
        .arg("--verify-t6-w1")
        .arg(bundle_path)
        .arg("--profile")
        .arg(profile_path)
        .args(["--expect-package", PACKAGE])
        .arg("--report")
        .arg(&report_path)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let report = fs::read_to_string(report_path).unwrap();
    assert!(format!("{}{report}", diagnostic(&out)).contains("embedded_profile_mismatch"));
}

#[test]
fn help_lists_offline_discovery_and_scroll_candidates() {
    let out = Command::new(env!("CARGO_BIN_EXE_uia_smoke"))
        .arg("--help")
        .output()
        .unwrap();
    let text = diagnostic(&out);
    assert!(text.contains("--scroll-candidates"));
    assert!(text.contains("--discover-markers"));
}

#[test]
fn profile_status_contains_null_variant_in_isolated_home() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_uia_smoke"))
        .arg("--profile-status")
        .env("TUVIS_HOME", dir.path())
        .env("USERPROFILE", dir.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", diagnostic(&out));
    let stdout = String::from_utf8(out.stdout).unwrap();
    let status: Value = serde_json::from_str(
        stdout
            .lines()
            .find_map(|l| l.strip_prefix("PROFILE_STATUS_JSON: "))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(status["available"], false);
    assert_eq!(status.get("ui_variant"), Some(&Value::Null));
    assert_eq!(status.get("expected_scope_origin"), Some(&Value::Null));
}
