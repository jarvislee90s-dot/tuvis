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

fn run(b: &Value, same_source: bool, profile_present: bool) -> (std::process::Output, Value) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bundle.json");
    let bytes = serde_json::to_vec(b).unwrap();
    fs::write(&path, &bytes).unwrap();
    let report = dir.path().join("report.json");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_uia_smoke"));
    cmd.arg(if same_source {
        "--verify-same-source"
    } else {
        "--verify-matrix"
    })
    .arg(&path)
    .args(["--expect-package", PACKAGE]);
    if same_source {
        cmd.arg("--report").arg(&report);
        let mut profile = b["profile"].clone();
        profile["sample_digest_domain"] = json!("source_file_sha256_prefix12");
        profile["sample_digest"] = json!(
            &multi_agents_manager_lib::services::codex_desktop_uia_proof::sha256_hex(&bytes)[..12]
        );
        let profile_path = dir.path().join("profile.json");
        if profile_present {
            fs::write(&profile_path, serde_json::to_vec(&profile).unwrap()).unwrap();
        }
        cmd.arg("--profile").arg(profile_path);
    }
    let output = cmd.output().unwrap();
    let report = if same_source {
        fs::read(report)
            .ok()
            .and_then(|v| serde_json::from_slice(&v).ok())
    } else {
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| {
                line.strip_prefix("VERIFY_MATRIX_RESULT_JSON: ")
                    .and_then(|v| serde_json::from_str(v).ok())
            })
    }
    .unwrap_or(Value::Null);
    (output, report)
}

