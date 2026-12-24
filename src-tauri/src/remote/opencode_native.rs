//! OpenCode 原生交互的移动端路由（计划任务 8）：薄 handler + 受控 DTO + 旧路径屏障回执。
//!
//! 纪律：
//! * 本模块只做**请求验证、鉴权/设备上下文与 DTO**——不拼原生帧、不建 HTTP client、
//!   不写 DB 业务逻辑；原生读写全经 [`NativeHub`]（services 层），账本经 DAO。
//! * 会话**只**由服务器 `session_source` 缝解析（数据同源铁律）；[`NativeActor`] 只由
//!   既有配对身份 + 签名设置生成，客户端不能指定（也自带不了 endpoint/method/权限）。
//! * 生产门禁：仅 macOS、会话可唯一绑定且契约可读时才进入 Native。策略缺省
//!   `native_only`；两种策略都允许原生，旧验证键不再控制准入。
//!   其他平台一律 [`OC_PLATFORM_UNVERIFIED`]；`--standalone` 等未登记形态发现层
//!   直接失败（`OC_SERVICE_NOT_REGISTERED`），绝不假接入。
//! * 旧路径防双投屏障的**判定**在服务层（`NativeHub::try_legacy_permit` /
//!   `select_native_route` + DAO `owns_session_conn`），本模块只提供对外受控码与
//!   统一回执（[`route_changed_response`]）——守卫不靠「前端没显示旧按钮」。
//!   flush 侧不消费本模块的任何码：它取不到同步许可（切路由进行中）或读到原生归属时
//!   一律返回 `FlushOutcome::Deferred`（本轮不投递/不消费/不落账），由下个 tick 重试；
//!   `OC_ROUTE_CHANGED` 只出现在移动端旧写入口的 HTTP 回执里。
//!
//! ## 路由归属是**可逆**的（评审 I-1/I-2）
//!
//! **认领发生在读请求上**：`GET /opencode/view` 在策略允许原生、且投影成功（服务代际 +
//! 会话三重核对 + 契约可读）时会当场把该会话登记为 `active`——即「打开原生视图就是选择
//! 原生路由」。这是既有进入口；专测分支原生为默认策略，
//! 认领前必须有一次**成功**的权威投影（拿不到当前事实就不写归属）。
//!
//! **退回旧路径同样显式**：仅兼容策略允许 `POST /opencode/route/legacy` 把归属降级为 `draining`，此后
//! 旧写入口不再 409。存在结果未明的原生动作时拒绝交回（409）——结果不明时不允许用
//! 「切回旧路径」绕过只读核对，也不许把未决动作迁到旧 FIFO。
//!
//! 归属行**从不删除**，动作账本与旧 `inject_queue` 行**从不迁移**。

use axum::{
    extract::{Json, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{sse, IntoResponse, Response},
    routing::{get, post},
};
use futures::stream::StreamExt as _;
use serde::Serialize;
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;

use crate::database::dao::opencode_creates::{self, CreateRecord, CreateWindow};
use crate::database::dao::opencode_reselect::{self, Receipt as ReselectReceipt};
use crate::remote::api::{
    bad_request, bad_request_reason_detail, device_identity, find_session_sync, forbidden_defense,
    json_no_store,
};
use crate::remote::server::RemoteState;
use crate::services::opencode_native::action_codes;
use crate::services::opencode_native::codes;
use crate::services::opencode_native::types::{
    ActionState, ActionView, NativeActor, NativeCommand, NativeError, PublicNativeView,
};
use crate::session::Session;

/// 旧写入口被原生归属挡下（409）：该会话已切 Native，旧 FIFO 不得再入队/投递。
/// 对外受控码的唯一出处；只有 `api.rs` 的旧写入口（send / queue-jump / approve /
/// question-answer / mode-switch）与「交回旧路径」的拒绝臂消费它——`inject/queue.rs`
/// **不引用**本码（flush 让位走 `FlushOutcome::Deferred`）。
pub const OC_ROUTE_CHANGED: &str = "OC_ROUTE_CHANGED";
/// 同上，用户可读文案（固定句，不含任何会话/服务细节）。
pub const OC_ROUTE_CHANGED_REASON: &str = "该会话已切换至 OpenCode 原生交互，请改用原生入口操作";
/// 「重新进入原生」被拒（409，复用路由码 [`OC_ROUTE_CHANGED`]）：旧 `inject_queue` 仍有未决行。
/// 先由用户处理旧项（撤回或等待投递），再重新进入——不迁移、不重投。
pub const OC_ROUTE_HELD_LEGACY_REASON: &str =
    "该会话还有未处理的旧队列消息，请先处理后再重新进入原生交互";
/// 「重新进入原生」被拒的第二族真因（patch3 O1，H13 证据 §10-O1）：换代期该会话仍有
/// **结果未明的原生动作**（不是旧队列消息）。H13 实测触发全部是这一族，旧共用文案
/// 「还有未处理的旧队列消息」与真因错位、误导排查方向——按触发族分流文案。
/// 指路同时覆盖两条出口：只读核对收敛，或对死代际动作显式「确认终态未知」。
pub const OC_ROUTE_HELD_NATIVE_ACTION_REASON: &str =
    "该会话仍有结果未确认的原生动作：请先只读核对收敛，或对已不可核对的动作显式确认终态未知，再重新进入原生交互";
/// 平台未验证（409）：本批候选路由只在 macOS 启用；其他平台原流程不变。
pub const OC_PLATFORM_UNVERIFIED: &str = "OC_PLATFORM_UNVERIFIED";
/// 同上，用户可读文案。
pub const OC_PLATFORM_UNVERIFIED_REASON: &str = "OpenCode 原生交互首批仅在 macOS 启用";
/// 旧写入口 `Err` 串里的路由码（端点统一错误壳据此映射到 [`route_changed_response`]）。
pub const ROUTE_CHANGED_ERR: &str = "oc_route_changed";
/// send-info 的原生路由说明（`interactionRouteReason`，固定句）。
pub const NATIVE_ROUTE_REASON: &str =
    "该会话已切换至 OpenCode 原生交互，消息、审批与问答走原生通道";
/// 路由词（DTO）：已归原生 / 保持旧流程。
pub const ROUTE_NATIVE: &str = "opencode_native";
pub const ROUTE_LEGACY: &str = "legacy";
/// 表单结果不存在 / 属其他会话 / 读不到（R5b）：统一 404，**不泄露存在性**。
/// 前端只看「没读到」并给出「结果未读到」，不据此推断表单是否存在。
pub const FORM_RESULT_NOT_FOUND: &str = "form_not_found";
/// 同上，固定文案（不回传原生响应体、不区分不存在/他会话/读失败）。
pub const FORM_RESULT_NOT_FOUND_REASON: &str = "表单不存在或结果不可读";

/// GET /m/api/v1/opencode/view 响应体：权威只读投影 + 路由归属。
///
/// `route=opencode_native` = 该会话已归原生（旧写入口会 409）；`route=legacy` =
/// 未进入原生（缺省/开关关闭/旧 pending 未决/**归属未证且无既有归属**），前端保持旧控件。
/// `routeReasonCode` 在「尝试认领被拒」或「同实例归属未证（B1，写被安全门禁用）」时给
/// 受控原因词；**它不等于未归原生**：已有 `active` 归属的会话也可能带该码。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeRouteView {
    #[serde(flatten)]
    pub view: PublicNativeView,
    pub route: &'static str,
    pub route_reason_code: Option<&'static str>,
    pub route_version: Option<i64>,
    /// Windows 只读取证摘要（其余平台/失败时不出现）。它只描述形态、拓扑、构建
    /// SHA、契约摘要、逐操作支持与桥/归属预检状态，**不是写授权**；空准入登记表下
    /// 仍会返回，但所有写能力如实不可用。
    #[cfg(windows)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) windows_admission_evidence:
        Option<crate::services::opencode_native::windows_admission::WindowsAdmissionEvidence>,
    /// macOS 只读取证摘要（脱敏：不含可重放令牌、凭据、私有 URL 或 PID）。
    #[cfg(not(windows))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) macos_admission_evidence:
        Option<crate::services::opencode_native::types::MacosAdmissionEvidence>,
}

/// 五路由的公共前置：设备身份（403 防御）→ 会话解析（**只**经 `session_source` 缝）
/// → OpenCode 校验（400）→ 平台门（409 OC_PLATFORM_UNVERIFIED）。
struct NativeContext {
    device_id: String,
    /// 只有非 Windows 动作入口消费；Windows 动作入口直接用 `device_identity` 构造 actor。
    #[cfg(not(windows))]
    device_name: String,
    session: Session,
    expected_target: Option<crate::services::opencode_native::types::NativeTarget>,
    expected_requires_active: bool,
}

#[allow(clippy::result_large_err)] // axum Response 错误变体；受控错误壳统一走 native_error_response
fn check_expected_binding(
    st: &RemoteState,
    ctx: &mut NativeContext,
    token: Option<&str>,
    required: bool,
    allow_draining: bool,
) -> Result<(), Response> {
    if token.is_none() && !required {
        return Ok(());
    }
    if ctx.expected_target.is_none() {
        ctx.expected_target = token.and_then(|token| {
            st.opencode_native
                .cached_target_for_binding(&ctx.session.id, token)
        });
    }
    let matches = token
        .zip(ctx.expected_target.as_ref())
        .is_some_and(|(token, target)| st.opencode_native.binding_matches(target, token));
    if !matches {
        return Err(native_error_response(&NativeError::new(
            codes::OC_BINDING_STALE,
            "the selected native binding changed",
        )));
    }
    let route_matches =
        st.store
            .with(|conn| {
                crate::database::dao::opencode_actions::route_conn(conn, &ctx.session.id).map(
                    |route| match route {
                        Some(route) => ctx
                            .expected_target
                            .as_ref()
                            .is_some_and(|target| route.same_runtime(target))
                            && (route.route_state
                                == crate::database::dao::opencode_actions::ROUTE_ACTIVE
                                && ctx.expected_requires_active
                                || (allow_draining
                                    && route.route_state
                                        == crate::database::dao::opencode_actions::ROUTE_DRAINING)),
                        None => !ctx.expected_requires_active,
                    },
                )
            })
            .unwrap_or(false);
    if route_matches {
        Ok(())
    } else {
        Err(native_error_response(&NativeError::new(
            codes::OC_BINDING_STALE,
            "the selected native route changed",
        )))
    }
}

#[allow(clippy::result_large_err)]
fn expected_binding_header(headers: &HeaderMap) -> Result<Option<&str>, Response> {
    headers
        .get("x-opencode-expected-binding")
        .map(|value| value.to_str().map_err(|_| bad_request()))
        .transpose()
}

/// T4（A04）：从请求头一次性解析单个可选修订号。
/// 重复出现（multi-header）、非 UTF-8 或空串一律 400 拒绝。
#[allow(clippy::result_large_err)]
pub(crate) fn parse_single_revision_header(
    headers: &HeaderMap,
    name: &'static str,
) -> Result<Option<String>, Response> {
    let mut values = headers.get_all(name).iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(bad_request());
    }
    let raw = first.to_str().map_err(|_| bad_request())?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed != raw {
        return Err(bad_request());
    }
    Ok(Some(trimmed.to_owned()))
}

/// T4（A04）：入口处一次性解析全部逐操作修订号请求头。
#[allow(clippy::result_large_err)]
pub(crate) fn parse_observed_revisions(
    headers: &HeaderMap,
) -> Result<crate::services::opencode_native::types::ObservedRevisions, Response> {
    use crate::services::opencode_native::types::{
        ObservedRevisions, HEADER_CAPABILITY_REVISION, HEADER_OBJECT_REVISION,
        HEADER_OUTBOX_ROW_REVISION,
    };
    Ok(ObservedRevisions {
        capability_revision: parse_single_revision_header(headers, HEADER_CAPABILITY_REVISION)?,
        object_revision: parse_single_revision_header(headers, HEADER_OBJECT_REVISION)?,
        outbox_row_revision: parse_single_revision_header(headers, HEADER_OUTBOX_ROW_REVISION)?,
    })
}

#[allow(clippy::result_large_err)]
fn lookup_outbox_row_revision(
    st: &RemoteState,
    device_id: &str,
    command: &NativeCommand,
    target_action_id: &str,
) -> Option<String> {
    #[cfg(windows)]
    {
        let snapshot = st
            .opencode_native
            .windows_outbox_view(device_id, &command.session_id, &command.binding_token)
            .ok()?;
        snapshot
            .items
            .into_iter()
            .find(|item| item.action_id == target_action_id)
            .and_then(|item| item.row_revision)
    }
    #[cfg(not(windows))]
    {
        let _ = device_id;
        let target = st
            .opencode_native
            .cached_target_for_binding(&command.session_id, &command.binding_token)?;
        let snapshot = st
            .opencode_native
            .outbox_view_for_target(&command.session_id, &target.directory.to_string_lossy())
            .ok()?;
        snapshot
            .items
            .into_iter()
            .find(|item| item.action_id == target_action_id)
            .and_then(|item| item.row_revision)
    }
}

/// T4（A04）：在动作入口核对观测修订号（缺失或失配一律 fail-closed，绝不静默补齐）。
#[allow(clippy::result_large_err)]
fn enforce_action_revisions(
    st: &RemoteState,
    device_id: &str,
    command: &NativeCommand,
    observed: &crate::services::opencode_native::types::ObservedRevisions,
) -> Result<(), Response> {
    use crate::services::opencode_native::types::{same_revision, NativeOperation as Op};
    let stale = |msg: &str| {
        Err(native_error_response(&NativeError::new(
            codes::OC_BINDING_STALE,
            msg,
        )))
    };
    match &command.operation {
        // 纯本地暂停：依赖属主 + 作用域 + payload.expected_revision（离线可用）。
        Op::SetOutboxPaused(payload) if payload.paused => return Ok(()),
        // 纯本地撤回：依赖属主 + 作用域 + outbox rowRevision（离线可用，不触网/不跑 H02）。
        Op::RetractOutbox(payload) => {
            let current =
                lookup_outbox_row_revision(st, device_id, command, &payload.target_action_id);
            if !same_revision(observed.outbox_row_revision.as_deref(), current.as_deref()) {
                return stale("the outbox row revision changed");
            }
            return Ok(());
        }
        _ => {}
    }
    let Some(snapshot) = st.opencode_native.observed_revisions_for(
        device_id,
        &command.session_id,
        &command.binding_token,
    ) else {
        return stale("the observed capability revision is missing or stale");
    };
    if !same_revision(
        observed.capability_revision.as_deref(),
        Some(snapshot.capability_revision.as_str()),
    ) {
        return stale("the capability revision changed");
    }
    match &command.operation {
        Op::StopSession(_) => {
            if !same_revision(
                observed.object_revision.as_deref(),
                snapshot.turn_object_revision.as_deref(),
            ) {
                return stale("the busy turn revision changed");
            }
        }
        Op::Retract(payload) | Op::PromoteInbox(payload) => {
            let current = snapshot
                .inbox_revisions
                .get(&payload.item_id)
                .map(String::as_str);
            if !same_revision(observed.object_revision.as_deref(), current) {
                return stale("the native inbox item revision changed");
            }
        }
        Op::RebindOutbox(payload) => {
            let current =
                lookup_outbox_row_revision(st, device_id, command, &payload.target_action_id);
            if !same_revision(observed.outbox_row_revision.as_deref(), current.as_deref()) {
                return stale("the outbox row revision changed");
            }
        }
        Op::PrioritizeOutbox(payload) => {
            use crate::services::opencode_native::types::OutboxPrioritizeState;
            let current =
                lookup_outbox_row_revision(st, device_id, command, &payload.target_action_id);
            if !same_revision(observed.outbox_row_revision.as_deref(), current.as_deref()) {
                return stale("the outbox row revision changed");
            }
            match payload.expected_state {
                Some(OutboxPrioritizeState::Idle) => {
                    if snapshot.turn_object_revision.is_some() {
                        return Err(native_error_response(&NativeError::new(
                            crate::services::opencode_native::actions::action_codes::CONFLICT,
                            "the session is no longer idle",
                        )));
                    }
                    if observed.object_revision.is_some() {
                        return stale("idle send must not carry a busy turn revision");
                    }
                }
                Some(OutboxPrioritizeState::Busy) | None => {
                    if !same_revision(
                        observed.object_revision.as_deref(),
                        snapshot.turn_object_revision.as_deref(),
                    ) {
                        return stale("the busy turn revision changed");
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// R8（P1-5）：平台无关 helper——验证跨异步等待（如 macOS `bridge_status().await`）
/// 前后的绑定令牌、服务 ID、PID 与路由版本是否仍然一致。
#[allow(dead_code, clippy::too_many_arguments)]
fn macos_view_consistent_after_await(
    observed_binding_token: &str,
    observed_service_id: Option<&str>,
    observed_service_pid: Option<u32>,
    observed_route_version: Option<i64>,
    current_binding_token: &str,
    current_service_id: Option<&str>,
    current_service_pid: Option<u32>,
    current_route_version: Option<i64>,
) -> bool {
    !observed_binding_token.is_empty()
        && observed_binding_token == current_binding_token
        && observed_service_id == current_service_id
        && observed_service_pid == current_service_pid
        && observed_route_version == current_route_version
}

#[allow(
    clippy::result_large_err,
    reason = "HTTP 拒绝直接返回既有状态、响应头和 JSON 响应体"
)]
async fn resolve_native_context(
    st: &Arc<RemoteState>,
    headers: &HeaderMap,
    sid: &str,
) -> Result<NativeContext, Response> {
    resolve_native_context_with(st, headers, sid, native_platform_supported()).await
}

/// [`resolve_native_context`] 的可测缝：平台判据由调用方给（生产恒传
/// [`native_platform_supported`]）。
///
/// 为什么需要缝：判据是 `cfg!(target_os = "macos")`，在 macOS 主机上恒真，
/// `OC_PLATFORM_UNVERIFIED` 分支**没有任何办法被执行**——不是「没测」，而是
/// 「测不了」。把判据变成参数后，集成测试可以走同一个函数体验证该分支的受控码
/// 与「零原生请求」性质；真实非 macOS 主机的运行行为仍需在那台机器上验（宿主事实，
/// 不是逻辑缺口）。
#[allow(
    clippy::result_large_err,
    reason = "HTTP 拒绝直接返回既有状态、响应头和 JSON 响应体"
)]
async fn resolve_native_context_with(
    st: &Arc<RemoteState>,
    headers: &HeaderMap,
    sid: &str,
    platform_supported: bool,
) -> Result<NativeContext, Response> {
    resolve_native_context_mode(st, headers, sid, platform_supported, false, None).await
}

#[allow(
    clippy::result_large_err,
    reason = "HTTP 拒绝直接返回既有状态、响应头和 JSON 响应体"
)]
async fn resolve_native_context_mode(
    st: &Arc<RemoteState>,
    headers: &HeaderMap,
    sid: &str,
    platform_supported: bool,
    allow_restored: bool,
    binding_hint: Option<&str>,
) -> Result<NativeContext, Response> {
    #[cfg(windows)]
    let Some((device_id, _)) = device_identity(st.as_ref(), headers) else {
        return Err(forbidden_defense());
    };
    #[cfg(not(windows))]
    let Some((device_id, device_name)) = device_identity(st.as_ref(), headers) else {
        return Err(forbidden_defense());
    };
    let probe_st = st.clone();
    let probe_sid = sid.to_string();
    let session =
        match tokio::task::spawn_blocking(move || find_session_sync(&probe_st, &probe_sid)).await {
            Ok(v) => v,
            Err(e) => {
                log::error!("opencode native 会话扫描任务异常: {e}");
                return Err(internal());
            }
        };
    // 已选择的 active 目标优先；同 ID 的新扫描卡不能暗中更换目录或服务。
    let restored = if allow_restored {
        st.opencode_native
            .restore_active_target(sid)
            .map_err(|error| native_error_response(&error))?
    } else {
        None
    };
    let cached = if allow_restored && restored.is_none() {
        binding_hint.and_then(|token| st.opencode_native.cached_context_for_binding(sid, token))
    } else {
        None
    };
    let (session, expected_target, expected_requires_active) = match (session, restored, cached) {
        (_, Some((session, target)), _) => (session, Some(target), true),
        (_, None, Some((session, target))) => (session, Some(target), false),
        (Some(session), None, None) => (session, None, false),
        (None, None, None) => {
            return Err(json_error(
                StatusCode::NOT_FOUND,
                "no_session",
                "no_session",
                "会话不存在",
            ))
        }
    };
    // 非 OpenCode 会话不假接入：原生接口只服务 OpenCode 默认后台 service。
    if session.agent_type.tool_id() != "opencode" {
        return Err(json_error(
            StatusCode::BAD_REQUEST,
            "not_opencode",
            "not_opencode",
            "该接口只服务 OpenCode 会话",
        ));
    }
    // 平台门（本批硬边界）：非 macOS 原流程不变，不发现、不绑定、不改写任何状态。
    if !platform_supported {
        return Err(json_error(
            StatusCode::CONFLICT,
            OC_PLATFORM_UNVERIFIED,
            OC_PLATFORM_UNVERIFIED,
            OC_PLATFORM_UNVERIFIED_REASON,
        ));
    }
    Ok(NativeContext {
        device_id,
        #[cfg(not(windows))]
        device_name,
        session,
        expected_target,
        expected_requires_active,
    })
}

/// 平台判据（编译期事实）：本批候选路由只在 macOS 启用。
pub fn native_platform_supported() -> bool {
    cfg!(target_os = "macos")
}

/// 只读/确认接口的平台判据：macOS 与 Windows 都放开。
///
/// **只用于**动作清单 / 只读核对 / 确认终态未知这三个只读或「确认结果未知」接口：
/// 它们不产生任何原生写请求，属主仍由账本/设备核对兜底。写操作平台门保持不变
/// （仍走 [`native_platform_supported`]，macOS 专属）；Windows 的写准入由
/// `windows_admission` 独立管理，绝不借本判据取得写权。
pub fn native_readonly_supported() -> bool {
    native_platform_supported() || cfg!(windows)
}

/// `session-send-info` 的**候选**判定（评审 Blocker 1）：平台 + 该会话此刻
/// 可唯一绑定（与 `GET /opencode/view` 的投影前半段同源）。
///
/// 纪律：**只读**。本函数不认领、不写路由行、不发任何写请求；它只回答「现在打开视图
/// 大概率能进原生」。任一条件不成立即 `false`（候选判定永远不是错误响应）。
pub async fn is_native_candidate(st: &Arc<RemoteState>, session: &Session) -> bool {
    if !native_platform_supported() {
        return false;
    }
    st.opencode_native.can_bind(session).await
}

