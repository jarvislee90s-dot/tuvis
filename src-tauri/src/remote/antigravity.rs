//! P4a：只有已配对主机的当前原会话可读。正文和官方入口都不授予控制能力。
use super::{file_read_response, host_id_from_payload, json_no_store, FileReadOutcome};
use crate::monitor::antigravity::statusline::ViewFrame;
use crate::services::antigravity_control::trace::{Outcome, Trace};
use crate::{
    monitor::antigravity::parse_session_id as parse_id,
    remote::{
        content, files, gate, pairing,
        server::{FreshSessionMode, RemoteState},
    },
    services::antigravity_remote::{cli_official_url, live_app, saved_official_url},
    session::{AgentType, ProcessForm, Session, SessionStatus},
};
use axum::{
    http::{HeaderMap, StatusCode},
    response::Response,
};
use serde_json::{json, Value};
use std::{collections::HashMap, path::Path, sync::Arc};

pub(super) fn target(agent: &str, sid: &str) -> bool {
    agent.trim().eq_ignore_ascii_case("antigravity") || sid.trim().starts_with("agy:")
}

pub(super) fn targeted(params: &HashMap<String, String>) -> bool {
    let arg = |key: &str| params.get(key).map(String::as_str).unwrap_or_default();
    target(arg("agent_type"), arg("session_id")) || target(arg("agentType"), arg("sessionId"))
}

pub(in crate::remote) fn denied() -> Response {
    json_no_store(
        StatusCode::FORBIDDEN,
        json!({
            "error":"antigravity_read_only", "reasonCode":"antigravity_read_only",
        }),
    )
}

fn can_read_live(form: ProcessForm, live: bool, unique: bool) -> bool {
    matches!(form, ProcessForm::App | ProcessForm::Cli) && live && unique
}

/// 三级阅读等级：未核实记录归属仅摘要；已核实正式记录可读完整已完成正文；已核实实时控制目标可判发送资格。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ReadLevel {
    Summary,
    VerifiedRecord,
    VerifiedLiveTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum RecordWitness {
    CurrentWindowFrame,
    IndependentNativeRecord,
}

/// 缺失的归属证据（snake_case，固定顺序、去重，绝不回传 PID/路径/SID/argv）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum MissingEvidence {
    LiveProcessGeneration,
    OfficialCliIdentity,
    CurrentRootWitness,
    RecordWriterBinding,
    RecordPathIdentity,
    RecordFormBinding,
    UniqueLiveOwner,
    SharedPeerBinding,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub(super) struct RecordEvidence {
    pub same_host: bool,
    pub scope_allows: bool,
    pub device_valid: bool,
    pub form_matches: bool,
    pub root_matches: bool,
    pub live_process_generation: bool,
    pub official_cli_identity: bool,
    pub current_root_witness: bool,
    pub record_writer_binding: bool,
    pub record_path_identity: bool,
    pub record_form_binding: bool,
    pub unique_live_owner: bool,
    pub declaration_conflict: bool,
    pub witness: Option<RecordWitness>,
    pub shared_peer_binding: bool,
    pub live_target_verified: bool,
    pub window_busy: bool,
    pub send_eligible: bool,
}

impl Default for RecordEvidence {
    fn default() -> Self {
        Self {
            same_host: false,
            scope_allows: false,
            device_valid: false,
            form_matches: false,
            root_matches: false,
            live_process_generation: false,
            official_cli_identity: false,
            current_root_witness: false,
            record_writer_binding: false,
            record_path_identity: false,
            record_form_binding: false,
            unique_live_owner: false,
            declaration_conflict: true,
            witness: None,
            shared_peer_binding: false,
            live_target_verified: false,
            window_busy: false,
            send_eligible: false,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub(super) struct RecordAssessment {
    pub level: ReadLevel,
    pub missing: Vec<MissingEvidence>,
}

/// 纯判定：本窗帧或独立可信原生记录均可在写资格不足时支持已完成正文读取；
/// 无可靠归属证据（record 绑定/路径身份/根或形态不匹配）仍只给摘要。
fn assess_record(e: &RecordEvidence) -> RecordAssessment {
    let frame_witness = e.witness == Some(RecordWitness::CurrentWindowFrame);
    let independent = e.witness == Some(RecordWitness::IndependentNativeRecord);
    let record_witness = frame_witness || independent;
    let host_ok = e.same_host && e.scope_allows && e.device_valid;
    let root_ok = e.root_matches && e.current_root_witness && record_witness;
    let record_ok = e.record_writer_binding && e.record_path_identity && record_witness;
    let form_ok = e.form_matches && e.record_form_binding;
    let owner_ok = e.unique_live_owner && !e.declaration_conflict;
    let live_ok = e.live_process_generation && e.official_cli_identity;
    let read_base_ok = host_ok && root_ok && record_ok && form_ok && owner_ok;
    // 独立记录见证允许在无活窗/无写资格时读取已完成正文；帧见证仍要求活进程与官方身份。
    let can_read = read_base_ok && (independent || (frame_witness && live_ok));

    let mut missing = Vec::new();
    if !e.live_process_generation && !independent {
        missing.push(MissingEvidence::LiveProcessGeneration);
    }
    if !e.official_cli_identity && !independent {
        missing.push(MissingEvidence::OfficialCliIdentity);
    }
    if !root_ok {
        missing.push(MissingEvidence::CurrentRootWitness);
    }
    if !e.record_writer_binding || !record_witness {
        missing.push(MissingEvidence::RecordWriterBinding);
    }
    if !e.record_path_identity {
        missing.push(MissingEvidence::RecordPathIdentity);
    }
    if !form_ok {
        missing.push(MissingEvidence::RecordFormBinding);
    }
    if !owner_ok {
        missing.push(MissingEvidence::UniqueLiveOwner);
    }
    if missing.is_empty() && !host_ok {
        missing.push(MissingEvidence::OfficialCliIdentity);
    }

    let level = if !can_read {
        ReadLevel::Summary
    } else if frame_witness && live_ok && e.shared_peer_binding && e.live_target_verified {
        ReadLevel::VerifiedLiveTarget
    } else {
        ReadLevel::VerifiedRecord
    };
    RecordAssessment { level, missing }
}

type HandleStamp = (u64, u64, u64, Option<std::time::SystemTime>, u64);

fn handle_stamp(file: &std::fs::File) -> Option<HandleStamp> {
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((
            meta.dev(),
            meta.ino(),
            meta.len(),
            meta.modified().ok(),
            meta.nlink(),
        ))
    }
    #[cfg(not(unix))]
    {
        Some((0, 0, meta.len(), meta.modified().ok(), 0))
    }
}

fn path_matches_handle(path: &Path, file: &std::fs::File) -> bool {
    let Ok(a) = path.symlink_metadata() else {
        return false;
    };
    let Ok(b) = file.metadata() else {
        return false;
    };
    if !a.is_file() || !b.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        a.dev() == b.dev() && a.ino() == b.ino() && a.nlink() == 1 && b.nlink() == 1
    }
    #[cfg(not(unix))]
    {
        a.len() == b.len()
    }
}

/// 同一句柄有界核对记录头/行是否声明当前根与形态（不重新按路径打开）。
fn verify_record_header(handle: &mut std::fs::File, root: &str, form: ProcessForm) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    if handle.seek(SeekFrom::Start(0)).is_err() {
        return false;
    }
    let mut header = Vec::new();
    if (&mut *handle)
        .take(128 * 1024)
        .read_to_end(&mut header)
        .is_err()
    {
        return false;
    }
    let _ = handle.seek(SeekFrom::Start(0));
    let mut matched = false;
    for line in header.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(line) else {
            continue;
        };
        if crate::monitor::antigravity::transcript::matches_root(&v, root, form) {
            matched = true;
        } else if v.get("step_index").is_none()
            || v.get("conversation_id").is_some()
            || v.get("conversationId").is_some()
        {
            // 文件级声明或显式根不匹配：不得借用其它会话内容。
            return false;
        }
    }
    matched
}

/// 同根双窗冲突（契约 §1）：复用共享唯一判据（精确 pid+born+当前根复核）。
fn root_conflict_in(dir: &Path, root: &str, self_pid: u32, self_born: Option<u64>) -> bool {
    crate::monitor::antigravity::statusline::root_has_conflict(dir, root, self_pid, self_born)
}