fn diagnostic(out: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn matrix_accepts_four_frames_with_stable_both_sides() {
    let (out, report) = run(&bundle(), false, false);
    assert!(out.status.success(), "{}", diagnostic(&out));
    assert_eq!(report["bracket"], "stable");
    assert_eq!(report["frameCount"], 4);
    for f in report["frames"].as_array().unwrap() {
        assert_eq!(f["bracketSides"]["targetStable"], true);
        assert_eq!(f["bracketSides"]["sideStable"], true);
    }
}

#[test]
fn matrix_rejects_extra_frame_and_fifth_frame_substitution() {
    let mut b = bundle();
    let mut fifth = b["frames"][3].clone();
    fifth["seq"] = json!(5);
    fifth["alias"] = json!("f5");
    b["frames"].as_array_mut().unwrap().push(fifth);
    let (out, _) = run(&b, false, false);
    assert!(!out.status.success());
    assert!(diagnostic(&out).contains("matrix_extra_frames_forbidden"));
    b["frames"][3]["expectation"] = json!("Proven");
    let (out, _) = run(&b, false, false);
    assert!(!out.status.success());
}

#[test]
fn matrix_rejects_missing_or_unstable_side() {
    for case in 0..3 {
        let mut b = bundle();
        match case {
            0 => {
                b["frames"][0]["formal_generation"]
                    .as_object_mut()
                    .unwrap()
                    .remove("side");
            }
            1 => {
                b["frames"][0]["formal_generation"]["side"]["bracket"]["post"]["record_count"] =
                    json!(7)
            }
            _ => b["frames"][0]["formal_generation"]["side"]["record_count"] = json!(7),
        }
        let (out, _) = run(&b, false, false);
        assert!(!out.status.success());
        let output = diagnostic(&out);
        assert!(
            output.contains("formal_bracket_sides_unverified")
                || (case == 2 && output.contains("bracket_unverified")),
            "{output}"
        );
    }
}

#[test]
fn matrix_rejects_short_package_family() {
    let mut b = bundle();
    b["capture"]["package_family"] = json!("OpenAI.Codex");
    let (out, _) = run(&b, false, false);
    assert!(!out.status.success());
}

#[test]
fn same_source_accepts_bound_profile_and_formal_history() {
    let (out, report) = run(&bundle(), true, true);
    assert!(out.status.success(), "{}", diagnostic(&out));
    assert_eq!(report["roleBasis"]["status"], "proven", "{report}");
    assert_eq!(report["formalHistory"]["status"], "proven");
    assert_eq!(report["t6Ready"], true);
}

#[test]
fn same_source_rejects_missing_role_inconsistent_history_and_side() {
    for case in 0..3 {
        let mut b = bundle();
        match case {
            0 => {
                b["profile"]["role_markers"] = json!([]);
                let profile: RawProfileDeclaration =
                    serde_json::from_value(b["profile"].clone()).unwrap();
                b["profile"]["rule_digest"] = json!(profile.compute_rule_digest());
            }
            1 => b["history"]["records"][0]["messages"][1]["role"] = json!("Assistant"),
            _ => {
                b["frames"][0]["formal_generation"]
                    .as_object_mut()
                    .unwrap()
                    .remove("side");
            }
        }
        let (_, report) = run(&b, true, true);
        assert_eq!(report["t6Ready"], false, "{report}");
        let category = if case == 0 {
            "roleBasis"
        } else {
            "formalHistory"
        };
        assert_eq!(report[category]["status"], "unproven", "{report}");
    }
}

#[test]
fn same_source_rejects_untrusted_capture_identity() {
    for case in 0..2 {
        let mut b = bundle();
        if case == 0 {
            b["capture"]["tool"] = json!("fixture/synthetic-not-real-observation");
        } else {
            b["capture"]["exported_at_unix_ms"] = json!(0);
        }
        let (out, report) = run(&b, true, true);
        assert!(!out.status.success());
        for category in ["roleBasis", "formalHistory"] {
            assert_eq!(report[category]["status"], "unproven", "{report}");
            assert!(
                report[category]["reasons"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|reason| reason == "same_source_capture_identity_untrusted"),
                "{report}"
            );
        }
        assert_eq!(report["t6Ready"], false);
    }
}

#[test]
fn same_source_requires_external_profile() {
    let (out, report) = run(&bundle(), true, false);
    assert!(!out.status.success());
    assert_eq!(report["t6Ready"], false);
}

fn assemble_frames(
    frames: &[Value],
    dir: &std::path::Path,
) -> (std::process::Output, std::path::PathBuf) {
    let out_path = dir.join("assembled.json");
    let profile_path = dir.join("profile.json");
    fs::write(
        &profile_path,
        serde_json::to_vec(&frames[0]["profile"]).unwrap(),
    )
    .unwrap();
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

#[test]
fn assemble_raw_four_frames_verify_as_strict_matrix() {
    let dir = tempfile::tempdir().unwrap();
    let (out, path) = assemble_frames(&single_frames(), dir.path());
    assert!(out.status.success(), "{}", diagnostic(&out));
    assert!(diagnostic(&out).contains("ASSEMBLE_RAW_RESULT=PASS"));
    assert!(diagnostic(&out).contains("ASSEMBLE_RAW_RESULT_JSON:"));
    let bytes = fs::read(&path).unwrap();
    let assembled: Value = serde_json::from_slice(&bytes).unwrap();
    let mut profile = assembled["profile"].clone();
    profile["sample_digest_domain"] = json!("source_file_sha256_prefix12");
    profile["sample_digest"] = json!(
        &multi_agents_manager_lib::services::codex_desktop_uia_proof::sha256_hex(&bytes)[..12]
    );
    let profile_path = dir.path().join("strict-profile.json");
    fs::write(&profile_path, serde_json::to_vec(&profile).unwrap()).unwrap();
    let verified = Command::new(env!("CARGO_BIN_EXE_uia_smoke"))
        .arg("--verify-matrix")
        .arg(path)
        .arg("--profile")
        .arg(profile_path)
        .args(["--expect-package", PACKAGE])
        .output()
        .unwrap();
    assert!(verified.status.success(), "{}", diagnostic(&verified));
    assert!(
        diagnostic(&verified).contains("VERIFY_MATRIX_RESULT=PASS"),
        "{}",
        diagnostic(&verified)
    );
}

#[test]
fn empty_profile_frames_register_and_verify_without_changing_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let frames = single_frames();
    let profile_path = dir.path().join("rules.json");
    fs::write(
        &profile_path,
        serde_json::to_vec(&frames[0]["profile"]).unwrap(),
    )
    .unwrap();
    let assembled = dir.path().join("assembled.json");
    let mut command = Command::new(env!("CARGO_BIN_EXE_uia_smoke"));
    command.arg("--assemble-raw").arg(&assembled);
    let mut inputs = Vec::new();
    for (i, mut frame) in frames.into_iter().enumerate() {
        frame["profile"] = serde_json::to_value(RawProfileDeclaration::default()).unwrap();
        let path = dir.path().join(format!("input-{i}.json"));
        let bytes = serde_json::to_vec(&frame).unwrap();
        fs::write(&path, &bytes).unwrap();
        inputs.push((
            path.clone(),
            multi_agents_manager_lib::services::codex_desktop_uia_proof::sha256_hex(&bytes),
        ));
        command.arg("--frame").arg(path);
    }
    let output = command
        .arg("--profile")
        .arg(&profile_path)
        .args(["--expect-package", PACKAGE])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", diagnostic(&output));
    let registered = dir.path().join("registered.json");
    let rust = dir.path().join("registered.rs");
    let output = Command::new(env!("CARGO_BIN_EXE_uia_smoke"))
        .arg("--register-profile")
        .arg(&assembled)
        .arg("--profile")
        .arg(&profile_path)
        .args(["--expect-package", PACKAGE])
        .arg("--json-out")
        .arg(&registered)
        .arg("--rust-out")
        .arg(&rust)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", diagnostic(&output));
    assert!(registered.is_file() && rust.is_file());
    let output = Command::new(env!("CARGO_BIN_EXE_uia_smoke"))
        .arg("--verify-t6-w1")
        .arg(&assembled)
        .arg("--profile")
        .arg(&registered)
        .args(["--expect-package", PACKAGE])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", diagnostic(&output));
    for (path, digest) in inputs {
        assert_eq!(
            multi_agents_manager_lib::services::codex_desktop_uia_proof::sha256_hex(
                &fs::read(path).unwrap()
            ),
            digest
        );
    }
}

#[test]
fn assemble_raw_rejects_capture_window_over_thirty_minutes() {
    let mut frames = single_frames();
    frames[3]["frames"][0]["captured_at_unix_ms"] = json!(1_700_001_800_001u64);
    let dir = tempfile::tempdir().unwrap();
    let (out, _) = assemble_frames(&frames, dir.path());
    assert!(!out.status.success());
    assert!(
        diagnostic(&out).contains("assemble_capture_window_too_wide"),
        "{}",
        diagnostic(&out)
    );
}

#[test]
fn assemble_raw_rejects_inconsistent_history() {
    let mut frames = single_frames();
    frames[2]["history"]["records"][0]["messages"][1]["digest"] = json!("aaaaaaaaaaaa");
    let dir = tempfile::tempdir().unwrap();
    let (out, _) = assemble_frames(&frames, dir.path());
    assert!(!out.status.success());
    assert!(
        diagnostic(&out).contains("assemble_history_mismatch"),
        "{}",
        diagnostic(&out)
    );
}

#[test]
fn assemble_raw_rejects_non_increasing_sequence() {
    let mut frames = single_frames();
    frames[2]["frames"][0]["seq"] = json!(2);
    let dir = tempfile::tempdir().unwrap();
    let (out, _) = assemble_frames(&frames, dir.path());
    assert!(!out.status.success());
    assert!(
        diagnostic(&out).contains("assemble_seq_not_increasing"),
        "{}",
        diagnostic(&out)
    );
}

#[test]
fn assemble_raw_rejects_inconsistent_package() {
    let mut frames = single_frames();
    frames[2]["capture"]["package_version"] = json!("26.1120.6357.0");
    let dir = tempfile::tempdir().unwrap();
    let (out, _) = assemble_frames(&frames, dir.path());
    assert!(!out.status.success());
    assert!(
        diagnostic(&out).contains("assemble_package_mismatch"),
        "{}",
        diagnostic(&out)
    );
}

#[test]
fn assemble_raw_rejects_missing_side_generation() {
    let mut frames = single_frames();
    frames[1]["frames"][0]["formal_generation"]
        .as_object_mut()
        .unwrap()
        .remove("side");
    let dir = tempfile::tempdir().unwrap();
    let (out, _) = assemble_frames(&frames, dir.path());
    assert!(!out.status.success());
    assert!(
        diagnostic(&out).contains("assemble_generation_missing"),
        "{}",
        diagnostic(&out)
    );
}

// T6 W1 的外部档案绑定完整文件字节，不能用内嵌档案代替。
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

#[test]
fn register_profile_does_not_write_outputs_on_failed_verification() {
    let dir = tempfile::tempdir().unwrap();
    let (out, _) = run_register(
        &bundle(),
        dir.path(),
        "OpenAI.Codex_2p2nqsd0c76g0:26.1120.6357.0",
    );
    assert!(!out.status.success(), "{}", diagnostic(&out));
    assert!(
        diagnostic(&out).contains("REGISTER_PROFILE_FAILED: reason="),
        "{}",
        diagnostic(&out)
    );
    assert!(!dir.path().join("registered.json").exists());
    assert!(!dir.path().join("registered.rs").exists());
}

#[test]
fn register_profile_binds_sample_and_rule_digests() {
    let dir = tempfile::tempdir().unwrap();
    let (out, bytes) = run_register(&bundle(), dir.path(), PACKAGE);
    assert!(out.status.success(), "{}", diagnostic(&out));
    assert!(diagnostic(&out).contains("REGISTER_PROFILE_RESULT=PASS"));
    let json_bytes = fs::read(dir.path().join("registered.json")).unwrap();
    let profile: RawProfileDeclaration = serde_json::from_slice(&json_bytes).unwrap();
    let sample = multi_agents_manager_lib::services::codex_desktop_uia_proof::sha256_hex(&bytes);
    assert_eq!(profile.sample_digest.as_deref(), Some(&sample[..12]));
    assert_eq!(
        profile.rule_digest.as_deref(),
        Some(profile.compute_rule_digest().as_str())
    );
    let rust = fs::read_to_string(dir.path().join("registered.rs")).unwrap();
    let registered: Value = serde_json::from_slice(&json_bytes).unwrap();
    assert_eq!(
        registered["expected_scope_digest"],
        bundle()["capture"]["scope_binding"]
    );
    assert!(rust.contains("expected_scope_digest"));
    assert!(rust.contains("crate::services::codex_desktop_uia_proof::RawMarkerAttribute"));
    assert!(rust.contains("TARGET_STRUCTURE_PROFILE"));
    assert!(rust.contains(&sample[..12]));
}

#[test]
fn profile_status_reports_unregistered_profile_and_rule_digest_shape() {
    let out = Command::new(env!("CARGO_BIN_EXE_uia_smoke"))
        .arg("--profile-status")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", diagnostic(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let status: Value = stdout
        .lines()
        .find_map(|line| {
            line.strip_prefix("PROFILE_STATUS_JSON").and_then(|value| {
                serde_json::from_str(
                    value.trim_start_matches(|c: char| c == ':' || c == '=' || c.is_whitespace()),
                )
                .ok()
            })
        })
        .expect("PROFILE_STATUS_JSON 必须包含有效 JSON");
    assert_eq!(status["available"], false, "{status}");
    let digest = status["rule_digest"]
        .as_str()
        .expect("rule_digest 必须为字符串");
    assert!(
        digest.is_empty() || (digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())),
        "{status}"
    );
}