/// [`native_error_response`] 的状态码映射（单点）：携带附加字段的错误体复用同一映射。
fn native_error_status(err: &NativeError) -> StatusCode {
    match err.code.as_str() {
        // 客户端原因（命令形态/令牌/答案/附件/会话不符）：参数就不对。
        codes::OC_ACTION_INVALID
        | codes::OC_COMMAND_UNSUPPORTED
        | codes::OC_SEND_EMPTY
        | codes::OC_SEND_TOO_LONG
        | codes::OC_ATTACHMENT_REFUSED
        | codes::OC_PATH_INVALID
        | codes::OC_SESSION_MISMATCH
        | codes::OC_ANSWER_INCOMPLETE
        | codes::OC_ANSWER_INVALID
        | codes::OC_ANSWER_UNSUPPORTED
        | codes::OC_FORM_INVALID => StatusCode::BAD_REQUEST,
        // 别人的动作与不存在的动作同码（不做存在性预言机）。
        action_codes::NOT_FOUND => StatusCode::NOT_FOUND,
        codes::OC_READ_BUSY => StatusCode::SERVICE_UNAVAILABLE,
        // 真实撤权/无效设备 = 403（与 forbidden_defense 同语义）；锁忙才是 503。
        codes::OC_UNAUTHORIZED => StatusCode::FORBIDDEN,
        // 所有权单终验锁尚未接通：业务写 fail closed，不创建 ready/动作行。
        codes::OC_OWNERSHIP_ARBITRATION_UNAVAILABLE => StatusCode::SERVICE_UNAVAILABLE,
        // 其余（绑定陈旧 / 已定案 / 冲突 / 不归属 / 服务与传输类）：受控拒绝——
        // 要么零写出，要么结果未知（Unconfirmed 走 200 + ActionView，不落本臂）。
        _ => StatusCode::CONFLICT,
    }
}

/// 统一受控错误回执（NativeError 的 code/message 是受控词与固定文案，零凭据）。
fn native_error_response(err: &NativeError) -> Response {
    json_error(native_error_status(err), &err.code, &err.code, &err.message)
}

/// **B-0 契约**：附件对象证据在入队持久化之前被拒绝时，账本已落 `not_sent`
/// 墓碑——该拒绝的 HTTP 回执额外携带 `state`/`actionId`，让客户端能区分
/// 「确定零写出」与一般前置拒绝。其它错误路径仍走 [`native_error_response`]
/// 的既有三键体（本函数只在此一条受控码上被调用）。
fn attachment_refused_state_response(action_id: &str, message: &str) -> Response {
    json_no_store(
        StatusCode::BAD_REQUEST,
        serde_json::json!({
            "error": codes::OC_ATTACHMENT_REFUSED,
            "reasonCode": codes::OC_ATTACHMENT_REFUSED,
            "state": ActionState::NotSent,
            "actionId": action_id,
            "message": message,
        }),
    )
}

/// 拒绝错误 → 附件墓碑回执：**仅**当错误码是 `OC_ATTACHMENT_REFUSED` 且账本里
/// 本设备的这一动作确为 `not_sent`（墓碑已落账）时成立；其余情形返回 `None`，
/// 调用方继续输出既有三键错误体。
fn attachment_refused_error_response(
    st: &RemoteState,
    device_id: &str,
    action_id: &str,
    error: &NativeError,
) -> Option<Response> {
    if error.code != codes::OC_ATTACHMENT_REFUSED {
        return None;
    }
    let row = st
        .opencode_native
        .store()
        .with(|conn| crate::database::dao::opencode_actions::get_action_conn(conn, action_id))
        .ok()
        .flatten()?;
    if row.device_id != device_id || row.state != ActionState::NotSent {
        return None;
    }
    Some(attachment_refused_state_response(action_id, &error.message))
}

/// 既有动作只读回显 → 附件墓碑回执：同 ID 重试按既有账本拒绝，**不**退成
/// 200 `ActionView`（客户端据此仍按确定拒绝处理）；非附件墓碑的视图原样返回。
fn attachment_refused_tombstone_response(view: &ActionView) -> Option<Response> {
    if view.state != ActionState::NotSent
        || view.reason_code.as_deref()
            != Some(crate::services::opencode_native::actions::abandon_reasons::ATTACHMENT_REFUSED)
    {
        return None;
    }
    Some(attachment_refused_state_response(
        &view.action_id,
        "attachment object evidence was refused before dispatch",
    ))
}

/// SSE 注册后授权复验：Current 继续；Invalid 403；Busy 503（新流不得开始发送）。
fn sse_device_recheck_response(st: &RemoteState, device: &str) -> Option<Response> {
    match crate::remote::server::sse_device_state(st, device) {
        crate::remote::server::SseDeviceState::Current => None,
        crate::remote::server::SseDeviceState::Invalid => Some(forbidden_defense()),
        crate::remote::server::SseDeviceState::Busy => Some(native_error_response(
            &NativeError::new(codes::OC_READ_BUSY, "device authorization is not readable"),
        )),
    }
}

/// 结构化错误体（与既有端点同形：error + reasonCode + reason）。
fn json_error(status: StatusCode, error: &str, reason_code: &str, reason: &str) -> Response {
    json_no_store(
        status,
        serde_json::json!({ "error": error, "reasonCode": reason_code, "reason": reason }),
    )
}

fn internal() -> Response {
    json_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal",
        "internal",
        "内部错误",
    )
}

/// 旧写入口被原生归属挡下时的统一回执（409 OC_ROUTE_CHANGED）——api.rs 六处与
/// inject/queue.rs 的屏障断言共用同一形状。
pub fn route_changed_response() -> Response {
    json_error(
        StatusCode::CONFLICT,
        ROUTE_CHANGED_ERR,
        OC_ROUTE_CHANGED,
        OC_ROUTE_CHANGED_REASON,
    )
}

