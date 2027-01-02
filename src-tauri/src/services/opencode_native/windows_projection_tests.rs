// Windows 双源投影槽位测试：直接构造 Source 和 Snapshot，不连接实际服务。
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::*;

const WINDOW_BOOT: &str = "boot-fixture";
const PORT_A: u16 = 49_101;
const PORT_B: u16 = 49_102;

/// 惰性 hub：不发现、不连 HTTP；slot 测试只走状态机与共享发布。
fn isolated_hub() -> NativeHub {
    NativeHub::with_sources(
        DeviceStore::memory(),
        DiscoveryInput {
            state_file: PathBuf::from("unused-windows-slot-state.json"),
            home: PathBuf::from("unused-windows-slot-home"),
        },
        Arc::new(|_| None),
        None,
        None,
    )
}

fn runtime(tag: &str, pid: u32, started_at_ms: i64) -> RuntimeKey {
    RuntimeKey {
        service_id: format!("windows-slot-{tag}"),
        pid,
        started_at_ms,
    }
}

/// 真实 `NativeClient::new` 只校验回环端点，不建立连接。
fn source(runtime: RuntimeKey, port: u16) -> Arc<Source> {
    let descriptor = ServiceDescriptor {
        runtime,
        endpoint: reqwest::Url::parse(&format!("http://127.0.0.1:{port}")).expect("loopback"),
        password: "slot-test-credential".to_string(),
        version: "2.4.1".to_string(),
        explicit: true,
    };
    let client = Arc::new(NativeClient::new(descriptor.clone()).expect("no-IO client"));
    Arc::new(Source {
        descriptor,
        client,
        capabilities: BTreeMap::new(),
        forms_readable: false,
        permissions_readable: false,
        contract_attachments: false,
        contract_steer: false,
        contract_sha256: String::new(),
    })
}

