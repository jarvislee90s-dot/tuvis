//! 只判定当前请求的单次决定和核对结论，不签发票据、不写 helper、不注册 provider。
#![cfg_attr(not(test), allow(dead_code))] // PB、PC 接线前保持纯规则模块可独立编译。

#[cfg(test)]
use super::evidence::Topology;
use super::{
    evidence::{connected_launch, ObjectVersion, Target},
    peer::ProcessKey,
    Operation,
};
use crate::session::ProcessForm;
use std::{net::SocketAddr, time::Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Hint,
    NativeCard,
    PreToolUse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    ApproveOnce,
    RejectOnce,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Blocked {
    HintOnly,
    NoNativeCardApi,
    NoWaitingCall,
    NotMainCli,
    DevOnly,
    OptInRequired,
    UnauthorizedDevice,
    UnverifiedBinding,
    StaleTarget,
    HelperDisconnected,
    Expired,
    CallChanged,
    CannotReview,
    RewritePossible,
    ContractUnknown,
}

#[derive(Clone, Copy)]
/// 只传受信调用快照。revision 由完整参数规范化后生成，绑定为 Target.object 的版本。
pub(crate) struct Call<'a> {
    pub target: &'a Target,
    pub service_image: [u8; 32],
    pub endpoint: SocketAddr,
    pub id: &'a str,
    pub tool: &'a str,
    pub step: u64,
    pub revision: &'a str,
}

#[derive(Clone, Copy)]
pub(crate) enum HelperSource<'a> {
    Service(&'a ProcessKey),
    Window(&'a ProcessKey),
}

#[derive(Clone, Copy)]
/// PB 从服务端和活连接重新取证，不反序列化手机提交的事实。
/// n2_verified 包含同配置根、已核验映像、唯一原窗、回合与真实双侧连接。
/// helper_source 来自核实的 helper 进程链。时间窗必须由等待端冻结，不在刷新时续期。
pub(crate) struct PreToolUse<'a> {
    pub n3: Option<N3<'a>>,
    pub connection: u64,
    pub expected: Call<'a>,
    pub current: Call<'a>,
    pub form: ProcessForm,
    pub conversation_id: &'a str,
    pub opted_in: bool,
    pub authorized_device: Option<&'a str>,
    pub n2_verified: bool,
    pub helper: &'a ProcessKey,
    pub connected_helper: Option<&'a ProcessKey>,
    pub helper_source: Option<HelperSource<'a>>,
    pub connected: bool,
    pub reviewable: bool,
    pub no_later_rewrite: bool,
    pub opened_at: Instant,
    pub expires_at: Instant,
    pub now: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Platform {
    Mac,
    Windows,
    Unsupported,
}

/// 仅供本服务的 PB 适配器从已验证的官方程序和当前 helper 原始输入提取。
/// 帮助只核实共享 CLI 形态，决定语义来自公开钩子协议和对应构建的独立核验。
#[derive(Clone, Copy)]
pub(super) struct VerifiedHook<'a> {
    pub call: Call<'a>,
    pub helper: &'a ProcessKey,
    pub connection: u64,
    pub opened_at: Instant,
    pub expires_at: Instant,
    pub help_program: [u8; 32],
    pub help: &'a str,
    pub event: &'a str,
    pub conversation_id: &'a str,
    pub root_id: Option<&'a str>,
    pub decision: &'a str,
}

/// 无反序列化入口。见证只对当前进程、连接、调用、平台和单次选择有效。
#[derive(Clone, Copy)]
pub(crate) struct N3<'a> {
    call: Call<'a>,
    helper: &'a ProcessKey,
    connection: u64,
    opened_at: Instant,
    expires_at: Instant,
    platform: Platform,
    choice: Choice,
}

impl Platform {
    fn local() -> Self {
        if cfg!(target_os = "macos") {
            Self::Mac
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Unsupported
        }
    }
}

