//! 执行前询问的本机证据。工具规划、在执行的原生步骤、当前物理连接必须各自成立。
use super::{
    approval_bridge::{Decision, Delivery, Pending, Proof},
    approval_contract::{
        self as contract, Call, Choice, HelperSource, PreToolUse, Source, VerifiedHook, N3,
    },
    approval_setup::Grant,
    evidence::{ObjectVersion, Target},
    peer::{self, ProcessKey},
    receipt, transport, Operation,
};
use crate::{
    database::dao::antigravity_control as ledger,
    monitor::{
        antigravity::{
            current, legacy_events::EventDirectory, statusline::live_sample, transcript,
        },
        hook_listener::{default_events_dir, view},
    },
    services::antigravity_quota as quota,
    session::ProcessForm,
};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::{path::PathBuf, sync::Arc, time::Instant};

type Result<T> = std::result::Result<T, &'static str>;
const CHANGED: &str = "approval_call_changed";
const MISSING: &str = "approval_plan_missing";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tool {
    id: String,
    name: String,
    args: Box<RawValue>,
}
#[derive(Deserialize)]
struct Plan {
    step_index: u64,
    tool_calls: [Tool; 1],
}
struct Record {
    digest: String,
    tool: Tool,
    step: u64,
}

fn record(target: &Target, helper_born: u64) -> Result<Record> {
    let peer = &target.peer;
    let root = &peer.root;
    let dir = &peer.binding.config;
    let input = peer.facts.current_input.ok_or("approval_turn_changed")?;
    let t = receipt::Target {
        dir,
        root,
        form: ProcessForm::Cli,
        scope: "",
        view: "",
    };
    let (identity, text) = receipt::read(&t).ok_or(MISSING)?;
    if peer.facts.window.record_id.as_ref() != Some(&identity)
        || peer
            .facts
            .window
            .input_order
            .is_none_or(|ts| ts <= peer.view.born.max(peer.service.born) || ts > helper_born)
    {
        return Err("approval_turn_changed");
    }
    let rows = transcript::normalize_jsonl(
        text.as_bytes(),
        0,
        transcript::RecordScope {
            root,
            form: ProcessForm::Cli,
        },
        Default::default(),
    )
    .map_err(|_| MISSING)?;
    let last = rows.steps.last().ok_or(MISSING)?;
    let user = rows
        .steps
        .iter()
        .rev()
        .find(|s| transcript::step_type(&s.value) == "USER_INPUT")
        .ok_or(MISSING)?;
    let created = transcript::timestamp_ms(&last.value["created_at"]).ok_or(MISSING)?;
    if rows.partial_tail
        || last.first_end != rows.complete_end
        || last.index <= input.0
        || !transcript::completed(&last.value)
        || transcript::step_type(&last.value) != "PLANNER_RESPONSE"
        || user.index != input.0
        || user.value["source"] != "USER_EXPLICIT"
        || transcript::timestamp_ms(&user.value["created_at"]).map(|v| v / 1000) != Some(input.1)
        || created / 1000 < input.1
        || created > view::born_unix_ms(helper_born)
        || rows
            .steps
            .iter()
            .any(|s| s.index > input.0 && s.index != last.index)
    {
        return Err(MISSING);
    }
    // 从同一份原文严格解析，重复 id/name/args 或参数键不能被 Value 覆盖。
    let plan: Plan =
        serde_json::from_str(&text[last.first_start as usize..last.first_end as usize])
            .map_err(|_| MISSING)?;
    let [tool] = plan.tool_calls;
    if plan.step_index != last.index || tool.name != "read_file" || tool.id.is_empty() {
        return Err(CHANGED);
    }
    let step = current::active_read_step(dir, root, input)?;
    if step.idx <= plan.step_index
        || step.call_id.as_ref() != Some(&tool.id)
        || step.ts < created / 1000
        || step.ts > view::born_unix_ms(helper_born) / 1000
    {
        return Err(CHANGED);
    }
    let events = default_events_dir();
    let sample = live_sample(&events, peer.view.pid, view::seconds(peer.view.born))
        .map_err(|_| "frame_invalid")?;
    let frame = &sample.view.frame;
    if sample.view.born != peer.view.born
        || sample.view.order < target.order
        || frame.conversation_id != *root
        || sample.install_epoch != peer.facts.window.install_epoch
        || frame.has_running_subagent == Some(true)
        || frame.tool_confirmation_pending == Some(true)
        || !matches!(
            frame.status.as_deref(),
            Some("tool_use" | "working" | "running" | "thinking" | "waiting")
        )
        || !sample
            .source_order
            .is_some_and(|o| peer::record_still_current(peer, o))
    {
        return Err("approval_turn_changed");
    }
    let hooks = EventDirectory::open(&events).ok_or("root_changed")?;
    match hooks.read(&events.join(format!("ag-cli-{root}.json"))) {
        Ok(raw) => {
            let hook: crate::monitor::hooks::HookEvent =
                serde_json::from_slice(&raw).map_err(|_| "approval_turn_changed")?;
            if hook.ts >= input.1
                && (hook.event == "Stop"
                    || hook.termination_reason.is_some()
                    || hook.fully_idle == Some(true)
                    || hook.event == "PostToolUse"
                        && (hook.tool_call_id.as_ref() == Some(&tool.id)
                            || hook.step_idx == Some(step.idx))
                    || hook
                        .root_conversation_id
                        .as_ref()
                        .is_some_and(|id| id != root)
                    || hook.conversation_id.as_ref().is_some_and(|id| id != root))
            {
                return Err("approval_step_ended");
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(_) => return Err("approval_turn_changed"),
    }
    // 正式输入可能在原文件上原地修订，文件身份与秒级时间相同不足以继承先前决定。
    if receipt::read(&t).is_none_or(|(again, body)| again != identity || body != text) {
        return Err(CHANGED);
    }
    Ok(Record {
        digest: ledger::digest("pretool-record", &[&text]),
        tool,
        step: step.idx,
    })
}

/// 只有这一小组展示字段可以交给有权的手机。大偏移量用十进制，避免 JS 舍入。
#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FileReview {
    pub file_name: String,
    pub start_line: Option<u32>,
    pub end_line: Option<u32>,
    pub byte_offset: Option<String>,
}

pub(crate) struct Observation {
    pub target: Target,
    reject: Target,
    pub scope: String,
    pub object: String,
    pub revision: String,
    pub review: FileReview,
    record: Record,
    helper: ProcessKey,
    source: ProcessKey,
    image: PathBuf,
    help: String,
    pub connection: u64,
    pub expires_at: Instant,
    opened_at: Instant,
}

fn decision(choice: Choice) -> Decision {
    match choice {
        Choice::ApproveOnce => Decision::ApproveOnce,
        Choice::RejectOnce => Decision::RejectOnce,
    }
}

impl Observation {
    pub(crate) async fn collect(
        mut target: Target,
        grant: &Arc<Grant>,
        pending: &Pending,
    ) -> Result<Self> {
        if let Some(reason) = target
            .peer
            .facts
            .window
            .refusal
            .filter(|r| !matches!(*r, "window_busy" | "decision_pending"))
        {
            return Err(reason);
        }
        let helper = pending.helper();
        if helper.exe != grant.helper || helper.born <= grant.after {
            return Err("helper_disconnected");
        }
        let source = ProcessKey {
            pid: pending.source().pid,
            born: pending.source().born,
        };
        let peer = &target.peer;
        if source != peer.service && source != peer.view {
            return Err("approval_source_unknown");
        }
        grant.verify(peer).await?;
        let cli = quota::signed_program()
            .await
            .map_err(|_| "image_unverified")?;
        if cli.stamp != peer.binding.installed
            || transport::identities(&cli, &peer.cwd) != Some((target.program, target.workspace))
        {
            return Err("image_unverified");
        }
        let help = quota::approval_help(&cli).await.ok_or("contract_unknown")?;
        let checked = target.clone();
        let helper = ProcessKey {
            pid: helper.pid,
            born: helper.born,
        };
        let born = helper.born;
        let record = tokio::task::spawn_blocking(move || {
            if !peer::verify_write_root(&checked.peer) {
                return Err("root_changed");
            }
            record(&checked, born)
        })
        .await
        .map_err(|_| "worker_failed")??;
        let request = pending.request();
        let revision = request.revision();
        let args = &request.args;
        let review = FileReview {
            file_name: grant
                .file
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or(CHANGED)?
                .to_owned(),
            start_line: args.start_line,
            end_line: args.end_line,
            byte_offset: args.byte_offset.map(|v| v.to_string()),
        };
        // 锁只依赖原生对象。连接、票、授权设备及参数修订均不能分裂它。
        let scope = ledger::scope_key(
            &target.host,
            "cli",
            &target
                .workspace
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
            &format!("{}:{}", peer.service.pid, peer.service.born),
            &peer.root,
        );
        let object = ledger::digest(
            "pretool-object",
            &[&target.turn, &record.step.to_string(), &record.tool.id],
        );
        target.object = ObjectVersion::new(record.tool.id.clone(), revision.clone());
        target.op = Operation::Approve;
        let mut reject = target.clone();
        reject.op = Operation::Reject;
        let result = Self {
            target,
            reject,
            scope,
            object,
            revision,
            review,
            record,
            source,
            helper,
            image: cli.path,
            help,
            connection: pending.connection(),
            expires_at: pending.expires_at(),
            opened_at: pending.opened_at(),
        };
        if !pending.verify(&result.proof(grant)) {
            return Err(CHANGED);
        }
        Ok(result)
    }

    fn proof<'a>(&'a self, grant: &'a Grant) -> Proof<'a> {
        let tool = &self.record.tool;
        Proof {
            pid: self.source.pid,
            born: self.source.born,
            image: &self.image,
            workspace: &grant.workspace,
            data_dir: &grant.data_dir,
            file: &grant.file,
            root: &self.target.peer.root,
            step: self.record.step,
            id: &tool.id,
            name: &tool.name,
            arguments: tool.args.get().as_bytes(),
        }
    }
    fn call(&self, choice: Choice) -> Call<'_> {
        let t = match choice {
            Choice::ApproveOnce => &self.target,
            Choice::RejectOnce => &self.reject,
        };
        // Grant::verify 已核实服务与原窗为同一文件，同一安装版本。
        Call {
            target: t,
            service_image: t.program,
            endpoint: t.peer.binding.addr,
            id: &self.record.tool.id,
            tool: &self.record.tool.name,
            step: self.record.step,
            revision: &self.revision,
        }
    }
    pub(crate) fn assess<'a>(
        &'a self,
        original: &Self,
        grant: &Grant,
        pending: &Pending,
        choice: Choice,
    ) -> Result<N3<'a>> {
        if self.connection != original.connection
            || self.record.digest != original.record.digest
            || self.helper != original.helper
            || self.source != original.source
            || self.expires_at != original.expires_at
            || self.opened_at != original.opened_at
        {
            return Err(CHANGED);
        }
        let call = self.call(choice);
        let n3 = N3::from_verified_hook(VerifiedHook {
            call,
            helper: &self.helper,
            connection: self.connection,
            opened_at: self.opened_at,
            expires_at: self.expires_at,
            help_program: self.target.program,
            help: &self.help,
            event: "PreToolUse",
            conversation_id: &self.target.peer.root,
            root_id: Some(&self.target.peer.root),
            decision: decision(choice).native(),
        })
        .ok_or("contract_unknown")?;
        let source = if self.source == self.target.peer.service {
            HelperSource::Service(&self.source)
        } else {
            HelperSource::Window(&self.source)
        };
        let connected = pending.verify(&self.proof(grant));
        let live = PreToolUse {
            n3: Some(n3),
            connection: self.connection,
            expected: original.call(choice),
            current: call,
            form: ProcessForm::Cli,
            conversation_id: &pending.request().root,
            opted_in: grant.valid(),
            authorized_device: Some(&grant.device_key),
            n2_verified: self.source == self.target.peer.service
                || self.source == self.target.peer.view,
            helper: &original.helper,
            connected_helper: Some(&self.helper),
            helper_source: Some(source),
            connected,
            reviewable: !self.review.file_name.is_empty(),
            no_later_rewrite: grant.valid(),
            opened_at: self.opened_at,
            expires_at: self.expires_at,
            now: Instant::now(),
        };
        contract::assess(Source::PreToolUse, choice, Some(&live)).map_err(|b| b.code())?;
        Ok(n3)
    }
    pub(crate) async fn deliver(
        &self,
        grant: &Grant,
        pending: Pending,
        choice: Choice,
        n3: N3<'_>,
    ) -> Delivery {
        match pending.deliver(&self.proof(grant), decision(choice)).await {
            Delivery::Forwarded => {
                let submission = contract::Submission::forwarded(&n3);
                match contract::reconcile(Some(&submission), contract::Receipt::Forwarded) {
                    contract::Outcome::Forwarded => Delivery::Forwarded,
                    _ => Delivery::Unknown,
                }
            }
            other => other,
        }
    }
}
