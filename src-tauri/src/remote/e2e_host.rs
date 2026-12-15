//! T5 5.4 同候选回环宿主（**测试专用**，仅 Windows + `uia-e2e` 编译）。
//!
//! # 边界
//!
//! * 本模块只被 `uia_candidate_e2e` 测试进程使用；不是候选 exe，不启动真实
//!   Codex，不读 `~/.codex`，不使用真实配对库/日用数据根。
//! * 复用真实候选监听形态：`server::router()`（gate/API 结构不变）+ `/m` 静态
//!   入口 + 顶层 `static_fallback`；静态资源来自真实 `dist-mobile` 构建产物。
//! * 桌面侧只安装 `uia_test_support` 的脚本化依赖束（合成窗口树/索引/正式历史），
//!   入口仍是真实 `session_send_via_uia` → `send_via_uia` → `SqliteUiaJournal`。
//! * `/events` 在测试宿主里挂**合成源**：首帧快照与跃迁都来自进程内合成数据，
//!   不调用 `scan_bus::ensure_fresh`（真机扫描）。测试可经 `/__e2e/events/emit`
//!   触发一条合成跃迁，用来验证 `/events` 有事件、断开后轮询 `/sessions` 仍能
//!   读回原卡；该端点同样不读真实数据。
//! * `/__e2e/*` 是只在本特性下存在的测试端点，与 `/m/api/*` 完全分离，不返回
//!   PIN/Cookie/票据或真实线程 ID（线程 ID 为进程内合成 UUID）。
//!
//! # 隔离根
//!
//! 第一次写盘**之前**校验 `TUVIS_HOME` 指向的根（绝对路径、无联接、不与日用
//! 主目录/日用 `.tuvis` 重叠），不存在时按 `e2e-homes/<随机名>` 新建独立临时根；
//! 校验失败直接拒绝启动，不在任何位置落盘。
//!
//! # 场景
//!
//! * `w4`：桌面 A 初始空稿 → 本机测试入口 prepare（真实 W4 临时稿）→ 手机发 A
//!   → `uia_draft_present`、手机零写 → 本机授权清一次；
//! * `w1`：桌面 A 空稿 → 手机发 A → 0 导航 / 1 填 / 1 提交；
//! * `w2`：桌面 A 空稿 → 手机发 B → 1 导航 / 1 填 / 1 提交。
//!
//! W4 场景的测试端点（`/__e2e/w4/*` 与 `/m/__e2e/w4/*`）只在
//! `uia-w4-candidate` 特性下挂载；prepare/clear 的桌面依赖与手机 POST 共用
//! 同一份合成 provider/index/lineage。

#![cfg(all(windows, feature = "uia-e2e"))]

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::remote::codex_ipc::CodexControlHub;
use crate::remote::codex_uia_send::uia_test_support::{
    install_test_desktop_script, ScriptedCall, ScriptedHistory, ScriptedIndexSource,
    ScriptedUiaProvider, ScriptedWatcher, UiaDesktopTestScript,
};
#[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
use crate::remote::codex_uia_send::w4;
use crate::remote::content::{CodexSavedSource, MessagesPage, SessionMessage};
use crate::remote::pairing::DeviceStore;
use crate::remote::server::{CreateTaskHub, RemoteState, SseRegistry, SyntheticEventsSource};
use crate::remote::watcher::TransitionEvent;
use crate::services::codex_desktop_uia_proof::{
    ApprovedWindow, ClaimedHost, ContentFingerprint, ContentRole, ExpectedTarget, IndexRecord,
    IndexScanCompleteness, NonBlankDigest, ReadOnlyIndex,
};
use crate::session::{AgentType, ProcessForm, Session, SessionStatus};

/// 合成线程 A/B（合法 UUID 形态：仅小写十六进制与固定位置连字符）。
pub const THREAD_A: &str = "0e2e0000-0000-4000-8000-0000000000a1";
pub const THREAD_B: &str = "0e2e0000-0000-4000-8000-0000000000b2";
/// 范围外合成线程 C（P1-6 零帧负例）：只允许经 `outOfScope: true` 注入，
/// 永不进入快照；注入帧必须经过真实范围过滤后零帧。
pub const THREAD_C: &str = "0e2e0000-0000-4000-8000-0000000000c3";

/// 提交后由 message_source 追加的固定助手回复（与用户消息一起构成原卡正式历史）。
pub const ASSISTANT_REPLY: &str = "E2E assistant reply";

const PROJECT_A: &str = r"C:\tmp\tuvis-e2e-thread-a";
const PROJECT_B: &str = r"C:\tmp\tuvis-e2e-thread-b";

const SEED_A: [(&str, &str); 4] = [
    ("user", "E2E A 问一"),
    ("assistant", "E2E A 答一"),
    ("user", "E2E A 问二"),
    ("assistant", "E2E A 答二"),
];
const SEED_B: [(&str, &str); 4] = [
    ("user", "E2E B 问一"),
    ("assistant", "E2E B 答一"),
    ("user", "E2E B 问二"),
    ("assistant", "E2E B 答二"),
];

type MessageStore = Arc<Mutex<BTreeMap<String, Vec<SessionMessage>>>>;

/// 测试专用帧形态登记：marker → `"app"` / `"cli"`。
///
/// 只有 `/m/__e2e/events/emit` 会写入；`SyntheticEventsSource` 的 `uia-e2e`
/// 附加过滤器读取它来模拟生产「UIA scope 下非 App 形态零帧」的过滤语义。
/// 生产实时事件路径不读本表（合成宿主专用，进程内）。
type FrameFormRegistry = Arc<Mutex<BTreeMap<String, String>>>;

/// 过滤层观测计数：marker → 过滤层实际看到的帧数与放行数。
/// `/__e2e/state` 只读暴露，用来证明负例**真的到达**过滤层（不是 emit 早拒）。
#[derive(Debug, Clone)]
struct FrameFilterCount {
    form: String,
    observed: u64,
    forwarded: u64,
}

type FrameFilterCounters = Arc<Mutex<BTreeMap<String, FrameFilterCount>>>;

/// 构造 `uia-e2e` 附加帧判据：非 `app` 形态在 UIA scope 下零帧。
///
/// 缺省（未登记 mark）的帧一律放行，既有合成调用方语义不变。
fn e2e_frame_filter(
    forms: FrameFormRegistry,
    counters: FrameFilterCounters,
) -> impl Fn(&TransitionEvent) -> bool + Send + Sync + 'static {
    move |event| {
        let Some(marker) = event.last_message.as_deref() else {
            return true;
        };
        let form = forms
            .lock()
            .ok()
            .and_then(|map| map.get(marker).cloned())
            .unwrap_or_else(|| "app".to_string());
        let allowed = form == "app";
        if let Ok(mut counters) = counters.lock() {
            let entry = counters
                .entry(marker.to_string())
                .or_insert_with(|| FrameFilterCount {
                    form: form.clone(),
                    observed: 0,
                    forwarded: 0,
                });
            entry.observed += 1;
            if allowed {
                entry.forwarded += 1;
            }
        }
        allowed
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scenario {
    W4,
    W1,
    W2,
}

impl Scenario {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "w4" => Some(Self::W4),
            "w1" => Some(Self::W1),
            "w2" => Some(Self::W2),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::W4 => "w4",
            Self::W1 => "w1",
            Self::W2 => "w2",
        }
    }

    fn initial_thread(self) -> &'static str {
        // 三个场景都从 A 开始；W2 才需要一次定向导航到 B。
        THREAD_A
    }

    fn target_thread(self) -> &'static str {
        match self {
            Self::W4 | Self::W1 => THREAD_A,
            Self::W2 => THREAD_B,
        }
    }

    fn side_thread(self) -> &'static str {
        match self {
            Self::W2 => THREAD_A,
            Self::W4 | Self::W1 => THREAD_B,
        }
    }
}

