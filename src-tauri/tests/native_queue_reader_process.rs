#![cfg(all(windows, debug_assertions, feature = "native-queue-reader-tests"))]
#[path = "support/native_queue_reader_fixture.rs"]
mod fixture;
use fixture::{Fixture, StaticWalFixture, THREAD};
use multi_agents_manager_lib::remote::codex_native_queue_reader::{
    protocol, reader_client::ProcessReaderClient,
};
use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

fn lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}
fn request(op: &str, args: Value) -> Value {
    json!({"v":1,"id":"0123456789abcdef0123456789abcdef","op":op,"thread_id":THREAD,"args":args,"test":{"counts":true,"checkpoint":null}})
}
fn invoke(value: Value) -> (i32, Value) {
    let client =
        ProcessReaderClient::with_executable_for_tests(env!("CARGO_BIN_EXE_tuvis")).unwrap();
    let bytes = protocol::encode_frame(&serde_json::to_vec(&value).unwrap());
    let run = client
        .run_raw_bytes_for_tests(&bytes, Duration::from_secs(15))
        .unwrap();
    assert!(run.stdout_bytes.len() >= 4, "缺少完整响应帧");
    let length = u32::from_le_bytes(run.stdout_bytes[..4].try_into().unwrap()) as usize;
    assert_eq!(run.stdout_bytes.len(), length + 4);
    let response: Value = serde_json::from_slice(&run.stdout_bytes[4..]).unwrap();
    assert_eq!(response["id"], value["id"]);
    assert_eq!(response["op"], value["op"]);
    (run.exit_code, response)
}
// 直接启动同一 reader 入口，以独立环境构造不完整的启动范围；不从请求推导授权。
fn invoke_with_startup_env(value: Value, startup: [Option<&str>; 3]) -> (i32, Value) {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let names = [
        "TUVIS_NQ_READER_V1_APPROVED_THREAD",
        "TUVIS_NQ_READER_V1_APPROVED_DATA_ROOT",
        "TUVIS_NQ_READER_V1_APPROVED_CODEX_HOME",
    ];
    let mut command = Command::new(env!("CARGO_BIN_EXE_tuvis"));
    command
        .arg("--tuvis-nq-reader-v1")
        .env_clear()
        .env(
            "TUVIS_NQ_READER_V1_SCOPE",
            "0123456789abcdef0123456789abcdef",
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (name, value) in names.into_iter().zip(startup) {
        if let Some(value) = value {
            command.env(name, value);
        }
    }
    let mut child = command.spawn().unwrap();
    let frame = protocol::encode_frame(&serde_json::to_vec(&value).unwrap());
    child.stdin.take().unwrap().write_all(&frame).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.stdout.len() >= 4, "缺少响应帧: {:?}", output.stderr);
    let length = u32::from_le_bytes(output.stdout[..4].try_into().unwrap()) as usize;
    assert_eq!(output.stdout.len(), length + 4);
    let response: Value = serde_json::from_slice(&output.stdout[4..]).unwrap();
    assert_eq!(response["id"], value["id"]);
    assert_eq!(response["op"], value["op"]);
    (output.status.code().unwrap(), response)
}

