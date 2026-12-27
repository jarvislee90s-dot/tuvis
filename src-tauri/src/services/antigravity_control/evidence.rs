pub(crate) mod operations;
use super::{admit, peer::Peer, Operation};
use crate::session::ProcessForm;

// 这是证据所覆盖的启动条件和实际连接，不是 argv 分型。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Topology {
    Default,
    AttachConnected,
    AttachAbsent,
    AutoStart,
    Independent,
    ExplicitServer,
    AgentView,
}
#[derive(Clone, Copy)]
enum Platform {
    Mac,
    Windows,
    Other,
}

/// 兼容性只说明本次观察能否继续核验，不代替签票、授权、回合或最终启动门。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Compatibility {
    #[allow(dead_code)] // R6 无新增正式写入准入
    Verified,
    DevOnly,
    Unknown,
    Incompatible,
}

impl Compatibility {
    pub(crate) fn refusal(self) -> Option<&'static str> {
        match self {
            Self::Verified | Self::DevOnly => None,
            Self::Unknown => Some("contract_unknown"),
            Self::Incompatible => Some("contract_incompatible"),
        }
    }
}

/// 只有普通启动继承共享档位。实际参数来自对应精确出生的原进程。
pub(crate) fn launch_topology(
    kind: crate::adapter::antigravity::launch::Launch,
    mode: &str,
) -> Topology {
    use crate::adapter::antigravity::launch::Launch;
    match kind {
        Launch::Shared => Topology::ExplicitServer,
        Launch::AgentView => Topology::AgentView,
        Launch::Independent => Topology::Independent,
        Launch::Default if mode == "auto-start" => Topology::AutoStart,
        Launch::Default if mode == "attach" => Topology::AttachConnected,
        _ => Topology::Default,
    }
}