/// 已登记服务（非 explicit）的读取来源：能力表取自真实契约夹具，允许 REST/表单/SSE
/// 补读全部走生产读取分支。端点只校验回环，不建立连接。
fn registered_source(port: u16, password: &str, version: &str) -> Arc<Source> {
    let descriptor = ServiceDescriptor {
        runtime: registered_runtime(),
        endpoint: reqwest::Url::parse(&format!("http://127.0.0.1:{port}")).expect("loopback"),
        password: password.to_string(),
        version: version.to_string(),
        explicit: false,
    };
    #[cfg(windows)]
    let client = Arc::new(
        NativeClient::new_windows_at(
            descriptor.clone(),
            crate::services::opencode_native::windows_target::VerifiedPeer {
                address: ([127, 0, 0, 1], port).into(),
                pid: registered_pid(),
                creation: crate::services::opencode_native::windows_target::process_creation(
                    registered_pid(),
                )
                .expect("读取测试监听进程的真实创建时间"),
            },
        )
        .expect("已核验的回环 client"),
    );
    #[cfg(not(windows))]
    let client = Arc::new(NativeClient::new(descriptor.clone()).expect("no-IO client"));
    let openapi: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(format!(
            "{}/tests/fixtures/opencode-native/openapi.contract.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("读取 OpenAPI 契约夹具"),
    )
    .expect("OpenAPI 契约夹具必须是合法 JSON");
    let op_contract =
        crate::services::opencode_native::contract::operation::evaluate_operation_contract(
            &openapi,
        );
    Arc::new(Source {
        descriptor,
        client,
        capabilities: evaluate_contract(&openapi),
        forms_readable: op_contract.forms_readable,
        permissions_readable: op_contract.permissions_readable,
        contract_attachments: op_contract.attachments,
        contract_steer: op_contract.steer,
        contract_sha256: crate::services::opencode_native::client::contract_sha256(&openapi),
    })
}

fn registered_pid() -> u32 {
    #[cfg(windows)]
    {
        std::process::id()
    }
    #[cfg(not(windows))]
    {
        PID
    }
}

fn registered_runtime() -> RuntimeKey {
    RuntimeKey {
        service_id: SERVICE_ID.to_string(),
        pid: registered_pid(),
        started_at_ms: STARTED_AT_MS,
    }
}

/// 与生产登记文件同形；同一 `id/pid/url` 只改凭据或版本，用于模拟同目标换代。
fn write_registered_descriptor(state_file: &Path, port: u16, password: &str, version: &str) {
    if let Some(parent) = state_file.parent() {
        std::fs::create_dir_all(parent).expect("create temporary registration directory");
    }
    let body = serde_json::json!({
        "id": SERVICE_ID,
        "version": version,
        "url": format!("http://127.0.0.1:{port}"),
        "pid": registered_pid(),
        "password": password,
    });
    std::fs::write(state_file, body.to_string()).expect("写临时登记文件");
}

fn hub_with_registration(fixture: &Fixture) -> Arc<NativeHub> {
    Arc::new(NativeHub::with_sources(
        DeviceStore::memory(),
        DiscoveryInput {
            state_file: fixture.state_file.clone(),
            home: fixture.home.clone(),
        },
        // 夹具必须让登记 pid 的启动时间可核验：恒 None 会让 discover 永远失败，
        // 使“换代后才拒绝”的用例变成“无论换代与否都拒绝”的假绿。
        Arc::new(|pid: u32| (pid == registered_pid()).then_some(STARTED_AT_MS)),
        None,
        None,
    ))
}

fn window(session_id: &str, pid: u32, started_at_ms: i64) -> WindowsWindowKey {
    WindowsWindowKey {
        session_id: session_id.to_string(),
        pid,
        started_at_ms,
        boot: WINDOW_BOOT.to_string(),
    }
}

/// 最小完整快照：槽隔离只比较正文、token 与修订，其余字段给确定性空值。
fn snapshot(
    hub: &NativeHub,
    source: &Arc<Source>,
    card: &Session,
    window: &WindowsWindowKey,
    text: &str,
) -> Snapshot {
    let target = NativeTarget {
        runtime: source.descriptor.runtime.clone(),
        session_id: window.session_id.clone(),
        directory: Path::new(&card.project_path)
            .canonicalize()
            .expect("fixture 项目目录"),
    };
    let binding_token = hub.inner.binding_token(&target);
    Snapshot {
        native_busy: None,
        native_idle: None,
        native_agent: None,
        source_client: Arc::clone(&source.client),
        #[cfg(windows)]
        native_title: None,
        #[cfg(windows)]
        native_updated_at_ms: None,
        #[cfg(windows)]
        summary_state: crate::adapter::opencode::OpenCodeSummaryState::Text,
        message_ids: BTreeMap::new(),
        tool_call_ids: BTreeMap::new(),
        question_answers: BTreeMap::new(),
        session: card.clone(),
        target,
        capabilities: BTreeMap::new(),
        contract_attachments: true,
        contract_steer: true,
        contract_sha256: String::new(),
        #[cfg(windows)]
        local_queue_admission: None,
        messages: vec![assistant_text(text, Some(1))],
        files: BTreeMap::new(),
        complete: true,
        partial_reason: None,
        pending: Vec::new(),
        pending_unavailable: None,
        forms_unavailable: None,
        permissions_unavailable: None,
        messages_unavailable: None,
        inbox_unavailable: None,
        agents_unavailable: None,
        inbox: Vec::new(),
        runtime_state: "idle".to_string(),
        service_url: source.descriptor.endpoint.to_string(),
        permission_rules: Vec::new(),
        permission_rules_known: true,
        model: None,
        binding_token,
    }
}

#[cfg(windows)]
fn display_window(pid: u32) -> crate::monitor::opencode_observation::WindowsOpened {
    crate::monitor::opencode_observation::WindowsOpened {
        session_id: "ses_display_fixture".into(),
        directory: None,
        identity: "opaque-fixture".into(),
        pid,
        process_creation: 123_456,
        boot: Some(WINDOW_BOOT.into()),
    }
}

#[cfg(windows)]
#[test]
fn display_metadata_is_unknown_without_published_binding() {
    let hub = isolated_hub();
    assert!(hub
        .windows_bound_display_metadata(&display_window(27_001))
        .is_none());
}

#[cfg(windows)]
#[test]
fn native_display_metadata_changes_advance_snapshot_revision() {
    let fixture = fixture();
    let hub = isolated_hub();
    let epoch = hub.inner.epoch();
    let runtime = runtime("display-revision", 18_001, 1_700_000_000_000);
    let source = source(runtime.clone(), PORT_A);
    let window = window(&fixture.card.id, 27_001, 1_700_000_200_000);
    let (_, source_revision) = hub
        .inner
        .install_windows_source(Arc::clone(&source), epoch, None)
        .expect("安装来源");
    let publish = |title: &str, updated: i64| {
        let mut value = snapshot(&hub, &source, &fixture.card, &window, "正文不变");
        value.native_title = Some(title.to_owned());
        value.native_updated_at_ms = Some(updated);
        hub.inner
            .commit_windows(
                &runtime,
                &window,
                source_revision,
                value,
                epoch,
                false,
                false,
            )
            .expect("发布快照")
    };
    let first = publish("标题 A", 1000);
    let unchanged = publish("标题 A", 1000);
    assert_eq!(unchanged.revision, first.revision);
    let renamed = publish("标题 B", 1000);
    assert!(renamed.revision > unchanged.revision, "标题变化必须发布");
    let updated = publish("标题 B", 2000);
    assert!(
        updated.revision > renamed.revision,
        "原生更新时间变化必须发布"
    );
}

#[test]
fn distinct_runtime_slots_keep_same_raw_session_projection_independent() {
    let fixture = fixture();
    let hub = isolated_hub();
    let epoch = hub.inner.epoch();
    let session_id = fixture.card.id.clone();

    let runtime_a = runtime("a", 18_001, 1_700_000_000_000);
    let runtime_b = runtime("b", 18_002, 1_700_000_100_000);
    let source_a = source(runtime_a.clone(), PORT_A);
    let source_b = source(runtime_b.clone(), PORT_B);
    // 同一 raw session id，仅窗口实例不同；隔离依据必须是 RuntimeKey 槽。
    let window_a = window(&session_id, 27_001, 1_700_000_200_000);
    let window_b = window(&session_id, 27_002, 1_700_000_300_000);

    let (installed_a, revision_a) = hub
        .inner
        .install_windows_source(Arc::clone(&source_a), epoch, None)
        .expect("安装 A 槽");
    let (installed_b, revision_b) = hub
        .inner
        .install_windows_source(Arc::clone(&source_b), epoch, None)
        .expect("安装 B 槽");
    assert_eq!(installed_a.descriptor.runtime, runtime_a);
    assert_eq!(installed_b.descriptor.runtime, runtime_b);

    let view_a = hub
        .inner
        .commit_windows(
            &runtime_a,
            &window_a,
            revision_a,
            snapshot(&hub, &source_a, &fixture.card, &window_a, "服务 A 的正文"),
            epoch,
            false,
            false,
        )
        .expect("发布 A");
    let view_b = hub
        .inner
        .commit_windows(
            &runtime_b,
            &window_b,
            revision_b,
            snapshot(&hub, &source_b, &fixture.card, &window_b, "服务 B 的正文"),
            epoch,
            false,
            false,
        )
        .expect("发布 B");

    assert_ne!(
        view_a.binding_token, view_b.binding_token,
        "同一 raw session id 的两个 RuntimeKey 槽必须产出不同 token"
    );
    assert!(
        view_a.messages[0].content.contains("服务 A"),
        "A 槽必须保留 A 的正文"
    );
    assert!(
        view_b.messages[0].content.contains("服务 B"),
        "B 槽必须保留 B 的正文"
    );

    // 未变快照重提：若两个槽共享一个 entry，B 的发布会把 A 覆盖并推高修订。
    let republished_a = hub
        .inner
        .commit_windows(
            &runtime_a,
            &window_a,
            revision_a,
            snapshot(&hub, &source_a, &fixture.card, &window_a, "服务 A 的正文"),
            epoch,
            false,
            false,
        )
        .expect("重提 A");
    assert_eq!(
        republished_a.revision, view_a.revision,
        "B 的发布不得推高 A 槽 revision"
    );
    assert!(republished_a.messages[0].content.contains("服务 A"));

    let republished_b = hub
        .inner
        .commit_windows(
            &runtime_b,
            &window_b,
            revision_b,
            snapshot(&hub, &source_b, &fixture.card, &window_b, "服务 B 的正文"),
            epoch,
            false,
            false,
        )
        .expect("重提 B");
    assert_eq!(
        republished_b.revision, view_b.revision,
        "A 的发布不得推高 B 槽 revision"
    );
    assert!(republished_b.messages[0].content.contains("服务 B"));
}

#[test]
fn releasing_one_runtime_slot_rejects_only_its_stale_commit_and_keeps_other_live() {
    let fixture = fixture();
    let hub = isolated_hub();
    let epoch = hub.inner.epoch();
    let session_id = fixture.card.id.clone();

    let runtime_a = runtime("a", 18_101, 1_700_001_000_000);
    let runtime_b = runtime("b", 18_102, 1_700_001_100_000);
    let source_a = source(runtime_a.clone(), PORT_A);
    let source_b = source(runtime_b.clone(), PORT_B);
    let window_a = window(&session_id, 27_101, 1_700_001_200_000);
    let window_b = window(&session_id, 27_102, 1_700_001_300_000);

    let (_, revision_a) = hub
        .inner
        .install_windows_source(Arc::clone(&source_a), epoch, None)
        .expect("安装 A 槽");
    let (_, revision_b) = hub
        .inner
        .install_windows_source(Arc::clone(&source_b), epoch, None)
        .expect("安装 B 槽");
    let view_a = hub
        .inner
        .commit_windows(
            &runtime_a,
            &window_a,
            revision_a,
            snapshot(&hub, &source_a, &fixture.card, &window_a, "服务 A 的正文"),
            epoch,
            false,
            false,
        )
        .expect("发布 A");
    let view_b = hub
        .inner
        .commit_windows(
            &runtime_b,
            &window_b,
            revision_b,
            snapshot(&hub, &source_b, &fixture.card, &window_b, "服务 B 的正文"),
            epoch,
            false,
            false,
        )
        .expect("发布 B");

    assert!(
        !hub.inner
            .release_windows_source(&runtime_a, &source_b.client, epoch),
        "拿另一个槽的 client 不得释放 A 槽"
    );
    assert!(
        hub.inner
            .release_windows_source(&runtime_a, &source_a.client, epoch),
        "A 槽释放成功"
    );

    let stale_a = hub
        .inner
        .commit_windows(
            &runtime_a,
            &window_a,
            revision_a,
            snapshot(&hub, &source_a, &fixture.card, &window_a, "服务 A 的正文"),
            epoch,
            false,
            false,
        )
        .expect_err("A 槽释放后旧快照不得发布");
    assert_eq!(
        stale_a.code,
        codes::OC_GENERATION_MISMATCH,
        "释放后的旧槽提交必须是代际失配"
    );

    let live_b = hub
        .inner
        .commit_windows(
            &runtime_b,
            &window_b,
            revision_b,
            snapshot(&hub, &source_b, &fixture.card, &window_b, "服务 B 的正文"),
            epoch,
            false,
            false,
        )
        .expect("B 槽必须独立存活");
    assert_eq!(
        live_b.revision, view_b.revision,
        "B 槽修订不得被 A 释放影响"
    );
    assert!(live_b.messages[0].content.contains("服务 B"));

    assert!(
        hub.inner
            .release_windows_source(&runtime_b, &source_b.client, epoch),
        "B 槽可独立关闭"
    );
    let stale_b = hub
        .inner
        .commit_windows(
            &runtime_b,
            &window_b,
            revision_b,
            snapshot(&hub, &source_b, &fixture.card, &window_b, "服务 B 的正文"),
            epoch,
            false,
            false,
        )
        .expect_err("B 槽独立关闭后旧快照不得发布");
    assert_eq!(stale_b.code, codes::OC_GENERATION_MISMATCH);
    assert!(
        !hub.inner
            .release_windows_source(&runtime_b, &source_b.client, epoch),
        "重复释放必须幂等返回 false"
    );
    // A 的旧 token 从未借用 B 的存活：两个 view 的 token 不同已在上一个用例锁定。
    assert_ne!(view_a.binding_token, view_b.binding_token);
}

#[test]
fn replacing_same_runtime_client_revision_rejects_only_its_stale_commit() {
    let fixture = fixture();
    let hub = isolated_hub();
    let epoch = hub.inner.epoch();
    let session_id = fixture.card.id.clone();

    let runtime_a = runtime("a", 18_201, 1_700_002_000_000);
    let runtime_b = runtime("b", 18_202, 1_700_002_100_000);
    let source_a1 = source(runtime_a.clone(), PORT_A);
    let source_b = source(runtime_b.clone(), PORT_B);
    let window_a = window(&session_id, 27_201, 1_700_002_200_000);
    let window_b = window(&session_id, 27_202, 1_700_002_300_000);

    let (_, revision_a1) = hub
        .inner
        .install_windows_source(Arc::clone(&source_a1), epoch, None)
        .expect("安装 A1 槽");
    let (_, revision_b) = hub
        .inner
        .install_windows_source(Arc::clone(&source_b), epoch, None)
        .expect("安装 B 槽");
    let _view_a1 = hub
        .inner
        .commit_windows(
            &runtime_a,
            &window_a,
            revision_a1,
            snapshot(
                &hub,
                &source_a1,
                &fixture.card,
                &window_a,
                "服务 A 的旧正文",
            ),
            epoch,
            false,
            false,
        )
        .expect("发布 A1");
    let view_b = hub
        .inner
        .commit_windows(
            &runtime_b,
            &window_b,
            revision_b,
            snapshot(&hub, &source_b, &fixture.card, &window_b, "服务 B 的正文"),
            epoch,
            false,
            false,
        )
        .expect("发布 B");

    // 同 RuntimeKey、同端点、新连接对象：只有 client 修订能区分迟到结果。
    source_a1.client.invalidate();
    let source_a2 = source(runtime_a.clone(), PORT_A);
    let (installed_a2, revision_a2) = hub
        .inner
        .install_windows_source(Arc::clone(&source_a2), epoch, Some(revision_a1))
        .expect("同 RuntimeKey 换 client");
    assert_eq!(installed_a2.descriptor.runtime, runtime_a);
    assert_ne!(revision_a2, revision_a1, "同槽新 client 必须产生新来源修订");

    let stale_a1 = hub
        .inner
        .commit_windows(
            &runtime_a,
            &window_a,
            revision_a1,
            snapshot(
                &hub,
                &source_a1,
                &fixture.card,
                &window_a,
                "服务 A 的旧正文",
            ),
            epoch,
            false,
            false,
        )
        .expect_err("A1 旧 client 的迟到快照不得发布");
    assert_eq!(
        stale_a1.code,
        codes::OC_GENERATION_MISMATCH,
        "client 换代后的旧提交必须是代际失配"
    );

    let live_b = hub
        .inner
        .commit_windows(
            &runtime_b,
            &window_b,
            revision_b,
            snapshot(&hub, &source_b, &fixture.card, &window_b, "服务 B 的正文"),
            epoch,
            false,
            false,
        )
        .expect("B 槽不得被 A 的 client 换代影响");
    assert_eq!(live_b.revision, view_b.revision);
    assert!(live_b.messages[0].content.contains("服务 B"));

    let fresh_a2 = hub
        .inner
        .commit_windows(
            &runtime_a,
            &window_a,
            revision_a2,
            snapshot(
                &hub,
                &source_a2,
                &fixture.card,
                &window_a,
                "服务 A 的新正文",
            ),
            epoch,
            false,
            false,
        )
        .expect("A2 新 client 发布成功");
    assert!(fresh_a2.messages[0].content.contains("服务 A 的新正文"));

    let stale_after_fresh = hub
        .inner
        .commit_windows(
            &runtime_a,
            &window_a,
            revision_a1,
            snapshot(
                &hub,
                &source_a1,
                &fixture.card,
                &window_a,
                "服务 A 的旧正文",
            ),
            epoch,
            false,
            false,
        )
        .expect_err("A2 发布后 A1 旧快照仍不得发布");
    assert_eq!(stale_after_fresh.code, codes::OC_GENERATION_MISMATCH);

    // 旧 client 的释放不能摘掉同 RuntimeKey 的新 client 槽。
    assert!(
        !hub.inner
            .release_windows_source(&runtime_a, &source_a1.client, epoch),
        "旧 client 不得释放已换代的 A 槽"
    );
    let still_a2 = hub
        .inner
        .commit_windows(
            &runtime_a,
            &window_a,
            revision_a2,
            snapshot(
                &hub,
                &source_a2,
                &fixture.card,
                &window_a,
                "服务 A 的新正文",
            ),
            epoch,
            false,
            false,
        )
        .expect("A2 槽必须仍在");
    assert_eq!(
        still_a2.revision, fresh_a2.revision,
        "A2 槽修订不得被旧 release 影响"
    );

    // 用旧修订安装第三个 client 必须 CAS 失败，且不得替换 A2。
    let source_a3 = source(runtime_a.clone(), PORT_A + 10);
    let stale_install = hub
        .inner
        .install_windows_source(Arc::clone(&source_a3), epoch, Some(revision_a1))
        .err()
        .expect("旧修订不得安装新来源");
    assert_eq!(
        stale_install.code,
        codes::OC_BINDING_STALE,
        "旧修订安装必须是绑定失配"
    );
}

/// 同一 `RuntimeKey`、同一端点，一笔已在飞行中的 REST 补读（停在最后一次
/// inbox 读）放行后的发布结果：
/// * `rotation = None`：未轮换登记（正控）——必须正常发布；
/// * `rotation = Some((password, version))`：轮换登记——不得发布旧结果。
///
/// 没有新的 view 负责发现换代，因此后者必须是发布侧自查。正控先证明
/// `process_fact` 与登记发现链在本夹具里真的可用，避免“恒失败”造成的假绿。
async fn paused_rest_result_after_optional_registration_rotation(rotation: Option<(&str, &str)>) {
    let fixture = fixture();
    let project = fixture.project.canonicalize().expect("项目目录 realpath");
    let mut script = Script::new(&project);
    script.pid = registered_pid();
    let peer = Peer::start(script).await;
    write_registered_descriptor(&fixture.state_file, peer.port, PASSWORD, "2.0.22");
    let old_source = registered_source(peer.port, PASSWORD, "2.0.22");
    let hub = hub_with_registration(&fixture);
    let epoch = hub.inner.epoch();
    let runtime_a = registered_runtime();
    let window_a = window(SESSION_ID, 27_501, 1_700_003_000_000);
    let (_, revision_a) = hub
        .inner
        .install_windows_source(Arc::clone(&old_source), epoch, None)
        .expect("安装已登记 A 源");

    // 独立 B 源：A 的凭据/描述符换代不得影响 B 的后续发布。
    let runtime_b = runtime("b", 18_502, 1_700_003_100_000);
    let source_b = source(runtime_b.clone(), PORT_B);
    let window_b = window(SESSION_ID, 27_502, 1_700_003_200_000);
    let (_, revision_b) = hub
        .inner
        .install_windows_source(Arc::clone(&source_b), epoch, None)
        .expect("安装 B 源");
    let view_b = hub
        .inner
        .commit_windows(
            &runtime_b,
            &window_b,
            revision_b,
            snapshot(
                &hub,
                &source_b,
                &fixture.card,
                &window_b,
                "服务 B 的基线正文",
            ),
            epoch,
            false,
            false,
        )
        .expect("发布 B 基线");

    // 让真实 REST 补读停在最后一次读（inbox）上：此时消息、表单/审批都已读完，
    // 只剩发布。轮换用例会在放行前改写同一目标的登记凭据/描述符；正控不改写。
    let hold = Arc::new(Hold::new());
    peer.set(|script| {
        script.pages = vec![vec![user_message(
            "msg-rest-stale",
            "旧 REST 补读的迟到正文",
            1,
        )]];
        script.hold_inbox = Some(Arc::clone(&hold));
    });

    let task_hub = Arc::clone(&hub);
    let task_card = fixture.card.clone();
    let task_source = Arc::clone(&old_source);
    let task_window = window_a.clone();
    let task_runtime = runtime_a.clone();
    let mut late = tokio::spawn(async move {
        let raw = task_hub
            .inner
            .refresh_raw_from_source(&task_card, None, task_source, None)
            .await?;
        task_hub.inner.commit_windows(
            &task_runtime,
            &task_window,
            revision_a,
            HubInner::snapshot_from_raw(raw),
            epoch,
            true,
            false,
        )
    });

    tokio::select! {
        result = &mut late => panic!("REST backfill finished before inbox pause: {:?}; requests seen: {:?}", result, peer.log()),
        result = tokio::time::timeout(WAIT, hold.started.notified()) => {
            result.unwrap_or_else(|error| panic!("REST backfill must reach the paused inbox read: {error:?}; requests seen: {:?}", peer.log()));
        }
    }
    eprintln!(
        "fake server request order while inbox paused: {:?}",
        peer.log()
            .iter()
            .map(|request| &request.target)
            .collect::<Vec<_>>()
    );

    if let Some((password, version)) = rotation {
        write_registered_descriptor(&fixture.state_file, peer.port, password, version);
    }

    hold.release.notify_one();
    let result = tokio::time::timeout(WAIT, late)
        .await
        .expect("迟到的 REST 任务必须在放行后收尾")
        .expect("REST task must not panic");
    match rotation {
        Some(_) => match result {
            Err(error) => assert!(
                matches!(
                    error.code.as_str(),
                    codes::OC_GENERATION_MISMATCH | codes::OC_BINDING_STALE
                ),
                "stale REST result must be rejected at publish; actual code: {}",
                error.code
            ),
            Ok(view) => panic!(
                "after target credential/descriptor generation change, stale REST backfill must not publish; published revision={}, body={:?}",
                view.revision,
                view.messages
                    .first()
                    .map(|message| message.content.as_str())
                    .unwrap_or("")
            ),
        },
        None => {
            let view = result.expect("未轮换登记时，暂停的 REST 补读必须正常发布（正控）");
            assert!(
                view.messages
                    .iter()
                    .any(|message| message.content.contains("旧 REST 补读的迟到正文")),
                "正控发布必须包含暂停补读读到的正文：{:?}",
                view.messages
                    .iter()
                    .map(|message| message.content.as_str())
                    .collect::<Vec<_>>()
            );
        }
    }

    let view_b2 = hub
        .inner
        .commit_windows(
            &runtime_b,
            &window_b,
            revision_b,
            snapshot(
                &hub,
                &source_b,
                &fixture.card,
                &window_b,
                "服务 B 在 A 换代期间继续更新",
            ),
            epoch,
            false,
            false,
        )
        .expect("A 换代必须不影响 B 源继续发布");
    assert!(
        view_b2.revision > view_b.revision,
        "B 源必须继续推进修订：{} -> {}",
        view_b.revision,
        view_b2.revision
    );
    assert!(
        view_b2.messages[0]
            .content
            .contains("服务 B 在 A 换代期间继续更新"),
        "B 源必须保留自己的新正文"
    );
}

#[tokio::test]
async fn paused_rest_result_publishes_when_registration_is_not_rotated() {
    paused_rest_result_after_optional_registration_rotation(None).await;
}

#[tokio::test]
async fn paused_rest_result_cannot_publish_after_same_target_credential_rotation_without_new_view()
{
    paused_rest_result_after_optional_registration_rotation(Some(("rotated-credential", "2.0.22")))
        .await;
}

#[tokio::test]
async fn paused_rest_result_cannot_publish_after_same_target_descriptor_change_without_new_view() {
    paused_rest_result_after_optional_registration_rotation(Some((PASSWORD, "2.0.23"))).await;
}

/// 生产写入口不以历史构建证据表非空为前提；但入口可用本身**不授予**
/// 任意逐窗绑定写权（仍须实时归属、桥确认、契约与同连接终验）。
#[cfg(not(feature = "opencode-coordinator-tests"))]
#[test]
fn windows_send_entry_is_available_when_admission_registry_is_nonempty() {
    let hub = isolated_hub();
    assert!(!crate::services::opencode_native::windows_admission::registry().is_empty());
    assert!(hub.windows_native_entry_available());
    assert!(hub.windows_text_send_supported());
}

/// `admitted()` 对未登记组合必须为假——包括空 SHA、格式合法但未登记
/// 的 SHA、以及 macOS 已登记 SHA。任一维度取不到即拒绝，不猜版本。
#[test]
fn windows_admission_rejects_every_unregistered_combination() {
    use crate::services::opencode_native::windows_admission::{
        admitted, platform_word, LAUNCH_EXPLICIT, LAUNCH_MANAGED,
    };
    let contract = "contract-send-v1";
    for form in [LAUNCH_MANAGED, LAUNCH_EXPLICIT] {
        assert!(!admitted(
            platform_word(),
            form,
            "registered",
            "",
            "",
            contract,
            NativeOperationId::Send
        ));
        assert!(!admitted(
            platform_word(),
            form,
            "registered",
            "",
            "abc",
            contract,
            NativeOperationId::Send
        ));
        assert!(!admitted(
            platform_word(),
            form,
            "registered",
            "abc",
            "",
            contract,
            NativeOperationId::Send
        ));
        // 64 位小写 hex（形状合法）仍未登记 → 拒绝。
        let shaped = "0".repeat(64);
        assert!(!admitted(
            platform_word(),
            form,
            "registered",
            &shaped,
            &shaped,
            contract,
            NativeOperationId::Send
        ));
        // macOS 锚定 SHA 不得在 Windows 形态下被接受。
        let mac = crate::services::opencode_native::attribution_evidence::H02_ANCHOR_SHA256;
        assert!(!admitted(
            platform_word(),
            form,
            "registered",
            mac,
            mac,
            contract,
            NativeOperationId::Send
        ));
    }
}

// ==== Task 6：冷缓存首拉有界等待（内存假服务） ====

/// 冷缓存首拉测试用的窗口观察（与看板合成卡同形；不依赖真实进程/回环服务）。
#[cfg(windows)]
fn cold_prefetch_window(session_tag: &str) -> crate::monitor::opencode_observation::WindowsOpened {
    crate::monitor::opencode_observation::WindowsOpened {
        session_id: format!("ses_cold_prefetch_{session_tag}"),
        directory: None,
        identity: format!("identity-cold-{session_tag}"),
        pid: 64_001,
        process_creation: 133_900_000_000_000_001,
        boot: Some(WINDOW_BOOT.into()),
    }
}

/// 生产口径的等待：`windows_mobile_snapshot` 在 `spawn_blocking` 阻塞线程上调用
/// `windows_wait_for_cold_display_prefetch`（同步有界轮询），预拉任务在 tokio
/// worker 上推进。测试用同一分层，否则 current_thread 运行时里阻塞线程会挡住
/// 预拉任务本身。
#[cfg(windows)]
async fn wait_cold_on_blocking_thread(
    hub: Arc<NativeHub>,
    window: crate::monitor::opencode_observation::WindowsOpened,
) -> std::time::Duration {
    tokio::task::spawn_blocking(move || {
        let started = std::time::Instant::now();
        hub.windows_wait_for_cold_display_prefetch(&[window]);
        started.elapsed()
    })
    .await
    .expect("冷启动等待必须正常收尾")
}

/// 快响应：首次快照（组装前等待）即带原生标题；同窗只打一次预拉（在飞去重）。
#[cfg(windows)]
// _serial 故意持进程级串行守卫覆盖整个测试窗口（含 await）：串行化共用进程级假服务槽位的测试，避免并行干扰。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn cold_prefetch_fast_response_lands_in_first_snapshot() {
    let hub = Arc::new(super::super::windows_projection::display_hub_for_prefetch_tests());
    let _serial = crate::services::opencode_native::windows_projection_test_serial_for_tests();
    hub.set_windows_display_prefetch_test_response_for_tests(
        Duration::ZERO,
        Some("冷启动标题".into()),
        "running",
    );
    let baseline = cold_prefetch_window("fast");
    assert!(
        hub.windows_bound_display_metadata(&baseline).is_none(),
        "前置：冷缓存必须从无元数据开始"
    );

    let elapsed =
        wait_cold_on_blocking_thread(Arc::clone(&hub), cold_prefetch_window("fast")).await;
    assert!(
        elapsed < super::super::windows_projection::WINDOWS_DISPLAY_COLD_PREFETCH_BUDGET,
        "快响应必须在截止前返回: {elapsed:?}"
    );
    // 首次快照路径：等待后立刻取同窗元数据（与 windows_mobile_snapshot 的
    // windows_bound_display_metadata 同入口），标题必须在场。
    let first = hub
        .windows_bound_display_metadata(&cold_prefetch_window("fast"))
        .expect("冷启动首拉后首帧必须带已核验元数据");
    assert_eq!(first.title.as_deref(), Some("冷启动标题"));
    assert_eq!(first.runtime_state, "running", "回合状态也必须已知");
    assert_eq!(
        hub.windows_display_prefetch_test_hits_for_tests(),
        1,
        "同窗只允许一次原生预拉"
    );
    hub.clear_windows_display_prefetch_test_response_for_tests();
}