#[test]
fn startup_scope_rejects_missing_partial_invalid_and_mismatched_before_queries() {
    let _lock = lock();
    let f = Fixture::new();
    let data = f.roots.data_root.as_str();
    let home = f.roots.codex_home.as_str();
    let cases = [
        ("missing", [None, None, None], "InvalidThread"),
        (
            "missing thread",
            [None, Some(data), Some(home)],
            "InvalidThread",
        ),
        (
            "missing data root",
            [Some(THREAD), None, Some(home)],
            "InvalidThread",
        ),
        (
            "missing codex home",
            [Some(THREAD), Some(data), None],
            "InvalidThread",
        ),
        (
            "invalid thread",
            [Some("bad"), Some(data), Some(home)],
            "InvalidThread",
        ),
        (
            "invalid data root",
            [Some(THREAD), Some("relative"), Some(home)],
            "InvalidThread",
        ),
        (
            "invalid codex home",
            [Some(THREAD), Some(data), Some("relative")],
            "InvalidThread",
        ),
        (
            "wrong thread",
            [
                Some("01a17628-1111-7def-8123-000000000002"),
                Some(data),
                Some(home),
            ],
            "InvalidThread",
        ),
        (
            "wrong data root",
            [Some(THREAD), Some(home), Some(home)],
            "InvalidRoots",
        ),
        (
            "wrong codex home",
            [Some(THREAD), Some(data), Some(data)],
            "InvalidRoots",
        ),
    ];
    for (case, startup, error) in cases {
        let (exit, response) = invoke_with_startup_env(
            request("ResolveApprovedA", json!({"roots": f.roots})),
            startup,
        );
        let (expected_exit, expected_stage) = match error {
            "InvalidThread" => (11, "request"),
            "InvalidRoots" => (10, "roots"),
            _ => unreachable!(),
        };
        assert_eq!(exit, expected_exit, "{case}: {response}");
        assert_eq!(response["error"]["code"], error, "{case}: {response}");
        assert_eq!(
            response["error"]["stage"], expected_stage,
            "{case}: {response}"
        );
        assert!(response.get("result").is_none(), "{case}: {response}");
        assert_eq!(response["diag"]["status"], "produced", "{case}: {response}");
        assert_ne!(response["diag"]["reader_pid"], std::process::id());
        for counter in [
            "state_path_access_attempts",
            "state_index_query_attempts",
            "history_body_query_attempts",
            "history_status_queries",
            "state_status_queries",
            "rollout_open_count",
            "rollout_sample_reads",
        ] {
            assert_eq!(response["diag"][counter], 0, "{case}: {response}");
        }
    }
}

#[test]
fn valid_startup_scope_reaches_state_path_access() {
    let _lock = lock();
    let f = Fixture::new();
    let (exit, response) = invoke_with_startup_env(
        request("ResolveApprovedA", json!({"roots": f.roots})),
        [
            Some(THREAD),
            Some(&f.roots.data_root),
            Some(&f.roots.codex_home),
        ],
    );
    assert_eq!(exit, 0, "{response}");
    assert_eq!(response["ok"], true, "{response}");
    assert_eq!(response["diag"]["status"], "produced", "{response}");
    assert_ne!(response["diag"]["reader_pid"], std::process::id());
    assert!(
        response["diag"]["state_path_access_attempts"]
            .as_u64()
            .unwrap()
            > 0,
        "{response}"
    );
}