/// 注册候选路由（与既有端点同一 `api_router`、同一配对门内层 gate——结构性覆盖，
/// 不需要各自鉴权代码）。
/// J5（重选链总耗时）：handler 级 Drop 计时守卫——任意返回路径都记录总耗时
/// （单行结构化日志；分段拆分需 projection 重构，属后续批申报）。
struct J5TimingGuard(&'static str, std::time::Instant);
impl Drop for J5TimingGuard {
    fn drop(&mut self) {
        eprintln!(
            "j5_reselect_timing stage={} total_ms={}",
            self.0,
            self.1.elapsed().as_millis()
        );
    }
}

pub fn routes() -> axum::Router<Arc<RemoteState>> {
    axum::Router::new()
        .route("/opencode/policy", get(native_policy))
        .route("/opencode/policy/events", get(native_policy_events))
        .route("/opencode/view", get(native_view))
        .route("/opencode/agents", get(native_agents))
        .route("/opencode/outbox", get(native_outbox))
        .route("/opencode/legacy-outbox", get(legacy_outbox))
        .route("/opencode/events", get(native_events_with_owner))
        .route("/opencode/actions", post(native_action_execute))
        // J2（无本地锚发现）：属主设备×会话的需核对动作清单（绑定态无关；非属主
        // =空数组不泄露存在性）。移动端与服务端清单按 action ID 去重合并本地锚。
        .route("/opencode/actions", get(native_action_list))
        // J6（原生新建）：目录核对 + 服务唯一 + 代理创建 + resume 起窗
        .route(
            "/opencode/create-native",
            get(native_create_status).post(native_create_session),
        )
        .route(
            "/opencode/create-native/recover",
            post(native_create_recover),
        )
        .route(
            "/opencode/create-native/preview",
            get(native_create_preview),
        )
        .route("/opencode/actions/{action_id}", get(native_action_read))
        .route(
            "/opencode/actions/{action_id}/confirm-unknown",
            post(native_action_confirm_unknown),
        )
        .route(
            "/opencode/actions/{action_id}/abandon-unconfirmed",
            post(native_action_abandon_unconfirmed),
        )
        // 表单结果回读（R5b）：按原 session + formId 只读回读官方状态/答案。
        .route("/opencode/forms/{form_id}", get(native_form_result))
        .route(
            "/opencode/actions/{action_id}/verify",
            post(native_action_verify),
        )
        // 显式交回旧路径（评审 I-1）：让「开关关掉」不再是单向门。
        .route("/opencode/route/legacy", post(native_route_legacy))
        // 显式**重新进入**原生（评审 R-2）：退回之后必须由用户再点一次，不能被一次刷新/
        // 换端/第二台设备的 GET /opencode/view 静默撤销。
        .route("/opencode/route/native", post(native_route_native))
        .route("/opencode/route/native/status", get(native_reselect_status))
        // 候选预览（只读）：确认前固定用户看到的目标；候选变化时确认拒绝。
        .route("/opencode/route/preview", get(native_route_preview))
        // 只读路由核对（丢回执恢复）：纯数据库读，零认领零安装零写入。
        .route("/opencode/route/check", get(native_route_check))
}

/// GET /opencode/route/check?session_id=（**只读路由核对**，丢回执恢复用）。
///
/// 携带 `X-OpenCode-Expected-Binding` 时按绑定核对（restored/cached 恢复路径，
/// 允许 draining）——与 view 的认领入口不同，本端点**不认领、不发现、不安装、
/// 不写任何状态**，只读当前路由行摘要，供「确认 POST 结果未知」的客户端安全核对。
pub async fn native_route_check(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(sid) = params
        .get("sessionId")
        .or_else(|| params.get("session_id"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return bad_request();
    };
    let token = match expected_binding_header(&headers) {
        Ok(token) => token,
        Err(response) => return response,
    };
    let mut ctx = match resolve_native_context_mode(
        &st,
        &headers,
        &sid,
        native_platform_supported(),
        true,
        token,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    if let Err(response) = check_expected_binding(&st, &mut ctx, token, true, true) {
        return response;
    }
    let route = match st
        .store
        .with(|conn| crate::database::dao::opencode_actions::route_conn(conn, &sid))
    {
        Ok(route) => route,
        Err(_) => {
            return native_error_response(&NativeError::new(
                codes::OC_RESPONSE_INVALID,
                "native route unavailable",
            ))
        }
    };
    let Some(route) = route else {
        return json_no_store(
            StatusCode::OK,
            serde_json::json!({ "sessionId": sid, "routeState": "none" }),
        );
    };
    let binding_token = route
        .to_target(&sid)
        .map(|target| st.opencode_native.binding_token_for(&target));
    json_no_store(
        StatusCode::OK,
        serde_json::json!({
            "sessionId": sid,
            "routeState": route.route_state,
            "bindingToken": binding_token,
            "routeVersion": route.route_version,
        }),
    )
}

/// `POST /opencode/route/legacy` 请求体：会话 id + 可选显式 `force`（客户端不决定目标服务/端点）。
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RouteLegacyReq {
    pub session_id: String,
    pub binding_token: String,
    pub route_version: i64,
    #[serde(default, rename = "confirmedActionIds")]
    _confirmed_action_ids: Option<Vec<String>>,
    /// **显式运维决定**（评审 Blocker 2，缺省 false）：作废「代际已不可核对」的动作后再
    /// 交回。未知字段仍然拒绝；不传 = 老行为（有未决动作就 409，零变更）。
    #[serde(default)]
    pub force: bool,
}

/// 旧客户端的稳定拒绝响应。保留设备、平台、绑定和请求形状核对。
pub async fn native_route_legacy(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    body: Result<Json<RouteLegacyReq>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Json(req) = match body {
        Ok(v) => v,
        Err(_) => return bad_request(),
    };
    let sid = req.session_id.trim().to_string();
    if sid.is_empty() {
        return bad_request();
    }
    if req.binding_token.is_empty() || req.route_version < 1 {
        return bad_request();
    }
    if req.route_version.checked_add(1).is_none() {
        return bad_request();
    }
    let mut ctx = match resolve_native_context_mode(
        &st,
        &headers,
        &sid,
        native_platform_supported(),
        true,
        Some(&req.binding_token),
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(response) => return response,
    };
    if let Err(response) =
        check_expected_binding(&st, &mut ctx, Some(&req.binding_token), true, true)
    {
        return response;
    }
    if ctx.expected_target.is_none() {
        return bad_request();
    }
    // 全局登记换向不能证明原服务已不可核对；在来源失效证据闭合前禁止 force 作废。
    if req.force {
        return json_error(
            StatusCode::CONFLICT,
            "OC_FORCE_CONFIRMATION_REQUIRED",
            "OC_FORCE_CONFIRMATION_REQUIRED",
            "强制交回的确认范围尚不可验证",
        );
    }
    super::api::legacy_disabled_response()
}

/// `POST /opencode/route/native` 请求体：只允许会话 id。
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RouteNativeReq {
    pub session_id: String,
    #[serde(default)]
    pub binding_token: Option<String>,
    #[serde(default)]
    pub route_version: Option<i64>,
    /// 候选预览签发的绑定令牌：确认时把登记对象固定为预览目标（缺失时沿用版本 CAS 行为）。
    #[serde(default)]
    pub candidate_token: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
    /// Windows 逐窗重选的完整窗口身份（可选；缺省时仅在会话当前唯一窗时成立）。
    /// 非 Windows 平台不消费该字段，行为不变。
    #[serde(default)]
    pub window_identity: Option<String>,
}

/// POST /m/api/v1/opencode/route/native（**显式重新进入原生交互**，评审 R-2）。
///
/// 与 `route/legacy` 同一组门：配对身份（403）、会话经 `session_source`（404）、
/// OpenCode 工具（400）、平台（409）、**验证开关**（409 [`codes::OC_ROUTE_NOT_OWNED`]）。
/// 通过后走 `NativeHub::reenter_native_route`：先做一次成功投影拿 `NativeTarget`，
/// 再以 `allow_reactivate=true` 调用既有 `try_claim_route`（旧队列未决行仍会拒绝）。
///
/// 幂等：已 `active` 时再调一次同样返回成功（并把 `updated_at` 刷新）。
/// 成功 → `200 { sessionId, route: "opencode_native" }`；旧队列未决 → `409 OC_ROUTE_CHANGED`。
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeCreateReq {
    pub request_id: String,
    pub directory: String,
    #[serde(default)]
    pub first_sentence: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeCreateRequestId {
    request_id: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeCreateRecoverReq {
    request_id: String,
    candidate_token: Option<String>,
    #[serde(default)]
    verify_only: bool,
}

fn valid_create_request_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn create_store_error(err: rusqlite::Error) -> NativeError {
    log::warn!("OpenCode 创建账本不可用: {err}");
    NativeError::new(
        action_codes::STORE_FAILED,
        "OpenCode creation record is unavailable",
    )
}

fn find_create_record(
    st: &RemoteState,
    device: &str,
    request_id: &str,
) -> Result<Option<CreateRecord>, NativeError> {
    st.store
        .with(|conn| opencode_creates::get(conn, device, request_id))
        .map_err(create_store_error)
}

fn update_create_record(
    st: &RemoteState,
    device: &str,
    before: &CreateRecord,
    after: &CreateRecord,
) -> Result<bool, NativeError> {
    st.store
        .with(|conn| opencode_creates::update(conn, device, before, after))
        .map_err(create_store_error)
}

fn create_response(status: StatusCode, record: &CreateRecord) -> Response {
    json_no_store(
        status,
        serde_json::json!({
            "requestId": record.request_id,
            "sessionId": record.session_id,
            "directory": record.project.path,
            "creation": if record.has_verified_creation() { "created" } else { "unconfirmed" },
            "window": record.window,
            "reasonCode": record.reason_code,
            "reason": record.reason,
            "firstSentenceStatus": record.first_sentence_status,
        }),
    )
}

fn repeat_create_response(
    record: &CreateRecord,
    directory: &str,
    first_sentence: Option<&str>,
) -> Response {
    if !record.matches_intent(directory, first_sentence) {
        return native_error_response(&NativeError::new(
            codes::OC_ACTION_INVALID,
            "the creation request ID already identifies another intent",
        ));
    }
    create_response(StatusCode::OK, record)
}

fn read_current_creation(st: &RemoteState, device: &str, request_id: &str) -> Response {
    let receipt = st.store.with(|conn| {
        let Some(mut record) = opencode_creates::get(conn, device, request_id)? else {
            return Ok(None);
        };
        if opencode_creates::first_sentence_confirmed(conn, device, &record)? {
            record.first_sentence_status = Some("confirmed".into());
            if record.window == CreateWindow::Opened {
                record.reason_code = None;
                record.reason = None;
            }
        }
        Ok(Some(record))
    });
    match receipt {
        Ok(Some(record)) => create_response(StatusCode::OK, &record),
        Ok(None) => create_not_found(),
        Err(err) => native_error_response(&create_store_error(err)),
    }
}

fn create_not_found() -> Response {
    json_no_store(
        StatusCode::NOT_FOUND,
        serde_json::json!({"error": "not_found"}),
    )
}

pub async fn native_create_status(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Query(req): Query<NativeCreateRequestId>,
) -> Response {
    let Some((device, _)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    read_current_creation(&st, &device, &req.request_id)
}

fn remote_write_epoch(st: &RemoteState) -> u64 {
    st.opencode_native
        .outbox_runtime()
        .epoch
        .load(std::sync::atomic::Ordering::SeqCst)
}

fn require_remote_write_epoch(st: &RemoteState, epoch: u64) -> Result<(), NativeError> {
    let valid = st.store.with(|conn| {
        crate::services::opencode_native::policy::remote_enabled_conn(&st.store, conn)
            && remote_write_epoch(st) == epoch
    });
    if !valid {
        return Err(crate::services::opencode_native::policy::remote_disabled());
    }
    Ok(())
}

/// 先保留请求 ID 和经过核验的服务，再发一次创建请求。重复请求只返回账本事实。
pub async fn native_create_session(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Json(req): Json<NativeCreateReq>,
) -> Response {
    use crate::services::opencode_native::{client::NativeClient, discovery::verify_service_info};
    use std::path::Path;

    let Some((device, name)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    if !native_platform_supported() {
        return json_error(
            StatusCode::CONFLICT,
            OC_PLATFORM_UNVERIFIED,
            OC_PLATFORM_UNVERIFIED,
            OC_PLATFORM_UNVERIFIED_REASON,
        );
    }
    if !valid_create_request_id(&req.request_id) {
        return bad_request();
    }
    match find_create_record(&st, &device, &req.request_id) {
        Ok(Some(record)) => {
            return repeat_create_response(&record, &req.directory, req.first_sentence.as_deref())
        }
        Ok(None) => {}
        Err(err) => return native_error_response(&err),
    }
    let write_epoch = remote_write_epoch(&st);
    // 串行同设备同请求的准备阶段，避免竞争请求在占位前各自创建目录。
    let prepare_key = format!("create\0{device}\0{}", req.request_id);
    let Ok(prepare) = st
        .opencode_native
        .legacy_lock(&prepare_key)
        .try_write_owned()
    else {
        return json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({"error": "conflict", "requestId": req.request_id}),
        );
    };
    match find_create_record(&st, &device, &req.request_id) {
        Ok(Some(record)) => {
            return repeat_create_response(&record, &req.directory, req.first_sentence.as_deref());
        }
        Ok(None) => {}
        Err(err) => return native_error_response(&err),
    }
    let first_sentence = req
        .first_sentence
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if first_sentence.is_some_and(|s| s.chars().count() > crate::remote::api::MAX_SEND_CHARS) {
        return bad_request();
    }
    if first_sentence.is_some() {
        if let Err(error) = require_remote_write_epoch(&st, write_epoch) {
            return native_error_response(&error);
        }
    }
    let mut project = match crate::inject::create_path::validate_existing(&req.directory) {
        Ok(directory) => Some(directory),
        Err(rej) => {
            let missing = std::fs::symlink_metadata(req.directory.trim())
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
            if !missing || rej.code != "directory_unresolved" {
                return bad_request_reason_detail(rej.code, &rej.message);
            }
            let mut parent = Path::new(req.directory.trim());
            while let Some(next) = parent.parent() {
                parent = next;
                if !std::fs::symlink_metadata(parent)
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                {
                    break;
                }
            }
            if let Err(error) =
                crate::inject::create_path::validate_existing(&parent.to_string_lossy())
            {
                return bad_request_reason_detail(error.code, &error.message);
            }
            None
        }
    };
    let path = Path::new(
        project
            .as_ref()
            .map_or(req.directory.trim(), |p| p.path.as_str()),
    );
    let hub = &st.opencode_native;
    let verified = async {
        let service = hub.discover_create_service(path)?;
        let client = NativeClient::for_create(service.clone())?;
        let info = client.read_json("/api/info", &[]).await?;
        verify_service_info(&info, &service)?;
        hub.verify_create_generation(path, &service)?;
        Ok::<_, NativeError>((service, client))
    }
    .await;
    let (service, client) = match verified {
        Ok(pinned) => pinned,
        Err(err) => return native_error_response(&err),
    };
    match st.store.with(|conn| {
        opencode_creates::reserve_directory_intent(
            conn,
            &device,
            &req.request_id,
            req.directory.trim(),
            first_sentence,
        )
    }) {
        Ok(true) => {}
        Ok(false) => {
            return json_no_store(
                StatusCode::CONFLICT,
                serde_json::json!({"error": "conflict", "requestId": req.request_id}),
            );
        }
        Err(err) => return native_error_response(&create_store_error(err)),
    }
    let project = match project.take() {
        Some(directory) => directory,
        None => match crate::inject::create_path::prepare_native_create_directory(&req.directory) {
            Ok(directory) => directory,
            Err(rej) => return bad_request_reason_detail(rej.code, &rej.message),
        },
    };
    if let Err(err) = verify_create_directory(&project) {
        return native_error_response(&err);
    }
    let record = CreateRecord::new(
        &device,
        req.request_id.clone(),
        project,
        &service,
        first_sentence.map(str::to_owned),
    );
    match st
        .store
        .with(|conn| opencode_creates::reserve(conn, &device, &record))
    {
        Ok(true) => {}
        Ok(false) => {
            return match find_create_record(&st, &device, &record.request_id) {
                Ok(Some(record)) => {
                    repeat_create_response(&record, &req.directory, req.first_sentence.as_deref())
                }
                Ok(None) => create_not_found(),
                Err(err) => native_error_response(&err),
            }
        }
        Err(err) => return native_error_response(&create_store_error(err)),
    }
    drop(prepare);
    let request_id = record.request_id.clone();
    let owner = device.clone();
    let work = Arc::clone(&st);
    let task = tokio::spawn(create_on_verified_service(
        work,
        device,
        name,
        record,
        service,
        client,
        write_epoch,
    ));
    match task.await {
        Ok(response) => response,
        Err(err) => {
            log::warn!("OpenCode 创建任务未正常返回: {err}");
            match find_create_record(&st, &owner, &request_id) {
                Ok(Some(record)) => create_response(StatusCode::OK, &record),
                Ok(None) => create_not_found(),
                Err(err) => native_error_response(&err),
            }
        }
    }
}

fn verify_create_directory(
    project: &crate::inject::create_path::CreateDirectory,
) -> Result<(), NativeError> {
    if project.still_current() {
        Ok(())
    } else {
        Err(NativeError::new(
            codes::OC_DIRECTORY_MISMATCH,
            "the selected project directory changed",
        ))
    }
}

async fn create_on_verified_service(
    st: Arc<RemoteState>,
    device: String,
    name: String,
    mut record: CreateRecord,
    service: crate::services::opencode_native::types::ServiceDescriptor,
    client: crate::services::opencode_native::client::NativeClient,
    write_epoch: u64,
) -> Response {
    use crate::services::opencode_native::projection::segment;
    use std::path::Path;
    let before = record.clone();
    let directory = Path::new(&record.project.path);
    if let Err(err) = st
        .opencode_native
        .verify_create_generation(directory, &service)
        .and_then(|_| verify_create_directory(&record.project))
    {
        return set_create_error(
            &st,
            &device,
            &before,
            record,
            err,
            CreateWindow::Blocked,
            StatusCode::CONFLICT,
        );
    }
    let expected_id = record
        .expected_session_id()
        .expect("new creation has a correlation key");
    let result = client
        .write_once(
            "/api/session",
            &serde_json::json!({
                "id": expected_id,
                "title": "New session",
                "location": {"directory": record.project.path},
                "metadata": {"tuvisCreateRequest": record.correlation_key},
            }),
        )
        .await;
    let created = match result {
        Ok(reply) if (200..300).contains(&reply.status) => reply.body,
        Ok(reply) => {
            let err = NativeError::new(
                codes::OC_HTTP_STATUS,
                &format!("OpenCode did not confirm creation: {}", reply.status),
            );
            return set_create_error(
                &st,
                &device,
                &before,
                record,
                err,
                CreateWindow::Pending,
                StatusCode::OK,
            );
        }
        Err(err) => {
            return set_create_error(
                &st,
                &device,
                &before,
                record,
                err,
                CreateWindow::Pending,
                StatusCode::OK,
            )
        }
    };
    let Some(sid) = created
        .as_ref()
        .and_then(|body| body.pointer("/data/id").or_else(|| body.get("id")))
        .and_then(serde_json::Value::as_str)
        .filter(|sid| *sid == expected_id && segment(sid).is_ok())
    else {
        let err = NativeError::new(
            codes::OC_RESPONSE_INVALID,
            "OpenCode did not return the reserved creation session ID",
        );
        return set_create_error(
            &st,
            &device,
            &before,
            record,
            err,
            CreateWindow::Pending,
            StatusCode::OK,
        );
    };
    record.session_id = Some(sid.to_owned());
    record.window = CreateWindow::Created;
    let saved = save_created_receipt(&st, &device, &before, &record);
    match saved {
        Ok(true) => {
            proceed_created_window(st, device, name, record, service, client, write_epoch).await
        }
        Ok(false) => match find_create_record(&st, &device, &record.request_id) {
            Ok(Some(current))
                if current.session_id == record.session_id
                    && current.matches_service(&service)
                    && current.window == CreateWindow::Created
                    && !current.window_attempted =>
            {
                proceed_created_window(st, device, name, current, service, client, write_epoch)
                    .await
            }
            Ok(Some(current)) => create_response(StatusCode::OK, &current),
            Ok(None) => create_not_found(),
            Err(err) => native_error_response(&err),
        },
        Err(err) => {
            record.reason_code = Some(err.code);
            record.reason = Some(err.message);
            create_response(StatusCode::OK, &record)
        }
    }
}

fn save_created_receipt(
    st: &RemoteState,
    device: &str,
    before: &CreateRecord,
    record: &CreateRecord,
) -> Result<bool, NativeError> {
    let _delivery = opencode_creates::WINDOW_DELIVERY
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    update_create_record(st, device, before, record)
}

fn set_create_error(
    st: &RemoteState,
    owner: &str,
    before: &CreateRecord,
    mut record: CreateRecord,
    err: NativeError,
    window: CreateWindow,
    status: StatusCode,
) -> Response {
    record.window = window;
    record.reason_code = Some(err.code);
    record.reason = Some(err.message);
    match update_create_record(st, owner, before, &record) {
        Ok(true) => create_response(status, &record),
        Ok(false) => read_current_creation(st, owner, &before.request_id),
        Err(err) => {
            log::warn!("OpenCode 创建结果暂未记账: {}", err.code);
            create_response(status, &record)
        }
    }
}

fn created_session(sid: &str, directory: &str) -> Session {
    Session {
        turn_termination: crate::session::TurnTermination::Unknown,
        dsh_instance_id: None,
        dsh_subagent: None,
        id: sid.to_owned(),
        agent_type: crate::session::AgentType::OpenCode,
        project_name: crate::monitor::project::project_name_from_path(directory),
        project_path: directory.to_owned(),
        title: None,
        git_branch: None,
        github_url: None,
        status: crate::session::SessionStatus::Waiting,
        last_message: None,
        last_message_role: None,
        last_message_subagent_report: false,
        flap_from_subagent_activity: false,
        last_activity_at: String::new(),
        pid: 0,
        cpu_usage: 0.0,
        active_subagent_count: 0,
        form: crate::session::ProcessForm::Cli,
        jump_supported: false,
        unread: false,
        unread_turned_green_at_ms: None,
    }
}

async fn confirm_created_target(
    st: &RemoteState,
    record: &CreateRecord,
    session: &Session,
    service: &crate::services::opencode_native::types::ServiceDescriptor,
    client: &crate::services::opencode_native::client::NativeClient,
) -> Result<crate::services::opencode_native::types::NativeTarget, NativeError> {
    use crate::services::opencode_native::{discovery::bind_session, projection::segment};
    use std::path::Path;
    let directory = Path::new(&record.project.path);
    let hub = &st.opencode_native;
    hub.verify_create_generation(directory, service)?;
    let sid = segment(&session.id)?;
    let native = client
        .read_json(&format!("/api/session/{sid}"), &[])
        .await?;
    let info = client.read_json("/api/info", &[]).await?;
    let target = bind_session(session, service, &info, &native)?;
    if let Some(key) = record.correlation_key.as_deref() {
        let data = native.get("data").unwrap_or(&native);
        if data
            .pointer("/metadata/tuvisCreateRequest")
            .and_then(serde_json::Value::as_str)
            != Some(key)
        {
            return Err(NativeError::new(
                codes::OC_RESPONSE_INVALID,
                "native creation correlation could not be verified",
            ));
        }
    }
    if target.directory != directory {
        return Err(NativeError::new(
            codes::OC_DIRECTORY_MISMATCH,
            "native session directory does not match the selected project",
        ));
    }
    hub.verify_create_generation(directory, service)?;
    verify_create_directory(&record.project)?;
    Ok(target)
}

async fn proceed_created_window(
    st: Arc<RemoteState>,
    device: String,
    name: String,
    mut record: CreateRecord,
    service: crate::services::opencode_native::types::ServiceDescriptor,
    client: crate::services::opencode_native::client::NativeClient,
    write_epoch: u64,
) -> Response {
    use crate::inject::restore_pending::{self, RestoreFlow};
    let session = created_session(
        record.session_id.as_deref().expect("known creation ID"),
        &record.project.path,
    );
    let target = match confirm_created_target(&st, &record, &session, &service, &client).await {
        Ok(target) => target,
        Err(err) => {
            let window = if err.code == codes::OC_DIRECTORY_MISMATCH {
                CreateWindow::Blocked
            } else if record.window == CreateWindow::Failed {
                CreateWindow::Failed
            } else {
                CreateWindow::Pending
            };
            return set_create_error(
                &st,
                &device,
                &record,
                record.clone(),
                err,
                window,
                StatusCode::CONFLICT,
            );
        }
    };
    let mut retry_allowed = false;
    for attempt in 0..2 {
        let before = record.clone();
        let create_window = matches!(record.window, CreateWindow::Created | CreateWindow::Failed)
            || (record.window == CreateWindow::Pending && !record.window_attempted);
        record.creation_verified = true;
        if create_window {
            record.window = CreateWindow::Opening;
            record.window_attempted = true;
        }
        if !create_window && before.creation_verified {
            break;
        }
        match update_create_record(&st, &device, &before, &record) {
            Ok(true) => {
                retry_allowed = create_window;
                break;
            }
            Ok(false) if attempt == 0 => {
                match find_create_record(&st, &device, &before.request_id) {
                    Ok(Some(current))
                        if current.session_id == before.session_id
                            && current.matches_service(&service)
                            && current.window == CreateWindow::Created
                            && !current.window_attempted =>
                    {
                        record = current;
                    }
                    Ok(Some(current)) => return create_response(StatusCode::OK, &current),
                    Ok(None) => return create_not_found(),
                    Err(err) => return native_error_response(&err),
                }
            }
            Ok(false) => return read_current_creation(&st, &device, &before.request_id),
            Err(err) => return native_error_response(&err),
        }
    }
    let before = record.clone();
    if record.window == CreateWindow::Opened && !retry_allowed {
        let hub = st.opencode_native.clone();
        let project = record.project.clone();
        let check_session = session.clone();
        let check_service = service.clone();
        let expected_pid = record.confirmed_window.as_ref().map(|window| window.pid);
        let observed = tokio::task::spawn_blocking(move || {
            restore_pending::created_window_identity(
                &check_session,
                &hub,
                &check_service,
                &project,
                expected_pid,
            )
        })
        .await
        .ok()
        .flatten();
        if observed.as_ref() != record.confirmed_window.as_ref() || observed.is_none() {
            let mut current = record.clone();
            current.window = CreateWindow::Pending;
            current.reason_code = Some("OC_RESTORE_PENDING".into());
            return create_response(StatusCode::OK, &current);
        }
    }
    if record.window != CreateWindow::Opened {
        let spawner = st.resume_spawner.clone();
        let hub = st.opencode_native.clone();
        let project = record.project.clone();
        let restore_session = session.clone();
        let restore_service = service.clone();
        let restore = tokio::task::spawn_blocking(move || {
            if retry_allowed {
                restore_pending::open_created_opencode(
                    &restore_session,
                    spawner.as_ref(),
                    &hub,
                    &restore_service,
                    &project,
                )
            } else {
                Ok(restore_pending::recheck_created_opencode(
                    &restore_session,
                    &hub,
                    &restore_service,
                    &project,
                ))
            }
        })
        .await;
        record.reason_code = None;
        record.reason = None;
        record.window = match restore {
            Ok(Ok((
                RestoreFlow::Dispatched { confirmed: true } | RestoreFlow::PendingConfirmed,
                Some(window),
            ))) => {
                record.confirmed_window = Some(window);
                CreateWindow::Opened
            }
            Ok(Ok((RestoreFlow::Abandoned, _))) => CreateWindow::Failed,
            Ok(Err(err)) => {
                let code = restore_pending::created_target_error_code(&err)
                    .or_else(|| crate::inject::resume::resume_validation_error_code(&err));
                record.reason_code = code.map(str::to_owned);
                let window = match code {
                    Some(codes::OC_DIRECTORY_MISMATCH) => CreateWindow::Blocked,
                    Some(_) if restore_pending::created_target_error_code(&err).is_some() => {
                        CreateWindow::Pending
                    }
                    _ => CreateWindow::Failed,
                };
                record.reason = Some(err);
                record.window_attempted = false;
                window
            }
            Ok(Ok(_)) => {
                record.reason_code = Some("OC_RESTORE_PENDING".into());
                CreateWindow::Pending
            }
            Err(err) => {
                log::warn!("OpenCode 创建后的起窗任务没有完成: {err}");
                record.reason_code = Some("OC_RESTORE_PENDING".into());
                CreateWindow::Pending
            }
        };
        if !retry_allowed
            && before.window == CreateWindow::Opening
            && record.window != CreateWindow::Opened
        {
            return create_response(StatusCode::OK, &before);
        }
        match update_create_record(&st, &device, &before, &record) {
            Ok(true) => {}
            Ok(false) => return read_current_creation(&st, &device, &before.request_id),
            Err(err) => return native_error_response(&err),
        }
    }
    if record.window == CreateWindow::Opened && record.first_sentence.is_some() {
        send_created_first_sentence(
            &st,
            &device,
            &name,
            &session,
            &target,
            &service,
            &mut record,
            write_epoch,
        )
        .await;
    }
    create_response(StatusCode::OK, &record)
}

pub async fn native_create_preview(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Query(req): Query<NativeCreateRequestId>,
) -> Response {
    let Some((device, _)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    let record = match find_create_record(&st, &device, &req.request_id) {
        Ok(Some(record)) => record,
        Ok(None) => return create_not_found(),
        Err(err) => return native_error_response(&err),
    };
    let Some(sid) = record
        .session_id
        .as_deref()
        .filter(|_| record.window != CreateWindow::Blocked)
    else {
        return create_not_found();
    };
    let session = created_session(sid, &record.project.path);
    let preview = async {
        verify_create_directory(&record.project)?;
        let service = st
            .opencode_native
            .discover_create_service(std::path::Path::new(&record.project.path))?;
        let preview = st
            .opencode_native
            .preview_candidate(&session, &device)
            .await?;
        st.opencode_native.confirm_create_candidate(
            &session,
            &device,
            &preview.preview_token,
            &service,
        )?;
        Ok::<_, NativeError>(preview)
    }
    .await;
    match preview {
        Ok(preview) => json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "previewToken": preview.preview_token,
                "sessionId": session.id,
                "directory": preview.target.directory,
                "serviceId": preview.target.runtime.service_id,
                "servicePid": preview.target.runtime.pid,
            }),
        ),
        Err(err) => native_error_response(&err),
    }
}

pub async fn native_create_recover(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Json(req): Json<NativeCreateRecoverReq>,
) -> Response {
    use crate::services::opencode_native::{client::NativeClient, discovery::verify_service_info};
    let Some((device, name)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    let mut record = match find_create_record(&st, &device, &req.request_id) {
        Ok(Some(record)) => record,
        Ok(None) => return create_not_found(),
        Err(err) => return native_error_response(&err),
    };
    let write_epoch = remote_write_epoch(&st);
    if record.window == CreateWindow::Blocked || (req.verify_only && record.has_verified_creation())
    {
        return create_response(StatusCode::OK, &record);
    }
    let recovering_receipt = req.verify_only || record.session_id.is_none();
    let expected_id = record.expected_session_id();
    let Some(sid) = record.session_id.as_deref().or(expected_id.as_deref()) else {
        return create_response(StatusCode::OK, &record);
    };
    let session = created_session(sid, &record.project.path);
    let verified = async {
        let service = st
            .opencode_native
            .discover_create_service(std::path::Path::new(&record.project.path))?;
        if !record.matches_service(&service) {
            if recovering_receipt {
                return Err(NativeError::new(
                    codes::OC_GENERATION_MISMATCH,
                    "only the verified creation service may resolve a missing receipt",
                ));
            }
            let token = req.candidate_token.as_deref().ok_or_else(|| {
                NativeError::new(
                    codes::OC_GENERATION_MISMATCH,
                    "the creation service changed; confirm the new target separately",
                )
            })?;
            st.opencode_native
                .confirm_create_candidate(&session, &device, token, &service)?;
        }
        let client = NativeClient::for_create(service.clone())?;
        let info = client.read_json("/api/info", &[]).await?;
        verify_service_info(&info, &service)?;
        Ok::<_, NativeError>((service, client))
    }
    .await;
    let (service, client) = match verified {
        Ok(verified) => verified,
        Err(err) => {
            record.reason_code = Some(err.code);
            record.reason = Some(err.message);
            if record.window == CreateWindow::Opened {
                record.window = CreateWindow::Pending;
            }
            return create_response(StatusCode::OK, &record);
        }
    };
    if recovering_receipt {
        if let Err(err) = confirm_created_target(&st, &record, &session, &service, &client).await {
            record.reason_code = Some(err.code);
            record.reason = Some(err.message);
            return create_response(StatusCode::OK, &record);
        }
        let before = record.clone();
        record.session_id = Some(session.id.clone());
        record.creation_verified = true;
        if !record.window_attempted {
            record.window = CreateWindow::Created;
        }
        record.reason_code = None;
        record.reason = None;
        return match save_created_receipt(&st, &device, &before, &record) {
            Ok(true) => create_response(StatusCode::OK, &record),
            Ok(false) => match find_create_record(&st, &device, &req.request_id) {
                Ok(Some(current)) => create_response(StatusCode::OK, &current),
                Ok(None) => create_not_found(),
                Err(err) => native_error_response(&err),
            },
            Err(err) => native_error_response(&err),
        };
    }
    if !record.matches_service(&service) {
        if let Err(err) = confirm_created_target(&st, &record, &session, &service, &client).await {
            record.reason_code = Some(err.code);
            record.reason = Some(err.message);
            return create_response(StatusCode::CONFLICT, &record);
        }
        let before = record.clone();
        record.adopt_service(&service);
        match update_create_record(&st, &device, &before, &record) {
            Ok(true) => {}
            Ok(false) => return read_current_creation(&st, &device, &before.request_id),
            Err(err) => return native_error_response(&err),
        }
    }
    proceed_created_window(st, device, name, record, service, client, write_epoch).await
}

#[allow(
    clippy::too_many_arguments,
    reason = "授权、目标和事务锚点独立传入，避免在校验前丢失或混用。"
)]
async fn send_created_first_sentence(
    st: &RemoteState,
    device: &str,
    name: &str,
    session: &Session,
    target: &crate::services::opencode_native::types::NativeTarget,
    service: &crate::services::opencode_native::types::ServiceDescriptor,
    record: &mut CreateRecord,
    write_epoch: u64,
) {
    use crate::services::opencode_native::types::{DeliveryKind, NativeOperation, SendPayload};
    let hub = &st.opencode_native;
    let before = record.clone();
    let Some(text) = record.first_sentence.clone() else {
        return;
    };
    let result = match hub.verify(device, &record.first_action_id).await {
        Ok(view) => Ok(view),
        Err(err) if err.code == action_codes::NOT_FOUND => {
            async {
                require_remote_write_epoch(st, write_epoch)?;
                let window = crate::inject::restore_pending::created_window_identity(
                    session,
                    hub,
                    service,
                    &record.project,
                    record.confirmed_window.as_ref().map(|window| window.pid),
                )
                .ok_or_else(|| {
                    NativeError::new(
                        codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                        "the original created window has not been confirmed for sending",
                    )
                })?;
                if record.confirmed_window.as_ref() != Some(&window) {
                    return Err(NativeError::new(
                        codes::OC_BINDING_STALE,
                        "the original created window changed",
                    ));
                }
                let binding_token = hub
                    .claim_created_route(device, &record.request_id, target, &window)
                    .await?;
                let actor = NativeActor {
                    device_id: device.to_owned(),
                    device_name: name.to_owned(),
                    signature_enabled: st
                        .store
                        .with(crate::inject::normalize::message_signature_enabled_conn),
                };
                let action_id = record.first_action_id.clone();
                let command = NativeCommand {
                    action_id: action_id.clone(),
                    session_id: session.id.clone(),
                    binding_token,
                    operation: NativeOperation::Send(SendPayload {
                        text,
                        attachment_paths: Vec::new(),
                        delivery: DeliveryKind::Queue,
                        client_message_id: format!("msg_{action_id}"),
                    }),
                };
                hub.execute_pinned(&actor, session, command, Some(target))
                    .await
            }
            .await
        }
        Err(err) => Err(err),
    };
    match result {
        Ok(view) => {
            record.first_sentence_status = serde_json::to_value(view.state)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned));
            record.reason_code = view.reason_code;
            record.reason = None;
            if view.state == crate::services::opencode_native::types::ActionState::Confirmed {
                record.first_sentence = None;
            }
        }
        Err(err) => {
            record.reason_code = Some(err.code);
            record.reason = Some(err.message);
        }
    }
    match update_create_record(st, device, &before, record) {
        Ok(true) => {}
        Ok(false) => {
            if let Ok(Some(latest)) = find_create_record(st, device, &before.request_id) {
                *record = latest;
            }
        }
        Err(err) => log::warn!("OpenCode 新建首句结果暂未记账: {}", err.code),
    }
}

pub async fn native_route_native(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    body: Result<Json<RouteNativeReq>, axum::extract::rejection::JsonRejection>,
) -> Response {
    if !crate::services::opencode_native::policy::remote_enabled(&st.store) {
        if device_identity(&st, &headers).is_none() {
            return forbidden_defense();
        }
        return native_error_response(&crate::services::opencode_native::policy::remote_disabled());
    }
    // Windows 显式重选走逐窗路由表（`opencode_windows_window_routes`），与单槽
    // `opencode_actions` 路由完全隔离。分支常量恒真只用于让两侧实现保持编译，
    // 避免同文件两套链路互相把对方变成死代码；非 Windows 构建不定义该常量。
    #[cfg(windows)]
    if WINDOWS_PER_WINDOW_RESELECT {
        return windows_native_route_native(st, headers, body).await;
    }
    // J5（重选链总耗时）：handler 级单行结构化日志——健康链基线与慢链观测共用
    // （IG-f2 >90s 慢链观测归档；分段拆分需 projection 重构，属后续批申报）。
    let _j5 = J5TimingGuard("route_native", std::time::Instant::now());
    let Json(req) = match body {
        Ok(v) => v,
        Err(_) => return bad_request(),
    };
    let sid = req.session_id.trim().to_owned();
    if sid.is_empty() {
        return bad_request();
    }
    // 非 Windows 单槽链路没有逐窗路由，windowIdentity 仅由 Windows 分支消费。
    let _ = req.window_identity.as_deref();
    let Some(request_id) = req.request_id.clone() else {
        return execute_native_reselect(&st, &headers, req, None).await;
    };
    if !valid_create_request_id(&request_id) {
        return bad_request();
    }
    let Some((device, _)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    match st
        .store
        .with(|conn| opencode_reselect::reserve(conn, &device, &sid, &request_id))
    {
        Ok(true) => {}
        Ok(false) => return read_native_reselect(&st, &device, &sid, &request_id),
        Err(err) => return native_error_response(&create_store_error(err)),
    }
    let work = st.clone();
    let task_device = device.clone();
    let task_session = sid.clone();
    let task_request = request_id.clone();
    let run = tokio::spawn(async move {
        let started = std::time::Instant::now();
        let result =
            execute_native_reselect(&work, &headers, req, Some((&task_device, &task_request)))
                .await;
        log::info!(
            "opencode_reselect request_id={} stage=operation total_ms={} status={}",
            task_request,
            started.elapsed().as_millis(),
            result.status().as_u16()
        );
        if !result.status().is_success() {
            if let Err(err) = work.store.with(|conn| {
                opencode_reselect::finish(conn, &task_device, &task_session, &task_request, None)
            }) {
                log::warn!("OpenCode 重选结果未能记账: {err}");
            }
            return result;
        }
        read_native_reselect(&work, &task_device, &task_session, &task_request)
    });
    run.await
        .unwrap_or_else(|_| read_native_reselect(&st, &device, &sid, &request_id))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReselectStatusReq {
    session_id: String,
    request_id: String,
    /// Windows 逐窗重选的窗口身份（可选；缺省时仅在收据唯一命中时成立）。
    #[serde(default)]
    window_identity: Option<String>,
}

pub async fn native_reselect_status(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Query(req): Query<ReselectStatusReq>,
) -> Response {
    // Windows 收据按 `(device, session, window_identity, request)` 持久化；状态查询
    // 只读收据与路由行，绝不重放确认或改写路由（零重复切换）。
    #[cfg(windows)]
    if WINDOWS_PER_WINDOW_RESELECT {
        return windows_native_reselect_status(st, headers, req).await;
    }
    let Some((device, _)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    if !valid_create_request_id(&req.request_id) || req.session_id.trim().is_empty() {
        return bad_request();
    }
    // 非 Windows 单槽收据不按窗口隔离，windowIdentity 仅由 Windows 分支消费。
    let _ = req.window_identity.as_deref();
    read_native_reselect(&st, &device, &req.session_id, &req.request_id)
}

fn read_native_reselect(st: &RemoteState, device: &str, session: &str, request: &str) -> Response {
    use crate::database::dao::{opencode_actions, opencode_pinned_windows};
    let result = st.store.with(|conn| {
        let Some(receipt) = opencode_reselect::get(conn, device, session, request)? else {
            return Ok::<_, rusqlite::Error>(None);
        };
        let mut value = serde_json::json!({"sessionId": session, "requestId": request});
        match receipt {
            ReselectReceipt::InProgress => value["state"] = serde_json::json!("in_progress"),
            ReselectReceipt::NotApplied => value["state"] = serde_json::json!("not_applied"),
            ReselectReceipt::Committed(receipt) => {
                let route = opencode_actions::route_conn(conn, session)?;
                let window = opencode_pinned_windows::pinned_window_conn(conn, session)?;
                let current = route.is_some_and(|route| route.route_version == receipt.route_version && route.to_target(session).is_some_and(|target| st.opencode_native.binding_token_for(&target) == receipt.binding_token) && route.route_state == opencode_actions::ROUTE_ACTIVE)
                    && window.is_some_and(|window| window.window_pid == i64::from(receipt.window.pid)
                        && window.window_started_at_ms == receipt.window.started_at_ms
                        && window.window_boot == receipt.window.boot);
                value = serde_json::json!({
                    "sessionId": session, "requestId": request, "state": "committed", "current": current,
                    "route": ROUTE_NATIVE, "routeVersion": receipt.route_version,
                    "bindingToken": receipt.binding_token, "window": receipt.window,
                });
            }
        }
        Ok(Some(value))
    });
    match result {
        Ok(Some(value)) => json_no_store(StatusCode::OK, value),
        Ok(None) => create_not_found(),
        Err(err) => native_error_response(&create_store_error(err)),
    }
}

/// Windows 逐窗重选三链路的分派常量。
///
/// 恒真只用于让单槽实现保持编译（非 Windows 仍走 `opencode_actions` 路由），
/// 避免同一文件里两套链路把对方变成死代码；非 Windows 构建不定义该常量。
#[cfg(windows)]
const WINDOWS_PER_WINDOW_RESELECT: bool = true;

/// 候选预览凭据有效期：与单槽预览同一量级（60s，够看完目录摘要再确认）。
#[cfg(windows)]
const WINDOWS_RESELECT_PREVIEW_TTL_MS: i64 = 60_000;

/// 进程内候选凭据上限：预览只是短时意图，超界按最早到期淘汰，不扩大状态面。
#[cfg(windows)]
const WINDOWS_RESELECT_PIN_CAPACITY: usize = 256;

/// 一次预览固定的候选（逐窗路由表的完整候选事实 + 预览目标绑定）。
///
/// 这些字段**只来自同一次已核验的只读投影与登记发现链**：窗口键来自观察注册表，
/// 服务代际/目录/地址/projectID 来自已发布目标 + 认证读，绝不从旧路由行或裸 SID
/// 反推。确认时重跑同一组装并要求逐字段相等，候选变化即拒绝。
#[cfg(windows)]
#[derive(Debug, Clone, PartialEq, Eq)]
struct WindowsReselectCandidate {
    key: crate::database::dao::opencode_windows_window_routes::RouteKey,
    window_started_at_ms: i64,
    service_id: String,
    runtime_pid: i64,
    runtime_started_at_ms: i64,
    service_creation: i64,
    directory: String,
    normalized_address: Option<String>,
    location: String,
    project_id: Option<String>,
    binding_token: String,
    /// 预览时该窗既有路由行的版本；`None` = 本窗尚无持久路由行（首次插入）。
    original_route_version: Option<i64>,
}

#[cfg(windows)]
impl WindowsReselectCandidate {
    fn next_route_version(&self) -> i64 {
        self.original_route_version.map_or(1, |version| version + 1)
    }

    fn route_candidate(
        &self,
        project_id: String,
        normalized_address: String,
        now: i64,
    ) -> crate::database::dao::opencode_windows_window_routes::RouteCandidate {
        crate::database::dao::opencode_windows_window_routes::RouteCandidate {
            window_started_at_ms: self.window_started_at_ms,
            anchor_route_version: self.original_route_version.unwrap_or(1),
            service_id: self.service_id.clone(),
            runtime_pid: self.runtime_pid,
            runtime_started_at_ms: self.runtime_started_at_ms,
            service_creation: self.service_creation,
            directory: self.directory.clone(),
            normalized_address,
            location: self.location.clone(),
            project_id: Some(project_id),
            route_state: "active".to_owned(),
            expected_version: None,
            now,
        }
    }
}

/// 进程内预览凭据：只被同一设备、同一会话、同一窗口身份的确认消费。
#[cfg(windows)]
#[derive(Clone)]
struct WindowsReselectPin {
    device_id: String,
    session_id: String,
    candidate: WindowsReselectCandidate,
    expires_at: std::time::Instant,
}

#[cfg(windows)]
fn windows_reselect_pins() -> &'static std::sync::Mutex<HashMap<String, WindowsReselectPin>> {
    static PINS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, WindowsReselectPin>>> =
        std::sync::OnceLock::new();
    PINS.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

#[cfg(windows)]
fn issue_windows_reselect_pin(pin: WindowsReselectPin) -> String {
    let mut bytes = [0u8; 16];
    rand::fill(&mut bytes);
    let token = bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let mut pins = windows_reselect_pins()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let now = std::time::Instant::now();
    pins.retain(|_, pin| pin.expires_at > now);
    if pins.len() >= WINDOWS_RESELECT_PIN_CAPACITY {
        if let Some(oldest) = pins
            .iter()
            .min_by_key(|(_, pin)| pin.expires_at)
            .map(|(token, _)| token.clone())
        {
            pins.remove(&oldest);
        }
    }
    pins.insert(token.clone(), pin);
    token
}

#[cfg(windows)]
#[allow(
    clippy::result_large_err,
    reason = "保留 Axum 错误响应的状态、头与正文，由调用方原样返回。"
)]
fn windows_reselect_pin(
    token: &str,
    device: &str,
    session: &str,
) -> Result<WindowsReselectPin, Response> {
    let mut pins = windows_reselect_pins()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let now = std::time::Instant::now();
    pins.retain(|_, pin| pin.expires_at > now);
    let Some(pin) = pins.get(token) else {
        return Err(native_error_response(&NativeError::new(
            codes::OC_BINDING_STALE,
            "the previewed native candidate is missing or expired",
        )));
    };
    if pin.device_id != device || pin.session_id != session {
        return Err(native_error_response(&NativeError::new(
            codes::OC_BINDING_STALE,
            "the previewed native candidate belongs to another device or session",
        )));
    }
    Ok(pin.clone())
}

/// 设备复核三态（与 `/view` 同口径）：仅真实无效返回 403，锁忙/查询失败返回 503
/// `OC_READ_BUSY`——只读请求不能把 SQLite 忙误折成撤权。
#[cfg(windows)]
fn windows_read_device_rejection(st: &RemoteState, device: &str) -> Option<Response> {
    match st.store.try_with(|conn| {
        super::pairing::device_valid_checked(conn, device, chrono::Utc::now().timestamp_millis())
    }) {
        Some(Ok(true)) => None,
        Some(Ok(false)) => Some(forbidden_defense()),
        Some(Err(_)) | None => Some(native_error_response(&NativeError::new(
            codes::OC_READ_BUSY,
            "native read delivery is busy",
        ))),
    }
}

/// 显式重选被未决动作挡住时的统一回执（与单槽链路同码同文案分流）。
///
/// 本回执只分流文案（旧队列 vs 原生动作），不列出未决 id；按窗过滤由调用方的
/// `unresolved_for_window_conn` 屏障完成——兄弟窗的未决行不会走到这里。
#[cfg(windows)]
fn windows_reselect_pending_response(st: &RemoteState, session: &str) -> Response {
    let legacy_pending = st
        .store
        .with(|conn| {
            crate::database::dao::inject_queue::count_opencode_pending_for_session_conn(
                conn, session,
            )
        })
        .unwrap_or(0)
        > 0;
    let reason = if legacy_pending {
        OC_ROUTE_HELD_LEGACY_REASON
    } else {
        OC_ROUTE_HELD_NATIVE_ACTION_REASON
    };
    json_error(
        StatusCode::CONFLICT,
        OC_ROUTE_CHANGED,
        OC_ROUTE_CHANGED,
        reason,
    )
}

/// 选中窗口的完整键 + 观察事实（逐窗重选的唯一窗口身份来源）。
#[cfg(windows)]
#[derive(Clone)]
struct WindowsReselectWindowContext {
    window_identity: String,
    window_started_at_ms: i64,
    key: crate::database::dao::opencode_windows_window_routes::RouteKey,
}

/// 解析并校验窗口身份：未给身份时只接受会话当前唯一窗；给了身份必须是当前观察
/// 里的唯一匹配。窗口键 = 观察插件 boot + 进程创建代际 + pid + 进程启动时刻哈希，
/// 缺任一证即拒绝（不用 SID 或扫描卡顶替）。
#[cfg(windows)]
#[allow(
    clippy::result_large_err,
    reason = "保留 Axum 错误响应的状态、头与正文，由调用方原样返回。"
)]
fn windows_reselect_window_context(
    st: &Arc<RemoteState>,
    session_id: &str,
    identity: Option<&str>,
) -> Result<WindowsReselectWindowContext, Response> {
    let opened = st.opencode_native.windows_opened_sessions(Some(session_id));
    let mut matches = opened
        .into_iter()
        .filter(|window| identity.is_none_or(|identity| window.identity == identity));
    let Some(window) = matches.next() else {
        return Err(native_error_response(&NativeError::new(
            codes::OC_BINDING_STALE,
            "native window identity is no longer current",
        )));
    };
    if matches.next().is_some() {
        return Err(native_error_response(&NativeError::new(
            codes::OC_RUNTIME_UNVERIFIED,
            "multiple current OpenCode windows require an explicit selection",
        )));
    }
    let Some(boot) = window.boot.clone().filter(|boot| !boot.trim().is_empty()) else {
        return Err(native_error_response(&NativeError::new(
            codes::OC_RUNTIME_UNVERIFIED,
            "the selected window boot generation is unavailable",
        )));
    };
    let creation = i64::try_from(window.process_creation).map_err(|_| {
        native_error_response(&NativeError::new(
            codes::OC_RUNTIME_UNVERIFIED,
            "the selected window creation identity is invalid",
        ))
    })?;
    if window.pid == 0 || creation <= 0 {
        return Err(native_error_response(&NativeError::new(
            codes::OC_RUNTIME_UNVERIFIED,
            "the selected window process identity is unavailable",
        )));
    }
    let Some(locked) =
        crate::monitor::opencode_observation::fresh_opened_window_for_pid(session_id, window.pid)
    else {
        return Err(native_error_response(&NativeError::new(
            codes::OC_RUNTIME_UNVERIFIED,
            "the selected window is no longer a fresh observed target",
        )));
    };
    if locked.boot.as_deref() != Some(boot.as_str())
        || locked.started_at_ms <= 0
        || crate::monitor::opencode_observation::windows_window_key(
            &locked,
            window.process_creation,
        ) != window.identity
    {
        return Err(native_error_response(&NativeError::new(
            codes::OC_RUNTIME_UNVERIFIED,
            "the selected window generation changed",
        )));
    }
    let key = crate::database::dao::opencode_windows_window_routes::RouteKey {
        session_id: session_id.to_owned(),
        window_identity: window.identity.clone(),
        window_pid: i64::from(window.pid),
        window_creation: creation,
        window_boot: boot,
    };
    Ok(WindowsReselectWindowContext {
        window_identity: window.identity,
        window_started_at_ms: locked.started_at_ms,
        key,
    })
}