/// 慢响应：等待在整次单一绝对截止附近返回（不是每窗 300ms），本次仍按未知出卡、
/// 不挂起；预拉完成后下一次快照（再次取元数据）立即可见，且已缓存路径零额外等待。
#[cfg(windows)]
// _serial 故意持进程级串行守卫覆盖整个测试窗口（含 await）：串行化共用进程级假服务槽位的测试，避免并行干扰。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn cold_prefetch_slow_response_returns_at_deadline_then_next_snapshot_sees_it() {
    let hub = Arc::new(super::super::windows_projection::display_hub_for_prefetch_tests());
    let _serial = crate::services::opencode_native::windows_projection_test_serial_for_tests();
    let budget = super::super::windows_projection::WINDOWS_DISPLAY_COLD_PREFETCH_BUDGET;
    hub.set_windows_display_prefetch_test_response_for_tests(
        Duration::from_millis(600),
        Some("慢响应标题".into()),
        "idle",
    );

    let elapsed =
        wait_cold_on_blocking_thread(Arc::clone(&hub), cold_prefetch_window("slow")).await;
    assert!(
        elapsed >= budget - Duration::from_millis(20),
        "慢响应必须等满整次绝对截止（而非无限挂起）: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_millis(600),
        "截止返回不得被慢响应拖过预拉完成点: {elapsed:?}"
    );
    assert!(
        hub.windows_bound_display_metadata(&cold_prefetch_window("slow"))
            .is_none(),
        "截止到达时预拉未完成，本次按未知出卡（不假造标题）"
    );

    // 预拉在截止后完成：下一次快照读取同一缓存必须立即可见。
    tokio::time::sleep(Duration::from_millis(700)).await;
    let next = hub
        .windows_bound_display_metadata(&cold_prefetch_window("slow"))
        .expect("预拉完成后下一次快照必须拿到元数据");
    assert_eq!(next.title.as_deref(), Some("慢响应标题"));
    assert_eq!(
        hub.windows_display_prefetch_test_hits_for_tests(),
        1,
        "预拉只打一次原生读取"
    );

    // 已缓存路径：再次调用冷启动等待必须零额外等待（不进入 300ms 截止）。
    let cached_elapsed =
        wait_cold_on_blocking_thread(Arc::clone(&hub), cold_prefetch_window("slow")).await;
    assert!(
        cached_elapsed < Duration::from_millis(100),
        "已缓存窗口不得增加额外等待: {cached_elapsed:?}"
    );
    hub.clear_windows_display_prefetch_test_response_for_tests();
}

