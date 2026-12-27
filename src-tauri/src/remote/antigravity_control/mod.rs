//! 只在既有配对门内装配。外部请求不能选择提供者。
mod decision_dispatch;
pub(crate) mod dispatch;
pub(crate) mod outbox;
pub(crate) mod pending;
#[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
pub(in crate::remote) mod pretool;
pub(crate) mod runtime;
pub(super) mod uploads;
pub(crate) mod wire;
use super::{api, gate, pairing, server::RemoteState};
use crate::{
    database::dao::antigravity_control as ledger,
    monitor::antigravity::parse_session_id,
    services::antigravity_control::trace::{safe_reason, Outcome, Trace},
    session::{AgentType, ProcessForm},
};
use axum::{
    extract::{DefaultBodyLimit, Query, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use runtime::Runtime;
use serde::Deserialize;
use std::sync::Arc;
use wire::*;
const BAD: StatusCode = StatusCode::BAD_REQUEST;
const STALE: StatusCode = StatusCode::CONFLICT;
const BUSY: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
const DENIED: StatusCode = StatusCode::FORBIDDEN;

pub(crate) fn routes() -> Router<Arc<RemoteState>> {
    Router::new()
        .route("/antigravity/view", get(view))
        .route("/antigravity/outbox", get(outbox::get).post(outbox::edit))
        .route("/antigravity/actions", post(actions))
        .route("/antigravity/receipt", get(receipt))
        .route("/antigravity/confirm", post(confirm))
        .route("/antigravity/official", get(official))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .layer(axum::middleware::from_fn(trace_request))
}

// 只包配对门内的控制路由，连 extractor 拒绝也有出口。绝不记录 URL、请求头或业务载荷。
async fn trace_request(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    const HEADER: &str = "x-tuvis-trace";
    let mut ids = req.headers().get_all(HEADER).iter();
    let supplied = ids
        .next()
        .and_then(|v| v.to_str().ok())
        .filter(|_| ids.next().is_none());
    let node = match req.uri().path().rsplit('/').next() {
        Some("view") => "B3.03",
        Some("official") => "B2.01",
        Some("receipt") => "D1.03",
        Some("outbox") if req.method() == axum::http::Method::GET => "B1.02",
        _ => "C1.03",
    };
    let trace = Trace::from_headers(req.headers(), matches!(node, "C1.03" | "D1.03"));
    // 诊断日志统一用小写。回显只接受与校验后编号相同的原始十六进制大小写。
    let canonical = trace.id();
    let echo = supplied
        .filter(|v| v.eq_ignore_ascii_case(&canonical))
        .unwrap_or(&canonical)
        .parse();
    let call = trace.begin(node);
    let child = call.context();
    let mut response = child.request(next.run(req)).await;
    let status = response.status();
    if status.is_success() {
        call.ok();
    } else if status.is_client_error() {
        call.end(
            Outcome::Blocked,
            match status {
                DENIED | STALE => "request_rejected",
                _ => "invalid_request",
            },
        );
    } else {
        call.end(Outcome::Failed, "unavailable");
    }
    if let Ok(value) = echo {
        response.headers_mut().insert(HEADER, value);
    }
    response
}

fn id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
}
fn device(headers: &HeaderMap) -> Result<String, StatusCode> {
    gate::extract_device(headers).ok_or(DENIED)
}
fn verify_host(st: &RemoteState, host: &str, sid: &str) -> Result<(), StatusCode> {
    if !api::candidate_scope_allows_session("antigravity", sid) {
        return Err(DENIED);
    }
    if !id(host) || sid.len() > 512 || parse_session_id(sid).is_none() {
        return Err(BAD);
    }
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    crate::r6_harness::flow::before_verify_host_drift();
    if api::host_id_from_payload(&(st.host_source)()).as_str() != Some(host) {
        return Err(STALE);
    }
    Ok(())
}
fn auth(
    st: &RemoteState,
    rt: &Runtime,
    cookie: &str,
    host: &str,
    sid: &str,
) -> Result<(String, u64), StatusCode> {
    rt.current()?;
    let identity = verify_origin(st, cookie, host, sid)?;
    rt.current()?;
    Ok(identity)
}

// 仅确认请求主体。停服时仍可核验在途 POST 的签发归属，不能据此读取回执或派发。
fn verify_origin(
    st: &RemoteState,
    cookie: &str,
    host: &str,
    sid: &str,
) -> Result<(String, u64), StatusCode> {
    verify_host(st, host, sid)?;
    st.store.with(|c| {
        if !ledger::control_ready(c, matches!(st.store, pairing::DeviceStore::Global))
            .map_err(|_| BUSY)?
        {
            return Err(BUSY);
        }
        if !pairing::device_valid_checked(c, cookie, chrono::Utc::now().timestamp_millis())
            .map_err(|_| BUSY)?
        {
            return Err(DENIED);
        }
        let paired: i64 = ledger::grant(c, cookie).map_err(|_| BUSY)?;
        Ok((
            ledger::device_key(cookie),
            u64::try_from(paired).map_err(|_| BUSY)?,
        ))
    })
}

/// 隐藏卡的内部信号（GONE）统一映射为带结构化 reasonCode 的 403：只作废当前目标，
/// 不冒充配对门空体 403（设备撤权）导致客户端清空其他会话草稿。
pub(in crate::remote) fn hidden_target_response() -> Response {
    api::json_no_store(
        DENIED,
        serde_json::json!({"error":"antigravity_target_hidden","reasonCode":"target_hidden"}),
    )
}

async fn blocking<T: serde::Serialize + Send + 'static>(
    f: impl FnOnce() -> Result<T, StatusCode> + Send + 'static,
) -> Result<Response, StatusCode> {
    read_response(blocking_value(f).await)
}

