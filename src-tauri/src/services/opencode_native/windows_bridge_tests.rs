// Windows 私有命名管道的系统 PID、登录会话、重绑与确认 pin 回归。

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
use tokio::task::JoinHandle;

use super::{same_session_directory, BridgeConfirmError, WindowsBridgeConfirmation};
use crate::remote::pairing::DeviceStore;
use crate::remote::SERVER_GLOBAL_FIXTURE_LOCK;
use crate::services::dsh_control::error::codes;
use crate::services::dsh_control::local_ipc::{IpcListener, PeerOsIdentity, WinPipeListener};
use crate::services::opencode_native::windows_target::{process_creation, VerifiedPeer};
use crate::services::opencode_native::{BridgePaths, BridgeRuntime, DiscoveryInput, NativeHub};

const ACCEPT_TIMEOUT: Duration = Duration::from_secs(5);

/// 只翻转盘符大小写：盘符大小写恒不影响真实目录身份，用于验证同一目录的
/// 另一种大小写拼写仍解析回同一规范路径。
fn flip_drive_case(path: &Path) -> std::path::PathBuf {
    let text = path.to_string_lossy().into_owned();
    let mut bytes = text.into_bytes();
    if bytes.get(1) == Some(&b':') && bytes[0].is_ascii_alphabetic() {
        bytes[0] = if bytes[0].is_ascii_uppercase() {
            bytes[0].to_ascii_lowercase()
        } else {
            bytes[0].to_ascii_uppercase()
        };
    }
    std::path::PathBuf::from(String::from_utf8(bytes).expect("drive path must stay UTF-8"))
}

#[test]
fn windows_bridge_directory_comparison_requires_canonical_identity() {
    let temp = tempfile::tempdir().expect("create temp root");
    let base = temp.path().to_path_buf();
    let plain_project = base.join("Project");
    std::fs::create_dir_all(&plain_project).expect("create project dir");
    let project = plain_project
        .canonicalize()
        .expect("canonicalize project dir");

    // 同一目录的其它可解析拼写（`\\?\` 前缀、盘符大小写、`/` 分隔符、尾部 `\`）
    // canonicalize 后指向同一真实目录，必须判为相同。
    let verbatim = std::path::PathBuf::from(format!(r"\\?\{}", plain_project.display()));
    let slashed = std::path::PathBuf::from(plain_project.to_string_lossy().replace('\\', "/"));
    let trailing = std::path::PathBuf::from(format!(r"{}\", plain_project.display()));
    let drive_flipped = flip_drive_case(&plain_project);
    for variant in [&verbatim, &slashed, &trailing, &drive_flipped] {
        assert!(
            same_session_directory(&project, variant),
            "{variant:?} 必须与 {project:?} 解析为同一目录"
        );
    }

    // 整段大小写不同的拼写：Windows 能解析时必须按真实大小写判为同一目录。
    let uppercase = std::path::PathBuf::from(plain_project.to_string_lossy().to_uppercase());
    if std::fs::canonicalize(&uppercase).is_ok() {
        assert!(
            same_session_directory(&project, &uppercase),
            "可解析的大小写变体必须与真实目录相同"
        );
    }

    // 仅大小写不同的两个**不同**目录：只有在文件系统区分大小写时才存在；
    // 大小写不敏感的文件系统会把两种拼写折叠到同一目录，此时断言为同一目录。
    let lower = plain_project.join("case-distinct");
    let upper = plain_project.join("CASE-DISTINCT");
    std::fs::create_dir(&lower).expect("create case-distinct dir");
    match std::fs::create_dir(&upper) {
        Ok(()) => assert!(
            !same_session_directory(&lower, &upper),
            "case-only directory difference must not be treated as the same directory on a case-sensitive filesystem"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => assert!(
            same_session_directory(&lower, &upper),
            "case-insensitive filesystem must resolve both spellings to the same directory"
        ),
        Err(error) => panic!("create case-variant directory failed: {error}"),
    }

    // 不存在路径：任一 canonicalize 失败即 fail closed（两侧字符串相同也不确认）。
    let missing = plain_project.join("missing");
    assert!(!same_session_directory(&missing, &missing));
    assert!(!same_session_directory(&project, &missing));

    // 根路径：盘符/UNC 根与 `\\?\` 写法 canonicalize 后是同一根。
    let drive_root = base
        .ancestors()
        .last()
        .expect("temp root must have a filesystem root")
        .to_path_buf();
    let root_text = drive_root.to_string_lossy();
    let verbatim_root = match root_text.strip_prefix(r"\\") {
        Some(unc) => std::path::PathBuf::from(format!(r"\\?\UNC\{unc}")),
        None => std::path::PathBuf::from(format!(r"\\?\{root_text}")),
    };
    assert!(
        same_session_directory(&drive_root, &verbatim_root),
        r"根路径与 `\\?\` 写法必须判为同一目录"
    );

    // 不可解析的 UNC 路径（本地无对应共享）：两侧都 canonicalize 失败即 fail closed。
    assert!(!same_session_directory(
        Path::new(r"\\?\UNC\server\share\dir"),
        Path::new(r"\\server\share\dir")
    ));
}

#[test]
fn windows_bridge_confirmation_error_codes_are_stable() {
    for (error, code) in [
        (BridgeConfirmError::PeerAbsent, "bridge_peer_absent"),
        (
            BridgeConfirmError::DirectoryCheckTimeout,
            "directory_check_timeout",
        ),
        (
            BridgeConfirmError::SessionDirectoryInvalid,
            "session_directory_invalid",
        ),
        (BridgeConfirmError::PeerChanged, "peer_changed"),
        (BridgeConfirmError::SendFailed, "send_failed"),
        (BridgeConfirmError::ReplyUnavailable, "reply_unavailable"),
        (BridgeConfirmError::ReplyInvalid, "reply_invalid"),
        (BridgeConfirmError::ReplyMismatch, "reply_mismatch"),
        (
            BridgeConfirmError::SessionNotConfirmed,
            "session_not_confirmed",
        ),
        (
            BridgeConfirmError::ConfirmationTimeout,
            "confirmation_timeout",
        ),
    ] {
        assert_eq!(error.code(), code);
    }
}

// 用受控写入替代命名管道背压，精确停在 prepare 或 registered 发送中。
struct RegistrationFake {
    protocol: u8,
    hello: String,
    step: std::sync::atomic::AtomicU8,
    ready_tx: tokio::sync::mpsc::UnboundedSender<String>,
    ready_rx: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<String>>,
    blocked: bool,
    block_on_prepare: bool,
    fail_send: std::sync::atomic::AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    closed: std::sync::atomic::AtomicBool,
    frames: std::sync::Mutex<Vec<String>>,
}

impl RegistrationFake {
    fn new(token: &str, incarnation: &str, project: &Path, blocked: bool) -> Arc<Self> {
        Self::with_options(token, incarnation, project, 2, blocked, false)
    }

    fn new_v1(token: &str, incarnation: &str, project: &Path, blocked: bool) -> Arc<Self> {
        Self::with_options(token, incarnation, project, 1, blocked, false)
    }

    fn new_prepare_fault(
        token: &str,
        incarnation: &str,
        project: &Path,
        blocked: bool,
    ) -> Arc<Self> {
        Self::with_options(token, incarnation, project, 2, blocked, true)
    }

    fn with_options(
        token: &str,
        incarnation: &str,
        project: &Path,
        protocol: u8,
        blocked: bool,
        block_on_prepare: bool,
    ) -> Arc<Self> {
        let (ready_tx, ready_rx) = tokio::sync::mpsc::unbounded_channel();
        let hello = if protocol == 2 {
            json!({"type":"hello", "protocol":2, "token":token, "pid":std::process::id(),
                "incarnation":incarnation, "location":project})
        } else {
            json!({"type":"hello", "token":token, "pid":std::process::id(),
                "incarnation":incarnation, "location":project})
        };
        Arc::new(Self {
            protocol,
            hello: hello.to_string(),
            step: std::sync::atomic::AtomicU8::new(0),
            ready_tx,
            ready_rx: tokio::sync::Mutex::new(ready_rx),
            blocked,
            block_on_prepare,
            fail_send: std::sync::atomic::AtomicBool::new(false),
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
            closed: std::sync::atomic::AtomicBool::new(false),
            frames: std::sync::Mutex::new(Vec::new()),
        })
    }
}

impl crate::services::dsh_control::local_ipc::IpcClientConnection for RegistrationFake {
    fn peer_os(&self) -> PeerOsIdentity {
        PeerOsIdentity {
            pid: std::process::id(),
            uid: None,
        }
    }

    fn recv(
        &self,
    ) -> crate::services::dsh_control::local_ipc::IpcFut<
        '_,
        Result<String, crate::services::dsh_control::error::DshError>,
    > {
        Box::pin(async move {
            let step = self.step.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if step == 0 {
                return Ok(self.hello.clone());
            }
            if self.protocol == 2 {
                return self.ready_rx.lock().await.recv().await.ok_or_else(|| {
                    crate::services::dsh_control::error::DshError::new(
                        codes::IPC_STATE,
                        "ready channel closed",
                    )
                });
            }
            Err(crate::services::dsh_control::error::DshError::new(
                codes::IPC_STATE,
                "unexpected recv on v1 fake",
            ))
        })
    }

    fn send(
        &self,
        frame: &str,
    ) -> crate::services::dsh_control::local_ipc::IpcFut<
        '_,
        Result<(), crate::services::dsh_control::error::DshError>,
    > {
        let frame = frame.to_owned();
        Box::pin(async move {
            let target = if self.block_on_prepare {
                "prepare"
            } else {
                "registered"
            };
            if frame.contains(target) && self.blocked {
                self.entered.notify_one();
                self.release.notified().await;
            }
            if self.fail_send.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(crate::services::dsh_control::error::DshError::new(
                    codes::IPC_STATE,
                    "injected registration reply failure",
                ));
            }
            self.frames.lock().unwrap().push(frame.to_owned());
            if self.protocol == 2 {
                if let Ok(parsed) = serde_json::from_str::<Value>(&frame) {
                    if parsed.get("type").and_then(Value::as_str) == Some("prepare") {
                        if let Some(nonce) = parsed.get("nonce").and_then(Value::as_str) {
                            let _ = self
                                .ready_tx
                                .send(json!({"type": "ready", "nonce": nonce}).to_string());
                        }
                    }
                }
            }
            Ok(())
        })
    }

    fn close(self: Arc<Self>) {
        self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn is_closed(&self) -> bool {
        self.closed.load(std::sync::atomic::Ordering::SeqCst)
    }
}

async fn fake_handshake(
    runtime: Arc<BridgeRuntime>,
    fake: Arc<RegistrationFake>,
    token: String,
) -> Result<(), String> {
    let connection: Arc<dyn crate::services::dsh_control::local_ipc::IpcClientConnection> = fake;
    runtime.accept_hello(&connection, &token).await
}

// 旧连接走真实管道及生产确认路径；候选只在传输层注入回执故障。
// 每个夹具都有独立 runtime、token 和管道，不共享注入状态。
async fn assert_failed_candidate_preserves_old_peer(mode: &str) {
    use crate::services::dsh_control::local_ipc::IpcClientConnection;
    use std::sync::atomic::Ordering;

    let fixture = BridgeFixture::start().await;
    let mut old = fixture.connect_plugin("healthy-old").await;
    fixture.wait_for_incarnation("healthy-old").await;
    let (confirm, request) =
        expect_confirm_request(&fixture, &mut old, "session", &fixture.project).await;
    old.send_json(&confirm_reply(
        &request_id(&request),
        "session",
        &fixture.project,
    ))
    .await;
    let pin = finish_confirmation(confirm)
        .await
        .expect("旧连接必须先完成真实确认");
    assert!(fixture.runtime.confirmation_current(&pin));

    let candidate = RegistrationFake::new_prepare_fault(
        &fixture.token,
        "candidate",
        &fixture.project,
        mode != "failure",
    );
    if mode == "failure" {
        candidate.fail_send.store(true, Ordering::SeqCst);
        let error = fake_handshake(
            fixture.runtime.clone(),
            candidate.clone(),
            fixture.token.clone(),
        )
        .await
        .expect_err("prepare write failure must be reported as failure");
        assert!(error.contains("prepare failed"), "{error}");
    } else {
        let runtime = fixture.runtime.clone();
        let fake = candidate.clone();
        let token = fixture.token.clone();
        let mut task = tokio::spawn(fake_handshake(runtime, fake, token));
        tokio::time::timeout(ACCEPT_TIMEOUT, candidate.entered.notified())
            .await
            .expect("候选必须到达回执发送");
        if mode == "cancel" {
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
        } else {
            assert!(
                tokio::time::timeout(Duration::from_millis(50), &mut task)
                    .await
                    .is_err(),
                "候选必须在发送中超时"
            );
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
        }
    }
    assert!(candidate.is_closed(), "未提交候选必须关闭");
    assert!(
        fixture.runtime.confirmation_current(&pin),
        "候选失败不得撤销旧确认"
    );
    assert_eq!(
        fixture.runtime.status().await.incarnation.as_deref(),
        Some("healthy-old")
    );

    // 仍能进行真实确认，不能只依赖状态快照或连接未关闭标志。
    let (confirm, request) =
        expect_confirm_request(&fixture, &mut old, "session", &fixture.project).await;
    old.send_json(&confirm_reply(
        &request_id(&request),
        "session",
        &fixture.project,
    ))
    .await;
    assert!(
        finish_confirmation(confirm).await.is_ok(),
        "旧连接必须仍可确认"
    );

    let mut reconnected = fixture.connect_plugin("healthy-old").await;
    let acknowledgement = reconnected.read_json().await;
    assert_eq!(acknowledgement["type"], "registered", "旧代际必须允许重连");
    reconnected.registered = true;
    fixture.wait_for_incarnation("healthy-old").await;
    let (confirm, request) =
        expect_confirm_request(&fixture, &mut reconnected, "session", &fixture.project).await;
    reconnected
        .send_json(&confirm_reply(
            &request_id(&request),
            "session",
            &fixture.project,
        ))
        .await;
    assert!(
        finish_confirmation(confirm).await.is_ok(),
        "重连后的旧代际必须可确认"
    );
    fixture.stop().await;
}

#[tokio::test]
async fn registration_reply_failure_preserves_healthy_old_peer() {
    assert_failed_candidate_preserves_old_peer("failure").await;
}

#[tokio::test]
async fn cancelled_registration_preserves_healthy_old_peer() {
    assert_failed_candidate_preserves_old_peer("cancel").await;
}

#[tokio::test]
async fn timed_out_registration_preserves_healthy_old_peer() {
    assert_failed_candidate_preserves_old_peer("timeout").await;
}

#[tokio::test]
async fn r3_listener_lifecycle_windows_unknown_commit_revokes_old_without_registering_candidate() {
    use crate::services::opencode_native::bridge::PeerBridgeStatus;
    use crate::services::opencode_native::bridge_core::RetiredFault;
    let fixture = BridgeFixture::start().await;
    let old = RegistrationFake::new(&fixture.token, "old", &fixture.project, false);
    fake_handshake(fixture.runtime.clone(), old, fixture.token.clone())
        .await
        .unwrap();
    assert_eq!(
        fixture.runtime.peer_status(verified_peer()),
        PeerBridgeStatus::ConfirmedV2
    );
    fixture
        .retired_store
        .inject_next_fault(RetiredFault::FailAfterCommit);
    let new = RegistrationFake::new(&fixture.token, "new", &fixture.project, false);
    assert!(
        fake_handshake(fixture.runtime.clone(), new.clone(), fixture.token.clone())
            .await
            .is_err()
    );
    assert!(!new
        .frames
        .lock()
        .unwrap()
        .iter()
        .any(|frame| frame.contains("registered")));
    assert_eq!(
        fixture.runtime.peer_status(verified_peer()),
        PeerBridgeStatus::Disconnected
    );
    assert_eq!(fixture.runtime.status().await.live_peer_count, 0);
    assert_eq!(fixture.runtime.status().await.peer_pid, None);
    let retired = RegistrationFake::new(&fixture.token, "old", &fixture.project, false);
    assert!(
        fake_handshake(fixture.runtime.clone(), retired, fixture.token.clone())
            .await
            .is_err()
    );
    let retry = RegistrationFake::new(&fixture.token, "new", &fixture.project, false);
    fake_handshake(fixture.runtime.clone(), retry, fixture.token.clone())
        .await
        .unwrap();
    assert_eq!(
        fixture.runtime.peer_status(verified_peer()),
        PeerBridgeStatus::ConfirmedV2
    );
    fixture.stop().await;
}

#[tokio::test]
async fn blocked_registration_cancel_keeps_replacement_and_allows_uncommitted_generation() {
    use crate::services::dsh_control::local_ipc::IpcClientConnection;
    let fixture = BridgeFixture::start().await;
    let old = RegistrationFake::new(&fixture.token, "old", &fixture.project, true);
    let task = tokio::spawn(fake_handshake(
        fixture.runtime.clone(),
        old.clone(),
        fixture.token.clone(),
    ));
    tokio::time::timeout(ACCEPT_TIMEOUT, old.entered.notified())
        .await
        .unwrap();
    let new = RegistrationFake::new(&fixture.token, "new", &fixture.project, false);
    fake_handshake(fixture.runtime.clone(), new.clone(), fixture.token.clone())
        .await
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(old.is_closed());
    assert!(!new.is_closed());
    let retired = RegistrationFake::new(&fixture.token, "old", &fixture.project, false);
    fake_handshake(fixture.runtime.clone(), retired, fixture.token.clone())
        .await
        .expect("未提交的候选不能被退休");
    assert!(new.is_closed());
    fixture.stop().await;
}

#[tokio::test]
async fn blocked_registration_timeout_keeps_replacement_and_allows_uncommitted_generation() {
    use crate::services::dsh_control::local_ipc::IpcClientConnection;
    let fixture = BridgeFixture::start().await;
    let old = RegistrationFake::new(&fixture.token, "old", &fixture.project, true);
    let runtime = fixture.runtime.clone();
    let fake = old.clone();
    let token = fixture.token.clone();
    let (begin_timeout, wait_timeout) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let handshake = fake_handshake(runtime, fake, token);
        tokio::pin!(handshake);
        tokio::select! {
            result = &mut handshake => panic!("handshake finished before timeout: {result:?}"),
            result = wait_timeout => result.unwrap(),
        }
        tokio::time::timeout(Duration::from_millis(50), &mut handshake).await
    });
    tokio::time::timeout(ACCEPT_TIMEOUT, old.entered.notified())
        .await
        .unwrap();
    let new = RegistrationFake::new(&fixture.token, "new", &fixture.project, false);
    fake_handshake(fixture.runtime.clone(), new.clone(), fixture.token.clone())
        .await
        .unwrap();
    begin_timeout.send(()).unwrap();
    assert!(task.await.unwrap().is_err());
    assert!(old.is_closed());
    assert!(!new.is_closed());
    let retired = RegistrationFake::new(&fixture.token, "old", &fixture.project, false);
    fake_handshake(fixture.runtime.clone(), retired, fixture.token.clone())
        .await
        .expect("未提交的候选不能被退休");
    assert!(new.is_closed());
    fixture.stop().await;
}

#[tokio::test]
async fn blocked_registration_revoke_closes_connection_and_cannot_commit() {
    use crate::services::dsh_control::local_ipc::IpcClientConnection;
    let fixture = BridgeFixture::start().await;
    let old = RegistrationFake::new(&fixture.token, "old", &fixture.project, true);
    let task = tokio::spawn(fake_handshake(
        fixture.runtime.clone(),
        old.clone(),
        fixture.token.clone(),
    ));
    tokio::time::timeout(ACCEPT_TIMEOUT, old.entered.notified())
        .await
        .unwrap();
    fixture.stop().await;
    old.release.notify_one();
    assert!(task.await.unwrap().is_err());
    assert!(old.is_closed());
}

#[tokio::test]
async fn confirm_cannot_observe_candidate_before_registered_write() {
    let fixture = BridgeFixture::start().await;
    let fake = RegistrationFake::new(&fixture.token, "ordered", &fixture.project, true);
    let registration = tokio::spawn(fake_handshake(
        fixture.runtime.clone(),
        fake.clone(),
        fixture.token.clone(),
    ));
    tokio::time::timeout(ACCEPT_TIMEOUT, fake.entered.notified())
        .await
        .unwrap();
    assert!(
        fixture
            .runtime
            .confirm_session_for(verified_peer(), "session", &fixture.project)
            .await
            .is_err(),
        "回执未完成时尚无可确认的 peer"
    );
    assert!(!fake
        .frames
        .lock()
        .unwrap()
        .iter()
        .any(|f| f.contains("registered")));
    fake.release.notify_one();
    registration.await.unwrap().unwrap();
    let _ = fixture
        .runtime
        .confirm_session_for(verified_peer(), "session", &fixture.project)
        .await;
    {
        // clippy await_holding_lock：guard 作用域收进块内，停机 await 前出锁。
        let frames = fake.frames.lock().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&frames[0]).unwrap()["type"],
            "prepare"
        );
        assert_eq!(
            serde_json::from_str::<Value>(&frames[1]).unwrap()["type"],
            "registered"
        );
        assert_eq!(
            serde_json::from_str::<Value>(&frames[2]).unwrap()["type"],
            "confirm_session"
        );
    }
    fixture.stop().await;
}