#[test]
fn t6_w1_accepts_zero_competitors_and_proves_role_and_history() {
    let (out, report) = run_t6_w1(&bundle(), true, PACKAGE);
    assert!(out.status.success(), "{}", diagnostic(&out));
    assert!(diagnostic(&out).contains("T6_W1_RESULT=PASS"));
    assert_eq!(report["t6W1Ready"], true, "{report}");
    assert_eq!(report["roleSource"], "proven", "{report}");
    assert_eq!(report["formalHistory"], "proven", "{report}");
    assert_eq!(
        report["formalHistoryExclusivity"], "a_b_exclusive",
        "{report}"
    );
    assert_eq!(report["competitorScope"], "excluded", "{report}");
    assert_eq!(report["productionCurrentAExclusive"], true, "{report}");
    assert_eq!(report["sendable"], false, "{report}");
    assert!(
        report["productionNote"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "{report}"
    );
    assert_eq!(report["competitorUsedAsProof"], false, "{report}");
    let b = bundle();
    assert_eq!(report["scopeBindingDigest"], b["capture"]["scope_binding"]);
    assert_eq!(report["captureToolSha256"], b["capture"]["tool_sha256"]);
    let verifier = report["verifierToolSha256"]
        .as_str()
        .expect("verifier digest");
    assert_eq!(verifier, b["capture"]["tool_sha256"].as_str().unwrap());
    assert_eq!(verifier.len(), 64);
    assert!(verifier
        .bytes()
        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)));
    for key in ["bundleSha256", "profileSha256"] {
        assert_eq!(report[key].as_str().unwrap().len(), 64, "{report}");
    }
    assert_eq!(report["profileSampleDigest"].as_str().unwrap().len(), 12);
    assert_eq!(report["captureSpanMs"], 3000);
    assert_eq!(report["frameTimesPresent"], 4);
}