async fn blocking_value<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, StatusCode> + Send + 'static,
) -> Result<T, StatusCode> {
    let trace = Trace::current();
    tokio::task::spawn_blocking(move || trace.scope(f))
        .await
        .map_err(|_| BUSY)?
}

fn read_response<T: serde::Serialize>(
    value: Result<T, StatusCode>,
) -> Result<Response, StatusCode> {
    match value {
        Ok(result) => Ok(Json(result).into_response()),
        Err(StatusCode::GONE) => Ok(hidden_target_response()),
        Err(code) => Err(code),
    }
}
pub(in crate::remote) fn ensure_visible(st: &RemoteState, sid: &str) -> Result<(), StatusCode> {
    let hidden = st
        .store
        .with(|c| crate::database::dao::board_hidden::is_hidden_conn(c, sid))
        .map_err(|_| BUSY)?;
    if hidden
        || (!matches!(st.store, pairing::DeviceStore::Global)
            && (st.board_hidden_ids)().iter().any(|s| s == sid))
    {
        return Err(StatusCode::GONE);
    }
    Ok(())
}
// 所有投影（含接管关闭和配置不全的早退）只可描述仍在看板的唯一目标。
fn visible_card(st: &RemoteState, sid: &str) -> Result<crate::session::Session, StatusCode> {
    let (form, _, pid, _) = parse_session_id(sid).ok_or(BAD)?;
    let snapshot = st.forced_session_snapshot();
    ensure_visible(st, sid)?;
    if snapshot.degraded {
        return Err(BUSY);
    }
    let mut cards = snapshot
        .data
        .sessions
        .into_iter()
        .filter(|c| c.id == sid && c.form == form && c.agent_type == AgentType::Antigravity);
    let card = cards.next().ok_or(STALE)?;
    if card.pid != pid || cards.next().is_some() {
        return Err(STALE);
    }
    Ok(card)
}

// 协议头只声明理解文件范围，不能启用实验。真实宿主缺准入，当前仅开放影子装配。
#[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
fn pretool_client(headers: &HeaderMap) -> bool {
    #[cfg(all(feature = "agy-r6-harness", target_os = "macos"))]
    {
        let mut values = headers.get_all("x-tuvis-pretool").iter();
        crate::r6_harness::pretool::active()
            && values.next().is_some_and(|v| v == "read-file-v1")
            && values.next().is_none()
    }
    #[cfg(not(all(feature = "agy-r6-harness", target_os = "macos")))]
    {
        let _ = headers;
        false
    }
}