/// 回环宿主共享上下文：只有合成身份、消息、脚本化 provider 与临时数据根。
struct E2eCtx {
    scenario: Scenario,
    root: PathBuf,
    state: Arc<RemoteState>,
    provider: Arc<ScriptedUiaProvider>,
    index: Arc<Mutex<ReadOnlyIndex>>,
    messages: MessageStore,
    /// 合成跃迁通道（`/__e2e/events/emit` 写入，`/events` 订阅）。
    transitions: tokio::sync::broadcast::Sender<TransitionEvent>,
    /// 标记 → 形态（`app`/`cli`）：`/m/__e2e/events/emit` 可选的 `form` 写入。
    /// 合成 `/events` 的 `uia-e2e` 附加过滤器据此模拟生产形态过滤。
    frame_forms: FrameFormRegistry,
    /// 过滤层观测计数（marker → observed/forwarded），`/__e2e/state` 只读暴露。
    frame_counts: FrameFilterCounters,
    /// `/m/__e2e/sessions/update` 可写会话源：thread → 最新 lastMessage。
    /// `GET /m/api/v1/sessions` 与合成快照都从同一 map 派生。
    session_last_message: Arc<Mutex<BTreeMap<String, String>>>,
}

impl E2eCtx {
    /// 记录一次 emit 的标记形态（`None`/非字符串按 `app`，与既有语义一致）。
    fn register_emit_form(&self, marker: Option<&str>, form: &str) {
        let Some(marker) = marker else {
            return;
        };
        if let Ok(mut forms) = self.frame_forms.lock() {
            forms.insert(marker.to_string(), form.to_string());
        }
    }
}

/// 启动入口（bin 调用）。成功时打印一行 `E2E_READY` 并保持运行。
pub async fn run() -> Result<(), String> {
    let scenario_raw = std::env::var("TUVIS_UIA_E2E_SCENARIO").unwrap_or_else(|_| "w1".to_string());
    let scenario = Scenario::parse(&scenario_raw)
        .ok_or_else(|| "TUVIS_UIA_E2E_SCENARIO must be one of w4|w1|w2".to_string())?;
    let port = std::env::var("TUVIS_UIA_E2E_PORT")
        .ok()
        .map(|raw| raw.trim().parse::<u16>())
        .transpose()
        .map_err(|_| "TUVIS_UIA_E2E_PORT must be a valid u16".to_string())?
        .unwrap_or(19_500);

    let root_raw = std::env::var_os("TUVIS_HOME")
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "TUVIS_HOME must point at an isolated temp root".to_string())?;
    let requested = PathBuf::from(root_raw);
    // **第一次写盘之前**校验/新建隔离根：拒绝日用主目录、日用 .tuvis 与联接路径。
    // 根不存在时按调用方给出的临时根创建（`-CheckOnly` 的合成宿主同样走这里）。
    let root = crate::candidate_guard::ensure_isolated_e2e_root(&requested, dirs::home_dir())
        .map_err(|code| format!("E2E_ROOT_REJECTED:{code}"))?;

    // 候选作用域只认进程启动时的显式环境：测试宿主自行给出，绝不继承用户日用值。
    std::env::set_var("TUVIS_HOME", &root);
    std::env::set_var("TUVIS_CODEX_UIA_SEND", "1");
    std::env::set_var("TUVIS_CODEX_UIA_THREADS", format!("{THREAD_A},{THREAD_B}"));
    crate::remote::codex_uia_scope::candidate_startup_preflight()
        .map_err(|code| format!("E2E_SCOPE_FAIL:{code}"))?;
    if !crate::remote::codex_uia_send::candidate_enabled() {
        return Err("E2E_CANDIDATE_DISABLED".into());
    }
    // 只有测试宿主显式装配的离线回放才能放行新写动作；生产默认仍
    // `uia_thread_proof_unavailable`。
    crate::remote::codex_uia_scope::set_synthetic_http_proof(true);

    let messages = seeded_messages();
    let (script, provider, index) = scripted_desktop(scenario, messages.clone());
    // W4 场景：在把脚本交给全局注入缝之前，取同一份合成索引的血缘与本机目标。
    // 回环宿主只做一次装配（每进程一轮），不安装真实 COM、不读真实 `~/.codex`。
    #[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
    let w4_backend = (scenario == Scenario::W4).then(|| {
        let lineage = script.watcher.lineage_for(&index.lock().unwrap().clone());
        (script.expected.clone(), lineage)
    });
    let _script_guard = install_test_desktop_script(script);

    let store = DeviceStore::memory();
    let session_last_message: Arc<Mutex<BTreeMap<String, String>>> =
        Arc::new(Mutex::new(BTreeMap::new()));
    let state = build_state(store, messages.clone(), session_last_message.clone());
    // W4 本机协调器：与手机 POST 共用同一 router store；桌面 provider/index/
    // lineage/expected 全部来自上面的脚本化桌面。watermark 钩子默认恒真；
    // 未安装钩子时 W4 写门 fail-closed（见 w4::formal_watermarks_current）。
    #[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
    let _w4_hooks_guard = match w4_backend {
        Some((expected, lineage)) => {
            let guard =
                w4::install_test_w4_hooks(provider.clone(), index.clone(), lineage, expected);
            w4::set_test_watermark_check(Some(Arc::new(|_, _| true)));
            w4::start_local(state.codex_control.router.store().clone())
                .map_err(|error| format!("E2E_W4_START_FAIL:{error:?}"))?;
            Some(guard)
        }
        None => None,
    };
    let transitions = tokio::sync::broadcast::channel::<TransitionEvent>(64).0;
    // `/events` 的合成源：快照由进程内合成会话生成，不读 scan_bus/真实 home。
    let frame_forms: FrameFormRegistry = Arc::new(Mutex::new(BTreeMap::new()));
    let frame_counts: FrameFilterCounters = Arc::new(Mutex::new(BTreeMap::new()));
    let snapshot_state = state.clone();
    let synthetic_events =
        SyntheticEventsSource::new(move || synthetic_snapshot(&snapshot_state), {
            let transitions = transitions.clone();
            move || transitions.subscribe()
        })
        // P1-6 负例装配：非 `app` 形态的合成帧必须流经真实范围过滤后零帧。
        .with_frame_filter(e2e_frame_filter(frame_forms.clone(), frame_counts.clone()));
    let app = crate::remote::server::e2e_candidate_router(state.clone(), Some(synthetic_events))
        .merge(e2e_routes(Arc::new(E2eCtx {
            scenario,
            root,
            state,
            provider,
            index,
            messages,
            transitions,
            frame_forms,
            frame_counts,
            session_last_message: session_last_message.clone(),
        })));

    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(|error| format!("E2E_BIND_FAIL:{port}:{error}"))?;
    let actual_port = listener
        .local_addr()
        .map_err(|error| format!("E2E_LOCAL_ADDR_FAIL:{error}"))?
        .port();
    println!(
        "E2E_READY {}",
        json!({
            "port": actual_port,
            "threadA": THREAD_A,
            "threadB": THREAD_B,
            "scenario": scenario.as_str(),
        })
    );
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .map_err(|error| format!("E2E_SERVE_FAIL:{error}"))
}

/// 合成快照帧（`event: snapshot` 的 data）：与生产同形（`sessions` +
/// `totalCount` + `waitingCount` + `version`），数据只来自进程内合成会话源。
fn synthetic_snapshot(state: &Arc<RemoteState>) -> Value {
    let resp = (state.session_source)();
    let mut value = serde_json::to_value(resp)
        .unwrap_or_else(|_| json!({"sessions": [], "totalCount": 0, "waitingCount": 0}));
    if let Some(obj) = value.as_object_mut() {
        obj.insert("version".into(), json!(1));
    }
    value
}

// ============================================================
// 测试端点（仅 uia-e2e；与 /m/api 分离，不返回凭据）
// ============================================================