#[test]
fn t6_w1_accepts_approved_capture_digest_and_rejects_invalid_values() {
    let mut b = bundle();
    let verifier = b["capture"]["tool_sha256"].as_str().unwrap().to_owned();
    let approved = if verifier == "a".repeat(64) {
        "b".repeat(64)
    } else {
        "a".repeat(64)
    };
    b["capture"]["tool_sha256"] = json!(approved);
    let (out, report) = run_t6_w1_with_capture(&b, true, PACKAGE, Some(&approved));
    assert!(out.status.success(), "{}", diagnostic(&out));
    assert_eq!(report["captureToolSha256"], approved);
    assert_eq!(report["verifierToolSha256"], verifier);
    for invalid in [verifier.clone(), approved.to_uppercase(), "abc".to_string()] {
        let (out, _) = run_t6_w1_with_capture(&b, true, PACKAGE, Some(&invalid));
        assert!(!out.status.success(), "{invalid}: {}", diagnostic(&out));
    }
    let (out, _) = run_t6_w1(&b, true, PACKAGE);
    assert!(!out.status.success(), "{}", diagnostic(&out));
}

#[test]
fn t6_w1_rejects_duplicate_alias_and_non_aba_targets() {
    for (duplicate, expected) in [
        (true, "raw_frame_duplicate_alias"),
        (false, "matrix_first_frames_not_aba"),
    ] {
        let mut b = bundle();
        if duplicate {
            b["frames"][2]["alias"] = json!("f1");
        } else {
            b["frames"][1]["target_alias"] = json!("A");
        }
        let (out, report) = run_t6_w1(&b, true, PACKAGE);
        assert!(!out.status.success(), "{}", diagnostic(&out));
        assert!(
            format!("{}{report}", diagnostic(&out)).contains(expected),
            "{} {report}",
            diagnostic(&out)
        );
    }
}