// 双向受控传输直接驱动生产注册路径，不模拟协议状态机。
struct V2RegistrationFake {
    incoming: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<String>>,
    outgoing: tokio::sync::mpsc::UnboundedSender<String>,
    closed: std::sync::atomic::AtomicBool,
}

impl crate::services::dsh_control::local_ipc::IpcClientConnection for V2RegistrationFake {
    fn peer_os(&self) -> PeerOsIdentity {
        PeerOsIdentity {
            pid: std::process::id(),
            uid: None,
        }
    }

    fn recv(
        &self,
    ) -> crate::services::dsh_control::local_ipc::IpcFut<
        '_,
        Result<String, crate::services::dsh_control::error::DshError>,
    > {
        Box::pin(async move {
            self.incoming.lock().await.recv().await.ok_or_else(|| {
                crate::services::dsh_control::error::DshError::new(codes::IPC_STATE, "input closed")
            })
        })
    }

    fn send(
        &self,
        frame: &str,
    ) -> crate::services::dsh_control::local_ipc::IpcFut<
        '_,
        Result<(), crate::services::dsh_control::error::DshError>,
    > {
        let frame = frame.to_owned();
        Box::pin(async move {
            self.outgoing.send(frame).map_err(|_| {
                crate::services::dsh_control::error::DshError::new(
                    codes::IPC_STATE,
                    "output closed",
                )
            })
        })
    }

    fn close(self: Arc<Self>) {
        self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn is_closed(&self) -> bool {
        self.closed.load(std::sync::atomic::Ordering::SeqCst)
    }
}

fn v2_candidate(
    fixture: &BridgeFixture,
) -> (
    Arc<V2RegistrationFake>,
    tokio::sync::mpsc::UnboundedSender<String>,
    tokio::sync::mpsc::UnboundedReceiver<String>,
) {
    let (input, incoming) = tokio::sync::mpsc::unbounded_channel();
    let (outgoing, output) = tokio::sync::mpsc::unbounded_channel();
    input
        .send(
            json!({"type":"hello", "protocol":2, "token":fixture.token,
        "pid":std::process::id(), "incarnation":"candidate", "location":fixture.project})
            .to_string(),
        )
        .unwrap();
    (
        Arc::new(V2RegistrationFake {
            incoming: tokio::sync::Mutex::new(incoming),
            outgoing,
            closed: std::sync::atomic::AtomicBool::new(false),
        }),
        input,
        output,
    )
}

async fn next_v2_frame(output: &mut tokio::sync::mpsc::UnboundedReceiver<String>) -> Value {
    let raw = tokio::time::timeout(ACCEPT_TIMEOUT, output.recv())
        .await
        .expect("注册帧超时")
        .expect("注册连接提前关闭");
    serde_json::from_str(&raw).expect("注册帧必须是 JSON")
}

async fn start_v2(
    fixture: &BridgeFixture,
    fake: Arc<V2RegistrationFake>,
) -> JoinHandle<Result<(), String>> {
    let runtime = fixture.runtime.clone();
    let token = fixture.token.clone();
    tokio::spawn(async move {
        let connection: Arc<dyn crate::services::dsh_control::local_ipc::IpcClientConnection> =
            fake;
        runtime.accept_hello(&connection, &token).await
    })
}

#[tokio::test]
async fn v2_ready_with_prepare_nonce_commits_before_registered() {
    let fixture = BridgeFixture::start().await;
    let (candidate, input, mut output) = v2_candidate(&fixture);
    let task = start_v2(&fixture, candidate).await;
    let prepare = next_v2_frame(&mut output).await;
    assert_eq!(prepare["type"], "prepare");
    let nonce = prepare["nonce"]
        .as_str()
        .filter(|s| !s.is_empty())
        .expect("prepare 必须携带 nonce");
    assert_ne!(
        fixture.runtime.status().await.incarnation.as_deref(),
        Some("candidate")
    );
    input
        .send(json!({"type":"ready", "nonce":nonce}).to_string())
        .unwrap();
    assert_eq!(next_v2_frame(&mut output).await["type"], "registered");
    assert_eq!(
        fixture.runtime.status().await.incarnation.as_deref(),
        Some("candidate"),
        "registered 发出前必须提交"
    );
    task.await.unwrap().unwrap();
    fixture.stop().await;
}

#[tokio::test]
async fn v2_revoke_synchronously_closes_pending_candidate() {
    use crate::services::dsh_control::local_ipc::IpcClientConnection;
    let fixture = BridgeFixture::start().await;
    let (candidate, _input, mut output) = v2_candidate(&fixture);
    let task = start_v2(&fixture, candidate.clone()).await;
    assert_eq!(next_v2_frame(&mut output).await["type"], "prepare");
    fixture.runtime.revoke();
    assert!(candidate.is_closed(), "撤销返回时待定候选必须已关闭");
    task.abort();
    fixture.stop().await;
}

#[tokio::test]
async fn v2_wrong_nonce_preserves_existing_peer() {
    let fixture = BridgeFixture::start().await;
    let old = RegistrationFake::new(&fixture.token, "healthy-old", &fixture.project, false);
    fake_handshake(fixture.runtime.clone(), old.clone(), fixture.token.clone())
        .await
        .unwrap();
    let (candidate, input, mut output) = v2_candidate(&fixture);
    let task = start_v2(&fixture, candidate).await;
    let prepare = next_v2_frame(&mut output).await;
    assert_eq!(prepare["type"], "prepare");
    let nonce = prepare["nonce"].as_str().expect("prepare nonce");
    input
        .send(json!({"type":"ready", "nonce":format!("{nonce}-wrong")}).to_string())
        .unwrap();
    assert!(tokio::time::timeout(ACCEPT_TIMEOUT, task)
        .await
        .expect("错误 nonce 必须结束握手")
        .unwrap()
        .is_err());
    assert_eq!(
        fixture.runtime.status().await.incarnation.as_deref(),
        Some("healthy-old")
    );
    assert!(!old.closed.load(std::sync::atomic::Ordering::SeqCst));
    fixture.stop().await;
}

#[tokio::test]
async fn v2_ready_timeout_preserves_existing_peer() {
    let fixture = BridgeFixture::start().await;
    let old = RegistrationFake::new(&fixture.token, "healthy-old", &fixture.project, false);
    fake_handshake(fixture.runtime.clone(), old.clone(), fixture.token.clone())
        .await
        .unwrap();
    let (candidate, _input, mut output) = v2_candidate(&fixture);
    let runtime = fixture.runtime.clone();
    let token = fixture.token.clone();
    let task = tokio::spawn(async move {
        let connection: Arc<dyn crate::services::dsh_control::local_ipc::IpcClientConnection> =
            candidate;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(200);
        tokio::time::timeout_at(
            deadline,
            runtime.accept_hello_until(&connection, &token, deadline),
        )
        .await
    });
    assert_eq!(next_v2_frame(&mut output).await["type"], "prepare");
    assert!(task.await.unwrap().is_err(), "未收到 ready 必须超时");
    assert_eq!(
        fixture.runtime.status().await.incarnation.as_deref(),
        Some("healthy-old")
    );
    assert!(!old.closed.load(std::sync::atomic::Ordering::SeqCst));
    fixture.stop().await;
}

#[tokio::test]
async fn legacy_hello_still_registers_without_prepare() {
    let fixture = BridgeFixture::start().await;
    let old_plugin = RegistrationFake::new_v1(&fixture.token, "legacy", &fixture.project, false);
    fake_handshake(
        fixture.runtime.clone(),
        old_plugin.clone(),
        fixture.token.clone(),
    )
    .await
    .unwrap();
    let frames = old_plugin.frames.lock().unwrap().clone();
    assert_eq!(frames.len(), 1);
    let ack: Value = serde_json::from_str(&frames[0]).unwrap();
    assert_eq!(ack["type"], "registered");
    assert_eq!(ack["upgradeRequired"], true);
    let status = fixture.runtime.status().await;
    assert_eq!(status.incarnation.as_deref(), Some("legacy"));
    assert!(status.v1_upgrade_required);
    // WP-3 (B5)：v1 旧插件不得授予写确认。
    let err = fixture
        .runtime
        .confirm_session_for(verified_peer(), "ses-v1", &fixture.project)
        .await
        .err()
        .expect("v1 plugin must not confirm writes");
    assert_eq!(err.code(), BridgeConfirmError::SessionNotConfirmed.code());
    fixture.stop().await;
}

/// 独立临时目录保证管道名哈希不与其它测试或真实应用碰撞。
fn test_listener() -> (tempfile::TempDir, Arc<WinPipeListener>) {
    let dir = tempfile::tempdir().expect("create isolated pipe state dir");
    let listener = Arc::new(WinPipeListener::new(
        dir.path().to_path_buf(),
        Some("g2-windows-bridge".to_string()),
    ));
    (dir, listener)
}

#[tokio::test]
async fn dropped_bind_ownership_can_be_released_and_rebound() {
    let (dir, listener) = test_listener();
    let plan = listener.prepare_bind().expect("prepare private pipe");
    let endpoint = plan.endpoint().to_owned();
    let record = super::claim_endpoint(&endpoint, Arc::clone(&listener))
        .await
        .expect("claim private endpoint");
    listener
        .bind_prepared(&plan)
        .await
        .expect("bind private pipe");
    drop(super::BindOwnership::new(Arc::clone(&record)));

    let replacement = Arc::new(WinPipeListener::new(
        dir.path().to_path_buf(),
        Some("g2-windows-bridge".to_string()),
    ));
    let replacement_record = super::claim_endpoint(&endpoint, Arc::clone(&replacement))
        .await
        .expect("retired owner must be released before claiming");
    assert!(!Arc::ptr_eq(&record, &replacement_record));
    assert_eq!(
        replacement
            .bind()
            .await
            .expect("released endpoint must rebind"),
        endpoint
    );
    assert!(super::release_owner(&replacement_record).await);
    assert!(super::lookup_owner(&endpoint).is_none());
}

#[tokio::test]
async fn dropped_bind_ownership_with_unconfirmed_release_cannot_rebind() {
    let (dir, listener) = test_listener();
    let plan = listener.prepare_bind().expect("prepare private pipe");
    let endpoint = plan.endpoint().to_owned();
    let record = super::claim_endpoint(&endpoint, Arc::clone(&listener))
        .await
        .expect("claim private endpoint");
    listener
        .bind_prepared(&plan)
        .await
        .expect("bind private pipe");
    drop(super::BindOwnership::new(Arc::clone(&record)));

    let replacement = Arc::new(WinPipeListener::new(
        dir.path().to_path_buf(),
        Some("g2-windows-bridge".to_string()),
    ));
    super::fail_next_release_for_tests(&endpoint);
    let error = super::claim_endpoint(&endpoint, Arc::clone(&replacement))
        .await
        .err()
        .expect("injected release failure must be reported");
    assert!(error.contains("OPENCODE_BRIDGE_PIPE_RELEASE_UNCONFIRMED"));
    assert!(
        replacement.bind().await.is_err(),
        "unreleased endpoint must not rebind"
    );
    assert!(Arc::ptr_eq(
        &super::lookup_owner(&endpoint).unwrap(),
        &record
    ));
    assert!(super::release_owner(&record).await);
}

#[tokio::test]
async fn cross_hub_claim_rejects_live_endpoint_owner() {
    let (dir, listener) = test_listener();
    let plan = listener.prepare_bind().expect("prepare private pipe");
    let endpoint = plan.endpoint().to_owned();
    let record = super::claim_endpoint(&endpoint, Arc::clone(&listener))
        .await
        .expect("claim private endpoint");
    listener
        .bind_prepared(&plan)
        .await
        .expect("bind private pipe");
    let replacement = Arc::new(WinPipeListener::new(
        dir.path().to_path_buf(),
        Some("g2-windows-bridge".to_string()),
    ));
    let error = super::claim_endpoint(&endpoint, replacement)
        .await
        .err()
        .expect("live owner must prevent another claim");
    assert!(error.contains("OPENCODE_BRIDGE_ENDPOINT_OWNED"));
    assert!(Arc::ptr_eq(
        &super::lookup_owner(&endpoint).unwrap(),
        &record
    ));
    assert!(Arc::ptr_eq(&record.listener, &listener));
    assert!(super::release_owner(&record).await);
}

#[tokio::test]
async fn cross_hub_claim_rejects_stopped_but_live_endpoint_owner() {
    let (dir, listener) = test_listener();
    let plan = listener.prepare_bind().expect("prepare private pipe");
    let endpoint = plan.endpoint().to_owned();
    let record = super::claim_endpoint(&endpoint, Arc::clone(&listener))
        .await
        .expect("claim private endpoint");
    listener
        .bind_prepared(&plan)
        .await
        .expect("bind private pipe");
    listener.stop();
    let replacement = Arc::new(WinPipeListener::new(
        dir.path().to_path_buf(),
        Some("g2-windows-bridge".to_string()),
    ));
    let error = super::claim_endpoint(&endpoint, replacement)
        .await
        .err()
        .expect("stopped listener's live record must prevent another claim");
    assert!(error.contains("OPENCODE_BRIDGE_ENDPOINT_OWNED"));
    assert!(Arc::ptr_eq(
        &super::lookup_owner(&endpoint).unwrap(),
        &record
    ));
    assert!(super::release_owner(&record).await);
}

/// 同进程客户端连接一次管道，返回内核报告的 peer 事实。
///
/// accept 与客户端连接必须并发推进：accept 在等客户端，客户端 open 又在等监听
/// 实例；用 spawn + timeout 防止任一方向挂死。
async fn connect_peer(listener: &Arc<WinPipeListener>, endpoint: &str) -> PeerOsIdentity {
    let accept = {
        let listener = Arc::clone(listener);
        tokio::spawn(async move { listener.accept().await })
    };
    let client = ClientOptions::new()
        .open(endpoint)
        .expect("same-user test client must connect to the private named pipe");
    let connection = tokio::time::timeout(ACCEPT_TIMEOUT, accept)
        .await
        .expect("accept must finish within the timeout")
        .expect("accept task must not panic")
        .expect("accept must yield the connected peer");
    let peer = connection.peer_os();
    drop(connection);
    drop(client);
    peer
}

/// 测试侧插件：同进程客户端，按 NDJSON 收发，不触碰真实插件或凭据。
struct PluginClient {
    stream: BufReader<NamedPipeClient>,
    registered: bool,
}

impl PluginClient {
    fn connect(endpoint: &str) -> Self {
        let client = ClientOptions::new()
            .open(endpoint)
            .expect("test plugin must connect to the private named pipe");
        Self {
            stream: BufReader::new(client),
            registered: false,
        }
    }

    async fn send_json(&mut self, value: &Value) {
        let mut frame = serde_json::to_vec(value).expect("encode plugin frame");
        frame.push(b'\n');
        self.stream
            .get_mut()
            .write_all(&frame)
            .await
            .expect("write plugin frame");
        self.stream
            .get_mut()
            .flush()
            .await
            .expect("flush plugin frame");
    }

    async fn read_json(&mut self) -> Value {
        let mut line = String::new();
        let read = tokio::time::timeout(ACCEPT_TIMEOUT, self.stream.read_line(&mut line))
            .await
            .expect("plugin must receive a frame within the timeout")
            .expect("plugin must read the frame");
        assert!(read > 0, "plugin stream closed before the expected frame");
        serde_json::from_str(line.trim_end()).expect("plugin frame must be JSON")
    }

    /// 等对端关闭：返回 `None` = 连接已断（正常释放），`Some(frame)` = 仍能收到帧。
    async fn read_json_or_closed(&mut self) -> Option<Value> {
        let mut line = String::new();
        match tokio::time::timeout(ACCEPT_TIMEOUT, self.stream.read_line(&mut line)).await {
            Ok(Ok(0)) | Ok(Err(_)) => None,
            Ok(Ok(_)) => {
                Some(serde_json::from_str(line.trim_end()).expect("peer frame must be JSON"))
            }
            // 尚可读但无帧：视为连接未关闭（释放未完成）。
            Err(_) => Some(Value::Null),
        }
    }