#[cfg(windows)]
#[allow(
    clippy::result_large_err,
    reason = "保留 Axum 错误响应的状态、头与正文，由调用方原样返回。"
)]
fn windows_reselect_session(
    st: &Arc<RemoteState>,
    session_id: &str,
    identity: &str,
) -> Result<Session, Response> {
    super::api::find_opencode_window_session(st, session_id, identity).ok_or_else(|| {
        native_error_response(&NativeError::new(
            codes::OC_BINDING_STALE,
            "native window identity is no longer current",
        ))
    })
}

/// 登记服务端点的回环 socket 地址（逐窗路由行的 `normalized_address`）。
///
/// 只接受字面回环 IP：`localhost` 无法证明对端是 `127.0.0.1` 还是 `::1`，猜一个
/// 会让重选写出一条永远不匹配的路由行——宁可 fail closed，交给后续批次补证。
#[cfg(windows)]
fn windows_reselect_loopback_address(endpoint: &reqwest::Url) -> Option<std::net::SocketAddr> {
    if endpoint.scheme() != "http" {
        return None;
    }
    let host = endpoint.host_str()?;
    let ip: std::net::IpAddr = host.trim_matches(['[', ']']).parse().ok()?;
    ip.is_loopback()
        .then(|| std::net::SocketAddr::new(ip, endpoint.port_or_known_default().unwrap_or(80)))
}

/// Windows 候选组装：纯只读投影（窗口/服务/会话强互证，零发布、零凭据登记）+
/// 登记发现链（认证读回 projectID/目录/版本）。
///
/// 预览与确认都跑本函数；确认要求结果与预览逐字段相等——候选（窗口键、服务代际、
/// 目录、地址、projectID、绑定）任一变化都拒绝，绝不写一条"看起来像"的路由行。
/// 候选令牌与 `/view` 下发的令牌同源（同一窗口 scope）；预览不发布读取快照、
/// 不认领路由、不改路由行，确认只做逐窗路由行 CAS（见 `windows_execute_reselect`）。
#[cfg(windows)]
#[allow(
    clippy::result_large_err,
    reason = "保留 Axum 错误响应的状态、头与正文，由调用方原样返回。"
)]
async fn windows_reselect_candidate(
    st: &Arc<RemoteState>,
    device: &str,
    session: &Session,
    context: &WindowsReselectWindowContext,
) -> Result<WindowsReselectCandidate, Response> {
    let projection = st
        .opencode_native
        .windows_preview_readonly_projection(session, Some(&context.window_identity), Some(device))
        .await
        .map_err(|error| native_error_response(&error))?;
    // 独立的当前实际归属证明：唯一选中窗 + TUI/服务双方创建代际互证。摘要缺席
    // 或未证一律拒绝（观察参数、旧路由行与裸 SID 都不能补造候选）。
    let Some(evidence) = projection.evidence else {
        return Err(native_error_response(&NativeError::new(
            codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
            "the selected window ownership is unverified",
        )));
    };
    if evidence.ownership != "verified" {
        return Err(native_error_response(&NativeError::new(
            codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
            "the selected window ownership is unverified",
        )));
    }
    // 目标只能来自本次纯只读投影（与 `/view` 同一次窗口/服务/目录核验），不再从
    // 已发布缓存反查——预览全程零发布、零凭据登记。
    let target = projection.target;
    if target.session_id != session.id {
        return Err(native_error_response(&NativeError::new(
            codes::OC_RESPONSE_INVALID,
            "the readonly native projection does not match its session",
        )));
    }
    let directory = target.directory.to_string_lossy().into_owned();
    // 逐窗路由行的 location 与 `/view` 路由裁决同源：本次投影实际采用的原生目录串。
    let location = projection.location;
    if location.trim().is_empty() {
        return Err(native_error_response(&NativeError::new(
            codes::OC_DIRECTORY_MISMATCH,
            "native session directory is unresolved",
        )));
    }
    let mut scoped = session.clone();
    // 登记服务（托管 A）：认证读同一服务，回读本次会话的 projectID 与原生目录；
    // 认证读目标必须就是本次只读投影的目标（服务代际/目录/会话全等 + 同一窗口
    // scope 的绑定令牌）。
    //
    // 独立 B1 服务没有登记凭据可认证读取：预览按已核验投影固定候选（目标/目录/
    // 绑定都成立），但 projectID 与对端地址无法证明——确认阶段 fail closed 且零
    // 路由写（本批生产准入仅托管 A，B1 不参与重选确认）。
    let (project_id, normalized_address) = if evidence.service_topology == "registered"
        && evidence.launch_form.as_deref() == Some("managed")
    {
        // 登记发现链：只接受托管 A（无 `--server` 的普通窗口）。
        let state_file = st.opencode_native.registration_file().to_path_buf();
        let descriptor = tokio::task::spawn_blocking(move || {
            crate::services::opencode_native::discover(
                &crate::services::opencode_native::DiscoveryInput {
                    state_file,
                    home: std::path::PathBuf::new(),
                },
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
        })
        .await
        .map_err(|_| internal())?
        .map_err(|error| native_error_response(&error))?;
        if descriptor.explicit || descriptor.runtime != target.runtime {
            return Err(native_error_response(&NativeError::new(
                codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                "the selected window is not bound to the registered native service",
            )));
        }
        // 认证读同一服务：`/api/info` + 原会话完成服务代际/会话 ID/目录三重核对，
        // 并取回本次会话的 projectID（同目录可能生成不同 projectID，绝不沿用旧行）。
        let client = crate::services::opencode_native::NativeClient::new(descriptor.clone())
            .map_err(|error| native_error_response(&error))?;
        let info = client
            .read_json("/api/info", &[])
            .await
            .map_err(|error| native_error_response(&error))?;
        let sid_segment = crate::services::opencode_native::projection::segment(&session.id)
            .map_err(|error| native_error_response(&error))?;
        let native = client
            .read_json(&format!("/api/session/{sid_segment}"), &[])
            .await
            .map_err(|error| native_error_response(&error))?;
        let native_root = native
            .get("data")
            .filter(|value| value.is_object())
            .unwrap_or(&native);
        if scoped.project_path.trim().is_empty() {
            let location = native_root
                .pointer("/location/directory")
                .and_then(|value| value.as_str())
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| {
                    native_error_response(&NativeError::new(
                        codes::OC_DIRECTORY_MISMATCH,
                        "native session directory is unresolved",
                    ))
                })?;
            scoped.project_path = location.to_owned();
        }
        let bound =
            crate::services::opencode_native::bind_session(&scoped, &descriptor, &info, &native)
                .map_err(|error| native_error_response(&error))?;
        // 令牌核对必须用**本次只读投影的同一窗口 scope** 复算：Windows `/view` 下发的
        // binding_token 恒含窗口作用域（窗口 pid/创建代际/boot/服务创建代际/revision
        // + location + projectID），不带 scope 的 `binding_token_for` 在 Windows
        // 永远对不上，正常托管 A 会被误判成 OC_BINDING_STALE。
        if bound != target
            || st
                .opencode_native
                .windows_binding_token_for_scope(&bound, projection.scoped_binding.as_deref())
                != projection.binding_token
        {
            return Err(native_error_response(&NativeError::new(
                codes::OC_BINDING_STALE,
                "the previewed native candidate changed",
            )));
        }
        // projectID 是路由行与后续逐窗视图对齐的必需事实，但预览允许先固定候选
        //（老版本/夹具可能不返回）；确认阶段缺它时 fail closed，绝不写一条对不上
        // 的逐窗路由行。
        let project_id = native_root
            .get("projectID")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let address = windows_reselect_loopback_address(&descriptor.endpoint)
            .ok_or_else(|| {
                native_error_response(&NativeError::new(
                    codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                    "the registered native endpoint is not a plain loopback address",
                ))
            })?
            .to_string();
        (project_id, Some(address))
    } else {
        (None, None)
    };
    let service_creation = crate::services::opencode_native::process_creation(target.runtime.pid)
        .and_then(|creation| i64::try_from(creation).ok())
        .filter(|creation| *creation > 0)
        .ok_or_else(|| {
            native_error_response(&NativeError::new(
                codes::OC_RUNTIME_UNVERIFIED,
                "native service process identity is unavailable",
            ))
        })?;
    let key = context.key.clone();
    let route_row = st
        .store
        .with(|conn| {
            crate::database::dao::opencode_windows_window_routes::get_window_route(conn, &key)
        })
        .map_err(|error| native_error_response(&create_store_error(error)))?;
    Ok(WindowsReselectCandidate {
        key,
        window_started_at_ms: context.window_started_at_ms,
        service_id: target.runtime.service_id.clone(),
        runtime_pid: i64::from(target.runtime.pid),
        runtime_started_at_ms: target.runtime.started_at_ms,
        service_creation,
        directory,
        normalized_address,
        location,
        project_id,
        binding_token: projection.binding_token,
        original_route_version: route_row.map(|row| row.route_version),
    })
}

#[cfg(windows)]
#[allow(
    clippy::result_large_err,
    reason = "保留 Axum 错误响应的状态、头与正文，由调用方原样返回。"
)]
fn windows_reserve_reselection(
    st: &RemoteState,
    device: &str,
    request: &str,
    candidate: &WindowsReselectCandidate,
) -> Result<bool, Response> {
    // 只有已登记、已完成认证读的候选才能持久化路由行：projectID 与真实对端地址
    // 是路由行与后续逐窗视图的一致性前提，独立 B1 形态在本批确认阶段 fail closed。
    let (Some(project_id), Some(normalized_address)) = (
        candidate.project_id.clone(),
        candidate.normalized_address.clone(),
    ) else {
        return Err(native_error_response(&NativeError::new(
            codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
            "only a verified registered native target can persist a window route",
        )));
    };
    let facts = crate::database::dao::opencode_windows_window_routes::ReselectionCandidate {
        service_id: candidate.service_id.clone(),
        runtime_pid: candidate.runtime_pid,
        runtime_started_at_ms: candidate.runtime_started_at_ms,
        service_creation: candidate.service_creation,
        directory: candidate.directory.clone(),
        normalized_address,
        location: candidate.location.clone(),
        project_id: Some(project_id),
        candidate_route_version: candidate.next_route_version(),
        original_route_version: candidate.original_route_version.unwrap_or(0),
        now: chrono::Utc::now().timestamp_millis(),
    };
    let key = candidate.key.clone();
    st.store
        .with(|conn| {
            let tx = conn.unchecked_transaction()?;
            let reserved =
                crate::database::dao::opencode_windows_window_routes::reserve_reselection(
                    &tx, device, &key, request, &facts,
                )?;
            if reserved {
                tx.commit()?;
            } else {
                tx.rollback()?;
            }
            Ok(reserved)
        })
        .map_err(|error| native_error_response(&create_store_error(error)))
}