#[test]
fn t6_w1_reports_unverified_competitors_without_using_them_as_proof() {
    let mut b = bundle();
    b["history"]["unverified_competitor_count"] = json!(3);
    let (out, report) = run_t6_w1(&b, true, PACKAGE);
    assert!(out.status.success(), "{}", diagnostic(&out));
    assert_eq!(report["t6W1Ready"], true, "{report}");
    assert_eq!(report["roleSource"], "proven", "{report}");
    assert_eq!(report["formalHistory"], "proven", "{report}");
    assert_eq!(
        report["formalHistoryExclusivity"], "a_b_exclusive",
        "{report}"
    );
    assert_eq!(report["competitorScope"], "unverified", "{report}");
    assert_eq!(report["productionCurrentAExclusive"], false, "{report}");
    assert_eq!(report["sendable"], false, "{report}");
    assert_eq!(report["competitorCount"], 3, "{report}");
    assert_eq!(report["competitorUsedAsProof"], false, "{report}");
    assert_eq!(
        report["aIdentityBasis"], "content_and_role_alignment",
        "{report}"
    );
}

#[test]
fn t6_w1_rejects_unknown_competitor_count() {
    let mut b = bundle();
    b["history"]["unverified_competitor_count"] = Value::Null;
    let (out, report) = run_t6_w1(&b, true, PACKAGE);
    assert!(!out.status.success(), "{}", diagnostic(&out));
    assert_eq!(report["t6W1Ready"], false, "{report}");
    assert_eq!(report["roleSource"], "proven", "{report}");
    assert_eq!(report["formalHistory"], "proven", "{report}");
    assert_eq!(
        report["formalHistoryExclusivity"], "a_b_exclusive",
        "{report}"
    );
    assert_eq!(report["competitorScope"], "unknown", "{report}");
    assert_eq!(report["productionCurrentAExclusive"], false, "{report}");
    assert_eq!(report["sendable"], false, "{report}");
    assert_eq!(report["competitorUsedAsProof"], false, "{report}");
}

