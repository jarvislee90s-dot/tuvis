//! ZCode 官方控制手机 API（生产计划 T7.1 B2）：配对门内的只读投影与写动作。
//!
//! 本切片交付：
//! - `GET /m/api/v1/zcode/connection` → [`ConnectionView`](crate::services::zcode_control::ConnectionView)；
//! - `GET /m/api/v1/zcode/session?sessionId=<原 ID>` →
//!   [`SessionView`](crate::services::zcode_control::SessionView)；
//! - `POST /m/api/v1/zcode/actions` `{actionId, action}` →
//!   [`ActionReceipt`](crate::services::zcode_control::ActionReceipt)；
//! - `GET /m/api/v1/zcode/events?sessionId=<原 ID>` → SSE（首帧连接+会话状态，
//!   随后连接/本会话事件；lag 只发 `resync`；吊销/停服即时断流）。
//!
//! 契约（T7.1 接口冻结节）：
//! - 各路由都注册在既有 `/m/api/v1` 配对 gate 的 nest 内——未配对在 handler 之前
//!   403，绝不触达 Hub／后端；
//! - `Cache-Control: no-store`（门禁下私有状态，与 sessions/official-control 同规）；
//! - GET **不**触发 OAuth、**不**隐式新建 relay；Hub 未装配 → 503 `not_ready`，
//!   绝不伪造「已配对」；
//! - 会话绑定完全由服务端完成：只接受 Tuvis 原始 `sessionId`，先对位当前会话快照
//!   且 `agent_type=zcode`，再交 Hub 精确绑定。手机自报的 `workspacePath` 一律不读
//!   （`TargetKey` 只有 sessionId，workspace 只由宿主 listing 解析）；
//! - 写动作的设备身份**只**来自配对门与本机 DB（[`ActionContext`] 不实现
//!   `Deserialize`）；请求体只允许 `actionId` + `action`，任何设备/路径/能力/
//!   供应商等额外字段一律 400 `invalid_action`，绝不透传给 Hub。

use axum::{
    extract::{rejection::JsonRejection, Query, State},
    http::{header::CACHE_CONTROL, HeaderMap, StatusCode},
    response::{sse, IntoResponse, Response, Sse},
    Json,
};
use futures::stream::StreamExt as _;
use once_cell::sync::Lazy;
use serde_json::Value;
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use tokio_stream::wrappers::{errors::BroadcastStreamRecvError, BroadcastStream};

use super::server::{CleanupStream, RemoteState, SseRegistry};
use crate::services::zcode_control::{
    codes, ActionContext, ControlAction, ControlEvent, ControlEventKind, TargetKey, ZcodeError,
    ZcodeHub,
};
use crate::session::AgentType;

/// 槽条目 =（状态身份键：本状态的 `sse_registry` Arc，Hub）。
type ZcodeHubSlot = (Arc<SseRegistry>, Arc<ZcodeHub>);

/// 每状态一个 ZCode Hub 槽（T7.1 B2a）。
///
/// 为什么不落 `RemoteState` 结构体字段：该结构有 30+ 处结构字面量构造点（生产
/// `STATE` + server/queue/各 tests 夹具），本切片要求**既有构造点零改动**（生产
/// 装配在 T7.1C 收口），故槽按状态的 `sse_registry` Arc 身份挂账——每个
/// `RemoteState` 各持一份该 Arc（生产单例、测试各自新建），地址不随状态移动漂移。
/// 条目持一份 Arc 保活：旧状态的键地址不会被释放后复用而把 hub 串给新状态。
/// 缺省无条目 = None（端点 503 `not_ready`）。
static ZCODE_HUB_SLOTS: Lazy<Mutex<Vec<ZcodeHubSlot>>> = Lazy::new(|| Mutex::new(Vec::new()));

impl RemoteState {
    /// 挂接本状态使用的 ZCode 控制 Hub（生产装配在 T7.1C；测试注入内存 fake hub）。
    /// 同状态重复挂接以最后一次为准。
    pub fn set_zcode_hub(&self, hub: Arc<ZcodeHub>) {
        let mut slots = ZCODE_HUB_SLOTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        slots.retain(|(registry, _)| !Arc::ptr_eq(registry, &self.sse_registry));
        slots.push((self.sse_registry.clone(), hub));
    }

    /// 本状态的 Hub；未装配 = None（消费方必须 503 `not_ready`，不得伪造已配对）。
    pub fn zcode_hub(&self) -> Option<Arc<ZcodeHub>> {
        let slots = ZCODE_HUB_SLOTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        slots
            .iter()
            .find(|(registry, _)| Arc::ptr_eq(registry, &self.sse_registry))
            .map(|(_, hub)| hub.clone())
    }
}