pub(crate) fn configured_launch(peer: &Peer) -> Topology {
    #[cfg(any(target_os = "macos", windows))]
    if let Some(home) = dirs::home_dir() {
        if let Ok((mode, multi, _)) = super::config::launch_settings(&home) {
            if let Some(kind) = crate::adapter::antigravity::launch::launch_with_start_mode(
                peer.view.pid,
                peer.view.born,
                multi,
            ) {
                return launch_topology(kind, &mode);
            }
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = peer;
    Topology::Default
}

pub(crate) fn assess_contract(peer: &Peer, launch: Topology, op: Operation) -> Compatibility {
    let platform = if cfg!(target_os = "macos") {
        Platform::Mac
    } else if cfg!(windows) {
        Platform::Windows
    } else {
        Platform::Other
    };
    contract_on(platform, peer, launch, op)
}

fn contract_on(platform: Platform, peer: &Peer, launch: Topology, op: Operation) -> Compatibility {
    use Compatibility::*;
    if op != Operation::Send || !connected_launch(launch) {
        return Unknown;
    }
    let b = &peer.binding;
    if peer.facts.interactive == Some(false) || peer.facts.record == Some(false) {
        return Incompatible;
    }
    if peer.facts.interactive != Some(true)
        || peer.facts.record != Some(true)
        || b.client_version < semver::Version::new(1, 5, 32)
    {
        return Unknown;
    }
    let same_image = b.client_version == b.service_version && b.installed == b.mapped;
    match platform {
        // 两平台都必须由本机的签名、映像、精确出生、双向连接、实际参数与正式输入独立成立。
        Platform::Mac | Platform::Windows if same_image => DevOnly,
        // AG-S07–09：同一共享服务和原根的交互首句，正式 USER_INPUT/DONE 可核对；
        // AG-R6-01/02/06：签名映像、交互语义、现有连接仍须逐次复核，禁止借给其他平台或操作。
        Platform::Mac
            if matches!(launch, Topology::AutoStart | Topology::ExplicitServer)
                && b.client_version == semver::Version::new(1, 6, 4)
                && b.service_version == semver::Version::new(1, 6, 1)
                && peer.facts.current_input.is_some()
                && peer.facts.migration_verified
                && b.installed != b.mapped =>
        {
            DevOnly
        }
        _ => Unknown,
    }
}

pub(crate) fn observed_contract(peer: &Peer, launch: Topology, op: Operation) -> Compatibility {
    use super::trace::{Outcome, Trace};
    let span = Trace::current().begin("A3.05");
    let result = assess_contract(peer, launch, op);
    if let Some(reason) = result.refusal() {
        span.end(Outcome::Blocked, reason);
    } else {
        span.ok();
    }
    result
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Blocked {
    UnverifiedPlatform,
    NoBoundService,
    MissingConditionalSubmit,
    UnverifiedOperation,
    StaleTarget,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct ObjectVersion {
    id: String,
    revision: String,
}
impl ObjectVersion {
    pub(crate) fn new(id: String, revision: String) -> Option<Self> {
        (!id.trim().is_empty() && !revision.trim().is_empty()).then_some(Self { id, revision })
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Target {
    pub peer: Peer,
    pub order: u64,
    pub program: [u8; 32],
    pub workspace: [u8; 32],
    pub host: String,
    pub device: String,
    pub pairing: u64,
    pub listener: u64,
    pub settings: u64,
    pub turn: String,
    pub object: Option<ObjectVersion>,
    pub launch: Topology,
    pub op: Operation,
}

pub(crate) struct Proof {
    scope: bool,
    before_effect: bool,
    correlated: bool,
    no_replay: bool,
    live: bool,
}
impl Target {
    /// 稳定目标身份：主机/设备/配对/监听/设置、原窗与服务（pid+精确出生）、会话根、
    /// 程序/工作区身份、真实回合与操作。普通状态行刷新只推进 `order`，不属于身份。
    pub(crate) fn same_identity(&self, other: &Target) -> bool {
        self.peer == other.peer
            && self.peer.facts.window.install_epoch == other.peer.facts.window.install_epoch
            && self.peer.facts.window.config_revision == other.peer.facts.window.config_revision
            && self.peer.facts.window.record_id == other.peer.facts.window.record_id
            && self.peer.facts.window.input_order == other.peer.facts.window.input_order
            && self.program == other.program
            && self.workspace == other.workspace
            && self.host == other.host
            && self.device == other.device
            && self.pairing == other.pairing
            && self.listener == other.listener
            && self.settings == other.settings
            && self.turn == other.turn
            && self.object == other.object
            && self.launch == other.launch
            && self.op == other.op
    }
    /// 同一稳定目标且观察顺序未倒退。
    pub(crate) fn same_or_refreshed(&self, other: &Target) -> bool {
        self.same_identity(other) && other.order >= self.order
    }
}

/// 启动前资格核验凭证：只有 `verify_dev_launch` 等核验路径能构造；`launch_dev` 接受凭证而非裸布尔。
#[derive(Clone, Debug)]
pub(crate) struct LaunchGrant {
    target: Target,
}
impl LaunchGrant {
    pub(crate) fn verified(target: Target) -> Self {
        Self { target }
    }
    pub(crate) fn target(&self) -> &Target {
        &self.target
    }
    /// 再次确认凭证目标本身满足开发实测发送形态（不信任调用方传入的布尔值）。
    pub(crate) fn permits(&self) -> bool {
        self.target.op == Operation::Send
            && self.target.object.is_none()
            && connected_launch(self.target.launch)
            && self.target.peer.facts.window.refusal.is_none()
    }
}

impl Proof {
    #[cfg(test)]
    pub(crate) fn for_test(
        scope: bool,
        before_effect: bool,
        correlated: bool,
        no_replay: bool,
        live: bool,
    ) -> Self {
        Self {
            scope,
            before_effect,
            correlated,
            no_replay,
            live,
        }
    }
    pub(crate) fn permits(&self) -> bool {
        self.scope && self.before_effect && self.correlated && self.no_replay && self.live
    }
    /// 开发实测准入：只要求目标范围、不重放与在场；`before_effect`（宿主条件提交）
    /// 与 `correlated`（唯一原生动作关联）仍为假，界面必须如实提示这两项限制。
    pub(crate) fn dev_permits(&self) -> bool {
        self.scope && self.no_replay && self.live
    }
}

/// 已连接共享服务的启动形态：开发实测只对这些形态开放普通文本发送。
pub(crate) fn connected_launch(launch: Topology) -> bool {
    matches!(
        launch,
        Topology::AttachConnected | Topology::AutoStart | Topology::ExplicitServer
    )
}

fn review(platform: Platform, launch: Topology, op: Operation) -> Result<Proof, Blocked> {
    use Operation::*;
    use Topology::*;
    match (platform, launch, op) {
        (Platform::Windows | Platform::Other, _, _) => Err(Blocked::UnverifiedPlatform),
        (Platform::Mac, Default | AttachAbsent | Independent, _) => Err(Blocked::NoBoundService),
        (Platform::Mac, AttachConnected | AutoStart | ExplicitServer | AgentView, Send) => {
            Err(Blocked::MissingConditionalSubmit)
        }
        (
            Platform::Mac,
            _,
            Queue | Attach | Approve | Reject | Answer | Mode | AcceptPlan | ReturnPlan | Stop
            | Steer,
        ) => Err(Blocked::UnverifiedOperation),
    }
}

fn local_review(launch: Topology, op: Operation) -> Result<Proof, Blocked> {
    let platform = if cfg!(target_os = "macos") {
        Platform::Mac
    } else if cfg!(windows) {
        Platform::Windows
    } else {
        Platform::Other
    };
    review(platform, launch, op)
}

/// 供只读视图解释拒绝原因。没有阻断原因也不能当作提交凭证。
pub(crate) fn blocked(launch: Topology, op: Operation) -> Option<Blocked> {
    local_review(launch, op).err()
}

/// 由实际消费端在独占提交区间内取得，eligible 是该操作自身的实时前提。
pub(crate) struct Observation<'a> {
    pub current: &'a Target,
    pub order: u64,
    pub connected: bool,
    pub authorized: bool,
    pub eligible: bool,
}

/// 仅供具备原子条件提交契约的消费端内部使用。不能返回可跨时刻缓存的许可。
pub(crate) fn conditional_submit<T>(
    expected: &Target,
    observed: Observation<'_>,
    effect: impl FnOnce() -> T,
) -> Result<T, Blocked> {
    let proof = local_review(expected.launch, expected.op)?;
    consume(proof, expected, observed, effect)
}

/// 开发实测准入：由桌面用户显式启用且仅对选定测试设备与原 CLI 会话生效。
/// 不伪造宿主条件提交或唯一动作关联（两者保持 false）；`dev_authorized` 必须来自
/// 桌面保存的授权记录，不能由 HTTP 参数或测试替身注入。
/// 生产路径：凭证由启动前核验路径构造，不接受裸布尔授权。
pub(crate) fn dev_submit_authorized<T>(
    grant: &LaunchGrant,
    observed: Observation<'_>,
    effect: impl FnOnce() -> T,
) -> Result<T, Blocked> {
    if !grant.permits() {
        return Err(Blocked::UnverifiedPlatform);
    }
    let proof = Proof {
        scope: true,
        before_effect: false,
        correlated: false,
        no_replay: true,
        live: true,
    };
    consume_dev(proof, grant.target(), observed, effect)
}

#[cfg(any(test, debug_assertions))]
pub(crate) fn dev_submit<T>(
    expected: &Target,
    observed: Observation<'_>,
    dev_authorized: bool,
    effect: impl FnOnce() -> T,
) -> Result<T, Blocked> {
    if !dev_authorized
        || expected.op != Operation::Send
        || expected.object.is_some()
        || !connected_launch(expected.launch)
    {
        return Err(Blocked::UnverifiedPlatform);
    }
    let proof = Proof {
        scope: true,
        before_effect: false,
        correlated: false,
        no_replay: true,
        live: true,
    };
    consume_dev(proof, expected, observed, effect)
}

fn consume_dev<T>(
    mut proof: Proof,
    expected: &Target,
    observed: Observation<'_>,
    effect: impl FnOnce() -> T,
) -> Result<T, Blocked> {
    // 前后观察的稳定身份可以相同，当前窗口仍可能已失去本次写资格。
    proof.scope &= expected.same_identity(observed.current)
        && expected.peer.facts.window.refusal.is_none()
        && observed.current.peer.facts.window.refusal.is_none();
    // 稳定身份与在场条件必须成立；普通状态行刷新只推进 order，不使目标失效。
    // 倒退的 order 视为迟到旧帧，不能覆盖当前可信观察。
    proof.live &= expected.order <= observed.order
        && observed.current.peer.accepts_order(observed.order)
        && observed.authorized
        && observed.connected
        && observed.eligible;
    if !admit(
        ProcessForm::Cli,
        expected.op,
        observed.connected,
        proof.dev_permits(),
    ) {
        return Err(Blocked::StaleTarget);
    }
    Ok(effect())
}

fn consume<T>(
    mut proof: Proof,
    expected: &Target,
    observed: Observation<'_>,
    effect: impl FnOnce() -> T,
) -> Result<T, Blocked> {
    proof.scope &= expected.same_identity(observed.current);
    // 稳定身份与在场条件必须成立；普通状态行刷新只推进 order，不使目标失效。
    // 倒退的 order 视为迟到旧帧，不能覆盖当前可信观察。
    proof.live &= expected.order <= observed.order
        && observed.current.peer.accepts_order(observed.order)
        && observed.authorized
        && observed.connected
        && observed.eligible;
    if !admit(
        ProcessForm::Cli,
        expected.op,
        observed.connected,
        proof.permits(),
    ) {
        return Err(Blocked::StaleTarget);
    }
    Ok(effect())
}

#[cfg(test)]
struct Endpoint {
    current: Target,
    connected: bool,
    authorized: bool,
    idle: bool,
    order: u64,
    attempted: std::collections::HashSet<u64>,
    records: Vec<(Target, Option<u64>, &'static str)>,
}
#[cfg(test)]
impl Endpoint {
    fn new(current: Target) -> Self {
        Self {
            current,
            connected: true,
            authorized: true,
            idle: true,
            order: 20,
            attempted: Default::default(),
            records: vec![],
        }
    }
    fn submit(&mut self, expected: &Target, id: u64, barrier: &dyn Fn(&mut Self)) -> bool {
        if expected != &self.current || !self.connected || !self.authorized || !self.idle {
            return false;
        }
        barrier(self);
        // 模拟消费端独占 self 直到正式写入。仅模拟 auto-start 空闲文本契约。
        let proof = Proof {
            scope: expected.launch == Topology::AutoStart && expected.op == Operation::Send,
            before_effect: true,
            correlated: true,
            no_replay: !self.attempted.contains(&id),
            live: true,
        };
        let current = &self.current;
        consume(
            proof,
            expected,
            Observation {
                current,
                order: self.order,
                connected: self.connected,
                authorized: self.authorized,
                eligible: self.idle,
            },
            || {
                self.attempted.insert(id);
                self.records.push((current.clone(), Some(id), "same"));
            },
        )
        .is_ok()
    }
    fn confirmed(&self, target: &Target, id: u64) -> bool {
        self.records
            .iter()
            .filter(|(t, action, _)| t == target && *action == Some(id))
            .count()
            == 1
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::antigravity_control::peer::ProcessKey;

    #[test]
    fn agy_p4_t10_after_only() {
        let mut p = Proof {
            scope: true,
            before_effect: false,
            correlated: true,
            no_replay: true,
            live: true,
        };
        assert!(!p.permits());
        p.before_effect = true;
        assert!(p.permits());
        p.correlated = false;
        assert!(!p.permits());
    }

    pub(super) fn target() -> Target {
        Target {
            peer: Peer {
                facts: Default::default(),
                binding: crate::services::antigravity_control::peer::PeerBinding::fixture(),
                view: ProcessKey { pid: 2, born: 11 },
                service: ProcessKey { pid: 1, born: 10 },
                root: "A".into(),
                cwd: "/project".into(),
            },
            order: 20,
            program: [1; 32],
            workspace: [2; 32],
            host: "host".into(),
            device: "device".into(),
            pairing: 1,
            listener: 1,
            settings: 1,
            turn: "turn".into(),
            object: None,
            launch: Topology::AutoStart,
            op: Operation::Send,
        }
    }

    #[test]
    fn agy_r6_t05_platform_and_operation_scope() {
        use Compatibility::*;
        let mut peer = target().peer;
        peer.facts.interactive = Some(true);
        peer.facts.record = Some(true);
        let check = |platform, p: &Peer, op| contract_on(platform, p, Topology::AutoStart, op);
        for platform in [Platform::Mac, Platform::Windows] {
            assert_eq!(check(platform, &peer, Operation::Send), DevOnly);
            assert_eq!(check(platform, &peer, Operation::Approve), Unknown);
        }
        assert_eq!(check(Platform::Other, &peer, Operation::Send), Unknown);
        peer.binding.client_version = semver::Version::new(1, 6, 4);
        assert_eq!(check(Platform::Mac, &peer, Operation::Send), Unknown);
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("verified");
        std::fs::write(&image, b"fixture").unwrap();
        peer.binding.installed = crate::services::antigravity_quota::VerifiedCli::pin(image)
            .unwrap()
            .stamp;
        assert_eq!(check(Platform::Mac, &peer, Operation::Send), Unknown);
        peer.facts.migration_verified = true;
        peer.facts.current_input = Some((1, 42));
        assert_eq!(check(Platform::Mac, &peer, Operation::Send), DevOnly);
        assert_eq!(check(Platform::Windows, &peer, Operation::Send), Unknown);
        assert_eq!(check(Platform::Mac, &peer, Operation::Approve), Unknown);
        peer.facts.record = None;
        assert_eq!(check(Platform::Mac, &peer, Operation::Send), Unknown);
    }

    #[test]
    fn agy_r6_t07_f2_read_identity_does_not_authorize_delivery() {
        let old = target();
        let mut now = old.clone();
        now.peer.facts.window.refusal = Some("contract_unknown");
        assert!(!LaunchGrant::verified(now.clone()).permits());
        let current = Observation {
            current: &now,
            order: now.order,
            connected: true,
            authorized: true,
            eligible: true,
        };
        assert!(dev_submit(&old, current, true, || panic!("refused window executed")).is_err());
    }

    #[test]
    fn agy_r6_t07_f1_agent_view_never_grants_effect() {
        let mut t = target();
        t.launch = Topology::AgentView;
        t.peer.facts.record = Some(true);
        t.peer.facts.interactive = Some(true);
        for platform in [Platform::Mac, Platform::Windows] {
            assert_eq!(
                contract_on(platform, &t.peer, t.launch, Operation::Send),
                Compatibility::Unknown
            );
        }
        assert!(!LaunchGrant::verified(t.clone()).permits());
        assert!(dev_submit(
            &t,
            Observation {
                current: &t,
                connected: true,
                authorized: true,
                order: t.order,
                eligible: true
            },
            true,
            || panic!("unexpected Agent View effect")
        )
        .is_err());
    }

    #[test]
    fn agy_p4_t10_barrier() {
        let changes: &[fn(&mut Endpoint)] = &[
            |e| e.connected = false,
            |e| e.current.peer.service.born += 1,
            |e| e.current.peer.service.pid += 1,
            |e| e.current.peer.view.pid += 1,
            |e| e.current.peer.view.born += 1,
            |e| e.current.peer.root = "B".into(),
            |e| e.current.peer.cwd = "/other".into(),
            |e| e.current.workspace[0] += 1,
            |e| e.current.program[0] += 1,
            |e| e.current.host.push('x'),
            |e| e.current.device.push('x'),
            |e| e.current.pairing += 1,
            |e| e.current.listener += 1,
            |e| e.current.settings += 1,
            |e| e.current.turn.push('x'),
            |e| e.current.object = ObjectVersion::new("req".into(), "2".into()),
            |e| e.current.op = Operation::Approve,
            |e| e.current.launch = Topology::AttachConnected,
            |e| e.authorized = false,
            |e| e.idle = false,
            |e| e.order = 10,
        ];
        for (i, change) in changes.iter().enumerate() {
            let mut end = Endpoint::new(target());
            assert!(!end.submit(&target(), 1, change), "{i}");
            assert!(end.records.is_empty(), "{i}");
        }
    }

    #[test]
    fn agy_p4_t10_identical_and_lost_receipt() {
        let mut end = Endpoint::new(target());
        end.records.push((target(), None, "same"));
        assert!(!end.confirmed(&target(), 1));
        assert!(end.submit(&target(), 1, &|_| {}));
        assert!(!end.submit(&target(), 1, &|_| {}));
        assert_eq!(end.records.len(), 2);
        assert!(end.confirmed(&target(), 1));
        assert!(!end.confirmed(&target(), 2));
        let mut other = target();
        other.peer.root = "B".into();
        assert!(!end.confirmed(&other, 1));
        other = target();
        other.peer.service.born += 1;
        assert!(!end.confirmed(&other, 1));
    }

    #[test]
    fn agy_p4_t10_all_closed() {
        use Operation::*;
        for platform in [Platform::Mac, Platform::Windows] {
            for launch in [
                Topology::Default,
                Topology::AttachConnected,
                Topology::AttachAbsent,
                Topology::AutoStart,
                Topology::Independent,
                Topology::ExplicitServer,
                Topology::AgentView,
            ] {
                for op in [
                    Send, Queue, Attach, Approve, Reject, Answer, Mode, AcceptPlan, ReturnPlan,
                    Stop, Steer,
                ] {
                    assert!(review(platform, launch, op).is_err());
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn agy_p4_t10_production_does_not_call_effect() {
    let target = tests::target();
    assert!(blocked(target.launch, target.op).is_some());
    assert!(conditional_submit(
        &target,
        Observation {
            current: &target,
            order: 20,
            connected: true,
            authorized: true,
            eligible: true
        },
        || panic!("unexpected effect")
    )
    .is_err());
}

#[cfg(test)]
#[test]
fn agy_p4_t10_uncertain_without_record() {
    let target = tests::target();
    let mut end = Endpoint::new(target.clone());
    // 首次可能提交已登记，尚未出现正式记录。此时任何回执都不可推定没写。
    assert!(!end.submit(&target, 3, &|state| {
        state.attempted.insert(3);
    }));
    assert!(!end.confirmed(&target, 3));
    assert!(end.records.is_empty());
    // 模拟丢回执。调用方丢掉返回值，仅按原动作只读核对。
    let _ = end.submit(&target, 4, &|_| {});
    assert!(!end.submit(&target, 4, &|_| {}));
    assert!(end.confirmed(&target, 4));
    assert_eq!(end.records.len(), 1);
}

#[cfg(test)]
#[test]
fn agy_p4_t10_republished_same_target() {
    let target = tests::target();
    let mut end = Endpoint::new(target.clone());
    // 同窗口普通状态行刷新（order 前进）不是身份变化：仍允许原目标提交一次。
    assert!(end.submit(&target, 1, &|state| state.order += 1));
    assert_eq!(end.records.len(), 1);
    // 同动作重放不产生第二次效果。
    assert!(!end.submit(&target, 1, &|_| {}));
    assert_eq!(end.records.len(), 1);
}

#[cfg(test)]
#[test]
fn agy_p4_t10_opaque_revision() {
    let version = |r: &str| ObjectVersion::new("request".into(), r.into());
    assert!(version("").is_none());
    assert!(version(" ").is_none());
    assert_ne!(version("1"), version("01"));
    assert!(version("18446744073709551616/alpha").is_some());
    let mut expected = tests::target();
    expected.object = version("01");
    let mut end = Endpoint::new(expected.clone());
    assert!(!end.submit(&expected, 1, &|e| e.current.object = version("1")));
    assert!(end.records.is_empty());
}

#[cfg(test)]
#[test]
fn agy_p4_t13_order_equal_birth() {
    let mut t = tests::target();
    t.order = t.peer.service.born;
    let mut endpoint = Endpoint::new(t.clone());
    endpoint.order = t.order;
    assert!(!endpoint.submit(&t, 1, &|_| {}));
    assert!(endpoint.records.is_empty());
}

#[cfg(test)]
pub(crate) fn fixture_target() -> Target {
    tests::target()
}

#[cfg(test)]
pub(crate) fn fixture_effect<T>(
    expected: &Target,
    observed: Observation<'_>,
    effect: impl FnOnce() -> T,
) -> Result<T, Blocked> {
    consume(
        Proof {
            scope: expected.op == Operation::Send && expected.launch == Topology::AutoStart,
            before_effect: true,
            correlated: true,
            no_replay: true,
            live: true,
        },
        expected,
        observed,
        effect,
    )
}

#[cfg(test)]
mod dev_tests {
    use super::*;

    #[test]
    fn agy_r2_dev_proof_never_claims_formal_guarantees() {
        let p = Proof {
            scope: true,
            before_effect: false,
            correlated: false,
            no_replay: true,
            live: true,
        };
        assert!(!p.permits(), "formal permits must stay false");
        assert!(
            p.dev_permits(),
            "dev test admission only needs scope/no_replay/live"
        );
        let mut q = p;
        q.no_replay = false;
        assert!(!q.dev_permits());
        q = Proof {
            scope: true,
            before_effect: true,
            correlated: true,
            no_replay: true,
            live: true,
        };
        assert!(q.permits());
    }

    #[test]
    fn agy_r2_dev_submit_requires_authorization_and_connected_launch() {
        let t = tests::target();
        fn obs(current: &Target) -> Observation<'_> {
            Observation {
                current,
                order: current.order,
                connected: true,
                authorized: true,
                eligible: true,
            }
        }
        assert!(dev_submit(&t, obs(&t), false, || ()).is_err());
        assert!(dev_submit(&t, obs(&t), true, || ()).is_ok());
        let mut stale = t.clone();
        stale.peer.service.born += 1;
        assert!(dev_submit(&t, obs(&stale), true, || ()).is_err());
        let mut other = t.clone();
        other.launch = Topology::Independent;
        assert!(dev_submit(&other, obs(&other), true, || ()).is_err());
        // 正式准入路径保持拒绝（不因开发实测而放宽）。
        assert!(conditional_submit(&t, obs(&t), || ()).is_err());
    }
}