#[cfg(windows)]
fn windows_finish_reselection(
    st: &RemoteState,
    device: &str,
    key: &crate::database::dao::opencode_windows_window_routes::RouteKey,
    request: &str,
    state: &str,
    result: Option<&str>,
) {
    if let Err(error) = st.store.with(|conn| {
        let tx = conn.unchecked_transaction()?;
        let finished = crate::database::dao::opencode_windows_window_routes::finish_reselection(
            &tx,
            device,
            key,
            request,
            state,
            result,
            chrono::Utc::now().timestamp_millis(),
        )?;
        if finished {
            tx.commit()
        } else {
            tx.rollback()
        }
    }) {
        log::warn!("OpenCode 重选收据未能记账: {error}");
    }
}

#[cfg(windows)]
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WindowsReselectReceipt {
    binding_token: String,
    route_version: i64,
    window: WindowsReselectReceiptWindow,
}

#[cfg(windows)]
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WindowsReselectReceiptWindow {
    pid: i64,
    started_at_ms: i64,
    boot: Option<String>,
}

#[cfg(windows)]
fn windows_reselect_receipt_response(
    st: &RemoteState,
    record: &crate::database::dao::opencode_windows_window_routes::ReselectionRecord,
) -> Response {
    let session_id = record.key.session_id.as_str();
    let request_id = record.request_id.as_str();
    let window_identity = record.key.window_identity.as_str();
    match record.state.as_str() {
        "in_progress" => json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "sessionId": session_id, "requestId": request_id,
                "state": "in_progress", "windowIdentity": window_identity,
            }),
        ),
        "not_applied" => json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "sessionId": session_id, "requestId": request_id,
                "state": "not_applied", "windowIdentity": window_identity,
            }),
        ),
        "committed" => {
            let Some(receipt) = record
                .result
                .as_deref()
                .and_then(|raw| serde_json::from_str::<WindowsReselectReceipt>(raw).ok())
            else {
                return native_error_response(&NativeError::new(
                    codes::OC_RESPONSE_INVALID,
                    "the reselection receipt is unreadable",
                ));
            };
            // 「当前」= 收据的候选与现存路由行逐字段全等（与逐窗视图同一判据）；
            // 同 SID 其它窗的行与本收据无关，不参与判断。
            let current = st
                .store
                .with(|conn| {
                    crate::database::dao::opencode_windows_window_routes::get_window_route(
                        conn,
                        &record.key,
                    )
                })
                .ok()
                .flatten()
                .is_some_and(|row| {
                    let candidate = &row.candidate;
                    row.route_version == receipt.route_version
                        && candidate.route_state == "active"
                        && candidate.window_started_at_ms == receipt.window.started_at_ms
                        && candidate.service_id == record.candidate.service_id
                        && candidate.runtime_pid == record.candidate.runtime_pid
                        && candidate.runtime_started_at_ms == record.candidate.runtime_started_at_ms
                        && candidate.service_creation == record.candidate.service_creation
                        && std::path::Path::new(&candidate.directory)
                            == std::path::Path::new(&record.candidate.directory)
                        && candidate.normalized_address == record.candidate.normalized_address
                        && candidate.location == record.candidate.location
                        && candidate.project_id == record.candidate.project_id
                });
            json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "sessionId": session_id, "requestId": request_id,
                    "state": "committed", "current": current, "route": ROUTE_NATIVE,
                    "routeVersion": receipt.route_version,
                    "bindingToken": receipt.binding_token,
                    "window": receipt.window,
                    "windowIdentity": window_identity,
                }),
            )
        }
        _ => native_error_response(&NativeError::new(
            codes::OC_RESPONSE_INVALID,
            "the reselection receipt state is unreadable",
        )),
    }
}

/// 在途重选收据的收敛恢复（**只做 `not_applied`，绝不重放提交**）。
///
/// 读收据、按收据键复读路由、判 CAS、更新收据全部在**同一个 `BEGIN IMMEDIATE` 事务**
/// 内完成，避免与并发的提交事务交错：
/// * 路由版本仍等于收据的 `original_route_version`（original=0 表示**仍无**路由行）
///   ⇒ 可证明那次 CAS 从未提交，把收据收尾为 `not_applied`；
/// * 路由已推进或无法证明 ⇒ 保持 `in_progress`，不改收据；
/// * 并发已把收据收尾 ⇒ 如实返回最新行，绝不重做切换或伪造 `committed`/`result`。
///
/// 返回 `None` 表示无需改动（路由已推进/无法证明）；`Some(record)` 为应当渲染的行。
/// 全程不重发任何原生动作，也不写路由行。
#[cfg(windows)]
fn windows_recover_in_progress_receipt(
    st: &RemoteState,
    device: &str,
    session_id: &str,
    request: &str,
    key: &crate::database::dao::opencode_windows_window_routes::RouteKey,
) -> rusqlite::Result<Option<crate::database::dao::opencode_windows_window_routes::ReselectionRecord>>
{
    use crate::database::dao::opencode_windows_window_routes as routes;
    let mut recovered = None;
    st.store.with(|conn| -> rusqlite::Result<()> {
        // BEGIN IMMEDIATE：锁忙在任何逻辑与任何写之前就返回，本次不碰账本。
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
        // 1) 同一事务内重读该 receipt 对应 key 的收据行。
        let rows = routes::find_reselection_rows(
            &tx,
            device,
            session_id,
            Some(&key.window_identity),
            request,
        )?;
        let Some(fresh) = rows.into_iter().next() else {
            tx.rollback()?;
            return Ok(());
        };
        if fresh.state != "in_progress" {
            // 并发已收尾：如实返回最新行，绝不改写（不重做已提交切换）。
            recovered = Some(fresh);
            tx.rollback()?;
            return Ok(());
        }
        // 2) 同一事务内重读该 key 的窗口路由行。
        let route = routes::get_window_route(&tx, key)?;
        let original = fresh.candidate.original_route_version;
        // 3) CAS 证据：original=0 要求仍无行；否则要求版本仍等于 original。
        let uncommitted = if original == 0 {
            route.is_none()
        } else {
            route
                .as_ref()
                .is_some_and(|row| row.route_version == original)
        };
        if !uncommitted {
            // 路由已推进或无法证明：保持 in_progress，不动收据，也不猜结果。
            recovered = Some(fresh);
            tx.rollback()?;
            return Ok(());
        }
        // 4) 可证明 CAS 未提交：只落 not_applied，绝不重放、绝不伪造 committed/result。
        let now = chrono::Utc::now().timestamp_millis();
        let finished =
            routes::finish_reselection(&tx, device, key, request, "not_applied", None, now)?;
        tx.commit()?;
        if finished {
            let mut row = fresh;
            row.state = "not_applied".to_owned();
            row.result = None;
            recovered = Some(row);
        } else {
            // 并发已收尾（理论上在本事务写锁内不会出现）：如实保留原行。
            recovered = Some(fresh);
        }
        Ok(())
    })?;
    Ok(recovered)
}

#[cfg(windows)]
fn windows_reselect_existing_receipt(
    st: &Arc<RemoteState>,
    device: &str,
    session_id: &str,
    identity: Option<&str>,
    request: &str,
) -> Response {
    match st.store.with(|conn| {
        crate::database::dao::opencode_windows_window_routes::find_reselection_rows(
            conn, device, session_id, identity, request,
        )
    }) {
        Ok(rows) if rows.is_empty() => create_not_found(),
        Ok(rows) if rows.len() == 1 => {
            let mut record = rows[0].clone();
            if record.state == "in_progress" {
                // 在途收据先尝试收敛恢复（仅 not_applied，绝不重放），用恢复后的行渲染。
                // `windows_native_reselect_status` 复用本入口，因此同样获得恢复语义。
                match windows_recover_in_progress_receipt(
                    st.as_ref(),
                    device,
                    session_id,
                    request,
                    &record.key,
                ) {
                    Ok(Some(fresh)) => record = fresh,
                    Ok(None) => {}
                    Err(error) => return native_error_response(&create_store_error(error)),
                }
            }
            windows_reselect_receipt_response(st.as_ref(), &record)
        }
        Ok(_) => json_error(
            StatusCode::BAD_REQUEST,
            "window_identity_required",
            "window_identity_required",
            "AMBIGUOUS_SESSION: 该重选请求同时匹配多个窗口，请携带 windowIdentity",
        ),
        Err(error) => native_error_response(&create_store_error(error)),
    }
}

#[cfg(windows)]
enum WindowsReselectCommit {
    Committed(i64),
    Disabled,
    Pending,
    Stale,
}

#[cfg(windows)]
#[allow(
    clippy::result_large_err,
    reason = "保留 Axum 错误响应的状态、头与正文，由调用方原样返回。"
)]
async fn windows_execute_reselect(
    st: &Arc<RemoteState>,
    device: &str,
    session_id: &str,
    identity: Option<&str>,
    pin: &WindowsReselectPin,
    request: Option<&str>,
) -> Result<i64, Response> {
    let write_epoch = remote_write_epoch(st);
    require_remote_write_epoch(st, write_epoch).map_err(|error| native_error_response(&error))?;
    let window_identity = pin.candidate.key.window_identity.clone();
    if identity.is_some_and(|identity| identity != window_identity) {
        return Err(native_error_response(&NativeError::new(
            codes::OC_BINDING_STALE,
            "the previewed native candidate belongs to another window",
        )));
    }
    let context = windows_reselect_window_context(st, session_id, Some(&window_identity))?;
    if context.key != pin.candidate.key {
        return Err(native_error_response(&NativeError::new(
            codes::OC_BINDING_STALE,
            "the selected native window changed",
        )));
    }
    let session = windows_reselect_session(st, session_id, &window_identity)?;
    let fresh = windows_reselect_candidate(st, device, &session, &context).await?;
    if fresh != pin.candidate {
        return Err(native_error_response(&NativeError::new(
            codes::OC_BINDING_STALE,
            "the previewed native candidate changed",
        )));
    }
    let (Some(project_id), Some(normalized_address)) = (
        pin.candidate.project_id.clone(),
        pin.candidate.normalized_address.clone(),
    ) else {
        return Err(native_error_response(&NativeError::new(
            codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
            "only a verified registered native target can persist a window route",
        )));
    };
    if let Some(response) = windows_read_device_rejection(st.as_ref(), device) {
        return Err(response);
    }
    // 收据 CAS 与路由 CAS 同一事务提交：候选在预览后变化、未决动作出现、或有并发
    // 切换抢先提交时零写入（收据由调用方按 not_applied 收尾）。
    let now = chrono::Utc::now().timestamp_millis();
    let candidate = pin.candidate.clone();
    let key = candidate.key.clone();
    let device_owned = device.to_owned();
    let request_owned = request.map(str::to_owned);
    let outcome = st
        .store
        .with(move |conn| -> rusqlite::Result<WindowsReselectCommit> {
            if !crate::services::opencode_native::policy::remote_enabled_conn(&st.store, conn)
                || remote_write_epoch(st) != write_epoch
            {
                return Ok(WindowsReselectCommit::Disabled);
            }
            let tx = conn.unchecked_transaction()?;
            // 同窗未决屏障：key 是候选新窗的 RouteKey，只挡属于该窗的未决动作；
            // 同 SID 兄弟窗的行不参与（旧无窗证据行保守计入，口径见 DAO）。
            if crate::database::dao::opencode_actions::unresolved_for_window_conn(
                &tx,
                &key.session_id,
                &key.window_identity,
            )? > 0
            {
                tx.rollback()?;
                return Ok(WindowsReselectCommit::Pending);
            }
            let current = crate::database::dao::opencode_windows_window_routes::get_window_route(
                &tx, &key,
            )?;
            if current.as_ref().map(|row| row.route_version) != candidate.original_route_version {
                tx.rollback()?;
                return Ok(WindowsReselectCommit::Stale);
            }
            let route_candidate = candidate.route_candidate(project_id, normalized_address, now);
            let changed = match candidate.original_route_version {
                Some(version) => {
                    crate::database::dao::opencode_windows_window_routes::update_window_route_candidate_cas(
                        &tx, &key, version, &route_candidate,
                    )?
                }
                None => {
                    crate::database::dao::opencode_windows_window_routes::create_window_route_if_absent(
                        &tx, &key, &route_candidate,
                    )?
                }
            };
            if !changed {
                tx.rollback()?;
                return Ok(WindowsReselectCommit::Stale);
            }
            let Some(new_version) =
                crate::database::dao::opencode_windows_window_routes::get_window_route(&tx, &key)?
                    .map(|row| row.route_version)
                    .filter(|version| *version > 0)
            else {
                tx.rollback()?;
                return Ok(WindowsReselectCommit::Stale);
            };
            if let Some(request) = request_owned.as_deref() {
                let receipt = serde_json::json!({
                    "bindingToken": candidate.binding_token.as_str(),
                    "routeVersion": new_version,
                    "window": {
                        "pid": candidate.key.window_pid,
                        "startedAtMs": candidate.window_started_at_ms,
                        "boot": candidate.key.window_boot.as_str(),
                    },
                })
                .to_string();
                if !crate::database::dao::opencode_windows_window_routes::finish_reselection(
                    &tx,
                    &device_owned,
                    &key,
                    request,
                    "committed",
                    Some(&receipt),
                    now,
                )? {
                    tx.rollback()?;
                    return Ok(WindowsReselectCommit::Stale);
                }
            }
            tx.commit()?;
            Ok(WindowsReselectCommit::Committed(new_version))
        })
        .map_err(|error| native_error_response(&create_store_error(error)))?;
    match outcome {
        WindowsReselectCommit::Committed(version) => {
            // 确认不是预览：路由 CAS 已提交后，再按**所选窗口**走正式 `/view`
            // 发布与本地队列凭据登记，让客户端用候选令牌直接读回（不再冷发现）。
            // 发布失败不回滚已提交的路由：路由变更已成立，客户端按回执/绑定失效
            // 恢复；失败路径（Pending/Stale）不会走到这里，保持零发布。
            match st
                .opencode_native
                .windows_readonly_view_with_evidence(
                    &session,
                    None,
                    Some(&window_identity),
                    Some(device),
                )
                .await
            {
                Ok((view, _, _)) if view.binding_token == pin.candidate.binding_token => {}
                Ok(_) => log::warn!("OpenCode 重选后发布返回了不同绑定（客户端将按绑定失效恢复）"),
                Err(error) => {
                    log::warn!("OpenCode 重选后发布未完成: {}", error.code);
                }
            }
            Ok(version)
        }
        WindowsReselectCommit::Disabled => Err(native_error_response(
            &crate::services::opencode_native::policy::remote_disabled(),
        )),
        WindowsReselectCommit::Pending => {
            Err(windows_reselect_pending_response(st.as_ref(), session_id))
        }
        WindowsReselectCommit::Stale => Err(native_error_response(&NativeError::new(
            codes::OC_BINDING_STALE,
            "the selected native route changed",
        ))),
    }
}

#[cfg(windows)]
async fn windows_native_route_native(
    st: Arc<RemoteState>,
    headers: HeaderMap,
    body: Result<Json<RouteNativeReq>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let _j5 = J5TimingGuard("route_native", std::time::Instant::now());
    let Json(req) = match body {
        Ok(value) => value,
        Err(_) => return bad_request(),
    };
    let session_id = req.session_id.trim().to_owned();
    if session_id.is_empty() {
        return bad_request();
    }
    let Some((device, _)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    if let Some(response) = windows_read_device_rejection(st.as_ref(), &device) {
        return response;
    }
    let identity = req
        .window_identity
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    // 候选确认必须携带预览凭据：版本 CAS 只能证旧行未变，不能固定「用户看到的
    // 候选」——缺 previewToken 的显式选择一律拒绝，绝不回落到"发现谁就登记谁"。
    let Some(candidate_token) = req
        .candidate_token
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "candidate_required",
            "candidate_required",
            "重新进入原生必须先候选预览，并在确认时携带 previewToken",
        );
    };
    let pin = match windows_reselect_pin(candidate_token, &device, &session_id) {
        Ok(pin) => pin,
        Err(response) => return response,
    };
    if identity.is_some_and(|identity| identity != pin.candidate.key.window_identity) {
        return native_error_response(&NativeError::new(
            codes::OC_BINDING_STALE,
            "the previewed native candidate belongs to another window",
        ));
    }
    // 版本 CAS 语义：确认必须锚定预览时看到的该窗路由版本；缺版本、版本不符或
    // 预览时本无行却带了版本，一律按陈旧拒绝（零变更）。
    if req.route_version != pin.candidate.original_route_version {
        return native_error_response(&NativeError::new(
            codes::OC_BINDING_STALE,
            "the selected native route version changed",
        ));
    }
    let request_id = match req.request_id.clone() {
        Some(request) if !valid_create_request_id(&request) => return bad_request(),
        request => request,
    };
    // 快速屏障：本窗未决动作存在时直接 409（不预留收据、不触碰任何路由行）；提交事务
    // 内还会再核一次，防止检查后被新动作插入。按候选窗身份过滤：同 SID 兄弟窗的未决
    // 动作不再误挡本窗重选（旧无窗证据行仍保守计入）。
    let candidate_window_identity = pin.candidate.key.window_identity.as_str();
    match st.store.with(|conn| {
        crate::database::dao::opencode_actions::unresolved_for_window_conn(
            conn,
            &session_id,
            candidate_window_identity,
        )
    }) {
        Ok(0) => {}
        Ok(_) => {
            return windows_reselect_pending_response(st.as_ref(), &session_id);
        }
        Err(error) => return native_error_response(&create_store_error(error)),
    }
    let mut reserved = false;
    if let Some(request) = request_id.as_deref() {
        match windows_reserve_reselection(st.as_ref(), &device, request, &pin.candidate) {
            Ok(true) => reserved = true,
            Ok(false) => {
                return windows_reselect_existing_receipt(
                    &st,
                    &device,
                    &session_id,
                    identity,
                    request,
                )
            }
            Err(response) => return response,
        }
    }
    match windows_execute_reselect(
        &st,
        &device,
        &session_id,
        identity,
        &pin,
        request_id.as_deref(),
    )
    .await
    {
        Ok(version) => match request_id.as_deref() {
            Some(request) => {
                windows_reselect_existing_receipt(&st, &device, &session_id, identity, request)
            }
            None => json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "sessionId": session_id,
                    "route": ROUTE_NATIVE,
                    "bindingToken": pin.candidate.binding_token,
                    "routeVersion": version,
                }),
            ),
        },
        Err(response) => {
            if reserved {
                if let Some(request) = request_id.as_deref() {
                    windows_finish_reselection(
                        st.as_ref(),
                        &device,
                        &pin.candidate.key,
                        request,
                        "not_applied",
                        None,
                    );
                }
            }
            response
        }
    }
}

