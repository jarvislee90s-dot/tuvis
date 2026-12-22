//! 只在既有配对门内装配。外部请求不能选择提供者。
mod decision_dispatch;
mod dispatch;
mod outbox;
pub(crate) mod pending;
pub(crate) mod runtime;
pub(super) mod uploads;
pub(crate) mod wire;
use super::{api, gate, pairing, server::RemoteState};
use crate::{
    database::dao::antigravity_control as ledger,
    monitor::antigravity::parse_session_id,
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
        .layer(DefaultBodyLimit::max(64 * 1024))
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

async fn blocking<T: serde::Serialize + Send + 'static>(
    f: impl FnOnce() -> Result<T, StatusCode> + Send + 'static,
) -> Result<Response, StatusCode> {
    let result = tokio::task::spawn_blocking(f).await.map_err(|_| BUSY)??;
    Ok(Json(result).into_response())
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
    blocking(move || {
        let before = auth(&st, &rt, &cookie, &q.expected_host_id, &q.session_id)?;
        let generation = st.store.with(ledger::tool_epoch).map_err(|_| BUSY)?;
        let mut view = dispatch::view(&st, &rt, &cookie, &q.expected_host_id, &q.session_id)?;
        #[cfg(test)]
        if let Some(hook) = rt.after_view.lock().unwrap().take() {
            hook();
        }
        let (actor, paired) = auth(&st, &rt, &cookie, &q.expected_host_id, &q.session_id)?;
        if before.0 != actor
            || before.1 != paired
            || st.store.with(ledger::tool_epoch).map_err(|_| BUSY)? != generation
        {
            return Err(STALE);
        }
        if let Some(token) = view.binding.as_deref() {
            rt.bind_tool_grant(token, generation)?;
        }
        view.check_scope = Some(ledger::digest(
            "check-storage",
            &[&q.expected_host_id, &actor, &paired.to_string()],
        ));
        Ok(view)
    })
    .await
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
    let Json(req) = body.map_err(|_| BAD)?;
    action_response(move || dispatch::dispatch(&st, &rt, &cookie, req)).await
}

// 只有业务拒绝带只读标志。设备失效保留空 403，客户端据此清理配对。
async fn action_response<T: serde::Serialize + Send + 'static>(
    f: impl FnOnce() -> Result<T, dispatch::ActionError> + Send + 'static,
) -> Result<Response, StatusCode> {
    match tokio::task::spawn_blocking(f).await.map_err(|_| BUSY)? {
        Err(dispatch::ActionError::ReadOnly) => Ok(api::json_no_store(
            DENIED,
            serde_json::json!({"error":"antigravity_read_only"}),
        )),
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