fn e2e_routes(ctx: Arc<E2eCtx>) -> Router {
    let router = Router::new()
        .route("/__e2e/approve", get(e2e_approve))
        .route("/__e2e/state", get(e2e_state))
        // 合成跃迁注入（测试宿主专用）：写一条 `TransitionEvent` 进广播通道，
        // `/events` 订阅者随后能收到 `event: transition` 帧。不触任何真实扫描。
        .route("/__e2e/events/emit", post(e2e_events_emit))
        // P1-6：测试专用 REST 更新——只改进程内合成会话源的 A 卡
        // `lastMessage`，让下一次真实 `GET /m/api/v1/sessions` 反映更新。
        // 不伪造 `/sessions`、不替换 fetch/EventSource；仅合成数据源。
        .route("/__e2e/sessions/update", post(e2e_sessions_update))
        // 设备 cookie 的生产属性是 `Path=/m`（`device_cookie_with_name`）：浏览器
        // 只在 /m 子树回传它。为让「同浏览器批准」成立，同一处理器同时挂在
        // /m/__e2e/* 下；根路径保留给显式带 Cookie 头的直接调用。
        .route("/m/__e2e/approve", get(e2e_approve))
        .route("/m/__e2e/state", get(e2e_state))
        .route("/m/__e2e/events/emit", post(e2e_events_emit))
        .route("/m/__e2e/sessions/update", post(e2e_sessions_update));
    // W4 本机验收入口（测试专用）：与 /m/api 完全分离，不返回凭据/PIN/Cookie。
    // 只在候选特性下挂载；prepare/clear 只是转发到 W4 协调器，不直接操作桌面。
    #[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
    let router = router
        .route("/__e2e/w4/prepare", post(e2e_w4_prepare))
        .route("/__e2e/w4/status", get(e2e_w4_status))
        .route("/__e2e/w4/clear", post(e2e_w4_clear))
        .route("/__e2e/w4/watermark", post(e2e_w4_watermark))
        // 模拟用户在本机桌面手动清空/改写编辑区（不记底层调用），用于验证
        // “prepare 后桌面稿消失/被改 → 手机 POST 必须零副作用拒绝”。
        .route("/__e2e/desktop/draft", post(e2e_desktop_draft))
        .route("/m/__e2e/w4/prepare", post(e2e_w4_prepare))
        .route("/m/__e2e/w4/status", get(e2e_w4_status))
        .route("/m/__e2e/w4/clear", post(e2e_w4_clear))
        .route("/m/__e2e/w4/watermark", post(e2e_w4_watermark))
        .route("/m/__e2e/desktop/draft", post(e2e_desktop_draft));
    router.with_state(ctx)
}

/// W4 本机 prepare：body `{ actionId, text }`；正文按精确字节交给协调器做摘要，
/// 端点只回 outcome，不回显正文、票据或设备标识。
#[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
async fn e2e_w4_prepare(Json(body): Json<Value>) -> Response {
    let Some(action_id) = body
        .get("actionId")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(text) = body
        .get("text")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let outcome = w4::prepare_action_local(action_id, text).await;
    Json(json!({ "outcome": format!("{outcome:?}") })).into_response()
}

/// W4 只读状态（inactive/awaitingPost/processing/authorized/expired）。
#[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
async fn e2e_w4_status() -> Json<Value> {
    Json(w4::status_local())
}

/// W4 本机授权清一次：只对已走完「手机 POST 持久拒绝」的本轮生效。
#[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
async fn e2e_w4_clear() -> Response {
    let outcome = w4::clear_local().await;
    Json(json!({ "outcome": format!("{outcome:?}") })).into_response()
}

/// 安装/替换 W4 水位钩子：`{ ok: bool }`。host 启动默认装恒真钩子；测试可在
/// 最终扫描后把它改为拒绝，验证写门 fail-closed。
#[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
async fn e2e_w4_watermark(Json(body): Json<Value>) -> Response {
    let Some(ok) = body.get("ok").and_then(Value::as_bool) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    w4::set_test_watermark_check(Some(Arc::new(move |_, _| ok)));
    StatusCode::NO_CONTENT.into_response()
}

/// 合成桌面稿操作：`{ "draft": null }` = 用户手动清空；`{ "draft": "..." }` =
/// 用户手动改写。不记录任何 provider 调用（不是 Tuvis 的 Fill/Clear）。
#[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
async fn e2e_desktop_draft(State(ctx): State<Arc<E2eCtx>>, Json(body): Json<Value>) -> Response {
    let Some(draft) = body.get("draft") else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match draft {
        Value::Null => ctx.provider.set_draft_for_test(None),
        Value::String(text) => ctx.provider.set_draft_for_test(Some(text)),
        _ => return StatusCode::BAD_REQUEST.into_response(),
    }
    StatusCode::NO_CONTENT.into_response()
}

/// 合成跃迁注入：只接受本进程内的批准线程 A/B（合成 UUID）。
///
/// P1-6 负例扩展（均为可选字段，缺省保持既有语义）：
/// * `form: "cli"`——同 A 键、错形态帧：必须**真正进入**广播并流经合成
///   `/events` 的 `uia-e2e` 附加过滤器，返回 `{"accepted":true,"delivered":n}`，
///   由过滤器零帧（生产 UIA scope 下非 App 形态不转发）；
/// * `outOfScope: true`——允许线程 C：同样进入广播，由范围过滤零帧。
///
/// 两者都**不**用 400 早拒冒充"过滤层拒绝"：`accepted` 只在帧真的
/// `broadcast::Sender::send` 成功（存在订户）时返回。
///
/// 交付语义：`delivered` 是 `broadcast::Sender::send` 的实际接收者数——
/// 有订阅者（SSE 连接在场）才回 200 `{"delivered":n}`；无订阅者/通道关闭回
/// 409 `{"error":"no_subscribers"}`。**不用 204 冒充成功**：204 无法证明
/// 事件曾被任何连接收到。
async fn e2e_events_emit(State(ctx): State<Arc<E2eCtx>>, Json(body): Json<Value>) -> Response {
    let Some(object) = body.as_object() else {
        return e2e_emit_bad_request("invalid_body");
    };
    let Some(thread) = object.get("thread").and_then(Value::as_str) else {
        return e2e_emit_bad_request("invalid_thread");
    };
    // 范围外负例必须显式声明 `outOfScope: true`；其余仍只接受 A/B。
    let out_of_scope = match object.get("outOfScope") {
        None => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return e2e_emit_bad_request("invalid_out_of_scope"),
    };
    if out_of_scope {
        if thread != THREAD_C {
            return e2e_emit_bad_request("invalid_thread");
        }
    } else if thread != THREAD_A && thread != THREAD_B {
        return e2e_emit_bad_request("invalid_thread");
    }
    let from = match object.get("from") {
        None => "idle",
        Some(Value::String(value)) => value.as_str(),
        Some(_) => return e2e_emit_bad_request("invalid_from"),
    };
    let to = match object.get("to") {
        None => "processing",
        Some(Value::String(value)) => value.as_str(),
        Some(_) => return e2e_emit_bad_request("invalid_to"),
    };
    // 可选形态：只接受 `app`/`cli`（生产两态）；缺省按 `app`。
    let form = match object.get("form") {
        None => "app",
        Some(Value::String(value)) if value.as_str() == "app" || value.as_str() == "cli" => {
            value.as_str()
        }
        Some(_) => return e2e_emit_bad_request("invalid_form"),
    };
    let last_message = body
        .get("lastMessage")
        .and_then(|value| value.as_str())
        .map(str::to_string);
    // 形态先登记再发送：合成 `/events` 的过滤器按标记查表，缺省 `app`。
    ctx.register_emit_form(last_message.as_deref(), form);
    let event = TransitionEvent {
        session_id: thread.to_string(),
        agent_type: "codex".to_string(),
        from: from.to_string(),
        to: to.to_string(),
        project_name: "E2E Thread".to_string(),
        last_message,
        flap_from_subagent_activity: false,
        dsh_instance_id: None,
        ts: chrono::Utc::now().timestamp_millis(),
    };
    match ctx.transitions.send(event) {
        Ok(delivered) => (
            StatusCode::OK,
            Json(json!({ "accepted": true, "delivered": delivered })),
        )
            .into_response(),
        Err(_) => (
            StatusCode::CONFLICT,
            Json(json!({ "error": "no_subscribers" })),
        )
            .into_response(),
    }
}

fn e2e_emit_bad_request(error: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": error }))).into_response()
}

