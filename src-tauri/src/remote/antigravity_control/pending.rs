//! 按对象决策守卫（审批 / 题卡 / 计划审核）。
//! 严禁借用 CLI 消息发送或 USER_INPUT 文本水位核销任何决定类动作。
use super::wire::{ActionRequest, Answer, Question};
use crate::services::antigravity_control::receipt::Outcome;
use std::collections::HashSet;

pub(crate) const MAX_QUESTIONS: usize = 32;
pub(crate) const MAX_OPTIONS: usize = 64;
pub(crate) const MAX_FREE_TEXT_BYTES: usize = 4096;
pub(crate) const MAX_FEEDBACK_BYTES: usize = 8192;

/// 按 (turn, id, revision) 精确匹配预期与实时未决对象。
pub(crate) fn same_pending(expected: (&str, &str, &str), live: Option<(&str, &str, &str)>) -> bool {
    !expected.0.is_empty()
        && !expected.1.is_empty()
        && !expected.2.is_empty()
        && live == Some(expected)
}

/// 独立校验题组答案：非空、题数相等、ID 唯一且按原序、选项不重复、文本与选项互斥、
/// 显式 skip 必须 `!required && allow_skip == Some(true)`。
fn trimmed(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}
pub(crate) fn valid_questions(qs: &[Question]) -> bool {
    if qs.is_empty() || qs.len() > MAX_QUESTIONS {
        return false;
    }
    let mut seen_ids = HashSet::with_capacity(qs.len());
    for q in qs {
        if trimmed(&q.id).is_empty()
            || q.id.contains('\0')
            || trimmed(&q.label).is_empty()
            || q.label.len() > 4096
            || q.label.contains('\0')
            || (q.values.is_empty() && !q.allow_text)
            || q.id.len() > 256
            || q.values.len() > MAX_OPTIONS
            || !seen_ids.insert(q.id.as_str())
        {
            return false;
        }
        let mut seen_opts = HashSet::with_capacity(q.values.len());
        for opt in &q.values {
            if trimmed(opt).is_empty()
                || opt.contains('\0')
                || opt.len() > 256
                || !seen_opts.insert(trimmed(opt))
            {
                return false;
            }
        }
    }
    true
}
pub(crate) fn valid_group(qs: &[Question], answers: &[Answer]) -> bool {
    if !valid_questions(qs) || qs.len() != answers.len() {
        return false;
    }
    qs.iter().zip(answers.iter()).all(|(q, a)| {
        if a.question_id != q.id || a.values.len() > MAX_OPTIONS {
            return false;
        }
        let mut unique_vals = HashSet::with_capacity(a.values.len());
        for v in &a.values {
            if !unique_vals.insert(v.as_str()) {
                return false;
            }
        }
        if let Some(ft) = a.free_text.as_deref() {
            if ft.len() > MAX_FREE_TEXT_BYTES || ft.contains('\0') {
                return false;
            }
        }
        let has_text = a
            .free_text
            .as_deref()
            .is_some_and(|s| !trimmed(s).is_empty());
        if a.skip == Some(true) {
            return !q.required && q.allow_skip == Some(true) && a.values.is_empty() && !has_text;
        }
        if has_text {
            return q.allow_text && a.values.is_empty();
        }
        !a.values.is_empty()
            && (q.multiple || a.values.len() == 1)
            && a.values.iter().all(|v| q.values.contains(v))
    })
}

/// 核对计划审核动作合法性：批准禁止携带反馈，退回必须携带非空反馈且受长度上限保护。
pub(crate) fn plan_valid(current: bool, accept: bool, feedback: Option<&str>) -> bool {
    current
        && if accept {
            feedback.is_none()
        } else {
            feedback.is_some_and(|s| {
                !trimmed(s).is_empty() && s.len() <= MAX_FEEDBACK_BYTES && !s.contains('\0')
            })
        }
}

/// 决定类动作执行端口。生产环境无提供者实现；仅 `#[cfg(test)]` 受控模拟器实现。
pub(crate) trait PendingPort: Send + Sync {
    fn decide(
        &self,
        req: &ActionRequest,
        ticket: &super::runtime::DecisionTicket,
    ) -> (Outcome, Option<DecisionLink>);
}

#[cfg(test)]
impl PendingPort for super::runtime::PendingFixture {
    fn decide(
        &self,
        req: &ActionRequest,
        ticket: &super::runtime::DecisionTicket,
    ) -> (Outcome, Option<DecisionLink>) {
        use std::sync::atomic::Ordering;
        if let Some(outcome) = self.outcome.lock().ok().and_then(|mut v| v.take()) {
            if outcome != Outcome::NotSent {
                self.decide_calls.fetch_add(1, Ordering::SeqCst);
            }
            return (outcome, None);
        }
        let outcome = match req {
            ActionRequest::Approve { .. }
            | ActionRequest::Answer { .. }
            | ActionRequest::AcceptPlan { .. } => {
                self.write_count.fetch_add(1, Ordering::SeqCst);
                Outcome::Applied
            }
            ActionRequest::Reject { .. } | ActionRequest::ReturnPlan { .. } => {
                self.reject_count.fetch_add(1, Ordering::SeqCst);
                Outcome::Applied
            }
            _ => Outcome::NotSent,
        };
        if outcome != Outcome::NotSent {
            self.decide_calls.fetch_add(1, Ordering::SeqCst);
        }
        let record = if outcome == Outcome::Applied {
            DecisionLink::observed(req, ticket, &self.result_fault)
        } else {
            None
        };
        (outcome, record)
    }
}