#[test]
fn p02_wal_native_writer_commits_and_checkpoints() {
    let _lock = lock();
    let f = fixture::WalFixture::new();
    for db in [&f.state_writer, &f.history_writer] {
        let (busy, frames, checkpointed): (i64, i64, i64) = db
            .query_row("PRAGMA wal_checkpoint(FULL)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(busy, 0);
        assert!(frames > 0);
        assert_eq!(frames, checkpointed);
    }
}

#[test]
fn p02_wal_resolve_reads_state_index() {
    let _lock = lock();
    let f = fixture::WalFixture::new();
    f.assert_wal_only();
    let (exit, response) = invoke(request(
        "ResolveApprovedA",
        json!({"roots":f.fixture.roots}),
    ));
    assert_eq!(exit, 0, "{response}");
    assert_eq!(response["diag"]["state_index_query_attempts"], 1);
    f.assert_wal_only();
}

#[test]
fn p05_wal_busy_reads_history_idle() {
    let _lock = lock();
    let f = fixture::WalFixture::new();
    f.assert_wal_only();
    let (exit, response) = invoke(request("ReadBusyA", json!(f.fixture.expected())));
    assert_eq!(exit, 0, "{response}");
    assert_eq!(response["result"]["state"], "idle");
    assert_eq!(response["result"]["basis"], "history");
    assert_eq!(response["diag"]["history_status_queries"], 1);
    assert_eq!(response["diag"]["state_status_queries"], 0);
    f.assert_wal_only();
}

#[test]
fn p04_wal_messages_read_history_sentinels() {
    let _lock = lock();
    let f = fixture::WalFixture::new();
    f.assert_wal_only();
    let (exit, response) = invoke(request(
        "ReadMessagesA",
        json!({"expected":f.fixture.expected(),"limit":20}),
    ));
    assert_eq!(exit, 0, "{response}");
    let body = response["result"].to_string();
    assert!(body.contains("HISTORY_USER_SENTINEL") && body.contains("HISTORY_ASSISTANT_SENTINEL"));
    assert!(!body.contains("ROLLOUT_SENTINEL"));
    assert_eq!(response["diag"]["state_index_query_attempts"], 1);
    assert_eq!(response["diag"]["rollout_open_count"], 1);
    assert!(
        response["diag"]["rollout_identity_checks"]
            .as_u64()
            .unwrap()
            >= 1
    );
    assert_eq!(response["diag"]["rollout_sample_reads"], 0);
    assert_eq!(response["diag"]["history_body_query_attempts"], 1);
    assert!(response["diag"]["history_body_rows"].as_u64().unwrap() > 0);
    f.assert_wal_only();
}

#[test]
fn p01_extra_request_frame_is_rejected() {
    let _lock = lock();
    let f = Fixture::new();
    let value = request("ResolveApprovedA", json!({"roots":f.roots}));
    let frame = protocol::encode_frame(&serde_json::to_vec(&value).unwrap());
    let mut bytes = frame.clone();
    bytes.extend_from_slice(&frame);
    let client =
        ProcessReaderClient::with_executable_for_tests(env!("CARGO_BIN_EXE_tuvis")).unwrap();
    let run = client
        .run_raw_bytes_for_tests(&bytes, Duration::from_secs(15))
        .unwrap();
    assert_eq!(run.exit_code, 11);
    let payload: Value = serde_json::from_slice(&run.stdout_bytes[4..]).unwrap();
    assert_eq!(payload["error"]["code"], "ProtocolViolation");
    assert!(payload.get("result").is_none());
}
#[test]
fn p01_valid_resolve_produces_bound_expected() {
    let _lock = lock();
    let f = Fixture::new();
    let (exit, response) = invoke(request("ResolveApprovedA", json!({"roots":f.roots})));
    assert_eq!(exit, 0, "{response}");
    assert_eq!(response["ok"], true);
}
#[test]
fn p03_changed_state_source_rejects_before_history_query() {
    let _lock = lock();
    let f = Fixture::new();
    let expected = f.expected();
    let db = rusqlite::Connection::open(&f.state).unwrap();
    db.execute("UPDATE threads SET source='cli'", []).unwrap();
    drop(db);
    let (exit, response) = invoke(request(
        "ReadMessagesA",
        json!({"expected":expected,"limit":20}),
    ));
    assert_eq!(exit, 10, "{response}");
    assert!(
        response["error"]["code"] == "SourceUnproven"
            || response["error"]["code"] == "BindingMismatch",
        "{response}"
    );
    assert_eq!(response["diag"]["status"], "produced");
    assert_eq!(response["diag"]["history_body_query_attempts"], 0);
    assert_eq!(response["diag"]["history_body_rows"], 0);
}
#[test]
fn p04_messages_read_history_sentinels_with_nonzero_query_count() {
    let _lock = lock();
    let f = Fixture::new();
    let (exit, response) = invoke(request(
        "ReadMessagesA",
        json!({"expected":f.expected(),"limit":20}),
    ));
    assert_eq!(exit, 0, "{response}");
    let body = response["result"].to_string();
    assert!(
        body.contains("HISTORY_USER_SENTINEL") && body.contains("HISTORY_ASSISTANT_SENTINEL"),
        "{response}"
    );
    assert!(!body.contains("ROLLOUT_SENTINEL"));
    assert_eq!(response["diag"]["state_index_query_attempts"], 1);
    assert_eq!(response["diag"]["history_body_query_attempts"], 1);
    assert_eq!(response["diag"]["rollout_open_count"], 1);
    assert!(
        response["diag"]["rollout_identity_checks"]
            .as_u64()
            .unwrap()
            >= 1
    );
    assert_eq!(response["diag"]["rollout_sample_reads"], 0);
    assert!(response["diag"]["history_body_rows"].as_u64().unwrap() > 0);
}
#[test]
fn p05_busy_rejects_unrecognized_history_status_without_state_fallback() {
    let _lock = lock();
    let f = Fixture::new();
    let expected = f.expected();
    let db = rusqlite::Connection::open(&f.history).unwrap();
    db.execute("UPDATE thread_turns SET status='unrecognized'", [])
        .unwrap();
    drop(db);
    let (exit, response) = invoke(request("ReadBusyA", json!(expected)));
    assert_eq!(exit, 10, "{response}");
    assert_eq!(
        response["error"]["code"], "StatusUnrecognized",
        "{response}"
    );
    assert_eq!(response["diag"]["status"], "produced");
    assert_eq!(response["diag"]["state_status_queries"], 0);
}
#[test]
fn p06_complete_rollout_produces_watermark() {
    let _lock = lock();
    let f = Fixture::new();
    let (exit, response) = invoke(request("CaptureWatermarkA", json!(f.expected())));
    assert_eq!(exit, 0, "{response}");
    assert_eq!(
        response["result"]["watermark"]["file_len"],
        std::fs::metadata(&f.rollout).unwrap().len()
    );
    assert_eq!(response["result"]["watermark"]["record_count"], 2);
    assert_eq!(response["diag"]["rollout_open_count"], 1);
}

fn watermark(f: &Fixture) -> Value {
    use sha2::Digest;
    use std::os::windows::fs::MetadataExt;
    let bytes = std::fs::read(&f.rollout).unwrap();
    let digest = sha2::Sha256::digest(&bytes);
    let sha = digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    json!({"file_id":f.expected().rollout.file_id,"file_created":std::fs::metadata(&f.rollout).unwrap().creation_time(),"session_meta_id":THREAD,"file_len":bytes.len(),"record_count":2,"prefix_sha256":sha})
}

macro_rules! p01_operation {
    ($name:ident, $op:literal, $args:expr) => {
        #[test]
        fn $name() {
            let _lock = lock();
            let f = Fixture::new();
            let args: Value = ($args)(&f);
            let (exit, response) = invoke(request($op, args));
            assert_eq!(exit, 0, "{response}");
            assert_eq!(response["ok"], true, "{response}");
            assert_eq!(response["diag"]["status"], "produced", "{response}");
        }
    };
}
p01_operation!(
    p01_verify_bound_one_process,
    "VerifyBoundA",
    |f: &Fixture| json!(f.expected())
);
p01_operation!(
    p01_read_messages_one_process,
    "ReadMessagesA",
    |f: &Fixture| json!({"expected":f.expected(),"limit":20})
);
p01_operation!(p01_read_busy_one_process, "ReadBusyA", |f: &Fixture| json!(
    f.expected()
));
p01_operation!(
    p01_capture_one_process,
    "CaptureWatermarkA",
    |f: &Fixture| json!(f.expected())
);
p01_operation!(
    p01_verify_watermark_one_process,
    "VerifyWatermarkA",
    |f: &Fixture| json!({"expected":f.expected(),"watermark":watermark(f)})
);
p01_operation!(
    p01_append_evidence_one_process,
    "ReadAppendEvidenceA",
    |f: &Fixture| json!({"expected":f.expected(),"watermark":watermark(f),"stored_user_end":null})
);

#[test]
fn p01_protocol_rejects_invalid_envelopes() {
    let _lock = lock();
    let f = Fixture::new();
    let base = request("ResolveApprovedA", json!({"roots":f.roots}));
    let client =
        ProcessReaderClient::with_executable_for_tests(env!("CARGO_BIN_EXE_tuvis")).unwrap();
    for (field, value, code) in [
        ("op", json!("Unknown"), "InvalidRequest"),
        ("v", json!(2), "UnsupportedVersion"),
        ("thread_id", json!("bad"), "InvalidThread"),
        ("unexpected", json!(1), "InvalidRequest"),
    ] {
        let mut candidate = base.clone();
        candidate[field] = value;
        let bytes = protocol::encode_frame(&serde_json::to_vec(&candidate).unwrap());
        let run = client
            .run_raw_bytes_for_tests(&bytes, Duration::from_secs(15))
            .unwrap();
        assert_eq!(run.exit_code, 11, "{field}");
        assert!(run.stdout_bytes.len() >= 4);
        let len = u32::from_le_bytes(run.stdout_bytes[..4].try_into().unwrap()) as usize;
        assert_eq!(run.stdout_bytes.len(), len + 4);
        let response: Value = serde_json::from_slice(&run.stdout_bytes[4..]).unwrap();
        assert_eq!(response["error"]["code"], code, "{field}: {response}");
        assert!(response.get("result").is_none());
    }
}

#[test]
fn p01_truncated_and_oversize_requests_are_rejected() {
    let _lock = lock();
    // 即使只测协议拒绝，raw 测试入口也要求显式启动范围（不从帧反推授权）。
    let _f = Fixture::new();
    let client =
        ProcessReaderClient::with_executable_for_tests(env!("CARGO_BIN_EXE_tuvis")).unwrap();
    for bytes in [vec![10, 0, 0, 0, b'{'], (32769_u32).to_le_bytes().to_vec()] {
        let run = client
            .run_raw_bytes_for_tests(&bytes, Duration::from_secs(15))
            .unwrap();
        assert_eq!(run.exit_code, 11);
        let response: Value = serde_json::from_slice(&run.stdout_bytes[4..]).unwrap();
        assert!(response.get("result").is_none());
        assert!(
            response["error"]["code"] == "ProtocolViolation"
                || response["error"]["code"] == "LimitExceeded"
        );
    }
}

#[test]
fn p01_direct_invocation_without_scope_is_rejected() {
    let _lock = lock();
    let run = std::process::Command::new(env!("CARGO_BIN_EXE_tuvis"))
        .arg("--tuvis-nq-reader-v1")
        .env_remove("TUVIS_NQ_READER_V1_SCOPE")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(11));
    assert!(run.stdout.is_empty());
}