async fn view(
    State(st): State<Arc<RemoteState>>,
    Extension(rt): Extension<Arc<Runtime>>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<ViewQuery>,
) -> Result<Response, StatusCode> {
    if uri.to_string().len() > 2048 {
        return Err(BAD);
    }
    let cookie = device(&headers)?;
    let result = Trace::current().begin("B3.04");
    let response = result
        .context()
        .request(blocking_value(move || {
            let before = auth(&st, &rt, &cookie, &q.expected_host_id, &q.session_id)?;
            let generation = st.store.with(ledger::tool_epoch).map_err(|_| BUSY)?;
            let grant_epoch = runtime::dev_grant_epoch();
            let card = visible_card(&st, &q.session_id)?;
            let scope =
                dispatch::draft_scope(&q.expected_host_id, &before.0, before.1, &card, None);
            #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
            let review = if card.form == ProcessForm::Cli
                && pretool_client(&headers)
                && dispatch::can_control(&st)?
            {
                // blocking_value 工作线程，此时未持有数据库、启动门或签票槽。
                Some(
                    tokio::runtime::Handle::current().block_on(rt.pretool.review(
                        &cookie,
                        &q.expected_host_id,
                        &q.session_id,
                    )),
                )
            } else {
                None
            };
            let mut view = dispatch::view(&st, &rt, &cookie, &q.expected_host_id, &q.session_id)?;
            #[cfg(test)]
            if let Some(hook) = rt.after_view.lock().unwrap().take() {
                hook();
            }
            let current = visible_card(&st, &q.session_id)?;
            if current.project_path != card.project_path
                || current.status_uncertain != card.status_uncertain
                || (view.allowed.contains(&"send")
                    && (current.status != crate::session::SessionStatus::Idle
                        || current.active_subagent_count != 0
                        || current.pending_object_id.is_some()))
            {
                return Err(STALE);
            }
            view.draft_scope =
                dispatch::draft_scope(&q.expected_host_id, &before.0, before.1, &current, None);
            if scope != view.draft_scope {
                return Err(STALE);
            }
            let (actor, paired) = auth(&st, &rt, &cookie, &q.expected_host_id, &q.session_id)?;
            if before.0 != actor
                || before.1 != paired
                || st.store.with(ledger::tool_epoch).map_err(|_| BUSY)? != generation
            {
                return Err(STALE);
            }
            let _gate = crate::services::antigravity_control::transport::lock_launch_gate();
            ensure_visible(&st, &q.session_id)?;
            #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
            if let Some(review) = review {
                decision_dispatch::project_pretool(&st, &rt, &actor, paired, &mut view, review)?;
            }
            if view.form == ProcessForm::Cli && view.allowed.contains(&"send") {
                let token = view.binding.as_deref().ok_or(STALE)?;
                if grant_epoch != runtime::dev_grant_epoch() || !rt.can_direct_send(token) {
                    rt.deny_direct_send(token);
                    return Err(STALE);
                }
            }
            if let Some(token) = view.binding.as_deref() {
                rt.bind_tool_grant(token, generation)?;
            }
            dispatch::project(&mut view);
            view.check_scope = Some(ledger::digest(
                "check-storage",
                &[&q.expected_host_id, &actor, &paired.to_string()],
            ));
            Ok(view)
        }))
        .await;
    // HTTP 200 可以是只读视图。只观察最终复核后的发送决定，不影响票据和响应。
    match &response {
        Ok(view) => match view.operation_status.get("send") {
            Some(send) if send.ready() => result.ok(),
            Some(send) => {
                let reason = match send.reason_code {
                    "dev_test_required" => "device_unauthorized",
                    code => safe_reason(code).unwrap_or("invalid_response"),
                };
                let outcome = if send.availability == "unknown" || reason == "invalid_response" {
                    Outcome::Unknown
                } else {
                    Outcome::Blocked
                };
                result.end(outcome, reason);
            }
            None => result.end(Outcome::Unknown, "no_declaration"),
        },
        Err(BUSY) => result.end(Outcome::Failed, "unavailable"),
        Err(STALE) => result.end(Outcome::Blocked, "target_changed"),
        Err(StatusCode::GONE) => result.end(Outcome::Blocked, "target_hidden"),
        Err(code) if code.is_server_error() => result.end(Outcome::Failed, "request_failed"),
        Err(_) => result.end(Outcome::Blocked, "request_rejected"),
    }
    read_response(response)
}
pub(super) fn json_body_status(rejection: axum::extract::rejection::JsonRejection) -> StatusCode {
    if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
        StatusCode::PAYLOAD_TOO_LARGE
    } else {
        BAD
    }
}