    /// 等待对端关闭；被拒的 hello 不得收到任何回帧。
    async fn expect_closed(&mut self) {
        let mut line = String::new();
        match tokio::time::timeout(ACCEPT_TIMEOUT, self.stream.read_line(&mut line)).await {
            Ok(Ok(0)) | Ok(Err(_)) => {}
            Ok(Ok(read)) => {
                panic!("rejected plugin generation must not receive a frame, got {read} bytes")
            }
            Err(_) => panic!("rejected plugin generation connection was not closed in time"),
        }
    }
}

/// 真实 WinPipeListener + 临时 config/token 的桥运行时夹具。
///
/// 直接走生产 `BridgeRuntime::start`：目录 ACL、管道绑定、token 生成与 hello
/// 校验均为真实实现；只有插件客户端是本测试内的同进程替身。
struct BridgeFixture {
    runtime: Arc<BridgeRuntime>,
    retired_store: crate::services::opencode_native::bridge_core::RetiredIncarnationStore,
    paths: BridgePaths,
    state_file: std::path::PathBuf,
    home: std::path::PathBuf,
    project: std::path::PathBuf,
    token: String,
    endpoint: String,
    _temp: tempfile::TempDir,
}

impl BridgeFixture {
    async fn start() -> Self {
        let temp = tempfile::tempdir().expect("create isolated bridge root");
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).expect("create fixture project");
        let project = project
            .canonicalize()
            .expect("canonicalize fixture project");
        let paths = BridgePaths::in_dir(temp.path().join("bridge"));
        let state_file = temp.path().join("no-opencode-service.json");
        let home = temp.path().to_path_buf();
        let retired_store =
            crate::services::opencode_native::bridge_core::RetiredIncarnationStore::in_memory();
        let runtime = Self::launch(&paths, &state_file, &home, retired_store.clone())
            .await
            .expect("start bridge on a private temp pipe");
        let (token, endpoint) = Self::read_bridge_config(&paths);

        Self {
            runtime,
            retired_store,
            paths,
            state_file,
            home,
            project,
            token,
            endpoint,
            _temp: temp,
        }
    }

    /// 启动同一路径/同一管道上的新桥代际；临时 home、token、端点与持久退役存储均复用。
    async fn launch(
        paths: &BridgePaths,
        state_file: &Path,
        home: &Path,
        retired_store: crate::services::opencode_native::bridge_core::RetiredIncarnationStore,
    ) -> Result<Arc<BridgeRuntime>, String> {
        BridgeRuntime::start_for_listener_with_retired_store(
            paths.clone(),
            DiscoveryInput {
                state_file: state_file.to_path_buf(),
                home: home.to_path_buf(),
            },
            Arc::new(|_pid: u32| -> Option<i64> { None }),
            0,
            0,
            retired_store,
        )
        .await
    }

    fn read_bridge_config(paths: &BridgePaths) -> (String, String) {
        let config: Value = serde_json::from_slice(
            &std::fs::read(&paths.config).expect("bridge must create its private config"),
        )
        .expect("bridge config must be JSON");
        let token = config
            .get("token")
            .and_then(Value::as_str)
            .expect("bridge config must carry a token")
            .to_owned();
        let endpoint = config
            .get("socket")
            .and_then(Value::as_str)
            .expect("bridge config must carry its pipe endpoint")
            .to_owned();
        (token, endpoint)
    }

    async fn stop(&self) {
        self.runtime.shutdown().await;
    }

    /// 停止后只在同一临时 home/pipe 上尝试启动一次，并验证 token 和端点复用。
    async fn restart(&mut self) {
        self.runtime.shutdown().await;
        self.runtime = Self::launch(
            &self.paths,
            &self.state_file,
            &self.home,
            self.retired_store.clone(),
        )
        .await
        .expect("first start after shutdown must bind the same private pipe");
        let (token, endpoint) = Self::read_bridge_config(&self.paths);
        assert_eq!(
            token, self.token,
            "restart must reuse the persisted private bridge token"
        );
        assert_eq!(
            endpoint, self.endpoint,
            "restart must keep the deterministic private pipe endpoint"
        );
    }

    async fn connect_plugin(&self, incarnation: &str) -> PluginClient {
        let mut plugin = PluginClient::connect(&self.endpoint);
        plugin
            .send_json(&json!({
                "type": "hello",
                "protocol": 2,
                "token": &self.token,
                "pid": std::process::id(),
                "incarnation": incarnation,
                "location": &self.project,
            }))
            .await;
        if let Some(frame) = plugin.read_json_or_closed().await {
            if frame.get("type").and_then(Value::as_str) == Some("prepare") {
                if let Some(nonce) = frame.get("nonce").and_then(Value::as_str) {
                    plugin
                        .send_json(&json!({ "type": "ready", "nonce": nonce }))
                        .await;
                }
            } else {
                panic!("unexpected frame during v2 connect_plugin: {frame}");
            }
        }
        plugin
    }

    fn temp_path(&self) -> &Path {
        self._temp.path()
    }

    async fn wait_for_incarnation(&self, expected: &str) {
        let deadline = tokio::time::Instant::now() + ACCEPT_TIMEOUT;
        loop {
            let status = self.runtime.status().await;
            if status.incarnation.as_deref() == Some(expected) {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "bridge did not adopt hello incarnation {expected}: {status:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// 当前进程作为已验证服务 peer 的测试事实；地址不参与确认，只要求 PID 与代际。
fn verified_peer() -> VerifiedPeer {
    let pid = std::process::id();
    VerifiedPeer {
        address: SocketAddr::from(([127, 0, 0, 1], 1)),
        pid,
        creation: process_creation(pid).expect("current process must expose a creation stamp"),
    }
}

/// 发起一次确认并读走服务端请求，返回待完成的确认任务与请求帧。
async fn expect_confirm_request(
    fixture: &BridgeFixture,
    plugin: &mut PluginClient,
    session_id: &str,
    directory: &Path,
) -> (
    JoinHandle<Result<WindowsBridgeConfirmation, BridgeConfirmError>>,
    Value,
) {
    let peer = verified_peer();
    let runtime = Arc::clone(&fixture.runtime);
    let requested = directory.to_path_buf();
    let session = session_id.to_owned();
    let confirm = tokio::spawn(async move {
        runtime
            .confirm_session_for(peer, &session, &requested)
            .await
    });

    if !plugin.registered {
        let acknowledgement = plugin.read_json().await;
        assert_eq!(
            acknowledgement.get("type").and_then(Value::as_str),
            Some("registered"),
            "registered must precede confirm_session on the same connection"
        );
        plugin.registered = true;
    }
    let request = plugin.read_json().await;
    assert_eq!(
        request.get("type").and_then(Value::as_str),
        Some("confirm_session"),
        "bridge must ask the plugin to confirm the session"
    );
    assert_eq!(
        request.get("sessionID").and_then(Value::as_str),
        Some(session_id),
        "bridge must ask about the requested session"
    );
    assert_eq!(
        request
            .get("directory")
            .and_then(Value::as_str)
            .map(Path::new),
        Some(directory),
        "bridge must send the canonicalized session directory"
    );
    (confirm, request)
}

async fn finish_confirmation(
    confirm: JoinHandle<Result<WindowsBridgeConfirmation, BridgeConfirmError>>,
) -> Result<WindowsBridgeConfirmation, BridgeConfirmError> {
    tokio::time::timeout(ACCEPT_TIMEOUT, confirm)
        .await
        .expect("confirmation must finish within the timeout")
        .expect("confirmation task must not panic")
}

fn request_id(request: &Value) -> String {
    let id = request
        .get("requestId")
        .and_then(Value::as_str)
        .expect("confirm request must carry a request id");
    assert!(!id.is_empty(), "confirm request id must not be empty");
    id.to_owned()
}

fn confirm_reply(request_id: &str, session_id: &str, directory: &Path) -> Value {
    json!({
        "type": "confirm_session_result",
        "requestId": request_id,
        "ok": true,
        "session": { "id": session_id, "directory": directory },
    })
}

#[tokio::test]
async fn windows_bridge_confirmation_rejects_absent_peer() {
    let fixture = BridgeFixture::start().await;
    let error = fixture
        .runtime
        .confirm_session_for(verified_peer(), "ses-1", &fixture.project)
        .await
        .err()
        .expect("an unconnected plugin must not confirm");
    assert_eq!(error.code(), BridgeConfirmError::PeerAbsent.code());
}

#[tokio::test]
async fn windows_bridge_confirmation_rejects_wrong_peer_creation() {
    let fixture = BridgeFixture::start().await;
    let _plugin = fixture.connect_plugin("inc-creation").await;
    fixture.wait_for_incarnation("inc-creation").await;
    let mut peer = verified_peer();
    peer.creation = peer.creation.wrapping_add(1);
    let error = fixture
        .runtime
        .confirm_session_for(peer, "ses-1", &fixture.project)
        .await
        .err()
        .expect("a different process generation must not confirm");
    assert_eq!(error.code(), BridgeConfirmError::PeerAbsent.code());
}

/// 正向：真实管道 hello 后，session + 目录 + 回执 requestId 全部匹配才返回 pin。
#[tokio::test]
async fn windows_bridge_confirmation_accepts_matching_session_and_directory() {
    let fixture = BridgeFixture::start().await;
    let mut plugin = fixture.connect_plugin("inc-1").await;
    fixture.wait_for_incarnation("inc-1").await;

    let (confirm, request) =
        expect_confirm_request(&fixture, &mut plugin, "ses-1", &fixture.project).await;
    plugin
        .send_json(&confirm_reply(
            &request_id(&request),
            "ses-1",
            &fixture.project,
        ))
        .await;

    let pin = finish_confirmation(confirm)
        .await
        .expect("matching session and directory must confirm");
    assert!(
        fixture.runtime.confirmation_current(&pin),
        "a freshly confirmed pin must point at the live peer"
    );
    assert!(
        fixture
            .runtime
            .confirmation_matches(&pin, "ses-1", &fixture.project),
        "the pin must match the confirmed session and canonical directory"
    );
    assert!(
        !fixture
            .runtime
            .confirmation_matches(&pin, "ses-other", &fixture.project),
        "confirmation_matches must not accept a different session id"
    );
}

async fn assert_shutdown_releases_live_peer(accept_worker_already_stopped: bool) {
    let fixture = BridgeFixture::start().await;
    let mut plugin = fixture.connect_plugin("shutdown-live").await;
    fixture.wait_for_incarnation("shutdown-live").await;
    let (confirm, request) =
        expect_confirm_request(&fixture, &mut plugin, "ses-live", &fixture.project).await;
    plugin
        .send_json(&confirm_reply(
            &request_id(&request),
            "ses-live",
            &fixture.project,
        ))
        .await;
    let pin = finish_confirmation(confirm)
        .await
        .expect("confirm live peer");
    assert!(fixture.runtime.confirmation_current(&pin));

    if accept_worker_already_stopped {
        // 模拟 accept worker 已退出、但已登记的连接仍在线。单线程运行时不能靠
        // 等待 accept worker 顺带调度 peer 任务来释放句柄。
        let task = fixture.runtime.worker.lock().await.take().unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(fixture.runtime.confirmation_current(&pin));
    }

    tokio::time::timeout(ACCEPT_TIMEOUT, fixture.runtime.shutdown())
        .await
        .expect("shutdown must finish with the old client still open");
    assert!(!fixture.runtime.confirmation_current(&pin));
    assert_eq!(fixture.runtime.listener.endpoint(), None);

    // 不在重绑前等待旧客户端 EOF，避免该等待替 shutdown 完成释放。
    let rebound = BridgeFixture::launch(
        &fixture.paths,
        &fixture.state_file,
        &fixture.home,
        fixture.retired_store.clone(),
    )
    .await
    .expect("first start after shutdown must bind the same private pipe");
    let mut line = String::new();
    assert_eq!(
        tokio::time::timeout(ACCEPT_TIMEOUT, plugin.stream.read_line(&mut line))
            .await
            .expect("old peer must receive EOF after shutdown")
            .expect("read old peer EOF"),
        0
    );
    rebound.shutdown().await;
}

#[tokio::test]
async fn windows_bridge_shutdown_releases_live_peer_and_rebinds_once() {
    assert_shutdown_releases_live_peer(false).await;
}

#[tokio::test]
async fn windows_bridge_shutdown_waits_for_peer_after_accept_worker_exit() {
    assert_shutdown_releases_live_peer(true).await;
}

/// 同 PID 的插件换代：新连接 hello 替换旧 peer 后旧 pin 失效，新代仍可确认；
/// 已退休 incarnation 重连不得抢回当前 peer。
#[tokio::test]
async fn windows_bridge_confirmation_pin_dies_after_same_pid_rehello() {
    let fixture = BridgeFixture::start().await;
    let mut first = fixture.connect_plugin("inc-1").await;
    fixture.wait_for_incarnation("inc-1").await;

    let (confirm, request) =
        expect_confirm_request(&fixture, &mut first, "ses-1", &fixture.project).await;
    first
        .send_json(&confirm_reply(
            &request_id(&request),
            "ses-1",
            &fixture.project,
        ))
        .await;
    let first_pin = finish_confirmation(confirm)
        .await
        .expect("first generation must confirm");
    assert!(fixture.runtime.confirmation_current(&first_pin));

    let mut second = fixture.connect_plugin("inc-2").await;
    fixture.wait_for_incarnation("inc-2").await;
    assert!(
        !fixture.runtime.confirmation_current(&first_pin),
        "a replacement hello from the same PID must invalidate the old pin"
    );

    let (confirm, request) =
        expect_confirm_request(&fixture, &mut second, "ses-1", &fixture.project).await;
    second
        .send_json(&confirm_reply(
            &request_id(&request),
            "ses-1",
            &fixture.project,
        ))
        .await;
    let second_pin = finish_confirmation(confirm)
        .await
        .expect("replacement generation must confirm");
    assert!(fixture.runtime.confirmation_current(&second_pin));
    assert!(!fixture.runtime.confirmation_current(&first_pin));

    // 已退休的 inc-1 再连一次：桥必须拒绝并关链，当前 inc-2 pin 不受影响。
    let mut retired = fixture.connect_plugin("inc-1").await;
    retired.expect_closed().await;
    assert!(
        fixture.runtime.confirmation_current(&second_pin),
        "a retired incarnation reconnect must not invalidate the current pin"
    );
    assert!(
        fixture
            .runtime
            .confirmation_matches(&second_pin, "ses-1", &fixture.project),
        "a retired incarnation reconnect must not steal the current pin"
    );
}

/// WP-3 (B6)：跨重启防复活反例——旧代退役后重启 BridgeRuntime，旧代抢先发起完整 v2 握手必须被拒，新代仍可正常注册。
#[tokio::test]
async fn windows_bridge_retired_incarnation_cannot_resurrect_across_restart() {
    let mut fixture = BridgeFixture::start().await;
    let _first = fixture.connect_plugin("inc-win-old").await;
    fixture.wait_for_incarnation("inc-win-old").await;
    let _second = fixture.connect_plugin("inc-win-new").await;
    fixture.wait_for_incarnation("inc-win-new").await;

    fixture.restart().await;

    let mut resurrected = fixture.connect_plugin("inc-win-old").await;
    resurrected.expect_closed().await;
    assert_eq!(fixture.runtime.status().await.live_peer_count, 0);

    let _fresh = fixture.connect_plugin("inc-win-new").await;
    fixture.wait_for_incarnation("inc-win-new").await;
    fixture.stop().await;
}

/// 负向：回执 requestId 不匹配时不得确认。
#[tokio::test]
async fn windows_bridge_confirmation_rejects_reply_with_wrong_request_id() {
    let fixture = BridgeFixture::start().await;
    let mut plugin = fixture.connect_plugin("inc-1").await;
    fixture.wait_for_incarnation("inc-1").await;

    let (confirm, _request) =
        expect_confirm_request(&fixture, &mut plugin, "ses-1", &fixture.project).await;
    plugin
        .send_json(&confirm_reply(
            "wrong-request-id",
            "ses-1",
            &fixture.project,
        ))
        .await;

    let error = match finish_confirmation(confirm).await {
        Ok(_) => panic!("a reply with a different request id must not confirm"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("did not match request"),
        "wrong request id must be diagnosed, got: {error}"
    );
    assert_eq!(error.code(), BridgeConfirmError::ReplyMismatch.code());
}

/// 负向：回执 session 目录与请求目录不一致时不得确认。
#[tokio::test]
async fn windows_bridge_confirmation_rejects_reply_with_wrong_directory() {
    let fixture = BridgeFixture::start().await;
    let mut plugin = fixture.connect_plugin("inc-1").await;
    fixture.wait_for_incarnation("inc-1").await;
    let other = fixture.temp_path().join("other-project");
    std::fs::create_dir_all(&other).expect("create alternate project");
    let other = other
        .canonicalize()
        .expect("canonicalize alternate project");

    let (confirm, request) =
        expect_confirm_request(&fixture, &mut plugin, "ses-1", &fixture.project).await;
    plugin
        .send_json(&confirm_reply(&request_id(&request), "ses-1", &other))
        .await;

    let error = match finish_confirmation(confirm).await {
        Ok(_) => panic!("a reply for another directory must not confirm"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("session not confirmed"),
        "directory mismatch must be diagnosed, got: {error}"
    );
    assert_eq!(error.code(), BridgeConfirmError::SessionNotConfirmed.code());
}

/// 正向：端点在本地管道命名空间，OS 报告的 peer PID 必须是当前测试进程。
///
/// `WinPipeListener` 当前只投影 PID（`uid = None`）；同用户限界由创建期 DACL
/// 承担，SID/登录会话核验属于后续 `bridge_windows` 的职责。
#[tokio::test]
async fn windows_bridge_pipe_reports_kernel_peer_pid_for_same_user_client() {
    let (_dir, listener) = test_listener();
    let endpoint = listener.bind().await.expect("bind private named pipe");
    assert!(
        endpoint.starts_with(r"\\.\pipe\tuvis-dsh-"),
        "endpoint must stay in the local pipe namespace: {endpoint}"
    );
    assert_eq!(
        listener.bind().await.expect("second bind is idempotent"),
        endpoint,
        "one listener must keep a single endpoint"
    );

    let peer = connect_peer(&listener, &endpoint).await;
    assert_eq!(
        peer.pid,
        std::process::id(),
        "peer PID must be the kernel-reported client PID"
    );
    assert_eq!(
        peer.uid, None,
        "WinPipeListener currently projects PID only; SID/session must be added by the bridge"
    );
}

/// 正向 + 负向：generation 判据是「PID 仍存活且 creation stamp 精确相等」。
///
/// 仅凭 PID 存在或时间相近都不够：同一 PID 的旧代际 stamp 必须匹配失败。
#[tokio::test]
async fn windows_bridge_pipe_generation_match_is_exact_and_rejects_stale_stamp() {
    let pid = std::process::id();
    let creation = process_creation(pid).expect("current process must expose a creation stamp");

    let (_dir, listener) = test_listener();
    let endpoint = listener.bind().await.expect("bind private named pipe");
    let peer = connect_peer(&listener, &endpoint).await;

    assert_eq!(peer.pid, pid);
    assert_eq!(
        process_creation(peer.pid),
        Some(creation),
        "the accepted PID must map to the same exact creation stamp"
    );
    super::verify_pipe_peer(peer.pid, creation).expect("same process and logon");
    assert!(super::verify_pipe_peer(peer.pid, creation ^ 1).is_err());
}

/// stop 后不再接受新连接，端点也不再对外可见。
#[tokio::test]
async fn windows_bridge_pipe_stop_refuses_new_accepts() {
    let (_dir, listener) = test_listener();
    listener.bind().await.expect("bind private named pipe");

    listener.stop();
    assert_eq!(
        listener.endpoint(),
        None,
        "stopped listener must hide its endpoint"
    );

    let error = match listener.accept().await {
        Ok(_) => panic!("a stopped listener must not accept a new peer"),
        Err(error) => error,
    };
    assert_eq!(error.code, codes::IPC_STATE);
}

/// stop 释放监听实例后，同一端点可以重新 bind 并接受下一代连接。
#[tokio::test]
async fn windows_bridge_pipe_rebinds_same_endpoint_after_stop() {
    let (_dir, listener) = test_listener();
    let endpoint = listener.bind().await.expect("bind private named pipe");
    listener.stop();
    assert_eq!(listener.endpoint(), None);

    let rebound = listener
        .bind()
        .await
        .expect("stop must release the pipe name for the next generation");
    assert_eq!(
        rebound, endpoint,
        "restart must preserve the deterministic endpoint"
    );

    let peer = connect_peer(&listener, &rebound).await;
    assert_eq!(peer.pid, std::process::id());
}

/// 停止立即撤销旧确认；同一临时 home/pipe 重启出的新运行时不得继承上一代 pin。
#[tokio::test]
async fn windows_bridge_restart_invalidates_confirmation_from_previous_runtime() {
    let mut fixture = BridgeFixture::start().await;
    let mut plugin = fixture.connect_plugin("inc-before-restart").await;
    fixture.wait_for_incarnation("inc-before-restart").await;

    let (confirm, request) =
        expect_confirm_request(&fixture, &mut plugin, "ses-restart", &fixture.project).await;
    plugin
        .send_json(&confirm_reply(
            &request_id(&request),
            "ses-restart",
            &fixture.project,
        ))
        .await;
    let pin = finish_confirmation(confirm)
        .await
        .expect("pre-restart confirmation must succeed");
    assert!(fixture.runtime.confirmation_current(&pin));

    fixture.stop().await;
    assert!(
        !fixture.runtime.confirmation_current(&pin),
        "stopping the bridge must invalidate an existing confirmation"
    );
    assert!(
        !fixture
            .runtime
            .confirmation_matches(&pin, "ses-restart", &fixture.project),
        "a stopped bridge must not match the old confirmation"
    );

    fixture.restart().await;
    assert!(
        !fixture.runtime.confirmation_current(&pin),
        "a confirmation from the previous runtime must not survive restart"
    );
    assert!(
        !fixture
            .runtime
            .confirmation_matches(&pin, "ses-restart", &fixture.project),
        "a restarted bridge must not match the previous runtime confirmation"
    );

    // 重启后的新代际仍可独立确认，但旧 pin 不得因此复活。
    let mut fresh_plugin = fixture.connect_plugin("inc-after-restart").await;
    fixture.wait_for_incarnation("inc-after-restart").await;
    let (confirm, request) =
        expect_confirm_request(&fixture, &mut fresh_plugin, "ses-restart", &fixture.project).await;
    fresh_plugin
        .send_json(&confirm_reply(
            &request_id(&request),
            "ses-restart",
            &fixture.project,
        ))
        .await;
    let fresh = finish_confirmation(confirm)
        .await
        .expect("restarted bridge must confirm a fresh plugin generation");
    assert!(fixture.runtime.confirmation_current(&fresh));
    assert!(
        !fixture.runtime.confirmation_current(&pin),
        "a fresh confirmation must not revive the previous runtime pin"
    );
}

/// 桥的安装、确认、停止与重启都是运行时事实，不得打开编译期平台门。
#[tokio::test]
async fn windows_bridge_lifecycle_does_not_enable_native_platform_support() {
    use crate::remote::opencode_native::native_platform_supported;

    assert!(
        !native_platform_supported(),
        "this Windows bridge batch must keep native_platform_supported closed"
    );

    let mut fixture = BridgeFixture::start().await;
    let mut plugin = fixture.connect_plugin("inc-platform-gate").await;
    fixture.wait_for_incarnation("inc-platform-gate").await;
    let (confirm, request) =
        expect_confirm_request(&fixture, &mut plugin, "ses-platform", &fixture.project).await;
    plugin
        .send_json(&confirm_reply(
            &request_id(&request),
            "ses-platform",
            &fixture.project,
        ))
        .await;
    let _pin = finish_confirmation(confirm)
        .await
        .expect("bridge confirmation is independent of the native platform gate");
    assert!(
        !native_platform_supported(),
        "a successful Windows bridge confirmation must not enable native_platform_supported"
    );

    fixture.stop().await;
    assert!(
        !native_platform_supported(),
        "stopping the Windows bridge must not enable native_platform_supported"
    );
    fixture.restart().await;
    assert!(
        !native_platform_supported(),
        "restarting the Windows bridge must not enable native_platform_supported"
    );
}

// ---- 桥的期望态与启停代际（远控生命周期唯一所有者）----

fn lifecycle_fact() -> Arc<dyn Fn(u32) -> Option<i64> + Send + Sync> {
    Arc::new(|_pid: u32| -> Option<i64> { None })
}

/// 测试期间把服务器意图代置为「已开启」，Drop 时复原旧值（同进程用例串行）。
struct EnabledServerIntent(u64);

impl EnabledServerIntent {
    fn new() -> Self {
        Self(crate::remote::initialize_enabled_server_intent_for_tests())
    }
}

impl Drop for EnabledServerIntent {
    fn drop(&mut self) {
        crate::remote::restore_server_intent_for_tests(self.0);
    }
}

/// 失败路径兜底：panic 展开时撤销并 abort 本轮全局句柄，避免把活句柄留给
/// 后续用例；正常路径已自行 take/停服，Drop 看到空槽为 no-op。
struct GlobalServerSlotCleanup;

impl Drop for GlobalServerSlotCleanup {
    fn drop(&mut self) {
        let handle = crate::remote::SERVER_HANDLE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(handle) = handle {
            handle.abort();
        }
    }
}

fn lifecycle_hub(temp: &tempfile::TempDir) -> (NativeHub, BridgePaths, DiscoveryInput) {
    let paths = BridgePaths::in_dir(temp.path().join("bridge"));
    let input = DiscoveryInput {
        state_file: temp.path().join("no-opencode-service.json"),
        home: temp.path().to_path_buf(),
    };
    let hub = NativeHub::with_sources(
        DeviceStore::memory(),
        input.clone(),
        lifecycle_fact(),
        None,
        None,
    );
    (hub, paths, input)
}

/// Hub 级桥用例的隔离监听：生产桥只能发布给已激活监听令牌的任务，这里在
/// 回环上真实 bind 一个临时端口并把 listener 交给 Hub 测试槽持有（不启动 serve）。
async fn bind_isolated_listener(hub: &NativeHub) {
    let token = hub.reserve_listener_token_for_tests();
    assert!(token != 0, "测试 Hub 必须能从生产入口取得监听令牌");
    hub.bind_http_listener_for_tests("127.0.0.1", 0, token)
        .await
        .expect("隔离回环 listener 必须绑定成功");
    assert_eq!(
        hub.listener_token_for_tests(),
        token,
        "绑定成功后该令牌必须已发布为当前在线监听"
    );
}

/// 锁外同步点辅助；等待条件而非任意睡眠。
async fn yield_now() {
    tokio::task::yield_now().await;
}

async fn late_started(hold: &crate::services::opencode_native::BridgeStartHold) {
    tokio::time::timeout(Duration::from_secs(5), hold.started.notified())
        .await
        .expect("启动必须到达锁外同步点");
}

/// 远控关闭（期望态 false）时，安装/重载路径即使要求启动也只能更新配置：
/// 不建管道、不写桥配置。期望态恢复后才允许真正监听。
#[tokio::test]
async fn windows_bridge_does_not_start_while_remote_desired_off() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, paths, input) = lifecycle_hub(&temp);
    bind_isolated_listener(&hub).await;

    hub.set_bridge_desired(false);
    hub.start_bridge_with(paths.clone(), input.clone(), lifecycle_fact())
        .await
        .expect("关闭期望态下启动请求必须受控返回");
    assert!(
        hub.bridge_status().await.is_none(),
        "远控关闭时不得启动管道"
    );
    assert!(
        !paths.config.exists(),
        "远控关闭时不得写出桥配置: {:?}",
        paths.config
    );

    // 重新开启远程（期望态 true）后同一路径可正常监听。
    hub.set_bridge_desired(true);
    hub.start_bridge_with(paths.clone(), input, lifecycle_fact())
        .await
        .expect("期望态开启后必须能监听");
    assert!(hub.bridge_status().await.is_some(), "远控开启后桥必须可用");
    hub.stop_bridge().await;
}

/// 卸载/停止后迟到的启动请求不得复活管道；重新安装（期望态 true）才可恢复。
#[tokio::test]
async fn windows_bridge_late_start_after_uninstall_does_not_revive() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, paths, input) = lifecycle_hub(&temp);
    bind_isolated_listener(&hub).await;

    hub.set_bridge_desired(true);
    hub.start_bridge_with(paths.clone(), input.clone(), lifecycle_fact())
        .await
        .expect("首次启动");
    assert!(hub.bridge_status().await.is_some());

    hub.set_bridge_desired(false);
    hub.stop_bridge().await;
    assert!(hub.bridge_status().await.is_none(), "卸载后必须无桥");

    // 迟到任务：卸载后才到达的启动调用。
    hub.start_bridge_with(paths.clone(), input.clone(), lifecycle_fact())
        .await
        .expect("迟到启动必须受控返回而不是报错");
    assert!(
        hub.bridge_status().await.is_none(),
        "卸载后的迟到启动不得复活管道"
    );

    // 显式重新安装 = 再次置期望态 true，允许恢复。
    hub.set_bridge_desired(true);
    hub.start_bridge_with(paths, input, lifecycle_fact())
        .await
        .expect("重新安装后必须能启动");
    assert!(hub.bridge_status().await.is_some(), "重新安装必须可恢复");
    hub.stop_bridge().await;
}

/// 真实端口冲突不能发布监听或启动桥；占用者始终持有隔离回环端口。
#[tokio::test]
async fn windows_http_bind_conflict_does_not_publish_or_start_bridge() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, paths, input) = lifecycle_hub(&temp);
    let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = occupied.local_addr().unwrap().port();
    let token = hub.reserve_listener_token_for_tests();
    let result = hub
        .bind_http_listener_for_tests("127.0.0.1", port, token)
        .await;
    assert!(result.is_err(), "真实 bind 冲突必须失败");
    assert_eq!(hub.http_bound_token(), 0, "失败不能发布监听令牌");
    hub.set_bridge_desired(true);
    let _ = hub
        .start_bridge_with(paths.clone(), input, lifecycle_fact())
        .await;
    assert!(hub.bridge_runtime().is_none(), "无监听时不得发布桥");
    assert!(!paths.config.exists(), "无监听时不得创建桥配置");
    drop(occupied);
}

