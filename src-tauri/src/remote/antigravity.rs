//! P4a：只有已配对主机的当前原会话可读。正文和官方入口都不授予控制能力。
use super::{file_read_response, host_id_from_payload, json_no_store, FileReadOutcome};
use crate::monitor::antigravity::statusline::ViewFrame;
use crate::{
    monitor::antigravity::parse_session_id as parse_id,
    remote::{
        content, files, gate, pairing,
        server::{FreshSessionMode, RemoteState},
    },
    services::antigravity_remote::{cli_official_url, live_app, official_url},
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

#[derive(PartialEq, Debug)]
struct Binding {
    pid: u32,
    generation: u64,
    form: ProcessForm,
    root: String,
    cwd: String,
    ambiguous: bool,
    view: Option<ViewFrame>,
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

    fn resolve(
        &self,
        live: &impl Fn(u32, u64) -> bool,
        observe: &impl Fn(u32, u64) -> Option<ViewFrame>,
    ) -> Result<(Binding, Session), StatusCode> {
        self.device()?;
        let (form, generation, pid, root) = parse_id(self.sid).ok_or(StatusCode::BAD_REQUEST)?;
        let snap = (self.state.fresh_session_snapshot)(FreshSessionMode::Cached);
        if snap.degraded
            || (self.state.board_hidden_ids)()
                .iter()
                .any(|id| id == self.sid)
        {
            return Err(StatusCode::CONFLICT);
        }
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
        if form == ProcessForm::App && !ambiguous && !live(session.pid, generation) {
            return Err(StatusCode::CONFLICT);
        }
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
        if before != after {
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
        let recorded = (self.state.home_source)()
            .filter(|h| Path::new(h).is_absolute())
            .ok_or("no_transcript")
            .and_then(|home| {
                content::antigravity::read_form(
                    Path::new(&home),
                    root,
                    None,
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
        let (outcome, _, _) = self.read(live_app, observe, |binding| {
            if !binding.readable() {
                return Err(StatusCode::CONFLICT);
            }
            let home = (self.state.home_source)();
            let roots = roots().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            Ok(
                match files::read_file_safe_with_roots(&binding.cwd, path, home.as_deref(), &roots)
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
        let (recorded, binding, session) = self.read(live, observe, |b| {
            if b.ambiguous {
                return Ok(Err("ambiguous_instance"));
            }
            if !b.readable() {
                return Ok(Err("cli_unavailable"));
            }
            let Some(home) = (self.state.home_source)().filter(|h| Path::new(h).is_absolute())
            else {
                return Ok(Err("no_transcript"));
            };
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
        let mut meta = json!({
            "sessionId":self.sid, "form":binding.form, "reason":reason,
            "pending":session.status == SessionStatus::Waiting && session.status_uncertain != Some(true)
                && !session.status_reason.as_deref().is_some_and(|s|s.starts_with("stop_") || s.starts_with("subagent_stop_")),
            "capabilities":{"read":recorded.is_ok(), "send":false, "queue":false, "stop":false,
                "approval":false, "question":false, "plan":false}
        });
        if !files_only
            && binding.form == ProcessForm::App
            && !binding.ambiguous
            && reason != "ambiguous_instance"
        {
            if let Some(url) = self
                .state
                .store
                .with(|c| official_url(c, binding.pid, binding.generation))
            {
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
        Ok(body)
    }
}

pub(super) async fn page(
    st: Arc<RemoteState>,
    headers: HeaderMap,
    params: HashMap<String, String>,
    files_only: bool,
) -> Result<Response, StatusCode> {
    let device = gate::extract_device(&headers).ok_or(StatusCode::FORBIDDEN)?;
    if params.contains_key("windowIdentity")
        || params.contains_key("instanceId")
        || params
            .get("history")
            .is_some_and(|v| v != "1" || files_only)
    {
        return Err(StatusCode::CONFLICT);
    }
    let payload = tokio::task::spawn_blocking(move || {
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
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
    Ok(json_no_store(StatusCode::OK, payload))
}

pub(super) async fn preview(
    st: Arc<RemoteState>,
    headers: HeaderMap,
    roots: files::ProtectedFileRoots,
    sid: String,
    host: String,
    path: String,
) -> Result<Response, StatusCode> {
    let device = gate::extract_device(&headers).ok_or(StatusCode::FORBIDDEN)?;
    let outcome = tokio::task::spawn_blocking(move || {
        let scope = Scope {
            state: &st,
            device: &device,
            host: &host,
            sid: &sid,
        };
        scope.read_preview(&path, roots, cli_view)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
    file_read_response(outcome)
}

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
        let path = path.to_str().unwrap();
        assert!(
            matches!(scope.read_preview(path, Arc::new(|| Ok(vec![])), |_,_| frame(101_000_001)),
            Ok(FileReadOutcome::Found(bytes,_)) if bytes == b"fixture")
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
        let order = std::cell::Cell::new(101_000_001);
        assert_eq!(
            scope
                .read(
                    |_, _| false,
                    |_, _| frame(order.get()),
                    |_| {
                        order.set(order.get() + 1);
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
        assert_eq!(cli["antigravity"]["reason"], "cli_unavailable");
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
        assert!(ambiguous["antigravity"].get("officialUrl").is_none());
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