/// 决定结果由消费端提供，与普通消息的水位分离。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DecisionLink {
    pub channel: crate::session::ProcessForm,
    pub fingerprint: String,
    pub owner: String,
    pub object_key: String,
    pub kind: String,
    pub native_ref: String,
}

impl DecisionLink {
    /// 立即回执和迟到回读都要对照首次登记，不能拿消费端自报字段相互证明。
    pub(super) fn matches(
        &self,
        c: &rusqlite::Connection,
        key: crate::database::dao::antigravity_control::ActionKey<'_>,
    ) -> rusqlite::Result<bool> {
        use crate::database::dao::antigravity_control::digest;
        if self.native_ref.len() != 64
            || !self
                .native_ref
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Ok(false);
        }
        let owner = digest("decision-owner", &[key.0, key.1, key.2, &self.object_key]);
        if self.owner != owner {
            return Ok(false);
        }
        c.query_row("SELECT a.session,a.fingerprint,a.kind,l.object_key FROM agy_actions a JOIN agy_decision_locks l USING(device,host,action) WHERE a.device=?1 AND a.host=?2 AND a.action=?3",key,|r|{
            let sid:String=r.get(0)?;
            Ok(crate::monitor::antigravity::parse_session_id(&sid).is_some_and(|(form,..)|form==self.channel)
                && r.get::<_,String>(1)?==self.fingerprint && r.get::<_,String>(2)?==self.kind && r.get::<_,String>(3)?==self.object_key)
        })
    }

    #[cfg(test)]
    // 从实际消费的请求重新编码，独立于 HTTP 登记记录。
    pub(super) fn observed(
        req: &ActionRequest,
        ticket: &super::runtime::DecisionTicket,
        fault: &std::sync::Mutex<Option<&str>>,
    ) -> Option<Self> {
        use super::decision_dispatch::{decision_fp, op_wire_name, prepare_decision};
        use crate::database::dao::antigravity_control::digest;
        let (host, sid, _, action) = req.identity();
        let (op, object_key, payload, _) =
            prepare_decision(req, ticket.form, &ticket.device, ticket.pairing, host, sid).ok()?;
        let kind = op_wire_name(op);
        let owner = digest(
            "decision-owner",
            &[&ticket.device, host, action, &object_key],
        );
        let fingerprint = decision_fp(&ticket.device, host, ticket, kind, &payload);
        let native_ref = digest(
            "decision-result",
            &[&owner, &fingerprint, &rand::random::<u128>().to_string()],
        );
        let mut link = Self {
            channel: ticket.form,
            owner,
            fingerprint,
            native_ref,
            object_key,
            kind: kind.into(),
        };
        match fault.lock().ok()?.take() {
            Some("missing-now") => return None,
            Some("channel") => link.channel = crate::session::ProcessForm::App,
            Some("owner") => link.owner.clear(),
            Some("object") => link.object_key.clear(),
            Some("kind") => link.kind.clear(),
            Some("fingerprint") => link.fingerprint.clear(),
            Some("reference") => link.native_ref.clear(),
            _ => {}
        }
        Some(link)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct FixtureCase {
        name: String,
        expected: bool,
        questions: Vec<Question>,
        answers: Vec<Answer>,
    }

    #[test]
    fn agy_p4_t23_approval() {
        let k = ("t1", "request-A", "r1");
        assert!(same_pending(k, Some(k)));
        assert!(!same_pending(k, Some(("t2", "request-A", "r1"))));
        assert!(!same_pending(k, Some(("t1", "request-B", "r1"))));
        assert!(!same_pending(k, None));
        assert!(!same_pending(
            ("", "request-A", "r1"),
            Some(("", "request-A", "r1"))
        ));
        assert!(!same_pending(("t1", "", "r1"), Some(("t1", "", "r1"))));
        assert!(!same_pending(
            ("t1", "request-A", ""),
            Some(("t1", "request-A", ""))
        ));
    }

    #[test]
    fn agy_p4_t24_shared_fixture() {
        assert!(!valid_group(&[], &[]));
        let raw = include_str!("../../../../tests/fixtures/antigravity_t24_questions.json");
        let cases: Vec<FixtureCase> = serde_json::from_str(raw).expect("valid fixture json");
        assert!(cases.len() >= 10);
        for case in cases {
            assert_eq!(
                valid_group(&case.questions, &case.answers),
                case.expected,
                "fixture case failed: {}",
                case.name
            );
        }
    }

    #[test]
    fn agy_p4_t26_plan_version() {
        assert!(plan_valid(true, true, None));
        assert!(plan_valid(true, false, Some("先保留测试")));
        assert!(!plan_valid(false, true, None));
        assert!(!plan_valid(true, false, Some("  ")));
        assert!(!plan_valid(true, true, Some("should not carry feedback")));
        assert!(!plan_valid(true, false, None));
    }
}
