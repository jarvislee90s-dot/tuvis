// /m/api/v1/*：sessions（P8 数据同源，读扫描总线共享快照）+ host（P8a/P8b 页头数据）
// + pair/pin（M5 A3 访问密码配对，唯一换 cookie 入口）+ events（M3 Task 6 SSE 实时通道）
// + session-messages（Task 7）+ session-files / file（M3 Task 8 文件路径提取与安全读取）
// + session-send / send-info / queue 系（M7 Task 6 注入三端点）
// + session-approve-options / session-approve（M8 Task 11 审批选项与一键应答）
// + session-open（M6R–M9R Task 11 一键 resume，R5）

use axum::body::Bytes;
use axum::{
    extract::{ConnectInfo, Query, State},
    http::StatusCode,
    response::{sse, IntoResponse, Response, Sse},
    Json,
};
use futures::stream::{Stream, StreamExt as _};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::Arc;
use tokio_stream::wrappers::BroadcastStream;

use super::server::{CleanupStream, FreshSessionMode, RemoteState, SseConnGuard};

/// 看板隐藏过滤（APP 软归档=「叉」语义，2026-09-20 体验批二修订）：hidden →
/// 一律从响应剔除（仅手机看板；桌面走 invoke 不经此端点）。**无自动回归**——
/// 初版「非绿∨未读即回归」判据把 W4 持久未读（转绿插行、24h 过期、已读才删）
/// 误当活动信号，导致带未读的会话归档后 3s 内必被拉回（实测废弃）。叉掉 =
/// 不再跟踪管理，恢复只有历史页「移回看板」一条路。counts 按过滤后重算。
/// GET /sessions 与 SSE snapshot 帧共用本函数——两个入口口径一致，隐藏卡片
/// 不会经另一通道诈尸。
fn apply_board_hidden(
    st: &Arc<RemoteState>,
    mut resp: crate::session::SessionsResponse,
) -> crate::session::SessionsResponse {
    let hidden: std::collections::HashSet<String> = (st.board_hidden_ids)().into_iter().collect();
    if hidden.is_empty() {
        return resp;
    }
    resp.sessions.retain(|s| !hidden.contains(&s.id));
    resp.total_count = resp.sessions.len();
    resp.waiting_count = resp
        .sessions
        .iter()
        .filter(|s| matches!(s.status, crate::session::SessionStatus::Waiting))
        .count();
    resp
}

/// GET /m/api/v1/sessions：数据源注入（生产 = `scan_bus::current_or_scan`，读共享快照），
/// `SessionsResponse` 已 camelCase 序列化（前端约定 totalCount）。
///
/// 扫描必须在 `spawn_blocking` 里跑：生产源是**同步阻塞**调用
/// （读快照通常即时；冷启动无成功快照时等待首扫发布：sysinfo 全进程刷新 + 各工具会话解析，
/// 可达数秒），直接放在 async handler 里会周期性堵死 tokio worker——移动端 3s 轮询下
/// 即为持续拖垮（桌面侧同一函数已按此包，实机教训见 `commands/session.rs` 的
/// `get_all_sessions`）。
pub async fn sessions(State(st): State<Arc<RemoteState>>) -> impl IntoResponse {
    // 闭包捕获 state 的 Arc（Send + Sync + 'static）：`session_source` 是 Box<dyn Fn> 不可
    // clone，故整体 move 进阻塞线程池，在池内调用注入源
    let st = st.clone();
    let response = tokio::task::spawn_blocking(move || {
        let resp = apply_board_hidden(&st, (st.session_source)());
        // C7：配对不确定打标（spec §5）——进程缝与快照同段取得（生产同为 sysinfo
        // 同步重活）；打标在 Value 层做，Session 结构体与其构造点零改动
        let ambiguous = pairing_ambiguous_set(&st);
        let mut value = tag_pairing_ambiguous(resp, &ambiguous);
        // C04：会话列表与 SSE 快照同带可信 hostId（消费前与 /host 确认对齐）。
        attach_host_id(&st, &mut value);
        value
    })
    .await
    .unwrap_or_else(|e| {
        // JoinError（任务 panic/取消）降级为空响应：移动端拿到 0 会话而非连接错误，
        // 与桌面侧 sessions 命令的降级形态一致
        log::error!("远程会话扫描任务异常: {e}");
        empty_sessions_value()
    });
    // M2-R2 顺手项：会话数据是设备门禁下的私有数据，禁止中间层/浏览器缓存
    (
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(response),
    )
        .into_response()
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
/// 快照 → Value 并附加 `version`（扫描总线发布版本）与 `hostId`（C04：可信主机
/// 身份，供客户端在消费前与 `/host` 确认对齐）。**客户端据此做快照对账/纠偏**——
/// 重连后拿 version 与本地已知版本比对，识别「首帧是否比本地记忆更新」。
/// 序列化理论不可达失败（C 风格字段无 map 键/浮点 NaN）→ 空快照 Value 兜底。
pub(crate) fn snapshot_frame_for_test(
    resp: crate::session::SessionsResponse,
    version: u64,
    host_id: Option<&str>,
) -> serde_json::Value {
    let mut v = serde_json::to_value(resp).unwrap_or_else(|e| {
        log::warn!("SSE 快照序列化失败，降级为空快照: {e}");
        empty_sessions_value()
    });
    if let Some(obj) = v.as_object_mut() {
        obj.insert("version".into(), serde_json::json!(version));
        obj.insert(
            "hostId".into(),
            host_id.map_or(serde_json::Value::Null, |id| serde_json::json!(id)),
        );
    }
    v
}

/// C04：从 `/host` 同一注入缝的载荷中提取稳定 hostId（缺失/空 → Null）。
/// 必须在阻塞线程池内调用（生产 host_source 会读设置库）。
pub(crate) fn host_id_from_payload(payload: &serde_json::Value) -> serde_json::Value {
    payload
        .get("host")
        .and_then(|host| host.get("hostId"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map_or(serde_json::Value::Null, |id| serde_json::json!(id))
}

/// C04：把可信 hostId 附到会话载荷（REST 与 SSE 同口径）。
pub(crate) fn attach_host_id(st: &Arc<RemoteState>, value: &mut serde_json::Value) {
    if let Some(obj) = value.as_object_mut() {
        obj.insert("hostId".into(), host_id_from_payload(&(st.host_source)()));
    }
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

/// GET /m/api/v1/events（M3 Task 6，C1 后半）：SSE 实时通道。
/// - 首帧 = 全量会话快照（走 `scan_bus::ensure_fresh`：快照龄 ≤ 2s，超龄则请求补扫并
///   等待上限 3s，超时按现有快照降级），帧内携带 `version`（扫描总线发布版本，
///   **供客户端快照对账/纠偏**）；此后只推跃迁边沿（watcher 是唯一去重点，铁律 4——
///   本层不独立去重、来一条推一条）；
/// - gate 由 nest 内层 layer 结构性覆盖（本端点注册在 api_router 内），无需另加 middleware；
/// - 心跳用 `Sse::keep_alive(KeepAlive::default())`：axum 自带 15s 空注释帧
///   （简报的 `: ping` 等效物，无需自拼 interval 流——简报 Step 1 注释"心跳省略实现"即指此）；
/// - 断流：客户端断开 → axum drop 本流 → BroadcastStream 释放 Receiver；扫描侧已改为
///   订阅共享快照（watcher 不再自行扫描），本层只负责连接注册与清理；
/// - 吊销/停止即时断连（M4 T0a）：连接注册进 sse_registry，信号经 take_until 终止流
pub async fn events(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
) -> Sse<impl Stream<Item = Result<sse::Event, Infallible>>> {
    // 先订阅、后取快照（顺序刻意，勿换）：subscribe 在快照计算之前，期间产生的跃迁
    // 落进 broadcast 缓冲（容量 64）并在快照帧之后依次送出；若反序，快照与订阅之间
    // 发生的跃迁会永久丢失（重连后的看板状态与真实脱节）
    let rx = st.watcher_tx.subscribe();
    // M4 T0a：gate 已过闸，此处必能取到设备 id（防御性 None 时跳过注册只服务）
    let device = super::gate::extract_device(&headers).unwrap_or_default();
    // R6：订阅之后、快照 await **之前**注册——注册守卫 Drop 即反注册：
    // ① 握手期断开（handler future 被 drop）不泄漏计数；② 快照等待期间
    // disconnect_all/吊销能关断本连接（旧实现在快照后才注册，有吊销窗口）
    let (conn_guard, mut close_rx) = SseConnGuard::register(&st.sse_registry, &device);
    // 快照走 spawn_blocking：ensure_fresh 内部可能等待补扫（上限 3s）并轮询，是同步
    // 阻塞调用；直接 await 会堵死 tokio worker——与 sessions handler 同一先例
    // （实机教训见 commands/session.rs 的 get_all_sessions 注释）。
    // 闭包整体 move 一份 RemoteState 的 Arc（st 之后不再使用）：ensure_fresh **与**
    // apply_board_hidden 过滤**全部在阻塞线程池内**完成——后者经
    // database/dao/board_hidden.rs 锁全局 SQLite 互斥量，留在 async worker 上会被
    // 长事务 DB 写者阻塞（2026-10-29 线程卫生回归点）。同过 apply_board_hidden
    // （与 GET /sessions 同函数）：软归档隐藏卡片不得经 SSE snapshot 通道诈尸
    let st_snap = st.clone();
    // R9：等待快照期间同时监听吊销/停服信号——收到即以空快照帧收尾并立即结束握手，
    // 不再有「吊销要等补扫上限（≤3s）结束才生效」的窗口
    type SseStream =
        std::pin::Pin<Box<dyn futures::Stream<Item = Result<sse::Event, Infallible>> + Send>>;
    let (snapshot_json, host_id, handshake_closed) = tokio::select! {
        res = tokio::task::spawn_blocking(move || {
            let snap = crate::adapter::scan_bus::ensure_fresh(
                std::time::Duration::from_secs(2),
                std::time::Duration::from_secs(3),
            );
            let value = apply_board_hidden(&st_snap, snap.data.clone());
            // C04：快照与 /host 取同一注入缝的稳定身份；缺失 → Null（客户端按未知处理）。
            let host_value = host_id_from_payload(&(st_snap.host_source)());
            let host_id = host_value.as_str().map(str::to_owned);
            let frame = snapshot_frame_for_test(value, snap.version, host_id.as_deref());
            let json = serde_json::to_string(&frame).unwrap_or_else(|e| {
                log::warn!("SSE 快照序列化失败，降级为空快照: {e}");
                EMPTY_SESSIONS_JSON.to_string()
            });
            (json, host_id)
        }) => match res {
            Ok((json, host_id)) => (json, host_id, false),
            Err(e) => {
                // JoinError（任务 panic/取消）降级为空快照：移动端拿到 0 会话而非断流
                log::error!("SSE 快照等待异常: {e}");
                // 降级帧同样带 version(=0)，客户端对账口径一致；身份未知 → 不驱动消费。
                (
                    snapshot_frame_for_test(
                        crate::session::SessionsResponse {
                            sessions: Vec::new(),
                            total_count: 0,
                            waiting_count: 0,
                        },
                        0,
                        None,
                    )
                    .to_string(),
                    None,
                    false,
                )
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
                    None,
                )
                .to_string(),
                None,
                true,
            )
        }
    };
    let initial = futures::stream::once(async move {
        Ok(sse::Event::default().event("snapshot").data(snapshot_json))
    });
    // C04：跃迁帧同带可信 hostId；身份未知的帧由客户端按「未对齐」丢弃/暂存。
    let transitions = BroadcastStream::new(rx).filter_map(move |msg| {
        let host_id = host_id.clone();
        async move {
            // Lagged（消费者落后超通道容量）与 Closed 均非致命：broadcast 丢最旧事件是通道
            // 语义（宁可缺边沿也不阻塞 watcher 生产端），重连时的全量快照负责校正——丢弃该条继续流
            let e = msg.ok()?;
            let mut value = match serde_json::to_value(&e) {
                Ok(value) => value,
                Err(err) => {
                    // 不产出空 data 帧：前端 JSON.parse("") 会抛错且该帧无信息量
                    log::warn!("跃迁事件序列化失败，丢弃该帧: {err}");
                    return None;
                }
            };
            if let Some(obj) = value.as_object_mut() {
                obj.insert(
                    "hostId".into(),
                    host_id
                        .as_deref()
                        .map_or(serde_json::Value::Null, |id| serde_json::json!(id)),
                );
            }
            Some(Ok(sse::Event::default()
                .event("transition")
                .data(value.to_string())))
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
    Sse::new(cleaned).keep_alive(sse::KeepAlive::default())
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

fn legacy_ui_config_snapshot(st: &RemoteState) -> super::appearance::RemoteAppearance {
    (st.ui_config_source)()
        .as_deref()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .map_or_else(super::appearance::RemoteAppearance::default, |value| {
            super::appearance::from_legacy(&value)
        })
}

/// GET /m/api/v1/ui-config：读取主机最后保存的完整远程外观快照。
/// 旧桌面五字段配置仅作未保存过网页快照时的初值；响应附 `/host` 同源 hostId。
pub async fn ui_config(State(st): State<Arc<RemoteState>>) -> impl IntoResponse {
    let saved = st.store.with(super::appearance::read_saved);
    let snapshot = saved.unwrap_or_else(|| legacy_ui_config_snapshot(&st));
    let host_id = host_id_from_payload(&(st.host_source)());
    let mut body =
        serde_json::to_value(snapshot.without_identity()).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(fields) = body.as_object_mut() {
        fields.insert("hostId".to_owned(), host_id);
    }
    (
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(body),
    )
        .into_response()
}

/// PUT /m/api/v1/ui-config：S5 外观写入口。
/// 路由整体处于配对 gate 内；此外必须提交点击时已确认的 expectedHostId，
/// 防止同址换机后旧页把草稿写入新主机。baseKnown=false 时只合并 editedFields；
/// 无来源字段的旧请求及 baseKnown=true 均保留完整快照替换语义。
pub async fn save_ui_config(
    State(st): State<Arc<RemoteState>>,
    Json(request): Json<super::appearance::RemoteAppearanceSaveRequest>,
) -> Result<Response, StatusCode> {
    let expected = request.expected_host_id().trim();
    if expected.is_empty() {
        return Err(StatusCode::CONFLICT);
    }
    let host_id = host_id_from_payload(&(st.host_source)());
    if host_id.as_str() != Some(expected) {
        return Err(StatusCode::CONFLICT);
    }
    let requested = request.snapshot();
    requested.validate().map_err(|_| StatusCode::BAD_REQUEST)?;
    // ui_config_source 可能读取另一数据库入口，必须在 DeviceStore 锁外求值。
    let initial = request
        .has_unknown_base()
        .then(|| legacy_ui_config_snapshot(&st));
    let saved = st
        .store
        .with(|conn| {
            let snapshot = match initial {
                Some(initial) => {
                    let current = super::appearance::read_saved(conn).unwrap_or(initial);
                    request.merge_edited_fields(&current)
                }
                None => requested,
            };
            super::appearance::save_atomic(conn, &snapshot)
        })
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut body = serde_json::to_value(saved).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if let Some(fields) = body.as_object_mut() {
        fields.insert("hostId".to_owned(), host_id);
    }
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(body),
    )
        .into_response())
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
pub async fn guarded_session_files(
    State(st): State<Arc<RemoteState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, StatusCode> {
    let expected = params
        .get("expected_host_id")
        .map(String::as_str)
        .unwrap_or("");
    if expected.is_empty() || host_id_from_payload(&(st.host_source)()).as_str() != Some(expected) {
        return Err(StatusCode::CONFLICT);
    }
    session_files(State(st), Query(params)).await
}

pub async fn session_files(
    State(st): State<Arc<RemoteState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, StatusCode> {
    let host_id = host_id_from_payload(&(st.host_source)());
    if let Some(expected) = params.get("expected_host_id") {
        if expected.is_empty() || host_id.as_str() != Some(expected.as_str()) {
            return Err(StatusCode::CONFLICT);
        }
    }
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
    // path_source 不可 clone（Box<dyn Fn>）：整体 move 进阻塞线程池调用（与
    // session_messages handler 的写法一致）
    let st = st.clone();
    let (files, truncated) = tokio::task::spawn_blocking(move || {
        let (mut files, truncated) = (st.path_source)(agent.as_str(), sid.as_str(), limit);
        // 列表/preview 的 cwd 基准与 /file 读取**不同源**（如实申报，勿再声称同一份）：
        // 本端点算 file_key 用动作路径的**新鲜**快照（cwd 变更后旧快照会把 file_key
        // 算错），而 /file（api::read_file）仍用显示快照 session_source 定 cwd——
        // 分歧已接受，待后续收敛；两者都不使用消息流里的 pg.cwd
        let preview_cwd = st
            .fresh_session_source()
            .sessions
            .into_iter()
            .find(|s| s.id == sid && s.agent_type.tool_id() == agent)
            .map(|s| s.project_path);
        for entry in &mut files {
            entry.file_key = Some(crate::file_identity::file_identity_key(
                &entry.path,
                preview_cwd.as_deref(),
                cfg!(windows),
            ));
        }
        (files, truncated)
    })
    .await
    .map_err(|e| {
        log::error!("文件路径提取任务异常: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok((
        // 门禁下的私有数据（会话涉及的文件路径），禁止中间层缓存（sessions 同规）
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({ "files": files, "truncated": truncated, "hostId": host_id })),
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
    let st = st.clone();
    // 观测日志用副本（agent/sid 已 move 进阻塞闭包——T4 同款 use-after-move 规避）
    let (agent_for_log, sid_for_log) = (agent.clone(), sid.clone());
    let mut subagents = tokio::task::spawn_blocking(move || {
        match st.subagent_source.get(agent.as_str()) {
            Some(f) => f(agent.as_str(), sid.as_str()),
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

/// GET /m/api/v1/session-subagent-messages?agent_type=&session_id=&subagent_id=&limit=
/// （观察台 §三）`{messages: SessionMessage[], truncated: bool, supported: bool}`
/// - 载荷与 /session-messages 同形（SessionMessage 逐字段同构）+ supported 标志
///   ——前端消息渲染器零适配；
/// - source 未装配（opencode/kimi/codex）→ 200 `{messages:[], truncated:false,
///   supported:false}`（「暂不支持查看详情」是正常态不是错误，不给 404）；
/// - claude 读取失败（会话/转写不存在）→ 404（session_messages 同映射：细节只进日志）；
/// - 缺参/空白 → 400；subagent_id 含 `/`、`\`、`..`、`\0` → 400（该 id 直接拼
///   `subagents/agent-<id>.jsonl` 文件名——content.rs 会话守卫同款）；
/// - limit 缺省 200（clamp [1,1000] 在注入核 `read_claude_subagent_messages_with`
///   入口——本端点不经 session-messages 的派发核，评审 P1-2）；no-store；spawn_blocking。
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
    let st = st.clone();
    let agent_for_log = agent.clone(); // 闭包 move 后日志仍可用
    let result = tokio::task::spawn_blocking(move || {
        match st.subagent_message_source.get(agent.as_str()) {
            Some(f) => f(sid.as_str(), sub.as_str(), limit).map(|pg| (pg, true)), // supported=true（装配即支持）
            None => Ok((
                crate::remote::content::MessagesPage {
                    messages: Vec::new(),
                    truncated: false,
                    cwd: None,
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
        Ok((pg, supported)) => Ok((
            [(axum::http::header::CACHE_CONTROL, "no-store")],
            Json(serde_json::json!({
                "messages": pg.messages,
                "truncated": pg.truncated,
                "supported": supported,
            })),
        )
            .into_response()),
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
/// 安全文件只读读取（read_file_safe：任意路径可读、只读、统一 20 MiB 内容上限，
/// 实际读取同样有界——2026-11-12 note §三（宪法 D22）取消目录级准入，
/// 信任边界回到已授权总闸门；`SENSITIVE_DIRS` 仅创建域消费）。
/// - 缺参 / 空白 → 400（身份字段缺失用可识别 reasonCode：missing_expected_host_id
///   等）；session_id 不在会话快照 → 404；
/// - 身份三分（T09）：客户端缺 host → 400；**服务器自身无法验证身份** → 503
///   `host_unverified`（不是换主机，不能永久失效）；双方已验证但不一致 → 409
///   `host_changed`（文件 I/O 之前拒绝）；
/// - 图片 mime → 二进制响应 + Content-Type；文本 → JSON `{content, mime, size}`；
/// - 拒绝（不存在/超限/目录/权限不足/IO）→ 403 + `{"error":"<reason>"}`（snake_case
///   原因码：too_large/not_found/not_file/permission_denied/io，前端据此分診文案）
///   + log::warn；
/// - cwd 查找与文件读取同在一个 `spawn_blocking` 里：会话快照源是同步阻塞调用
///   （sysinfo 全进程刷新，实机教训见 commands/session.rs），文件 IO 同为重活。
pub async fn read_file(
    State(st): State<Arc<RemoteState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, StatusCode> {
    let Some(sid) = params
        .get("session_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        // C13 / I7：缺参必须是可识别的 400（reasonCode），前端才能区分是哪一参。
        return Ok(bad_request_reason("missing_session_id"));
    };
    let Some(path) = params
        .get("path")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return Ok(bad_request_reason("missing_path"));
    };
    // C13（复审 major）：文件读取必须绑定点击时冻结的**主机身份 + 完整会话身份**，
    // 缺字段不授予旧客户端兼容例外；主机不符在文件 I/O 之前拒绝。
    let Some(expected_host_id) = params
        .get("expected_host_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return Ok(bad_request_reason("missing_expected_host_id"));
    };
    let Some(agent_type) = params
        .get("agent_type")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return Ok(bad_request_reason("missing_agent_type"));
    };
    // C13 / I7 / T09 Major 1：身份失败三分，不共用 host_changed：
    // ① 客户端缺 expected_host_id → 上面 400 missing_expected_host_id（可重新确认补上）；
    // ② 服务器自己拿不出 hostId → 503 host_unverified（**不是**换主机：不能据此让
    //    预览永久失效；服务器稍后能验证身份时重试即可恢复）；
    // ③ 双方都有身份但不一致 → 409 host_changed（已证换主机，旧目标零重读）。
    let current_host = host_id_from_payload(&(st.host_source)());
    let Some(current_host_id) = current_host.as_str() else {
        log::warn!("file: 服务器主机身份暂不可验证（expected={expected_host_id}）");
        return Ok(json_no_store(
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({ "error": "host_unverified", "reasonCode": "host_unverified" }),
        ));
    };
    if current_host_id != expected_host_id.as_str() {
        log::warn!("file: 主机身份不符（expected={expected_host_id} current={current_host_id}）");
        // C13 / I7：主机不符必须是**可识别**的 409，不能是空体 403 ——
        // 前端按 409 `host_changed` 显示「重新确认主机」入口；403 只会落到
        // 「无法预览」且无恢复路径（评审 I7 的根因）。与 session_attachment /
        // guarded_session_messages 的同族契约一致。
        return Ok(json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({ "error": "host_changed", "reasonCode": "host_changed" }),
        ));
    }
    let st = st.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        // 数据同源铁律 3：cwd 直调注入的会话源（生产 = scan_bus::current_or_scan，
        // 与看板同一份快照），不另立查找函数
        let resp = (st.session_source)();
        // C13：会话身份必须同时匹配 id 与工具类型（同 id 跨工具碰撞不得串读）。
        let Some(session) = resp
            .sessions
            .into_iter()
            .find(|s| s.id == sid && s.agent_type.tool_id() == agent_type)
        else {
            return FileReadOutcome::NoSession;
        };
        // 敏感黑名单基准：经注入缝取真实 home（M5 P2-a 追记——直接传 None 曾使
        // 主目录内黑名单整段失效，见 read_file_safe 文档）
        let home = (st.home_source)();
        match crate::remote::files::read_file_safe(&session.project_path, &path, home.as_deref()) {
            Ok((bytes, mime)) => FileReadOutcome::Found(bytes, mime),
            Err(e) => FileReadOutcome::Rejected(e),
        }
    })
    .await
    .map_err(|e| {
        log::error!("文件读取任务异常: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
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
        // 归档记录本身不能证明当前活会话目标；不以同 SID 的历史记录推断 cwd。
        FileReadOutcome::NoSession => Ok(json_no_store(
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": "live_session_required" }),
        )),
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
/// - `before` 游标不做（Task 7 裁决）：M3 不做向上翻页，更早内容由前端以更大 limit 重拉；
/// - 文件/SQLite IO 是重活，`spawn_blocking` 包读取（sessions handler 同一先例），
///   不堵 tokio worker。
pub async fn guarded_session_messages(
    State(st): State<Arc<RemoteState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, StatusCode> {
    let expected = params
        .get("expected_host_id")
        .map(String::as_str)
        .unwrap_or("");
    if expected.is_empty()
        || expected
            != host_id_from_payload(&(st.host_source)())
                .as_str()
                .unwrap_or("")
    {
        return Err(StatusCode::CONFLICT);
    }
    session_messages(State(st), Query(params)).await
}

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
    let host_id = host_id_from_payload(&(st.host_source)());
    if let Some(expected) = params.get("expected_host_id") {
        if expected.is_empty() || host_id.as_str() != Some(expected.as_str()) {
            return Err(StatusCode::CONFLICT);
        }
    }
    let limit = params
        .get("limit")
        .and_then(|s| s.parse().ok())
        .unwrap_or(200);
    // message_source 不可 clone（Box<dyn Fn>）：整体 move 进阻塞线程池调用（与
    // sessions handler 捕获 session_source 的写法一致）；agent/sid 移动副本进闭包，
    // 原值保留给失败分支的日志
    let st = st.clone();
    let agent_ref = agent.clone();
    let result = tokio::task::spawn_blocking(move || {
        // M9R Task 5：改调聚合内核 read_session_messages_core（端点与确认层共用，
        // 行为不变——内核即原 message_source 直调）
        read_session_messages_core(&st, agent_ref.as_str(), sid.as_str(), limit)
    })
    .await
    .map_err(|e| {
        log::error!("会话内容读取任务异常: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    match result {
        Ok(pg) => Ok((
            // 门禁下的私有会话正文，禁止中间层缓存（sessions/host 同规）
            [(axum::http::header::CACHE_CONTROL, "no-store")],
            // Bug 1（M3 验收）：truncated = 头部截断标记，移动端据此提供
            // 「加载更早消息」（放大 limit 重拉时后端字节窗同放大）
            Json(serde_json::json!({
                "messages": pg.messages,
                "truncated": pg.truncated,
                "hostId": host_id,
            })),
        )
            .into_response()),
        Err(e) => {
            log::warn!("session-messages 读取失败（agent={agent}）: {e}");
            Err(StatusCode::NOT_FOUND)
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
//   POST /session-queue/jump    → delivered | submitted | queued{itemId,position}
//                                 | unavailable{itemId,position,reason} | failed{error}
//                                 | 400 | 404 | 403
//                                 （unavailable = F03 硬门：未证实原回合已停/目标已变，
//                                  正文未注入、行保持 pending、不自动重试）
//   POST /session-queue/retract → {ok:true} | failed{error}（守卫忙让位） | 400 | 404 | 403
// 零污染：DB 依赖全部经 RemoteState.store（测试 = 内存库）；会话快照走注入源
// （数据同源铁律）；注入器走 st.injector 缝（端点测试用 FakeInjector）。

/// 单条发送正文上限（chars 计）：移动端输入框软上限的服务端兜底
pub const MAX_SEND_CHARS: usize = 10_000;

/// POST /m/api/v1/session-send 请求体（camelCase；字段全 default——缺参不触发
/// axum 提取器 422，由 handler 统一按契约给 400 bad_request）
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSendReq {
    #[serde(default)]
    pub session_id: String,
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
    /// **C04 / R05**：发起时确认的目标主机。同 origin 换主机后旧页面的确认请求
    /// 必须 fail-closed（`409 host_changed`），不得在新主机上执行。
    /// 缺字段 = 旧客户端，同样 fail-closed（既有 `confirmed_host_guard` 语义）。
    #[serde(default)]
    pub expected_host_id: String,
    /// **C04 / C-6**：发起时确认的目标工具（`session.agentType`）。
    /// 会话 id 只在工具内唯一——同 id 不同工具的会话必须忽略来源工具就会混写。
    /// 缺字段 = 旧客户端：fail-closed（400 `tool_required`），不按 id 撞第一个。
    #[serde(default)]
    pub agent_type: String,
}

/// POST /session-queue/jump 与 /retract 请求体（camelCase；item_id 走 Option——
/// 缺参/非法由 handler 统一 400，不让 serde 提取器抢答）。
/// `interruptConfirmed`：F03 repair③——运行中插队必须由前端在打断确认框点确认后
/// 传 true；缺省 false。后端只在 `is_running` 的 claude Esc 前置路径要求 true，
/// 否则零按键返回 `unavailable{reason:"interrupt_not_confirmed"}`。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueItemReq {
    #[serde(default)]
    pub session_id: String,
    pub item_id: Option<i64>,
    #[serde(default)]
    pub interrupt_confirmed: bool,
    /// **C04 / R05**：见 [`SessionSendReq::expected_host_id`]。
    #[serde(default)]
    pub expected_host_id: String,
    /// **C04 / C-6**：见 [`SessionSendReq::agent_type`]——点名操作同样必须带工具身份。
    #[serde(default)]
    pub agent_type: String,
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
pub(crate) fn bad_request() -> Response {
    json_no_store(
        StatusCode::BAD_REQUEST,
        serde_json::json!({ "error": "bad_request" }),
    )
}

/// 403 防御（gate 已拦设备，理论不可达——handler 直取 cookie 失败时兜底）
pub(crate) fn forbidden_defense() -> Response {
    json_no_store(
        StatusCode::FORBIDDEN,
        serde_json::json!({ "error": "forbidden" }),
    )
}

/// 设备侧公共前置：cookie 提取（防御 403 的判定源）+ 花名查询（查无回落 unknown）。
/// 返回 `None` = 无有效 cookie（调用方统一给 403 防御响应；不在此构造 Response，
/// 规避 clippy::result_large_err 的大 Err 变体）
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

/// 端点侧审计（send / queue / retract 共用）：统一走 inject::audit_write
/// （DB 落库 + events::audit 日志并行，M4 T2e 惯例）
#[allow(clippy::too_many_arguments)]
fn endpoint_audit(
    st: &Arc<RemoteState>,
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
/// 不能按陈旧快照的 pid/cwd 动手
fn find_session_sync(st: &Arc<RemoteState>, session_id: &str) -> Option<crate::session::Session> {
    st.fresh_session_source()
        .sessions
        .into_iter()
        .find(|s| s.id == session_id)
}

/// **C04 / C-6**：会话身份（tool + session_id）解析结论。
///
/// 会话 id 只在工具内唯一（与 watcher / inject queue 的复合键口径一致），因此任何
/// 「按 id 取第一个」的会话选取在跨工具同 id 时都会读到别的工具的会话。本枚举把
/// 三种事实分开报，调用方据此给出可识别错误，而不是回退到按 id 撞第一个：
/// - `Found`：快照中恰有一条 `(id, tool)` 匹配——唯一可信目标；
/// - `Missing`：快照中没有该 id——目标不存在，既不能写也不能读；
/// - `ToolMismatch`：该 id 存在但属于别的工具——身份不符，绝不改投；
/// - `ToolMissing`：请求未带工具身份（旧客户端）——无从核验，必须 fail-closed。
#[derive(Debug)]
pub(crate) enum ToolScopedSession {
    /// 装箱：`Session` 约 256 字节，其余变体无载荷——不装箱会被 clippy 判
    /// `large_enum_variant`（本枚举只在错误/定位路径产生，一次分配可接受）。
    Found(Box<crate::session::Session>),
    Missing,
    ToolMismatch,
    ToolMissing,
}

/// **C04 / C-6**：按 `(session_id, agent_type)` 复合键在快照中定位会话。
///
/// 与 [`find_session_sync`] 的差别只有一点：**工具必填且参与匹配**。同 id 不同工具的
/// 两条会话不再撞第一个——只有工具也相同的那条才算命中；工具不同即 `ToolMismatch`
/// （单独成态，让调用方能给可识别原因），id 完全不在快照才 `Missing`。
pub(crate) fn find_session_by_tool_sync(
    sessions: impl IntoIterator<Item = crate::session::Session>,
    session_id: &str,
    tools: &[String],
) -> ToolScopedSession {
    if tools.is_empty() {
        return ToolScopedSession::ToolMissing;
    }
    let mut found = None;
    let mut id_exists = false;
    for session in sessions {
        if session.id != session_id {
            continue;
        }
        id_exists = true;
        if !tools
            .iter()
            .any(|tool| session.agent_type.tool_id() == tool)
        {
            continue;
        }
        if found.is_some() {
            // 同 (id, tool) 双行理论上不可达（扫描层按复合键去重）；真出现时不猜，
            // 按「无法证明唯一」处理，宁可缺失也不写。
            return ToolScopedSession::Missing;
        }
        found = Some(Box::new(session));
    }
    match (found, id_exists) {
        (Some(session), _) => ToolScopedSession::Found(session),
        (None, true) => ToolScopedSession::ToolMismatch,
        (None, false) => ToolScopedSession::Missing,
    }
}

/// **C04 / C-6**：请求里的工具身份归一（trim + 小写；空 = 未提供）。
pub(crate) fn normalize_tool_param(raw: Option<&String>) -> Vec<String> {
    raw.map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty())
        .map(|value| vec![value])
        .unwrap_or_default()
}

/// **C04 / C-6**：`tool_mismatch` 回执（目标 id 存在但属于别的工具，或工具身份
/// 无法核验）。带可识别原因码，绝不静默退化为按 id 选取。
pub(crate) fn tool_mismatch_response() -> Response {
    json_no_store(
        StatusCode::CONFLICT,
        serde_json::json!({
            "error": "tool_mismatch",
            "reasonCode": "tool_mismatch",
        }),
    )
}

/// **C04 / C-6**：工具身份缺失回执（旧客户端未带 `agent_type`）——fail-closed。
pub(crate) fn tool_required_response() -> Response {
    json_no_store(
        StatusCode::BAD_REQUEST,
        serde_json::json!({
            "error": "tool_required",
            "reasonCode": "tool_required",
        }),
    )
}

/// **C08 / T06**：目标实例已被替换（同 SID 但 pid 不再是冻结的实例）——零写。
///
/// `pid` 是终端来源已有的实例证据：进程被 resume/重启后，旧页面发起的终端配置
/// 写入不得落到新进程上（它可能已恢复成另一套模式/权限）。
pub(crate) fn target_changed_response() -> Response {
    json_no_store(
        StatusCode::CONFLICT,
        serde_json::json!({
            "error": "target_changed",
            "reasonCode": "target_changed",
        }),
    )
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
    Json(req): Json<SessionSendReq>,
) -> Response {
    // ① 参数校验（trim 判空，原文上送——归一在入队时统一做）
    let sid = req.session_id.trim().to_string();
    if sid.is_empty() || req.text.trim().is_empty() || req.text.chars().count() > MAX_SEND_CHARS {
        return bad_request();
    }
    // ①.5 **C04 / R05**：确认类写请求必须属于发起时的那台主机。
    // 同 origin 换主机后旧页面的在途发送不得在新主机上执行（零副作用）。
    // **缺字段/空串同样 fail-closed**（`confirmed_host_guard` 返回 409）：
    // 旧客户端兼容例外不再默认授予；受影响面在交接中列明。
    if let Some(response) = confirmed_host_guard(&st, &req.expected_host_id) {
        return response;
    }
    // ①.6 **C04 / C-6**：目标工具必填——会话 id 只在工具内唯一，忽略来源工具就会
    // 在跨工具同 id 时把正文写进另一个工具的会话。旧客户端（无 agentType）= 400
    // `tool_required`，不按 id 撞第一个。
    let tools = normalize_tool_param(Some(&req.agent_type));
    if tools.is_empty() {
        return tool_required_response();
    }
    // ② 设备身份（防御 403 + 花名）
    let Some((device_id, device_name)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    // ③ 会话查找（spawn_blocking：扫描是重活）+ 路由判定
    let probe_st = st.clone();
    let probe_sid = sid.clone();
    let probe_tools = tools.clone();
    let (scoped, pairing_ambiguous) = match tokio::task::spawn_blocking(move || {
        let sessions = probe_st.fresh_session_source().sessions;
        let scoped = find_session_by_tool_sync(sessions, &probe_sid, &probe_tools);
        // C7：配对不确定集合与快照同段取得（缝 = 运行进程表；生产为 sysinfo 全量
        // 扫描，与 session_source 同为同步重活，不留在 async worker）
        let ambiguous = pairing_ambiguous_set(&probe_st);
        (scoped, ambiguous)
    })
    .await
    {
        Ok(v) => v,
        Err(e) => {
            log::error!("session-send 会话扫描任务异常: {e}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
    };
    let session = match scoped {
        ToolScopedSession::Found(session) => *session,
        // 同 id 的会话存在但属于别的工具：明确告诉调用方身份不符，绝不改投。
        ToolScopedSession::ToolMismatch => return tool_mismatch_response(),
        ToolScopedSession::Missing => {
            return json_no_store(
                StatusCode::NOT_FOUND,
                serde_json::json!({ "error": "no_session" }),
            );
        }
        ToolScopedSession::ToolMissing => return tool_required_response(),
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
    // ④b H3 无头通道总开关（缺键 = 默认开；显式 "false" 才是用户关闭，非法值判关；
    //    **门在最前**——无头绑定会话先看开关，再看路由判据）。判据单点在
    //    [`headless_blocked`]（路由结论 + 开关；开关经 st.store 缝读取）。
    //    **边界**：终端注入四家恒不受本门影响。
    let tool = session.agent_type.tool_id().to_string();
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
    let pairing_hint = pairing_ambiguous.contains(&pairing_key(&tool, &session.project_name));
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
    let (item_id, position) = st.store.with(|c| {
        let id = crate::database::dao::inject_queue::enqueue_conn(
            c,
            &sid,
            &tool,
            &device_id,
            &device_name,
            &content,
            now,
        );
        let pos = crate::database::dao::inject_queue::visible_for_session_tool_conn(c, &sid, &tool)
            .len() as i64;
        (id, pos)
    });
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
        input_ready = tokio::task::spawn_blocking(move || {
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
        let flush_st = st.clone();
        let flush_sid = sid.clone();
        // **C04 / C-6**：直发也只领本工具的队首（同 id 不同工具并存时不得跨工具派发）。
        let flush_tool = tool.clone();
        // **R01 修复轮 2（Important 2）**：必须知道本次实际尝试的是哪一条。
        // `flush_one` 领的是该会话**队首**——若队列里已有更早的 B，本次尝试的是 B
        // 而不是刚入队的 C。把「尝试条目」带出来，下方才能把结果归属于正确的行。
        let dispatch = tokio::task::spawn_blocking(move || {
            // 守卫必须是闭包第一条语句：宿主与投递同栈，handler future 因断连被 drop
            // 也不会提前释放——detached 旧投递全程占位，新触发取不到名额即让位
            let Some(_guard) = crate::inject::queue::try_acquire_inflight(&flush_sid) else {
                // flush 循环 / detached 旧投递正在投递该会话：本条保持入队（进行中的
                // 那次已覆盖该会话队首，下一跃迁接力本条），Deferred → 下方 queued 映射
                // ——不谎报 delivered
                return crate::inject::queue::DispatchResult {
                    outcome: crate::inject::queue::FlushOutcome::Deferred,
                    attempted_item_id: None,
                    release_warning: None,
                    written_stage: None,
                };
            };
            crate::inject::queue::flush_one_detailed_scoped(
                &flush_st,
                &flush_sid,
                false,
                &flush_tool,
            )
        })
        .await
        .unwrap_or_else(|e| {
            log::error!("session-send 直发任务异常: {e}");
            crate::inject::queue::DispatchResult {
                outcome: crate::inject::queue::FlushOutcome::Failed(
                    "RAPI_INTERNAL_TASK: 内部任务异常".to_string(),
                ),
                attempted_item_id: None,
                release_warning: None,
                written_stage: None,
            }
        });
        // 本次结果是否「属于刚入队的这条」——只有如此才允许把它套在本条的回执上。
        // 否则（队首是更早的 B）本条 C 只是**正常排队**：回 queued，绝不错报 unavailable。
        let owns_result = dispatch.attempted_item_id == Some(item_id);
        let outcome = dispatch.outcome;
        // 已写入但控制台复位失败的独立警告（不影响 status 终态）。
        let release_warning = dispatch.release_warning;
        // P1-4 五态精确映射（D7/T3 增 Submitted）：Sent/Submitted/Failed/
        // Deferred/Suspended → delivered/submitted/failed/queued/queued；守卫忙
        // 让位归 Deferred，与黄态/挂起同臂——单臂收敛（原 handler 帧守卫的
        // Some/None 双臂已删，审计 queue|ok 口径不变）
        // **R01 修复轮 5（Important 2）**：三个「对本次条目」的终态臂（Sent /
        // Submitted / 通用 Failed）都必须受 `owns_result` 约束。若本次 flush 实际
        // 尝试的是更早的队首 B，那么：
        // - 把 B 的 delivered 回给 C = 谎报 C 已送达（C 其实还在排队）；
        // - 把 B 的 failed 回给 C = 诱导用户重发 C（而 C 从未被尝试）；
        // - 两种都会写以 **C 的内容** 为载体的 send 成功/失败审计，污染溯源。
        // 正确语义：C 只是正常入队 → 回 queued + 如实说明，且**不写 send 审计**
        // （action=queue 与既有「运行中留队」同口径）。
        let queued_receipt = |st: &Arc<RemoteState>, sid: &str, item_id: i64| {
            let pos = st.store.with(|c| {
                crate::database::dao::inject_queue::visible_for_session_tool_conn(c, sid, &tool)
                    .iter()
                    .position(|i| i.id == item_id)
                    .map_or(0, |p| p as i64 + 1)
            });
            json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "queued",
                    "itemId": item_id,
                    "position": pos,
                }),
            )
        };
        return match outcome {
            crate::inject::queue::FlushOutcome::Sent if !owns_result => {
                log::info!(
                    "session-send：本次尝试的是更早的队首（item={:?}），新条目 {item_id} 正常排队（该次已送达）",
                    dispatch.attempted_item_id
                );
                queued_receipt(&st, &sid, item_id)
            }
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
                // C7：成功回执附配对提示（恒在场 true/false；未命中 = false = 无提示）。
                // 只挂 delivered 臂——queued/submitted/failed 均非「成功投递」回执，
                // 字段形态保持不变（自裁决登记）。
                json_no_store(
                    StatusCode::OK,
                    serde_json::json!({
                        "status": "delivered",
                        "pairingHint": pairing_hint,
                        // 第八轮复审 Important 1：已确认送达 + 控制台复位失败 → 仍是
                        // delivered（排障警告独立字段，不改变终态、不诱导重发）。
                        "releaseWarning": release_warning.map(|code| {
                            format!("INJECT_ATTACH_RELEASE_FAILED: 已送达但终端控制台复位失败（0x{code:08X}），附加态不确定——请人工核对终端")
                        }),
                    }),
                )
            }
            // D7/T3 中性回执（验收问题 #5）：注入 Ok + 戳未中 + 屏读无滞留草稿 =
            // 消息已被 TUI 收进内部队列（已投递未确认）——不冒充 delivered（未确认
            // 落盘）也不冒充 failed（防重警示会诱导重试 = 双发）；行已 mark_sent
            // 消费退出 pending（settle 落账 result=unconfirmed），队列无残留
            crate::inject::queue::FlushOutcome::Submitted { .. } if !owns_result => {
                log::info!(
                    "session-send：本次尝试的是更早的队首（item={:?}），新条目 {item_id} 正常排队（该次已投递未确认）",
                    dispatch.attempted_item_id
                );
                queued_receipt(&st, &sid, item_id)
            }
            crate::inject::queue::FlushOutcome::Submitted {
                confirm_floor_ts,
                confirm_body,
                confirm_signature_enabled,
            } => {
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
                        "status": "submitted",
                        "confirmFloorTs": confirm_floor_ts,
                        "confirmBody": confirm_body,
                        "confirmSignatureEnabled": confirm_signature_enabled,
                        // 已写入 + 复位失败：中性 submitted 不变，故障独立警告
                        "releaseWarning": release_warning.map(|code| {
                            format!("INJECT_ATTACH_RELEASE_FAILED: 已写入但终端控制台复位失败（0x{code:08X}），附加态不确定——请人工核对终端")
                        }),
                    }),
                )
            }
            // **R01 修复轮 6（Important 2）：正文已写出但 sent_at 落账失败也必须带
            // itemId 回执。**
            //
            // 形态：`persist_sent_state` 的 `QUEUE_SENT_PERSIST_FAIL`（mark_sent 失败，
            // recovery 已尽力持久化）经 `flush_one_full` 的 settle 错误上抛成
            // `Failed(e)`（修复轮 5 的 Important 4 统一了这条上抛路径）。若落到通用
            // failed 臂，回执只有 error 文案、**没有 itemId**：前端走「可重试」路径、
            // 不轮询，而这条消息的正文其实**已经写进终端**——用户既看不到那一行，
            // 也拿不到「可能已发送，勿重发」的警示。
            //
            // 故这里回 `unavailable{itemId,position,reason:"sent_persist_failed"}`：
            // 前端 `localStateForUnavailable` 把它映射成 `unknown` 并持续轮询，
            // `/session-queue` 的 recovery 投影也会如实给出同一原因码。
            crate::inject::queue::FlushOutcome::Failed(e)
                if owns_result && e.contains(crate::inject::queue::ERR_QUEUE_SENT_PERSIST_FAIL) =>
            {
                let pos = st.store.with(|c| {
                    crate::database::dao::inject_queue::visible_for_session_tool_conn(
                        c, &sid, &tool,
                    )
                    .iter()
                    .position(|i| i.id == item_id)
                    .map_or(0, |p| p as i64 + 1)
                });
                json_no_store(
                    StatusCode::OK,
                    serde_json::json!({
                        "status": "unavailable",
                        "itemId": item_id,
                        "position": pos,
                        "reason": crate::inject::queue::HELD_REASON_SENT_PERSIST_FAILED,
                    }),
                )
            }
            // **R01 修复轮 4（Important 1）：保留写入失败也必须带 itemId 回执。**
            //
            // 形态：`Held` 落库失败（含 reserve+held 双写失败）被 settle 改判为
            // `Failed(QUEUE_HELD_PERSIST_FAIL…)`。这类失败**不是**「行已退出队列、
            // 可原样重发」——按 round 3 的处置，行仍留在库里可见（`failed` 不写），
            // 只由进程内 forced-held 阻止自动重领。
            //
            // 若按普通 failed 回执（只有 error 文案、无 itemId），前端会走「可重试」
            // 路径且不知道该拉哪一条；列表本来为空时用户就永远看不到那条可撤回/编辑
            // 的行。故这里回 unavailable + itemId + 稳定原因码，让前端走与
            // reserve_persist_failed 完全相同的处置（不 upsert pending、显示原因、
            // 主动重拉 + 轮询）。
            //
            // **R01 修复轮 5（Important 4）**：`QUEUE_FAILED_PERSIST_FAIL`（失败状态
            // 也写不进库）同属这一类——行既没变 failed、也没变 sent，仍是 reserved/
            // pending，且不会轮询。若只回 failed{error}（无 itemId），前端既不知道
            // 拉哪一条也不会轮询，行就永远不出现。同样回 unavailable + itemId。
            crate::inject::queue::FlushOutcome::Failed(e)
                if owns_result && e.contains(crate::inject::queue::ERR_QUEUE_HELD_PERSIST_FAIL) =>
            {
                let pos = st.store.with(|c| {
                    crate::database::dao::inject_queue::visible_for_session_tool_conn(
                        c, &sid, &tool,
                    )
                    .iter()
                    .position(|i| i.id == item_id)
                    .map_or(0, |p| p as i64 + 1)
                });
                json_no_store(
                    StatusCode::OK,
                    serde_json::json!({
                        "status": "unavailable",
                        "itemId": item_id,
                        "position": pos,
                        "reason": crate::inject::queue::HELD_REASON_HELD_PERSIST_FAILED,
                    }),
                )
            }
            crate::inject::queue::FlushOutcome::Failed(e)
                if owns_result
                    && e.contains(crate::inject::queue::ERR_QUEUE_FAILED_PERSIST_FAIL) =>
            {
                let pos = st.store.with(|c| {
                    crate::database::dao::inject_queue::visible_for_session_tool_conn(
                        c, &sid, &tool,
                    )
                    .iter()
                    .position(|i| i.id == item_id)
                    .map_or(0, |p| p as i64 + 1)
                });
                json_no_store(
                    StatusCode::OK,
                    serde_json::json!({
                        "status": "unavailable",
                        "itemId": item_id,
                        "position": pos,
                        "reason": crate::inject::queue::REASON_FAILED_PERSIST_FAILED,
                    }),
                )
            }
            // 通用失败但不是本次条目（队首是更早的 B）：C 仍正常排队。
            // **不得**把 B 的失败套给 C（那会诱导用户重发一条从未被尝试的消息），
            // 也不得以 C 的内容写 send failed 审计。
            crate::inject::queue::FlushOutcome::Failed(e) if !owns_result => {
                log::info!(
                    "session-send：本次尝试的是更早的队首（item={:?}），新条目 {item_id} 正常排队；该次失败原因={e}",
                    dispatch.attempted_item_id
                );
                queued_receipt(&st, &sid, item_id)
            }
            // 注入/确认失败（行已 mark_failed，队列无残留——回执可重试，W1/W4）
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
                    serde_json::json!({ "status": "failed", "error": e }),
                )
            }
            // **R02 修复轮次 1：正文已写入但接力屏障提交失败** → 必须回带 itemId 的
            // `unavailable{barrier_persist_failed}`（前端映射 unknown 并持续轮询）。
            // 落到通用 failed 臂会让前端提示「可重试」并停止轮询，而正文其实已经在
            // 终端里；行也仍然保留占位（重启后阻塞后继）。
            crate::inject::queue::FlushOutcome::HeldReserved(reason) if owns_result => {
                let pos = st.store.with(|c| {
                    crate::database::dao::inject_queue::visible_for_session_tool_conn(
                        c, &sid, &tool,
                    )
                    .iter()
                    .position(|i| i.id == item_id)
                    .map_or(0, |p| p as i64 + 1)
                });
                json_no_store(
                    StatusCode::OK,
                    serde_json::json!({
                        "status": "unavailable",
                        "itemId": item_id,
                        "position": pos,
                        "reason": reason,
                    }),
                )
            }
            // 不是本次条目（队首是更早的 B）：新条目 C 正常排队
            crate::inject::queue::FlushOutcome::HeldReserved(reason) => {
                log::info!(
                    "session-send：本次尝试的是更早的队首（item={:?}），新条目 {item_id} 正常排队；队首屏障提交失败={reason}",
                    dispatch.attempted_item_id
                );
                queued_receipt(&st, &sid, item_id)
            }
            // **R01 修复轮 1（Important 2）：Held 不再并入 queued**。
            // Held 的语义是「本次未发送、行已被服务端保留」——把正文确定没写进去
            // （reserve_persist_failed / 各种 stop 证据不足）回成 queued，前端会乐观
            // 造一条 pending 行，显示「待发送」并可被自动/手动重试，与后端实际状态
            // （held）不符，也掩盖了写入失败。回 `unavailable` + 稳定原因码，前端按
            // 码映射状态、不置 pending、不提示普通重试。
            //
            // **R01 修复轮 2（Important 2）**：只有本次确实尝试了刚入队的这一条，
            // 才允许回 unavailable。若队首是更早的 B（本次实际尝试 B），C 自己只是
            // 正常排队——必须回 queued，否则前端会把 C 标成「不可用/待人工处理」。
            crate::inject::queue::FlushOutcome::Held(reason) if owns_result => {
                let pos = st.store.with(|c| {
                    crate::database::dao::inject_queue::visible_for_session_tool_conn(
                        c, &sid, &tool,
                    )
                    .iter()
                    .position(|i| i.id == item_id)
                    .map_or(0, |p| p as i64 + 1)
                });
                json_no_store(
                    StatusCode::OK,
                    serde_json::json!({
                        "status": "unavailable",
                        "itemId": item_id,
                        "position": pos,
                        "reason": reason,
                    }),
                )
            }
            // Held 但**不是**本次入队的条目被保留（队首是 B）：C 仍在队尾正常排队。
            // 这条必须走 queued 臂（不写 send 审计，与 Deferred 同口径）。
            crate::inject::queue::FlushOutcome::Held(reason) => {
                log::info!(
                    "session-send：本次尝试的是更早的队首（item={:?}），新条目 {item_id} 正常排队；队首保留原因={reason}",
                    dispatch.attempted_item_id
                );
                let pos = st.store.with(|c| {
                    crate::database::dao::inject_queue::visible_for_session_tool_conn(
                        c, &sid, &tool,
                    )
                    .iter()
                    .position(|i| i.id == item_id)
                    .map_or(0, |p| p as i64 + 1)
                });
                json_no_store(
                    StatusCode::OK,
                    serde_json::json!({
                        "status": "queued",
                        "itemId": item_id,
                        "position": pos,
                    }),
                )
            }
            // Deferred/Suspended（含守卫忙让位 / R01 CAS 输家）：行保持「未消费」语义
            // 等会话回来/下个跃迁，回 queued + 实时位次。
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
                // position = 该条目在 pending 队列中的位次（第 1 位 = 1，评审 Minor 5
                // ——len() 会把队首误报为 1 条以后）；并发消费致条目已不在 pending →
                // 0（**前端 Task 8 须容忍 0**：语义为「已不在队列，由投递循环接力」）
                let pos = st.store.with(|c| {
                    crate::database::dao::inject_queue::visible_for_session_tool_conn(
                        c, &sid, &tool,
                    )
                    .iter()
                    .position(|i| i.id == item_id)
                    .map_or(0, |p| p as i64 + 1)
                });
                json_no_store(
                    StatusCode::OK,
                    serde_json::json!({
                        "status": "queued",
                        "itemId": item_id,
                        "position": pos,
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
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(sid) = params
        .get("session_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return bad_request();
    };
    let probe_st = st.clone();
    let session =
        match tokio::task::spawn_blocking(move || find_session_sync(&probe_st, &sid)).await {
            Ok(v) => v,
            Err(e) => {
                log::error!("session-send-info 会话扫描任务异常: {e}");
                return json_no_store(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({ "error": "internal" }),
                );
            }
        };
    let Some(session) = session else {
        return json_no_store(
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": "no_session" }),
        );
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
    let body = if let Some(_kind) = headless_only {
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
    json_no_store(StatusCode::OK, body)
}

/// GET /m/api/v1/session-queue?session_id=（W4 排队视图）：该会话全部待发消息
/// FIFO（position = 1 起的队位；content 已是入队时 compose 完成的最终注入文本）。
/// 轻量 SQLite 查询（pending_for_session），无需 spawn_blocking（host handler 同口径）。
///
/// **行状态四态（`state` 字段）**：
/// - `pending`：可自动派发；
/// - `held`：F03 硬门保留（正文未写入，用户可显式重试/撤回/编辑）；
/// - `reserved`：R01 派发占位中（正文写入前的持久占位；自动路径不得领取，普通
///   jump 让位——它意味着另一次派发正在进行，或上次派发在落账前崩溃）；
/// - `unknown`：R01 恢复态（正文可能已写入但状态落账失败，如
///   `recovery_reason=sent_persist_failed`）。**必须人工核对终端**，普通 jump 仍被
///   挡住，只允许撤回/编辑后新建。
///
/// 四个状态都带 `reason` 供前端映射文案；`reserved` 由后端合成原因码
/// `dispatch_reserved`（DB 只存时间戳，没有 reason 列——不加列表示"原因"是因为
/// 语义唯一，不猜）。
pub async fn guarded_session_queue(
    State(st): State<Arc<RemoteState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let expected = params
        .get("expected_host_id")
        .map(String::as_str)
        .unwrap_or("");
    if expected.is_empty() || host_id_from_payload(&(st.host_source)()).as_str() != Some(expected) {
        return StatusCode::CONFLICT.into_response();
    }
    let sid = params.get("session_id").map(String::as_str).unwrap_or("");
    let agent = params.get("agent_type").map(String::as_str).unwrap_or("");
    if sid.is_empty() || agent.is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }
    // **C04 / C-6**：工具必须参与匹配——同 id 不同工具的会话不得共享队列。
    match find_session_by_tool_sync(
        (st.session_source)().sessions,
        sid,
        &[agent.trim().to_lowercase()],
    ) {
        ToolScopedSession::Found(_) => {}
        _ => return StatusCode::NOT_FOUND.into_response(),
    }
    session_queue(State(st), Query(params)).await
}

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
    // **C04 / C-6**：队列是会话级共享但**行带工具**——跨工具同 id 时按裸 session_id
    // 查询会混列（另一工具的待发行出现在本页、位次把别人的行也算进来）。列表必须
    // 按 (session_id, agent_type) 取；旧客户端不带 agent_type → fail-closed，不回退
    // 到混列视图。
    let tools = normalize_tool_param(params.get("agent_type"));
    if tools.is_empty() {
        return tool_required_response();
    }
    let tool = tools[0].clone();
    let items = st.store.with(|c| {
        crate::database::dao::inject_queue::visible_for_session_tool_conn(c, &sid, &tool)
    });
    let views: Vec<serde_json::Value> = items
        .iter()
        .enumerate()
        .map(|(i, it)| {
            // F03 repair round 3/4/5：held 行持久可见，带 state + reason。
            // **sent_persist_failed 优先于任何 DB 旧 held_reason**——显式重试写入正文
            // 成功但 mark_sent 失败时，DB 仍留着旧的 stop_unconfirmed 等值；若不覆盖，
            // 前端会误显示旧原因并允许再次发送。其余情况 DB held_reason 优先，落库
            // 失败时用进程内强制 held 集的 reason（held_persist_failed）。
            //
            // R01：recovery 列（磁盘）优先级最高——它是跨重启的「可能已发送」证据；
            // 进程内 forced-held 只在 recovery 也写不进去时存在（等价语义，兜底显示）。
            let forced_reason = crate::inject::queue::forced_held_reason(&st, it.id);
            let recovery = it.recovery_reason.clone();
            let forced_is_sent_failed = forced_reason.as_deref()
                == Some(crate::inject::queue::HELD_REASON_SENT_PERSIST_FAILED);
            // **优先级（R01 修复轮 1，Important 3）：unknown > reserved > held > pending**。
            // 为什么 reserved 必须压过 held：一次显式重试会先认领占位（reserved 非空），
            // 而该行往往还带着上一轮的 held_reason（如 stop_unconfirmed）。若 held 优先，
            // 前端会显示「可显式重试的保留行」并允许再点一次立即发送 —— 但此时正文
            // 可能正在写入（占位持有者是本次派发或另一次派发），再点就是双投。
            // recovery 最高：正文可能已写入，任何「可以再发」的暗示都必须是错的。
            let (state, reason) = if let Some(reason) = recovery {
                ("unknown", Some(reason))
            } else if forced_is_sent_failed {
                (
                    "unknown",
                    Some(crate::inject::queue::HELD_REASON_SENT_PERSIST_FAILED.to_string()),
                )
            } else if it.dispatch_reserved_at.is_some() {
                (
                    "reserved",
                    Some(crate::inject::queue::RESERVED_REASON_DISPATCH_RESERVED.to_string()),
                )
            } else if let Some(reason) = it.held_reason.clone().or(forced_reason) {
                ("held", Some(reason))
            } else {
                ("pending", None)
            };
            let mut v = serde_json::json!({
                "id": it.id,
                "content": it.content,
                "enqueuedAt": it.enqueued_at,
                "position": i + 1,
                "state": state,
            });
            if let Some(reason) = reason {
                v["reason"] = serde_json::Value::String(reason);
            }
            v
        })
        .collect();
    json_no_store(
        StatusCode::OK,
        serde_json::json!({ "items": views, "hostId": host_id_from_payload(&(st.host_source)()) }),
    )
}

/// POST /m/api/v1/session-queue/jump（裁决 12 插队）：按 itemId 点名该会话**仍在
/// 队列**中的条目（可见 = pending 或 held；可非队首）即刻投递——flush_given 内核，
/// settle 落账审计 action=jump。
/// - 缺参 → 400；无此可见项 → 404 not_found；
/// - **F03 显式重试**：held 保持到 mark_sent 认领；`sent_persist_failed`（正文
///   可能已发送但落账失败）普通 jump 直接 200 unavailable 且零正文，只允许
///   编辑/撤回或人工核对后新建；
/// - **R01 reserved 行**：`dispatch_reserved_at` 非空 = 另一次派发正在进行或上次
///   派发在落账前崩溃。普通 jump 让位：**不占位、不写正文**，回 `unavailable` +
///   `dispatch_reserved`（用户可撤回/编辑；自动路径本来就不看它）。注意这不是
///   「可以再发一次」——那正是重复注入的来源；
/// - **interruptConfirmed**（F03 repair③）：运行中 claude Esc 前置路径必须为 true，
///   否则 200 unavailable{reason:"interrupt_not_confirmed"} 且零按键；
/// - 五态精确映射（P1-4 + D7/T3 + F03）：Sent → 200 delivered；Failed(e) → 200
///   failed{error}；Submitted → 200 submitted（防御臂）；Held(reason) → 200
///   unavailable{itemId,position,reason}（正文未注入、行 held）；Deferred | Suspended
///   → 200 queued + itemId/position（行保持 held/pending 等会话回来/下个跃迁）；
/// - in-flight 守卫忙 → 200 queued{itemId,position}（**回执契约变化，F1 裁决**：旧忙时
///   回 failed「该会话投递进行中」逼客户端重试，现改 queued——条目保持队列语义，
///   让位给进行中的那次投递）。守卫取在 spawn_blocking 闭包内（fff9c29 flush 循环
///   事件臂同款，F1 断连双投修复）。
pub async fn session_queue_jump(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Json(req): Json<QueueItemReq>,
) -> Response {
    let sid = req.session_id.trim().to_string();
    if sid.is_empty() || req.item_id.is_none_or(|id| id <= 0) {
        return bad_request();
    }
    // **C04 / R05**：同上——缺字段/空串同样 fail-closed（不默认授予旧客户端例外）。
    if let Some(response) = confirmed_host_guard(&st, &req.expected_host_id) {
        return response;
    }
    // **C04 / C-6**：点名投递同样必须带工具身份——否则同 id 不同工具的队列行可被
    // 点中，正文会写进另一个工具的会话。缺 = 400 `tool_required`。
    let tools = normalize_tool_param(Some(&req.agent_type));
    if tools.is_empty() {
        return tool_required_response();
    }
    let tool = tools[0].clone();
    let item_id = req.item_id.unwrap_or(0);
    if device_identity(&st, &headers).is_none() {
        return forbidden_defense();
    }
    // 前查归属（借 retract 语义）+ 取整行（点名投递需要 item 字段），无可见项 → 404。
    // F03 repair⑤：visible 含 held——用户显式重试都要能点到保留行（随后清 held）。
    // **C04 / C-6**：单行归属按 (session_id, agent_type, item_id) 复合键核验——行属于
    // 别的工具时按 not_found 处理，绝不把它的正文投进本工具会话。
    let target = st.store.with(|c| {
        crate::database::dao::inject_queue::visible_item_scoped_conn(c, &sid, &tool, item_id)
    });
    let Some(item) = target else {
        return json_no_store(
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": "not_found" }),
        );
    };
    let interrupt_confirmed = req.interrupt_confirmed;
    let flush_st = st.clone();
    let flush_sid = sid.clone();
    let outcome = match tokio::task::spawn_blocking(move || {
        // 守卫必须是闭包第一条语句（fff9c29 flush 循环事件臂同款，F1 断连双投修复）：
        // 宿主与投递同栈，handler 断连（弱网/隧道掐断慢投递）不再提前释放守卫——
        // detached 旧投递全程占位，新触发取不到名额即让位
        let Some(_guard) = crate::inject::queue::try_acquire_inflight(&flush_sid) else {
            // 该会话已有投递进行中（与直发/flush 循环共用守卫）——让位：条目保持
            // held/pending 语义即排队，回执 queued（**裁决变化**：旧忙时回 failed
            // 「投递进行中」提示重试；移动端 handleJump 对非 delivered 走
            // reconcileQueued 对账，queued 直认恢复排队视图，无 failed 交互依赖）
            return crate::inject::queue::DispatchResult {
                outcome: crate::inject::queue::FlushOutcome::Deferred,
                attempted_item_id: None,
                release_warning: None,
                written_stage: None,
            };
        };
        // 守卫下再校验可见归属（守卫入闭包的伴随义务）：上方前查已不在守卫下，
        // 间隙内 flush 循环可能已投递本条并释放守卫——不复查会对已 sent 条目再注入
        // （双投）。复查+清 held+投递已抽为 flush_given_if_visible_confirmed 可测内核：
        // 复查 SQL 短临界区、注入在锁外；已被消费 → Deferred（queued/position=0，
        // 语义「已不在队列，由投递循环接力」，前端须容忍 0）
        crate::inject::queue::flush_given_if_visible_confirmed_detailed(
            &flush_st,
            &item,
            true,
            interrupt_confirmed,
        )
    })
    .await
    {
        Ok(v) => v,
        Err(e) => {
            log::error!("session-queue/jump 任务异常: {e}");
            crate::inject::queue::DispatchResult {
                outcome: crate::inject::queue::FlushOutcome::Failed(
                    "RAPI_INTERNAL_TASK: 内部任务异常".to_string(),
                ),
                attempted_item_id: None,
                release_warning: None,
                written_stage: None,
            }
        }
    };
    let release_warning = outcome.release_warning;
    let written_stage = outcome.written_stage;
    match outcome.outcome {
        crate::inject::queue::FlushOutcome::Sent => {
            json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "delivered",
                    // 独立警告：已送达 + 复位失败，终态仍 delivered（不可重发提示）
                    "releaseWarning": release_warning.map(|code| {
                        format!("INJECT_ATTACH_RELEASE_FAILED: 已送达但终端控制台复位失败（0x{code:08X}），附加态不确定——请人工核对终端")
                    }),
                }),
            )
        }
        // D7/T3：Submitted 仅直发确认分诊产出（插队以占用排空定论，本臂实际不可达，
        // 为穷尽性保留）——防御性回中性 submitted，不冒充 delivered 也不冒充 failed
        crate::inject::queue::FlushOutcome::Submitted {
            confirm_floor_ts,
            confirm_body,
            confirm_signature_enabled,
        } => json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "status": "submitted",
                "confirmFloorTs": confirm_floor_ts,
                "confirmBody": confirm_body,
                "confirmSignatureEnabled": confirm_signature_enabled,
                // kimi 运行中插队确实走此臂：已写入但未确认，复位故障独立透出
                "writtenStage": written_stage.map(|s| s.wire()),
                "releaseWarning": release_warning.map(|code| {
                    format!("INJECT_ATTACH_RELEASE_FAILED: 已写入但尚未确认送达，且终端控制台复位失败（0x{code:08X}）——请人工核对终端（请勿重复发送）")
                }),
            }),
        ),
        // **F03 硬门：未证实原回合已停止 → 200 unavailable**（非消费、非失败）：
        // 运行中无 steer / 无停止判据 / 未确认打断 / Esc 失败 / 等停超时 / 停后
        // 快照不健康 / 目标变化 —— 正文**未注入**，settle 已把行置 held。回执必须
        // 让前端区分「不可用/未执行」与「失败可重试」：`unavailable` + 稳定原因码 +
        // 实时位次，前端保留队列行、显示原因、不自动重试（旧 delivered/queued/
        // submitted/failed 保持兼容）
        crate::inject::queue::FlushOutcome::Held(reason) => {
            let pos = st.store.with(|c| {
                crate::database::dao::inject_queue::visible_for_session_tool_conn(c, &sid, &tool)
                    .iter()
                    .position(|i| i.id == item_id)
                    .map_or(0, |p| p as i64 + 1)
            });
            json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "unavailable",
                    "itemId": item_id,
                    "position": pos,
                    "reason": reason,
                }),
            )
        }
        // **R02 修复轮次 1：正文已写入但接力屏障提交失败** → `unavailable`
        // `{barrier_persist_failed}`（前端映射 unknown、持续轮询；行保留占位，
        // 重启后仍阻塞后继）。
        crate::inject::queue::FlushOutcome::HeldReserved(reason) => {
            let pos = st.store.with(|c| {
                crate::database::dao::inject_queue::visible_for_session_tool_conn(c, &sid, &tool)
                    .iter()
                    .position(|i| i.id == item_id)
                    .map_or(0, |p| p as i64 + 1)
            });
            json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "unavailable",
                    "itemId": item_id,
                    "position": pos,
                    "reason": reason,
                }),
            )
        }
        // **R02：落账类失败的三个稳定码必须回带 itemId 的 unavailable**（与
        // `/session-send` 同口径）。
        //
        // 缺陷形态：`settle` 的写失败经 `flush_given_with` 上抛成 `Failed(e)`，
        // 端点原样落到通用 failed 臂（无 itemId、前端提示可重试且不轮询）。三种
        // 形态各自语义：
        // - `QUEUE_SENT_PERSIST_FAIL`：正文**已经写进终端**，sent_at 落账失败
        //   （recovery 已尽力持久化）——用户必须看到那一行，且拿到「可能已发送，
        //   勿重发」的警示；
        // - `QUEUE_HELD_PERSIST_FAIL`：保留状态写不进库，行仍可见（只由进程内
        //   forced-held 阻止自动重领）——用户需要撤回/编辑入口；
        // - `QUEUE_FAILED_PERSIST_FAIL`：连失败状态都写不进库，行仍是 reserved/
        //   pending——用户同样需要撤回/编辑入口。
        // 三者都回 `unavailable{itemId,position,reason}`（reason 码见常量），前端
        // 按码映射状态并持续轮询。
        crate::inject::queue::FlushOutcome::Failed(e)
            if e.contains(crate::inject::queue::ERR_QUEUE_SENT_PERSIST_FAIL)
                || e.contains(crate::inject::queue::ERR_QUEUE_HELD_PERSIST_FAIL)
                || e.contains(crate::inject::queue::ERR_QUEUE_FAILED_PERSIST_FAIL) =>
        {
            let reason = if e.contains(crate::inject::queue::ERR_QUEUE_SENT_PERSIST_FAIL) {
                crate::inject::queue::HELD_REASON_SENT_PERSIST_FAILED
            } else if e.contains(crate::inject::queue::ERR_QUEUE_HELD_PERSIST_FAIL) {
                crate::inject::queue::HELD_REASON_HELD_PERSIST_FAILED
            } else {
                crate::inject::queue::REASON_FAILED_PERSIST_FAILED
            };
            let pos = st.store.with(|c| {
                crate::database::dao::inject_queue::visible_for_session_tool_conn(c, &sid, &tool)
                    .iter()
                    .position(|i| i.id == item_id)
                    .map_or(0, |p| p as i64 + 1)
            });
            json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "unavailable",
                    "itemId": item_id,
                    "position": pos,
                    "reason": reason,
                }),
            )
        }
        // 第十轮复审 Important 3：失败也带结构化阶段与独立警告（错误文案可能
        // 被 i18n 整句本地化，阶段事实必须独立于文案）。
        crate::inject::queue::FlushOutcome::Failed(e) => {
            let mut body = serde_json::json!({
                "status": "failed",
                "error": e,
                "writtenStage": written_stage.map(|s| s.wire()),
            });
            if let Some(code) = release_warning {
                body["releaseWarning"] = serde_json::json!(format!(
                    "INJECT_ATTACH_RELEASE_FAILED: 终端控制台复位失败（0x{code:08X}），附加态不确定——请人工核对终端"
                ));
            }
            json_no_store(StatusCode::OK, body)
        }
        // Deferred/Suspended（含守卫忙让位/已被他方消费）：行保持 pending 或已退出，
        // 语义即排队——回查 pending 取该条目实时位次回执
        crate::inject::queue::FlushOutcome::Deferred
        | crate::inject::queue::FlushOutcome::Suspended => {
            // position = 条目位次（第 1 位 = 1，评审 Minor 5）；并发消费致条目已不在
            // pending → 0（**前端 Task 8 须容忍 0**：语义为「已不在队列，由投递循环接力」）
            let pos = st.store.with(|c| {
                crate::database::dao::inject_queue::visible_for_session_tool_conn(c, &sid, &tool)
                    .iter()
                    .position(|i| i.id == item_id)
                    .map_or(0, |p| p as i64 + 1)
            });
            json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": "queued",
                    "itemId": item_id,
                    "position": pos,
                }),
            )
        }
    }
}

/// POST /m/api/v1/session-queue/retract（W4 撤回）：前查该会话**仍在队列**中的
/// 目标条目（visible 含 held——保留行必须可撤回/编辑）→ DAO retract_conn（内部再按
/// (session_id, id) 二次校验，防竞态误删）→ 审计 action=retract → 200 {ok:true}；
/// 无此可见项 → 404 not_found。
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
    // **C04 / R05**：撤回同样是会被旧页面带过换机点的写动作；缺字段/不匹配
    // 一律 fail-closed（零副作用），不让 A 的旧行号删掉 B 的队列项。
    if let Some(response) = confirmed_host_guard(&st, &req.expected_host_id) {
        return response;
    }
    // **C04 / C-6**：撤回必须带工具身份——同 id 不同工具的行号不得互删。
    let tools = normalize_tool_param(Some(&req.agent_type));
    if tools.is_empty() {
        return tool_required_response();
    }
    let tool = tools[0].clone();
    let item_id = req.item_id.unwrap_or(0);
    let Some((device_id, device_name)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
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
    // 前查：拿条目供审计（agent_type / 已 compose 的 content），同时完成归属校验。
    // **C04 / C-6**：归属按 (session_id, agent_type, item_id) 复合键——行属于别的
    // 工具时与「不存在」同口径（404），绝不删别人的队列项。
    let target = st.store.with(|c| {
        crate::database::dao::inject_queue::visible_item_scoped_conn(c, &sid, &tool, item_id)
    });
    let Some(item) = target else {
        return json_no_store(
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": "not_found" }),
        );
    };
    // **R02（修复轮次 1）：撤回 = 删队列行 + 删屏障，同一事务**。被屏障保护的行被
    // 用户撤回后屏障失去对象（那条回合永远不会起跑），分成两次写会留下「行没了但
    // 屏障还在」的崩溃窗口 = 该会话自动接力永久停滞。只删 item_id 匹配的屏障行。
    let removed = st.store.with(|c| {
        crate::database::dao::inject_relay_barrier::retract_with_barrier_conn(c, &sid, item_id)
    });
    let removed = match removed {
        Ok(removed) => removed,
        Err(e) => {
            log::error!("R02 撤回：删除队列行与屏障的事务失败（会话 {sid} item={item_id}）：{e}");
            // 事务已回滚：行仍在，按存储故障回 failed（可重试）
            return failed_body(format!("RAPI_RETRACT_FAIL: 撤回写入失败：{e}"));
        }
    };
    if !removed {
        // 前查后竞态被他人删走：按 404 语义（DAO 二次校验未命中）
        return json_no_store(
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": "not_found" }),
        );
    }
    // F03 repair round 3：显式撤回/编辑可清进程内强制 held（双写失败兜底）
    crate::inject::queue::clear_forced_held_item(&st, item_id);
    // R02 修复轮次 4：内存闸门已删除（DB 屏障是唯一权威）。撤回在同一事务里删掉了
    // 行与屏障，下一次自动 claim 读到的就是「无屏障行」→ 直接允许（首条终态例外），
    // 不需要任何进程内清理动作。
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

/// 移动端附件上传（query 传 session_id + 文件名；body = 原始字节）。
/// 错误契约（与既有端点同族）：400 参数空；403 防御；404 {"error":"no_session"|"no_cwd"}
/// （no_cwd 与 resume 同源口径）；413 {"error":"too_large"}；200 {path,size}。
/// 安全边界：cwd 由服务端解析（客户端零路径输入），文件名服务端消毒——杜绝任意写。
///
/// **C04 / C-1**：上传是**跨宿主写**（落盘到会话 cwd）——必须冻结并核对宿主身份与
/// 目标工具：`expected_host_id` 缺失/不匹配 → 409 `host_changed`；`agent_type` 缺失
/// → 400 `tool_required`；同 id 属于别的工具 → 409 `tool_mismatch`。任一失败都在
/// 任何落盘之前，旧客户端无法靠「只发 session_id」把文件写进别人的项目目录。
pub async fn session_attachment(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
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
    // ①.5 **C04 / C-1**：上传也是确认类写请求——主机门必须先于任何落盘。
    let expected_host_id = params
        .get("expected_host_id")
        .map(String::as_str)
        .unwrap_or("");
    if let Some(response) = confirmed_host_guard(&st, expected_host_id) {
        return response;
    }
    // ①.6 **C04 / C-1**：目标工具必填（同 id 不同工具的目录解析不得混用）。
    let tools = normalize_tool_param(params.get("agent_type"));
    if tools.is_empty() {
        return tool_required_response();
    }
    // ② 容量上限（结构化 413；Content-Length 预检可测，DefaultBodyLimit 为硬兜底）
    if body.len() > crate::remote::attachments::MAX_ATTACHMENT_BYTES {
        return json_no_store(
            StatusCode::PAYLOAD_TOO_LARGE,
            serde_json::json!({ "error": "too_large" }),
        );
    }
    // ③ 设备身份（防御 403 + 花名）
    let Some((device_id, device_name)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    // ④ 会话查找（spawn_blocking：扫描是重活）——cwd 服务端解析的唯一来源。
    // **C04 / C-1**：按 (session_id, agent_type) 复合键选取——同 id 的另一个工具的
    // 会话不得被选中（否则文件落进别人的项目目录）。
    let probe_st = st.clone();
    let probe_sid = sid.clone();
    let probe_tools = tools.clone();
    let session = match tokio::task::spawn_blocking(move || {
        find_session_by_tool_sync(
            probe_st.fresh_session_source().sessions,
            &probe_sid,
            &probe_tools,
        )
    })
    .await
    {
        Ok(ToolScopedSession::Found(s)) => *s,
        Ok(ToolScopedSession::ToolMismatch) => return tool_mismatch_response(),
        Ok(ToolScopedSession::Missing) => {
            return json_no_store(
                StatusCode::NOT_FOUND,
                serde_json::json!({ "error": "no_session" }),
            );
        }
        Ok(ToolScopedSession::ToolMissing) => return tool_required_response(),
        Err(e) => {
            log::error!("session-attachment 会话扫描任务异常: {e}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
    };
    let cwd = session.project_path.trim().to_string();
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
    let write_cwd = cwd.clone();
    let write_sid = sid.clone();
    let write_name = raw_name.clone();
    let write_body = body;
    let size = write_body.len();
    let written = tokio::task::spawn_blocking(move || {
        crate::remote::attachments::write_attachment(
            std::path::Path::new(&write_cwd),
            &write_sid,
            &write_name,
            &write_body,
        )
    })
    .await;
    let path = match written {
        Ok(Ok(p)) => p,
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
    endpoint_audit(
        &st,
        &device_id,
        &device_name,
        &tool,
        &sid,
        &raw_name,
        "attachment",
        "ok",
    );
    // 数据管理索引（C5）：追加一条（服务端写入；home 不可得则跳过——索引只服务
    // 桌面管理面，丢失不影响附件本身）。测试态 home_source=None 自动跳过
    if let Some(home) = (st.home_source)() {
        crate::remote::attachments::append_index_entry(
            std::path::Path::new(&home),
            &crate::remote::attachments::AttachmentIndexEntry {
                project: cwd,
                session: sid,
                tool,
                name: crate::remote::attachments::sanitize_file_name(&raw_name),
                path: path.to_string_lossy().into_owned(),
                size: size as u64,
                ts: (st.now_source)(),
            },
        );
    }
    json_no_store(
        StatusCode::OK,
        serde_json::json!({
            "path": path.to_string_lossy(),
            "size": size,
        }),
    )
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
    /// 屏面身份用于将点击绑定到 GET 时展示的审批上下文。
    dialog_token: Option<String>,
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

#[cfg(target_os = "macos")]
fn approval_plan_binding_family(tool: &str) -> bool {
    matches!(tool, "claude" | "codex" | "kimi")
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
#[cfg(any(test, target_os = "macos"))]
fn macos_approval_title(line: &str) -> bool {
    let text = line.to_lowercase();
    [
        "claude has written up a plan",
        "would you like to proceed",
        "do you want to proceed",
        "do you want to create",
        "would you like to run the following",
        "would you like to make the following",
        "ready to build with this plan",
        "implement this plan?",
    ]
    .iter()
    .any(|anchor| text.contains(anchor))
}

#[cfg(any(test, target_os = "macos"))]
fn macos_approval_confirmation(line: &str) -> bool {
    let text = line.to_lowercase();
    text.contains("enter to confirm")
        || text.contains("esc to cancel")
        || text.contains("enter to select")
        || text.contains("shift+tab to approve with this feedback")
}

#[cfg(any(test, target_os = "macos"))]
fn macos_input_prompt(line: &str) -> bool {
    let line = line.trim();
    matches!(line, ">" | "❯" | "›") || line.starts_with("› Ask Codex")
}

#[cfg(any(test, target_os = "macos"))]
fn macos_has_active_approval(lines: &[String]) -> bool {
    if macos_kimi_empty_composer(lines) {
        let footer = lines
            .iter()
            .rposition(|line| line.to_lowercase().contains("thinking"));
        let last_approval = lines.iter().rposition(|line| {
            macos_approval_confirmation(line)
                || (line.contains('↵') && line.to_lowercase().contains("confirm"))
        });
        if footer.is_some_and(|footer| last_approval.is_none_or(|last| last < footer)) {
            return false;
        }
    }
    let after_prompt = lines
        .iter()
        .rposition(|line| macos_input_prompt(line))
        .map_or(0, |i| i + 1);
    let tail = &lines[after_prompt..];
    macos_approval_dialog_options(lines).is_some()
        || tail.iter().any(|line| macos_approval_confirmation(line))
        || tail
            .iter()
            .rposition(|line| macos_approval_title(line))
            .is_some_and(|title| {
                crate::inject::dialog::parse_dialog_options(&tail[title + 1..]).is_some()
            })
}

#[cfg(any(test, target_os = "macos"))]
fn macos_approval_dialog_options(
    lines: &[String],
) -> Option<Vec<crate::inject::dialog::DialogOption>> {
    let after_prompt = lines
        .iter()
        .rposition(|line| macos_input_prompt(line))
        .map_or(0, |i| i + 1);
    let active = &lines[after_prompt..];
    // Kimi 2.9：命令说明位于选项前，菜单以横线和确认提示限定活动区。
    if let Some(confirmation) = active.iter().rposition(|line| {
        let text = line.to_lowercase();
        text.contains('↵') && text.contains("confirm") && text.contains("select")
    }) {
        let divider = |line: &String| {
            let text = line.trim();
            text.chars().filter(|c| *c == '─').count() >= 4
                && text.chars().all(|c| matches!(c, '─' | ' '))
        };
        let top = active[..confirmation].iter().rposition(divider)?;
        let bottom = active[confirmation + 1..].iter().position(divider)? + confirmation + 1;
        if active[bottom + 1..].iter().any(|line| {
            let text = line.trim().to_lowercase();
            !text.is_empty() && !text.starts_with("context:") && !text.contains("thinking")
        }) {
            return None;
        }
        let menu = &active[top + 1..confirmation];
        if !menu
            .iter()
            .any(|line| line.to_lowercase().contains("run this command?"))
        {
            return None;
        }
        let first = menu
            .iter()
            .position(|line| crate::inject::dialog::parse_option_line(line).is_some())?;
        let last = menu
            .iter()
            .rposition(|line| crate::inject::dialog::parse_option_line(line).is_some())?;
        let options = crate::inject::dialog::parse_dialog_options(&menu[first..=last])?;
        return (options.iter().filter(|option| option.highlighted).count() == 1)
            .then_some(options);
    }
    let confirmation = active
        .iter()
        .rposition(|line| macos_approval_confirmation(line))?;
    let title = active[..confirmation]
        .iter()
        .rposition(|line| macos_approval_title(line))?;
    // 屏面底部的活动框才具备写资格；其后仅容许空白及工具自己的操作提示。
    if active[confirmation + 1..].iter().any(|line| {
        let text = line.trim().to_lowercase();
        !text.is_empty()
            && !text.starts_with("ctrl+g")
            && !text.starts_with("context:")
            && !text.chars().all(|c| matches!(c, '─' | '╌' | ' '))
    }) {
        return None;
    }
    let block = &active[title + 1..confirmation];
    let first_option = block
        .iter()
        .position(|line| crate::inject::dialog::parse_option_line(line).is_some())?;
    let boundary_only = |line: &String| {
        let text = line.trim();
        text.is_empty() || text.chars().all(|c| matches!(c, '-' | '─' | '╌' | ' '))
    };
    if !block[..first_option].iter().all(boundary_only) {
        return None;
    }
    let ordinary_claude = active[title]
        .trim()
        .eq_ignore_ascii_case("Do you want to proceed?");
    if ordinary_claude
        && !crate::inject::dialog::parse_option_line(&block[first_option])
            .is_some_and(|(number, label, _)| number == 1 && label.trim() == "Yes")
    {
        return None;
    }
    let mut rows: Vec<String> = Vec::new();
    let mut continuation_column = None;
    let mut count = 0;
    let option_lines = &block[first_option..];
    for (index, line) in option_lines.iter().enumerate() {
        if let Some((number, label, _)) = crate::inject::dialog::parse_option_line(line) {
            count += 1;
            if number as usize != count || count > crate::inject::dialog::MAX_DIALOG_OPTIONS {
                return None;
            }
            let label_start = line.trim_end().len() - label.trim_start().len();
            continuation_column = (ordinary_claude
                && number == 2
                && label.trim().starts_with("Yes, and always allow access to ")
                && label.trim().ends_with(" from this"))
            .then(|| line[..label_start].chars().count());
            rows.push(line.clone());
        } else if boundary_only(line) {
            continuation_column = None;
            rows.push(String::new());
        } else {
            let column = continuation_column.take()?;
            let indent = line.chars().take_while(|c| *c == ' ').count();
            let next_number = option_lines
                .get(index + 1)
                .and_then(|next| crate::inject::dialog::parse_option_line(next))
                .map(|(number, _, _)| number);
            if indent != column || line.trim() != "project" || next_number != Some(count as u32 + 1)
            {
                return None;
            }
            let previous = rows.last_mut()?;
            previous.push(' ');
            previous.push_str(line.trim());
        }
    }
    let options = crate::inject::dialog::parse_dialog_options(&rows)?;
    (options.len() == count
        && options.iter().filter(|option| option.highlighted).count() == 1
        && (!ordinary_claude
            || options
                .last()
                .is_some_and(|option| option.label.trim() == "No")))
    .then_some(options)
}

#[cfg(any(test, target_os = "macos"))]
fn macos_kimi_empty_composer(lines: &[String]) -> bool {
    let Some(footer) = lines
        .iter()
        .rposition(|line| line.to_lowercase().contains("thinking"))
    else {
        return false;
    };
    if lines[footer + 1..].iter().any(|line| {
        let text = line.trim().to_lowercase();
        !text.is_empty() && !text.starts_with("context:")
    }) {
        return false;
    }
    let Some(bottom) = lines[..footer]
        .iter()
        .rposition(|line| !line.trim().is_empty())
    else {
        return false;
    };
    let edge = lines[bottom].trim();
    if !(edge.starts_with('╰') && edge.ends_with('╯') && edge.contains('─')) {
        return false;
    }
    let Some(top) = lines[..bottom].iter().rposition(|line| {
        let edge = line.trim();
        edge.starts_with('╭') && edge.ends_with('╮') && edge.contains('─')
    }) else {
        return false;
    };
    let interior = &lines[top + 1..bottom];
    interior.len() == 1
        && interior[0]
            .trim()
            .strip_prefix('│')
            .and_then(|line| line.strip_suffix('│'))
            .is_some_and(|line| line.trim() == ">")
}

#[cfg(target_os = "macos")]
fn macos_mode_screen_safe(tool: &str, lines: &[String]) -> bool {
    let input_proven = if tool == "kimi" {
        macos_kimi_empty_composer(lines)
    } else if tool == "codex" {
        crate::inject::mode::codex_composer_present(lines)
            && crate::inject::mode::composer_residue(lines).is_none()
            && !crate::inject::mode::residual_overlay_present(lines)
    } else if tool == "opencode" {
        let footer = lines.iter().rposition(|line| !line.trim().is_empty());
        footer.is_some_and(|footer| {
            let bottom = lines[..footer]
                .iter()
                .rposition(|line| !line.trim().is_empty());
            bottom.is_some_and(|bottom| {
                let edge = lines[bottom].trim();
                if !(edge.starts_with('╰') && edge.ends_with('╯') && edge.contains('─')) {
                    return false;
                }
                let top = lines[..bottom].iter().rposition(|line| {
                    let edge = line.trim();
                    edge.starts_with('╭') && edge.ends_with('╮') && edge.contains('─')
                });
                top.is_some_and(|top| {
                    let interior = &lines[top + 1..bottom];
                    !interior.is_empty()
                        && interior.iter().all(|line| {
                            line.trim()
                                .strip_prefix('│')
                                .and_then(|line| line.strip_suffix('│'))
                                .is_some_and(|line| line.trim().is_empty())
                        })
                })
            })
        })
        // **档位识别与输入区证据分离**（P1）：这里只要求输入区结构；当前档是否
        // 可识别由调用方决定（step 组仅 opencode/kimi 允许未知相对动作，多一次
        // 有界回读且不推算目标）。claude 环含完全信任 → 未知时仍拒绝。
    } else {
        lines
            .iter()
            .any(|line| matches!(line.trim(), ">" | "❯" | "›"))
    };
    input_proven
        && !macos_has_active_approval(lines)
        && !crate::inject::mode::screen_has_active_question(tool, lines)
        && crate::inject::mode::locate_menu_items(lines, crate::inject::mode::menu_labels(tool))
            .is_none()
}

#[cfg(not(target_os = "macos"))]
fn read_dialog_options(
    st: &Arc<RemoteState>,
    session: &crate::session::Session,
) -> Option<Vec<crate::inject::dialog::DialogOption>> {
    #[cfg(target_os = "macos")]
    let opts = (st.screen_probe)(session.id.as_str(), session.pid)
        .and_then(|lines| macos_approval_dialog_options(&lines));
    #[cfg(not(target_os = "macos"))]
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
#[cfg(not(target_os = "macos"))]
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
#[cfg(any(test, not(target_os = "macos")))]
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
fn approve_options_scan(st: &Arc<RemoteState>, session_id: &str) -> Option<ApproveScanHit> {
    // 动作路径：问答载荷组装前先取新鲜快照（按钮按下即写终端）
    let session = st
        .fresh_session_source()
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
            dialog_token: None,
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
    #[cfg(target_os = "macos")]
    let (dialog_options, dialog_identity) = if hit {
        let lines = (st.screen_probe)(&session.id, session.pid);
        if tool == "claude"
            && !plan_pending
            && !claude_plan_pending
            && lines
                .as_deref()
                .is_some_and(macos_claude_approval_dismissed)
            && (!st.injector.requires_bound_target()
                || crate::inject::macos_console::ScreenReadTarget::current(session.pid).is_some())
        {
            // 直接从同一张已绑定的空输入帧撤销旧令牌，不依赖稍后的第二次读屏。
            // Hook 标记保留：它没有可区分同秒两次审批的实例标识。
            observe_menu_identity(
                &st.capability_table,
                &format!("approval:{session_id}"),
                None,
            );
            return None;
        }
        lines
            .and_then(|lines| {
                let options = macos_approval_dialog_options(&lines)?;
                let identity = macos_approval_identity(&lines)?;
                Some((Some(options), Some(identity)))
            })
            .unwrap_or((None, None))
    } else {
        (None, None)
    };
    #[cfg(not(target_os = "macos"))]
    let (dialog_options, dialog_identity) = (
        if hit {
            read_dialog_options(st, &session)
        } else {
            None
        },
        None::<Vec<String>>,
    );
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
            dialog_token: None,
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
            if hit && !plan_pending_without_keys && !cfg!(target_os = "macos") {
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
    #[cfg(target_os = "macos")]
    let screen_plan = dialog_identity
        .as_ref()
        .is_some_and(|identity| approval_identity_is_plan(identity));
    #[cfg(not(target_os = "macos"))]
    let screen_plan = false;
    // 屏读命中计划框 ⇒ 计划审批；**没有读到任何对话框**时，消息尾部的计划预期态
    // 仍应下发正文（前端「计划待确认」形态需要正文）；读到非计划对话框时不得
    // 把消息尾的历史计划挂到该审批上。
    #[cfg(target_os = "macos")]
    let active_plan = feedback_number.is_some()
        || screen_plan
        || (dialog_identity.is_none() && plan_pending_effective);
    #[cfg(not(target_os = "macos"))]
    let active_plan = feedback_number.is_some() || plan_pending_effective || screen_plan;
    let plan_body = if hit && approve_plan_family(&tool) && active_plan {
        tail_page.as_ref().and_then(|p| {
            plan_pending_tail_index(&p.messages).and_then(|_| plan_from_page(&p.messages))
        })
    } else {
        None
    };
    #[cfg(target_os = "macos")]
    let binding_plan = if active_plan && approval_plan_binding_family(&tool) {
        tail_page.as_ref().and_then(|page| {
            let home = (st.home_source)();
            resolve_plan_binding(
                &tool,
                &session.project_path,
                home.as_deref(),
                &session.id,
                dialog_identity.as_deref()?,
                &page.messages,
            )
        })
    } else {
        None
    };
    #[cfg(target_os = "macos")]
    let dialog_token = dialog_identity.as_ref().and_then(|identity| {
        if active_plan && approval_plan_binding_family(&tool) && binding_plan.is_none() {
            return None;
        }
        approval_identity_token(
            &session.id,
            session.pid,
            identity,
            binding_plan.as_ref(),
            st.injector.requires_bound_target(),
        )
    });
    #[cfg(not(target_os = "macos"))]
    let dialog_token: Option<String> = {
        let _ = dialog_identity;
        None
    };
    // 同源展示：计划文件可绑定并签发时，卡片正文取绑定内的磁盘快照（同一次读），
    // 不用消息生成时的旧正文；未绑定（含无法对齐）时保留消息侧降级展示，但无令牌。
    #[cfg(target_os = "macos")]
    let plan_body = binding_plan
        .as_ref()
        .filter(|binding| binding.file_path.is_some())
        .map(|binding| ApprovePlanBody {
            content: binding.body.content.clone(),
            is_file: binding.body.is_file,
        })
        .or(plan_body);
    Some(ApproveScanHit {
        available: hit,
        options,
        verified_with: mapping.verified_with,
        tool,
        reason: None,
        dialog,
        dialog_token,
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
#[derive(Debug, Clone)]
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
/// **唯一最新的待决计划事件**（P1：展示、文件绑定、令牌三者共用）。
///
/// 事件身份**只认同一 `event_id`**；两个计划类消息都缺 id 时**不**因相邻或同
/// `ts` 归为同一事件（无法证明同源）——此时事件就是该消息自身，保守处理。
#[derive(Debug, Clone)]
struct PlanEvent {
    /// 事件身份：`event_id`，无 id 时退回 `ts:<ts>`（仅作令牌区分，不作同源证）。
    event_key: String,
    /// 展示正文（事件内 `kind="plan"` 优先，否则锚自身）。
    body: ApprovePlanBody,
    /// 同事件的计划文件卡路径（仅当文件卡与锚同 `event_id`，或锚自身即文件卡）。
    file_path: Option<String>,
}

/// 从尾部确定**最新待决事件**，再在该事件内选正文与文件卡。
fn latest_plan_event(msgs: &[crate::remote::content::SessionMessage]) -> Option<PlanEvent> {
    let anchor_idx = msgs
        .iter()
        .rposition(|m| matches!(m.kind.as_str(), "plan" | "plan-file"))?;
    if msgs[anchor_idx + 1..]
        .iter()
        .any(|m| m.event_id.as_deref() == Some("kimi:tool_result:unverified-plan-session"))
    {
        return None;
    }
    let anchor = &msgs[anchor_idx];
    let anchor_id = anchor.event_id.as_deref();
    let same_event = |m: &crate::remote::content::SessionMessage| -> bool {
        match (m.event_id.as_deref(), anchor_id) {
            // 只有**同一非空 event_id** 才是同一事件。
            (Some(a), Some(b)) => a == b,
            // 缺 id：不因相邻/同 ts 归并——只承认消息自身。
            _ => std::ptr::eq(m, anchor),
        }
    };
    let body_src = msgs
        .iter()
        .rfind(|m| m.kind == "plan" && same_event(m))
        .unwrap_or(anchor);
    let body = ApprovePlanBody {
        content: body_src.content.clone(),
        is_file: body_src.kind == "plan-file",
    };
    // 文件卡：锚自身即文件卡，或紧随其后的同事件文件卡（kimi 固定顺序 body→file）。
    let file_path = if anchor.kind == "plan-file" {
        Some(anchor.content.clone())
    } else {
        msgs.get(anchor_idx + 1)
            .filter(|m| m.kind == "plan-file" && same_event(m))
            .map(|m| m.content.clone())
            .or_else(|| {
                // 同事件内更靠后的文件卡也可（事件内唯一）。
                msgs.iter()
                    .skip(anchor_idx + 1)
                    .rfind(|m| m.kind == "plan-file" && same_event(m))
                    .map(|m| m.content.clone())
            })
    };
    // 事件身份兜底：缺 id/ts 时用序号（仅作令牌区分；同源判定仍只认 event_id）。
    let event_key = anchor
        .event_id
        .clone()
        .or_else(|| anchor.ts.map(|ts| format!("ts:{ts}")))
        .unwrap_or_else(|| format!("seq:{}", anchor.seq));
    Some(PlanEvent {
        event_key,
        body,
        file_path,
    })
}

/// 展示用正文（与绑定共用同一事件选择，P1）。
fn plan_from_page(msgs: &[crate::remote::content::SessionMessage]) -> Option<ApprovePlanBody> {
    latest_plan_event(msgs).map(|event| event.body)
}

/// 计划审批绑定：屏面显式引用的计划文件（`ctrl+g` 行）为盘上文件的唯一权威，
/// 消息侧路径必须与屏面规范化后严格一致；无屏面引用时绑定消息侧最近计划文件
/// 与原生事件身份。任一环无法证明 → `None`（只读展示，不签发写令牌）。
#[cfg(target_os = "macos")]
struct PlanApprovalBinding {
    body: ApprovePlanBody,
    file_path: Option<String>,
    file_hash: Option<[u8; 32]>,
    /// 原生事件身份（tool-call id / request id / 时间戳兜底）——同文不同事件必须
    /// 得到不同令牌。
    event_key: String,
}

/// 屏面 `ctrl+g ... · <path>` 行 → 计划路径。`Ok(None)` = 屏面无该行；
/// `Err(())` = 多行/无分隔符/空路径/截断省略号 → 歧义，调用方保守只读。
#[cfg(target_os = "macos")]
fn screen_ctrl_g_path(identity: &[String]) -> Result<Option<String>, ()> {
    let mut found: Option<String> = None;
    for line in identity {
        let text = line.trim();
        let Some(rest) = text.strip_prefix("ctrl+g") else {
            continue;
        };
        if found.is_some() {
            return Err(());
        }
        let path = rest
            .split(['·', '•'])
            .nth(1)
            .map(str::trim)
            .unwrap_or_default();
        if path.is_empty() || path.contains('…') || path.contains("...") {
            return Err(());
        }
        found = Some(path.to_string());
    }
    Ok(found)
}

#[cfg(target_os = "macos")]
fn resolve_plan_binding(
    tool: &str,
    cwd: &str,
    home: Option<&str>,
    session_id: &str,
    identity: &[String],
    msgs: &[crate::remote::content::SessionMessage],
) -> Option<PlanApprovalBinding> {
    // **展示、文件、令牌共用唯一最新事件**（P1）：不得各自 rposition 后错配。
    let event = latest_plan_event(msgs)?;
    let body = event.body.clone();
    let event_key = event.event_key.clone();
    // 文件卡取自**同一事件选择结果**（与展示/令牌同源，P1）。
    let message_file = event.file_path.clone();
    // 同源绑定：文件路径一旦可解析绑定，展示正文与摘要必须来自同一次受限读，
    // 否则「消息生成时的正文」与「绑定时的磁盘摘要」可分别来自 A/B 两版文件。
    // 任一环无法对齐 ⇒ None（只读，不签发）。
    match screen_ctrl_g_path(identity) {
        Err(()) => None,
        Ok(Some(screen_path)) => {
            let screen_resolved = crate::remote::files::resolve_plan_file_path(
                tool,
                cwd,
                &screen_path,
                home,
                Some(session_id),
            )
            .ok()?;
            // 屏面明确指向一个文件：消息侧必须拿出同一路径，不能只凭屏面文案放行。
            let message_path = message_file.as_deref()?;
            let message_resolved = crate::remote::files::resolve_plan_file_path(
                tool,
                cwd,
                message_path,
                home,
                Some(session_id),
            )
            .ok()?;
            if screen_resolved != message_resolved {
                return None;
            }
            let (content, hash) = crate::remote::files::read_and_hash_plan_file_bounded(
                tool,
                cwd,
                &screen_path,
                home,
                Some(session_id),
            )
            .ok()?;
            Some(PlanApprovalBinding {
                body: ApprovePlanBody {
                    content,
                    is_file: false,
                },
                file_path: Some(screen_path),
                file_hash: Some(hash),
                event_key,
            })
        }
        Ok(None) => {
            let bound_path = message_file.or_else(|| body.is_file.then(|| body.content.clone()));
            match bound_path {
                Some(path) => {
                    let (content, hash) = crate::remote::files::read_and_hash_plan_file_bounded(
                        tool,
                        cwd,
                        &path,
                        home,
                        Some(session_id),
                    )
                    .ok()?;
                    Some(PlanApprovalBinding {
                        body: ApprovePlanBody {
                            content,
                            is_file: false,
                        },
                        file_path: Some(path),
                        file_hash: Some(hash),
                        event_key,
                    })
                }
                // 无文件路径可绑定：正文不来自磁盘，维持只读展示，摘要/路径均 None。
                None => Some(PlanApprovalBinding {
                    body,
                    file_path: None,
                    file_hash: None,
                    event_key,
                }),
            }
        }
    }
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
    let probe_st = st.clone();
    let scan = match tokio::task::spawn_blocking(move || {
        let Some(_guard) = crate::inject::queue::try_acquire_inflight(&sid) else {
            return Err("busy");
        };
        #[cfg(target_os = "macos")]
        let _target_scope = crate::inject::macos_console::ScopedScreenTarget::begin();
        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let mut hit = approve_options_scan(&probe_st, &sid);
        #[cfg(target_os = "macos")]
        {
            let identity_key = format!("approval:{sid}");
            if let Some(raw) = hit.as_ref().and_then(|value| value.dialog_token.as_deref()) {
                let token = observe_menu_identity(
                    &probe_st.capability_table,
                    &identity_key,
                    Some(("approval", raw)),
                );
                if let Some(value) = hit.as_mut() {
                    value.dialog_token = token;
                }
            } else if hit.is_none() {
                // 本次无可用审批卡，不用第二帧把刚失效的代际重新登记。
                observe_menu_identity(&probe_st.capability_table, &identity_key, None);
            } else if let Some(session) = probe_st
                .fresh_session_source()
                .sessions
                .into_iter()
                .find(|session| session.id == sid)
            {
                if let Some(lines) = (probe_st.screen_probe)(&sid, session.pid) {
                    observe_approval_screen(&probe_st, &session, &lines);
                }
            }
        }
        Ok(hit)
    })
    .await
    {
        Ok(Ok(v)) => v,
        Ok(Err(_)) => {
            return json_no_store(StatusCode::CONFLICT, serde_json::json!({"error": "busy"}))
        }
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
        dialog_token,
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
            hit.dialog_token,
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
                tokio::task::spawn_blocking(move || {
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
            "writeSupported": !cfg!(target_os = "macos") || (dialog && dialog_token.is_some()),
            "options": options
                .iter()
                .map(|(id, label)| serde_json::json!({ "id": id, "label": label, "selectable": !cfg!(target_os = "macos") || (dialog && dialog_token.is_some()) }))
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
            "dialogToken": dialog_token,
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
            // **计划反馈能力位**（Important 9）：反馈入口点击后要先发反馈键（选 3）
            // 再走 /session-plan-feedback 打字——macOS 上该端点恒 `terminal_input_required`
            // 拒绝（见 [`session_plan_feedback`]）。故独立下发能力位：非计划框恒
            // false；计划框在非 macOS 为 true、macOS 为 false。前端据此**点击前**
            // 直接提示终端操作，绝不先发反馈键退出审批框再报不可用。
            "planFeedbackSupported": plan_dialog && !cfg!(target_os = "macos"),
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
    #[serde(default)]
    pub dialog_token: Option<String>,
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
#[cfg(target_os = "macos")]
fn approval_identity_is_plan(identity: &[String]) -> bool {
    identity.iter().any(|line| {
        let line = line.to_lowercase();
        [
            "claude has written up a plan",
            "ready to build with this plan",
            "implement this plan?",
        ]
        .iter()
        .any(|anchor| line.contains(anchor))
    })
}

#[cfg(target_os = "macos")]
fn hash_screen_target(hasher: &mut Sha256, pid: u32) -> bool {
    use crate::inject::macos_console::{MacTerminalHost, ScreenReadTarget};
    if let Some(target) = ScreenReadTarget::current(pid) {
        hasher.update([1]);
        hasher.update(target.identity.tty.as_bytes());
        hasher.update([0]);
        hasher.update(target.identity.start.as_bytes());
        match target.host {
            MacTerminalHost::Tmux { pane_id } => {
                hasher.update(b"tmux");
                hasher.update(pane_id.as_bytes());
            }
            MacTerminalHost::ITerm2 { .. } => hasher.update(b"iterm"),
            MacTerminalHost::TerminalApp { .. } => hasher.update(b"terminal"),
        }
        true
    } else {
        hasher.update([0]);
        false
    }
}

#[cfg(target_os = "macos")]
fn approval_identity_token(
    session_id: &str,
    pid: u32,
    identity: &[String],
    plan: Option<&PlanApprovalBinding>,
    require_target: bool,
) -> Option<String> {
    let mut hasher = Sha256::new();
    hasher.update(b"tuvis-approval-v3\0");
    hasher.update(session_id.as_bytes());
    hasher.update(pid.to_be_bytes());
    if !hash_screen_target(&mut hasher, pid) && require_target {
        return None;
    }
    for line in identity {
        hasher.update((line.len() as u64).to_be_bytes());
        hasher.update(line.as_bytes());
    }
    if let Some(plan) = plan {
        // 原生事件身份：同文不同事件不得复用令牌。
        hasher.update([1]);
        hasher.update((plan.event_key.len() as u64).to_be_bytes());
        hasher.update(plan.event_key.as_bytes());
        hasher.update([u8::from(plan.body.is_file)]);
        hasher.update((plan.body.content.len() as u64).to_be_bytes());
        hasher.update(plan.body.content.as_bytes());
        if let Some(hash) = plan.file_hash {
            hasher.update([1]);
            hasher.update(hash);
        } else {
            hasher.update([0]);
        }
        if let Some(path) = plan.file_path.as_deref() {
            hasher.update((path.len() as u64).to_be_bytes());
            hasher.update(path.as_bytes());
        }
    } else {
        hasher.update([0]);
    }
    Some(
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}

#[cfg(target_os = "macos")]
fn macos_approval_identity(lines: &[String]) -> Option<Vec<String>> {
    let end = lines.iter().rposition(|line| {
        macos_approval_confirmation(line)
            || (line.contains('↵') && line.to_lowercase().contains("confirm"))
    })?;
    let title = lines[..end].iter().rposition(|line| {
        macos_approval_title(line) || line.to_lowercase().contains("run this command?")
    })?;
    let start = lines[..title]
        .iter()
        .rposition(|line| {
            let text = line.trim();
            text.chars().filter(|c| matches!(c, '─' | '╌')).count() >= 4
                && text.chars().all(|c| matches!(c, '─' | '╌' | ' '))
        })
        .map_or(title.saturating_sub(12), |line| line + 1);
    let mut identity: Vec<String> = lines[start..=end]
        .iter()
        .map(|line| {
            if let Some((number, label, _)) = crate::inject::dialog::parse_option_line(line) {
                format!("{number}:{label}")
            } else {
                line.trim().to_string()
            }
        })
        .collect();
    // Claude 普通审批的「Tab to amend」只随当前焦点出现或消失，不代表换框。
    // 只归一这一对已取证的提示；命令、编号、选项标签和其它底栏仍参与身份比较。
    if lines[title]
        .trim()
        .eq_ignore_ascii_case("Do you want to proceed?")
    {
        if let Some(footer) = identity.last_mut() {
            if footer.eq_ignore_ascii_case("Esc to cancel · Tab to amend") {
                *footer = "Esc to cancel".to_string();
            }
        }
    }
    identity.extend(lines[end + 1..].iter().filter_map(|line| {
        let text = line.trim();
        text.to_lowercase()
            .starts_with("ctrl+g")
            .then(|| text.to_string())
    }));
    Some(identity)
}

#[cfg(target_os = "macos")]
fn observe_approval_screen(st: &RemoteState, session: &crate::session::Session, lines: &[String]) {
    let key = format!("approval:{}", session.id);
    let tool = session.agent_type.tool_id();
    if let Some((options, identity)) =
        macos_approval_dialog_options(lines).zip(macos_approval_identity(lines))
    {
        let is_plan = crate::inject::dialog::plan_feedback_option_number(&options).is_some()
            || approval_identity_is_plan(&identity);
        let home = (st.home_source)();
        let plan = if is_plan && approval_plan_binding_family(tool) {
            let Some(page) = (st.message_source)(tool, &session.id, QUESTION_SCAN_TAIL_LIMIT).ok()
            else {
                observe_menu_identity(&st.capability_table, &key, None);
                return;
            };
            if plan_pending_tail_index(&page.messages).is_none() {
                observe_menu_identity(&st.capability_table, &key, None);
                return;
            }
            let Some(binding) = resolve_plan_binding(
                tool,
                &session.project_path,
                home.as_deref(),
                &session.id,
                &identity,
                &page.messages,
            ) else {
                observe_menu_identity(&st.capability_table, &key, None);
                return;
            };
            Some(binding)
        } else {
            None
        };
        if let Some(digest) = approval_identity_token(
            &session.id,
            session.pid,
            &identity,
            plan.as_ref(),
            st.injector.requires_bound_target(),
        ) {
            observe_menu_identity(&st.capability_table, &key, Some(("approval", &digest)));
        } else {
            observe_menu_identity(&st.capability_table, &key, None);
        }
    } else if macos_mode_screen_safe(tool, lines) {
        observe_menu_identity(&st.capability_table, &key, None);
    }
}

#[cfg(target_os = "macos")]
fn dispatch_macos_approval(
    expected: &[crate::inject::dialog::DialogOption],
    expected_identity: &[String],
    target: u32,
    mut read: impl FnMut() -> Option<Vec<String>>,
    mut send: impl FnMut(&str) -> Result<(), String>,
    mut validate_context: impl FnMut() -> bool,
) -> Result<(), String> {
    let same_dialog = |options: &[crate::inject::dialog::DialogOption]| {
        options.len() == expected.len()
            && options
                .iter()
                .zip(expected)
                .all(|(a, b)| a.number == b.number && a.label == b.label)
    };
    let snapshot = |lines: Vec<String>| {
        (macos_approval_identity(&lines).as_deref() == Some(expected_identity))
            .then(|| macos_approval_dialog_options(&lines))
            .flatten()
    };
    let mut options = read()
        .and_then(snapshot)
        .ok_or("approval_held:screen_unavailable")?;
    if !same_dialog(&options) {
        return Err("approval_held:dialog_changed".into());
    }
    let mut index = options
        .iter()
        .position(|o| o.highlighted)
        .ok_or("approval_held:focus_unavailable")?;
    let target_index = options
        .iter()
        .position(|o| o.number == target)
        .ok_or("approval_held:dialog_changed")?;
    while index != target_index {
        let next = if index < target_index {
            index + 1
        } else {
            index - 1
        };
        send(if next > index { "down" } else { "up" })?;
        let mut advanced = false;
        let rounds =
            crate::inject::timing::poll_rounds(crate::inject::timing::DIGIT_VERIFY_POLL_TOTAL_MS)
                .max(1);
        for round in 0..rounds {
            let live = read()
                .and_then(snapshot)
                .ok_or("RAPI_APPROVAL_UNAVAILABLE: 审批屏读不可用，请在终端核对")?;
            if !same_dialog(&live) {
                return Err("RAPI_APPROVAL_CHANGED: 审批对话框已变化，请在终端核对".into());
            }
            let focus = live
                .iter()
                .position(|o| o.highlighted)
                .ok_or("RAPI_APPROVAL_FOCUS: 审批选项焦点未确认，请在终端核对")?;
            if focus == next {
                options = live;
                advanced = true;
                break;
            }
            if focus != index {
                return Err("RAPI_APPROVAL_FOCUS: 审批选项焦点未确认，请在终端核对".into());
            }
            if round + 1 < rounds {
                std::thread::sleep(std::time::Duration::from_millis(
                    crate::inject::timing::POLL_STEP_MS,
                ));
            }
        }
        if !advanced {
            return Err("RAPI_APPROVAL_FOCUS: 审批选项焦点未确认，请在终端核对".into());
        }
        index = next;
    }
    let _ = options;
    if !validate_context() {
        return Err("RAPI_APPROVAL_CHANGED: 审批对话框已变化，请在终端核对".into());
    }
    let final_options = read()
        .and_then(snapshot)
        .ok_or("RAPI_APPROVAL_UNAVAILABLE: 审批屏读不可用，请在终端核对")?;
    if !same_dialog(&final_options)
        || final_options
            .iter()
            .filter(|option| option.highlighted)
            .count()
            != 1
        || !final_options
            .iter()
            .any(|option| option.highlighted && option.number == target)
    {
        return Err("RAPI_APPROVAL_FOCUS: 审批选项焦点未确认，请在终端核对".into());
    }
    if !validate_context() {
        return Err("RAPI_APPROVAL_CHANGED: 审批对话框已变化，请在终端核对".into());
    }
    let last_options = read()
        .and_then(snapshot)
        .ok_or("RAPI_APPROVAL_UNAVAILABLE: 审批屏读不可用，请人工核对")?;
    if !same_dialog(&last_options)
        || last_options
            .iter()
            .filter(|option| option.highlighted)
            .count()
            != 1
        || !last_options
            .iter()
            .any(|option| option.highlighted && option.number == target)
    {
        return Err("RAPI_APPROVAL_FOCUS: 审批选项焦点未确认，请在终端核对".into());
    }
    send("enter")?;
    verify_macos_approval_after_write(
        &mut read,
        || {
            std::thread::sleep(std::time::Duration::from_millis(
                crate::inject::timing::POLL_STEP_MS,
            ))
        },
        crate::inject::timing::poll_rounds(crate::inject::timing::DIGIT_VERIFY_POLL_TOTAL_MS),
    )
}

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
    if cfg!(target_os = "macos")
        && option_id.starts_with("dialog:")
        && req
            .dialog_token
            .as_deref()
            .is_none_or(|token| token.trim().is_empty())
    {
        return json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({ "status": "held", "error": "dialog_context_required" }),
        );
    }
    if cfg!(target_os = "macos") && !option_id.starts_with("dialog:") {
        // 旧映射键请求：APP 会话先走止血门（同样零写并留痕），其余按缺令牌拒绝。
        let probe = st.clone();
        let probe_sid = sid.clone();
        let app_form = tokio::task::spawn_blocking(move || {
            probe
                .fresh_session_source()
                .sessions
                .into_iter()
                .find(|session| session.id == probe_sid)
                .is_some_and(|session| codex_app_form(&session))
        })
        .await
        .unwrap_or(false);
        if app_form {
            audit_app_form_pending(&st, &device_id, &device_name, &sid, &option_id, "approve");
            return app_form_pending_response();
        }
        return json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({ "status": "held", "error": "dialog_required" }),
        );
    }
    // 会话查找 + Waiting 复核 + 映射/选项解析（一个 spawn_blocking：扫描与 KV 读取
    // 均为同步阻塞；session_source 与 store.with 顺序执行不嵌套——生产 session_source
    // 内部自取全局 DB 锁，嵌套即自锁死锁，M4 纪律）
    let probe_st = st.clone();
    let probe_sid = sid.clone();
    let probe_opt = option_id.clone();
    let lookup = match tokio::task::spawn_blocking(move || {
        // 复合键说明（Task 5 教训）：本端点无 agent_type 入参，快照里按 id 找第一个匹配；
        // id 跨工具撞名时取第一个匹配——契约如此。动作路径取新鲜快照（Task 4）
        let Some(session) = probe_st
            .fresh_session_source()
            .sessions
            .into_iter()
            .find(|s| s.id == probe_sid)
        else {
            return Err("no_session");
        };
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
            #[cfg(target_os = "macos")]
            let (opts, identity) = {
                let _guard =
                    crate::inject::queue::try_acquire_inflight(&session.id).ok_or("busy")?;
                let _target_scope = crate::inject::macos_console::ScopedScreenTarget::begin();
                let lines = (probe_st.screen_probe)(&session.id, session.pid)
                    .ok_or("screen_unavailable")?;
                observe_approval_screen(&probe_st, &session, &lines);
                let opts = macos_approval_dialog_options(&lines).ok_or("dialog_changed")?;
                let identity = macos_approval_identity(&lines).ok_or("dialog_changed")?;
                (opts, identity)
            };
            #[cfg(not(target_os = "macos"))]
            let (opts, identity) = (
                if digit_first {
                    read_dialog_options_render_wait(&probe_st, &session)
                } else {
                    read_dialog_options(&probe_st, &session)
                }
                .ok_or("no_mapping")?,
                Vec::<String>::new(),
            );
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
                    } else if cfg!(target_os = "macos") {
                        ApproveVerifyPlan::NavFirst(n)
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
                Some((opts, identity)),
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
        if cfg!(target_os = "macos") {
            return Err("no_mapping");
        }
        if !plan_pending_accepts_option_id(plan_pending, &probe_opt) {
            log::debug!(
                "审批端点：计划预期态下不接受映射键位（{probe_opt}）→ no_mapping（N1 契约对齐）"
            );
            return Err("no_mapping");
        }
        let keys = vec![option.key.clone()];
        Ok((session, tool, option, keys, ApproveVerifyPlan::None, None))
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
    let (session, tool, option, keys, verify_plan, pre_lock_options) = match lookup {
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
            let status = if matches!(
                code,
                "not_waiting" | "busy" | "screen_unavailable" | "dialog_changed"
            ) {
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
    #[cfg(target_os = "macos")]
    let expected_dialog_token = req.dialog_token.clone();
    #[cfg(target_os = "macos")]
    let approval_tool = tool.clone();
    #[cfg(target_os = "macos")]
    let approval_cwd = session.project_path.clone();
    #[cfg(target_os = "macos")]
    let approval_session = session.clone();
    #[cfg(target_os = "macos")]
    let approve_probe_st = st.clone();
    #[cfg(target_os = "macos")]
    let audit_context = (
        device_id.clone(),
        device_name.clone(),
        option_id.clone(),
        approve_audit_action(&option.id),
    );
    // 投递后验证计划（E2① 数字档 / 2026-10-04 计划框导航档；来源=lookup 的 dialog
    // 分支，非对话框路径恒 None）——变量已在上方解携带出
    // 守卫与投递同生命周期于 spawn_blocking 闭包内（fff9c29 flush 循环事件臂同款，F1
    // 断连双投修复）：handler 断连（弱网/隧道掐断慢投递）不再提前释放守卫——detached
    // 投递全程占位，新触发取不到名额即让位。忙 → None 哨兵：让位不投递亦不落审计
    // （无投递发生不写审计——retract/jump 忙让位同口径）
    let attempt = tokio::task::spawn_blocking(move || {
        // `?` = 守卫忙（try_acquire_inflight 得 None）→ 闭包哨兵返回 None：让位不投递
        let _guard = crate::inject::queue::try_acquire_inflight(&approve_sid)?;
        #[cfg(target_os = "macos")]
        if let Some((expected, identity)) = pre_lock_options.as_ref() {
            let _target_scope = crate::inject::macos_console::ScopedScreenTarget::begin();
            let plan_dialog = crate::inject::dialog::plan_feedback_option_number(expected).is_some()
                || approval_identity_is_plan(identity);
            let identity_key = format!("approval:{approve_sid}");
            let approval_home = (approve_probe_st.home_source)();
            let Some(current) = (approve_probe_st.screen_probe)(&approve_sid, pid) else {
                return Some(Err("approval_held:dialog_unavailable".into()));
            };
            let current_identity = macos_approval_identity(&current);
            let Some(current_options) = macos_approval_dialog_options(&current) else {
                observe_approval_screen(&approve_probe_st, &approval_session, &current);
                return Some(Err("approval_held:dialog_changed".into()));
            };
            if current_identity.as_deref() != Some(identity.as_slice()) {
                observe_approval_screen(&approve_probe_st, &approval_session, &current);
                return Some(Err("approval_held:dialog_changed".into()));
            }
            let page = if approval_plan_binding_family(&approval_tool) {
                (approve_probe_st.message_source)(&approval_tool, &approve_sid, QUESTION_SCAN_TAIL_LIMIT).ok()
            } else { None };
            if plan_dialog && approval_plan_binding_family(&approval_tool)
                && page.as_ref().is_none_or(|page| plan_pending_tail_index(&page.messages).is_none())
            { return Some(Err("approval_held:dialog_unavailable".into())); }
            let plan_expected = plan_dialog;
            let plan = if plan_expected {
                page.as_ref().and_then(|page| {
                    resolve_plan_binding(
                        &approval_tool,
                        &approval_cwd,
                        approval_home.as_deref(),
                        &approve_sid,
                        identity,
                        &page.messages,
                    )
                })
            } else {
                None
            };
            let Some(raw_identity) = approval_identity_token(&approve_sid, pid, identity, plan.as_ref(), injector.requires_bound_target()) else {
                return Some(Err("approval_held:dialog_changed".into()));
            };
            let token = signed_screen_identity(&approve_probe_st.capability_table, &identity_key, "approval", &raw_identity);
            if expected_dialog_token.as_deref() != token.as_deref() || token.is_none() {
                return Some(Err("approval_held:dialog_changed".into()));
            }
            let target = match verify_plan {
                ApproveVerifyPlan::DigitFirst(n) | ApproveVerifyPlan::NavFirst(n) => n,
                ApproveVerifyPlan::None => return Some(Err("approval_held:dialog_unavailable".into())),
            };
            // **Important 9 服务端收口（macOS）**：所选编号若是计划批准框的
            // FEEDBACK_OPTION（「Tell Claude what to change」），后续反馈通道
            // /session-plan-feedback 在 macOS 恒 `terminal_input_required` ——
            // 若放行，这里会先发方向键/回车把审批框**退出**，再在下一步报「不可用」。
            // 故在**任何键之前**按锁内实时屏面拒绝（判据与 GET 的 feedbackOption
            // 同源：`plan_feedback_option_number`）。普通批准/拒绝选项不受影响。
            if crate::inject::dialog::plan_feedback_option_number(&current_options)
                .is_some_and(|feedback| feedback == target)
            {
                log::info!(
                    "session-approve：macOS 拒绝计划反馈选项（dialog:{target}）——反馈通道未交付，零键中止"
                );
                // `approval_held:` 前缀 → 409 {status:"held", error:"terminal_input_required"}
                // （与 /session-plan-feedback 的 macOS 拒绝形状一致）；零投递不落审计。
                return Some(Err("approval_held:terminal_input_required".into()));
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            let target_number = target;
            let sent_keys = std::cell::RefCell::new(Vec::<String>::new());
            let uncertain_delivery = std::cell::Cell::new(false);
            let outcome = dispatch_macos_approval(
                expected,
                identity,
                target,
                || {
                    if std::time::Instant::now() >= deadline { return None; }
                    let lines = (approve_probe_st.screen_probe)(&approve_sid, pid)?;
                    if macos_approval_dialog_options(&lines).is_some()
                        && macos_approval_identity(&lines).as_deref() != Some(identity.as_slice())
                    {
                        observe_approval_screen(&approve_probe_st, &approval_session, &lines);
                    } else if macos_mode_screen_safe(&approval_tool, &lines) {
                        observe_menu_identity(&approve_probe_st.capability_table, &identity_key, None);
                    }
                    Some(lines)
                },
                |key| {
                    let target = crate::inject::macos_console::ScreenReadTarget::current(pid);
                    let verify = |lines: &[String]| -> Result<(), String> {
                        if key == "enter" && plan_expected {
                            let page = (approve_probe_st.message_source)(&approval_tool, &approve_sid, QUESTION_SCAN_TAIL_LIMIT)
                                .map_err(|_| "RAPI_APPROVAL_CHANGED: 计划不可核验，请在终端核对")?;
                            if plan_pending_tail_index(&page.messages).is_none() {
                                return Err("RAPI_APPROVAL_CHANGED: 计划已变化，请在终端核对".into());
                            }
                            let binding = resolve_plan_binding(&approval_tool, &approval_cwd, approval_home.as_deref(), &approve_sid, identity, &page.messages);
                            if approval_identity_token(&approve_sid, pid, identity, binding.as_ref(), injector.requires_bound_target()).as_deref() != Some(raw_identity.as_str()) {
                                return Err("RAPI_APPROVAL_CHANGED: 计划已变化，请在终端核对".into());
                            }
                        }
                        // 计划读取可能阻塞；完成后在同一 GUI 锁内重读最终屏，
                        // 最后核对高亮后直接返回写入路径。
                        let final_screen = if key == "enter" && plan_expected {
                            Some((approve_probe_st.screen_probe)(&approve_sid, pid)
                                .ok_or("RAPI_APPROVAL_UNAVAILABLE: 审批屏读不可用，请人工核对")?)
                        } else { None };
                        let final_lines = final_screen.as_deref().unwrap_or(lines);
                        let options = macos_approval_dialog_options(final_lines)
                            .ok_or("RAPI_APPROVAL_UNAVAILABLE: 审批屏读不可用，请人工核对")?;
                        if macos_approval_identity(final_lines).as_deref() != Some(identity.as_slice())
                            || options.len() != expected.len()
                            || !options.iter().zip(expected).all(|(a, b)| a.number == b.number && a.label == b.label)
                            || (key == "enter" && (options.iter().filter(|o| o.highlighted).count() != 1
                                || !options.iter().any(|o| o.highlighted && o.number == target_number)))
                        {
                            return Err("RAPI_APPROVAL_CHANGED: 审批对话框已变化，请在终端核对".into());
                        }
                        Ok(())
                    };
                    let checked_verify = |lines: &[String]| verify(lines).map_err(|error| format!("INJECT_SCREEN_ABORT: 锁内审批核验失败，未发送按键：{error}"));
                    let result = injector.locate_and_send_key_bound_deadline_checked(pid, key, &spec, Some(deadline), target.as_ref(), Some(&checked_verify), &|| Ok(()));
                    if result.as_ref().err().is_some_and(|error| !key_definitely_unsent(error)) {
                        uncertain_delivery.set(true);
                    }
                    if !result.as_ref().err().is_some_and(|error| key_definitely_unsent(error)) {
                        let mut entries = approve_probe_st.capability_table.menu_screens.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(entry) = entries.get_mut(&identity_key) { entry.consumed = true; }
                    }
                    result?;
                    sent_keys.borrow_mut().push(key.to_string());
                    Ok(())
                },
                || {
                    if std::time::Instant::now() >= deadline { return false; }
                    let page = if approval_plan_binding_family(&approval_tool) {
                        (approve_probe_st.message_source)(&approval_tool, &approve_sid, QUESTION_SCAN_TAIL_LIMIT).ok()
                    } else { None };
                    if plan_expected && approval_plan_binding_family(&approval_tool) && page.as_ref().is_none_or(|page| plan_pending_tail_index(&page.messages).is_none()) { return false; }
                    let current_plan = if plan_expected {
                        page.as_ref().and_then(|page| {
                            resolve_plan_binding(
                                &approval_tool,
                                &approval_cwd,
                                approval_home.as_deref(),
                                &approve_sid,
                                identity,
                                &page.messages,
                            )
                        })
                    } else {
                        None
                    };
                    approval_identity_token(&approve_sid, pid, identity, current_plan.as_ref(), injector.requires_bound_target()).as_deref() == Some(raw_identity.as_str())
                },
            );
            let sent = sent_keys.into_inner();
            let touched = !sent.is_empty() || uncertain_delivery.get();
            let outcome = outcome.map_err(|error| {
                if sent.is_empty() { error } else { format!("{error} (sent keys: {})", sent.join(",")) }
            });
            if touched {
                let result = match &outcome { Ok(()) => "ok".to_string(), Err(error) => format!("failed:{error}") };
                endpoint_audit(&approve_probe_st, &audit_context.0, &audit_context.1, &approval_tool,
                    &approve_sid, &audit_context.2, audit_context.3, &result);
            }
            return Some(outcome);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = pre_lock_options;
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
        #[cfg(target_os = "macos")]
        if result.is_ok() && !matches!(verify_plan, ApproveVerifyPlan::None) {
            return Some(verify_macos_approval_after_write(
                || (approve_probe_st.screen_probe)(&approve_sid, pid),
                || std::thread::sleep(std::time::Duration::from_millis(crate::inject::timing::POLL_STEP_MS)),
                crate::inject::timing::poll_rounds(crate::inject::timing::DIGIT_VERIFY_POLL_TOTAL_MS),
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
    if let Err(error) = &sent {
        if let Some(reason) = error.strip_prefix("approval_held:") {
            return json_no_store(
                StatusCode::CONFLICT,
                serde_json::json!({ "status": "held", "error": reason }),
            );
        }
    }
    // 审计 action 词表（W5 词表 send|queue|flush|jump|retract|approve|reject|fail|key|open；
    // open = Task 11 一键 resume（session-open 端点），Task 7 的预留标注已兑现）：
    // 判据单点见 [`approve_audit_action`]——成功臂与止血门拒绝臂共用（防两臂漂移）。
    #[cfg(not(target_os = "macos"))]
    let action = approve_audit_action(&option.id);
    match sent {
        Ok(()) => {
            #[cfg(not(target_os = "macos"))]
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
            #[cfg(not(target_os = "macos"))]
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
    if cfg!(target_os = "macos") {
        return json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({ "status": "held", "error": "terminal_input_required" }),
        );
    }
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
    // 会话查找（同 session_approve 的复合键契约：快照按 id 找第一个匹配）；
    // 动作路径取新鲜快照（Task 4）
    let probe_st = st.clone();
    let probe_sid = sid.clone();
    let lookup = match tokio::task::spawn_blocking(move || {
        let Some(session) = probe_st
            .fresh_session_source()
            .sessions
            .into_iter()
            .find(|s| s.id == probe_sid)
        else {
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
    let attempt = tokio::task::spawn_blocking(move || -> Option<Result<(), String>> {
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
    })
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
        let live_ids: std::collections::HashSet<String> =
            live.sessions.iter().map(|s| s.id.clone()).collect();
        let mut items: Vec<(chrono::DateTime<chrono::Utc>, ArchivedSessionDto)> =
            (st2.archive_source)()
                .into_iter()
                .filter_map(|row| {
                    if live_ids.contains(&row.session_id) {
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
        Ok((archived, projects)) => {
            let mut payload = serde_json::json!({ "archived": archived, "projects": projects });
            attach_host_id(&st, &mut payload);
            json_no_store(StatusCode::OK, payload)
        }
        Err(e) => {
            log::error!("sessions-archived 任务异常: {e}");
            json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            )
        }
    }
}

/// DELETE /m/api/v1/sessions-archived?session_id=… 或 ?all=1：手动管理
/// （spec 裁决 8：只增不删+手动）。归档管理不写 write_audit（W5 词表为注入动作域）。
///
/// **I6（2026-12-02）**：单条删除必须复现「用户看到且仍匹配」的身份——
/// `agent_type` 必填（缺 → 400 `identity_required`，删除缝零调用），`project_path`
/// 可选参与条件。`agent_type` 可被 `register_sessions_conn` 的 UPDATE 原地改变，
/// 只按 `session_id` 删除会在「用户确认后、删除前」被另一工具的行替换时误删新行。
/// 批量清空（`all=1`）同样要求 `agent_type`：否则一次确认会跨工具清空。
///
/// **I6 复审（2026-12-03）**：查询参数用**保序键值对**解析，不直接收 `HashMap`
/// —— `?all=1&agent_type=codex&agent_type=all` 这类**重复键**在 `HashMap` 里会被
/// 后值覆盖，从而把"具体工具批量"静默升级成"清空全部工具"（实测会删掉两条记录）。
/// 安全相关字段出现重复即判歧义，返回 400 `ambiguous_scope` 且删除缝零调用。
///
/// **T01（2026-12-04）**：单条删除还必须带 `expected_last_seen`（值 = 用户确认的
/// 归档行 `lastSeenAt` 原文），与 `session_id + agent_type + project_path` 一起进
/// **同一条 DELETE 条件**（`delete_archive_conn`）——同工具同目录被原地改写后只按
/// 身份删除会误删用户没看到过的新版本。缺版本 / 空白 → 400 `version_required`，
/// 删除缝零调用（fail closed）。批量清空不适用该参数：`all=1` 同时携带即
/// `conflicting_scope`（一次确认不得绑定到某个具体行版本，也不得静默忽略一个
/// 破坏性请求里多出来的条件——与既有 all/session_id、all/project_path 同风格）。
pub async fn sessions_archived_delete(
    State(st): State<Arc<RemoteState>>,
    Query(pairs): Query<Vec<(String, String)>>,
) -> Response {
    const SCOPE_KEYS: [&str; 6] = [
        "agent_type",
        "all",
        "session_id",
        "project_path",
        "expected_last_seen",
        "expectedHostId",
    ];
    let mut params: HashMap<String, String> = HashMap::with_capacity(pairs.len());
    for (key, value) in pairs {
        if params.insert(key.clone(), value).is_some() && SCOPE_KEYS.contains(&key.as_str()) {
            return json_no_store(
                StatusCode::BAD_REQUEST,
                serde_json::json!({
                    "error": "ambiguous_scope",
                    "reasonCode": "ambiguous_scope",
                }),
            );
        }
    }
    let expected_host_id = params
        .get("expectedHostId")
        .map(String::as_str)
        .unwrap_or("");
    if let Some(response) = confirmed_host_guard(&st, expected_host_id) {
        return response;
    }
    let all = params.get("all").is_some_and(|v| v == "1");
    let sid = params
        .get("session_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if !all && sid.is_none() {
        return bad_request();
    }
    // I6：工具身份必填（单删与批量清空同一门）。
    let tools = normalize_tool_param(params.get("agent_type"));
    if tools.is_empty() {
        return json_no_store(
            StatusCode::BAD_REQUEST,
            serde_json::json!({
                "error": "identity_required",
                "reasonCode": "identity_required",
            }),
        );
    }
    let project_path = params
        .get("project_path")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    // T01：版本原文**不做 trim**（用户确认的 lastSeenAt 必须逐字节匹配库里
    // last_seen）；只在判空时看 trim——空白串按缺失处理，不能拿空版本去匹配。
    let expected_last_seen = params
        .get("expected_last_seen")
        .filter(|s| !s.trim().is_empty())
        .cloned();
    if all
        && (params.contains_key("session_id")
            || params.contains_key("project_path")
            || params.contains_key("expected_last_seen"))
    {
        return json_no_store(
            StatusCode::BAD_REQUEST,
            serde_json::json!({
                "error": "conflicting_scope", "reasonCode": "conflicting_scope"
            }),
        );
    }
    // T01：单删必须带版本（fail closed，删除缝零调用）。
    if !all && expected_last_seen.is_none() {
        return json_no_store(
            StatusCode::BAD_REQUEST,
            serde_json::json!({
                "error": "version_required",
                "reasonCode": "version_required",
            }),
        );
    }
    let target = if all && tools[0] == "all" {
        None
    } else {
        Some(crate::database::ArchiveDeleteTarget {
            session_id: if all {
                String::new()
            } else {
                sid.unwrap_or_default()
            },
            agent_type: tools[0].clone(),
            project_path: if all { None } else { project_path },
            expected_last_seen: if all { None } else { expected_last_seen },
        })
    };
    let deleted = (st.archive_delete)(target.as_ref());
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
    #[serde(default)]
    pub expected_host_id: String,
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
    if let Some(response) = confirmed_host_guard(&st, &req.expected_host_id) {
        return response;
    }
    let st2 = st.clone();
    let sid2 = sid.clone(); // 移动副本进闭包，原值保留给审计（session-open 同一写法）
                            // Err 携带 (工具串, 原因)：工具串供审计（活快照命中才有，no_session 为空串）
    let outcome: Result<(String, ()), (String, String)> = tokio::task::spawn_blocking(move || {
        let snapshot =
            (st2.fresh_session_snapshot)(crate::remote::server::FreshSessionMode::Cached);
        if snapshot.degraded {
            return Err((String::new(), "not_ready".into()));
        }
        let mut matches = snapshot
            .data
            .sessions
            .into_iter()
            .filter(|session| session.id == sid2);
        let first = matches.next();
        if matches.next().is_some() {
            return Err((String::new(), "target_ambiguous".into()));
        }
        let Some(s) = first else {
            return Err((String::new(), "no_session".to_string()));
        };
        let tool = s.agent_type.tool_id().to_string();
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
            "form_not_supported" => {
                audit(&tool, "failed");
                json_no_store(
                    StatusCode::BAD_REQUEST,
                    serde_json::json!({ "error": "form_not_supported" }),
                )
            }
            "target_ambiguous" | "not_ready" => {
                json_no_store(StatusCode::CONFLICT, serde_json::json!({ "error": reason }))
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
    if let Some(response) = confirmed_host_guard(&st, &req.expected_host_id) {
        return response;
    }
    let st2 = st.clone();
    let outcome: Result<(), (String, String)> = tokio::task::spawn_blocking(move || {
        let snapshot =
            (st2.fresh_session_snapshot)(crate::remote::server::FreshSessionMode::Cached);
        if snapshot.degraded {
            return Err((String::new(), "not_ready".into()));
        }
        let mut matches = snapshot
            .data
            .sessions
            .into_iter()
            .filter(|session| session.id == sid);
        let first = matches.next();
        if matches.next().is_some() {
            return Err((String::new(), "target_ambiguous".into()));
        }
        let Some(s) = first else {
            return Err((String::new(), "no_session".to_string()));
        };
        if !matches!(s.form, crate::session::ProcessForm::App) {
            return Err((String::new(), "form_not_supported".to_string()));
        }
        let tool = s.agent_type.tool_id().to_string();
        // 与桌面端「叉」同源：删未读池行 + 已读 tombstone——未读是 24h 持久标记，
        // 不消费它会被看板过滤外的任何「未读即活动」逻辑反复拉回
        (st2.unread_mark_read)(&tool, &s.id);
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
                "target_ambiguous" | "not_ready" => StatusCode::CONFLICT,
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
    if let Some(response) = confirmed_host_guard(&st, &req.expected_host_id) {
        return response;
    }
    let st2 = st.clone();
    let removed = tokio::task::spawn_blocking(move || {
        let snapshot =
            (st2.fresh_session_snapshot)(crate::remote::server::FreshSessionMode::Cached);
        if snapshot.degraded
            || snapshot
                .data
                .sessions
                .iter()
                .filter(|session| session.id == sid)
                .count()
                > 1
        {
            return None;
        }
        let removed = (st2.board_hidden_unhide)(&sid);
        if removed > 0 {
            // 只在实际解除隐藏时重算；幂等 removed=0 不制造扫描。
            crate::adapter::scan_bus::request_scan(crate::adapter::scan_bus::ScanReason::Action);
        }
        Some(removed)
    })
    .await
    .ok()
    .flatten();
    let Some(removed) = removed else {
        return StatusCode::CONFLICT.into_response();
    };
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
pub(crate) const QUESTION_SCAN_TAIL_LIMIT: usize = 40;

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
    /// **原生待答实例身份**：Claude 标记的 `instance_id`；OpenCode/Kimi 的待决
    /// tool part 原生 id（`event_id`）。None = 没有可靠实例证据（批量只读）。
    instance: Option<String>,
    /// 通道 B：本次严格原生读取是否正向核验出「当前待答实例且与之匹配」。
    /// GET/POST 只有它为 true 才签发/接受可写锚；读失败/终态/unknown → false。
    native_ok: bool,
}

/// 问答扫描结果（B4 终审：区分「问答不在场」与「强制新鲜扫描降级」——后者在
/// 批量提交端点必须按 unavailable 零发键处理，不得当成普通无题拒绝）。
#[allow(clippy::large_enum_variant)]
enum QuestionScanOutcome {
    Hit(crate::session::Session, QuestionScanHit),
    NotPresent,
    /// 强制新鲜扫描超时/降级（`degraded=true`）：快照不可作为发键依据。
    Degraded,
}

#[cfg(target_os = "macos")]
fn claude_recovery_watermark_allows(st: &RemoteState, sid: &str, timestamp_ms: i64) -> bool {
    st.store
        .with(|conn| crate::database::dao::question_wait::clear_watermark_ts_of(conn, sid))
        .is_ok_and(|watermark| watermark.is_none_or(|ts| timestamp_ms.div_euclid(1000) > ts))
}

#[cfg(target_os = "macos")]
pub(crate) fn claude_recovered_instance_matches(
    st: &RemoteState,
    sid: &str,
    pid: u32,
    instance: &str,
    questions: &[crate::inject::question::Question],
) -> bool {
    let Some(native_id) = instance.strip_prefix("claude:tool_use:") else {
        return false;
    };
    crate::remote::content::claude_live_pending(sid, pid).is_some_and(|pending| {
        pending.id == native_id
            && pending.questions == questions
            && claude_recovery_watermark_allows(st, sid, pending.timestamp_ms)
    })
}

/// **原生成功终态收口**（受锁后的可信宿主阶段；GET 与 POST 共用）。
///
/// 只用**同会话原生转写**里「同 `tool_use.id` 且其后有精确成功 `tool_result`」的
/// AskUserQuestion 调用重算原生锚，与旧认领行**全等**（tool/sid/原生 id/题面哈希
/// 四项同一入口）才把该行推进为 `native_closed`。不移动旧锚、不新增答案副本、不把
/// 收口冒充 `verified` 或网页送达；Mark UUID 无法反推 → 一律不匹配（保持阻断）。
///
/// 调用方责任：必须已持有该会话的 `try_acquire_inflight`（与发键同一把锁），GET
/// 取不到锁时跳过（不结算）。返回 `Ok(true)` = 本次确有行被收口。
#[cfg(target_os = "macos")]
pub(super) fn claude_native_closed_settle(st: &RemoteState, sid: &str) -> Result<bool, String> {
    use crate::database::dao::question_attempt;
    let blocking = st
        .store
        .with(|conn| question_attempt::session_blocking_attempts(conn, sid))?;
    if blocking.is_empty() {
        return Ok(false);
    }
    let calls = crate::remote::content::claude_closed_question_calls(sid);
    if calls.is_empty() {
        return Ok(false);
    }
    let mut settled = false;
    for (anchor, attempt_id) in blocking {
        let Some(call) = calls.iter().find(|call| {
            questionnaire_anchor(
                &call.questions,
                "claude",
                sid,
                &format!("claude:tool_use:{}", call.id),
            )
            .is_some_and(|native| native == anchor)
        }) else {
            continue;
        };
        // 二次确认：行仍是同一 attempt 的阻断态才收口（CAS 由 DAO 保证）。
        let current = st
            .store
            .with(|conn| question_attempt::attempt_row(conn, sid, &anchor))?;
        if !matches!(
            current,
            Some((ref owner, state)) if *owner == attempt_id && state.blocks_new_attempt()
        ) {
            continue;
        }
        let updated = st.store.with(|conn| {
            question_attempt::settle_attempt_native_closed(
                conn,
                sid,
                &anchor,
                &attempt_id,
                now_millis(),
            )
        })?;
        if updated {
            log::info!(
                "问答旧认领已按原生成功终态收口: session={sid} native={} (tool_use.id 精确配对)",
                call.id
            );
            settled = true;
        }
    }
    Ok(settled)
}

#[cfg(target_os = "macos")]
fn recover_claude_batch_question(st: &RemoteState, sid: &str, pid: u32) -> Option<QuestionScanHit> {
    use crate::inject::{macos_console, question};
    let events = crate::monitor::hook_listener::default_events_dir();
    if !st.injector.requires_bound_target()
        || crate::monitor::hooks::has_pending_clear_for(&events, sid)
    {
        return None;
    }
    let pending = crate::remote::content::claude_live_pending(sid, pid)?;
    if pending.questions.len() < 2
        || !claude_recovery_watermark_allows(st, sid, pending.timestamp_ms)
    {
        return None;
    }
    let _scope = macos_console::ScopedScreenTarget::begin();
    let lines = (st.screen_probe)(sid, pid)?;
    macos_console::ScreenReadTarget::current(pid)?;

    let mut matched = pending
        .questions
        .iter()
        .enumerate()
        .filter(|(index, item)| {
            question::heading_matches("claude", &lines, &pending.questions, *index, &item.question)
                && question::dialect_option_view("claude", &lines, item).is_some_and(|view| {
                    view.options
                        .iter()
                        .all(|(_, _, checked)| checked.is_some() == item.multi_select)
                })
        });

    let (index, _) = matched.next()?;
    // 现有阶段机要求从首题开始，不能在后续题或 Review 签发可提交锚点。
    if index != 0
        || matched.next().is_some()
        || crate::monitor::hooks::has_pending_clear_for(&events, sid)
    {
        return None;
    }
    let instance = format!("claude:tool_use:{}", pending.id);
    if !claude_recovered_instance_matches(st, sid, pid, &instance, &pending.questions)
        || !crate::monitor::hooks::record_quiet_question_recovery(
            crate::monitor::hooks::GenerationProof {
                tool: "claude".into(),
                session_id: sid.to_owned(),
                source: "scan".into(),
                instance_id: instance.clone(),
            },
            &pending.retired,
        )
    {
        return None;
    }
    Some(QuestionScanHit {
        questions: pending.questions,
        source: "scan",
        instance: Some(instance),
        native_ok: true,
    })
}

/// 问答扫描内核（同步，spawn_blocking 内调用；返回 None = 问答不在场，不给存在性
/// 预言机之外的信息）。双通道 + 隔离的完整口径见上方端点契约注释。
fn question_scan_sync(
    st: &Arc<RemoteState>,
    session_id: &str,
    mode: FreshSessionMode,
) -> QuestionScanOutcome {
    let snapshot = (st.fresh_session_snapshot)(mode);
    // B4 终审：降级快照（补扫超时/上次超时产物）不得作为「问答在场」或「发键依据」。
    if snapshot.degraded {
        return QuestionScanOutcome::Degraded;
    }
    let mut matching = snapshot
        .data
        .sessions
        .into_iter()
        .filter(|s| s.id == session_id);
    let Some(session) = matching.next() else {
        return QuestionScanOutcome::NotPresent;
    };
    if matching.next().is_some() {
        return QuestionScanOutcome::NotPresent;
    }
    let tool = session.agent_type.tool_id().to_string();
    // 硬约束①：审批等待标记在场 → 问答卡不可用（审批会话的键位面只有审批端点承载）
    let approval_marked = st
        .store
        .with(|conn| crate::database::dao::approval_wait::has(conn, &tool, session_id));
    if approval_marked {
        return QuestionScanOutcome::NotPresent;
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
                return QuestionScanOutcome::NotPresent;
            }
        }
    }
    // 通道 A（主）：hook 问题标记——载荷优先取标记 payload（30s TTL 事件文件已被
    // 覆盖写，payload 是标记写入时刻的定格，读它免竞态）
    let marked = st
        .store
        .with(|conn| {
            crate::database::dao::question_wait::instance_payload_of(conn, &tool, session_id)
        })
        .and_then(|(instance, payload)| {
            Some(QuestionScanHit {
                questions: crate::inject::question::parse_questions(&payload)?,
                source: "mark",
                instance: Some(instance),
                native_ok: true,
            })
        });
    #[cfg(target_os = "macos")]
    if tool == "claude"
        && !marked
            .as_ref()
            .and_then(|hit| hit.instance.as_deref())
            .is_some_and(|id| {
                crate::monitor::hooks::generation_proof_matches(&tool, session_id, "mark", id)
            })
    {
        if let Some(hit) = recover_claude_batch_question(st, session_id, session.pid) {
            return QuestionScanOutcome::Hit(session, hit);
        }
    }
    if let Some(hit) = marked {
        return QuestionScanOutcome::Hit(session, hit);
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
    let page = match (st.message_source)(&tool, session_id, QUESTION_SCAN_TAIL_LIMIT) {
        Ok(page) => page,
        Err(_) => return QuestionScanOutcome::NotPresent,
    };
    let Some(last) = pending_question_tail_index(&page.messages) else {
        return QuestionScanOutcome::NotPresent;
    };
    // 形态判据（工具名只作日志线索——codex/openclaw 等改名不影响接住）
    log::debug!(
        "问答通道 B 形态命中: tool={:?}（工具名不参与判据）",
        page.messages[last].tool_name
    );
    let Some(qs) = page.messages[last]
        .tool_args
        .as_deref()
        .and_then(crate::inject::question::parse_questions)
    else {
        return QuestionScanOutcome::NotPresent;
    };
    // 会话尾部事件的**原生身份**：Claude tool_use.id / OpenCode part id /
    // Kimi toolCallId（content 映射层附着）。缺失 = 无实例证据，不下发 anchor。
    let instance = page.messages[last].event_id.clone();
    // round 6：通道 B 仅在原始记录正向核验出当前待答实例时登记绑定证明；
    // 读路径**绝不**解除 ClearBlocked（record_generation_proof_bound 拒绝覆盖阻断态）。
    let native_id = crate::remote::content::native_pending_question_evidence(
        tool.as_str(),
        session_id,
        QUESTION_SCAN_TAIL_LIMIT,
    );
    if let (Some(ref id), Some(ref verified)) = (&instance, &native_id) {
        if id == verified {
            crate::monitor::hooks::record_generation_proof_bound(
                crate::monitor::hooks::GenerationProof {
                    tool: tool.clone(),
                    session_id: session_id.to_string(),
                    source: "scan".to_string(),
                    instance_id: id.clone(),
                },
            );
        }
    }
    QuestionScanOutcome::Hit(
        session,
        QuestionScanHit {
            questions: qs,
            source: "scan",
            instance: instance.clone(),
            native_ok: instance
                .as_deref()
                .is_some_and(|instance| native_id.as_deref() == Some(instance)),
        },
    )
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

pub async fn session_question_submit_batch(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Json(req): Json<crate::inject::question::BatchSubmitRequest>,
) -> Response {
    session_question_submit_batch_in(
        st,
        headers,
        req,
        crate::monitor::hook_listener::default_events_dir(),
    )
    .await
}

pub(super) async fn session_question_submit_batch_in(
    st: Arc<RemoteState>,
    headers: axum::http::HeaderMap,
    req: crate::inject::question::BatchSubmitRequest,
    events_dir: std::path::PathBuf,
) -> Response {
    if req.session_id.trim().is_empty() || req.answers.is_empty() {
        return bad_request();
    }
    let Some((device_id, device_name)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    let worker = st.clone();
    let sid = req.session_id.trim().to_string();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
    let total = req.answers.len();
    let progress = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let worker_progress = progress.clone();
    // 【第十二轮 C2】**每请求**投递账本：随请求创建，共享给执行器与超时分支；
    // 跨会话不污染。超时分支用其 fact 判定是否有未决/已发生写。
    let write_ledger = std::sync::Arc::new(crate::inject::question::BatchWriteLedger::default());
    // 【第十四轮 C1 + T7 P1】**worker 在途**与**实际写入未决**必须区分：
    // - 这里只标记「工作线程尚未结算」（work_inflight），供超时分支判断「排队的
    //   worker 还在跑」；
    // - 实际写入事实由执行器在真正写调用前 mark_inflight、写前零写回落
    //   DefinitelyUnsent、写后 unknown 升 PossiblyWritten。
    // 若在这里直接 mark_inflight，则「首次屏读暂不可用即停」的确定零写会被
    // 永久报成 possibly_delivered 并锁住问卷。
    write_ledger.mark_work_inflight();
    // 【1A fix】服务端生成的短 trace id（进程内序号 + 时间低位）：同一 id 贯穿
    // claim busy/early return/worker 终局/HTTP timeout 的阶段日志；不输出客户端
    // 未约束的 attempt_id，也不输出 sid。
    static BATCH_TRACE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let trace_seq = BATCH_TRACE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let trace_id = format!(
        "tr-{:x}-{:x}",
        now_millis().rem_euclid(0x1_0000_0000),
        trace_seq
    );
    let trace_id_for_timeout = trace_id.clone();
    let ledger_for_task = write_ledger.clone();
    let task = tokio::task::spawn_blocking(move || {
        use crate::inject::question::{BatchSubmitResponse, BatchSubmitStatus};
        #[cfg(target_os = "macos")]
        let _target_scope = crate::inject::macos_console::ScopedScreenTarget::begin();
        let rejected = |status, reason: &str| {
            // 【T7 P1】所有写前拒绝/停住出口统一结算 worker（零写），HTTP 超时
            // 分支据此不再把这些可恢复路径报成 possibly_delivered。
            ledger_for_task.mark_work_settled();
            // 【1A fix】early return 同样落服务端 trace + 脱敏阶段快照
            log::debug!(
                "batch-submit stages trace={trace_id} rejected reason={reason} stages={:?}",
                ledger_for_task.stage_snapshot()
            );
            BatchSubmitResponse {
                status,
                completed_count: 0,
                total_count: req.answers.len(),
                stopped_at_index: None,
                reason_code: Some(reason.to_string()),
                // 【第十轮 I2】拒绝在写动作之前 → 确定未写。
                delivery_status: Some(
                    crate::inject::question::BatchDeliveryStatus::DefinitelyUnsent,
                ),
                screen: None,
            }
        };
        let Some(_guard) = crate::inject::queue::try_acquire_inflight(&sid) else {
            return rejected(BatchSubmitStatus::Stopped, "delivery_busy");
        };
        // B4 终审：强制新鲜扫描（Forced 模式）——批量提交前的扫描必须由本次请求
        // 之后启动，禁用 ≤2s 缓存快照；降级快照直接按 unavailable 零发键处理。
        let (session, hit) = match question_scan_sync(&worker, &sid, FreshSessionMode::Forced) {
            QuestionScanOutcome::Hit(session, hit) => (session, hit),
            QuestionScanOutcome::Degraded => {
                return rejected(BatchSubmitStatus::Unavailable, "fresh_scan_unavailable")
            }
            QuestionScanOutcome::NotPresent => {
                return rejected(BatchSubmitStatus::Rejected, "anchor_unverifiable")
            }
        };
        let tool = session.agent_type.tool_id();
        // **原生成功终态收口**（与 GET 同一可信宿主阶段、同一把会话 in-flight 锁）：
        // 旧认领行的问卷在 Claude 原生转写里已有精确成功 tool_result → `native_closed`
        // 解除会话阻断；同锚仍不可再认领，因此这里只是让**新卷**可正常认领。
        #[cfg(target_os = "macos")]
        if tool == "claude" {
            match claude_native_closed_settle(&worker, &sid) {
                Ok(_) => {}
                Err(error) => {
                    log::warn!("原生终态收口读取失败（保持阻断，不再尝试）: {error}");
                }
            }
        }
        if !matches!(tool, "claude" | "opencode" | "kimi") {
            return rejected(BatchSubmitStatus::Rejected, "unsupported_tool");
        }
        // 实例身份来自本次强制新鲜扫描（通道 A 的标记 instance / 通道 B 的原生事件 id）。
        let Some(instance) = hit.instance.clone() else {
            return rejected(BatchSubmitStatus::Rejected, "anchor_unverifiable");
        };
        // round 5 Critical 1：代际证明必须绑定到本次现算的 (tool, session, source, instance)。
        // 旧 hook 幂等重放不会建立新代际，拿不到匹配证明 → generation_unproven。
        if !hit.native_ok
            || !crate::monitor::hooks::generation_proof_matches(tool, &sid, hit.source, &instance)
        {
            return rejected(BatchSubmitStatus::Rejected, "generation_unproven");
        }
        let Some(anchor) = questionnaire_anchor(&hit.questions, tool, &sid, &instance) else {
            return rejected(BatchSubmitStatus::Rejected, "anchor_unverifiable");
        };
        // 客户端提交的锚点必须与锁内现算一致（防过期/换实例后旧锚点重放）。
        if req.questionnaire_anchor.trim() != anchor || req.question_id.trim() != anchor {
            return rejected(BatchSubmitStatus::Rejected, "anchor_mismatch");
        }
        // 选项 A：macOS 无回车自由文本未交付；OpenCode 批量自由文本也后置。二者
        // 必须在任何文本/按键之前停住并明确指向终端。
        let free_text_requested = req.answers.iter().any(|answer| {
            answer.free_text.as_deref().is_some_and(|text| {
                // macOS 在任何按键前拒绝正文。不能先 trim，换行仍可能进入草稿阶段。
                if cfg!(target_os = "macos") {
                    !text.is_empty()
                } else {
                    !text.trim().is_empty()
                }
            })
        });
        let batch_draft_available = if !free_text_requested {
            true
        } else {
            #[cfg(target_os = "macos")]
            {
                crate::inject::question::macos_claude_batch_draft_supported(
                    &worker,
                    tool,
                    &sid,
                    session.pid,
                )
            }
            #[cfg(not(target_os = "macos"))]
            {
                tool != "opencode"
            }
        };
        if !batch_draft_available {
            // 「停住」而非「拒绝整卷」：这是能力面未交付，用户在终端补文本后仍可
            // 重新提交，故按 stopped 回执并指明原因。
            return rejected(BatchSubmitStatus::Stopped, "terminal_input_required");
        }
        // 【P1 宿主原子 attempt 认领】锚点已与锁内现算一致；此处按 (session, anchor)
        // 原子认领投递权。并发/在途/重启未结算 → 直接拒绝（B 不得覆盖 A、也不得
        // 用 busy 回执清 A 的记录——认领与结算都是 attempt_id 条件更新）。
        let attempt_id = if req.attempt_id.trim().is_empty() {
            format!("srv-{}-{}", std::process::id(), now_millis())
        } else {
            req.attempt_id.trim().to_string()
        };
        let claim = worker.store.with(|conn| {
            // DAO 同时检查会话级未决记录，因此 Hook 到达引起的换锚也不能重投。
            crate::database::dao::question_attempt::claim_attempt(
                conn,
                &sid,
                &anchor,
                &attempt_id,
                now_millis(),
            )
        });
        match claim {
            Ok(crate::database::dao::question_attempt::AttemptClaim::Claimed) => {
                // 【1A】认领成功即记 ClaimBind 阶段（仅枚举；供同请求定位）
                ledger_for_task.record_stage(
                    crate::inject::delivery_facts::DeliveryStage::ClaimBind,
                    crate::inject::delivery_facts::StageOutcome::Ok,
                );
            }
            Ok(crate::database::dao::question_attempt::AttemptClaim::Busy { .. }) => {
                ledger_for_task.record_stage(
                    crate::inject::delivery_facts::DeliveryStage::ClaimBind,
                    crate::inject::delivery_facts::StageOutcome::ZeroWrite,
                );
                // 他人 attempt 在途/未结算（含进程重启遗留）：零 POST，且**不得**
                // 触碰对方的认领记录（不再按回执清 hold）。
                return rejected(BatchSubmitStatus::Stopped, "submission_pending");
            }
            Err(error) => {
                // 认领状态读不明 → 保守拒绝（不放行）。
                log::warn!("问答投递认领不可用，保守拒绝: {error}");
                return rejected(BatchSubmitStatus::Stopped, "clear_gate_unavailable");
            }
        }
        let settle_ledger = ledger_for_task.clone();
        let response = crate::inject::question::execute_batch_submit(
            &worker,
            tool,
            session.pid,
            &req,
            &anchor,
            &hit.questions,
            (&instance, deadline, &worker_progress, ledger_for_task),
            &events_dir,
            hit.source,
        );
        // 【P1】宿主 attempt 结算（三态）：只有**本次** attempt 能推进自己的认领。
        // - submitted / 明确零写 → verified / definite_unsent（解除阻断）；
        // - 其余（possibly / 超时 / 未分类）→ possibly（**继续阻断**所有新
        //   attempt：跨设备、旧客户端、重启都不能靠刷新重放）。
        use crate::database::dao::question_attempt::AttemptState;
        let settle_state = match response.status {
            BatchSubmitStatus::Submitted => AttemptState::Verified,
            _ => match response.delivery_status {
                Some(crate::inject::question::BatchDeliveryStatus::DefinitelyUnsent) => {
                    AttemptState::DefiniteUnsent
                }
                // PossiblyDelivered / Verified（写入全部完成但停止）→ 仍需人工核对，
                // 不得当作可安全重试；Verified 且 status=Submitted 已在上分支。
                _ => AttemptState::Possibly,
            },
        };
        let settle = worker.store.with(|conn| {
            crate::database::dao::question_attempt::settle_attempt(
                conn,
                &sid,
                &anchor,
                &attempt_id,
                settle_state,
                now_millis(),
            )
        });
        // **CAS 结果必须显式处理**（P1）：`Ok(false)` = 该行已不再是本 attempt 的
        // inflight（被并发收敛）。此时回执若仍宣称 definite_unsent/submitted，
        // 客户端会清 hold 并重试（submitted 还会清草稿）——必须读回权威状态，
        // 且**状态与账本一致**：非宿主确证终态时，status 也降为 stopped。
        let mut response = response;
        let settle_result_for_flag = match &settle {
            Ok(true) => Ok(true),
            Ok(false) => Ok(false),
            Err(_) => Err(()),
        };
        match settle {
            Ok(true) => {}
            Ok(false) => {
                let authoritative = worker.store.with(|conn| {
                    crate::database::dao::question_attempt::attempt_state_by_id(
                        conn,
                        &sid,
                        &anchor,
                        &attempt_id,
                    )
                });
                let authoritative = match authoritative {
                    Ok(Some(state)) => Some(state),
                    Ok(None) => None,
                    Err(error) => {
                        log::warn!("问答投递认领状态读回失败: {error}");
                        None
                    }
                };
                log::warn!(
                    "问答投递认领结算 CAS 未命中（状态已被并发收敛），回执按权威状态保守修正: {:?}",
                    authoritative
                );
                use crate::database::dao::question_attempt::AttemptState as St;
                // 只有宿主确证「该 attempt 已 definite_unsent」才允许回
                // definitely_unsent；其余（verified/possibly/unknown）一律按
                // 可能已投递处理（客户端保持 hold，重放被宿主账本继续拦）。
                match authoritative {
                    Some(St::DefiniteUnsent) => {}
                    Some(St::Verified) => {
                        // 宿主确证已提交：保留 submitted（客户端清 hold 正确）。
                    }
                    _ => {
                        // 未知/possibly/inflight：状态与投递事实都必须降级，
                        // 不得让前端据 submitted/definitely_unsent 清 hold。
                        response.delivery_status =
                            Some(crate::inject::question::BatchDeliveryStatus::PossiblyDelivered);
                        if response.status == BatchSubmitStatus::Submitted {
                            response.status = BatchSubmitStatus::Stopped;
                            response.reason_code = Some("delivery_uncertain".to_string());
                        }
                    }
                }
            }
            Err(error) => {
                log::warn!("问答投递认领结算失败（保持未结算，后续保守）: {error}");
                response.delivery_status =
                    Some(crate::inject::question::BatchDeliveryStatus::PossiblyDelivered);
                if response.status == BatchSubmitStatus::Submitted {
                    response.status = BatchSubmitStatus::Stopped;
                    response.reason_code = Some("delivery_uncertain".to_string());
                }
            }
        }
        // **仅当宿主账本已成功结算**才标记 worker 已结算（P1）：否则超时分支会凭
        // 内存账本报零写/possibly，与持久事实不一致。失败路径保持「在途」，
        // 超时分支据此保守报 possibly（不会清 hold）。
        let settled_ok = matches!(settle_result_for_flag, Ok(true));
        if settled_ok {
            settle_ledger.mark_work_settled();
        } else {
            log::warn!("问答投递认领未在宿主账本结算，worker 标记保持在途（超时分支保守）");
        }
        if matches!(
            response.status,
            BatchSubmitStatus::Submitted | BatchSubmitStatus::Stopped
        ) {
            endpoint_audit(
                &worker,
                &device_id,
                &device_name,
                tool,
                &sid,
                "batch-submit",
                "answer",
                "attempted",
            );
        }
        // 【1A fix】终局阶段快照（脱敏：仅服务端 trace + 枚举/计数）：供 1B 用同一
        // trace id 在日志中定位本次请求的 ClaimBind→FinalScript→Review 链。
        log::debug!(
            "batch-submit stages trace={trace_id} status={:?} delivery={:?} stages={:?}",
            response.status,
            response.delivery_status,
            settle_ledger.stage_snapshot()
        );
        response
    });
    match tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), task).await {
        Ok(Ok(response)) => json_no_store(
            StatusCode::OK,
            serde_json::to_value(response).unwrap_or_default(),
        ),
        Ok(Err(_)) => json_no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({"error":"internal"}),
        ),
        Err(_) => {
            let completed = progress
                .load(std::sync::atomic::Ordering::Relaxed)
                .min(total);
            // 【第十二轮 C2 + T7 P1】超时期间判据 = **实际写入事实**：
            // - 已有真实写/部分写（Written/PossiblyWritten）→ possibly_delivered；
            // - worker 仍在途且尚未出现零写回落（fact=InFlight）→ 可能写到一半，
            //   同样 possibly_delivered；
            // - worker 仍在途但 fact 已回落 DefinitelyUnsent（写前明确零写停住，
            //   只是 HTTP 超时抢在结算前）→ 不得报 possibly；
            // - worker 已结算且零写 → definitely_unsent（可安全重试）。
            let wrote = match write_ledger.fact() {
                crate::inject::question::BatchWriteFact::Written
                | crate::inject::question::BatchWriteFact::PossiblyWritten => true,
                crate::inject::question::BatchWriteFact::InFlight => true,
                crate::inject::question::BatchWriteFact::DefinitelyUnsent => {
                    // 线程仍在途但尚未发生写：保守按「可能」处理（写入可能在任何
                    // 时刻开始）；只有已结算的零写才敢报 definitely_unsent。
                    write_ledger.work_inflight()
                }
            };
            let (reason, delivery) = if wrote {
                ("possibly_delivered", "possibly_delivered")
            } else {
                ("deadline_exceeded", "definitely_unsent")
            };
            // 【1A】超时终局同样输出脱敏阶段快照（worker 可能仍在途；快照为当下值）
            log::debug!(
                "batch-submit stages trace={trace_id_for_timeout} timeout fact={:?} stages={:?}",
                write_ledger.fact(),
                write_ledger.stage_snapshot()
            );
            json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status":"stopped", "completedCount": completed, "totalCount": total,
                    "stoppedAtIndex": Some(completed.min(total - 1)),
                    "reasonCode": reason, "deliveryStatus": delivery, "screen": null
                }),
            )
        }
    }
}

/// 测试缝：暴露生产同一锚点算法，供重启旧锚回归构造真实锚。
#[cfg(test)]
pub(crate) fn questionnaire_anchor_for_test(
    questions: &[crate::inject::question::Question],
    tool: &str,
    sid: &str,
    instance: &str,
) -> String {
    questionnaire_anchor(questions, tool, sid, instance).unwrap_or_default()
}

fn questionnaire_anchor(
    questions: &[crate::inject::question::Question],
    tool: &str,
    sid: &str,
    instance: &str,
) -> Option<String> {
    if questions.is_empty() {
        return None;
    }
    let value: Vec<_> = questions.iter().map(|q| serde_json::json!({
        "header": q.header, "question": q.question, "multiSelect": q.multi_select,
        "options": q.options.iter().map(|o| serde_json::json!({"label": o.label, "description": o.description})).collect::<Vec<_>>()
    })).collect();
    let bytes = serde_json::to_vec(&(tool, sid, instance, value)).ok()?;
    Some(
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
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
    let probe_st = st.clone();
    let scan_sid = sid.clone();
    let scan = match tokio::task::spawn_blocking(move || {
        question_scan_sync(&probe_st, &scan_sid, FreshSessionMode::Cached)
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
    let (questions, source, tool_id, session_pid, instance, native_ok) = match scan {
        QuestionScanOutcome::Hit(session, hit) => (
            hit.questions,
            hit.source,
            session.agent_type.tool_id().to_string(),
            Some(session.pid),
            hit.instance,
            hit.native_ok,
        ),
        QuestionScanOutcome::NotPresent | QuestionScanOutcome::Degraded => {
            (Vec::new(), "", String::new(), None, None, false)
        }
    };
    // **锚点统一**：`(tool, sid, 原生实例, questions_hash)`——GET 与批量 POST 共用
    // 同一入口；没有原生实例（旧存储/无法取证）→ 不下发 anchor，前端只读。
    // round 4 Critical 1：重启后旧 DB 行本身**不是**当前代际证明——若本进程尚未
    // 用新鲜事件提交过该会话的问卷代际，则不签发可写锚点（前端渲染只读卡）；
    // 扫描线程成功落库当前代际后由 record_generation_proof 解锁。
    let generation_proven = native_ok
        && instance.as_deref().is_some_and(|instance| {
            crate::monitor::hooks::generation_proof_matches(&tool_id, &sid, source, instance)
        });
    let anchor = if generation_proven {
        instance
            .as_deref()
            .and_then(|instance| questionnaire_anchor(&questions, &tool_id, &sid, instance))
    } else {
        None
    };
    let batch_supported =
        matches!(tool_id.as_str(), "claude" | "opencode" | "kimi") && anchor.is_some();
    // **原生成功终态收口（GET 可信宿主阶段）**：与批量 POST 同一把会话 in-flight
    // 锁——拿不到锁（有投递进行中）就跳过，不结算、不发键。
    //
    // 结案依据是**已确认的 Claude 会话身份**（快照里唯一、tool=claude），而不是
    // 「本次有新卷命中」：没有新卷时旧认领行同样必须能收口，否则原生成功结果会
    // 先滑出有界尾窗、之后再无证据（GET 只在挂载/跃迁/刷新时触发，恢复时机 =
    // 下一次 GET；不轮询、不改公共 pending 字符串）。
    #[cfg(target_os = "macos")]
    {
        let settle_st = st.clone();
        let settle_sid = sid.clone();
        let settle_tool = tool_id.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let is_claude_session = if settle_tool.is_empty() {
                // 无新卷：只按快照做**身份确认**（唯一会话且 tool_id=claude），
                // 不读取任何其它会话的原生证据。
                let snapshot = (settle_st.fresh_session_snapshot)(
                    crate::remote::server::FreshSessionMode::Cached,
                );
                if snapshot.degraded {
                    return;
                }
                let mut matching = snapshot
                    .data
                    .sessions
                    .into_iter()
                    .filter(|session| session.id == settle_sid);
                let Some(session) = matching.next() else {
                    return;
                };
                if matching.next().is_some() || session.agent_type.tool_id() != "claude" {
                    return;
                }
                true
            } else {
                settle_tool == "claude"
            };
            if !is_claude_session {
                return;
            }
            let Some(_guard) = crate::inject::queue::try_acquire_inflight(&settle_sid) else {
                return;
            };
            if let Err(error) = claude_native_closed_settle(&settle_st, &settle_sid) {
                log::warn!("问答原生终态收口读取失败（保持阻断）: {error}");
            }
        })
        .await;
    }
    // 只读查询：当前问卷实例是否存在阻断性的投递认领（inflight/possibly）。
    // 读失败 → 保守按 "unknown" 上报（前端同样锁定，不当作空闲）。
    // 判据与公共契约**原样不变**：收口只发生在上面持锁的可信阶段，此处照实报告。
    // **同一数据库快照**（1B fix5 · 任务 3a）：`submissionPending` 与 `claimability`
    // 必须来自**同一次** `store.with` 调用——分两次查数据库可能在同一 GET 里拼出
    // 互相矛盾的组合（如 pending=null 但 claimable=false，或反之）。
    let (submit_pending_state, claimability): (Option<String>, Option<&'static str>) = match anchor
        .as_deref()
    {
        None => (None, None),
        Some(anchor_str) => {
            use crate::database::dao::question_attempt;
            let (pending_state, claimability) = st.store.with(|conn| {
                let pending = if tool_id == "claude" {
                    question_attempt::session_blocking_attempt(conn, &sid)
                        .map(|pending| pending.map(|(_, owner)| owner))
                } else {
                    question_attempt::blocking_attempt(conn, &sid, anchor_str)
                };
                let claimability = question_attempt::attempt_claimability(conn, &sid, anchor_str);
                (pending, claimability)
            });
            let pending_state = match pending_state {
                Ok(Some(_)) => Some("pending".to_string()),
                Ok(None) => None,
                // 读错：如实申报不确定（前端按锁定处理）。
                Err(_) => Some("unknown".to_string()),
            };
            (pending_state, Some(claimability.as_str()))
        }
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
    let free_text_supported =
        crate::inject::question::free_text_supported(&tool_id) && !cfg!(target_os = "macos");
    // **批量自由文本能力位**（Minor 1）：批量提交的 freeText 字段在 macOS 与
    // OpenCode 上恒被端点前截（见 `session_question_submit_batch` 的
    // `terminal_input_required` 分支）——前端批量卡据此**填写前**直接提示终端
    // 作答，不渲染必然被拒的输入框。批量族 = claude/opencode/kimi（见上方
    // `batch_supported`），故此处按「族内 ∧ 非 opencode ∧ 非 macOS」判定。
    // 单题 `freeText` 旗标语义不变。
    #[cfg(not(target_os = "macos"))]
    let batch_free_text_supported = matches!(tool_id.as_str(), "claude" | "kimi");
    #[cfg(target_os = "macos")]
    let batch_draft_available = Arc::new(std::sync::atomic::AtomicBool::new(false));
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
    let probe_available = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let screen_snapshot = match session_pid {
        Some(pid) if !questions.is_empty() => {
            let snapshot_supported =
                matches!(tool_id.as_str(), "claude" | "opencode" | "kimi" | "codex");
            if !snapshot_supported {
                None
            } else {
                let st2 = st.clone();
                let tool2 = tool_id.clone();
                let probe_available = probe_available.clone();
                #[cfg(target_os = "macos")]
                let draft_supported = batch_draft_available.clone();
                tokio::task::spawn_blocking(move || {
                    #[cfg(target_os = "macos")]
                    let _scope = crate::inject::macos_console::ScopedScreenTarget::begin();
                    (st2.screen_probe)(&tool2, pid).and_then(|lines| {
                        probe_available.store(true, std::sync::atomic::Ordering::Relaxed);
                        #[cfg(target_os = "macos")]
                        if tool2 == "claude" && crate::inject::macos_console::ScreenReadTarget::current(pid)
                            .is_some_and(|target| st2.injector.supports_bound_question_draft(&target))
                        {
                            draft_supported.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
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
                                    // 屏幕原文（含用户终端全部可见内容）不得进日志：
                                    // 只报行数/非空行数 + 内容哈希（不可逆摘要）。
                                    let (non_empty, hash) = screen_fingerprint(&lines);
                                    log::info!(
                                        "[question-screen] GET pid={pid} rows={} nonEmpty={non_empty} \
                                         screen_sha256={hash} → 解析失败（多选锚/单选结构判据均未命中）",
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
    #[cfg(target_os = "macos")]
    let batch_free_text_supported =
        batch_draft_available.load(std::sync::atomic::Ordering::Relaxed);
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
            // 批量自由作答取实际宿主能力，与单题 `freeText` 旗标独立。
            "batchFreeTextSupported": batch_free_text_supported,
            // **投递认领状态**（P1：跨设备/旧客户端/重启都能看到同一阻断）：
            // - "inflight"/"possibly" → 前端保持锁定，只提示终端核对；
            // - null = 空闲或已确证终态。**不是解锁凭据**：GET 只读，不结算。
            "submissionPending": submit_pending_state,
            // **可认领权威事实**："claimable" / "blocked" / "anchor_settled" / "unknown"。
            // 与宿主认领契约同源；null = 无锚（只读卡）。
            "claimability": claimability,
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
            "screenProbeAvailable": probe_available.load(std::sync::atomic::Ordering::Relaxed),
            "batchSupported": batch_supported,
            "questionId": anchor,
            "questionnaireAnchor": anchor,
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
    session_question_answer_in(
        st,
        headers,
        req,
        crate::monitor::hook_listener::default_events_dir(),
    )
    .await
}

/// 问答应答的**请求级 events 目录注入入口**（与 `session_question_submit_batch_in`
/// 同款纪律）：首检、逐键写前闸与 Clear 判据全部消费本参数。
///
/// 测试用它把「生产磁盘判据」重定向到用例自己的 tempdir——**不设置任何进程级
/// 全局状态**，并行用例之间零串扰（此前 `ScopedEventsDir` 的进程级 override 会在
/// 并行测试间互相踩踏，且其 `cfg(test)` 代码随 helper bin 的测试编译单元编译时
/// 暴露为 dead_code）。生产路由恒传 `default_events_dir()`。
pub(super) async fn session_question_answer_in(
    st: Arc<RemoteState>,
    headers: axum::http::HeaderMap,
    req: SessionQuestionAnswerReq,
    events_dir: std::path::PathBuf,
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
    if cfg!(target_os = "macos") && action == crate::inject::question::AnswerAction::FreeText {
        return json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({ "status": "held", "error": "terminal_input_required" }),
        );
    }
    // 会话查找 + 双通道复核 + 序列构造（一个 spawn_blocking；锁纪律同 approve）
    // 止血门拒绝臂的审计摘要要 `req.index`（Copy），而 `req` 整体被 move 进闭包——
    // 闭包前备份一份
    let answer_index = req.index;
    let probe_st = st.clone();
    let probe_sid = sid.clone();
    let lookup = match tokio::task::spawn_blocking(move || {
        let (session, hit) =
            match question_scan_sync(&probe_st, &probe_sid, FreshSessionMode::Cached) {
                QuestionScanOutcome::Hit(session, hit) => (session, hit),
                QuestionScanOutcome::NotPresent | QuestionScanOutcome::Degraded => {
                    return Err("no_question")
                }
            };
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
        // 迁移后的三家多题形态一律走整卷批量；旧逐题端点不携带问卷实例身份，
        // **无条件**拒绝（与批量门是否可用解耦），永久防旁路。Codex 与单题路径保留。
        if multi_question && matches!(tool_id, "claude" | "opencode" | "kimi") {
            return Err("tool_readonly");
        }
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
        // 锁内完整有序题面比对基准（题干/多选题形态/选项顺序）。
        let locked_questions_for_check = hit.questions.clone();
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
            hit.instance,
            locked_questions_for_check,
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
        hit_instance,
        locked_questions_for_check,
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
    // 【T12 Important 3】锁外扫描只给"初步实例标识"；迁移三家（claude/opencode/kimi）
    // 在**拿到 inflight 之后、分派之前**必须 Forced 复扫同一实例、同目标、且当前
    // 仍是真单题——否则旧动作可能写到两步之间换成的新卷（cancel 也是 Esc 写）。
    // Codex 与稳定单题保留原路径（零新增扫描）。
    let rescan_sid = answer_sid.clone();
    let rescan_tool = tool_for_dispatch.clone();
    let rescan_state = probe_st2.clone();
    let lock_scan_needed = matches!(rescan_tool.as_str(), "claude" | "opencode" | "kimi");
    let expected_question_for_check = expected_question.clone();
    // 锁内比对的完整有序题面（初检扫描的题目结构克隆）。
    let expected_questions = locked_questions_for_check.clone();
    let attempt = tokio::task::spawn_blocking(move || {
        let _guard = crate::inject::queue::try_acquire_inflight(&answer_sid)?;
        // 锁内复扫得到的实例身份（非迁移三家时 None → 闸门不启用）。
        let mut gate_identity: Option<(String, String, String)> = None;
        if lock_scan_needed {
            let (locked_session, locked_hit) =
                match question_scan_sync(&rescan_state, &rescan_sid, FreshSessionMode::Forced) {
                    QuestionScanOutcome::Hit(session, hit) => (session, hit),
                    // 复扫失败/不在场 → 首键前拒绝（含 cancel：不得向未知卷写 Esc）。
                    QuestionScanOutcome::NotPresent | QuestionScanOutcome::Degraded => {
                        return Some(QuestionDispatch::AnyRefused(
                            "question_mismatch".to_string(),
                        ));
                    }
                };
            if locked_session.pid != pid
                || locked_session.agent_type.tool_id() != rescan_tool.as_str()
            {
                return Some(QuestionDispatch::AnyRefused("target_changed".to_string()));
            }
            // 当前必须仍是**同一内容、同一实例、真单题**（迁移三家多题一律走批量）。
            //
            // **不得 None == None 放行**（T12 P1）：锁内必须拿到**非空实例 id**
            // 且 `native_ok`（严格原生读取正向核验为当前待答）；初检实例 id 必须
            // 非空且与锁内一致。缺实例/终态/读错 → 零键拒绝。
            let locked_instance = locked_hit.instance.as_deref().unwrap_or("").trim();
            let first_instance = hit_instance.as_deref().unwrap_or("").trim();
            // 完整**有序**题面一致：题数 + 逐题题干 + 逐题 multi_select + 当前题
            // 选项**按屏上顺序**的标签序列（同题改选项/改顺序/改勾选形态都必须
            // 识别为换卷；排序后比较会漏掉顺序变更）。
            let same_payload =
                locked_hit.questions.len() == expected_questions.len()
                    && locked_hit
                        .questions
                        .iter()
                        .zip(expected_questions.iter())
                        .all(|(got, want)| {
                            // 完整有序 Question：题干 + header + 多选题形态 + 选项
                            // （label 与 description，按屏上顺序）。
                            got.question == want.question
                                && got.header == want.header
                                && got.multi_select == want.multi_select
                                && got.options.len() == want.options.len()
                                && got.options.iter().zip(want.options.iter()).all(|(a, b)| {
                                    a.label == b.label && a.description == b.description
                                })
                        });
            // **所有迁移三家**都要求：实例 id 非空、前后一致、且当前话语义正向
            // 证明仍待答——绝不 None == None 放行（终态/读错/纯文本结束必须零键）。
            // - opencode/kimi（wire 消息尾）：`native_ok` = 严格原生读取正向核验；
            // - claude（question_wait_marks）：除 mark 行外还要求**当前代际证明**
            //   （generation_proof_matches 命中同一 tool/session/mark/instance）——
            //   仅有陈旧 mark 行、终态后未清的场景不得放行。
            let strict_wire = matches!(rescan_tool.as_str(), "opencode" | "kimi");
            let current_pending_proof = if strict_wire {
                locked_hit.native_ok
            } else {
                crate::monitor::hooks::generation_proof_matches(
                    rescan_tool.as_str(),
                    &rescan_sid,
                    locked_hit.source,
                    locked_instance,
                )
            };
            let instance_ok = !locked_instance.is_empty()
                && !first_instance.is_empty()
                && locked_instance == first_instance
                && current_pending_proof;
            // **旧单题路径不得绕过批量投递账本**（P1）：同一 (session, anchor) 若
            // 存在阻断态认领（inflight/possibly），旧 /answer 一律零键——否则
            // 批量部分写留下的 possibly 可被旧客户端重放。只读查询，无锁反序。
            // 本次投递的实例身份（供最终闸门身份匹配；取自本次锁内复扫）。
            gate_identity = Some((
                rescan_tool.clone(),
                locked_hit.source.to_string(),
                locked_hit.instance.clone().unwrap_or_default(),
            ));
            // **会话级**账本闸（P1）：旧 /answer 无锚点语义，任一锚上的
            // inflight/possibly 都必须阻止——按会话查，换锚也不得绕开。
            let attempt_gate = worker_attempt_session_block(&rescan_state, &rescan_sid);
            match attempt_gate {
                Ok(false) => {}
                Ok(true) => {
                    return Some(QuestionDispatch::AnyRefused(
                        "submission_pending".to_string(),
                    ));
                }
                Err(_) => {
                    // 账本读不明 → 保守拒绝（不放行）。
                    return Some(QuestionDispatch::AnyRefused(
                        "clear_gate_unavailable".to_string(),
                    ));
                }
            }
            // **首键前待处理 Clear 检查**（与批量发送同一判据）：spool/内存证据
            // 存在即零键（含 cancel 的 Esc）。只读目录，不取 DB，不破坏锁序。
            // 目录来自请求级注入参数（生产 = default_events_dir；测试 = 用例 tempdir）。
            if crate::monitor::hooks::has_pending_clear_for(&events_dir, &rescan_sid) {
                return Some(QuestionDispatch::AnyRefused("clear_pending".to_string()));
            }
            if !instance_ok || !same_payload || locked_hit.questions.len() != 1 {
                return Some(QuestionDispatch::AnyRefused(
                    "question_mismatch".to_string(),
                ));
            }
            // 当前题在锁内是否仍是我们构造序列时的那一题（题干相同）。
            if locked_hit.questions[q_idx_for_dispatch].question != expected_question_for_check {
                return Some(QuestionDispatch::AnyRefused(
                    "question_mismatch".to_string(),
                ));
            }
        }
        // **代际守卫持续到写入**（仅迁移三家）：必须**完整身份匹配**
        // (tool, session, source, instance)——只 writable 会让旧实例的证明锁住
        // 新实例；持有到 dispatch 返回，扫描线程期间无法切换闸门。
        let gate_guard = if let Some((tool_id, source_id, instance_id)) = gate_identity.as_ref() {
            match crate::monitor::hooks::clear_gate_read(&answer_sid) {
                Some(guard)
                    if guard.writable()
                        && guard.proof().is_some_and(|p| {
                            p.tool == *tool_id
                                && p.session_id == answer_sid
                                && p.source == *source_id
                                && p.instance_id == *instance_id
                        }) =>
                {
                    Some(guard)
                }
                Some(guard) if !guard.writable() => {
                    return Some(QuestionDispatch::AnyRefused("clear_pending".to_string()));
                }
                Some(_) => {
                    return Some(QuestionDispatch::AnyRefused("anchor_mismatch".to_string()));
                }
                None => {
                    return Some(QuestionDispatch::AnyRefused(
                        "clear_gate_unavailable".to_string(),
                    ));
                }
            }
        } else {
            None
        };
        // **写前原生实例/目标复核**（P1，wire 工具）：闸门证明可能缓存于等待
        // 平台锁之前；此刻终端可能已进入另一实例。写入前重读一次严格原生证据，
        // 与本次投递实例不一致即零键。
        if matches!(tool_for_dispatch.as_str(), "opencode" | "kimi") {
            let native_now = crate::remote::content::native_pending_question_evidence(
                &tool_for_dispatch,
                &answer_sid,
                QUESTION_SCAN_TAIL_LIMIT,
            );
            let expected_instance = gate_identity
                .as_ref()
                .map(|(_, _, instance)| instance.as_str())
                .unwrap_or("");
            if !expected_instance.is_empty() && native_now.as_deref() != Some(expected_instance) {
                return Some(QuestionDispatch::AnyRefused("anchor_mismatch".to_string()));
            }
        }
        // 逐键写前闸：代为注入器，使代际/Clear 守卫覆盖到每一条真实写入。
        // 目录同源 = 请求级注入参数（首检与写边界读同一份，判别面不分裂）。
        let gated = ClearGatedInjector {
            inner: injector.as_ref(),
            events_dir: events_dir.clone(),
            session_id: answer_sid.clone(),
            native_identity: gate_identity.clone(),
        };
        // **macOS 绑定作用域**（P1）：ScreenReadTarget 的 pin 状态只存在于
        // ScopedScreenTarget 内；若只调 current(pid) 而不先 begin，pin 恒为
        // None → 所有发键被 INJECT_TARGET_DRIFT 拒绝。这里在**同一线程、发键
        // 之前**开作用域，当前频道流上的 read/send 全部共用这一绑定；焦点后
        // 由底层复核目标（不在此处重复）。
        #[cfg(target_os = "macos")]
        let _answer_target_scope = injector
            .requires_bound_target()
            .then(crate::inject::macos_console::ScopedScreenTarget::begin);
        #[cfg(target_os = "macos")]
        if injector.requires_bound_target() {
            let _ = (probe_st2.screen_probe)(&answer_sid, pid);
            if crate::inject::macos_console::ScreenReadTarget::current(pid).is_none() {
                return Some(QuestionDispatch::AnyRefused("target_changed".to_string()));
            }
        }
        let dispatched = dispatch_question_action(
            &probe_st2,
            &tool_for_dispatch,
            pid,
            &spec,
            &gated,
            &sequence,
            free_text.as_deref(),
            &stage_plan,
            &expected_question,
            expected_idx_for_dispatch,
            payload_questions_for_dispatch,
            q_idx_for_dispatch,
        );
        drop(gate_guard);
        Some(dispatched)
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
        QuestionDispatch::AnyRefused(code) => {
            // 锁内复扫在**首键之前**拒绝：零写、零审计（无投递），409 明确原因。
            json_no_store(
                StatusCode::CONFLICT,
                serde_json::json!({ "status": "failed", "error": code }),
            )
        }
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
    /// 【T12】锁内复扫拒绝：首键前发现问卷实例/题数/目标已变。回 409 + 原因码，
    /// 不落「answered」审计（无投递发生）。
    AnyRefused(String),
}

#[cfg(any(test, target_os = "macos"))]
pub(crate) fn macos_claude_approval_dismissed(lines: &[String]) -> bool {
    let visible: Vec<_> = lines[lines.len().saturating_sub(6)..]
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect();
    let divider = |text: &str| {
        text.chars().filter(|c| *c == '─').count() >= 4
            && text.chars().all(|c| matches!(c, '─' | ' '))
    };
    let has_composer = match visible.as_slice() {
        [.., top, prompt, bottom, _footer] if divider(bottom) => {
            divider(top) && matches!(*prompt, "❯" | ">")
        }
        [.., top, prompt, _footer] => divider(top) && matches!(*prompt, "❯" | ">"),
        _ => false,
    };
    has_composer
        && crate::inject::confirm::turn_stopped_in_lines(lines)
        && !lines.iter().any(|line| {
            line.to_ascii_lowercase()
                .contains("press up to edit queued messages")
        })
        && crate::inject::mode::parse_mode_from_screen("claude", lines).is_some()
        && !macos_has_active_approval(lines)
        && !crate::inject::mode::screen_has_active_question("claude", lines)
}

#[cfg(any(test, target_os = "macos"))]
fn verify_macos_approval_after_write(
    mut read: impl FnMut() -> Option<Vec<String>>,
    mut settle: impl FnMut(),
    rounds: u32,
) -> Result<(), String> {
    for _ in 0..rounds.max(1) {
        settle();
        match read() {
            None => return Err("INJECT_MANUAL_CHECK: 审批屏读不可用，请人工核对终端".into()),
            Some(lines) if lines.iter().all(|line| line.trim().is_empty()) => {
                return Err("INJECT_MANUAL_CHECK: 审批屏读为空，请人工核对终端".into())
            }
            Some(lines) => {
                if macos_claude_approval_dismissed(&lines) {
                    return Ok(());
                }
                let has_marker = lines.iter().any(|line| {
                    macos_approval_title(line)
                        || macos_approval_confirmation(line)
                        || crate::inject::dialog::parse_option_line(line)
                            .is_some_and(|(_, _, selected)| selected)
                });
                let prompt = lines.iter().rposition(|line| macos_input_prompt(line));
                let settled_input = prompt.is_some_and(|i| {
                    lines.len().saturating_sub(i) <= 6
                        && lines[i + 1..].iter().all(|line| {
                            let text = line.trim().to_lowercase();
                            text.is_empty()
                                || text.starts_with("context:")
                                || text.starts_with("? for shortcuts")
                                || text.starts_with("ctrl+")
                                || text.chars().all(|c| matches!(c, '─' | '╌' | ' '))
                        })
                });
                if !has_marker && (settled_input || macos_kimi_empty_composer(&lines)) {
                    return Ok(());
                }
                // 残帧与不识别的非空屏都不是离框证据；不得回退发键。
            }
        }
    }
    Err("INJECT_MANUAL_CHECK: 审批对话框仍在，请人工核对终端".into())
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

/// **逐键写前闸**（P1：代际守卫必须覆盖到真实写入边界，而非锁外一次检查）。
///
/// 包住 dispatch 阶段的 `Injector`：**每次**按键/文本写入调用之前复查该会话是否
/// 仍有待处理 Clear（spool 目录 + 进程内待确认证据，纯文件/内存读，**不取会话锁、
/// 不取 DB**，因此不会与既有锁序构成反序）。命中即返回零写错误，由既有
/// `batch_send_reason` 归为 clear_pending。
struct ClearGatedInjector<'a> {
    inner: &'a dyn crate::inject::engine::Injector,
    events_dir: std::path::PathBuf,
    session_id: String,
    /// wire 工具的 (tool, source, instance)：写前在平台锁内重读原生证据对位。
    native_identity: Option<(String, String, String)>,
}

impl ClearGatedInjector<'_> {
    fn gate(&self) -> Result<(), String> {
        if crate::monitor::hooks::has_pending_clear_for(&self.events_dir, &self.session_id) {
            return Err("clear_pending".into());
        }
        // **写前原生实例复核**（P1）：闸门证明可能缓存于等平台锁之前；写入前
        // （平台锁内 checked 回调里）重读严格原生证据，与本次投递实例不一致即零键。
        // 只读原生文件/sqlite，不取 DB 或会话锁 → 不反转锁序。
        if let Some((tool_id, _source, instance_id)) = self.native_identity.as_ref() {
            if !instance_id.is_empty()
                && matches!(tool_id.as_str(), "opencode" | "kimi")
                && crate::remote::content::native_pending_question_evidence(
                    tool_id,
                    &self.session_id,
                    QUESTION_SCAN_TAIL_LIMIT,
                )
                .as_deref()
                    != Some(instance_id.as_str())
            {
                // **结构化零写**（P1）：写前原生实例漂移发生在任何写入之前，
                // 必须让批量账本回落 DefinitelyUnsent（可安全重读重试），
                // 不能报裸 anchor_mismatch 被误算 possibly 而永久阻断会话。
                return Err(
                    "INJECT_SCREEN_ABORT: 写前原生实例已变化（anchor_mismatch）——未发任何键".into(),
                );
            }
        }
        if crate::monitor::hooks::has_pending_clear_for(&self.events_dir, &self.session_id) {
            return Err("clear_pending".into());
        }
        Ok(())
    }
}

impl crate::inject::engine::Injector for ClearGatedInjector<'_> {
    fn name(&self) -> &'static str {
        self.inner.name()
    }
    fn locate_and_inject(&self, pid: u32, text: &str) -> Result<(), String> {
        self.gate()?;
        self.inner.locate_and_inject(pid, text)
    }
    fn locate_and_send_key_inner(&self, pid: u32, key: &str) -> Result<(), String> {
        self.gate()?;
        self.inner.locate_and_send_key_inner(pid, key)
    }
    fn supports_draft_injection(&self) -> bool {
        self.inner.supports_draft_injection()
    }
    #[cfg(target_os = "macos")]
    fn requires_bound_target(&self) -> bool {
        self.inner.requires_bound_target()
    }
    fn locate_and_send_key_spec(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<(), String> {
        // 快速失败（锁外），随后把同一闸门作为 **pre_write** 下传：Windows 实现
        // 会在控制台锁 + attach 之后、实际写入之前再执行一次，消除「排队等锁期间
        // Clear 已发布」的窗口。其余平台退化为锁外闸门（已有行为）。
        self.gate()?;
        // **必须带截止**（P1）：macOS 的 checked 发键只有在有截止时才把闸门放进
        // GUI 锁内；无截止会保守拒绝（会把 Codex 单题/取消整体打死）。
        let deadline = std::time::Instant::now()
            + std::time::Duration::from_millis(
                crate::inject::families::inject_budget_ms(spec, key.chars().count()) + 5_000,
            );
        self.inner.locate_and_send_key_spec_deadline_checked(
            pid,
            key,
            spec,
            Some(deadline),
            &|| self.gate(),
        )
    }
    fn locate_and_send_key_spec_deadline(
        &self,
        pid: u32,
        key: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
    ) -> Result<(), String> {
        self.gate()?;
        self.inner
            .locate_and_send_key_spec_deadline(pid, key, spec, deadline)
    }
    fn locate_and_inject_spec(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<(), String> {
        // 文本（含隐式提交回车）同样下传写前闸；平台无 checked 能力 → 保守拒绝
        // （不得静默降级为无闸写入）。
        self.gate()?;
        self.inner
            .locate_and_inject_spec_checked(pid, text, spec, &|| self.gate())
    }
    fn locate_and_inject_draft_spec(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<(), String> {
        self.gate()?;
        self.inner.locate_and_inject_draft_spec(pid, text, spec)
    }
    fn locate_and_inject_draft_spec_deadline(
        &self,
        pid: u32,
        text: &str,
        spec: &crate::inject::families::FamilySpec,
        deadline: Option<std::time::Instant>,
    ) -> Result<(), String> {
        // macOS 无「无回车草稿」通道（draft 注入恒报错），因此本闸门在 macOS
        // 不会被用于实际写入；Windows 走 checked 覆写（控制台锁内 pre_write）。
        self.gate()?;
        self.inner
            .locate_and_inject_draft_spec_deadline_checked(pid, text, spec, deadline, &|| {
                self.gate()
            })
    }
    fn locate_and_send_backspaces_spec(
        &self,
        pid: u32,
        count: usize,
        spec: &crate::inject::families::FamilySpec,
    ) -> Result<(), String> {
        self.gate()?;
        self.inner.locate_and_send_backspaces_spec(pid, count, spec)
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

/// **屏面指纹**（日志/回执共用，无原文）：返回 `(非空行数, sha256 前 16 hex)`。
/// 屏幕原文（尤其 macOS 屏读经 `contents of` 拿到的是整个终端标签页的可见文本，
/// 可能含用户命令与输出）**不得**进入日志或配对端回执；只允许行数/长度/哈希这类
/// 不可逆摘要。哈希对 `trim_end` 后的逐行内容加换行做 SHA-256，稳定可对比。
fn screen_fingerprint(lines: &[String]) -> (usize, String) {
    let mut hasher = Sha256::new();
    let mut non_empty = 0usize;
    for line in lines {
        let trimmed = line.trim_end();
        if !trimmed.trim().is_empty() {
            non_empty += 1;
        }
        hasher.update(trimmed.as_bytes());
        hasher.update(b"\n");
    }
    let hash: String = hasher
        .finalize()
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    (non_empty, hash)
}

/// **屏面摘要**（回执 `error` 字段用；证据自带失败——闸门 2）：只报**行数 +
/// 内容哈希**，绝不携带屏幕原文——回执会经配对端（手机）展示，原文只允许留在
/// 本机终端。结构化屏面快照（成功回执的 `screen` 字段，挂载/交互后纠偏契约）
/// 是另一条契约，不受本函数影响。
fn screen_digest(lines: &[String]) -> String {
    let (non_empty, hash) = screen_fingerprint(lines);
    format!("rows={} nonEmpty={non_empty} sha256={hash}", lines.len())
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

/// 已核对目标主机门：生产 host_info 恒有稳定 hostId；旧测试/旧宿主无 ID 时保留兼容。
/// 一旦实际宿主提供 ID，缺失或不匹配的确认目标都在任何副作用前 fail-closed。
pub(crate) fn confirmed_host_guard(st: &Arc<RemoteState>, expected: &str) -> Option<Response> {
    let payload = (st.host_source)();
    let actual = payload
        .get("host")
        .and_then(|host| host.get("hostId"))
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    // 双方都必须有已核对身份：旧客户端缺失、宿主持久化失败或换绑全部 fail-closed。
    if !expected.trim().is_empty() && actual.as_deref() == Some(expected.trim()) {
        return None;
    }
    Some(json_no_store(
        StatusCode::CONFLICT,
        serde_json::json!({
            "error": "host_changed",
            "reasonCode": "host_changed",
            "expectedHostId": expected.trim(),
        }),
    ))
}

/// POST /m/api/v1/session-open 请求体（camelCase；缺参不触发 axum 提取器 422，
/// 由 handler 统一按契约给 400 bad_request）
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionOpenReq {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub expected_host_id: String,
    #[serde(default)]
    pub agent_type: String,
}

/// POST /m/api/v1/session-open（R5 一键 resume）：查找会话 → inject::resume 核心
/// （spawner 缝消费 RemoteState.resume_spawner）→ 按错误契约分诊。查找与 spawn
/// 出手同在一个 spawn_blocking（会话扫描是重活，sessions handler 同一先例）。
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
    if let Some(response) = confirmed_host_guard(&st, &req.expected_host_id) {
        return response;
    }
    let expected_tool = req.agent_type.trim().to_lowercase();
    if expected_tool.is_empty() {
        return bad_request();
    }
    // ③ 查找 + 核心（spawn_blocking：扫描是同步阻塞调用；核心内 wt 探测进程级缓存）。
    // sid 移动副本进闭包，原值保留给审计（session-send 同一写法）
    let probe_st = st.clone();
    let probe_sid = sid.clone();
    let probe_tool = expected_tool.clone();
    let outcome = match tokio::task::spawn_blocking(
        move || -> Result<(String, Result<(), String>, bool), String> {
            // 复合键口径（Task 5 教训）：快照里按 id 找第一个匹配——契约如此
            // （mut：T3 信任归一在 spawn 前原地改写 project_path）。
            // 动作路径（远程 resume 开终端）：取新鲜快照，避免按已退出会话的旧记录开窗
            let mut session = match probe_st
                .fresh_session_source()
                .sessions
                .into_iter()
                .find(|s| {
                    s.id == probe_sid
                        && (probe_tool.is_empty() || s.agent_type.tool_id() == probe_tool)
                }) {
                Some(s) => s,
                // 归档回退（spec §6.2）：死会话经登记表复活。id 仍取自本机数据
                // （登记行），不回显远端输入——resume.rs 安全口径不变；构造的
                // Session 仅 resume 链消费的三字段有效（id/agent_type/project_path），
                // 其余字段为中性缺省（不上面板）
                None => {
                    let Some(row) = (probe_st.archive_source)().into_iter().find(|r| {
                        r.session_id == probe_sid
                            && (probe_tool.is_empty() || r.agent_type == probe_tool)
                    }) else {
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
                        turn_termination: crate::session::TurnTermination::Unknown,
                        unread_turned_green_at_ms: None,
                    }
                }
            };
            let tool = session.agent_type.tool_id().to_string();
            // T3 信任归一（claude 专属，只读 ~/.claude.json 永不写）：home 经
            // home_source 缝解析——测试注入 tempdir（或 None 直跳过），零接触真实
            // 主目录。命中已信任条款 → project_path 原地复用其精确 casing；命中全
            // false → trust_prompt=true（回执附 trustPromptExpected，移动端提示条）
            let home = (probe_st.home_source)().map(std::path::PathBuf::from);
            let trust_prompt =
                crate::inject::resume::normalize_cwd_for_trust(&mut session, home.as_deref());
            let r = crate::inject::resume::open_session_terminal_with(
                &session,
                probe_st.resume_spawner.as_ref(),
            );
            Ok((tool, r, trust_prompt))
        },
    )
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
    let (tool, result, trust_prompt) = match outcome {
        Ok(v) => v,
        Err(code) => {
            // 会话不在快照：无工具可审计（session-send 的 no_session 同口径不落账）
            return json_no_store(StatusCode::NOT_FOUND, serde_json::json!({ "error": code }));
        }
    };
    // ④ 错误契约分诊：哨兵串映射 404（校验失败不写审计、spawner 未被调用）；
    // 其余为 spawn 出手后的失败 → 200 failed（可重试回执）+ 审计 failed
    match result {
        Ok(()) => {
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
            if trust_prompt {
                log::warn!(
                    "session-open 未信任预检（session={sid}）：{}",
                    crate::inject::resume::TRUST_PROMPT_REMINDER
                );
                body["trustPromptExpected"] = serde_json::Value::Bool(true);
            }
            json_no_store(StatusCode::OK, body)
        }
        Err(e) if e == "no_resume_command" || e == "no_cwd" => {
            json_no_store(StatusCode::NOT_FOUND, serde_json::json!({ "error": e }))
        }
        Err(e) => {
            endpoint_audit(
                &st,
                &device_id,
                &device_name,
                &tool,
                &sid,
                &resume_command_for_audit(&tool, &sid),
                "open",
                &format!("failed:{e}"),
            );
            json_no_store(
                StatusCode::OK,
                serde_json::json!({ "status": "failed", "error": e }),
            )
        }
    }
}

/// 审计 content 的 resume 命令摘要（与核心同一命令表产物；spawner 出手成功时
/// 核心已构造过一次——此处再取一次纯表查询，代价可忽略，换取审计与出手同源）
fn resume_command_for_audit(tool: &str, sid: &str) -> String {
    crate::inject::resume::resume_command(tool, sid).unwrap_or_default()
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

/// 终端配置端点（GET /session-mode、POST /session-mode/switch）目标定位失败码。
///
/// **C08 / T01**：新客户端在请求里冻结 `(hostId, agentType, sessionId, pid)`；
/// 身份一旦出现就必须按它定位目标——同 id 不同工具、同地址换主机、同 SID 但已是
/// 另一个进程实例，全部拒绝且零写；旧客户端（不带任何身份键）保持既有按 id 查找
/// 的兼容口径（迁移边界，见 [`select_mode_session`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModeTargetError {
    /// 快照里没有该会话（或同 (id, tool) 出现双行，无法证明唯一）。
    NoSession,
    /// 该 id 存在但属于别的工具。
    ToolMismatch,
    /// 请求带了身份但没有工具字段（无法核验）。
    ToolRequired,
    /// 实例证据（pid）与当前目标不一致：原进程已被替换。
    TargetChanged,
}

impl ModeTargetError {
    /// 上行错误码（与响应 `error` 字段逐字一致）。
    pub(crate) fn code(self) -> &'static str {
        match self {
            ModeTargetError::NoSession => "no_session",
            ModeTargetError::ToolMismatch => "tool_mismatch",
            ModeTargetError::ToolRequired => "tool_required",
            ModeTargetError::TargetChanged => "target_changed",
        }
    }
}

/// 按冻结身份选取终端配置的目标会话（C08 / T01 共用）。
///
/// - `tools` 非空：必须 `(session_id, agent_type)` 唯一命中（跨工具同 id 不撞第一个）；
/// - `expected_pid` 给出：来源已有的实例证据必须与当前扫描到的 pid 相同；
/// - `tools` 为空 = 旧客户端兼容路径：维持既有「按 id 取第一个」。
pub(crate) fn select_mode_session(
    sessions: impl IntoIterator<Item = crate::session::Session>,
    session_id: &str,
    tools: &[String],
    expected_pid: Option<u32>,
) -> Result<crate::session::Session, ModeTargetError> {
    let session = if tools.is_empty() {
        sessions
            .into_iter()
            .find(|s| s.id == session_id)
            .ok_or(ModeTargetError::NoSession)?
    } else {
        match find_session_by_tool_sync(sessions, session_id, tools) {
            ToolScopedSession::Found(session) => *session,
            ToolScopedSession::ToolMismatch => return Err(ModeTargetError::ToolMismatch),
            ToolScopedSession::ToolMissing => return Err(ModeTargetError::ToolRequired),
            ToolScopedSession::Missing => return Err(ModeTargetError::NoSession),
        }
    };
    if let Some(pid) = expected_pid {
        // 0 = 无实例证据，不得被当成「与 pid=0 的会话相同」而放行。
        if pid == 0 || session.pid != pid {
            return Err(ModeTargetError::TargetChanged);
        }
    }
    Ok(session)
}

/// 模式扫描（同步，spawn_blocking 内调用）：会话查找 → 结构表 → 屏读（一次）解析
/// 当前模式档。非 Windows / 屏读失败 / 形态认不出 → current=None（降级）。
///
/// **屏读只做一次**（阻塞 FFI 的代价不可重复付）：四家的**模式组**共用这一份行集；
/// 权限组（codex 回执行 / kimi 底栏）不走这份快照——GET 组装处经
/// [`read_axis_from_screen`] 单独读（权限组 current 见 `session_mode` 组载荷段）。
///
/// `tools`/`expected_pid` = 冻结目标身份；空/None 为旧客户端兼容路径。
fn mode_scan_sync(
    st: &Arc<RemoteState>,
    session_id: &str,
    tools: &[String],
    expected_pid: Option<u32>,
) -> Result<ModeScanHit, ModeTargetError> {
    // 动作路径（模式/审批控制前定位会话）：取新鲜快照
    let session = select_mode_session(
        st.fresh_session_source().sessions,
        session_id,
        tools,
        expected_pid,
    )?;
    let tool = session.agent_type.tool_id().to_string();
    let structure = crate::inject::mode::mode_structure(&tool);
    let kind = crate::inject::mode::switch_kind(&tool);
    let readback = crate::inject::mode::mode_readback_supported(&tool);
    let current = read_mode_from_screen(st, &session, &tool, readback);
    Ok(ModeScanHit {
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
    // **C08 / T01**：终端配置读取也按冻结身份定位目标——会话 id 只在工具内唯一，
    // 同地址还能换主机。三个身份键任一出现即视为新客户端并 fail-closed 校验；
    // 一个都不带 = 旧客户端/旧夹具，保持既有兼容口径（迁移边界）。
    let identity_requested = params.contains_key("expected_host_id")
        || params.contains_key("agent_type")
        || params.contains_key("expected_pid");
    let mut tools: Vec<String> = Vec::new();
    let mut expected_pid: Option<u32> = None;
    if identity_requested {
        let expected_host = params
            .get("expected_host_id")
            .map(String::as_str)
            .unwrap_or("");
        if let Some(response) = confirmed_host_guard(&st, expected_host) {
            return response;
        }
        tools = normalize_tool_param(params.get("agent_type"));
        if tools.is_empty() {
            return tool_required_response();
        }
        // 身份键出现 → 实例证据必填且 >0（null/空/缺键都不能证明原进程）。
        expected_pid = match params.get("expected_pid").map(|raw| raw.trim()) {
            Some(raw) => match raw.parse::<u32>() {
                Ok(pid) if pid > 0 => Some(pid),
                _ => return target_changed_response(),
            },
            None => return target_changed_response(),
        };
    }
    let scan_sid = sid.clone();
    let probe_st = st.clone();
    let scan = match tokio::task::spawn_blocking(move || {
        mode_scan_sync(&probe_st, &scan_sid, &tools, expected_pid)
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
    let hit = match scan {
        Ok(hit) => hit,
        Err(ModeTargetError::NoSession) => {
            return json_no_store(
                StatusCode::NOT_FOUND,
                serde_json::json!({ "error": "no_session" }),
            );
        }
        Err(ModeTargetError::ToolMismatch) => return tool_mismatch_response(),
        Err(ModeTargetError::ToolRequired) => return tool_required_response(),
        Err(ModeTargetError::TargetChanged) => return target_changed_response(),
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
    #[cfg(target_os = "macos")]
    let (write_supported, text_supported) = {
        let probe = st.clone();
        let session = hit_session.clone();
        let tool = hit_tool.clone();
        tokio::task::spawn_blocking(move || {
            let _target_scope = crate::inject::macos_console::ScopedScreenTarget::begin();
            let safe = !codex_app_form(&session)
                && (probe.screen_probe)(&session.id, session.pid)
                    .is_some_and(|lines| macos_mode_screen_safe(&tool, &lines));
            let target = crate::inject::macos_console::ScreenReadTarget::current(session.pid);
            let evidence_available = target.is_some() || !probe.injector.requires_bound_target();
            let text_supported = target.is_none_or(|target| {
                !matches!(
                    target.host,
                    crate::inject::macos_console::MacTerminalHost::TerminalApp { .. }
                )
            });
            (
                safe && evidence_available,
                text_supported && evidence_available,
            )
        })
        .await
        .unwrap_or((false, false))
    };
    #[cfg(not(target_os = "macos"))]
    let (write_supported, text_supported) = (true, true);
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
                "tiers": g.tiers.iter().map(|t| {
                    let plan = crate::inject::mode::mode_switch_plan(&hit_tool, g.id, t.mode);
                    let terminal_only = !text_supported && matches!(&plan, Ok(crate::inject::mode::ModeSwitchPlan::Text(_) | crate::inject::mode::ModeSwitchPlan::Menu { .. }));
                    serde_json::json!({
                        "mode": t.mode.wire(),
                        "label": t.label,
                        "selectable": t.selectable && write_supported && !terminal_only && !(cfg!(target_os = "macos") && !matches!(hit_tool.as_str(), "kimi" | "codex") && matches!(plan, Ok(crate::inject::mode::ModeSwitchPlan::Menu { .. }))),
                        "reason": if terminal_only {
                            Some("terminal_input_required")
                        } else if !write_supported {
                            Some("screen_unavailable")
                        } else {
                            t.reason
                        },
                    })
                }).collect::<Vec<_>>(),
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
        tokio::task::spawn_blocking(move || {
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
            "writeSupported": write_supported,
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

/// **C08 / T01**：真正的三态反序列化——`Option<Option<T>>` 的 serde 派生会把
/// JSON `null` 折叠成外层 `None`（与缺键相同），必须自定义：
/// - 缺键 → `#[serde(default)]` 给出外层 `None`（旧客户端兼容）；
/// - `null` → 本函数收到 `Option<T>=None`，包成 `Some(None)`（键在场但无值）；
/// - 有效值 → `Some(Some(value))`。
fn deserialize_present_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    <Option<T> as serde::Deserialize>::deserialize(deserializer).map(Some)
}

/// 身份键是否**在场**（缺键 = 旧客户端；null/空/有效都算在场，必须 fail-closed）。
fn mode_identity_present(req: &SessionModeReq) -> bool {
    req.expected_host_id.is_some() || req.agent_type.is_some() || req.expected_pid.is_some()
}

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
    /// **C08 / T01**：冻结的已确认主机身份。缺键 = 旧客户端；`null`/空串 = 键在场
    /// 但无法核验（必须 fail-closed），**绝不与缺键合并**。
    #[serde(default, deserialize_with = "deserialize_present_option")]
    pub expected_host_id: Option<Option<String>>,
    /// **C08 / T01**：冻结的会话工具身份（三态同上：缺键 vs null/空 vs 有效）。
    #[serde(default, deserialize_with = "deserialize_present_option")]
    pub agent_type: Option<Option<String>>,
    /// **C08 / T01**：来源已有的实例证据（扫描快照 pid）。三态同上；身份键出现时
    /// 必填且必须 >0 并与当前目标的 pid 相同，否则 409 `target_changed`。
    #[serde(default, deserialize_with = "deserialize_present_option")]
    pub expected_pid: Option<Option<u32>>,
    #[serde(default)]
    pub expected_current: Option<String>,
    #[serde(default)]
    pub confirm_widen: bool,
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
    #[serde(default)]
    pub screen_identity: Option<String>,
}

// 调用方持有同一会话的 inflight 锁；不可把读屏放进表锁。
fn observe_menu_identity(
    table: &crate::inject::capability::Table,
    sid: &str,
    snapshot: Option<(&str, &str)>,
) -> Option<String> {
    let mut entries = table.menu_screens.lock().unwrap_or_else(|e| e.into_inner());
    let entry = entries.entry(sid.to_string()).or_default();
    let Some((stage, digest)) = snapshot else {
        entry.observed = None;
        entry.consumed = false;
        return None;
    };
    if entry.consumed
        && entry
            .observed
            .as_ref()
            .is_some_and(|(old_stage, old_digest)| {
                old_stage == stage && (stage != "approval" || old_digest == digest)
            })
    {
        return None;
    }
    if entry
        .observed
        .as_ref()
        .is_none_or(|(old_stage, old_digest)| old_stage != stage || old_digest != digest)
    {
        entry.generation = table
            .menu_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .saturating_add(1);
        entry.observed = Some((stage.to_string(), digest.to_string()));
        entry.consumed = false;
    }
    if entry.consumed {
        None
    } else {
        Some(format!(
            "{}:{digest}:g{}",
            table.instance_nonce, entry.generation
        ))
    }
}

/// 旧 /answer 路径的账本查询：该**会话**是否有任一锚的阻断态认领。
/// `Err` = 读不明（调用方保守拒绝）；`Ok(true)` = 阻断。
fn worker_attempt_session_block(st: &Arc<RemoteState>, session_id: &str) -> Result<bool, String> {
    st.store.with(|conn| {
        crate::database::dao::question_attempt::session_blocking_attempt(conn, session_id)
            .map(|row| row.is_some())
    })
}

/// 当前毫秒时间戳（attempt 认领/结算的单调时间戳来源，避免多引入依赖）。
fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn key_definitely_unsent(error: &str) -> bool {
    [
        "INJECT_GUI_BUSY",
        "INJECT_SCREEN_ABORT",
        "INJECT_FOCUS_UNVERIFIED",
        "INJECT_TTY_LOCATE_FAIL",
        "INJECT_SEND_NOT_STARTED",
        "INJECT_TARGET_DRIFT",
        "INJECT_TERMINAL_INPUT_REQUIRED",
    ]
    .iter()
    .any(|code| error.starts_with(code))
        || error == "Tab not found"
}

fn claude_step_confirmed(
    lines: &[String],
    group: crate::inject::mode::ModeGroupId,
    expected: Option<crate::inject::mode::MamMode>,
    target: crate::inject::mode::MamMode,
    identity_bound: bool,
    confirmed: bool,
) -> bool {
    let current = crate::inject::mode::parse_axis_from_screen("claude", group, lines);
    identity_bound
        && current.is_some()
        && current == expected
        && current.and_then(|v| crate::inject::mode::cycle_next("claude", v)) == Some(target)
        && (target != crate::inject::mode::MamMode::Bypass || confirmed)
}

fn mode_step_final_screen_safe(
    tool: &str,
    group: crate::inject::mode::ModeGroupId,
    lines: &[String],
) -> bool {
    crate::inject::mode::screen_has_input_context(tool, lines)
        && (tool != "claude"
            || crate::inject::mode::parse_axis_from_screen(tool, group, lines).is_some())
}

#[cfg(any(not(target_os = "macos"), test))]
fn record_verified_mode_write(
    result: Result<Option<u32>, String>,
    release: &std::cell::Cell<Option<u32>>,
    stage: &std::cell::Cell<Option<crate::inject::queue::WriteStage>>,
    any_write: &std::cell::Cell<bool>,
    touched: &std::cell::Cell<bool>,
) -> Result<(), String> {
    let warning = result?;
    release.set(warning);
    stage.set(Some(crate::inject::queue::WriteStage::FinalKey));
    any_write.set(true);
    touched.set(true);
    Ok(())
}

/// **T9 P1-1**：`*_release` 路径失败错误是否自带「可能已写入」的结构化事实。
///
/// Windows 写后采样/排空失败、drain 超时等会让底层返回
/// `INJECT_POSSIBLY_DELIVERED:...` / `INJECT_PARTIAL_WRITE:...`。这类错误
/// **不得**因为没有 `Ok(release)` 的 `any_write` 更新而被报成
/// `definitely_unsent`（前端会解除防重门禁）；也不得据此冒记已完成阶段。
fn release_error_may_have_written(error: &str) -> bool {
    error.contains("INJECT_POSSIBLY_DELIVERED") || error.contains("INJECT_PARTIAL_WRITE")
}

fn signed_screen_identity(
    table: &crate::inject::capability::Table,
    key: &str,
    stage: &str,
    digest: &str,
) -> Option<String> {
    let entries = table.menu_screens.lock().unwrap_or_else(|e| e.into_inner());
    let entry = entries.get(key)?;
    if entry.consumed
        || !entry
            .observed
            .as_ref()
            .is_some_and(|(old_stage, old_digest)| old_stage == stage && old_digest == digest)
    {
        return None;
    }
    Some(format!(
        "{}:{digest}:g{}",
        table.instance_nonce, entry.generation
    ))
}

fn observe_menu_screen(
    table: &crate::inject::capability::Table,
    sid: &str,
    pid: u32,
    lines: &[String],
) -> Option<String> {
    if let Some((stage, _, digest)) = codex_menu_screen_snapshot(sid, pid, lines) {
        return observe_menu_identity(table, sid, Some((&stage, &digest)));
    }
    let lowered = lines
        .iter()
        .map(|line| line.to_lowercase())
        .collect::<Vec<_>>();
    let current_composer = if let Some(title) = lowered.iter().rposition(|line| {
        line.contains("enable full access?") || line.contains("update model permissions")
    }) {
        lines[title + 1..]
            .iter()
            .rposition(|line| crate::inject::dialog::parse_option_line(line).is_some())
            .is_some_and(|last| {
                crate::inject::mode::codex_composer_present(&lines[title + last + 2..])
            })
    } else {
        crate::inject::mode::codex_composer_present(lines)
    };
    if current_composer
        && !crate::inject::mode::screen_has_active_question("codex", lines)
        && !crate::inject::mode::codex_approval_box_present(&lowered)
    {
        observe_menu_identity(table, sid, None);
    }
    None
}

fn codex_menu_screen_snapshot(
    sid: &str,
    pid: u32,
    lines: &[String],
) -> Option<(String, Vec<crate::inject::dialog::DialogOption>, String)> {
    let lowered: Vec<String> = lines.iter().map(|line| line.to_lowercase()).collect();
    let menu_title = lowered
        .iter()
        .rposition(|line| line.contains("update model permissions"));
    let confirm_title = lowered
        .iter()
        .rposition(|line| line.contains("enable full access?"));
    let active = match (menu_title, confirm_title) {
        (Some(menu), Some(confirm)) if menu > confirm => {
            crate::inject::mode::CodexOverlay::PermissionMenu
        }
        (_, Some(_)) => crate::inject::mode::CodexOverlay::FullAccessConfirm,
        (Some(_), None) => crate::inject::mode::CodexOverlay::PermissionMenu,
        (None, None) => return None,
    };
    let (stage, options) = match active {
        crate::inject::mode::CodexOverlay::PermissionMenu => {
            let title = lowered
                .iter()
                .rposition(|line| line.contains("update model permissions"))?;
            let last_option = lines[title + 1..]
                .iter()
                .rposition(|line| crate::inject::dialog::parse_option_line(line).is_some())?
                + title
                + 1;
            if crate::inject::mode::codex_composer_present(&lines[last_option + 1..]) {
                return None;
            }
            let footer = crate::inject::anchor_ledger::detect(
                &lowered[title..],
                "codex",
                crate::inject::anchor_ledger::scenario::PERMISSION_MENU,
                crate::inject::anchor_ledger::slot::FOOTER,
            )?
            .line_index
                + title;
            if lines[footer + 1..]
                .iter()
                .any(|line| !line.trim().is_empty())
            {
                return None;
            }
            (
                "menu",
                crate::inject::mode::codex_menu_options(&lines[title..], &lowered[title..])?,
            )
        }
        crate::inject::mode::CodexOverlay::FullAccessConfirm => {
            let title = lowered
                .iter()
                .rposition(|line| line.contains("enable full access?"))?;
            let last_option = lines[title + 1..]
                .iter()
                .rposition(|line| crate::inject::dialog::parse_option_line(line).is_some())?
                + title
                + 1;
            if crate::inject::mode::codex_composer_present(&lines[last_option + 1..]) {
                return None;
            }
            let mut clusters =
                crate::inject::dialog::parse_dialog_clusters(&lines[title + 1..]).into_iter();
            let cluster = clusters.next()?;
            if clusters.next().is_some()
                || cluster.len() < 2
                || !cluster.iter().any(|option| {
                    option.number == 1
                        && option
                            .label
                            .to_lowercase()
                            .contains(crate::inject::mode::FULL_ACCESS_AFFIRMATIVE_KEYWORD)
                })
                || !cluster.iter().any(|option| {
                    option.number == 2 && option.label.to_lowercase().contains("cancel")
                })
                || lines[last_option + 1..].iter().any(|line| {
                    let text = line.trim();
                    !text.is_empty()
                        && !text.eq_ignore_ascii_case("Press enter to confirm or esc to go back")
                })
            {
                return None;
            }
            ("confirm", cluster)
        }
    };
    if options.is_empty() {
        return None;
    }
    let mut hash = Sha256::new();
    hash.update(b"tuvis-codex-menu-v1\0");
    hash.update(sid.as_bytes());
    hash.update(pid.to_be_bytes());
    #[cfg(target_os = "macos")]
    hash_screen_target(&mut hash, pid);
    hash.update(stage.as_bytes());
    let anchor = if stage == "confirm" {
        "enable full access?"
    } else {
        "update model permissions"
    };
    let title = lowered.iter().rposition(|line| line.contains(anchor))?;
    for line in &lines[title..] {
        let (without_cursor, _) = crate::inject::dialog::strip_cursor_marker(line);
        let normalized = without_cursor
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if normalized.is_empty() {
            continue;
        }
        hash.update((normalized.len() as u64).to_be_bytes());
        hash.update(normalized.as_bytes());
    }
    let digest: String = hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Some((stage.to_string(), options, digest))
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
    // 会话查找（与 switch 端点同纪律：一个 spawn_blocking；动作路径取新鲜快照）
    let probe_st = st.clone();
    let probe_sid = sid.clone();
    let found = tokio::task::spawn_blocking(move || {
        probe_st
            .fresh_session_source()
            .sessions
            .into_iter()
            .find(|s| s.id == probe_sid)
    })
    .await;
    let session = match found {
        Ok(Some(s)) => s,
        Ok(None) => return mode_menu_err(StatusCode::NOT_FOUND, "no_session", None),
        Err(e) => {
            log::error!("session-mode/menu 会话扫描任务异常: {e}");
            return mode_menu_err(StatusCode::INTERNAL_SERVER_ERROR, "internal", None);
        }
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
    let guard = tokio::task::spawn_blocking(move || {
        let _guard = crate::inject::queue::try_acquire_inflight(&guard_sid)?;
        #[cfg(target_os = "macos")]
        let _target_scope = crate::inject::macos_console::ScopedScreenTarget::begin();
        let dialog = (guard_st.dialog_probe)(guard_sid.as_str(), pid);
        let screen = (guard_st.screen_probe)(guard_sid.as_str(), pid);
        if let Some(lines) = &screen {
            observe_menu_screen(&guard_st.capability_table, &guard_sid, pid, lines);
        }
        Some((dialog, screen))
    })
    .await;
    let (dialog_options, screen_lines) = match guard {
        Ok(Some(v)) => v,
        Ok(None) => return mode_menu_err(StatusCode::CONFLICT, "busy", None),
        Err(e) => {
            log::error!("session-mode/menu 守卫探测任务异常: {e}");
            (None, None)
        }
    };
    if cfg!(target_os = "macos") && screen_lines.is_none() {
        return mode_menu_err(StatusCode::CONFLICT, "screen_unavailable", None);
    }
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
        let menu_guard_st = st.clone();
        let open_audit = (
            device_id.clone(),
            device_name.clone(),
            tool.clone(),
            menu_audit_content("open", None),
        );
        // 闭包返回 `Result<Result<Vec<..>, String>, String>`：外 Err = 忙让位（哨兵），
        // 内 Err = 真失败（与 `menu_stages` 的两层语义同源）
        let r = tokio::task::spawn_blocking(
            move || -> Result<Result<(Vec<crate::inject::dialog::DialogOption>, String), String>, String> {
                let Some(_guard) = crate::inject::queue::try_acquire_inflight(&do_sid) else {
                    return Ok(Err(String::new())); // 忙让位：空文案，外层据此给 busy 回执
                };
                #[cfg(target_os = "macos")]
                let _target_scope = crate::inject::macos_console::ScopedScreenTarget::begin();
                let touched = std::cell::Cell::new(false);
                let run_guard = || -> Result<Result<(Vec<crate::inject::dialog::DialogOption>, String), String>, String> {
                #[cfg(target_os = "macos")]
                match (menu_guard_st.screen_probe)(&do_sid, pid) {
                    None => return Err("screen_unavailable".into()),
                    Some(lines)
                        if macos_has_active_approval(&lines)
                            || crate::inject::mode::screen_has_active_question("codex", &lines) =>
                    {
                        return Err("blocked_by_dialog".into());
                    }
                    Some(lines) => { observe_menu_screen(&menu_guard_st.capability_table, &do_sid, pid, &lines); }
                }
                let key_delay = || {
                    std::thread::sleep(std::time::Duration::from_millis(
                        crate::inject::families::SUBMIT_DELAY_MS,
                    ))
                };
                let mut terminal = crate::inject::mode::Closures {
                    read: || {
                        #[cfg(target_os = "macos")]
                        {
                            (menu_guard_st.screen_probe)(&do_sid, pid)
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            let _ = &menu_guard_st;
                            read_screen_lines(pid)
                        }
                    },
                    send: |key: &str| {
                        #[cfg(target_os = "macos")]
                        let r = injector.locate_and_send_key_bound_deadline(pid, key, &spec, None, crate::inject::macos_console::ScreenReadTarget::current(pid).as_ref());
                        #[cfg(not(target_os = "macos"))]
                        let r = injector.locate_and_send_key_spec(pid, key, &spec);
                        if !r.as_ref().err().is_some_and(|error| key_definitely_unsent(error)) { touched.set(true); }
                        if r.is_ok() {
                            key_delay();
                        }
                        r
                    },
                    settle: key_delay,
                };
                let out = crate::inject::mode::run_codex_menu_open(
                    || {
                        #[cfg(target_os = "macos")]
                        {
                            // macOS：文本 + 自带提交（不改；锁序测试依赖「一次开菜单」）
                            let result = injector.locate_and_inject_bound(pid, "/permissions", &spec, crate::inject::macos_console::ScreenReadTarget::current(pid).as_ref());
                            if !result.as_ref().err().is_some_and(|error| key_definitely_unsent(error)) { touched.set(true); }
                            result
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            // Critical 3 / D20：写草稿（无尾回车）→ 等屏面判据（草稿/
                            // 补全回显在场、菜单尚未画出）→ 发一次 Tab。提交键 Tab 由
                            // 3787fa7d 用户实测定案，不得回归为 Enter；固定 sleep 后
                            // 盲发已删除。
                            let rounds = crate::inject::timing::poll_rounds(
                                crate::inject::timing::CODEX_MENU_OPEN_POLL_TOTAL_MS,
                            );
                            let mut write = || {
                                let result = injector.locate_and_inject_draft_spec(pid, "/permissions", &spec);
                                if !result.as_ref().err().is_some_and(|error| key_definitely_unsent(error)) { touched.set(true); }
                                result
                            };
                            let mut ready = || (menu_guard_st.screen_probe)(&do_sid, pid);
                            let mut send = |key: &str| {
                                let result = injector.locate_and_send_key_spec(pid, key, &spec);
                                if !result.as_ref().err().is_some_and(|error| key_definitely_unsent(error)) { touched.set(true); }
                                result
                            };
                            draft_then_gated_submit(
                                &mut write, &mut ready, rounds, "tab", &mut send,
                                || std::thread::sleep(std::time::Duration::from_millis(
                                    crate::inject::timing::POLL_STEP_MS,
                                )),
                            )
                        }
                    },
                    || {
                        #[cfg(target_os = "macos")]
                        { poll_menu_options_with(|| (menu_guard_st.screen_probe)(&do_sid, pid)) }
                        #[cfg(not(target_os = "macos"))]
                        { poll_menu_options(pid) }
                    },
                    || {
                        std::thread::sleep(std::time::Duration::from_millis(
                            crate::inject::timing::MODE_STEP_MIN_GAP_MS,
                        ))
                    },
                    &mut terminal,
                );
                Ok(out.and_then(|opts| {
                    let lines = (menu_guard_st.screen_probe)(&do_sid, pid)
                        .ok_or("INJECT_MANUAL_CHECK: 权限菜单已操作但屏读不可用，请在终端核对")?;
                    let (stage, current, identity) = codex_menu_screen_snapshot(&do_sid, pid, &lines)
                        .ok_or("INJECT_MANUAL_CHECK: 权限菜单已操作但界面无法确认，请在终端核对")?;
                    if stage != "menu" || current.iter().map(|item| (item.number, &item.label)).ne(opts.iter().map(|item| (item.number, &item.label))) {
                        return Err("INJECT_MANUAL_CHECK: 权限菜单已操作后发生变化，请在终端核对".into());
                    }
                    let identity = observe_menu_identity(&menu_guard_st.capability_table, &do_sid, Some((&stage, &identity)))
                        .ok_or("INJECT_MANUAL_CHECK: 菜单身份不可用，请核对终端")?;
                    Ok((opts, identity))
                }))
                };
                let outcome = run_guard();
                if touched.get() {
                    let result = match &outcome { Ok(Ok(_)) => "ok".to_string(), Ok(Err(error)) | Err(error) => format!("failed:{error}") };
                    endpoint_audit(&menu_guard_st, &open_audit.0, &open_audit.1, &open_audit.2, &do_sid, &open_audit.3, "mode", &result);
                }
                outcome
            },
        )
        .await;
        if matches!(&r, Ok(Err(error)) if error == "blocked_by_dialog") {
            return mode_menu_err(
                StatusCode::CONFLICT,
                "blocked_by_dialog",
                Some(DIALOG_BLOCKS_CONTROL_REASON),
            );
        }
        if matches!(&r, Ok(Err(error)) if error == "screen_unavailable")
            || matches!(&r, Ok(Ok(Err(error))) if error.starts_with("INJECT_NO_SCREEN:"))
        {
            return mode_menu_err(StatusCode::CONFLICT, "screen_unavailable", None);
        }
        let (result_str, response) = match r {
            Ok(Ok(Ok((opts, identity)))) => {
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
                            "screenIdentity": identity,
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
        let _ = result_str;
        return response;
    }
    // ===== pick：硬前置（overlay 在屏）→ 发数字键 → 确认框 / 回执 =====
    let Some(number) = req.number else {
        return bad_request();
    };
    let pick_sid = sid.clone();
    let pick_st = st.clone();
    let expected_screen_identity = req.screen_identity.clone();
    let pick_audit = (
        device_id.clone(),
        device_name.clone(),
        tool.clone(),
        menu_audit_content("pick", Some(number)),
    );
    let r = tokio::task::spawn_blocking(move || -> Result<PickOutcome, String> {
        let Some(_guard) = crate::inject::queue::try_acquire_inflight(&pick_sid) else {
            return Err("RAPI_DELIVERY_BUSY: 投递进行中，请稍后重试".to_string());
        };
        #[cfg(target_os = "macos")]
        let _target_scope = crate::inject::macos_console::ScopedScreenTarget::begin();
        let touched = std::cell::Cell::new(false);
        let outcome = (|| -> Result<PickOutcome, String> {
            let screen = (pick_st.screen_probe)(&pick_sid, pid).ok_or("menu_screen_unavailable")?;
            let Some((stage, options, digest)) =
                codex_menu_screen_snapshot(&pick_sid, pid, &screen)
            else {
                observe_menu_screen(&pick_st.capability_table, &pick_sid, pid, &screen);
                return Err("menu_stale_screen".into());
            };
            let Some(identity) =
                signed_screen_identity(&pick_st.capability_table, &pick_sid, &stage, &digest)
            else {
                observe_menu_screen(&pick_st.capability_table, &pick_sid, pid, &screen);
                return Err("menu_stale_screen".into());
            };
            if expected_screen_identity
                .as_deref()
                .is_none_or(str::is_empty)
                || expected_screen_identity.as_deref() != Some(identity.as_str())
                || !options.iter().any(|option| option.number == number)
            {
                return Err("menu_stale_screen".into());
            }
            let expected_mode = if stage == "confirm" {
                (number == 1).then_some(crate::inject::mode::MamMode::Bypass)
            } else {
                options
                    .iter()
                    .find(|option| option.number == number)
                    .and_then(|option| {
                        crate::inject::mode::MamMode::ALL.into_iter().find(|mode| {
                            crate::inject::mode::menu_target_label("codex", *mode).is_some_and(
                                |label| {
                                    option
                                        .label
                                        .to_lowercase()
                                        .starts_with(&label.to_lowercase())
                                },
                            )
                        })
                    })
            };
            let key_delay = || {
                std::thread::sleep(std::time::Duration::from_millis(
                    crate::inject::families::SUBMIT_DELAY_MS,
                ))
            };
            // **T4-F4 基线**（spec §3.2 pick 前读闸「记基线」）：发键前的屏 capture——
            // Done 路的核验判据升级为内容集差分（`event_line_is_new`）：回执行必须
            // **新于基线**才算本次成功的证据（旧行留存/重复选择不作证据——R1c）。
            let baseline =
                std::cell::RefCell::new(crate::inject::mode::capture_mode_switch_baseline(&screen));
            let mut terminal = crate::inject::mode::Closures {
                read: || {
                    let lines = (pick_st.screen_probe)(&pick_sid, pid)?;
                    observe_menu_screen(&pick_st.capability_table, &pick_sid, pid, &lines);
                    Some(lines)
                },
                send: |key: &str| {
                    let current = (pick_st.screen_probe)(&pick_sid, pid)
                        .ok_or("INJECT_NO_SCREEN: 发键前读不到终端屏面")?;
                    let fresh = codex_menu_screen_snapshot(&pick_sid, pid, &current);
                    if !fresh
                        .as_ref()
                        .is_some_and(|(fresh_stage, fresh_options, fresh_digest)| {
                            fresh_stage == &stage
                                && fresh_digest == &digest
                                && fresh_options
                                    .iter()
                                    .any(|option| option.number.to_string() == key)
                        })
                    {
                        observe_menu_screen(&pick_st.capability_table, &pick_sid, pid, &current);
                        return Err("INJECT_MANUAL_CHECK: 菜单屏面已变化，请重新读取".into());
                    }
                    baseline.borrow_mut().event_lines.extend(
                        crate::inject::mode::capture_mode_switch_baseline(&current).event_lines,
                    );
                    #[cfg(target_os = "macos")]
                    let r = injector.locate_and_send_key_bound_deadline(
                        pid,
                        key,
                        &spec,
                        None,
                        crate::inject::macos_console::ScreenReadTarget::current(pid).as_ref(),
                    );
                    #[cfg(not(target_os = "macos"))]
                    let r = injector.locate_and_send_key_spec(pid, key, &spec);
                    if !r
                        .as_ref()
                        .err()
                        .is_some_and(|error| key_definitely_unsent(error))
                    {
                        touched.set(true);
                    }
                    if !r
                        .as_ref()
                        .err()
                        .is_some_and(|error| key_definitely_unsent(error))
                    {
                        let mut entries = pick_st
                            .capability_table
                            .menu_screens
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        if let Some(entry) = entries.get_mut(&pick_sid) {
                            entry.consumed = true;
                        }
                    }
                    if r.is_ok() {
                        key_delay();
                    }
                    r
                },
                settle: key_delay,
            };
            let mut initial_screen = Some(screen);
            let pick = crate::inject::mode::run_codex_menu_pick(
                number,
                || {
                    let lines = initial_screen
                        .take()
                        .or_else(|| (pick_st.screen_probe)(&pick_sid, pid))?;
                    observe_menu_screen(&pick_st.capability_table, &pick_sid, pid, &lines);
                    Some(lines)
                },
                || {
                    #[cfg(target_os = "macos")]
                    {
                        poll_confirm_cluster_with(|| {
                            let lines = (pick_st.screen_probe)(&pick_sid, pid)?;
                            observe_menu_screen(&pick_st.capability_table, &pick_sid, pid, &lines);
                            Some(lines)
                        })
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        poll_confirm_cluster(pid)
                    }
                },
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
                    let identity = (pick_st.screen_probe)(&pick_sid, pid)
                        .and_then(|lines| codex_menu_screen_snapshot(&pick_sid, pid, &lines))
                        .filter(|(stage, options, _)| {
                            stage == "confirm"
                                && options
                                    .iter()
                                    .map(|item| (item.number, &item.label))
                                    .eq(opts.iter().map(|item| (item.number, &item.label)))
                        })
                        .and_then(|(stage, _, digest)| {
                            observe_menu_identity(
                                &pick_st.capability_table,
                                &pick_sid,
                                Some((&stage, &digest)),
                            )
                        });
                    Ok(PickOutcome::Confirm(opts, identity))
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
                                || {
                                    let lines = (pick_st.screen_probe)(&pick_sid, pid)?;
                                    observe_menu_screen(
                                        &pick_st.capability_table,
                                        &pick_sid,
                                        pid,
                                        &lines,
                                    );
                                    Some(lines)
                                },
                                || {
                                    std::thread::sleep(std::time::Duration::from_millis(
                                        POLL_STEP_MS,
                                    ))
                                },
                                |ls| {
                                    crate::inject::mode::latest_new_permission_receipt(
                                        ls,
                                        &baseline.borrow(),
                                    )
                                    .filter(|line| {
                                        crate::inject::mode::parse_codex_permission_event_line(line)
                                            == expected_mode
                                    })
                                },
                            );
                            observe_menu_screen(&pick_st.capability_table, &pick_sid, pid, &after);
                            return Ok(PickOutcome::Done {
                                receipt: new_receipt,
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
                            NewReceipt,
                        }
                        let (poll, after) = crate::inject::mode::poll_screen_until(
                            rounds,
                            || {
                                let lines = (pick_st.screen_probe)(&pick_sid, pid)?;
                                observe_menu_screen(
                                    &pick_st.capability_table,
                                    &pick_sid,
                                    pid,
                                    &lines,
                                );
                                Some(lines)
                            },
                            || std::thread::sleep(std::time::Duration::from_millis(POLL_STEP_MS)),
                            |ls| {
                                if crate::inject::mode::latest_new_permission_receipt(
                                    ls,
                                    &baseline.borrow(),
                                )
                                .is_some()
                                {
                                    return Some(CancelPoll::NewReceipt);
                                }
                                if codex_menu_screen_snapshot(&pick_sid, pid, ls)
                                    .is_some_and(|(stage, _, _)| stage == "menu")
                                {
                                    return Some(CancelPoll::Cancelled);
                                }
                                None
                            },
                        );
                        observe_menu_screen(&pick_st.capability_table, &pick_sid, pid, &after);
                        match poll {
                            // 预期形态：确认框消失、菜单回到屏上、无新回执行 → 已取消
                            Some(CancelPoll::Cancelled) => {
                                return Ok(PickOutcome::ConfirmCancelled)
                            }
                            // 异常：Cancel 却打了新回执行——如实上交，不装「已取消」
                            Some(CancelPoll::NewReceipt) => {
                                return Ok(PickOutcome::ConfirmCancelledUncertain);
                            }
                            // 窗尽：键被吞或状态不明——如实交回用户
                            // （Confirm 空表 → 前端提示重新读取）
                            None => return Ok(PickOutcome::ConfirmCancelledUncertain),
                        }
                    }
                    // 菜单阶段 Done：回执核验 = **新于基线**的回执行（内容集差分；
                    // 目标档未知——用户点的是屏上编号——故按「锚在屏」取最新，但旧行
                    // 不作本次证据）
                    let seen = crate::inject::mode::latest_new_permission_receipt(
                        &screen,
                        &baseline.borrow(),
                    )
                    .filter(|line| {
                        crate::inject::mode::parse_codex_permission_event_line(line)
                            == expected_mode
                    });
                    Ok(PickOutcome::Done { receipt: seen })
                }
            }
        })();
        if touched.get() {
            let result = match &outcome {
                Ok(_) => "ok".to_string(),
                Err(error) => format!("failed:{error}"),
            };
            endpoint_audit(
                &pick_st,
                &pick_audit.0,
                &pick_audit.1,
                &pick_audit.2,
                &pick_sid,
                &pick_audit.3,
                "mode",
                &result,
            );
        }
        outcome
    })
    .await;
    if matches!(&r, Ok(Err(error)) if error == "menu_stale_screen") {
        return mode_menu_err(StatusCode::CONFLICT, "stale_screen", None);
    }
    if matches!(&r, Ok(Err(error)) if error == "menu_screen_unavailable") {
        return mode_menu_err(StatusCode::CONFLICT, "screen_unavailable", None);
    }
    let (result_str, response) = match r {
        Ok(Ok(o)) => {
            // 权限档记忆回填（终审 P0-1）：Done = 权限切换成功的另一条主链——菜单
            // 阶段直达 / 确认框 Yes / Cancel 却打出新回执行的异常态，三者 Done 都
            // 携带「屏上最新回执行 + 底部 6 行窗」。屏面反查可解析档即写「上次切换」
            // （[`remember_permission_tier_from_screen`]：0.154 旧锚行不进解析不写、
            // 不猜档）；Confirm / confirm-cancelled / 不确定态走不到本臂（零写入）。
            if let PickOutcome::Done {
                receipt: Some(receipt),
                ..
            } = &o
            {
                remember_permission_tier_from_screen(
                    &st.store,
                    &sid,
                    std::slice::from_ref(receipt),
                );
            }
            let body = match &o {
                PickOutcome::Confirm(opts, identity) => {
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
                        "screenIdentity": identity,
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
    let _ = result_str;
    response
}

/// pick 的走向（端点内部类型）
enum PickOutcome {
    /// 屏上出现 Full Access 二次确认框——选项表交用户点
    Confirm(Vec<crate::inject::dialog::DialogOption>, Option<String>),
    /// 确认框在屏但选项读不到
    ConfirmUnreadable,
    /// 确认框阶段发 2（Cancel）→ 确认框消失、菜单回到屏上、无新回执行 = 已取消
    /// （T4-F4 新回执态 `{status:"confirm-cancelled"}`，前端据此重开菜单表）
    ConfirmCancelled,
    /// 确认框阶段发 2（Cancel）但终端状态未按预期（确认框仍在/读不到屏/无菜单）
    /// ——不装「已取消」，按 confirm 空表交回用户重新读取
    ConfirmCancelledUncertain,
    /// 无确认框：`receipt` = 屏上读到的成功回执行原文（None = 未读到）。
    /// 仅匹配目标档且新于动作前基线的事件行可作为回执。
    Done { receipt: Option<String> },
}

/// composer 行文本（footer 之上最近的光标标记行）——与
/// [`crate::inject::mode::codex_composer_text`] 的行定位同源，但**不做 overlay bail**：
/// 本判据要在「菜单已画出、composer 位置仍残留 `/permissions`」的屏上也拿到 composer
/// 文本，才能由 `codex_menu_options(...).is_none()` 这道防线真正拦住第二次提交。
/// 对话流中部（footer 之上更远）的历史回显 `› /permissions` 不会被选中。
#[cfg(any(test, not(target_os = "macos")))]
fn composer_line_text(lines: &[String]) -> Option<String> {
    let footer = lines.iter().rposition(|line| {
        line.contains(" · ") && crate::inject::dialog::parse_option_line(line).is_none()
    })?;
    for line in lines[..footer].iter().rev() {
        if crate::inject::dialog::parse_option_line(line).is_some() {
            continue; // 菜单高亮行 `› 2. …` 不是 composer
        }
        let (rest, marked) = crate::inject::dialog::strip_cursor_marker(line);
        if marked {
            return Some(rest.trim().to_string());
        }
    }
    None
}

/// 【Critical 3 / D20】把「写草稿 → 等屏面判据 → 发一次提交键」做成单一缝：
/// `write_draft` 只写正文（无尾回车）；`submit_ready(&lines)` 是屏面判据，
/// 返回 true 时**恰好**发一次 `submit_key`（codex `/permissions` = Tab，
/// 2026-10-10 3787fa7d 用户实测「enter→tab」定案，不得反向回归）。
/// 屏面判据始终不满足 → **零提交键**、如实 Err，绝不固定延时盲发。
///
/// 轮询复用现有 `CODEX_MENU_OPEN_POLL_TOTAL_MS` / `POLL_STEP_MS` 窗（与菜单
/// 选项轮询同量级，命中即停）。`settle` 由调用方装配（生产 = 空操作——轮询
/// 步长本身就是等待；测试 = 空操作）。
#[cfg(any(test, not(target_os = "macos")))]
fn draft_then_gated_submit<D, P, S, K>(
    write_draft: &mut D,
    submit_ready: &mut P,
    rounds: u32,
    submit_key: &str,
    send_key: &mut S,
    mut settle: K,
) -> Result<(), String>
where
    D: FnMut() -> Result<(), String>,
    P: FnMut() -> Option<Vec<String>>,
    S: FnMut(&str) -> Result<(), String>,
    K: FnMut(),
{
    write_draft()?;
    for _ in 0..rounds.max(1) {
        if submit_ready().is_some_and(|lines| {
            let lowered: Vec<String> = lines.iter().map(|l| l.to_lowercase()).collect();
            // 判据 = **composer 行**（footer 之上最近的光标标记行）出现 `/permissions`
            // 草稿/补全回显，且权限菜单尚未画出（已画出即上一轮已提交，绝不发第二次）。
            // 只认 composer 行是关键：`read_screen_window` 返回整个可见窗，对话流中部的
            // 历史回显 `› /permissions`（mode.rs::composer_residue 登记的形态）绝不能
            // 让空 composer 误判成「草稿已写出」——否则会把 Tab 盲发到空输入行（D20）。
            composer_line_text(&lines)
                .is_some_and(|text| text.to_lowercase().contains("/permissions"))
                && crate::inject::mode::codex_menu_options(&lines, &lowered).is_none()
                && !crate::inject::mode::codex_approval_box_present(&lowered)
        }) {
            return send_key(submit_key);
        }
        settle();
    }
    Err(
        "INJECT_SCREEN_UNREADY: 终端未出现命令草稿/补全回显——未发提交键，请人工核对终端"
            .to_string(),
    )
}

#[cfg(target_os = "macos")]
fn poll_menu_options_with(
    mut read: impl FnMut() -> Option<Vec<String>>,
) -> Result<Option<Vec<crate::inject::dialog::DialogOption>>, String> {
    let rounds =
        crate::inject::timing::poll_rounds(crate::inject::timing::CODEX_MENU_OPEN_POLL_TOTAL_MS)
            .max(1);
    for i in 0..rounds {
        if let Some(lines) = read() {
            let lowered: Vec<String> = lines.iter().map(|line| line.to_lowercase()).collect();
            if let Some(options) = crate::inject::mode::codex_menu_options(&lines, &lowered) {
                return Ok(Some(options));
            }
        }
        if i + 1 < rounds {
            std::thread::sleep(std::time::Duration::from_millis(POLL_STEP_MS));
        }
    }
    Ok(None)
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

/// 其余平台无屏读。
#[cfg(not(any(windows, target_os = "macos")))]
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
    let probe_st = st.clone();
    let probe_sid = sid.clone();
    let found = tokio::task::spawn_blocking(move || {
        (probe_st.session_source)()
            .sessions
            .into_iter()
            .find(|s| s.id == probe_sid)
    })
    .await;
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
    let r = tokio::task::spawn_blocking(
        move || -> (String, Vec<serde_json::Value>, Option<String>) {
            let Some(_guard) = crate::inject::queue::try_acquire_inflight(&read_sid) else {
                return ("busy".to_string(), Vec::new(), None);
            };
            #[cfg(target_os = "macos")]
            let _target_scope = crate::inject::macos_console::ScopedScreenTarget::begin();
            let Some(lines) = (read_st.screen_probe)(read_sid.as_str(), pid) else {
                return ("screen_unavailable".to_string(), Vec::new(), None);
            };
            #[cfg(target_os = "macos")]
            if read_st.injector.requires_bound_target()
                && crate::inject::macos_console::ScreenReadTarget::current(pid).is_none()
            {
                return ("screen_unavailable".to_string(), Vec::new(), None);
            }
            let snapshot = codex_menu_screen_snapshot(&read_sid, pid, &lines);
            let identity = observe_menu_screen(&read_st.capability_table, &read_sid, pid, &lines);
            if let Some((stage, options, _)) = snapshot {
                let items = options
                    .iter()
                    .map(|option| {
                        serde_json::json!({
                            "number": option.number,
                            "label": option.label,
                            "highlighted": option.highlighted,
                        })
                    })
                    .collect();
                (stage, items, identity)
            } else {
                let lowered = lines
                    .iter()
                    .map(|line| line.to_lowercase())
                    .collect::<Vec<_>>();
                let uncertain = crate::inject::mode::codex_overlay_kind(&lowered).is_some()
                    && !crate::inject::mode::codex_composer_present(&lines);
                (
                    if uncertain {
                        "screen_unavailable"
                    } else {
                        "none"
                    }
                    .to_string(),
                    Vec::new(),
                    None,
                )
            }
        },
    )
    .await;
    match r {
        Ok((status, _, _)) if status == "busy" || status == "screen_unavailable" => {
            mode_menu_err(StatusCode::CONFLICT, &status, None)
        }
        Ok((status, items, identity)) => json_no_store(
            StatusCode::OK,
            serde_json::json!({ "status": status, "options": items, "screenIdentity": identity }),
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
    // **C08 / T01**：终端配置写入必须按冻结身份定位目标。任一身份键在场即视为
    // 新客户端：host 必须匹配、工具必填、**实例 pid 必填且同一**；旧客户端三键
    // 全缺才走既有按 id 查找的兼容路径（迁移边界）。`null`/空串视为「键在场但
    // 无法核验」（fail-closed），绝不与「缺键」合并。校验全部发生在任何屏读/
    // 注入/审计之前——身份不符 = 零写。
    let identity_requested = mode_identity_present(&req);
    let mut tools: Vec<String> = Vec::new();
    let mut expected_pid: Option<u32> = None;
    if identity_requested {
        let expected_host = req
            .expected_host_id
            .as_ref()
            .and_then(|value| value.as_deref())
            .unwrap_or("");
        if let Some(response) = confirmed_host_guard(&st, expected_host) {
            return response;
        }
        let agent_raw = req.agent_type.as_ref().and_then(|value| value.as_ref());
        tools = normalize_tool_param(agent_raw.filter(|value| !value.trim().is_empty()));
        if tools.is_empty() {
            return tool_required_response();
        }
        // 实例证据必填：null / 缺键 / 0 都不能证明「还是原进程」→ 零写。
        expected_pid = match req.expected_pid.as_ref().and_then(|value| *value) {
            Some(pid) if pid > 0 => Some(pid),
            _ => return target_changed_response(),
        };
    }
    let Some((device_id, device_name)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    // 会话查找 + 组推断 + 序列构造（一个 spawn_blocking；锁纪律同 approve）；
    // 动作路径（写终端换模式）：取新鲜快照
    let probe_st = st.clone();
    let probe_sid = sid.clone();
    let probe_tools = tools.clone();
    let probe_pid = expected_pid;
    let lookup = match tokio::task::spawn_blocking(move || -> Result<_, String> {
        let session = select_mode_session(
            probe_st.fresh_session_source().sessions,
            &probe_sid,
            &probe_tools,
            probe_pid,
        )
        .map_err(|err| err.code().to_string())?;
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
        if cfg!(target_os = "macos")
            && !matches!(tool.as_str(), "kimi" | "codex")
            && matches!(plan, crate::inject::mode::ModeSwitchPlan::Menu { .. })
        {
            return Err("no_mechanism".to_string());
        }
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
    // `before` = lookup 阶段的**过期基线**，仅保留供查找期语义说明；切档的预期档
    // 一律用持锁重读（Important 7），故此值在动作路径不再被消费。
    let (session, tool, group, plan, readback, label, _before) = match lookup {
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
            // **C08 / T01**：目标身份不符一律可识别拒绝且零写。tool_required /
            // tool_mismatch / target_changed 使用与 C04 同族的响应形状；no_session
            // 维持 404。拒绝发生在任何屏读/注入/审计之前。
            if code == "tool_required" {
                return tool_required_response();
            }
            if code == "tool_mismatch" {
                return tool_mismatch_response();
            }
            if code == "target_changed" {
                return target_changed_response();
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
    // 运行中门与屏读无关：先判，避免「无屏读」把明确的忙拒绝伪装成屏不可用。
    let is_running = crate::inject::queue::is_running(&session.status);
    if crate::inject::mode::mode_switch_block(&tool, group, mode, is_running, false, false)
        == Some(crate::inject::mode::SwitchBlock::CodexPlanBusy)
    {
        return json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "status": "failed",
                "error": "RAPI_MODE_BUSY: codex 运行中不接受模式切换（shift+tab），请等回合结束后重试",
            }),
        );
    }
    let probe_st = st.clone();
    let probe_pid = session.pid;
    let probe_sid_for_log = sid.clone();
    #[cfg(target_os = "macos")]
    let probe_tool = tool.clone();
    let (dialog_options, screen_interaction, screen_unavailable) =
        match tokio::task::spawn_blocking(move || {
            #[cfg(target_os = "macos")]
            {
                match (probe_st.screen_probe)(probe_sid_for_log.as_str(), probe_pid) {
                    Some(lines) => {
                        // Kimi 权限菜单同样是「活动交互面板」：即使不进审批选项
                        // 解析器，也必须按对话框在场阻断控制类注入。
                        let kimi_menu =
                            probe_tool == "kimi" && macos_kimi_permission_window(&lines).is_some();
                        let options = macos_approval_dialog_options(&lines)
                            .or_else(|| kimi_menu.then(Vec::new));
                        (
                            options,
                            kimi_menu || !macos_mode_screen_safe(&probe_tool, &lines),
                            false,
                        )
                    }
                    None => (None, false, true),
                }
            }
            #[cfg(not(target_os = "macos"))]
            {
                (
                    (probe_st.dialog_probe)(probe_sid_for_log.as_str(), probe_pid),
                    false,
                    false,
                )
            }
        })
        .await
        {
            Ok(v) => v,
            Err(e) => {
                // 探针任务本身 panic（join 失败）：按「无法判定」处理（放行 + 未检测标注），
                // 不把基础设施异常转成对用户的拒绝
                log::error!("session-mode 对话框在场探测任务异常: {e}");
                (None, false, true)
            }
        };
    if cfg!(target_os = "macos") && screen_unavailable {
        return json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({ "status": "held", "error": "screen_unavailable" }),
        );
    }
    // 屏读有内容但无法证明安全输入区（且没有可解析的编号对话框）：同样拒绝盲发，
    // 但与「待决对话框」区分开——编号正文不是对话框，原因是输入区不可证。
    if cfg!(target_os = "macos") && screen_interaction && dialog_options.is_none() {
        return json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({
                "status": "held",
                "error": "screen_unavailable",
                "reason": "INJECT_SCREEN_UNVERIFIED: 无法确认终端安全输入区（屏读未见空输入框），已拒绝盲发——请到终端操作",
            }),
        );
    }
    let dialog_checked = dialog_options.is_some() || screen_interaction;
    let dialog_blocked = screen_interaction
        || crate::inject::dialog::blocks_control_injection(dialog_options.as_deref());
    // kimi × 问答待决（消息尾部形态；只对 kimi 读页——判定表只消费 kimi 格）
    let question_pending = if tool == "kimi" {
        let ms = st.clone();
        let p_sid = sid.clone();
        let p_tool = tool.clone();
        match tokio::task::spawn_blocking(move || {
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
                    "error": "RAPI_MODE_BUSY: codex 运行中不接受模式切换（shift+tab），请等回合结束后重试",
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
    // Important 7：注入闭包内要重读基线并跑有界回读——带上工具/组/目标/会话副本
    let mode_for_inject = mode;
    let confirmed_step_from = req
        .expected_current
        .as_deref()
        .and_then(crate::inject::mode::MamMode::parse);
    let confirmed_step_widen = req.confirm_widen;
    let readback_for_inject = readback;
    let plan_label = label.to_string();
    // codex toggle 臂的屏读缝要的 sid 副本（闭包 move 走 sid 前再克隆一份；st 是
    // Arc 每处各自 clone）
    let switch_sid_for_screen = sid.clone();
    // 屏读缝专用的 st 副本（spawn_blocking 是 move 闭包——闭包内再 clone 外层 st
    // 会把外层 st 一起 move 走，审计/回读段还要用它，故在闭包外备好）
    let screen_st = st.clone();
    #[cfg(target_os = "macos")]
    let switch_audit = (
        device_id.clone(),
        device_name.clone(),
        tool.clone(),
        mode_audit_content(group, label),
    );
    // **C08 / T01 首副作用边界复核**：注入闭包内（已持 INFLIGHT）重新按冻结身份
    // 解析目标——探测与注入之间进程被 resume/替换或宿主换绑时，**零投递**。
    // 拒绝用独立前缀上报：外层据此返回 4xx 拒绝（与投递失败 200 failed 分开），
    // 不落审计、不进入任何注入。
    const MODE_TARGET_REJECT: &str = "mode_target_reject:";
    let inject_identity = identity_requested;
    let inject_tools = tools.clone();
    let inject_pid = expected_pid;
    let inject_expected_host = req
        .expected_host_id
        .as_ref()
        .and_then(|value| value.as_deref())
        .unwrap_or("")
        .to_string();
    // ===== 注入：三路（Key / Text / Menu 两段式/三段式）=====
    //
    // 忙让位（None 哨兵）表达为外层 Option 的 `?`：None = 忙（不投递亦不落审计），
    // Some(inner) = 真投递（inner 是投递结果）
    let attempt = tokio::task::spawn_blocking(move || {
        let _guard = crate::inject::queue::try_acquire_inflight(&switch_sid)?;
        #[cfg(target_os = "macos")]
        let _target_scope = crate::inject::macos_console::ScopedScreenTarget::begin();
        if inject_identity {
            if confirmed_host_guard(&screen_st, &inject_expected_host).is_some() {
                return Some((
                    Err(format!("{MODE_TARGET_REJECT}host_changed")),
                    None,
                    None,
                    None,
                    false,
                    false,
                ));
            }
            // **同一份新鲜快照**同时用于身份/实例与健康度判定（探测后、注入前）。
            let snapshot = screen_st.fresh_session_source();
            let current = match select_mode_session(
                snapshot.sessions,
                &switch_sid,
                &inject_tools,
                inject_pid,
            ) {
                Ok(session) => session,
                Err(err) => {
                    return Some((
                        Err(format!("{MODE_TARGET_REJECT}{}", err.code())),
                        None,
                        None,
                        None,
                        false,
                        false,
                    ));
                }
            };
            if current.pid != pid || current.agent_type.tool_id() != tool_for_inject.as_str() {
                return Some((
                    Err(format!("{MODE_TARGET_REJECT}target_changed")),
                    None,
                    None,
                    None,
                    false,
                    false,
                ));
            }
            if codex_app_form(&current) {
                return Some((
                    Err(format!("{MODE_TARGET_REJECT}{APP_FORM_PENDING_CODE}")),
                    None,
                    None,
                    None,
                    false,
                    false,
                ));
            }
        }
        #[cfg(target_os = "macos")]
        let initial_mode_screen = match (screen_st.screen_probe)(&switch_sid_for_screen, pid) {
            None => {
                return Some((
                    Err(format!("{MODE_TARGET_REJECT}screen_unavailable")),
                    None,
                    None,
                    None,
                    false,
                    false,
                ));
            }
            Some(lines) if !macos_mode_screen_safe(&tool_for_inject, &lines) => {
                return Some((
                    Err(format!("{MODE_TARGET_REJECT}blocked_by_dialog")),
                    None,
                    None,
                    None,
                    false,
                    false,
                ));
            }
            Some(lines) => lines,
        };
        // **Important 7 + review Important 1**：lookup 阶段的 `before` 是锁外快照，
        // 取锁到投递之间可能已被并发切档改写。只有**步进组**（claude/opencode）的
        // 预期档依赖切前当前档，才在持锁后重读基线；直达组（codex/kimi）的预期
        // 档 = 目标档，多读一帧会打乱既有屏序（Codex 差分前读 / Kimi 菜单失败
        // 用例的探针次数），故一律不读。macOS 已读过的 initial_mode_screen 复用。
        let needs_locked_baseline =
            crate::inject::mode::is_step_group(&tool_for_inject, group_for_inject);
        #[cfg(target_os = "macos")]
        let locked_before = if needs_locked_baseline {
            crate::inject::mode::parse_axis_from_screen(
                &tool_for_inject,
                group_for_inject,
                &initial_mode_screen,
            )
        } else {
            None
        };
        #[cfg(not(target_os = "macos"))]
        let locked_before = if needs_locked_baseline {
            read_screen_for_readback(
                &screen_st,
                switch_sid_for_screen.as_str(),
                pid,
                readback_for_inject,
            )
            .and_then(|lines| {
                crate::inject::mode::parse_axis_from_screen(
                    &tool_for_inject,
                    group_for_inject,
                    &lines,
                )
            })
        } else {
            None
        };
        // **T5 P1 口径（评审确认）**：区分「输入上下文是否安全发键」与「当前档是否
        // 可识别」。上下文可靠时，一次相对步进是允许的；当前档未知**不阻止**发送，
        // 而是让回读降级为 Unverifiable（expected=None → 只读一拍、不谎报成功）。
        // 因此这里只要求**输入区证据**（同帧活动输入区），不要求档位识别。
        #[cfg(not(target_os = "macos"))]
        if needs_locked_baseline {
            let input_proven = read_screen_for_readback(
                &screen_st,
                switch_sid_for_screen.as_str(),
                pid,
                readback_for_inject,
            )
            .is_some_and(|lines| {
                crate::inject::mode::screen_has_input_context(&tool_for_inject, &lines)
            });
            if !input_proven {
                return Some((
                    Err(format!("{MODE_TARGET_REJECT}input_not_proven")),
                    None,
                    None,
                    None,
                    false,
                    false,
                ));
            }
        }
        // **macOS 未知档口径**（P1，与前端同一政策）：opencode/kimi 的模式轴允许
        // 「已证安全的相对动作 + 有界回读」（expected=None → Unverifiable，不推算
        // 目标、不重复按键）；claude 的环含完全信任档 → 未知时拒绝。
        #[cfg(target_os = "macos")]
        if needs_locked_baseline && locked_before.is_none() && tool_for_inject.as_str() == "claude"
        {
            return Some((
                Err(format!("{MODE_TARGET_REJECT}current_unknown")),
                None,
                None,
                None,
                false,
                false,
            ));
        }
        let touched = std::cell::Cell::new(false);
        // **锁内帧**（P1）：verified_read 的 verify 回调把**平台锁内的最终屏**
        // 存下来，既决定写资格（回调返回值），也作为模式基线——锁外预读帧不得
        // 充当基线（等锁期间终端可能已切档/换屏）。
        #[allow(clippy::redundant_clone)]
        let locked_frame: std::cell::RefCell<Option<Vec<String>>> = std::cell::RefCell::new(None);
        let _ = &locked_frame; // macOS 不消费锁内帧（底层已用绑定目标复核）
                               // 角色标记是线程局部状态：进入本请求先清掉任何残留（上一次编排异常时
                               // 可能未消费），保证本次首个写入的 selected/final_key 判定只反映本次动作。
        let _ = crate::inject::mode::take_final_confirm_role();
        // 第八轮复审 Important 1：非 macOS 的写入/复位分离——写入已成功而复位
        // 失败时，不得压成普通投递失败（会丢失 key_sent 与回读、审计语义）。
        // 复位故障单独收集，最终以 key_sent + release 提示如实回报。
        let release_fault = std::cell::Cell::new(None::<u32>);
        // 最后已写阶段（由各步真实写入推进，不靠 touched 推断零写）
        let written_stage = std::cell::Cell::new(None::<crate::inject::queue::WriteStage>);
        // **独立写入事实**（P1 复审）：任何实际写入都置位——包括不推进阶段的
        // 清理 Esc 或编排未映射动作。deliveryFact 据此判「可能已写」，绝不因
        // stage 未推进而谎报 definitely_unsent。
        let any_write = std::cell::Cell::new(false);
        let send_key = |key: &str| {
            #[cfg(target_os = "macos")]
            let result = injector.locate_and_send_key_bound_deadline(
                pid,
                key,
                &spec,
                None,
                crate::inject::macos_console::ScreenReadTarget::current(pid).as_ref(),
            );
            #[cfg(not(target_os = "macos"))]
            let result = match injector.locate_and_send_key_spec_release(pid, key, &spec) {
                Ok(release) => {
                    if let Some(code) = release {
                        release_fault.set(Some(code));
                    }
                    written_stage.set(Some(crate::inject::queue::WriteStage::FinalKey));
                    any_write.set(true);
                    Ok(())
                }
                Err(error) => Err(error),
            };
            if !result
                .as_ref()
                .err()
                .is_some_and(|error| key_definitely_unsent(error))
            {
                touched.set(true);
            }
            result
        };
        let send_text = |text: &str| {
            #[cfg(target_os = "macos")]
            let result = injector.locate_and_inject_bound(
                pid,
                text,
                &spec,
                crate::inject::macos_console::ScreenReadTarget::current(pid).as_ref(),
            );
            #[cfg(not(target_os = "macos"))]
            let result = match injector.locate_and_inject_spec_release(pid, text, &spec) {
                Ok(release) => {
                    if let Some(code) = release {
                        release_fault.set(Some(code));
                    }
                    // 文本注入内嵌提交回车 → 命令已提交（Text 路 = FinalKey；
                    // kimi 开菜单调用点随后覆盖为 MenuOpen）
                    written_stage.set(Some(crate::inject::queue::WriteStage::FinalKey));
                    any_write.set(true);
                    Ok(())
                }
                Err(error) => Err(error),
            };
            if !result
                .as_ref()
                .err()
                .is_some_and(|error| key_definitely_unsent(error))
            {
                touched.set(true);
            }
            result
        };
        let result = match plan {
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
                    let read_screen = move || {
                        let lines = (toggle_st.screen_probe)(toggle_sid.as_str(), pid)?;
                        #[cfg(target_os = "macos")]
                        if !macos_mode_screen_safe("codex", &lines) {
                            return None;
                        }
                        Some(lines)
                    };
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
                            let r = send_key(key);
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
                } else if needs_locked_baseline {
                    // **同锁内输入区复核**（P1）：步进组的 shift+tab/tab 必须经过
                    // Windows 的「同一控制台锁 + 同一 attach 内读屏→验证→发键」原语，
                    // 锁外预读不足以覆盖「等锁期间终端结构改变」。验证不过 → 零键。
                    #[cfg(not(target_os = "macos"))]
                    {
                        let tool_id = tool_for_inject.clone();
                        let verify = |lines: &[String]| -> Result<(), String> {
                            *locked_frame.borrow_mut() = Some(lines.to_vec());
                            if tool_id == "claude"
                                && !claude_step_confirmed(
                                    lines,
                                    group_for_inject,
                                    confirmed_step_from,
                                    mode_for_inject,
                                    identity_requested,
                                    confirmed_step_widen,
                                )
                            {
                                return Err(
                                    "INJECT_SCREEN_ABORT: 模式已变化或未确认，请重新核对终端"
                                        .into(),
                                );
                            }
                            if mode_step_final_screen_safe(&tool_id, group_for_inject, lines) {
                                Ok(())
                            } else {
                                // 复用既有 INJECT_SCREEN_ABORT 语义（写前零写哨兵）。
                                Err("INJECT_SCREEN_ABORT: 锁内屏缺少完整输入区结构——未发任何键"
                                    .into())
                            }
                        };
                        record_verified_mode_write(
                            injector.locate_and_send_key_verified_read_release(
                                pid,
                                key,
                                &spec,
                                None,
                                &verify,
                                &|| Ok(()),
                            ),
                            &release_fault,
                            &written_stage,
                            &any_write,
                            &touched,
                        )
                        .map(|()| InjectAttempt::Plain)
                    }
                    #[cfg(target_os = "macos")]
                    {
                        let verify = |lines: &[String]| -> Result<(), String> {
                            if tool_for_inject == "claude"
                                && !claude_step_confirmed(
                                    lines,
                                    group_for_inject,
                                    confirmed_step_from,
                                    mode_for_inject,
                                    identity_requested,
                                    confirmed_step_widen,
                                )
                            {
                                return Err(
                                    "INJECT_SCREEN_ABORT: 模式已变化或未确认，请重新核对终端"
                                        .into(),
                                );
                            }
                            if macos_mode_screen_safe(&tool_for_inject, lines)
                                && mode_step_final_screen_safe(
                                    &tool_for_inject,
                                    group_for_inject,
                                    lines,
                                )
                            {
                                *locked_frame.borrow_mut() = Some(lines.to_vec());
                                Ok(())
                            } else {
                                Err("INJECT_SCREEN_ABORT: 锁内屏缺少安全输入区——未发任何键".into())
                            }
                        };
                        let target = crate::inject::macos_console::ScreenReadTarget::current(pid);
                        let result = injector.locate_and_send_key_bound_deadline_checked(
                            pid,
                            key,
                            &spec,
                            None,
                            target.as_ref(),
                            Some(&verify),
                            &|| Ok(()),
                        );
                        if result.is_ok() {
                            touched.set(true);
                        }
                        result.map(|()| InjectAttempt::Plain)
                    }
                } else {
                    send_key(key).map(|()| InjectAttempt::Plain)
                }
            }
            crate::inject::mode::ModeSwitchPlan::Text(cmd) => {
                // 斜杠命令按**纯文本注入 + 提交回车**（不走 [mobile] 前缀——那是用户
                // 消息的语义；斜杠命令是控制指令，加前缀会让命令失效）。
                // Critical 3：send_text 走 inject_text_spec，已内嵌唯一一次提交 Enter；
                // 非 macOS 分支原「sleep + 补发 enter」是双回车，已删除。macOS 臂本来就
                // 早退 Ok（结构上无第二 Enter），保持不动。
                send_text(cmd).map(|()| InjectAttempt::Plain)
            }
            crate::inject::mode::ModeSwitchPlan::Menu { open, target } => {
                if tool_for_inject == "codex" {
                    // codex：**编排全权接管**（2026-09-23 数字直达）——段 0 残留防护、
                    // 段 1 开菜单都在 [`run_codex_permission_stages`] 内（open_menu
                    // 闭包注入本命令）。此处**不得**再预注入一遍（同命令两次投递 =
                    // 菜单被 esc/回车错序搅乱——正是本批要消灭的事故形态）。
                    #[cfg(target_os = "macos")]
                    {
                        macos_codex_menu_stages(
                            &screen_st,
                            &switch_sid_for_screen,
                            pid,
                            target,
                            open,
                            &spec,
                            &*injector,
                            &touched,
                        )
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        menu_stages(
                            &tool_for_inject,
                            group_for_inject,
                            target,
                            open,
                            pid,
                            &spec,
                            &injector,
                            &release_fault,
                            &written_stage,
                            &any_write,
                        )
                    }
                } else {
                    // kimi（2026-10-06 探针会话 2.1.1 定案）：第一段 = **文本 + 提交
                    // 回车①**——2.1.1 实测：键入斜杠文本只出现**行内自动补全**（完整
                    // 权限菜单不出现），回车①执行命令后**完整菜单才打开并停留**
                    // （❯ 预选目标档、← current 恒标当前档），回车②（闭环导航发出）
                    // 确认生效。曾短暂改为「纯文本不回车」（5744e45）——探针证实纯
                    // 文本态菜单永不出现、轮询必然扑空，已回退。菜单轮询窗 3s（见
                    // timing::MENU_POLL_TOTAL_MS 的实测依据）。
                    // Critical 3：send_text 的 inject_text_spec 已内嵌回车①（开菜单的
                    // 唯一提交）；原非 macOS 补发 enter = 回车②提前误触，已删除。
                    // 回车②仍由闭环导航（menu_stages / macos_kimi_menu_stages）在
                    // 屏读确认高亮落在目标档后发出，语义不变。
                    match send_text(open) {
                        Ok(()) => {
                            // kimi：开菜单命令已提交（回车①）→ MenuOpen（尚未选档）
                            #[cfg(not(target_os = "macos"))]
                            written_stage.set(Some(crate::inject::queue::WriteStage::MenuOpen));
                            #[cfg(target_os = "macos")]
                            {
                                macos_kimi_menu_stages(
                                    &screen_st,
                                    &switch_sid_for_screen,
                                    pid,
                                    group_for_inject,
                                    target,
                                    &spec,
                                    &*injector,
                                    &touched,
                                    &initial_mode_screen,
                                )
                            }
                            #[cfg(not(target_os = "macos"))]
                            {
                                menu_stages(
                                    &tool_for_inject,
                                    group_for_inject,
                                    target,
                                    open,
                                    pid,
                                    &spec,
                                    &injector,
                                    &release_fault,
                                    &written_stage,
                                    &any_write,
                                )
                            }
                        }
                        Err(e) => Err(e),
                    }
                }
            }
        };
        #[cfg(target_os = "macos")]
        let result = if touched.get() {
            result.map_err(|error| {
                if error.starts_with("INJECT_FOCUS_DRIFT_UNCERTAIN") {
                    error
                } else {
                    format!("INJECT_FOCUS_DRIFT_UNCERTAIN: 操作可能已送达，请先核对终端：{error}")
                }
            })
        } else {
            result
        };
        // **锁内帧决定的模式基线**（P1）：verify 已保存平台锁内最终屏；若该帧
        // 可识别档位，以它为回读预期基准（锁外预读只作没有锁内帧时的兜底）。
        let locked_before = {
            #[cfg(not(target_os = "macos"))]
            {
                match locked_frame.borrow().as_deref() {
                    Some(lines) => crate::inject::mode::parse_axis_from_screen(
                        &tool_for_inject,
                        group_for_inject,
                        lines,
                    ),
                    None => locked_before,
                }
            }
            #[cfg(target_os = "macos")]
            {
                match locked_frame.borrow().as_deref() {
                    Some(lines) => crate::inject::mode::parse_axis_from_screen(
                        &tool_for_inject,
                        group_for_inject,
                        lines,
                    ),
                    None => locked_before,
                }
            }
        };
        // **Important 7**：回读必须在此处（_guard + ScopedScreenTarget 尚未 drop）
        // 完成——延迟到外层 result 处理段会让同会话的并发切档插进来进行串台。
        // codex toggle 臂已由内核闭环，不再二次回读。
        // Review Minor：回读异常不得吞掉「已投递」的事实——用 catch_unwind 把
        // 回读包起来：panic 时仍返回 key_sent + 未核验提示，且下方审计照写。
        let locked = result.as_ref().ok().and_then(|attempt| match attempt {
            InjectAttempt::CodexModeToggle(_) => None,
            attempt => {
                let readback = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let expected = crate::inject::mode::expected_mode_after(
                        &tool_for_inject,
                        group_for_inject,
                        mode_for_inject,
                        locked_before,
                    );
                    let rounds = crate::inject::timing::poll_rounds(
                        crate::inject::timing::MODE_READBACK_POLL_TOTAL_MS,
                    );
                    // **Review Important 3**：同一个绝对截止时间同时约束拍间等待和
                    // 底层读屏（macOS 把 remaining 传给屏读链的每条命令），而不是只
                    // 把总窗换算成轮数。到点后不再起新拍、不再发键。
                    let deadline = std::time::Instant::now()
                        + std::time::Duration::from_millis(
                            crate::inject::timing::MODE_READBACK_POLL_TOTAL_MS,
                        );
                    // scoped review Important 2：两端共用**同一个**原始 Instant。
                    // 不再每拍用 now()+remaining 重建（那会延长总窗）。RAII 作用域
                    // 让生产 screen_probe 取到同一个值；测试脚本探针不受影响。
                    #[cfg(target_os = "macos")]
                    let _deadline_scope =
                        crate::inject::macos_console::ScopedReadbackDeadline::begin(deadline);
                    #[cfg(windows)]
                    let _deadline_scope =
                        crate::inject::windows_console::ScopedReadbackDeadline::begin(deadline);
                    let (outcome, timed_out) = crate::inject::mode::poll_mode_readback_until(
                        tool_for_inject.as_str(),
                        group_for_inject,
                        expected,
                        rounds,
                        deadline,
                        |_remaining| {
                            read_screen_for_readback(
                                &screen_st,
                                switch_sid_for_screen.as_str(),
                                pid,
                                readback_for_inject,
                            )
                        },
                        std::thread::sleep,
                    );
                    let observed = outcome.observed;
                    let (mut verified, mut hint) = mode_verify_receipt_with_timeout(
                        outcome.verdict,
                        timed_out,
                        group_for_inject,
                        &plan_label,
                        plan.is_two_stage(),
                    );
                    if let InjectAttempt::Menu { receipt_seen } = attempt {
                        let seen = if tool_for_inject == "kimi"
                            && observed.is_some()
                            && expected.is_some()
                            && observed != expected
                        {
                            Some(false)
                        } else {
                            *receipt_seen
                        };
                        (verified, hint) = receipt_and_verdict(seen, verified, hint, &plan_label);
                    }
                    Some(ModeToggleWait::VerifiedReadback(LockedReadback {
                        observed,
                        verified,
                        hint,
                    }))
                }))
                .unwrap_or_else(|_| {
                    log::error!("session-mode 锁内回读异常：投递已完成，按未核验如实回执");
                    Some(ModeToggleWait::VerifiedReadback(LockedReadback {
                        observed: None,
                        verified: false,
                        hint: serde_json::json!("切档已投递，但本次屏读回读异常——请人工核对终端"),
                    }))
                });
                readback
            }
        });
        #[cfg(target_os = "macos")]
        if touched.get() {
            let audit_result = match &result {
                Ok(_) => "ok".to_string(),
                Err(error) => format!("failed:{error}"),
            };
            endpoint_audit(
                &screen_st,
                &switch_audit.0,
                &switch_audit.1,
                &switch_audit.2,
                &switch_sid,
                &switch_audit.3,
                "mode",
                &audit_result,
            );
        }
        Some((
            result,
            locked,
            release_fault.get(),
            written_stage.get(),
            touched.get(),
            any_write.get(),
        ))
    })
    .await;
    // 第八轮复审 Important 1：切档已投递但复位失败 → 仍按 key_sent 回执（保留
    // 回读与审计事实），追加复位故障提示；绝不压成 failed（否则前端显示未发送）。
    let (result, release_fault, written_stage, wrote, any_write) = match attempt {
        Ok(Some((Ok(attempt), locked, release, stage, wrote, any))) => (
            Ok(locked.unwrap_or_else(|| ModeToggleWait::from(attempt))),
            release,
            stage,
            wrote,
            any,
        ),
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
        Ok(Some((Err(e), _, release, stage, wrote, any))) => (Err(e), release, stage, wrote, any),
        Err(e) => {
            log::error!("session-mode 投递任务异常: {e}");
            return json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "internal" }),
            );
        }
    };
    // **首副作用边界的零写拒绝**：与「投递失败」分开——4xx 可识别拒绝，零审计、
    // 零注入；投递失败仍走下方 200 failed + 审计。
    if let Err(code) = &result {
        if let Some(reject) = code.strip_prefix(MODE_TARGET_REJECT) {
            return match reject {
                "host_changed" => json_no_store(
                    StatusCode::CONFLICT,
                    serde_json::json!({
                        "error": "host_changed",
                        "reasonCode": "host_changed",
                    }),
                ),
                "tool_mismatch" => tool_mismatch_response(),
                "target_changed" => target_changed_response(),
                "tool_required" => tool_required_response(),
                "no_session" => json_no_store(
                    StatusCode::NOT_FOUND,
                    serde_json::json!({ "error": "no_session" }),
                ),
                "app_form_pending" => app_form_pending_response(),
                _ => json_no_store(
                    StatusCode::CONFLICT,
                    serde_json::json!({ "error": reject, "reasonCode": reject }),
                ),
            };
        }
    }
    // 组+档进审计摘要（二维工具的组是语义的一部分：只记「切换至默认」无法区分
    // 是模式组的默认还是权限组的默认）。2026-10-10 用户指令：零投递闸移除——
    // toggle 臂恒真发键，审计摘要不再有 zero-key 标注态。**判据单点**
    // [`mode_audit_content`]——成功行与止血门拒绝行共用（账本正是拿它对账）。
    #[cfg(not(target_os = "macos"))]
    let audit_content = mode_audit_content(group, label);
    let (_result_str, status_line) = match &result {
        Ok(_) => ("ok".to_string(), "key_sent"),
        Err(e) => (format!("failed:{e}"), "failed"),
    };
    #[cfg(not(target_os = "macos"))]
    endpoint_audit(
        &st,
        &device_id,
        &device_name,
        &tool,
        &sid,
        &audit_content,
        "mode",
        &_result_str,
    );
    match result {
        Err(e) => {
            // 第九轮复审 Important 2：菜单/多步路径**先写过再失败**时，错误回执必须
            // 携带已写阶段与独立复位警告——否则前端只看到「failed」，丢失
            // 「草稿已写 / 菜单已开 / 变更已提交」事实。
            let stage = written_stage.map(|s| s.wire());
            // 已写事实 = 显式写入记录 或 旧 touched 标记（两者任一）
            let wrote = wrote || written_stage.is_some();
            // **deliveryFact 是权威三态**（P1 复审）：writtenStage/releaseWarning 全 null
            // 不等于确定零写——macOS 的 INJECT_FOCUS_DRIFT_UNCERTAIN 就是「可能已送达
            // 但无阶段记录」。前端只对 definitely_unsent 放行重试。
            // 可能已送达 = 已有写入 或 平台明确报告「操作可能已送达」
            // （macOS INJECT_FOCUS_DRIFT_UNCERTAIN 支路无阶段记录但可能已发）。
            // **任何实际写入**（含不推进阶段的清理 Esc）与已捕获的复位故障都算
            // 可能已送达；平台明确报告「可能已送达」同理。
            let possibly = wrote
                || any_write
                || release_fault.is_some()
                || e.starts_with("INJECT_FOCUS_DRIFT_UNCERTAIN")
                // **T9 P1-1**：错误本身携带结构化写事实（写后失败/部分写）时，
                // 即使调用点未更新 any_write，也必须报 possibly_delivered。
                || release_error_may_have_written(&e);
            let delivery_fact = if possibly {
                "possibly_delivered"
            } else {
                "definitely_unsent"
            };
            json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": status_line,
                    "error": e,
                    // 丁T3：失败态也如实携带守卫信息（前端可区分「拒于对话框」与「投递失败」）
                    "dialogChecked": dialog_checked,
                    // 已发生写入的阶段标记（null = 零写入）
                    "writtenStage": stage,
                    // 独立复位警告（null = 无复位故障）。**判定与已写事实同源**：
                    // 仅清理 Esc 也要如实带出警告（any_write），不能因为阶段未推进
                    // 就吞掉已捕获的复位故障。
                    "releaseWarning": release_fault.and_then(|code| {
                        (wrote || any_write).then(|| {
                            format!("INJECT_ATTACH_RELEASE_FAILED: 已写入但终端控制台复位失败（0x{code:08X}），附加态不确定——请人工核对终端")
                        })
                    }),
                    // 权威投递事实三态：definitely_unsent / possibly_delivered / verified
                    "deliveryFact": delivery_fact,
                }),
            )
        }
        Ok(result_ok) => {
            // **T4-F3 codex 模式组臂**：核验已在投递闭包内闭环完成
            // （`ModeToggleWait::CodexModeToggle`），**跳过 `poll_mode_readback` 二次
            // 回读**（再轮一次窗既拖时延又可能与内核结论相左）——回执直接由 outcome
            // 组装（hint 文案按 spec §3.1 三态：命中/不符/未生效——2026-10-10 用户
            // 指令后「已在目标档」态不复存在，点切换必然发键）；
            // `observed` 字段 = 末拍屏读档，前端据此前读/后读不一致时自理卡面）。
            // 两条 toggle 臂（codex / claude-opencode）都在投递闭包内闭环，外层
            // **不再二次回读**（Important 7：再轮一次窗既拖时延又与同会话的并发
            // 切档串台）。Pending 臂保留作 `From<InjectAttempt>` 的兜底形态，
            // 生产路径已被 `VerifiedReadback` 覆盖。
            let codex_toggle = match result_ok {
                ModeToggleWait::CodexModeToggle(out) => Some(out),
                ModeToggleWait::VerifiedReadback(readback) => {
                    let LockedReadback {
                        observed,
                        verified,
                        hint,
                    } = readback;
                    // 权限档记忆（终审 P0-1 回归修复）：verified × 权限组 → 写记忆
                    //（Mode 组零写入，判定表单点在 helper）。
                    remember_permission_tier_if_verified(verified, group, &st.store, &sid, mode);
                    // 切档已投递但控制台复位失败：仍报 key_sent（保留已投递事实与
                    // 回读结果），hint 追加复位故障提示，绝不压成 failed。
                    let hint = merge_release_fault_hint(hint, release_fault, verified);
                    return json_no_store(
                        StatusCode::OK,
                        serde_json::json!({
                            "status": status_line,
                            "verified": verified,
                            "hint": hint,
                            "releaseWarning": release_fault.map(|code| format!("INJECT_ATTACH_RELEASE_FAILED: 终端控制台复位失败（0x{code:08X}）")),
                            "current": observed.map(|m| m.wire()),
                            "currentLabel": observed.map(|m| m.label()),
                            // claude/opencode 路无 codex toggle 专属字段
                            "observed": serde_json::Value::Null,
                            "dialogChecked": dialog_checked,
                        }),
                    );
                }
                ModeToggleWait::Pending(_) => None,
            };
            // ===== codex toggle 臂回执（outcome 已闭环）=====
            let out = codex_toggle.expect("codex_toggle 分支已保证 Some");
            let toggle_hint = codex_mode_toggle_hint(&out, mode, label);
            // codex toggle 臂只服务**模式组**（注入闭包的族隔离分派：`group == Mode`
            // 才进入本臂）——「Mode 组不写权限档记忆」（spec §3.1：Mode 组不是
            // Permission 组）。曾在此留有一段 `out.verified && group == Permission`
            // 守卫的记忆写入：守卫恒 false = 死码（终审 P0-1 识别后删除）；权限组
            // 的记忆写入唯一落点 = Pending 臂早退段（上方）。
            let toggle_hint = merge_release_fault_hint(toggle_hint, release_fault, out.verified);
            json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": status_line,
                    "verified": out.verified,
                    "hint": toggle_hint,
                    "releaseWarning": release_fault.map(|code| format!("INJECT_ATTACH_RELEASE_FAILED: 终端控制台复位失败（0x{code:08X}）")),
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

/// Claude/OpenCode（步进组）**在同一 INFLIGHT 锁内**完成基线重读与有界回读的
/// 核验产物（Important 7）：外层的 `before` 是 lookup 阶段的快照，可能已过期，
/// 故核验预期必须由**持锁重读**算出；回读的末拍屏读档就是回执的 observed。
/// 回执字段沿用既有形状（status/hint/current/observed/dialogChecked），不新增 wire 字段。
struct LockedReadback {
    /// 末拍屏读判出的档（回执 `current` / `observed` 同源）
    observed: Option<crate::inject::mode::MamMode>,
    /// 回执 `verified`（已合并菜单路的「工具自证」证据）
    verified: bool,
    /// 回执 `hint`（命中为 null；不符/未核实行文来自 `mode_verify_receipt`）
    hint: serde_json::Value,
}

/// 注入结果 → 回执段判定的中间形态（T4-F3 + Important 7）：两条 toggle 臂
/// （codex 基线差分 / claude-opencode 锁内回读）**核验都已在投递闭包内闭环**，
/// 回执段跳过二次 `poll_mode_readback`（再轮一次窗既拖时延又可能串台）——
/// 本枚举把「已闭环」显式带到回执段。
enum ModeToggleWait {
    /// codex 已闭环：outcome 自带 verified/hint 依据/observed
    CodexModeToggle(crate::inject::mode::ModeToggleOutcome),
    /// claude/opencode 已闭环（Important 7）：基线重读 + 预期 + 回读都在同一把
    /// INFLIGHT 锁内完成，回执段只消费本结构
    VerifiedReadback(LockedReadback),
    /// `From<InjectAttempt>` 的兜底形态（生产路径全部已闭环，不会落到这里；
    /// 保留使转换穷尽而不丢注入尝试的形态）。
    #[allow(dead_code)]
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
#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
fn macos_codex_menu_stages(
    st: &RemoteState,
    sid: &str,
    pid: u32,
    target: crate::inject::mode::MamMode,
    open: &str,
    spec: &crate::inject::families::FamilySpec,
    injector: &dyn crate::inject::engine::Injector,
    touched: &std::cell::Cell<bool>,
) -> Result<InjectAttempt, String> {
    use crate::inject::mode::{self, PollStep};
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let before = (st.screen_probe)(sid, pid).ok_or("INJECT_NO_SCREEN: 读不到终端屏面")?;
    let baseline = std::cell::RefCell::new(mode::capture_mode_switch_baseline(&before));
    let record_baseline = std::cell::Cell::new(true);
    let read = || {
        if std::time::Instant::now() >= deadline {
            return None;
        }
        let lines = (st.screen_probe)(sid, pid)?;
        if record_baseline.get() {
            baseline
                .borrow_mut()
                .event_lines
                .extend(mode::capture_mode_switch_baseline(&lines).event_lines);
        }
        Some(lines)
    };
    let sent_menu_choice = std::cell::Cell::new(false);
    let mut terminal = mode::Closures {
        read,
        send: |key: &str| {
            // 角色标记必须消费（macOS 侧阶段由前端按 writtenStage 判定）；
            // 未消费会残留到同线程下一个请求，污染其 selected/final_key 判定。
            let _ = mode::take_final_confirm_role();
            let current = read().ok_or("INJECT_NO_SCREEN: 发键前读不到终端屏面")?;
            let Some((stage, options, _)) = codex_menu_screen_snapshot(sid, pid, &current) else {
                return Err("INJECT_MANUAL_CHECK: 权限菜单已变化，请核对终端".into());
            };
            let expected_stage = if sent_menu_choice.get() {
                "confirm"
            } else {
                "menu"
            };
            if stage != expected_stage
                || !options
                    .iter()
                    .any(|option| option.number.to_string() == key)
                || (stage == "menu"
                    && !matches!(mode::codex_permission_digit_probe(&current, target), PollStep::Ready(ref digit) if digit == key))
                || (stage == "confirm"
                    && !options.iter().any(|option| {
                        option.number.to_string() == key
                            && option
                                .label
                                .to_lowercase()
                                .contains(mode::FULL_ACCESS_AFFIRMATIVE_KEYWORD)
                    }))
                || !matches!(stage.as_str(), "menu" | "confirm")
            {
                return Err("INJECT_MANUAL_CHECK: 权限选项已变化，请核对终端".into());
            }
            baseline
                .borrow_mut()
                .event_lines
                .extend(mode::capture_mode_switch_baseline(&current).event_lines);
            let result = injector.locate_and_send_key_bound_deadline(
                pid,
                key,
                spec,
                Some(deadline),
                crate::inject::macos_console::ScreenReadTarget::current(pid).as_ref(),
            );
            if !result
                .as_ref()
                .err()
                .is_some_and(|error| key_definitely_unsent(error))
            {
                touched.set(true);
            }
            result?;
            sent_menu_choice.set(true);
            Ok(())
        },
        settle: || std::thread::sleep(std::time::Duration::from_millis(POLL_STEP_MS)),
    };
    let outcome = mode::run_codex_permission_stages_with_policy(
        target,
        || {
            let result = injector.locate_and_inject_bound(
                pid,
                open,
                spec,
                crate::inject::macos_console::ScreenReadTarget::current(pid).as_ref(),
            );
            if !result
                .as_ref()
                .err()
                .is_some_and(|error| key_definitely_unsent(error))
            {
                touched.set(true);
            }
            result
        },
        || {
            let rounds = crate::inject::timing::poll_rounds(MENU_POLL_TOTAL_MS).max(1);
            for index in 0..rounds {
                if let Some(lines) = read() {
                    match mode::codex_permission_digit_probe(&lines, target) {
                        PollStep::Ready(digit) => return Ok(digit),
                        PollStep::Fatal(why) => return Err(why),
                        PollStep::NotYet(_) => {}
                    }
                }
                if index + 1 < rounds && std::time::Instant::now() < deadline {
                    std::thread::sleep(std::time::Duration::from_millis(POLL_STEP_MS));
                }
            }
            Err("INJECT_MENU_TABLE_MISSING: 权限菜单未出现，请核对终端".into())
        },
        || poll_confirm_cluster_with(read),
        || {
            record_baseline.set(false);
            let label = mode::menu_target_label("codex", target).unwrap_or("");
            Ok(crate::inject::timing::bounded_poll(
                crate::inject::timing::poll_rounds(RECEIPT_POLL_TOTAL_MS),
                || {
                    read().filter(|lines| {
                        mode::latest_new_permission_receipt(lines, &baseline.borrow()).is_some_and(
                            |line| mode::permission_receipt_verified("codex", &[line], label),
                        )
                    })
                },
                || std::thread::sleep(std::time::Duration::from_millis(POLL_STEP_MS)),
            ))
        },
        || {},
        &mut terminal,
        false,
        true,
    )?;
    Ok(InjectAttempt::Menu {
        receipt_seen: outcome.receipt_seen,
    })
}

#[cfg(target_os = "macos")]
fn macos_kimi_permission_window(lines: &[String]) -> Option<usize> {
    let title = lines
        .iter()
        .rposition(|line| line.to_lowercase().contains("select permission mode"))?;
    let divider = |line: &String| {
        let text = line.trim();
        text.chars().filter(|c| *c == '─').count() >= 4
            && text.chars().all(|c| matches!(c, '─' | ' '))
    };
    let bottom = lines[title + 1..].iter().position(divider)? + title + 1;
    let window = &lines[title..=bottom];
    if !window.iter().any(|line| {
        let lower = line.to_lowercase();
        lower.contains("navigate") && lower.contains("enter select") && lower.contains("esc cancel")
    }) {
        return None;
    }
    let options =
        crate::inject::mode::locate_menu_items(window, crate::inject::mode::menu_labels("kimi"))?;
    if !crate::inject::mode::menu_items_coherent(&options, "kimi")
        || options.iter().filter(|option| option.highlighted).count() != 1
    {
        return None;
    }
    let tail = lines[bottom + 1..]
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    if !tail.is_empty()
        && (tail.len() > 2
            || !tail[0].split_whitespace().any(|word| {
                word.eq_ignore_ascii_case("thinking")
                    || word.to_lowercase().starts_with("thinking:")
            })
            || (tail.len() == 2 && !tail[1].to_lowercase().starts_with("context:")))
    {
        return None;
    }
    Some(title)
}

#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
fn macos_kimi_menu_stages(
    st: &RemoteState,
    sid: &str,
    pid: u32,
    group: crate::inject::mode::ModeGroupId,
    target: crate::inject::mode::MamMode,
    spec: &crate::inject::families::FamilySpec,
    injector: &dyn crate::inject::engine::Injector,
    touched: &std::cell::Cell<bool>,
    before: &[String],
) -> Result<InjectAttempt, String> {
    use crate::inject::mode::PollStep;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let baseline = std::cell::RefCell::new(
        before
            .iter()
            .map(|line| line.trim().to_lowercase())
            .collect::<std::collections::HashSet<_>>(),
    );
    let recording = std::cell::Cell::new(true);
    let entered_menu = std::cell::Cell::new(false);
    let blocked = std::cell::Cell::new(false);
    let read = || {
        if blocked.get() || std::time::Instant::now() >= deadline {
            return None;
        }
        let lines = (st.screen_probe)(sid, pid)?;
        if recording.get() {
            baseline
                .borrow_mut()
                .extend(lines.iter().map(|line| line.trim().to_lowercase()));
            if macos_has_active_approval(&lines)
                || crate::inject::mode::screen_has_active_question("kimi", &lines)
            {
                blocked.set(true);
                return None;
            }
            if let Some(title) = macos_kimi_permission_window(&lines) {
                entered_menu.set(true);
                return Some(lines[title..].to_vec());
            }
            if entered_menu.get() {
                blocked.set(true);
                return None;
            }
            if lines
                .iter()
                .any(|line| line.to_lowercase().contains("select permission mode"))
            {
                return Some(Vec::new());
            }
        }
        Some(lines)
    };
    let mut terminal = crate::inject::mode::Closures {
        read,
        send: |key: &str| {
            let result = injector.locate_and_send_key_bound_deadline(
                pid,
                key,
                spec,
                Some(deadline),
                crate::inject::macos_console::ScreenReadTarget::current(pid).as_ref(),
            );
            if !result
                .as_ref()
                .err()
                .is_some_and(|error| key_definitely_unsent(error))
            {
                touched.set(true);
            }
            if key == "enter" && result.is_ok() {
                recording.set(false);
            }
            result
        },
        settle: || std::thread::sleep(std::time::Duration::from_millis(POLL_STEP_MS)),
    };
    let result = crate::inject::mode::run_menu_stages(
        "kimi",
        group,
        target,
        |plan, optional| {
            let total = if optional {
                CONFIRM_POLL_TOTAL_MS
            } else {
                MENU_POLL_TOTAL_MS
            };
            let rounds = crate::inject::timing::poll_rounds(total).max(1);
            for index in 0..rounds {
                if blocked.get() {
                    return Err("RAPI_APPROVAL_CHANGED: 终端已进入其他交互，请在终端核对".into());
                }
                if let Some(lines) = read() {
                    match plan.probe(&lines) {
                        PollStep::Ready(_) => return Ok(Some(lines)),
                        PollStep::Fatal(why) => {
                            return Err(format!("RAPI_POLL_FATAL: {why}；轮询已中止，请核对终端"))
                        }
                        PollStep::NotYet(_) => {}
                    }
                }
                if index + 1 < rounds {
                    std::thread::sleep(std::time::Duration::from_millis(POLL_STEP_MS));
                }
            }
            if optional {
                Ok(None)
            } else {
                Err("RAPI_SCREEN_FATAL_RETRY: 权限菜单未确认，请在终端核对".into())
            }
        },
        || {
            let label = crate::inject::mode::menu_target_label("kimi", target).unwrap_or("");
            Ok(crate::inject::timing::bounded_poll(
                crate::inject::timing::poll_rounds(RECEIPT_POLL_TOTAL_MS),
                || {
                    read().filter(|lines| {
                        if lines
                            .iter()
                            .any(|line| line.to_lowercase().contains("select permission mode"))
                        {
                            return false;
                        }
                        lines.iter().any(|line| {
                            let normalized = line.trim().to_lowercase();
                            !baseline.borrow().contains(&normalized)
                                && normalized
                                    .strip_prefix("permission mode:")
                                    .is_some_and(|value| value.trim().eq_ignore_ascii_case(label))
                        })
                    })
                },
                || std::thread::sleep(std::time::Duration::from_millis(POLL_STEP_MS)),
            ))
        },
        &mut terminal,
    )?;
    Ok(InjectAttempt::Menu {
        receipt_seen: result.receipt_seen,
    })
}

#[cfg(not(target_os = "macos"))]
#[allow(clippy::too_many_arguments)]
fn menu_stages(
    tool: &str,
    group: crate::inject::mode::ModeGroupId,
    target: crate::inject::mode::MamMode,
    open_cmd: &str,
    pid: u32,
    spec: &crate::inject::families::FamilySpec,
    injector: &std::sync::Arc<dyn crate::inject::engine::Injector>,
    release_fault: &std::cell::Cell<Option<u32>>,
    written_stage: &std::cell::Cell<Option<crate::inject::queue::WriteStage>>,
    any_write: &std::cell::Cell<bool>,
) -> Result<InjectAttempt, String> {
    #[cfg(not(windows))]
    {
        // 非 Windows 无屏读 → 菜单路径无法定位（数字直达与闭环导航都必须屏读）。
        // **如实回执**：不盲发（猜错会选到别的档——与导航的保守面同源）。
        let _ = (
            tool,
            group,
            target,
            open_cmd,
            pid,
            spec,
            injector,
            release_fault,
            written_stage,
            any_write,
        );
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
                    // **角色标记必须先消费**（无论本次写入成败）：失败后标记若残留，
                    // 同线程下一个请求的普通写入会被误标 final_key。maybe-final =
                    // Full Access 初选数字（二次确认可被关闭 → 该数字可能已是提交）。
                    let final_role = crate::inject::mode::take_final_confirm_role();
                    let maybe_final_role = crate::inject::mode::take_maybe_final_role();
                    // 写入成功但复位失败 → 记为独立警告；按键本身算成功（已写入），
                    // 后续步骤继续（否则会把「已发键」误报成零写）。
                    // **结构化写入事实**（P1 复审）：失败时由平台层给出 NotWritten /
                    // MayHaveWritten，不按错误码白名单猜（探测复位失败发生在写键前 =
                    // NotWritten，不得升级为 final_uncertain 导致永锁）。
                    match injector.locate_and_send_key_spec_release_fact(pid, key, spec) {
                        Ok(release) => {
                            if let Some(code) = release {
                                release_fault.set(Some(code));
                            }
                            // **任何实际写入都置位**（P1 复审）：清理 Esc 虽不推进
                            // 提交阶段，但已产生终端副作用——失败回执不得据此谎报零写。
                            any_write.set(true);
                            // **按编排角色记阶段**（P1 复审，判据单点
                            // [`crate::inject::mode::menu_key_write_stage`]）：Full Access
                            // 初选数字与最终确认数字同为数字键，不能按键名推断——编排在
                            // 发出最终肯定项前 `mark_final_confirm()`，这里消费该标记。
                            let next =
                                crate::inject::mode::menu_key_write_stage(key, final_role, false);
                            // 二次清场的 Cleanup 不得覆盖已记录的更后阶段（不降级）。
                            if !(next == crate::inject::queue::WriteStage::Cleanup
                                && written_stage.get().is_some())
                            {
                                written_stage.set(Some(next));
                            }
                            key_delay();
                            Ok(())
                        }
                        Err(failure) => {
                            // **P1 复审（最终确认键的底层部分写）**：Windows 写键可能
                            // 在输入事件已写入后、随后查询输入缓冲失败时返回 `Err`。
                            // 编排角色已标记本次是最终确认（final_role）或 Full Access
                            // 初选（maybe_final_role——二次确认警告可能被关闭，该数字
                            // 本身即可能是提交），所以既不能当作零写，也不能沿用
                            // `selected`/`uncommitted` 让旧档解锁。是否已写**只信平台
                            // 结构化事实**：NotWritten（含探测复位失败）= 明确零写，
                            // 保持可重试；MayHaveWritten = 部分写 → final_uncertain。
                            if let Some(stage) = crate::inject::mode::failed_key_write_stage(
                                final_role,
                                maybe_final_role,
                                failure.fact,
                            ) {
                                any_write.set(true);
                                // 已有更确定的 final_key 证据不被降级覆盖
                                if written_stage.get()
                                    != Some(crate::inject::queue::WriteStage::FinalKey)
                                {
                                    written_stage.set(Some(stage));
                                }
                            }
                            Err(failure.message)
                        }
                    }
                },
                settle: key_delay,
            };
            let outcome = crate::inject::mode::run_codex_permission_stages(
                target,
                // 段 1：开菜单（机制表下发的 open 命令）——残留防护在编排段 0。
                // Critical 3 / D20：写草稿（无尾回车）→ 等屏面判据（草稿/补全回显
                // 在场）→ 发一次 Tab（3787fa7d 用户实测定案）。固定 sleep 后盲发
                // Tab 已删除；屏面未达判据则零投递、如实失败。
                || {
                    let rounds = crate::inject::timing::poll_rounds(
                        crate::inject::timing::CODEX_MENU_OPEN_POLL_TOTAL_MS,
                    );
                    let mut write = || {
                        match injector.locate_and_inject_draft_spec_release(pid, open_cmd, spec) {
                            Ok(release) => {
                                if let Some(code) = release {
                                    release_fault.set(Some(code));
                                }
                                // 真实写成功才推进阶段（不用 touched 推断）；
                                // 独立写入事实同样置位（任何终端副作用都算）。
                                written_stage.set(Some(crate::inject::queue::WriteStage::Draft));
                                any_write.set(true);
                                Ok(())
                            }
                            Err(e) => Err(e),
                        }
                    };
                    let mut ready = || read_screen_lines(pid);
                    let mut send = |key: &str| {
                        match injector.locate_and_send_key_spec_release(pid, key, spec) {
                            Ok(release) => {
                                if let Some(code) = release {
                                    release_fault.set(Some(code));
                                }
                                // 此闸门只发开菜单的 Tab → 菜单已打开（尚未选档）
                                written_stage.set(Some(crate::inject::queue::WriteStage::MenuOpen));
                                any_write.set(true);
                                Ok(())
                            }
                            Err(e) => Err(e),
                        }
                    };
                    draft_then_gated_submit(
                        &mut write,
                        &mut ready,
                        rounds,
                        "tab",
                        &mut send,
                        || {
                            std::thread::sleep(std::time::Duration::from_millis(
                                crate::inject::timing::POLL_STEP_MS,
                            ))
                        },
                    )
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
                // 角色标记先消费（失败也不得残留到同线程下一个请求）。
                let final_role = crate::inject::mode::take_final_confirm_role();
                let maybe_final_role = crate::inject::mode::take_maybe_final_role();
                match injector.locate_and_send_key_spec_release_fact(pid, key, spec) {
                    Ok(release) => {
                        if let Some(code) = release {
                            release_fault.set(Some(code));
                        }
                        // 任何实际写入都置位（含不推进提交阶段的 Esc 清理）。
                        any_write.set(true);
                        // 编排角色优先（全套编排共用的最终确认标记）：kimi 的最终确认是
                        // enter，esc 为关闭菜单——两者都不能仅按键名在本层推断。
                        // 判据单点 [`crate::inject::mode::menu_key_write_stage`]；
                        // kimi_navigation=true 使方向/空格归「导航未提交」。
                        let next = crate::inject::mode::menu_key_write_stage(key, final_role, true);
                        // 关闭菜单的 Cleanup 不得覆盖已记录的更后阶段（不降级）。
                        if !(next == crate::inject::queue::WriteStage::Cleanup
                            && written_stage.get().is_some())
                        {
                            written_stage.set(Some(next));
                        }
                        key_delay();
                        Ok(())
                    }
                    Err(failure) => {
                        // 与 codex 臂同款（P1 复审）：kimi 的 `enter` 最终确认键也可能
                        // 在事件已写入后因缓冲查询失败而 Err；角色标记已知又是最终确认。
                        // 是否已写只信平台结构化事实：NotWritten = 明确零写（可重试）；
                        // MayHaveWritten = 保留可能写事实 + FinalUncertain（提交未知核对）。
                        if let Some(stage) = crate::inject::mode::failed_key_write_stage(
                            final_role,
                            maybe_final_role,
                            failure.fact,
                        ) {
                            any_write.set(true);
                            if written_stage.get()
                                != Some(crate::inject::queue::WriteStage::FinalKey)
                            {
                                written_stage.set(Some(stage));
                            }
                        }
                        Err(failure.message)
                    }
                }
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

#[cfg(target_os = "macos")]
fn poll_confirm_cluster_with(
    mut read: impl FnMut() -> Option<Vec<String>>,
) -> Result<Option<Vec<crate::inject::dialog::DialogOption>>, String> {
    use crate::inject::mode::PollStep;
    let rounds = crate::inject::timing::poll_rounds(CONFIRM_POLL_TOTAL_MS).max(1);
    for i in 0..rounds {
        if let Some(lines) = read() {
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
                PollStep::NotYet(_) => {}
            }
        }
        if i + 1 < rounds {
            std::thread::sleep(std::time::Duration::from_millis(POLL_STEP_MS));
        }
    }
    Ok(None)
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
#[cfg(not(any(windows, target_os = "macos")))]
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

/// [`read_screen_lines`] 的其余平台桩。
#[cfg(not(any(windows, target_os = "macos")))]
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
/// 墙钟截止耗尽时的**保守回执**：沿用 `mode_verify_receipt` 的三态文案，但把
/// 「不符」降级为「未及确认」（超窗时最后一次读数可能来自旧的帧，不足以断言
/// 「切错档」），保留末拍 observed 供前端刷新。无新增 wire 字段。
/// 切档回执的复位故障合并（第八轮复审 Important 1）：status 保持 key_sent，
/// 仅在 hint 上追加「已投递但复位失败」的如实提示；已有 hint 时以「；」拼接。
pub(crate) fn merge_release_fault_hint(
    hint: serde_json::Value,
    release_fault: Option<u32>,
    _verified: bool,
) -> serde_json::Value {
    let Some(code) = release_fault else {
        return hint;
    };
    let fault = format!(
        "INJECT_ATTACH_RELEASE_FAILED: 已投递但终端控制台复位失败（0x{code:08X}），附加态不确定——请人工核对终端"
    );
    match hint {
        serde_json::Value::Null => serde_json::json!(fault),
        serde_json::Value::String(existing) if existing.is_empty() => serde_json::json!(fault),
        serde_json::Value::String(existing) => serde_json::json!(format!("{existing}；{fault}")),
        other => serde_json::json!(format!("{other}；{fault}")),
    }
}

fn mode_verify_receipt_with_timeout(
    verdict: crate::inject::mode::ModeVerify,
    timed_out: bool,
    group: crate::inject::mode::ModeGroupId,
    label: &str,
    mode_shot_from_screen: bool,
) -> (bool, serde_json::Value) {
    if timed_out && !matches!(verdict, crate::inject::mode::ModeVerify::Confirmed) {
        let (verified, _hint) = mode_verify_receipt(
            crate::inject::mode::ModeVerify::Unverifiable,
            group,
            label,
            mode_shot_from_screen,
        );
        (verified, _hint)
    } else {
        mode_verify_receipt(verdict, group, label, mode_shot_from_screen)
    }
}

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

/// 同一原请求的查账 → 单飞占位 → 持久化必须原子完成；全局创建本就单飞，
/// 此临界区也防止响应丢失后的并发重放各自启动管线。
static CREATE_REQUEST_RESERVE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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
    pub expected_host_id: String,
    #[serde(default)]
    pub request_id: String,
}

/// R08 持久原请求账本：数字 taskId 仅是进程内游标，requestId + 原请求指纹才是身份。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct CreateRequestRecord {
    request_id: String,
    task_id: u64,
    host_id: String,
    tool: String,
    /// 原提交目录（原样；请求身份核对用）。
    project_path: String,
    /// **C05**：宿主规范化后的实际目录（mkdir/canonicalize 后用于起窗的同一串）。
    /// 旧记录缺省 None——不得用原提交串冒充宿主实际路径。
    #[serde(default)]
    host_path: Option<String>,
    first_message: String,
    has_active_session: bool,
    phase: String,
    detail: Option<String>,
    session_id: Option<String>,
    spawned_pid: Option<u32>,
    #[serde(default)]
    uncertain: bool,
    /// **C-8**：本次启动归属的**已证实来源**（当前唯一取值 `launch_marker_env`：
    /// 目标进程环境复核到本次 launch 唯一标记）。`None` = 归属未证明——状态回执
    /// 必须如实呈现，不得当作完成或自动跳转依据。旧记录缺省 None。
    #[serde(default)]
    launch_attribution: Option<String>,
}

fn create_request_key(request_id: &str) -> String {
    format!("remote.create_request.{request_id}")
}

/// **C-7**：原请求记录的读取结果三态。
///
/// 旧实现用 best-effort `get_setting_conn` + `serde_json::from_str(...).ok()`，把
/// 「查库错误」「坏 JSON」「缺行」折叠成同一个 `None`——创建路径据此把读失败当作
/// 首次提交，重新 mkdir / 起窗 / 预留原 ID / 重发首句。三态让调用方必须显式区分：
/// `Unreadable` 不得触发任何副作用，也不得覆盖原记录。
enum CreateRequestRead {
    /// 键不存在：真正的首次提交，允许新建。
    Missing,
    /// 键存在但读取或解析失败：结果未知，禁止重放副作用。
    Unreadable(String),
    /// 读取并反序列化成功（Box 收窄枚举变体尺寸——大 enum variant 是 clippy lint）。
    Loaded(Box<CreateRequestRecord>),
}

fn load_create_request(st: &Arc<RemoteState>, request_id: &str) -> CreateRequestRead {
    let key = create_request_key(request_id);
    let read = match st
        .store
        .with(|conn| crate::database::dao::settings::try_get_setting_conn(conn, &key))
    {
        Err(error) => CreateRequestRead::Unreadable(format!("db_read_failed: {error}")),
        Ok(None) => CreateRequestRead::Missing,
        Ok(Some(raw)) => match serde_json::from_str::<CreateRequestRecord>(&raw) {
            Ok(record) => CreateRequestRead::Loaded(Box::new(record)),
            Err(error) => CreateRequestRead::Unreadable(format!("record_corrupt: {error}")),
        },
    };
    // 测试闸门（修复 1 回归）：读到 `Unreadable` 后、返回调用方之前停住，让用例
    // 有机会恢复记录，从而确定性地造出「第一次读不可读、第二次读已恢复」的
    // 瞬时读错恢复序列。`#[cfg(test)]` 保证非测试构建完全不存在。
    #[cfg(test)]
    load_gate::fire_if_unreadable(request_id, &read);
    read
}

/// **C-7**：首次写入原请求记录的结果。
///
/// 原记录一旦落库就代表「该请求已受理、可能已起窗/发首句」——因此首次写入必须
/// 唯一（`ON CONFLICT DO NOTHING`），冲突时回读原记录而不是覆盖重建。
enum CreateRequestReserve {
    /// 首次写入成功：外部副作用（mkdir/起窗）尚未发生，可继续管线。
    Inserted,
    /// 键已存在：回读原记录（Loaded 或 Unreadable，后者不得覆盖）。
    Existing(Box<CreateRequestRead>),
}

/// **C-7**：唯一插入原请求记录；冲突时在同一事务内回读原记录。
///
/// 写入本身失败（锁/磁盘）→ `Err`，调用方回 `create_persist_failed` 且不得起窗；
/// 冲突回读失败 → `Existing(Unreadable)`，调用方回 `request_unreadable` 且保持原记录。
fn reserve_create_request(
    st: &Arc<RemoteState>,
    record: &CreateRequestRecord,
) -> Result<CreateRequestReserve, String> {
    let raw = serde_json::to_string(record).map_err(|e| e.to_string())?;
    let key = create_request_key(&record.request_id);
    st.store.with(|conn| {
        let tx = conn
            .unchecked_transaction()
            .map_err(|e| format!("REMOTE_CREATE_REQUEST_PERSIST_FAIL: 事务开启失败: {e}"))?;
        let inserted = crate::database::dao::settings::try_insert_setting_conn(&tx, &key, &raw)
            .map_err(|e| format!("REMOTE_CREATE_REQUEST_PERSIST_FAIL: INSERT 失败: {e}"))?;
        let outcome = if inserted {
            CreateRequestReserve::Inserted
        } else {
            // 冲突（并发实例/外部写入）：回读原记录，绝不 REPLACE 覆盖。
            let read = match crate::database::dao::settings::try_get_setting_conn(&tx, &key) {
                Ok(Some(raw)) => match serde_json::from_str::<CreateRequestRecord>(&raw) {
                    Ok(record) => CreateRequestRead::Loaded(Box::new(record)),
                    Err(error) => CreateRequestRead::Unreadable(format!("record_corrupt: {error}")),
                },
                Ok(None) => CreateRequestRead::Unreadable(
                    "conflict_row_missing_inside_transaction".to_string(),
                ),
                Err(error) => CreateRequestRead::Unreadable(format!("db_read_failed: {error}")),
            };
            CreateRequestReserve::Existing(Box::new(read))
        };
        tx.commit()
            .map_err(|e| format!("REMOTE_CREATE_REQUEST_PERSIST_FAIL: 事务提交失败: {e}"))?;
        Ok(outcome)
    })
}

/// **仅测试构建**：create 域确定性停点闸门（两个槽位共享同一套到达/放行语义）。
///
/// 槽位一 [`persist_gate`]（既有）：`persist_create_request` 的「真实 UPDATE 之前」。
/// 发布顺序回归需要一个确定停点：`load_create_request` 已完成、真正的
/// `try_update_setting_conn` **尚未执行**。用真实 DB 连接锁造不出这个停点——
/// 管线会先卡在 `load_create_request` 的读锁上，写前的发布窗口在锁窗内根本
/// 不可见（既有用例的盲区：把发布挪到「回读之后、UPDATE 之前」这种部分回归
/// 无法被捕获）。
///
/// 槽位二 [`load_gate`]（修复 1 回归新增）：`load_create_request` 读到 `Unreadable`
/// 之后、返回调用方之前。用例在该停点内把记录改回可读，即可确定性构造
/// 「完成臂第一次读不可读 → 失败收口第二次读已恢复」的瞬时读错序列。
///
/// 契约（两槽同款）：
/// - **key 匹配**：只有被观察的那条请求阻塞；其它 create 测试并行调用时 key 不符
///   立即返回（不阻塞、不计数）。两槽彼此独立，互不覆盖。
/// - **不持槽锁跨阻塞**：`fire` 先 clone 出 `Arc<Gate>` 并释放槽锁，再阻塞。
/// - **超时兜底**：30s 未放行即放行继续，由用例后续断言失败，绝不永久悬挂。
/// - **Drop 清理**：`install` 返回的句柄 Drop 时 `clear()`（按 Arc 身份判定），
///   panic 的用例不污染后续用例。
#[cfg(test)]
mod gate_impl {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc, Mutex};

    pub(super) struct Gate {
        /// 被观察的请求 id（唯一阻塞条件）
        pub(super) key: String,
        /// 到达报信：阻塞前一次性通知测试「已到停点」
        pub(super) arrived: mpsc::Sender<()>,
        /// 测试放行通道（单消费者：同 key 的并发命中串行等待）
        pub(super) release: Mutex<mpsc::Receiver<()>>,
        /// 命中次数 = 该请求到达本槽停点的次数
        pub(super) hits: Arc<AtomicUsize>,
    }

    /// 每个槽位自己的全局闸实例表（`OnceLock` 惰性建，槽间互不影响）。
    pub(super) type Slot = Mutex<Option<Arc<Gate>>>;

    /// 测试侧句柄：读到达信号 / 放行 / 读命中次数；Drop 自动卸闸。
    pub(crate) struct GateGuard {
        /// 本句柄安装的闸实例（Drop/`clear()` 只卸**自己**那一个）。
        gate: Arc<Gate>,
        arrived: mpsc::Receiver<()>,
        release: mpsc::Sender<()>,
        hits: Arc<AtomicUsize>,
        /// 本闸所属槽位（卸闸只动这一个槽）
        slot: &'static Slot,
    }

    impl GateGuard {
        pub(crate) fn wait_arrived(
            &self,
            timeout: std::time::Duration,
        ) -> Result<(), mpsc::RecvTimeoutError> {
            self.arrived.recv_timeout(timeout)
        }

        pub(crate) fn release(&self) {
            let _ = self.release.send(());
        }

        pub(crate) fn hits(&self) -> usize {
            self.hits.load(Ordering::SeqCst)
        }

        /// 卸闸：**仅当槽内 Arc 与自身持有的实例是同一个**才置 None。
        ///
        /// 防御性加固：若将来出现第二个并行安装点，先装 guard 的 Drop 不得清掉
        /// 后装的那个闸——否则后装的用例会静默失去停点。用 `Arc::ptr_eq` 做身份
        /// 判定，无需额外 id 字段。
        pub(crate) fn clear(&self) {
            let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            if slot
                .as_ref()
                .is_some_and(|installed| Arc::ptr_eq(installed, &self.gate))
            {
                *slot = None;
            }
        }
    }

    impl Drop for GateGuard {
        fn drop(&mut self) {
            self.clear();
        }
    }

    /// 装闸并返回测试句柄（同一槽位同一时刻只支持一个闸；后装覆盖前装）。
    pub(super) fn install(slot: &'static Slot, key: impl Into<String>) -> GateGuard {
        let (arrived_tx, arrived_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let hits = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Gate {
            key: key.into(),
            arrived: arrived_tx,
            release: Mutex::new(release_rx),
            hits: hits.clone(),
        });
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(gate.clone());
        GateGuard {
            gate,
            arrived: arrived_rx,
            release: release_tx,
            hits,
            slot,
        }
    }

    /// 命中 `request_id` 才阻塞在本槽；未命中立即返回（并行测试零影响）。
    pub(super) fn fire(slot: &'static Slot, request_id: &str) {
        // 先 clone Arc 再释放槽锁：绝不持槽锁跨阻塞（否则并行用例互相卡死）。
        let gate = slot.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(gate) = gate else {
            return;
        };
        if gate.key != request_id {
            return;
        }
        gate.hits.fetch_add(1, Ordering::SeqCst);
        let _ = gate.arrived.send(());
        // 30s 超时兜底即放行：由用例后续断言失败，绝不永久悬挂。
        let release = gate.release.lock().unwrap_or_else(|e| e.into_inner());
        let _ = release.recv_timeout(std::time::Duration::from_secs(30));
    }
}

/// `persist_create_request` 停点（见 [`gate_impl`] 模块文档的槽位一）。
#[cfg(test)]
pub(crate) mod persist_gate {
    use std::sync::OnceLock;

    pub(crate) use super::gate_impl::GateGuard;

    static SLOT: OnceLock<super::gate_impl::Slot> = OnceLock::new();

    fn slot() -> &'static super::gate_impl::Slot {
        SLOT.get_or_init(|| std::sync::Mutex::new(None))
    }

    /// 装闸并返回测试句柄（同一槽位同一时刻只支持一个闸；后装覆盖前装）。
    pub(crate) fn install(key: impl Into<String>) -> GateGuard {
        super::gate_impl::install(slot(), key)
    }

    /// 命中 `request_id` 才阻塞在本闸；未命中立即返回（并行测试零影响）。
    pub(crate) fn fire(request_id: &str) {
        super::gate_impl::fire(slot(), request_id)
    }
}

/// `load_create_request` 读到 `Unreadable` 之后的停点（见 [`gate_impl`] 模块文档
/// 的槽位二）。只对不可读结果触发——可读/缺行的读路径零开销、不设停点。
#[cfg(test)]
pub(crate) mod load_gate {
    use std::sync::OnceLock;

    pub(crate) use super::gate_impl::GateGuard;

    static SLOT: OnceLock<super::gate_impl::Slot> = OnceLock::new();

    fn slot() -> &'static super::gate_impl::Slot {
        SLOT.get_or_init(|| std::sync::Mutex::new(None))
    }

    /// 装闸并返回测试句柄（同一槽位同一时刻只支持一个闸；后装覆盖前装）。
    pub(crate) fn install(key: impl Into<String>) -> GateGuard {
        super::gate_impl::install(slot(), key)
    }

    /// 读到 `Unreadable` 且命中被观察的 requestId 才阻塞；其余结果直接返回。
    /// 只由父模块 [`super::load_create_request`] 调用——`pub(super)` 避免把私有
    /// 三态类型暴露到 crate 级（private_interfaces 警告）。
    pub(super) fn fire_if_unreadable(request_id: &str, read: &super::CreateRequestRead) {
        if matches!(read, super::CreateRequestRead::Unreadable(_)) {
            super::gate_impl::fire(slot(), request_id);
        }
    }
}

/// **仅测试构建**：失败收口「持久写尝试」计数器（修复 2 回归专用）。
///
/// 为什么不能用 [`persist_gate`]：闸门按 requestId 命中**所有** `persist_create_request`
/// 调用（归属证据合并落账也会命中），无法单独观察失败收口那一次。而 UPDATE-only
/// 写缺行不产生行变动，TEMP 触发器也计不到。故用非阻塞计数探针，只在失败收口
/// 真正发起写入前自增——修复 2 之后缺行分支必须为 0 次尝试。
#[cfg(test)]
pub(crate) mod fail_persist_probe {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};

    struct Probe {
        key: String,
        hits: Arc<AtomicUsize>,
    }

    static SLOT: OnceLock<Mutex<Option<Arc<Probe>>>> = OnceLock::new();

    fn slot() -> &'static Mutex<Option<Arc<Probe>>> {
        SLOT.get_or_init(|| Mutex::new(None))
    }

    /// 测试侧句柄：读尝试次数；Drop 自动卸探针（按 Arc 身份判定，不误清他人）。
    pub(crate) struct ProbeGuard {
        probe: Arc<Probe>,
        hits: Arc<AtomicUsize>,
    }

    impl ProbeGuard {
        pub(crate) fn hits(&self) -> usize {
            self.hits.load(Ordering::SeqCst)
        }
    }

    impl Drop for ProbeGuard {
        fn drop(&mut self) {
            let mut slot = slot().lock().unwrap_or_else(|e| e.into_inner());
            if slot
                .as_ref()
                .is_some_and(|installed| Arc::ptr_eq(installed, &self.probe))
            {
                *slot = None;
            }
        }
    }

    /// 装探针并返回测试句柄（同一时刻只支持一个探针；后装覆盖前装）。
    pub(crate) fn install(key: impl Into<String>) -> ProbeGuard {
        let hits = Arc::new(AtomicUsize::new(0));
        let probe = Arc::new(Probe {
            key: key.into(),
            hits: hits.clone(),
        });
        *slot().lock().unwrap_or_else(|e| e.into_inner()) = Some(probe.clone());
        ProbeGuard { probe, hits }
    }

    /// 失败收口发起持久写之前调用；命中被观察的 requestId 才计数（非阻塞）。
    pub(crate) fn fire(request_id: &str) {
        let probe = slot().lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(probe) = probe {
            if probe.key == request_id {
                probe.hits.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
}

/// **C-7**：推进已存在的原请求记录（相位/终态）。只更新，不插入——记录缺失时
/// 报告失败而不是凭空造一条「已完成/已失败」的账。首次落库必须走
/// [`reserve_create_request`]。
fn persist_create_request(
    st: &Arc<RemoteState>,
    record: &CreateRequestRecord,
) -> Result<(), String> {
    let raw = serde_json::to_string(record).map_err(|e| e.to_string())?;
    let key = create_request_key(&record.request_id);
    // 测试闸门：停在「回读/序列化完成、真实 UPDATE 尚未执行」这一刻。
    // `#[cfg(test)]` 保证非测试构建完全不存在（生产语义零改动）。
    #[cfg(test)]
    persist_gate::fire(&record.request_id);
    st.store
        .with(|conn| crate::database::dao::settings::try_update_setting_conn(conn, &key, &raw))
        .map_err(|e| format!("REMOTE_CREATE_REQUEST_PERSIST_FAIL: 持久新建请求失败: {e}"))?
        .then_some(())
        .ok_or_else(|| {
            format!(
                "REMOTE_CREATE_REQUEST_PERSIST_FAIL: 原请求记录缺失（{}），拒绝凭空重建",
                record.request_id
            )
        })
}

/// 默认探针首句（spec §2：空回车不物化）
const CREATE_DEFAULT_FIRST_MESSAGE: &str = "hi";

/// **C-7**：受理回账响应——原请求身份核对通过则回原 taskId（不重放任何副作用），
/// 身份不符按 `request_conflict` 拒绝。
fn create_request_replay_response(
    request_id: &str,
    req: &SessionCreateReq,
    text: &str,
    existing: CreateRequestRecord,
) -> Response {
    let same_request = existing.host_id == req.expected_host_id.trim()
        && existing.tool == req.tool.trim().to_lowercase()
        && existing.project_path == req.project_path.trim()
        && existing.first_message == text;
    if !same_request {
        return json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({ "error": "request_conflict", "requestId": request_id }),
        );
    }
    json_no_store(
        StatusCode::OK,
        serde_json::json!({
            "taskId": existing.task_id,
            "requestId": existing.request_id,
            "projectPath": existing.project_path,
            "hostPath": existing.host_path,
            "hasActiveSession": existing.has_active_session,
        }),
    )
}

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
fn bad_request_reason_detail(reason: &str, detail: &str) -> Response {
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
    st.fresh_session_source().sessions.iter().any(|s| {
        s.agent_type.tool_id() == tool
            && crate::monitor::cwd::normalize_cwd_for_match(&s.project_path) == want
    })
}

/// P1-2：mkdir 后 canonicalize 真值复核（仅 Windows，调用点见 session_create ③）。
/// `\\?\` 前缀剥离（Windows canonicalize 的 NT 路径形态）后交完整校验链——剥离
/// 后以 `\\` 开头 = 网络卷真身（映射盘/subst），validate 的 not_local_volume 拦。
/// canonicalize 自身失败 → 拒绝（fail-closed）：安全复核的存在前提是能取到真值，
/// 取不到（mkdir 刚成功却读不到真值 = 异常态）时放行等于跳过整道复核。
/// 返回**校验通过的 canonical 串**（评审二轮 P2-2）：调用方以同一串贯穿后续
/// spawn current_dir / find_tui_pid 匹配 / 审计——校验 canonical 而 spawn 原始
/// 串存在 TOCTOU 残余，且 8.3/junction 形态原始串会让 cwd 匹配假阴性（假超时）。
#[cfg(windows)]
fn revalidate_canonical_dir(dir: &str) -> Result<String, crate::inject::create_path::PathReject> {
    let canon = std::fs::canonicalize(dir).map_err(|e| crate::inject::create_path::PathReject {
        code: "mkdir_failed",
        message: format!("路径真值解析失败（{dir}）：{e}"),
    })?;
    let canon = canon
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string();
    crate::inject::create_path::validate(&canon, std::env::consts::OS)?;
    Ok(canon)
}

/// POST /m/api/v1/session-create：新建会话任务（spec §3）。
/// - 校验链（同步 400 带 reasonCode）：工具门（白名单 ∧ enabledTools ∧ 安装探测）
///   → `create_path::validate`（trim 契约：判定与 create_dir_all 与起窗 cwd 全用
///   同一 trim 后串，评审 I1）→ `create_dir_all`（mkdir_failed）；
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
    let _reserve_guard = CREATE_REQUEST_RESERVE_LOCK.lock().await;
    if let Some(response) = confirmed_host_guard(&st, &req.expected_host_id) {
        return response;
    }
    if req.request_id.trim().is_empty() {
        return bad_request_reason("request_identity_required");
    }
    let text = req
        .first_message
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(CREATE_DEFAULT_FIRST_MESSAGE)
        .to_string();
    let request_id = req.request_id.trim().to_string();
    // 已受理原请求先回账：不得因响应丢失或宿主重启再 mkdir / spawn / 注入首句。
    // **C-7**：读库错误 / 坏 JSON 绝不能被当成「缺行」——那会让同一 requestId
    // 再次走完整创建管线（第二窗口 + 重发首句）。Unreadable 一律 503 + 可识别
    // reasonCode，原记录保持原样；只有 Missing 才允许首次插入。
    if !request_id.is_empty() {
        match load_create_request(&st, &request_id) {
            CreateRequestRead::Unreadable(reason) => {
                log::error!(
                    "session-create 原请求记录不可读（{request_id}）：{reason}——拒绝重放副作用"
                );
                return json_no_store(
                    StatusCode::SERVICE_UNAVAILABLE,
                    serde_json::json!({
                        "error": "request_unreadable",
                        "reasonCode": "request_unreadable",
                        "requestId": request_id,
                    }),
                );
            }
            CreateRequestRead::Loaded(existing) => {
                // 已在受理回账路径命中：按原记录回执，绝不推进任何副作用。
                return create_request_replay_response(&request_id, &req, &text, *existing);
            }
            CreateRequestRead::Missing => {}
        }
    }
    // ② 工具门（三道：白名单 ∧ enabledTools ∧ 安装探测）
    let tool = req.tool.trim().to_lowercase();
    let hub = st.create_hub.clone();
    if !crate::inject::create::CREATE_TOOLS.contains(&tool.as_str())
        || !tool_enabled(&st, &tool)
        || !(hub.tool_probe)(&tool)
    {
        return bad_request_reason("tool_unavailable");
    }
    // ③ 路径校验链（trim 契约：同一 trim 后串贯穿 validate / create_dir_all / 起窗 cwd）
    let dir = req.project_path.trim().to_string();
    if dir.chars().count() > MAX_SEND_CHARS {
        // 评审修复⑥：超长路径回 reasonCode（移动端分診可辨），与首句封顶同标尺
        return bad_request_reason("path_too_long");
    }
    // 首句入参封顶（C6 评审 I1）：与 /session-send 同标尺（10k），防无界注入文本
    if let Some(m) = &req.first_message {
        if m.trim().chars().count() > MAX_SEND_CHARS {
            return bad_request();
        }
    }
    if let Err(rej) = crate::inject::create_path::validate(&dir, std::env::consts::OS) {
        // 修复批 I1：定位详情双通道（响应体 reason + 服务端日志），排障主张成立
        log::warn!("session-create 路径拒绝（{dir}）: {}", rej.message);
        return bad_request_reason_detail(rej.code, &rej.message);
    }
    // F4：Windows 以父目录句柄逐段创建，不使用「字符串预检 + create_dir_all」。
    // 创建链中的重解析点、实际落点不合格或回滚不完整都拒绝后续起窗/注入。
    #[cfg(windows)]
    let (verified_target, dir) = match crate::inject::create_path::create_actual_target_guard(&dir)
    {
        Ok(guard) => {
            let path = guard.path().to_owned();
            (Some(guard), path)
        }
        Err(rej) => {
            log::warn!(
                "session-create 创建前实际落点拒绝（{dir}）: {}",
                rej.message
            );
            return bad_request_reason_detail(rej.code, &rej.message);
        }
    };
    #[cfg(not(windows))]
    if let Err(e) = std::fs::create_dir_all(&dir) {
        log::warn!("session-create mkdir 失败（{dir}）: {e}");
        return bad_request_reason("mkdir_failed");
    }
    // P1-2 安全复核（评审 2026-10-03）：文本段黑名单挡不住文件系统层变形——
    // 8.3 短名（C:\PROGRA~1）、尾点段、junction/符号链接都能以「无害段名」通过
    // validate，真实落点却在系统/凭据目录。mkdir 后 canonicalize 取**真值路径**
    // 再过一遍完整校验链（黑名单 + 本地卷 + ASCII：junction 目标任一不达标同拒），
    // 并以**同一 canonical 串**贯穿后续全链（评审二轮 P2-2：spawn current_dir /
    // find_tui_pid 匹配 / 审计不得回用原始变形串——校验与使用的 TOCTOU 残余 +
    // 8.3/junction 原始串的 cwd 匹配假阴性一并消除）。仅 Windows：变形向量
    // （8.3/junction）是 Windows 形态；非 Windows 跳过还避开 macOS /tmp→/private
    // 符号链接把合法临时目录误判进 CREATE_SYSTEM_DIRS_MAC。
    #[cfg(windows)]
    let dir = match revalidate_canonical_dir(&dir) {
        Ok(canon) => canon,
        Err(rej) => {
            log::warn!(
                "session-create canonicalize 复核拒绝（{dir}）: {}",
                rej.message
            );
            return bad_request_reason_detail(rej.code, &rej.message);
        }
    };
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
    // ⑤ 全局单飞（占位与检查同锁原子）：在飞 → 409
    let Some(task_id) = hub.reserve_for(
        if request_id.is_empty() {
            None
        } else {
            Some(request_id.clone())
        },
        Some(tool.clone()),
        Some(req.project_path.trim().to_string()),
    ) else {
        return json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({ "error": "conflict" }),
        );
    };
    // ⑥ 组装首句前先把原请求持久化；落账失败不得起窗或发送首句。
    // **C-7**：首次写入必须**唯一**（ON CONFLICT DO NOTHING）。若并发/外部先写了
    // 同键记录，回读原记录而不是覆盖重建——身份一致则幂等回执，否则 request_conflict。
    let request_record = if request_id.is_empty() {
        None
    } else {
        let record = CreateRequestRecord {
            request_id: request_id.clone(),
            task_id,
            host_id: req.expected_host_id.trim().to_string(),
            tool: tool.clone(),
            project_path: req.project_path.trim().to_string(),
            // 起窗使用过的实际目录（Windows 为 canonical 串；其它平台等于原串）。
            host_path: Some(dir.clone()),
            first_message: text.clone(),
            has_active_session: has_active,
            phase: "opening_terminal".to_string(),
            detail: None,
            session_id: None,
            spawned_pid: None,
            uncertain: false,
            launch_attribution: None,
        };
        match reserve_create_request(&st, &record) {
            Ok(CreateRequestReserve::Inserted) => Some(record),
            Ok(CreateRequestReserve::Existing(existing)) => match *existing {
                CreateRequestRead::Loaded(existing) => {
                    // 抢占前已被同键写入：本任务从未起窗/注入，作废占位后按原记录回执。
                    hub.update(task_id, |task| {
                        task.phase = "failed".to_string();
                        task.detail =
                            Some("同一原请求已被并发受理；本次未起窗、未发送首句".to_string());
                        task.uncertain = true;
                    });
                    return create_request_replay_response(&request_id, &req, &text, *existing);
                }
                CreateRequestRead::Unreadable(reason) => {
                    hub.update(task_id, |task| {
                        task.phase = "failed".to_string();
                        task.detail = Some(format!(
                            "REMOTE_CREATE_REQUEST_PERSIST_FAIL: 原请求记录不可读：{reason}"
                        ));
                        task.uncertain = true;
                    });
                    log::error!(
                        "session-create 唯一插入冲突且原记录不可读（{request_id}）：{reason}——拒绝覆盖"
                    );
                    return json_no_store(
                        StatusCode::SERVICE_UNAVAILABLE,
                        serde_json::json!({
                            "error": "request_unreadable",
                            "reasonCode": "request_unreadable",
                            "requestId": request_id,
                        }),
                    );
                }
                CreateRequestRead::Missing => {
                    // 事务内回读不可能得到 Missing（刚判定冲突）；防御臂按不可读处理。
                    hub.update(task_id, |task| {
                        task.phase = "failed".to_string();
                        task.detail = Some("原请求记录冲突但回读缺失".to_string());
                        task.uncertain = true;
                    });
                    return json_no_store(
                        StatusCode::SERVICE_UNAVAILABLE,
                        serde_json::json!({
                            "error": "request_unreadable",
                            "reasonCode": "request_unreadable",
                            "requestId": request_id,
                        }),
                    );
                }
            },
            Err(error) => {
                hub.update(task_id, |task| {
                    task.phase = "failed".to_string();
                    task.detail = Some(error.clone());
                });
                return json_no_store(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({ "error": "create_persist_failed", "reason": error }),
                );
            }
        }
    };
    let accepted_request_id = request_record
        .as_ref()
        .map(|record| record.request_id.clone());
    let accepted_project_path = request_record
        .as_ref()
        .map(|record| record.project_path.clone());
    // C05：受理回执同时回传宿主规范化实际目录（旧请求/旧客户端无该字段 → null）。
    let accepted_host_path = request_record
        .as_ref()
        .and_then(|record| record.host_path.clone());
    let signature_on = st
        .store
        .with(crate::inject::normalize::message_signature_enabled_conn);
    let composed =
        crate::inject::normalize::compose_injection_flagged(&device_name, &text, signature_on);
    let watch_request = request_record.clone();
    let run = CreateRun {
        task_id,
        tool,
        dir,
        composed,
        device_id,
        device_name,
        request: request_record,
        launch_attribution: None,
        #[cfg(windows)]
        verified_target,
    };
    // 管线 detached 跑 + panic 兜底（C6 评审 M4）：spawn_blocking panic 会留下
    // 非终态任务 → 单飞额度被永久占用（后续 create 恒 409）。监视 JoinHandle，
    // panic（JoinError）时把任务置 failed——正常路径已自置终态，此处只兜异常中止。
    let pipeline_st = st.clone();
    let handle = tokio::task::spawn_blocking(move || run_create_pipeline(pipeline_st, run));
    let watch_st = st.clone();
    tokio::spawn(async move {
        if handle.await.is_err() {
            const DETAIL: &str = "创建管线异常中止，结果待核对——请返回看板手动核对";
            // **发布顺序纪律（与失败臂同一条）**：先落账、后发布内存终态。
            // 反序留下的窗口里进程若被杀/重启，重启收口只能给出通用
            // 「主机重启后…」文案，真实原因（管线 panic）随之丢失。
            //
            // 为什么这里「先写库、后发布」不存在并发写者：`handle.await.is_err()`
            // 只在 `spawn_blocking` 闭包**已经 panic 并 unwind 之后**才成立——该
            // 任务的唯一生产者此刻已从 hub 上退出，此后不可能再有任何
            // `create_hub.update`；本块是唯一收口方。
            //
            // 先看内存态：已是终态（正常路径自置）→ 直接返回，保持原 `interrupted
            // == false` 的效果。
            let reached_terminal = watch_st
                .create_hub
                .snapshot(task_id)
                .map(|snapshot| snapshot.phase == "done" || snapshot.phase == "failed")
                .unwrap_or(false);
            if reached_terminal {
                return;
            }
            if let Some(mut settled) = watch_request {
                // **C-7/C-8**：panic 兜底不得用受理时的初始快照覆盖已落账的
                // 事实——管线可能已写入已证归属/pid，甚至已落账成功终态
                // （panic 发生在发布 done 之后）。先回读原记录：
                // - 持久终态 done/failed → 采纳该终态（含 detail/session_id/
                //   uncertain）到内存态后返回，**不得**用 failed 覆盖它
                //   （把成功记录写成失败比原缺陷更糟）；
                // - Missing → **明确零 UPDATE**：persist 是 UPDATE-only，缺行必然
                //   失败；「回读到缺行后、UPDATE 前出现同键新行」的窗口还会让旧
                //   快照覆盖新行。只收口内存态与日志，不写库；
                // - Unreadable → **禁止写库**（见分支内注释），只发布内存失败态。
                let mut persist_settled = true;
                match load_create_request(&watch_st, &settled.request_id) {
                    CreateRequestRead::Loaded(existing) => {
                        if existing.phase == "done" || existing.phase == "failed" {
                            let existing = *existing;
                            watch_st.create_hub.update(task_id, |t| {
                                t.phase = existing.phase.clone();
                                t.detail = existing.detail.clone();
                                t.session_id = existing.session_id.clone();
                                // **修复 3**：归属证据（launch_attribution/
                                // spawned_pid）必须一并采纳——状态 GET 会以内存态
                                // 覆盖持久值，漏掉它们会让有效 `done` 被判
                                // `CREATE_DONE_UNPROVEN` 降级为待核对，用户失去
                                // 跳转入口。
                                t.launch_attribution = existing.launch_attribution.clone();
                                t.spawned_pid = existing.spawned_pid;
                                t.uncertain = existing.uncertain;
                            });
                            return;
                        }
                        settled = *existing;
                    }
                    CreateRequestRead::Missing => {
                        // **C-7（2026-12-04 返修）**：缺行 = 无可更新之账。显式
                        // 零 UPDATE（不凭空重建、不覆盖同键新行），只发布内存态。
                        log::error!(
                            "新建请求异常中止且原记录缺失（{}）：不凭空重建/覆盖",
                            settled.request_id
                        );
                        persist_settled = false;
                    }
                    // **为什么 panic 路径上 Unreadable 不可写：done 可达。**
                    // 本分支只在 `handle.await.is_err()`（管线闭包已 panic）后
                    // 进入，而管线可能已完成 `persist_create_request(done)` 却
                    // 还没执行 `create_hub.update(done)` 就 panic——此时内存仍
                    // 非终态（不走上面的 reached_terminal 早退），回读若因 DB
                    // 瞬时错误/部分损坏返回 Unreadable，拿受理时的
                    // opening_terminal 快照改写成 failed 落库，就会把**已成功
                    // 的记录写成失败**。`CreateRequestRead` 的不变式也明写：
                    // Unreadable 结果未知，不得覆盖原记录。因此这里只记日志、
                    // 跳过落账；内存失败态仍由块末尾发布（释放单飞额度）。
                    CreateRequestRead::Unreadable(reason) => {
                        log::error!(
                            "新建请求异常中止但原记录不可读（{}）：{reason}——结果未知，拒绝覆盖原记录",
                            settled.request_id
                        );
                        persist_settled = false;
                    }
                }
                settled.phase = "failed".to_string();
                settled.detail = Some(DETAIL.to_string());
                settled.uncertain = true;
                // 落账失败只记日志、不 return：内存失败态仍必须发布，
                // 否则单飞额度被永久占用（后续 create 恒 409）。
                // Unreadable 时整段跳过（persist_settled = false）：覆盖不可读
                // 记录可能抹掉已落账的 done。
                if persist_settled {
                    if let Err(error) = persist_create_request(&watch_st, &settled) {
                        log::error!(
                            "新建请求异常中止落账失败（{}）：{error}",
                            settled.request_id
                        );
                    }
                }
            }
            // 最后才发布内存终态；保留原守卫（正常路径可能已在回读期间置终态）。
            watch_st.create_hub.update(task_id, |t| {
                if t.phase != "done" && t.phase != "failed" {
                    t.phase = "failed".to_string();
                    t.detail = Some(DETAIL.to_string());
                    t.uncertain = true;
                }
            });
        }
    });
    // ⑦ 立即回执（任务在飞；黄字信号随行）
    json_no_store(
        StatusCode::OK,
        serde_json::json!({
            "taskId": task_id,
            "requestId": accepted_request_id,
            "projectPath": accepted_project_path,
            "hostPath": accepted_host_path,
            "hasActiveSession": has_active,
        }),
    )
}

/// 管线一次运行的封闭上下文（spawn_blocking 全程持有；设备身份来自 POST 闸门
/// 上下文，管线内审计/组装均取自此——spec §4.5）
struct CreateRun {
    task_id: u64,
    tool: String,
    /// trim 后目标目录（validate / create_dir_all / 起窗 cwd 同一串）
    dir: String,
    /// 实际注入的首句（compose 产物，带移动端签名）
    composed: String,
    device_id: String,
    device_name: String,
    request: Option<CreateRequestRecord>,
    /// **C-8**：首键前已证实的启动归属来源。进入处置/注入阶段后恒为 `Some`
    /// （未证明的路径已在锚定后立即 fail-closed）；`done` 判定再复核一次，防止
    /// 将来有人把门挪走。
    launch_attribution: Option<String>,
    /// Windows 起窗前持续持有的已验证目录句柄守卫（阻止异步窗口期被删除/重命名替换）。
    #[cfg(windows)]
    verified_target: Option<crate::inject::create_path::VerifiedTargetDir>,
}

/// create 审计行的 content 摘要（目标目录+tool；**不写首句原文**——首句走 send 行）
fn create_audit_summary(run: &CreateRun) -> String {
    format!("create {} @ {}", run.tool, run.dir)
}

/// **修复 1**：失败收口的持久账本写策略。
///
/// 完成臂在回读到 `Unreadable` / `Missing` 后已持有 `verified = Some(sid)`
/// （本次创建**确实成功**的证据），却因无法可靠落账而转入失败收口。收口函数会
/// 再回读一次——若这次瞬时读错已恢复（读到 `Loaded(opening_terminal)`），按
/// 默认策略就会写 `failed`：**把已知成功记成失败**，用户看到失败提示后很可能
/// 重开新请求 → 第二个窗口 + 重复首句。因此完成臂的这两条分支必须显式传
/// `Forbid`，把「此刻禁止写持久账本」的结论传递到收口函数内部。
#[derive(Clone, Copy)]
enum CreatePersistPolicy {
    /// 允许按回读三态推进失败终态（常规失败路径的现状）。
    Allow,
    /// 禁止写持久账本（无论回读结果如何）。只记录跳过原因，内存态与审计照常。
    Forbid { reason: &'static str },
}

/// **C-7**：失败收口的**写入证据**（审计与用户文案共用同一判据）。
///
/// 「确定零写」与「可能已写」是两条不同的账：
/// - `ProvenZeroWrite`：本次失败发生在任何键/正文送达目标终端之前（起窗失败、
///   基线不可读、归属未证明……）→ 审计记 `zero_write:<code>`；
/// - `PossiblyWritten`：首句可能已经写出（物化未证实/落账失败/未识别屏且执行层
///   无法排除已写）→ 审计记 `uncertain:<code>`。
///
/// 旧实现把两者统一写成 `failed:<code>`，用户与复盘无法区分「重试安全」和
/// 「可能已产生第二个会话」。
#[derive(Clone, Copy, PartialEq, Eq)]
enum CreateWriteProof {
    /// 已确定没有任何按键或首句写出。
    ProvenZeroWrite,
    /// 可能已写出（或无法证明未写出）——只能按未知处理。
    PossiblyWritten,
}

/// 任务置 failed（detail = 中文现场；`window_kept` = 终端窗口在场，追加
/// 「保留供查看现场」减压指引——失败不自动清场）并落 create 审计行。
/// `evidence`（§4.4 补实现）：unrecognized_screen 失败的证据快照路径——追加到
/// detail（用户可见排障入口）与审计 result（`zero_write:`/`uncertain:<code>`
/// 的 evidence 后缀，spec「审计行附路径」的落点）
/// `persist`（修复 1）：本收口是否允许写持久账本——完成臂已持有 `verified` 证据
/// 时传 `Forbid`，见 [`CreatePersistPolicy`]。
/// `write_proof`（C-7）：本次失败能否证明「零写」——决定审计前缀，见
/// [`CreateWriteProof`]。
///
/// `allow(clippy::too_many_arguments)`：9 个形参全是「本次失败现场」的一次性字段，
/// 收成结构体只会把 10 处调用点各撑成 6-8 行且无一处复用该结构（先例：DAO 层
/// `write_audit::record_conn` 同口径）。
#[allow(clippy::too_many_arguments)]
fn fail_create_task(
    st: &Arc<RemoteState>,
    run: &CreateRun,
    code: &str,
    detail: String,
    window_kept: bool,
    evidence: Option<&str>,
    uncertain: bool,
    persist: CreatePersistPolicy,
    write_proof: CreateWriteProof,
) {
    let detail = if window_kept {
        format!("{detail}（终端窗口保留供查看现场）")
    } else {
        detail
    };
    let detail = match evidence {
        Some(p) => format!("{detail}（现场快照：{p}）"),
        None => detail,
    };
    // **发布顺序纪律（与完成臂同一条）**：先落账终态，再发布内存终态。
    // 反序会留下真实窗口——HB 快照已 seen failed、持久行仍是 opening_terminal；
    // 进程恰在此窗口内被杀/重启，重启收口会把假「启动中」转成通用「主机重启后…」，
    // 真实失败原因（如 attribution_unproven）随之丢失。
    // 落账失败仍必须发布内存失败态（否则单飞额度被永久占用）——错误只记日志。
    // 回读结果是否为「已落账成功终态」——用于采纳终态（内存不发布失败）与审计
    // 结果改写（修复 4）。
    let mut adopted_persisted_done = false;
    if let Some(record) = &run.request {
        // **C-7/C-8**：失败态只推进终态字段；若原记录已含已证归属/pid（锚定后
        // 的失败路径），必须保留，不得用 `run.request` 的旧快照覆盖回去。
        //
        // **先回读原记录，按三态决定是否允许写失败态**（终审三条）：
        // - `Loaded(done)`：真实成功已落账——例如前一次 `persist_create_request(done)`
        //   虽返回 `Err` 但实际已写入（SQLite `AFTER UPDATE` 触发器的 `RAISE(FAIL)`
        //   语义会保留报错前已执行的修改），或未来出现其它写者。此时**不得改写**，
        //   把该终态采纳到内存后只落审计；把成功篡改成失败比原缺陷更糟。
        // - `Loaded(其它)`：按失败终态推进（失败路径可重入）。
        // - `Missing`（修复 2）：无记录可写——persist 是 UPDATE-only，缺行必然
        //   返回 Err（无效 SQL + 误导性 error 日志）。更关键的是「回读到缺行后、
        //   UPDATE 前若有同键新行出现」的窗口：旧快照会覆盖新行。不写即消除该窗口。
        // - `Unreadable(reason)`：**不得覆盖原记录**。来源有二：`db_read_failed`
        //   是**瞬时**读库错误，`record_corrupt` 才是真损坏；瞬时读错时记录可能
        //   完好、甚至已是 `done`，此时拿受理快照写 `failed` 就是数据损坏。
        //   `CreateRequestRead` 契约明写「Unreadable 不得覆盖原记录」，故与 panic
        //   兜底同一处置：只记日志、跳过落账。**代价**：持久态可能停在
        //   `opening_terminal`，重启后 GET 走通用「主机重启后…」文案，丢失具体
        //   失败原因——这是数据完整性优先于文案精度的可接受降级。
        let mut persist_settled = matches!(persist, CreatePersistPolicy::Allow);
        // 回读结果已是已落账成功终态：不改写、不发布失败（采纳到内存）。
        let mut already_done = false;
        let mut settled = match load_create_request(st, &record.request_id) {
            CreateRequestRead::Loaded(existing) => {
                already_done = existing.phase == "done";
                *existing
            }
            CreateRequestRead::Missing => {
                // **修复 2**：缺行不尝试写（persist UPDATE-only 必失败；且写入
                // 会与「同键新行刚出现」的窗口竞态，用旧快照覆盖新行）。
                log::error!(
                    "新建请求失败态未落账——原记录缺失（{}）：不凭空重建/覆盖",
                    record.request_id
                );
                persist_settled = false;
                record.clone()
            }
            CreateRequestRead::Unreadable(reason) => {
                log::error!(
                    "新建请求失败态未落账——原记录不可读（{}）：{reason}；结果未知，拒绝覆盖原记录",
                    record.request_id
                );
                persist_settled = false;
                record.clone()
            }
        };
        if let CreatePersistPolicy::Forbid { reason } = persist {
            // **修复 1 核心**：完成臂已持有 `verified` 证据（本次创建确实成功），
            // 此刻即使回读恢复为可读的 `opening_terminal`，也**不得**凭空写
            // `failed`——那等于把已知成功记成失败，用户会重开新请求造成第二个
            // 窗口 + 重复首句。禁止写入时无论回读结果如何都不落库。
            log::error!(
                "新建请求失败态跳过落账（{}）：{reason}——不写持久账本，仅收口内存态与审计",
                record.request_id
            );
            persist_settled = false;
        }
        if !already_done {
            settled.phase = "failed".to_string();
            settled.detail = Some(detail.clone());
            settled.uncertain = uncertain;
            if persist_settled {
                // 测试探针：失败收口真正发起持久写（修复 2 回归观测点）。
                #[cfg(test)]
                fail_persist_probe::fire(&record.request_id);
                if let Err(error) = persist_create_request(st, &settled) {
                    log::error!("新建请求失败态落账失败（{}）：{error}", record.request_id);
                }
            }
        } else {
            adopted_persisted_done = true;
        }
        st.create_hub.update(run.task_id, |t| {
            if already_done {
                // 与 panic 兜底同名分支同款：采纳已落账终态（保留其 detail/
                // session_id/归属证据），不发布失败。
                // **修复 3**：`launch_attribution` 与 `spawned_pid` 必须一并采纳——
                // 状态 GET 会以内存态覆盖持久值，漏掉它们会让一条有效 `done` 因
                // 归属缺失被判 `CREATE_DONE_UNPROVEN` 降级为待核对。
                t.phase = settled.phase.clone();
                t.detail = settled.detail.clone();
                t.session_id = settled.session_id.clone();
                t.launch_attribution = settled.launch_attribution.clone();
                t.spawned_pid = settled.spawned_pid;
                t.uncertain = settled.uncertain;
            } else {
                t.phase = "failed".to_string();
                t.detail = Some(detail.clone());
                t.uncertain = uncertain;
            }
        });
    } else {
        st.create_hub.update(run.task_id, |t| {
            t.phase = "failed".to_string();
            t.detail = Some(detail.clone());
            t.uncertain = uncertain;
        });
    }
    let result = if adopted_persisted_done {
        // **修复 4**：审计是操作流水、终态是结论——本次失败尝试仍留痕，但不得
        // 声称任务终态为失败（内存与持久都已是 done）。用
        // `superseded_by_persisted_done` 记录「本尝试已被已落账的成功终态取代」。
        let mut superseded = format!("superseded_by_persisted_done attempted={code}");
        if let Some(p) = evidence {
            superseded.push_str(&format!(" evidence={p}"));
        }
        superseded
    } else {
        // **C-7**：审计前缀按写入证据分轨（不再统一 `failed:<code>`）。
        let prefix = match write_proof {
            CreateWriteProof::ProvenZeroWrite => "zero_write",
            CreateWriteProof::PossiblyWritten => "uncertain",
        };
        match evidence {
            Some(p) => format!("{prefix}:{code} evidence={p}"),
            None => format!("{prefix}:{code}"),
        }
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
/// 1. opening_terminal：起窗（resume_spawner 缝）→ **立即** pid 锚定（不得插入耗时
///    步骤——C5 not_before 松量 +1s 的硬约束）；
/// 2. dialog_handling：`run_pipeline` 缝装配（屏读步距 / 键间隔 / 物化轮询步距的
///    真实睡眠全部经 create_hub.pacer 缝——内核与管线逻辑零真实睡眠）；
/// 3. waiting_materialize：物化轮询（[`MATERIALIZE_MAX_ROUNDS`] 轮 × 2s 步距预算）
///    → discover 缝逐候选 → confirm_probe 戳命中 → done；
/// 4. 超时 → failed（materialize_timeout）。失败一律不自动清场。
fn run_create_pipeline(st: Arc<RemoteState>, mut run: CreateRun) {
    let hub = st.create_hub.clone();
    let task_id = run.task_id;
    // since 在管线起点采样（信任处置即建 rollout 的工具——codex——其落盘早于首句
    // 注入；since 晚于落盘会整轮 miss。confirm 戳是最终判据，since 取宽不假阳）
    let since = std::time::SystemTime::now();
    // **C05 / R08**：起窗前把「该目录下已存在的会话」拍成基线。
    //
    // 只靠「目录 + mtime>since + 首句尾戳」无法排除同目录的旧会话 A：A 若仍在运行、
    // 继续写日志，它的 mtime 会晚于 since，首句又恰好同文（默认首句就是 "hi"），
    // 就会被误认成本次物化结果 → 写错 `done(A)`。
    //
    // 失败语义：读不出来 = 无基线证据 → 记 `None`，后面**不进入 done 判定**，
    // 按待核对收口（计划要求「证据不齐保持待核对」）。
    let baseline: std::collections::HashSet<String> = match (hub.baseline_sessions)(
        &run.tool, &run.dir,
    ) {
        Ok(ids) => ids,
        Err(reason) => {
            log::warn!(
                "create: 起窗前会话基线不可得（{} @ {}）：{reason}",
                run.tool,
                run.dir
            );
            // C05：基线不可得 = 无法区分「完整空基线」与「读取失败/不完整」。
            // 此时不得起窗、更不得写 done（否则同目录旧会话可能被误认成本次
            // 物化结果）；原请求保留为待核对。
            fail_create_task(
                    &st,
                    &run,
                    "baseline_unavailable",
                    "CREATE_BASELINE_UNAVAILABLE: 无法读取起窗前已有会话（数据缺失或不可读），未启动终端、未发送任何按键或首句，结果待核对——请返回看板手动核对".to_string(),
                    false,
                    None,
                    true,
                    CreatePersistPolicy::Allow,
                    CreateWriteProof::ProvenZeroWrite,
                );
            return;
        }
    };
    // ---- 1. opening_terminal ----
    #[cfg(windows)]
    if let Some(ref verified) = run.verified_target {
        if let Err(rej) = verified.verify_before_launch(&run.dir) {
            fail_create_task(
                &st,
                &run,
                rej.code,
                rej.message,
                false,
                None,
                false,
                CreatePersistPolicy::Allow,
                CreateWriteProof::ProvenZeroWrite,
            );
            return;
        }
    }
    hub.update(task_id, |t| t.phase = "opening_terminal".to_string());
    // **C-8 首键前归属**：每次 launch 生成唯一标记，随 spawn 环境进入目标进程
    // 继承链（S2 实测的同一条 env 通道）；锚定阶段只在目标进程环境复核到同一
    // 标记时才认定 pid——目录/最新 PID/同名/同首句都不作为证明。标记只进环境，
    // 不进首句正文（保持首句原文，未加任何令牌）。
    let launch_marker = format!("{:032x}", rand::random::<u128>());
    let spec = crate::inject::resume::build_create_spawn_spec_with_marker(
        crate::inject::resume::windows_terminal_path().as_deref(),
        &run.dir,
        &run.tool,
        Some(&launch_marker),
    );
    if let Err(e) = (st.resume_spawner)(&spec) {
        fail_create_task(
            &st,
            &run,
            "spawn_failed",
            format!("终端启动失败：{e}"),
            false,
            None,
            false,
            CreatePersistPolicy::Allow,
            CreateWriteProof::ProvenZeroWrite,
        );
        return;
    }
    let anchor = match (hub.pid_finder)(&run.tool, std::path::Path::new(&run.dir), &launch_marker) {
        Ok(anchor) => {
            // Windows 目录句柄守卫持续持有至目标进程被 launch_marker 锚定后再释放，
            // 覆盖 Windows Terminal 异步把 `-d` 派发给既有实例的窗期。
            #[cfg(windows)]
            drop(run.verified_target.take());
            anchor
        }
        Err(e) => {
            // 归属未证明 ≠ 起窗失败：窗口可能已在，但不注入任何键/正文。
            // 保留已起窗事实 + 原请求 + 待核对；不退回最新 PID 猜测。
            let code = if e.starts_with(crate::inject::create::ATTRIBUTION_UNPROVEN_CODE) {
                "attribution_unproven"
            } else {
                "tui_not_found"
            };
            fail_create_task(
                &st,
                &run,
                code,
                e,
                true,
                None,
                true,
                CreatePersistPolicy::Allow,
                CreateWriteProof::ProvenZeroWrite,
            );
            return;
        }
    };
    let pid = anchor.pid;
    hub.update(task_id, |t| t.spawned_pid = Some(pid));
    // **C-8 关键门**：锚定成功但**没有可核实的关联来源** = 未证明归属。此时目标
    // 窗口可能是外部进程，绝不能发第一枚处置键或首句——保留已起窗事实、原请求
    // 与待核对状态，如实呈现 `launch_attribution = None`。
    let Some(attribution) = anchor.launch_attribution else {
        const UNPROVEN: &str = "CREATE_ATTRIBUTION_UNPROVEN: 找到了候选终端进程，但无法证明它由本次启动创建（缺少可核实的启动标记）——未发送任何按键或首句，请人工核对终端现场后在看板处理";
        hub.update(task_id, |t| {
            t.launch_attribution = None;
        });
        fail_create_task(
            &st,
            &run,
            "attribution_unproven",
            UNPROVEN.to_string(),
            true,
            None,
            true,
            CreatePersistPolicy::Allow,
            CreateWriteProof::ProvenZeroWrite,
        );
        return;
    };
    hub.update(task_id, |t| {
        t.launch_attribution = Some(attribution.to_string());
    });
    run.launch_attribution = Some(attribution.to_string());
    // 归属证明与已起窗事实同步落到原请求账（失败不阻塞——内存态与审计仍有事实，
    // 状态 GET 会以内存态为准；此处只为重启后仍能看到已证来源）。
    if let Some(record) = &mut run.request {
        record.launch_attribution = Some(attribution.to_string());
        record.spawned_pid = Some(pid);
        // 写前回读守卫：只在「记录仍是非终态、且可读」时合并写入。
        // 理由：本块写的是非终态字段（launch_attribution/spawned_pid），
        // 若记录此刻已是 done/failed，本写入会把终态相位改写回 opening_terminal
        // 并抹掉 session_id；若 Unreadable（瞬时读错），覆盖原记录同样可能
        // 抹掉已落账的真实结果。契约：Unreadable 不得覆盖原记录。
        // 不写库不影响管线继续：内存 run.launch_attribution 与 hub 已持有
        // 已证事实，状态 GET 以内存态为准；这里只为重启后仍能看到已证来源。
        let writable = match load_create_request(&st, &record.request_id) {
            CreateRequestRead::Loaded(existing) => {
                if existing.phase == "done" || existing.phase == "failed" {
                    log::warn!(
                        "归属证据跳过落账（{}）：原记录已是终态 {}，不覆盖",
                        record.request_id,
                        existing.phase
                    );
                    false
                } else {
                    // 合并到最新记录上再写（保留其它字段的最新值）
                    let mut merged = *existing;
                    merged.launch_attribution = record.launch_attribution.clone();
                    merged.spawned_pid = record.spawned_pid;
                    *record = merged;
                    true
                }
            }
            // **C-7（2026-12-04 返修）**：缺行时**明确零 UPDATE**。`persist_create_request`
            // 是 UPDATE-only，缺行必然失败；更关键的是「回读到缺行后、UPDATE 前若
            // 出现同键新行」的窗口——旧快照会覆盖那条新行。不写即消除该窗口。
            CreateRequestRead::Missing => {
                log::warn!(
                    "归属证据跳过落账（{}）：原记录已缺失，不凭空重建/覆盖",
                    record.request_id
                );
                false
            }
            CreateRequestRead::Unreadable(reason) => {
                log::warn!(
                    "归属证据跳过落账（{}）：原记录不可读（{reason}），拒绝覆盖",
                    record.request_id
                );
                false
            }
        };
        if writable {
            if let Err(error) = persist_create_request(&st, record) {
                log::warn!("新建请求归属证据落账失败（{}）：{error}", record.request_id);
            }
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
    let st_screen = st.clone();
    // 末次屏读快照（§4.4 证据落档）：screen 缝每次回读顺手留存——unrecognized
    // 失败时这就是「现场」；Arc<Mutex> 穿 move 闭包
    let last_screen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let screen_sink = last_screen.clone();
    let screen = move |_p: u32| -> Option<Vec<String>> {
        // 步距睡眠在真缝闭包内（SCREEN_POLL_STEP_MS 消费契约；处置→idle 沉降由本
        // 步距近似覆盖——探测口径内，C6 报告登记）
        (st_screen.create_hub.pacer)(crate::inject::create::SCREEN_POLL_STEP_MS);
        let s = (st_screen.screen_probe)("", pid);
        if let Some(lines) = &s {
            *screen_sink.lock().unwrap_or_else(|e| e.into_inner()) = lines.clone();
        }
        s
    };
    let st_key = st.clone();
    let send_key = move |_p: u32, k: &str| -> Result<(), String> {
        (st_key.create_hub.pacer)(crate::inject::create::KEY_GAP_MS);
        st_key.injector.locate_and_send_key_spec(pid, k, &fam)
    };
    let st_text = st.clone();
    let hub_text = hub.clone();
    let write_fact = std::sync::Arc::new(std::sync::Mutex::new(
        crate::inject::engine::InjectWriteFact::NotWritten,
    ));
    let write_evidence = write_fact.clone();
    let send_text = move |_p: u32, text: &str| -> Result<(), String> {
        // injecting_first 是真实可观察相变——在闭包内置 phase
        hub_text.update(task_id, |t| t.phase = "injecting_first".to_string());
        st_text
            .injector
            .locate_and_inject_spec_with_evidence(pid, text, &fam)
            .map_err(|failure| {
                *write_evidence.lock().unwrap_or_else(|e| e.into_inner()) = failure.fact;
                failure.message
            })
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
        crate::inject::create::CreateStatus::Failed {
            phase: _,
            code,
            message,
        } => {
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
            // 是否允许重试只取决于执行层是否可能写入正文；审计前缀同一判据。
            let write_fact = *write_fact.lock().unwrap_or_else(|e| e.into_inner());
            let uncertain = matches!(
                write_fact,
                crate::inject::engine::InjectWriteFact::MayHaveWritten
            );
            let write_proof = if uncertain {
                CreateWriteProof::PossiblyWritten
            } else {
                CreateWriteProof::ProvenZeroWrite
            };
            fail_create_task(
                &st,
                &run,
                &code,
                message,
                true,
                evidence.as_deref(),
                uncertain,
                CreatePersistPolicy::Allow,
                write_proof,
            );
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
                true,
                CreatePersistPolicy::Allow,
                CreateWriteProof::PossiblyWritten,
            );
            return;
        }
    }
    // ---- 3. waiting_materialize（物化轮询；候选 confirm 戳终判）----
    hub.update(task_id, |t| t.phase = "waiting_materialize".to_string());
    let stamp = crate::inject::confirm::stamp_of(&run.composed).to_string();
    for _ in 0..crate::inject::create::MATERIALIZE_MAX_ROUNDS {
        (hub.pacer)(crate::inject::create::SCREEN_POLL_STEP_MS);
        let candidates = (hub.discoverer)(&run.tool, since, &run.dir);
        // C05：先排除基线内（起窗前就已存在）的会话，再要求尾戳命中。
        let matched: Vec<String> = candidates
            .into_iter()
            .filter(|sid| !baseline.contains(sid))
            .filter(|sid| (st.confirm_probe)(&run.tool, sid, &stamp))
            .collect();
        // **C05/C-8 归属铁律（双重门）**：
        // ① 首键前：本次 launch → 目标进程的关联必须已证（`run.launch_attribution`
        //    Some；未证明的路径早已 fail-closed，这里是纵深防御）；
        // ② 首写后：物化出的会话 sid 是**另一项证据**——必须命中新的、带本人首句
        //    尾戳的候选，且 `launch_attribution` 缝给出的 sid 与之一致。
        // 目录 + 尾戳 + 唯一性仍然只是线索，任何一门不成立都不得写 `done`。
        let request_id = run
            .request
            .as_ref()
            .map(|record| record.request_id.as_str())
            .unwrap_or("");
        let pre_write_attributed = run.launch_attribution.is_some();
        let verified = pre_write_attributed
            .then(|| (hub.launch_attribution)(request_id, &run.tool, &run.dir))
            .flatten()
            .filter(|sid| matched.iter().any(|candidate| candidate == sid));
        // 已证实归属才进入完成路径。
        if let Some(sid) = verified {
            {
                // C05：**先持久化成功，再发布 done**。落账失败不得先跳转/自称完成——
                // 内存态转待核对，原请求保留（重启后由状态查询收口为待核对）。
                if let Some(record) = &run.request {
                    // 回读最新记录再推进（保留已落账的 launch_attribution/pid）。
                    //
                    // **回读不成功时不得盲写 done（终审结论）**：`record` 是**受理
                    // 时**的快照（`spawned_pid` 可能为 None、`session_id` 必缺）。
                    // - `Unreadable`：来源有二——`db_read_failed` 是**瞬时**读库
                    //   错误（真实记录可能完好，甚至已含正确 session_id/归属），
                    //   `record_corrupt` 才是真损坏。用旧快照写 `done` 会**抹掉真实
                    //   session_id**——而 done 决定前端能否导航，session_id 错了会
                    //   跳到错误会话，比停在待核对更糟。
                    // - `Missing`：记录被删后又重建的窗口，同样不该凭空写 done。
                    // 无法可靠落账 → 不宣称成功：按待核对收口（与下面 persist 失败
                    // 分支完全同一处置，语义统一）。
                    let mut settled = match load_create_request(&st, &record.request_id) {
                        CreateRequestRead::Loaded(existing) => *existing,
                        CreateRequestRead::Missing => {
                            log::error!(
                                "新建请求完成态未落账——原记录缺失（{}）：拒绝凭空重建 done",
                                record.request_id
                            );
                            // **修复 1**：此刻管线已持有 `verified = Some(sid)`——本次
                            // 创建确实成功。失败收口不得再回读后写 failed（缺行可能
                            // 只是瞬时窗口/并发删除），故显式禁止持久写。
                            fail_create_task(
                                &st,
                                &run,
                                "create_persist_failed",
                                "CREATE_PERSIST_FAILED: 新建结果落账失败，结果待核对——请返回看板手动核对".to_string(),
                                true,
                                None,
                                true,
                                CreatePersistPolicy::Forbid {
                                    reason: "完成臂已持有 verified 证据且原记录缺失",
                                },
                                CreateWriteProof::PossiblyWritten,
                            );
                            return;
                        }
                        CreateRequestRead::Unreadable(reason) => {
                            log::error!(
                                "新建请求完成态未落账——原记录不可读（{}）：{reason}；结果未知，拒绝覆盖原记录",
                                record.request_id
                            );
                            // **修复 1（Blocker）**：本次回读不可读，但失败收口内部会
                            // **再读一次**——若瞬时读错已恢复（读到 `opening_terminal`），
                            // 默认策略就会写 `failed`，把我们手上的 `verified` 证据
                            // （真实成功）记成失败。必须显式禁止持久写。
                            fail_create_task(
                                &st,
                                &run,
                                "create_persist_failed",
                                "CREATE_PERSIST_FAILED: 新建结果落账失败，结果待核对——请返回看板手动核对".to_string(),
                                true,
                                None,
                                true,
                                CreatePersistPolicy::Forbid {
                                    reason: "完成臂已持有 verified 证据，回读不可读仅为瞬时错误",
                                },
                                CreateWriteProof::PossiblyWritten,
                            );
                            return;
                        }
                    };
                    settled.phase = "done".to_string();
                    settled.session_id = Some(sid.clone());
                    settled.spawned_pid = Some(pid);
                    if let Err(error) = persist_create_request(&st, &settled) {
                        log::error!("新建请求完成态落账失败（{}）：{error}", record.request_id);
                        fail_create_task(
                            &st,
                            &run,
                            "create_persist_failed",
                            "CREATE_PERSIST_FAILED: 新建结果落账失败，结果待核对——请返回看板手动核对".to_string(),
                            true,
                            None,
                            true,
                            CreatePersistPolicy::Allow,
                            CreateWriteProof::PossiblyWritten,
                        );
                        return;
                    }
                }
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
        // 有疑似候选但无法证明归属：绝不写 done、绝不自动跳转；原请求保留待核对。
        if !matched.is_empty() {
            // 候选 sid 同时进日志与用户文案：用户需要按 sid 在看板里手动核对
            // （歧义/未命中归属都不得静默）。
            log::warn!(
                "create: 物化候选无法证明归属（{} 个）：{:?}",
                matched.len(),
                matched
            );
            fail_create_task(
                &st,
                &run,
                "materialize_unverified",
                format!(
                    "CREATE_MATERIALIZE_UNVERIFIED:{}: 发现 {} 个疑似会话，但无法证明由本次启动创建——请返回看板手动核对（疑似：{}）",
                    matched.len(),
                    matched.len(),
                    matched.join("，")
                ),
                true,
                None,
                true,
                CreatePersistPolicy::Allow,
                CreateWriteProof::PossiblyWritten,
            );
            return;
        }
    }
    // ---- 4. 物化超时 ----
    fail_create_task(
        &st,
        &run,
        "materialize_timeout",
        format!(
            "首句已注入但 {} 物化超时（{}s 预算）——请检查终端现场",
            run.tool,
            crate::inject::create::MATERIALIZE_MAX_ROUNDS
                * crate::inject::create::SCREEN_POLL_STEP_MS as usize
                / 1000
        ),
        true,
        None,
        true,
        CreatePersistPolicy::Allow,
        CreateWriteProof::PossiblyWritten,
    );
}

/// GET /m/api/v1/session-create/status?taskId=：任务快照（内存态读口）。
/// 未知 taskId → 404（兔维斯 重启丢任务亦此形态——引导移动端重新发起）。
pub async fn session_create_status(
    State(st): State<Arc<RemoteState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    if let Some(request_id) = params
        .get("requestId")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        let expected_host_id = params
            .get("expectedHostId")
            .map(String::as_str)
            .unwrap_or("");
        if let Some(response) = confirmed_host_guard(&st, expected_host_id) {
            return response;
        }
        let requested_tool = params.get("tool").map(|value| value.trim()).unwrap_or("");
        // **C-7**：读库错误/坏 JSON ≠ 任务不存在。旧实现折叠成 None 后回 404——
        // 前端据此引导重新发起（可能二次起窗/重发首句）。Unreadable 回 503 +
        // request_unreadable，只有真正缺行才 404。
        let mut record = match load_create_request(&st, request_id) {
            CreateRequestRead::Loaded(record) => *record,
            CreateRequestRead::Missing => {
                return json_no_store(
                    StatusCode::NOT_FOUND,
                    serde_json::json!({ "error": "no_task", "requestId": request_id }),
                );
            }
            CreateRequestRead::Unreadable(reason) => {
                log::error!("session-create/status 原请求记录不可读（{request_id}）：{reason}");
                return json_no_store(
                    StatusCode::SERVICE_UNAVAILABLE,
                    serde_json::json!({
                        "error": "request_unreadable",
                        "reasonCode": "request_unreadable",
                        "requestId": request_id,
                    }),
                );
            }
        };
        let requested_path = params
            .get("projectPath")
            .map(|value| value.trim())
            .unwrap_or("");
        // requestId 不是单独的上板身份：主机、工具、目录都必须与原提交一致。
        if record.host_id != expected_host_id.trim()
            || record.tool != requested_tool
            || record.project_path != requested_path
        {
            return json_no_store(
                StatusCode::NOT_FOUND,
                serde_json::json!({ "error": "no_task", "requestId": request_id }),
            );
        }
        // **C-7 / C-8（2026-12-04 返修）**：`done` 是**两条独立证据同时成立**才算：
        // ① 持久记录本身是 `done`（管线先落账、后发布内存态——内存 done 不能替
        //    持久账作证；旧实现把内存态覆盖到已加载记录后只看 SID/归属非空，等于
        //    用「谁更新，谁就是 done」）；
        // ② 已物化 SID 与本次启动归属都非空（C-8 归属铁律）。
        // 任一门不成立 → 一律降级为待核对：不返回可导航的成功态，用户只能回看板
        // 手动核对，不会自动跳转。
        let persisted_phase = record.phase.clone();
        let volatile_owner = st.create_hub.snapshot(record.task_id).filter(|task| {
            task.request_id.as_deref() == Some(record.request_id.as_str())
                && task.tool.as_deref() == Some(record.tool.as_str())
                && task.project_path.as_deref() == Some(record.project_path.as_str())
        });
        if let Some(task) = volatile_owner {
            // 只有 requestId + tool 同时匹配的数字任务才可提供实时相位。
            record.phase = task.phase;
            record.detail = task.detail;
            record.session_id = task.session_id;
            record.spawned_pid = task.spawned_pid;
            record.uncertain = task.uncertain;
            // C-8：内存态是实时权威（持久记录可能停在更早相位）；None 表示归属未证明。
            record.launch_attribution = task.launch_attribution;
        } else if record.phase != "done" && record.phase != "failed" {
            // 重启后原管线已不存在；同号新任务不是原请求。既不能永久显示启动中，
            // 也不能冒领新会话，原请求只能转为结果待核对并等待人工确认。
            record.phase = "failed".to_string();
            record.detail = Some(
                "主机重启后原创建结果待核对；未重新启动或发送首句，请返回看板手动核对".to_string(),
            );
            record.session_id = None;
            record.uncertain = true;
        }
        // `done` 只在「持久 done + 可信 SID + 可信归属」时成立；其余 done 一律降级
        // 为待核对，不返回可导航的成功态。
        if record.phase == "done" {
            let proven_sid = record
                .session_id
                .as_deref()
                .is_some_and(|sid| !sid.trim().is_empty());
            let proven_attribution = record
                .launch_attribution
                .as_deref()
                .is_some_and(|source| !source.trim().is_empty());
            if persisted_phase != "done" || !proven_sid || !proven_attribution {
                record.phase = "failed".to_string();
                record.detail = Some(
                    "CREATE_DONE_UNPROVEN: 创建结果缺少持久完成账或可核实的归属证据，按待核对处理——请返回看板手动核对"
                        .to_string(),
                );
                record.session_id = None;
                record.uncertain = true;
            }
        }
        // 查询只投影实时状态，进度和终态由创建管线落账。迟到的 GET 不回写旧快照。
        return json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "requestId": record.request_id,
                "taskId": record.task_id,
                "tool": record.tool,
                "projectPath": record.project_path,
                "hostPath": record.host_path,
                "phase": record.phase,
                "detail": record.detail,
                "sessionId": record.session_id,
                "spawnedPid": record.spawned_pid,
                "uncertain": record.uncertain,
                "launchAttribution": record.launch_attribution,
            }),
        );
    }
    // 数字 taskId 可在宿主重启后复用，不能单独作为查询或上板身份。
    // 新客户端必须使用上面的 requestId + host + tool + projectPath 全绑定查询。
    json_no_store(
        StatusCode::NOT_FOUND,
        serde_json::json!({ "error": "no_task", "reasonCode": "request_identity_required" }),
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
    #[test]
    fn claude_plan_to_bypass_requires_confirmation_and_unchanged_final_frame() {
        use crate::inject::mode::{MamMode, ModeGroupId};
        let plan = vec![
            "────────────────────────".into(),
            ">".into(),
            "⏸ plan mode on (shift+tab to cycle) · ← for agents".into(),
        ];
        let changed = vec![
            "────────────────────────".into(),
            ">".into(),
            "⏸ manual mode on · ? for shortuts ·←for agents".into(),
        ];
        assert!(!super::claude_step_confirmed(
            &plan,
            ModeGroupId::Mode,
            Some(MamMode::Plan),
            MamMode::Bypass,
            true,
            false
        ));
        assert!(!super::claude_step_confirmed(
            &changed,
            ModeGroupId::Mode,
            Some(MamMode::Plan),
            MamMode::Bypass,
            true,
            true
        ));
        assert!(super::claude_step_confirmed(
            &plan,
            ModeGroupId::Mode,
            Some(MamMode::Plan),
            MamMode::Bypass,
            true,
            true
        ));
    }

    #[test]
    fn claude_step_final_frame_requires_known_mode() {
        use crate::inject::mode::ModeGroupId;
        let unknown = vec![">".to_string(), "unrecognized footer".to_string()];
        assert!(crate::inject::mode::screen_has_input_context(
            "claude", &unknown
        ));
        assert!(!super::mode_step_final_screen_safe(
            "claude",
            ModeGroupId::Mode,
            &unknown
        ));
        let known = vec![
            "────────────────────────".to_string(),
            ">".to_string(),
            "  ⏸ manual mode on · ? for shortuts ·←for agents".to_string(),
        ];
        assert!(super::mode_step_final_screen_safe(
            "claude",
            ModeGroupId::Mode,
            &known
        ));
    }

    #[test]
    fn verified_mode_write_distinguishes_prewrite_release_error_from_written_warning() {
        use std::cell::Cell;
        let release = Cell::new(None);
        let stage = Cell::new(None);
        let any = Cell::new(false);
        let touched = Cell::new(false);
        let error = "INJECT_ATTACH_RELEASE_FAILED: 写前探测释放失败（0x00001234）";
        assert_eq!(
            super::record_verified_mode_write(Err(error.into()), &release, &stage, &any, &touched),
            Err(error.into())
        );
        assert_eq!(release.get(), None);
        assert!(stage.get().is_none() && !any.get() && !touched.get());
        assert!(!super::release_error_may_have_written(error));
        assert!(super::record_verified_mode_write(
            Ok(Some(0x1234)),
            &release,
            &stage,
            &any,
            &touched
        )
        .is_ok());
        assert_eq!(release.get(), Some(0x1234));
        assert!(stage.get().is_some() && any.get() && touched.get());
    }

    /// **T9 P1-1 回归**：`*_release` 路径的错误文本自带「可能已写」事实时，
    /// 错误回执必须报 possibly_delivered，绝不因调用点未更新 any_write 而降级
    /// definitely_unsent（前端会据此解除防重门禁）。
    #[test]
    fn release_error_write_fact_is_not_downgraded_to_definitely_unsent() {
        for error in [
            "INJECT_POSSIBLY_DELIVERED:WriteConsoleInput 失败（0x00000001）",
            "INJECT_PARTIAL_WRITE:写入事实未知，可能已发出部分按键",
        ] {
            assert!(
                super::release_error_may_have_written(error),
                "写后失败必须携带可能已写事实：{error}"
            );
        }
        for error in [
            "INJECT_ZERO_WRITE:clear_pending",
            "INJECT_DEADLINE_EXPIRED: 实际写入前截止已到——零写入",
            "INJECT_TARGET_DRIFT: 终端目标已变化",
        ] {
            assert!(
                !super::release_error_may_have_written(error),
                "确定零写/未开始不得被升级：{error}"
            );
        }
    }

    /// 【Critical 3 · D20】`draft_then_gated_submit` 的屏面闸门：
    /// ① 屏面始终未到草稿/补全判据 → 零提交键、如实 Err；
    /// ② **composer 行**（footer 之上最近光标标记行）出现草稿 → 恰好一次 Tab
    ///    （3787fa7d 用户实测定案，不得反向为 Enter）；
    /// ③ 只有对话流中部的**历史回显** `› /permissions`、composer 为空 → 零 Tab
    ///    （Important 1：`read_screen_window` 返回整窗，不能拿任意行当草稿证据）；
    /// ④ 菜单已画出（含 composer 位置的 `/permissions`）→ 零 Tab（防重复提交）。
    /// 平台无关（不碰真控制台/真屏读），macOS 门禁也真跑。
    #[test]
    fn draft_then_gated_submit_never_sends_blind_and_submits_once() {
        let footer = "  glm-5.3-flash · ~\\proj";
        // 草稿在 composer 行（footer 之上最近的光标标记行）。
        let draft = vec!["› /permissions".to_string(), footer.to_string()];
        let idle = vec!["› Ask Codex to do anything".to_string(), footer.to_string()];
        // 历史回显在对话流中部；composer（footer 之上最近标记行）是空占位。
        let history_echo_only = vec![
            "› /permissions".to_string(),
            "  some earlier conversation output".to_string(),
            "› Ask Codex to do anything".to_string(),
            footer.to_string(),
        ];
        // 完整权限菜单已画出（title + 四档 + footer 锚），且上方残留 `/permissions`
        // 回显——即便 composer 判据被误命中，菜单 guard 也必须拦住第二次提交。
        let menu_drawn = vec![
            "› /permissions".to_string(),
            "  Update Model Permissions".to_string(),
            "  1. Read Only                   Codex can read files".to_string(),
            "› 2. Ask for approval (current)  Codex can read and edit files".to_string(),
            "  3. Approve for me              Only ask for unsafe actions".to_string(),
            "  4. Full Access                 Codex can edit outside workspace".to_string(),
            "  enter select · esc back".to_string(),
        ];
        for (screens, expect_tab, expect_ok) in [
            (vec![idle.clone(), idle.clone()], 0, false),
            (vec![idle.clone(), draft.clone(), draft.clone()], 1, true),
            (
                vec![history_echo_only.clone(), history_echo_only.clone()],
                0,
                false,
            ),
            (vec![menu_drawn.clone(), menu_drawn.clone()], 0, false),
        ] {
            let mut idx = 0usize;
            let mut writes = 0usize;
            let mut sent: Vec<String> = Vec::new();
            let mut ready = || {
                let s = screens[idx.min(screens.len() - 1)].clone();
                idx += 1;
                Some(s)
            };
            let mut send = |key: &str| {
                sent.push(key.to_string());
                Ok(())
            };
            let result = super::draft_then_gated_submit(
                &mut || {
                    writes += 1;
                    Ok(())
                },
                &mut ready,
                2,
                "tab",
                &mut send,
                || {},
            );
            assert_eq!(writes, 1, "草稿只写一次");
            assert_eq!(
                result.is_ok(),
                expect_ok,
                "判据到达与否如实回执：{result:?}"
            );
            assert_eq!(
                sent,
                if expect_tab == 1 {
                    vec!["tab".to_string()]
                } else {
                    vec![]
                },
                "屏面未达 → 零盲发；达到 → 恰一次 Tab（D20 / 3787fa7d）"
            );
        }
    }

    #[test]
    fn macos_approval_requires_dialog_evidence_and_verifies_screen() {
        let body = vec!["1. first".into(), "2. second".into()];
        assert!(super::macos_approval_dialog_options(&body).is_none());
        let dialog = vec![
            "Would you like to proceed?".into(),
            "❯ 1. Yes".into(),
            "  2. No".into(),
            "Esc to cancel".into(),
        ];
        assert!(super::macos_approval_dialog_options(&dialog).is_some());
        assert!(!super::macos_has_active_approval(&body));
        assert!(super::macos_has_active_approval(&dialog[..3]));
        assert!(super::verify_macos_approval_after_write(|| None, || {}, 1).is_err());
        for partial in [
            vec![],
            vec!["❯ 1. Yes".into()],
            vec!["Esc to cancel".into()],
            vec!["unrelated fragment".into()],
            vec![">".into(), "unrelated fragment".into()],
        ] {
            assert!(
                super::verify_macos_approval_after_write(|| Some(partial.clone()), || {}, 1)
                    .is_err()
            );
        }
        let mut historical = dialog.clone();
        historical.push(">".into());
        historical.extend(["1. ordinary".into(), "2. list".into()]);
        assert!(super::macos_approval_dialog_options(&historical).is_none());
        let mut newer = dialog.clone();
        newer.push(">".into());
        newer.extend([
            "Would you like to proceed?".into(),
            "❯ 1. New yes".into(),
            "2. New no".into(),
            "Esc to cancel".into(),
        ]);
        let active = super::macos_approval_dialog_options(&newer).expect("当前框应可读");
        assert_eq!(active[0].label, "New yes");
        let mut separated = dialog.clone();
        separated.extend([
            "ordinary prose after the old dialog".into(),
            "Esc to cancel".into(),
        ]);
        assert!(super::macos_approval_dialog_options(&separated).is_none());
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/e-stage2/claude-approve-dialog-e1.txt");
        let captured: Vec<String> = std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .filter(|line| !line.starts_with("# "))
            .map(str::to_string)
            .collect();
        assert_eq!(
            super::macos_approval_dialog_options(&captured).map(|options| options.len()),
            Some(3)
        );
        assert!(
            super::verify_macos_approval_after_write(|| Some(vec![">".into()]), || {}, 1).is_ok()
        );
        assert!(
            super::verify_macos_approval_after_write(|| Some(dialog.clone()), || {}, 1).is_err()
        );
    }

    #[test]
    fn macos_claude_approval_verifies_idle_composer_after_historical_dialog() {
        let screen = [
            "Would you like to proceed?",
            "❯ 1. Yes",
            "  2. No",
            "Esc to cancel",
            "Completed the requested command.",
            "────────────────────────────────────────",
            "❯",
            "────────────────────────────────────────",
            "⏸ manual mode on · ? for shortcuts",
        ]
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
        assert!(
            super::verify_macos_approval_after_write(|| Some(screen.clone()), || {}, 1).is_ok()
        );
    }

    #[test]
    fn macos_claude_approval_rejects_busy_composer_from_real_capture() {
        let lines: Vec<String> =
            include_str!("../../../tests/fixtures/e-stage2/claude-post-esc-echo.txt")
                .lines()
                .map(str::to_owned)
                .collect();
        assert!(!super::macos_claude_approval_dismissed(&lines));
    }

    #[test]
    fn macos_claude_approval_keeps_active_partial_and_unknown_screens_held() {
        for lines in [
            vec![
                "Would you like to proceed?",
                "❯ 1. Yes",
                "  2. No",
                "Esc to cancel",
            ],
            vec!["Would you like to proceed?", "❯ 1. Yes"],
            vec![
                "────────────────────────────────────────",
                "❯",
                "unknown status",
            ],
        ] {
            let screen = lines.into_iter().map(str::to_string).collect::<Vec<_>>();
            assert!(
                super::verify_macos_approval_after_write(|| Some(screen.clone()), || {}, 1)
                    .is_err()
            );
        }
    }

    fn claude_wrapped_bash_approval_screen() -> Vec<String> {
        [
            " Do you want to proceed?",
            " ❯ 1. Yes",
            "   2. Yes, and always allow access to [project-path] from this",
            "      project",
            "   3. Yes, and switch to auto mode · auto mode handles these prompts for you",
            "   4. No",
            "",
            " Esc to cancel · Tab to amend",
        ]
        .iter()
        .map(|line| (*line).to_string())
        .collect()
    }

    #[test]
    fn macos_claude_bash_wrapped_approval_preserves_all_options_and_focus() {
        let options = super::macos_approval_dialog_options(&claude_wrapped_bash_approval_screen())
            .expect("完整审批框应可读");
        assert_eq!(
            options
                .iter()
                .map(|option| option.number)
                .collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );
        assert_eq!(
            options[1].label,
            "Yes, and always allow access to [project-path] from this project"
        );
        assert_eq!(options[3].label, "No");
        assert_eq!(
            options
                .iter()
                .filter(|option| option.highlighted)
                .map(|option| option.number)
                .collect::<Vec<_>>(),
            vec![1]
        );
    }

    #[test]
    fn macos_claude_bash_approval_with_missing_number_is_not_writable() {
        let mut screen = claude_wrapped_bash_approval_screen();
        screen.remove(4);
        assert!(super::macos_approval_dialog_options(&screen).is_none());
    }

    #[test]
    fn macos_claude_bash_approval_with_unrelated_line_is_not_writable() {
        let mut screen = claude_wrapped_bash_approval_screen();
        screen.insert(4, "unrelated content".into());
        assert!(super::macos_approval_dialog_options(&screen).is_none());
    }

    #[test]
    fn macos_claude_bash_approval_requires_final_no() {
        let mut screen = claude_wrapped_bash_approval_screen();
        screen.remove(5);
        assert!(super::macos_approval_dialog_options(&screen).is_none());
    }

    #[test]
    fn macos_claude_bash_short_approval_accepts_explicit_no() {
        for labels in [vec!["Yes", "No"], vec!["Yes", "Yes, always allow", "No"]] {
            let mut screen = vec!["Do you want to proceed?".to_string()];
            screen.extend(labels.iter().enumerate().map(|(i, label)| {
                format!("{}{}. {}", if i == 0 { "❯ " } else { "  " }, i + 1, label)
            }));
            screen.push("Esc to cancel".into());
            let options = super::macos_approval_dialog_options(&screen).expect("完整审批框应可读");
            assert_eq!(options.len(), labels.len());
            assert_eq!(options.last().unwrap().label, "No");
        }
    }

    #[test]
    fn macos_claude_bash_approval_rejects_aligned_unknown_content() {
        for index in [4, 6] {
            let mut screen = claude_wrapped_bash_approval_screen();
            screen.insert(index, "      unrelated content".into());
            assert!(super::macos_approval_dialog_options(&screen).is_none());
        }
    }

    #[test]
    fn macos_claude_bash_approval_rejects_unknown_first_label() {
        let screen = [
            "Do you want to proceed?",
            "❯ 1. Yes (incomplete)",
            "  2. Yes, and always allow access",
            "Esc to cancel · Tab to amend",
        ]
        .map(str::to_string);
        assert!(super::macos_approval_dialog_options(&screen).is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn claude_ordinary_approval_identity_survives_focus_only_amend_hint() {
        let initial = claude_wrapped_bash_approval_screen();
        let mut focused_second = initial.clone();
        focused_second[1] = "   1. Yes".into();
        focused_second[2] = " ❯ 2. Yes, and always allow access to [project-path] from this".into();
        focused_second[7] = " Esc to cancel".into();
        assert_eq!(
            super::macos_approval_identity(&initial),
            super::macos_approval_identity(&focused_second)
        );
        let mut options_changed = focused_second.clone();
        options_changed[5] = "   4. No, use a different request".into();
        assert_ne!(
            super::macos_approval_identity(&initial),
            super::macos_approval_identity(&options_changed)
        );
        focused_second[7] = " Esc to cancel · Another action".into();
        assert_ne!(
            super::macos_approval_identity(&initial),
            super::macos_approval_identity(&focused_second)
        );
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

    /// C08 / T06 夹具：最小可反序列化会话（只填本组用例关心的身份字段）。
    fn mode_target_session(id: &str, agent_type: &str, pid: u32) -> crate::session::Session {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "agentType": agent_type,
            "projectName": "p",
            "projectPath": "/p",
            "title": null,
            "gitBranch": null,
            "githubUrl": null,
            "status": "waiting",
            "lastMessage": null,
            "lastMessageRole": null,
            "lastMessageSubagentReport": false,
            "flapFromSubagentActivity": false,
            "lastActivityAt": "2026-12-04T00:00:00Z",
            "pid": pid,
            "cpuUsage": 0.0,
            "activeSubagentCount": 0,
            "form": "cli",
            "jumpSupported": false,
            "unread": false
        }))
        .expect("mode target session fixture")
    }

    /// **C08 / T06 回归锁**：终端配置按冻结 `(session_id, agent_type, pid)` 定位目标——
    /// 同 SID 跨工具不撞第一个；pid 不再相同 = 原实例已被替换；三键全缺才走旧口径。
    #[test]
    fn mode_target_identity_selects_scoped_session_only() {
        let sessions = vec![
            mode_target_session("sess-same", "claude", 111),
            mode_target_session("sess-same", "codex", 222),
        ];
        // 工具参与匹配：要求 codex 时命中 codex 那条。
        let codex = select_mode_session(
            sessions.clone(),
            "sess-same",
            &["codex".to_string()],
            Some(222),
        )
        .expect("codex 目标应命中");
        assert_eq!(codex.agent_type, crate::session::AgentType::Codex);
        assert_eq!(codex.pid, 222);
        // 同 SID 但请求的是第三家工具 → ToolMismatch（零写，绝不改投）。
        assert_eq!(
            select_mode_session(
                sessions.clone(),
                "sess-same",
                &["opencode".to_string()],
                None
            )
            .expect_err("跨工具同 id 必须拒绝"),
            ModeTargetError::ToolMismatch
        );
        // 同工具但 pid 已是另一个进程实例 → TargetChanged。
        assert_eq!(
            select_mode_session(
                sessions.clone(),
                "sess-same",
                &["codex".to_string()],
                Some(111)
            )
            .expect_err("pid 不符必须拒绝"),
            ModeTargetError::TargetChanged
        );
        // 旧客户端（不带工具/pid）保持既有按 id 取第一个的兼容口径。
        let legacy =
            select_mode_session(sessions.clone(), "sess-same", &[], None).expect("旧口径应命中");
        assert_eq!(legacy.agent_type, crate::session::AgentType::Claude);
        // 完全不存在的 id → NoSession。
        assert_eq!(
            select_mode_session(sessions, "sess-missing", &[], None).expect_err("缺失会话必须拒绝"),
            ModeTargetError::NoSession
        );
    }

    /// **C08 / T06 回归锁**：POST /session-mode 的身份三态必须真正区分
    /// 缺键 / 显式 null / 有效值——缺键走旧客户端兼容，null 与部分键必须 fail-closed。
    #[test]
    fn session_mode_req_identity_distinguishes_missing_null_and_partial() {
        // ① 缺键：旧客户端 → 三键全 None，identity 不成立（兼容裸 SID 路径）。
        let missing: SessionModeReq = serde_json::from_value(serde_json::json!({
            "sessionId": "s1",
            "target": "plan"
        }))
        .expect("缺键请求可解析");
        assert!(missing.expected_host_id.is_none());
        assert!(missing.agent_type.is_none());
        assert!(missing.expected_pid.is_none());
        assert!(!mode_identity_present(&missing), "缺键 = 旧客户端兼容路径");

        // ② 显式 null：键在场但无值 → Some(None)，必须 fail-closed（不得并入缺键）。
        let nulls: SessionModeReq = serde_json::from_value(serde_json::json!({
            "sessionId": "s1",
            "target": "plan",
            "expectedHostId": null,
            "agentType": null,
            "expectedPid": null
        }))
        .expect("null 请求可解析");
        assert!(matches!(nulls.expected_host_id, Some(None)));
        assert!(matches!(nulls.agent_type, Some(None)));
        assert!(matches!(nulls.expected_pid, Some(None)));
        assert!(mode_identity_present(&nulls), "null 是「在场但不可核验」");

        // ③ 部分键（host 有效、工具/pid 缺）：仍视为新客户端，工具/实例必须拒绝。
        let partial: SessionModeReq = serde_json::from_value(serde_json::json!({
            "sessionId": "s1",
            "target": "plan",
            "expectedHostId": "host-A"
        }))
        .expect("部分键请求可解析");
        assert!(matches!(
            partial.expected_host_id.as_ref(),
            Some(Some(value)) if value == "host-A"
        ));
        assert!(partial.agent_type.is_none());
        assert!(partial.expected_pid.is_none());
        assert!(mode_identity_present(&partial));

        // ④ 完整有效值：三键均在场且有值。
        let valid: SessionModeReq = serde_json::from_value(serde_json::json!({
            "sessionId": "s1",
            "target": "plan",
            "expectedHostId": "host-A",
            "agentType": "codex",
            "expectedPid": 4242
        }))
        .expect("完整身份请求可解析");
        assert!(matches!(
            valid.expected_host_id.as_ref(),
            Some(Some(value)) if value == "host-A"
        ));
        assert!(matches!(
            valid.agent_type.as_ref(),
            Some(Some(value)) if value == "codex"
        ));
        assert!(matches!(valid.expected_pid, Some(Some(4242))));
        assert!(mode_identity_present(&valid));
    }

    /// Task 6 回归锁：SSE 首帧快照帧必须携带 `version`（客户端据此做快照对账/纠偏）。
    /// C04：同帧必须携带可信 `hostId`（消费前与 /host 确认对齐）；缺失如实为 null。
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
            Some("host-test"),
        );
        assert_eq!(v.get("version").and_then(|x| x.as_u64()), Some(42));
        assert_eq!(
            v.get("hostId").and_then(|x| x.as_str()),
            Some("host-test"),
            "SSE 快照必须带 /host 同源的 hostId"
        );
        let none = super::snapshot_frame_for_test(
            crate::session::SessionsResponse {
                sessions: vec![],
                total_count: 0,
                waiting_count: 0,
            },
            0,
            None,
        );
        assert!(
            none.get("hostId").is_some_and(serde_json::Value::is_null),
            "身份未知必须显式为 null，不能省略字段"
        );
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
            event_id: None,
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

    #[test]
    fn plan_unverified_kimi_request_blocks_previous_file_but_not_later_plan() {
        let mut messages = plan_pair(&["plan-file", "tool-result"]);
        messages[1].event_id = Some("kimi:tool_result:unverified-plan-session".into());
        assert!(super::latest_plan_event(&messages).is_none());
        messages.extend(plan_pair(&["plan"]));
        assert!(super::latest_plan_event(&messages).is_some());
    }

    /// 丁T2：kimi 的一条 `interaction.request(plan_review)` 同产正文卡与文件卡
    /// （`content::kimi_plan_cards` 固定顺序：正文在前、文件卡在后）——聚合必须取
    /// **正文**（markdown 比路径更完整），不得因文件卡更靠后而降级成路径提示。
    #[test]
    fn plan_from_page_prefers_body_adjacent_to_file_card() {
        // **同事件**两半（event_id 相同）→ 正文优先（markdown 比路径完整）。
        let mut pair = plan_pair(&["user", "plan", "plan-file"]);
        for m in pair.iter_mut() {
            if matches!(m.kind.as_str(), "plan" | "plan-file") {
                m.event_id = Some("evt-plan-1".into());
            }
        }
        let b = plan_from_page(&pair).unwrap();
        assert_eq!(b.content, "# markdown 正文");
        assert!(!b.is_file, "同一事件的正文优先（不降级为路径）");

        // **无事件身份**的相邻 plan + plan-file：不构成同事件证明（P1）→ 取最新
        // 一条（文件卡，给路径）。正文与文件是否同源交由绑定层按 event_id 校验。
        let b = plan_from_page(&plan_pair(&["user", "plan", "plan-file"])).unwrap();
        assert_eq!(b.content, "C:/u/plans/p.md");
        assert!(b.is_file, "无事件 ID 时不得凭相邻把旧正文配给新文件卡");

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
                "切题前屏读正常但无可行动形态（无推进行、非题屏、非 Review）——已中止，未发任何键；请人工核对终端。屏面摘要：rows=2 nonEmpty=2 sha256=0123456789abcdef",
                QUESTION_STAGE_ADVANCE,
            ),
            (
                "屏读正常但解析不出问答选项块（屏面形态与已知题屏不符）——已中止，未发任何键；请人工核对终端。屏面摘要：rows=2 nonEmpty=2 sha256=0123456789abcdef",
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

    /// **屏面摘要无原文回归锁**（Task 9 复审 Important 3）：失败回执经配对端展示，
    /// 屏幕原文（macOS `contents of` 是整个标签页可见文本，含用户命令/输出）绝不
    /// 得外发。摘要只允许行数/非空行数/哈希；同一屏稳定同摘要，改一个字即变。
    #[test]
    fn screen_digest_carries_no_raw_screen_text() {
        let lines = vec![
            "secret command output".to_string(),
            String::new(),
            "second user line".to_string(),
        ];
        let digest = screen_digest(&lines);
        assert!(
            digest.starts_with("rows=3 nonEmpty=2 sha256="),
            "摘要形态 = rows/nonEmpty/sha256：{digest}"
        );
        assert!(!digest.contains("secret"), "不得外发屏幕原文：{digest}");
        assert!(!digest.contains("second"), "不得外发屏幕原文：{digest}");
        assert_eq!(digest, screen_digest(&lines), "同一屏摘要必须稳定");
        // 抗「常量哈希」：**行数相同、总长度相同、仅一字不同**也必须变摘要
        // （若实现返回固定串或只按长度/行数摘要，这里会失败）。
        let same_shape = vec![
            "secret command outpuX".to_string(),
            String::new(),
            "second user line".to_string(),
        ];
        assert_eq!(same_shape.len(), lines.len());
        assert_eq!(
            same_shape.iter().map(|l| l.len()).sum::<usize>(),
            lines.iter().map(|l| l.len()).sum::<usize>()
        );
        assert_ne!(
            digest,
            screen_digest(&same_shape),
            "相同行数/同长度只换一字也必须改变摘要"
        );
        // 指纹本身同样只返回行数与哈希，不返回任何原文片段。
        let (non_empty, hash) = screen_fingerprint(&lines);
        assert_eq!(non_empty, 2);
        assert_eq!(hash.len(), 16);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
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

/// POST /m/api/v1/session-question/submit-batch/resolve —— **宿主只读结算查询**
/// （P1：崩溃遗留/部分写后的安全恢复路径）。
///
/// **不修改任何状态**：没有可信证据能证明「原 attempt 的按键已从终端输入队列消费」，
/// 换卷 / NotPresent / 读错 / 原生读取恢复都不构成该证据，因此本端点**不释放**
/// inflight/possibly。它只按**原 attempt** 返回宿主记录的权威状态，供客户端与用户
/// 判断下一步：
///
/// - `definite_unsent`（宿主确证零写）→ 调用方可安全重试（新认领自然被允许）；
/// - `verified` → 原实例已提交，终结（同锚不再认领）；
/// - `inflight` / `possibly` → **保持阻断**，提示到终端人工核对后再重新扫描；
/// - 无记录 → `no_attempt`。
///
/// 释放只可能来自两条宿主证据：① 投递回执本身（worker 结算 CAS 成功）；
/// ② 宿主明确确证零写（`definite_unsent`）。客户端声明、GET、换卷推断一律无效。
pub async fn session_question_submit_batch_resolve(
    State(st): State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    Json(req): Json<serde_json::Value>,
) -> Response {
    let Some((_device_id, _device_name)) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    let sid = req
        .get("sessionId")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let anchor = req
        .get("questionnaireAnchor")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let attempt_id = req
        .get("attemptId")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if sid.is_empty() || anchor.is_empty() || attempt_id.is_empty() {
        return bad_request();
    }
    use crate::database::dao::question_attempt::AttemptState;
    match st.store.with(|conn| {
        crate::database::dao::question_attempt::attempt_state_by_id(
            conn,
            &sid,
            &anchor,
            &attempt_id,
        )
    }) {
        Ok(Some(state)) => {
            let wire = match state {
                AttemptState::DefiniteUnsent => "definite_unsent",
                AttemptState::Verified => "verified",
                AttemptState::Inflight => "inflight",
                AttemptState::Possibly => "possibly",
                // 原生成功终态收口：只证明同会话同原生 tool_use.id 的调用已完成，
                // 不证明网页答案送达、不等于 verified；同锚仍不可复投。
                AttemptState::NativeClosed => "native_closed",
            };
            let blocked = state.blocks_new_attempt();
            json_no_store(
                StatusCode::OK,
                serde_json::json!({
                    "status": if blocked { "blocked" } else { "settled" },
                    "attemptState": wire,
                    // 阻断时的如实提示：只能到终端核对，宿主不提供自动解锁。
                    "detail": if blocked {
                        Some("QUESTION_ATTEMPT_EVIDENCE_REQUIRED: 宿主无可靠证据证明原按键未生效；请到终端核对后再重新加载")
                    } else {
                        None
                    },
                }),
            )
        }
        Ok(None) => json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({ "status": "blocked", "error": "no_attempt" }),
        ),
        Err(error) => json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({ "status": "blocked", "error": error }),
        ),
    }
}