/// 操作系统已 bind 但尚未发布 ready 时不能把桥暴露为在线。
#[tokio::test]
async fn windows_http_bound_but_unpublished_does_not_start_bridge() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, paths, input) = lifecycle_hub(&temp);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let token = hub.reserve_listener_token_for_tests();
    assert_ne!(token, 0);
    assert_eq!(hub.http_bound_token(), 0);
    hub.set_bridge_desired(true);
    let _ = hub
        .start_bridge_with(paths.clone(), input, lifecycle_fact())
        .await;
    assert!(hub.bridge_runtime().is_none(), "未发布 ready 不得启动桥");
    assert!(!paths.config.exists(), "未发布 ready 不得创建桥配置");
    assert_eq!(hub.http_bound_token(), 0);
    drop(listener);
}

/// 启动失败（路径被文件占据）必须返回错误且不留下任何桥状态。
#[tokio::test]
async fn windows_bridge_start_failure_leaves_no_bridge() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, _paths, input) = lifecycle_hub(&temp);
    bind_isolated_listener(&hub).await;
    let blocked_root = temp.path().join("blocked");
    std::fs::create_dir_all(&blocked_root).expect("create blocked root");
    std::fs::write(blocked_root.join("bridge"), b"not a directory").expect("block bridge dir");

    hub.set_bridge_desired(true);
    let failure = hub
        .start_bridge_with(
            BridgePaths::in_dir(blocked_root.join("bridge")),
            input,
            lifecycle_fact(),
        )
        .await;
    assert!(failure.is_err(), "被文件占据的桥路径必须启动失败");
    assert!(
        hub.bridge_status().await.is_none(),
        "启动失败不得留下桥状态"
    );
}

/// bind 后配置解析失败时，释放未确认的端点仍须可重试回收，不能公开为在线桥。
///
/// 同时锁定生产停服语义：未确认释放必须拦住后续 bind，重试必须仍是同一个
/// 未发布 endpoint owner，而不是换一条新记录绕过。
#[tokio::test]
async fn windows_bridge_config_failure_retains_endpoint_until_checked_release() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, paths, input) = lifecycle_hub(&temp);
    bind_isolated_listener(&hub).await;
    hub.set_bridge_desired(true);

    // 先生成真实私有配置并取得确定的管道名，关闭后复用相同目录和端点。
    hub.start_bridge_with(paths.clone(), input.clone(), lifecycle_fact())
        .await
        .expect("准备私有配置");
    let endpoint = hub.bridge_runtime().expect("准备桥").endpoint_for_tests();
    let valid_config = std::fs::read(&paths.config).expect("读取临时配置");
    hub.stop_bridge().await;
    hub.set_bridge_desired(true);
    std::fs::write(&paths.config, b"{").expect("write invalid temporary config");

    super::fail_next_release_for_tests(&endpoint);
    let error = hub
        .start_bridge_with(paths.clone(), input.clone(), lifecycle_fact())
        .await
        .expect_err("config failure with unconfirmed release must fail");
    assert!(
        error.contains("OPENCODE_BRIDGE_PIPE_RELEASE_UNCONFIRMED"),
        "must report unconfirmed release: {error}"
    );
    // 持有实际记录，防止释放后分配器复用地址造成 owner 身份的 ABA。
    let retained_record =
        super::lookup_owner(&endpoint).expect("unpublished endpoint must retain its record");
    let retained_owner =
        super::pending_endpoint_for_tests(&endpoint).expect("未发布端点必须保留 owner");
    assert_eq!(
        retained_owner.owner,
        std::sync::Arc::as_ptr(&retained_record) as usize
    );
    assert!(
        retained_owner.retired,
        "配置失败的未发布端点必须标记退役等待受检释放"
    );
    assert!(
        hub.bridge_runtime().is_none(),
        "待回收端点不得作为在线桥公开"
    );
    assert!(
        hub.bridge_status().await.is_none(),
        "待回收端点不得公开状态"
    );

    // 生产停服先受检回收未发布的 owner；释放未确认时不得报告完成或丢归属。
    let listener_token = hub.listener_token_for_tests();
    assert_ne!(
        listener_token, 0,
        "precondition: current listener token must be live"
    );
    super::fail_next_release_for_tests(&endpoint);
    let stop_error = hub
        .stop_http_listener_bridge_checked(listener_token, true)
        .await
        .expect_err("production drain with unconfirmed release must not report completion");
    assert!(
        stop_error.contains("OPENCODE_BRIDGE_PIPE_RELEASE_UNCONFIRMED"),
        "production drain must report unconfirmed release: {stop_error}"
    );
    let after_stop = super::pending_endpoint_for_tests(&endpoint)
        .expect("failed drain must retain the original owner");
    assert_eq!(
        after_stop.owner, retained_owner.owner,
        "生产停服重试必须仍是同一个 owner"
    );
    assert!(after_stop.retired);

    // 新监听重新发布后，未确认 owner 必须先释放；再次失败必须拦住 bind，
    // 且不得新建、替换或丢弃原 owner。
    bind_isolated_listener(&hub).await;
    hub.set_bridge_desired(true);
    std::fs::write(&paths.config, valid_config).expect("restore temporary config");
    super::fail_next_release_for_tests(&endpoint);
    let rebind_error = hub
        .start_bridge_with(paths.clone(), input.clone(), lifecycle_fact())
        .await
        .expect_err("rebind must be blocked until owner is released");
    assert_eq!(
        rebind_error, "OPENCODE_BRIDGE_PIPE_RELEASE_UNCONFIRMED",
        "rebind must be blocked by an unconfirmed release"
    );
    let blocked =
        super::pending_endpoint_for_tests(&endpoint).expect("被拦住的 bind 不得丢弃 owner");
    assert_eq!(
        blocked.owner, retained_owner.owner,
        "被拦住的 bind 必须面对同一个 owner"
    );
    assert!(hub.bridge_runtime().is_none(), "释放未确认时不得发布新桥");

    // 生产停服重试确认释放同一个 owner；之后首次重绑才允许建立新桥。
    hub.stop_http_listener_bridge_checked(listener_token, true)
        .await
        .expect("重试停服必须确认释放同一 owner");
    assert!(
        super::pending_endpoint_for_tests(&endpoint).is_none(),
        "受检释放后不得残留原 owner"
    );

    hub.start_bridge_with(paths, input, lifecycle_fact())
        .await
        .expect("确认释放后首次重绑必须成功");
    assert!(hub.bridge_status().await.is_some(), "重绑后必须发布新桥");
    let replacement_owner =
        super::pending_endpoint_for_tests(&endpoint).expect("新桥必须登记自己的 owner");
    assert_ne!(
        replacement_owner.owner, retained_owner.owner,
        "重绑成功必须创建属于新桥的 owner，而不是复活旧记录"
    );
    assert!(!replacement_owner.retired, "已发布桥的 owner 不得标记退役");
    hub.stop_bridge().await;
}