/// P1-6 测试专用 REST 更新：`{ "thread": "<A>", "lastMessage": "<marker>" }`。
///
/// 只改进程内合成会话源（`session_last_message`），`GET /m/api/v1/sessions`
/// 与合成快照随后都返回该 marker；不触真实扫描、不伪造 `/sessions`。
/// 返回 `{"ok": true}`；未知线程/空 marker = 400（Playwright 将 404/非 ok
/// 视作 `REST_UPDATE_ENDPOINT_MISSING` 硬失败）。
async fn e2e_sessions_update(State(ctx): State<Arc<E2eCtx>>, Json(body): Json<Value>) -> Response {
    let Some(thread) = body
        .get("thread")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    else {
        return e2e_emit_bad_request("invalid_thread");
    };
    // 只允许本宿主的合成 A/B 卡；C 不在快照里，改它没有意义。
    if thread != THREAD_A && thread != THREAD_B {
        return e2e_emit_bad_request("invalid_thread");
    }
    let Some(last_message) = body
        .get("lastMessage")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    else {
        return e2e_emit_bad_request("invalid_last_message");
    };
    match ctx.session_last_message.lock() {
        Ok(mut map) => {
            map.insert(thread.to_string(), last_message.to_string());
        }
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": "session_source_unavailable" })),
            )
                .into_response();
        }
    }
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

/// 读取当前设备 cookie 并写「桌面本机批准」标记。浏览器必须与 PIN 同会话调用，
/// 这样批准的就是它自己（测试宿主只写临时根）。
async fn e2e_approve(State(ctx): State<Arc<E2eCtx>>, headers: HeaderMap) -> Response {
    let Some(device) = crate::remote::gate::extract_device(&headers) else {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "approved": false, "error": "no_device_cookie" })),
        )
            .into_response();
    };
    let path = ctx.root.join(".tuvis").join("codex-uia-approved-device");
    // 测试宿主不装配生产数据库，`.tuvis` 目录可能尚未由其它路径创建。
    if let Some(parent) = path.parent() {
        if let Err(error) = std::fs::create_dir_all(parent) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "approved": false, "error": format!("mkdir_failed:{error}") })),
            )
                .into_response();
        }
    }
    if let Err(error) = std::fs::write(&path, device.as_bytes()) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "approved": false, "error": format!("write_failed:{error}") })),
        )
            .into_response();
    }
    let approved =
        crate::remote::codex_uia_scope::approved_device().as_deref() == Some(device.as_str());
    let status = if approved {
        StatusCode::OK
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    // 不回显设备 id（凭据）；只回批准结果。
    (status, Json(json!({ "approved": approved }))).into_response()
}

/// 只读状态：底层调用计数、动作账本、A/B 正式消息摘要、当前桌面线程/稿。
async fn e2e_state(State(ctx): State<Arc<E2eCtx>>) -> Json<Value> {
    let index = ctx.index.lock().unwrap().clone();
    let formal_count = |thread: &str| {
        index
            .records
            .iter()
            .find(|record| record.thread_id == thread)
            .map(|record| record.formal_messages.len())
            .unwrap_or(0)
    };
    let threads = {
        let messages = ctx.messages.lock().unwrap();
        let summarize = |thread: &str| {
            let list = messages.get(thread).cloned().unwrap_or_default();
            json!({
                "id": thread,
                "messageCount": list.len(),
                "formalFingerprintCount": formal_count(thread),
                "messages": list.iter().map(|message| json!({
                    "seq": message.seq,
                    "role": message.role,
                    "kind": message.kind,
                    "content": message.content,
                })).collect::<Vec<_>>(),
            })
        };
        json!({
            "A": summarize(THREAD_A),
            "B": summarize(THREAD_B),
        })
    };
    let mut view = json!({
        "scenario": ctx.scenario.as_str(),
        "calls": {
            "foregroundChecks": ctx.provider.count(ScriptedCall::ForegroundCheck),
            "bringForeground": ctx.provider.count(ScriptedCall::BringForeground),
            "navigate": ctx.provider.count(ScriptedCall::Navigate),
            "dispatch": ctx.provider.count(ScriptedCall::Dispatch),
            "fill": ctx.provider.count(ScriptedCall::Fill),
            "submit": ctx.provider.count(ScriptedCall::Submit),
            "invoke": ctx.provider.count(ScriptedCall::Invoke),
            "clear": ctx.provider.count(ScriptedCall::Clear),
            "sample": ctx.provider.count(ScriptedCall::Sample),
            "sampleExpecting": ctx.provider.count(ScriptedCall::SampleExpecting),
        },
        "actions": action_ledger(&ctx.state),
        "threads": threads,
        "desktop": {
            "thread": ctx.provider.current_thread(),
            "draft": ctx.provider.draft(),
        },
    });
    // W4 本机协调器状态（只读；不含凭据/票据）。非 W4 场景 = inactive。
    #[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
    {
        view["w4"] = w4::status_local();
    }
    // P1-6：过滤层观测（marker → 形态/observed/forwarded）。只看计数与形态，
    // 不含线程 ID；用于证明负例**真的到达**合成过滤层而不是 emit 早拒。
    if let Ok(counters) = ctx.frame_counts.lock() {
        let object: serde_json::Map<String, Value> = counters
            .iter()
            .map(|(marker, count)| {
                (
                    marker.clone(),
                    json!({
                        "form": count.form,
                        "observed": count.observed,
                        "forwarded": count.forwarded,
                    }),
                )
            })
            .collect();
        view["frameFilter"] = Value::Object(object);
    }
    Json(view)
}

fn action_ledger(state: &RemoteState) -> Vec<Value> {
    state.store.with(|conn| {
        let mut out = Vec::new();
        let Ok(mut statement) = conn.prepare(
            "SELECT a.action_id, a.state, a.receipt_json, p.phase \
             FROM codex_actions a \
             LEFT JOIN codex_uia_action_phase p ON p.action_id = a.action_id \
             WHERE a.route = 'desktop_uia' ORDER BY a.seq DESC LIMIT 10",
        ) else {
            return out;
        };
        let Ok(rows) = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        }) else {
            return out;
        };
        for (id, action_state, receipt_json, phase) in rows.flatten() {
            let receipt: Option<Value> =
                receipt_json.and_then(|raw| serde_json::from_str(&raw).ok());
            out.push(json!({
                "id": id,
                "state": action_state,
                "delivery": receipt.as_ref().and_then(|value| value.get("delivery")).cloned(),
                "reasonCode": receipt.as_ref().and_then(|value| value.get("reasonCode")).cloned(),
                "route": receipt.as_ref().and_then(|value| value.get("route")).cloned(),
                "phase": phase,
            }));
        }
        out
    })
}

// ============================================================
// 合成桌面与消息源
// ============================================================

fn message(seq: i64, role: &str, content: &str) -> SessionMessage {
    SessionMessage {
        seq,
        role: role.to_string(),
        kind: role.to_string(),
        content: content.to_string(),
        ts: Some(chrono::Utc::now().timestamp_millis()),
        tool_name: None,
        tool_args: None,
        collapsed: false,
        media: Vec::new(),
        blocks: Vec::new(),
    }
}

fn seeded_messages() -> MessageStore {
    let mut store = BTreeMap::new();
    store.insert(
        THREAD_A.to_string(),
        SEED_A
            .iter()
            .enumerate()
            .map(|(index, (role, content))| message(index as i64, role, content))
            .collect(),
    );
    store.insert(
        THREAD_B.to_string(),
        SEED_B
            .iter()
            .enumerate()
            .map(|(index, (role, content))| message(index as i64, role, content))
            .collect(),
    );
    Arc::new(Mutex::new(store))
}

/// 提交成功后的正式追加：精确用户消息 + 固定助手回复。由 provider 的 Submit
/// 停点触发（此时稿件仍在编辑区、随后必然被真实 `submit_once` 消耗）。
fn append_submitted(messages: &MessageStore, thread: &str, text: &str) {
    let mut store = messages.lock().unwrap();
    let list = store.entry(thread.to_string()).or_default();
    let next = list.len() as i64;
    list.push(message(next, "user", text));
    list.push(message(next + 1, "assistant", ASSISTANT_REPLY));
}

fn digest(text: &str) -> NonBlankDigest {
    NonBlankDigest::of_text(text).expect("E2E 夹具正文非空白")
}

fn fingerprint(role: ContentRole, text: &str) -> ContentFingerprint {
    ContentFingerprint::of_message(role, text).expect("E2E 夹具消息非空白")
}