macro_rules! checkpoint_case {
    ($name:ident, $checkpoint:ident) => {
        #[test]
        fn $name() {
            use multi_agents_manager_lib::remote::codex_native_queue_reader::reader_client::{
                run_test_session, ReaderCall, ReaderOperation, TestSpawnOptions,
            };
            use std::sync::Arc;
            let _lock = lock();
            let f = Fixture::new();
            let client = Arc::new(
                ProcessReaderClient::with_executable_for_tests(env!("CARGO_BIN_EXE_tuvis"))
                    .unwrap(),
            );
            let run = run_test_session(
                client,
                ReaderCall::new(THREAD, ReaderOperation::VerifyBoundA(f.expected())),
                Some(Duration::from_secs(15)),
                TestSpawnOptions {
                    test: protocol::TestOptions {
                        counts: true,
                        checkpoint: protocol::Nullable(Some(
                            protocol::ReaderCheckpoint::$checkpoint,
                        )),
                    },
                    forbid_inherited_handle: None,
                },
            );
            let ready = run.wait_ready(Duration::from_secs(10));
            run.resume();
            let (result, _) = run.join();
            assert!(
                ready.is_some(),
                "checkpoint {} not reached: {result:?}",
                stringify!($checkpoint)
            );
            assert!(result.is_ok(), "{result:?}");
        }
    };
}
checkpoint_case!(p02_after_state_verified_checkpoint, AfterStateVerified);
checkpoint_case!(p02_after_history_pinned_checkpoint, AfterHistoryPinned);
checkpoint_case!(p02_after_rollout_verified_checkpoint, AfterRolloutVerified);
checkpoint_case!(p02_after_sidecar_baseline_checkpoint, AfterSidecarBaseline);
checkpoint_case!(p02_after_sqlite_open_checkpoint, AfterSqliteOpen);
checkpoint_case!(p02_before_close_checkpoint, BeforeClose);