/// Hub 层覆盖，非生产装配：直接调用 Hub 启停 API 验证旧启动不拆新桥。
///
/// 生产协调语义：旧启动晚于新启动时不得替换或拆掉新桥。
///
/// 确定性交错：旧启动挂在「已读代际、尚未绑定」的闸内 → 卸载 + 重新安装完成
/// 并真正监听 → 放行旧启动。旧启动必须在绑定前自报被超越，且不得回收新桥。
#[tokio::test]
async fn windows_bridge_superseded_start_cannot_tear_down_new_generation() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, paths, input) = lifecycle_hub(&temp);
    bind_isolated_listener(&hub).await;
    let hub = Arc::new(hub);

    let hold = Arc::new(crate::services::opencode_native::BridgeStartHold::new());
    hub.arm_bridge_start_hold_for_tests(Arc::clone(&hold));
    hub.set_bridge_desired(true);

    let first_hub = Arc::clone(&hub);
    let first_paths = paths.clone();
    let first_input = input.clone();
    let first = tokio::spawn(async move {
        first_hub
            .start_bridge_with(first_paths, first_input, lifecycle_fact())
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), hold.started.notified())
        .await
        .expect("旧启动必须到达代际复核前的闸");

    // 新一代接管：卸载（推进代际）后重新安装并真正监听。
    hub.set_bridge_desired(false);
    hub.set_bridge_desired(true);
    hub.start_bridge_with(paths.clone(), input, lifecycle_fact())
        .await
        .expect("新一代必须能启动");
    let new_epoch = hub.bridge_epoch();
    assert!(hub.bridge_status().await.is_some());

    hold.release.notify_one();
    let superseded = tokio::time::timeout(Duration::from_secs(10), first)
        .await
        .expect("旧启动必须尽快结束")
        .expect("旧启动任务不 panic");
    assert!(
        superseded.is_err(),
        "被超越的启动必须如实报错，不能假装成功: {superseded:?}"
    );
    assert_eq!(hub.bridge_epoch(), new_epoch, "旧启动不得推进代际");
    assert!(
        hub.bridge_status().await.is_some(),
        "旧启动不得拆掉或替换新一代的桥"
    );
    hub.stop_bridge().await;
    assert!(hub.bridge_status().await.is_none());
}

/// Hub 层覆盖，非生产装配：直接调用 Hub 启停 API 验证重载停机让位于卸载。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn windows_bridge_reload_stop_yields_to_uninstall() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, paths, input) = lifecycle_hub(&temp);
    bind_isolated_listener(&hub).await;
    let hub = Arc::new(hub);
    let stop_lock = Arc::new(tokio::sync::Mutex::new(()));

    hub.set_bridge_desired(true);
    hub.start_bridge_with(paths.clone(), input.clone(), lifecycle_fact())
        .await
        .expect("首轮桥必须启动");
    let stop_guard = stop_lock.lock().await;
    let stopping_hub = Arc::clone(&hub);
    let reload_epoch = hub.set_bridge_desired(false);
    let reload_lock = Arc::clone(&stop_lock);
    let reload = tokio::spawn(async move {
        let _guard = reload_lock.lock().await;
        stopping_hub.stop_bridge_at(reload_epoch).await;
    });
    yield_now().await;

    // 模拟 BRIDGE_COMMANDS 串行化失效：卸载越过仍等待旧桥退出的 reload。
    let uninstall_epoch = hub.set_bridge_desired(false);
    drop(stop_guard);
    tokio::time::timeout(Duration::from_secs(5), reload)
        .await
        .expect("旧桥停机必须结束")
        .expect("旧桥停机任务不 panic");
    hub.stop_bridge_at(uninstall_epoch).await;

    assert_eq!(hub.bridge_epoch(), uninstall_epoch, "卸载必须赢得所属代际");
    assert!(!hub.bridge_desired(), "卸载后 desired 必须保持 false");
    assert!(hub.bridge_status().await.is_none(), "卸载最终不得留下桥");
}

/// Hub 层覆盖，非生产装配：直接调用 Hub 启停 API 验证迟到启动不恢复卸载态。
#[tokio::test]
async fn windows_bridge_late_start_does_not_restore_uninstalled_desired() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, paths, input) = lifecycle_hub(&temp);
    bind_isolated_listener(&hub).await;
    let hub = Arc::new(hub);

    let hold = Arc::new(crate::services::opencode_native::BridgeStartHold::new());
    hub.arm_bridge_start_hold_for_tests(Arc::clone(&hold));
    hub.set_bridge_desired(true);
    let late_hub = Arc::clone(&hub);
    let late = tokio::spawn(async move {
        late_hub
            .start_bridge_with(paths, input, lifecycle_fact())
            .await
    });
    late_started(&hold).await;

    // 旧启动在闸外等待时，卸载已经完成并撤销 desired。
    let uninstall_epoch = hub.set_bridge_desired(false);
    hub.stop_bridge_at(uninstall_epoch).await;
    hold.release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(10), late)
        .await
        .expect("迟到启动必须结束")
        .expect("迟到启动任务不 panic");
    assert!(result.is_err(), "被卸载超越的启动必须如实失败");

    assert!(!hub.bridge_desired(), "旧任务不得把 desired 置回 true");
    assert_eq!(hub.bridge_epoch(), uninstall_epoch, "旧任务不得推进代际");
    assert!(hub.bridge_status().await.is_none(), "卸载后不得留下桥");
}

/// 占用回环端口时，任务必须将 bind 的完整错误交给 cleanup，且不发布监听。
#[tokio::test]
async fn windows_http_bind_failure_cleanup_returns_original_error_without_publishing() {
    use std::sync::atomic::{AtomicU64, Ordering};

    let temp = tempfile::tempdir().expect("temp");
    let (hub, _, _) = lifecycle_hub(&temp);
    let hub = Arc::new(hub);
    let state = Arc::new(crate::remote::server::test_remote_state_with_native_hub(
        Arc::clone(&hub),
    ));
    let blocked = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("占住回环端口");
    let port = blocked.local_addr().expect("回环地址").port();
    let reserved = hub.reserve_listener_token_for_tests();
    let expected =
        crate::remote::server::bind_listener_for_tests("127.0.0.1", port, hub.as_ref(), reserved)
            .await
            .expect_err("占用端口必须返回 bind 错误");
    assert!(expected.starts_with("RSERVER_BIND_FAIL:"));

    let token = Arc::new(AtomicU64::new(0));
    let (cleanup_tx, cleanup_rx) = tokio::sync::oneshot::channel::<String>();
    let task = tokio::spawn(crate::remote::run_server_task(
        "127.0.0.1".to_string(),
        port,
        Arc::clone(&hub),
        state,
        true,
        || Box::pin(async { panic!("bridge must not start after bind failure") }),
        |_| panic!("tunnel must not resume after bind failure"),
        Arc::new(|_| panic!("background task must not be assembled after bind failure")),
        move |error| {
            let _ = cleanup_tx.send(error);
        },
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
        Arc::clone(&token),
        Arc::new(AtomicU64::new(reserved)),
    ));
    let actual = tokio::time::timeout(ACCEPT_TIMEOUT, cleanup_rx)
        .await
        .expect("cleanup 必须及时回传错误")
        .expect("cleanup 必须发送错误");
    assert_eq!(actual, expected, "cleanup 必须原样回传 bind 错误");
    tokio::time::timeout(ACCEPT_TIMEOUT, task)
        .await
        .expect("任务必须及时结束")
        .expect("任务不得 panic");
    assert_eq!(token.load(Ordering::SeqCst), 0, "任务不得发布监听令牌");
    assert_eq!(hub.http_bound_token(), 0, "hub 不得发布 HTTP 监听令牌");
    assert!(
        hub.bridge_runtime().is_none(),
        "bind 失败不得留下桥 runtime"
    );
}

/// 生产装配回归：端口被占时，`start_server_core` 的 spawn 闭包必须经真实
/// `server::serve` bind 失败，且不能留下桥、desired 或「监听在线」判断；释放端口后
/// 重开必须发布 HTTP/bridge 同一代际。这里不另写 bind→起桥流程：两侧都调用生产
/// [`crate::remote::run_server_task`]；桥使用实际临时 paths/input/process_fact，
/// 隧道恢复、全局 watcher、outbox 与 Codex 启动全部替换为可断言的空副作用。
///
/// 变异锚点：
/// - `remote_listener_live` 去掉 Windows 的 `http_bound_epoch != 0` → 失败轮断言必红；
/// - bind 前就调用 `start_bridge_with`，或失败轮用旧桥代际回收 → 断言必红。
/// 同步全靠 spawn 完成通知与 bind 前 Notify，不使用固定 sleep 证明交错。
#[tokio::test]
async fn windows_http_bind_failure_retry_publishes_only_the_live_generation() {
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use crate::services::opencode_native::projection::HttpBindHold;
    use crate::services::opencode_native::BridgeInstall;

    // 串行独占进程级夹具，退出时复原，避免影响同进程其它测试。
    let _server_guard = SERVER_GLOBAL_FIXTURE_LOCK.lock().await;
    let _slot_cleanup = GlobalServerSlotCleanup;
    let _intent = EnabledServerIntent::new();

    let temp = tempfile::tempdir().expect("temp");
    let (hub, paths, input) = lifecycle_hub(&temp);
    let hub = Arc::new(hub);
    let installer = BridgeInstall::new(paths.clone(), temp.path().join("opencode-config"));
    // 资格探针只要求「已安装且已登记」；插件与登记都显式落在临时目录。
    installer.install().expect("安装临时桥插件与登记");
    // 测试专用：替换进程级 Hub（STATE 对测试模块开放写入）。
    crate::remote::set_test_native_hub(Arc::clone(&hub));
    let state = crate::remote::test_state_override().expect("测试 Hub 必须已装配到 STATE 覆盖槽");

    let blocked = TcpListener::bind(("127.0.0.1", 0)).expect("占住回环端口");
    let port = blocked.local_addr().unwrap().port();
    let blocked_epoch = hub.set_bridge_desired(true);
    let cleaned = Arc::new(AtomicBool::new(false));
    let failure_seen = std::sync::Arc::new(tokio::sync::Notify::new());
    let bridge_starts = Arc::new(AtomicBool::new(false));
    let tunnel_restores = Arc::new(AtomicBool::new(false));
    let setup_calls = Arc::new(AtomicBool::new(false));
    let process_fact_calls = Arc::new(AtomicUsize::new(0));

    let start = |hub: Arc<NativeHub>, state: Arc<crate::remote::server::RemoteState>| {
        let cleaned = Arc::clone(&cleaned);
        let failure_seen = Arc::clone(&failure_seen);
        let bridge_starts = Arc::clone(&bridge_starts);
        let tunnel_restores = Arc::clone(&tunnel_restores);
        let setup_calls = Arc::clone(&setup_calls);
        let paths = paths.clone();
        let input = input.clone();
        let process_fact_calls_for_start = Arc::clone(&process_fact_calls);
        let process_fact: Arc<dyn Fn(u32) -> Option<i64> + Send + Sync> = Arc::new(move |pid| {
            process_fact_calls_for_start.fetch_add(1, Ordering::SeqCst);
            lifecycle_fact()(pid)
        });
        crate::remote::start_server_core(
            &mut crate::remote::SERVER_HANDLE.lock().unwrap(),
            || Ok(("127.0.0.1".to_string(), port)),
            || panic!("loopback 绑定不得读取 public ack"),
            move |bind, port| {
                // 生产 spawn 形态：Windows 需要「句柄 + 共享监听令牌」，且令牌
                // 必须在 spawn **之前**预留（与 start_server_with 同协议）。
                let token = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
                let reserved = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
                #[cfg(windows)]
                reserved.store(
                    hub.reserve_listener_token_for_tests(),
                    std::sync::atomic::Ordering::SeqCst,
                );
                let bridge_hub = Arc::clone(&hub);
                let task = tauri::async_runtime::spawn(crate::remote::run_server_task(
                    bind,
                    port,
                    hub,
                    state,
                    true,
                    move || {
                        bridge_starts.store(true, Ordering::SeqCst);
                        Box::pin(async move {
                            bridge_hub
                                .start_bridge_with(paths, input, process_fact)
                                .await
                        })
                            as std::pin::Pin<
                                Box<dyn std::future::Future<Output = Result<(), String>> + Send>,
                            >
                    },
                    move |_| {
                        tunnel_restores.store(true, Ordering::SeqCst);
                    },
                    Arc::new(move |_| {
                        setup_calls.store(true, Ordering::SeqCst);
                    }),
                    move |error| {
                        assert!(
                            error.starts_with("RSERVER_BIND_FAIL:"),
                            "production serve must return a real bind failure, not a fixture fake: {error}"
                        );
                        // swap 返回旧值：首次清理时旧值必须仍是 false（恰好一次）。
                        assert!(
                            !cleaned.swap(true, Ordering::SeqCst),
                            "失败清理必须恰好一次"
                        );
                        failure_seen.notify_one();
                    },
                    Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    std::sync::Arc::clone(&token),
                    std::sync::Arc::clone(&reserved),
                ));
                #[cfg(windows)]
                {
                    (task, token, reserved)
                }
                #[cfg(not(windows))]
                {
                    let _ = token;
                    task
                }
            },
        )
    };
    let first = start(Arc::clone(&hub), Arc::clone(&state)).expect("首轮必须 spawn");
    assert!(first, "空句柄必须启动一轮");
    let reached = failure_seen.notified();
    let run_failed = start(Arc::clone(&hub), Arc::clone(&state));
    // start_server_core 对运行中句柄必须幂等；把失败任务留在槽内，等它自然退出。
    assert!(!run_failed.expect("running-handle dedup must not read settings"));
    match tokio::time::timeout(Duration::from_secs(5), reached).await {
        Ok(()) => eprintln!("[6B] got notification"),
        Err(_) => {
            panic!("port-occupying spawn task did not finish bind failure and cleanup within 5s");
        }
    }
    assert!(cleaned.load(Ordering::SeqCst), "失败轮必须走过生产清理分支");
    let failed_handle = {
        let mut slot = crate::remote::SERVER_HANDLE.lock().unwrap();
        slot.take().expect("失败轮必须留下可回收句柄")
    };
    // tauri 的 runtime 由独立线程驱动，`tokio::yield_now()` 不会推进它；这里必须用
    // OS 线程睡眠 + `is_finished()` 轮询（与 `start_server_core_self_heals_finished_
    // handle_and_skips_live_one` 的既有写法一致）。
    let waited = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    while !failed_handle.is_finished() {
        assert!(
            waited.fetch_add(1, Ordering::SeqCst) < 5000,
            "bind 失败任务必须在 5s 内自行结束"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let pending_liveness_probe = tauri::async_runtime::spawn(std::future::pending::<()>());
    assert!(
        !pending_liveness_probe.inner().is_finished(),
        "前置：探针任务仍存活"
    );
    pending_liveness_probe.abort();
    // `remote_listener_live()` 内部会自行取 SERVER_HANDLE；std Mutex 不可重入，
    // 必须在放入探针后立即释放 guard，不能在同一临界区里调用它。
    {
        let mut live_handle = crate::remote::SERVER_HANDLE.lock().unwrap();
        *live_handle = Some(crate::remote::ServerHandle::for_tests(
            pending_liveness_probe,
        ));
    }
    let failure_liveness = crate::remote::remote_listener_live();
    assert!(
        !failure_liveness,
        "bind 失败后即使旧句柄尚未被运行时排空，也不能报告远控在线"
    );
    {
        // clippy await_holding_lock：guard 作用域收进块内，后续 await 前出锁。
        let mut empty_slot = crate::remote::SERVER_HANDLE.lock().unwrap();
        empty_slot.take();
    }
    assert_eq!(
        hub.bridge_listener_epoch(),
        0,
        "失败 bind 不得发布 HTTP 代际"
    );
    assert!(hub.bridge_runtime().is_none(), "失败轮不得留下桥 runtime");
    assert!(
        !bridge_starts.load(Ordering::SeqCst),
        "失败 bind 不得启动桥"
    );
    assert!(
        !tunnel_restores.load(Ordering::SeqCst),
        "失败 bind 不得恢复隧道"
    );
    assert!(
        !setup_calls.load(Ordering::SeqCst),
        "失败 bind 不得装配后台任务"
    );
    assert!(!paths.config.exists(), "失败轮不得写出真实桥配置");
    assert_eq!(
        process_fact_calls.load(Ordering::SeqCst),
        0,
        "失败 bind 不得调用注入的进程事实"
    );
    assert!(!hub.bridge_desired(), "失败轮必须撤销 desired");
    let failed_epoch = hub.bridge_epoch();
    assert_eq!(
        failed_epoch,
        blocked_epoch + 1,
        "desired=true 后失败回收必须只推进一次代际"
    );
    drop(blocked);
    let bind_hold = Arc::new(HttpBindHold::new());
    hub.arm_http_bind_hold_for_tests(Arc::clone(&bind_hold));
    let second = start(Arc::clone(&hub), Arc::clone(&state)).expect("重开必须 spawn");
    assert!(second, "已完成失败句柄必须自愈并启动第二轮");
    bind_hold.wait_for_reached().await;
    assert!(
        crate::remote::handle_is_live(&crate::remote::SERVER_HANDLE.lock().unwrap()),
        "bind 前成功轮必须仍持有存活任务"
    );
    assert_eq!(hub.bridge_listener_epoch(), 0, "bind 前不得抢发 HTTP 代际");
    assert!(hub.bridge_runtime().is_none(), "bind 前不得先起桥");

    // **不手工预置 expected/代际**：成功轮放行后由生产 bind→publish→起桥链条自己
    // 完成自然首启（epoch 从当前值推进、desired 在同一次提交里打开）。
    bind_hold.release();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while hub.bridge_runtime().is_none() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "bind 成功后生产装配必须起桥"
        );
        tokio::task::yield_now().await;
    }
    let retry_epoch = hub.bridge_epoch();
    assert!(
        retry_epoch > blocked_epoch,
        "成功绑定必须推进到新的 HTTP/桥所属代际：{blocked_epoch} -> {retry_epoch}"
    );
    assert_eq!(hub.bridge_listener_epoch(), retry_epoch);
    assert!(hub.bridge_desired());
    let runtime = hub.bridge_runtime().expect("桥必须已发布");
    assert!(hub.bridge_runtime_is_epoch_for_tests(&runtime, retry_epoch));
    assert!(
        bridge_starts.load(Ordering::SeqCst),
        "成功 bind 后必须调用注入的桥启动器"
    );
    // 隧道恢复在 spawn_blocking、后台装配在独立任务里被执行：这里是条件等待，
    // 不用固定 sleep 猜调度顺序。
    for (flag, label) in [(&tunnel_restores, "隧道恢复"), (&setup_calls, "后台装配")] {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !flag.load(Ordering::SeqCst) {
            assert!(
                std::time::Instant::now() < deadline,
                "成功 bind 后必须调用注入的{label}副作用"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    assert!(paths.config.exists(), "桥必须使用实际注入的临时 paths");
    assert_eq!(
        installer.paths().config,
        paths.config,
        "安装器与桥必须共享同一份临时 paths"
    );
    // 桥启动与来源核验可能调用多次进程事实；断言的是「消费的是注入实现」，
    // 精确次数取决于生产桥内部路径，不应在这里钉死。
    // 桥启动用的是注入的 process_fact（夹具闭包），并非 production_process_fact；
    // 生产桥可能在来源未就绪时一次都不调用进程事实，因此这里只断言启动确实走了
    // 注入闭包，而不以调用次数作判据。
    assert!(
        bridge_starts.load(Ordering::SeqCst),
        "成功轮必须走注入的桥启动闭包"
    );
    let _ = &process_fact_calls;
    assert!(
        crate::remote::remote_listener_live(),
        "bind 成功且本任务令牌在线后远控才在线"
    );

    // 中止 axum 前先撤销 desired，避免只 abort future 后留下可继续运行的桥。
    let stopped_epoch = hub.set_bridge_desired(false);
    hub.stop_bridge_at(stopped_epoch).await;
    let handle = {
        let mut slot = crate::remote::SERVER_HANDLE.lock().unwrap();
        slot.take()
    };
    if let Some(handle) = handle {
        handle.abort();
        let mut waited = 0u32;
        while !handle.is_finished() {
            assert!(waited < 5000, "中止后的监听任务必须退出");
            waited += 1;
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    assert!(hub.bridge_status().await.is_none());
    assert_eq!(hub.bridge_listener_epoch(), 0, "退出只能清空本代绑定");
}

/// Hub 层覆盖，非生产装配：直接调用 Hub 启停 API 验证同代并发只发布一个 runtime。
///
/// 同一代际并发两次启动：后到者必须复用先到者发布的 runtime，不能争抢同名管道。
#[tokio::test]
async fn windows_bridge_concurrent_starts_publish_one_owned_runtime() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, paths, input) = lifecycle_hub(&temp);
    bind_isolated_listener(&hub).await;
    let hub = Arc::new(hub);
    let hold = Arc::new(crate::services::opencode_native::BridgeStartHold::new());
    hub.arm_bridge_start_hold_for_tests(Arc::clone(&hold));
    let _epoch = hub.set_bridge_desired(true);

    let first_hub = Arc::clone(&hub);
    let first_paths = paths.clone();
    let first_input = input.clone();
    let first = tokio::spawn(async move {
        first_hub
            .start_bridge_with(first_paths, first_input, lifecycle_fact())
            .await
    });
    late_started(&hold).await;
    let second_hub = Arc::clone(&hub);
    let second = tokio::spawn(async move {
        second_hub
            .start_bridge_with(paths, input, lifecycle_fact())
            .await
    });
    hold.release.notify_one();

    let first = tokio::time::timeout(Duration::from_secs(10), first)
        .await
        .expect("首个启动必须结束")
        .expect("首个启动任务不 panic");
    let second = tokio::time::timeout(Duration::from_secs(10), second)
        .await
        .expect("并发启动必须结束")
        .expect("并发启动任务不 panic");
    assert!(first.is_ok(), "首个启动必须成功: {first:?}");
    assert!(second.is_ok(), "合并启动必须成功: {second:?}");

    let runtime = hub.bridge_runtime().expect("必须发布一个 runtime");
    let epoch = hub.bridge_epoch();
    assert!(
        hub.bridge_runtime_is_epoch_for_tests(&runtime, epoch),
        "唯一 runtime 必须属于调用代际"
    );
    let socket = Arc::clone(&runtime);
    drop(runtime);
    assert!(
        hub.bridge_runtime_is_epoch_for_tests(&socket, epoch),
        "后续读取必须仍是同一 runtime 指针"
    );
    hub.stop_bridge().await;
}

/// 卸载（代际 false）后，按旧代际到达的停机请求不得关闭此后新建的桥。
#[tokio::test]
async fn windows_bridge_stale_stop_epoch_does_not_stop_new_generation() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, paths, input) = lifecycle_hub(&temp);
    bind_isolated_listener(&hub).await;
    hub.set_bridge_desired(true);
    hub.start_bridge_with(paths.clone(), input.clone(), lifecycle_fact())
        .await
        .expect("首轮启动");
    let stale_epoch = hub.bridge_epoch();

    // 卸载再安装：卸载返回的新代际用于停机；旧代际的停机请求必须被忽略。
    let uninstall_epoch = hub.set_bridge_desired(false);
    hub.stop_bridge_at(uninstall_epoch).await;
    assert!(hub.bridge_status().await.is_none(), "卸载必须无桥");
    hub.set_bridge_desired(true);
    hub.start_bridge_with(paths, input, lifecycle_fact())
        .await
        .expect("重新安装后启动");
    assert!(hub.bridge_status().await.is_some());

    // 迟到的旧停机（携带旧代际）不得动新桥。
    hub.stop_bridge_at(stale_epoch).await;
    assert!(
        hub.bridge_status().await.is_some(),
        "旧代际的迟到停机不得关闭新桥"
    );
    hub.stop_bridge().await;
}

async fn assert_cancelled_checked_stop_preserves_ownership(listener_stop: bool) {
    use std::future::{poll_fn, Future};
    use std::task::Poll;

    let temp = tempfile::tempdir().expect("temp");
    let (hub, paths, input) = lifecycle_hub(&temp);
    bind_isolated_listener(&hub).await;
    let listener = hub.listener_token_for_tests();
    hub.set_bridge_desired(true);
    hub.start_bridge_with(paths.clone(), input.clone(), lifecycle_fact())
        .await
        .expect("首轮启动");
    let original = hub.bridge_runtime().expect("原桥已发布");
    let close_epoch = if listener_stop {
        hub.bridge_epoch()
    } else {
        hub.set_bridge_desired(false)
    };

    // 本测试模块是 bridge_windows 的子模块，可持有现有 worker 锁，让
    // shutdown_checked 确定停在释放等待，无须依赖管道或任务调度时序。
    let worker_hold = original.worker.lock().await;
    {
        let mut stop: std::pin::Pin<Box<dyn Future<Output = Result<(), String>> + '_>> =
            if listener_stop {
                Box::pin(hub.stop_http_listener_bridge_checked(listener, true))
            } else {
                Box::pin(hub.stop_bridge_at_checked(close_epoch))
            };
        tokio::time::timeout(
            ACCEPT_TIMEOUT,
            poll_fn(|cx| {
                // 同一次 poll 内增加的强引用是停止过程取得的 owned runtime；
                // 只看到 Pending 可能是仍在等全局生命周期锁，不能据此取消。
                let before = Arc::strong_count(&original);
                match stop.as_mut().poll(cx) {
                    Poll::Ready(result) => panic!("持有 worker 锁时停止不得完成: {result:?}"),
                    Poll::Pending if Arc::strong_count(&original) > before => Poll::Ready(()),
                    Poll::Pending => Poll::Pending,
                }
            }),
        )
        .await
        .expect("停止必须进入 shutdown_checked 的释放等待");
        assert!(
            hub.bridge_runtime()
                .is_some_and(|runtime| Arc::ptr_eq(&runtime, &original)),
            "等待释放期间原桥必须保留在槽中"
        );
        // 丢弃仍在等待 worker 锁的 future，模拟调用方取消。
    }
    drop(worker_hold);

    assert!(
        hub.bridge_runtime()
            .is_some_and(|runtime| Arc::ptr_eq(&runtime, &original)),
        "取消释放等待后必须保留原桥归属"
    );
    super::fail_next_release_for_tests(&original.endpoint_for_tests());
    let retry = if listener_stop {
        hub.stop_http_listener_bridge_checked(listener, true).await
    } else {
        hub.stop_bridge_at_checked(close_epoch).await
    };
    assert!(retry.is_err(), "释放未确认时重试不得误报成功");
    assert!(
        hub.bridge_runtime()
            .is_some_and(|runtime| Arc::ptr_eq(&runtime, &original)),
        "释放失败后仍须保留原桥归属"
    );
    if listener_stop {
        hub.stop_http_listener_bridge_checked(listener, true)
            .await
            .expect("重试释放原桥");
        bind_isolated_listener(&hub).await;
    } else {
        hub.stop_bridge_at_checked(close_epoch)
            .await
            .expect("重试释放原桥");
    }
    hub.set_bridge_desired(true);
    hub.start_bridge_with(paths, input, lifecycle_fact())
        .await
        .expect("启动新代际");
    let replacement = hub.bridge_runtime().expect("新桥已发布");
    if listener_stop {
        hub.stop_http_listener_bridge_checked(listener, true)
            .await
            .expect("旧监听迟到停止");
    } else {
        hub.stop_bridge_at_checked(close_epoch)
            .await
            .expect("旧代际迟到停止");
    }
    assert!(
        hub.bridge_runtime()
            .is_some_and(|runtime| Arc::ptr_eq(&runtime, &replacement))
            && !replacement.is_stopped(),
        "旧停止重试不得摘除或关闭新代际"
    );
    hub.stop_bridge().await;
}

#[tokio::test]
async fn windows_checked_listener_stop_retry_preserves_generation() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, _paths, _input) = lifecycle_hub(&temp);
    bind_isolated_listener(&hub).await;
    let old = hub.listener_token_for_tests();
    hub.stop_http_listener_bridge_checked(old, true)
        .await
        .expect("首次停止");
    let generation = hub.bridge_epoch();
    let desired = hub.bridge_desired();
    assert!(!desired, "首次停止必须撤销期望态");
    hub.stop_http_listener_bridge_checked(old, true)
        .await
        .expect("重试停止");
    assert_eq!(hub.bridge_epoch(), generation, "重试不得重复推进代际");
    assert_eq!(hub.bridge_desired(), desired, "重试不得更改期望态");
}

