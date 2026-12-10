// /m/api/v1/*：sessions（P8 数据同源，读扫描总线共享快照）+ host（P8a/P8b 页头数据）
// + pair/pin（M5 A3 访问密码配对，唯一换 cookie 入口）+ events（M3 Task 6 SSE 实时通道）
// + session-messages（Task 7）+ session-files / file（M3 Task 8 文件路径提取与安全读取）
// + session-send / send-info / queue 系（M7 Task 6 注入三端点）
// + session-approve-options / session-approve（M8 Task 11 审批选项与一键应答）
// + session-open（M6R–M9R Task 11 一键 resume，R5）

use axum::{
    extract::{ConnectInfo, Query, State},
    http::StatusCode,
    response::{sse, IntoResponse, Response, Sse},
    Json,
};
use futures::stream::StreamExt as _;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::Arc;
use tokio_stream::wrappers::BroadcastStream;

use super::server::{CleanupStream, RemoteState};
use crate::services::opencode_native::policy;
#[cfg(windows)]
use crate::services::opencode_native::projection::WindowsBoundDisplayMetadata;

/// `/events` SSE 的统一流类型：正常流与「注册后未证实授权」空流共用同一返回类型。
type SseStream =
    std::pin::Pin<Box<dyn futures::Stream<Item = Result<sse::Event, Infallible>> + Send>>;
/// `keep_alive` 会把流包成 `KeepAliveStream<S>`；返回值必须使用包装后的类型。
type SseResponse = Sse<sse::KeepAliveStream<SseStream>>;

/// 看板隐藏过滤（APP 软归档=「叉」语义，2026-09-20 体验批二修订）：hidden →
/// 一律从响应剔除（仅手机看板；桌面走 invoke 不经此端点）。**无自动回归**——
/// 初版「非绿∨未读即回归」判据把 W4 持久未读（转绿插行、24h 过期、已读才删）
/// 误当活动信号，导致带未读的会话归档后 3s 内必被拉回（实测废弃）。叉掉 =
/// 不再跟踪管理，恢复只有历史页「移回看板」一条路。counts 按过滤后重算。
/// GET /sessions 与 SSE snapshot 帧共用本函数——两个入口口径一致，隐藏卡片
/// 不会经另一通道重复派发。
fn apply_board_hidden(
    st: &Arc<RemoteState>,
    mut resp: crate::session::SessionsResponse,
    // 扫描行产生时冻结的代际；只消费，不按当前 pid 重查。
    #[cfg(windows)] frozen_creations: &HashMap<u32, u64>,
    // 经核验且实际合成的逐窗卡身份，与最终 DTO 打标使用同一集合。
    #[cfg(windows)] window_keys: &WindowsWindowKeys,
) -> crate::session::SessionsResponse {
    let hidden: std::collections::HashSet<String> = (st.board_hidden_ids)().into_iter().collect();
    #[cfg(windows)]
    let protected_windows: std::collections::HashSet<(String, u32, u64)> = if hidden.is_empty() {
        std::collections::HashSet::new()
    } else {
        window_keys
            .iter()
            .map(|((session_id, pid), (_, creation))| (session_id.clone(), *pid, *creation))
            .collect()
    };
    if hidden.is_empty() {
        return resp;
    }
    resp.sessions.retain(|s| {
        // 同 SID 的其它终端/B2 会话不因原生窗口被软归档而连带隐藏；只有本轮仍
        // 可见的原生窗口键受保护，旧窗口换代后不继承保护。
        #[cfg(windows)]
        if s.agent_type == crate::session::AgentType::OpenCode
            && frozen_creations.get(&s.pid).is_some_and(|creation| {
                protected_windows.contains(&(s.id.clone(), s.pid, *creation))
            })
        {
            // 已绑定原生窗口的会话继续显示；软归档对逐窗原生卡不生效，避免同 SID
            // 的合法新终端被窗口归档连带隐藏。
            return true;
        }
        !hidden.contains(&s.id)
    });
    resp.total_count = resp.sessions.len();
    resp.waiting_count = resp
        .sessions
        .iter()
        .filter(|s| matches!(s.status, crate::session::SessionStatus::Waiting))
        .count();
    resp
}

/// GET /m/api/v1/sessions：走看板注入源，一次性取得行、冻结创建身份和版本；
/// 生产源从同一已发布 `Arc<Snapshot>` 取出，测试源缺失时 fail-closed。
/// `SessionsResponse` 已 camelCase 序列化（前端约定 totalCount）。
///
/// DSH 动作查询（T09 只读面；T18 完整远程路由的前置）：经 `RemoteState.dsh_control`
/// 读动作账本——这是 hub 在远程层的**真实消费点**（T09 验收⑤的「两边接上」）。
///
/// 语义：设备身份由 gate 保证；hub 的 `view` 再做一次归属校验（别人的动作按
/// 「不存在」回答）。未装配（disabled hub）→ 501，不冒充支持。
pub async fn dsh_action(
    State(st): State<Arc<RemoteState>>,
    axum::extract::Path(action_id): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    let Some(device_id) = super::gate::extract_device(&headers) else {
        return json_no_store(
            StatusCode::FORBIDDEN,
            serde_json::json!({"error": "device_unpaired"}),
        );
    };
    let device = crate::services::dsh_control::model::DeviceContext {
        device_id: device_id.clone(),
        device_name: device_id,
    };
    let hub = Arc::clone(&st.dsh_control);
    match hub.action(&device, &action_id).await {
        Ok(view) => json_no_store(
            StatusCode::OK,
            serde_json::to_value(view).unwrap_or(serde_json::Value::Null),
        ),
        Err(e) if e.code == crate::services::dsh_control::error::codes::UNSUPPORTED => {
            json_no_store(
                StatusCode::NOT_IMPLEMENTED,
                serde_json::json!({"error": "dsh_control_unwired"}),
            )
        }
        Err(e) => json_no_store(
            StatusCode::NOT_FOUND,
            serde_json::json!({"error": e.code, "reasonCode": e.detail}),
        ),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DshTurnTarget {
    instance_id: String,
    session_id: String,
}

pub async fn dsh_current_turn(
    State(st): State<Arc<RemoteState>>,
    Query(target): Query<DshTurnTarget>,
) -> Response {
    let hub = Arc::clone(&st.dsh_control);
    match tokio::task::spawn_blocking(move || {
        hub.check_switch_gate(&target.instance_id)?;
        let owned = hub.resolve_owned_session(&target.instance_id, &target.session_id)?;
        let root = hub.resolve_readonly_root(&target.instance_id, &target.session_id)?;
        super::content::dsh_open_turn(&root, &target.session_id)
            .map(|turn| turn.map(|turn| format!("{}:{turn}", owned.epoch)))
            .map_err(|_| {
                crate::services::dsh_control::error::DshError::new(
                    crate::services::dsh_control::error::codes::ACTION_STATE_CONFLICT,
                    "dsh turn unavailable",
                )
            })
    })
    .await
    {
        Ok(Ok(turn)) => json_no_store(StatusCode::OK, serde_json::json!({"turn": turn})),
        Ok(Err(error)) => dsh_turn_error_response(error),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DshStopRequest {
    instance_id: String,
    session_id: String,
    action_id: String,
    turn: String,
}

pub async fn dsh_stop_current(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Json(req): Json<DshStopRequest>,
) -> Response {
    let Some((device_id, device_name)) = device_identity(&st, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let device = crate::services::dsh_control::model::DeviceContext {
        device_name,
        device_id,
    };
    match st
        .dsh_control
        .stop_current_turn(
            device,
            req.instance_id,
            req.session_id,
            req.action_id,
            req.turn,
        )
        .await
    {
        Ok(view) => json_no_store(StatusCode::OK, serde_json::json!(view)),
        Err(error) => dsh_turn_error_response(error),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DshSettingsQuery {
    instance_id: String,
    session_id: String,
    #[serde(default)]
    catalogs: bool,
}

pub async fn dsh_session_settings(
    State(st): State<Arc<RemoteState>>,
    Query(query): Query<DshSettingsQuery>,
) -> Response {
    let target = crate::services::dsh_control::session_settings::SettingsTarget {
        instance_id: query.instance_id,
        session_id: query.session_id,
    };
    match st
        .dsh_control
        .dsh_session_settings(target, query.catalogs)
        .await
    {
        Ok(settings) => json_no_store(StatusCode::OK, serde_json::json!(settings)),
        Err(error) => dsh_turn_error_response(error),
    }
}

pub async fn dsh_change_session_settings(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Json(req): Json<crate::services::dsh_control::session_settings::ChangeRequest>,
) -> Response {
    let Some((device_id, device_name)) = device_identity(&st, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let device = crate::services::dsh_control::model::DeviceContext {
        device_id,
        device_name,
    };
    match st
        .dsh_control
        .change_dsh_session_settings(device, st.store.clone(), req)
        .await
    {
        Ok(receipt) => json_no_store(StatusCode::OK, serde_json::json!(receipt)),
        Err(error) => dsh_turn_error_response(error),
    }
}

fn dsh_turn_error_response(mut error: crate::services::dsh_control::error::DshError) -> Response {
    error.detail = error.code.to_owned();
    dsh_error_response(error)
}

/// 扫描必须在 `spawn_blocking` 里跑：生产源是**同步阻塞**调用
/// （读快照通常即时；冷启动无成功快照时等待首扫发布：sysinfo 全进程刷新 + 各工具会话解析，
/// 可达数秒），直接放在 async handler 里会周期性堵死 tokio worker——移动端 3s 轮询下
/// 即为持续拖垮（桌面侧同一函数已按此包，实机教训见 `commands/session.rs` 的
/// `get_all_sessions`）。
/// T03：GET /m/api/v1/dsh/questions — 当前可作答的 DSH 题组（只读）。
///
/// 需已配对设备（gate 已在子路由层整体覆盖，这里再取 device 用于归属上下文）。
/// 查询按 `instanceId + sessionId` 核验归属后读官方投影；投影不可读 → 返回
/// `groups: []` 且 `verified: false`，前端据此回退只读卡（不冒充可作答）。
pub async fn dsh_questions(
    State(st): State<Arc<RemoteState>>,
    Query(params): Query<HashMap<String, String>>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    let Some(device_id) = super::gate::extract_device(&headers) else {
        return json_no_store(
            StatusCode::FORBIDDEN,
            serde_json::json!({"error": "device_unpaired"}),
        );
    };
    let (instance_id, session_id) = match dsh_question_target(&params) {
        Ok(target) => target,
        Err(response) => return response,
    };
    let hub = Arc::clone(&st.dsh_control);
    match hub.read_question_snapshot(instance_id, session_id).await {
        // 读取成功：verified=true 表示这份结论来自**已核验投影**（groups 可空 = 确证无题组）。
        Ok(snapshot) => json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "verified": true,
                "device": device_id,
                "snapshot": snapshot,
            }),
        ),
        // 读取本身失败：**区别于「没有题组」**——用 503 让前端保留上一份快照并显示
        // 可诊断状态，而不是卸载卡片（否则一次槽位占用就让卡片闪一下消失）。
        Err(e) => {
            let mut response = dsh_error_response(e);
            if response.status() == StatusCode::INTERNAL_SERVER_ERROR
                || response.status() == StatusCode::CONFLICT
            {
                *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
            }
            response
        }
    }
}

#[allow(clippy::result_large_err)]
fn dsh_question_target(params: &HashMap<String, String>) -> Result<(&str, &str), Response> {
    let required = |key, error| {
        params
            .get(key)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                json_no_store(StatusCode::BAD_REQUEST, serde_json::json!({"error": error}))
            })
    };
    Ok((
        required("instanceId", "instanceId_required")?,
        required("sessionId", "sessionId_required")?,
    ))
}

/// T03：POST /m/api/v1/dsh/questions/answer — 提交一整组答案。
///
/// 请求体见 [`crate::services::dsh_control::questions::DshQuestionAnswerRequest`]。
/// 一次请求 = 一个原生整组动作，不进普通消息队列；同 actionId 幂等，异载荷冲突。
pub async fn dsh_question_answer(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    axum::Json(request): axum::Json<
        crate::services::dsh_control::questions::DshQuestionAnswerRequest,
    >,
) -> axum::response::Response {
    let Some(device_id) = super::gate::extract_device(&headers) else {
        return json_no_store(
            StatusCode::FORBIDDEN,
            serde_json::json!({"error": "device_unpaired"}),
        );
    };
    if request.action_id.trim().is_empty() {
        return json_no_store(
            StatusCode::BAD_REQUEST,
            serde_json::json!({"error": "action_id_required"}),
        );
    }
    let device = crate::services::dsh_control::model::DeviceContext {
        device_id: device_id.clone(),
        device_name: device_id,
    };
    let hub = Arc::clone(&st.dsh_control);
    match hub.dispatch_question_answer(&device, &request).await {
        Ok(outcome) => json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "hostAccepted": outcome.host_accepted,
                "action": outcome.view,
            }),
        ),
        Err(e) => dsh_error_response(e),
    }
}

/// T-live：GET /m/api/v1/dsh/questions/live — **实时**待答列表。
///
/// 与 `GET /dsh/questions`（投影 `continued` 补答）是**两条不同通道**，别混用：
/// 本端点读的是 `user-questions/request` waterfall 推送来的待答项（回合仍在跑、
/// `ask_user_question` 尚未返回），投影路径看不到这类提问。详见
/// [`crate::services::dsh_control::question_events`] 模块文档。
///
/// 需已配对设备（子路由层 gate 已整体覆盖；这里再取 device 便于归属上下文）。
/// 归属核验失败 → 403/409（`resolve_owned_session` 的错误码原样映射）；
/// 成功 → `{verified:true, instanceId, sessionId, pending:[{eventId,questions,…}]}`
/// （`pending` 为空 = 已核验且当前没有实时待答）。
pub async fn dsh_live_questions(
    State(st): State<Arc<RemoteState>>,
    Query(params): Query<HashMap<String, String>>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    let Some(_device_id) = super::gate::extract_device(&headers) else {
        return json_no_store(
            StatusCode::FORBIDDEN,
            serde_json::json!({"error": "device_unpaired"}),
        );
    };
    let (instance_id, session_id) = match dsh_question_target(&params) {
        Ok(target) => target,
        Err(response) => return response,
    };
    let hub = Arc::clone(&st.dsh_control);
    match hub.live_questions(instance_id, session_id).await {
        // 成功：`live` 与 `pending` 来自**同一次**状态快照（P2-1），不会混代次。
        // `live` 区分「确证没有实时待答」（live:true + pending 空）与「实时通道
        // 尚未就绪」（live:false）——前端不得把后者当成「用户没在等」。
        Ok(snapshot) => json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "verified": true,
                "instanceId": instance_id,
                "sessionId": session_id,
                "live": snapshot.live,
                "generation": snapshot.generation,
                "pending": snapshot.pending,
            }),
        ),
        // 归属/装配失败：与投影端点同口径（失败 ≠ 没有待答，故不返回空数组冒充）。
        Err(e) => {
            let mut response = dsh_error_response(e);
            if response.status() == StatusCode::INTERNAL_SERVER_ERROR {
                *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
            }
            response
        }
    }
}

/// T-live：POST /m/api/v1/dsh/questions/live/answer — 实时待答回执。
///
/// 请求体：`{instanceId, sessionId, eventId, answers:[{id,selected[],custom?}]}`。
/// 回执经 `$events/result` 发宿主（必须与开流同一个 PeerChannel）。
///
/// **成功语义（P1-4，别误读）**：`{"receiptAccepted":true,"receiptOnly":true}` 只表示
/// **宿主接受了这次回执 RPC**——它**不证明答案已生效**。答案是否落到会话上只能从
/// 投影/消息流观测（live 路径本来就不写动作账本）。前端最多显示「已提交」。
///
/// 失败码：`eventId` 已答/不在待答集/正在提交 → 409；带 `intent` 的动作确认类
/// → 403（`DSH_CAPABILITY_DENIED`）；归属不符 → 403；写门/开关关闭 → 403；
/// 未装配 → 501；送达未知 → 500（`DSH_WRITE_TIMEOUT`，可安全重试）。
///
/// **与 `/dsh/questions/answer` 的区别**：那是投影 `continued` 补答
/// （`userQuestions/answer` + `actionId` 账本），这是实时 waterfall 回执
/// （`eventId` 幂等）。前端按收到的待答项来源选端点。
pub async fn dsh_live_question_answer(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    axum::Json(request): axum::Json<
        crate::services::dsh_control::question_events::DshLiveQuestionAnswerRequest,
    >,
) -> axum::response::Response {
    let Some(device_id) = super::gate::extract_device(&headers) else {
        return json_no_store(
            StatusCode::FORBIDDEN,
            serde_json::json!({"error": "device_unpaired"}),
        );
    };
    if request.event_id.trim().is_empty() {
        return json_no_store(
            StatusCode::BAD_REQUEST,
            serde_json::json!({"error": "event_id_required"}),
        );
    }
    let device = crate::services::dsh_control::model::DeviceContext {
        device_id: device_id.clone(),
        device_name: device_id,
    };
    let hub = Arc::clone(&st.dsh_control);
    match hub
        .answer_live_question(
            &device,
            &request.instance_id,
            &request.session_id,
            &request.event_id,
            &request.answers,
        )
        .await
    {
        Ok(outcome) => json_no_store(
            StatusCode::OK,
            serde_json::json!({
                // P1-4：`hostAccepted` 只曾表示「回执 RPC 被接受」，容易误读成
                // 「答案已生效」。新字段语义精确；`hostAccepted` 保留为同值别名，
                // 兼容既有读取点（前端切换后再删）。
                "receiptAccepted": outcome.receipt_accepted,
                "receiptOnly": true,
                "hostAccepted": outcome.receipt_accepted,
            }),
        ),
        Err(e) => dsh_error_response(e),
    }
}

/// DSH 错误 → HTTP（P2-4：归属不符/实例切换映射到 403/409，而不是落到 500）。
///
/// | 错误 | 状态 | 语义 |
/// | --- | --- | --- |
/// | `DSH_UNSUPPORTED` | 501 | 未装配 |
/// | 动作冲突/载荷非法 | 409 | 可重读后重试 |
/// | `DSH_INSTANCE_SWITCHED` | 409 | 选中的实例变了（客户端应刷新实例列表） |
/// | 未找到 | 404 | 目标不存在 |
/// | `DSH_ACTION_WRITE_GATED` / 开关关闭 | 403 | 边界拒绝 |
/// | `DSH_CAPABILITY_DENIED` | 403 | 能力门拒绝（含 intent 动作确认类） |
/// | `DSH_SESSION_OWNERSHIP_UNPROVEN` | 403 | 归属不可证 |
/// | `DSH_PEER_*` / `DSH_SEND_*` | 403 | 凭据/通道层拒绝 |
/// | 其余 | 500 | 真实内部错误 |
fn dsh_error_response(
    e: crate::services::dsh_control::error::DshError,
) -> axum::response::Response {
    use crate::services::dsh_control::error::codes;
    let status = match e.code {
        codes::UNSUPPORTED => StatusCode::NOT_IMPLEMENTED,
        codes::ACTION_STATE_CONFLICT
        | codes::ACTION_ID_CONFLICT
        | codes::ACTION_INVALID
        | codes::INSTANCE_SWITCHED => StatusCode::CONFLICT,
        codes::ACTION_NOT_FOUND => StatusCode::NOT_FOUND,
        codes::ACTION_WRITE_GATED
        | codes::SWITCH_OFF
        | codes::SWITCH_ACTIVE
        | codes::SWITCH_REVOKE_PENDING
        | codes::CAPABILITY_DENIED
        | codes::SESSION_OWNERSHIP_UNPROVEN
        | codes::PEER_UNAUTHORIZED
        | codes::PEER_CONFLICT
        | codes::PEER_REVOKED
        | codes::SEND_NOT_AUTHORIZED
        | codes::SEND_RECONNECTING => StatusCode::FORBIDDEN,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    json_no_store(
        status,
        serde_json::json!({"error": e.code, "reasonCode": e.detail}),
    )
}

pub async fn sessions(State(st): State<Arc<RemoteState>>) -> impl IntoResponse {
    // 闭包捕获 state 的 Arc（Send + Sync + 'static）：在阻塞线程池内读取快照或
    // 调用注入源，避免同步扫描与身份采集进入 async worker。
    let st = st.clone();
    let response = tokio::task::spawn_blocking(move || {
        // GET 与 SSE 共用同一注入源；缺失时明确失败，绝不回落日常扫描。
        let snapshot = (st.board_snapshot_source.as_ref().ok_or(())?)();
        #[cfg(windows)]
        // 身份只来自这份 payload 自己的冻结证据，不事后按当前 pid 重查。
        let (resp, window_keys, row_creations, synthesized) = {
            // 先过滤扫描行，再追加逐窗卡：原生卡不受裸 SID 软归档影响。
            let filtered = apply_board_hidden(
                &st,
                snapshot.data,
                &snapshot.window_creations,
                &HashMap::new(),
            );
            windows_mobile_snapshot(&st, filtered, &snapshot.window_creations)
        };
        #[cfg(not(windows))]
        let (resp, _snapshot_version, _window_creations) =
            (snapshot.data, snapshot.version, snapshot.window_creations);
        #[cfg(not(windows))]
        let resp = apply_board_hidden(&st, resp);
        // C7：配对不确定打标（spec §5）——进程缝与快照同段取得（生产同为 sysinfo
        // 同步重活）；打标在 Value 层做，Session 结构体与其构造点零改动
        let ambiguous = pairing_ambiguous_set(&st);
        let mut value = tag_pairing_ambiguous(resp, &ambiguous);
        value["version"] = serde_json::json!(snapshot.version);
        value["bootId"] = serde_json::json!(super::boot_id());
        #[cfg(windows)]
        let value = {
            let tagged =
                tag_windows_window_identities(value, &window_keys, &row_creations, &synthesized);
            if tagged.is_ok() {
                st.opencode_native
                    .mark_windows_seen(synthesized.published, &synthesized.protected);
            }
            tagged
        };
        #[cfg(not(windows))]
        let value = Ok::<_, ()>(value);
        value
    })
    .await
    .unwrap_or_else(|e| {
        // 任务失败不代表权威空看板，保留客户端已有快照并允许重试。
        log::error!("远程会话扫描任务异常: {e}");
        Err(())
    });
    match response {
        Ok(response) => (
            [(axum::http::header::CACHE_CONTROL, "no-store")],
            Json(response),
        )
            .into_response(),
        Err(()) => json_no_store(
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({"error": "board_snapshot_unavailable", "retryable": true}),
        ),
    }
}

/// 空快照 JSON（与 SessionsResponse camelCase 序列化同形）：快照序列化理论不可达失败
/// （C 风格字段无 map 键/浮点 NaN）时的防御性降级——前端拿到合法空载荷而非空串
/// （空串会让 JSON.parse 抛错、看板卡死）
const EMPTY_SESSIONS_JSON: &str = r#"{"sessions":[],"totalCount":0,"waitingCount":0}"#;

/// 空快照 Value（C7 打标路径的防御性降级）：与 [`EMPTY_SESSIONS_JSON`] 同形——
/// 前端拿到合法空载荷而非空串/Null（JSON.parse 不抛错、看板不卡死）
fn empty_sessions_value() -> serde_json::Value {
    serde_json::json!({ "sessions": [], "totalCount": 0, "waitingCount": 0 })
}

/// SSE 首帧构造**单点**（handler 与测试共用，故虽名 `_for_test` 并非测试专用）：
/// 快照 → Value 并附加 `version`（扫描总线发布版本）。**客户端据此做快照对账/纠偏**——
/// 重连后拿 version 与本地已知版本比对，识别「首帧是否比本地记忆更新」。
/// 序列化理论不可达失败（C 风格字段无 map 键/浮点 NaN）→ 空快照 Value 兜底。
pub(crate) fn snapshot_frame_for_test(
    resp: crate::session::SessionsResponse,
    version: u64,
) -> serde_json::Value {
    let mut v = serde_json::to_value(resp).unwrap_or_else(|e| {
        log::warn!("SSE 快照序列化失败，降级为空快照: {e}");
        empty_sessions_value()
    });
    if let Some(obj) = v.as_object_mut() {
        obj.insert("version".into(), serde_json::json!(version));
    }
    v
}

/// C7 配对键归一（与桌面跳转门 require_evidence 同判据）：工具小写；项目先走
/// `normalize_cwd_for_match` 同域归一（尾分隔符/反斜杠/Windows 大小写），再整体
/// 小写以对齐桌面门的 `to_lowercase` 口径（Unix 大小写敏感差异在此抹平）。
/// 会话侧取 `Session.project_name`（与进程侧 cwd file_name 同源：均为目录名）。
fn pairing_key(tool: &str, project: &str) -> (String, String) {
    (
        tool.to_lowercase(),
        crate::monitor::cwd::normalize_cwd_for_match(project).to_lowercase(),
    )
}

/// C7 配对不确定集合（spec §5）：缝取运行进程 (工具, 项目) 表 → 按 [`pairing_key`]
/// 归一计数 → 出现 **≥2** 的键入集合。端点只做集合查询（/sessions 逐会话打标、
/// session-send 回执提示）；「≥2 运行进程」是发现层配对启发式（kimi wire mtime /
/// opencode time_updated）可能交叉的实证判据（桌面跳转域 issue #48 系）。
fn pairing_ambiguous_set(st: &Arc<RemoteState>) -> HashSet<(String, String)> {
    let mut counts: HashMap<(String, String), usize> = HashMap::new();
    for (tool, project) in (st.pairing_counter)() {
        *counts.entry(pairing_key(&tool, &project)).or_insert(0) += 1;
    }
    counts
        .into_iter()
        .filter(|(_, n)| *n >= 2)
        .map(|(k, _)| k)
        .collect()
}

/// C7：/sessions 响应打标——序列化成 `serde_json::Value` 后逐会话附加
/// `pairingAmbiguous`（**恒在场** true/false）。为什么恒在场而非仅 true 时附加：
/// 移动端「缺省 = false」语义下两者等价，但恒在场让「单会话 → false」可判、
/// 消费方无需区分字段缺失与 false（C7 自裁决登记）。Session 结构体与其构造点
/// 零改动（计划红线），打标只在此 Value 层。
fn tag_pairing_ambiguous(
    resp: crate::session::SessionsResponse,
    ambiguous: &HashSet<(String, String)>,
) -> serde_json::Value {
    let mut v = serde_json::to_value(&resp).unwrap_or_else(|e| {
        // 理论不可达（字段无 map 键/浮点 NaN）；防御性降级为空快照（同形 EMPTY_SESSIONS_JSON）
        log::warn!("会话快照序列化失败，降级为空快照: {e}");
        empty_sessions_value()
    });
    if let Some(sessions) = v.get_mut("sessions").and_then(|s| s.as_array_mut()) {
        for s in sessions {
            let key = pairing_key(
                s.get("agentType")
                    .and_then(|x| x.as_str())
                    .unwrap_or_default(),
                s.get("projectName")
                    .and_then(|x| x.as_str())
                    .unwrap_or_default(),
            );
            if let Some(obj) = s.as_object_mut() {
                obj.insert(
                    "pairingAmbiguous".to_string(),
                    serde_json::Value::Bool(ambiguous.contains(&key)),
                );
            }
        }
    }
    v
}

#[cfg(windows)]
type WindowsWindowOwners = std::collections::HashMap<(String, u32), Vec<u64>>;

/// 冻结身份是否属于某个原生窗口代际。只比较事件/行自带创建时刻与 fresh/seen，
/// 绝不按 pid 重查当前进程——pid 复用时那会把旧数据补成新代际。
#[cfg(windows)]
fn windows_owner_contains(
    owners: &WindowsWindowOwners,
    key: &(String, u32),
    creation: u64,
) -> bool {
    owners
        .get(key)
        .is_some_and(|creations| creations.contains(&creation))
}

/// 跃迁分流：只有「与某个原生窗口同一进程代际」的会话才抑制裸 SID 跃迁。
///
/// 同 SID 的新终端（不同 pid，或 pid 复用但创建时刻不同）属于新的进程代际，必须
/// 照常下发跃迁；不能只按 SID 记「见过」。
#[cfg(windows)]
fn should_suppress_windows_transition(
    session_id: &str,
    event_pid: u32,
    event_creation: Option<u64>,
    fresh: &WindowsWindowOwners,
    seen: &WindowsWindowOwners,
) -> bool {
    // 无法确认归属的 OpenCode 跃迁不得下发；Some 也必须命中冻结的窗口代际。
    let Some(creation) = event_creation else {
        return true;
    };
    let key = (session_id.to_string(), event_pid);
    windows_owner_contains(fresh, &key, creation) || windows_owner_contains(seen, &key, creation)
}

/// 该扫描行是否属于「已被原生窗口覆盖」的同一进程代际。
///
/// 判据是 (session, pid, 进程启动时刻)：只比 SID 会误伤同 SID 的新终端，只比 pid
/// 会误伤 pid 复用。fresh（当前观察）与 seen（曾发出过带身份卡）都要按代际比对。
#[cfg(windows)]
fn row_is_native_generation(
    session: &crate::session::Session,
    session_creation: Option<u64>,
    fresh: &WindowsWindowOwners,
    seen: &WindowsWindowOwners,
) -> bool {
    let Some(creation) = session_creation else {
        // 没有行自带身份的旧载荷不可猜；保留裸行，避免按 pid 重查造成串代。
        return false;
    };
    let key = (session.id.clone(), session.pid);
    windows_owner_contains(fresh, &key, creation) || windows_owner_contains(seen, &key, creation)
}

/// 看板行分流：原生窗口已覆盖的**同一进程代际**才替换；同 SID 的新终端、pid 复用
/// 的新进程、以及从未有窗口证据的 B2 入口都必须保留。
#[cfg(windows)]
fn retain_b2_board_rows(
    sessions: &mut Vec<crate::session::Session>,
    row_creations: &HashMap<u32, u64>,
    fresh: &WindowsWindowOwners,
    seen: &WindowsWindowOwners,
) {
    use crate::session::AgentType;
    sessions.retain(|old| {
        old.agent_type != AgentType::OpenCode
            || !row_is_native_generation(old, row_creations.get(&old.pid).copied(), fresh, seen)
    });
}

#[cfg(windows)]
fn windows_observed_card(
    window: &crate::monitor::opencode_observation::WindowsOpened,
    metadata: Option<&WindowsBoundDisplayMetadata>,
) -> Option<crate::session::Session> {
    use crate::session::{AgentType, ProcessForm, Session, SessionStatus};
    let directory = window.directory.as_deref().unwrap_or_default();
    let path = std::path::Path::new(directory);
    if !directory.is_empty() && !path.is_absolute() {
        return None;
    }
    // 展示字段只来自已发布并再次核验的同窗元数据；缺失即未知，绝不读默认库/扫描行。
    let verified_location = metadata
        .map(|metadata| metadata.location.trim())
        .filter(|location| !location.is_empty());
    let project_name = verified_location
        .map(|location| {
            let path = std::path::Path::new(location);
            path.file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_else(|| {
            path.file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned()
        });
    let title = metadata
        .and_then(|metadata| metadata.title.clone())
        .filter(|title| !title.trim().is_empty());
    let last_message = metadata
        .and_then(|metadata| metadata.last_message.clone())
        .filter(|message| !message.trim().is_empty());
    let last_message_role = metadata
        .and_then(|metadata| metadata.last_message_role.clone())
        .filter(|role| !role.trim().is_empty());
    let runtime_state = metadata.map(|metadata| metadata.runtime_state.as_str());
    // 原生 runtime_state：仅 `running` 显示进行中；`idle` / `idle:*` 与 unknown/其它
    // 一律保持 Idle 占位（「回合状态是否已知」由独立的 runtimeStateKnown 下发，
    // 前端不得用活动时间反推）。
    let status = if matches!(runtime_state, Some("running")) {
        SessionStatus::Processing
    } else {
        SessionStatus::Idle
    };
    // 更新时间是展示事实，不是回合状态权威：runtime_state=unknown 时也照常回填，
    // 让卡片显示「多久前有活动」；状态未知由 runtimeStateKnown=false 单独表达。
    let last_activity_at = metadata
        .and_then(|metadata| metadata.last_activity_at.clone())
        .unwrap_or_default();
    Some(Session {
        id: window.session_id.clone(),
        agent_type: AgentType::OpenCode,
        project_name,
        project_path: directory.to_owned(),
        title,
        git_branch: None,
        github_url: None,
        // 未取得同窗元数据的窗口仍保持占位状态，不得复制默认数据库的状态或摘要。
        status,
        last_message,
        last_message_role,
        last_message_subagent_report: false,
        flap_from_subagent_activity: false,
        last_activity_at,
        pid: window.pid,
        cpu_usage: 0.0,
        active_subagent_count: 0,
        form: ProcessForm::Cli,
        jump_supported: false,
        unread: false,
        unread_turned_green_at_ms: None,
        dsh_instance_id: None,
        dsh_subagent: None,
    })
}

#[cfg(windows)]
type WindowsWindowKeys = HashMap<(String, u32), (String, u64)>;

#[cfg(windows)]
#[derive(Default)]
struct WindowsSynthesizedRows {
    total: usize,
    rows: HashMap<usize, (String, u32, String, u64)>,
    /// 合成卡是否拿到可信的原生 `runtime_state`（unknown/缺席=false）。
    /// 前端用显式布尔判断「回合状态是否已知」，不再按活动时间反推。
    runtime_known: HashMap<usize, bool>,
    published: Vec<((String, u32), u64)>,
    protected: Vec<(String, u32)>,
}

#[cfg(windows)]
fn windows_mobile_snapshot(
    st: &Arc<RemoteState>,
    mut resp: crate::session::SessionsResponse,
    // 发布该份 `resp` 时冻结的 pid→创建时刻。必须与 `resp` 同源：
    // 这里绝不按当前 pid 重查，否则 pid 复用会把新进程身份补到旧行上。
    frozen_creations: &HashMap<u32, u64>,
) -> (
    crate::session::SessionsResponse,
    WindowsWindowKeys,
    HashMap<u32, u64>,
    WindowsSynthesizedRows,
) {
    use crate::session::SessionStatus;
    let windows = st.opencode_native.windows_opened_sessions(None);
    // Task 6：冷缓存首次出卡前，对「无缓存且未在飞」的窗口做一次**整次请求单一
    // 绝对 300ms 截止**的预拉等待（详见
    // `windows_wait_for_cold_display_prefetch`）——快速命中时本次快照即带原生
    // 标题/回合状态；超时/失败按已有缓存（无缓存即未知）出卡，不挂起不报错。
    // 已缓存或仅定时复核到期的窗口不进入等待，正常快照路径零额外开销。本函数在
    // spawn_blocking 阻塞线程上执行，故用同步有界轮询版（不是 async 等待）。
    st.opencode_native
        .windows_wait_for_cold_display_prefetch(&windows);
    // WindowsOpened 已在观察产生时冻结 FILETIME；此处不再按 pid 重查进程身份。
    let fresh: WindowsWindowOwners = windows
        .iter()
        .map(|window| {
            (
                (window.session_id.clone(), window.pid),
                vec![window.process_creation],
            )
        })
        .collect();
    // 扫描行的代际取**行产生时冻结、随快照发布**的那份（与 resp 同源）；不在此重查。
    let row_creations = frozen_creations.clone();
    let seen = st.opencode_native.windows_seen_windows();
    // 只替换「有原生窗口证据」的旧扫描行：失效窗口不得退回裸 SID；未装观察器 /
    // 原生关闭 / 新开终端的既有 B2 入口必须原样保留。
    retain_b2_board_rows(&mut resp.sessions, &row_creations, &fresh, &seen);
    let mut keys = HashMap::new();
    let mut synthesized = HashMap::new();
    let mut runtime_known = HashMap::new();
    let mut protected = Vec::with_capacity(windows.len());
    let mut published = Vec::with_capacity(windows.len());
    for window in &windows {
        // 窗口代际不证明默认数据库归属；展示字段只取已发布并复核的同窗快照，
        // 缺失时保持未知。
        let metadata = st.opencode_native.windows_bound_display_metadata(window);
        // `runtime_state` 只有 running/idle/idle:* 才算已知；unknown/缺席保持未知，
        // 与「有没有标题/活动时间」完全解耦。
        let known = metadata.as_ref().is_some_and(|metadata| {
            !metadata.runtime_state.trim().is_empty() && metadata.runtime_state != "unknown"
        });
        if let Some(card) = windows_observed_card(window, metadata.as_ref()) {
            protected.push((window.session_id.clone(), window.pid));
            published.push((
                (window.session_id.clone(), window.pid),
                window.process_creation,
            ));
            keys.insert(
                (window.session_id.clone(), window.pid),
                (window.identity.clone(), window.process_creation),
            );
            runtime_known.insert(resp.sessions.len(), known);
            synthesized.insert(
                resp.sessions.len(),
                (
                    window.session_id.clone(),
                    window.pid,
                    window.identity.clone(),
                    window.process_creation,
                ),
            );
            resp.sessions.push(card);
        }
    }
    // 冷启动预拉：对仍无缓存的新窗口排队一次轻量原生读取（非阻塞、同窗键去重）；
    // 本次响应先按已有缓存出卡，下一拍看板即拿到原生标题。
    st.opencode_native
        .windows_schedule_display_prefetch(&windows);
    // 保护集严格 = 当前 fresh 观察键 ∪ 最近一次快照实际返回的逐窗卡键。
    // 本次无窗口时列表为空，不会把历史 SID 误当作 fresh。
    protected.extend(fresh.keys().cloned());
    protected.sort();
    protected.dedup();
    // 仅在序列化与来源核验成功后登记本次发布。
    resp.total_count = resp.sessions.len();
    resp.waiting_count = resp
        .sessions
        .iter()
        .filter(|s| s.status == SessionStatus::Waiting)
        .count();
    let synthesized = WindowsSynthesizedRows {
        total: resp.sessions.len(),
        rows: synthesized,
        runtime_known,
        published,
        protected,
    };
    (resp, keys, row_creations, synthesized)
}

#[cfg(windows)]
fn tag_windows_window_identities(
    mut snapshot: serde_json::Value,
    _keys: &WindowsWindowKeys,
    row_creations: &HashMap<u32, u64>,
    synthesized: &WindowsSynthesizedRows,
) -> Result<serde_json::Value, ()> {
    let Some(sessions) = snapshot
        .get_mut("sessions")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return Err(());
    };
    // 来源记录错位时不能把合成卡降级成裸 SID 卡；返回空快照等待重读。
    let aligned = synthesized.total == sessions.len()
        && synthesized
            .rows
            .iter()
            .all(|(index, (id, pid, _, creation))| {
                sessions.get(*index).is_some_and(|session| {
                    session.get("agentType").and_then(serde_json::Value::as_str) == Some("opencode")
                        && session.get("id").and_then(serde_json::Value::as_str)
                            == Some(id.as_str())
                        && session.get("pid").and_then(serde_json::Value::as_u64)
                            == Some(u64::from(*pid))
                        && session
                            .get("windowCreation")
                            .and_then(serde_json::Value::as_u64)
                            .is_none_or(|value| value == *creation)
                })
            });
    if !aligned {
        return Err(());
    }
    for (index, session) in sessions.iter_mut().enumerate() {
        if session.get("agentType").and_then(serde_json::Value::as_str) != Some("opencode") {
            continue;
        }
        let Some(id) = session.get("id").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Some(pid) = session
            .get("pid")
            .and_then(serde_json::Value::as_u64)
            .and_then(|pid| u32::try_from(pid).ok())
        else {
            continue;
        };
        if let Some((_, _, identity, creation)) =
            synthesized.rows.get(&index).filter(|_| aligned).filter(
                |(source_id, source_pid, _, creation)| {
                    source_id == id
                        && *source_pid == pid
                        && session
                            .get("windowCreation")
                            .and_then(serde_json::Value::as_u64)
                            .is_none_or(|existing| existing == *creation)
                },
            )
        {
            session["windowIdentity"] = serde_json::Value::String(identity.clone());
            session["windowCreation"] = serde_json::json!(creation);
            session["windowCreationKey"] = serde_json::Value::String(creation.to_string());
            // 回合状态是否已知：显式布尔（unknown/缺席 = false），前端不得再用
            // lastActivityAt 是否为空来反推。
            if let Some(known) = synthesized.runtime_known.get(&index) {
                session["runtimeStateKnown"] = serde_json::Value::Bool(*known);
            }
        } else {
            if let Some(creation) = row_creations.get(&pid) {
                session["windowCreation"] = serde_json::json!(creation);
                session["windowCreationKey"] = serde_json::Value::String(creation.to_string());
            } else if let Some(object) = session.as_object_mut() {
                object.remove("windowCreation");
                object.remove("windowCreationKey");
            }
            if let Some(object) = session.as_object_mut() {
                object.remove("windowIdentity");
            }
        }
    }
    Ok(snapshot)
}

/// GET /m/api/v1/events（M3 Task 6，C1 后半）：SSE 实时通道。
/// - 首帧 = 看板注入源交付的全量会话快照，与 GET /sessions 同源且不触发补扫，
///   帧内携带 `version`（扫描总线发布版本，
///   **供客户端快照对账/纠偏**）；此后只推跃迁边沿（watcher 是唯一去重点，铁律 4——
///   本层不独立去重、来一条推一条）；
/// - gate 由 nest 内层 layer 结构性覆盖（本端点注册在 api_router 内），无需另加 middleware；
/// - 心跳用 `Sse::keep_alive(KeepAlive::default())`：axum 自带 15s 空注释帧
///   （简报的 `: ping` 等效物，无需自拼 interval 流——简报 Step 1 注释"心跳省略实现"即指此）；
/// - 断流：客户端断开 → axum drop 本流 → BroadcastStream 释放 Receiver；扫描侧已改为
///   订阅共享快照（watcher 不再自行扫描），本层只负责连接注册与清理；
/// - 吊销/停止即时断连（M4 T0a）：连接注册进 sse_registry，信号经 take_until 终止流
///
/// 旧签名包装：测试/直接调用不带 listener owner，注册走 legacy（owner=0）。
pub async fn events(st: State<Arc<RemoteState>>, headers: axum::http::HeaderMap) -> SseResponse {
    events_with_owner(st, headers, None).await
}

/// 生产路由入口：请求上下文携带 serve 时注入的原 listener owner。
pub async fn events_with_owner(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    listener_owner: Option<axum::Extension<super::server::ListenerOwner>>,
) -> SseResponse {
    // 先订阅、后取快照（顺序刻意，勿换）：subscribe 在快照计算之前，期间产生的跃迁
    // 落进 broadcast 缓冲（容量 64）并在快照帧之后依次送出；若反序，快照与订阅之间
    // 发生的跃迁会永久丢失（重连后的看板状态与真实脱节）
    let rx = st.watcher_tx.subscribe();
    // M4 T0a：gate 已过闸，此处必能取到设备 id（防御性 None 时跳过注册只服务）
    let device = super::gate::extract_device(&headers).unwrap_or_default();
    // R6：订阅之后、快照 await **之前**注册——注册守卫 Drop 即反注册：
    // ① 握手期断开（handler future 被 drop）不泄漏计数；② 快照等待期间
    // disconnect_all/吊销能关断本连接（旧实现在快照后才注册，有吊销窗口）
    let (conn_guard, mut close_rx) = super::server::register_sse_connection(
        &st.sse_registry,
        &device,
        super::server::listener_owner_of(listener_owner),
    )
    .await;
    // 注册后复验：Invalid 只关闭本流；Busy 表示本次无法证权，新的流也不得开始
    // 发送数据（不误判撤权去关闭其他在线监听）。
    if super::server::sse_device_state(st.as_ref(), &device)
        != super::server::SseDeviceState::Current
    {
        drop(conn_guard);
        let empty: SseStream = Box::pin(futures::stream::empty());
        return Sse::new(empty).keep_alive(sse::KeepAlive::default());
    }
    // 快照走 spawn_blocking：注入源可能等待首次发布，是同步阻塞调用；直接 await
    // 会堵死 tokio worker——与 sessions handler 同一先例。
    // 闭包整体 move 一份 RemoteState 的 Arc（st 之后不再使用）：取快照 **与**
    // apply_board_hidden 过滤**全部在阻塞线程池内**完成——后者经
    // database/dao/board_hidden.rs 锁全局 SQLite 互斥量，留在 async worker 上会被
    // 长事务 DB 写者阻塞（2026-10-29 线程卫生回归点）。同过 apply_board_hidden
    // （与 GET /sessions 同函数）：软归档隐藏卡片不得经 SSE snapshot 通道诈尸
    let st_snap = st.clone();
    // R9：等待快照期间同时监听吊销/停服信号——收到即以空快照帧收尾并立即结束握手，
    // 不再有「吊销要等补扫上限（≤3s）结束才生效」的窗口
    let (snapshot_json, handshake_closed) = tokio::select! {
        res = tokio::task::spawn_blocking(move || {
            let snapshot = (st_snap.board_snapshot_source.as_ref()?)();
            #[cfg(windows)]
            let (value, window_keys, row_creations, synthesized) = {
                let filtered = apply_board_hidden(&st_snap, snapshot.data, &snapshot.window_creations, &HashMap::new());
                windows_mobile_snapshot(&st_snap, filtered, &snapshot.window_creations)
            };
            #[cfg(not(windows))]
            let (value, _window_creations) = (snapshot.data, snapshot.window_creations);
            #[cfg(not(windows))]
            let value = apply_board_hidden(&st_snap, value);
            let mut frame = snapshot_frame_for_test(value, snapshot.version);
            frame["bootId"] = serde_json::json!(super::boot_id());
            #[cfg(windows)]
            let frame = {
                let tagged = tag_windows_window_identities(frame, &window_keys, &row_creations, &synthesized);
                if tagged.is_ok() {
                    st_snap.opencode_native.mark_windows_seen(synthesized.published, &synthesized.protected);
                }
                tagged.ok()
            };
            #[cfg(not(windows))]
            let frame = Some(frame);
            frame.map(|frame| serde_json::to_string(&frame).unwrap_or_else(|e| {
                log::warn!("SSE 快照序列化失败，降级为空快照: {e}");
                EMPTY_SESSIONS_JSON.to_string()
            }))
        }) => match res {
            Ok(Some(snapshot)) => (snapshot, false),
            Ok(None) => (String::new(), true),
            Err(e) => {
                log::error!("SSE 快照等待异常: {e}");
                #[cfg(windows)]
                { (String::new(), true) }
                #[cfg(not(windows))]
                { (snapshot_frame_for_test(crate::session::SessionsResponse {
                    sessions: Vec::new(), total_count: 0, waiting_count: 0,
                }, 0).to_string(), false) }
            }
        },
        _ = &mut close_rx => {
            // R9：吊销/停服在快照等待中被中断——close_rx 已完成，**不得**再交给
            // take_until 轮询（oneshot poll-after-complete 会 panic）；直接返回空流
            log::info!("SSE 快照等待期间收到吊销/停服，立即结束握手");
            (
                snapshot_frame_for_test(
                    crate::session::SessionsResponse {
                        sessions: Vec::new(),
                        total_count: 0,
                        waiting_count: 0,
                    },
                    0,
                )
                .to_string(),
                true,
            )
        }
    };
    // 水位来自将要发送的同一帧；过滤订阅后、首帧前已被快照覆盖的边沿。
    let snapshot_version = serde_json::from_str::<serde_json::Value>(&snapshot_json)
        .ok()
        .and_then(|value| value.get("version").and_then(serde_json::Value::as_u64));
    let initial = futures::stream::once(async move {
        Ok(sse::Event::default().event("snapshot").data(snapshot_json))
    });
    #[cfg(windows)]
    let st_events = st.clone();
    let transitions = BroadcastStream::new(rx).filter_map(move |msg| {
        #[cfg(windows)]
        let st_events = st_events.clone();
        async move {
            // Lagged（消费者落后超通道容量）与 Closed 均非致命：broadcast 丢最旧事件是
            // 通道语义（宁可缺边沿也不阻塞 watcher 生产端）；重连时的全量快照负责校正。
            let e = msg.ok()?;
            if e.snapshot_version
                .zip(snapshot_version)
                .is_some_and(|(event, baseline)| event <= baseline)
            {
                return None;
            }
            // 只抑制「与原生窗口同一冻结进程代际」的裸 SID 跃迁；None 无法确认
            // 归属也抑制。事件自带 windowCreation，绝不在消费时重查 pid。
            #[cfg(windows)]
            if e.agent_type == "opencode" {
                let pid = e.pid?;
                let fresh: WindowsWindowOwners = st_events
                    .opencode_native
                    .windows_opened_sessions(Some(&e.session_id))
                    .into_iter()
                    .map(|window| {
                        (
                            (window.session_id, window.pid),
                            vec![window.process_creation],
                        )
                    })
                    .collect();
                let seen = st_events.opencode_native.windows_seen_windows();
                if should_suppress_windows_transition(
                    &e.session_id,
                    pid,
                    e.window_creation,
                    &fresh,
                    &seen,
                ) {
                    return None;
                }
            }
            let encoded = serde_json::to_value(&e).and_then(|mut value| {
                if e.snapshot_version.is_some() {
                    value["bootId"] = serde_json::json!(super::boot_id());
                }
                #[cfg(windows)]
                if e.agent_type == "opencode" {
                    if let Some(creation) = e.window_creation {
                        value["windowCreationKey"] =
                            serde_json::Value::String(creation.to_string());
                    }
                }
                serde_json::to_string(&value)
            });
            match encoded {
                Ok(data) => Some(Ok(sse::Event::default().event("transition").data(data))),
                Err(err) => {
                    // 不产出空 data 帧：前端 JSON.parse("") 会抛错且该帧无信息量
                    log::warn!("跃迁事件序列化失败，丢弃该帧: {err}");
                    None
                }
            }
        }
    });
    // 正常握手：take_until 在吊销/停止信号到达或 Sender drop 时终止流；
    // 握手中途已吊销：返回空流（不轮询已完成的 close_rx）
    let inner: SseStream = if handshake_closed {
        Box::pin(futures::stream::empty())
    } else {
        Box::pin(initial.chain(transitions).take_until(close_rx))
    };
    let cleaned = CleanupStream {
        inner,
        _conn: conn_guard,
    };
    let stream: SseStream = Box::pin(cleaned);
    Sse::new(stream).keep_alive(sse::KeepAlive::default())
}

/// POST /pair/pin 请求体（M5 A3）：PIN 必填，设备名可选（缺省/空回落默认名）
#[derive(Deserialize)]
pub struct PairPinBody {
    pub pin: String,
    #[serde(default)]
    pub name: Option<String>,
}

/// via 装饰标注（Host → 通道名）：**/pair/pin 与 /channel 两条端点共用本单点**——
/// 「两处口径同款」由结构保证，不再靠注释纪律（与评审 A-I2 的分表纪律同向）。
///
/// **纯装饰、读请求头、可被伪造、允许不准**：只按域名推断，**不得用于任何安全判定**
/// （不变量 G1 推论③）；限速分桶也不得消费它——那是声明式通道表（`gate::RateBucketChannel`）
/// 的职责（评审 A-I2）。连接归属判据已随零豁免一并退役（2026-10-06 §G2）。
/// 名单哨兵 None（快照错误态 / 运行中而域名缺失）→ 保守回落 "lan"，绝不判隧道通道/本机。
/// §C1：第三路 = tailscale 机器域名（classify_via 四值：quick/named/tailscale/lan）
fn via_from_host(st: &RemoteState, host: &str) -> &'static str {
    match (st.via_hosts_source)() {
        None => "lan",
        Some((quick_hosts, named_hosts, ts_hosts)) => {
            super::gate::classify_via(host, &quick_hosts, &named_hosts, &ts_hosts)
        }
    }
}

/// POST /m/api/v1/pair/pin（M5 A3）：访问密码换设备 cookie——密码制唯一配对入口。
/// 处理序（计划 §3.1）：① 限速 check（锁内查改）→ ② PIN 源读取 → ③ 校验 →
/// ④ record_success + 设备上限门（PIN 正确**之后**判定——先验 PIN 再谈名额，不向前者
/// 泄露名额信息）→ ⑤ upsert + cookie 下发 → ⑥ 200。
/// 状态码契约（响应体 camelCase）：
/// - 锁定期内（即使 PIN 正确）→ 429 `{"retryAfter": 秒}`；
/// - PIN 未设置（KV 空）→ 401 `{"error":"pin_not_set"}`（不计失败——无密可对；
///   A5 会在开通道时自动生成，本任务只留语义）；
/// - PIN 错 / 格式非法 → 记失败 + 401 `{"error":"invalid_pin","remaining": n}`
///   （n = 5 - 已错次数；移动端展示「还可尝试 N 次」是计划内预言机披露）；
/// - 正确 → 200 `{"ok":true}` + Set-Cookie（upsert 生效 id，属性同既有 cookie 契约）。
///
/// `ConnectInfo` 的来源地址与请求头只用于**限速分桶键**与**落库来源**（§G5），
/// **不参与任何放行判定**——鉴权只认设备凭据（不变量 G1：来源地址/请求头/进程归属
/// 不得影响放行）。
pub async fn pair_pin(
    State(st): State<Arc<RemoteState>>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    headers: axum::http::HeaderMap,
    Json(req): Json<PairPinBody>,
) -> Response {
    use crate::remote::pin::RateDecision;
    // Host 取值**一次**：既供分桶键推导，也供下方 via 装饰标注消费
    // （评审 A-M2：原先函数内算了两遍，第二处遮蔽第一处）
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    // 限速分桶键（§G5）：信任边界来自 `rate_bucket_channels_source`（**限速专用**的
    // 声明式通道表，评审 A-I2——不再取展示侧的 via 名单）：只有已声明通道（Cloudflare
    // quick / named）且该通道静态声明的权威头在场才按该头分桶；未声明的通道（如
    // tailscale Funnel：无 CF 边缘，同名头可任意伪造）与一切不可证来源一律回落全局桶
    // （结构性事实见 gate::rate_bucket_key / cloudflare_rate_channels）。
    // **不是**鉴权判据——只进限速与审计。
    let channels = (st.rate_bucket_channels_source)();
    let key = super::gate::rate_bucket_key(addr.ip(), host, &headers, &channels);
    // 展示/指纹用来源（评审 A-M3）与分桶键**分开**推导：可证 → 权威头值（§G5 要求
    // 来源记录能区分公网来源）；不可证 → 真实 TCP 对端地址。**绝不落库分桶键**——
    // 它可能是内部哨兵 GLOBAL_BUCKET（含 NUL，不是来源地址）
    let origin = super::gate::display_origin(addr.ip(), host, &headers, &channels);
    // 指纹输入 = **归一化来源**（评审 B 追加项）：原始 TCP 对端——稳定、不可伪造，且与
    // §G5 改造前一致（隧道流量恒为本机对端）。**不得**用 origin（真实公网出口 IP）当指纹：
    // 同一部手机在家 WiFi / 蜂窝 / 换地方会各建一行设备记录，白占设备名额（默认上限 10）
    let origin_fingerprint = addr.ip().to_string();
    // 限速时钟走注入缝（测试可推进）；设备时间戳走真实时钟（gate 滑动 TTL 域，见 persist）
    let now = (st.now_source)();
    // ① 分来源桶过闸：锁定期内即使 PIN 正确也拒（429），不泄露任何 PIN 有效性信息。
    // decision 先绑定出锁（评审 Minor 2）：MutexGuard 临时值随 let 语句结束即释放，
    // audit 与响应构建不持限速器锁（对齐"audit 不持锁"风格）
    let decision = st.pin_limiter.lock().unwrap().check(&key, now);
    if let RateDecision::Locked { retry_after_secs } = decision {
        super::events::audit(
            "pair_pin_locked",
            &format!("bucket={key} retry_after={retry_after_secs}s"),
        );
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({ "retryAfter": retry_after_secs })),
        )
            .into_response();
    }
    // ①b 全局桶过闸：只拦"多来源一起爆破"（分布式爆破单个来源限速挡不住）。
    // 阈值 GLOBAL_MAX_FAILURES 远宽于分来源桶，且全局桶按 **FAILURE_WINDOW_MS 滑动窗口**
    // 记账：单个来源在其分来源桶锁定期内不再记账 → 每窗口最多贡献 MAX_FAILURES 次，
    // 阈值是它的 10 倍——单个捣乱者填不满它，因此伤不到别人（评审 A-I1：反向的
    // "进程生命周期单调累计"曾让单来源 10 个周期≈100 分钟锁死所有人，勿退回）。
    let g = st
        .global_pin_limiter
        .lock()
        .unwrap()
        .check(crate::remote::pin::GLOBAL_BUCKET, now);
    if let RateDecision::Locked { retry_after_secs } = g {
        super::events::audit(
            "pair_pin_locked_global",
            &format!("bucket={key} retry_after={retry_after_secs}s"),
        );
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({ "retryAfter": retry_after_secs })),
        )
            .into_response();
    }
    // ② PIN 源读取：未设置 → 401 pin_not_set，不计失败
    let Some(expected) = (st.pin_source)() else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "pin_not_set" })),
        )
            .into_response();
    };
    // ③ 校验：格式非法与比对失败同语义（同记失败——不给"格式预言机"）。
    // 比对两侧都 trim（评审 Minor 7）：与 validate_pin 的 trim 对称，防将来 KV 存入
    // 带空白值（set_pin 不再经本端点校验路径时）造成恒不等
    if !crate::remote::pin::validate_pin(&req.pin) || req.pin.trim() != expected.trim() {
        // 记失败与读剩余次数在同一锁临界区（限速器锁内查改，契约如此）
        let remaining = {
            let mut limiter = st.pin_limiter.lock().unwrap();
            limiter.record_failure(&key, now);
            limiter.remaining_attempts(&key, now)
        };
        // 全局桶同记一笔（各自阈值独立；**两桶都按滑动窗口衰减**——见
        // pin::FAILURE_WINDOW_MS，评审 A-I1：计数必须随时间漏掉，不能只进不出）
        st.global_pin_limiter
            .lock()
            .unwrap()
            .record_failure(crate::remote::pin::GLOBAL_BUCKET, now);
        super::events::audit(
            "pair_pin_wrong",
            &format!("bucket={key} remaining={remaining}"),
        );
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "invalid_pin", "remaining": remaining })),
        )
            .into_response();
    }
    // ④ PIN 正确：清零该分来源桶 → 设备上限门（沿用既有直通上限语义：403 + cap_full）
    st.pin_limiter.lock().unwrap().record_success(&key);
    let max = (st.max_devices_source)();
    let cap_full = st
        .store
        .with(|c| crate::remote::pairing::device_count(c) >= max);
    if cap_full {
        super::events::audit("pair_pin_rejected_cap", &format!("max={max}"));
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "cap_full" })),
        )
            .into_response();
    }
    // via 是**纯装饰**标注（设备花名册展示用）——判据与纪律见 [`via_from_host`]
    let via = via_from_host(&st, host);
    // 设备名：自报 trim 收敛 40 字符（与 rename_device / 审批自报名同口径），空回落默认名
    let mut name: String = req
        .name
        .unwrap_or_default()
        .trim()
        .chars()
        .take(40)
        .collect();
    if name.is_empty() {
        name = "新设备".to_string();
    }
    let ua = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let paired_at = chrono::Utc::now().timestamp_millis();
    super::events::audit("pair_pin_ok", &format!("via={via} bucket={key}"));
    // origin 只入设备指纹（ua|origin 的 upsert 去重键）与花名册展示：它是
    // `gate::display_origin` 的产物（真实来源地址，绝不含内部哨兵），不得用于任何安全
    // 判定（鉴权只认 cookie 设备 id，§G1）
    persist_and_cookie(
        &st,
        &name,
        &ua,
        &origin,
        &origin_fingerprint,
        via,
        paired_at,
    )
}

/// 配对通过的公共落库 + 下发 cookie（M5 A3 起为 /pair/pin 专用；via 为配对时刻的分类结果）。
/// cookie 下发生效 id（M5 A1 upsert 语义：命中旧行时必须下发旧行 id——若下发新生成 id，
/// 该 cookie 指向不存在的行，重连浏览器永久 403）；持久化失败不阻断配对（下次 gate 校验
/// 会失败）——回退本函数生成的 id。
/// 两个来源形参**必须分开**（评审 B 追加项）：`origin_display` 进 `origin_ip` 展示列
/// （`gate::display_origin` 的产物，可证时是权威头里的真实公网客户端 IP），
/// `origin_fingerprint` 是**归一化来源**（原始 TCP 对端 IP，稳定、不可伪造）只作指纹输入。
/// 混用会让同一浏览器换网络重配各建一行、占满设备上限。`origin_display`（展示列）
/// **不是**限速分桶键（后者可能是含 NUL 的内部哨兵）。
fn persist_and_cookie(
    st: &Arc<RemoteState>,
    name: &str,
    ua: &str,
    origin_display: &str,
    origin_fingerprint: &str,
    via: &str,
    now: i64,
) -> Response {
    // 新行 id 在本函数内生成（原在 pair_pin 内生成后透传——同一时刻、同一用途，
    // 只用于 dao 新建路径与 persist 失败时的 cookie 回落；入参因此保持 7 个以内）
    let device_id = super::random_hex_16();
    let dev = crate::remote::pairing::NewDevice {
        id: device_id.to_string(),
        name: name.to_string(),
        ua: ua.to_string(),
        origin_ip: origin_display.to_string(),
        via: via.to_string(),
        paired_at: now,
    };
    // Source/live（B2/F6.26 + M4 审查修复·round3）：正常分支严格「先票后读」——
    // ① 用与 persist 完全相同的已计算指纹（`fingerprint_for(ua, origin_fingerprint)`，
    //    **不是**原始 IP）在存储临界区内探测实际目标；② 对目标取票（失效先行）；
    // ③ 同一存储临界区 persist + 读回真实行；④ 按读回提交。探测→persist 之间的
    // 并发（指纹行被吊销/他人新建）由 persist 权威裁决：effective ≠ 目标票 id 时，
    // 本票保守 Unknown（不覆盖他人事实）并对实际 id 补一轮「票→读→提交」。
    // persist 失败/读失败 → 保守 Unknown（持久化失败不阻断配对，cookie 兜底既有）。
    let live = st.codex_control.question_skip_live();
    let fingerprint = crate::remote::pairing::fingerprint_for(ua, origin_fingerprint);
    // ① 探测实际目标（与 persist 同指纹判据）
    let target_id = st
        .store
        .with(|c| crate::remote::pairing::fingerprint_target_conn(c, fingerprint.as_str()))
        .ok()
        .flatten()
        .unwrap_or_else(|| device_id.clone());
    // ② 失效先行：对真实目标取票
    let device_update = live
        .begin_gate_change(
            crate::services::codex_question_skip::live::LiveFactKey::Device(target_id.clone()),
        )
        .ok();
    // ③ persist + 读回（同一存储临界区；票已先行）
    let (effective_id, revoked_read) = st
        .store
        .with(|c| -> Result<(String, Option<i64>), String> {
            use rusqlite::OptionalExtension;
            // 显式传指纹输入（**不是** origin_ip）：两个职责在 DAO 入口处分离
            let effective = crate::remote::pairing::persist_device_with_fingerprint(
                c,
                &dev,
                origin_fingerprint,
            )
            .unwrap_or_else(|_| device_id.to_string());
            // 三终端语言自适应（L2 / §6.4-3）：**配对完成即清零该设备的手动语言记录**——
            // 重新配对 = 回到自动跟随。upsert 命中旧行时设备 id 不变（同一浏览器不吊销
            // 直接重配复用同一身份），不清零旧记录会穿越重配幸存。只影响语言跟随，
            // 配对身份/名额语义零改动（全局约束 12）；与 persist 同一 with 闭包
            // （DeviceStore 锁不可重入，勿拆两段）
            crate::remote::language::clear_manual_language(c, &effective);
            let revoked: Option<i64> = c
                .query_row(
                    "SELECT revoked FROM remote_devices WHERE id = ?1",
                    [&effective],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            Ok((effective, revoked))
        })
        .unwrap_or_else(|_| (device_id.clone(), None));
    // ④ 提交：目标与实际身份一致 → 按读回提交；不一致（探测后并发改写）→ 本票
    // 保守 Unknown（不覆盖他人事实）并对实际 id 补一轮「票→读→提交」。
    let observed_for = |revoked: Option<i64>| {
        revoked
            .map(
                |revoked| crate::services::codex_question_skip::live::LiveFact::Device {
                    paired: true,
                    revoked: revoked != 0,
                    control_right: revoked == 0,
                },
            )
            .ok_or(crate::services::codex_question_skip::live::LiveRefusal::Unknown)
    };
    if let Some(update) = device_update {
        if target_id == effective_id {
            let _ = live.finish_gate_change(update, observed_for(revoked_read));
        } else {
            let _ = live.finish_gate_change(
                update,
                Err(crate::services::codex_question_skip::live::LiveRefusal::Unknown),
            );
            if let Ok(update2) = live.begin_gate_change(
                crate::services::codex_question_skip::live::LiveFactKey::Device(
                    effective_id.clone(),
                ),
            ) {
                use rusqlite::OptionalExtension;
                let observed = st
                    .store
                    .with(|c| -> rusqlite::Result<Option<i64>> {
                        c.query_row(
                            "SELECT revoked FROM remote_devices WHERE id = ?1",
                            [&effective_id],
                            |r| r.get(0),
                        )
                        .optional()
                    })
                    .ok()
                    .map(observed_for)
                    .unwrap_or_else(|| {
                        Err(crate::services::codex_question_skip::live::LiveRefusal::Unknown)
                    });
                let _ = live.finish_gate_change(update2, observed);
            }
        }
    }
    (
        [(
            axum::http::header::SET_COOKIE,
            crate::remote::pairing::device_cookie(&effective_id),
        )],
        Json(serde_json::json!({ "ok": true })),
    )
        .into_response()
}

/// GET /m/api/v1/host（M3 Task 1）：移动看板页头品牌行（P8a 版本 + P8b 本机名 +
/// P8d enabledTools 数据源）。gate 内自动覆盖（nest 内层 layer，无需另加 middleware）；
/// host 信息运行期不变，移动端挂载时拉一次即可，无需轮询。
/// 直调 host_source 注入缝（生产 = remote::host_info()，与 remote_status 的 host 部分同源，
/// 禁止复制聚合逻辑）——读 settings DAO 是轻量 SQLite 查询，无需 spawn_blocking
///
/// 三终端语言自适应（2026-10-22）：本端点是**已配对连接的初始化响应**，C-4 两字段
/// 随此载荷下发（**仅此一处**——未配对 / 未过闸的 403 响应为空体，天然不含两字段）：
/// - `desktopLanguage`：桌面当前语言（C-3 内存源；"zh"|"en"，未推送 = null，
///   Rust 只存不判，移动端决策链自行兜底）；
/// - `manualLanguage`：**该设备**（cookie 身份）的手动语言记录，无记录 = null。
///   下发是纯读：连接下发**绝不产生任何记账写入**（C-5：自动跟随结果绝不落账）。
pub async fn host(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let mut payload = (st.host_source)();
    if let Some(obj) = payload.as_object_mut() {
        obj.insert(
            "desktopLanguage".to_string(),
            serde_json::json!(st
                .desktop_language
                .get()
                .map(super::language::UiLanguage::as_str)),
        );
        // 设备记录按 cookie 身份读账（gate 已保证设备有效；取不到 cookie 时如实 null）
        let manual = super::gate::extract_device(&headers)
            .and_then(|device_id| {
                st.store
                    .with(|c| super::language::manual_language(c, &device_id))
            })
            .map(super::language::UiLanguage::as_str);
        obj.insert("manualLanguage".to_string(), serde_json::json!(manual));
    }
    // 门禁下的私有数据（本机名/启用工具），与会话数据同样禁止中间层缓存
    (
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(payload),
    )
        .into_response()
}

/// POST /m/api/v1/device-language 载荷（C-5 契约钉死：字段名 `language`，值集
/// "zh"|"en"——任务 4（移动端 UI）按此消费）。pub = pub fn 端点的提取器类型可见性
#[derive(Deserialize)]
pub struct DeviceLanguageReq {
    language: String,
}

/// POST /m/api/v1/device-language（三终端语言自适应 C-5，2026-10-22）：远程端某
/// 设备的手动语言切换写账。**仅已配对会话可调**（api_router 整体过 gate，全局约束 4；
/// handler 内 cookie 取不到时 403 防御兜底）。
/// - 写入口径：只认移动端**手动**切换（载荷 `language`）；自动跟随结果绝不写账；
/// - 覆盖语义：同一设备再次切换覆盖前值（最后一次手动为准，U14）；
/// - 响应 = 该设备**最新**记录 `{manual, language}`（manual 恒 true——行存在即手动）；
/// - 值集外（含缺字段）→ 400，不猜测归流。
pub async fn device_language(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Json(req): Json<DeviceLanguageReq>,
) -> Response {
    // C-1 值集钉死：只收 "zh" / "en"，其余 400（Rust 不判语言，非法即拒）
    let Some(lang) = super::language::UiLanguage::parse(&req.language) else {
        return bad_request();
    };
    let Some(device_id) = super::gate::extract_device(&headers) else {
        return forbidden_defense();
    };
    let now = (st.now_source)();
    // 写 + 回读必须合并进**同一个** with 闭包（DeviceStore 锁不可重入，勿拆两段）
    let record: Result<Option<super::language::UiLanguage>, String> = st.store.with(|c| {
        super::language::set_manual_language(c, &device_id, lang, now)?;
        Ok(super::language::manual_language(c, &device_id))
    });
    match record {
        Ok(Some(latest)) => json_no_store(
            StatusCode::OK,
            serde_json::json!({ "manual": true, "language": latest.as_str() }),
        ),
        // 写后读不到 = 内部矛盾（写成功必有行），如实 500 不伪造成功
        Ok(None) => json_no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({ "error": "language record missing after write" }),
        ),
        Err(e) => {
            log::error!("device-language 记账失败: {e}");
            json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "language ledger write failed" }),
            )
        }
    }
}

/// GET /m/api/v1/official-control?agent_type=zcode（A4）：ZCode 官方远控链接配置。
///
/// - 缺参/空/首版不支持的其他工具 → 400（首版只有 ZCode 一种官方控制目标）；
/// - 响应 = `ZcodeRemoteConfig` wire DTO `{configState, url}`；`configState=saved`
///   **只表示格式已落库**，绝不表示已联机/已授权（设计 §4.3/§5.2）；
/// - 只读：不回写、不读取官方账号、不发任何外部 HTTP（数据链留给 B 包适配器）；
/// - `Cache-Control: no-store`：门禁下的私有配置，sessions 同规。
pub async fn official_control(
    State(st): State<Arc<RemoteState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, StatusCode> {
    let Some(agent) = params
        .get("agent_type")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return Err(StatusCode::BAD_REQUEST);
    };
    if !agent.eq_ignore_ascii_case("zcode") {
        return Err(StatusCode::BAD_REQUEST);
    }
    // 只读 settings（DeviceStore 即全局 DB 连接缝；测试 = 内存库）。读取时复验格式，
    // 坏值如实 Invalid + url null——不缓存、不探测官方服务。
    let config = st.store.with(crate::services::zcode_control::get_config);
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(config),
    )
        .into_response())
}

/// GET /m/api/v1/ui-config（2026-10-05 UI 改版，spec §6.2）：远程端外观配置下发。
/// 载荷 `{daySkin, nightSkin, font, radius, accent}`（camelCase，与 TS `UiConfig`
/// 逐字段对应）。KV 未配置 / JSON 解析失败 / 非对象 → 回落默认值（纸感对 + 标准
/// 字体 + 12px 圆角 + 左彩檐）——外观是增强能力，任何失败都不阻塞看板、不给 4xx。
/// no-store 同 host 口径：桌面保存后刷新 PWA 必须立刻拿到新值
pub async fn ui_config(State(st): State<Arc<RemoteState>>) -> impl IntoResponse {
    let cfg = (st.ui_config_source)()
        .as_deref()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(ui_config_defaults);
    ([(axum::http::header::CACHE_CONTROL, "no-store")], Json(cfg)).into_response()
}

/// 外观配置默认值（单一来源）：白天/夜间各纸感、标准字体、12px 圆角、左彩檐。
/// 与前端 mobile.css `:root`/`.dark` 默认值及参考稿 04 的 SKINS 初始选择一致
fn ui_config_defaults() -> serde_json::Value {
    serde_json::json!({
        "daySkin": "lpaper",
        "nightSkin": "npaper",
        "font": "std",
        "radius": 12,
        "accent": "edge",
    })
}

/// 受限通道的实测速率（§C5，Mbps）：2026-10-06 手机蜂窝 → Funnel → 本机实测——
/// 下行用**客户端实收**、上行用**服务端实收**。**不要**改成「服务端发出量÷耗时」
/// 口径：那会高估约 66%（实测教训，设计说明书 §C5；本端点数值是如实告知的依据）
const CHANNEL_EST_MBPS_DOWN: f64 = 1.8;
const CHANNEL_EST_MBPS_UP: f64 = 0.8;

/// GET /m/api/v1/channel（§C5）：通道能力装饰端点——告诉移动端当前走哪条通道、
/// 带宽是否受限、按实测速率的预估吞吐。
///
/// **纯装饰（不变量 §G1 推论③，勿退化）**：读的是请求头 Host，**可被伪造**，
/// **允许不准**，**永不得**用于任何安全判定——gate 鉴权、限速分桶、配对、审计
/// 判据一律不得消费本端点的输出；它唯一的消费者是移动端文件面板的带宽提示文案。
/// via 口径与 /pair/pin 同款（共用 [`via_from_host`] 单点）。
/// no-store：通道可达性会变化，桌面改配置后刷新必须立刻拿到新值
pub async fn channel_info(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let via = via_from_host(&st, host);
    // 局域网直连不受限；quick/named/tailscale 三条隧道走外部中继（Funnel/边缘），
    // 带宽受限——这是「受限」的唯一判定依据（装饰层，不影响任何安全路径）
    let limited = via != "lan";
    (
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({
            "via": via,
            "limited": limited,
            "est_mbps_down": CHANNEL_EST_MBPS_DOWN,
            "est_mbps_up": CHANNEL_EST_MBPS_UP,
        })),
    )
        .into_response()
}

/// GET /m/api/v1/session-files?agent_type=&session_id=（M3 Task 8）
/// GET /m/api/v1/session-files?agent_type=&session_id=&limit=（M3 Task 8 / M3+ 富化）
/// 该会话涉及的文件表：`{files: [{path, fileKey?, lastSeq, lastTs, hits}], truncated}`
/// （结构化条目 + 出现序排序，泛化提取见 files::extract_file_paths）。移动端
/// 详情页一份数据两用：正文路径链接化（取 path 集）+ 文件面板列表（全字段）。
/// - 缺参（agent_type / session_id）或空串 → 400 BAD_REQUEST；
/// - limit 缺省 200（clamp [1,1000] 由 read_session_messages_impl 内部完成，直接透传）；
/// - truncated = 该档位窗口下头部被截断（还有更早文件），面板据此提示；
/// - 提取失败 / 会话不存在 → 200 空表 `{files: [], truncated: false}`——文件面板
///   是增强能力，失败不阻塞详情页，也无从区分「无文件」与「读不到」（不给探测面）；
/// - 提取要读一遍会话消息流（文件/SQLite IO），`spawn_blocking` 包裹
///   （sessions handler 同一先例），不堵 tokio worker。
/// - 逐窗（P3-4b）：`agent_type=opencode` 且携带非空 `windowIdentity` 时走同窗同
///   服务只读投影（与 `/view` 同一解析），消息流与已验原生 `directory` 均来自该
///   窗，**不调用** `st.path_source`（同 SID 双窗绝不跨库/跨窗串数据）。
///   `windowIdentity` 一旦出现（含空串/空白）就必须同时满足 `agent_type=opencode`
///   且 trim 后非空，否则 400；参数完全未携带时既有行为不变。
pub async fn session_files(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, StatusCode> {
    let Some(agent) = params
        .get("agent_type")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return Err(StatusCode::BAD_REQUEST);
    };
    let Some(sid) = params
        .get("session_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return Err(StatusCode::BAD_REQUEST);
    };
    // 追溯档位（M3+ 用户裁决 3）：缺省 200，与详情页默认 limit 同标尺
    let limit = params
        .get("limit")
        .and_then(|s| s.parse().ok())
        .unwrap_or(200);
    // 非 Windows 无逐窗分支：保留提取器参数形态（axum handler 签名统一）。
    #[cfg(not(windows))]
    let _ = &headers;
    // P3-4b：OpenCode 逐窗文件面。只认窗口身份 + 同窗同服务投影，绝不读默认库。
    // 「参数缺席」与「参数出现但无效」严格区分：一旦声明 windowIdentity（含空串/
    // 空白），就必须同时满足 `agent_type=opencode` 且 trim 后非空；任一不成立按
    // 参数错误拒绝，不得落入下方 `find_request_session` / `st.path_source` 的默认
    // 路径源。参数完全缺席时才保持旧行为（非逐窗客户端）。
    if let Some(raw_identity) = params.get("windowIdentity") {
        let identity = raw_identity.trim();
        if agent != "opencode" || identity.is_empty() {
            return Err(StatusCode::BAD_REQUEST);
        }
        #[cfg(windows)]
        return windows_opencode_session_files(&st, &headers, &sid, identity, limit).await;
        // 非 Windows 无逐窗分支：合法声明也沿用既有默认路径（平台不支持逐窗）。
        #[cfg(not(windows))]
        let _ = identity;
    }
    // path_source 不可 clone（Box<dyn Fn>）：整体 move 进阻塞线程池调用（与
    // session_messages handler 的写法一致）
    let instance_id = params.get("instanceId").cloned();
    let st = st.clone();
    let (files, truncated, media) = tokio::task::spawn_blocking(move || {
        let session = find_request_session(&st, &sid, instance_id.as_deref())
            .map_err(|_| StatusCode::FORBIDDEN)?;
        let (mut files, truncated, media) = if agent == "dsh" {
            let id = instance_id
                .as_deref()
                .or_else(|| {
                    session
                        .as_ref()
                        .filter(|s| s.agent_type == crate::session::AgentType::Dsh)
                        .and_then(|s| s.dsh_instance_id.as_deref())
                })
                .ok_or(StatusCode::FORBIDDEN)?;
            let root = st
                .dsh_control
                .resolve_readonly_root(id, &sid)
                .map_err(|_| StatusCode::FORBIDDEN)?;
            let root_str = root.to_str().ok_or(StatusCode::FORBIDDEN)?;
            let home = dirs::home_dir().ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
            super::files::dsh_file_views(&home, root_str, &sid, limit)
        } else {
            let (files, truncated) = (st.path_source)(agent.as_str(), sid.as_str(), limit);
            (files, truncated, Vec::new())
        };
        // 列表/preview 的 cwd 基准与 /file 读取**不同源**（如实申报，勿再声称同一份）：
        // 本端点算 file_key 用动作路径的**新鲜**快照（cwd 变更后旧快照会把 file_key
        // 算错），而 /file（api::read_file）仍用显示快照 session_source 定 cwd——
        // 分歧已接受，待后续收敛；两者都不使用消息流里的 pg.cwd
        let preview_cwd = session.map(|s| s.project_path);
        for entry in &mut files {
            entry.file_key = Some(crate::file_identity::file_identity_key(
                &entry.path,
                preview_cwd.as_deref(),
                cfg!(windows),
            ));
        }
        Ok::<_, StatusCode>((files, truncated, media))
    })
    .await
    .map_err(|e| {
        log::error!("文件路径提取任务异常: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })??;
    let mut body = serde_json::json!({ "files": files, "truncated": truncated });
    if !media.is_empty() {
        body["media"] = serde_json::json!(media);
    }
    Ok((
        // 门禁下的私有数据（会话涉及的文件路径），禁止中间层缓存（sessions 同规）
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(body),
    )
        .into_response())
}

/// `/session-files` 的 Windows 逐窗分支（P3-4b）：条目与 `file_key` 全部由该窗
/// 已验消息流/`directory` 产出，`st.path_source` 在本分支不可达——同 SID 双窗
/// 绝不经默认 SQLite 串数据。
#[cfg(windows)]
async fn windows_opencode_session_files(
    st: &Arc<RemoteState>,
    headers: &axum::http::HeaderMap,
    sid: &str,
    identity: &str,
    limit: usize,
) -> Result<Response, StatusCode> {
    let ctx =
        match super::opencode_native::windows_files_read_context(st, headers, sid, Some(identity))
            .await
        {
            Ok(ctx) => ctx,
            Err(response) => return Ok(response),
        };
    // 投影必须仍是解析出的这一窗会话（同 SID 双窗不得混用另一窗消息流）。
    if ctx.session.id != sid || ctx.session.agent_type != crate::session::AgentType::OpenCode {
        return Ok(super::opencode_native::windows_session_unverified_response());
    }
    log::debug!(
        "opencode 逐窗 session-files: session={} window={} messages={}",
        ctx.session.id,
        ctx.window_identity,
        ctx.messages.len()
    );
    // 档位语义与既有入口对齐（clamp [1,1000]）：只吃最近 limit 条消息；窗口外还有
    // 更早消息、或该窗投影自身只读到部分历史，都如实标 truncated。
    let limit = limit.clamp(1, 1000);
    let start = ctx.messages.len().saturating_sub(limit);
    let truncated = start > 0 || !ctx.complete;
    let directory = ctx.directory;
    let messages = ctx.messages;
    let files = tokio::task::spawn_blocking(move || {
        let cwd = Some(directory.as_str());
        let mut files =
            crate::remote::files::extract_file_entries_from_messages(&messages[start..], cwd);
        for entry in &mut files {
            entry.file_key = Some(crate::file_identity::file_identity_key(
                &entry.path,
                cwd,
                cfg!(windows),
            ));
        }
        files
    })
    .await
    .map_err(|e| {
        log::error!("逐窗文件路径提取任务异常: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({ "files": files, "truncated": truncated })),
    )
        .into_response())
}

/// GET /m/api/v1/session-subagents?agent_type=&session_id=（spec §5.2 + 观察台 §二）
/// `{subagents: [{id, name, description, spawnTs, tokens{…}, status, endTs}]}`
/// - **全量名单**（2026-10-09 T3）：含终态条目（status=idle）——运行过滤移交前端
///   chip 层（清单卡区消费全量）；按 spawnTs 升序（None 排尾）= 派发序（新派发附末尾）；
/// - 端点是空态唯一权威（会话不存在/未知 agent_type/source 未装配 → []）；
/// - 缺参/空白 → 400；Cache-Control: no-store；IO 全 spawn_blocking（既有不变）。
pub async fn session_subagents(
    State(st): State<Arc<RemoteState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, StatusCode> {
    let Some(agent) = params
        .get("agent_type")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return Err(StatusCode::BAD_REQUEST);
    };
    let Some(sid) = params
        .get("session_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return Err(StatusCode::BAD_REQUEST);
    };
    // 可选实例身份：旧客户端/非 DSH 工具省略；DSH 生产源自行拒绝缺省。
    let instance = params
        .get("instanceId")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let st = st.clone();
    // 观测日志用副本（agent/sid 已 move 进阻塞闭包——T4 同款 use-after-move 规避）
    let (agent_for_log, sid_for_log) = (agent.clone(), sid.clone());
    let mut subagents = tokio::task::spawn_blocking(move || {
        match st.subagent_source.get(agent.as_str()) {
            Some(f) => f(agent.as_str(), sid.as_str(), instance.as_deref()),
            None => Vec::new(), // 未知工具/未装配：空态唯一权威
        }
    })
    .await
    .map_err(|e| {
        log::error!("子 agent 查询任务异常: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    // 端点统一排序（source 只管判据，序是端点契约的一部分）
    crate::monitor::subagents::sort_views(&mut subagents);
    // 观察台 §六 真机验收辅助：每拍一条 debug（10s 轮询低噪声）——验收时
    // `pnpm tauri:dev` 控制台 grep "subagents" 即可对账「完成即消失（running 数
    // 下降）/ 续跑即复现」与「灰点冻结（endTs 不变）」
    let running = subagents
        .iter()
        .filter(|s| s.status == crate::monitor::subagents::SubagentStatus::Running)
        .count();
    log::debug!(
        "subagents {agent_for_log}/{sid_for_log}: {} running / {} total",
        running,
        subagents.len()
    );
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({ "subagents": subagents })),
    )
        .into_response())
}

/// GET /m/api/v1/session-subagent-messages?agent_type=&session_id=&subagent_id=&limit=&before=
/// （观察台 §三）`{messages: SessionMessage[], truncated: bool, supported: bool}`
/// - 载荷与 /session-messages 同形（SessionMessage 逐字段同构）+ supported 标志
///   ——前端消息渲染器零适配；
/// - source 未装配（opencode/kimi/codex）→ 200 `{messages:[], truncated:false,
///   supported:false}`（「暂不支持查看详情」是正常态不是错误，不给 404）；
/// - 读取失败（会话/转写不存在）→ 404（session_messages 同映射：细节只进日志）；
/// - 缺参/空白 → 400；subagent_id 含 `/`、`\`、`..`、`\0` → 400（该 id 直接拼
///   `subagents/agent-<id>.jsonl` 文件名——content.rs 会话守卫同款）；
/// - limit 缺省 200（clamp [1,1000] 在注入核入口——本端点不经 session-messages
///   的派发核，评审 P1-2）；no-store；spawn_blocking；
/// - `before` 游标（2026-11-18 销项批：子详情续页接通）：值 = 已展示窗口最旧
///   消息的起始索引（0/缺省/非数字 → 0，与 session-messages 同款静默缺省）；
///   仅消费游标的读取面生效（DSH 子详情面；claude 等忽略）。`olderBefore` 键
///   **仅真实存在续页游标时插入**（审查 Important-1 同款：手写 json! 恒含键会把
///   None 序列化成 null——非游标面与最旧页必须键缺席）。
pub async fn session_subagent_messages(
    State(st): State<Arc<RemoteState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, StatusCode> {
    let need = |k: &str| {
        params
            .get(k)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let Some(agent) = need("agent_type") else {
        return Err(StatusCode::BAD_REQUEST);
    };
    let Some(sid) = need("session_id") else {
        return Err(StatusCode::BAD_REQUEST);
    };
    let Some(sub) = need("subagent_id") else {
        return Err(StatusCode::BAD_REQUEST);
    };
    if sub.contains(['/', '\\', '\0']) || sub.contains("..") {
        return Err(StatusCode::BAD_REQUEST);
    }
    let limit = params
        .get("limit")
        .and_then(|s| s.parse().ok())
        .unwrap_or(200);
    // 受限续页游标（与 session-messages 同款静默缺省语义）：缺省/非数字 → 0
    let before = params
        .get("before")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let instance = params
        .get("instanceId")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let st = st.clone();
    let agent_for_log = agent.clone(); // 闭包 move 后日志仍可用
    let result = tokio::task::spawn_blocking(move || {
        match st.subagent_message_source.get(agent.as_str()) {
            Some(f) => f(
                sid.as_str(),
                sub.as_str(),
                limit,
                before,
                instance.as_deref(),
            )
            .map(|pg| (pg, true)), // supported=true（装配即支持）
            None => Ok((
                crate::remote::content::MessagesPage {
                    messages: Vec::new(),
                    truncated: false,
                    cwd: None,
                    older_before: None,
                    dsh_model_summary: None,
                },
                false,
            )),
        }
    })
    .await
    .map_err(|e| {
        log::error!("子 agent 详情查询任务异常: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    match result {
        Ok((pg, supported)) => {
            // olderBefore = 受限续页游标；**仅 Some 时插入键**（与 session-messages
            // 同一纪律：None 键缺席，消费端按键存在性判断续页支持）
            let mut payload = serde_json::json!({
                "messages": pg.messages,
                "truncated": pg.truncated,
                "supported": supported,
            });
            if let Some(cursor) = pg.older_before {
                payload["olderBefore"] = serde_json::json!(cursor);
            }
            Ok((
                [(axum::http::header::CACHE_CONTROL, "no-store")],
                Json(payload),
            )
                .into_response())
        }
        Err(e) => {
            log::warn!("session-subagent-messages 读取失败（agent={agent_for_log}）: {e}");
            Err(StatusCode::NOT_FOUND)
        }
    }
}

/// file 端点的读取结果三分（403/404 语义分流在 handler 尾部，读取全程在阻塞线程池）：
/// - Found：cwd 内常规文件（字节 + mime）；
/// - NoSession：session_id 不在会话快照中 → 404；
/// - Rejected：敏感目录 / 不存在 / 过大 / 目录 / 读取失败 → 一律 403，**响应体
///   带结构化原因**（M5 P2-a 用户裁决：原因写在报错处便于排障。原「空体防探测」
///   随边界全盘放开退役——原因仅暴露给已过闸设备，PIN + cookie 已是门槛）。
enum FileReadOutcome {
    Found(Vec<u8>, String),
    NoSession,
    Rejected(crate::remote::files::FileRejectReason),
}

/// GET /m/api/v1/file?session_id=&path=（M3 Task 8；M5 P2-a 全盘语义）
/// 安全文件只读读取（read_file_safe：任意路径可读、只读、双阈值 500KB/5MB，
/// 实际读取同样有界——2026-11-12 note §三（宪法 D22）取消目录级准入，
/// 信任边界回到已授权总闸门；`SENSITIVE_DIRS` 仅创建域消费）。
/// - 缺参 / 空白 → 400；session_id 不在会话快照 → 404；
/// - 图片 mime → 二进制响应 + Content-Type；文本 → JSON `{content, mime, size}`；
/// - 拒绝（不存在/超限/目录/IO）→ 403 + `{"error":"<reason>"}`（snake_case
///   原因码：too_large/not_found/not_file/io，前端据此分診文案）+ log::warn；
/// - cwd 查找与文件读取同在一个 `spawn_blocking` 里：会话快照源是同步阻塞调用
///   （sysinfo 全进程刷新，实机教训见 commands/session.rs），文件 IO 同为重活。
/// - 逐窗（P3-4b）：携带非空 `windowIdentity` 时，相对路径按该窗**已验原生
///   `directory`** 解析（与 `/view` 同一逐窗解析），读取前后各复核一次
///   `device_valid_checked`；窗口失效/归属不符返回受控 404/409，绝不回退全局
///   `session_source` 猜 cwd。参数出现但 trim 后为空 → 400（同样不回退默认
///   路径）。安全边界按宪法 D22：**无目录级/敏感黑名单二次准入**；身份边界由
///   已授权连接总闸门 + 读取前后 `device_valid_checked` + 逐窗已验 `directory`
///   承担，读取侧由普通文件检查、只读语义、双阈值与响应头沙箱（图片 CSP +
///   nosniff）兜底。
pub async fn read_file(
    State(st): State<Arc<RemoteState>>,
    axum::Extension(roots): axum::Extension<crate::remote::files::ProtectedFileRoots>,
    headers: axum::http::HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, StatusCode> {
    let Some(sid) = params
        .get("session_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return Err(StatusCode::BAD_REQUEST);
    };
    let Some(path) = params
        .get("path")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return Err(StatusCode::BAD_REQUEST);
    };
    // 逐窗（P3-4b）：「参数出现」即声明窗口身份——空白一律 400，不进入全局
    // `session_source` 猜 cwd。非空时走已核验逐窗分支（窗口失效/归属不符由该
    // 分支受控 404/409，不回退默认路径）。参数完全缺席保持旧行为。
    if let Some(raw_identity) = params.get("windowIdentity") {
        let identity = raw_identity.trim();
        if identity.is_empty() {
            return Err(StatusCode::BAD_REQUEST);
        }
        #[cfg(windows)]
        return windows_read_scoped_file(st, roots, headers, sid, path, identity.to_owned()).await;
        // 非 Windows 无逐窗分支：合法声明也沿用既有默认路径（平台不支持逐窗）。
        #[cfg(not(windows))]
        let _ = identity;
    }
    // 非 Windows 无逐窗分支：保留提取器参数形态（axum handler 签名统一）。
    #[cfg(not(windows))]
    let _ = &headers;
    // R05（复审 P2）：DSH 文件预览按实例限定——同 ID 跨实例不串 cwd。
    let instance = params
        .get("instanceId")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let st = st.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        // 数据同源铁律 3：cwd 直调注入的会话源（生产 = scan_bus::current_or_scan，
        // 与看板同一份快照），不另立查找函数
        let resp = (st.session_source)();
        // DSH 会话：按 (dsh, instance, sid) 三元组精确定位——缺 instanceId 且
        // 快照唯一 → 兼容放行；多义 → 拒绝（不取首卡）。
        // R05 复审残留：**非 DSH 工具忽略实例参数**——其他工具无实例语义，
        // 跨工具同 ID 时不得因携带实例参数而错误命中非 DSH 卡。
        let matches = |s: &crate::session::Session| {
            if s.agent_type.tool_id() != "dsh" {
                return instance.is_none() && s.id == sid;
            }
            match (&instance, &s.dsh_instance_id) {
                (Some(i), Some(si)) => i == si && s.id == sid,
                (Some(_), None) => false,
                (None, _) => s.id == sid,
            }
        };
        let mut hits: Vec<_> = resp.sessions.iter().filter(|s| matches(s)).collect();
        let session = match hits.len() {
            0 => return FileReadOutcome::NoSession,
            1 => hits.pop().unwrap().clone(),
            _ => return FileReadOutcome::NoSession, // 多义 = 归属不明，拒绝
        };
        // home / 受保护根经注入缝取并原样透传（提取器签名不变）；D22 起
        // `read_file_safe_with_roots` 不再用它们做目录级/敏感黑名单准入，仅受保护
        // 根来源失败时保持 fail-closed（Rejected::Sensitive）。
        let home = (st.home_source)();
        let roots = match roots() {
            Ok(roots) => roots,
            Err(_) => {
                return FileReadOutcome::Rejected(crate::remote::files::FileRejectReason::Sensitive)
            }
        };
        match crate::remote::files::read_file_safe_with_roots(
            &session.project_path,
            &path,
            home.as_deref(),
            &roots,
        ) {
            Ok((bytes, mime)) => FileReadOutcome::Found(bytes, mime),
            Err(e) => FileReadOutcome::Rejected(e),
        }
    })
    .await
    .map_err(|e| {
        log::error!("文件读取任务异常: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    file_read_response(outcome)
}

/// `/file` 的 Windows 逐窗分支（P3-4b）：相对路径只在**该窗已验原生 directory**
/// 下解析；读取前后各复核设备（撤销即拒），窗口/归属问题受控 404/409，绝不回退
/// 全局 `session_source` 猜 cwd。安全边界同 D22：无目录级/敏感黑名单二次准入，
/// 身份由已授权连接总闸门 + 读取前后 `device_valid_checked` + 已验 `directory`
/// 承担，读取侧仍走普通文件检查、只读语义、双阈值与响应头沙箱。
#[cfg(windows)]
async fn windows_read_scoped_file(
    st: Arc<RemoteState>,
    roots: crate::remote::files::ProtectedFileRoots,
    headers: axum::http::HeaderMap,
    sid: String,
    path: String,
    identity: String,
) -> Result<Response, StatusCode> {
    let ctx = match super::opencode_native::windows_files_read_context(
        &st,
        &headers,
        &sid,
        Some(&identity),
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(response) => return Ok(response),
    };
    // 投影必须仍是本次请求的会话（同 SID 双窗不得借用另一窗会话卡）。
    if ctx.session.id != sid {
        return Ok(super::opencode_native::windows_session_unverified_response());
    }
    log::debug!(
        "opencode 逐窗 file 读取: session={} window={}",
        ctx.session.id,
        ctx.window_identity
    );
    let device_id = ctx.device_id;
    let directory = ctx.directory;
    let read_st = st.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        let home = (read_st.home_source)();
        let roots = match roots() {
            Ok(roots) => roots,
            Err(_) => {
                return FileReadOutcome::Rejected(crate::remote::files::FileRejectReason::Sensitive)
            }
        };
        match crate::remote::files::read_file_safe_with_roots(
            &directory,
            &path,
            home.as_deref(),
            &roots,
        ) {
            Ok((bytes, mime)) => FileReadOutcome::Found(bytes, mime),
            Err(e) => FileReadOutcome::Rejected(e),
        }
    })
    .await
    .map_err(|e| {
        log::error!("逐窗文件读取任务异常: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    // 无续期复核：读取期间被撤销的设备不能拿到已读出的私有内容（dsh/media 同规）。
    if let Some(response) =
        super::opencode_native::windows_read_device_check(st.as_ref(), &device_id)
    {
        return Ok(response);
    }
    file_read_response(outcome)
}

fn file_read_response(outcome: FileReadOutcome) -> Result<Response, StatusCode> {
    match outcome {
        FileReadOutcome::Found(bytes, mime) if mime.starts_with("image/") => Ok((
            // 门禁下的私有文件内容，禁止中间层缓存（sessions 同规）
            [
                (axum::http::header::CONTENT_TYPE, mime),
                (axum::http::header::CACHE_CONTROL, "no-store".to_string()),
                // 终审 Important 2：图片二进制直出必须带嗅探防护双头。SVG 以顶层
                // 文档加载时可执行内嵌脚本（同源脚本可 fetch 会话数据，cookie
                // SameSite=Lax 不防同源攻击）——CSP 断脚本与一切子资源 +
                // nosniff 防 MIME 嗅探把图片内容误判为可执行文档
                (
                    axum::http::header::CONTENT_SECURITY_POLICY,
                    "default-src 'none'".to_string(),
                ),
                (
                    axum::http::header::X_CONTENT_TYPE_OPTIONS,
                    "nosniff".to_string(),
                ),
            ],
            bytes,
        )
            .into_response()),
        FileReadOutcome::Found(bytes, mime) => {
            let text = String::from_utf8_lossy(&bytes);
            Ok((
                [(axum::http::header::CACHE_CONTROL, "no-store".to_string())],
                Json(serde_json::json!({
                    "content": text,
                    "mime": mime,
                    "size": bytes.len(),
                })),
            )
                .into_response())
        }
        FileReadOutcome::NoSession => Err(StatusCode::NOT_FOUND),
        FileReadOutcome::Rejected(reason) => {
            // 原因细分（M5 P2-a 用户裁决「把看不了的原因写在报错的地方」）：
            // 403 + snake_case 原因码，仅已过闸设备可见；日志保留中文明细
            log::warn!("file 读取被拒: {}（{reason:?}）", reason.message());
            Ok((
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": reason })),
            )
                .into_response())
        }
    }
}

/// 媒体引用只在已核验的实例、会话与当前转写中解析；客户端不提供文件路径。
pub async fn dsh_media(
    State(st): State<Arc<RemoteState>>,
    axum::Extension(roots): axum::Extension<crate::remote::files::ProtectedFileRoots>,
    headers: axum::http::HeaderMap,
    Query(mut params): Query<HashMap<String, String>>,
) -> Response {
    let forbidden = || {
        json_no_store(
            StatusCode::FORBIDDEN,
            serde_json::json!({"error":"forbidden"}),
        )
    };
    let Some(device) = super::gate::extract_device(&headers) else {
        return forbidden();
    };
    let valid = || {
        st.store.with(|conn| {
            super::pairing::device_valid(conn, &device, chrono::Utc::now().timestamp_millis())
        })
    };
    if !valid() {
        return forbidden();
    }
    let invalid = || {
        json_no_store(
            StatusCode::BAD_REQUEST,
            serde_json::json!({"error":"bad_request"}),
        )
    };
    let Some(instance) = params
        .remove("instanceId")
        .filter(|id| !id.trim().is_empty() && id.len() <= 256)
    else {
        return invalid();
    };
    let Some(sid) = params
        .remove("sessionId")
        .filter(|id| !id.trim().is_empty() && id.len() <= 256)
    else {
        return invalid();
    };
    let Some(reference) = params.remove("refId") else {
        return invalid();
    };
    if !reference.strip_prefix("dsh-").is_some_and(|digest| {
        digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) {
        return invalid();
    }
    // 每次按已核验的转写重新定位；限制并发，超时不会释放仍在执行的阻塞名额。
    static READ_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let unavailable = || {
        json_no_store(
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({"error":"media_unavailable"}),
        )
    };
    let budget = std::time::Duration::from_secs(5);
    let Ok(Ok(permit)) = tokio::time::timeout(budget, READ_SLOTS.acquire()).await else {
        return unavailable();
    };
    let check_st = st.clone();
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let archived = (check_st.archive_source)().iter().any(|row| {
            row.agent_type == "dsh"
                && row.session_id == sid
                && row.dsh_instance_id.as_deref() == Some(instance.as_str())
        });
        if !archived
            && !find_request_session(&check_st, &sid, Some(&instance))
                .ok()
                .flatten()
                .is_some_and(|session| {
                    session.agent_type == crate::session::AgentType::Dsh
                        && session.dsh_subagent != Some(true)
                })
        {
            return Err((StatusCode::FORBIDDEN, "forbidden"));
        }
        let root = check_st
            .dsh_control
            .resolve_readonly_root(&instance, &sid)
            .map_err(|error| (readonly_root_error_status(&error), "media_unavailable"))?;
        let Some(resolved) =
            crate::remote::content::read_dsh_media_reference(&root, &instance, &sid, &reference)
                .map_err(|_| (StatusCode::NOT_FOUND, "media_unavailable"))?
        else {
            return Err((StatusCode::NOT_FOUND, "media_unavailable"));
        };
        let Some(path) = resolved.media.present_path.as_deref() else {
            // 当前宿主的原生对象读取授权未验，不能从全局对象目录推断。
            return Err((StatusCode::NOT_FOUND, "media_unavailable"));
        };
        let roots = roots().map_err(|_| (StatusCode::FORBIDDEN, "sensitive"))?;
        let cwd = resolved
            .cwd
            .as_deref()
            .filter(|value| std::path::Path::new(value).is_absolute());
        if cwd.is_none() && !std::path::Path::new(&path).is_absolute() {
            return Err((StatusCode::NOT_FOUND, "media_unavailable"));
        }
        let home = (check_st.home_source)();
        let outcome = match crate::remote::files::read_file_safe_with_roots(
            cwd.unwrap_or(""),
            path,
            home.as_deref(),
            &roots,
        ) {
            Ok((bytes, mime)) => FileReadOutcome::Found(bytes, mime),
            Err(error) => return Ok(FileReadOutcome::Rejected(error)),
        };
        // 字节已读出但未交给客户端：重新证明该实例根及相同转写代次仍有效。
        let current_root = check_st
            .dsh_control
            .resolve_readonly_root(&instance, &sid)
            .map_err(|error| (readonly_root_error_status(&error), "media_unavailable"))?;
        if current_root != root || !resolved.still_current() {
            return Err((StatusCode::NOT_FOUND, "media_unavailable"));
        }
        Ok(outcome)
    });
    let Ok(outcome) = tokio::time::timeout(budget, task).await else {
        return unavailable();
    };
    // 无续期复核：耗时读取期间撤销的设备不能拿到已读出的私有内容。
    if !valid() {
        return forbidden();
    }
    match outcome {
        Ok(Ok(outcome)) => {
            let mut response =
                file_read_response(outcome).unwrap_or_else(IntoResponse::into_response);
            response.headers_mut().insert(
                axum::http::header::CACHE_CONTROL,
                axum::http::HeaderValue::from_static("no-store"),
            );
            response
        }
        Ok(Err((status, reason))) => json_no_store(status, serde_json::json!({"error":reason})),
        Err(_) => json_no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({"error":"media_unavailable"}),
        ),
    }
}

/// 只读根解析错误 → HTTP 状态（发现②加固，2026-11-16 真机证据：只读解析无预算
/// 时内核楔死 → 手机面「加载中」永不完成）：`DSH_READ_TIMEOUT`（预算内未完成）
/// → 504 GATEWAY_TIMEOUT（前端「读取超时，点重试」语义，可重试）；其余（归属
/// 不可证明 / 实例歧义等）→ 403 FORBIDDEN（细节只进日志，不外泄内部形态）。
/// 纯函数可测；超时 ≠ 通过——映射只改 HTTP 语义，不动只读门硬下界。
fn readonly_root_error_status(err: &crate::services::dsh_control::error::DshError) -> StatusCode {
    if err.code == crate::services::dsh_control::error::codes::READ_TIMEOUT {
        StatusCode::GATEWAY_TIMEOUT
    } else {
        StatusCode::FORBIDDEN
    }
}

/// 「按 (agent, session) 读消息」聚合内核（M9R Task 5 抽取）：session-messages
/// 端点与注入确认层（`inject::confirm::session_stamp_hit`）——**数据同源（同一
/// content 读路径）**：同走 `RemoteState.message_source` 缝；生产 confirm_probe
/// 缝直调 `content::read_session_messages`（八工具统一出口，不经本函数），core
/// 函数为端点侧封装（测试假源对端点矩阵与确认语义同时生效）。
pub(crate) fn read_session_messages_core(
    st: &RemoteState,
    agent: &str,
    sid: &str,
    limit: usize,
) -> Result<crate::remote::content::MessagesPage, String> {
    (st.message_source)(agent, sid, limit)
}

/// GET /m/api/v1/session-messages?agent_type=&session_id=&limit=（M3 Task 7，C2 后端）
/// 八工具统一内容出口（P9）：`{messages: [{seq, role, content, kind, ts, toolName?,
/// toolArgs?, collapsed}]}`（SessionMessage camelCase 序列化）。
/// - 缺参（agent_type / session_id）或空串 → 400 BAD_REQUEST；
/// - 读取失败（会话不存在 / 存储不可读 / 未知工具）→ 404 NOT_FOUND，错误细节只进
///   日志不外泄（不向外部暴露内部路径/存储布局）；
/// - `before` 游标（A06 2026-11-15 补强，取代 M3「不做游标」裁决）：仅 DSH 整读面
///   支持——值 = 已展示窗口最旧消息的起始索引（0/缺省 = 尾窗首页）；载荷仅在
///   真实存在续页游标时携带 `olderBefore` 键（None 键缺席，审查 Important-1）。
///   其余工具维持「更大 limit 重拉」，更早内容仍由前端扩窗；
/// - 文件/SQLite IO 是重活，`spawn_blocking` 包读取（sessions handler 同一先例），
///   不堵 tokio worker。
pub async fn session_messages(
    State(st): State<Arc<RemoteState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, StatusCode> {
    let Some(agent) = params
        .get("agent_type")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return Err(StatusCode::BAD_REQUEST);
    };
    let Some(sid) = params
        .get("session_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return Err(StatusCode::BAD_REQUEST);
    };
    let limit = params
        .get("limit")
        .and_then(|s| s.parse().ok())
        .unwrap_or(200);
    // 受限续页游标（A06 2026-11-15）：before = 已展示窗口最旧消息的起始索引
    // （从最旧数起，0 = 尾窗首页）；缺省/非数字 → 0（与 limit 同款静默缺省
    // 语义）。仅 DSH 整读面消费（真实落点：根会话映射消息实测最多 12877 条
    // > 1000 clamp）；其余工具忽略（olderBefore 键恒缺席）。
    let before = params
        .get("before")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    // message_source 不可 clone（Box<dyn Fn>）：整体 move 进阻塞线程池调用（与
    // sessions handler 捕获 session_source 的写法一致）；agent/sid 移动副本进闭包，
    // 原值保留给失败分支的日志
    let st = st.clone();
    let agent_ref = agent.clone();
    let instance_id = params.get("instanceId").cloned();
    let history = params.get("history").is_some_and(|flag| flag == "1");
    let result = tokio::task::spawn_blocking(move || {
        if agent_ref == "dsh" {
            // 归档已记录实例时，离线读不能绕过该记录改读同名会话。
            let (mut archived, mut another_instance) = (false, false);
            if let Some(id) = instance_id.as_deref() {
                for row in (st.archive_source)() {
                    if row.agent_type == "dsh" && row.session_id == sid {
                        if let Some(saved) = row.dsh_instance_id {
                            archived |= saved == id;
                            another_instance |= saved != id;
                        }
                    }
                }
            }
            let id = match instance_id {
                Some(id) if archived => id,
                _ if history => return Err(StatusCode::FORBIDDEN),
                instance_id => {
                    let live = find_request_session(&st, &sid, instance_id.as_deref())
                        .map_err(|_| StatusCode::FORBIDDEN)?;
                    // 兼容早期显式实例的只读入口，仍由登记、历史绑定及会话头三重核验。
                    live.and_then(|session| session.dsh_instance_id)
                        .or(instance_id.filter(|_| !another_instance))
                        .ok_or(StatusCode::FORBIDDEN)?
                }
            };
            let root = st
                .dsh_control
                .resolve_readonly_root(&id, &sid)
                .map_err(|e| readonly_root_error_status(&e))?;
            let root = root.to_str().ok_or(StatusCode::FORBIDDEN)?;
            let home = dirs::home_dir().ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
            crate::remote::content::read_session_messages_impl(
                &home,
                Some(root),
                None,
                "dsh",
                &sid,
                limit,
                before,
            )
            .map_err(|_| StatusCode::NOT_FOUND)
        } else {
            read_session_messages_core(&st, agent_ref.as_str(), sid.as_str(), limit)
                .map_err(|_| StatusCode::NOT_FOUND)
        }
    })
    .await
    .map_err(|e| {
        log::error!("会话内容读取任务异常: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    match result {
        Ok(pg) => {
            // 门禁下的私有会话正文，禁止中间层缓存（sessions/host 同规）
            // Bug 1（M3 验收）：truncated = 头部截断标记，移动端据此提供
            // 「加载更早消息」（放大 limit 重拉时后端字节窗同放大）。
            // olderBefore = 受限续页游标；**仅 Some 时插入键**（审查 Important-1：
            // 手写 json! 恒含键会把 None 序列化成 null，按键存在性判断续页支持
            // 的消费端拿到错误信号——非 DSH 面与最旧页必须键缺席）。
            let mut payload = serde_json::json!({
                "messages": pg.messages,
                "truncated": pg.truncated,
            });
            if let Some(cursor) = pg.older_before {
                payload["olderBefore"] = serde_json::json!(cursor);
            }
            Ok((
                [(axum::http::header::CACHE_CONTROL, "no-store")],
                Json(payload),
            )
                .into_response())
        }
        Err(status) => {
            log::warn!("session-messages 读取失败（agent={agent}）: {status}");
            Err(status)
        }
    }
}

// ==== M7 Task 6：注入三端点（session-send / send-info / queue 系）====
// 契约（JSON camelCase；所有 Json 响应带 Cache-Control: no-store——门禁下私有写路径）：
//   POST /session-send          → delivered{pairingHint} | queued{itemId,position} | failed{error} | 400 | 404 | 403
//                                 （pairingHint = C7 配对不确定提示，恒在场 true/false，不拦截）
//                                 （ZCode 恒 409 official_control_required：官方控制接口是唯一写通道）
//   GET  /session-send-info     → {injectable, reasonCode?, reason?, channels, visibility}
//                                 （ZCode：injectable=false + officialControl + configState，不宣称已连接）
//   GET  /session-queue         → {items:[{id,content,enqueuedAt,position}]}
//   POST /session-queue/jump    → delivered | queued{itemId,position} | failed{error} | 400 | 404 | 403
//   POST /session-queue/retract → {ok:true} | failed{error}（守卫忙让位） | 400 | 404 | 403
// 零污染：DB 依赖全部经 RemoteState.store（测试 = 内存库）；会话快照走注入源
// （数据同源铁律）；注入器走 st.injector 缝（端点测试用 FakeInjector）。

/// 单条发送正文上限（chars 计）：移动端输入框软上限的服务端兜底
pub const MAX_SEND_CHARS: usize = 10_000;

/// POST /m/api/v1/session-send 请求体（camelCase；字段全 default——缺参不触发
/// axum 提取器 422，由 handler 统一按契约给 400 bad_request）
/// 旧通道在本请求中的仲裁结论。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LegacyArbitration {
    Proceed,
    Duplicate,
    Rejected,
    /// Task 7a：managed OpenCode actionId 需要真实原窗/服务目标证据；登记前只读
    /// 预检取不到可证目标即拒绝（零登记、零队列行、零终端副作用）。
    TargetUnavailable,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSendReq {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub instance_id: Option<String>,
    /// 可选工具限定：同 SID 多工具时由客户端传实际工具；缺省时只在同 SID 唯一
    /// 工具下兼容，多工具返回歧义（不静默选首个/OpenCode）。
    #[serde(default)]
    pub agent_type: Option<String>,
    #[serde(default)]
    pub text: String,
    /// 只入队标志（D6 修改重发）：语义为——**queueOnly 仅影响入队决策**（true 时
    /// 跳过下方直发尝试，即使快照显示可输入也强制入队，防「文件说闲、TUI 实忙」
    /// 窗口的变相插队）；**一旦入队，flush 循环对 queueOnly 项与普通队列项完全
    /// 同权**（转闲按序自动放行，不做任何区别对待）；**队列存储不携带该标志**
    /// （无需持久化——它是本次请求的分派意图，不是条目属性）。缺省/false = 普通发送
    /// （可输入态照旧直发），既有调用面请求体形态不变。
    #[serde(default)]
    pub queue_only: Option<bool>,
    /// **幂等键（Codex Desktop IPC）**：客户端为每次用户动作生成的稳定 ID；
    /// 重发同 ID 由服务端账本去重（不代造——代造 = 双投风险面）。
    #[serde(default)]
    pub action_id: Option<String>,
    /// **S2 一次性越队**：用户显式选择「保留旧队列暂停，本条先发送」（打断后队列
    /// 暂停时的二选一之一；另一选择 = 先调 `/codex/queue/resume` 恢复队列再发送）。
    /// 服务端据此为**本 action** 建绑定授权（持久、消费即失效）；不是全局开关，
    /// 不能穿透 pending。缺省/false = 无授权（暂停且有旧队列内容时拒绝入队）。
    #[serde(default)]
    pub bypass_paused_queue: Option<bool>,
}

/// POST /session-queue/jump 与 /retract 请求体（camelCase；item_id 走 Option——
/// 缺参/非法由 handler 统一 400，不让 serde 提取器抢答）
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueItemReq {
    #[serde(default)]
    pub session_id: String,
    pub item_id: Option<i64>,
}

/// 状态码 + JSON 载荷的统一 no-store 响应（本文件各端点带状态码的 Json 回执共用
/// 样板——门禁下私有读写路径一律 `Cache-Control: no-store`，见文件头 M7 契约注释）
pub(crate) fn json_no_store(status: StatusCode, body: serde_json::Value) -> Response {
    (
        status,
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(body),
    )
        .into_response()
}

/// 400 bad_request（缺参 / 空 text / 超长）
/// 400 参数错（trim 判空、形态非法、DTO 拒未知字段的统一出口）。
/// `pub(crate)`：opencode_native 路由层（兄弟模块）共用同一形状。
pub(crate) fn bad_request() -> Response {
    json_no_store(
        StatusCode::BAD_REQUEST,
        serde_json::json!({ "error": "bad_request" }),
    )
}

/// 403 防御（gate 已拦设备，理论不可达——handler 直取 cookie 失败时兜底）。
/// `pub(crate)`：opencode_native 路由层共用。
pub(crate) fn forbidden_defense() -> Response {
    json_no_store(
        StatusCode::FORBIDDEN,
        serde_json::json!({ "error": "forbidden" }),
    )
}

/// 设备侧公共前置：cookie 提取（防御 403 的判定源）+ 花名查询（查无回落 unknown）。
/// 返回 `None` = 无有效 cookie（调用方统一给 403 防御响应；不在此构造 Response，
/// 规避 clippy::result_large_err 的大 Err 变体）。
/// `pub(crate)`：opencode_native 路由层（任务 8）与 codex_ipc 端点共用。
pub(crate) fn device_identity(
    st: &RemoteState,
    headers: &axum::http::HeaderMap,
) -> Option<(String, String)> {
    let device_id = super::gate::extract_device(headers)?;
    let device_name = st
        .store
        .with(|c| super::pairing::device_name(c, &device_id));
    Some((device_id, device_name))
}

fn dsh_retry_device_scope(device: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut scope = Sha256::new();
    scope.update(b"tuvis:dsh-retry-device:v1\0");
    scope.update(device);
    scope
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 端点侧审计（send / queue / retract 共用）：统一走 inject::audit_write
/// （DB 落库 + events::audit 日志并行，M4 T2e 惯例）
#[allow(clippy::too_many_arguments)]
fn endpoint_audit(
    st: &RemoteState,
    device_id: &str,
    device_name: &str,
    agent_type: &str,
    session_id: &str,
    content: &str,
    action: &str,
    result: &str,
) {
    st.store.with(|c| {
        crate::inject::audit_write(
            c,
            st,
            device_id,
            device_name,
            agent_type,
            session_id,
            content,
            action,
            result,
        )
    });
}

/// 快照中按 session_id 找会话（spawn_blocking 内调用：session_source 是同步阻塞扫描）。
/// 数据同源铁律：直调注入源（与看板/内容读取同一份快照），不另立查找函数。
/// 动作路径口径（Task 4）：走 fresh_session_source——会话定位之后紧跟写终端动作，
/// 不能按陈旧快照的 pid/cwd 动手。
/// `pub(crate)`：opencode_native 路由层（任务 8）经同一缝解析会话——原生会话
/// **只**由本服务器 session_source 查，不自立第二套查找。
pub(crate) fn find_session_sync(
    st: &Arc<RemoteState>,
    session_id: &str,
) -> Option<crate::session::Session> {
    (st.fresh_session_source)()
        .sessions
        .into_iter()
        .find(|s| s.id == session_id)
}

#[cfg(windows)]
pub(crate) fn find_opencode_window_session(
    st: &Arc<RemoteState>,
    session_id: &str,
    identity: &str,
) -> Option<crate::session::Session> {
    let mut matches = st
        .opencode_native
        .windows_opened_sessions(Some(session_id))
        .into_iter()
        .filter(|window| window.identity == identity);
    let window = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let metadata = st.opencode_native.windows_bound_display_metadata(&window);
    windows_observed_card(&window, metadata.as_ref())
}

/// DSH 写入按实例与会话同时定位；未携实例的旧请求仅在快照唯一时兼容。
fn find_request_session(
    st: &Arc<RemoteState>,
    session_id: &str,
    instance_id: Option<&str>,
) -> Result<Option<crate::session::Session>, ()> {
    let sessions = (st.fresh_session_source)().sessions;
    find_request_session_in_snapshot(sessions, session_id, instance_id, false, None)
}

/// 在**同一份不可变扫描快照**内定位会话：工具过滤、DSH 实例、退役 OpenCode
/// 优先级全部只消费这一份，避免“第一次仅 Claude、第二次 OpenCode”撞 SID 后猜首项。
fn find_request_session_in_snapshot(
    mut sessions: Vec<crate::session::Session>,
    session_id: &str,
    instance_id: Option<&str>,
    prefer_retired_opencode: bool,
    agent_filter: Option<&str>,
) -> Result<Option<crate::session::Session>, ()> {
    sessions.retain(|session| {
        session.id == session_id
            && agent_filter.is_none_or(|tool| session.agent_type.tool_id() == tool)
    });
    if let Some(id) = instance_id {
        let mut matches = sessions.into_iter().filter(|s| {
            s.agent_type == crate::session::AgentType::Dsh
                && s.dsh_instance_id.as_deref() == Some(id)
        });
        let first = matches.next();
        return if matches.next().is_some() {
            Err(())
        } else {
            Ok(first)
        };
    }
    if sessions.len() > 1
        && sessions
            .iter()
            .any(|s| s.agent_type == crate::session::AgentType::Dsh)
    {
        return Err(());
    }
    if prefer_retired_opencode && cfg!(target_os = "macos") {
        if let Some(index) = sessions
            .iter()
            .position(|session| session.agent_type == crate::session::AgentType::OpenCode)
        {
            return Ok(sessions.into_iter().nth(index));
        }
    }
    Ok(sessions.into_iter().next())
}

/// session-send / send-info 专用查找：可选工具限定 + 裸 SID 多工具歧义拒绝。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionSendLookupError {
    Ambiguous,
    Failed,
}

fn find_request_session_for_send(
    st: &Arc<RemoteState>,
    session_id: &str,
    instance_id: Option<&str>,
    agent_type: Option<&str>,
) -> Result<Option<crate::session::Session>, SessionSendLookupError> {
    // 只取一次快照：歧义判断与实际选中使用同一份不可变会话列表。
    let sessions = (st.fresh_session_source)().sessions;
    // instanceId 是更强的目标限定：显式实例存在时先按实例定位，不因同 SID 还有
    // 其它工具而误挡有效 DSH 实例；只有裸 SID（无实例、无工具）才做多工具歧义拒绝。
    if agent_type.is_none() && instance_id.is_none() {
        let mut tools = std::collections::HashSet::new();
        for session in sessions.iter().filter(|session| session.id == session_id) {
            tools.insert(session.agent_type.tool_id());
        }
        if tools.len() > 1 {
            return Err(SessionSendLookupError::Ambiguous);
        }
    }
    find_request_session_in_snapshot(sessions, session_id, instance_id, true, agent_type)
        .map_err(|_| SessionSendLookupError::Failed)
}

/// 附件上传拒绝码：扫描快照的项目目录与 ZCode 桥的精确绑定工作区不一致。
/// （仅对已绑定的 ZCode 会话生效；其余会话不启用该校验，原上传流程零变化。）
pub(crate) const WORKSPACE_MISMATCH: &str = "workspace_mismatch";

/// 三轮 C：两个项目目录是否指同一目录。先做尾斜杠归一的字符串比较；不一致再尝试
/// 双侧 `fs::canonicalize`（解析符号链接/`..`，如 macOS `/var` ↔ `/private/var`），
/// 任一侧 canonicalize 失败（目录尚未创建等）则维持字符串比较结果。
fn same_project_dir(left: &str, right: &str) -> bool {
    fn trim(p: &str) -> &str {
        p.trim().trim_end_matches('/')
    }
    let (l, r) = (trim(left), trim(right));
    if l == r {
        return true;
    }
    match (std::fs::canonicalize(l), std::fs::canonicalize(r)) {
        (Ok(l), Ok(r)) => l == r,
        _ => false,
    }
}

/// 三轮 C：附件上传的「上传项目 ↔ ZCode 精确绑定工作区」一致性闸。
///
/// 仅当该会话已被 ZCode 桥**精确绑定**时启用（`hub.bound_workspace_path` 有值）：
/// 附件必须落进 ZCode 实际工作的工作区，否则 send 正文里的相对引用会指向会话之外。
/// 未绑定（非 ZCode 会话/桥未装配）→ 直接放行，原上传流程零变化。
fn ensure_project_matches_bound_workspace(
    hub: Option<&std::sync::Arc<crate::services::zcode_control::ZcodeHub>>,
    session_id: &str,
    project_path: &str,
) -> Result<(), (axum::http::StatusCode, serde_json::Value)> {
    let Some(bound) = hub.and_then(|hub| hub.bound_workspace_path(session_id)) else {
        return Ok(());
    };
    if same_project_dir(project_path, &bound) {
        return Ok(());
    }
    // 不透传两侧路径原文（可能含用户目录结构），只回冻结码。
    Err((
        axum::http::StatusCode::CONFLICT,
        serde_json::json!({ "error": WORKSPACE_MISMATCH }),
    ))
}

pub(crate) fn legacy_disabled_response() -> Response {
    let error = policy::legacy_disabled();
    json_no_store(
        StatusCode::CONFLICT,
        serde_json::json!({"error": error.code, "reasonCode": error.code, "reason": error.message}),
    )
}

#[allow(
    clippy::result_large_err,
    reason = "HTTP 拒绝直接返回既有状态、响应头和 JSON 响应体"
)]
async fn legacy_policy_permit(
    st: &Arc<RemoteState>,
    sid: &str,
) -> Result<(policy::Permit, Option<crate::session::Session>), Response> {
    let source = st.clone();
    let id = sid.to_string();
    let session = tokio::task::spawn_blocking(move || {
        let mut matches = (source.fresh_session_source)()
            .sessions
            .into_iter()
            .filter(|session| session.id == id);
        let first = matches.next();
        // 裸 ID 跨工具撞名时不能猜目标，优先挡住已退役的 OpenCode。
        matches
            .find(|session| session.agent_type == crate::session::AgentType::OpenCode)
            .or(first)
    })
    .await
    .map_err(|_| {
        json_no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({"error":"internal"}),
        )
    })?;
    // 缺会话沿用各旧端点自身的错误形状，不改变其他工具的查询语义。
    let permit = match &session {
        Some(session) => policy::acquire_legacy(&st.store, session.agent_type.clone())
            .map_err(|_| legacy_disabled_response())?,
        None => None,
    };
    // 策略校验和后续屏读/写入共用同一目标；不得再次扫描换成未获许可的目标。
    Ok((permit, session))
}

/// 原生归属读取（任务 8 屏障的**唯一**读口，M-2）。
///
/// 纪律：**读不出来 ≠ 未归原生**。DB 读失败必须由调用方 fail-closed（500 / 本轮让位），
/// 绝不能 `.unwrap_or(false)` 把故障当成「旧路径可用」——那正是屏障在存储抖动时会静默
/// 失效的形态。
pub(crate) fn native_owned(st: &RemoteState, session_id: &str) -> Result<bool, rusqlite::Error> {
    st.store
        .with(|c| crate::database::dao::opencode_actions::owns_session_conn(c, session_id))
}

/// 端点审计 action 选择（丁T3 裁2，**单点**）：`/` 开头消息记 `slash`，其余按投递
/// 路径记 `send` / `queue`。
///
/// # 为什么在端点层选（而不是在 queue::settle 也改）
///
/// 一次 `session-send` 最多落**两类**审计行，职责不同（既有架构，见 `inject::queue`
/// 的 settle 注释）：
/// - **端点行**（本函数消费）：用户动作记录——「谁（设备）用什么动作对哪个会话做了
///   什么」；每条成功入队的请求**恰好一条**（send/queue/slash），是审计页按设备检索
///   的入口；
/// - **落账行**（`settle` 写 flush/jump/fail）：投递机制记录——这一条是「直发还是
///   排队放行」「投递成功还是失败」。
///
/// 裁2 要求的「溯源走审计页（action=slash + 设备名）」落在**用户动作**这一层：把
/// 机制行的 flush/jump 也改写成 slash 会让「排队放行 / 插队 / 失败」这些运维判据
/// 消失（同一会话的 slash 与普通消息将无法在账上区分投递路径）。故本函数只改端点行
/// 的 action，机制行保持既有词表——两行都在账上，`summary` 里是同一段 `/plan` 文本
/// （裸注入，无签名，原样可读）。
///
/// 判据与注入形态同源：`normalize::is_slash_message` 同时决定「是否裸注入」——
/// compose 与审计不可能脱节（同一函数两处消费）。
fn audit_action_for(text: &str, base: &'static str) -> &'static str {
    if crate::inject::normalize::is_slash_message(text) {
        "slash"
    } else {
        base
    }
}

// ============================================================
// H3 无头总开关 + 无头回执封套（单点）
// ============================================================

/// **H3 无头总开关门**（session-send / session-send-info 共用）：判据 =
/// 「路由结论是无头族」（`routing::headless_kind_of`，不另立工具/形态表）+
/// `KEY_HEADLESS`（缺键 = 默认开；显式 "false" 才是用户关闭；空串/乱串等非法值判关），
/// 开关经 `st.store` 缝读取——生产 = 全局 DB
/// 同锁同连接，测试 = 内存库（零接触真实 ~/.tuvis）。
///
/// **边界（按构造成立）**：终端通道（claude/kimi/opencode/codex CLI）的路由候选全是
/// 终端通道 → `headless_kind_of` 恒 `None` → 完全不经此门；只有 Codex APP 形态
/// （`Headless(CodexQueue|CodexExec)`）受本门约束。
fn headless_blocked(
    st: &Arc<RemoteState>,
    tool: &str,
    form: crate::session::ProcessForm,
    pid: u32,
) -> Option<&'static str> {
    let outcome = crate::inject::routing::route(tool, form, pid, std::env::consts::OS);
    if crate::inject::routing::headless_kind_of(&outcome).is_some()
        && !st.store.with(super::headless_enabled_conn)
    {
        Some(super::HEADLESS_DISABLED_REASON)
    } else {
        None
    }
}

/// ===== codex APP 止血门（Task 3，2026-10-12 P0）=====
///
/// codex APP（ChatGPT 桌面 GUI）会话**没有控制台**——模式/权限切换与问答作答的
/// CLI 键序通道（`shift+tab` / `/permissions` / 数字键 + 屏读闭环）对 APP 是**错误
/// 通道**：真机实证打键报 `AttachConsole 0x80070006`、屏读「零投递」、问答
/// `aborted:select`（2026-10-11 Task 15 手工测试四路失败之一）。本门 = 协议臂
/// 落地前的止血拒绝：命中 ⇒ 三写入口（`session_mode_switch` / `session_mode_menu`
/// / `session_question_answer`）在任何屏读与注入之前 409 `app_form_pending`。
///
/// **判据单点**：`form == App && tool == "codex"`——与 `session_send` 的路由口径
/// 同一判据；将来翻转协议臂时改本函数（或其调用点）即全端点同步。
/// **GET 类端点不受门**（`session_mode` / `session_mode_menu_read` /
/// `session_question` 读侧照常）；**CLI 形态零变化**。
fn codex_app_form(session: &crate::session::Session) -> bool {
    session.agent_type.tool_id() == "codex"
        && matches!(session.form, crate::session::ProcessForm::App)
}

/// 止血门错误码（前端据此分诊「开发中」态）
const APP_FORM_PENDING_CODE: &str = "app_form_pending";
/// 止血门 reason（走既有错误载荷形态 error + reason）；移动端原样渲染，引导用户回
/// APP 内操作
const APP_FORM_PENDING_REASON: &str = "APP 会话该操作走协议通道，开发中——请在 APP 内操作";
/// 止血门审计 result（「开发中」状态对账本可查：refused + 拒绝码，形如 failed:{e}）
const APP_FORM_PENDING_AUDIT_RESULT: &str = "refused:app_form_pending";

/// **ZCode 旧 session-send 的兼容拒绝码（T7.1）**：官方控制接口是唯一写通道——
/// M11 无头门退役后，旧入口在路由/注入/入队之前返回 409，绝不回退终端/CLI。
const ZCODE_OFFICIAL_CONTROL_REQUIRED: &str = "official_control_required";

/// send-info 对 ZCode 的原因文案（前端按 reasonCode 本地化，reason 仅兜底）。
const ZCODE_OFFICIAL_CONTROL_REASON: &str =
    "ZCode 请使用配对后的官方控制接口（旧发送入口不提供终端/无头注入）";

/// 止血门 409 回执（四处写入口共用同一形态：409 + error + reason）
fn app_form_pending_response() -> Response {
    json_no_store(
        StatusCode::CONFLICT,
        serde_json::json!({
            "error": APP_FORM_PENDING_CODE,
            "reason": APP_FORM_PENDING_REASON,
        }),
    )
}

/// 止血门**拒绝臂审计单点**（2026-10-13 复评 S2 抽出；四处写入口共用：
/// `session-mode/switch` / `session-mode/menu` / `session-question/answer` /
/// `session-approve`）。
///
/// 抽出的理由不是行数，而是把「受门拒绝必须留痕」变成**结构约束**：新增第五个受门
/// 写入口时只要调本函数，就不可能漏掉审计行——此前四处各写一遍
/// `endpoint_audit(… "codex" … APP_FORM_PENDING_AUDIT_RESULT)`，口径靠人记，
/// 而账本正是拿 `refused:app_form_pending` 对账的。
///
/// `agent_type` **不设参数**、恒记 `"codex"`：判据单点 [`codex_app_form`] 已保证进入
/// 本函数时 `tool_id() == "codex"`，留参数只会给「传错工具」开口子。
/// `content` / `action` 仍由各端点给出——摘要与成功臂**同源**（见各端点审计契约）。
///
/// 回执**不在此处**：各端点沿用自身统一错误壳（`app_form_pending_response` 或同形的
/// `mode_menu_err`），载荷逐字节一致，故本函数只负责留痕。
fn audit_app_form_pending(
    st: &Arc<RemoteState>,
    device_id: &str,
    device_name: &str,
    session_id: &str,
    content: &str,
    action: &str,
) {
    endpoint_audit(
        st,
        device_id,
        device_name,
        "codex",
        session_id,
        content,
        action,
        APP_FORM_PENDING_AUDIT_RESULT,
    );
}

/// DSH 发送经 dsh_control hub（T10/P1-1c；委派点见 `session_send` ④c）。
///
/// 错误映射：未装配 → 501；校验类（载荷/ID 冲突）→ 400；写门未开 → 503；
/// 其余（宿主未启动/探针失败/授权缺失等环境类）→ 503 + reasonCode（手机端可展示）。
/// 成功（含排队/受理/终态——都是「账本已接单」的诚实状态）→ 200
/// `{"status":"dsh","receipt":{actionId,state,nativeId,reasonCode}}`。
#[allow(clippy::too_many_arguments)]
async fn dsh_send_via_hub(
    st: &Arc<RemoteState>,
    session: &crate::session::Session,
    device_id: &str,
    device_name: &str,
    text: &str,
    action_id: &str,
    queue_only: bool,
    bypass_paused_queue: bool,
    admission: crate::services::dsh_control::production::SendAdmission,
) -> Response {
    use crate::services::dsh_control::error::codes as dsh_codes;
    use crate::services::dsh_control::model::{ActionState, DeviceContext, SendPayload};
    if session.dsh_subagent == Some(true) {
        return json_no_store(
            StatusCode::FORBIDDEN,
            serde_json::json!({"error": "subagent_read_only", "reasonCode": "DSH_SUBAGENT_READONLY"}),
        );
    }
    let hub = Arc::clone(&st.dsh_control);
    if !hub.is_wired() {
        return json_no_store(
            StatusCode::NOT_IMPLEMENTED,
            serde_json::json!({
                "error": "dsh_control_unwired",
                "reasonCode": dsh_codes::UNSUPPORTED,
            }),
        );
    }
    let payload = SendPayload {
        text: text.to_string(),
        receipt_ids: Vec::new(),
        queue_only,
        bypass_paused_queue,
    };
    let device = DeviceContext {
        device_id: device_id.to_string(),
        device_name: device_name.to_string(),
    };
    // P1-A/B2/P1-2（第三轮复审）：自动适配开关经 **RemoteState 注入缝**读取
    // （生产 = DSH 键 remote.dsh_auto_adapt 同一实现；测试注入独立 AtomicBool
    // ——用例间零共享，竞态根治）。spawn_blocking：生产实现读库。
    let source = std::sync::Arc::clone(&st.dsh_auto_adapt_source);
    let auto_adapt = tokio::task::spawn_blocking(move || source())
        .await
        .unwrap_or(true);
    match hub
        .dispatch_session_send_with_admission(
            device,
            &session.id,
            action_id,
            payload,
            auto_adapt,
            session.dsh_instance_id.as_deref(),
            admission,
        )
        .await
    {
        Ok((receipt, replayed)) => {
            // 审计 result 按账本状态（accepted/queued/…），与回执同源。
            let state = match receipt.state {
                ActionState::Reserved => "reserved",
                ActionState::Queued => "queued",
                ActionState::Accepted => "accepted",
                ActionState::Running => "running",
                ActionState::Succeeded => "succeeded",
                ActionState::Rejected => "rejected",
                ActionState::Failed => "failed",
                ActionState::UnknownDelivery => "unknown_delivery",
                ActionState::Cancelled => "cancelled",
            };
            endpoint_audit(
                st,
                device_id,
                device_name,
                "dsh",
                &session.id,
                text,
                "send",
                &format!("dsh:{state}"),
            );
            // B1：replayed = 账本幂等重放（同 ID 同载荷命中既有动作）——duplicate
            // 供 UI 区分「重放既有动作」与「本次新接单」（本条不是新发送）。
            let mut body = serde_json::json!({
                "status": "dsh",
                "receipt": serde_json::to_value(&receipt)
                    .unwrap_or(serde_json::Value::Null),
            });
            if replayed {
                body["duplicate"] = serde_json::Value::Bool(true);
            }
            json_no_store(StatusCode::OK, body)
        }
        Err(e) => {
            endpoint_audit(
                st,
                device_id,
                device_name,
                "dsh",
                &session.id,
                text,
                "send",
                &format!("refused:{}", e.code),
            );
            let status = match e.code {
                dsh_codes::UNSUPPORTED => StatusCode::NOT_IMPLEMENTED,
                dsh_codes::CAPABILITY_DENIED
                | dsh_codes::SESSION_OWNERSHIP_UNPROVEN
                | dsh_codes::INSTANCE_SWITCHED => StatusCode::FORBIDDEN,
                dsh_codes::ACTION_INVALID
                | dsh_codes::ACTION_ID_CONFLICT
                | dsh_codes::ACTION_NOT_FOUND => StatusCode::BAD_REQUEST,
                _ => StatusCode::SERVICE_UNAVAILABLE,
            };
            // P1-A：能力门拒绝时 detail = capability 细分原因（ASCII 机器码，
            // 如 operation_auto_adapt_off——非本机路径，可安全外发）。
            let reason = (e.code == dsh_codes::CAPABILITY_DENIED).then(|| e.detail.clone());
            // M4（复审）：detail 可能含本机路径/PID（identity/授权域错误）——计划
            // §2.2「路径/PID 仅本机」；远程侧只回 reasonCode（移动端按码本地化）。
            let mut body = serde_json::json!({
                "error": e.code,
                "reasonCode": e.code,
            });
            // 当前请求的准入拒绝不能证明另一个同 ID 的请求已经终结。
            if status != StatusCode::BAD_REQUEST {
                body["retrySameAction"] = serde_json::Value::Bool(true);
            }
            if let Some(r) = reason {
                body["reason"] = serde_json::Value::String(r);
            }
            json_no_store(status, body)
        }
    }
}

/// 首次查账和扫描失败后复核共用同一设备、载荷和动作 ID。
async fn replay_dsh_send_at_entry(
    st: &RemoteState,
    req: &SessionSendReq,
    sid: &str,
    device_id: &str,
    device_name: &str,
    scan_failed: bool,
) -> Option<Response> {
    use crate::services::dsh_control::error::codes;
    use crate::services::dsh_control::model::{
        ActionReceipt, ActionState, DeviceContext, SendPayload,
    };
    let action_id = req.action_id.as_deref().filter(|id| !id.is_empty())?;
    if !st.dsh_control.is_wired() {
        return None;
    }
    let dsh_target = req.instance_id.is_some()
        || crate::services::dsh_control::instances::is_native_session_id(sid);
    if scan_failed && !dsh_target {
        return None;
    }
    let result = st
        .dsh_control
        .replay_session_send(
            DeviceContext {
                device_id: device_id.to_owned(),
                device_name: device_name.to_owned(),
            },
            sid,
            action_id,
            SendPayload {
                text: req.text.clone(),
                receipt_ids: Vec::new(),
                queue_only: req.queue_only.unwrap_or(false),
                bypass_paused_queue: req.bypass_paused_queue.unwrap_or(false),
            },
            req.instance_id.as_deref(),
        )
        .await;
    match result {
        Ok(Some(receipt)) => Some(json_no_store(
            StatusCode::OK,
            serde_json::json!({"status":"dsh", "receipt":receipt, "duplicate":true}),
        )),
        Err(error) if error.code == codes::ACTION_ID_CONFLICT => Some(json_no_store(
            StatusCode::BAD_REQUEST,
            serde_json::json!({"error":error.code,"reasonCode":error.code}),
        )),
        Ok(None) if !scan_failed => None,
        _ if dsh_target => {
            // 未取得确定性拒绝。另一路同 ID 请求可能还没写入账本，原 ID 必须可重试。
            let receipt = ActionReceipt {
                action_id: action_id.to_owned(),
                state: ActionState::UnknownDelivery,
                native_id: None,
                reason_code: Some("dsh_admission_unconfirmed".into()),
            };
            Some(json_no_store(
                StatusCode::OK,
                serde_json::json!({"status":"dsh", "receipt":receipt}),
            ))
        }
        _ => Some(json_no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({"error":"internal"}),
        )),
    }
}

/// `session-send` 直发阻塞任务的结束形态（Task 7a 评审 I-B；复审 Major 4 修订）。
///
/// [`crate::inject::queue::FlushReport`] 只表达「投递内核给出的结论」；
/// `spawn_blocking` 任务本身异常（panic/取消）时内核没有结论。两者不能折叠成同一个
/// `Failed(..)` + `item_id=None` 形状：`item_id=None` 同时是「in-flight 守卫让位 →
/// Deferred」的合法形状，折叠后任务异常会被误当成一次本轮真实投递的失败结论。
/// 保留独立变体后，任务异常只写独立审计、回执状态一律交给 B 的持久行
/// （PendingReady → queued / PendingUnknown → unknown / Missing → unknown）——
/// 闭包可能已在异常前写入终端，failed 会诱导用户重发（双发）。
enum DirectSendAttempt {
    /// 投递内核返回了明确报告（含让位 Deferred——此时 `item_id=None` 是合法形状）。
    Reported(crate::inject::queue::FlushReport),
    /// 阻塞任务异常（`JoinError`）：没有可归因到任何队列行的投递结论。
    TaskFailed(String),
}

/// `session-queue/jump` 阻塞投递任务的结束形态（复审 Major 4，仿 `DirectSendAttempt`）。
///
/// jump 闭包持有 in-flight 守卫并执行点名投递；`JoinError` 时任务**可能已在
/// panic/取消前完成注入**（或断连后仍被后台跑完）。因此任务异常既不能折叠成
/// `Deferred`（持久行 `PendingReady` 会回 `queued`，诱导客户端重试 = 双发），
/// 也不能折叠成 `Failed`（已注入却报失败同样诱导重发）。必须显式分流：任务异常
/// 一律回 `unknown`，投递结论只认闭包正常返回的报告 + 持久行状态。
/// `JoinError` 的 panic 文本只进服务端日志（诊断用），**不**随变体携带——远程
/// 回执只给固定错误码与核对提示，不向客户端暴露内部 panic 原文。
enum DirectJumpAttempt {
    /// 投递内核返回了明确报告（含守卫让位/已被消费的 Deferred）。
    Reported(crate::inject::queue::FlushReport),
    /// 阻塞任务异常（`JoinError`）：本次投递是否发生未知，不可按可重试失败处理。
    TaskFailed,
}

/// POST /m/api/v1/session-send（W4 直发/入队分派）：
/// - 缺参 / 空 text / 超 MAX_SEND_CHARS → 400 bad_request；
/// - 设备 cookie 缺失 → 403 防御（gate 已拦，理论不可达）；
/// - 会话不在快照 → 404 no_session；路由判不可注入 → 403 not_injectable（带
///   reasonCode/reason——W1 定位失败语义的前置闸，不入队）；
/// - 可输入态（is_input_ready）→ 入队后即刻 flush_one 直发（jump=false），五态精确
///   映射（P1-4 + D7/T3）：Sent → 200 delivered；Submitted → 200 submitted（已投递
///   未确认中性回执——注入 Ok + 戳未中 + 屏读无滞留草稿 = 消息已被 TUI 收进内部
///   队列，不冒充 delivered 也不误报失败诱导重试，验收问题 #5）；Failed(e) → 200
///   failed{error}（注入失败 / 滞留补回车失败 / 补回车后仍未落盘的真失败回执可重试，
///   W1：失败行已 mark_failed 退出 pending，队列无残留）；
///   Deferred | Suspended → 200 queued（行保持 pending 等会话回来/下个跃迁，语义即
///   排队——Suspended 亦 queued，红·中断挂起不谎报 delivered 也不误报失败）。直发
///   审计按态落 send|queue（flush_one 落账时已并行写 flush 审计——本端点按契约另写
///   send 终态；Submitted 的 send 审计 result=unconfirmed，与确认送达 ok 区分）；
/// - 运行中（is_running 等）→ 留队（黄灯），审计 action=queue，回执 queued+position。
///
/// queueOnly 请求标志（D6 修改重发，语义详见 SessionSendReq::queue_only）：true 时
/// 跳过直发尝试（上述可输入态直发分支整体不触达）强制落留队臂——审计 action=queue、
/// 回执 queued{itemId,position} 与「运行中留队」完全同路径；入队后 flush 循环对该项
/// 与普通队列项同权（转闲按序自动放行），队列存储不携带该标志。缺省/false 行为不变。
///
/// 直发也走队列（先入队再 flush 队首）：与既有 pending 项保持 FIFO 串行
/// （W2 单会话不变量），成功/失败行都退出 pending，队列无残留。
pub async fn session_send(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    listener_owner: Option<axum::Extension<super::server::ListenerOwner>>,
    Json(mut req): Json<SessionSendReq>,
) -> Response {
    // 直发/插队与后台 flush 共用「按原监听代登记」的退出凭据：停服先关门时
    // enter 返回 None，本条保持 pending，不得在停服后开始终端副作用。
    let dispatch_generation = super::server::listener_owner_of(listener_owner);
    // 正文原样保留。动作 ID 与实例 ID 在首次查账前规范化，后续复核沿用同一值。
    let sid = req.session_id.trim().to_owned();
    req.action_id = req.action_id.map(|id| id.trim().to_owned());
    req.instance_id = req.instance_id.map(|id| id.trim().to_owned());
    if sid.is_empty()
        || req.text.trim().is_empty()
        || req.text.chars().count() > MAX_SEND_CHARS
        || req.instance_id.as_deref() == Some("")
    {
        return bad_request();
    }
    let Some((device_id, device_name)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    // 这个值不是认证凭据：它只能把客户端预检绑定到本次已认证设备。
    if let Some(scope) = headers.get("x-tuvis-dsh-retry-scope") {
        if scope.as_bytes() != dsh_retry_device_scope(&device_id).as_bytes() {
            return json_no_store(
                StatusCode::CONFLICT,
                serde_json::json!({ "error": "dsh_retry_scope_changed" }),
            );
        }
    }
    let admission = st
        .dsh_control
        .capture_http_send_admission(req.instance_id.as_deref());
    if let Some(response) =
        replay_dsh_send_at_entry(&st, &req, &sid, &device_id, &device_name, false).await
    {
        return response;
    }
    // ③ 会话查找（spawn_blocking：扫描是重活）+ 路由判定
    let probe_st = st.clone();
    let probe_sid = sid.clone();
    let probe_instance = req.instance_id.clone();
    let probe_agent_type = req.agent_type.clone();
    let (session, pairing_ambiguous) = match tokio::task::spawn_blocking(move || {
        let session = find_request_session_for_send(
            &probe_st,
            &probe_sid,
            probe_instance.as_deref(),
            probe_agent_type.as_deref(),
        );
        // C7：配对不确定集合与快照同段取得（缝 = 运行进程表；生产为 sysinfo 全量
        // 扫描，与 session_source 同为同步重活，不留在 async worker）
        let ambiguous = pairing_ambiguous_set(&probe_st);
        (session, ambiguous)
    })
    .await
    {
        Ok(v) => v,
        Err(e) => {
            log::error!("session-send 会话扫描任务异常: {e}");
            if let Some(response) =
                replay_dsh_send_at_entry(&st, &req, &sid, &device_id, &device_name, true).await
            {
                return response;
            }
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
    };
    let session = match session {
        Ok(Some(session)) => session,
        missing => {
            if let Some(response) =
                replay_dsh_send_at_entry(&st, &req, &sid, &device_id, &device_name, true).await
            {
                return response;
            }
            if matches!(&missing, Err(SessionSendLookupError::Ambiguous)) {
                return json_no_store(
                    StatusCode::CONFLICT,
                    serde_json::json!({
                        "error": "session_ambiguous",
                        "reasonCode": "SESSION_AGENT_TYPE_REQUIRED",
                    }),
                );
            }
            return if matches!(&missing, Ok(None)) && req.instance_id.is_none() {
                json_no_store(
                    StatusCode::NOT_FOUND,
                    serde_json::json!({"error":"no_session"}),
                )
            } else {
                json_no_store(
                    StatusCode::FORBIDDEN,
                    serde_json::json!({"error":"session_ownership_unproven", "reasonCode":"DSH_SESSION_OWNERSHIP_UNPROVEN"}),
                )
            };
        }
    };
    // Tool/配对提示先于在线写策略计算：历史 actionId 回放也要能带同一回执形态。
    let tool = session.agent_type.tool_id().to_string();
    let pairing_hint = pairing_ambiguous.contains(&pairing_key(&tool, &session.project_name));
    // Task 7a：历史认证 actionId 的只读回执必须先于在线写策略。已登记动作按
    // 持久状态回放；无历史才继续走策略门（新写仍受当前策略约束）。
    if let Some(replay) = legacy_replay_response(
        &st,
        &sid,
        &device_id,
        &tool,
        &req.text,
        pairing_hint,
        if tool == "opencode" {
            req.action_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
        } else {
            None
        },
    ) {
        return replay;
    }
    let _policy_permit = match policy::acquire_legacy(&st.store, session.agent_type.clone()) {
        Ok(permit) => permit,
        Err(_) => return legacy_disabled_response(),
    };
    // ③b **ZCode 路由边界（T7.1）**：官方控制接口是唯一写通道——旧 session-send
    //     在路由/注入/入队**之前** 409 兼容拒绝（M11 无头门已退役，绝不让 ZCode
    //     回退终端/CLI 注入）。判据只看会话工具，与形态/pid/平台无关。
    if session.agent_type.tool_id() == "zcode" {
        return json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({ "error": ZCODE_OFFICIAL_CONTROL_REQUIRED }),
        );
    }
    // ④ Codex APP → Desktop IPC control hub：**必须在 H3 门之前交给 hub**——只有
    //    兼容分支受 H3（A 可用时 H3 关闭不挡 IPC）。判据：codex APP 形态 ∧ thread 可
    //    解析。hub 分支内自管 actionId 契约 / desktop_ipc/codex_queued 回执 / 兜底交接
    //    （兜底分支内部再受 H3）。
    // ③.5 任务 8 旧路径防双投屏障：取同会话旧写 read permit（与原生
    //   `select_native_route` 的 write permit 互斥），**持有到本次写入与结果记录
    //   （入队/直发/审计）全部结束**——在飞旧写期间切换路由必须等待，杜绝
    //   「守卫检查后才切路由」的竞态。归属复查在 ⑤ 入队的同一 DB 临界区内。
    // 许可不可失败（M-1）：锁等待不是错误，没有需要兜底的 500 死臂。
    let _native_permit = if session.agent_type.tool_id() == "opencode" {
        Some(st.opencode_native.try_legacy_permit(&sid).await)
    } else {
        None
    };
    // ④ Codex APP → Desktop IPC control hub：**必须在 H3 门之前交给 hub**（H3 与
    //    hub 面无关——S2 起 Desktop 会话没有任何兜底分支）。判据：codex APP 形态 ∧
    //    thread 可解析。hub 分支内自管 actionId 契约 / desktop_ipc/codex_queued 回执 /
    //    NotSent 终态（发到 A 或诚实失败）/ 暂停-越队两道门（native_pending /
    //    queue_paused / grant_consumed）。
    //    **所有 Codex APP 普通消息一律进统一 router**（spec F7/S5）：未知 build/未跟随/
    //    桌面不可达也先经登记→守卫→派发或排队（离线冻结留队等恢复），不得绕过持久
    //    去重；headless 只服务 headless 归属会话（H3 门见 ④b）。
    let hub_route = codex_app_form(&session);
    if hub_route {
        let action_id = req
            .action_id
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        if action_id.is_empty() {
            // 不代造 actionId：重发同 ID 由客户端持有，代造 = 双投风险面
            return json_no_store(
                StatusCode::BAD_REQUEST,
                serde_json::json!({
                    "error": "bad_request",
                    "reasonCode": "action_id_required",
                }),
            );
        }
        return super::codex_ipc::session_send_via_hub(
            &st,
            &session,
            &device_id,
            &device_name,
            &req.text,
            &action_id,
            req.queue_only.unwrap_or(false),
            req.bypass_paused_queue.unwrap_or(false),
        )
        .await;
    }
    // ④c DSH Desktop 会话 → dsh_control hub（T10 既有发送入口接线，复审 P1-1）：
    //    **在终端路由/tool_gate 之前委派**（DSH 会话没有终端注入面——不接线时这里
    //    恒 403 blackbox「dsh 写通道另评」）。actionId 必填（账本幂等键，不代造）；
    //    回执 = Codex 风格 status+actionId，状态如实（queued/accepted/failed/
    //    unknown_delivery），不冒充注入器 success。中文/换行/万字界限由 ① 的
    //    MAX_SEND_CHARS 与载荷透传保证。
    if session.agent_type.tool_id() == "dsh" {
        let action_id = req
            .action_id
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        if action_id.is_empty() {
            return json_no_store(
                StatusCode::BAD_REQUEST,
                serde_json::json!({
                    "error": "bad_request",
                    "reasonCode": "action_id_required",
                }),
            );
        }
        return dsh_send_via_hub(
            &st,
            &session,
            &device_id,
            &device_name,
            &req.text,
            &action_id,
            req.queue_only.unwrap_or(false),
            req.bypass_paused_queue.unwrap_or(false),
            admission,
        )
        .await;
    }
    // ④b H3 无头通道总开关（缺键 = 默认开；显式 "false" 才是用户关闭，非法值判关；
    //    **门在最前**——无头绑定会话先看开关，再看路由判据）。判据单点在
    //    [`headless_blocked`]（路由结论 + 开关；开关经 st.store 缝读取）。
    //    **边界**：终端注入四家恒不受本门影响。
    if headless_blocked(&st, &tool, session.form, session.pid).is_some() {
        return json_no_store(
            StatusCode::FORBIDDEN,
            serde_json::json!({
                "error": "headless_disabled",
                "reason": crate::remote::HEADLESS_DISABLED_REASON,
            }),
        );
    }
    // C7 配对不确定提示（spec §5）：同工具同项目 ≥2 运行进程 → 成功回执附
    // `pairingHint=true`；**不拦截**——投递路径与 status 语义零变化（提示 ≠ 拒绝）。
    // 与表单黄字（C6 ≥1 活跃会话）是两个分层信号：本判据只数运行进程。
    let outcome =
        crate::inject::routing::route(&tool, session.form, session.pid, std::env::consts::OS);
    if let crate::inject::routing::RouteOutcome::NotInjectable {
        reason_code,
        reason,
    } = &outcome
    {
        return json_no_store(
            StatusCode::FORBIDDEN,
            serde_json::json!({
                "error": "not_injectable",
                "reason": reason,
                "reasonCode": reason_code,
            }),
        );
    }
    // 说明：Codex APP 会话在函数入口已由 `codex_app_form` + hub 分支全部截走
    // （见上方「Codex Desktop IPC 发送」），此处**不再保留**兼容直连臂——否则未来一旦
    // 收窄 hub 条件，它会绕过 actionId 账本与持久去重，形成双投面（复审 G-1）。
    // ⑤ 组装（裁决 6 归一在入队时一次完成）+ 入队（FIFO 保序）。
    //
    // 丁T3 裁2：compose_injection 内部**按内容分流**——普通消息 = `{正文} [mobile 设备名]`
    // （签名**后置**），`/` 开头消息 = **裸注入无签名**（前后缀都会破坏命令与参数，问题 8
    // 实锤）。分流为什么放在 compose 内：它是注入文本的唯一组装出口，队列存的就是它的
    // 产物（flush 层无需再判一次，也就不会有「入队形态与投递形态不一致」的漂移面）。
    // 审计 action 由同一判据（`is_slash_message`）给出 slash，见下方
    // [`audit_action_for`] 的职责划分。
    // 签名开关（2026-10-05 用户裁决）：设置「远程消息带设备签名」默认关（省 token；
    // 溯源真源在注入审计页）。经 store.with 走会话自己的库（测试内存库零污染）
    let signature_on = st
        .store
        .with(crate::inject::normalize::message_signature_enabled_conn);
    // 组装单点：只做归一 + 按设置签名（**不再按花名拒绝**——花名安全门在 Windows
    // cmd 垫片的真实 argv 边界，见 `headless::codex::argv_shim_refusal`）。
    let content =
        crate::inject::normalize::compose_injection_flagged(&device_name, &req.text, signature_on);
    // D6 修改重发：queueOnly=true 只跳过 ⑥ 的直发尝试（语义见 SessionSendReq::queue_only
    // 注释），入队与 ⑦ 运行中留队完全同路径同审计口径（action=queue）——flush 循环对
    // queueOnly 项与普通队列项同权（转闲按序自动放行），队列存储不携带该标志
    let queue_only = req.queue_only.unwrap_or(false);
    let now = chrono::Utc::now().timestamp_millis();
    // 任务 8 屏障的第二半：**同一 DB 临界区**内先查原生归属再入旧队列（read permit
    // 已挡住切路由并持到落账，这里的复查挡住一切残余交错）。已归 Native 的会话旧
    // 客户端不得再入队——409 OC_ROUTE_CHANGED，零写出。
    // M-2：归属读取出错**不得**当作「未归原生」（那会静默放旧路径通过）——整个临界区
    // 以 `rusqlite::Result` 出栈，失败一律 500 且零入队。
    // legacy 通道携带 actionId：登记与入队同事务；无 ID 的 B2 仍走原入队路径。
    let legacy_action_id = if tool == "opencode" {
        req.action_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
    } else {
        None
    };
    // Task 7a：managed OpenCode 新登记的**只读**原目标预检必须在任何写入之前完成
    // （零登记、零队列行、零终端副作用）。顺序与既有语义保持一致：
    // 1. 历史 actionId 的持久状态优先（回放/冲突由临界区首段按原语义零写回执）；
    // 2. 无历史的新登记才检查原生归属（保持「已归 Native → 409 OC_ROUTE_CHANGED」
    //    优先于目标/登记拒绝）；
    // 3. 归属未占用才做原目标预检；取不到即 409 OC_ACTION_TARGET_UNAVAILABLE，零写。
    //
    // 非 Windows（macOS 已退役旧路、其它平台按策略门）由平台壳返回 `None`，与
    // 此前 fail-closed 的拒绝面一致。Claude/Codex/Kimi 不产生 `legacy_action_id`，
    // 整段不进入。
    let (legacy_target, legacy_needs_target) = if let Some(action_id) = legacy_action_id.as_deref()
    {
        let known = st.store.with(|c| {
            crate::database::dao::opencode_action_arbitration::legacy_replay_state(
                c, &device_id, &sid, action_id,
            )
        });
        match known {
            Ok(None) => {
                let owned = st
                    .store
                    .with(|c| crate::database::dao::opencode_actions::owns_session_conn(c, &sid));
                match owned {
                    Ok(true) => return super::opencode_native::route_changed_response(),
                    Ok(false) => (
                        legacy_target_preflight_for_platform(&st, &session).await,
                        true,
                    ),
                    Err(e) => {
                        log::warn!(
                            "session-send 原生归属只读检查失败（会话 {sid}）: {e}——按内部错误拒绝"
                        );
                        return json_no_store(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            serde_json::json!({ "error": "internal" }),
                        );
                    }
                }
            }
            // 已有历史或回查歧义：预检不参与（回放/冲突在临界区判定，零写）。
            Ok(Some(_)) | Err(_) => (None, false),
        }
    } else {
        (None, false)
    };
    if legacy_needs_target && legacy_target.is_none() {
        // 无历史且无目标/目标不可证：受控拒绝，不进入后面的 DB 临界区（零写）。
        return json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({
                "error": "OC_ACTION_TARGET_UNAVAILABLE",
                "reasonCode": "OC_ACTION_TARGET_UNAVAILABLE",
                "reason": "legacy action target evidence is unavailable; registration refused without writing",
            }),
        );
    }
    let enqueued = st.store.with(|c| {
        use crate::database::dao::opencode_action_arbitration as arbitration;
        // Task 7a：历史原 ID 回读必须先于当前在线写策略（原生归属/路由切换）。
        // 已登记动作的重放按其持久状态回执，不能被“当前已归 Native”误判成
        // OC_ROUTE_CHANGED；只有**新**动作才走下面的归属门与登记写入。
        if let Some(action_id) = legacy_action_id.as_deref() {
            match arbitration::legacy_replay_state(c, &device_id, &sid, action_id) {
                Ok(Some(replay)) => {
                    let id = replay.queue_id.unwrap_or(0);
                    let payload_matches = id > 0
                        && crate::database::dao::inject_queue::get_conn(c, id)
                            .map(|row| legacy_request_payload_matches(&row.content, &req.text))
                            .unwrap_or(false);
                    let must_replay = matches!(
                        replay.state,
                        arbitration::LegacyState::Dispatching
                            | arbitration::LegacyState::Unconfirmed
                            | arbitration::LegacyState::Cancelled
                    );
                    if !payload_matches && !must_replay {
                        return Ok::<_, rusqlite::Error>((
                            0,
                            0,
                            false,
                            LegacyArbitration::Rejected,
                        ));
                    }
                    let pos = if id > 0 {
                        crate::database::dao::inject_queue::pending_position_conn(c, &sid, id)?
                    } else {
                        0
                    };
                    return Ok((id, pos, false, LegacyArbitration::Duplicate));
                }
                Ok(None) => {}
                Err(e) => {
                    log::warn!(
                        "session-send 历史动作 {} 只读回查失败: {e}——按冲突拒绝",
                        action_id
                    );
                    return Ok((0, 0, false, LegacyArbitration::Rejected));
                }
            }
        }
        if tool == "opencode" && crate::database::dao::opencode_actions::owns_session_conn(c, &sid)?
        {
            return Ok::<_, rusqlite::Error>((0, 0, true, LegacyArbitration::Proceed));
        }
        if let Some(action_id) = legacy_action_id.as_deref() {
            // Task 7a：生产旧路登记入口 `reserve_legacy_with_target`——仲裁、真实
            // `inject_queue` 行与不可变原目标在同一事务写入。目标缺失可证值时
            // 上面的只读预检已受控拒绝（零写）；此处仍按同一结论兜底拒绝。
            let Some(target) = legacy_target.as_ref() else {
                return Ok((0, 0, false, LegacyArbitration::TargetUnavailable));
            };
            let enqueue = arbitration::LegacyEnqueue {
                agent_type: &tool,
                device_name: &device_name,
                content: &content,
                enqueued_at: now,
            };
            // DAO 失败按真实数据库错误上抛（外层 500，事务已整体回滚、零行残留）；
            // 只有 Outcome 的语义拒绝映射成 409。
            match arbitration::reserve_legacy_with_target(
                c, &device_id, &sid, action_id, &enqueue, target,
            )? {
                arbitration::Outcome::Won => {}
                arbitration::Outcome::Existing(arbitration::Channel::Legacy) => {
                    // 同身份全等重放：返回既有队列行与位次（不新增行、不改目标）。
                    let existing =
                        arbitration::legacy_queue_id(c, &device_id, &sid, action_id)?.unwrap_or(0);
                    let pos = if existing > 0 {
                        crate::database::dao::inject_queue::pending_position_conn(
                            c, &sid, existing,
                        )?
                    } else {
                        0
                    };
                    return Ok((existing, pos, false, LegacyArbitration::Duplicate));
                }
                arbitration::Outcome::Existing(arbitration::Channel::Native)
                | arbitration::Outcome::PayloadConflict => {
                    return Ok((0, 0, false, LegacyArbitration::Rejected));
                }
            }
            let id = arbitration::legacy_queue_id(c, &device_id, &sid, action_id)?.unwrap_or(0);
            if id <= 0 {
                return Ok((0, 0, false, LegacyArbitration::Rejected));
            }
            let pos = crate::database::dao::inject_queue::pending_position_conn(c, &sid, id)?;
            return Ok((id, pos, false, LegacyArbitration::Proceed));
        }
        let id = if tool == "opencode" {
            arbitration::enqueue_without_id(c, &device_id, &sid, &tool, &device_name, &content)?
        } else {
            crate::database::dao::inject_queue::enqueue_conn(
                c,
                &sid,
                &tool,
                &device_id,
                &device_name,
                &content,
                now,
            )
        };
        let pos = crate::database::dao::inject_queue::pending_position_conn(c, &sid, id)?;
        Ok((id, pos, false, LegacyArbitration::Proceed))
    });
    let (item_id, position, route_changed, arbitration) = match enqueued {
        Ok(v) => v,
        Err(e) => {
            log::error!("session-send 旧队列入队临界区失败（会话 {sid}）: {e}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
    };
    if route_changed {
        return super::opencode_native::route_changed_response();
    }
    match arbitration {
        LegacyArbitration::TargetUnavailable => {
            return json_no_store(
                StatusCode::CONFLICT,
                serde_json::json!({
                    "error": "OC_ACTION_TARGET_UNAVAILABLE",
                    "reasonCode": "OC_ACTION_TARGET_UNAVAILABLE",
                    "reason": "legacy action target evidence is unavailable; registration refused without writing",
                }),
            );
        }
        LegacyArbitration::Rejected => {
            return json_no_store(
                StatusCode::CONFLICT,
                serde_json::json!({
                    "error": "OC_ACTION_CONFLICT",
                    "reasonCode": "OC_ACTION_CONFLICT",
                    "reason": "action already reserved by another channel or with a different payload",
                }),
            );
        }
        LegacyArbitration::Duplicate => {
            if item_id == 0 {
                return json_no_store(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({ "error": "internal" }),
                );
            }
            use crate::database::dao::opencode_action_arbitration::{
                legacy_replay_state, LegacyState,
            };
            let replay = st.store.with(|c| {
                let replay = legacy_replay_state(
                    c,
                    &device_id,
                    &sid,
                    legacy_action_id.as_deref().unwrap_or(""),
                )?;
                let position =
                    crate::database::dao::inject_queue::pending_for_session_conn(c, &sid)
                        .iter()
                        .position(|row| row.id == item_id)
                        .map(|index| index + 1);
                Ok::<_, rusqlite::Error>((replay, position))
            });
            let body = match replay {
                Ok((Some(replay), position)) if replay.queue_id == Some(item_id) => {
                    match replay.state {
                        LegacyState::Sent => Some(
                            serde_json::json!({"status":"delivered", "itemId":item_id, "pairingHint":pairing_hint}),
                        ),
                        LegacyState::Submitted => Some(
                            serde_json::json!({"status":"submitted", "itemId":item_id, "pairingHint":pairing_hint}),
                        ),
                        LegacyState::Queued if position.is_some() => Some(
                            serde_json::json!({"status":"queued", "itemId":item_id, "position":position, "pairingHint":pairing_hint}),
                        ),
                        _ => None,
                    }
                }
                _ => None,
            };
            return match body {
                Some(body) => json_no_store(StatusCode::OK, body),
                None => json_no_store(
                    StatusCode::CONFLICT,
                    serde_json::json!({
                        "error":"OC_ACTION_CONFLICT", "reasonCode":"OC_ACTION_UNKNOWN",
                        "reason":"action was cancelled or requires verification"
                    }),
                ),
            };
        }
        LegacyArbitration::Proceed => {}
    }
    if item_id == 0 {
        // DAO 写失败哨兵（enqueue_conn 失败返回 0 并 log）：不下发 delivered 谎报
        return json_no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({ "error": "internal" }),
        );
    }
    let queued = serde_json::json!({
        "status": "queued",
        "itemId": item_id,
        "position": position,
    });
    // ⑥ 可输入态 → 直发（flush_one 投递内核，jump=false；in-flight 守卫与 flush 循环共用，
    //    防同会话并发双投）。守卫与投递同生命周期于 spawn_blocking 闭包内（fff9c29 flush
    //    循环事件臂同款，F1 断连双投修复）——handler 断连（弱网/隧道掐断慢投递）不再
    //    提前释放守卫，detached 投递期间新触发经 INFLIGHT 互斥让位。
    //    D6：queueOnly=true 时整个分支不触达（in-flight 守卫取用、五态回执映射、
    //    send/unconfirmed/failed 直发审计全部跳过），直接落 ⑦ 入队路径
    //
    //    2026-10-04 屏读兜底（仅 claude）：黄态（Thinking/Processing）一律入队，但
    //    文件推导状态可能落后于真实终端（实测形态：回合以「工具被拒+中断标记」收尾后
    //    终端已空闲，看板仍黄 → 消息误入队且 flush 等不到可输入态，队首滞留）。兜底 =
    //    复用插队路径的稳定闸 `poll_turn_stopped`（`esc to interrupt` 忙锚连续 2 拍
    //    缺席 = 回合真停）：屏上真空闲 → 视为可直发；真忙 / 屏读不可用 → 维持入队
    //    （保守）。仅 claude——忙锚是 claude 账本槽（TURN_STATE），其他工具未取证
    //    不出手。对话框在场的危险性由 flush_one 既有的 dialog_probe 守卫兜住（在场
    //    即 Suspend），不会把字打进对话框。
    let mut input_ready = crate::inject::queue::is_input_ready(&session.status);
    if !queue_only && !input_ready && tool == "claude" {
        let probe_st = st.clone();
        let probe_tool = tool.clone();
        let probe_pid = session.pid;
        input_ready = policy::spawn_blocking(_policy_permit.clone(), move || {
            matches!(
                crate::inject::confirm::poll_turn_stopped(
                    crate::inject::timing::poll_rounds(
                        crate::inject::timing::TURN_STOP_POLL_TOTAL_MS,
                    ),
                    || (probe_st.screen_probe)(&probe_tool, probe_pid),
                    || {
                        std::thread::sleep(std::time::Duration::from_millis(
                            crate::inject::timing::POLL_STEP_MS,
                        ));
                    },
                ),
                crate::inject::confirm::TurnStopPoll::Stopped { .. },
            )
        })
        .await
        .unwrap_or_else(|e| {
            log::warn!("session-send 屏读兜底任务异常: {e}");
            false
        });
        if input_ready {
            log::info!(
                "session-send 屏读兜底：状态 {:?} 非可输入但屏上回合已停（忙锚连续缺席）→ 直发（pid={probe_pid}）",
                session.status
            );
        }
    }
    if !queue_only && input_ready {
        // 提交前先按原监听代登记退出凭据：DrainWork 不会在「已提交但阻塞闭包尚未
        // 开始」时读到 0；该代已关门则本条保持 queued，不开始终端副作用。
        let Some(dispatch_exit) =
            crate::inject::queue::DispatchExitGuard::enter(dispatch_generation)
        else {
            return json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "queued",
                    "itemId": item_id,
                    "position": position,
                }),
            );
        };
        let flush_st = st.clone();
        let flush_sid = sid.clone();
        let flush_tool = tool.clone();
        let report = match policy::spawn_blocking(_policy_permit.clone(), move || {
            // 凭据随阻塞闭包持有到整个生命周期结束（含可能已提交的投递）。
            let _exit = dispatch_exit;
            // 守卫必须是闭包第一条语句：宿主与投递同栈，handler future 因断连被 drop
            // 也不会提前释放——detached 旧投递全程占位，新触发取不到名额即让位
            let Some(_guard) = crate::inject::queue::try_acquire_inflight(&flush_sid) else {
                // flush 循环 / detached 旧投递正在投递该会话：本条保持入队（进行中的
                // 那次已覆盖该会话队首，下一跃迁接力本条）——不谎报 delivered
                return crate::inject::queue::FlushReport {
                    outcome: crate::inject::queue::FlushOutcome::Deferred,
                    item_id: None,
                };
            };
            crate::inject::queue::flush_one_reporting_production_for_tool(
                &flush_st,
                &flush_sid,
                &flush_tool,
                false,
            )
        })
        .await
        {
            Ok(report) => DirectSendAttempt::Reported(report),
            Err(e) => {
                log::error!("session-send 直发任务异常: {e}");
                DirectSendAttempt::TaskFailed("RAPI_INTERNAL_TASK: 内部任务异常".to_string())
            }
        };
        // Task 7a 评审 I-B（复审 Major 4 修订）：阻塞任务本身异常时没有任何「本次
        // 实际处理了哪一行」的结论（`item_id=None` 不能区分「守卫让位」与「任务崩
        // 了」）。分类：
        // 1) 守卫让位 / Deferred / Suspended（`Reported` 且 `item_id=None`）→ 走
        //    下方「B 仍 PendingReady → queued」的持久状态兜底；
        // 2) 任务异常（`TaskFailed`）→ **不得直接回 failed**：阻塞闭包可能在
        //    panic/取消前已把正文写进终端（或已提交后丢回执），failed 会诱导用户
        //    重发 = 双发。非 OpenCode 只额外写一条独立审计
        //    （result=failed:RAPI_INTERNAL_TASK，说明「内部任务异常」这一事实），
        //    回执状态与 OpenCode 一样由 B 的持久行决定（PendingReady → queued /
        //    PendingUnknown → unknown / Missing → unknown / Sent → submitted）；
        //    不变量：只按持久行决定回执，不把任务异常当可重试失败，也不把任何 A
        //    的 FlushOutcome 归给 B（占位报告 `item_id=None` 不会被下方「本次处理
        //    的就是 B」分支消费）；
        // 3) 本次实际处理的就是 B（`Reported` 且 `item_id=Some(item_id)`）→ 走下方
        //    既有 outcome 映射。
        let report = match report {
            DirectSendAttempt::Reported(report) => report,
            DirectSendAttempt::TaskFailed(error) => {
                if tool != "opencode" {
                    // 独立审计只陈述任务自身异常，不是 B 的投递结论。
                    endpoint_audit(
                        &st,
                        &device_id,
                        &device_name,
                        &tool,
                        &sid,
                        &content,
                        audit_action_for(&req.text, "send"),
                        &format!("failed:{error}"),
                    );
                }
                crate::inject::queue::FlushReport {
                    outcome: crate::inject::queue::FlushOutcome::Failed(error),
                    item_id: None,
                }
            }
        };
        // Task 7a：B 的回执**只依据 B 自己的持久状态**。本次 flush 可能实际发送
        // 的是队首 A（B 触发 A），也可能 B 已被并发投递/撤回；绝不能把 A 的
        // FlushOutcome 套到 B 上，更不能据此写 B 的成功审计。
        let (b_state, b_position) = match st.store.with(|conn| {
            crate::database::dao::inject_queue::queue_item_view_conn(conn, &sid, item_id)
        }) {
            Ok(view) => view,
            Err(e) => {
                log::warn!("session-send 读取队列项 {item_id} 状态失败: {e}");
                return json_no_store(
                    StatusCode::OK,
                    serde_json::json!({
                        "status": "unknown",
                        "itemId": item_id,
                        "error": format!("QUEUE_DELIVERY_UNKNOWN: 队列项状态读取失败：{e}"),
                    }),
                );
            }
        };
        // 本次确实选中了 B，但 B 仍显示 ready——结算/状态不一致，不得回 queued。
        if report.item_id == Some(item_id)
            && b_state == crate::database::dao::inject_queue::QueueItemState::PendingReady
            && matches!(
                &report.outcome,
                crate::inject::queue::FlushOutcome::Sent
                    | crate::inject::queue::FlushOutcome::Submitted
                    | crate::inject::queue::FlushOutcome::Failed(_)
                    | crate::inject::queue::FlushOutcome::NotDelivered(_)
            )
        {
            return json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "unknown",
                    "itemId": item_id,
                    "error": "QUEUE_DELIVERY_UNKNOWN: 派发已尝试但队列项未落结算",
                }),
            );
        }
        // 非 OpenCode：本次 flush 实际处理的就是 B 时，恢复 HEAD 的 outcome 回执
        // 语义（Sent→delivered / Submitted→submitted / Failed→failed /
        // Deferred→queued）。持久行只有 sent_at 一个成功终态，无法区分
        // Sent/Submitted，不能拿来替代本次确认结论。
        if report.item_id == Some(item_id) && tool != "opencode" {
            return match &report.outcome {
                crate::inject::queue::FlushOutcome::Sent => {
                    endpoint_audit(
                        &st,
                        &device_id,
                        &device_name,
                        &tool,
                        &sid,
                        &content,
                        audit_action_for(&req.text, "send"),
                        "ok",
                    );
                    json_no_store(
                        StatusCode::OK,
                        serde_json::json!({
                            "status": "delivered",
                            "itemId": item_id,
                            "pairingHint": pairing_hint,
                        }),
                    )
                }
                crate::inject::queue::FlushOutcome::Submitted => {
                    endpoint_audit(
                        &st,
                        &device_id,
                        &device_name,
                        &tool,
                        &sid,
                        &content,
                        audit_action_for(&req.text, "send"),
                        "unconfirmed",
                    );
                    json_no_store(
                        StatusCode::OK,
                        serde_json::json!({ "status": "submitted", "itemId": item_id }),
                    )
                }
                crate::inject::queue::FlushOutcome::Failed(e) => {
                    endpoint_audit(
                        &st,
                        &device_id,
                        &device_name,
                        &tool,
                        &sid,
                        &content,
                        audit_action_for(&req.text, "send"),
                        &format!("failed:{e}"),
                    );
                    json_no_store(
                        StatusCode::OK,
                        serde_json::json!({
                            "status": "failed",
                            "itemId": item_id,
                            "error": e,
                        }),
                    )
                }
                crate::inject::queue::FlushOutcome::NotDelivered(reason) => {
                    endpoint_audit(
                        &st,
                        &device_id,
                        &device_name,
                        &tool,
                        &sid,
                        &content,
                        audit_action_for(&req.text, "send"),
                        &format!("aborted:{reason}"),
                    );
                    json_no_store(
                        StatusCode::OK,
                        serde_json::json!({
                            "status": "failed",
                            "itemId": item_id,
                            "error": format!(
                                "QUEUE_NOT_DELIVERED: 未投递：{reason}，请人工确认"
                            ),
                        }),
                    )
                }
                crate::inject::queue::FlushOutcome::Deferred
                | crate::inject::queue::FlushOutcome::Suspended => {
                    endpoint_audit(
                        &st,
                        &device_id,
                        &device_name,
                        &tool,
                        &sid,
                        &content,
                        audit_action_for(&req.text, "queue"),
                        "ok",
                    );
                    json_no_store(
                        StatusCode::OK,
                        serde_json::json!({
                            "status": "queued",
                            "itemId": item_id,
                            "position": b_position,
                        }),
                    )
                }
            };
        }
        return match b_state {
            crate::database::dao::inject_queue::QueueItemState::Missing => json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "unknown",
                    "itemId": item_id,
                    "error": "QUEUE_DELIVERY_UNKNOWN: 队列项已不在持久队列，无法确认结果",
                }),
            ),
            crate::database::dao::inject_queue::QueueItemState::PendingReady => json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "queued",
                    "itemId": item_id,
                    "position": b_position,
                }),
            ),
            crate::database::dao::inject_queue::QueueItemState::PendingUnknown => {
                // A 的错误串只允许在 report 实际处理的就是 B 时引用；A 的失败
                // 不得冒充 B 的原因。
                let error = if report.item_id == Some(item_id) {
                    match &report.outcome {
                        crate::inject::queue::FlushOutcome::Failed(e) => e.clone(),
                        _ => format!(
                            "QUEUE_DELIVERY_UNKNOWN: 队列项 {item_id} 已认领/冻结但尚未结算"
                        ),
                    }
                } else {
                    format!("QUEUE_DELIVERY_UNKNOWN: 队列项 {item_id} 已认领/冻结但尚未结算")
                };
                endpoint_audit(
                    &st,
                    &device_id,
                    &device_name,
                    &tool,
                    &sid,
                    &content,
                    audit_action_for(&req.text, "send"),
                    "unconfirmed",
                );
                json_no_store(
                    StatusCode::OK,
                    serde_json::json!({
                        "status": "unknown",
                        "itemId": item_id,
                        "error": error,
                    }),
                )
            }
            crate::database::dao::inject_queue::QueueItemState::Sent => {
                // 非 OpenCode 的 sent_at 不区分 Sent/Submitted；本次请求没有实际
                // 处理 B（B 由并发路径结算）时只能给中性 submitted，不能冒充本请求
                // 已确认送达。
                if tool != "opencode" {
                    endpoint_audit(
                        &st,
                        &device_id,
                        &device_name,
                        &tool,
                        &sid,
                        &content,
                        audit_action_for(&req.text, "send"),
                        "unconfirmed",
                    );
                    return json_no_store(
                        StatusCode::OK,
                        serde_json::json!({ "status": "submitted", "itemId": item_id }),
                    );
                }
                endpoint_audit(
                    &st,
                    &device_id,
                    &device_name,
                    &tool,
                    &sid,
                    &content,
                    audit_action_for(&req.text, "send"),
                    "ok",
                );
                json_no_store(
                    StatusCode::OK,
                    serde_json::json!({
                        "status": "delivered",
                        "itemId": item_id,
                        "pairingHint": pairing_hint,
                    }),
                )
            }
            crate::database::dao::inject_queue::QueueItemState::Submitted => {
                endpoint_audit(
                    &st,
                    &device_id,
                    &device_name,
                    &tool,
                    &sid,
                    &content,
                    audit_action_for(&req.text, "send"),
                    "unconfirmed",
                );
                json_no_store(
                    StatusCode::OK,
                    serde_json::json!({ "status": "submitted", "itemId": item_id }),
                )
            }
            crate::database::dao::inject_queue::QueueItemState::Failed(reason) => {
                endpoint_audit(
                    &st,
                    &device_id,
                    &device_name,
                    &tool,
                    &sid,
                    &content,
                    audit_action_for(&req.text, "send"),
                    &format!("failed:{reason}"),
                );
                json_no_store(
                    StatusCode::OK,
                    serde_json::json!({
                        "status": "failed",
                        "itemId": item_id,
                        "error": reason,
                    }),
                )
            }
        };
    }
    // ⑦ 运行中（黄灯）→ 留队等下一可输入态（D6：queueOnly=true 的可输入态会话
    //    也落此臂——审计 action=queue 与「运行中留队」同口径，回执同 queued{itemId,position}）
    endpoint_audit(
        &st,
        &device_id,
        &device_name,
        &tool,
        &sid,
        &content,
        audit_action_for(&req.text, "queue"),
        "ok",
    );
    json_no_store(StatusCode::OK, queued)
}

/// routing Channel → wire 小写字符串（枚举未派生 serde，端点侧手工映射防漂移）。
/// 无头通道名经 `HeadlessKind::wire_name()`——与审计 channel 列同源。
/// 历史 actionId 的 payload 身份比较：从原队列内容剥掉**注册时**的设备签名，
/// 与本次原请求正文（换行归一）比较——不受当前签名设置变化影响。
fn legacy_request_payload_matches(stored_content: &str, request_text: &str) -> bool {
    crate::inject::normalize::strip_mobile_signature(stored_content)
        == crate::inject::normalize::normalize_newlines(request_text)
}
/// Task 7a：**只读**原目标预检（managed OpenCode 旧路新登记专用，零写、零终端副作用）。
///
/// 数据来源只允许上游真实事实，逐项 fail-closed：
/// 1. 观察注册表里该会话**当前打开**的窗口身份（pid + 插件 boot + 进程创建时刻），
///    且与新鲜快照卡片 pid 一致、进程创建时刻仍与实时值相同；
/// 2. 登记发现链（`discovery::discover` + 认证读 `/api/info` + `bind_session`）取得
///    已登记服务代际与原生会话目录/projectID（服务 pid、启动毫秒、版本、origin 互证）；
/// 3. 服务进程实时创建时刻（FILETIME）与启动毫秒必须可读；
/// 4. 窗口 argv 必须是**不带** `--server` 的普通形态（显式连接形态在本任务允许的
///    文件面内没有独立归属证明，保守拒绝，不猜一个形态）；
/// 5. 当前持久路由（状态 + 版本）原样冻结；缺失即「已证缺失」，不补默认值。
///
/// 任一环节缺失/不可读 → `None`。返回的目标是登记时冻结的事实快照；是否允许首次
/// 终端副作用由派发链在认领前再按存表目标与现行控制台/服务代际复核。
#[cfg(windows)]
pub(crate) async fn legacy_target_preflight(
    st: &Arc<RemoteState>,
    session: &crate::session::Session,
) -> Option<crate::database::dao::opencode_action_arbitration::LegacyTarget> {
    use crate::database::dao::opencode_action_arbitration::LegacyTarget;
    use crate::services::opencode_native::{codes, discovery, NativeClient, NativeError};

    if session.agent_type != crate::session::AgentType::OpenCode || session.pid == 0 {
        return None;
    }
    let state_file = st.opencode_native.registration_file().to_path_buf();
    let hub = Arc::clone(&st.opencode_native);
    let sid = session.id.clone();
    let card_pid = session.pid;
    // 阻塞证据面一次取齐（观察注册表 + 进程事实 + 登记文件 + argv），绝不占 async 线程。
    let blocking = tokio::task::spawn_blocking(move || -> Option<FrozenLegacyEvidence> {
        // ① 当前打开窗口：唯一匹配卡片 pid，且实例创建时刻与实时值一致。
        let windows = hub.windows_opened_sessions(Some(&sid));
        let mut matches = windows.into_iter().filter(|window| window.pid == card_pid);
        let window = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        let boot = window.boot.clone().filter(|value| !value.is_empty())?;
        if crate::services::opencode_native::process_creation(window.pid)
            != Some(window.process_creation)
        {
            return None;
        }
        let window_started_at_ms =
            crate::monitor::opencode_observation::production_process_fact(window.pid)?;
        // ② 窗口 argv 必须是普通形态：显式 `--server` 形态在本任务允许的文件面内
        //    没有独立归属证明，保守拒绝，不猜一个形态。
        if !windows_window_is_plain_launch(window.pid) {
            return None;
        }
        // ③ 登记发现链：只接受已登记服务形态；端点/版本/pid 由随后的认证读互证。
        let input = crate::services::opencode_native::DiscoveryInput {
            state_file,
            home: std::path::PathBuf::new(),
        };
        let descriptor = discovery::discover(
            &input,
            &|path| {
                std::fs::read(path).map_err(|_| {
                    NativeError::new(
                        codes::OC_SERVICE_NOT_REGISTERED,
                        "opencode background service is not registered",
                    )
                })
            },
            &crate::monitor::opencode_observation::production_process_fact,
        )
        .ok()?;
        if descriptor.explicit {
            return None;
        }
        if crate::monitor::opencode_observation::production_process_fact(descriptor.runtime.pid)
            != Some(descriptor.runtime.started_at_ms)
        {
            return None;
        }
        let service_creation =
            crate::services::opencode_native::process_creation(descriptor.runtime.pid)?;
        Some(FrozenLegacyEvidence {
            descriptor,
            boot,
            window_pid: window.pid,
            window_started_at_ms,
            window_creation: window.process_creation,
            service_creation,
        })
    })
    .await
    .ok()
    .flatten()?;
    let FrozenLegacyEvidence {
        descriptor,
        boot,
        window_pid,
        window_started_at_ms,
        window_creation,
        service_creation,
    } = blocking;
    // ④ 认证读 `/api/info` + 原会话，双向核对会话 id/目录，并取 projectID。
    let client = NativeClient::new(descriptor.clone()).ok()?;
    let info = client.read_json(OPENCODE_INFO_PATH, &[]).await.ok()?;
    let session_id = segment_for_read(&session.id)?;
    let native = client
        .read_json(&format!("/api/session/{session_id}"), &[])
        .await
        .ok()?;
    let target = discovery::bind_session(session, &descriptor, &info, &native).ok()?;
    let native_object = native
        .get("data")
        .filter(|value| value.is_object())
        .unwrap_or(&native);
    let project_id = native_object
        .get("projectID")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .filter(|value| !value.trim().is_empty());
    // ⑤ 现行持久路由只读冻结（状态 + 版本一起，不单取其一）。锁忙/读失败不是
    //    「已证无路由」，一律按无证拒绝。
    let route = match st
        .store
        .try_with(|conn| crate::database::dao::opencode_actions::route_conn(conn, &session.id))
    {
        Some(Ok(route)) => route,
        _ => return None,
    };
    let (route_state, route_version) = match route {
        Some(route) => (Some(route.route_state), Some(route.route_version)),
        None => (None, None),
    };
    Some(LegacyTarget {
        service_id: descriptor.runtime.service_id.clone(),
        runtime_pid: i64::from(descriptor.runtime.pid),
        runtime_started_at_ms: descriptor.runtime.started_at_ms,
        service_creation: i64::try_from(service_creation).ok()?,
        window_pid: i64::from(window_pid),
        window_started_at_ms,
        window_creation: i64::try_from(window_creation).ok()?,
        window_boot: Some(boot),
        // 已证普通登记形态（argv 与 `descriptor.explicit` 双重确认）。
        launch_form: "managed".to_owned(),
        topology: "registered".to_owned(),
        directory: target.directory.to_string_lossy().into_owned(),
        project_id,
        route_state,
        route_version,
    })
}

/// 只读预检在阻塞段取齐的证据（全部来自真实来源，不含口令）。
#[cfg(windows)]
struct FrozenLegacyEvidence {
    descriptor: crate::services::opencode_native::ServiceDescriptor,
    boot: String,
    window_pid: u32,
    window_started_at_ms: i64,
    window_creation: u64,
    service_creation: u64,
}

/// 平台分发壳：非 Windows 没有「原窗控制台 + 观察注册表」这一证据面，返回 `None`
/// （调用方按无目标受控拒绝）；Windows 走本文件的只读预检。
#[cfg(windows)]
async fn legacy_target_preflight_for_platform(
    st: &Arc<RemoteState>,
    session: &crate::session::Session,
) -> Option<crate::database::dao::opencode_action_arbitration::LegacyTarget> {
    legacy_target_preflight(st, session).await
}

#[cfg(not(windows))]
async fn legacy_target_preflight_for_platform(
    _st: &Arc<RemoteState>,
    _session: &crate::session::Session,
) -> Option<crate::database::dao::opencode_action_arbitration::LegacyTarget> {
    None
}

/// 原生只读接口常量（与 `opencode_native::projection` 内同名字面量一致；端点层只读
/// 预检独立持一份，避免把 projection 私有常量面扩大）。
#[cfg(windows)]
const OPENCODE_INFO_PATH: &str = "/api/info";

/// 会话 id 仅允许 `[A-Za-z0-9_-]`（与原生路径校验同口径；非法即无证）。
#[cfg(windows)]
fn segment_for_read(raw: &str) -> Option<&str> {
    let valid = !raw.is_empty()
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    valid.then_some(raw)
}

/// 窗口 argv 是否为**普通**启动形态：进程可读、命令行为空即无证；`--` 之前出现
/// `--server`/`--server=` 即显式形态 → 拒绝。
#[cfg(windows)]
fn windows_window_is_plain_launch(pid: u32) -> bool {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    let mut system = System::new();
    let pid = Pid::from_u32(pid);
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    let Some(process) = system.process(pid) else {
        return false;
    };
    if process.cmd().is_empty() {
        return false;
    }
    !process
        .cmd()
        .iter()
        .skip(1)
        .take_while(|arg| arg.to_string_lossy() != "--")
        .any(|arg| {
            let arg = arg.to_string_lossy();
            arg == "--server" || arg.starts_with("--server=")
        })
}

/// Task 7a：在线写策略拒绝（`policy::acquire_legacy` Err）之前的**只读**历史
/// actionId 回放。只有已登记动作才返回响应；无历史/无 actionId → None，让调用方
/// 维持原策略拒绝。payload 不一致按冲突；未知状态按 OC_ACTION_UNKNOWN。
fn legacy_replay_response(
    st: &Arc<RemoteState>,
    sid: &str,
    device_id: &str,
    tool: &str,
    request_text: &str,
    pairing_hint: bool,
    action_id: Option<&str>,
) -> Option<Response> {
    let action_id = action_id?;
    if tool != "opencode" {
        return None;
    }
    use crate::database::dao::opencode_action_arbitration::{self as arbitration, LegacyState};
    let read = st.store.with(|c| -> rusqlite::Result<_> {
        let replay = arbitration::legacy_replay_state(c, device_id, sid, action_id)?;
        let Some(replay) = replay else {
            return Ok((None, 0, false));
        };
        let id = replay.queue_id.unwrap_or(0);
        let payload_matches = id > 0
            && crate::database::dao::inject_queue::get_conn(c, id)
                .map(|row| legacy_request_payload_matches(&row.content, request_text))
                .unwrap_or(false);
        let position = if id > 0 {
            crate::database::dao::inject_queue::pending_position_conn(c, sid, id)?
        } else {
            0
        };
        Ok((Some(replay), position, payload_matches))
    });
    match read {
        Ok((None, _, _)) => None,
        Ok((Some(replay), position, payload_matches)) => {
            let must_replay = matches!(
                replay.state,
                LegacyState::Dispatching | LegacyState::Unconfirmed | LegacyState::Cancelled
            );
            if !payload_matches && !must_replay {
                return Some(json_no_store(
                    StatusCode::CONFLICT,
                    serde_json::json!({
                        "error": "OC_ACTION_CONFLICT",
                        "reasonCode": "OC_ACTION_CONFLICT",
                        "reason": "action already reserved by another channel or with a different payload",
                    }),
                ));
            }
            let item_id = replay.queue_id.unwrap_or(0);
            match replay.state {
                LegacyState::Sent => Some(json_no_store(
                    StatusCode::OK,
                    serde_json::json!({
                        "status": "delivered",
                        "itemId": item_id,
                        "pairingHint": pairing_hint,
                    }),
                )),
                LegacyState::Submitted => Some(json_no_store(
                    StatusCode::OK,
                    serde_json::json!({
                        "status": "submitted",
                        "itemId": item_id,
                        "pairingHint": pairing_hint,
                    }),
                )),
                LegacyState::Queued if position > 0 => Some(json_no_store(
                    StatusCode::OK,
                    serde_json::json!({
                        "status": "queued",
                        "itemId": item_id,
                        "position": position,
                        "pairingHint": pairing_hint,
                    }),
                )),
                _ => Some(json_no_store(
                    StatusCode::CONFLICT,
                    serde_json::json!({
                        "error": "OC_ACTION_CONFLICT",
                        "reasonCode": "OC_ACTION_UNKNOWN",
                        "reason": "action requires verification",
                    }),
                )),
            }
        }
        Err(e) => {
            log::warn!("历史动作 {action_id} 只读回查失败: {e}——按未知冲突拒绝");
            Some(json_no_store(
                StatusCode::CONFLICT,
                serde_json::json!({
                    "error": "OC_ACTION_CONFLICT",
                    "reasonCode": "OC_ACTION_UNKNOWN",
                    "reason": "action requires verification",
                }),
            ))
        }
    }
}

fn channel_wire(c: &crate::inject::routing::Channel) -> &'static str {
    use crate::inject::routing::Channel;
    match c {
        Channel::Tmux => "tmux",
        Channel::Iterm2 => "iterm2",
        Channel::TerminalApp => "terminal_app",
        Channel::WindowsConsole => "windows_console",
        Channel::Headless(kind) => kind.wire_name(),
    }
}

/// routing Visibility → wire 字符串（与移动端 SendInfo 联合类型对齐）
fn visibility_wire(v: &crate::inject::routing::Visibility) -> &'static str {
    use crate::inject::routing::Visibility;
    match v {
        Visibility::Realtime => "realtime",
        Visibility::AfterRefresh => "after_refresh",
    }
}

/// Codex APP 会话的 send-info 主体（Desktop IPC 通道；channels/visibility 由路由表
/// 原样透出，与 session-send 实发口径同源——S2 起 APP 会话唯一的发送通道）。
fn hub_send_info_body(session: &crate::session::Session) -> serde_json::Value {
    let outcome = crate::inject::routing::route(
        session.agent_type.tool_id(),
        session.form,
        session.pid,
        std::env::consts::OS,
    );
    match outcome {
        crate::inject::routing::RouteOutcome::Injectable {
            candidates,
            visibility,
        } => serde_json::json!({
            "injectable": true,
            "channels": candidates.iter().map(channel_wire).collect::<Vec<_>>(),
            "visibility": visibility_wire(&visibility),
        }),
        // 不可达（Desktop 不在场等）：路由表无可注入候选——Desktop IPC 会话如实保守
        // 回首选档（真发以服务端守卫为准，此处只是输入区可用性展示）
        crate::inject::routing::RouteOutcome::NotInjectable {
            reason_code,
            reason,
        } => serde_json::json!({
            "injectable": false,
            "reasonCode": reason_code,
            "reason": reason,
        }),
    }
}

/// S2 send-info 理由码 [`NATIVE_PENDING_REASON`]（单一出处 =
/// `services::codex_control::router`）的用户可读文案（手机端原样渲染）。
pub(crate) const NATIVE_PENDING_REASON_ZH: &str =
    "桌面有待处理的审批或提问，请先在桌面处理，或打断当前回合后再发送";

/// GET /m/api/v1/session-send-info?session_id=（W4 输入区可用性矩阵）：
/// 会话不在快照 → 404 no_session；路由判定 → 200 {injectable, channels, visibility}
/// 或 {injectable:false, reasonCode, reason}。快照是同步阻塞扫描，spawn_blocking 包裹。
pub async fn session_send_info(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(sid) = params
        .get("session_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return bad_request();
    };
    // R05（复审 P2）：send-info 按实例限定定位（缺 instanceId 且快照唯一 → 兼容；
    // 多义 → 归属不明拒绝）。
    let instance = params
        .get("instanceId")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let agent_type = params
        .get("agentType")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    #[cfg(windows)]
    if let Some(identity) = params.get("windowIdentity").cloned() {
        let Some((device_id, _)) = device_identity(st.as_ref(), &headers) else {
            return forbidden_defense();
        };
        let probe_st = st.clone();
        let probe_sid = sid.clone();
        let probe_identity = identity.clone();
        let session = tokio::task::spawn_blocking(move || {
            find_opencode_window_session(&probe_st, &probe_sid, &probe_identity)
        })
        .await;
        let Ok(Some(session)) = session else {
            return json_no_store(
                StatusCode::CONFLICT,
                serde_json::json!({"error": "OC_BINDING_STALE"}),
            );
        };
        let ready = st
            .opencode_native
            .windows_readonly_candidate(&session, Some(&identity))
            .await;
        // Task 1：文本 Send 的 injectable 与 `/view` 消费**同一份只读路由裁决**
        // （明确窗 + 已证服务 + 实际操作 + 本代 ready + 桥确认 + 既有逐窗路由全等）。
        // 这里走**无发布副作用**的只读取证核心（不 commit、不发布投影、不登记本地
        // 队列凭据）；裁决不是写授权：正式 POST 仍会在执行时按实际 operation 独立核验。
        //
        // 字段语义 = **纯文本 Queue Send**：附件、steer、审批各自独立，不由此布尔代签。
        let route_status = if ready {
            st.opencode_native
                .windows_readonly_evidence_only(&session, None, Some(&identity), Some(&device_id))
                .await
                .ok()
                .map(|(_, status)| status)
        } else {
            None
        };
        let injectable = route_status
            .as_ref()
            .is_some_and(|status| status.writable && !status.blocked);
        let route_reason = route_status
            .as_ref()
            .and_then(|status| status.reason)
            .unwrap_or("OC_INSTANCE_OWNERSHIP_UNVERIFIED");
        let read_capabilities = serde_json::to_value(
            crate::services::opencode_native::NativeHub::windows_read_capabilities_default(),
        )
        .unwrap_or_else(|_| serde_json::json!({}));
        return json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "injectable": injectable, "interactionRoute": "opencode_native",
                "readCapabilities": read_capabilities,
                "openCodeRouting": { "policy": "native_only", "platform": "windows",
                    "connection": if injectable { "ready" } else if ready { "read_only" } else { "unavailable" },
                    "nativeOwned": injectable, "legacyAllowed": false,
                    "reasonCode": if injectable {
                        serde_json::Value::Null
                    } else if ready {
                        serde_json::Value::String(route_reason.to_owned())
                    } else {
                        serde_json::Value::String("OC_NATIVE_UNAVAILABLE".to_owned())
                    } }
            }),
        );
    }
    let explicit_instance = instance.is_some();
    let probe_sid = sid.clone();
    let with_scope = |status, mut view: serde_json::Value| {
        if let Some(device) = super::gate::extract_device(&headers) {
            view["dshRetryScope"] = serde_json::json!(dsh_retry_device_scope(&device));
        }
        json_no_store(status, view)
    };
    let probe_st = st.clone();
    let probe_agent_type = agent_type.clone();
    let session = match tokio::task::spawn_blocking(move || {
        find_request_session_for_send(
            &probe_st,
            &probe_sid,
            instance.as_deref(),
            probe_agent_type.as_deref(),
        )
    })
    .await
    {
        Ok(Ok(v)) => v,
        Ok(Err(SessionSendLookupError::Ambiguous | SessionSendLookupError::Failed)) => {
            return json_no_store(
                StatusCode::FORBIDDEN,
                serde_json::json!({ "error": "ambiguous_session" }),
            );
        }
        Err(e) => {
            log::error!("session-send-info 会话扫描任务异常: {e}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
    };
    let Some(session) = session else {
        let view = serde_json::json!({ "error": "no_session" });
        return if explicit_instance {
            // Off 历史没有活会话，但当前设备仍可只读核对自己的旧动作。
            with_scope(StatusCode::NOT_FOUND, view)
        } else {
            json_no_store(StatusCode::NOT_FOUND, view)
        };
    };
    // DSH 会话（T10/P1-1c）：输入区可用性由 dsh_control 装配与写门决定——终端
    // 路由矩阵不适用（DSH 会话今天在终端矩阵里恒 blackbox「写通道另评」）。
    // **能力门申报（复审 M7）**：本分支未消费 capability::evaluate / 契约证据，
    // 按「已装配即放行」运行；T20 能力门接线后按 build 契约逐操作收紧（届时
    // 未知 build 的 Send 关闭而非默认放行）。绑定/宿主活性在首发时校验（探针
    // 失败如实 503）——此处不预检（Min7：避免每次输入区渲染都全量扫描）。
    if session.agent_type.tool_id() == "dsh" {
        let hub = &st.dsh_control;
        if !hub.is_wired() {
            return with_scope(
                StatusCode::OK,
                serde_json::json!({
                    "injectable": false,
                    "reasonCode": "DSH_UNSUPPORTED",
                }),
            );
        }
        if !hub.write_gate_open() {
            return with_scope(
                StatusCode::OK,
                serde_json::json!({
                    "injectable": false,
                    "reasonCode": "DSH_ACTION_WRITE_GATED",
                }),
            );
        }
        if let Some(instance) = session.dsh_instance_id.clone() {
            let hub = Arc::clone(hub);
            let gate = tokio::task::spawn_blocking(move || {
                hub.check_switch_gate(&instance)?;
                if crate::services::dsh_control::production::closing_snapshot(&instance).0 {
                    return Err(crate::services::dsh_control::error::DshError::new(
                        crate::services::dsh_control::error::codes::SWITCH_OFF,
                        "DSH instance is closing",
                    ));
                }
                Ok(())
            })
            .await;
            let code = match gate {
                Ok(Ok(())) => None,
                Ok(Err(error)) => Some(error.code),
                Err(_) => Some(crate::services::dsh_control::error::codes::ACTION_WRITE_GATED),
            };
            if let Some(code) = code {
                return with_scope(
                    StatusCode::OK,
                    serde_json::json!({
                        "injectable": false,
                        "reasonCode": code,
                        "attachmentUnavailableReasonCode": code,
                    }),
                );
            }
        }
        // P1-2：能力门与发送同一判定、同一开关缝。
        let source = std::sync::Arc::clone(&st.dsh_auto_adapt_source);
        let auto_adapt = tokio::task::spawn_blocking(move || source())
            .await
            .unwrap_or(true);
        let gate = hub
            .send_session_gate_status(auto_adapt, &session.id, session.dsh_instance_id.as_deref())
            .await;
        return match gate {
            Ok(status) if status.allowed => {
                let code = if session.dsh_subagent == Some(true) {
                    Some(crate::services::dsh_control::error::codes::SUBAGENT_READONLY)
                } else if !std::path::Path::new(session.project_path.trim()).is_absolute() {
                    Some(crate::services::dsh_control::error::codes::SESSION_OWNERSHIP_UNPROVEN)
                } else {
                    None
                };
                let mut view = serde_json::json!({
                    "injectable": true,
                    "channels": ["dsh_desktop"],
                    "visibility": "after_refresh",
                });
                if let Some(code) = code {
                    view["attachmentUnavailableReasonCode"] = serde_json::json!(code);
                }
                with_scope(StatusCode::OK, view)
            }
            Ok(status) => with_scope(
                StatusCode::OK,
                serde_json::json!({
                    "injectable": false,
                    "reasonCode": "DSH_CAPABILITY_DENIED",
                    "reason": status.reason_code.unwrap_or_else(|| "capability_denied".into()),
                }),
            ),
            Err(e) => with_scope(
                StatusCode::OK,
                serde_json::json!({
                    "injectable": false,
                    "reasonCode": e.code,
                }),
            ),
        };
    }
    #[cfg(windows)]
    if session.agent_type == crate::session::AgentType::OpenCode
        && st
            .opencode_native
            .windows_readonly_candidate(&session, None)
            .await
    {
        let legacy = policy::legacy_interaction_allowed(&st.store, session.agent_type.clone());
        return json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "injectable": false,
                "interactionRoute": "opencode_native",
                "readCapabilities": {"readActionList": false, "reselect": false, "confirmUnknown": false},
                "openCodeRouting": {
                    "policy": if legacy { "legacy_compatible" } else { "native_only" },
                    "platform": "windows", "connection": "read_only", "nativeOwned": false,
                    "legacyAllowed": legacy, "reasonCode": "OC_INSTANCE_OWNERSHIP_UNVERIFIED"
                }
            }),
        );
    }
    if !policy::legacy_interaction_allowed(&st.store, session.agent_type.clone()) {
        let owned = match native_owned(&st, &sid) {
            Ok(owned) => owned,
            Err(_) => {
                return json_no_store(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({"error":"internal"}),
                )
            }
        };
        let available = super::opencode_native::is_native_candidate(&st, &session).await;
        return json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "injectable": false, "reasonCode": "OC_LEGACY_DISABLED",
                "readCapabilities": {"readActionList": super::opencode_native::native_platform_supported(), "reselect": super::opencode_native::native_platform_supported(), "confirmUnknown": super::opencode_native::native_platform_supported()},
                "interactionRoute": "opencode_native",
                "openCodeRouting": {"policy":"native_only", "platform":std::env::consts::OS, "connection":if available {"ready"} else {"unavailable"},
                    "nativeOwned":owned, "legacyAllowed":false,
                    "reasonCode":if available {None::<&str>} else {Some("OC_NATIVE_UNAVAILABLE")}}
            }),
        );
    }
    let _policy_permit = match policy::acquire_legacy(&st.store, session.agent_type.clone()) {
        Ok(permit) => permit,
        Err(_) => return legacy_disabled_response(),
    };
    let tool = session.agent_type.tool_id().to_string();
    // **ZCode 边界（T7.1）**：只广告官方控制路径（旧注入入口不可用），携带本机
    // 已保存的配置状态。`configState=saved` 仅表示格式已落库——**绝不等于已连接/
    // 已授权**，故不携带 connected/authorized 之类联机旗标。
    if tool == "zcode" {
        let config = st.store.with(crate::services::zcode_control::get_config);
        let official_control =
            config.config_state == crate::services::zcode_control::ConfigState::Saved;
        return json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "injectable": false,
                "reasonCode": ZCODE_OFFICIAL_CONTROL_REQUIRED,
                "reason": ZCODE_OFFICIAL_CONTROL_REASON,
                "officialControl": official_control,
                "configState": config.config_state,
                "url": config.url,
            }),
        );
    }
    // 任务 8：原生路由提示（**可选字段**）——仅 OpenCode 会话且已归 Native 时附
    // `interactionRoute=opencode_native` + 路由说明；其他工具与旧后端缺省走原流程
    // （字段缺席 = 前端零分支）。判定 = 持久归属（路由 active），与旧写入口 409
    // OC_ROUTE_CHANGED 同源。
    // 任务 8 / 评审 R-2：路由**三态**——`none`（从未接入）/ `active`（已归原生）/
    // `draining`（用户显式退回）。前端据此区分「没进过」与「退回过」：前者可以按候选
    // 自动进入，后者必须由用户点「重新进入原生交互」显式回来（否则一次刷新/换端/第二台
    // 设备就会把退回操作静默撤销）。
    let native_route_state = if tool == "opencode" {
        // M-2：读不出归属就**不要**下发路由提示（客户端会按旧流程渲染），而不是把故障
        // 当成「肯定没归原生」悄悄继续；这里按内部错误如实回执，避免前后端口径漂移。
        match st
            .store
            .with(|c| crate::database::dao::opencode_actions::route_state_conn(c, &sid))
        {
            Ok(state) => state,
            Err(e) => {
                log::error!("session-send-info 原生归属读取失败（会话 {sid}）: {e}");
                return json_no_store(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({ "error": "internal" }),
                );
            }
        }
    } else {
        None
    };
    let native_route =
        native_route_state.as_deref() == Some(crate::database::dao::opencode_actions::ROUTE_ACTIVE);
    // S2：**与 session-send 同源的静态门（单点 `hub.send_gate_static`）**——桌面
    // 归属会话不可尝试（未取证/自动适配关闭/已取证 build 瞬时断链）→ 输入区置灰 +
    // 同一理由码同一句文案（两端口径不一致面在 S2 收敛为单点函数）。旧的
    // 「兼容发送开关放行」例外已随旧键退出所有门而移除（S1 拆线遗留的旧键读取点
    // 在此一并修正）。
    if codex_app_form(&session) {
        if let Err(code) = st.codex_control.send_gate_static() {
            let (_, reason) = super::codex_ipc::static_gate_refusal(code);
            return json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "injectable": false,
                    "reasonCode": code,
                    "reason": reason,
                }),
            );
        }
        // S2 实时守卫的**展示面**：未处理原生请求在场 → 发送会被入队门拒绝（保留
        // 草稿）——输入区如实置灰并引导「先处理审批，或打断后发送」。状态不可确认
        // （离线/无镜像）不置灰（可排队，写出前门会冻结——与入队门同源）。
        if let Some(key) = super::codex_ipc::resolve_session_thread(&st, &session) {
            let (determinable, _busy, pending) = st.codex_control.adapter.send_gate_snapshot(&key);
            if determinable && pending {
                return json_no_store(
                    StatusCode::OK,
                    serde_json::json!({
                        "injectable": false,
                        "reasonCode": NATIVE_PENDING_REASON,
                        "reason": NATIVE_PENDING_REASON_ZH,
                    }),
                );
            }
            // C02：不在读取路径删除持久暂停（并发新 token/在途 owner 无法由
            // 时间证明已结束）。这里只做**显示口径**：线程无旧队列可保护时，
            // 暂停条自隐（普通消息仍可正常入队；持久闩等待显式 resume/后续终结
            // 证据）。读取失败保守显示。
            let has_older_queue = st
                .codex_control
                .router
                .store()
                .has_queued_for_thread(&key)
                .unwrap_or(true);
            // 暂停不置灰：用户仍可显式选择「恢复队列」或「本条先发送」（S5 渲染
            // 二选一）；附 queuePaused 供前端取态。
            let queue_paused = st
                .codex_control
                .router
                .store()
                .queue_pause(&key)
                .ok()
                .flatten()
                .is_some();
            if queue_paused && has_older_queue {
                let mut body = hub_send_info_body(&session);
                body["queuePaused"] = serde_json::json!(true);
                return json_no_store(StatusCode::OK, body);
            }
        }
    }
    // H3：无头总开关关闭 → 无头绑定会话 `injectable:false` + **标因**（移动端输入区
    // 置灰 + 原因）。**Codex APP 先看 hub（Desktop IPC）**——可尝试时 `injectable:true`
    // **不看 H3**（S2 起 Desktop 会话没有任何 headless 兜底分支）。
    let hub_route = codex_app_form(&session);
    if !hub_route {
        if let Some(reason) = headless_blocked(&st, &tool, session.form, session.pid) {
            return json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "injectable": false,
                    "reasonCode": "headless_disabled",
                    "reason": reason,
                }),
            );
        }
    }
    let outcome =
        crate::inject::routing::route(&tool, session.form, session.pid, std::env::consts::OS);
    // 无头归属 + 无终端候选 = 本条只能经兼容通道投递（判据与 session-send ⑤b 同源）
    let headless_only = crate::inject::routing::headless_kind_of(&outcome)
        .filter(|_| !crate::inject::routing::has_terminal_candidate(&outcome));
    let mut body = if let Some(_kind) = headless_only {
        // Codex APP 已真分派（H8）→ 输入区可用 + **路由表给出的候选与可见性档原样
        // 透出**（单源：`[headless_codex_queue, headless_codex_exec]`，首选 = queue）。
        // 与 session-send 的实发口径同源；APP 在场性是每回合运行期事实，dispatch 侧判定。
        let (channels, visibility) = match &outcome {
            crate::inject::routing::RouteOutcome::Injectable {
                candidates,
                visibility,
            } => (
                candidates.iter().map(channel_wire).collect::<Vec<_>>(),
                visibility_wire(visibility),
            ),
            // 不可达（上面已 filter 出 headless_only）：如实保守回首选档
            _ => (
                vec!["headless_codex_queue"],
                visibility_wire(&crate::inject::routing::Visibility::Realtime),
            ),
        };
        serde_json::json!({
            "injectable": true,
            "channels": channels,
            "visibility": visibility,
        })
    } else {
        match outcome {
            crate::inject::routing::RouteOutcome::Injectable {
                candidates,
                visibility,
            } => serde_json::json!({
                "injectable": true,
                "channels": candidates.iter().map(channel_wire).collect::<Vec<_>>(),
                "visibility": visibility_wire(&visibility),
            }),
            crate::inject::routing::RouteOutcome::NotInjectable {
                reason_code,
                reason,
            } => {
                serde_json::json!({
                    "injectable": false,
                    "reasonCode": reason_code,
                    "reason": reason,
                })
            }
        }
    };
    // 任务 8 / 评审 Blocker 1：路由提示有两种形态，前端据此决定「是否先挂原生面板」——
    //
    // * **已归原生**（`interactionRoute=opencode_native` + `interactionRouteReason`）：
    //   旧写入口已被 409 挡住，面板是唯一写入口；
    // * **候选**（同一 route 词 + `interactionRouteCandidate:true`）：该会话此刻满足进入
    //   原生的全部前置（macOS + 开关开 + 可唯一绑定），但**归属还没登记**。面板挂载后
    //   第一次 `GET /opencode/view` 才是认领动作；认领被拒（旧队列未清等）时面板必须
    //   退回旧输入区。
    //
    // 为什么需要候选形态：认领只发生在打开视图时，而面板只在「已归原生」时才挂——
    // 没有候选就永远没人打开视图，路由永远认领不了（评审给出的死锁）。本端点**绝不**
    // 认领：它只读探测，写归属仍只在 `view_and_claim`。
    // 候选只在**从未接入**（`routeState == none`）时成立：`draining` 是用户的显式退回，
    // 绝不能再被自动认领（评审 R-2）。
    // 连接事实与自动进入资格分开：active/draining 仍可能健康；只读绑定复核不认领。
    let native_connection_ready =
        tool == "opencode" && super::opencode_native::is_native_candidate(&st, &session).await;
    let native_candidate = native_connection_ready && native_route_state.is_none();
    if tool == "opencode" {
        if let Some(obj) = body.as_object_mut() {
            obj.insert(
                "readCapabilities".into(),
                serde_json::json!({"readActionList": super::opencode_native::native_platform_supported(), "reselect": super::opencode_native::native_platform_supported(), "confirmUnknown": super::opencode_native::native_platform_supported()}),
            );
            obj.insert(
                "openCodeRouting".into(),
                serde_json::json!({
                    "policy": "legacy_compatible", "platform": std::env::consts::OS,
                    "connection": if native_connection_ready { "ready" } else { "unavailable" },
                    "nativeOwned": native_route, "legacyAllowed": !native_route,
                    "reasonCode": if native_route { Some("OC_ROUTE_CHANGED") } else { None::<&str> }
                }),
            );
            // 三态始终下发（OpenCode 会话）：`none` / `active` / `draining`
            obj.insert(
                "routeState".to_string(),
                serde_json::json!(native_route_state.as_deref().unwrap_or("none")),
            );
        }
    }
    if native_route || native_candidate {
        if let Some(obj) = body.as_object_mut() {
            obj.insert(
                "interactionRoute".to_string(),
                serde_json::json!(super::opencode_native::ROUTE_NATIVE),
            );
            if native_route {
                obj.insert(
                    "interactionRouteReason".to_string(),
                    serde_json::json!(super::opencode_native::NATIVE_ROUTE_REASON),
                );
            } else {
                obj.insert(
                    "interactionRouteCandidate".to_string(),
                    serde_json::json!(true),
                );
            }
        }
    }
    json_no_store(StatusCode::OK, body)
}

/// GET /m/api/v1/session-queue?session_id=（W4 排队视图）：该会话全部待发消息
/// FIFO（position = 1 起的队位；content 已是入队时 compose 完成的最终注入文本）。
/// 轻量 SQLite 查询（pending_for_session），无需 spawn_blocking（host handler 同口径）。
pub async fn session_queue(
    State(st): State<Arc<RemoteState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(sid) = params
        .get("session_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return bad_request();
    };
    let items = st
        .store
        .with(|c| crate::database::dao::inject_queue::pending_for_session_conn(c, &sid));
    let mut positions: HashMap<String, i64> = HashMap::new();
    let views: Vec<serde_json::Value> = items
        .iter()
        .filter(|item| item.agent_type != "opencode")
        .map(|it| {
            // D8 待发队列按已验证原窗划分的授权/可见性由架构师另行裁决；本切片
            // 不放开裸 SID GET 的授权面，保持既有投影字段不变。
            // 位置按实际持久行工具分别计数（同 SID 不同工具各自 FIFO）。
            let position = positions.entry(it.agent_type.clone()).or_insert(0);
            *position += 1;
            serde_json::json!({
                "id": it.id,
                "content": it.content,
                "enqueuedAt": it.enqueued_at,
                "position": *position,
            })
        })
        .collect();
    json_no_store(StatusCode::OK, serde_json::json!({ "items": views }))
}

/// POST /m/api/v1/session-queue/jump（裁决 12 插队）：按 itemId 点名该会话 pending 中
/// 的条目（可非队首）即刻投递（黄态照发）——flush_given 内核，settle 落账审计 action=jump。
/// - 缺参 → 400；无此 pending 项 → 404 not_found；
/// - 五态精确映射（P1-4 + D7/T3）：Sent → 200 delivered；Failed(e) → 200 failed{error}
///   （注入失败行已退出 pending）；Submitted → 200 submitted（防御性臂：Submitted
///   仅直发分诊产出，插队以占用排空定论，本臂实际不可达）；Deferred | Suspended →
///   200 queued + itemId/position
///   （行保持 pending 等会话回来/下个跃迁，语义即排队——jump 点名场景 Deferred 的黄态
///   臂实际不可达〔jump 跳过黄态复核〕，守卫忙让位与会话消失〔Suspended〕亦按 queued）；
/// - in-flight 守卫忙 → 200 queued{itemId,position}（**回执契约变化，F1 裁决**：旧忙时
///   回 failed「该会话投递进行中」逼客户端重试，现改 queued——条目保持 pending 语义即
///   排队，让位给进行中的那次投递。前端兼容性论证：移动端 handleJump 对非 delivered
///   回执一律走 reconcileQueued 对账，条目仍在队即恢复排队视图（= queued 直认），不存在
///   对 jump 忙 failed 文案的交互依赖，前端 Task 8 已兼容）。守卫取在 spawn_blocking
///   闭包内（fff9c29 flush 循环事件臂同款，F1 断连双投修复）；
/// - 阻塞任务异常（`JoinError`）→ 200 unknown + itemId + `QUEUE_DELIVERY_UNKNOWN`
///   （复审 Major 4：闭包可能已注入，不得回 queued 诱导重试，也不得回 failed
///   诱导重发；只读核对，不自动重投。panic 详情只记服务端日志，回执不携带
///   内部 panic 原文）。
pub async fn session_queue_jump(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    listener_owner: Option<axum::Extension<super::server::ListenerOwner>>,
    Json(req): Json<QueueItemReq>,
) -> Response {
    let dispatch_generation = super::server::listener_owner_of(listener_owner);
    let sid = req.session_id.trim().to_string();

    if sid.is_empty() || req.item_id.is_none_or(|id| id <= 0) {
        return bad_request();
    }
    let item_id = req.item_id.unwrap_or(0);
    if device_identity(&st, &headers).is_none() {
        return forbidden_defense();
    }
    // 任务 8 旧路径防双投屏障：取同会话旧写 read permit 并持到投递与落账结束
    // （jump 是旧写入口之一——插队投递同样不得越过原生归属）。
    // 许可不可失败（M-1）：锁等待不是错误，没有需要兜底的 500 死臂。
    // 前查归属（借 retract 语义）+ 取整行（点名投递需要 item 字段），无 pending 项 → 404
    let target = st.store.with(|c| {
        crate::database::dao::inject_queue::pending_for_session_conn(c, &sid)
            .into_iter()
            .find(|i| i.id == item_id)
    });
    let Some(item) = target else {
        return json_no_store(
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": "not_found" }),
        );
    };
    // 2026-12-03：点名操作按**实际持久行工具 + SID** 取策略，不再先按裸 SID
    // 选中其它工具（同 SID 的 OpenCode 策略不得挡住本 Claude/Codex 条目）。
    let Some(item_agent) = crate::database::agent_type_from_tool_id(&item.agent_type) else {
        return bad_request();
    };
    let _policy_permit = match policy::acquire_legacy(&st.store, item_agent) {
        Ok(permit) => permit,
        Err(_) => return legacy_disabled_response(),
    };
    // Task 7a 评审 I-A：原生路由读许可不能留在 handler 栈上——请求取消后 handler
    // future 被 drop 会先释放读许可，而 detached 的阻塞投递仍在写终端，归属写者
    // （select_native_route）会误判旧写已结束。许可移入下方投递闭包，持到投递与
    // 结算结束（闭包尾部才 drop）；jump 内核不自行取读许可，这里是本条投递唯一的
    // 读屏障，不得放宽归属判定。
    let native_permit = if item.agent_type == "opencode" {
        let permit = st.opencode_native.try_legacy_permit(&sid).await;
        match native_owned(&st, &sid) {
            Ok(true) => return super::opencode_native::route_changed_response(),
            Ok(false) => Some(permit),
            Err(e) => {
                log::error!("session-queue/jump 原生归属读取失败（会话 {sid}）: {e}");
                return json_no_store(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({"error":"internal"}),
                );
            }
        }
    } else {
        None
    };
    let Some(dispatch_exit) = crate::inject::queue::DispatchExitGuard::enter(dispatch_generation)
    else {
        // 停服已关门：本条保持 pending，回执 queued（position 由客户端对账刷新）。
        return json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "status": "queued",
                "itemId": item_id,
                "position": 0,
            }),
        );
    };
    let flush_st = st.clone();
    let flush_sid = sid.clone();
    let target_is_opencode = item.agent_type == "opencode";
    let report = match policy::spawn_blocking(_policy_permit.clone(), move || {
        // 退出凭据覆盖整个阻塞投递生命周期，包括可能已提交但丢回执的工作。
        let _exit = dispatch_exit;
        // 原生路由读许可同样覆盖整个阻塞投递生命周期（评审 I-A）：handler 被取消
        // 时不会提前释放，归属写者必须等本条投递 + 结算真正结束（与 _exit/_guard
        // 同栈持有，闭包返回时才 drop）。
        let _native_permit = native_permit;
        // 守卫必须是闭包第一条语句（fff9c29 flush 循环事件臂同款，F1 断连双投修复）：
        // 宿主与投递同栈，handler 断连（弱网/隧道掐断慢投递）不再提前释放守卫——
        // detached 旧投递全程占位，新触发取不到名额即让位
        let Some(_guard) = crate::inject::queue::try_acquire_inflight(&flush_sid) else {
            // 该会话已有投递进行中（与直发/flush 循环共用守卫）——让位：条目保持
            // pending 语义即排队，回执 queued（**裁决变化**：旧忙时回 failed「投递
            // 进行中」提示重试；移动端 handleJump 对非 delivered 走 reconcileQueued
            // 对账，queued 直认恢复排队视图，无 failed 交互依赖——前端 Task 8 已兼容）
            return crate::inject::queue::FlushReport {
                outcome: crate::inject::queue::FlushOutcome::Deferred,
                item_id: None,
            };
        };
        // 守卫下再校验 pending 归属（守卫入闭包的伴随义务）：上方前查已不在守卫下，
        // 间隙内 flush 循环可能已投递本条并释放守卫——不复查会对已 sent 条目再注入
        // （双投）。复查+投递已抽为 flush_given_if_pending 可测内核（收尾批 P2，
        // 单测 jump_deliver_under_guard）：复查 SQL 短临界区、注入在锁外；已被消费
        // → Deferred（queued/position=0，语义「已不在队列，由投递循环接力」，
        // 前端 Task 8 须容忍 0）
        crate::inject::queue::flush_given_if_pending_reporting(&flush_st, &item, true)
    })
    .await
    {
        Ok(report) => DirectJumpAttempt::Reported(report),
        Err(e) => {
            // 完整 JoinError 详情只进服务端日志（含 panic 原文），供诊断；远程回执
            // 不得携带该文本（见下方 TaskFailed 分支的固定错误码）。
            log::error!("session-queue/jump 任务异常（投递结果未知，回执 unknown）: {e}");
            DirectJumpAttempt::TaskFailed
        }
    };
    // 复审 Major 4：任务异常必须**显式分流**，不得折叠成占位报告落进持久状态机
    // ——闭包可能已在 panic/取消前完成注入（或断连后仍跑完），此时持久行
    // `PendingReady` 不代表「未投递」：回 queued 会诱导客户端重试 = 双发，回
    // failed 同样诱导重发。一律回 unknown + itemId（结果未知，只读核对，不自动
    // 重投）。不变量：只按持久行/闭包正常返回的报告决定回执，不把任务异常当可
    // 重试失败，也不把任何一次投递结论冒充本条的结果。
    let report = match report {
        DirectJumpAttempt::Reported(report) => report,
        DirectJumpAttempt::TaskFailed => {
            return json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "unknown",
                    "itemId": item_id,
                    "error": "QUEUE_DELIVERY_UNKNOWN: 投递任务异常，结果未知，请按原条目核对",
                }),
            );
        }
    };
    // Task 7a：点名条目回执只依据其自身持久状态与本次实际 queue_id；DB 读取
    // 失败回 unknown（含 itemId），不得当成 queued。
    let (state, state_position) = match st
        .store
        .with(|c| crate::database::dao::inject_queue::queue_item_view_conn(c, &sid, item_id))
    {
        Ok(view) => view,
        Err(e) => {
            log::warn!("session-queue/jump 读取队列项 {item_id} 状态失败: {e}");
            return json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "unknown",
                    "itemId": item_id,
                    "error": format!("QUEUE_DELIVERY_UNKNOWN: 队列项状态读取失败：{e}"),
                }),
            );
        }
    };
    if report.item_id == Some(item_id)
        && state == crate::database::dao::inject_queue::QueueItemState::PendingReady
        && matches!(
            &report.outcome,
            crate::inject::queue::FlushOutcome::Sent
                | crate::inject::queue::FlushOutcome::Submitted
                | crate::inject::queue::FlushOutcome::Failed(_)
                | crate::inject::queue::FlushOutcome::NotDelivered(_)
        )
    {
        return json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "status": "unknown",
                "itemId": item_id,
                "error": "QUEUE_DELIVERY_UNKNOWN: 派发已尝试但队列项未落结算",
            }),
        );
    }
    // 非 OpenCode：点名投递实际处理的就是本条时，恢复 HEAD 的 outcome 回执
    // （Sent→delivered / Submitted→submitted / 中止/失败→failed / 让位→queued）。
    if report.item_id == Some(item_id) && !target_is_opencode {
        return match &report.outcome {
            crate::inject::queue::FlushOutcome::Sent => json_no_store(
                StatusCode::OK,
                serde_json::json!({ "status": "delivered", "itemId": item_id }),
            ),
            crate::inject::queue::FlushOutcome::Submitted => json_no_store(
                StatusCode::OK,
                serde_json::json!({ "status": "submitted", "itemId": item_id }),
            ),
            crate::inject::queue::FlushOutcome::NotDelivered(reason) => json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "failed",
                    "itemId": item_id,
                    "error": format!("QUEUE_NOT_DELIVERED: 未投递：{reason}，请人工确认"),
                }),
            ),
            crate::inject::queue::FlushOutcome::Failed(e) => json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "failed",
                    "itemId": item_id,
                    "error": e,
                }),
            ),
            crate::inject::queue::FlushOutcome::Deferred
            | crate::inject::queue::FlushOutcome::Suspended => json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "queued",
                    "itemId": item_id,
                    "position": state_position,
                }),
            ),
        };
    }
    match state {
        crate::database::dao::inject_queue::QueueItemState::Missing => json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "status": "unknown",
                "itemId": item_id,
                "error": "QUEUE_DELIVERY_UNKNOWN: 队列项已不在持久队列，无法确认结果",
            }),
        ),
        crate::database::dao::inject_queue::QueueItemState::PendingReady => json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "status": "queued",
                "itemId": item_id,
                "position": state_position,
            }),
        ),
        crate::database::dao::inject_queue::QueueItemState::PendingUnknown => {
            // 只有 report 实际处理的就是本条目时才引用其错误串。
            let error = if report.item_id == Some(item_id) {
                match &report.outcome {
                    crate::inject::queue::FlushOutcome::Failed(e) => e.clone(),
                    _ => format!("QUEUE_DELIVERY_UNKNOWN: 队列项 {item_id} 已认领/冻结但尚未结算"),
                }
            } else {
                format!("QUEUE_DELIVERY_UNKNOWN: 队列项 {item_id} 已认领/冻结但尚未结算")
            };
            json_no_store(
                StatusCode::OK,
                serde_json::json!({ "status": "unknown", "itemId": item_id, "error": error }),
            )
        }
        crate::database::dao::inject_queue::QueueItemState::Sent => json_no_store(
            StatusCode::OK,
            serde_json::json!({ "status": "delivered", "itemId": item_id }),
        ),
        crate::database::dao::inject_queue::QueueItemState::Submitted => json_no_store(
            StatusCode::OK,
            serde_json::json!({ "status": "submitted", "itemId": item_id }),
        ),
        crate::database::dao::inject_queue::QueueItemState::Failed(reason) => json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "status": "failed",
                "itemId": item_id,
                "error": reason,
            }),
        ),
    }
}

/// 旧队列撤回 closure 的受控结果：把「不可普通撤回（可能已出手）」与真实 DB
/// 错误分开。不能只按 `rusqlite::Error::InvalidQuery` 归类——仲裁 DAO 内部
/// （登记不唯一、结算不一致、UPDATE 未命中唯一行等）同样用该变体表示数据库
/// 形态异常，那些必须继续按内部错误上报，不能冒充受控未知。
enum LegacyRetractFailure {
    /// 已派发/重启冻结/无唯一可撤回登记：只能按原 action ID 只读核对。
    RequiresVerification,
    /// 真实数据库错误（含 FK、SQL 形态错误、事务提交失败）。
    Db(rusqlite::Error),
}

impl From<rusqlite::Error> for LegacyRetractFailure {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(error)
    }
}

/// POST /m/api/v1/session-queue/retract（W4 撤回）：前查该会话 pending 中的目标条目
/// （取审计字段）→ DAO retract_conn（内部再按 (session_id, id) 二次校验，防竞态误删）
/// → 审计 action=retract → 200 {ok:true}；无此 pending 项 → 404 not_found。
/// **原生归属豁免（任务 8 / 评审 I-3）**：本端点是「切换前遗留旧项」的唯一出口，
/// 归 Native 的会话同样**允许**撤回（只删本机行，不碰终端/不入队/不 flush），
/// 与 send/jump 的 409 OC_ROUTE_CHANGED 刻意不对称；见 handler 内的注释。
/// P2-6：撤回与投递共守卫（照 jump 先例，device_identity 校验后、pending 前查之前取
/// in-flight 名额）——撤回正删的行可能正是投递内核已取走待落账的队首，共守卫使两者
/// 串行化，杜绝「撤回成功回执但消息仍被注入」的竞态；忙时短回执（200 failed 提示重试）。
/// F1 披露：本端点守卫**留在 handler 帧**是有意为之——撤回临界区是纯 DB 工作，与守卫
/// 同栈同生命周期，不存在「handler 断连 drop future 提前释放守卫、detached 投递仍在
/// 跑」的窗口（jump 已因 detached 投递入闭包，本端点无此形态，勿照搬）。
pub async fn session_queue_retract(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Json(req): Json<QueueItemReq>,
) -> Response {
    let sid = req.session_id.trim().to_string();
    if sid.is_empty() || req.item_id.is_none_or(|id| id <= 0) {
        return bad_request();
    }
    let item_id = req.item_id.unwrap_or(0);
    let Some((device_id, device_name)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    // 任务 8 旧路径防双投屏障：撤回也是旧写入口——取 read permit 持到删除与审计结束。
    // 许可不可失败（M-1）：锁等待不是错误，没有需要兜底的 500 死臂。
    // ===== 任务 8 / 评审 I-3：**撤回对原生归属会话仍然放行** =====
    //
    // 与 session-send / session-queue/jump 的 409 OC_ROUTE_CHANGED **刻意不对称**：
    // 撤回只删本机 `inject_queue` 行（不碰终端、不入队、不 flush、不触发任何投递），
    // 是「切换前遗留旧项」唯一的用户出口——若一并挡住，遗留行既投不出去也删不掉，
    // 用户没有退路。防双投由投递侧承担：jump 与 flush 内核各自在同一 DB 临界区复查
    // 归属，归 Native 的行永远不会被送去终端。
    let failed_body = |e: String| {
        json_no_store(
            StatusCode::OK,
            serde_json::json!({ "status": "failed", "error": e }),
        )
    };
    // P2-6 共守卫（与 flush 循环/直发/插队互斥）：投递进行中 → 撤回让位，短回执提示重试
    let Some(_guard) = crate::inject::queue::try_acquire_inflight(&sid) else {
        return failed_body("RAPI_DELIVERY_BUSY: 投递进行中，请稍后重试".to_string());
    };
    // 前查：拿条目供审计（agent_type / 已 compose 的 content），同时完成归属校验
    let target = st.store.with(|c| {
        crate::database::dao::inject_queue::pending_for_session_conn(c, &sid)
            .into_iter()
            .find(|i| i.id == item_id)
    });
    let Some(item) = target else {
        return json_no_store(
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": "not_found" }),
        );
    };
    // 2026-12-03：独立 hold 行不得普通撤回——只读本行即可判定，无旁表依赖。
    // 回可归因冲突而不是静默 not_found。
    match st
        .store
        .with(|c| crate::database::dao::inject_queue::dispatch_hold_conn(c, item_id))
    {
        Ok(Some(reason)) => {
            return json_no_store(
                StatusCode::CONFLICT,
                serde_json::json!({
                    "error": "OC_ACTION_CONFLICT",
                    "reasonCode": "OC_ACTION_UNKNOWN",
                    "reason": format!("the queued action is held for verification: {reason}"),
                }),
            );
        }
        Ok(None) => {}
        Err(e) => {
            log::error!("session-queue/retract 读取 queued hold 失败（{item_id}）: {e}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
    }
    let _native_permit = if item.agent_type == "opencode" {
        Some(st.opencode_native.try_legacy_permit(&sid).await)
    } else {
        None
    };
    // 历史 OpenCode 待发项可能已写出，不能经旧普通撤回直接删掉。
    if item.agent_type == "opencode" {
        return legacy_disabled_response();
    }
    // Task 7a：任何已冻结/未知（含 compat_dispatching token）的行都可能已出手，
    // 不得当普通待发行撤回；只能走只读核对/显式处置。
    // 受控未知统一形状（冻结行与 closure 内的「不可普通撤回」共用）。
    let controlled_unknown = || {
        json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({
                "error": "OC_ACTION_CONFLICT", "reasonCode": "OC_ACTION_UNKNOWN",
                "reason": "the queued action requires verification"
            }),
        )
    };
    if item.frozen_reason.is_some() {
        return controlled_unknown();
    }
    // Task 7a：已进入派发或重启冻结的旧动作不得当普通待发行撤回——它可能已经
    // 写出，用户只能按原 action ID 只读核对。只有 reserved（从未派发）或没有仲裁
    // 登记的兼容行允许撤回。
    let removed: Result<bool, LegacyRetractFailure> = st.store.with(|c| {
        use crate::database::dao::opencode_action_arbitration::{self as arbitration, LegacyState};
        if item.agent_type != "opencode" {
            return crate::database::dao::inject_queue::retract_checked_conn(c, &sid, item_id)
                .map_err(LegacyRetractFailure::Db);
        }
        if crate::database::legacy_recovery_failed() || item.frozen_reason.is_some() {
            return Err(LegacyRetractFailure::RequiresVerification);
        }
        match arbitration::legacy_state_for_queue(c, item_id)? {
            Some(LegacyState::Queued) => arbitration::cancel_legacy_reserved_for_queue(
                c,
                &item.device_id,
                &sid,
                item.action_id.as_deref().unwrap_or(""),
                item_id,
            )
            .map_err(LegacyRetractFailure::Db),
            None if item.identity_source == "no_id" => {
                crate::database::dao::inject_queue::retract_checked_conn(c, &sid, item_id)
                    .map_err(LegacyRetractFailure::Db)
            }
            _ => Err(LegacyRetractFailure::RequiresVerification),
        }
    });
    let removed = match removed {
        Ok(value) => value,
        Err(LegacyRetractFailure::Db(error))
            if crate::database::dao::inject_queue::is_foreign_key_constraint(&error) =>
        {
            // 普通行被真实伴表 FK 指向：不是“不存在”，也不是可普通撤回的异常关联。
            // 保留真实 FK，不做未见证据的 hold/删对象，只回可归因冲突。
            log::warn!("旧队列撤回被 OpenCode 伴表 FK 限制: {error}");
            return json_no_store(
                StatusCode::CONFLICT,
                serde_json::json!({
                    "error": "OC_ACTION_CONFLICT",
                    "reasonCode": "OC_ACTION_UNKNOWN",
                    "reason": "the queued action is referenced by an OpenCode target; verification required",
                }),
            );
        }
        Err(LegacyRetractFailure::RequiresVerification) => {
            // 已派发/重启冻结/无唯一可撤回登记：不改任何行，按受控未知回 409。
            log::warn!("旧队列撤回拒绝：queued action {item_id} 不可普通撤回（需只读核对）");
            return controlled_unknown();
        }
        Err(LegacyRetractFailure::Db(error)) => {
            log::warn!("旧队列撤回数据库错误: {error}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
    };
    if !removed {
        // 前查后竞态被他人删走：按 404 语义（DAO 二次校验未命中）
        return json_no_store(
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": "not_found" }),
        );
    }
    endpoint_audit(
        &st,
        &device_id,
        &device_name,
        &item.agent_type,
        &sid,
        &item.content,
        "retract",
        "ok",
    );
    json_no_store(StatusCode::OK, serde_json::json!({ "ok": true }))
}

// ==== 移动端附件上传（2026-09-20 用户裁决）====
// 存储 = <会话 cwd>/.tuvis-attachments/<session_id>/（用户项目目录下——所有工具读
// 工作区内文件天然零审批）；git 零污染 = 首份写入时幂等追加 .git/info/exclude
// （本地管理区，非 .gitignore 跟踪文件）；非 git 项目跳过。消息侧以
// <image|file path> 内联标记引用（文件池既有约定，自动入池「我上传的」）。

#[cfg(test)]
pub(crate) mod attachment_test_hook {
    use std::collections::HashMap;
    use std::sync::{mpsc, LazyLock, Mutex};
    use tokio::sync::oneshot;

    pub struct Hook {
        pub entered: oneshot::Sender<()>,
        pub release: mpsc::Receiver<()>,
        pub finished: oneshot::Sender<()>,
    }
    static HOOKS: LazyLock<Mutex<HashMap<String, Hook>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    pub fn install(cwd: String, hook: Hook) {
        assert!(HOOKS.lock().unwrap().insert(cwd, hook).is_none());
    }

    pub struct Completion(Option<oneshot::Sender<()>>);

    impl Drop for Completion {
        fn drop(&mut self) {
            if let Some(finished) = self.0.take() {
                let _ = finished.send(());
            }
        }
    }

    pub(super) fn before_write(cwd: &str) -> Option<Completion> {
        #[cfg(unix)]
        crate::remote::attachments::tests::arm_upload_exclude_hardlink(cwd);
        let hook = HOOKS.lock().unwrap().remove(cwd)?;
        let _ = hook.entered.send(());
        hook.release
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("测试必须放行写任务");
        Some(Completion(Some(hook.finished)))
    }
}

/// 原生逐窗对象签发的**单文件**上限（5 MiB）：20 MiB/消息、10 文件的上限由
/// 发送端校验，上传端点只对单个文件限长读取。
const NATIVE_WINDOW_ATTACHMENT_MAX_BYTES: usize = 5 * 1024 * 1024;
/// 上传对象授权有效期（10 分钟）：只覆盖「传完立刻发送」的短窗口，过期即失效。
const NATIVE_UPLOAD_OBJECT_TTL_MS: i64 = 10 * 60 * 1000;

/// 移动端附件上传（query 传 session_id + 文件名；body = 原始字节）。
/// 错误契约（与既有端点同族）：400 参数空；403 防御；404 {"error":"no_session"|"no_cwd"}
/// （no_cwd 与 resume 同源口径）；413 {"error":"too_large"}；200 {path,size}。
/// 原生逐窗请求（`interaction_route=opencode_native` + 非空 `windowIdentity`）另走
/// 对象签发：200 {objectId,path,size,sha256}，绑定失配 409 OC_*，单文件上限 5 MiB；
/// legacy / 非法路由带 `windowIdentity` 一律 409 OC_WINDOW_TARGET_UNVERIFIED
/// （声明逐窗身份即不得降级为旧路径授权）。
/// 安全边界：cwd 由服务端解析（客户端零路径输入），文件名服务端消毒——杜绝任意写。
/// H07 D1：容量上限在 handler 内以**限长读取**（`axum::body::to_bytes`）单点收口——
/// 超限（含缺 Content-Length 的流式体）在读取过程中即拒绝，响应契约 JSON 413 体；
/// 不再挂 `DefaultBodyLimit` 层（框架兜底的通用 413 体不可辨错误码，且会让
/// handler 的结构化预检对 >MAX 永不可达）。
pub async fn session_attachment(
    State(st): State<Arc<RemoteState>>,
    roots: Option<axum::Extension<crate::remote::files::ProtectedFileRoots>>,
    headers: axum::http::HeaderMap,
    axum::extract::RawQuery(raw_query): axum::extract::RawQuery,
    Query(params): Query<HashMap<String, String>>,
    body: axum::body::Body,
) -> Response {
    // 保留重复键信息，防止授权路径或目标参数被最后一个值覆盖。
    let query_url = format!("http://localhost/?{}", raw_query.as_deref().unwrap_or(""));
    let Ok(query_url) = reqwest::Url::parse(&query_url) else {
        return bad_request();
    };
    let mut seen = std::collections::HashSet::new();
    for (key, _) in query_url.query_pairs() {
        if matches!(
            key.as_ref(),
            "interaction_route" | "session_id" | "name" | "instanceId" | "windowIdentity"
        ) && !seen.insert(key.into_owned())
        {
            return bad_request();
        }
    }
    // ① 参数校验（trim 判空——与 session-send 同口径）
    let sid = params.get("session_id").map(|s| s.trim().to_string());
    let Some(sid) = sid.filter(|s| !s.is_empty()) else {
        return bad_request();
    };
    let Some(raw_name) = params
        .get("name")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return bad_request();
    };
    // 对象引用是授权，客户端路径不是。逐窗对象签发只在「原生路由 + 非空
    // windowIdentity」同时成立时启用（见下方 body 限长与 native_window_attachment）；
    // legacy / 无 windowIdentity 的请求保持旧路径（20 MiB、返回 path、零会话写）。
    let requested_route = params
        .get("interaction_route")
        .map(String::as_str)
        .unwrap_or("legacy");
    let window_identity = params
        .get("windowIdentity")
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let binding = headers
        .get("x-opencode-expected-binding")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty());
    // 一旦声明逐窗身份（windowIdentity），就不能降级为旧路径授权：只有
    // `interaction_route=opencode_native` 的逐窗请求走对象签发；legacy（含非法
    // 路由）带 windowIdentity 一律按「窗口归属未证」受控拒绝，不落旧上传。
    if window_identity.is_some() && requested_route != "opencode_native" {
        return json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({ "error": "OC_WINDOW_TARGET_UNVERIFIED" }),
        );
    }
    // ③ 设备身份（防御 403 + 花名）
    let Some((device_id, device_name)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    use crate::services::dsh_control::production::UploadAdmission;
    let admission = UploadAdmission::capture(params.get("instanceId").map(String::as_str));
    // ② 容量上限（H07 D1 收口）：限长读取——超过上限的请求体在**读取过程**中
    // 即被拒绝（内存占用有界），响应契约 JSON 错误体；恰好等于上限的边界
    // （to_bytes 允许 ≤limit）与超限（>limit 才 Err）同旧 `body.len() > MAX`
    // 口径逐字节一致。逐窗对象签发是**单文件**语义（20 MiB/消息、10 文件由发送端
    // 校验），上限必须收窄到 5 MiB；旧路径维持 20 MiB 通用上限。参数校验（①）仍先行。
    let native_window_identity = if requested_route == "opencode_native" {
        window_identity.clone()
    } else {
        None
    };
    let body_limit = if native_window_identity.is_some() {
        NATIVE_WINDOW_ATTACHMENT_MAX_BYTES
    } else {
        crate::remote::attachments::MAX_ATTACHMENT_BYTES
    };
    let body = match axum::body::to_bytes(body, body_limit).await {
        Ok(body) => body,
        Err(_) => {
            return json_no_store(
                StatusCode::PAYLOAD_TOO_LARGE,
                serde_json::json!({ "error": "too_large" }),
            );
        }
    };
    // 原生路径先恢复已选目标，不能因看板下卡或同 ID 新卡改变目录。
    if !matches!(requested_route, "legacy" | "opencode_native")
        || (requested_route == "legacy" && binding.is_some())
        || (requested_route == "opencode_native"
            && (binding.is_none() || params.contains_key("instanceId")))
    {
        return bad_request();
    }
    // 逐窗对象签发**不以旧 SID 路由为前置**：Windows 逐窗路由建立后旧 SID 表可能
    // 仍无 active 行，`restore_active_target` 会把它误报成归属未证；裸 SID 的普通
    // 扫描也会漏掉只被逐窗观察看见的 B1 / 新窗会话。会话解析因此与 `/view`
    // （`resolve_windows_read_context` 逐窗分支）**同源**：按
    // `(session_id, window_identity)` 从逐窗观察 + 已发布窗口绑定取会话卡，不让
    // 裸 SID 扫描结果决定 404。窗口/服务代际/路由/绑定仍全部由
    // `windows_upload_queue_identity` 按已发布逐窗绑定完整核验，失败按原码拒绝，
    // 绝不降级为 legacy 上传。
    if let Some(window_identity) = native_window_identity {
        let session = match native_window_upload_session(&st, &sid, &window_identity).await {
            Ok(session) => session,
            Err(response) => return response,
        };
        return native_window_attachment(
            Arc::clone(&st),
            device_id,
            session,
            raw_name,
            window_identity,
            binding.unwrap_or_default().to_owned(),
            body,
        )
        .await;
    }
    let (session, fixed_target) = if requested_route == "opencode_native" {
        let restored = match st.opencode_native.restore_active_target(&sid) {
            Ok(restored) => restored,
            Err(error) => {
                return json_no_store(
                    StatusCode::CONFLICT,
                    serde_json::json!({ "error": error.code }),
                )
            }
        };
        let Some((session, target)) = restored else {
            // 无 active 路由的 fallback 一律受控拒绝（409 + 零副作用不变）。
            // 复审 fix3：拒绝路径**不发起 echo 探针轮**——原实现在这里对缓存目标跑
            // 完整写权链后仍返回 BINDING_STALE（成功臂纯浪费，且读取路径带远端写）。
            // D-N5-1（码面判定，见 task-patch5 报告）：门未装配的注入构造里，投影的
            // bindingRequired/能力禁用/恢复派发统一报「归属未证」——该会话从未有过
            // 绑定，上传口报「绑定已变」是误传，与既有归属未证面同码；生产门恒装配，
            // 保持 OC_BINDING_STALE 契约。判定为纯构造检查，零远端读、零状态写。
            let code = if st.opencode_native.ownership_display_unverified() {
                "OC_INSTANCE_OWNERSHIP_UNVERIFIED"
            } else {
                "OC_BINDING_STALE"
            };
            return json_no_store(StatusCode::CONFLICT, serde_json::json!({ "error": code }));
        };
        if !st
            .opencode_native
            .binding_matches(&target, binding.unwrap_or_default())
        {
            return json_no_store(
                StatusCode::CONFLICT,
                serde_json::json!({ "error": "OC_BINDING_STALE" }),
            );
        }
        (session, Some(target))
    } else {
        let probe_st = st.clone();
        let probe_sid = sid.clone();
        let probe_instance = params.get("instanceId").cloned();
        let session = match tokio::task::spawn_blocking(move || {
            find_request_session(&probe_st, &probe_sid, probe_instance.as_deref())
        })
        .await
        {
            Ok(Ok(Some(s))) => s,
            Ok(Ok(None)) if !params.contains_key("instanceId") => {
                return json_no_store(
                    StatusCode::NOT_FOUND,
                    serde_json::json!({ "error": "no_session" }),
                );
            }
            Ok(_) => {
                return json_no_store(
                    StatusCode::FORBIDDEN,
                    serde_json::json!({"error":"session_ownership_unproven", "reasonCode":"DSH_SESSION_OWNERSHIP_UNPROVEN"}),
                )
            }
            Err(e) => {
                log::error!("session-attachment 会话扫描任务异常: {e}");
                return json_no_store(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({ "error": "internal" }),
                );
            }
        };
        (session, None)
    };
    if session.agent_type == crate::session::AgentType::Dsh {
        if sid.contains('/')
            || sid.contains('\\')
            || sid.contains("..")
            || sid.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return bad_request();
        }
        return session_dsh_attachment(
            st,
            roots,
            device_id,
            device_name,
            sid,
            raw_name,
            session,
            body,
            admission,
        )
        .await;
    }
    let policy_permit = if requested_route == "legacy" {
        match crate::services::opencode_native::policy::acquire_legacy(
            &st.store,
            session.agent_type.clone(),
        ) {
            Ok(permit) => permit,
            Err(_) => return legacy_disabled_response(),
        }
    } else {
        None
    };
    let route_permit = if session.agent_type == crate::session::AgentType::OpenCode {
        Some(st.opencode_native.legacy_lock(&sid).read_owned().await)
    } else {
        None
    };
    if session.agent_type == crate::session::AgentType::OpenCode {
        let route = match st
            .store
            .with(|conn| crate::database::dao::opencode_actions::route_conn(conn, &sid))
        {
            Ok(route) => route,
            Err(_) => {
                return json_no_store(
                    StatusCode::CONFLICT,
                    serde_json::json!({ "error": "OC_ROUTE_CHANGED" }),
                )
            }
        };
        if requested_route == "legacy" {
            if route.as_ref().is_some_and(|row| {
                row.route_state == crate::database::dao::opencode_actions::ROUTE_ACTIVE
            }) {
                return super::opencode_native::route_changed_response();
            }
        } else {
            let Some(target) = fixed_target.as_ref() else {
                return json_no_store(
                    StatusCode::CONFLICT,
                    serde_json::json!({ "error": "OC_BINDING_STALE" }),
                );
            };
            // 复审 fix3：先判**本地拒绝条件**（路由 active + 同代际 + 目录有效），
            // 拒绝路径零远端写（不发起探针轮）；echo 写权链只在实际放行前跑一轮。
            let route_ok = route.as_ref().is_some_and(|row| {
                row.route_state == crate::database::dao::opencode_actions::ROUTE_ACTIVE
                    && row.same_runtime(target)
            });
            let directory_ok = std::fs::canonicalize(&target.directory).ok().as_ref()
                == Some(&target.directory)
                && target.directory.is_dir();
            if !route_ok || !directory_ok {
                return json_no_store(
                    StatusCode::CONFLICT,
                    serde_json::json!({ "error": "OC_BINDING_STALE" }),
                );
            }
            if let Err(error) = st.opencode_native.verify_target_identity(target).await {
                return json_no_store(
                    StatusCode::CONFLICT,
                    serde_json::json!({ "error": error.code }),
                );
            }
        }
    }
    // 原生附件必须写入已核验的精确路径，路径结尾的空格是目录名的一部分。
    let cwd = fixed_target.as_ref().map_or_else(
        || session.project_path.trim().to_owned(),
        |target| target.directory.to_string_lossy().into_owned(),
    );
    if cwd.is_empty() {
        // 与 resume 的 no_cwd 同源口径（该会话没有项目目录信息）
        return json_no_store(
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": "no_cwd" }),
        );
    }
    // 三轮 C：已绑定 ZCode 会话的附件必须落在其精确绑定工作区内。
    if let Err((status, body)) =
        ensure_project_matches_bound_workspace(st.zcode_hub().as_ref(), &sid, &cwd)
    {
        return json_no_store(status, body);
    }
    let tool = session.agent_type.tool_id().to_string();
    // ⑤ 写盘（spawn_blocking：同步 IO）+ 审计
    let write_cwd = std::path::PathBuf::from(&cwd);
    let write_sid = sid.clone();
    let write_name = raw_name.clone();
    let write_body = body;
    let size = write_body.len();
    let write_state = Arc::clone(&st);
    let written = tokio::task::spawn_blocking(
        move || -> std::io::Result<Option<(std::path::PathBuf, Option<String>)>> {
            let _policy_permit = policy_permit;
            let _route_permit = route_permit;
            #[cfg(test)]
            let _hook = attachment_test_hook::before_write(&write_cwd.to_string_lossy());
            let valid = write_state.store.with(|conn| {
                crate::remote::pairing::device_valid(
                    conn,
                    &device_id,
                    chrono::Utc::now().timestamp_millis(),
                )
            });
            if !valid {
                return Ok(None);
            }
            let (path, exclude_warning) =
                match crate::remote::attachments::write_attachment_with_exclude_warning(
                    &write_cwd,
                    &write_sid,
                    &write_name,
                    &write_body,
                ) {
                    Ok(result) => result,
                    Err(error) => {
                        endpoint_audit(
                            &write_state,
                            &device_id,
                            &device_name,
                            &tool,
                            &write_sid,
                            &write_name,
                            "attachment",
                            "failed",
                        );
                        return Err(error);
                    }
                };
            record_saved_attachment(
                &write_state,
                (&device_id, &device_name),
                &tool,
                &write_sid,
                &write_name,
                &write_cwd,
                &path,
                size,
            );
            Ok(Some((path, exclude_warning)))
        },
    )
    .await;
    let (path, exclude_warning) = match written {
        Ok(Ok(Some(result))) => result,
        Ok(Ok(None)) => return forbidden_defense(),
        Ok(Err(e)) => {
            log::error!("session-attachment 落盘失败: {e}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "io" }),
            );
        }
        Err(e) => {
            log::error!("session-attachment 写盘任务异常: {e}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
    };
    attachment_response(&path, size, exclude_warning)
}

/// 原生逐窗上传的会话解析（与 Windows `/view` 的
/// `resolve_windows_read_context` 逐窗分支**同源**）。
///
/// 按 `(session_id, window_identity)` 只从逐窗观察（`windows_opened_sessions`）与
/// 已发布并复核的同窗展示元数据（`windows_bound_display_metadata`）构造会话卡，
/// 不以裸 SID 的普通扫描结果决定 404——B1 / 新窗会话可能只被逐窗观察看见（扫描
/// 行缺席），但它们与 `/view` 是同一个会话。只读：不建路由、不写库、不触网；
/// 上传授权仍由 `windows_upload_queue_identity` 按已发布绑定完整核验。
#[cfg(windows)]
#[allow(
    clippy::result_large_err,
    reason = "保留 Axum 错误响应的状态、头与正文，由调用方原样返回。"
)]
async fn native_window_upload_session(
    st: &Arc<RemoteState>,
    sid: &str,
    window_identity: &str,
) -> Result<crate::session::Session, Response> {
    let probe_st = Arc::clone(st);
    let probe_sid = sid.to_owned();
    let probe_identity = window_identity.to_owned();
    match tokio::task::spawn_blocking(move || {
        find_opencode_window_session(&probe_st, &probe_sid, &probe_identity)
    })
    .await
    {
        Ok(Some(session)) => Ok(session),
        // 该 (会话, 窗口身份) 未被逐窗观察唯一确认：逐窗归属未证，与 `/view`
        // 逐窗读取同码拒绝（不退回裸 SID 猜测，也不落 legacy 上传）。
        Ok(None) => Err(json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({ "error": "OC_BINDING_STALE" }),
        )),
        Err(e) => {
            log::error!("session-attachment 逐窗会话解析任务异常: {e}");
            Err(json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            ))
        }
    }
}

/// 非 Windows 没有逐窗投影：维持既有裸 SID 解析，随后由
/// [`native_upload_identity`] 以 `OC_RUNTIME_UNVERIFIED` 受控拒绝，不把逐窗请求
/// 降级成 legacy 授权。
#[cfg(not(windows))]
#[allow(
    clippy::result_large_err,
    reason = "保留 Axum 错误响应的状态、头与正文，由调用方原样返回。"
)]
async fn native_window_upload_session(
    st: &Arc<RemoteState>,
    sid: &str,
    _window_identity: &str,
) -> Result<crate::session::Session, Response> {
    let probe_st = Arc::clone(st);
    let probe_sid = sid.to_owned();
    match tokio::task::spawn_blocking(move || find_request_session(&probe_st, &probe_sid, None))
        .await
    {
        Ok(Ok(Some(session))) => Ok(session),
        Ok(Ok(None)) => Err(json_no_store(
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": "no_session" }),
        )),
        Ok(Err(())) => Err(json_no_store(
            StatusCode::FORBIDDEN,
            serde_json::json!({"error":"session_ownership_unproven", "reasonCode":"DSH_SESSION_OWNERSHIP_UNPROVEN"}),
        )),
        Err(e) => {
            log::error!("session-attachment 会话扫描任务异常: {e}");
            Err(json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            ))
        }
    }
}

/// 逐窗附件上传签发的平台无关身份（`WindowsQueueIdentity` 的投影）。
///
/// 签发只消费这些已核验字段，`remote` 层不直接依赖 Windows 专有类型：非 Windows
/// 构建同样编译本结构，但 [`native_upload_identity`] 在该平台一律受控拒绝。
/// `PartialEq` 用于签发阶段的授权复核：副本落盘后重新核验出的身份必须与首次
/// 解析逐字段全等，任一变化都按绑定失效拒绝。
#[derive(PartialEq, Eq)]
struct NativeUploadIdentity {
    session_id: String,
    window_identity: String,
    project_id: Option<String>,
    window_pid: i64,
    window_boot: String,
    window_creation: i64,
    service_id: String,
    runtime_pid: i64,
    runtime_started_at_ms: i64,
    service_creation: i64,
    address: String,
    directory: std::path::PathBuf,
    location: String,
}

#[cfg(windows)]
async fn native_upload_identity(
    hub: &crate::services::opencode_native::NativeHub,
    session: &crate::session::Session,
    window_identity: &str,
    binding: &str,
) -> Result<NativeUploadIdentity, crate::services::opencode_native::types::NativeError> {
    use crate::services::opencode_native::types::{codes, NativeError};
    // 只读：身份来自已发布并再次核验的同窗绑定（不建路由、不写库、不触网）。
    let identity = hub
        .windows_upload_queue_identity(session, window_identity, binding)
        .await?;
    const WINDOW_CHANGED: &str = "the selected native window changed";
    // 入口已按非空核对过；这里仍 fail closed，绝不把空身份写进授权行。
    let window_identity = identity
        .window_identity
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| NativeError::new(codes::OC_BINDING_STALE, WINDOW_CHANGED))?
        .to_owned();
    let window_creation = i64::try_from(identity.window_creation)
        .map_err(|_| NativeError::new(codes::OC_BINDING_STALE, WINDOW_CHANGED))?;
    let service_creation = i64::try_from(identity.service_creation)
        .map_err(|_| NativeError::new(codes::OC_BINDING_STALE, WINDOW_CHANGED))?;
    Ok(NativeUploadIdentity {
        session_id: identity.target.session_id,
        window_identity,
        project_id: identity.project_id,
        window_pid: i64::from(identity.window_pid),
        window_boot: identity.window_boot,
        window_creation,
        service_id: identity.target.runtime.service_id,
        runtime_pid: i64::from(identity.target.runtime.pid),
        runtime_started_at_ms: identity.target.runtime.started_at_ms,
        service_creation,
        address: identity.service_address.to_string(),
        directory: identity.target.directory,
        location: identity.location,
    })
}

#[cfg(not(windows))]
async fn native_upload_identity(
    _hub: &crate::services::opencode_native::NativeHub,
    _session: &crate::session::Session,
    _window_identity: &str,
    _binding: &str,
) -> Result<NativeUploadIdentity, crate::services::opencode_native::types::NativeError> {
    // 逐窗身份只存在于 Windows 逐窗投影；其它平台维持受控拒绝，不把逐窗请求
    // 降级成 legacy 授权。
    Err(crate::services::opencode_native::types::NativeError::new(
        crate::services::opencode_native::types::codes::OC_RUNTIME_UNVERIFIED,
        "windowed native uploads require Windows",
    ))
}

struct NativeSignedUpload {
    object_id: String,
    path: std::path::PathBuf,
    size: u64,
    sha256: String,
}

enum NativeUploadFailure {
    Io(std::io::Error),
    Forbidden,
    Store,
}

/// 阶段 1 产物：副本已锚定发布并完成句柄身份/摘要核验，对象行尚未签发。
///
/// 回滚契约不变：`copy` 在对象行提交前 Drop 会按持有的发布后句柄删除本次副本。
struct NativePreparedUpload {
    copy: crate::remote::attachments::NativeAttachmentCopy,
    path: std::path::PathBuf,
    size: u64,
    sha256: String,
    volume_serial: String,
    file_id: String,
    /// 签发时锚定的项目根物理身份：随对象行持久化，消费副本前按同一入口复核。
    root_volume_serial: String,
    root_file_id: String,
}

/// 授权复核失败：把回滚守卫送回阻塞线程释放（按持有的发布后句柄删除副本），
/// 确保拒绝响应发出前本次副本已不可用；调度失败时当前上下文的 Drop 仍会删除。
async fn discard_native_prepared_upload(prepared: NativePreparedUpload) {
    let _ = tokio::task::spawn_blocking(move || drop(prepared)).await;
}

/// 原生逐窗附件上传签发（P2-1）：本地复制 + 授权对象行，零会话写。
///
/// 链路分三段，任一失败都不留下可用对象或副本：
/// 1. **授权解析**：已发布窗口绑定 → 完整逐窗身份（`windows_upload_queue_identity`：
///    逐窗路由/实时桥确认/原窗唯一/服务代际）；
/// 2. **锚定发布**：写盘前设备复核 → `write_native_window_attachment` 从已验证
///    `identity.directory` 逐级持有目录句柄、拒绝重解析点、发布前再次复核设备，
///    返回**持续持有发布后原写入句柄**的回滚守卫 → 在该句柄上先复核身份再限长
///    回读（实际大小 / SHA-256 / 卷序列号 / 文件 id 对应同一对象）；
/// 3. **签发前授权再复核**：副本已落盘、对象行未建时重跑**同一入口**
///    `windows_upload_queue_identity`——桥确认/绑定/服务代际必须仍当前，否则经
///    回滚守卫删除副本、不建对象行；通过后同一短事务（设备三查）签发 10 分钟
///    对象，对象行提交成功才把副本转为正式附件。
///
/// 不调用任何 OpenCode 写 API；客户端文件名与路径都不参与授权。
async fn native_window_attachment(
    st: Arc<RemoteState>,
    device_id: String,
    session: crate::session::Session,
    raw_name: String,
    window_identity: String,
    binding: String,
    body: axum::body::Bytes,
) -> Response {
    let identity =
        match native_upload_identity(&st.opencode_native, &session, &window_identity, &binding)
            .await
        {
            Ok(identity) => identity,
            Err(error) => {
                return json_no_store(
                    StatusCode::CONFLICT,
                    serde_json::json!({ "error": error.code }),
                );
            }
        };
    // 目录必须来自已核验身份且是现存绝对目录；不接受客户端任何路径输入。
    if !identity.directory.is_absolute() || !identity.directory.is_dir() {
        return json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({ "error": "OC_BINDING_STALE" }),
        );
    }
    // 设备复核前置（第 1 查）：写盘前先确认设备仍有效，绝不等到副本落盘后
    // 才第一次查吊销。读库失败按存储故障拒绝，不冒充「设备无效」。
    let now = (st.now_source)();
    match st
        .store
        .with(|conn| crate::remote::pairing::device_valid_checked(conn, &device_id, now))
    {
        Ok(true) => {}
        Ok(false) => return forbidden_defense(),
        Err(error) => {
            log::error!("session-attachment 原生逐窗设备复核失败: {error}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
    }
    // 摘要按**客户端送达的原始字节**预算，写后在发布后原句柄上读回再比对一次。
    let expected_sha256 = sha256_hex(&body);
    let expected_size = body.len() as u64;
    // 阶段 1：锚定发布副本（写盘前设备复核 + 句柄身份/摘要核验）。本阶段结束时
    // 正式副本已出现、对象行未建；回滚守卫随阶段产物移交给后续阶段。
    let write_store = Arc::clone(&st);
    let write_device = device_id.clone();
    let write_dir = identity.directory.clone();
    let write_session_id = identity.session_id.clone();
    let prepared = tokio::task::spawn_blocking(
        move || -> Result<NativePreparedUpload, NativeUploadFailure> {
            // 到期对象清理只是尽力而为：失败不阻断本次签发（授权行本身仍受
            // expires_at 约束，过期对象不会被 claim_consume 认领）。
            let cleaned = write_store.store.with(|conn| {
                crate::database::dao::opencode_upload_objects::purge_expired(conn, now)
            });
            if let Err(error) = cleaned {
                log::warn!("session-attachment 过期上传对象清理失败: {error}");
            }
            // 发布前设备复核（第 2 查）：以锚定写函数的「发布临界区前」回调执行，
            // 拒绝时暂存副本由写函数清理、正式文件从未出现（绝不把设备复核查
            // 留到落盘之后）。逐窗身份在进入本任务前已由
            // `windows_upload_queue_identity` 按已发布绑定复核，目录锚定与身份
            // 复核由写函数持有句柄完成。
            let check_device = {
                let store = Arc::clone(&write_store);
                move || -> Result<(), crate::remote::attachments::NativePublishRefusal> {
                    use crate::remote::attachments::NativePublishRefusal;
                    store
                        .store
                        .with(|conn| {
                            crate::remote::pairing::device_valid_checked(conn, &write_device, now)
                        })
                        .map_err(|_| NativePublishRefusal::StoreUnavailable)?
                        .then_some(())
                        .ok_or(NativePublishRefusal::DeviceRevoked)
                }
            };
            let copy = crate::remote::attachments::write_native_window_attachment(
                &write_dir,
                &write_session_id,
                &raw_name,
                &body,
                &check_device,
            )
            .map_err(|error| match error {
                crate::remote::attachments::NativeWriteError::Io(error) => {
                    NativeUploadFailure::Io(error)
                }
                crate::remote::attachments::NativeWriteError::Refused(
                    crate::remote::attachments::NativePublishRefusal::DeviceRevoked,
                ) => NativeUploadFailure::Forbidden,
                crate::remote::attachments::NativeWriteError::Refused(
                    crate::remote::attachments::NativePublishRefusal::StoreUnavailable,
                ) => NativeUploadFailure::Store,
            })?;
            let path = copy.path().to_path_buf();
            let (size, sha256) =
                verify_written_attachment(&copy, expected_size).map_err(NativeUploadFailure::Io)?;
            // 大小/摘要必须逐字节等于**客户端送达的原始字节**：不符即拒绝签发，
            // 失败时回滚守卫按持有的发布后句柄删除本次副本。
            if size != expected_size || sha256 != expected_sha256 {
                return Err(NativeUploadFailure::Io(std::io::Error::other(
                    "attachment copy changed before signing",
                )));
            }
            // 身份取自写入句柄记录、且已由 verify 在同一句柄上复核比对；项目根
            // 物理身份取自签发开始时打开并全程钉住的项目根句柄（发布后已复开比对）。
            let volume_serial = format!("{:08x}", copy.volume_serial());
            let file_id = format!("{:016x}", copy.file_serial());
            let root_volume_serial = copy.root_volume_serial().to_owned();
            let root_file_id = copy.root_file_id().to_owned();
            Ok(NativePreparedUpload {
                copy,
                path,
                size,
                sha256,
                volume_serial,
                file_id,
                root_volume_serial,
                root_file_id,
            })
        },
    )
    .await;
    let prepared = match prepared {
        Ok(Ok(prepared)) => prepared,
        Ok(Err(NativeUploadFailure::Io(error))) => {
            log::error!("session-attachment 原生逐窗落盘失败: {error}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "io" }),
            );
        }
        Ok(Err(NativeUploadFailure::Forbidden)) => {
            // 设备在发布前被吊销：不签发对象；本次写入的副本已由锚定写函数的
            // 发布前拒绝路径清理（正式文件从未出现）。
            return forbidden_defense();
        }
        Ok(Err(NativeUploadFailure::Store)) => {
            log::error!("session-attachment 原生逐窗发布失败: 本地库读取失败");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
        Err(error) => {
            log::error!("session-attachment 原生逐窗写任务异常: {error}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
    };
    // 阶段 2：签发前授权复核（设备复核之外）。副本已落盘、对象行未建时重跑
    // **首次解析同一入口**（`windows_upload_queue_identity`：已发布绑定、逐窗
    // 路由、实时桥确认、原窗唯一性、服务代际仍当前）。任何失败或身份漂移都经
    // 回滚守卫删除本次副本且不建对象行——已有路由但桥失效时，手机按钮关闭，
    // 直接请求上传同样失败关闭。
    let identity =
        match native_upload_identity(&st.opencode_native, &session, &window_identity, &binding)
            .await
        {
            Ok(current) if current == identity => current,
            Ok(_) => {
                discard_native_prepared_upload(prepared).await;
                return json_no_store(
                    StatusCode::CONFLICT,
                    serde_json::json!({ "error": "OC_BINDING_STALE" }),
                );
            }
            Err(error) => {
                discard_native_prepared_upload(prepared).await;
                return json_no_store(
                    StatusCode::CONFLICT,
                    serde_json::json!({ "error": error.code }),
                );
            }
        };
    // 阶段 3：设备三查 + 对象行签发（单条短事务）。失败时回滚守卫 Drop 删除本次
    // 副本；对象行提交成功才把副本转为正式附件。
    let store = Arc::clone(&st);
    let signed =
        tokio::task::spawn_blocking(move || -> Result<NativeSignedUpload, NativeUploadFailure> {
            let NativePreparedUpload {
                mut copy,
                path,
                size,
                sha256,
                volume_serial,
                file_id,
                root_volume_serial,
                root_file_id,
            } = prepared;
            let size_bytes = i64::try_from(size).map_err(|_| {
                NativeUploadFailure::Io(std::io::Error::other("attachment size overflow"))
            })?;
            let record = crate::database::dao::opencode_upload_objects::UploadObjectRecord {
                object_id: random_object_id(),
                device_id,
                session_id: identity.session_id.clone(),
                window_identity: identity.window_identity,
                window_pid: identity.window_pid,
                window_creation: identity.window_creation,
                window_boot: identity.window_boot,
                service_id: identity.service_id,
                runtime_pid: identity.runtime_pid,
                runtime_started_at_ms: identity.runtime_started_at_ms,
                service_creation: identity.service_creation,
                address: identity.address,
                directory: identity.directory.to_string_lossy().into_owned(),
                location: identity.location,
                project_id: identity.project_id,
                copy_path: path.to_string_lossy().into_owned(),
                volume_serial,
                file_id,
                root_volume_serial,
                root_file_id,
                size_bytes,
                sha256: sha256.clone(),
                created_at: now,
                expires_at: now + NATIVE_UPLOAD_OBJECT_TTL_MS,
                consumed_at: None,
                consumed_by_action_id: None,
            };
            let object_id = record.object_id.clone();
            // 签发 = 单条短事务（对象行即授权凭据；冲突时 ABORT，绝不覆盖）。
            store.store.with(|conn| {
                let tx = conn
                    .unchecked_transaction()
                    .map_err(|_| NativeUploadFailure::Store)?;
                // gate 放行后设备仍可能被吊销：与本事务同一连接再核验一次。
                // 读库失败（`Err`）按存储故障拒绝，不冒充「设备无效」。
                let device_valid =
                    crate::remote::pairing::device_valid_checked(&tx, &record.device_id, now)
                        .map_err(|_| NativeUploadFailure::Store)?;
                if !device_valid {
                    return Err(NativeUploadFailure::Forbidden);
                }
                crate::database::dao::opencode_upload_objects::issue_object(&tx, &record)
                    .map_err(|_| NativeUploadFailure::Store)?;
                tx.commit().map_err(|_| NativeUploadFailure::Store)
            })?;
            // 对象行已提交：副本转为正式附件（此前任何失败路径都会在 Drop
            // 时按持有的发布后句柄删除本次写入的副本）。
            copy.commit();
            Ok(NativeSignedUpload {
                object_id,
                path,
                size,
                sha256,
            })
        })
        .await;
    let signed = match signed {
        Ok(Ok(signed)) => signed,
        Ok(Err(NativeUploadFailure::Io(error))) => {
            log::error!("session-attachment 原生逐窗落盘失败: {error}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "io" }),
            );
        }
        Ok(Err(NativeUploadFailure::Forbidden)) => {
            // 设备在事务内被吊销：不签发对象；本次写入的副本已由回滚守卫
            // （或锚定写函数的发布前拒绝路径）清理。
            return forbidden_defense();
        }
        Ok(Err(NativeUploadFailure::Store)) => {
            log::error!("session-attachment 原生逐窗签发失败: 本地库写入失败");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
        Err(error) => {
            log::error!("session-attachment 原生逐窗写任务异常: {error}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
    };
    // path 保留兼容（消息侧旧约定）；对象授权只认 objectId。
    json_no_store(
        StatusCode::OK,
        serde_json::json!({
            "objectId": signed.object_id,
            "path": signed.path.to_string_lossy(),
            "size": signed.size,
            "sha256": signed.sha256,
        }),
    )
}

/// 在**发布后的原写入句柄**上复核对象身份，再回到起点限长读回实际字节，
/// 核验大小与 SHA-256。
///
/// 身份先于读：卷序列号 + 文件 id 必须等于写入句柄记录的身份，任何不符即
/// 拒绝签发。读取硬限 = `expected_size + 1`（再受单文件 5 MiB + 1 封顶）：
/// 读到上限说明副本比送达字节长，立即返回 IO 错误（调用方放弃签发，回滚守卫
/// 经同一句柄删除副本）；不先读到 EOF 再核身份。句柄不按路径重开，内容与
/// 身份始终对应写入的同一对象。
fn verify_written_attachment(
    copy: &crate::remote::attachments::NativeAttachmentCopy,
    expected_size: u64,
) -> std::io::Result<(u64, String)> {
    use sha2::{Digest as _, Sha256};
    use std::io::{Read as _, Seek as _, SeekFrom};
    let expected_volume_serial = format!("{:08x}", copy.volume_serial());
    let expected_file_id = format!("{:016x}", copy.file_serial());
    let mut handle = copy.file();
    // 身份先于读：写入句柄本身就是「写入并发布」的对象，不按路径重开。
    let (volume_serial, file_id) = attachment_object_identity(handle, copy.path())?;
    if volume_serial != expected_volume_serial || file_id != expected_file_id {
        return Err(std::io::Error::other(
            "attachment copy identity changed before verification",
        ));
    }
    handle.seek(SeekFrom::Start(0))?;
    // 硬限：比签发大小多 1 字节即够发现超长；再以 5 MiB + 1 封顶（请求体上限
    // 已在入口保证，这里是纵深防御）。
    let limit = expected_size
        .saturating_add(1)
        .min(NATIVE_WINDOW_ATTACHMENT_MAX_BYTES.saturating_add(1) as u64);
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut buffer = vec![0u8; 64 * 1024];
    while size < limit {
        let remaining = (limit - size).min(buffer.len() as u64) as usize;
        let read = handle.read(&mut buffer[..remaining])?;
        if read == 0 {
            break;
        }
        size += read as u64;
        hasher.update(&buffer[..read]);
    }
    if size >= limit {
        return Err(std::io::Error::other(
            "attachment copy exceeds the expected read limit",
        ));
    }
    let sha256 = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok((size, sha256))
}

/// 副本对象的卷序列号与文件 id（同一打开句柄；Windows 语义）。
#[cfg(windows)]
fn attachment_object_identity(
    file: &std::fs::File,
    _path: &std::path::Path,
) -> std::io::Result<(String, String)> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file` 持有活句柄；该 API 只写入其输出结构。
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|error| std::io::Error::other(format!("GetFileInformationByHandle: {error}")))?;
    let volume = info.dwVolumeSerialNumber;
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    // 0 / 0 不是可授权身份（部分文件系统不提供 file id）：拒绝签发，绝不空串。
    if volume == 0 || index == 0 {
        return Err(std::io::Error::other(
            "attachment file identity unavailable",
        ));
    }
    Ok((format!("{volume:08x}"), format!("{index:016x}")))
}

/// 非 Windows：没有 Windows 卷/文件 id 语义，给**确定性非空**回退（同一路径恒定）。
#[cfg(not(windows))]
fn attachment_object_identity(
    _file: &std::fs::File,
    path: &std::path::Path,
) -> std::io::Result<(String, String)> {
    let canonical = std::fs::canonicalize(path)?;
    let digest = sha256_hex(canonical.to_string_lossy().as_bytes());
    Ok((
        format!("path-{}", &digest[..16]),
        format!("path-{}", &digest[16..32]),
    ))
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 授权对象 id：随机 16 字节 hex（客户端不能指定或预测）。
fn random_object_id() -> String {
    let mut bytes = [0u8; 16];
    rand::fill(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn attachment_response(
    path: &std::path::Path,
    size: usize,
    exclude_warning: Option<String>,
) -> Response {
    let mut response = serde_json::json!({"path": path.to_string_lossy(), "size": size});
    if let Some(warning) = exclude_warning {
        response["excludeWarning"] = serde_json::Value::String(warning);
    }
    json_no_store(StatusCode::OK, response)
}

#[allow(clippy::too_many_arguments)]
fn record_saved_attachment(
    st: &RemoteState,
    (device_id, device_name): (&str, &str),
    tool: &str,
    session: &str,
    raw_name: &str,
    project: &std::path::Path,
    path: &std::path::Path,
    size: usize,
) {
    use super::attachments::{append_index_entry, sanitize_file_name, AttachmentIndexEntry};
    endpoint_audit(
        st,
        device_id,
        device_name,
        tool,
        session,
        raw_name,
        "attachment",
        "ok",
    );
    if let Some(home) = (st.home_source)() {
        append_index_entry(
            std::path::Path::new(&home),
            &AttachmentIndexEntry {
                project: project.to_string_lossy().into_owned(),
                session: session.to_owned(),
                tool: tool.to_owned(),
                name: sanitize_file_name(raw_name),
                path: path.to_string_lossy().into_owned(),
                size: size as u64,
                ts: (st.now_source)(),
            },
        );
    }
}

#[allow(clippy::too_many_arguments)]
async fn session_dsh_attachment(
    st: Arc<RemoteState>,
    _roots: Option<axum::Extension<crate::remote::files::ProtectedFileRoots>>,
    device_id: String,
    device_name: String,
    sid: String,
    raw_name: String,
    session: crate::session::Session,
    body: axum::body::Bytes,
    admission: crate::services::dsh_control::production::UploadAdmission,
) -> Response {
    use crate::services::dsh_control::production::PublishDecisionError;
    if session.dsh_subagent == Some(true) {
        return json_no_store(
            StatusCode::FORBIDDEN,
            serde_json::json!({"error": "subagent_read_only", "reasonCode": "DSH_SUBAGENT_READONLY"}),
        );
    }
    {
        let instance = session.dsh_instance_id.clone();
        let session_id = sid.clone();
        let hub = Arc::clone(&st.dsh_control);
        let owned = tokio::task::spawn_blocking(move || {
            let id = instance.as_deref().ok_or_else(|| {
                crate::services::dsh_control::error::DshError::new(
                    crate::services::dsh_control::error::codes::SESSION_OWNERSHIP_UNPROVEN,
                    "missing instance",
                )
            })?;
            hub.resolve_owned_session(id, &session_id)
        })
        .await;
        match owned {
            Ok(Ok(_)) => {
                if !st.dsh_control.write_gate_open() {
                    return json_no_store(
                        StatusCode::FORBIDDEN,
                        serde_json::json!({
                            "error": "dsh_attachment_unavailable",
                            "reasonCode": crate::services::dsh_control::error::codes::ACTION_WRITE_GATED,
                        }),
                    );
                }
                // P1-1 开关执行门（附件写盘）：开关关闭的实例不落任何附件写——
                // 归属核验通过也不放行（拒绝事实源 = 持久化开关记录）。判定含
                // 小文件读 → spawn_blocking（async worker 不做同步 IO）；join
                // 失败按 500 如实上报（不冒放行）。
                if let Some(instance_id) = session.dsh_instance_id.as_deref() {
                    let gate_hub = Arc::clone(&st.dsh_control);
                    let gate_instance = instance_id.to_owned();
                    let gate = tokio::task::spawn_blocking(move || {
                        gate_hub.check_switch_gate(&gate_instance)
                    })
                    .await;
                    match gate {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            return json_no_store(
                                StatusCode::FORBIDDEN,
                                serde_json::json!({
                                    "error": "dsh_attachment_unavailable",
                                    "reasonCode": error.code,
                                }),
                            );
                        }
                        Err(e) => {
                            log::error!("session-attachment 开关门任务异常: {e}");
                            return json_no_store(
                                StatusCode::INTERNAL_SERVER_ERROR,
                                serde_json::json!({ "error": "internal" }),
                            );
                        }
                    }
                }
            }
            Ok(Err(e)) => {
                use crate::services::dsh_control::error::codes;
                let code = match e.code {
                    codes::INSTANCE_SWITCHED => codes::INSTANCE_SWITCHED,
                    codes::HOST_NOT_RUNNING | codes::HOST_LISTENER_MISSING => {
                        codes::HOST_NOT_RUNNING
                    }
                    _ => codes::SESSION_OWNERSHIP_UNPROVEN,
                };
                return json_no_store(
                    StatusCode::FORBIDDEN,
                    serde_json::json!({"error": "dsh_attachment_unavailable", "reasonCode": code}),
                );
            }
            Err(_) => {
                return json_no_store(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({"error": "internal"}),
                )
            }
        }
    }
    let cwd = session.project_path.trim().to_string();
    if cwd.is_empty() || !std::path::Path::new(&cwd).is_absolute() {
        // 与 resume 的 no_cwd 同源口径（该会话没有项目目录信息）
        return json_no_store(
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": "no_cwd" }),
        );
    }
    // 三轮 C：已绑定 ZCode 会话的附件必须落在其精确绑定工作区内。
    if let Err((status, body)) =
        ensure_project_matches_bound_workspace(st.zcode_hub().as_ref(), &sid, &cwd)
    {
        return json_no_store(status, body);
    }
    let tool = session.agent_type.tool_id().to_string();
    // ⑤ 查询只解析归属，不能把当前代次补给异步扫描前的旧请求。
    let accepted = match session
        .dsh_instance_id
        .as_deref()
        .map(|id| admission.bind(id))
    {
        Some(Ok(accepted)) => Some(accepted),
        None => None,
        Some(Err(error)) => {
            let (reason, code) = match error {
                PublishDecisionError::InstanceClosing => ("instance_closing", "DSH_SWITCH_OFF"),
                PublishDecisionError::StaleUploadGeneration => {
                    ("stale_upload_generation", "DSH_SWITCH_OFF")
                }
                PublishDecisionError::InstanceSwitched => {
                    ("instance_switched", "DSH_INSTANCE_SWITCHED")
                }
            };
            return json_no_store(
                StatusCode::CONFLICT,
                serde_json::json!({ "error": reason, "reasonCode": code }),
            );
        }
    };
    let write_cwd = cwd.clone();
    let write_sid = sid.clone();
    let write_name = raw_name.clone();
    let write_body = body;
    let size = write_body.len();
    // 目标 1（暂存方案）：写任务沿用受理时核验并捕获的目标（cwd/会话/实例/
    // 代次——本闭包内零二次解析）。发布在 attachments 落盘函数内部完成：
    // 预检（开关执行门盘读，锁外）→ 暂存写入（临界区外）→ 发布临界区
    // （关闭旗标 + 受理代次 + 选择镜像 + hard_link 原子不覆盖，与关闭注册表
    // 同一次加锁）——「复核通过后、落盘前」的推进窗不存在。
    let write_instance = session.dsh_instance_id.clone();
    let write_hub = Arc::clone(&st.dsh_control);
    struct CancelUpload(Arc<std::sync::atomic::AtomicBool>);
    impl Drop for CancelUpload {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    let request = write_instance
        .as_ref()
        .map(|_| CancelUpload(Arc::default()));
    let request_cancelled = request.as_ref().map(|cancel| Arc::clone(&cancel.0));
    let write_state = Arc::clone(&st);
    let write_device = device_id.clone();
    let written = tokio::task::spawn_blocking(move || {
        if !write_state.store.with(|conn| {
            crate::remote::pairing::device_valid(
                conn,
                &write_device,
                chrono::Utc::now().timestamp_millis(),
            )
        }) {
            return None;
        }

        // 预检闭包 = 开关执行门复核（盘读，临界区外）：持久化开关记录不在
        // 开启窗口 → 拒。关闭/代次/镜像复核已收进发布临界区（内存，同锁）。
        let publish_gate = write_instance.clone().map(|instance_id| {
            let hub = Arc::clone(&write_hub);
            move || -> Option<crate::remote::attachments::PublishRefusal> {
                use crate::remote::attachments::PublishRefusal;
                match hub.check_switch_gate(&instance_id) {
                    Ok(()) => None,
                    Err(error) => Some(PublishRefusal::SwitchGate(error)),
                }
            }
        });
        // Option<&C> → Option<&dyn Fn> 需要显式去容器强制（外层 Option 不自动
        // unsize）。
        let publish_ref: Option<
            &(dyn Fn() -> Option<crate::remote::attachments::PublishRefusal> + Send + Sync),
        > = publish_gate.as_ref().map(|gate| {
            let gate: &(dyn Fn() -> Option<crate::remote::attachments::PublishRefusal>
                  + Send
                  + Sync) = gate;
            gate
        });
        Some(
            crate::remote::attachments::write_attachment_with_cancellation(
                std::path::Path::new(&write_cwd),
                &write_sid,
                &write_name,
                &write_body,
                publish_ref,
                // 目标 1：发布认领 =（受理时核验的实例, 受理代次）。发布走
                // 暂存+临界区（拒绝/失败零正式文件零暂存残留）。
                write_instance
                    .as_deref()
                    .zip(accepted.map(|(generation, _)| generation)),
                crate::remote::attachments::AttachmentWriteContext {
                    cancelled: request_cancelled.as_deref(),
                    selection_revision: accepted.map(|(_, revision)| revision),
                    #[cfg(unix)]
                    protected_roots: _roots.as_ref().map(|extension| &extension.0),
                },
            ),
        )
    })
    .await;
    let path = match written {
        Ok(None) => return forbidden_defense(),
        Ok(Some(Ok(p))) => p,
        Ok(Some(Err(crate::remote::attachments::AttachmentWriteError::Refused(
            crate::remote::attachments::PublishRefusal::InstanceClosing,
        )))) => {
            // 发布拒绝（关闭面）：正式文件从未出现（临界区拒在 hard_link 前
            // 或预检拒在暂存写入前），暂存已清理。409 + 机器码。
            return json_no_store(
                axum::http::StatusCode::CONFLICT,
                serde_json::json!({ "error": "instance_closing", "reasonCode": "DSH_SWITCH_OFF" }),
            );
        }
        Ok(Some(Err(crate::remote::attachments::AttachmentWriteError::Refused(
            crate::remote::attachments::PublishRefusal::StaleUploadGeneration,
        )))) => {
            // 发布拒绝（代次失配面）：受理后关闭落地/关闭+重开/切走推进过
            // 实例代次——旧上传不按新开关状态写盘。与 InstanceClosing 同族
            // （409 + 机器码 DSH_SWITCH_OFF），error 区分拒绝面。
            return json_no_store(
                axum::http::StatusCode::CONFLICT,
                serde_json::json!({
                    "error": "stale_upload_generation",
                    "reasonCode": "DSH_SWITCH_OFF"
                }),
            );
        }
        Ok(Some(Err(crate::remote::attachments::AttachmentWriteError::Refused(
            crate::remote::attachments::PublishRefusal::InstanceSwitched,
        )))) => {
            // 发布拒绝（选择切换面）：翻转落盘后到达的旧上传不得落进已切走
            // 的实例。与发送 INSTANCE_SWITCHED 同码族（409）。
            return json_no_store(
                axum::http::StatusCode::CONFLICT,
                serde_json::json!({
                    "error": "instance_switched",
                    "reasonCode": "DSH_INSTANCE_SWITCHED"
                }),
            );
        }
        Ok(Some(Err(crate::remote::attachments::AttachmentWriteError::Refused(
            crate::remote::attachments::PublishRefusal::SwitchGate(error),
        )))) => {
            // 发布点拒绝（开关门面）：与入口门拒绝同一响应形态（403 + 门码）。
            return json_no_store(
                StatusCode::FORBIDDEN,
                serde_json::json!({
                    "error": "dsh_attachment_unavailable",
                    "reasonCode": error.code,
                }),
            );
        }
        Ok(Some(Err(e))) => {
            log::error!("session-attachment 落盘失败: {e}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "io" }),
            );
        }
        Err(e) => {
            log::error!("session-attachment 写盘任务异常: {e}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
    };
    record_saved_attachment(
        &st,
        (&device_id, &device_name),
        &tool,
        &sid,
        &raw_name,
        std::path::Path::new(&cwd),
        &path,
        size,
    );
    attachment_response(&path, size, None)
}

// ==== M8 Task 11：审批端点（session-approve-options / session-approve）====
// 契约（JSON camelCase；Json 响应带 no-store——门禁下私有写/读路径）：
//   GET  /session-approve-options?session_id= → 200 {available, options:[{id,label}],
//        verifiedWith, currentVersion(…|null), drift, reason(…|null)}
//        available = **（status==Waiting ∨ 审批等待标记存在）** && 映射表有该工具
//        映射 && （标记路径跳过 detect；无标记才走 detect 命中）（T4 口径：钩子
//        事件落的等待标记是一等信号——审批等待期文件推导常判 processing，提示文本
//        又不落会话文件，标记使 macOS 红卡可达；标记路径直接出全选项）
//        ；工具无映射 / 未命中 / 非 Waiting 且无标记 → available=false
//        （options 空）；严格档（M9R Task 10）：映射 verified_with==probe-pending →
//        available=false + reason=降级文案（选项空，前端只渲染提示条）。
//        options 只含 id+label——**键位不外泄给 UI**。
//   POST /session-approve body {sessionId, optionId} → 200 {"status":"key_sent"}
//        | 404 no_session | 409 not_waiting | 404 no_mapping（降级提示走普通发送；
//        成因三态：无该工具映射 / optionId 无对应项 / probe-pending 严格档——
//        未取证=映射缺失，M9R Task 10）
//        | 200 failed{error}（注入失败 / in-flight 忙，可重试回执）。
//        等待门与 GET 同口径：**Waiting ∨ 标记**（T4）；无标记 + 非 Waiting 仍
//        409，标记不扩大放行面（回归锁 approve_without_mark_still_409_on_processing）。
// 锁纪律（M4）：KV 映射读取并入 `st.store.with` 短临界区（load_mappings_conn 直用
// 传入 conn、不自取锁，锁内只 SQL）；session_source 调用与 store.with **顺序执行不
// 嵌套**——生产 session_source 内部会锁同一把全局 DB，嵌套即自锁死锁。

/// 审批对话框的**键序档**（R1-2：按对话框模型分族，不按工具）。
///
/// 实机证据（2026-09-21，两处独立探测 + 本机复验）表明「同一工具的不同对话框
/// 键序不同」：
///
/// | 对话框 | 数字键 | 可靠路径 | 证据 |
/// |---|---|---|---|
/// | claude **AskUserQuestion** | ✅ 即选即交 | 数字 | K1 实机（批次乙） |
/// | claude **计划批准** | ❌ 无效 | ↓×k + Enter | R1-2 独立探测三样本 + 本机复验 |
/// | kimi **计划批准**（Ready to build） | ⚠️ **不可依赖** | ↓×k + Enter | R1-1 独立探测：`'2'+Enter` 误批准、`'3'` 单键拒绝——行为不一致 |
/// | codex Implement this plan | ✅ 有效 | 数字 | 本轮实机（`'1'` 关闭对话框并开工） |
///
/// 故 approve 侧不再「一律发数字」，改由本档决定：**数字直选** vs **导航确认**。
///
/// # 未覆盖的实机面（丁T2 复评 M2，如实申报——勿把本档读成「已验证可达」）
///
/// 本档只承载「**该发什么键**」的规格（来自上表的独立探测），**不含**「键到达后终端
/// 是否按预期响应」的端到端验证：
/// - kimi 计划批准框：R1-1 的证伪证明了「数字不可靠」（故改导航），但**导航序列在本
///   任务的真实会话里未复跑**（无受控会话窗口）——「点 Reject 必达」这一验收断言
///   **不可由本轮证据支持**，属未覆盖实机面；
/// - kimi 侧另有已知变体未纳入探测：R1-3 实测的 `▶ Write this file?` **四选项**工具
///   批准框（本批只做 plan_review，该变体走降级提示条，不出现该框的键序面）；
/// - claude 计划批准框的导航序列有 R1-2 三样本 + 本机复验（**已覆盖**）；codex 的
///   数字直选有 T5 实机（**已覆盖**）。
///
/// 结论口径：kimi 的卡**出卡与降级链**已由端点测试覆盖（`kimi_plan_approval_card_*`
/// / `kimi_approve_card_carries_no_plan_body`），**键序生效性**属未覆盖实机面——
/// 复验走项目技能 `win-console-inject-probe`（单工具规格定案表）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApproveDialogKeys {
    /// 数字键即选即交（codex 计划批准）——实机验证可靠
    DigitDirect,
    /// **数字优先+屏读验证+导航回退**（批次戊 E2①，用户终裁 CL-3：claude 计划批准框
    /// 数字**直接选中**——丁复审/戊探E 的「数字无效 ×5」系**注入早于选项渲染**的
    /// 假阴性）。序列：注入前屏读确认选项簇已渲染（未就绪在
    /// [`crate::inject::timing::MENU_POLL_TOTAL_MS`] 窗内轮询——裁18 通用规则）→
    /// 发数字 → 屏读验证「对话框已消失」（[`crate::inject::timing::DIGIT_VERIFY_POLL_TOTAL_MS`]
    /// 窗）→ 未生效走导航回退（既有 [`Self::NavigateConfirm`] 序列）。
    DigitFirstWithVerify,
    /// 导航确认：`↓×k + Enter`（kimi 计划批准类）——数字不可依赖（'2'+Enter 误批准
    /// 实证，未被推翻），必须按解析到的当前高亮位算步进。**kimi 恒定本档，数字禁令
    /// 是永久性安全锁（E2 加锁）**。
    NavigateConfirm,
}

/// 会话工具 → 审批对话框键序档（R1-2 定档；E2① claude 改数字优先双路径）。
///
/// **收窄口径**：codex 数字直选（实测有效）；claude 数字优先+验证回退（用户终裁，
/// 渲染等待规则消除假阴性）；kimi 导航确认（数字禁令）。未收录工具保守走
/// [`ApproveDialogKeys::NavigateConfirm`]？**不**——未知工具本就没有映射表
/// （`no_mapping` 404），到不了这里；此处只覆盖有映射的两家 + kimi。
fn approve_dialog_keys(tool: &str) -> ApproveDialogKeys {
    match tool {
        // claude：数字直接选中（用户终裁）+ 渲染等待 + 屏读验证 + 导航回退
        "claude" => ApproveDialogKeys::DigitFirstWithVerify,
        // codex：实测数字有效（Implement this plan → '1' 提交并开工）
        "codex" => ApproveDialogKeys::DigitDirect,
        // kimi：数字禁令（'2'+Enter 误批准实证）→ 导航确认（E2 锁：不得改数字档）
        _ => ApproveDialogKeys::NavigateConfirm,
    }
}

/// 投递后**验证计划**（2026-10-04 从 `digit_verify: Option<u32>` 扩展）：
/// 主键序发出后的屏读验证段与回退路径。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApproveVerifyPlan {
    /// 不验证（导航确认恒定档 kimi 等——既有行为）
    None,
    /// 主键 = 数字（E2①）：验证窗内对话框未消失 → 导航回退
    DigitFirst(u32),
    /// 主键 = 导航（2026-10-04 计划批准框，用户要求方向键优先）：验证窗内对话框
    /// 未消失 → 数字回退（CL-3：数字在计划框直接选中，渲染等待消除假阴性）
    NavFirst(u32),
}

/// 审批选项扫描产物（映射存在时的载荷；available=false 时 options 恒空）
struct ApproveScanHit {
    available: bool,
    /// 选项表（只含 id+label——键位不外泄给 UI）
    options: Vec<(String, String)>,
    verified_with: String,
    /// 工具标识（currentVersion 探测的数据源）
    tool: String,
    /// 严格档降级原因（M9R Task 10）：verified_with==probe-pending 时下发
    /// [`crate::inject::approve::PROBE_PENDING_REASON`]（前端 ApproveCard 只渲染提示条）；
    /// 其余不可批形态（非 Waiting/未命中）不给 reason（前端按自隐处理）
    reason: Option<String>,
    /// T5：本次选项是否来自**对话框屏读**（true → options 的 id 形如 `dialog:<n>`，
    /// 提交时注入数字键 n；false → 映射表二元项，走既有 approve/reject 键）
    dialog: bool,
    /// T8：审批点关联的计划内容（None = 无计划消息在场 → 前端只渲染选项）
    plan_body: Option<ApprovePlanBody>,
    /// R1-3：**降级警示**——命中审批但未读到对话框选项（终端可能正显示多选对话框，
    /// 二元键可能错位）。下发文案，前端在二元卡渲染脚注。
    degraded_hint: Option<String>,
    /// 丁T2：**计划待确认预期态**在场（消息尾部派生，见 [`plan_pending_tail_index`]）。
    /// true 且无屏读选项 → 前端渲染「计划待确认」条 +「检查终端对话框」按钮（而不是
    /// 二元/空选项组）——codex 的 `Implement this plan?` 不落状态、不落标记，这是它
    /// 唯一的入口。
    plan_pending: bool,
    /// 2026-10-04 计划批准卡：屏上选项簇带账本 FEEDBACK_OPTION 锚 → **计划批准
    /// 对话框**（前端据此渲染「计划批准」标题与反馈入口）。
    plan_dialog: bool,
    /// 反馈选项的屏上编号（Some(n) → 前端把 `dialog:n` 渲染为「告诉 Claude 要改
    /// 什么」入口而非直发按键；None = 非计划批准框或未读到反馈选项）。
    feedback_number: Option<u32>,
}

/// R1-3 降级警示文案（前端 `degrade-hint` 脚注原文；中文，与既有 reason 提示同风格）
const DEGRADED_DIALOG_HINT: &str =
    "未读到终端对话框选项——终端可能正显示多选项，二元键可能错位，建议到终端确认";

/// 丁T2 kimi 的「无屏读即不出键」降级文案（available=false + reason → 前端提示条）。
/// 依据 R1-1 实机证伪：kimi 计划批准框的数字通道**不可依赖**（`'2'+Enter` 误批准、
/// `'3'` 单键拒绝），故本工具**没有任何**可安全下发的映射表二元键——屏读失败即不出手。
const KIMI_NO_DIALOG_REASON: &str =
    "该审批需在终端对话框中选择，暂未读到选项——请在终端处理（数字键不可靠，不代按）";

/// 丁T2：**计划确认类对话框族**（codex / kimi）——两家的计划确认框都是「屏读出选项、
/// 数字/导航代按」形态，且**映射表二元键对计划框均未取证**：
///
/// - codex：映射表 `y/esc` 只对**补丁审批**（"Would you like to make the following
///   edits?"）实机取证（M8R 0.154.0）；计划框实测的是**数字直选**（T5 档案 `'1'` 关框
///   并开工），键位语义不同，不能拿 `y` 顶。
/// - kimi：R1-1 独立探测证实计划框数字通道不可依赖，映射表无可用键位。
///
/// 故本族在两处收窄（见 `approve_options_scan`）：① 端点门放宽到「计划预期态」；
/// ② 计划预期态命中且**未读到对话框选项**时不下发映射表/空选项键，改下发
/// 「计划待确认」条（`plan_pending`）。
///
/// claude **不纳入**：它的计划批准走既有 `Waiting + detect`（映射表 `approve="1"` 有
/// M8R 双场景取证），且其映射表在计划框外还有 Write 审批等已取证场景——放宽会改既有
/// 行为，属本批范围外。
fn plan_dialog_family(tool: &str) -> bool {
    matches!(tool, "codex" | "kimi")
}

/// 丁T2 复评 F3-4：**审批卡计划聚合**的工具面（与 [`plan_dialog_family`] 的分工见下）。
///
/// 任务书 T2 对 kimi 的成文要求：**kimi 的计划审批卡不含 plan 正文**——正文由 §2.2 的
/// kimi 正文卡承担（双卡矩阵按家分列差异，不是「各卡渲染同一份数据」）。故 kimi **不**
/// 进本族（审批卡载荷 `plan` 恒 null），其正文只由消息流的 `kind="plan"` 正文卡承载
/// （`content::kimi_plan_cards`，本批保留）。
///
/// 与 [`plan_dialog_family`] 的**分工**（两个族不是一回事，勿合并）：
/// - `plan_dialog_family`：**门与键位**的族（决定「计划预期态能否放宽 Waiting 门」
///   与「无屏读选项时不出映射键」）——codex **与** kimi 都在内（kimi 的
///   「Write this file?」变体要靠预期态门接住，键位面同样无键可发）；
/// - `approve_plan_family`（本函数）：**审批卡正文聚合**的族——只有 codex（claude 也
///   在内，它走的是「正文进审批卡」的既有 T8 行为）。
///
/// 为什么 claude 在内：批次丙 T8 的 claude 计划聚合（ExitPlanMode 的 plan 正文进审批卡）
/// 是**已上线且用户已接受**的行为（见 `plan_from_page` 注释与
/// `approve_card_aggregates_claude_plan_body` 回归锁）——本批只修它「被静默失效」的
/// 回归（F3-3），不改其形态。
fn approve_plan_family(tool: &str) -> bool {
    matches!(tool, "claude" | "codex")
}

/// 丁T2：**计划待确认预期态**判定（纯函数，从消息尾部派生，**无新存储**）。
///
/// 返回尾部最后一条计划类消息的下标——其**之后**不存在下列消息：
/// - `kind="user"`：用户已注入/发言 → 计划提案已被消费（任务书口径：「下一个用户
///   消息注入即清除」）；
/// - `kind="tool-call"` / `kind="tool-result"`：工具已继续执行 → 对话框已关闭
///   （kimi 批准后 wire 立即落 `tool.call ExitPlanMode` + `tool.result`，而用户消息
///   要等下一轮才出现——没有这条判据，kimi 的预期态会在批准后一直挂着）。
///
/// 计划类消息 = `kind="plan"`（claude 的 ExitPlanMode 升格 / codex 的
/// `<proposed_plan>` 升格 / kimi 的 `interaction.request.display.plan`）或
/// `kind="plan-file"`（kimi 的 plan 文件引用与 `display.path`——kimi 的「Write this
/// file?」变体（R1-3 实测）没有 plan_review，只有计划文件卡，纳入才覆盖得到）。
///
/// 判据刻意**不看状态**：codex 计划提案之后不落 Waiting（`codex_parser` 的兜底红已
/// 废），状态面没有信号——这正是本预期态存在的理由。
///
/// # 未覆盖面（丁T2 复审 N4，如实申报——勿把本判据读成「覆盖全部清除路径」）
///
/// 三条清除信号（user / tool-call / tool-result）是从**实机 wire 序列**归出来的，
/// 但**并非穷尽**：
/// - **codex 选「No, stay in Plan mode」后**：既不注入用户消息、也**不必然**产工具事件
///   （模型停在计划模式等下一轮输入）→ 尾部计划卡常在 → 预期态可能**长挂**（前端
///   「计划待确认」条持续显示，直到用户注入或有工具事件）。
/// - **取证状态（复审核查）**：203 条真机 rollout 上宽松档命中 5 条——4 条是孤立
///   `plan-file`（F3-5 刻意保留的纳入面）、1 条是真计划尾；**未观察到上述样本**，
///   故只能标为**待取证**（结论不超证据：不为其加判据、也不为它改行为）。
/// - 若将来取证到该形态，收窄点候选：要求计划卡**紧邻前一条不是 tool-result**
///   （排除「刚读完计划文件就报出正文」），或引入「codex plan 模式的模式位回读」
///   （依赖 T4 的模式栏能力，属跨任务面）。
///
/// 与 [`pending_question_tail_index`] 同族（同一份消息页、同一「其后无后续形态」骨架），
/// 两者都由 `approve_options_scan` 在**同一次**读页里消费。
pub(crate) fn plan_pending_tail_index(
    msgs: &[crate::remote::content::SessionMessage],
) -> Option<usize> {
    let last = msgs
        .iter()
        .rposition(|m| m.kind == "plan" || m.kind == "plan-file")?;
    if msgs[last + 1..]
        .iter()
        .any(|m| matches!(m.kind.as_str(), "user" | "tool-call" | "tool-result"))
    {
        return None;
    }
    Some(last)
}

/// 丁T2 复评 F3-5：**严判据**——供**问答卡的压制**使用（审批侧仍用宽松的
/// [`plan_pending_tail_index`]）。两者的唯一差别是**计划类消息的认定面**：
/// 本函数只认 `kind="plan"`（正文卡），**不认孤立的 `kind="plan-file"`**。
///
/// # 为什么必须分档（评审 I3 的误报面）
///
/// `kind="plan-file"` 是**跨工具形态判据**：任何工具结果只要提到 `plans/<名>.md`
/// （`content::extract_plan_file_ref`）就产卡——它**不是**「有一个计划在等确认」的
/// 证据，只是「某处出现过计划文件路径」。把它算作预期态，会出现：一次普通工具结果
/// 提了个 plans 目录下的文件 → 已消费的计划被**重新点成**预期态。
///
/// 两条消费通路的**误报代价不对称**（这是分档的全部理由）：
/// - **审批侧**（宽松档）：误报产出的是一张「计划待确认」提示条 —— 用户点检查、
///   屏读没读到选项、得到降级提示；**可用性不受损**（审批卡本就只有该条路径）；
///   而漏报的代价是「kimi 的 Write this file? 变体（只有文件卡、无 plan_review）
///   完全无入口」——故审批侧**保留** plan-file 纳入。
/// - **问答侧**（本档）：误报的后果是**把可作答的问答卡压掉**（`question_scan_sync`
///   直接 return None）——用户看到的是「问题在终端等我，但手机上没有卡」，
///   属**可用性受损**方向；而漏报只是回到本批之前的既有行为（问答卡照常出）。
///   故问答侧收窄到「正文卡在场」这一更强的信号。
///
/// # 「正文卡在场」为什么仍是有效的压制信号
///
/// kimi 的计划确认框（`plan_review`）在 wire 里**必然**带 `display.plan` 内联全文
/// （本机全库实录：20 条 `plan_review` 全部带 `plan` 字段）→ 必然产正文卡。
/// 故「尾部有正文卡且其后无用户消息/工具事件」= 真计划确认在场，压制成立；
/// 孤立的文件卡（如 `Wrote N bytes to …/plans/x.md` 的历史产物）不再压制。
///
/// 判据骨架与宽松档逐字相同（尾部位置 + 其后无 user/tool-call/tool-result）——
/// **只换计划类消息的认定面**，两档不漂移。
pub(crate) fn plan_pending_strict_tail_index(
    msgs: &[crate::remote::content::SessionMessage],
) -> Option<usize> {
    let last = msgs.iter().rposition(|m| m.kind == "plan")?;
    if msgs[last + 1..]
        .iter()
        .any(|m| matches!(m.kind.as_str(), "user" | "tool-call" | "tool-result"))
    {
        return None;
    }
    Some(last)
}

/// 丁T2 复审 N1：计划预期态下 POST 的**输入面判据**（纯函数，可测）。
///
/// `plan_pending` 为真时**只接受形态良好的 `dialog:<n>`**（`n` 可被 `u32` 解析——与
/// 端点 dialog 分支的 `n_str.parse::<u32>()` 同判据）；其余 id（映射表的
/// `approve`/`reject`/KV 定制 id，以及裸 `dialog:`/带空格的变体）一律拒绝。非预期态
/// 恒接受（既有路径零回归——`Waiting`/`标记` 态下 `plan_pending` 恒 false，见其计算式
/// 的短路守卫）。
///
/// **为什么必须同口径**：GET 在计划预期态下绝不下发映射键位（options 空），而 GET 的
/// options 是 POST 的**唯一合法输入面**。若 POST 仍接受映射 id，则 GET 的「绝不下发」
/// 只是前端可见面的自律，端点上留有一条键位通路（本仓库既有的 M-4 残余面的扩大）。
///
/// **本判据的充分性边界（如实申报）**：它只覆盖**输入形态**这一半——「该编号此刻真在
/// 屏幕选项表内」由 dialog 分支的**现场重解析**保证（`read_dialog_options` + 编号成员
/// 检查，防 GET→POST 之间对话框变化）。故本函数是**必要**条件而非充分条件
/// （`dialog:0` 形态合法但编号不在表内 → 端点仍拒）。抽成纯函数的理由：端点两种拒绝
/// 都收敛成 `no_mapping`，状态码分不开，不变式只能靠单测钉住。
fn plan_pending_accepts_option_id(plan_pending: bool, option_id: &str) -> bool {
    if !plan_pending {
        return true;
    }
    option_id
        .strip_prefix("dialog:")
        .is_some_and(|n| n.parse::<u32>().is_ok())
}

/// 对话框选项屏读（批次丙 T5；丁T3 起**改经 `RemoteState.dialog_probe` 缝**）。
///
/// 返回 None 的所有路径（调用方落回映射表二元卡——红线 3 降级）：
/// 非 Windows / 屏读失败 / 解析不出连续编号簇（<2 或 >9 项）。
///
/// **丁T3 改造理由（为什么不再直调 `windows_console::read_screen_window`）**：丁T3 的
/// 控制类注入守卫（[`crate::inject::dialog::blocks_control_injection`]）与本函数消费
/// 的是**同一份屏读结论**——两处各自直调 = 两份实现 + 两条降级链，而它们的松紧必须
/// 一致（「屏读见到簇」在审批侧意味着「可下发 dialog 选项」，在守卫侧意味着「拒绝控制
/// 类注入」；一处松一处紧就会出现「卡上有按钮但模式钮被拒」这类自相矛盾界面）。经缝
/// 之后只有一个屏读入口（生产实现 = `inject::dialog::probe_screen_dialog`），且测试可
/// 用假体驱动两条路径（真实屏读需要 conhost，CI 不可观测——参见 [`super::server::
/// DialogProbeFn`] 的缝理由）。
///
/// 屏读只对**已命中审批等待**的会话调用（调用点已判 hit），故不会对空闲会话白读一屏。
fn read_dialog_options(
    st: &Arc<RemoteState>,
    session: &crate::session::Session,
) -> Option<Vec<crate::inject::dialog::DialogOption>> {
    let opts = (st.dialog_probe)(session.id.as_str(), session.pid);
    if opts.is_none() {
        log::debug!("T5 屏读无对话框选项（pid={}）→ 降级二元卡", session.pid);
    }
    opts
}

/// **渲染等待版**的对话框屏读（E2①，裁18 通用规则「注入前屏读确认选项簇已渲染」）：
/// 单次屏读可能撞上重绘/未渲染（戊探E 定案：数字「无效」×5 的根因是注入早于渲染的
/// 假阴性）——在 [`crate::inject::timing::MENU_POLL_TOTAL_MS`] 窗内按
/// [`crate::inject::timing::POLL_STEP_MS`] 轮询，首个 `Some` 即返回（D20(a) 命中即停）；
/// 窗尽仍 `None` → `None`（照旧降级，不盲发数字）。
///
/// **仅 claude 数字路径消费**（渲染等待对数字档是正确性前提）；导航档不需要（不依赖
/// 渲染时序），且端点对已知失败形态不该白等一窗——故不替换 [`read_dialog_options`]
/// 的其他调用点。
fn read_dialog_options_render_wait(
    st: &Arc<RemoteState>,
    session: &crate::session::Session,
) -> Option<Vec<crate::inject::dialog::DialogOption>> {
    read_dialog_options_render_wait_with(
        || read_dialog_options(st, session),
        crate::inject::timing::poll_rounds(crate::inject::timing::MENU_POLL_TOTAL_MS),
    )
}

/// 渲染等待的**可注入内核**（评审修复抽出：`rounds` 参数化——门禁内小窗可测，
/// 不用真等 1.5s）。`probe` 返回首个 `Some` 即命中（D20(a) 命中即停）；窗尽仍
/// `None` → `None`（调用方照旧降级/拒绝——**不注入**，数字档的「未渲染不注入」面）。
fn read_dialog_options_render_wait_with(
    mut probe: impl FnMut() -> Option<Vec<crate::inject::dialog::DialogOption>>,
    rounds: u32,
) -> Option<Vec<crate::inject::dialog::DialogOption>> {
    let rounds = rounds.max(1);
    for i in 0..rounds {
        if i > 0 {
            std::thread::sleep(std::time::Duration::from_millis(
                crate::inject::timing::POLL_STEP_MS,
            ));
        }
        if let Some(opts) = probe() {
            return Some(opts);
        }
    }
    None
}

/// 审批选项扫描（同步，spawn_blocking 内调用）：会话快照（数据同源，与看板同一份）→
/// Waiting 判定 → 映射表（KV 经 store 缝）按工具找映射（tool_id 匹配）→ **严格档判定
/// （probe-pending 恒不可批，未取证不出键）** → detect 命中判定。
/// 返回 `None` = 不可批（会话不存在 / 非 Waiting / 无映射——统一 false，不给存在性
/// 预言机）；`Some` = 映射存在，携带 detect 结果 / 选项表 / verifiedWith / tool /
/// 严格档 reason。
/// 复合键说明（Task 5 教训）：本端点无 agent_type 入参，快照里按 id 找**第一个**匹配；
/// id 跨工具撞名时取第一个匹配——契约如此。
fn approve_options_scan(
    st: &Arc<RemoteState>,
    session_id: &str,
    _session: Option<crate::session::Session>,
) -> Option<ApproveScanHit> {
    // 动作路径：问答载荷组装前先取新鲜快照（按钮按下即写终端）
    let session = (st.fresh_session_source)()
        .sessions
        .into_iter()
        .find(|s| s.id == session_id)?;
    let tool = session.agent_type.tool_id().to_string();
    // T4 红卡接铃铛：Waiting 门改「Waiting ∨ 等待标记」（issue #74 根因①——审批
    // 等待期文件推导判 processing，标记是钩子事件落的一等信号；经 store.with 传
    // 连接，测试内存库零接触真实 ~/.tuvis，生产 Global 与状态链写侧同库）
    let marked = st
        .store
        .with(|conn| crate::database::dao::approval_wait::has(conn, &tool, session_id));
    // ===== 丁T2：计划预期态（codex/kimi 计划确认类对话框的唯一入口）=====
    //
    // 问题 4 根因：codex 的 `<proposed_plan>` 落盘后**没有状态变化**（codex 不落
    // Waiting——`codex_parser` 的兜底红已废），于是详情页不知道「终端正在等一个计划
    // 确认」→ 无提示条、无入口去点「检查终端对话框」。修法：**从消息尾部派生预期态**
    // （无新存储，任务书硬要求）——尾部存在计划提案消息且其后无用户消息/工具事件。
    //
    // kimi 同样受益（问题 3）：它的计划审批有 `interaction.request → Waiting` 红灯，
    // 走既有 Waiting 门；但「Write this file?」变体（R1-3 实测：无 plan_review，只有
    // 计划文件卡）不落 Waiting——预期态把它一并接住。
    //
    // **短路序（必须在 Waiting 门之前）**：codex 计划待确认时状态不是 Waiting，先判
    // Waiting 门会直接 None 掉——那正是问题 4 的根因。
    //
    // **成本**：为守短路序，`tail_page` 的读取**提前**到 Waiting 门之前——但只对
    // [`plan_dialog_family`]（codex/kimi）提前；其余工具仍走原路径（门后才读，零额外
    // IO）。下方丁T1 的尾部待决问答判定消费**同一页**（一次读，两处判据）。
    let plan_family = plan_dialog_family(&tool);
    let early_page = if plan_family {
        (st.message_source)(&tool, session_id, QUESTION_SCAN_TAIL_LIMIT).ok()
    } else {
        None
    };
    // **计划对话框族专属**：尾部计划提案 → 预期态在场（其后无 user / 无工具事件）。
    // 其余工具恒 false（不消费该判据——改它们的门等于改既有行为，超出本批范围）。
    let plan_pending = plan_family
        && early_page
            .as_ref()
            .is_some_and(|p| plan_pending_tail_index(&p.messages).is_some());
    if session.status != crate::session::SessionStatus::Waiting && !marked && !plan_pending {
        return None;
    }
    // T8 硬约束①：问题等待标记在场 → 审批卡不可用（问答模式不出允许/拒绝——
    // 问题标记同样强制 Waiting，会话满足上方 Waiting 门，须显式排除；隔离用例
    // question_mark_never_triggers_approve_card，server.rs）
    let question_marked = st
        .store
        .with(|conn| crate::database::dao::question_wait::has(conn, &tool, session_id));
    if question_marked {
        return None;
    }
    let mapping = st
        .store
        .with(crate::inject::approve::load_mappings_conn)
        .into_iter()
        .find(|m| m.tool == tool)?;
    // ===== 丁T1 复评 F-2：硬约束① 的无标记分支（codex / opencode）=====
    //
    // 根因：标记分支（上方 question_marked）只对**有钩子通道**的工具成立——claude
    // 的 PreToolUse∧AskUserQuestion 落 question_wait_marks；**codex / opencode 没有
    // 钩子**，标记永不落库，于是它们的问答在场只由「状态链语义红」体现。而
    // `hit = marked || detect(mapping, last_message)` 的 detect 是**纯文本子串**命中，
    // 问答文本由模型自由生成——模型把问题写成 "Would you like to run the following…?"
    // 时 detect 即命中，审批卡会借语义红误出（评审 I-3；这是裁3/裁9 的安全面）。
    //
    // 修法：用与问答端点**同一份判据**（[`pending_question_tail_index`]）判定本会话
    // 是否有**待决问答**在尾部——有则审批不可用（与硬约束① 同语义，只是数据源从
    // hook 标记换成消息尾部形态）。
    //
    // **成本与短路顺序（F-2 要求写明）**：
    // - 该判定需一次 `message_source` 读页；`read_plan_for_approval`（T8 计划聚合）
    //   也要读——故本函数把两者**合并为同一次读**（`page` 只取一次，plan 聚合改为
    //   吃已取到的页；见下方 `plan_from_page`）。零额外 IO。
    // - **什么时候读**：只在 `hit` 候选成立时才需要（不命中审批时读页是白付）。
    //   但 `hit` 自身依赖 detect——我们不可能先知道 hit。收敛口径：**Waiting 门
    //   已过**（本函数开头，非 Waiting 且无标记已在 L1531 返回 None）才走到这里，
    //   即「会话确实在等用户」——此时读一页判「等的是问答还是审批」是必要代价
    //   （一页 = 40 条尾部窗口，与问答端点同量级；且审批卡本就是低频事件）。
    //   未过 Waiting 门的会话（绝大多数轮询）**不读页**。
    // - **与严格档的先后**：本判定放在严格档之前（probe-pending 是「键位未取证」
    //   的另一根轴，但问答在场时连提示条都不该出——审批卡整体不适用）。严格档
    //   短路序「在 detect 之前」的既有约束不受影响（本判定在其更前，且不消费
    //   detect 结果）。
    // - **按工具收窄（复评 F2-2）**：仅对**无问答标记通道**的工具启用——claude 有
    //   标记通道（`question_marked` 已在其前面拦下），且其「AUQ 被纯文本打断、
    //   tool_result 不落盘」形态会让本判据假阳性 → 排除；判据与依据见
    //   [`tool_lacks_question_mark_channel`]。
    //   丁T2：`tail_page` 的取用已提前到上方 Waiting 门处（计划预期态门需要它；
    //   两者**同一次读**，这里只消费已取到的页）。
    //
    //   ===== 丁T2 复评 F3-3（Important）：读页与「是否套用问答判据」**解耦** =====
    //
    //   根因（评审 git 史对照确凿）：`d8db990` 时 `tail_page` 是**无条件读页**；
    //   `ed1a868`（T1 复审补丁）把它收窄成「仅 `tool_lacks_question_mark_channel`」——
    //   **claude 恒 None** → `plan_body` 恒 None → 批次丙 T8 的 claude 计划聚合
    //   （ExitPlanMode 的 plan 正文进审批卡）**静默失效**。
    //
    //   修法：读页条件覆盖**两个消费方**，判据套用条件各自独立——
    //   - ① 读页条件 = 「需要问答尾部判据」∨「需要计划聚合」（`needs_question_tail
    //     || needs_plan_body`）；claude 靠后者重新拿到页；
    //   - ② **套用问答判据**的条件仍是 `tool_lacks_question_mark_channel`（T1 裁决的
    //     安全面，一字不退——claude 的「AUQ 被纯文本打断、tool_result 不落盘」假阳性
    //     形态不受影响）。
    let needs_question_tail = tool_lacks_question_mark_channel(&tool);
    let needs_plan_body = approve_plan_family(&tool);
    let tail_page = early_page.or_else(|| {
        if needs_question_tail || needs_plan_body {
            (st.message_source)(&tool, session_id, QUESTION_SCAN_TAIL_LIMIT).ok()
        } else {
            None
        }
    });
    if needs_question_tail {
        if let Some(page) = tail_page.as_ref() {
            if pending_question_tail_index(&page.messages).is_some() {
                log::debug!(
                    "审批端点：尾部存在待决问答（无标记分支，{tool}）→ 审批不可用（硬约束①）"
                );
                return None;
            }
        }
    }
    // ===== 2026-10-04 审批卡不出修复：claude 计划预期态（第三信号）=====
    //
    // 实况取证（用户会话 bb92857b，Windows 真机）：计划批准等待时——
    // ① 钩子标记 0 行（`approval_wait_marks` / `question_wait_marks` 实测均空，
    //    claude 的 Notification/Permission 钩子不为 ExitPlanMode 落审批标记）；
    // ② 「Claude has written up a plan…」是终端**原生 UI 文案**，不落会话文件，
    //    detect（对 last_message 文本匹配 marker）恒 miss——last_message 是中文
    //    计划 prose，与 marker 无交集；
    // ③ plan_pending 此前被 [`plan_dialog_family`] 排除 claude（丁T2 的依据
    //    「claude 走既有 Waiting + detect 门就够」——该前提对计划批准不成立）。
    // 三信号全灭 → 扫描器从未走到屏读 → available=false → 审批卡自隐（手机上
    // 没有任何批准入口）。
    //
    // 修法：状态层（`monitor::status::is_waiting_for_user_input` 增 ExitPlanMode）
    // 已让该形态落 Waiting 过门；此处从**已取到的** tail_page（claude 本就因
    // plan 聚合读页，零额外 IO）补算 claude 的尾部计划挂起——与
    // [`plan_pending_tail_index`] 同一份判据，claude 不并入 [`plan_dialog_family`]
    // （那是「门前提早读页」的族：并入会让所有非 Waiting 的 claude 会话在门后
    // 白付一次读页；claude 靠状态层保证过门，门后消费已读页即可）。
    let claude_plan_pending = tool == "claude"
        && tail_page
            .as_ref()
            .is_some_and(|p| plan_pending_tail_index(&p.messages).is_some());
    // 严格档（M9R Task 10 裁决：未取证不出键）：probe-pending 映射即使 Waiting+detect
    // 命中也压为不可批——选项不下发，只给降级原因（前端提示条）；drift 判定照常
    // （probe-pending 恒判漂移，提示条与 drift 提示并存不冲突）。
    // **短路序勿动**：本判定在 detect 之前，detect 未命中同样下发 reason——提示条语义
    // =键位取证状态（未取证），非「审批中」判定；若把短路「修」到 detect 之后，会让
    // detect-miss 的真审批会话完全无提示（键位随时可能被 KV 定制回 probe-pending）
    if mapping.verified_with == crate::inject::approve::PROBE_PENDING {
        return Some(ApproveScanHit {
            available: false,
            options: Vec::new(),
            verified_with: mapping.verified_with,
            tool,
            reason: Some(crate::inject::approve::PROBE_PENDING_REASON.to_string()),
            dialog: false,
            plan_body: None,
            // 严格档是「未取证不出键」，与「降级警示」不同轴——此处不给降级文案
            degraded_hint: None,
            // **口径记录（丁T2 复评 M3）**：严格档先于一切「出卡」判定——`plan_pending`
            // 在此**硬置 false**（而非透传上方算出的值）。含义：probe-pending 的映射
            // 即使尾部确有计划提案，也不出「计划待确认」条（available=false + reason 的
            // 提示条优先，与预期态条互斥）。这是**刻意的降级收敛**——前端 ApproveCard
            // 在 `available=false` 时只渲染提示条（`hintOnly` 分支先于 planPending
            // 分支返回），两条不会同屏；硬置 false 让载荷自身也与前端行为一致，
            // 避免「载荷说预期态在场、前端却按提示条渲染」的表里不一。
            // 影响面：仅「KV 定制把映射改成 probe-pending ∧ codex/kimi 有计划提案」
            // 这一组合——此时用户看到的是键位未取证提示，而不是计划待确认条。
            plan_pending: false,
            plan_dialog: false,
            feedback_number: None,
        });
    }
    // T4：标记路径跳过 marker detect（钩子是一等信号，提示文本不落会话文件的
    // 平台上 detect 恒 miss——macOS 红卡由此可达）；marker detect 降级为无标记
    // 时的旧路径（Windows 屏读/文本命中形态）
    //
    // 丁T2：计划预期态也是**一等信号**（与标记同级）——预期态在场即视为「终端正在
    // 等这个计划确认」，跳过 detect（codex 计划提案的最后一轮消息是计划本体，审批
    // 框标题文本根本不落会话文件，detect 对它恒 miss——这与 macOS 上标记的必要性
    // 同构）。kimi 的计划框同理：wire 落 `interaction.request`，屏上标题
    // "Ready to build with this plan?" 不落任何文件。claude 的计划批准框同病同源
    // （原生 UI 文案不落 JSONL），由上方 `claude_plan_pending` 补位。
    let hit = marked
        || plan_pending
        || claude_plan_pending
        || session
            .last_message
            .as_deref()
            .map(|msg| crate::inject::approve::detect(&mapping, msg))
            .unwrap_or(false);
    // ===== 批次丙 T5：N 选项审批对话框屏读解析 =====
    //
    // 图2/图3 根因：审批对话框是 N 选一（claude 计划批准 1/2/3、codex Implement
    // this plan 1/2/3、kimi Ready to build 1=Approve/2=Reject/3=Revise），而映射表
    // 只建模二元 approve/reject → 全部降级二元卡、用户盲发数字碰运气。
    //
    // 修法：命中审批等待时**屏读可见窗口**（Windows；多行块，输入行尾读法读不到）
    // → 解析编号选项行 → 下发 N 选项（前端渲染编号按钮，点按注入该数字键）。
    //
    // **降级链（红线 3，任一步失败都不猜、不盲出键）**：
    // ① 非 Windows / 屏读失败 → 落回映射表二元卡；
    // ② 屏读成功但解析不出连续编号簇（<2 项或 >9 项）→ 同上回落；
    // ③ 解析成功且选项数 ≥ 2 → 下发对话框选项（**覆盖**映射表二元项——真实选项
    //    文本比「允许/拒绝」二元更准，这正是本任务的修复目标）。
    let dialog_options = if hit {
        read_dialog_options(st, &session)
    } else {
        None
    };
    // ===== 丁T2：kimi 的「无键位可发」防线（R1-1 安全裁决）=====
    //
    // kimi 的映射表 options 恒空（见 DEFAULT_MAPPINGS_JSON 注释：R1-1 实机证伪数字
    // 通道不可依赖；默认表不落任何键位；KV 定制可覆盖——届时 `mapping.options` 非空，
    // 本分支自然不再命中）。命中审批但没有对话框选项时分两态收敛：
    //
    // - **计划预期态在场**（Ready to build / Write this file? 两种计划确认框——R1-3
    //   实测两形态）→ 走与 codex **同一形态**：available=true + 零 options +
    //   `planPending=true` → 前端「计划待确认」条 +「检查终端对话框」按钮（用户点检查
    //   重试屏读；对话框刚绘制出来的窗口期一次重试就能拿到 N 选项）。比死胡同提示条
    //   多给一条**可操作路径**，且与 codex 的卡形态统一（两家的计划确认语义相同）。
    // - **无计划预期态**（如带标记的 Write/command 审批）→ 降级提示条
    //   （available=false + reason）：无键可发，指引去终端（§2.8）。
    //
    // **只在 kimi 落这条短路**（收窄口径）：claude/codex 的映射表有实证键位，通用降级
    // 路径（二元卡 + degradedHint / 计划预期态空选项）是它们既有的正确行为，不得改动。
    if tool == "kimi" && dialog_options.is_none() && !plan_pending {
        log::debug!("审批端点：kimi 命中审批但未读到对话框选项（无计划预期态）→ 不出键（R1-1 数字通道不可依赖）");
        // 计划正文**不下发**（F3-4：任务书要求 kimi 审批卡不含 plan 正文——正文由消息流
        // 的 kind="plan" 正文卡承担；见 [`approve_plan_family`] 的分工说明）
        return Some(ApproveScanHit {
            available: false,
            options: Vec::new(),
            verified_with: mapping.verified_with,
            tool,
            reason: Some(KIMI_NO_DIALOG_REASON.to_string()),
            dialog: false,
            plan_body: None,
            degraded_hint: None,
            // 无预期态的降级路径（上面条件已排除 plan_pending）
            plan_pending: false,
            plan_dialog: false,
            feedback_number: None,
        });
    }
    // ===== R1-3：降级态必须**明确警示**（终审 Important）=====
    //
    // 计划红线 3 要求「解析失败降级二元卡 + **防重警示**」，但原实现只回落映射二元项、
    // 无任何警示。危害面实证：终端若是多选对话框而用户点了二元「允许」→ 注入的键
    // 可能错位命中**非预期选项**（幽灵标记误选选项 1 即此）。
    //
    // 警示条件：**命中审批（hit）但屏读/解析没拿到对话框选项** —— 即「终端可能正显示
    // 一个我们没读到的多选对话框」。此时下发 `degradedHint`，前端在二元卡上渲染脚注。
    //
    // 丁T2 收窄：**计划待确认形态不叠加本警示**（`!plan_pending_without_keys`）——该
    // 形态前端**零按钮**（没有可点错的二元键），警示文案「二元键可能错位」在那里是
    // 无的放矢；该形态自己的降级表达是「点检查未命中 → 脚注提示」（前端
    // `approve-plan-check-miss`）。两处提示不重复。
    // plan_pending_effective = 家族预期态（codex/kimi，门前的 early_page 判据）
    // ∨ claude 计划预期态（2026-10-04 补位，门后消费已读页）——两处消费（本行与
    // 载荷 planPending 字段）必须同用合成值，防「hit 算了、载荷漏发」的口径漂移。
    let plan_pending_effective = plan_pending || claude_plan_pending;
    let plan_pending_without_keys = plan_pending_effective && dialog_options.is_none();
    let degraded = hit && dialog_options.is_none() && !plan_pending_without_keys;
    // ===== 2026-10-04 计划批准卡：反馈选项识别 =====
    // 屏上选项带账本 FEEDBACK_OPTION 锚（"tell claude what to change/differently"）
    // → 本对话框是 claude 计划批准框 → 下发 planDialog + feedbackOption 供前端把
    // 该选项渲染为「告诉 Claude 要改什么」反馈入口（POST 侧同判据走导航优先键序）。
    // 在 `match dialog_options`（值移动）之前算好。
    let feedback_number = dialog_options
        .as_ref()
        .and_then(|opts| crate::inject::dialog::plan_feedback_option_number(opts));
    // 选项序列化只取 id+label（key 是投递层机密，不进任何 UI 载荷）；未命中 → options 空
    // （契约：available=false 一律不给选项，移动端据此不渲染审批卡）
    //
    // 丁T2 第三档：**计划预期态 ∧ 无对话框选项 ∧ kimi** 已在上面短路掉；剩下
    // 「计划预期态 ∧ 无对话框选项 ∧ codex」→ 映射表的 y/esc 是**补丁审批**键位
    // （M8R 0.154.0 实证），对计划框未取证 → 也不能拿它顶（见 [`plan_dialog_family`]）。
    // claude 的计划批准（2026-10-04 补位）同落本形态：二元「允许='1'」对计划框是
    // 无效键（R1 实证），宁可零按钮也不给可能错位的键 → available=true + 空 options
    // + `planPending=true`：前端渲染「计划待确认」条 +「检查终端对话框」按钮。
    let (options, dialog) = match dialog_options {
        Some(opts) => (
            opts.iter()
                .map(|o| (format!("dialog:{}", o.number), o.label.clone()))
                .collect::<Vec<_>>(),
            true,
        ),
        None => (
            if hit && !plan_pending_without_keys {
                mapping
                    .options
                    .iter()
                    .map(|o| (o.id.clone(), o.label.clone()))
                    .collect()
            } else {
                Vec::new()
            },
            false,
        ),
    };
    // ===== 批次丙 T8：审批点 plan 聚合 =====
    //
    // 问题 9：计划批准时 plan 内容与审批卡分离（计划在消息流/plan 文件里，批准卡孤立）
    // ——happy 的 ExitPlanMode View 以 plan markdown 为**卡片主体**，是标准答案。
    //
    // 聚合口径（按会话工具取源，全部走既有数据面，无新增读路径）：
    // - claude：消息流里最近的 `kind="plan"` 消息（T1 已把 ExitPlanMode input.plan
    //   升格为一等计划消息）；
    // - codex：同上（T4 已把 `<proposed_plan>` 标签消息升格——两类来源在消息层已统一
    //   为 kind="plan"，故本处**不需要**按工具分支）；
    // - kimi：**不下发**（丁T2 复评 F3-4——任务书成文要求「kimi 计划审批卡不含 plan
    //   正文」，正文由 §2.2 的 kimi 正文卡承担；见 [`approve_plan_family`]）。
    //
    // 只取**最近一条**（审批针对的是最新计划）；命中即随 available 载荷下发。
    // 丁T1 复评 F-2：计划聚合吃**上方已取到的同一页**（tail_page）——原先自读一页的
    // 写法会把消息读两次；读失败（None）与无计划同收敛（降级不阻塞审批）
    //
    // 丁T2 复评 F3-3：`approve_plan_family` 同时是**读页条件**的一半（见上方
    // `needs_plan_body`）——claude 因此重新拿到页（T8 聚合回归修复）。
    let plan_body = if hit && approve_plan_family(&tool) {
        tail_page.as_ref().and_then(|p| plan_from_page(&p.messages))
    } else {
        None
    };
    Some(ApproveScanHit {
        available: hit,
        options,
        verified_with: mapping.verified_with,
        tool,
        reason: None,
        dialog,
        plan_body,
        degraded_hint: if degraded {
            Some(DEGRADED_DIALOG_HINT.to_string())
        } else {
            None
        },
        plan_pending: plan_pending_effective,
        plan_dialog: feedback_number.is_some(),
        feedback_number,
    })
}

/// 审批点 plan 聚合载荷（批次丙 T8）
struct ApprovePlanBody {
    /// 计划 markdown 全文（claude/codex：消息流 kind="plan" 消息）
    /// 或计划文件路径（kimi：T7 的 kind="plan-file" 卡）
    content: String,
    /// true = content 是**文件路径**（前端走预览读全文）；false = 直接是 markdown
    is_file: bool,
}

// 计划聚合原用独立的 APPROVE_PLAN_TAIL_LIMIT=40（与问答通道 B 同口径）；丁T1 复评
// F-2 把两者合并为**同一次读**后，窗口统一取 `QUESTION_SCAN_TAIL_LIMIT`（同为 40，
// 覆盖面不变：计划批准必然发生在计划渲染之后不久）。

/// 从**已取到的消息页**里找审批点关联的计划内容（批次丙 T8）：尾部窗口找最近一条
/// 计划类消息（`kind="plan"` 给 markdown 全文 / `kind="plan-file"` 给文件路径）。
///
/// 丁T1 复评 F-2：由原先自读一页的 `read_plan_for_approval`（**该函数已在本次重构中
/// 删除**，勿再引用）改为吃页的纯函数——审批端点现在把「待决问答判定」与「plan
/// 聚合」合并到**同一次** `message_source` 读（两次读同一份数据纯属浪费，且两次读
/// 之间会话可能变化导致两处结论不一致）。
///
/// 无计划消息 → None（前端不渲染计划主体，仅显示选项——降级不阻塞审批；
/// 这正是 happy「兜底渲染」原则的应用）。
///
/// **丁T2 补充：同一事件的「正文优先」**（kimi 专属形态）——丁T2 起 kimi 的一条
/// `interaction.request(plan_review)` 会**同时**产正文卡（`kind="plan"`）与文件卡
/// （`kind="plan-file"`，见 `content::kimi_plan_cards` 的固定顺序：正文在前）。
/// 原来的「取最近一条」此时会选中**后出的文件卡**（路径），把已经拿到的 markdown
/// 正文白白降级成路径提示。故：若最新的计划类消息是文件卡、且其**紧邻前一条**正是
/// 正文卡，则取正文（同一事件的两半，markdown 是更完整的那半）。
///
/// **为什么用「紧邻」而不是「窗口内任意正文」**：避免把**更早**的正文卡（上一版计划）
/// 与**最新**的文件卡（这一版计划）错配成一对——紧邻性是 `kimi_plan_cards` 的确定性
/// 产物，只有同一事件的两半才满足。
fn plan_from_page(msgs: &[crate::remote::content::SessionMessage]) -> Option<ApprovePlanBody> {
    // 从尾部向前找最近一条计划类消息
    let last = msgs
        .iter()
        .rposition(|m| matches!(m.kind.as_str(), "plan" | "plan-file"))?;
    // 同一事件「正文优先」：最新是文件卡 ∧ 紧邻前一条是正文卡 → 取正文
    if msgs[last].kind == "plan-file" && last > 0 && msgs[last - 1].kind == "plan" {
        return Some(ApprovePlanBody {
            content: msgs[last - 1].content.clone(),
            is_file: false,
        });
    }
    let m = &msgs[last];
    Some(ApprovePlanBody {
        content: m.content.clone(),
        is_file: m.kind == "plan-file",
    })
}

/// GET /m/api/v1/session-approve-options?session_id=（M8 审批选项卡数据源）：
/// 会话快照与映射解析在 spawn_blocking（扫描与 KV 读取均为同步阻塞调用）；
/// currentVersion 的 CLI 探测（首调 spawn `<cli> --version`）带**双重超时保护**：
/// 探测内核自身 3s 有界等待（灰1，超时结果入缓存），端点另有 5s tokio 护栏
/// （spawn_blocking 任务级，Task 10 评审提示：探测卡死不拖垮端点）——超时/任务异常
/// 按 None 处理并 log::warn。
pub async fn session_approve_options(
    State(st): State<Arc<RemoteState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(sid) = params
        .get("session_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return bad_request();
    };
    let (_policy_permit, _policy_session) = match legacy_policy_permit(&st, &sid).await {
        Ok(permit) => permit,
        Err(response) => return response,
    };

    let probe_st = st.clone();
    let scan = match policy::spawn_blocking(_policy_permit.clone(), move || {
        approve_options_scan(&probe_st, &sid, _policy_session)
    })
    .await
    {
        Ok(v) => v,
        Err(e) => {
            log::error!("session-approve-options 会话扫描任务异常: {e}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
    };
    let (
        available,
        options,
        verified_with,
        tool,
        reason,
        dialog,
        plan_body,
        degraded_hint,
        plan_pending,
        plan_dialog,
        feedback_number,
    ) = match scan {
        Some(hit) => (
            hit.available,
            hit.options,
            hit.verified_with,
            Some(hit.tool),
            hit.reason,
            hit.dialog,
            hit.plan_body,
            hit.degraded_hint,
            hit.plan_pending,
            hit.plan_dialog,
            hit.feedback_number,
        ),
        // 不可批三态（无会话 / 非 Waiting / 无映射）同形：available=false，版本字段空，
        // 无 reason（前端按卡自隐处理，与严格档 reason 提示条区分）
        None => (
            false,
            Vec::new(),
            String::new(),
            None,
            None,
            false,
            None,
            None,
            false,
            false,
            None,
        ),
    };
    // CLI 版本探测（仅映射存在时；进程级缓存，首调一次 spawn）：5s 超时保护
    let current_version = match tool.as_deref() {
        Some(t) => {
            let probe_tool = t.to_string();
            match tokio::time::timeout(
                std::time::Duration::from_secs(5),
                policy::spawn_blocking(_policy_permit.clone(), move || {
                    crate::inject::approve::cached_cli_version(&probe_tool)
                }),
            )
            .await
            {
                Ok(Ok(v)) => v,
                Ok(Err(e)) => {
                    log::warn!("CLI 版本探测任务异常（tool={t}）: {e}");
                    None
                }
                Err(_) => {
                    log::warn!("CLI 版本探测超时（tool={t}），currentVersion 按未知处理");
                    None
                }
            }
        }
        None => None,
    };
    // drift：映射存在时按 verifiedWith vs current（探测失败按 "unknown"）判定
    let drift = tool.is_some()
        && crate::inject::approve::is_version_drift(
            &verified_with,
            current_version.as_deref().unwrap_or("unknown"),
        );
    json_no_store(
        StatusCode::OK,
        serde_json::json!({
            "available": available,
            "options": options
                .iter()
                .map(|(id, label)| serde_json::json!({ "id": id, "label": label }))
                .collect::<Vec<_>>(),
            "verifiedWith": verified_with,
            "currentVersion": current_version,
            "drift": drift,
            // 严格档降级原因（M9R Task 10）：probe-pending 时为中文提示原文，其余 null
            // （前端 ApproveOptionsView.reason?: string，null 不触发提示条渲染）
            "reason": reason,
            // T5：选项来自对话框屏读（true → 前端渲染「对话框选项」风格 + 编号徽标；
            // id 形如 dialog:<n>，点按注入数字键 n）
            "dialog": dialog,
            // T8：审批点 plan 聚合（计划确认类审批卡主体聚合 plan 内容——happy 的
            // ExitPlanMode View 以 plan markdown 为卡片主体，用户不必再去消息流翻）
            // null = 无计划消息在场（前端只渲染选项，降级不阻塞审批）
            "plan": match &plan_body {
                Some(b) => serde_json::json!({ "content": b.content, "isFile": b.is_file }),
                None => serde_json::Value::Null,
            },
            // R1-3：降级警示（命中审批但未读到对话框选项）——前端在二元卡渲染脚注；
            // null = 未降级（读到对话框选项，或本就非审批态）
            "degradedHint": degraded_hint,
            // 丁T2：**计划待确认预期态**（消息尾部派生）——codex/kimi 的计划确认框不落
            // 状态/标记，这是它唯一的可见信号。前端据此渲染「计划待确认」条 +「检查终端
            // 对话框」按钮（`available=true` 且此字段 true 且 `dialog=false` → 空 options
            // 不是错误，是「还没读到选项，点检查重试」）。
            "planPending": plan_pending,
            // 2026-10-04 计划批准卡：屏上选项带 FEEDBACK_OPTION 锚 → claude 计划批准框
            // （前端渲染「计划批准」标题与反馈入口）
            "planDialog": plan_dialog,
            // 反馈选项的屏上编号（如 "dialog:3"；null = 非计划批准框）——前端把该
            // 选项渲染为反馈入口，点击走 /session-plan-feedback 的 start 动作
            "feedbackOption": feedback_number.map(|n| serde_json::json!(format!("dialog:{n}"))),
        }),
    )
}

/// 模式端点的审计摘要**文案单点**（M4：成功臂与止血门拒绝臂各写一份格式化迟早漂移，
/// 而账本正是拿它对账）。
///
/// 组+档一起进摘要——二维工具的组是语义的一部分：只记「切换至默认」无法区分是模式组
/// 的默认还是权限组的默认。`Mode` 组沿用历史措辞「切换模式至 X」（与前端 ModeBar 的
/// 「模式」组标题一致）；其余组按组屏显标签出「切换{组}至 X」（如「切换权限至 只读」）。
fn mode_audit_content(group: crate::inject::mode::ModeGroupId, label: &str) -> String {
    if group == crate::inject::mode::ModeGroupId::Mode {
        format!("切换模式至 {label}")
    } else {
        format!("切换{}至 {label}", group.label())
    }
}

/// 审批端点的审计 action 词表（**判据单点**：成功臂与止血门拒绝臂共用——两臂各写
/// 一份 match 迟早漂移，而账本正是拿它对账）。
///
/// approve/reject 语义化；`dialog:<n>`（R1-4：对话框选项语义上是**批准动作**，用户在
/// 真实选项里选了一个）归 approve——与 C-23 文档「审计 action=approve、
/// content=dialog:N」一致，原实现落 "key"+warn 属域外兜底路径的误伤；域外 id（KV
/// 定制表可含任意 id）不进词表——收敛为 "key" 并 `log::warn` 留痕，防自由文本污染
/// 审计 action 列（AuditLogSection 前端「原样小写展示」契约不受影响）。
fn approve_audit_action(option_id: &str) -> &'static str {
    match option_id {
        "approve" => "approve",
        "reject" => "reject",
        d if d.starts_with("dialog:") => "approve",
        other => {
            log::warn!("审批动作域外 id：{other}，审计记 key");
            "key"
        }
    }
}

/// 权限菜单端点的审计摘要**文案单点**（第二轮复评 M-a：拒绝臂与两个成功臂此前各写死
/// 一份，三处迟早漂移，而账本正是拿它对账）。形态与既有成功臂文案逐字对齐：
///
/// - `open`（打开菜单）→ `打开权限菜单（终端菜单单选）`；
/// - `pick` + 编号 → `终端菜单第 {n} 项（权限切换）`；
/// - `pick` 缺编号 → `终端菜单选择项（权限切换，编号缺省）`——**只在止血门拒绝臂可达**
///   （成功臂的 `pick` 在更后方有 400 缺号门，走不到这里），如实记「缺省」而不编编号。
fn menu_audit_content(action: &str, number: Option<u32>) -> String {
    match (action, number) {
        ("pick", Some(number)) => format!("终端菜单第 {number} 项（权限切换）"),
        ("pick", None) => "终端菜单选择项（权限切换，编号缺省）".to_string(),
        _ => "打开权限菜单（终端菜单单选）".to_string(),
    }
}

/// POST /m/api/v1/session-approve 请求体（camelCase；字段全 default——缺参不触发
/// axum 提取器 422，由 handler 统一按契约给 400 bad_request）
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionApproveReq {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub option_id: String,
}

/// POST /m/api/v1/session-approve（M8 红卡一键应答）：
/// - 缺参 → 400；设备 cookie 缺失 → 403 防御（gate 已拦，理论不可达）；
/// - 会话不在快照 → 404 no_session；非 Waiting → 409 not_waiting（映射解析在其后，
///   运行中会话不付出 KV 读取代价）；
/// - **codex APP 会话 → 409 `app_form_pending`（Task 15 止血门，2026-10-12）**：判据单点
///   [`codex_app_form`]（`tool == codex ∧ form == App`）；**门位在会话定位之后、Waiting /
///   计划预期态判据与 dialog 选项解析（含屏读）之前**——APP 没有控制台，CLI 键序通道对
///   它就是**错误通道**（codex 默认审批映射 `approve→"y"` / `reject→"esc"` 走映射表**不读
///   屏、直接发键**，与三写入口同根因），故协议臂落地前一律拒绝。`reason` =
///   [`APP_FORM_PENDING_REASON`]（移动端 `approveErrorCopy` 原样渲染，缺省走同义兜底
///   常量）；**读侧 `/session-approve-options` 不受门**、CLI 形态零变化。摘门条件见
///   `docs/engineering/specs/2026-10-12-codex-app-form-止血门底料与摘门条件.md`。
///
/// **等待门（丁T2 F3-2 起）**：与 GET **同口径** = `Waiting ∨ 审批标记 ∨ 计划预期态`
/// （计划预期态按 `plan_dialog_family` 收窄到 codex/kimi；判据用与 GET 同一份
/// [`plan_pending_tail_index`]）。放宽的理由见该函数文档（codex 计划待确认的真机状态
/// 是 Idle + 无标记——只放宽 GET 会让卡片挂上后点按必 409）。
///
/// **计划预期态下的输入面（丁T2 复审 N1）**：`plan_pending` 为真时**只接受
/// `dialog:<n>`**，映射表 id（`approve`/`reject`/KV 定制的任意 id）一律 404 no_mapping
/// ——与 GET 的「该态绝不下发映射键位」对称（GET 的 options 是 POST 的唯一合法输入面）。
///
/// **残余面如实申报（丁T1 复评 M-4）**：本端点**不走 detect**（既有契约：客户端只
/// POST 它从 GET 拿到的 option id，而 GET 已把 detect / 待决问答两道门走过——见
/// `approve_options_scan`）。因此「旁路客户端**直发** POST + 合法 optionId」不在
/// 防线内：问答待决（语义红）或审批文本未命中的会话，理论上仍能被直发 POST 触发
/// 映射键位。前端唯一调用点是 ApproveCard（`available=false` 时零按钮、零 POST
/// 入口），正常路径不可达。若将来需要收口，落点是本 handler 的 Waiting 门之后加
/// 同款判定（代价：每次 POST 多一次消息读——目前刻意不做，见 T1 复评裁决）。
///
/// **M-4 残余的边界（N1 收口后）**：`plan_pending` 态的映射键位通路**已关闭**（N1）；
/// 残余面仍限「Waiting/标记态 ∧ 未命中 detect ∧ 旁路直发」这一组合——与 T1 复评时
/// 相比**未扩大**（F3-2 曾把它扩到计划预期态，N1 已收回）。
///
/// - 映射表无该工具映射 / optionId 无对应项 / probe-pending 严格档（M9R Task 10：
///   未取证不出键，按键位映射缺失处理）/ 计划预期态下的非 dialog id（N1）→ 404
///   no_mapping（降级提示走普通发送）；
/// - in-flight 守卫忙（flush 循环/直发/插队/detached 旧投递正在投递该会话）→ 200
///   failed 提示重试。守卫取在 spawn_blocking 闭包内（fff9c29 flush 循环事件臂同款，
///   F1 断连双投修复——handler 断连不再提前释放守卫）；忙让位无投递发生，不写审计
///   （既有口径：与 retract/jump 忙让位一致）；
/// - 投递 `injector.locate_and_send_key_spec(pid, key, spec)`（F2：spec = 该会话工具
///   的族规格，先 `families::family_for` 再 `FALLBACK_SPEC` 兜底，与 Task 5 try_flush
///   同款——KV 自定义映射若配方向键，B 族 codex 须 VK+scan 键形态，无族默认的 A 族
///   形态〔vk=0 字符流〕会被静默吞）：**不带 [mobile] 前缀**——按键非文本；
///   成功 → 200 key_sent；失败 → 200 failed{error}（可重试回执）。
///   // M11：会话路由含无头通道时，此处按 approve option 分派 control_message 而非按键
///   （选项卡 UI 与端点契约通道无关，届时只扩这一处分派）
/// - 审计：action=approve/reject 语义化（词表**单点** [`approve_audit_action`]，成功臂与
///   止血门拒绝臂共用），域外 id 收敛为 "key"（log::warn 留痕），result=ok/failed:{e}，
///   channel=injector.name()，content=optionId（协议标识，stable 于展示文案定制）；
///   **止血门拒绝另落一行**：result=`refused:app_form_pending`（action 走同一函数、
///   content 仍为 optionId——与成功行同形，「开发中」状态对账本可查）。
pub async fn session_approve(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Json(req): Json<SessionApproveReq>,
) -> Response {
    let sid = req.session_id.trim().to_string();

    let option_id = req.option_id.trim().to_string();
    if sid.is_empty() || option_id.is_empty() {
        return bad_request();
    }
    let Some((device_id, device_name)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    let (_policy_permit, _policy_session) = match legacy_policy_permit(&st, &sid).await {
        Ok(permit) => permit,
        Err(response) => return response,
    };
    // 任务 8 旧路径防双投屏障：审批也是旧写入口（终端键序）——取同会话 read permit
    // 持到注入与落账结束；归属复查在会话查找的**同一 spawn_blocking 临界区**内
    // （先于任何屏读与键位组装）。
    // 许可不可失败（M-1）：锁等待不是错误，没有需要兜底的 500 死臂。
    let _native_permit = st.opencode_native.try_legacy_permit(&sid).await;
    // 会话查找 + Waiting 复核 + 映射/选项解析（一个 spawn_blocking：扫描与 KV 读取
    // 均为同步阻塞；session_source 与 store.with 顺序执行不嵌套——生产 session_source
    // 内部自取全局 DB 锁，嵌套即自锁死锁，M4 纪律）
    let probe_st = st.clone();
    let probe_sid = sid.clone();
    let probe_opt = option_id.clone();
    let lookup = match policy::spawn_blocking(_policy_permit.clone(), move || {
        // 只能使用已通过旧交互准入的新鲜快照；不能再扫到另一个目标。
        let Some(session) = _policy_session else {
            return Err("no_session");
        };
        // ===== 任务 8：原生归属屏障（同临界区复查，先于一切屏读/键位）=====
        // 已归 Native 的会话：键位永不交付给旧 FIFO（409 OC_ROUTE_CHANGED）。
        // M-2：归属读失败按内部错误上行（不得当成「未归原生」放行）。
        match native_owned(&probe_st, &probe_sid) {
            Ok(true) => return Err(super::opencode_native::ROUTE_CHANGED_ERR),
            Ok(false) => {}
            Err(e) => {
                log::error!("session-approve 原生归属读取失败（会话 {probe_sid}）: {e}");
                return Err("internal");
            }
        }
        // ===== Task 15 止血门（I2 复评，2026-10-12 P0）：**同根因的兄弟写路径** =====
        //
        // 根因与三写入口（session-mode/switch・session-mode/menu・
        // session-question/answer，见 [`codex_app_form`] 文档）**完全同类**：codex APP
        // 会话没有控制台，CLI 键序通道对它就是错误通道。而 codex 的默认审批映射
        // （[`crate::inject::approve::DEFAULT_MAPPINGS_JSON`]：approve→"y" /
        // reject→"esc"，verified_with=0.154.0，**不是** probe-pending 严格档）在本端点
        // **走映射表这条路径不读屏、直接发键**——APP 卡片在 Waiting（`derive_app_status`
        // 停更）或计划预期态下给出的「允许/拒绝」点下去，就是向无控制台宿主注入
        // y / esc。故本端点并入同一道门。
        //
        // **门位：会话定位之后、Waiting/计划预期态判据与 dialog 选项解析（含
        // `read_dialog_options_render_wait` 屏读）之前**——与三写入口「任何屏读与注入
        // 之前」同一口径（APP 无屏可读，读屏还要先 attach 控制台，纯白付代价）。读侧
        // `/session-approve-options`（GET）**不受门**，与「GET 类端点不受门」一致。
        if codex_app_form(&session) {
            return Err(APP_FORM_PENDING_CODE);
        }
        // T4：Waiting 门改「Waiting ∨ 等待标记」（与 approve-options 同口径——
        // 审批等待期状态判 processing，标记经 store.with 点查）
        let tool = session.agent_type.tool_id().to_string();
        let marked = probe_st
            .store
            .with(|conn| crate::database::dao::approval_wait::has(conn, &tool, &probe_sid));
        // ===== 丁T2 复评 F3-2（Critical）：POST 门并入**计划预期态** =====
        //
        // 根因：GET 的门已放宽到「Waiting ∨ 标记 ∨ 计划预期态」，而 POST 仍只有
        // 「Waiting ∨ 标记」——codex 计划待确认 = **Idle + 无标记**（真机状态见
        // `plan_pending_tail_index` 文档），于是卡片挂上后**点 N 选项必回 409
        // not_waiting**（前端显示「会话不在等待状态」，用户点了等于没点）。
        //
        // 修法：与 GET **同一份判据、同一条收窄**（[`plan_pending_tail_index`] +
        // [`plan_dialog_family`]）——绝不复制粘贴出第二份实现（两处口径漂移正是本
        // 缺陷的成因模式）。
        //
        // **成本与短路序（评审要求写明）**：只在**计划对话框族**（codex/kimi）上读页，
        // 且只在「Waiting 门即将失败」时才读（`!marked && status != Waiting` 的短路
        // 前置条件在下方 `||` 求值顺序里天然成立——Rust 的 `||` 短路）：
        // `Waiting || marked || plan_pending` 中前两项为真时**不会**走到读页分支。
        // 非计划族工具（claude/opencode/…）恒 false，**零额外 IO**（T1 的「claude
        // 不受尾部判据影响」裁决同样保持——这里读的是计划预期态，不是问答判据）。
        let plan_pending = plan_dialog_family(&tool)
            && !marked
            && session.status != crate::session::SessionStatus::Waiting
            && (probe_st.message_source)(&tool, &probe_sid, QUESTION_SCAN_TAIL_LIMIT)
                .ok()
                .is_some_and(|p| plan_pending_tail_index(&p.messages).is_some());
        if session.status != crate::session::SessionStatus::Waiting && !marked && !plan_pending {
            return Err("not_waiting");
        }
        // T8 硬约束①：问题等待标记在场 → 审批应答不可用（409 not_waiting 同形收敛，
        // 键位永不出手——问答会话的键位面只有问答端点承载）
        if probe_st
            .store
            .with(|conn| crate::database::dao::question_wait::has(conn, &tool, &probe_sid))
        {
            return Err("not_waiting");
        }
        let mapping = probe_st
            .store
            .with(crate::inject::approve::load_mappings_conn)
            .into_iter()
            .find(|m| m.tool == tool);
        // 严格档（M9R Task 10 裁决：未取证不出键）：probe-pending 映射按键位映射缺失
        // 处理（与无映射同收敛 no_mapping 404，降级提示走普通发送）——未取证键位永不
        // 经本端点出手
        if mapping
            .as_ref()
            .is_none_or(|m| m.verified_with == crate::inject::approve::PROBE_PENDING)
        {
            return Err("no_mapping");
        }
        // ===== 批次丙 T5：对话框选项（id 形如 `dialog:<n>`）=====
        //
        // 屏读解析出的选项走**数字键**注入（n = 屏上编号）。安全性：只有「当前屏
        // 幕上确实存在该连续编号簇」才下发（GET 与 POST 同源解析——POST 现场重解析，
        // 防 GET→POST 之间对话框变化导致注入陈旧数字；重解析失败即拒，不盲发）。
        if let Some(n_str) = probe_opt.strip_prefix("dialog:") {
            let n: u32 = n_str.parse().map_err(|_| "no_mapping")?;
            // **现场重解析**（防 GET→POST 之间对话框变化导致注入陈旧键；同时导航
            // 需要**当前高亮位**——那是此刻屏幕上的状态，不能用 GET 时的快照）。
            // E2① 渲染等待（裁18，仅 claude 数字路径）：数字档的假阴性根因是「注入
            // 早于选项渲染」——claude 的重解析在 MENU_POLL_TOTAL_MS 窗内轮询，簇
            // 未渲染不注入；codex/kimi 维持单次读（导航档不依赖渲染时序，且避免
            // 端点对已知失败形态白等一窗）
            let digit_first = matches!(
                approve_dialog_keys(&tool),
                ApproveDialogKeys::DigitFirstWithVerify
            );
            let opts = if digit_first {
                read_dialog_options_render_wait(&probe_st, &session)
            } else {
                read_dialog_options(&probe_st, &session)
            }
            .ok_or("no_mapping")?;
            if !opts.iter().any(|o| o.number == n) {
                return Err("no_mapping");
            }
            // ===== 2026-10-04 计划批准卡：计划批准框 → **导航优先** =====
            // 用户明确要求「方向键切过去再选」；R1 实证 ↓×k+Enter 在计划框三样本
            // 全效。判据 = 屏上选项带账本 FEEDBACK_OPTION 锚
            // （[`crate::inject::dialog::plan_feedback_option_number`] 单点）。
            // 构造失败（无唯一高亮——不猜起点）→ 保守回落数字直选（E2① CL-3：
            // 数字在计划框直接选中，渲染等待已消除「数字无效」假阴性）。
            // 非计划框维持 R1-2/E2① 键序档，一字不动。
            let (keys, verify_plan) =
                if crate::inject::dialog::plan_feedback_option_number(&opts).is_some() {
                    match crate::inject::dialog::navigation_sequence(&opts, n) {
                        Ok(seq) => (seq, ApproveVerifyPlan::NavFirst(n)),
                        Err(e) => {
                            log::debug!("计划批准框导航构造失败（{e}）→ 回落数字直选（CL-3）");
                            (vec![n.to_string()], ApproveVerifyPlan::DigitFirst(n))
                        }
                    }
                } else {
                    // R1-1/R1-2：按对话框模型选键序档——kimi 的计划批准框数字不可依赖
                    // （可能误批准）→ 走导航确认；codex 数字有效 → 直选
                    let keys = match approve_dialog_keys(&tool) {
                        ApproveDialogKeys::DigitDirect => vec![n.to_string()],
                        // E2① 数字优先：首段发数字（生效与否由投递段屏读验证 + 导航回退）
                        ApproveDialogKeys::DigitFirstWithVerify => vec![n.to_string()],
                        ApproveDialogKeys::NavigateConfirm => {
                            crate::inject::dialog::navigation_sequence(&opts, n).map_err(|e| {
                                log::debug!("R1 导航序列构造失败（{tool}）: {e}");
                                "no_mapping"
                            })?
                        }
                    };
                    let verify_plan = if digit_first {
                        ApproveVerifyPlan::DigitFirst(n)
                    } else {
                        ApproveVerifyPlan::None
                    };
                    (keys, verify_plan)
                };
            return Ok((
                session,
                tool,
                crate::inject::approve::ApproveOption {
                    id: probe_opt.clone(),
                    label: format!("对话框选项 {n}"),
                    // key 字段承载**多键序列**（逗号分隔的既有约定见 families 注释？
                    // 不——此处改为下方 seq 直传，key 保留首键仅为审计可读）
                    key: keys.join(","),
                },
                keys,
                verify_plan,
            ));
        }
        let Some(option) =
            mapping.and_then(|m| crate::inject::approve::option_by_id(&m, &probe_opt).cloned())
        else {
            return Err("no_mapping");
        };
        // ===== 丁T2 复审 N1（Important）：计划预期态下**只放行 dialog 选项** =====
        //
        // 契约不对称（复审读码 + 插桩实测确认）：GET 在计划预期态下**绝不下发映射键位**
        // （`plan_pending_without_keys` → options 空；kimi 分支同理），而 POST 越过
        // `not_waiting` 门后，非 `dialog:` 的 optionId 会落到这里取映射表键位——旁路
        // 客户端 POST `{optionId:"approve"}` 实测注入 `y`（codex 计划框的补丁审批键位）。
        // 修前该组合是 409（更安全）；F3-2 放宽门后变成了可达 → 属**本轮引入的面**，
        // 故本轮收口。
        //
        // 为什么 GET 与 POST 在这一态必须同口径：GET 的 options 是 POST 的**唯一合法
        // 输入面**（前端只 POST 它从 GET 拿到的 id）。GET 既然判定「此态无可安全下发的
        // 映射键位」（计划框的键位语义与映射表二元键不同——见 `approve_plan_family`
        // 文档），POST 就必须拒绝同类的映射键位 id；否则 GET 的「绝不下发」只是前端
        // 可见面的自律，端点上仍有一条键位通路（本仓库既有的 M-4 残余面的扩大）。
        //
        // 判据走纯函数 [`plan_pending_accepts_option_id`]（**判据即行为**，不是并行声明
        // ——端点两种拒绝都收敛成 `no_mapping`，从状态码无法区分，故把不变式抽出来
        // 让单测直接钉住）。`dialog:<n>` 在上方分支已 return，走到这里只可能是映射 id。
        if !plan_pending_accepts_option_id(plan_pending, &probe_opt) {
            log::debug!(
                "审批端点：计划预期态下不接受映射键位（{probe_opt}）→ no_mapping（N1 契约对齐）"
            );
            return Err("no_mapping");
        }
        let keys = vec![option.key.clone()];
        Ok((session, tool, option, keys, ApproveVerifyPlan::None))
    })
    .await
    {
        Ok(v) => v,
        Err(e) => {
            log::error!("session-approve 会话扫描任务异常: {e}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
    };
    let (session, tool, option, keys, verify_plan) = match lookup {
        Ok(v) => v,
        Err(code) => {
            // codex APP 止血门（I2）：409 + 审计（其余校验失败码维持下方「零注入零
            // 审计」口径——本条是投递路拒绝，须留痕供事后核对，与三写入口同形）。
            // 留痕走单点 [`audit_app_form_pending`]（tool 恒 codex）；action 走与成功臂
            // **同一个**纯函数 [`approve_audit_action`]（防两臂词表漂移），
            // content = optionId（与成功臂同形，见端点文档的审计契约）。
            if code == APP_FORM_PENDING_CODE {
                audit_app_form_pending(
                    &st,
                    &device_id,
                    &device_name,
                    &sid,
                    &option_id,
                    approve_audit_action(&option_id),
                );
                return app_form_pending_response();
            }
            // 任务 8：原生归属屏障拒绝——统一 409 OC_ROUTE_CHANGED 回执（零注入零审计，
            // 与其余校验失败同口径）
            if code == super::opencode_native::ROUTE_CHANGED_ERR {
                return super::opencode_native::route_changed_response();
            }
            // M-2：归属读失败（fail-closed）——按内部错误回执，绝不按「未归原生」继续
            if code == "internal" {
                return json_no_store(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({ "error": "internal" }),
                );
            }
            let status = if code == "not_waiting" {
                StatusCode::CONFLICT
            } else {
                StatusCode::NOT_FOUND
            };
            return json_no_store(status, serde_json::json!({ "error": code }));
        }
    };
    // F2：按键按该会话工具取族规格（先 family_for 再 FALLBACK 兜底，与 Task 5
    // try_flush 同款）——族表未收录的工具（路由层已拦）走快消费者默认口径
    let spec = crate::inject::families::family_for(&tool)
        .unwrap_or(crate::inject::families::FALLBACK_SPEC);
    // M11：会话路由含无头通道时，此处按 approve option 分派 control_message 而非按键
    let injector = st.injector.clone();
    let pid = session.pid;
    let approve_sid = sid.clone();
    // 投递后验证计划（E2① 数字档 / 2026-10-04 计划框导航档；来源=lookup 的 dialog
    // 分支，非对话框路径恒 None）——变量已在上方解携带出
    // 守卫与投递同生命周期于 spawn_blocking 闭包内（fff9c29 flush 循环事件臂同款，F1
    // 断连双投修复）：handler 断连（弱网/隧道掐断慢投递）不再提前释放守卫——detached
    // 投递全程占位，新触发取不到名额即让位。忙 → None 哨兵：让位不投递亦不落审计
    // （无投递发生不写审计——retract/jump 忙让位同口径）
    let attempt = policy::spawn_blocking(_policy_permit.clone(), move || {
        // `?` = 守卫忙（try_acquire_inflight 得 None）→ 闭包哨兵返回 None：让位不投递
        let _guard = crate::inject::queue::try_acquire_inflight(&approve_sid)?;
        // 逐键投递（导航确认是多键序列：↓×k + Enter）；首错即停
        // （半途失败不可盲目重试全序列——已发键已生效，前端按 failed 提示核对终端）
        let mut result = Ok(());
        for key in &keys {
            if let Err(e) = injector.locate_and_send_key_spec(pid, key, &spec) {
                result = Err(e);
                break;
            }
            // 导航键之间有间隔，给 TUI 重绘时间（实测 ↓ 后立即 Enter 偶有竞态）
            std::thread::sleep(std::time::Duration::from_millis(
                crate::inject::families::SUBMIT_DELAY_MS,
            ));
        }
        // ===== 投递后屏读验证（E2① 数字档 / 2026-10-04 计划框导航档；仅首段投递
        // 成功才验证——半途失败已置 Err，前端按 failed 提示核对终端）=====
        match verify_plan {
            ApproveVerifyPlan::None => {}
            ApproveVerifyPlan::DigitFirst(n) if result.is_ok() => {
                let (fallback_keys, send_err) = verify_digit_then_fallback(
                    n,
                    || crate::inject::dialog::probe_screen_dialog(pid),
                    |key| injector.locate_and_send_key_spec(pid, key, &spec),
                    || {
                        std::thread::sleep(std::time::Duration::from_millis(
                            crate::inject::timing::POLL_STEP_MS,
                        ));
                    },
                    || {
                        std::thread::sleep(std::time::Duration::from_millis(
                            crate::inject::families::SUBMIT_DELAY_MS,
                        ));
                    },
                    crate::inject::timing::poll_rounds(
                        crate::inject::timing::DIGIT_VERIFY_POLL_TOTAL_MS,
                    ),
                );
                match (fallback_keys, send_err) {
                    (DigitVerifyOutcome::FellBack { keys }, Some(e)) => {
                        result = Err(e);
                        log::warn!(
                            "E2 导航回退中途发送失败（已发 {keys:?}）——请人工核对终端（pid={pid}）"
                        );
                    }
                    (DigitVerifyOutcome::Confirmed, None) => {
                        log::debug!("E2 数字直选生效（对话框已消失，pid={pid}）")
                    }
                    (DigitVerifyOutcome::FellBack { keys }, None) => {
                        log::info!("E2 数字直选未生效（对话框仍在），导航回退 {keys:?}（pid={pid}）")
                    }
                    (DigitVerifyOutcome::NavigationRefused(why), None) => {
                        log::warn!("E2 导航回退未出手（{why}）——请人工核对终端（pid={pid}）")
                    }
                    // 不可达组合（Confirmed/NavigationRefused 不发回退键→无 send_err）
                    // ——穷尽性防御臂，出现即说明内核被误改
                    (outcome, Some(e)) => {
                        log::warn!("E2 验证结论异常（{outcome:?}，{e}）——请人工核对终端（pid={pid}）");
                        result = Err(e);
                    }
                }
            }
            ApproveVerifyPlan::NavFirst(n) if result.is_ok() => {
                // 计划批准框（2026-10-04）：主键 = 导航（↓×k+Enter，从现场高亮位算步进）
                // → 验证窗内对话框未消失 → **数字回退**（CL-3：数字在计划框直接选中）。
                // 验证骨架与数字档同源（verify_primary_then_fallback 泛化形）。
                let (fallback_keys, send_err) = verify_primary_then_fallback(
                    || crate::inject::dialog::probe_screen_dialog(pid),
                    |key| injector.locate_and_send_key_spec(pid, key, &spec),
                    || {
                        std::thread::sleep(std::time::Duration::from_millis(
                            crate::inject::timing::POLL_STEP_MS,
                        ));
                    },
                    || {
                        std::thread::sleep(std::time::Duration::from_millis(
                            crate::inject::families::SUBMIT_DELAY_MS,
                        ));
                    },
                    crate::inject::timing::poll_rounds(
                        crate::inject::timing::DIGIT_VERIFY_POLL_TOTAL_MS,
                    ),
                    move |_opts| Ok(vec![n.to_string()]),
                );
                match (fallback_keys, send_err) {
                    (DigitVerifyOutcome::FellBack { keys }, Some(e)) => {
                        result = Err(e);
                        log::warn!(
                            "计划框数字回退中途发送失败（已发 {keys:?}）——请人工核对终端（pid={pid}）"
                        );
                    }
                    (DigitVerifyOutcome::Confirmed, None) => {
                        log::debug!("计划框导航生效（对话框已消失，pid={pid}）")
                    }
                    (DigitVerifyOutcome::FellBack { keys }, None) => {
                        log::info!("计划框导航未生效（对话框仍在），数字回退 {keys:?}（pid={pid}）")
                    }
                    (DigitVerifyOutcome::NavigationRefused(why), None) => {
                        log::warn!("计划框数字回退未出手（{why}）——请人工核对终端（pid={pid}）")
                    }
                    (outcome, Some(e)) => {
                        log::warn!("计划框验证结论异常（{outcome:?}，{e}）——请人工核对终端（pid={pid}）");
                        result = Err(e);
                    }
                }
            }
            // 首段投递已失败：不验证（前端按 failed 提示核对终端）
            _ => {}
        }
        Some(result)
    })
    .await;
    let sent = match attempt {
        Ok(Some(v)) => v,
        Ok(None) => {
            // in-flight 守卫忙（与 flush 循环/直发/插队共用）→ 让位，200 failed 提示
            // 重试（不双投；无投递发生故不写审计——忙让位同口径）
            return json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "failed",
                    "error": "RAPI_DELIVERY_BUSY: 投递进行中，请稍后重试"
                }),
            );
        }
        Err(e) => {
            log::error!("session-approve 投递任务异常: {e}");
            Err("RAPI_INTERNAL_TASK: 内部任务异常".to_string())
        }
    };
    // 审计 action 词表（W5 词表 send|queue|flush|jump|retract|approve|reject|fail|key|open；
    // open = Task 11 一键 resume（session-open 端点），Task 7 的预留标注已兑现）：
    // 判据单点见 [`approve_audit_action`]——成功臂与止血门拒绝臂共用（防两臂漂移）。
    let action = approve_audit_action(&option.id);
    match sent {
        Ok(()) => {
            endpoint_audit(
                &st,
                &device_id,
                &device_name,
                &tool,
                &sid,
                &option_id,
                action,
                "ok",
            );
            json_no_store(StatusCode::OK, serde_json::json!({ "status": "key_sent" }))
        }
        Err(e) => {
            endpoint_audit(
                &st,
                &device_id,
                &device_name,
                &tool,
                &sid,
                &option_id,
                action,
                &format!("failed:{e}"),
            );
            json_no_store(
                StatusCode::OK,
                serde_json::json!({ "status": "failed", "error": e }),
            )
        }
    }
}

// ==== 2026-10-04 计划批准卡：计划反馈通道（claude 计划批准框选项 3）====

/// POST /m/api/v1/session-plan-feedback 请求体（camelCase；字段全 default）
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPlanFeedbackReq {
    #[serde(default)]
    pub session_id: String,
    /// 动作：`type`（清空[有内容时]→打字→[submit]回车提交）| `clear`（退格清空）
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub text: String,
    /// type 动作是否尾随回车提交（true=Claude 留在计划模式开新一轮修改）
    #[serde(default)]
    pub submit: bool,
}

/// 计划反馈 composer 行的**内容长度**（纯函数；探测定案 2026-10-04 §S3/S4）：
/// 实屏形态 = composer 行夹在**最后两条**全分隔线（≥6 个 `─`）之间——
/// `[sep][❯ content][sep][footer]`。内容 = 首行剥提示符（`❯`/`›`/`>`）后的文本
/// + 区域内后续折行整行；末条分隔线之后无闭合线时回落取「最后一条分隔线之后」
///   的区域。返回总字符数（**封顶 500**——超长内容清空不保证，如实登记）。
///   找不到分隔线/提示符行 → `None`（形态不符，调用方拒发）。
fn composer_content_len(lines: &[String]) -> Option<usize> {
    const MAX_COMPOSER_CHARS: usize = 500;
    let is_sep = |l: &str| l.chars().count() >= 6 && l.chars().all(|c| c == '─');
    let prompt_at = |l: &str| {
        let t = l.trim_start();
        t.starts_with('❯') || t.starts_with('›') || t.starts_with('>')
    };
    let last_sep = lines.iter().rposition(|l| is_sep(l))?;
    // 区域起点：优先「倒数第二条分隔线之后」（content 夹在两线之间——实屏主形态）；
    // 倒数第二条不存在（屏上只有一条分隔线）→ 回落「最后一条分隔线之后」
    let region_start = lines[..last_sep]
        .iter()
        .rposition(|l| is_sep(l))
        .map(|prev| prev + 1)
        .unwrap_or(last_sep + 1);
    let read_region = |region: &[String]| -> Option<usize> {
        let first = region.first()?;
        if !prompt_at(first) {
            return None;
        }
        // 剥提示符字符 + 其后的**单个**分隔空格（composer 渲染恒为 `❯ 内容`——
        // 内容自带的额外前导空格保留，属退格计量范围）
        let stripped = first.trim_start().chars().skip(1).collect::<String>();
        let stripped = stripped.strip_prefix(' ').unwrap_or(&stripped);
        let mut total = stripped.chars().count();
        for l in &region[1..] {
            if is_sep(l) {
                break;
            }
            total += l.chars().count();
        }
        Some(total.min(MAX_COMPOSER_CHARS))
    };
    if region_start >= last_sep {
        // 回落形态：末分隔线之后没有闭合线——内容区到屏底为止
        return read_region(&lines[region_start..]);
    }
    read_region(&lines[region_start..last_sep])
}

/// 计划反馈终端缝（[`run_plan_feedback_stages`] 的可注入内核面）：读屏 / 批量退格 /
/// 文本通道（**不带提交回车**）/ 单发回车 / 步进等待。
pub(crate) trait PlanFeedbackTerminal {
    fn read(&mut self) -> Option<Vec<String>>;
    /// 批量退格 `count` 个字符（批量原语经 Injector trait 缝送达：Windows
    /// ConPTY 覆写 [`crate::inject::engine::Injector::locate_and_send_backspaces_spec`]，
    /// 其余平台默认报错——跨平台可编译，生产消费面仅 Windows）
    fn clear_chars(&mut self, count: usize) -> Result<(), String>;
    fn send_text(&mut self, text: &str) -> Result<(), String>;
    fn send_enter(&mut self) -> Result<(), String>;
    fn settle(&mut self);
}

/// 计划反馈编排内核（闭包注入可测，`verify_digit_then_fallback` 同款抽取理由）。
/// 序列（探测定案 2026-10-04）：
/// 1. **定位段**：屏读找 composer 行（3 拍轮询防重绘瞬间）——找不到 → **中止零按键**
///    （形态不符不出手，与问答阶段机同纪律）；
/// 2. **清空段**（内容非空时）：批量退格 ×内容长度；
/// 3. **文本段**（type 且 text 非空）：字符通道打字（草稿口径，不带回车）；
/// 4. **提交段**（type 且 submit）：回车提交——Claude 留在计划模式开新一轮
///    （探测定案 §S5 实锤）。
pub(crate) fn run_plan_feedback_stages<T: PlanFeedbackTerminal>(
    op: &PlanFeedbackOp,
    t: &mut T,
) -> Result<(), String> {
    let mut content_len: Option<usize> = None;
    for _ in 0..3 {
        if let Some(lines) = t.read() {
            content_len =
                Some(composer_content_len(&lines).ok_or_else(|| {
                    "未识别到终端输入行（形态不符）——已中止，未发任何键".to_string()
                })?);
            break;
        }
        t.settle();
    }
    let len = content_len.ok_or_else(|| "读不到终端屏——已中止，未发任何键".to_string())?;
    match op {
        PlanFeedbackOp::Clear => {
            if len > 0 {
                t.clear_chars(len)?;
                t.settle();
            }
            Ok(())
        }
        PlanFeedbackOp::Type { text, submit } => {
            // 打字前清空只在**有新文本**时做——空文本 + submit = 提交终端里已有的
            // 暂存内容（先清空就把它毁了，语义即错）
            if !text.is_empty() {
                if len > 0 {
                    t.clear_chars(len)?;
                    t.settle();
                }
                t.send_text(text)?;
                t.settle();
            }
            if *submit {
                if text.is_empty() && len == 0 {
                    return Err(
                        "RAPI_NOTHING_TO_SUBMIT: 没有可提交的内容（输入为空且终端行无暂存）"
                            .to_string(),
                    );
                }
                t.send_enter()?;
                t.settle();
            }
            Ok(())
        }
    }
}

/// 计划反馈动作（端点层解析产物）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PlanFeedbackOp {
    Clear,
    Type { text: String, submit: bool },
}

/// POST /m/api/v1/session-plan-feedback（2026-10-04 计划批准卡 T4c）：
/// claude 计划批准框选「Tell Claude what to change」后的打字/清空通道。前置 =
/// 审批卡反馈入口 start（即 `session-approve {optionId:"dialog:3"}`，探测定案
/// §S3：选 3 = 计划被拒回**空 composer**，plan 模式保持——本端点操作对象就是它）。
///
/// - 会话不存在 → 404 `no_session`；工具非 claude → 404 `no_mapping`（composer 行
///   形态与反馈锚均为 claude 专属）；
/// - 屏读不可用 / composer 形态不符 → 200 failed（**零按键**中止，带中文原因）；
/// - in-flight 守卫忙 → 200 failed 提示重试（同 session-approve 口径）；
/// - 审计：action="approve"，content=`plan-feedback:{动作}`（**正文不落审计**——
///   用户反馈内容与问答自由作答同纪律，只记字符数占位）。
pub async fn session_plan_feedback(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Json(req): Json<SessionPlanFeedbackReq>,
) -> Response {
    let sid = req.session_id.trim().to_string();

    let action = req.action.trim().to_string();
    if sid.is_empty() || action.is_empty() {
        return bad_request();
    }
    let Some((device_id, device_name)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    let (_policy_permit, _policy_session) = match legacy_policy_permit(&st, &sid).await {
        Ok(permit) => permit,
        Err(response) => return response,
    };
    // 动作解析（端点层判参，内核吃枚举）
    let op = match action.as_str() {
        "clear" => PlanFeedbackOp::Clear,
        "type" => PlanFeedbackOp::Type {
            text: req.text.clone(),
            submit: req.submit,
        },
        _ => return bad_request(),
    };
    if matches!(&op, PlanFeedbackOp::Type { text, submit: false } if text.trim().is_empty()) {
        return bad_request(); // 覆盖写入空文本无意义（前端已禁用，防御）
    }
    // 使用准入时固定的目标，不在组装旧操作时重新扫描。
    let lookup = match policy::spawn_blocking(_policy_permit.clone(), move || {
        let Some(session) = _policy_session else {
            return Err("no_session");
        };
        let tool = session.agent_type.tool_id().to_string();
        if tool != "claude" {
            return Err("no_mapping");
        }
        Ok(session)
    })
    .await
    {
        Ok(v) => v,
        Err(e) => {
            log::error!("session-plan-feedback 会话扫描任务异常: {e}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
    };
    let session = match lookup {
        Ok(v) => v,
        Err(code) => {
            let status = StatusCode::NOT_FOUND;
            return json_no_store(status, serde_json::json!({ "error": code }));
        }
    };
    let tool = session.agent_type.tool_id().to_string();
    let spec = crate::inject::families::family_for(&tool)
        .unwrap_or(crate::inject::families::FALLBACK_SPEC);
    let injector = st.injector.clone();
    let pid = session.pid;
    let fb_sid = sid.clone();
    // 审计段与闭包共用 op/st/tool——克隆拆分（闭包内 move，外层留审计用）
    let op_for_audit = op.clone();
    let closure_st = st.clone();
    let closure_tool = tool.clone();
    let attempt = policy::spawn_blocking(
        _policy_permit.clone(),
        move || -> Option<Result<(), String>> {
            // 守卫忙 → None 哨兵：让位不投递（同 session-approve）
            let _guard = crate::inject::queue::try_acquire_inflight(&fb_sid)?;
            let mut terminal = PlanFeedbackClosures {
                pid,
                spec: &spec,
                injector: &*injector,
                screen_probe: &closure_st.screen_probe,
                tool: &closure_tool,
            };
            Some(run_plan_feedback_stages(&op, &mut terminal))
        },
    )
    .await;
    let sent = match attempt {
        Ok(Some(v)) => v,
        Ok(None) => {
            return json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "failed",
                    "error": "RAPI_DELIVERY_BUSY: 投递进行中，请稍后重试"
                }),
            );
        }
        Err(e) => {
            log::error!("session-plan-feedback 投递任务异常: {e}");
            Err("RAPI_INTERNAL_TASK: 内部任务异常".to_string())
        }
    };
    let audit_content = match &op_for_audit {
        PlanFeedbackOp::Clear => "plan-feedback:clear".to_string(),
        PlanFeedbackOp::Type { text, .. } => {
            format!("plan-feedback:type <text:{} chars>", text.chars().count())
        }
    };
    match sent {
        Ok(()) => {
            endpoint_audit(
                &st,
                &device_id,
                &device_name,
                &tool,
                &sid,
                &audit_content,
                "approve",
                "ok",
            );
            json_no_store(StatusCode::OK, serde_json::json!({ "status": "done" }))
        }
        Err(e) => {
            endpoint_audit(
                &st,
                &device_id,
                &device_name,
                &tool,
                &sid,
                &audit_content,
                "approve",
                &format!("failed:{e}"),
            );
            json_no_store(
                StatusCode::OK,
                serde_json::json!({ "status": "failed", "error": e }),
            )
        }
    }
}

/// [`PlanFeedbackTerminal`] 的生产实现（闭包三件套 + 注入器 + 屏读缝装配）。
struct PlanFeedbackClosures<'a> {
    pid: u32,
    spec: &'a crate::inject::families::FamilySpec,
    injector: &'a dyn crate::inject::engine::Injector,
    screen_probe: &'a std::sync::Arc<crate::remote::server::ScreenProbeFn>,
    tool: &'a str,
}

impl PlanFeedbackTerminal for PlanFeedbackClosures<'_> {
    fn read(&mut self) -> Option<Vec<String>> {
        (self.screen_probe)(self.tool, self.pid)
    }
    fn clear_chars(&mut self, count: usize) -> Result<(), String> {
        self.injector
            .locate_and_send_backspaces_spec(self.pid, count, self.spec)
    }
    fn send_text(&mut self, text: &str) -> Result<(), String> {
        // 草稿口径（不带提交回车——回车只在 submit 段显式发）
        self.injector
            .locate_and_inject_spec(self.pid, text, self.spec)?;
        Ok(())
    }
    fn send_enter(&mut self) -> Result<(), String> {
        self.injector
            .locate_and_send_key_spec(self.pid, "enter", self.spec)
    }
    fn settle(&mut self) {
        std::thread::sleep(std::time::Duration::from_millis(
            crate::inject::families::SUBMIT_DELAY_MS,
        ));
    }
}

// ==== 历史会话区端点（spec 2026-09-20-mobile-archive-history §6.1）====

/// GET /sessions-archived 响应条目（camelCase）
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchivedSessionDto {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    pub agent_type: String,
    pub project_path: String,
    pub project_name: String,
    pub title: Option<String>,
    pub last_status: String,
    pub last_seen_at: String,
    /// 软归档活会话标记（体验批二）：true = 看板隐藏中的活会话（APP 形态），
    /// 详情页动作是「移回看板」而非「在桌面端打开」
    pub hidden_alive: bool,
}

/// GET /m/api/v1/sessions-archived?days=1|3|7：懒加载归档列表。
/// days 非法夹取 1；活板同 id 查期排除（不删行）；last_seen 降序；
/// projects = 结果集内 distinct 项目名按该项目最大 last_seen 降序（下拉选项源）。
/// 时间比较一律 parse_from_rfc3339 解析后比（不裸串比较）；畸形时间行防御性排除。
pub async fn sessions_archived(
    State(st): State<Arc<RemoteState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let days = match params.get("days").and_then(|s| s.parse::<i64>().ok()) {
        Some(3) => 3,
        Some(7) => 7,
        _ => 1,
    };
    let st2 = st.clone();
    let resp = tokio::task::spawn_blocking(move || {
        let cutoff = chrono::Utc::now() - chrono::Duration::days(days);
        let live = (st2.session_source)();
        let live_ids: HashSet<_> = live
            .sessions
            .iter()
            .map(|s| (s.id.as_str(), s.dsh_instance_id.as_deref()))
            .collect();
        let mut items: Vec<(chrono::DateTime<chrono::Utc>, ArchivedSessionDto)> = (st2
            .archive_source)(
        )
        .into_iter()
        .filter_map(|row| {
            if live_ids.contains(&(row.session_id.as_str(), row.dsh_instance_id.as_deref())) {
                return None;
            }
            let seen = chrono::DateTime::parse_from_rfc3339(&row.last_seen)
                .ok()?
                .with_timezone(&chrono::Utc);
            if seen < cutoff {
                return None;
            }
            Some((
                seen,
                ArchivedSessionDto {
                    session_id: row.session_id,
                    instance_id: row.dsh_instance_id,
                    agent_type: row.agent_type,
                    project_path: row.project_path,
                    project_name: row.project_name,
                    title: row.title,
                    last_status: row.last_status,
                    last_seen_at: row.last_seen,
                    hidden_alive: false,
                },
            ))
        })
        .collect();
        // 软归档活会话合成条目（体验批二）：看板隐藏集合 ∩ 活快照——会话还活着，
        // 历史页把它列出来（hiddenAlive 标记，详情页动作=移回看板），不列则手机上
        // 找不到任何入口找回它。畸形 last_activity_at 按当前时间兜底（排序占位）
        let hidden: std::collections::HashSet<String> =
            (st2.board_hidden_ids)().into_iter().collect();
        for s in &live.sessions {
            if !hidden.contains(&s.id) {
                continue;
            }
            let seen = chrono::DateTime::parse_from_rfc3339(&s.last_activity_at)
                .map(|t| t.with_timezone(&chrono::Utc))
                .unwrap_or_else(|_| chrono::Utc::now());
            items.push((
                seen,
                ArchivedSessionDto {
                    session_id: s.id.clone(),
                    instance_id: s.dsh_instance_id.clone(),
                    agent_type: s.agent_type.tool_id().to_string(),
                    project_path: s.project_path.clone(),
                    project_name: s.project_name.clone(),
                    title: s.title.clone(),
                    last_status: format!("{:?}", s.status).to_lowercase(),
                    last_seen_at: s.last_activity_at.clone(),
                    hidden_alive: true,
                },
            ));
        }
        // hiddenAlive 排最前（活会话优先处理），其余按 last_seen 降序
        items.sort_by_key(|(seen, dto)| (!dto.hidden_alive, std::cmp::Reverse(*seen)));
        // 项目聚合：distinct 项目名，按该项目条目最大 last_seen 降序
        let mut best: Vec<(String, chrono::DateTime<chrono::Utc>)> = Vec::new();
        for (seen, dto) in &items {
            match best.iter_mut().find(|(n, _)| *n == dto.project_name) {
                Some(e) => {
                    if e.1 < *seen {
                        e.1 = *seen;
                    }
                }
                None => best.push((dto.project_name.clone(), *seen)),
            }
        }
        best.sort_by_key(|b| std::cmp::Reverse(b.1));
        (
            items.into_iter().map(|(_, dto)| dto).collect::<Vec<_>>(),
            best.into_iter().map(|(n, _)| n).collect::<Vec<_>>(),
        )
    })
    .await;
    match resp {
        Ok((archived, projects)) => json_no_store(
            StatusCode::OK,
            serde_json::json!({ "archived": archived, "projects": projects }),
        ),
        Err(e) => {
            log::error!("sessions-archived 任务异常: {e}");
            json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            )
        }
    }
}

/// DELETE /m/api/v1/sessions-archived?session_id=…[&agent_type=…] 或 ?all=1：手动管理
/// （spec 裁决 8：只增不删+手动）。归档管理不写 write_audit（W5 词表为注入动作域）。
/// P3-1e：主键含 agent_type 后，`session_id` 单条删除必须可带 `agent_type` 做工具
/// 消歧（同 SID 同空实例键的多工具归档行共存时，裸 id 删除会一次抹掉各工具的行）。
/// P3 收官 Task 7b：裸 SID 删除改为**单事务** DAO（统计与删除同事务、按完整主键
/// 删除；SQLite 错误映射受控 500，绝不折成 `deleted: 0`）。
pub async fn sessions_archived_delete(
    State(st): State<Arc<RemoteState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let all = params.get("all").is_some_and(|v| v == "1");
    let sid = params
        .get("session_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if !all && sid.is_none() {
        return bad_request();
    }
    // 工具消歧参数：显式出现即校验——空串/未注册工具 → 400，绝不当作「未携带」
    // 而扩大删除面（?all=1 同拒绝，防非法值退化成清空全部）
    let agent_type = match params.get("agent_type") {
        None => None,
        Some(raw) => {
            let tool = raw.trim();
            if tool.is_empty() || !crate::adapter::TOOL_IDS.contains(&tool) {
                return bad_request();
            }
            Some(tool)
        }
    };
    // all=1 与显式工具参数同时出现 → 400：拒绝静默混用，不得静默忽略工具参数
    // （否则调用方以为只删某工具，实际清空全部）。
    if all && agent_type.is_some() {
        return bad_request();
    }
    let target: Option<String> = if all { None } else { sid };
    let deleted = match (target.as_deref(), params.get("instanceId")) {
        (Some(sid), Some(instance)) if !instance.is_empty() => st.store.with(|conn| {
            crate::database::dao::archive::delete_instance_archive_conn(conn, sid, instance)
        }),
        (_, Some(_)) => return bad_request(),
        (Some(sid), None) => match agent_type {
            // 工具级删除：只删该工具的空实例键归档行，返回删除数
            Some(tool) => st.store.with(|conn| {
                crate::database::dao::archive::delete_archive_conn(conn, Some(sid), Some(tool))
            }),
            // 裸 SID 删除（Task 7b）：统计 + 删除在同一 `BEGIN IMMEDIATE` 事务内
            // 完成——0 行 → deleted 0；1 行 → 按完整主键（session_id +
            // instance_key + agent_type）删除；>1 行 → 同 SID 跨工具共存，409
            // 要求携带 agent_type 消歧且一行未删。任何 SQLite 错误向上传播，
            // 映射受控 500（口径同 sessions-archived GET 的 `{"error":"internal"}`），
            // 绝不折成 `deleted: 0`。
            None => {
                let outcome = st.store.with(|conn| {
                    crate::database::dao::archive::delete_archived_by_bare_session_id_conn(
                        conn, sid,
                    )
                });
                match outcome {
                    Ok(crate::database::dao::archive::DeleteArchivedByBareSessionOutcome::Deleted(
                        n,
                    )) => n,
                    Ok(
                        crate::database::dao::archive::DeleteArchivedByBareSessionOutcome::Ambiguous(
                            _,
                        ),
                    ) => {
                        return json_no_store(
                            StatusCode::CONFLICT,
                            serde_json::json!({
                                "error": "session_ambiguous",
                                "reasonCode": "AGENT_TYPE_REQUIRED",
                                "reason": "multiple archived tools share this session_id; specify agent_type",
                            }),
                        );
                    }
                    Err(error) => {
                        log::error!("sessions-archived 裸 SID 删除事务失败: {error}");
                        return json_no_store(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            serde_json::json!({ "error": "internal" }),
                        );
                    }
                }
            }
        },
        (None, None) => (st.archive_delete)(None),
    };
    json_no_store(
        StatusCode::OK,
        serde_json::json!({ "ok": true, "deleted": deleted }),
    )
}

// ==== 看板关闭/软归档端点（2026-09-20 体验批二）====

/// {sessionId} 请求体（camelCase；close/hide/unhide 三端点共用）
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionActionReq {
    #[serde(default)]
    pub session_id: String,
    pub agent_type: Option<String>,
}

/// POST /session-close {sessionId}：CLI 会话硬杀（桌面 kill_session 同内核）。
/// pid 取自活快照——id 本机口径，不回显远端输入（resume.rs 安全口径同源）；
/// App 形态不支持杀（会话寄生宿主 APP 共进程）→ 软归档走 /session-hide。
/// 审计：会话命中即写 close（ok/failed，词表 +close——远程杀进程是敏感动作）；
/// 未命中不落账（无可 acting 对象，口径同「校验失败不落账」）。
pub async fn session_close(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Json(req): Json<SessionActionReq>,
) -> Response {
    let sid = req.session_id.trim().to_string();
    if sid.is_empty() {
        return bad_request();
    }
    let Some((device_id, device_name)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    let st2 = st.clone();
    let expected_tool = req.agent_type;
    let close_guard = st.opencode_native.legacy_lock(&sid).write_owned().await;
    let sid2 = sid.clone(); // 移动副本进闭包，原值保留给审计（session-open 同一写法）
                            // Err 携带 (工具串, 原因)：工具串供审计（活快照命中才有，no_session 为空串）
    let outcome: Result<(String, ()), (String, String)> = tokio::task::spawn_blocking(move || {
        // 动作路径（远程杀进程前定位 pid）：取新鲜快照，绝不按旧 pid 杀进程
        let _close_guard = close_guard;
        let snapshot = (st2.fresh_session_source)();
        let mut matching = snapshot.sessions.iter().filter(|s| {
            s.id == sid2
                && expected_tool
                    .as_deref()
                    .is_none_or(|tool| s.agent_type.tool_id() == tool)
        });
        let Some(s) = matching.next() else {
            return Err((String::new(), "no_session".to_string()));
        };
        let tool = s.agent_type.tool_id().to_string();
        // 裸 ID 不能为 Windows 多窗口操作选定目标。macOS 的按 PID 终止也不能原子核验进程代际。
        if (cfg!(windows) || cfg!(target_os = "macos"))
            && (s.agent_type == crate::session::AgentType::OpenCode
                || matching.any(|other| other.agent_type == crate::session::AgentType::OpenCode))
        {
            return Err(("opencode".into(), "OC_CLOSE_TARGET_UNVERIFIED".into()));
        }
        if matches!(s.form, crate::session::ProcessForm::App) {
            return Err((tool, "form_not_supported".to_string()));
        }
        match (st2.session_close)(s.pid) {
            Ok(()) => Ok((tool, ())),
            Err(e) => Err((tool, e)),
        }
    })
    .await
    .unwrap_or_else(|e| {
        log::error!("session-close 任务异常: {e}");
        Err((String::new(), "internal".to_string()))
    });
    let audit = |tool: &str, result: &str| {
        // 审计走 store 内的 DB 连接（record_conn）：与 session-open 同一落账通道，
        // 端点测试经 store.with(recent_conn) 可回读（全局 record() 会写真实 ~/.tuvis）
        st.store.with(|conn| {
            crate::database::dao::write_audit::record_conn(
                conn,
                chrono::Utc::now().timestamp_millis(),
                &device_id,
                &device_name,
                tool,
                &sid,
                "process",
                "close",
                "远程关闭终端进程",
                result,
            );
        });
    };
    match outcome {
        Ok((tool, ())) => {
            audit(&tool, "ok");
            json_no_store(StatusCode::OK, serde_json::json!({ "ok": true }))
        }
        Err((tool, reason)) => match reason.as_str() {
            "no_session" => json_no_store(
                StatusCode::NOT_FOUND,
                serde_json::json!({ "error": "no_session" }),
            ),
            "OC_CLOSE_TARGET_UNVERIFIED" => {
                audit(&tool, "failed");
                json_no_store(
                    StatusCode::CONFLICT,
                    serde_json::json!({"error": "OC_CLOSE_TARGET_UNVERIFIED"}),
                )
            }
            "form_not_supported" => {
                audit(&tool, "failed");
                json_no_store(
                    StatusCode::BAD_REQUEST,
                    serde_json::json!({ "error": "form_not_supported" }),
                )
            }
            other => {
                audit(&tool, "failed");
                log::error!("session-close 杀进程失败: {other}");
                json_no_store(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({ "error": "internal" }),
                )
            }
        },
    }
}

/// POST /session-hide {sessionId}：APP 形态软归档 =「叉」（看板隐藏，不杀进程、
/// 可逆）。**任意状态可归档**（叉不挑颜色；2026-09-20 修订：原绿态门 + 自动回归
/// 判据与 W4 持久未读冲突，归档 3s 内必被拉回，废弃）。与桌面端「叉」同源：
/// 触发 unread_mark_read（删未读池行 + 已读 tombstone），未读不再把卡片拉回；
/// 恢复唯一路径 = 历史页「移回看板」（/session-unhide）。CLI 会话走 /session-close。
pub async fn session_hide(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Json(req): Json<SessionActionReq>,
) -> Response {
    let sid = req.session_id.trim().to_string();
    if sid.is_empty() {
        return bad_request();
    }
    let Some(_) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    let st2 = st.clone();
    let outcome: Result<(), (String, String)> = tokio::task::spawn_blocking(move || {
        // 动作路径（软归档前确认 APP 会话在场）：取新鲜快照
        let Some(s) = (st2.fresh_session_source)()
            .sessions
            .into_iter()
            .find(|s| s.id == sid)
        else {
            return Err((String::new(), "no_session".to_string()));
        };
        if !matches!(s.form, crate::session::ProcessForm::App) {
            return Err((String::new(), "form_not_supported".to_string()));
        }
        let tool = s.agent_type.tool_id().to_string();
        // 与桌面端「叉」同源：删未读池行 + 已读 tombstone——未读是 24h 持久标记，
        // 不消费它会被看板过滤外的任何「未读即活动」逻辑反复拉回
        (st2.unread_mark_read)(&tool, &s.id, s.dsh_instance_id.as_deref());
        (st2.board_hidden_hide)(&s.id);
        // F5：写入完成后立即排 Action 重算，手机后续 REST/SSE 对账可读到隐藏状态。
        crate::adapter::scan_bus::request_scan(crate::adapter::scan_bus::ScanReason::Action);
        Ok(())
    })
    .await
    .unwrap_or_else(|e| {
        log::error!("session-hide 任务异常: {e}");
        Err((String::new(), "internal".to_string()))
    });
    match outcome {
        Ok(()) => json_no_store(StatusCode::OK, serde_json::json!({ "ok": true })),
        Err((_, reason)) => {
            let status = match reason.as_str() {
                "no_session" => StatusCode::NOT_FOUND,
                "form_not_supported" => StatusCode::BAD_REQUEST,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            json_no_store(status, serde_json::json!({ "error": reason }))
        }
    }
}

/// POST /session-unhide {sessionId}：解除软归档（移回看板）。幂等：不在隐藏集
/// 也返回 200（removed=0）；若会话已死，其归档行照常在历史页可见（语义无损）。
pub async fn session_unhide(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Json(req): Json<SessionActionReq>,
) -> Response {
    let sid = req.session_id.trim().to_string();
    if sid.is_empty() {
        return bad_request();
    }
    let Some(_) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    let st2 = st.clone();
    let removed = tokio::task::spawn_blocking(move || {
        let removed = (st2.board_hidden_unhide)(&sid);
        if removed > 0 {
            // 只在实际解除隐藏时重算；幂等 removed=0 不制造扫描。
            crate::adapter::scan_bus::request_scan(crate::adapter::scan_bus::ScanReason::Action);
        }
        removed
    })
    .await
    .unwrap_or(0);
    json_no_store(
        StatusCode::OK,
        serde_json::json!({ "ok": true, "removed": removed }),
    )
}

// ==== 批次乙 T8：问答端点（session-question / session-question/answer）====
// 契约（JSON camelCase；Json 响应带 no-store——门禁下私有写/读路径）：
//   GET  /session-question?session_id= → 200 {available, questions:[{header, question,
//        multiSelect, options:[{label, description}]}], source("mark"|"scan"|null)}
//        available 判定走**双通道**（实机取证 2026-09-21 探测档案：pending 的
//        tool_use 不落盘，问题 UI 弹出期间会话 JSONL 停在 user 消息，纯文件路径
//        实时不可达——任务书原识别路径「等待态 + last_message 为 AUQ 调用」不可用，
//        最小偏差双通道，主控裁决）：
//        - **通道 A（主，实时）**：hook 事件——PreToolUse∧AskUserQuestion 经 helper
//          问答通道落「问题等待标记」（question_wait_marks，tool_input 随标记落库）；
//          标记在场即 available（跳过状态判定，T4 审批标记同款一等信号口径），
//          载荷优先取标记 payload；
//        - **通道 B（兜底）**：无标记 / 标记无有效载荷 → 扫描会话消息尾部，取最后
//          一条 AskUserQuestion tool-call：其**之后不再有 tool-result** 才视为未答
//          可用（可行口径——「标记/状态已退」需要跨轮状态，端点单次快照内以
//          tool-result 在场为答完判据并注释；pending 未落盘场景通道 B 天然不可见，
//          不误触发）→ 解析 tool_args 出 questions。历史进入页面 / 钩子未信任安装
//          即此通道的价值面。
//        审批等待标记在场 → **恒不可用**（硬约束①：审批标记不得触发问答卡）。
//        questions.length>1：available=true 但前端按只读卡渲染（翻页键序未测——
//        探测档案「结论不超证据」），注入面由 answer 端点拒绝。
//   POST /session-question/answer body {sessionId, action:"select"|"toggle"|
//        "submit"|"cancel", index?} → 200 {"status":"key_sent"} | 200 failed{error}
//        （注入失败 / in-flight 忙让位，可重试回执）| 409 no_question（问答不在场，
//        含会话不在快照与审批标记隔离——统一不给存在性预言机）| 409
//        multi_questions（多问题只读，不出手）| 400 bad_request（缺参/域外 action/
//        select|toggle 缺 index）| 400 bad_index（序号越界 / submit 用在单选题）。
//        注入序列（探测定案，见 inject::question 模块注释）：select/toggle → 数字单键
//        （单选数字即提交**无回车无 Esc**；多选数字=切换勾选）；submit → down ×(n+1)
//        → enter → '1'（三段式——Enter 当提交是反直觉反例，实测抓获）；cancel → esc。
//        序列逐键走 `injector.locate_and_send_key_spec(pid, key, spec)`（族规格同
//        approve 端点 F2 口径）；全程持有 in-flight 守卫（复用 queue 的
//        try_acquire_inflight——防与 flush/直发/审批对同一会话双投）。
//        审计：action=answer（词表追加），content=动作摘要（select#2 / submit / …），
//        result=ok/failed:{e}；忙让位/校验失败不落审计（无投递发生，approve 同口径）。
// 锁纪律（M4）：DB 读取并入 store.with 短临界区；session_source 与 store.with 顺序
// 执行不嵌套（approve 端点同款）。

/// 通道 B 的消息尾部扫描窗口（条）：问答 tool-call 是回合尾部事件，40 条足够覆盖
/// 回答前的往返且远小于 read_recent_lines 的 512KB 预算
const QUESTION_SCAN_TAIL_LIMIT: usize = 40;

/// 该工具的问答键序是否未验（只读档，批次丙 T3）：未验工具的任何应答动作都拒绝，
/// 端点据此回 409 `tool_readonly`（前端渲染只读卡 + 引导终端作答），与参数错误
/// （400 bad_index）分诊开。判据单一事实源在 `inject::question::question_key_profile`
/// （claude/opencode/kimi/codex 四家均已实测升格；zcode/dsh/workbuddy/openclaw 未验）
fn question_profile_is_read_only(tool: &str) -> bool {
    crate::inject::question::question_key_profile(tool)
        == crate::inject::question::QuestionKeyProfile::ReadOnly
}

/// 问答扫描产物（可用时载荷）
struct QuestionScanHit {
    questions: Vec<crate::inject::question::Question>,
    /// "mark" = 通道 A（hook 标记载荷）；"scan" = 通道 B（会话消息兜底）
    source: &'static str,
}

/// 问答扫描内核（同步，spawn_blocking 内调用；返回 None = 问答不在场，不给存在性
/// 预言机之外的信息）。双通道 + 隔离的完整口径见上方端点契约注释。
fn question_scan_sync(
    st: &Arc<RemoteState>,
    session_id: &str,
    session: Option<crate::session::Session>,
) -> Option<(crate::session::Session, QuestionScanHit)> {
    let session = session?;
    let tool = session.agent_type.tool_id().to_string();
    // 硬约束①：审批等待标记在场 → 问答卡不可用（审批会话的键位面只有审批端点承载）
    let approval_marked = st
        .store
        .with(|conn| crate::database::dao::approval_wait::has(conn, &tool, session_id));
    if approval_marked {
        return None;
    }
    // ===== 丁T2 扩面：kimi 的审批/问答互斥（无标记分支）=====
    //
    // 缺口（批次丙的隔离规则只覆盖标记面）：kimi 的审批**未必落标记**——`~/.tuvis/tuvis.db`
    // 的 `approval_wait_marks` 至今只有 claude 一行，因为 kimi 的 helper 部署/进程在场
    // 都是前提（B2 勘察结论）。而 kimi 的计划审批在 wire 里是**一等结构化事件**
    // （`interaction.request(kind=approval)`，丁T2 已映射为消息流的 plan 卡）——
    // 它的在场必须与标记同效地压掉问答卡，否则会出现「同一屏既出审批选项又出问答选项」
    // 的双卡错位（裁9 的安全面）。
    //
    // 判据：与审批端点**同一族**的纯函数，但**用更严的那一档**
    // （[`plan_pending_strict_tail_index`]，丁T2 复评 F3-5）——见该函数的文档：
    // 问答卡的压制方向是**可用性受损**，误报代价高于审批侧，故只认「正文卡（kind="plan"）
    // 在场」或「kimi 的 approval 事件源」，**不认孤立的 plan-file 卡**。
    // 只在 kimi 上启用（问题 3 的实际形态）；codex 留待有实证再扩。
    if tool == "kimi" {
        // 与审批端点同样的读页代价（一页 40 条）；失败 = 无判据 = 不拦（fail-open 到
        // 既有行为，不改问答端点的可达性——读失败时问答端点本来也拉不到通道 B 数据）
        let page = (st.message_source)(&tool, session_id, QUESTION_SCAN_TAIL_LIMIT).ok();
        if let Some(page) = page.as_ref() {
            if plan_pending_strict_tail_index(&page.messages).is_some() {
                log::debug!(
                    "问答端点：kimi 尾部存在计划待确认预期态（严判据）→ 问答卡不可用（审批优先）"
                );
                return None;
            }
        }
    }
    // 通道 A（主）：hook 问题标记——载荷优先取标记 payload（30s TTL 事件文件已被
    // 覆盖写，payload 是标记写入时刻的定格，读它免竞态）
    if st
        .store
        .with(|conn| crate::database::dao::question_wait::has(conn, &tool, session_id))
    {
        let payload = st
            .store
            .with(|conn| crate::database::dao::question_wait::payload_of(conn, &tool, session_id));
        if let Some(qs) = payload
            .as_deref()
            .and_then(crate::inject::question::parse_questions)
        {
            return Some((
                session,
                QuestionScanHit {
                    questions: qs,
                    source: "mark",
                },
            ));
        }
        // 标记在场但 payload 缺失/不可解析（helper 旧版 / 64KB 截断丢弃）→ 落通道 B
    }
    // 通道 B（兜底）：会话消息尾部找最后一条**问答形态** tool-call，且其后无结果。
    //
    // **判据从工具名改为 args 形态（批次丙 T3）**：原实现按
    // `tool_name == "AskUserQuestion"` 精确匹配——claude 独有。实测（2026-09-21
    // 问卷交互跨工具矩阵 research/refs/phase2-消息注入/2026-09-20-问卷交互跨工具
    // 矩阵.md）：codex 的 `request_user_input`、opencode 的 `question` **工具名不同
    // 但 args 形态相同**——顶层 `questions[]` 且元素含 question+options[]
    //（codex rollout：function_call.arguments 字符串，09:30:45 pending 即落盘；
    // opencode SQLite part：state.input 同形）。故判据 = 「args 可被
    // `parse_questions` 解析」，工具名只作日志线索（形态判据天然接住三家，也接住
    // claude 未来的改名）。
    //
    // 风险边界（如实申报）：形态判据**只看结构**——任何工具若恰好也带
    // `{"questions":[{question,options[]}]}` 形状的入参都会被判为问答。这是刻意的
    // 取舍：① 该形态在本机四家矩阵里是问答工具独有的（无已知碰撞）；② 误判后果
    // 是「出一张只读问答卡」，而漏判后果是「JSON 裸奔、用户无法远程作答」——前者
    // 轻于后者。若后续出现碰撞，收窄点在 `parse_questions` 的结构要求上。
    //
    // 丁T1 复评 F-2：判定抽为 [`pending_question_tail_index`]（审批端点**复用同一
    // 判据**做硬约束①的「无标记通道工具」分支——见
    // [`tool_lacks_question_mark_channel`]；claude 有标记通道，不叠加本判据）
    let page = (st.message_source)(&tool, session_id, QUESTION_SCAN_TAIL_LIMIT).ok()?;
    let last = pending_question_tail_index(&page.messages)?;
    // 形态判据（工具名只作日志线索——codex/openclaw 等改名不影响接住）
    log::debug!(
        "问答通道 B 形态命中: tool={:?}（工具名不参与判据）",
        page.messages[last].tool_name
    );
    let qs = crate::inject::question::parse_questions(page.messages[last].tool_args.as_deref()?)?;
    Some((
        session,
        QuestionScanHit {
            questions: qs,
            source: "scan",
        },
    ))
}

/// 会话消息尾部「**待决问答**」判定（丁T1 复评 F-2 抽出的可复用纯函数）：
/// 返回最后一条问答形态 tool-call 的下标——其 args 可被
/// `crate::inject::question::parse_questions` 解析（形态判据，工具名不参与），
/// **且其后无任何 tool-result**（已答判据）；两个条件任一不满足 → None。
///
/// 抽出的动机：硬约束①「问答在场 → 审批不可用」原先只查 hook 问题标记
/// （`question_wait::has`），而 **codex / opencode 没有钩子通道**——标记永不落库，
/// 这两家的问答在场只能靠本函数识别（同一份消息尾部扫描）。问答端点与审批端点
/// 共用本函数 = 两处口径永不漂移（F-2 的核心诉求）。
///
/// 答完判据（可行口径，注释申报）：tool-call 之后**任何** tool-result 在场即视为
/// 已答（AUQ 的 tool_result 无论正常作答/自由文本/Esc 拒绝都会落盘——探测档案 §3
/// 三形态；对应消息粒度比对需回读会话全文，快照尾部窗口内「其后无任何 tool-result」
/// 是保守充分的替代口径）。其后无 tool-result + tool-call 已落盘 = 未答在场
///（pending 不落盘的场景通道 B 天然不可见，不误触发——空闲态注入风险由双通道
/// 的在场判定收敛，残余风险见探测档案 K11 讨论）。
///
/// 代价：调用方需先取一次消息页（`message_source`）——审批端点把它与
/// `plan_from_page` 合并为同一次读（见 `approve_options_scan`）。
pub(crate) fn pending_question_tail_index(
    msgs: &[crate::remote::content::SessionMessage],
) -> Option<usize> {
    let last = msgs.iter().rposition(|m| {
        m.kind == "tool-call"
            && m.tool_args
                .as_deref()
                .is_some_and(|a| crate::inject::question::parse_questions(a).is_some())
    })?;
    if msgs[last + 1..].iter().any(|m| m.kind == "tool-result") {
        return None;
    }
    Some(last)
}

/// 该工具是否**没有**问答 hook 标记通道——即「问答在场」只能靠消息尾部形态识别。
/// 审批端点用本函数把丁T1 新增的尾部判据门**按工具收窄**（复评 F2-2）。
///
/// **为什么必须收窄（评审 Important-2 根因）**：未收窄前该门对所有工具生效，而
/// claude 本来就有标记通道（`adapter::apply_hook_event_to_session` 对
/// PreToolUse/PermissionRequest/Notification ∧ tool_name==AskUserQuestion 写
/// `question_wait_marks`；端点更早的 `question_marked` 检查已承担硬约束①）。
/// 给 claude 再叠一道尾部判据不仅冗余，还有**明确的假阳性面**：claude 存在
/// 「AUQ 被纯文本打断、`tool_result` 永不落盘」的真实形态（评审在真实库找到
/// `0c41365d-…`：line 38 纯文本作答、line 30 的 AUQ 永无 result）——此时尾部判据
/// 会把早已不在场的 AUQ 当成「待决」，其后的真审批会被静默压成
/// `available=false, reason=null`（前端自隐：用户既看不到按钮也看不到提示）。
/// 故 **claude 排除**（它走既有 `question_marked` 隔离路径）。
///
/// **判定依据（本机核实，逐条给证据）**——判据是「有无**问答标记**通道」，注意
/// 与「有无 hooks」不是同一问题：codex/kimi 都有 hooks，但都没有「问答」这个语义
/// 的钩子事件。写标记的唯一入口是 `adapter::is_question_entry_event`，其
/// **工具名判据恒等于 `AskUserQuestion`**（claude 的官方工具名，常量
/// `hook_listener::ASK_USER_QUESTION_TOOL`）：
/// - **codex → 纳入**：问答工具名是 `request_user_input` ≠ `AskUserQuestion`，
///   判据恒 false。本机 `~/.tuvis/events/` 实证：82 个事件文件中唯一带
///   `tool_name=request_user_input` 的那条是 `PreToolUse`（codex 注册面），
///   走通用分支，不产 `QuestionEntry`。
/// - **opencode → 纳入**：`hook_supported()` 恒 false（无 hooks）。
/// - **kimi → 纳入**：kimi 确有 hooks（`hook_events()` = PermissionRequest /
///   PermissionResult），payload 也**确实**携带 `tool_name`（本机 `~/.tuvis/events/`
///   5 条 kimi 形态事件实测：`tool_name ∈ {Write, ExitPlanMode}`，另有一条空串）——
///   但 kimi 的 `[[hooks]]` 注册面**只有这两个事件**，而写问题标记要求事件名 ∈
///   {PreToolUse, PermissionRequest, Notification} **且** tool_name ==
///   `AskUserQuestion`。kimi 的问答工具在 wire 里**恰好就叫 `AskUserQuestion`**
///   （本机 544 个 wire.jsonl 全库扫描：`tool.call.name == "AskUserQuestion"` **39 次**，
///   且 39/39 都有配对 `tool.result`），理论上 PermissionRequest(AUQ) 能命中判据——
///   但**本机 `question_wait_marks` 表为空**（0 行，`tuvis.db` 实证），即从未落过 kimi
///   问题标记。原因是 PermissionRequest 的实际语义边界：kimi 的 `AskUserQuestion`
///   是**会话内交互工具（interaction.request）而非权限工具**——本机 wire 全库
///   39 次 AUQ 都未被 PermissionRequest 事件覆盖（kimi 的事件只覆盖
///   Write/ExitPlanMode 这类需权限的工具）。
///   故 kimi 的问答在场**同样只能靠尾部形态识别** → 纳入。
///   **保守取向**：即便将来 kimi 对 AUQ 也发 PermissionRequest（标记通道打通），
///   纳入本门只是多一道冗余判据（`question_marked` 已经在更前面拦下），
///   而漏纳会留下「问答在场时审批误出」的安全缺口——两害相权取纳入。
/// - 其余工具（workbuddy / zcode / dsh / openclaw）无 hook 问答通道 → 纳入
///   （它们的问答形态即使未来出现，也同样只能走尾部识别）。
fn tool_lacks_question_mark_channel(tool: &str) -> bool {
    tool != "claude"
}

/// GET /m/api/v1/session-question?session_id=（T8 问答卡数据源）：扫描在
/// spawn_blocking（会话扫描/消息读取均为同步阻塞调用）。不可用（无会话/审批标记
/// 隔离/双通道均未命中）→ available=false + questions 空（前端卡自隐，approve 同构）
pub async fn session_question(
    State(st): State<Arc<RemoteState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(sid) = params
        .get("session_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return bad_request();
    };
    let (_policy_permit, _policy_session) = match legacy_policy_permit(&st, &sid).await {
        Ok(permit) => permit,
        Err(response) => return response,
    };

    let probe_st = st.clone();
    let scan = match policy::spawn_blocking(_policy_permit.clone(), move || {
        question_scan_sync(&probe_st, &sid, _policy_session)
    })
    .await
    {
        Ok(v) => v,
        Err(e) => {
            log::error!("session-question 会话扫描任务异常: {e}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
    };
    let (questions, source, tool_id, session_pid) = match scan {
        Some((session, hit)) => (
            hit.questions,
            hit.source,
            session.agent_type.tool_id().to_string(),
            Some(session.pid),
        ),
        None => (Vec::new(), "", String::new(), None),
    };
    // T3：工具键序档（前端据此决定渲染可作答按钮还是只读卡）——
    // `answerable=false` 时前端渲染只读卡 + 引导终端作答（zcode/dsh 等未实测工具；
    // codex 已于 2026-09-21 实机补测升格为可作答）
    let answerable = !tool_id.is_empty() && !question_profile_is_read_only(&tool_id);
    // **丁T5 §2.4**：自由作答（卡内输入框）的支持面——claude/kimi/opencode 逐批定案，
    // codex 于 2026-10-10 复活（0.162.1 复验四取样全通；0.160.0 期间的停用解除）。
    // 前端据此决定「渲染输入框 + 作为回答发送」还是「渲染引导文案去终端」
    // （§2.8 降级：序列未定案的工具**不假装能发**）。
    // 独立于 `answerable` 的理由：**点选**与**自由作答**是不同的能力面，
    // 不能用一个布尔表示。
    let free_text_supported = crate::inject::question::free_text_supported(&tool_id);
    // **批次戊 E4-E6 + 2026-09-24**：多题交互能力（kimi K-5 / codex Tab 备注 /
    // opencode tab 切页 / claude Next+回车切题——用户实机取证 2.1.278）。
    let multi_question = matches!(tool_id.as_str(), "kimi" | "codex" | "opencode" | "claude");
    // **切换题目**（2026-09-23 错位修复 + 2026-09-24 claude 接入）：多题卡多选题的
    // 显式切页动作——opencode（tab=前向切页，戊探A ①定案）与 claude（走位到尾部
    // 推进行 `Next` + 回车 + 读屏分类，阶段机 run_advance_stages）。kimi/codex 的
    // 多题切页键未验 → 旗标 false，前端对这两家的多选题渲染「请到终端切题」引导。
    // 单题卡无页可切，恒 false。
    // kimi 加入（2026-10-06，2.1.1 活体定案 `→`/`←` 切题 + Review 返回修改）。
    // codex 加入（2026-10-09，0.160.0 底料定案 h/l 切题 + 环形——h/l 双向环形，
    // navBoth 同步点亮）
    let advance =
        matches!(tool_id.as_str(), "opencode" | "claude" | "kimi" | "codex") && questions.len() > 1;
    // **←/→ 双向导航 + 多选自由作答**（2026-10-02/03，用户裁决 ←/→ 通用对应上一题/
    // 下一题）：仅 claude 的 ←/→ 键序已活体取证（含 Review 导航环）。opencode 的切页
    // 是 tab **前向**（会回绕），prev 语义不成立——前端据本旗标分流：navBoth=true
    // 渲染 ◀/▶ 双钮（多题卡）+ 多选卡自由作答输入框（单题/多题皆可——内联编辑
    // 编排与题数无关），false 时维持旧单钮（opencode tab，行为零变化）。
    // codex 加入（2026-10-09，0.160.0 底料定案）：h/l 双向环形——切题无方向限制
    // （CodexAdvance 阶段机 h/l 两键皆可出），prev/next 语义均成立；单题卡
    // advance=false 无切题面（乘在 questions.len() > 1 的既有门上）
    let nav_both = tool_id == "claude" || tool_id == "codex";
    // **屏读快照**（2026-10-03 卡面状态权威源）：终端当前停在题屏 → 回传勾选态/
    // 自由作答/题干（前端对位到载荷题并纠偏 mqIndex/状态）；停在 Review 确认屏 →
    // {review:true}（前端直接进确认卡）。工具面（2026-10-05 推广批 F3/F6）：按
    // **取证状态**开放——claude（全链标杆）/ opencode（题页锚 `enter toggle` 方言
    // 解析）必有；kimi 2026-10-05 屏读标准补齐批 4 加入；codex 加入（2026-10-09，
    // 0.160.0 活体取证——题号头 + footer 锚配对解析，题号直读对位）。屏读失败/
    // 非题屏 → null（前端维持本地状态）。
    let screen_snapshot = match session_pid {
        Some(pid) if !questions.is_empty() => {
            let snapshot_supported =
                matches!(tool_id.as_str(), "claude" | "opencode" | "kimi" | "codex");
            if !snapshot_supported {
                None
            } else {
                let st2 = st.clone();
                let tool2 = tool_id.clone();
                policy::spawn_blocking(_policy_permit.clone(), move || {
                    (st2.screen_probe)(&tool2, pid).and_then(|lines| {
                        // opencode 方言解析（题页锚 `enter toggle`；Confirm 页 → review）
                        if tool2 == "opencode" {
                            // **闸门 2「证据自带失败」**（2026-10-06）：单选页同步断链
                            // 排障——GET 屏读链路每一步自报结果（读不行/解析不行/
                            // 解析命中），未知形态第一次出现就自带证据，不再靠猜。
                            // GET 只在挂载/跃迁触发，INFO 量级安全。
                            if crate::inject::question::opencode_confirm_present(&lines) {
                                log::info!(
                                    "[question-screen] GET pid={pid} rows={} → Review 页",
                                    lines.len()
                                );
                                return Some(serde_json::json!({ "review": true }));
                            }
                            let snap = crate::inject::question_screen_oc::
                                opencode_question_screen_snapshot(&lines);
                            match &snap {
                                Some(s) => log::info!(
                                    "[question-screen] GET pid={pid} rows={} → 快照命中: \
                                     heading={}字 checked={}项 free_text={}",
                                    lines.len(),
                                    s.heading.chars().count(),
                                    s.checked.len(),
                                    match &s.free_text {
                                        Some(t) =>
                                            format!("{}字", t.chars().count()),
                                        None => "无".to_string(),
                                    }
                                ),
                                None => {
                                    let head = lines
                                        .iter()
                                        .find(|l| !l.trim().is_empty())
                                        .map(|l| l.chars().take(40).collect::<String>())
                                        .unwrap_or_default();
                                    let tail = lines
                                        .iter()
                                        .rev()
                                        .find(|l| !l.trim().is_empty())
                                        .map(|l| l.chars().take(40).collect::<String>())
                                        .unwrap_or_default();
                                    log::info!(
                                        "[question-screen] GET pid={pid} rows={} → 解析失败\
                                         （多选锚/单选结构判据均未命中）head={head:?} tail={tail:?}",
                                        lines.len()
                                    );
                                }
                            }
                            return snap.map(|s| snapshot_to_json(&s));
                        }
                        // kimi 多选页（探测批 K 形态：勾选标记 + Other 行 + footer
                        // `tab switch`）——快照同步勾选态与 Other 残留（2026-10-05
                        // 屏读标准补齐批 4）；单选页形态未取证 → 解析 None 保守降级
                        if tool2 == "kimi" {
                            // **Review/Submit 汇总页优先判定**（2026-10-07 用户实录：
                            // 全部答完 TUI 停在 Review 页——无 `? ` 题干行/勾选框，
                            // 快照解析退化 → 前端刷新永远回第 1 题）。命中回
                            // `{"review": true}`（与 opencode Confirm 页同形态，
                            // 前端已消费该字段切确认卡）
                            if crate::inject::question::kimi_review_present(&lines) {
                                // **逐题摘要**（2026-10-07 确认卡权威源切换）：
                                // Q/→ 行解析，摘要以终端 Review 页为准
                                let summary = crate::inject::question_screen_oc::
                                    kimi_review_summary(&lines);
                                log::info!(
                                    "[question-screen] GET pid={pid} rows={} → kimi Review 页（{} 题）",
                                    lines.len(),
                                    summary.as_ref().map(|v| v.len()).unwrap_or(0)
                                );
                                let summary_json: Vec<serde_json::Value> = summary
                                    .unwrap_or_default()
                                    .into_iter()
                                    .map(|(q, a)| serde_json::json!({ "q": q, "a": a }))
                                    .collect();
                                return Some(serde_json::json!({
                                    "review": true,
                                    "summary": summary_json,
                                }));
                            }
                            return crate::inject::question_screen_oc::kimi_question_screen_snapshot(
                                &lines,
                            )
                            .map(|snap| snapshot_to_json(&snap));
                        }
                        // codex 问答面板（2026-10-09，0.160.0 活体取证）：题号头+
                        // footer 锚配对解析——题号直读对位（不依赖题干匹配）。
                        // 解析 None → null（前端维持本地状态，保守降级同口径）。
                        // **2026-10-10 用户指令改轮询**：100ms/拍、总窗 10 拍——首拍
                        // 用本次读屏，未解析出面板则重读（重绘竞态窗）；解析成功即
                        // 止，同帧取 notes 行文本附 `noteText`（「note 位置但凡有
                        // 输入，一定要显示在远端页面上」）。
                        if tool2 == "codex" {
                            let mut first = Some(lines);
                            for beat in 0..10usize {
                                let lines = match first.take() {
                                    Some(l) => l,
                                    None => {
                                        std::thread::sleep(std::time::Duration::from_millis(
                                            crate::inject::timing::POLL_STEP_MS,
                                        ));
                                        match (st2.screen_probe)(&tool2, pid) {
                                            Some(l) => l,
                                            None => continue,
                                        }
                                    }
                                };
                                let Some(s) = crate::inject::question_screen_oc::
                                    codex_question_screen_snapshot(&lines)
                                else {
                                    continue; // 未解析出面板——下一拍重读
                                };
                                // 闸门②日志自报（照 opencode 分支的 [question-screen] 模式）
                                log::info!(
                                    "[question-screen] GET pid={pid} rows={} → codex 面板 Q{}/{} 未答={} 焦点={:?}（第 {} 拍命中）",
                                    lines.len(), s.question_idx + 1, s.question_total, s.unanswered, s.focused, beat + 1
                                );
                                let mut v = serde_json::to_value(&s).unwrap_or_default();
                                if let Some(obj) = v.as_object_mut() {
                                    obj.insert(
                                        "noteText".to_string(),
                                        serde_json::json!(crate::inject::question_screen_oc::
                                            codex_notes_row_text(&lines)),
                                    );
                                }
                                return Some(v);
                            }
                            log::info!(
                                "[question-screen] GET pid={pid} → codex 面板 10 拍未解析出（题号头/footer 锚不成立）"
                            );
                            return None;
                        }
                        if let Some(snap) = crate::inject::question::question_screen_snapshot(&lines) {
                            return Some(snapshot_to_json(&snap));
                        }
                        matches!(
                            crate::inject::question::probe_review_screen(&lines),
                            crate::inject::question::ScreenStep::Ready(_)
                        )
                        .then(|| serde_json::json!({ "review": true }))
                    })
                })
                .await
                .ok() // JoinError
                .and_then(|inner| inner) // 屏读/解析失败 → None（前端维持本地状态）
            }
        }
        _ => None,
    };
    json_no_store(
        StatusCode::OK,
        serde_json::json!({
            "available": !questions.is_empty(),
            "answerable": answerable,
            // 前端契约：`freeText` 缺省按 false 处理（旧后端不识别则走降级文案）
            "freeText": free_text_supported,
            // E4-E6：多题交互旗标（缺省按 false → 只读卡）
            "multiQuestion": multi_question,
            // 切换题目能力旗标（缺省按 false → 不渲染切换钮，旧后端前向兼容）
            "advance": advance,
            // ←/→ 双向导航旗标（2026-10-02；缺省 false → 前端维持旧单钮，旧后端前向兼容）
            "navBoth": nav_both,
            // **多选卡自由作答**旗标（缺省 false → 旧后端前向兼容）。claude 此前经
            // navBoth 间接点亮，本旗标为显式能力位（前端判 `navBoth ∨ multiFreeText`，
            // 两旗任一即可）。**codex 不点亮（2026-10-10 复活批口径）**：notes 链
            // 单题卡已复活（freeText 旗标），但多题 notes 归属未在 0.162.1 复采
            // （复验档案 §4 留白）——多题面维持关闭，多题流端点侧形态门同口径拒绝；
            // **2026-10-06 kimi 点亮**（用户指令：多题
            // 卡要有文字填写行——Other 输入格 + 发送 + 覆盖写入/清空按钮组。键序
            // 走 KimiFreeText 阶段机：Other 行编号**按屏自适应**——单选子题 Other
            // 有编号 → 全链通；多选 Other 无编号 → 第 1 段如实中止引导终端，
            // 「未验不出手」由阶段机本身把守而非旗标一刀切）
            "multiFreeText": matches!(tool_id.as_str(), "claude" | "opencode" | "kimi"),
            // **覆盖写入/清空能力位**（2026-10-05 深夜）：这两个按钮的键序语义须逐
            // 工具实机取证才可出手——opencode 已取证（enter 探针走位 + 退格清空闭环，
            // 本机自建会话活体验证）→ false（前端不渲染覆盖写入/清空按钮——「未取证
            // 不出手」）。缺省 false（旧后端前向兼容）
            // 覆盖写入/清空能力位（2026-10-06 扩 opencode=多选回删语义
            // （1754 行）；kimi 加入（2026-10-06，2.1.1 定案 K7 重进带旧文本 +
            // 退格可清；清空面因「空回车 no-op」定案如实前置拒——前端收到失败
            // 回执引导终端操作）。
            // **codex 覆盖/清空（2026-10-10 复验定案）**：notes 链已复活（单题卡
            // freeText 旗标），覆盖键序 = 双 tab（清+退 → 重开 → 屏读确认，复验 N3），
            // 经 freeText 请求的 overwrite 参数可达；本按钮组旗标仍不给 codex——
            // 覆盖写入/清空按钮组挂在多题自由作答行（multiFreeText 面），codex 多题
            // notes 未复采、该面维持关闭（留白见复验档案 §4）
            // **claude 2026-10-10 用户裁决点亮**：claude 多选的覆盖/清空键序早在
            // 2026-10-03 批已实机定案（空文本+overwrite=清空模式〔右移行尾→退格
            // 清空→核验占位恢复〕；overwrite=退格清旧再打新字，编排
            // run_multi_select_free_text_stages 原生支持）——旗标初值（方言表批）
            // 漏了 claude，多选卡已写入态只能只读+到终端改（用户实测撞形，PR #98
            // 时代即如此，非回归）。点亮后多选卡已写入态出「编辑/覆盖写入/清空」。
            "freeTextOverwrite": matches!(tool_id.as_str(), "claude" | "opencode" | "kimi"),
            // **屏读快照**（2026-10-03 卡面状态权威源）：题屏 {heading,checked,freeText}
            // 或确认屏 {review:true}；null = 屏读不可用/非题屏（前端维持本地状态）
            "screen": screen_snapshot,
            "questions": questions
                .iter()
                .map(|q| serde_json::json!({
                    "header": q.header,
                    "question": q.question,
                    "multiSelect": q.multi_select,
                    "options": q
                        .options
                        .iter()
                        .map(|o| serde_json::json!({
                            "label": o.label,
                            "description": o.description,
                        }))
                        .collect::<Vec<_>>(),
                }))
                .collect::<Vec<_>>(),
            // 识别通道（诊断用；不可用时 null）
            "source": if source.is_empty() {
                serde_json::Value::Null
            } else {
                serde_json::json!(source)
            },
        }),
    )
}

/// POST /m/api/v1/session-question/answer 请求体（camelCase；字段全 default——缺参
/// 不触发 axum 提取器 422，由 handler 统一按契约给 400 bad_request）
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionQuestionAnswerReq {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub action: String,
    /// 选项序号（0 起 wire 口径；UI 编号从 1 起，前端换算）。select/toggle 必填
    #[serde(default)]
    pub index: Option<usize>,
    /// 自由作答文本（丁T5 §2.4 入口 1；仅 action="freeText" 消费，其余动作忽略）。
    /// 走 `inject::normalize::normalize_newlines` 归一（注入通道唯一出口的安全面）
    /// 后再进阶段机——**不带** `[mobile]` 签名（签名语义是「一条新消息」，作答文本
    /// 不是消息，加签名会污染答案）。
    #[serde(default)]
    pub text: Option<String>,
    /// **题目序号**（批次戊 E4-E6 多题交互：0 起，缺省 0）——多题卡逐题作答时
    /// 指定 select/toggle 作用在哪一题的选项表上。单题卡缺省即第 0 题（旧客户端
    /// 零破坏）；越界 → 400 bad_index。
    #[serde(default)]
    pub question_index: Option<usize>,
    /// **切题方向**（2026-10-02 ←/→ 双向导航；仅 action="advance" 消费）：`"prev"`
    /// = 模拟 `←` 上一题（Review 屏上退回上一题修改），`"next"` = 模拟 `→` 下一题
    /// （末题直达 Review）。缺省 `"next"`（旧客户端零破坏）；非法值 → 400。
    #[serde(default)]
    pub direction: Option<String>,
    /// **覆盖写入**（2026-10-02 多选自由作答编辑；仅 action="freeText" 消费）：
    /// true = 该行已有内容时先退格清空再打新字（「编辑」按钮的覆盖语义）；
    /// 缺省 false = 已有内容即中止（防误触，旧客户端零破坏）。
    #[serde(default)]
    pub overwrite: Option<bool>,
}

/// 问答阶段机的**阶段名**（回执里回报「走到哪一段停住」，前端据此显示进度/中止原因）。
/// 取值是 `inject::question` 编排各段的**稳定标识**（与中止文案里的段名同源）。
pub const QUESTION_STAGE_SUBMIT_ROW: &str = "submit-row";
/// 见 [`QUESTION_STAGE_SUBMIT_ROW`]
pub const QUESTION_STAGE_REVIEW: &str = "review";
/// 见 [`QUESTION_STAGE_SUBMIT_ROW`]
pub const QUESTION_STAGE_CONFIRM: &str = "confirm";
/// 见 [`QUESTION_STAGE_SUBMIT_ROW`]
pub const QUESTION_STAGE_RECEIPT: &str = "receipt";
/// 见 [`QUESTION_STAGE_SUBMIT_ROW`]
pub const QUESTION_STAGE_FREE_ROW: &str = "free-row";
/// 见 [`QUESTION_STAGE_SUBMIT_ROW`]
pub const QUESTION_STAGE_FREE_TEXT: &str = "free-text";
/// claude 多选**闭环切勾**段的段名（2026-09-24：`run_toggle_stages` 的中止段名——
/// 前端 `QUESTION_STAGE_LABELS` 同步收词）。命名对齐既有「-row」走位段风格。
pub const QUESTION_STAGE_TOGGLE: &str = "toggle-row";
/// claude 多题**切题**段的段名（2026-09-24：`run_advance_stages` 的段名——前端
/// `QUESTION_STAGE_LABELS` 同步收词）。
pub const QUESTION_STAGE_ADVANCE: &str = "advance";

/// 屏读轮询步长（毫秒）——D20 起五路共用一处（原名 `MENU_POLL_STEP_MS`，已随常量族迁移）
use crate::inject::timing::POLL_STEP_MS;
/// **阶段机的轮询预算**（毫秒；单段）——**定义已迁至** [`crate::inject::timing`]
/// （D20 的单一事实源），此处只 re-export 保持既有引用点不破。
/// 实测依据与「为什么不随三窗调整」的理由见 `timing::QUESTION_STAGE_POLL_TOTAL_MS` 的文档。
/// **每段的轮询步长**同为 `timing::POLL_STEP_MS`（100ms，五路同节奏）。
pub use crate::inject::timing::QUESTION_STAGE_POLL_TOTAL_MS;
use crate::services::codex_control::NATIVE_PENDING_REASON;

/// POST /m/api/v1/session-question/answer（T8 问答应答；**丁T5 起提交/自由作答走阶段机**）：
/// 参数校验 → 会话/隔离/双通道复核（spawn_blocking）→ **按动作分派**：
///
/// - `select` / `toggle` / `cancel`：**单键直发**（既有语义不变——一次动作一个键，
///   无后续阶段可推进，故无需阶段机）；序列由 `inject::question` 构造；
/// - `submit`（多选提交，§2.3 裁4）：**阶段机闭环**
///   [`crate::inject::question::run_submit_stages`]——提交屏在场 → 闭环走位到 Submit 行
///   → 回车 → **屏读确认 Review 屏** → 抄屏上编号确认 → 屏读核验终态。任一段不符即
///   中止且不再发键（**禁止**盲发序列后显示「已发送按键」）；
/// - `freeText`（自由作答，§2.4 裁3）：**阶段机闭环**
///   [`crate::inject::question::run_free_text_stages`]——屏读定位 `Type something` 行
///   → 发定位数字（仅移动焦点）→ 复核 → **文本走字符通道** → 回车。仅 claude 支持
///   （其余工具序列未实测 → 409 `tool_readonly`，前端降级「请在终端作答」）。
///
/// # 回执形态（丁T5 起；**前向兼容**）
///
/// `status` 保持既有三词（旧前端只认这三个，故**不新增 status 值**）：
/// - `key_sent`：按键已投递到终端。**单键动作**（select/toggle/cancel）用它，语义与
///   批次丙一致；**阶段机动作**（submit/freeText）走完全链后用 `key_sent` + 新增
///   `done:true` 标记（见下）；
/// - `failed`：投递失败 / 忙让位（可重试）——**含阶段机中止**：`error` 是带段名的
///   中文文案（用户看得懂卡在哪一段、为什么），`aborted:true` + `stage` 供新前端
///   精确渲染（旧前端按 `failed` 展示 `error` 文案，行为不变）。
///
/// **新增字段全部是「附加」而非「改写」**（前向兼容的做法）：
/// | 字段 | 类型 | 何时出现 | 旧前端 |
/// |---|---|---|---|
/// | `stage` | string | 阶段机动作的中止回执 | 忽略（读 `error` 文案即可） |
/// | `aborted` | bool | 阶段机动作的中止回执（`true`） | 忽略（`status=failed` 已够） |
/// | `done` | bool | 阶段机动作走完全链（`true`） | 忽略（`status=key_sent` 已够） |
/// | `verified` | bool \| null | 阶段机动作的终态回执核验：`true`=屏读到终态锚；
///   `false`=读到屏但未见锚；`null`=读屏不可用（**均不谎报完成**） | 忽略 |
///
/// 为什么**不**加 `status:"in_progress"` 之类的新值：`status` 是旧前端的分支键
/// （`key_sent` / `failed` 两分支），加新值会让旧前端落进 else → 弹错误或卡在忙碌态。
/// 「进行中」是**前端的呈现态**（请求未返回期间显示进行中），不需要后端下发状态——
/// 后端这一趟是同步阻塞的（投递全过程在 handler 内完成才返回）。
///
/// 审计：action=`answer`（既有词，不新增），content=`answer::<stage>` 形态——
/// 阶段机的**段名进审计摘要**（「走到哪」是事后排查的关键信息），result=`ok` /
/// `aborted:<stage>` / `failed:<e>`。
pub async fn session_question_answer(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Json(req): Json<SessionQuestionAnswerReq>,
) -> Response {
    let sid = req.session_id.trim().to_string();

    let action = match crate::inject::question::AnswerAction::parse(req.action.trim()) {
        Some(a) => a,
        None => return bad_request(),
    };
    // 切题方向（2026-10-02 ←/→ 双向导航）：仅 advance 消费；非法值 400；缺省 next
    // （旧客户端零破坏）
    let direction = match req.direction.as_deref() {
        None | Some("next") => crate::inject::question::NavDirection::Next,
        Some("prev") => crate::inject::question::NavDirection::Prev,
        Some(_) => return bad_request(),
    };
    let overwrite = req.overwrite.unwrap_or(false);
    // select/toggle 必带序号；freeText 必带非空文本；submit/cancel 不消费附加参数
    if matches!(
        action,
        crate::inject::question::AnswerAction::Select
            | crate::inject::question::AnswerAction::Toggle
    ) && req.index.is_none()
    {
        return bad_request();
    }
    // 自由作答文本：空/纯空白 → 400（阶段机也有同样的守卫，但入口先拦能省一次会话扫描
    // ——且 400 比 200 failed 更符合「参数就不对」的语义）
    let free_text: Option<String> = if action == crate::inject::question::AnswerAction::FreeText {
        let raw = req.text.as_deref().unwrap_or_default();
        // **清空模式**（2026-10-03）：空文本 + overwrite=true = 只清空不打新字——
        // 放行（归一后仍为空，编排的 clearing_only 分支接管）；其余空文本维持 400
        if raw.trim().is_empty() && !overwrite {
            return bad_request();
        }
        // **两道判空**（顺序要紧）：
        // ① 原文 trim 后为空 → 用户没输入任何可见字符（含「只敲了回车/空格」）→ 400。
        //    必须先判原文：归一会把换行变成**字面 `\n` 两字符**，只看归一产物的话
        //    「只敲了一个回车」会变成一段「合法的可见文本」被当成答案发出去——
        //    那不是用户的意思。
        // ① 原文空且非清空模式已在上方 400（清空模式 = 空文本 + overwrite）。
        // ② 归一（注入通道唯一出口的安全面）：换行 → 字面 `\n`、剥 C0/DEL/C1。
        //    之后**不加** `[mobile]` 签名——作答文本不是消息。
        let norm = crate::inject::normalize::normalize_newlines(raw);
        // 归一**后**再判一次：纯控制字符输入（如只有 ESC）归一会把它剥光 → 空
        //（清空模式放行——同上）
        if norm.trim().is_empty() && !overwrite {
            return bad_request();
        }
        Some(norm)
    } else {
        None
    };
    if sid.is_empty() {
        return bad_request();
    }
    let Some((device_id, device_name)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    let (_policy_permit, _policy_session) = match legacy_policy_permit(&st, &sid).await {
        Ok(permit) => permit,
        Err(response) => return response,
    };
    // 任务 8 旧路径防双投屏障：问答也是旧写入口（终端键序）——取同会话 read permit
    // 持到注入与落账结束；归属复查在会话查找的**同一 spawn_blocking 临界区**内
    // （先于任何屏读与键序构造）。
    // 许可不可失败（M-1）：锁等待不是错误，没有需要兜底的 500 死臂。
    let _native_permit = st.opencode_native.try_legacy_permit(&sid).await;
    // 会话查找 + 双通道复核 + 序列构造（一个 spawn_blocking；锁纪律同 approve）
    // 止血门拒绝臂的审计摘要要 `req.index`（Copy），而 `req` 整体被 move 进闭包——
    // 闭包前备份一份
    let answer_index = req.index;
    let probe_st = st.clone();
    let probe_sid = sid.clone();
    let lookup = match policy::spawn_blocking(_policy_permit.clone(), move || {
        let Some((session, hit)) = question_scan_sync(&probe_st, &probe_sid, _policy_session)
        else {
            return Err("no_question");
        };
        // ===== 任务 8：原生归属屏障（同临界区复查，先于一切屏读/键序）=====
        // 已归 Native 的会话：问答键序永不交付给旧 FIFO（409 OC_ROUTE_CHANGED）。
        // M-2：归属读失败按内部错误上行（不得当成「未归原生」放行）。
        match native_owned(&probe_st, &probe_sid) {
            Ok(true) => return Err(super::opencode_native::ROUTE_CHANGED_ERR),
            Ok(false) => {}
            Err(e) => {
                log::error!("session-question/answer 原生归属读取失败（会话 {probe_sid}）: {e}");
                return Err("internal");
            }
        }
        // codex APP 止血门（Task 3）：问答在场 ∧ codex APP 形态 → 零键序零屏读拒绝
        //（门在键序构造与阶段机之前）。错误码经 Err 串上行，审计 + 409 回执在
        // lookup 的拒绝分支。
        if codex_app_form(&session) {
            return Err(APP_FORM_PENDING_CODE);
        }
        let tool_id = session.agent_type.tool_id();
        // 「结论不超证据」→ 批次戊 E4-E6 + 2026-09-24 更新：kimi（K-5 数字直选+自动
        // 推进+Review 汇总屏）/ codex（数字即答+Tab 备注+末题 submit all）/ opencode
        // （tab 切页+Confirm 页提交）/ claude（空格切勾+Next 回车切题——用户实机取证
        // 2.1.278）的多题形态定案 → **交互放行**；其余工具维持只读（本分支是直调
        // API 的兜底防线）
        let multi_question = hit.questions.len() > 1;
        if multi_question && !matches!(tool_id, "kimi" | "codex" | "opencode" | "claude") {
            return Err("multi_questions");
        }
        // claude 的切题动作（2026-09-24）：阶段机（走位到 Next+回车+分类），只对
        // 多题载荷有意义——单题载荷上的 advance 是参数错（400，防误触走位提交）
        if action == crate::inject::question::AnswerAction::Advance
            && tool_id == "claude"
            && !multi_question
        {
            return Err("bad_request");
        }
        // 多题：select/toggle 作用在 `questionIndex` 指定的题（0 起缺省 0；越界 400）
        let q_idx = req.question_index.unwrap_or(0);
        if q_idx >= hit.questions.len() {
            return Err("bad_index");
        }
        // **保存后预期落点**（载荷 question 全集 + 预期题序）——单选保存后 sheet
        // 落点校验/导航的基准（01:48 header≠question 判据错位修复）。
        // **按题形态分流**（2026-10-07 03:03 事故修复）：多选 Other 保存后**留在
        // 原题**（切题靠手动），预期 = 原页自身；单选保存后自动推进，预期 = 下一题
        let is_multi_select_q = hit.questions[q_idx].multi_select;
        let expected_idx = if is_multi_select_q {
            Some(q_idx)
        } else {
            Some(q_idx + 1).filter(|i| *i < hit.questions.len())
        };
        // 载荷 question 全集（保存后 sheet 落点校验的基准）
        let payload_questions: Vec<String> =
            hit.questions.iter().map(|q| q.question.clone()).collect();
        let pages = hit.questions.len() + 1; // 题目数 + Submit 页（opencode prev 用）
        let q = hit.questions.into_iter().nth(q_idx).unwrap_or_else(|| {
            // unreachable（上面已判界内），防御性占位——序列构造会因选项越界拒绝
            crate::inject::question::Question {
                header: String::new(),
                question: String::new(),
                multi_select: false,
                options: Vec::new(),
            }
        });
        // T3：按**会话工具**分发键序（claude 全键序 / opencode·kimi 单选已验 /
        // codex 等未验工具只读——「未验不出键」，见 question_key_profile 的表）。
        // **丁T5**：先过**可用性门**（`action_supported`——submit/freeText 的键序
        // 依赖屏读，没有静态序列，但「支不支持」仍要判），再对**单键动作**取序列
        // （submit/freeText 取到的会是 Err，那正是「无静态序列」的表达——它们走阶段机）
        // **多题 submit 走专用门**（2026-09-23）：它作用于整张问卷而非 q_idx 指定的
        // 那一题——单题防呆「submit 仅用于多选题」在多题载荷下会把「第 1 题是单选」
        // 的问卷提交误拒 400，故按工具档直判（kimi/opencode 放行）
        if multi_question && action == crate::inject::question::AnswerAction::Submit {
            crate::inject::question::multi_question_submit_supported(tool_id).map_err(|e| {
                log::debug!("问答动作不可用（{tool_id}/多题 submit）: {}", e.reason());
                match e {
                    crate::inject::question::ActionRefusal::BadParameter(_) => "bad_index",
                    crate::inject::question::ActionRefusal::ToolUnverified(_) => "tool_readonly",
                }
            })?;
        } else {
            crate::inject::question::action_supported(tool_id, action, req.index, &q).map_err(
                |e| {
                    // 拒绝码分两档（见 `ActionRefusal`）：参数问题 → 400 bad_index（改参数
                    // 即可重试）；工具未实测 → 409 tool_readonly（前端渲染只读卡引到终端）
                    log::debug!("问答动作不可用（{tool_id}/{action:?}）: {}", e.reason());
                    match e {
                        crate::inject::question::ActionRefusal::BadParameter(_) => "bad_index",
                        crate::inject::question::ActionRefusal::ToolUnverified(_) => {
                            "tool_readonly"
                        }
                    }
                },
            )?;
        }
        // 单键动作才取静态序列；阶段机动作（submit/freeText/**claude 的 toggle 与
        // advance**）序列留空（由编排产生）。claude toggle 的静态数字路径 2026-09-24
        // 废止（用户实机推翻 K8）——切勾走 run_toggle_stages（空格 + 闭环 + 屏读校验）；
        // claude advance 走 run_advance_stages（走位到 Next + 回车 + 分类）。
        // **E4② kimi 多题 DigitAdvance**（A3 禁令）：多题形态的 Select = `[数字]`
        // （直选+自动推进下一题，**禁尾 Enter**——Enter 会误作用下一题），
        // 不走单题的两段式 `[数字, enter]`
        let seq = match action {
            crate::inject::question::AnswerAction::Submit
            | crate::inject::question::AnswerAction::FreeText => Vec::new(),
            crate::inject::question::AnswerAction::Toggle if tool_id == "claude" => Vec::new(),
            crate::inject::question::AnswerAction::Advance if tool_id == "claude" => Vec::new(),
            // **kimi advance 免静态序列**（2026-10-06 用户实录 bug：门
            // `action_supported` 已放行 kimi 切题，但此处缺分支 → 落兜底
            // `answer_key_sequence_for` → TwoPhaseSelect 的 Advance arm 如实拒绝
            // → 映射成 bad_index 400——「选项序号无效」红字，KimiAdvance 臂从未
            // 执行到。方向键在臂内参数化，序列留空同 claude）
            crate::inject::question::AnswerAction::Advance if tool_id == "kimi" => Vec::new(),
            // codex advance 免静态序列（kimi 同款先例）：方向键（h/l）在 CodexAdvance
            // 臂内参数化；`answer_key_sequence_for` 的 codex Advance 拒绝臂**保持不动**
            // （纵深防御——不经端点分派的调用方仍被内核拒绝）
            crate::inject::question::AnswerAction::Advance if tool_id == "codex" => Vec::new(),
            crate::inject::question::AnswerAction::Select
                if tool_id == "kimi" && multi_question =>
            {
                crate::inject::question::kimi_digit_advance_keys(req.index, &q).map_err(|e| {
                    log::debug!("问答键序不可用（kimi 多题）: {e}");
                    "bad_index"
                })?
            }
            _ => crate::inject::question::answer_key_sequence_for(tool_id, action, req.index, &q)
                .map_err(|e| {
                log::debug!("问答键序不可用（{tool_id}）: {e}");
                if question_profile_is_read_only(tool_id) {
                    "tool_readonly"
                } else {
                    "bad_index"
                }
            })?,
        };
        Ok((
            session,
            seq,
            q,
            tool_id,
            multi_question,
            pages,
            payload_questions,
            expected_idx,
            q_idx,
        ))
    })
    .await
    {
        Ok(v) => v,
        Err(e) => {
            log::error!("session-question/answer 会话扫描任务异常: {e}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
    };
    let (
        session,
        sequence,
        q_for_plan,
        q_tool,
        multi_flow,
        pages,
        payload_questions,
        expected_idx,
        q_idx,
    ) = match lookup {
        Ok(v) => v,
        Err(code) => {
            // codex APP 止血门（Task 3）：409 + 审计（投递路拒绝留痕——其余校验失败码
            // 维持下方「零注入零审计」口径）。留痕走单点 [`audit_app_form_pending`]
            //（tool 恒 codex）；摘要 = 既有 audit_label 形态（select#2 / submit / …）。
            if code == APP_FORM_PENDING_CODE {
                let audit_label = action.audit_label(answer_index);
                audit_app_form_pending(&st, &device_id, &device_name, &sid, &audit_label, "answer");
                return app_form_pending_response();
            }
            // 任务 8：原生归属屏障拒绝——统一 409 OC_ROUTE_CHANGED 回执（零注入零审计）
            if code == super::opencode_native::ROUTE_CHANGED_ERR {
                return super::opencode_native::route_changed_response();
            }
            // M-2：归属读失败（fail-closed）——内部错误，绝不按「未归原生」继续
            if code == "internal" {
                return json_no_store(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({ "error": "internal" }),
                );
            }
            // 校验失败零注入零审计（approve guards 同口径）：
            // - no_question（409）：会话不在快照 / 审批标记隔离 / 双通道均未命中
            //   ——统一 409（不给存在性预言机；审批标记在场时本就不得出问答键）
            // - multi_questions（409）：多问题只读（探测未测面不出手）
            // - tool_readonly（409，T3）：该工具问答键序未实测（zcode/dsh 等）→ 只读卡
            // - bad_index（400）：select/toggle 序号越界 / submit 用在单选题
            // - bad_request（400）：域外用法（claude 单题载荷上的 advance——切题只对
            //   多题有意义，防误触走位提交）
            let status = if code == "bad_index" || code == "bad_request" {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::CONFLICT
            };
            return json_no_store(status, serde_json::json!({ "error": code }));
        }
    };
    // F2：序列按键按该会话工具取族规格（先 family_for 再 FALLBACK 兜底）——"down"
    // 的 A/B 族形态分发（claude=VT 序列 / codex=VK 键）由 spec 承载
    let tool = session.agent_type.tool_id().to_string();
    let spec = crate::inject::families::family_for(&tool)
        .unwrap_or(crate::inject::families::FALLBACK_SPEC);
    let injector = st.injector.clone();
    let pid = session.pid;
    let answer_sid = sid.clone();
    // 阶段机计划（走位上限依赖选项数——在会话扫描之后才有，故在此构造）
    let stage_plan = StagePlan::for_action(
        action,
        req.index,
        direction,
        overwrite,
        multi_flow,
        &q_for_plan,
        q_tool,
        pages,
    );
    let probe_st2 = st.clone();
    // `tool` 进闭包（分派器要按工具取规格与日志），审计用的副本另留一份
    let tool_for_dispatch = tool.clone();
    // 切勾目标身份核验的题干（评审 I1）：多题卡当前题的 question 文本，随计划
    // 传给分派器（run_toggle_stages 第 1 段与屏面题干比对，不一致=已手动切题→中止）
    let expected_question = q_for_plan.question.clone();
    let payload_questions_for_dispatch = payload_questions.clone();
    let q_idx_for_dispatch = q_idx;
    let expected_idx_for_dispatch = expected_idx;
    // 守卫与投递同生命周期于 spawn_blocking 闭包内（fff9c29 同款）：忙 → None 哨兵
    // 让位，不投递亦不落审计（无投递发生，approve/retract/jump 忙让位同口径）
    // 闭包外回执 JSON 也要用（StageDone 的 text 字段）——闭包 move 前克隆一份
    let free_text_for_json = free_text.clone();
    let attempt = policy::spawn_blocking(_policy_permit.clone(), move || {
        let _guard = crate::inject::queue::try_acquire_inflight(&answer_sid)?;
        Some(dispatch_question_action(
            &probe_st2,
            &tool_for_dispatch,
            pid,
            &spec,
            injector.as_ref(),
            &sequence,
            free_text.as_deref(),
            &stage_plan,
            &expected_question,
            expected_idx_for_dispatch,
            payload_questions_for_dispatch,
            q_idx_for_dispatch,
        ))
    })
    .await;
    let outcome = match attempt {
        Ok(Some(v)) => v,
        Ok(None) => {
            // in-flight 守卫忙（与 flush 循环/直发/审批共用）→ 让位，200 failed 提示
            // 重试（不双投；无投递发生故不写审计——忙让位同口径）
            return json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "failed",
                    "error": "RAPI_DELIVERY_BUSY: 投递进行中，请稍后重试"
                }),
            );
        }
        Err(e) => {
            log::error!("session-question/answer 投递任务异常: {e}");
            QuestionDispatch::Internal("RAPI_INTERNAL_TASK: 内部任务异常".to_string())
        }
    };
    let audit_label = action.audit_label(req.index);
    match outcome {
        QuestionDispatch::KeySent { stage } => {
            // 审计摘要：单键动作保持批次丙的 `select#2` / `submit` 形态**逐字不变**
            // （既有用例与审计页的读法都依赖它）；阶段机动作才追加 `::<stage>`
            // （段名进审计是事后排查的关键信息）。用 `match` 而不是
            // `format!("{}::{}", stage.unwrap_or(..))`，正是为了让「单键不追加」这件事
            // 在代码上直接可读。
            let audit_content = match stage {
                None => audit_label.clone(),
                Some(s) => format!("{audit_label}::{s}"),
            };
            endpoint_audit(
                &st,
                &device_id,
                &device_name,
                &tool,
                &sid,
                &audit_content,
                "answer",
                "ok",
            );
            let mut body = serde_json::json!({ "status": "key_sent" });
            if let Some(s) = stage {
                // 阶段机动作：附加字段（旧前端忽略；见端点文档的表）
                body["done"] = serde_json::json!(true);
                body["stage"] = serde_json::json!(s);
            }
            json_no_store(StatusCode::OK, body)
        }
        QuestionDispatch::StageDone {
            stage,
            receipt_seen,
            review_reached,
            advanced,
        } => {
            // 阶段机走完整条闭环：status 仍是 key_sent（旧前端语义不变），但带上
            // done/stage/verified——`verified` 的三态见端点文档（**不谎报完成**）
            let result = match receipt_seen {
                Some(true) => "ok",
                Some(false) => "ok:receipt-unseen",
                None => "ok:receipt-unverifiable",
            };
            endpoint_audit(
                &st,
                &device_id,
                &device_name,
                &tool,
                &sid,
                &format!("{audit_label}::{stage}"),
                "answer",
                result,
            );
            json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "key_sent",
                    "done": true,
                    "stage": stage,
                    "verified": receipt_seen,
                    "review": review_reached,
                    "advanced": advanced,
                    "text": free_text_for_json.as_deref(),
                }),
            )
        }
        QuestionDispatch::ToggleDone {
            checked,
            verified,
            screen,
        } => {
            // 切勾闭环：status=key_sent + checked/verified——前端用 `checked` 同步
            // 本地勾选态（屏读真值，替代「盲翻本地 Set」）；verified=false 表示
            // 键已发出但无法屏读核验（不谎报成功）
            let result = if verified {
                "ok"
            } else {
                "ok:toggle-unverified"
            };
            endpoint_audit(
                &st,
                &device_id,
                &device_name,
                &tool,
                &sid,
                format!("{audit_label}::{}", QUESTION_STAGE_TOGGLE).as_str(),
                "answer",
                result,
            );
            let screen_json = screen.as_ref().map(snapshot_to_json);
            json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "key_sent",
                    "done": true,
                    "stage": QUESTION_STAGE_TOGGLE,
                    "checked": checked,
                    "verified": verified,
                    "screen": screen_json,
                    // Review 落点判定（末次切勾直达 Review 时前端切确认卡）
                    "review": screen.as_ref().map(|snap| snap.heading.is_empty() && snap.checked.is_empty()).unwrap_or(false),
                }),
            )
        }
        QuestionDispatch::AdvanceDone {
            advanced,
            direction,
            snapshot,
        } => {
            // 切题闭环：status=key_sent + advanced + direction（false = Next 已在
            // Review 屏零按键——前端**不**推进，停在确认卡；Prev 在 Review 屏会真的
            // 退回上一题，advanced=true）。`screen` = 新题屏读快照（卡面状态权威源）
            let dir_word = match direction {
                crate::inject::question::NavDirection::Prev => "prev",
                crate::inject::question::NavDirection::Next => "next",
            };
            let result = if advanced { "ok" } else { "ok:already-review" };
            endpoint_audit(
                &st,
                &device_id,
                &device_name,
                &tool,
                &sid,
                format!("{audit_label}::{}:{dir_word}", QUESTION_STAGE_ADVANCE).as_str(),
                "answer",
                result,
            );
            let screen = snapshot.as_ref().map(snapshot_to_json);
            json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "key_sent",
                    "done": true,
                    "stage": QUESTION_STAGE_ADVANCE,
                    "advanced": advanced,
                    "direction": dir_word,
                    "screen": screen,
                }),
            )
        }
        QuestionDispatch::MultiFreeTextDone { text, checked } => {
            // 多选自由作答闭环：回执带**屏读真值**（该行屏上文本 + 勾选态）——前端
            // 以它为准记录（屏读为准原则），不采用本地发送文本
            endpoint_audit(
                &st,
                &device_id,
                &device_name,
                &tool,
                &sid,
                format!("{audit_label}::{}", QUESTION_STAGE_FREE_TEXT).as_str(),
                "answer",
                "ok:receipt-unverifiable",
            );
            json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "key_sent",
                    "done": true,
                    "stage": QUESTION_STAGE_FREE_TEXT,
                    "text": text,
                    "checked": checked,
                }),
            )
        }
        QuestionDispatch::SelectDone { screen } => {
            // 单选 select：数字已发（无核验语义）+ 发后屏读快照随回执
            endpoint_audit(
                &st,
                &device_id,
                &device_name,
                &tool,
                &sid,
                &format!("{audit_label}::select"),
                "answer",
                "ok",
            );
            let screen_json = screen.as_ref().map(snapshot_to_json);
            // **Review 落点判定**（2026-10-07 13:22 缺口补齐）：单选选中后 TUI 自动
            // 推进，末题/全部已答时直达 Review——回执带 review 供前端切确认卡
            let review = screen
                .as_ref()
                .map(|snap| snap.heading.is_empty() && snap.checked.is_empty())
                .unwrap_or(false);
            json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "key_sent",
                    "done": true,
                    "stage": "select",
                    "screen": screen_json,
                    "review": review,
                }),
            )
        }
        QuestionDispatch::CodexSelectDone {
            screen,
            reanswered,
            already_submitted,
        } => {
            // **codex 单选 select 闭环**（设计 §3.7 回执契约）：screen = 到达帧快照
            // （camelCase CodexQuestionSnapshot——前端消费契约，形状有测试锁）；
            // reanswered = 改答分支；alreadySubmitted = 双条件闸读到面板已消失。
            // 审计 result 照 SelectDone 既有臂口径（"ok"——闭环已核验）。
            let screen_json = screen
                .as_ref()
                .map(|s| serde_json::to_value(s).unwrap_or_default());
            endpoint_audit(
                &st,
                &device_id,
                &device_name,
                &tool,
                &sid,
                &format!("{audit_label}::select"),
                "answer",
                "ok",
            );
            json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "key_sent",
                    "done": true,
                    "stage": "select",
                    "screen": screen_json,
                    "reanswered": reanswered,
                    "alreadySubmitted": already_submitted,
                }),
            )
        }
        QuestionDispatch::CodexAdvanceDone { direction, screen } => {
            // **codex 切题闭环**（设计 §3.5）：direction echo（前端本就知道发了什么，
            // 回带用于审计与调试）+ 到达题快照。dir_word 照既有 AdvanceDone 臂的
            // prev/next 序列化模式（那是 AdvanceDone 臂的局部变量，此处重新 match）。
            let dir_word = match direction {
                crate::inject::question::NavDirection::Prev => "prev",
                crate::inject::question::NavDirection::Next => "next",
            };
            let screen_json = screen
                .as_ref()
                .map(|s| serde_json::to_value(s).unwrap_or_default());
            endpoint_audit(
                &st,
                &device_id,
                &device_name,
                &tool,
                &sid,
                &format!("{audit_label}::{}:{dir_word}", QUESTION_STAGE_ADVANCE),
                "answer",
                "ok",
            );
            json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "key_sent",
                    "done": true,
                    "stage": QUESTION_STAGE_ADVANCE,
                    "direction": dir_word,
                    "screen": screen_json,
                }),
            )
        }
        QuestionDispatch::Aborted { stage, error } => {
            // **中止**：与 failed 同槽（status=failed），但带 aborted/stage——前端能
            // 精确渲染「进行到哪一段停住」，旧前端按 failed 的 error 文案走（不变）
            endpoint_audit(
                &st,
                &device_id,
                &device_name,
                &tool,
                &sid,
                &format!("{audit_label}::{stage}"),
                "answer",
                &format!("aborted:{stage}"),
            );
            json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "failed",
                    "aborted": true,
                    "stage": stage,
                    "error": error,
                }),
            )
        }
        QuestionDispatch::Failed(error) => {
            endpoint_audit(
                &st,
                &device_id,
                &device_name,
                &tool,
                &sid,
                &audit_label,
                "answer",
                &format!("failed:{error}"),
            );
            json_no_store(
                StatusCode::OK,
                serde_json::json!({ "status": "failed", "error": error }),
            )
        }
        QuestionDispatch::Internal(error) => json_no_store(
            StatusCode::OK,
            serde_json::json!({ "status": "failed", "error": error }),
        ),
    }
}

/// 阶段机动作的**静态计划**（端点侧构造、传给分派器；纯数据，可测）。
///
/// 存在的意义：把「这个动作要不要走阶段机、走位上限多少」这条判据从 handler 的分支
/// 里提出来。走位上限依赖**选项数**，而选项数在会话扫描之后才知道——故计划在扫描后
/// 构造（`for_action`），但它的形状（哪三档）与选项数无关，写在一处便于测试。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StagePlan {
    /// 单键动作（select/toggle/cancel）：一次投递一个键，无后续阶段
    SingleKey,
    /// **kimi 切题**（2026-10-06，2.1.1 活体定案）：`→`（Next）/`←`（Prev，Review
    /// 页 = 返回修改）单键 + 屏读到达验证（poll_screen_changed：变化即停/窗尽
    /// 未生效如实 Failed）→ AdvanceDone 带到达后 kimi 快照
    KimiAdvance {
        direction: crate::inject::question::NavDirection,
    },
    /// **opencode 切题**（2026-10-05 ◀/▶ 双向）：tab×tabs 前向循环（next=1 /
    /// prev=pages-1 等效回退；逐键 settle）+ 前后读屏到达验证（屏相同 = tab 未
    /// 生效 → Failed 可重试），回执 AdvanceDone 带到达后快照
    OpencodeAdvance {
        tabs: usize,
        direction: crate::inject::question::NavDirection,
    },
    /// **kimi 多选 toggle 标记验证**（2026-10-05 屏读标准补齐）：数字发出前后
    /// 各读一屏（kimi 多选页快照，K2 标记 `[ ]`/`[?]`）→ 目标选项标记翻转 =
    /// verified；Other 行内容变化（数字被打进 Other 编辑态）→ 退格 + `↑` 重试
    KimiToggle { index: usize },
    /// **codex 多选 toggle 高亮定位**（2026-10-05 屏读标准补齐）：`? ` 前缀
    /// （C7 定案唯一可读高亮）定位当前行 → ↓/↑ 逐步走位（每步重读验证）→
    /// 到达目标行 → Space（C2：选中不前进）。notes 编辑态在场 → 拒绝
    CodexToggle { target: usize },
    /// **焦点守卫版单键**（2026-10-05，opencode 专属）：own 行（编辑中或已保存）
    /// 持焦时数字被吃进该行——先确认焦点移出（opencode_ensure_focus_off_edit_row）
    /// 再逐键投递。`own_pos` = own 行的屏上编号（选项数 + 1）。
    /// `verify_flip`（2026-10-05 屏读标准补齐）= Toggle 专属：数字后读屏核对目标
    /// 行勾选翻转，回执 `ToggleDone { checked, verified, screen }`（对齐 claude）；
    /// Select 单选即答无翻转语义，保持 KeySent。`index` = 目标选项下标（0 起）。
    DigitKey {
        own_pos: usize,
        index: Option<usize>,
        verify_flip: bool,
        /// Select 单选即答（成功 = own 行消失/页面推进；否则 Toggle 翻转语义）
        advance_success: bool,
    },
    /// 多选提交阶段机；`max_down_steps` = 走位上限（选项数 + 2）
    Submit { max_down_steps: usize },
    /// 自由作答阶段机（单题形态）
    FreeText,
    /// **claude 多选题自由作答阶段机**（2026-10-02 活体取证）：走位到勾选框
    /// 「Type something」行 → 字符通道打字（内联编辑）→ 屏读核验「文字入行 + 勾选
    /// 保持」→ **零后续键**（回车会取消勾选；切题时自然保存）
    ClaudeMultiFreeText { overwrite: bool },
    /// **kimi 多选/多题提交阶段机**（批次戊 E4）：Review 在场判读 → tab →
    /// Review 汇总屏 → 屏上编号确认 → 终态
    KimiSubmit,
    /// **kimi Other 自由作答阶段机**（批次戊 E4）：Other 行数字 → 打字 → 回车保存
    /// → Review 汇总屏 → 确认。`overwrite` = 进编辑器后先退格删净旧文再打新文
    /// （2026-10-06，2.1.1 定案 K7 重进带旧文本；空文本+overwrite 前置拒——空回车
    /// no-op 定案，置空语义不存在）
    KimiFreeText {
        overwrite: bool,
        /// 多题流：保存后**不代发确认键**（单题 E-B8 语义在多题流会把未答题一并提交）
        multi_question: bool,
        /// 题形态：补发回车只对多选生效（单选推进漂移，停用——用户裁决）
        multi_select: bool,
    },
    /// **codex 自由作答·notes 链**（2026-10-10 复活接线；0.162.1 四取样复验全通，
    /// 档案 `research/refs/phase2-消息注入/2026-10-10-codex-0162-notes链复验.md`）：
    /// 走位 Other → tab 开 notes → 打字（屏读验上屏）→ enter 提交「Other + 备注」。
    /// 0.160.0 的「notes 不落卷」形态在 0.162.1 未复现；覆盖 = 双 tab（清+退 →
    /// 重开 → 屏读确认）。单题卡形态门把守（多题 notes 归属未复采不放开）。
    CodexFreeText { overwrite: bool },
    /// **opencode own answer 阶段机**（批次戊 E6）：行序定位 → enter 开行 →
    /// 裸打字守卫（屏读确认占位行）→ 打字 → enter 提交
    /// opencode own answer（2026-10-04 toggle 双段语义重写）：overwrite = 已存内容时
    // 先退格清空再打字（用户实测光标在末尾）
    OpencodeOwnAnswer { overwrite: bool },
    /// **opencode 多选提交阶段机**（批次戊 E6，2026-09-23 接线）：首段屏读
    /// 「Confirm 已在场则跳过 tab」→（不在场才 tab）→ Confirm 页 → enter 提交
    OpencodeSubmit,
    /// **claude 多选闭环切勾阶段机**（2026-09-24）：屏读定位 → 方向键走位（每步
    /// 复核）→ 空格 → 屏读校验翻转。`target` = 0 起的模型选项下标（数字路径已被
    /// 用户实机推翻，切勾必须经此编排）
    ClaudeToggle { target: usize },
    /// **claude 单选 select 编排**（2026-10-03）：前置焦点守卫（光标在自由作答行
    /// → `↑` 移出再发数字）→ 数字直答。发后语义不变（无核验——自动推进未取证）
    ClaudeSelect { index: usize },
    /// **claude 多题切题阶段机**（2026-09-24 立项；2026-10-02 重构为 ←/→ 双向
    /// 导航，走位+回车路径退役）：发 `→`/`←` + 读屏分类（题干区变化 / Review）。
    /// `direction` = 导航方向（下一题/上一题）
    ClaudeAdvance {
        direction: crate::inject::question::NavDirection,
    },
    /// **codex 单选 select**（设计 §3.2/§3.3）：非末题数字直选双投核验 / 末题
    /// j/k 走位归零双验提交闭环（阶段机在 question.rs）
    CodexSelect { index: usize },
    /// **codex 切题**（设计 §3.5）：h/l 环形 + 到达验证
    CodexAdvance {
        direction: crate::inject::question::NavDirection,
    },
}

impl StagePlan {
    /// 按动作取计划。`index` 仅对单键动作有意义（这里不看它——它已在参数校验里消费）。
    ///
    /// **走位上限 = 选项数 + 2** 的推导：多选界面的行序是「模型选项 1..n」→
    /// TUI 追加的 `Type something` 行（第 n+1 行）→ `Submit` 行（第 n+2 行）。
    /// 从第 1 行最多需要 n+1 次 ↓ 到 Submit 行；再加 1 次容错（重绘竞态下一次按键
    /// 未生效的情形不会白跑——上限只是**死循环兜底**，正常路径在每步复核里提前停手）。
    #[allow(clippy::too_many_arguments)] // 方向/覆盖/单选旗标/页数均为独立语义位
    fn for_action(
        action: crate::inject::question::AnswerAction,
        index: Option<usize>,
        direction: crate::inject::question::NavDirection,
        overwrite: bool,
        multi_flow: bool,
        q: &crate::inject::question::Question,
        tool: &str,
        pages: usize,
    ) -> Self {
        use crate::inject::question::AnswerAction as A;
        match (action, tool) {
            // 2026-09-24：claude 多选切勾走阶段机（数字路径废止）——target 由请求
            // 的 index 给（参数校验已保证 toggle 必带 index，此处兜底 0 不可达）
            (A::Toggle, "claude") => Self::ClaudeToggle {
                target: index.unwrap_or(0),
            },
            // 2026-10-02：claude 多题切题 = ←/→ 双向导航（走位+回车路径退役）
            (A::Advance, "claude") => Self::ClaudeAdvance { direction },
            // E4：kimi 的两条阶段机（键序依赖屏读，由编排产生）
            (A::Submit, "kimi") => Self::KimiSubmit,
            // **kimi 切题**（2026-10-06，2.1.1 活体定案）：`→`/`←` 单键 + 屏读
            // 到达验证（Review 页 `←` = 返回修改；首题 `←` TUI 不动 → 窗尽如实
            // Failed「未生效」）
            (A::Advance, "kimi") => Self::KimiAdvance { direction },
            // E6：opencode 多选提交阶段机（2026-09-23 接线——此前 opencode 的 Submit
            // 误落下面的 claude Submit 行走位形态，屏读判据在 opencode 屏上必失败）
            (A::Submit, "opencode") => Self::OpencodeSubmit,
            (A::FreeText, "kimi") => Self::KimiFreeText {
                overwrite,
                multi_question: multi_flow,
                multi_select: q.multi_select,
            },
            // 2026-10-10 复活接线：0.160.0「不落卷」在 0.162.1 四取样复验未复现，
            // run_codex_notes_stages 按 0.162.1 语义修订（双 tab 覆盖 + 走位 Other +
            // 打字上屏核验）后重新接活；单题卡由形态门把守
            (A::FreeText, "codex") => Self::CodexFreeText { overwrite },
            (A::FreeText, "opencode") => Self::OpencodeOwnAnswer { overwrite },
            // 2026-10-02/03：claude 自由作答路由——**多题流子题（含单选）与单题多选**
            // 走勾选框行内联编辑编排（数字定位在多题/多选屏无效；单选子题勾选兜底
            // 自动跳过——无勾选框形态）；**单题单选**维持既有数字定位编排（K4-K7 定案）
            (A::FreeText, "claude") if multi_flow || q.multi_select => {
                Self::ClaudeMultiFreeText { overwrite }
            }
            // 2026-10-03：claude 单选 select 走前置焦点守卫编排（光标在自由作答行
            // 时数字会被当文本吃进输入框——用户实测 bug）
            (A::Select, "claude") => Self::ClaudeSelect {
                index: index.unwrap_or(0),
            },
            (A::Submit, _) => Self::Submit {
                max_down_steps: q.options.len() + 2,
            },
            (A::FreeText, _) => Self::FreeText,
            // Advance 是单键纯导航（tab），与 select/toggle/cancel 同通道
            // **kimi 多选 toggle**（2026-10-05 屏读标准补齐）：数字直选行 toggle
            // （K3 定案，与高亮无关）+ 标记验证（K2：[?] 已选标记可读）
            (A::Toggle, "kimi") => Self::KimiToggle {
                index: index.unwrap_or(0),
            },
            // **codex 多选 toggle**（2026-10-05 屏读标准补齐）：`? ` 高亮定位 +
            // Space（C2/C7 定案）
            (A::Toggle, "codex") => Self::CodexToggle {
                target: index.unwrap_or(0) + 1,
            },
            // **opencode 数字动作走焦点守卫版单键**（2026-10-05 用户实机语义：
            // 光标停在 own answer 行时数字被吃进该行——发键前先移出）。
            // Toggle 额外带**后置翻转校验**（2026-10-05 屏读标准补齐：数字直发
            // 后读屏核对目标行勾选翻转，对齐 claude toggle 契约）
            (A::Select | A::Toggle, "opencode") => {
                Self::DigitKey {
                    own_pos: q.options.len() + 1,
                    index,
                    verify_flip: action == A::Toggle,
                    // 单选 Select = 选即提交（成功判据为推进而非翻转）
                    advance_success: action == A::Select && !q.multi_select,
                }
            }
            // **opencode 切题 = tab 前向循环**（2026-10-05 用户需求 ◀/▶ 双向 +
            // 屏读标准补齐：next=tab×1；prev=tab×(pages-1) 前向循环等效回退——
            // opencode 实测只有 tab 前向键、shift+tab 无效；页序固定
            // 题目…→Submit→回绕，任意页前向 pages-1 步必达前页）。两向统一走
            // OpencodeAdvance 臂做**前后读屏到达验证**。
            (A::Advance, "opencode") => Self::OpencodeAdvance {
                tabs: if direction == crate::inject::question::NavDirection::Prev {
                    pages.saturating_sub(1).max(1)
                } else {
                    1
                },
                direction,
            },
            // codex 单选/切题走阶段机（2026-10-09 屏读底料定案：数字=选中+推进
            // 原子、j/k 走位、h/l 切题——箭头族对 codex 面板无效）
            (A::Select, "codex") => Self::CodexSelect {
                index: index.unwrap_or(0),
            },
            (A::Advance, "codex") => Self::CodexAdvance { direction },
            (A::Advance | A::Select | A::Toggle | A::Cancel, _) => Self::SingleKey,
        }
    }
}

/// 问答动作的**分派结果**（端点回执合成的唯一输入；见 `session_question_answer` 文档）。
#[derive(Debug, Clone, PartialEq)]
enum QuestionDispatch {
    /// 单键动作投递成功（`stage` = `None`——单键动作没有阶段语义）
    KeySent { stage: Option<&'static str> },
    /// 阶段机走完整条闭环；`receipt_seen` 三态见端点文档（**不谎报完成**）
    StageDone {
        stage: &'static str,
        receipt_seen: Option<bool>,
        /// 保存后已直达 Review/Submit 汇总屏（末题/全部已答自动汇总）
        review_reached: bool,
        /// TUI 已自动推进下一题（kimi 单选 Other 保存后自动推进形态）
        advanced: bool,
    },
    /// **claude 多选切勾闭环**的结论（2026-09-24）：`checked` = 屏读核验到的目标行
    /// 新勾选态（`None` = 键已发出但读不到屏无法核验——不谎报也不误报失败）；
    /// `verified` = 勾选态确实翻转
    ToggleDone {
        checked: Option<bool>,
        verified: bool,
        /// 切勾后整屏快照（2026-10-03 屏读为准——TS 行内容随回执回传）
        screen: Option<crate::inject::question::QuestionScreenSnapshot>,
    },
    /// **claude 单选 select** 的结论：发后整屏快照（纯采集不核验——TS 行内容随
    /// 回执回传，屏读为准原则的交互后传播面）
    SelectDone {
        screen: Option<crate::inject::question::QuestionScreenSnapshot>,
    },
    /// **codex 单选 select 闭环**（设计 §3.2/§3.3）：`screen` = 到达帧（非末题）/
    /// 提交前末帧（末题）；`reanswered` = 改答分支（题号推进而计数未减）；
    /// `already_submitted` = 双条件闸读到面板已消失（如 notes 回车连带交卷）。
    CodexSelectDone {
        screen: Option<crate::inject::question_screen_oc::CodexQuestionSnapshot>,
        reanswered: bool,
        already_submitted: bool,
    },
    /// **codex 切题闭环**（设计 §3.5）：到达题快照。
    CodexAdvanceDone {
        direction: crate::inject::question::NavDirection,
        screen: Option<crate::inject::question_screen_oc::CodexQuestionSnapshot>,
    },
    /// **claude 多题切题闭环**的结论（2026-09-24 立项；2026-10-02 ←/→ 双向）：
    /// `advanced` = 终端已切题（另一题页或 Review 确认屏——前端按 `direction` 移动
    /// mqIndex）；`false` = Next 请求但已在 Review 屏、零按键（已在终点）。
    /// `direction` = echo（前端本就知道发了什么，回带用于审计与调试）
    AdvanceDone {
        advanced: bool,
        direction: crate::inject::question::NavDirection,
        snapshot: Option<crate::inject::question::QuestionScreenSnapshot>,
    },
    /// **claude 多选自由作答闭环**的结论（2026-10-03）：`text`/`checked` = 该行的
    /// **屏读真值**（内联编辑后的屏上文本 + 勾选态）——前端以它为准记录，不用本地
    /// 发送文本（屏读为准原则）
    MultiFreeTextDone {
        text: Option<String>,
        checked: Option<bool>,
    },
    /// 阶段机**中止**在某一段（`error` 是带段名的中文文案）
    Aborted { stage: &'static str, error: String },
    /// 投递/读屏的**非阶段**失败（单键动作投递失败等，可重试）
    Failed(String),
    /// 内部任务异常（spawn_blocking panic 等）
    Internal(String),
}

/// E2① 数字直选「**屏读验证 + 导航回退**」的结论（审计/断言用）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum DigitVerifyOutcome {
    /// 验证窗内对话框消失 = 数字已生效（零额外按键）
    Confirmed,
    /// 数字未生效 → 导航回退（`keys` = 已发出的回退键序）
    FellBack { keys: Vec<String> },
    /// 回退构造失败（无高亮/目标越界——不猜起点，导航档同一保守面）
    NavigationRefused(String),
}

/// E2① 数字直选「屏读验证 + 导航回退」**内核**（评审修复抽出：原实现写在
/// spawn_blocking 闭包里只有实机能覆盖——抽取理由与 [`dispatch_question_action`]
/// 同源，参照 E4-E6 阶段机先例）。读屏/发键/等待全走闭包，门禁内脚本化可测。
///
/// # 语义（spec §3 / 词典 §1 计划批准框行——用户终裁 CL-3）
///
/// 1. **验证段**：至多 `poll_rounds` 拍（生产 =
///    [`crate::inject::timing::poll_rounds(DIGIT_VERIFY_POLL_TOTAL_MS)`]），每拍
///    `poll_settle` → `read` 一屏：**对话框消失 = 数字已生效**（D20 命中即停）；
///    仍在场 → 留作回退起点（最后一份选项表含当前高亮位）；读屏不可用同样返回
///    `None`，与「对话框已消失」同走 Confirmed 口径。
/// 2. **回退段**（窗尽仍在场才走）：从最后一份选项表算循环步进
///    （[`crate::inject::dialog::navigation_sequence`]——不猜起点），逐键 `send_key`
///    （键间 `key_settle` 给 TUI 重绘时间）；**回退后不再二次验证**（一次回退是计划
///    口径，连环验证会拖长投递链）。回退中首键失败即停（半途失败不可盲目重试全序列）。
///
/// 返回 (结论, 回退键发送失败原因 Option)——send_err 非空时调用方把投递结果置 Err。
#[allow(clippy::too_many_arguments)]
fn verify_digit_then_fallback<Rd, Snd, PollSettle, KeySettle>(
    target: u32,
    read: Rd,
    send_key: Snd,
    poll_settle: PollSettle,
    key_settle: KeySettle,
    poll_rounds: u32,
) -> (DigitVerifyOutcome, Option<String>)
where
    Rd: FnMut() -> Option<Vec<crate::inject::dialog::DialogOption>>,
    Snd: FnMut(&str) -> Result<(), String>,
    PollSettle: FnMut(),
    KeySettle: FnMut(),
{
    // 数字档特化：主键 = 数字已发；回退 = 导航序列（从最后一份选项表算步进，
    // 不猜起点）。2026-10-04 泛化出 [`verify_primary_then_fallback`]——计划批准框
    // 的导航优先档（回退 = 数字）共用同一验证骨架。
    verify_primary_then_fallback(
        read,
        send_key,
        poll_settle,
        key_settle,
        poll_rounds,
        move |opts| crate::inject::dialog::navigation_sequence(opts, target),
    )
}

/// 验证内核的**通用形**（2026-10-04 计划批准卡批从 [`verify_digit_then_fallback`]
/// 泛化）：主键序（数字或导航）已发出 → 验证窗内屏读「对话框消失」= 生效；
/// 窗尽仍在场 → `fallback(last_opts)` 构造回退键序并逐键发出（回退后不再二次验证，
/// 首键失败即停）。`fallback` 构造失败（如导航档无高亮/目标越界）→
/// [`DigitVerifyOutcome::NavigationRefused`]（不猜、不盲发）。
#[allow(clippy::too_many_arguments)]
fn verify_primary_then_fallback<Rd, Snd, PollSettle, KeySettle, Fb>(
    mut read: Rd,
    mut send_key: Snd,
    mut poll_settle: PollSettle,
    mut key_settle: KeySettle,
    poll_rounds: u32,
    fallback: Fb,
) -> (DigitVerifyOutcome, Option<String>)
where
    Rd: FnMut() -> Option<Vec<crate::inject::dialog::DialogOption>>,
    Snd: FnMut(&str) -> Result<(), String>,
    PollSettle: FnMut(),
    KeySettle: FnMut(),
    Fb: FnOnce(&[crate::inject::dialog::DialogOption]) -> Result<Vec<String>, String>,
{
    let rounds = poll_rounds.max(1);
    let mut last_opts: Option<Vec<crate::inject::dialog::DialogOption>> = None;
    for _ in 0..rounds {
        poll_settle();
        match read() {
            // 对话框已消失 = 主键序已生效（提交完成）
            None => return (DigitVerifyOutcome::Confirmed, None),
            Some(opts) => last_opts = Some(opts),
        }
    }
    // 窗尽仍在场 → 回退
    let Some(opts) = last_opts else {
        // 全窗屏读不可用：无回退起点（不猜位置）——调用方按「无法回退」如实记 warn
        return (
            DigitVerifyOutcome::NavigationRefused("验证窗内屏读恒失败，无法回退".to_string()),
            None,
        );
    };
    match fallback(&opts) {
        Ok(seq) => {
            let mut sent = Vec::new();
            for key in &seq {
                if let Err(e) = send_key(key) {
                    return (DigitVerifyOutcome::FellBack { keys: sent }, Some(e));
                }
                sent.push(key.clone());
                key_settle();
            }
            (DigitVerifyOutcome::FellBack { keys: sent }, None)
        }
        Err(e) => (DigitVerifyOutcome::NavigationRefused(e), None),
    }
}

/// **动作分派器**：按 [`StagePlan`] 把动作路由到「单键直发」或两条阶段机之一。
///
/// 抽成独立函数（而不是写在 handler 的 `match` 里）的理由：它是**在持 in-flight 守卫
/// 的闭包内**运行的——写进 `spawn_blocking` 闭包里就只有实机能覆盖。此处把它做成
/// `fn(&RemoteState, ...) -> QuestionDispatch`，端点测试用假缝（`screen_probe` +
/// `injector`）即可覆盖「段推进 / 段中止 / 回执三态」全部路径。
///
/// # 中止的段名映射（回执的 `stage` 字段从哪来）
///
/// 阶段机的 `Err` 文案里**已经含段名**（中文，面向用户），但程序化的回执需要一个稳定
/// 标识——故此处按**已发出的键数**反推段名（编排各段的键序列是确定的：走位段发
/// `down`、提交段发 `enter`、确认段发数字；自由作答是定位数字 → 文本 → 回车）。
/// 反推失败（键序不在预期形态内）→ 用阶段机的首个可能的段名兜底（宁可粗一点，
/// 也不编一个假的精确位置——文案里的中文说明才是给用户的）。
#[allow(clippy::too_many_arguments)]
/// 阶段机臂共用的**屏读探针**构造（同一 probe/terminal/Closures 三件套在 6+ 个
/// 臂里重复——评审 F2 收口；前缀仅进日志定位）
fn question_probe<'a>(
    st: &'a crate::remote::server::RemoteState,
    tool: &'a str,
    pid: u32,
) -> impl Fn(&'static str) -> Option<Vec<String>> + 'a {
    move |stage: &'static str| {
        (st.screen_probe)(tool, pid).or_else(|| {
            log::debug!("问答阶段机：{stage} 段屏读不可用（tool={tool} pid={pid}）");
            None
        })
    }
}

/// 发键后屏面变化的有界轮询产物（D20 形状：命中即停、窗尽如实、读不到不谎报）。
enum ScreenChange {
    /// 屏面已变化（携带最后一拍原文）
    Changed(Vec<String>),
    /// 窗尽屏面仍与基准原样（= 按键未生效的如实证据）
    Unchanged,
    /// 途中读不到屏（无法验证——调用方保持既有「读不到不误报」口径）
    Unreadable,
}

/// **发键后的屏面变化轮询**（2026-10-06，用户实机 bug 修复的共用内核）：
/// 旧形态是「发键后立即读一拍与基准比对」——TUI 未及重绘时前后两屏原样，误报
/// 「按键未生效」（用户重试反而翻转已生效的勾选）。本助手逐拍读屏直到屏面
/// **变化**（D20(a) 命中即停）；窗尽原样 → [`ScreenChange::Unchanged`]；任一拍
/// 读不到屏 → [`ScreenChange::Unreadable`]（不谎报）。
fn poll_screen_changed(
    probe: &impl Fn(&'static str) -> Option<Vec<String>>,
    stage: &'static str,
    baseline: &[String],
    rounds: u32,
    step_ms: u64,
) -> ScreenChange {
    let mut last: Option<Vec<String>> = None;
    for i in 0..rounds.max(1) {
        match probe(stage) {
            Some(lines) => {
                if lines != baseline {
                    return ScreenChange::Changed(lines);
                }
                last = Some(lines);
            }
            None => {
                log::debug!("屏面变化轮询：{stage} 第 {}/{} 拍读不到屏", i + 1, rounds);
                return ScreenChange::Unreadable;
            }
        }
        if i + 1 < rounds.max(1) {
            std::thread::sleep(std::time::Duration::from_millis(step_ms));
        }
    }
    let _ = last;
    ScreenChange::Unchanged
}

/// 阶段机臂共用的**终端缝**构造（发键后固定 `SUBMIT_DELAY_MS` 等重绘）。
#[allow(clippy::type_complexity)] // Closures 三泛型是 mode::Closures 的固有形态
fn question_terminal<'a>(
    read: impl FnMut() -> Option<Vec<String>> + 'a,
    injector: &'a dyn crate::inject::engine::Injector,
    pid: u32,
    spec: &'a crate::inject::families::FamilySpec,
) -> crate::inject::mode::Closures<
    impl FnMut() -> Option<Vec<String>> + 'a,
    impl FnMut(&str) -> Result<(), String> + 'a,
    impl FnMut() + 'a,
> {
    crate::inject::mode::Closures {
        read,
        send: move |key: &str| {
            injector.locate_and_send_key_spec(pid, key, spec)?;
            std::thread::sleep(std::time::Duration::from_millis(
                crate::inject::families::SUBMIT_DELAY_MS,
            ));
            Ok(())
        },
        settle: || {
            std::thread::sleep(std::time::Duration::from_millis(
                crate::inject::families::SUBMIT_DELAY_MS,
            ))
        },
    }
}

/// free-text 阶段机臂共用的**终端缝**构造（与 [`question_terminal`] 同一模式，
/// 多一个文本通道）：发键/发文本成功后固定 `SUBMIT_DELAY_MS` 等重绘；**文本走
/// 字符通道**（`locate_and_inject_spec`——用户文本绝不进键通道，也不带 `[mobile]`
/// 签名：签名是「一条新消息」的语义，作答文本不是消息；文本归一已在 handler
/// 做过，这里原样投递）。
#[allow(clippy::type_complexity)] // 四泛型是 FreeTextClosures 的固有形态
fn free_text_terminal<'a>(
    read: impl FnMut() -> Option<Vec<String>> + 'a,
    injector: &'a dyn crate::inject::engine::Injector,
    pid: u32,
    spec: &'a crate::inject::families::FamilySpec,
) -> crate::inject::question::FreeTextClosures<
    impl FnMut() -> Option<Vec<String>> + 'a,
    impl FnMut(&str) -> Result<(), String> + 'a,
    impl FnMut(&str) -> Result<(), String> + 'a,
    impl FnMut() + 'a,
> {
    crate::inject::question::FreeTextClosures {
        read,
        send: move |key: &str| {
            let r = injector.locate_and_send_key_spec(pid, key, spec);
            if r.is_ok() {
                std::thread::sleep(std::time::Duration::from_millis(
                    crate::inject::families::SUBMIT_DELAY_MS,
                ));
            }
            r
        },
        send_text: move |t: &str| {
            injector.locate_and_inject_spec(pid, t, spec)?;
            std::thread::sleep(std::time::Duration::from_millis(
                crate::inject::families::SUBMIT_DELAY_MS,
            ));
            Ok(())
        },
        settle: || {
            std::thread::sleep(std::time::Duration::from_millis(
                crate::inject::families::SUBMIT_DELAY_MS,
            ))
        },
    }
}

/// codex 自由作答**具名中止**文案（2026-10-09 取证回填，0.160.0 notes 不落卷——
/// 底料 `2026-10-08-codex-160-question-屏读底料.md` §5）。提为常量供测试对文案
/// 内容下断言（具名中止的关键 = 用户看得懂「为什么不能远程答」）。
#[allow(clippy::too_many_arguments)] // 阶段机臂的缝参数（评审前已 9 个；multi_flow 为本批新增的有语义参数）
fn dispatch_question_action(
    st: &Arc<RemoteState>,
    tool: &str,
    pid: u32,
    spec: &crate::inject::families::FamilySpec,
    injector: &dyn crate::inject::engine::Injector,
    sequence: &[String],
    free_text: Option<&str>,
    plan: &StagePlan,
    expected_question: &str,
    expected_idx: Option<usize>,
    payload_questions: Vec<String>,
    q_idx: usize,
) -> QuestionDispatch {
    match plan {
        StagePlan::ClaudeSelect { index } => {
            // 单选 select 前置焦点守卫（2026-10-03）：光标在自由作答行 → ↑ 移出再
            // 发数字；发后语义不变（KeySent，无核验——自动推进未取证）
            let probe = question_probe(st, tool, pid);
            let mut terminal = question_terminal(|| probe("read"), injector, pid, spec);
            match crate::inject::question::run_select_stages(
                *index,
                || poll_question_stage(|| probe("select"), QUESTION_STAGE_POLL_TOTAL_MS),
                &mut terminal,
            ) {
                Ok(_) => {
                    // **发后纯采集**（不核验——自动推进语义不变）：整屏快照随回执
                    // 回传（屏读为准原则的交互后传播面）
                    let snapshot = probe("post")
                        .and_then(|l| crate::inject::question::question_screen_snapshot(&l));
                    QuestionDispatch::SelectDone { screen: snapshot }
                }
                Err(e) => dispatch_abort(e),
            }
        }
        StagePlan::DigitKey {
            own_pos,
            index,
            verify_flip,
            advance_success,
        } => {
            // **反应式切换**（2026-10-05 用户设计：动作键即探针——删除前置焦点
            // 守卫，其探针回车是「每次点选项闪烁两次/点击次数不对」回归的根因）。
            //
            // 常态（焦点在列表行）：数字按**编号**精准切换目标行，一次直达、
            // 零闪烁（opencode 2.0.22 实测：数字与高亮无关）。
            // 异常态（焦点在 own 行）：数字被吃进文字行 → 前后差分检出 →
            // 退格清掉 → 退出键按字段余量分派（空→enter / 有残留→↑，
            // 2026-10-06 用户实测细化；无条件 ↑ 会让空字段永不退出=写入/
            // 删除死循环）→ 重试（有界 own_pos+2，含回绕全覆盖）。
            // 走满 → Toggle: checked=None/verified=false；Select: Failed（诚实）。
            let probe = question_probe(st, tool, pid);
            let target_row = index.unwrap_or(0) + 1;
            let d = match crate::inject::dialect::own_answer_dialect("opencode") {
                Some(d) => d,
                None => {
                    return QuestionDispatch::Failed("方言表缺 opencode 条目".to_string());
                }
            };
            // 污染处置的**等待拍长**（2026-10-06 用户实机定位：SUBMIT_DELAY_MS=150ms
            // 后屏读仍见旧态——删除/退出后 150ms 读屏 = 读旧屏，污染判据与退出键
            // 分派全部失真 → 「写入2删除2」循环。删完/退出后各等 250ms 再读再发）
            const POLLUTION_SETTLE_MS: u64 = 250;
            for _round in 0..=(own_pos + 2) {
                let before = probe("base");
                let before_target = before.as_ref().and_then(|l| {
                    crate::inject::question::opencode_option_checked_at(l, target_row, &d)
                });
                let before_own = before.as_ref().and_then(|l| {
                    crate::inject::question::opencode_single_own_row_content_at(l, *own_pos)
                });
                let _ = &before_own;
                for key in sequence {
                    if let Err(e) = injector.locate_and_send_key_spec(pid, key, spec) {
                        return QuestionDispatch::Failed(e);
                    }
                    // **逐键 settle**（2026-10-05 用户实机定位：无等待读屏=读旧屏
                    // ——翻转/污染全检不出，重试分支永不触发）
                    std::thread::sleep(std::time::Duration::from_millis(
                        crate::inject::families::SUBMIT_DELAY_MS,
                    ));
                }
                // 读屏前最后 settle（TUI 重绘竞态窗口）
                std::thread::sleep(std::time::Duration::from_millis(
                    crate::inject::families::SUBMIT_DELAY_MS,
                ));
                let after = probe("post");
                let Some(after_lines) = after else {
                    break; // 读不到屏：键已发出，无法核验 → 走诚实回执
                };
                let after_target = crate::inject::question::opencode_option_checked_at(
                    &after_lines,
                    target_row,
                    &d,
                );
                // **翻页成功判定**（2026-10-06 18:27 事故定案，必须在污染判定
                // 之前）：单选 select **即交推进**——数字命中后终端停在下一题/
                // Review，before/after 题干不同 = 数字已生效。跨页后 before_own/
                // after_own 属于**不同题**，污染比较全是噪声（18:27 round0 误报
                // 污染 → 退位键落在新题页 → 下一轮数字误选新题 = 「只选第一题
                // 第二题也被选」）。
                let before_head = before
                    .as_ref()
                    .and_then(|l| {
                        crate::inject::question_screen_oc::opencode_question_screen_snapshot(l)
                    })
                    .map(|s| s.heading);
                let after_snap =
                    crate::inject::question_screen_oc::opencode_question_screen_snapshot(
                        &after_lines,
                    );
                let after_head = after_snap.as_ref().map(|s| s.heading.clone());
                let page_changed =
                    matches!((&before_head, &after_head), (Some(b), Some(a)) if b != a);
                if *advance_success && page_changed {
                    return QuestionDispatch::SelectDone { screen: after_snap };
                }
                // Toggle 翻转判定（目标行勾选态前后变化）
                if matches!((before_target, after_target), (Some(b), Some(a)) if b != a) {
                    let screen =
                        crate::inject::question_screen_oc::opencode_question_screen_snapshot(
                            &after_lines,
                        );
                    if *verify_flip {
                        return QuestionDispatch::ToggleDone {
                            checked: after_target,
                            verified: true,
                            screen,
                        };
                    }
                    if *advance_success {
                        return QuestionDispatch::SelectDone { screen };
                    }
                    return QuestionDispatch::KeySent { stage: None };
                }
                // **Select 单选推进判定**：own 行消失（选即提交，弹窗关闭/翻页）
                if *advance_success {
                    let own_before = before
                        .as_ref()
                        .and_then(|l| crate::inject::question::opencode_single_own_row(l))
                        .is_some();
                    let own_after =
                        crate::inject::question::opencode_single_own_row(&after_lines).is_some();
                    if own_before && !own_after {
                        let screen =
                            crate::inject::question_screen_oc::opencode_question_screen_snapshot(
                                &after_lines,
                            );
                        return QuestionDispatch::SelectDone { screen };
                    }
                }
                // **翻页但未按成功收兵**（toggle/未分类）——跨页续发键序全是
                // 噪声，诚实收兵不再发键：toggle=未验证，其他=已发键
                if page_changed {
                    if *verify_flip {
                        return QuestionDispatch::ToggleDone {
                            checked: None,
                            verified: false,
                            screen: None,
                        };
                    }
                    return QuestionDispatch::KeySent { stage: None };
                }
                // **own 行污染判定**：own 行内容变化（数字被吃进文字行）→ 退格清掉
                let after_own = crate::inject::question::opencode_single_own_row_content_at(
                    &after_lines,
                    *own_pos,
                );
                let before_own = before.as_ref().and_then(|l| {
                    crate::inject::question::opencode_single_own_row_content_at(l, *own_pos)
                });
                let mut polluted = false;
                if let (Some(b), Some(a)) = (&before_own, &after_own) {
                    if b != a {
                        polluted = true;
                        let added = a.chars().count().saturating_sub(b.chars().count()).max(1);
                        for _ in 0..added {
                            if let Err(e) =
                                injector.locate_and_send_key_spec(pid, "backspace", spec)
                            {
                                return QuestionDispatch::Failed(e);
                            }
                        }
                        // 删完等一拍再退（250ms；150ms 实机读旧屏——见上等待拍长注）
                        std::thread::sleep(std::time::Duration::from_millis(POLLUTION_SETTLE_MS));
                    }
                }
                // 退出/换位键按**字段余量分派**（2026-10-06 用户实测细化——
                // 「写入2删除2循环」根因：退格后字段已空，单纯 ↑ 不保存不退出
                // → 下一轮数字再被吃 → 原无条件 ↑ 重试永不收敛）：
                // 污染且退格后字段**空**（打前是占位/空）→ **enter** 提交空=
                // 退出文字行（空字段 enter 无内容即交连锁）；字段有**残留**
                // （打前已有内容，退格只清了新增）→ **↑** 保存+退出（残留
                // 原样保留）。无污染（数字未进字段）→ ↑ 维持换位语义。
                let exit_key = if polluted {
                    match &before_own {
                        Some(b) if !b.to_lowercase().contains(d.label) => "up",
                        _ => "enter",
                    }
                } else {
                    "up"
                };
                // **逐轮自报**（闸门 2）：own 行整串 + 污染判定 + 退出键——
                // 「写入2删除2」类循环的每一轮直接可读，不再盲猜
                log::info!(
                    "[digit-guard] own={own_pos} target={target_row} polluted={polluted} \
                     exit={exit_key} before_own={before:?} after_own={after:?}",
                    before = before_own.as_deref().unwrap_or("(无行)"),
                    after = after_own.as_deref().unwrap_or("(无行)"),
                );
                if let Err(e) = injector.locate_and_send_key_spec(pid, exit_key, spec) {
                    return QuestionDispatch::Failed(e);
                }
                std::thread::sleep(std::time::Duration::from_millis(POLLUTION_SETTLE_MS));
            }
            if *verify_flip {
                // 键已发出但未能核验翻转——不谎报（同 claude toggle 读屏失败语义）
                return QuestionDispatch::ToggleDone {
                    checked: None,
                    verified: false,
                    screen: None,
                };
            }
            if *advance_success {
                return QuestionDispatch::SelectDone { screen: None };
            }
            QuestionDispatch::KeySent { stage: None }
        }

        StagePlan::KimiToggle { index } => {
            // **kimi 多选 toggle 标记验证**（2026-10-05 屏读标准补齐，K2/K3 定案）：
            // 数字直选行 toggle（与高亮无关）→ 前后各读一屏（kimi 多选页快照，
            // K2 标记 `[ ]`/`[?]`）→ 目标选项标记翻转 = verified。
            // **Other 编辑态污染防护**（K4：Other 编辑态下数字会打进文本）：
            // Other 行内容变化（free_text 出现/变化）→ 退格清掉 → `↑` 移出 → 重试
            // （有界 4 轮 = Other 编辑行上下可达范围）；走满 → 不谎报。
            let probe = question_probe(st, tool, pid);
            let digit = format!("{}", index + 1);
            // 一次屏读双份消费：原始行作轮询基准，快照作翻转/污染判定
            let before_lines = probe("pre");
            let before = before_lines
                .as_ref()
                .and_then(|l| crate::inject::question_screen_oc::kimi_question_screen_snapshot(l));
            for _round in 0..=4 {
                // 发数字（kimi 数字直选 = 编号行 toggle，与高亮无关）
                if let Err(e) = injector.locate_and_send_key_spec(pid, &digit, spec) {
                    return QuestionDispatch::Failed(e);
                }
                // **有界轮询等屏面变化**（2026-10-06 升级：旧形态发键后固定睡 150ms
                // 读一拍——重绘慢时读到旧屏误走 ↓ 重试，把已勾上的项翻回去；机理与
                // SingleKey 臂误报同源）。变化判据 = 整屏与基准不同（快照级翻转/污染
                // 判定在下方消费拿到的那一拍屏）；读不到屏 → 走不谎报回执。
                let after_lines = match &before_lines {
                    Some(b) => {
                        let rounds = crate::inject::timing::poll_rounds(
                            crate::inject::timing::DIGIT_VERIFY_POLL_TOTAL_MS,
                        );
                        match poll_screen_changed(
                            &probe,
                            "post",
                            b,
                            rounds,
                            crate::inject::timing::POLL_STEP_MS,
                        ) {
                            ScreenChange::Changed(lines) => Some(lines),
                            other => {
                                if matches!(other, ScreenChange::Unchanged) {
                                    // 窗尽原样：本拍数字确实未生效 → ↓ 换位重试（外层有界）
                                    if let Err(e) =
                                        injector.locate_and_send_key_spec(pid, "down", spec)
                                    {
                                        return QuestionDispatch::Failed(e);
                                    }
                                    continue;
                                }
                                None // Unreadable → 快照不可读 → 走不谎报回执
                            }
                        }
                    }
                    None => None,
                };
                let after = after_lines.and_then(|l| {
                    crate::inject::question_screen_oc::kimi_question_screen_snapshot(&l)
                });
                // Other 行污染（K4：Other 编辑态下数字会打进文本）：free_text 出现/变化 → 退格清掉
                if let (Some(b), Some(a)) = (&before, &after) {
                    if b.free_text != a.free_text {
                        if let Err(e) = injector.locate_and_send_key_spec(pid, "backspace", spec) {
                            return QuestionDispatch::Failed(e);
                        }
                        if let Err(e) = injector.locate_and_send_key_spec(pid, "up", spec) {
                            return QuestionDispatch::Failed(e);
                        }
                        continue;
                    }
                }
                // 目标选项标记翻转 → 完成
                if let (Some(b), Some(a)) = (&before, &after) {
                    let bt = b.checked.get(*index);
                    let at = a.checked.get(*index);
                    if bt == at && bt != Some(&Some(true)) {
                        // 未翻转且非刚勾上 → ↓ 换位重试（有界）
                        if let Err(e) = injector.locate_and_send_key_spec(pid, "down", spec) {
                            return QuestionDispatch::Failed(e);
                        }
                        continue;
                    }
                    let screen = after.as_ref().map(|_| ());
                    let _ = screen;
                    return QuestionDispatch::ToggleDone {
                        checked: at.copied().flatten(),
                        verified: bt != at,
                        screen: None, // kimi 多选页快照经 ToggleDone.screen 契约回传（QuestionScreenSnapshot 类型另批统一）
                    };
                }
                break; // 快照不可读 → 走不谎报回执
            }
            QuestionDispatch::ToggleDone {
                checked: None,
                verified: false,
                screen: None,
            }
        }
        StagePlan::CodexToggle { target } => {
            // **codex 多选 toggle 高亮定位 + Space**（2026-10-05 屏读标准补齐，
            // C7：`? ` 前缀 = 唯一可读高亮；C2：Space = 选中不前进）：
            // 读当前高亮行 → ↓/↑ 逐步走位（每步重读验证到位）→ 到达目标行 →
            // Space。notes 编辑态在场 → 拒绝（会污染备注）。
            let probe = question_probe(st, tool, pid);
            if let Some(lines) = probe("pre") {
                let lower: Vec<String> = lines.iter().map(|l| l.to_lowercase()).collect();
                if lower
                    .iter()
                    .any(|l| l.contains(crate::inject::question::CODEX_NOTES_OPENED_FOOTER))
                {
                    return QuestionDispatch::Failed(
                        "备注编辑器仍开启（footer「tab or esc to clear notes」在场）——请先在终端完成（enter 提交）或清除（esc）备注后再作答选项".to_string(),
                    );
                }
            }
            for _round in 0..=20 {
                let cur =
                    probe("hl").and_then(|l| crate::inject::question::codex_highlight_row(&l));
                match cur {
                    Some(hl) if hl == *target => {
                        // 到达目标行 → Space 选中
                        if let Err(e) = injector.locate_and_send_key_spec(pid, "space", spec) {
                            return QuestionDispatch::Failed(e);
                        }
                        return QuestionDispatch::KeySent { stage: None };
                    }
                    Some(hl) if hl < *target => {
                        if let Err(e) = injector.locate_and_send_key_spec(pid, "down", spec) {
                            return QuestionDispatch::Failed(e);
                        }
                    }
                    Some(_) => {
                        if let Err(e) = injector.locate_and_send_key_spec(pid, "up", spec) {
                            return QuestionDispatch::Failed(e);
                        }
                    }
                    None => {
                        return QuestionDispatch::Failed(
                            "读不到高亮行（`? ` 前缀缺席）——已中止；请人工核对终端".to_string(),
                        );
                    }
                }
            }
            QuestionDispatch::Failed(
                "高亮定位走满预算仍未到达目标选项——已中止；请人工核对终端".to_string(),
            )
        }
        StagePlan::OpencodeAdvance { tabs, direction } => {
            // **切题到达验证**（2026-10-05 屏读标准补齐）：tab 前后各读一屏——
            // 完全相同 = tab 未生效（键被吞/焦点异常）→ Failed 可重试；有变化 =
            // 到达 → AdvanceDone 带到达后快照（确认卡摘要同步终端真相的通道）。
            // 读不到屏 → 保持既有盲发行为（不误报）。
            let probe = question_probe(st, tool, pid);
            let before = probe("adv-pre");
            for _ in 0..*tabs {
                if let Err(e) = injector.locate_and_send_key_spec(pid, "tab", spec) {
                    return QuestionDispatch::Failed(e);
                }
                std::thread::sleep(std::time::Duration::from_millis(
                    crate::inject::families::SUBMIT_DELAY_MS,
                ));
            }
            let after = probe("adv-post");
            if let (Some(b), Some(a)) = (&before, &after) {
                if b == a {
                    return QuestionDispatch::Failed(
                        "tab 未生效（屏面未变化）——请人工核对终端后重试".to_string(),
                    );
                }
            }
            let snapshot = after.as_ref().and_then(|l| {
                crate::inject::question_screen_oc::opencode_question_screen_snapshot(l)
            });
            QuestionDispatch::AdvanceDone {
                advanced: true,
                direction: *direction,
                snapshot,
            }
        }
        StagePlan::SingleKey => {
            // **codex 备注编辑器守卫**（2026-10-05；#80 收口）：codex 的 SingleKey
            // 承载单选 select（数字直选即交）与 cancel（esc 中断回合）——备注编辑器
            // 开启时数字会写进备注，检出即拒（esc 同守卫拦截，保守不发）。
            if tool == "codex" {
                let probe = question_probe(st, tool, pid);
                if let Err(e) = crate::inject::question::codex_ensure_notes_closed(probe("guard")) {
                    return dispatch_abort(e);
                }
            }
            // **后置屏读到达验证**（2026-10-05 屏读标准补齐——kimi/codex select）：
            // kimi 数字+enter 后终端推进到 Review 汇总屏；codex 数字即答后弹窗
            // 推进。**2026-10-06 升级为有界轮询**（用户实机 bug：单拍比对发键后
            // 立即读屏，TUI 未及重绘 → 前后两屏原样 → 误报「按键未生效」，用户
            // 重试反把勾选翻回去；D20 同款机理）。发键 → 等待+逐拍读屏比对，
            // 屏面变化即停；窗尽原样 → Failed 可重试。读不到屏 → 保持既有盲发
            // 行为（不误报）。
            let pre_select = if tool == "kimi" || tool == "codex" {
                let probe = question_probe(st, tool, pid);
                probe("pre-select")
            } else {
                None
            };
            // 逐键投递；首错即停（半途失败不可盲目重试全序列——已发键已生效，
            // 前端按 failed{error} 提示用户核对终端状态后重试）
            for key in sequence {
                if let Err(e) = injector.locate_and_send_key_spec(pid, key, spec) {
                    return QuestionDispatch::Failed(e);
                }
            }
            if tool == "kimi" {
                log::info!("kimi-SingleKey 路径标记：sequence={sequence:?}");
            }
            if (tool == "kimi" || tool == "codex") && !sequence.is_empty() {
                if let Some(pre) = &pre_select {
                    let probe = question_probe(st, tool, pid);
                    let rounds = crate::inject::timing::poll_rounds(
                        crate::inject::timing::DIGIT_VERIFY_POLL_TOTAL_MS,
                    );
                    if let ScreenChange::Unchanged = poll_screen_changed(
                        &probe,
                        "post-select",
                        pre,
                        rounds,
                        crate::inject::timing::POLL_STEP_MS,
                    ) {
                        return QuestionDispatch::Failed(
                            "按键未生效（屏面未变化）——请人工核对终端后重试".to_string(),
                        );
                    }
                }
            }
            // **kimi 单选 select 落点校验 + 回拉**（2026-10-07 用户定案）：单选数字
            // = 选中 + 自动推进，TUI 可能**跳过已答题**——落点不定（下一题/更后/
            // Review）。校验落点 == 预期（q_idx+1）；不符 → ← 逐格拉回（有界）；
            // Review 在场（全答完）= 合法终点。多选留原页不适用本段。
            if tool == "kimi" && payload_questions.len() > 1 && expected_idx.is_some() {
                let probe = question_probe(st, tool, pid);
                let mut navs = 0u32;
                let rounds = crate::inject::timing::poll_rounds(
                    crate::inject::timing::QUESTION_STAGE_POLL_TOTAL_MS,
                );
                for round in 0..rounds.max(1) {
                    std::thread::sleep(std::time::Duration::from_millis(
                        crate::inject::families::SUBMIT_DELAY_MS,
                    ));
                    let lines = match probe("select-landing") {
                        Some(l) => l,
                        None => break,
                    };
                    if crate::inject::question::kimi_review_present(&lines) {
                        log::info!("kimi 单选落点：全答完直达 Review → 合法终点");
                        break;
                    }
                    let cur_idx = crate::inject::question::kimi_sheet_question_idx(
                        &lines,
                        &payload_questions,
                    );
                    match cur_idx {
                        Some(i) if i == q_idx + 1 => {
                            log::info!("kimi 单选落点：第 {round} 拍落在预期题 {} ✓", q_idx + 1);
                            break;
                        }
                        _ => {
                            if navs < 8 {
                                navs += 1;
                                log::info!(
                                    "kimi 单选落点第 {round} 拍：cur={cur_idx:?} exp={} → ← 拉回",
                                    q_idx + 1
                                );
                                if let Err(e) = injector.locate_and_send_key_spec(pid, "left", spec)
                                {
                                    return QuestionDispatch::Failed(e);
                                }
                                continue;
                            }
                            break;
                        }
                    }
                }
            }
            QuestionDispatch::KeySent { stage: None }
        }
        StagePlan::Submit { max_down_steps } => {
            // 三段（+回执）：提交屏在场 → 闭环走位 → 回车 → Review 屏 → 确认 → 终态。
            // **每段都在发键前屏读**；轮询/读屏全部经 `RemoteState.screen_probe` 缝。
            let probe = question_probe(st, tool, pid);
            let mut terminal = question_terminal(|| probe("read"), injector, pid, spec);
            let out = crate::inject::question::run_submit_stages(
                || poll_question_stage(|| probe("submit-row"), QUESTION_STAGE_POLL_TOTAL_MS),
                || poll_review_stage(|| probe("review"), QUESTION_STAGE_POLL_TOTAL_MS),
                || poll_receipt_stage(|| probe("receipt"), QUESTION_STAGE_POLL_TOTAL_MS),
                &mut terminal,
                *max_down_steps,
            );
            match out {
                Ok(o) => QuestionDispatch::StageDone {
                    stage: QUESTION_STAGE_RECEIPT,
                    receipt_seen: o.receipt_seen,
                    review_reached: false,
                    advanced: false,
                },
                // **中止分类**（复评 F6-2）：屏读形态不符 → Aborted（带段名）；
                // 投递失败 → Failed（**不带** aborted——语义等同批次丙的投递失败，
                // 用户要做的是查通道而不是查终端形态）
                Err(e) => dispatch_abort(e),
            }
        }
        StagePlan::ClaudeToggle { target } => {
            // 闭环切勾：题屏在场 → 方向键走位（每步复核）→ 空格 → 屏读校验翻转。
            // 轮询/读屏全部经 `RemoteState.screen_probe` 缝（与 Submit 段同装配）。
            let probe = |stage: &'static str| -> Option<Vec<String>> {
                (st.screen_probe)(tool, pid).or_else(|| {
                    log::debug!("问答切勾阶段机：{stage} 段屏读不可用（tool={tool} pid={pid}）");
                    None
                })
            };
            let mut terminal = crate::inject::mode::Closures {
                read: || probe("read"),
                send: |key: &str| {
                    let r = injector.locate_and_send_key_spec(pid, key, spec);
                    if r.is_ok() {
                        std::thread::sleep(std::time::Duration::from_millis(
                            crate::inject::families::SUBMIT_DELAY_MS,
                        ));
                    }
                    r
                },
                settle: || {
                    std::thread::sleep(std::time::Duration::from_millis(
                        crate::inject::families::SUBMIT_DELAY_MS,
                    ))
                },
            };
            let out = {
                // 首段轮询三态（2026-10-02 观测面）：「整窗读不到屏」与「屏在但形态
                // 不符」分开报——后者带屏面摘要回执（证据自带失败，闸门 2）。接受判据 =
                // 题屏形态可解析（页签栏锚覆盖单选子题）；题目身份不在过滤面：手动切题
                // 后表单同样可解析，须由阶段机内的身份闸拦下。
                match poll_question_screen(
                    || probe("toggle-row"),
                    |l| !crate::inject::question::parse_question_rows(l).is_empty(),
                    QUESTION_STAGE_POLL_TOTAL_MS,
                ) {
                    QuestionScreenPoll::Ready(lines) => {
                        // **数字直选能力自适应**（2026-10-03）：按 (tool, cli_version)
                        // 取开关传入；编排探测/降级后写回（Unknown 首探、Supported 失
                        // 效降级——见 capability 模块文档）
                        let ver = crate::inject::approve::cached_cli_version(tool)
                            .unwrap_or_default();
                        let digit = crate::inject::capability::digit_toggle_in(
                            &st.capability_table,
                            tool,
                            &ver,
                        );
                        let out = crate::inject::question::run_toggle_stages(
                            *target,
                            expected_question,
                            || Ok(Some(lines.clone())),
                            &mut terminal,
                            digit,
                        );
                        if let Some(new_cap) = out.as_ref().ok().and_then(|o| o.digit_result)
                        {
                            crate::inject::capability::set_digit_toggle_in(
                                &st.capability_table,
                                tool,
                                &ver,
                                new_cap,
                            );
                        }
                        out
                    }
                    QuestionScreenPoll::NoScreen => Err(crate::inject::question::StageAbort::screen(
                        "INJECT_SCREEN_ABORT: 读不到问答屏（屏读窗尽或不可用）——已中止，未发任何键；请人工核对终端",
                    )),
                    QuestionScreenPoll::Unparseable(last) => {
                        Err(crate::inject::question::StageAbort::screen(format!(
                            "屏读正常但解析不出问答选项块（屏面形态与已知题屏不符）——已中止，未发任何键；请人工核对终端。屏面摘要：{}",
                            screen_digest(&last)
                        )))
                    }
                }
            };
            match out {
                Ok(o) => {
                    // **屏读快照**（屏读为准）：切勾后整屏采集——TS 行内容随回执回传
                    let snapshot = probe("snapshot")
                        .and_then(|l| crate::inject::question::question_screen_snapshot(&l));
                    QuestionDispatch::ToggleDone {
                        checked: o.checked_now,
                        verified: o.verified,
                        screen: snapshot,
                    }
                }
                Err(e) => dispatch_abort(e),
            }
        }
        StagePlan::ClaudeAdvance { direction } => {
            // 多题切题（2026-10-02 ←/→ 双向导航）：发 `→`/`←` + 读屏分类
            //（题干区变化 / Review）。
            let probe = question_probe(st, tool, pid);
            let mut terminal = question_terminal(|| probe("read"), injector, pid, spec);
            let out = {
                // 首段轮询三态（2026-10-02 观测面）：接受判据 = advance_stage_screen_ready
                //（Review 就绪 ∨ 有推进行 ∨ 可解析出题屏——页签栏锚覆盖单选子题）。
                match poll_question_screen(
                    || probe("advance"),
                    crate::inject::question::advance_stage_screen_ready,
                    QUESTION_STAGE_POLL_TOTAL_MS,
                ) {
                    QuestionScreenPoll::Ready(lines) => {
                        crate::inject::question::run_advance_stages(
                            || Ok(Some(lines.clone())),
                            &mut terminal,
                            *direction,
                        )
                    }
                    QuestionScreenPoll::NoScreen => Err(crate::inject::question::StageAbort::screen(
                        "INJECT_SCREEN_ABORT: 切题前读不到问答屏（屏读窗尽或不可用）——已中止，未发任何键；请人工核对终端",
                    )),
                    QuestionScreenPoll::Unparseable(last) => {
                        Err(crate::inject::question::StageAbort::screen(format!(
                            "切题前屏读正常但无可行动形态（无推进行、非题屏、非 Review）——已中止，未发任何键；请人工核对终端。屏面摘要：{}",
                            screen_digest(&last)
                        )))
                    }
                }
            };
            match out {
                Ok(o) if o.advanced => {
                    // **屏读快照**（卡面状态权威源）：切题后新题屏的勾选态/自由作答
                    // 随回执回传纠偏（fresh read——重绘已由分类段轮询等到）。
                    // advanced=false（已在 Review 零按键）→ 跳过读屏（M7）
                    let snapshot = probe("snapshot")
                        .and_then(|l| crate::inject::question::question_screen_snapshot(&l));
                    QuestionDispatch::AdvanceDone {
                        advanced: o.advanced,
                        direction: *direction,
                        snapshot,
                    }
                }
                Ok(o) => QuestionDispatch::AdvanceDone {
                    advanced: o.advanced,
                    direction: *direction,
                    snapshot: None,
                },
                Err(e) => dispatch_abort(e),
            }
        }
        StagePlan::ClaudeMultiFreeText { overwrite } => {
            let Some(text) = free_text else {
                // 防御：FreeText 计划却没带文本（参数校验已拦 400，不可达）
                return QuestionDispatch::Failed("自由作答缺少文本".to_string());
            };
            let probe = question_probe(st, tool, pid);
            let mut terminal = free_text_terminal(|| probe("read"), injector, pid, spec);
            let out = crate::inject::question::run_multi_select_free_text_stages(
                text,
                *overwrite,
                // 首段轮询三态（评审 I5：二态过滤会把「屏面在但形态不符」重新并进
                // 「读不到问答屏」——该观测面教训见 toggle 路径的三态改造）。接受判据
                // = FreeText 行在场；形态不符中止带屏面摘要。
                || {
                    match poll_question_screen(
                        || probe("free-row"),
                        |l| {
                            crate::inject::question::parse_question_rows(l)
                                .iter()
                                .any(|r| {
                                    r.kind == crate::inject::question::QuestionRowKind::FreeText
                                })
                        },
                        QUESTION_STAGE_POLL_TOTAL_MS,
                    ) {
                        QuestionScreenPoll::Ready(lines) => Ok(Some(lines)),
                        QuestionScreenPoll::NoScreen => Ok(None),
                        QuestionScreenPoll::Unparseable(last) => Err(format!(
                            "自由作答：屏读正常但解析不出「Type something」行——已中止，未发任何键。屏面摘要：{}",
                            screen_digest(&last)
                        )),
                    }
                },
                &mut terminal,
            );
            match out {
                Ok(o) => QuestionDispatch::MultiFreeTextDone {
                    text: o.screen_text,
                    checked: o.screen_checked,
                },
                Err(e) => dispatch_abort(e),
            }
        }
        StagePlan::FreeText => {
            let Some(text) = free_text else {
                // 防御：FreeText 计划却没带文本（参数校验已拦 400，不可达）
                return QuestionDispatch::Failed("自由作答缺少文本".to_string());
            };
            let probe = question_probe(st, tool, pid);
            let mut terminal = free_text_terminal(|| probe("read"), injector, pid, spec);
            let out = crate::inject::question::run_free_text_stages(
                text,
                || poll_question_stage(|| probe("free-row"), QUESTION_STAGE_POLL_TOTAL_MS),
                || poll_receipt_stage(|| probe("free-receipt"), QUESTION_STAGE_POLL_TOTAL_MS),
                &mut terminal,
            );
            match out {
                Ok(o) => QuestionDispatch::StageDone {
                    stage: QUESTION_STAGE_FREE_TEXT,
                    receipt_seen: o.receipt_seen,
                    review_reached: false,
                    advanced: false,
                },
                Err(e) => dispatch_abort(e),
            }
        }
        // ===== 批次戊 E4：kimi 多选/多题提交阶段机 =====
        StagePlan::KimiAdvance { direction } => {
            // **kimi 切题**（2026-10-06，2.1.1 活体定案）：题页 `→`/tab = 进
            // Review/下一题，`←` = 上一题/Review 返回修改（→ 已选行保留高亮、
            // (✓) 撤销）。单键投递 + **屏读到达验证**（poll_screen_changed：键
            // 生效必带来页切换/高亮移动 → 屏面变化；首题 `←` TUI 不动 → 窗尽
            // Unchanged → 如实 Failed 可重试）；到达后快照随回执回传（卡面
            // heading/checked 对位，快照解析不出 = None 如实）。
            // **前置：编辑态检查**（2026-10-07 用户指令，通用逻辑）：光标停在
            // Other 编辑行时 ←/→ 被编辑器吞掉（切题无效）→ 先发 ↑ 离开编辑行
            // （回到选项区）→ 屏读确认非编辑态 → 才发切题键。
            let probe = question_probe(st, tool, pid);
            if let Some(pre) = probe("adv-pre-edit") {
                if crate::inject::question::kimi_editor_mode(&pre) {
                    if let Err(e) = injector.locate_and_send_key_spec(pid, "up", spec) {
                        return QuestionDispatch::Failed(e);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(
                        crate::inject::families::SUBMIT_DELAY_MS,
                    ));
                    if let Some(post) = probe("adv-post-edit") {
                        if crate::inject::question::kimi_editor_mode(&post) {
                            return QuestionDispatch::Failed(
                                "当前在文字编辑行且 ↑ 未退出编辑态——切题无效，请人工核对终端"
                                    .to_string(),
                            );
                        }
                    }
                }
            }
            let key = match direction {
                crate::inject::question::NavDirection::Next => "right",
                crate::inject::question::NavDirection::Prev => "left",
            };
            let before = probe("adv-pre");
            if let Err(e) = injector.locate_and_send_key_spec(pid, key, spec) {
                return QuestionDispatch::Failed(e);
            }
            if let Some(b) = &before {
                let rounds = crate::inject::timing::poll_rounds(
                    crate::inject::timing::DIGIT_VERIFY_POLL_TOTAL_MS,
                );
                if let ScreenChange::Unchanged = poll_screen_changed(
                    &probe,
                    "adv-post",
                    b,
                    rounds,
                    crate::inject::timing::POLL_STEP_MS,
                ) {
                    return QuestionDispatch::Failed(format!(
                        "按键 {key} 未生效（屏面未变化——可能已在边界页）——请人工核对终端后重试"
                    ));
                }
            }
            let snapshot = probe("adv-snapshot")
                .and_then(|l| crate::inject::question_screen_oc::kimi_question_screen_snapshot(&l));
            QuestionDispatch::AdvanceDone {
                advanced: true,
                direction: *direction,
                snapshot,
            }
        }
        StagePlan::KimiSubmit => {
            let probe = question_probe(st, tool, pid);
            let mut terminal = crate::inject::mode::Closures {
                read: || probe("read"),
                send: |key: &str| {
                    let r = injector.locate_and_send_key_spec(pid, key, spec);
                    if r.is_ok() {
                        std::thread::sleep(std::time::Duration::from_millis(
                            crate::inject::families::SUBMIT_DELAY_MS,
                        ));
                    }
                    r
                },
                settle: || {
                    std::thread::sleep(std::time::Duration::from_millis(
                        crate::inject::families::SUBMIT_DELAY_MS,
                    ))
                },
            };
            let out = crate::inject::question::run_kimi_submit_stages(
                || probe("kimi-initial"),
                || poll_question_stage(|| probe("kimi-review"), QUESTION_STAGE_POLL_TOTAL_MS),
                || poll_receipt_stage(|| probe("kimi-receipt"), QUESTION_STAGE_POLL_TOTAL_MS),
                &mut terminal,
            );
            log::info!(
                "kimi-freeText 键序列={:?} receipt_seen={:?}",
                out.as_ref().ok().map(|o| o.sent_keys.clone()),
                out.as_ref().ok().map(|o| o.receipt_seen)
            );
            match out {
                Ok(o) => QuestionDispatch::StageDone {
                    stage: QUESTION_STAGE_RECEIPT,
                    receipt_seen: o.receipt_seen,
                    review_reached: false,
                    advanced: false,
                },
                Err(e) => dispatch_abort(e),
            }
        }
        // ===== 批次戊 E4：kimi Other 自由作答阶段机 =====
        StagePlan::KimiFreeText {
            overwrite,
            multi_question,
            multi_select,
        } => {
            let Some(text) = free_text else {
                return QuestionDispatch::Failed("自由作答缺少文本".to_string());
            };
            log::info!(
                "kimi-freeText 路径标记：overwrite={overwrite} multi_question={multi_question} multi_select={multi_select} text_len={}",
                text.chars().count()
            );
            let probe = question_probe(st, tool, pid);
            let mut terminal = free_text_terminal(|| probe("read"), injector, pid, spec);
            let out = crate::inject::question::run_kimi_free_text_stages(
                text,
                *overwrite,
                *multi_question,
                payload_questions,
                expected_idx,
                *multi_select,
                || probe("kimi-other"),
                || poll_question_stage(|| probe("kimi-review"), QUESTION_STAGE_POLL_TOTAL_MS),
                || poll_receipt_stage(|| probe("kimi-receipt"), QUESTION_STAGE_POLL_TOTAL_MS),
                &mut terminal,
            );
            match out {
                Ok(o) => QuestionDispatch::StageDone {
                    stage: QUESTION_STAGE_FREE_TEXT,
                    receipt_seen: o.receipt_seen,
                    review_reached: o.review_reached,
                    advanced: o.advanced,
                },
                Err(e) => dispatch_abort(e),
            }
        }
        StagePlan::CodexFreeText { overwrite } => {
            // **codex notes 链复活**（2026-10-10 复验接线）：0.162.1 四取样全通——
            // 落卷实锤 N1（走位 Other + tab + 打字 + enter）/ N2（ensure 路径）/
            // N3（覆盖双 tab）/ N4（esc 红线）；编排内每步屏读核验（footer 翻转 /
            // 文本上屏——后者是 0.160.0「静默丢失」形态的复防线）。形态门（单题卡）
            // 在端点把守，进不到这里的都是单题形态。
            let Some(text) = free_text else {
                return QuestionDispatch::Failed("自由作答缺少文本".to_string());
            };
            log::info!(
                "codex-notes 路径标记：overwrite={overwrite} text_len={}",
                text.chars().count()
            );
            let probe = question_probe(st, tool, pid);
            let mut terminal =
                free_text_terminal(|| probe("codex-notes-read"), injector, pid, spec);
            let out = crate::inject::question::run_codex_notes_stages(
                q_idx,
                payload_questions.len(),
                text,
                *overwrite,
                || poll_question_stage(|| probe("codex-notes-poll"), QUESTION_STAGE_POLL_TOTAL_MS),
                &mut terminal,
            );
            log::info!(
                "codex-notes 键序列={:?} receipt_seen={:?}",
                out.as_ref().ok().map(|o| o.sent_keys.clone()),
                out.as_ref().ok().map(|o| o.receipt_seen)
            );
            match out {
                Ok(o) => QuestionDispatch::StageDone {
                    stage: QUESTION_STAGE_FREE_TEXT,
                    receipt_seen: o.receipt_seen,
                    review_reached: o.review_reached,
                    advanced: o.advanced,
                },
                Err(e) => dispatch_abort(e),
            }
        }
        StagePlan::CodexSelect { index } => {
            // **codex 单选 select 阶段机**（设计 §3.2/§3.3）：入口闸读屏 + 身份闸
            // （屏上题号须与手机卡对位，q_idx = 0 起当前题号——与 kimi 单选臂同源；
            // 评审 P2-10 追加题数交叉核对：屏上问卷总数须与载荷题数一致）
            // + 非末题数字直选基线变化轮询 / 末题 j/k 走位归零双验提交；到达帧快照随
            // 回执回传（屏读为准）。
            let probe = question_probe(st, tool, pid);
            let mut terminal =
                question_terminal(|| probe("codex-select-read"), injector, pid, spec);
            match crate::inject::question::run_codex_select_stages(
                q_idx,
                payload_questions.len(),
                *index,
                || poll_question_stage(|| probe("codex-select-poll"), QUESTION_STAGE_POLL_TOTAL_MS),
                &mut terminal,
            ) {
                Ok(out) => {
                    let screen = probe("post").and_then(|l| {
                        crate::inject::question_screen_oc::codex_question_screen_snapshot(&l)
                    });
                    QuestionDispatch::CodexSelectDone {
                        screen,
                        reanswered: out.reanswered,
                        already_submitted: out.already_submitted,
                    }
                }
                Err(e) => dispatch_abort(e),
            }
        }
        StagePlan::CodexAdvance { direction } => {
            // **codex 切题阶段机**（设计 §3.5）：h/l（Prev/Next，底料 §1 键序更正
            // ——箭头族无效）发键 → 屏读核验题号变化；环形语义透传（末→首也算到达）；
            // 单题 h/l 无效果 → NoEffect → Failed「未生效，可重试」。
            let probe = question_probe(st, tool, pid);
            let mut terminal = question_terminal(|| probe("codex-adv-read"), injector, pid, spec);
            match crate::inject::question::run_codex_advance_stages(
                *direction,
                || poll_question_stage(|| probe("codex-adv-poll"), QUESTION_STAGE_POLL_TOTAL_MS),
                &mut terminal,
            ) {
                Ok(crate::inject::question::CodexAdvanceOutcome::Arrived) => {
                    let screen = probe("post").and_then(|l| {
                        crate::inject::question_screen_oc::codex_question_screen_snapshot(&l)
                    });
                    QuestionDispatch::CodexAdvanceDone {
                        direction: *direction,
                        screen,
                    }
                }
                Ok(crate::inject::question::CodexAdvanceOutcome::NoEffect) => {
                    QuestionDispatch::Failed(
                        "codex 切题未生效（单题或屏未变化）——可重试".to_string(),
                    )
                }
                Err(e) => dispatch_abort(e),
            }
        }
        // ===== 批次戊 E6：opencode own answer 阶段机 =====
        StagePlan::OpencodeOwnAnswer { overwrite } => {
            let Some(text) = free_text else {
                return QuestionDispatch::Failed("自由作答缺少文本".to_string());
            };
            let probe = question_probe(st, tool, pid);
            let mut terminal = free_text_terminal(|| probe("read"), injector, pid, spec);
            let out = crate::inject::question::run_opencode_own_answer_stages(
                text,
                *overwrite,
                || poll_receipt_stage(|| probe("oc-receipt"), QUESTION_STAGE_POLL_TOTAL_MS),
                &mut terminal,
            );
            match out {
                // 2026-10-05 F3：回执带**屏读真值**（该行屏上文本+勾选态——卡面权威
                // 源=屏读，与 claude 多选自由作答同形；前端零改动消费）
                Ok(o) => QuestionDispatch::MultiFreeTextDone {
                    text: o.screen_text,
                    checked: o.screen_checked,
                },
                Err(e) => dispatch_abort(e),
            }
        }
        // ===== 批次戊 E6：opencode 多选提交阶段机（2026-09-23 接线）=====
        StagePlan::OpencodeSubmit => {
            let probe = question_probe(st, tool, pid);
            let mut terminal = crate::inject::mode::Closures {
                read: || probe("read"),
                send: |key: &str| {
                    let r = injector.locate_and_send_key_spec(pid, key, spec);
                    if r.is_ok() {
                        std::thread::sleep(std::time::Duration::from_millis(
                            crate::inject::families::SUBMIT_DELAY_MS,
                        ));
                    }
                    r
                },
                settle: || {
                    std::thread::sleep(std::time::Duration::from_millis(
                        crate::inject::families::SUBMIT_DELAY_MS,
                    ))
                },
            };
            let out = crate::inject::question::run_opencode_submit_stages(
                // 首段「Confirm 已在场判读」的单次读屏——与编排内的发键后读屏同缝
                || probe("oc-initial"),
                || poll_question_stage(|| probe("oc-confirm"), QUESTION_STAGE_POLL_TOTAL_MS),
                || poll_receipt_stage(|| probe("oc-receipt"), QUESTION_STAGE_POLL_TOTAL_MS),
                &mut terminal,
            );
            log::info!(
                "kimi-freeText 键序列={:?} receipt_seen={:?}",
                out.as_ref().ok().map(|o| o.sent_keys.clone()),
                out.as_ref().ok().map(|o| o.receipt_seen)
            );
            match out {
                Ok(o) => QuestionDispatch::StageDone {
                    stage: QUESTION_STAGE_RECEIPT,
                    receipt_seen: o.receipt_seen,
                    review_reached: false,
                    advanced: false,
                },
                Err(e) => dispatch_abort(e),
            }
        }
    }
}

/// 阶段机中止 → 分派结果（**分类的单点**：见 `inject::question::StageAbort`）。
///
/// 屏读形态不符 → [`QuestionDispatch::Aborted`]（回执 `failed{aborted:true, stage}`）；
/// 投递失败 → [`QuestionDispatch::Failed`]（回执 `failed{error}`，**不带** aborted，
/// 审计 `failed:<e>`——与批次丙的失败口径逐字一致）。
fn dispatch_abort(e: crate::inject::question::StageAbort) -> QuestionDispatch {
    use crate::inject::question::StageAbortKind;
    match e.kind {
        StageAbortKind::Screen => QuestionDispatch::Aborted {
            stage: stage_from_abort(&e.message),
            error: e.message,
        },
        StageAbortKind::Delivery => QuestionDispatch::Failed(e.message),
    }
}

/// 剥中止文案的错误码前缀（`INJECT_DELIVERY_FAIL: `/`INJECT_SCREEN_ABORT: `），
/// 返回码后原文——段名判定的统一入口（见 [`stage_from_abort`] 头注释）。
fn strip_inject_code(err: &str) -> &str {
    for prefix in ["INJECT_DELIVERY_FAIL: ", "INJECT_SCREEN_ABORT: "] {
        if let Some(rest) = err.strip_prefix(prefix) {
            return rest;
        }
    }
    err
}

/// **中止段名反推**（回执 `stage` 字段；纯函数，可测）。
///
/// 依据 = 阶段机各段的中止文案里点名的**关键判据词**（那些文案是面向用户的，词面
/// 稳定且与判据一一对应；比按键计数更直接——按键计数在「还没发键就中止」的段上
/// 区分不出来）。反推不出 → 用 `submit-row`/`free-row` 这类**最靠前的段**兜底
/// （宁可粗，不编假精度）。
fn stage_from_abort(err: &str) -> &'static str {
    // 错误码迁移（#123/#158）后中止文案可能带 INJECT_* 码前缀——判定锚定的是
    // 码后原文（本函数只做段名分类，回执 error 字段仍携码原样上屏）。先剥前缀，
    // 带码与不带码两种输入统一走同一判据，后人补码/漏码都不再打断分类。
    let err = strip_inject_code(err);
    // 身份核验中止（2026-09-26 评审 I1 回执面）：文案里的「手动切题」是在描述用户的
    // 操作、不是中止发生在切题段——必须先于切题臂匹配，否则切勾失败被误标 advance。
    if err.contains("手机卡片不一致") {
        return QUESTION_STAGE_TOGGLE;
    }
    // **codex 中止段名映射**（评审 P2-7，先于切题臂与切勾臂——codex 文案含「切题/
    // 空格」等词会被下方通用臂误收）。判据 = 文案前缀的编排点名（`run_codex_select_
    // stages` / `run_codex_advance_stages` 各中止文案的首词）：
    // - `codex 切题` → 切题链（advance）；
    // - `codex 单选` / `codex 末题` / `codex：`（无段名的入口闸/身份闸中止）→
    //   select 链（"select"，与 CodexSelectDone 成功回执的 stage 同名）。
    // 注意 `codex 末题：空格后未归零…` 含「空格」——若被通用切勾臂（「空格」词）
    // 收走会误标 toggle-row，故本臂必须在前。
    if err.contains("codex 切题") {
        return QUESTION_STAGE_ADVANCE;
    }
    // codex notes 链（2026-10-10 复活批）：中止文案以「codex 备注」点名——归
    // free-row 段（其文案含「未发提交键」会被下方通用提交臂误收进 submit-row，
    // 实机 18:00 审计误标教训，本臂必须在通用臂之前）
    if err.starts_with("codex 备注") {
        return QUESTION_STAGE_FREE_ROW;
    }
    if err.starts_with("codex 单选")
        || err.starts_with("codex 末题")
        || err.starts_with("codex：")
        || err.starts_with("codex 身份闸")
    {
        return "select";
    }
    // 切题路径（2026-09-24，先于其余路径匹配——切题的走位/分类文案须归 advance 段）
    if err.contains("切题") || err.contains("下一题") {
        return QUESTION_STAGE_ADVANCE;
    }
    // opencode own answer 编辑态守卫中止（2026-10-05：先于切勾臂匹配——中止文案含
    // 「勾选翻转」字样会被下方 toggle 关键词误收成「定位选项行并切勾」；本中止发生
    // 在 enter 开编辑之后、打字之前，归 free-row 段）
    if err.contains("编辑态未开启")
        || err.contains("输入行未开启")
        || err.contains("编辑态似乎已开启")
    {
        return QUESTION_STAGE_FREE_ROW;
    }
    // 单选作答「终端不在题目页」中止（2026-10-05）：盲走/打字发生在 Submit 总结
    // 页在场时——引导返回题目页，归 free-row 段（先于守卫臂与兜底）
    if err.contains("终端不在题目页") {
        return QUESTION_STAGE_FREE_ROW;
    }
    // 发数字前置焦点守卫中止（2026-10-05）：守卫服务 select/toggle 的数字路径，
    // 归 select 段（先于切勾臂——守卫文案含「勾选/翻转」字样会被误收）
    if err.contains("焦点守卫") {
        return "select";
    }
    // 切勾路径（2026-09-24，先于提交路径匹配——「仍未把焦点移到目标选项行」会被
    // 下方 Submit 行臂误收，切勾的走位目标是选项行不是推进行）
    if err.contains("选项块")
        || err.contains("问答屏")
        || err.contains("目标选项行")
        || err.contains("勾选")
        || err.contains("空格")
        || err.contains("唯一焦点行")
    {
        return QUESTION_STAGE_TOGGLE;
    }
    // 提交路径（按「中止点从后往前」匹配：越靠后的段越具体）
    // E4：kimi 的 Review 汇总屏中止文案先于通用「确认项」词匹配（否则被 confirm 段误收）
    if err.contains("Review 汇总屏") || err.contains("未出现 Review 确认屏") {
        return QUESTION_STAGE_REVIEW;
    }
    if err.contains("读不到编号") || err.contains("确认项") {
        return QUESTION_STAGE_CONFIRM;
    }
    if err.contains("未出现 Review 确认屏") || err.contains("Review 确认屏") {
        return QUESTION_STAGE_REVIEW;
    }
    if err.contains("Submit 行") || err.contains("未把焦点移到") {
        return QUESTION_STAGE_SUBMIT_ROW;
    }
    // 自由作答路径
    if err.contains("自由作答行") || err.contains("未出现自由作答") {
        // 「见不到自由作答行」的中止可能发生在定位段（还没发键）或定位后复核
        // （已发定位键）——两者的用户动作不同（前者去终端看问题在不在，后者核对
        // 焦点），故按文案里的复核特征词再分一次
        if err.contains("已见不到自由作答行") {
            return QUESTION_STAGE_FREE_TEXT;
        }
        return QUESTION_STAGE_FREE_ROW;
    }
    if err.contains("作答文本") {
        return QUESTION_STAGE_FREE_TEXT;
    }
    // 兜底：不知道停在哪一段（理论上不可达——上面覆盖了所有中止文案）
    log::debug!("问答阶段机中止：段名反推未命中（{err}）");
    QUESTION_STAGE_SUBMIT_ROW
}

/// **阶段轮询的生产实现**（单段）：读屏直到 `probe` 返回有效形态。
///
/// 与 `poll_menu_stage` 的差别：**判据是调用方给的闭包**（各段的锚不同），本函数只管
/// 「读的节奏与窗尽语义」。窗尽 → `Ok(None)`（调用方按各段语义决定「不出现」是中止
/// 还是可接受）。读屏本身失败也按「本轮没读到」处理（下一轮再试）——**只有整窗都
/// 读不到**才是 `Ok(None)`，由调用方的文案说明「读不到屏幕」。
///
/// **D20 起窗用「拍数」表达**（[`poll_rounds`] 把总窗换算成 步长 × 拍数，与其余四路
/// 同一口径）——墙钟 deadline 在门禁里只能真等满窗，拍数则可在测试里确定性驱动。
fn poll_question_stage<P>(probe: P, total_ms: u64) -> Result<Option<Vec<String>>, String>
where
    P: Fn() -> Option<Vec<String>>,
{
    Ok(crate::inject::timing::bounded_poll(
        crate::inject::timing::poll_rounds(total_ms),
        probe,
        || std::thread::sleep(std::time::Duration::from_millis(POLL_STEP_MS)),
    ))
}

/// 快照 → JSON 的**单点序列化**（评审 I8：GET/toggle/advance 三处手写 json 去重
/// ——字段漂移会让前端类型与后端产出脱节；freeTextPresent 三态判别随行）
fn snapshot_to_json(snap: &crate::inject::question::QuestionScreenSnapshot) -> serde_json::Value {
    serde_json::json!({
        "heading": snap.heading,
        "checked": snap.checked,
        "freeText": snap.free_text,
        "freeTextPresent": snap.free_text_present,
    })
}

/// 阶段机首段轮询的**三态产物**（2026-10-02 观测面，闸门 2「证据自带失败」）：
/// `Ready` = 形态可行动；`NoScreen` = 整窗一次都没读到屏；`Unparseable` = 读到过屏
/// 但形态始终不符（载荷 = 最后一次读到的屏，供 [`screen_digest`] 生成回执摘要）。
/// 旧二态实现把后两种合并成 `None` → 「屏在但形态不符」误报成「读不到问答屏」
/// （claude 2.1.278 验收事故的观测面教训）。
enum QuestionScreenPoll {
    Ready(Vec<String>),
    NoScreen,
    Unparseable(Vec<String>),
}

/// 三态首段轮询：读屏直到 `accept` 放行；窗尽时按「是否读到过屏」分流
/// [`QuestionScreenPoll::NoScreen`] / [`QuestionScreenPoll::Unparseable`]。
/// 窗与步长与 [`poll_question_stage`] 同口径（[`poll_rounds`] × [`POLL_STEP_MS`]）。
fn poll_question_screen<P, F>(probe: P, accept: F, total_ms: u64) -> QuestionScreenPoll
where
    P: Fn() -> Option<Vec<String>>,
    F: Fn(&[String]) -> bool,
{
    let rounds = crate::inject::timing::poll_rounds(total_ms).max(1);
    let mut last_seen: Option<Vec<String>> = None;
    for i in 0..rounds {
        if let Some(lines) = probe() {
            if accept(&lines) {
                return QuestionScreenPoll::Ready(lines);
            }
            last_seen = Some(lines);
        }
        if i + 1 < rounds {
            std::thread::sleep(std::time::Duration::from_millis(POLL_STEP_MS));
        }
    }
    match last_seen {
        Some(last) => QuestionScreenPoll::Unparseable(last),
        None => QuestionScreenPoll::NoScreen,
    }
}

/// **屏面摘要**（回执 `error` 字段用；证据自带失败——闸门 2）：取最后若干非空行
/// 拼接截断，让用户在手机上直接看到「兔维斯 眼里的屏」，无需来回截图。
fn screen_digest(lines: &[String]) -> String {
    let tail: Vec<&str> = lines
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .rev()
        .take(6)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let mut s = tail.join(" ⏎ ");
    if s.chars().count() > 240 {
        s = s.chars().take(240).collect::<String>() + "…";
    }
    s
}

/// **Review 屏轮询**：窗内等到**该屏形态可行动**（`inject::question::probe_review_screen`
/// 返回 `Ready`）才返回；`Fatal`（Review 屏在场但形态异常）立即上抛——等下去不会自洽。
/// 窗尽 → `Ok(None)`（编排据此中止且**不发确认键**）。
///
/// **三态语义**（`Ready` 返回 / `Fatal` 上抛 / `NotYet` 重试）比 [`bounded_poll`] 的二值
/// 产物多一态，故此处不套用该内核（硬塞会引入「用空串当哨兵」那类隐式约定，比重复
/// 五行的循环更难读）；窗仍按同一口径用**拍数**表达（[`poll_rounds`]）。
fn poll_review_stage<P>(probe: P, total_ms: u64) -> Result<Option<Vec<String>>, String>
where
    P: Fn() -> Option<Vec<String>>,
{
    use crate::inject::question::ScreenStep;
    let rounds = crate::inject::timing::poll_rounds(total_ms).max(1);
    for i in 0..rounds {
        if let Some(lines) = probe() {
            match crate::inject::question::probe_review_screen(&lines) {
                ScreenStep::Ready(l) => return Ok(Some(l)),
                ScreenStep::Fatal(why) => {
                    return Err(format!("INJECT_MANUAL_CHECK: {why}；请人工核对终端"))
                }
                ScreenStep::NotYet(_) => {}
            }
        }
        if i + 1 < rounds {
            std::thread::sleep(std::time::Duration::from_millis(POLL_STEP_MS));
        }
    }
    Ok(None)
}

/// **终态回执轮询**：窗内等到屏上出现终态回执行
/// （`inject::question::probe_answered_receipt`）→ `Ok(Some(屏))`。
///
/// 窗尽仍未见 → `Ok(None)`（**不是失败**：回执可能被后续输出刷走，也可能该版本文案
/// 不同；调用方据此下发 `verified=false` + 请人工核对，见端点文档）。
/// 读屏不可用（缝返回 `None` 全程）同样收敛为 `Ok(None)`——我们**没有证据**，故不声称成功。
fn poll_receipt_stage<P>(probe: P, total_ms: u64) -> Result<Option<Vec<String>>, String>
where
    P: Fn() -> Option<Vec<String>>,
{
    Ok(crate::inject::timing::bounded_poll(
        crate::inject::timing::poll_rounds(total_ms),
        || probe().filter(|lines| crate::inject::question::probe_answered_receipt(lines)),
        || std::thread::sleep(std::time::Duration::from_millis(POLL_STEP_MS)),
    ))
}

// ==== M6R–M9R Task 11：一键 resume 端点（R5，B 兜底可见性半部）====
// 契约（JSON camelCase；Json 响应带 no-store——门禁下私有写路径）：
//   POST /session-open body {sessionId} → 200 {"status":"opening"}
//     | 200 {"status":"opening","trustPromptExpected":true}（T3：命中
//       ~/.claude.json projects 条款但全部未信任——重开会挂信任弹窗，移动端提示条）
//     | 404 {"error":"no_session"}（会话不在快照）
//     | 404 {"error":"no_resume_command"}（工具未入 resume 命令表——未查证不出手）
//     | 404 {"error":"no_cwd"}（会话无项目目录）
//     | 200 {"status":"failed","error":…}（spawn 出手失败，可重试回执，session-approve 同口径）。
// 审计 action="open"（W5 词表追加项，Task 7「预留：Task 11」兑现）：仅在 spawn
// 出手时落账（ok / failed:{e}）——404 校验失败不写审计（session-send 同口径）。
// 终端选择在核心（inject::resume）：Windows 优先 wt、回退 conhost；macOS 优先
// iTerm2、次选 Terminal.app。spawn 缝（RemoteState.resume_spawner）使端点测试
// 零真开窗。T3 信任归一：spawn 前 cwd 经 home_source 缝做 ~/.claude.json 只读
// 归一（命中已信任条款复用其精确 casing；测试注入 tempdir/None 零接触真实主目录）。

/// POST /m/api/v1/session-open 请求体（camelCase；缺参不触发 axum 提取器 422，
/// 由 handler 统一按契约给 400 bad_request）。F4：`abandon` = 显式放弃在途的
/// 待确认恢复（pending 核销路径之二——观察确认或用户显式放弃才流转）。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionOpenReq {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub agent_type: Option<String>,
    #[serde(default)]
    pub abandon: bool,
    #[serde(default)]
    pub restore_attempt_id: Option<String>,
}

/// session-open 单次请求的终态（F4 pending 状态机扩展；`Failed` 承载既有
/// Err 语义——哨兵串 404 分诊在响应层）。
enum OpenOutcome {
    /// 回执成功：出手后观察确认，或 pending 复查核销（后者零出手）。
    Opened { trust_prompt: bool },
    /// 待确认态保留：出手了但观察窗内未就绪（fail-closed，不冒充成功）。
    Pending { trust_prompt: bool },
    /// 复请求被拒：pending 未核销且复查未命中（零出手、零审计）。
    PendingRefused,
    /// 显式放弃（或幂等放弃）：pending 清空。
    Abandoned,
    /// IC fix round 1（P1-B）：放弃暂缓——起窗权在途（准备/交付仍在执行，交付链
    /// 无法确认取消），占位保持；诚实回执 pending 形态 + 专用码（零出手、零状态
    /// 变化，审计留痕）。
    AbandonDeferred,
    /// 出手失败（哨兵串/人类可读文案，既有分诊）。
    Failed(String),
}

/// 查询本设备发起的 Windows 历史恢复；只观察，不改变占位或审计。
pub async fn session_open_status(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some((device, _)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    let sid = params
        .get("sessionId")
        .map(String::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let attempt = params.get("restoreAttemptId").cloned().unwrap_or_default();
    if sid.is_empty() || attempt.is_empty() {
        return bad_request();
    }
    #[cfg(windows)]
    let status = {
        let query_attempt = attempt.clone();
        tokio::task::spawn_blocking(move || {
            crate::inject::restore_pending::windows_history_status(&sid, &device, &query_attempt)
        })
        .await
        .ok()
        .flatten()
    };
    #[cfg(not(windows))]
    let status: Option<Option<String>> = {
        let _ = (sid, device);
        None
    };
    match status {
        Some(Some(identity)) => json_no_store(
            StatusCode::OK,
            serde_json::json!({"status": "confirmed", "restoreAttemptId": attempt, "windowIdentity": identity}),
        ),
        Some(None) => json_no_store(
            StatusCode::OK,
            serde_json::json!({"status": "pending", "restoreAttemptId": attempt}),
        ),
        None => json_no_store(
            StatusCode::NOT_FOUND,
            serde_json::json!({"error": "not_found"}),
        ),
    }
}

// 远程 attempt 在扫描之前按 SID 单飞，独立于恢复核心的派发闸。
#[cfg(windows)]
static REMOTE_RESTORE_FLIGHTS: once_cell::sync::Lazy<
    std::sync::Mutex<std::collections::HashSet<String>>,
> = once_cell::sync::Lazy::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));

#[cfg(windows)]
struct RemoteRestoreFlight(String);

#[cfg(windows)]
impl RemoteRestoreFlight {
    fn acquire(sid: &str) -> Option<Self> {
        let mut flights = REMOTE_RESTORE_FLIGHTS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        flights.insert(sid.to_owned()).then(|| Self(sid.to_owned()))
    }
}

#[cfg(windows)]
impl Drop for RemoteRestoreFlight {
    fn drop(&mut self) {
        REMOTE_RESTORE_FLIGHTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

/// POST /m/api/v1/session-open（R5 一键 resume；F4 项 4A 起为**待确认态**）：
/// 查找会话 → inject::restore_pending 核心（回执=真实窗口观察：进程面+登记面；
/// pending 未核销时重复请求零出手，显式放弃清态）→ 按错误契约分诊。
/// 查找与 spawn 出手同在一个 spawn_blocking（会话扫描是重活，sessions handler
/// 同一先例）。
///
/// F4 响应契约增量：`200 {"status":"pending","code":"OC_RESTORE_PENDING"}`（待
/// 确认——请手动核对主机窗口；再次请求将先复查观察，命中即核销）、
/// `200 {"status":"abandoned"}`（已放弃，可重新发起）。审计口径：spawn 出手的
/// 请求照旧落账（确认=ok；未确认=`pending:OC_RESTORE_PENDING`）；复查核销落
/// `ok`（完成一次 open）；放弃落 `abandoned`；复查未命中（零出手零状态变化）
/// 不落账（与 404 校验失败同口径）。
pub async fn session_open(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Json(req): Json<SessionOpenReq>,
) -> Response {
    // ① 参数校验（trim 判空——与 session-send 同口径）
    let sid = req.session_id.trim().to_string();
    if sid.is_empty() {
        return bad_request();
    }
    // ② 设备身份（防御 403 + 花名）
    let Some((device_id, device_name)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    let restore_attempt = req.restore_attempt_id;
    if restore_attempt.as_ref().is_some_and(|id| {
        id.len() != 32
            || !id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) || (restore_attempt.is_some() && req.abandon)
    {
        return bad_request();
    }
    // 仅 Windows 的恢复尝试链消费（non-Windows 无 attempt 核销面）。
    #[cfg(windows)]
    let attempt_device = device_id.clone();
    let response_attempt = restore_attempt.clone();
    let requested_tool = req.agent_type;
    if requested_tool
        .as_deref()
        .is_some_and(|tool| crate::database::agent_type_from_tool_id(tool).is_none())
    {
        return bad_request();
    }
    #[cfg(windows)]
    let remote_flight = if let Some(attempt) = restore_attempt.as_deref() {
        match RemoteRestoreFlight::acquire(&sid) {
            Some(flight) => Some(flight),
            None => {
                if crate::inject::restore_pending::windows_history_attempt_exists(
                    &sid, &device_id, attempt,
                ) {
                    return json_no_store(
                        StatusCode::OK,
                        serde_json::json!({"status": "pending", "code": "OC_RESTORE_PENDING", "restoreAttemptId": attempt}),
                    );
                }
                return json_no_store(
                    StatusCode::CONFLICT,
                    serde_json::json!({"error": "OC_RESTORE_PENDING"}),
                );
            }
        }
    } else {
        None
    };
    // ③ 查找 + 核心（spawn_blocking：扫描是同步阻塞调用；核心内 wt 探测进程级缓存）。
    // sid 移动副本进闭包，原值保留给审计（session-send 同一写法）
    let probe_st = st.clone();
    let probe_sid = sid.clone();
    let abandon = req.abandon;
    let outcome =
        match tokio::task::spawn_blocking(move || -> Result<(String, OpenOutcome), String> {
            // 放在 worker 内，调用方断连不会提前释放扫描与派发的单飞权。
            #[cfg(windows)]
            let _remote_flight = remote_flight;
            #[cfg(windows)]
            if let Some(attempt) = restore_attempt.as_deref() {
                if crate::inject::restore_pending::windows_history_attempt_exists(
                    &probe_sid,
                    &attempt_device,
                    attempt,
                ) {
                    return Ok(("opencode".to_owned(), OpenOutcome::PendingRefused));
                }
            }
            // 活卡与归档均参与消歧；归档是同一活卡的登记副本时不重复计数。
            let matches_tool = |tool: &str| {
                requested_tool
                    .as_deref()
                    .is_none_or(|requested| requested == tool)
            };
            let mut live: Vec<_> = (probe_st.fresh_session_source)()
                .sessions
                .into_iter()
                .filter(|s| s.id == probe_sid && matches_tool(s.agent_type.tool_id()))
                .collect();
            let mut archived: Vec<_> = (probe_st.archive_source)()
                .into_iter()
                .filter(|r| r.session_id == probe_sid && matches_tool(&r.agent_type))
                .collect();
            if live.len() > 1 || archived.len() > 1 {
                return Err("ambiguous_session".to_string());
            }
            if let (Some(active), Some(row)) = (live.first(), archived.first()) {
                if active.agent_type.tool_id() != row.agent_type
                    || active.project_path != row.project_path
                    || active.dsh_instance_id != row.dsh_instance_id
                {
                    return Err("ambiguous_session".to_string());
                }
            }
            let mut session = match live.pop() {
                Some(s) => s,
                // 归档回退（spec §6.2）：死会话经登记表复活。id 仍取自本机数据
                // （登记行），不回显远端输入——resume.rs 安全口径不变；构造的
                // Session 仅 resume 链消费的三字段有效（id/agent_type/project_path），
                // 其余字段为中性缺省（不上面板）
                None => {
                    let Some(row) = archived.pop() else {
                        return Err("no_session".to_string());
                    };
                    let Some(agent_type) =
                        crate::database::agent_type_from_tool_id(&row.agent_type)
                    else {
                        // 未知 tool_id：resume_command 必返 None，提前以既有哨兵回退
                        return Err("no_resume_command".to_string());
                    };
                    crate::session::Session {
                        id: row.session_id,
                        agent_type,
                        project_name: row.project_name,
                        project_path: row.project_path,
                        title: row.title,
                        git_branch: None,
                        github_url: None,
                        status: crate::session::SessionStatus::Waiting,
                        last_message: None,
                        last_message_role: None,
                        last_message_subagent_report: false,
                        flap_from_subagent_activity: false,
                        last_activity_at: row.last_seen.clone(),
                        pid: 0,
                        cpu_usage: 0.0,
                        active_subagent_count: 0,
                        form: crate::session::ProcessForm::Cli,
                        jump_supported: false,
                        unread: false,
                        unread_turned_green_at_ms: None,
                        dsh_instance_id: None,
                        dsh_subagent: None,
                    }
                }
            };
            let tool = session.agent_type.tool_id().to_string();
            if session.agent_type == crate::session::AgentType::OpenCode {
                match probe_st.store.with(|conn| {
                    crate::database::dao::opencode_creates::contains_session(conn, &session.id)
                }) {
                    Ok(false) => {}
                    Ok(true) => return Err("OC_RESTORE_PENDING".to_string()),
                    Err(_) => return Err("OC_STORE_FAILED".to_string()),
                }
            }
            // T3 信任归一（claude 专属，只读 ~/.claude.json 永不写）：home 经
            // home_source 缝解析——测试注入 tempdir（或 None 直跳过），零接触真实
            // 主目录。命中已信任条款 → project_path 原地复用其精确 casing；命中全
            // false → trust_prompt=true（回执附 trustPromptExpected，移动端提示条）
            let home = (probe_st.home_source)().map(std::path::PathBuf::from);
            let trust_prompt =
                crate::inject::resume::normalize_cwd_for_trust(&mut session, home.as_deref());
            // F4 项 4A：恢复进 pending 状态机（回执=真实窗口观察；opencode 专属
            // 待确认态，其余工具既有链零行为变更）
            let spawner = probe_st.resume_spawner.clone();
            let guarded_store = probe_st.store.clone();
            let guarded_sid = session.id.clone();
            let is_opencode = session.agent_type == crate::session::AgentType::OpenCode;
            let guard_delivery = move |spec: &crate::inject::resume::SpawnSpec| {
                if !is_opencode {
                    return spawner(spec);
                }
                use crate::database::dao::opencode_creates;
                let _delivery = opencode_creates::WINDOW_DELIVERY
                    .lock()
                    .unwrap_or_else(|err| err.into_inner());
                match guarded_store
                    .with(|conn| opencode_creates::contains_session(conn, &guarded_sid))
                {
                    Ok(false) => spawner(spec),
                    _ => Err("OC_RESTORE_PENDING: Check the original creation record".to_owned()),
                }
            };
            #[cfg(windows)]
            let windows_history = is_opencode
                && crate::services::opencode_native::history_restore_windows::current_service()
                    .is_ok_and(|service| service.version == "2.4.3");
            #[cfg(windows)]
            let flow = if windows_history {
                let tracked = |spawn: &mut dyn FnMut() -> Result<
                    crate::window::launch_track::LaunchAnchor,
                    String,
                >| {
                    use crate::database::dao::opencode_creates;
                    let _delivery = opencode_creates::WINDOW_DELIVERY
                        .lock()
                        .unwrap_or_else(|err| err.into_inner());
                    match probe_st
                        .store
                        .with(|conn| opencode_creates::contains_session(conn, &session.id))
                    {
                        Ok(false) => spawn(),
                        _ => {
                            Err("OC_RESTORE_PENDING: Check the original creation record".to_owned())
                        }
                    }
                };
                if let Some(attempt) = restore_attempt.as_deref().filter(|_| !abandon) {
                    crate::inject::restore_pending::open_windows_history_attempt(
                        &session,
                        &tracked,
                        &attempt_device,
                        attempt,
                    )
                } else {
                    crate::inject::restore_pending::open_windows_history(
                        &session, &tracked, abandon,
                    )
                }
            } else {
                crate::inject::restore_pending::open_restore_with_pending(
                    &session,
                    &guard_delivery,
                    abandon,
                )
            };
            #[cfg(not(windows))]
            let flow = if cfg!(target_os = "macos")
                && session.agent_type == crate::session::AgentType::OpenCode
            {
                use crate::services::opencode_native::{
                    client::NativeClient, discovery::bind_session, projection::segment,
                };
                let verified = (|| -> Result<_, String> {
                    let directory =
                        crate::inject::create_path::validate_existing(&session.project_path)
                            .map_err(|error| {
                                format!(
                                    "{}: {}",
                                    crate::inject::resume::OC_RESUME_DIRECTORY_UNRESOLVED,
                                    error.message
                                )
                            })?;
                    session.project_path.clone_from(&directory.path);
                    let path = std::path::Path::new(&directory.path);
                    let hub = &probe_st.opencode_native;
                    let service = hub
                        .discover_create_service(path)
                        .map_err(|error| error.message)?;
                    let client =
                        NativeClient::for_create(service.clone()).map_err(|error| error.message)?;
                    let sid = segment(&session.id).map_err(|error| error.message)?;
                    let native = tokio::runtime::Handle::current()
                        .block_on(async {
                            let info = client.read_json("/api/info", &[]).await?;
                            let record = client
                                .read_json(&format!("/api/session/{sid}"), &[])
                                .await?;
                            bind_session(&session, &service, &info, &record)
                        })
                        .map_err(|error| error.message)?;
                    if native.directory != path || !directory.still_current() {
                        return Err("OC_DIRECTORY_MISMATCH: OpenCode 项目目录发生变化".into());
                    }
                    crate::inject::restore_pending::open_verified_opencode(
                        &session,
                        &guard_delivery,
                        abandon,
                        hub,
                        &service,
                        &directory,
                    )
                })();
                verified
            } else {
                crate::inject::restore_pending::open_restore_with_pending(
                    &session,
                    &guard_delivery,
                    abandon,
                )
            };
            #[cfg(windows)]
            if windows_history
                && matches!(
                    &flow,
                    Ok(crate::inject::restore_pending::RestoreFlow::PendingRefused)
                )
                && restore_attempt.as_deref().is_some_and(|attempt| {
                    !crate::inject::restore_pending::windows_history_attempt_exists(
                        &session.id,
                        &attempt_device,
                        attempt,
                    )
                })
            {
                return Err("not_found".to_owned());
            }
            let outcome = match flow {
                Ok(crate::inject::restore_pending::RestoreFlow::Dispatched { confirmed }) => {
                    if confirmed {
                        OpenOutcome::Opened { trust_prompt }
                    } else {
                        OpenOutcome::Pending { trust_prompt }
                    }
                }
                Ok(crate::inject::restore_pending::RestoreFlow::PendingConfirmed) => {
                    OpenOutcome::Opened { trust_prompt }
                }
                Ok(crate::inject::restore_pending::RestoreFlow::PendingRefused) => {
                    OpenOutcome::PendingRefused
                }
                Ok(crate::inject::restore_pending::RestoreFlow::Abandoned) => {
                    OpenOutcome::Abandoned
                }
                Ok(crate::inject::restore_pending::RestoreFlow::AbandonDeferred) => {
                    OpenOutcome::AbandonDeferred
                }
                Err(e) => OpenOutcome::Failed(e),
            };
            Ok((tool, outcome))
        })
        .await
        {
            Ok(v) => v,
            Err(e) => {
                log::error!("session-open 会话扫描任务异常: {e}");
                return json_no_store(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({ "error": "internal" }),
                );
            }
        };
    let (tool, outcome) = match outcome {
        Ok(v) => v,
        Err(code) => {
            // 目标歧义及 OpenCode 创建账本拒绝均不出手、不写审计。
            let status = match code.as_str() {
                "ambiguous_session" | "OC_RESTORE_PENDING" | "OC_STORE_FAILED" => {
                    StatusCode::CONFLICT
                }
                _ => StatusCode::NOT_FOUND,
            };
            let body = if code == "OC_RESTORE_PENDING" {
                serde_json::json!({
                    "error": code,
                    "reasonCode": "OC_RESTORE_PENDING",
                    "reason": "Check the window and first message in the original creation record",
                })
            } else if code == "OC_STORE_FAILED" {
                serde_json::json!({ "error": code, "reasonCode": "OC_STORE_FAILED" })
            } else {
                serde_json::json!({ "error": code })
            };
            return json_no_store(status, body);
        }
    };
    // 仅对确实属于该设备和会话的 Windows 收据回显，旧路径保持原契约。
    #[cfg(windows)]
    let response_attempt = response_attempt.filter(|attempt| {
        crate::inject::restore_pending::windows_history_attempt_exists(&sid, &device_id, attempt)
    });
    #[cfg(not(windows))]
    let response_attempt: Option<String> = {
        let _ = response_attempt;
        None
    };
    // ④ 错误契约分诊：哨兵串映射 404（校验失败不写审计、spawner 未被调用）；
    // 其余为 spawn 出手后的失败 → 200 failed（可重试回执）+ 审计 failed
    match outcome {
        OpenOutcome::Opened { trust_prompt } => {
            // 审计 content = resume 命令摘要（audit_write 内 summarize 截断）
            endpoint_audit(
                &st,
                &device_id,
                &device_name,
                &tool,
                &sid,
                &resume_command_for_audit(&tool, &sid),
                "open",
                "ok",
            );
            // T3 未信任预检（远程/手机发起 → 手机端 surface）：命中未信任条款 →
            // 回执附 trustPromptExpected:true（会话页提示条），主机侧 log 存证同源
            let mut body = serde_json::json!({ "status": "opening" });
            if let Some(attempt) = &response_attempt {
                body["restoreAttemptId"] = serde_json::json!(attempt);
            }
            if trust_prompt {
                log::warn!(
                    "session-open 未信任预检（session={sid}）：{}",
                    crate::inject::resume::TRUST_PROMPT_REMINDER
                );
                body["trustPromptExpected"] = serde_json::Value::Bool(true);
            }
            json_no_store(StatusCode::OK, body)
        }
        OpenOutcome::Pending { trust_prompt } => {
            // F4：出手了但观察未就绪 → 待确认态保留（fail-closed）。审计诚实留痕
            // pending（不记 ok——「audit open ok 但窗未核实」正是 M2 要堵的账实背离）
            endpoint_audit(
                &st,
                &device_id,
                &device_name,
                &tool,
                &sid,
                &resume_command_for_audit(&tool, &sid),
                "open",
                "pending:OC_RESTORE_PENDING",
            );
            log::warn!(
                "session-open 待确认（session={sid}）：窗口观察未就绪，已保留待确认态——\
                 请手动核对主机终端；再次请求将先复查观察，命中即核销"
            );
            let mut body = serde_json::json!({
                "status": "pending",
                "code": "OC_RESTORE_PENDING",
            });
            if let Some(attempt) = &response_attempt {
                body["restoreAttemptId"] = serde_json::json!(attempt);
            }
            if trust_prompt {
                body["trustPromptExpected"] = serde_json::Value::Bool(true);
            }
            json_no_store(StatusCode::OK, body)
        }
        OpenOutcome::PendingRefused => {
            // 复请求被拒（零出手、零状态变化）：不落账（404 校验失败同口径），
            // 幂等返回同一 pending 形态
            log::info!("session-open 复请求被拒（session={sid}）：待确认态未核销，零出手");
            let mut body = serde_json::json!({ "status": "pending", "code": "OC_RESTORE_PENDING" });
            if let Some(attempt) = &response_attempt {
                body["restoreAttemptId"] = serde_json::json!(attempt);
            }
            json_no_store(StatusCode::OK, body)
        }
        OpenOutcome::Abandoned => {
            // 显式放弃：清 pending；审计 abandoned（状态变化的设备动作留痕）
            endpoint_audit(
                &st,
                &device_id,
                &device_name,
                &tool,
                &sid,
                &resume_command_for_audit(&tool, &sid),
                "open",
                "abandoned",
            );
            json_no_store(StatusCode::OK, serde_json::json!({ "status": "abandoned" }))
        }
        OpenOutcome::AbandonDeferred => {
            // IC fix round 1（P1-B）：起窗权在途（准备/交付仍在执行）——放弃暂缓，
            // 占位保持（修复前：放弃直接删占位 ⇒ 原请求仍可交付 + 新请求可取得
            // 占位 = 两窗）。回执复用既有 pending 诚实形态（移动端放弃臂已按
            // 「保持待确认态」消费 status:pending）+ 专用码区分诊断面；审计留痕
            // deferred（状态变化的设备动作留痕同口径——本次放弃未发生）。
            endpoint_audit(
                &st,
                &device_id,
                &device_name,
                &tool,
                &sid,
                &resume_command_for_audit(&tool, &sid),
                "open",
                "deferred:OC_RESTORE_DELIVERY_IN_FLIGHT",
            );
            log::warn!(
                "session-open 放弃暂缓（session={sid}）：恢复交付仍在执行，无法确认取消\
                 ——占位保持，请等待窗口核对完成后再放弃"
            );
            json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "pending",
                    "code": "OC_RESTORE_DELIVERY_IN_FLIGHT",
                }),
            )
        }
        OpenOutcome::Failed(e)
            // G2 起窗前三核对失败（零起窗零 pending，spawner 未被调用）→ 与既有哨兵
            // 同口径映射 404（校验失败，非出手后失败，零审计）。GB fix round 1
            // （GR1 GB-1）：预备链/目录核对产出「哨兵: 中文…」带前缀形态，裸哨兵
            // `==` 恒 miss = 404 臂死码 → 改前缀匹配（resume_validation_error_code）
            // 且回执归一为裸哨兵码。
            if crate::inject::resume::resume_validation_error_code(&e).is_some() =>
        {
            let code = crate::inject::resume::resume_validation_error_code(&e)
                .unwrap_or(e.as_str());
            json_no_store(StatusCode::NOT_FOUND, serde_json::json!({ "error": code }))
        }
        OpenOutcome::Failed(e) => {
            let e = if e == "LAUNCH_SPAWN_FAIL" || e.starts_with("LAUNCH_SPAWN_FAIL:") {
                "LAUNCH_SPAWN_FAIL: Could not start the terminal window.".to_string()
            } else {
                e
            };
            // 审计与回执共用脱敏文案，避免定位器错误携带本机路径入账。
            let public_error = locator_error_public_message(&e).unwrap_or(e);
            endpoint_audit(
                &st,
                &device_id,
                &device_name,
                &tool,
                &sid,
                &resume_command_for_audit(&tool, &sid),
                "open",
                &format!("failed:{public_error}"),
            );
            json_no_store(
                StatusCode::OK,
                serde_json::json!({ "status": "failed", "error": public_error }),
            )
        }
    }
}

/// 审计 content 的 resume 命令摘要（与核心同一命令表产物；spawner 出手成功时
/// 核心已构造过一次——此处再取一次纯表查询，代价可忽略，换取审计与出手同源）
fn resume_command_for_audit(tool: &str, sid: &str) -> String {
    crate::inject::resume::resume_command(tool, sid).unwrap_or_default()
}

/// locator 失败文案的手机侧脱敏（**保留原错误码**，只替换含本机路径的正文）。
///
/// 输入形态：`"<CODE>: <可能含绝对路径的中文文案>"`（resume 预备链契约，见
/// `resume_validation_error_code` 前缀匹配同源）。命中已识别的稳定码 →
/// 返回 `"<CODE>: <固定通用提示>"`；未命中 → None（调用方原样回传，非 locator
/// 语义逐字不变）。
///
/// 版本门（`OPENCODE_VERSION_*`，2026-12-09 复审纳入）：版本门失败文案同样拼接
/// 本机二进制绝对路径与登记版本，手机回执只保留稳定码 + 通用提示；**只脱敏文案，
/// 不改版本锚定值**（锚定常量与探测判据不动）。
fn locator_error_public_message(error: &str) -> Option<String> {
    let codes = [
        crate::linker::program_locator::CLI_OVERRIDE_INVALID,
        crate::linker::program_locator::CLI_NOT_FOUND,
        crate::linker::program_locator::CLI_NOT_EXECUTABLE,
        crate::linker::program_locator::CLI_UNSUPPORTED,
        crate::linker::program_locator::CLI_SETTING_UNAVAILABLE,
        crate::inject::resume::OPENCODE_VERSION_MISMATCH,
        crate::inject::resume::OPENCODE_VERSION_PROBE_FAILED,
    ];
    let code = codes
        .into_iter()
        .find(|code| error == *code || error.starts_with(&format!("{code}: ")))?;
    log::warn!("session-open 程序定位/版本门失败（{error}）——回执已脱敏");
    const PUBLIC_DETAIL: &str = "Check the program path and version in desktop settings.";
    Some(format!("{code}: {PUBLIC_DETAIL}"))
}

// ============================================================
// 批次丙 T6：模式切换端点（GET 当前档 + POST 切档）
// ============================================================

/// 当前模式扫描产物（GET /session-mode；丁T4 起携带结构表）
struct ModeScanHit {
    /// 工具标识（前端据结构表决定渲染分支）
    tool: String,
    /// 屏读到的当前模式档（None = 屏读失败/形态漂移/无回读源 → 前端「请人工核对」）
    current: Option<crate::inject::mode::MamMode>,
    /// 该工具是否有屏读回显（红线 4 的判据；顶层兼容视图用）
    readback: bool,
    /// 切换机制（旧 `switchKind` 字段的取值来源）
    kind: crate::inject::mode::ModeSwitchKind,
    /// 模式栏结构（裁5：二维两组 / 单轴一组 / 无）
    structure: crate::inject::mode::ModeStructure,
    /// 会话快照（权限轴屏读复用：kimi 权限组 = 底栏、codex = 最新回执行——GET 当前档）
    session: crate::session::Session,
}

/// 模式扫描（同步，spawn_blocking 内调用）：会话查找 → 结构表 → 屏读（一次）解析
/// 当前模式档。非 Windows / 屏读失败 / 形态认不出 → current=None（降级）。
///
/// **屏读只做一次**（阻塞 FFI 的代价不可重复付）：四家的**模式组**共用这一份行集；
/// 权限组（codex 回执行 / kimi 底栏）不走这份快照——GET 组装处经
/// [`read_axis_from_screen`] 单独读（权限组 current 见 `session_mode` 组载荷段）。
fn mode_scan_sync(
    st: &Arc<RemoteState>,
    session_id: &str,
    _session: Option<crate::session::Session>,
) -> Option<ModeScanHit> {
    // 动作路径（模式/审批控制前定位会话）：取新鲜快照
    let session = (st.fresh_session_source)()
        .sessions
        .into_iter()
        .find(|s| s.id == session_id)?;
    let tool = session.agent_type.tool_id().to_string();
    let structure = crate::inject::mode::mode_structure(&tool);
    let kind = crate::inject::mode::switch_kind(&tool);
    let readback = crate::inject::mode::mode_readback_supported(&tool);
    let current = read_mode_from_screen(st, &session, &tool, readback);
    Some(ModeScanHit {
        tool,
        current,
        readback,
        kind,
        structure,
        session,
    })
}

/// 屏读当前模式（批次丙 T6；丁T4 改**分族解析**）。仅对支持回显的工具调用。
/// 非 Windows / 屏读失败 / 该族词表认不出 → None（调用方降级为「档未知」+
/// 人工核对提示，红线 4：不假装成功）。
///
/// **D20(c) 的瞬时快照**：这是注入**前**的决策依据（`before` 用于推算步进组的应到档）
/// 与 GET 的当前档显示，故**单次读即返回、不轮询**——给快照加轮询会把「此刻是什么档」
/// 变成「等 N 秒后的某个档」，语义相反（见 `inject::timing` 模块文档的合规映射表）。
///
/// **走 [`RemoteState::screen_probe`] 缝**（与回读轮询同一个能力缝）：生产装配 = 真屏读，
/// 测试注入脚本化屏序列——否则「注入前的快照」与「注入后的轮询」两段控制流在门禁里
/// 都只剩真机能覆盖。
fn read_mode_from_screen(
    st: &Arc<RemoteState>,
    session: &crate::session::Session,
    tool: &str,
    readback: bool,
) -> Option<crate::inject::mode::MamMode> {
    read_axis_from_screen(
        st,
        session,
        tool,
        readback,
        crate::inject::mode::ModeGroupId::Mode,
    )
}

/// 按组版屏读（权限轴消费：kimi 权限组 2.1.1 起底栏有权限标签——GET 当前档与
/// 注入前快照共用这一入口；模式轴包装 = [`read_mode_from_screen`]）。
fn read_axis_from_screen(
    st: &Arc<RemoteState>,
    session: &crate::session::Session,
    tool: &str,
    readback: bool,
    group: crate::inject::mode::ModeGroupId,
) -> Option<crate::inject::mode::MamMode> {
    if !readback {
        return None;
    }
    match (st.screen_probe)(session.id.as_str(), session.pid) {
        Some(lines) => {
            let m = crate::inject::mode::parse_axis_from_screen(tool, group, &lines);
            log::debug!(
                "模式屏读（{tool}/{} pid={}）→ {:?}",
                group.wire(),
                session.pid,
                m
            );
            m
        }
        None => {
            // 能力缺失（非 Windows）或屏读失败：**无法判定**（不是「默认档」）
            log::debug!("模式屏读不可用（{tool} pid={}）→ 档未知", session.pid);
            None
        }
    }
}

/// GET /m/api/v1/session-mode?session_id=（T6；丁T4 扩二维结构 + 回读全开）：
/// 返回**结构表**（二维两组 / 单轴一组 / 无）+ 每组的当前档与可选性 + 该工具的
/// 切换机制。会话不存在 → 404 no_session。
///
/// **降级语义（红线 4）**：`current` 为 null 表示「未知」（屏读失败/形态漂移/该组
/// 无回读源）——前端必须显示「请人工核对终端模式」，不得假装知道。丁T4 起该字段
/// 是**每组一份**（`groups[].current`），顶层 `current` 保留为旧客户端的兼容视图。
///
/// **前向兼容（旧前端不破）**：顶层字段（`current`/`currentLabel`/`readback`/
/// `switchKind`）**原样保留**，取值口径 = 模式组（旧前端只认一个轴，而模式组正是
/// 旧实现的语义面）；新字段（`structure`/`groups`）是纯增量。旧后端对新前端同样
/// 兼容（新前端在字段缺失时回落到「单轴渲染 + 顶层 current」，见 `ModeBar.tsx`）。
/// 两端都为对方留了缺省，是「不强制同时升级」的最低要求。
///
/// 屏读**只做一次**（读一屏的代价是阻塞 FFI），四家的模式组共用这一份行集；
/// 权限组屏读走同缝（codex 2026-10-09 起回读源 = 最新回执行；kimi 走底栏）。
/// 权限档「**上次切换**」记忆（2026-09-23 codex 模式切换改造）：codex/kimi 权限组
/// 的持久回落通道（**屏读 → 记忆 → 未知**三级，spec §3.3）——屏读 None（事件行
/// 滚出即无痕，spec §4-R2）时 GET 回放本表；无记录 = null，前端照旧显示「模式未知」。
///
/// 已知边界（如实登记，台账「codex 模式切换改造」节）：用户在终端手改档位后记忆
/// 会失真——前端以「上次切换」标注明示口径，不声称实时。**持久化（2026-09-23 二轮
/// 用户反馈「模式未知」）**：内存 + settings KV（`mode:perm-tier:<sid>`）双写，重启
/// 后内存清零但 GET 从 KV 回放——不再每次部署/重启都退回「模式未知」。
static PERMISSION_TIER_MEMORY: once_cell::sync::Lazy<
    std::sync::Mutex<std::collections::HashMap<String, String>>,
> = once_cell::sync::Lazy::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

fn permission_tier_kv_key(sid: &str) -> String {
    format!("mode:perm-tier:{sid}")
}

/// 记录一次 verified 的权限组切换结果（内存 + settings KV 双写；KV 走
/// `store.with`——测试注入 memory 库，零接触真实 ~/.tuvis）
pub(crate) fn remember_permission_tier(
    store: &super::pairing::DeviceStore,
    sid: &str,
    tier_wire: &str,
) {
    if let Ok(mut m) = PERMISSION_TIER_MEMORY.lock() {
        m.insert(sid.to_string(), tier_wire.to_string());
    }
    let key = permission_tier_kv_key(sid);
    store.with(|c| crate::database::dao::settings::set_setting_conn(c, &key, tier_wire));
}

/// 回放某会话最近一次 verified 的权限档（内存未命中查 KV 并回填；都无 / 解析失败 → None）
pub(crate) fn recall_permission_tier(
    store: &super::pairing::DeviceStore,
    sid: &str,
) -> Option<crate::inject::mode::MamMode> {
    if let Some(wire) = PERMISSION_TIER_MEMORY.lock().ok()?.get(sid).cloned() {
        return crate::inject::mode::MamMode::parse(&wire);
    }
    let key = permission_tier_kv_key(sid);
    let wire = store.with(|c| crate::database::dao::settings::get_setting_conn(c, &key))?;
    let mode = crate::inject::mode::MamMode::parse(&wire)?;
    if let Ok(mut m) = PERMISSION_TIER_MEMORY.lock() {
        m.insert(sid.to_string(), wire);
    }
    Some(mode)
}

/// 权限档记忆写入的**判定单点**（终审 P0-1 回归修复的收口）：verified=true ×
/// 权限组 → 写「上次切换」表（GET 权限组 current 记忆回落的数据源）；Mode 组
/// 零写入（spec §3.1：Mode 组不是 Permission 组）。
///
/// 为什么抽 helper：switch 端点的 Pending 臂（kimi 两段式 / codex 数字直达等
/// 非闭环路）在回执组装处**提前 return**，旧公共尾的写入不复达——写入必须内联
/// 进早退段；「正向写入」与「负向不写」两面收进同一判定表供单测（菜单路投递要
/// 真 conhost 屏读、不走 screen_probe 缝，端点级单测驱动不到 verified=true——
/// 正向面在本 helper 锁，端点级锁「失败不写」）。
pub(crate) fn remember_permission_tier_if_verified(
    verified: bool,
    group: crate::inject::mode::ModeGroupId,
    store: &super::pairing::DeviceStore,
    sid: &str,
    mode: crate::inject::mode::MamMode,
) {
    if verified && group == crate::inject::mode::ModeGroupId::Permission {
        remember_permission_tier(store, sid, mode.wire());
    }
}

/// picker Done 的权限档记忆**回填**（终审 P0-1）：picker 是 codex 权限切换的
/// 另一条主链，Done = 终端已见权限回执——屏面（底部 6 行）自底向上反查最新
/// **可解析**回执行，解析出档即写「上次切换」表（与 switch 端点同落
/// [`PERMISSION_TIER_MEMORY`] + settings KV 双写）。
///
/// 反查用 [`crate::inject::mode::parse_codex_permission_event_line`]（0.160.0
/// 词形）；0.154 旧锚行（`permissions updated to`）不进该解析 → 不写（旧版本
/// 终端如实降级为「无记忆」，不猜档）。Cancel（confirm-cancelled）与不确定态
/// 走不到 Done 臂 → 天然零写入。pick 端点 harness 驱动不了 Done（同上，真
/// conhost 读缝）——判定面在本 helper 单测。
pub(crate) fn remember_permission_tier_from_screen(
    store: &super::pairing::DeviceStore,
    sid: &str,
    screen_tail: &[String],
) {
    if let Some(m) = screen_tail
        .iter()
        .rev()
        .find_map(|l| crate::inject::mode::parse_codex_permission_event_line(l))
    {
        remember_permission_tier(store, sid, m.wire());
    }
}

pub async fn session_mode(
    State(st): State<Arc<RemoteState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(sid) = params
        .get("session_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return bad_request();
    };
    let (_policy_permit, _policy_session) = match legacy_policy_permit(&st, &sid).await {
        Ok(permit) => permit,
        Err(response) => return response,
    };

    let scan_sid = sid.clone();
    let probe_st = st.clone();
    let scan = match policy::spawn_blocking(_policy_permit.clone(), move || {
        mode_scan_sync(&probe_st, &scan_sid, _policy_session)
    })
    .await
    {
        Ok(v) => v,
        Err(e) => {
            log::error!("session-mode 会话扫描任务异常: {e}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
    };
    let Some(hit) = scan else {
        return json_no_store(
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": "no_session" }),
        );
    };
    let kind = match hit.kind {
        crate::inject::mode::ModeSwitchKind::ShiftTabCycle => "shiftTab",
        crate::inject::mode::ModeSwitchKind::SlashCommand => "slashCommand",
        crate::inject::mode::ModeSwitchKind::Unsupported => "unsupported",
    };
    // 组载荷：模式组带屏读到的当前档；权限组 = **屏读优先 → 记忆回落**（spec §3.3
    // 三级回落「屏读→记忆→未知」）——kimi 底栏（2.1.1 起）与 codex 最新回执行
    // （2026-10-09，readback=true 放开）各自经 `read_axis_from_screen` 判定；
    // 屏读 None（滚出/形态漂移/无锚）回落「上次切换」记忆，屏读与记忆都无 = null
    let hit_session = hit.session.clone();
    let hit_tool = hit.tool.clone();
    let groups: Vec<serde_json::Value> = hit
        .structure
        .groups()
        .into_iter()
        .map(|g| {
            // 组当前档（终审 P1-2：三级回落**带来源**下发）。模式组 current 唯一
            // 来源 = 屏读（Some 时 "screen"/无 "null"）；权限组 = 屏读（事件行）→
            // 记忆 → null（spec §3.3），来源随载荷下发——前端「上次切换」标注只对
            // "memory" 显示（旧判据 `readback === false` 在 readback 全开后不可达）。
            let (current, current_source) = if g.id == crate::inject::mode::ModeGroupId::Mode {
                // 模式组：**即时屏读**（2026-10-10 用户实测「切完卡面不高亮」根因——
                // hit.current 是周期扫描快照，切换后一个扫描周期内读到旧档）。高亮
                // 跟随要求 GET 反映终端当下状态；读不到 → null（未知如实；模式组
                // 无记忆回落通道）
                match read_mode_from_screen(&st, &hit_session, &hit_tool, g.readback) {
                    Some(m) => (Some(m), "screen"),
                    None => (None, "null"),
                }
            } else {
                match read_axis_from_screen(&st, &hit_session, &hit_tool, g.readback, g.id) {
                    Some(m) => (Some(m), "screen"),
                    None => match recall_permission_tier(&st.store, &sid) {
                        Some(m) => (Some(m), "memory"),
                        None => (None, "null"),
                    },
                }
            };
            serde_json::json!({
                "id": g.id.wire(),
                "label": g.label,
                "step": g.step,
                "readback": g.readback,
                // 按钮布局（tiers=逐档钮 / toggle=单钮循环——codex 模式组）
                "layout": g.layout.wire(),
                "current": current.map(|m| m.wire()),
                "currentLabel": current.map(|m| g.tiers.iter().find(|t| t.mode == m).map(|t| t.label).unwrap_or(m.label())),
                // 终审 P1-2：current 的来源——"screen"= 屏读 / "memory"= 上次切换
                // 记忆回落 / "null"= 未知（前端据此决定是否标注「（上次切换）」）
                "currentSource": current_source,
                "tiers": g.tiers.iter().map(|t| serde_json::json!({
                    "mode": t.mode.wire(),
                    "label": t.label,
                    "selectable": t.selectable,
                    "reason": t.reason,
                })).collect::<Vec<_>>(),
                // 裁7：退役旧档**如实展示**（前端不渲染为可点按钮）
                "legacy": g.legacy.iter().map(|l| serde_json::json!({
                    "label": l.label,
                    "note": l.note,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    // 顶层兼容视图 = 模式组（旧前端只认一个轴，而模式组正是旧实现的语义面）
    let mode_group = hit.structure.group(crate::inject::mode::ModeGroupId::Mode);
    let top_current = mode_group
        .map(|g| if g.readback { hit.current } else { None })
        .unwrap_or(hit.current);
    // E3④：问答待决旗标（前端置灰数据源）——二维家的切档注入含回车，问答待决时
    // 会被问答框误消费（codex 交默认答案 / kimi 误选推进待决态）；前端据此置灰 +
    // 原因文案（spec §4 待决拦截的前端半边）。判定与 POST 守卫同源
    // （[`pending_question_tail_index`]）。
    let question_pending = if matches!(hit.kind, crate::inject::mode::ModeSwitchKind::SlashCommand)
    {
        let ms = st.clone();
        let p_sid = sid.clone();
        let p_tool = hit.tool.clone();
        policy::spawn_blocking(_policy_permit.clone(), move || {
            (ms.message_source)(&p_tool, &p_sid, QUESTION_SCAN_TAIL_LIMIT)
                .map(|p| pending_question_tail_index(&p.messages).is_some())
                .unwrap_or(false)
        })
        .await
        .unwrap_or(false)
    } else {
        false
    };
    json_no_store(
        StatusCode::OK,
        serde_json::json!({
            "tool": hit.tool,
            "current": top_current.map(|m| m.wire()),
            "currentLabel": top_current.map(|m| m.label()),
            "readback": mode_group.map(|g| g.readback).unwrap_or(hit.readback),
            "switchKind": kind,
            "questionPending": question_pending,
            // 丁T4 增量：结构 + 两组（旧前端忽略未知字段，零破坏）
            "structure": hit.structure.wire(),
            "groups": groups,
        }),
    )
}

/// 对话框在场拒绝对控制类注入的中文回执（丁T3 §2.7 裁8/9 的任务书成文语义：
/// 「终端有待决对话框，请先处理」）。前端 ModeBar 直显 `reason`（与 no_mechanism
/// 的 `error` 码分诊并列——码供程序分支，文案供用户阅读）。
const DIALOG_BLOCKS_CONTROL_REASON: &str = "终端有待决对话框，请先处理";

/// POST /m/api/v1/session-mode 请求体（camelCase；字段全 default 防 422）。
///
/// **前向兼容**：`group` 是丁T4 的**新增可选字段**——旧客户端只发
/// `{sessionId, target}`，由 [`crate::inject::mode::resolve_group`] 按档位归组
/// （规则见该函数文档）；新客户端发 `group` 时必须是该工具结构里存在的组。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionModeReq {
    #[serde(default)]
    pub session_id: String,
    /// 目标档（wire 词：plan/default/acceptEdits/bypass/readOnly）
    #[serde(default)]
    pub target: String,
    /// 目标组（wire 词：mode/permission；缺省 = 按 target 推断）
    #[serde(default)]
    pub group: Option<String>,
}

/// 两段式注入的**菜单轮询预算**（毫秒）——第一段 `/permissions` 回车后，轮询等菜单画出，
/// 读不到就在本窗内重试，窗末仍读不到则**中止第二段并如实回执**（不盲发方向键）。
///
/// **取值与依据已迁至** [`crate::inject::timing::MENU_POLL_TOTAL_MS`]（D20 的单一事实源：
/// 值、自裁说明与 `#[ignore]` 实测项的指向都在那里）——此处 re-export 保持既有引用点
/// （[`menu_stages`] / [`session_mode_switch`] 的文档锚）不破。
/// **D20 起 600ms → 1500ms**：旧值依据是「M9R 人工敲命令的时序」，不代表 兔维斯 注入路径
/// （多了文本分块 + `SUBMIT_DELAY_MS` + TUI 重绘）——用户实机观察②即低估的表现。
pub use crate::inject::timing::MENU_POLL_TOTAL_MS;

/// **第三段（Full Access 二次确认框）**的轮询预算（毫秒）——第二段提交后等确认框画出。
///
/// **取值与依据已迁至** [`crate::inject::timing::CONFIRM_POLL_TOTAL_MS`]。
/// **与菜单轮询的关键差别是超时的语义**（这一条留在本模块，因为它约束的是调用方）：
/// 菜单读不到 = 中止（功能不可用）；确认框读不到 = **不当作失败**——codex 二进制里有
/// `Continue and don't warn again.`（用户此前关过该警告就不会再有确认框），此时应当
/// 继续走成功回执核验，而不是报错（见 [`menu_stages`] 的文档）。
pub use crate::inject::timing::CONFIRM_POLL_TOTAL_MS;

/// **成功回执核验**的轮询预算（毫秒）——提交后等工具打印 `Permissions updated to …`
/// / `Permission mode: …`。
///
/// **取值与依据已迁至** [`crate::inject::timing::RECEIPT_POLL_TOTAL_MS`]。
/// 窗末仍未见 → `receipt_seen=false` → 回执 `verified:false` + 「请人工核对」，
/// **不当作失败**（回执可能被后续输出刷走）。
pub use crate::inject::timing::RECEIPT_POLL_TOTAL_MS;

/// POST /m/api/v1/session-mode（T6 切档；丁T4 二维 + 菜单两段式 + Full Access 第三段）：
/// 校验 → **对话框在场守卫（丁T3 接入①）** → 机制分派 → 注入 → 回读/回执核验 → 审计 mode。
///
/// # 注入形态（§2.6 逐格）
///
/// - **步进组**（claude/opencode）：注入 **shift+tab 单键**（一次切一档，目标档不
///   参与按键构造）；切完**回读**，与环序推算的应到档比对；
/// - **直达文本**（codex 模式组 `/plan`；kimi 模式组 `/plan on|off`）：文本注入 + 回车
///   提交；
/// - **菜单两段式/三段式**（codex 权限组 `/permissions`；kimi 权限组三档全部——
///   `/permission`、`/yolo`、`/auto` 各自开菜单并预选，屏读确认高亮后才回车）：
///   见下节；
/// - **无机制**（含 codex「退出计划模式」、退役档）：409 `no_mechanism` + `reason`.
///
/// # 菜单路径的分段（第二段 / 第三段 / 回执核验）
///
/// - **第二段**：等菜单画出 → **闭环导航**（[`crate::inject::mode::navigate_until_highlighted`]：
///   每发一个方向键重新屏读复核高亮位移，**只有**高亮确实落在目标档行才 `enter`）；
/// - **第三段**（**仅** codex × 权限组 × Full Access，实机取证档案 §3：1/2/3 档无此段）：
///   等 `Enable full access?` 确认框 → 定位**唯一**肯定项 → 同一套闭环 → `enter`。
///   窗内未见确认框**不当作失败**（用户可能此前关过该警告，二进制有
///   `Continue and don't warn again.`）→ 继续走回执核验；
/// - **回执核验**（所有档位）：屏读工具自己的成功回执行
///   （codex `• Permissions updated to Full Access` / kimi `Permission mode: Always Ask`）
///   → 见到且含目标档 ⇒ `verified=true`（工具自证比档位回读更强，一票通过）；未见
///   ⇒ `verified=false` + 「请人工核对」，**不当作失败**。见 [`receipt_and_verdict`]。
///
/// # 菜单路径与丁T3 守卫如何共存（**本任务最需要想清楚的一处**）
///
/// **冲突**：菜单路径的第一段打开菜单后，屏幕上**必然**出现一个待选菜单——而丁T3 的
/// 守卫判据 `blocks_control_injection` 正是「屏上存在可选簇 ⇒ 拒绝控制类注入」。
/// 若第二段再走一次守卫，它会**必然**拒绝自己刚打开的菜单（死锁：永远切不了权限档）。
///
/// **解法（三句话，逐句可验）**：
/// 1. **一次请求 = 一次注入 = 一道守卫**：各段在**同一个 handler 调用内**串行完成，
///    守卫在**任何注入之前**判一次（判的是「用户点按钮那一刻终端上有没有别的对话框」）。
///    第二段投递的是**我们自己刚打开的那个菜单**，不是用户点按钮时就存在的对话框——
///    它不是守卫要防的对象，所以**不重入守卫**。若把守卫挪到第二段前，判据会把
///    自家菜单判成「待决对话框」，菜单路径永久不可用（这正是本任务要避免的自相矛盾）。
/// 2. **各段有硬锚，不靠「屏上有没有簇」**：第二段的定位用**权限菜单专用词表 + 关键词
///    包含 + 计数互斥**（[`crate::inject::mode::locate_menu_items`]，判据依据 = 实机
///    取证档案 §1/§4/§5 的逐字原文）并过一致性闸（`menu_items_coherent`）；第三段的
///    定位用**确认框的肯定项关键词**（[`crate::inject::mode::FULL_ACCESS_AFFIRMATIVE_KEYWORD`]）。
///    认不出就直接**中止且不投递任何键**（如实回执）。也就是说各段**只对「确实是那个
///    菜单/那个确认框」的屏**出手；屏上是别的对话框（包括用户在两次注入之间手动触发
///    的）时，锚匹配不上 → 中止。
/// 3. **导航走闭环**（[`crate::inject::mode::navigate_until_highlighted`]）：每一步都
///    重新屏读、复核高亮存在且位移恰好 1 行且标签合法；`enter` 只在标签等于目标行时
///    发出。**不再**走审批路径的 `navigation_sequence_directional`（那条是「一次算步进
///    + 盲发」，正是本批被实机证据推翻的部分；审批路径仍在用它，勿动）。
///
/// **与 approve 端点 `dialog:N` 路径的关系（为什么不复用那条路）**：approve 的
/// 导航序列是**一次请求内的单段**（屏上已有对话框，投递 ↓×k+Enter 即可），而权限档
/// 切换需要**先开菜单**——若拆成两次请求（前端先 POST 开菜单、再 POST 导航），中间
/// 用户可介入、菜单可消失，且第二段会被守卫拒（就是上面第 1 条的死锁）。故各段收在
/// 同一 handler 内：守卫只过一道，菜单生命周期完全在同一临界区。
///
/// **守卫覆盖面的如实申报**：本函数的菜单路径**不再重入**守卫，因此「第一段与第二段
/// 之间**用户手动**在终端里触发了另一个对话框」这条极窄窗口不在守卫覆盖内。窗口长度
/// = 第一段回车到菜单屏读到（≤ `MENU_POLL_TOTAL_MS`），且此间 兔维斯 侧持有
/// `INFLIGHT` 守卫（同一会话的其它注入被让位），实际可达性极低。**不假装这是全覆盖**。
///
/// # codex `/plan` 运行中不可用（§2.6 表末）→ 如实回执
///
/// 判据 = [`crate::inject::mode::codex_plan_busy`]（只对 codex × 模式组 × Plan；
/// 「运行中」复用 [`crate::inject::queue::is_running`] 三态口径）。命中 → 200
/// `{status:"failed", error:"…"}`，**零注入**（codex 自己会回 `Plan mode unavailable
/// right now.`，兔维斯 提前拦下并说清楚）。**不落审计**（无投递发生，与忙让位同口径）。
///
/// # 回执如实（裁5 + 红线 4）
///
/// 回读成功且命中 → `verified=true`；回读成功但**不是**目标档 →
/// `verified=false` + `hint` 报出两边（不假装成功）；无法判定（无回读源/屏读失败）
/// → `verified=false` + 人工核对提示。`dialogChecked` 同丁T3。
///
/// **D20(a) 起回读是动态轮询**（旧实现是「固定睡 150ms 后单次读」——用户实机观察①
/// 报出的「回读与预期不符」正由此而来）。三态语义与上面**逐字一致**，只是判定取自
/// **窗内最后一拍**（命中则提前停）；窗与步长见
/// [`crate::inject::timing::MODE_READBACK_POLL_TOTAL_MS`] / `timing::POLL_STEP_MS`。
///
/// # 对话框在场守卫（丁T3 §2.7，裁8/9）—— `blocked_by_dialog`
///
/// **问题 5 实锤**：审计 17:36–38 连点 17 次模式钮，全部落进终端上那个待决对话框
/// ——`shift+tab` 被对话框当成导航键、斜杠命令文本成了选择题的输入，用户的意图
/// （切档）与终端的理解（「选第一项」）完全脱节，且**回合被打断**。
///
/// 修法：投递前屏读可见窗口，[`crate::inject::dialog::blocks_control_injection`] 判
/// 「编号选项对话框在场」→ **拒绝本轮注入**，回 409 `blocked_by_dialog` + 中文文案
/// （与 `no_mechanism` 同用 409 CONFLICT：二者都是「当前状态不允许这个动作」，不是
/// 参数错误也不是授权问题）。**Key 路（shift+tab）与 Text 路（斜杠命令）与 Menu 路
/// （两段式的第一段）同受此门**——三路都在本函数内、都在投递之前，守卫位置天然
/// 覆盖（不是两处判据；第二段为何不再重入见上节）。
///
/// **零注入零审计**：拒绝发生在任何注入调用与任何 `endpoint_audit` 之前（与
/// session-approve / session-question 的「校验失败不投递不落审计」同口径）——账实
/// 一致的前提是「账只记真发生过的事」。
///
/// **检测能力缺失时的处置（明确裁决）**：探针返回 `None`（非 Windows 无屏读 /
/// AttachConsole 失败 / 解析无簇）→ **放行**，并在回执里带 `dialogChecked:false`
/// 如实标注「本次未做在场检测」。理由见
/// [`crate::inject::dialog::blocks_control_injection`] 的文档：能力缺失 ≠ 对话框在场，
/// 把二者混同会让 macOS 的模式钮永久不可用、且回执文案会说假话（「终端有待决对话框」
/// 是我们并不知道的事）。`dialogChecked:true` 时该字段为真，前端可据此选择是否向用户
/// 说明守卫已生效。
/// POST /m/api/v1/session-mode/menu 请求体（camelCase；字段全 default——缺参不触发
/// axum 提取器 422，由 handler 统一按契约给 400）。
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionModeMenuReq {
    #[serde(default)]
    pub session_id: String,
    /// 动作：`open`（开菜单并读回选项）/ `pick`（按用户点选的屏上编号敲键）
    #[serde(default)]
    pub action: String,
    /// `pick` 用：用户点选的**屏上编号**（1..=9）
    #[serde(default)]
    pub number: Option<u32>,
}

/// picker 端点的错误码（与 `session_mode_switch` 分诊口径一致）
fn mode_menu_err(status: StatusCode, code: &str, reason: Option<&str>) -> Response {
    let mut body = serde_json::json!({ "error": code });
    if let Some(r) = reason {
        body["reason"] = serde_json::json!(r);
    }
    json_no_store(status, body)
}

/// **`POST /m/api/v1/session-mode/menu`**——codex 权限组的「终端菜单单选题」两动作
/// （2026-09-23 用户方案）。
///
/// # 为什么需要这条端点（而不是复用 `session-mode/switch`）
///
/// 旧路径是「后端猜目标档的屏上编号 → 自己敲」。用户实机走查暴露的问题：档位编号会
/// 随 Guardian 配置前移（`Approve for me` 缺席时 `Full Access` 从 4 变 3），而前端文案
/// 与后端逻辑都按「4→1」写死——**猜编号这件事本身不可靠**。用户方案把这一步交给用户：
/// 兔维斯 只负责**读回终端菜单的选项表**（编号 = 屏上实读值、文本 = 屏上原文），用户点哪
/// 一项就敲哪个数字键。于是「猜」被消灭，而不是被修得更准。
///
/// # 两动作
///
/// - `action:"open"`：清场（残留 overlay + 输入行纯净）→ `/permissions` + enter →
///   等 ≥0.5s → 读回菜单选项表 → `{status:"menu", options:[…]}`；
/// - `action:"pick"`：**先屏读确认菜单/确认框确实在屏**（不在 → 零投递，如实拒绝）
///   → 发用户点选的数字键（无回车）→ 若屏上出现 Full Access 确认框 →
///   `{status:"confirm", options:[…]}`（二阶段继续交给用户点）；否则做回执核验 →
///   `{status:"done", verified, hint, …}`。
///
/// # 守卫与审计
///
/// 复用 `mode_switch_block` 三态（对话框在场 / kimi 问答待决 / codex 模式组运行中），
/// 但 codex 自己的权限菜单/确认框从「对话框在场」判据里**豁免**（否则 picker 会被自己
/// 的守卫拦死——菜单的编号行本身就是编号簇）。审计经 `endpoint_audit`（action=`mode`，
/// 摘要含「终端菜单第 N 项」）。
pub async fn session_mode_menu(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Json(req): Json<SessionModeMenuReq>,
) -> Response {
    let sid = req.session_id.trim().to_string();

    if sid.is_empty() {
        return bad_request();
    }
    let action = req.action.trim().to_string();
    if action != "open" && action != "pick" {
        return bad_request();
    }
    let Some((device_id, device_name)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    let (_policy_permit, _policy_session) = match legacy_policy_permit(&st, &sid).await {
        Ok(permit) => permit,
        Err(response) => return response,
    };
    let Some(session) = _policy_session else {
        return mode_menu_err(StatusCode::NOT_FOUND, "no_session", None);
    };
    let tool = session.agent_type.tool_id().to_string();
    // ===== codex APP 止血门（Task 3）=====
    // 门位 = 会话定位后、一切屏读与注入**之前**（APP 无屏可读——先于守卫探测与菜单读）。
    // 审计摘要走与成功臂**同一个** [`menu_audit_content`]（M-a：三处各写一份迟早漂移）；
    // pick 的 number 400 门在更后方，缺号时按缺省摘要如实记。留痕走单点
    // [`audit_app_form_pending`]（tool 恒 codex——判据单点保证）。
    if codex_app_form(&session) {
        let audit_content = menu_audit_content(&action, req.number);
        audit_app_form_pending(&st, &device_id, &device_name, &sid, &audit_content, "mode");
        // 回执走本端点统一错误壳 `mode_menu_err`（error + reason）
        return mode_menu_err(
            StatusCode::CONFLICT,
            APP_FORM_PENDING_CODE,
            Some(APP_FORM_PENDING_REASON),
        );
    }
    if tool != "codex" {
        // 单选面板目前**只有 codex**（kimi 菜单无屏上编号，数字直达不适用；其余工具
        // 无权限菜单）。如实拒绝，不假装支持。
        return mode_menu_err(
            StatusCode::CONFLICT,
            "no_mechanism",
            Some("终端菜单选择仅支持 codex（其它工具的权限档不提供屏上编号）"),
        );
    }
    if session.pid == 0 {
        return mode_menu_err(
            StatusCode::CONFLICT,
            "no_mechanism",
            Some("该会话没有可读屏的终端进程"),
        );
    }
    // ===== 守卫（三态，与 switch 端点同源；codex 自身 overlay 豁免）=====
    let pid = session.pid;
    let guard_st = st.clone();
    let guard_sid = sid.clone();
    let guard = policy::spawn_blocking(_policy_permit.clone(), move || {
        let dialog = (guard_st.dialog_probe)(guard_sid.as_str(), pid);
        let screen = (guard_st.screen_probe)(guard_sid.as_str(), pid);
        (dialog, screen)
    })
    .await;
    let (dialog_options, screen_lines) = match guard {
        Ok(v) => v,
        Err(e) => {
            log::error!("session-mode/menu 守卫探测任务异常: {e}");
            (None, None)
        }
    };
    // codex 自身 overlay 在场 → 从「对话框在场」判据豁免（见函数文档）
    let own_overlay = screen_lines
        .as_ref()
        .map(|l| {
            let lowered: Vec<String> = l.iter().map(|x| x.to_lowercase()).collect();
            crate::inject::mode::codex_overlay_present(&lowered)
        })
        .unwrap_or(false);
    let dialog_checked = dialog_options.is_some();
    let dialog_blocked =
        crate::inject::dialog::blocks_control_injection(dialog_options.as_deref()) && !own_overlay;
    let is_running = crate::inject::queue::is_running(&session.status);
    // codex 模式组的运行中拦截不适用本端点（本端点只服务权限组）；对话框在场仍拦
    // （用户消息/自由文本不该在别的工具对话框待决时打进终端）
    if dialog_blocked {
        log::debug!("picker 被拒：屏读见编号选项对话框（非 codex 自身 overlay）");
        return mode_menu_err(
            StatusCode::CONFLICT,
            "blocked_by_dialog",
            Some(DIALOG_BLOCKS_CONTROL_REASON),
        );
    }
    let _ = is_running;
    let spec = crate::inject::families::family_for(&tool)
        .unwrap_or(crate::inject::families::FALLBACK_SPEC);
    let injector = st.injector.clone();
    if action == "open" {
        // ===== open：清场 → 开菜单 → 读回选项表 =====
        let do_sid = sid.clone();
        // 闭包返回 `Result<Result<Vec<..>, String>, String>`：外 Err = 忙让位（哨兵），
        // 内 Err = 真失败（与 `menu_stages` 的两层语义同源）
        let r = policy::spawn_blocking(
            _policy_permit.clone(),
            move || -> Result<Result<Vec<crate::inject::dialog::DialogOption>, String>, String> {
                let Some(_guard) = crate::inject::queue::try_acquire_inflight(&do_sid) else {
                    return Ok(Err(String::new())); // 忙让位：空文案，外层据此给 busy 回执
                };
                let key_delay = || {
                    std::thread::sleep(std::time::Duration::from_millis(
                        crate::inject::families::SUBMIT_DELAY_MS,
                    ))
                };
                let mut terminal = crate::inject::mode::Closures {
                    read: || read_screen_lines(pid),
                    send: |key: &str| {
                        let r = injector.locate_and_send_key_spec(pid, key, &spec);
                        if r.is_ok() {
                            key_delay();
                        }
                        r
                    },
                    settle: key_delay,
                };
                let out = crate::inject::mode::run_codex_menu_open(
                    || {
                        injector
                            .locate_and_inject_spec(pid, "/permissions", &spec)
                            .and_then(|()| {
                                std::thread::sleep(std::time::Duration::from_millis(
                                    crate::inject::families::SUBMIT_DELAY_MS,
                                ));
                                injector.locate_and_send_key_spec(pid, "tab", &spec)
                            })
                    },
                    || poll_menu_options(pid),
                    || {
                        std::thread::sleep(std::time::Duration::from_millis(
                            crate::inject::timing::MODE_STEP_MIN_GAP_MS,
                        ))
                    },
                    &mut terminal,
                );
                Ok(out)
            },
        )
        .await;
        let (result_str, response) = match r {
            Ok(Ok(Ok(opts))) => {
                let items: Vec<serde_json::Value> = opts
                    .iter()
                    .map(|o| {
                        serde_json::json!({
                            "number": o.number,
                            "label": o.label,
                            "highlighted": o.highlighted,
                        })
                    })
                    .collect();
                (
                    "ok".to_string(),
                    json_no_store(
                        StatusCode::OK,
                        serde_json::json!({
                            "status": "menu",
                            "options": items,
                            "dialogChecked": dialog_checked,
                        }),
                    ),
                )
            }
            Ok(Ok(Err(e))) if e.is_empty() => (
                "busy".to_string(),
                json_no_store(
                    StatusCode::OK,
                    serde_json::json!({
                        "status": "failed",
                        "error": "RAPI_DELIVERY_BUSY: 投递进行中，请稍后重试"
                    }),
                ),
            ),
            Ok(Ok(Err(e))) => (
                format!("failed:{e}"),
                json_no_store(
                    StatusCode::OK,
                    serde_json::json!({ "status": "failed", "error": e }),
                ),
            ),
            Ok(Err(e)) => {
                log::error!("session-mode/menu open 任务异常: {e}");
                (
                    "internal".to_string(),
                    mode_menu_err(StatusCode::INTERNAL_SERVER_ERROR, "internal", None),
                )
            }
            Err(e) => {
                log::error!("session-mode/menu open 任务异常: {e}");
                (
                    "internal".to_string(),
                    mode_menu_err(StatusCode::INTERNAL_SERVER_ERROR, "internal", None),
                )
            }
        };
        endpoint_audit(
            &st,
            &device_id,
            &device_name,
            &tool,
            &sid,
            // M-a：摘要与止血门拒绝臂共用同一格式化（`open` 形态）
            &menu_audit_content("open", None),
            "mode",
            &result_str,
        );
        return response;
    }
    // ===== pick：硬前置（overlay 在屏）→ 发数字键 → 确认框 / 回执 =====
    let Some(number) = req.number else {
        return bad_request();
    };
    let pick_sid = sid.clone();
    let pick_tool = tool.clone();
    let r = policy::spawn_blocking(
        _policy_permit.clone(),
        move || -> Result<PickOutcome, String> {
            let Some(_guard) = crate::inject::queue::try_acquire_inflight(&pick_sid) else {
                return Err("RAPI_DELIVERY_BUSY: 投递进行中，请稍后重试".to_string());
            };
            let key_delay = || {
                std::thread::sleep(std::time::Duration::from_millis(
                    crate::inject::families::SUBMIT_DELAY_MS,
                ))
            };
            // **T4-F4 基线**（spec §3.2 pick 前读闸「记基线」）：发键前的屏 capture——
            // Done 路的核验判据升级为内容集差分（`event_line_is_new`）：回执行必须
            // **新于基线**才算本次成功的证据（旧行留存/重复选择不作证据——R1c）。
            let baseline = crate::inject::mode::capture_mode_switch_baseline(
                &read_screen_lines(pid).unwrap_or_default(),
            );
            let mut terminal = crate::inject::mode::Closures {
                read: || read_screen_lines(pid),
                send: |key: &str| {
                    let r = injector.locate_and_send_key_spec(pid, key, &spec);
                    if r.is_ok() {
                        key_delay();
                    }
                    r
                },
                settle: key_delay,
            };
            let pick = crate::inject::mode::run_codex_menu_pick(
                number,
                || read_screen_lines(pid),
                || poll_confirm_cluster(pid),
                || {
                    std::thread::sleep(std::time::Duration::from_millis(
                        crate::inject::timing::MODE_STEP_MIN_GAP_MS,
                    ))
                },
                &mut terminal,
            )?;
            match pick {
                crate::inject::mode::MenuPick::Confirm(cluster) => {
                    if cluster.is_empty() {
                        // 确认框在屏但选项读不到 → 如实回执（前端提示重新读取）
                        return Ok(PickOutcome::ConfirmUnreadable);
                    }
                    let opts: Vec<crate::inject::dialog::DialogOption> = cluster;
                    Ok(PickOutcome::Confirm(opts))
                }
                crate::inject::mode::MenuPick::Done {
                    screen,
                    from_confirm_box,
                } => {
                    if from_confirm_box {
                        // **确认框阶段**（T4-F4）：发的是确认框里的键。按 number 分判：
                        // 1（Yes）→ 确认框已消失 = Full Access 生效，回执核验走
                        // **基线差分**（重读一屏找新于基线的回执行——内核 Done 时 screen
                        // 为空集，此处重读）；2（Cancel）→ 预期 = 回菜单 + 无新行，读屏
                        // 分「回菜单」/「仍在确认框」/「读不到」三态如实回执
                        // （confirm-cancelled 形态供前端重开菜单表）。
                        if number == 1 {
                            // **有界轮询**（2026-10-10 用户指令：单拍读屏升级为与模式
                            // toggle 同款核验窗——100ms/拍 × `MODE_SWITCH_VERIFY_POLL_TOTAL_MS`
                            // 换算拍数；T6 实测时延 ≤124ms，轮询只为重绘慢的拍兜住，
                            // 命中即停不多等）：每拍找「新于基线的回执行」，队首拍可能
                            // 还是旧态（确认框消失/回执行打印有延迟），命中即收。
                            let rounds = crate::inject::timing::poll_rounds(
                                crate::inject::timing::MODE_SWITCH_VERIFY_POLL_TOTAL_MS,
                            );
                            let (new_receipt, after) = crate::inject::mode::poll_screen_until(
                                rounds,
                                || read_screen_lines(pid),
                                || {
                                    std::thread::sleep(std::time::Duration::from_millis(
                                        POLL_STEP_MS,
                                    ))
                                },
                                |ls| {
                                    crate::inject::mode::latest_new_permission_receipt(
                                        ls, &baseline,
                                    )
                                },
                            );
                            return Ok(PickOutcome::Done {
                                receipt: new_receipt,
                                screen_tail: after.iter().rev().take(6).cloned().collect(),
                            });
                        }
                        // Cancel（number == 2）：确认框消失后屏上是什么——同款有界轮询：
                        // 每拍先判「异常新回执行」（Cancel 却打了行 → 如实上交），再判
                        // 「菜单回到屏上」（预期形态 → 已取消）；窗尽（确认框仍在/读不到
                        // 屏/无菜单）→ 不装「已取消」，按不确定态交回用户。
                        let rounds = crate::inject::timing::poll_rounds(
                            crate::inject::timing::MODE_SWITCH_VERIFY_POLL_TOTAL_MS,
                        );
                        enum CancelPoll {
                            Cancelled,
                            NewReceipt(String),
                        }
                        let (poll, after) = crate::inject::mode::poll_screen_until(
                            rounds,
                            || read_screen_lines(pid),
                            || std::thread::sleep(std::time::Duration::from_millis(POLL_STEP_MS)),
                            |ls| {
                                if let Some(seen) =
                                    crate::inject::mode::latest_new_permission_receipt(
                                        ls, &baseline,
                                    )
                                {
                                    return Some(CancelPoll::NewReceipt(seen));
                                }
                                let low: Vec<String> =
                                    ls.iter().map(|l| l.to_lowercase()).collect();
                                if crate::inject::mode::codex_overlay_kind(&low)
                                    == Some(crate::inject::mode::CodexOverlay::PermissionMenu)
                                {
                                    return Some(CancelPoll::Cancelled);
                                }
                                None
                            },
                        );
                        match poll {
                            // 预期形态：确认框消失、菜单回到屏上、无新回执行 → 已取消
                            Some(CancelPoll::Cancelled) => {
                                return Ok(PickOutcome::ConfirmCancelled)
                            }
                            // 异常：Cancel 却打了新回执行——如实上交，不装「已取消」
                            Some(CancelPoll::NewReceipt(seen)) => {
                                return Ok(PickOutcome::Done {
                                    receipt: Some(seen),
                                    screen_tail: after.iter().rev().take(6).cloned().collect(),
                                });
                            }
                            // 窗尽：键被吞或状态不明——如实交回用户
                            // （Confirm 空表 → 前端提示重新读取）
                            None => return Ok(PickOutcome::ConfirmCancelledUncertain),
                        }
                    }
                    // 菜单阶段 Done：回执核验 = **新于基线**的回执行（内容集差分；
                    // 目标档未知——用户点的是屏上编号——故按「锚在屏」取最新，但旧行
                    // 不作本次证据）
                    let seen =
                        crate::inject::mode::latest_new_permission_receipt(&screen, &baseline)
                            .or_else(|| {
                                // 差分判据全空时退回「锚在屏」（双代词形兼容通道：0.154 旧锚
                                // `permissions updated to` 不进事件行解析、0.160.0 新词形
                                // 行若因基线差分竞态漏判也在此兜回——见
                                // `mode::permission_receipt_seen`）
                                crate::inject::mode::permission_receipt_seen(&pick_tool, &screen)
                            });
                    Ok(PickOutcome::Done {
                        receipt: seen,
                        screen_tail: screen.iter().rev().take(6).cloned().collect::<Vec<_>>(),
                    })
                }
            }
        },
    )
    .await;
    let (result_str, response) = match r {
        Ok(Ok(o)) => {
            // 权限档记忆回填（终审 P0-1）：Done = 权限切换成功的另一条主链——菜单
            // 阶段直达 / 确认框 Yes / Cancel 却打出新回执行的异常态，三者 Done 都
            // 携带「屏上最新回执行 + 底部 6 行窗」。屏面反查可解析档即写「上次切换」
            // （[`remember_permission_tier_from_screen`]：0.154 旧锚行不进解析不写、
            // 不猜档）；Confirm / confirm-cancelled / 不确定态走不到本臂（零写入）。
            if let PickOutcome::Done { screen_tail, .. } = &o {
                remember_permission_tier_from_screen(&st.store, &sid, screen_tail);
            }
            let body = match &o {
                PickOutcome::Confirm(opts) => {
                    let items: Vec<serde_json::Value> = opts
                        .iter()
                        .map(|x| {
                            serde_json::json!({
                                "number": x.number,
                                "label": x.label,
                                "highlighted": x.highlighted,
                            })
                        })
                        .collect();
                    serde_json::json!({
                        "status": "confirm",
                        "options": items,
                        "dialogChecked": dialog_checked,
                    })
                }
                PickOutcome::ConfirmUnreadable => serde_json::json!({
                    "status": "confirm",
                    "options": [],
                    "hint": "终端已弹出风险确认框，但选项未读到——请点「重新读取」再选",
                    "dialogChecked": dialog_checked,
                }),
                // T4-F4：确认框阶段发 2（Cancel）→ 确认框消失、菜单回到屏上、无新
                // 回执行 = 已取消（前端据此重开菜单表；不写记忆、verified 不带）
                PickOutcome::ConfirmCancelled => serde_json::json!({
                    "status": "confirm-cancelled",
                    "hint": "已取消 Full Access 确认，菜单已回到屏上",
                    "dialogChecked": dialog_checked,
                }),
                // Cancel 后状态不明（确认框仍在/读不到屏/无菜单）——不装「已取消」
                PickOutcome::ConfirmCancelledUncertain => serde_json::json!({
                    "status": "confirm",
                    "options": [],
                    "hint": "已投递取消（2），但终端状态未按预期回到菜单——请点「重新读取」核对终端",
                    "dialogChecked": dialog_checked,
                }),
                PickOutcome::Done { receipt, .. } => serde_json::json!({
                    "status": "done",
                    // 用户点的是屏上编号，后端不知道对应哪个 wire 档 —— 见 PickOutcome 文档
                    "verified": receipt.is_some(),
                    "hint": match receipt {
                        Some(line) => format!("终端回执：{line}"),
                        None => "已按你点选的编号投递，但未在屏上读到成功回执——请人工核对终端".to_string(),
                    },
                    "dialogChecked": dialog_checked,
                }),
            };
            ("ok".to_string(), json_no_store(StatusCode::OK, body))
        }
        Ok(Err(e)) => (
            format!("failed:{e}"),
            mode_menu_err(StatusCode::OK, "pick_failed", Some(&e)),
        ),
        Err(e) => {
            log::error!("session-mode/menu pick 任务异常: {e}");
            (
                "internal".to_string(),
                mode_menu_err(StatusCode::INTERNAL_SERVER_ERROR, "internal", None),
            )
        }
    };
    endpoint_audit(
        &st,
        &device_id,
        &device_name,
        &tool,
        &sid,
        // M-a：摘要与止血门拒绝臂共用同一格式化（`pick` + 编号形态）
        &menu_audit_content("pick", Some(number)),
        "mode",
        &result_str,
    );
    response
}

/// pick 的走向（端点内部类型）
enum PickOutcome {
    /// 屏上出现 Full Access 二次确认框——选项表交用户点
    Confirm(Vec<crate::inject::dialog::DialogOption>),
    /// 确认框在屏但选项读不到
    ConfirmUnreadable,
    /// 确认框阶段发 2（Cancel）→ 确认框消失、菜单回到屏上、无新回执行 = 已取消
    /// （T4-F4 新回执态 `{status:"confirm-cancelled"}`，前端据此重开菜单表）
    ConfirmCancelled,
    /// 确认框阶段发 2（Cancel）但终端状态未按预期（确认框仍在/读不到屏/无菜单）
    /// ——不装「已取消」，按 confirm 空表交回用户重新读取
    ConfirmCancelledUncertain,
    /// 无确认框：`receipt` = 屏上读到的成功回执行原文（None = 未读到）。
    /// T4-F4 起判据 = **新于基线**的事件行（内容集差分）优先，旧锚兼容通道兜底。
    /// `screen_tail` = Done 时屏面底部 6 行（终审 P0-1 起被记忆回填消费——
    /// [`remember_permission_tier_from_screen`] 自底向上反查最新可解析回执行）。
    Done {
        receipt: Option<String>,
        screen_tail: Vec<String>,
    },
}

/// codex 菜单选项的生产轮询（picker 的 `open` 用）：窗内读回选项表。
#[cfg(windows)]
fn poll_menu_options(pid: u32) -> Result<Option<Vec<crate::inject::dialog::DialogOption>>, String> {
    let rounds =
        crate::inject::timing::poll_rounds(crate::inject::timing::CODEX_MENU_OPEN_POLL_TOTAL_MS)
            .max(1);
    for i in 0..rounds {
        match crate::inject::windows_console::read_screen_window(pid) {
            Ok(lines) => {
                let lowered: Vec<String> = lines.iter().map(|l| l.to_lowercase()).collect();
                if let Some(opts) = crate::inject::mode::codex_menu_options(&lines, &lowered) {
                    return Ok(Some(opts));
                }
            }
            Err(e) => log::debug!("菜单选项屏读失败（pid={pid}: {e}）"),
        }
        if i + 1 < rounds {
            std::thread::sleep(std::time::Duration::from_millis(POLL_STEP_MS));
        }
    }
    Ok(None)
}

/// 非 Windows：无屏读 → 恒 None（如实降级，与其它屏读路径同口径）。
#[cfg(not(windows))]
fn poll_menu_options(
    _pid: u32,
) -> Result<Option<Vec<crate::inject::dialog::DialogOption>>, String> {
    Ok(None)
}

/// **`GET /m/api/v1/session-mode/menu?session_id=`**——**纯屏读、零注入**：读回当前
/// 屏上的菜单/确认框选项表（供移动端面板的「重新读取」重同步）。
///
/// 与 POST 的 `open` 动作的区别：本端点**不注入任何东西**（不 `/permissions`、不清场），
/// 只回答「此刻屏上有什么」。用途：
/// - 用户手动在终端开了菜单，想在手机上点选；
/// - 上一步读屏竞态（面板显示的选项与终端不一致）时重同步。
///
/// 响应：`{status:"menu", options:[…]}` / `{status:"confirm", options:[…]}` /
/// `{status:"none"}`（屏上无 overlay）。
pub async fn session_mode_menu_read(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(sid) = params
        .get("session_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return bad_request();
    };

    if device_identity(&st, &headers).is_none() {
        return forbidden_defense();
    }
    let (_policy_permit, _policy_session) = match legacy_policy_permit(&st, &sid).await {
        Ok(permit) => permit,
        Err(response) => return response,
    };
    let found = policy::spawn_blocking(_policy_permit.clone(), move || _policy_session).await;
    let session = match found {
        Ok(Some(s)) => s,
        Ok(None) => return mode_menu_err(StatusCode::NOT_FOUND, "no_session", None),
        Err(e) => {
            log::error!("session-mode/menu 读取任务异常: {e}");
            return mode_menu_err(StatusCode::INTERNAL_SERVER_ERROR, "internal", None);
        }
    };
    if session.agent_type.tool_id() != "codex" {
        return mode_menu_err(
            StatusCode::CONFLICT,
            "no_mechanism",
            Some("终端菜单选择仅支持 codex"),
        );
    }
    let pid = session.pid;
    let read_sid = sid.clone();
    let read_st = st.clone();
    let r = policy::spawn_blocking(
        _policy_permit.clone(),
        move || -> (String, Vec<serde_json::Value>) {
            let Some(lines) = (read_st.screen_probe)(read_sid.as_str(), pid) else {
                return ("none".to_string(), Vec::new());
            };
            let lowered: Vec<String> = lines.iter().map(|l| l.to_lowercase()).collect();
            match crate::inject::mode::codex_overlay_kind(&lowered) {
                Some(crate::inject::mode::CodexOverlay::PermissionMenu) => {
                    let items = crate::inject::mode::codex_menu_options(&lines, &lowered)
                        .unwrap_or_default()
                        .iter()
                        .map(|o| {
                            serde_json::json!({
                                "number": o.number,
                                "label": o.label,
                                "highlighted": o.highlighted,
                            })
                        })
                        .collect();
                    ("menu".to_string(), items)
                }
                Some(crate::inject::mode::CodexOverlay::FullAccessConfirm) => {
                    // 确认框：用簇解析（与 poll_confirm_cluster 同源）
                    let items = crate::inject::dialog::parse_dialog_clusters(&lines)
                        .into_iter()
                        .find(|c| {
                            c.iter().any(|o| {
                                o.label
                                    .to_lowercase()
                                    .contains(crate::inject::mode::FULL_ACCESS_AFFIRMATIVE_KEYWORD)
                            })
                        })
                        .unwrap_or_default()
                        .iter()
                        .map(|o| {
                            serde_json::json!({
                                "number": o.number,
                                "label": o.label,
                                "highlighted": o.highlighted,
                            })
                        })
                        .collect();
                    ("confirm".to_string(), items)
                }
                None => ("none".to_string(), Vec::new()),
            }
        },
    )
    .await;
    match r {
        Ok((status, items)) => json_no_store(
            StatusCode::OK,
            serde_json::json!({ "status": status, "options": items }),
        ),
        Err(e) => {
            log::error!("session-mode/menu 读取任务异常: {e}");
            mode_menu_err(StatusCode::INTERNAL_SERVER_ERROR, "internal", None)
        }
    }
}

pub async fn session_mode_switch(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Json(req): Json<SessionModeReq>,
) -> Response {
    let sid = req.session_id.trim().to_string();

    let target = req.target.trim().to_string();
    // 裁7：退役档在此**不可解析**（MamMode::parse 无对应 wire 词）→ 400
    let Some(mode) = crate::inject::mode::MamMode::parse(&target) else {
        return bad_request();
    };
    let requested_group = match req.group.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(g) => match crate::inject::mode::ModeGroupId::parse(g) {
            Some(id) => Some(id),
            None => return bad_request(),
        },
    };
    if sid.is_empty() {
        return bad_request();
    }
    let Some((device_id, device_name)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    let (_policy_permit, _policy_session) = match legacy_policy_permit(&st, &sid).await {
        Ok(permit) => permit,
        Err(response) => return response,
    };
    // 任务 8 旧路径防双投屏障：切档也是旧写入口（终端键序）——取同会话 read permit
    // 持到注入与落账结束；归属复查在会话查找的**同一 spawn_blocking 临界区**内
    // （先于组推断与任何屏读）。
    let _native_permit = st.opencode_native.try_legacy_permit(&sid).await;
    // 会话查找 + 组推断 + 序列构造（一个 spawn_blocking；锁纪律同 approve）
    let probe_st = st.clone();
    let probe_sid = sid.clone();
    let lookup =
        match policy::spawn_blocking(_policy_permit.clone(), move || -> Result<_, String> {
            let session = _policy_session.ok_or_else(|| "no_session".to_string())?;
            // ===== 任务 8：原生归属屏障（同临界区复查，先于组推断/屏读/注入）=====
            // 已归 Native 的会话：切档键序永不交付给旧 FIFO（409 OC_ROUTE_CHANGED）。
            // M-2：归属读失败按内部错误上行（不得当成「未归原生」放行）。
            match native_owned(&probe_st, &probe_sid) {
                Ok(true) => return Err(super::opencode_native::ROUTE_CHANGED_ERR.to_string()),
                Ok(false) => {}
                Err(e) => {
                    log::error!("session-mode/switch 原生归属读取失败（会话 {probe_sid}）: {e}");
                    return Err("internal".to_string());
                }
            }
            let tool = session.agent_type.tool_id().to_string();
            // codex APP 止血门（Task 3）：门位 = 会话定位后、组推断与**任何屏读/注入之前**
            //（下方的 read_mode_from_screen 对 APP 会话就是 AttachConsole 0x80070006 的
            // 错误通道）。错误码经 Err 串上行，审计 + 409 回执在 lookup 的拒绝分支。
            if codex_app_form(&session) {
                return Err(APP_FORM_PENDING_CODE.to_string());
            }
            // 组推断（旧客户端不带 group 的兼容口径；显式 group 必须存在于结构）
            let group = crate::inject::mode::resolve_group(&tool, requested_group, mode)
                .map_err(|_| "no_mechanism".to_string())?;
            // 该组里这一档是否可选（不可选 = 如实拒绝，附组内给出的原因）
            let spec = crate::inject::mode::mode_structure(&tool)
                .group(group)
                .ok_or_else(|| "no_mechanism".to_string())?;
            if let Some(tier) = spec.tiers.iter().find(|t| t.mode == mode) {
                if !tier.selectable {
                    log::debug!("切档不可选（{tool}/{}）：{mode:?}", group.wire());
                    return Err("no_mechanism".to_string());
                }
            }
            let plan = crate::inject::mode::mode_switch_plan(&tool, group, mode).map_err(|r| {
                log::debug!("切档不可用（{tool}/{}）：{r:?}", group.wire());
                "no_mechanism".to_string()
            })?;
            // 组内目标档的**屏显标签**（回执与按钮标签同源）
            let label = spec
                .tiers
                .iter()
                .find(|t| t.mode == mode)
                .map(|t| t.label)
                .unwrap_or_else(|| mode.label());
            let readback = crate::inject::mode::mode_readback_supported(&tool);
            // 切档前的当前档（步进组的预期档要按环序算）——屏读一次
            let before = read_mode_from_screen(&probe_st, &session, &tool, readback);
            Ok((session, tool, group, plan, readback, label, before))
        })
        .await
        {
            Ok(v) => v,
            Err(e) => {
                log::error!("session-mode 会话扫描任务异常: {e}");
                return json_no_store(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({ "error": "internal" }),
                );
            }
        };
    let (session, tool, group, plan, readback, label, before) = match lookup {
        Ok(v) => v,
        Err(code) => {
            // codex APP 止血门（Task 3）：409 + 审计（其余校验失败码维持零审计口径
            //——本条是投递路拒绝，须留痕供事后核对）。留痕走单点
            // [`audit_app_form_pending`]（tool 恒 codex）。组词与档标签是纯函数，拒绝臂
            // 就地重算：档标签与成功臂**同源**（tier 屏显标签，非 MamMode 通用名）；
            // 显式组与目标档错配（resolve_group Err）时按推断组如实记（None 推断 =
            // 该档实际所属组），两组均解析不出才兜底 Mode 组词（防御位——codex 全档
            // 均落两组之一，按构造不可达）。
            if code == APP_FORM_PENDING_CODE {
                let group = crate::inject::mode::resolve_group("codex", requested_group, mode)
                    .or_else(|_| crate::inject::mode::resolve_group("codex", None, mode))
                    .unwrap_or(crate::inject::mode::ModeGroupId::Mode);
                let label = crate::inject::mode::mode_structure("codex")
                    .group(group)
                    .and_then(|spec| spec.tiers.iter().find(|t| t.mode == mode).map(|t| t.label))
                    .unwrap_or_else(|| mode.label());
                // 组词与档标签是纯函数，拒绝臂就地重算后走**与成功臂同一个**
                // [`mode_audit_content`]（M4：两臂各写一份格式化迟早漂移，而账本
                // 正是拿它对账）
                let audit_content = mode_audit_content(group, label);
                audit_app_form_pending(&st, &device_id, &device_name, &sid, &audit_content, "mode");
                return app_form_pending_response();
            }
            // 任务 8：原生归属屏障拒绝——统一 409 OC_ROUTE_CHANGED 回执（零注入零审计）
            if code == super::opencode_native::ROUTE_CHANGED_ERR {
                return super::opencode_native::route_changed_response();
            }
            // M-2：归属读失败（fail-closed）——内部错误，绝不按「未归原生」继续
            if code == "internal" {
                return json_no_store(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({ "error": "internal" }),
                );
            }
            let status = if code == "no_session" {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::CONFLICT
            };
            return json_no_store(status, serde_json::json!({ "error": code }));
        }
    };
    // ===== 丁T3 接入① + 批次戊 E3②：投递前拦截判定（单点 [`mode_switch_block`]）=====
    //
    // 屏读在**投递之前**（与机制分派无关——Key/Text/Menu 三路都要过这道门），且在任何
    // 注入调用与任何审计写入之前：拒绝 = 零注入零审计（与 approve/question 端点的
    // 校验失败口径一致）。屏读是阻塞 FFI，故放进 spawn_blocking（与既有端点纪律同）。
    //
    // 探针 None（能力缺失/屏读失败/无簇）→ 放行 + 回执带 dialogChecked:false 如实
    // 标注未检测（裁决与理由见本函数文档与 blocks_control_injection）。
    //
    // **E3② 增 kimi 问答待决判据**：kimi 问答框无编号簇（屏读判不到），「待决」改由
    // 消息尾部形态识别（[`pending_question_tail_index`]，与问答端点同一份判据）——
    // 待决时 kimi 的切档注入（恒含回车）会被问答框解释为「选中高亮项」污染待决态
    // （戊探D ×2）→ **含回车整条硬拒绝**（spec §4）。codex 的问答弹窗是编号对话框，
    // 落在对话框在场格，无需第二判据。判定表：busy 一律放行（裁17）。
    let probe_st = st.clone();
    let probe_pid = session.pid;
    let probe_sid_for_log = sid.clone();
    let dialog_options = match policy::spawn_blocking(_policy_permit.clone(), move || {
        (probe_st.dialog_probe)(probe_sid_for_log.as_str(), probe_pid)
    })
    .await
    {
        Ok(v) => v,
        Err(e) => {
            // 探针任务本身 panic（join 失败）：按「无法判定」处理（放行 + 未检测标注），
            // 不把基础设施异常转成对用户的拒绝
            log::error!("session-mode 对话框在场探测任务异常: {e}");
            None
        }
    };
    let dialog_checked = dialog_options.is_some();
    let dialog_blocked = crate::inject::dialog::blocks_control_injection(dialog_options.as_deref());
    // kimi × 问答待决（消息尾部形态；只对 kimi 读页——判定表只消费 kimi 格）
    let question_pending = if tool == "kimi" {
        let ms = st.clone();
        let p_sid = sid.clone();
        let p_tool = tool.clone();
        match policy::spawn_blocking(_policy_permit.clone(), move || {
            (ms.message_source)(&p_tool, &p_sid, QUESTION_SCAN_TAIL_LIMIT)
                .map(|p| pending_question_tail_index(&p.messages).is_some())
                .unwrap_or(false)
        })
        .await
        {
            Ok(v) => v,
            Err(e) => {
                log::error!("session-mode 问答待决判定任务异常: {e}");
                false
            }
        }
    } else {
        false
    };
    let is_running = crate::inject::queue::is_running(&session.status);
    match crate::inject::mode::mode_switch_block(
        &tool,
        group,
        mode,
        is_running,
        dialog_blocked,
        question_pending,
    ) {
        Some(crate::inject::mode::SwitchBlock::Dialog) => {
            log::debug!(
                "T3 控制类注入被拒：sid={sid} 屏读见编号选项对话框（模式切换零投递零审计）"
            );
            return json_no_store(
                StatusCode::CONFLICT,
                serde_json::json!({
                    "error": "blocked_by_dialog",
                    "reason": DIALOG_BLOCKS_CONTROL_REASON,
                }),
            );
        }
        Some(crate::inject::mode::SwitchBlock::QuestionPending) => {
            log::debug!(
                "E3 待决拦截：sid={sid} kimi 问答待决（切档注入含回车=污染待决态）→ 硬拒绝"
            );
            return json_no_store(
                StatusCode::CONFLICT,
                serde_json::json!({
                    "error": "blocked_by_question",
                    "reason": "终端正有待答的问题——切权限/模式的命令会误选答案，请先在问答卡作答",
                }),
            );
        }
        Some(crate::inject::mode::SwitchBlock::CodexPlanBusy) => {
            log::debug!(
                "codex 模式组运行中拦截（sid={sid} status={:?}）",
                session.status
            );
            return json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "failed",
                    "error": "codex 运行中不接受模式切换（shift+tab），请等回合结束后重试",
                }),
            );
        }
        None => {}
    }
    let spec = crate::inject::families::family_for(&tool)
        .unwrap_or(crate::inject::families::FALLBACK_SPEC);
    let injector = st.injector.clone();
    let pid = session.pid;
    let switch_sid = sid.clone();
    // 注入闭包内的工具名副本（闭包 move 走了 tool，审计与回读还要用原值）
    let tool_for_inject = tool.clone();
    let group_for_inject = group;
    // codex toggle 臂的屏读缝要的 sid 副本（闭包 move 走 sid 前再克隆一份；st 是
    // Arc 每处各自 clone）
    let switch_sid_for_screen = sid.clone();
    // 屏读缝专用的 st 副本（spawn_blocking 是 move 闭包——闭包内再 clone 外层 st
    // 会把外层 st 一起 move 走，审计/回读段还要用它，故在闭包外备好）
    let screen_st = st.clone();
    // ===== 注入：三路（Key / Text / Menu 两段式/三段式）=====
    //
    // 忙让位（None 哨兵）表达为外层 Option 的 `?`：None = 忙（不投递亦不落审计），
    // Some(inner) = 真投递（inner 是投递结果）
    let attempt = policy::spawn_blocking(_policy_permit.clone(), move || {
        let _guard = crate::inject::queue::try_acquire_inflight(&switch_sid)?;
        Some(match plan {
            crate::inject::mode::ModeSwitchPlan::Key(key) => {
                // **T4-F3 族隔离分派**（spec §3.1；claude/opencode 走 else 逐字保留）：
                // codex 模式组 Key 路 = shift+tab toggle，目标档不参与按键构造但决定
                // **闭环核验的预期**——2026-10-10 用户指令：前读只记录终端真值、
                // **不再拦截**（零投递闸移除，点切换必然发键；「已在目标档零投递」
                // 分支删除——卡面 current 过期正是实机六次零投递的根因）；前读不可判
                // 时核验预期取前端 target 兜底。编排与判据在 [`run_codex_mode_toggle_stages`]
                // 内核（与 `poll_mode_readback` 同构：此处只装配屏读/发键/等待三条缝）。
                if tool_for_inject == "codex"
                    && group_for_inject == crate::inject::mode::ModeGroupId::Mode
                {
                    // 屏读经 `RemoteState.screen_probe` 能力缝（丁T3 同思路：测试用
                    // 假缝驱动编排；生产 = read_screen_window 的逐行产物）——直调
                    // `read_screen_lines` 会让这条控制流只有真机能覆盖。
                    // （闭包内用 move 副本，不动外层 `st`/`sid`——回读段还要用。）
                    let toggle_st = screen_st.clone();
                    let toggle_sid = switch_sid_for_screen.clone();
                    let read_screen = move || (toggle_st.screen_probe)(toggle_sid.as_str(), pid);
                    let poll_st = screen_st.clone();
                    let poll_sid = switch_sid_for_screen.clone();
                    let key_delay = || {
                        std::thread::sleep(std::time::Duration::from_millis(
                            crate::inject::families::SUBMIT_DELAY_MS,
                        ))
                    };
                    let mut terminal = crate::inject::mode::Closures {
                        read: || None, // 问答/审批终端缝在 toggle 路不用（发键走 send）
                        send: |key: &str| {
                            // 生产 2 记录形态零改动（M-2）：发键仍走
                            // `locate_and_send_key_spec`，成功后 SUBMIT_DELAY_MS
                            let r = injector.locate_and_send_key_spec(pid, key, &spec);
                            if r.is_ok() {
                                key_delay();
                            }
                            r
                        },
                        settle: key_delay,
                    };
                    crate::inject::mode::run_codex_mode_toggle_stages(
                        // fallback_expected = 前端 target（仅前读不可判时作核验预期兜底）
                        mode,
                        // 核验窗（M-5 独立常量）：总窗按 POLL_STEP_MS 换算拍数注入
                        // 内核（与 poll_mode_readback 的 rounds 同构，D20(b) 有界）
                        crate::inject::timing::poll_rounds(
                            crate::inject::timing::MODE_SWITCH_VERIFY_POLL_TOTAL_MS,
                        ),
                        read_screen,
                        || Ok((poll_st.screen_probe)(poll_sid.as_str(), pid)),
                        key_delay,
                        &mut terminal,
                    )
                    .map(InjectAttempt::CodexModeToggle)
                } else {
                    injector
                        .locate_and_send_key_spec(pid, key, &spec)
                        .map(|()| InjectAttempt::Plain)
                }
            }
            crate::inject::mode::ModeSwitchPlan::Text(cmd) => {
                // 斜杠命令按**纯文本注入 + 提交回车**（不走 [mobile] 前缀——那是用户
                // 消息的语义；斜杠命令是控制指令，加前缀会让命令失效）
                injector
                    .locate_and_inject_spec(pid, cmd, &spec)
                    .and_then(|()| {
                        std::thread::sleep(std::time::Duration::from_millis(
                            crate::inject::families::SUBMIT_DELAY_MS,
                        ));
                        injector.locate_and_send_key_spec(pid, "enter", &spec)
                    })
                    .map(|()| InjectAttempt::Plain)
            }
            crate::inject::mode::ModeSwitchPlan::Menu { open, target } => {
                if tool_for_inject == "codex" {
                    // codex：**编排全权接管**（2026-09-23 数字直达）——段 0 残留防护、
                    // 段 1 开菜单都在 [`run_codex_permission_stages`] 内（open_menu
                    // 闭包注入本命令）。此处**不得**再预注入一遍（同命令两次投递 =
                    // 菜单被 esc/回车错序搅乱——正是本批要消灭的事故形态）。
                    menu_stages(
                        &tool_for_inject,
                        group_for_inject,
                        target,
                        open,
                        pid,
                        &spec,
                        &injector,
                    )
                } else {
                    // kimi（2026-10-06 探针会话 2.1.1 定案）：第一段 = **文本 + 提交
                    // 回车①**——2.1.1 实测：键入斜杠文本只出现**行内自动补全**（完整
                    // 权限菜单不出现），回车①执行命令后**完整菜单才打开并停留**
                    // （❯ 预选目标档、← current 恒标当前档），回车②（闭环导航发出）
                    // 确认生效。曾短暂改为「纯文本不回车」（5744e45）——探针证实纯
                    // 文本态菜单永不出现、轮询必然扑空，已回退。菜单轮询窗 3s（见
                    // timing::MENU_POLL_TOTAL_MS 的实测依据）。
                    match injector
                        .locate_and_inject_spec(pid, open, &spec)
                        .and_then(|()| {
                            std::thread::sleep(std::time::Duration::from_millis(
                                crate::inject::families::SUBMIT_DELAY_MS,
                            ));
                            injector.locate_and_send_key_spec(pid, "enter", &spec)
                        }) {
                        Ok(()) => menu_stages(
                            &tool_for_inject,
                            group_for_inject,
                            target,
                            open,
                            pid,
                            &spec,
                            &injector,
                        ),
                        Err(e) => Err(e),
                    }
                }
            }
        })
    })
    .await;
    let result = match attempt {
        Ok(Some(Ok(attempt))) => Ok(ModeToggleWait::from(attempt)),
        // 忙让位（None 哨兵）：不落审计（无投递发生）
        Ok(None) => {
            return json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "failed",
                    "error": "RAPI_DELIVERY_BUSY: 投递进行中，请稍后重试"
                }),
            );
        }
        Ok(Some(Err(e))) => Err(e),
        Err(e) => {
            log::error!("session-mode 投递任务异常: {e}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
    };
    // 组+档进审计摘要（二维工具的组是语义的一部分：只记「切换至默认」无法区分
    // 是模式组的默认还是权限组的默认）。2026-10-10 用户指令：零投递闸移除——
    // toggle 臂恒真发键，审计摘要不再有 zero-key 标注态。**判据单点**
    // [`mode_audit_content`]——成功行与止血门拒绝行共用（账本正是拿它对账）。
    let audit_content = mode_audit_content(group, label);
    let (result_str, status_line) = match &result {
        Ok(_) => ("ok".to_string(), "key_sent"),
        Err(e) => (format!("failed:{e}"), "failed"),
    };
    endpoint_audit(
        &st,
        &device_id,
        &device_name,
        &tool,
        &sid,
        &audit_content,
        "mode",
        &result_str,
    );
    match result {
        Err(e) => json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "status": status_line,
                "error": e,
                // 丁T3：失败态也如实携带守卫信息（前端可区分「拒于对话框」与「投递失败」）
                "dialogChecked": dialog_checked,
            }),
        ),
        Ok(result_ok) => {
            // **T4-F3 codex 模式组臂**：核验已在投递闭包内闭环完成
            // （`ModeToggleWait::CodexModeToggle`），**跳过 `poll_mode_readback` 二次
            // 回读**（再轮一次窗既拖时延又可能与内核结论相左）——回执直接由 outcome
            // 组装（hint 文案按 spec §3.1 三态：命中/不符/未生效——2026-10-10 用户
            // 指令后「已在目标档」态不复存在，点切换必然发键）；
            // `observed` 字段 = 末拍屏读档，前端据此前读/后读不一致时自理卡面）。
            // 其余臂（`Pending`）照旧走下方回读。
            let codex_toggle = match result_ok {
                ModeToggleWait::CodexModeToggle(out) => Some(out),
                ModeToggleWait::Pending(attempt) => {
                    let verify_st = st.clone();
                    let verify_sid = sid.clone();
                    let verify_tool = tool.clone();
                    let verify_pid = session.pid;
                    let expected =
                        crate::inject::mode::expected_mode_after(&tool, group, mode, before);
                    // 窗（D20(b) 的有界）：步长 × 拍数全部取自单一事实源 `inject::timing`。
                    // **「该组有没有判据」不由本处判**：无回读源时 `expected_mode_after`
                    // 给 None，内核据此只读一拍（判据单点在 `poll_mode_readback`）
                    let rounds = crate::inject::timing::poll_rounds(
                        crate::inject::timing::MODE_READBACK_POLL_TOTAL_MS,
                    );
                    let settle_ms = crate::inject::timing::POLL_STEP_MS;
                    let outcome = match policy::spawn_blocking(_policy_permit.clone(), move || {
                        crate::inject::mode::poll_mode_readback(
                            verify_tool.as_str(),
                            group,
                            expected,
                            rounds,
                            || {
                                read_screen_for_readback(
                                    &verify_st,
                                    verify_sid.as_str(),
                                    verify_pid,
                                    readback,
                                )
                            },
                            || {
                                std::thread::sleep(std::time::Duration::from_millis(settle_ms));
                            },
                        )
                    })
                    .await
                    {
                        Ok(v) => v,
                        Err(e) => {
                            log::error!("session-mode 回读任务异常: {e}");
                            crate::inject::mode::ModeReadbackOutcome {
                                verdict: crate::inject::mode::ModeVerify::Unverifiable,
                                observed: None,
                                reads: 0,
                            }
                        }
                    };
                    let observed = outcome.observed;
                    let verdict = outcome.verdict;
                    // T4 复评 I2：两段式（Menu）的「无法判定」要多带一句「屏读推算、
                    // 未回读确认」——判据在 mode::ModeSwitchPlan::is_two_stage（内核单点）
                    let mode_shot_from_screen = plan.is_two_stage();
                    let (verified, hint) =
                        mode_verify_receipt(verdict, group, label, mode_shot_from_screen);
                    // 菜单路的**额外证据**：工具自证（成功回执行）——见
                    // [`receipt_and_verdict`] 文档
                    let (verified, hint) = match attempt {
                        InjectAttempt::Plain => (verified, hint),
                        InjectAttempt::Menu { receipt_seen } => {
                            receipt_and_verdict(receipt_seen, verified, hint, label)
                        }
                        InjectAttempt::CodexModeToggle(_) => unreachable!(
                            "CodexModeToggle 已在 match result 分流，Pending 不可能携带"
                        ),
                    };
                    // 权限档记忆（终审 P0-1 回归修复）：本臂提前 return，旧公共尾的
                    // 「verified × 权限组 → 写记忆」必须在此补回——kimi 权限切换
                    // verified 后 GET 才有「上次切换」可回放（既有功能），codex 三级
                    // 回落的中层（记忆）也由它供血。判定表收在
                    // [`remember_permission_tier_if_verified`]（Mode 组零写入）。
                    remember_permission_tier_if_verified(verified, group, &st.store, &sid, mode);
                    return json_no_store(
                        StatusCode::OK,
                        serde_json::json!({
                            "status": status_line,
                            "verified": verified,
                            "hint": hint,
                            // 屏读到的当前档（前端可直接用它刷新显示，省一次 GET）
                            "current": observed.map(|m| m.wire()),
                            "currentLabel": observed.map(|m| m.label()),
                            // T4-F3：codex toggle 专属字段——其余臂恒 null
                            "observed": serde_json::Value::Null,
                            // 丁T3：本次是否真的做过对话框在场检测
                            "dialogChecked": dialog_checked,
                        }),
                    );
                }
            };
            // ===== codex toggle 臂回执（outcome 已闭环）=====
            let out = codex_toggle.expect("codex_toggle 分支已保证 Some");
            let toggle_hint = codex_mode_toggle_hint(&out, mode, label);
            // codex toggle 臂只服务**模式组**（注入闭包的族隔离分派：`group == Mode`
            // 才进入本臂）——「Mode 组不写权限档记忆」（spec §3.1：Mode 组不是
            // Permission 组）。曾在此留有一段 `out.verified && group == Permission`
            // 守卫的记忆写入：守卫恒 false = 死码（终审 P0-1 识别后删除）；权限组
            // 的记忆写入唯一落点 = Pending 臂早退段（上方）。
            json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": status_line,
                    "verified": out.verified,
                    "hint": toggle_hint,
                    // 屏读到的当前档（前端可直接用它刷新显示，省一次 GET）
                    "current": out.observed.map(|m| m.wire()),
                    "currentLabel": out.observed.map(|m| m.label()),
                    // T4-F3（m-6）：codex toggle 臂的**核验读数**（末拍屏读档）——
                    // 与 `current` 同源但专属于本臂；前端据此在前读/后读不一致时
                    // 自理卡面（服务端不代纠偏，spec §3.1）
                    "observed": out.observed.map(|m| m.wire()),
                    // 丁T3：本次是否真的做过对话框在场检测——false = 平台无屏读或屏读失败
                    "dialogChecked": dialog_checked,
                }),
            )
        }
    }
}

/// codex 模式组 toggle 的**回执 hint 合成**（T4-F3，spec §3.1 三态文案；判据与
/// 文案同源——`ModeToggleOutcome` 各字段到文案的一对一映射，勿散两处。
/// 2026-10-10 用户指令后「已在目标档（零投递）」态不复存在——点切换必然发键）：
/// - `verified=true`：屏读核验命中；
/// - `verified=false` 且 observed 判出**其它档**：屏已切换至 X（预期 Y）——请人工核对；
/// - `verified=false` 其余（observed=None 或不可判态）：切换未生效。
///
/// 前读可判时统一附「前读=终端当前 X」如实申报（不代卡面纠偏——纠偏由前端收
/// observed 后自理）。
fn codex_mode_toggle_hint(
    out: &crate::inject::mode::ModeToggleOutcome,
    target: crate::inject::mode::MamMode,
    label: &str,
) -> serde_json::Value {
    let pre = out
        .pre_read
        .map(|m| format!("前读=终端当前 {}", m.label()))
        .unwrap_or_default();
    let body = if out.verified {
        "已切换（屏读核验命中）".to_string()
    } else {
        match out.observed {
            // 变了但不是目标档：报出两边（不假装成功）
            Some(o) if o != target => {
                format!("屏已切换至 {}（预期 {label}）——请人工核对终端", o.label())
            }
            // 未生效/读不到：可重试
            _ => "切换未生效（屏面无变化/读不到）——可重试".to_string(),
        }
    };
    if pre.is_empty() {
        serde_json::json!(body)
    } else {
        serde_json::json!(format!("{body}；{pre}"))
    }
}

/// 菜单路的回执合成：**工具自证**（成功回执行）与**档位回读**两路证据合并。
///
/// 三种组合，逐条写明（判据与文案同源，不散两处）：
/// - 回执**见到**（`Some(true)`）→ `verified=true`、无 hint。工具自己宣布切到了目标档
///   （`• Permissions updated to Full Access` / `Permission mode: Always Ask`），
///   这是比档位回读更强的一手证据（回读只是「屏上现在写着什么档」，可能被后续输出
///   干扰；回执是「工具宣布完成」）——故它**一票通过**，回读失败也抹不掉；
/// - 回执**未见**（`Some(false)`）→ `verified=false` + 「请人工核对」**限定**（即便档位
///   回读命中）：回执可能被后续输出刷走，此时档位回读仍是一手证据——但它只说明
///   「屏上此刻是目标档」，而裁5 要的是「切换真的完成了」。宁可让用户多看一眼，
///   也不把「可能切到但没收到确认」说成成功。**这不是失败**（第二段/第三段都已按
///   闭环完成投递，没有键被盲发）；
/// - **无法核验**（`None`，非 Windows 无屏读）→ 保留档位回读的结论，并在 hint 里
///   追加「本次未核验工具回执」。
fn receipt_and_verdict(
    receipt_seen: Option<bool>,
    verified: bool,
    hint: serde_json::Value,
    label: &str,
) -> (bool, serde_json::Value) {
    match receipt_seen {
        Some(true) => (true, serde_json::Value::Null),
        Some(false) => {
            // 档位回读的既有 hint（若有：不符态会报出「预期/实际」两边）**保留**，
            // 只追加「缺工具回执」这一条——两路证据各说各的，不是二选一
            let base = hint.as_str().map(|s| format!("{s}；")).unwrap_or_default();
            (
                false,
                serde_json::json!(format!(
                    "{base}已按屏读定位完成「{label}」切换投递，但未在屏上见到该工具的成功回执——请人工核对终端"
                )),
            )
        }
        None => (verified, hint),
    }
}

/// 菜单路径的**注入结果**（三路共用；`Menu` 带出核验结果供回执使用）。
/// `Menu` 构造点在 Windows 菜单路径内——非 Windows 编译下按先例条件化 allow。
/// （T4-F3 起 `CodexModeToggle` 变体跨平台构造——核验屏读经 `read_screen_lines`
/// 平台缝，非 Windows 自然降级，无需 cfg 门。）
enum InjectAttempt {
    /// Key / Text 路：投递完成，无额外核验
    Plain,
    /// Menu 路：三/四段全部完成，`receipt_seen` = 是否屏读到工具的成功回执行
    /// （`None` = 非 Windows 无屏读 → 无法核验；回执据此如实说明）
    /// Linux CI 的 clippy -D warnings 下本变体构造点（Windows 菜单路径）被 cfg 掉
    /// → 按上方注释的先例条件化 allow（2026-10-10 首次 Linux run 实证）。
    #[cfg_attr(not(windows), allow(dead_code))]
    Menu { receipt_seen: Option<bool> },
    /// codex 模式组 Key 路（T4-F3）：`run_codex_mode_toggle_stages` 的编排产物——
    /// 前读/核验/observed 全在 outcome 里，回执组装消费它
    CodexModeToggle(crate::inject::mode::ModeToggleOutcome),
}

/// 注入结果 → 回执段判定的中间形态（T4-F3）：codex toggle 臂**核验已在投递闭包内
/// 闭环**（基线差分轮询随键完成），回执段必须跳过 `poll_mode_readback` 二次回读
/// （再轮一次窗既拖时延又与内核结论可能相左）——用本枚举把「已闭环」显式带到
/// 回执段。其余路（`Pending`）照旧走回读。
enum ModeToggleWait {
    /// 已闭环：outcome 自带 verified/hint 依据/observed
    CodexModeToggle(crate::inject::mode::ModeToggleOutcome),
    /// 其余路：回执段照旧跑 `poll_mode_readback`
    Pending(InjectAttempt),
}

impl From<InjectAttempt> for ModeToggleWait {
    fn from(a: InjectAttempt) -> Self {
        match a {
            InjectAttempt::CodexModeToggle(out) => ModeToggleWait::CodexModeToggle(out),
            other => ModeToggleWait::Pending(other),
        }
    }
}

/// 菜单路径的**第二段 + 第三段 + 成功回执核验**（**只在持 INFLIGHT 的注入闭包内调用**）。
///
/// **按工具分派**（2026-09-23）：codex 走 [`run_codex_permission_stages`] 的**数字
/// 直达**（本函数同时负责其**段 1 开菜单**——端点侧不再预注入）；其余（kimi）先由
/// 端点开菜单、再进 [`run_menu_stages`] 的闭环导航。
///
/// 逐段（每段都可独立中止，中止原因带阶段名——用户看得懂「卡在哪一段、为什么」）：
/// 1. **第二段（权限菜单）**：codex = 菜单锚窗内读目标档**屏上编号** → 发数字键
///    （无回车）；kimi = 轮询等菜单画出（[`MENU_POLL_TOTAL_MS`]）→ **闭环导航**
///    （[`crate::inject::mode::navigate_until_highlighted`]：每发一个方向键重新屏读复核，
///    只有高亮确实落在目标档行才发 `enter`）；
/// 2. **第三段（仅 codex × Full Access）**：轮询等 `Enable full access?` 确认框
///    （[`CONFIRM_POLL_TOTAL_MS`]）→ 肯定项**屏上编号**直达（实测按 `1`）；
/// 3. **成功回执核验**（所有档位）：轮询屏读工具的成功回执行
///    （[`RECEIPT_POLL_TOTAL_MS`]）→ `receipt_seen`。
///
/// # 确认框超时**不当作失败**（与菜单超时的语义差别）
///
/// 菜单超时 = 中止（功能不可用，如实回执）；确认框超时 = **可能是用户此前关过该警告**
/// （codex 二进制有 `Continue and don't warn again.` 文案）→ 若真关过，提交后会
/// **直接完成**，此时屏上只有成功回执行、没有确认框。故此处继续走第 3 步按回执
/// 核验结果如实回执（这正是「不假装成功」的正确形态：**有证据才说成功**）。
///
/// # 中止条件（任一命中即 Err，**此后不再投递任何键**）
///
/// 菜单轮询窗内读不到屏/读不到档位表；目标档标签多行（混入正文）；闭环导航的每一条
/// 保守面（kimi，见该函数文档）；确认框形态异常（肯定项不唯一/多个簇）；键投递本身失败。
/// 返回的 Err 文案即端点的失败回执。
#[allow(clippy::too_many_arguments)]
fn menu_stages(
    tool: &str,
    group: crate::inject::mode::ModeGroupId,
    target: crate::inject::mode::MamMode,
    open_cmd: &str,
    pid: u32,
    spec: &crate::inject::families::FamilySpec,
    injector: &std::sync::Arc<dyn crate::inject::engine::Injector>,
) -> Result<InjectAttempt, String> {
    #[cfg(not(windows))]
    {
        // 非 Windows 无屏读 → 菜单路径无法定位（数字直达与闭环导航都必须屏读）。
        // **如实回执**：不盲发（猜错会选到别的档——与导航的保守面同源）。
        let _ = (tool, group, target, open_cmd, pid, spec, injector);
        Err(
            "RAPI_NO_SCREENREAD: 本平台无屏读，权限菜单无法定位（命令已发送，请在终端选择档位）"
                .to_string(),
        )
    }
    #[cfg(windows)]
    {
        // codex 走**数字直达**编排（2026-09-23 用户实测：菜单内按档位数字键直达；
        // 方向键闭环退役——kimi 菜单无屏上编号，仍走闭环）
        if tool == "codex" {
            let started = std::time::Instant::now();
            let key_delay = || {
                std::thread::sleep(std::time::Duration::from_millis(
                    crate::inject::families::SUBMIT_DELAY_MS,
                ))
            };
            let mut terminal = crate::inject::mode::Closures {
                read: || read_screen_lines(pid),
                send: |key: &str| {
                    let r = injector.locate_and_send_key_spec(pid, key, spec);
                    if r.is_ok() {
                        key_delay();
                    }
                    r
                },
                settle: key_delay,
            };
            let outcome = crate::inject::mode::run_codex_permission_stages(
                target,
                // 段 1：开菜单（机制表下发的 open 命令 + 回车）——残留防护在编排段 0
                || {
                    injector
                        .locate_and_inject_spec(pid, open_cmd, spec)
                        .and_then(|()| {
                            std::thread::sleep(std::time::Duration::from_millis(
                                crate::inject::families::SUBMIT_DELAY_MS,
                            ));
                            injector.locate_and_send_key_spec(pid, "tab", spec)
                        })
                },
                || poll_menu_digit(pid, target),
                || poll_confirm_cluster(pid),
                || poll_receipt(pid, tool, target, RECEIPT_POLL_TOTAL_MS),
                // 相邻步骤硬性 ≥0.5s（用户指令 2026-09-23：轮询+硬控并存取最大）
                || {
                    log::info!(
                        "codex 权限切换：步骤间硬性等待 {}ms",
                        crate::inject::timing::MODE_STEP_MIN_GAP_MS
                    );
                    std::thread::sleep(std::time::Duration::from_millis(
                        crate::inject::timing::MODE_STEP_MIN_GAP_MS,
                    ));
                },
                &mut terminal,
            )?;
            log::info!(
                "codex 权限直达完成（目标 {}；菜单键 {}；确认框 {}；回执 {:?}；总耗时 {}ms，含步骤间硬性 ≥{}ms 间隔）",
                target.label(),
                outcome.menu_keys.join(","),
                if outcome.confirm_done {
                    "已走完"
                } else {
                    "未出现"
                },
                outcome.receipt_seen,
                started.elapsed().as_millis(),
                crate::inject::timing::MODE_STEP_MIN_GAP_MS,
            );
            return Ok(InjectAttempt::Menu {
                receipt_seen: outcome.receipt_seen,
            });
        }
        let read = || read_screen_lines(pid);
        let key_delay = || {
            std::thread::sleep(std::time::Duration::from_millis(
                crate::inject::families::SUBMIT_DELAY_MS,
            ))
        };
        // 每步落定后的**硬性 ≥500ms**（2026-10-06 用户指令：kimi 每步间隔要长一点、
        // 不要连续操作——对齐 codex 数字直达「轮询+硬控并存取最大」先例）：闭环导航
        // 每键后 settle 再重读屏，多出的等待就是给 TUI 重绘的观察窗
        let settle = || {
            log::info!(
                "kimi 权限菜单：步骤间硬性等待 {}ms",
                crate::inject::timing::MODE_STEP_MIN_GAP_MS
            );
            std::thread::sleep(std::time::Duration::from_millis(
                crate::inject::timing::MODE_STEP_MIN_GAP_MS,
            ));
        };
        // **段编排在内核**（`mode::run_menu_stages`）——「第三段只对 codex×Full Access
        // 走」「确认框缺席不算失败」「回执核验」这些控制流是判据的一部分，写在
        // `#[cfg(windows)]` 里就只剩实机能覆盖。此处只提供**生产侧的能力**：
        // 轮询（`poll`）、读屏/发键/等待（`MenuTerminal` 的三面）。
        let mut terminal = crate::inject::mode::Closures {
            read,
            // `|key: &str|` 的类型标注是**必须**的：省略参数类型时闭包的生命周期会被
            // 推断成某个具体生命周期，而 `MenuTerminal::send(&str)` 要求对**任意**生命
            // 周期成立（higher-ranked）——缺标注即 `implementation of FnMut is not general
            // enough` 编译错。
            send: |key: &str| {
                let r = injector.locate_and_send_key_spec(pid, key, spec);
                if r.is_ok() {
                    key_delay();
                }
                r
            },
            settle,
        };
        let outcome = crate::inject::mode::run_menu_stages(
            tool,
            group,
            target,
            |plan, optional| poll_menu_stage(pid, plan, optional),
            || poll_receipt(pid, tool, target, RECEIPT_POLL_TOTAL_MS),
            &mut terminal,
        )?;
        log::debug!(
            "模式菜单：闭环完成（菜单 {} 键：{}；确认框 {}；回执 {:?}）",
            outcome.menu_keys.len(),
            outcome.menu_keys.join(","),
            if outcome.confirm_done {
                "已走完"
            } else {
                "未出现"
            },
            outcome.receipt_seen
        );
        Ok(InjectAttempt::Menu {
            receipt_seen: outcome.receipt_seen,
        })
    }
}

/// codex 数字直达的**生产轮询**：轮询读屏直到 [`crate::inject::mode::
/// codex_permission_digit_probe`] 读到目标档的屏上编号。
///
/// 窗尽未读到 → `Err`（菜单必须出现且目标档可读，否则功能不可用——与
/// [`poll_menu_stage`] 的 `optional=false` 同语义，advice 同文案）。
#[cfg(windows)]
fn poll_menu_digit(pid: u32, target: crate::inject::mode::MamMode) -> Result<String, String> {
    use crate::inject::mode::PollStep;
    let rounds =
        crate::inject::timing::poll_rounds(crate::inject::timing::CODEX_MENU_OPEN_POLL_TOTAL_MS)
            .max(1);
    let mut last: Option<String> = None;
    for i in 0..rounds {
        match crate::inject::windows_console::read_screen_window(pid) {
            Ok(lines) => match crate::inject::mode::codex_permission_digit_probe(&lines, target) {
                PollStep::Ready(digit) => return Ok(digit),
                PollStep::Fatal(why) => {
                    return Err(format!(
                        "INJECT_MANUAL_CHECK: {why}；请人工核对终端（命令已发送，档位未切）"
                    ))
                }
                PollStep::NotYet(why) => last = Some(why),
            },
            Err(e) => {
                last = Some(format!(
                    "RAPI_PERMISSION_MENU_FAIL: 权限菜单屏读失败（{e}）"
                ))
            }
        }
        if i + 1 < rounds {
            std::thread::sleep(std::time::Duration::from_millis(POLL_STEP_MS));
        }
    }
    Err(format!(
        "INJECT_MANUAL_CHECK: {}；请人工核对终端（命令已发送，档位未切）",
        last.unwrap_or_else(|| "权限菜单窗内未读屏".to_string())
    ))
}

/// codex Full Access 二阶段确认框的**生产轮询**：产出确认框**簇**（供编排取肯定项
/// 的屏上编号直达——与 [`poll_menu_stage`] 的 `optional=true` 同窗同「缺席不当作
/// 失败」语义，但返回簇而不是屏幕行）。
///
/// **平台缝**：屏读实现仅 Windows（`inject/mod.rs` 门控）——非 Windows 侧由下方
/// 桩降级（Err 明示不支持，不装作读到空屏）。
#[cfg(windows)]
fn poll_confirm_cluster(
    pid: u32,
) -> Result<Option<Vec<crate::inject::dialog::DialogOption>>, String> {
    use crate::inject::mode::PollStep;
    let rounds = crate::inject::timing::poll_rounds(CONFIRM_POLL_TOTAL_MS).max(1);
    let mut last: Option<String> = None;
    for i in 0..rounds {
        match crate::inject::windows_console::read_screen_window(pid) {
            Ok(lines) => {
                match crate::inject::mode::confirm_box_probe(
                    &lines,
                    "codex",
                    crate::inject::mode::FULL_ACCESS_AFFIRMATIVE_KEYWORD,
                ) {
                    PollStep::Ready((cluster, _)) => return Ok(Some(cluster)),
                    PollStep::Fatal(why) => {
                        return Err(format!(
                            "INJECT_MANUAL_CHECK: {why}；请人工核对终端（Full Access 可能未生效）"
                        ))
                    }
                    PollStep::NotYet(why) => last = Some(why),
                }
            }
            Err(e) => last = Some(format!("RAPI_CONFIRM_SCREEN_FAIL: 确认框屏读失败（{e}）")),
        }
        if i + 1 < rounds {
            std::thread::sleep(std::time::Duration::from_millis(POLL_STEP_MS));
        }
    }
    log::debug!(
        "Full Access 确认框：窗内未出现（{}）→ 按回执核验",
        last.unwrap_or_default()
    );
    Ok(None)
}

/// [`poll_confirm_cluster`] 的非 Windows 桩：屏读实现仅 Windows——macOS 等平台
/// 走不到这里（codex 菜单拾取端点在非 Windows 拒绝注入），编译期兜底防 cfg 断链，
/// Err 文案如实（不装作读到空屏）。
#[cfg(not(windows))]
fn poll_confirm_cluster(
    _pid: u32,
) -> Result<Option<Vec<crate::inject::dialog::DialogOption>>, String> {
    Err("RAPI_CONFIRM_WINDOWS_ONLY: 确认框屏读簇仅 Windows 支持".to_string())
}

/// **平台中立读屏缝**（丁T3 同思路）：仅 Windows 有屏读实现；非 Windows 一律
/// `None`——上层闭包按「读不到屏」自然降级（阶段机中止零按键 / 二元卡），不因
/// 平台差断编译。Windows 侧等价 `windows_console::read_screen_window(pid).ok()`。
#[cfg(windows)]
fn read_screen_lines(pid: u32) -> Option<Vec<String>> {
    crate::inject::windows_console::read_screen_window(pid).ok()
}

/// [`read_screen_lines`] 的非 Windows 桩（见上）。
#[cfg(not(windows))]
fn read_screen_lines(_pid: u32) -> Option<Vec<String>> {
    None
}

/// 菜单路径的**生产轮询**：按阶段取预算，轮询读屏直到 `plan` 可行动。
///
/// - `optional = false`（第二段菜单）：窗尽未出现 → `Err`（菜单必须出现，否则功能不可用）；
/// - `optional = true`（第三段确认框）：窗尽未出现 → `Ok(None)`（**不当作失败**，
///   理由见 [`menu_stages`] 文档的「确认框超时不当作失败」）。
///
/// `Fatal`（形态异常）两种模式都立即 `Err`——等下去也不会自洽。
///
/// **D20 起窗用「拍数」表达**（[`poll_rounds`]；与其余四路同口径）：墙钟 deadline 在
/// 门禁里只能真等满窗，拍数则可在测试里确定性驱动。
#[cfg(windows)]
fn poll_menu_stage(
    pid: u32,
    plan: &crate::inject::mode::MenuNavPlan<'_>,
    optional: bool,
) -> Result<Option<Vec<String>>, String> {
    use crate::inject::mode::PollStep;
    let total_ms = if optional {
        CONFIRM_POLL_TOTAL_MS
    } else {
        MENU_POLL_TOTAL_MS
    };
    let advice = if optional {
        "Full Access 可能未生效"
    } else {
        "命令已发送，档位未切"
    };
    let rounds = crate::inject::timing::poll_rounds(total_ms).max(1);
    // 「为什么还没等到」：每轮**重算**并记在 Option 里（首轮必写；用 Option 而非
    // 初始空串是因为「初值从未被读」的写法会被 lint 抓——本变量只承载最后一轮的
    // 未就绪原因）
    let mut last: Option<String> = None;
    for i in 0..rounds {
        match crate::inject::windows_console::read_screen_window(pid) {
            Ok(lines) => match plan.probe(&lines) {
                PollStep::Ready(_) => return Ok(Some(lines)),
                PollStep::Fatal(why) => {
                    return Err(format!(
                        "RAPI_POLL_FATAL: {why}；请人工核对终端（{advice}）"
                    ))
                }
                PollStep::NotYet(why) => last = Some(why),
            },
            Err(e) => {
                last = Some(format!(
                    "RAPI_SCREEN_READ_FAIL: {}屏读失败（{e}）",
                    plan.stage()
                ))
            }
        }
        if i + 1 < rounds {
            std::thread::sleep(std::time::Duration::from_millis(POLL_STEP_MS));
        }
    }
    // `rounds ≥ 1` 已保证至少走过一轮，故 `last` 必有值；`unwrap_or_else` 只是
    // 不去写一个「不可能发生」的 panic（防御式，文案本身仍如实）
    let last = last.unwrap_or_else(|| format!("{}窗内未读屏", plan.stage()));
    if optional {
        // **不当作失败**：用户可能关过该警告（二进制 `Continue and don't warn
        // again.`）→ 由回执核验如实判定
        log::debug!("{}：窗内未出现（{last}）→ 按回执核验", plan.stage());
        return Ok(None);
    }
    Err(format!(
        "RAPI_SCREEN_FATAL_RETRY: {last}；请人工核对终端（{advice}）"
    ))
}

/// 轮询屏读**工具自己的成功回执行**（`receipt_seen`）。
///
/// 窗末仍未见 → `Ok(None)`（**不是失败**：回执可能被后续输出刷走，也可能根本没打印）
/// ——调用方据此下发 `verified:false` + 「请人工核对」（见 [`receipt_and_verdict`]）。
/// 屏读本身失败（读不到屏）也收敛为 `Ok(None)`：我们**没有证据**，故不声称成功。
/// `Err` 只用于「读屏任务本身异常」这一条不会发生的路径（保留 `Result` 与
/// [`crate::inject::mode::run_menu_stages`] 的签名一致）。
#[cfg(windows)]
fn poll_receipt(
    pid: u32,
    tool: &str,
    target: crate::inject::mode::MamMode,
    total_ms: u64,
) -> Result<Option<Vec<String>>, String> {
    let label = crate::inject::mode::menu_target_label(tool, target).unwrap_or("");
    // D20：窗 = 步长 × 拍数（与其余四路同口径）
    let out = crate::inject::timing::bounded_poll(
        crate::inject::timing::poll_rounds(total_ms),
        || {
            crate::inject::windows_console::read_screen_window(pid)
                .ok()
                .filter(|lines| {
                    crate::inject::mode::permission_receipt_verified(tool, lines, label)
                })
        },
        || std::thread::sleep(std::time::Duration::from_millis(POLL_STEP_MS)),
    );
    if out.is_none() {
        log::debug!("菜单路径：窗内未见成功回执行（{tool}/{label}）→ 按未核验回执");
    }
    Ok(out)
}

/// **投递后的屏读能力**（按 pid 读一屏**原文**）——回读轮询的读入口。
///
/// 与 [`read_mode_from_screen`] 的关系：同一次屏读，区别是**投递后**没有 `&Session`
/// 可借（会话快照已 move 进查表闭包）——故只带 sid/pid 与工具名。
///
/// **走 [`RemoteState::screen_probe`] 缝**（丁T5 引入的屏读**能力**缝，生产装配 =
/// `inject::windows_console::read_screen_window`）：回读轮询的**控制流**（读几拍、
/// 命中即停、窗尽取最后一次判定）是本任务的新判据，缝上能力才能在门禁里用脚本化屏
/// 序列钉住它——本批两次栽在「真机路径没有自动化替代」上，同因同改。
///
/// **返回原文而不是解析结果**：解析
/// （[`crate::inject::mode::parse_mode_from_screen`]）是**判据**，属轮询内核
/// （[`crate::inject::mode::poll_mode_readback`]）——在这里就解析掉的话，端点侧又得为
/// 「读到什么算命中」写一遍判据（同一判据两处实现的老路）。
///
/// `readback=false`（该工具无回读源）→ 直接 `None`：**不读屏**——没有回读源时读到的
/// 任何东西都不构成判据。
fn read_screen_for_readback(
    st: &Arc<RemoteState>,
    sid: &str,
    pid: u32,
    readback: bool,
) -> Option<Vec<String>> {
    if !readback {
        return None;
    }
    match (st.screen_probe)(sid, pid) {
        Some(lines) => Some(lines),
        None => {
            log::debug!("模式回读屏读不可用（sid={sid} pid={pid}）→ 本轮无读数");
            None
        }
    }
}

/// 回读结论 → 回执字段 `(verified, hint)`。
///
/// **文案与判据同源**（不写两遍）：三种结论各有自己的说法——
/// - 命中：`verified=true`、无 hint（前端显示「已切换到 X」）；
/// - **不符**：`verified=false` + 报出「预期 A / 实际 B」（不假装成功，也不含糊说
///   「请核对」——用户需要知道差在哪，才能判断是环序漂移还是注入没生效）；
/// - 无法判定：`verified=false` + 人工核对提示（无回读源/屏读失败）。
///
/// # `mode_shot_from_screen`（T4 复评 I2）：菜单路径的「无法判定」要多带一句限定
///
/// 对**菜单路径**（`mode_shot_from_screen=true`）来说，「无法判定」这一态的含义比单段
/// 注入更弱一层：档位是靠**屏读定位 + 闭环步进**到达的（`locate_menu_items` +
/// `navigate_until_highlighted`），而定位的判据是**文案匹配**（实机取证档支撑，但版本
/// 升级会让文案漂移）——定位一旦误判，方向键就可能落在**别的档**上。此时若只回「无法
/// 确认当前档」，用户会以为「可能没切或切了但看不见」，而真实风险是「**可能切错档**」。
/// 裁5 的「不假装成功」要覆盖这一态，故菜单路径的「无法判定」文案追加「本次为屏读
/// 推算、未回读确认」——把风险说全，让用户知道该去终端核**对**（而不是只核有无）。
///
/// 单段（Key/Text）不追加：它的目标档由命令/按键直接决定（`/plan on` 就是进 Plan，
/// shift+tab 就是前进一档），不存在「定位误判」这条额外风险源。
///
/// **与 [`receipt_and_verdict`] 的关系**：本函数只说「档位回读」这一路的结论；菜单路径
/// 还有**工具自证**（成功回执行）这一路更强的证据，两路在 [`receipt_and_verdict`] 合并。
fn mode_verify_receipt(
    verdict: crate::inject::mode::ModeVerify,
    group: crate::inject::mode::ModeGroupId,
    label: &str,
    mode_shot_from_screen: bool,
) -> (bool, serde_json::Value) {
    use crate::inject::mode::ModeVerify;
    match verdict {
        ModeVerify::Confirmed => (true, serde_json::Value::Null),
        ModeVerify::Mismatch { expected, observed } => (
            false,
            serde_json::json!(format!(
                "回读到的档与预期不符（预期「{}」、实际「{}」）——请人工核对终端{}",
                expected.label(),
                observed.label(),
                if mode_shot_from_screen {
                    "（本次为屏读推算、未回读确认）"
                } else {
                    ""
                }
            )),
        ),
        ModeVerify::Unverifiable => (
            false,
            serde_json::json!(format!(
                "{}的当前档无法自动确认（无回读源或屏读失败）——请人工核对终端{}",
                if group == crate::inject::mode::ModeGroupId::Mode {
                    "模式".to_string()
                } else {
                    format!("{}「{}」", group.label(), label)
                },
                if mode_shot_from_screen {
                    "；本次为屏读推算、未回读确认"
                } else {
                    ""
                }
            )),
        ),
    }
}

// ============================================================
// C6 远程新建会话（spec §3/§5）：POST /session-create（异步任务起窗 + 弹窗处置
// + 首句注入 + 物化确认）+ GET /session-create/status + GET /create-projects。
// 任务簿（RemoteState.create_hub.tasks）内存态不持久化——兔维斯 重启丢任务，status
// 404 引导重试。审计三类行：create（任务终态）/ dialog（弹窗处置留痕）/ send（首句）。
// ============================================================

/// POST /m/api/v1/session-create 请求体（camelCase；缺参不触发提取器 422）
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCreateReq {
    #[serde(default)]
    pub tool: String,
    #[serde(default)]
    pub project_path: String,
    /// 首句（缺省/空白 → 默认探针 `hi`——spec §2：四家空回车不物化，探针是物化
    /// 必要条件）
    #[serde(default)]
    pub first_message: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
}

/// 默认探针首句（spec §2：空回车不物化）
const CREATE_DEFAULT_FIRST_MESSAGE: &str = "hi";

// 按设备和请求分片，拒绝的请求也受串行保护，但不会向全局锁表永久插入新键。
static CREATE_WINDOW_REQUEST_LOCKS: [tokio::sync::Mutex<()>; 256] =
    [const { tokio::sync::Mutex::const_new(()) }; 256];

/// 400 bad_request + reasonCode（校验链机器可判失败码：tool_unavailable / 路径码 /
/// mkdir_failed）
fn bad_request_reason(reason: &str) -> Response {
    json_no_store(
        StatusCode::BAD_REQUEST,
        serde_json::json!({ "error": "bad_request", "reasonCode": reason }),
    )
}

/// 400 bad_request + reasonCode + reason（校验链**带定位详情**的失败——黑名单命中
/// 段与所属表等。修复批 I1：定位信息必须可达消费方（响应体 + 服务端日志双通道），
/// 不能只存在于单元测试；`reason` 与 403 not_injectable 的 {reason, reasonCode}
/// 配对形态同族）
pub(crate) fn bad_request_reason_detail(reason: &str, detail: &str) -> Response {
    json_no_store(
        StatusCode::BAD_REQUEST,
        serde_json::json!({ "error": "bad_request", "reasonCode": reason, "reason": detail }),
    )
}

/// 工具门第二道：enabledTools 同源判定（host_source 载荷的 enabledTools 数组——
/// P8d 数据源，与 /host 端点/移动端 chips 同一份）
fn tool_enabled(st: &Arc<RemoteState>, tool: &str) -> bool {
    (st.host_source)()
        .get("enabledTools")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().any(|t| t.as_str() == Some(tool)))
        .unwrap_or(false)
}

/// 目标目录的活跃会话信号（黄字数据源，spec §3「不拦截」）：会话快照中同工具 +
/// 同目录（monitor::cwd 归一域，与 find_tui_pid 的 cwd 判据同款）≥1 条。
/// 动作路径（新建会话前的目录占用检查）：取新鲜快照，避免把刚退出的会话当活跃。
/// spawn_blocking 内调用（fresh_session_source 是同步阻塞调用，可能等待补扫）
fn has_active_session_for(st: &Arc<RemoteState>, tool: &str, dir: &str) -> bool {
    let want = crate::monitor::cwd::normalize_cwd_for_match(dir);
    if want.is_empty() {
        return false;
    }
    (st.fresh_session_source)().sessions.iter().any(|s| {
        s.agent_type.tool_id() == tool
            && crate::monitor::cwd::normalize_cwd_for_match(&s.project_path) == want
    })
}

/// POST /m/api/v1/session-create：新建会话任务（spec §3）。
/// - 校验链（同步 400 带 reasonCode）：工具门（白名单 ∧ enabledTools ∧ 安装探测）
///   → `create_path::validate`（trim 契约：判定与建目录与起窗 cwd 全用同一串，
///   评审 I1）→ Windows `create_path::prepare_native_create_directory`（静态全段
///   预验 + 真实祖先句柄锚定 + 逐段相对创建；失败码沿 PathReject）/ 非 Windows
///   `create_dir_all`（mkdir_failed）；
/// - 首句超 [`MAX_SEND_CHARS`] → 400（与常规发送同一入参封顶标尺，C6 自裁登记）；
///   路径超长同标尺 → 400 reasonCode="path_too_long"（评审修复⑥，移动端可辨）；
/// - 全局单飞：存在任一非终态任务 → 409 {error:"conflict"}（终态任务不占额度）；
/// - 黄字信号：响应附 hasActiveSession（同项目同工具已有活跃会话——**不拦截**）；
/// - 200 {taskId, hasActiveSession}：任务占单飞后立即返回；管线在 detached
///   spawn_blocking 中逐段推进 phase（不依赖手机持续在线——spec §4.5）。
pub async fn session_create(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Json(req): Json<SessionCreateReq>,
) -> Response {
    // ① 设备身份（防御 403 + 花名；管线全程持有——不依赖手机持续在线）
    let Some((device_id, device_name)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    // ② 工具门（三道：白名单 ∧ enabledTools ∧ 安装探测）
    let tool = req.tool.trim().to_lowercase();
    // OpenCode：macOS 走原生创建（/opencode/create-native）；Windows 与其余三家
    // 共用本端点与同一条创建生命周期（起窗 → 弹窗处置 → 首句 → 物化）。
    let window_only = tool == "opencode";
    if window_only && !cfg!(windows) {
        return legacy_disabled_response();
    }
    // 首句意图（空白 → 服务端默认 hi）：OpenCode 与其他工具同口径——不再有
    // 「非空首句 → 400 opencode_window_only」的旧拒绝。空白记作空串供意图摘要。
    let requested_first = req
        .first_message
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned);

    let window_request_id = if window_only {
        let Some(request_id) = req.request_id.as_deref().filter(|id| {
            (1..=128).contains(&id.len())
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        }) else {
            return bad_request_reason("opencode_window_request_required");
        };
        Some(request_id)
    } else {
        None
    };

    let hub = st.create_hub.clone();
    let dir = req.project_path.trim().to_string();
    // 意图摘要（含**实际首句原文**；空白记空串——同 ID 换正文同样冲突）：
    // 目录先取 canonical 前串不影响已有行为（旧实现同串），摘要只做等值去重。
    let window_intent =
        window_request_id.map(|request_id| crate::remote::server::WindowRequestIntent {
            device_id: device_id.clone(),
            request_id: request_id.to_owned(),
            directory: dir.clone(),
            intent_digest: crate::remote::server::WindowRequestIntent::digest_of(
                &dir,
                requested_first.as_deref().unwrap_or(""),
            ),
        });
    let _window_permit = if let Some(intent) = &window_intent {
        let shard = crate::remote::server::WindowRequestIntent::digest_of(
            &device_id,
            &intent.request_id,
        )[0] as usize;
        let Ok(permit) = CREATE_WINDOW_REQUEST_LOCKS[shard].try_lock() else {
            return json_no_store(
                StatusCode::CONFLICT,
                serde_json::json!({"error":"conflict"}),
            );
        };
        match hub.existing_window_request(intent) {
            Ok(Some(task_id)) => {
                return json_no_store(
                    StatusCode::OK,
                    serde_json::json!({"taskId":task_id,"hasActiveSession":false}),
                );
            }
            Ok(None) => {}
            Err(()) => {
                return json_no_store(
                    StatusCode::CONFLICT,
                    serde_json::json!({"error":"conflict","reasonCode":"opencode_window_request_conflict"}),
                )
            }
        }
        match st.store.with(|conn| {
            crate::database::dao::opencode_creates::window_intent_exists(
                conn,
                &device_id,
                &intent.request_id,
            )
        }) {
            Ok(false) => {}
            Ok(true) => {
                return json_no_store(
                    StatusCode::CONFLICT,
                    serde_json::json!({"error":"conflict","reasonCode":"opencode_window_delivery_unknown"}),
                )
            }
            Err(_) => {
                return json_no_store(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({"error":"OC_STORE_FAILED"}),
                )
            }
        }
        Some(permit)
    } else {
        None
    };
    // 只有取得同设备/请求的独占锁且排除既有任务、账本占位后，才能证明本次拒绝未起窗。
    let reject_before_launch = |reason_code: Option<&str>, reason: Option<&str>| {
        let mut body = serde_json::json!({"error": "bad_request"});
        if let Some(code) = reason_code {
            body["reasonCode"] = serde_json::json!(code);
        }
        if let Some(detail) = reason {
            body["reason"] = serde_json::json!(detail);
        }
        if let Some(id) = window_request_id {
            body["requestId"] = serde_json::json!(id);
            body["retryableBeforeLaunch"] = serde_json::json!(true);
        }
        json_no_store(StatusCode::BAD_REQUEST, body)
    };
    // ② 先验：白名单 ∧ 用户在工具管理中启用——与程序定位无关的纯策略门。
    if !crate::inject::create::CREATE_TOOLS.contains(&tool.as_str()) || !tool_enabled(&st, &tool) {
        return reject_before_launch(Some("tool_unavailable"), None);
    }
    // ②b 程序定位（共用 locator，请求时**冻结**绝对入口，随 CreateRun 一路带到
    // 最终起窗）：**唯一选择结果**。顺序保证显式指认错误先于布尔探测暴露——
    // CLI_OVERRIDE_INVALID 必须原样回传（否则会被 tool_unavailable 抢先吃掉、
    // 用户看不到「手选路径无效」）；resolver 未命中 = tool_unavailable（执行器
    // 不再按裸名二次搜索）。不做任何手机侧路径输入。
    let launch_entry = match (hub.program_resolver)(&tool) {
        Ok(program) => {
            // `program_resolver` 刚给出的冻结结论即唯一权威：生产不再调用
            // `tool_probe` 二次解析同一 resolver 去否决它。仅测试夹具
            //（`enforce_tool_probe_after_resolve`）保留既有 third-gate 语义。
            if hub.enforce_tool_probe_after_resolve && !(hub.tool_probe)(&tool) {
                return reject_before_launch(Some("tool_unavailable"), None);
            }
            program.launch_entry.to_string_lossy().into_owned()
        }
        Err(error) if error.code == crate::linker::program_locator::CLI_OVERRIDE_INVALID => {
            // 错误脱敏：手机端只收结构化机器码 + 通用提示，不回传 error.message
            // （其中含本机绝对路径）；细节仅进服务端日志。
            log::warn!("session-create 程序指认非法（{}）: {}", tool, error.message);
            return reject_before_launch(
                Some("cli_override_invalid"),
                Some("CLI_OVERRIDE_INVALID: 主机上为本次工具配置的程序路径无效，请在桌面设置中重新选择"),
            );
        }
        Err(error) => {
            log::warn!("session-create 程序定位失败（{}）: {}", tool, error.message);
            return reject_before_launch(Some("tool_unavailable"), None);
        }
    };
    // ③ 路径校验链（trim 契约：同一 trim 后串贯穿 validate / create_dir_all / 起窗 cwd）
    if dir.chars().count() > MAX_SEND_CHARS {
        // 评审修复⑥：超长路径回 reasonCode（移动端分診可辨），与首句封顶同标尺
        return reject_before_launch(Some("path_too_long"), None);
    }
    // 首句入参封顶（C6 评审 I1）：与 /session-send 同标尺（10k），防无界注入文本
    if let Some(m) = &req.first_message {
        if m.trim().chars().count() > MAX_SEND_CHARS {
            return reject_before_launch(None, None);
        }
    }
    if let Err(rej) = crate::inject::create_path::validate(&dir, std::env::consts::OS) {
        // 修复批 I1：定位详情双通道（响应体 reason + 服务端日志），排障主张成立
        log::warn!("session-create 路径拒绝（{dir}）: {}", rej.message);
        return reject_before_launch(Some(rej.code), Some(&rej.message));
    }
    // Windows：先对全段做静态检查（真实父 / 实际本地卷 / 控制字等），再以已核验
    // 父目录句柄为锚逐段相对创建；不跟随重解析点，也不把「先建后验」带回来。
    // 返回的 path 是规范真值串（无 `\\?\` 前缀），同一串贯穿起窗 cwd / locator /
    // 审计；身份随 CreateRun 到起窗边界复核。
    #[cfg(windows)]
    let project_directory = match crate::inject::create_path::prepare_native_create_directory(&dir)
    {
        Ok(directory) => directory,
        Err(rej) => {
            log::warn!("session-create 目录准备拒绝（{dir}）: {}", rej.message);
            return reject_before_launch(Some(rej.code), Some(&rej.message));
        }
    };
    #[cfg(windows)]
    let dir = project_directory.path.clone();
    #[cfg(windows)]
    let project_directory = Some(project_directory);
    #[cfg(not(windows))]
    let project_directory: Option<crate::inject::create_path::CreateDirectory> = None;
    #[cfg(not(windows))]
    if let Err(e) = std::fs::create_dir_all(&dir) {
        log::warn!("session-create mkdir 失败（{dir}）: {e}");
        return reject_before_launch(Some("mkdir_failed"), None);
    }
    // ④ 黄字信号（探测性扫描不占单飞判定——先取数，后原子占位）
    let probe_st = st.clone();
    let probe_dir = dir.clone();
    let probe_tool = tool.clone();
    let has_active = tokio::task::spawn_blocking(move || {
        has_active_session_for(&probe_st, &probe_tool, &probe_dir)
    })
    .await
    .unwrap_or_else(|e| {
        log::error!("session-create 活跃信号扫描任务异常: {e}");
        false
    });
    // ⑤ 终端任务按设备和请求标识去重；刷新只能查回本次任务。
    let task = if let Some(intent) = window_intent.clone() {
        hub.reserve_window(intent)
    } else {
        hub.reserve().map(|id| (id, true))
    };
    let Some((task_id, new_task)) = task else {
        return json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({ "error": "conflict" }),
        );
    };
    if !new_task {
        return json_no_store(
            StatusCode::OK,
            serde_json::json!({ "taskId": task_id, "hasActiveSession": has_active }),
        );
    }
    if let Some(intent) = &window_intent {
        // 图2：窗口意图占位 + 单次状态 unknown 行**同一事务**，不留半占位。
        let reserved = st.store.with(|conn| {
            crate::database::dao::opencode_creates::reserve_window_and_status(
                conn,
                &device_id,
                &intent.request_id,
                &intent.intent_digest,
            )
        });
        match reserved {
            Err(_) => {
                hub.update(task_id, |task| {
                    task.phase = "failed".into();
                    task.detail =
                        Some("OC_STORE_FAILED: 创建状态账本写入失败——保守按结果未知处理".into());
                });
                return json_no_store(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({"error":"OC_STORE_FAILED"}),
                );
            }
            Ok(r) if !r.window => {
                hub.update(task_id, |task| {
                    task.phase = "failed".into();
                    task.detail = Some("本次未请求启动终端，上一次交付不可重复".into());
                });
                return json_no_store(
                    StatusCode::CONFLICT,
                    serde_json::json!({"error":"conflict","reasonCode":"opencode_window_delivery_unknown"}),
                );
            }
            Ok(r) if !r.status => {
                hub.update(task_id, |task| {
                    task.phase = "failed".into();
                    task.detail =
                        Some("OC_STORE_FAILED: 创建状态账本写入失败——保守按结果未知处理".into());
                });
                return json_no_store(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({"error":"OC_STORE_FAILED"}),
                );
            }
            Ok(_) => {}
        }
    }
    // ⑥ 组装首句（既有 compose 单点复用——签名/斜杠裸注入分流与常规投递同词表，
    // 勿手写第二份 `[mobile …]` 构造）：四工具同口径，空白 → 默认探针 `hi`，
    // 显式首句原样透传。OpenCode 不再走「空串起窗」旧分支。
    let composed = {
        let text = requested_first
            .clone()
            .unwrap_or_else(|| CREATE_DEFAULT_FIRST_MESSAGE.to_owned());
        let signature = st
            .store
            .with(crate::inject::normalize::message_signature_enabled_conn);
        crate::inject::normalize::compose_injection_flagged(&device_name, &text, signature)
    };
    let run = CreateRun {
        task_id,
        tool,
        dir,
        project_directory,
        launch_entry,
        composed,
        device_id,
        device_name,
        window_intent_digest: window_intent.as_ref().map(|intent| intent.intent_digest),
        window_request_id: window_intent
            .as_ref()
            .map(|intent| intent.request_id.clone()),
    };
    // 管线 detached 跑 + panic 兜底（C6 评审 M4）：spawn_blocking panic 会留下
    // 非终态任务 → 单飞额度被永久占用（后续 create 恒 409）。监视 JoinHandle，
    // panic（JoinError）时把任务置 failed——正常路径已自置终态，此处只兜异常中止。
    let pipeline_st = st.clone();
    let handle = tokio::task::spawn_blocking(move || {
        run_create_pipeline(pipeline_st, run);
    });
    let watch_st = st.clone();
    tokio::spawn(async move {
        if handle.await.is_err() {
            watch_st.create_hub.update(task_id, |t| {
                if t.phase != "done" && t.phase != "failed" {
                    t.phase = "failed".to_string();
                    t.detail = Some("创建管线异常中止——单飞额度已释放，请重试".to_string());
                }
            });
        }
    });
    // ⑦ 立即回执（任务在飞；黄字信号随行）
    json_no_store(
        StatusCode::OK,
        serde_json::json!({ "taskId": task_id, "hasActiveSession": has_active }),
    )
}

/// 管线一次运行的封闭上下文（spawn_blocking 全程持有；设备身份来自 POST 闸门
/// 上下文，管线内审计/组装均取自此——spec §4.5）
struct CreateRun {
    task_id: u64,
    tool: String,
    /// 规范目标目录（Windows = prepare_native_create_directory 真值串；其它平台
    /// = trim 后串）。起窗 cwd / locator 作用域 / 审计同一串。
    dir: String,
    /// Windows 目录冻结身份：起窗前与发包前按 `still_current` 复核目录未被替换。
    /// 非 Windows 恒 None（POSIX 创建链不产出该记录，语义逐字不变）。
    project_directory: Option<crate::inject::create_path::CreateDirectory>,
    /// 请求入口冻结的绝对 launch entry（共用 program_locator 唯一解析结果；
    /// 未命中在请求期已受控拒绝，这里恒为绝对路径）。Task 2 用它核对真实新窗身份。
    launch_entry: String,
    /// 实际注入的首句（compose 产物，带移动端签名）
    composed: String,
    device_id: String,
    device_name: String,
    /// 图2 单次状态账本的意图摘要（仅 Windows OpenCode 窗口请求有）；终态
    /// CAS 写入要求同 ID 同摘要，防同 ID 异意图移植状态。
    window_intent_digest: Option<[u8; 32]>,
    /// 同上：原窗口请求 ID（非窗口请求为 None）。
    window_request_id: Option<String>,
}

/// 是否 Windows OpenCode 共享新建：必须经「受控直起 + 可信定位」锚定本次新窗，
/// 不再用同目录同名进程猜归属。macOS OpenCode 不走本端点（原生创建）。
fn uses_tracked_launch(tool: &str) -> bool {
    tool == "opencode" && cfg!(windows)
}

/// 起窗后的 TUI 锚定（opening_terminal 段）。分两条既有语义：
/// - 其它工具：`resume_spawner` + `pid_finder`（C6 原路径，零变更）；
/// - Windows OpenCode：`hub.launcher` 直起冻结入口（固定 argv 取自
///   `create_command` 表的静态 token，首句不入命令行）→ `hub.locator` 轮询，
///   只认本次直接启动的根进程及其精确代际；`Pending` 有界等待，`Ambiguous`/`RootGone` 直接
///   失败且零按键零文本。
///
/// 返回锚定结果（pid + 供发包前复核的目标身份）。
struct AnchoredTui {
    pid: u32,
    /// 仅 tracked 路径有：`(LaunchedRoot, TuiTarget)`，供发包前 `confirm_target` 复核。
    tracked: Option<(
        crate::remote::server::LaunchedRoot,
        crate::window::launch_track::TuiTarget,
    )>,
}

/// 定位轮询预算（tracked 路径）：25 轮 × [`LAUNCH_LOCATE_STEP_MS`] ≈ 30s。
const LAUNCH_LOCATE_MAX_ROUNDS: usize = 25;
/// 定位轮询步距（经 `hub.pacer`，测试零真实睡眠）。
const LAUNCH_LOCATE_STEP_MS: u64 = 1_200;

fn anchor_new_tui(
    st: &Arc<RemoteState>,
    run: &CreateRun,
) -> Result<AnchoredTui, (String, String, bool)> {
    // 起窗边界复核（Windows）：目录冻结身份必须仍等于当前真实落点——创建与起窗
    // 之间目录被替换/改名/改指向时零起窗拒绝。直起与通用 Windows 起窗共用本点。
    // 复核成功后取**不可伪造的 RAII 租约**（打开目录句柄，共享模式不含
    // FILE_SHARE_DELETE），并持有到本次起窗+锚定完成——不是「检查后立刻关句柄」，
    // 起窗 cwd 在 launcher 执行期间不能被换掉。
    if let Some(directory) = run.project_directory.as_ref() {
        if directory.path != run.dir || !directory.still_current() {
            return Err((
                "directory_unresolved".to_string(),
                "CREATE_DIRECTORY_CHANGED: 目标目录在起窗前已变化，未发送任何内容".to_string(),
                false,
            ));
        }
    }
    #[cfg(windows)]
    let _directory_lease = match run.project_directory.as_ref() {
        Some(directory) => match directory.acquire_lease() {
            Some(lease) => Some(lease),
            None => {
                return Err((
                    "directory_unresolved".to_string(),
                    "CREATE_DIRECTORY_CHANGED: 目标目录在起窗前已变化，未发送任何内容".to_string(),
                    false,
                ))
            }
        },
        None => None,
    };
    let hub = st.create_hub.clone();
    if uses_tracked_launch(&run.tool) {
        // 固定参数：复用 resume.rs 的 create 命令表静态 token（首 token 是裸命令名，
        // 由冻结入口替代；其余 token = 固定 argv）。不复制第二份工具命令表。
        // Windows 新建只连接既有托管服务，不创建私有 standalone 服务。
        let fixed_tokens: Vec<String> = Vec::new();
        let request = crate::remote::server::CreateLaunchRequest {
            launch_entry: std::path::PathBuf::from(&run.launch_entry),
            args: fixed_tokens,
            cwd: run.dir.clone(),
        };
        let root = match (hub.launcher)(&request) {
            Ok(root) => root,
            Err(error) => return Err(("launch_failed".to_string(), error, false)),
        };
        if root
            .root_creation_filetime
            .filter(|value| *value != 0)
            .is_none()
        {
            return Err((
                "tui_not_found".to_string(),
                "CREATE_TARGET_UNVERIFIED: 起窗根进程精确代际不可用，未发送任何内容".to_string(),
                true,
            ));
        }
        let scope = crate::window::launch_track::LaunchScope {
            expected_program: request.launch_entry.as_path(),
            cwd: &run.dir,
        };
        let mut outcome = crate::window::launch_track::LocateOutcome::Pending;
        for _ in 0..LAUNCH_LOCATE_MAX_ROUNDS {
            (hub.pacer)(LAUNCH_LOCATE_STEP_MS);
            outcome = (hub.locator)(&root, &scope);
            if let crate::window::launch_track::LocateOutcome::Found(target) = outcome {
                if target
                    .creation_filetime
                    .filter(|value| *value != 0)
                    .is_none()
                {
                    return Err((
                        "tui_not_found".to_string(),
                        "CREATE_TARGET_UNVERIFIED: 新窗精确代际不可用，未发送任何内容".to_string(),
                        true,
                    ));
                }
                hub.update(run.task_id, |t| t.spawned_pid = Some(target.pid));
                return Ok(AnchoredTui {
                    pid: target.pid,
                    tracked: Some((root, target)),
                });
            }
            if matches!(
                outcome,
                crate::window::launch_track::LocateOutcome::Ambiguous
                    | crate::window::launch_track::LocateOutcome::RootGone
            ) {
                break;
            }
        }
        let detail = match outcome {
            crate::window::launch_track::LocateOutcome::RootGone => {
                "CREATE_TUI_NOT_FOUND: 本次起窗的根进程已不在（未定位到可信 TUI），未发送任何内容".to_string()
            }
            crate::window::launch_track::LocateOutcome::Ambiguous => {
                "CREATE_TUI_NOT_FOUND: 未能确认是本次直接启动的窗口，未发送任何内容".to_string()
            }
            _ => format!(
                "CREATE_TUI_NOT_FOUND: 起窗后 {}s 内未定位到本次新窗（TUI 未就绪或窗口身份不可证），未发送任何内容",
                LAUNCH_LOCATE_MAX_ROUNDS as u64 * LAUNCH_LOCATE_STEP_MS / 1000
            ),
        };
        return Err(("tui_not_found".to_string(), detail, false));
    }
    // 其它工具：既有 C6 路径逐字保留。
    let spec = crate::inject::resume::build_create_spawn_spec_pinned(
        crate::inject::resume::windows_terminal_path().as_deref(),
        &run.dir,
        &run.tool,
        Some(run.launch_entry.as_str()),
    );
    if let Err(e) = (st.resume_spawner)(&spec) {
        return Err((
            "spawn_failed".to_string(),
            format!("终端启动失败：{e}"),
            false,
        ));
    }
    match (hub.pid_finder)(&run.tool, std::path::Path::new(&run.dir)) {
        Ok(pid) => {
            hub.update(run.task_id, |t| t.spawned_pid = Some(pid));
            Ok(AnchoredTui { pid, tracked: None })
        }
        Err(e) => Err(("tui_not_found".to_string(), e, true)),
    }
}

/// create 审计行的 content 摘要（目标目录+tool；**不写首句原文**——首句走 send 行）
fn create_audit_summary(run: &CreateRun) -> String {
    format!("create {} @ {}", run.tool, run.dir)
}

/// 任务置 failed（detail = 中文现场；`window_kept` = 终端窗口在场，追加
/// 「保留供查看现场」减压指引——失败不自动清场）并落 create 审计行。
/// `evidence`（§4.4 补实现）：unrecognized_screen 失败的证据快照路径——追加到
/// detail（用户可见排障入口）与审计 result（`failed:<code> evidence=<path>`，
/// spec「审计行附路径」的落点）
fn fail_create_task(
    st: &Arc<RemoteState>,
    run: &CreateRun,
    code: &str,
    detail: String,
    window_kept: bool,
    evidence: Option<&str>,
) {
    let candidate_retryable = uses_tracked_launch(&run.tool)
        && ((code == "launch_failed" && detail.starts_with("LAUNCH_SPAWN_FAIL: "))
            || code == "managed_unavailable");
    // 图2：明确未起窗必须**先落持久账本**才算安全可重发。写失败/无同意图摘要
    // 一律保守 unknown——内存不得给 retryableBeforeLaunch=true 绕过持久闸。
    let retryable_before_launch = if candidate_retryable {
        let persisted = match (run.window_request_id.as_deref(), run.window_intent_digest) {
            (Some(request_id), Some(digest)) => st.store.with(|conn| {
                crate::database::dao::opencode_creates::mark_request_not_started(
                    conn,
                    &run.device_id,
                    request_id,
                    &digest,
                    Some(&detail),
                )
                .unwrap_or(false)
            }),
            _ => false,
        };
        if !persisted {
            log::warn!(
                "session-create 明确未起窗持久写失败（{}）——保守按未知处理",
                run.task_id
            );
        }
        persisted
    } else {
        false
    };
    let detail = if window_kept {
        format!("{detail}（终端窗口保留供查看现场）")
    } else {
        detail
    };
    let detail = match evidence {
        Some(p) => format!("{detail}（现场快照：{p}）"),
        None => detail,
    };
    st.create_hub.update(run.task_id, |t| {
        t.phase = "failed".to_string();
        t.detail = Some(detail);
        t.retryable_before_launch = retryable_before_launch;
    });
    let result = match evidence {
        Some(p) => format!("failed:{code} evidence={p}"),
        None => format!("failed:{code}"),
    };
    endpoint_audit(
        st,
        &run.device_id,
        &run.device_name,
        &run.tool,
        "",
        &create_audit_summary(run),
        "create",
        &result,
    );
}

/// §4.4 证据落档（2026-10-03 用户裁决补实现）：`unrecognized_screen` 失败时把
/// **末次屏读快照**（文本逐行——spec 原文「截图」，落档形态取文本快照：管线
/// 内已有逐行屏读，文本可 grep 可 diff，PNG 需另起 PrintWindow 通道，排障价值
/// 不抵增量）写入 `<base>/create-<taskId>-<时间戳>.txt`，返回完整路径。base =
/// None（测试缝禁用）或建目录/写文件失败 → None：证据落档是尽力而为的辅助
/// 通道，失败不阻塞失败回执主流程。
fn write_create_evidence(
    base: Option<&std::path::Path>,
    task_id: u64,
    tool: &str,
    dir: &str,
    screen: &[String],
) -> Option<String> {
    let base = base?;
    std::fs::create_dir_all(base).ok()?;
    let ts = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let path = base.join(format!("create-{task_id}-{ts}.txt"));
    let mut body = format!(
        "兔维斯新建会话未识别屏现场快照\n任务 {task_id} · 工具 {tool} · 目录 {dir}\n\
         采集 {ts}（末次屏读逐行原文）\n----\n"
    );
    for line in screen {
        body.push_str(line);
        body.push('\n');
    }
    std::fs::write(&path, body).ok()?;
    Some(path.to_string_lossy().to_string())
}

/// 新建会话管线（C6，spec §4 第 3–5 步；detached spawn_blocking 全程）：
/// 1. opening_terminal：起窗 → 立即锚定（Windows OpenCode 走「受控直起 + 可信定位」，
///    其它工具走 resume_spawner + pid_finder，见 [`anchor_new_tui`]）；
/// 2. dialog_handling：`run_pipeline` 缝装配（屏读步距 / 键间隔 / 物化轮询步距的
///    真实睡眠全部经 create_hub.pacer 缝——内核与管线逻辑零真实睡眠）；
/// 3. waiting_materialize：物化轮询（[`MATERIALIZE_MAX_ROUNDS`] 轮 × 2s 步距预算）
///    → discover 缝逐候选 → confirm_probe 戳命中 → done；
/// 4. 超时 → failed（materialize_timeout）。失败一律不自动清场。
fn run_create_pipeline(st: Arc<RemoteState>, run: CreateRun) {
    let hub = st.create_hub.clone();
    let task_id = run.task_id;
    // since 在管线起点采样（信任处置即建 rollout 的工具——codex——其落盘早于首句
    // 注入；since 晚于落盘会整轮 miss。confirm 戳是最终判据，since 取宽不假阳）
    let since = std::time::SystemTime::now();
    // 起窗前冻结唯一已登记的托管服务；未知时不启动窗口。
    let managed = if uses_tracked_launch(&run.tool) {
        match (hub.prepare_managed)(&st.opencode_native, std::path::Path::new(&run.dir)) {
            Ok(pin) => Some(pin),
            Err(_error) => {
                fail_create_task(
                    &st,
                    &run,
                    "managed_unavailable",
                    "CREATE_MANAGED_UNAVAILABLE: 请先在桌面启动普通 OpenCode 托管服务".to_string(),
                    false,
                    None,
                );
                return;
            }
        }
    } else {
        None
    };
    if managed.is_some()
        && !matches!(
            st.store
                .try_with(|conn| crate::remote::pairing::device_valid_checked(
                    conn,
                    &run.device_id,
                    chrono::Utc::now().timestamp_millis()
                )),
            Some(Ok(true))
        )
    {
        fail_create_task(
            &st,
            &run,
            "managed_unavailable",
            "CREATE_MANAGED_UNAVAILABLE: 请先在桌面启动普通 OpenCode 托管服务".to_string(),
            false,
            None,
        );
        return;
    }
    // ---- 1. opening_terminal ----
    hub.update(task_id, |t| t.phase = "opening_terminal".to_string());
    let anchor = match anchor_new_tui(&st, &run) {
        Ok(anchor) => anchor,
        Err((code, detail, window_kept)) => {
            fail_create_task(&st, &run, &code, detail, window_kept, None);
            return;
        }
    };
    let pid = anchor.pid;
    if let Some((_, target)) = anchor.tracked {
        let observer_ready = (0..12).any(|_| {
            if (hub.observer_ready)(target.pid, target.creation_filetime.unwrap_or(0)) {
                return true;
            }
            (hub.pacer)(500);
            false
        });
        if !observer_ready {
            fail_create_task(&st, &run, "observer_unavailable", "CREATE_OBSERVER_UNAVAILABLE: 终端已打开，但新窗观察器未确认首页。首句未发送，请在桌面核对观察器与终端。".to_string(), true, None);
            return;
        }
    }
    // ---- 2. dialog_handling（run_pipeline 缝装配）----
    hub.update(task_id, |t| t.phase = "dialog_handling".to_string());
    // 族规格：None → FALLBACK_SPEC + 登记一条 log（families 单点，勿自造规格）
    let fam = crate::inject::families::family_for(&run.tool).unwrap_or_else(|| {
        log::warn!(
            "create: 工具 {} 无族规格，按 FALLBACK_SPEC 快消费者口径注入（登记）",
            run.tool
        );
        crate::inject::families::FALLBACK_SPEC
    });
    // 发包前归属复核（仅 tracked 路径）：每次按键/注入前重新定位并要求唯一目标的
    // (pid, 精确代际) 与锚定完全一致——同路径进程 1s 内复用 PID 在这里被拒。
    // 经 `hub.confirm_target` 缝（平台无关签名）：Windows 生产转 launch_track::
    // confirm_target，非 Windows 恒 false——api.rs 不出现平台 cfg（Mac 可编译）。
    // 其它工具的锚定语义（pid_finder）逐字不变（None = 不设此闸）。
    let tracked_check = anchor.tracked.map(|(root, target)| {
        let hub_check = hub.clone();
        let scope_program = std::path::PathBuf::from(&run.launch_entry);
        let scope_cwd = run.dir.clone();
        let native = st.opencode_native.clone();
        let check_state = st.clone();
        let device_id = run.device_id.clone();
        let managed = managed.clone();
        move || -> Result<(), String> {
            let scope = crate::window::launch_track::LaunchScope {
                expected_program: scope_program.as_path(),
                cwd: &scope_cwd,
            };
            if matches!(check_state.store.try_with(|conn| crate::remote::pairing::device_valid_checked(conn, &device_id, chrono::Utc::now().timestamp_millis())), Some(Ok(true)))
                && (hub_check.confirm_target)(&root, &target, &scope)
                && (hub_check.observer_ready)(target.pid, target.creation_filetime.unwrap_or(0))
                && managed.as_ref().is_some_and(|pin| (hub_check.verify_managed_window)(&native, pin, &target, std::path::Path::new(&scope_cwd)).is_ok())
            {
                Ok(())
            } else {
                Err("CREATE_TARGET_UNVERIFIED: 本次新窗身份复核未通过（根代际或目标代际已变），已拒绝发送".to_string())
            }
        }
    });
    let st_screen = st.clone();
    // tracked 新窗（Windows OpenCode 受控直起）的屏读只认严格 PID 控制台屏读：
    // 严格读失败即当作本轮未读到（None 进未识别轮），绝不回落到按工具名猜进程的
    // `screen_probe`（那会读到祖先/同目录其它控制台）。其它工具走既有缝不变。
    // 代际钉住：传给严格缝的是锚定时已核验的原始 FILETIME，严格缝
    // 在控制台临界区内持句柄复核后才附加——等锁期间目标退出 + PID 复用即失败。
    let strict_target = anchor.tracked.map(|(_, target)| target);
    // 末次屏读快照（§4.4 证据落档）：screen 缝每次回读顺手留存——unrecognized
    // 失败时这就是「现场」；Arc<Mutex> 穿 move 闭包
    let last_screen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let screen_sink = last_screen.clone();
    let screen = move |_p: u32| -> Option<Vec<String>> {
        // 步距睡眠在真缝闭包内（SCREEN_POLL_STEP_MS 消费契约；处置→idle 沉降由本
        // 步距近似覆盖——探测口径内，C6 报告登记）
        (st_screen.create_hub.pacer)(crate::inject::create::SCREEN_POLL_STEP_MS);
        let s = match strict_target {
            Some(target) => match (st_screen.create_hub.strict_screen)(
                pid,
                target.creation_filetime.unwrap_or(0),
            ) {
                Ok(lines) => Some(lines),
                Err(error) => {
                    log::warn!("create: 严格屏读失败（pid={pid}）：{error}");
                    None
                }
            },
            None => (st_screen.screen_probe)("", pid),
        };
        if let Some(lines) = &s {
            *screen_sink.lock().unwrap_or_else(|e| e.into_inner()) = lines.clone();
        }
        s
    };
    let st_key = st.clone();
    let key_check = tracked_check.clone();
    let strict_key_target = strict_target;
    let send_key = move |_p: u32, k: &str| -> Result<(), String> {
        if let Some(check) = &key_check {
            check()?;
        }
        (st_key.create_hub.pacer)(crate::inject::create::KEY_GAP_MS);
        // tracked 路径（本次新窗）：严格 PID 派发——附加失败即停，绝不落祖先控制台；
        // 已核验目标代际随参数入缝（临界区内持句柄复核，防等锁期间 PID 复用）。
        if let Some(target) = strict_key_target {
            return (st_key.create_hub.inject_strict_key)(
                pid,
                target.creation_filetime.unwrap_or(0),
                k,
                &fam,
            );
        }
        st_key.injector.locate_and_send_key_spec(pid, k, &fam)
    };
    let st_text = st.clone();
    let hub_text = hub.clone();
    let strict_text_target = strict_target;
    // **本次首句真实发包起点**（epoch ms）：tracked 路径取严格缝在临界区内、
    // 提交回车**之前**回传的时刻（只有正文与 Enter 都写成功才有值）；其它工具
    // 维持注入前采样。物化段用它当「新 user 消息时间戳」下界——早于此刻的消息
    // 一概不属于本次派发。管线只注入一次，此值即本次首句派发时刻。
    let first_send_at_ms = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0));
    let send_boundary = first_send_at_ms.clone();
    let send_text = move |_p: u32, text: &str| -> Result<(), String> {
        // injecting_first 是真实可观察相变——在闭包内置 phase（复核失败则不置相）
        if let Some(check) = &tracked_check {
            check()?;
        }
        hub_text.update(task_id, |t| t.phase = "injecting_first".to_string());
        // tracked 路径：严格 PID 文本派发（阻断①），代际随参数入缝做临界区内复核。
        // 发包边界取严格缝回传的**提交回车前**时间戳（锁内采样）：本函数内的
        // 「注入前采样」会把等锁/附加/正文写入耗时算进去，可能认到之前的桌面动作。
        if let Some(target) = strict_text_target {
            let submit_at_ms = (st_text.create_hub.inject_strict_text)(
                pid,
                target.creation_filetime.unwrap_or(0),
                text,
                &fam,
                &|| {
                    tracked_check
                        .as_ref()
                        .ok_or_else(|| "CREATE_TARGET_UNVERIFIED".to_string())?(
                    )
                },
            )?;
            if submit_at_ms > 0 {
                send_boundary.store(submit_at_ms, std::sync::atomic::Ordering::SeqCst);
            }
            return Ok(());
        }
        // 其余工具走既有 injector 缝（边界语义不变：注入前采样）
        let sent_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        send_boundary.store(sent_at, std::sync::atomic::Ordering::SeqCst);
        st_text.injector.locate_and_inject_spec(pid, text, &fam)
    };
    let deps = crate::inject::create::CreateDeps {
        screen: &screen,
        send_key: &send_key,
        send_text: &send_text,
    };
    let params = crate::inject::create::Params {
        tool: run.tool.clone(),
        dir: std::path::PathBuf::from(&run.dir),
        first_message: String::new(),
        // codex hooks 审查框核验式信任（C8 用户在场裁决）：读本机 ~/.codex/hooks.json
        // 全条目我方核验（monitor::hooks 同判据）——混杂/失败 false → 管线 esc 跳过
        hooks_trust_ok: dirs::home_dir()
            .map(|h| crate::monitor::hooks::codex_hooks_all_ours(&h))
            .unwrap_or(false),
        composed: run.composed.clone(),
    };
    let outcome = crate::inject::create::run_pipeline(&deps, &params);
    // dialog 行（场景+键序摘要，如 `create_trust: down,enter`——计划权威示例形态；
    // 物化前 session_id=""）
    for (scenario, keys) in &outcome.dialog_log {
        let summary = if keys.is_empty() {
            scenario.clone()
        } else {
            format!("{scenario}: {}", keys.join(","))
        };
        endpoint_audit(
            &st,
            &run.device_id,
            &run.device_name,
            &run.tool,
            "",
            &summary,
            "dialog",
            "ok",
        );
    }
    match outcome.status {
        crate::inject::create::CreateStatus::WaitingMaterialize => {
            // send 行：首句（与常规投递同词表 content=composed 原文；物化前 sid=""）
            endpoint_audit(
                &st,
                &run.device_id,
                &run.device_name,
                &run.tool,
                "",
                &run.composed,
                "send",
                "ok",
            );
        }
        crate::inject::create::CreateStatus::Failed { code, message, .. } => {
            // §4.4 证据落档（用户裁决补实现）：未识别屏失败留末屏快照（其他失败码
            // 无屏读现场或已有结构化原因码，不落档）
            let evidence = if code == "unrecognized_screen" {
                let screen = last_screen
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                write_create_evidence(
                    (hub.evidence_dir)().as_deref(),
                    task_id,
                    &run.tool,
                    &run.dir,
                    &screen,
                )
            } else {
                None
            };
            fail_create_task(&st, &run, &code, message, true, evidence.as_deref());
            return;
        }
        // 内核只产出 WaitingMaterialize / Failed 两态（create.rs 模块文档）；防御臂
        // 按「未知现场」失败收口，不静默吞（同落末屏快照）
        _ => {
            let screen = last_screen
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let evidence = write_create_evidence(
                (hub.evidence_dir)().as_deref(),
                task_id,
                &run.tool,
                &run.dir,
                &screen,
            );
            fail_create_task(
                &st,
                &run,
                "unrecognized_screen",
                "状态机返回了非预期的终态".to_string(),
                true,
                evidence.as_deref(),
            );
            return;
        }
    }
    // ---- 3. waiting_materialize（物化轮询；候选 confirm 戳终判）----
    hub.update(task_id, |t| t.phase = "waiting_materialize".to_string());
    let stamp = crate::inject::confirm::stamp_of(&run.composed).to_string();
    // tracked 路径（本次新窗）的 SID 归属限制（阻断②）：同目录第一条时间命中的
    // `hi` 不能证明是本次新会话——必须由**本次已核验窗口 pid 的原生 `Opened`
    // 观察**确认该 SID，并在该 SID 上回读到本次新增记录（confirm 戳）才算成功。
    // `opened_probe == None`（无观察/未知）→ 不据此确认，继续等；预算尽 → 如实失败。
    // 其它工具（discoverer + 戳）语义逐字不变。
    let tracked_identity = anchor.tracked;
    // tracked 路径的回读边界 = **本次首句真实发包起点**（send_text 闭包注入前采样），
    // 不再用管线起点 `since`——`since` 早于起窗/信任处置，拿它当「新消息」下界会把
    // 起窗期间落库的旧内容也放过。管线只发一次首句，此值恒有；若采样缺失（0）则不
    // 可能满足下界，如实按未知继续等。回读只认该 SID 自己 `time_created >= 该边界`
    // 的 user 消息，历史旧 `hi` 不再可能假中。
    let dispatch_boundary_ms = first_send_at_ms.load(std::sync::atomic::Ordering::SeqCst);
    // 采样缺失（0）不具备证明力：没有真实发包起点就不认「新消息」，按未知继续等。
    let boundary_proven = dispatch_boundary_ms > 0;
    let opencode_root = dirs::home_dir()
        .and_then(|home| crate::inject::create_discover::create_store_root(&run.tool, &home));
    for _ in 0..crate::inject::create::MATERIALIZE_MAX_ROUNDS {
        (hub.pacer)(crate::inject::create::SCREEN_POLL_STEP_MS);
        let candidates = (hub.discoverer)(&run.tool, since, &run.dir);
        // 本候选经完整核验后才记下投影实际使用的窗身份（图2 持久 confirmed 原样采用）。
        let mut verified_identity: Option<String>;
        for sid in candidates {
            verified_identity = None;
            if let Some((root, target)) = &tracked_identity {
                if !boundary_proven {
                    continue;
                }
                // 观察必须正面确认「该窗打开的就是这个 SID」；否则跳过（不猜）。
                match (hub.opened_probe)(target.pid, target.creation_filetime.unwrap_or(0), &sid) {
                    Some(true) => {}
                    _ => continue,
                }
                // P1 回读证据：会话创建不得早于本次起窗（根锚 `root.created_ms`）；
                // 且发包边界之后必须真有该 SID 的 user 正文并与本次注入戳对得上。
                // 证据缺失（无会话行/库不可读/无派发后正文/创建时刻未知）→ 未知，
                // 继续等，绝不把旧 `hi` 当成功。
                let Some(store_root) = opencode_root.as_deref() else {
                    continue;
                };
                let evidence =
                    match (hub.readback)(&run.tool, store_root, &sid, dispatch_boundary_ms) {
                        Ok(Some(evidence)) => evidence,
                        _ => continue,
                    };
                let created_ok = evidence
                    .session_created_ms
                    .is_some_and(|created| created >= root.created_ms as i64);
                // 正文归属核（2026-12-09 证据修正）：比对**完整已发送正文**而非
                // 24 字符短尾戳——短尾戳可能命中更早的桌面动作/旧消息。规范化
                // （去移动端签名 + 去尾空白）后要求正文整体等于本次 composed；
                // 永远无法确认（正文缺失/不一致）→ unknown，继续等，不放宽。
                let text_ok = evidence
                    .first_user_text_after
                    .as_deref()
                    .is_some_and(|text| {
                        let expected =
                            crate::inject::normalize::strip_mobile_signature(&run.composed);
                        let actual = crate::inject::normalize::strip_mobile_signature(text);
                        !expected.is_empty() && expected.trim_end() == actual.trim_end()
                    });
                if !created_ok || !text_ok {
                    continue;
                }
                let Some(pin) = managed.as_ref() else {
                    continue;
                };
                let device_current = || {
                    matches!(
                        st.store
                            .try_with(|conn| crate::remote::pairing::device_valid_checked(
                                conn,
                                &run.device_id,
                                chrono::Utc::now().timestamp_millis()
                            )),
                        Some(Ok(true))
                    )
                };
                if !device_current() {
                    continue;
                }
                let Ok((view, projected_identity)) =
                    (hub.project_created_window)(&st, &sid, target, &run.device_id)
                else {
                    continue;
                };
                let expected = crate::inject::normalize::strip_mobile_signature(&run.composed);
                let view_has_first = view
                    .messages
                    .iter()
                    .filter(|message| {
                        message.role == "user"
                            && message.ts.is_some_and(|ts| ts >= dispatch_boundary_ms)
                    })
                    .min_by_key(|message| (message.ts, message.seq))
                    .is_some_and(|message| {
                        crate::inject::normalize::strip_mobile_signature(&message.content)
                            .trim_end()
                            == expected.trim_end()
                    });
                if !device_current()
                    || view.session_id != sid
                    || view.service_id.as_deref()
                        != Some(pin.descriptor.runtime.service_id.as_str())
                    || view.service_pid != Some(pin.descriptor.runtime.pid)
                    || !view_has_first
                    || (hub.verify_managed_generation)(
                        &st.opencode_native,
                        pin,
                        std::path::Path::new(&run.dir),
                    )
                    .is_err()
                {
                    continue;
                }
                verified_identity = Some(projected_identity);
            } else if !(st.confirm_probe)(&run.tool, &sid, &stamp) {
                continue;
            }
            // 图2：已验证的新窗须先写持久 confirmed 才算交付成功。账本写入失败或
            // 普通窗身份不可证 → 不冒充成功，内存只给 failed，状态保持 unknown。
            let confirmed_persisted =
                match (run.window_request_id.as_deref(), run.window_intent_digest) {
                    (Some(request_id), Some(digest)) => {
                        match (verified_identity, tracked_identity.as_ref()) {
                            (Some(identity), Some((_, target))) => {
                                // 按投影实际使用的身份 + 原 FILETIME 复核，绝不按裸 SID 另找。
                                let still_matches = (hub.window_identity_verify)(
                                    target.pid,
                                    target.creation_filetime.unwrap_or(0),
                                    &sid,
                                    &identity,
                                );
                                still_matches && st.store.with(|conn| {
                                crate::database::dao::opencode_creates::mark_request_confirmed(
                                    conn,
                                    &run.device_id,
                                    request_id,
                                    &digest,
                                    &sid,
                                    &identity,
                                )
                            }).unwrap_or(false)
                            }
                            _ => false,
                        }
                    }
                    // 非窗口请求不参与本状态机（其它 CLI 语义逐字不变）。
                    _ => true,
                };
            if !confirmed_persisted {
                log::warn!(
                    "session-create 已验证但 confirmed 持久写失败（{}）——保守按未知处理",
                    task_id
                );
                hub.update(task_id, |t| {
                    t.phase = "failed".to_string();
                    t.detail = Some("OC_STORE_FAILED: 创建结果已核实，但交付状态账本写入失败——保守按未知保留，请核对终端现场".to_string());
                });
                endpoint_audit(
                    &st,
                    &run.device_id,
                    &run.device_name,
                    &run.tool,
                    &sid,
                    &create_audit_summary(&run),
                    "create",
                    "failed:OC_STORE_FAILED",
                );
                return;
            }
            {
                hub.update(task_id, |t| {
                    t.phase = "done".to_string();
                    t.session_id = Some(sid.clone());
                });
                // codex hooks 信任提示（Done 附带）：T5 信号健康度同源 KV 一行判定
                //（hooks_registered_{tool}；经 DeviceStore 连接读——测试内存库同语义，
                // 零真实 ~/.tuvis 接触），不新建机制
                if run.tool == "codex" {
                    let registered = st.store.with(|c| {
                        crate::database::dao::settings::get_setting_conn(
                            c,
                            "hooks_registered_codex",
                        )
                    });
                    if registered.as_deref() != Some("true") {
                        hub.update(task_id, |t| {
                            t.detail = Some(
                                "codex 需在 TUI 内 /hooks 审阅并信任 兔维斯 钩子一次，事件才会触发（trust 后 hash 落用户层 config）"
                                    .to_string(),
                            );
                        });
                    }
                }
                endpoint_audit(
                    &st,
                    &run.device_id,
                    &run.device_name,
                    &run.tool,
                    &sid,
                    &create_audit_summary(&run),
                    "create",
                    "ok",
                );
                return;
            }
        }
    }
    // ---- 4. 物化超时 ----
    let timeout_detail = if tracked_identity.is_some() {
        format!(
            "CREATE_MATERIALIZE_UNVERIFIED: 首句已注入但未取得本次新窗的会话归属证据（{tool} {secs}s 预算）——\
             窗口观察未确认该会话或回读未见本次新增记录，请检查终端现场",
            tool = run.tool,
            secs = crate::inject::create::MATERIALIZE_MAX_ROUNDS
                * crate::inject::create::SCREEN_POLL_STEP_MS as usize
                / 1000
        )
    } else {
        format!(
            "首句已注入但 {} 物化超时（{}s 预算）——请检查终端现场",
            run.tool,
            crate::inject::create::MATERIALIZE_MAX_ROUNDS
                * crate::inject::create::SCREEN_POLL_STEP_MS as usize
                / 1000
        )
    };
    fail_create_task(&st, &run, "materialize_timeout", timeout_detail, true, None);
}

/// GET /m/api/v1/session-create/status?taskId=：任务快照（内存态读口）。
/// 未知 taskId → 404（兔维斯 重启丢任务亦此形态——引导移动端重新发起）。
pub async fn session_create_status(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(id) = params.get("taskId").and_then(|s| s.parse::<u64>().ok()) else {
        return json_no_store(
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": "no_task" }),
        );
    };
    let Some(t) = st.create_hub.snapshot(id) else {
        return json_no_store(
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": "no_task" }),
        );
    };
    let request_id_param = params.get("requestId").map(String::as_str);
    let mut retryable_before_launch = t.retryable_before_launch;
    // 旧客户端（无 requestId）只保留进度展示：不给可清本机 pending 的
    // retryable=true，也不透出可用于导航/清 pending 的成功 SID。
    let mut session_id = t.session_id.clone();
    // 只对同设备、同 requestId 已核身的窗口任务回显 ID（移动端据此走持久确认 GET）；
    // 非窗口任务/旧客户端不回显，不泄露别设备或内部信息。
    let mut echo_request_id: Option<&str> = None;
    match t.window_request.as_ref() {
        Some(intent) => {
            if !device_identity(&st, &headers).is_some_and(|(id, _)| id == intent.device_id) {
                return json_no_store(
                    StatusCode::NOT_FOUND,
                    serde_json::json!({"error":"no_task"}),
                );
            }
            // 重启后 taskId 计数归零会与别的设备/请求/工具的新任务撞号：
            // 带 requestId 必须同设备同窗口 ID 才认领，其余一律 404。
            match request_id_param {
                Some(request_id) if !request_id.is_empty() => {
                    if intent.request_id != request_id {
                        return json_no_store(
                            StatusCode::NOT_FOUND,
                            serde_json::json!({"error":"no_task"}),
                        );
                    }
                    echo_request_id = Some(request_id);
                }
                _ => {
                    retryable_before_launch = false;
                    session_id = None;
                }
            }
        }
        // 撞到其它工具的任务：带 requestId 的 OpenCode 客户端必须 404，
        // 不能靠 taskId 读到别的工具的 done/SID。
        None if request_id_param.is_some_and(|id| !id.is_empty()) => {
            return json_no_store(
                StatusCode::NOT_FOUND,
                serde_json::json!({"error":"no_task"}),
            );
        }
        None => {}
    }
    json_no_store(
        StatusCode::OK,
        serde_json::json!({
            "phase": t.phase,
            "detail": t.detail,
            "sessionId": session_id,
            "spawnedPid": t.spawned_pid,
            "retryableBeforeLaunch": retryable_before_launch,
            "requestId": echo_request_id,
        }),
    )
}

/// GET /m/api/v1/session-create/request-status?requestId=：图2 单次持久交付状态读口。
/// 与 `taskId` 的 status 端点独立——内存任务簿丢失（重启/崩溃）后仍可凭**配对设备 +
/// 原请求 ID**只读核对。参照 `session_open_status`：只做设备验证，不做续期/心跳；
/// 零 POST、零重投、零首句/路径入 URL。
/// - `not_started`：主机明确证据从未起窗且已持久落账（唯一可让用户再点生成新 ID）；
/// - `confirmed`：真实 SID + 已验证普通 windowIdentity 均已持久落账；
/// - `unknown`：旧占位/缺行/崩溃/意图不符/写失败——保守保留待核对。
pub async fn session_create_request_status(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some((device_id, _)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    let Some(request_id) = params.get("requestId").map(String::as_str).filter(|id| {
        (1..=128).contains(&id.len())
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    }) else {
        return bad_request_reason("opencode_window_request_required");
    };
    use crate::database::dao::opencode_creates::CreateRequestState;
    let status = st.store.with(|conn| {
        crate::database::dao::opencode_creates::get_request_status(conn, &device_id, request_id)
    });
    let (state, session_id, window_identity, reason_code, detail) = match status {
        Ok(Some(record)) => match record.state {
            // confirmed 却缺 SID 或普通窗身份 = 不可核对，保守 unknown。
            CreateRequestState::Confirmed
                if record.session_id.is_some() && record.window_identity.is_some() =>
            {
                (
                    "confirmed",
                    record.session_id,
                    record.window_identity,
                    None,
                    record.detail,
                )
            }
            CreateRequestState::NotStarted => ("not_started", None, None, None, record.detail),
            _ => (
                "unknown",
                None,
                None,
                Some("opencode_window_delivery_unknown"),
                record.detail,
            ),
        },
        Ok(None) => (
            "unknown",
            None,
            None,
            Some("opencode_window_delivery_unknown"),
            None,
        ),
        Err(_) => ("unknown", None, None, Some("OC_STORE_FAILED"), None),
    };
    json_no_store(
        StatusCode::OK,
        serde_json::json!({
            "requestId": request_id,
            "status": state,
            "sessionId": session_id,
            "windowIdentity": window_identity,
            "reasonCode": reason_code,
            "detail": detail,
        }),
    )
}

/// GET /create-projects 响应项（camelCase）
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateProjectDto {
    path: String,
    last_active_at: String,
    tools: Vec<String>,
    active_tools: Vec<String>,
}

/// 聚合桶（按归一目录名合并；path 保留快照优先的首见原形态）
#[derive(Default)]
struct CreateProjectBucket {
    path: String,
    last_active: chrono::DateTime<chrono::Utc>,
    tools: std::collections::BTreeSet<String>,
    active_tools: std::collections::BTreeSet<String>,
}

/// RFC3339 → UTC（畸形 None）
fn parse_rfc3339_utc(s: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&chrono::Utc))
}

/// GET /m/api/v1/create-projects?days=N（默认 7）：新建会话的目标目录候选列表。
/// 数据 = session_source 快照 ∪ archive_source（last_seen RFC3339 UTC 过 N 天窗，
/// parse 后比较——不裸串比较，sessions_archived 同规）；v1 路径规同款**非 ASCII
/// 过滤**（入参校验会拒，列表不再给不能用的候选）；project_path 归一去重
/// （monitor::cwd 归一域，与活跃信号/进程匹配同域）；lastActiveAt 降序。
pub async fn create_projects(
    State(st): State<Arc<RemoteState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let days = params
        .get("days")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(7)
        .clamp(1, 365);
    let st2 = st.clone();
    let resp = tokio::task::spawn_blocking(move || {
        let cutoff = chrono::Utc::now() - chrono::Duration::days(days);
        let mut buckets: std::collections::HashMap<String, CreateProjectBucket> =
            std::collections::HashMap::new();
        // 合并核（局部闭包非 fn：活/归档两源共用一段去重/窗口逻辑，单一实现）。
        // v1 同规：非 ASCII / 空白路径不入候选（create_path::validate 会拒）。
        let merge =
            |path: &str,
             tool: &str,
             seen: chrono::DateTime<chrono::Utc>,
             active: bool,
             buckets: &mut std::collections::HashMap<String, CreateProjectBucket>| {
                // 展示形态统一剥尾部分隔符（快照可能带尾斜杠，归一键同域不影响去重）
                let p = path.trim().trim_end_matches(['/', '\\']);
                if p.is_empty() || !p.is_ascii() {
                    return;
                }
                // 「不给不能用的候选」（C6 评审 M1）：黑名单/UNC 等命中 create_path
                // 拒绝码的路径不入列——点选后必 400 的候选没有价值
                if crate::inject::create_path::validate(p, std::env::consts::OS).is_err() {
                    return;
                }
                let key = crate::monitor::cwd::normalize_cwd_for_match(p);
                if key.is_empty() {
                    return;
                }
                let b = buckets.entry(key).or_insert_with(|| CreateProjectBucket {
                    path: p.to_string(),
                    last_active: seen,
                    tools: std::collections::BTreeSet::new(),
                    active_tools: std::collections::BTreeSet::new(),
                });
                if seen > b.last_active {
                    b.last_active = seen;
                }
                b.tools.insert(tool.to_string());
                if active {
                    b.active_tools.insert(tool.to_string());
                }
            };
        // 快照优先（活跃 + 展示形态优先）；畸形时间按当前时间兜底（sessions_archived
        // 软归档合成条目同款——活会话不该因时间串畸形而消失）
        for s in (st2.session_source)().sessions {
            let seen = parse_rfc3339_utc(&s.last_activity_at).unwrap_or_else(chrono::Utc::now);
            merge(
                &s.project_path,
                s.agent_type.tool_id(),
                seen,
                true,
                &mut buckets,
            );
        }
        // 归档行：过 N 天窗（畸形时间行防御性排除，sessions_archived 同规）
        for row in (st2.archive_source)() {
            let Some(seen) = parse_rfc3339_utc(&row.last_seen) else {
                continue;
            };
            if seen < cutoff {
                continue;
            }
            merge(
                &row.project_path,
                &row.agent_type,
                seen,
                false,
                &mut buckets,
            );
        }
        let mut items: Vec<CreateProjectBucket> = buckets.into_values().collect();
        items.sort_by_key(|b| std::cmp::Reverse(b.last_active));
        items
            .into_iter()
            .map(|b| CreateProjectDto {
                path: b.path,
                last_active_at: b
                    .last_active
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                tools: b.tools.into_iter().collect(),
                active_tools: b.active_tools.into_iter().collect(),
            })
            .collect::<Vec<_>>()
    })
    .await;
    match resp {
        Ok(projects) => json_no_store(StatusCode::OK, serde_json::json!({ "projects": projects })),
        Err(e) => {
            log::error!("create-projects 聚合任务异常: {e}");
            json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    fn windows_serialization_does_not_attach_new_identity_to_old_generation() {
        let pid = 0xffff_ffd4_u32;
        let old_creation = 133_000_000_000_000_000_u64;
        let new_creation = old_creation + 1;
        let keys = std::collections::HashMap::from([(
            ("ses_old".to_owned(), pid),
            ("new-identity".to_owned(), new_creation),
        )]);
        let rows = std::collections::HashMap::from([(pid, old_creation)]);
        let output = super::tag_windows_window_identities(
            serde_json::json!({"sessions": [{"id": "ses_old", "agentType": "opencode", "pid": pid, "windowCreation": old_creation}]}),
            &keys,
            &rows,
            // 对齐但无逐行来源：旧行保留自己的代际，不取得新身份。
            &super::WindowsSynthesizedRows {
                total: 1,
                rows: std::collections::HashMap::new(),
                ..Default::default()
            },
        ).unwrap();
        assert!(
            output["sessions"][0].get("windowIdentity").is_none(),
            "旧代际卡不能取得新身份: {output}"
        );
        assert_eq!(output["sessions"][0]["windowCreation"], old_creation);
    }
    /// 三轮 C：项目目录同一性——尾斜杠归一、macOS symlink（/tmp ↔ /private/tmp）、
    /// 真实不同目录（canonicalize 后仍不等）。
    #[test]
    fn same_project_dir_normalizes_and_resolves_symlinks() {
        // 通用面（跨平台）：尾斜杠/空白归一。
        assert!(same_project_dir("/tmp/travel", "/tmp/travel/"));
        assert!(same_project_dir(" /tmp/travel ", "/tmp/travel"));
        // 通用面：临时目录真实存在时 canonicalize 双侧成功；同一目录判等、
        // 不同目录不等（std::env::temp_dir 在 Linux/Windows/macOS 都有稳定布局）。
        let base = std::env::temp_dir();
        let dir_a = base.join(format!("tuvis-att-a-{}", std::process::id()));
        let dir_b = base.join(format!("tuvis-att-a-{}", std::process::id()));
        let dir_c = base.join(format!("tuvis-att-c-{}", std::process::id()));
        std::fs::create_dir_all(&dir_a).expect("建临时目录 a");
        std::fs::create_dir_all(&dir_c).expect("建临时目录 c");
        assert!(same_project_dir(
            &dir_a.to_string_lossy(),
            &dir_b.to_string_lossy()
        ));
        assert!(!same_project_dir(
            &dir_a.to_string_lossy(),
            &dir_c.to_string_lossy()
        ));
        std::fs::remove_dir_all(&dir_a).ok();
        std::fs::remove_dir_all(&dir_c).ok();
        // 目录不存在：canonicalize 失败 → 回退字符串比较，不等。
        assert!(!same_project_dir(
            "/tmp/definitely-missing-a",
            "/tmp/definitely-missing-b"
        ));
        // 符号链接解析（符号链接创建是 Unix 能力；macOS 特有的 /tmp↔/private/tmp
        // 布局单独断言，不混入跨平台用例）。
        #[cfg(unix)]
        {
            let real = base.join(format!("tuvis-att-real-{}", std::process::id()));
            let link = base.join(format!("tuvis-att-link-{}", std::process::id()));
            std::fs::create_dir_all(&real).expect("建真实目录");
            std::os::unix::fs::symlink(&real, &link).expect("建符号链接");
            assert!(same_project_dir(
                &link.to_string_lossy(),
                &real.to_string_lossy()
            ));
            std::fs::remove_dir_all(&real).ok();
            std::fs::remove_file(&link).ok();
        }
        #[cfg(target_os = "macos")]
        {
            // macOS 布局：/tmp 是 /private/tmp 的符号链接。
            let unique = format!("tuvis-att-macos-{}", std::process::id());
            let as_tmp = format!("/tmp/{unique}");
            let as_private = format!("/private/tmp/{unique}");
            std::fs::create_dir_all(&as_private).expect("建临时目录");
            assert!(
                same_project_dir(&as_tmp, &as_private),
                "{as_tmp} 与 {as_private} 应判同一目录"
            );
            std::fs::remove_dir_all(&as_private).ok();
        }
    }

    /// 三轮 C：一致性闸只对已绑定会话生效；未绑定（无 hub / 桥不知会话）直接放行。
    #[test]
    fn workspace_gate_passes_when_session_unbound() {
        assert!(ensure_project_matches_bound_workspace(None, "sess_x", "/anywhere").is_ok());
    }

    use super::*;
    use crate::remote::content::SessionMessage;

    /// 发现②预算回归锁：只读根解析错误 → HTTP 状态映射**单点**
    /// [`readonly_root_error_status`]——DSH_READ_TIMEOUT（预算内未完成）→ 504
    /// GATEWAY_TIMEOUT（「读取超时，点重试」）；其余（归属不可证明等）→ 403，
    /// 不把门拒绝伪装成超时、也不把超时伪装成归属拒绝。
    #[test]
    fn readonly_root_error_maps_timeout_to_504_and_rest_to_403() {
        use crate::services::dsh_control::error::{codes, DshError};
        let timeout = DshError::new(codes::READ_TIMEOUT, "budget exceeded");
        assert_eq!(
            readonly_root_error_status(&timeout),
            StatusCode::GATEWAY_TIMEOUT
        );
        let unproven = DshError::new(codes::SESSION_OWNERSHIP_UNPROVEN, "identity unproven");
        assert_eq!(readonly_root_error_status(&unproven), StatusCode::FORBIDDEN);
    }

    /// Task 6 回归锁：SSE 首帧快照帧必须携带 `version`（客户端据此做快照对账/纠偏）。
    /// 帧构造单点 = [`snapshot_frame_for_test`]（handler 与测试共用），本用例钉住字段在场。
    #[tokio::test]
    async fn sse_snapshot_frame_carries_version() {
        let v = super::snapshot_frame_for_test(
            crate::session::SessionsResponse {
                sessions: vec![],
                total_count: 0,
                waiting_count: 0,
            },
            42,
        );
        assert_eq!(v.get("version").and_then(|x| x.as_u64()), Some(42));
    }

    /// M4 回归锁：审计摘要文案**单点** [`mode_audit_content`]——成功臂与止血门拒绝臂
    /// 共用同一函数，本用例钉住两组各自的措辞（对账口径：账本正是拿它逐字对账，
    /// 两臂若各写一份格式化，措辞漂移即对不上账）。
    #[test]
    fn mode_audit_content_pins_group_wording() {
        use crate::inject::mode::ModeGroupId;
        // Mode 组沿用历史措辞「切换模式至 X」（空档名也照原样拼装，不特判）
        assert_eq!(
            mode_audit_content(ModeGroupId::Mode, "计划"),
            "切换模式至 计划"
        );
        // 其余组按组屏显标签出「切换{组}至 X」
        assert_eq!(
            mode_audit_content(ModeGroupId::Permission, "只读"),
            "切换权限至 只读"
        );
    }

    /// M-a 回归锁：权限菜单端点的审计摘要**单点** [`menu_audit_content`]——三处（拒绝臂
    /// / open 成功臂 / pick 成功臂）共用。三种形态逐字钉住；`pick` 缺编号这一态只在
    /// 止血门拒绝臂可达（成功臂有 400 缺号门），如实记「编号缺省」而不编编号。
    #[test]
    fn menu_audit_content_pins_three_wording() {
        assert_eq!(
            menu_audit_content("open", None),
            "打开权限菜单（终端菜单单选）"
        );
        assert_eq!(
            menu_audit_content("pick", Some(2)),
            "终端菜单第 2 项（权限切换）"
        );
        assert_eq!(
            menu_audit_content("pick", None),
            "终端菜单选择项（权限切换，编号缺省）"
        );
    }

    /// **poll_screen_changed 三态**（2026-10-06 SingleKey/KimiToggle 轮询升级的
    /// 回归锁）：变化即停（不带多余等待）；窗尽原样 → Unchanged（= 如实 Failed
    /// 的依据）；途中读不到屏 → Unreadable（不谎报）。
    #[test]
    fn poll_screen_changed_three_outcomes() {
        let base = vec!["a".to_string(), "b".to_string()];
        // ① 第 2 拍变化 → Changed 且只读 2 拍
        let seq = std::cell::RefCell::new(vec![
            Some(base.clone()),
            Some(vec!["a".to_string(), "b2".to_string()]),
        ]);
        let n = std::cell::Cell::new(0u32);
        let out = poll_screen_changed(
            &|_| {
                let i = n.get() as usize;
                n.set(n.get() + 1);
                seq.borrow_mut().get(i).cloned().flatten()
            },
            "t",
            &base,
            15,
            0,
        );
        assert!(matches!(out, ScreenChange::Changed(_)));
        assert_eq!(n.get(), 2, "命中即停");
        // ② 窗尽原样 → Unchanged（读满窗）
        let n2 = std::cell::Cell::new(0u32);
        let out2 = poll_screen_changed(
            &|_| {
                n2.set(n2.get() + 1);
                Some(base.clone())
            },
            "t",
            &base,
            5,
            0,
        );
        assert!(matches!(out2, ScreenChange::Unchanged));
        assert_eq!(n2.get(), 5, "窗尽读满");
        // ③ 第 1 拍读不到屏 → Unreadable（不轮到第 2 拍）
        let n3 = std::cell::Cell::new(0u32);
        let out3 = poll_screen_changed(
            &|_| {
                n3.set(n3.get() + 1);
                None
            },
            "t",
            &base,
            5,
            0,
        );
        assert!(matches!(out3, ScreenChange::Unreadable));
        assert_eq!(n3.get(), 1);
    }

    /// §4.4 证据落档（2026-10-03 用户裁决补实现）：tempdir 基座下快照文件落盘、
    /// 内容带现场头与逐行原文；base=None（测试缝禁用形态）不落档返回 None
    #[test]
    fn write_create_evidence_writes_snapshot_and_honors_disabled_base() {
        let td = tempfile::tempdir().unwrap();
        let path = write_create_evidence(
            Some(td.path()),
            7,
            "claude",
            r"E:\proj\demo",
            &["line 1".to_string(), "".to_string(), "❯ Yes".to_string()],
        )
        .expect("tempdir 基座必须落档");
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("任务 7"), "头部带任务号：{body}");
        assert!(body.contains(r"E:\proj\demo"), "头部带目标目录");
        assert!(
            body.contains("line 1") && body.contains("❯ Yes"),
            "屏读逐行原文"
        );
        assert!(path.contains("create-7-"), "文件名带任务号（定位）：{path}");
        // 禁用形态：None 基座（stub 缝）→ 不落档不报错
        assert_eq!(
            write_create_evidence(None, 8, "kimi", "/tmp/x", &["a".to_string()]),
            None
        );
    }

    /// **E2① 键序档锁**（用户终裁 CL-3 + kimi 数字禁令）：
    /// claude=数字优先+验证回退（渲染等待消除假阴性）；codex=数字直选；
    /// **kimi 恒导航确认**（'2'+Enter 误批准实证未被推翻——数字档是永久禁令）。
    /// 还原动作（变异）：把 kimi 格改成任何数字档 → 本测试先红（安全锁）。
    #[test]
    fn approve_dialog_keys_locks_e2() {
        assert_eq!(
            approve_dialog_keys("claude"),
            ApproveDialogKeys::DigitFirstWithVerify,
            "claude 数字直接选中（用户终裁）+渲染等待+验证回退"
        );
        assert_eq!(approve_dialog_keys("codex"), ApproveDialogKeys::DigitDirect);
        assert_eq!(
            approve_dialog_keys("kimi"),
            ApproveDialogKeys::NavigateConfirm,
            "kimi 计划批准框数字禁令（'2'+Enter 误批准实证）——永久导航档"
        );
        assert_eq!(
            approve_dialog_keys("opencode"),
            ApproveDialogKeys::NavigateConfirm,
            "未取证工具保守导航（到不了此路，纵深防御）"
        );
    }

    /// **2026-09-23 接线回归锁**：opencode 多选 submit 必须分派到
    /// [`StagePlan::OpencodeSubmit`]（首段「Confirm 已在场跳过 tab」→ enter），
    /// 而不是落进 claude 的 Submit 行走位形态（屏读判据在 opencode 屏上必失败）；
    /// advance 分派到单键通道。还原动作：删掉 `(Submit, "opencode")` 分支 → 本测试先红。
    #[test]
    fn stage_plan_dispatch_opencode_submit_is_wired() {
        let q = crate::inject::question::parse_questions(
            r#"{"questions":[{"question":"q","multiSelect":true,"options":[{"label":"a"},{"label":"b"}]}]}"#,
        )
        .unwrap()
        .remove(0);
        assert_eq!(
            StagePlan::for_action(
                crate::inject::question::AnswerAction::Submit,
                None,
                crate::inject::question::NavDirection::Next,
                false,
                false,
                &q,
                "opencode",
                4,
            ),
            StagePlan::OpencodeSubmit,
            "opencode 多选 submit 走 OpencodeSubmit 阶段机"
        );
        assert_eq!(
            StagePlan::for_action(
                crate::inject::question::AnswerAction::Submit,
                None,
                crate::inject::question::NavDirection::Next,
                false,
                false,
                &q,
                "claude",
                4,
            ),
            StagePlan::Submit { max_down_steps: 4 },
            "claude 多选 submit 维持 Submit 行走位形态（选项 2 + 2）"
        );
        assert_eq!(
            StagePlan::for_action(
                crate::inject::question::AnswerAction::Toggle,
                Some(1),
                crate::inject::question::NavDirection::Next,
                false,
                false,
                &q,
                "claude",
                4,
            ),
            StagePlan::ClaudeToggle { target: 1 },
            "claude 多选 toggle 走闭环切勾阶段机（2026-09-24 数字路径废止）"
        );
        assert_eq!(
            StagePlan::for_action(
                crate::inject::question::AnswerAction::Toggle,
                Some(0),
                crate::inject::question::NavDirection::Next,
                false,
                false,
                &q,
                "opencode",
                4,
            ),
            StagePlan::DigitKey {
                own_pos: 3,
                index: Some(0),
                verify_flip: true,
                advance_success: false,
            },
            "opencode toggle 走焦点守卫版单键（2026-10-05：编辑行持焦时数字被吃进该行）"
        );
        assert_eq!(
            StagePlan::for_action(
                crate::inject::question::AnswerAction::Advance,
                None,
                crate::inject::question::NavDirection::Prev,
                false,
                false,
                &q,
                "opencode",
                4,
            ),
            StagePlan::OpencodeAdvance {
                tabs: 3,
                direction: crate::inject::question::NavDirection::Prev,
            },
            "opencode 上一题 = tab×(总页数-1) 前向循环等效回退（2026-10-05 用户需求）"
        );
        assert_eq!(
            StagePlan::for_action(
                crate::inject::question::AnswerAction::Advance,
                None,
                crate::inject::question::NavDirection::Next,
                false,
                false,
                &q,
                "opencode",
                4,
            ),
            StagePlan::OpencodeAdvance {
                tabs: 1,
                direction: crate::inject::question::NavDirection::Next,
            },
            "opencode 下一题 = tab×1（前后读屏到达验证在 OpencodeAdvance 臂）"
        );
        assert_eq!(
            StagePlan::for_action(
                crate::inject::question::AnswerAction::Advance,
                None,
                crate::inject::question::NavDirection::Next,
                false,
                false,
                &q,
                "opencode",
                4,
            ),
            StagePlan::OpencodeAdvance {
                tabs: 1,
                direction: crate::inject::question::NavDirection::Next,
            },
            "opencode advance 走切题臂（前后读屏到达验证，2026-10-05 屏读标准补齐）"
        );
        assert_eq!(
            StagePlan::for_action(
                crate::inject::question::AnswerAction::Advance,
                None,
                crate::inject::question::NavDirection::Prev,
                false,
                false,
                &q,
                "kimi",
                4,
            ),
            StagePlan::KimiAdvance {
                direction: crate::inject::question::NavDirection::Prev,
            },
            "kimi 切题走 KimiAdvance 臂（2026-10-06，2.1.1 ←/→ 活体定案：← = 上一题/Review 返回修改）"
        );
    }

    /// **codex 自由作答路由锁**（2026-10-10 复活接线；0.162.1 四取样复验全通——
    /// 档案 `research/refs/phase2-消息注入/2026-10-10-codex-0162-notes链复验.md`）：
    /// `(FreeText, "codex")` 路由到**活编排** `CodexFreeText { overwrite }`（走位
    /// Other → tab 开 notes → 打字上屏核验 → enter——`run_codex_notes_stages` 按
    /// 0.162.1 语义修订；具名中止变体已随复活批删除）。dispatch 臂本体需
    /// RemoteState（难构造），按既有测试布局取最薄面：for_action 路由锁
    /// （overwrite 位透传——双 tab 覆盖序列在编排内，路由只负责把意图带到位）。
    /// 还原动作：把路由改回中止/通配臂 → 本用例先红。
    #[test]
    fn codex_free_text_routes_to_notes_stage_plan() {
        let q = crate::inject::question::parse_questions(
            r#"{"questions":[{"question":"q","multiSelect":false,"options":[{"label":"a"},{"label":"b"}]}]}"#,
        )
        .unwrap()
        .remove(0);
        assert_eq!(
            StagePlan::for_action(
                crate::inject::question::AnswerAction::FreeText,
                None,
                crate::inject::question::NavDirection::Next,
                false,
                false,
                &q,
                "codex",
                1,
            ),
            StagePlan::CodexFreeText { overwrite: false },
            "codex 自由作答路由到 notes 活编排（overwrite=false 透传）"
        );
        assert_eq!(
            StagePlan::for_action(
                crate::inject::question::AnswerAction::FreeText,
                None,
                crate::inject::question::NavDirection::Next,
                true,
                false,
                &q,
                "codex",
                1,
            ),
            StagePlan::CodexFreeText { overwrite: true },
            "overwrite=true 透传（双 tab 清+退→重开的覆盖序列在编排内）"
        );
    }

    /// **codex select/advance 回执形状锁**（2026-10-09 dispatch 接线，设计 §3.7）：
    /// `CodexQuestionSnapshot` 的 serde 序列化键必须是 **camelCase**
    /// （questionIdx/questionTotal/unanswered/isLast/heading/options/focused——
    /// 前端消费契约；`CodexSelectDone`/`CodexAdvanceDone` 的 wire 臂直接把
    /// `serde_json::to_value(快照)` 塞进 `screen` 字段，键名漂移 = 前端字段全灭）。
    /// 还原动作：struct 丢 `#[serde(rename_all = "camelCase")]` → 本用例先红。
    /// 附带 for_action 路由锁：codex Select/Advance 必须分派到阶段机臂（不落
    /// SingleKey 通配——那里只有盲发单键，屏读闭环会整体旁路）。
    #[test]
    fn codex_select_receipt_shape() {
        // 快照形状：全字段在场 + camelCase + focused=None 序列化为 null（前端
        // 按可空处理——「读不到焦点不猜」的 wire 形态）
        let snap = crate::inject::question_screen_oc::CodexQuestionSnapshot {
            question_idx: 0,
            question_total: 3,
            unanswered: 2,
            is_last: false,
            heading: "选择部署方式".to_string(),
            options: vec!["Docker".to_string(), "裸机".to_string()],
            focused: None,
        };
        let v = serde_json::to_value(&snap).unwrap();
        let keys: Vec<&str> = v
            .as_object()
            .expect("快照序列化必须是对象")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            vec![
                "questionIdx",
                "questionTotal",
                "unanswered",
                "isLast",
                "heading",
                "options",
                "focused"
            ],
            "快照键必须是 camelCase（前端消费契约）：{keys:?}"
        );
        assert_eq!(v["questionIdx"], serde_json::json!(0));
        assert_eq!(v["questionTotal"], serde_json::json!(3));
        assert_eq!(v["unanswered"], serde_json::json!(2));
        assert_eq!(v["isLast"], serde_json::json!(false));
        assert_eq!(v["focused"], serde_json::json!(null));
        // focused 在场 → 0 起下标（非屏上 1 起编号）
        let snap2 = crate::inject::question_screen_oc::CodexQuestionSnapshot {
            question_idx: 1,
            question_total: 3,
            unanswered: 0,
            is_last: true,
            heading: "h".to_string(),
            options: vec!["a".to_string()],
            focused: Some(0),
        };
        let v2 = serde_json::to_value(&snap2).unwrap();
        assert_eq!(v2["focused"], serde_json::json!(0));
        assert_eq!(v2["isLast"], serde_json::json!(true));
        assert_eq!(v2["questionIdx"], serde_json::json!(1));

        // for_action 路由锁：codex 单选 select / 切题都走阶段机臂
        let q = crate::inject::question::parse_questions(
            r#"{"questions":[{"question":"q","multiSelect":false,"options":[{"label":"a"},{"label":"b"}]}]}"#,
        )
        .unwrap()
        .remove(0);
        assert_eq!(
            StagePlan::for_action(
                crate::inject::question::AnswerAction::Select,
                Some(1),
                crate::inject::question::NavDirection::Next,
                false,
                false,
                &q,
                "codex",
                3,
            ),
            StagePlan::CodexSelect { index: 1 },
            "codex 单选 select 走 CodexSelect 阶段机（数字=选中+推进原子，2026-10-09 底料定案）"
        );
        assert_eq!(
            StagePlan::for_action(
                crate::inject::question::AnswerAction::Advance,
                None,
                crate::inject::question::NavDirection::Next,
                false,
                false,
                &q,
                "codex",
                3,
            ),
            StagePlan::CodexAdvance {
                direction: crate::inject::question::NavDirection::Next
            },
            "codex 切题走 CodexAdvance 臂（h/l 环形，箭头族无效——2026-10-09 底料定案）"
        );
    }

    // ==== 批次戊 E2①（评审修复）：DigitFirstWithVerify 执行流三例 ====

    /// 选项表夹具（3 项、高亮在第 1 项——claude 计划批准框形态）
    fn three_options_highlight_first() -> Vec<crate::inject::dialog::DialogOption> {
        vec![
            crate::inject::dialog::DialogOption {
                number: 1,
                label: "Yes, and use auto mode".into(),
                highlighted: true,
            },
            crate::inject::dialog::DialogOption {
                number: 2,
                label: "Yes, manually approve edits".into(),
                highlighted: false,
            },
            crate::inject::dialog::DialogOption {
                number: 3,
                label: "Tell Claude what to change".into(),
                highlighted: false,
            },
        ]
    }

    /// **① 数字成功**：首拍屏读即「对话框消失」（probe → None）→ `Confirmed`、
    /// **零回退键**（数字已生效，不再发任何键）。
    #[test]
    fn e2_digit_verify_confirmed_when_dialog_gone() {
        let sent: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = sent.clone();
        let (outcome, send_err) = verify_digit_then_fallback(
            3,
            || None, // 对话框已消失
            |k: &str| {
                captured
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(k.to_string());
                Ok(())
            },
            || {},
            || {},
            3,
        );
        assert_eq!(
            outcome,
            DigitVerifyOutcome::Confirmed,
            "对话框消失 = 数字生效"
        );
        assert_eq!(send_err, None);
        assert!(
            sent.lock().unwrap_or_else(|e| e.into_inner()).is_empty(),
            "数字已生效 → 零回退键"
        );
    }

    /// **② 数字无效转导航**：窗内对话框恒在场（probe 恒 Some）→ `FellBack`，回退键序
    /// = 从**最后一份选项表**算循环步进（高亮在 1、目标 3 → ↓×2+Enter）。
    /// 还原动作（变异）：内核删掉回退段（窗尽直接返回 Confirmed）→ 本测试先红。
    #[test]
    fn e2_digit_verify_falls_back_to_navigation_when_still_present() {
        let sent: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = sent.clone();
        let (outcome, send_err) = verify_digit_then_fallback(
            3,
            || Some(three_options_highlight_first()), // 恒在场（渲染假阴性形态）
            |k: &str| {
                captured
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(k.to_string());
                Ok(())
            },
            || {},
            || {},
            2,
        );
        assert_eq!(send_err, None);
        match outcome {
            DigitVerifyOutcome::FellBack { keys } => assert_eq!(
                keys,
                vec!["down", "down", "enter"],
                "回退键序 = 循环步进（高亮 1 → 目标 3）"
            ),
            other => panic!("窗尽仍在场必须转导航回退：{other:?}"),
        }
        assert_eq!(
            sent.lock().unwrap_or_else(|e| e.into_inner()).as_slice(),
            ["down", "down", "enter"],
            "回退键真实发出（经 send_key 闭包）"
        );
    }

    /// **②-b 计划框导航档的验证**（2026-10-04）：主键 = 导航（已发出）→ 验证窗内
    /// 对话框仍在场 → **数字回退**（CL-3：数字在计划框直接选中）——回退键 = 单个数字，
    /// 不再依赖高亮（导航构造时已消费过一次高亮位）。
    #[test]
    fn e2_plan_nav_verify_falls_back_to_digit_when_still_present() {
        let sent: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = sent.clone();
        let (outcome, send_err) = verify_primary_then_fallback(
            || Some(three_options_highlight_first()), // 恒在场
            |k: &str| {
                captured
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(k.to_string());
                Ok(())
            },
            || {},
            || {},
            2,
            // 计划框导航档的回退 = 单个数字（导航已发 2 → 回退 '2'……本例目标 3）
            move |_opts| Ok(vec!["3".to_string()]),
        );
        assert_eq!(send_err, None);
        match outcome {
            DigitVerifyOutcome::FellBack { keys } => {
                assert_eq!(keys, vec!["3"], "回退键序 = 单个数字")
            }
            other => panic!("窗尽仍在场必须转数字回退：{other:?}"),
        }
        assert_eq!(
            sent.lock().unwrap_or_else(|e| e.into_inner()).as_slice(),
            ["3"],
            "回退数字真实发出"
        );
    }

    /// **②-c 计划框导航档验证：对话框消失 = 生效**（零回退键）。
    #[test]
    fn e2_plan_nav_verify_confirmed_when_dialog_gone() {
        let sent: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = sent.clone();
        let (outcome, send_err) = verify_primary_then_fallback(
            || None, // 对话框已消失
            |k: &str| {
                captured
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(k.to_string());
                Ok(())
            },
            || {},
            || {},
            3,
            move |_opts| Ok(vec!["3".to_string()]),
        );
        assert_eq!(outcome, DigitVerifyOutcome::Confirmed);
        assert_eq!(send_err, None);
        assert!(sent.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
    }

    /// **③ 未渲染不注入**：渲染等待窗内 probe 恒 `None`（选项簇未画出）→ 返回
    /// `None` → 端点 `no_mapping` 409 → **零注入**（数字档的假阴性防线——注入早于
    /// 渲染正是丁复审「数字无效 ×5」的根因）；中途画出的（None→Some）→ 命中即返回。
    #[test]
    fn e2_render_wait_never_injects_before_rendered() {
        let calls = std::cell::Cell::new(0u32);
        // 窗内恒未渲染 → None（不注入）
        let got = read_dialog_options_render_wait_with(
            || {
                calls.set(calls.get() + 1);
                None
            },
            2,
        );
        assert_eq!(got, None, "窗尽未渲染 → None（端点据此拒绝注入）");
        assert_eq!(calls.get(), 2, "读满窗（每拍都探测）");
        // 中途渲染（第 2 拍画出）→ 命中即停（D20(a)）
        let calls2 = std::cell::Cell::new(0u32);
        let got2 = read_dialog_options_render_wait_with(
            || {
                calls2.set(calls2.get() + 1);
                if calls2.get() >= 2 {
                    Some(three_options_highlight_first())
                } else {
                    None
                }
            },
            5,
        );
        assert_eq!(got2.map(|o| o.len()), Some(3), "渲染出现即命中");
        assert_eq!(calls2.get(), 2, "命中即停（不多读）");
    }

    /// 纯核夹具：消息构造（kind 是唯一参与判据的字段）
    fn msg(kind: &str) -> SessionMessage {
        SessionMessage {
            seq: 0,
            role: if kind == "user" { "user" } else { "assistant" }.to_string(),
            kind: kind.to_string(),
            content: "x".to_string(),
            ts: None,
            tool_name: None,
            tool_args: None,
            collapsed: false,
            media: Vec::new(),
            blocks: Vec::new(),
        }
    }

    fn kinds(msgs: &[&str]) -> Vec<SessionMessage> {
        msgs.iter().map(|k| msg(k)).collect()
    }

    // ==== 丁T2：计划待确认预期态（`plan_pending_tail_index`，无新存储）====

    /// 实机形态（codex 17:19 rollout）：user → assistant → plan（尾部）→ 预期态在场。
    /// 判据 = 返回**最后一条计划类消息的下标**（供审批端点确认「审的是最新那份计划」）。
    #[test]
    fn plan_pending_detected_on_tail_plan() {
        assert_eq!(
            plan_pending_tail_index(&kinds(&["user", "assistant", "plan"])),
            Some(2)
        );
        // plan-file 同为计划类（kimi 的「Write this file?」变体只有文件卡——R1-3 实测）
        assert_eq!(
            plan_pending_tail_index(&kinds(&["user", "plan-file"])),
            Some(1)
        );
        // 混合：取**最近**一条（正文卡与文件卡并存时，后出的是文件卡——kimi 双卡顺序）
        assert_eq!(
            plan_pending_tail_index(&kinds(&["plan", "plan-file"])),
            Some(1)
        );
    }

    /// 预期态的三类清除信号（任务书「下一个用户消息注入或检查未命中时清除」的
    /// 前半——「检查未命中」由端点侧表达为「屏读拿不到选项」的降级，不在这里）：
    /// - 用户消息（注入 `Implement the plan.` 即清除，实机 17:19 line 149）；
    /// - 工具事件（kimi 批准后 wire 立即落 ExitPlanMode 的 tool.call/result——
    ///   用户消息要等下一轮，没有这条判据 kimi 的卡会在批准后挂死）。
    #[test]
    fn plan_pending_cleared_by_user_or_tool_activity() {
        for tail in [
            vec!["plan", "user"],
            vec!["plan", "tool-call"],
            vec!["plan", "tool-result"],
            vec!["plan", "assistant", "user"],
            vec!["plan-file", "tool-call"],
            // 工具事件之后再出计划 → 新的预期态（取最近的计划）
            vec!["plan", "tool-result", "plan"],
        ] {
            let msgs = kinds(&tail);
            let expect = if tail.last() == Some(&"plan") {
                Some(2)
            } else {
                None
            };
            assert_eq!(
                plan_pending_tail_index(&msgs),
                expect,
                "尾序 {tail:?} 的预期态判定"
            );
        }
    }

    /// 无计划消息 / 空页 → None（零误报：普通会话不得凭空出「计划待确认」条）
    #[test]
    fn plan_pending_absent_without_plan_message() {
        assert_eq!(plan_pending_tail_index(&[]), None);
        assert_eq!(
            plan_pending_tail_index(&kinds(&["user", "assistant", "thinking", "tool-call"])),
            None
        );
        // thinking / assistant 之后的计划**不**清除预期态（模型输出不消费提案）
        assert_eq!(
            plan_pending_tail_index(&kinds(&["plan", "thinking", "assistant"])),
            Some(0)
        );
    }

    /// 丁T2 复评 F3-5：**两档判据的差异面**（宽松档供审批门/计划聚合，严档供问答压制）。
    /// 唯一差别 = 计划类消息的认定面：严档不认孤立的 `plan-file`。
    #[test]
    fn strict_plan_pending_excludes_isolated_plan_file_only() {
        // 孤立文件卡：宽松档**认**（审批侧需要——kimi 的 Write this file? 变体只有文件卡），
        // 严档**不认**（问答侧不能因「工具结果提了个计划文件路径」压掉可作答的卡）
        let isolated = kinds(&["user", "plan-file"]);
        assert_eq!(
            plan_pending_tail_index(&isolated),
            Some(1),
            "宽松档认文件卡"
        );
        assert_eq!(
            plan_pending_strict_tail_index(&isolated),
            None,
            "严档不认孤立文件卡（F3-5）"
        );

        // 正文卡在场 → 两档在**在场性**上一致（kimi 的 plan_review **必然**带 display.plan
        // 内联全文，故正文卡必在场）。**只比在场性、不比下标**：两档的下标分别指向
        // 「最后一条计划类消息」与「最后一条正文卡」，而消费方都只用 `is_some()`
        // （下标仅作日志定位，无行为依赖——`plan_from_page` 自己另取）。
        for tail in [
            vec!["user", "plan"],
            vec!["user", "plan", "plan-file"],
            vec!["plan"],
        ] {
            let msgs = kinds(&tail);
            assert_eq!(
                plan_pending_tail_index(&msgs).is_some(),
                plan_pending_strict_tail_index(&msgs).is_some(),
                "正文卡形态两档必须同判（在场性）：{tail:?}"
            );
            assert!(plan_pending_strict_tail_index(&msgs).is_some());
        }

        // 清除信号面两档也一致（其后有 user/tool 事件 → 都 None）
        for tail in [
            vec!["plan", "user"],
            vec!["plan", "tool-result"],
            vec!["plan-file", "tool-call"],
        ] {
            let msgs = kinds(&tail);
            assert_eq!(plan_pending_tail_index(&msgs), None, "{tail:?}");
            assert_eq!(plan_pending_strict_tail_index(&msgs), None, "{tail:?}");
        }
    }

    /// 丁T2 复评 F3-3：**读页条件与判据套用条件解耦**的表征锁——`approve_plan_family`
    /// 必须覆盖 claude（T8 聚合的消费方），`plan_dialog_family` 必须**不**覆盖 claude
    /// （它的审批门走既有 waiting 路径）。两族的成员差异是刻意的，勿合并。
    #[test]
    fn approve_plan_family_and_dialog_family_are_distinct() {
        assert!(
            approve_plan_family("claude"),
            "claude 是 T8 聚合的消费方（F3-3 回归修复）"
        );
        assert!(approve_plan_family("codex"));
        assert!(!approve_plan_family("kimi"), "kimi 审批卡不带正文（F3-4）");
        assert!(!approve_plan_family("opencode"));

        assert!(
            !plan_dialog_family("claude"),
            "claude 的门不放宽（走既有 waiting/标记路径——T1 裁决）"
        );
        assert!(plan_dialog_family("codex"));
        assert!(plan_dialog_family("kimi"));
    }

    // ==== 丁T2 复审 N1：计划预期态下 POST 的输入面判据 ====

    /// N1 纯核：`plan_pending` 为真**只接受** `dialog:<n>`；非预期态恒接受（零回归）。
    ///
    /// 这条锁对应「GET 不下发 → POST 不接受」的对称契约（GET/POST 的两种拒绝在端点上
    /// 都收敛成 `no_mapping`，状态码分不开，故用纯函数把不变式钉住）。
    #[test]
    fn plan_pending_post_accepts_dialog_options_only() {
        // 预期态：只放行屏读选项
        assert!(plan_pending_accepts_option_id(true, "dialog:1"));
        assert!(plan_pending_accepts_option_id(true, "dialog:9"));
        for mapped in ["approve", "reject", "allow", "y", ""] {
            assert!(
                !plan_pending_accepts_option_id(true, mapped),
                "预期态必须拒绝映射表 id（含空串/自定义 id）：{mapped}"
            );
        }
        // **形态判据要严**（防变体绕过）：只有 `dialog:<可解析 u32>` 才放行
        // （`dialog:0` 形态合法但编号不在屏读表内 → 端点现场重解析仍拒——本函数是
        // 必要条件而非充分条件，见其文档）
        assert!(plan_pending_accepts_option_id(true, "dialog:0"));
        for sneaky in [
            "dialog",
            "dialogx:1",
            "xdiialog:1",
            " dialog:1",
            "dialog:",
            "dialog:abc",
            "dialog:1.5",
            "dialog:-1",
        ] {
            assert!(
                !plan_pending_accepts_option_id(true, sneaky),
                "只有形态良好的 `dialog:<n>` 才放行：{sneaky}"
            );
        }
        // 非预期态：既有路径零回归（Waiting/标记态的映射键照常接受）
        for mapped in ["approve", "reject", "dialog:1", "", "anything"] {
            assert!(
                plan_pending_accepts_option_id(false, mapped),
                "非预期态不得改变输入面（零回归）：{mapped}"
            );
        }
    }

    // ==== 丁T2 复审 N2：计划待确认判据的**跨语言共享夹具** ====

    /// N2 真锁：读 `tests/fixtures/plan_pending_cases.json`（与前端 vitest 共用的**唯一
    /// 事实源**）逐例驱动本节判据，断言与共享表里的期望一致。
    ///
    /// **为什么这是「真锁」而不是「人工镜像」**：两侧测试都从**同一个文件**取夹具与期望
    /// ——判据行为变化时，若只改一侧实现而不更新本文件，该侧必红（另一侧仍绿，但漂移
    /// 一定被抓，且抓它的期望来自共享表而非各自硬编码）。这是跨语言可达的最强约束形态。
    ///
    /// 读文件失败的处置：**panic 带明确信息**（不静默跳过）——先例见
    /// `services::pet::error::tests::rpc_codes_have_i18n_keys` 读 `../src/i18n/locales/zh.json`。
    ///
    /// 覆盖：宽松档（审批门/计划聚合）与严档（问答压制，F3-5）。共享表的用例设计为
    /// **两档同判**（不含「孤立 plan-file」——那是两档唯一的分叉点，由
    /// `strict_plan_pending_excludes_isolated_plan_file_only` 专门覆盖），
    /// 故本用例对两个函数都断言同一期望。
    #[test]
    fn plan_pending_cross_language_fixture_cases() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/plan_pending_cases.json");
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
            panic!(
                "无法读取跨语言共享夹具（{}）: {e}——本判据的一致性测试要求该文件存在",
                path.display()
            )
        });
        let root: serde_json::Value = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("plan_pending_cases.json 不是合法 JSON: {e}"));
        let cases = root
            .get("cases")
            .and_then(|c| c.as_array())
            .unwrap_or_else(|| panic!("共享夹具缺少 cases 数组"));

        let mut checked_true = 0usize;
        let mut checked_false = 0usize;
        let mut checked_lenient_only = 0usize;
        for case in cases {
            let note = case.get("note").and_then(|n| n.as_str()).unwrap_or("");
            let kinds: Vec<&str> = case
                .get("kinds")
                .and_then(|k| k.as_array())
                .unwrap_or_else(|| panic!("用例缺 kinds（{note}）"))
                .iter()
                .map(|k| k.as_str().unwrap_or_default())
                .collect();
            let expect = case
                .get("pending")
                .and_then(|p| p.as_bool())
                .unwrap_or_else(|| panic!("用例缺 pending 布尔（{note}）"));
            // `lenient_only`：该用例只在**宽松档**成立（两档唯一的分叉点 = 孤立 plan-file，
            // 见 `plan_pending_strict_tail_index` 文档）——两侧都按本字段分别断言两档
            let lenient_only = case
                .get("lenient_only")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let msgs: Vec<SessionMessage> = kinds.iter().map(|k| msg(k)).collect();
            assert_eq!(
                plan_pending_tail_index(&msgs).is_some(),
                expect,
                "宽松档与共享夹具不符（kinds={kinds:?}；{note}）"
            );
            assert_eq!(
                plan_pending_strict_tail_index(&msgs).is_some(),
                expect && !lenient_only,
                "严档与共享夹具不符（kinds={kinds:?}；lenient_only={lenient_only}；{note}）"
            );
            if expect {
                checked_true += 1;
            } else {
                checked_false += 1;
            }
            if lenient_only {
                assert!(expect, "lenient_only 只能标在宽松档为真的用例上（{note}）");
                checked_lenient_only += 1;
            }
        }
        // 用例集自检：两类都非空 + 分叉面有覆盖（防「夹具被删空后测试恒绿」的退化）
        assert!(
            checked_true > 0 && checked_false > 0,
            "共享夹具必须同时含在场与不在场用例（实得 true={checked_true} false={checked_false}）"
        );
        assert_eq!(
            checked_lenient_only, 1,
            "两档分叉面（孤立 plan-file）必须恰有一例（防分叉逻辑被静默删掉）"
        );

        // 工具族收窄：非计划族一律不参与（两侧同名单；claude 2026-10-04 起有专属
        // 补位路径 claude_plan_pending，已出列本名单）
        let tools = root
            .get("non_plan_tools")
            .and_then(|t| t.as_array())
            .unwrap_or_else(|| panic!("共享夹具缺少 non_plan_tools"));
        for t in tools {
            let t = t.as_str().unwrap_or_default();
            assert!(
                !plan_dialog_family(t),
                "共享夹具的 non_plan_tools 含计划对话框族成员：{t}"
            );
        }
    }

    // ==== 丁T2：审批卡计划聚合的「同一事件正文优先」 ====

    /// 计划聚合夹具（content 即 kind 语义的可辨串）
    fn plan_pair(kinds: &[&str]) -> Vec<SessionMessage> {
        kinds
            .iter()
            .map(|k| {
                let mut m = msg(k);
                m.content = match *k {
                    "plan" => "# markdown 正文",
                    "plan-file" => "C:/u/plans/p.md",
                    _ => "x",
                }
                .to_string();
                m
            })
            .collect()
    }

    /// 丁T2：kimi 的一条 `interaction.request(plan_review)` 同产正文卡与文件卡
    /// （`content::kimi_plan_cards` 固定顺序：正文在前、文件卡在后）——聚合必须取
    /// **正文**（markdown 比路径更完整），不得因文件卡更靠后而降级成路径提示。
    #[test]
    fn plan_from_page_prefers_body_adjacent_to_file_card() {
        // kimi 形态：tool-result(...plan-file) → [plan, plan-file]（同事件两半）
        let b = plan_from_page(&plan_pair(&["user", "plan", "plan-file"])).unwrap();
        assert_eq!(b.content, "# markdown 正文");
        assert!(!b.is_file, "同事件的正文优先（不降级为路径）");

        // 只有文件卡（kimi 的 T7 引用形态 / display.plan 缺失）→ 仍给路径
        let b = plan_from_page(&plan_pair(&["user", "plan-file"])).unwrap();
        assert_eq!(b.content, "C:/u/plans/p.md");
        assert!(b.is_file);

        // 只有正文卡（claude/codex）→ 给 markdown
        let b = plan_from_page(&plan_pair(&["user", "plan"])).unwrap();
        assert_eq!(b.content, "# markdown 正文");
        assert!(!b.is_file);
    }

    /// **错配反锁**：紧邻性判据防「上一版正文 + 这一版文件卡」被错凑成一对——
    /// 中间隔着别类消息（不是同一事件的两半）时，文件卡照旧给路径。
    #[test]
    fn plan_from_page_does_not_pair_distant_body_with_file_card() {
        let b = plan_from_page(&plan_pair(&["plan", "tool-result", "plan-file"])).unwrap();
        assert_eq!(
            b.content, "C:/u/plans/p.md",
            "正文与文件卡不紧邻（中间隔了别类消息）→ 不配对，取最新一条（文件卡）"
        );
        assert!(b.is_file);

        // 无计划类消息 → None（零误报）
        assert!(plan_from_page(&plan_pair(&["user", "assistant", "tool-call"])).is_none());
        assert!(plan_from_page(&[]).is_none());
    }

    /// 计划对话框族收窄（codex/kimi）——放宽审批门**只对这两家**（改 claude 的门
    /// 等于改既有行为，超出本批范围；opencode 无独立计划机制）
    #[test]
    fn plan_dialog_family_is_codex_and_kimi_only() {
        assert!(plan_dialog_family("codex"));
        assert!(plan_dialog_family("kimi"));
        for other in [
            "claude",
            "opencode",
            "zcode",
            "dsh",
            "workbuddy",
            "openclaw",
            "",
        ] {
            assert!(
                !plan_dialog_family(other),
                "{other} 不属计划对话框族（门不放宽——既有行为零改动）"
            );
        }
    }

    // ===== 丁T3 裁2：斜杠命令审计 action 选择的纯核锁 =====

    /// `audit_action_for` 表驱动（裁2 的判据与注入形态单点同源）：
    /// `/` 开头 → slash；其余 → 传入的基准动作。
    #[test]
    fn audit_action_for_routes_slash_only_for_slash_commands() {
        for (text, base, want) in [
            ("/permissions", "send", "slash"),
            ("/plan", "queue", "slash"),
            ("\x1b/permissions", "send", "slash"),
            ("/", "queue", "slash"),
            ("普通消息", "send", "send"),
            ("普通消息", "queue", "queue"),
            ("价格 /permissions 是多少", "queue", "queue"),
            (" /permissions", "send", "send"),
        ] {
            assert_eq!(
                audit_action_for(text, base),
                want,
                "判据格：{text:?}（基准 {base}）"
            );
        }
    }

    // ==== 丁T4 复评 I2：回执文案的「屏读推算」限定 ====

    /// **两段式（Menu）的「无法判定」必须带「本次为屏读推算、未回读确认」**（裁5 的
    /// 「不假装」要覆盖「可能切错档」这一态，不只是「不知道切没切」）。
    ///
    /// 还原动作：把 `mode_verify_receipt` 的 `mode_shot_from_screen` 参数去掉（或恒传
    /// false）→ 本测试先红（hint 里缺那句限定）。
    #[test]
    fn two_stage_receipt_carries_screen_inference_caveat() {
        use crate::inject::mode::{MamMode, ModeGroupId, ModeVerify};
        let group = ModeGroupId::Permission;
        // 两段式 × 无法判定（权限组无回读源 → 实机常态）
        let (verified, hint) =
            mode_verify_receipt(ModeVerify::Unverifiable, group, "完全信任", true);
        assert!(!verified, "无回读源 → 不得声称已确认");
        let h = hint.as_str().unwrap();
        assert!(
            h.contains("屏读推算"),
            "两段式必须说明档位是推算来的（可能切错档）：{h}"
        );
        assert!(h.contains("未回读确认"), "并说明未回读：{h}");
        assert!(h.contains("请人工核对终端"), "仍要给核对指引：{h}");
        // 单段（Key/Text）× 无法判定：**不带**该限定（目标档由命令直接决定，
        // 不存在「定位误判」这条额外风险源）——成对锁，防有人把限定一律加上去
        let (_, hint_single) =
            mode_verify_receipt(ModeVerify::Unverifiable, group, "完全信任", false);
        let hs = hint_single.as_str().unwrap();
        assert!(
            !hs.contains("屏读推算"),
            "单段注入没有定位误判风险 → 不加该限定：{hs}"
        );
        // 两段式 × 不符：同样带限定（此时「预期」本身就是推算值）
        let (verified, hint) = mode_verify_receipt(
            ModeVerify::Mismatch {
                expected: MamMode::Bypass,
                observed: MamMode::ReadOnly,
            },
            group,
            "完全信任",
            true,
        );
        assert!(!verified);
        let h = hint.as_str().unwrap();
        assert!(
            h.contains("预期「完全信任」") && h.contains("实际「只读」"),
            "{h}"
        );
        assert!(h.contains("屏读推算"), "不符态也要说明预期是推算的：{h}");
        // 命中：无 hint（前端显示「已切换」）——两段式**永远走不到这一态**（无回读源），
        // 但判据本身要保持三态齐全
        let (verified, hint) = mode_verify_receipt(ModeVerify::Confirmed, group, "完全信任", true);
        assert!(verified);
        assert!(hint.is_null());
    }

    // ==== 丁T4 收尾：成功回执核验 → 回执合成的三条判据（`receipt_and_verdict`）====

    /// **工具自证 = 一票通过**（比档位回读更强的一手证据）：见到
    /// `• Permissions updated to <目标档>` → `verified=true`、无 hint——**即便档位回读
    /// 那一路判了「无法判定」**（权限组无回读源，实机常态）。
    ///
    /// 还原动作：把 `receipt_and_verdict` 的 `Some(true)` 分支改成 `(verified, hint)`
    /// （即让回读覆盖回执）→ 本测试先红（verified 会是 false）。
    #[test]
    fn menu_receipt_seen_wins_over_readback_unverifiable() {
        // 实机形态：权限组无底栏回读 → verdict=Unverifiable → hint 是「请人工核对」
        let (rb_verified, rb_hint) = mode_verify_receipt(
            crate::inject::mode::ModeVerify::Unverifiable,
            crate::inject::mode::ModeGroupId::Permission,
            "完全信任",
            true,
        );
        assert!(!rb_verified, "无回读源时档位回读这一路本就是 false");
        let (verified, hint) = receipt_and_verdict(Some(true), rb_verified, rb_hint, "完全信任");
        assert!(
            verified,
            "见到工具自己的成功回执 → 一票通过（工具宣布切换完成，强于「屏上现在写着什么」）"
        );
        assert!(hint.is_null(), "命中时无 hint（前端显示「已切换」）");
    }

    /// **未见回执 → verified=false + 「请人工核对」**，但**不是失败**（`status` 仍
    /// `key_sent`，编排本身已成功走完）；且**保留档位回读那一路的说法**（两路证据各说
    /// 各的，不是二选一）。
    ///
    /// 还原动作：把 `Some(false)` 分支改成 `(verified, hint)` → 第一条断言先红
    /// （档位回读命中时 verified 会是 true，等于把「可能切到但没收到确认」说成成功）。
    #[test]
    fn menu_receipt_absent_reports_unverified_but_keeps_readback_note() {
        // ① 档位回读命中（有回读源时才会发生）——但回执未见 → 仍不得声称成功
        let (verified, hint) =
            receipt_and_verdict(Some(false), true, serde_json::Value::Null, "只读");
        assert!(
            !verified,
            "未见工具回执 → 不把「屏上此刻写着目标档」说成「切换已完成」（裁5）"
        );
        let h = hint.as_str().unwrap();
        assert!(h.contains("未在屏上见到该工具的成功回执"), "{h}");
        assert!(h.contains("请人工核对终端"), "要给核对指引：{h}");
        assert!(h.contains("只读"), "点名目标档（用户知道该核对什么）：{h}");
        // ② 档位回读那一路有话说（不符态）→ 两句话都在（不是把回读的话丢掉）
        let (_, rb_hint) = mode_verify_receipt(
            crate::inject::mode::ModeVerify::Mismatch {
                expected: crate::inject::mode::MamMode::Bypass,
                observed: crate::inject::mode::MamMode::ReadOnly,
            },
            crate::inject::mode::ModeGroupId::Permission,
            "完全信任",
            true,
        );
        let (verified, hint) = receipt_and_verdict(Some(false), false, rb_hint, "完全信任");
        assert!(!verified);
        let h = hint.as_str().unwrap();
        assert!(
            h.contains("预期「完全信任」") && h.contains("实际「只读」"),
            "回读的话保留：{h}"
        );
        assert!(
            h.contains("未在屏上见到该工具的成功回执"),
            "回执的话也保留：{h}"
        );
        // ③ 无法核验（非 Windows 无屏读）→ 原样透传档位回读的结论
        let (verified, hint) = receipt_and_verdict(None, true, serde_json::Value::Null, "只读");
        assert!(verified, "无屏读时回执核验不参与，交给档位回读");
        assert!(hint.is_null());
    }

    /// **`stage_from_abort` 段名表锁**（2026-09-26 评审：切勾身份核验的中止文案含
    /// 「手动切题」，被切题臂先收 → 切勾失败误标 `advance`）。逐条抄自三个阶段机的
    /// 实际中止文案（`run_toggle_stages` / `run_advance_stages` / `run_submit_stages`）——
    /// 文案改词时本表先红，逼着同步这里（关键词耦合的显式代价，取代隐式漂移）。
    /// 还原动作（变异）：删掉「手机卡片不一致」前置臂 → 第 1 行先红。
    #[test]
    fn stage_from_abort_maps_each_orchestrator_literal() {
        let cases: &[(&str, &str)] = &[
            // 【码前缀统一入口回归锁（评审 C2）】生产真串带 INJECT_SCREEN_ABORT 码
            // （question.rs 1466/1577/1582/1917 四处）——strip 后必须仍命中原段名臂，
            // 不得落到「理论上不可达」的 submit-row 兜底。用手抄码前缀锁形态。
            (
                "INJECT_SCREEN_ABORT: codex 备注：读不到屏幕——已中止，未发任何键；请人工核对终端",
                QUESTION_STAGE_FREE_ROW,
            ),
            (
                "INJECT_SCREEN_ABORT: codex：读不到屏——已中止，未发任何键；请人工核对终端",
                "select",
            ),
            (
                "INJECT_DELIVERY_FAIL: 走位键 down 投递失败（注入通道拒绝）",
                QUESTION_STAGE_SUBMIT_ROW,
            ),
            // 切勾（toggle）——含身份核验（文案带「切题」但在描述用户行为，不是切题段）
            (
                "屏幕上的题目与手机卡片不一致（可能已在终端手动切题）——已中止，未发任何键；请在终端回到当前题目后重试",
                QUESTION_STAGE_TOGGLE,
            ),
            (
                "INJECT_SCREEN_ABORT: 读不到问答屏（屏读窗尽或不可用）——已中止，未发任何键；请人工核对终端",
                QUESTION_STAGE_TOGGLE,
            ),
            (
                "已发 3 个方向键仍未把焦点移到目标选项行（上限 7）——已中止，未发空格；请人工核对终端",
                QUESTION_STAGE_TOGGLE,
            ),
            (
                "按一次 down 后焦点位移了 -1 行（应沿目标方向恰 1 行）——屏幕行序与预期不一致，已中止（未发空格）",
                QUESTION_STAGE_TOGGLE,
            ),
            (
                "空格已发出但屏读未见到勾选态翻转——该版本可能不消费此空格形态；已中止（无后续键）。请到终端确认后重试",
                QUESTION_STAGE_TOGGLE,
            ),
            // 切题（advance）——「切题前读不到问答屏」同时含「问答屏」（切勾臂词）与
            // 「切题」（切题臂词）：切题臂在前是**有意的段归属**（切题编排的中止归切题段）
            (
                "INJECT_SCREEN_ABORT: 切题前读不到问答屏（屏读窗尽或不可用）——已中止，未发任何键；请人工核对终端",
                QUESTION_STAGE_ADVANCE,
            ),
            (
                "切题后既未进入下一题页、也未出现 Review 确认屏——已中止（无后续键）。请到终端确认当前状态",
                QUESTION_STAGE_ADVANCE,
            ),
            (
                "切题失败：屏上既无推进行也解析不出题屏（形态不符）——已中止，未发任何键；请人工核对终端",
                QUESTION_STAGE_ADVANCE,
            ),
            (
                "切题：屏上解析不到唯一焦点行（❯ 标记缺失或多行）——不猜起点，已中止，未发任何键",
                QUESTION_STAGE_ADVANCE,
            ),
            // 2026-10-02 ←/→ 双向导航（走位+回车路径退役，其文案随之删除）
            (
                "INJECT_SCREEN_ABORT: 切题：←/→ 后读不到屏幕——无法确认是否切题；请人工核对终端",
                QUESTION_STAGE_ADVANCE,
            ),
            (
                "INJECT_SCREEN_ABORT: 切题：↑ 后读不到屏幕——已中止，未发 ←/→；请人工核对终端",
                QUESTION_STAGE_ADVANCE,
            ),
            (
                "切题：↑ 未把焦点移回选项行（两行例外形态与取证不符）——已中止，未发 ←/→；请人工核对终端",
                QUESTION_STAGE_ADVANCE,
            ),
            (
                "切题：← 未切换题目（可能已是第一题或按键被吞）——已中止（无后续键）。请到终端核对当前题目",
                QUESTION_STAGE_ADVANCE,
            ),
            (
                "切题：← 未从确认屏退回题目（按键可能被吞）——已中止（无后续键）。请到终端核对当前题目",
                QUESTION_STAGE_ADVANCE,
            ),
            (
                "切题：← 后读不到屏幕——无法确认是否退回；请人工核对终端",
                QUESTION_STAGE_ADVANCE,
            ),
            (
                "切题前屏读正常但无可行动形态（无推进行、非题屏、非 Review）——已中止，未发任何键；请人工核对终端。屏面摘要：题屏 ⏎ 摘要",
                QUESTION_STAGE_ADVANCE,
            ),
            (
                "屏读正常但解析不出问答选项块（屏面形态与已知题屏不符）——已中止，未发任何键；请人工核对终端。屏面摘要：题屏 ⏎ 摘要",
                QUESTION_STAGE_TOGGLE,
            ),
            (
                "目标选项行没有勾选框（屏是单选形态？）——toggle 仅用于多选题，已中止，未发空格",
                QUESTION_STAGE_TOGGLE,
            ),
            // 提交（submit-row / review）——「推进行」目标区分于切勾的「目标选项行」
            (
                "已发 3 个方向键仍未把焦点移到推进行（上限 5）——已中止，未发回车；请人工核对终端",
                QUESTION_STAGE_SUBMIT_ROW,
            ),
            (
                "已发回车但屏上未出现 Review 确认屏（未见「Submit」/「Next」）——已中止，未发确认键；请人工核对终端",
                QUESTION_STAGE_REVIEW,
            ),
            // codex select 链（评审 P2-7）——含「空格」的末题归零闸文案必须归
            // select 而非 toggle-row（codex 臂先于通用切勾臂的有意排序）
            (
                "INJECT_SCREEN_ABORT: codex：读不到屏——已中止，未发任何键；请人工核对终端",
                "select",
            ),
            (
                "codex：屏上解析不出问答面板（题号头/footer 锚不成立）——已中止，未发任何键；请人工核对终端",
                "select",
            ),
            (
                "codex：屏上是未答完确认屏（Submit with unanswered questions?）——前序动作已错位，兔维斯 不代答；请到终端人工处置",
                "select",
            ),
            (
                "codex 身份闸：屏上第 2 题与手机卡第 1 题不一致——已中止，未发任何键；请核对终端当前题",
                "select",
            ),
            (
                "codex 身份闸：终端问卷共 3 题与手机卡 2 题不一致——已中止，未发任何键；请核对终端",
                "select",
            ),
            (
                "codex 单选：屏已变化但题号未推进（形态异常）——已中止；请核对终端",
                "select",
            ),
            (
                "codex 单选：重投前复核读不到屏——已中止，未重投；请人工核对终端",
                "select",
            ),
            (
                "codex 单选：屏上已不是本题（重投将打错题/触碰末题禁数字红线）——已中止，未重投；请核对终端",
                "select",
            ),
            (
                "codex 单选：数字两投后题号仍未推进——已中止；请核对终端（选项可能已选中，勿重复点选）",
                "select",
            ),
            (
                "codex 末题：读不到焦点行（› 缺席）——不猜起点，已中止，未发任何键；请核对终端",
                "select",
            ),
            (
                "codex 末题：走位有界耗尽仍未到目标行——已中止；请核对终端",
                "select",
            ),
            (
                "codex 末题：空格后未归零或焦点漂移（可能反选了已选项）——已中止，未发提交键；请核对终端",
                "select",
            ),
            (
                "codex 末题：提交闸读不到屏——已中止，未发提交键；请人工核对终端",
                "select",
            ),
            (
                "codex 末题：提交闸读不到问答面板且未见提交摘要（面板异常消失）——已中止，未发提交键；请人工核对终端",
                "select",
            ),
            // codex 切题链
            (
                "INJECT_SCREEN_ABORT: codex 切题：读不到面板——已中止，未发任何键；请核对终端",
                QUESTION_STAGE_ADVANCE,
            ),
            (
                "codex 切题：切题后面板形态崩（解析不出）——已中止（l 已发出）；请核对终端",
                QUESTION_STAGE_ADVANCE,
            ),
        ];
        for (msg, want) in cases {
            assert_eq!(
                stage_from_abort(msg),
                *want,
                "中止文案段名反推：{msg:?} 应归 {want} 段"
            );
        }
    }
}

/// 丁T3 **实机三场景占位**（`#[ignore]`——常规门禁只编译不跑）。
///
/// 三场景都无法在无真实 CLI 会话的前提下完成（需要真实 conhost 窗口 + 真实 TUI
/// 进入对话框态 + 人工观察），故按批次丁计划「实机测试一律 `#[ignore]`」的口径：
/// **先落占位与观测点清单，把实跑时要抄录/断言的东西写死在注释里**。
///
/// 跑法（实机显式，单线程避免终端互相干扰）：
/// `cargo test --lib t3_live_probe -- --ignored --nocapture --test-threads=1`
///
/// **占位的边界（如实申报）**：本模块与 `inject::question::live_probe_tests` 同款——
/// 只做**前置可满足性检查与探测指引打印**，不发起任何注入或 HTTP 请求（那些需要受控
/// 会话与人工观察窗口，由本机人工按清单执行）。三场景的自动化替代面已在门禁内覆盖：
/// ①的守卫两路（假体屏读）见 `remote::server::tests::mode_switch_*`；②的前端分流见
/// `tests/mobile/MessageComposer.test.tsx` 的「丁T3 卡片在场分流」族；③的裸注入与
/// 审计见 `remote::server::tests::slash_message_*`。**未被自动化覆盖的只有「真终端
/// 上是否真的不再发生图5/6/7」这一终极观测**——那正是本模块要人工去跑的部分。
#[cfg(test)]
mod t3_live_probe_tests {
    /// 场景① **待决点模式钮 → 拒**（图5/问题 5）。
    ///
    /// 前置：Windows + claude（或 codex）已装；真 conhost 窗口里跑一个会话，
    /// 让终端停在**待决对话框**态（claude：计划批准框 `❯ 1. Yes, and use auto mode`
    /// ——探测档案 `screen-t5-claude-plan-before.txt`；或 AUQ 多选题；codex：
    /// `Implement this plan?`）。兔维斯 远程服务开启，手机端在详情页。
    ///
    /// 观测点（逐条抄录）：
    /// 1. 点模式栏的切档钮 → 回执必须是 **409 `blocked_by_dialog`** + 文案
    ///    「终端有待决对话框，请先处理」（不再是「已发送切换」）；
    /// 2. 终端屏幕**逐行比对无变化**（对话框仍开、高亮项未动——实机注入过的证据是
    ///    shift+tab 会移动高亮/切档、斜杠命令会变成选择题输入）；
    /// 3. 审计页**无新行**（拒绝=零注入零审计；这是与「投递失败」可分的关键口径）；
    /// 4. 处理掉对话框（在终端选一项）后再点同一钮 → 正常投递（守卫不得把正常路径
    ///    也拒掉——门禁内已有 `mode_switch_proceeds_when_dialog_absent` 锁）。
    #[test]
    #[ignore = "实机验证：真 claude/codex 会话停在待决对话框 + 点模式钮 → 409 blocked_by_dialog + 屏幕逐行无变化 + 零审计"]
    fn t3_dialog_blocks_mode_switch_live_probe() {
        eprintln!(
            "丁T3 实机探测占位（场景① 待决点模式钮 → 拒）\n\
             \n\
             前置检查：\n\
             - 平台 = {}（屏读是 Windows 能力；非 Windows 下守卫按「无法判定」放行，\
             本场景不可观测——那不是缺陷，是能力边界，回执会带 dialogChecked:false）\n\
             - claude CLI 版本 = {:?}\n\
             - codex CLI 版本 = {:?}\n\
             \n\
             步骤（人工）：\n\
             1. 真 conhost 里起 claude，要求它给一个计划并停在批准框（屏上应见 \
             「Claude has written up a plan… ❯ 1. Yes, and use auto mode」）；\n\
             2. 手机端进该会话详情页，点模式栏「切换模式」或 codex 的「计划」钮；\n\
             3. 抄录回执 JSON（期望 409 + error=blocked_by_dialog + reason=终端有待决对话框，请先处理）；\n\
             4. 抄录终端屏幕（与操作前逐行比对——必须完全相同）；\n\
             5. 查审计页/审计表（期望**无** action=mode 新行）；\n\
             6. 在终端选掉对话框，再点同一钮（期望 200 key_sent，恢复正常）。\n\
             \n\
             定案后落点：本占位改为断言式（读审计表 + 屏读前后比对），或升级为 \
             tests/m9r_e2e.rs 的真 HTTP 全链用例（先例 e2e_http_full_chain）。",
            std::env::consts::OS,
            crate::inject::approve::cached_cli_version("claude"),
            crate::inject::approve::cached_cli_version("codex"),
        );
    }

    /// 场景② **composer 发送 → 自由作答**（图6/问题 6：多选框 Enter=切换高亮项）。
    ///
    /// 前置：Windows + claude；终端停在 **AskUserQuestion 单选题**（屏上应见
    /// `N. Type something.` 那一行 + 编号选项）。
    ///
    /// 观测点：
    /// 1. 手机端输入区的 placeholder/提示条应显示「作为回答发送」（问答卡在场分流）；
    /// 2. 点发送 → **不回执 delivered**，而是提示条 + 诚实回执（自由作答序列尚未
    ///    实机定案，本端不代发——见 `MessageComposer` 的常量文案）；
    /// 3. 终端屏幕**无变化**（关键：放行的旧行为会让 `1` 被勾选/反勾——图6 实锤）；
    /// 4. 在**问答卡输入框**作答（T5 交付）或在终端作答，终端正常进入下一题/收尾。
    ///
    /// **本任务只交付「分流与拦截」**（任务书原文），自由作答注入序列的实机定案
    /// 归后续批次——定案后本场景的第 2 条观测改写成「点发送 → 注入自由作答序列 →
    /// `Type something` 行被选中并提交答案」。
    #[test]
    #[ignore = "实机验证：真 claude 单选 AUQ 待决 + composer 发送 → 分流提示（不代发）+ 终端屏幕无变化（不做成勾选）"]
    fn t3_composer_free_text_split_live_probe() {
        eprintln!(
            "丁T3 实机探测占位（场景② composer 发送 → 自由作答分流）\n\
             \n\
             前置检查：\n\
             - 平台 = {}\n\
             - claude CLI 版本 = {:?}\n\
             \n\
             步骤（人工）：\n\
             1. 真 conhost 里起 claude，让它提一个单选问题（AskUserQuestion），\
             终端停在对话框上；\n\
             2. 手机端进详情页，观察输入区提示条（期望 data-presence=question，\
             placeholder=「输入内容将作为回答发送（对话框待决）」）；\n\
             3. 输入任意自由文本并点发送 → 抄录回执（期望拦截文案，**零** session-send \
             请求到达服务端）；\n\
             4. 抄录终端屏幕（与操作前逐行比对——**不得**出现任何选项被勾选/反勾，\
             这是问题 6 的验收点）；\n\
             5. 用问答卡作答（或终端作答）验证正常路径不受影响。\n\
             \n\
             **未覆盖面申报**：自由作答注入序列（claude 定位 Type something→文本→Enter；\
             codex tab notes；opencode 选 own answer→文本→Enter；kimi Other/feedback）\
             全部待实机定案（批次丁计划 §2.4）——本任务按任务书只做分流与拦截，\
             定案后在此补第三段观测（序列注入生效）。",
            std::env::consts::OS,
            crate::inject::approve::cached_cli_version("claude"),
        );
    }

    /// 场景③ **移动端 `/permissions` → 触发 + 审计**（图7/问题 8：前缀毁命令）。
    ///
    /// 前置：Windows + codex（`/permissions` 是 codex 的权限档命令，批次丙 T6 有
    /// 命令证据）；终端**空闲可输入**（无待决对话框——否则会先撞场景①的守卫）。
    ///
    /// 观测点：
    /// 1. 手机端 composer 输入 `/permissions` 并发送 → 回执 delivered/queued；
    /// 2. **终端屏幕上命令原样出现**（`/permissions`，**无** `[mobile …]` 签名——
    ///    有签名就会变成「找不到命令」或被当普通消息，图7 实锤）；
    /// 3. codex 的模式/权限切换发生（底栏权限文本变化，或弹出权限菜单——后者属
    ///    T4 的两段式范围，本场景只验「命令被识别」）；
    /// 4. 审计页按设备名可查：新行 `action=slash`、`summary=/permissions`、
    ///    `device_name=<该设备>`（裁2：终端不留痕，溯源只此一处）。
    #[test]
    #[ignore = "实机验证：真 codex 空闲会话 + 移动端发 /permissions → 终端原样收到裸命令 + 审计 action=slash 可按设备查"]
    fn t3_slash_bare_injection_and_audit_live_probe() {
        eprintln!(
            "丁T3 实机探测占位（场景③ 移动端 /permissions → 触发 + 审计）\n\
             \n\
             前置检查：\n\
             - 平台 = {}\n\
             - codex CLI 版本 = {:?}\n\
             \n\
             步骤（人工）：\n\
             1. 真 conhost 里起 codex（版本需与批次丙 T6 的命令证据档一致），\
             确认终端空闲可输入（无待决对话框）；\n\
             2. 手机端 composer 发 `/permissions`；\n\
             3. 抄录终端屏幕（期望出现裸 `/permissions`，**无** [mobile …] 签名）；\n\
             4. 按命令的实际效果观察（权限菜单/底栏文本变化——如实抄录，\
             两段式选择属 T4 范围，此处只验命令被识别）；\n\
             5. 打开桌面端审计页，按设备名过滤，确认新行 action=slash + \
             summary=/permissions（**这是斜杠命令唯一的溯源留痕**）。\n\
             \n\
             回归面：同设备再发一条普通消息 → 终端应见 `正文 [mobile 设备名]`（签名在尾）\
             （签名**在尾部**）——两个形态并存是裁2 的完整语义；且该消息的确认戳\
             不因尾部签名与其他同设备消息假命中（门禁内已由 \
             inject::confirm::tests::stamp_never_false_hits_across_same_device_messages \
             锁住）。",
            std::env::consts::OS,
            crate::inject::approve::cached_cli_version("codex"),
        );
    }
}

/// 丁T4 收尾 **实机形态复核**占位（`#[ignore]`——常规门禁只编译不跑）。
///
/// # 本模块的两条用例各去取什么（**与代码一致，不做超出证据的宣称**）
///
/// 丁T4 收尾的核心改动（权限菜单关键词定位、闭环导航、Full Access 第三段）**依据的是
/// 用户手工实机取证**（`research/refs/phase2-消息注入/2026-09-22-codex-kimi权限菜单与
/// FullAccess三段式-用户实机取证.md`），该档是**用户逐字转抄的屏幕原文**，不是 兔维斯
/// 自己注入路径下的产物。两条用例各自去补一层：
///
/// 1. [`t4_permission_menu_screen_shape_live_probe`]：菜单/确认框/回执行的**逐行原文**
///    与 `menu_labels`、`FULL_ACCESS_AFFIRMATIVE_KEYWORD`、两个回执行锚是否**逐字一致**
///    （版本升级后最先漂移的就是文案）；
/// 2. [`t4_four_tools_switch_and_readback_live_probe`]：**兔维斯 自己的注入路径**下逐家切一轮
///    ——取证档是「人手敲命令」，不覆盖 兔维斯 的文本分块、`SUBMIT_DELAY_MS`、轮询窗与
///    闭环按键节拍。
///
/// 两条都**只做前置可满足性检查与探测指引打印**，不发起任何注入或 HTTP 请求（那需要
/// 受控会话与人工观察窗口）。**未被自动化覆盖的只有「真终端上这套键序是否真的切对档」
/// 这一终极观测**——其余每一格都有门禁内的自动化替代（见下表的对应关系）。
///
/// 跑法（实机显式，单线程避免终端互相干扰）：
/// `cargo test --lib t4_live_probe -- --ignored --nocapture --test-threads=1`
#[cfg(test)]
mod t4_live_probe_tests {
    /// **权限菜单 / Full Access 确认框 / 成功回执行的实机形态复核**（丁T4 收尾新增）。
    ///
    /// # 为什么必须有这条（本批的两次夹具教训）
    ///
    /// T4 首版的菜单定位判据基于**推演**（「权限菜单不带编号，用行首标签匹配」），实机
    /// 取证显示 codex 的菜单行是 `› 2. Ask for approval (current) …`——标签**不在行首**
    /// → 真机定位 0 项、权限切换**完全不可用**（如实中止，不误选）。现在的判据改成
    /// 「关键词包含 + 计数互斥」，夹具全部换成取证档的**逐字原文**；但**版本升级仍会
    /// 让文案漂移**（档位词、`(current)` 后缀、`continue` 肯定项、回执行锚），故需要一条
    /// 把「屏上原文 ↔ 词表 ↔ 锚」逐字对账的用例。
    ///
    /// # 前置（逐家）
    ///
    /// - **Windows + 真 conhost 窗口**（屏读是 Windows 能力；非 Windows 下菜单路径恒
    ///   `Err`「本平台无屏读」，本场景不可观测——那是能力边界，回执会如实说明）；
    /// - codex / kimi 已装且**空闲可输入**（无待决对话框——否则先撞丁T3 守卫，那是另一条
    ///   用例）；Guardian 开启与否会影响 `Approve for me` 是否在场（两种都合法）；
    /// - 兔维斯 远程服务开启（若要跑注入路径的两条）。
    ///
    /// # 观测点（**逐条抄录「屏上原文」，与下面的期望值逐字比对**）
    ///
    /// | # | 动作（人工在终端里做） | 期望屏上原文 | 期望解析结果 |
    /// |---|---|---|---|
    /// | 1 | codex 手打 `/permissions` 回车 | 标题 `Update Model Permissions`；四档 `1. Read Only` … `4. Full Access`（Guardian 关则无 `Approve for me`）；高亮行带 `› `；当前档带 ` (current)` 后缀；描述在**同行右侧列**（折行续行是纯缩进） | 喂 `locate_menu_items(&lines, menu_labels("codex"))` → **4 项**（或 3 项，Guardian 关）、顺序 = 屏上序、恰好一项 `highlighted` |
    /// | 2 | kimi 手打 `/permission` 回车 | 标题 `Select permission mode`；提示行 `↑↓ navigate · Enter select · Esc cancel`；三档 `Always Ask` / `Ask When Needed` / `Never Ask`，**每档下面紧跟一行描述**；高亮带 `❯ `；当前档带 ` ← current` 后缀 | 喂 `locate_menu_items(&lines, menu_labels("kimi"))` → **3 项**、第 1 项 `highlighted`（若默认档不是「总是询问」则高亮随实际档移动） |
    /// | 3 | codex 在菜单里选到 `4. Full Access` 回车 | 二次确认框标题 `Enable full access?`；`› 1. Yes, continue anyway  Apply full access for this session` / `  2. Cancel                Go back without enabling full access` | `MenuNavPlan::ConfirmAffirmative{tool:"codex", keyword:"continue"}.probe(&lines)` → `Ready`，目标行标签 = 屏上第 1 项的原文；若该版本把肯定项改成别的词（如 `Continue and don't warn again.`），记下实际词并回填 `FULL_ACCESS_AFFIRMATIVE_KEYWORD` |
    /// | 4 | codex 提交后 | `• Permissions updated to Full Access`（1/2/3 档同形，档名不同） | `permission_receipt_verified("codex", &lines, "Full Access")` → `true`；锚文本若有变（如 `Permissions updated to` 改了大小写/词序），回填 `CODEX_PERMISSION_RECEIPT_ANCHOR` |
    /// | 5 | kimi 任选一档回车 | `Permission mode: Always Ask`（档名随所选） | `permission_receipt_verified("kimi", &lines, "Always Ask")` → `true`；锚变了回填 `KIMI_PERMISSION_RECEIPT_ANCHOR` |
    /// | 6 | codex 切 **1/2/3 档**（不选 Full Access） | **不出现** `Enable full access?`，直接回执行 | 这印证 [`crate::inject::mode::needs_full_access_confirm`] 的「只对 Bypass 为真」；若某版本给 1/2/3 也加了确认框 → 那是**判据失效**，必须回填 |
    ///
    /// # 门禁内的自动化替代（跑本用例之前先确认它们绿）
    ///
    /// | 观测点 | 自动化替代（夹具 = 取证档逐字原文） |
    /// |---|---|
    /// | 1 | `inject::mode::tests::locate_codex_menu_items_from_real_screen` / `numbering_is_not_a_criterion` / `distractor_lines_are_handled_by_the_two_gates` |
    /// | 2 | `inject::mode::tests::locate_kimi_menu_items_from_real_screen` |
    /// | 3 | `full_access_confirm_locates_affirmative` / `full_access_confirm_refuses_ambiguous_or_missing` / `full_access_confirm_beats_menu_overlay` |
    /// | 4 / 5 | `permission_receipt_requires_anchor_and_target_label` |
    /// | 6 | `full_access_confirm_is_codex_permission_bypass_only` |
    ///
    /// # 本用例的边界（如实申报）
    ///
    /// 只打印前置检查（平台 + 两家版本）与上述清单，**不做自动断言**——真机观测需要人工
    /// 在终端上看着屏幕逐条对。抄录完成后把差异回填本模块文档的表与对应的常量/词表。
    #[test]
    #[ignore = "实机验证：codex /permissions 与 kimi /permission 的菜单/确认框/回执行逐行原文 → 对账 menu_labels、FULL_ACCESS_AFFIRMATIVE_KEYWORD 与两个回执锚"]
    fn t4_permission_menu_screen_shape_live_probe() {
        eprintln!(
            "丁T4 收尾 实机形态复核（权限菜单 / Full Access 确认框 / 成功回执行）\n\
             \n\
             前置检查：\n\
             - 平台 = {}（屏读是 Windows 能力；非 Windows 下菜单路径恒 Err「本平台无屏读」）\n\
             - codex 版本 = {:?}\n\
             - kimi 版本 = {:?}\n\
             \n\
             当前代码依据的原文（**取自用户实机取证档，本用例就是去核它是否仍逐字成立**）：\n\
             - codex 档位词 = Read Only / Ask for approval / Approve for me / Full Access；\n\
               高亮标记 `›`(U+203A)；当前档后缀 ` (current)`；标题 `Update Model Permissions`；\n\
             - kimi 档位词 = Always Ask / Ask When Needed / Never Ask；高亮标记 `❯`(U+276F)；\n\
               当前档后缀 ` ← current`；标题 `Select permission mode`；\n\
             - 第三段肯定项关键词 = `continue`（覆盖 `Yes, continue anyway` 与\n\
               `Continue and don't warn again.`）；仅 codex × 权限组 × Full Access 有此段；\n\
             - 回执行锚：codex `permissions updated to`（原文 `• Permissions updated to X`）、\n\
               kimi `permission mode:`（原文 `Permission mode: X`）。\n\
             \n\
             步骤（人工，逐条；抄录「屏上原文」那一列）：\n\
             1. codex 手打 /permissions 回车 → 抄录弹窗逐行原文（标题/档位行/描述列/高亮标记/\n\
                当前档后缀），确认四档词与上面逐字一致；\n\
             2. 同一份原文喂 crate::inject::mode::locate_menu_items(&lines, menu_labels(\"codex\"))\n\
                → 期望项数 = 屏上档位数、恰好一项 highlighted；不一致就把真实原文回填\n\
                inject::mode 的夹具与 menu_labels；\n\
             3. 在菜单里移到第 4 项回车 → 抄录确认框逐行原文 → 喂\n\
                MenuNavPlan::ConfirmAffirmative{{tool:\"codex\", keyword:\"continue\"}}.probe(&lines)\n\
                → 期望 Ready；若肯定项不是 continue 类文案，回填 FULL_ACCESS_AFFIRMATIVE_KEYWORD；\n\
             4. 确认后抄录成功回执行 → 喂 permission_receipt_verified 核对锚；\n\
             5. 再切 1/2/3 档各一次 → 确认**不出现**确认框（档案 §3），只有回执行；\n\
             6. kimi 手打 /permission → 同样抄录与对账（三档 + 每档下的描述行 + ← current 后缀）。\n\
             \n\
             定案后落点：inject::mode 的 menu_labels / 测试夹具 / FULL_ACCESS_AFFIRMATIVE_KEYWORD\n\
             / CODEX_PERMISSION_RECEIPT_ANCHOR / KIMI_PERMISSION_RECEIPT_ANCHOR，以及本模块文档的表。",
            std::env::consts::OS,
            crate::inject::approve::cached_cli_version("codex"),
            crate::inject::approve::cached_cli_version("kimi"),
        );
    }

    /// 四家各切一轮 + 回读逐例核对（§2.6 表 + 裁5 验收：切换后回显当前模式）。
    ///
    /// # 与上一条的分工
    ///
    /// 上一条核「屏上原文 ↔ 词表/锚」；本条约核「**兔维斯 注入路径**下这套键序真的能切对档」
    /// ——取证档是用户**手敲命令**得到的（人工按 ↑/Enter），它证明的是「菜单长什么样、
    /// 高亮在哪」，**不代表 兔维斯 的注入节拍**（文本分块、`SUBMIT_DELAY_MS`、轮询窗、
    /// 闭环每步的重绘复核）。这两层证据缺一不可。
    ///
    /// # 前置（逐家）
    ///
    /// - Windows + 真 conhost 窗口（屏读是 Windows 能力；非 Windows 下回读恒 null，
    ///   本场景不可观测——回执会如实带 verified=false + 人工核对提示）；
    /// - 四家 CLI 已装（claude / codex / kimi / opencode），兔维斯 远程服务开启，
    ///   手机端在该会话详情页；
    /// - 终端**空闲可输入**（无待决对话框——否则先撞丁T3 守卫，那是另一条用例）。
    ///
    /// # 观测点（逐家逐例抄录；「屏上原文 → GET current → 回执 verified+hint」三列）
    ///
    /// | # | 工具 | 动作 | 期望屏上 | 期望回执 |
    /// |---|---|---|---|---|
    /// | 1 | opencode | 点「切换模式」一次 | `Plan`（原 `Build`） | `verified=true` + GET 回显「计划」 |
    /// | 2 | claude | 点「切换模式」一次（从 acceptEdits 起） | `⏸ plan mode on` | `verified=true` + 回显「计划」 |
    /// | 3 | codex | 点模式组「计划」 | 底栏 `Plan mode (shift+tab to cycle)` | `verified=true` + 回显「计划」 |
    /// | 4 | kimi | 点模式组「计划」 | 底栏 `plan` 前缀 | `verified=true` + 回显「计划」 |
    /// | 5 | codex | 点权限组「只读」 | 菜单弹出 → 高亮逐步移到 `Read Only`（闭环每步复核） | `verified=true`（见到 `• Permissions updated to Read Only`）、`hint=null` |
    /// | 6 | codex | 点权限组「完全信任」 | 菜单 → `Full Access` → **二次确认框** → 确认 → 回执行 | `verified=true`（见到 `• Permissions updated to Full Access`）；**若用户关过该警告**（确认框不出现）→ 仍应走通回执核验（不应报失败） |
    /// | 7 | kimi | 点权限组「总是询问」 | 菜单弹出 → 高亮移到 `Always Ask` | `verified=true`（见到 `Permission mode: Always Ask`） |
    /// | 8 | kimi | 点权限组「永不询问」 | 底栏出现 `Never Ask`（若有） | `/auto` 直达（无回读源 → 回读那一路 null，`verified` 由**回执核验**决定） |
    ///
    /// # 必须如实抄录的反例（如实申报面）
    ///
    /// - **kimi 漂移**（§2.6 表注）：计划批准后**自动切出 plan**——批准一次后立刻 GET 一次
    ///   模式，屏上 `plan` 前缀应消失；若解析器仍报 Plan，即为漂移未被捕获
    ///   （本用例的观测量，不是期望的成功态）；
    /// - **codex 运行中**：在 codex 干活时点模式组「计划」→ 期望 **200 failed**
    ///   「运行中不接受 /plan」且终端**无变化**（如实回执，不是静默失败）；
    /// - **codex 退出计划模式**：模式组「默认」在 UI 上是**不可点**的灰字（带原因）
    ///   ——这条本身就是验收点（若它能点，说明前端渲染漏了 selectable 判断）；
    /// - **权限菜单的每一步都要在终端肉眼确认高亮确实移动了**——闭环若中止，回执会给出
    ///   具体原因（「高亮未移动，终端可能未响应」/「位移了 N 行」等），把它原样抄下来：
    ///   那正是这条用例最有价值的观测（说明实机的按键节拍与我们假设的不同）。
    ///
    /// **本用例的边界（如实申报）**：只打印前置检查与清单，**不做自动断言**——真机
    /// 观测需要人工在终端上看着屏幕逐条对（自动化替代面见下表的对应关系）。抄录完成后
    /// 把差异回填本模块文档的表与 `inject::timing` 的对应常量（**D20 起时序常量的
    /// 单一事实源在那里**），再决定是否升级为 `tests/m9r_e2e.rs` 的真 HTTP 全链用例。
    ///
    /// **时序读数归 D20 探针**（分工：本用例核**形态与档位**，D20 探针量**耗时**）：
    /// 「动作 → 判据出现」的毫秒数由 `inject::timing` 的 `d20_live_probe_tests` 三条
    /// 用例承担（跑法 `cargo test --lib d20_live_probe -- --ignored --nocapture`），
    /// 回填落点是那里的常量 + `timing::tests::timing_constants_are_pinned`。
    ///
    /// # 门禁内的自动化替代（跑这里之前先确认它们绿）
    ///
    /// | 观测点 | 自动化替代 | 位置 |
    /// |---|---|---|
    /// | 1–4 底栏 → 当前档 | 分族解析单测（夹具 = T6 真机屏幕原文逐字） | `inject/mode.rs` `parse_*_real_footers` |
    /// | claude 环序 | `cycle_next_follows_measured_ring` | 同上 |
    /// | 两组结构 / 裁7 legacy / 裁6 默认 | GET 载荷断言 + 前端渲染断言 | `remote/server.rs` `session_mode_reports_*` + `tests/mobile/ModeBar.test.tsx` |
    /// | 菜单路径守卫只过一道 | `session_mode_switch_menu_guard_runs_once_before_first_stage` | `remote/server.rs` |
    /// | 5–7 菜单/确认框的定位与闭环 | `locate_*_from_real_screen`、`closed_loop_*`、`full_access_confirm_*`、`stage_flow_*` | `inject/mode.rs` |
    /// | 8 回执核验与回执合成 | `permission_receipt_requires_anchor_and_target_label` + `menu_receipt_*` | `inject/mode.rs` / `remote/api.rs` |
    /// | codex 运行中门 | `session_mode_switch_reports_codex_plan_busy` | `remote/server.rs` |
    #[test]
    #[ignore = "实机验证：opencode/claude/codex/kimi 各切一轮（含 codex 三段式 Full Access、kimi 两段式），回读与回执逐例核对；含 kimi 批准漂移与 codex 运行中两个反例"]
    fn t4_four_tools_switch_and_readback_live_probe() {
        eprintln!(
            "丁T4 实机探测占位（四家各切一轮 + 回读/回执逐例）\n\
             \n\
             前置检查：\n\
             - 平台 = {}（屏读是 Windows 能力；非 Windows 下回读恒 null，回执带 verified=false）\n\
             - claude 版本 = {:?}\n\
             - codex 版本 = {:?}\n\
             - kimi 版本 = {:?}\n\
             - opencode 版本 = {:?}\n\
             \n\
             步骤（人工，逐家；抄录三列：屏上原文 / GET current / 回执 verified+hint）：\n\
             1. opencode：点「切换模式」→ 底栏 Build→Plan；GET 回显「计划」；\n\
             2. claude：点「切换模式」→ 底栏 ⏸ plan mode on；GET 回显「计划」；\n\
             3. codex：点模式组「计划」→ 底栏 Plan mode (shift+tab to cycle)；回显「计划」；\n\
             4. kimi：点模式组「计划」→ 底栏 plan 前缀；回显「计划」；\n\
             5. codex：点权限组「只读」→ 菜单弹出，闭环逐步把高亮移到 Read Only → 回执\n\
                `verified=true`（见到 • Permissions updated to Read Only）；\n\
             6. codex：点权限组「完全信任」→ 菜单移到 Full Access → **二次确认框**\n\
                （Enable full access?）→ 闭环移到 Yes, continue anyway → 提交 →\n\
                回执 `verified=true`（见到 • Permissions updated to Full Access）；\n\
             7. kimi：点权限组「总是询问」→ 菜单闭环移到 Always Ask → 回执 verified=true\n\
                （见到 Permission mode: Always Ask）；\n\
             8. kimi：点权限组「永不询问」→ /auto 直达；回读那一路 null，verified 由回执核验决定；\n\
             9. 反例 A（kimi 漂移）：在 kimi 计划批准框选 Approve → 立刻 GET 一次 →\n\
                底栏 plan 前缀应消失（若仍报 Plan = 漂移未捕获，如实记入台账）；\n\
             10. 反例 B（codex 运行中）：codex 干活时点模式组「计划」→ 期望 200 failed\n\
                 「运行中不接受 /plan」且终端无变化；\n\
             11. 反例 C（codex 退出计划）：模式组「默认」应为**灰字不可点**（带原因），\n\
                 点不动才是对的。\n\
             \n\
             **中止分支的抄录要求**：闭环的任一中止都会带中文原因（哪一段、为什么、建议怎么\n\
             做）——把它连同当时的屏幕原文一起抄下来。中止**不是缺陷**（安全面：宁可不切也\n\
             不盲提交），但它是校准自裁常量的唯一证据（D20 起三窗与回读窗的取值、\n\
             自裁说明与实测项都在 inject::timing——见该模块的模块文档与\n\
             d20_live_probe_tests；本用例只管形态与档位）。\n\
             \n\
             定案后落点：把逐例差异回填本模块两条用例的文档表与对应常量，再决定是否升级为\n\
             tests/m9r_e2e.rs 的真 HTTP 全链用例（先例 e2e_http_full_chain）。",
            std::env::consts::OS,
            crate::inject::approve::cached_cli_version("claude"),
            crate::inject::approve::cached_cli_version("codex"),
            crate::inject::approve::cached_cli_version("kimi"),
            crate::inject::approve::cached_cli_version("opencode"),
        );
    }
}

// ==== 2026-10-04 计划批准卡：计划反馈内核测试（探测定案 2026-10-04 驱动）====
#[cfg(test)]
mod plan_feedback_tests {
    use super::*;

    /// 探测实屏形态（evidence/plan-feedback/probe-scr-pf-20261004-165110.log t7 段）：
    /// composer 行夹在两条全分隔线之间，`❯ ` 前缀，内容 "fb-probe-1657: make it
    /// shorter"（29 字符）。
    fn probe_like_lines(content: &str) -> Vec<String> {
        let sep = "─".repeat(100);
        vec![
            " ✻ Cogitated for 10s ·done 16:55".to_string(),
            sep.clone(),
            format!("❯ {content}"),
            sep,
            "  ⏸ plan mode on (shift+tab to cycle) · ← for agents".to_string(),
        ]
    }

    #[test]
    fn composer_len_reads_probe_screen_shape() {
        let lines = probe_like_lines("fb-probe-1657: make it shorter");
        assert_eq!(
            composer_content_len(&lines),
            Some(30),
            "分隔线之间 ❯ 行的内容长度（fb-probe-1657: make it shorter = 30 字符）"
        );
        // 空 composer（裸 ❯）→ 0
        assert_eq!(composer_content_len(&probe_like_lines("")), Some(0));
    }

    #[test]
    fn composer_len_rejects_unknown_shapes() {
        // 无分隔线 → None（形态不符，调用方拒发）
        assert_eq!(composer_content_len(&["❯ hi".to_string()]), None);
        // 分隔线之后不是提示符行（异常形态，如对话框还在场）→ None
        let sep = "─".repeat(50);
        let lines = vec![sep.clone(), "Claude has written up a plan".to_string(), sep];
        assert_eq!(composer_content_len(&lines), None);
        // 空屏 → None
        assert_eq!(composer_content_len(&[]), None);
    }

    /// 终端假体：记录 clear_chars / send_text / send_enter 的调用序列
    struct FakeFbTerminal {
        lines: Option<Vec<String>>,
        clears: Vec<usize>,
        texts: Vec<String>,
        enters: usize,
    }
    impl PlanFeedbackTerminal for FakeFbTerminal {
        fn read(&mut self) -> Option<Vec<String>> {
            self.lines.clone()
        }
        fn clear_chars(&mut self, count: usize) -> Result<(), String> {
            self.clears.push(count);
            Ok(())
        }
        fn send_text(&mut self, text: &str) -> Result<(), String> {
            self.texts.push(text.to_string());
            Ok(())
        }
        fn send_enter(&mut self) -> Result<(), String> {
            self.enters += 1;
            Ok(())
        }
        fn settle(&mut self) {}
    }

    #[test]
    fn type_with_content_clears_types_then_enters() {
        let mut t = FakeFbTerminal {
            lines: Some(probe_like_lines("旧内容")),
            clears: Vec::new(),
            texts: Vec::new(),
            enters: 0,
        };
        run_plan_feedback_stages(
            &PlanFeedbackOp::Type {
                text: "新反馈".to_string(),
                submit: true,
            },
            &mut t,
        )
        .expect("type 全链必须成功");
        assert_eq!(t.clears, vec![3], "先退格清空旧内容（3 字）");
        assert_eq!(t.texts, vec!["新反馈"]);
        assert_eq!(t.enters, 1, "submit=true → 尾随回车提交");
    }

    #[test]
    fn overwrite_without_submit_never_enters() {
        let mut t = FakeFbTerminal {
            lines: Some(probe_like_lines("")),
            clears: Vec::new(),
            texts: Vec::new(),
            enters: 0,
        };
        run_plan_feedback_stages(
            &PlanFeedbackOp::Type {
                text: "暂存".to_string(),
                submit: false,
            },
            &mut t,
        )
        .expect("覆盖写入必须成功");
        assert!(t.clears.is_empty(), "空 composer 无需清空");
        assert_eq!(t.texts, vec!["暂存"]);
        assert_eq!(t.enters, 0, "submit=false 绝不回车");
    }

    #[test]
    fn clear_on_empty_screen_line_is_noop_and_submit_empty_staged_enters_only() {
        // 清空：composer 本来就空 → 零按键
        let mut t = FakeFbTerminal {
            lines: Some(probe_like_lines("")),
            clears: Vec::new(),
            texts: Vec::new(),
            enters: 0,
        };
        run_plan_feedback_stages(&PlanFeedbackOp::Clear, &mut t).expect("清空必须成功");
        assert!(t.clears.is_empty() && t.texts.is_empty() && t.enters == 0);
        // 提交暂存（text 空 + 终端有暂存）：只发回车（不清空！——清了就白暂存）
        let mut t2 = FakeFbTerminal {
            lines: Some(probe_like_lines("用户手打的暂存内容")),
            clears: Vec::new(),
            texts: Vec::new(),
            enters: 0,
        };
        run_plan_feedback_stages(
            &PlanFeedbackOp::Type {
                text: String::new(),
                submit: true,
            },
            &mut t2,
        )
        .expect("提交暂存必须成功");
        assert!(t2.clears.is_empty(), "暂存提交绝不先清空");
        assert!(t2.texts.is_empty());
        assert_eq!(t2.enters, 1);
    }

    #[test]
    fn unparseable_screen_aborts_with_zero_keys() {
        let mut t = FakeFbTerminal {
            lines: Some(vec!["❯ 没有分隔线的裸屏".to_string()]),
            clears: Vec::new(),
            texts: Vec::new(),
            enters: 0,
        };
        let r = run_plan_feedback_stages(
            &PlanFeedbackOp::Type {
                text: "x".to_string(),
                submit: true,
            },
            &mut t,
        );
        assert!(r.is_err(), "形态不符必须中止");
        assert!(
            t.clears.is_empty() && t.texts.is_empty() && t.enters == 0,
            "中止 = 零按键（不出手纪律）"
        );
        // 屏读恒不可用 → 同样零按键
        let mut t2 = FakeFbTerminal {
            lines: None,
            clears: Vec::new(),
            texts: Vec::new(),
            enters: 0,
        };
        assert!(run_plan_feedback_stages(&PlanFeedbackOp::Clear, &mut t2).is_err());
        assert!(t2.clears.is_empty());
    }

    /// **picker Done（确认框 Yes 路）的核验轮询**（2026-10-10 用户指令：单拍读屏
    /// 升级为有界轮询——`poll_screen_until` × `latest_new_permission_receipt` 的
    /// 生产同款组合）：队首 N 拍旧态（旧行在基线集合里 → 不算新证据）→ 后拍出现
    /// **新**回执行 → 命中即收。还原动作（变异）：把 Yes 路改回单拍读屏 → 队首
    /// 旧态下直接判「未读到回执」（verified=false 假阴性）→ 本测试先红。
    #[test]
    fn picker_done_yes_polls_until_new_receipt_line() {
        use crate::inject::mode::{
            capture_mode_switch_baseline, latest_new_permission_receipt, poll_screen_until,
        };
        // 基线屏：含旧行 `…requested: Read Only`（内容集差分的「前」侧）
        let pre = vec![
            "  普通输出".to_string(),
            "• Permission selection requested: Read Only".to_string(),
        ];
        let baseline = capture_mode_switch_baseline(&pre);
        // 队首 2 拍 = 旧屏原样（旧行留存不作证据）；第 3 拍出**新** Full Access 行
        let old = pre.clone();
        let fresh = vec![
            "  普通输出".to_string(),
            "• Permission selection requested: Read Only".to_string(),
            "• Permission selection requested: Full Access".to_string(),
        ];
        let seq = std::cell::RefCell::new(vec![Some(old), Some(pre), Some(fresh.clone())]);
        let (receipt, last) = poll_screen_until(
            5,
            || {
                if seq.borrow().is_empty() {
                    None
                } else {
                    Some(seq.borrow_mut().remove(0).unwrap())
                }
            },
            || {},
            |ls| latest_new_permission_receipt(ls, &baseline),
        );
        assert_eq!(
            receipt.as_deref(),
            Some("• Permission selection requested: Full Access"),
            "队首旧态不算证据，新回执行出现即命中"
        );
        assert_eq!(last, fresh, "命中拍行集 = screen_tail 消费面");
    }
}

/// GET /m/api/v1/dsh-console-entry?session_id=&instanceId=
///
/// 为**已配对设备**签发一次性控制台入口（同源 `/console/<capability>/` 路径）。
///
/// 放行条件（缺一不可，任一不满足都不签发）：
/// 1. 设备已配对（gate 已保证；此处再取一次 device 以便绑定）；
/// 2. 会话存在且**归属可证**（同名跨实例歧义 → 拒绝）；
/// 3. 目标实例已登记、当代活体唯一、home 归属已核验（`resolve_upstream`）。
///
/// 返回的 `url` **只含不透明能力令牌**，不含宿主凭据；令牌不落日志、不进审计。
/// 控制台自身在 opaque sandbox 中运行，不与主站共享浏览器权限域。
pub async fn dsh_console_entry(
    State(st): State<Arc<RemoteState>>,
    Query(params): Query<HashMap<String, String>>,
    headers: axum::http::HeaderMap,
) -> Response {
    let Some(device_id) = super::gate::extract_device(&headers) else {
        return json_no_store(
            StatusCode::FORBIDDEN,
            serde_json::json!({ "error": "device_unpaired" }),
        );
    };
    let Some(sid) = params
        .get("session_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return bad_request();
    };
    let instance = params
        .get("instanceId")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    // 销项复审 P1：关闭即效面——「正在关闭」的实例不发新票据（先于开关门）。
    if let Some(instance_ref) = instance.as_deref() {
        if crate::services::dsh_control::production::is_closing(instance_ref) {
            return json_no_store(
                axum::http::StatusCode::CONFLICT,
                serde_json::json!({ "error": "instance_closing", "reasonCode": "DSH_SWITCH_OFF" }),
            );
        }
    }

    let mount = st
        .dsh_console_mount
        .clone()
        .unwrap_or_else(|| std::sync::Arc::clone(crate::remote::console_mount::production()));
    let sequence = mount.revocation_sequence();
    let probe_st = st.clone();
    let found = tokio::task::spawn_blocking(move || {
        find_request_session(&probe_st, &sid, instance.as_deref())
    })
    .await;
    let target_instance = match found {
        Ok(Ok(Some(session))) => {
            // A06 写入口（2026-11-15 补证批）：子 Agent 会话无控制台写面——
            // 与发送/附件两道闸同款（`subagent_read_only`）。此前只靠扫描侧
            // 「子 Agent 不出卡」的结构保证，端点自身无执行门；补齐对称防线，
            // 先于开关门与票据签发。
            if session.dsh_subagent == Some(true) {
                return json_no_store(
                    StatusCode::FORBIDDEN,
                    serde_json::json!({
                        "error": "subagent_read_only",
                        "reasonCode": "DSH_SUBAGENT_READONLY"
                    }),
                );
            }
            session.dsh_instance_id
        }
        Ok(Ok(None)) => {
            return json_no_store(
                StatusCode::NOT_FOUND,
                serde_json::json!({ "error": "session_not_found" }),
            )
        }
        Ok(Err(())) => {
            return json_no_store(
                StatusCode::FORBIDDEN,
                serde_json::json!({ "error": "ambiguous_session" }),
            )
        }
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let Some(target_instance) = target_instance else {
        return json_no_store(
            StatusCode::UNPROCESSABLE_ENTITY,
            serde_json::json!({ "error": "session_has_no_instance" }),
        );
    };
    // P1-1 开关执行门（控制台准入）：开关关闭的实例不签发控制台入口票据、不登记
    // 挂载能力（拒绝事实源 = 持久化开关记录；与发送/附件/授权提交同一口径）。
    // 判定含小文件读 → spawn_blocking（async worker 不做同步 IO）。
    let gate_hub = Arc::clone(&st.dsh_control);
    let gate_instance = target_instance.clone();
    let switch_gate =
        tokio::task::spawn_blocking(move || gate_hub.check_switch_gate(&gate_instance)).await;
    match switch_gate {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            return json_no_store(
                StatusCode::SERVICE_UNAVAILABLE,
                serde_json::json!({ "error": error.code }),
            );
        }
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let issued =
        super::console_capability::issue_bootstrap(&target_instance, &device_id, now, |instance| {
            match st.dsh_console_upstream_source.as_ref() {
                Some(resolve) => resolve(instance),
                None => {
                    let registry = crate::services::dsh_control::production::production_registry()?;
                    super::console_upstream::resolve_upstream(&registry, instance)
                }
            }
        });
    match issued {
        Ok(record) => {
            // M02：**入口只签发票据**，不直接给可用 URL。
            //
            // 票据 = 一次性、60 秒、绑设备 + 实例 + epoch + authority；它必须由
            // 同一台已配对设备通过 `dsh-console-redeem` 兑换成页面会话。这样地址栏
            // 里那枚即使被分享也换不出会话。
            let ticket = record.token.clone();
            if let Err(error) = mount.register_if_current(record, sequence) {
                return json_no_store(
                    StatusCode::SERVICE_UNAVAILABLE,
                    serde_json::json!({ "error": error }),
                );
            }
            json_no_store(StatusCode::OK, serde_json::json!({ "ticket": ticket }))
        }
        Err(e) => json_no_store(
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({ "error": e.code }),
        ),
    }
}

/// M02：已配对设备的**票据兑换**入口（POST）。
///
/// 语义：
/// * 只接受带上有效设备 cookie 的请求（与签发同一 gate）；
/// * 票据必须存在、未到期、未消费，且**签发它的设备**就是本次请求的设备；
/// * 通过后**原子消费**（同一把锁内校验 + 摘除 + 换发会话），失败不得烧掉票据；
/// * 返回相对 URL，由浏览器按当前渠道 origin 解析（四渠道共用）。
pub async fn dsh_console_redeem(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let Some(device_id) = super::gate::extract_device(&headers) else {
        return json_no_store(
            StatusCode::FORBIDDEN,
            serde_json::json!({ "error": "device_unpaired" }),
        );
    };
    let parsed: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return bad_request(),
    };
    let Some(ticket) = parsed
        .get("ticket")
        .and_then(|t| t.as_str())
        .map(str::trim)
        .filter(|t| !t.is_empty())
    else {
        // 与「未知票据」同一响应：不区分「没给」与「给了但错」。
        return forbidden_console_redeem();
    };
    // 生产用进程单例；测试可注入自己的 mount（否则请求打的是空单例）。
    let mount = st
        .dsh_console_mount
        .clone()
        .unwrap_or_else(|| std::sync::Arc::clone(crate::remote::console_mount::production()));
    match mount.redeem_bootstrap_for_device(ticket, &device_id) {
        Some(session_token) => json_no_store(
            StatusCode::OK,
            serde_json::json!({ "url": format!("/console/{session_token}/") }),
        ),
        None => forbidden_console_redeem(),
    }
}

/// 兑换失败的统一响应（不区分「票据不存在 / 已用 / 过期 / 错设备」）。
fn forbidden_console_redeem() -> Response {
    json_no_store(
        StatusCode::FORBIDDEN,
        serde_json::json!({ "error": "console_redeem_refused" }),
    )
}

/// Task 7：Windows 看板快照不得把既有 B2 终端入口一起过滤。
#[cfg(all(test, windows))]
mod windows_board_tests {
    use super::{retain_b2_board_rows, should_suppress_windows_transition, WindowsWindowOwners};
    use crate::remote::server::{RemoteState, SseRegistry};
    use crate::session::{AgentType, ProcessForm, Session, SessionStatus};
    use std::collections::HashMap;

    fn board_session(id: &str, pid: u32, agent: AgentType) -> Session {
        Session {
            id: id.to_string(),
            agent_type: agent,
            project_name: "proj".into(),
            project_path: r"C:\proj".into(),
            title: None,
            git_branch: None,
            github_url: None,
            status: SessionStatus::Idle,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: String::new(),
            pid,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: ProcessForm::Cli,
            jump_supported: false,
            unread: false,
            unread_turned_green_at_ms: None,
            dsh_instance_id: None,
            dsh_subagent: None,
        }
    }

    /// 观察采集写的是进程级全局 STATE（按 pid 键位），同一测试进程内两个用例
    /// 并行采集会互相覆盖同一 pid 的观察。凡触发 `collect_once_in_for_tests`
    /// 的看板用例必须共用这把锁串行化（家族先例：opencode_observation 的
    /// `global_state_guard`）。
    fn board_observation_guard() -> std::sync::MutexGuard<'static, ()> {
        static BOARD_OBSERVATION_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        BOARD_OBSERVATION_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Task 6 端到端：**首次**看板快照（生产 `windows_mobile_snapshot` 组装路径）
    /// 在内存假服务快速响应时即带原生标题与已知回合状态——不再先渲染「(无标题) /
    /// 回合状态未知」等下一拍。
    ///
    /// 窗口观察由真实观察注册表提供（mock 观察者回环 HTTP + 本进程 FILETIME）；
    /// 原生展示读取用 hub 级内存假服务（零真实回环原生服务、零 GUI）。预拉等待
    /// 在 `spawn_blocking` 阻塞线程上执行（与生产 handler 同分层），预拉任务在
    /// tokio worker 上推进。
    #[cfg(windows)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn first_board_snapshot_carries_native_title_after_cold_prefetch() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let _guard = board_observation_guard();
        const SID: &str = "ses_cold_prefetch_first_snapshot";
        const BOOT: &str = "board-cold-prefetch";
        let pid = std::process::id();
        let creation = crate::services::opencode_native::process_creation(pid)
            .expect("本测试进程必须可取得 FILETIME");
        let home = tempfile::tempdir().expect("临时 home 必须可建");
        let home_path = home.path().to_path_buf();
        let registration_dir =
            crate::monitor::opencode_observation::registration_dir_for(&home_path);
        std::fs::create_dir_all(&registration_dir).expect("登记目录必须可建");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("mock 观察者必须可监听回环");
        let port = listener.local_addr().expect("mock 端口必须可读").port();
        std::fs::write(
            registration_dir.join(format!("{pid}.json")),
            serde_json::json!({ "pid": pid, "boot": BOOT, "port": port, "at": 1 }).to_string(),
        )
        .expect("登记必须可写");
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let mut head = Vec::new();
                let mut chunk = [0u8; 1024];
                loop {
                    match sock.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            head.extend_from_slice(&chunk[..n]);
                            if head.windows(4).any(|window| window == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let body = if head.starts_with(b"GET /health ") {
                    serde_json::json!({ "pid": pid, "boot": BOOT }).to_string()
                } else {
                    serde_json::json!({
                        "pid": pid,
                        "boot": BOOT,
                        "route": {
                            "type": "session",
                            "sessionID": SID,
                            "directory": r"C:\proj-cold"
                        }
                    })
                    .to_string()
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(), body
                );
                let _ = sock.write_all(response.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });
        let hub = std::sync::Arc::new(crate::services::opencode_native::NativeHub::with_sources(
            crate::remote::pairing::DeviceStore::memory(),
            crate::services::opencode_native::types::DiscoveryInput {
                state_file: home_path.join("service.json"),
                home: home_path.clone(),
            },
            std::sync::Arc::new(|pid: u32| {
                let pid = sysinfo::Pid::from_u32(pid);
                let mut system = sysinfo::System::new();
                system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
                let process = system.process(pid)?;
                i64::try_from(process.start_time()).ok()?.checked_mul(1000)
            }),
            None,
            None,
        ));
        // 内存假服务槽位是进程级共享：与 windows_projection_tests 的冷启动用例
        // 互斥，避免登记被并发覆盖。
        let _prefetch_serial =
            crate::services::opencode_native::windows_projection_test_serial_for_tests();
        crate::monitor::opencode_observation::collect_once_in_for_tests(&home_path).await;
        server.abort();
        let _ = server.await;
        assert_eq!(
            hub.windows_opened_sessions(None).len(),
            1,
            "前置：必须已采到一扇核验窗口"
        );
        // 内存假服务：快速响应、确定性标题与回合状态。
        hub.set_windows_display_prefetch_test_response_for_tests(
            std::time::Duration::ZERO,
            Some("首帧原生标题".into()),
            "running",
        );
        assert!(
            hub.windows_bound_display_metadata(&hub.windows_opened_sessions(None)[0])
                .is_none(),
            "前置：展示缓存必须从冷状态开始"
        );

        let state = std::sync::Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: Vec::new(),
                total_count: 0,
                waiting_count: 0,
            }),
            board_snapshot_source: None,
            fresh_session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: Vec::new(),
                total_count: 0,
                waiting_count: 0,
            }),
            pairing_counter: Box::new(Vec::new),
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0),
            board_hidden_unhide: std::sync::Arc::new(|_| 0),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            store: crate::remote::pairing::DeviceStore::memory(),
            host_source: Box::new(|| serde_json::json!({})),
            message_source: Box::new(|_, _, _| Err("unused".into())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: std::sync::Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".into())),
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            resume_spawner: std::sync::Arc::new(|_| Ok(())),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_| 0),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            create_hub: std::sync::Arc::new(crate::remote::server::CreateTaskHub::stub()),
            home_source: Box::new(|| None),
            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
            dsh_auto_adapt_source: std::sync::Arc::new(|| false),
            desktop_language: Default::default(),
            opencode_native: std::sync::Arc::clone(&hub),
        });

        // 生产分层：快照组装在 spawn_blocking 阻塞线程上跑（冷启动等待是同步
        // 有界轮询），预拉任务由同一 runtime 的 tokio worker 推进。
        let state_for_snapshot = std::sync::Arc::clone(&state);
        let frozen = HashMap::from([(pid, creation)]);
        let (snapshot, _keys, _row_creations, synthesized) =
            tokio::task::spawn_blocking(move || {
                let resp = crate::session::SessionsResponse {
                    sessions: Vec::new(),
                    total_count: 0,
                    waiting_count: 0,
                };
                super::windows_mobile_snapshot(&state_for_snapshot, resp, &frozen)
            })
            .await
            .expect("快照组装必须正常收尾");

        let native_card = snapshot
            .sessions
            .iter()
            .find(|session| session.id == SID)
            .expect("首次快照必须包含原生窗口卡");
        assert_eq!(
            native_card.title.as_deref(),
            Some("首帧原生标题"),
            "首次快照必须直接带原生标题，不得先出「(无标题)」"
        );
        assert_eq!(
            native_card.status,
            crate::session::SessionStatus::Processing,
            "首次快照必须直接带已知回合状态（running → 进行中）"
        );
        assert_eq!(
            hub.windows_display_prefetch_test_hits_for_tests(),
            1,
            "冷启动预拉只打一次内存假服务"
        );
        assert!(
            synthesized.runtime_known.values().all(|known| *known),
            "合成卡必须标记回合状态已知"
        );
        hub.clear_windows_display_prefetch_test_response_for_tests();
    }

    #[cfg(windows)]
    #[test]
    fn windows_observed_card_uses_verified_metadata_and_keeps_unknown_otherwise() {
        use crate::services::opencode_native::projection::WindowsBoundDisplayMetadata;
        use crate::session::SessionStatus;

        let window = crate::monitor::opencode_observation::WindowsOpened {
            session_id: "ses_metadata".into(),
            directory: Some(r"C:\work\fallback".into()),
            identity: "identity-metadata".into(),
            pid: 6102,
            process_creation: 133_700_000_000_000_102,
            boot: Some("boot-native".into()),
        };
        let metadata = WindowsBoundDisplayMetadata {
            title: Some("真实标题".into()),
            last_message: Some("最新消息".into()),
            last_message_role: Some("assistant".into()),
            last_activity_at: Some("2026-12-05T12:00:00+00:00".into()),
            runtime_state: "running".into(),
            location: r"C:\work\proj".into(),
        };
        let known = super::windows_observed_card(&window, Some(&metadata)).expect("已核验卡片");
        assert_eq!(known.project_name, "proj");
        assert_eq!(known.title.as_deref(), Some("真实标题"));
        assert_eq!(known.last_message.as_deref(), Some("最新消息"));
        assert_eq!(known.last_message_role.as_deref(), Some("assistant"));
        assert_eq!(known.last_activity_at, "2026-12-05T12:00:00+00:00");
        assert_eq!(known.status, SessionStatus::Processing);

        let unknown = super::windows_observed_card(&window, None).expect("未知卡片");
        assert_eq!(unknown.project_name, "fallback");
        assert!(unknown.title.is_none());
        assert!(unknown.last_message.is_none());
        assert!(unknown.last_message_role.is_none());
        assert_eq!(unknown.last_activity_at, "");
        assert_eq!(unknown.status, SessionStatus::Idle);
    }

    /// 原生卡合成只使用窗口观察本身：默认库/扫描行的展示字段没有任何入口。
    ///
    /// 同 SID 的另一扇窗（或旧扫描行）即使带着标题与摘要，也不能进入这张卡——
    /// 缺同实例服务证据时，标题/摘要/活动时间保持未知。
    #[test]
    fn windows_observed_card_never_reads_scan_row_display_fields() {
        let card = super::windows_observed_card(
            &crate::monitor::opencode_observation::WindowsOpened {
                session_id: "ses_native_no_inherit".to_string(),
                directory: Some(r"C:\work\native-no-inherit".to_string()),
                identity: "identity-native".to_string(),
                pid: 6101,
                process_creation: 133_700_000_000_000_101,
                boot: Some("boot-native".to_string()),
            },
            None,
        )
        .expect("合法目录必须能合成原生卡");
        assert_eq!(
            card.project_name, "native-no-inherit",
            "项目名只来自窗口目录"
        );
        assert!(card.title.is_none(), "默认库/扫描行标题不得进入原生卡");
        assert!(
            card.last_message.is_none(),
            "默认库/扫描行摘要不得进入原生卡"
        );
        assert!(card.last_activity_at.is_empty(), "活动时间不得借用默认库");
        assert_eq!(card.pid, 6101, "卡面 pid 必须来自窗口观察");
    }

    /// 同 SID 的 B2 扫描行不得被当作原生卡：身份只落在逐行来源记录命中的合成卡上，
    /// 另一进程的行保留自己的冻结代际且不带 `windowIdentity`。
    ///
    /// 生产顺序：保留下来的扫描行在前，`windows_mobile_snapshot` 合成卡后追加，
    /// 来源表按下标记录合成行（total 与行数一致）。
    #[test]
    fn tagging_marks_only_the_native_card_not_a_shared_sid_scan_row() {
        const SID: &str = "ses_shared_no_cross_read";
        const NATIVE_PID: u32 = 6201;
        const B2_PID: u32 = 6202;
        const NATIVE_CREATION: u64 = 133_700_000_000_000_201;
        const B2_CREATION: u64 = 133_700_000_000_000_202;
        let keys = HashMap::from([(
            (SID.to_string(), NATIVE_PID),
            ("opaque-native".to_string(), NATIVE_CREATION),
        )]);
        let row_creations = HashMap::from([(B2_PID, B2_CREATION)]);
        let synthesized = super::WindowsSynthesizedRows {
            total: 2,
            rows: HashMap::from([(
                1,
                (
                    SID.to_string(),
                    NATIVE_PID,
                    "opaque-native".to_string(),
                    NATIVE_CREATION,
                ),
            )]),
            ..Default::default()
        };
        let snapshot = serde_json::json!({"sessions": [
            {
                "id": SID, "agentType": "opencode", "pid": B2_PID,
                "title": "别的终端标题", "lastMessage": "别的终端摘要"
            },
            {
                "id": SID, "agentType": "opencode", "pid": NATIVE_PID,
                "title": null, "lastMessage": null
            }
        ]});
        let tagged =
            super::tag_windows_window_identities(snapshot, &keys, &row_creations, &synthesized)
                .unwrap();
        let sessions = tagged["sessions"].as_array().expect("sessions 数组");
        assert_eq!(sessions.len(), 2, "两行都必须保留: {tagged}");
        let b2 = sessions
            .iter()
            .find(|s| s["pid"].as_u64() == Some(u64::from(B2_PID)))
            .expect("B2 行必须保留");
        assert!(
            b2.get("windowIdentity").is_none(),
            "同 SID 的 B2 行不得冒认原生身份: {tagged}"
        );
        assert_eq!(
            b2["windowCreation"].as_u64(),
            Some(B2_CREATION),
            "B2 行只带自己的冻结代际"
        );
        assert_eq!(b2["title"].as_str(), Some("别的终端标题"));
        let native = sessions
            .iter()
            .find(|s| s["pid"].as_u64() == Some(u64::from(NATIVE_PID)))
            .expect("原生卡必须在场");
        assert_eq!(native["windowIdentity"].as_str(), Some("opaque-native"));
        assert_eq!(native["windowCreation"].as_u64(), Some(NATIVE_CREATION));
        assert!(
            native["title"].is_null(),
            "原生卡不得继承默认库标题: {tagged}"
        );
        assert!(
            native["lastMessage"].is_null(),
            "原生卡不得继承默认库摘要: {tagged}"
        );
    }

    /// 同 SID + 同 PID 的旧扫描行与合成卡并存：逐行来源只命中合成卡所在下标，
    /// 旧行即使键完全一致也不得打上原生身份。
    #[test]
    fn same_sid_same_pid_old_row_never_receives_native_identity() {
        const SID: &str = "ses_same_sid_pid_rows";
        const PID: u32 = 6301;
        const OLD_CREATION: u64 = 133_700_000_000_000_301;
        const NATIVE_CREATION: u64 = 133_700_000_000_000_302;
        let keys = HashMap::from([(
            (SID.to_string(), PID),
            ("opaque-native".to_string(), NATIVE_CREATION),
        )]);
        let row_creations = HashMap::from([(PID, OLD_CREATION)]);
        let synthesized = super::WindowsSynthesizedRows {
            total: 2,
            rows: HashMap::from([(
                1,
                (
                    SID.to_string(),
                    PID,
                    "opaque-native".to_string(),
                    NATIVE_CREATION,
                ),
            )]),
            ..Default::default()
        };
        let snapshot = serde_json::json!({"sessions": [
            {
                "id": SID, "agentType": "opencode", "pid": PID,
                "title": "旧扫描行标题", "lastMessage": "旧扫描行摘要"
            },
            {
                "id": SID, "agentType": "opencode", "pid": PID,
                "title": null, "lastMessage": null
            }
        ]});
        let tagged =
            super::tag_windows_window_identities(snapshot, &keys, &row_creations, &synthesized)
                .unwrap();
        let sessions = tagged["sessions"].as_array().expect("sessions 数组");
        assert_eq!(sessions.len(), 2, "两行都必须保留: {tagged}");
        let old_row = &sessions[0];
        assert!(
            old_row.get("windowIdentity").is_none(),
            "旧扫描行不得借用同键合成卡身份: {tagged}"
        );
        assert_eq!(
            old_row["windowCreation"].as_u64(),
            Some(OLD_CREATION),
            "旧扫描行只带自己的冻结代际"
        );
        assert_eq!(old_row["title"].as_str(), Some("旧扫描行标题"));
        let native = &sessions[1];
        assert_eq!(native["windowIdentity"].as_str(), Some("opaque-native"));
        assert_eq!(native["windowCreation"].as_u64(), Some(NATIVE_CREATION));
        assert!(native["title"].is_null(), "合成卡不得继承同键旧行标题");
    }

    /// 旧行单独传入且没有逐行来源时不得打标；来源与行数错位时返回错误，
    /// 绝不把错位结果降级成裸 SID 或补造身份。
    #[test]
    fn old_row_without_provenance_is_not_tagged_and_misalignment_is_rejected() {
        const SID: &str = "ses_old_row_no_source";
        const PID: u32 = 6401;
        const OLD_CREATION: u64 = 133_700_000_000_000_401;
        let keys = HashMap::from([(
            (SID.to_string(), PID),
            ("opaque-native".to_string(), OLD_CREATION),
        )]);
        let row_creations = HashMap::from([(PID, OLD_CREATION)]);
        let row = serde_json::json!({"sessions": [
            { "id": SID, "agentType": "opencode", "pid": PID, "title": "旧行" }
        ]});
        // 对齐但无合成来源：旧行保留自己的代际，绝不附身份。
        let aligned = super::tag_windows_window_identities(
            row.clone(),
            &keys,
            &row_creations,
            &super::WindowsSynthesizedRows {
                total: 1,
                rows: HashMap::new(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            aligned["sessions"][0].get("windowIdentity").is_none(),
            "无逐行来源的旧行不得打原生身份: {aligned}"
        );
        assert_eq!(aligned["sessions"][0]["windowCreation"], OLD_CREATION);
        assert_eq!(aligned["sessions"][0]["title"], "旧行");
        // 来源记录与行数不符：返回错误，不降级成裸 SID。
        let misaligned = super::tag_windows_window_identities(
            row,
            &keys,
            &row_creations,
            &super::WindowsSynthesizedRows {
                total: 2,
                rows: HashMap::new(),
                ..Default::default()
            },
        );
        assert!(misaligned.is_err(), "来源错位必须返回错误");
    }

    /// 软归档（看板叉）隐藏同 SID 的 B2 扫描行时，已核验的原生窗口卡必须保留：
    /// 生产顺序是「先隐藏过滤扫描行，再追加逐窗卡」，原生卡不参与 SID 隐藏。
    #[cfg(windows)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn hidden_b2_row_keeps_the_verified_native_card() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let _guard = board_observation_guard();
        const SID: &str = "ses_hidden_b2_native_kept";
        const BOOT: &str = "board-hidden-native";
        const FIXTURE_VERSION: u64 = 117;
        let pid = std::process::id();
        let creation = crate::services::opencode_native::process_creation(pid)
            .expect("本测试进程必须可取得 FILETIME");
        let home = tempfile::tempdir().expect("临时 home 必须可建");
        let home_path = home.path().to_path_buf();
        let registration_dir =
            crate::monitor::opencode_observation::registration_dir_for(&home_path);
        std::fs::create_dir_all(&registration_dir).expect("登记目录必须可建");
        let registration_path = registration_dir.join(format!("{pid}.json"));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("mock 观察者必须可监听回环");
        let port = listener.local_addr().expect("mock 端口必须可读").port();
        std::fs::write(
            &registration_path,
            serde_json::json!({ "pid": pid, "boot": BOOT, "port": port, "at": 1 }).to_string(),
        )
        .expect("登记必须可写");
        let pid_for_server = pid;
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let mut head = Vec::new();
                let mut chunk = [0u8; 1024];
                loop {
                    match sock.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            head.extend_from_slice(&chunk[..n]);
                            if head.windows(4).any(|window| window == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let body = if head.starts_with(b"GET /health ") {
                    serde_json::json!({ "pid": pid_for_server, "boot": BOOT }).to_string()
                } else {
                    serde_json::json!({
                        "pid": pid_for_server,
                        "boot": BOOT,
                        "route": {
                            "type": "session",
                            "sessionID": SID,
                            "directory": r"C:\proj-hidden"
                        }
                    })
                    .to_string()
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(), body
                );
                let _ = sock.write_all(response.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });
        let hub = std::sync::Arc::new(crate::services::opencode_native::NativeHub::with_sources(
            crate::remote::pairing::DeviceStore::memory(),
            crate::services::opencode_native::types::DiscoveryInput {
                state_file: home_path.join("service.json"),
                home: home_path.clone(),
            },
            std::sync::Arc::new(|pid: u32| {
                let pid = sysinfo::Pid::from_u32(pid);
                let mut system = sysinfo::System::new();
                system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
                let process = system.process(pid)?;
                i64::try_from(process.start_time()).ok()?.checked_mul(1000)
            }),
            None,
            None,
        ));
        crate::monitor::opencode_observation::collect_once_in_for_tests(&home_path).await;
        server.abort();
        let _ = server.await;
        assert_eq!(
            hub.windows_opened_sessions(None).len(),
            1,
            "前置：必须已采到一扇核验窗口"
        );

        let mut hidden_row = board_session(SID, pid, AgentType::OpenCode);
        hidden_row.title = Some("被归档的 B2 标题".into());
        hidden_row.last_message = Some("被归档的 B2 摘要".into());
        let seeded = crate::adapter::scan_bus::RemoteSessionSnapshot {
            data: crate::session::SessionsResponse {
                sessions: vec![hidden_row],
                total_count: 1,
                waiting_count: 0,
            },
            window_creations: HashMap::from([(pid, creation)]),
            version: FIXTURE_VERSION,
        };
        let state = std::sync::Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: Vec::new(),
                total_count: 0,
                waiting_count: 0,
            }),
            board_snapshot_source: Some(Box::new(move || seeded.clone())),
            fresh_session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: Vec::new(),
                total_count: 0,
                waiting_count: 0,
            }),
            pairing_counter: Box::new(Vec::new),
            // 叉掉的就是这张卡：扫描行按 SID 隐藏，原生窗口卡仍须在场。
            board_hidden_ids: Box::new(|| vec![SID.to_string()]),
            board_hidden_hide: std::sync::Arc::new(|_| 0),
            board_hidden_unhide: std::sync::Arc::new(|_| 0),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            store: crate::remote::pairing::DeviceStore::memory(),
            host_source: Box::new(|| serde_json::json!({})),
            message_source: Box::new(|_, _, _| Err("unused".into())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: std::sync::Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".into())),
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            resume_spawner: std::sync::Arc::new(|_| Ok(())),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_| 0),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            create_hub: std::sync::Arc::new(crate::remote::server::CreateTaskHub::stub()),
            home_source: Box::new(|| None),
            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
            dsh_auto_adapt_source: std::sync::Arc::new(|| false),
            desktop_language: Default::default(),
            opencode_native: hub,
        });

        let response = super::sessions(axum::extract::State(state.clone())).await;
        let response = axum::response::IntoResponse::into_response(response);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("GET 响应体必须可读");
        let snapshot: serde_json::Value = serde_json::from_slice(&body).expect("GET 必须是 JSON");
        let cards = snapshot["sessions"].as_array().expect("sessions 数组");
        assert_eq!(
            cards.len(),
            1,
            "被隐藏的 B2 行必须消失，只留原生卡: {snapshot}"
        );
        let card = &cards[0];
        assert_eq!(card["id"], SID);
        assert_eq!(card["pid"], pid);
        assert!(
            card["windowIdentity"].is_string(),
            "原生卡身份必须保留: {snapshot}"
        );
        assert_eq!(card["windowCreation"], creation);
        assert!(
            card["title"].is_null(),
            "隐藏的 B2 标题不得迁入原生卡: {snapshot}"
        );
        assert!(
            card["lastMessage"].is_null(),
            "隐藏的 B2 摘要不得迁入原生卡: {snapshot}"
        );
        assert_eq!(snapshot["totalCount"], 1);
    }

    fn owners(entries: &[(&str, u32, u64)]) -> WindowsWindowOwners {
        let mut owners = WindowsWindowOwners::new();
        for (id, pid, creation) in entries {
            owners
                .entry((id.to_string(), *pid))
                .or_default()
                .push(*creation);
        }
        owners
    }

    fn row_creations(entries: &[(u32, u64)]) -> HashMap<u32, u64> {
        entries.iter().copied().collect()
    }

    /// 集成级看板路径：真实观察注册表 + 生产 windows_mobile_snapshot + SSE 分流。
    /// 同 SID 同 PID 的旧代际失效后不得回流裸 SID；新代际裸终端保留；迟到旧
    /// 跃迁仍按 seen 抑制；远控关开不清 seen，重开首帧继续正确分流。
    #[cfg(windows)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn mobile_snapshot_and_sse_follow_frozen_same_pid_generations() {
        use futures::StreamExt as _;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let _guard = board_observation_guard();
        const SID: &str = "ses_same_pid_reuse";
        const BOOT: &str = "board-generation-old";
        let pid = std::process::id();
        let creation = crate::services::opencode_native::process_creation(pid)
            .expect("本测试进程必须可取得 FILETIME");
        let home = tempfile::tempdir().expect("临时 home 必须可建");
        let home_path = home.path().to_path_buf();
        let registration_dir =
            crate::monitor::opencode_observation::registration_dir_for(&home_path);
        std::fs::create_dir_all(&registration_dir).expect("登记目录必须可建");
        let registration_path = registration_dir.join(format!("{pid}.json"));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("mock 观察者必须可监听回环");
        let port = listener.local_addr().expect("mock 端口必须可读").port();
        std::fs::write(
            &registration_path,
            serde_json::json!({ "pid": pid, "boot": BOOT, "port": port, "at": 1 }).to_string(),
        )
        .expect("登记必须可写");
        let pid_for_server = pid;
        let home_for_server = home_path.clone();
        let server = tokio::spawn(async move {
            let pid = pid_for_server;
            let home_path = home_for_server;
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let mut head = Vec::new();
                let mut chunk = [0u8; 1024];
                loop {
                    match sock.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            head.extend_from_slice(&chunk[..n]);
                            if head.windows(4).any(|window| window == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let body = if head.starts_with(b"GET /health ") {
                    serde_json::json!({ "pid": pid, "boot": BOOT }).to_string()
                } else {
                    serde_json::json!({
                        "pid": pid,
                        "boot": BOOT,
                        "route": {
                            "type": "session",
                            "sessionID": SID,
                            "directory": home_path.to_string_lossy()
                        }
                    })
                    .to_string()
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(), body
                );
                let _ = sock.write_all(response.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });
        // 采集稍后进行：先在本用例自己的隔离 hub 上验「未观察基线」，否则第一步
        // 就已经带着窗口观察，所谓基线不成立。

        let hub = std::sync::Arc::new(crate::services::opencode_native::NativeHub::with_sources(
            crate::remote::pairing::DeviceStore::memory(),
            // 观察采集与看板必须指向同一个临时根；用生产 HOME 的 hub 永远看不到
            // 本夹具写进 tempdir 的登记文件（曾导致整例在首帧断言处失败）。
            crate::services::opencode_native::types::DiscoveryInput {
                state_file: home_path.join("service.json"),
                home: home_path.clone(),
            },
            std::sync::Arc::new(|pid: u32| {
                // ProcessFact 是 sysinfo 毫秒启动锚（与发现链同口径），不是 FILETIME；
                // 这里的 pid 都来自真实活进程，直接走同一事实实现。
                let pid = sysinfo::Pid::from_u32(pid);
                let mut system = sysinfo::System::new();
                system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
                let process = system.process(pid)?;
                i64::try_from(process.start_time()).ok()?.checked_mul(1000)
            }),
            None,
            None,
        ));
        let scan = move || crate::session::SessionsResponse {
            sessions: vec![board_session(SID, pid, AgentType::OpenCode)],
            total_count: 1,
            waiting_count: 0,
        };
        // 在调用 events() 前显式播种看板源；版本、行与代际均来自夹具，绝不等待
        // 或补扫。播种行在用例中段换成“同 SID 新终端”那一代——旧原生窗口的登记
        // 已删除，只剩这一代合法在场的终端行可以出板。
        const FIXTURE_VERSION: u64 = 73;
        let board_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let board_calls_for_source = std::sync::Arc::clone(&board_calls);
        let seeded_rows = std::sync::Arc::new(std::sync::Mutex::new(scan()));
        let seeded_rows_for_source = std::sync::Arc::clone(&seeded_rows);
        let seeded_creations =
            std::sync::Arc::new(std::sync::Mutex::new(HashMap::from([(pid, creation)])));
        let seeded_creations_for_source = std::sync::Arc::clone(&seeded_creations);
        let state = std::sync::Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new(scan),
            board_snapshot_source: Some(Box::new(move || {
                board_calls_for_source.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                crate::adapter::scan_bus::RemoteSessionSnapshot {
                    data: seeded_rows_for_source
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone(),
                    window_creations: seeded_creations_for_source
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone(),
                    version: FIXTURE_VERSION,
                }
            })),
            fresh_session_source: Box::new(scan),
            pairing_counter: Box::new(Vec::new),
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0),
            board_hidden_unhide: std::sync::Arc::new(|_| 0),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            store: crate::remote::pairing::DeviceStore::memory(),
            host_source: Box::new(|| serde_json::json!({})),
            message_source: Box::new(|_, _, _| Err("unused".into())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: std::sync::Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".into())),
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            resume_spawner: std::sync::Arc::new(|_| Ok(())),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_| 0),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            create_hub: std::sync::Arc::new(crate::remote::server::CreateTaskHub::stub()),
            home_source: Box::new(|| None),
            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
            dsh_auto_adapt_source: std::sync::Arc::new(|| false),
            desktop_language: Default::default(),
            opencode_native: hub,
        });

        // 没有观察时合法新终端必须原样保留；有观察后同代际扫描行才让位。
        let (unobserved, unobserved_keys, _, _) =
            super::windows_mobile_snapshot(&state, scan(), &HashMap::new());
        assert_eq!(unobserved.sessions.len(), 1, "未观察窗口的 B2 入口必须保留");
        assert!(unobserved_keys.is_empty());
        assert!(
            state.opencode_native.windows_seen_windows().is_empty(),
            "未观察基线不得登记任何 seen 代际"
        );

        // 现在才让观察采集落进同一个临时根；此后看板才应出现逐窗原生卡。
        crate::monitor::opencode_observation::collect_once_in_for_tests(&home_path).await;
        server.abort();
        let _ = server.await;

        // 冻结身份：pid → 本测试进程的 FILETIME（模拟发布快照时冻结的那份）。
        let frozen = HashMap::from([(pid, creation)]);
        let (snapshot, keys, row_creations, synthesized) =
            super::windows_mobile_snapshot(&state, scan(), &frozen);
        assert!(
            state.opencode_native.windows_seen_windows().is_empty(),
            "构造快照不得登记 seen"
        );
        let value = serde_json::to_value(snapshot).unwrap();
        let mut misaligned = value.clone();
        misaligned["sessions"] = serde_json::json!([]);
        assert!(super::tag_windows_window_identities(
            misaligned,
            &keys,
            &row_creations,
            &synthesized
        )
        .is_err());
        assert!(
            state.opencode_native.windows_seen_windows().is_empty(),
            "错位不得登记 seen"
        );
        let first =
            super::tag_windows_window_identities(value, &keys, &row_creations, &synthesized)
                .unwrap();
        // 无逐行来源的独立行：即使键与某个已合成窗口一致也不得打标。
        let naked = super::tag_windows_window_identities(
            serde_json::json!({"sessions":[{
                "id":"ses-other", "agentType":"opencode", "pid":pid,
                "status":"idle", "windowIdentity":"must-not-survive"
            }]}),
            &keys,
            &row_creations,
            &super::WindowsSynthesizedRows {
                total: 1,
                rows: HashMap::new(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            naked["sessions"][0].get("windowIdentity").is_none(),
            "非原生行不得附身份或残留旧身份: {naked}"
        );
        let other_tool = super::tag_windows_window_identities(
            serde_json::json!({"sessions":[{
                "id":SID, "agentType":"claude", "pid":pid
            }]}),
            &keys,
            &row_creations,
            &super::WindowsSynthesizedRows {
                total: 1,
                rows: HashMap::new(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(other_tool["sessions"][0].get("windowIdentity").is_none());
        let cards = first["sessions"].as_array().expect("看板 cards");
        assert_eq!(cards.len(), 1, "同代际扫描行让位，只留逐窗原生卡: {first}");
        assert_eq!(cards[0]["pid"], pid);
        assert!(cards[0]["windowIdentity"].is_string());
        assert_eq!(
            cards[0]["windowCreation"], creation,
            "合成卡必须带同一 FILETIME"
        );
        assert!(
            cards[0]["title"].is_null(),
            "合成卡不得继承扫描行标题: {first}"
        );
        assert_eq!(
            naked["sessions"][0]["windowCreation"], creation,
            "裸行也须带捕获的 FILETIME"
        );
        assert!(
            other_tool["sessions"][0].get("windowCreation").is_none(),
            "其它工具 wire 不变"
        );
        // 直接打标不发布；通过真实 GET 成功发布后才登记 seen。
        assert!(state.opencode_native.windows_seen_windows().is_empty());
        let published = axum::response::IntoResponse::into_response(
            super::sessions(axum::extract::State(state.clone())).await,
        );
        assert_eq!(published.status(), axum::http::StatusCode::OK);
        assert_eq!(
            state.opencode_native.windows_seen_windows()[&(SID.to_owned(), pid)],
            vec![creation],
            "seen 必须记录观察产出的 FILETIME，而非 sysinfo 毫秒"
        );

        // 旧观察退出：同 SID 同 pid 的扫描行仍属于已发布旧代际，不得退回裸 SID。
        std::fs::remove_file(&registration_path).unwrap();
        let (stale, stale_keys, _, stale_synthesized) =
            super::windows_mobile_snapshot(&state, scan(), &frozen);
        assert!(
            stale.sessions.is_empty(),
            "失效原生卡不得回流裸 SID: {stale:?}"
        );
        assert!(stale_keys.is_empty());
        let tagged_stale = super::tag_windows_window_identities(
            serde_json::to_value(stale).unwrap(),
            &stale_keys,
            &HashMap::new(),
            &stale_synthesized,
        )
        .unwrap();
        assert_eq!(tagged_stale["sessions"], serde_json::json!([]));
        let seen = state.opencode_native.windows_seen_windows();
        assert!(seen[&(SID.to_owned(), pid)].contains(&creation));
        // 合法新终端：同 SID 新 pid 的扫描行继续保留并能被 SSE 更新。pid 与创建
        // 时刻都由夹具显式声明，不拿 pid+1 冒充一个必然存在的进程。
        let new_pid = pid.wrapping_add(1);
        let new_creation = creation + 10;
        crate::services::opencode_native::set_process_creation_for_tests(new_pid, new_creation);
        let mut new_scan = scan();
        new_scan.sessions[0].pid = new_pid;
        // 新终端（pid 复用后的新进程）也有自己冻结的创建时刻：地图里必须有它，
        // 否则「合法新终端必须带自己的 FILETIME」这条断言无从成立。
        let mut new_frozen = frozen.clone();
        new_frozen.insert(new_pid, new_creation);
        let (new_snapshot, new_keys, new_row_creations, new_synthesized) =
            super::windows_mobile_snapshot(&state, new_scan.clone(), &new_frozen);
        assert_eq!(new_snapshot.sessions.len(), 1, "同 SID 新 pid 必须保留");
        assert_eq!(new_snapshot.sessions[0].pid, new_pid);
        assert!(new_keys.is_empty());
        let tagged_new = super::tag_windows_window_identities(
            serde_json::to_value(new_snapshot).unwrap(),
            &new_keys,
            &new_row_creations,
            &new_synthesized,
        )
        .unwrap();
        assert!(tagged_new["sessions"][0].get("windowIdentity").is_none());
        assert!(
            tagged_new["sessions"][0].get("windowCreation").is_some(),
            "合法新终端必须携带自己的 FILETIME，不能套旧代际"
        );
        let new_terminal_transition = crate::remote::watcher::TransitionEvent {
            session_id: SID.into(),
            agent_type: "opencode".into(),
            from: "idle".into(),
            to: "waiting".into(),
            project_name: "proj".into(),
            last_message: Some("new-terminal".into()),
            flap_from_subagent_activity: false,
            dsh_instance_id: None,
            pid: Some(new_pid),
            window_creation: Some(new_creation),
            snapshot_version: None,
            ts: 1,
        };
        assert!(!super::should_suppress_windows_transition(
            SID,
            new_pid,
            new_terminal_transition.window_creation,
            &owners(&[]),
            &seen
        ));

        // 迟到旧跃迁：事件携带旧 FILETIME，fresh 已空但 seen 仍能抑制。
        let late = crate::remote::watcher::TransitionEvent {
            session_id: SID.into(),
            agent_type: "opencode".into(),
            from: "idle".into(),
            to: "waiting".into(),
            project_name: "proj".into(),
            last_message: None,
            flap_from_subagent_activity: false,
            dsh_instance_id: None,
            pid: Some(pid),
            window_creation: Some(creation),
            snapshot_version: None,
            ts: 1,
        };
        assert!(super::should_suppress_windows_transition(
            SID,
            pid,
            late.window_creation,
            &owners(&[]),
            &seen
        ));
        // 同 SID 同 pid 的新代际事件不得被旧 seen 误抑制。
        assert!(!super::should_suppress_windows_transition(
            SID,
            pid,
            Some(creation + 1),
            &owners(&[]),
            &seen
        ));

        // 模拟远控重连后的首帧：pause 只停上游、不清 seen；下一次 snapshot 必须继续
        // 按已发布的旧代际分流，不能因生命周期切换丢失身份。
        state.opencode_native.pause();
        assert!(
            state.opencode_native.windows_seen_windows()[&(SID.to_owned(), pid)]
                .contains(&creation),
            "pause 不得清 seen"
        );
        let (reopened, reopened_keys, _, _) =
            super::windows_mobile_snapshot(&state, scan(), &frozen);
        assert!(
            reopened.sessions.is_empty(),
            "远控重开首帧仍应抑制旧代际裸行"
        );
        assert!(reopened_keys.is_empty());
        let seen = state.opencode_native.windows_seen_windows();
        assert_eq!(
            seen[&(SID.to_owned(), pid)],
            vec![creation],
            "pause/重开首帧不得清空或改写旧代际"
        );

        // 首帧播种到仍合法在场的“同 SID 新终端”那一代：旧原生窗口已失效，
        // 裸旧行必须继续被抑制，新终端则携带自己的代际出板。
        *seeded_rows.lock().unwrap_or_else(|e| e.into_inner()) = new_scan.clone();
        *seeded_creations.lock().unwrap_or_else(|e| e.into_inner()) = new_frozen.clone();
        let seeded_pid = new_pid;
        let seeded_creation = new_creation;

        // GET /sessions 与 SSE 首帧都必须只消费这份播种源。
        let get_response = super::sessions(axum::extract::State(state.clone())).await;
        let get_response = axum::response::IntoResponse::into_response(get_response);
        let get_body = axum::body::to_bytes(get_response.into_body(), usize::MAX)
            .await
            .expect("GET 响应体必须可读");
        let get_snapshot: serde_json::Value =
            serde_json::from_slice(&get_body).expect("GET 必须是 JSON");
        assert_eq!(
            get_snapshot["sessions"].as_array().map(Vec::len),
            Some(1),
            "GET 会话必须来自播种源"
        );
        assert_eq!(get_snapshot["sessions"][0]["id"], SID);
        assert_eq!(get_snapshot["sessions"][0]["pid"], seeded_pid);
        assert_eq!(
            get_snapshot["sessions"][0]["windowCreation"], seeded_creation,
            "GET 创建身份必须来自夹具播种的那一代"
        );
        assert_eq!(
            board_calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "两次 GET 应各消费一次播种源"
        );

        let response = super::events(
            axum::extract::State(state.clone()),
            axum::http::HeaderMap::new(),
        )
        .await;
        // events() 已在返回 stream 前完成订阅与首帧快照计算；这里发事件不会丢在
        // subscribe 之前的窗口，随后逐帧消费真实 SSE 分流结果。首帧只消费播种源，
        // 不读写全局扫描总线。
        let mut late_emitted = late;
        late_emitted.last_message = Some("late-old-generation".into());
        state.watcher_tx.send(late_emitted).unwrap();
        state.watcher_tx.send(new_terminal_transition).unwrap();
        let mut fresh_event = crate::remote::watcher::TransitionEvent {
            session_id: SID.into(),
            agent_type: "opencode".into(),
            from: "idle".into(),
            to: "waiting".into(),
            project_name: "proj".into(),
            last_message: Some("new-generation".into()),
            flap_from_subagent_activity: false,
            dsh_instance_id: None,
            pid: Some(pid),
            window_creation: Some(creation + 1),
            snapshot_version: None,
            ts: 2,
        };
        state.watcher_tx.send(fresh_event.clone()).unwrap();
        // None 身份事件也必须被抑制，不能占一个 transition 帧。
        fresh_event.window_creation = None;
        fresh_event.last_message = Some("unknown-generation".into());
        state.watcher_tx.send(fresh_event).unwrap();

        let mut body = axum::response::IntoResponse::into_response(response)
            .into_body()
            .into_data_stream();
        let mut emitted = Vec::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let text = String::from_utf8_lossy(&emitted);
            if text.contains("event: snapshot")
                && text.contains("new-terminal")
                && text.contains("new-generation")
            {
                // 新事件已到：再排空当前缓冲，确保末尾 None 身份事件也被分流。
                tokio::task::yield_now().await;
                break;
            }
            let Some(now) = deadline.checked_duration_since(tokio::time::Instant::now()) else {
                break;
            };
            let Some(chunk) = tokio::time::timeout(now, body.next()).await.ok().flatten() else {
                break;
            };
            emitted.extend_from_slice(&chunk.expect("SSE chunk"));
        }
        // 迟到旧事件与 None 身份事件都不占 transition 帧。
        let text = String::from_utf8_lossy(&emitted);
        assert!(
            !text.contains("late-old-generation"),
            "迟到旧跃迁必须抑制: {text}"
        );
        assert!(
            !text.contains("unknown-generation"),
            "None 身份跃迁必须抑制: {text}"
        );
        assert!(
            text.contains("event: snapshot"),
            "SSE 首帧必须是快照: {text}"
        );
        let snapshot_text = text
            .split_once("event: snapshot\r\n")
            .map(|(_, rest)| rest)
            .or_else(|| text.split_once("event: snapshot\n").map(|(_, rest)| rest))
            .and_then(|rest| rest.split_once("data: ").map(|(_, data)| data))
            .and_then(|data| {
                data.split_once("\r\n\r\n")
                    .or_else(|| data.split_once("\n\n"))
            })
            .map(|(json, _)| json)
            .expect("SSE 首帧必须是可解析 JSON");
        let snapshot: serde_json::Value =
            serde_json::from_str(snapshot_text).expect("SSE 首帧必须是可解析 JSON");
        assert_eq!(
            snapshot["version"], FIXTURE_VERSION,
            "版本必须来自夹具: {snapshot}"
        );
        let first_cards = snapshot["sessions"].as_array().expect("首帧会话数组");
        assert_eq!(first_cards.len(), 1, "会话内容必须来自夹具: {snapshot}");
        assert_eq!(first_cards[0]["id"], SID);
        assert_eq!(first_cards[0]["pid"], seeded_pid);
        assert_eq!(
            first_cards[0]["windowCreation"], seeded_creation,
            "创建身份必须来自夹具播种的那一代"
        );
        assert!(
            first_cards[0].get("windowIdentity").is_none(),
            "新终端不是合成原生卡，不得带 windowIdentity：{snapshot}"
        );
        assert_eq!(
            board_calls.load(std::sync::atomic::Ordering::SeqCst),
            3,
            "两次 GET 与一次 events 调用应各消费一次播种源"
        );
        assert!(
            text.contains("new-generation"),
            "同 pid 新代际跃迁必须下发: {text}"
        );
        assert!(
            text.contains("new-terminal"),
            "同 SID 新 pid 跃迁必须下发: {text}"
        );
        assert_eq!(
            text.matches("event: transition").count(),
            2,
            "只放行两个新代际: {text}"
        );
        drop(body);
    }

    /// 未装观察器 / 原生关闭：没有任何窗口证据时，B2 终端行与其它工具行全部保留。
    #[test]
    fn b2_rows_survive_when_no_windows_are_observed() {
        let mut sessions = vec![
            board_session("ses-b2", 100, AgentType::OpenCode),
            board_session("ses-claude", 101, AgentType::Claude),
        ];
        retain_b2_board_rows(
            &mut sessions,
            &row_creations(&[(100, 11), (101, 12)]),
            &owners(&[]),
            &owners(&[]),
        );
        assert_eq!(sessions.len(), 2, "无窗口证据时不得过滤 B2 入口");
    }

    /// 同 SID 的新终端（不同 pid）必须保留；同一 pid 的新进程代际（pid 复用）也保留。
    #[test]
    fn same_sid_new_terminal_and_pid_reuse_survive() {
        let mut sessions = vec![
            board_session("ses-same", 200, AgentType::OpenCode),
            board_session("ses-same", 201, AgentType::OpenCode),
            board_session("ses-claude", 202, AgentType::Claude),
        ];
        // fresh 只覆盖 200 这一代；201 是同 SID 的另一进程。
        let fresh = owners(&[("ses-same", 200, 1001)]);
        retain_b2_board_rows(
            &mut sessions,
            &row_creations(&[(200, 1001), (201, 1002), (202, 1003)]),
            &fresh,
            &owners(&[]),
        );
        assert_eq!(sessions.len(), 2, "只替换同一进程代际的行: {sessions:?}");
        assert!(
            sessions.iter().any(|s| s.pid == 201),
            "同 SID 新终端必须保留"
        );
        assert!(sessions.iter().any(|s| s.pid == 202));
    }

    /// 失效原生窗口：同一进程代际的扫描行不得退回裸 SID；pid 复用的新进程不受影响。
    #[test]
    fn stale_window_blocks_only_its_own_process_generation() {
        let mut sessions = vec![board_session("ses-native", 300, AgentType::OpenCode)];
        // seen 记录的是旧代际；当前行自带新代际 ⇒ 视为 pid 复用，保留。
        let seen = owners(&[("ses-native", 300, 1001)]);
        retain_b2_board_rows(
            &mut sessions,
            &row_creations(&[(300, 1002)]),
            &owners(&[]),
            &seen,
        );
        assert_eq!(sessions.len(), 1, "pid 复用的新代际必须保留: {sessions:?}");

        // 同一代际则必须剔除（不得补位成裸 SID）。
        let mut same = vec![board_session("ses-native", 300, AgentType::OpenCode)];
        retain_b2_board_rows(
            &mut same,
            &row_creations(&[(300, 1001)]),
            &owners(&[]),
            &seen,
        );
        assert!(same.is_empty(), "失效窗口的同一代际不得回流裸 SID");

        // 旧扫描行没有冻结身份时保留，不能按 pid 当前值补身份后误删。
        let mut legacy = vec![board_session("ses-native", 300, AgentType::OpenCode)];
        retain_b2_board_rows(&mut legacy, &row_creations(&[]), &owners(&[]), &seen);
        assert_eq!(legacy.len(), 1, "缺代际证据的旧行不得被重查 pid 误删");
    }

    /// 跃迁分流：同 SID 的新终端跃迁保留；同代际/缺身份的原生窗口跃迁抑制。
    #[test]
    fn transitions_follow_process_generation_not_sid() {
        let fresh = owners(&[("ses-native", 100, 1001)]);
        assert!(
            should_suppress_windows_transition("ses-native", 100, Some(1001), &fresh, &owners(&[])),
            "同代际窗口跃迁必须抑制"
        );
        assert!(
            should_suppress_windows_transition("ses-native", 100, None, &fresh, &owners(&[])),
            "缺创建时刻的 OpenCode 跃迁无法确认归属，必须抑制"
        );
        // 同 SID、不同 pid：不是同一代际，必须下发。
        assert!(
            !should_suppress_windows_transition(
                "ses-native",
                101,
                Some(1002),
                &fresh,
                &owners(&[])
            ),
            "同 SID 的另一进程跃迁必须下发"
        );
        // 同 SID 同 PID 但事件冻结的是新代际：必须下发，不能按当前 pid 误抑制。
        assert!(
            !should_suppress_windows_transition(
                "ses-native",
                100,
                Some(1003),
                &fresh,
                &owners(&[])
            ),
            "pid 复用的新代际跃迁必须下发"
        );
        // 迟到旧事件仍能命中 seen 的多代际记录，不得因 fresh 已换代而误发。
        let seen = owners(&[("ses-native", 100, 1001), ("ses-native", 100, 1002)]);
        assert!(
            should_suppress_windows_transition("ses-native", 100, Some(1001), &owners(&[]), &seen),
            "迟到旧窗口跃迁必须按 seen 冻结代际抑制"
        );
    }

    /// Task 2 RED：同 SID + 同 PID 但**冻结创建时刻不同**的两代，旧代已在 seen 里。
    /// GET /sessions 与 SSE 首帧的原生卡不得携带任何扫描行展示字段：
    /// 同 SID 同 PID、旧代/当前代两轮播种的标题与摘要都必须为 null。
    /// 窗口代际只决定身份与是否出卡，默认库内容不得冒充原生卡。
    ///
    /// 隔离：观察与 seen 都进本用例自己的 hub + temp 登记根，快照由
    /// board_snapshot_source 在订阅前显式播种；解析真实 GET 响应体与真实 SSE 首帧
    /// 的 JSON 卡牌断言，无 sleep / 无真实 home/config / 无隧道 / 无 GUI / 无 commit。
    #[cfg(windows)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn task2_get_and_sse_first_frame_do_not_leak_old_generation_metadata() {
        use futures::StreamExt as _;
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let _guard = board_observation_guard();
        const SID: &str = "ses_task2_same_sid_same_pid";
        const NEW_BOOT: &str = "task2-generation-new";
        const FIXTURE_VERSION: u64 = 91;
        let pid = std::process::id();
        let new_creation = crate::services::opencode_native::process_creation(pid)
            .expect("current test process creation");
        let old_creation = new_creation.checked_sub(1).expect("older generation");
        let home = tempfile::tempdir().expect("临时登记根必须可建");
        let home_path = home.path().to_path_buf();
        let registration_dir =
            crate::monitor::opencode_observation::registration_dir_for(&home_path);
        std::fs::create_dir_all(&registration_dir).expect("登记目录必须可建");
        let registration_path = registration_dir.join(format!("{pid}.json"));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("mock 观察者必须可监听回环");
        let port = listener.local_addr().expect("mock 端口必须可读").port();
        std::fs::write(
            &registration_path,
            serde_json::json!({ "pid": pid, "boot": NEW_BOOT, "port": port, "at": 1 }).to_string(),
        )
        .expect("新代际登记必须可写");

        let pid_for_server = pid;
        let server = tokio::spawn(async move {
            let pid = pid_for_server;
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let mut head = Vec::new();
                let mut chunk = [0u8; 1024];
                loop {
                    match sock.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            head.extend_from_slice(&chunk[..n]);
                            if head.windows(4).any(|window| window == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let body = if head.starts_with(b"GET /health ") {
                    serde_json::json!({ "pid": pid, "boot": NEW_BOOT }).to_string()
                } else {
                    serde_json::json!({
                        "pid": pid,
                        "boot": NEW_BOOT,
                        "route": {
                            "type": "session",
                            "sessionID": SID,
                            "directory": r"C:\proj-task2"
                        }
                    })
                    .to_string()
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(), body
                );
                let _ = sock.write_all(response.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });

        let hub = std::sync::Arc::new(crate::services::opencode_native::NativeHub::with_sources(
            crate::remote::pairing::DeviceStore::memory(),
            crate::services::opencode_native::types::DiscoveryInput {
                state_file: home_path.join("service.json"),
                home: home_path.clone(),
            },
            std::sync::Arc::new(|pid: u32| {
                let pid = sysinfo::Pid::from_u32(pid);
                let mut system = sysinfo::System::new();
                system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
                let process = system.process(pid)?;
                i64::try_from(process.start_time()).ok()?.checked_mul(1000)
            }),
            None,
            None,
        ));

        // 观察采集先落进本用例自己的 hub：当前 fresh 只含 new_creation 一扇窗。
        crate::monitor::opencode_observation::collect_once_in_for_tests(&home_path).await;
        server.abort();
        let _ = server.await;
        let opened = hub.windows_opened_sessions(None);
        assert_eq!(opened.len(), 1, "当前观察必须只有一扇窗");
        assert_eq!(opened[0].session_id, SID);
        assert_eq!(opened[0].pid, pid);
        assert_eq!(
            opened[0].process_creation, new_creation,
            "观察必须冻结新代 FILETIME"
        );

        // 旧代际先登记进 seen（模拟看板已发出过旧代带身份的卡）。
        hub.mark_window_seen(SID, pid, old_creation);
        assert!(
            hub.windows_seen_windows()[&(SID.to_string(), pid)].contains(&old_creation),
            "前置：旧代必须在 seen 中"
        );

        // 播种两份快照：旧代行与当前代行都带各自的标题/摘要，但生产快照不得
        // 迁移这些展示字段；两轮断言一律为 null。两行同 SID + 同 PID，唯一差别
        // 是随快照发布的冻结创建时刻（决定身份与是否出卡）。
        let mut old_row = board_session(SID, pid, crate::session::AgentType::OpenCode);
        old_row.title = Some("旧代标题-不得出现".into());
        old_row.last_message = Some("旧代摘要-不得出现".into());
        old_row.last_activity_at = "2026-11-30T01:00:00Z".into();
        let mut new_row = board_session(SID, pid, crate::session::AgentType::OpenCode);
        new_row.title = Some("当前代标题-也不得上屏".into());
        new_row.last_message = Some("当前代摘要-也不得上屏".into());
        new_row.last_activity_at = "2026-11-30T02:00:00Z".into();

        let seeded_old = crate::adapter::scan_bus::RemoteSessionSnapshot {
            data: crate::session::SessionsResponse {
                sessions: vec![old_row],
                total_count: 1,
                waiting_count: 0,
            },
            window_creations: HashMap::from([(pid, old_creation)]),
            version: FIXTURE_VERSION,
        };
        let seeded_new = crate::adapter::scan_bus::RemoteSessionSnapshot {
            data: crate::session::SessionsResponse {
                sessions: vec![new_row],
                total_count: 1,
                waiting_count: 0,
            },
            window_creations: HashMap::from([(pid, new_creation)]),
            version: FIXTURE_VERSION,
        };

        // 订阅前显式播种为「当前代」那一份；两条路径只消费这份快照源。
        let seeded = std::sync::Arc::new(std::sync::Mutex::new(seeded_old.clone()));
        let source_for_state = std::sync::Arc::clone(&seeded);
        let board_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_for_state = std::sync::Arc::clone(&board_calls);
        let state = std::sync::Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: Vec::new(),
                total_count: 0,
                waiting_count: 0,
            }),
            board_snapshot_source: Some(Box::new(move || {
                calls_for_state.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let snapshot = source_for_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                snapshot
            })),
            fresh_session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: Vec::new(),
                total_count: 0,
                waiting_count: 0,
            }),
            pairing_counter: Box::new(Vec::new),
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0),
            board_hidden_unhide: std::sync::Arc::new(|_| 0),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            store: crate::remote::pairing::DeviceStore::memory(),
            host_source: Box::new(|| serde_json::json!({})),
            message_source: Box::new(|_, _, _| Err("unused".into())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: std::sync::Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".into())),
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            resume_spawner: std::sync::Arc::new(|_| Ok(())),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_| 0),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            create_hub: std::sync::Arc::new(crate::remote::server::CreateTaskHub::stub()),
            home_source: Box::new(|| None),
            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
            dsh_auto_adapt_source: std::sync::Arc::new(|| false),
            desktop_language: Default::default(),
            opencode_native: hub,
        });

        // 两个回合各在订阅前播种，再分别检查真实 GET 处理器和 SSE 首帧。
        // 生产快照不再从扫描行迁移展示字段：无论旧代、当前代还是同键行，
        // 原生卡标题/摘要都必须为 null，默认库内容不得冒充原生卡。
        for rows in [seeded_old, seeded_new] {
            *seeded.lock().unwrap() = rows;
            let get = super::sessions(axum::extract::State(state.clone())).await;
            let get = axum::response::IntoResponse::into_response(get);
            let get = axum::body::to_bytes(get.into_body(), usize::MAX)
                .await
                .unwrap();
            let get: serde_json::Value = serde_json::from_slice(&get).unwrap();
            let events = super::events(
                axum::extract::State(state.clone()),
                axum::http::HeaderMap::new(),
            )
            .await;
            let mut body = axum::response::IntoResponse::into_response(events)
                .into_body()
                .into_data_stream();
            let payload = tokio::time::timeout(std::time::Duration::from_secs(2), body.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let payload = std::str::from_utf8(&payload).unwrap();
            assert!(
                payload.lines().any(|line| line == "event: snapshot"),
                "{payload}"
            );
            let data = payload
                .lines()
                .find_map(|line| line.strip_prefix("data: "))
                .unwrap();
            let sse: serde_json::Value = serde_json::from_str(data).unwrap();
            for snapshot in [get, sse] {
                let cards = snapshot["sessions"].as_array().unwrap();
                assert_eq!(cards.len(), 1, "{snapshot}");
                let card = &cards[0];
                assert_eq!(card["id"], SID);
                assert_eq!(card["pid"], pid);
                assert_eq!(card["windowCreation"], new_creation);
                assert!(
                    card["title"].is_null(),
                    "原生卡不得继承扫描行标题: {snapshot}"
                );
                assert!(
                    card["lastMessage"].is_null(),
                    "原生卡不得继承扫描行摘要: {snapshot}"
                );
            }
        }
        assert_eq!(board_calls.load(std::sync::atomic::Ordering::SeqCst), 4);
    }
    /// GET、SSE 首帧与跃迁均保留冻结 FILETIME 的完整十进制身份。
    #[tokio::test]
    async fn windows_wire_creation_key_preserves_frozen_filetime() {
        use axum::response::IntoResponse as _;
        use futures::StreamExt as _;
        const FIRST: u64 = 133_700_000_000_000_200;
        const SECOND: u64 = FIRST + 1;
        let home = tempfile::tempdir().unwrap();
        let hub = std::sync::Arc::new(crate::services::opencode_native::NativeHub::with_sources(
            crate::remote::pairing::DeviceStore::memory(),
            crate::services::opencode_native::types::DiscoveryInput {
                state_file: home.path().join("service.json"),
                home: home.path().to_path_buf(),
            },
            std::sync::Arc::new(|_| None),
            None,
            None,
        ));
        let seeded = std::sync::Arc::new(std::sync::Mutex::new(
            crate::adapter::scan_bus::RemoteSessionSnapshot {
                data: crate::session::SessionsResponse {
                    sessions: vec![
                        board_session("wire-opencode", 900_001, AgentType::OpenCode),
                        board_session("wire-missing", 900_002, AgentType::OpenCode),
                        board_session("wire-claude", 900_003, AgentType::Claude),
                    ],
                    total_count: 3,
                    waiting_count: 0,
                },
                window_creations: HashMap::new(),
                version: 42,
            },
        ));
        let source_for_state = seeded.clone();
        let state = std::sync::Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: Vec::new(),
                total_count: 0,
                waiting_count: 0,
            }),
            board_snapshot_source: Some(Box::new(move || source_for_state.lock().unwrap().clone())),
            fresh_session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: Vec::new(),
                total_count: 0,
                waiting_count: 0,
            }),
            pairing_counter: Box::new(Vec::new),
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0),
            board_hidden_unhide: std::sync::Arc::new(|_| 0),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            store: crate::remote::pairing::DeviceStore::memory(),
            host_source: Box::new(|| serde_json::json!({})),
            message_source: Box::new(|_, _, _| Err("unused".into())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: std::sync::Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".into())),
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            resume_spawner: std::sync::Arc::new(|_| Ok(())),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_| 0),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            create_hub: std::sync::Arc::new(crate::remote::server::CreateTaskHub::stub()),
            home_source: Box::new(|| None),
            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
            dsh_auto_adapt_source: std::sync::Arc::new(|| false),
            desktop_language: Default::default(),
            opencode_native: hub,
        });
        for creation in [FIRST, SECOND] {
            seeded.lock().unwrap().window_creations =
                HashMap::from([(900_001, creation), (900_003, creation)]);
            let get = super::sessions(axum::extract::State(state.clone()))
                .await
                .into_response();
            let bytes = axum::body::to_bytes(get.into_body(), usize::MAX)
                .await
                .unwrap();
            let get: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let events = super::events(
                axum::extract::State(state.clone()),
                axum::http::HeaderMap::new(),
            )
            .await;
            let mut body = events.into_response().into_body().into_data_stream();
            let frame = tokio::time::timeout(std::time::Duration::from_secs(2), body.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let text = std::str::from_utf8(&frame).unwrap();
            assert!(text.lines().any(|line| line == "event: snapshot"));
            let snapshot: serde_json::Value = serde_json::from_str(
                text.lines()
                    .find_map(|line| line.strip_prefix("data: "))
                    .unwrap(),
            )
            .unwrap();
            for value in [get, snapshot] {
                let cards = value["sessions"].as_array().unwrap();
                let find = |id: &str| cards.iter().find(|card| card["id"] == id).unwrap();
                let card = find("wire-opencode");
                assert_eq!(card["windowCreation"].as_u64(), Some(creation));
                assert_eq!(
                    card["windowCreationKey"].as_str(),
                    Some(creation.to_string().as_str())
                );
                assert!(find("wire-missing").get("windowCreationKey").is_none());
                assert!(find("wire-claude").get("windowCreationKey").is_none());
            }
            let event =
                |agent: &str, creation: Option<u64>| crate::remote::watcher::TransitionEvent {
                    session_id: format!("wire-{agent}"),
                    agent_type: agent.into(),
                    from: "idle".into(),
                    to: "working".into(),
                    project_name: "proj".into(),
                    last_message: None,
                    flap_from_subagent_activity: false,
                    dsh_instance_id: None,
                    window_creation: creation,
                    pid: Some(900_001),
                    snapshot_version: None,
                    ts: 1,
                };
            state
                .watcher_tx
                .send(event("opencode", Some(creation)))
                .unwrap();
            state.watcher_tx.send(event("opencode", None)).unwrap();
            state
                .watcher_tx
                .send(event("claude", Some(creation)))
                .unwrap();
            for agent in ["opencode", "claude"] {
                let frame = tokio::time::timeout(std::time::Duration::from_secs(2), body.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                let text = std::str::from_utf8(&frame).unwrap();
                assert!(text.lines().any(|line| line == "event: transition"));
                let value: serde_json::Value = serde_json::from_str(
                    text.lines()
                        .find_map(|line| line.strip_prefix("data: "))
                        .unwrap(),
                )
                .unwrap();
                assert_eq!(value["agentType"], agent);
                assert_eq!(value["windowCreation"].as_u64(), Some(creation));
                if agent == "opencode" {
                    assert_eq!(
                        value["windowCreationKey"].as_str(),
                        Some(creation.to_string().as_str())
                    );
                } else {
                    assert!(value.get("windowCreationKey").is_none());
                }
            }
        }
    }
}