fn lexical_clean(path: &Path) -> std::path::PathBuf {
    use std::path::Component;
    let mut out = std::path::PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub(in crate::remote) fn cli_view(pid: u32, generation: u64) -> Option<ViewFrame> {
    let dir = crate::monitor::hook_listener::default_events_dir();
    // 测试路由的合成 PID 不应查询真实进程。仅在影子目录存在同代候选时继续正常核验。
    #[cfg(test)]
    {
        let prefix = format!("ag-view-{pid}-");
        if !std::fs::read_dir(&dir)
            .ok()?
            .take(4096)
            .flatten()
            .any(|entry| {
                let name = entry.file_name();
                name.to_str()
                    .and_then(|s| s.strip_prefix(&prefix))
                    .and_then(|s| s.strip_suffix(".json"))
                    .and_then(|s| s.parse::<u64>().ok())
                    .is_some_and(|born| {
                        crate::monitor::hook_listener::view::seconds(born) == generation
                    })
            })
        {
            return None;
        }
    }
    crate::monitor::antigravity::statusline::live_view(&dir, pid, generation)
}

#[derive(Debug)]
struct Binding {
    pid: u32,
    generation: u64,
    form: ProcessForm,
    root: String,
    cwd: String,
    ambiguous: bool,
    view: Option<ViewFrame>,
}
impl PartialEq for Binding {
    fn eq(&self, other: &Self) -> bool {
        // 稳定身份相等；同一窗口的状态行普通刷新（order/ts）不使当前目标失效。
        self.pid == other.pid
            && self.generation == other.generation
            && self.form == other.form
            && self.root == other.root
            && self.cwd == other.cwd
            && self.ambiguous == other.ambiguous
            && match (&self.view, &other.view) {
                (None, None) => true,
                (Some(a), Some(b)) => a.same_window(b),
                _ => false,
            }
    }
}

fn archive_id(sid: &str) -> Option<(ProcessForm, u64, &str)> {
    match parse_id(sid) {
        Some((form, generation, _, root)) => Some((form, generation, root)),
        None => {
            let mut parts = sid.split(':');
            let (Some("agy"), Some(kind), Some(start), Some(root), None) = (
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
            ) else {
                return None;
            };
            let generation = start.parse::<i64>().ok()?;
            if generation <= 0
                || generation.to_string() != start
                || !crate::monitor::hook_listener::session_id_allowed(root)
            {
                return None;
            }
            let form = match kind {
                "app" => ProcessForm::App,
                "cli" => ProcessForm::Cli,
                _ => return None,
            };
            Some((form, generation as u64, root))
        }
    }
}

// 同形态同根的 transcript 续接时继续追加，只有最近一代已结束的归档可代表原会话。
pub(super) fn retain_archived(
    state: &RemoteState,
    rows: &mut Vec<crate::database::SessionArchiveRow>,
    displayed: &[Session],
) {
    rows.retain(|row| {
        row.agent_type != "antigravity"
            || super::candidate_scope_allows_session("antigravity", &row.session_id)
    });
    if !rows.iter().any(|row| row.agent_type == "antigravity") {
        return;
    }
    let snap = (state.fresh_session_snapshot)(FreshSessionMode::Forced);
    let mut active = std::collections::HashSet::new();
    let mut trusted = !snap.degraded;
    for session in snap
        .data
        .sessions
        .iter()
        .chain(displayed)
        .filter(|s| s.agent_type == AgentType::Antigravity)
    {
        match archive_id(&session.id) {
            Some((form, _, root)) if session.form == form => {
                active.insert((form == ProcessForm::App, root));
            }
            _ => trusted = false,
        }
    }
    let mut latest = HashMap::new();
    for (i, row) in rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.agent_type == "antigravity")
    {
        let Some((form, generation, root)) = archive_id(&row.session_id) else {
            continue;
        };
        let key = (form == ProcessForm::App, root);
        if !trusted
            || active.contains(&key)
            || row.form != Some(form)
            || row.dsh_instance_id.is_some()
            || row.updated_at.is_empty()
        {
            continue;
        }
        let Ok(seen) = chrono::DateTime::parse_from_rfc3339(&row.last_seen) else {
            continue;
        };
        let rank = (generation, seen, row.updated_at.as_str());
        let entry = latest.entry(key).or_insert((rank, Some(i)));
        if rank > entry.0 {
            *entry = (rank, Some(i));
        } else if rank == entry.0 && entry.1 != Some(i) {
            entry.1 = None;
        }
    }
    let keep: std::collections::HashSet<_> = latest.into_values().filter_map(|(_, i)| i).collect();
    let mut index = 0;
    rows.retain(|row| {
        let allowed = row.agent_type != "antigravity" || keep.contains(&index);
        index += 1;
        allowed
    });
}
struct Scope<'a> {
    state: &'a RemoteState,
    device: &'a str,
    host: &'a str,
    sid: &'a str,
}

impl Binding {
    fn readable(&self) -> bool {
        can_read_live(
            self.form,
            self.form == ProcessForm::App || self.view.is_some(),
            !self.ambiguous,
        )
    }
}

