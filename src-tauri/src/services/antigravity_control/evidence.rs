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

fn consume<T>(
    mut proof: Proof,
    expected: &Target,
    observed: Observation<'_>,
    effect: impl FnOnce() -> T,
) -> Result<T, Blocked> {
    proof.scope &= expected == observed.current;
    proof.live &= expected.order == observed.order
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
    assert!(!end.submit(&target, 1, &|state| state.order += 1));
    assert!(end.records.is_empty());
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