#[test]
fn p02_rollback_clean_fixture_resolves_and_closes() {
    let _lock = lock();
    let f = Fixture::new();
    for path in [&f.state, &f.history] {
        for suffix in ["-wal", "-shm", "-journal"] {
            assert!(!std::path::PathBuf::from(format!("{}{suffix}", path.display())).exists());
        }
    }
    let (exit, response) = invoke(request("ResolveApprovedA", json!({"roots":f.roots})));
    assert_eq!(exit, 0, "{response}");
    assert_eq!(response["diag"]["status"], "produced", "{response}");
    let phases = response["diag"]["close_unpin_phases"].as_array().unwrap();
    let state = phases
        .iter()
        .position(|p| p == "StateConnectionClosed")
        .unwrap();
    let pin = phases.iter().position(|p| p == "MainPinReleased").unwrap();
    assert!(state < pin);
}

#[test]
fn p02_invalid_companions_rejected_before_result() {
    let _lock = lock();
    for suffix in ["-wal", "-shm", "-journal"] {
        let f = Fixture::new();
        std::fs::write(format!("{}{suffix}", f.state.display()), []).unwrap();
        let (exit, response) = invoke(request("VerifyBoundA", json!(f.expected())));
        assert_eq!(exit, 10, "{suffix}: {response}");
        assert_eq!(
            response["error"]["code"], "SidecarUnproven",
            "{suffix}: {response}"
        );
        assert!(response.get("result").is_none());
    }
}