fn index_fixture() -> ReadOnlyIndex {
    use ContentRole::{Assistant, User};
    let record = |thread: &str, cwd: &str, title: &str, lines: [&str; 4]| IndexRecord {
        thread_id: thread.into(),
        title_hash: digest(title),
        cwd: cwd.into(),
        archived: false,
        rollout_complete: true,
        rollout_read_state:
            crate::services::codex_desktop_uia_proof::RolloutReadState::OpenedComplete,
        session_meta_id: Some(thread.into()),
        formal_messages: vec![
            fingerprint(User, lines[0]),
            fingerprint(Assistant, lines[1]),
            fingerprint(User, lines[2]),
            fingerprint(Assistant, lines[3]),
        ],
    };
    ReadOnlyIndex {
        records: vec![
            record(
                THREAD_A,
                PROJECT_A,
                "E2E 线程 A",
                ["E2E A 问一", "E2E A 答一", "E2E A 问二", "E2E A 答二"],
            ),
            record(
                THREAD_B,
                PROJECT_B,
                "E2E 线程 B",
                ["E2E B 问一", "E2E B 答一", "E2E B 问二", "E2E B 答二"],
            ),
        ],
        completeness: IndexScanCompleteness {
            traversal_complete: true,
            query_failed: false,
            prefiltered: false,
        },
        unreadable_same_title: 0,
        same_title_count_reliable: true,
        competitor_scope:
            crate::services::codex_desktop_uia_proof::CompetitorReadScope::AllOpenedComplete,
    }
}

fn expected_for(index: &ReadOnlyIndex, thread: &str) -> ExpectedTarget {
    let record = index
        .records
        .iter()
        .find(|record| record.thread_id == thread)
        .expect("E2E 线程必须在合成索引中");
    let label = std::path::Path::new(&record.cwd)
        .file_name()
        .and_then(|name| name.to_str())
        .expect("E2E cwd 可命名");
    ExpectedTarget {
        thread_id: record.thread_id.clone(),
        workspace_key: record.cwd.clone(),
        title_hash: record.title_hash,
        project_label_hash: digest(label),
    }
}

fn approved_window() -> ApprovedWindow {
    ApprovedWindow {
        host: ClaimedHost {
            pid: 42_424,
            launch_generation: 1_764_337_655,
            login_session: 7,
        },
        window_generation: 7,
    }
}

fn history_fixture() -> ScriptedHistory {
    use sha2::Digest;
    let user_digest = |text: &str| -> [u8; 32] { sha2::Sha256::digest(text.as_bytes()).into() };
    let mut users = BTreeMap::new();
    users.insert(
        THREAD_A.to_string(),
        vec![
            Some(user_digest("E2E A 问一")),
            Some(user_digest("E2E A 问二")),
        ],
    );
    users.insert(
        THREAD_B.to_string(),
        vec![
            Some(user_digest("E2E B 问一")),
            Some(user_digest("E2E B 问二")),
        ],
    );
    let mut identities = BTreeMap::new();
    identities.insert(THREAD_A.to_string(), (7u32, 101u64));
    identities.insert(THREAD_B.to_string(), (7u32, 102u64));
    ScriptedHistory { users, identities }
}

/// 构造与 T4 贯穿测试同形的合成桌面依赖；provider 计数与索引/历史由本函数返回，
/// 状态端点只读它们（不预填成功报告）。
fn scripted_desktop(
    scenario: Scenario,
    messages: MessageStore,
) -> (
    UiaDesktopTestScript,
    Arc<ScriptedUiaProvider>,
    Arc<Mutex<ReadOnlyIndex>>,
) {
    let index = Arc::new(Mutex::new(index_fixture()));
    let watcher = ScriptedWatcher::new(history_fixture());
    let approved = approved_window();
    let provider = Arc::new(ScriptedUiaProvider::new(
        approved.clone(),
        index.clone(),
        watcher.clone(),
        scenario.initial_thread(),
    ));
    let expected = expected_for(&index.lock().unwrap(), scenario.target_thread());

    // Submit 停点代表真实 Invoke 已进入最终写边界；稿件此刻仍在编辑区。
    // 用 Weak 避免 provider ↔ hook 的强引用环（进程级宿主，即便泄漏也无碍，
    // 但按测试纪律保持无环）。
    let weak_provider = Arc::downgrade(&provider);
    let messages_for_hook = messages;
    let target = scenario.target_thread().to_string();
    provider.set_hook(move |call| {
        if call != ScriptedCall::Submit {
            return;
        }
        let Some(provider) = weak_provider.upgrade() else {
            return;
        };
        let Some(text) = provider.draft() else {
            return;
        };
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let already = messages_for_hook
            .lock()
            .map(|store| {
                store
                    .get(&target)
                    .is_some_and(|list| list.iter().any(|message| message.content == text))
            })
            .unwrap_or(false);
        if !already {
            append_submitted(&messages_for_hook, &target, text);
        }
    });

    let script = UiaDesktopTestScript {
        provider: provider.clone(),
        index: Arc::new(ScriptedIndexSource {
            index: index.clone(),
            watcher: watcher.clone(),
        }),
        watcher,
        approved,
        expected,
        deep_link: Some(format!("codex://threads/{}", scenario.target_thread())),
        side_line_thread: Some(scenario.side_thread().to_string()),
        external_idle: crate::remote::codex_uia_send::ExternalIdleEvidence {
            no_running_turn: Some(false),
            no_armed_barrier: Some(false),
        },
    };
    (script, provider, index)
}

// ============================================================
// RemoteState 装配（与生产同形；所有外部数据源为合成/空桩）
// ============================================================

fn synthetic_session(thread: &str, project_name: &str, project_path: &str, title: &str) -> Session {
    Session {
        id: thread.into(),
        agent_type: AgentType::Codex,
        project_name: project_name.into(),
        project_path: project_path.into(),
        title: Some(title.into()),
        git_branch: None,
        github_url: None,
        status: SessionStatus::Idle,
        last_message: Some(format!("{title} 的最后一条正式消息")),
        last_message_role: Some("assistant".into()),
        last_message_subagent_report: false,
        flap_from_subagent_activity: false,
        last_activity_at: "2026-12-03T00:00:00Z".into(),
        pid: 1,
        cpu_usage: 0.0,
        active_subagent_count: 0,
        form: ProcessForm::App,
        jump_supported: false,
        unread: false,
        unread_turned_green_at_ms: None,
        dsh_instance_id: None,
        dsh_subagent: None,
    }
}

#[cfg(test)]
pub(crate) fn synthetic_test_state() -> Arc<RemoteState> {
    build_state(
        DeviceStore::memory(),
        seeded_messages(),
        Arc::new(Mutex::new(BTreeMap::new())),
    )
}