impl<'a> N3<'a> {
    pub(super) fn from_verified_hook(hook: VerifiedHook<'a>) -> Option<Self> {
        let t = hook.call.target;
        let flag = |name| {
            hook.help
                .lines()
                .any(|line| line.split_whitespace().next() == Some(name))
        };
        if hook.help_program != t.program
            || !flag("--server")
            || !flag("--conversation")
            || hook.event != "PreToolUse"
            || hook.conversation_id != t.peer.root
            || hook
                .root_id
                .is_some_and(|root| root != hook.conversation_id)
            || hook.opened_at >= hook.expires_at
            || hook.connection == 0
        {
            return None;
        }
        let choice = match hook.decision {
            "auto_approve" => Choice::ApproveOnce,
            "deny" => Choice::RejectOnce,
            _ => return None,
        };
        hook.call.check(&hook.call, choice).ok()?;
        Some(Self {
            call: hook.call,
            helper: hook.helper,
            connection: hook.connection,
            opened_at: hook.opened_at,
            expires_at: hook.expires_at,
            platform: Platform::local(),
            choice,
        })
    }
}

/// 只允许原生提交端在实际派发时冻结独立决定引用，回读端不能补写。
/// 当前公开 PreToolUse 无此引用，故不向外提供从字符串或本地动作 ID 构造的入口。
#[derive(Clone, Copy)]
struct NativeDecisionRef<'a>(&'a str);

#[derive(Clone, Copy)]
pub(crate) struct Submission<'a> {
    source: Source,
    call: Call<'a>,
    choice: Choice,
    reference: Option<NativeDecisionRef<'a>>,
}

impl<'a> Submission<'a> {
    /// PB 仅在独占消费同一已核验的等待调用、写完对应决定后调用。
    pub(super) fn forwarded(n3: &N3<'a>) -> Self {
        Self {
            source: Source::PreToolUse,
            call: n3.call,
            choice: n3.choice,
            reference: None,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Receipt<'a> {
    Unknown,
    Forwarded,
    /// 回读只描述实际观察。缺少可信决定来源（含默认检查及本机操作）传 None。
    Formal {
        source: Option<Source>,
        observed_ref: &'a str,
        call: Call<'a>,
        decision: Choice,
        effect: Effect,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Effect {
    Executed,
    Blocked,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Unknown,
    Forwarded,
    Confirmed,
}

impl Blocked {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::HintOnly => "approval_hint_only",
            Self::NoNativeCardApi => "native_card_api_missing",
            Self::NoWaitingCall => "pre_tool_use_not_waiting",
            Self::NotMainCli => "main_cli_required",
            Self::DevOnly => "development_only",
            Self::OptInRequired => "pre_tool_use_disabled",
            Self::UnauthorizedDevice => "device_unauthorized",
            Self::UnverifiedBinding => "window_unverified",
            Self::StaleTarget => "stale_target",
            Self::HelperDisconnected => "helper_disconnected",
            Self::Expired => "approval_expired",
            Self::CallChanged => "tool_call_changed",
            Self::CannotReview => "tool_call_unreviewable",
            Self::RewritePossible => "tool_call_rewrite_possible",
            Self::ContractUnknown => "contract_unknown",
        }
    }
}

impl Call<'_> {
    fn check(&self, current: &Self, choice: Choice) -> Result<(), Blocked> {
        let t = self.target;
        let peer = &t.peer;
        // dispatch::turn_identity 的正式四段式，排除无用户输入的 root:0:0:… 兜底。
        let mut turn = t.turn.split(':');
        if turn.next() != Some(peer.root.as_str())
            || turn.next().and_then(|s| s.parse::<u64>().ok()).is_none()
            || turn.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0) == 0
            || turn.next().and_then(|s| s.parse::<u64>().ok()).is_none()
            || turn.next().is_some()
            || !connected_launch(t.launch)
            // 待决定本身可能忙。原窗形态、归属或回合证据缺失则不能借旧身份批准。
            || [t, current.target].iter().any(|target| !matches!(target.peer.facts.window.refusal,
                None | Some("decision_pending" | "window_busy")))
            || !peer.accepts_order(t.order)
            || peer.view.pid == peer.service.pid
            || peer.view.pid == 0
            || peer.view.born == 0
            || peer.service.pid == 0
            || peer.cwd.as_os_str().is_empty()
            || [&peer.root, &t.turn, &t.host, &t.device]
                .iter()
                .any(|s| s.trim().is_empty())
            || t.program == [0; 32]
            || t.workspace == [0; 32]
            || self.service_image == [0; 32]
            || !self.endpoint.ip().is_loopback()
            || self.endpoint.port() == 0
        {
            return Err(Blocked::UnverifiedBinding);
        }
        if !t.same_or_refreshed(current.target)
            || self.service_image != current.service_image
            || self.endpoint != current.endpoint
        {
            return Err(Blocked::StaleTarget);
        }
        let op = match choice {
            Choice::ApproveOnce => Operation::Approve,
            Choice::RejectOnce => Operation::Reject,
        };
        if t.op != op
            || t.object.is_none()
            || t.object != ObjectVersion::new(self.id.into(), self.revision.into())
            || self.tool.trim().is_empty()
            || self.tool != current.tool
            || self.id != current.id
            || self.step != current.step
            || self.revision != current.revision
        {
            return Err(Blocked::CallChanged);
        }
        Ok(())
    }
}