async fn assert_old_checked_listener_stop_preserves_new_proof(reserved_only: bool) {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, paths, input) = lifecycle_hub(&temp);
    bind_isolated_listener(&hub).await;
    let old = hub.listener_token_for_tests();
    hub.stop_http_listener_bridge_checked(old, true)
        .await
        .expect("停止旧监听");
    bind_isolated_listener(&hub).await;
    let published = hub.listener_token_for_tests();
    hub.start_bridge_with(paths.clone(), input, lifecycle_fact())
        .await
        .expect("启动新桥");
    let runtime = hub.bridge_runtime().expect("新桥已发布");
    let project = temp.path().canonicalize().expect("临时项目路径");
    let (token, _) = BridgeFixture::read_bridge_config(&paths);
    let fake = RegistrationFake::new(&token, "new-proof", &project, false);
    fake_handshake(runtime.clone(), fake.clone(), token)
        .await
        .expect("注册模拟连接");
    let pid = std::process::id();
    let peer = runtime
        .peers
        .lock()
        .unwrap()
        .get(&pid)
        .cloned()
        .expect("模拟 peer 已注册");
    let pin = WindowsBridgeConfirmation {
        pid,
        peer,
        session_id: "session".into(),
        directory: project,
    };
    assert!(runtime.confirmation_current(&pin), "前置：新确认凭据有效");

    let expected_token = if reserved_only {
        // 「新令牌已预留、尚未发布」：在线监听仍是 published。预留只发身份，
        // 不得顶掉在线监听——生产 clear_http_bound 会按监听身份撤销其绑定桥的
        // proof，因此这里不能再清 published 来伪造该状态。
        let reserved = hub.reserve_listener_token_for_tests();
        assert!(reserved > published);
        assert_eq!(
            hub.listener_token_for_tests(),
            published,
            "预留新令牌不得顶掉在线监听"
        );
        published
    } else {
        published
    };
    let generation = hub.bridge_epoch();
    let desired = hub.bridge_desired();
    assert!(desired, "前置：新代际期望运行");
    hub.stop_http_listener_bridge_checked(old, true)
        .await
        .expect("旧监听迟到停止");
    assert_eq!(hub.bridge_desired(), desired, "旧停止不得更改期望态");
    assert_eq!(hub.bridge_epoch(), generation, "旧停止不得推进代际");
    assert_eq!(
        hub.http_bound_token(),
        expected_token,
        "旧停止不得更改监听发布状态"
    );
    assert!(
        runtime.confirmation_current(&pin),
        "旧停止不得撤销新确认凭据"
    );
    assert!(
        hub.bridge_runtime()
            .is_some_and(|current| Arc::ptr_eq(&current, &runtime)),
        "新桥必须保留归属"
    );
    hub.stop_bridge().await;
}

#[tokio::test]
async fn windows_checked_listener_stop_preserves_proof_with_new_token_reserved() {
    assert_old_checked_listener_stop_preserves_new_proof(true).await;
}

#[tokio::test]
async fn windows_checked_listener_stop_preserves_proof_with_new_listener_published() {
    assert_old_checked_listener_stop_preserves_new_proof(false).await;
}

#[tokio::test]
async fn windows_checked_epoch_stop_cancelled_during_release_preserves_ownership() {
    assert_cancelled_checked_stop_preserves_ownership(false).await;
}

#[tokio::test]
async fn windows_checked_listener_stop_cancelled_during_release_preserves_ownership() {
    assert_cancelled_checked_stop_preserves_ownership(true).await;
}

/// 自然首启：`activate_http_bound` 从 **epoch=0 / desired=false** 起步时必须完成
/// 代际推进 + desired 置位 + HTTP 绑定发布，且在**同一次**短状态提交内完成。
///
/// 这条路径是生产每次开启远控都必走的：`run_server_task` 在真实 bind 成功后直接调它。
/// 它曾因持有 `bridge_state` 又回调 `set_bridge_desired`（同一把非重入 std::sync::Mutex）
/// 而自锁——所以本用例把调用放进阻塞线程并加超时：一旦自锁就是明确失败，而不是挂死。
/// 其余桥用例都先手工 `set_bridge_desired(true)`，覆盖不到这条分支。
#[tokio::test]
async fn windows_http_bind_natural_first_start_publishes_generation_without_deadlock() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, _paths, _input) = lifecycle_hub(&temp);
    // 前置：Hub 的初始态是 desired=true / generation=0 / 未绑定 HTTP——生产上一次远控
    // 开启正是从这组值起步，所以本用例不需要任何手工预置。
    assert_eq!(hub.bridge_epoch(), 0, "前置：首启代际必须为 0");
    assert!(
        hub.bridge_desired(),
        "前置：Hub 初始期望态为 true（桥随远控开启而建）"
    );
    assert_eq!(
        hub.bridge_listener_epoch(),
        0,
        "前置：首启不得已有 HTTP 绑定"
    );

    let hub = Arc::new(hub);
    let hub_for_call = Arc::clone(&hub);
    // 阻塞线程：自锁会卡住该线程，主测试用超时把它变成可判定的失败。
    // 生产协议：先在 spawn 前预留唯一令牌，再由发布函数提交「代际 + 期望态 + 在线监听」。
    let reserved = hub.reserve_listener_token_for_tests();
    assert_ne!(reserved, 0, "生产入口必须能预留监听令牌");
    let joined = tokio::task::spawn_blocking(move || hub_for_call.activate_http_bound(reserved));
    let epoch = tokio::time::timeout(Duration::from_secs(10), joined)
        .await
        .expect("自然首启不得自锁（曾在 activate_http_bound 内重复取同一把锁）")
        .expect("首启线程不得 panic");

    assert!(epoch > 0, "自然首启必须推进出一个非零代际：{epoch}");
    assert!(hub.bridge_desired(), "首启成功后 desired 必须为 true");
    assert_eq!(
        hub.bridge_epoch(),
        epoch,
        "发布的代际必须就是本次推进的代际"
    );
    assert_eq!(
        hub.bridge_listener_epoch(),
        epoch,
        "真实 bind 成功后必须把同一代际发布为已绑定 HTTP"
    );

    // 同代重入（同一令牌）不推进代际：HTTP 与桥必须继续共用一个代际。
    let again = hub.activate_http_bound(reserved);
    assert_eq!(again, epoch, "同代重入不得推进代际");
    assert_eq!(hub.bridge_listener_epoch(), epoch, "重入后绑定代际保持不变");
}

/// **6B 核心**：桥启停代际（reload 会推进）与 HTTP 监听令牌是**两个量**。
///
/// 生产停机拿的是**监听令牌**，不是桥代际。本用例让 reload 推进桥代际，
/// 使 `bridge_epoch() != listener_token`，然后要求：
/// 1. 令牌仍被认作当前在线监听（不被桥代际推进误判为过期）；
/// 2. 按令牌停服能正确撤销并回收本监听的桥；
/// 3. 停服不影响此后新监听的独立身份。
#[tokio::test]
async fn windows_listener_token_survives_bridge_generation_advance() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, paths, input) = lifecycle_hub(&temp);
    bind_isolated_listener(&hub).await;
    let hub = Arc::new(hub);

    let listener_token = hub.listener_token_for_tests();
    assert_ne!(listener_token, 0, "前置：监听令牌必须已发布");
    hub.set_bridge_desired(true);
    hub.start_bridge_with(paths.clone(), input.clone(), lifecycle_fact())
        .await
        .expect("首轮桥必须启动");

    // reload 语义：推进桥启停代际后按新代际重建桥，HTTP 监听令牌保持不变。
    let reload_close = hub.set_bridge_desired(false);
    hub.stop_bridge_at_checked(reload_close)
        .await
        .expect("reload 停机必须确认释放");
    let _reload_open = hub.set_bridge_desired(true);
    hub.start_bridge_with(paths.clone(), input.clone(), lifecycle_fact())
        .await
        .expect("reload 后桥必须重建");

    assert_ne!(
        hub.bridge_epoch(),
        listener_token,
        "前置：reload 必须让桥代际与 HTTP 令牌分叉（{} vs {}）",
        hub.bridge_epoch(),
        listener_token
    );
    assert_eq!(
        hub.http_bound_token(),
        listener_token,
        "桥代际推进不得改变 HTTP 监听的所有权"
    );
    assert_eq!(
        hub.listener_token_for_tests(),
        listener_token,
        "按令牌查询必须仍认作当前在线监听"
    );

    // 生产停机：按**监听令牌**撤销并等待真实释放。
    let stop = crate::remote::bridge_stop_for_tests(Arc::clone(&hub), listener_token);
    stop.run()
        .await
        .expect("桥代际已分叉时按令牌停服仍必须确认释放");
    assert_eq!(hub.http_bound_token(), 0, "按令牌停服后该令牌必须已撤销");
    assert!(
        hub.bridge_runtime().is_none(),
        "按令牌停服必须回收本监听的桥（reload 后新建的那一代也算本监听）"
    );

    // 新监听是独立身份：旧令牌的撤销不得波及新令牌。
    let new_token = hub.reserve_listener_token_for_tests();
    hub.bind_http_listener_for_tests("127.0.0.1", 0, new_token)
        .await
        .expect("新监听必须能绑定");
    assert_eq!(hub.listener_token_for_tests(), new_token);
    assert_ne!(new_token, listener_token, "新监听必须是新令牌");
    hub.set_bridge_desired(true);
    hub.start_bridge_with(paths, input, lifecycle_fact())
        .await
        .expect("新监听必须能起自己的桥");
    hub.stop_bridge().await;
}