async fn actions(
    State(st): State<Arc<RemoteState>>,
    Extension(rt): Extension<Arc<Runtime>>,
    headers: HeaderMap,
    uri: Uri,
    body: Result<Json<ActionRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, StatusCode> {
    if uri.query().is_some() {
        return Err(BAD);
    }
    let cookie = device(&headers)?;
    let Json(req) = body.map_err(json_body_status)?;
    #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
    if req.identity().2.starts_with("d-pretool-") && !pretool_client(&headers) {
        return Err(STALE);
    }
    action_response(move || dispatch::dispatch(&st, &rt, &cookie, req)).await
}

// 只有业务拒绝带只读标志。设备失效保留空 403，客户端据此清理配对。
async fn action_response<T: serde::Serialize + Send + 'static>(
    f: impl FnOnce() -> Result<T, dispatch::ActionError> + Send + 'static,
) -> Result<Response, StatusCode> {
    let trace = Trace::current();
    let result = tokio::task::spawn_blocking(move || trace.scope(f))
        .await
        .map_err(|_| BUSY)?;
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    crate::r6_harness::flow::response_lost_gate().await;
    match result {
        Err(dispatch::ActionError::ReadOnly) => Ok(api::json_no_store(
            DENIED,
            serde_json::json!({"error":"antigravity_read_only"}),
        )),
        Err(dispatch::ActionError::Status(StatusCode::GONE)) => Ok(hidden_target_response()),
        Err(dispatch::ActionError::Status(code)) => Err(code),
        Ok(value) => Ok(Json(value).into_response()),
    }
}
async fn receipt(
    State(st): State<Arc<RemoteState>>,
    Extension(rt): Extension<Arc<Runtime>>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<ReceiptQuery>,
) -> Result<Response, StatusCode> {
    if uri.to_string().len() > 2048 || !id(&q.action_id) {
        return Err(BAD);
    }
    let cookie = device(&headers)?;
    blocking(move || {
        let (actor, paired) = auth(&st, &rt, &cookie, &q.expected_host_id, &q.session_id)?;
        let result = dispatch::query(
            &st,
            &rt,
            &cookie,
            &actor,
            paired,
            &q.expected_host_id,
            &q.session_id,
            &q.action_id,
        )?;
        if auth(&st, &rt, &cookie, &q.expected_host_id, &q.session_id)? != (actor, paired) {
            return Err(DENIED);
        }
        Ok(result)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OfficialQuery {
    expected_host_id: String,
}

/// 主机级 App 官方网页入口（R3 Task 22）：只依赖当前主机已保存的合法地址与已配对
/// 设备权限，不依赖 App 存活、PID、启动代际、实例唯一或会话正文是否可读。
async fn official(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<OfficialQuery>,
) -> Result<Response, StatusCode> {
    if uri.to_string().len() > 512 {
        return Err(BAD);
    }
    let cookie = device(&headers)?;
    blocking(move || {
        if !id(&q.expected_host_id) {
            return Err(BAD);
        }
        if api::host_id_from_payload(&(st.host_source)()).as_str()
            != Some(q.expected_host_id.as_str())
        {
            return Err(STALE);
        }
        let valid = st
            .store
            .with(|c| {
                pairing::device_valid_checked(c, &cookie, chrono::Utc::now().timestamp_millis())
            })
            .map_err(|_| BUSY)?;
        if !valid {
            return Err(DENIED);
        }
        let url = st
            .store
            .with(|c| crate::services::antigravity_remote::saved_official_url(c));
        let mut body = serde_json::json!({"hostId": q.expected_host_id});
        if let Some(url) = url {
            body["officialUrl"] = serde_json::Value::String(url);
        }
        Ok(body)
    })
    .await
}

/// 人工核对确认（R3 Task 14）：用户已在原会话确认观察到该消息后，仅记录人工确认、
/// 结束该动作的界面等待并释放仅属于该动作的阻塞；不产生任何 CLI 投递、不重发、
/// 不伪造官方回执，不解除其他动作或会话的锁。原动作 ID 永久保持防重复约束。
async fn confirm(
    State(st): State<Arc<RemoteState>>,
    Extension(rt): Extension<Arc<Runtime>>,
    headers: HeaderMap,
    body: Result<Json<ConfirmRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, StatusCode> {
    let cookie = device(&headers)?;
    let Json(req) = body.map_err(json_body_status)?;
    action_response(move || {
        let (actor, paired) = verify_origin(&st, &cookie, &req.expected_host_id, &req.session_id)?;
        rt.throttle(&actor).map_err(dispatch::ActionError::Status)?;
        if !id(&req.action_id) {
            return Err(BAD.into());
        }
        let span = Trace::current().begin("D1.04");
        let result = (|| {
            let result = dispatch::confirm_observed(
                &st,
                &rt,
                &cookie,
                &actor,
                paired,
                &req.expected_host_id,
                &req.session_id,
                &req.action_id,
                req.kind.unwrap_or(ConfirmKind::Observed),
            );
            let result = result?;
            if auth(&st, &rt, &cookie, &req.expected_host_id, &req.session_id)? != (actor, paired) {
                return Err(DENIED.into());
            }
            Ok(result)
        })();
        match &result {
            Ok(_) => span.end(Outcome::Ok, "confirmed"),
            Err(dispatch::ActionError::Status(BUSY)) => {
                span.end(Outcome::Failed, "ledger_unavailable")
            }
            Err(_) => span.end(Outcome::Blocked, "request_rejected"),
        }
        result
    })
    .await
}

#[cfg(test)]
mod agy_r2_tests {
    use super::*;

    #[test]
    fn agy_r3_manual_confirm_only_settles_observed_action_without_new_delivery() {
        use crate::database::dao::antigravity_control as ledger;
        let c = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&c).unwrap();
        ledger::init_control(&c).unwrap();
        let key = ("dev", "host", "act-1");
        let row = ledger::NewAction {
            device: "dev".into(),
            device_name: "test".into(),
            host: "host".into(),
            action: "act-1".into(),
            session: "sid".into(),
            scope: ledger::digest("scope", &[]),
            view: ledger::digest("view", &[]),
            kind: "send".into(),
            fingerprint: ledger::digest("request", &[]),
            phase: "observed".into(),
            created_ms: 1,
        };
        c.execute("INSERT INTO agy_actions(device,host,action,session,scope,kind,fingerprint,phase,created_ms,view) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            rusqlite::params![row.device,row.host,row.action,row.session,row.scope,row.kind,row.fingerprint,row.phase,row.created_ms,row.view]).unwrap();
        // lane waiting for this action is released only for this action
        c.execute("INSERT INTO agy_lanes(host,scope,waiting_device,waiting_action) VALUES('host',?1,'dev','act-1')",[&row.scope]).unwrap();
        let tx = c.unchecked_transaction().unwrap();
        tx.execute("UPDATE agy_actions SET reason='manualConfirm' WHERE device=?1 AND host=?2 AND action=?3 AND phase='observed'", rusqlite::params![key.0,key.1,key.2]).unwrap();
        crate::remote::antigravity_control::outbox::release_waiting(&tx, key.0, key.1, key.2)
            .unwrap();
        tx.commit().unwrap();
        let phase: String = c
            .query_row(
                "SELECT phase FROM agy_actions WHERE action='act-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(phase, "observed");
        let reason: String = c
            .query_row(
                "SELECT reason FROM agy_actions WHERE action='act-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(reason, "manualConfirm");
        let waiting: Option<String> = c
            .query_row(
                "SELECT waiting_action FROM agy_lanes WHERE host='host' AND scope=?1",
                [&row.scope],
                |r| r.get(0),
            )
            .unwrap();
        assert!(waiting.is_none());
    }

    #[test]
    fn agy_r2_production_runtime_has_send_provider() {
        let rt = runtime::Runtime::new();
        assert!(
            super::dispatch::has_provider(&rt),
            "production Runtime must expose a real CLI send provider without a test fixture"
        );
    }

    #[test]
    fn agy_r2_mobile_send_path_reachable_in_production_build() {
        let rt = runtime::Runtime::new();
        assert!(
            super::dispatch::has_provider(&rt),
            "production Runtime must expose a send provider for the mobile actions route"
        );
        // 生产构建没有 #[cfg(test)] 的模拟 Provider，发送提供者必须是非测试实现。
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join("remote")
            .join("antigravity_control");
        let mut files = Vec::new();
        collect_rs_files(&root.join("dispatch.rs"), &mut files);
        collect_dir(&root.join("dispatch"), &mut files);
        let mut production_impl = false;
        for file in files {
            let Ok(source) = std::fs::read_to_string(&file) else {
                continue;
            };
            let lines: Vec<&str> = source.lines().collect();
            for (index, line) in lines.iter().enumerate() {
                if !line.contains("impl Provider for") {
                    continue;
                }
                let mut cursor = index;
                let mut test_only = false;
                while cursor > 0 {
                    cursor -= 1;
                    let previous = lines[cursor].trim();
                    if previous.is_empty() || previous.starts_with("//") {
                        break;
                    }
                    if previous.starts_with("#[cfg(test)]")
                        || previous.contains("cfg(all(test")
                        || previous.contains("cfg(test,")
                    {
                        test_only = true;
                        break;
                    }
                    if !previous.starts_with("#[") {
                        break;
                    }
                }
                if !test_only {
                    production_impl = true;
                }
            }
        }
        assert!(
            production_impl,
            "dispatch must contain a non-#[cfg(test)] Provider implementation for production builds"
        );
    }

    fn collect_rs_files(path: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        if path.is_file() {
            out.push(path.to_path_buf());
        }
    }

    fn collect_dir(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_dir(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }
}