#[test]
fn p06_incomplete_last_line_is_rejected() {
    use std::io::Write;
    let _lock = lock();
    let f = Fixture::new();
    write!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&f.rollout)
            .unwrap(),
        "{{\"type\":"
    )
    .unwrap();
    let (exit, response) = invoke(request("CaptureWatermarkA", json!(f.expected())));
    assert_eq!(exit, 10, "{response}");
    assert_eq!(
        response["error"]["code"], "SnapshotIncomplete",
        "{response}"
    );
    assert!(response.get("result").is_none());
}

#[test]
fn p10_append_sample_returns_matching_user_anchors() {
    use sha2::Digest;
    use std::io::Write;
    let _lock = lock();
    let f = Fixture::new();
    let mark = watermark(&f);
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&f.rollout)
        .unwrap();
    writeln!(file, "{}",json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"new message"}]}})).unwrap();
    drop(file);
    let bytes = std::fs::read(&f.rollout).unwrap();
    let end = bytes.len();
    let hash = sha2::Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let (exit, response) = invoke(request(
        "ReadAppendEvidenceA",
        json!({"expected":f.expected(),"watermark":mark,"stored_user_end":end}),
    ));
    assert_eq!(exit, 0, "{response}");
    assert_eq!(response["result"]["stored_user_anchor"]["record_end"], end);
    assert_eq!(response["result"]["stored_user_anchor"]["digest"], hash);
    assert_eq!(
        response["result"]["unique_user_candidate"],
        response["result"]["stored_user_anchor"]
    );
    assert_eq!(response["diag"]["rollout_open_count"], 1);
}

#[test]
fn p11_append_event_limit_returns_no_partial_result() {
    use std::io::Write;
    let _lock = lock();
    let f = Fixture::new();
    let mark = watermark(&f);
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&f.rollout)
        .unwrap();
    for _ in 0..4097 {
        writeln!(file, "{}",json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"text","text":"x"}]}})).unwrap();
    }
    drop(file);
    let (exit, response) = invoke(request(
        "ReadAppendEvidenceA",
        json!({"expected":f.expected(),"watermark":mark,"stored_user_end":null}),
    ));
    assert_eq!(exit, 10, "{response}");
    assert_eq!(response["error"]["code"], "LimitExceeded", "{response}");
    assert!(response.get("result").is_none());
}

// ============================================================
// P07 · 静止形态（主库已写回、WAL 为零）
// ============================================================

/// 静止形态必须被接纳：主库 WAL 头 + 零长 WAL + SHM 在场。
///
/// 这是本次改动的核心正例：Codex 空闲时的真实形态。
#[test]
fn p07_static_wal_resolve_reads_checkpointed_state() {
    let _lock = lock();
    let f = StaticWalFixture::new();
    f.assert_static();
    let (exit, response) = invoke(request("ResolveApprovedA", json!({"roots": f.inner.roots})));
    assert_eq!(exit, 0, "{response}");
    assert_eq!(response["ok"], true, "{response}");
    // 读后伴随形态不得变化：读取本身不得创建/删除伴随文件。
    f.assert_static();
}