/// 自然首启后的关闭/重开：关闭撤销 HTTP 绑定与期望态，重开推进到**新**代际，
/// 且旧代际的清标记不得抹掉新代际的已绑定事实。
#[tokio::test]
async fn windows_http_bind_reopen_after_close_uses_new_generation() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, _paths, _input) = lifecycle_hub(&temp);

    let first_token = hub.reserve_listener_token_for_tests();
    let first = hub.activate_http_bound(first_token);
    assert!(first > 0 && hub.bridge_desired());

    // 关闭：期望态撤销，revoke 路径不再对外证明在线。
    let closed = hub.set_bridge_desired(false);
    hub.stop_bridge_at(closed).await;
    assert!(!hub.bridge_desired(), "关闭后期望态必须为 false");

    // 重开：自然首启路径再次生效，必须拿到**新**代际（新令牌 = 新监听）。
    let second_token = hub.reserve_listener_token_for_tests();
    let second = hub.activate_http_bound(second_token);
    assert!(second > first, "重开必须推进代际：{first} -> {second}");
    assert!(hub.bridge_desired());
    assert_eq!(hub.bridge_listener_epoch(), second, "重开必须发布新代际");

    // 旧代际的迟到清标记不得抹掉新代际。
    hub.clear_http_bound(first_token);
    assert_eq!(
        hub.bridge_listener_epoch(),
        second,
        "旧代际的清标记不得抹掉新代际的已绑定事实"
    );
}

// ============================================================
// 6C：生产停服协调入口（真实命名管道 + 在线 peer，无 retry）
// ============================================================

/// 让一条真实命名管道上确有在线 peer（同进程测试插件替身）。
///
/// 桥的 hello 校验要求 `pid == 内核 peer 的 pid`，因此只能用同进程客户端；
/// 除此之外连接、ACL、token、peer 代际校验全部走生产实现。
async fn attach_live_peer(hub: &NativeHub, paths: &BridgePaths, location: &Path) -> PluginClient {
    let config: Value =
        serde_json::from_slice(&std::fs::read(&paths.config).expect("桥必须写出私有配置"))
            .expect("桥配置必须是 JSON");
    let endpoint = config
        .get("socket")
        .and_then(Value::as_str)
        .expect("桥配置必须带 socket")
        .to_owned();
    let token = config
        .get("token")
        .and_then(Value::as_str)
        .expect("桥配置必须带 token")
        .to_owned();
    // 生产桥 bind 完成后 worker 可能尚未进入 accept：退避重连，属于夹具启动竞态。
    let client = {
        let deadline = tokio::time::Instant::now() + ACCEPT_TIMEOUT;
        loop {
            match ClientOptions::new().open(&endpoint) {
                Ok(client) => break client,
                Err(error) => {
                    assert!(
                        tokio::time::Instant::now() < deadline,
                        "test plugin failed to connect to private named pipe: {error}"
                    );
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        }
    };
    let mut plugin = PluginClient {
        stream: BufReader::new(client),
        registered: false,
    };
    plugin
        .send_json(&json!({
            "type": "hello",
            "token": token,
            "pid": std::process::id(),
            "incarnation": "6c-live-peer",
            "location": location,
        }))
        .await;
    // 桥接受 hello 后才把 peer 记入 peers 表；等到 status 报告该 incarnation。
    let deadline = tokio::time::Instant::now() + ACCEPT_TIMEOUT;
    loop {
        let status = hub.bridge_status().await;
        if status.as_ref().and_then(|s| s.incarnation.as_deref()) == Some("6c-live-peer") {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "桥未接受在线 peer hello：{status:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let acknowledgement = plugin.read_json().await;
    assert_eq!(
        acknowledgement.get("type").and_then(Value::as_str),
        Some("registered")
    );
    plugin.registered = true;
    plugin
}

/// 6C 正例：**走生产停服协调入口**（`prepare_stop` + `BridgeStop::run`）停服，
/// 管道上确有在线 peer；确认停服完成、旧 peer 与管道都已释放，随后**首次**同名、
/// 同端口重绑成功。全程不加 retry。
#[tokio::test]
async fn windows_production_stop_releases_live_peer_and_rebinds_same_pipe_once() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, paths, input) = lifecycle_hub(&temp);
    bind_isolated_listener(&hub).await;
    let hub = Arc::new(hub);

    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).expect("create project");
    let project = project.canonicalize().expect("canonicalize project");

    hub.set_bridge_desired(true);
    hub.start_bridge_with(paths.clone(), input.clone(), lifecycle_fact())
        .await
        .expect("首轮桥必须启动");
    let mut peer = attach_live_peer(&hub, &paths, &project).await;
    let listener_token = hub.listener_token_for_tests();
    assert_ne!(listener_token, 0, "前置：本监听令牌必须已发布");

    // 生产停服动作（与 sync/async 两个入口共用同一构造）：撤销监听资格 → 等管道释放。
    let stop = crate::remote::bridge_stop_for_tests(Arc::clone(&hub), listener_token);
    stop.run().await.expect("在线 peer 下停服必须确认释放");

    assert_eq!(hub.listener_token_for_tests(), 0, "停服后本令牌必须已撤销");
    assert!(hub.bridge_runtime().is_none(), "停服后不得残留 runtime");
    assert_eq!(
        peer.read_json_or_closed().await,
        None,
        "停服后旧 peer 连接必须被关闭"
    );
    // 停服撤销期望态会推进启停代际（旧桥正是靠这个代际被判定为「已过去」）；
    // 这里要锁的是**期望态已关**，而不是代际归零。
    assert!(!hub.bridge_desired(), "停服后桥期望态必须为 false");

    // 同一私有管道、单次重绑：旧 peer 与旧管道确已释放，命名空间可以重新占用。
    // 生产顺序是「先 bind 新 HTTP 监听发布新令牌，再起桥」——停服已撤销旧令牌。
    let new_token = hub.reserve_listener_token_for_tests();
    hub.bind_http_listener_for_tests("127.0.0.1", 0, new_token)
        .await
        .expect("重绑前的隔离监听必须能绑定");
    assert_eq!(
        hub.listener_token_for_tests(),
        new_token,
        "重绑前新令牌必须已发布为在线监听"
    );
    hub.set_bridge_desired(true);
    hub.start_bridge_with(paths.clone(), input.clone(), lifecycle_fact())
        .await
        .expect("停服确认释放后必须能首次重绑同一私有管道（不 retry）");
    assert!(hub.bridge_runtime().is_some(), "重绑后必须有新 runtime");
    let status = hub.bridge_status().await.expect("重绑后必须能报告桥状态");
    assert_eq!(status.peer_pid, None, "重绑后不得继承旧 peer");
    hub.stop_bridge().await;
}

/// 首次释放失败后，新监听启动时会再次确认旧桥释放。
async fn assert_rebind_after_unconfirmed_release(fail_again: bool) {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, paths, input) = lifecycle_hub(&temp);
    bind_isolated_listener(&hub).await;
    let hub = Arc::new(hub);

    hub.set_bridge_desired(true);
    hub.start_bridge_with(paths.clone(), input.clone(), lifecycle_fact())
        .await
        .expect("首轮桥必须启动");
    let runtime_before = hub.bridge_runtime().expect("前置：必须有已发布 runtime");
    let listener_token = hub.listener_token_for_tests();

    // 注入到**本用例这条管道**上：并行运行时其它桥用例的释放不受影响。
    let endpoint = hub
        .bridge_runtime()
        .expect("前置：必须有已发布 runtime")
        .endpoint_for_tests();
    crate::services::opencode_native::fail_next_release_for_tests(&endpoint);
    let stop = crate::remote::bridge_stop_for_tests(Arc::clone(&hub), listener_token);
    let error = stop
        .run()
        .await
        .expect_err("unconfirmed release must propagate, not report drain completion");
    assert_eq!(
        error, "OPENCODE_BRIDGE_PIPE_RELEASE_UNCONFIRMED",
        "must be a discernible unconfirmed release, not a generic failure"
    );

    // 归属保留：待回收实例仍在槽内，且仍是同一实例（没有被摘掉后丢失）。
    let runtime_after = hub.bridge_runtime().expect("未确认释放必须保留待回收实例");
    assert!(
        Arc::ptr_eq(&runtime_after, &runtime_before),
        "未确认释放不得替换或丢弃原实例"
    );

    let new_token = hub.reserve_listener_token_for_tests();
    hub.bind_http_listener_for_tests("127.0.0.1", 0, new_token)
        .await
        .expect("新监听必须能绑定");
    assert_ne!(new_token, listener_token, "新监听必须使用新令牌");
    // 失败钩子是一次性的；只有再次注入才能模拟第二次释放仍未确认。
    if fail_again {
        crate::services::opencode_native::fail_next_release_for_tests(&endpoint);
    }
    let rebind = hub.start_bridge_with(paths, input, lifecycle_fact()).await;
    if fail_again {
        assert_eq!(
            rebind.expect_err("再次释放未确认时不得绑定"),
            "OPENCODE_BRIDGE_PIPE_RELEASE_UNCONFIRMED"
        );
        assert!(
            Arc::ptr_eq(
                &hub.bridge_runtime().expect("未确认释放的实例必须仍在槽内"),
                &runtime_before
            ),
            "再次释放失败不得新建或替换 runtime"
        );
    } else {
        rebind.expect("再次释放确认后必须发布新桥");
        let replacement = hub.bridge_runtime().expect("新监听必须拥有新桥");
        assert!(!Arc::ptr_eq(&replacement, &runtime_before), "必须替换旧桥");
        assert!(!replacement.is_stopped(), "新桥必须保持运行");
        hub.stop_http_listener_bridge_checked(listener_token, true)
            .await
            .expect("旧监听迟到停止必须结束");
        assert_eq!(hub.http_bound_token(), new_token, "旧监听不得撤销新监听");
        assert!(
            hub.bridge_runtime()
                .is_some_and(|runtime| Arc::ptr_eq(&runtime, &replacement))
                && !replacement.is_stopped(),
            "旧监听迟到停止不得摘除或关闭新桥"
        );
    }

    hub.stop_bridge().await;
}

#[tokio::test]
async fn windows_rebind_does_not_start_when_release_fails_again() {
    assert_rebind_after_unconfirmed_release(true).await;
}

#[tokio::test]
async fn windows_rebind_publishes_new_bridge_after_release_succeeds() {
    assert_rebind_after_unconfirmed_release(false).await;
}

/// **6C 端到端**：真实 HTTP serve 任务 + 真实管道 peer，经**生产**停启协调入口
/// （`start_server_core` 装配 + `stop_server_with_async` 停机）闭环，然后对
/// **记录下来的同一 HTTP 端口**与**同一管道名**做单次重绑。
///
/// 与 Hub 层用例的差别：这里端口与管道都来自真实运行对象，停机必须真的把
/// HTTP 任务与管道一起放掉，重绑才可能成功；不 retry、不手清状态、不直接调
/// `Hub::shutdown` 代替生产停服。
#[tokio::test]
async fn windows_production_entry_stop_releases_http_and_pipe_then_rebinds_same_port() {
    let _server_guard = SERVER_GLOBAL_FIXTURE_LOCK.lock().await;
    let _slot_cleanup = GlobalServerSlotCleanup;
    let _intent = EnabledServerIntent::new();
    // 隔离夹具：临时根 + 隔离管道 + 内存设备库（不碰日常 USERPROFILE）。
    let temp = tempfile::tempdir().expect("temp");
    let (hub, paths, input) = lifecycle_hub(&temp);
    let hub = Arc::new(hub);
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).expect("create project");
    let project = project.canonicalize().expect("canonicalize project");

    // 生产装配的 RemoteState：复用测试构造器（字段齐全），opencode_native 已接到同一实例。
    let state = Arc::new(crate::remote::server::test_remote_state_with_native_hub(
        Arc::clone(&hub),
    ));

    // spawn 前预留（与生产 start_server_with 同一协议）：令牌在闭包外取，
    // 才能同时交给句柄与任务。
    // 先取一个空闲端口再释放：生产装配要固定 bind 值，重绑必须用同一个端口。
    let probe = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("探测空闲端口");
    let actual_port = probe.local_addr().expect("探测地址").port();
    drop(probe);
    let first_reserved = hub.reserve_listener_token_for_tests();
    let port_holder = Arc::new(std::sync::Mutex::new(0u16));
    let port_for_spawn = Arc::clone(&port_holder);
    let hub_for_spawn = Arc::clone(&hub);
    let state_for_spawn = Arc::clone(&state);
    let paths_for_spawn = paths.clone();
    let input_for_spawn = input.clone();
    // 生产发布终验按进程级 SERVER_HANDLE 校验同代令牌，必须使用同一句柄槽。
    // clippy await_holding_lock：guard 作用域收进块内，等待监听发布 await 前出锁。
    let spawned = {
        let mut slot = crate::remote::SERVER_HANDLE.lock().unwrap();
        assert!(slot.is_none(), "前置：全局服务器句柄槽必须为空");
        crate::remote::start_server_core(
            &mut slot,
            move || Ok(("127.0.0.1".to_string(), actual_port)),
            || panic!("loopback 绑定不得读取 public ack"),
            move |bind, port| {
                let token = Arc::new(std::sync::atomic::AtomicU64::new(0));
                let reserved = Arc::new(std::sync::atomic::AtomicU64::new(first_reserved));
                let plugin_paths = paths_for_spawn.clone();
                let plugin_input = input_for_spawn.clone();
                let task_hub = Arc::clone(&hub_for_spawn);
                let task = tauri::async_runtime::spawn(crate::remote::run_server_task(
                    bind,
                    port,
                    Arc::clone(&hub_for_spawn),
                    state_for_spawn,
                    true,
                    move || {
                        let task_hub = Arc::clone(&task_hub);
                        Box::pin(async move {
                            task_hub
                                .start_bridge_with(plugin_paths, plugin_input, lifecycle_fact())
                                .await
                        })
                            as std::pin::Pin<
                                Box<dyn std::future::Future<Output = Result<(), String>> + Send>,
                            >
                    },
                    move |actual_port| {
                        *port_for_spawn.lock().unwrap_or_else(|e| e.into_inner()) = actual_port;
                    },
                    Arc::new(|_| {}),
                    |_| {},
                    Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    Arc::clone(&token),
                    Arc::clone(&reserved),
                ));
                (task, token, reserved)
            },
        )
        .expect("生产启动内核必须拉起 serve 任务")
    };
    assert!(spawned, "空句柄必须启动一轮");

    // 等真实 listener 发布令牌并回调写入实际端口（避免先发布 token 后写端口的竞态）。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if hub.listener_token_for_tests() != 0 && *port_holder.lock().unwrap() != 0 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "真实 serve 任务未在 10s 内发布监听（token={}）",
            hub.listener_token_for_tests()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let listener_token = hub.listener_token_for_tests();
    assert_ne!(listener_token, 0, "真实监听必须发布令牌");
    assert_eq!(
        *port_holder.lock().unwrap(),
        actual_port,
        "serve 任务必须报告实际使用的端口"
    );

    // 同一管道上放一个在线 peer（走生产 hello 校验）。
    let mut peer = attach_live_peer(&hub, &paths, &project).await;
    let endpoint = hub
        .bridge_runtime()
        .expect("前置：桥必须已发布")
        .endpoint_for_tests();

    // 生产停机入口：撤销令牌 → 等旧 serve 任务排空 → 等所属桥真实释放。
    let handle = crate::remote::SERVER_HANDLE.lock().unwrap().take();
    crate::remote::stop_server_with_async(state.as_ref(), Some(handle), false, || {})
        .await
        .expect("生产停服必须确认旧 HTTP 任务与管道都已释放");
    assert!(
        crate::remote::SERVER_HANDLE.lock().unwrap().is_none(),
        "第一轮停服后全局句柄槽必须为空"
    );

    assert_eq!(hub.listener_token_for_tests(), 0, "停服后令牌必须撤销");
    assert!(hub.bridge_runtime().is_none(), "停服后不得残留桥 runtime");
    assert_eq!(
        peer.read_json_or_closed().await,
        None,
        "停服后旧 peer 连接必须被关闭"
    );

    // 同端口单次重绑：旧 serve 任务若未真正排空，这一步会撞「端口被占用」。
    let second_reserved = hub.reserve_listener_token_for_tests();
    let port_for_second = Arc::new(std::sync::Mutex::new(0u16));
    let port_for_second_spawn = Arc::clone(&port_for_second);
    let hub_for_second = Arc::clone(&hub);
    let state_for_second = Arc::clone(&state);
    let paths_for_second = paths.clone();
    let input_for_second = input.clone();
    // clippy await_holding_lock：guard 作用域收进块内，等待重绑发布 await 前出锁。
    let spawned_again = {
        let mut second_slot = crate::remote::SERVER_HANDLE.lock().unwrap();
        assert!(second_slot.is_none(), "第一轮停服后全局句柄槽必须为空");
        crate::remote::start_server_core(
            &mut second_slot,
            move || Ok(("127.0.0.1".to_string(), actual_port)),
            || panic!("loopback 绑定不得读取 public ack"),
            move |bind, port| {
                let token = Arc::new(std::sync::atomic::AtomicU64::new(0));
                let reserved = Arc::new(std::sync::atomic::AtomicU64::new(second_reserved));
                let plugin_paths = paths_for_second.clone();
                let plugin_input = input_for_second.clone();
                let task_hub = Arc::clone(&hub_for_second);
                let task = tauri::async_runtime::spawn(crate::remote::run_server_task(
                    bind,
                    port,
                    Arc::clone(&hub_for_second),
                    state_for_second,
                    true,
                    move || {
                        let task_hub = Arc::clone(&task_hub);
                        Box::pin(async move {
                            task_hub
                                .start_bridge_with(plugin_paths, plugin_input, lifecycle_fact())
                                .await
                        })
                            as std::pin::Pin<
                                Box<dyn std::future::Future<Output = Result<(), String>> + Send>,
                            >
                    },
                    move |actual_port| {
                        *port_for_second_spawn
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) = actual_port;
                    },
                    Arc::new(|_| {}),
                    |_| {},
                    Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    Arc::clone(&token),
                    Arc::clone(&reserved),
                ));
                (task, token, reserved)
            },
        )
        .expect("同端口重绑必须能启动第二轮")
    };
    assert!(spawned_again, "重绑必须实际 spawn");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if hub.listener_token_for_tests() != 0 && hub.bridge_runtime().is_some() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "同端口重绑未在 10s 内完成（token={} bridge={}）",
            hub.listener_token_for_tests(),
            hub.bridge_runtime().is_some()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        *port_for_second.lock().unwrap(),
        actual_port,
        "重绑必须落在记录下来的同一端口"
    );

    // 再用同一生产入口停一次，确认新监听与新桥同样被完整回收。
    let handle = crate::remote::SERVER_HANDLE.lock().unwrap().take();
    crate::remote::stop_server_with_async(state.as_ref(), Some(handle), false, || {})
        .await
        .expect("第二轮停服同样必须确认释放");
    assert!(crate::remote::SERVER_HANDLE.lock().unwrap().is_none());
    assert_eq!(hub.listener_token_for_tests(), 0);
    assert!(hub.bridge_runtime().is_none());
    let _ = endpoint;
}