/// 仅做资格判定。PB 必须在同一等待调用的独占消费区复查，不能缓存此前的 Ok。
pub(crate) fn assess(
    source: Source,
    choice: Choice,
    live: Option<&PreToolUse<'_>>,
) -> Result<(), Blocked> {
    if source == Source::PreToolUse && !cfg!(debug_assertions) {
        return Err(Blocked::DevOnly);
    }
    let current = live.map(|p| PreToolUse {
        now: Instant::now(),
        ..*p
    });
    assess_for(Platform::local(), source, choice, current.as_ref())
}

fn assess_for(
    platform: Platform,
    source: Source,
    choice: Choice,
    live: Option<&PreToolUse<'_>>,
) -> Result<(), Blocked> {
    match source {
        Source::Hint => return Err(Blocked::HintOnly),
        Source::NativeCard => return Err(Blocked::NoNativeCardApi),
        Source::PreToolUse => {}
    }
    let live = live.ok_or(Blocked::NoWaitingCall)?;
    let t = live.expected.target;
    if live.form != ProcessForm::Cli || live.conversation_id != t.peer.root {
        return Err(Blocked::NotMainCli);
    }
    if !live.opted_in {
        return Err(Blocked::OptInRequired);
    }
    if live.authorized_device != Some(t.device.as_str()) {
        return Err(Blocked::UnauthorizedDevice);
    }
    if !live.n2_verified {
        return Err(Blocked::UnverifiedBinding);
    }
    live.expected.check(&live.current, choice)?;
    if !live.connected
        || live.connected_helper != Some(live.helper)
        || match live.helper_source {
            Some(HelperSource::Service(key)) => key != &t.peer.service,
            Some(HelperSource::Window(key)) => key != &t.peer.view,
            None => true,
        }
        || live.helper.pid == 0
        || live.helper.born < t.peer.service.born
        || [t.peer.service.pid, t.peer.view.pid].contains(&live.helper.pid)
    {
        return Err(Blocked::HelperDisconnected);
    }
    if live.now < live.opened_at || live.now >= live.expires_at {
        return Err(Blocked::Expired);
    }
    if !live.reviewable {
        return Err(Blocked::CannotReview);
    }
    if !live.no_later_rewrite {
        return Err(Blocked::RewritePossible);
    }
    let n3 = live.n3.ok_or(Blocked::ContractUnknown)?;
    if live.opened_at != n3.opened_at || live.expires_at != n3.expires_at {
        return Err(Blocked::Expired);
    }
    if platform == Platform::Unsupported
        || n3.platform != platform
        || n3.choice != choice
        || n3.helper != live.helper
        || n3.connection != live.connection
        || n3.call.check(&live.current, choice).is_err()
    {
        return Err(Blocked::ContractUnknown);
    }
    Ok(())
}