#[test]
fn t6_w1_missing_b_evidence_cannot_prove_ab_exclusivity() {
    let mut b = bundle();
    b["frames"][1]["target_alias"] = json!("A");
    let (out, report) = run_t6_w1(&b, true, PACKAGE);
    assert!(!out.status.success(), "{}", diagnostic(&out));
    assert_eq!(report["formalHistoryExclusivity"], "unproven", "{report}");
    assert_eq!(report["t6W1Ready"], false, "{report}");
}

#[test]
fn t6_w1_rejects_unproven_role_source() {
    let mut b = bundle();
    b["profile"]["role_markers"] = json!([]);
    let profile: RawProfileDeclaration = serde_json::from_value(b["profile"].clone()).unwrap();
    b["profile"]["rule_digest"] = json!(profile.compute_rule_digest());
    let (out, report) = run_t6_w1(&b, true, PACKAGE);
    assert!(!out.status.success(), "{}", diagnostic(&out));
    assert_eq!(report["t6W1Ready"], false, "{report}");
}

#[test]
fn t6_w1_rejects_a3_role_sequence_different_from_a1() {
    let mut b = bundle();
    b["frames"][2]["nodes"][1]["class_tokens"] = json!(["synthetic-assistant-turn"]);
    b["frames"][2]["nodes"][1]["text_anchor"] = json!("Assistant");
    let (out, report) = run_t6_w1(&b, true, PACKAGE);
    assert!(!out.status.success(), "{}", diagnostic(&out));
    assert_eq!(report["t6W1Ready"], false, "{report}");
}

#[test]
fn t6_w1_rejects_fourth_frame_without_off_bottom_or_gap() {
    let mut b = bundle();
    b["frames"][3] = b["frames"][0].clone();
    b["frames"][3]["alias"] = json!("f4");
    b["frames"][3]["seq"] = json!(4);
    let (out, report) = run_t6_w1(&b, true, PACKAGE);
    assert!(!out.status.success(), "{}", diagnostic(&out));
    assert_eq!(report["t6W1Ready"], false, "{report}");
}

#[test]
fn t6_w1_rejects_profile_not_bound_to_bundle_bytes() {
    let (out, report) = run_t6_w1(&bundle(), false, PACKAGE);
    assert!(!out.status.success(), "{}", diagnostic(&out));
    assert_eq!(report["t6W1Ready"], false, "{report}");
}

#[test]
fn t6_w1_rejects_different_expected_package() {
    let (out, report) = run_t6_w1(&bundle(), true, "OpenAI.Codex_2p2nqsd0c76g0:26.1120.6357.0");
    assert!(!out.status.success(), "{}", diagnostic(&out));
    assert_eq!(report["t6W1Ready"], false, "{report}");
}

