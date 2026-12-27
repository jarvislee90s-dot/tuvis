//! 只观察，不参与鉴权、幂等或动作恢复。沿用桌面轮转日志，不读取配置或业务库。
use serde::Serialize;
use std::{
    cell::Cell,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Side {
    Desktop,
    Worker,
    Helper,
}
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Outcome {
    Ok,
    Blocked,
    Unknown,
    Failed,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum Event {
    Begin,
    End,
    Skip,
    Drop,
    Timeout,
}

// 别名只能随机生成。随快照或后台任务复制，不能接收原始身份或内容哈希。
#[derive(Clone, Copy)]
pub(crate) struct Reference(u128);
impl Reference {
    pub(crate) fn new() -> Self {
        Self(rand::random())
    }
    fn parse(value: &str) -> Option<Self> {
        if value.len() != 32 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u128::from_str_radix(value, 16).ok().map(Self)
    }
    fn hex(self) -> String {
        format!("{:032x}", self.0)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TraceEventV1<'a> {
    v: u8,
    trace_id: String,
    span_id: String,
    parent_span_id: Option<String>,
    node: &'static str,
    side: Side,
    event: Event,
    outcome: Option<Outcome>,
    reason: Option<&'a str>,
    next: Option<&'static str>,
    elapsed_ms: u64,
    seq: u64,
    attempt: u32,
    target_ref: Option<String>,
    action_ref: Option<String>,
    generation_ref: Option<String>,
}

fn valid_node(node: &str) -> bool {
    let [group, number, b'.', b'0', slot] = *node.as_bytes() else {
        return false;
    };
    let max = match (group, number) {
        (b'A', b'3') | (b'B', b'3') | (b'C', b'2') => b'5',
        (b'A', b'1' | b'2' | b'4') | (b'C' | b'D' | b'S', b'1') => b'4',
        (b'B', b'1') | (b'D', b'2' | b'3') => b'3',
        (b'B', b'2') => b'2',
        _ => return false,
    };
    (b'1'..=max).contains(&slot)
}
pub(crate) fn safe_reason(reason: &str) -> Option<&str> {
    const CODES: &[&str] = &[
        "config_absent",
        "install_unknown",
        "helper_missing",
        "frame_invalid",
        "scan_incomplete",
        "birth_changed",
        "root_changed",
        "multiple_owners",
        "probe_timeout",
        "image_unverified",
        "service_changed",
        "peer_unverified",
        "window_not_connected",
        "launch_unverified",
        "magpie_standalone",
        "contract_unknown",
        "contract_incompatible",
        "record_untrusted",
        "partial_tail",
        "envelope_ambiguous",
        "file_denied",
        "revoked",
        "target_hidden",
        "response_stale",
        "link_empty",
        "link_invalid",
        "no_declaration",
        "turn_unknown",
        "request_timeout",
        "device_unauthorized",
        "draft_only",
        "local_only",
        "request_lost",
        "ticket_stale",
        "device_revoked",
        "ledger_unavailable",
        "worker_failed",
        "reply_lost",
        "target_changed",
        "spawn_uncertain",
        "no_match",
        "ambiguous",
        "not_registered",
        "confirmed",
        "waiting_response",
        "render_stale",
        "permit_busy",
        "exit_pending",
        "owner_lost",
        "reclaimed",
        "config_error",
        "lock_wait",
        "lock_timeout",
        "late_result",
        "invalid_request",
        "request_rejected",
        "unavailable",
        "cancelled",
        "no_observation",
        "offline",
        "hidden",
        "invalid_response",
        "request_failed",
        "refresh_coalesced",
        "declaration_unchanged",
        "takeover_disabled",
        "config_incomplete",
        "config_stale",
        "config_root_unverified",
        "service_not_started",
        "service_starting",
        "service_unreachable",
        "service_unverified",
        "auth_timeout",
        "auth_rejected",
        "window_unverified",
        "send_channel_missing",
        "action_pending",
        "window_busy",
        "decision_pending",
        "provider_missing",
        "object_unverified",
        "check_required",
        "listener_missing",
        "listener_version_mismatch",
        "statusline_missing",
        "statusline_custom",
        "shared_unset",
        "body_only",
    ];
    CODES.contains(&reason).then_some(reason)
}

#[derive(Clone, Copy)]
pub(crate) struct Trace {
    id: Reference,
    parent: Option<Reference>,
    side: Side,
    target: Option<Reference>,
    action: Option<Reference>,
    generation: Option<Reference>,
    attempt: u32,
}
thread_local! { static SYNC_TRACE: Cell<Option<Trace>> = const { Cell::new(None) }; }
tokio::task_local! { static REQUEST: Trace; }
static SEQ: AtomicU64 = AtomicU64::new(0);

impl Trace {
    pub(crate) fn new(side: Side) -> Self {
        Self {
            id: Reference::new(),
            parent: None,
            side,
            target: None,
            action: None,
            generation: None,
            attempt: 0,
        }
    }
    pub(crate) fn from_header(value: Option<&str>) -> Self {
        let mut trace = Self::new(Side::Desktop);
        if let Some(id) = value.and_then(Reference::parse) {
            trace.id = id;
        }
        trace
    }
    /// 这些可选引用只用于本次日志。不读取业务参数，重复、非规范或缺失的引用不参与关联。
    pub(crate) fn from_headers(headers: &axum::http::HeaderMap, action: bool) -> Self {
        let single = |name: &'static str| {
            let mut values = headers.get_all(name).iter();
            values
                .next()?
                .to_str()
                .ok()
                .filter(|_| values.next().is_none())
        };
        let id = single("x-tuvis-trace");
        let mut trace = Self::from_header(id);
        if id.and_then(Reference::parse).is_some() {
            trace.parent = single("x-tuvis-trace-span").and_then(Reference::parse);
            trace.target = single("x-tuvis-trace-target").and_then(Reference::parse);
            if action {
                trace.action = single("x-tuvis-trace-action").and_then(Reference::parse);
            }
            if let Some(n) = single("x-tuvis-trace-attempt")
                .filter(|s| s.len() <= 10 && s.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|s| s.parse().ok())
            {
                trace = trace.with_attempt(n);
            }
        }
        if trace.target.is_none() {
            trace = trace.with_target(Reference::new());
        }
        if action && trace.action.is_none() {
            trace = trace.with_action(Reference::new());
        }
        trace
    }
    pub(crate) fn echo(self, headers: &mut axum::http::HeaderMap) {
        if let Ok(value) = self.id().parse() {
            headers.insert("x-tuvis-trace", value);
        }
    }
    pub(crate) fn id(self) -> String {
        self.id.hex()
    }
    pub(crate) fn current() -> Self {
        SYNC_TRACE
            .get()
            .or_else(|| REQUEST.try_with(|trace| *trace).ok())
            .unwrap_or_else(|| Self::new(Side::Desktop))
    }
    pub(crate) fn on(self, side: Side) -> Self {
        Self { side, ..self }
    }
    pub(crate) fn with_target(self, target: Reference) -> Self {
        Self {
            target: Some(target),
            ..self
        }
    }
    pub(crate) fn with_action(self, action: Reference) -> Self {
        Self {
            action: Some(action),
            ..self
        }
    }
    pub(crate) fn with_generation(self, generation: Reference) -> Self {
        Self {
            generation: Some(generation),
            ..self
        }
    }
    pub(crate) fn with_attempt(self, attempt: u32) -> Self {
        Self { attempt, ..self }
    }

    /// 只包同步闭包，退出及 panic 均恢复，线程池不会带入上个请求。
    pub(crate) fn scope<T>(self, run: impl FnOnce() -> T) -> T {
        struct Restore(Option<Trace>);
        impl Drop for Restore {
            fn drop(&mut self) {
                SYNC_TRACE.set(self.0);
            }
        }
        let _guard = Restore(SYNC_TRACE.replace(Some(self)));
        run()
    }
    pub(crate) async fn request<F: std::future::Future>(self, future: F) -> F::Output {
        REQUEST.scope(self, future).await
    }
    pub(crate) fn begin(self, node: &'static str) -> Span {
        let call = Call::new(self, node);
        call.record(Event::Begin, None, "", None);
        Span {
            call,
            closed: false,
            watcher: None,
        }
    }
    pub(crate) fn skip(self, node: &'static str, reason: &str) {
        Call::new(self, node).record(Event::Skip, Some(Outcome::Blocked), reason, None);
    }
}

#[derive(Clone, Copy)]
struct Call {
    trace: Trace,
    node: &'static str,
    span: Reference,
    start: Instant,
}
impl Call {
    fn new(trace: Trace, node: &'static str) -> Self {
        Self {
            trace,
            node,
            span: Reference::new(),
            start: Instant::now(),
        }
    }
    fn record(
        self,
        event: Event,
        outcome: Option<Outcome>,
        reason: &str,
        next: Option<&'static str>,
    ) {
        if !valid_node(self.node)
            || !log::log_enabled!(target:"antigravity_trace", log::Level::Info)
        {
            return;
        }
        let t = self.trace;
        let event = TraceEventV1 {
            v: 1,
            trace_id: t.id(),
            span_id: self.span.hex(),
            parent_span_id: t.parent.map(Reference::hex),
            node: self.node,
            side: t.side,
            event,
            outcome,
            reason: safe_reason(reason),
            next: next.filter(|n| valid_node(n)),
            elapsed_ms: self.start.elapsed().as_millis() as u64,
            seq: SEQ.fetch_add(1, Ordering::Relaxed) + 1,
            attempt: t.attempt,
            target_ref: t.target.map(Reference::hex),
            action_ref: t.action.map(Reference::hex),
            generation_ref: t.generation.map(Reference::hex),
        };
        if let Ok(line) = serde_json::to_string(&event) {
            log::info!(target:"antigravity_trace","{line}");
        }
    }
}

pub(crate) struct Span {
    call: Call,
    closed: bool,
    watcher: Option<Arc<AtomicBool>>,
}
impl Span {
    pub(crate) fn context(&self) -> Trace {
        Trace {
            parent: Some(self.call.span),
            ..self.call.trace
        }
    }
    pub(crate) fn ok(self) {
        self.end(Outcome::Ok, "");
    }
    pub(crate) fn end(self, outcome: Outcome, reason: &str) {
        self.then(outcome, reason, None);
    }
    pub(crate) fn then(mut self, outcome: Outcome, reason: &str, next: Option<&'static str>) {
        self.close(Event::End, outcome, reason, next);
    }
    /// 仅竞争锁时启动监测。定时器与真实返回竞争同一出口，超时绝不取消业务操作。
    pub(crate) fn monitor_lock(&mut self) {
        let settled = Arc::new(AtomicBool::new(false));
        self.watcher = Some(settled.clone());
        let call = self.call;
        let _ = std::thread::Builder::new()
            .name("agy-lock-monitor".into())
            .spawn(move || {
                std::thread::sleep(Duration::from_millis(500).saturating_sub(call.start.elapsed()));
                if !settled.swap(true, Ordering::AcqRel) {
                    call.record(Event::Timeout, Some(Outcome::Unknown), "lock_timeout", None);
                }
            });
    }
    fn close(&mut self, event: Event, outcome: Outcome, reason: &str, next: Option<&'static str>) {
        if self.closed {
            return;
        }
        self.closed = true;
        if self
            .watcher
            .as_ref()
            .is_some_and(|done| done.swap(true, Ordering::AcqRel))
        {
            return;
        }
        self.call.record(event, Some(outcome), reason, next);
    }
}
impl Drop for Span {
    fn drop(&mut self) {
        self.close(Event::Drop, Outcome::Unknown, "cancelled", None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn agy_r6_trace_scope_and_redaction() {
        let trace = Trace::from_header(Some("abcdef0123456789abcdef0123456789"))
            .with_target(Reference::new());
        let other = Trace::from_header(Some("abcdef0123456789abcdef012345678Z"));
        assert_ne!(trace.id(), other.id());
        let span = trace.begin("B3.03");
        span.context().scope(|| {
            assert_eq!(Trace::current().id(), trace.id());
            other.scope(|| assert_eq!(Trace::current().id(), other.id()));
            assert_eq!(Trace::current().parent.unwrap().hex(), span.call.span.hex());
            let worker = Trace::current()
                .on(Side::Worker)
                .with_action(Reference::new())
                .with_generation(Reference::new())
                .with_attempt(1);
            std::thread::spawn(move || {
                worker.scope(|| {
                    assert_eq!(Trace::current().id(), trace.id());
                    Trace::current().skip("A1.02", "install_unknown");
                })
            })
            .join()
            .unwrap();
        });
        span.ok();
        assert_ne!(Trace::current().id(), trace.id());
        assert!(valid_node("A3.05") && !valid_node("S1.05") && !valid_node("B3.01 secret"));
        assert_eq!(safe_reason("secret"), None);
        for code in [
            "offline",
            "hidden",
            "invalid_response",
            "request_failed",
            "contract_unknown",
            "probe_timeout",
            "permit_busy",
        ] {
            assert_eq!(safe_reason(code), Some(code));
        }
    }
}

#[test]
fn agy_r6_trace14f1_reason_whitelist() {
    for code in [
        "action_pending",
        "window_busy",
        "config_incomplete",
        "service_unreachable",
        "send_channel_missing",
        "takeover_disabled",
    ] {
        assert_eq!(safe_reason(code), Some(code));
    }
    assert_eq!(safe_reason("PRIVATE-service-error"), None);
}
