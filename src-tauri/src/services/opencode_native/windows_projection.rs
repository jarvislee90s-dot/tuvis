//! Windows 读取的服务代际槽。正文和视图发布复用共用投影，不在这里认领写路由。

#[cfg(target_os = "macos")]
#[path = "board_archive.rs"]
mod board_archive;
#[path = "retract_discovery.rs"]
mod retract_discovery;
#[cfg(target_os = "macos")]
pub(crate) use board_archive::ArchiveScan;

use super::*;
use crate::services::opencode_native::bridge::{BridgeConfirmError, PeerBridgeStatus};
use crate::services::opencode_native::bridge_core::{
    checked_bridge_confirmation, checked_bridge_read,
};
use crate::services::opencode_native::platform_target::{
    self, AdmissionEvidence as WindowsAdmissionEvidence,
    AdmissionOperation as WindowsAdmissionOperation, LocalQueueForm as WindowsLocalQueueForm,
    ManagedHubDecision as WindowsHubDecision, ManagedHubFacts as WindowsHubFacts, VerifiedPeer,
};

/// 仅夹具的本地队列形态证据槽（进程级；只在测试 feature 下编入）。
///
/// 本地形态的测试缝不能扩到 `HubInner`（本文件不拥有其字段），但匹配仍以
/// 窗口/服务/形态三元组为键；夹具须使用各自独立的窗口 pid，避免同进程并发
/// 测试互相可见。生产默认构建不编入本函数，`windows_write_admitted_local`
/// 因此不存在任何绕过登记表的路径。
#[cfg(feature = "opencode-coordinator-tests")]
fn windows_local_queue_test_evidence() -> &'static std::sync::Mutex<
    Option<(
        u32,
        u32,
        bool,
        std::collections::BTreeSet<WindowsLocalQueueForm>,
    )>,
> {
    static EVIDENCE: std::sync::Mutex<
        Option<(
            u32,
            u32,
            bool,
            std::collections::BTreeSet<WindowsLocalQueueForm>,
        )>,
    > = std::sync::Mutex::new(None);
    &EVIDENCE
}

/// 选中身份必须在观察列表中唯一；未提供身份时只接受会话唯一窗。
fn selected_window_identity<'a>(
    opened: &'a [crate::monitor::opencode_observation::WindowsOpened],
    requested: Option<(&super::super::binding_gate::LockedWindow, u64)>,
) -> Result<&'a crate::monitor::opencode_observation::WindowsOpened, NativeError> {
    let Some((window, creation)) = requested else {
        return match opened {
            [only] => Ok(only),
            _ => Err(windows_target_unverified()),
        };
    };
    let identity = crate::monitor::opencode_observation::windows_window_key(window, creation);
    let mut matches = opened.iter().filter(|item| {
        item.pid == window.pid
            && item.process_creation == creation
            && item.boot == window.boot
            && item.identity == identity
    });
    let selected = matches.next().ok_or_else(windows_target_unverified)?;
    if matches.next().is_some() {
        return Err(windows_target_unverified());
    }
    Ok(selected)
}

/// D30：逐窗选择只证明读身份。同一 SID 的另一扇窗即使指向不同服务，
/// 也未证明不共享上游记录，因此不能单凭 PID、端点或目录排除影响。
/// location 是此前核实的原生位置。原服务和连接在各入口核对，禁止从候选重新选路。
fn verify_window_write_scope(
    opened: Option<&[crate::monitor::opencode_observation::WindowsOpened]>,
    session_id: &str,
    window: &super::super::binding_gate::LockedWindow,
    creation: u64,
    location: &str,
    target_current: bool,
) -> Result<(), NativeError> {
    let opened = opened.ok_or_else(read_busy)?;
    let selected =
        selected_window_identity(opened, Some((window, creation))).map_err(|_| source_changed())?;
    if selected.session_id != session_id
        || location.is_empty()
        || selected
            .directory
            .as_deref()
            .is_some_and(|current| current != location)
        || !target_current
    {
        return Err(source_changed());
    }
    if opened
        .iter()
        .filter(|item| item.session_id == session_id)
        .count()
        != 1
    {
        return Err(super::super::managed_admission::shared_window_scope());
    }
    Ok(())
}

#[cfg(test)]
mod r3_window_write_scope {
    use super::*;
    use crate::monitor::opencode_observation::{windows_window_key, WindowsOpened};
    use crate::services::opencode_native::binding_gate::LockedWindow;

    fn fixture(pid: u32, sid: &str) -> (LockedWindow, WindowsOpened) {
        let window = LockedWindow {
            pid,
            started_at_ms: 1000,
            boot: Some(format!("boot-{pid}")),
        };
        let opened = WindowsOpened {
            session_id: sid.into(),
            directory: Some("/same-title".into()),
            identity: windows_window_key(&window, 101),
            pid,
            process_creation: 101,
            boot: window.boot.clone(),
        };
        (window, opened)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn r3_shared_session_late_conflict_cannot_retire_new_epoch_or_revision() {
        let hub = NativeHub::build(
            DeviceStore::memory(),
            DiscoveryInput {
                state_file: "unused-state".into(),
                home: "unused-home".into(),
            },
            Arc::new(|_| None),
            None,
            None,
            Arc::default(),
        );
        let revision = || hub.inner.observation.membership_revision("sid");
        let mut anchor = ScopeReadAnchor {
            creation: None,
            key: WindowsWindowKey {
                session_id: "sid".into(),
                pid: 1,
                started_at_ms: 1000,
                boot: "boot-1".into(),
            },
            original: None,
            epoch: hub.inner.epoch(),
            observation: revision(),
        };
        hub.pause();
        assert_ne!(anchor.epoch, hub.inner.epoch());
        anchor.retire(&hub.inner);
        assert_eq!(revision(), anchor.observation);

        anchor.epoch = hub.inner.epoch();
        anchor.retire(&hub.inner);
        let advanced = revision();
        assert_ne!(advanced, anchor.observation);
        anchor.retire(&hub.inner);
        assert_eq!(revision(), advanced);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn r3_shared_session_revision_binds_each_member_and_native_scope() {
        let target = NativeTarget {
            runtime: RuntimeKey {
                service_id: "service".into(),
                pid: 81,
                started_at_ms: 1000,
            },
            session_id: "sid".into(),
            directory: "/same-title".into(),
        };
        let peer = VerifiedPeer {
            address: ([127, 0, 0, 1], 4444).into(),
            pid: 81,
            creation: 1000001,
        };
        let make = |second: crate::monitor::opencode_observation::WindowsOpened,
                    peer,
                    project,
                    location,
                    epoch| {
            let windows = [fixture(1, "sid").1, second];
            WindowScope::freeze(
                epoch,
                WindowParticipation::VerifiedManaged { members: 2 },
                &windows,
                &target,
                peer,
                Some(project),
                location,
            )
            .revision
        };
        let original = || fixture(2, "sid").1;
        let expected = make(original(), peer, "p", "/same-title", 1);
        assert_eq!(expected, make(original(), peer, "p", "/same-title", 1));
        let mut changed = original();
        changed.boot = Some("replacement".into());
        assert_ne!(expected, make(changed, peer, "p", "/same-title", 1));
        let mut changed = original();
        changed.process_creation += 1;
        assert_ne!(expected, make(changed, peer, "p", "/same-title", 1));
        assert_ne!(
            expected,
            make(
                original(),
                VerifiedPeer {
                    creation: peer.creation + 1,
                    ..peer
                },
                "p",
                "/same-title",
                1
            )
        );
        assert_ne!(expected, make(original(), peer, "q", "/same-title", 1));
        assert_ne!(expected, make(original(), peer, "p", "/alias", 1));
        assert_ne!(expected, make(original(), peer, "p", "/same-title", 2));
    }

    #[test]
    fn second_window_between_preflight_claim_and_write_blocks_both_selected_windows() {
        for appear_at in [1, 2] {
            let (a, first) = fixture(1, "sid");
            let (b, second) = fixture(2, "sid");
            let mut windows = vec![first];
            let mut other = Some(second);
            let mut upstream_writes = 0;
            for stage in 0..=2 {
                if stage == appear_at {
                    windows.push(other.take().unwrap());
                    for window in [&a, &b] {
                        assert!(selected_window_identity(&windows, Some((window, 101))).is_ok());
                    }
                }
                let result =
                    verify_window_write_scope(Some(&windows), "sid", &a, 101, "/same-title", true);
                if stage < appear_at {
                    result.unwrap();
                    continue;
                }
                if result.is_err() {
                    break;
                }
                if stage == 2 {
                    upstream_writes += 1;
                }
            }
            assert_eq!(upstream_writes, 0);
            assert_eq!(
                verify_window_write_scope(Some(&windows), "sid", &b, 101, "/same-title", true)
                    .unwrap_err()
                    .code,
                "OC_WINDOW_SCOPE_SHARED"
            );
        }
    }

    #[test]
    fn no_host_closed_or_unstable_and_drift_never_authorize_an_old_page() {
        let (mut a, first) = fixture(1, "sid");
        let windows = [first];
        assert!(verify_window_write_scope(None, "sid", &a, 101, "/same-title", true).is_err());
        assert!(verify_window_write_scope(Some(&[]), "sid", &a, 101, "/same-title", true).is_err());
        assert!(
            verify_window_write_scope(Some(&windows), "sid", &a, 101, "/same-title", false)
                .is_err()
        );
        assert!(
            verify_window_write_scope(Some(&windows), "sid", &a, 102, "/same-title", true).is_err()
        );
        assert!(
            verify_window_write_scope(Some(&windows), "other", &a, 101, "/same-title", true)
                .is_err()
        );
        assert!(
            verify_window_write_scope(Some(&windows), "sid", &a, 101, "/another", true).is_err()
        );
        a.boot = Some("reloaded".into());
        assert!(
            verify_window_write_scope(Some(&windows), "sid", &a, 101, "/same-title", true).is_err()
        );
    }

    #[test]
    fn same_title_other_sid_does_not_block_single_target() {
        let (a, first) = fixture(1, "sid");
        let (_, second) = fixture(2, "other");
        verify_window_write_scope(Some(&[first, second]), "sid", &a, 101, "/same-title", true)
            .unwrap();
    }
}

/// 逐窗只读读取的受检 GET：有检查闭包时走 `read_json_checked`（发包前复核设备），
/// 否则保持原读取。只用于回读内部我们可以控制的请求。
#[cfg(any(windows, target_os = "macos"))]
async fn read_json_readback(
    client: &NativeClient,
    path: &str,
    check: Option<&(dyn Fn() -> Result<(), NativeError> + Sync)>,
) -> Result<Value, NativeError> {
    match check {
        Some(check) => client.read_json_checked(path, &[], check).await,
        None => client.read_json(path, &[]).await,
    }
}

/// 周期设备探针：读取期间每 25ms 复核一次设备（非阻塞 DB 查询），撤权即让
/// `with_periodic_device_check` 中止本轮取证。它不替代每次 GET 发包前的检查，
/// 只覆盖投影内部（分页等）无法逐请求注入检查的多步读取。
#[cfg(any(windows, target_os = "macos"))]
async fn device_check_loop(
    check: &(dyn Fn() -> Result<(), NativeError> + Sync),
) -> Result<(), NativeError> {
    loop {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        check()?;
    }
}

/// 在受检读取期间持续复核设备：`check` 为 None 时原样等待；任一周期探针失败即
/// 中止 future，绝不在撤权后把读取结果交给判据。
#[cfg(any(windows, target_os = "macos"))]
async fn with_periodic_device_check<T, F>(
    check: Option<&(dyn Fn() -> Result<(), NativeError> + Sync)>,
    future: F,
) -> Result<T, NativeError>
where
    F: std::future::Future<Output = Result<T, NativeError>>,
{
    match check {
        None => future.await,
        Some(check) => {
            let mut future = std::pin::pin!(future);
            tokio::select! {
                result = &mut future => result,
                result = device_check_loop(check) => {
                    result?;
                    Err(source_changed())
                }
            }
        }
    }
}

/// 订阅代际的三态结论（Busy ≠ Invalid：锁忙既不换代也不撤权）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WindowsSubscriptionState {
    Current,
    Invalid,
    Busy,
}

/// 同批持久撤销查询的四态结果（Busy / MissingDigest / Error 一律不得当作未撤销）。
enum RevocationBatchState {
    Loaded(crate::database::dao::opencode_actions::RevocationSnapshot),
    MissingDigest,
    Busy,
    Error,
}

/// 统一 Windows Hub 判定所需的事实快照（由 `NativeHub::windows_hub_scope` 构造）。
///
/// 它只在内存中保存**已证事实与摘要**（含内部 pid/创建代际，供逐操作与本地队列
/// 形态判定使用），从不直接序列化给手机；对外的 `WindowsAdmissionEvidence` 另行
/// 脱敏。本结构不是写授权本身；`decision()` / `decision_local()` 按实际操作或
/// 本地形态逐项求值。
#[derive(Clone)]
pub(crate) struct WindowsHubScope {
    window: super::super::binding_gate::LockedWindow,
    window_creation: u64,
    service_pid: u32,
    service_creation: u64,
    launch_form: Option<&'static str>,
    service_topology: &'static str,
    tui_sha256: Option<String>,
    service_sha256: Option<String>,
    contract_sha256: Option<String>,
    selected_window_unique: bool,
    service_creation_matches: bool,
    generation_ready: bool,
}

impl WindowsHubScope {
    /// 逐操作统一判定（纯匹配；不做 I/O）。`generation_ready` 只随结论带出，
    /// 不能把未登记的组合变成已登记。
    pub(crate) fn decision(&self, operation: NativeOperationId) -> WindowsHubDecision {
        platform_target::hub_decision(&self.facts(), operation)
    }

    /// 本地队列形态的统一判定（与 [`Self::decision`] 共用同一套事实与 fail-closed
    /// 门；逐形态走独立登记表，Queue `Send` 的准入不会传导到这里）。
    pub(crate) fn decision_local(&self, form: WindowsLocalQueueForm) -> WindowsHubDecision {
        platform_target::hub_decision_local(&self.facts(), form)
    }

    /// 统一判定的唯一事实构造：逐操作与本地形态两条入口只在这里拼装一次。
    fn facts(&self) -> WindowsHubFacts<'_> {
        WindowsHubFacts {
            window_pid: self.window.pid,
            window_creation: self.window_creation,
            selected_window_unique: self.selected_window_unique,
            service_pid: self.service_pid,
            service_creation: self.service_creation,
            service_creation_matches: self.service_creation_matches,
            launch_form: self.launch_form,
            service_topology: self.service_topology,
            tui_sha256: self.tui_sha256.as_deref(),
            service_sha256: self.service_sha256.as_deref(),
            contract_sha256: self.contract_sha256.as_deref(),
            generation_ready: self.generation_ready,
        }
    }
}

/// 仅表示成员关系。共享操作还须通过逐项契约、同代桥和写前成员复核。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::services::opencode_native) enum WindowParticipation {
    Single,
    VerifiedManaged { members: usize },
    Unresolved,
}

#[derive(Clone)]
struct WindowScope {
    #[cfg(target_os = "macos")]
    directory: std::path::PathBuf,
    participation: WindowParticipation,
    observation: u128,
    revision: String,
}

impl WindowScope {
    fn restricted(&self) -> bool {
        self.participation == WindowParticipation::Unresolved
    }

    fn shared(&self) -> bool {
        matches!(
            self.participation,
            WindowParticipation::VerifiedManaged { .. }
        )
    }

    fn admits(&self, operation: NativeOperationId) -> bool {
        match self.participation {
            WindowParticipation::Single => true,
            WindowParticipation::Unresolved => false,
            WindowParticipation::VerifiedManaged { .. } => matches!(
                operation,
                NativeOperationId::Send
                    | NativeOperationId::PermissionOnce
                    | NativeOperationId::PermissionReject
                    | NativeOperationId::AnswerGroup
                    | NativeOperationId::StopSession
                    | NativeOperationId::SetAgent
            ),
        }
    }

    fn binding(&self, original: String) -> String {
        if self.revision.is_empty() {
            original
        } else {
            format!("{original}:{}", self.revision)
        }
    }

    fn current(&self, hub: &NativeHub, sid: &str) -> bool {
        self.observation == hub.inner.observation.membership_revision(sid)
    }

    fn freeze(
        observation: u128,
        participation: WindowParticipation,
        opened: &[crate::monitor::opencode_observation::WindowsOpened],
        target: &NativeTarget,
        peer: VerifiedPeer,
        project: Option<&str>,
        location: &str,
    ) -> Self {
        // 只把定长摘要带入操作修订及动作表，原窗控制键、文件身份和草稿命名空间不变。
        let revision = if cfg!(target_os = "macos") {
            use sha2::{Digest, Sha256};
            let members: Vec<_> = opened
                .iter()
                .map(|w| {
                    (
                        &w.identity,
                        w.pid,
                        w.process_creation,
                        &w.boot,
                        &w.directory,
                    )
                })
                .collect();
            let kind = match participation {
                WindowParticipation::Single => "single",
                WindowParticipation::VerifiedManaged { .. } => "managed",
                WindowParticipation::Unresolved => "unresolved",
            };
            let input = serde_json::to_vec(&(
                observation.to_string(),
                kind,
                members,
                &target.session_id,
                &target.runtime.service_id,
                target.runtime.pid,
                target.runtime.started_at_ms,
                peer.creation,
                peer.address,
                project,
                location,
                target.directory.to_string_lossy(),
            ))
            .expect("scope is a tuple of strings and integers");
            format!(
                "ws1-{}",
                Sha256::digest(input)
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            )
        } else {
            String::new()
        };
        Self {
            #[cfg(target_os = "macos")]
            directory: target.directory.clone(),
            participation,
            observation,
            revision,
        }
    }
}

#[derive(Clone)]
struct ReadEvidence {
    #[cfg(target_os = "macos")]
    shared_proof: Option<Arc<ReadBridgeProof>>,
    membership: WindowScope,
    window: super::super::binding_gate::LockedWindow,
    creation: u64,
    peer: VerifiedPeer,
    scope: String,
    location: String,
    project_id: Option<String>,
    /// 逐窗 RouteKey 的窗口身份（`windows_window_key`）。它只说明「本窗是谁」，
    /// 单看不足以授权；只有与其余证明字段全部齐备时才可构造完整队列身份。
    window_identity: Option<String>,
    published_at: std::time::Instant,
}

/// 逐窗队列身份的唯一字段映射点（视图发布侧与首次发送侧共用）。
///
/// 两侧都只允许经本函数把同一条已证证据拼成 `WindowsQueueIdentity`：target、
/// 窗口三元组（pid / 启动时刻 / boot）、窗口创建代际、服务创建代际与地址、
/// 目录、窗口身份、project_id 全部来自各侧同一份已验证证据，scope（身份 JSON
/// 的摘要）才能逐字节一致，暂停态才能按同一 scope 继承。任一侧自行拼字段都会
/// 让 scope 漂移，暂停/恢复就落到另一个命名空间。
#[allow(clippy::too_many_arguments)]
fn windows_queue_identity(
    target: &NativeTarget,
    window_pid: u32,
    window_started_at_ms: i64,
    window_boot: &str,
    window_creation: u64,
    service_creation: u64,
    service_address: std::net::SocketAddr,
    location: &str,
    window_identity: &str,
    project_id: &str,
) -> crate::database::dao::opencode_outbox::WindowsQueueIdentity {
    crate::database::dao::opencode_outbox::WindowsQueueIdentity {
        target: target.clone(),
        window_pid,
        window_started_at_ms,
        window_boot: window_boot.to_owned(),
        window_creation,
        service_creation,
        service_address,
        location: location.to_owned(),
        window_identity: Some(window_identity.to_owned()),
        project_id: Some(project_id.to_owned()),
    }
}

/// 逐窗路由键的唯一构造点：只从**已验证的本窗观察 + 创建代际**构造。
///
/// `/view` 的只读路由裁决与队列身份共用它，保证身份里的窗口 key、boot 与创建
/// 代际同源；任一必需字段缺失即拒绝，不用空值或 SID 代替窗身份。
fn verified_route_key(
    session_id: &str,
    window: &super::super::binding_gate::LockedWindow,
    creation: u64,
) -> Option<crate::database::dao::opencode_windows_window_routes::RouteKey> {
    let boot = window.boot.as_deref().filter(|boot| !boot.is_empty())?;
    let window_creation = i64::try_from(creation).ok()?;
    Some(
        crate::database::dao::opencode_windows_window_routes::RouteKey {
            session_id: session_id.to_owned(),
            window_identity: crate::monitor::opencode_observation::windows_window_key(
                window, creation,
            ),
            window_pid: i64::from(window.pid),
            window_creation,
            window_boot: boot.to_owned(),
        },
    )
}

/// 逐窗路由只能由已验证的读取绑定与同一条持久化路由共同构造。
/// 字段私有，调用方只能读取，不能拼装或修改权威证据。
#[derive(Clone)]
pub(in crate::services::opencode_native) struct VerifiedWindowRoute {
    key: crate::database::dao::opencode_windows_window_routes::RouteKey,
    window: super::super::binding_gate::LockedWindow,
    window_started_at_ms: i64,
    target: NativeTarget,
    peer: VerifiedPeer,
    location: String,
    project_id: String,
    route_version: i64,
}

impl VerifiedWindowRoute {
    pub(in crate::services::opencode_native) fn key(
        &self,
    ) -> &crate::database::dao::opencode_windows_window_routes::RouteKey {
        &self.key
    }
    pub(in crate::services::opencode_native) fn target(&self) -> &NativeTarget {
        &self.target
    }
    pub(in crate::services::opencode_native) fn route_version(&self) -> i64 {
        self.route_version
    }
    /// 本次选择的原窗身份（派发传输前的窗口复核用）。
    pub(in crate::services::opencode_native) fn window(
        &self,
    ) -> super::super::binding_gate::LockedWindow {
        self.window.clone()
    }

    /// 只从已验证路由构造守卫，入队和最终 claim 必须复用同一份选择。
    pub(in crate::services::opencode_native) fn expected_window(
        &self,
    ) -> Result<crate::database::dao::opencode_actions::ExpectedWindowsWindow, NativeError> {
        Ok(
            crate::database::dao::opencode_actions::ExpectedWindowsWindow {
                key: self.key.clone(),
                route_version: self.route_version,
                target: self.target.clone(),
                service_creation: i64::try_from(self.peer.creation)
                    .map_err(|_| source_changed())?,
                address: self.peer.address.to_string(),
                location: self.location.clone(),
                project_id: self.project_id.clone(),
            },
        )
    }

    pub(in crate::services::opencode_native) fn queue_identity(
        &self,
    ) -> crate::database::dao::opencode_outbox::WindowsQueueIdentity {
        // 路由行的键与窗口证据在 `verified_window_route_from_row` 中已逐字段核对，
        // 这里与视图侧共用同一构造器，scope 才能逐字节一致。
        windows_queue_identity(
            &self.target,
            self.key.window_pid as u32,
            self.window_started_at_ms,
            &self.key.window_boot,
            self.key.window_creation as u64,
            self.peer.creation,
            self.peer.address,
            &self.location,
            &self.key.window_identity,
            &self.project_id,
        )
    }
}

/// `windows_action_authority_seed` 的产物：一次已证目标上的完整逐窗路由证据。
///
/// 全部字段私有，**唯一构造源**是 [`NativeHub::windows_action_authority_seed`]；
/// 调用方只能把它交给 [`NativeHub::verify_persisted_window_route_in_tx`] /
/// [`NativeHub::claim_or_verify_window_route_in_tx`]，或只读读取
/// [`WindowsVerifiedRouteSeed::contract_sha256`] /
/// [`WindowsVerifiedRouteSeed::queue_identity`]，不能拼装或改写其中的键与目标。
pub(in crate::services::opencode_native) struct WindowsVerifiedRouteSeed {
    binding: WindowsReadSubscription,
    key: crate::database::dao::opencode_windows_window_routes::RouteKey,
    window: super::super::binding_gate::LockedWindow,
    window_started_at_ms: i64,
    target: NativeTarget,
    peer: VerifiedPeer,
    location: String,
    project_id: String,
    tui_sha256: Option<String>,
    service_sha256: Option<String>,
    contract_sha256: String,
}

impl WindowsVerifiedRouteSeed {
    pub(in crate::services::opencode_native) fn shared_session(&self) -> bool {
        self.binding.evidence.membership.shared()
    }

    pub(in crate::services::opencode_native) fn scope_revision(&self) -> Option<&str> {
        let value = &self.binding.evidence.membership.revision;
        (!value.is_empty()).then_some(value.as_str())
    }

    pub(in crate::services::opencode_native) fn contract_sha256(&self) -> &str {
        &self.contract_sha256
    }

    /// 与 `windows_projection` 视图发布同口径的 `capabilityRevision` 计算，
    /// 供首次认领路由（`route_version: None -> Some(v)`）的事务内冻结对齐使用。
    pub(in crate::services::opencode_native) fn capability_revision_for_route(
        &self,
        device_id: &str,
        listener_generation: u64,
        route_version: Option<i64>,
    ) -> String {
        let window_binding = format!(
            "{}:{}:{}:{}",
            self.key.window_identity,
            self.key.window_pid,
            self.key.window_creation,
            self.key.window_boot
        );
        let cap_input = super::super::types::CapabilityRevisionInput {
            platform: platform_target::platform_word(),
            window_binding: &self.binding.evidence.membership.binding(window_binding),
            device_id,
            listener_generation,
            service_id: &self.target.runtime.service_id,
            service_pid: self.target.runtime.pid,
            service_started_at_ms: self.target.runtime.started_at_ms,
            service_creation: self.peer.creation,
            project_id: &self.project_id,
            directory: &self.location,
            route_version,
            tui_sha256: self.tui_sha256.as_deref().unwrap_or_default(),
            service_sha256: self.service_sha256.as_deref().unwrap_or_default(),
            contract_sha256: &self.contract_sha256,
            rule_revision: super::super::types::ADMISSION_RULE_REVISION,
        };
        super::super::types::compute_capability_revision(&cap_input)
    }

    /// seed 上**只读**构造的完整逐窗队列身份（不建路由、不写库、不发起原生写）。
    ///
    /// 与 [`VerifiedWindowRoute::queue_identity`] 及视图侧共用同一构造器与字段
    /// 映射：seed 的键/目标/peer/location/project 已在
    /// [`NativeHub::windows_action_authority_seed`] 逐项核验，因此本窗首发（尚无
    /// 持久化路由行）也能用它在**读盘之前**按完整窗键/服务代核对附件对象身份；
    /// 事务内仍按同一 seed 认领/复核路由，两侧口径不会漂移。
    pub(in crate::services::opencode_native) fn queue_identity(
        &self,
    ) -> crate::database::dao::opencode_outbox::WindowsQueueIdentity {
        windows_queue_identity(
            &self.target,
            self.key.window_pid as u32,
            self.window_started_at_ms,
            &self.key.window_boot,
            self.key.window_creation as u64,
            self.peer.creation,
            self.peer.address,
            &self.location,
            &self.key.window_identity,
            &self.project_id,
        )
    }
}

/// 路由行与本次已核验证据逐字段全等时才产出权威路由。纯函数、零写；两侧调用方
/// （首次认领复核与 `try_verified_window_route`）共用同一份判据，杜绝两套口径。
#[allow(
    clippy::too_many_arguments,
    reason = "授权、目标和事务锚点独立传入，避免在校验前丢失或混用。"
)]
fn verified_window_route_from_row(
    row: &crate::database::dao::opencode_windows_window_routes::WindowRouteRow,
    key: &crate::database::dao::opencode_windows_window_routes::RouteKey,
    window: &super::super::binding_gate::LockedWindow,
    window_started_at_ms: i64,
    target: &NativeTarget,
    peer: VerifiedPeer,
    location: &str,
    project_id: &str,
) -> Option<VerifiedWindowRoute> {
    let candidate = &row.candidate;
    let service_creation = i64::try_from(peer.creation).ok()?;
    (row.key == *key
        && row.route_version > 0
        && candidate.route_state == "active"
        && candidate.window_started_at_ms == window_started_at_ms
        && candidate.service_id == target.runtime.service_id
        && candidate.runtime_pid == i64::from(target.runtime.pid)
        && candidate.runtime_started_at_ms == target.runtime.started_at_ms
        && candidate.service_creation == service_creation
        && candidate.normalized_address == peer.address.to_string()
        && std::path::Path::new(&candidate.directory) == target.directory
        && candidate.location == location
        && candidate.project_id.as_deref() == Some(project_id))
    .then(|| VerifiedWindowRoute {
        key: key.clone(),
        window: window.clone(),
        window_started_at_ms,
        target: target.clone(),
        peer,
        location: location.to_owned(),
        project_id: project_id.to_owned(),
        route_version: row.route_version,
    })
}

/// `/view` 与 send-info 共用的只读路由裁决（单一判据源）。
///
/// * `writable`：现在可以正式发起纯文本 Queue Send；
/// * `reason`：不可写时的受控原因词（`OC_INSTANCE_OWNERSHIP_UNVERIFIED` 或
///   `OC_ROUTE_WINDOW_MISMATCH`）；
/// * `version`：既有逐窗路由存在且与当前目标全等时的真实版本；首次发送前为
///   `None`（不得因此阻止可写）；
/// * `blocked`：不可写（未准入/桥未确认/generation 未就绪，或逐窗路由不匹配）；
/// * `binding_required`：**公共归属**未证（无本次即时证据 / 本代未就绪 / 桥未
///   确认 / 连接归属未证，或身份缺证、逐窗路由不匹配），发布侧据此要求手机先
///   确认桌面绑定并整表关闭写能力。它与 `writable` **不同源**：某窗只缺 Send
///   准入时仍是 `writable == false`，但只要公共归属已证就**不得**置位——审批、
///   答题、停止、模式等独立获准的逐操作能力不能被 Send 连带禁用。
#[derive(Clone)]
pub(crate) struct WindowsViewRouteStatus {
    pub(crate) contract_fetch_failed: bool,
    pub(crate) writable: bool,
    pub(crate) reason: Option<&'static str>,
    pub(crate) version: Option<i64>,
    pub(crate) blocked: bool,
    pub(crate) binding_required: bool,
}

/// 一次 `/view` 路由裁决的完整身份。只有逐字段全等（同一窗、同一服务代际、
/// 同一地址/目录/project）才算「上次已验证」；Busy 只允许继承同身份结论，
/// 绝不跨窗、跨代或按裸 SID 复用。
#[derive(Clone, PartialEq, Eq)]
struct WindowsViewRouteIdentity {
    route: crate::database::dao::opencode_windows_window_routes::RouteKey,
    window_started_at_ms: i64,
    target: NativeTarget,
    service_creation: u64,
    service_address: std::net::SocketAddr,
    location: String,
    project_id: String,
}

impl WindowsViewRouteIdentity {
    fn new(
        session_id: &str,
        window: &super::super::binding_gate::LockedWindow,
        creation: u64,
        target: &NativeTarget,
        peer: VerifiedPeer,
        location: &str,
        project_id: Option<&str>,
    ) -> Option<Self> {
        // 身份只从本次已验证的窗口/目标构造；缺证不补、不猜。
        let project_id = project_id.filter(|value| !value.is_empty())?;
        Some(Self {
            route: verified_route_key(session_id, window, creation)?,
            window_started_at_ms: window.started_at_ms,
            target: target.clone(),
            service_creation: peer.creation,
            service_address: peer.address,
            location: location.to_owned(),
            project_id: project_id.to_owned(),
        })
    }
}

/// `/view` 路由裁决的三态。锁忙/读错既不是换代也不是无行：
/// * `Current`：读到明确事实（行匹配，或明确无行）；
/// * `Invalid`：明确不符（换窗/换代/非 active/版本非法）；
/// * `Busy`：读不到（连接锁忙/数据库暂不可用），不是证据。
enum WindowsRouteAdjudication {
    Current(WindowsViewRouteStatus),
    Invalid(WindowsViewRouteStatus),
    Busy(WindowsViewRouteStatus),
}

impl ReadEvidence {
    /// 本次已发布读取证据对应的队列身份。
    ///
    /// **全部证明字段齐备**（窗口 key、boot、创建代际、服务创建代际/地址、目录、
    /// project_id、window_identity）才构造完整逐窗身份；缺一即保持旧凭据格式
    /// （`window_identity` / `project_id` 均 None），绝不用部分证据拼身份、也绝不
    /// 提升未证字段。旧格式身份不会登记凭据（`current_route` 缺证即返回 None）。
    fn queue_identity(
        &self,
        target: &NativeTarget,
    ) -> Option<crate::database::dao::opencode_outbox::WindowsQueueIdentity> {
        let project_id = self.project_id.as_deref().filter(|id| !id.is_empty());
        let window_identity = self.window_identity.as_deref().filter(|id| !id.is_empty());
        let boot = self.window.boot.as_deref().filter(|boot| !boot.is_empty());
        let complete = self.window.pid != 0
            && self.window.started_at_ms > 0
            && self.creation != 0
            && self.peer.creation != 0
            && !self.location.is_empty();
        Some(match (complete, boot, window_identity, project_id) {
            (true, Some(boot), Some(window_identity), Some(project_id)) => windows_queue_identity(
                target,
                self.window.pid,
                self.window.started_at_ms,
                boot,
                self.creation,
                self.peer.creation,
                self.peer.address,
                &self.location,
                window_identity,
                project_id,
            ),
            _ => crate::database::dao::opencode_outbox::WindowsQueueIdentity {
                target: target.clone(),
                window_pid: self.window.pid,
                window_started_at_ms: self.window.started_at_ms,
                window_boot: self.window.boot.clone().unwrap_or_default(),
                window_creation: self.creation,
                service_creation: self.peer.creation,
                service_address: self.peer.address,
                location: self.location.clone(),
                // 旧调用链没有完整逐窗证据，保留旧凭据格式，不得提升为新身份。
                window_identity: None,
                project_id: None,
            },
        })
    }
}

/// 冻结核验通过的同一份目标证据。冷缓存读取、绑定与发布只能消费本结构，
/// 不得重新发现来源；任一失效都保持零共享发布。
struct VerifiedFrozenTarget {
    descriptor: ServiceDescriptor,
    peer: VerifiedPeer,
    scope: String,
    location: String,
    window: super::super::binding_gate::LockedWindow,
    window_creation: u64,
}

/// 冻结核验的用途。凭据证据的强度必须按**冻结版本与用途**区分，不能用一种证据
/// 冒充另一种：
///
/// * [`FrozenVerifyPurpose::ReadOnly`]：原 ID 只读核对。可证明的 v1 只用原算法
///   （无密钥口令摘要）与原本窗/服务证据比对，**不得**补算 v2 指纹；
/// * [`FrozenVerifyPurpose::Dispatch`]：派发/续派入口。只接受 v2 安装级 HMAC
///   证据；v1 在这里即使调用方漏检也一律拒绝。
#[derive(Clone, Copy, PartialEq, Eq)]
enum FrozenVerifyPurpose {
    ReadOnly,
    Dispatch,
}

/// 冻结的动作目标只保存稳定身份，不存口令、瞬态令牌或内存修订。
#[derive(serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct WindowsSendBinding {
    version: u8,
    target: NativeTarget,
    window: super::super::binding_gate::LockedWindow,
    window_creation: u64,
    service_creation: u64,
    service_address: std::net::SocketAddr,
    explicit: bool,
    location: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_id: Option<String>,
    route_version: i64,
    /// 凭据口令值的非秘密指纹。旧行缺该字段时保持冻结，不回填。
    #[serde(default)]
    credential: Option<String>,
}

impl NativeHub {
    /// 仅核对库内原窗，不查当前路由，不赋予派发资格。
    pub(in crate::services::opencode_native) fn frozen_queue_binding_matches(
        raw: &str,
        identity: &crate::database::dao::opencode_outbox::WindowsQueueIdentity,
        version: i64,
    ) -> bool {
        let Ok(saved) = serde_json::from_str::<WindowsSendBinding>(raw) else {
            return false;
        };
        let Some(key) = verified_route_key(
            &saved.target.session_id,
            &saved.window,
            saved.window_creation,
        ) else {
            return false;
        };
        let Some(project) = saved.project_id.filter(|p| !p.is_empty()) else {
            return false;
        };
        matches!(saved.version, 1 | 2)
            && version > 0
            && saved.route_version == version
            && *identity
                == windows_queue_identity(
                    &saved.target,
                    saved.window.pid,
                    saved.window.started_at_ms,
                    &key.window_boot,
                    saved.window_creation,
                    saved.service_creation,
                    saved.service_address,
                    &saved.location,
                    &key.window_identity,
                    &project,
                )
    }
}

/// 旧 v1 冻结行的口令指纹。**只用于原 ID 只读核对**，不得作为续派或写权证据。
fn legacy_credential_id(descriptor: &ServiceDescriptor) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"tuvis-opencode-windows-credential-v1\x00");
    h.update(descriptor.endpoint.as_str().as_bytes());
    h.update(b"\x00");
    h.update(descriptor.password.as_bytes());
    h.finalize()[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(super) struct WindowsSourceState {
    source: Arc<Source>,
    revision: u64,
    last_view: std::time::Instant,
    entries: HashMap<WindowsWindowKey, Entry>,
    windows: HashMap<WindowsWindowKey, ReadEvidence>,
    /// 同身份上次**已验证**的 `/view` 路由裁决：只在数据库读不到（Busy）时
    /// 保留展示，不冒充换代、不触发重投。身份不符即不命中（不跨窗/跨代）。
    last_verified_view_route: Option<(WindowsViewRouteIdentity, WindowsViewRouteStatus)>,
    pump: Option<Arc<watch::Sender<bool>>>,
}

/// 已发布并再次核验的同窗口/同服务展示元数据。
///
/// 只读展示快照：仅由已发布并再次核验的同窗口、同服务快照产生，不是写授权——
/// 消费方不得据此放行任何写操作；缺同窗同创建代证据时保持未知。
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct WindowsBoundDisplayMetadata {
    pub(crate) project_id: Option<String>,
    /// 没有读取到消息页才允许同作用域保留摘要；已确认空页和冲突页都不得继承。
    pub(crate) summary_unavailable: bool,
    pub(crate) summary_state: OpenCodeSummaryState,
    pub(crate) title: Option<String>,
    pub(crate) last_message: Option<String>,
    pub(crate) last_message_role: Option<String>,
    pub(crate) last_activity_at: Option<String>,
    pub(crate) runtime_state: String,
    /// 该绑定已核验的会话目录（canonical location），不是窗口参数猜测。
    pub(crate) location: String,
}

/// 展示元数据缓存的完整窗键：session_id + pid + 进程创建时刻（FILETIME）+ boot。
///
/// 与 [`WindowsWindowKey`] 有意区分：后者以 `started_at_ms` 参与索引；这里按任务
/// 契约使用观察冻结的 `process_creation`。entry 内另存 `identity`（含启动时刻的
/// 窗口哈希）做二次核验，两个字段任一不符都不会命中。
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(super) struct WindowsDisplayKey {
    session_id: String,
    pid: u32,
    process_creation: u64,
    boot: String,
}

impl WindowsDisplayKey {
    fn from_opened(window: &crate::monitor::opencode_observation::WindowsOpened) -> Option<Self> {
        Some(Self {
            session_id: window.session_id.clone(),
            pid: window.pid,
            process_creation: window.process_creation,
            boot: window.boot.clone()?,
        })
    }
}

/// 缓存条目的服务代际：换代时预拉失败只作废「同代际」的旧条目，不能误删
/// 已被新代际 `/view` 覆盖的数据。
#[derive(Clone, PartialEq, Eq, Debug)]
struct WindowsDisplayGeneration {
    runtime: RuntimeKey,
    service_creation: u64,
    peer: Option<VerifiedPeer>,
}

/// 仅标记摘要来源。标题、时间和运行态按各自的新事实处理。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WindowsDisplayAuthority {
    FullView,
    Prefetch,
}

struct WindowsDisplayEntry {
    // 展示先发布。异步终验仅可在同一写序且未被热复核撤销时签发一次。
    #[cfg(target_os = "macos")]
    archive_pending: bool,
    #[cfg(target_os = "macos")]
    archive: Option<board_archive::Proof>,
    /// 窗口身份哈希（pid + 启动时刻 + process_creation + boot），防止同窗键不同代际串用。
    identity: String,
    generation: WindowsDisplayGeneration,
    metadata: WindowsBoundDisplayMetadata,
    /// 该条目由哪条写路径产生（`FullView` 权威 / 轻量预拉）。
    authority: WindowsDisplayAuthority,
    /// 缓存单调写入序号：每次写入严格递增。预拉在异步读开始前捕获起始值，
    /// 回写时据此判定「读写之间缓存是否已被推进」（迟到的预拉不得覆盖）。
    write_seq: u64,
    /// 该条目的最近一次**核验**时刻（预拉或发布写入）；与 `touched` 分开：
    /// 看板读取只推进 LRU，不推迟下一次服务代际复核。
    fetched_at: std::time::Instant,
    touched: std::time::Instant,
}

/// 预拉异步读开始前捕获的缓存起始状态（哪个条目版本、哪个服务代际）。
struct WindowsDisplayPrefetchStart {
    /// 空缓存也有独立版本，禁止一次删除后又把旧的空位当作当前空位。
    version: u64,
    identity: Option<String>,
    #[cfg(target_os = "macos")]
    archive_pending: bool,
    /// 启动时该窗键的写入版本；启动时尚无条目则为 `None`。
    write_seq: Option<u64>,
    /// 启动时该窗键条目的服务代际；无条目则为 `None`。
    generation: Option<WindowsDisplayGeneration>,
}

/// 与正文缓存分开保留。剪枝不等于拒读，失联帧可继续引用已核实的内容。
/// 活动/失联行只带弱引用，不回查当前窗口，也不让退役版本复活。
struct DisplayVersion {
    order: u64,
    lease: Arc<()>,
    identity: Option<String>,
}

/// 看板展示元数据的有界缓存。
///
/// 生命周期独立于逐窗订阅：详情页 SSE 断连 30 秒后条目回收不影响这里。容量上限
/// [`WINDOWS_DISPLAY_CACHE_CAPACITY`]，超出按最久未命中（`touched`）逐出；窗口从
/// 新鲜观察中消失时由预拉入口剪枝（观察为空时不剪，避免观察器瞬时不可用误清）。
/// 条目不是 TTL 失效：`fetched_at` 只决定多久重新**核验**一次（发现服务真实换代
/// 时替换/失效旧值），标题与摘要本身不因时间流逝被清空。
#[derive(Default)]
pub(super) struct WindowsDisplayMetadataCache {
    entries: HashMap<WindowsDisplayKey, WindowsDisplayEntry>,
    versions: HashMap<WindowsDisplayKey, DisplayVersion>,
    /// 在飞去重：值为本次任务的唯一令牌（Arc 身份）。守卫只删除自己那次登记，
    /// 防止「窗口短暂消失 → 剪枝清标记 → 重新排队」时旧任务误删新任务标记。
    in_flight: HashMap<WindowsDisplayKey, Arc<()>>,
    /// 全局单调写入序号（捕获顺序的严格全序）：每次写入缓存时推进，预拉用它
    /// 判定异步读期间是否已有更新写入。
    next_write_seq: u64,
}

const WINDOWS_DISPLAY_CACHE_CAPACITY: usize = 64;
/// 同一窗键的服务代际复核间隔：看板拍内到点才重新预拉，未到点零网络开销。
const WINDOWS_DISPLAY_REFRESH_INTERVAL: Duration = Duration::from_secs(2);
/// 冷启动首拉的**整次请求**单一绝对截止（Task 6）：只覆盖「无缓存且未在飞」
/// 的窗口，不随窗口数放大。命中截止立即按已有缓存出卡；预拉写完后由下一次
/// 看板拍显示。
pub(crate) const WINDOWS_DISPLAY_COLD_PREFETCH_BUDGET: Duration = Duration::from_millis(300);
const WINDOWS_DISPLAY_PREFETCH_TIMEOUT: Duration = Duration::from_secs(3);

impl WindowsDisplayMetadataCache {
    /// 当前缓存与额外一批空位/失联窗各留一个容量。淘汰只能让旧读失效，不复用旧序号。
    fn advance_version(
        &mut self,
        key: &WindowsDisplayKey,
        identity: Option<&str>,
        retain: bool,
    ) -> u64 {
        let order = self.advance_write_seq();
        if let Some(version) = self.versions.get_mut(key) {
            version.order = order;
            version.identity = identity.map(str::to_owned);
            if !retain {
                version.lease = Arc::new(());
            }
            return order;
        }
        if self.versions.len() >= WINDOWS_DISPLAY_CACHE_CAPACITY * 2 {
            let oldest = self
                .versions
                .iter()
                .filter(|(k, _)| !self.entries.contains_key(*k))
                .min_by_key(|(_, v)| v.order)
                .map(|(k, _)| k.clone());
            if let Some(oldest) = oldest {
                self.versions.remove(&oldest);
            }
        }
        self.versions.insert(
            key.clone(),
            DisplayVersion {
                order,
                lease: Arc::new(()),
                identity: identity.map(str::to_owned),
            },
        );
        order
    }

    fn begin_write(
        &mut self,
        key: &WindowsDisplayKey,
        identity: &str,
        generation: &WindowsDisplayGeneration,
        metadata: &WindowsBoundDisplayMetadata,
    ) -> u64 {
        let retain = self.entries.get(key).is_some_and(|old| {
            old.identity == identity
                && old.generation == *generation
                && old.metadata.location == metadata.location
                && old.metadata.project_id == metadata.project_id
                && (old.metadata == *metadata
                    || metadata.summary_state == OpenCodeSummaryState::Text)
        });
        self.advance_version(key, Some(identity), retain)
    }

    /// 只保留完整窗键仍在新观察里的条目；`fresh` 为空（观察器可能瞬时不可用）
    /// 时保持条目不动——它们只可能被同窗键命中，且有容量上限兜底。
    fn prune(&mut self, fresh: &[WindowsDisplayKey]) {
        if fresh.is_empty() {
            return;
        }
        // 只剪枝**已缓存条目**；`in_flight` 登记只能由对应的预拉守卫释放。
        // 用某次请求的窗口集剪在飞登记会让并发等待者提前返回、同窗重复预拉。
        let fresh: HashSet<&WindowsDisplayKey> = fresh.iter().collect();
        self.entries.retain(|key, _| fresh.contains(key));
    }

    /// 挑选本次要预拉的窗口并登记在飞去重（调用方须已 [`Self::prune`]）。
    ///
    /// 首次读取与到期复核共用相同的窗口键。同窗键在飞时一律跳过——并发看板请求不会重复
    /// 打原生服务。容量按在飞上限硬约束。
    fn queue_due_targets(
        &mut self,
        windows: &[crate::monitor::opencode_observation::WindowsOpened],
    ) -> Vec<(WindowsDisplayKey, Arc<()>, WindowsDisplayPrefetchTarget)> {
        let mut queued: Vec<(WindowsDisplayKey, Arc<()>, WindowsDisplayPrefetchTarget)> =
            Vec::new();
        for window in windows {
            let Some(key) = WindowsDisplayKey::from_opened(window) else {
                continue;
            };
            let due = match self.entries.get(&key) {
                Some(entry) => entry.fetched_at.elapsed() >= WINDOWS_DISPLAY_REFRESH_INTERVAL,
                None => true,
            };
            if !due || self.in_flight.contains_key(&key) {
                continue;
            }
            if self.in_flight.len() >= WINDOWS_DISPLAY_CACHE_CAPACITY {
                break;
            }
            let Some(target) = WindowsDisplayPrefetchTarget::from_opened(window) else {
                continue;
            };
            let token = Arc::new(());
            self.in_flight.insert(key.clone(), Arc::clone(&token));
            queued.push((key, token, target));
        }
        queued
    }

    /// 超出容量时逐出最久未被读取的条目（LRU；容量是硬上限，不因保护集放大）。
    fn enforce_capacity(&mut self) {
        while self.entries.len() > WINDOWS_DISPLAY_CACHE_CAPACITY {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.touched)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }

    /// 推进并返回缓存写入序号（单调；用于迟到预拉的条件写判定）。
    fn advance_write_seq(&mut self) -> u64 {
        self.next_write_seq += 1;
        self.next_write_seq
    }
}

/// 仅测试：惰性 hub 夹具（不发现、不连 HTTP）。展示缓存单测与看板冷启动用例
/// （windows_projection_tests.rs）共用同一构造，保证「不碰真实原生服务」。
#[cfg(test)]
pub(super) fn display_hub_for_prefetch_tests() -> NativeHub {
    NativeHub::with_sources(
        DeviceStore::memory(),
        DiscoveryInput {
            state_file: "unused-state".into(),
            home: "unused-home".into(),
        },
        Arc::new(|_| None),
        None,
        None,
    )
}

#[cfg(test)]
pub(super) mod display_cache_tests {
    use super::*;

    fn key(pid: u32, creation: u64, boot: &str) -> WindowsDisplayKey {
        WindowsDisplayKey {
            session_id: "same-session".into(),
            pid,
            process_creation: creation,
            boot: boot.into(),
        }
    }

    fn entry(title: &str, touched: std::time::Instant) -> WindowsDisplayEntry {
        WindowsDisplayEntry {
            #[cfg(target_os = "macos")]
            archive_pending: false,
            #[cfg(target_os = "macos")]
            archive: None,
            identity: "identity".into(),
            generation: WindowsDisplayGeneration {
                runtime: RuntimeKey {
                    service_id: "service".into(),
                    pid: 1,
                    started_at_ms: 1,
                },
                peer: None,
                service_creation: 1,
            },
            metadata: WindowsBoundDisplayMetadata {
                project_id: None,
                summary_unavailable: true,
                summary_state: Default::default(),
                title: Some(title.into()),
                last_message: None,
                last_message_role: None,
                last_activity_at: None,
                runtime_state: "unknown".into(),
                location: "project".into(),
            },
            authority: WindowsDisplayAuthority::Prefetch,
            write_seq: 0,
            fetched_at: touched,
            touched,
        }
    }

    fn generation(service_creation: u64) -> WindowsDisplayGeneration {
        WindowsDisplayGeneration {
            runtime: RuntimeKey {
                service_id: "service".into(),
                pid: 1,
                started_at_ms: 1,
            },
            peer: None,
            service_creation,
        }
    }

    fn metadata(title: &str, message: Option<&str>) -> WindowsBoundDisplayMetadata {
        WindowsBoundDisplayMetadata {
            project_id: None,
            summary_unavailable: message.is_none(),
            summary_state: if message.is_some() {
                OpenCodeSummaryState::Text
            } else {
                OpenCodeSummaryState::Unknown
            },
            title: Some(title.into()),
            last_message: message.map(str::to_owned),
            last_message_role: message.map(|_| "assistant".to_owned()),
            last_activity_at: None,
            runtime_state: if message.is_some() {
                "idle".into()
            } else {
                "unknown".into()
            },
            location: "project".into(),
        }
    }

    pub(super) fn display_hub() -> NativeHub {
        display_hub_for_prefetch_tests()
    }

    #[test]
    fn r3_board_snapshot_prefetch_on_plain_scan_thread() {
        let _serial = crate::services::opencode_native::windows_projection_test_serial_for_tests();
        let _guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::reset_for_test();
        let frame = crate::adapter::scan_bus::publish_window_fixture(&[(11, "boot", "ses_a")]);
        let window = frame.opencode_windows.active[0].opened();
        let hub = display_hub();
        hub.set_windows_display_prefetch_test_response_for_tests(
            Duration::ZERO,
            Some("原生标题".into()),
            "running",
        );
        assert!(tokio::runtime::Handle::try_current().is_err());
        hub.windows_wait_for_cold_display_prefetch(std::slice::from_ref(&window));
        assert_eq!(hub.windows_display_prefetch_test_hits_for_tests(), 1);
        let metadata = hub.inner.windows_cached_display_metadata(&window).unwrap();
        assert_eq!(metadata.title.as_deref(), Some("原生标题"));
        assert_eq!(metadata.runtime_state, "running");
        hub.clear_windows_display_prefetch_test_response_for_tests();
    }

    #[test]
    fn r3_board_snapshot_summary_page_evidence_on_desktop() {
        use crate::adapter::scan_bus;
        use serde_json::json;
        let _guard = scan_bus::test_guard();
        scan_bus::reset_for_test();
        let native = json!({"id":"ses_X","title":"  ","time":{"updated":1234,"busy":100}});
        let oversized = vec![json!({"type":"idle"}); 21];
        for (page, expected) in [
            (None, "unknown"),
            (Some(json!({"data":[]})), "empty"),
            (
                Some(json!({"data":[],"cursor":{"previous":null,"next":null}})),
                "empty",
            ),
            (Some(json!({"data":[],"cursor":"more"})), "unknown"),
            (Some(json!({"data":[],"cursor":{}})), "unknown"),
            (Some(json!({"data":[],"sessionID":"other"})), "unknown"),
            (
                Some(json!({"data":[],"error":{"reason":"denied"}})),
                "unknown",
            ),
            (Some(json!({"data":null})), "unknown"),
            (Some(json!({"data":[false]})), "unknown"),
            (Some(json!({"data":[{}]})), "unknown"),
            (Some(json!({"data":oversized})), "unknown"),
            (
                Some(json!({"data":[{"type":"user","sessionID":"other","text":"x"}]})),
                "unknown",
            ),
            (
                Some(
                    json!({"data":[{"type":"user","text":"a","time":{"created":1}},{"type":"idle","time":{"created":2}}]}),
                ),
                "unknown",
            ),
            (
                Some(
                    json!({"data":[{"type":"user","id":"m","text":"a"},{"type":"user","id":"m","text":"b"}]}),
                ),
                "unknown",
            ),
            (Some(json!({"data":[{"type":"idle"}]})), "noText"),
            (
                Some(json!({"data":[{"type":"user","files":[{"name":"image.png"}]}]})),
                "noText",
            ),
            (
                Some(json!({"data":[{"type":"user","text":"正文"}]})),
                "text",
            ),
        ] {
            let metadata = board_display_metadata(&native, "ses_X", "project", page.as_ref());
            scan_bus::publish_window_fixture_with(&[(31, "a", "ses_X")], |rows, windows| {
                apply_board_display(&mut rows[0], &mut windows.active[0], metadata);
            });
            let wire = json!(scan_bus::current_snapshot_read());
            let row = &wire["data"]["sessions"][0];
            assert_eq!(row["summaryState"], expected, "{page:?}");
            assert!(row["title"].is_null());
            assert_eq!(row["runtimeStateKnown"], true);
            assert_eq!(
                row["lastMessage"].as_str(),
                (expected == "text").then_some("正文")
            );
        }
        scan_bus::reset_for_test();
    }

    #[test]
    fn r3_board_snapshot_mobile_snapshot_native_page_and_runtime() {
        let _guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::reset_for_test();
        let frame = crate::adapter::scan_bus::publish_window_fixture(&[(31, "a", "ses_X")]);
        let mut row = frame.data.sessions[0].clone();
        let mut window = frame.opencode_windows.active[0].clone();
        let native =
            serde_json::json!({"data":{"id":"ses_X","title":"最新标题","time":{"updated":10000}}});
        let records = serde_json::json!({"data":[
            {"type":"idle","outcome":"succeeded","sessionID":"ses_X","time":{"created":3000}},
            {"type":"user","text":"最近消息","sessionID":"ses_X","time":{"created":2000}},
            {"type":"user","text":"过往消息","sessionID":"ses_X","time":{"created":1000}}
        ]});
        let metadata = board_display_metadata(&native, "ses_X", "/tmp/项目", Some(&records));
        assert_eq!(metadata.runtime_state, "idle:succeeded");
        apply_board_display(&mut row, &mut window, metadata);
        assert_eq!(row.title.as_deref(), Some("最新标题"));
        assert_eq!(row.project_name, "项目");
        assert!(row.project_path.is_empty(), "展示目录不改变写入或文件目标");
        assert_eq!(row.last_message.as_deref(), Some("最近消息"));
        assert_eq!(row.last_message_role.as_deref(), Some("user"));
        assert!(window.runtime_state_known);
        let mut other = records;
        other["data"][0]["sessionID"] = serde_json::json!("ses_other");
        let rejected = board_display_metadata(&native, "ses_X", "/tmp/项目", Some(&other));
        assert!(rejected.last_message.is_none());
        assert_eq!(rejected.runtime_state, "unknown");
        assert!(rejected.last_activity_at.is_some(), "updated 不是状态证据");
        let mut running = native;
        running["data"]["time"]["busy"] = serde_json::json!(12000);
        let trusted = board_display_metadata(&running, "ses_X", "/tmp/项目", None);
        assert_eq!(trusted.runtime_state, "running");
        running["data"]["time"]["idle"] = serde_json::json!(13000);
        assert_eq!(
            board_display_metadata(&running, "ses_X", "/tmp/项目", None).runtime_state,
            "idle"
        );
        crate::adapter::scan_bus::reset_for_test();
    }

    #[test]
    fn r3_board_snapshot_mobile_snapshot_cold_batch_has_one_deadline() {
        let _serial = crate::services::opencode_native::windows_projection_test_serial_for_tests();
        let _guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::reset_for_test();
        let frame = crate::adapter::scan_bus::publish_window_fixture(&[
            (11, "a", "ses_X"),
            (12, "b", "ses_X"),
        ]);
        let hub = Arc::new(display_hub());
        hub.set_windows_display_prefetch_test_response_for_tests(
            Duration::from_millis(650),
            Some("旧代标题".into()),
            "running",
        );
        let run = |hub: &NativeHub| {
            let mut windows = frame.opencode_windows.clone();
            let mut sessions = frame.data.sessions.clone();
            hub.merge_board_display(&mut sessions, &mut windows);
            assert!(windows.active.iter().all(|w| !w.runtime_state_known));
        };
        let start = std::time::Instant::now();
        std::thread::scope(|s| {
            let other = s.spawn(|| run(&hub));
            run(&hub);
            other.join().unwrap();
        });
        assert!(
            start.elapsed() < Duration::from_millis(550),
            "整批等待不能按窗口数累加"
        );
        assert_eq!(hub.windows_display_prefetch_test_hits_for_tests(), 2);
        let replacement = crate::adapter::scan_bus::publish_window_fixture(&[(11, "new", "ses_X")]);
        std::thread::sleep(Duration::from_millis(450));
        let old = &frame.opencode_windows.active[0].opened();
        let new = &replacement.opencode_windows.active[0].opened();
        assert!(hub.inner.windows_cached_display_metadata(old).is_some());
        assert!(hub.inner.windows_cached_display_metadata(new).is_none());
        hub.clear_windows_display_prefetch_test_response_for_tests();
        crate::adapter::scan_bus::reset_for_test();
    }

    #[test]
    fn complete_window_identity_isolated_and_pruned_by_fresh_observation() {
        let mut cache = WindowsDisplayMetadataCache::default();
        let keys = [
            key(1, 1, "a"),
            key(2, 1, "a"),
            key(1, 2, "a"),
            key(1, 1, "b"),
        ];
        for (index, key) in keys.iter().enumerate() {
            cache.entries.insert(
                key.clone(),
                entry(&index.to_string(), std::time::Instant::now()),
            );
        }
        assert_eq!(cache.entries.len(), 4);
        for (index, key) in keys.iter().enumerate() {
            assert_eq!(
                cache.entries[key].metadata.title.as_deref(),
                Some(index.to_string().as_str())
            );
        }
        cache.prune(&[]);
        assert_eq!(cache.entries.len(), 4, "空观察不得误删");
        cache.prune(&keys[1..]);
        assert!(!cache.entries.contains_key(&keys[0]));
        assert_eq!(cache.entries.len(), 3);
    }

    #[test]
    fn busy_state_lock_returns_only_matching_verified_metadata() {
        let hub = NativeHub::with_sources(
            DeviceStore::memory(),
            DiscoveryInput {
                state_file: "unused-state".into(),
                home: "unused-home".into(),
            },
            Arc::new(|_| None),
            None,
            None,
        );
        let window = crate::monitor::opencode_observation::WindowsOpened {
            session_id: "same-session".into(),
            directory: None,
            identity: "identity".into(),
            pid: 1,
            process_creation: 1,
            boot: Some("a".into()),
        };
        hub.inner
            .windows_display_metadata
            .lock()
            .unwrap()
            .entries
            .insert(
                key(1, 1, "a"),
                entry("verified title", std::time::Instant::now()),
            );
        let _state = hub.inner.state.lock().unwrap();
        let result = hub
            .windows_bound_display_metadata(&window)
            .expect("锁忙时保留已核验值");
        assert_eq!(result.title.as_deref(), Some("verified title"));
        let other = crate::monitor::opencode_observation::WindowsOpened {
            identity: "other".into(),
            ..window
        };
        assert!(hub.windows_bound_display_metadata(&other).is_none());
    }

    #[test]
    fn capacity_evicts_least_recently_touched_entry() {
        let mut cache = WindowsDisplayMetadataCache::default();
        let now = std::time::Instant::now();
        for index in 0..=WINDOWS_DISPLAY_CACHE_CAPACITY {
            let touched =
                now - Duration::from_secs((WINDOWS_DISPLAY_CACHE_CAPACITY - index) as u64);
            cache
                .entries
                .insert(key(index as u32, 1, "a"), entry("title", touched));
        }
        cache.entries.get_mut(&key(0, 1, "a")).unwrap().touched = now + Duration::from_secs(1);
        cache.enforce_capacity();
        assert_eq!(cache.entries.len(), WINDOWS_DISPLAY_CACHE_CAPACITY);
        assert!(cache.entries.contains_key(&key(0, 1, "a")));
        assert!(!cache.entries.contains_key(&key(1, 1, "a")));
    }

    #[test]
    fn late_prefetch_discarded_after_newer_full_view_publish() {
        let hub = display_hub();
        let window_key = key(1, 1, "a");
        // 预拉启动：缓存为空（起始版本 None）。
        let start = hub.inner.windows_display_prefetch_start(&window_key);
        assert_eq!(start.write_seq, None);
        // 异步读期间 `/view` 全量发布新代际 + 完整摘要。
        hub.inner.remember_windows_display_metadata(
            window_key.clone(),
            "identity".into(),
            generation(2),
            metadata("view title", Some("view summary")),
        );
        // 预拉迟到返回（旧代际、无消息）：必须整体丢弃。
        hub.inner.remember_prefetched_windows_display_metadata(
            window_key.clone(),
            "identity".into(),
            generation(1),
            metadata("stale prefetch", None),
            &start,
        );
        let cache = hub.inner.windows_display_metadata.lock().unwrap();
        let entry = &cache.entries[&window_key];
        assert_eq!(entry.authority, WindowsDisplayAuthority::FullView);
        assert_eq!(entry.generation, generation(2));
        assert_eq!(entry.metadata.title.as_deref(), Some("view title"));
        assert_eq!(entry.metadata.last_message.as_deref(), Some("view summary"));
        assert_eq!(entry.metadata.runtime_state, "idle");
    }

    #[test]
    fn late_prefetch_discarded_after_concurrent_write_advances_entry() {
        let hub = display_hub();
        let window_key = key(1, 1, "a");
        hub.inner.remember_prefetched_windows_display_metadata(
            window_key.clone(),
            "identity".into(),
            generation(1),
            metadata("old generation", None),
            &hub.inner.windows_display_prefetch_start(&window_key),
        );
        // A 预拉启动时捕获到 old generation 的写入版本。
        let start = hub.inner.windows_display_prefetch_start(&window_key);
        assert!(start.write_seq.is_some());
        // 读期间新代际预拉写入同窗键（推进写入版本）。
        hub.inner.remember_prefetched_windows_display_metadata(
            window_key.clone(),
            "identity".into(),
            generation(2),
            metadata("new generation", None),
            &start,
        );
        // A 的旧代际结果迟到：版本已变，禁止覆盖。
        hub.inner.remember_prefetched_windows_display_metadata(
            window_key.clone(),
            "identity".into(),
            generation(1),
            metadata("late old generation", None),
            &start,
        );
        let cache = hub.inner.windows_display_metadata.lock().unwrap();
        let entry = &cache.entries[&window_key];
        assert_eq!(entry.generation, generation(2));
        assert_eq!(entry.metadata.title.as_deref(), Some("new generation"));
    }

    #[cfg(unix)]
    #[test]
    fn r3_board_snapshot_fix1_symlink_alias_rejected_before_summary() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let alias = temp.path().join("alias");
        std::fs::create_dir(&project).unwrap();
        std::os::unix::fs::symlink(&project, &alias).unwrap();
        assert_eq!(
            project.canonicalize().unwrap(),
            alias.canonicalize().unwrap()
        );
        let dir = project.to_str().unwrap();
        assert_eq!(display_directory(Some(dir), dir).unwrap(), dir);
        assert_eq!(display_directory(None, dir).unwrap(), dir);
        assert_eq!(
            display_directory(alias.to_str(), dir).unwrap_err().code,
            codes::OC_DIRECTORY_MISMATCH
        );
    }

    #[test]
    fn r3_board_snapshot_fix1_scope_change_cannot_inherit_summary() {
        let hub = display_hub();
        let key = key(1, 1, "a");
        let session = |project: &str| serde_json::json!({"id":"same-session","projectID":project,"title":"title","time":{"busy":7}});
        let page = serde_json::json!({"data":[{"type":"user","text":"secret","sessionID":"same-session"}]});
        for (location, project) in [("different", "p1"), ("project", "p2"), ("project", "")] {
            let old =
                board_display_metadata(&session("p1"), "same-session", "project", Some(&page));
            assert_eq!(old.last_message.as_deref(), Some("secret"));
            hub.inner.remember_windows_display_metadata(
                key.clone(),
                "identity".into(),
                generation(1),
                old,
            );
            let start = hub.inner.windows_display_prefetch_start(&key);
            let next = board_display_metadata(&session(project), "same-session", location, None);
            hub.inner.remember_prefetched_windows_display_metadata(
                key.clone(),
                "identity".into(),
                generation(1),
                next,
                &start,
            );
            let cache = hub.inner.windows_display_metadata.lock().unwrap();
            assert_eq!(
                cache.entries[&key].metadata.last_message, None,
                "location={location}, project={project}"
            );
        }
    }

    #[test]
    fn r3_board_snapshot_summary_absence_cannot_renew_empty_or_revive_invalidated_text() {
        use serde_json::json;
        let hub = display_hub();
        let key = key(1, 1, "boot");
        let native = json!({"id":"same-session"});
        let read = |page: Option<Value>| {
            board_display_metadata(&native, "same-session", "project", page.as_ref())
        };
        let remember = |metadata| {
            hub.inner.remember_windows_display_metadata(
                key.clone(),
                "identity".into(),
                generation(1),
                metadata,
            )
        };
        let prefetch = |start: &WindowsDisplayPrefetchStart, metadata| {
            hub.inner.remember_prefetched_windows_display_metadata(
                key.clone(),
                "identity".into(),
                generation(1),
                metadata,
                start,
            )
        };
        let state = || {
            hub.inner.windows_display_metadata.lock().unwrap().entries[&key]
                .metadata
                .summary_state
        };
        for page in [json!({"data":[]}), json!({"data":[{"type":"idle"}]})] {
            remember(read(Some(page.clone())));
            assert_ne!(state(), OpenCodeSummaryState::Unknown);
            let start = hub.inner.windows_display_prefetch_start(&key);
            prefetch(&start, read(None));
            assert_eq!(state(), OpenCodeSummaryState::Unknown);
            remember(read(Some(page)));
            let start = hub.inner.windows_display_prefetch_start(&key);
            hub.inner.handle_display_failure(
                &key,
                &start,
                WindowsDisplayReadError::unresolved(NativeError::new(
                    codes::OC_TRANSPORT_TIMEOUT,
                    "timeout",
                )),
            );
            assert_eq!(state(), OpenCodeSummaryState::Unknown);
        }
        for code in [
            codes::OC_UNAUTHORIZED,
            codes::OC_SESSION_MISMATCH,
            codes::OC_GENERATION_MISMATCH,
        ] {
            remember(metadata("title", Some("trusted")));
            let start = hub.inner.windows_display_prefetch_start(&key);
            hub.inner.handle_display_failure(
                &key,
                &start,
                WindowsDisplayReadError::unresolved(NativeError::new(code, "rejected")),
            );
            assert!(prefetch(&start, metadata("late", Some("late"))).is_none());
            let fresh = hub.inner.windows_display_prefetch_start(&key);
            prefetch(&fresh, read(None));
            assert_eq!(state(), OpenCodeSummaryState::Unknown);
        }
    }

    #[test]
    fn r3_board_snapshot_fix1_info_401_clears_only_matching_entry() {
        let hub = display_hub();
        let key = key(1, 1, "a");
        let remember = |title| {
            hub.inner.remember_windows_display_metadata(
                key.clone(),
                "identity".into(),
                generation(1),
                metadata(title, Some("summary")),
            )
        };
        let fail = |start, code| {
            hub.inner.handle_display_failure(
                &key,
                start,
                WindowsDisplayReadError::unresolved(NativeError::new(code, "info")),
            )
        };
        remember("first");
        let start = hub.inner.windows_display_prefetch_start(&key);
        fail(&start, codes::OC_TRANSPORT_TIMEOUT);
        assert!(hub
            .inner
            .windows_display_metadata
            .lock()
            .unwrap()
            .entries
            .contains_key(&key));
        remember("newer view");
        fail(&start, codes::OC_UNAUTHORIZED);
        assert_eq!(
            hub.inner.windows_display_metadata.lock().unwrap().entries[&key]
                .metadata
                .title
                .as_deref(),
            Some("newer view")
        );
        let replaced = hub.inner.windows_display_prefetch_start(&key);
        hub.inner.remember_windows_display_metadata(
            key.clone(),
            "identity".into(),
            generation(2),
            metadata("new generation", Some("new")),
        );
        fail(&replaced, codes::OC_UNAUTHORIZED);
        {
            let cache = hub.inner.windows_display_metadata.lock().unwrap();
            let entry = &cache.entries[&key];
            assert_eq!(entry.generation, generation(2));
            assert_eq!(entry.metadata.last_message.as_deref(), Some("new"));
            assert_eq!(entry.metadata.summary_state, OpenCodeSummaryState::Text);
        }
        let latest = hub.inner.windows_display_prefetch_start(&key);
        fail(&latest, codes::OC_UNAUTHORIZED);
        assert!(!hub
            .inner
            .windows_display_metadata
            .lock()
            .unwrap()
            .entries
            .contains_key(&key));
    }

    #[test]
    fn r3_display_f1_unavailable_keeps_only_authorized_summary() {
        let hub = display_hub();
        let key = key(1, 1, "a");
        for (cause, expected) in [
            (codes::OC_TRANSPORT_FAILED, Some("trusted")),
            (codes::OC_RESPONSE_TOO_LARGE, Some("trusted")),
            (codes::OC_UNAUTHORIZED, None),
            (codes::OC_HTTP_STATUS, None),
        ] {
            hub.inner.remember_windows_display_metadata(
                key.clone(),
                "identity".into(),
                generation(1),
                metadata("title", Some("trusted")),
            );
            let start = hub.inner.windows_display_prefetch_start(&key);
            let read = board_display_result(
                &serde_json::json!({"id":"same-session"}),
                "same-session",
                "project",
                Err(NativeError::new(cause, "unavailable")),
            );
            hub.inner
                .remember_prefetched_windows_display_metadata(
                    key.clone(),
                    "identity".into(),
                    generation(1),
                    read,
                    &start,
                )
                .unwrap();
            let cache = hub.inner.windows_display_metadata.lock().unwrap();
            let m = &cache.entries[&key].metadata;
            assert_eq!(m.last_message.as_deref(), expected);
            assert_eq!(m.last_message_role.is_some(), expected.is_some());
            assert_eq!(
                m.summary_state,
                if expected.is_some() {
                    OpenCodeSummaryState::Text
                } else {
                    OpenCodeSummaryState::Unknown
                }
            );
        }
    }

    #[test]
    fn r3_display_f1_evicted_empty_slot_and_late_denial_cannot_reuse_version() {
        let hub = display_hub();
        let first = key(1, 1, "a");
        let old = hub.inner.windows_display_prefetch_start(&first);
        let other = key(1, 2, "b");
        hub.inner.remember_windows_display_metadata(
            other.clone(),
            "other".into(),
            generation(2),
            metadata("title", Some("other text")),
        );
        for pid in 2..=(WINDOWS_DISPLAY_CACHE_CAPACITY * 3) as u32 {
            hub.inner.windows_display_prefetch_start(&key(pid, 1, "a"));
        }
        {
            let cache = hub.inner.windows_display_metadata.lock().unwrap();
            assert!(cache.versions.len() <= WINDOWS_DISPLAY_CACHE_CAPACITY * 2);
            assert!(!cache.versions.contains_key(&first));
            assert!(cache.versions.contains_key(&other));
        }
        let current = hub.inner.windows_display_prefetch_start(&first);
        let publish = |start| {
            hub.inner.remember_prefetched_windows_display_metadata(
                first.clone(),
                "identity".into(),
                generation(1),
                metadata("title", Some("verified")),
                start,
            )
        };
        assert!(publish(&old).is_none());
        assert!(publish(&current).is_some());
        for start in [&old, &current] {
            hub.inner.handle_display_failure(
                &first,
                start,
                WindowsDisplayReadError::unresolved(NativeError::new(
                    codes::OC_UNAUTHORIZED,
                    "late",
                )),
            );
        }
        let cache = hub.inner.windows_display_metadata.lock().unwrap();
        assert_eq!(
            cache.entries[&first].metadata.last_message.as_deref(),
            Some("verified")
        );
        assert_eq!(
            cache.entries[&other].metadata.last_message.as_deref(),
            Some("other text")
        );
    }

    #[test]
    fn r3_display_f2_revoke_after_merge_before_freeze() {
        use crate::adapter::scan_bus;
        use crate::session::SessionStatus;
        let _guard = scan_bus::test_guard();
        scan_bus::reset_for_test();
        let hub = display_hub();
        let input = [
            (31, "a", "same-session"),
            (32, "b", "same-session"),
            (33, "c", "same-session"),
        ];
        let initial = scan_bus::publish_window_fixture(&input);
        let seed = |message: &str| {
            for w in &initial.opencode_windows.active {
                let mut meta = metadata("native title", Some(message));
                meta.runtime_state = "running".into();
                meta.last_activity_at = Some("2026-12-27T03:04:05Z".into());
                hub.inner.remember_windows_display_metadata(
                    WindowsDisplayKey::from_opened(&w.opened()).unwrap(),
                    w.identity.clone(),
                    warm_generation(),
                    meta,
                );
            }
        };
        let publish = |deny: bool| {
            scan_bus::publish_window_fixture_with(&input, |rows, windows| {
                hub.merge_board_display_with(
                    rows,
                    windows,
                    |_, _, _| true,
                    #[cfg(target_os = "macos")]
                    None,
                );
                assert!(windows.active.iter().all(|w| w.display_lease.is_some()));
                assert_eq!(rows[0].title.as_deref(), Some("native title"));
                assert_eq!(rows[0].status, SessionStatus::Processing);
                if deny {
                    // 已完成元数据复制，拒读发生在 LAST 下冻结之前。B 窗仍可信。
                    for index in [0, 2] {
                        let key = WindowsDisplayKey::from_opened(&windows.active[index].opened())
                            .unwrap();
                        let start = hub.inner.windows_display_prefetch_start(&key);
                        hub.inner.handle_display_failure(
                            &key,
                            &start,
                            WindowsDisplayReadError::unresolved(NativeError::new(
                                codes::OC_UNAUTHORIZED,
                                "denied",
                            )),
                        );
                    }
                    windows
                        .disconnected
                        .push((windows.active.remove(2), rows.remove(2)));
                }
            })
        };
        seed("before");
        let old = publish(false);
        let old_read = scan_bus::current_snapshot_read();
        let frozen = serde_json::json!(old_read);
        let current = publish(true);
        let remote = scan_bus::current_board_snapshot();
        let desktop = serde_json::json!(scan_bus::current_snapshot_read());
        assert!(current.version > old.version);
        assert_eq!(remote.version, current.version);
        assert_eq!(desktop["version"], current.version);
        assert_eq!((remote.data.total_count, remote.data.waiting_count), (2, 0));
        assert_eq!(remote.opencode_windows.disconnected.len(), 1);
        assert_eq!(remote.opencode_windows.active.len(), 2);
        let rows = &desktop["data"]["sessions"];
        assert_eq!(rows[1]["lastMessage"], "before");
        assert_eq!(rows[1]["runtimeStateKnown"], true);
        assert_eq!(rows[2]["windowDisconnected"], true);
        for (index, (w, row)) in [
            (
                2,
                (
                    &remote.opencode_windows.disconnected[0].0,
                    &remote.opencode_windows.disconnected[0].1,
                ),
            ),
            (
                0,
                (&remote.opencode_windows.active[0], &remote.data.sessions[0]),
            ),
        ] {
            assert_eq!(w.identity, old.opencode_windows.active[index].identity);
            assert_eq!(w.revision, current.version);
            assert_eq!(w.summary_state, OpenCodeSummaryState::Unknown);
            assert!(!w.runtime_state_known);
            assert_eq!(row.status, SessionStatus::Idle);
            assert!(
                row.title.is_none()
                    && row.last_message.is_none()
                    && row.last_message_role.is_none()
            );
            assert!(
                row.last_activity_at.is_empty()
                    && row.project_name.is_empty()
                    && row.project_path.is_empty()
            );
            assert_eq!(rows[index]["summaryState"], "unknown");
            assert_eq!(rows[index]["runtimeStateKnown"], false);
            assert_eq!(rows[index]["windowRevision"], current.version);
            assert!(rows[index]["title"].is_null() && rows[index]["lastMessage"].is_null());
        }
        assert_eq!(serde_json::json!(old_read), frozen);
        assert_eq!(old.data.sessions[0].last_message.as_deref(), Some("before"));
        seed("after");
        let recovered = publish(false);
        assert_eq!(
            recovered.data.sessions[0].last_message.as_deref(),
            Some("after")
        );
        assert_eq!(
            recovered.opencode_windows.active[0].summary_state,
            OpenCodeSummaryState::Text
        );
        scan_bus::reset_for_test();
    }

    #[test]
    fn r3_display_f1_lost_window_cannot_restore_revoked_display() {
        use crate::adapter::scan_bus;
        use crate::monitor::opencode_observation::{
            ObservationView, ResolvedObservation, WindowObservation,
        };
        let _guard = scan_bus::test_guard();
        scan_bus::reset_for_test();
        let hub = display_hub();
        let input = [(31, "a", "same-session"), (32, "b", "same-session")];
        let first = scan_bus::publish_window_fixture(&input);
        for w in &first.opencode_windows.active {
            hub.inner.remember_windows_display_metadata(
                WindowsDisplayKey::from_opened(&w.opened()).unwrap(),
                w.identity.clone(),
                warm_generation(),
                metadata("private title", Some("private text")),
            );
        }
        let prior = scan_bus::publish_window_fixture_with(&input, |rows, windows| {
            hub.merge_board_display_with(
                rows,
                windows,
                |_, _, _| true,
                #[cfg(target_os = "macos")]
                None,
            );
        });
        let mut view = ObservationView::default();
        for w in &prior.opencode_windows.active {
            view.disconnected.insert(
                w.pid,
                WindowObservation {
                    pid: w.pid,
                    started_at_ms: 1000,
                    observed_at_ms: 2000,
                    boot_id: w.boot.clone(),
                    process_creation: Some(w.process_creation),
                    route: ResolvedObservation::Retained {
                        session_id: w.session_id.clone(),
                        directory: None,
                    },
                },
            );
        }
        let lost = |previous| {
            scan_bus::publish_window_fixture_with(&[], |_, windows| {
                crate::monitor::opencode_parser::retain_disconnected(
                    windows,
                    &Default::default(),
                    &view,
                    2003,
                    previous,
                );
            })
        };
        let key =
            WindowsDisplayKey::from_opened(&prior.opencode_windows.active[0].opened()).unwrap();
        let start = hub.inner.windows_display_prefetch_start(&key);
        let before = lost(&prior);
        assert_eq!(
            before.opencode_windows.disconnected[0]
                .1
                .last_message
                .as_deref(),
            Some("private text")
        );
        hub.inner.handle_display_failure(
            &key,
            &start,
            WindowsDisplayReadError::unresolved(NativeError::new(codes::OC_UNAUTHORIZED, "denied")),
        );
        for old in [&prior, &before] {
            let after = lost(old);
            let rows = &after.opencode_windows.disconnected;
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[1].1.last_message.as_deref(), Some("private text"));
            assert_eq!(rows[0].0.summary_state, OpenCodeSummaryState::Unknown);
            assert!(
                rows[0].1.title.is_none()
                    && rows[0].1.last_message.is_none()
                    && rows[0].1.last_message_role.is_none()
            );
            assert!(rows[0].1.last_activity_at.is_empty());
            assert_eq!(after.data.total_count, 0);
        }
        scan_bus::reset_for_test();
    }

    fn denied_cold_prefetch(install_before_deny: bool) {
        let hub = display_hub();
        let key = key(1, 1, "a");
        let old = hub.inner.windows_display_prefetch_start(&key);
        if install_before_deny {
            hub.inner.remember_windows_display_metadata(
                key.clone(),
                "identity".into(),
                generation(1),
                metadata("view", Some("prior")),
            );
        }
        let denied = hub.inner.windows_display_prefetch_start(&key);
        hub.inner.handle_display_failure(
            &key,
            &denied,
            WindowsDisplayReadError::unresolved(NativeError::new(codes::OC_UNAUTHORIZED, "denied")),
        );
        let publish = |start| {
            hub.inner.remember_prefetched_windows_display_metadata(
                key.clone(),
                "identity".into(),
                generation(1),
                metadata("title", Some("text")),
                start,
            )
        };
        assert!(
            publish(&old).is_none(),
            "拒读后迟到的旧预拉不得重建同窗正文"
        );
        assert!(publish(&hub.inner.windows_display_prefetch_start(&key)).is_some());
    }

    #[test]
    fn r3_display_f1_cold_prefetch_view_insert_and_delete() {
        denied_cold_prefetch(true);
    }

    #[test]
    fn r3_display_f1_cold_prefetch_denied_before_any_publication() {
        denied_cold_prefetch(false);
    }

    fn warm_generation() -> WindowsDisplayGeneration {
        WindowsDisplayGeneration {
            peer: Some(VerifiedPeer {
                address: "127.0.0.1:4321".parse().unwrap(),
                pid: 1,
                creation: 1,
            }),
            ..generation(1)
        }
    }

    #[test]
    fn r3_board_snapshot_fix1_title_only_after_view_reaches_real_publication() {
        use crate::adapter::scan_bus;
        let _guard = scan_bus::test_guard();
        scan_bus::reset_for_test();
        let input = [(31, "a", "same-session")];
        let first = scan_bus::publish_window_fixture(&input);
        let w = &first.opencode_windows.active[0];
        let hub = display_hub();
        let key = WindowsDisplayKey::from_opened(&w.opened()).unwrap();
        hub.inner.remember_windows_display_metadata(
            key.clone(),
            w.identity.clone(),
            warm_generation(),
            metadata("view title", Some("view summary")),
        );
        let publish = || {
            scan_bus::publish_window_fixture_with(&input, |rows, windows| {
                hub.merge_board_display_with(
                    rows,
                    windows,
                    |_, _, _| true,
                    #[cfg(target_os = "macos")]
                    None,
                );
            })
        };
        let old = publish();
        assert_eq!(old.data.sessions[0].title.as_deref(), Some("view title"));
        let start = hub.inner.windows_display_prefetch_start(&key);
        hub.inner.remember_prefetched_windows_display_metadata(
            key.clone(),
            w.identity.clone(),
            warm_generation(),
            metadata("new title", None),
            &start,
        );
        let fresh = publish();
        assert_eq!(
            fresh.opencode_windows.active[0].summary_state,
            OpenCodeSummaryState::Text
        );
        assert!(fresh.version > old.version);
        assert_eq!(fresh.data.sessions[0].title.as_deref(), Some("new title"));
        assert_eq!(
            fresh.data.sessions[0].last_message.as_deref(),
            Some("view summary")
        );
        assert!(
            !fresh.opencode_windows.active[0].runtime_state_known,
            "旧 idle 不能自动续期"
        );
        let conflict = board_display_metadata(
            &serde_json::json!({"id":"same-session","title":"conflict"}),
            "same-session",
            "project",
            Some(
                &serde_json::json!({"data":[{"sessionID":"foreign","type":"user","text":"不可展示"}]}),
            ),
        );
        let start = hub.inner.windows_display_prefetch_start(&key);
        hub.inner.remember_prefetched_windows_display_metadata(
            key.clone(),
            w.identity.clone(),
            warm_generation(),
            conflict,
            &start,
        );
        assert!(
            publish().data.sessions[0].last_message.is_none(),
            "冲突页不得展示新消息或续旧摘要"
        );
        hub.inner.remember_windows_display_metadata(
            key.clone(),
            w.identity.clone(),
            warm_generation(),
            metadata("view title", Some("view summary")),
        );
        let empty = board_display_metadata(
            &serde_json::json!({"id":"same-session","title":"empty"}),
            "same-session",
            "project",
            Some(&serde_json::json!({"data":[]})),
        );
        let start = hub.inner.windows_display_prefetch_start(&key);
        hub.inner.remember_prefetched_windows_display_metadata(
            key.clone(),
            w.identity.clone(),
            warm_generation(),
            empty,
            &start,
        );
        let published = publish();
        assert_eq!(
            published.opencode_windows.active[0].summary_state,
            OpenCodeSummaryState::Empty
        );
        assert!(
            published.data.sessions[0].last_message.is_none(),
            "明确空消息页不能沿用旧摘要"
        );
        scan_bus::reset_for_test();
    }

    #[test]
    fn r3_board_snapshot_fix1_slow_cold_cannot_starve_warm() {
        use crate::adapter::scan_bus;
        let _serial = crate::services::opencode_native::windows_projection_test_serial_for_tests();
        let _guard = scan_bus::test_guard();
        scan_bus::reset_for_test();
        let input = [(31, "a", "same-session"), (32, "b", "same-session")];
        let first = scan_bus::publish_window_fixture(&input);
        let w = &first.opencode_windows.active[0];
        let hub = display_hub();
        let key = WindowsDisplayKey::from_opened(&w.opened()).unwrap();
        hub.inner.remember_windows_display_metadata(
            key,
            w.identity.clone(),
            warm_generation(),
            metadata("warm", Some("summary")),
        );
        hub.set_windows_display_prefetch_test_response_for_tests(
            Duration::from_millis(650),
            Some("cold".into()),
            "running",
        );
        let start = std::time::Instant::now();
        let published = scan_bus::publish_window_fixture_with(&input, |rows, windows| {
            hub.merge_board_display_with(
                rows,
                windows,
                |_, window, _| window.pid == 31,
                #[cfg(target_os = "macos")]
                None,
            );
        });
        assert!(start.elapsed() < Duration::from_millis(550));
        assert_eq!(hub.windows_display_prefetch_test_hits_for_tests(), 1);
        hub.clear_windows_display_prefetch_test_response_for_tests();
        assert_eq!(published.data.sessions[0].title.as_deref(), Some("warm"));
        assert!(published.opencode_windows.active[0].runtime_state_known);
        assert!(published.data.sessions[1].title.is_none());
        scan_bus::reset_for_test();
    }

    #[test]
    fn prefetch_fills_blank_cache_and_replaces_real_generation_advance() {
        let hub = display_hub();
        let window_key = key(1, 1, "a");
        // 空白缓存：预拉负责填充。
        hub.inner.remember_prefetched_windows_display_metadata(
            window_key.clone(),
            "identity".into(),
            generation(1),
            metadata("prefetch title", None),
            &hub.inner.windows_display_prefetch_start(&window_key),
        );
        {
            let cache = hub.inner.windows_display_metadata.lock().unwrap();
            let entry = &cache.entries[&window_key];
            assert_eq!(entry.authority, WindowsDisplayAuthority::Prefetch);
            assert_eq!(entry.generation, generation(1));
            assert_eq!(entry.metadata.title.as_deref(), Some("prefetch title"));
            assert!(entry.write_seq > 0);
        }
        // 无并发写入时预拉发现服务真实换代：旧代际条目整体替换。
        let start = hub.inner.windows_display_prefetch_start(&window_key);
        hub.inner.remember_prefetched_windows_display_metadata(
            window_key.clone(),
            "identity".into(),
            generation(2),
            metadata("new service", None),
            &start,
        );
        let cache = hub.inner.windows_display_metadata.lock().unwrap();
        let entry = &cache.entries[&window_key];
        assert_eq!(entry.generation, generation(2));
        assert_eq!(entry.metadata.title.as_deref(), Some("new service"));
    }
}

/// 预拉目标：从 [`crate::monitor::opencode_observation::WindowsOpened`] 拷贝的最小
/// 身份（观察结构不实现 Clone，且预拉任务只应持有身份事实，不持有观察来源）。
#[derive(Clone)]
struct WindowsDisplayPrefetchTarget {
    #[cfg(target_os = "macos")]
    archive: Option<board_archive::Batch>,
    #[cfg(target_os = "macos")]
    archive_deadline: std::time::Instant,
    session_id: String,
    directory: Option<String>,
    identity: String,
    pid: u32,
    process_creation: u64,
    boot: String,
}

impl WindowsDisplayPrefetchTarget {
    fn from_opened(window: &crate::monitor::opencode_observation::WindowsOpened) -> Option<Self> {
        Some(Self {
            #[cfg(target_os = "macos")]
            archive: None,
            #[cfg(target_os = "macos")]
            archive_deadline: std::time::Instant::now() + WINDOWS_DISPLAY_PREFETCH_TIMEOUT,
            session_id: window.session_id.clone(),
            directory: window.directory.clone(),
            identity: window.identity.clone(),
            pid: window.pid,
            process_creation: window.process_creation,
            boot: window.boot.clone()?,
        })
    }

    fn key(&self) -> WindowsDisplayKey {
        WindowsDisplayKey {
            session_id: self.session_id.clone(),
            pid: self.pid,
            process_creation: self.process_creation,
            boot: self.boot.clone(),
        }
    }
}

/// 预拉任务的在飞去重守卫：任务正常结束、panic 或运行时取消都会释放登记，
/// 失败后下一次看板拍可以重试。只释放**本次**令牌，旧任务不得误删新任务登记。
struct WindowsDisplayPrefetchGuard {
    inner: Arc<HubInner>,
    key: WindowsDisplayKey,
    token: Arc<()>,
}

impl Drop for WindowsDisplayPrefetchGuard {
    fn drop(&mut self) {
        let mut cache = self
            .inner
            .windows_display_metadata
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if cache
            .in_flight
            .get(&self.key)
            .is_some_and(|token| Arc::ptr_eq(token, &self.token))
        {
            cache.in_flight.remove(&self.key);
        }
    }
}

/// 预拉的**内存假服务**（仅测试）：按 hub 身份登记一份确定性响应（延迟 + 标题 +
/// 运行态），或登记为「读取失败」。窗口观察仍由真实观察注册表提供；只有原生
/// 展示读取被替换，不依赖真实回环服务，可确定性覆盖「快响应 / 慢响应 / 失败」。
#[cfg(all(test, any(windows, target_os = "macos")))]
struct WindowsDisplayPrefetchTestResponse {
    hub_id: u64,
    delay: Duration,
    title: Option<String>,
    runtime_state: String,
    /// 命中次数：验证同窗并发请求经在飞去重只打一次原生读取。
    hits: Arc<std::sync::atomic::AtomicUsize>,
}

/// 仅测试：进程级响应槽位，**按 hub_id 分槽**：只有登记它的 hub 命中，同进程内
/// 其它用例（含 api.rs 的看板集成用例）的 hub 预拉仍走真实原生读取路径，互不污染。
#[cfg(all(test, any(windows, target_os = "macos")))]
static WINDOWS_DISPLAY_PREFETCH_TEST_RESPONSES: std::sync::Mutex<
    Option<HashMap<u64, WindowsDisplayPrefetchTestResponse>>,
> = std::sync::Mutex::new(None);

/// 仅测试：串行化「内存假服务」槽位的登记/清理写（多测试文件共用进程级槽位）。
#[cfg(all(test, any(windows, target_os = "macos")))]
fn windows_display_prefetch_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 仅测试：跨文件取同一把「内存假服务」串行锁（看板集成用例在 api.rs）。
#[cfg(all(test, any(windows, target_os = "macos")))]
pub(crate) fn windows_projection_test_serial_for_tests() -> std::sync::MutexGuard<'static, ()> {
    windows_display_prefetch_test_lock()
}

#[cfg(all(test, any(windows, target_os = "macos")))]
fn windows_display_prefetch_test_response(
    hub_id: u64,
) -> Option<WindowsDisplayPrefetchTestResponse> {
    let guard = WINDOWS_DISPLAY_PREFETCH_TEST_RESPONSES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let response = guard.as_ref()?.get(&hub_id)?;
    Some(WindowsDisplayPrefetchTestResponse {
        hub_id: response.hub_id,
        delay: response.delay,
        title: response.title.clone(),
        runtime_state: response.runtime_state.clone(),
        hits: Arc::clone(&response.hits),
    })
}

#[cfg(test)]
impl NativeHub {
    /// 仅测试：为本 hub 登记内存假服务（`delay` 表达快/慢；`title = None` 表示
    /// 本次读取失败）。**必须**在用例结束时调用
    /// [`Self::clear_windows_display_prefetch_test_response_for_tests`]。
    pub(crate) fn set_windows_display_prefetch_test_response_for_tests(
        &self,
        delay: Duration,
        title: Option<String>,
        runtime_state: &str,
    ) {
        let mut guard = WINDOWS_DISPLAY_PREFETCH_TEST_RESPONSES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.get_or_insert_with(HashMap::new).insert(
            self.inner.hub_id,
            WindowsDisplayPrefetchTestResponse {
                hub_id: self.inner.hub_id,
                delay,
                title,
                runtime_state: runtime_state.to_owned(),
                hits: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            },
        );
    }

    /// 仅测试：本 hub 假服务被预拉命中的次数（在飞去重断言用）。
    pub(crate) fn windows_display_prefetch_test_hits_for_tests(&self) -> usize {
        WINDOWS_DISPLAY_PREFETCH_TEST_RESPONSES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .and_then(|responses| responses.get(&self.inner.hub_id))
            .map(|response| response.hits.load(std::sync::atomic::Ordering::SeqCst))
            .unwrap_or(0)
    }

    /// 仅测试：清除本 hub 的假服务登记（其它 hub 的登记不受影响）。
    pub(crate) fn clear_windows_display_prefetch_test_response_for_tests(&self) {
        let mut guard = WINDOWS_DISPLAY_PREFETCH_TEST_RESPONSES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(responses) = guard.as_mut() {
            responses.remove(&self.inner.hub_id);
        }
    }
}

fn apply_board_display(
    row: &mut Session,
    window: &mut crate::adapter::opencode::OpenCodeWindow,
    metadata: WindowsBoundDisplayMetadata,
) {
    window.summary_state = metadata.summary_state;
    row.title = metadata.title;
    row.last_message = metadata.last_message;
    row.last_message_role = metadata.last_message_role;
    row.last_activity_at = metadata.last_activity_at.unwrap_or_default();
    if let Some(name) = std::path::Path::new(&metadata.location).file_name() {
        row.project_name = name.to_string_lossy().into_owned();
    }
    // 不把展示目录升级为文件/写操作的工作目录。
    let runtime = metadata.runtime_state.as_str();
    window.runtime_state_known =
        matches!(runtime, "running" | "idle") || runtime.starts_with("idle:");
    row.status = if runtime == "running" {
        crate::session::SessionStatus::Processing
    } else {
        crate::session::SessionStatus::Idle
    };
}

/// 仅展示缓存区分拒读和暂时不可达，状态分类不回写客户端或变更其它读取者。
pub(super) async fn read_display_json(
    client: &NativeClient,
    path: &str,
    query: &[(String, String)],
    limit: usize,
) -> Result<Value, NativeError> {
    match client.read_json_within_statused(path, query, limit).await? {
        (_, Some(value)) => Ok(value),
        (403, None) => Err(NativeError::new(
            codes::OC_UNAUTHORIZED,
            "native display access denied",
        )),
        (408 | 429 | 500..=599, None) => Err(super::super::client::transport_failed()),
        _ => Err(NativeError::new(
            codes::OC_HTTP_STATUS,
            "native display request rejected",
        )),
    }
}

fn board_display_result(
    native: &Value,
    sid: &str,
    location: &str,
    page: Result<Option<Value>, NativeError>,
) -> WindowsBoundDisplayMetadata {
    let mut metadata = board_display_metadata(
        native,
        sid,
        location,
        page.as_ref().ok().and_then(Option::as_ref),
    );
    // 禁读、响应形状冲突或不明 HTTP 状态均不得重新带出旧正文。
    metadata.summary_unavailable = page.is_err_and(|error| {
        matches!(
            error.code.as_str(),
            codes::OC_TRANSPORT_TIMEOUT
                | codes::OC_TRANSPORT_FAILED
                | codes::OC_RESPONSE_TOO_LARGE
                | codes::OC_READ_BUSY
        )
    });
    metadata
}

/// 同一已绑定服务的展示事实。会话时间只能用明确的 busy/idle，updated 只作排序。
/// 消息页按请求的 desc 顺序反转给共用投影，拒绝越界、异 SID 和反序记录。
fn board_display_metadata(
    native: &Value,
    sid: &str,
    location: &str,
    page: Option<&Value>,
) -> WindowsBoundDisplayMetadata {
    let root = native
        .get("data")
        .filter(|v| v.is_object())
        .unwrap_or(native);
    // 忙闲保持原生时间及原有记录判据，不受摘要专用的空页、冲突判断影响。
    let items = page
        .and_then(|page| page.get("data"))
        .and_then(Value::as_array);
    let records = items
        .filter(|items| {
            items.len() <= 20
                && items.iter().all(|record| {
                    record.is_object()
                        && record
                            .get("sessionID")
                            .is_none_or(|id| id.as_str() == Some(sid))
                })
                && summary_ordered(items, true)
        })
        .map(|items| items.iter().rev().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    let projected = page
        .zip(items)
        .filter(|(page, items)| summary_page_valid(page, items, sid, 20, true))
        .and_then(|_| project_records(&records).ok());
    let messages = projected.as_deref().unwrap_or_default();
    let summary_state = summary_state(projected.is_some(), true, &records, messages);
    let last = summary_message(messages);
    let runtime_state = match super::super::actions::session_activity_for_write(native, sid) {
        Ok(true) => "running".into(),
        Ok(false) => "idle".into(),
        Err(_) => runtime_state(&records),
    };
    WindowsBoundDisplayMetadata {
        project_id: root
            .get("projectID")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned),
        summary_unavailable: page.is_none(),
        summary_state,
        title: root
            .get("title")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned),
        last_message: last.map(|m| m.content.chars().take(256).collect()),
        last_message_role: last.map(|m| m.role.clone()),
        last_activity_at: root
            .pointer("/time/updated")
            .and_then(Value::as_i64)
            .or_else(|| last.and_then(|m| m.ts))
            .and_then(chrono::DateTime::from_timestamp_millis)
            .map(|ts| ts.to_rfc3339()),
        runtime_state,
        location: location.to_owned(),
    }
}

/// 从一次已通过窗口/服务核验的快照提取展示字段（`/view` 发布与看板读取同源）。
pub(super) fn display_metadata_from_snapshot(
    snapshot: &Snapshot,
    location: &str,
    project_id: Option<String>,
) -> WindowsBoundDisplayMetadata {
    let message = (snapshot.summary_state == OpenCodeSummaryState::Text)
        .then(|| summary_message(&snapshot.messages))
        .flatten();
    let updated = snapshot
        .native_updated_at_ms
        .or_else(|| snapshot.messages.iter().filter_map(|m| m.ts).max());
    WindowsBoundDisplayMetadata {
        project_id,
        summary_unavailable: snapshot.messages_unavailable.is_some(),
        summary_state: snapshot.summary_state,
        title: snapshot.native_title.clone(),
        last_message: message.map(|m| m.content.clone()),
        last_message_role: message.map(|m| m.role.clone()),
        last_activity_at: updated
            .and_then(chrono::DateTime::from_timestamp_millis)
            .map(|value| value.to_rfc3339()),
        runtime_state: snapshot.runtime_state.clone(),
        location: location.to_owned(),
    }
}

pub(crate) struct WindowsReadSubscription {
    runtime: RuntimeKey,
    key: WindowsWindowKey,
    revision: u64,
    epoch: u64,
    source: Arc<Source>,
    binding: String,
    evidence: ReadEvidence,
}

/// 非 Send 动作逐窗只读回读的完整证据：来源、快照、槽修订与原窗/服务代际锚。
/// 热路径复用已发布槽的来源与修订（结算须 Arc::ptr_eq 命中同一 client）；冷路径
/// 只在确认无槽时用临时来源，并把「无槽」也作为结算证据（有槽即拒绝）。
#[cfg(any(windows, target_os = "macos"))]
pub(in crate::services::opencode_native) struct WindowsScopedReadback {
    pub(in crate::services::opencode_native) snapshot: DispatchSnapshot,
    pub(in crate::services::opencode_native) source: Arc<Source>,
    pub(in crate::services::opencode_native) slot_revision: Option<u64>,
    pub(in crate::services::opencode_native) window: super::super::binding_gate::LockedWindow,
    pub(in crate::services::opencode_native) window_creation: u64,
    pub(in crate::services::opencode_native) peer: VerifiedPeer,
    pub(in crate::services::opencode_native) window_identity: String,
}

/// 写前终验产物。它不代表已认领动作，并且不能克隆或交给队列保存。
pub(in crate::services::opencode_native) struct WindowsDispatchReady {
    pub(in crate::services::opencode_native) retract_receipt: bool,
    binding: WindowsReadSubscription,
    bridge: Arc<super::super::bridge::BridgeRuntime>,
    confirmation: super::super::bridge::WindowsBridgeConfirmation,
    sealed: super::super::client::SealedWindowsWrite,
    /// 准备时的本代 HTTP 监听 token；缺失或换代即拒绝继续认领/发送。
    listener_token: u64,
}

impl WindowsDispatchReady {
    pub(in crate::services::opencode_native) fn window(
        &self,
    ) -> &super::super::binding_gate::LockedWindow {
        &self.binding.evidence.window
    }

    pub(in crate::services::opencode_native) fn target(&self) -> &NativeTarget {
        self.sealed.target()
    }

    pub(in crate::services::opencode_native) async fn verify_retract(
        &mut self,
        hub: &NativeHub,
        item_id: &str,
        revision: &str,
    ) -> Result<(), NativeError> {
        hub.verify_windows_dispatch(self)?;
        self.binding
            .source
            .client
            .verify_sealed_retract(&mut self.sealed, item_id, revision)
            .await?;
        hub.verify_windows_dispatch(self)
    }

    pub(in crate::services::opencode_native) async fn send(
        self,
        hub: &NativeHub,
        before_send: impl FnOnce() -> Result<(), NativeError>,
    ) -> Result<super::super::client::NativeWriteReply, NativeError> {
        hub.verify_windows_dispatch(&self)?;
        let target = self.target().clone();
        let Self {
            sealed,
            binding,
            bridge,
            confirmation,
            ..
        } = self;
        let check_pre_send = || {
            if !bridge.confirmation_matches(&confirmation, &target.session_id, &target.directory) {
                return Err(source_changed());
            }
            dispatch_state_result(hub.windows_subscription_source_state(&binding))?;
            hub.verify_binding_write_scope(&binding)
        };
        let result = binding
            .source
            .client
            .send_sealed_action_checked(sealed, || {
                check_pre_send()?;
                before_send()?;
                // **写前复核放宽 revision 并区分三态**：正常投影刷新与 `before_send`
                // 内的账本读取/计时都可能推进共享 revision，那不代表换代。这里统一使用
                // `windows_subscription_source_state`（只核对代际、描述符、窗口观察、
                // 同一 source 指针、未撤权与绑定令牌）；`Busy` 返回 `OC_READ_BUSY`，
                // 仅 `Invalid` 或窗口/桥失效返回 `OC_GENERATION_MISMATCH`。
                check_pre_send()
            })
            .await?;
        // **发送成功后不再按 revision 复核**：本次 prompt 的正常投影刷新会让
        // 精确 revision 前进，但写已经发生——这里只要求原窗仍存续、同一来源
        // 指针/绑定令牌/订阅代际仍成立，且桥实例与桥确认仍有效；不把已写出的
        // 动作误报为换代失败/丢回执。
        //
        // 写后三态：`Busy`（共享锁忙）不是换代证据——保留上次已验证状态，不回退、
        // 不重投；只有 `Invalid`（明确换代/撤权/换绑定）才按受控拒绝收尾。
        let post_write_state = hub.windows_subscription_source_state(&binding);
        if post_write_state == WindowsSubscriptionState::Invalid
            || !hub
                .bridge_runtime()
                .is_some_and(|current| Arc::ptr_eq(&current, &bridge))
            || !bridge.confirmation_matches(&confirmation, &target.session_id, &target.directory)
        {
            return Err(source_changed());
        }
        Ok(result)
    }
}

impl Drop for WindowsSourceState {
    fn drop(&mut self) {
        self.source.client.invalidate();
        if let Some(cancel) = &self.pump {
            cancel.send_replace(true);
        }
    }
}

// 只消费本次绑定/封存的取样。缺字段或解析失败不能单独认作目标已变化。
#[cfg(target_os = "macos")]
fn native_scope_conflicts(
    root: &Value,
    sid: &str,
    location: &str,
    project: Option<&str>,
    directory_changed: bool,
) -> bool {
    root["id"].as_str() == Some(sid)
        && (directory_changed
            || root["projectID"]
                .as_str()
                .filter(|id| !id.trim().is_empty())
                .is_some_and(|id| project.is_some_and(|old| old != id))
            || windows_native_directory(root).is_some_and(|dir| dir != location))
}

fn queue_membership_changed() -> NativeError {
    NativeError::new(
        codes::OC_ROUTE_WINDOW_MISMATCH,
        "the original window membership changed",
    )
}

fn source_changed() -> NativeError {
    NativeError::new(
        codes::OC_GENERATION_MISMATCH,
        "native source changed during projection",
    )
}

fn dispatch_state_result(state: WindowsSubscriptionState) -> Result<(), NativeError> {
    match state {
        WindowsSubscriptionState::Current => Ok(()),
        WindowsSubscriptionState::Busy => Err(read_busy()),
        WindowsSubscriptionState::Invalid => Err(source_changed()),
    }
}

/// 逐窗路由缺行/不匹配/非 active：本端对该窗没有写权（零改写，不自动建行）。
fn window_route_not_owned() -> NativeError {
    NativeError::new(
        codes::OC_ROUTE_NOT_OWNED,
        "this device does not own the verified window route",
    )
}

/// 共享投影锁忙（或上游来源复核取不到连接）不是换代、也不是「没有答案」：
/// 必须精确 503 OC_READ_BUSY，绝不伪装成 404/409。
fn read_busy() -> NativeError {
    NativeError::new(codes::OC_READ_BUSY, "native read publication is busy")
}

/// 读能力不依赖窗口身份或写准入（契约声明即可）。
fn windows_read_operation(operation: NativeOperationId) -> bool {
    matches!(
        operation,
        NativeOperationId::ReadMessages
            | NativeOperationId::ReadAgents
            | NativeOperationId::ReadInbox
            | NativeOperationId::ReadPending
    )
}

/// 逐窗能力叠加（**唯一作用点**）：`contract` 是共享 `Source` 里与窗口无关的
/// 契约事实；`evidence` 是本次**当前选中窗口**的即时准入证据（逐操作登记与契约
/// 由取证侧汇总）。写能力只在**本操作**被本次证据明确放行时保留；某个操作
/// （包括 Send）缺失不放宽也不连带关闭其它操作。公共归属（桥确认/连接归属/
/// 本代 ready）未证时由发布侧的 `binding_required` 另行整表收紧，那与逐操作
/// 准入是两条独立判据。
///
/// 该函数只把结论叠加到本次要发布的快照上，**不回写** `Source`：同服务多窗时
/// 窗口 B 的能力不得继承窗口 A 的处理顺序，服务级结果也不能当窗口级授权。
fn windows_window_capabilities(
    contract: &Capabilities,
    evidence: Option<&WindowsAdmissionEvidence>,
    promote_inbox_ownership_admitted: bool,
    shared: bool,
) -> Capabilities {
    let mut effective = contract.clone();
    for (&operation, capability) in &mut effective {
        if windows_read_operation(operation) || !capability.allowed {
            continue;
        }
        if shared {
            capability.allowed = false;
            capability.reason_code = Some(codes::OC_WINDOW_SCOPE_SHARED.into());
            continue;
        }
        // D24（2026-12-25 用户裁决）：promote_inbox 在对外证据中已按语义未证关闭，
        // 这里按归属取证原值区分 OC_GATE_SEMANTICS_UNPROVEN 与 OC_INSTANCE_OWNERSHIP_UNVERIFIED。
        if operation == NativeOperationId::PromoteInbox
            && !super::super::NATIVE_STEER_SEMANTICS_PROVEN
        {
            capability.allowed = false;
            capability.reason_code = Some(if promote_inbox_ownership_admitted {
                codes::OC_GATE_SEMANTICS_UNPROVEN.into()
            } else {
                codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED.into()
            });
            continue;
        }
        let admitted = evidence.is_some_and(|evidence| {
            evidence
                .operations
                .iter()
                .any(|item| item.operation == operation.as_str() && item.allowed)
        });
        if !admitted {
            capability.allowed = false;
            capability.reason_code = Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED.into());
        }
    }
    effective
}

/// 有界短退避取投影状态锁：首次 `try_lock()` 成功则 0ms 立即返回；
/// 遇 `WouldBlock` 最多重试 5 次 × 3ms（上限 15ms），仍忙才返回 `OC_READ_BUSY`。
/// poisoned 保留既有 `state_lock()` 的「取出内部值继续」语义。
const STATE_TRY_LOCK_MAX_RETRIES: usize = 5;
const STATE_TRY_LOCK_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(3);

impl HubInner {
    fn try_lock_state_bounded(&self) -> Result<std::sync::MutexGuard<'_, State>, NativeError> {
        for attempt in 0..=STATE_TRY_LOCK_MAX_RETRIES {
            match self.state.try_lock() {
                Ok(guard) => return Ok(guard),
                Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                    return Ok(poisoned.into_inner());
                }
                Err(std::sync::TryLockError::WouldBlock)
                    if attempt < STATE_TRY_LOCK_MAX_RETRIES =>
                {
                    std::thread::sleep(STATE_TRY_LOCK_RETRY_DELAY);
                }
                Err(std::sync::TryLockError::WouldBlock) => return Err(read_busy()),
            }
        }
        Err(read_busy())
    }

    fn try_state_lock(&self) -> Result<std::sync::MutexGuard<'_, State>, NativeError> {
        self.try_lock_state_bounded()
    }

    /// 读取同窗键上次已验证的展示元数据。只按完整窗键 + 窗口身份哈希命中；
    /// 目录证据不一致时不返回（不猜同 SID 的另一目录）。
    fn windows_cached_display_metadata(
        &self,
        window: &crate::monitor::opencode_observation::WindowsOpened,
    ) -> Option<WindowsBoundDisplayMetadata> {
        let key = WindowsDisplayKey::from_opened(window)?;
        let mut cache = self
            .windows_display_metadata
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = cache.entries.get_mut(&key)?;
        if entry.identity != window.identity
            || window
                .directory
                .as_deref()
                .is_some_and(|dir| dir != entry.metadata.location.as_str())
        {
            return None;
        }
        entry.touched = std::time::Instant::now();
        Some(entry.metadata.clone())
    }

    /// 写入一次**已核验**的展示元数据（`/view` 全量发布成功时调用）。
    ///
    /// 发布快照带完整消息与运行态，直接覆盖同窗键旧值，并标记来源权威
    /// [`WindowsDisplayAuthority::FullView`]、推进单调写入序号——在飞预拉的迟到
    /// 结果不得再覆盖它（残余 I-1）。
    fn remember_windows_display_metadata(
        &self,
        key: WindowsDisplayKey,
        identity: String,
        generation: WindowsDisplayGeneration,
        metadata: WindowsBoundDisplayMetadata,
    ) {
        let now = std::time::Instant::now();
        let mut cache = self
            .windows_display_metadata
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let changed = cache.entries.get(&key).is_none_or(|entry| {
            entry.identity != identity
                || entry.generation != generation
                || entry.metadata != metadata
        });
        let write_seq = cache.begin_write(&key, &identity, &generation, &metadata);
        cache.entries.insert(
            key,
            WindowsDisplayEntry {
                #[cfg(target_os = "macos")]
                archive_pending: false,
                #[cfg(target_os = "macos")]
                archive: None,
                identity,
                generation,
                metadata,
                authority: WindowsDisplayAuthority::FullView,
                write_seq,
                fetched_at: now,
                touched: now,
            },
        );
        cache.enforce_capacity();
        drop(cache);
        if changed {
            crate::adapter::scan_bus::request_scan(crate::adapter::scan_bus::ScanReason::Event);
        }
    }

    /// 预拉在异步读开始前捕获的缓存起始状态。
    ///
    /// `write_seq` 为条目在启动时的写入版本（不存在为 `None`）；`generation` 为其
    /// 服务代际。回写时只要条目版本与起始值不一致（含「启动时无条目、读期间被
    /// `/view` 写入」与「读期间被新代际推进」），迟到的预拉结果整体丢弃。
    fn windows_display_prefetch_start(
        &self,
        key: &WindowsDisplayKey,
    ) -> WindowsDisplayPrefetchStart {
        let mut cache = self
            .windows_display_metadata
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let version = match cache.versions.get(key) {
            Some(version) => version.order,
            None => cache.advance_version(key, None, false),
        };
        match cache.entries.get(key) {
            Some(entry) => WindowsDisplayPrefetchStart {
                version,
                identity: Some(entry.identity.clone()),
                #[cfg(target_os = "macos")]
                archive_pending: false,
                write_seq: Some(entry.write_seq),
                generation: Some(entry.generation.clone()),
            },
            None => WindowsDisplayPrefetchStart {
                version,
                identity: cache.versions[key].identity.clone(),
                #[cfg(target_os = "macos")]
                archive_pending: false,
                write_seq: None,
                generation: None,
            },
        }
    }

    /// 写入一次轻量预拉结果（条件写，残余 I-1）。
    ///
    /// 只在「读写之间该窗键缓存没有被推进」时生效：
    /// - 起始状态无条目且现在仍无条目 → 填充空白缓存；
    /// - 同条目版本、同身份、同代际且既有条目也是预拉 → 合并后写入；
    /// - 同条目版本、同身份但代际不同 → 本次预拉发现服务真实换代，整体替换
    ///   （旧代际摘要/运行态不再可信，即使旧条目是 `FullView`）；
    /// - 期间已被 `/view` 全量发布（`FullView`）或任何新写入推进 → 丢弃迟到结果；
    /// - 同代际与原生作用域下，只有消息不可读才保留已核验摘要，不延续旧运行态。
    fn remember_prefetched_windows_display_metadata(
        &self,
        key: WindowsDisplayKey,
        identity: String,
        generation: WindowsDisplayGeneration,
        metadata: WindowsBoundDisplayMetadata,
        start: &WindowsDisplayPrefetchStart,
    ) -> Option<u64> {
        let now = std::time::Instant::now();
        let mut cache = self
            .windows_display_metadata
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // 读写之间缓存是否保持起始状态：版本一致才算未被推进；「启动时无条目、
        // 现在出现」「启动时有条目、现在消失」都属于被其他写路径/剪枝推进。
        let unchanged = match (start.write_seq, cache.entries.get(&key)) {
            (None, None) => true,
            (Some(seq), Some(entry)) => {
                entry.write_seq == seq && start.generation.as_ref() == Some(&entry.generation)
            }
            _ => false,
        };
        if !unchanged || cache.versions.get(&key).map(|v| v.order) != Some(start.version) {
            return None;
        }
        let mut metadata = metadata;
        let mut authority = WindowsDisplayAuthority::Prefetch;
        if let Some(previous) = cache.entries.get(&key).filter(|entry| {
            entry.identity == identity
                && entry.generation == generation
                && entry.metadata.location == metadata.location
                && entry.metadata.project_id == metadata.project_id
        }) {
            if metadata.summary_unavailable
                && previous.metadata.summary_state == OpenCodeSummaryState::Text
            {
                metadata.summary_state = OpenCodeSummaryState::Text;
                metadata.last_message = previous.metadata.last_message.clone();
                metadata.last_message_role = previous.metadata.last_message_role.clone();
                authority = previous.authority;
            }
            if metadata.last_activity_at.is_none() {
                metadata.last_activity_at = previous.metadata.last_activity_at.clone();
            }
        }
        let changed = cache.entries.get(&key).is_none_or(|e| {
            e.identity != identity || e.generation != generation || e.metadata != metadata
        });
        let write_seq = cache.begin_write(&key, &identity, &generation, &metadata);
        cache.entries.insert(
            key,
            WindowsDisplayEntry {
                #[cfg(target_os = "macos")]
                archive_pending: start.archive_pending,
                #[cfg(target_os = "macos")]
                archive: None,
                identity,
                generation,
                metadata,
                authority,
                write_seq,
                fetched_at: now,
                touched: now,
            },
        );
        cache.enforce_capacity();
        drop(cache);
        // 冷读超时或热刷新完成后唤醒扫描，永远按新的完整身份/暂离过滤重发，
        // 不在异步回调中直接改现有快照，也不把缓存当作当前窗口存续证据。
        if changed {
            crate::adapter::scan_bus::request_scan(crate::adapter::scan_bus::ScanReason::Event);
        }
        Some(write_seq)
    }

    /// 只读原窗的会话与契约允许的有限消息页。不读表单、权限、inbox，不发布详情或建订阅。
    async fn read_windows_display_metadata(
        &self,
        target: &WindowsDisplayPrefetchTarget,
        #[cfg(target_os = "macos")] archive: &mut Option<board_archive::Pending>,
    ) -> Result<(WindowsDisplayGeneration, WindowsBoundDisplayMetadata), WindowsDisplayReadError>
    {
        let epoch = self.epoch();
        self.ensure_live()
            .map_err(WindowsDisplayReadError::unresolved)?;
        let (window, creation) = self
            .observation
            .windows_opened_window(&target.session_id, target.pid, Some(&target.identity))
            .ok_or_else(windows_target_unverified)
            .map_err(WindowsDisplayReadError::unresolved)?;
        if creation != target.process_creation
            || target.boot.as_str() != window.boot.as_deref().unwrap_or_default()
            || crate::monitor::opencode_observation::windows_window_key(&window, creation)
                != target.identity
        {
            return Err(WindowsDisplayReadError::unresolved(
                windows_target_unverified(),
            ));
        }
        #[cfg(target_os = "macos")]
        let read = board_archive::Read::begin(self, target);
        let (descriptor, peer, info) = self
            .discover_windows_window(&target.session_id, &window)
            .await
            .map_err(WindowsDisplayReadError::unresolved)?;
        let generation = WindowsDisplayGeneration {
            runtime: descriptor.runtime.clone(),
            peer: Some(peer),
            service_creation: peer.creation,
        };
        // 发现成功后的失败附带当前代际。失效前还要复核起始写入序号。
        let outcome = async {
            let client = NativeClient::new_windows_at(descriptor.clone(), peer)?;
            let path = format!("/api/session/{}", segment(&target.session_id)?);
            let native = read_display_json(&client, &path, &[], MAX_RESPONSE_BYTES).await?;
            let directory = windows_native_directory(&native)
                .ok_or_else(session_binding_mismatch_for_children)?
                .to_owned();
            // 与 `/view` 同一绑定纪律：目录由原生记录给出，`bind_session` 做
            // canonical 比对；失败不写缓存（绝不拿观察参数或默认库字段凑标题）。
            // 在消息及契约读取前，同详情一样核对原生目录的逐字身份。
            let card_directory = display_directory(target.directory.as_deref(), &directory)?;
            let card = super::super::actions::session_card(&target.session_id, card_directory);
            bind_session(&card, &descriptor, &info, &native)?;
            #[cfg(target_os = "macos")]
            let pending =
                read.and_then(|r| r.prepare(&native, target, &descriptor, &generation, epoch));
            // 只取最近 20 条的一页，设单独的响应预算。消息不可用不丢失会话自身的标题与状态。
            let page = async {
                let doc = read_display_json(&client, OPENAPI_PATH, &[], MAX_RESPONSE_BYTES).await?;
                let contract = super::super::contract::operation::evaluate_operation_contract(&doc);
                if !capability_allowed(&contract.operations, NativeOperationId::ReadMessages) {
                    return Ok(None);
                }
                let query = [
                    ("limit".to_owned(), "20".to_owned()),
                    ("order".to_owned(), "desc".to_owned()),
                ];
                read_display_json(&client, &format!("{path}/message"), &query, 256 * 1024)
                    .await
                    .map(Some)
            }
            .await;
            self.ensure_epoch(epoch)?;
            if client.is_invalidated() {
                return Err(NativeError::new(
                    codes::OC_UNAUTHORIZED,
                    "native display credentials expired",
                ));
            }
            if !self.windows_window_observed(&target.session_id, &window, creation, peer)
                || !self.windows_descriptor_current(&descriptor, window.pid, Some(peer))
            {
                return Err(windows_target_unverified());
            }
            #[cfg(target_os = "macos")]
            {
                *archive = pending;
            }
            Ok::<_, NativeError>(board_display_result(
                &native,
                &target.session_id,
                card_directory,
                page,
            ))
        }
        .await;
        match outcome {
            Ok(metadata) => Ok((generation, metadata)),
            Err(error) => Err(WindowsDisplayReadError {
                generation: Some(Box::new(generation)),
                error,
            }),
        }
    }

    /// 预拉任务主体：同窗身份冲突、鉴权失效或明确换代时作废旧值。
    /// 仅临时网络/超时类失败保留上次已验证元数据，并允许下轮重试。
    async fn windows_prefetch_display_metadata(
        self: &Arc<Self>,
        target: &WindowsDisplayPrefetchTarget,
    ) {
        // 读写竞态纪律（残余 I-1）：异步读开始前先捕获起始代际与缓存写入版本；
        // 期间任何 `/view` 全量发布或新代际写入都会推进会话条目版本，迟到结果
        // 据此条件丢弃，禁止无条件覆盖。
        let start = self.windows_display_prefetch_start(&target.key());
        // 仅测试：内存假服务（确定性快/慢/失败），不经真实原生读取。
        #[cfg(test)]
        if let Some(response) = windows_display_prefetch_test_response(self.hub_id) {
            response
                .hits
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let Some(title) = response.title else {
                return; // 模拟读取失败：不写任何占位值（与真实失败同语义）
            };
            if !response.delay.is_zero() {
                tokio::time::sleep(response.delay).await;
            }
            let metadata = WindowsBoundDisplayMetadata {
                project_id: None,
                summary_unavailable: true,
                summary_state: Default::default(),
                title: Some(title),
                last_message: None,
                last_message_role: None,
                last_activity_at: None,
                runtime_state: response.runtime_state,
                location: target.directory.clone().unwrap_or_default(),
            };
            self.remember_prefetched_windows_display_metadata(
                target.key(),
                target.identity.clone(),
                WindowsDisplayGeneration {
                    runtime: RuntimeKey {
                        service_id: "display-prefetch-test-service".into(),
                        pid: target.pid,
                        started_at_ms: 1,
                    },
                    peer: None,
                    service_creation: target.process_creation,
                },
                metadata,
                &start,
            );
            return;
        }
        #[cfg(target_os = "macos")]
        let mut pending = None;
        match self
            .read_windows_display_metadata(
                target,
                #[cfg(target_os = "macos")]
                &mut pending,
            )
            .await
        {
            Ok((generation, metadata)) => {
                #[cfg(target_os = "macos")]
                let start = WindowsDisplayPrefetchStart {
                    archive_pending: pending.is_some(),
                    ..start
                };
                let _seq = self.remember_prefetched_windows_display_metadata(
                    target.key(),
                    target.identity.clone(),
                    generation,
                    metadata,
                    &start,
                );
                #[cfg(target_os = "macos")]
                if let (Some(pending), Some(seq)) = (pending, _seq) {
                    pending.publish(self, target, seq).await;
                }
            }
            Err(failure) => self.handle_display_failure(&target.key(), &start, failure),
        }
    }

    #[cfg(target_os = "macos")]
    fn discard_archive_proof(&self, key: &WindowsDisplayKey, seq: u64) {
        let mut cache = self
            .windows_display_metadata
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = cache.entries.get_mut(key).filter(|e| e.write_seq == seq) {
            entry.archive_pending = false;
            entry.archive = None;
        }
    }

    /// /api/info 的 401 发生在发现完成之前，没有服务代际也必须让旧展示失效。
    /// 网络暂时不可达且未证明换代时才保留已有内容。并发写入优先于迟到的失败。
    fn handle_display_failure(
        &self,
        key: &WindowsDisplayKey,
        start: &WindowsDisplayPrefetchStart,
        failure: WindowsDisplayReadError,
    ) {
        let changed_generation = failure
            .generation
            .as_deref()
            .zip(start.generation.as_ref())
            .is_some_and(|(current, old)| old != current);
        let mut cache = self
            .windows_display_metadata
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if cache.versions.get(key).map(|v| v.order) != Some(start.version) {
            return;
        }
        if changed_generation || windows_display_generation_lost(&failure.error.code) {
            cache.entries.remove(key);
            let was_published = cache
                .versions
                .remove(key)
                .is_some_and(|v| v.identity.is_some());
            if !was_published {
                return;
            }
        } else {
            let Some(entry) = cache.entries.get_mut(key) else {
                return;
            };
            #[cfg(target_os = "macos")]
            {
                entry.archive_pending = false;
                entry.archive = None;
            }
            let retained = entry.metadata.summary_state.retained();
            if retained == entry.metadata.summary_state {
                return;
            }
            entry.metadata.summary_state = retained;
        }
        drop(cache);
        crate::adapter::scan_bus::request_scan(crate::adapter::scan_bus::ScanReason::Event);
    }
}

/// 预拉失败的代际线索：发现之前失败 = 不知道当前代际；发现之后失败 = 带上
/// 已解析的服务代际，供调用方判断旧缓存是否真的换代。
struct WindowsDisplayReadError {
    generation: Option<Box<WindowsDisplayGeneration>>,
    error: NativeError,
}

impl WindowsDisplayReadError {
    fn unresolved(error: NativeError) -> Self {
        Self {
            generation: None,
            error,
        }
    }
}

/// 明确的鉴权或身份冲突不要求先拿到服务代际。临时网络超时和锁忙单独处理。
fn windows_display_generation_lost(code: &str) -> bool {
    code == codes::OC_HTTP_STATUS
        || code == codes::OC_GENERATION_MISMATCH
        || code == codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED
        || code == codes::OC_BINDING_STALE
        || code == codes::OC_VERSION_MISMATCH
        || code == codes::OC_UNAUTHORIZED
        || code == codes::OC_SESSION_MISMATCH
        || code == codes::OC_DIRECTORY_MISMATCH
        || code == codes::OC_RUNTIME_UNVERIFIED
}

fn display_directory<'a>(
    requested: Option<&'a str>,
    directory: &'a str,
) -> Result<&'a str, NativeError> {
    if let Some(expected) = requested {
        require_native_directory(expected, Some(directory))?;
    }
    Ok(directory)
}

fn windows_native_directory(native: &Value) -> Option<&str> {
    native
        .get("data")
        .filter(|data| data.is_object())
        .unwrap_or(native)
        .pointer("/location/directory")
        .and_then(Value::as_str)
        .filter(|path| std::path::Path::new(path).is_absolute())
}

#[cfg(any(test, feature = "opencode-coordinator-tests"))]
type WindowsViewPermitHolds = HashMap<WindowsWindowKey, std::sync::Weak<BridgeStartHold>>;

#[cfg(any(test, feature = "opencode-coordinator-tests"))]
pub(super) static WINDOWS_VIEW_PERMIT_HOLDS: std::sync::LazyLock<
    std::sync::Mutex<WindowsViewPermitHolds>,
> = std::sync::LazyLock::new(Default::default);

#[cfg(feature = "opencode-coordinator-tests")]
static WINDOWS_FROZEN_VERIFY_HOLD: std::sync::Mutex<Option<std::sync::Weak<BridgeStartHold>>> =
    std::sync::Mutex::new(None);

#[cfg(feature = "opencode-coordinator-tests")]
static WINDOWS_FROZEN_SLOT_SELECTED_HOLD: std::sync::Mutex<
    Option<std::sync::Weak<BridgeStartHold>>,
> = std::sync::Mutex::new(None);

/// 仅测试：冷 worker 已用「自己选中的来源」读完、尚未 install/commit 之前暂停。
///
/// 这一拍专门暴露「读到的来源 A、最终采用的确是同服务的另一个来源 B」的竞争：
/// 此时禁止改写读取产物的来源身份，必须用 B 重新读取后再提交。
#[cfg(feature = "opencode-coordinator-tests")]
static WINDOWS_FROZEN_POST_READ_HOLD: std::sync::Mutex<Option<std::sync::Weak<BridgeStartHold>>> =
    std::sync::Mutex::new(None);

/// 仅测试：冷热快照在**终验通过**与**构造返回证据**之间的一次同步点。
///
/// Task 3 用它确定性地验证：证据代际必须是读取窗口内捕获的那个 epoch。若在这
/// 一拍推进监听代际（生产入口 `pause`），已经读完的旧证据不得再被结算——旧行
/// 保持待核对，也不会写入 native id。生产构建不持有该同步点。
#[cfg(feature = "opencode-coordinator-tests")]
static WINDOWS_FROZEN_PRE_RETURN_HOLD: std::sync::Mutex<Option<std::sync::Weak<BridgeStartHold>>> =
    std::sync::Mutex::new(None);

impl NativeHub {
    /// 仅测试：返回生产动作入口使用的同一把 permit，供集成夹具同步等待发送收尾。
    /// 不取得锁、不修改业务状态；调用方按正常 `lock_owned` 语义使用。
    #[cfg(feature = "opencode-coordinator-tests")]
    pub fn action_permit_for_tests(&self, action_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        NativeHub::action_permit(self, action_id)
    }

    /// 仅测试：在冻结核验返回后、任何快照读取或共享发布之前暂停一次。
    /// 与桥启动闸同形，生产构建不持有该同步点。
    #[cfg(feature = "opencode-coordinator-tests")]
    pub fn arm_windows_frozen_verify_hold_for_tests(&self, hold: &Arc<BridgeStartHold>) {
        *WINDOWS_FROZEN_VERIFY_HOLD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::downgrade(hold));
    }

    #[cfg(feature = "opencode-coordinator-tests")]
    async fn pass_windows_frozen_verify_hold(&self) {
        let hold = WINDOWS_FROZEN_VERIFY_HOLD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .and_then(|hold| hold.upgrade());
        if let Some(hold) = hold {
            hold.pass().await;
        }
    }

    /// 仅测试：冻结核验返回、生产来源槽选择之后、任何 HTTP 读取/发布之前暂停。
    /// 用于确定性构造「另一会话先占槽，worker 后放行」的真实并发边界。
    #[cfg(feature = "opencode-coordinator-tests")]
    pub fn arm_windows_frozen_slot_selected_hold_for_tests(&self, hold: &Arc<BridgeStartHold>) {
        *WINDOWS_FROZEN_SLOT_SELECTED_HOLD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::downgrade(hold));
    }

    /// 仅测试：冷 worker 读完、提交前的一次同步点（并发占槽用）。
    #[cfg(feature = "opencode-coordinator-tests")]
    pub fn arm_windows_frozen_post_read_hold_for_tests(&self, hold: &Arc<BridgeStartHold>) {
        *WINDOWS_FROZEN_POST_READ_HOLD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::downgrade(hold));
    }

    #[cfg(feature = "opencode-coordinator-tests")]
    async fn pass_windows_frozen_post_read_hold(&self) {
        let hold = WINDOWS_FROZEN_POST_READ_HOLD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .and_then(|hold| hold.upgrade());
        if let Some(hold) = hold {
            hold.pass().await;
        }
    }

    /// 仅测试：冷热快照的终验已过、尚未构造返回证据时暂停一次。
    /// 冷只读核对与热读取共用同一闸；先到达的返回点消费它。
    #[cfg(feature = "opencode-coordinator-tests")]
    pub fn arm_windows_frozen_pre_return_hold_for_tests(&self, hold: &Arc<BridgeStartHold>) {
        *WINDOWS_FROZEN_PRE_RETURN_HOLD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::downgrade(hold));
    }

    #[cfg(feature = "opencode-coordinator-tests")]
    async fn pass_windows_frozen_pre_return_hold(&self) {
        let hold = WINDOWS_FROZEN_PRE_RETURN_HOLD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .and_then(|hold| hold.upgrade());
        if let Some(hold) = hold {
            hold.pass().await;
        }
    }

    #[cfg(feature = "opencode-coordinator-tests")]
    async fn pass_windows_frozen_slot_selected_hold(&self) {
        let hold = WINDOWS_FROZEN_SLOT_SELECTED_HOLD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .and_then(|hold| hold.upgrade());
        if let Some(hold) = hold {
            hold.pass().await;
        }
    }

    /// 仅测试：下次该窗口的 view 取得许可后、读取来源前暂停。
    #[cfg(feature = "opencode-coordinator-tests")]
    pub fn windows_arm_view_permit_hold_for_tests(
        &self,
        session_id: &str,
        pid: u32,
        hold: &Arc<BridgeStartHold>,
    ) {
        let state = self.inner.state_lock();
        let key = state
            .windows_sources
            .values()
            .flat_map(|slot| slot.entries.keys())
            .find(|key| key.session_id == session_id && key.pid == pid)
            .expect("fixture must publish the window before arming the view hold")
            .clone();
        let mut holds = WINDOWS_VIEW_PERMIT_HOLDS.lock().unwrap();
        holds.retain(|_, hold| hold.strong_count() != 0);
        holds.insert(key, Arc::downgrade(hold));
    }

    /// 仅测试：在同步闭包内真实占住共用投影锁。
    #[cfg(feature = "opencode-coordinator-tests")]
    pub fn windows_hold_projection_lock_for_tests<T>(&self, while_locked: impl FnOnce() -> T) -> T {
        let _state = self.inner.state_lock();
        while_locked()
    }

    /// 隔离测试只读观察已经提交的修订，不驱动补读或响应下发。
    #[cfg(any(all(test, target_os = "macos"), feature = "opencode-coordinator-tests"))]
    pub fn windows_read_revision_for_tests(
        &self,
        session_id: &str,
        binding_token: &str,
    ) -> Option<u64> {
        let state = self.inner.state_lock();
        let mut revisions = state.windows_sources.values().flat_map(|slot| {
            slot.entries.iter().filter_map(|(key, entry)| {
                (key.session_id == session_id
                    && entry
                        .snapshot
                        .as_ref()
                        .is_some_and(|view| view.binding_token == binding_token))
                .then_some(entry.revision)
            })
        });
        let revision = revisions.next()?;
        revisions.next().is_none().then_some(revision)
    }

    /// 仅测试：直接取某窗口的读许可，用于在「许可已被持有」的状态下验证后续
    /// 设备库复核必须无等待。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn windows_lock_window_permit_for_tests(
        &self,
        session_id: &str,
        pid: u32,
    ) -> Option<Arc<tokio::sync::Mutex<()>>> {
        let state = self.inner.state_lock();
        let key = state
            .windows_sources
            .values()
            .flat_map(|slot| slot.entries.keys())
            .find(|key| key.session_id == session_id && key.pid == pid)?
            .clone();
        Some(self.inner.windows_read_permit(&key))
    }

    /// 仅测试：读取 seen 代际快照（集成夹具断言「发布失败不登记 seen」用）。
    #[cfg(any(all(test, target_os = "macos"), feature = "opencode-coordinator-tests"))]
    pub fn windows_seen_windows_for_tests(
        &self,
    ) -> std::collections::HashMap<(String, u32), Vec<u64>> {
        self.windows_seen_windows()
    }

    /// 仅测试：共享来源槽的只读身份快照，不创建/替换/修改 source 或 entries。
    /// 集成夹具用它证明 worker 复用了真正占槽的 client，而不是靠清空 entries 近似。
    #[cfg(feature = "opencode-coordinator-tests")]
    pub fn windows_source_slots_for_tests(
        &self,
    ) -> Vec<(
        crate::services::opencode_native::types::RuntimeKey,
        u64,
        usize,
        usize,
        usize,
        Arc<crate::services::opencode_native::NativeClient>,
    )> {
        let state = self.inner.state_lock();
        state
            .windows_sources
            .iter()
            .map(|(runtime, slot)| {
                (
                    runtime.clone(),
                    slot.revision,
                    slot.entries.len(),
                    slot.windows.len(),
                    std::sync::Arc::strong_count(&slot.source.client),
                    Arc::clone(&slot.source.client),
                )
            })
            .collect()
    }

    /// 仅测试：冷 worker 开始后，目标会话不得出现任何共享绑定（包括替换来源）。
    #[cfg(any(all(test, target_os = "macos"), feature = "opencode-coordinator-tests"))]
    pub fn windows_binding_count_for_tests(&self, session_id: &str) -> usize {
        let state = self.inner.state_lock();
        state
            .windows_sources
            .values()
            .flat_map(|slot| {
                slot.entries.iter().filter_map(|(key, entry)| {
                    (key.session_id == session_id
                        && entry
                            .snapshot
                            .as_ref()
                            .is_some_and(|snapshot| !snapshot.binding_token.is_empty()))
                    .then_some(())
                })
            })
            .count()
    }
}

/// 一个 (session_id, pid) 最近出现过的窗口进程代际。
///
/// `generations` 保存 Windows FILETIME（100ns），最新在前、最多 4 个；旧快照或在途
/// 跃迁仍可能引用其中任一值，所以不能只留「当前值」。`last_seen` 只用于容量淘汰，
/// 不是 TTL：远控关开、快照停留多久都不清除受保护引用。
#[derive(Clone, Debug)]
pub(crate) struct SeenGenerations {
    generations: Vec<u64>,
    last_seen: std::time::Instant,
}

impl Default for SeenGenerations {
    fn default() -> Self {
        Self {
            generations: Vec::new(),
            last_seen: std::time::Instant::now(),
        }
    }
}

const WINDOWS_SEEN_MAX_KEYS: usize = 64;
const WINDOWS_SEEN_MAX_GENERATIONS: usize = 4;

impl SeenGenerations {
    fn record(&mut self, creation: u64, now: std::time::Instant) {
        self.generations.retain(|known| *known != creation);
        self.generations.insert(0, creation);
        self.generations.truncate(WINDOWS_SEEN_MAX_GENERATIONS);
        self.last_seen = now;
    }

    #[cfg(test)]
    fn set_last_seen_for_test(&mut self, last_seen: std::time::Instant) {
        self.last_seen = last_seen;
    }
}

fn mark_seen_generations(
    seen: &mut std::collections::HashMap<(String, u32), SeenGenerations>,
    entries: impl IntoIterator<Item = ((String, u32), u64)>,
    protected: &[(String, u32)],
) {
    let now = std::time::Instant::now();
    for ((session_id, pid), creation) in entries {
        seen.entry((session_id, pid))
            .or_default()
            .record(creation, now);
    }
    if seen.len() <= WINDOWS_SEEN_MAX_KEYS {
        return;
    }
    let protected: std::collections::HashSet<(String, u32)> = protected.iter().cloned().collect();
    let mut evictable: Vec<_> = seen
        .iter()
        .filter(|(key, _)| !protected.contains(*key))
        .map(|(key, value)| (key.clone(), value.last_seen))
        .collect();
    evictable.sort_by_key(|(_, last_seen)| *last_seen);
    for (key, _) in evictable {
        if seen.len() <= WINDOWS_SEEN_MAX_KEYS {
            break;
        }
        seen.remove(&key);
    }
    if seen.len() > WINDOWS_SEEN_MAX_KEYS {
        log::warn!(
            "Windows 看板 seen 代际表暂超上限：{} > {}；当前观察/最近快照引用的键全部受保护，保留不淘汰",
            seen.len(),
            WINDOWS_SEEN_MAX_KEYS
        );
    }
}

/// 仅测试：让内层 `publish()` 在所有门禁通过后失败一次，用于证明
/// 「发布失败不登记 seen」。生产编译不包含（cfg 门禁）。
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
static PUBLISH_FAILURE_FOR_TESTS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 看板已发出过带身份的逐窗卡：登记 (session, pid) 与窗口进程代际。
/// 同键保留最近 4 代际，避免旧快照/迟到事件在 pid 复用后失去归属证据。
impl NativeHub {
    /// 仅测试：安排下一次内层发布失败（一次性）。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn fail_next_publish_for_tests(&self) {
        PUBLISH_FAILURE_FOR_TESTS.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// 单条登记**仅测试**可用：看板与发布路径必须使用带保护集的批量登记，
    /// 空保护集会让容量回收提前淘汰仍被快照/观察引用的代际。
    #[cfg(test)]
    pub(crate) fn mark_window_seen(&self, session_id: &str, pid: u32, creation: u64) {
        self.mark_windows_seen(
            std::iter::once(((session_id.to_owned(), pid), creation)),
            &[],
        );
    }

    /// 批量登记并回收。`protected` 必须由调用方传入当前 fresh 观察与最近快照引用；
    /// 受保护 key 永不因容量淘汰，全部受保护而超限时宁可暂超上限并告警。
    pub(crate) fn mark_windows_seen(
        &self,
        entries: impl IntoIterator<Item = ((String, u32), u64)>,
        protected: &[(String, u32)],
    ) {
        let mut seen = self
            .inner
            .windows_seen_windows
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        mark_seen_generations(&mut seen, entries, protected);
    }

    /// 已发布原生窗口的 (session_id, pid) → 最近代际集合。
    pub(crate) fn windows_seen_windows(
        &self,
    ) -> std::collections::HashMap<(String, u32), Vec<u64>> {
        self.inner
            .windows_seen_windows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(key, value)| (key.clone(), value.generations.clone()))
            .collect()
    }

    /// **Task 3**: cold verify's final settlement validation.
    ///
    /// Plain `with_current_snapshot` compares the global projection slot `state.source`,
    /// but the cold-read path's source lives in `windows_sources` -- a different instance;
    /// applying it blindly would make the cold verify never settle (or worse, settle on
    /// stale evidence). This checks the original epoch and the original source identity.
    #[cfg(any(windows, target_os = "macos"))]
    /// **落账前的终验**（调用方必须已持共享投影锁）。
    ///
    /// 收 `&State` 而不是自己取锁，是为了让「终验 + 落账」处在**同一个**提交边界：
    /// 换代（`pause`/`detach`）必须先拿到同一把 `state` 锁才能推进 `epoch`，因此
    /// 只要调用方在持锁期间完成终验与写入，换代就不可能被夹在中间。
    /// 反过来，若终验时 epoch/source 已不匹配，本次证据一律不落账。
    pub(crate) fn windows_settlement_current_locked(
        &self,
        state: &crate::services::opencode_native::projection::State,
        epoch: u64,
        runtime: &crate::services::opencode_native::types::RuntimeKey,
        client: &Arc<crate::services::opencode_native::NativeClient>,
    ) -> bool {
        if self.inner.epoch() != epoch {
            return false;
        }
        // 证据有两种来源：已写入共享槽的（view / 冷 worker 发布），槽内必须仍是
        // 同一 client；冷重启的临时来源不安装槽，槽内无该 runtime 才合法，若别人
        // 已发布来源则说明本次证据不再属于这次读取。
        match state.windows_sources.get(runtime) {
            Some(slot) => {
                Arc::ptr_eq(&slot.source.client, client) && !slot.source.client.is_invalidated()
            }
            None => !client.is_invalidated(),
        }
    }

    /// **逐窗只读核对的槽修订终验**（调用方必须已持共享投影锁）。
    ///
    /// 热路径的读取复用已发布槽的来源，证据里带着读取开始时的 revision；冷路径没有
    /// 槽，证据里是 `None`。结算前两种形态都必须仍成立：有槽且修订相同 / 无槽。
    /// 槽被替换、消失或冷读后新发布来源都拒绝，绝不只靠 epoch 放行。
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn windows_slot_revision_current_locked(
        &self,
        state: &crate::services::opencode_native::projection::State,
        runtime: &RuntimeKey,
        revision: Option<u64>,
    ) -> bool {
        match (state.windows_sources.get(runtime), revision) {
            (Some(slot), Some(expected)) => slot.revision == expected,
            (None, None) => true,
            _ => false,
        }
    }

    /// 锁内复验刚完成的逐窗读取。旧的队列凭据只能定位，无法单独授权归档。
    pub(in crate::services::opencode_native) fn archive_source_locked(
        &self,
        state: &State,
        epoch: u64,
        token: &str,
        identity: &crate::database::dao::opencode_outbox::WindowsQueueIdentity,
    ) -> Option<(u64, String)> {
        let slot = state.windows_sources.get(&identity.target.runtime)?;
        if self.inner.epoch() != epoch
            || slot.source.client.is_invalidated()
            || slot.source.descriptor.explicit
        {
            return None;
        }
        let mut matched = slot.entries.iter().filter_map(|(key, entry)| {
            let s = entry.snapshot.as_ref()?;
            let e = slot.windows.get(key)?;
            (s.binding_token == token
                && !e.membership.restricted()
                && s.target == identity.target
                && Arc::ptr_eq(&s.source_client, &slot.source.client)
                && e.queue_identity(&s.target).as_ref() == Some(identity)
                && e.membership.observation
                    == self
                        .inner
                        .observation
                        .membership_revision(&s.target.session_id)
                && self.windows_scoped_anchor_current_locked(
                    &s.target.session_id,
                    &e.window,
                    e.creation,
                    e.peer,
                    identity.window_identity.as_deref()?,
                ))
            .then(|| (slot.revision, e.membership.revision.clone()))
        });
        let current = matched.next()?;
        matched.next().is_none().then_some(current)
    }

    /// **逐窗只读核对的原窗/服务代际终验**（调用方已持 DB 锁 + 共享投影锁）。
    ///
    /// 全程无网络：只用进程创建时刻、观察注册表与 TCP/登记事实复核读取时冻结的
    /// 窗口身份、窗口创建代际与服务接收方代际。epoch 只管监听代际，不能替代这三者；
    /// 任一不符 ⇒ 本次证据不再属于原窗，零落账。
    #[cfg(any(windows, target_os = "macos"))]
    pub(in crate::services::opencode_native) fn windows_scoped_anchor_current_locked(
        &self,
        session_id: &str,
        window: &super::super::binding_gate::LockedWindow,
        window_creation: u64,
        peer: VerifiedPeer,
        window_identity: &str,
    ) -> bool {
        use super::super::platform_target::process_creation;
        if self.inner.isolated_observation_unavailable()
            || process_creation(window.pid) != Some(window_creation)
        {
            return false;
        }
        let opened = self.inner.windows_opened_sessions(Some(session_id));
        let Ok(selected) = selected_window_identity(&opened, Some((window, window_creation)))
        else {
            return false;
        };
        selected.identity == window_identity
            && self
                .inner
                .windows_window_observed(session_id, window, window_creation, peer)
    }

    /// None 表示整批观察仍在变化。不得把它等价为“已确认没有原窗”。
    pub(crate) fn windows_opened_sessions_checked(
        &self,
        session_id: &str,
    ) -> Option<Vec<crate::monitor::opencode_observation::WindowsOpened>> {
        self.inner
            .observation
            .windows_opened_sessions_checked(&self.inner.input.home, Some(session_id))
    }

    fn write_windows(
        &self,
        session_id: &str,
    ) -> Result<Vec<crate::monitor::opencode_observation::WindowsOpened>, NativeError> {
        let (opened, unresolved) = self
            .inner
            .observation
            .windows_write_set_checked(&self.inner.input.home, session_id)
            .ok_or_else(read_busy)?;
        if unresolved && !opened.is_empty() {
            return Err(super::super::managed_admission::shared_window_scope());
        }
        Ok(opened)
    }

    /// 仅隔离原生夹具：以该 Hub 注入的观察源模拟一次发布，禁止读宿主 scan_bus。
    /// 活动行和身份同时生成，退役裸行的负向夹具由调用者另行注入。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn board_snapshot_for_tests(
        &self,
        version: u64,
    ) -> crate::adapter::scan_bus::RemoteSessionSnapshot {
        use crate::adapter::opencode::{OpenCodeWindow, OpenCodeWindows};
        let mut windows = OpenCodeWindows::default();
        let mut sessions = Vec::new();
        let mut window_creations = HashMap::new();
        for opened in self.windows_opened_sessions(None) {
            let Some(boot) = opened.boot else { continue };
            let mut row = super::super::actions::session_card(
                &opened.session_id,
                opened.directory.as_deref().unwrap_or_default(),
            );
            row.pid = opened.pid;
            row.project_name = std::path::Path::new(&row.project_path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            sessions.push(row);
            window_creations.insert(opened.pid, opened.process_creation);
            windows.active.push(OpenCodeWindow {
                identity: opened.identity,
                session_id: opened.session_id,
                pid: opened.pid,
                boot,
                process_creation: opened.process_creation,
                directory: opened.directory,
                revision: version,
                runtime_state_known: false,
                summary_state: Default::default(),
                display_lease: None,
            });
        }
        self.merge_board_display(&mut sessions, &mut windows);
        crate::adapter::scan_bus::RemoteSessionSnapshot {
            data: crate::session::SessionsResponse {
                total_count: sessions.len(),
                waiting_count: 0,
                sessions,
            },
            opencode_windows: windows,
            window_creations,
            version,
        }
    }

    pub(crate) fn windows_opened_sessions(
        &self,
        session_id: Option<&str>,
    ) -> Vec<crate::monitor::opencode_observation::WindowsOpened> {
        self.inner.windows_opened_sessions(session_id)
    }
}

#[cfg(all(
    any(windows, target_os = "macos"),
    any(test, feature = "opencode-coordinator-tests")
))]
impl HubInner {
    /// 仅测试：消费「下一次内层发布失败」的意图（一次性）。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub(crate) fn take_publish_failure_for_tests(&self) -> bool {
        PUBLISH_FAILURE_FOR_TESTS.swap(false, std::sync::atomic::Ordering::SeqCst)
    }

    /// 仅测试：当前共享槽里所有已安装来源的连接。夹具用它表示「来源在结算前失效」，
    /// 与客户端本地 invalidated 位不同。
    pub(crate) fn windows_source_clients_for_tests(
        &self,
    ) -> Vec<Arc<crate::services::opencode_native::NativeClient>> {
        let state = self.state_lock();
        state
            .windows_sources
            .values()
            .map(|slot| Arc::clone(&slot.source.client))
            .collect()
    }
}

#[cfg(all(test, windows))]
mod windows_seen_tests {
    use super::*;

    #[test]
    fn seen_generations_are_bounded_and_keep_recent_pid_reuse_history() {
        let hub = NativeHub::new(crate::remote::pairing::DeviceStore::memory());
        for creation in 10..14 {
            hub.mark_window_seen("ses", 42, creation);
        }
        hub.mark_window_seen("ses", 42, 14);
        hub.mark_window_seen("ses", 42, 15);
        let seen = hub.windows_seen_windows();
        assert_eq!(seen[&("ses".to_owned(), 42)], vec![15, 14, 13, 12]);
        assert!(!seen[&("ses".to_owned(), 42)].contains(&10));
    }

    #[test]
    fn seen_evicts_oldest_unprotected_key_but_never_current_snapshot_reference() {
        let hub = NativeHub::new(crate::remote::pairing::DeviceStore::memory());
        hub.mark_windows_seen(
            (0..WINDOWS_SEEN_MAX_KEYS)
                .map(|index| ((String::from("old"), index as u32 + 1), 100 + index as u64)),
            &[],
        );
        let protected = ("protected".to_owned(), 999);
        // 显式拉开 last_seen，证明淘汰顺序不是 HashMap 迭代顺序。
        hub.inner
            .windows_seen_windows
            .lock()
            .unwrap()
            .get_mut(&("old".to_owned(), 1))
            .unwrap()
            .set_last_seen_for_test(std::time::Instant::now() - std::time::Duration::from_secs(10));
        hub.mark_windows_seen(
            std::iter::once(((String::from("protected"), 999), 500)),
            std::slice::from_ref(&protected),
        );
        let seen = hub.windows_seen_windows();
        assert_eq!(seen.len(), WINDOWS_SEEN_MAX_KEYS);
        assert!(seen.contains_key(&protected));
        assert!(
            !seen.contains_key(&("old".to_owned(), 1)),
            "最旧未保护键应先淘汰"
        );
    }

    #[test]
    fn seen_allows_temporary_overflow_when_every_key_is_protected() {
        let hub = NativeHub::new(crate::remote::pairing::DeviceStore::memory());
        let protected: Vec<_> = (0..WINDOWS_SEEN_MAX_KEYS + 1)
            .map(|index| ("fresh".to_owned(), index as u32 + 1))
            .collect();
        hub.mark_windows_seen(
            protected
                .iter()
                .map(|(_, pid)| ((String::from("fresh"), *pid), 100 + u64::from(*pid))),
            &protected,
        );
        assert_eq!(hub.windows_seen_windows().len(), WINDOWS_SEEN_MAX_KEYS + 1);
    }
}

/// 只有订阅补读使用有界重试。内部冷队首必须保留原有的等待语义。
enum WindowPublication<'a> {
    View {
        device: Option<&'a str>,
        verify: &'a dyn Fn() -> Result<(), NativeError>,
    },
    Subscription,
    Internal,
}

// 仅当前测试 Future 的一次性同步点，回调在设备库与投影锁外。
#[cfg(all(test, target_os = "macos"))]
tokio::task_local! {
    static COMMIT_PROBE: (bool, std::cell::RefCell<Option<Box<dyn FnOnce(&str) + Send>>>);
}

#[cfg(all(test, target_os = "macos"))]
impl NativeHub {
    pub(crate) async fn with_window_commit_probe_for_tests<T>(
        after_commit: bool,
        probe: impl FnOnce(&str) + Send + 'static,
        read: impl std::future::Future<Output = T>,
    ) -> T {
        COMMIT_PROBE
            .scope(
                (after_commit, std::cell::RefCell::new(Some(Box::new(probe)))),
                read,
            )
            .await
    }
}

#[cfg(all(test, target_os = "macos"))]
fn probe_window_commit(after_commit: bool, token: &str) {
    let _ = COMMIT_PROBE.try_with(|(after, probe)| {
        if *after == after_commit {
            if let Some(f) = probe.take() {
                f(token);
            }
        }
    });
}

/// 无发布只读核心产出的最小事实集（不进入任何共享状态，直接交还调用方）。
struct WindowsReadonlyFacts {
    review_inbox: Result<Vec<InboxView>, NativeError>,
    binding_token: String,
    target: NativeTarget,
    project_id: Option<String>,
    location: String,
}

/// 核对旧槽时绑定它发布时的成员修订；新发现和队首核验使用各自起点的修订。
/// 快照只用于精确清理旧槽，冷恢复自行发布后转为跟踪该快照。
#[cfg(target_os = "macos")]
struct ScopeReadAnchor {
    // 仅已排队的受控首句在本次续派期间持有，热槽、冷读和重读共用原收据。
    creation: Option<Arc<super::super::lifecycle::location::Location>>,
    key: WindowsWindowKey,
    original: Option<Arc<Snapshot>>,
    epoch: u64,
    observation: u128,
}

#[cfg(target_os = "macos")]
impl ScopeReadAnchor {
    fn capture_current(
        state: &State,
        key: &WindowsWindowKey,
        runtime: &RuntimeKey,
        epoch: u64,
        observation: u128,
    ) -> Self {
        let original = state
            .windows_sources
            .get(runtime)
            .filter(|slot| {
                slot.windows
                    .get(key)
                    .is_some_and(|ev| ev.membership.observation == observation)
            })
            .and_then(|slot| slot.entries.get(key))
            .and_then(|entry| entry.snapshot.clone());
        Self {
            creation: None,
            key: key.clone(),
            original,
            epoch,
            observation,
        }
    }

    fn retire(&self, inner: &HubInner) {
        inner.retire_window_scope(
            &self.key,
            self.original.as_ref(),
            self.epoch,
            self.observation,
        );
    }

    // 此回调只观察已绑定的原生位置；是否交付正文仍由原绑定门决定。
    fn observe_location(
        &self,
        inner: &HubInner,
        root: &Value,
        location: &str,
        directory_changed: bool,
    ) {
        if native_scope_conflicts(
            root,
            &self.key.session_id,
            location,
            None,
            directory_changed,
        ) {
            self.retire(inner);
        }
    }

    /// 同一次取样完成判定与撤权。未解与异端都不能放行，只有异端能撤权。
    fn peer_current(
        &self,
        inner: &HubInner,
        window: &super::super::binding_gate::LockedWindow,
        creation: u64,
        peer: VerifiedPeer,
    ) -> bool {
        let observed =
            inner.windows_window_peer_match(&self.key.session_id, window, creation, peer);
        if observed == Some(false) {
            self.retire(inner);
        }
        observed == Some(true)
    }
}

// 服务发现和队首复用的核验有多层布尔接口，部分调用方还持有投影锁。
// 只在当前读取 Future 内记录原窗的已证异端，退出共用核验后再按原锚撤权。
// 不跨 spawn 传播，未知或后续匹配都不能覆盖已经观察到的冲突。
#[cfg(target_os = "macos")]
tokio::task_local! {
    static ACTIVE_PEER_READ: PeerRead;
}

#[cfg(target_os = "macos")]
struct PeerRead {
    sid: String,
    window: super::super::binding_gate::LockedWindow,
    creation: u64,
    expected: VerifiedPeer,
    changed: std::cell::Cell<bool>,
}

#[cfg(target_os = "macos")]
impl ScopeReadAnchor {
    async fn track_peer<F: std::future::Future>(
        sid: &str,
        window: &super::super::binding_gate::LockedWindow,
        creation: u64,
        expected: VerifiedPeer,
        read: F,
    ) -> (F::Output, bool) {
        let facts = PeerRead {
            sid: sid.to_owned(),
            window: window.clone(),
            creation,
            expected,
            changed: std::cell::Cell::new(false),
        };
        ACTIVE_PEER_READ
            .scope(facts, async move {
                let result = read.await;
                (result, ACTIVE_PEER_READ.with(|facts| facts.changed.get()))
            })
            .await
    }

    /// 无绑定的 GET 也可能已有热槽。只接受本次读取前唯一的同窗原快照。
    fn published(
        state: &State,
        key: &WindowsWindowKey,
        epoch: u64,
    ) -> Option<(Self, VerifiedPeer)> {
        let mut snapshots = state.windows_sources.values().filter_map(|slot| {
            let original = slot.entries.get(key)?.snapshot.as_ref()?;
            Some((original, slot.windows.get(key)?))
        });
        let (original, evidence) = snapshots.next()?;
        if snapshots.next().is_some() {
            return None;
        }
        Some((
            Self {
                creation: None,
                key: key.clone(),
                original: Some(Arc::clone(original)),
                epoch,
                observation: evidence.membership.observation,
            },
            evidence.peer,
        ))
    }
}

#[cfg(target_os = "macos")]
pub(super) fn record_read_peer(
    sid: &str,
    window: &super::super::binding_gate::LockedWindow,
    creation: u64,
    actual: VerifiedPeer,
    window_current: impl FnOnce() -> bool,
) {
    let _ = ACTIVE_PEER_READ.try_with(|read| {
        if read.sid == sid
            && read.window == *window
            && read.creation == creation
            && read.expected != actual
            && window_current()
        {
            read.changed.set(true);
        }
    });
}

/// 共享操作继续引用读时的原桥。跨异步请求后不从新监听或新桥借用就绪状态。
struct ReadBridgeProof {
    listener: u64,
    runtime: Option<Arc<super::super::bridge::BridgeRuntime>>,
    pin: Option<super::super::bridge::WindowsBridgeConfirmation>,
}

impl ReadBridgeProof {
    /// 同一已证服务的正式会话记录决定项目和位置。插件只报 SID 时无需先打开
    /// 兄弟窗的详情，有位置时必须和原生位置逐字相同，别名也不能混用。
    #[cfg(target_os = "macos")]
    fn verifies_managed_members(
        &self,
        hub: &NativeHub,
        target: &NativeTarget,
        location: &str,
        opened: &[crate::monitor::opencode_observation::WindowsOpened],
        peer: VerifiedPeer,
    ) -> Option<bool> {
        if Path::new(location).canonicalize().ok()? != target.directory {
            return Some(false);
        }
        if self.pin.is_none()
            || opened.len() < 2
            || !opened.iter().all(|member| {
                member.session_id == target.session_id
                    && member.boot.as_deref().is_some_and(|boot| !boot.is_empty())
                    && member
                        .directory
                        .as_deref()
                        .is_none_or(|dir| dir == location)
                    && matches!(platform_target::explicit_endpoint(member.pid), Ok(None))
            })
        {
            return None;
        }
        let matched = super::super::macos_tcp_table::shared_direct_peer(opened, peer)?;
        // TCP 扫描期间仍可能关窗、丢登记或越过新鲜度期限，终验必须复用原集合。
        (hub.inner
            .observation
            .windows_write_set_checked(&hub.inner.input.home, &target.session_id)
            .is_some_and(|(fresh, unresolved)| !unresolved && fresh == opened)
            && self.runtime.as_ref().is_some_and(|bridge| {
                self.pin
                    .as_ref()
                    .is_some_and(|pin| bridge.confirmation_attached(pin))
                    && hub
                        .bridge_runtime()
                        .is_some_and(|current| Arc::ptr_eq(&current, bridge))
            })
            && hub.http_bound_token() == self.listener)
            .then_some(matched)
    }

    fn current(&self, hub: &NativeHub, target: &NativeTarget) -> Result<bool, NativeError> {
        checked_bridge_read(|| {
            // 失败也只能描述本代监听和本次实际检查过的桥，不能把旧桥的 PeerAbsent
            // 解释成当前桥正在监听。只有确认成功时还需重验原目标的 pin。
            let same_bridge = match (&self.runtime, hub.bridge_runtime()) {
                (None, None) => true,
                (Some(runtime), Some(current)) => {
                    Arc::ptr_eq(runtime, &current)
                        && !runtime.is_stopped()
                        && self.pin.as_ref().is_none_or(|pin| {
                            runtime.confirmation_matches(pin, &target.session_id, &target.directory)
                        })
                }
                _ => false,
            };
            same_bridge && hub.http_bound_token() == self.listener
        })
        .ok_or_else(read_busy)
    }
}

/// 文件投影仍完整发布，只有获取共享状态锁时采用有界等待。
#[derive(Clone, Copy, PartialEq, Eq)]
enum WindowsReadMode {
    Preview,
    View,
    Files,
}

impl WindowsReadMode {
    fn lock(self, inner: &HubInner) -> Result<std::sync::MutexGuard<'_, State>, NativeError> {
        match self {
            Self::Files => inner.try_state_lock(),
            Self::View | Self::Preview => Ok(inner.state_lock()),
        }
    }
}

/// 只读核心的一次产物：`publish_view=true` 只填 `view`，`false` 只填 `facts` /
/// `scoped_binding`；两者都不触碰 commit/发布/凭据路径。
struct WindowsReadonlyCore {
    view: Option<(PublicNativeView, WindowsReadSubscription)>,
    facts: Option<WindowsReadonlyFacts>,
    scoped_binding: Option<String>,
    evidence: Option<WindowsAdmissionEvidence>,
    route_status: WindowsViewRouteStatus,
}

/// 逐窗重选预览的纯只读投影产物：目标/令牌/目录与同一次投影的窗口作用域串。
///
/// 它不是写授权；`scoped_binding` 只用于让确认链用**同一窗口 scope** 复算令牌。
pub(crate) struct WindowsPreviewProjection {
    pub(crate) binding_token: String,
    pub(crate) target: NativeTarget,
    pub(crate) location: String,
    pub(crate) scoped_binding: Option<String>,
    pub(crate) evidence: Option<WindowsAdmissionEvidence>,
}

fn window_source_scope(
    key: &WindowsWindowKey,
    creation: u64,
    peer_creation: u64,
    revision: u64,
) -> String {
    format!(
        "{}:{creation}:{}:{peer_creation}:{revision}",
        key.pid, key.boot
    )
}

/// 与 `projection::refresh_raw_from_source` 内部完全同形的窗口作用域串：
/// `scope\0location[\0projectID]`。成功投影已保证原生 location 与会话 path 逐字
/// 相等（见 `projection.rs` 中 `binding_scope.is_some() && native_scope != ...` 的
/// 拒绝分支），因此这里重建的字符串就是绑定令牌实际采用的输入。
fn window_scoped_binding(scope: &str, location: &str, project_id: Option<&str>) -> String {
    match project_id {
        Some(project_id) => format!("{scope}\0{location}\0{project_id}"),
        None => format!("{scope}\0{location}"),
    }
}

impl NativeHub {
    // 调用方还必须通过共用动作账本的 claim。读投影和桥的 hello 都不能授予写权限。
    pub(in crate::services::opencode_native) async fn prepare_windows_action_transport(
        &self,
        snapshot: &DispatchSnapshot,
        intent: super::super::client::WindowsWriteIntent,
    ) -> Result<WindowsDispatchReady, NativeError> {
        if intent.target != snapshot.target {
            return Err(source_changed());
        }
        let binding = self.windows_action_binding(snapshot)?;
        self.prepare_windows_dispatch(binding, intent, snapshot)
            .await
    }

    /// 只读：按会话 + 绑定令牌从 Windows 视图槽取回本进程已发布的会话与目标。
    /// 不重建来源、不触网；纯本地控制操作与 outbox 读取用它绕过在线快照。
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn cached_windows_context_for_binding(
        &self,
        session_id: &str,
        token: &str,
    ) -> Option<(Session, NativeTarget)> {
        if token.is_empty() {
            return None;
        }
        let state = self.inner.state_lock();
        for slot in state.windows_sources.values() {
            for (key, entry) in slot.entries.iter() {
                if key.session_id != session_id {
                    continue;
                }
                if let Some(snapshot) = entry.snapshot.as_ref() {
                    if snapshot.binding_token == token {
                        return Some((snapshot.session.clone(), snapshot.target.clone()));
                    }
                }
            }
        }
        None
    }

    pub(in crate::services::opencode_native) fn notify_s8(
        &self,
        ticket: S8Ticket,
        stage: super::super::connectivity::ConnectivityStage,
    ) {
        self.notify_s8_batch(&[(ticket, stage)]);
    }

    pub(in crate::services::opencode_native) fn notify_s8_batch(
        &self,
        notifications: &[(S8Ticket, super::super::connectivity::ConnectivityStage)],
    ) {
        if notifications.is_empty() {
            return;
        }
        let Ok(mut state) = self.inner.try_state_lock() else {
            // pending 仍归当前票。由该来源已有订阅泵在空闲拍补发，不为每次失败起新任务。
            return;
        };
        for slot in state.windows_sources.values_mut() {
            for notification in notifications {
                self.notify_s8_slot(slot, Some(*notification));
            }
        }
    }

    fn notify_s8_slot(
        &self,
        slot: &mut WindowsSourceState,
        expected: Option<(S8Ticket, super::super::connectivity::ConnectivityStage)>,
    ) {
        if slot.source.client.is_invalidated() {
            return;
        }
        let mut cache = self
            .inner
            .last_s8_stages
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if cache.pending.is_empty() {
            return;
        }
        for (key, entry) in &mut slot.entries {
            if expected.is_none() && entry.tx.receiver_count() == 0 {
                continue;
            }
            let Some(snapshot) = &entry.snapshot else {
                continue;
            };
            if !Arc::ptr_eq(&snapshot.source_client, &slot.source.client) {
                continue;
            }
            let Some(evidence) = slot.windows.get(key) else {
                continue;
            };
            let Some(route) =
                verified_route_key(&key.session_id, &evidence.window, evidence.creation)
            else {
                continue;
            };
            let window = s8_window(&key.session_id, &route.window_identity);
            if !cache.pending.contains(&window) {
                continue;
            }
            let Some(&(ticket, stage)) = cache.entries.get(&window) else {
                continue;
            };
            if expected.is_some_and(|(last, expected_stage)| {
                last.order != ticket.order || expected_stage != stage
            }) || ticket.generation != self.s8_generation(None)
                || ticket.binding != <[u8; 32]>::from(Sha256::digest(&snapshot.binding_token))
            {
                continue;
            }
            #[cfg(target_os = "macos")]
            if !evidence.membership.current(self, &key.session_id) {
                continue;
            }
            // 只推进展示修订，保留正在等待补读的原 Arc 和来源修订。
            cache.pending.remove(&window);
            entry.revision += 1;
            entry.tx.send_replace(entry.revision);
        }
    }

    /// 只给诊断补齐省略的查询窗；不刷新、不探测，也不参与动作准入。
    pub(super) fn s8_bound_window(&self, sid: &str, token: &str) -> Option<String> {
        if token.is_empty() {
            return None;
        }
        let state = self.inner.state_lock();
        let mut windows = state.windows_sources.values().flat_map(|slot| {
            slot.entries.iter().filter_map(move |(key, entry)| {
                let snapshot = entry.snapshot.as_ref()?;
                let evidence = slot.windows.get(key)?;
                if key.session_id != sid
                    || snapshot.binding_token != token
                    || slot.source.client.is_invalidated()
                {
                    return None;
                }
                verified_route_key(sid, &evidence.window, evidence.creation)
                    .map(|key| key.window_identity)
            })
        });
        let window = windows.next()?;
        windows.next().is_none().then_some(window)
    }

    fn windows_action_binding(
        &self,
        snapshot: &DispatchSnapshot,
    ) -> Result<WindowsReadSubscription, NativeError> {
        let binding = self.original_action_binding(snapshot)?;
        if !self.windows_subscription_current(&binding) {
            return Err(source_changed());
        }
        Ok(binding)
    }

    // 撤权只查原动作锚，不能让此后的网络缺证掩盖同连接已经读到的冲突。
    fn original_action_binding(
        &self,
        snapshot: &DispatchSnapshot,
    ) -> Result<WindowsReadSubscription, NativeError> {
        let binding = {
            let state = self.inner.state_lock();
            let slot = state
                .windows_sources
                .get(&snapshot.target.runtime)
                .filter(|slot| Arc::ptr_eq(&slot.source.client, &snapshot.source_client))
                .ok_or_else(source_changed)?;
            let mut matches = slot.entries.iter().filter(|(key, entry)| {
                key.session_id == snapshot.target.session_id
                    && entry.snapshot.as_ref().is_some_and(|current| {
                        current.binding_token == snapshot.binding_token
                            && current.target == snapshot.target
                    })
            });
            let (key, _) = matches.next().ok_or_else(source_changed)?;
            if matches.next().is_some() {
                return Err(source_changed());
            }
            WindowsReadSubscription {
                runtime: snapshot.target.runtime.clone(),
                key: key.clone(),
                revision: slot.revision,
                epoch: self.inner.epoch(),
                source: Arc::clone(&slot.source),
                binding: snapshot.binding_token.clone(),
                evidence: slot.windows.get(key).cloned().ok_or_else(source_changed)?,
            }
        };
        #[cfg(target_os = "macos")]
        if binding.epoch != snapshot.read_epoch
            || snapshot.window_scope_revision.as_deref()
                != Some(binding.evidence.membership.revision.as_str())
        {
            return Err(source_changed());
        }
        Ok(binding)
    }

    /// 从当前动作绑定与数据库逐窗路由取得证据，不接受调用方拼装的路由。
    ///
    /// **明确无行**返回 `Ok(None)`：调用方仅限 P2-1 上传签发，用它区分「首次
    /// 发送前的新窗」与「路由不符」；其余路径必须经
    /// [`Self::try_verified_window_route`] 把无行当拒绝。本函数只读（单条
    /// SELECT），不建行、不写库，也不认领任何路由。
    fn verified_window_route_if_present(
        &self,
        snapshot: &DispatchSnapshot,
    ) -> Result<Option<VerifiedWindowRoute>, NativeError> {
        let binding = self.windows_action_binding(snapshot)?;
        let evidence = &binding.evidence;
        let target = &snapshot.target;
        let opened = self.windows_opened_sessions(Some(&target.session_id));
        let observed =
            selected_window_identity(&opened, Some((&evidence.window, evidence.creation)))?;
        let identity = crate::monitor::opencode_observation::windows_window_key(
            &evidence.window,
            evidence.creation,
        );
        let boot = evidence
            .window
            .boot
            .as_deref()
            .filter(|value| !value.is_empty())
            .ok_or_else(source_changed)?;
        let project_id = evidence
            .project_id
            .as_deref()
            .filter(|value| !value.is_empty())
            .ok_or_else(source_changed)?;
        let window_creation = i64::try_from(evidence.creation).map_err(|_| source_changed())?;
        let lookup_key = crate::database::dao::opencode_windows_window_routes::RouteKey {
            session_id: target.session_id.clone(),
            window_identity: identity.clone(),
            window_pid: i64::from(evidence.window.pid),
            window_creation,
            window_boot: boot.to_owned(),
        };
        // 身份完整性必须先于行存在性：缺证/错窗是确定拒绝，不能被当成「新窗」。
        if identity.is_empty()
            || observed.identity != identity
            || observed.session_id != target.session_id
            || observed.pid != evidence.window.pid
            || observed.process_creation != evidence.creation
            || observed.boot.as_deref() != Some(boot)
            || evidence.window.pid == 0
            || evidence.creation == 0
            || evidence.peer.creation == 0
            || target.session_id.is_empty()
            || target.runtime.service_id.is_empty()
            || target.runtime.pid == 0
            || target.runtime.started_at_ms <= 0
            || evidence.window.started_at_ms <= 0
            || evidence.location.is_empty()
        {
            return Err(source_changed());
        }
        let row = self
            .store()
            .try_with(|conn| {
                crate::database::dao::opencode_windows_window_routes::get_window_route(
                    conn,
                    &lookup_key,
                )
            })
            .ok_or_else(source_changed)?
            .map_err(|_| source_changed())?;
        // 明确无行：上游调用方决定是「首次发送前」还是拒绝。
        let Some(row) = row else { return Ok(None) };
        let route = verified_window_route_from_row(
            &row,
            &lookup_key,
            &evidence.window,
            evidence.window.started_at_ms,
            target,
            evidence.peer,
            &evidence.location,
            project_id,
        )
        .ok_or_else(source_changed)?;
        if !self.windows_subscription_current(&binding) {
            return Err(source_changed());
        }
        Ok(Some(route))
    }

    /// 只读复核既有逐窗路由：缺行/字段不符/非 active/版本非法一律 fail closed。
    /// 缺行不是「可首发」的授权来源；上传签发另走
    /// [`Self::windows_upload_identity_without_route`] 的完整逐窗验证。
    pub(in crate::services::opencode_native) fn try_verified_window_route(
        &self,
        snapshot: &DispatchSnapshot,
        requested_identity: &str,
    ) -> Result<VerifiedWindowRoute, NativeError> {
        let route = self
            .verified_window_route_if_present(snapshot)?
            .ok_or_else(source_changed)?;
        if requested_identity.is_empty() || route.key().window_identity != requested_identity {
            return Err(source_changed());
        }
        Ok(route)
    }

    pub(in crate::services::opencode_native) fn windows_queue_identity(
        &self,
        snapshot: &DispatchSnapshot,
    ) -> Result<crate::database::dao::opencode_outbox::WindowsQueueIdentity, NativeError> {
        let binding = self.windows_action_binding(snapshot)?;
        let identity = crate::monitor::opencode_observation::windows_window_key(
            &binding.evidence.window,
            binding.evidence.creation,
        );
        // 缺少完整逐窗证据即拒绝；旧 scope 保留原格式，不能提升旧凭据。
        self.try_verified_window_route(snapshot, &identity)
            .map(|route| route.queue_identity())
    }

    /// P2-1 上传签发入口：按**已发布窗口绑定**取回完整逐窗队列身份。
    ///
    /// 只读：不建路由、不写库、不发起任何业务写，也不检查/消费任何授权对象。
    /// 两条来源：
    ///
    /// 1. 已存在逐窗路由：经 [`Self::try_verified_window_route`] 的同一份判据
    ///    复核路由行/服务代际后，仍必须经
    ///    [`Self::windows_confirm_upload_binding`] 做与首发相同的**实时桥确认**
    ///    （绑定仍有效但桥失效/未确认时同样失败关闭）；
    /// 2. **明确无路由行的原窗首发**（D1）：`windows_action_authority_seed` 对
    ///    Send 做完整逐窗验证——已发布绑定复核、唯一窗、Send 契约与逐操作准入、
    ///    桥会话确认、订阅仍当前、project_id 非空——全部成立才从同一份证据
    ///    只读构造身份。**不建路由**：路由仍由首次 Send 在同一事务内认领并消费
    ///    该附件对象。
    ///
    /// 两条来源共用 [`Self::windows_confirm_upload_binding`] 的同一份实时桥确认
    /// 判据（与 `/view` 的公共归属同源），不存在「路由行在、桥已失效仍可签发」。
    ///
    /// 缺 window_identity 或 project_id 一律拒绝；无行分支不复用任何裸 SID 或
    /// 旧凭据格式。
    ///
    /// 注意：不能改用单槽 `dispatch_snapshot` 解析 Windows 绑定——该入口走非窗口
    /// 全局来源，Windows 带 binding_gate 时会直接拒绝（裸 SID 不得退化为窗口证明），
    /// 证明不了本窗归属。
    pub(crate) async fn windows_upload_queue_identity(
        &self,
        session: &Session,
        window_identity: &str,
        device_id: &str,
        observed_revision: &str,
        binding_token: &str,
    ) -> Result<
        (
            crate::database::dao::opencode_outbox::WindowsQueueIdentity,
            String,
            bool,
        ),
        NativeError,
    > {
        if binding_token.is_empty() {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "the selected native binding changed",
            ));
        }
        let snapshot = self
            .windows_send_snapshot(&session.id, binding_token)
            .await?;
        if snapshot.binding_token != binding_token || snapshot.target.session_id != session.id {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "the selected native binding changed",
            ));
        }
        if !snapshot.contract_attachments
            || !snapshot.pending.is_empty()
            || snapshot.forms_unavailable.is_some()
            || snapshot.permissions_unavailable.is_some()
        {
            return Err(NativeError::new(
                codes::OC_CONTRACT_MISSING,
                "attachment upload unavailable",
            ));
        }
        let seed = self
            .windows_action_authority_seed(&snapshot, NativeOperationId::Send)
            .await?;
        let route = self.verified_window_route_if_present(&snapshot)?;
        let revision = seed.capability_revision_for_route(
            device_id,
            self.http_bound_token(),
            route.as_ref().map(VerifiedWindowRoute::route_version),
        );
        #[cfg(target_os = "macos")]
        let revision = initial_mode::revision(revision, snapshot.initial_mode.as_deref());
        if revision != observed_revision {
            return Err(source_changed());
        }
        let identity = match route {
            Some(route) => route.queue_identity(),
            None => Self::windows_upload_identity_without_route(&seed)?,
        };
        if identity.window_identity.as_deref() != Some(window_identity)
            || identity.project_id.as_deref().is_none_or(str::is_empty)
        {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "the selected native window changed",
            ));
        }
        Ok((
            identity,
            seed.binding.evidence.membership.revision.clone(),
            seed.shared_session(),
        ))
    }

    /// 无既有逐窗路由时（D1 新窗首发）的只读上传身份。
    ///
    /// 复用首次写权 seed 的**同一份只读前置**：已发布绑定、唯一窗、Send 契约与
    /// 逐操作准入、桥会话确认、订阅仍当前、project_id 非空；全部成立才从证据
    /// 构造完整逐窗身份。零 DB 写、零路由认领、零会话写。任何一项不成立都按
    /// seed 的受控拒绝返回（归属未证/换代），绝不降级成 SID 身份。
    fn windows_upload_identity_without_route(
        seed: &WindowsVerifiedRouteSeed,
    ) -> Result<crate::database::dao::opencode_outbox::WindowsQueueIdentity, NativeError> {
        // seed 的字段已在构造期逐项验证；这里仍 fail closed 复核必需的完整窗字段
        // （空身份不得写进授权对象）。
        if seed.key.window_identity.is_empty()
            || seed.key.window_boot.is_empty()
            || seed.key.window_pid <= 0
            || seed.key.window_creation <= 0
            || seed.window_started_at_ms <= 0
            || seed.peer.creation == 0
            || seed.project_id.is_empty()
            || seed.location.is_empty()
            || seed.target.session_id.is_empty()
            || seed.target.runtime.service_id.is_empty()
            || seed.target.runtime.pid == 0
            || seed.target.runtime.started_at_ms <= 0
        {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "the selected native window changed",
            ));
        }
        // 与 `VerifiedWindowRoute::queue_identity` 共用同一构造器与字段映射：
        // seed 的 key 由同一证据构造，pid/创建代际的往返转换均精确。
        Ok(windows_queue_identity(
            &seed.target,
            seed.key.window_pid as u32,
            seed.window_started_at_ms,
            &seed.key.window_boot,
            seed.key.window_creation as u64,
            seed.peer.creation,
            seed.peer.address,
            &seed.location,
            &seed.key.window_identity,
            &seed.project_id,
        ))
    }

    /// 上传签发两条路径（既有路由 / 无路由 D1 首发）共用的**实时桥确认**。
    ///
    /// 判据与 `/view` 的公共归属同一谱系：向*已核验绑定*的原服务 peer 询问会话
    /// 归属（`confirm_session_for`，只读握手、不是业务写），确认后绑定仍当前
    /// （`windows_subscription_current`）、原窗仍唯一（`verify_binding_write_scope`）、
    /// 回执与原会话/目录全等（`confirmation_matches`）。桥未确认/失效按 seed 的
    /// 既有受控码 `unproven_error` 拒绝；确认后绑定/唯一窗/订阅任一失效按
    /// `source_changed` 拒绝。两条路径共用本函数，杜绝「路由行在、桥失效仍可签
    /// 发」的口径分叉。不建路由、不写库、不落盘。
    async fn windows_confirm_upload_binding(
        &self,
        binding: &WindowsReadSubscription,
        target: &NativeTarget,
    ) -> Result<(), NativeError> {
        let bridge = self
            .bridge_runtime()
            .ok_or_else(super::super::attribution_evidence::unproven_error)?;
        let pin = platform_target::bridge_confirm_session_for_pin(
            &bridge,
            binding.evidence.peer,
            &target.session_id,
            &target.directory,
        )
        .await;
        self.verify_binding_write_scope(binding)?;
        let pin = pin.map_err(|error| {
            // 只记稳定 code：不记路径、PID、令牌或会话内容。
            log::warn!(
                "OpenCode Windows 桥归属预检失败（拒绝写）: code={}",
                error.code()
            );
            super::super::attribution_evidence::unproven_error()
        })?;
        if !self.windows_subscription_current(binding)
            || !bridge.confirmation_matches(&pin, &target.session_id, &target.directory)
        {
            return Err(source_changed());
        }
        Ok(())
    }

    pub(in crate::services::opencode_native) fn windows_send_binding(
        &self,
        snapshot: &DispatchSnapshot,
        route_version: i64,
    ) -> Result<String, NativeError> {
        let key = self.windows_binding_key()?;
        self.windows_send_binding_with_key(snapshot, route_version, &key)
    }

    /// 使用事务外预取的安装级绑定密钥生成冻结绑定 JSON（绝不在 `DeviceStore::with` 持锁期间重入读库）。
    pub(in crate::services::opencode_native) fn windows_send_binding_with_key(
        &self,
        snapshot: &DispatchSnapshot,
        route_version: i64,
        key: &[u8; 32],
    ) -> Result<String, NativeError> {
        let binding = self.windows_action_binding(snapshot)?;
        // 冻结原窗口身份；SID 路由与 pin 的并发保护仍由调用方终验。
        self.verify_binding_write_scope(&binding)?;
        let credential = super::super::binding_key::credential_fingerprint(
            key,
            binding.source.descriptor.endpoint.as_str(),
            binding.source.descriptor.password.as_str(),
        );
        serde_json::to_string(&WindowsSendBinding {
            version: 2,
            target: snapshot.target.clone(),
            window: binding.evidence.window,
            window_creation: binding.evidence.creation,
            service_creation: binding.evidence.peer.creation,
            service_address: binding.evidence.peer.address,
            explicit: binding.source.descriptor.explicit,
            location: binding.evidence.location,
            project_id: binding.evidence.project_id,
            route_version,
            credential: Some(credential),
        })
        .map_err(|_| source_changed())
    }

    pub(in crate::services::opencode_native) fn windows_action_source(
        &self,
        snapshot: &DispatchSnapshot,
    ) -> Result<Arc<Source>, NativeError> {
        self.windows_action_binding(snapshot)
            .map(|binding| binding.source)
    }

    pub(super) async fn windows_reread_dispatch_pending(
        &self,
        snapshot: &DispatchSnapshot,
    ) -> Result<(), NativeError> {
        let binding = self.windows_action_binding(snapshot)?;
        let _permit = self
            .inner
            .windows_read_permit(&binding.key)
            .lock_owned()
            .await;
        if !self.windows_subscription_current(&binding) {
            return Err(source_changed());
        }
        let path = format!("/api/session/{}", segment(&snapshot.target.session_id)?);
        let native = snapshot.source_client.read_json(&path, &[]).await?;
        let session = native
            .get("data")
            .filter(|v| v.is_object())
            .unwrap_or(&native);
        #[cfg(target_os = "macos")]
        let creation_current = {
            self.binding_scope_conflicts(&binding, session, false);
            snapshot.creation.check(session)
        };
        let location = binding.evidence.location.as_str();
        let project_id = binding
            .evidence
            .project_id
            .as_deref()
            .ok_or_else(source_changed)?;
        if session.get("id").and_then(Value::as_str) != Some(snapshot.target.session_id.as_str())
            || windows_native_directory(&native) != Some(location)
            || session.get("projectID").and_then(Value::as_str) != Some(project_id)
            || !self.binding_directory_current(&binding, &snapshot.target)
        {
            return Err(session_binding_mismatch_for_children());
        }
        #[cfg(target_os = "macos")]
        if !creation_current {
            return Err(source_changed());
        }
        let result = reread_pending_lists(snapshot, &binding.source, Some(location)).await;
        if !self.windows_subscription_current(&binding) {
            return Err(source_changed());
        }
        result
    }

    pub(in crate::services::opencode_native) async fn windows_action_readback(
        &self,
        snapshot: &DispatchSnapshot,
    ) -> Result<DispatchSnapshot, NativeError> {
        let binding = self.windows_action_binding(snapshot)?;
        self.windows_dispatch_snapshot(
            binding,
            &snapshot.target,
            #[cfg(target_os = "macos")]
            None,
        )
        .await
    }

    /// 仅夹具的逐操作构建证据，不替代选窗、桥、数据库或 TCP 终验。
    ///
    /// `operations` 只放行列出的操作；空集合等同未登记（继续走正式 Hub 判定）。
    /// 仍要求窗口/服务/形态三元组逐字匹配本次已核验绑定。
    #[cfg(feature = "opencode-coordinator-tests")]
    pub fn set_windows_operation_evidence_for_tests(
        &self,
        window_pid: u32,
        service_pid: u32,
        explicit: bool,
        operations: &[NativeOperationId],
    ) {
        *self
            .inner
            .windows_send_test_evidence
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((
            window_pid,
            service_pid,
            explicit,
            operations.iter().copied().collect(),
        ));
    }

    /// 仅夹具的 Send 构建证据（`set_windows_operation_evidence_for_tests` 的
    /// 仅 Send 兼容包装），不替代选窗、桥、数据库或 TCP 终验。
    #[cfg(feature = "opencode-coordinator-tests")]
    pub fn set_windows_send_evidence_for_tests(
        &self,
        window_pid: u32,
        service_pid: u32,
        explicit: bool,
    ) {
        self.set_windows_operation_evidence_for_tests(
            window_pid,
            service_pid,
            explicit,
            &[NativeOperationId::Send],
        );
    }

    /// 仅夹具的本地队列形态准入证据（`opencode-coordinator-tests` 专用）。
    ///
    /// 与 `set_windows_operation_evidence_for_tests` **分开登记**：Queue `Send`
    /// 的证据不会放行 Steer / Prioritize / Rebind。该缝只在测试 feature 下编入，
    /// 生产默认构建不存在，因而不可能绕过
    /// `windows_admission::local_queue_registry`。仍要求窗口/服务/形态三元组逐字
    /// 匹配本次已核验绑定；未匹配时继续走正式 Hub 判定。
    #[cfg(feature = "opencode-coordinator-tests")]
    pub fn set_windows_local_queue_evidence_for_tests(
        &self,
        window_pid: u32,
        service_pid: u32,
        explicit: bool,
        forms: &[WindowsLocalQueueForm],
    ) {
        *windows_local_queue_test_evidence()
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((
            window_pid,
            service_pid,
            explicit,
            forms.iter().copied().collect(),
        ));
    }

    /// 仅夹具的本地队列形态准入证据（**字符串入口**，供集成测试使用）。
    ///
    /// 集成测试是独立 crate，无法命名 crate 私有的 [`WindowsLocalQueueForm`]
    /// （`windows_admission` 不对外导出）；本入口只接受稳定形态词
    /// `steer` / `prioritize` / `rebind`，映射为枚举后复用
    /// [`Self::set_windows_local_queue_evidence_for_tests`]，与枚举入口语义完全一致。
    ///
    /// 任一词不在白名单 → **整批不登记并直接返回**（fail-closed）：拼写错误不能
    /// 把任何一个形态放行，也不会产生「部分登记」的歧义结果。该缝只在测试
    /// feature 下编入，生产默认构建不存在，因而不能绕过
    /// `windows_admission::local_queue_registry`。
    #[cfg(feature = "opencode-coordinator-tests")]
    pub fn set_windows_local_queue_evidence_for_tests_forms(
        &self,
        window_pid: u32,
        service_pid: u32,
        explicit: bool,
        forms: &[&str],
    ) {
        let mut mapped = Vec::with_capacity(forms.len());
        for form in forms {
            match *form {
                "steer" => mapped.push(WindowsLocalQueueForm::Steer),
                "prioritize" => mapped.push(WindowsLocalQueueForm::Prioritize),
                "rebind" => mapped.push(WindowsLocalQueueForm::Rebind),
                // 非法形态词：整批不登记，保持 fail-closed。
                _ => return,
            }
        }
        self.set_windows_local_queue_evidence_for_tests(window_pid, service_pid, explicit, &mapped);
    }

    /// 仅测试：清空隔离 Hub 的逐操作测试证据与进程共享的本地队列测试证据。
    /// 调用方必须持有 `fixture_serial_guard()`，避免同进程并发用例互相干扰。
    #[cfg(feature = "opencode-coordinator-tests")]
    pub fn clear_windows_test_evidence_for_tests(&self) {
        *self
            .inner
            .windows_send_test_evidence
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *windows_local_queue_test_evidence()
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// 仅测试：断言隔离 Hub 的逐操作测试证据与进程共享的本地队列测试证据均为空。
    /// 用于 `AdmissionFixture::Production` 用例，确保未继承任何夹具注入证据。
    #[cfg(feature = "opencode-coordinator-tests")]
    pub fn assert_windows_test_evidence_empty_for_tests(&self) {
        assert!(
            self.inner
                .windows_send_test_evidence
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none(),
            "Production fixture must not have windows_send_test_evidence injected"
        );
        assert!(
            windows_local_queue_test_evidence()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none(),
            "Production fixture must not have windows_local_queue_test_evidence injected"
        );
    }

    /// 仅测试：暴露准入判据，便于夹具断言 worker 是否具备启动条件。
    #[cfg(feature = "opencode-coordinator-tests")]
    pub fn windows_native_entry_available_for_tests(&self) -> bool {
        self.windows_native_entry_available()
    }

    /// 真实写就绪：本代 HTTP 监听已 bound 且 outbox worker 已为本代启动。
    /// 只回答运行态事实，不替代逐操作能力/契约/桥归属判定。
    pub(crate) fn windows_bound_ready(&self) -> Option<u64> {
        let token = self.http_bound_token();
        if token == 0 {
            return None;
        }
        let ready = self
            .outbox_runtime()
            .ready_token
            .load(std::sync::atomic::Ordering::SeqCst);
        (ready == token).then_some(token)
    }

    /// 仅测试/夹具：只读探针，等价于 `windows_bound_ready().is_some()`。
    /// 集成测试用它轮询生产 outbox worker 是否已为本代监听启动。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn windows_bound_ready_for_tests(&self) -> bool {
        self.windows_bound_ready().is_some()
    }

    pub(crate) fn windows_native_entry_available(&self) -> bool {
        #[cfg(feature = "opencode-coordinator-tests")]
        if self
            .inner
            .windows_send_test_evidence
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|(_, _, _, operations)| !operations.is_empty())
        {
            return true;
        }
        // 生产：outbox worker 与 listener 启动不再受历史构建证据表非空门控。
        // 启动成功本身**不授予**任何业务写权限：实际逐操作准入仍由统一 Hub 判定
        // (`windows_hub_decision`) 结合实时归属、桥确认、契约与同连接终验计算。
        true
    }

    /// 既有动作行缺 Windows 冻结依据；**新动作**（行不存在）不算缺失，首次派发时
    /// 会按当前核验的窗口写入绑定。
    #[cfg(any(windows, target_os = "macos"))]
    pub fn windows_existing_action_binding_missing(&self, action_id: &str) -> bool {
        self.store()
            .with(|conn| {
                conn.query_row(
                    "SELECT COALESCE((SELECT windows_send_binding IS NULL                        FROM opencode_native_actions WHERE action_id = ?1), 0)",
                    [action_id],
                    |row| row.get::<_, bool>(0),
                )
                .unwrap_or(false)
            })
    }

    /// 该 actionId 是否已存在但属于另一设备（用于与「不存在 ID」同形拒绝，
    /// 不给非属主存在性预言机）。
    #[cfg(any(windows, target_os = "macos"))]
    pub fn windows_action_owned_by_other(&self, device_id: &str, action_id: &str) -> bool {
        self.store().with(|conn| {
            conn.query_row(
                "SELECT device_id <> ?2 FROM opencode_native_actions WHERE action_id = ?1",
                [action_id, device_id],
                |row| row.get::<_, bool>(0),
            )
            .unwrap_or(false)
        })
    }

    /// 目标行是否缺少可恢复的 Windows 冻结依据；缺省/读取失败一律视为缺失。
    #[cfg(any(windows, target_os = "macos"))]
    pub fn windows_frozen_binding_missing(&self, action_id: &str) -> bool {
        self.store()
            .with(|conn| {
                conn.query_row(
                    "SELECT windows_send_binding IS NULL FROM opencode_native_actions                      WHERE action_id = ?1",
                    [action_id],
                    |row| row.get::<_, bool>(0),
                )
                .unwrap_or(true)
            })
    }

    /// 纯文本 Queue Send 的**机制级**入口候选（send-info / outbox worker 启动共用）。
    ///
    /// 它只回答「本构建是否存在可进入的纯文本发送入口」，**不是**逐窗/逐操作的
    /// injectable 结论：真正的准入由统一 Hub 判定按明确窗、已证服务、实际操作与
    /// 本代 ready 计算。send-info 的逐会话回答必须消费 `/view` 的
    /// `windowsAdmissionEvidence`（见 Task 1 的最小改法清单）。
    #[cfg(any(windows, target_os = "macos"))]
    pub fn windows_text_send_supported(&self) -> bool {
        self.windows_native_entry_available()
            && super::super::actions::windows_text_send_entry_supported()
    }

    /// 无快照时的读能力声明（单一来源；/view 与带 `windowIdentity` 的 send-info 共用）。
    ///
    /// `read_action_list` / `confirm_unknown` / `reselect` 已按 **Windows 逐窗已核验
    /// 路径**开放（三者都只在明确选中窗口 + 已证服务后产生）：动作清单、死代际未知
    /// 确认与换代后逐窗重选由 P3-2 落地。`read_outbox` 随 P3-3 开放：逐窗忙时队列
    /// 面板只读 `outbox_view`（本地账本 + 逐窗 CAS 凭据），不代表任何上游定向读；
    /// `reconnect_command` 保持 false，托管 A 不需要桌面重连命令。`verify_action`
    /// 与 `read_agents`（由契约能力细化）沿用原语义。
    #[cfg(any(windows, target_os = "macos"))]
    pub fn windows_read_capabilities_default() -> super::super::types::NativeReadCapabilities {
        super::super::types::NativeReadCapabilities {
            read_agents: false,
            read_action_list: true,
            read_outbox: true,
            verify_action: true,
            confirm_unknown: true,
            reselect: true,
            reconnect_command: false,
        }
    }

    /// 安装级 HMAC 密钥（Windows 行为 100% 不变；macOS 按 C7 裁决：
    /// release 直调 `SecItemAdd`；debug/test 仅当注册表已发布 `key_id` 时走真实 fail-closed
    /// `binding_key_macos::load_or_create`，全新开发库返回固定测试密钥而不向 `~/.tuvis/tuvis.db`
    /// 写入临时 `macos-debug-isolated` 行）。
    #[cfg(any(windows, target_os = "macos"))]
    pub(in crate::services::opencode_native) fn windows_binding_key(
        &self,
    ) -> Result<Arc<zeroize::Zeroizing<[u8; 32]>>, NativeError> {
        #[cfg(all(
            windows,
            any(test, feature = "opencode-coordinator-tests", debug_assertions)
        ))]
        {
            Ok(Arc::new(zeroize::Zeroizing::new([0x42u8; 32])))
        }
        #[cfg(all(
            windows,
            not(test),
            not(feature = "opencode-coordinator-tests"),
            not(debug_assertions)
        ))]
        {
            let mut cache = self
                .inner
                .windows_binding_key
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(key) = cache.as_ref() {
                return Ok(Arc::clone(key));
            }
            let key = super::super::binding_key_windows::load_or_create(self.store())
                .map_err(|_| super::super::attribution_evidence::unproven_error())?;
            *cache = Some(Arc::clone(&key));
            Ok(key)
        }
        #[cfg(all(
            target_os = "macos",
            any(test, feature = "opencode-coordinator-tests", debug_assertions)
        ))]
        {
            match super::super::binding_key_macos::has_published_macos_binding_key(self.store()) {
                Ok(true) => super::super::binding_key_macos::load_or_create(self.store()),
                Ok(false) => Ok(Arc::new(zeroize::Zeroizing::new([0x42u8; 32]))),
                Err(reason) => Err(NativeError::new(codes::OC_BINDING_KEY_UNAVAILABLE, reason)),
            }
        }
        #[cfg(all(
            target_os = "macos",
            not(test),
            not(feature = "opencode-coordinator-tests"),
            not(debug_assertions)
        ))]
        {
            let mut cache = self
                .inner
                .windows_binding_key
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(key) = cache.as_ref() {
                return Ok(Arc::clone(key));
            }
            let key = super::super::binding_key_macos::load_or_create(self.store())?;
            *cache = Some(Arc::clone(&key));
            Ok(key)
        }
    }

    /// v2 冻结证据：安装级密钥下的口令值指纹，与首发包终验、冷恢复共用同一算法。
    #[cfg(any(windows, target_os = "macos"))]
    fn windows_credential_v2(&self, descriptor: &ServiceDescriptor) -> Result<String, NativeError> {
        let key = self.windows_binding_key()?;
        Ok(super::super::binding_key::credential_fingerprint(
            &key,
            descriptor.endpoint.as_str(),
            descriptor.password.as_str(),
        ))
    }

    /// 统一 Windows Hub 判定（**唯一**写准入判据）。输入为已证事实：明确选中的
    /// 窗口、已证服务（描述符 + 接收方创建代际）、实际操作与本代消费者 ready。
    ///
    /// 保留 argv 区分 A（托管）/显式登记 B1/独立 B1：启动形态只由窗口参数得出，
    /// 不按 `descriptor.explicit` 这一个凭据来源反推；服务拓扑仍按实际接收服务
    /// 是否来自显式连接。同 SID 的其它窗口不能代签（`selected_window_unique`）。
    /// `generation_ready` 只是消费者状态，**不能**授权：它不参与 `admitted` 的成立。
    #[allow(clippy::too_many_arguments)]
    fn windows_hub_decision(
        &self,
        session_id: &str,
        window: &super::super::binding_gate::LockedWindow,
        window_creation: u64,
        descriptor: &ServiceDescriptor,
        peer: VerifiedPeer,
        openapi: &Value,
        operation: NativeOperationId,
        generation_ready: bool,
    ) -> WindowsHubDecision {
        self.windows_hub_scope(
            session_id,
            window,
            window_creation,
            descriptor,
            peer,
            openapi,
            generation_ready,
        )
        .decision(operation)
    }

    /// 统一 Windows Hub 的**本地队列形态**判定（与 [`Self::windows_hub_decision`]
    /// 共用同一事实构造与 `generation_ready` 语义；逐形态走独立登记表）。
    #[allow(clippy::too_many_arguments)]
    fn windows_hub_decision_local(
        &self,
        session_id: &str,
        window: &super::super::binding_gate::LockedWindow,
        window_creation: u64,
        descriptor: &ServiceDescriptor,
        peer: VerifiedPeer,
        openapi: &Value,
        form: WindowsLocalQueueForm,
        generation_ready: bool,
    ) -> WindowsHubDecision {
        self.windows_hub_scope(
            session_id,
            window,
            window_creation,
            descriptor,
            peer,
            openapi,
            generation_ready,
        )
        .decision_local(form)
    }

    fn windows_write_admitted(
        &self,
        binding: &WindowsReadSubscription,
        openapi: &Value,
        operation: NativeOperationId,
    ) -> Result<(), NativeError> {
        self.verify_binding_write_scope(binding)?;
        if !binding.evidence.membership.admits(operation) {
            return Err(super::super::attribution_evidence::unproven_error());
        }
        if !crate::services::opencode_native::contract::operation::evaluate_operation_contract(
            openapi,
        )
        .operations
        .get(&operation)
        .is_some_and(|capability| capability.allowed)
        {
            return Err(super::super::attribution_evidence::unproven_error());
        }
        #[cfg(feature = "opencode-coordinator-tests")]
        if self
            .inner
            .windows_send_test_evidence
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|(window_pid, service_pid, explicit, operations)| {
                *window_pid == binding.key.pid
                    && *service_pid == binding.evidence.peer.pid
                    && *explicit == binding.source.descriptor.explicit
                    && operations.contains(&operation)
            })
        {
            return Ok(());
        }
        // 逐操作判定与只读取证共用同一事实构造；ready 只作为消费者状态带入结论。
        let admitted = self
            .windows_hub_decision(
                &binding.key.session_id,
                &binding.evidence.window,
                binding.evidence.creation,
                &binding.source.descriptor,
                binding.evidence.peer,
                openapi,
                operation,
                self.windows_bound_ready().is_some(),
            )
            .admitted;
        admitted
            .then_some(())
            .ok_or_else(super::super::attribution_evidence::unproven_error)
    }

    /// 本地队列形态（Steer / PrioritizeOutbox / RebindOutbox）的写准入薄包装。
    ///
    /// 从 [`DispatchSnapshot`] 经**同一份** [`Self::windows_action_binding`] 解析绑定
    /// （不复制快照字段、不重建证据），再以独立子登记表判定
    /// [`Self::windows_write_admitted_local`]。任何绑定/契约读取失败一律
    /// 保留原始拒绝原因：Queue `Send` 的登记与这里的三个形态互不替代。
    pub(in crate::services::opencode_native) async fn windows_local_queue_write_admitted(
        &self,
        snapshot: &DispatchSnapshot,
        form: WindowsLocalQueueForm,
    ) -> Result<(), NativeError> {
        let binding = self.windows_action_binding(snapshot)?;
        let openapi = binding.source.client.read_json(OPENAPI_PATH, &[]).await;
        self.verify_binding_write_scope(&binding)?;
        let openapi = openapi?;
        self.windows_write_admitted_local(&binding, &openapi, form)
    }

    /// 本地队列形态的写准入（Steer / PrioritizeOutbox / RebindOutbox）。
    ///
    /// 与 [`Self::windows_write_admitted`] 平行但**互不借用**：Queue `Send` 的登记
    /// 不会放行任一本地形态；本地形态只查独立子登记表。其余门禁（isolated 观察、
    /// 唯一选窗、双方创建代际、桥/claim/同连接终验）完全一致。
    pub(in crate::services::opencode_native) fn windows_write_admitted_local(
        &self,
        binding: &WindowsReadSubscription,
        openapi: &Value,
        form: WindowsLocalQueueForm,
    ) -> Result<(), NativeError> {
        self.verify_binding_write_scope(binding)?;
        if binding.evidence.membership.shared() {
            return Err(super::super::attribution_evidence::unproven_error());
        }
        #[cfg(feature = "opencode-coordinator-tests")]
        if windows_local_queue_test_evidence()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|(window_pid, service_pid, explicit, forms)| {
                *window_pid == binding.key.pid
                    && *service_pid == binding.evidence.peer.pid
                    && *explicit == binding.source.descriptor.explicit
                    && forms.contains(&form)
            })
        {
            return Ok(());
        }
        let contract =
            crate::services::opencode_native::contract::operation::evaluate_operation_contract(
                openapi,
            );
        let contract_ok = match form {
            WindowsLocalQueueForm::Steer | WindowsLocalQueueForm::Prioritize => {
                contract
                    .operations
                    .get(&NativeOperationId::Send)
                    .is_some_and(|capability| capability.allowed)
                    && contract.steer
            }
            WindowsLocalQueueForm::Rebind => contract
                .operations
                .get(&NativeOperationId::Send)
                .is_some_and(|capability| capability.allowed),
        };
        let admitted = contract_ok
            && self
                .windows_hub_decision_local(
                    &binding.key.session_id,
                    &binding.evidence.window,
                    binding.evidence.creation,
                    &binding.source.descriptor,
                    binding.evidence.peer,
                    openapi,
                    form,
                    self.windows_bound_ready().is_some(),
                )
                .admitted;
        admitted
            .then_some(())
            .ok_or_else(super::super::attribution_evidence::unproven_error)
    }

    /// 一次已证目标上的 Windows Hub 事实快照。构造期完成进程创建代际、argv 形态、
    /// 服务拓扑、双构建 SHA 与契约摘要取证；逐操作判定只做纯匹配，不再重复 I/O。
    /// **摘要/判定都不是写授权**，正式写仍须桥确认、claim 与同连接终验。
    #[allow(clippy::too_many_arguments)]
    fn windows_hub_scope(
        &self,
        session_id: &str,
        window: &super::super::binding_gate::LockedWindow,
        window_creation: u64,
        descriptor: &ServiceDescriptor,
        peer: VerifiedPeer,
        openapi: &Value,
        generation_ready: bool,
    ) -> WindowsHubScope {
        let creations_current = || {
            platform_target::process_creation(window.pid) == Some(window_creation)
                && platform_target::process_creation(peer.pid) == Some(peer.creation)
        };
        // 启动形态只从窗口 argv 得出；argv 不可证 = 形态未知（判定拒绝）。
        let launch_form = match platform_target::explicit_endpoint(window.pid) {
            Ok(None) => platform_target::launch_form(peer.address, None),
            Ok(Some(endpoint)) => windows_socket_addr(&endpoint, peer.address.ip())
                .and_then(|address| platform_target::launch_form(peer.address, Some(address))),
            Err(_) => None,
        };
        let selected_window_unique = {
            let opened = self.windows_opened_sessions(Some(session_id));
            selected_window_identity(&opened, Some((window, window_creation))).is_ok()
        };
        let tui_sha256 = self
            .inner
            .tui_binary_sha_cached(window.pid, window.started_at_ms);
        let service_sha256 = self
            .inner
            .service_binary_sha_cached(peer.pid, descriptor.runtime.started_at_ms);
        let contract_sha256 = super::super::client::contract_sha256(openapi);
        // 取证读取之后再核对一次双方创建代际；中间换代则本次事实不成立。
        let service_creation_matches = creations_current();
        WindowsHubScope {
            window: window.clone(),
            window_creation,
            service_pid: peer.pid,
            service_creation: peer.creation,
            launch_form,
            service_topology: if descriptor.explicit {
                "independent"
            } else {
                "registered"
            },
            tui_sha256,
            service_sha256,
            contract_sha256: Some(contract_sha256),
            selected_window_unique,
            service_creation_matches,
            generation_ready,
        }
    }

    /// 一次已证目标上的只读权威核验：完成动作绑定、唯一选窗、契约能力、逐操作
    /// 准入与桥会话确认，并从同一份证据构造完整逐窗路由键。**零 DB 写**；产出的
    /// seed 只能经本模块的 `verify/claim_or_verify` 落成写权。
    /// 查询持久反例撤销表（先查身份级高优先级，再查操作级）。
    /// 缺少必要摘要或数据库读失败一律 fail-closed 返回 `Err`，调用方不得放行写操作或广告 `allowed=true`。
    pub(in crate::services::opencode_native) fn check_windows_revocation(
        &self,
        scope: &WindowsHubScope,
        operation: NativeOperationId,
    ) -> Result<Option<crate::database::dao::opencode_actions::RevocationHit>, NativeError> {
        let (Some(launch_form), Some(tui_sha), Some(service_sha), Some(contract_sha)) = (
            scope.launch_form.filter(|s| !s.is_empty()),
            scope.tui_sha256.as_deref().filter(|s| !s.is_empty()),
            scope.service_sha256.as_deref().filter(|s| !s.is_empty()),
            scope.contract_sha256.as_deref().filter(|s| !s.is_empty()),
        ) else {
            return Err(NativeError::new(
                codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                "missing identity or contract digest for revocation check",
            ));
        };
        self.action_store().lookup_revocation(
            platform_target::platform_word(),
            launch_form,
            tui_sha,
            service_sha,
            contract_sha,
            operation.as_str(),
        )
    }

    /// 非阻塞、同批一致地查询持久反例撤销表。
    /// * `Busy`：设备库锁忙（**不是未撤销**）；
    /// * `MissingDigest` / `Error`：缺必要摘要或读库错误（fail-closed，拒绝新写）。
    fn try_check_windows_revocations_batch(&self, scope: &WindowsHubScope) -> RevocationBatchState {
        let (Some(launch_form), Some(tui_sha), Some(service_sha), Some(contract_sha)) = (
            scope.launch_form.filter(|s| !s.is_empty()),
            scope.tui_sha256.as_deref().filter(|s| !s.is_empty()),
            scope.service_sha256.as_deref().filter(|s| !s.is_empty()),
            scope.contract_sha256.as_deref().filter(|s| !s.is_empty()),
        ) else {
            return RevocationBatchState::MissingDigest;
        };
        match self.action_store().try_lookup_revocations_batch(
            platform_target::platform_word(),
            launch_form,
            tui_sha,
            service_sha,
            contract_sha,
        ) {
            Ok(Some(snapshot)) => RevocationBatchState::Loaded(snapshot),
            Ok(None) => RevocationBatchState::Busy,
            Err(_) => RevocationBatchState::Error,
        }
    }

    /// 从服务端已核实的绑定、契约与构建摘要写入一条持久撤销记录。
    ///
    /// * `Operation` 级撤销必须绑定派发/认领时刻核验的 `dispatched_contract_sha256`；
    ///   若应答后的实时 OpenAPI 摘要与派发摘要不一致，拒绝把反例记到新契约上。
    /// * `Identity` 级撤销不绑定契约摘要（归一化为 `""`）。
    pub(in crate::services::opencode_native) async fn record_verified_windows_revocation(
        &self,
        source: &Source,
        snapshot: &DispatchSnapshot,
        dispatched_contract_sha256: Option<&str>,
        revocation_scope: crate::database::dao::opencode_actions::RevocationScope,
        operation: &str,
        reason_code: &str,
    ) -> Result<bool, NativeError> {
        let binding = self.windows_action_binding(snapshot)?;
        let contract_sha = match revocation_scope {
            crate::database::dao::opencode_actions::RevocationScope::Identity => "",
            crate::database::dao::opencode_actions::RevocationScope::Operation => {
                let Some(dispatched) = dispatched_contract_sha256.filter(|s| !s.is_empty()) else {
                    return Ok(false);
                };
                let openapi = source.client.read_json(OPENAPI_PATH, &[]).await?;
                let live_contract_sha = super::super::client::contract_sha256(&openapi);
                // 应答后若服务契约已漂移，不得对新契约写入操作级永久撤销。
                if live_contract_sha != dispatched {
                    return Ok(false);
                }
                dispatched
            }
        };
        let scope = self.windows_hub_scope(
            &binding.key.session_id,
            &binding.evidence.window,
            binding.evidence.creation,
            &binding.source.descriptor,
            binding.evidence.peer,
            &serde_json::Value::Null,
            self.windows_bound_ready().is_some(),
        );
        let (Some(launch_form), Some(tui_sha), Some(service_sha)) = (
            scope.launch_form.filter(|s| !s.is_empty()),
            scope.tui_sha256.as_deref().filter(|s| !s.is_empty()),
            scope.service_sha256.as_deref().filter(|s| !s.is_empty()),
        ) else {
            return Ok(false);
        };
        self.action_store().record_revocation(
            revocation_scope,
            platform_target::platform_word(),
            launch_form,
            tui_sha,
            service_sha,
            contract_sha,
            operation,
            reason_code,
        )
    }

    /// 最终派发（claim）前的实时撤销复核：绑定与契约任一读取失败或命中撤销记录均 fail-closed 拒绝。
    pub(in crate::services::opencode_native) async fn check_windows_snapshot_revocation(
        &self,
        snapshot: &DispatchSnapshot,
        operation: NativeOperationId,
    ) -> Result<(), NativeError> {
        let binding = self.windows_action_binding(snapshot)?;
        let openapi = binding.source.client.read_json(OPENAPI_PATH, &[]).await?;
        if super::super::client::contract_sha256(&openapi) != snapshot.contract_sha256 {
            return Err(NativeError::new(
                codes::OC_VERSION_MISMATCH,
                "the reserved native contract changed",
            ));
        }
        let scope = self.windows_hub_scope(
            &binding.key.session_id,
            &binding.evidence.window,
            binding.evidence.creation,
            &binding.source.descriptor,
            binding.evidence.peer,
            &openapi,
            self.windows_bound_ready().is_some(),
        );
        if let Some(hit) = self.check_windows_revocation(&scope, operation)? {
            return Err(NativeError::new(
                &hit.reason_code,
                "native operation or identity revoked",
            ));
        }
        Ok(())
    }

    pub(in crate::services::opencode_native) async fn windows_action_authority_seed(
        &self,
        snapshot: &DispatchSnapshot,
        operation: NativeOperationId,
    ) -> Result<WindowsVerifiedRouteSeed, NativeError> {
        let binding = self.windows_action_binding(snapshot)?;
        let evidence = &binding.evidence;
        let target = &snapshot.target;
        let project_id = evidence
            .project_id
            .as_deref()
            .filter(|value| !value.is_empty())
            .ok_or_else(source_changed)?;
        let openapi = binding.source.client.read_json(OPENAPI_PATH, &[]).await?;
        if super::super::client::contract_sha256(&openapi) != snapshot.contract_sha256 {
            return Err(NativeError::new(
                codes::OC_VERSION_MISMATCH,
                "the reserved native contract changed",
            ));
        }
        // 持久撤销注册表优先于静态登记与测试证据；DB 读错误同样 fail-closed 拒绝。
        let revocation_scope = self.windows_hub_scope(
            &binding.key.session_id,
            &binding.evidence.window,
            binding.evidence.creation,
            &binding.source.descriptor,
            binding.evidence.peer,
            &openapi,
            self.windows_bound_ready().is_some(),
        );
        if let Some(hit) = self.check_windows_revocation(&revocation_scope, operation)? {
            return Err(NativeError::new(
                &hit.reason_code,
                "native operation or identity revoked",
            ));
        }
        self.windows_write_admitted(&binding, &openapi, operation)?;
        // 与上传签发共用同一条实时桥确认判据（`windows_confirm_upload_binding`）：
        // 桥未确认/失效与确认后绑定、唯一窗、订阅漂移都受控拒绝。
        self.windows_confirm_upload_binding(&binding, target)
            .await?;
        // 完整窗键只从同一次已核验绑定构造；任一必需字段缺失即拒绝，不用空值或
        // SID 代替窗身份。
        let identity = crate::monitor::opencode_observation::windows_window_key(
            &evidence.window,
            evidence.creation,
        );
        let boot = evidence
            .window
            .boot
            .as_deref()
            .filter(|value| !value.is_empty())
            .ok_or_else(source_changed)?;
        let window_creation = i64::try_from(evidence.creation).map_err(|_| source_changed())?;
        if identity.is_empty()
            || evidence.window.pid == 0
            || evidence.creation == 0
            || evidence.peer.creation == 0
            || evidence.window.started_at_ms <= 0
            || evidence.location.is_empty()
            || target.session_id.is_empty()
            || target.runtime.service_id.is_empty()
            || target.runtime.pid == 0
            || target.runtime.started_at_ms <= 0
            || target.directory.as_os_str().is_empty()
        {
            return Err(source_changed());
        }
        let key = crate::database::dao::opencode_windows_window_routes::RouteKey {
            session_id: target.session_id.clone(),
            window_identity: identity,
            window_pid: i64::from(evidence.window.pid),
            window_creation,
            window_boot: boot.to_owned(),
        };
        // 先取走仍借用 binding 的字段，再移动 binding 进 seed（避免移动后借用）。
        let window = evidence.window.clone();
        let window_started_at_ms = evidence.window.started_at_ms;
        let location = evidence.location.clone();
        let peer = evidence.peer;
        let project_id = project_id.to_owned();
        let tui_sha256 = revocation_scope.tui_sha256;
        let service_sha256 = revocation_scope.service_sha256;
        let contract_sha256 = super::super::client::contract_sha256(&openapi);
        Ok(WindowsVerifiedRouteSeed {
            binding,
            key,
            window,
            window_started_at_ms,
            target: target.clone(),
            peer,
            location,
            project_id,
            tui_sha256,
            service_sha256,
            contract_sha256,
        })
    }

    /// 只读复核持久化的逐窗路由：缺行/字段不符/非 active/版本<=0 一律 fail closed，
    /// **绝不建行**；并复核动作绑定仍唯一且订阅仍是当前代。
    pub(in crate::services::opencode_native) fn verify_persisted_window_route_in_tx(
        &self,
        conn: &rusqlite::Connection,
        seed: &WindowsVerifiedRouteSeed,
    ) -> Result<VerifiedWindowRoute, NativeError> {
        let row =
            crate::database::dao::opencode_windows_window_routes::get_window_route(conn, &seed.key)
                .map_err(|_| source_changed())?
                .ok_or_else(window_route_not_owned)?;
        let route = verified_window_route_from_row(
            &row,
            &seed.key,
            &seed.window,
            seed.window_started_at_ms,
            &seed.target,
            seed.peer,
            &seed.location,
            &seed.project_id,
        )
        .ok_or_else(window_route_not_owned)?;
        self.verify_binding_write_scope(&seed.binding)?;
        if !self.windows_subscription_current(&seed.binding) {
            return Err(source_changed());
        }
        Ok(route)
    }

    /// 事务内首次认领或复核既有逐窗路由：仅 INSERT-if-absent（零改写）后按同一
    /// 证据全等复核；已存在但不匹配或非 active ⇒ `window_route_not_owned()`，不改行。
    pub(in crate::services::opencode_native) fn claim_or_verify_window_route_in_tx(
        &self,
        tx: &rusqlite::Transaction<'_>,
        seed: &WindowsVerifiedRouteSeed,
        now_ms: i64,
    ) -> Result<(VerifiedWindowRoute, bool), NativeError> {
        let candidate = crate::database::dao::opencode_windows_window_routes::RouteCandidate {
            window_started_at_ms: seed.window_started_at_ms,
            anchor_route_version: 1,
            service_id: seed.target.runtime.service_id.clone(),
            runtime_pid: i64::from(seed.target.runtime.pid),
            runtime_started_at_ms: seed.target.runtime.started_at_ms,
            service_creation: i64::try_from(seed.peer.creation)
                .map_err(|_| window_route_not_owned())?,
            directory: seed.target.directory.to_string_lossy().into_owned(),
            normalized_address: seed.peer.address.to_string(),
            location: seed.location.clone(),
            project_id: Some(seed.project_id.clone()),
            route_state: "active".to_owned(),
            expected_version: None,
            now: now_ms,
        };
        let created =
            crate::database::dao::opencode_windows_window_routes::create_window_route_if_absent(
                tx, &seed.key, &candidate,
            )
            .map_err(|_| source_changed())?;
        let route = self.verify_persisted_window_route_in_tx(tx, seed)?;
        Ok((route, created))
    }

    /// 已持久化路由的只读权威形态：seed + 行复核，返回路由与原契约摘要。
    pub(in crate::services::opencode_native) async fn windows_action_authority(
        &self,
        snapshot: &DispatchSnapshot,
        operation: NativeOperationId,
    ) -> Result<(VerifiedWindowRoute, String), NativeError> {
        let seed = self
            .windows_action_authority_seed(snapshot, operation)
            .await?;
        let route = self
            .store()
            .try_with(|conn| self.verify_persisted_window_route_in_tx(conn, &seed))
            .ok_or_else(read_busy)??;
        Ok((route, seed.contract_sha256().to_owned()))
    }

    /// Send 入口只能从已发布的窗口绑定取目标。只读或失效令牌不得触发裸 SID 发现。
    pub(in crate::services::opencode_native) async fn windows_send_snapshot(
        &self,
        session_id: &str,
        binding_token: &str,
    ) -> Result<DispatchSnapshot, NativeError> {
        self.windows_action_snapshot(session_id, binding_token, NativeOperationId::Send)
            .await
    }

    /// 上传签发提交与原生动作只从同一份已发布绑定取证。不能按 SID 重新选路。
    pub(crate) fn verify_window_upload_scope(
        &self,
        token: &str,
        expected: &crate::database::dao::opencode_outbox::WindowsQueueIdentity,
        revision: &str,
    ) -> Result<(), NativeError> {
        let (binding, target) = self.window_write_binding(&expected.target.session_id, token)?;
        if binding.evidence.membership.revision != revision
            || binding.evidence.queue_identity(&target).as_ref() != Some(expected)
        {
            return Err(source_changed());
        }
        Ok(())
    }

    /// 只清除本测试已经发布的源，走与真实回收一致的 CAS。
    #[cfg(all(test, target_os = "macos"))]
    pub(in crate::services::opencode_native) fn evict_scope_source_for_tests(&self, token: &str) {
        let (runtime, client, epoch) = {
            let state = self.inner.state_lock();
            let (runtime, slot) = state
                .windows_sources
                .iter()
                .find(|(_, slot)| {
                    slot.entries.values().any(|e| {
                        e.snapshot
                            .as_ref()
                            .is_some_and(|s| s.binding_token == token)
                    })
                })
                .unwrap();
            (
                runtime.clone(),
                Arc::clone(&slot.source.client),
                self.inner.epoch(),
            )
        };
        assert!(self.inner.release_windows_source(&runtime, &client, epoch));
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(in crate::services::opencode_native) fn verified_members_for_tests(
        &self,
        token: &str,
    ) -> Option<usize> {
        let state = self.inner.state_lock();
        state.windows_sources.values().find_map(|slot| {
            slot.entries.iter().find_map(|(key, entry)| {
                if entry.snapshot.as_ref()?.binding_token != token {
                    return None;
                }
                match slot.windows.get(key)?.membership.participation {
                    WindowParticipation::Single => Some(1),
                    WindowParticipation::VerifiedManaged { members } => Some(members),
                    WindowParticipation::Unresolved => None,
                }
            })
        })
    }

    fn window_write_binding(
        &self,
        session_id: &str,
        binding_token: &str,
    ) -> Result<(WindowsReadSubscription, NativeTarget), NativeError> {
        if binding_token.is_empty() {
            return Err(source_changed());
        }
        let (binding, target) = {
            let state = self.inner.state_lock();
            let epoch = self.inner.epoch();
            let mut entries = state.windows_sources.iter().flat_map(|(runtime, slot)| {
                slot.entries.iter().filter_map(move |(key, entry)| {
                    let snapshot = entry.snapshot.as_ref()?;
                    if key.session_id != session_id || snapshot.binding_token != binding_token {
                        return None;
                    }
                    let evidence = slot.windows.get(key)?.clone();
                    Some((
                        WindowsReadSubscription {
                            runtime: runtime.clone(),
                            key: key.clone(),
                            revision: slot.revision,
                            epoch,
                            source: Arc::clone(&slot.source),
                            binding: binding_token.to_owned(),
                            evidence,
                        },
                        snapshot.target.clone(),
                    ))
                })
            });
            let selected = entries.next().ok_or_else(source_changed)?;
            if entries.next().is_some() {
                return Err(source_changed());
            }
            selected
        };
        self.verify_binding_write_scope(&binding)?;
        if !self.windows_subscription_current(&binding) {
            return Err(source_changed());
        }
        Ok((binding, target))
    }

    pub(in crate::services::opencode_native) async fn windows_action_snapshot(
        &self,
        session_id: &str,
        binding_token: &str,
        operation: NativeOperationId,
    ) -> Result<DispatchSnapshot, NativeError> {
        self.action_snapshot_with_anchor(
            session_id,
            binding_token,
            operation,
            #[cfg(target_os = "macos")]
            None,
        )
        .await
    }

    async fn action_snapshot_with_anchor(
        &self,
        session_id: &str,
        binding_token: &str,
        operation: NativeOperationId,
        #[cfg(target_os = "macos")] anchor: Option<&ScopeReadAnchor>,
    ) -> Result<DispatchSnapshot, NativeError> {
        let (binding, target) = self.window_write_binding(session_id, binding_token)?;
        let openapi = binding.source.client.read_json(OPENAPI_PATH, &[]).await?;
        let contract =
            crate::services::opencode_native::contract::operation::evaluate_operation_contract(
                &openapi,
            );
        self.windows_write_admitted(&binding, &openapi, operation)?;
        let source = binding
            .source
            .with_contract(&contract, super::super::client::contract_sha256(&openapi));
        self.windows_dispatch_snapshot_from(
            binding,
            &target,
            source,
            #[cfg(target_os = "macos")]
            anchor,
        )
        .await
    }

    /// 共享续派必须有原窗热槽的逐窗证明。缺槽的旧项可取稿，不能以它阻断
    /// 另一窗合格队首。短暂锁忙返回读忙，无权据此跳过更早的同代意图。
    #[cfg(target_os = "macos")]
    pub(in crate::services::opencode_native) fn shared_queue_hot_members(
        &self,
        snapshot: &DispatchSnapshot,
    ) -> Result<std::collections::HashSet<String>, NativeError> {
        let state = self.inner.try_state_lock()?;
        let slot = state
            .windows_sources
            .get(&snapshot.target.runtime)
            .filter(|s| {
                Arc::ptr_eq(&s.source.client, &snapshot.source_client)
                    && !s.source.client.is_invalidated()
            })
            .ok_or_else(source_changed)?;
        Ok(slot
            .windows
            .iter()
            .filter_map(|(key, evidence)| {
                let current = slot.entries.get(key)?.snapshot.as_ref()?;
                if current.target != snapshot.target
                    || !evidence.membership.shared()
                    || evidence.shared_proof.is_none()
                    || snapshot.window_scope_revision.as_deref()
                        != Some(&evidence.membership.revision)
                {
                    return None;
                }
                evidence.window_identity.clone()
            })
            .collect())
    }

    /// 先用冻结目标和当前整批窗口核对原意图。确证修订失配永久停派，
    /// 读取失败与并发变更保留原有忙时退避。此检查不安装来源，也不需要网络。
    fn verify_frozen_write_scope(
        &self,
        saved: &WindowsSendBinding,
        action_id: &str,
    ) -> Result<WindowScope, NativeError> {
        let sid = &saved.target.session_id;
        let observation = self.inner.observation.membership_revision(sid);
        let opened = self.write_windows(sid)?;
        let selected = verify_window_write_scope(
            Some(&opened),
            sid,
            &saved.window,
            saved.window_creation,
            &saved.location,
            !saved.target.runtime.service_id.is_empty() && saved.service_creation != 0,
        );
        // 这里只重建入队时的成员修订。共享写权仍由原绑定的完整逐窗证据核准。
        let participation = match selected {
            Ok(()) => WindowParticipation::Single,
            #[cfg(target_os = "macos")]
            Err(error) if error.code == codes::OC_WINDOW_SCOPE_SHARED && !saved.explicit => {
                WindowParticipation::VerifiedManaged {
                    members: opened.len(),
                }
            }
            Err(error) => return Err(error),
        };
        let membership = WindowScope::freeze(
            observation,
            participation,
            &opened,
            &saved.target,
            VerifiedPeer {
                pid: saved.target.runtime.pid,
                creation: saved.service_creation,
                address: saved.service_address,
            },
            saved.project_id.as_deref(),
            &saved.location,
        );
        self.verify_queue_membership(sid, action_id, &membership)?;
        Ok(membership)
    }

    fn verify_queue_membership(
        &self,
        sid: &str,
        action_id: &str,
        membership: &WindowScope,
    ) -> Result<(), NativeError> {
        #[cfg(windows)]
        let _ = action_id;
        #[cfg(target_os = "macos")]
        if !self
            .inner
            .store
            .with(|conn| {
                crate::database::dao::opencode_actions::window_scope_matches(
                    conn,
                    action_id,
                    &membership.revision,
                )
            })
            .map_err(|_| read_busy())?
        {
            return Err(queue_membership_changed());
        }
        if !membership.current(self, sid) {
            return Err(read_busy());
        }
        Ok(())
    }

    pub(in crate::services::opencode_native) async fn windows_queued_send_snapshot(
        &self,
        frozen: &str,
        row: &crate::database::dao::opencode_actions::ActionRow,
        command: &super::super::types::NativeCommand,
    ) -> Result<DispatchSnapshot, NativeError> {
        let saved: WindowsSendBinding =
            serde_json::from_str(frozen).map_err(|_| source_changed())?;
        // v1 只有无密钥口令摘要，不能作为写续派证据；原 ID 只读核对另走读路径。
        if saved.version != 2
            || saved.project_id.as_deref().is_none_or(str::is_empty)
            || !saved
                .credential
                .as_deref()
                .is_some_and(|value| value.starts_with("v2:"))
            || !match &command.operation {
                super::super::types::NativeOperation::Send(send) => {
                    row.operation == "send"
                        && send.delivery == super::super::types::DeliveryKind::Queue
                }
                super::super::types::NativeOperation::RebindOutbox(_) => {
                    row.operation == "rebind_outbox"
                }
                _ => false,
            }
            || row.session_id != command.session_id
            || row.session_id != saved.target.session_id
            || row.service_id != saved.target.runtime.service_id
            || row.runtime_pid != i64::from(saved.target.runtime.pid)
            || row.runtime_started_at_ms != saved.target.runtime.started_at_ms
            || std::path::Path::new(&row.directory) != saved.target.directory
        {
            return Err(source_changed());
        }
        // 只读核对仍可在同会话双窗时进行。续派先检查原窗与冻结成员。
        let membership = self.verify_frozen_write_scope(&saved, &row.action_id)?;
        #[cfg(target_os = "macos")]
        let mut anchor = ScopeReadAnchor::capture_current(
            &self.inner.state_lock(),
            &WindowsWindowKey {
                session_id: row.session_id.clone(),
                pid: saved.window.pid,
                started_at_ms: saved.window.started_at_ms,
                boot: saved.window.boot.clone().ok_or_else(source_changed)?,
            },
            &saved.target.runtime,
            self.inner.epoch(),
            membership.observation,
        );
        let read = self.queued_snapshot_from_frozen_target(
            frozen,
            row,
            &saved,
            membership,
            #[cfg(target_os = "macos")]
            &mut anchor,
        );
        #[cfg(windows)]
        return read.await;
        #[cfg(target_os = "macos")]
        {
            let expected = VerifiedPeer {
                pid: saved.target.runtime.pid,
                address: saved.service_address,
                creation: saved.service_creation,
            };
            let (result, changed) = ScopeReadAnchor::track_peer(
                &row.session_id,
                &saved.window,
                saved.window_creation,
                expected,
                read,
            )
            .await;
            // 网络等非对端错误可能发生在任何终验之前。仅在没有已证冲突时补查。
            if changed
                || (result
                    .as_ref()
                    .is_err_and(|error| error.code != codes::OC_ROUTE_WINDOW_MISMATCH)
                    && self.inner.windows_window_peer_match(
                        &row.session_id,
                        &saved.window,
                        saved.window_creation,
                        expected,
                    ) == Some(false))
            {
                anchor.retire(&self.inner);
                return Err(queue_membership_changed());
            }
            result
        }
    }

    #[cfg(target_os = "macos")]
    pub(in crate::services::opencode_native) fn queued_creation_pin(
        &self,
        row: &crate::database::dao::opencode_actions::ActionRow,
        explicit: bool,
    ) -> Result<Option<Arc<super::super::lifecycle::location::Location>>, NativeError> {
        if explicit || !row.action_id.starts_with("act_create_") {
            return Ok(None);
        }
        crate::inject::restore_pending::queued_creation_location(self, row)
            .map_err(|_| read_busy())?
            .map(Some)
            .ok_or_else(source_changed)
    }

    async fn queued_snapshot_from_frozen_target(
        &self,
        frozen: &str,
        row: &crate::database::dao::opencode_actions::ActionRow,
        saved: &WindowsSendBinding,
        membership: WindowScope,
        #[cfg(target_os = "macos")] anchor: &mut ScopeReadAnchor,
    ) -> Result<DispatchSnapshot, NativeError> {
        #[cfg(target_os = "macos")]
        let creation = self.queued_creation_pin(row, saved.explicit)?;
        #[cfg(target_os = "macos")]
        {
            anchor.creation = creation.clone();
        }
        let readback = self
            .windows_read_frozen_binding(
                saved,
                #[cfg(target_os = "macos")]
                Some(anchor),
            )
            .await;
        #[cfg(target_os = "macos")]
        match &readback {
            Err(error) if error.code == codes::OC_ROUTE_WINDOW_MISMATCH => {
                return Err(queue_membership_changed())
            }
            Ok(snapshot) if snapshot.native_project_id != saved.project_id => {
                anchor.retire(&self.inner);
                return Err(queue_membership_changed());
            }
            _ => {}
        }
        #[cfg(target_os = "macos")]
        if let (Ok(first), Some(pin)) = (&readback, &creation) {
            if !first.creation.bind(pin) {
                return Err(source_changed());
            }
        }
        self.verify_queue_membership(&row.session_id, &row.action_id, &membership)?;
        let readback = readback?;
        #[cfg(target_os = "macos")]
        let read_from_live_slot = readback.window_scope_revision.is_some();
        // 冷恢复只有冻结的单窗证据，不能以重建的成员摘要替代全体原窗实时证明。
        #[cfg(target_os = "macos")]
        if membership.shared() && !read_from_live_slot {
            return Err(read_busy());
        }
        #[cfg(windows)]
        let read_from_live_slot = false;
        let snapshot = match self
            .action_snapshot_with_anchor(
                &row.session_id,
                &readback.binding_token,
                NativeOperationId::Send,
                #[cfg(target_os = "macos")]
                Some(anchor),
            )
            .await
        {
            Ok(snapshot) => snapshot,
            Err(error) => {
                // 热槽的明确拒绝不能改用冷恢复。尤其不能用旧动作重写当前页的绑定。
                let occupied = self
                    .inner
                    .state_lock()
                    .windows_sources
                    .get(&saved.target.runtime)
                    .is_some_and(|slot| {
                        slot.entries.keys().any(|key| {
                            key.session_id == row.session_id
                                && key.pid == saved.window.pid
                                && key.started_at_ms == saved.window.started_at_ms
                                && Some(&key.boot) == saved.window.boot.as_ref()
                        })
                    });
                if read_from_live_slot
                    || occupied
                    || matches!(
                        error.code.as_str(),
                        codes::OC_WINDOW_SCOPE_SHARED | codes::OC_READ_BUSY
                    )
                {
                    return Err(error);
                }
                let mut card =
                    super::super::actions::session_card(&row.session_id, &saved.location);
                card.pid = saved.window.pid;
                let verified = self
                    .windows_verify_frozen_scope(&card, saved, FrozenVerifyPurpose::Dispatch)
                    .await?;
                self.windows_send_snapshot_from_verified_target(
                    &verified,
                    saved,
                    &row.action_id,
                    &membership,
                    #[cfg(target_os = "macos")]
                    anchor,
                )
                .await?
            }
        };
        #[cfg(target_os = "macos")]
        if creation
            .as_ref()
            .is_some_and(|pin| !snapshot.creation.bind(pin))
        {
            return Err(source_changed());
        }
        self.verify_queue_membership(&row.session_id, &row.action_id, &membership)?;
        #[cfg(target_os = "macos")]
        if snapshot.window_scope_revision.as_deref() != Some(membership.revision.as_str()) {
            return Err(queue_membership_changed());
        }
        self.verify_snapshot_write_scope(&snapshot)?;
        if self.windows_send_binding(&snapshot, saved.route_version)? != frozen {
            return Err(source_changed());
        }
        // R5（P1-1）：冷恢复必须核对入队时冻结的规范化契约摘要（`frozen_contract_sha256`）。
        // 缺失证据或契约已变化（如上游程序升级）一律拒绝自动续派，零外部写。
        let frozen_contract_sha256 = self
            .inner
            .store
            .with(|conn| {
                crate::database::dao::opencode_outbox::get_frozen_evidence_conn(
                    conn,
                    &row.action_id,
                )
            })
            .ok()
            .flatten()
            .and_then(|ev| ev.contract_sha256);
        if !super::super::outbox::frozen_contract_matches(
            frozen_contract_sha256.as_deref(),
            &snapshot.contract_sha256,
        ) {
            return Err(NativeError::new(
                super::super::types::codes::OC_BINDING_STALE,
                "frozen contract digest missing or changed; automatic replay refused",
            ));
        }
        Ok(snapshot)
    }

    /// 发布前的只读核验：按冻结绑定的原窗口、原服务代际、原地址与凭据口令指纹确认
    /// 目标仍是同一实例。返回的 descriptor/peer/窗口/作用域是后续唯一证据；任一不符
    /// 即拒绝，且不发布、不认领、不派发。
    ///
    /// 凭据比对必须按**冻结版本与用途**区分（见 [`FrozenVerifyPurpose`]）：可证明的
    /// v1 只用原算法与原本窗/服务证据做只读核对；v2 才核验安装级 HMAC 指纹；版本
    /// 不明或凭据缺失一律保持未知，不补算旧记录成 v2。这里的指纹只证明「口令值与
    /// 冻结值相同」，**不等于**上游同值重新签发，也不是 Windows Credential Manager
    /// 已实跑的证明（测试/调试构建使用注入密钥，正式构建才走真实凭据库）。
    async fn windows_verify_frozen_scope(
        &self,
        session: &Session,
        saved: &WindowsSendBinding,
        purpose: FrozenVerifyPurpose,
    ) -> Result<VerifiedFrozenTarget, NativeError> {
        use super::super::platform_target::process_creation;
        if self.inner.isolated_observation_unavailable()
            || process_creation(saved.window.pid) != Some(saved.window_creation)
        {
            return Err(source_changed());
        }
        let windows = if purpose == FrozenVerifyPurpose::Dispatch {
            self.write_windows(&saved.target.session_id)?
        } else {
            self.windows_opened_sessions_checked(&saved.target.session_id)
                .ok_or_else(read_busy)?
        };
        if purpose == FrozenVerifyPurpose::Dispatch {
            verify_window_write_scope(
                Some(&windows),
                &saved.target.session_id,
                &saved.window,
                saved.window_creation,
                &saved.location,
                session.id == saved.target.session_id,
            )?;
        }
        let window =
            selected_window_identity(&windows, Some((&saved.window, saved.window_creation)))?;
        let (descriptor, peer, _) = self
            .inner
            .discover_windows_window(&saved.target.session_id, &saved.window)
            .await?;
        let credential_matches = match (purpose, saved.version) {
            // v2：核验安装级凭据证据。只读与派发同口径；写权仍归 claim/终验链，
            // 不因这段比对本身取得派发资格。
            (_, 2) => {
                saved.credential.as_deref()
                    == Some(self.windows_credential_v2(&descriptor)?.as_str())
            }
            // v1：只有原算法（无密钥口令摘要）可证明的旧行，且只允许只读核对。
            // 派发用途显式拒绝——即便调用方前置过滤漏检，共享接缝也不放宽。
            (FrozenVerifyPurpose::ReadOnly, 1) => {
                saved.credential.as_deref() == Some(legacy_credential_id(&descriptor).as_str())
            }
            // 版本不明/无原证据：保留未知，不补算、不猜。
            _ => false,
        };
        if descriptor.runtime != saved.target.runtime
            || descriptor.explicit != saved.explicit
            || !credential_matches
            || peer.creation != saved.service_creation
            || peer.address != saved.service_address
        {
            return Err(source_changed());
        }
        if !session.project_path.is_empty() && session.project_path != saved.location {
            return Err(source_changed());
        }
        let key = WindowsWindowKey {
            session_id: saved.target.session_id.clone(),
            pid: window.pid,
            started_at_ms: saved.window.started_at_ms,
            boot: window.boot.clone().ok_or_else(windows_target_unverified)?,
        };
        // 冻结作用域与首次发布同口径：窗口创建代际 + plugin boot + 服务接收方创建代际。
        // 这里不安装来源、不推进 revision；旧任务后续只能复用这份证据。
        let scope = format!(
            "{}:{}:{}:{}:0",
            key.pid, key.started_at_ms, key.boot, peer.creation
        );
        Ok(VerifiedFrozenTarget {
            descriptor,
            peer,
            scope,
            location: saved.location.clone(),
            window: saved.window.clone(),
            window_creation: saved.window_creation,
        })
    }

    // 冷读、安装来源和安装后重读都在通用绑定提前返回前核对同一条会话。
    // 只有实际持有队首原修订的续派才可以撤权，历史动作的冷核对没有此锚。
    async fn refresh_frozen_queue_source(
        &self,
        session: &Session,
        saved: &WindowsSendBinding,
        source: Arc<Source>,
        scope: &str,
        #[cfg(target_os = "macos")] anchor: Option<&ScopeReadAnchor>,
    ) -> Result<RawSnapshot, NativeError> {
        self.inner
            .refresh_raw_from_source_checked(
                session,
                Some(&saved.target),
                source,
                Some(scope),
                |_root, _directory_changed| {
                    #[cfg(target_os = "macos")]
                    let creation_current = anchor
                        .and_then(|a| a.creation.as_ref())
                        .is_none_or(|pin| pin.matches_data(_root));
                    #[cfg(target_os = "macos")]
                    if let Some(anchor) = anchor.filter(|_| {
                        native_scope_conflicts(
                            _root,
                            &saved.target.session_id,
                            &saved.location,
                            saved.project_id.as_deref(),
                            _directory_changed,
                        )
                    }) {
                        anchor.retire(&self.inner);
                        return Err(queue_membership_changed());
                    }
                    #[cfg(target_os = "macos")]
                    if !creation_current {
                        return Err(source_changed());
                    }
                    Ok(())
                },
            )
            .await
    }

    async fn windows_send_snapshot_from_verified_target(
        &self,
        verified: &VerifiedFrozenTarget,
        saved: &WindowsSendBinding,
        action_id: &str,
        membership: &WindowScope,
        #[cfg(target_os = "macos")] anchor: &mut ScopeReadAnchor,
    ) -> Result<DispatchSnapshot, NativeError> {
        let inner = &self.inner;
        let epoch = inner.epoch();
        let runtime = verified.descriptor.runtime.clone();
        let key = WindowsWindowKey {
            session_id: saved.target.session_id.clone(),
            pid: verified.window.pid,
            started_at_ms: verified.window.started_at_ms,
            boot: verified
                .window
                .boot
                .clone()
                .ok_or_else(windows_target_unverified)?,
        };
        // 窗口许可只覆盖「冻结核验 + 来源读取」这一段。取 Send 快照必须回到已发布绑定
        // 入口，而该入口会对同一个 key 再取同一把许可——这里继续持锁就是自锁。
        let read_permit = inner.windows_read_permit(&key).lock_owned().await;
        #[cfg(feature = "opencode-coordinator-tests")]
        self.pass_windows_frozen_verify_hold().await;
        if !inner.ensure_epoch(epoch).is_ok()
            || !inner.windows_window_observed(
                &saved.target.session_id,
                &verified.window,
                verified.window_creation,
                verified.peer,
            )
            || !inner.windows_descriptor_current(
                &verified.descriptor,
                verified.window.pid,
                Some(verified.peer),
            )
        {
            return Err(source_changed());
        }
        // 冷 worker 的读回路径不得预装来源：先确认槽内没有他者，再锁定原 revision。
        // 有来源时必须是同一个 descriptor/peer；否则旧任务没有覆盖权。
        // **先选定实际采用的 source/client，再读**：槽内已有同 descriptor/peer 的
        // 来源时直接复用它，不要「新建 client 读一遍、再把返回值丢掉」。这样读取、
        // 发布与后续派发全程是同一条连接，`Arc::ptr_eq` 与修订校验才有意义。
        let (revision, existing_source, predicted_revision) = {
            let state = inner.state_lock();
            inner.ensure_epoch(epoch)?;
            match state.windows_sources.get(&runtime) {
                Some(slot) => {
                    if slot.entries.contains_key(&key)
                        || slot.source.client.is_invalidated()
                        || slot.source.client.verified_peer() != Some(verified.peer)
                        || !same_service_descriptor(&slot.source.descriptor, &verified.descriptor)
                    {
                        return Err(source_changed());
                    }
                    (slot.revision, Some(Arc::clone(&slot.source)), slot.revision)
                }
                None => (0, None, state.windows_source_revision.wrapping_add(1)),
            }
        };
        let client = match existing_source.as_ref() {
            Some(existing) => Arc::clone(&existing.client),
            None => Arc::new(NativeClient::new_windows_at(
                verified.descriptor.clone(),
                verified.peer,
            )?),
        };
        #[cfg(feature = "opencode-coordinator-tests")]
        self.pass_windows_frozen_slot_selected_hold().await;
        let openapi = client.read_json(OPENAPI_PATH, &[]).await?;
        // 与 `/view` 同一纪律：共享来源只缓存**与窗口无关的契约事实**，写能力由
        // 本窗证据在每次展示/执行时即时叠加，不把本窗 Hub 结论写回服务级来源。
        let op_contract =
            crate::services::opencode_native::contract::operation::evaluate_operation_contract(
                &openapi,
            );
        let capabilities = op_contract.operations;
        if !capabilities.contains_key(&NativeOperationId::Send) {
            // 该路径后续只负责读回已冻结的 Send 目标；契约不声明该操作即无证据。
            return Err(super::super::attribution_evidence::unproven_error());
        }
        let source = Arc::new(Source {
            descriptor: verified.descriptor.clone(),
            client,
            capabilities,
            forms_readable: op_contract.forms_readable,
            permissions_readable: op_contract.permissions_readable,
            contract_attachments: op_contract.attachments,
            contract_steer: op_contract.steer,
            contract_sha256: super::super::client::contract_sha256(&openapi),
        });
        let mut session =
            super::super::actions::session_card(&saved.target.session_id, &verified.location);
        session.pid = verified.window.pid;
        let scope_for = |revision| {
            window_source_scope(
                &key,
                verified.window_creation,
                verified.peer.creation,
                revision,
            )
        };
        let initial_scope = scope_for(predicted_revision);
        let raw = self
            .refresh_frozen_queue_source(
                &session,
                saved,
                Arc::clone(&source),
                &initial_scope,
                #[cfg(target_os = "macos")]
                Some(anchor),
            )
            .await?;
        // 仅测试：读取已完成（用的是本次选中的来源），此刻允许另一会话先占槽。
        #[cfg(feature = "opencode-coordinator-tests")]
        self.pass_windows_frozen_post_read_hold().await;
        // 最后一道无锁发布闸：窗口仍 observe、原 descriptor 仍 current。槽内只允许
        // 空槽或同一 descriptor/peer 的来源；任何替换来源都使本任务 source_changed，
        // 零共享发布、零认领、零业务写。外部事实读取不能占用共用投影锁。
        if !inner.windows_window_observed(
            &saved.target.session_id,
            &verified.window,
            verified.window_creation,
            verified.peer,
        ) || !inner.windows_descriptor_current(
            &verified.descriptor,
            verified.window.pid,
            Some(verified.peer),
        ) {
            return Err(source_changed());
        }
        {
            let state = inner.state_lock();
            inner.ensure_epoch(epoch)?;
            if state.windows_sources.get(&runtime).is_some_and(|slot| {
                slot.source.client.is_invalidated()
                    || slot.source.client.verified_peer() != Some(verified.peer)
                    || !same_service_descriptor(&slot.source.descriptor, &verified.descriptor)
            }) {
                return Err(source_changed());
            }
        }
        // install 返回的是**实际采用的那个** source/client：可能就是我们刚读的来源，
        // 也可能是并发进入的另一个会话先占下的槽内来源。
        if raw.native_project_id != saved.project_id {
            #[cfg(target_os = "macos")]
            {
                inner.ensure_epoch(epoch)?;
                anchor.retire(inner);
                return Err(queue_membership_changed());
            }
            #[cfg(windows)]
            return Err(source_changed());
        }
        self.verify_queue_membership(&saved.target.session_id, action_id, membership)?;
        let (installed_source, revision) = inner.install_windows_source_checked(
            source,
            epoch,
            Some(revision),
            Some((&saved.target.session_id, membership.observation)),
            WindowsReadMode::View,
        )?;
        let scope = scope_for(revision);
        // 读到的是 A、最终采用的确是 B 时，禁止改写读取产物的来源身份来「凑」校验——
        // 那等于给旧结果贴新连接的标签，`Arc::ptr_eq` 也就不再证明任何事。这里用
        // **实际采用的来源重新读取**，后续发布与派发才真的绑在这条连接上。
        let raw = if initial_scope == scope
            && Arc::ptr_eq(&installed_source.client, &raw.source_client)
        {
            raw
        } else {
            let retry = self
                .refresh_frozen_queue_source(
                    &session,
                    saved,
                    Arc::clone(&installed_source),
                    &scope,
                    #[cfg(target_os = "macos")]
                    Some(anchor),
                )
                .await?;
            // 重读后仍须是实际采用的那条连接，否则说明读取期间来源又变了。
            if !Arc::ptr_eq(&installed_source.client, &retry.source_client) {
                return Err(source_changed());
            }
            retry
        };
        if raw.native_project_id != saved.project_id {
            #[cfg(target_os = "macos")]
            {
                inner.ensure_epoch(epoch)?;
                anchor.retire(inner);
                return Err(queue_membership_changed());
            }
            #[cfg(windows)]
            return Err(source_changed());
        }
        let project_id = raw.native_project_id.clone();
        let snapshot = Arc::new(HubInner::snapshot_from_raw(raw));
        self.verify_queue_membership(&saved.target.session_id, action_id, membership)?;
        let evidence = ReadEvidence {
            #[cfg(target_os = "macos")]
            shared_proof: None,
            membership: membership.clone(),
            window: verified.window.clone(),
            creation: verified.window_creation,
            peer: verified.peer,
            scope,
            location: verified.location.clone(),
            project_id,
            // 与首次发送同一构造器：窗口身份只取本窗观察键（RouteKey 同源）。
            window_identity: verified_route_key(
                &saved.target.session_id,
                &verified.window,
                verified.window_creation,
            )
            .map(|route| route.window_identity),
            published_at: std::time::Instant::now(),
        };
        let view = inner.commit_windows_for_device(
            &runtime,
            &key,
            revision,
            Arc::clone(&snapshot),
            epoch,
            false,
            true,
            WindowPublication::Internal,
            Some(evidence),
        )?;
        // 只认本次冷恢复提交的快照。释放许可后，另一视图可能立即替换同一绑定。
        #[cfg(target_os = "macos")]
        {
            anchor.original = Some(snapshot);
        }
        // 冻结段到此结束：先显式释放窗口许可，再回到已发布绑定入口取 Send 快照。
        // 该入口自己会对同一个 key 取同一把许可，继续持锁就是自锁（worker 会永远
        // 停在 queued 且 reasonCode 为空）。来源、代际和 CAS 校验都不放松。
        drop(read_permit);
        self.action_snapshot_with_anchor(
            &saved.target.session_id,
            &view.binding_token,
            NativeOperationId::Send,
            #[cfg(target_os = "macos")]
            Some(anchor),
        )
        .await
    }

    pub(in crate::services::opencode_native) async fn windows_read_frozen_send(
        &self,
        target: &NativeTarget,
        frozen: &str,
    ) -> Result<DispatchSnapshot, NativeError> {
        let saved: WindowsSendBinding =
            serde_json::from_str(frozen).map_err(|_| source_changed())?;
        // v1 只允许只读核对；v2 是可续派证据。两者都必须对得上原目标。
        if !(saved.version == 1 || saved.version == 2) || saved.target != *target {
            return Err(source_changed());
        }
        self.windows_read_frozen_binding(
            &saved,
            #[cfg(target_os = "macos")]
            None,
        )
        .await
    }

    async fn windows_read_frozen_binding(
        &self,
        saved: &WindowsSendBinding,
        #[cfg(target_os = "macos")] anchor: Option<&ScopeReadAnchor>,
    ) -> Result<DispatchSnapshot, NativeError> {
        let target = &saved.target;
        // 密钥加载在状态锁之外完成，避免持锁期间触碰凭据库/数据库。
        let v2_key = match saved.version {
            2 => Some(self.windows_binding_key()?),
            _ => None,
        };
        let token = (|| {
            let state = self.inner.state_lock();
            let slot = state.windows_sources.get(&target.runtime)?;
            let mut matches = slot.entries.iter().filter_map(|(key, entry)| {
                let evidence = slot.windows.get(key)?;
                let current = entry.snapshot.as_ref()?;
                let credential_matches = match (saved.version, v2_key.as_deref()) {
                    (1, _) => {
                        saved.credential.as_deref()
                            == Some(legacy_credential_id(&slot.source.descriptor).as_str())
                    }
                    (2, Some(binding_key)) => {
                        saved.credential.as_deref()
                            == Some(
                                super::super::binding_key::credential_fingerprint(
                                    binding_key,
                                    slot.source.descriptor.endpoint.as_str(),
                                    slot.source.descriptor.password.as_str(),
                                )
                                .as_str(),
                            )
                    }
                    _ => false,
                };
                (current.target == *target
                    && evidence.window == saved.window
                    && evidence.creation == saved.window_creation
                    && evidence.peer.creation == saved.service_creation
                    && evidence.peer.address == saved.service_address
                    && slot.source.descriptor.explicit == saved.explicit
                    && credential_matches
                    && evidence.location == saved.location)
                    .then(|| (key.clone(), current.binding_token.clone(), evidence.clone()))
            });
            let (key, binding, evidence) = matches.next()?;
            if matches.next().is_some() {
                return None;
            }
            Some(WindowsReadSubscription {
                runtime: target.runtime.clone(),
                key,
                revision: slot.revision,
                epoch: self.inner.epoch(),
                source: Arc::clone(&slot.source),
                binding,
                evidence,
            })
        })();
        match token {
            Some(token) => {
                #[cfg(target_os = "macos")]
                if anchor.is_some_and(|a| {
                    a.epoch != token.epoch || a.observation != token.evidence.membership.observation
                }) {
                    return Err(queue_membership_changed());
                }
                self.windows_dispatch_snapshot(
                    token,
                    target,
                    #[cfg(target_os = "macos")]
                    anchor,
                )
                .await
            }
            None => {
                self.windows_read_frozen_after_restart(
                    saved,
                    #[cfg(target_os = "macos")]
                    anchor,
                )
                .await
            }
        }
    }

    async fn windows_read_frozen_after_restart(
        &self,
        saved: &WindowsSendBinding,
        #[cfg(target_os = "macos")] anchor: Option<&ScopeReadAnchor>,
    ) -> Result<DispatchSnapshot, NativeError> {
        use super::super::platform_target::process_creation;
        let inner = &self.inner;
        inner.ensure_live()?;
        let epoch = inner.epoch();
        let target = &saved.target;
        if self.inner.isolated_observation_unavailable()
            || process_creation(saved.window.pid) != Some(saved.window_creation)
        {
            return Err(source_changed());
        }
        let mut card = super::super::actions::session_card(&target.session_id, &saved.location);
        card.pid = saved.window.pid;
        // 与冷 worker 共用同一冻结核验/同步点；冷 verify 也消费其返回证据，不安装来源。
        let _read_permit = inner
            .windows_read_permit(&WindowsWindowKey {
                session_id: target.session_id.clone(),
                pid: saved.window.pid,
                started_at_ms: saved.window.started_at_ms,
                boot: saved
                    .window
                    .boot
                    .clone()
                    .ok_or_else(windows_target_unverified)?,
            })
            .lock_owned()
            .await;
        let verified = self
            .windows_verify_frozen_scope(&card, saved, FrozenVerifyPurpose::ReadOnly)
            .await?;
        let (descriptor, peer) = (verified.descriptor, verified.peer);
        let client = Arc::new(NativeClient::new_windows_at(descriptor.clone(), peer)?);
        let openapi = client.read_json(OPENAPI_PATH, &[]).await?;
        let op_contract =
            crate::services::opencode_native::contract::operation::evaluate_operation_contract(
                &openapi,
            );
        let source = Arc::new(Source {
            descriptor,
            client,
            capabilities: op_contract.operations,
            forms_readable: op_contract.forms_readable,
            permissions_readable: op_contract.permissions_readable,
            contract_attachments: op_contract.attachments,
            contract_steer: op_contract.steer,
            contract_sha256: super::super::client::contract_sha256(&openapi),
        });
        let raw = self
            .refresh_frozen_queue_source(
                &card,
                saved,
                Arc::clone(&source),
                &verified.scope,
                #[cfg(target_os = "macos")]
                anchor,
            )
            .await?;
        if selected_window_identity(
            &self.windows_opened_sessions(Some(&target.session_id)),
            Some((&saved.window, saved.window_creation)),
        )
        .is_err()
            || !inner.windows_window_observed(
                &target.session_id,
                &saved.window,
                saved.window_creation,
                peer,
            )
            || !inner.windows_descriptor_current(&source.descriptor, saved.window.pid, Some(peer))
        {
            return Err(source_changed());
        }
        // 证据代际必须来自**读取窗口**：epoch 在读取开始前捕获、读取完成后校验，
        // 交给结算的就是这个被校验过的值。不得在终验之后重读当前 epoch —— 那会把
        // 读取时所属的旧代际贴上读取之后才推进的新代际标签，让旧证据通过换代后
        // 的结算核对。
        inner.ensure_epoch(epoch)?;
        // 仅测试：终验与构造返回证据之间的同步点（换代竞争只在这里发生）。
        // 生产构建不持有该点，epoch 语义不变。
        #[cfg(feature = "opencode-coordinator-tests")]
        self.pass_windows_frozen_pre_return_hold().await;
        // 只读核对不安装选窗、不刷新持久目标，也不为旧行重新取得派发权。
        Ok(DispatchSnapshot {
            #[cfg(any(windows, target_os = "macos"))]
            shared_session: false,
            #[cfg(target_os = "macos")]
            window_scope_revision: None,
            #[cfg(target_os = "macos")]
            initial_mode: None,
            native_directory: raw.native_directory,
            native_project_id: raw.native_project_id,
            #[cfg(target_os = "macos")]
            creation: raw.creation,
            source_client: raw.source_client,
            read_epoch: epoch,
            target: raw.target,
            capabilities: raw.capabilities,
            contract_attachments: raw.contract_attachments,
            contract_steer: raw.contract_steer,
            contract_sha256: raw.contract_sha256,
            binding_token: raw.binding_token,
            retract: raw.retract,
            ambiguous_first_ids: raw.ambiguous_first_ids,
            records: raw.records,
            complete: raw.complete,
            pending: raw.pending,
            permissions_trusted: raw.permissions_trusted,
            forms_unavailable: raw.forms_unavailable.clone(),
            permissions_unavailable: raw.permissions_unavailable.clone(),
            messages_unavailable: raw.messages_unavailable.clone(),
            inbox_unavailable: raw.inbox_unavailable.clone(),
            agents_unavailable: raw.agents_unavailable.clone(),
            inbox: raw.inbox,
        })
    }

    /// 非 Send 动作的逐窗只读回读：从账本冻结的队列身份恢复原窗目标，只走已验证的
    /// 逐窗发现与只读投影，不安装来源、不发布投影、不取任何写准入。
    ///
    /// 身份缺字段（旧行没有 `window_identity`/`project_id`）或进程/窗口/服务任一代际
    /// 不符即拒绝，保持未知；绝不回退到裸 SID 发现（`discover_for_session` 在生产
    /// Windows 绑定门下本就拒绝）。热窗口复用已发布槽的来源与修订；冷窗口只在无槽时
    /// 用临时来源。返回的快照、槽形态与原窗/服务代际锚供核对判据与结算终验共用。
    #[cfg(any(windows, target_os = "macos"))]
    pub(in crate::services::opencode_native) async fn windows_scoped_readback(
        &self,
        identity: &crate::database::dao::opencode_outbox::WindowsQueueIdentity,
        device: Option<&str>,
        check: Option<&(dyn Fn() -> Result<(), NativeError> + Sync)>,
    ) -> Result<WindowsScopedReadback, NativeError> {
        use super::super::platform_target::process_creation;
        let inner = &self.inner;
        inner.ensure_live()?;
        let epoch = inner.epoch();
        let target = &identity.target;
        let (window_identity, project_id) = match (
            identity
                .window_identity
                .as_deref()
                .filter(|id| !id.is_empty()),
            identity.project_id.as_deref().filter(|id| !id.is_empty()),
        ) {
            (Some(window_identity), Some(project_id)) => (window_identity, project_id),
            // 旧行没有完整逐窗身份：保持未知，不用裸 SID 猜窗。
            _ => return Err(windows_target_unverified()),
        };
        if identity.window_pid == 0
            || identity.window_started_at_ms <= 0
            || identity.window_boot.is_empty()
            || identity.window_creation == 0
            || identity.service_creation == 0
            || identity.location.is_empty()
        {
            return Err(windows_target_unverified());
        }
        if inner.isolated_observation_unavailable()
            || process_creation(identity.window_pid) != Some(identity.window_creation)
        {
            return Err(source_changed());
        }
        let window = super::super::binding_gate::LockedWindow {
            pid: identity.window_pid,
            started_at_ms: identity.window_started_at_ms,
            boot: Some(identity.window_boot.clone()),
        };
        let key = WindowsWindowKey {
            session_id: target.session_id.clone(),
            pid: window.pid,
            started_at_ms: window.started_at_ms,
            boot: identity.window_boot.clone(),
        };
        let _read_permit = inner.windows_read_permit(&key).lock_owned().await;
        inner.windows_read_device_current_nowait(device)?;
        // 取得许可后立即按请求级复核设备；失败即中止取证。
        if let Some(check) = check {
            check()?;
        }
        inner.ensure_epoch(epoch)?;
        // 观察注册表仍能看到同一窗口（pid + 启动时刻 + boot + 创建代际 + window key）。
        let opened = self.windows_opened_sessions(Some(&target.session_id));
        let selected =
            selected_window_identity(&opened, Some((&window, identity.window_creation)))?;
        if selected.identity != window_identity {
            return Err(source_changed());
        }
        // 发现阶段含 `/api/info` GET：发包前由许可后的检查覆核，期间用周期探针
        // 覆盖可能的多步读取；响应交给判据前再查一次。
        if let Some(check) = check {
            check()?;
        }
        let (descriptor, peer, _) = with_periodic_device_check(
            check,
            inner.discover_windows_window(&target.session_id, &window),
        )
        .await?;
        if let Some(check) = check {
            check()?;
        }
        if descriptor.runtime != target.runtime
            || peer.creation != identity.service_creation
            || peer.address != identity.service_address
            || !inner.windows_window_observed(
                &target.session_id,
                &window,
                identity.window_creation,
                peer,
            )
            || !inner.windows_descriptor_current(&descriptor, window.pid, Some(peer))
        {
            return Err(source_changed());
        }
        // 热读：已发布槽里有与原窗证据全等的条目时，必须复用同一来源（client 指针
        // 与 revision），否则结算的 windows_settlement_current_locked 会因 ptr_eq 失败
        // 而把有效证据误判成 binding_stale。同 runtime 有槽但条目不符 ⇒ 直接拒绝，
        // 不能新建临时来源绕过槽换代核对。
        let hot = {
            let state = inner.state_lock();
            let mut matches = state.windows_sources.values().filter_map(|slot| {
                let entry = slot.entries.get(&key)?;
                let evidence = slot.windows.get(&key)?;
                let published = entry.snapshot.as_ref()?;
                let same = slot.source.descriptor.runtime == target.runtime
                    && !slot.source.client.is_invalidated()
                    && published.target == *target
                    && evidence.window == window
                    && evidence.creation == identity.window_creation
                    && evidence.peer.creation == identity.service_creation
                    && evidence.peer.address == identity.service_address
                    && evidence.location == identity.location
                    && evidence.project_id.as_deref() == Some(project_id)
                    && evidence.window_identity.as_deref() == Some(window_identity)
                    && same_service_descriptor(&slot.source.descriptor, &descriptor);
                same.then(|| {
                    (
                        Arc::clone(&slot.source),
                        slot.revision,
                        evidence.scope.clone(),
                    )
                })
            });
            let found = matches.next();
            if matches.next().is_some() {
                return Err(source_changed());
            }
            found
        };
        // 热槽要保留原始作用域的窗口创建戳和发布修订；重造 :0 会使原题组意图摘要必然失配。
        // 作用域变化时新令牌仍须通过原动作摘要对账，不能把当前槽当成原意图。
        let (source, slot_revision, scope) = match hot {
            Some((source, revision, scope)) => {
                let doc = read_json_readback(&source.client, OPENAPI_PATH, check).await?;
                let contract = super::super::contract::operation::evaluate_operation_contract(&doc);
                (
                    source.with_contract(&contract, super::super::client::contract_sha256(&doc)),
                    Some(revision),
                    scope,
                )
            }
            None => {
                if inner
                    .state_lock()
                    .windows_sources
                    .contains_key(&target.runtime)
                {
                    return Err(source_changed());
                }
                // 冷读：确认无槽才用临时来源；不得安装到共享表、不推进 revision。
                // OpenAPI GET 同样受检（发包前检查由 read_json_checked 承担）。
                let client = Arc::new(NativeClient::new_windows_at(descriptor.clone(), peer)?);
                let openapi = read_json_readback(&client, OPENAPI_PATH, check).await?;
                let op_contract =
                    crate::services::opencode_native::contract::operation::evaluate_operation_contract(
                        &openapi,
                    );
                (
                    Arc::new(Source {
                        descriptor,
                        client,
                        capabilities: op_contract.operations,
                        forms_readable: op_contract.forms_readable,
                        permissions_readable: op_contract.permissions_readable,
                        contract_attachments: op_contract.attachments,
                        contract_steer: op_contract.steer,
                        contract_sha256: super::super::client::contract_sha256(&openapi),
                    }),
                    None,
                    format!(
                        "{}:{}:{}:{}:0",
                        key.pid, key.started_at_ms, key.boot, peer.creation
                    ),
                )
            }
        };
        let mut card = super::super::actions::session_card(&target.session_id, &identity.location);
        card.pid = window.pid;
        // 投影是多次 GET（info/session/消息分页/pending）：除每个 GET 的入口检查外，
        // 周期设备探针在读取期间持续复核，撤权即中止本轮取证（不跨 await 持账本锁）。
        if let Some(check) = check {
            check()?;
        }
        let raw = with_periodic_device_check(
            check,
            inner.refresh_raw_from_source(&card, Some(target), Arc::clone(&source), Some(&scope)),
        )
        .await?;
        if let Some(check) = check {
            check()?;
        }
        // project 事实也必须仍是原窗那一个（与队列身份冻结值全等）。
        if raw.native_project_id.as_deref() != Some(project_id) {
            return Err(source_changed());
        }
        // 读取后复核：窗口/服务代际、槽修订/无槽形态与 epoch 都仍是读取开始时的那一代。
        let opened_after = self.windows_opened_sessions(Some(&target.session_id));
        if selected_window_identity(&opened_after, Some((&window, identity.window_creation)))
            .is_err()
            || !inner.windows_window_observed(
                &target.session_id,
                &window,
                identity.window_creation,
                peer,
            )
            || !inner.windows_descriptor_current(&source.descriptor, window.pid, Some(peer))
            || inner.ensure_epoch(epoch).is_err()
            || !self.windows_slot_revision_current_locked(
                &inner.state_lock(),
                &target.runtime,
                slot_revision,
            )
        {
            return Err(source_changed());
        }
        // 交付前最后一道请求级复核：撤权后的整轮证据一律作废。
        if let Some(check) = check {
            check()?;
        }
        Ok(WindowsScopedReadback {
            snapshot: DispatchSnapshot {
                #[cfg(any(windows, target_os = "macos"))]
                shared_session: false,
                #[cfg(target_os = "macos")]
                window_scope_revision: None,
                #[cfg(target_os = "macos")]
                initial_mode: None,
                native_directory: raw.native_directory,
                native_project_id: raw.native_project_id,
                #[cfg(target_os = "macos")]
                creation: raw.creation,
                source_client: raw.source_client,
                read_epoch: epoch,
                target: raw.target,
                capabilities: raw.capabilities,
                contract_attachments: raw.contract_attachments,
                contract_steer: raw.contract_steer,
                contract_sha256: raw.contract_sha256,
                binding_token: raw.binding_token,
                retract: raw.retract,
                ambiguous_first_ids: raw.ambiguous_first_ids,
                records: raw.records,
                complete: raw.complete,
                pending: raw.pending,
                permissions_trusted: raw.permissions_trusted,
                forms_unavailable: raw.forms_unavailable.clone(),
                permissions_unavailable: raw.permissions_unavailable.clone(),
                messages_unavailable: raw.messages_unavailable.clone(),
                inbox_unavailable: raw.inbox_unavailable.clone(),
                agents_unavailable: raw.agents_unavailable.clone(),
                inbox: raw.inbox,
            },
            source,
            slot_revision,
            window,
            window_creation: identity.window_creation,
            peer,
            window_identity: window_identity.to_owned(),
        })
    }

    async fn windows_dispatch_snapshot(
        &self,
        binding: WindowsReadSubscription,
        target: &NativeTarget,
        #[cfg(target_os = "macos")] anchor: Option<&ScopeReadAnchor>,
    ) -> Result<DispatchSnapshot, NativeError> {
        // 复用原窗原连接，不能让首次建槽时的旧契约覆盖当前读回。
        let doc = binding.source.client.read_json(OPENAPI_PATH, &[]).await?;
        let contract = super::super::contract::operation::evaluate_operation_contract(&doc);
        let source = binding
            .source
            .with_contract(&contract, super::super::client::contract_sha256(&doc));
        self.windows_dispatch_snapshot_from(
            binding,
            target,
            source,
            #[cfg(target_os = "macos")]
            anchor,
        )
        .await
    }

    async fn windows_dispatch_snapshot_from(
        &self,
        binding: WindowsReadSubscription,
        target: &NativeTarget,
        source: Arc<Source>,
        #[cfg(target_os = "macos")] anchor: Option<&ScopeReadAnchor>,
    ) -> Result<DispatchSnapshot, NativeError> {
        let mut session =
            super::super::actions::session_card(&target.session_id, &binding.evidence.location);
        session.pid = binding.key.pid;
        // 证据代际必须来自**读取窗口**：`binding.epoch` 是形成订阅（= 开始读取）时
        // 在状态锁内捕获的监听代际；读取完成后再由 `windows_subscription_current`
        // 校验它（epoch 相等 + revision/source/binding 未被替换）。返回给结算的就是
        // 这个捕获值，不能在读完后重读当前 epoch 给旧证据贴新代际标签。
        let read_epoch = binding.epoch;
        let _permit = self
            .inner
            .windows_read_permit(&binding.key)
            .lock_owned()
            .await;
        match self.windows_subscription_source_state(&binding) {
            WindowsSubscriptionState::Current => {}
            WindowsSubscriptionState::Busy => return Err(read_busy()),
            WindowsSubscriptionState::Invalid => return Err(source_changed()),
        }
        let raw = self
            .inner
            .refresh_raw_from_source_checked(
                &session,
                Some(target),
                source,
                Some(&binding.evidence.scope),
                |_root, _directory_changed| {
                    #[cfg(target_os = "macos")]
                    let creation_current = anchor
                        .and_then(|a| a.creation.as_ref())
                        .is_none_or(|pin| pin.matches_data(_root));
                    #[cfg(target_os = "macos")]
                    if self.binding_scope_conflicts(&binding, _root, _directory_changed) {
                        return Err(queue_membership_changed());
                    }
                    #[cfg(target_os = "macos")]
                    if !creation_current {
                        return Err(source_changed());
                    }
                    Ok(())
                },
            )
            .await?;
        // 读取后校验：epoch/revision/source/绑定令牌任一漂移都拒绝交付；瞬态锁忙返回 read_busy。
        if raw.binding_token != binding.binding {
            return Err(source_changed());
        }
        match self.windows_subscription_source_state(&binding) {
            WindowsSubscriptionState::Current => {}
            WindowsSubscriptionState::Busy => return Err(read_busy()),
            WindowsSubscriptionState::Invalid => return Err(source_changed()),
        }
        // 仅测试：终验与构造返回证据之间的同步点（与冷读共用同一闸）。
        #[cfg(feature = "opencode-coordinator-tests")]
        self.pass_windows_frozen_pre_return_hold().await;
        Ok(DispatchSnapshot {
            #[cfg(target_os = "macos")]
            window_scope_revision: Some(binding.evidence.membership.revision.clone()),
            #[cfg(target_os = "macos")]
            initial_mode: raw.initial_mode,
            shared_session: binding.evidence.membership.shared(),
            native_directory: raw.native_directory,
            native_project_id: raw.native_project_id,
            #[cfg(target_os = "macos")]
            creation: raw.creation,
            source_client: raw.source_client,
            read_epoch,
            target: raw.target,
            capabilities: raw.capabilities,
            contract_attachments: raw.contract_attachments,
            contract_steer: raw.contract_steer,
            contract_sha256: raw.contract_sha256,
            binding_token: raw.binding_token,
            retract: raw.retract,
            ambiguous_first_ids: raw.ambiguous_first_ids,
            records: raw.records,
            complete: raw.complete,
            pending: raw.pending,
            permissions_trusted: raw.permissions_trusted,
            forms_unavailable: raw.forms_unavailable.clone(),
            permissions_unavailable: raw.permissions_unavailable.clone(),
            messages_unavailable: raw.messages_unavailable.clone(),
            inbox_unavailable: raw.inbox_unavailable.clone(),
            agents_unavailable: raw.agents_unavailable.clone(),
            inbox: raw.inbox,
        })
    }

    // 只撤销原监听、原成员修订上的写意图，保留原窗本地取稿和只读核对。
    #[cfg(target_os = "macos")]
    fn retire_binding_scope(&self, binding: &WindowsReadSubscription) {
        self.inner.retire_window_scope(
            &binding.key,
            None,
            binding.epoch,
            binding.evidence.membership.observation,
        );
    }

    fn binding_peer_current(&self, binding: &WindowsReadSubscription) -> bool {
        let matched = self.inner.windows_window_peer_match(
            &binding.key.session_id,
            &binding.evidence.window,
            binding.evidence.creation,
            binding.evidence.peer,
        );
        #[cfg(target_os = "macos")]
        if matched == Some(false) {
            self.retire_binding_scope(binding);
        }
        matched == Some(true)
    }

    #[cfg(target_os = "macos")]
    fn binding_scope_conflicts(
        &self,
        binding: &WindowsReadSubscription,
        root: &Value,
        directory_changed: bool,
    ) -> bool {
        if native_scope_conflicts(
            root,
            &binding.key.session_id,
            &binding.evidence.location,
            binding.evidence.project_id.as_deref(),
            directory_changed,
        ) {
            self.retire_binding_scope(binding);
            return true;
        }
        false
    }

    fn binding_directory_current(
        &self,
        binding: &WindowsReadSubscription,
        target: &NativeTarget,
    ) -> bool {
        let Ok(actual) = Path::new(&binding.evidence.location).canonicalize() else {
            return false;
        };
        let matches = actual == target.directory;
        #[cfg(target_os = "macos")]
        if !matches {
            self.retire_binding_scope(binding);
        }
        matches
    }

    #[cfg(target_os = "macos")]
    pub(in crate::services::opencode_native) fn verify_action_session_scope(
        &self,
        snapshot: &DispatchSnapshot,
        value: &Value,
    ) -> Result<(), NativeError> {
        if snapshot.window_scope_revision.is_none() {
            return Ok(());
        }
        let root = value.get("data").filter(|v| v.is_object()).unwrap_or(value);
        // 同一响应可同时否定原创建和整组成员资格。两者都要退役，不能短路另一项。
        let creation_current = snapshot.creation.check(root);
        let location = snapshot
            .native_directory
            .as_deref()
            .ok_or_else(source_changed)?;
        let project = snapshot
            .native_project_id
            .as_deref()
            .ok_or_else(source_changed)?;
        let canonical = Path::new(location).canonicalize().ok();
        if root["id"].as_str() != Some(&snapshot.target.session_id)
            || root["location"]["directory"].as_str() != Some(location)
            || root["projectID"].as_str() != Some(project)
            || canonical.as_ref() != Some(&snapshot.target.directory)
        {
            if let Ok(binding) = self.original_action_binding(snapshot) {
                self.binding_scope_conflicts(
                    &binding,
                    root,
                    canonical.is_some_and(|path| path != snapshot.target.directory),
                );
            }
            return Err(session_binding_mismatch_for_children());
        }
        if !creation_current {
            return Err(source_changed());
        }
        Ok(())
    }

    fn verify_binding_write_scope(
        &self,
        binding: &WindowsReadSubscription,
    ) -> Result<(), NativeError> {
        let evidence = &binding.evidence;
        // 较慢的服务与连接核验放在前，最后取一整批同会话窗口，避免等待期间漏掉竞争窗。
        let target_current = binding.key.pid == evidence.window.pid
            && binding.key.started_at_ms == evidence.window.started_at_ms
            && evidence.window.boot.as_deref() == Some(binding.key.boot.as_str())
            && !evidence.location.is_empty()
            && evidence
                .project_id
                .as_deref()
                .is_some_and(|project| !project.is_empty())
            && binding.runtime == binding.source.descriptor.runtime
            && binding.runtime.pid == evidence.peer.pid
            && binding.source.client.verified_peer() == Some(evidence.peer)
            && !binding.source.client.is_invalidated()
            // 共享场景由全体逐窗反向连接检查统一判定，保留首个已证换端事实。
            && (evidence.membership.shared() || self.binding_peer_current(binding))
            && self.inner.windows_descriptor_current(
                &binding.source.descriptor,
                binding.key.pid,
                Some(evidence.peer),
            );
        let windows = self.write_windows(&binding.key.session_id)?;
        let selected = verify_window_write_scope(
            Some(&windows),
            &binding.key.session_id,
            &evidence.window,
            evidence.creation,
            &evidence.location,
            target_current,
        );
        #[cfg(target_os = "macos")]
        if evidence.membership.shared() {
            // 必须是原窗仍在、唯一失败原因为有同 SID 兄弟窗。逐窗复核读时的桥和完整作用域。
            if !matches!(&selected, Err(error) if error.code == codes::OC_WINDOW_SCOPE_SHARED)
                || binding.source.descriptor.explicit
            {
                return Err(source_changed());
            }
            let target = NativeTarget {
                runtime: binding.runtime.clone(),
                session_id: binding.key.session_id.clone(),
                directory: evidence.membership.directory.clone(),
            };
            let current = WindowScope::freeze(
                evidence.membership.observation,
                evidence.membership.participation,
                &windows,
                &target,
                evidence.peer,
                evidence.project_id.as_deref(),
                &evidence.location,
            );
            if current.revision != evidence.membership.revision {
                return Err(source_changed());
            }
            let matched = evidence.shared_proof.as_ref().and_then(|proof| {
                proof.verifies_managed_members(
                    self,
                    &target,
                    &evidence.location,
                    &windows,
                    evidence.peer,
                )
            });
            if matched == Some(false) {
                // 同代观察中已证有窗口改连或规范目录变化。只撤旧成员意图。
                self.retire_binding_scope(binding);
            }
            if matched != Some(true) || !evidence.membership.current(self, &binding.key.session_id)
            {
                return Err(super::super::managed_admission::shared_window_scope());
            }
            return Ok(());
        }
        selected?;
        if !evidence.membership.current(self, &binding.key.session_id)
            || (cfg!(target_os = "macos") && evidence.membership.restricted())
        {
            return Err(source_changed());
        }
        Ok(())
    }

    pub(in crate::services::opencode_native) fn verify_snapshot_write_scope(
        &self,
        snapshot: &DispatchSnapshot,
    ) -> Result<(), NativeError> {
        let binding = self.windows_action_binding(snapshot)?;
        self.verify_binding_write_scope(&binding)
    }

    async fn prepare_windows_dispatch(
        &self,
        binding: WindowsReadSubscription,
        intent: super::super::client::WindowsWriteIntent,
        _snapshot: &DispatchSnapshot,
    ) -> Result<WindowsDispatchReady, NativeError> {
        let target = &intent.target;
        let expected_contract = intent.contract_sha256.as_str();
        let listener_token = self.http_bound_token();
        if listener_token == 0 {
            // 没有本代已绑定监听就没有写资格；不得借用测试旁路或旧代令牌。
            return Err(super::super::attribution_evidence::unproven_error());
        }
        let project_id = binding
            .evidence
            .project_id
            .as_deref()
            .ok_or_else(source_changed)?;
        self.verify_binding_write_scope(&binding)?;
        if binding.runtime != target.runtime
            || binding.key.session_id != target.session_id
            || !self.binding_directory_current(&binding, target)
            || !self.windows_subscription_current(&binding)
        {
            return Err(source_changed());
        }
        let unauthorized = || {
            NativeError::new(
                codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                "the bound OpenCode service did not confirm the session",
            )
        };
        let bridge = self.bridge_runtime().ok_or_else(unauthorized)?;
        let confirmation = platform_target::bridge_confirm_session_for_pin(
            &bridge,
            binding.evidence.peer,
            &target.session_id,
            &target.directory,
        )
        .await;
        self.verify_binding_write_scope(&binding)?;
        let confirmation = confirmation.map_err(|error| {
            // 只记稳定 code：不记路径、PID、令牌或会话内容。
            log::warn!(
                "OpenCode Windows 桥归属预检失败（拒绝派发）: code={}",
                error.code()
            );
            unauthorized()
        })?;
        if !self.windows_subscription_current(&binding)
            || !bridge.confirmation_matches(&confirmation, &target.session_id, &target.directory)
        {
            return Err(source_changed());
        }
        let contract = binding
            .source
            .client
            .prepare_windows_write_with_contract(&binding.source.descriptor)
            .await;
        self.verify_binding_write_scope(&binding)?;
        let (connection, openapi) = contract?;
        if super::super::client::contract_sha256(&openapi) != expected_contract {
            return Err(NativeError::new(
                codes::OC_VERSION_MISMATCH,
                "the native contract changed before dispatch",
            ));
        }
        self.windows_write_admitted(&binding, &openapi, intent.operation)?;
        let retract_receipt = intent.operation == NativeOperationId::Retract
            && capability_allowed(&_snapshot.capabilities, NativeOperationId::ReadInbox)
            && capability_allowed(&_snapshot.capabilities, NativeOperationId::ReadMessages)
            && super::super::client::retract_receipt::supported(&openapi);
        let sealed = binding
            .source
            .client
            .seal_windows_action(
                connection,
                &openapi,
                intent,
                &binding.evidence.location,
                project_id,
                |_root, _directory_changed| {
                    #[cfg(target_os = "macos")]
                    {
                        self.binding_scope_conflicts(&binding, _root, _directory_changed);
                        _snapshot.creation.check(_root);
                    }
                },
            )
            .await;
        self.verify_binding_write_scope(&binding)?;
        let sealed = sealed?;
        let ready = WindowsDispatchReady {
            retract_receipt,
            binding,
            bridge,
            confirmation,
            sealed,
            listener_token,
        };
        self.verify_windows_dispatch(&ready).map(|()| ready)
    }

    pub(in crate::services::opencode_native) fn verify_windows_dispatch(
        &self,
        ready: &WindowsDispatchReady,
    ) -> Result<(), NativeError> {
        if ready.listener_token == 0
            || self.http_bound_token() != ready.listener_token
            || !ready.sealed.connection_open()
            || !self
                .bridge_runtime()
                .is_some_and(|bridge| Arc::ptr_eq(&bridge, &ready.bridge))
            || !ready.bridge.confirmation_matches(
                &ready.confirmation,
                &ready.target().session_id,
                &ready.target().directory,
            )
        {
            return Err(source_changed());
        }
        dispatch_state_result(self.windows_subscription_source_state(&ready.binding))?;
        self.verify_binding_write_scope(&ready.binding)
    }

    pub(crate) async fn windows_readonly_candidate(
        &self,
        session: &Session,
        identity: Option<&str>,
    ) -> bool {
        let inner = &self.inner;
        let epoch = inner.epoch();
        let Some((window, creation)) =
            inner
                .observation
                .windows_opened_window(&session.id, session.pid, identity)
        else {
            return false;
        };
        let Ok((descriptor, peer, info)) =
            inner.discover_windows_window(&session.id, &window).await
        else {
            return false;
        };
        let Ok(client) = NativeClient::new_windows_at(descriptor.clone(), peer) else {
            return false;
        };
        let Ok(sid) = segment(&session.id) else {
            return false;
        };
        let Ok(native) = client.read_json(&format!("/api/session/{sid}"), &[]).await else {
            return false;
        };
        let Some(directory) = windows_native_directory(&native) else {
            return false;
        };
        let mut scoped = session.clone();
        if scoped.project_path.is_empty() && identity.is_some() {
            scoped.project_path = directory.to_owned();
        }
        directory == scoped.project_path
            && bind_session(&scoped, &descriptor, &info, &native).is_ok()
            && inner.windows_window_observed(&session.id, &window, creation, peer)
            && inner.windows_descriptor_current(&descriptor, window.pid, Some(peer))
            && inner.ensure_live().is_ok()
            && inner.ensure_epoch(epoch).is_ok()
    }

    /// 扫描遍历运行在普通线程。网络、连接归属和代际复核都交给运行时，
    /// 这里只在整个批次的同一截止前接收结果，绝不逐窗叠加等待。
    #[cfg(any(windows, test, feature = "opencode-coordinator-tests"))]
    pub(crate) fn merge_board_display(
        &self,
        sessions: &mut [Session],
        windows: &mut crate::adapter::opencode::OpenCodeWindows,
    ) {
        self.merge_board_display_with(
            sessions,
            windows,
            HubInner::board_window_current,
            #[cfg(target_os = "macos")]
            None,
        );
    }

    fn merge_board_display_with(
        &self,
        sessions: &mut [Session],
        windows: &mut crate::adapter::opencode::OpenCodeWindows,
        verify: impl Fn(
                &HubInner,
                &crate::monitor::opencode_observation::WindowsOpened,
                VerifiedPeer,
            ) -> bool
            + Send
            + 'static,
        #[cfg(target_os = "macos")] batch: Option<&board_archive::Batch>,
    ) -> HashMap<WindowsDisplayKey, u64> {
        let targets: Vec<_> = windows
            .active
            .iter()
            .filter(|w| {
                crate::remote::api::candidate_scope_allows_session("opencode", &w.session_id)
            })
            .map(|w| w.opened())
            .collect();
        if targets.is_empty() || windows.unstable || self.inner.ensure_live().is_err() {
            return HashMap::new();
        }
        let start = std::time::Instant::now();
        let deadline = start + WINDOWS_DISPLAY_COLD_PREFETCH_BUDGET;
        // 先启动热窗复核，不能因为另一扇冷窗用完 300ms 而延后启动。
        // 只传通过核验的键与写入序号，最终再从缓存读取，防止等待中 401 后旧值复活。
        let targets = Arc::new(targets);
        let (tx, rx) = std::sync::mpsc::channel();
        let inner = self.inner.clone();
        let warm_targets = targets.clone();
        let warm: Vec<_> = {
            let cache = inner
                .windows_display_metadata
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            targets
                .iter()
                .enumerate()
                .filter_map(|(index, window)| {
                    let key = WindowsDisplayKey::from_opened(window)?;
                    let entry = cache.entries.get(&key)?;
                    (entry.identity == window.identity).then_some((
                        index,
                        key,
                        entry.generation.peer?,
                        entry.write_seq,
                    ))
                })
                .collect()
        };
        // 冻结实际参与核验的展示版本，覆盖归档结果尚未挂入的时间窗。
        #[cfg(target_os = "macos")]
        let warm_versions: Vec<_> = warm
            .iter()
            .map(|(_, key, _, seq)| (key.clone(), *seq))
            .collect();
        if !warm.is_empty() {
            tauri::async_runtime::spawn_blocking(move || {
                for (index, key, peer, seq) in warm {
                    if std::time::Instant::now() >= deadline {
                        break;
                    }
                    if verify(&inner, &warm_targets[index], peer) && tx.send((key, seq)).is_err() {
                        break;
                    }
                }
            });
        } else {
            drop(tx);
        }
        self.wait_display_prefetch_until(
            &targets,
            deadline,
            #[cfg(target_os = "macos")]
            batch,
        );
        let mut verified = HashMap::new();
        while let Ok((key, seq)) =
            rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
        {
            verified.insert(key, seq);
        }
        #[cfg(target_os = "macos")]
        for (key, seq) in warm_versions {
            if verified.get(&key) != Some(&seq) {
                self.inner.discard_archive_proof(&key, seq);
            }
        }
        for w in &mut windows.active {
            if !crate::remote::api::candidate_scope_allows_session("opencode", &w.session_id) {
                continue;
            }
            let Some(key) = WindowsDisplayKey::from_opened(&w.opened()) else {
                continue;
            };
            let meta = {
                let cache = self
                    .inner
                    .windows_display_metadata
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let Some(entry) = cache.entries.get(&key) else {
                    continue;
                };
                if entry.identity != w.identity
                    || w.directory
                        .as_deref()
                        .is_some_and(|d| d != entry.metadata.location)
                    || (entry.fetched_at < start && verified.get(&key) != Some(&entry.write_seq))
                {
                    continue;
                }
                w.display_lease = cache.versions.get(&key).map(|v| {
                    crate::adapter::opencode::OpenCodeDisplayLease(Arc::downgrade(&v.lease))
                });
                entry.metadata.clone()
            };
            let Some(row) = sessions.iter_mut().find(|s| {
                s.agent_type == crate::session::AgentType::OpenCode
                    && s.id == w.session_id
                    && s.pid == w.pid
            }) else {
                continue;
            };
            apply_board_display(row, w, meta);
        }
        verified
    }

    /// 独立窗口并行取证，慢窗不能占满同批其它窗口的首次等待。并发由在飞表设上限。
    fn spawn_display_prefetch_worker(
        handle: tokio::runtime::Handle,
        inner: Arc<HubInner>,
        queued: Vec<(WindowsDisplayKey, Arc<()>, WindowsDisplayPrefetchTarget)>,
    ) {
        for (key, token, target) in queued {
            let guard = WindowsDisplayPrefetchGuard {
                inner: inner.clone(),
                key,
                token,
            };
            handle.spawn(async move {
                let previous = guard.inner.windows_display_prefetch_start(&guard.key);
                let _outcome = tokio::time::timeout(
                    WINDOWS_DISPLAY_PREFETCH_TIMEOUT,
                    guard.inner.windows_prefetch_display_metadata(&target),
                )
                .await;
                if _outcome.is_err() {
                    guard.inner.handle_display_failure(
                        &guard.key,
                        &previous,
                        WindowsDisplayReadError::unresolved(NativeError::new(
                            codes::OC_TRANSPORT_TIMEOUT,
                            "native display refresh timed out",
                        )),
                    );
                }
            });
        }
    }

    /// 冷启动首拉的**整次单一绝对截止**等待（Task 6，同步版）。
    ///
    /// 背景：看板冷缓存首次出卡时先按「无标题 / 回合状态未知」渲染，再看下一拍
    /// 轮询才拿到预拉结果。本入口在看板快照组装**之前**（与组件同处
    /// `spawn_blocking` 阻塞线程），先对「无缓存且未在飞」的窗口排队一次轻量
    /// 预拉，并最多等待 [`WINDOWS_DISPLAY_COLD_PREFETCH_BUDGET`] 让已完成的预拉
    /// 写入缓存；随后按缓存出卡即可带原生标题。
    ///
    /// 纪律：
    /// - 截止是**整次调用**的单一绝对时刻（`Instant`），不是每窗 300ms；
    /// - 同窗并发请求经缓存在飞登记去重：在飞任务不会被重复创建，本调用只等
    ///   这些登记消失（无论成功/失败都会由 [`WindowsDisplayPrefetchGuard`] 释放）；
    /// - 超时/失败**不报错**：正常返回，看板继续按已有缓存/未知出卡；
    /// - 已缓存或仅到复核间隔的窗口不进入本等待（没有再排队的新冷窗口且
    ///   无冷键在飞时立即返回），正常快照路径零额外等待；
    /// - 无当前运行时时使用 Tauri 的共享运行时，普通扫描线程也能调度。
    #[cfg(test)]
    pub(crate) fn windows_wait_for_cold_display_prefetch(
        &self,
        windows: &[crate::monitor::opencode_observation::WindowsOpened],
    ) {
        self.wait_display_prefetch_until(
            windows,
            std::time::Instant::now() + WINDOWS_DISPLAY_COLD_PREFETCH_BUDGET,
            #[cfg(target_os = "macos")]
            None,
        );
    }

    fn wait_display_prefetch_until(
        &self,
        windows: &[crate::monitor::opencode_observation::WindowsOpened],
        deadline: std::time::Instant,
        #[cfg(target_os = "macos")] batch: Option<&board_archive::Batch>,
    ) {
        let handle = tokio::runtime::Handle::try_current()
            .unwrap_or_else(|_| tauri::async_runtime::handle().inner().clone());
        // 冷读和到期的复核共用在飞表，仅为冷读等待。
        type QueuedDisplay = (WindowsDisplayKey, Arc<()>, WindowsDisplayPrefetchTarget);
        let (queued, awaiting): (Vec<QueuedDisplay>, Vec<WindowsDisplayKey>) = {
            let mut cache = self
                .inner
                .windows_display_metadata
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let fresh: Vec<WindowsDisplayKey> = windows
                .iter()
                .filter_map(WindowsDisplayKey::from_opened)
                .collect();
            cache.prune(&fresh);
            let queued = cache.queue_due_targets(windows);
            #[cfg(target_os = "macos")]
            let queued = queued
                .into_iter()
                .map(|(key, token, mut target)| {
                    target.archive = batch.cloned();
                    (key, token, target)
                })
                .collect();
            // 等待集合 = 本次新排队的冷窗口 ∪ 已有在飞登记的冷窗口（后者由并发的
            // 首个看板请求创建）：只等「冷且未缓存」的键，绝不因定时复核预拉
            // 拖慢正常快照路径。
            let mut awaiting = Vec::new();
            for key in &fresh {
                if awaiting.contains(key) || cache.entries.contains_key(key) {
                    continue;
                }
                if cache.in_flight.contains_key(key) {
                    awaiting.push(key.clone());
                }
            }
            (queued, awaiting)
        };
        if queued.is_empty() && awaiting.is_empty() {
            return; // 已缓存/无冷窗口：正常快照路径零额外等待
        }
        // 2) 后台任务：预拉在 tokio worker 上跑，本阻塞线程只做有界轮询等待。
        if !queued.is_empty() {
            Self::spawn_display_prefetch_worker(handle, Arc::clone(&self.inner), queued);
        }
        if awaiting.is_empty() {
            return;
        }
        // 3) 单一绝对截止：每 5ms 复核一次在飞登记；登记消失（成功或失败都释放）
        //    立即返回；截止到达亦返回——调用方按当下缓存出卡，绝不失败/挂起。
        loop {
            let pending = {
                let cache = self
                    .inner
                    .windows_display_metadata
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                awaiting.iter().any(|key| cache.in_flight.contains_key(key))
            };
            if !pending {
                return;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return;
            }
            std::thread::sleep(remaining.min(Duration::from_millis(5)));
        }
    }

    /// 仅从已发布并再次核验的同窗口、同服务快照读取展示字段；锁忙或多义即未知。
    pub(crate) fn windows_bound_display_metadata(
        &self,
        window: &crate::monitor::opencode_observation::WindowsOpened,
    ) -> Option<WindowsBoundDisplayMetadata> {
        // 锁忙/逐窗条目已按 30 秒回收时，回退到独立的已核验展示缓存：标题与
        // 摘要不得因为详情页 SSE 断连而消失。
        let cached = self.inner.windows_cached_display_metadata(window);
        let epoch = self.inner.epoch();
        let (binding, snapshot) = {
            // 状态锁只在提取「已发布快照 + 订阅证据」时持有；随后
            // `windows_subscription_current` 会再次无等待取锁，必须先把这里释放。
            let Ok(state) = self.inner.try_state_lock() else {
                return cached;
            };
            if self.inner.ensure_epoch(epoch).is_err() {
                return cached;
            }
            let mut matches = state.windows_sources.iter().flat_map(|(runtime, slot)| {
                slot.entries.iter().filter_map(move |(key, entry)| {
                    let evidence = slot.windows.get(key)?;
                    let snapshot = entry.snapshot.as_ref()?;
                    if key.session_id != window.session_id
                        || key.pid != window.pid
                        || window.boot.as_deref() != Some(key.boot.as_str())
                        || evidence.creation != window.process_creation
                        || crate::monitor::opencode_observation::windows_window_key(
                            &evidence.window,
                            evidence.creation,
                        ) != window.identity
                        || slot.source.client.is_invalidated()
                        || window
                            .directory
                            .as_deref()
                            .is_some_and(|dir| dir != evidence.location.as_str())
                    {
                        return None;
                    }
                    Some((
                        WindowsReadSubscription {
                            runtime: runtime.clone(),
                            key: key.clone(),
                            revision: slot.revision,
                            epoch,
                            source: Arc::clone(&slot.source),
                            binding: snapshot.binding_token.clone(),
                            evidence: evidence.clone(),
                        },
                        Arc::clone(snapshot),
                    ))
                })
            });
            let Some(only) = matches.next() else {
                return cached;
            };
            if matches.next().is_some() {
                // 同窗多义 = 不猜；不拿缓存顶替冲突证据。
                return None;
            }
            only
        };
        if !self.windows_subscription_current(&binding) {
            return cached;
        }
        let metadata = display_metadata_from_snapshot(
            &snapshot,
            &binding.evidence.location,
            binding.evidence.project_id.clone(),
        );
        // /view 发布已经写过独立缓存。读取订阅不能把旧快照写回，覆盖新页或复活失效条目。
        Some(metadata)
    }

    pub(crate) fn windows_readonly_watch(
        &self,
        session: &Session,
        token: &str,
    ) -> Result<(watch::Receiver<u64>, WindowsReadSubscription), NativeError> {
        self.inner.ensure_live()?;
        let epoch = self.inner.epoch();
        let (rx, binding) = {
            let state = self.inner.try_state_lock()?;
            self.inner.ensure_epoch(epoch)?;
            let mut matches = state.windows_sources.iter().filter_map(|(runtime, slot)| {
                if slot.source.client.is_invalidated() {
                    return None;
                }
                let (key, entry) = slot.entries.iter().find(|(key, entry)| {
                    key.session_id == session.id
                        && key.pid == session.pid
                        && entry
                            .snapshot
                            .as_ref()
                            .is_some_and(|snap| snap.binding_token == token)
                })?;
                let binding = WindowsReadSubscription {
                    runtime: runtime.clone(),
                    key: key.clone(),
                    revision: slot.revision,
                    epoch,
                    source: Arc::clone(&slot.source),
                    binding: token.to_owned(),
                    evidence: slot.windows.get(key)?.clone(),
                };
                Some((entry.tx.subscribe(), binding))
            });
            let only = matches.next().ok_or_else(source_changed)?;
            if matches.next().is_some() {
                return Err(source_changed());
            }
            only
        };
        if !self.windows_subscription_current(&binding) {
            return Err(source_changed());
        }
        let start = {
            let mut state = self.inner.try_state_lock()?;
            self.inner.ensure_epoch(epoch)?;
            let slot = state
                .windows_sources
                .get_mut(&binding.runtime)
                .filter(|slot| {
                    slot.revision == binding.revision
                        && Arc::ptr_eq(&slot.source.client, &binding.source.client)
                        && !slot.source.client.is_invalidated()
                })
                .ok_or_else(source_changed)?;
            slot.pump.is_none().then(|| {
                let cancel = Arc::new(watch::Sender::new(false));
                slot.pump = Some(cancel.clone());
                cancel
            })
        };
        if let Some(cancel) = start {
            let inner = Arc::clone(&self.inner);
            let runtime = binding.runtime.clone();
            let source = Arc::clone(&binding.source);
            tokio::spawn(inner.run_windows_read_pump(runtime, source, epoch, cancel));
        }
        Ok((rx, binding))
    }

    /// 来源/订阅代际的三态结论：Current、Invalid（真换代或撤权）、Busy（共享投影锁
    /// 正忙，本次无法判定）。
    ///
    /// 区分 Busy 是交付语义的一部分：锁忙既不是换代也不是撤权，读侧必须拒绝本次
    /// 交付并保留订阅，不能当作失效而停掉共享补读泵或给出过期答案。
    pub(crate) fn windows_subscription_state(
        &self,
        binding: &WindowsReadSubscription,
    ) -> WindowsSubscriptionState {
        if !self.inner.windows_descriptor_current(
            &binding.source.descriptor,
            binding.key.pid,
            Some(binding.evidence.peer),
        ) || !self.binding_peer_current(binding)
        {
            return WindowsSubscriptionState::Invalid;
        }
        // 共享投影锁：经有界短退避（上限 15ms）获取，仍忙则返回 Busy。
        let Ok(state) = self.inner.try_lock_state_bounded() else {
            return WindowsSubscriptionState::Busy;
        };
        if self.inner.epoch() != binding.epoch
            || !state
                .windows_sources
                .get(&binding.runtime)
                .is_some_and(|slot| {
                    slot.revision == binding.revision
                        && Arc::ptr_eq(&slot.source.client, &binding.source.client)
                        && !slot.source.client.is_invalidated()
                        && slot
                            .entries
                            .get(&binding.key)
                            .and_then(|entry| entry.snapshot.as_ref())
                            .is_some_and(|snap| snap.binding_token == binding.binding)
                })
        {
            WindowsSubscriptionState::Invalid
        } else {
            WindowsSubscriptionState::Current
        }
    }

    pub(crate) fn windows_subscription_current(&self, binding: &WindowsReadSubscription) -> bool {
        self.windows_subscription_state(binding) == WindowsSubscriptionState::Current
    }

    /// **发送写前/写后**的来源/绑定复核：与 [`Self::windows_subscription_current`]
    /// 同一谱系，但**不比较共享 revision**——正常投影刷新（包括本次 prompt 触发的
    /// 刷新）会推进 revision，那不是换代。仍要求：代际未变、来源描述符与窗口观察
    /// 仍成立、同一 source 指针仍在槽、未被撤权、同一绑定令牌。
    ///
    /// 三态区分锁忙：`Busy` 只表示本次拿不到共享锁，不是换代证据。写前调用方按
    /// fail closed 处理（`== Current` 才放行）；写后调用方必须把 `Busy` 当作「保留
    /// 上次已验证状态」，不能把已写出的动作误报成换代失败或触发重投。
    fn windows_subscription_source_state(
        &self,
        binding: &WindowsReadSubscription,
    ) -> WindowsSubscriptionState {
        if !self.inner.windows_descriptor_current(
            &binding.source.descriptor,
            binding.key.pid,
            Some(binding.evidence.peer),
        ) || !self.binding_peer_current(binding)
        {
            return WindowsSubscriptionState::Invalid;
        }
        let Ok(state) = self.inner.try_lock_state_bounded() else {
            return WindowsSubscriptionState::Busy;
        };
        if self.windows_subscription_source_slot_matches(&state, binding) {
            WindowsSubscriptionState::Current
        } else {
            WindowsSubscriptionState::Invalid
        }
    }

    fn windows_subscription_source_slot_matches(
        &self,
        state: &State,
        binding: &WindowsReadSubscription,
    ) -> bool {
        self.inner.epoch() == binding.epoch
            && state
                .windows_sources
                .get(&binding.runtime)
                .is_some_and(|slot| {
                    Arc::ptr_eq(&slot.source.client, &binding.source.client)
                        && !slot.source.client.is_invalidated()
                        && slot
                            .entries
                            .get(&binding.key)
                            .and_then(|entry| entry.snapshot.as_ref())
                            .is_some_and(|snap| snap.binding_token == binding.binding)
                })
    }

    /// 从已发布的同窗绑定读取 agent；不认领路由，也不借模式写能力放行。
    pub(crate) async fn windows_readonly_agents(
        &self,
        session: &Session,
        token: &str,
        device: &str,
    ) -> Result<NativeAgentView, NativeError> {
        let (binding, target) = {
            let state = self.inner.try_state_lock()?;
            let mut matches = state.windows_sources.iter().filter_map(|(runtime, slot)| {
                let (key, snapshot) = slot.entries.iter().find_map(|(key, entry)| {
                    let snapshot = entry.snapshot.as_ref()?;
                    (key.session_id == session.id
                        && key.pid == session.pid
                        && snapshot.binding_token == token)
                        .then_some((key, snapshot))
                })?;
                if !snapshot
                    .capabilities
                    .get(&NativeOperationId::ReadAgents)
                    .is_some_and(|capability| capability.allowed)
                {
                    return None;
                }
                Some((
                    WindowsReadSubscription {
                        runtime: runtime.clone(),
                        key: key.clone(),
                        revision: slot.revision,
                        epoch: self.inner.epoch(),
                        source: Arc::clone(&slot.source),
                        binding: token.to_owned(),
                        evidence: slot.windows.get(key)?.clone(),
                    },
                    snapshot.target.clone(),
                ))
            });
            let only = matches.next().ok_or_else(source_changed)?;
            if matches.next().is_some() {
                return Err(source_changed());
            }
            only
        };
        match self.windows_subscription_state(&binding) {
            WindowsSubscriptionState::Current => {}
            WindowsSubscriptionState::Busy => return Err(read_busy()),
            WindowsSubscriptionState::Invalid => return Err(source_changed()),
        }
        if !session.project_path.is_empty() && session.project_path != binding.evidence.location {
            return Err(source_changed());
        }
        let check = || {
            self.inner
                .windows_read_device_current_nowait(Some(device))?;
            match self.windows_subscription_state(&binding) {
                WindowsSubscriptionState::Current => Ok(()),
                WindowsSubscriptionState::Busy => Err(read_busy()),
                WindowsSubscriptionState::Invalid => Err(source_changed()),
            }
        };
        let openapi = binding
            .source
            .client
            .read_json_checked(OPENAPI_PATH, &[], &check)
            .await?;
        if !crate::services::opencode_native::contract::operation::evaluate_operation_contract(
            &openapi,
        )
        .operations
        .get(&NativeOperationId::ReadAgents)
        .is_some_and(|capability| capability.allowed)
        {
            return Err(NativeError::new(
                codes::OC_CONTRACT_MISSING,
                "agent read contract is unavailable",
            ));
        }
        self.inner
            .windows_read_device_current_nowait(Some(device))?;
        match self.windows_subscription_state(&binding) {
            WindowsSubscriptionState::Current => {}
            WindowsSubscriptionState::Busy => return Err(read_busy()),
            WindowsSubscriptionState::Invalid => return Err(source_changed()),
        }
        let path = format!("/api/session/{}", segment(&target.session_id)?);
        let value = binding
            .source
            .client
            .read_json_checked(&path, &[], &check)
            .await?;
        let root = value.get("data").unwrap_or(&value);
        #[cfg(target_os = "macos")]
        if self.binding_scope_conflicts(&binding, root, false) {
            return Err(source_changed());
        }
        if root.get("id").and_then(Value::as_str) != Some(target.session_id.as_str()) {
            return Err(source_changed());
        }
        let directory = root
            .pointer("/location/directory")
            .and_then(Value::as_str)
            .ok_or_else(source_changed)?;
        if !Path::new(directory).is_absolute() || directory != binding.evidence.location {
            return Err(source_changed());
        }
        if !self.binding_directory_current(&binding, &target) {
            return Err(source_changed());
        }
        let current = session_agent(root, Some(&openapi))?;
        let model = session_model_from(&value);
        self.inner
            .windows_read_device_current_nowait(Some(device))?;
        match self.windows_subscription_state(&binding) {
            WindowsSubscriptionState::Current => {}
            WindowsSubscriptionState::Busy => return Err(read_busy()),
            WindowsSubscriptionState::Invalid => return Err(source_changed()),
        }
        let query = [(
            SCOPE_QUERY_KEY.to_string(),
            binding.evidence.location.clone(),
        )];
        let list = binding
            .source
            .client
            .read_json_checked("/api/agent", &query, &check)
            .await?;
        let list_directory = list
            .pointer("/location/directory")
            .and_then(Value::as_str)
            .ok_or_else(source_changed)?;
        if !Path::new(list_directory).is_absolute()
            || list_directory != binding.evidence.location
            || !self.binding_directory_current(&binding, &target)
        {
            return Err(source_changed());
        }
        let mut options = primary_agents(&list, directory)?;
        if binding.evidence.membership.shared() {
            options.retain(|option| matches!(option.id.as_str(), "build" | "plan"));
        }
        match self.windows_subscription_state(&binding) {
            WindowsSubscriptionState::Current => {}
            WindowsSubscriptionState::Busy => return Err(read_busy()),
            WindowsSubscriptionState::Invalid => return Err(source_changed()),
        }
        Ok(NativeAgentView {
            unspecified: current.is_none(),
            current,
            options,
            model,
            model_name: None,
        })
    }

    pub(crate) async fn windows_readonly_form_result(
        &self,
        session: &Session,
        form_id: &str,
        token: &str,
    ) -> Result<NativeFormResult, NativeError> {
        let (binding, target) = {
            let state = self.inner.try_state_lock()?;
            let mut matches = state.windows_sources.iter().filter_map(|(runtime, slot)| {
                let (key, snapshot) = slot.entries.iter().find_map(|(key, entry)| {
                    let snap = entry.snapshot.as_ref()?;
                    (key.session_id == session.id
                        && key.pid == session.pid
                        && snap.binding_token == token)
                        .then_some((key, snap))
                })?;
                let binding = WindowsReadSubscription {
                    runtime: runtime.clone(),
                    key: key.clone(),
                    revision: slot.revision,
                    epoch: self.inner.epoch(),
                    source: Arc::clone(&slot.source),
                    binding: token.to_owned(),
                    evidence: slot.windows.get(key)?.clone(),
                };
                Some((binding, snapshot.target.clone()))
            });
            let only = matches.next().ok_or_else(source_changed)?;
            if matches.next().is_some() {
                return Err(source_changed());
            }
            only
        };
        // 前置来源复核：Busy（共享投影锁正忙）不是换代，必须精确 503，不能伪装成
        // 404「没有答案」或 409「换代」。
        match self.windows_subscription_state(&binding) {
            WindowsSubscriptionState::Current => {}
            WindowsSubscriptionState::Busy => return Err(read_busy()),
            WindowsSubscriptionState::Invalid => return Err(source_changed()),
        }
        if !session.project_path.is_empty() && session.project_path != binding.evidence.location {
            return Err(source_changed());
        }
        let _view = ViewGuard::new(&self.inner.views);
        let detail = read_form_detail(&binding.source.client, &target, form_id).await?;
        let path = format!("/api/session/{}", segment(&session.id)?);
        let native = binding.source.client.read_json(&path, &[]).await?;
        let native = native
            .get("data")
            .filter(|data| data.is_object())
            .unwrap_or(&native);
        #[cfg(target_os = "macos")]
        if self.binding_scope_conflicts(&binding, native, false) {
            return Err(source_changed());
        }
        if detail.spec.id != form_id
            || detail.session_id != session.id
            || native.get("id").and_then(Value::as_str) != Some(session.id.as_str())
            || native
                .pointer("/location/directory")
                .and_then(Value::as_str)
                != Some(binding.evidence.location.as_str())
        {
            return Err(source_changed());
        }
        // 读完后最后一次来源复核：Busy 时不得把旧答案交出去（受控拒答），Invalid
        // 时按换代拒绝。
        match self.windows_subscription_state(&binding) {
            WindowsSubscriptionState::Current => {}
            WindowsSubscriptionState::Busy => return Err(read_busy()),
            WindowsSubscriptionState::Invalid => return Err(source_changed()),
        }
        Ok(form_result_from(
            &detail.session_id,
            form_id,
            &detail.spec,
            detail.status.as_deref(),
            detail.answer.as_ref(),
            detail
                .tool_link
                .as_ref()
                .map(|(message, call)| (message.as_str(), call.as_str())),
        ))
    }

    pub(crate) async fn windows_readonly_view(
        &self,
        session: &Session,
        expected_binding: Option<&str>,
        identity: Option<&str>,
        device: Option<&str>,
    ) -> Result<PublicNativeView, NativeError> {
        self.windows_readonly_view_with_evidence(session, expected_binding, identity, device)
            .await
            .map(|(view, _, _)| view)
    }

    /// `/view` 的只读投影 + 脱敏只读取证摘要 + 只读逐窗路由状态（Windows）。
    /// 摘要与路由状态都只描述事实，**不是**写授权；空准入登记表下仍会返回，
    /// 但写能力如实不可用、版本诚实缺席。
    #[cfg(target_os = "macos")]
    pub(crate) async fn created_first_view(
        &self,
        session: &Session,
        identity: &str,
        device: &str,
        service: &ServiceDescriptor,
        creation: u64,
    ) -> Result<PublicNativeView, NativeError> {
        self.windows_readonly_core(
            session,
            None,
            Some(identity),
            Some(device),
            true,
            Some((service, creation)),
        )
        .await?
        .view
        .map(|(view, _)| view)
        .ok_or_else(windows_target_unverified)
    }

    pub(crate) async fn windows_readonly_view_with_evidence(
        &self,
        session: &Session,
        expected_binding: Option<&str>,
        identity: Option<&str>,
        device: Option<&str>,
    ) -> Result<
        (
            PublicNativeView,
            Option<WindowsAdmissionEvidence>,
            WindowsViewRouteStatus,
        ),
        NativeError,
    > {
        let core = self
            .windows_readonly_core(session, expected_binding, identity, device, true, None)
            .await?;
        let (view, _) = core.view.ok_or_else(windows_target_unverified)?;
        Ok((view, core.evidence, core.route_status))
    }

    /// 原文件投影与校验凭据同时返回。只保留本次发布的原来源，不启动订阅泵。
    pub(crate) async fn windows_files_projection(
        &self,
        session: &Session,
        token: Option<&str>,
        identity: &str,
        device: &str,
    ) -> Result<(PublicNativeView, WindowsReadSubscription), NativeError> {
        self.windows_readonly_core_with_mode(
            session,
            token,
            Some(identity),
            Some(device),
            WindowsReadMode::Files,
            None,
        )
        .await?
        .view
        .ok_or_else(windows_target_unverified)
    }

    pub(crate) fn verify_windows_file_delivery(
        &self,
        pin: &WindowsReadSubscription,
        directory: &str,
    ) -> Result<(), NativeError> {
        // evidence.location 已与原生 location 逐字核对，directory 来自同次绑定的规范目录。
        // 不等 SSE 或另一次 GET 发现别名换向。此处在阻塞池中、投影锁外执行。
        let current = Path::new(&pin.evidence.location).canonicalize();
        if !current.is_ok_and(|actual| actual == Path::new(directory) && actual.is_dir()) {
            return Err(NativeError::new(
                codes::OC_DIRECTORY_MISMATCH,
                "native session directory changed before file delivery",
            ));
        }
        dispatch_state_result(self.windows_subscription_state(pin))
    }

    /// S3 原服务归属未知时不读取正文。仅 S6 可重新独立核实原窗、原服务及目录，
    /// 以固定对端客户端返回不含写权限的只读视图。
    ///
    /// 纪律：
    /// - 绝不用于任何写路径；
    /// - 绝不安装到 `windows_sources`、绝不调用 `commit_windows_for_device`、
    ///   绝不写入路由表或钥匙串；
    /// - 返回的 `binding_token` 置空且 `binding_required = true`，全部写操作 `allowed = false`。
    #[cfg(all(test, target_os = "macos"))]
    pub(crate) async fn macos_readonly_view_fallback(
        &self,
        session: &Session,
        device: Option<&str>,
        failure: &NativeError,
    ) -> Option<(
        PublicNativeView,
        Option<WindowsAdmissionEvidence>,
        &'static str,
    )> {
        self.macos_readonly_view_fallback_for_identity(session, device, failure, None)
            .await
    }

    /// 与 [`Self::macos_readonly_view_fallback`] 同源，额外按 `identity` 记录 S6 降级时的 `proxy_exempted` 事实。
    #[cfg(target_os = "macos")]
    pub(crate) async fn macos_readonly_view_fallback_for_identity(
        &self,
        session: &Session,
        device: Option<&str>,
        failure: &NativeError,
        identity: Option<&str>,
    ) -> Option<(
        PublicNativeView,
        Option<WindowsAdmissionEvidence>,
        &'static str,
    )> {
        let stage_reason = codes::OC_BINDING_KEY_UNAVAILABLE;
        if failure.code != stage_reason
            || self
                .inner
                .windows_read_device_current_nowait(device)
                .is_err()
        {
            return None;
        }
        let (window, creation) =
            self.inner
                .observation
                .windows_opened_window(&session.id, session.pid, identity)?;
        let (descriptor, peer, _) = self
            .inner
            .discover_windows_window(&session.id, &window)
            .await
            .ok()?;
        if descriptor.explicit {
            return None;
        }
        let current = || {
            self.inner
                .windows_window_observed(&session.id, &window, creation, peer)
                && self
                    .inner
                    .windows_descriptor_current(&descriptor, window.pid, Some(peer))
        };
        if !current() {
            return None;
        }
        let proxy_exempted = matches!(
            platform_target::established_service_peer_detailed(window.pid, Some((peer.address, peer.pid)), None),
            platform_target::PeerSelectionOutcome::Unique {peer: actual, proxy_exempted: true}
                if actual.endpoint == peer.address && actual.pid == peer.pid
        );
        self.record_proxy_exempted(&session.id, identity, proxy_exempted);
        let client = Arc::new(NativeClient::new_windows_at(descriptor.clone(), peer).ok()?);
        let openapi = client.read_json(OPENAPI_PATH, &[]).await.ok()?;
        let op_contract =
            crate::services::opencode_native::contract::operation::evaluate_operation_contract(
                &openapi,
            );
        let contract_sha256 = super::super::client::contract_sha256(&openapi);
        let mut scoped = session.clone();
        if scoped.project_path.is_empty() {
            let path = format!("/api/session/{}", segment(&session.id).ok()?);
            let native = client.read_json(&path, &[]).await.ok()?;
            scoped.project_path = windows_native_directory(&native)?.to_owned();
        }
        let temp_source = Arc::new(Source {
            descriptor: descriptor.clone(),
            client,
            capabilities: op_contract.operations.clone(),
            forms_readable: op_contract.forms_readable,
            permissions_readable: op_contract.permissions_readable,
            contract_attachments: op_contract.attachments,
            contract_steer: op_contract.steer,
            contract_sha256: contract_sha256.clone(),
        });
        let mut raw = self
            .inner
            .refresh_raw_from_source(&scoped, None, temp_source, Some("readonly"))
            .await
            .ok()?;
        if !current()
            || self
                .inner
                .windows_read_device_current_nowait(device)
                .is_err()
        {
            return None;
        }
        // 所有写操作一律禁用，并保留导致降级的精确受控原因码。
        for (&op, capability) in &mut raw.capabilities {
            if !windows_read_operation(op) {
                capability.allowed = false;
                capability.reason_code = Some(stage_reason.to_owned());
            }
        }
        let mut view = HubInner::publish_entry(
            &mut Entry::new(),
            Arc::new(HubInner::snapshot_from_raw(raw)),
            true,
            true,
            true,
        );
        // 清空绑定令牌：该降级视图不授予任何写入口凭据。
        view.binding_token.clear();
        view.binding_required = true;
        let launch_form = if session.pid != 0 {
            match platform_target::explicit_endpoint(session.pid) {
                Ok(None) => Some("managed".to_owned()),
                Ok(Some(_)) => Some("explicit".to_owned()),
                Err(_) => None,
            }
        } else {
            None
        };
        let operations: Vec<WindowsAdmissionOperation> = NativeOperationId::ALL
            .iter()
            .map(|&op| {
                let contract_supported = op_contract
                    .operations
                    .get(&op)
                    .is_some_and(|cap| cap.allowed);
                let is_read = windows_read_operation(op);
                WindowsAdmissionOperation {
                    operation: op.as_str().to_owned(),
                    contract_supported,
                    admission_recorded: false,
                    allowed: is_read && contract_supported,
                }
            })
            .collect();
        // 这里只独立验证窗口与服务，不声称已确认桥。
        let bridge = if self.bridge_runtime().is_none() {
            "absent"
        } else {
            "unknown"
        };
        let evidence = WindowsAdmissionEvidence {
            version: 1,
            shared_session: None,
            launch_form,
            service_topology: "registered".to_owned(),
            tui_sha256: None,
            service_sha256: None,
            contract_sha256,
            operations,
            bridge: bridge.to_owned(),
            bridge_reason: Some(stage_reason.to_owned()),
            ownership: "verified".to_owned(),
            generation_ready: self.windows_bound_ready().is_some(),
        };
        Some((view, Some(evidence), stage_reason))
    }

    /// macOS 路由辅助：判断某绑定令牌是否已登记为逐窗本地队列凭据。
    #[cfg(target_os = "macos")]
    pub(crate) fn macos_token_has_window_credential(
        &self,
        device_id: &str,
        session_id: &str,
        binding_token: &str,
    ) -> bool {
        if binding_token.is_empty() {
            return false;
        }
        self.store()
            .try_with(|conn| {
                crate::database::dao::opencode_outbox::windows_credential(
                    conn,
                    device_id,
                    session_id,
                    binding_token,
                )
            })
            .is_some_and(|res| matches!(res, Ok(Some(_))))
    }

    /// macOS 路由辅助：判断动作 ID 是否已落入逐窗链路（存在 `windows_send_binding`
    /// 或 `attribution_track = 'physical_v2'`）。
    #[cfg(target_os = "macos")]
    pub(crate) fn macos_action_id_uses_windowed(&self, action_id: &str) -> bool {
        let action_id = action_id.trim();
        if action_id.is_empty() {
            return false;
        }
        self.store()
            .with(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT 1 FROM opencode_native_actions \
                     WHERE action_id = ?1 \
                       AND (windows_send_binding IS NOT NULL \
                            OR attribution_track = ?2) \
                     LIMIT 1",
                )?;
                stmt.exists(rusqlite::params![
                    action_id,
                    crate::database::dao::opencode_actions::ATTRIBUTION_TRACK_PHYSICAL_V2,
                ])
            })
            .unwrap_or(false)
    }

    /// 无发布副作用的只读取证核心（send-info 专用）。
    ///
    /// 与 `/view` 同源完成目标解析、只读预检、摘要生成与**同一份路由裁决**，但
    /// **不调用** `commit_windows_for_device`：不发布投影、不写窗口证据/订阅，也不
    /// 登记本地队列凭据（`register_windows_credential`）。摘要与裁决都不是写授权。
    pub(crate) async fn windows_readonly_evidence_only(
        &self,
        session: &Session,
        expected_binding: Option<&str>,
        identity: Option<&str>,
        device: Option<&str>,
    ) -> Result<(Option<WindowsAdmissionEvidence>, WindowsViewRouteStatus), NativeError> {
        let core = self
            .windows_readonly_core(session, expected_binding, identity, device, false, None)
            .await?;
        Ok((core.evidence, core.route_status))
    }

    /// 逐窗重选预览专用的纯只读投影：与 `/view` 同一次窗口身份/桥/服务代际核验与
    /// 消息/会话/directory 读取，但**不发布投影、不绑定、不登记任何凭据**。
    ///
    /// 返回本次投影实际采用的目标、绑定令牌、目录与**同一窗口作用域串**
    /// （`scoped_binding`）；调用方不得把本产物当成写授权，确认仍走正式路由 CAS。
    pub(crate) async fn windows_preview_readonly_projection(
        &self,
        session: &Session,
        identity: Option<&str>,
        device: Option<&str>,
    ) -> Result<WindowsPreviewProjection, NativeError> {
        let core = self
            .windows_readonly_core(session, None, identity, device, false, None)
            .await?;
        let facts = core.facts.ok_or_else(windows_target_unverified)?;
        Ok(WindowsPreviewProjection {
            binding_token: facts.binding_token,
            target: facts.target,
            location: facts.location,
            scoped_binding: core.scoped_binding,
            evidence: core.evidence,
        })
    }

    /// 以一次只读投影记录的同一窗口作用域复算绑定令牌（重选确认的独立绑定链核对用）。
    pub(crate) fn windows_binding_token_for_scope(
        &self,
        target: &NativeTarget,
        scoped_binding: Option<&str>,
    ) -> String {
        self.inner.binding_token_with_scope(target, scoped_binding)
    }

    /// 三个入口共用的只读核心：同一目标解析 + 只读预检 + 摘要生成。
    ///
    /// `publish_view=true` 保持 `/view` 原有语义（含 `commit_windows_for_device`
    /// 发布与设备凭据登记）；`false` 在摘要生成后立即返回只读事实，不触碰任何
    /// commit/发布/认领路径。
    async fn windows_readonly_core(
        &self,
        session: &Session,
        expected_binding: Option<&str>,
        identity: Option<&str>,
        device: Option<&str>,
        publish_view: bool,
        created: Option<(&ServiceDescriptor, u64)>,
    ) -> Result<WindowsReadonlyCore, NativeError> {
        let mode = if publish_view {
            WindowsReadMode::View
        } else {
            WindowsReadMode::Preview
        };
        self.windows_readonly_core_with_mode(
            session,
            expected_binding,
            identity,
            device,
            mode,
            created,
        )
        .await
    }

    async fn windows_readonly_core_with_mode(
        &self,
        session: &Session,
        expected_binding: Option<&str>,
        identity: Option<&str>,
        device: Option<&str>,
        mode: WindowsReadMode,
        created: Option<(&ServiceDescriptor, u64)>,
    ) -> Result<WindowsReadonlyCore, NativeError> {
        let publish_view = mode != WindowsReadMode::Preview;
        let inner = &self.inner;
        inner.ensure_live()?;
        inner.windows_read_device_current_nowait(device)?;
        let _view = ViewGuard::new(&inner.views);
        let epoch = inner.epoch();
        let (window, tui_creation) = inner
            .observation
            .windows_opened_window(&session.id, session.pid, identity)
            .ok_or_else(windows_target_unverified)?;
        let key = WindowsWindowKey {
            session_id: session.id.clone(),
            pid: window.pid,
            started_at_ms: window.started_at_ms,
            boot: window.boot.clone().ok_or_else(windows_target_unverified)?,
        };
        let (_read_permit, observation) = inner.acquire_view_permit(&key).await;
        // 取得逐窗许可后、查来源或发任何上游请求之前立即复核设备：busy 必须
        // 自然释放许可并以 503 收尾，零上游请求、零 revision 推进。
        inner.windows_read_device_current_nowait(device)?;
        inner.ensure_epoch(epoch)?;
        // 只给正式 /view 的原生读挂失效处理。设备拒绝、预览或查询能力均不动展示。
        // 原窗切代或请求期间有新展示时，原写序的错误不能清掉新值。
        let display = publish_view.then(|| {
            let display_key = WindowsDisplayKey {
                session_id: key.session_id.clone(),
                pid: key.pid,
                process_creation: tui_creation,
                boot: key.boot.clone(),
            };
            let start = inner.windows_display_prefetch_start(&display_key);
            (display_key, start)
        });
        let on_native_error = |error: &NativeError| {
            let Some((display_key, start)) = &display else {
                return;
            };
            if error.code != codes::OC_UNAUTHORIZED {
                return;
            }
            let identity =
                crate::monitor::opencode_observation::windows_window_key(&window, tui_creation);
            if start.identity.as_ref().is_none_or(|old| old == &identity) {
                inner.handle_display_failure(
                    display_key,
                    start,
                    WindowsDisplayReadError::unresolved(error.clone()),
                );
            }
        };
        let (source, revision, peer, pinned_target, pinned_scope) = if let Some(expected) =
            expected_binding
        {
            // 固定目标只读不能先向换代后的端点探测；先核验之前发布的原连接身份。
            let pinned = {
                let state = inner.try_state_lock()?;
                let mut matches = state.windows_sources.values().filter_map(|slot| {
                    let snapshot = slot.entries.get(&key)?.snapshot.as_ref()?;
                    let evidence = slot.windows.get(&key)?;
                    (snapshot.binding_token == expected && !slot.source.client.is_invalidated())
                        .then(|| {
                            (
                                Arc::clone(&slot.source),
                                slot.revision,
                                evidence.clone(),
                                Arc::clone(snapshot),
                            )
                        })
                });
                let only = matches.next();
                if matches.next().is_some() {
                    None
                } else {
                    only
                }
            };
            let stale =
                || NativeError::new(codes::OC_BINDING_STALE, "the fixed native target changed");
            let (source, revision, evidence, original) = pinned.ok_or_else(stale)?;
            let peer_match = inner.windows_window_peer_match(
                &session.id,
                &evidence.window,
                evidence.creation,
                evidence.peer,
            );
            if peer_match != Some(true)
                || !inner.windows_descriptor_current(
                    &source.descriptor,
                    key.pid,
                    Some(evidence.peer),
                )
            {
                #[cfg(target_os = "macos")]
                if peer_match == Some(false) {
                    inner.retire_window_scope(
                        &key,
                        Some(&original),
                        epoch,
                        evidence.membership.observation,
                    );
                }
                return Err(stale());
            }
            if !session.project_path.is_empty() && session.project_path != evidence.location {
                return Err(stale());
            }
            (
                source,
                revision,
                evidence.peer,
                Some(original.target.clone()),
                Some((
                    evidence.scope,
                    evidence.location,
                    original,
                    evidence.membership.observation,
                )),
            )
        } else {
            let discovery = async {
                inner
                    .discover_windows_window_for(&session.id, &window, created)
                    .await
                    .inspect_err(on_native_error)
            };
            #[cfg(target_os = "macos")]
            let previous = ScopeReadAnchor::published(&*mode.lock(inner)?, &key, epoch);
            #[cfg(target_os = "macos")]
            let (descriptor, peer, _) = if let Some((anchor, prior_peer)) = &previous {
                let (result, changed) = ScopeReadAnchor::track_peer(
                    &session.id,
                    &window,
                    tui_creation,
                    *prior_peer,
                    discovery,
                )
                .await;
                if changed {
                    anchor.retire(inner);
                    // 原窗及其代际仍在，变的是物理对端。发现本身失败时保留更具体的错误。
                    return Err(result.err().unwrap_or_else(|| {
                        NativeError::new(
                            codes::OC_RUNTIME_UNVERIFIED,
                            "tcp_peer_rejected:generation_drifted",
                        )
                    }));
                }
                result?
            } else {
                discovery.await?
            };
            #[cfg(windows)]
            let (descriptor, peer, _) = discovery.await?;
            let runtime = descriptor.runtime.clone();
            let (existing, revision, next_revision) = {
                let mut state = mode.lock(inner)?;
                if publish_view {
                    // 只有正式发布路径才做缓存回收；纯只读（send-info / 重选预览）
                    // 不得改写全局源表。
                    state.windows_sources.retain(|_, slot| {
                        slot.pump.is_some() || slot.last_view.elapsed() < Duration::from_secs(120)
                    });
                }
                let slot = state.windows_sources.get(&runtime);
                // 过期槽位在只读路径只算「未命中」，不主动移除（后续正式发布时
                // 再按同一判据回收），保证预览前后 windows_sources 零变化。
                let current = slot.filter(|slot| {
                    slot.pump.is_some() || slot.last_view.elapsed() < Duration::from_secs(120)
                });
                let existing = current
                    .filter(|slot| {
                        !slot.source.client.is_invalidated()
                            && slot.source.client.verified_peer() == Some(peer)
                            && same_service_descriptor(&slot.source.descriptor, &descriptor)
                    })
                    .map(|slot| Arc::clone(&slot.source));
                (
                    existing,
                    slot.map_or(0, |slot| slot.revision),
                    // 纯只读路径不能 install：作用域 revision 取「若随后正式发布
                    // 将分配的下一个值」，与确认后的 `/view` 令牌保持同源。
                    state.windows_source_revision.wrapping_add(1),
                )
            };
            let (source, revision) = if let Some(existing) = existing {
                (existing, revision)
            } else {
                let client = Arc::new(NativeClient::new_windows_at(descriptor.clone(), peer)?);
                let openapi = client
                    .read_json(OPENAPI_PATH, &[])
                    .await
                    .inspect_err(on_native_error)?;
                // `Source` 只缓存**与窗口无关的契约事实**。逐窗写准入必须按当前
                // 选中窗口 + 本次即时证据计算（`windows_window_capabilities`）；
                // 把某扇窗的 Hub 结论写回共享来源，会让同服务后处理的窗口继承前
                // 一窗口的展示/执行能力（同服务多窗顺序依赖）。
                let op_contract =
                    crate::services::opencode_native::contract::operation::evaluate_operation_contract(
                        &openapi,
                    );
                let peer_match =
                    inner.windows_window_peer_match(&session.id, &window, tui_creation, peer);
                if peer_match != Some(true)
                    || !inner.windows_descriptor_current(&descriptor, window.pid, Some(peer))
                {
                    #[cfg(target_os = "macos")]
                    if let (Some(false), Some((anchor, _))) = (peer_match, previous) {
                        anchor.retire(inner);
                    }
                    return Err(windows_target_unverified());
                }
                let source = Arc::new(Source {
                    descriptor,
                    client,
                    capabilities: op_contract.operations,
                    forms_readable: op_contract.forms_readable,
                    permissions_readable: op_contract.permissions_readable,
                    contract_attachments: op_contract.attachments,
                    contract_steer: op_contract.steer,
                    contract_sha256: super::super::client::contract_sha256(&openapi),
                });
                if publish_view {
                    if mode == WindowsReadMode::Files {
                        inner.install_windows_source_checked(
                            source,
                            epoch,
                            Some(revision),
                            None,
                            mode,
                        )?
                    } else {
                        inner.install_windows_source(source, epoch, Some(revision))?
                    }
                } else {
                    // send-info / 重选预览：用局部临时来源完成本次只读探测与绑定
                    // 计算，绝不安装到全局源表、不递增 revision。
                    (source, next_revision)
                }
            };
            (source, revision, peer, None, None)
        };
        let runtime = source.descriptor.runtime.clone();
        #[cfg(target_os = "macos")]
        let anchor = match &pinned_scope {
            Some((_, _, original, published)) => ScopeReadAnchor {
                creation: None,
                key: key.clone(),
                original: Some(Arc::clone(original)),
                epoch,
                observation: *published,
            },
            None => ScopeReadAnchor::capture_current(
                &*mode.lock(inner)?,
                &key,
                &runtime,
                epoch,
                observation,
            ),
        };
        let default_scope = || window_source_scope(&key, tui_creation, peer.creation, revision);
        // 实测 TUI 路由只带会话 ID 时，目录取已核验接收服务的正式记录。
        // 仅显式选窗可走此分支，且共用刷新会再次核对 ID 和精确目录。
        let mut scoped = session.clone();
        let scope = if let Some((scope, location, ..)) = &pinned_scope {
            scoped.project_path = location.clone();
            scope.clone()
        } else {
            if scoped.project_path.is_empty() && identity.is_some() {
                let path = format!("/api/session/{}", segment(&session.id)?);
                let native = source
                    .client
                    .read_json(&path, &[])
                    .await
                    .inspect_err(on_native_error)?;
                scoped.project_path = windows_native_directory(&native)
                    // 会话绑定目录缺失 = 阶段 (a)：整包拒绝，不给正文。
                    .ok_or_else(
                        crate::services::opencode_native::projection::session_binding_mismatch_for_children,
                    )?
                    .to_owned();
            }
            default_scope()
        };
        inner.windows_read_device_current_nowait(device)?;
        let raw = match inner
            .refresh_raw_from_source_checked(
                &scoped,
                pinned_target.as_ref(),
                Arc::clone(&source),
                Some(&scope),
                |_root, _changed| {
                    #[cfg(target_os = "macos")]
                    if _changed || pinned_target.is_some() {
                        anchor.observe_location(inner, _root, &scoped.project_path, _changed);
                    }
                    Ok(())
                },
            )
            .await
        {
            Ok(raw) => raw,
            Err(error) => {
                on_native_error(&error);
                #[cfg(target_os = "macos")]
                anchor.peer_current(inner, &window, tui_creation, peer);
                if source.client.is_invalidated() && device.is_none() {
                    inner.release_windows_source(&runtime, &source.client, epoch);
                }
                return Err(error);
            }
        };
        #[cfg(target_os = "macos")]
        let peer_current = anchor.peer_current(inner, &window, tui_creation, peer);
        #[cfg(windows)]
        let peer_current = inner.windows_window_observed(&session.id, &window, tui_creation, peer);
        if expected_binding.is_some_and(|expected| expected != raw.binding_token) {
            // expected 已逐字匹配原槽，实际读仍是同一连接、同一 SID 和位置。
            // token 在这个上下文变化只能来自原生项目证据，客户端自报错误 token 到不了这里。
            #[cfg(target_os = "macos")]
            if peer_current
                && inner.windows_descriptor_current(&source.descriptor, window.pid, Some(peer))
            {
                anchor.retire(inner);
            }
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "the fixed native target changed",
            ));
        }
        if !peer_current {
            return Err(windows_target_unverified());
        }
        // 只读取证在**已成功的同一次投影**之后计算：只读预检读取实际接收连接的
        // OpenAPI 与桥会话确认，不消费任何写计划、不以写表非空或 worker ready
        // 为前提。任何互证事实在读取期间变化都返回 None（不返回“已证”）。
        let target = raw.target.clone();
        let checked = self
            .windows_admission_evidence_with_capabilities_checked(
                &scoped,
                &window,
                tui_creation,
                &source,
                peer,
                &target,
                raw.native_project_id.as_deref(),
                observation,
                #[cfg(target_os = "macos")]
                &anchor,
                device.is_some(),
            )
            .await;
        #[cfg(target_os = "macos")]
        if checked.is_err() {
            anchor.peer_current(inner, &window, tui_creation, peer);
        }
        let (checked, contract_failed) = match checked {
            Ok(checked) => (checked, false),
            Err(error) if error.code == codes::OC_CONTRACT_MISSING => (None, true),
            Err(error) => return Err(error),
        };
        let (
            admission_evidence,
            fresh_contract,
            local_queue_admission,
            promote_inbox_ownership_admitted,
            proxy_exempted,
            membership,
            proof,
            retract_receipt,
        ) = checked
            .map(
                |(
                    evidence,
                    contract,
                    local,
                    promote_ok,
                    proxy_exempted,
                    membership,
                    proof,
                    receipt,
                )| {
                    (
                        Some(evidence),
                        Some(contract),
                        Some(local),
                        promote_ok,
                        proxy_exempted,
                        membership,
                        proof,
                        receipt,
                    )
                },
            )
            .unwrap_or_else(|| {
                (
                    None,
                    None,
                    None,
                    false,
                    false,
                    WindowScope {
                        #[cfg(target_os = "macos")]
                        directory: target.directory.clone(),
                        observation,
                        revision: String::new(),
                        participation: WindowParticipation::Unresolved,
                    },
                    None,
                    false,
                )
            });
        let shared = admission_evidence.is_some() && membership.restricted();
        let proof = proof.map(Arc::new);

        // 同一服务可热更新契约。旧槽上的列表和能力不得沿用到新修订。
        let raw = match (&fresh_contract, &admission_evidence) {
            (Some(contract), Some(evidence)) if raw.contract_sha256 != evidence.contract_sha256 => {
                let current = source.with_contract(contract, evidence.contract_sha256.clone());
                let refreshed = inner
                    .refresh_raw_from_source_checked(
                        &scoped,
                        Some(&target),
                        current,
                        Some(&scope),
                        |_root, _changed| {
                            #[cfg(target_os = "macos")]
                            anchor.observe_location(inner, _root, &scoped.project_path, _changed);
                            Ok(())
                        },
                    )
                    .await
                    .inspect_err(on_native_error)?;
                let peer_match =
                    inner.windows_window_peer_match(&session.id, &window, tui_creation, peer);
                let current = peer_match == Some(true)
                    && inner.windows_descriptor_current(&source.descriptor, window.pid, Some(peer));
                let project_changed = refreshed.native_project_id != raw.native_project_id;
                #[cfg(target_os = "macos")]
                if peer_match == Some(false) || (project_changed && current) {
                    anchor.retire(inner);
                }
                if refreshed.binding_token != raw.binding_token || project_changed || !current {
                    return Err(source_changed());
                }
                refreshed
            }
            _ => raw,
        };
        // 不持有数据库或投影锁核验 pin，避免与停止/重载的锁序相交。
        let verify_publication = || -> Result<(), NativeError> {
            if !membership.current(self, &target.session_id) {
                return Err(read_busy());
            }
            if let Some(proof) = &proof {
                if !proof.current(self, &target)?
                    || (admission_evidence
                        .as_ref()
                        .is_some_and(|ev| ev.generation_ready)
                        && self.windows_bound_ready() != Some(proof.listener))
                {
                    return Err(read_busy());
                }
            }
            Ok(())
        };
        self.record_proxy_exempted(&session.id, identity, proxy_exempted);
        // 只读路由裁决（Current/Invalid/Busy）：可写 = 摘要在场且本代 ready、
        // 桥已确认、Send 逐操作放行，且既有逐窗路由（若有）与当前已核验目标全等；
        // 首次发送前无行 = 可首发、version 诚实为 None。Busy 只继承同身份上次
        // 已验证结论，不冒充换代、不触发重投。
        let route_identity = WindowsViewRouteIdentity::new(
            &session.id,
            &window,
            tui_creation,
            &target,
            peer,
            &scoped.project_path,
            raw.native_project_id.as_deref(),
        );
        let adjudication = self.windows_view_route_status(
            &runtime,
            route_identity.as_ref(),
            admission_evidence.as_ref(),
        );
        let route_busy = matches!(&adjudication, WindowsRouteAdjudication::Busy(_));
        let route_current = matches!(&adjudication, WindowsRouteAdjudication::Current(_));
        let mut route_status = match adjudication {
            WindowsRouteAdjudication::Current(status) => status,
            WindowsRouteAdjudication::Invalid(status) => {
                if publish_view {
                    // 明确不符：清掉同身份旧结论，不让旧窗可写展示留给新身份。
                    self.forget_windows_view_route(&runtime, route_identity.as_ref());
                }
                // 纯只读路径（send-info / 重选预览）不得清除正在工作的 `/view`
                // 路由记忆：读失败或候选不符只是本次不发布，不是换代。
                status
            }
            // Busy 携带的已是「同身份上次已验证」或失败关闭的受控状态。
            WindowsRouteAdjudication::Busy(status) => status,
        };
        if contract_failed {
            route_status.contract_fetch_failed = true;
            route_status.reason = Some(codes::OC_CONTRACT_MISSING);
            route_status.binding_required = true;
            route_status.writable = false;
            route_status.blocked = true;
        }
        verify_publication()?;
        if shared {
            route_status.reason = Some(codes::OC_WINDOW_SCOPE_SHARED);
            route_status.writable = false;
            route_status.blocked = true;
        }
        // 发送受阻不影响已核验的归属或独立操作。预检与发布都不能把未知当空表。
        if route_status.writable && (raw.pending_unavailable.is_some() || !raw.pending.is_empty()) {
            route_status.writable = false;
            route_status.blocked = true;
            route_status.reason = Some(
                if raw.pending_unavailable.as_deref() == Some(codes::OC_CONTRACT_MISSING) {
                    codes::OC_CONTRACT_MISSING
                } else {
                    super::super::actions::action_codes::STATE
                },
            );
        }
        let inbox_verified = route_current
            && !route_status.binding_required
            && raw.inbox_unavailable.is_none()
            && !raw.binding_token.is_empty();
        if !publish_view {
            // send-info 取证 / 重选预览到此为止：不发布投影、不写窗口证据/订阅、
            // 不登记本地队列凭据。只把本次投影目标与令牌（含实际作用域串）交还。
            let facts = WindowsReadonlyFacts {
                review_inbox: if route_busy {
                    Err(read_busy())
                } else if inbox_verified {
                    Ok(raw.inbox)
                } else {
                    Err(windows_target_unverified())
                },
                binding_token: raw.binding_token.clone(),
                target: raw.target.clone(),
                project_id: raw.native_project_id.clone(),
                location: raw.session.project_path.clone(),
            };
            let scoped_binding =
                window_scoped_binding(&scope, &facts.location, facts.project_id.as_deref());
            return Ok(WindowsReadonlyCore {
                view: None,
                facts: Some(facts),
                scoped_binding: Some(scoped_binding),
                evidence: admission_evidence,
                route_status,
            });
        }
        // 能力作用域 = 当前选中窗口 + 本次即时证据：契约事实来自共享 `Source`，
        // 逐窗写准入只叠加到本次发布的快照，不回写服务级来源（消除同服务多窗
        // 顺序依赖；证据缺失时写能力失败关闭）。
        let mut raw = raw;
        if let Some(ref contract) = fresh_contract {
            raw.contract_attachments = contract.attachments;
            raw.contract_steer = contract.steer;
        }
        raw.local_queue_admission = local_queue_admission;
        let contract_capabilities = fresh_contract
            .as_ref()
            .map_or(&raw.capabilities, |contract| &contract.operations);
        raw.capabilities = windows_window_capabilities(
            contract_capabilities,
            admission_evidence.as_ref(),
            promote_inbox_ownership_admitted,
            shared,
        );
        let project_id = raw.native_project_id.clone();
        // 与路由裁决同一身份来源：队列凭据的窗口身份直接复用本次 RouteKey。
        let window_identity = route_identity
            .as_ref()
            .map(|identity| identity.route.window_identity.clone());
        // `binding_required` 必须与**公共归属**同源，而不是与 Send 可写同源：
        // 某窗只缺 Send 准入时（`route_status.writable == false`）仍不得把发布
        // 的写能力整表降为 allowed=false——审批/答题/停止/模式由
        // `windows_window_capabilities` 按各自登记独立放行/关闭；只有公共归属
        // 未证（或逐窗路由不符）才要求绑定。
        let binding_required = route_status.binding_required;
        #[cfg(target_os = "macos")]
        let previous = (|| {
            use super::super::actions::upstream_queue::{self, History};
            if source.descriptor.explicit
                || !route_current
                || !route_status.writable
                || binding_required
                || !raw.pending.is_empty()
                || raw.pending_unavailable.is_some()
                || !raw.permissions_trusted
                || !raw.runtime_state.starts_with("idle")
                || raw.native_idle.is_none()
            {
                return None;
            }
            let upstream = upstream_queue::upstream_key(
                &raw.target,
                peer.creation,
                raw.native_project_id.as_deref()?,
                raw.native_directory.as_deref()?,
            )
            .ok()?;
            let history = History {
                target: &raw.target,
                upstream,
                device: device?,
                records: &raw.records,
                complete: raw.complete,
                binding: &raw.binding_token,
                contract: &raw.contract_sha256,
                members: &membership.revision,
            };
            Some(upstream_queue::preview(
                self,
                history,
                raw.native_busy,
                raw.native_idle,
            ))
        })();
        #[cfg(target_os = "macos")]
        let initial = raw.initial_mode.take();
        let read_evidence = ReadEvidence {
            #[cfg(target_os = "macos")]
            shared_proof: proof.as_ref().filter(|_| membership.shared()).cloned(),
            membership: membership.clone(),
            window: window.clone(),
            creation: tui_creation,
            peer,
            scope,
            location: scoped.project_path.clone(),
            project_id: project_id.clone(),
            window_identity: window_identity.clone(),
            published_at: std::time::Instant::now(),
        };
        let mut view = inner.commit_windows_for_device(
            &runtime,
            &key,
            revision,
            Arc::new(HubInner::snapshot_from_raw(raw)),
            epoch,
            false,
            binding_required,
            WindowPublication::View {
                device,
                verify: &verify_publication,
            },
            Some(read_evidence.clone()),
        )?;
        verify_publication()?;
        let cap_input = super::super::types::CapabilityRevisionInput {
            platform: platform_target::platform_word(),
            window_binding: &membership.binding(format!(
                "{}:{}:{}:{}",
                window_identity.as_deref().unwrap_or_default(),
                window.pid,
                tui_creation,
                window.boot.as_deref().unwrap_or_default()
            )),
            device_id: device.unwrap_or_default(),
            listener_generation: self.http_bound_token(),
            service_id: &target.runtime.service_id,
            service_pid: target.runtime.pid,
            service_started_at_ms: target.runtime.started_at_ms,
            service_creation: peer.creation,
            project_id: project_id.as_deref().unwrap_or_default(),
            directory: &scoped.project_path,
            route_version: route_status.version,
            tui_sha256: admission_evidence
                .as_ref()
                .and_then(|e| e.tui_sha256.as_deref())
                .unwrap_or_default(),
            service_sha256: admission_evidence
                .as_ref()
                .and_then(|e| e.service_sha256.as_deref())
                .unwrap_or_default(),
            contract_sha256: admission_evidence
                .as_ref()
                .map(|e| e.contract_sha256.as_str())
                .unwrap_or_default(),
            rule_revision: super::super::types::ADMISSION_RULE_REVISION,
        };
        view.capability_revision =
            Some(super::super::types::compute_capability_revision(&cap_input));
        #[cfg(target_os = "macos")]
        if let Some(initial) = initial {
            view.initial_mode_only = Some(true);
            if let Some(decision) = view
                .operation_decisions
                .get_mut("rebind_outbox")
                .filter(|d| d.allowed)
            {
                decision.allowed = false;
                decision.reason_code = Some(codes::OC_GATE_SEMANTICS_UNPROVEN.to_owned());
            }
            view.capability_revision = view
                .capability_revision
                .map(|cap| initial_mode::revision(cap, Some(&initial)));
        }
        #[cfg(target_os = "macos")]
        if let Some(previous) = previous {
            view.previous_dispatch_revision = previous.revision;
            view.previous_dispatch_reason = previous.reason;
        }
        if let Some(device_id) = device {
            self.decorate_retracts(
                &mut view,
                device_id,
                &target,
                inbox_verified,
                retract_receipt,
            )?;
            self.record_observed_revisions(device_id, &view);
        }
        // 发布成功才登记「同身份已验证裁决」；commit 失败/Busy 不登记。
        if route_current {
            if let Some(identity) = route_identity.as_ref() {
                self.remember_windows_view_route(&runtime, identity, &route_status);
            }
        }
        // 用同一次发布的代际、客户端和证据构造凭据，不能按相同 token 事后重选来源。
        let pin = WindowsReadSubscription {
            runtime,
            key,
            revision,
            epoch,
            source,
            binding: view.binding_token.clone(),
            evidence: read_evidence,
        };
        Ok(WindowsReadonlyCore {
            view: Some((view, pin)),
            facts: None,
            scoped_binding: None,
            evidence: admission_evidence,
            route_status,
        })
    }

    /// `/view` 与 send-info 共用的只读路由裁决（单一判据源）。
    ///
    /// 三态区分**Current**（读到明确事实：行匹配或明确无行）、**Invalid**（明确
    /// 不符：换窗/换代/非 active/版本非法）与 **Busy**（读不到：连接锁忙/数据库
    /// 暂不可用）。Busy 只保留同身份的历史路由关联，本次公共门和操作门仍须独立核实。
    /// 无缓存时如实返回 `OC_READ_BUSY` 并失败关闭。绝不建行或触发重投。
    #[allow(clippy::too_many_arguments)]
    fn windows_view_route_status(
        &self,
        runtime: &RuntimeKey,
        identity: Option<&WindowsViewRouteIdentity>,
        evidence: Option<&WindowsAdmissionEvidence>,
    ) -> WindowsRouteAdjudication {
        // 公共归属：本次即时证据在场、本代消费者 ready、桥会话已确认、连接/
        // 代际互证成立。它只回答「手机能否信任本窗的逐操作证据」，**不含**任何
        // 逐操作（尤其 Send）的准入结论。
        let ownership_verified = evidence.is_some_and(|evidence| {
            evidence.generation_ready
                && evidence.bridge == "confirmed"
                && evidence.ownership == "verified"
        });
        // Send 契约支持度：缺失时返回契约原因码，而不是误报归属未证。
        let send_contract_supported = evidence.is_some_and(|evidence| {
            evidence.operations.iter().any(|operation| {
                operation.operation == NativeOperationId::Send.as_str()
                    && operation.contract_supported
            })
        });
        let send_blocked_reason = if !send_contract_supported && ownership_verified {
            codes::OC_CONTRACT_MISSING
        } else {
            codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED
        };
        // Send 准入：只描述纯文本 Queue Send 这一个操作。缺失时不得连带关闭
        // 审批/答题/停止/模式等独立获准的逐操作能力。
        let send_admitted = evidence.is_some_and(|evidence| {
            evidence.operations.iter().any(|operation| {
                operation.operation == NativeOperationId::Send.as_str() && operation.allowed
            })
        });
        // `writable` 语义保持不变：仍是「纯文本 Send 现在可写」的旧判据。
        let writable_now = ownership_verified && send_admitted;
        let blocked = |reason: &'static str, version: Option<i64>| WindowsViewRouteStatus {
            contract_fetch_failed: false,
            writable: false,
            reason: Some(reason),
            version,
            blocked: true,
            // 公共归属未证（或逐窗路由不符）：先要求绑定/重选，此时不能信任
            // 任何逐操作证据，整表关闭。
            binding_required: true,
        };
        // 公共归属已证、个别操作（含 Send）未准入或契约缺失：如实不可写，但
        // **不要求**重新绑定；写入口须按能力表逐项判定，不得整表禁用。
        let blocked_owned = |version: Option<i64>| WindowsViewRouteStatus {
            contract_fetch_failed: false,
            writable: false,
            reason: Some(send_blocked_reason),
            version,
            blocked: true,
            binding_required: false,
        };
        let writable = |version: Option<i64>| WindowsViewRouteStatus {
            contract_fetch_failed: false,
            writable: true,
            reason: None,
            version,
            blocked: false,
            binding_required: false,
        };
        let Some(identity) = identity else {
            // 身份不完整（缺 project_id/boot/创建代际）是确定拒绝，不是 Busy。
            return WindowsRouteAdjudication::Invalid(blocked(
                codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                None,
            ));
        };
        let row = match self.store().try_with(|conn| {
            crate::database::dao::opencode_windows_window_routes::get_window_route(
                conn,
                &identity.route,
            )
        }) {
            Some(Ok(Some(row))) => row,
            // 明确无行：首次发送前可写（version 诚实为 None），或未准入时受控阻断。
            Some(Ok(None)) => {
                return WindowsRouteAdjudication::Current(if writable_now {
                    writable(None)
                } else if ownership_verified {
                    blocked_owned(None)
                } else {
                    blocked(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED, None)
                });
            }
            // 锁忙/读错 ≠ 无行 ≠ 不符：三态中的 Busy，只继承同身份已验证结论。
            _ => {
                // 旧的 Send 不可用并不代表当时整表已关闭。每次都要重验公共门，
                // 同时不能借旧的 Send 资格覆盖本次单操作拒绝。
                let current = match self.windows_last_verified_view_route(runtime, identity) {
                    Some(previous) if !previous.binding_required && !ownership_verified => {
                        blocked(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED, previous.version)
                    }
                    Some(previous) if previous.writable && !send_admitted => {
                        blocked_owned(previous.version)
                    }
                    Some(previous) => previous,
                    None => blocked(codes::OC_READ_BUSY, None),
                };
                return WindowsRouteAdjudication::Busy(current);
            }
        };
        // 有行：必须与当前已核验目标逐字段全等且 active/版本>0，否则是换窗/换代
        // 阻断（不能把旧行当成可写依据，也不能在没有行的情况下补造身份）。
        let candidate = &row.candidate;
        let service_creation = i64::try_from(identity.service_creation).ok();
        let matches = row.key == identity.route
            && row.route_version > 0
            && candidate.route_state == "active"
            && candidate.window_started_at_ms == identity.window_started_at_ms
            && candidate.service_id == identity.target.runtime.service_id
            && candidate.runtime_pid == i64::from(identity.target.runtime.pid)
            && candidate.runtime_started_at_ms == identity.target.runtime.started_at_ms
            && service_creation == Some(candidate.service_creation)
            && candidate.normalized_address == identity.service_address.to_string()
            && std::path::Path::new(&candidate.directory) == identity.target.directory
            && candidate.location == identity.location
            && candidate.project_id.as_deref() == Some(identity.project_id.as_str());
        if !matches {
            return WindowsRouteAdjudication::Invalid(blocked(
                codes::OC_ROUTE_WINDOW_MISMATCH,
                None,
            ));
        }
        WindowsRouteAdjudication::Current(if writable_now {
            writable(Some(row.route_version))
        } else if ownership_verified {
            blocked_owned(Some(row.route_version))
        } else {
            blocked(
                codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                Some(row.route_version),
            )
        })
    }

    /// Busy 时取回同身份上次已验证的 `/view` 路由裁决（只读展示用，不是写授权）。
    fn windows_last_verified_view_route(
        &self,
        runtime: &RuntimeKey,
        identity: &WindowsViewRouteIdentity,
    ) -> Option<WindowsViewRouteStatus> {
        let state = self.inner.try_state_lock().ok()?;
        state
            .windows_sources
            .get(runtime)?
            .last_verified_view_route
            .as_ref()
            .filter(|(cached, _)| cached == identity)
            .map(|(_, status)| status.clone())
    }

    /// 发布成功后登记本次已验证裁决；锁忙则放弃登记（下次 Busy 只能失败关闭）。
    fn remember_windows_view_route(
        &self,
        runtime: &RuntimeKey,
        identity: &WindowsViewRouteIdentity,
        status: &WindowsViewRouteStatus,
    ) {
        let Ok(mut state) = self.inner.try_state_lock() else {
            return;
        };
        if let Some(slot) = state.windows_sources.get_mut(runtime) {
            slot.last_verified_view_route = Some((identity.clone(), status.clone()));
        }
    }

    /// 明确不符后清除旧结论：只清与本次身份相同的缓存，绝不把旧窗的可写展示
    /// 留给新身份。
    fn forget_windows_view_route(
        &self,
        runtime: &RuntimeKey,
        identity: Option<&WindowsViewRouteIdentity>,
    ) {
        let Ok(mut state) = self.inner.try_state_lock() else {
            return;
        };
        if let Some(slot) = state.windows_sources.get_mut(runtime) {
            let matches = match identity {
                Some(identity) => slot
                    .last_verified_view_route
                    .as_ref()
                    .is_some_and(|(cached, _)| cached == identity),
                None => true,
            };
            if matches {
                slot.last_verified_view_route = None;
            }
        }
    }

    /// Windows 只读取证摘要（脱敏）：形态、拓扑、TUI/服务完整 SHA-256、规范化
    /// 契约摘要、逐操作支持及桥/归属预检状态。**不是写授权**，也不返回地址、路径、
    /// PID、口令或令牌。
    ///
    /// 取证范围：选中原窗唯一、TUI 活连接反向元组与已证服务一致、实际接收服务
    /// `/api/info` 与会话范围由同一次只读投影核对、双方创建代际在读取前后一致。
    /// 正式安装的桥存在时做一次**不写业务**的会话确认（`confirm_session`）。
    #[allow(clippy::too_many_arguments)]
    async fn windows_admission_evidence_with_capabilities_checked(
        &self,
        session: &Session,
        window: &super::super::binding_gate::LockedWindow,
        tui_creation: u64,
        source: &Arc<Source>,
        peer: VerifiedPeer,
        target: &NativeTarget,
        project: Option<&str>,
        observation: u128,
        #[cfg(target_os = "macos")] anchor: &ScopeReadAnchor,
        reject_busy: bool,
    ) -> Result<
        Option<(
            WindowsAdmissionEvidence,
            crate::services::opencode_native::contract::operation::OperationContract,
            super::LocalQueueAdmission,
            bool,
            bool,
            WindowScope,
            Option<ReadBridgeProof>,
            bool,
        )>,
        NativeError,
    > {
        // 仅原生测试可开。记录固定阶段词、时间与观察年龄，不打印 PID、路径、令牌或正文。
        #[cfg(all(test, target_os = "macos"))]
        let trace = {
            let start = std::time::Instant::now();
            move |phase: &str| {
                if std::env::var_os("TUVIS_TEST_SCOPE_CLOCK").is_some() {
                    use crate::monitor::opencode_observation::observation_for_pid_for_tests;
                    let age_ms = observation_for_pid_for_tests(window.pid).map(|o| {
                        chrono::Utc::now()
                            .timestamp_millis()
                            .saturating_sub(o.observed_at_ms)
                    });
                    eprintln!(
                        "MAC_SCOPE phase={phase} elapsed_ms={} observation_age_ms={age_ms:?}",
                        start.elapsed().as_millis()
                    );
                }
            }
        };
        macro_rules! stage {
            ($phase:expr) => {{
                #[cfg(all(test, target_os = "macos"))]
                trace($phase);
            }};
        }
        stage!("admission_start");
        // 只对明确选中且身份唯一的原窗出摘要，同 SID 其它窗不能代签。
        let opened = self.windows_opened_sessions(Some(&session.id));
        if selected_window_identity(&opened, Some((window, tui_creation))).is_err() {
            stage!("selected_window_pre_missing");
            return Ok(None);
        }
        // TUI 活连接必须仍指向同一个实际接收方（内核 TCP 反向元组，含本机代理安全豁免）。
        let proxy_exempted = match platform_target::established_service_peer_detailed(
            window.pid,
            Some((peer.address, peer.pid)),
            None,
        ) {
            platform_target::PeerSelectionOutcome::Unique {
                peer: selected,
                proxy_exempted,
            } if selected.endpoint == peer.address && selected.pid == peer.pid => proxy_exempted,
            #[cfg(target_os = "macos")]
            platform_target::PeerSelectionOutcome::Unique { peer: selected, .. } => {
                if platform_target::process_creation(window.pid) == Some(tui_creation)
                    && platform_target::process_creation(selected.pid).is_some()
                {
                    anchor.retire(&self.inner);
                }
                return Ok(None);
            }
            #[cfg(all(test, target_os = "macos"))]
            platform_target::PeerSelectionOutcome::Rejected(reason) => {
                stage!(platform_target::peer_reject_reason_word(reason));
                return Ok(None);
            }
            #[cfg(not(all(test, target_os = "macos")))]
            _ => return Ok(None),
        };
        // 原生范围已由调用方同一次投影的 binding_scope 核对（会话 ID + 归一目录）；
        // 这里只再确认返回的目标仍是本次会话，避免把别的会话事实写进摘要。
        if target.session_id != session.id {
            stage!("session_id_mismatch");
            return Ok(None);
        }
        let listener = self.http_bound_token();
        let runtime_before = self.bridge_runtime();
        let openapi = source
            .client
            .read_json(OPENAPI_PATH, &[])
            .await
            .map_err(|_| {
                NativeError::new(codes::OC_CONTRACT_MISSING, "current contract fetch failed")
            })?;
        let op_contract =
            crate::services::opencode_native::contract::operation::evaluate_operation_contract(
                &openapi,
            );
        let capabilities = &op_contract.operations;
        stage!("before_binary_fingerprints");
        let hub = self.windows_hub_scope(
            &session.id,
            window,
            tui_creation,
            &source.descriptor,
            peer,
            &openapi,
            self.windows_bound_ready().is_some(),
        );
        stage!("after_binary_fingerprints");
        // 桥归属取证不以写表非空/worker ready 为前提：桥存在就做只读会话确认；
        // 不在或确认失败只降级桥状态，不伪造“已证”。失败原因只透出稳定 code。
        let mut confirmation = None;
        let (mut bridge, mut bridge_reason) = match runtime_before.as_ref() {
            None => ("absent", None),
            Some(runtime) => {
                // I3：按目标 `(pid, creation)` 精确核验桥状态，多服务并存时不因聚合 attested 退回 false。
                match checked_bridge_read(|| platform_target::bridge_peer_status(runtime, peer))
                    .ok_or_else(read_busy)?
                {
                    PeerBridgeStatus::V1UpgradeRequired => {
                        ("failed", Some("bridge_v1_upgrade_required".to_owned()))
                    }
                    _ => match checked_bridge_confirmation(
                        platform_target::bridge_confirm_session_for_pin(
                            runtime,
                            peer,
                            &target.session_id,
                            &target.directory,
                        ),
                    )
                    .await
                    .ok_or_else(read_busy)?
                    {
                        Ok(pin)
                            if checked_bridge_read(|| {
                                runtime.confirmation_matches(
                                    &pin,
                                    &target.session_id,
                                    &target.directory,
                                )
                            })
                            .ok_or_else(read_busy)? =>
                        {
                            confirmation = Some(pin);
                            ("confirmed", None)
                        }
                        // 确认本身成立但 pin 已失效（peer 换代/撤销/停机），归为 peer_changed。
                        Ok(_) => {
                            let reason = BridgeConfirmError::PeerChanged.code();
                            log::warn!("OpenCode 桥归属只读预检失效: code={reason}");
                            ("failed", Some(reason.to_owned()))
                        }
                        Err(error) => {
                            // 日志只输出 code：不含路径、PID、令牌或会话内容。
                            log::warn!("OpenCode 桥归属只读预检失败: code={}", error.code());
                            ("failed", Some(error.code().to_owned()))
                        }
                    },
                }
            }
        };
        // 终验：读取与桥确认期间任一互证事实变化，本次摘要不成立。
        // 取证期间选中窗口身份必须仍然唯一。
        stage!("after_bridge");
        let (opened_after, unresolved) = self
            .inner
            .observation
            .windows_write_set_checked(&self.inner.input.home, &session.id)
            .ok_or_else(read_busy)?;
        if selected_window_identity(&opened_after, Some((window, tui_creation))).is_err() {
            stage!("selected_window_post_missing");
            return Ok(None);
        }
        match self
            .inner
            .windows_window_peer_match(&session.id, window, tui_creation, peer)
        {
            Some(true) => {}
            Some(false) => {
                #[cfg(target_os = "macos")]
                anchor.retire(&self.inner);
                stage!("peer_changed");
                return Ok(None);
            }
            None => {
                stage!("peer_post_unresolved");
                return Ok(None);
            }
        }
        if !self
            .inner
            .windows_descriptor_current(&source.descriptor, window.pid, Some(peer))
        {
            stage!("descriptor_changed");
            return Ok(None);
        }
        let shared = match verify_window_write_scope(
            Some(&opened_after),
            &session.id,
            window,
            tui_creation,
            &session.project_path,
            target.runtime == source.descriptor.runtime
                && peer.pid == target.runtime.pid
                && source.client.verified_peer() == Some(peer),
        ) {
            Ok(()) => unresolved,
            Err(error) if error.code == codes::OC_WINDOW_SCOPE_SHARED => true,
            Err(_) => {
                stage!("write_scope_unverified");
                return Ok(None);
            }
        };
        stage!("evidence_ready");
        // 非阻塞、同批一致地查询持久撤销表（单次 try_lock，绝不在 GET/SSE 中阻塞等待 DeviceStore）。
        let revocation_batch = self.try_check_windows_revocations_batch(&hub);
        if reject_busy && matches!(revocation_batch, RevocationBatchState::Busy) {
            return Err(NativeError::new(
                codes::OC_READ_BUSY,
                "native read publication is busy",
            ));
        }
        let is_not_revoked = |operation: NativeOperationId| -> bool {
            matches!(
                &revocation_batch,
                RevocationBatchState::Loaded(snapshot) if snapshot.hit_for(operation.as_str()).is_none()
            )
        };
        let checked = ReadBridgeProof {
            listener,
            runtime: runtime_before,
            pin: confirmation,
        };
        let proof = if checked.current(self, target)? {
            Some(checked)
        } else {
            bridge = if self
                .bridge_runtime()
                .is_none_or(|runtime| runtime.is_stopped())
            {
                "absent"
            } else {
                "unknown"
            };
            bridge_reason = None;
            None
        };
        let participation = if !shared {
            WindowParticipation::Single
        } else {
            #[cfg(target_os = "macos")]
            let verified = !unresolved
                && !source.descriptor.explicit
                && project.is_some_and(|value| !value.trim().is_empty())
                && proof
                    .as_ref()
                    .map(|pin| pin.current(self, target))
                    .transpose()?
                    .unwrap_or(false)
                && proof.as_ref().is_some_and(|pin| {
                    pin.verifies_managed_members(
                        self,
                        target,
                        &session.project_path,
                        &opened_after,
                        peer,
                    ) == Some(true)
                })
                && self.inner.windows_descriptor_current(
                    &source.descriptor,
                    window.pid,
                    Some(peer),
                );
            #[cfg(windows)]
            let verified = false;
            if verified {
                WindowParticipation::VerifiedManaged {
                    members: opened_after.len(),
                }
            } else {
                WindowParticipation::Unresolved
            }
        };
        // 仅比较不含变更序号的原生事实，避免把自身上次推进当作新变化。
        // 未证时所有窗口采用同一失证标记，不能因选中另一端而反复推进。
        #[cfg(target_os = "macos")]
        let observation = {
            let witness = if participation != WindowParticipation::Unresolved
                && proof.as_ref().is_some_and(|checked| checked.pin.is_some())
                && project.is_some_and(|v| !v.trim().is_empty())
            {
                WindowScope::freeze(
                    0,
                    participation,
                    &opened_after,
                    target,
                    peer,
                    project,
                    &session.project_path,
                )
                .revision
            } else {
                String::new()
            };
            self.inner
                .observation
                .record_native_scope(&session.id, observation, witness)
                .ok_or_else(read_busy)?
        };
        let membership = WindowScope::freeze(
            observation,
            participation,
            &opened_after,
            target,
            peer,
            project,
            &session.project_path,
        );
        if !membership.current(self, &session.id) {
            return Err(read_busy());
        }
        let ready_now = self.windows_bound_ready() == Some(listener);
        let mut promote_inbox_ownership_admitted = false;
        let operations: Vec<WindowsAdmissionOperation> = NativeOperationId::ALL
            .iter()
            .map(|&operation| {
                let contract_supported = capabilities
                    .get(&operation)
                    .is_some_and(|capability| capability.allowed);
                let read_only = matches!(
                    operation,
                    NativeOperationId::ReadMessages
                        | NativeOperationId::ReadAgents
                        | NativeOperationId::ReadInbox
                        | NativeOperationId::ReadPending
                );
                let decision = hub.decision(operation);
                let ownership_verified =
                    decision.selected_window_unique && decision.service_creation_matches;
                // 持久撤销注册表（identity 高于 operation）；忙/缺摘要/读库异常一律 fail-closed 禁用。
                let not_revoked = read_only || is_not_revoked(operation);
                let ownership_admitted = contract_supported
                    && (read_only
                        || (membership.admits(operation)
                            && bridge == "confirmed"
                            && ownership_verified
                            && decision.admitted
                            && not_revoked));
                if operation == NativeOperationId::PromoteInbox {
                    promote_inbox_ownership_admitted = ownership_admitted;
                }
                // D24（2026-12-25 用户裁决）：对外 windowsAdmissionEvidence.operations
                // 必须与执行口径一致，未证原生 steer 语义前 promote_inbox.allowed 置为 false。
                let allowed = ownership_admitted
                    && !(operation == NativeOperationId::PromoteInbox
                        && !super::super::NATIVE_STEER_SEMANTICS_PROVEN);
                WindowsAdmissionOperation {
                    operation: operation.as_str().to_owned(),
                    contract_supported,
                    admission_recorded: !read_only && decision.admission_recorded,
                    allowed,
                }
            })
            .collect();
        let send_contract_ok = capabilities
            .get(&NativeOperationId::Send)
            .is_some_and(|capability| capability.allowed);
        let not_revoked_send = is_not_revoked(NativeOperationId::Send);
        let local_decision = |form: WindowsLocalQueueForm| -> bool {
            let decision = self.windows_hub_decision_local(
                &session.id,
                window,
                tui_creation,
                &source.descriptor,
                peer,
                &openapi,
                form,
                ready_now,
            );
            !shared
                && bridge == "confirmed"
                && decision.selected_window_unique
                && decision.service_creation_matches
                && decision.admitted
                && not_revoked_send
        };
        let local_queue_admission = super::LocalQueueAdmission {
            steer_admitted: send_contract_ok
                && op_contract.steer
                && local_decision(WindowsLocalQueueForm::Steer),
            prioritize_admitted: send_contract_ok
                && op_contract.steer
                && local_decision(WindowsLocalQueueForm::Prioritize),
            rebind_admitted: send_contract_ok && local_decision(WindowsLocalQueueForm::Rebind),
        };
        let base = hub.decision(NativeOperationId::Send);
        let contract_sha256 = base
            .contract_sha256
            .clone()
            .unwrap_or_else(|| super::super::client::contract_sha256(&openapi));
        // 仅用本轮已经读取的逐窗契约，不另起流或探测水位。与封存派发复用同一契约判断。
        let retract_receipt = source.client.verified_peer() == Some(peer)
            && session.id.starts_with("ses")
            && segment(&session.id).is_ok()
            && capability_allowed(capabilities, NativeOperationId::ReadInbox)
            && capability_allowed(capabilities, NativeOperationId::ReadMessages)
            && super::super::client::retract_receipt::supported(&openapi);
        Ok(Some((
            WindowsAdmissionEvidence {
                version: 1,
                shared_session: membership.shared().then_some(true),
                launch_form: base.launch_form,
                service_topology: base.service_topology,
                tui_sha256: base.tui_sha256,
                service_sha256: base.service_sha256,
                contract_sha256,
                operations,
                bridge: bridge.to_owned(),
                bridge_reason,
                ownership: if base.selected_window_unique && base.service_creation_matches {
                    "verified".to_owned()
                } else {
                    "unverified".to_owned()
                },
                generation_ready: ready_now,
            },
            op_contract,
            local_queue_admission,
            promote_inbox_ownership_admitted,
            proxy_exempted,
            membership,
            proof,
            retract_receipt,
        )))
    }
}

impl HubInner {
    /// 已证冲突使同监听代际的原成员修订失效，即使并发读取已刷新消息。
    /// 仅在原快照仍在时关闭其订阅并删除槽，返回值表示是否删除。
    #[cfg(target_os = "macos")]
    fn retire_window_scope(
        &self,
        key: &WindowsWindowKey,
        original: Option<&Arc<Snapshot>>,
        epoch: u64,
        observation: u128,
    ) -> bool {
        // 只有删除具体槽才需要投影锁。订阅和写前后只撤旧修订，不能在有界取锁前阻塞。
        let state = original.map(|_| self.state_lock());
        // 同代的新正文快照不能掩盖原目标冲突；旧代快照则只能清理自身，不能撤销最新修订。
        self.observation
            .invalidate_native_scope(&key.session_id, observation, || self.epoch() == epoch);
        let Some((original, mut state)) = original.zip(state) else {
            return false;
        };
        if self.epoch() != epoch {
            return false;
        }
        let Some(slot) = state.windows_sources.get_mut(&original.target.runtime) else {
            return false;
        };
        if !Arc::ptr_eq(&slot.source.client, &original.source_client)
            || !slot
                .windows
                .get(key)
                .is_some_and(|ev| ev.membership.observation == observation)
            || !slot
                .entries
                .get(key)
                .and_then(|entry| entry.snapshot.as_ref())
                .is_some_and(|current| Arc::ptr_eq(current, original))
        {
            return false;
        }
        slot.entries.remove(key);
        slot.windows.remove(key);
        if slot
            .last_verified_view_route
            .as_ref()
            .is_some_and(|(id, _)| {
                id.route.session_id == key.session_id
                    && id.route.window_pid == i64::from(key.pid)
                    && id.route.window_boot == key.boot
            })
        {
            slot.last_verified_view_route = None;
        }
        true
    }

    /// 已发布窗口代际登记（commit 路径用）。
    fn mark_windows_seen(
        &self,
        entries: impl IntoIterator<Item = ((String, u32), u64)>,
        protected: &[(String, u32)],
    ) {
        let mut seen = self
            .windows_seen_windows
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        mark_seen_generations(&mut seen, entries, protected);
    }

    /// 已持有逐窗许可后的设备复核：必须无等待。锁忙是「读发布稍后再试」，不是
    /// 撤权或换代——返回 503 OC_READ_BUSY，让调用方释放窗口锁、不发布正文、不推进
    /// 共享 revision，也不拖住同一来源的补读泵。
    fn windows_read_device_current_nowait(&self, device: Option<&str>) -> Result<(), NativeError> {
        let Some(device) = device else {
            return Ok(());
        };
        // 三态：真实无效才拒绝（403），锁忙/查询失败是「读不出授权」→ 503
        // OC_READ_BUSY，绝不把 SQLite 错误折成撤权（前端会因此跳过 5s 静默重试）。
        let valid = self
            .store
            .try_with(|conn| {
                crate::remote::pairing::device_valid_checked(
                    conn,
                    device,
                    chrono::Utc::now().timestamp_millis(),
                )
            })
            .ok_or_else(|| {
                NativeError::new(codes::OC_READ_BUSY, "native read publication is busy")
            })?;
        match valid {
            Ok(true) => Ok(()),
            Ok(false) => Err(NativeError::new(
                codes::OC_UNAUTHORIZED,
                "native read device is no longer paired",
            )),
            Err(_) => Err(NativeError::new(
                codes::OC_READ_BUSY,
                "native read delivery is busy",
            )),
        }
    }

    fn windows_opened_sessions(
        &self,
        session_id: Option<&str>,
    ) -> Vec<crate::monitor::opencode_observation::WindowsOpened> {
        self.observation
            .windows_opened_sessions(&self.input.home, session_id)
    }

    pub(super) fn windows_descriptor_current(
        &self,
        descriptor: &ServiceDescriptor,
        window_pid: u32,
        peer: Option<VerifiedPeer>,
    ) -> bool {
        if self.isolated_observation_unavailable() {
            return false;
        }
        let Some(peer) = peer else {
            return false;
        };
        let Ok(registered) =
            windows_registered_for_peer(&self.input, &*self.process_fact, peer.address)
        else {
            return false;
        };
        if descriptor.explicit {
            // 同端点登记不允许继续沿用独立凭据，即使其 PID 不同。
            if registered.as_ref().is_some_and(|current| {
                windows_socket_addr(&current.endpoint, peer.address.ip()) == Some(peer.address)
            }) {
                return false;
            }
            return (self.explicit_env)(window_pid, "OPENCODE_PASSWORD")
                .or_else(|| (self.explicit_env)(window_pid, "OPENCODE_SERVER_PASSWORD"))
                .as_deref()
                == Some(descriptor.password.as_str());
        }
        registered.is_some_and(|current| same_service_descriptor(&current, descriptor))
    }

    pub(super) async fn acquire_view_permit(
        &self,
        key: &WindowsWindowKey,
    ) -> (tokio::sync::OwnedMutexGuard<()>, u128) {
        let inner = self;
        let _read_permit = inner.windows_read_permit(key).lock_owned().await;
        let observation = inner.observation.membership_revision(&key.session_id);
        #[cfg(any(test, feature = "opencode-coordinator-tests"))]
        {
            let hold = WINDOWS_VIEW_PERMIT_HOLDS
                .lock()
                .unwrap()
                .remove(key)
                .and_then(|hold| hold.upgrade());
            if let Some(hold) = hold {
                hold.pass().await;
            }
        }
        (_read_permit, observation)
    }

    // REST 和 SSE 对同一窗口的重建串行，旧页不能后发布覆盖已提交的新页。
    fn windows_read_permit(&self, key: &WindowsWindowKey) -> Arc<tokio::sync::Mutex<()>> {
        let mut permits = self
            .windows_read_permits
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        permits.retain(|_, permit| permit.strong_count() != 0);
        if let Some(permit) = permits.get(key).and_then(std::sync::Weak::upgrade) {
            return permit;
        }
        let permit = Arc::new(tokio::sync::Mutex::new(()));
        permits.insert(key.clone(), Arc::downgrade(&permit));
        permit
    }

    async fn run_windows_read_pump(
        self: Arc<Self>,
        runtime: RuntimeKey,
        source: Arc<Source>,
        epoch: u64,
        cancel: Arc<watch::Sender<bool>>,
    ) {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let mut stop = cancel.subscribe();
        let mut upstream = Box::pin(source.client.read_events(cancel.subscribe(), tx));
        let mut idle = tokio::time::interval(Duration::from_secs(2));
        // 仅本代泵持有；每个仍在订阅的窗至多一条，弱引用不保留旧正文。
        let mut deferred = HashMap::new();
        loop {
            tokio::select! {
                _ = stop.changed() => break,
                _ = &mut upstream => break,
                _ = idle.tick() => {
                    {
                        let mut state = self.state_lock();
                        let Some(slot) = state.windows_sources.get_mut(&runtime) else { break };
                        if !slot.pump.as_ref().is_some_and(|pump| Arc::ptr_eq(pump, &cancel)) { break; }
                        if self.epoch() == epoch && Arc::ptr_eq(&slot.source,&source) {
                            NativeHub { inner: Arc::clone(&self) }.notify_s8_slot(slot, None);
                        }
                        if self.views.load(Ordering::SeqCst) == 0 {
                            // GET 与随后建立的 SSE 之间保留有界交接期，不能在第一拍回收新令牌。
                            slot.entries.retain(|key, entry| entry.tx.receiver_count() != 0
                                || slot.windows.get(key).is_some_and(|evidence| evidence.published_at.elapsed() < Duration::from_secs(30)));
                            slot.windows.retain(|key, _| slot.entries.contains_key(key));
                            if slot.entries.is_empty() {
                                state.windows_sources.remove(&runtime);
                                break;
                            }
                        }
                    }
                    // 除已有的成员变化检查，只重读上一次因锁忙而错过通知的窗。
                    if cfg!(target_os = "macos") || !deferred.is_empty() {
                        self.refresh_windows_watched(&runtime, &source, epoch, &cancel, true, &mut deferred).await;
                    }
                }
                event = rx.recv() => {
                    match event {
                        None => break,
                        Some(observed) if observed == runtime => {
                            while rx.try_recv().is_ok() {}
                            self.refresh_windows_watched(&runtime, &source, epoch, &cancel, false, &mut deferred).await;
                        }
                        Some(_) => {}
                    }
                }
            }
        }
        cancel.send_replace(true);
        self.release_windows_source(&runtime, &source.client, epoch);
    }

    async fn refresh_windows_watched(
        self: &Arc<Self>,
        runtime: &RuntimeKey,
        source: &Arc<Source>,
        epoch: u64,
        cancel: &Arc<watch::Sender<bool>>,
        idle: bool,
        deferred: &mut HashMap<WindowsWindowKey, std::sync::Weak<Snapshot>>,
    ) {
        let previous = std::mem::take(deferred);
        let (revision, windows) = {
            let state = self.state_lock();
            let Some(slot) = state.windows_sources.get(runtime).filter(|slot| {
                self.epoch() == epoch
                    && !source.client.is_invalidated()
                    && slot
                        .pump
                        .as_ref()
                        .is_some_and(|pump| Arc::ptr_eq(pump, cancel))
            }) else {
                return;
            };
            let windows = slot
                .entries
                .iter()
                .filter(|(_, entry)| entry.tx.receiver_count() != 0)
                .filter_map(|(key, entry)| {
                    let evidence = slot.windows.get(key)?;
                    let original = entry.snapshot.as_ref()?;
                    let retry = previous
                        .get(key)
                        .is_some_and(|saved| saved.ptr_eq(&Arc::downgrade(original)));
                    if idle
                        && !retry
                        && (!cfg!(target_os = "macos")
                            || self.observation.membership_revision(&key.session_id)
                                == evidence.membership.observation)
                    {
                        return None;
                    }
                    Some((
                        key.clone(),
                        entry.selected_session.clone()?,
                        entry.selected_target.clone()?,
                        evidence.clone(),
                        Arc::clone(original),
                    ))
                })
                .collect::<Vec<_>>();
            (slot.revision, windows)
        };
        for (key, session, target, mut evidence, original) in windows {
            let _read_permit = self.windows_read_permit(&key).lock_owned().await;
            let mut retry = || {
                deferred.insert(key.clone(), Arc::downgrade(&original));
            };
            let still_current = match self.try_state_lock() {
                Err(_) => {
                    retry();
                    continue;
                }
                Ok(state) => state
                    .windows_sources
                    .get(runtime)
                    .filter(|slot| {
                        self.epoch() == epoch
                            && slot
                                .pump
                                .as_ref()
                                .is_some_and(|pump| Arc::ptr_eq(pump, cancel))
                    })
                    .and_then(|slot| slot.entries.get(&key))
                    .filter(|entry| entry.tx.receiver_count() != 0)
                    .and_then(|entry| entry.snapshot.as_ref())
                    .is_some_and(|current| Arc::ptr_eq(current, &original)),
            };
            if !still_current {
                continue;
            }
            let observation = self.observation.membership_revision(&session.id);
            #[cfg(target_os = "macos")]
            let anchor = ScopeReadAnchor {
                creation: None,
                key: key.clone(),
                epoch,
                observation: evidence.membership.observation,
                original: Some(Arc::clone(&original)),
            };
            #[cfg(target_os = "macos")]
            let current =
                || anchor.peer_current(self, &evidence.window, evidence.creation, evidence.peer);
            #[cfg(windows)]
            let current = || {
                self.windows_window_observed(
                    &session.id,
                    &evidence.window,
                    evidence.creation,
                    evidence.peer,
                )
            };
            if !current() {
                continue;
            }
            let check_location = |_root: &Value, _changed| {
                #[cfg(target_os = "macos")]
                anchor.observe_location(self, _root, &session.project_path, _changed);
                Ok(())
            };
            let Ok(mut raw) = self
                .refresh_raw_from_source_checked(
                    &session,
                    Some(&target),
                    Arc::clone(source),
                    Some(&evidence.scope),
                    check_location,
                )
                .await
            else {
                continue;
            };
            if !current() {
                continue;
            }
            #[cfg(target_os = "macos")]
            if raw.native_project_id != evidence.project_id {
                if self.windows_descriptor_current(&source.descriptor, key.pid, Some(evidence.peer))
                {
                    anchor.retire(self);
                }
                continue;
            }
            // 与 GET 共用同窗取证和逐操作准入，避免两条发布路径交替推进修订。
            // 此处只持有逐窗许可；上面的投影状态锁已在取证前释放。
            let hub = NativeHub {
                inner: Arc::clone(self),
            };
            let checked = hub
                .windows_admission_evidence_with_capabilities_checked(
                    &session,
                    &evidence.window,
                    evidence.creation,
                    source,
                    evidence.peer,
                    &raw.target,
                    raw.native_project_id.as_deref(),
                    observation,
                    #[cfg(target_os = "macos")]
                    &anchor,
                    true,
                )
                .await;
            let checked = match checked {
                Err(error) if error.code == codes::OC_READ_BUSY => {
                    retry();
                    continue;
                }
                other => other.ok().flatten(),
            };
            let (admission_evidence, promote_inbox_ownership_admitted, shared) = match checked {
                Some((admission, contract, local, promote, _, membership, proof, _)) => {
                    let shared = membership.restricted();
                    evidence.membership = membership;
                    if raw.contract_sha256 != admission.contract_sha256 {
                        let refreshed =
                            source.with_contract(&contract, admission.contract_sha256.clone());
                        let Ok(next) = self
                            .refresh_raw_from_source_checked(
                                &session,
                                Some(&target),
                                refreshed,
                                Some(&evidence.scope),
                                check_location,
                            )
                            .await
                        else {
                            continue;
                        };
                        if !current() {
                            continue;
                        }
                        #[cfg(target_os = "macos")]
                        if next.native_project_id != evidence.project_id {
                            anchor.retire(self);
                            continue;
                        }
                        if next.binding_token != raw.binding_token {
                            continue;
                        }
                        raw = next;
                    }
                    // 复读和原契约路径共用最后一次 pin 核验，忙时不提交失证快照。
                    if let Some(pin) = &proof {
                        match pin.current(&hub, &target) {
                            Ok(true) => {}
                            Ok(false) => continue,
                            Err(_) => {
                                retry();
                                continue;
                            }
                        }
                    }
                    if !evidence.membership.current(&hub, &session.id)
                        || raw.native_project_id != evidence.project_id
                    {
                        continue;
                    }
                    #[cfg(target_os = "macos")]
                    {
                        evidence.shared_proof =
                            proof.filter(|_| evidence.membership.shared()).map(Arc::new);
                    }
                    raw.local_queue_admission = Some(local);
                    (Some(admission), promote, shared)
                }
                None => (None, false, false),
            };
            raw.capabilities = windows_window_capabilities(
                &raw.capabilities,
                admission_evidence.as_ref(),
                promote_inbox_ownership_admitted,
                shared,
            );
            if self
                .commit_windows_for_device(
                    runtime,
                    &key,
                    revision,
                    Arc::new(Self::snapshot_from_raw(raw)),
                    epoch,
                    false,
                    true,
                    WindowPublication::Subscription,
                    Some(evidence),
                )
                .is_err_and(|err| err.code == codes::OC_READ_BUSY)
            {
                retry();
            }
        }
    }

    pub(super) fn install_windows_source(
        &self,
        source: Arc<Source>,
        epoch: u64,
        expected_revision: Option<u64>,
    ) -> Result<(Arc<Source>, u64), NativeError> {
        self.install_windows_source_checked(
            source,
            epoch,
            expected_revision,
            None,
            WindowsReadMode::View,
        )
    }

    fn install_windows_source_checked(
        &self,
        source: Arc<Source>,
        epoch: u64,
        expected_revision: Option<u64>,
        membership: Option<(&str, u128)>,
        mode: WindowsReadMode,
    ) -> Result<(Arc<Source>, u64), NativeError> {
        self.ensure_live()?;
        let mut state = mode.lock(self)?;
        self.ensure_epoch(epoch)?;
        if membership
            .is_some_and(|(sid, revision)| self.observation.membership_revision(sid) != revision)
        {
            return Err(queue_membership_changed());
        }
        let runtime = source.descriptor.runtime.clone();
        if let Some(current) = state.windows_sources.get(&runtime) {
            if same_service_descriptor(&current.source.descriptor, &source.descriptor)
                && current.source.client.verified_peer() == source.client.verified_peer()
                && !current.source.client.is_invalidated()
            {
                return Ok((Arc::clone(&current.source), current.revision));
            }
        }
        if source.client.is_invalidated()
            || expected_revision.is_some_and(|revision| {
                state
                    .windows_sources
                    .get(&runtime)
                    .map_or(0, |slot| slot.revision)
                    != revision
            })
        {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "native source changed before installation",
            ));
        }
        state.windows_source_revision = state.windows_source_revision.wrapping_add(1);
        let revision = state.windows_source_revision;
        state.windows_sources.insert(
            runtime,
            WindowsSourceState {
                source: Arc::clone(&source),
                revision,
                last_view: std::time::Instant::now(),
                entries: HashMap::new(),
                windows: HashMap::new(),
                last_verified_view_route: None,
                pump: None,
            },
        );
        Ok((source, revision))
    }

    #[cfg(all(test, windows))]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn commit_windows(
        &self,
        runtime: &RuntimeKey,
        window: &WindowsWindowKey,
        revision: u64,
        snapshot: Snapshot,
        epoch: u64,
        publish_even_if_unchanged: bool,
        binding_required: bool,
    ) -> Result<PublicNativeView, NativeError> {
        self.commit_windows_for_device(
            runtime,
            window,
            revision,
            Arc::new(snapshot),
            epoch,
            publish_even_if_unchanged,
            binding_required,
            WindowPublication::Internal,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_windows_for_device(
        &self,
        runtime: &RuntimeKey,
        window: &WindowsWindowKey,
        revision: u64,
        snapshot: Arc<Snapshot>,
        epoch: u64,
        publish_even_if_unchanged: bool,
        binding_required: bool,
        publication: WindowPublication<'_>,
        evidence: Option<ReadEvidence>,
    ) -> Result<PublicNativeView, NativeError> {
        self.ensure_live()?;
        let busy = || NativeError::new(codes::OC_READ_BUSY, "native read publication is busy");
        let device = match publication {
            WindowPublication::View { device, .. } => device,
            _ => None,
        };
        let lock_state = || match publication {
            WindowPublication::View {
                device: Some(_), ..
            } => self.state.try_lock().map_err(|_| busy()),
            WindowPublication::Subscription => self.try_state_lock(),
            _ => Ok(self.state_lock()),
        };
        let source = {
            let state = lock_state()?;
            state
                .windows_sources
                .get(runtime)
                .filter(|slot| {
                    slot.revision == revision
                        && Arc::ptr_eq(&slot.source.client, &snapshot.source_client)
                })
                .map(|slot| Arc::clone(&slot.source))
                .ok_or_else(source_changed)?
        };
        // 外部事实读取可能阻塞，不能占用所有 Windows 服务共用的投影锁。
        if (!source.descriptor.explicit || source.client.verified_peer().is_some())
            && !self.windows_descriptor_current(
                &source.descriptor,
                window.pid,
                source.client.verified_peer(),
            )
        {
            return Err(source_changed());
        }
        let seen_creation = evidence.as_ref().map(|e| e.creation);
        // 展示字段在快照进入发布闭包前提取：发布成功后同一份已核验证据写入
        // 独立缓存，详情页订阅断开（30 秒条目回收）不会让看板标题消失。
        let display = evidence.as_ref().map(|evidence| {
            (
                WindowsDisplayKey {
                    session_id: window.session_id.clone(),
                    pid: window.pid,
                    process_creation: evidence.creation,
                    boot: window.boot.clone(),
                },
                crate::monitor::opencode_observation::windows_window_key(
                    &evidence.window,
                    evidence.creation,
                ),
                WindowsDisplayGeneration {
                    runtime: snapshot.target.runtime.clone(),
                    peer: Some(evidence.peer),
                    service_creation: evidence.peer.creation,
                },
                display_metadata_from_snapshot(
                    &snapshot,
                    &evidence.location,
                    evidence.project_id.clone(),
                ),
            )
        });
        // 本地凭据以原窗和完整目标为键。双窗仍可各自暂停、撤回取稿，不能凭此续派。
        let local_identity = device.and_then(|_| {
            let evidence = evidence.as_ref()?;
            let opened = self
                .observation
                .windows_opened_sessions_checked(&self.input.home, Some(&window.session_id))?;
            selected_window_identity(&opened, Some((&evidence.window, evidence.creation))).ok()?;
            evidence.queue_identity(&snapshot.target)
        });
        #[cfg(all(test, target_os = "macos"))]
        probe_window_commit(false, &snapshot.binding_token);
        // 最后一批外部事实也可能耗时。先在锁外复核本次原 pin 和成员，
        // 再登记凭据、通知订阅。提交后的设备交付仍由调用方独立复核。
        if let WindowPublication::View { verify, .. } = publication {
            verify()?;
        }
        let publish = |conn: Option<&rusqlite::Connection>| {
            let mut state = lock_state()?;
            self.ensure_epoch(epoch)?;
            if evidence.as_ref().is_some_and(|ev| {
                ev.membership.observation
                    != self.observation.membership_revision(&window.session_id)
            }) {
                return Err(read_busy());
            }
            // 仅测试：在所有门禁（设备库锁、代际、来源匹配、descriptor 终验）都通过后，
            // 让内层发布失败。用于证明「发布失败不登记 seen」——入口 409 或未拿到锁
            // 都不能替代这条断言。
            #[cfg(any(test, feature = "opencode-coordinator-tests"))]
            if self.take_publish_failure_for_tests() {
                return Err(NativeError::new(
                    codes::OC_BINDING_STALE,
                    "injected publish failure for tests",
                ));
            }
            let slot = state
                .windows_sources
                .get_mut(runtime)
                .filter(|slot| {
                    snapshot.target.runtime == *runtime
                        && snapshot.target.session_id == window.session_id
                        && slot.revision == revision
                        && Arc::ptr_eq(&slot.source.client, &snapshot.source_client)
                        && !slot.source.client.is_invalidated()
                })
                .ok_or_else(source_changed)?;
            if let (Some(conn), Some(device), Some(identity)) = (conn, device, &local_identity) {
                crate::database::dao::opencode_outbox::register_windows_credential(
                    conn,
                    device,
                    &snapshot.binding_token,
                    identity,
                )
                .map_err(|_| {
                    NativeError::new(
                        codes::OC_READ_BUSY,
                        "local queue credential could not be registered",
                    )
                })?;
            }
            // 同数换窗或切走再回时，消息、绑定、能力布尔都可能没变。
            // SSE 仍须通知一次，随后同成员心跳与 GET 继续由原去重逻辑吸收。
            let membership_changed = evidence.as_ref().is_some_and(|next| {
                slot.windows
                    .get(window)
                    .is_some_and(|old| old.membership.revision != next.membership.revision)
            });
            if let Some(evidence) = evidence {
                slot.windows.insert(window.clone(), evidence);
            }
            slot.last_view = std::time::Instant::now();
            let entry = slot
                .entries
                .entry(window.clone())
                .or_insert_with(Entry::new);
            Ok(Self::publish_entry(
                entry,
                snapshot,
                publish_even_if_unchanged || membership_changed,
                binding_required,
                true,
            ))
        };
        let published: Result<PublicNativeView, NativeError> = if let Some(device) = device {
            // 设备库与吊销共用锁；来源 I/O 已结束，发布只做内存比较与通知。
            self.store
                .try_with(|conn| {
                    // 三态：真实撤权才 403；锁忙/查询失败 → 503 OC_READ_BUSY，
                    // 不得把存储错误冒充成设备无效。
                    match crate::remote::pairing::device_valid_checked(
                        conn,
                        device,
                        chrono::Utc::now().timestamp_millis(),
                    ) {
                        Ok(true) => {}
                        Ok(false) => {
                            return Err(NativeError::new(
                                codes::OC_UNAUTHORIZED,
                                "native read device is no longer paired",
                            ))
                        }
                        Err(_) => {
                            return Err(NativeError::new(
                                codes::OC_READ_BUSY,
                                "native read delivery is busy",
                            ))
                        }
                    }
                    publish(Some(conn))
                })
                .ok_or_else(busy)?
        } else {
            publish(None)
        };
        // 只有拿到发布成功结果才登记 seen；鉴权失败、投影锁 Busy 或来源换代
        // 都必须在登记前返回，不能让失败或占位结果进入登记路径。
        let view = published?;
        if let Some((key, identity, generation, metadata)) = display {
            self.remember_windows_display_metadata(key, identity, generation, metadata);
        }
        // 身份必须来自本次已验证的 ReadEvidence；取不到时宁可不登记，也不能
        // 把 sysinfo 毫秒或当前 pid 的新身份补进旧快照。
        //
        // 保护集 = 本次登记的 key + 当前 fresh 观察：空保护集会让容量回收把正在
        // 被快照或观察引用的代际提前淘汰。
        if let Some(creation) = seen_creation {
            let key = (window.session_id.clone(), window.pid);
            let mut protected: Vec<(String, u32)> = self
                .windows_opened_sessions(Some(&window.session_id))
                .into_iter()
                .map(|opened| (opened.session_id, opened.pid))
                .collect();
            protected.push(key.clone());
            self.mark_windows_seen(std::iter::once((key, creation)), &protected);
        }
        #[cfg(all(test, target_os = "macos"))]
        probe_window_commit(true, &view.binding_token);
        Ok(view)
    }

    pub(super) fn release_windows_source(
        &self,
        runtime: &RuntimeKey,
        client: &Arc<NativeClient>,
        epoch: u64,
    ) -> bool {
        let mut state = self.state_lock();
        if self.epoch() != epoch
            || !state
                .windows_sources
                .get(runtime)
                .is_some_and(|slot| Arc::ptr_eq(&slot.source.client, client))
        {
            return false;
        }
        state.windows_sources.remove(runtime);
        true
    }
}

#[cfg(all(test, windows))]
mod dispatch_lock_tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn test_hub() -> NativeHub {
        NativeHub::with_sources(
            DeviceStore::memory(),
            DiscoveryInput {
                state_file: PathBuf::from("unused-dispatch-lock-state.json"),
                home: PathBuf::from("unused-dispatch-lock-home"),
            },
            Arc::new(|_| None),
            None,
            None,
        )
    }

    fn test_binding(
        hub: &NativeHub,
        port: u16,
        binding_token: &str,
    ) -> (WindowsReadSubscription, Arc<Source>) {
        let runtime = RuntimeKey {
            service_id: "windows-dispatch-lock-test".into(),
            pid: std::process::id(),
            started_at_ms: 1_700_000_000_000,
        };
        let descriptor = ServiceDescriptor {
            runtime: runtime.clone(),
            endpoint: reqwest::Url::parse(&format!("http://127.0.0.1:{port}")).expect("loopback"),
            password: "dispatch-lock-password".into(),
            version: "2.4.1".into(),
            explicit: true,
        };
        let client = Arc::new(NativeClient::new(descriptor.clone()).expect("loopback client"));
        let source = Arc::new(Source {
            descriptor,
            client,
            capabilities: BTreeMap::new(),
            forms_readable: false,
            permissions_readable: false,
            contract_attachments: false,
            contract_steer: false,
            contract_sha256: String::new(),
        });
        let window = crate::services::opencode_native::binding_gate::LockedWindow {
            pid: std::process::id(),
            started_at_ms: 1_700_000_100_000,
            boot: Some("boot-test".into()),
        };
        let key = WindowsWindowKey {
            session_id: "ses_dispatch_lock".into(),
            pid: window.pid,
            started_at_ms: window.started_at_ms,
            boot: "boot-test".into(),
        };
        let peer = VerifiedPeer {
            address: ([127, 0, 0, 1], port).into(),
            pid: std::process::id(),
            creation: 1,
        };
        let evidence = ReadEvidence {
            #[cfg(target_os = "macos")]
            shared_proof: None,
            membership: WindowScope {
                #[cfg(target_os = "macos")]
                directory: "E:/unused".into(),
                observation: 0,
                participation: WindowParticipation::Single,
                revision: String::new(),
            },
            window,
            creation: 1,
            peer,
            scope: "scope-test".into(),
            location: "E:/unused".into(),
            project_id: None,
            window_identity: Some("id-test".into()),
            published_at: Instant::now(),
        };
        let epoch = hub.inner.epoch();
        let target = NativeTarget {
            runtime: runtime.clone(),
            session_id: key.session_id.clone(),
            directory: PathBuf::from("E:/unused"),
        };
        let card = Session {
            id: key.session_id.clone(),
            agent_type: crate::session::AgentType::OpenCode,
            project_name: "unused".into(),
            project_path: "E:/unused".into(),
            title: None,
            git_branch: None,
            github_url: None,
            status: crate::session::SessionStatus::Idle,
            turn_termination: crate::session::TurnTermination::Unknown,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: String::new(),
            pid: key.pid,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: crate::session::ProcessForm::Cli,
            jump_supported: false,
            unread: false,
            unread_turned_green_at_ms: None,
            dsh_instance_id: None,
            dsh_subagent: None,
        };
        let snapshot = Arc::new(Snapshot {
            native_busy: None,
            native_idle: None,
            native_agent: None,
            source_client: Arc::clone(&source.client),
            native_title: None,
            native_updated_at_ms: None,
            summary_state: Default::default(),
            message_ids: BTreeMap::new(),
            tool_call_ids: BTreeMap::new(),
            question_answers: BTreeMap::new(),
            session: card,
            target,
            capabilities: BTreeMap::new(),
            contract_attachments: true,
            contract_steer: true,
            contract_sha256: String::new(),
            local_queue_admission: None,
            messages: Vec::new(),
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
            runtime_state: "idle".into(),
            service_url: source.descriptor.endpoint.to_string(),
            permission_rules: Vec::new(),
            permission_rules_known: true,
            model: None,
            binding_token: binding_token.to_owned(),
        });
        let mut state = hub.inner.state_lock();
        let mut entry = Entry::new();
        entry.snapshot = Some(snapshot);
        let mut entries = HashMap::new();
        entries.insert(key.clone(), entry);
        let mut windows = HashMap::new();
        windows.insert(key.clone(), evidence.clone());
        state.windows_sources.insert(
            runtime.clone(),
            WindowsSourceState {
                source: Arc::clone(&source),
                revision: 1,
                last_view: Instant::now(),
                entries,
                windows,
                last_verified_view_route: None,
                pump: None,
            },
        );
        drop(state);
        (
            WindowsReadSubscription {
                runtime,
                key,
                revision: 1,
                epoch,
                source: Arc::clone(&source),
                binding: binding_token.to_owned(),
                evidence,
            },
            source,
        )
    }

    #[test]
    fn try_lock_state_bounded_retries_brief_contention_and_succeeds() {
        let hub = test_hub();
        let inner = Arc::clone(&hub.inner);
        let (locked_tx, locked_rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let _guard = inner.state_lock();
            locked_tx.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(8));
        });
        locked_rx.recv().unwrap();
        assert!(hub.inner.try_lock_state_bounded().is_ok());
        handle.join().unwrap();
    }

    #[test]
    fn try_lock_state_bounded_returns_read_busy_on_long_lock() {
        let hub = test_hub();
        let inner = Arc::clone(&hub.inner);
        let (locked_tx, locked_rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let _guard = inner.state_lock();
            locked_tx.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(120));
        });
        locked_rx.recv().unwrap();
        let started = Instant::now();
        let err = match hub.inner.try_lock_state_bounded() {
            Ok(_) => panic!("long lock must return OC_READ_BUSY"),
            Err(err) => err,
        };
        let elapsed = started.elapsed();
        assert_eq!(err.code, codes::OC_READ_BUSY);
        assert!(
            elapsed < Duration::from_millis(110),
            "try_lock_state_bounded waited too long: {elapsed:?}"
        );
        handle.join().unwrap();
    }

    #[test]
    fn source_slot_matches_ignores_revision_increment_and_rejects_real_invalidation() {
        let hub = test_hub();
        let (binding, source) = test_binding(&hub, 49_201, "tok-1");
        {
            let mut state = hub.inner.state_lock();
            let slot = state.windows_sources.get_mut(&binding.runtime).unwrap();
            slot.revision = 42;
            assert!(
                hub.windows_subscription_source_slot_matches(&state, &binding),
                "normal slot.revision increment must not invalidate source binding"
            );
        }

        // binding_token 变化必须拒绝
        let mut wrong_token = WindowsReadSubscription {
            runtime: binding.runtime.clone(),
            key: binding.key.clone(),
            revision: binding.revision,
            epoch: binding.epoch,
            source: Arc::clone(&binding.source),
            binding: "tok-other".into(),
            evidence: binding.evidence.clone(),
        };
        {
            let state = hub.inner.state_lock();
            assert!(!hub.windows_subscription_source_slot_matches(&state, &wrong_token));
        }

        // epoch 变化必须拒绝
        wrong_token.binding = "tok-1".into();
        wrong_token.epoch = binding.epoch + 1;
        {
            let state = hub.inner.state_lock();
            assert!(!hub.windows_subscription_source_slot_matches(&state, &wrong_token));
        }

        // client 撤权必须拒绝
        source.client.invalidate();
        {
            let state = hub.inner.state_lock();
            assert!(!hub.windows_subscription_source_slot_matches(&state, &binding));
        }
    }

    #[test]
    fn dispatch_state_result_distinguishes_busy_from_generation_mismatch() {
        assert!(dispatch_state_result(WindowsSubscriptionState::Current).is_ok());
        assert_eq!(
            dispatch_state_result(WindowsSubscriptionState::Busy)
                .unwrap_err()
                .code,
            codes::OC_READ_BUSY
        );
        assert_eq!(
            dispatch_state_result(WindowsSubscriptionState::Invalid)
                .unwrap_err()
                .code,
            codes::OC_GENERATION_MISMATCH
        );
    }

    #[test]
    fn windows_send_binding_json_excludes_attribution_track_and_denies_unknown_fields() {
        let binding = WindowsSendBinding {
            version: 2,
            target: NativeTarget {
                session_id: "ses-win-b12".to_owned(),
                runtime: crate::services::opencode_native::types::RuntimeKey {
                    service_id: "svc-1".to_owned(),
                    pid: 4242,
                    started_at_ms: 1_700_000_000_000,
                },
                directory: std::path::PathBuf::from("C:\\work"),
            },
            window: crate::services::opencode_native::binding_gate::LockedWindow {
                pid: 1212,
                started_at_ms: 1_700_000_000_100,
                boot: Some("boot-1".to_owned()),
            },
            window_creation: 123_456,
            service_creation: 789_012,
            service_address: "127.0.0.1:4096".parse().unwrap(),
            explicit: false,
            location: "C:\\work".to_owned(),
            project_id: Some("proj-1".to_owned()),
            route_version: 3,
            credential: Some("v2:abcdef".to_owned()),
        };
        let encoded = serde_json::to_string(&binding).expect("serialize WindowsSendBinding");
        assert!(
            !encoded.contains("attribution_track") && !encoded.contains("attributionTrack"),
            "WindowsSendBinding 序列化字节不得含 attribution_track: {encoded}"
        );
        let decoded: WindowsSendBinding =
            serde_json::from_str(&encoded).expect("round-trip WindowsSendBinding");
        assert!(decoded == binding);

        let mut injected: serde_json::Value = serde_json::from_str(&encoded).unwrap();
        injected["attribution_track"] = serde_json::json!("physical_v2");
        assert!(
            serde_json::from_value::<WindowsSendBinding>(injected).is_err(),
            "#[serde(deny_unknown_fields)] 必须拒绝额外 attribution_track 字段"
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
mod macos_c3_fallback_tests {
    use super::*;
    use std::path::PathBuf;

    fn test_hub() -> NativeHub {
        NativeHub::with_sources(
            DeviceStore::memory(),
            DiscoveryInput {
                state_file: PathBuf::from("unused-macos-c7-state.json"),
                home: PathBuf::from("unused-macos-c7-home"),
            },
            Arc::new(|_| None),
            None,
            None,
        )
    }

    #[test]
    fn c7_macos_debug_windows_binding_key_avoids_ephemeral_row_and_honors_published() {
        let hub = test_hub();
        // 1) 全新开发库：返回固定测试密钥，绝不往 opencode_install_key_registry 写临时行。
        let key = hub
            .windows_binding_key()
            .expect("pristine dev DB must return fallback key");
        assert_eq!(&**key, &[0x42u8; 32]);
        let table_exists: bool = hub
            .store()
            .with(|conn| {
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='opencode_install_key_registry')",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        if table_exists {
            let count: i64 = hub
                .store()
                .with(|conn| {
                    conn.query_row(
                        "SELECT COUNT(*) FROM opencode_install_key_registry",
                        [],
                        |r| r.get(0),
                    )
                })
                .unwrap();
            assert_eq!(
                count, 0,
                "pristine dev DB must not insert ephemeral key row"
            );
        }

        // 2) 已发布 key_id（模拟真实密钥不可用/缺失）：必须走 fail-closed OC_BINDING_KEY_UNAVAILABLE，不回落 [0x42; 32]。
        hub.store()
            .with(|conn| {
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS opencode_install_key_registry (
                        singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                        vault_namespace TEXT NOT NULL,
                        key_id TEXT,
                        created_at_ms INTEGER NOT NULL
                    );
                    INSERT OR REPLACE INTO opencode_install_key_registry
                        (singleton, vault_namespace, key_id, created_at_ms)
                    VALUES (1, 'tuvis-test-missing-ns', 'nonexistent-key-id-r2-wp3', 1000);",
                )
            })
            .unwrap();
        let err = hub
            .windows_binding_key()
            .err()
            .expect("published missing key must fail closed");
        assert_eq!(err.code, codes::OC_BINDING_KEY_UNAVAILABLE);
    }

    #[tokio::test]
    async fn r3_window_write_scope_c3_macos_readonly_view_fallback_never_reads_unbound_service() {
        use std::io::{Read, Write};
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let dir_str = dir.to_string_lossy().into_owned();
        let pid = std::process::id();
        let started_at_ms = crate::monitor::opencode_observation::production_process_fact(pid)
            .expect("current process started_at_ms");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let endpoint = format!("http://127.0.0.1:{port}");
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed_hits = Arc::clone(&hits);
        let stop_bg = Arc::clone(&stop);
        let dir_bg = dir_str.clone();
        let svc_id = "svc-c3-mock".to_owned();
        let svc_id_bg = svc_id.clone();
        let endpoint_bg = endpoint.clone();
        listener.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            while !stop_bg.load(std::sync::atomic::Ordering::SeqCst) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                observed_hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let clean = path.split('?').next().unwrap_or(path);
                let body = match clean {
                    "/api/info" => serde_json::json!({
                        "version": "2.2.5",
                        "pid": pid,
                        "urls": [endpoint_bg],
                        "id": svc_id_bg,
                    }),
                    "/api/doc" | "/openapi.json" | "/doc" => serde_json::json!({
                        "openapi": "3.1.0",
                        "paths": {
                            "/api/session/{sessionID}/message": { "get": {} },
                            "/api/session/{sessionID}/prompt": { "post": {} },
                            "/api/agent": { "get": {} }
                        }
                    }),
                    "/api/session/ses-c3" => serde_json::json!({
                        "id": "ses-c3",
                        "projectID": "proj-c3",
                        "location": { "directory": dir_bg },
                        "time": { "created": 1000, "idle": 2000 }
                    }),
                    "/api/session/ses-c3/message" => serde_json::json!({
                        "data": [{
                            "id": "m1",
                            "type": "user",
                            "text": "hello readonly c3",
                            "time": { "created": 1000 }
                        }],
                        "cursor": { "previous": null, "next": null }
                    }),
                    "/api/agent"
                    | "/api/permission"
                    | "/api/form"
                    | "/api/session/ses-c3/inbox" => {
                        serde_json::json!({ "data": [] })
                    }
                    _ => serde_json::json!({ "data": [] }),
                };
                let body_s = serde_json::to_string(&body).unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_s}",
                    body_s.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        let state_file = dir.join("service.json");
        std::fs::write(
            &state_file,
            serde_json::to_vec(&serde_json::json!({
                "id": svc_id,
                "pid": pid,
                "url": endpoint,
                "password": "pw",
                "version": "2.2.5",
                "startedAt": started_at_ms,
                "updatedAt": chrono::Utc::now().timestamp_millis(),
            }))
            .unwrap(),
        )
        .unwrap();
        let hub = NativeHub::with_sources(
            DeviceStore::memory(),
            DiscoveryInput {
                state_file,
                home: dir.clone(),
            },
            Arc::new(|_| None),
            None,
            None,
        );
        let session = crate::services::opencode_native::actions::session_card("ses-c3", &dir_str);
        let failure = NativeError::new(
            codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
            "tcp_peer_rejected:proxy_forwards_to_opencode",
        );
        let result = hub
            .macos_readonly_view_fallback(&session, None, &failure)
            .await;
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = server.join();
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "不得向归属未证的默认服务查询同 SID 正文"
        );
        assert!(result.is_none());
    }
}

impl HubInner {
    fn board_window_current(
        &self,
        window: &crate::monitor::opencode_observation::WindowsOpened,
        peer: VerifiedPeer,
    ) -> bool {
        let Some((locked, creation)) = self.observation.windows_opened_window(
            &window.session_id,
            window.pid,
            Some(&window.identity),
        ) else {
            return false;
        };
        creation == window.process_creation
            && locked.boot == window.boot
            && self.windows_window_observed(&window.session_id, &locked, creation, peer)
    }
}