/// stdout 写完仅表示已转交。仅有 PostToolUse、卡消失或请求超时均不能证明决定。
pub(crate) fn reconcile(submission: Option<&Submission<'_>>, evidence: Receipt<'_>) -> Outcome {
    let Some(sent) = submission else {
        return Outcome::Unknown;
    };
    if sent.source != Source::PreToolUse {
        return Outcome::Unknown;
    }
    match evidence {
        Receipt::Forwarded => Outcome::Forwarded,
        Receipt::Formal {
            source,
            observed_ref,
            call,
            decision,
            effect,
        } if source == Some(sent.source)
            && sent.reference.is_some_and(|reference| {
                !reference.0.trim().is_empty()
                    && reference.0.trim() != sent.call.id.trim()
                    && reference.0 == observed_ref
            })
            && decision == sent.choice
            && sent.call.check(&call, decision).is_ok()
            && matches!(
                (decision, effect),
                (Choice::ApproveOnce, Effect::Executed) | (Choice::RejectOnce, Effect::Blocked)
            ) =>
        {
            Outcome::Confirmed
        }
        _ => Outcome::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::super::peer::Peer;
    use super::*;
    use std::time::Duration;
    use Choice::{ApproveOnce, RejectOnce};

    fn target(op: Operation) -> Target {
        Target {
            peer: Peer {
                facts: Default::default(),
                binding: crate::services::antigravity_control::peer::PeerBinding::fixture(),
                view: ProcessKey { pid: 1, born: 11 },
                service: ProcessKey { pid: 2, born: 12 },
                root: "root".into(),
                cwd: "/synthetic".into(),
            },
            order: 20,
            program: [1; 32],
            workspace: [2; 32],
            host: "host".into(),
            device: "phone".into(),
            pairing: 1,
            listener: 2,
            settings: 3,
            turn: "root:0:12:1".into(),
            object: ObjectVersion::new("call".into(), "rev".into()),
            launch: Topology::AttachConnected,
            op,
        }
    }

    fn call(target: &Target) -> Call<'_> {
        Call {
            target,
            service_image: [3; 32],
            endpoint: "127.0.0.1:4501".parse().unwrap(),
            id: "call",
            tool: "read_file",
            step: 0,
            revision: "rev",
        }
    }

    const HELPER: ProcessKey = ProcessKey { pid: 3, born: 13 };
    fn waiting(target: &Target) -> PreToolUse<'_> {
        let now = Instant::now();
        PreToolUse {
            n3: None,
            connection: 42,
            expected: call(target),
            current: call(target),
            form: ProcessForm::Cli,
            conversation_id: "root",
            opted_in: true,
            authorized_device: Some("phone"),
            n2_verified: true,
            helper: &HELPER,
            connected_helper: Some(&HELPER),
            helper_source: Some(HelperSource::Service(&target.peer.service)),
            connected: true,
            reviewable: true,
            no_later_rewrite: true,
            opened_at: now,
            expires_at: now + Duration::from_secs(1),
            now,
        }
    }

    fn hook<'a>(t: &'a Target, decision: &'a str, live: &PreToolUse<'_>) -> VerifiedHook<'a> {
        VerifiedHook {
            call: call(t),
            helper: &HELPER,
            connection: 42,
            opened_at: live.opened_at,
            expires_at: live.expires_at,
            help_program: t.program,
            help: "Usage of agy:\n  --server  attach\n  --conversation  resume\n",
            event: "PreToolUse",
            conversation_id: "root",
            root_id: Some("root"),
            decision,
        }
    }

    #[test]
    fn agy_r6_t07_f2_read_identity_does_not_authorize_a_multi_session_default() {
        for platform in [Platform::Mac, Platform::Windows] {
            for (op, choice) in [
                (Operation::Approve, ApproveOnce),
                (Operation::Reject, RejectOnce),
            ] {
                let mut original = target(op);
                original.launch = Topology::AutoStart;
                original.peer.facts.window.refusal = Some("decision_pending");
                let mut current = original.clone();
                let mut live = witnessed(&original, platform, choice);
                assert!(assess_for(platform, Source::PreToolUse, choice, Some(&live)).is_ok());
                current.peer.facts.window.refusal = Some("contract_unknown");
                live.current = call(&current);
                assert_eq!(
                    assess_for(platform, Source::PreToolUse, choice, Some(&live)),
                    Err(Blocked::UnverifiedBinding)
                );
            }
        }
    }

    #[test]
    fn agy_r6_t07_f1_agent_view_has_no_approval_contract() {
        for platform in [Platform::Mac, Platform::Windows] {
            for (op, choice) in [
                (Operation::Approve, ApproveOnce),
                (Operation::Reject, RejectOnce),
            ] {
                let mut t = target(op);
                t.launch = Topology::AgentView;
                let live = witnessed(&t, platform, choice);
                assert_eq!(
                    assess_for(platform, Source::PreToolUse, choice, Some(&live)),
                    Err(Blocked::UnverifiedBinding)
                );
            }
        }
    }

    #[test]
    fn agy_r6_ap01_rejects_unknown_turn_and_dead_service() {
        for turn in [
            "root:0:0",
            "root:0:0:5:42:1",
            "root:0:0:5",
            "other:0:12:1",
            "not-a-turn",
        ] {
            let mut t = target(Operation::Approve);
            t.turn = turn.into();
            assert_eq!(check(&waiting(&t)), Err(Blocked::UnverifiedBinding));
        }
        let mut t = target(Operation::Approve);
        t.peer.service.born = 0;
        assert_eq!(check(&waiting(&t)), Err(Blocked::UnverifiedBinding));
    }

    #[test]
    fn agy_r6_ap02_real_entry_accepts_verified_dynamic_scope_only_in_dev() {
        for (op, choice, decision) in [
            (Operation::Approve, ApproveOnce, "auto_approve"),
            (Operation::Reject, RejectOnce, "deny"),
        ] {
            let mut t = target(op);
            t.program = [24; 32];
            let mut live = waiting(&t);
            let observed = hook(&t, decision, &live);
            live.n3 = N3::from_verified_hook(observed);
            let assess_live = |p: &PreToolUse<'_>| assess(Source::PreToolUse, choice, Some(p));
            if cfg!(debug_assertions) {
                if cfg!(any(target_os = "macos", windows)) {
                    assert_eq!(assess_live(&live), Ok(()));
                } else {
                    assert_eq!(assess_live(&live), Err(Blocked::ContractUnknown));
                }
            } else {
                assert_eq!(assess_live(&live), Err(Blocked::DevOnly));
            }
            for changed in [
                VerifiedHook {
                    event: "PostToolUse",
                    ..observed
                },
                VerifiedHook {
                    root_id: Some("parent"),
                    ..observed
                },
                VerifiedHook {
                    conversation_id: "child",
                    ..observed
                },
                VerifiedHook {
                    decision: "allow",
                    ..observed
                },
                VerifiedHook {
                    decision: "always",
                    ..observed
                },
                VerifiedHook {
                    help_program: [32; 32],
                    ..observed
                },
                VerifiedHook {
                    help: "--server-fake --conversation",
                    ..observed
                },
                VerifiedHook {
                    connection: 0,
                    ..observed
                },
            ] {
                assert!(N3::from_verified_hook(changed).is_none());
            }
            assert!(assess_live(&PreToolUse {
                connection: 43,
                ..live
            })
            .is_err());
            assert!(assess_live(&PreToolUse { n3: None, ..live }).is_err());
        }
    }

    fn witnessed(target: &Target, platform: Platform, choice: Choice) -> PreToolUse<'_> {
        let mut live = waiting(target);
        live.n3 = Some(N3 {
            call: call(target),
            helper: &HELPER,
            connection: 42,
            opened_at: live.opened_at,
            expires_at: live.expires_at,
            platform,
            choice,
        });
        live
    }

    fn check(request: &PreToolUse<'_>) -> Result<(), Blocked> {
        assess_for(
            Platform::Mac,
            Source::PreToolUse,
            ApproveOnce,
            Some(request),
        )
    }

    #[test]
    fn agy_r6_ap01_display_and_existing_card_are_never_pre_tool_decisions() {
        for (op, choice) in [
            (Operation::Approve, ApproveOnce),
            (Operation::Reject, RejectOnce),
        ] {
            let t = target(op);
            for platform in [Platform::Mac, Platform::Windows] {
                let live = witnessed(&t, platform, choice);
                for (source, code) in [
                    (Source::Hint, "approval_hint_only"),
                    (Source::NativeCard, "native_card_api_missing"),
                ] {
                    assert_eq!(
                        assess(source, choice, Some(&live)).unwrap_err().code(),
                        code
                    );
                }
                assert_eq!(
                    assess_for(platform, Source::PreToolUse, choice, None),
                    Err(Blocked::NoWaitingCall)
                );
                assert_eq!(
                    assess_for(platform, Source::PreToolUse, choice, Some(&waiting(&t))),
                    Err(Blocked::ContractUnknown)
                );
            }
        }
    }

    #[test]
    fn agy_r6_ap01_dev_approval_requires_all_live_facts() {
        let target = target(Operation::Approve);
        let live = witnessed(&target, Platform::Mac, ApproveOnce);
        let wrong_birth = ProcessKey { pid: 3, born: 14 };
        for (request, reason) in [
            (
                PreToolUse {
                    form: ProcessForm::App,
                    ..live
                },
                Blocked::NotMainCli,
            ),
            (
                PreToolUse {
                    conversation_id: "child",
                    ..live
                },
                Blocked::NotMainCli,
            ),
            (
                PreToolUse {
                    opted_in: false,
                    ..live
                },
                Blocked::OptInRequired,
            ),
            (
                PreToolUse {
                    authorized_device: None,
                    ..live
                },
                Blocked::UnauthorizedDevice,
            ),
            (
                PreToolUse {
                    authorized_device: Some("B"),
                    ..live
                },
                Blocked::UnauthorizedDevice,
            ),
            (
                PreToolUse {
                    n2_verified: false,
                    ..live
                },
                Blocked::UnverifiedBinding,
            ),
            (
                PreToolUse {
                    connected: false,
                    ..live
                },
                Blocked::HelperDisconnected,
            ),
            (
                PreToolUse {
                    connected_helper: Some(&wrong_birth),
                    ..live
                },
                Blocked::HelperDisconnected,
            ),
            (
                PreToolUse {
                    helper_source: None,
                    ..live
                },
                Blocked::HelperDisconnected,
            ),
            (
                PreToolUse {
                    now: live.expires_at,
                    ..live
                },
                Blocked::Expired,
            ),
            (
                PreToolUse {
                    opened_at: live.expires_at,
                    ..live
                },
                Blocked::Expired,
            ),
            (
                PreToolUse {
                    reviewable: false,
                    ..live
                },
                Blocked::CannotReview,
            ),
            (
                PreToolUse {
                    no_later_rewrite: false,
                    ..live
                },
                Blocked::RewritePossible,
            ),
        ] {
            assert_eq!(check(&request), Err(reason));
        }
    }

    #[test]
    fn agy_r6_ap01_refresh_cannot_extend_the_original_deadline() {
        let t = target(Operation::Approve);
        let live = witnessed(&t, Platform::Mac, ApproveOnce);
        assert_eq!(check(&live), Ok(()));
        let renewed = PreToolUse {
            now: live.expires_at,
            expires_at: live.expires_at + Duration::from_secs(2),
            ..live
        };
        assert_eq!(check(&renewed), Err(Blocked::Expired));
    }

    #[test]
    fn agy_r6_ap01_stale_or_incomplete_target_is_read_only() {
        let mut original = target(Operation::Approve);
        let mut current = original.clone();
        current.order += 1;
        let mut live = witnessed(&original, Platform::Mac, ApproveOnce);
        live.current = call(&current);
        assert_eq!(check(&live), Ok(()));
        for change in [
            (|t: &mut Target| t.peer.view.born += 1) as fn(&mut Target),
            |t| t.peer.service.born += 1,
            |t| t.peer.root = "B".into(),
            |t| t.turn = "other".into(),
            |t| t.listener += 1,
            |t| t.settings += 1,
            |t| t.pairing += 1,
            |t| t.device = "new".into(),
            |t| t.order -= 1,
            |t| t.object = ObjectVersion::new("call".into(), "modified".into()),
        ] {
            let mut changed = original.clone();
            change(&mut changed);
            assert!(check(&PreToolUse {
                current: call(&changed),
                ..live
            })
            .is_err());
        }
        original.turn.clear();
        assert_eq!(check(&waiting(&original)), Err(Blocked::UnverifiedBinding));
    }

    #[test]
    fn agy_r6_ap02_contract_is_scoped_to_platform_tool_program_and_choice() {
        for platform in [Platform::Mac, Platform::Windows] {
            for (op, choice) in [
                (Operation::Approve, ApproveOnce),
                (Operation::Reject, RejectOnce),
            ] {
                let t = target(op);
                let live = witnessed(&t, platform, choice);
                let n3 = live.n3.unwrap();
                let decide = |n3| {
                    assess_for(
                        platform,
                        Source::PreToolUse,
                        choice,
                        Some(&PreToolUse {
                            n3: Some(n3),
                            ..live
                        }),
                    )
                };
                assert_eq!(decide(n3), Ok(()));
                let mut other = t.clone();
                other.host = "B".into();
                let mut replaced = t.clone();
                replaced.program = [9; 32];
                let mut topology = t.clone();
                topology.launch = Topology::ExplicitServer;
                let wrong_birth = ProcessKey { pid: 3, born: 17 };
                for mismatch in [
                    N3 {
                        platform: if platform == Platform::Mac {
                            Platform::Windows
                        } else {
                            Platform::Mac
                        },
                        ..n3
                    },
                    N3 {
                        choice: if choice == ApproveOnce {
                            RejectOnce
                        } else {
                            ApproveOnce
                        },
                        ..n3
                    },
                    N3 {
                        call: call(&other),
                        ..n3
                    },
                    N3 {
                        call: call(&replaced),
                        ..n3
                    },
                    N3 {
                        call: call(&topology),
                        ..n3
                    },
                    N3 {
                        call: Call {
                            service_image: [8; 32],
                            ..n3.call
                        },
                        ..n3
                    },
                    N3 {
                        call: Call {
                            tool: "run_command",
                            ..n3.call
                        },
                        ..n3
                    },
                    N3 {
                        helper: &wrong_birth,
                        ..n3
                    },
                    N3 {
                        connection: 15,
                        ..n3
                    },
                ] {
                    assert_eq!(decide(mismatch), Err(Blocked::ContractUnknown));
                }
            }
        }
        let target = target(Operation::Reject);
        assert!(check(&witnessed(&target, Platform::Mac, ApproveOnce)).is_err());
    }

    #[test]
    fn agy_r6_ap02_original_tool_call_cannot_be_replaced() {
        let target = target(Operation::Approve);
        let live = witnessed(&target, Platform::Mac, ApproveOnce);
        let frozen = live.expected;
        assert_eq!(check(&live), Ok(()));
        for changed in [
            Call {
                id: "other",
                ..frozen
            },
            Call {
                tool: "write_file",
                ..frozen
            },
            Call { step: 1, ..frozen },
            Call {
                revision: "changed",
                ..frozen
            },
            Call {
                endpoint: "127.0.0.1:4502".parse().unwrap(),
                ..frozen
            },
            Call {
                service_image: [4; 32],
                ..frozen
            },
        ] {
            assert!(check(&PreToolUse {
                current: changed,
                ..live
            })
            .is_err());
            let other = Receipt::Formal {
                source: Some(Source::PreToolUse),
                observed_ref: "ref",
                call: changed,
                decision: ApproveOnce,
                effect: Effect::Executed,
            };
            let sent = submitted(frozen, ApproveOnce, "ref");
            assert_eq!(reconcile(Some(&sent), other), Outcome::Unknown);
        }
        let spoof = Call {
            id: "different",
            ..frozen
        };
        assert!(check(&PreToolUse {
            expected: spoof,
            current: spoof,
            ..live
        })
        .is_err());
    }

    // 合成上游具备独立决定回执的情形。真实 helper 无该能力。
    fn submitted<'a>(call: Call<'a>, choice: Choice, reference: &'a str) -> Submission<'a> {
        Submission {
            source: Source::PreToolUse,
            call,
            choice,
            reference: Some(NativeDecisionRef(reference)),
        }
    }

    fn call_id_is_not_a_decision(op: Operation, choice: Choice, effect: Effect) {
        let t = target(op);
        let original = call(&t);
        let only_call_id = Receipt::Formal {
            source: Some(Source::PreToolUse),
            observed_ref: original.id,
            call: original,
            decision: choice,
            effect,
        };
        let sent = submitted(original, choice, original.id);
        assert_eq!(reconcile(Some(&sent), only_call_id), Outcome::Unknown);
    }

    #[test]
    fn agy_r6_ap02_approve_call_id_cannot_confirm_decision() {
        call_id_is_not_a_decision(Operation::Approve, ApproveOnce, Effect::Executed);
    }

    #[test]
    fn agy_r6_ap02_reject_call_id_cannot_confirm_decision() {
        call_id_is_not_a_decision(Operation::Reject, RejectOnce, Effect::Blocked);
    }

    #[test]
    fn agy_r6_ap02_stdout_is_only_forwarded_and_formal_effect_must_match() {
        for (op, choice, effect, opposite, other_effect) in [
            (
                Operation::Approve,
                ApproveOnce,
                Effect::Executed,
                RejectOnce,
                Effect::Blocked,
            ),
            (
                Operation::Reject,
                RejectOnce,
                Effect::Blocked,
                ApproveOnce,
                Effect::Executed,
            ),
        ] {
            let target = target(op);
            let original = call(&target);
            let sent = submitted(original, choice, "native-decision");
            let read = |e| reconcile(Some(&sent), e);
            let observed = |source, observed_ref, call, decision, effect| Receipt::Formal {
                source,
                observed_ref,
                call,
                decision,
                effect,
            };
            let source = Some(Source::PreToolUse);
            let reference = "native-decision";
            let formal = observed(source, reference, original, choice, effect);
            assert_eq!(read(Receipt::Unknown), Outcome::Unknown);
            assert_eq!(read(Receipt::Forwarded), Outcome::Forwarded);
            assert_eq!(read(formal), Outcome::Confirmed);
            assert_eq!(reconcile(None, formal), Outcome::Unknown);
            assert_eq!(reconcile(None, Receipt::Forwarded), Outcome::Unknown);

            // 真实公开契约只到转交，不能事后用观察到的任何 ID 补造提交凭证。
            let live = witnessed(&target, Platform::Mac, choice);
            let forwarded = Submission::forwarded(&live.n3.unwrap());
            assert_eq!(
                reconcile(Some(&forwarded), Receipt::Forwarded),
                Outcome::Forwarded
            );
            assert_eq!(reconcile(Some(&forwarded), formal), Outcome::Unknown);
            for origin in [None, Some(Source::Hint), Some(Source::NativeCard)] {
                assert_eq!(
                    read(observed(origin, reference, original, choice, effect)),
                    Outcome::Unknown
                );
                if let Some(source) = origin {
                    let other = Submission { source, ..sent };
                    assert_eq!(
                        reconcile(
                            Some(&other),
                            observed(origin, reference, original, choice, effect)
                        ),
                        Outcome::Unknown
                    );
                }
            }
            let mut stale = target.clone();
            stale.peer.view.born += 1;
            for mismatch in [
                observed(source, reference, original, opposite, effect),
                observed(source, reference, original, choice, other_effect),
                observed(source, "other", original, choice, effect),
                observed(source, reference, call(&stale), choice, effect),
            ] {
                assert_eq!(read(mismatch), Outcome::Unknown);
            }
            let empty = submitted(original, choice, "");
            assert_eq!(
                reconcile(Some(&empty), observed(source, "", original, choice, effect)),
                Outcome::Unknown
            );
        }
    }
}
