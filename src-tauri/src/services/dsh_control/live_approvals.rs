//! 执行审批独立于普通提问。仅认可当前 Peer 交付的实时请求。
//! 日志只用于复核，客户端不能指定命令、权限或审批理由。
use super::*;
use serde::{Deserialize, Serialize};

// 即使手机继续刷新，无法对齐的审批也最多代收两分钟，随后交还官方端。
const MAX_APPROVAL_HOLD: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxPermission {
    WorkspaceWrite,
    DangerFullAccess,
}

impl SandboxPermission {
    pub(crate) fn from_reason(reason: &str) -> Option<Self> {
        let (scope, _) = reason
            .strip_prefix("escalate sandbox to ")?
            .split_once(':')?;
        match scope {
            "workspace-write" => Some(Self::WorkspaceWrite),
            "danger-full-access" => Some(Self::DangerFullAccess),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveApproval {
    pub event_id: String,
    pub call_id: String,
    pub tool_name: String,
    pub full_access: bool,
    pub sandbox_permission: SandboxPermission,
    pub received_at_ms: i64,
    #[serde(skip)]
    received_at: std::time::Instant,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Decision {
    AllowedOnce,
    Rejected,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApprovalDecisionRequest {
    pub instance_id: String,
    pub session_id: String,
    pub generation: u64,
    pub event_id: String,
    pub call_id: String,
    pub decision: Decision,
}

#[derive(Debug, Default)]
pub(super) struct ApprovalState {
    // 只有经操作门复核的会话才能留存执行审批，其余一律交还官方界面。
    admitted: HashMap<String, (u64, std::time::Instant)>,
    pending: HashMap<String, (Target, LiveApproval)>,
    // 认领即封存，丢回执或换代也不向同一原生请求补投。
    claimed: VecDeque<String>,
    in_flight: std::collections::HashSet<String>,
}

impl ApprovalState {
    pub(super) fn clear_stream(&mut self) {
        // 离开原流后，不得因为宿主补投而重置两分钟时限或复用旧页面凭据。
        for id in std::mem::take(&mut self.pending).into_keys() {
            self.seal(&id);
        }
        self.in_flight.clear();
    }

    pub(super) fn revoke(&mut self) {
        self.clear_stream();
        self.admitted.clear();
    }

    fn active(&self, target: &Target) -> bool {
        self.admitted
            .get(&target.session_id)
            .is_some_and(|(epoch, at)| {
                *epoch == target.epoch && at.elapsed() <= Duration::from_secs(20)
            })
    }

    pub(super) fn take_expired(&mut self) -> Vec<String> {
        let expired = self
            .pending
            .iter()
            .filter(|(_, (target, item))| {
                !self.active(target) || item.received_at.elapsed() >= MAX_APPROVAL_HOLD
            })
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for id in &expired {
            self.pending.remove(id);
            self.seal(id);
        }
        expired
    }

    fn seal(&mut self, event_id: &str) {
        self.claimed.push_back(event_id.to_owned());
        if self.claimed.len() > MAX_SETTLED_EVENT_IDS {
            self.claimed.pop_front();
        }
    }

    pub(super) fn cancel(&mut self, event_id: &str) -> bool {
        self.in_flight.remove(event_id) || self.pending.remove(event_id).is_some()
    }

    pub(super) fn pending_for(&self, session: &str) -> Vec<LiveApproval> {
        let mut items: Vec<_> = self
            .pending
            .values()
            .filter(|(target, item)| {
                target.session_id == session
                    && self.active(target)
                    && item.received_at.elapsed() < MAX_APPROVAL_HOLD
            })
            .map(|(_, item)| item.clone())
            .collect();
        items.sort_by_key(|item| item.received_at_ms);
        items
    }
}

fn conflict() -> DshError {
    DshError::new(
        codes::ACTION_STATE_CONFLICT,
        "approval is no longer pending for this target",
    )
}

impl LiveQuestionStore {
    pub(super) fn ingest_approval(
        &self,
        instance: &str,
        generation: u64,
        frame: &LiveWaterfallFrame,
    ) -> IngestOutcome {
        let forward = || IngestOutcome::ForwardToNext {
            event_id: frame.event_id.clone(),
            event: "approval/request".into(),
        };
        let (Some(session), Some(call), Some(tool), Some(reason)) = (
            frame.agent_id.as_deref(),
            non_empty_str(frame.request.get("callId")),
            non_empty_str(frame.request.get("toolName")),
            non_empty_str(frame.request.get("reason")),
        ) else {
            return forward();
        };
        // 仅限已取得隔离证据的 bash 单次沙箱升级，不替计划、CUA 或未知范围作决定。
        let Some(sandbox_permission) = SandboxPermission::from_reason(reason) else {
            return forward();
        };
        if tool != "bash" {
            return forward();
        }
        self.with_state(instance, |state| {
            if state.generation != generation || state.client_id.is_none() {
                return IngestOutcome::Ignored;
            }
            let approvals = &mut state.approvals;
            if approvals.pending.contains_key(&frame.event_id)
                || approvals.in_flight.contains(&frame.event_id)
            {
                return IngestOutcome::Ignored;
            }
            // 换流补投已经认领过的请求时不再作决定，也不占住新 Peer 的答题机会。
            if approvals.claimed.contains(&frame.event_id) {
                return forward();
            }
            let Some(&(epoch, admitted)) = approvals.admitted.get(session) else {
                return forward();
            };
            // 详情页每 10s 刷新，连续错过两轮后不再代收新请求。
            if admitted.elapsed() > Duration::from_secs(20)
                || approvals.pending.len() >= MAX_PENDING_LIVE_QUESTIONS
            {
                return forward();
            }
            let target = Target {
                host_id: instance.into(),
                epoch,
                session_id: session.into(),
            };
            let item = LiveApproval {
                event_id: frame.event_id.clone(),
                call_id: call.into(),
                tool_name: tool.into(),
                full_access: sandbox_permission == SandboxPermission::DangerFullAccess,
                sandbox_permission,
                received_at_ms: chrono::Utc::now().timestamp_millis(),
                received_at: std::time::Instant::now(),
            };
            approvals
                .pending
                .insert(frame.event_id.clone(), (target, item));
            IngestOutcome::Ignored
        })
    }

    fn claim_approval(
        &self,
        target: &Target,
        request: &ApprovalDecisionRequest,
    ) -> Result<serde_json::Value, DshError> {
        self.with_state(&request.instance_id, |state| {
            let client = state.client_id.as_deref().ok_or_else(conflict)?;
            let approvals = &mut state.approvals;
            let (owner, item) = approvals
                .pending
                .get(&request.event_id)
                .ok_or_else(conflict)?;
            if item.received_at.elapsed() >= MAX_APPROVAL_HOLD
                || !approvals.active(owner)
                || approvals
                    .pending
                    .values()
                    .filter(|(other, approval)| other == owner && approval.call_id == item.call_id)
                    .count()
                    != 1
                || owner != target
                || request.session_id != owner.session_id
                || request.generation != state.generation
                || item.call_id != request.call_id
                || item.event_id != request.event_id
            {
                return Err(conflict());
            }
            let args = build_result_args(
                client,
                &item.event_id,
                serde_json::json!({"kind":"result","value":request.decision}),
            );
            approvals.pending.remove(&request.event_id);
            approvals.in_flight.insert(request.event_id.clone());
            approvals.seal(&request.event_id);
            Ok(args)
        })
    }
}

/// 只有网关明确受理、next 确认送达或宿主主动撤单才能结束认领。
/// 丢回执、任务取消或 panic 均由原代际驱动释放订阅，重播仅允许交还 next。
struct ApprovalFlight {
    store: Arc<LiveQuestionStore>,
    instance: String,
    generation: u64,
    event: String,
}

impl ApprovalFlight {
    fn client(&self) -> Option<String> {
        self.store
            .read_state(&self.instance, |state| {
                if state.generation == self.generation
                    && state.approvals.in_flight.contains(&self.event)
                {
                    state.client_id.clone()
                } else {
                    None
                }
            })
            .flatten()
    }

    fn settle(&self) {
        self.store.with_state(&self.instance, |state| {
            if state.generation == self.generation {
                state.approvals.in_flight.remove(&self.event);
            }
        });
    }
}

impl Drop for ApprovalFlight {
    fn drop(&mut self) {
        self.store.with_state(&self.instance, |state| {
            if state.generation == self.generation
                && state.approvals.in_flight.contains(&self.event)
            {
                state.restart_stream.notify_one();
            }
        });
    }
}

impl LiveQuestionService {
    pub(crate) fn admit_approvals(&self, target: &Target) {
        self.store.with_state(&target.host_id, |state| {
            let admitted = &mut state.approvals.admitted;
            admitted.retain(|_, (_, time)| time.elapsed() <= Duration::from_secs(20));
            admitted.insert(
                target.session_id.clone(),
                (target.epoch, std::time::Instant::now()),
            );
        });
    }

    pub(crate) fn pending_permission(
        &self,
        request: &ApprovalDecisionRequest,
    ) -> Result<SandboxPermission, DshError> {
        let snapshot = self.snapshot(&request.instance_id, &request.session_id);
        if !snapshot.live || snapshot.generation != request.generation {
            return Err(conflict());
        }
        let mut matching = snapshot
            .approvals
            .into_iter()
            .filter(|item| item.call_id == request.call_id);
        let item = matching.next().ok_or_else(conflict)?;
        if item.event_id != request.event_id || matching.next().is_some() {
            return Err(conflict());
        }
        Ok(item.sandbox_permission)
    }

    pub(crate) async fn decide_approval(
        &self,
        target: Target,
        request: ApprovalDecisionRequest,
        acceptance: super::super::production::SendAcceptance,
        check: super::super::actions::PreSubmitGate,
        device: (crate::remote::pairing::DeviceStore, String),
    ) -> Result<(), DshError> {
        let wiring = self.wiring_snapshot().ok_or_else(conflict)?;
        let args =
            super::super::production::with_send_acceptance(&target.host_id, &acceptance, || {
                self.store.claim_approval(&target, &request)
            })??;
        let store = Arc::clone(&self.store);
        let flight = ApprovalFlight {
            store: Arc::clone(&store),
            instance: target.host_id.clone(),
            generation: request.generation,
            event: request.event_id.clone(),
        };
        tokio::spawn(async move {
            let event = request.event_id;
            let rpc = format!("dsh-approval-{event}");
            let live = Arc::clone(&store);
            let id = event.clone();
            let guarded: super::super::actions::PreSubmitGate = Arc::new(move |target| {
                let check = Arc::clone(&check);
                let live = Arc::clone(&live);
                let id = id.clone();
                Box::pin(async move {
                    check(target.clone()).await?;
                    if !live
                        .read_state(&target.host_id, |state| {
                            state.generation == request.generation
                                && state.client_id.is_some()
                                && state.approvals.active(&target)
                                && state.approvals.in_flight.contains(&id)
                        })
                        .unwrap_or(false)
                    {
                        return Err(conflict());
                    }
                    Ok(())
                })
            });
            let channel = super::super::actions::PeerChannel::for_instance(target.host_id.clone());
            let outcome = channel
                .request_classified_checked(
                    &rpc,
                    EVENTS_RESULT_ENDPOINT,
                    &args,
                    Some((&target, &acceptance)),
                    Some(guarded),
                    Some((&device.0, &device.1)),
                )
                .await;
            // 只在确定零提交时交还原 Peer，送达不明不追加决定。
            if matches!(
                &outcome,
                Err(_) | Ok(Err(transport::UnaryFailure::NotExecuted(_)))
            ) {
                if let Some(client) = flight.client() {
                    if let ReceiptDisposition::Settled = post_automatic_receipt(
                        &wiring,
                        &target.host_id,
                        &client,
                        event,
                        next_outcome(),
                    )
                    .await
                    {
                        flight.settle();
                    }
                }
            }
            match outcome? {
                Ok(NativeResponse {
                    result: NativeResult::Success { .. },
                    ..
                }) => {
                    flight.settle();
                    Ok(())
                }
                Err(transport::UnaryFailure::DeliveryUnknown(_)) => Err(DshError::new(
                    codes::WRITE_TIMEOUT,
                    "approval delivery unknown",
                )),
                Err(transport::UnaryFailure::NotExecuted(error)) => Err(error),
                Ok(NativeResponse {
                    result: NativeResult::Failure { .. },
                    ..
                }) => Err(conflict()),
            }
        })
        .await
        .map_err(|_| DshError::new(codes::WRITE_TIMEOUT, "approval receipt unknown"))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn target() -> Target {
        Target {
            host_id: "host".into(),
            epoch: 7,
            session_id: "session".into(),
        }
    }

    fn frame() -> serde_json::Value {
        json!({"type":"waterfall","event":"approval/request","eventId":"event","agentId":"session",
            "request":{"callId":"call","toolName":"bash","reason":"escalate sandbox to danger-full-access: private reason"}})
    }

    fn request(generation: u64) -> ApprovalDecisionRequest {
        ApprovalDecisionRequest {
            instance_id: "host".into(),
            session_id: "session".into(),
            generation,
            event_id: "event".into(),
            call_id: "call".into(),
            decision: Decision::AllowedOnce,
        }
    }

    #[test]
    fn approval_scope_and_host_cancellation_are_enforced() {
        let service = LiveQuestionService::new();
        let store = &service.store;
        let generation = store.begin_stream("host", "client");
        assert!(matches!(
            store.ingest("host", generation, &frame()),
            IngestOutcome::ForwardToNext { .. }
        ));
        service.admit_approvals(&target());
        let mut other = frame();
        other["request"]["toolName"] = json!("cua");
        assert!(matches!(
            store.ingest("host", generation, &other),
            IngestOutcome::ForwardToNext { .. }
        ));
        store.ingest("host", generation, &frame());
        assert!(store.snapshot("host", "other").approvals.is_empty());
        let snapshot = store.snapshot("host", "session");
        assert_eq!(snapshot.approvals.len(), 1);
        assert!(snapshot.pending.is_empty());
        assert!(!serde_json::to_string(&snapshot)
            .unwrap()
            .contains("private reason"));
        let mut wrong = request(generation);
        wrong.call_id = "wrong".into();
        assert!(store.claim_approval(&target(), &wrong).is_err());
        assert!(store
            .claim_approval(&target(), &request(generation + 1))
            .is_err());
        assert!(store
            .claim_approval(
                &Target {
                    epoch: 8,
                    ..target()
                },
                &request(generation)
            )
            .is_err());
        store.ingest(
            "host",
            generation,
            &json!({"type":"cancel","eventId":"event"}),
        );
        assert!(store
            .claim_approval(&target(), &request(generation))
            .is_err());
    }

    #[test]
    fn approval_scope_parser_and_expiry_only_release_pending_requests() {
        let service = LiveQuestionService::new();
        let store = &service.store;
        let generation = store.begin_stream("host", "client");
        service.admit_approvals(&target());
        let mut item = frame();
        for reason in [
            "danger-full-access",
            "escalate sandbox to unknown: test",
            "escalate sandbox to danger-full-access-extra: test",
            "escalate sandbox to workspace-write",
        ] {
            item["request"]["reason"] = json!(reason);
            assert!(matches!(
                store.ingest("host", generation, &item),
                IngestOutcome::ForwardToNext { .. }
            ));
        }
        item["request"]["reason"] = json!("escalate sandbox to workspace-write: synthetic marker");
        item["request"]["displayReason"] =
            json!({"zh":"允许本次操作使用 workspace-write 权限：synthetic marker"});
        store.ingest("host", generation, &item);
        let snapshot = store.snapshot("host", "session");
        let wire = serde_json::to_value(&snapshot.approvals[0]).unwrap();
        assert_eq!(wire["sandboxPermission"], "workspace-write");
        assert_eq!(wire["fullAccess"], false);
        store.with_state("host", |state| {
            let approvals = &mut state.approvals;
            assert!(approvals.take_expired().is_empty());
            approvals.admitted.get_mut("session").unwrap().1 -= Duration::from_secs(21);
            assert_eq!(approvals.take_expired(), ["event"]);
            assert!(approvals.take_expired().is_empty());
        });
        assert!(store
            .claim_approval(&target(), &request(generation))
            .is_err());
    }

    #[test]
    fn pending_approval_replayed_on_a_new_stream_is_forwarded() {
        let service = LiveQuestionService::new();
        let store = &service.store;
        let old = store.begin_stream("host", "client");
        service.admit_approvals(&target());
        store.ingest("host", old, &frame());
        assert_eq!(store.snapshot("host", "session").approvals.len(), 1);
        store.end_stream("host", old);
        let new = store.begin_stream("host", "new-client");
        service.admit_approvals(&target());
        assert!(matches!(
            store.ingest("host", new, &frame()),
            IngestOutcome::ForwardToNext { .. }
        ));
        assert!(store.snapshot("host", "session").approvals.is_empty());
        assert!(store.claim_approval(&target(), &request(new)).is_err());
    }

    #[test]
    fn active_page_cannot_renew_the_hard_approval_deadline() {
        let service = LiveQuestionService::new();
        let store = &service.store;
        let generation = store.begin_stream("host", "client");
        service.admit_approvals(&target());
        store.ingest("host", generation, &frame());
        store.with_state("host", |state| {
            state
                .approvals
                .pending
                .get_mut("event")
                .unwrap()
                .1
                .received_at -= MAX_APPROVAL_HOLD;
        });
        service.admit_approvals(&target());
        assert!(store.snapshot("host", "session").approvals.is_empty());
        assert!(store
            .claim_approval(&target(), &request(generation))
            .is_err());
        assert_eq!(
            store.with_state("host", |state| state.approvals.take_expired()),
            ["event"]
        );
        let next = store.begin_stream("host", "client-2");
        assert!(matches!(
            store.ingest("host", next, &frame()),
            IngestOutcome::ForwardToNext { .. }
        ));
    }

    #[tokio::test]
    async fn unresolved_claim_drops_waiting_stream_and_only_forwards_replay() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct WaitingStream {
            frames: VecDeque<serde_json::Value>,
            dropped: Arc<AtomicBool>,
        }
        impl Drop for WaitingStream {
            fn drop(&mut self) {
                self.dropped.store(true, Ordering::SeqCst);
            }
        }
        impl LiveEventStream for WaitingStream {
            fn next<'a>(&'a mut self) -> BoxFuture<'a, Option<serde_json::Value>> {
                Box::pin(async move {
                    if let Some(frame) = self.frames.pop_front() {
                        return Some(frame);
                    }
                    std::future::pending().await
                })
            }
        }
        let service = Arc::new(LiveQuestionService::new());
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&dropped);
        service.install_wiring(
            Arc::new(move |_| {
                let stream = WaitingStream {
                    dropped: Arc::clone(&flag),
                    frames: VecDeque::from([json!({"type":"ready", "clientId":"client"}), frame()]),
                };
                Box::pin(async move { Ok(Box::new(stream) as Box<dyn LiveEventStream>) })
            }),
            Arc::new(PeerLiveResultSender),
        );
        service.admit_approvals(&target());
        let running = Arc::clone(&service);
        let task = tokio::spawn(async move { run_stream_once(&running, "host").await });
        let store = &service.store;
        tokio::time::timeout(Duration::from_secs(2), async {
            while store.snapshot("host", "session").approvals.is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let generation = store.generation("host").unwrap();
        store
            .claim_approval(&target(), &request(generation))
            .unwrap();
        drop(ApprovalFlight {
            store: Arc::clone(store),
            instance: "host".into(),
            generation,
            event: "event".into(),
        });
        let result = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.unwrap_err().code, codes::STREAM_ERROR);
        assert!(dropped.load(Ordering::SeqCst));
        assert!(store.client_id("host").is_none());
        let next = store.begin_stream("host", "new-client");
        assert!(matches!(
            store.ingest("host", next, &frame()),
            IngestOutcome::ForwardToNext { .. }
        ));
    }

    #[tokio::test]
    async fn settled_cancelled_and_stale_flights_do_not_restart_current_stream() {
        for mode in ["settled", "cancelled", "stale"] {
            let service = LiveQuestionService::new();
            let store = &service.store;
            let generation = store.begin_stream("host", "client");
            service.admit_approvals(&target());
            store.ingest("host", generation, &frame());
            store
                .claim_approval(&target(), &request(generation))
                .unwrap();
            let flight = ApprovalFlight {
                store: Arc::clone(store),
                instance: "host".into(),
                generation,
                event: "event".into(),
            };
            match mode {
                "settled" => flight.settle(),
                "cancelled" => {
                    store.ingest(
                        "host",
                        generation,
                        &json!({"type":"cancel","eventId":"event"}),
                    );
                }
                _ => {
                    store.begin_stream("host", "new-client");
                }
            }
            drop(flight);
            let restart = store.with_state("host", |state| Arc::clone(&state.restart_stream));
            assert!(restart.notified().now_or_never().is_none());
        }
    }

    #[test]
    fn approvals_only_allow_once_or_reject_and_never_replay() {
        for (decision, value) in [
            (Decision::AllowedOnce, "allowed-once"),
            (Decision::Rejected, "rejected"),
        ] {
            let service = LiveQuestionService::new();
            let store = &service.store;
            let generation = store.begin_stream("host", "client");
            service.admit_approvals(&target());
            store.ingest("host", generation, &frame());
            let req = ApprovalDecisionRequest {
                decision,
                ..request(generation)
            };
            let args = store.claim_approval(&target(), &req).unwrap();
            assert_eq!(
                args,
                json!({"clientId":"client","eventId":"event","outcome":{"kind":"result","value":value}})
            );
            assert!(store.claim_approval(&target(), &req).is_err());
            let new_generation = store.begin_stream("host", "new-client");
            service.admit_approvals(&target());
            store.ingest("host", new_generation, &frame());
            assert!(store.snapshot("host", "session").approvals.is_empty());
        }
        assert!(serde_json::from_value::<Decision>(json!("allowed-always")).is_err());
    }
}