#[test]
fn assemble_rejects_missing_or_inconsistent_capture_bindings_and_times() {
    for case in 0..6 {
        let mut frames = single_frames();
        let expected = match case {
            0 => {
                frames[0]["capture"]
                    .as_object_mut()
                    .unwrap()
                    .remove("scope_binding");
                "assemble_scope_binding_missing"
            }
            1 => {
                frames[0]["capture"]
                    .as_object_mut()
                    .unwrap()
                    .remove("tool_sha256");
                "assemble_tool_sha256_missing"
            }
            2 => {
                frames[2]["capture"]["scope_binding"] = json!("b".repeat(64));
                "assemble_scope_binding_mismatch"
            }
            3 => {
                frames[2]["capture"]["tool_sha256"] = json!("b".repeat(64));
                "assemble_tool_sha256_mismatch"
            }
            4 => {
                frames[2]["frames"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("captured_at_unix_ms");
                "assemble_capture_time_missing"
            }
            _ => {
                frames[2]["frames"][0]["captured_at_unix_ms"] = json!(1_700_000_000_500u64);
                "assemble_capture_time_out_of_order"
            }
        };
        let dir = tempfile::tempdir().unwrap();
        let (out, path) = assemble_frames(&frames, dir.path());
        assert!(!out.status.success(), "case={case}: {}", diagnostic(&out));
        assert!(
            diagnostic(&out).contains(expected),
            "case={case}: {}",
            diagnostic(&out)
        );
        assert!(!path.exists());
    }
}

#[test]
fn t6_w1_rejects_fourth_frame_target_b() {
    let mut b = bundle();
    b["frames"][3]["target_alias"] = json!("B");
    let (out, report) = run_t6_w1(&b, true, PACKAGE);
    assert!(!out.status.success(), "{}", diagnostic(&out));
    assert!(diagnostic(&out).contains("T6_W1_RESULT=FAIL"));
    assert!(report.to_string().contains("fourth_frame_"), "{report}");
}

#[test]
fn t6_w1_rejects_weakened_matrix_declaration() {
    for case in 0..4 {
        let mut b = bundle();
        match case {
            0 => b["matrix"]["required_rejected_targets"] = json!([]),
            1 => b["matrix"]["required_rejected_targets"] = json!(["B"]),
            2 => b["matrix"]["required_proven_targets"] = json!(["A"]),
            _ => b["matrix"]["require_off_bottom_or_gap_rejection"] = json!(false),
        }
        let (out, report) = run_t6_w1(&b, true, PACKAGE);
        assert!(!out.status.success(), "case={case}: {}", diagnostic(&out));
        assert_eq!(report["t6W1Ready"], false, "case={case}: {report}");
    }
}

#[test]
fn t6_w1_rejects_markers_without_list_child_layer() {
    for (field, expected) in [
        ("break_markers", "profile_break_markers_not_list_child"),
        (
            "decoration_markers",
            "profile_decoration_markers_not_list_child",
        ),
    ] {
        let mut b = bundle();
        let mut marker = b["profile"]["role_markers"][0].clone();
        marker["layer"] = Value::Null;
        // 用独立 token，避免先触发“同一 token 跨角色/边界冲突”而不是本用例
        // 要覆盖的 layer 门禁。
        marker["token"] = json!("layer-check-marker");
        if field == "break_markers" {
            marker["kind"] = json!("Tool");
        }
        b["profile"][field] = json!([marker]);
        let profile: RawProfileDeclaration = serde_json::from_value(b["profile"].clone()).unwrap();
        b["profile"]["rule_digest"] = json!(profile.compute_rule_digest());
        let (out, report) = run_t6_w1(&b, true, PACKAGE);
        assert!(!out.status.success(), "{}", diagnostic(&out));
        assert!(report.to_string().contains(expected), "{report}");
    }
}

#[test]
fn register_profile_rejects_output_path_collisions_without_writes() {
    for case in 0..5 {
        let dir = tempfile::tempdir().unwrap();
        let b = bundle();
        let bytes = serde_json::to_vec(&b).unwrap();
        let bundle_path = dir.path().join("bundle.json");
        let profile_path = dir.path().join("profile.json");
        fs::write(&bundle_path, &bytes).unwrap();
        let mut profile = b["profile"].clone();
        profile["sample_digest_domain"] = json!("source_file_sha256_prefix12");
        profile["sample_digest"] = json!(
            &multi_agents_manager_lib::services::codex_desktop_uia_proof::sha256_hex(&bytes)[..12]
        );
        let profile_bytes = serde_json::to_vec(&profile).unwrap();
        fs::write(&profile_path, &profile_bytes).unwrap();
        let json_path = dir.path().join("out.json");
        let rust_path = dir.path().join("out.rs");
        let (json_out, rust_out) = match case {
            0 => (&bundle_path, &rust_path),
            1 => (&profile_path, &rust_path),
            2 => (&json_path, &bundle_path),
            3 => (&json_path, &profile_path),
            _ => (&json_path, &json_path),
        };
        let out = Command::new(env!("CARGO_BIN_EXE_uia_smoke"))
            .arg("--register-profile")
            .arg(&bundle_path)
            .arg("--profile")
            .arg(&profile_path)
            .args(["--expect-package", PACKAGE])
            .arg("--json-out")
            .arg(json_out)
            .arg("--rust-out")
            .arg(rust_out)
            .output()
            .unwrap();
        assert!(!out.status.success(), "case={case}: {}", diagnostic(&out));
        assert_eq!(fs::read(&bundle_path).unwrap(), bytes);
        assert_eq!(fs::read(&profile_path).unwrap(), profile_bytes);
        assert!(!json_path.exists());
        assert!(!rust_path.exists());
    }
}

#[test]
fn t6_w1_report_refuses_input_and_existing_paths_without_overwrite() {
    for case in 0..3 {
        let dir = tempfile::tempdir().unwrap();
        let b = bundle();
        let bytes = serde_json::to_vec(&b).unwrap();
        let bundle_path = dir.path().join("bundle.json");
        let profile_path = dir.path().join("profile.json");
        let report_path = dir.path().join("report.json");
        fs::write(&bundle_path, &bytes).unwrap();
        let mut profile = b["profile"].clone();
        profile["sample_digest_domain"] = json!("source_file_sha256_prefix12");
        profile["sample_digest"] = json!(
            &multi_agents_manager_lib::services::codex_desktop_uia_proof::sha256_hex(&bytes)[..12]
        );
        let profile_bytes = serde_json::to_vec(&profile).unwrap();
        fs::write(&profile_path, &profile_bytes).unwrap();
        fs::write(&report_path, b"existing report").unwrap();
        let destination = [&bundle_path, &profile_path, &report_path][case];
        let out = Command::new(env!("CARGO_BIN_EXE_uia_smoke"))
            .arg("--verify-t6-w1")
            .arg(&bundle_path)
            .arg("--profile")
            .arg(&profile_path)
            .args(["--expect-package", PACKAGE])
            .arg("--report")
            .arg(destination)
            .output()
            .unwrap();
        assert!(!out.status.success(), "case={case}: {}", diagnostic(&out));
        assert_eq!(fs::read(&bundle_path).unwrap(), bytes);
        assert_eq!(fs::read(&profile_path).unwrap(), profile_bytes);
        assert_eq!(fs::read(&report_path).unwrap(), b"existing report");
    }
}

#[test]
fn register_profile_refuses_existing_outputs_without_overwrite() {
    for existing_json in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let b = bundle();
        let bytes = serde_json::to_vec(&b).unwrap();
        let bundle_path = dir.path().join("bundle.json");
        let profile_path = dir.path().join("profile.json");
        fs::write(&bundle_path, &bytes).unwrap();
        let mut profile = b["profile"].clone();
        profile["sample_digest_domain"] = json!("source_file_sha256_prefix12");
        profile["sample_digest"] = json!(
            &multi_agents_manager_lib::services::codex_desktop_uia_proof::sha256_hex(&bytes)[..12]
        );
        let profile_bytes = serde_json::to_vec(&profile).unwrap();
        fs::write(&profile_path, &profile_bytes).unwrap();
        let json_path = dir.path().join("out.json");
        let rust_path = dir.path().join("out.rs");
        let existing = if existing_json {
            &json_path
        } else {
            &rust_path
        };
        fs::write(existing, b"existing output").unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_uia_smoke"))
            .arg("--register-profile")
            .arg(&bundle_path)
            .arg("--profile")
            .arg(&profile_path)
            .args(["--expect-package", PACKAGE])
            .arg("--json-out")
            .arg(&json_path)
            .arg("--rust-out")
            .arg(&rust_path)
            .output()
            .unwrap();
        assert!(!out.status.success(), "{}", diagnostic(&out));
        assert_eq!(fs::read(existing).unwrap(), b"existing output");
        assert_eq!(fs::read(bundle_path).unwrap(), bytes);
        assert_eq!(fs::read(profile_path).unwrap(), profile_bytes);
        assert!(!(if existing_json {
            &rust_path
        } else {
            &json_path
        })
        .exists());
    }
}

#[test]
fn t6_w1_rejects_external_profile_scope_mismatch() {
    let dir = tempfile::tempdir().unwrap();
    let b = bundle();
    let bytes = serde_json::to_vec(&b).unwrap();
    let bundle_path = dir.path().join("bundle.json");
    fs::write(&bundle_path, &bytes).unwrap();
    let mut profile = b["profile"].clone();
    profile["sample_digest_domain"] = json!("source_file_sha256_prefix12");
    profile["sample_digest"] = json!(
        &multi_agents_manager_lib::services::codex_desktop_uia_proof::sha256_hex(&bytes)[..12]
    );
    profile["expected_scope_digest"] = json!("f".repeat(64));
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
    assert!(!out.status.success(), "{}", diagnostic(&out));
    let report: Value = serde_json::from_slice(&fs::read(report_path).unwrap()).unwrap();
    assert_eq!(report["t6W1Ready"], false, "{report}");
}