/// 装配与生产同形的 `RemoteState`。
///
/// `session_last_message` 是测试专用可写会话源：`/m/__e2e/sessions/update`
/// 写入后，`session_source`/`fresh_session_source`/合成快照都按它现算
/// `lastMessage`（其余字段仍为固定合成值）。空表 = 既有种子文案。
fn build_state(
    store: DeviceStore,
    messages: MessageStore,
    session_last_message: Arc<Mutex<BTreeMap<String, String>>>,
) -> Arc<RemoteState> {
    let sessions = vec![
        synthetic_session(THREAD_A, "E2E Thread A", PROJECT_A, "E2E 线程 A"),
        synthetic_session(THREAD_B, "E2E Thread B", PROJECT_B, "E2E 线程 B"),
    ];
    // 会话源：每次调用都按当前 `session_last_message` 覆盖 A/B 的 lastMessage。
    let current_sessions = {
        let sessions = sessions.clone();
        let session_last_message = session_last_message.clone();
        move || {
            let mut sessions = sessions.clone();
            if let Ok(updates) = session_last_message.lock() {
                for session in sessions.iter_mut() {
                    if let Some(last) = updates.get(&session.id) {
                        session.last_message = Some(last.clone());
                    }
                }
            }
            sessions
        }
    };
    let session_source = {
        let current_sessions = current_sessions.clone();
        move || {
            let sessions = current_sessions();
            crate::session::SessionsResponse {
                total_count: sessions.len(),
                waiting_count: 0,
                sessions,
            }
        }
    };
    let fresh_session_source = {
        let current_sessions = current_sessions.clone();
        move || {
            let sessions = current_sessions();
            crate::session::SessionsResponse {
                total_count: sessions.len(),
                waiting_count: 0,
                sessions,
            }
        }
    };
    let message_source = {
        let messages = messages.clone();
        move |agent: &str, sid: &str, limit: usize| -> Result<MessagesPage, String> {
            if agent != "codex" {
                return Err("e2e: unsupported agent".into());
            }
            let store = messages
                .lock()
                .map_err(|_| "e2e: message store poisoned".to_string())?;
            let list = store
                .get(sid)
                .ok_or_else(|| "e2e: unknown thread".to_string())?;
            let start = list.len().saturating_sub(limit.max(1));
            Ok(MessagesPage {
                messages: list[start..].to_vec(),
                truncated: start > 0,
                cwd: Some(PROJECT_A.into()),
                older_before: None,
                dsh_model_summary: None,
                codex_saved_source: Some(CodexSavedSource::Rollout),
            })
        }
    };
    Arc::new(RemoteState {
        ui_config_source: Box::new(|| None),
        subagent_source: std::collections::HashMap::new(),
        subagent_message_source: std::collections::HashMap::new(),
        capability_table: crate::inject::capability::new_table(),
        session_source: Box::new(session_source),
        fresh_session_source: Box::new(fresh_session_source),
        store: store.clone(),
        injector: Arc::new(crate::inject::engine::RealInjector),
        resume_spawner: Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
        create_hub: Arc::new(CreateTaskHub::stub()),
        archive_source: Box::new(Vec::new),
        archive_delete: Arc::new(|_: Option<&str>| 0usize),
        confirm_probe: Arc::new(|_, _, _| true),
        dialog_probe: Arc::new(|_, _| None),
        screen_probe: Arc::new(|_, _| None),
        host_source: Box::new(|| {
            json!({
                "host": {
                    "name": "uia-e2e-host",
                    "platform": "windows",
                    "version": "0.0.0-e2e",
                    "bootId": "uia-e2e-boot",
                },
                "enabledTools": ["codex"],
                "installedTools": ["codex"],
            })
        }),
        message_source: Box::new(message_source),
        path_source: Box::new(|_, _, _| (Vec::new(), false)),
        watcher_tx: tokio::sync::broadcast::channel(64).0,
        board_hidden_ids: Box::new(Vec::new),
        board_hidden_hide: Arc::new(|_| 0usize),
        board_hidden_unhide: Arc::new(|_| 0usize),
        unread_mark_read: Arc::new(|_, _, _| ()),
        session_close: Arc::new(|_| Ok(())),
        sse_registry: Arc::new(SseRegistry::default()),
        max_devices_source: Box::new(|| 3),
        pin_limiter: Mutex::new(crate::remote::pin::PinRateLimiter::new()),
        global_pin_limiter: Mutex::new(crate::remote::pin::PinRateLimiter::global()),
        pin_source: Box::new(|| Some("1234".to_string())),
        now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
        via_hosts_source: Box::new(|| None),
        rate_bucket_channels_source: Box::new(Vec::new),
        home_source: Box::new(|| None),
        pairing_counter: Box::new(Vec::new),
        codex_control: Arc::new(CodexControlHub::disabled_with_store(store.clone())),
        dsh_control: crate::services::dsh_control::disabled_arc(),
        dsh_auto_adapt_source: Arc::new(|| false),
        desktop_language: Default::default(),
        opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(store)),
        dsh_console_mount: None,
        dsh_console_upstream_source: None,
    })
}