/// 静止形态下正文仍可读，且读到的来自主库。
#[test]
fn p07_static_wal_reads_messages_from_main_db() {
    let _lock = lock();
    let f = StaticWalFixture::new();
    f.assert_static();
    let expected = f.inner.expected();
    let (exit, response) = invoke(request(
        "ReadMessagesA",
        json!({"expected": expected, "limit": 20}),
    ));
    assert_eq!(exit, 0, "{response}");
    // 与 p04 一致：成功结果整体字符串化后查正文，避免依赖具体嵌套层级。
    let body = response["result"].to_string();
    assert!(
        body.contains("HISTORY_USER_SENTINEL") || body.contains("HISTORY_ASSISTANT_SENTINEL"),
        "checkpointed main db content must be readable; got {body}"
    );
    f.assert_static();
}

/// 零长 WAL 但 SHM 缺席 → 仍必须拒绝（不补建伴随文件）。
#[test]
fn p07_static_wal_without_shm_is_rejected() {
    let _lock = lock();
    let f = StaticWalFixture::new_without_shm();
    f.assert_static_without_state_shm();
    let (exit, response) = invoke(request("ResolveApprovedA", json!({"roots": f.inner.roots})));
    assert_eq!(exit, 10, "must reject as business refusal: {response}");
    assert_eq!(response["error"]["code"], "SidecarUnproven", "{response}");
    assert!(response.get("result").is_none(), "{response}");
    // 「不补建伴随文件」是明确验收项：子进程退出后 state -shm 仍须缺席。
    f.assert_state_shm_absent();
}

// ============================================================
// P08 · 超大非正文行不得拖垮整页（窄版 C）
// ============================================================

/// 正例：`imageGeneration` 行天然可达数 MB 且**不产出正式正文**。
/// 旧实现会先取回它的 `item_json` 计入预算再丢弃，导致整页被拒
/// （真实线程实测 2.4 MiB → `LimitExceeded` → 对外 `nq_thread_missing`）。
/// 修法只让这一已证形态不取正文载荷，其余行与预算语义不变。
#[test]
fn p08_oversized_image_generation_row_does_not_reject_the_page() {
    let _lock = lock();
    let f = StaticWalFixture::new();
    // 2.4 MiB，超过 1 MiB 单行上限。
    f.insert_oversized_row_between_sentinels("imageGeneration", 2_400_000);
    f.assert_static();
    let (exit, response) = invoke(request(
        "ReadMessagesA",
        json!({"expected": f.inner.expected(), "limit": 20}),
    ));
    assert_eq!(exit, 0, "{response}");
    let body = response["result"].to_string();
    // 两条文本都必须在，且顺序正确。
    assert!(body.contains("HISTORY_USER_SENTINEL"), "{body}");
    assert!(body.contains("HISTORY_AFTER_BIG_SENTINEL"), "{body}");
    let user = body.find("HISTORY_USER_SENTINEL").unwrap();
    let after = body.find("HISTORY_AFTER_BIG_SENTINEL").unwrap();
    assert!(user < after, "文本顺序必须保持");
    // 响应里不得出现图片载荷。
    assert!(!body.contains(&"x".repeat(1024)), "不得携带图片正文");
    // 整页仍是完整结果，不是部分结果。
    assert_eq!(response["result"]["page"]["truncated"], false, "{response}");
    f.assert_static();
}

/// 反例：同样量级的 `agentMessage` 属可投影正文 —— 单行超限必须整页拒绝，
/// 不发布任何部分正文，且仍完成显式关闭。
#[test]
fn p08_oversized_projectable_row_still_rejects_whole_page() {
    let _lock = lock();
    let f = StaticWalFixture::new();
    f.insert_oversized_row_between_sentinels("agentMessage", 2_400_000);
    f.assert_static();
    let (exit, response) = invoke(request(
        "ReadMessagesA",
        json!({"expected": f.inner.expected(), "limit": 20}),
    ));
    assert_eq!(exit, 10, "must reject as business refusal: {response}");
    assert_eq!(response["error"]["code"], "LimitExceeded", "{response}");
    assert_eq!(response["error"]["stage"], "business", "{response}");
    // 零部分正文。
    assert!(response.get("result").is_none(), "{response}");
    // 显式关闭仍然走完（关闭失败会抢占错误码）。
    let phases = response["diag"]["close_unpin_phases"]
        .as_array()
        .expect("close phases");
    assert!(
        phases.iter().any(|p| p == "StateConnectionClosed"),
        "{response}"
    );
    f.assert_static();
}