impl Scope<'_> {
    fn device(&self) -> Result<(), StatusCode> {
        self.device_with_scope(super::candidate_scope_allows_session)
    }

    fn device_with_scope(
        &self,
        allows_session: impl FnOnce(&str, &str) -> bool,
    ) -> Result<(), StatusCode> {
        // 专用读链早于通用 handler 分流，仍须在访问快照、归档或文件前通过同一候选围栏。
        if !allows_session("antigravity", self.sid) {
            return Err(StatusCode::FORBIDDEN);
        }
        if self.device.is_empty() || self.host.is_empty() {
            return Err(StatusCode::FORBIDDEN);
        }
        if host_id_from_payload(&(self.state.host_source)()).as_str() != Some(self.host) {
            return Err(StatusCode::CONFLICT);
        }
        self.state.store.with(|conn| {
            match pairing::device_valid_checked(
                conn,
                self.device,
                chrono::Utc::now().timestamp_millis(),
            ) {
                Ok(true) => Ok(()),
                Ok(false) => Err(StatusCode::FORBIDDEN),
                Err(_) => Err(StatusCode::SERVICE_UNAVAILABLE),
            }
        })
    }

    /// 候选范围拒绝与配对撤权区分：返回带稳定错误码的非空 403，避免客户端清全局草稿/标记。
    fn scope_denied() -> Response {
        json_no_store(
            StatusCode::FORBIDDEN,
            json!({"error":"candidate_scope_denied","reasonCode":"candidate_scope_denied"}),
        )
    }

    fn resolve(
        &self,
        #[allow(unused_variables)] live: &impl Fn(u32, u64) -> bool,
        observe: &impl Fn(u32, u64) -> Option<ViewFrame>,
    ) -> Result<(Binding, Session), StatusCode> {
        let permission = Trace::current().begin("B1.01");
        let result = permission.context().scope(|| {
            self.device()?;
            let (form, generation, pid, root) =
                parse_id(self.sid).ok_or(StatusCode::BAD_REQUEST)?;
            let snap = (self.state.fresh_session_snapshot)(FreshSessionMode::Cached);
            // 共享服务/看板短暂不可用是暂时状态，不是原会话丢失：返回 503，手机保留已核实内容。
            if snap.degraded {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            crate::remote::antigravity_control::ensure_visible(self.state, self.sid)?;
            let mut candidates = snap.data.sessions.iter().filter(|s| {
                s.agent_type == AgentType::Antigravity
                    && s.form == form
                    && s.id == self.sid
                    && s.pid == pid
            });
            let session = candidates.next().ok_or(StatusCode::CONFLICT)?;
            let ambiguous = candidates.next().is_some()
                || snap.data.sessions.iter().any(|s| {
                    s.agent_type == AgentType::Antigravity
                        && s.form == form
                        && s.id != self.sid
                        && parse_id(&s.id).is_some_and(|(_, _, _, id)| id == root)
                });
            // App 官方网页入口是主机级持久地址：不依赖 App 存活、PID 或启动代际。
            // 正文读取仍只给已核实原实例的会话；入口存在性不因实例退出而失效。
            let view = if form == ProcessForm::Cli && !ambiguous {
                let view = observe(pid, generation);
                if view.as_ref().is_some_and(|v| {
                    v.pid != pid
                        || v.frame.generation_ts != Some(generation as i64)
                        || v.frame.conversation_id != root
                }) {
                    return Err(StatusCode::CONFLICT);
                }
                view
            } else {
                None
            };
            Ok((
                Binding {
                    view,
                    pid: session.pid,
                    generation,
                    form,
                    root: root.to_owned(),
                    cwd: session.project_path.clone(),
                    ambiguous,
                },
                session.clone(),
            ))
        });
        match &result {
            Ok(_) => permission.ok(),
            Err(StatusCode::GONE) => permission.end(Outcome::Blocked, "target_hidden"),
            Err(StatusCode::FORBIDDEN) => permission.end(Outcome::Blocked, "revoked"),
            Err(StatusCode::SERVICE_UNAVAILABLE) => permission.end(Outcome::Failed, "unavailable"),
            Err(_) => permission.end(Outcome::Blocked, "target_changed"),
        }
        result
    }

    /// 文件读取和设备校验不共持数据库锁，返回前再次确认目标未被换代、隐藏或撤权。
    fn read<T>(
        &self,
        live: impl Fn(u32, u64) -> bool,
        observe: impl Fn(u32, u64) -> Option<ViewFrame>,
        reader: impl FnOnce(&Binding) -> Result<T, StatusCode>,
    ) -> Result<(T, Binding, Session), StatusCode> {
        let (before, _) = self.resolve(&live, &observe)?;
        let value = reader(&before)?;
        let (after, session) = self.resolve(&live, &observe)?;
        if before != after
            || before
                .view
                .as_ref()
                .zip(after.view.as_ref())
                .is_some_and(|(a, b)| b.order < a.order || (a.order == b.order && a != b))
        {
            return Err(StatusCode::CONFLICT);
        }
        self.device()?;
        Ok((value, after, session))
    }

    // 旧归档身份没有 PID。仅此处兼容，绝不借此放宽活卡校验。
    fn history(&self, params: &HashMap<String, String>) -> Result<Value, StatusCode> {
        let arg = |key: &str| params.get(key).map(String::as_str).unwrap_or_default();
        let (form, _, root) = archive_id(self.sid).ok_or(StatusCode::CONFLICT)?;
        if arg("form")
            != if form == ProcessForm::App {
                "app"
            } else {
                "cli"
            }
            || arg("archive_version").is_empty()
            || arg("last_seen_at").is_empty()
            || !params.contains_key("project_path")
        {
            return Err(StatusCode::CONFLICT);
        }
        let verify = || {
            self.device()?;
            let mut archived = (self.state.archive_source)();
            retain_archived(self.state, &mut archived, &[]);
            let mut rows = archived
                .into_iter()
                .filter(|row| row.session_id == self.sid && row.agent_type == "antigravity");
            let row = rows.next().ok_or(StatusCode::CONFLICT)?;
            if rows.next().is_some()
                || row.dsh_instance_id.is_some()
                || row.form != Some(form)
                || row.last_seen != arg("last_seen_at")
                || row.updated_at != arg("archive_version")
                || row.project_path != arg("project_path")
            {
                return Err(StatusCode::CONFLICT);
            }
            Ok(row.first_seen)
        };
        let first_seen = verify()?;
        let project_path = arg("project_path");
        let recorded = (self.state.home_source)()
            .filter(|h| Path::new(h).is_absolute())
            .ok_or("no_transcript")
            .and_then(|home| {
                content::antigravity::read_form(
                    Path::new(&home),
                    root,
                    (!project_path.is_empty()).then_some(project_path),
                    arg("limit").parse().unwrap_or(200),
                    arg("before").parse().unwrap_or(0),
                    form,
                )
            });
        let reason = recorded.as_ref().err().copied().unwrap_or("recorded");
        if reason == "ambiguous_instance" {
            return Err(StatusCode::CONFLICT);
        }
        let mut body = json!({"hostId":self.host,"messages":[],"truncated":false,"antigravity":{
            "sessionId":self.sid,"form":form,"archiveVersion":arg("archive_version"),"reason":reason,"pending":false,
            "capabilities":{"read":recorded.is_ok(),"send":false,"queue":false,"stop":false,"approval":false,"question":false,"plan":false}
        }});
        if let Ok(data) = recorded {
            body["messages"] = json!(data.page.messages);
            body["files"] = json!(data.files);
            body["truncated"] = json!(data.page.truncated);
            if let Some(cursor) = data.page.older_before {
                body["olderBefore"] = json!(cursor);
            }
        }
        if verify()? != first_seen {
            return Err(StatusCode::CONFLICT);
        }
        self.device()?;
        Ok(body)
    }

    fn read_preview(
        &self,
        path: &str,
        roots: files::ProtectedFileRoots,
        observe: impl Fn(u32, u64) -> Option<ViewFrame>,
    ) -> Result<FileReadOutcome, StatusCode> {
        self.read_preview_with(live_app, path, roots, observe)
    }

    fn read_preview_with(
        &self,
        live: impl Fn(u32, u64) -> bool,
        path: &str,
        roots: files::ProtectedFileRoots,
        observe: impl Fn(u32, u64) -> Option<ViewFrame>,
    ) -> Result<FileReadOutcome, StatusCode> {
        let (outcome, _, _) = self.read(live, observe, |binding| {
            if !binding.readable() {
                return Err(StatusCode::CONFLICT);
            }
            let home = (self.state.home_source)();
            let _roots = roots().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            let cwd_path = Path::new(&binding.cwd);
            let raw_abs = Path::new(path).to_path_buf();
            let cwd_resolved = cwd_path
                .canonicalize()
                .unwrap_or_else(|_| lexical_clean(cwd_path));
            let resolve_under_cwd = |raw: &Path| -> std::path::PathBuf {
                let joined = if raw.is_absolute() {
                    raw.to_path_buf()
                } else {
                    cwd_resolved.join(raw)
                };
                lexical_clean(&joined)
            };
            let canon_file_key = |p: &Path| -> String {
                let resolved = resolve_under_cwd(p);
                let parent = resolved.parent().unwrap_or(Path::new(""));
                let name = resolved.file_name().unwrap_or_default();
                if let Ok(cp) = parent.canonicalize() {
                    cp.join(name).to_string_lossy().into_owned()
                } else {
                    resolved.to_string_lossy().into_owned()
                }
            };
            let requested_abs = resolve_under_cwd(&raw_abs);
            let requested_key = canon_file_key(&requested_abs);
            // 请求路径本身绝不可包含符号链接/链接组件（逐级 nofollow 打开验证），nlink==1。
            if binding.form == ProcessForm::Cli {
                let Some(home_dir) = home.as_deref().filter(|h| Path::new(h).is_absolute()) else {
                    return Err(StatusCode::CONFLICT);
                };
                // I6：授权索引在消息分页之前从完整有界快照构建，不按 before=0 截断。
                let data = content::antigravity::read_authorized_files(
                    Path::new(home_dir),
                    &binding.root,
                    Some(&binding.cwd),
                    binding.form,
                );
                let data = match data {
                    Ok(d) => d,
                    Err("ambiguous_instance") => return Err(StatusCode::CONFLICT),
                    Err(_) => return Err(StatusCode::FORBIDDEN),
                };
                let target_key = requested_key.clone();
                // 检查目标是否属于本会话正式投影文件列表（路径完全一致，或经 lexical_clean 归一一致）；
                // 校验服务端给出的绝对路径项自身也无链接、位于允许范围（cwd 或 .gemini 会话产物根）。
                for entry in &data {
                    let entry_abs = resolve_under_cwd(Path::new(&entry.path));
                    if canon_file_key(&entry_abs) != target_key {
                        continue;
                    }
                    // 请求对象与投影条目必须指向同一文件 inode，且均无符号链接父目录别名绕过。
                    let requested_meta = std::fs::symlink_metadata(&requested_abs).ok();
                    let entry_meta = std::fs::symlink_metadata(&entry_abs).ok();
                    let same_inode = match (&requested_meta, &entry_meta) {
                        (Some(a), Some(b)) => {
                            if a.file_type().is_symlink() || b.file_type().is_symlink() {
                                false
                            } else {
                                #[cfg(unix)]
                                {
                                    use std::os::unix::fs::MetadataExt;
                                    a.dev() == b.dev() && a.ino() == b.ino()
                                }
                                #[cfg(not(unix))]
                                {
                                    true
                                }
                            }
                        }
                        _ => false,
                    };
                    if !same_inode {
                        return Err(StatusCode::FORBIDDEN);
                    }
                    // 对服务端投影条目解析出的实际目标路径做不解引用读取：逐级 nofollow、nlink==1、句柄元数据核验。
                    // 先解析父目录真实路径（规避 macOS `/var -> /private/var` 链接歧义），但不解析末段文件自身链接。
                    let resolved_target: std::path::PathBuf = entry_abs
                        .parent()
                        .and_then(|par| par.canonicalize().ok())
                        .map(|cpar| cpar.join(entry_abs.file_name().unwrap_or_default()))
                        .unwrap_or_else(|| entry_abs.clone());
                    let hit = files::read_file_exact_preview(&resolved_target, home.as_deref())
                        .ok()
                        .map(|(b, m)| (b, m))
                        .filter(|(b, _)| b.len() as u64 <= 16 * 1024 * 1024);
                    if let Some((bytes, mime)) = hit {
                        return Ok(FileReadOutcome::Found(bytes, mime));
                    }
                    return Err(StatusCode::FORBIDDEN);
                }
                return Err(StatusCode::FORBIDDEN);
            }

            Ok(
                match files::read_file_safe_with_roots(&binding.cwd, path, home.as_deref(), &_roots)
                {
                    Ok((bytes, mime)) => FileReadOutcome::Found(bytes, mime),
                    Err(e) => FileReadOutcome::Rejected(e),
                },
            )
        })?;
        Ok::<_, StatusCode>(outcome)
    }

    fn payload(
        &self,
        limit: usize,
        before: usize,
        files_only: bool,
        live: impl Fn(u32, u64) -> bool,
        observe: impl Fn(u32, u64) -> Option<ViewFrame>,
    ) -> Result<Value, StatusCode> {
        // I4：CLI 的三级阅读准入由 assess_record 决定，决定通过后才投影完整正文与文件；
        // App 保留其原有 live_app 官方实例见证语义（无 CLI 窗口帧概念）。
        let mut cli_assessment = None;
        let (recorded, binding, session) = self.read(live, observe, |b| {
            if b.ambiguous {
                return Ok(Err("ambiguous_instance"));
            }
            let Some(home) = (self.state.home_source)().filter(|h| Path::new(h).is_absolute())
            else {
                return Ok(Err("no_transcript"));
            };
            if b.form == ProcessForm::Cli {
                let data_root = Path::new(&home).join(".gemini/antigravity-cli");
                let tpath = crate::monitor::antigravity::transcript::file(&data_root, &b.root)
                    .ok()
                    .flatten();
                let mut handle = match content::antigravity::open_form_handle(
                    Path::new(&home),
                    &b.root,
                    ProcessForm::Cli,
                ) {
                    Ok((h, _)) => Some(h),
                    Err(_) => None,
                };
                let stamp_before = handle.as_ref().and_then(handle_stamp);
                let header_ok = handle
                    .as_mut()
                    .is_some_and(|h| verify_record_header(h, &b.root, ProcessForm::Cli));
                let path_ok = tpath
                    .as_ref()
                    .zip(handle.as_ref())
                    .is_some_and(|(p, h)| path_matches_handle(p, h));
                let record_ok = header_ok && stamp_before.is_some();
                let self_born = b.view.as_ref().map(|v| v.born).or_else(|| {
                    crate::monitor::antigravity::statusline::live_view(
                        &crate::monitor::hook_listener::default_events_dir(),
                        b.pid,
                        b.generation,
                    )
                    .map(|v| v.born)
                });
                let conflict = root_conflict_in(
                    &crate::monitor::hook_listener::default_events_dir(),
                    &b.root,
                    b.pid,
                    self_born,
                );
                let evidence = RecordEvidence {
                    same_host: true,
                    scope_allows: true,
                    device_valid: true,
                    form_matches: true,
                    root_matches: b.view.as_ref().is_some_and(|v| {
                        v.frame.conversation_id == b.root
                            && v.frame.generation_ts == Some(b.generation as i64)
                    }) || (header_ok && record_ok),
                    live_process_generation: b.view.is_some(),
                    official_cli_identity: b.view.is_some(),
                    current_root_witness: b.view.is_some() || (header_ok && record_ok),
                    record_writer_binding: record_ok,
                    record_path_identity: path_ok && record_ok,
                    record_form_binding: header_ok,
                    unique_live_owner: !b.ambiguous && !conflict,
                    declaration_conflict: false,
                    witness: if b.view.is_some() {
                        Some(RecordWitness::CurrentWindowFrame)
                    } else if record_ok && path_ok {
                        Some(RecordWitness::IndependentNativeRecord)
                    } else {
                        None
                    },
                    shared_peer_binding: false,
                    live_target_verified: false,
                    window_busy: false,
                    send_eligible: false,
                };
                let assess = assess_record(&evidence);
                let allowed = assess.level != ReadLevel::Summary;
                cli_assessment = Some(assess);
                if !allowed {
                    return Ok(Err(if tpath.is_some() {
                        "cli_unavailable"
                    } else {
                        "no_transcript"
                    }));
                }
                let Some(mut handle) = handle else {
                    return Ok(Err("no_transcript"));
                };
                let read_result = content::antigravity::read_form_from_handle(
                    Path::new(&home),
                    &mut handle,
                    &b.root,
                    Some(&b.cwd),
                    limit,
                    before,
                    ProcessForm::Cli,
                );
                if read_result.is_ok() {
                    let after = handle_stamp(&handle);
                    if after.is_none()
                        || after != stamp_before
                        || !tpath
                            .as_ref()
                            .is_some_and(|p| path_matches_handle(p, &handle))
                    {
                        return Ok(Err("cli_unavailable"));
                    }
                }
                return Ok(read_result);
            }
            if !b.readable() {
                return Ok(Err("cli_unavailable"));
            }
            Ok(content::antigravity::read_form(
                Path::new(&home),
                &b.root,
                Some(&b.cwd),
                limit,
                before,
                b.form,
            ))
        })?;
        let reason = recorded.as_ref().err().copied().unwrap_or("recorded");
        let missing_evidence: Vec<&str> = cli_assessment
            .as_ref()
            .map(|a| {
                a.missing
                    .iter()
                    .map(|m| match m {
                        MissingEvidence::LiveProcessGeneration => "live_process_generation",
                        MissingEvidence::OfficialCliIdentity => "official_cli_identity",
                        MissingEvidence::CurrentRootWitness => "current_root_witness",
                        MissingEvidence::RecordWriterBinding => "record_writer_binding",
                        MissingEvidence::RecordPathIdentity => "record_path_identity",
                        MissingEvidence::RecordFormBinding => "record_form_binding",
                        MissingEvidence::UniqueLiveOwner => "unique_live_owner",
                        MissingEvidence::SharedPeerBinding => "shared_peer_binding",
                    })
                    .collect()
            })
            .unwrap_or_default();
        // App 可达且已读时保持既有 body 可读语义；缺见证的 summary 标志只用于无帧 CLI。
        let read_level_str = match binding.form {
            ProcessForm::App => {
                if recorded.is_ok() {
                    "verified_record"
                } else {
                    "summary"
                }
            }
            ProcessForm::Cli => {
                if recorded.is_ok() {
                    "verified_record"
                } else {
                    "summary"
                }
            }
        };
        let mut meta = json!({
            "sessionId":self.sid, "form":binding.form, "reason":reason,
            "readLevel":read_level_str, "missingEvidence":missing_evidence,
            "pending":session.status == SessionStatus::Waiting && session.status_uncertain != Some(true)
                && !session.status_reason.as_deref().is_some_and(|s|s.starts_with("stop_") || s.starts_with("subagent_stop_")),
            "capabilities":{"read":recorded.is_ok(), "send":false, "queue":false, "stop":false,
                "approval":false, "question":false, "plan":false}
        });
        if !files_only {
            use crate::{
                database::dao::antigravity_control as ledger, remote::antigravity_control::dispatch,
            };
            let error = if binding.ambiguous {
                Some("multiple_owners")
            } else if binding.form == ProcessForm::Cli && binding.view.is_none() {
                Some("frame_invalid")
            } else if session.status_uncertain == Some(true) {
                Some("turn_unknown")
            } else {
                None
            };
            meta["operationStatus"] = json!(dispatch::explain(self.state, binding.form, error));
            #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
            crate::r6_harness::after_explanation();
            if let Some(window) = binding.view.as_ref() {
                let grant = self
                    .state
                    .store
                    .with(|c| ledger::grant(c, self.device))
                    .ok()
                    .and_then(|g| u64::try_from(g).ok());
                if let Some(scope) = grant.and_then(|g| {
                    dispatch::draft_scope(
                        self.host,
                        &ledger::device_key(self.device),
                        g,
                        &session,
                        Some(window.born),
                    )
                }) {
                    meta["draftScope"] = json!(scope);
                }
            }
        }
        // App 官方网页入口只依赖当前主机已保存的合法官方地址与设备访问权；
        // 不依赖 App 是否运行、PID、代际、实例是否唯一或会话正文是否可读。
        if !files_only && binding.form == ProcessForm::App {
            if let Some(url) = self.state.store.with(|c| saved_official_url(c)) {
                meta["officialUrl"] = Value::String(url);
            }
        }
        if !files_only && binding.readable() {
            meta["control"] = json!(
                crate::remote::antigravity_control::wire::ControlView::readonly(
                    self.host,
                    self.sid,
                    binding.form
                )
            );
            if let Some(scope) = meta.get("draftScope").cloned() {
                meta["control"]["draftScope"] = scope;
            }
            if binding.form == ProcessForm::Cli && session.status_uncertain != Some(true) {
                if let Some(mode @ ("plan" | "auto" | "accept-edits")) = binding
                    .view
                    .as_ref()
                    .and_then(|v| v.frame.cycle_mode.as_deref())
                {
                    meta["control"]["currentMode"] = json!(mode);
                }
            }
        }
        if !files_only && binding.form == ProcessForm::Cli && !binding.ambiguous {
            if let Some(url) = binding
                .view
                .as_ref()
                .and_then(|v| cli_official_url(self.sid, v.born))
            {
                meta["cliOfficialUrl"] = Value::String(url);
            }
        }
        let mut body =
            json!({"hostId":self.host, "antigravity":meta, "truncated":false, "files":[]});
        if !files_only {
            body["messages"] = json!([]);
        }
        if let Ok(data) = recorded {
            body["files"] = json!(data.files);
            body["truncated"] = json!(data.page.truncated);
            if !files_only {
                body["messages"] = json!(data.page.messages);
                if let Some(cursor) = data.page.older_before {
                    body["olderBefore"] = json!(cursor);
                }
            }
        }
        self.device()?;
        crate::remote::antigravity_control::ensure_visible(self.state, self.sid)?;
        Ok(body)
    }
}