/// 状态码 + JSON 载荷的统一 no-store 响应（本文件各端点共用；门禁下私有状态
/// 一律 `Cache-Control: no-store`，与 sessions/official-control 同规）。
fn json_no_store(status: StatusCode, body: serde_json::Value) -> Response {
    (status, [(CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

/// 只读取配对设备可见的本地待发队列，不建立连接。
pub async fn local_queue(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(session_id) = params
        .get("sessionId")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    else {
        return json_no_store(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "bad_request" }),
        );
    };
    if current_zcode_session(&st, session_id).await.is_none() {
        return action_error(codes::NO_SESSION);
    }
    let Some(device_id) = super::gate::extract_device(&headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(queue) = st.zcode_hub().and_then(|hub| hub.queue_service()) else {
        return json_no_store(
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({ "error": codes::NOT_READY }),
        );
    };
    let actor = crate::services::zcode_control::local_queue::types::QueueActor {
        device_name: st
            .store
            .with(|conn| super::pairing::device_name(conn, &device_id)),
        device_id,
    };
    match queue.store().view(
        &actor,
        &TargetKey {
            session_id: session_id.to_owned(),
        },
    ) {
        Ok(view) => ([(CACHE_CONTROL, "no-store")], Json(view)).into_response(),
        Err(error) => action_error(&error.code),
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LocalEnqueueRequest {
    request_id: String,
    session_id: String,
    draft: LocalEnqueueDraft,
    edited_from: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalEnqueueDraft {
    text: String,
    attachments: Vec<LocalEnqueueAttachment>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LocalEnqueueAttachment {
    name: String,
    path: String,
    is_image: bool,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LocalItemRequest {
    request_id: String,
    item_id: String,
    expected_version: u64,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LocalPriorityRequest {
    request_id: String,
    item_id: String,
    expected_version: u64,
    confirm_stop: bool,
    expected_execution_id: Option<String>,
    held_queue: Option<serde_json::Value>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LocalResumeRequest {
    request_id: String,
    session_id: String,
    expected_queue_version: u64,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LocalStopRequest {
    request_id: String,
    session_id: String,
    expected_execution_id: String,
}

pub async fn local_queue_operation(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(request_id) = params
        .get("requestId")
        .filter(|s| !s.trim().is_empty() && s.len() <= 128)
    else {
        return action_error(codes::INVALID_ACTION);
    };
    let Some(actor) = queue_actor(&st, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(queue) = st.zcode_hub().and_then(|hub| hub.queue_service()) else {
        return action_error(codes::NOT_READY);
    };
    let store = queue.store();
    let key = match store.operation_key(&actor, request_id) {
        Ok(key) => key,
        Err(error) => return action_error(&error.code),
    };
    if current_zcode_session(&st, &key.session_id).await.is_none() {
        return action_error(codes::NO_SESSION);
    }
    match store.operation(&actor, request_id) {
        Ok(Some(operation)) => ([(CACHE_CONTROL, "no-store")], Json(operation)).into_response(),
        Ok(None) => action_error(codes::NO_SESSION),
        Err(error) => action_error(&error.code),
    }
}

/// **C07**：按原 actionId 只读核对直发账本（不派发、不建连、不触发桥）。
///
/// 身份链：配对设备（cookie）→ 持久 hostId 核对 → 账本 device/session/
/// generation/kind 精确匹配。未命中返回 `not_registered`——它只表示本作用域
/// 这次读取没找到登记，**不是**「未执行」，客户端必须保持 unknown。
pub async fn guarded_original_action(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let expected_host = params
        .get("expectedHostId")
        .map(String::as_str)
        .unwrap_or("");
    if let Some(response) = super::api::confirmed_host_guard(&st, expected_host) {
        return response;
    }
    let field = |name: &str| {
        params
            .get(name)
            .map(String::as_str)
            .filter(|value| !value.trim().is_empty() && value.len() <= 128)
    };
    let Some(session_id) = field("sessionId") else {
        return action_error(codes::INVALID_ACTION);
    };
    let Some(action_id) = field("actionId") else {
        return action_error(codes::INVALID_ACTION);
    };
    let Some(kind) = field("kind") else {
        return action_error(codes::INVALID_ACTION);
    };
    if kind != "send" {
        return action_error(codes::INVALID_ACTION);
    }
    let Some(generation) = field("generation").and_then(|value| value.parse::<u64>().ok()) else {
        return action_error(codes::INVALID_ACTION);
    };
    let Some(device_id) = super::gate::extract_device(&headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(hub) = st.zcode_hub() else {
        return action_error(codes::NOT_READY);
    };
    match hub.original_action_receipt(action_id, &device_id, session_id, generation, kind) {
        Ok(Some(receipt)) => {
            let mut body = serde_json::to_value(receipt).unwrap_or_default();
            // C07：回显本次核对的 kind（仅 send），供客户端原样校验响应身份。
            if let Some(object) = body.as_object_mut() {
                object.insert("kind".to_owned(), serde_json::Value::from(kind));
            }
            json_no_store(StatusCode::OK, body)
        }
        Ok(None) => action_error(codes::NO_SESSION),
        Err(error) => action_error(&error.code),
    }
}

/// **C07**：按原 requestId 只读核对入队登记（不派发、不建连、不触发桥）。
///
/// `zcode_send_queue` 行本身 = enqueue 已完成的登记证据；返回入队时冻结的
/// item/版本/位置。未命中同样只表示本作用域未见登记，客户端保持 unknown。
pub async fn guarded_original_enqueue(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let expected_host = params
        .get("expectedHostId")
        .map(String::as_str)
        .unwrap_or("");
    if let Some(response) = super::api::confirmed_host_guard(&st, expected_host) {
        return response;
    }
    let field = |name: &str| {
        params
            .get(name)
            .map(String::as_str)
            .filter(|value| !value.trim().is_empty() && value.len() <= 128)
    };
    let Some(session_id) = field("sessionId") else {
        return action_error(codes::INVALID_ACTION);
    };
    let Some(request_id) = field("requestId") else {
        return action_error(codes::INVALID_ACTION);
    };
    let Some(device_id) = super::gate::extract_device(&headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(queue) = st.zcode_hub().and_then(|hub| hub.queue_service()) else {
        return action_error(codes::NOT_READY);
    };
    match queue
        .store()
        .original_enqueue_receipt(request_id, &device_id, session_id)
    {
        Ok(Some(receipt)) => json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "requestId": request_id,
                "sessionId": session_id,
                "kind": "enqueue",
                "state": "completed",
                "receipt": {
                    "itemId": receipt.item_id,
                    "itemVersion": receipt.item_version,
                    "queueVersion": receipt.queue_version,
                    "position": receipt.position,
                },
            }),
        ),
        Ok(None) => action_error(codes::NO_SESSION),
        Err(error) => action_error(&error.code),
    }
}

pub async fn local_queue_recovery(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(session_id) = params.get("sessionId").filter(|s| !s.trim().is_empty()) else {
        return action_error(codes::INVALID_ACTION);
    };
    if current_zcode_session(&st, session_id).await.is_none() {
        return action_error(codes::NO_SESSION);
    }
    let Some(actor) = queue_actor(&st, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(queue) = st.zcode_hub().and_then(|hub| hub.queue_service()) else {
        return action_error(codes::NOT_READY);
    };
    let key = TargetKey {
        session_id: session_id.clone(),
    };
    let store = queue.store();
    let result = (|| -> crate::services::zcode_control::ZResult<serde_json::Value> {
        let priority = queue
            .pending_priority_recovery(&actor, &key)?
            .into_iter()
            .map(|p| serde_json::json!({"requestId":p.request_id,"itemId":p.item_id}))
            .collect::<Vec<_>>();
        Ok(serde_json::json!({
            "priority": priority,
            "manualStopRequestId": store.unreviewed_manual_stop(&actor, &key)?,
            "dispatchActionId": store.unreviewed_dispatch_unknown(&actor, &key)?,
            "unconfirmedActionId": store.unconfirmed_action(&actor, &key)?,
        }))
    })();
    match result {
        Ok(value) => json_no_store(StatusCode::OK, value),
        Err(error) => action_error(&error.code),
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LocalRecoveryAck {
    request_id: String,
    session_id: String,
    kind: String,
    subject_id: String,
}

pub async fn local_queue_recovery_ack(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    payload: Result<Json<serde_json::Value>, JsonRejection>,
) -> Response {
    let Ok(Json(value)) = payload else {
        return action_error(codes::INVALID_ACTION);
    };
    let Ok(input) = serde_json::from_value::<LocalRecoveryAck>(value) else {
        return action_error(codes::INVALID_ACTION);
    };
    if input.request_id.trim().is_empty()
        || input.request_id.len() > 128
        || input.subject_id.trim().is_empty()
    {
        return action_error(codes::INVALID_ACTION);
    }
    if current_zcode_session(&st, &input.session_id)
        .await
        .is_none()
    {
        return action_error(codes::NO_SESSION);
    }
    let Some(actor) = queue_actor(&st, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(queue) = st.zcode_hub().and_then(|hub| hub.queue_service()) else {
        return action_error(codes::NOT_READY);
    };
    let key = TargetKey {
        session_id: input.session_id,
    };
    let result = match input.kind.as_str() {
        "priority_stop" => {
            queue
                .acknowledge_priority_unknown(&actor, &key, &input.subject_id)
                .await
        }
        "manual_stop" => {
            queue
                .acknowledge_manual_stop_unknown(&actor, &key, &input.subject_id, &input.request_id)
                .await
        }
        "dispatch" => {
            queue
                .acknowledge_dispatched_unknown(&actor, &key, &input.subject_id, &input.request_id)
                .await
        }
        "unconfirmed" => {
            queue
                .acknowledge_unconfirmed(&actor, &key, &input.subject_id, &input.request_id)
                .await
        }
        _ => return action_error(codes::INVALID_ACTION),
    };
    match result {
        Ok(()) => {
            queue.notify(&key);
            json_no_store(StatusCode::OK, serde_json::json!({"ok":true}))
        }
        Err(error) => action_error(&error.code),
    }
}

pub async fn local_queue_stop(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    payload: Result<Json<serde_json::Value>, JsonRejection>,
) -> Response {
    let Ok(Json(value)) = payload else {
        return action_error(codes::INVALID_ACTION);
    };
    let Ok(input) = serde_json::from_value::<LocalStopRequest>(value) else {
        return action_error(codes::INVALID_ACTION);
    };

    if input.request_id.trim().is_empty()
        || input.request_id.len() > 128
        || input.expected_execution_id.trim().is_empty()
    {
        return action_error(codes::INVALID_ACTION);
    }
    if current_zcode_session(&st, &input.session_id)
        .await
        .is_none()
    {
        return action_error(codes::NO_SESSION);
    }
    let Some(actor) = queue_actor(&st, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(queue) = st.zcode_hub().and_then(|hub| hub.queue_service()) else {
        return action_error(codes::NOT_READY);
    };
    if !matches!(
        tokio::time::timeout(std::time::Duration::from_secs(2), queue.recovery_ready()).await,
        Ok(true)
    ) {
        return action_error(codes::NOT_READY);
    }
    let key = TargetKey {
        session_id: input.session_id,
    };
    match queue
        .stop_current(
            &actor,
            &key,
            &input.request_id,
            &input.expected_execution_id,
        )
        .await
    {
        Ok(operation) => ([(CACHE_CONTROL, "no-store")], Json(operation)).into_response(),
        Err(error) => action_error(&error.code),
    }
}

pub async fn local_queue_resume(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    payload: Result<Json<serde_json::Value>, JsonRejection>,
) -> Response {
    let Ok(Json(value)) = payload else {
        return action_error(codes::INVALID_ACTION);
    };
    let Ok(input) = serde_json::from_value::<LocalResumeRequest>(value) else {
        return action_error(codes::INVALID_ACTION);
    };

    if input.request_id.trim().is_empty() || input.request_id.len() > 128 {
        return action_error(codes::INVALID_ACTION);
    }
    if current_zcode_session(&st, &input.session_id)
        .await
        .is_none()
    {
        return action_error(codes::NO_SESSION);
    }
    let Some(actor) = queue_actor(&st, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(queue) = st.zcode_hub().and_then(|hub| hub.queue_service()) else {
        return action_error(codes::NOT_READY);
    };
    let key = TargetKey {
        session_id: input.session_id,
    };
    match queue
        .resume(
            &actor,
            &key,
            &input.request_id,
            input.expected_queue_version,
        )
        .await
    {
        Ok(view) => ([(CACHE_CONTROL, "no-store")], Json(view)).into_response(),
        Err(error) => action_error(&error.code),
    }
}

pub async fn local_queue_prioritize(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    payload: Result<Json<serde_json::Value>, JsonRejection>,
) -> Response {
    let Ok(Json(value)) = payload else {
        return action_error(codes::INVALID_ACTION);
    };
    let Ok(input) = serde_json::from_value::<LocalPriorityRequest>(value) else {
        return action_error(codes::INVALID_ACTION);
    };

    if input.request_id.trim().is_empty()
        || input.request_id.len() > 128
        || input.item_id.trim().is_empty()
    {
        return action_error(codes::INVALID_ACTION);
    }
    let held_queue = match input.held_queue {
        None => None,
        Some(value) => {
            let Some(object) = value.as_object() else {
                return action_error(codes::INVALID_ACTION);
            };
            if object
                .keys()
                .any(|k| k != "disposition" && k != "expectedQueueItemIds")
            {
                return action_error(codes::INVALID_ACTION);
            }
            match serde_json::from_value(value) {
                Ok(held) => Some(held),
                Err(_) => return action_error(codes::INVALID_ACTION),
            }
        }
    };
    let Some(actor) = queue_actor(&st, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(queue) = st.zcode_hub().and_then(|hub| hub.queue_service()) else {
        return action_error(codes::NOT_READY);
    };
    let key = match queue.store().item_key(&actor, &input.item_id) {
        Ok(key) => key,
        Err(error) => return action_error(&error.code),
    };
    if current_zcode_session(&st, &key.session_id).await.is_none() {
        return action_error(codes::NO_SESSION);
    }
    let command = crate::services::zcode_control::local_queue::types::PriorityCommand {
        request_id: input.request_id,
        item_id: input.item_id,
        expected_version: input.expected_version,
        confirm_stop: input.confirm_stop,
        expected_execution_id: input.expected_execution_id,
        held_queue,
    };
    match queue.prioritize(&actor, command).await {
        Ok(operation) => ([(CACHE_CONTROL, "no-store")], Json(operation)).into_response(),
        Err(error) => action_error(&error.code),
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LocalSessionRequest {
    request_id: String,
    session_id: Option<String>,
}

pub async fn local_queue_finish_edit(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    payload: Result<Json<serde_json::Value>, JsonRejection>,
) -> Response {
    let Ok(Json(value)) = payload else {
        return action_error(codes::INVALID_ACTION);
    };
    let Ok(input) = serde_json::from_value::<LocalSessionRequest>(value) else {
        return action_error(codes::INVALID_ACTION);
    };

    if input.request_id.trim().is_empty() || input.request_id.len() > 128 {
        return action_error(codes::INVALID_ACTION);
    }
    let Some(actor) = queue_actor(&st, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(queue) = st.zcode_hub().and_then(|hub| hub.queue_service()) else {
        return action_error(codes::NOT_READY);
    };
    let store = queue.store();
    let key = match store.edit_request_key(&actor, &input.request_id) {
        Ok(key)
            if input
                .session_id
                .as_ref()
                .is_none_or(|id| id == &key.session_id) =>
        {
            key
        }
        Ok(_) => return action_error(codes::NO_SESSION),
        Err(error) => return action_error(&error.code),
    };
    if current_zcode_session(&st, &key.session_id).await.is_none() {
        return action_error(codes::NO_SESSION);
    }
    match store.finish_edit(&actor, &input.request_id) {
        Ok(()) => {
            queue.notify(&key);
            json_no_store(StatusCode::OK, serde_json::json!({"ok": true}))
        }
        Err(error) => action_error(&error.code),
    }
}

fn queue_actor(
    st: &RemoteState,
    headers: &HeaderMap,
) -> Option<crate::services::zcode_control::local_queue::types::QueueActor> {
    let device_id = super::gate::extract_device(headers)?;
    let device_name = st
        .store
        .with(|conn| super::pairing::device_name(conn, &device_id));
    Some(
        crate::services::zcode_control::local_queue::types::QueueActor {
            device_id,
            device_name,
        },
    )
}

pub async fn local_queue_edit(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    payload: Result<Json<serde_json::Value>, JsonRejection>,
) -> Response {
    let Ok(Json(value)) = payload else {
        return action_error(codes::INVALID_ACTION);
    };
    let Ok(input) = serde_json::from_value::<LocalItemRequest>(value) else {
        return action_error(codes::INVALID_ACTION);
    };

    if input.request_id.trim().is_empty()
        || input.request_id.len() > 128
        || input.item_id.trim().is_empty()
    {
        return action_error(codes::INVALID_ACTION);
    }
    let Some(actor) = queue_actor(&st, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(queue) = st.zcode_hub().and_then(|hub| hub.queue_service()) else {
        return action_error(codes::NOT_READY);
    };
    let store = queue.store();
    let key = match store.item_key(&actor, &input.item_id) {
        Ok(key) => key,
        Err(error) => return action_error(&error.code),
    };
    if current_zcode_session(&st, &key.session_id).await.is_none() {
        return action_error(codes::NO_SESSION);
    }
    let command = crate::services::zcode_control::local_queue::types::ItemCommand {
        request_id: input.request_id,
        item_id: input.item_id,
        expected_version: input.expected_version,
    };
    match store.edit(&actor, &command, chrono::Utc::now().timestamp_millis()) {
        Ok(result) => {
            queue.notify(&key);
            ([(CACHE_CONTROL, "no-store")], Json(result)).into_response()
        }
        Err(error) => action_error(&error.code),
    }
}

pub async fn local_queue_edit_snapshot(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(request_id) = params
        .get("requestId")
        .filter(|id| !id.trim().is_empty() && id.len() <= 128)
    else {
        return action_error(codes::INVALID_ACTION);
    };
    let Some(actor) = queue_actor(&st, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(queue) = st.zcode_hub().and_then(|hub| hub.queue_service()) else {
        return action_error(codes::NOT_READY);
    };
    let store = queue.store();
    let key = match store.edit_request_key(&actor, request_id) {
        Ok(key) => key,
        Err(error) => return action_error(&error.code),
    };
    if params
        .get("sessionId")
        .is_some_and(|id| id != &key.session_id)
        || current_zcode_session(&st, &key.session_id).await.is_none()
    {
        return action_error(codes::NO_SESSION);
    }
    match store.edit_snapshot(
        &actor,
        &key,
        request_id,
        chrono::Utc::now().timestamp_millis(),
    ) {
        Ok(Some(result)) => ([(CACHE_CONTROL, "no-store")], Json(result)).into_response(),
        Ok(None) => action_error(codes::NO_SESSION),
        Err(error) => action_error(&error.code),
    }
}

pub async fn local_queue_retract(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    payload: Result<Json<serde_json::Value>, JsonRejection>,
) -> Response {
    let Ok(Json(value)) = payload else {
        return action_error(codes::INVALID_ACTION);
    };
    let Ok(input) = serde_json::from_value::<LocalItemRequest>(value) else {
        return action_error(codes::INVALID_ACTION);
    };

    if input.request_id.trim().is_empty()
        || input.request_id.len() > 128
        || input.item_id.trim().is_empty()
    {
        return action_error(codes::INVALID_ACTION);
    }
    let Some(actor) = queue_actor(&st, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(queue) = st.zcode_hub().and_then(|hub| hub.queue_service()) else {
        return action_error(codes::NOT_READY);
    };
    let store = queue.store();
    let key = match store.item_key(&actor, &input.item_id) {
        Ok(key) => key,
        Err(error) => return action_error(&error.code),
    };
    if current_zcode_session(&st, &key.session_id).await.is_none() {
        return action_error(codes::NO_SESSION);
    }
    let command = crate::services::zcode_control::local_queue::types::ItemCommand {
        request_id: input.request_id,
        item_id: input.item_id,
        expected_version: input.expected_version,
    };
    match store.retract(&actor, &command) {
        Ok(view) => {
            queue.notify(&key);
            ([(CACHE_CONTROL, "no-store")], Json(view)).into_response()
        }
        Err(error) => action_error(&error.code),
    }
}

fn valid_local_attachment(
    workspace: &std::path::Path,
    session_id: &str,
    attachment: &LocalEnqueueAttachment,
) -> bool {
    crate::remote::attachments::valid_attachment_path(workspace, session_id, &attachment.path)
}

/// 入队接线施工中，未通过校验的载荷不会进入服务。
pub async fn local_queue_enqueue(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    payload: Result<Json<serde_json::Value>, JsonRejection>,
) -> Response {
    let Ok(Json(value)) = payload else {
        return action_error(codes::INVALID_ACTION);
    };
    let Ok(input) = serde_json::from_value::<LocalEnqueueRequest>(value) else {
        return action_error(codes::INVALID_ACTION);
    };

    if input.request_id.trim().is_empty()
        || input.request_id.len() > 128
        || input.request_id.chars().any(char::is_control)
    {
        return action_error(codes::INVALID_ACTION);
    }
    let Some(session) = current_zcode_session(&st, &input.session_id).await else {
        return action_error(codes::NO_SESSION);
    };
    let Some(device_id) = super::gate::extract_device(&headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(hub) = st.zcode_hub() else {
        return action_error(codes::NOT_READY);
    };
    let Some(queue) = hub.queue_service() else {
        return action_error(codes::NOT_READY);
    };
    if !matches!(
        tokio::time::timeout(std::time::Duration::from_secs(2), queue.recovery_ready()).await,
        Ok(true)
    ) {
        return action_error(codes::NOT_READY);
    }
    use crate::services::zcode_control::local_queue::types::{
        EnqueueCommand, QueueActor, QueueDraft, QueuedAttachment,
    };
    let device_name = st
        .store
        .with(|conn| super::pairing::device_name(conn, &device_id));
    let actor = QueueActor {
        device_id,
        device_name,
    };
    let draft = QueueDraft {
        text: input.draft.text.clone(),
        attachments: input
            .draft
            .attachments
            .iter()
            .map(|a| QueuedAttachment {
                name: a.name.clone(),
                path: a.path.clone(),
                is_image: a.is_image,
            })
            .collect(),
    };
    match queue.store().enqueue_replay(
        &actor,
        &input.request_id,
        &input.session_id,
        &draft,
        input.edited_from.as_deref(),
    ) {
        Ok(Some(receipt)) => return ([(CACHE_CONTROL, "no-store")], Json(receipt)).into_response(),
        Ok(None) => {}
        Err(error) => return action_error(&error.code),
    }
    let Ok(workspace) = std::path::Path::new(&session.project_path).canonicalize() else {
        return action_error(codes::NO_SESSION);
    };
    let key = TargetKey {
        session_id: input.session_id.clone(),
    };
    let mut identity = None;
    if hub.connection().state == crate::services::zcode_control::ConnectionState::Paired {
        match hub.session(&key).await {
            Ok(view) if view.ready => {}
            Ok(_) => return action_error(codes::NOT_READY),
            Err(error) => return action_error(&error.code),
        }
        let bound = match hub.queue_read(&key).await {
            Ok(bound) => bound,
            Err(error) => return action_error(&error.code),
        };
        if std::path::Path::new(&bound.target.workspace_path)
            .canonicalize()
            .ok()
            .as_ref()
            != Some(&workspace)
        {
            return action_error(codes::NO_SESSION);
        }
        identity = bound.target.workspace_identity;
    }
    if input
        .draft
        .attachments
        .iter()
        .any(|a| !valid_local_attachment(&workspace, &input.session_id, a))
    {
        return action_error(codes::INVALID_ACTION);
    }
    let mut wire = input.draft.text.clone();
    for attachment in &input.draft.attachments {
        if !wire.is_empty() {
            wire.push('\n');
        }
        let kind = if attachment.is_image { "image" } else { "file" };
        wire.push_str(&format!("<{kind} path=\"{}\">", attachment.path));
    }
    let signature = st
        .store
        .with(crate::inject::normalize::message_signature_enabled_conn);
    let prepared = match crate::services::zcode_control::command::freeze_send_text(
        &actor.device_name,
        &wire,
        signature,
    ) {
        Ok(prepared) => prepared,
        Err(error) => return action_error(&error.code),
    };
    let command = EnqueueCommand {
        request_id: input.request_id,
        actor,
        session_id: input.session_id,
        workspace_path: workspace.to_string_lossy().into_owned(),
        workspace_identity: identity,
        draft,
        prepared,
        edited_from: input.edited_from,
    };
    match queue.enqueue(command).await {
        Ok(receipt) => ([(CACHE_CONTROL, "no-store")], Json(receipt)).into_response(),
        Err(error) => action_error(&error.code),
    }
}

/// GET /m/api/v1/zcode/connection：当前连接视图（wire camelCase）。
///
/// Hub 未装配（生产接线前 / 本机未启用）→ 503 `{error:"not_ready"}`：如实申报，
/// **绝不**伪造 `paired`。GET 只读，不触发 OAuth、不隐式新建连接。
pub async fn connection(State(st): State<Arc<RemoteState>>) -> Response {
    let Some(hub) = st.zcode_hub() else {
        return json_no_store(
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({ "error": codes::NOT_READY }),
        );
    };
    // ConnectionView 字段全部为本地枚举/整数/字符串，序列化不可达失败；直接 Json。
    ([(CACHE_CONTROL, "no-store")], Json(hub.connection())).into_response()
}

/// 当前 Tuvis 会话快照里按原 ID 对位出的 ZCode 会话。
///
/// 只认**快照里活着的** `agent_type=zcode` 会话：未知 ID、非 ZCode、已离开快照、
/// **或已被看板「叉掉」（`board_hidden_ids` 软归档）** 一律 None——手机不能凭自报
/// ID 越权恢复/控制任何会话。快照扫描与看板隐藏集合同源，均按既有惯例进阻塞池。
async fn current_zcode_session(
    st: &Arc<RemoteState>,
    session_id: &str,
) -> Option<crate::session::Session> {
    let scan = st.clone();
    let wanted = session_id.to_string();
    tokio::task::spawn_blocking(move || {
        // 看板隐藏 = 用户已从可见面移除：隐藏/归档的活会话同样不进入控制面。
        if (scan.board_hidden_ids)().iter().any(|id| id == &wanted) {
            return None;
        }
        (scan.session_source)()
            .sessions
            .into_iter()
            .find(|s| s.id == wanted)
    })
    .await
    .ok()
    .flatten()
    .filter(|session| session.agent_type == AgentType::ZCode)
}

/// GET /m/api/v1/zcode/session?sessionId=<原 ID>：当前 Tuvis ZCode 会话投影。
///
/// 绑定权限全在服务端：
/// 1. 只读参数 `sessionId`（原 ID 原样，不做去横杠/标题/路径推断）；
/// 2. 对位**当前** Tuvis 会话快照（与看板同源）且 `agent_type=zcode`——未知 ID、
///    非 ZCode、已离开快照一律 404；手机不能凭自报 ID 恢复旧会话；
/// 3. 再交 Hub 在宿主 listing 内精确绑定。`workspacePath` 等自报字段一律忽略
///    （`TargetKey` 只有 sessionId）。
pub async fn session(
    State(st): State<Arc<RemoteState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(session_id) = params
        .get("sessionId")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return json_no_store(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "bad_request" }),
        );
    };

    if current_zcode_session(&st, &session_id).await.is_none() {
        return json_no_store(
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": codes::NO_SESSION }),
        );
    }

    let Some(hub) = st.zcode_hub() else {
        return json_no_store(
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({ "error": codes::NOT_READY }),
        );
    };
    let key = TargetKey { session_id };
    match hub.session(&key).await {
        Ok(view) => ([(CACHE_CONTROL, "no-store")], Json(view)).into_response(),
        Err(error) => session_error(error),
    }
}

/// Hub 错误 → HTTP 状态（只下发冻结码；无上游原文）。未就绪/未授权/离线和未知
/// 一律 503，客户端按 error 码引导用户（GET 不自动 OAuth 也不自动连接）。
fn session_error(error: ZcodeError) -> Response {
    let status = match error.code.as_str() {
        codes::NO_SESSION | codes::TARGET_AMBIGUOUS => StatusCode::NOT_FOUND,
        codes::STALE_GENERATION => StatusCode::CONFLICT,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    };
    json_no_store(status, serde_json::json!({ "error": error.code }))
}

// ---------------------------------------------------------------------------
// POST /m/api/v1/zcode/takeover（T8：手机「断开并抢回」）
// ---------------------------------------------------------------------------

/// 抢回错误码 → HTTP 状态：持久化失败 500；其余连接态一律 503（客户端按冻结码
/// 引导，不自动 OAuth/重试）。只下发码，无上游原文/凭据。
fn takeover_error(error: ZcodeError) -> Response {
    let status = match error.code.as_str() {
        codes::STORAGE_FAILED => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    };
    json_no_store(status, serde_json::json!({ "error": error.code }))
}

/// POST /m/api/v1/zcode/takeover：手机「断开并抢回」（spec §6.5）。
///
/// 安全与契约：
/// - 与同组 zcode 路由同挂 `/m/api/v1` 配对 gate 的 nest 内——未配对在 handler
///   之前 403，绝不触达 Hub；
/// - 空请求体（无任何参数/字段；设备身份只在配对门，不读 body）；
/// - 成功 200 + [`ConnectionView`](crate::services::zcode_control::ConnectionView)
///   （与 `GET /zcode/connection` 同款 DTO，无 JWT/链接字段）；失败冻结码
///   `{error}`；一律 `Cache-Control: no-store`；
/// - 幂等/前置/循环语义全在 Hub（`takeover_requested`）：paired 幂等、未授权零
///   OAuth、conflict 一次断开+重连、仍 conflict 原样返回（手机端提示先关官方页，
///   不循环）。
pub async fn takeover(State(st): State<Arc<RemoteState>>) -> Response {
    let Some(hub) = st.zcode_hub() else {
        return json_no_store(
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({ "error": codes::NOT_READY }),
        );
    };
    // 外部评审 P1-4：抢回是**断开 + 重连**的长流程（持 `takeover_lock` 跨网络
    // await）。若直接在 handler future 里 await，客户端断网/abort 丢弃 future 会
    // 把流程腰斩——Hub 可能停在 `Connecting`，而 takeover 对 `Connecting` 幂等
    // 返回、auto worker 也不接管，手机从此无法自救。改为独立任务跑完全程：
    // handler 只是等它的结果；客户端提前离场，任务仍收敛（成功 Paired /
    // 失败回显码），下一次请求按落定状态走幂等或重试。
    let result = match tokio::spawn(async move { hub.takeover_requested().await }).await {
        Ok(result) => result,
        // 任务 panic/被运行时取消：按 unknown 回冻结码，不猜连接终态。
        Err(_) => Err(ZcodeError::unknown()),
    };
    match result {
        Ok(view) => ([(CACHE_CONTROL, "no-store")], Json(view)).into_response(),
        Err(error) => takeover_error(error),
    }
}

// ---------------------------------------------------------------------------
// GET /m/api/v1/zcode/events（T7.1 B3，SSE）
// ---------------------------------------------------------------------------

/// 事件 → SSE 帧的过滤单点（handler 与跨 crate 集成测试共用同一实现）。
///
/// `pub` 仅为 `tests/` 可见（`doc(hidden)`，不向设置/IPC 暴露）：
/// - 连接事件（`sessionId = None`）恒转发——两台手机共享同一条连接的状态；
/// - 会话事件只转发**请求的那个会话**——别的会话的投影不出网，缺 `sessionId`
///   的会话类事件保守丢弃；
/// - 动作事件还要求**发起设备 = 请求设备**（`ControlEvent.device_id` 只留在
///   进程内）：同一会话下别的手机的动作 id 一律不出网；缺设备维度保守丢弃；
/// - 事件体只序列化 Hub 的 Tuvis DTO（`ControlEvent`），绝无 JWT/token/官方原文。
#[doc(hidden)]
pub fn control_frame(
    event: &ControlEvent,
    session_id: &str,
    device_id: &str,
) -> Option<(&'static str, String)> {
    let name = match event.kind {
        ControlEventKind::Connection => "connection",
        ControlEventKind::Session => {
            if event.session_id.as_deref() != Some(session_id) {
                return None;
            }
            "session"
        }
        ControlEventKind::Action => {
            if event.session_id.as_deref() != Some(session_id)
                || event.device_id.as_deref() != Some(device_id)
            {
                return None;
            }
            "action"
        }
        ControlEventKind::LocalQueue => return None,
    };
    serde_json::to_string(event).ok().map(|data| (name, data))
}

/// GET /m/api/v1/zcode/events?sessionId=<原 ID>：配对手机的控制事件流（SSE）。
///
/// - 首帧 `snapshot` = 当前 [`ConnectionView`](crate::services::zcode_control::ConnectionView)
///   与（可绑定时）当前会话投影（含 `ready`）；随后转发 Hub 的
///   [`ControlEvent`](crate::services::zcode_control::ControlEvent)（连接恒转发，
///   会话只发本会话，动作只发本会话 + 本设备，见 [`control_frame`]）；
/// - 广播落后（lag）只发 `resync` 帧，客户端据此重 GET connection/session，
///   **绝不重放动作**；
/// - 注册进既有 [`SseRegistry`]：设备吊销/停服经 `take_until` 立即断流；
///   客户端断开由 [`CleanupStream`] 反注册；keep-alive 沿用 axum 15s 空注释帧；
/// - 与 GET 同规：不触发 OAuth、不隐式连接；未配对在 gate 层 403（结构化覆盖），
///   Hub 未装配 503 `not_ready`，未知/非 ZCode/已离开快照的会话 404 `no_session`。
pub async fn events(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    listener_owner: Option<axum::Extension<super::server::ListenerOwner>>,
) -> Response {
    let Some(session_id) = params
        .get("sessionId")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return json_no_store(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "bad_request" }),
        );
    };
    // 会话归属授权在订阅之前完成：自报 ID 不能拉起任何不在快照里的会话事件面。
    if current_zcode_session(&st, &session_id).await.is_none() {
        return json_no_store(
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": codes::NO_SESSION }),
        );
    }
    let Some(hub) = st.zcode_hub() else {
        return json_no_store(
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({ "error": codes::NOT_READY }),
        );
    };
    // M4 T0a 同规：注册连接，吊销/停服信号经 take_until 终止流。
    let device = super::gate::extract_device(&headers).unwrap_or_default();
    let (conn_guard, close_rx) = super::server::register_sse_connection(
        &st.sse_registry,
        &device,
        super::server::listener_owner_of(listener_owner),
    )
    .await;
    // 注册后复验设备授权：Invalid 只结束本流；Busy 表示新流无法证权，不得开始
    // 发送数据（也不去关闭同设备其他在线流）。
    match super::server::sse_device_state(&st, &device) {
        super::server::SseDeviceState::Current => {}
        super::server::SseDeviceState::Invalid => {
            drop(conn_guard);
            return json_no_store(
                StatusCode::FORBIDDEN,
                serde_json::json!({ "error": "forbidden" }),
            );
        }
        super::server::SseDeviceState::Busy => {
            drop(conn_guard);
            return json_no_store(
                StatusCode::SERVICE_UNAVAILABLE,
                serde_json::json!({ "error": "authorization_unavailable" }),
            );
        }
    }
    // 先订阅、后取首帧（顺序刻意，勿换）：订阅与首帧之间产生的跃迁落进广播缓冲，
    // 在首帧之后依次送出；反序会永久漏掉窗口内的更新。
    let rx = hub.subscribe();
    let queue = hub.queue_service();
    let local_queue = queue.as_ref().and_then(|queue| {
        let actor = queue_actor(&st, &headers)?;
        let key = TargetKey {
            session_id: session_id.clone(),
        };
        queue
            .store()
            .view(&actor, &key)
            .ok()
            .and_then(|view| serde_json::to_value(view).ok())
    });
    let initial = serde_json::json!({
        "connection": hub.connection(),
        "localQueue": local_queue,
        "session": hub
            .session(&TargetKey {
                session_id: session_id.clone(),
            })
            .await
            .ok(),
    });
    let initial_json = serde_json::to_string(&initial).unwrap_or_else(|_| "{}".to_string());
    let first = futures::stream::once(async move {
        Ok::<sse::Event, Infallible>(sse::Event::default().event("snapshot").data(initial_json))
    });
    let wanted = session_id.clone();
    let wanted_device = device.clone();
    let stream_hub = hub.clone();
    let stream_actor = queue_actor(&st, &headers);
    let updates = BroadcastStream::new(rx).filter_map(move |msg| {
        let wanted = wanted.clone();
        let wanted_device = wanted_device.clone();
        let stream_hub = stream_hub.clone();
        let stream_actor = stream_actor.clone();
        async move {
            match msg {
                Ok(event) if event.kind == ControlEventKind::LocalQueue => {
                    if event.session_id.as_deref().is_some_and(|id| id != wanted) {
                        return None;
                    }
                    let (Some(queue), Some(actor)) = (stream_hub.queue_service(), stream_actor)
                    else {
                        return None;
                    };
                    let key = TargetKey { session_id: wanted };
                    match queue
                        .store()
                        .view(&actor, &key)
                        .ok()
                        .and_then(|view| serde_json::to_string(&view).ok())
                    {
                        Some(data) => {
                            Some(Ok(sse::Event::default().event("local_queue").data(data)))
                        }
                        None => Some(Ok(sse::Event::default()
                            .event("resync")
                            .data(r#"{"reason":"queue_read_failed"}"#))),
                    }
                }
                Ok(event) => control_frame(&event, &wanted, &wanted_device)
                    .map(|(name, data)| Ok(sse::Event::default().event(name).data(data))),
                // lag = 中间事件已丢：只报 resync，由客户端重 GET 自愈；不重放动作。
                Err(BroadcastStreamRecvError::Lagged(_)) => Some(Ok(sse::Event::default()
                    .event("resync")
                    .data(r#"{"reason":"lag"}"#))),
            }
        }
    });
    let guarded = first.chain(updates).take_until(close_rx);
    let cleaned = CleanupStream {
        inner: guarded,
        _conn: conn_guard,
    };
    (
        [(CACHE_CONTROL, "no-store")],
        Sse::new(cleaned).keep_alive(sse::KeepAlive::default()),
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// POST /m/api/v1/zcode/actions（T7.1 B2b）
// ---------------------------------------------------------------------------

/// 请求体顶层允许键：只有动作 id 与动作本体。设备/路径/能力/供应商字段
/// （`deviceId`、`deviceName`、`workspacePath`、`capability`、`provider` …）不在其中，
/// 出现即 400 `invalid_action`，绝不透传 Hub。
const REQUEST_KEYS: &[&str] = &["actionId", "action"];

/// 各动作允许的字段集（= [`ControlAction`] 的 wire 形态，唯一许可清单）。
/// 未知 `kind` 与契约外多余字段一律拒绝（手机不能追加任何自报字段）。
const ACTION_KEYS: &[(&str, &[&str])] = &[
    (
        "send",
        &["kind", "sessionId", "generation", "text", "heldQueue"],
    ),
    (
        "snooze",
        &["kind", "sessionId", "generation", "interactionId"],
    ),
    (
        "answer",
        &[
            "kind",
            "sessionId",
            "generation",
            "interactionId",
            "answers",
        ],
    ),
    (
        "permission",
        &[
            "kind",
            "sessionId",
            "generation",
            "interactionId",
            "optionId",
        ],
    ),
    (
        "planApproval",
        &[
            "kind",
            "sessionId",
            "generation",
            "interactionId",
            "decision",
            "feedback",
        ],
    ),
    (
        "stop",
        &[
            "kind",
            "sessionId",
            "generation",
            "expectedForegroundExecutionId",
        ],
    ),
    (
        "selection",
        &[
            "kind",
            "sessionId",
            "generation",
            "provider",
            "model",
            "thought",
            "confirmUnknownProvider",
        ],
    ),
    (
        "mode",
        &[
            "kind",
            "sessionId",
            "generation",
            "mode",
            "confirmFullAccess",
        ],
    ),
    (
        "queueDelete",
        &["kind", "sessionId", "generation", "queueItemId"],
    ),
    (
        "queueReorder",
        &[
            "kind",
            "sessionId",
            "generation",
            "queueItemId",
            "beforeQueueItemId",
        ],
    ),
    (
        "queueNow",
        &["kind", "sessionId", "generation", "queueItemId"],
    ),
    ("queueResume", &["kind", "sessionId", "generation"]),
];

/// 问答答案条目允许字段（[`AnswerEntry`](crate::services::zcode_control::AnswerEntry)
/// 的 wire 形态）；条目内多余字段同样拒绝。
const ANSWER_KEYS: &[&str] = &["questionText", "selectedValues", "freeText"];
/// `Send.heldQueue` 的手机侧合同；嵌套字段也执行严格白名单。
const HELD_QUEUE_KEYS: &[&str] = &["disposition", "expectedQueueItemIds"];

/// POST /m/api/v1/zcode/actions：配对手机提交一次控制动作。
///
/// 安全边界：
/// 1. 请求体只允许 `{actionId, action}`（[`REQUEST_KEYS`]/[`ACTION_KEYS`] 严格白名单）
///    ——设备身份、workspace、能力、供应商等字段在解析层拒绝为 400 `invalid_action`；
/// 2. 与 GET 同级授权门：只接受当前 Tuvis 快照里 `agent_type=zcode` 的会话——隐藏/
///    归档（已离开快照）或非 ZCode 的会话凭自报 ID 一律 404 `no_session`，零 hub 调用，
///    手机不能越过看板可见性边界恢复旧会话；
/// 3. [`ActionContext`] 的设备 id/花名只来自配对 gate 的 cookie 与本机 DB，**绝不**
///    读请求体（ActionContext 本身不实现 Deserialize）；
/// 4. 代际/绑定/能力闸全部由 Hub 判定；本函数只做错误码 → 状态码映射。
pub async fn actions(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    let Json(raw) = match body {
        Ok(parsed) => parsed,
        // 非 JSON / 形状不符 → invalid_action；超 axum 请求体上限 → payload_too_large。
        Err(rejection) => {
            return action_error(if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                codes::PAYLOAD_TOO_LARGE
            } else {
                codes::INVALID_ACTION
            })
        }
    };
    let Some((action_id, action)) = parse_action_request(raw) else {
        return action_error(codes::INVALID_ACTION);
    };
    // 授权门先于任何 hub 调用（与 GET 同一判据）：隐藏/归档/非 ZCode → 404，零绑定零执行。
    if current_zcode_session(&st, action.session_id())
        .await
        .is_none()
    {
        return action_error(codes::NO_SESSION);
    }
    // 旧 Stop 信封无法表达持久停止操作；要求客户端切换到队列入口。
    if matches!(&action, ControlAction::Stop { .. }) {
        return action_error(codes::QUEUE_REFRESH_REQUIRED);
    }
    // 设备身份的可信源：配对 gate 已验过 cookie；这里只取 id + 花名（DB）。
    let Some(device_id) = super::gate::extract_device(&headers) else {
        // gate 已拦设备，理论不可达——兜底与 gate 同形（空体 403，不泄露区分）。
        return StatusCode::FORBIDDEN.into_response();
    };
    let device_name = st
        .store
        .with(|conn| super::pairing::device_name(conn, &device_id));
    let Some(hub) = st.zcode_hub() else {
        return action_error(codes::NOT_READY);
    };
    let ctx = ActionContext {
        action_id,
        device_id,
        device_name,
    };
    match hub.execute(ctx, action).await {
        // accepted/confirmed/noop/unknown 均 200，由回执 `state` 区分（受理 ≠ 已生效）。
        Ok(receipt) => ([(CACHE_CONTROL, "no-store")], Json(receipt)).into_response(),
        Err(error) => action_error(&error.code),
    }
}

/// 严格解析动作请求体：只有冻结形状才交 Hub；任何偏差一律 `None`（→ 400）。
///
/// 白名单在**解析层**生效（先查原始 JSON 的键集，再交给 serde 反序列化），
/// 因此即使 serde 对内部 tag 枚举默认忽略未知字段，请求体也塞不进任何契约外字段。
fn parse_action_request(raw: Value) -> Option<(String, ControlAction)> {
    let request = raw.as_object()?;
    if !request
        .keys()
        .all(|key| REQUEST_KEYS.contains(&key.as_str()))
    {
        return None;
    }
    let action_id = request.get("actionId")?.as_str()?.trim().to_string();
    if action_id.is_empty() {
        return None;
    }
    let action = request.get("action")?.as_object()?;
    let kind = action.get("kind")?.as_str()?;
    let allowed = ACTION_KEYS
        .iter()
        .find(|(name, _)| *name == kind)
        .map(|(_, keys)| *keys)?;
    if !action.keys().all(|key| allowed.contains(&key.as_str())) {
        return None;
    }
    if kind == "answer" {
        for answer in action.get("answers")?.as_array()? {
            let entry = answer.as_object()?;
            if !entry.keys().all(|key| ANSWER_KEYS.contains(&key.as_str())) {
                return None;
            }
        }
    }
    if kind == "send" {
        if let Some(held_queue) = action.get("heldQueue") {
            let choice = held_queue.as_object()?;
            if !choice
                .keys()
                .all(|key| HELD_QUEUE_KEYS.contains(&key.as_str()))
            {
                return None;
            }
        }
    }
    let action = serde_json::from_value(Value::Object(action.clone())).ok()?;
    Some((action_id, action))
}

/// 动作错误码 → HTTP 状态（T7.1 冻结映射；只下发码，无上游原文/凭据）。
///
/// - 404：`no_session`（及无法唯一确定目标的 `target_ambiguous`）；
/// - 409：旧代际、未就绪、能力未开闸（`needs_evidence`）、同 ID 载荷冲突、
///   pending/stop 目标已失效；
/// - 400：参数类（非法动作/答案/选项/超限）；
/// - 500：审计/账本持久化失败；
/// - 其余连接态（`needs_config`/`needs_auth`/`offline`/`conflict`/`unknown`/
///   `unsupported_protocol` …）→ 503，客户端按码引导（不自动 OAuth/重连）。
fn action_error(code: &str) -> Response {
    let status = match code {
        codes::NO_SESSION | codes::TARGET_AMBIGUOUS => StatusCode::NOT_FOUND,
        codes::STALE_GENERATION
        | codes::NOT_READY
        | codes::NEEDS_EVIDENCE
        | codes::ACTION_PAYLOAD_CONFLICT
        | codes::QUEUE_REFRESH_REQUIRED
        | codes::QUEUE_REVIEW_REQUIRED
        | codes::ATTACHMENT_MISSING
        | codes::STALE_PENDING
        | codes::STOP_TARGET_CHANGED => StatusCode::CONFLICT,
        codes::INVALID_ACTION
        | codes::INVALID_ANSWER
        | codes::FORBIDDEN_OPTION
        | codes::PAYLOAD_TOO_LARGE => StatusCode::BAD_REQUEST,
        codes::STORAGE_FAILED => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    };
    json_no_store(status, serde_json::json!({ "error": code }))
}

#[cfg(test)]
mod queue_refresh_tests {
    #[test]
    fn queue_refresh_required_is_http_conflict() {
        let response = super::action_error(
            crate::services::zcode_control::types::codes::QUEUE_REFRESH_REQUIRED,
        );
        assert_eq!(response.status(), axum::http::StatusCode::CONFLICT);
    }

    #[test]
    fn queue_review_required_is_http_conflict() {
        let response = super::action_error(
            crate::services::zcode_control::types::codes::QUEUE_REVIEW_REQUIRED,
        );
        assert_eq!(response.status(), axum::http::StatusCode::CONFLICT);
    }

    #[test]
    fn attachment_must_be_a_real_file_in_the_session_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = crate::remote::attachments::attachment_dir(tmp.path(), "synthetic-session");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.txt");
        std::fs::write(&path, b"synthetic").unwrap();
        let attachment = super::LocalEnqueueAttachment {
            name: "sample.txt".into(),
            path: path.to_string_lossy().into_owned(),
            is_image: false,
        };
        assert!(super::valid_local_attachment(
            tmp.path(),
            "synthetic-session",
            &attachment
        ));
        assert!(!super::valid_local_attachment(
            tmp.path(),
            "other-session",
            &attachment
        ));
    }

    #[cfg(unix)]
    #[test]
    fn attachment_directory_symlink_cannot_authorize_arbitrary_workspace_file() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let unrelated = tmp.path().join("unrelated");
        std::fs::create_dir(&unrelated).unwrap();
        let path = unrelated.join("sample.txt");
        std::fs::write(&path, b"synthetic").unwrap();
        let root = tmp
            .path()
            .join(crate::remote::attachments::ATTACHMENT_DIR_NAME);
        std::fs::create_dir(&root).unwrap();
        symlink(&unrelated, root.join("synthetic-session")).unwrap();
        let attachment = super::LocalEnqueueAttachment {
            name: "sample.txt".into(),
            path: path.to_string_lossy().into_owned(),
            is_image: false,
        };
        assert!(!super::valid_local_attachment(
            tmp.path(),
            "synthetic-session",
            &attachment
        ));
    }
}