/// 预拉失败：保持既有「保留上次已验证值/未知」语义——不写占位、不报错、
/// 不等到截止（失败立即释放在飞登记）。
#[cfg(windows)]
// _serial 故意持进程级串行守卫覆盖整个测试窗口（含 await）：串行化共用进程级假服务槽位的测试，避免并行干扰。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn cold_prefetch_failure_keeps_unknown_and_does_not_wait_full_budget() {
    let hub = Arc::new(super::super::windows_projection::display_hub_for_prefetch_tests());
    let _serial = crate::services::opencode_native::windows_projection_test_serial_for_tests();
    hub.set_windows_display_prefetch_test_response_for_tests(Duration::ZERO, None, "unknown");

    let elapsed =
        wait_cold_on_blocking_thread(Arc::clone(&hub), cold_prefetch_window("fail")).await;
    assert!(
        elapsed < super::super::windows_projection::WINDOWS_DISPLAY_COLD_PREFETCH_BUDGET,
        "失败必须立即返回（不等满截止）: {elapsed:?}"
    );
    assert!(
        hub.windows_bound_display_metadata(&cold_prefetch_window("fail"))
            .is_none(),
        "预拉失败不得写入任何占位标题"
    );
    assert_eq!(hub.windows_display_prefetch_test_hits_for_tests(), 1);
    hub.clear_windows_display_prefetch_test_response_for_tests();
}