/// **Task 4**：三轮「关闭 → 重开」在同一隔离 Hub 上连续通过。
///
/// 每一轮都必须：令牌撤销 → 真实释放 → 新监听发布新令牌 → 新桥属于新代际。
/// 手工清 HTTP 标记不算；这里全程走生产入口（reserve → bind → activate → stop）。
#[tokio::test]
async fn windows_three_rounds_of_close_and_reopen_stay_consistent() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, paths, input) = lifecycle_hub(&temp);
    let hub = Arc::new(hub);

    let mut previous_token = 0u64;
    let mut previous_epoch = 0u64;
    for round in 1..=3u32 {
        // 开：新监听（新令牌）→ 新代际 → 新桥。
        let token = hub.reserve_listener_token_for_tests();
        assert_ne!(token, 0, "第 {round} 轮必须能预留令牌");
        assert!(
            token > previous_token,
            "listener token must increase monotonically (round {round})"
        );
        hub.bind_http_listener_for_tests("127.0.0.1", 0, token)
            .await
            .unwrap_or_else(|error| panic!("round {round} listener must bind: {error}"));
        assert_eq!(
            hub.listener_token_for_tests(),
            token,
            "第 {round} 轮绑定后令牌必须已发布"
        );
        let epoch = hub.bridge_epoch();
        hub.set_bridge_desired(true);
        hub.start_bridge_with(paths.clone(), input.clone(), lifecycle_fact())
            .await
            .unwrap_or_else(|error| panic!("round {round} bridge must start: {error}"));
        assert!(
            hub.bridge_runtime().is_some(),
            "round {round} must have a published bridge"
        );
        assert!(
            epoch == 0 || epoch != previous_epoch,
            "第 {round} 轮代际必须与上一轮不同：{previous_epoch} -> {epoch}"
        );

        // 关：按**本监听令牌**撤销并等待真实释放。
        let stop = crate::remote::bridge_stop_for_tests(Arc::clone(&hub), token);
        stop.run()
            .await
            .unwrap_or_else(|error| panic!("round {round} drain must confirm release: {error}"));
        assert_eq!(
            hub.listener_token_for_tests(),
            0,
            "第 {round} 轮停服后令牌必须撤销"
        );
        assert!(
            hub.bridge_runtime().is_none(),
            "第 {round} 轮停服后不得残留 runtime"
        );
        assert!(
            !hub.bridge_desired(),
            "第 {round} 轮停服后期望态必须为 false"
        );

        previous_token = token;
        previous_epoch = hub.bridge_epoch();
    }

    // 三轮之后仍然是干净停机态，可以再起一轮（证明没有被前几轮污染）。
    let token = hub.reserve_listener_token_for_tests();
    hub.bind_http_listener_for_tests("127.0.0.1", 0, token)
        .await
        .expect("第四轮监听必须仍能绑定");
    hub.set_bridge_desired(true);
    hub.start_bridge_with(paths, input, lifecycle_fact())
        .await
        .expect("第四轮桥必须仍能启动");
    hub.stop_bridge().await;
}

/// **6B/6C 联动**：生产关闭路径必须真的回收旧桥（含在线 peer），之后才允许重绑。
///
/// 这是评审点的核心缺口：正常关闭先 `set_bridge_desired(false)` 推进代际，再按
/// **新**代际停机。旧桥带着 `epoch < 新代际` 躺在槽里——如果停机只认 `== epoch`，
/// 就会「推进代际但永不回收旧桥」，旧 peer 句柄常驻、重绑失败。
///
/// 本用例走 Hub 层生产入口（不是手工构造 runtime），断言：
/// 1. 关闭后槽内不再持有该 runtime（归属已摘除）；
/// 2. 同一 Hub 上再次开启能拿到**新**代际并成功重绑一次（无重试）。
#[tokio::test]
async fn windows_production_close_reclaims_old_bridge_then_rebinds_once() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, paths, input) = lifecycle_hub(&temp);
    bind_isolated_listener(&hub).await;
    let hub = Arc::new(hub);

    // 首次启动：经生产入口起桥，拿到本代 runtime。
    let first_epoch = hub.set_bridge_desired(true);
    hub.start_bridge_with(paths.clone(), input.clone(), lifecycle_fact())
        .await
        .expect("首轮桥必须启动");
    let first_runtime = hub.bridge_runtime().expect("首轮必须有已发布 runtime");
    assert!(
        hub.bridge_runtime_is_epoch_for_tests(&first_runtime, first_epoch),
        "首轮 runtime 必须属于首轮代际"
    );

    // 生产关闭路径：先推进代际，再按**新**代际停机（这就是真实调用序列）。
    let close_epoch = hub.set_bridge_desired(false);
    assert!(close_epoch > first_epoch, "关闭必须推进代际");
    hub.stop_bridge_at(close_epoch).await;

    // 关键断言：旧 runtime 必须已被摘除回收（不是「推进了代际但留着旧桥」）。
    assert!(
        hub.bridge_runtime().is_none(),
        "生产关闭后槽内不得残留旧 runtime（否则旧 peer 永不释放）"
    );
    assert!(!hub.bridge_desired(), "关闭后期望态必须为 false");

    // 再次开启：必须拿到新代际并成功重绑一次（单次，不重试）。
    let reopen_epoch = hub.set_bridge_desired(true);
    assert!(reopen_epoch > close_epoch, "重开必须再推进代际");
    hub.start_bridge_with(paths, input, lifecycle_fact())
        .await
        .expect("关闭后重开必须能重绑同一私有管道（单次尝试）");
    let second_runtime = hub.bridge_runtime().expect("重开后必须有新 runtime");
    assert!(
        !Arc::ptr_eq(&second_runtime, &first_runtime),
        "重开必须是新的 runtime 实例"
    );
    assert!(
        hub.bridge_runtime_is_epoch_for_tests(&second_runtime, reopen_epoch),
        "重开 runtime 必须属于新代际"
    );

    hub.stop_bridge().await;
}

// ============================================================
// G1/G2：隔离生产 bind 的预占令牌、guard 与换代清理
// ============================================================

/// 预留 HTTP 令牌后故意推进桥启停代际，使令牌与代际分叉。
///
/// 生产 reload 会让 `bridge_epoch()` 领先于 bind 前预占的令牌；bind 的返回值必须
/// 仍是那个令牌，不能拿代际冒充。不靠固定 sleep，只靠确定性的代际推进。
fn reserve_with_diverged_generation(hub: &NativeHub) -> u64 {
    let token = hub.reserve_listener_token_for_tests();
    assert!(token != 0, "生产入口必须能预留监听令牌");
    let _ = hub.set_bridge_desired(true);
    let _ = hub.set_bridge_desired(true);
    assert_ne!(
        hub.bridge_epoch(),
        token,
        "前置：桥启停代际必须与预占令牌分叉"
    );
    token
}

/// 生产隔离 bind 的返回值是 spawn 前预占的 HTTP 令牌，不是推进后的桥启停代际。
#[tokio::test]
async fn windows_bridge_bind_returns_reserved_http_token_when_generation_diverges() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, _paths, _input) = lifecycle_hub(&temp);
    let token = reserve_with_diverged_generation(&hub);

    let (_listener, bound) =
        crate::remote::server::bind_listener_for_tests("127.0.0.1", 0, &hub, token)
            .await
            .expect("隔离回环 bind 必须成功");

    assert_eq!(
        bound, token,
        "bind 必须返回 spawn 前预占的 HTTP 令牌，而不是桥启停代际"
    );
    assert_eq!(
        hub.listener_token_for_tests(),
        0,
        "真实 bind 不得在终验发布前公开监听令牌"
    );
}

/// 合法令牌通过 guard 时，guard 只核对当前令牌，不得二次激活把它换成代际值。
#[tokio::test]
async fn windows_bridge_http_guard_accepts_bound_token_without_republishing() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, _paths, _input) = lifecycle_hub(&temp);
    let hub = Arc::new(hub);
    let token = reserve_with_diverged_generation(&hub);

    hub.bind_http_listener_for_tests("127.0.0.1", 0, token)
        .await
        .expect("隔离回环必须真实 bind 并发布");
    let _listener = hub.take_http_listener_for_tests();

    let guard = crate::remote::server::HttpBoundGuard::new(Arc::clone(&hub), token)
        .activate()
        .expect("bind 返回的合法令牌必须通过 guard");

    assert_eq!(
        hub.listener_token_for_tests(),
        token,
        "guard 只核对当前令牌，不得再次激活把在线令牌替换成桥代际"
    );
    drop(guard);
}

/// 关闭后重开：每一轮 bind 都返回本轮预占令牌，旧令牌不再在线。
#[tokio::test]
async fn windows_bridge_close_reopen_bind_publishes_each_reserved_token() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, _paths, _input) = lifecycle_hub(&temp);

    let first = reserve_with_diverged_generation(&hub);
    hub.bind_http_listener_for_tests("127.0.0.1", 0, first)
        .await
        .expect("首轮隔离 bind 和发布必须成功");
    let first_listener = hub.take_http_listener_for_tests();
    assert_eq!(hub.listener_token_for_tests(), first);

    hub.revoke_listener_token_for_tests(first);
    assert_eq!(
        hub.listener_token_for_tests(),
        0,
        "关闭后旧令牌必须不再在线"
    );
    drop(first_listener);

    let second = reserve_with_diverged_generation(&hub);
    assert!(second > first, "重开必须预留新令牌");
    hub.bind_http_listener_for_tests("127.0.0.1", 0, second)
        .await
        .expect("重开隔离 bind 和发布必须成功");
    let _second_listener = hub.take_http_listener_for_tests();
    assert_ne!(second, first, "重开不得复用上一轮令牌");
    assert_eq!(
        hub.listener_token_for_tests(),
        second,
        "重开后在线监听必须是新令牌"
    );
}

/// 清理必须按令牌判定：旧代际值不得清掉当前令牌的在线监听。
#[tokio::test]
async fn windows_bridge_stale_generation_clear_does_not_clear_new_listener_token() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, _paths, _input) = lifecycle_hub(&temp);
    let token = reserve_with_diverged_generation(&hub);

    hub.bind_http_listener_for_tests("127.0.0.1", 0, token)
        .await
        .expect("隔离 bind 和发布必须成功");
    let _listener = hub.take_http_listener_for_tests();
    let stale_generation = hub.bridge_listener_epoch();
    assert_ne!(
        stale_generation, token,
        "前置：桥代际必须与当前监听令牌不同"
    );

    hub.clear_http_bound(stale_generation);

    assert_eq!(
        hub.listener_token_for_tests(),
        token,
        "按旧代际清理不得抹掉当前预占令牌的在线监听"
    );
}

/// 旧监听的 guard 退出只清自己的令牌，不能清掉新监听。
#[tokio::test]
async fn windows_bridge_old_guard_exit_does_not_clear_new_listener_token() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, _paths, _input) = lifecycle_hub(&temp);
    let hub = Arc::new(hub);

    let first = reserve_with_diverged_generation(&hub);
    hub.bind_http_listener_for_tests("127.0.0.1", 0, first)
        .await
        .expect("首轮隔离 bind 和发布必须成功");
    let first_listener = hub.take_http_listener_for_tests();
    let first_guard = crate::remote::server::HttpBoundGuard::new(Arc::clone(&hub), first)
        .activate()
        .expect("首轮合法令牌必须通过 guard");
    hub.revoke_listener_token_for_tests(first);
    drop(first_listener);

    let second = reserve_with_diverged_generation(&hub);
    hub.bind_http_listener_for_tests("127.0.0.1", 0, second)
        .await
        .expect("重开隔离 bind 和发布必须成功");
    let _second_listener = hub.take_http_listener_for_tests();
    let _second_guard = crate::remote::server::HttpBoundGuard::new(Arc::clone(&hub), second)
        .activate()
        .expect("重开合法令牌必须通过 guard");

    drop(first_guard);

    assert_eq!(
        hub.listener_token_for_tests(),
        second,
        "旧 guard 退出不得清掉新监听令牌"
    );
}

// ============================================================
// bind 启动失败的并发收尾：旧失败只空转，最新失败才收尾
// ============================================================

/// 旧预留 T1 的 bind 迟到失败，不得撤销已发布监听 T2 的期望态或桥。
///
/// 生产交错：远控重开时 T1 的任务卡在 bind，停止方撤销 T1 后新任务预留 T2、
/// 完成 bind 并发布桥；随后 T1 的 bind 才返回失败。失败的 T1 既不是最新预留、
/// 也不是在线监听，失败收尾必须完全空转。
#[tokio::test]
async fn windows_http_bind_stale_failure_keeps_published_listener_and_bridge() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, paths, input) = lifecycle_hub(&temp);
    let hub = Arc::new(hub);

    let stale = hub.reserve_listener_token_for_tests();
    let current = hub.reserve_listener_token_for_tests();
    assert!(current > stale, "前置：新预留必须比旧预留更新");
    hub.bind_http_listener_for_tests("127.0.0.1", 0, current)
        .await
        .expect("新预留必须能完成隔离 bind");
    hub.start_bridge_with(paths, input, lifecycle_fact())
        .await
        .expect("已发布监听必须能起桥");
    let published_epoch = hub.bridge_epoch();
    let runtime = hub.bridge_runtime().expect("前置：桥必须已发布");
    assert!(hub.bridge_desired(), "前置：发布监听后 desired 必须为 true");

    assert_eq!(
        hub.fail_http_bind_launch(stale),
        None,
        "旧预留失败不得收尾已发布监听"
    );

    assert!(hub.bridge_desired(), "旧失败不得撤销新监听的 desired");
    assert_eq!(
        hub.listener_token_for_tests(),
        current,
        "在线监听必须仍是新预留令牌"
    );
    assert_eq!(
        hub.bridge_epoch(),
        published_epoch,
        "旧失败不得推进桥启停代际"
    );
    assert!(
        hub.bridge_runtime_is_epoch_for_tests(&runtime, published_epoch),
        "已发布的桥必须原样保留"
    );

    let stop_epoch = hub.set_bridge_desired(false);
    hub.stop_bridge_at(stop_epoch).await;
}

/// 新预留 T2 尚未发布时，旧 T1 的失败不得抢先收尾：desired 与代际都不能动，
/// 且 T2 之后仍能正常完成 bind 发布。
#[tokio::test]
async fn windows_http_bind_stale_failure_does_not_preempt_newer_reservation() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, _paths, _input) = lifecycle_hub(&temp);
    let hub = Arc::new(hub);

    let stale = hub.reserve_listener_token_for_tests();
    let newer = hub.reserve_listener_token_for_tests();
    let generation_before = hub.bridge_epoch();
    assert!(hub.bridge_desired(), "前置：Hub 初始期望态为 true");

    assert_eq!(
        hub.fail_http_bind_launch(stale),
        None,
        "存在更新的未发布预留时，旧失败必须空转"
    );

    assert!(hub.bridge_desired(), "旧失败不得撤销新预留的 desired");
    assert_eq!(
        hub.bridge_epoch(),
        generation_before,
        "旧失败不得推进启停代际"
    );
    assert_eq!(hub.bridge_listener_epoch(), 0, "旧失败不得伪造在线监听");

    hub.bind_http_listener_for_tests("127.0.0.1", 0, newer)
        .await
        .expect("新预留的 bind 不得被旧失败抢收尾");
    assert_eq!(
        hub.listener_token_for_tests(),
        newer,
        "新预留必须仍能发布为在线监听"
    );
    assert!(hub.bridge_desired(), "新预留发布后 desired 必须保持 true");

    let stop_epoch = hub.set_bridge_desired(false);
    hub.stop_bridge_at(stop_epoch).await;
}

/// 最新预留的 bind 失败且没有在线监听时，失败方必须撤销 desired 并只推进
/// 一次代际；同一失败重放不得再次收尾，也不得伪造在线监听或桥。
#[tokio::test]
async fn windows_http_bind_latest_failure_revokes_desired_once_without_listener() {
    let temp = tempfile::tempdir().expect("temp");
    let (hub, _paths, _input) = lifecycle_hub(&temp);
    let hub = Arc::new(hub);

    let reserved = hub.reserve_listener_token_for_tests();
    assert!(hub.bridge_desired(), "前置：Hub 初始期望态为 true");
    let generation_before = hub.bridge_epoch();

    let failed_epoch = hub
        .fail_http_bind_launch(reserved)
        .expect("最新预留且无在线监听时必须允许失败收尾");

    assert_eq!(
        failed_epoch,
        generation_before + 1,
        "失败收尾必须推进且只推进一代"
    );
    assert!(!hub.bridge_desired(), "失败收尾必须撤销 desired");
    assert_eq!(hub.bridge_epoch(), failed_epoch);
    assert_eq!(hub.bridge_listener_epoch(), 0, "失败不得伪造在线监听");
    assert!(hub.bridge_runtime().is_none(), "失败不得留下桥 runtime");

    assert_eq!(
        hub.fail_http_bind_launch(reserved),
        None,
        "同一失败重放不得再次收尾"
    );
    assert_eq!(hub.bridge_epoch(), failed_epoch, "重放不得再推进代际");
}