// ============================================================
// 合成 /events + emit 交付语义回归（任务 6.1）
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{header, Request};
    use http_body_util::BodyExt;
    use std::time::Duration;
    use tower::ServiceExt;

    /// 激活 Windows UIA 候选作用域（A/B 即本宿主的合成线程）。与
    /// `codex_uia_send` 测试共用进程级环境锁，Drop 时先还原环境再释放锁。
    /// gate 的候选分支还要求隔离数据根与已批准设备文件，这里一并准备。
    struct ScopeEnv {
        _lock: std::sync::MutexGuard<'static, ()>,
        root: tempfile::TempDir,
        previous: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl ScopeEnv {
        fn active(device: &str) -> Self {
            let lock = crate::remote::codex_uia_send::tests::CANDIDATE_ENV_LOCK
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let root = tempfile::tempdir().expect("创建隔离数据根");
            let tuvis = root.path().join(".tuvis");
            std::fs::create_dir(&tuvis).expect("创建候选数据目录");
            std::fs::write(tuvis.join("codex-uia-approved-device"), device)
                .expect("写本机批准设备");
            let keys = [
                "TUVIS_HOME",
                "TUVIS_CODEX_UIA_SEND",
                "TUVIS_CODEX_UIA_THREADS",
            ];
            let previous: Vec<(&'static str, Option<std::ffi::OsString>)> = keys
                .iter()
                .map(|key| (*key, std::env::var_os(key)))
                .collect();
            std::env::set_var("TUVIS_HOME", root.path());
            std::env::set_var("TUVIS_CODEX_UIA_SEND", "1");
            std::env::set_var("TUVIS_CODEX_UIA_THREADS", format!("{THREAD_A},{THREAD_B}"));
            Self {
                _lock: lock,
                root,
                previous,
            }
        }
    }

    impl Drop for ScopeEnv {
        fn drop(&mut self) {
            for (key, previous) in &self.previous {
                match previous {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
            let _ = &self.root;
        }
    }

    fn request(
        method: &str,
        uri: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> Request<Body> {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(cookie) = cookie {
            builder = builder.header(header::COOKIE, cookie);
        }
        let body = match body {
            Some(value) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(serde_json::to_vec(&value).expect("测试 JSON 可序列化"))
            }
            None => Body::empty(),
        };
        builder.body(body).unwrap()
    }

    async fn body_text(response: Response) -> String {
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("读取响应体失败")
            .to_bytes();
        String::from_utf8(bytes.to_vec()).expect("响应体应为 UTF-8")
    }

    async fn next_sse_frame(body: &mut Body) -> String {
        let frame = body
            .frame()
            .await
            .expect("SSE 流在断言帧之前结束")
            .expect("SSE 帧读取失败");
        let bytes = frame
            .into_data()
            .unwrap_or_else(|_| panic!("SSE 应产生数据帧（非 trailers）"));
        String::from_utf8(bytes.to_vec()).expect("SSE 帧应为 UTF-8")
    }

    /// 与 `run()` 同形装配：真实候选 router + 合成 `/events` 源 + 测试端点
    /// （仅本测试使用的 memory 设备库与临时数据根）。
    ///
    /// 返回的辅助结构供 P1-6 负例测试读取过滤层观测计数与合成会话源句柄。
    struct E2eTestApp {
        app: Router,
        transitions: tokio::sync::broadcast::Sender<TransitionEvent>,
        frame_counts: FrameFilterCounters,
    }

    fn e2e_app(scope: &ScopeEnv) -> E2eTestApp {
        let messages = seeded_messages();
        let (_script, provider, index) = scripted_desktop(Scenario::W1, messages.clone());
        let store = DeviceStore::memory();
        let now = chrono::Utc::now().timestamp_millis();
        store.with(|conn| {
            crate::remote::pairing::persist_device(
                conn,
                &crate::remote::pairing::NewDevice {
                    id: "ev".into(),
                    name: "测试设备".into(),
                    ua: "ua-ev".into(),
                    origin_ip: "ip-ev".into(),
                    via: String::new(),
                    paired_at: now,
                },
            )
            .expect("持久化测试设备");
        });
        let session_last_message = Arc::new(Mutex::new(BTreeMap::new()));
        let state = build_state(store, messages.clone(), session_last_message.clone());
        let (transitions, _) = tokio::sync::broadcast::channel::<TransitionEvent>(64);
        let frame_forms: FrameFormRegistry = Arc::new(Mutex::new(BTreeMap::new()));
        let frame_counts: FrameFilterCounters = Arc::new(Mutex::new(BTreeMap::new()));
        let snapshot_state = state.clone();
        let source = SyntheticEventsSource::new(move || synthetic_snapshot(&snapshot_state), {
            let transitions = transitions.clone();
            move || transitions.subscribe()
        })
        .with_frame_filter(e2e_frame_filter(frame_forms.clone(), frame_counts.clone()));
        let ctx = E2eCtx {
            scenario: Scenario::W1,
            root: scope.root.path().to_path_buf(),
            state: state.clone(),
            provider,
            index,
            messages,
            transitions: transitions.clone(),
            frame_forms,
            frame_counts: frame_counts.clone(),
            session_last_message,
        };
        let app = crate::remote::server::e2e_candidate_router(state, Some(source))
            .merge(e2e_routes(Arc::new(ctx)));
        E2eTestApp {
            app,
            transitions,
            frame_counts,
        }
    }

    fn transition_event(thread: &str, to: &str, ts: i64) -> TransitionEvent {
        TransitionEvent {
            session_id: thread.into(),
            agent_type: "codex".into(),
            from: "idle".into(),
            to: to.into(),
            project_name: "E2E Thread".into(),
            last_message: None,
            flap_from_subagent_activity: false,
            dsh_instance_id: None,
            ts,
        }
    }

    /// Active UIA scope 下的完整交付链：无订阅者 emit = 409（不是 204）；
    /// 错误形态 = 400；连上 `/events` 后先收到 snapshot，再经 HTTP emit 收到
    /// 同卡 transition（200 + delivered>=1）；范围外线程零帧。
    #[tokio::test]
    async fn synthetic_events_emit_http_snapshot_transition_and_conflict() {
        let scope = ScopeEnv::active("ev");
        let harness = e2e_app(&scope);
        let app = harness.app;
        let transitions = harness.transitions;

        // ① 无订阅者：必须 409 no_subscribers；204 不能当交付。
        let r = app
            .clone()
            .oneshot(request(
                "POST",
                "/m/__e2e/events/emit",
                None,
                Some(json!({
                    "thread": THREAD_A,
                    "from": "idle",
                    "to": "processing",
                })),
            ))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            StatusCode::CONFLICT,
            "无订阅者必须回 409，不得用 204 冒充交付"
        );
        let body = body_text(r).await;
        assert!(body.contains("no_subscribers"), "{body}");

        // ② 错误形态一律 400：thread 非 A/B、缺失 thread、from/to 非字符串、
        //    body 非对象。
        for bad in [
            json!({ "thread": "0e2e0000-0000-4000-8000-0000000000c3" }),
            json!({}),
            json!({ "thread": THREAD_A, "from": 7 }),
            json!({ "thread": THREAD_A, "to": ["processing"] }),
            json!([]),
        ] {
            let r = app
                .clone()
                .oneshot(request(
                    "POST",
                    "/m/__e2e/events/emit",
                    None,
                    Some(bad.clone()),
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::BAD_REQUEST, "错误形态 body={bad}");
        }

        // ③ 连上 /events：首帧 snapshot（Active scope 下 gate 认候选 cookie）。
        let r = app
            .clone()
            .oneshot(request(
                "GET",
                "/m/api/v1/events",
                Some("mam_uia_candidate_device=ev"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let mut sse = r.into_body();
        let snapshot = next_sse_frame(&mut sse).await;
        assert!(
            snapshot.starts_with("event: snapshot\n"),
            "首帧必须是快照: {snapshot:?}"
        );

        // ④ HTTP emit：有订阅者 → 200 + delivered>=1，随后收到 transition 帧。
        let r = app
            .clone()
            .oneshot(request(
                "POST",
                "/m/__e2e/events/emit",
                None,
                Some(json!({
                    "thread": THREAD_A,
                    "from": "idle",
                    "to": "processing",
                    "lastMessage": "E2E emit",
                })),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK, "有订阅者时应 200");
        let delivered = body_text(r).await;
        let delivered_value: Value = serde_json::from_str(&delivered).expect("交付回执 JSON");
        assert!(
            delivered_value
                .get("delivered")
                .and_then(Value::as_u64)
                .is_some_and(|n| n >= 1),
            "delivered 必须 >= 1: {delivered}"
        );
        let frame = tokio::time::timeout(Duration::from_secs(5), next_sse_frame(&mut sse))
            .await
            .expect("HTTP emit 后的 transition 未在时限内到达");
        assert!(
            frame.starts_with("event: transition\n"),
            "emit 后必须收到 transition: {frame:?}"
        );
        assert!(
            frame.contains(&format!("\"sessionId\":\"{THREAD_A}\""))
                && frame.contains("\"agentType\":\"codex\"")
                && frame.contains("\"to\":\"processing\""),
            "transition 必须携带合成会话身份（sessionId/agentType）: {frame:?}"
        );

        // ⑤ 范围外线程直接进同一广播通道：Active scope 必须零帧——A 之后
        //    下一帧只能是批准线程 B，不能是越界的 C。
        transitions
            .send(transition_event(
                "0e2e0000-0000-4000-8000-0000000000c3",
                "processing",
                10,
            ))
            .unwrap();
        transitions
            .send(transition_event(THREAD_B, "waiting", 11))
            .unwrap();
        let frame = tokio::time::timeout(Duration::from_secs(5), next_sse_frame(&mut sse))
            .await
            .expect("批准线程 B 的 transition 未在时限内到达");
        assert!(
            frame.contains(&format!("\"sessionId\":\"{THREAD_B}\""))
                && !frame.contains("0e2e0000-0000-4000-8000-0000000000c3"),
            "范围外线程必须零帧: {frame:?}"
        );

        // ⑥ 断流后回到无订阅者：emit 重新 409，而不是沿用上一轮 200。
        drop(sse);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while transitions.receiver_count() > 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(transitions.receiver_count(), 0, "SSE 断流后不应残留订阅者");
        let r = app
            .oneshot(request(
                "POST",
                "/m/__e2e/events/emit",
                None,
                Some(json!({ "thread": THREAD_B })),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::CONFLICT);
    }

    /// P1-6 错形态（同 A 键 `form:"cli"`）与范围外 C 的负例必须**真正到达**
    /// 合成 `/events` 的过滤层（200 + accepted/delivered），随后零浏览器帧；
    /// 之后的合法 B 正帧必须照常送达（顺序哨兵）。全程不刷新、不换页。
    #[tokio::test]
    async fn synthetic_events_wrong_form_and_out_of_scope_reach_filter_and_stay_zero_frames() {
        let scope = ScopeEnv::active("ev");
        let harness = e2e_app(&scope);
        let app = harness.app;
        let transitions = harness.transitions;
        let frame_counts = harness.frame_counts;

        // 连上 /events，先消费快照帧。
        let r = app
            .clone()
            .oneshot(request(
                "GET",
                "/m/api/v1/events",
                Some("mam_uia_candidate_device=ev"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let mut sse = r.into_body();
        let snapshot = next_sse_frame(&mut sse).await;
        assert!(snapshot.starts_with("event: snapshot\n"), "{snapshot:?}");

        // ① 同 A 键错形态：必须到达过滤层（accepted + delivered），零帧。
        //    注意：合成 `/events` 的过滤在 SSE body 被轮询时才执行，因此这里
        //    先注入错帧、再注入 B 正帧，然后只轮询一帧——这一帧必须是 B。
        let wrong_marker = "uia-wrong-form-test";
        let r = app
            .clone()
            .oneshot(request(
                "POST",
                "/m/__e2e/events/emit",
                None,
                Some(json!({
                    "thread": THREAD_A,
                    "form": "cli",
                    "lastMessage": wrong_marker,
                })),
            ))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            StatusCode::OK,
            "错形态必须进入过滤层而非 400 早拒"
        );
        let body: Value = serde_json::from_str(&body_text(r).await).expect("交付回执 JSON");
        assert_eq!(body["accepted"], true, "必须回 accepted=true: {body}");
        assert!(
            body["delivered"].as_u64().is_some_and(|n| n >= 1),
            "错形态必须实际进入广播（delivered>=1）: {body}"
        );

        // ② 合法 B 哨兵：错帧之后的第一帧必须就是它（错形态零帧的直接证明）。
        let b_marker = "uia-sentinel-b-test";
        let r = app
            .clone()
            .oneshot(request(
                "POST",
                "/m/__e2e/events/emit",
                None,
                Some(json!({
                    "thread": THREAD_B,
                    "from": "idle",
                    "to": "processing",
                    "lastMessage": b_marker,
                })),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let body: Value = serde_json::from_str(&body_text(r).await).expect("交付回执 JSON");
        assert!(body["delivered"].as_u64().is_some_and(|n| n >= 1), "{body}");
        let sentinel = tokio::time::timeout(Duration::from_secs(5), next_sse_frame(&mut sse))
            .await
            .expect("错形态之后的 B 哨兵未到达（说明错形态泄漏或订阅断流）");
        assert!(
            sentinel.contains(&format!("\"sessionId\":\"{THREAD_B}\""))
                && sentinel.contains(b_marker)
                && !sentinel.contains(wrong_marker),
            "错形态必须零帧、B 哨兵必须可见: {sentinel:?}"
        );
        // 过滤层确实看过这一帧但未转发（不是没有到达）。
        let counted = frame_counts
            .lock()
            .unwrap()
            .get(wrong_marker)
            .cloned()
            .expect("错形态帧必须在过滤层留痕");
        assert_eq!(counted.form, "cli");
        assert_eq!(counted.observed, 1, "过滤层必须实际看到错形态帧");
        assert_eq!(counted.forwarded, 0, "错形态帧必须零转发");

        // ③ 范围外 C（显式 `outOfScope:true`）：到达过滤层、零帧。同样先注入 C
        //    再注入第二条 B 哨兵，并只轮询一帧。
        let c_marker = "uia-out-of-scope-test";
        let r = app
            .clone()
            .oneshot(request(
                "POST",
                "/m/__e2e/events/emit",
                None,
                Some(json!({
                    "thread": THREAD_C,
                    "outOfScope": true,
                    "lastMessage": c_marker,
                })),
            ))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            StatusCode::OK,
            "范围外 C 必须进入过滤层而非 400 早拒"
        );
        let body: Value = serde_json::from_str(&body_text(r).await).expect("交付回执 JSON");
        assert_eq!(body["accepted"], true, "必须回 accepted=true: {body}");
        assert!(
            body["delivered"].as_u64().is_some_and(|n| n >= 1),
            "范围外 C 必须实际进入广播（delivered>=1）: {body}"
        );

        // ④ 第二条 B 哨兵：确认 C 之后流仍在。
        let b_sentinel_marker = "uia-sentinel-b-after-c";
        let r = app
            .clone()
            .oneshot(request(
                "POST",
                "/m/__e2e/events/emit",
                None,
                Some(json!({
                    "thread": THREAD_B,
                    "from": "idle",
                    "to": "processing",
                    "lastMessage": b_sentinel_marker,
                })),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let sentinel = tokio::time::timeout(Duration::from_secs(5), next_sse_frame(&mut sse))
            .await
            .expect("C 之后的 B 哨兵未到达（说明 C 泄漏或订阅断流）");
        assert!(
            sentinel.contains(b_sentinel_marker) && !sentinel.contains(c_marker),
            "C 必须零帧、B 哨兵必须可见: {sentinel:?}"
        );
        // 范围外 C 在范围过滤即被丢弃，不会进入形态过滤器（marker 无记录）。
        assert!(
            frame_counts.lock().unwrap().get(c_marker).is_none(),
            "范围外 C 应在范围过滤即丢弃（不进入形态过滤器）"
        );

        // ⑤ 输入形状错误仍按既有 400 语义拒绝（未显式声明 outOfScope 的 C、
        //    非法 form、bool 形态非法值）。
        for bad in [
            json!({ "thread": THREAD_C, "lastMessage": "x" }),
            json!({ "thread": THREAD_A, "form": "webview" }),
            json!({ "thread": THREAD_A, "form": 7 }),
            json!({ "thread": THREAD_A, "outOfScope": "yes" }),
        ] {
            let r = app
                .clone()
                .oneshot(request(
                    "POST",
                    "/m/__e2e/events/emit",
                    None,
                    Some(bad.clone()),
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::BAD_REQUEST, "非法输入 body={bad}");
        }
        // 失败后流仍健康：再用 B 正帧收尾，避免终态假绿。
        transitions
            .send(transition_event_with_marker(
                THREAD_B,
                "uia-final-sentinel",
                99,
            ))
            .unwrap();
        let last = tokio::time::timeout(Duration::from_secs(5), next_sse_frame(&mut sse))
            .await
            .expect("终态 B 哨兵未到达");
        assert!(last.contains("uia-final-sentinel"), "{last:?}");
    }

    /// P1-6 `/m/__e2e/sessions/update` 必须经真实 sessions 源让 A 卡更新：
    /// 200 `{"ok":true}` → 下一次 `GET /m/api/v1/sessions` 里 A 的 `lastMessage`
    /// 变为新 marker，且 B 未被误改。
    #[tokio::test]
    async fn sessions_update_endpoint_reflects_marker_in_real_rest_source() {
        let scope = ScopeEnv::active("ev");
        let harness = e2e_app(&scope);
        let app = harness.app;

        // 先读一次基线（A 的 lastMessage 是合成种子）。
        let r = app
            .clone()
            .oneshot(request(
                "GET",
                "/m/api/v1/sessions",
                Some("mam_uia_candidate_device=ev"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let baseline = body_text(r).await;
        assert!(
            baseline.contains(THREAD_A) && !baseline.contains("uia-rest-update-test"),
            "基线不得已含新 marker: {baseline}"
        );

        // 调更新端点。
        let marker = "uia-rest-update-test";
        let r = app
            .clone()
            .oneshot(request(
                "POST",
                "/m/__e2e/sessions/update",
                None,
                Some(json!({ "thread": THREAD_A, "lastMessage": marker })),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let body: Value = serde_json::from_str(&body_text(r).await).expect("更新回执 JSON");
        assert_eq!(body["ok"], true, "{body}");

        // 下一次真实 REST 读取必须反映 A 卡的新 marker（B 不变）。
        let r = app
            .clone()
            .oneshot(request(
                "GET",
                "/m/api/v1/sessions",
                Some("mam_uia_candidate_device=ev"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let updated_raw = body_text(r).await;
        let updated: Value = serde_json::from_str(&updated_raw).expect("sessions JSON");
        let sessions = updated["sessions"].as_array().expect("sessions 数组");
        let a = sessions
            .iter()
            .find(|session| session["id"] == THREAD_A)
            .expect("A 卡必须在 sessions 里");
        let b = sessions
            .iter()
            .find(|session| session["id"] == THREAD_B)
            .expect("B 卡必须在 sessions 里");
        assert_eq!(a["lastMessage"], marker, "A 卡 lastMessage 必须已更新");
        assert_ne!(b["lastMessage"], marker, "B 卡不得被误改");

        // 合成快照也走同一数据源（SSE 首帧可见）。
        let r = app
            .clone()
            .oneshot(request(
                "GET",
                "/m/api/v1/events",
                Some("mam_uia_candidate_device=ev"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let mut sse = r.into_body();
        let snapshot = next_sse_frame(&mut sse).await;
        assert!(
            snapshot.contains(marker),
            "合成快照首帧必须反映 A 卡更新: {snapshot:?}"
        );
        drop(sse);

        // 未知线程/空 marker = 400（Playwright 视 404/非 ok 为硬失败）。
        for bad in [
            json!({ "thread": THREAD_C, "lastMessage": "x" }),
            json!({ "thread": THREAD_A, "lastMessage": "" }),
            json!({ "thread": THREAD_A }),
            json!({ "lastMessage": "x" }),
        ] {
            let r = app
                .clone()
                .oneshot(request(
                    "POST",
                    "/m/__e2e/sessions/update",
                    None,
                    Some(bad.clone()),
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::BAD_REQUEST, "非法输入 body={bad}");
        }
    }

    fn transition_event_with_marker(thread: &str, marker: &str, ts: i64) -> TransitionEvent {
        TransitionEvent {
            session_id: thread.into(),
            agent_type: "codex".into(),
            from: "idle".into(),
            to: "processing".into(),
            project_name: "E2E Thread".into(),
            last_message: Some(marker.into()),
            flap_from_subagent_activity: false,
            dsh_instance_id: None,
            ts,
        }
    }
}