#[cfg(windows)]
async fn windows_native_route_preview(
    st: Arc<RemoteState>,
    headers: HeaderMap,
    params: HashMap<String, String>,
) -> Response {
    let _j5 = J5TimingGuard("route_preview", std::time::Instant::now());
    let Some(session_id) = params
        .get("sessionId")
        .or_else(|| params.get("session_id"))
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    else {
        return bad_request();
    };
    let Some((device, _)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    if let Some(response) = windows_read_device_rejection(st.as_ref(), &device) {
        return response;
    }
    let identity = params
        .get("windowIdentity")
        .map(String::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let context = match windows_reselect_window_context(&st, &session_id, identity) {
        Ok(context) => context,
        Err(response) => return response,
    };
    let session = match windows_reselect_session(&st, &session_id, &context.window_identity) {
        Ok(session) => session,
        Err(response) => return response,
    };
    let candidate = match windows_reselect_candidate(&st, &device, &session, &context).await {
        Ok(candidate) => candidate,
        Err(response) => return response,
    };
    if let Some(response) = windows_read_device_rejection(st.as_ref(), &device) {
        return response;
    }
    let previous_route = match st.store.with(|conn| {
        crate::database::dao::opencode_windows_window_routes::get_window_route(conn, &context.key)
    }) {
        Ok(Some(row)) => {
            let binding = u32::try_from(row.candidate.runtime_pid)
                .ok()
                .filter(|pid| *pid > 0)
                .map(
                    |pid| crate::services::opencode_native::types::NativeTarget {
                        runtime: crate::services::opencode_native::types::RuntimeKey {
                            service_id: row.candidate.service_id.clone(),
                            pid,
                            started_at_ms: row.candidate.runtime_started_at_ms,
                        },
                        session_id: context.key.session_id.clone(),
                        directory: std::path::PathBuf::from(&row.candidate.directory),
                    },
                );
            serde_json::json!({
                "routeVersion": row.route_version,
                // 旧绑定令牌只用于客户端识别「原目标」，绝不作为本次候选凭据；
                // 旧行代际不符时如实为 null。
                "bindingToken": binding
                    .map(|target| st.opencode_native.binding_token_for(&target)),
                "windowIdentity": context.key.window_identity,
            })
        }
        Ok(None) => serde_json::Value::Null,
        Err(error) => return native_error_response(&create_store_error(error)),
    };
    let expires_at_ms = chrono::Utc::now().timestamp_millis() + WINDOWS_RESELECT_PREVIEW_TTL_MS;
    let preview_token = issue_windows_reselect_pin(WindowsReselectPin {
        device_id: device.clone(),
        session_id: session_id.clone(),
        candidate: candidate.clone(),
        expires_at: std::time::Instant::now()
            + std::time::Duration::from_millis(WINDOWS_RESELECT_PREVIEW_TTL_MS as u64),
    });
    json_no_store(
        StatusCode::OK,
        serde_json::json!({
            "sessionId": session_id,
            "candidate": {
                "sessionId": session_id,
                "directory": candidate.directory,
                "serviceId": candidate.service_id,
                "pid": candidate.runtime_pid,
                "startedAtMs": candidate.runtime_started_at_ms,
                "bindingToken": candidate.binding_token,
                "windowIdentity": context.key.window_identity,
            },
            "expiresAtMs": expires_at_ms,
            "previewToken": preview_token,
            "previousRoute": previous_route,
        }),
    )
}

#[cfg(windows)]
async fn windows_native_reselect_status(
    st: Arc<RemoteState>,
    headers: HeaderMap,
    req: ReselectStatusReq,
) -> Response {
    let Some((device, _)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    let session_id = req.session_id.trim().to_owned();
    if !valid_create_request_id(&req.request_id) || session_id.is_empty() {
        return bad_request();
    }
    if let Some(response) = windows_read_device_rejection(st.as_ref(), &device) {
        return response;
    }
    let identity = req
        .window_identity
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    windows_reselect_existing_receipt(&st, &device, &session_id, identity, &req.request_id)
}

async fn execute_native_reselect(
    st: &Arc<RemoteState>,
    headers: &HeaderMap,
    req: RouteNativeReq,
    request: Option<(&str, &str)>,
) -> Response {
    let sid = req.session_id.trim().to_owned();
    let ctx = match resolve_native_context(st, headers, &sid).await {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let has_route = match st
        .store
        .with(|conn| crate::database::dao::opencode_actions::route_conn(conn, &sid))
    {
        Ok(route) => route.is_some(),
        Err(_) => {
            return native_error_response(&NativeError::new(
                codes::OC_RESPONSE_INVALID,
                "native route unavailable",
            ))
        }
    };
    if has_route && req.route_version.is_none() {
        return native_error_response(&NativeError::new(
            codes::OC_BINDING_STALE,
            "the selected native route version is required",
        ));
    }
    // 候选确认必须携带预览凭据：版本 CAS 只能证旧路由未变，不能固定「用户看到的
    // 候选」——缺 previewToken 的显式选择一律拒绝，绝不回落到「发现谁就登记谁」。
    let Some(candidate_token) = req
        .candidate_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
    else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "candidate_required",
            "candidate_required",
            "重新进入原生必须先候选预览，并在确认时携带 previewToken",
        );
    };
    let candidate = (candidate_token, ctx.device_id.as_str());
    match st
        .opencode_native
        .reenter_native_route_recorded(
            &ctx.session,
            req.binding_token.as_deref(),
            req.route_version,
            Some(candidate),
            request,
        )
        .await
    {
        Ok(Some((binding_token, route_version))) => json_no_store(
            StatusCode::OK,
            serde_json::json!({ "sessionId": sid, "route": ROUTE_NATIVE, "bindingToken": binding_token, "routeVersion": route_version }),
        ),
        // 被拒（旧队列未决 / 未决动作挡住换绑）：零变更，如实回受控码。
        // 文案按**触发族**分流（patch3 O1，H13 证据 §10-O1）：认领被拒只有两族真因——
        // 旧 inject_queue 未决行 vs 换代期未决原生动作。此处只读查询用于选择文案
        // （拒绝本身已在服务层原子判定完成，竞态只影响措辞、不影响判定）。
        Ok(None) => {
            let legacy_pending = st
                .store
                .with(|conn| {
                    crate::database::dao::inject_queue::count_opencode_pending_for_session_conn(
                        conn, &sid,
                    )
                })
                .unwrap_or(0)
                > 0;
            let reason = if legacy_pending {
                OC_ROUTE_HELD_LEGACY_REASON
            } else {
                OC_ROUTE_HELD_NATIVE_ACTION_REASON
            };
            json_error(
                StatusCode::CONFLICT,
                OC_ROUTE_CHANGED,
                OC_ROUTE_CHANGED,
                reason,
            )
        }
        Err(err) => native_error_response(&err),
    }
}

/// GET /opencode/route/preview?session_id=（**候选预览**）：为「重新选择当前目标」固定用户看到的目标。
///
/// 与 view 相同的配对/会话/平台门；**只读**：不认领路由、不写任何状态、不动现有连接。
/// 返回脱敏候选摘要 + 服务端签发的候选绑定令牌：TTL 内、同设备、同监听代际才能作为
/// `POST /opencode/route/native` 的 `candidateToken`；候选变化时确认会被拒绝。
pub async fn native_route_preview(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    // Windows 预览按 `windowIdentity` 逐窗固定候选（只读投影 + 登记发现链）；
    // 不认领、不写业务表、不改路由行。
    #[cfg(windows)]
    if WINDOWS_PER_WINDOW_RESELECT {
        return windows_native_route_preview(st, headers, params).await;
    }
    // J5（重选链总耗时）：preview handler 级单行结构化日志（同上）。
    let _j5 = J5TimingGuard("route_preview", std::time::Instant::now());
    let Some(sid) = params
        .get("sessionId")
        .or_else(|| params.get("session_id"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return bad_request();
    };
    let ctx = match resolve_native_context(&st, &headers, &sid).await {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let previous_route = match st.store.with(|conn| crate::database::dao::opencode_actions::route_conn(conn, &sid)) {
        Ok(route) => route.map(|route| serde_json::json!({
            "routeVersion": route.route_version,
            "bindingToken": route.to_target(&sid).map(|target| st.opencode_native.binding_token_for(&target)),
        })),
        Err(err) => return native_error_response(&create_store_error(err)),
    };
    match st
        .opencode_native
        .preview_candidate(&ctx.session, &ctx.device_id)
        .await
    {
        Ok(preview) => json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "sessionId": ctx.session.id,
                "candidate": {
                    "sessionId": preview.target.session_id,
                    "directory": preview.target.directory.to_string_lossy(),
                    "serviceId": preview.target.runtime.service_id,
                    "pid": preview.target.runtime.pid,
                    "startedAtMs": preview.target.runtime.started_at_ms,
                    "bindingToken": preview.binding_token,
                },
                "expiresAtMs": preview.expires_at_ms,
                "previewToken": preview.preview_token,
                "previousRoute": previous_route,
            }),
        ),
        Err(err) => native_error_response(&err),
    }
}

/// GET /m/api/v1/opencode/agents?session_id=：只读 agent 视图（当前 + primary 选项）。
///
/// 与 view 相同的会话/平台门；不认领路由、不发写请求。读不到就返回受控错误，
/// 客户端不得猜测默认 agent。
pub async fn native_agents(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(sid) = params
        .get("session_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return bad_request();
    };
    let token = match expected_binding_header(&headers) {
        Ok(token) => token,
        Err(response) => return response,
    };
    #[cfg(windows)]
    {
        let identity = params.get("windowIdentity").map(String::as_str);
        let ctx = match resolve_windows_read_context(&st, &headers, &sid, identity).await {
            Ok(ctx) => ctx,
            Err(response) => return response,
        };
        let Some(token) = token else {
            return bad_request();
        };
        let check_device = || windows_read_device_rejection(&st, &ctx.device_id);
        if let Some(response) = check_device() {
            return response;
        }
        let result = st
            .opencode_native
            .windows_readonly_agents(&ctx.session, token, &ctx.device_id)
            .await;
        if let Some(response) = check_device() {
            return response;
        }
        match result {
            Ok(view) => json_no_store(
                StatusCode::OK,
                serde_json::to_value(view).unwrap_or_else(|_| serde_json::json!({})),
            ),
            Err(error) => native_error_response(&error),
        }
    }
    #[cfg(not(windows))]
    let mut ctx = match resolve_native_context_mode(
        &st,
        &headers,
        &sid,
        native_platform_supported(),
        true,
        token,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    #[cfg(not(windows))]
    if let Err(response) = check_expected_binding(&st, &mut ctx, token, true, false) {
        return response;
    }
    #[cfg(not(windows))]
    match st
        .opencode_native
        .agent_view_pinned(&ctx.session, ctx.expected_target.as_ref())
        .await
    {
        Ok(view) => json_no_store(
            StatusCode::OK,
            serde_json::to_value(view).unwrap_or_else(|_| serde_json::json!({})),
        ),
        Err(err) => native_error_response(&err),
    }
}

/// GET /m/api/v1/opencode/view?session_id=（权威只读视图 + 路由认领入口）。
///
/// - 未配对 → 403（gate）；会话不存在 → 404；非 OpenCode → 400；非 macOS → 409
///   OC_PLATFORM_UNVERIFIED；
/// - 开关开 ⇒ 尝试原子认领（`select_native_route`）：成功/既有归属 ⇒
///   `route=opencode_native`；旧 pending 未决被拒 ⇒ `route=legacy` +
///   `routeReasonCode=legacy_pending`（不迁移、不重复提交，用户先处理旧项）；
/// - 开关关 ⇒ 只读不认领（既有 active 归属仍如实报 `opencode_native`——冻结态，
///   旧入口 409、原生只读核对仍可用）。
pub async fn native_view(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    #[cfg(windows)]
    return windows_native_view(st, headers, params).await;
    #[cfg(not(windows))]
    native_view_with(
        State(st),
        headers,
        Query(params),
        native_platform_supported(),
    )
    .await
}

/// Windows 只读 SSE 握手内的设备复核三态：Current（可继续）/ Invalid（撤权或换代，
/// 403 防御）/ Busy（设备库连接锁正忙，503 OC_READ_BUSY，不等锁）。
#[cfg(windows)]
enum DeviceReadState {
    Current,
    Invalid,
    Busy,
}

/// 握手期设备复核必须无等待：用 `try_with` 而非阻塞的 `with`。锁忙是「稍后再试」，
/// 不是撤权；伪装成 403 或在锁上排队都不符合受控语义。
#[cfg(windows)]
fn windows_handshake_device_state(st: &RemoteState, device_id: &str) -> DeviceReadState {
    match st.store.try_with(|conn| {
        super::pairing::device_valid_checked(conn, device_id, chrono::Utc::now().timestamp_millis())
    }) {
        Some(Ok(true)) => DeviceReadState::Current,
        Some(Ok(false)) => DeviceReadState::Invalid,
        // SQLite 忙 / I/O 失败不是撤权：三态里归 Busy（→ 503 OC_READ_BUSY）。
        Some(Err(_)) | None => DeviceReadState::Busy,
    }
}

/// 把三态复核结果转成响应；Invalid → 403，Busy → 503 OC_READ_BUSY。
#[cfg(windows)]
fn device_state_handshake_response(state: DeviceReadState) -> Option<Response> {
    match state {
        DeviceReadState::Current => None,
        DeviceReadState::Invalid => Some(forbidden_defense()),
        DeviceReadState::Busy => Some(native_error_response(&NativeError::new(
            codes::OC_READ_BUSY,
            "native read delivery is busy",
        ))),
    }
}

/// 逐窗只读入口共用的设备复核（三态单点）：真实无效 403，锁忙/查询失败 503
/// `OC_READ_BUSY`。供 `/view` 之外的逐窗文件读取与本地队列视图复用——同一个判据
/// 不在各 handler 里各写一份。
#[cfg(windows)]
pub(crate) fn windows_read_device_check(st: &RemoteState, device_id: &str) -> Option<Response> {
    device_state_handshake_response(windows_handshake_device_state(st, device_id))
}

/// 逐窗只读分支的受控拒绝（409 `OC_RUNTIME_UNVERIFIED`）：解析出的窗口/会话归属
/// 无法再由本次投影证明——不回退默认库或全局快照。
#[cfg(windows)]
pub(crate) fn windows_session_unverified_response() -> Response {
    native_error_response(&NativeError::new(
        codes::OC_RUNTIME_UNVERIFIED,
        "the OpenCode window could not be verified for this session",
    ))
}

#[cfg(windows)]
#[allow(clippy::result_large_err)]
async fn resolve_windows_read_context(
    st: &Arc<RemoteState>,
    headers: &HeaderMap,
    sid: &str,
    identity: Option<&str>,
) -> Result<NativeContext, Response> {
    let Some(identity) = identity else {
        let ctx = resolve_native_context_with(st, headers, sid, true).await?;
        let hub = Arc::clone(&st.opencode_native);
        let sid = sid.to_owned();
        let ambiguous =
            tokio::task::spawn_blocking(move || hub.windows_opened_sessions(Some(&sid)).len() > 1)
                .await
                .map_err(|_| internal())?;
        if ambiguous {
            return Err(native_error_response(&NativeError::new(
                codes::OC_RUNTIME_UNVERIFIED,
                "multiple current OpenCode windows require an explicit selection",
            )));
        }
        return Ok(ctx);
    };
    let Some((device_id, _)) = device_identity(st.as_ref(), headers) else {
        return Err(forbidden_defense());
    };
    let probe_st = st.clone();
    let sid = sid.to_owned();
    let identity = identity.to_owned();
    let session = tokio::task::spawn_blocking(move || {
        super::api::find_opencode_window_session(&probe_st, &sid, &identity)
    })
    .await
    .map_err(|_| internal())?
    .ok_or_else(|| {
        native_error_response(&NativeError::new(
            codes::OC_BINDING_STALE,
            "native window identity is no longer current",
        ))
    })?;
    Ok(NativeContext {
        device_id,
        session,
        expected_target: None,
        expected_requires_active: false,
    })
}

/// 逐窗文件面（`/session-files`、`/file`）的已核验只读上下文（P3-4b）。
///
/// `directory` 与 `messages` 来自**与 `/view` 同一条**逐窗只读投影
/// （`windows_readonly_view_with_evidence`）：目录经 `bind_session` 的 realpath
/// 三重核对（服务代际 + 会话 ID + 目录），消息流就是 `/view` 发布的那一份快照。
/// `file_key` 与相对路径预览都以 `directory` 为基准，绝不改用默认 SQLite 或全局
/// `session_source` 猜会话/cwd。
#[cfg(windows)]
pub(crate) struct WindowsFilesReadContext {
    /// 观察插件确认的当前窗口对应的会话卡（不是默认库行）。
    pub session: Session,
    /// 已验原生 `directory`（canonical，`/view` 发布值）。
    pub directory: String,
    /// 本请求设备（gate 之后再次复核）。
    pub device_id: String,
    /// 本次解析命中的窗口身份（显式传入或唯一窗）。
    pub window_identity: String,
    /// 同窗同服务消息流（`/view` 同一份投影）。
    pub messages: Vec<crate::remote::content::SessionMessage>,
    /// 该消息流是否读到权威终止（`false` = 部分历史，文件表同样可能缺更早条目）。
    pub complete: bool,
}

/// 逐窗文件只读上下文：**只**认窗口观察 + 同窗同服务投影，零全局回退。
///
/// - 显式 `window_identity`：走 [`resolve_windows_read_context`]（与 `/view` 同一
///   逐窗解析；观察里没有该窗即 `OC_BINDING_STALE`，多窗无身份即
///   `OC_RUNTIME_UNVERIFIED`）；
/// - 未给身份：只接受会话当前唯一窗（[`windows_reselect_window_context`] 的同一
///   唯一性判据），缺窗/多窗一律受控 409——**不**回退全局 `session_source`；
/// - 设备复核三态：[`windows_read_device_check`]（读前 + 读毕各一次，真实无效
///   403，锁忙/查询失败 503 `OC_READ_BUSY`）；
/// - 可选 `x-opencode-expected-binding`：携带时投影必须仍是该绑定，否则
///   `OC_BINDING_STALE`。
#[cfg(windows)]
#[allow(clippy::result_large_err)]
pub(crate) async fn windows_files_read_context(
    st: &Arc<RemoteState>,
    headers: &HeaderMap,
    session_id: &str,
    window_identity: Option<&str>,
) -> Result<WindowsFilesReadContext, Response> {
    let unique;
    let identity = match window_identity {
        Some(identity) if !identity.trim().is_empty() => identity.trim(),
        _ => {
            unique = windows_reselect_window_context(st, session_id, None)?.window_identity;
            unique.as_str()
        }
    };
    let ctx = resolve_windows_read_context(st, headers, session_id, Some(identity)).await?;
    if let Some(response) = windows_read_device_check(st.as_ref(), &ctx.device_id) {
        return Err(response);
    }
    let token = expected_binding_header(headers)?;
    let (view, _evidence, _route) = st
        .opencode_native
        .windows_readonly_view_with_evidence(
            &ctx.session,
            token,
            Some(identity),
            Some(&ctx.device_id),
        )
        .await
        .map_err(|error| native_error_response(&error))?;
    // 读毕再复核（与 `/view` 同语义）：读取期间撤权的设备不得拿到已算出的列表。
    if let Some(response) = windows_read_device_check(st.as_ref(), &ctx.device_id) {
        return Err(response);
    }
    let Some(directory) = view
        .directory
        .as_deref()
        .map(str::trim)
        .filter(|directory| !directory.is_empty())
    else {
        return Err(native_error_response(&NativeError::new(
            codes::OC_DIRECTORY_MISMATCH,
            "native session directory is unresolved",
        )));
    };
    Ok(WindowsFilesReadContext {
        session: ctx.session,
        directory: directory.to_owned(),
        device_id: ctx.device_id,
        window_identity: identity.to_owned(),
        messages: view.messages,
        complete: view.complete,
    })
}

#[cfg(windows)]
async fn windows_native_view(
    st: Arc<RemoteState>,
    headers: HeaderMap,
    params: HashMap<String, String>,
) -> Response {
    let Some(sid) = params
        .get("session_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    else {
        return bad_request();
    };
    let token = match expected_binding_header(&headers) {
        Ok(token) => token,
        Err(response) => return response,
    };
    // Windows 的读取不认领、恢复或改写动作账本中的路由。
    let identity = params.get("windowIdentity").map(String::as_str);
    let ctx = match resolve_windows_read_context(&st, &headers, sid, identity).await {
        Ok(ctx) => ctx,
        Err(response) => return response,
    };
    let result = st
        .opencode_native
        .windows_readonly_view_with_evidence(&ctx.session, token, identity, Some(&ctx.device_id))
        .await;
    match st.store.try_with(|conn| {
        super::pairing::device_valid_checked(
            conn,
            &ctx.device_id,
            chrono::Utc::now().timestamp_millis(),
        )
    }) {
        Some(Ok(true)) => {}
        Some(Ok(false)) => return forbidden_defense(),
        Some(Err(_)) | None => {
            return native_error_response(&NativeError::new(
                codes::OC_READ_BUSY,
                "native read delivery is busy",
            ))
        }
    }
    match result {
        Ok((view, windows_admission_evidence, route_status)) => json_no_store(
            StatusCode::OK,
            serde_json::to_value(NativeRouteView {
                view,
                route: ROUTE_NATIVE,
                route_reason_code: route_status.reason,
                route_version: route_status.version,
                windows_admission_evidence,
            })
            .unwrap_or_else(|_| serde_json::json!({})),
        ),
        Err(error) => native_error_response(&error),
    }
}

/// [`native_view`] 的可测缝：平台判据由调用方给，**其余完全同一条代码路径**。
///
/// 生产路由只用 [`native_view`]（恒传 [`native_platform_supported`]），HTTP 面不变。
/// 存在的唯一理由：`OC_PLATFORM_UNVERIFIED` 分支在 macOS 主体上不可达，而它是本批
/// 的硬边界，必须有一套真实断言（受控码 + 门在任何原生读写之前）。集成测试
/// `non_macos_platform_gate_refuses_before_any_native_request` 消费本入口。
pub async fn native_view_with(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    platform_supported: bool,
) -> Response {
    let Some(sid) = params
        .get("session_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return bad_request();
    };
    let token = match expected_binding_header(&headers) {
        Ok(token) => token,
        Err(response) => return response,
    };
    let mut ctx =
        match resolve_native_context_mode(&st, &headers, &sid, platform_supported, true, token)
            .await
        {
            Ok(ctx) => ctx,
            Err(resp) => return resp,
        };
    if let Err(response) = check_expected_binding(&st, &mut ctx, token, false, false) {
        return response;
    }
    match st
        .opencode_native
        .view_and_claim_bound(
            &ctx.session,
            true,
            ctx.expected_target.as_ref(),
            ctx.expected_requires_active,
        )
        .await
    {
        Ok((view, claim)) => {
            #[cfg(not(windows))]
            let mut view = view;
            #[cfg(not(windows))]
            let macos_admission_evidence = {
                let bridge = st.opencode_native.bridge_status().await;
                // R8（P1-5）：`bridge_status().await` 之后必须重验原视图的绑定令牌、
                // 服务代际、路由版本与预期目标，避免异步等待期间发生换代/切窗却继续按
                // 旧视图计算能力与修订号并写入 `observed_revisions`。
                let current_route = st
                    .store
                    .with(|conn| {
                        crate::database::dao::opencode_actions::route_conn(conn, &ctx.session.id)
                    })
                    .ok()
                    .flatten();
                let current_target_ok = st
                    .opencode_native
                    .current_mac_view_binding(&ctx.session.id)
                    .is_some_and(|(cur_token, cur_svc, cur_pid)| {
                        macos_view_consistent_after_await(
                            &view.binding_token,
                            view.service_id.as_deref(),
                            view.service_pid,
                            claim.route_version,
                            &cur_token,
                            cur_svc.as_deref(),
                            cur_pid,
                            current_route.as_ref().map(|r| r.route_version),
                        )
                    });
                if !current_target_ok {
                    return native_error_response(&NativeError::new(
                        codes::OC_BINDING_STALE,
                        "macOS native view changed while awaiting bridge status; refresh required",
                    ));
                }
                let evidence = st.opencode_native.apply_mac_admission_and_evidence(
                    &mut view,
                    claim.declined_reason,
                    bridge.as_ref(),
                );
                view.capability_revision = st.opencode_native.compute_mac_capability_revision(
                    &ctx.device_id,
                    &view,
                    claim.route_version,
                );
                st.opencode_native
                    .record_observed_revisions(&ctx.device_id, &view);
                evidence
            };
            let body = NativeRouteView {
                view,
                route: if claim.owned {
                    ROUTE_NATIVE
                } else {
                    ROUTE_LEGACY
                },
                route_reason_code: claim.declined_reason,
                route_version: claim.route_version,
                #[cfg(windows)]
                windows_admission_evidence: None,
                #[cfg(not(windows))]
                macos_admission_evidence: Some(macos_admission_evidence),
            };
            json_no_store(
                StatusCode::OK,
                serde_json::to_value(&body).unwrap_or_else(|_| serde_json::json!({})),
            )
        }
        Err(err) => {
            // O-M9-2 ①（patch6）：路由行在场时，认领拒绝体追加只读的 `routeVersion`
            //（数据库事实，零凭据零副作用）——候选重启 + 页面刷新后的「尚未接管」面，
            // 显式重选请求据此一次成形，不再因缺版本必 409 成结构性循环（N7 场景 12
            // 能走通的前提 = 页面不刷新的既有缺口）。无路由行（缺省态）不携带该键：
            // 既有错误体三键契约形状不变，仅追加可选字段（schema 变化已申报）。
            let route_version = st
                .store
                .with(|conn| crate::database::dao::opencode_actions::route_conn(conn, &sid))
                .ok()
                .flatten()
                .map(|route| route.route_version);
            match route_version {
                Some(version) => json_no_store(
                    native_error_status(&err),
                    serde_json::json!({
                        "error": err.code,
                        "reasonCode": err.code,
                        "reason": err.message,
                        "routeVersion": version,
                    }),
                ),
                None => native_error_response(&err),
            }
        }
    }
}

/// GET /m/api/v1/opencode/forms/{form_id}?session_id=（原生表单结果，R5b）。
///
/// 只读回读**官方** `state.status` / `state.answer`：不依赖 `metadata.tool`（没有 tool
/// 关联的表单同样可读），也不以「pending 消失」代替结果。
///
/// 门与既有路由同源：配对身份（403）→ `session_source` 会话解析（404）→ OpenCode 工具
/// （400）→ 平台（409）。服务层 `NativeHub::form_result` 再做绑定/代际/目录与
/// `spec.id` 校验。
///
/// **不泄露存在性**：不存在、属其他会话、读失败、id 不符一律 404（同一受控码与固定
/// 文案）；200 才返回 `NativeFormResult` DTO。答案只出现在这次响应里，不落账本。
pub async fn native_form_result(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Path(form_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(sid) = params
        .get("session_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return bad_request();
    };
    let form_id = form_id.trim().to_string();
    if form_id.is_empty() {
        return bad_request();
    }
    let token = match expected_binding_header(&headers) {
        Ok(token) => token,
        Err(response) => return response,
    };
    #[cfg(windows)]
    return windows_native_form_result(
        st,
        &headers,
        &sid,
        &form_id,
        token,
        params.get("windowIdentity").map(String::as_str),
    )
    .await;
    #[cfg(not(windows))]
    native_form_result_with(st, &headers, &sid, &form_id, token).await
}

#[cfg(not(windows))]
async fn native_form_result_with(
    st: Arc<RemoteState>,
    headers: &HeaderMap,
    sid: &str,
    form_id: &str,
    token: Option<&str>,
) -> Response {
    let mut ctx = match resolve_native_context_mode(
        &st,
        headers,
        sid,
        native_platform_supported(),
        true,
        token,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    if let Err(response) = check_expected_binding(&st, &mut ctx, token, true, false) {
        return response;
    }
    match st
        .opencode_native
        .form_result_pinned(&ctx.session, form_id, ctx.expected_target.as_ref())
        .await
    {
        Ok(result) => json_no_store(
            StatusCode::OK,
            serde_json::to_value(&result).unwrap_or_else(|_| serde_json::json!({})),
        ),
        // 不存在 / 其他会话 / 读不到 / id 不符：同一个 404，不做存在性预言机。
        Err(_) => json_error(
            StatusCode::NOT_FOUND,
            FORM_RESULT_NOT_FOUND,
            FORM_RESULT_NOT_FOUND,
            FORM_RESULT_NOT_FOUND_REASON,
        ),
    }
}

#[cfg(windows)]
async fn windows_native_form_result(
    st: Arc<RemoteState>,
    headers: &HeaderMap,
    sid: &str,
    form_id: &str,
    token: Option<&str>,
    identity: Option<&str>,
) -> Response {
    let ctx = match resolve_windows_read_context(&st, headers, sid, identity).await {
        Ok(ctx) => ctx,
        Err(response) => return response,
    };
    let Some(token) = token else {
        return bad_request();
    };
    let check_device = || windows_read_device_rejection(&st, &ctx.device_id);
    if let Some(response) = check_device() {
        return response;
    }
    let result = st
        .opencode_native
        .windows_readonly_form_result(&ctx.session, form_id, token)
        .await;
    if let Some(response) = check_device() {
        return response;
    }
    match result {
        Ok(result) => json_no_store(
            StatusCode::OK,
            serde_json::to_value(result).unwrap_or_else(|_| serde_json::json!({})),
        ),
        // 锁忙不是「没有答案」：必须如实回 503，不能把 busy 伪装成表单不存在。
        Err(error) if error.code == codes::OC_READ_BUSY => native_error_response(&error),
        Err(_) => json_error(
            StatusCode::NOT_FOUND,
            FORM_RESULT_NOT_FOUND,
            FORM_RESULT_NOT_FOUND,
            FORM_RESULT_NOT_FOUND_REASON,
        ),
    }
}

/// GET /m/api/v1/opencode/events?session_id=（修订号 SSE 订阅）。
///
/// 只读订阅：不取验证开关（开关关闭时既有动作仍可只读核对/订阅）。吊销/停机经
/// `sse_registry` 关闭信号断流；hub shutdown（停远程同一调用）丢弃 watch 发送端，
/// 流自然收尾——「RemoteState 注销/停止会关闭原生 watch」。
/// 旧签名包装：测试/直接调用不带 listener owner，注册走 legacy（owner=0）。
pub async fn native_events(
    st: State<Arc<RemoteState>>,
    headers: HeaderMap,
    params: Query<HashMap<String, String>>,
) -> Response {
    native_events_with_owner(st, headers, params, None).await
}

/// 生产路由入口：请求上下文携带 serve 时注入的原 listener owner。
pub async fn native_events_with_owner(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    listener_owner: Option<axum::Extension<crate::remote::server::ListenerOwner>>,
) -> Response {
    let Some(sid) = params
        .get("session_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return bad_request();
    };
    let owner = crate::remote::server::listener_owner_of(listener_owner);
    // 订阅恢复目标时，固定原服务代际并在建立流之前重新核验。
    let token = params.get("expected_binding_token").map(String::as_str);
    #[cfg(windows)]
    return windows_native_events(
        st,
        headers,
        &sid,
        token,
        params.get("windowIdentity").map(String::as_str),
        owner,
    )
    .await;
    #[cfg(not(windows))]
    native_events_with(st, headers, &sid, token, owner).await
}

#[cfg(not(windows))]
async fn native_events_with(
    st: Arc<RemoteState>,
    headers: HeaderMap,
    sid: &str,
    token: Option<&str>,
    listener_owner: u64,
) -> Response {
    let mut ctx = match resolve_native_context_mode(
        &st,
        &headers,
        sid,
        native_platform_supported(),
        true,
        token,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    if let Err(response) = check_expected_binding(&st, &mut ctx, token, true, false) {
        return response;
    }
    let Some(expected) = ctx.expected_target else {
        return bad_request();
    };
    let require_active = ctx.expected_requires_active;
    if let Err(error) = st
        .opencode_native
        .validate_pinned_subscription(&ctx.session, &expected, require_active)
        .await
    {
        return native_error_response(&error);
    }
    let hub = st.opencode_native.clone();
    let device = crate::remote::gate::extract_device(&headers).unwrap_or_default();
    let (conn_guard, close_rx) =
        crate::remote::server::register_sse_connection(&st.sse_registry, &device, listener_owner)
            .await;
    if let Some(response) = sse_device_recheck_response(st.as_ref(), &device) {
        drop(conn_guard);
        return response;
    }
    let rx = st.opencode_native.watch(sid);
    let Some(pin) = hub.capture_subscription_pin(&expected, require_active) else {
        return native_error_response(&NativeError::new(
            codes::OC_TRANSPORT_FAILED,
            "native event source is unavailable",
        ));
    };
    native_revision_response(rx, conn_guard, close_rx, move || {
        if hub.subscription_pin_current(&pin) {
            RevisionDelivery::Current
        } else {
            RevisionDelivery::Invalid
        }
    })
}

#[cfg(windows)]
async fn windows_native_events(
    st: Arc<RemoteState>,
    headers: HeaderMap,
    sid: &str,
    token: Option<&str>,
    identity: Option<&str>,
    listener_owner: u64,
) -> Response {
    // 握手入口不得因查询设备花名而阻塞等设备库连接锁：这里只需要设备 ID
    //（cookie 纯 header 解析）；撤权判定由下面的 try_with 三态复核负责。
    let Some(device_id) = crate::remote::gate::extract_device(&headers) else {
        return forbidden_defense();
    };
    let (conn_guard, mut close_rx) = crate::remote::server::register_sse_connection(
        &st.sse_registry,
        &device_id,
        listener_owner,
    )
    .await;
    // 撤权若早于注册，由二次校验捕获；若晚于注册，关闭信号同时覆盖握手与流。
    // Busy 时新流以 503 收尾，不开始发送数据。
    if let Some(response) = sse_device_recheck_response(st.as_ref(), &device_id) {
        drop(conn_guard);
        return response;
    }
    if let Some(response) =
        device_state_handshake_response(windows_handshake_device_state(st.as_ref(), &device_id))
    {
        return response;
    }
    let ctx = tokio::select! {
        biased;
        _ = &mut close_rx => return forbidden_defense(),
        ctx = resolve_windows_read_context(&st, &headers, sid, identity) => match ctx {
            Ok(ctx) => ctx,
            Err(response) => return response,
        },
    };
    let Some(token) = token.filter(|value| !value.is_empty()) else {
        return bad_request();
    };
    if let Some(response) =
        device_state_handshake_response(windows_handshake_device_state(st.as_ref(), &device_id))
    {
        return response;
    }
    let hub = st.opencode_native.clone();
    let (rx, pin) = match hub.windows_readonly_watch(&ctx.session, token) {
        Ok(subscription) => subscription,
        Err(error) => return native_error_response(&error),
    };
    if let Some(response) =
        device_state_handshake_response(windows_handshake_device_state(st.as_ref(), &device_id))
    {
        return response;
    }
    native_revision_response(rx, conn_guard, close_rx, move || {
        // 共享投影锁忙 ≠ 来源换代：不得结束订阅或停止共享补读泵。
        match hub.windows_subscription_state(&pin) {
            crate::services::opencode_native::WindowsSubscriptionState::Current => {}
            crate::services::opencode_native::WindowsSubscriptionState::Invalid => {
                return RevisionDelivery::Invalid
            }
            crate::services::opencode_native::WindowsSubscriptionState::Busy => {
                return RevisionDelivery::Busy
            }
        }
        match st.store.try_with(|conn| {
            super::pairing::device_valid_checked(
                conn,
                &device_id,
                chrono::Utc::now().timestamp_millis(),
            )
        }) {
            Some(Ok(true)) => RevisionDelivery::Current,
            Some(Ok(false)) => RevisionDelivery::Invalid,
            // 锁忙 / 查询失败不是撤权：记 Busy，本帧不发、等下一帧再确认。
            Some(Err(_)) | None => RevisionDelivery::Busy,
        }
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RevisionDelivery {
    Current,
    Invalid,
    #[cfg(windows)]
    Busy,
}

fn native_revision_response(
    rx: tokio::sync::watch::Receiver<u64>,
    conn_guard: crate::remote::server::SseConnGuard,
    close_rx: tokio::sync::oneshot::Receiver<()>,
    current: impl Fn() -> RevisionDelivery + Send + Sync + 'static,
) -> Response {
    let current = Arc::new(current);
    let check = current.clone();
    // 实际下发一帧前才做终判：只有 Current 才发帧；Busy 表示本次无法确认，既不能在
    // 未确认时把该修订发出去（会给出旧帧），也不能停在原地等锁——结束**本设备**的流让
    // 客户端重连取新快照。共享补读泵不归本流所有，不受影响。
    let revisions = tokio_stream::wrappers::WatchStream::new(rx)
        .take_while(move |_| futures::future::ready(check() == RevisionDelivery::Current))
        .map(|revision| {
            Ok::<_, Infallible>(
                sse::Event::default()
                    .event("revision")
                    .data(revision.to_string()),
            )
        });
    // 没有新 revision 时也要发现来源失效。设备吊销仍由共用注册表通知。
    let invalidated = async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            // 空闲检查遇到锁忙不等、不判失效。实际交付帧时才暂停本设备的流。
            if current() == RevisionDelivery::Invalid {
                break;
            }
        }
    };
    let stop = async move {
        tokio::select! { _ = close_rx => {}, _ = invalidated => {} }
    };
    let cleaned = crate::remote::server::CleanupStream {
        inner: revisions.take_until(stop),
        _conn: conn_guard,
    };
    sse::Sse::new(cleaned)
        .keep_alive(sse::KeepAlive::default())
        .into_response()
}

/// POST /m/api/v1/opencode/actions（NativeCommand——唯一原生写入口）。
///
/// - 请求体拒绝未知字段：客户端**不能**自带 raw URL / method / permissions 对象
///   （DTO `deny_unknown_fields`；任何 rejection → 400）；
/// - actor 只由配对身份 + 签名设置生成（[`NativeActor`]），前端不决定 native endpoint；
/// - 开关关闭 ⇒ 撤回新原生写权限：409 OC_REMOTE_DISABLED（既有动作仍可只读核对）；
/// - 成功（含 Unconfirmed 未知结果）⇒ 200 ActionView；零写出拒绝按受控码映射
///   400/404/409（见 [`native_error_response`]）。
pub async fn native_action_execute(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    body: Result<Json<NativeCommand>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Json(command) = match body {
        Ok(v) => v,
        Err(_) => return bad_request(),
    };
    if command.action_id.trim().is_empty() || command.session_id.trim().is_empty() {
        return bad_request();
    }
    let Some((device_id, _)) = device_identity(st.as_ref(), &headers) else {
        return forbidden_defense();
    };
    let observed_revisions = match parse_observed_revisions(&headers) {
        Ok(rev) => rev,
        Err(resp) => return resp,
    };
    let remote_enabled = crate::services::opencode_native::policy::remote_enabled(&st.store);
    // 两个平台均先回读原属主已有动作，再校验新写修订号；避免已提交重试被陈旧修订号挡回。
    match st
        .opencode_native
        .existing_command_outcome(&device_id, &command)
    {
        Ok(Some(view)) => {
            // B-0：附件墓碑的同 ID 重试仍按确定拒绝回执（不退成 200 ActionView）。
            if let Some(response) = attachment_refused_tombstone_response(&view) {
                return response;
            }
            return action_response(view);
        }
        Ok(None) => {}
        Err(error)
            if error.code == crate::services::opencode_native::actions::action_codes::NOT_FOUND => {
        }
        Err(error) => return native_error_response(&error),
    }
    use crate::services::opencode_native::types::NativeOperation;
    let local_only = match &command.operation {
        NativeOperation::SetOutboxPaused(payload) => payload.paused,
        NativeOperation::RetractOutbox(_) => true,
        _ => false,
    };
    if !remote_enabled && !local_only {
        return native_error_response(&crate::services::opencode_native::policy::remote_disabled());
    }
    // T4（A04）：在任何路由/动作/队列持久变化或上游探针前核对观测修订号。
    if let Err(response) = enforce_action_revisions(&st, &device_id, &command, &observed_revisions)
    {
        return response;
    }
    // 非属主重交：与「无法认领的 ID」返回同一受控 400，不提供存在性预言机。
    #[cfg(windows)]
    if st
        .opencode_native
        .windows_action_owned_by_other(&device_id, &command.action_id)
    {
        // 与 intent_of 对「不可认领 ID」的受控拒绝逐字同形。
        return json_error(
            StatusCode::BAD_REQUEST,
            "OC_ACTION_INVALID",
            "OC_ACTION_INVALID",
            "native action identity is not accepted",
        );
    }
    // bound + worker ready 必须在任何路由/动作/队列持久变化之前判定；纯本地暂停/
    // 撤回不写原生服务，不消耗该准入。缺失时零新行。
    #[cfg(windows)]
    if !crate::services::opencode_native::actions::windows_local_control_supported(
        &command.operation,
    ) && st.opencode_native.windows_bound_ready().is_none()
    {
        return json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "OC_LISTENER_NOT_READY",
            "OC_LISTENER_NOT_READY",
            "native listener or queue worker is not ready",
        );
    }
    // 首次路由/动作持久化现在由执行层的逐窗权威链（seed → 事务内首次认领/复核 →
    // 入队/最终 claim 同一完整窗守卫）承担：入口不再一刀切拒绝，未准入操作仍由
    // 执行层逐操作 fail closed。
    // 附件与既有队列控制（插队/重绑）必须先有可恢复的冻结依据。缺失时在入队、
    // 认领与任何原生读之前受控拒绝；不能落到 macOS 平台门冒充「平台未验证」。
    #[cfg(windows)]
    {
        use crate::services::opencode_native::types::NativeOperation as Op;
        let unrecoverable = match &command.operation {
            Op::Send(send)
                if !send.attachment_paths.is_empty()
                    && st
                        .opencode_native
                        .windows_existing_action_binding_missing(&command.action_id) =>
            {
                Some("attachment send has no recoverable Windows binding")
            }
            Op::PrioritizeOutbox(source)
                if st
                    .opencode_native
                    .windows_existing_action_binding_missing(&source.target_action_id) =>
            {
                Some("the original queued action has no recoverable Windows binding")
            }
            Op::RebindOutbox(source)
                if st
                    .opencode_native
                    .windows_existing_action_binding_missing(&source.target_action_id) =>
            {
                Some("the original queued action has no recoverable Windows binding")
            }
            _ => None,
        };
        if let Some(reason) = unrecoverable {
            return json_error(
                StatusCode::CONFLICT,
                "OC_ACTION_CONFLICT",
                "OC_ACTION_CONFLICT",
                reason,
            );
        }
    }
    // Windows 原生动作入口（逐操作）：**入口不再以“登记表非空”定义可注入**。
    // 除纯本地控制外的全部操作都进入 Windows 执行层，由统一 Hub 判定按实际
    // operation 消费同一事实（明确窗 + 已证服务 + 契约 + 本代 ready）；形态未接通、
    // 契约缺失、未登记、桥/连接终验不过都在执行层受控拒绝且零业务写。
    // 纯本地暂停/撤回不写原生服务，也不消耗写准入：空登记表/只读取证候选下仍须
    // 能控制兔维斯自己的队列（服务离线时同样成立）。
    #[cfg(windows)]
    {
        let Some((device_id, device_name)) = device_identity(st.as_ref(), &headers) else {
            return forbidden_defense();
        };
        let signature_enabled = st
            .store
            .with(crate::inject::normalize::message_signature_enabled_conn);
        let actor = NativeActor {
            device_id,
            device_name,
            signature_enabled,
        };
        // B-0：附件对象证据拒绝的墓碑回执要按原 actionId 回读账本，先把 id 留下。
        let action_id = command.action_id.clone();
        return match st
            .opencode_native
            .execute_windows_native_action_with_revisions(
                &actor,
                command,
                Some(&observed_revisions),
            )
            .await
        {
            Ok(view) => json_no_store(
                StatusCode::OK,
                serde_json::to_value(view).unwrap_or_else(|_| serde_json::json!({})),
            ),
            Err(error) => {
                attachment_refused_error_response(st.as_ref(), &actor.device_id, &action_id, &error)
                    .unwrap_or_else(|| native_error_response(&error))
            }
        };
    }
    #[cfg(not(windows))]
    {
        if !native_platform_supported() {
            return json_error(
                StatusCode::CONFLICT,
                OC_PLATFORM_UNVERIFIED,
                OC_PLATFORM_UNVERIFIED,
                OC_PLATFORM_UNVERIFIED_REASON,
            );
        }
        match st
            .opencode_native
            .existing_command_outcome(&device_id, &command)
        {
            Ok(Some(view)) => {
                if let Some(response) = attachment_refused_tombstone_response(&view) {
                    return response;
                }
                return json_no_store(
                    StatusCode::OK,
                    serde_json::to_value(&view).unwrap_or_else(|_| serde_json::json!({})),
                );
            }
            Ok(None) => {}
            Err(error) => return native_error_response(&error),
        }
        let mut ctx = match resolve_native_context_mode(
            &st,
            &headers,
            command.session_id.trim(),
            true,
            true,
            Some(&command.binding_token),
        )
        .await
        {
            Ok(ctx) => ctx,
            Err(resp) => {
                // 异步解析期间另一同 ID 请求可能已取得写权；先再次读取账本。
                match st
                    .opencode_native
                    .existing_command_outcome(&device_id, &command)
                {
                    Ok(Some(view)) => {
                        if let Some(response) = attachment_refused_tombstone_response(&view) {
                            return response;
                        }
                        return json_no_store(
                            StatusCode::OK,
                            serde_json::to_value(&view).unwrap_or_else(|_| serde_json::json!({})),
                        );
                    }
                    Err(error) => return native_error_response(&error),
                    Ok(None) if resp.status() == StatusCode::BAD_REQUEST => {
                        return native_error_response(&NativeError::new(
                            codes::OC_RESPONSE_INVALID,
                            "the action target could not be verified",
                        ))
                    }
                    Ok(None) => return resp,
                }
            }
        };
        // 无 active 路由的本地预暂停只接受已发布视图的原绑定，不能采用同 ID 新扫描卡的目录。
        if ctx.expected_target.is_none()
            && matches!(&command.operation, crate::services::opencode_native::types::NativeOperation::SetOutboxPaused(p) if p.paused)
        {
            let Some(target) = st
                .opencode_native
                .cached_target_for_binding(&command.session_id, &command.binding_token)
            else {
                return native_error_response(&NativeError::new(
                    codes::OC_BINDING_STALE,
                    "the selected native binding changed",
                ));
            };
            ctx.session.project_path = target.directory.to_string_lossy().into_owned();
            ctx.expected_target = Some(target);
        }
        // 签名设置经既有单点现读（remote_message_signature，缺省 off）。
        let signature_enabled = st
            .store
            .with(crate::inject::normalize::message_signature_enabled_conn);
        let actor = NativeActor {
            device_id: ctx.device_id,
            device_name: ctx.device_name,
            signature_enabled,
        };
        // B-0：附件对象证据拒绝的墓碑回执要按原 actionId 回读账本，先把 id 留下。
        let action_id = command.action_id.clone();
        match st
            .opencode_native
            .execute_pinned_with_revisions(
                &actor,
                &ctx.session,
                command,
                ctx.expected_target.as_ref(),
                Some(&observed_revisions),
            )
            .await
        {
            Ok(view) => json_no_store(
                StatusCode::OK,
                serde_json::to_value(&view).unwrap_or_else(|_| serde_json::json!({})),
            ),
            Err(err) => {
                attachment_refused_error_response(st.as_ref(), &actor.device_id, &action_id, &err)
                    .unwrap_or_else(|| native_error_response(&err))
            }
        }
    }
}

/// 只读列出设备自己的冻结记录。旧行缺原服务代际，不能据此授权放弃。
async fn legacy_outbox(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some((device, _)) = device_identity(st.as_ref(), &headers) else {
        return forbidden_defense();
    };
    let Some(session_id) = params
        .get("session_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    else {
        return bad_request();
    };
    match st.store.with(|conn| {
        crate::database::dao::inject_queue::frozen_opencode_pending_metadata(
            conn, session_id, &device,
        )
    }) {
        Ok(rows) => {
            let items: Vec<_> = rows
                .into_iter()
                .map(|(id, enqueued_at)| {
                    serde_json::json!({
                        "id": id,
                        "enqueuedAt": enqueued_at,
                        "disposition": "blocked_unverified_generation",
                    })
                })
                .collect();
            json_no_store(
                StatusCode::OK,
                serde_json::json!({"count": items.len(), "items": items}),
            )
        }
        Err(_) => json_no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({"error": "OC_STORE_FAILED"}),
        ),
    }
}

/// 逐窗本地队列凭据核对（P3-3）：显式 `windowIdentity` 必须与 `bindingToken`
/// 登记的**完整窗键**同窗。
///
/// 凭据按 `(device, session, token digest)` 唯一确定一个 scope，而 scope 是其完整
/// 逐窗身份的摘要——同 SID 双窗各有自己的令牌，绝不互相取到对方队列。缺凭据、
/// 身份不符或 legacy 无窗身份凭据一律 `OC_BINDING_STALE`（fail closed，不回退
/// SID 级读取）；SQLite 锁忙/查询失败是「稍后再试」，503 `OC_READ_BUSY`，
/// 不折成绑定失效。
#[cfg(windows)]
fn windows_outbox_window_credential(
    st: &RemoteState,
    device: &str,
    session_id: &str,
    window_identity: &str,
    token: &str,
) -> Result<(), NativeError> {
    use crate::database::dao::opencode_outbox as queue;
    let credential = st
        .opencode_native
        .store()
        .try_with(|conn| queue::windows_credential(conn, device, session_id, token));
    let credential = match credential {
        Some(Ok(Some(credential))) => credential,
        // 无凭据：该令牌从未登记在本设备/本会话，不能猜窗。
        Some(Ok(None)) => {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "the original local queue binding is not available",
            ))
        }
        // 锁忙 / 查询本身失败都不是「绑定失效」。
        Some(Err(_)) | None => {
            return Err(NativeError::new(
                codes::OC_READ_BUSY,
                "native read delivery is busy",
            ))
        }
    };
    if credential.identity.window_identity.as_deref() != Some(window_identity) {
        return Err(NativeError::new(
            codes::OC_BINDING_STALE,
            "the local queue binding belongs to another window",
        ));
    }
    Ok(())
}

/// 本地队列离线读取：已有项的 session 由持久账本确认，无需原生服务在线。
///
/// Windows 逐窗读取：可选 `windowIdentity` 要求 `bindingToken` 登记在同一完整窗
/// 键上（[`windows_outbox_window_credential`]），同 SID 双窗不串项；设备复核三态
/// （真实无效 403，锁忙/查询失败 503 `OC_READ_BUSY`）。未携带 `windowIdentity`
/// 时保持旧行为（按令牌所属 scope 读取）。
pub async fn native_outbox(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some((_device_id, _)) = device_identity(st.as_ref(), &headers) else {
        return forbidden_defense();
    };
    let Some(sid) = params
        .get("session_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    else {
        return bad_request();
    };
    let token = match expected_binding_header(&headers) {
        Ok(Some(token)) if !token.is_empty() => token,
        Ok(_) => {
            return native_error_response(&NativeError::new(
                codes::OC_BINDING_STALE,
                "the selected native binding is required",
            ))
        }
        Err(response) => return response,
    };
    #[cfg(windows)]
    if let Some(response) = windows_read_device_check(st.as_ref(), &_device_id) {
        return response;
    }
    #[cfg(windows)]
    if let Some(identity) = params
        .get("windowIdentity")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        if let Err(error) =
            windows_outbox_window_credential(st.as_ref(), &_device_id, sid, identity, token)
        {
            return native_error_response(&error);
        }
    }
    #[cfg(windows)]
    let snapshot = match st
        .opencode_native
        .windows_outbox_view(&_device_id, sid, token)
    {
        Ok(snapshot) => snapshot,
        Err(error) => return native_error_response(&error),
    };
    #[cfg(not(windows))]
    let pinned = {
        let active = match st.opencode_native.restore_active_target(sid) {
            Ok(active) => active.map(|(_, target)| target),
            Err(error) => return native_error_response(&error),
        };
        // 视图发布的绑定令牌带会话/位置作用域，路由行只保存目标；有作用域的
        // 已发布快照必须优先按令牌取回，否则同目标也会被无作用域重算判成不符。
        // 读操作只按令牌所属目标读取本地账本，不认领、不写原生。
        let target = match &active {
            Some(target) if st.opencode_native.binding_matches(target, token) => {
                Some(target.clone())
            }
            _ => st.opencode_native.cached_target_for_binding(sid, token),
        };
        let Some(target) = target else {
            return native_error_response(&NativeError::new(
                codes::OC_BINDING_STALE,
                "the selected native binding changed",
            ));
        };
        target
    };
    #[cfg(not(windows))]
    let snapshot = match st
        .opencode_native
        .outbox_view_for_target(sid, &pinned.directory.to_string_lossy())
    {
        Ok(value) => value,
        Err(error) => return native_error_response(&error),
    };
    json_no_store(
        StatusCode::OK,
        serde_json::to_value(snapshot).unwrap_or_else(|_| serde_json::json!({})),
    )
}

/// GET /m/api/v1/opencode/actions/{action_id}（只读动作视图；别人的动作 404）。
/// GET /opencode/actions?session_id=（J2 无本地锚发现）：属主设备×会话的**需核对
/// 动作清单**——动作行（含 runtime_dead 呈现面）+ 前置拒绝（NotSent 视图）。
/// 绑定态无关（旧绑定 409 下仍可用）；非属主设备同名会话查询=空数组（不泄露
/// 存在性，与 read 同口径）；移动端把服务端清单与本地锚按 action ID 去重。
///
/// 平台：macOS 与 Windows 均可读（[`native_readonly_supported`]）；Windows 属主设备
/// 可读取本会话动作清单，非属主仍空数组/不泄露存在性。非 macOS/非 Windows 平台仍
/// 返回 409 `OC_PLATFORM_UNVERIFIED`。写操作平台门与 Windows 写准入（`windows_admission`）
/// 均不受本接口影响。
pub async fn native_action_list(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some((device_id, _)) = device_identity(st.as_ref(), &headers) else {
        return forbidden_defense();
    };
    let Some(sid) = params
        .get("sessionId")
        .or_else(|| params.get("session_id"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return bad_request();
    };
    // 7a：Windows 逐窗请求可带已验证窗口身份；服务端只返回归属该窗的动作，
    // 不把同 SID 另一窗口的动作混进来。缺失/空白 = 旧行为（按会话返回）。
    // 显式空值不得降级成「未传」（否则同 SID 其他窗会混入）：参数缺席才是旧行为。
    let window_identity = match params.get("windowIdentity") {
        None => None,
        Some(raw) => {
            let identity = raw.trim();
            if identity.is_empty() {
                return bad_request();
            }
            Some(identity.to_string())
        }
    };
    if !native_readonly_supported() {
        return json_error(
            StatusCode::CONFLICT,
            OC_PLATFORM_UNVERIFIED,
            OC_PLATFORM_UNVERIFIED,
            OC_PLATFORM_UNVERIFIED_REASON,
        );
    }
    match st
        .opencode_native
        .actions_for_session(&device_id, &sid, window_identity.as_deref())
        .await
    {
        Ok(views) => {
            let items: Vec<serde_json::Value> = views
                .iter()
                .map(|view| serde_json::to_value(view).unwrap_or_else(|_| serde_json::json!({})))
                .collect();
            json_no_store(StatusCode::OK, serde_json::Value::Array(items))
        }
        Err(err) => native_error_response(&err),
    }
}

pub async fn native_action_read(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Path(action_id): Path<String>,
) -> Response {
    let Some((device_id, _)) = device_identity(st.as_ref(), &headers) else {
        return forbidden_defense();
    };
    let action_id = action_id.trim().to_string();
    if action_id.is_empty() {
        return bad_request();
    }
    // 已冻结的 Windows Send 动作：属主只读核对不依赖新写准入，关写后仍可查询。
    // 非冻结行（旧链路）仍走平台未验证口径，不能借此取得 Windows 写权。
    #[cfg(windows)]
    {
        match st
            .opencode_native
            .windows_send_action_result(&device_id, &action_id, false)
            .await
        {
            Ok(view) => return action_response(view),
            Err(error)
                if error.code
                    != crate::services::opencode_native::actions::action_codes::NOT_FOUND =>
            {
                return native_error_response(&error)
            }
            Err(_) => {}
        }
        // 原 ID 只读核对不依赖 Windows 写平台门：属主行按账本返回，其他设备与
        // 不存在的动作同样 404（不给存在性预言机）。
        return match st.opencode_native.action(&device_id, &action_id).await {
            Ok(view) => action_response(view),
            Err(error) => native_error_response(&error),
        };
    }
    #[cfg(not(windows))]
    {
        if !native_platform_supported() {
            return json_error(
                StatusCode::CONFLICT,
                OC_PLATFORM_UNVERIFIED,
                OC_PLATFORM_UNVERIFIED,
                OC_PLATFORM_UNVERIFIED_REASON,
            );
        }
        match st.opencode_native.action(&device_id, &action_id).await {
            Ok(view) => action_response(view),
            Err(err) => native_error_response(&err),
        }
    }
}

/// POST /m/api/v1/opencode/actions/{action_id}/verify（**只读核对**，不是执行）：
/// 只按权威回读收敛结果不明的动作，绝不重发。开关关闭时同样可用（既有动作仍可核对）。
///
/// 平台：macOS 与 Windows 都可只读核对（[`native_readonly_supported`]），不再对 Windows
/// 一票 409。Windows 走 services 层统一受保护入口 `windows_verify_action`：冻结 Send 用
/// 冻结核对，Decide/Answer/Stop/SetAgent/PromoteInbox/Retract 用统一只读 verify；属主/
/// 代际仍由账本复核，非属主与不存在同码 404（不泄露存在性）。
/// 非 macOS/非 Windows 平台仍返回 409 `OC_PLATFORM_UNVERIFIED`。本接口不触碰写权，
/// Windows 写准入仍由 `windows_admission` 管。
pub async fn native_action_verify(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Path(action_id): Path<String>,
) -> Response {
    let Some((device_id, _)) = device_identity(st.as_ref(), &headers) else {
        return forbidden_defense();
    };
    let action_id = action_id.trim().to_string();
    if action_id.is_empty() {
        return bad_request();
    };
    // Windows：统一只读核对入口（冻结 Send 走冻结核对，其余形态走统一 verify），
    // 不依赖新写准入；属主/不存在同码 404。绝不借本接口取得任何 Windows 写权。
    #[cfg(windows)]
    {
        return match st
            .opencode_native
            .windows_verify_action(&device_id, &action_id)
            .await
        {
            Ok(view) => action_response(view),
            Err(err) => native_error_response(&err),
        };
    }
    #[cfg(not(windows))]
    {
        if !native_readonly_supported() {
            return json_error(
                StatusCode::CONFLICT,
                OC_PLATFORM_UNVERIFIED,
                OC_PLATFORM_UNVERIFIED,
                OC_PLATFORM_UNVERIFIED_REASON,
            );
        }
        match st.opencode_native.verify(&device_id, &action_id).await {
            Ok(view) => action_response(view),
            Err(err) => native_error_response(&err),
        }
    }
}

/// POST /m/api/v1/opencode/actions/{action_id}/confirm-unknown（patch3 D2，
/// **用户显式确认终态未知**，不是执行也不是核对）：死代际 `acknowledged`/`unconfirmed`
/// 行的用户可达出口。账本转入 `unknown_confirmed` 归档态（判定保持未知，不冒充定案；
/// 审计 = 理由词 `user_confirmed_unknown` + 属主设备 + `updated_at`）；未决屏障解除、
/// 待答占用释放、绝不再派发。
///
/// 拒绝面：非属主/不存在 → 404 `OC_ACTION_NOT_FOUND`（不泄露存在性）；行代际仍可核对
/// （当前活代际）→ 409 `OC_ACTION_STATE`（零变更）。其余状态（终态/派发中/未派发）
/// 幂等原样返回当前视图（与 verify 的重复点击同形态，零改写）。
///
/// 平台：macOS 与 Windows 均可用（[`native_readonly_supported`]）——该方法本身平台无关，
/// 已有属主/代际/占用释放语义，Windows 属主可对符合状态机的行确认终态未知；异设备仍
/// 404（不泄露存在性）。非 macOS/非 Windows 平台仍返回 409 `OC_PLATFORM_UNVERIFIED`。
/// 这是「确认结果未知」而非执行，Windows 写准入仍由 `windows_admission` 管。
pub async fn native_action_confirm_unknown(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Path(action_id): Path<String>,
) -> Response {
    let Some((device_id, _)) = device_identity(st.as_ref(), &headers) else {
        return forbidden_defense();
    };
    let action_id = action_id.trim().to_string();
    if action_id.is_empty() {
        return bad_request();
    };
    if !native_readonly_supported() {
        return json_error(
            StatusCode::CONFLICT,
            OC_PLATFORM_UNVERIFIED,
            OC_PLATFORM_UNVERIFIED,
            OC_PLATFORM_UNVERIFIED_REASON,
        );
    }
    match st
        .opencode_native
        .confirm_unknown(&device_id, &action_id)
        .await
    {
        Ok(view) => action_response(view),
        Err(err) => native_error_response(&err),
    }
}

/// POST /m/api/v1/opencode/actions/{action_id}/abandon-unconfirmed：
/// 用户在本设备显式放弃等待未确认动作（仅写入 `reason_code = user_abandoned`，
/// 不改变 `state = unconfirmed`，不代表未发送或已成功，跨设备仍硬阻断）。
pub async fn native_action_abandon_unconfirmed(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Path(action_id): Path<String>,
) -> Response {
    let Some((device_id, _)) = device_identity(st.as_ref(), &headers) else {
        return forbidden_defense();
    };
    let action_id = action_id.trim().to_string();
    if action_id.is_empty() {
        return bad_request();
    };
    if !native_readonly_supported() {
        return json_error(
            StatusCode::CONFLICT,
            OC_PLATFORM_UNVERIFIED,
            OC_PLATFORM_UNVERIFIED,
            OC_PLATFORM_UNVERIFIED_REASON,
        );
    }
    match st
        .opencode_native
        .abandon_unconfirmed(&device_id, &action_id)
        .await
    {
        Ok(view) => action_response(view),
        Err(err) => native_error_response(&err),
    }
}

fn action_response(view: ActionView) -> Response {
    json_no_store(
        StatusCode::OK,
        serde_json::to_value(&view).unwrap_or_else(|_| serde_json::json!({})),
    )
}

/// 配对设备只读策略；修改仅允许桌面受控设置命令。
pub async fn native_policy(State(st): State<Arc<RemoteState>>, headers: HeaderMap) -> Response {
    if device_identity(st.as_ref(), &headers).is_none() {
        return forbidden_defense();
    }
    let policy = crate::services::opencode_native::policy::read_policy(&st.store);
    let create_route = if native_platform_supported() {
        ROUTE_NATIVE
    } else if cfg!(windows) {
        // 历史 wire 值保留，服务端只允许空白终端起窗，不授权旧写。
        "legacy"
    } else {
        "unavailable"
    };
    json_no_store(
        StatusCode::OK,
        serde_json::json!({
            "policy": policy,
            "platform": std::env::consts::OS,
            "createRoute": create_route,
        }),
    )
}

/// 策略流不要求工具绑定或平台就绪；Windows 和旧路径同样必须接收策略失效通知。
pub async fn native_policy_events(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    listener_owner: Option<axum::Extension<crate::remote::server::ListenerOwner>>,
) -> Response {
    if device_identity(st.as_ref(), &headers).is_none() {
        return forbidden_defense();
    }
    let device = crate::remote::gate::extract_device(&headers).unwrap_or_default();
    let (conn_guard, close_rx) = crate::remote::server::register_sse_connection(
        &st.sse_registry,
        &device,
        crate::remote::server::listener_owner_of(listener_owner),
    )
    .await;
    if let Some(response) = sse_device_recheck_response(st.as_ref(), &device) {
        drop(conn_guard);
        return response;
    }
    let (identity, rx) = crate::services::opencode_native::policy::subscribe_policy(&st.store);
    let changes =
        futures::stream::unfold((rx, true, st), move |(mut rx, initial, st)| async move {
            if !initial {
                loop {
                    match rx.recv().await {
                        Ok(key) if key == identity => break,
                        Ok(_) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => break,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                    }
                }
            }
            Some((
                Ok::<_, Infallible>(sse::Event::default().event("policy").data("{}")),
                (rx, false, st),
            ))
        });
    let cleaned = crate::remote::server::CleanupStream {
        inner: changes.take_until(close_rx),
        _conn: conn_guard,
    };
    sse::Sse::new(cleaned)
        .keep_alive(sse::KeepAlive::default())
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 生产判据必须就是编译期事实——不允许出现「运行时可被环境变量/设置打开」的
    /// 旁路（那会让非 macOS 主机意外接入）。
    #[test]
    fn production_platform_predicate_is_macos_only() {
        assert_eq!(native_platform_supported(), cfg!(target_os = "macos"));
        #[cfg(target_os = "macos")]
        assert!(native_platform_supported());
        #[cfg(not(target_os = "macos"))]
        assert!(!native_platform_supported());
    }
}

/// Windows 专用：`RevisionDelivery::Busy` 只在 Windows 编译。用例直接驱动生产
/// [`native_revision_response`]，只注入 watch 通道、连接守卫与受控 delivery 回调，
/// 不装配 axum router / 应用状态。
///
/// 虚拟时间：本模块依赖 dev-dependency `tokio` 的 `test-util` feature
/// （`Cargo.toml` 已显式开启）。`start_paused` + `advance` 只推进到生产空闲检查的
/// 1 秒边界，不用真实 `sleep` 等待。
#[cfg(all(test, windows))]
mod revision_stream_tests {
    use super::*;
    use crate::remote::server::{SseConnGuard, SseRegistry};
    use http_body_util::BodyExt as _;
    use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

    const DEVICE: &str = "revision-stream-unit-device";
    const INITIAL_REVISION: u64 = 41;
    const NEXT_REVISION: u64 = 42;

    /// 可切换的 delivery 回调：记录每次核验次数，用来证明空闲检查真的执行过。
    struct ControlledDelivery {
        mode: AtomicU8,
        calls: AtomicUsize,
    }

    impl ControlledDelivery {
        const CURRENT: u8 = 0;
        const BUSY: u8 = 1;

        fn new_current() -> Arc<Self> {
            Arc::new(Self {
                mode: AtomicU8::new(Self::CURRENT),
                calls: AtomicUsize::new(0),
            })
        }

        fn delivery(&self) -> RevisionDelivery {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match self.mode.load(Ordering::SeqCst) {
                Self::CURRENT => RevisionDelivery::Current,
                Self::BUSY => RevisionDelivery::Busy,
                other => panic!("unexpected revision delivery mode {other}"),
            }
        }

        fn set_busy(&self) {
            self.mode.store(Self::BUSY, Ordering::SeqCst);
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    struct Harness {
        delivery: Arc<ControlledDelivery>,
        registry: Arc<SseRegistry>,
        tx: tokio::sync::watch::Sender<u64>,
        body: axum::body::Body,
    }

    fn subscribe(delivery: Arc<ControlledDelivery>) -> Harness {
        let (tx, rx) = tokio::sync::watch::channel(INITIAL_REVISION);
        let registry = Arc::new(SseRegistry::default());
        let (guard, close_rx) = SseConnGuard::register(&registry, DEVICE);
        assert!(
            registry.has(DEVICE),
            "建立流时必须登记连接守卫（流生命周期与反注册一一对应）"
        );
        let response = native_revision_response(rx, guard, close_rx, {
            let delivery = delivery.clone();
            move || delivery.delivery()
        });
        Harness {
            delivery,
            registry,
            tx,
            body: response.into_body(),
        }
    }

    /// 读取下一帧；`None` 表示 SSE 流已 EOF。
    async fn next_event(body: &mut axum::body::Body) -> Option<String> {
        body.frame().await.map(|frame| {
            let frame = frame.expect("SSE body 不应返回错误帧");
            let data = frame.data_ref().expect("SSE body 帧必须是数据帧");
            String::from_utf8(data.to_vec()).expect("SSE body 帧必须是 UTF-8")
        })
    }

    /// 只轮询一次 body：返回 `true` = 本次 poll 为 Pending（无帧、未 EOF）。
    /// 不用 `timeout`/固定 sleep，避免测试依赖真实时钟。
    async fn poll_once_is_pending(body: &mut axum::body::Body) -> bool {
        std::future::poll_fn(|cx| {
            let mut frame = std::pin::pin!(body.frame());
            std::task::Poll::Ready(std::future::Future::poll(frame.as_mut(), cx).is_pending())
        })
        .await
    }

    /// Current 发出初始帧后切到 Busy：1 秒空闲检查必须真的调用 delivery，
    /// 且 Busy 不是 Invalid，不得因此关闭流。
    #[tokio::test(start_paused = true)]
    async fn busy_idle_check_calls_delivery_and_keeps_stream_open() {
        let mut h = subscribe(ControlledDelivery::new_current());

        let initial = next_event(&mut h.body)
            .await
            .expect("Current 必须发出初始修订帧");
        assert!(
            initial.contains("event: revision"),
            "初始帧事件名错误：{initial}"
        );
        assert!(
            initial.contains(&format!("data: {INITIAL_REVISION}")),
            "初始帧必须携带 watch 当前修订：{initial}"
        );

        h.delivery.set_busy();
        let calls_before = h.delivery.calls();
        // 生产空闲检查周期固定 1s；虚拟时间精确推进到该边界。
        tokio::time::advance(std::time::Duration::from_secs(1)).await;

        assert!(
            poll_once_is_pending(&mut h.body).await,
            "Busy 空闲检查不得发帧或结束流"
        );
        assert_eq!(
            h.delivery.calls(),
            calls_before + 1,
            "1 秒空闲检查必须实际调用 delivery 回调"
        );
        assert!(h.registry.has(DEVICE), "空闲检查后连接守卫必须仍在注册表中");

        drop(h.body);
        assert!(!h.registry.has(DEVICE), "流 drop 后连接守卫必须反注册");
    }

    /// 回调仍为 Busy 时收到新 revision：交付路径必须核验一次 Busy，
    /// 随后直接 EOF，不能把该 revision 帧发给客户端。
    #[tokio::test(start_paused = true)]
    async fn revision_while_delivery_busy_ends_stream_without_emitting_it() {
        let mut h = subscribe(ControlledDelivery::new_current());

        let initial = next_event(&mut h.body)
            .await
            .expect("Current 必须发出初始修订帧");
        assert!(
            initial.contains(&format!("data: {INITIAL_REVISION}")),
            "{initial}"
        );

        h.delivery.set_busy();
        let calls_before = h.delivery.calls();
        h.tx.send(NEXT_REVISION)
            .expect("订阅流应仍持有 watch 接收端");

        assert!(
            next_event(&mut h.body).await.is_none(),
            "Busy 时新 revision 必须让流 EOF，且不得发出该 revision 帧"
        );
        assert_eq!(
            h.delivery.calls(),
            calls_before + 1,
            "交付新 revision 前必须核验一次 Busy"
        );

        drop(h.body);
        assert!(!h.registry.has(DEVICE), "流结束后连接守卫必须反注册");
    }

    #[test]
    fn r8_macos_view_consistent_after_await_detects_any_drift() {
        assert!(macos_view_consistent_after_await(
            "tok-1",
            Some("svc-1"),
            Some(100),
            Some(1),
            "tok-1",
            Some("svc-1"),
            Some(100),
            Some(1),
        ));
        assert!(!macos_view_consistent_after_await(
            "",
            Some("svc-1"),
            Some(100),
            Some(1),
            "",
            Some("svc-1"),
            Some(100),
            Some(1),
        ));
        assert!(!macos_view_consistent_after_await(
            "tok-1",
            Some("svc-1"),
            Some(100),
            Some(1),
            "tok-2",
            Some("svc-1"),
            Some(100),
            Some(1),
        ));
        assert!(!macos_view_consistent_after_await(
            "tok-1",
            Some("svc-1"),
            Some(100),
            Some(1),
            "tok-1",
            Some("svc-2"),
            Some(100),
            Some(1),
        ));
        assert!(!macos_view_consistent_after_await(
            "tok-1",
            Some("svc-1"),
            Some(100),
            Some(1),
            "tok-1",
            Some("svc-1"),
            Some(101),
            Some(1),
        ));
        assert!(!macos_view_consistent_after_await(
            "tok-1",
            Some("svc-1"),
            Some(100),
            Some(1),
            "tok-1",
            Some("svc-1"),
            Some(100),
            Some(2),
        ));
    }
}