pub(super) async fn page(
    st: Arc<RemoteState>,
    headers: HeaderMap,
    params: HashMap<String, String>,
    files_only: bool,
    policy: &crate::remote::candidate_read_scope::CandidatePolicy,
) -> Result<Response, StatusCode> {
    let sid = params
        .get("session_id")
        .map(String::as_str)
        .unwrap_or_default();
    let allowed = match policy {
        crate::remote::candidate_read_scope::CandidatePolicy::Absent => true,
        crate::remote::candidate_read_scope::CandidatePolicy::Active(scope) => {
            scope.allows("antigravity", sid)
        }
        crate::remote::candidate_read_scope::CandidatePolicy::Invalid(_) => false,
    };
    if !allowed {
        return Ok(Scope::scope_denied());
    }
    let device = gate::extract_device(&headers).ok_or(StatusCode::FORBIDDEN)?;
    if params.contains_key("windowIdentity")
        || params.contains_key("instanceId")
        || params
            .get("history")
            .is_some_and(|v| v != "1" || files_only)
    {
        return Err(StatusCode::CONFLICT);
    }
    let trace = Trace::from_headers(&headers, false);
    let payload = tokio::task::spawn_blocking(move || {
        trace.scope(|| {
            let arg = |key: &str| params.get(key).map(String::as_str).unwrap_or_default();
            if arg("agent_type") != "antigravity" {
                return Err(StatusCode::CONFLICT);
            }
            let scope = Scope {
                state: &st,
                device: &device,
                host: arg("expected_host_id"),
                sid: arg("session_id"),
            };
            if params.contains_key("history") {
                return scope.history(&params);
            }
            scope.payload(
                arg("limit").parse().unwrap_or(200),
                arg("before").parse().unwrap_or(0),
                files_only,
                live_app,
                cli_view,
            )
        })
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut response = match payload {
        Err(StatusCode::GONE) => crate::remote::antigravity_control::hidden_target_response(),
        other => json_no_store(StatusCode::OK, other?),
    };
    trace.echo(response.headers_mut());
    Ok(response)
}

pub(super) async fn preview(
    st: Arc<RemoteState>,
    headers: HeaderMap,
    roots: files::ProtectedFileRoots,
    sid: String,
    host: String,
    path: String,
    policy: &crate::remote::candidate_read_scope::CandidatePolicy,
) -> Result<Response, StatusCode> {
    let allowed = match policy {
        crate::remote::candidate_read_scope::CandidatePolicy::Absent => true,
        crate::remote::candidate_read_scope::CandidatePolicy::Active(scope) => {
            scope.allows("antigravity", &sid)
        }
        crate::remote::candidate_read_scope::CandidatePolicy::Invalid(_) => false,
    };
    if !allowed {
        return Ok(Scope::scope_denied());
    }
    let device = gate::extract_device(&headers).ok_or(StatusCode::FORBIDDEN)?;
    let trace = Trace::from_headers(&headers, false);
    let outcome = tokio::task::spawn_blocking(move || {
        let span = trace.begin("A4.04");
        let outcome = span.context().scope(|| {
            let scope = Scope {
                state: &st,
                device: &device,
                host: &host,
                sid: &sid,
            };
            scope.read_preview(&path, roots, cli_view)
        });
        match &outcome {
            Ok(FileReadOutcome::Found(..)) => span.ok(),
            Err(StatusCode::GONE) => span.end(Outcome::Blocked, "target_hidden"),
            Err(StatusCode::SERVICE_UNAVAILABLE) => span.end(Outcome::Failed, "unavailable"),
            _ => span.end(Outcome::Blocked, "file_denied"),
        }
        outcome
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut response = match outcome {
        Err(StatusCode::GONE) => crate::remote::antigravity_control::hidden_target_response(),
        other => file_read_response(other?)?,
    };
    trace.echo(response.headers_mut());
    Ok(response)
}

#[cfg(test)]
#[path = "antigravity/assess_tests_r4_wp2.rs"]
mod assess_tests_r4_wp2;
#[cfg(test)]
#[path = "antigravity/tests_r4_wp2.rs"]
mod tests_r4_wp2;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::{
        pairing::{DeviceStore, NewDevice},
        server::test_remote_state_with_native_hub,
    };
    use crate::session::SessionsResponse;
    use std::sync::Mutex;

    #[test]
    fn agy_r2_candidate_scope_denied_is_non_empty_403() {
        let response = Scope::scope_denied();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = futures::executor::block_on(async {
            axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap()
        });
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["error"], "candidate_scope_denied");
        assert_eq!(value["reasonCode"], "candidate_scope_denied");

        // 路由级：Active 策略未批准该会话时，page/preview 预检返回同一非空 403。
        let tmp = tempfile::tempdir().unwrap();
        let (st, _sessions) = fixture(tmp.path());
        let root = tmp.path().join("approved");
        std::fs::create_dir_all(&root).unwrap();
        let scope = crate::remote::candidate_read_scope::scope_from_values(
            true,
            root.to_str(),
            root.to_str(),
            Some("some-other-session"),
        )
        .unwrap()
        .unwrap();
        let policy = crate::remote::candidate_read_scope::CandidatePolicy::Active(scope);
        let mut params = HashMap::new();
        params.insert("agent_type".into(), "antigravity".into());
        params.insert("session_id".into(), "agy:cli:100:17:a".into());
        params.insert("expected_host_id".into(), "test-host-stable".into());
        let mut headers = HeaderMap::new();
        headers.insert("cookie", "mam_device=paired".parse().unwrap());
        let st = Arc::new(st);
        for files_only in [false, true] {
            let response = futures::executor::block_on(page(
                st.clone(),
                headers.clone(),
                params.clone(),
                files_only,
                &policy,
            ))
            .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            let body = futures::executor::block_on(async {
                axum::body::to_bytes(response.into_body(), 4096)
                    .await
                    .unwrap()
            });
            let value: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(value["reasonCode"], "candidate_scope_denied");
        }
        let preview = futures::executor::block_on(preview(
            st,
            headers,
            Arc::new(|| Ok(vec![])),
            "agy:cli:100:17:a".into(),
            "test-host-stable".into(),
            "/tmp/x".into(),
            &policy,
        ))
        .unwrap();
        assert_eq!(preview.status(), StatusCode::FORBIDDEN);
        let body = futures::executor::block_on(async {
            axum::body::to_bytes(preview.into_body(), 4096)
                .await
                .unwrap()
        });
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["reasonCode"], "candidate_scope_denied");
    }

    #[test]
    fn agy_candidate_scope_is_required_before_host_or_sources() {
        let temp = tempfile::tempdir().unwrap();
        let (mut st, _) = fixture(temp.path());
        st.host_source = Box::new(|| panic!("denied scope must not look up host or sources"));
        let scope = Scope {
            state: &st,
            device: "paired",
            host: "test-host-stable",
            sid: "agy:cli:100:1:test",
        };
        assert_eq!(
            scope.device_with_scope(|tool, sid| {
                assert_eq!((tool, sid), ("antigravity", scope.sid));
                false
            }),
            Err(StatusCode::FORBIDDEN),
        );
    }

    #[test]
    fn agy_history_rechecks_version_and_device_after_read() {
        use std::sync::atomic::{AtomicBool, Ordering};
        for revoke in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let (mut st, sessions) = fixture(temp.path());
            sessions.lock().unwrap().clear();
            let changed = Arc::new(AtomicBool::new(false));
            let seen = changed.clone();
            st.archive_source = Box::new(move || {
                vec![crate::database::SessionArchiveRow {
                    form: Some(ProcessForm::App),
                    session_id: "agy:app:100:a".into(),
                    agent_type: "antigravity".into(),
                    dsh_instance_id: None,
                    project_path: "/demo".into(),
                    project_name: "demo".into(),
                    title: None,
                    last_status: "idle".into(),
                    first_seen: "first".into(),
                    last_seen: "2026-12-18T00:00:00Z".into(),
                    updated_at: if seen.load(Ordering::SeqCst) {
                        "v2"
                    } else {
                        "v1"
                    }
                    .into(),
                }]
            });
            let store = st.store.clone();
            st.home_source = Box::new(move || {
                if revoke {
                    store.with(|c| pairing::revoke_device(c, "paired").unwrap());
                } else {
                    changed.store(true, Ordering::SeqCst);
                }
                None
            });
            let params = [
                ("form", "app"),
                ("last_seen_at", "2026-12-18T00:00:00Z"),
                ("archive_version", "v1"),
                ("project_path", "/demo"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
            let scope = Scope {
                state: &st,
                device: "paired",
                host: "test-host-stable",
                sid: "agy:app:100:a",
            };
            assert_eq!(
                scope.history(&params).unwrap_err(),
                if revoke {
                    StatusCode::FORBIDDEN
                } else {
                    StatusCode::CONFLICT
                }
            );
        }
    }
    #[test]
    fn agy_history_only_latest_generation_is_visible_and_resumption_cancels_read() {
        let temp = tempfile::tempdir().unwrap();
        let (mut st, sessions) = fixture(temp.path());
        let row = |sid: &str| crate::database::SessionArchiveRow {
            form: Some(archive_id(sid).unwrap().0),
            session_id: sid.into(),
            agent_type: "antigravity".into(),
            dsh_instance_id: None,
            project_path: "/demo".into(),
            project_name: "demo".into(),
            title: None,
            last_status: "idle".into(),
            first_seen: "first".into(),
            last_seen: "2026-12-18T00:00:00Z".into(),
            updated_at: "v1".into(),
        };
        let old = row("agy:cli:100:a");
        let latest = row("agy:cli:200:22:a");
        let app = row("agy:app:100:a");
        sessions.lock().unwrap().clear();
        let mut rows = vec![old.clone(), latest.clone(), app.clone()];
        retain_archived(&st, &mut rows, &[]);
        assert_eq!(
            rows.iter()
                .map(|r| r.session_id.as_str())
                .collect::<Vec<_>>(),
            ["agy:cli:200:22:a", "agy:app:100:a"]
        );
        let mut resumed = card("agy:cli:300:33:a");
        resumed.pid = 33;
        sessions.lock().unwrap().push(resumed.clone());
        retain_archived(&st, &mut rows, &[]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].form, Some(ProcessForm::App));
        let params = [
            ("form", "cli"),
            ("last_seen_at", "2026-12-18T00:00:00Z"),
            ("archive_version", "v1"),
            ("project_path", "/demo"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        st.archive_source = Box::new(move || vec![old.clone()]);
        let scope = |state: &RemoteState| {
            Scope {
                state,
                device: "paired",
                host: "test-host-stable",
                sid: "agy:cli:100:a",
            }
            .history(&params)
        };
        st.home_source = Box::new(|| panic!("续接时不应读取正文"));
        assert_eq!(scope(&st).unwrap_err(), StatusCode::CONFLICT);
        *sessions.lock().unwrap() = vec![card("agy:app:300:17:a")];
        let live = sessions.clone();
        st.home_source = Box::new(move || {
            live.lock().unwrap().push(resumed.clone());
            None
        });
        assert_eq!(scope(&st).unwrap_err(), StatusCode::CONFLICT);
        assert_eq!(sessions.lock().unwrap().len(), 2);
        st.fresh_session_snapshot = Box::new(|_| {
            let mut snap = crate::adapter::scan_bus::FreshSnapshot::from(SessionsResponse {
                sessions: vec![],
                total_count: 0,
                waiting_count: 0,
            });
            snap.degraded = true;
            snap
        });
        assert_eq!(scope(&st).unwrap_err(), StatusCode::CONFLICT);
        let mut rows = vec![latest, app];
        retain_archived(&st, &mut rows, &[]);
        assert!(rows.is_empty());
    }

    fn card(id: &str) -> Session {
        let (form, _, _, _) = parse_id(id).unwrap();
        serde_json::from_value(json!({
            "id": id, "agentType":"antigravity", "projectName":"fixture", "projectPath":"/project",
            "status":"waiting","lastMessageSubagentReport":false, "flapFromSubagentActivity":false,
            "lastActivityAt":"2026-12-19T01:00:00Z", "pid":17, "cpuUsage":0,"activeSubagentCount":0,
            "form":form, "jumpSupported":false, "unread":false
        }))
        .unwrap()
    }

    fn fixture(home: &Path) -> (RemoteState, Arc<Mutex<Vec<Session>>>) {
        let hub = crate::services::opencode_native::NativeHub::new(DeviceStore::memory());
        let mut st = test_remote_state_with_native_hub(Arc::new(hub));
        let sessions = Arc::new(Mutex::new(vec![
            card("agy:app:100:17:a"),
            card("agy:app:100:17:b"),
            card("agy:cli:100:17:a"),
        ]));
        let read = sessions.clone();
        st.fresh_session_snapshot = Box::new(move |_| {
            let sessions = read.lock().unwrap().clone();
            SessionsResponse {
                total_count: sessions.len(),
                waiting_count: 0,
                sessions,
            }
            .into()
        });
        let path = home.to_string_lossy().into_owned();
        st.home_source = Box::new(move || Some(path.clone()));
        st.store.with(|c| {
            pairing::persist_device(c, &NewDevice {
                id:"paired".into(),name:"fixture".into(),ua:"test".into(),origin_ip:"test".into(),via:"lan".into(),
                paired_at:chrono::Utc::now().timestamp_millis(),
            }).unwrap();
            c.execute_batch("CREATE TABLE antigravity_remote(slot INTEGER PRIMARY KEY,pid INTEGER,generation INTEGER,instance_id TEXT);
                INSERT INTO antigravity_remote VALUES(1,17,100,'fixture-id');").unwrap();
        });
        (st, sessions)
    }

    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    #[tokio::test]
    async fn agy_r6_t14_03_trace_join() {
        // 独立进程独占测试 logger，不影响其他用例。
        const CHILD: &str = "TUVIS_TRACE14_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .env(CHILD, "1")
                .args([
                    "agy_r6_t14_03_trace_join",
                    "--test-threads=1",
                    "--nocapture",
                ])
                .status()
                .unwrap();
            assert!(result.success());
            return;
        }
        use crate::r6_harness::{trace_capture_start, trace_events};
        trace_capture_start();
        let tmp = tempfile::tempdir().unwrap();
        let (st, sessions) = fixture(tmp.path());
        sessions.lock().unwrap()[0].project_path = tmp.path().to_string_lossy().into_owned();
        let path = tmp
            .path()
            .join(".gemini/antigravity/brain/a")
            .join(crate::monitor::antigravity::transcript::LOG);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let rows = [
            json!({"step_index":1,"type":"USER_INPUT","status":"DONE","source":"ambiguous","content":"PRIVATE-input"}),
            json!({"step_index":2,"type":"PLANNER_RESPONSE","status":"DONE","content":"PRIVATE-answer"}),
        ];
        std::fs::write(&path, format!("{}\n{}\n", rows[0], rows[1])).unwrap();
        let st = Arc::new(st);
        let id = "abcd0123abcd0123abcd0123abcd0123";
        let parent = "1234abcd1234abcd1234abcd1234abcd";
        let mut headers = HeaderMap::new();
        headers.insert(
            "cookie",
            format!("{}=paired", gate::device_cookie_name())
                .parse()
                .unwrap(),
        );
        headers.insert("x-tuvis-trace", id.parse().unwrap());
        headers.insert("x-tuvis-trace-span", parent.parse().unwrap());
        headers.insert("x-tuvis-trace-attempt", "7".parse().unwrap());
        let params = HashMap::from([
            ("session_id".into(), "agy:app:100:17:a".into()),
            ("expected_host_id".into(), "test-host-stable".into()),
            ("agent_type".into(), "antigravity".into()),
        ]);
        let policy = crate::remote::candidate_read_scope::CandidatePolicy::Absent;
        let response = page(st.clone(), headers.clone(), params.clone(), false, &policy)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value: Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 65536)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(value["messages"][1]["content"], "PRIVATE-answer");
        assert_eq!(value["messages"][0]["kind"], "system-note");
        let file = preview(
            st.clone(),
            headers.clone(),
            Arc::new(|| Ok(vec![])),
            "agy:app:100:17:a".into(),
            "test-host-stable".into(),
            "PRIVATE-missing".into(),
            &policy,
        )
        .await;
        assert!(!file.is_ok_and(|r| r.status().is_success()));
        headers.insert(
            "cookie",
            format!("{}=PRIVATE-revoked", gate::device_cookie_name())
                .parse()
                .unwrap(),
        );
        assert_eq!(
            page(st, headers, params, false, &policy).await.unwrap_err(),
            StatusCode::FORBIDDEN
        );
        let all = trace_events();
        assert!(!json!(all).to_string().contains("PRIVATE"));
        let events: Vec<_> = all.iter().filter(|e| e["traceId"] == id).collect();
        for (node, outcome, reason) in [
            ("B1.01", "ok", None),
            ("A4.03", "blocked", Some("envelope_ambiguous")),
            ("D2.01", "unknown", Some("no_observation")),
            ("A4.04", "blocked", Some("file_denied")),
            ("B1.01", "blocked", Some("revoked")),
        ] {
            assert!(
                events.iter().any(|e| e["node"] == node
                    && e["event"] == "end"
                    && e["attempt"] == 7
                    && e["outcome"] == outcome
                    && e["reason"] == json!(reason)),
                "{node} {outcome}"
            );
        }
        assert!(events
            .iter()
            .any(|e| e["node"] == "B1.01" && e["parentSpanId"] == parent));
    }

    #[test]
    fn agy_p4_t25_observed_mode_readonly() {
        let tmp = tempfile::tempdir().unwrap();
        let (state, _sessions) = fixture(tmp.path());
        let scope = Scope {
            state: &state,
            device: "paired",
            host: "test-host-stable",
            sid: "agy:cli:100:17:a",
        };
        for (mode, expected) in [
            ("plan", Some("plan")),
            ("auto", Some("auto")),
            ("accept-edits", Some("accept-edits")),
            ("other", None),
            ("plan\n", None),
        ] {
            let body = scope.payload(200, 0, false, |_, _| panic!(), |_, _| Some(ViewFrame {
                pid:17, born:100_000_001, order:101_000_001,
                frame: serde_json::from_value(json!({"conversationId":"a","generationTs":100,"ts":101,"cycleMode":mode})).unwrap(),
            })).unwrap();
            let control = &body["antigravity"]["control"];
            assert_eq!(control["currentMode"].as_str(), expected);
            assert_eq!(control["allowed"], json!([]));
            assert!(
                control["binding"].is_null()
                    && control["modeRevision"].is_null()
                    && control["modes"].is_null()
            );
        }
    }

    #[test]
    fn agy_r2_t06_preview_reads_same_named_file_without_crossing_session_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let app_dir = home.join("project-app");
        let cli_dir = home.join("project-cli");
        std::fs::create_dir_all(&app_dir).unwrap();
        std::fs::create_dir_all(&cli_dir).unwrap();
        // 两端同时存在同名文件、不同内容，且各自 cwd 不同；不改写夹具。
        std::fs::write(app_dir.join("shared.md"), "app-bytes").unwrap();
        std::fs::write(cli_dir.join("shared.md"), "cli-bytes").unwrap();
        let rel = crate::monitor::antigravity::transcript::LOG;
        let app_log = home.join(".gemini/antigravity/brain/a").join(rel);
        let cli_log = home.join(".gemini/antigravity-cli/brain/a").join(rel);
        std::fs::create_dir_all(app_log.parent().unwrap()).unwrap();
        std::fs::create_dir_all(cli_log.parent().unwrap()).unwrap();
        let row = |content: &str, dir: &std::path::Path| {
            format!(
                "{}\n{}\n",
                json!({"step_index":0,"type":"USER_INPUT","status":"DONE","content":content}),
                json!({"step_index":1,"type":"TOOL_CALL","status":"DONE","name":"read_file","args":{"AbsolutePath":dir.join("shared.md").to_string_lossy()}})
            )
        };
        std::fs::write(&app_log, row("app", &app_dir)).unwrap();
        std::fs::write(&cli_log, row("cli", &cli_dir)).unwrap();
        let (st, sessions) = fixture(home);
        {
            let mut list = sessions.lock().unwrap();
            for card in list.iter_mut() {
                card.project_path = if card.form == ProcessForm::App {
                    app_dir.to_string_lossy().into_owned()
                } else {
                    cli_dir.to_string_lossy().into_owned()
                };
            }
        }
        let path = "shared.md";
        let cli_scope = Scope {
            state: &st,
            device: "paired",
            host: "test-host-stable",
            sid: "agy:cli:100:17:a",
        };
        let app_scope = Scope {
            state: &st,
            device: "paired",
            host: "test-host-stable",
            sid: "agy:app:100:17:a",
        };
        let frame = |_, _| {
            Some(ViewFrame {
                pid: 17,
                born: 100_000_001,
                order: 101_000_001,
                frame: serde_json::from_value(
                    json!({"conversationId":"a","generationTs":100,"ts":101}),
                )
                .unwrap(),
            })
        };
        let cli_bytes = match cli_scope.read_preview(path, Arc::new(|| Ok(vec![])), frame) {
            Ok(FileReadOutcome::Found(bytes, _)) => bytes,
            _ => panic!("cli preview failed"),
        };
        assert_eq!(cli_bytes, b"cli-bytes");
        let app_bytes =
            match app_scope.read_preview_with(|_, _| true, path, Arc::new(|| Ok(vec![])), frame) {
                Ok(FileReadOutcome::Found(bytes, _)) => bytes,
                _ => panic!("app preview failed"),
            };
        assert_eq!(app_bytes, b"app-bytes");
        // 交叉再读一次，确认仍各归各根。
        let cli_again = match cli_scope.read_preview(path, Arc::new(|| Ok(vec![])), frame) {
            Ok(FileReadOutcome::Found(bytes, _)) => bytes,
            _ => panic!("cli preview failed"),
        };
        assert_eq!(cli_again, b"cli-bytes");
    }

    #[test]
    fn agy_p4_t07_cli_root_and_window_are_rechecked() {
        let tmp = tempfile::tempdir().unwrap();
        let (state, sessions) = fixture(tmp.path());
        let scope = Scope {
            state: &state,
            device: "paired",
            host: "test-host-stable",
            sid: "agy:cli:100:17:a",
        };
        let frame = |order| {
            Some(ViewFrame {
                pid: 17,
                born: 100_000_001,
                order,
                frame: serde_json::from_value(
                    json!({"conversationId":"a","generationTs":100,"ts":101}),
                )
                .unwrap(),
            })
        };
        let read = |files| {
            scope
                .payload(200, 0, files, |_, _| panic!(), |_, _| frame(101_000_001))
                .unwrap()
        };
        for (kind, marker) in [("antigravity", "app-only"), ("antigravity-cli", "cli-only")] {
            let file = tmp
                .path()
                .join(".gemini")
                .join(kind)
                .join("brain/a")
                .join(crate::monitor::antigravity::transcript::LOG);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            let mut data = String::new();
            for (n, ty, content) in [
                (1, "USER_INPUT", marker),
                (2, "SYSTEM_MESSAGE", "hidden"),
                (3, "PLANNER_RESPONSE", "answer"),
            ] {
                data.push_str(&format!(
                    "{}\n",
                    json!({"step_index":n,"type":ty,"status":"DONE","content":content})
                ));
            }
            data.push_str(&format!("{}\n", json!({"step_index":4,"type":"TOOL_CALL","status":"DONE","name":"read_file","args":{"command":"hidden"}})));
            data.push_str(
                r#"{"step_index":5,"type":"USER_INPUT","status":"DONE","content":"hidden"}"#,
            );
            std::fs::write(&file, data).unwrap();
            if kind == "antigravity" {
                assert_eq!(read(false)["antigravity"]["reason"], "no_transcript");
            } else {
                std::fs::write(
                    tmp.path().join(".gemini/antigravity-cli/brain/a/task.md"),
                    "fixture",
                )
                .unwrap();
            }
        }
        let body = read(false);
        assert_eq!(body["messages"][0]["content"], "cli-only");
        assert_eq!(body["antigravity"]["control"]["form"], "cli");
        assert_eq!(body["antigravity"]["control"]["allowed"], json!([]));
        assert!(body["antigravity"]["control"].get("binding").is_none());
        assert_eq!(body["messages"][1]["content"], "answer");
        assert_eq!(body["messages"].as_array().unwrap().len(), 3);
        assert!(body["messages"][2].to_string().contains("read_file"));
        assert!(!body.to_string().contains("hidden"));
        assert!(body["antigravity"].get("officialUrl").is_none());
        assert!(body["antigravity"].get("cliOfficialUrl").is_none());
        assert!(read(true)["files"].to_string().contains("task.md"));
        let path = tmp.path().join("preview.txt");
        std::fs::write(&path, "fixture").unwrap();
        // R4 Task 06：预览对象须属于该会话正式投影文件，故把 preview.txt 写入 CLI 正式步骤投影。
        {
            let cli_file = tmp
                .path()
                .join(".gemini/antigravity-cli/brain/a")
                .join(crate::monitor::antigravity::transcript::LOG);
            let extra = format!(
                "\n{{}}\n"
            ).replacen("{}", &json!({"step_index":6,"type":"PLANNER_RESPONSE","status":"DONE","content":"see preview","tool_calls":[{"name":"read_file","args":{"AbsolutePath":path.to_string_lossy()}}]}).to_string(), 1);
            let mut cur = std::fs::read_to_string(&cli_file).unwrap();
            cur.push_str(&extra);
            std::fs::write(&cli_file, cur).unwrap();
        }
        let path = path.to_str().unwrap();
        let prev_res = scope.read_preview(path, Arc::new(|| Ok(vec![])), |_, _| frame(101_000_001));
        assert!(
            matches!(prev_res, Ok(FileReadOutcome::Found(ref bytes, _)) if bytes == b"fixture"),
            "preview failed: is_ok={}, payload files: {}",
            prev_res.is_ok(),
            scope
                .payload(200, 0, false, |_, _| true, |_, _| frame(101_000_001))
                .unwrap()["files"]
        );
        assert!(matches!(
            scope.read_preview(path, Arc::new(|| panic!()), |_, _| None),
            Err(StatusCode::CONFLICT)
        ));
        assert!(matches!(
            scope.read_preview(path, Arc::new(|| Err("unavailable".into())), |_, _| frame(
                101_000_001
            )),
            Err(StatusCode::SERVICE_UNAVAILABLE)
        ));
        let revoked = Scope {
            device: "unpaired",
            ..scope
        };
        assert!(matches!(
            revoked.read_preview(path, Arc::new(|| panic!("unpaired")), |_, _| frame(
                101_000_001
            )),
            Err(StatusCode::FORBIDDEN)
        ));
        let mut foreign = frame(101_000_001).unwrap();
        foreign.frame.conversation_id = "b".into();
        assert_eq!(
            scope.payload(200, 0, false, |_, _| panic!(), |_, _| Some(foreign.clone())),
            Err(StatusCode::CONFLICT)
        );
        // 同窗口状态行普通刷新（order 前进）不使当前目标失效。
        let order = std::cell::Cell::new(101_000_001);
        assert!(
            scope
                .read(
                    |_, _| false,
                    |_, _| frame(order.get()),
                    |_| {
                        order.set(order.get() + 1);
                        Ok(())
                    }
                )
                .is_ok(),
            "normal statusline refresh must keep current target"
        );
        assert_eq!(
            scope
                .read(
                    |_, _| false,
                    |_, _| frame(order.get()),
                    |_| {
                        order.set(order.get() - 1);
                        Ok(())
                    }
                )
                .unwrap_err(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            scope
                .read(
                    |_, _| false,
                    |_, _| frame(order.get()),
                    |_| {
                        sessions.lock().unwrap()[2].id = "agy:cli:101:17:a".into();
                        Ok(())
                    }
                )
                .unwrap_err(),
            StatusCode::CONFLICT
        );
    }

    #[test]
    fn agy_p4a_scoped_content_read_distinguishes_app_cli_missing_stale_and_ambiguous() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let (state, sessions) = fixture(home);
        let read = |sid: &str| {
            Scope {
                state: &state,
                device: "paired",
                host: "test-host-stable",
                sid,
            }
            .payload(200, 0, false, |pid, g| pid == 17 && g == 100, |_, _| None)
        };
        let missing = read("agy:app:100:17:a").unwrap();
        assert_eq!(missing["antigravity"]["reason"], "no_transcript");
        assert_eq!(missing["antigravity"]["capabilities"]["read"], false);
        for id in ["a", "b"] {
            let file = home
                .join(".gemini/antigravity/brain")
                .join(id)
                .join(crate::monitor::antigravity::transcript::LOG);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(
                file,
                format!(
                    "{}\n",
                    json!({"step_index":1,"type":"USER_INPUT","status":"DONE","content":id})
                ),
            )
            .unwrap();
        }
        let a = read("agy:app:100:17:a").unwrap();
        assert_eq!(a["messages"][0]["content"], "a");
        assert_eq!(
            read("agy:app:100:17:b").unwrap()["messages"][0]["content"],
            "b"
        );
        let meta = &a["antigravity"];
        assert_eq!(
            meta["officialUrl"],
            "https://antigravity.google.com/r/fixture-id"
        );
        assert_eq!(meta["pending"], true);
        for key in ["send", "queue", "stop", "approval", "question", "plan"] {
            assert_eq!(meta["capabilities"][key], false);
        }
        let cli = read("agy:cli:100:17:a").unwrap();
        assert!(cli["messages"].as_array().unwrap().is_empty());
        assert_eq!(cli["antigravity"]["reason"], "no_transcript");
        assert!(cli["antigravity"].get("officialUrl").is_none());
        assert_eq!(read("agy:app:099:17:a"), Err(StatusCode::BAD_REQUEST));
        assert_eq!(read("agy:app:99:17:a"), Err(StatusCode::CONFLICT));
        assert_eq!(read("agy:app:100:18:a"), Err(StatusCode::CONFLICT));
        sessions.lock().unwrap()[0].pid = 18;
        assert_eq!(read("agy:app:100:17:a"), Err(StatusCode::CONFLICT));
        sessions.lock().unwrap()[0].pid = 17;
        sessions.lock().unwrap().push(card("agy:app:101:17:a"));
        let ambiguous = read("agy:app:100:17:a").unwrap();
        assert_eq!(ambiguous["antigravity"]["reason"], "ambiguous_instance");
        // R3 Task 22：App 官方网页入口是主机级持久地址，不因实例歧义/退出消失。
        assert_eq!(
            ambiguous["antigravity"]["officialUrl"],
            "https://antigravity.google.com/r/fixture-id"
        );
        assert!(ambiguous["messages"].as_array().unwrap().is_empty());
    }

    #[test]
    fn agy_p4a_rechecks_device_generation_pid_and_cwd_after_io() {
        let home = tempfile::tempdir().unwrap();
        let (st, sessions) = fixture(home.path());
        let scope = Scope {
            state: &st,
            device: "paired",
            host: "test-host-stable",
            sid: "agy:app:100:17:a",
        };
        let read = |change: &dyn Fn()| {
            scope
                .read(
                    |_, _| true,
                    |_, _| None,
                    |_| {
                        change();
                        Ok("sensitive body")
                    },
                )
                .map(|(body, _, _)| body)
        };
        assert_eq!(
            read(&|| sessions.lock().unwrap()[0].pid += 1),
            Err(StatusCode::CONFLICT)
        );
        sessions.lock().unwrap()[0].pid = 17;
        assert_eq!(
            read(&|| sessions.lock().unwrap()[0].project_path = "/new".into()),
            Err(StatusCode::CONFLICT)
        );
        assert_eq!(
            read(&|| {
                st.store
                    .with(|c| pairing::revoke_device(c, "paired").unwrap());
            }),
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            read(&|| panic!("撤权后禁止继续读取")),
            Err(StatusCode::FORBIDDEN)
        );
    }
}

#[test]
fn agy_p4_t07_live_read() {
    assert!(can_read_live(ProcessForm::Cli, true, true));
    assert!(!can_read_live(ProcessForm::Cli, false, true));
    assert!(!can_read_live(ProcessForm::App, true, false));
}