/// 同窗并发：两个看板请求同时冷启动，必须共享同一在飞预拉（只打一次原生读取），
/// 且两者都在截止内返回。
#[cfg(windows)]
// _serial 故意持进程级串行守卫覆盖整个测试窗口（含 await）：串行化共用进程级假服务槽位的测试，避免并行干扰。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn concurrent_cold_prefetch_requests_share_one_native_read() {
    let hub = Arc::new(super::super::windows_projection::display_hub_for_prefetch_tests());
    let _serial = crate::services::opencode_native::windows_projection_test_serial_for_tests();
    hub.set_windows_display_prefetch_test_response_for_tests(
        Duration::from_millis(120),
        Some("并发标题".into()),
        "idle",
    );

    let (first, second) = tokio::join!(
        wait_cold_on_blocking_thread(Arc::clone(&hub), cold_prefetch_window("concurrent")),
        wait_cold_on_blocking_thread(Arc::clone(&hub), cold_prefetch_window("concurrent")),
    );
    let budget = super::super::windows_projection::WINDOWS_DISPLAY_COLD_PREFETCH_BUDGET;
    assert!(
        first <= budget + Duration::from_millis(50),
        "第一请求截止内返回: {first:?}"
    );
    assert!(
        second <= budget + Duration::from_millis(50),
        "第二请求截止内返回: {second:?}"
    );
    assert_eq!(
        hub.windows_display_prefetch_test_hits_for_tests(),
        1,
        "同窗并发必须复用同一在飞预拉，不得重复打原生服务"
    );
    assert_eq!(
        hub.windows_bound_display_metadata(&cold_prefetch_window("concurrent"))
            .and_then(|metadata| metadata.title),
        Some("并发标题".into())
    );
    hub.clear_windows_display_prefetch_test_response_for_tests();
}
