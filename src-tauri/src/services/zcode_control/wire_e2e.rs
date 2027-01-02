//! T8.1 生产链假服务（HTTP 切片）：真实回环 axum 端点，替代进程内端口假体。
//!
//! 本文件只承载 `#[cfg(test)]` 测试：在 `127.0.0.1:0` 起一个**真实 HTTP 服务**，
//! 让生产 [`AuthService`] 走完「等授权回调 → 交换账号 JWT → 申请终端 token」的
//! 完整 HTTP 路径（reqwest 序列化、状态码与响应体解析都按生产代码跑），
//! 而不是在 trait 端口边界做替身。
//!
//! 合成值纪律：JWT 为标准三段式 `header.payload.sig`，payload 只有远期 `exp`；
//! 全部取值均为合成字面量，不读真实账号/DB/外网。

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::routing::post;
    use axum::{Json, Router};
    use base64::Engine as _;
    use futures::{SinkExt, StreamExt};
    use http_body_util::BodyExt as _;
    use rusqlite::Connection;
    use tokio::sync::mpsc;
    use tokio_tungstenite::tungstenite::Message;
    use tower::ServiceExt as _;

    use super::super::auth::{
        AuthService, AuthStatus, OAuthProvider, OpenAuthorize, OAUTH_TOKEN_PATH, RELAY_TOKEN_PATH,
    };
    use super::super::bridge::{
        BridgeManager, BridgeTiming, AGENT_CHANNEL, AGENT_CLIENT_HELLO_METHOD,
        AGENT_CONVERSATION_FRAME_EVENT, AGENT_HELLO_METHOD, AGENT_SUBSCRIBE_CONVERSATION_METHOD,
        AGENT_UNSUBSCRIBE_CONVERSATION_METHOD, BOOTSTRAP_REQUEST, CONTROLLER_SUBSCRIBE_METHOD,
        CONTROLLER_TASKS_INDEX_TOPIC, CONTROLLER_UNSUBSCRIBE_METHOD, INITIALIZE_BYTES,
        V4_WIRE_PROTOCOL_VERSION, WORKSPACE_BRIDGE_OPEN, WORKSPACE_BRIDGE_READY,
        WORKSPACE_LIST_REQUEST,
    };
    use super::super::codec::{
        decode_channel, encode_frame, encode_promise_error_for_test, encode_response_for_test,
        RpcIdentity, REQUEST_TYPE_EVENT_LISTEN, REQUEST_TYPE_PROMISE, RESPONSE_TYPE_EVENT_FIRE,
    };
    use super::super::command::{
        AGENT_SEND_COMMAND_METHOD, RESOLVE_INTERACTION_TYPE, SEND_TEXT_TYPE, STOP_TYPE,
    };
    use super::super::config::set_config;
    use super::super::credential_store::MemoryCredentialStore;
    use super::super::hub::{HubBackend, PartsBackend, ZcodeHub};
    use super::super::projection::CONVERSATION_TOPIC_PREFIX;
    use super::super::relay::{DeviceRoute, RelayClient, RelayEvent, WriteControl};
    use super::super::types::{
        codes, ActionContext, ActionState, BoundTarget, CapabilityFlag, CapabilityView,
        CommandPort, ConnectionState, ControlAction, ControlEventKind, HostBuildProbe, TargetKey,
        WriteEligibility, ZResult, PROTOCOL_CLIENT_ID,
    };
    use crate::database::dao::settings::try_set_setting_conn;
    use crate::database::{migration, schema};
    use crate::inject::capability::new_table;
    use crate::inject::engine::Injector;
    use crate::remote::codex_ipc::CodexControlHub;
    use crate::remote::pairing::{persist_device, DeviceStore, NewDevice};
    use crate::remote::pin::PinRateLimiter;
    use crate::remote::server::{router, CreateTaskHub, RemoteState, SseRegistry};
    use crate::remote::KEY_ENABLED;
    use crate::session::{AgentType, ProcessForm, Session, SessionStatus, SessionsResponse};

    /// C01：按连接序号记账的 rpc-frame：`(连接序号, bridgeSessionId, 方法, seq, messageSeq)`。
    type ConnFrame = (usize, String, Option<String>, u64, u64);
    type ConnFrames = Arc<Mutex<Vec<ConnFrame>>>;

    /// 回环事件泵与生产 Hub 一样，在应用 Data 后归还入站计数。
    trait TestInboundCounter {
        fn test_inbound_counter(&self) -> Arc<AtomicUsize>;
    }

    impl TestInboundCounter for RelayClient {
        fn test_inbound_counter(&self) -> Arc<AtomicUsize> {
            self.pending_inbound_counter().clone()
        }
    }

    macro_rules! wrapped_inbound_counter {
        ($($relay:ty),+ $(,)?) => {$ (
            impl TestInboundCounter for $relay {
                fn test_inbound_counter(&self) -> Arc<AtomicUsize> {
                    self.inner.pending_inbound_counter().clone()
                }
            }
        )+};
    }
    wrapped_inbound_counter!(
        ZeroWriteRelay,
        GatedRelay,
        DelayedResultRelay,
        PreWriteGateRelay
    );

    /// 合成账号 JWT：`header.payload.sig`，payload = `{"exp":9999999999}`（base64url）。
    const SYNTHETIC_JWT: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJleHAiOjk5OTk5OTk5OTl9.sig";
    /// 合成终端 relay token。
    const SYNTHETIC_TERMINAL_TOKEN: &str = "synthetic-terminal";
    /// 终端 token 有效期（秒）。
    const SYNTHETIC_EXPIRES_IN: u64 = 60;

    /// 回环假官方端计数：OAuth 交换与 terminal token 各请求过几次。
    ///
    /// 凭据复用验收只看**真实生产路径实际发出的请求**，不靠测试侧自记；
    /// 计数器由假端点自身在进入处理函数时递增。
    #[derive(Clone, Default)]
    struct FakeCounters {
        oauth_exchanges: Arc<AtomicUsize>,
        terminal_token_requests: Arc<AtomicUsize>,
    }

    /// 回环假官方端：生命周期跟随测试（Drop 即中止 serve 任务）。
    struct FakeOfficialHttp {
        origin: String,
        counters: FakeCounters,
        task: tokio::task::JoinHandle<()>,
    }

    impl FakeOfficialHttp {
        async fn start() -> Self {
            let counters = FakeCounters::default();
            let app = Router::new()
                .route(OAUTH_TOKEN_PATH, post(oauth_token))
                .route(RELAY_TOKEN_PATH, post(terminal_token))
                .with_state(counters.clone());
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .expect("回环端口应可绑定");
            let port = listener.local_addr().expect("回环地址应可读").port();
            let task = tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            Self {
                origin: format!("http://127.0.0.1:{port}"),
                counters,
                task,
            }
        }

        /// 已到达 `POST /api/v1/oauth/token` 的交换次数（重启后仍应保持 1）。
        fn oauth_exchanges(&self) -> usize {
            self.counters.oauth_exchanges.load(Ordering::SeqCst)
        }

        /// 已到达 `POST /api/v1/remote/token` 的请求次数（每次连接现取一次）。
        fn terminal_token_requests(&self) -> usize {
            self.counters.terminal_token_requests.load(Ordering::SeqCst)
        }
    }

    impl Drop for FakeOfficialHttp {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    /// `POST /api/v1/oauth/token`：只回 `data.token`（账号 JWT），并记录一次真实交换。
    async fn oauth_token(State(counters): State<FakeCounters>) -> Json<serde_json::Value> {
        counters.oauth_exchanges.fetch_add(1, Ordering::SeqCst);
        Json(serde_json::json!({ "data": { "token": SYNTHETIC_JWT } }))
    }

    /// `POST /api/v1/remote/token`：只回 `data.token` 与正整数 `data.expires_in`，
    /// 并记录一次真实 terminal token 请求。
    async fn terminal_token(State(counters): State<FakeCounters>) -> Json<serde_json::Value> {
        counters
            .terminal_token_requests
            .fetch_add(1, Ordering::SeqCst);
        Json(serde_json::json!({
            "data": { "token": SYNTHETIC_TERMINAL_TOKEN, "expires_in": SYNTHETIC_EXPIRES_IN },
        }))
    }

    /// 假体对 `sendConversationCommandV4` 的 ACK 形态（失败用例逐个覆盖；默认 accepted）。
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum AckMode {
        /// 正常受理：`{"status":"accepted",...}`。
        Accepted,
        /// 宿主显式拒绝：`{"status":"rejected"}`。
        Rejected,
        /// 无法解释的应答：`{}`（生产按保守 `unknown` 收口）。
        Malformed,
        /// 收到并记账写帧，但不返回业务 ACK。
        Dropped,
    }

    impl AckMode {
        fn body(self) -> serde_json::Value {
            match self {
                Self::Accepted => {
                    serde_json::json!({"status": "accepted", "commandId": "cmd-synthetic"})
                }
                Self::Rejected => serde_json::json!({"status": "rejected"}),
                Self::Malformed => serde_json::json!({}),
                Self::Dropped => unreachable!("丢弃 ACK 时不构造应答"),
            }
        }
    }

    /// 回环 WS 握手假体句柄：`origin` 为客户端应注入的 ws 源（`ws://127.0.0.1:<port>`），
    /// `accepted()` 为 TCP 层已接受的连接数（断言「恰好一条 socket」与「断开后零重连」），
    /// `echoes()` 为已回显的数据面帧数（断言「一帧一次、不重复」），
    /// `log()` 为收到的 app 业务请求的顺序记录：`zcode_type` 业务请求记其类型，
    /// `rpc-frame` 记解出的 channel 方法名，两者**混在同一序列**；
    /// `commands()` 为解出的写命令信封（本文件只关心 `sendConversationCommandV4`）。
    struct FakeWsHandshake {
        origin: String,
        accepted: Arc<AtomicUsize>,
        echoes: Arc<AtomicUsize>,
        log: Arc<Mutex<Vec<String>>>,
        commands: Arc<Mutex<Vec<serde_json::Value>>>,
        ack: Arc<Mutex<AckMode>>,
        /// 注入合成 pending 卡（T9 首答腿）：非 None 时 conversation 快照带这张卡。
        pending_card: Arc<Mutex<Option<serde_json::Value>>>,
        /// 外部评审 C1：`model-selection.getView` 应答体。None = 既有空应答（目录
        /// 采不到）；Some = 真实目录形态（已知 build e2e 的目录形状来源）。
        model_catalog: Arc<Mutex<Option<serde_json::Value>>>,
        /// P2 回归注入：后续会话快照的 `config.model` 覆盖（见 FakeHostState）。
        snapshot_model: Arc<Mutex<Option<String>>>,
        /// 三轮 A：握手身份 / 严格校验 / 注入 fault（见 FakeHostState）。
        handshake_client_id: Arc<Mutex<Option<String>>>,
        strict_client_identity: Arc<Mutex<bool>>,
        command_fault: Arc<Mutex<Option<String>>>,
        /// R2：假宿主当前是否「会话在跑」——官方 `control.activeWorks` 里的前台
        /// `primaryTurn` 执行 id（`None` = 空闲）。它同时决定两件事：(a) 快照里下发
        /// 的 `control`；(b) send 的**宿主 admission**（运行中 + 本次请求 queue 才入队）。
        running: Arc<Mutex<Option<String>>>,
        /// C02：与 `running` 同批 `activeWorks[]` 的 `sourceCommandId`（`None` =
        /// 有活动但**不可归因**）。官方该字段可选，所以「运行中」并不等于「有可绑定
        /// 前序」；测试据它构造「可归因成功」正例与「无法归因则永不自动释放」反例。
        running_source: Arc<Mutex<Option<String>>>,
        /// R2：`sendConversationCommandV4` 实际回出的 ACK body（断言 `result.inputId`
        /// 与发送 `commandId` 同源、`delivery` 是宿主 admission 的结论）。
        send_acks: Arc<Mutex<Vec<serde_json::Value>>>,
        /// 最近一次对外宣告的官方 `state.queue`（`None` = 不宣告队列）。ACK 跟进
        /// 快照与注入帧都从这里保持宿主自己的队列投影，避免把「未变化」误造成
        /// known→unknown 漂移。
        queue_state: Arc<Mutex<Option<serde_json::Value>>>,
        /// 外部注入的官方队列帧：每条连接 select 它，收到即以「下一水位快照」
        /// 推出该 `state.queue`（模拟桌面侧消费/暂停等宿主状态推进）。
        ///
        /// 载荷 = `(目标会话, 队列)`：`None` = 沿用「最近订阅的会话」（单会话夹具的
        /// 既有语义）；`Some(id)` = 只把快照推到该会话所在桥（多会话共用一条连接的
        /// 用例需要按会话定向推进）。
        queue_tx: tokio::sync::broadcast::Sender<(Option<String>, serde_json::Value)>,
        /// C02：宿主终态推送（`turnHeader` 真实形态）。载荷 = `(目标会话, 终态体)`；
        /// `None` 会话沿用「最近订阅的会话」。收到即按官方 `deltas` 帧下发。
        turn_tx: tokio::sync::broadcast::Sender<Option<(Option<String>, serde_json::Value)>>,
        /// `drop_link()` 的断链信号：每条连接 select 它，收到即发 Close 并收尾。
        drop_tx: tokio::sync::broadcast::Sender<()>,
        /// C01 序号回归：按真实到达顺序记录生产桥实际写出的每帧物理序号
        /// `(bridgeSessionId, seq, messageSeq)`。被写前拒绝的帧不会到达假体。
        wire_seqs: Arc<Mutex<Vec<(String, u64, u64)>>>,
        /// C01 重连回归：按**连接序号**（= 第几条被接受的 socket）记录到达的
        /// `rpc-frame` 方法名与物理序号。用于断言旧队列里的帧绝不能出现在
        /// 新连接上（旧连接已断开，新连接是全新账本）。
        conn_frames: ConnFrames,
        /// 测试用**入站**注入通道：广播一条 `data` 信封到当前活连接（假宿主
        /// 像真实 relay 那样下发数据面帧）。用于在指定 bridge 上制造物理缺口，
        /// 触发生产 `mark_bridge_unready` → `needs_resync`（不触碰桥内部）。
        inject_tx: tokio::sync::broadcast::Sender<serde_json::Value>,
        task: tokio::task::JoinHandle<()>,
        c01_dual: Arc<std::sync::atomic::AtomicBool>,
        c01_hold_snapshot: Arc<std::sync::atomic::AtomicBool>,
        c01_identity_mode: Arc<AtomicUsize>,
    }

    impl FakeWsHandshake {
        fn accepted(&self) -> usize {
            self.accepted.load(Ordering::SeqCst)
        }

        fn echoes(&self) -> usize {
            self.echoes.load(Ordering::SeqCst)
        }

        /// 已收到的 app 业务请求记录（按到达顺序）：`data` 信封的业务请求记
        /// `zcode_type`，`rpc-frame` 记解出的 channel 方法名；两者混在同一序列。
        fn log(&self) -> Vec<String> {
            self.log.lock().expect("app 请求日志锁").clone()
        }

        /// 已解出的写命令官方 params（`sendConversationCommandV4` 的 body[0]：
        /// `{workspacePath, envelope}`，生产 CommandPort 适配层产物）。
        fn commands(&self) -> Vec<serde_json::Value> {
            self.commands.lock().expect("写命令日志锁").clone()
        }

        /// 入站帧的物理序号账本（按到达顺序；只含生产桥实际写出的帧）。
        fn wire_seqs(&self) -> Vec<(String, u64, u64)> {
            self.wire_seqs.lock().expect("序号日志锁").clone()
        }

        /// 向当前活连接注入一条**入站** `data` 信封（假宿主像真实 relay 那样下发）。
        fn inject_data(&self, payload: serde_json::Value) {
            let _ = self.inject_tx.send(payload);
        }

        /// 按连接序号记录的 `rpc-frame` 账本
        /// `(连接序号, bridgeSessionId, 方法名, seq, messageSeq)`。
        ///
        /// 连接序号从 1 开始，与 `accepted()` 的接受次序一致：旧连接断开前收到
        /// 的帧只记在旧序号下，新连接上的帧必然记在新序号下。方法名解不出时为
        /// `None`（只记物理序号）。
        fn conn_frames(&self) -> Vec<(usize, String, Option<String>, u64, u64)> {
            self.conn_frames.lock().expect("连接帧日志锁").clone()
        }

        /// 设定 `sendConversationCommandV4` 的 ACK 形态（只影响该方法的应答）。
        fn set_ack(&self, mode: AckMode) {
            *self.ack.lock().expect("ACK 模式锁") = mode;
        }

        /// 注入合成 pending 卡（须在 connect/bind 前设定：初始快照就带它）。
        fn set_pending_card(&self, card: serde_json::Value) {
            *self.pending_card.lock().expect("pending 卡锁") = Some(card);
        }

        /// 设定 `getView` 的合成目录（外部评审 C1；须在触发目录读前设定）。
        fn set_model_catalog(&self, catalog: serde_json::Value) {
            *self.model_catalog.lock().expect("目录锁") = Some(catalog);
        }

        /// 设定后续会话快照（ACK 跟进帧）的 `config.model`（P2 回归注入；
        /// 须在触发该帧的动作前设定）。
        fn set_snapshot_model(&self, model: &str) {
            *self.snapshot_model.lock().expect("快照模型锁") = Some(model.to_owned());
        }

        /// 三轮 A：开启严格身份校验（须在 connect 前设定；握手身份在 clientHello
        /// 到达时记录）。
        fn set_strict_client_identity(&self, strict: bool) {
            *self.strict_client_identity.lock().expect("严格身份锁") = strict;
        }

        /// 三轮 A：对写命令无条件回 202 指定 fault code（本地分类用例）。
        fn set_command_fault(&self, code: &str) {
            *self.command_fault.lock().expect("fault 锁") = Some(code.to_owned());
        }

        /// 三轮 A：clientHello 宣告的 clientId（断言命令身份与握手一致）。
        fn handshake_client_id(&self) -> Option<String> {
            self.handshake_client_id.lock().expect("握手身份锁").clone()
        }

        /// R2：让假宿主进入「会话在跑」：官方 `control.activeWorks` 带
        /// `primaryTurn` + 执行 id，并推一条带该 control 的**下一水位快照**（生产投影
        /// 据此观察到运行态；队列显式宣告为空）。此后 send 的 admission 才可能入队。
        ///
        /// 该形态**不带** `sourceCommandId`：真实宿主的该字段可选，缺它时活动存在但
        /// 无法归因（C02 的未知前序正例形态）。可归因运行态用
        /// [`Self::begin_attributable_running`]。
        fn begin_running(&self, execution_id: &str) {
            *self.running.lock().expect("运行态锁") = Some(execution_id.to_owned());
            *self.running_source.lock().expect("运行源命令锁") = None;
            self.push_queue(Some(serde_json::json!({"items": [], "autoDrain": true})));
        }

        /// C02：让假宿主进入「会话在跑且**可归因**」——`activeWorks[].sourceCommandId`
        /// 与执行 id 同时宣告。入队时据此绑定具体前序，后续同一 `input_id` 的
        /// `turnHeader` 自然成功才是可释放的证据。
        fn begin_attributable_running(&self, input_id: &str, execution_id: &str) {
            *self.running.lock().expect("运行态锁") = Some(execution_id.to_owned());
            *self.running_source.lock().expect("运行源命令锁") = Some(input_id.to_owned());
            self.push_queue(Some(serde_json::json!({"items": [], "autoDrain": true})));
        }

        /// R2：假宿主已回出的 send ACK body（按到达顺序）。
        fn send_acks(&self) -> Vec<serde_json::Value> {
            self.send_acks.lock().expect("send ACK 账本锁").clone()
        }

        /// R2：以「下一水位快照」推出给定的官方 `state.queue`（模拟桌面侧消费 /
        /// 暂停等宿主推进）。`queue = None` 表示新快照不带 queue 键。
        fn push_queue(&self, queue: Option<serde_json::Value>) {
            *self.queue_state.lock().expect("队列状态锁") = queue.clone();
            let _ = self
                .queue_tx
                .send((None, queue.unwrap_or(serde_json::Value::Null)));
        }

        /// 多会话夹具：把队列快照**定向**推到指定会话所在桥（同一条连接上可同时
        /// 订阅多个会话；`push_queue` 只覆盖「最近订阅」的那一个）。
        fn push_queue_for(&self, session_id: &str, queue: Option<serde_json::Value>) {
            *self.queue_state.lock().expect("队列状态锁") = queue.clone();
            let _ = self.queue_tx.send((
                Some(session_id.to_owned()),
                queue.unwrap_or(serde_json::Value::Null),
            ));
        }

        /// C02：宿主宣告**一回合的真实终态**（官方 `turnHeader` 行），并同步清空
        /// `activeWorks`、推进水位——这是生产 `projection` 唯一识别的自然终态来源
        /// （`completedSuccess` → success / `completedInterrupted` → cancelled /
        /// `failed` → failed）。
        ///
        /// 形态与真实 wire 一致：一条 `kind="deltas"` 的 conversation 帧，帧内
        /// `row.upserted(turnHeader)` + `state.updated(control/revision)`。终态只
        /// 在本帧 `revision` 前进且恰有一个终态行时进入 `executionTerminal`。
        ///
        /// `input_id` 是归因键：只有与入队时绑定的前序（`sourceCommandId`）相同的
        /// `turnHeader`，才可能被 C02 当作可释放证据。
        fn turn_completed(&self, input_id: &str, state: &str) {
            *self.running.lock().expect("运行态锁") = None;
            *self.running_source.lock().expect("运行源命令锁") = None;
            let _ = self.turn_tx.send(Some((
                None,
                serde_json::json!({
                    "inputId": input_id,
                    "state": state,
                }),
            )));
        }

        /// C02：把一条终态行**定向**推到指定会话（多会话夹具）。
        #[allow(dead_code)]
        fn turn_completed_for(&self, session_id: &str, input_id: &str, state: &str) {
            *self.running.lock().expect("运行态锁") = None;
            *self.running_source.lock().expect("运行源命令锁") = None;
            let _ = self.turn_tx.send(Some((
                Some(session_id.to_owned()),
                serde_json::json!({
                    "inputId": input_id,
                    "state": state,
                }),
            )));
        }

        /// 从假体侧主动断链：已建立的连接收到 Close（生产 relay 观察到掉线，但
        /// Hub 代际不变——符合「链路断开」而非「用户显式断开」）。
        fn drop_link(&self) {
            let _ = self.drop_tx.send(());
        }
    }

    impl Drop for FakeWsHandshake {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    /// 最小回环 WS 握手假体：循环接受连接并计数；每条连接读首个 JSON `auth_init` 取
    /// `device_sid` → 回同 `device_sid` + `pair_status:"matched"` 的 `auth_ack`
    /// （配对即刻完成，无等待窗）；之后对每条 `pair_status_query` 回
    /// `pair_status_ack("matched")`。
    ///
    /// `data` 信封内的 app 业务请求按 `zcode_type` 分派并**逐条记账**：
    /// `bootstrap-request` / `workspace-list-request` 回合成 listing（回显 `requestId`）；
    /// `workspace-bridge-open` 先回 `workspace-bridge-ready`（只回显请求声明过的身份），
    /// 紧接着推该桥 ChannelServer 的 `Initialize(200)`（每桥首帧 seq=1 / messageSeq=1）；
    /// 入站 `rpc-frame` 解出 channel 方法后记账方法名，并逐条回 201
    /// （`helloConversationV4` / `initializeConversationV4` / 两个订阅；
    /// `sendConversationCommandV4` 按 [`AckMode`] 回 ACK，默认 accepted）。
    /// 会话订阅 ACK 之后推一条**真实形态**的 conversation snapshot（revision=1、
    /// pending = 测试注入的合成卡或空册、空 control），让生产的 bind/投影走完整
    /// read 面（不手推 SSE）。
    /// 其余 JSON 文本帧（数据面 `data` 探针）**原样回显一次**（不改写、不重复）；
    /// socket 保持到对端关闭（或 `drop_link()`）。
    ///
    /// 返回 [`FakeWsHandshake`]：`origin` 直接作为 `RelayClient` 端点源注入
    /// （路径仍由生产代码拼 `/api/v1/remote/ws2`）。合成值纪律同本文件：不读真实
    /// 账号/DB/外网；解析不了的帧一律忽略。
    fn spawn_ws_handshake(listener: tokio::net::TcpListener) -> FakeWsHandshake {
        spawn_ws_handshake_with_workspace(listener, SYNTHETIC_WORKSPACE_PATH)
    }

    fn spawn_ws_handshake_with_workspace(
        listener: tokio::net::TcpListener,
        workspace_path: &str,
    ) -> FakeWsHandshake {
        let workspace_path: Arc<str> = Arc::from(workspace_path);
        let origin = format!(
            "ws://{}",
            listener.local_addr().expect("回环 WS 地址应可读")
        );
        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = accepted.clone();
        let echoes = Arc::new(AtomicUsize::new(0));
        let echo_counter = echoes.clone();
        let log = Arc::new(Mutex::new(Vec::new()));
        let app_log = log.clone();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let command_log = commands.clone();
        let ack = Arc::new(Mutex::new(AckMode::Accepted));
        let ack_mode = ack.clone();
        let pending_card = Arc::new(Mutex::new(None));
        let pending_card_per_conn = pending_card.clone();
        let model_catalog = Arc::new(Mutex::new(None));
        let model_catalog_per_conn = model_catalog.clone();
        let snapshot_model = Arc::new(Mutex::new(None));
        let snapshot_model_per_conn = snapshot_model.clone();
        let handshake_client_id = Arc::new(Mutex::new(None));
        let handshake_client_id_per_conn = handshake_client_id.clone();
        let strict_client_identity = Arc::new(Mutex::new(false));
        let strict_client_identity_per_conn = strict_client_identity.clone();
        let command_fault = Arc::new(Mutex::new(None));
        let command_fault_per_conn = command_fault.clone();
        let running = Arc::new(Mutex::new(None));
        let running_per_conn = running.clone();
        let running_source = Arc::new(Mutex::new(None));
        let running_source_per_conn = running_source.clone();
        let queue_state = Arc::new(Mutex::new(None));
        let queue_state_per_conn = queue_state.clone();
        let send_acks = Arc::new(Mutex::new(Vec::new()));
        let send_acks_per_conn = send_acks.clone();
        let (queue_tx, _keep_queue_rx) = tokio::sync::broadcast::channel(8);
        let queue_signal = queue_tx.clone();
        let (turn_tx, _keep_turn_rx) =
            tokio::sync::broadcast::channel::<Option<(Option<String>, serde_json::Value)>>(8);
        let turn_signal = turn_tx.clone();
        let (drop_tx, _keep_drop_rx) = tokio::sync::broadcast::channel(8);
        let drop_signal = drop_tx.clone();
        let wire_seqs = Arc::new(Mutex::new(Vec::new()));
        let wire_seqs_per_conn = wire_seqs.clone();
        let conn_frames = Arc::new(Mutex::new(Vec::new()));
        let conn_frames_per_conn = conn_frames.clone();
        let (inject_tx, _keep_inject_rx) = tokio::sync::broadcast::channel(8);
        let inject_signal = inject_tx.clone();
        let c01_dual = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let c01_hold_snapshot = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let dual_per_conn = c01_dual.clone();
        let hold_per_conn = c01_hold_snapshot.clone();
        let c01_identity_mode = Arc::new(AtomicUsize::new(0));
        let identity_per_conn = c01_identity_mode.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let conn_ordinal = counter.fetch_add(1, Ordering::SeqCst) + 1;
                tokio::spawn(serve_ws_handshake(
                    conn_ordinal,
                    stream,
                    echo_counter.clone(),
                    FakeHostState {
                        workspace_path: workspace_path.clone(),
                        log: app_log.clone(),
                        commands: command_log.clone(),
                        ack: ack_mode.clone(),
                        pending_card: pending_card_per_conn.clone(),
                        model_catalog: model_catalog_per_conn.clone(),
                        snapshot_model: snapshot_model_per_conn.clone(),
                        handshake_client_id: handshake_client_id_per_conn.clone(),
                        strict_client_identity: strict_client_identity_per_conn.clone(),
                        command_fault: command_fault_per_conn.clone(),
                        running: running_per_conn.clone(),
                        running_source: running_source_per_conn.clone(),
                        queue_state: queue_state_per_conn.clone(),
                        send_acks: send_acks_per_conn.clone(),
                        c01_dual: dual_per_conn.clone(),
                        c01_hold_snapshot: hold_per_conn.clone(),
                        c01_identity_mode: identity_per_conn.clone(),
                    },
                    queue_signal.subscribe(),
                    turn_signal.subscribe(),
                    drop_signal.subscribe(),
                    inject_signal.subscribe(),
                    wire_seqs_per_conn.clone(),
                    conn_frames_per_conn.clone(),
                ));
            }
        });
        FakeWsHandshake {
            origin,
            accepted,
            echoes,
            log,
            commands,
            ack,
            pending_card,
            model_catalog,
            snapshot_model,
            handshake_client_id,
            strict_client_identity,
            command_fault,
            running,
            running_source,
            queue_state,
            send_acks,
            queue_tx,
            turn_tx,
            drop_tx,
            wire_seqs,
            conn_frames,
            inject_tx,
            task,
            c01_dual,
            c01_hold_snapshot,
            c01_identity_mode,
        }
    }

    /// `data` 信封内的 app 业务载荷（握手/心跳帧返回 `None`）。
    fn app_payload(value: &serde_json::Value) -> Option<&serde_json::Value> {
        if value.get("type").and_then(|kind| kind.as_str()) != Some("data") {
            return None;
        }
        value.get("payload")
    }

    /// 假体 controller 订阅 ack 的 `subscriptionId`（合成值）。
    const CONTROLLER_SUBSCRIPTION: &str = "sub-controller-synthetic";
    /// 假体会话订阅 ack 的 `subscriptionId`（合成值）。
    const CONVERSATION_SUBSCRIPTION: &str = "sub-conversation-synthetic";
    /// 假体任务索引里的单行任务（与 `TargetKey.session_id` 精确相等）。
    const SYNTHETIC_TASK_ID: &str = "session_synthetic";
    /// 假体任务索引里的第二条任务（同一 workspace、不同 taskId）：用于同一 relay
    /// 上绑定两个会话桥，验证各自的出站序号互不冲销。
    const SYNTHETIC_TASK_ID_B: &str = "session_synthetic_b";
    /// R2：假宿主「会话在跑」时的前台 `primaryTurn` 执行 id（合成值）。
    const RUNNING_EXECUTION_ID: &str = "E-run-synthetic";
    /// 假体 listing / 任务索引共用的 workspace 路径。
    const SYNTHETIC_WORKSPACE_PATH: &str = "/tmp/travel";

    /// 写一个 VQL（7 bit 小端变长）；仅供假体的 204 事件帧成形。
    fn push_vql(out: &mut Vec<u8>, value: u32) {
        let mut value = value;
        loop {
            let mut byte = (value & 0x7f) as u8;
            value >>= 7;
            if value > 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if value == 0 {
                return;
            }
        }
    }

    /// 合成一条事件推送（204）的 wire 字节：header `[204, id]` + JSON body（Object 标签）。
    ///
    /// 生产侧只发请求，204 只出现在假体方向；这里与 [`encode_response_for_test`] 同样
    /// 按官方类型标签成形（不含任何业务改写）。
    fn encode_event_fire(id: u32, body: &serde_json::Value) -> Vec<u8> {
        let text = serde_json::to_vec(body).expect("事件 body 应可序列化");
        let mut out = vec![4, 2, 6];
        push_vql(&mut out, RESPONSE_TYPE_EVENT_FIRE);
        out.push(6);
        push_vql(&mut out, id);
        out.push(5);
        push_vql(&mut out, u32::try_from(text.len()).expect("事件 body 长度"));
        out.extend_from_slice(&text);
        out
    }

    /// 读一个 VQL，返回 `(值, 下一位置)`。
    fn read_vql(bytes: &[u8], mut pos: usize) -> Option<(u32, usize)> {
        let mut value: u64 = 0;
        for shift in (0..35).step_by(7) {
            let byte = *bytes.get(pos)?;
            pos += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return u32::try_from(value).ok().map(|value| (value, pos));
            }
        }
        None
    }

    /// 读一个 Int 标签元素（6 + VQL），返回 `(值, 下一位置)`。
    fn read_tagged_int(bytes: &[u8], pos: usize) -> Option<(u32, usize)> {
        if *bytes.get(pos)? != 6 {
            return None;
        }
        read_vql(bytes, pos + 1)
    }

    /// 读一个 String 标签元素（1 + VQL 长度 + UTF-8），返回 `(文本, 下一位置)`。
    fn read_tagged_text(bytes: &[u8], pos: usize) -> Option<(String, usize)> {
        if *bytes.get(pos)? != 1 {
            return None;
        }
        let (len, next) = read_vql(bytes, pos + 1)?;
        let end = next.checked_add(len as usize)?;
        let text = std::str::from_utf8(bytes.get(next..end)?).ok()?;
        Some((text.to_owned(), end))
    }

    /// 解出 Channel 请求头 `[类型, id, channel, method]`（假体只需 Promise 100）。
    fn request_head(bytes: &[u8]) -> Option<(u32, u32, String, String)> {
        // header 是数组：标签 4 + 元素数。
        if bytes.first() != Some(&4) {
            return None;
        }
        let (_, pos) = read_vql(bytes, 1)?;
        let (message_type, pos) = read_tagged_int(bytes, pos)?;
        let (id, pos) = read_tagged_int(bytes, pos)?;
        let (channel, pos) = read_tagged_text(bytes, pos)?;
        let (method, _) = read_tagged_text(bytes, pos)?;
        Some((message_type, id, channel, method))
    }

    /// 假宿主「会话在跑」的 `activeWorks` 合成：前台 `primaryTurn` 执行 id
    /// （`'|'` 分隔多个）与可选 `sourceCommandId`。
    ///
    /// 官方 `activeWorks[].sourceCommandId` 是**可选**字段（见
    /// `docs/engineering/specs/2026-11-01-zcode-local-queue-and-controls-design.md`
    /// §静态证据）：`None` = 宿主有活动但**无法归因**到具体输入；C02 的未知前序
    /// 正来自这一形态，任何 idle / 无关成功都不能替它放行。
    fn synthetic_active_works(
        executions: &str,
        source_command_id: Option<&str>,
    ) -> Vec<serde_json::Value> {
        executions
            .split('|')
            .filter(|execution| !execution.is_empty())
            .map(|execution| {
                let mut work = serde_json::json!({
                    "kind": "primaryTurn",
                    "foregroundExecutionId": execution,
                });
                if let Some(input_id) = source_command_id {
                    work["sourceCommandId"] = serde_json::Value::from(input_id);
                }
                work
            })
            .collect()
    }

    /// 合成会话快照（与 bridge 单元测试里官方假体的快照同形）：`revision` 可参数化、
    /// 空 pending / 由 `running` 决定的 control、带当前选择 config。生产投影据此
    /// `ready=true`。
    ///
    /// `seq` 与 `revision` 同值前进：`seq` 推进日志头指纹（send 确认的「新用户消息
    /// 可见」观察面），`revision` 推进会话水位（send 确认的「revision 前进」判据）。
    /// 同步合成会话快照；`model` 覆盖 `config.model`（P2 回归注入：宿主换模型的
    /// 实时快照）。
    /// `queue` = 快照顶层的官方 `state.queue` 原值（`None` = 本宿主不宣告队列，
    /// 快照里连键都没有 → 生产投影按 `known=false` 处理）。
    /// `running` = 官方 `control.activeWorks` 里进行中的前台 `primaryTurn` 执行 id
    /// （`None` = 空闲 → `activeWorks: []`）。R0 §3/§4：这是「会话在跑」的唯一来源，
    /// 也是假宿主 admission 判定的前置。
    /// `running_source` = 同批 `activeWorks[]` 的 `sourceCommandId`（官方 schema
    /// 为**可选**）。C02 用它区分「可绑定具体输入的前序」与「有活动但无法归因」。
    fn synthetic_conversation_snapshot_with_model(
        session_id: &str,
        revision: u64,
        pending_cards: &[serde_json::Value],
        model: &str,
        queue: Option<&serde_json::Value>,
        running: Option<&str>,
        running_source: Option<&str>,
    ) -> serde_json::Value {
        let active_works = running
            .map(|executions| synthetic_active_works(executions, running_source))
            .unwrap_or_default();
        let control = serde_json::json!({"activeWorks": active_works});
        let mut snapshot = serde_json::json!({
            "protocolVersion": 1,
            "sessionId": session_id,
            "logEpoch": "synthetic-epoch",
            "seq": revision,
            "revision": revision,
            "control": control,
            "pendingInteractions": pending_cards,
            // C01 序号回归：显式宣告 startNow 路由（队列非空时由输入路由决定
            // 是否需要处置选择；缺席会让守卫期望值不可判定而误拒）。
            "inputRouting": {"mode": "startNow"},
            "config": {
                "provider": "synthetic-provider",
                "model": model,
                "thought": "high",
            },
        });
        if let Some(queue) = queue {
            snapshot["queue"] = queue.clone();
        }
        snapshot
    }

    /// 「运行中发送 → 官方受理入队」后的 `state.queue` 合成值。
    ///
    /// 形状逐字段取自 R0 证据（`docs/superpowers/reviews/2026-10-29-zcode-r0-wire-evidence.md`
    /// §3）：容器 `{items[], autoDrain, pauseReason?}`，项 `{queueItemId, text,
    /// delivery, order:{admissionSeq,queuePosition}, dispatch:{state}}`。身份派生
    /// `queue_<commandId>` 是**宿主**规则（`queueItemIdForCommand`），生产侧只透传。
    fn queued_state_after_send(envelope: &serde_json::Value) -> serde_json::Value {
        let command_id = envelope
            .get("commandId")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        let text = envelope
            .get("payload")
            .and_then(|payload| payload.get("text"))
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        serde_json::json!({
            "items": [{
                "queueItemId": format!("queue_{command_id}"),
                "sourceCommandId": command_id,
                "clientId": PROTOCOL_CLIENT_ID,
                "kind": "sendText",
                "text": text,
                "delivery": {"requested": "queue", "admitted": "queue"},
                "order": {"admissionSeq": 1, "queuePosition": 0},
                "dispatch": {"state": "queued"},
            }],
            "autoDrain": true,
        })
    }

    /// 假宿主 admission 判定（R0 §3/§4）：只有当**会话在跑**（`control.activeWorks`
    /// 里有前台 `primaryTurn`）**且**本次 send 明确请求 `requestedDelivery="queue"`
    /// 时才入队；否则按 `startNow` 立即执行。
    ///
    /// 这条规则替代了「收到 send 就入队」的旧夹具：没有运行态前置就入不了队，
    /// 因此「运行中发送 → 官方入队」这条时序真的被测到了。
    fn admits_to_queue(host: &FakeHostState, envelope: Option<&serde_json::Value>) -> bool {
        let running = host.running.lock().expect("运行态锁").is_some();
        let requested_queue = envelope
            .and_then(|envelope| envelope.get("payload"))
            .and_then(|payload| payload.get("requestedDelivery"))
            .and_then(|value| value.as_str())
            == Some("queue");
        running && requested_queue
    }

    /// 假宿主的 send ACK（形状取自 R0 §4 `ADK@38235` / `ADK@37225` / `CLI@14762292`）：
    /// `{status, commandId, revisionAtDecision, result:{type:"inputAccepted",delivery,inputId}}`。
    /// `delivery` 是**宿主 admission 的结论**，`inputId` 原样回显发送 `commandId`。
    fn send_ack_body(
        host: &FakeHostState,
        mode: AckMode,
        envelope: Option<&serde_json::Value>,
    ) -> serde_json::Value {
        match mode {
            AckMode::Accepted => {
                let command_id = envelope
                    .and_then(|envelope| envelope.get("commandId"))
                    .and_then(|value| value.as_str())
                    .unwrap_or_default();
                let delivery = if admits_to_queue(host, envelope) {
                    "queue"
                } else {
                    "startNow"
                };
                serde_json::json!({
                    "status": "accepted",
                    "commandId": command_id,
                    "revisionAtDecision": 1,
                    "result": {
                        "type": "inputAccepted",
                        "delivery": delivery,
                        "inputId": command_id,
                    },
                })
            }
            other => other.body(),
        }
    }

    /// 一条合成会话快照的内容（水位 / 卡片 / 模型 / 官方队列 / 运行态）。
    ///
    /// 打包成结构体是为了让 [`push_conversation_snapshot`] 的入参保持可读
    /// （逐个平铺会越过 clippy 的参数上限，也容易把 model 与 queue 传反）。
    struct SnapshotSpec<'a> {
        revision: u64,
        pending_cards: &'a [serde_json::Value],
        model: &'a str,
        queue: Option<&'a serde_json::Value>,
        /// 进行中的前台 `primaryTurn` 执行 id（`None` = 空闲）。
        running: Option<&'a str>,
        /// 同批 `activeWorks[]` 的 `sourceCommandId`（`None` = 有活动但不可归因）。
        running_source: Option<&'a str>,
    }

    /// 推一条该会话 topic 的 conversation snapshot（204 事件帧）：
    /// complete 包装 + `[fromSeq,toSeq]=[0,revision]`，与官方 wire 形态一致。
    async fn push_conversation_snapshot(
        socket: &mut tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
        peer: &mut FakePeer,
        bridge: &str,
        session_id: &str,
        spec: SnapshotSpec<'_>,
    ) {
        let SnapshotSpec {
            revision,
            pending_cards,
            model,
            queue,
            running,
            running_source,
        } = spec;
        // 生产在订阅 RPC 之前先发 EventListen；缺 listen id 就无法路由事件帧。
        let Some(listen) = peer.listen.get(bridge).copied() else {
            return;
        };
        let topic = format!("{CONVERSATION_TOPIC_PREFIX}{session_id}");
        let logical = serde_json::json!({
            "topic": topic,
            "subscriptionId": CONVERSATION_SUBSCRIPTION,
            "fromSeq": 0,
            "toSeq": revision,
            "sentAt": 0,
            "payload": {
                "kind": "snapshot",
                "snapshot": synthetic_conversation_snapshot_with_model(
                    session_id,
                    revision,
                    pending_cards,
                    model,
                    queue,
                    running,
                    running_source,
                ),
            },
        });
        let wire = serde_json::json!({
            "wireVersion": V4_WIRE_PROTOCOL_VERSION,
            "kind": "complete",
            "deliveryKind": "initial",
            "logicalFrameId": format!("synthetic-logical-{revision}"),
            "logicalFrameOrdinal": revision,
            "topic": topic,
            "subscriptionId": CONVERSATION_SUBSCRIPTION,
            "frame": logical,
        });
        send_data(socket, peer.frame(bridge, encode_event_fire(listen, &wire))).await;
        // 快照水位前进：外部注入的下一帧从它 +1 起（宿主侧 revision 单调）。
        peer.revision = revision;
    }

    /// 处理一条入站 `rpc-frame`：解 header 记账 channel 方法，再按方法回 201。
    ///
    /// - `helloConversationV4` → `{"kind":"hello","protocolVersion":V4_WIRE_PROTOCOL_VERSION,"connectionId":...}`；
    /// - `initializeConversationV4` → `{}`；
    /// - `subscribeControllerV4` → 订阅 ack，并补一条 controller 任务索引快照（204）；
    /// - `subscribeConversationV4` → 订阅 ack，并补一条该会话的 conversation snapshot（204）；
    /// - `sendConversationCommandV4` → 解出信封记账，按 [`AckMode`] 回 ACK；
    /// - 其余 → 空 body（不猜业务语义）。
    async fn serve_rpc_frame(
        socket: &mut tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
        peer: &mut FakePeer,
        host: &FakeHostState,
        payload: &serde_json::Value,
    ) {
        let FakeHostState {
            workspace_path,
            log,
            commands,
            ack,
            pending_card,
            model_catalog,
            snapshot_model,
            handshake_client_id,
            strict_client_identity,
            command_fault,
            running,
            running_source,
            send_acks,
            queue_state,
            c01_dual,
            c01_hold_snapshot,
            c01_identity_mode,
        } = host;
        let bridge = payload
            .get("bridgeSessionId")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_owned();
        let Some(bytes) = payload
            .get("dataBase64")
            .and_then(|value| value.as_str())
            .and_then(|data| base64::engine::general_purpose::STANDARD.decode(data).ok())
        else {
            return;
        };
        let Some((message_type, id, _channel, method)) = request_head(&bytes) else {
            return;
        };
        match message_type {
            REQUEST_TYPE_PROMISE => {
                log.lock().expect("app 请求日志锁").push(method.clone());
                // 三轮 A：记录 clientHello 宣告的协议身份（官方以它为命令身份基准）。
                if method == AGENT_CLIENT_HELLO_METHOD {
                    if let Ok(message) = decode_channel(&bytes) {
                        if let Some(id) = message
                            .body
                            .get(0)
                            .and_then(|hello| hello.get("clientId"))
                            .and_then(|value| value.as_str())
                        {
                            *handshake_client_id.lock().expect("握手身份锁") = Some(id.to_owned());
                        }
                    }
                }
                let mut command_client_id: Option<String> = None;
                let mut send_envelope: Option<serde_json::Value> = None;
                if method == AGENT_SEND_COMMAND_METHOD {
                    // 只记录解出的命令信封（正文/身份都在里面），供断言「恰一帧、
                    // 正文原样离机、clientId 与握手身份一致」。
                    if let Ok(message) = decode_channel(&bytes) {
                        // body[0] = `{workspacePath, envelope}`（生产 CommandPort 适配层
                        // 产物）；协议身份在内层 envelope.clientId。
                        let wrapper = message.body.get(0).cloned().unwrap_or_default();
                        send_envelope = wrapper.get("envelope").cloned();
                        command_client_id = wrapper
                            .get("envelope")
                            .and_then(|envelope| envelope.get("clientId"))
                            .and_then(|value| value.as_str())
                            .map(str::to_owned);
                        commands.lock().expect("写命令日志锁").push(wrapper);
                    }
                }
                // 三轮 A：写命令的 202 fault 路径——注入 fault 或严格身份校验失败
                // （信封 clientId ≠ clientHello 身份）→ 官方语义 `fault.command.clientMismatch`。
                if method == AGENT_SEND_COMMAND_METHOD {
                    let injected = command_fault.lock().expect("fault 锁").clone();
                    let mismatch = *strict_client_identity.lock().expect("严格身份锁")
                        && handshake_client_id
                            .lock()
                            .expect("握手身份锁")
                            .as_deref()
                            .is_some_and(|handshake| {
                                command_client_id.as_deref() != Some(handshake)
                            });
                    let fault_code = injected
                        .or_else(|| mismatch.then(|| "fault.command.clientMismatch".to_owned()));
                    if let Some(code) = fault_code {
                        // 官方形态（三轮评审 P2-3 修正）：普通 Error 序列化后错误
                        // 标识在 `message`，**未必有 `code` 字段**——假体不得人为
                        // 添加生产者不会发的形状（那会掩盖测试与真实宿主的差异）。
                        let body = serde_json::json!({ "message": code });
                        let Ok(reply) = encode_promise_error_for_test(id, body) else {
                            return;
                        };
                        send_data(socket, peer.frame(&bridge, reply)).await;
                        return;
                    }
                }
                // 丢失业务 ACK：宿主已记录物理帧，但不宣布命令是否执行。
                if method == AGENT_SEND_COMMAND_METHOD
                    && *ack.lock().expect("ACK 模式锁") == AckMode::Dropped
                {
                    return;
                }
                // 假宿主对 stop 的真实语义：清掉前台执行，随后（ACK 后）用同一水位
                // 前进的会话快照宣告 control 空。生产 StopPort 的终态判据因此可被满足。
                if method == AGENT_SEND_COMMAND_METHOD
                    && send_envelope
                        .as_ref()
                        .and_then(|envelope| envelope.get("type"))
                        .and_then(serde_json::Value::as_str)
                        == Some(STOP_TYPE)
                {
                    *running.lock().expect("运行态锁") = None;
                    *running_source.lock().expect("运行源命令锁") = None;
                }
                let conversation_session = if method == AGENT_SUBSCRIBE_CONVERSATION_METHOD {
                    decode_channel(&bytes).ok().and_then(|message| {
                        message
                            .body
                            .get(0)
                            .and_then(|arg| arg.get("sessionId"))
                            .and_then(|value| value.as_str())
                            .map(str::to_owned)
                    })
                } else {
                    None
                };
                let controller_subscription =
                    if method == CONTROLLER_SUBSCRIBE_METHOD && c01_dual.load(Ordering::SeqCst) {
                        peer.c01_subscription_count += 1;
                        let id = format!("c01-controller-{}", peer.c01_subscription_count);
                        peer.c01_subscriptions.insert(bridge.clone(), id.clone());
                        peer.c01_cursor.insert(bridge.clone(), 0);
                        id
                    } else {
                        if method == CONTROLLER_SUBSCRIBE_METHOD {
                            peer.c01_subscriptions
                                .insert(bridge.clone(), CONTROLLER_SUBSCRIPTION.to_owned());
                            peer.c01_cursor.insert(bridge.clone(), 0);
                        }
                        CONTROLLER_SUBSCRIPTION.to_owned()
                    };
                let body = match method.as_str() {
                    AGENT_HELLO_METHOD => serde_json::json!({
                        "kind": "hello",
                        "protocolVersion": V4_WIRE_PROTOCOL_VERSION,
                        "connectionId": "conn-synthetic",
                    }),
                    AGENT_CLIENT_HELLO_METHOD => serde_json::json!({}),
                    CONTROLLER_SUBSCRIBE_METHOD => {
                        let epoch = if c01_identity_mode.load(Ordering::SeqCst) >= 20 {
                            "epoch-a"
                        } else {
                            "c01-global"
                        };
                        serde_json::json!({"ack": {"subscriptionId": controller_subscription, "mode":"snapshot", "logEpoch":epoch}})
                    }
                    AGENT_SUBSCRIBE_CONVERSATION_METHOD => {
                        serde_json::json!({"ack": {"subscriptionId": CONVERSATION_SUBSCRIPTION}})
                    }
                    AGENT_SEND_COMMAND_METHOD => {
                        // R0 §4：ACK 带 `result`（`inputAccepted`/`delivery`/`inputId`），
                        // `delivery` 是宿主 admission 的结论，`inputId` 回显发送 commandId。
                        let body = send_ack_body(
                            host,
                            *ack.lock().expect("ACK 模式锁"),
                            send_envelope.as_ref(),
                        );
                        send_acks
                            .lock()
                            .expect("send ACK 账本锁")
                            .push(body.clone());
                        body
                    }
                    // 外部评审 C1：目录读应答（None = 既有空应答，目录采不到）。
                    "getView" => model_catalog
                        .lock()
                        .expect("目录锁")
                        .clone()
                        .unwrap_or_else(|| serde_json::json!({})),
                    _ => serde_json::json!({}),
                };
                let Ok(reply) = encode_response_for_test(id, body) else {
                    return;
                };
                let official_fixture = c01_identity_mode.load(Ordering::SeqCst) >= 20;
                if method == CONTROLLER_SUBSCRIBE_METHOD
                    && c01_identity_mode.load(Ordering::SeqCst) == 21
                    && !c01_hold_snapshot.load(Ordering::SeqCst)
                {
                    if let Some(listen) = peer.listen.get(&bridge).copied() {
                        let event = c01_cursor_snapshot_event(&controller_subscription);
                        send_data(
                            socket,
                            peer.frame(&bridge, encode_event_fire(listen, &event)),
                        )
                        .await;
                    }
                }
                send_data(socket, peer.frame(&bridge, reply)).await;
                if method == CONTROLLER_SUBSCRIBE_METHOD {
                    if let Some(listen) = peer.listen.get(&bridge).copied() {
                        let workspace = peer
                            .c01_workspace
                            .get(&bridge)
                            .cloned()
                            .unwrap_or_else(|| workspace_path.to_string());
                        peer.c01_controllers
                            .insert(workspace.clone(), bridge.clone());
                        let mut tasks = Vec::new();
                        for task in [SYNTHETIC_TASK_ID, SYNTHETIC_TASK_ID_B] {
                            let mut row = c01_official_row(
                                workspace_path.as_ref(),
                                task,
                                "local",
                                "remote",
                                "c01-listing-identity",
                            );
                            row["address"]
                                .as_object_mut()
                                .unwrap()
                                .remove("sourceServerId");
                            row["address"]
                                .as_object_mut()
                                .unwrap()
                                .remove("remoteSessionId");
                            row["address"]
                                .as_object_mut()
                                .unwrap()
                                .remove("workspaceIdentity");
                            row["meta"]
                                .as_object_mut()
                                .unwrap()
                                .remove("workspaceIdentity");
                            tasks.push(row);
                        }
                        let snapshot = serde_json::json!({"kind":"snapshot","snapshot":{"protocolVersion":1,"logEpoch":"c01-global","tasks":tasks}});
                        if !c01_hold_snapshot.load(Ordering::SeqCst)
                            && c01_identity_mode.load(Ordering::SeqCst) != 21
                        {
                            if official_fixture {
                                let event = c01_cursor_snapshot_event(&controller_subscription);
                                send_data(
                                    socket,
                                    peer.frame(&bridge, encode_event_fire(listen, &event)),
                                )
                                .await;
                                return;
                            }
                            let mut snapshot = snapshot;
                            let identity_mode = c01_identity_mode.load(Ordering::SeqCst);
                            // mode 4：listing 显式声明 identity，但快照省略该字段
                            // （列表身份可兼容「节点不重复携带身份」的旧宿主）。
                            if identity_mode != 0 && identity_mode != 4 {
                                let identity = match identity_mode {
                                    1 => serde_json::json!("c01-wrong-identity"),
                                    3 => serde_json::json!("c01-other-workspace-key"),
                                    10 => serde_json::Value::Null,
                                    11 => serde_json::json!(42),
                                    12 => serde_json::json!({"unexpected":true}),
                                    _ => serde_json::json!("c01-listing-identity"),
                                };
                                snapshot["snapshot"]["tasks"][0]["address"]["workspaceIdentity"] =
                                    identity.clone();
                                snapshot["snapshot"]["tasks"][0]["meta"]["workspaceIdentity"] =
                                    identity;
                            }
                            let event = peer.controller_event(&bridge, snapshot);
                            send_data(
                                socket,
                                peer.frame(&bridge, encode_event_fire(listen, &event)),
                            )
                            .await;
                        }
                    }
                }
                if let Some(session_id) = conversation_session {
                    peer.conversation = Some(session_id.clone());
                    peer.conversation_bridge = Some(bridge.clone());
                    peer.conversation_bridges
                        .insert(session_id.clone(), bridge.clone());
                    // 初始快照的 pending 集合 = 测试注入的合成卡（未注入 = 空册）。
                    let cards = pending_card
                        .lock()
                        .expect("pending 卡锁")
                        .clone()
                        .map(|card| vec![card])
                        .unwrap_or_default();
                    // 运行态读成局部变量：锁不得跨 await 持有（future 必须 Send）。
                    let running_id = running.lock().expect("运行态锁").clone();
                    let running_source_id = running_source.lock().expect("运行源命令锁").clone();
                    let initial_queue = queue_state.lock().expect("队列状态锁").clone();
                    push_conversation_snapshot(
                        socket,
                        peer,
                        &bridge,
                        &session_id,
                        SnapshotSpec {
                            revision: 1,
                            pending_cards: &cards,
                            model: "synthetic-model-a",
                            queue: initial_queue.as_ref(),
                            running: running_id.as_deref(),
                            running_source: running_source_id.as_deref(),
                        },
                    )
                    .await;
                }
                // T9：Accepted ACK 后推一条 revision/seq 前进的会话快照（revision=2），
                // 模拟宿主吸收用户消息/答案后的会话状态推进。这**不是**探针消息——
                // 它既不由生产发出、也不携带任何额外文本，只是让假体作为「宿主状态」
                // 的真实形态来源给出 spec R4 确认判据要求的观察证据：
                // - send：revision 前进 + 日志头指纹前进 = 新用户消息可见；
                // - answer：宿主整体替换 pending 册（作答的卡撤下）+ revision 前进
                //   = 「目标卡撤下」判据（wait_host_cleared 与泵观察同源）。
                // rejected/malformed 的 ACK 不推（宿主状态未前进，确认窗只能到点
                // inconclusive）。未订阅会话 topic 的连接不推（无从谈起会话状态）。
                if method == AGENT_SEND_COMMAND_METHOD
                    && *ack.lock().expect("ACK 模式锁") == AckMode::Accepted
                {
                    if let Some(session_id) = peer.conversation.clone() {
                        // 会话快照走该会话桥的 listen id；经 rpc-frame 的 bridge 就是
                        // 会话桥（send/resolve 命令只在会话桥上发出）。
                        let model = snapshot_model
                            .lock()
                            .expect("快照模型锁")
                            .clone()
                            .unwrap_or_else(|| "synthetic-model-a".to_owned());
                        // R2：**宿主 admission** 决定是否入队（运行中 + 本次请求
                        // `requestedDelivery="queue"`），不是「收到 send 就入队」。
                        // 队列项身份由宿主派生（`queue_<commandId>`），正文/次序都
                        // 来自官方 state.queue，生产侧原样透传、绝不重算。
                        let admitted = send_envelope
                            .as_ref()
                            .filter(|envelope| admits_to_queue(host, Some(envelope)))
                            .map(queued_state_after_send);
                        let queue = match admitted {
                            Some(queue) => {
                                *queue_state.lock().expect("队列状态锁") = Some(queue.clone());
                                Some(queue)
                            }
                            // 非入队写命令不改变宿主队列：沿用最近一次宣告，
                            // 避免 ACK 跟进快照把队列误降级成 known=false。
                            None => queue_state.lock().expect("队列状态锁").clone(),
                        };
                        // 水位由宿主持有：ACK 跟进帧必须从当前水位 +1 起（外部注入的
                        // 运行态/队列帧已经把水位推进过，硬编码 2 会被去重丢弃）。
                        let revision = peer.revision.saturating_add(1);
                        let running_id = running.lock().expect("运行态锁").clone();
                        let running_source_id =
                            running_source.lock().expect("运行源命令锁").clone();
                        push_conversation_snapshot(
                            socket,
                            peer,
                            &bridge,
                            &session_id,
                            SnapshotSpec {
                                revision,
                                pending_cards: &[],
                                model: &model,
                                queue: queue.as_ref(),
                                running: running_id.as_deref(),
                                running_source: running_source_id.as_deref(),
                            },
                        )
                        .await;
                    }
                }
            }
            REQUEST_TYPE_EVENT_LISTEN => {
                // 事件推送按最近的 listen id 路由（controller / conversation 各一）。
                peer.listen.insert(bridge, id);
            }
            _ => {}
        }
    }

    /// 单条回环连接的假体出站账本：每桥物理 `seq`/`messageSeq` 与最近的 EventListen id。
    ///
    /// 官方组建器要求 `seq`/`messageSeq` **逐桥**严格递增，且每桥首帧必须是
    /// Initialize（seq=1 / messageSeq=1），因此计数按 `bridgeSessionId` 分开记。
    #[derive(Default)]
    struct FakePeer {
        seq: HashMap<String, u64>,
        message_seq: HashMap<String, u64>,
        /// bridgeSessionId → 最近一次 `EventListen` 的请求 id（事件推送按它路由）。
        listen: HashMap<String, u32>,
        /// 本连接上最近一次 `subscribeConversationV4` 的会话 id（send ACK 后的
        /// 跟进快照要推给它的 topic；未订阅过 = None，不推）。
        conversation: Option<String>,
        /// 该会话订阅所在的桥（外部注入队列帧时按它编 rpc-frame）。
        conversation_bridge: Option<String>,
        /// 本连接上全部已订阅会话 → 所在桥（多会话夹具按会话定向推进）。
        conversation_bridges: HashMap<String, String>,
        /// 已推过的最大快照水位（外部注入帧从它 +1 起）。
        revision: u64,
        c01_workspace: HashMap<String, String>,
        c01_controllers: HashMap<String, String>,
        c01_subscriptions: HashMap<String, String>,
        c01_cursor: HashMap<String, u64>,
        c01_subscription_count: u64,
        c01_split_second: Option<serde_json::Value>,
        c01_split_followup: Option<(String, serde_json::Value)>,
    }

    impl FakePeer {
        /// 正常控制器事件使用逐订阅游标；刻意制造缺口的注入不经过此方法。
        fn controller_event(
            &mut self,
            bridge: &str,
            mut payload: serde_json::Value,
        ) -> serde_json::Value {
            fn complete_row(row: &mut serde_json::Value) {
                if row.get("meta").is_some() {
                    return;
                }
                let Some(address) = row.get("address").cloned() else {
                    return;
                };
                let (Some(path), Some(task)) = (
                    address.get("workspacePath").and_then(|v| v.as_str()),
                    address.get("taskId").and_then(|v| v.as_str()),
                ) else {
                    return;
                };
                let mut complete = c01_official_row(path, task, "local", "remote", "placeholder");
                complete["address"] = address.clone();
                if let Some(identity) = address.get("workspaceIdentity") {
                    complete["meta"]["workspaceIdentity"] = identity.clone();
                } else {
                    complete["meta"]
                        .as_object_mut()
                        .unwrap()
                        .remove("workspaceIdentity");
                }
                *row = complete;
            }
            if let Some(tasks) = payload
                .get_mut("snapshot")
                .and_then(|v| v.get_mut("tasks"))
                .and_then(|v| v.as_array_mut())
            {
                for row in tasks {
                    complete_row(row);
                }
            }
            if let Some(deltas) = payload.get_mut("deltas").and_then(|v| v.as_array_mut()) {
                for delta in deltas {
                    if let Some(row) = delta.get_mut("task") {
                        complete_row(row);
                    }
                }
            }
            let subscription = self
                .c01_subscriptions
                .get(bridge)
                .cloned()
                .unwrap_or_else(|| CONTROLLER_SUBSCRIPTION.to_owned());
            let cursor = self.c01_cursor.entry(bridge.to_owned()).or_insert(0);
            let (from, to) = if payload.get("kind").and_then(|v| v.as_str()) == Some("snapshot") {
                if let Some(snapshot) = payload.get_mut("snapshot").and_then(|v| v.as_object_mut())
                {
                    snapshot
                        .entry("protocolVersion")
                        .or_insert(serde_json::json!(1));
                    snapshot
                        .entry("logEpoch")
                        .or_insert(serde_json::json!("c01-global"));
                }
                (0, *cursor)
            } else {
                let from = *cursor;
                *cursor += 1;
                (from, *cursor)
            };
            serde_json::json!({"wireVersion":V4_WIRE_PROTOCOL_VERSION,"topic":CONTROLLER_TASKS_INDEX_TOPIC,"subscriptionId":subscription,"logEpoch":"c01-global","fromSeq":from,"toSeq":to,"sentAt":0,"payload":payload})
        }

        /// 编码一条本桥的 rpc-frame（计数逐桥递增，首帧即 seq=1 / messageSeq=1）。
        fn frame(&mut self, bridge: &str, bytes: Vec<u8>) -> serde_json::Value {
            let seq = {
                let counter = self.seq.entry(bridge.to_owned()).or_insert(0);
                *counter += 1;
                *counter
            };
            let message_seq = {
                let counter = self.message_seq.entry(bridge.to_owned()).or_insert(0);
                *counter += 1;
                *counter
            };
            encode_frame(&RpcIdentity::new(bridge), seq, message_seq, &bytes)
                .expect("假体 rpc-frame 应可编码")
        }
    }

    /// 以 `data` 信封写一条业务回执/帧（`payload` 为业务载荷，非整帧）。
    async fn send_data(
        socket: &mut tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
        payload: serde_json::Value,
    ) {
        let frame = serde_json::json!({"type": "data", "payload": payload, "client_ts": 0});
        let _ = socket.send(Message::text(frame.to_string())).await;
    }

    /// 合成 listing 回执：回显 `requestId`，单 workspace（无 identity）。
    fn app_listing_reply(payload: &serde_json::Value, workspace_path: &str) -> serde_json::Value {
        serde_json::json!({
            "requestId": payload.get("requestId").cloned().unwrap_or_default(),
            "result": {
                "activeWorkspaceKey": "ws-synthetic",
                "workspaces": [{
                    "workspacePath": workspace_path,
                    "workspaceIdentity": null,
                }],
            },
        })
    }

    /// 合成 `workspace-bridge-ready`：回显 requestId / bridgeSessionId / workspaceKey。
    ///
    /// 请求未声明 `bridgeGeneration`/`recoveryId`，ready 也**不得**带这两个字段
    /// （生产对多余身份字段 fail-closed）。
    fn app_bridge_ready(payload: &serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "zcode_type": WORKSPACE_BRIDGE_READY,
            "requestId": payload.get("requestId").cloned().unwrap_or_default(),
            "bridgeSessionId": payload.get("bridgeSessionId").cloned().unwrap_or_default(),
            "workspaceKey": payload.get("workspaceKey").cloned().unwrap_or_default(),
        })
    }

    /// 假宿主跨连接共享的注入态/账本（每条连接克隆一份 Arc 句柄）。
    #[derive(Clone)]
    struct FakeHostState {
        workspace_path: Arc<str>,
        log: Arc<Mutex<Vec<String>>>,
        commands: Arc<Mutex<Vec<serde_json::Value>>>,
        ack: Arc<Mutex<AckMode>>,
        pending_card: Arc<Mutex<Option<serde_json::Value>>>,
        model_catalog: Arc<Mutex<Option<serde_json::Value>>>,
        /// P2 回归注入：后续会话快照（ACK 跟进帧）的 `config.model` 覆盖。
        /// None = 合成默认 `synthetic-model-a`。
        snapshot_model: Arc<Mutex<Option<String>>>,
        /// 三轮 A（协议身份）：clientHello 宣告的 clientId（官方宿主以它为后续
        /// 命令的身份基准）。None = 尚未握手。
        handshake_client_id: Arc<Mutex<Option<String>>>,
        /// 三轮 A：严格身份校验开关——开启后写命令信封 `clientId` ≠ 握手身份即回
        /// 202 `fault.command.clientMismatch`（模拟官方实际行为），而非无条件 ACK。
        strict_client_identity: Arc<Mutex<bool>>,
        /// 三轮 A：对写命令无条件回指定 fault code 的 202（本地错误分类用例）。
        command_fault: Arc<Mutex<Option<String>>>,
        /// R2：假宿主当前是否「会话在跑」——官方 `control.activeWorks` 里的前台
        /// `primaryTurn` 执行 id（`None` = 空闲）。快照的 `control` 与 send 的
        /// **admission**（运行中 + 本次请求 queue 才入队）都由它推出。
        running: Arc<Mutex<Option<String>>>,
        /// C02：与 `running` 同批 `activeWorks[]` 的 `sourceCommandId`（`None` =
        /// 有活动但**不可归因**）。官方该字段可选；C02 的未知前序正来自缺失形态。
        running_source: Arc<Mutex<Option<String>>>,
        /// R2：已回出的 send ACK body（断言 `result.inputId` 与发送 `commandId` 同源）。
        send_acks: Arc<Mutex<Vec<serde_json::Value>>>,
        /// 最近一次对外宣告的官方 `state.queue`（`None` = 不宣告队列）。
        queue_state: Arc<Mutex<Option<serde_json::Value>>>,
        c01_dual: Arc<std::sync::atomic::AtomicBool>,
        c01_hold_snapshot: Arc<std::sync::atomic::AtomicBool>,
        c01_identity_mode: Arc<AtomicUsize>,
    }

    /// 单条回环 WS 连接的握手/心跳应答（配对即刻完成）、app 请求分派与数据面回显。
    #[allow(clippy::too_many_arguments)]
    async fn serve_ws_handshake(
        conn_ordinal: usize,
        stream: tokio::net::TcpStream,
        echoes: Arc<AtomicUsize>,
        host: FakeHostState,
        mut queue_rx: tokio::sync::broadcast::Receiver<(Option<String>, serde_json::Value)>,
        mut turn_rx: tokio::sync::broadcast::Receiver<Option<(Option<String>, serde_json::Value)>>,
        mut close_rx: tokio::sync::broadcast::Receiver<()>,
        mut inject_rx: tokio::sync::broadcast::Receiver<serde_json::Value>,
        wire_seqs: Arc<Mutex<Vec<(String, u64, u64)>>>,
        conn_frames: ConnFrames,
    ) {
        let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
            return;
        };
        let mut device_sid: Option<String> = None;
        let mut peer = FakePeer::default();
        loop {
            // `drop_link()` 优先于继续读帧：从假体侧发 Close，生产 relay 观察到掉线。
            let frame = tokio::select! {
                biased;
                _ = close_rx.recv() => {
                    let _ = socket.close(None).await;
                    break;
                }
                // R2：外部注入的宿主队列推进 → 以「下一水位快照」下发（不是
                // 手推 SSE：手机看到的是生产投影对真实 conversation 帧的结果）。
                injected = queue_rx.recv() => {
                    if let Ok((target_session, queue)) = injected {
                        let resolved = match target_session {
                            Some(session_id) => peer
                                .conversation_bridges
                                .get(&session_id)
                                .map(|bridge| (session_id.clone(), bridge.clone())),
                            None => peer
                                .conversation
                                .clone()
                                .zip(peer.conversation_bridge.clone()),
                        };
                        if let Some((session_id, bridge)) = resolved {
                            let revision = peer.revision.saturating_add(1);
                            // z03：显式标记 `z03WithPending` 时把当前 `pending_card`
                            // 一并放进整份快照（真实宿主快照总带当时的未决卡）。
                            // 默认不带，既有夹具的队列推送行为不变。
                            let pending_cards: Vec<serde_json::Value> = if queue
                                .get("z03WithPending")
                                .and_then(serde_json::Value::as_bool)
                                == Some(true)
                            {
                                host.pending_card
                                    .lock()
                                    .expect("pending 卡锁")
                                    .clone()
                                    .into_iter()
                                    .collect()
                            } else {
                                Vec::new()
                            };
                            let queue = (!queue.is_null()).then_some(queue);
                            *host.queue_state.lock().expect("队列状态锁") = queue.clone();
                            let model = host
                                .snapshot_model
                                .lock()
                                .expect("快照模型锁")
                                .clone()
                                .unwrap_or_else(|| "synthetic-model-a".to_owned());
                            let running_id = host.running.lock().expect("运行态锁").clone();
                            let running_source_id =
                                host.running_source.lock().expect("运行源命令锁").clone();
                            push_conversation_snapshot(
                                &mut socket,
                                &mut peer,
                                &bridge,
                                &session_id,
                                SnapshotSpec {
                                    revision,
                                    pending_cards: &pending_cards,
                                    model: &model,
                                    queue: queue.as_ref(),
                                    running: running_id.as_deref(),
                                    running_source: running_source_id.as_deref(),
                                },
                            )
                            .await;
                        }
                    }
                    continue;
                }
                // C02：宿主宣告一回合终态 → 以官方 `deltas` 帧下发
                // `row.upserted(turnHeader)` + `state.updated`（real wire 形态）。
                // 生产投影只在这一帧水位前进且恰有一个终态行时产出
                // `executionTerminal`，绝不手推 SessionView。
                injected_turn = turn_rx.recv() => {
                    if let Ok(Some((target_session, turn))) = injected_turn {
                        let resolved = match target_session {
                            Some(session_id) => peer
                                .conversation_bridges
                                .get(&session_id)
                                .map(|bridge| (session_id.clone(), bridge.clone())),
                            None => peer
                                .conversation
                                .clone()
                                .zip(peer.conversation_bridge.clone()),
                        };
                        if let Some((session_id, bridge)) = resolved {
                            let Some(listen) = peer.listen.get(&bridge).copied() else {
                                continue;
                            };
                            let revision = peer.revision.saturating_add(1);
                            let from_seq = peer.revision;
                            let input_id = turn
                                .get("inputId")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or_default()
                                .to_owned();
                            let state = turn
                                .get("state")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or_default()
                                .to_owned();
                            let topic = format!("{CONVERSATION_TOPIC_PREFIX}{session_id}");
                            let logical = serde_json::json!({
                                "topic": topic,
                                "subscriptionId": CONVERSATION_SUBSCRIPTION,
                                "fromSeq": from_seq,
                                "toSeq": revision,
                                "sentAt": 0,
                                "payload": {
                                    "kind": "deltas",
                                    "deltas": [
                                        {
                                            "op": "row.upserted",
                                            "row": {
                                                "kind": "turnHeader",
                                                "sourceCommandId": input_id,
                                                "state": state,
                                            },
                                        },
                                        {
                                            "op": "state.updated",
                                            "patch": {
                                                "revision": revision,
                                                "control": {"activeWorks": []},
                                            },
                                        },
                                    ],
                                },
                            });
                            let wire = serde_json::json!({
                                "wireVersion": V4_WIRE_PROTOCOL_VERSION,
                                "kind": "complete",
                                "deliveryKind": "initial",
                                "logicalFrameId": format!("synthetic-turn-{revision}"),
                                "logicalFrameOrdinal": revision,
                                "topic": topic,
                                "subscriptionId": CONVERSATION_SUBSCRIPTION,
                                "frame": logical,
                            });
                            send_data(
                                &mut socket,
                                peer.frame(&bridge, encode_event_fire(listen, &wire)),
                            )
                            .await;
                            peer.revision = revision;
                        }
                    }
                    continue;
                }
                // 测试注入的入站 data 信封：按真实 relay 形态下发一次。
                injected_frame = inject_rx.recv() => {
                    if let Ok(payload) = injected_frame {
                        if let Some(op) = payload.get("c01_split_controller").and_then(|v| v.as_str()) {
                            if op == "second" {
                                if let Some(frame) = peer.c01_split_second.take() { send_data(&mut socket, frame).await; }
                                if let Some((source, data)) = peer.c01_split_followup.take() {
                                    let bridges: Vec<_> = peer.c01_controllers.values().filter(|bridge| *bridge != &source).cloned().collect();
                                    for bridge in bridges {
                                        if let Some(listen) = peer.listen.get(&bridge).copied() {
                                            let event = peer.controller_event(&bridge, data.clone());
                                            send_data(&mut socket, peer.frame(&bridge, encode_event_fire(listen, &event))).await;
                                        }
                                    }
                                }
                            } else {
                                let path = if op == "duplicate" { "/tmp/c01-workspace-b" } else { SYNTHETIC_WORKSPACE_PATH };
                                let bridge = peer.c01_controllers[path].clone();
                                let listen = peer.listen[&bridge];
                                let data = if op == "removed" {
                                    serde_json::json!({"kind":"deltas","deltas":[{"op":"task.removed","address":{"workspacePath":path,"taskId":SYNTHETIC_TASK_ID}}]})
                                } else {
                                    serde_json::json!({"kind":"deltas","deltas":[{"op":"task.upserted","task":{"address":{"workspacePath":path,"taskId":SYNTHETIC_TASK_ID}}}]})
                                };
                                peer.c01_split_followup = Some((bridge.clone(), data.clone()));
                                let event = peer.controller_event(&bridge, data);
                                let bytes = encode_event_fire(listen, &event);
                                let split = bytes.len() / 2;
                                let frame = peer.frame(&bridge, bytes.clone());
                                let mut first = frame.clone();
                                let mut second = frame;
                                let seq = first["seq"].as_u64().unwrap();
                                for (index, (part, chunk)) in [(&mut first, &bytes[..split]), (&mut second, &bytes[split..])].into_iter().enumerate() {
                                    part["seq"] = serde_json::json!(seq + index as u64);
                                    part["fragmentIndex"] = serde_json::json!(index);
                                    part["fragmentCount"] = serde_json::json!(2);
                                    part["messageBytes"] = serde_json::json!(bytes.len());
                                    part["checksum"]["value"] = serde_json::json!(super::super::codec::crc32_hex(&bytes));
                                    part["dataBase64"] = serde_json::json!(base64::engine::general_purpose::STANDARD.encode(chunk));
                                }
                                *peer.seq.get_mut(&bridge).unwrap() += 1;
                                peer.c01_split_second = Some(second);
                                send_data(&mut socket, first).await;
                            }
                            continue;
                        }
                        if let Some(spec) = payload.get("c01_cursor_frame") {
                            let bridges: Vec<_> = if spec.get("after_subscription").is_some() {
                                peer.c01_controllers.values().cloned().collect()
                            } else {
                                peer.c01_controllers.get(SYNTHETIC_WORKSPACE_PATH).cloned().into_iter().collect()
                            };
                            for bridge in bridges {
                                if let Some(listen) = peer.listen.get(&bridge).copied() {
                                    let subscription = peer.c01_subscriptions.get(&bridge).map(String::as_str).unwrap_or(CONTROLLER_SUBSCRIPTION);
                                    if let Some(previous_count) = spec.get("after_subscription").and_then(|v| v.as_u64()) {
                                        let ordinal = subscription.strip_prefix("c01-controller-").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
                                        if ordinal <= previous_count { continue; }
                                    }
                                    let event = serde_json::json!({"wireVersion":V4_WIRE_PROTOCOL_VERSION,"topic":CONTROLLER_TASKS_INDEX_TOPIC,"subscriptionId":subscription,"logEpoch":spec["epoch"],"fromSeq":spec["from"],"toSeq":spec["to"],"sentAt":0,"payload":spec["payload"]});
                                    let mut frame = peer.frame(&bridge, encode_event_fire(listen, &event));
                                    if spec.get("physical_gap_old_message").and_then(|v| v.as_bool()) == Some(true) {
                                        let seq = frame["seq"].as_u64().unwrap();
                                        let message_seq = frame["messageSeq"].as_u64().unwrap();
                                        assert!(message_seq > 1, "必须先有已接收的旧消息");
                                        frame["seq"] = serde_json::json!(seq + 1);
                                        frame["messageSeq"] = serde_json::json!(message_seq - 1);
                                        *peer.seq.get_mut(&bridge).unwrap() += 1;
                                    }
                                    send_data(&mut socket, frame).await;
                                }
                            }
                            continue;
                        }
                        if let Some(data) = payload.get("c01_global_index") {
                            let bridges: Vec<_> = peer.c01_controllers.values().cloned().collect();
                            for bridge in bridges {
                                if let Some(listen) = peer.listen.get(&bridge).copied() {
                                    let event = peer.controller_event(&bridge, data.clone());
                                    send_data(&mut socket, peer.frame(&bridge, encode_event_fire(listen, &event))).await;
                                }
                            }
                            continue;
                        }
                        if let Some(op) = payload.get("c01_controller").and_then(|v| v.as_str()) {
                            let path = if op == "duplicate" || op == "gap-b" || op == "restore-b" { "/tmp/c01-workspace-b" } else { SYNTHETIC_WORKSPACE_PATH };
                            if let Some(bridge) = peer.c01_controllers.get(path).cloned() {
                                if op == "gap" || op == "gap-b" {
                                    send_data(&mut socket, serde_json::json!({"zcode_type":"rpc-frame","bridgeSessionId":bridge,"dataBase64":""})).await;
                                } else if peer.listen.contains_key(&bridge) {
                                    let data = if op == "removed" || op == "restore-b" {
                                        serde_json::json!({"kind":"deltas","deltas":[{"op":"task.removed","address":{"workspacePath":path,"taskId":SYNTHETIC_TASK_ID}}]})
                                    } else if op == "duplicate" || op == "restore-a" {
                                        serde_json::json!({"kind":"deltas","deltas":[{"op":"task.upserted","task":{"address":{"workspacePath":path,"taskId":SYNTHETIC_TASK_ID}}}]})
                                    } else if op == "identity-same" || op == "identity-omitted" {
                                        // 同一任务行的身份形态：显式重复 listing 身份 / 省略。
                                        let mut address = serde_json::json!({
                                            "workspacePath": path,
                                            "taskId": SYNTHETIC_TASK_ID,
                                        });
                                        if op == "identity-same" {
                                            address["workspaceIdentity"] =
                                                serde_json::json!("c01-listing-identity");
                                        }
                                        serde_json::json!({"kind":"deltas","deltas":[{"op":"task.upserted","task":{"address":address}}]})
                                    } else if op == "snapshot-same" || op == "snapshot-omitted" {
                                        // 整体替换快照的两种身份形态：显式重复 listing 身份 / 省略。
                                        let mut head = serde_json::json!({
                                            "workspacePath": path,
                                            "taskId": SYNTHETIC_TASK_ID,
                                        });
                                        if op == "snapshot-same" {
                                            head["workspaceIdentity"] =
                                                serde_json::json!("c01-listing-identity");
                                        }
                                        serde_json::json!({"kind":"snapshot","snapshot":{"tasks":[
                                            {"address":head},
                                            {"address":{"workspacePath":path,"taskId":SYNTHETIC_TASK_ID_B}},
                                        ]}})
                                    } else if op == "identity-conflict" {
                                        serde_json::json!({"kind":"deltas","deltas":[{"op":"task.upserted","task":{"address":{"workspacePath":path,"taskId":SYNTHETIC_TASK_ID,"workspaceIdentity":"c01-wrong-identity"}}}]})
                                    } else if op == "remove-wrong-identity" {
                                        serde_json::json!({"kind":"deltas","deltas":[{"op":"task.removed","address":{"workspacePath":path,"taskId":SYNTHETIC_TASK_ID,"workspaceIdentity":"c01-wrong-identity"}}]})
                                    } else if op == "invalid-identity-upsert" || op == "invalid-identity-removed" {
                                        let identity = payload.get("identity").cloned().unwrap_or(serde_json::Value::Null);
                                        let address = serde_json::json!({"workspacePath":path,"taskId":SYNTHETIC_TASK_ID,"workspaceIdentity":identity});
                                        if op == "invalid-identity-upsert" {
                                            serde_json::json!({"kind":"deltas","deltas":[{"op":"task.upserted","task":{"address":address}}]})
                                        } else {
                                            serde_json::json!({"kind":"deltas","deltas":[{"op":"task.removed","address":address}]})
                                        }
                                    } else if op == "unknown-kind" {
                                        serde_json::json!({"kind":"future-kind"})
                                    } else if op == "malformed-snapshot" {
                                        serde_json::json!({"kind":"snapshot","snapshot":{"tasks":"invalid"}})
                                    } else if op == "malformed-delta" {
                                        serde_json::json!({"kind":"deltas","deltas":"invalid"})
                                    } else {
                                        continue;
                                    };
                                    // WindowController 的每条订阅看到同一窗口索引；故障载荷保持原样，头部仍使用各自游标。
                                    let bridges: Vec<_> = peer.c01_controllers.values().cloned().collect();
                                    for destination in bridges {
                                        if let Some(destination_listen) = peer.listen.get(&destination).copied() {
                                            let event = peer.controller_event(&destination, data.clone());
                                            send_data(&mut socket, peer.frame(&destination, encode_event_fire(destination_listen, &event))).await;
                                        }
                                    }
                                }
                            }
                            continue;
                        }
                        let envelope = serde_json::json!({
                            "type": "data",
                            "payload": payload,
                            "client_ts": 0,
                        });
                        let _ = socket.send(Message::text(envelope.to_string())).await;
                    }
                    continue;
                }
                frame = socket.next() => frame,
            };
            let Some(frame) = frame else {
                break;
            };
            let Ok(frame) = frame else {
                break;
            };
            // 文本帧保留原文用于回显；解析不了的帧一律忽略（与官方客户端一致）。
            let (value, raw_text) = match frame {
                Message::Close(_) => break,
                Message::Text(text) => (
                    serde_json::from_str::<serde_json::Value>(text.as_str()).ok(),
                    Some(text),
                ),
                Message::Binary(bytes) => (
                    serde_json::from_slice::<serde_json::Value>(bytes.as_ref()).ok(),
                    None,
                ),
                _ => (None, None),
            };
            let Some(value) = value else {
                continue;
            };
            // 握手完成后的 app 业务请求：`rpc-frame` 解方法名并逐条回 201；
            // bootstrap/workspace-list 回合成 listing；workspace-bridge-open 回 ready
            // 并紧接着推该桥的 Initialize(200)（官方在 200 之前不发任何请求）。
            if device_sid.is_some() {
                if let Some(payload) = app_payload(&value) {
                    let zcode_type = payload.get("zcode_type").and_then(|kind| kind.as_str());
                    if zcode_type == Some("rpc-frame") {
                        // C01：按真实到达顺序记下生产桥写出的每帧物理序号。
                        // 被写前拒绝的帧根本到不了假体，这份账本就是出站序列权威观测。
                        if let (Some(bridge), Some(seq), Some(message_seq)) = (
                            payload
                                .get("bridgeSessionId")
                                .and_then(serde_json::Value::as_str),
                            payload.get("seq").and_then(serde_json::Value::as_u64),
                            payload
                                .get("messageSeq")
                                .and_then(serde_json::Value::as_u64),
                        ) {
                            wire_seqs.lock().expect("序号日志锁").push((
                                bridge.to_owned(),
                                seq,
                                message_seq,
                            ));
                            // 按连接序号归账：旧连接上排队的帧只可能出现在旧序号下。
                            let method = payload
                                .get("dataBase64")
                                .and_then(serde_json::Value::as_str)
                                .and_then(|data| {
                                    base64::engine::general_purpose::STANDARD.decode(data).ok()
                                })
                                .and_then(|bytes| {
                                    request_head(&bytes).map(|(_, _, _, method)| method)
                                });
                            conn_frames.lock().expect("连接帧日志锁").push((
                                conn_ordinal,
                                bridge.to_owned(),
                                method,
                                seq,
                                message_seq,
                            ));
                        }
                        serve_rpc_frame(&mut socket, &mut peer, &host, payload).await;
                        continue;
                    }
                    if let Some(zcode_type) = zcode_type {
                        host.log
                            .lock()
                            .expect("app 请求日志锁")
                            .push(zcode_type.to_owned());
                        let reply = match zcode_type {
                            BOOTSTRAP_REQUEST | WORKSPACE_LIST_REQUEST => {
                                let mut listing = app_listing_reply(payload, &host.workspace_path);
                                let identity_mode = host.c01_identity_mode.load(Ordering::SeqCst);
                                if (identity_mode != 0 && identity_mode != 3 && identity_mode < 10)
                                    || identity_mode >= 20
                                {
                                    listing["result"]["workspaces"][0]["workspaceIdentity"] =
                                        serde_json::json!("c01-listing-identity");
                                }
                                if host.c01_dual.load(Ordering::SeqCst) {
                                    let other_identity = if identity_mode == 3 {
                                        serde_json::json!("c01-other-workspace-key")
                                    } else {
                                        serde_json::Value::Null
                                    };
                                    listing["result"]["workspaces"].as_array_mut().unwrap().push(serde_json::json!({"workspacePath":"/tmp/c01-workspace-b","workspaceIdentity":other_identity}));
                                }
                                Some(listing)
                            }
                            WORKSPACE_BRIDGE_OPEN => Some(app_bridge_ready(payload)),
                            _ => None,
                        };
                        if let Some(reply) = reply {
                            send_data(&mut socket, reply).await;
                            if zcode_type == WORKSPACE_BRIDGE_OPEN {
                                let bridge = payload
                                    .get("bridgeSessionId")
                                    .and_then(|value| value.as_str())
                                    .unwrap_or_default();
                                if let Some(workspace) =
                                    payload.get("workspaceKey").and_then(|v| v.as_str())
                                {
                                    let path = match workspace {
                                        "c01-listing-identity" => SYNTHETIC_WORKSPACE_PATH,
                                        "c01-other-workspace-key" => "/tmp/c01-workspace-b",
                                        _ => workspace,
                                    };
                                    peer.c01_workspace
                                        .insert(bridge.to_owned(), path.to_owned());
                                }
                                let initialize = peer.frame(bridge, INITIALIZE_BYTES.to_vec());
                                send_data(&mut socket, initialize).await;
                            }
                        }
                        continue;
                    }
                }
            }
            match value.get("type").and_then(|kind| kind.as_str()) {
                // 只认首个 auth_init：重复帧不再回 ack（官方只在 authenticating 态消费）。
                Some("auth_init") if device_sid.is_none() => {
                    let sid = value
                        .get("device_sid")
                        .and_then(|sid| sid.as_str())
                        .unwrap_or_default()
                        .to_string();
                    device_sid = Some(sid.clone());
                    let ack = serde_json::json!({
                        "type": "auth_ack",
                        "device_sid": sid,
                        "pair_status": "matched",
                    });
                    let _ = socket.send(Message::text(ack.to_string())).await;
                }
                Some("pair_status_query") => {
                    let ack = serde_json::json!({
                        "type": "pair_status_ack",
                        "device_sid": device_sid.clone().unwrap_or_default(),
                        "pair_status": "matched",
                    });
                    let _ = socket.send(Message::text(ack.to_string())).await;
                }
                // 握手完成后其余 JSON 文本帧（数据面 `data`）原样回显一次：
                // 不改写 payload、不重复回显，供生产入站路径解析后上报 `RelayEvent::Data`。
                Some(_) if device_sid.is_some() => {
                    if let Some(text) = raw_text {
                        echoes.fetch_add(1, Ordering::SeqCst);
                        let _ = socket.send(Message::text(text)).await;
                    }
                }
                _ => {}
            }
        }
    }

    /// 回环测试 HTTP 客户端：显式禁用系统代理（macOS 系统代理会把 127.0.0.1 也转发出去）。
    fn loopback_http() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端")
    }

    /// 走一次完整回环授权（BigModel 通道），返回已持有内存 JWT 的 `AuthService`。
    ///
    /// `open` 只做「交给系统浏览器」的替身：从授权 URL 解析回环 redirect 与 state，
    /// 再异步 GET 投递合成 code（真实浏览器在终端外的等价动作）。
    async fn authorized_service(
        fake: &FakeOfficialHttp,
        http: &reqwest::Client,
    ) -> Arc<AuthService> {
        authorized_service_with_store(fake, http, None).await
    }

    /// 同上，但授权成功的 JWT 会经 `store` 持久化（凭据复用用例的唯一差异点）：
    /// 生产 `AuthService` 在 `authorize` 成功后写系统存储，恢复时不再走 OAuth。
    async fn authorized_service_with_store(
        fake: &FakeOfficialHttp,
        http: &reqwest::Client,
        store: Option<Arc<MemoryCredentialStore>>,
    ) -> Arc<AuthService> {
        let mut service =
            AuthService::with_endpoints(http.clone(), fake.origin.clone(), fake.origin.clone());
        if let Some(store) = store {
            service = service.with_credential_store(store);
        }
        let auth = Arc::new(service);
        let open: OpenAuthorize = Arc::new({
            let http = http.clone();
            move |url: String| -> ZResult<()> {
                let parsed = reqwest::Url::parse(&url).expect("授权 URL 应可解析");
                let params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
                let redirect = params
                    .get("redirect")
                    .or_else(|| params.get("redirect_uri"))
                    .expect("授权 URL 必带回环 redirect")
                    .clone();
                let state = params.get("state").expect("授权 URL 必带 state").clone();
                let client = http.clone();
                tokio::spawn(async move {
                    let callback = format!("{redirect}?state={state}&code=synthetic");
                    let _ = client.get(callback).send().await;
                });
                Ok(())
            }
        });

        let authorized = tokio::time::timeout(
            Duration::from_secs(10),
            auth.authorize(OAuthProvider::Bigmodel, open),
        )
        .await;
        match authorized {
            Ok(Ok(())) => {}
            Ok(Err(err)) => panic!("授权应成功，实际 {}", err.code),
            Err(_) => panic!("授权未在时限内完成"),
        }
        auth
    }

    /// 真实回环 HTTP 全链：授权回调 → 交换 JWT → 终端 token。
    #[tokio::test]
    async fn loopback_http_auth_and_terminal_token() {
        let fake = FakeOfficialHttp::start().await;
        // 显式禁用系统代理：macOS 系统代理会把 127.0.0.1 也转发出去（与本域行为无关）
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端");
        let auth = authorized_service(&fake, &http).await;

        // 生产 `terminal_token` 先校验 JWT 的 payload `exp`，再带上它请求回环端点。
        let token = match auth.terminal_token().await {
            Ok(token) => token,
            Err(err) => panic!("终端 token 应可取，实际 {}", err.code),
        };
        assert_eq!(token.value, SYNTHETIC_TERMINAL_TOKEN);
        assert_eq!(token.expires_in, SYNTHETIC_EXPIRES_IN);
    }

    /// 真实回环 WS 配对全链：真实 [`AuthService`]（回环 HTTP 取 terminal token）+
    /// 真实 [`RelayClient`]（回环 WS 升级与 `auth_init`→`auth_ack` 握手）。
    ///
    /// 端点源按生产客户端的期望注入 `ws://127.0.0.1:<port>`，`/api/v1/remote/ws2` 路径、
    /// `token`/`mid` 查询参数与帧编码全部由生产代码拼装。配对后为 `Paired`；
    /// 假体只接受了一条 socket；显式 `disconnect` 后生产侧零自动重连。
    #[tokio::test]
    async fn loopback_ws_pairs_real_relay() {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端");
        let auth = authorized_service(&fake, &http).await;

        // 授权已落内存：先确认生产 `terminal_token` 可用（connect 内部还会现取新 token）。
        let token = match auth.terminal_token().await {
            Ok(token) => token,
            Err(err) => panic!("终端 token 应可取，实际 {}", err.code),
        };
        assert_eq!(token.value, SYNTHETIC_TERMINAL_TOKEN);

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("回环 WS 端口应可绑定");
        let ws = spawn_ws_handshake(listener);

        let (events_tx, _events_rx) = mpsc::channel(8);
        let client = RelayClient::with_endpoint(auth, events_tx, ws.origin.clone());

        let paired = tokio::time::timeout(
            Duration::from_secs(10),
            client.connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            }),
        )
        .await
        .expect("connect 未在时限内完成")
        .expect("真实回环 relay 应配对成功");
        assert_eq!(
            paired.state,
            ConnectionState::Paired,
            "握手完成后应为 Paired"
        );
        assert_eq!(ws.accepted(), 1, "一次 connect 只允许一条 socket");

        // 显式断开：生产无自动重连，断开后不得再开第二条 socket。
        client.disconnect().await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(ws.accepted(), 1, "显式断开后不得自动重连");
    }

    /// 真实回环 WS 数据往返：真实 [`AuthService`] + 真实 [`RelayClient`]（配对成功）后，
    /// [`RelayClient::send_data`] 写出的 `data` 帧被假体**原样回显一次**，生产入站路径
    /// 解析后以 [`RelayEvent::Data`] 上报同一 JSON 载荷（无改写、无重复）。
    ///
    /// 覆盖「写帧 → 回环 → 入站解析 → 事件上报」整条数据面，不只验证写成功。
    #[tokio::test]
    async fn loopback_ws_round_trips_relay_data() {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端");
        let auth = authorized_service(&fake, &http).await;

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("回环 WS 端口应可绑定");
        let ws = spawn_ws_handshake(listener);

        let (events_tx, mut events_rx) = mpsc::channel(8);
        let client = RelayClient::with_endpoint(auth, events_tx, ws.origin.clone());

        let paired = tokio::time::timeout(
            Duration::from_secs(10),
            client.connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            }),
        )
        .await
        .expect("connect 未在时限内完成")
        .expect("真实回环 relay 应配对成功");
        assert_eq!(paired.state, ConnectionState::Paired, "数据面要求已配对");

        let probe = serde_json::json!({ "probe": "synthetic" });
        tokio::time::timeout(Duration::from_secs(5), client.send_data(probe.clone()))
            .await
            .expect("send_data 未在时限内完成")
            .expect("已配对连接应接受 data 帧");

        // 事件流前面还有 connecting/paired 状态事件：只取第一条 Data 作为往返结果。
        let round_tripped = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match events_rx.recv().await {
                    Some(RelayEvent::Data(payload)) => return payload,
                    Some(RelayEvent::State(_)) => continue,
                    None => panic!("事件通道在收到 Data 前关闭"),
                }
            }
        })
        .await
        .expect("Data 事件未在时限内到达");

        assert_eq!(
            round_tripped, probe,
            "回环载荷必须原样回到 RelayEvent::Data"
        );
        assert_eq!(ws.echoes(), 1, "一条 data 帧只允许一次回显");
    }

    /// 回环配对 + 桥装配：真实 [`AuthService`]（回环 HTTP 取 token）+ 真实
    /// [`RelayClient`]（回环 WS 配对）+ 真实 [`BridgeManager`]（默认生产时序）。
    ///
    /// 事件通道兼作生产事件泵的输入：`Data` 逐条转给桥（状态事件忽略）。
    /// 返回的假体句柄必须由调用方持有（Drop 即中止回环 WS 服务）。
    async fn paired_bridge_over_loopback() -> (
        FakeWsHandshake,
        Arc<BridgeManager>,
        tokio::task::JoinHandle<()>,
    ) {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端");
        let auth = authorized_service(&fake, &http).await;

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("回环 WS 端口应可绑定");
        let ws = spawn_ws_handshake(listener);

        let (events_tx, mut events_rx) = mpsc::channel(32);
        let relay = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        let paired = tokio::time::timeout(
            Duration::from_secs(10),
            relay.connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            }),
        )
        .await
        .expect("connect 未在时限内完成")
        .expect("真实回环 relay 应配对成功");
        assert_eq!(paired.state, ConnectionState::Paired, "桥要求已配对");

        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pump = {
            let bridge = bridge.clone();
            let pending = relay.test_inbound_counter();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        pending.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })
        };
        (ws, bridge, pump)
    }

    /// 真实回环 relay 上的桥 bootstrap 全链。
    ///
    /// 假体按 `zcode_type` 应答：`bootstrap-request` / `workspace-list-request` 回
    /// 合成 listing（`/tmp/travel`），`workspace-bridge-open` 回 ready 并推 Initialize。
    /// 出站日志前三条 `bootstrap-request → workspace-list-request → workspace-bridge-open`
    /// 的**顺序**证明：生产桥真的解析了假体回的合成 workspace，并接着在**同一条真实
    /// relay 连接**上发下一条请求（不是假体自导自演）。
    #[tokio::test]
    async fn bridge_bootstrap_runs_over_real_loopback_relay() {
        let (ws, bridge, pump) = paired_bridge_over_loopback().await;

        let bound =
            tokio::time::timeout(Duration::from_secs(5), bridge.bind(&synthetic_target())).await;
        assert!(
            matches!(bound, Ok(Ok(_))),
            "ready/Initialize 齐备后 bind 应在窗口内完成"
        );
        pump.abort();

        let log = ws.log();
        assert_eq!(
            log.iter()
                .take(3)
                .map(String::as_str)
                .collect::<Vec<&str>>(),
            vec![
                BOOTSTRAP_REQUEST,
                WORKSPACE_LIST_REQUEST,
                WORKSPACE_BRIDGE_OPEN
            ],
            "生产桥必须按 bootstrap → listing → 开桥 的顺序发出请求"
        );
        assert_eq!(ws.accepted(), 1, "整条 bootstrap 只需一条 relay 连接");
    }

    /// 真实回环 relay 上的 ready → Initialize → hello happy path（T8.1）。
    ///
    /// 假体在 `workspace-bridge-open` 后回 `workspace-bridge-ready`（只回显请求声明过的
    /// 身份），并紧接着推该桥的 `Initialize(200)`（每桥首帧 seq=1 / messageSeq=1）；
    /// 之后对生产发出的每条 rpc-frame 解码 channel 方法并回 201。本测试断言的是**正向
    /// 路径**：ready 回显被生产接受；收到 `Initialize(200)` 后，生产在**同一条真实
    /// relay 连接**上发出 `helloConversationV4` / `initializeConversationV4`，并订阅
    /// controller 与 conversation 两条 topic。
    ///
    /// **本测试不证明**「等 200」这道门真的起作用：去掉该门后生产是否会提前发帧、
    /// 或行为是否失败，属于负向门测试，留 Task 12；此处只覆盖门存在时的 happy path。
    #[tokio::test]
    async fn bridge_ready_initialize_hello_over_loopback_relay() {
        let (ws, bridge, pump) = paired_bridge_over_loopback().await;

        let bound =
            tokio::time::timeout(Duration::from_secs(5), bridge.bind(&synthetic_target())).await;
        match bound {
            Ok(Ok(target)) => assert_eq!(target.session_id, SYNTHETIC_TASK_ID),
            Ok(Err(error)) => panic!("bind 应完成，实际 {}", error.code),
            Err(_) => panic!("bind 未在 5s 内完成"),
        }
        pump.abort();

        let log = ws.log();
        assert!(
            log.iter()
                .any(|method| method.as_str() == AGENT_HELLO_METHOD),
            "helloConversationV4 必须经真实 relay 走通：{log:?}"
        );
        assert!(
            log.iter()
                .any(|method| method.as_str() == AGENT_CLIENT_HELLO_METHOD),
            "initializeConversationV4 必须经真实 relay 走通：{log:?}"
        );
        assert!(
            log.iter()
                .any(|method| method.as_str() == CONTROLLER_SUBSCRIBE_METHOD),
            "subscribeControllerV4 必须经真实 relay 发出：{log:?}"
        );
        assert!(
            log.iter()
                .any(|method| method.as_str() == AGENT_SUBSCRIBE_CONVERSATION_METHOD),
            "subscribeConversationV4 必须经真实 relay 发出：{log:?}"
        );
        // 枚举桥 + 会话桥各开一次（两次 ready/Initialize 都被生产接受）。
        assert_eq!(
            log.iter()
                .filter(|zcode_type| zcode_type.as_str() == WORKSPACE_BRIDGE_OPEN)
                .count(),
            2,
            "枚举桥与会话桥各需一次 workspace-bridge-open：{log:?}"
        );
        assert_eq!(
            ws.accepted(),
            1,
            "整条 ready/Initialize/hello 只需一条 relay 连接"
        );
    }

    /// 假体任务索引里的唯一目标（与 `SYNTHETIC_TASK_ID` 精确相等）。
    fn synthetic_target() -> TargetKey {
        TargetKey {
            session_id: SYNTHETIC_TASK_ID.into(),
        }
    }

    // =======================================================================
    // T8.1 全链：真实生产组件 × 回环假官方（任务 12）
    // =======================================================================

    /// 已配对设备 cookie（设备身份只来自配对门，绝不来自请求体）。
    const COOKIE: &str = "mam_device=dev-e2e";
    /// 与 cookie 对应的设备 id。
    const DEVICE_ID: &str = "dev-e2e";
    /// 合成官方链接（只用于 Hub 解析 `sid`；relay 端点由假体注入，零真实网络）。
    const SYNTH_URL: &str = "https://zcode.z.ai/remote/v4?sid=synthetic-full-chain";
    /// 成功用例的 actionId（同 id 重放必须命中同一账本行）。
    const ACTION_ID: &str = "act-full-1";
    /// 合成正文（审计只记字数，绝不落正文）。
    const SEND_TEXT: &str = "合成正文：全链发送";
    /// 首答腿的合成 pending 卡 id（与宿主 pendingInteractions 的 interactionId 精确相等）。
    const ANSWER_INTERACTION_ID: &str = "int_synthetic_answer_0001";
    /// 首答腿的合成题干（宿主原值；build_user_answer 以它为 answer 键）。
    const ANSWER_QUESTION_TEXT: &str = "合成问答：这个任务接下来要做什么？";
    /// 首答腿的合成选项 value（宿主原值；绝不回传 label）。
    const ANSWER_OPTION_VALUE: &str = "opt-continue";

    /// 合成 AskUserQuestion 单选卡（形状钉 `pending.rs` 解析的官方 wire 形态；
    /// 全合成值，不读真实宿主数据）。
    fn synthetic_user_input_card() -> serde_json::Value {
        serde_json::json!({
            "interactionId": ANSWER_INTERACTION_ID,
            "kind": "userInput",
            "anchorRowId": 7,
            "createdAt": 1_700_000_000_500u64,
            "payload": {
                "kind": "userInput",
                "prompt": "synthetic: pick one",
                "toolCallId": "call_synthetic_answer_0001",
                "toolName": "AskUserQuestion",
                "questions": [{
                    "header": "下一步",
                    "question": ANSWER_QUESTION_TEXT,
                    "multiSelect": false,
                    "options": [
                        {"value": ANSWER_OPTION_VALUE, "label": "继续实现"},
                        {"value": "opt-test-first", "label": "先写测试"},
                    ],
                }],
            },
        })
    }

    /// 首答腿的动作体（官方 tagged answer；单选回传宿主原值）。
    fn answer_body(action_id: &str, generation: u64) -> serde_json::Value {
        serde_json::json!({
            "actionId": action_id,
            "action": {
                "kind": "answer",
                "sessionId": SYNTHETIC_TASK_ID,
                "generation": generation,
                "interactionId": ANSWER_INTERACTION_ID,
                "answers": [{
                    "questionText": ANSWER_QUESTION_TEXT,
                    "selectedValues": [ANSWER_OPTION_VALUE],
                    "freeText": null,
                }],
            },
        })
    }

    type SharedConn = Arc<Mutex<Connection>>;

    fn shared_conn() -> SharedConn {
        let conn = Connection::open_in_memory().expect("打开内存库");
        let _ = schema::init(&conn);
        migration::migrate(&conn).expect("迁移");
        Arc::new(Mutex::new(conn))
    }

    /// 合成已配对设备 + 已保存的官方链接（同一内存库，与生产三方共享）。
    fn seed(conn: &SharedConn) {
        DeviceStore::Owned(conn.clone()).with(|c| {
            persist_device(
                c,
                &NewDevice {
                    id: DEVICE_ID.to_owned(),
                    name: "iPhone".into(),
                    ua: format!("ua-{DEVICE_ID}"),
                    origin_ip: format!("127.0.0.1#{DEVICE_ID}"),
                    via: "lan".into(),
                    paired_at: chrono::Utc::now().timestamp_millis(),
                },
            )
            .expect("seed device");
            set_config(c, SYNTH_URL).expect("保存合成链接");
        });
    }

    /// 三轮 C：项目目录可注入的合成 ZCode 会话（附件上传一致性闸的扫描快照侧）。
    fn zcode_session_with_project(project_path: &str) -> Session {
        Session {
            id: SYNTHETIC_TASK_ID.into(),
            agent_type: AgentType::ZCode,
            project_name: "zcode-full-chain".into(),
            project_path: project_path.to_owned(),
            title: None,
            git_branch: None,
            github_url: None,
            status: SessionStatus::Idle,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: "2026-10-27T00:00:00Z".into(),
            pid: 4242,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: ProcessForm::Cli,
            jump_supported: false,
            unread: false,
            turn_termination: crate::session::TurnTermination::Unknown,
            unread_turned_green_at_ms: None,
            dsh_instance_id: None,
            dsh_subagent: None,
        }
    }

    /// 记录型注入器：本文件的所有动作都必须走官方 relay；任何终端注入都是回归。
    #[derive(Default)]
    struct RecordingInjector {
        calls: Mutex<Vec<String>>,
    }

    impl RecordingInjector {
        fn calls(&self) -> usize {
            self.calls.lock().expect("注入器日志锁").len()
        }
    }

    impl Injector for RecordingInjector {
        fn locate_and_inject(&self, pid: u32, text: &str) -> Result<(), String> {
            self.calls
                .lock()
                .expect("注入器日志锁")
                .push(format!("inject:{pid}:{text}"));
            Ok(())
        }

        fn locate_and_send_key_inner(&self, pid: u32, key: &str) -> Result<(), String> {
            self.calls
                .lock()
                .expect("注入器日志锁")
                .push(format!("key:{pid}:{key}"));
            Ok(())
        }
    }

    /// 移动端 `RemoteState` 夹具（字段照抄 `tests/zcode_control_remote.rs` 的桩形态）：
    /// 内存库 + 单 ZCode 会话快照 + 空隐藏集合；`set_zcode_hub` 后 router 才走真实 Hub。
    fn remote_state(
        conn: &SharedConn,
        hub: Arc<ZcodeHub>,
        injector: Arc<RecordingInjector>,
    ) -> Arc<RemoteState> {
        remote_state_with_project(conn, hub, injector, SYNTHETIC_WORKSPACE_PATH)
    }

    /// 三轮 C：扫描快照的项目目录可注入——与桥绑定的 `SYNTHETIC_WORKSPACE_PATH`
    /// 不一致时驱动附件上传的 `workspace_mismatch` 409 闸。
    fn remote_state_with_project(
        conn: &SharedConn,
        hub: Arc<ZcodeHub>,
        injector: Arc<RecordingInjector>,
        project_path: &str,
    ) -> Arc<RemoteState> {
        let mut state = {
            let sessions = vec![zcode_session_with_project(project_path)];
            let display_sessions = sessions.clone();
            let fresh_sessions = sessions.clone();
            let store = DeviceStore::Owned(conn.clone());
            Arc::new(RemoteState {
                ui_config_source: Box::new(|| None),
                subagent_source: std::collections::HashMap::new(),
                subagent_message_source: std::collections::HashMap::new(),
                capability_table: new_table(),
                session_source: Box::new(move || SessionsResponse {
                    total_count: display_sessions.len(),
                    sessions: display_sessions.clone(),
                    waiting_count: 0,
                }),
                board_snapshot_source: None,
                fresh_session_snapshot: Box::new(move |_| {
                    crate::adapter::scan_bus::FreshSnapshot::from(SessionsResponse {
                        total_count: fresh_sessions.len(),
                        sessions: fresh_sessions.clone(),
                        waiting_count: 0,
                    })
                }),
                pairing_counter: Box::new(Vec::new),
                board_hidden_ids: Box::new(Vec::new),
                board_hidden_hide: Arc::new(|_| 0usize),
                board_hidden_unhide: Arc::new(|_| 0usize),
                unread_mark_read: Arc::new(|_, _, _| ()),
                session_close: Arc::new(|_| Ok(())),
                store: store.clone(),
                host_source: Box::new(|| {
                    // C04 / C-1：确认类写端点（含附件上传）要求已核对 hostId；
                    // 夹具提供稳定合成身份，与 server.rs 测试夹具同形。
                    serde_json::json!({
                        "host": { "hostId": "test-host-stable", "name": "test-host", "platform": "macos", "version": "0.0.0-test" },
                        "enabledTools": ["zcode"]
                    })
                }),
                confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
                message_source: Box::new(|_, _, _| Err("测试桩：无内容".to_string())),
                path_source: Box::new(|_, _, _| (Vec::new(), false)),
                watcher_tx: tokio::sync::broadcast::channel(64).0,
                sse_registry: Arc::new(SseRegistry::default()),
                max_devices_source: Box::new(|| 3),
                pin_limiter: Mutex::new(PinRateLimiter::new()),
                global_pin_limiter: Mutex::new(PinRateLimiter::global()),
                pin_source: Box::new(|| Some("1234".to_string())),
                now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
                via_hosts_source: Box::new(|| None),
                rate_bucket_channels_source: Box::new(Vec::new),
                home_source: Box::new(|| None),
                injector: injector.clone(),
                opencode_native: std::sync::Arc::new(
                    crate::services::opencode_native::NativeHub::new(
                        crate::remote::pairing::DeviceStore::global(),
                    ),
                ),
                resume_spawner: Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
                create_hub: Arc::new(CreateTaskHub::stub()),
                archive_source: Box::new(Vec::new),
                archive_delete: Arc::new(|_: Option<&crate::database::ArchiveDeleteTarget>| 0usize),
                confirm_probe: Arc::new(|_, _, _| true),
                dialog_probe: Arc::new(|_, _| None),
                screen_probe: Arc::new(|_, _| None),
                codex_control: Arc::new(CodexControlHub::disabled_with_store(store)),
                desktop_language: Default::default(),
                dsh_control: crate::services::dsh_control::disabled_arc(),
                dsh_auto_adapt_source: std::sync::Arc::new(
                    crate::services::dsh_control::production::dsh_auto_adapt_enabled,
                ),
                dsh_console_mount: None,
                dsh_console_upstream_source: None,
            })
        };
        state.set_zcode_hub(hub);
        // 三轮 C：注入扫描快照的项目目录（Arc 独占期内替换，pub 字段直写）。
        let owned = std::sync::Arc::get_mut(&mut state).expect("state 独占");
        let project = project_path.to_owned();
        owned.session_source = Box::new(move || SessionsResponse {
            total_count: 1,
            sessions: vec![zcode_session_with_project(&project)],
            waiting_count: 0,
        });
        state
    }

    fn get_req(uri: &str) -> axum::http::Request<axum::body::Body> {
        axum::http::Request::builder()
            .method("GET")
            .uri(uri)
            .header("cookie", COOKIE)
            .body(axum::body::Body::empty())
            .expect("GET 请求")
    }

    fn action_req(body: &serde_json::Value) -> axum::http::Request<axum::body::Body> {
        axum::http::Request::builder()
            .method("POST")
            .uri("/m/api/v1/zcode/actions")
            .header("cookie", COOKIE)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .expect("POST 请求")
    }

    async fn body_json(resp: axum::http::Response<axum::body::Body>) -> serde_json::Value {
        let bytes = resp
            .into_body()
            .collect()
            .await
            .expect("响应体可读")
            .to_bytes();
        serde_json::from_slice(&bytes).expect("响应体必须是 JSON")
    }

    async fn get_json(app: &axum::Router, uri: &str) -> (StatusCode, serde_json::Value) {
        let resp = app.clone().oneshot(get_req(uri)).await.expect("请求应完成");
        let status = resp.status();
        (status, body_json(resp).await)
    }

    async fn post_action(
        app: &axum::Router,
        body: &serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let resp = app
            .clone()
            .oneshot(action_req(body))
            .await
            .expect("请求应完成");
        let status = resp.status();
        (status, body_json(resp).await)
    }

    async fn post_queue(
        app: &axum::Router,
        action: &str,
        body: &serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let req = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/m/api/v1/zcode/local-queue/{action}"))
            .header("cookie", COOKIE)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .expect("queue POST 请求");
        let resp = app.clone().oneshot(req).await.expect("请求应完成");
        let status = resp.status();
        (status, body_json(resp).await)
    }

    /// 读一帧 SSE（2s 超时；流结束返回 None）。与既有 `/zcode/events` 测试同一读法。
    async fn next_sse_frame(stream: &mut axum::body::BodyDataStream) -> Option<String> {
        let next = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .expect("SSE 帧读取超时");
        next.map(|chunk| String::from_utf8(chunk.expect("SSE 帧读取失败").to_vec()).expect("UTF-8"))
    }

    /// 从一帧 SSE 文本里取 `data:` 行并解析成 JSON。
    fn sse_data(frame: &str) -> serde_json::Value {
        let data = frame
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .unwrap_or_else(|| panic!("SSE 帧必须带 data 行：{frame:?}"));
        serde_json::from_str(data)
            .unwrap_or_else(|error| panic!("SSE data 必须是 JSON（{error}）：{frame:?}"))
    }

    /// 等一条指定事件名的 SSE 帧（跳过 keep-alive 与其它事件），返回事件体。
    async fn await_sse_event(
        stream: &mut axum::body::BodyDataStream,
        name: &str,
        accept: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let Some(frame) = next_sse_frame(stream).await else {
                panic!("SSE 流在等待 {name} 事件时结束");
            };
            let Some(event) = frame.lines().find_map(|line| line.strip_prefix("event: ")) else {
                continue;
            };
            if event != name {
                continue;
            }
            let data = sse_data(&frame);
            if accept(&data) {
                return data;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "等待 SSE {name} 事件超时"
            );
        }
    }

    /// 轮询等待（20ms 间隔、5s 上限；只等真实事件落定，不代替断言）。
    async fn wait_until(mut done: impl FnMut() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(tokio::time::Instant::now() < deadline, "等待状态落定超时");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn ledger_rows(store: &DeviceStore) -> i64 {
        store.with(|c| {
            c.query_row("SELECT COUNT(*) FROM zcode_actions", [], |r| r.get(0))
                .expect("zcode_actions 可读")
        })
    }

    fn ledger_state(store: &DeviceStore, action_id: &str) -> String {
        store.with(|c| {
            c.query_row(
                "SELECT state FROM zcode_actions WHERE action_id = ?1",
                [action_id],
                |r| r.get(0),
            )
            .expect("zcode_actions 行必须存在")
        })
    }

    /// 能力账本某行状态（T9 确认流转断言用；行不存在 = 测试失败）。
    /// 外部评审 P1-3：schema 形状指纹进 key 后，测试按 `platform|build|protocol|`
    /// 前缀匹配账本行（不再硬编码指纹哈希；前缀仍精确钉住 build+protocol）。
    fn ledger_key_prefix(build: &str) -> String {
        format!("{}|{}|3|", std::env::consts::OS, build)
    }

    fn capability_ledger_state(store: &DeviceStore, key_prefix: &str, capability: &str) -> String {
        store.with(|c| {
            c.query_row(
                "SELECT state FROM zcode_capability_evidence \
                 WHERE key LIKE ?1 || '%' AND capability = ?2",
                rusqlite::params![key_prefix, capability],
                |r| r.get::<_, String>(0),
            )
            .expect("zcode_capability_evidence 行必须存在")
        })
    }

    /// 能力账本某行判据词（confirmed 行必带结构化判据标识）。
    fn capability_ledger_evidence(
        store: &DeviceStore,
        key_prefix: &str,
        capability: &str,
    ) -> String {
        store.with(|c| {
            c.query_row(
                "SELECT evidence FROM zcode_capability_evidence \
                 WHERE key LIKE ?1 || '%' AND capability = ?2",
                rusqlite::params![key_prefix, capability],
                |r| r.get::<_, String>(0),
            )
            .expect("zcode_capability_evidence 行必须存在")
        })
    }

    fn audit_rows(store: &DeviceStore, action: &str, result: &str) -> i64 {
        store.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM write_audit WHERE action = ?1 AND result = ?2",
                rusqlite::params![action, result],
                |r| r.get(0),
            )
            .expect("write_audit 可读")
        })
    }

    fn audit_summaries(store: &DeviceStore) -> Vec<String> {
        store.with(|c| {
            let mut stmt = c
                .prepare("SELECT summary FROM write_audit WHERE action = 'zcode_send' ORDER BY id")
                .expect("write_audit 可读");
            let rows = stmt.query_map([], |r| r.get(0)).expect("write_audit 可读");
            rows.map(|row| row.expect("write_audit 行可读")).collect()
        })
    }

    /// 测试策略：只开 `send`（其余七项保持生产默认全关）；生产默认矩阵不受影响。
    fn send_policy() -> CapabilityView {
        CapabilityView {
            send: CapabilityFlag {
                enabled: true,
                reason_code: None,
            },
            ..CapabilityView::default()
        }
    }

    /// 全链装配：回环假官方（OAuth token / terminal token / relay WS / bridge RPC）
    /// + 生产 AuthService（真实 OAuth 回调）→ 生产 RelayClient → 生产 BridgeManager →
    ///   生产 CommandSender → 生产 ZcodeHub → 生产事件泵。端点之外零替身。
    struct Chain {
        /// 回环假官方 HTTP 服务：Drop 即停止（保活到用例结束）。
        _fake: FakeOfficialHttp,
        ws: FakeWsHandshake,
        /// 已授权的真实 AuthService（两个 Hub 共用；避免二次 OAuth）。
        auth: Arc<AuthService>,
        conn: SharedConn,
        store: DeviceStore,
        hub: Arc<ZcodeHub>,
        injector: Arc<RecordingInjector>,
        /// **C-2**：生产 bridge 句柄（与 Hub 内部同一实例），供首次接纳边界
        /// 测试注入失效请求/资格钩子；不替换任何生产判据。
        bridge_manager: Arc<BridgeManager>,
    }

    async fn full_chain(policy: CapabilityView) -> Chain {
        full_chain_with_workspace(policy, SYNTHETIC_WORKSPACE_PATH).await
    }

    async fn full_chain_with_workspace(policy: CapabilityView, workspace_path: &str) -> Chain {
        let fake = FakeOfficialHttp::start().await;
        // 显式禁用系统代理（macOS 系统代理会把 127.0.0.1 也转发出去）。
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端");
        // 真实 OAuth：等回环回调 → 交换账号 JWT（只入内存）→ terminal token 端点。
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("回环 WS 端口应可绑定");
        let ws = spawn_ws_handshake_with_workspace(listener, workspace_path);

        let conn = shared_conn();
        seed(&conn);
        let store = DeviceStore::Owned(conn.clone());
        let (parts, events, lag) =
            PartsBackend::production_test(store.clone(), auth.clone(), ws.origin.clone());
        let bridge = parts.pump_bridge();
        let bridge_manager = parts.bridge_handle();
        let backend: Arc<dyn HubBackend> = Arc::new(parts);
        let hub = Arc::new(ZcodeHub::with_pump_and_lag(
            store.clone(),
            backend,
            policy,
            events,
            bridge,
            lag,
        ));
        // 真实 AuthService 已持有回环 OAuth 拿到的 JWT：只镜像 `authorize` 成功后的
        // Hub 状态（不第二次 OAuth、不等第二次回调）。
        hub.mark_authorized_for_test();
        let connected = tokio::time::timeout(Duration::from_secs(10), hub.connect())
            .await
            .expect("connect 未在时限内完成")
            .expect("真实回环 relay 应配对成功");
        assert_eq!(
            connected.state,
            ConnectionState::Paired,
            "connect 后必须已配对"
        );
        Chain {
            _fake: fake,
            ws,
            auth,
            conn,
            store,
            hub,
            injector: Arc::new(RecordingInjector::default()),
            bridge_manager,
        }
    }

    /// T9 全链装配（resolver 驱动形态）：与 [`full_chain`] 同一回环假官方 + 生产组件，
    /// 但 Hub 用**生产同源**的 capability resolver 策略源与确认账本（不注入静态矩阵，
    /// 与生产 `ZcodeHub::new` 同一拼法），宿主 build 探针由调用方注入——未知 build
    /// 用例的确定性来源（真实探针读本机 plist，跨机器/跨时间不可复现）。
    async fn resolver_chain(host_build: HostBuildProbe) -> Chain {
        resolver_chain_with_workspace(host_build, SYNTHETIC_WORKSPACE_PATH).await
    }

    async fn resolver_chain_with_workspace(
        host_build: HostBuildProbe,
        workspace_path: &str,
    ) -> Chain {
        let fake = FakeOfficialHttp::start().await;
        // 显式禁用系统代理（macOS 系统代理会把 127.0.0.1 也转发出去）。
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端");
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("回环 WS 端口应可绑定");
        let ws = spawn_ws_handshake_with_workspace(listener, workspace_path);

        let conn = shared_conn();
        seed(&conn);
        let store = DeviceStore::Owned(conn.clone());
        let (parts, events, lag) = PartsBackend::production_test_with_host_build(
            store.clone(),
            auth.clone(),
            ws.origin.clone(),
            host_build,
        );
        let bridge = parts.pump_bridge();
        let bridge_manager = parts.bridge_handle();
        let policy_source = parts.policy_source();
        let ledger = parts.capability_ledger();
        let backend: Arc<dyn HubBackend> = Arc::new(parts);
        let hub = Arc::new(ZcodeHub::with_pump_policy_source_and_confirmation(
            store.clone(),
            backend,
            policy_source,
            events,
            bridge,
            lag,
            ledger,
        ));
        // 真实 AuthService 已持有回环 OAuth 拿到的 JWT：只镜像 `authorize` 成功后的
        // Hub 状态（不第二次 OAuth、不等第二次回调）。
        hub.mark_authorized_for_test();
        let connected = tokio::time::timeout(Duration::from_secs(10), hub.connect())
            .await
            .expect("connect 未在时限内完成")
            .expect("真实回环 relay 应配对成功");
        assert_eq!(
            connected.state,
            ConnectionState::Paired,
            "connect 后必须已配对"
        );
        Chain {
            _fake: fake,
            ws,
            auth,
            conn,
            store,
            hub,
            injector: Arc::new(RecordingInjector::default()),
            bridge_manager,
        }
    }

    /// 在同一回环假官方 + 同一内存库上再装一台生产 Hub（能力闸对照用）。
    async fn second_hub(chain: &Chain, policy: CapabilityView) -> Arc<ZcodeHub> {
        let (parts, events, lag) = PartsBackend::production_test(
            chain.store.clone(),
            chain.auth.clone(),
            chain.ws.origin.clone(),
        );
        let bridge = parts.pump_bridge();
        let backend: Arc<dyn HubBackend> = Arc::new(parts);
        let hub = Arc::new(ZcodeHub::with_pump_and_lag(
            chain.store.clone(),
            backend,
            policy,
            events,
            bridge,
            lag,
        ));
        hub.mark_authorized_for_test();
        let connected = tokio::time::timeout(Duration::from_secs(10), hub.connect())
            .await
            .expect("connect 未在时限内完成")
            .expect("真实回环 relay 应配对成功");
        assert_eq!(
            connected.state,
            ConnectionState::Paired,
            "第二台 Hub 也应配对"
        );
        hub
    }

    /// 「整进程重启」共享世界：同一个回环假官方、同一个 WS 假体、同一个合成库、
    /// 同一个 fake 系统凭据存储。每次模拟新进程只**重新构造** `AuthService`/`ZcodeHub`，
    /// 绝不复用已授权的 AuthService，也不用 `mark_authorized_for_test` 冒充恢复。
    struct PersistentWorld {
        fake: FakeOfficialHttp,
        ws: FakeWsHandshake,
        conn: SharedConn,
        vault: Arc<MemoryCredentialStore>,
    }

    impl PersistentWorld {
        async fn start() -> Self {
            let fake = FakeOfficialHttp::start().await;
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .expect("回环 WS 端口应可绑定");
            let ws = spawn_ws_handshake(listener);
            let conn = shared_conn();
            seed(&conn);
            // 自动连接门：远程总开关开启 + 链接已保存（auto 意图缺键 = true）。
            DeviceStore::Owned(conn.clone()).with(|c| {
                try_set_setting_conn(c, KEY_ENABLED, "true").expect("开启远程总开关");
            });
            Self {
                fake,
                ws,
                conn,
                vault: Arc::new(MemoryCredentialStore::new()),
            }
        }

        fn store(&self) -> DeviceStore {
            DeviceStore::Owned(self.conn.clone())
        }

        /// 新进程的 AuthService：只共享 fake 系统存储，不共享内存 JWT/epoch/取消态。
        fn new_auth(&self) -> Arc<AuthService> {
            let auth = AuthService::with_endpoints(
                loopback_http(),
                self.fake.origin.clone(),
                self.fake.origin.clone(),
            )
            .with_credential_store(self.vault.clone());
            Arc::new(auth)
        }

        /// 新进程的 Hub：真实生产组件（Relay/Bridge/CommandSender + 事件泵），
        /// 只把回环端点注入 relay；不使用 `mark_authorized_for_test`。
        fn new_hub(&self, auth: Arc<AuthService>, policy: CapabilityView) -> Arc<ZcodeHub> {
            let (parts, events, lag) =
                PartsBackend::production_test(self.store(), auth, self.ws.origin.clone());
            let bridge = parts.pump_bridge();
            let backend: Arc<dyn HubBackend> = Arc::new(parts);
            Arc::new(ZcodeHub::with_pump_and_lag(
                self.store(),
                backend,
                policy,
                events,
                bridge,
                lag,
            ))
        }

        /// 首次进程：真实回环 OAuth 恰一次（JWT 落 fake 持久存储）→ 既有自动连接 worker。
        async fn oauth_and_auto_connect(
            &self,
            policy: CapabilityView,
        ) -> (Arc<AuthService>, Arc<ZcodeHub>) {
            let auth = authorized_service_with_store(
                &self.fake,
                &loopback_http(),
                Some(self.vault.clone()),
            )
            .await;
            let hub = self.new_hub(auth.clone(), policy);
            hub.start_auto_connect();
            wait_paired(&hub).await;
            (auth, hub)
        }

        /// 重启后的进程：先做启动恢复（读 fake 持久存储，绝不 OAuth），再启动自动连接。
        async fn restart(
            &self,
            policy: CapabilityView,
        ) -> (AuthStatus, Arc<AuthService>, Arc<ZcodeHub>) {
            let auth = self.new_auth();
            let hub = self.new_hub(auth.clone(), policy);
            let status = hub.restore_authorization().await;
            hub.start_auto_connect();
            (status, auth, hub)
        }
    }

    /// 等到自动连接 worker 把真实回环 relay 配对完成。
    async fn wait_paired(hub: &ZcodeHub) {
        wait_until(|| hub.connection().state == ConnectionState::Paired).await;
    }

    /// 经移动端真实 `GET /zcode/session` 触发 bind/订阅，并等到投影就绪。
    ///
    /// 不手工 bind、不手推快照：就绪只来自假体在订阅 ACK 后推送的真实会话快照。
    async fn bind_and_wait_ready(app: &axum::Router, session_id: &str) -> serde_json::Value {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let (status, body) = get_json(
                app,
                &format!("/m/api/v1/zcode/session?sessionId={session_id}"),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "会话投影 GET 必须可读：{body}");
            if body["ready"].as_bool() == Some(true) {
                return body;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "会话投影未在时限内就绪：{body}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn send_body(action_id: &str, generation: u64, text: &str) -> serde_json::Value {
        serde_json::json!({
            "actionId": action_id,
            "action": {
                "kind": "send",
                "sessionId": SYNTHETIC_TASK_ID,
                "generation": generation,
                "text": text,
            },
        })
    }

    /// T8.1 全链成功用例：send / receipt / audit / SSE 全部经生产路径。
    ///
    /// 流程 = 假官方 HTTP(Token) → 真实 AuthService → 假官方 WS → 真实 RelayClient →
    /// codec → 真实 BridgeManager → 真实 CommandSender → 真实 ZcodeHub → 真实事件泵 →
    /// `RemoteState`/router（真实 axum 路由 + 配对 gate）→ SSE/HTTP。
    ///
    /// 断言面：
    /// 1. SSE 首帧 `snapshot` = paired（真实连接视图）；随后 `GET session` 触发真实
    ///    bind/订阅，假体推真实会话快照后投影 `ready=true`，并观察到真实 Hub 广播的
    ///    `session` SSE 帧（非手工推送）；
    /// 2. POST send 经真实 HTTP → Hub → CommandSender，假官方 WS **恰一帧**
    ///    `sendConversationCommandV4`（正文原样、clientId 来自配对门）；
    /// 3. 回执 `accepted`；`zcode_actions` 恰一行 accepted；`write_audit` started +
    ///    accepted 各一行且摘要不含正文；SSE 收到真实 `action` 帧；
    /// 4. 假体侧断链后同 actionId 重放：逐字段相同回执、零新帧/零新审计/零新行。
    #[tokio::test]
    async fn offline_queue_activates_existing_relay_after_pairing() {
        use crate::services::zcode_control::local_queue::{
            service::{QueueRuntimeGate, ZcodeQueueService},
            store::SqlLocalQueueStore,
            types::{EnqueueCommand, QueueActor, QueueDraft},
        };
        use std::sync::atomic::AtomicBool;
        struct Gate(AtomicBool);
        impl QueueRuntimeGate for Gate {
            fn remote_enabled(&self) -> bool {
                self.0.load(Ordering::SeqCst)
            }
            fn device_valid(&self, _: &str) -> bool {
                true
            }
            fn shutting_down(&self) -> bool {
                false
            }
        }
        let chain = full_chain(send_policy()).await;
        chain
            .store
            .with(|c| try_set_setting_conn(c, KEY_ENABLED, "true").unwrap());
        let gate = Arc::new(Gate(AtomicBool::new(false)));
        let svc = Arc::new(ZcodeQueueService::new(
            SqlLocalQueueStore::new(chain.store.clone()),
            chain.hub.clone(),
            gate.clone(),
        ));
        let listing_before = chain
            .ws
            .log()
            .iter()
            .filter(|entry| entry.as_str() == WORKSPACE_LIST_REQUEST)
            .count();
        let connections_before = chain.ws.accepted();
        svc.enqueue(EnqueueCommand {
            request_id: "offline-B".into(),
            actor: QueueActor {
                device_id: DEVICE_ID.into(),
                device_name: "iPhone".into(),
            },
            session_id: SYNTHETIC_TASK_ID.into(),
            workspace_path: SYNTHETIC_WORKSPACE_PATH.into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "B".into(),
                attachments: vec![],
            },
            prepared: super::super::command::PreparedSend::from_stored("B".into()).unwrap(),
            edited_from: None,
        })
        .await
        .unwrap();
        svc.start();
        assert!(chain.ws.commands().is_empty());
        assert_eq!(
            chain
                .ws
                .log()
                .iter()
                .filter(|entry| entry.as_str() == WORKSPACE_LIST_REQUEST)
                .count(),
            listing_before
        );
        gate.0.store(true, Ordering::SeqCst);
        assert!(
            svc.flush_one(&synthetic_target()).await.is_err(),
            "unbound cached read must wait for activation"
        );
        assert_eq!(
            chain
                .ws
                .log()
                .iter()
                .filter(|entry| entry.as_str() == WORKSPACE_LIST_REQUEST)
                .count(),
            listing_before
        );
        svc.on_connected().await;
        assert!(
            chain
                .ws
                .log()
                .iter()
                .filter(|entry| entry.as_str() == WORKSPACE_LIST_REQUEST)
                .count()
                > listing_before,
            "paired activation must establish the existing relay subscription"
        );
        let app = router(remote_state(
            &chain.conn,
            chain.hub.clone(),
            chain.injector.clone(),
        ));
        bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;
        chain
            .ws
            .push_queue(Some(serde_json::json!({"items":[],"autoDrain":true})));
        let view = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(v) = chain.hub.session(&synthetic_target()).await {
                    if v.ready && v.queue.known && v.queue.paused == Some(false) {
                        break v;
                    }
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("synthetic subscription must be ready");
        svc.on_session(&view);
        let key = TargetKey {
            session_id: SYNTHETIC_TASK_ID.into(),
        };
        let actor = QueueActor {
            device_id: DEVICE_ID.into(),
            device_name: "iPhone".into(),
        };
        // **D24 / C-3**：无快照入队不是「已证无前序」。连接激活只恢复订阅，
        // 不构成任何前序终态证据——消息必须保持待发、零出站。
        for _ in 0..3 {
            svc.flush_one(&synthetic_target()).await.unwrap();
        }
        assert!(
            chain.ws.commands().is_empty(),
            "no-trusted-snapshot enqueue must stay queued after activation"
        );
        assert_eq!(
            queued_evidence(&chain.store, SYNTHETIC_TASK_ID),
            vec!["unknown:no_trusted_snapshot".to_owned()],
            "无快照入队必须持久为 unknown:no_trusted_snapshot"
        );
        let queue_store = svc.store();
        let queued = queue_store.view(&actor, &key).unwrap();
        assert!(!queued.auto_drain, "无证入队不得自动排水");
        assert_eq!(
            queued.pause_reason.as_deref(),
            Some("previous_turn_unknown"),
            "无证入队必须留下如实的暂停原因"
        );
        // 显式人工核对后才允许派发：仍复用既有 relay，且恰一帧。
        svc.resume(&actor, &key, "z03-offline-review", queued.version)
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if !chain.ws.commands().is_empty() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("人工核对后离线项才可派发");
        assert_eq!(chain.ws.commands().len(), 1);
        assert_eq!(chain.ws.commands()[0]["envelope"]["payload"]["text"], "B");
        assert_eq!(
            chain.ws.accepted(),
            connections_before,
            "activation must reuse existing relay"
        );
        svc.shutdown();
    }
    /// C02：**未知前序**在宿主 idle 时仍是零帧（旧夹具的错误期待已拆出）。
    ///
    /// 时序与生产一致：宿主 A 先运行（`activeWorks` 不带 `sourceCommandId`）→ 首次
    /// 排 B、C → A 只剩 idle（`running = None`、`activeWorks` 空、`autoDrain` 真）。
    /// 无任何 `turnHeader` 终态，所以 B/C 的 `predecessor_evidence` 保持
    /// `unknown:unattributed_active`，**不得**出站。
    #[tokio::test]
    async fn local_queue_unknown_predecessor_stays_zero_frames_when_idle() {
        use crate::services::zcode_control::local_queue::{
            service::{QueueRuntimeGate, ZcodeQueueService},
            store::SqlLocalQueueStore,
        };
        struct Gate;
        impl QueueRuntimeGate for Gate {
            fn remote_enabled(&self) -> bool {
                true
            }
            fn device_valid(&self, _: &str) -> bool {
                true
            }
            fn shutting_down(&self) -> bool {
                false
            }
        }
        let chain = full_chain(send_policy()).await;
        chain
            .store
            .with(|c| try_set_setting_conn(c, KEY_ENABLED, "true").unwrap());
        let app = router(remote_state(
            &chain.conn,
            chain.hub.clone(),
            chain.injector.clone(),
        ));
        bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;
        chain.ws.begin_running("A-execution");
        wait_control_running(&chain).await;
        let svc = ZcodeQueueService::new(
            SqlLocalQueueStore::new(chain.store.clone()),
            chain.hub.clone(),
            Arc::new(Gate),
        );
        enqueue_b_c(&svc).await;
        svc.flush_one(&synthetic_target()).await.unwrap();
        assert!(
            chain.ws.commands().is_empty(),
            "busy A must emit zero upstream frames"
        );
        assert_eq!(
            queued_evidence(&chain.store, SYNTHETIC_TASK_ID),
            vec!["unknown:unattributed_active".to_owned(); 2],
            "不可归因运行态必须持久记为 unknown:unattributed_active"
        );

        // 宿主进入 idle：`running = None`、空活动列表、`autoDrain` 真。
        // 没有任何可归因自然成功终态 → B/C 必须仍为零帧。
        *chain.ws.running.lock().unwrap() = None;
        chain
            .ws
            .push_queue(Some(serde_json::json!({"items":[],"autoDrain":true})));
        wait_idle(&chain).await;
        for _ in 0..3 {
            svc.flush_one(&synthetic_target()).await.unwrap();
        }
        assert!(
            chain.ws.commands().is_empty(),
            "idle 不是可归因自然成功，未知前序必须零帧"
        );
        assert_eq!(
            queued_evidence(&chain.store, SYNTHETIC_TASK_ID),
            vec!["unknown:unattributed_active".to_owned(); 2],
            "idle 不得改写 unknown 证据"
        );
        assert_eq!(
            queued_texts(&chain.store, SYNTHETIC_TASK_ID),
            vec!["B".to_owned(), "C".to_owned()],
            "B 仍是队首、C 不动"
        );

        // 无关 X 的成功同样不能释放。
        chain
            .ws
            .turn_completed("unrelated-X-input", "completedSuccess");
        wait_terminal_visible(&chain, "unrelated-X-input").await;
        svc.flush_one(&synthetic_target()).await.unwrap();
        assert!(
            chain.ws.commands().is_empty(),
            "无关 X 的成功不得释放未归因前序"
        );
        assert_eq!(
            queued_evidence(&chain.store, SYNTHETIC_TASK_ID),
            vec!["unknown:unattributed_active".to_owned(); 2]
        );

        // A 失败 / 取消（非自然成功）也不能释放。
        for state in ["failed", "completedInterrupted"] {
            chain.ws.turn_completed("A-execution", state);
            wait_terminal_visible(&chain, "A-execution").await;
            svc.flush_one(&synthetic_target()).await.unwrap();
            assert!(
                chain.ws.commands().is_empty(),
                "{state} 不是自然成功，不得释放未知前序"
            );
        }
        // A 审批中（未决交互在场、仍无终态）也不能释放。
        chain.ws.begin_running("A-execution");
        wait_control_running(&chain).await;
        assert!(
            chain.hub.session(&synthetic_target()).await.is_ok(),
            "审批中的宿主仍可读投影"
        );
        svc.flush_one(&synthetic_target()).await.unwrap();
        assert!(chain.ws.commands().is_empty(), "A 审批中不得派发 B/C");

        // 断链：宿主离线期间同样零帧（不因链路事件伪造终态）。
        chain.ws.drop_link();
        wait_until(|| chain.hub.connection().state == ConnectionState::Offline).await;
        for _ in 0..2 {
            let _ = svc.flush_one(&synthetic_target()).await;
        }
        assert!(chain.ws.commands().is_empty(), "断链期间不得派发 B/C");
        assert_eq!(
            queued_evidence(&chain.store, SYNTHETIC_TASK_ID),
            vec!["unknown:unattributed_active".to_owned(); 2],
            "整段负向证据都不得改写持久 unknown 标记"
        );

        assert_eq!(
            queued_texts(&chain.store, SYNTHETIC_TASK_ID),
            vec!["B".to_owned(), "C".to_owned()],
            "B/C 顺序与身份必须不动"
        );
    }

    /// C02：**可归因自然成功**恰好派发队首一条，重复成功不再派发，后继等自己的回合。
    ///
    /// 与上一例同一时序，但宿主在运行态宣告 `sourceCommandId`，入队因此绑定到
    /// 具体 input；随后同 `input_id` 的 `turnHeader(completedSuccess)`（真实 wire
    /// 形态的 `row.upserted` delta）才是可释放证据。
    #[tokio::test]
    async fn local_queue_attributable_success_dispatches_head_once() {
        use crate::services::zcode_control::local_queue::{
            service::{QueueRuntimeGate, ZcodeQueueService},
            store::SqlLocalQueueStore,
        };
        struct Gate;
        impl QueueRuntimeGate for Gate {
            fn remote_enabled(&self) -> bool {
                true
            }
            fn device_valid(&self, _: &str) -> bool {
                true
            }
            fn shutting_down(&self) -> bool {
                false
            }
        }
        let chain = full_chain(send_policy()).await;
        chain
            .store
            .with(|c| try_set_setting_conn(c, KEY_ENABLED, "true").unwrap());
        let app = router(remote_state(
            &chain.conn,
            chain.hub.clone(),
            chain.injector.clone(),
        ));
        bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;
        chain
            .ws
            .begin_attributable_running("A-input", "A-execution");
        wait_control_running(&chain).await;
        let svc = ZcodeQueueService::new(
            SqlLocalQueueStore::new(chain.store.clone()),
            chain.hub.clone(),
            Arc::new(Gate),
        );
        enqueue_b_c(&svc).await;
        svc.flush_one(&synthetic_target()).await.unwrap();
        assert!(
            chain.ws.commands().is_empty(),
            "A 仍运行：可绑定前序也必须零帧"
        );
        assert_eq!(
            queued_evidence(&chain.store, SYNTHETIC_TASK_ID),
            vec!["actual:A-input".to_owned(); 2],
            "可归因运行态必须持久绑定具体前序"
        );

        // 同一 A 的自然成功（真实 turnHeader delta）+ 空活动列表 + 输入就绪。
        chain.ws.turn_completed("A-input", "completedSuccess");
        wait_terminal_visible(&chain, "A-input").await;
        svc.flush_one(&synthetic_target()).await.unwrap();
        let commands = chain.ws.commands();
        assert_eq!(commands.len(), 1, "可归因成功后只派队首 B 一条");
        assert_eq!(commands[0]["envelope"]["payload"]["text"], "B");
        let before = commands.len();
        // B 的真实受理身份来自 harness 回出的 ACK（`inputId` = 出站 `commandId`），
        // 不是测试自造字面量：C 的释放必须锚定这个真实 ID。
        let b_input = chain
            .ws
            .send_acks()
            .last()
            .and_then(|ack| ack.get("result"))
            .and_then(|result| result.get("inputId"))
            .and_then(serde_json::Value::as_str)
            .expect("B 的受理 ACK 必须携带 inputId")
            .to_owned();

        // 重复成功不得再派发（C 必须等 B 自己的回合）。
        chain.ws.turn_completed("A-input", "completedSuccess");
        wait_terminal_visible(&chain, "A-input").await;
        svc.flush_one(&synthetic_target()).await.unwrap();
        svc.flush_one(&synthetic_target()).await.unwrap();
        assert_eq!(
            chain.ws.commands().len(),
            before,
            "重复成功不得再派发，C 等 B 的回合"
        );
        assert_eq!(
            queued_texts(&chain.store, SYNTHETIC_TASK_ID),
            vec!["C".to_owned()],
            "只有 B 出站，C 仍排队"
        );

        // B 自己的自然成功后才能派 C。
        chain.ws.turn_completed(&b_input, "completedSuccess");
        wait_terminal_visible(&chain, &b_input).await;
        svc.flush_one(&synthetic_target()).await.unwrap();
        let commands = chain.ws.commands();
        assert_eq!(commands.len(), before + 1, "B 自然成功后恰好派 C 一条");
        assert_eq!(commands[before]["envelope"]["payload"]["text"], "C");
    }

    /// C02：未知前序跨重启**持续保留**——重开同一 DB 后仍零帧。
    ///
    /// 用真实磁盘 SQLite（非内存）模拟进程重启：宿主 A 运行中首次排 B、C、停掉
    /// service → 重新打开同一库、宿主变 idle 无终态 → 必须仍零自动出站，且
    /// `zcode_queue_state` 的暂停与队列项的 unknown 证据都还在。
    #[tokio::test]
    async fn local_queue_unknown_predecessor_survives_restart() {
        use crate::services::zcode_control::local_queue::{
            service::{QueueRuntimeGate, ZcodeQueueService},
            store::SqlLocalQueueStore,
        };
        use std::sync::Mutex as StdMutex;
        struct Gate;
        impl QueueRuntimeGate for Gate {
            fn remote_enabled(&self) -> bool {
                true
            }
            fn device_valid(&self, _: &str) -> bool {
                true
            }
            fn shutting_down(&self) -> bool {
                false
            }
        }
        let chain = full_chain(send_policy()).await;
        chain
            .store
            .with(|c| try_set_setting_conn(c, KEY_ENABLED, "true").unwrap());
        let app = router(remote_state(
            &chain.conn,
            chain.hub.clone(),
            chain.injector.clone(),
        ));
        bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;
        chain.ws.begin_running("A-execution");
        wait_control_running(&chain).await;

        // 把队列状态落到**磁盘**库上：同一 DB 跨两次 service 构造复用。
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c02-restart.sqlite");
        let open = || {
            let conn = rusqlite::Connection::open(&path).unwrap();
            schema::init(&conn).unwrap();
            migration::migrate(&conn).unwrap();
            DeviceStore::Owned(Arc::new(StdMutex::new(conn)))
        };
        let store = open();
        {
            let svc = ZcodeQueueService::new(
                SqlLocalQueueStore::new(store.clone()),
                chain.hub.clone(),
                Arc::new(Gate),
            );
            enqueue_b_c(&svc).await;
            svc.flush_one(&synthetic_target()).await.unwrap();
            assert!(chain.ws.commands().is_empty(), "A 运行中零帧");
            svc.shutdown();
        }
        assert_eq!(
            queued_evidence(&store, SYNTHETIC_TASK_ID),
            vec!["unknown:unattributed_active".to_owned(); 2],
            "入队必须持久记录不可归因前序"
        );

        // 重启：同一 DB、宿主已 idle、无任何终态。
        *chain.ws.running.lock().unwrap() = None;
        chain
            .ws
            .push_queue(Some(serde_json::json!({"items":[],"autoDrain":true})));
        wait_idle(&chain).await;
        let reopened = open();
        let restarted = ZcodeQueueService::new(
            SqlLocalQueueStore::new(reopened.clone()),
            chain.hub.clone(),
            Arc::new(Gate),
        );
        restarted.recover().await.unwrap();
        for _ in 0..3 {
            restarted.flush_one(&synthetic_target()).await.unwrap();
        }
        assert!(
            chain.ws.commands().is_empty(),
            "重启后 idle 不得解除未知前序（零帧）"
        );
        assert_eq!(
            queued_evidence(&reopened, SYNTHETIC_TASK_ID),
            vec!["unknown:unattributed_active".to_owned(); 2],
            "重启不得改写持久证据"
        );
        assert_eq!(
            queued_texts(&reopened, SYNTHETIC_TASK_ID),
            vec!["B".to_owned(), "C".to_owned()],
            "重启后顺序不动"
        );
        let pause: Option<String> = reopened.with(|c| {
            c.query_row(
                "SELECT pause_reason FROM zcode_queue_state WHERE session_id=?1",
                [SYNTHETIC_TASK_ID],
                |row| row.get(0),
            )
            .unwrap()
        });
        assert_eq!(
            pause.as_deref(),
            Some("previous_turn_unknown"),
            "重启后暂停必须仍在，且原因如实"
        );
        restarted.shutdown();
    }

    /// C02：可证无前序（空闲入队）照常可派——正例，锁住修复不过度保守。
    #[tokio::test]
    async fn local_queue_provable_none_enqueue_dispatches() {
        use crate::services::zcode_control::local_queue::{
            service::{QueueRuntimeGate, ZcodeQueueService},
            store::SqlLocalQueueStore,
        };
        struct Gate;
        impl QueueRuntimeGate for Gate {
            fn remote_enabled(&self) -> bool {
                true
            }
            fn device_valid(&self, _: &str) -> bool {
                true
            }
            fn shutting_down(&self) -> bool {
                false
            }
        }
        let chain = full_chain(send_policy()).await;
        chain
            .store
            .with(|c| try_set_setting_conn(c, KEY_ENABLED, "true").unwrap());
        let app = router(remote_state(
            &chain.conn,
            chain.hub.clone(),
            chain.injector.clone(),
        ));
        bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;
        // 宿主空闲、显式宣告空队列 → 入队时为 `none`（已证无前序）。
        chain
            .ws
            .push_queue(Some(serde_json::json!({"items":[],"autoDrain":true})));
        wait_idle(&chain).await;
        let svc = ZcodeQueueService::new(
            SqlLocalQueueStore::new(chain.store.clone()),
            chain.hub.clone(),
            Arc::new(Gate),
        );
        enqueue_b_c(&svc).await;
        assert_eq!(
            queued_evidence(&chain.store, SYNTHETIC_TASK_ID),
            vec!["none".to_owned(); 2],
            "已证空闲入队必须持久为可放行的 none"
        );
        svc.flush_one(&synthetic_target()).await.unwrap();
        let commands = chain.ws.commands();
        assert_eq!(commands.len(), 1, "可证无前序的空闲入队必须照常派发");
        assert_eq!(commands[0]["envelope"]["payload"]["text"], "B");
    }

    // =======================================================================
    // z03 / T03 · D24 自动接力的生产 worker 与首次接纳资格（C-3 / C00）
    // =======================================================================

    type Z03AcceptanceHook = Arc<dyn Fn() + Send + Sync>;

    /// z03 全链自动派发夹具：生产 Hub/Relay/Bridge/事件泵 + 生产队列服务
    /// （`recover` 已完成；调用方决定何时 `start`）。
    async fn z03_worker_chain(
        acceptance_hook: Option<Z03AcceptanceHook>,
    ) -> (
        Chain,
        Arc<super::super::local_queue::service::ZcodeQueueService>,
        super::super::local_queue::store::SqlLocalQueueStore,
    ) {
        struct Gate {
            store: DeviceStore,
            bridge: Arc<BridgeManager>,
            acceptance_hook: std::sync::Mutex<Option<Z03AcceptanceHook>>,
        }
        impl super::super::local_queue::service::QueueRuntimeGate for Gate {
            fn remote_enabled(&self) -> bool {
                true
            }
            fn device_valid(&self, _: &str) -> bool {
                // 领取前的只读 RPC 也会消耗桥的一次性钩子。利用 claim_next 后、
                // send_prepared 前的同步设备复核，只为已领取的 B 安装钩子。
                let mut hook = self.acceptance_hook.lock().unwrap();
                if hook.is_some()
                    && z03_request_state(&self.store, "queue-B").as_deref() == Some("dispatching")
                {
                    self.bridge.set_write_qualification_hook(hook.take());
                }
                true
            }
            fn shutting_down(&self) -> bool {
                false
            }
        }
        let chain = full_chain(send_policy()).await;
        chain
            .store
            .with(|c| try_set_setting_conn(c, KEY_ENABLED, "true").unwrap());
        let app = router(remote_state(
            &chain.conn,
            chain.hub.clone(),
            chain.injector.clone(),
        ));
        bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;
        chain
            .ws
            .push_queue(Some(serde_json::json!({"items":[],"autoDrain":true})));
        wait_idle(&chain).await;
        let store = super::super::local_queue::store::SqlLocalQueueStore::new(chain.store.clone());
        let queue = Arc::new(super::super::local_queue::service::ZcodeQueueService::new(
            store.clone(),
            chain.hub.clone(),
            Arc::new(Gate {
                store: chain.store.clone(),
                bridge: chain.bridge_manager.clone(),
                acceptance_hook: std::sync::Mutex::new(acceptance_hook),
            }),
        ));
        queue.recover().await.expect("synthetic queue recovery");
        (chain, queue, store)
    }

    fn z03_actor() -> super::super::local_queue::types::QueueActor {
        super::super::local_queue::types::QueueActor {
            device_id: DEVICE_ID.into(),
            device_name: "iPhone".into(),
        }
    }

    fn z03_request_state(store: &DeviceStore, request_id: &str) -> Option<String> {
        store.with(|c| {
            c.query_row(
                "SELECT state FROM zcode_send_queue WHERE request_id=?1",
                [request_id],
                |row| row.get(0),
            )
            .ok()
        })
    }

    fn z03_held_queue_item() -> serde_json::Value {
        serde_json::json!({
            "queueItemId": "z03-held-q1",
            "sourceCommandId": "z03-held-c1",
            "clientId": PROTOCOL_CLIENT_ID,
            "kind": "sendText",
            "text": "z03-held",
            "delivery": {"requested": "queue", "admitted": "queue"},
            "order": {"admissionSeq": 1, "queuePosition": 0},
            "dispatch": {"state": "queued"},
        })
    }

    fn z03_permission_card() -> serde_json::Value {
        serde_json::json!({
            "interactionId": "z03-approval",
            "kind": "permission",
            "createdAt": 1_700_000_000_600u64,
            "payload": {"kind": "permission", "summary": "synthetic approval"},
        })
    }

    /// 等会话投影满足判据（真实 GET/Hub 视图，不用手推 SessionView）。
    async fn z03_wait_view(
        chain: &Chain,
        predicate: impl Fn(&super::super::types::SessionView) -> bool,
    ) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if chain
                .hub
                .session(&synthetic_target())
                .await
                .is_ok_and(|view| predicate(&view))
            {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "会话投影未在时限内到达预期状态"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// **z03 / Blocker 3（健康路径）**：生产自动 worker 领取队首后经真实 writer
    /// 恰写一帧；第二条等队首回合，不超车也不重发。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn z03_auto_worker_healthy_dispatch_writes_exactly_one_frame() {
        let (chain, queue, _store) = z03_worker_chain(None).await;
        queue.start();
        enqueue_b_c(&queue).await;
        wait_until(|| z03_request_state(&chain.store, "queue-B").as_deref() == Some("accepted"))
            .await;
        assert_eq!(
            c2_action_frames(&chain.ws, SEND_TEXT_TYPE),
            1,
            "健康路径只允许写出一帧"
        );
        assert_eq!(chain.ws.commands()[0]["envelope"]["payload"]["text"], "B");
        assert_eq!(
            queued_texts(&chain.store, SYNTHETIC_TASK_ID),
            vec!["C".to_owned()],
            "C 必须等 B 的回合结束"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            c2_action_frames(&chain.ws, SEND_TEXT_TYPE),
            1,
            "健康路径不得重发"
        );
        queue.shutdown();
    }

    /// **z03 / Blocker 3（接纳后未知）**：帧已写但宿主 ACK 不可解释 → 行未知，
    /// 绝不重投；后继仍排队、不超车。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn z03_auto_worker_unknown_after_acceptance_is_never_reposted() {
        let (chain, queue, _store) = z03_worker_chain(None).await;
        chain.ws.set_ack(AckMode::Malformed);
        queue.start();
        enqueue_b_c(&queue).await;
        wait_until(|| z03_request_state(&chain.store, "queue-B").as_deref() == Some("unknown"))
            .await;
        assert_eq!(
            c2_action_frames(&chain.ws, SEND_TEXT_TYPE),
            1,
            "已写出但结果未知的帧不得重投"
        );
        assert_eq!(
            queued_texts(&chain.store, SYNTHETIC_TASK_ID),
            vec!["C".to_owned()],
            "未知队首仍然阻塞后继"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(c2_action_frames(&chain.ws, SEND_TEXT_TYPE), 1);
        queue.shutdown();
    }

    /// **z03 / Blocker 3（失效）**：worker 已领取队首、停在首次写资格提交点，
    /// 失效请求先行 → 确证零写；SQLite 原行保留、如实暂停、宿主零命令帧。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn z03_auto_worker_invalidation_before_acceptance_writes_nothing() {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = std::sync::Mutex::new(Some(release_rx));
        let hook: Z03AcceptanceHook = Arc::new(move || {
            // 不在桥锁内无限阻塞。测试提前退出时发送端析构同样能唤醒 writer。
            let rx = release_rx
                .lock()
                .unwrap()
                .take()
                .expect("首次接纳钩子只调用一次");
            if entered_tx.send(()).is_ok() {
                let _ = rx.recv_timeout(Duration::from_secs(10));
            }
        });
        let (chain, queue, store) = z03_worker_chain(Some(hook)).await;
        let actor = z03_actor();
        let key = TargetKey {
            session_id: SYNTHETIC_TASK_ID.into(),
        };
        // 先完成 B/C 入队，再启动 worker。否则 B 的 writer 持桥锁等放行时，
        // C 的入队也在等同一会话锁，测试永远走不到失效请求。
        enqueue_b_c(&queue).await;
        queue.start();
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("writer 未进入首次接纳点");
        assert_eq!(
            z03_request_state(&chain.store, "queue-B").as_deref(),
            Some("dispatching")
        );
        assert_eq!(
            c2_action_frames(&chain.ws, SEND_TEXT_TYPE),
            0,
            "首次接纳点之前宿主不得收到命令帧"
        );

        // 窗口内失效请求先行（真实 invalidate 的第一步：原子代次 +1）。
        chain.bridge_manager.request_invalidation_for_test();
        release_tx.send(()).expect("writer 不得在失效前超时离开");

        // 确证零写：原行回 queued、正文保留、暂停如实、宿主零帧。
        wait_until(|| z03_request_state(&chain.store, "queue-B").as_deref() == Some("queued"))
            .await;
        assert_eq!(
            c2_action_frames(&chain.ws, SEND_TEXT_TYPE),
            0,
            "资格失效后不得写出命令帧"
        );
        assert!(
            chain
                .ws
                .commands()
                .iter()
                .all(|cmd| cmd["envelope"]["payload"]["text"].as_str() != Some("B")),
            "被拒发送的正文绝不能到达宿主账本"
        );
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain, "零写后必须如实暂停自动排水");
        assert!(view.pause_reason.is_some());
        assert_eq!(
            queued_texts(&chain.store, SYNTHETIC_TASK_ID),
            vec!["B".to_owned(), "C".to_owned()],
            "SQLite 原行与 FIFO 顺序必须保留"
        );
        chain.bridge_manager.set_write_qualification_hook(None);
        chain
            .bridge_manager
            .invalidate(chain.hub.connection().generation)
            .await;
        queue.shutdown();
    }

    /// **z03 / Blocker 3（服务前置闸）**：worker 观察到回合运行中／真实审批卡／
    /// 真实问答卡／官方队列非空时，不得领取队首：零命令帧、原行保留。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn z03_auto_worker_never_dispatches_across_turn_pending_and_queue_drift() {
        for drift in ["turn", "approval", "question", "queue"] {
            let (chain, queue, store) = z03_worker_chain(None).await;
            let actor = z03_actor();
            let key = TargetKey {
                session_id: SYNTHETIC_TASK_ID.into(),
            };
            match drift {
                "turn" => {
                    chain.ws.begin_running("z03-drift-exec");
                    wait_control_running(&chain).await;
                }
                "approval" => {
                    chain.ws.set_pending_card(z03_permission_card());
                    chain.ws.push_queue(Some(serde_json::json!({
                        "items":[], "autoDrain":true, "z03WithPending":true
                    })));
                    z03_wait_view(&chain, |view| !view.pending.is_empty()).await;
                }
                "question" => {
                    chain.ws.set_pending_card(synthetic_user_input_card());
                    chain.ws.push_queue(Some(serde_json::json!({
                        "items":[], "autoDrain":true, "z03WithPending":true
                    })));
                    z03_wait_view(&chain, |view| !view.pending.is_empty()).await;
                }
                _ => {
                    chain.ws.push_queue(Some(serde_json::json!({
                        "items":[z03_held_queue_item()], "autoDrain":true
                    })));
                    z03_wait_view(&chain, |view| !view.queue.items.is_empty()).await;
                }
            }
            queue.start();
            enqueue_b_c(&queue).await;
            for _ in 0..3 {
                queue.flush_one(&synthetic_target()).await.unwrap();
            }
            assert_eq!(
                c2_action_frames(&chain.ws, SEND_TEXT_TYPE),
                0,
                "{drift}: 条件不成立时不得写出命令帧"
            );
            assert_eq!(
                z03_request_state(&chain.store, "queue-B").as_deref(),
                Some("queued"),
                "{drift}: 队首必须保留"
            );
            assert_eq!(
                queued_texts(&chain.store, SYNTHETIC_TASK_ID),
                vec!["B".to_owned(), "C".to_owned()],
                "{drift}: FIFO 顺序必须保留"
            );
            assert_eq!(store.view(&actor, &key).unwrap().items.len(), 2);
            queue.shutdown();
        }
    }

    /// **z03 / Blocker 3（首次接纳点资格）**：生产 writer 冻结在 `poll_ready` 后、
    /// 真正 `start_send` 前，回合开始／真实审批卡／真实问答卡／官方队列非空／
    /// 失效请求分别生效——放行后本次发送必须确证零写。
    ///
    /// 时序按生产同形：漂移帧先被 relay 读进事件泵（`pending_inbound > 0`），
    /// writer 冻结，随后泵应用漂移、writer 放行 → 首次接纳前的资格复核拒绝。
    ///
    /// 断言口径：`QueueGuardedCall::NotSubmitted` **只**由 writer 回执
    /// `accepted=false` 产生（`start_send` 未被调用），配合宿主命令账本与
    /// `c2_send_frames` 不变，即证明**本次应用帧**零接纳。不断言
    /// `WriteControl::accepted()` 的全局增量：生产链在冻结窗口前后还会写控制面
    /// 帧（订阅/ACK/释放），该计数不是「单次动作」计数器。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn z03_auto_send_guard_refuses_drift_at_first_acceptance() {
        for drift in ["turn", "approval", "question", "queue", "invalidate"] {
            let (ws, relay, bridge, control, paused, resume, pump) = c2_acceptance_chain().await;
            let pending_inbound = relay.pending_inbound_counter().clone();
            let target = c2_bind_ready(&bridge, &relay).await;
            ws.push_queue(Some(serde_json::json!({"items":[],"autoDrain":true})));
            wait_until(|| {
                bridge.peek_view(SYNTHETIC_TASK_ID).is_some_and(|view| {
                    view.ready
                        && view.queue.known
                        && view.queue.paused == Some(false)
                        && view.pending.is_empty()
                }) && pending_inbound.load(Ordering::SeqCst) == 0
            })
            .await;
            let frames_before = c2_send_frames(&ws);

            // 宿主漂移先被 relay 读入事件泵（尚未应用）。
            paused.store(true, Ordering::SeqCst);
            match drift {
                "turn" => ws.begin_running("z03-drift-exec"),
                "approval" => {
                    ws.set_pending_card(z03_permission_card());
                    ws.push_queue(Some(serde_json::json!({
                        "items":[], "autoDrain":true, "z03WithPending":true
                    })));
                }
                "question" => {
                    ws.set_pending_card(synthetic_user_input_card());
                    ws.push_queue(Some(serde_json::json!({
                        "items":[], "autoDrain":true, "z03WithPending":true
                    })));
                }
                "queue" => ws.push_queue(Some(serde_json::json!({
                    "items":[z03_held_queue_item()], "autoDrain":true
                }))),
                _ => {}
            }
            if drift != "invalidate" {
                wait_until(|| pending_inbound.load(Ordering::SeqCst) > 0).await;
            }

            control.close();
            let command_id = format!("cmd-z03-{drift}");
            let no_queue: Vec<String> = Vec::new();
            let call = tokio::spawn({
                let bridge = bridge.clone();
                let target = target.clone();
                async move {
                    // 与自动排水同一资格载荷：空官方队列 + 必须已确认空闲输入面。
                    CommandPort::call_with_queue_expectation(
                        bridge.as_ref(),
                        &target,
                        AGENT_CHANNEL,
                        AGENT_SEND_COMMAND_METHOD,
                        vec![serde_json::json!({
                            "commandId": command_id,
                            "clientId": PROTOCOL_CLIENT_ID,
                            "sessionId": SYNTHETIC_TASK_ID,
                            "type": SEND_TEXT_TYPE,
                            "payload": {"text": "z03-drift"},
                            "issuedAt": 0,
                        })],
                        Duration::from_secs(5),
                        &no_queue,
                        false,
                        WriteEligibility {
                            expected_foreground_execution_id: None,
                            requires_idle_input: true,
                            deadline: None,
                        },
                    )
                    .await
                }
            });
            wait_until(|| control.blocked() >= 1).await;
            assert_eq!(
                c2_send_frames(&ws),
                frames_before,
                "{drift}: 冻结期间不得有命令帧"
            );

            if drift == "invalidate" {
                bridge.request_invalidation_for_test();
            } else {
                paused.store(false, Ordering::SeqCst);
                resume.notify_one();
                let applied = || {
                    bridge
                        .peek_view(SYNTHETIC_TASK_ID)
                        .is_some_and(|view| match drift {
                            "turn" => view
                                .control
                                .as_ref()
                                .is_some_and(|control| !control.active_works.is_empty()),
                            "approval" | "question" => !view.pending.is_empty(),
                            _ => !view.queue.items.is_empty(),
                        })
                };
                wait_until(applied).await;
            }
            control.release();

            let (submitted, error) = tokio::time::timeout(Duration::from_secs(10), call)
                .await
                .expect("被拒调用不得挂死")
                .expect("调用任务不得 panic")
                .into_parts();
            assert!(!submitted, "{drift}: 首次接纳点必须确证零写");
            assert!(error.is_err(), "{drift}: 必须返回冻结错误码");
            assert_eq!(c2_send_frames(&ws), frames_before, "{drift}: 宿主零命令帧");
            assert!(
                ws.commands()
                    .iter()
                    .all(|cmd| cmd["envelope"]["payload"]["text"].as_str() != Some("z03-drift")),
                "{drift}: 被拒发送的载荷绝不能到达宿主账本"
            );
            pump.abort();
        }
    }

    /// 合成队列夹具共用的入队序列（B、C 两条，请求 id 与正文同名）。
    async fn enqueue_b_c(svc: &super::super::local_queue::service::ZcodeQueueService) {
        use super::super::local_queue::types::{EnqueueCommand, QueueActor, QueueDraft};
        for text in ["B", "C"] {
            svc.enqueue(EnqueueCommand {
                request_id: format!("queue-{text}"),
                actor: QueueActor {
                    device_id: DEVICE_ID.into(),
                    device_name: "iPhone".into(),
                },
                session_id: SYNTHETIC_TASK_ID.into(),
                workspace_path: SYNTHETIC_WORKSPACE_PATH.into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: text.into(),
                    attachments: vec![],
                },
                prepared: super::super::command::PreparedSend::from_stored(text.into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        }
    }

    /// 队列项的持久前序证据（按 seq 顺序，只读生产列）。
    fn queued_evidence(store: &DeviceStore, session_id: &str) -> Vec<String> {
        store.with(|c| {
            let mut stmt = c
                .prepare(
                    "SELECT coalesce(predecessor_evidence,'<null>') FROM zcode_send_queue WHERE session_id=?1 AND state='queued' ORDER BY seq",
                )
                .unwrap();
            let rows = stmt
                .query_map([session_id], |row| row.get::<_, String>(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            rows
        })
    }

    /// 队列项正文（按 seq 顺序）。
    fn queued_texts(store: &DeviceStore, session_id: &str) -> Vec<String> {
        store.with(|c| {
            let mut stmt = c
                .prepare(
                    "SELECT draft FROM zcode_send_queue WHERE session_id=?1 AND state='queued' AND draft IS NOT NULL ORDER BY seq",
                )
                .unwrap();
            let rows = stmt
                .query_map([session_id], |row| row.get::<_, String>(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            rows.into_iter()
                .filter_map(|json| {
                    serde_json::from_str::<super::super::local_queue::types::QueueDraft>(&json)
                        .ok()
                        .map(|draft| draft.text)
                })
                .collect()
        })
    }

    /// 等 Hub 视图进入「有活动回合」。
    async fn wait_control_running(chain: &Chain) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if chain.hub.session(&synthetic_target()).await.is_ok_and(|v| {
                v.control
                    .as_ref()
                    .is_some_and(|c| !c.active_works.is_empty())
            }) {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "宿主运行态未在时限内投影"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// 等 Hub 视图进入「可发送的空闲」（队列已知且未暂停、无活动回合）。
    async fn wait_idle(chain: &Chain) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if chain.hub.session(&synthetic_target()).await.is_ok_and(|v| {
                v.queue.known
                    && v.queue.paused == Some(false)
                    && v.control
                        .as_ref()
                        .is_some_and(|c| c.active_works.is_empty())
            }) {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "宿主 idle 未在时限内投影"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// 等 Hub 视图携带指定 input 的终态（`executionTerminal` 只在同帧水位前进时出现）。
    async fn wait_terminal_visible(chain: &Chain, input_id: &str) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if chain.hub.session(&synthetic_target()).await.is_ok_and(|v| {
                v.execution_terminal
                    .as_ref()
                    .is_some_and(|terminal| terminal.input_id == input_id)
            }) {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "终态 {input_id} 未在时限内投影"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    async fn c01_hub_index_drift(case: &str) {
        use super::super::types::{codes, ActionContext, ControlAction};
        let mut policy = send_policy();
        policy.interrupt = CapabilityFlag {
            enabled: true,
            reason_code: None,
        };
        let chain = full_chain(policy).await;
        chain.ws.c01_dual.store(true, Ordering::SeqCst);
        let app = router(remote_state(
            &chain.conn,
            chain.hub.clone(),
            chain.injector.clone(),
        ));
        bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;
        assert!(chain.ws.commands().is_empty());
        if case == "gap" {
            chain.ws.c01_hold_snapshot.store(true, Ordering::SeqCst);
        }
        chain
            .ws
            .inject_data(serde_json::json!({"c01_controller":case}));
        // C01d：目标从**完整**窗口索引里消失时，保守拒绝的码有两种合法口径：
        // `not_ready`（索引待刷新）与 `no_session`（该会话确实不在索引）。
        // 与 bridge 级 `c01_cached_binding_index_drift` 的既有判据同源——那里
        // 同样接受这两种码。其余漂移（duplicate）只有唯一正确答案。
        let expected: &[&str] = if case == "duplicate" {
            &[codes::TARGET_AMBIGUOUS]
        } else {
            &[codes::NOT_READY, codes::NO_SESSION]
        };
        let mut diag_last: Option<String> = None;
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match chain.hub.session(&synthetic_target()).await {
                    Ok(_) => diag_last = Some("ok".to_owned()),
                    Err(error) => {
                        if expected.iter().any(|code| error.is(code)) {
                            break;
                        }
                        diag_last = Some(error.code.clone());
                    }
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "真实 controller 事件必须到达 Hub 索引: expected={expected:?} last={diag_last:?}"
            )
        });
        let generation = chain.hub.connection().generation;
        for (id, action) in [
            (
                "c01-send-drift",
                ControlAction::Send {
                    session_id: SYNTHETIC_TASK_ID.to_owned(),
                    generation,
                    text: "synthetic".to_owned(),
                    held_queue: None,
                },
            ),
            (
                "c01-stop-drift",
                ControlAction::Stop {
                    session_id: SYNTHETIC_TASK_ID.to_owned(),
                    generation,
                    expected_foreground_execution_id: RUNNING_EXECUTION_ID.to_owned(),
                },
            ),
        ] {
            let ctx = ActionContext {
                action_id: id.to_owned(),
                device_id: "c01-device".to_owned(),
                device_name: "C01".to_owned(),
            };
            let error = chain
                .hub
                .execute(ctx, action)
                .await
                .expect_err("漂移索引不得派发控制动作");
            assert!(
                expected.iter().any(|code| error.is(code)),
                "错误码必须来自索引检查: expected={expected:?} got={error:?}"
            );
        }
        assert!(chain.ws.commands().is_empty(), "真实宿主不得收到 stop/send");
        if case == "gap" {
            chain.ws.c01_hold_snapshot.store(false, Ordering::SeqCst);
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if chain.hub.session(&synthetic_target()).await.is_ok() {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("缺口后重试必须通过真实 controller 重订阅快照恢复");
            assert!(
                chain
                    .ws
                    .log()
                    .iter()
                    .filter(|method| method.as_str() == CONTROLLER_SUBSCRIBE_METHOD)
                    .count()
                    >= 3,
                "恢复必须真实重订阅 controller"
            );
            let ctx = ActionContext {
                action_id: "c01-send-recovered".to_owned(),
                device_id: "c01-device".to_owned(),
                device_name: "C01".to_owned(),
            };
            let action = ControlAction::Send {
                session_id: SYNTHETIC_TASK_ID.to_owned(),
                generation,
                text: "recovered".to_owned(),
                held_queue: None,
            };
            chain
                .hub
                .execute(ctx, action)
                .await
                .expect("恢复后真实 send 应成功");
            assert_eq!(chain.ws.commands().len(), 1, "恢复正例必须实际派发一帧");
        }
    }

    #[tokio::test]
    async fn c01_hub_missing_index_blocks_stop_send_and_recovers() {
        c01_hub_index_drift("gap").await;
    }

    #[tokio::test]
    async fn c01_hub_removed_target_blocks_stop_send() {
        c01_hub_index_drift("removed").await;
    }

    #[tokio::test]
    async fn c01_hub_duplicate_target_blocks_stop_send() {
        c01_hub_index_drift("duplicate").await;
    }

    #[tokio::test]
    async fn full_chain_send_receipt_audit_and_sse() {
        let chain = full_chain(send_policy()).await;
        let app = router(remote_state(
            &chain.conn,
            chain.hub.clone(),
            chain.injector.clone(),
        ));
        let generation = chain.hub.connection().generation;

        // ---- 1) SSE 首帧：连接快照（真实 Hub 当前视图）----
        let resp = app
            .clone()
            .oneshot(get_req(&format!(
                "/m/api/v1/zcode/events?sessionId={SYNTHETIC_TASK_ID}"
            )))
            .await
            .expect("SSE 请求应完成");
        assert_eq!(resp.status(), StatusCode::OK);
        let mut stream = resp.into_body().into_data_stream();
        let first = next_sse_frame(&mut stream).await.expect("首帧不得缺失");
        assert!(
            first.starts_with("event: snapshot\n"),
            "首帧必须是 snapshot，实际 {first:?}"
        );
        let initial = sse_data(&first);
        assert_eq!(initial["connection"]["state"], "paired", "{initial}");
        assert_eq!(
            initial["connection"]["generation"].as_u64(),
            Some(generation),
            "SSE 首帧连接代际必须等于 Hub 代际"
        );

        // ---- 2) GET session 触发真实 bind/订阅；等真实快照 → 投影就绪 ----
        let session = bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;
        assert_eq!(session["sessionId"], SYNTHETIC_TASK_ID);
        assert_eq!(
            session["revision"].as_u64(),
            Some(1),
            "宿主 revision 必须经真实投影读到"
        );
        assert_eq!(session["generation"].as_u64(), Some(generation));
        assert_eq!(
            session["capabilities"]["send"]["enabled"], true,
            "测试策略只开 send"
        );
        // 真实 Hub 广播的 session 帧（不是测试手推）：等待 ready=true 的那一条。
        let session_event = await_sse_event(&mut stream, "session", |data| {
            data["data"]["ready"].as_bool() == Some(true)
        })
        .await;
        assert_eq!(session_event["kind"], "session");
        assert_eq!(session_event["sessionId"], SYNTHETIC_TASK_ID);

        // ---- 3) POST send：HTTP → router → 真实 Hub → CommandSender → 假官方 WS ----
        let body = send_body(ACTION_ID, generation, SEND_TEXT);
        let (status, receipt) = post_action(&app, &body).await;
        assert_eq!(status, StatusCode::OK, "send 必须受理：{receipt}");
        assert_eq!(receipt["actionId"], ACTION_ID);
        assert_eq!(receipt["sessionId"], SYNTHETIC_TASK_ID);
        assert_eq!(receipt["generation"].as_u64(), Some(generation));
        assert_eq!(receipt["state"], "accepted", "假官方 accepted ACK");

        let commands = chain.ws.commands();
        assert_eq!(
            commands.len(),
            1,
            "整条链只允许一帧 sendConversationCommandV4：{commands:?}"
        );
        let command = &commands[0];
        // 官方 params = `{workspacePath, envelope}`（由 BridgeManager 的 CommandPort
        // 适配层按精确绑定目标包出，手机自报的 workspace 一律不读）。
        assert_eq!(command["workspacePath"], SYNTHETIC_WORKSPACE_PATH);
        let envelope = &command["envelope"];
        assert_eq!(envelope["type"], SEND_TEXT_TYPE);
        assert_eq!(
            envelope["payload"]["text"], SEND_TEXT,
            "正文必须原样离机（签名缺省关闭）"
        );
        assert_eq!(
            envelope["clientId"], PROTOCOL_CLIENT_ID,
            "协议 clientId 与握手同源（三轮 A）；手机 device_id 只留在 Tuvis 侧归属"
        );
        assert_eq!(envelope["sessionId"], SYNTHETIC_TASK_ID);
        assert_eq!(
            chain
                .ws
                .log()
                .iter()
                .filter(|method| method.as_str() == AGENT_SEND_COMMAND_METHOD)
                .count(),
            1,
            "sendConversationCommandV4 只允许一帧"
        );
        assert_eq!(chain.injector.calls(), 0, "官方路径不得回落终端注入");

        // ---- 4) 账本/审计：恰一行终态 + started/终态各一条审计（无正文）----
        assert_eq!(ledger_rows(&chain.store), 1, "一次派发恰一行");
        assert_eq!(ledger_state(&chain.store, ACTION_ID), "accepted");
        assert_eq!(audit_rows(&chain.store, "zcode_send", "started"), 1);
        assert_eq!(audit_rows(&chain.store, "zcode_send", "accepted"), 1);
        let summaries = audit_summaries(&chain.store);
        assert_eq!(summaries.len(), 2, "started + accepted：{summaries:?}");
        assert!(
            summaries
                .iter()
                .all(|summary| { summary == &format!("send chars={}", SEND_TEXT.chars().count()) }),
            "审计摘要只含类别 + 字数，绝不摘正文：{summaries:?}"
        );
        // 真实 Hub 广播的 action 帧。
        let action_event = await_sse_event(&mut stream, "action", |data| {
            data["data"]["actionId"] == ACTION_ID
        })
        .await;
        assert_eq!(action_event["data"]["state"], "accepted");
        assert_eq!(action_event["sessionId"], SYNTHETIC_TASK_ID);

        // ---- 5) 断链后同 actionId 重放：同回执、零新帧/审计/账本行 ----
        chain.ws.drop_link();
        wait_until(|| chain.hub.connection().state == ConnectionState::Offline).await;
        // 重放前后整份 app 请求序列必须逐条相同：不只数 send 帧，也不允许
        // 任何新的 bind/枚举/订阅请求——否则「查询早于 bind」的语义并未被证明。
        let ws_log_before_replay = chain.ws.log();
        let (status, replay) = post_action(&app, &body).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "断链后重放必须取回既有回执：{replay}"
        );
        assert_eq!(replay, receipt, "同 actionId 必须拿回逐字段相同的既有回执");
        assert_eq!(chain.ws.commands().len(), 1, "重放零新帧（绝不重发）");
        assert_eq!(
            chain.ws.log(),
            ws_log_before_replay,
            "重放不得新增任何 app 请求（含 bind/枚举/订阅）"
        );
        assert_eq!(ledger_rows(&chain.store), 1, "重放零新账本行");
        assert_eq!(audit_rows(&chain.store, "zcode_send", "started"), 1);
        assert_eq!(audit_rows(&chain.store, "zcode_send", "accepted"), 1);
    }

    /// R2 全链：**会话在跑**（官方 `control.activeWorks` 有进行中的 `primaryTurn`）
    /// → 运行中发送 → 宿主按官方 admission 判定入队 → SSE 显示**同一** inputId →
    /// 桌面侧消费后消失；全程恰一帧 send（手机不重发），GET 刷新/重进从宿主重建。
    ///
    /// 队列只做**只读投影**：Tuvis 不建自建队列、不重算 `queueItemId`、不把「当前
    /// 忙」本地猜成「已入队」。断言面全部落在官方 `control`/`state.queue` 与生产
    /// 投影/事件上：
    /// 1. bind 后宿主空闲、未宣告队列 → `known=false`（未知 ≠ 空）；
    /// 2. 宿主进入运行态（下一水位快照带 `activeWorks`）→ 生产投影先看到「在跑」，
    ///    手机侧才能把这次发送理解成「排队」；
    /// 3. 运行中 send 的信封显式携带官方 `payload.requestedDelivery="queue"`（不改全局
    ///    followupMode、不发 stop）；
    /// 4. 假宿主 admission = 「运行中 + 本次请求 queue」→ 入队；ACK 是官方形状
    ///    `result{type:"inputAccepted",delivery:"queue",inputId:<发送 commandId>}`，
    ///    `inputId` 与发送 `commandId` **同源**；
    /// 5. SSE 帧的 `queue.items[0].inputId` 等于 `queue_<commandId>`（commandId 来自
    ///    假体真实收到的信封，不是测试侧另编的 id）；
    /// 6. GET 两次（刷新/重进）都从宿主重建同一份待处理项；
    /// 7. 宿主消费后（快照里 items 清空）SSE 与 GET 都不再出现该项、不复活，且
    ///    **零新 send 帧**。
    #[tokio::test]
    async fn running_send_queues_officially_and_drains_without_resend() {
        let chain = full_chain(send_policy()).await;
        let app = router(remote_state(
            &chain.conn,
            chain.hub.clone(),
            chain.injector.clone(),
        ));
        let generation = chain.hub.connection().generation;

        // ---- 1) SSE 首帧 + 真实 bind/订阅（宿主空闲：无 queue、control 空）----
        let resp = app
            .clone()
            .oneshot(get_req(&format!(
                "/m/api/v1/zcode/events?sessionId={SYNTHETIC_TASK_ID}"
            )))
            .await
            .expect("SSE 请求应完成");
        assert_eq!(resp.status(), StatusCode::OK);
        let mut stream = resp.into_body().into_data_stream();
        let first = next_sse_frame(&mut stream).await.expect("首帧不得缺失");
        assert!(first.starts_with("event: snapshot\n"), "{first:?}");

        let session = bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;
        assert_eq!(
            session["queue"]["known"], false,
            "宿主未宣告队列时必须是未知，不得下发空队列：{session}"
        );
        assert!(session["queue"]["paused"].is_null(), "{session}");
        assert_eq!(
            session["control"]["activeWorks"].as_array().map(Vec::len),
            Some(0),
            "bind 后宿主是空闲态（发送前的「运行中」前置必须由宿主状态进入）：{session}"
        );
        await_sse_event(&mut stream, "session", |data| {
            data["data"]["ready"].as_bool() == Some(true)
        })
        .await;

        // ---- 2) 官方进入运行态：宿主推一条带 activeWorks 的下一水位快照 ----
        // 生产投影只有在真的读到「在跑」时才可能给出入队语义；这一步就是 U3/时序 3
        // 要求的前置，缺了它后面所有断言都退化成「空闲 send 恰好也被入队」。
        chain.ws.begin_running(RUNNING_EXECUTION_ID);
        let running = await_sse_event(&mut stream, "session", |data| {
            data["data"]["control"]["activeWorks"][0]["foregroundExecutionId"]
                == serde_json::json!(RUNNING_EXECUTION_ID)
        })
        .await;
        assert_eq!(running["data"]["ready"], true, "{running}");
        assert_eq!(
            running["data"]["queue"]["known"], true,
            "运行中宿主宣告了队列（空）：{running}"
        );
        assert_eq!(
            running["data"]["queue"]["items"].as_array().map(Vec::len),
            Some(0),
            "运行中但还没有排队项：{running}"
        );

        // ---- 3) 运行中发送：本次动作显式请求官方入队语义 ----
        let (status, receipt) =
            post_action(&app, &send_body(ACTION_ID, generation, SEND_TEXT)).await;
        assert_eq!(status, StatusCode::OK, "{receipt}");
        assert_eq!(receipt["state"], "accepted");
        let commands = chain.ws.commands();
        assert_eq!(commands.len(), 1, "只允许一帧 send：{commands:?}");
        let envelope = &commands[0]["envelope"];
        assert_eq!(envelope["type"], SEND_TEXT_TYPE);
        assert_eq!(envelope["payload"]["text"], SEND_TEXT, "正文原样离机");
        assert_eq!(
            envelope["payload"]["requestedDelivery"], "queue",
            "运行中发送必须携带官方投递请求（省略时跟随宿主 inputRouting.mode）：{envelope}"
        );
        let command_id = envelope["commandId"]
            .as_str()
            .expect("信封必须带 commandId")
            .to_owned();
        let expected_input = format!("queue_{command_id}");

        // ---- 4) 宿主 admission：运行中 + 请求 queue → 入队，ACK 回同源 inputId ----
        let acks = chain.ws.send_acks();
        assert_eq!(acks.len(), 1, "send 恰一次 ACK：{acks:?}");
        assert_eq!(acks[0]["status"], "accepted", "{acks:?}");
        assert_eq!(acks[0]["result"]["type"], "inputAccepted", "{acks:?}");
        assert_eq!(
            acks[0]["result"]["delivery"], "queue",
            "运行中 + requestedDelivery=queue → 宿主入队（accepted ≠ 已执行）：{acks:?}"
        );
        assert_eq!(
            acks[0]["result"]["inputId"],
            command_id.as_str(),
            "ACK inputId 必须与发送 commandId 同源（官方原样回显）：{acks:?}"
        );

        // ---- 5) SSE 显示同一 inputId（正文/次序来自官方队列）----
        let queued = await_sse_event(&mut stream, "session", |data| {
            data["data"]["queue"]["items"][0]["inputId"] == serde_json::json!(expected_input)
        })
        .await;
        assert_eq!(queued["data"]["queue"]["known"], true);
        assert_eq!(
            queued["data"]["queue"]["paused"], false,
            "autoDrain=true → 未暂停"
        );
        assert_eq!(queued["data"]["queue"]["items"][0]["text"], SEND_TEXT);
        assert_eq!(queued["data"]["queue"]["items"][0]["position"], 0);
        assert_eq!(
            queued["data"]["control"]["activeWorks"][0]["foregroundExecutionId"],
            serde_json::json!(RUNNING_EXECUTION_ID),
            "排队期间原回合仍在跑（入队不是执行完成）"
        );

        // ---- 6) 刷新/重进（两次 GET）：从宿主重建，不丢待处理项 ----
        for _ in 0..2 {
            let (status, refreshed) = get_json(
                &app,
                &format!("/m/api/v1/zcode/session?sessionId={SYNTHETIC_TASK_ID}"),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(refreshed["queue"]["known"], true, "{refreshed}");
            assert_eq!(
                refreshed["queue"]["items"].as_array().map(Vec::len),
                Some(1),
                "重进后待处理项不得丢失：{refreshed}"
            );
            assert_eq!(refreshed["queue"]["items"][0]["inputId"], expected_input);
        }

        // ---- 7) 桌面侧消费：队列项从宿主快照消失（无单独 consumed 事件）----
        chain.ws.push_queue(Some(serde_json::json!({
            "items": [],
            "autoDrain": true,
        })));
        let drained = await_sse_event(&mut stream, "session", |data| {
            data["data"]["queue"]["known"] == true
                && data["data"]["queue"]["items"]
                    .as_array()
                    .is_some_and(|items| items.is_empty())
        })
        .await;
        assert_eq!(
            drained["data"]["queue"]["known"], true,
            "消费后仍是已知队列"
        );
        // 已消费项不得复活：GET 也不得再列出它。
        let (status, after) = get_json(
            &app,
            &format!("/m/api/v1/zcode/session?sessionId={SYNTHETIC_TASK_ID}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            after["queue"]["items"].as_array().map(Vec::len),
            Some(0),
            "已消费项不得复活：{after}"
        );
        // 全程零重发：命令帧与 send 方法各恰一条。
        assert_eq!(chain.ws.commands().len(), 1, "消费后手机不得重发");
        assert_eq!(
            chain
                .ws
                .log()
                .iter()
                .filter(|method| method.as_str() == AGENT_SEND_COMMAND_METHOD)
                .count(),
            1,
            "sendConversationCommandV4 只允许一帧"
        );
        assert_eq!(chain.injector.calls(), 0, "官方路径不得回落终端注入");
    }

    /// T9 e2e（spec §7.3/§7.6/§8）：未知 build（shipped 表不命中）走 resolver 的
    /// 接口候选（A 策略）；send 首条真实消息完成「accepted → revision 前进 →
    /// 账本 confirmed」全链；全程**恰一条**命令帧（零探针消息、零自动重发）。
    ///
    /// 与既有全链用例的关键差别：Hub 不注入静态矩阵——策略矩阵与确认落账都走
    /// 生产装配的 capability resolver + DB 账本（同 `ZcodeHub::new` 拼法），宿主
    /// build 确定性注入为未知值。绝不访问真实官方端点/凭据（全链回环假体）。
    #[tokio::test]
    async fn unknown_build_send_confirms_without_probe_message() {
        // 未知 build：`9.9.9.9999` 不在 shipped 表（唯一已知 `3.16.2.8769`），
        // 平台/协议无关——shipped 表精确命中失败 → 只剩接口候选可判。
        let unknown_build: HostBuildProbe = Arc::new(|| Some("9.9.9.9999".to_owned()));
        let chain = resolver_chain(unknown_build).await;
        let app = router(remote_state(
            &chain.conn,
            chain.hub.clone(),
            chain.injector.clone(),
        ));
        let generation = chain.hub.connection().generation;
        // 能力 key 与 resolver 同一拼法（platform|build|protocol|schema|epoch；
        // schema 占位 "v4"、epoch 0 是 T4 裁决的生产常量）。
        let key = ledger_key_prefix("9.9.9.9999");

        // ---- 1) resolver 候选开放：真实 bind/订阅/形状采集后 send enabled（无原因码）----
        let session = bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;
        assert_eq!(
            session["capabilities"]["send"]["enabled"], true,
            "未知 build 接口候选必须开放 send：{session}"
        );
        assert!(
            session["capabilities"]["send"]["reasonCode"].is_null(),
            "候选开放不带原因码（UI 只见可用）：{session}"
        );
        // 候选只开接口形状齐备的项：合成快照无 pending/control/目录 → 其余七项
        // 仍是 needs_evidence（形状缺席不开闸，spec R3）。
        for capability in [
            "singleSelect",
            "multiSelect",
            "freeText",
            "model",
            "interrupt",
        ] {
            assert_eq!(
                session["capabilities"][capability]["enabled"], false,
                "{capability} 形状缺席必须保持关闭：{session}"
            );
            assert_eq!(
                session["capabilities"][capability]["reasonCode"],
                codes::NEEDS_EVIDENCE,
                "{capability} 关闭必须给 needs_evidence 原因：{session}"
            );
        }
        assert_eq!(session["revision"].as_u64(), Some(1));

        // ---- 2) 发一条真实 send：accepted + 恰一条命令帧（正文原样、clientId 来自配对门）----
        let (status, receipt) =
            post_action(&app, &send_body(ACTION_ID, generation, SEND_TEXT)).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "候选开放即可真实发送（A 策略）：{receipt}"
        );
        assert_eq!(receipt["state"], "accepted");
        assert_eq!(
            chain.ws.commands().len(),
            1,
            "整条链只允许一帧命令信封：{:#?}",
            chain.ws.commands()
        );
        let envelope = &chain.ws.commands()[0]["envelope"];
        assert_eq!(envelope["type"], SEND_TEXT_TYPE);
        assert_eq!(
            envelope["payload"]["text"], SEND_TEXT,
            "正文必须原样离机，绝不携带探针文本"
        );
        assert_eq!(envelope["clientId"], PROTOCOL_CLIENT_ID);
        assert_eq!(chain.injector.calls(), 0, "官方路径不得回落终端注入");

        // ---- 3) revision 前进：send 后会话水位推进（宿主状态前进的可观察证据）----
        // （RED 阶段：假体不推跟进快照 → revision 停在 1 → 本断言失败。）
        let advanced = async {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                let (_, body) = get_json(
                    &app,
                    &format!("/m/api/v1/zcode/session?sessionId={SYNTHETIC_TASK_ID}"),
                )
                .await;
                if body["revision"].as_u64() == Some(2) {
                    return true;
                }
                if tokio::time::Instant::now() >= deadline {
                    return false;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        assert!(
            advanced.await,
            "send 后会话 revision 必须前进到 2（宿主吸收消息的推进证据）"
        );

        // ---- 4) 确认流转：泵观察「revision 前进 + 新用户消息指纹」→ 账本 confirmed ----
        // （RED 阶段：无新投影证据 → 确认窗到点 inconclusive → 本断言失败。）
        wait_until(|| {
            chain.store.with(|c| {
                c.query_row(
                    "SELECT state FROM zcode_capability_evidence WHERE key LIKE ?1 || '%' AND capability = 'send'",
                    rusqlite::params![key],
                    |r| r.get::<_, String>(0),
                )
                .ok()
                .as_deref()
                == Some("confirmed")
            })
        })
        .await;
        assert_eq!(
            capability_ledger_state(&chain.store, &key, "send"),
            "confirmed",
            "未知 build 的 send 首次真实使用必须确认落账"
        );
        assert_eq!(
            capability_ledger_evidence(&chain.store, &key, "send"),
            "revision_advanced+new_user_message",
            "confirmed 行必须携带结构化判据词（无正文）"
        );

        // ---- 5) 确认后矩阵仍开放：confirmed 优先级不降级，同一 resolver 现读 ----
        let (_, after) = get_json(
            &app,
            &format!("/m/api/v1/zcode/session?sessionId={SYNTHETIC_TASK_ID}"),
        )
        .await;
        assert_eq!(
            after["capabilities"]["send"]["enabled"], true,
            "confirmed 后 send 仍可用（账本判决被 resolver 消费）：{after}"
        );

        // ---- 6) 无探针消息：业务请求序列逐条固定 + 静置观察窗仍恰一帧 ----
        // 整条链的业务请求恰为：bootstrap → listing → 枚举桥 → 控制器订阅（枚举桥
        // 上）→ 会话桥 → hello → clientHello → 会话订阅 → **用户的真实 send**。
        // 多一帧、少一帧、顺序漂移（如 send 后重新 bind/订阅）都说明链路里有额外动作。
        let business = upstream_business_requests(&chain.ws.log());
        assert_eq!(
            business,
            vec![
                BOOTSTRAP_REQUEST.to_owned(),
                WORKSPACE_LIST_REQUEST.to_owned(),
                WORKSPACE_BRIDGE_OPEN.to_owned(),
                CONTROLLER_SUBSCRIBE_METHOD.to_owned(),
                WORKSPACE_BRIDGE_OPEN.to_owned(),
                AGENT_HELLO_METHOD.to_owned(),
                AGENT_CLIENT_HELLO_METHOD.to_owned(),
                AGENT_SUBSCRIBE_CONVERSATION_METHOD.to_owned(),
                AGENT_SEND_COMMAND_METHOD.to_owned(),
            ],
            "业务请求序列必须恰为 bind/订阅 + 用户的一条 send（零探针）：{business:?}"
        );
        // 静置观察窗：确认落账后也不得冒出第二帧（零探针、零自动重发）。
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(chain.ws.commands().len(), 1, "静置期后仍只允许一帧命令信封");
    }

    /// 外部评审 C1 回归 e2e：**已知 build**（`3.16.2.8769`，shipped 表 model/thought
    /// = Confirmed）走生产 resolver 全链，model/thought 必须 enabled。
    ///
    /// 修复前的自锁：`has_model_catalog` 只在写闸之后的 `SelectionPort::load` 里采集，
    /// 闸又要求 enabled → 目录永远采不到 → 永远 needs_evidence（已知 build 也打不开）。
    /// 修复后读路径（GET /zcode/session）惰性单飞读一次 getView（不经能力闸），
    /// 目录形状进 evidence → resolver 放行 shipped confirmed。
    ///
    /// 本用例同时钉住：目录读恰一帧 getView、无探针文本、零命令帧（只读），以及
    /// shipped confirmed 的 send 不随观察落账（I1：出厂判定不进首次确认）。
    #[tokio::test]
    async fn known_build_opens_model_and_thought_via_catalog_read() {
        let known_build: HostBuildProbe = Arc::new(|| Some("3.16.2.8769".to_owned()));
        let chain = resolver_chain(known_build).await;
        // 已知 build 的宿主必须能回真实目录（只认当前 provider）。
        chain.ws.set_model_catalog(serde_json::json!({
            "providers": [
                {"providerId": "synthetic-provider", "models": [
                    {"modelId": "synthetic-model-a", "config": {"optionSpecs": {"reasoningLevel": {"values": ["low", "high"]}}}},
                    {"modelId": "synthetic-model-b", "config": {"optionSpecs": {"reasoningLevel": {"values": ["low"]}}}}
                ]}
            ]
        }));
        let app = router(remote_state(
            &chain.conn,
            chain.hub.clone(),
            chain.injector.clone(),
        ));

        // 第一次 GET：bind + 订阅 + 快照就绪；读路径顺带惰性读目录。目录读与快照就绪
        // 可能同帧或下一帧生效，所以按能力位轮询（有界 10s）。
        let mut session = bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while session["capabilities"]["model"]["enabled"] != true {
            assert!(
                tokio::time::Instant::now() < deadline,
                "已知 build 的 model 未在时限内开放（目录读自锁未解）：{session}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
            let (status, body) = get_json(
                &app,
                &format!("/m/api/v1/zcode/session?sessionId={SYNTHETIC_TASK_ID}"),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            session = body;
        }
        assert_eq!(
            session["capabilities"]["model"]["enabled"], true,
            "已知 build shipped confirmed + 目录形状 → model 可用：{session}"
        );
        assert!(session["capabilities"]["model"]["reasonCode"].is_null());
        assert_eq!(
            session["capabilities"]["thoughtLevel"]["enabled"], true,
            "已知 build shipped confirmed + 档位形状 → thought_level 可用：{session}"
        );
        assert_eq!(
            session["capabilities"]["send"]["enabled"], true,
            "已知 build shipped confirmed send 可用：{session}"
        );
        // 目录写回视图：模型下拉有真实候选（非扁平快照的单项）。
        let models = session["selection"]["models"]
            .as_array()
            .expect("selection.models 数组");
        let ids: Vec<&str> = models
            .iter()
            .filter_map(|m| m["modelId"].as_str())
            .collect();
        assert!(
            ids.contains(&"synthetic-model-a") && ids.contains(&"synthetic-model-b"),
            "目录模型应写回视图：{ids:?}"
        );

        // 只读链：零命令帧、零终端注入；目录读恰一帧 getView（单飞、每 revision 一次）。
        assert!(chain.ws.commands().is_empty(), "只读链不得发任何命令帧");
        assert_eq!(chain.injector.calls(), 0);
        let get_views = chain
            .ws
            .log()
            .into_iter()
            .filter(|method| method == "getView")
            .count();
        assert_eq!(
            get_views,
            1,
            "目录读恰一次（同 revision 不重试）：{:?}",
            chain.ws.log()
        );

        // 再 GET 若干次：目录读不再重复（revision 未前进）。
        for _ in 0..3 {
            let (status, _) = get_json(
                &app,
                &format!("/m/api/v1/zcode/session?sessionId={SYNTHETIC_TASK_ID}"),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
        }
        let get_views_after = chain
            .ws
            .log()
            .into_iter()
            .filter(|method| method == "getView")
            .count();
        assert_eq!(get_views_after, 1, "同 revision 重复 GET 零新目录读");

        // I1：shipped confirmed 的能力不进首次确认——账本对该已知 build key 保持空。
        // P1-3：按 build+protocol 前缀断言「零账本行」——指纹参与 key 后前缀仍
        // 精确钉住该 build，任何指纹下的行都不会漏检。
        let key = ledger_key_prefix("3.16.2.8769");
        let rows: i64 = chain
            .conn
            .lock()
            .expect("conn")
            .query_row(
                "SELECT COUNT(*) FROM zcode_capability_evidence WHERE key LIKE ?1 || '%'",
                [&key],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(rows, 0, "已知 build shipped confirmed 零账本行");
    }

    // HTTP 附件与队列路由会实际解析项目目录，不能依赖机器上恰好存在 /tmp/travel。
    fn temporary_workspace() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().expect("创建独立测试工作区");
        let path = dir.path().canonicalize().expect("解析测试工作区");
        (
            dir,
            path.to_str()
                .expect("测试工作区路径必须为 UTF-8")
                .to_owned(),
        )
    }

    /// 三轮 C 回环 e2e：附件上传走通用通道落进绑定工作区，send 正文按
    /// `<file path>` 约定携带落盘路径，经官方 actions/sendText 发送（**零终端注入
    /// 回落**）；工作区不一致的上传被 409 `workspace_mismatch` 拒绝。
    #[tokio::test]
    async fn attachment_uploads_to_bound_workspace_and_flows_into_send_body() {
        let (_workspace_dir, workspace_path) = temporary_workspace();
        let chain = resolver_chain_with_workspace(
            Arc::new(|| Some("9.9.9.9999".to_owned())),
            &workspace_path,
        )
        .await;
        let app = router(remote_state_with_project(
            &chain.conn,
            chain.hub.clone(),
            chain.injector.clone(),
            &workspace_path,
        ));
        let _session = bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;

        // ---- 1) 上传：原始字节走 /m/api/v1/session-attachment（配对门内）----
        let payload = b"hello attachment body".to_vec();
        let upload = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri(format!(
                        // C04 / C-1：确认类写请求必须携带已核对宿主身份与目标工具
                        // （生产契约；夹具的 host_source 提供同一合成 hostId）。
                        "/m/api/v1/session-attachment?session_id={SYNTHETIC_TASK_ID}&name=hello.txt&expected_host_id=test-host-stable&agent_type=zcode"
                    ))
                    .header("cookie", COOKIE)
                    .header("content-type", "application/octet-stream")
                    .body(axum::body::Body::from(payload.clone()))
                    .expect("上传请求"),
            )
            .await
            .expect("上传应完成");
        assert_eq!(upload.status(), StatusCode::OK);
        let uploaded = body_json(upload).await;
        let path = uploaded["path"]
            .as_str()
            .expect("上传必须返回落盘路径")
            .to_owned();
        assert!(
            std::path::Path::new(&path).starts_with(
                std::path::Path::new(&workspace_path)
                    .join(".tuvis-attachments")
                    .join(SYNTHETIC_TASK_ID)
            ),
            "落盘必须在绑定工作区的附件目录：{path}"
        );

        // ---- 2) 文件内容正确落盘 ----
        let on_disk = std::fs::read(&path).expect("落盘文件必须可读");
        assert_eq!(on_disk, payload, "落盘字节必须与上传一致");
        let _ = std::fs::remove_file(&path);

        // ---- 3) send 正文按约定引用路径，走官方 actions/sendText（零终端回落）----
        let generation = chain.hub.connection().generation;
        let body = send_body(ACTION_ID, generation, &format!("<file path=\"{path}\">"));
        let (status, receipt) = post_action(&app, &body).await;
        assert_eq!(status, StatusCode::OK, "{receipt}");
        assert_eq!(receipt["state"], "accepted", "{receipt}");
        let envelope = &chain.ws.commands()[0]["envelope"];
        assert_eq!(envelope["type"], SEND_TEXT_TYPE);
        assert!(
            envelope["payload"]["text"]
                .as_str()
                .is_some_and(|text| text.contains(&format!("<file path=\"{path}\">"))),
            "官方发送正文必须携带附件引用：{:?}",
            envelope["payload"]["text"]
        );
        assert_eq!(chain.injector.calls(), 0, "附件引用发送不得走终端注入");

        // ---- 4) 绑定工作区访问器：桥绑定的精确 workspacePath ----
        assert_eq!(
            chain.hub.bound_workspace_path(SYNTHETIC_TASK_ID).as_deref(),
            Some(workspace_path.as_str()),
            "绑定会话必须能取到精确工作区（一致性闸的对照值）"
        );
        assert_eq!(chain.hub.bound_workspace_path("sess_unknown"), None);

        // ---- 5) 上传项目 ≠ 绑定工作区 → 409 workspace_mismatch（不透传路径）----
        let mismatch_app = router(remote_state_with_project(
            &chain.conn,
            chain.hub.clone(),
            chain.injector.clone(),
            "/tmp/travel-elsewhere",
        ));
        let mismatch = mismatch_app
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri(format!(
                        "/m/api/v1/session-attachment?session_id={SYNTHETIC_TASK_ID}&name=x.txt&expected_host_id=test-host-stable&agent_type=zcode"
                    ))
                    .header("cookie", COOKIE)
                    .header("content-type", "application/octet-stream")
                    .body(axum::body::Body::from(b"x".to_vec()))
                    .expect("不一致上传请求"),
            )
            .await
            .expect("不一致上传应完成");
        assert_eq!(mismatch.status(), StatusCode::CONFLICT);
        let body = body_json(mismatch).await;
        assert_eq!(body["error"], "workspace_mismatch", "{body}");
        let rendered = body.to_string();
        assert!(
            !rendered.contains(&workspace_path) && !rendered.contains("/tmp/travel-elsewhere"),
            "409 响应不得透传任何一侧路径原文：{rendered}"
        );

        // ---- 6) 未绑定/未知会话照旧 404 no_session（非 ZCode 流程零变化）----
        let unbound = app
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/m/api/v1/session-attachment?session_id=unbound-session&name=x.txt&expected_host_id=test-host-stable&agent_type=zcode")
                    .header("cookie", COOKIE)
                    .header("content-type", "application/octet-stream")
                    .body(axum::body::Body::from(b"x".to_vec()))
                    .expect("错会话上传请求"),
            )
            .await
            .expect("错会话上传应完成");
        assert_eq!(unbound.status(), StatusCode::NOT_FOUND);
    }

    /// 三轮 A 回归 e2e：**严格假宿主执行官方身份校验**——写命令信封 `clientId`
    /// 必须等于 clientHello 宣告的握手身份（官方对不一致回
    /// `fault.command.clientMismatch`）。旧实现命令信封用手机 device_id（≠ 握手
    /// 身份 `tuvis-remote`），严格宿主下全部写动作被拒；修复后命令与握手同源，
    /// 手机 device_id 只留在 Tuvis 侧（配对/审计/幂等归属）。
    #[tokio::test]
    async fn strict_host_enforces_handshake_client_identity() {
        let chain = resolver_chain(Arc::new(|| Some("9.9.9.9999".to_owned()))).await;
        // 严格身份校验在连接建立前开启：握手身份被记录，命令信封逐一核对。
        chain.ws.set_strict_client_identity(true);
        let app = router(remote_state(
            &chain.conn,
            chain.hub.clone(),
            chain.injector.clone(),
        ));

        let session = bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;
        assert_eq!(
            session["capabilities"]["send"]["enabled"], true,
            "{session}"
        );
        let generation = chain.hub.connection().generation;

        // 真实 send：严格宿主只放行与握手身份一致的命令。
        let (status, receipt) =
            post_action(&app, &send_body(ACTION_ID, generation, SEND_TEXT)).await;
        assert_eq!(status, StatusCode::OK, "{receipt}");
        assert_eq!(
            receipt["state"], "accepted",
            "命令身份与握手一致时必须被严格宿主受理：{receipt}"
        );
        assert_eq!(chain.injector.calls(), 0, "不得回落终端注入");

        // 命令信封身份 == clientHello 宣告身份（同一来源，逐字段断言）。
        let handshake = chain
            .ws
            .handshake_client_id()
            .expect("clientHello 必须宣告协议身份");
        assert!(!handshake.is_empty());
        let envelope = &chain.ws.commands()[0]["envelope"];
        assert_eq!(
            envelope["clientId"], handshake,
            "命令协议身份必须与握手同源（不得混入手机 device_id）：{envelope}"
        );
        assert_ne!(
            envelope["clientId"], DEVICE_ID,
            "手机 device_id 不得进入协议信封"
        );
        assert_eq!(envelope["type"], SEND_TEXT_TYPE);
        assert_eq!(envelope["payload"]["text"], SEND_TEXT);

        // 手机 device_id 仍用于 Tuvis 侧归属：zcode_actions 行的 device = 配对设备。
        let device_rows: i64 = chain.store.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM zcode_actions WHERE device_id = ?1 AND state = 'accepted'",
                rusqlite::params![DEVICE_ID],
                |r| r.get(0),
            )
            .expect("zcode_actions 查询")
        });
        assert_eq!(device_rows, 1, "动作归属必须是配对手机 device_id");
    }

    /// 三轮 A 回归 e2e：官方 `fault.command.clientMismatch`（202）必须被**本地分类**为
    /// 冻结码 `client_mismatch`——不透传上游原文、不自动重发、不写能力账本（身份
    /// 错误不是能力失败，不得把 build 误判为不支持该能力）。
    #[tokio::test]
    async fn client_mismatch_fault_classifies_locally_without_resend_or_degrade() {
        let chain = resolver_chain(Arc::new(|| Some("9.9.9.9999".to_owned()))).await;
        // 无条件回 202 clientMismatch（模拟官方对身份不一致的拒绝）。
        chain.ws.set_command_fault("fault.command.clientMismatch");
        let app = router(remote_state(
            &chain.conn,
            chain.hub.clone(),
            chain.injector.clone(),
        ));
        let _session = bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;
        let generation = chain.hub.connection().generation;

        let (status, receipt) =
            post_action(&app, &send_body(ACTION_ID, generation, SEND_TEXT)).await;
        assert_eq!(status, StatusCode::OK, "{receipt}");
        assert_eq!(
            receipt["state"], "unknown",
            "身份错误不伪装成 accepted：{receipt}"
        );
        assert_eq!(
            receipt["reasonCode"],
            codes::CLIENT_MISMATCH,
            "必须是本地冻结分类，而非笼统 unknown：{receipt}"
        );
        let rendered = receipt.to_string();
        assert!(
            !rendered.contains("synthetic upstream text"),
            "上游原文绝不透传到回执：{rendered}"
        );

        // 不自动重发：静置后仍恰一帧命令；不回落终端注入。
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(chain.ws.commands().len(), 1, "身份错误不得触发重发");
        assert_eq!(chain.injector.calls(), 0);

        // 不写能力账本：身份/网络类错误不是能力失败，send 保持候选。
        let key = ledger_key_prefix("9.9.9.9999");
        let rows: i64 = chain.store.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM zcode_capability_evidence WHERE key LIKE ?1 || '%'",
                [&key],
                |r| r.get(0),
            )
            .expect("count")
        });
        assert_eq!(rows, 0, "身份错误不得写 degraded/任何账本行");
        let (status, session) = get_json(
            &app,
            &format!("/m/api/v1/zcode/session?sessionId={SYNTHETIC_TASK_ID}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            session["capabilities"]["send"]["enabled"], true,
            "send 能力不因身份错误被关闭：{session}"
        );

        // 精确匹配负例：只**包含**标识前缀但 ≠ 精确标识的 fault → 不是身份错误，
        // 走既有 unknown 语义（保持候选，不误标 client_mismatch）。
        chain
            .ws
            .set_command_fault("fault.command.clientMismatchPrefix");
        let (status, receipt2) = post_action(
            &app,
            &send_body("act-cm-2", chain.hub.connection().generation, SEND_TEXT),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{receipt2}");
        assert_eq!(receipt2["state"], "unknown", "{receipt2}");
        assert_eq!(
            receipt2["reasonCode"], "unknown",
            "非精确标识不得误分类为 client_mismatch：{receipt2}"
        );
    }

    /// 外部评审 P2 回归 e2e：**实时广播不得覆盖合并目录**。
    ///
    /// GET 经读路径合并 `getView` 目录；随后宿主推一条正常快照（revision 2、换
    /// 模型），Hub 广播的 Session 事件——即 `/zcode/events` 的 `event: session`
    /// 载荷源（`control_frame` 只过滤转发 `ControlEvent.data`，手机
    /// `useZcodeControl` 按它整体覆盖状态）——必须**仍带完整目录**且当前选择随
    /// 宿主更新。修复前泵广播面用原始投影，模型下拉掉回单项。
    #[tokio::test]
    async fn session_broadcast_keeps_full_catalog_across_live_delta() {
        let chain = resolver_chain(Arc::new(|| Some("9.9.9.9999".to_owned()))).await;
        chain.ws.set_model_catalog(serde_json::json!({
            "providers": [
                {"providerId": "synthetic-provider", "models": [
                    {"modelId": "synthetic-model-a", "config": {"optionSpecs": {"reasoningLevel": {"values": ["low", "high"]}}}},
                    {"modelId": "synthetic-model-b", "config": {"optionSpecs": {"reasoningLevel": {"values": ["low"]}}}}
                ]}
            ]
        }));
        let app = router(remote_state(
            &chain.conn,
            chain.hub.clone(),
            chain.injector.clone(),
        ));

        // ---- 1) GET：读路径合并目录，两个模型都在（当前 a）----
        let session = bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;
        let ids: Vec<&str> = session["selection"]["models"]
            .as_array()
            .expect("selection.models 数组")
            .iter()
            .filter_map(|m| m["modelId"].as_str())
            .collect();
        assert_eq!(
            ids,
            ["synthetic-model-a", "synthetic-model-b"],
            "GET 必须给出合并后的完整目录：{session}"
        );
        assert_eq!(session["selection"]["model"], "synthetic-model-a");

        // ---- 2) 订阅 Hub 广播（SSE 会话事件的同源载荷）----
        let mut events = chain.hub.subscribe();

        // ---- 3) 宿主正常推进：注入「换模型」覆盖后发一条 send，假体回 ACK 跟进
        // 快照（revision 2、config.model = b）——这是一条普通实时帧 ----
        chain.ws.set_snapshot_model("synthetic-model-b");
        let generation = chain.hub.connection().generation;
        let (status, receipt) =
            post_action(&app, &send_body(ACTION_ID, generation, SEND_TEXT)).await;
        assert_eq!(status, StatusCode::OK, "{receipt}");
        assert_eq!(receipt["state"], "accepted");

        // ---- 4) 广播 Session 事件（revision 2）：完整目录保留 + 选择随宿主更新 ----
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let payload = loop {
            let event = tokio::time::timeout(Duration::from_secs(2), events.recv())
                .await
                .expect("广播事件读取超时")
                .expect("广播通道不关闭");
            if event.kind != ControlEventKind::Session {
                continue;
            }
            if event.data["revision"].as_u64() != Some(2) {
                continue;
            }
            break event.data;
        };
        assert!(
            tokio::time::Instant::now() < deadline,
            "时限内未取得 revision 2 的 Session 广播"
        );
        assert_eq!(
            payload["selection"]["model"], "synthetic-model-b",
            "当前选择必须随宿主快照更新：{payload}"
        );
        let ids: Vec<&str> = payload["selection"]["models"]
            .as_array()
            .expect("实时广播必须仍带 selection.models")
            .iter()
            .filter_map(|m| m["modelId"].as_str())
            .collect();
        assert_eq!(
            ids,
            ["synthetic-model-a", "synthetic-model-b"],
            "实时帧不得覆盖合并目录（P2）：{payload}"
        );

        // ---- 5) GET 再次核对：实时帧之后目录仍在 ----
        let (status, session_after) = get_json(
            &app,
            &format!("/m/api/v1/zcode/session?sessionId={SYNTHETIC_TASK_ID}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let ids: Vec<&str> = session_after["selection"]["models"]
            .as_array()
            .expect("selection.models 数组")
            .iter()
            .filter_map(|m| m["modelId"].as_str())
            .collect();
        assert_eq!(
            ids,
            ["synthetic-model-a", "synthetic-model-b"],
            "实时帧后的 GET 仍须保留完整目录：{session_after}"
        );
    }

    /// T9 补腿 e2e（brief 验收「pending 卡首答确认」）：未知 build 的会话快照带一张
    /// 合成 AskUserQuestion 单选卡 → resolver 候选开放 single_select → 提交一条真实
    /// Answer（经生产 check_answer_precheck/authorize/build_user_answer 全链）→
    /// 宿主撤卡 + revision 前进 → 账本 confirmed；全程**恰一条**答案命令帧
    /// （resolveInteraction，无探针文本、无自动重发）。
    ///
    /// 确认走两条生产路径之一（都断言接受）：派发内 `wait_host_cleared` 命中 →
    /// 回执 `confirmed`、回执终态落账（判据词 `pending_cleared`）；或回执 accepted
    /// 后事件泵观察「目标卡撤下 + revision 前进」先落账（判据词
    /// `pending_cleared+revision_advanced`）。两条路径都是同一 unknown-build key 上
    /// 恰一条 confirmed 行。
    #[tokio::test]
    async fn unknown_build_answer_confirms_pending_without_probe_message() {
        let unknown_build: HostBuildProbe = Arc::new(|| Some("9.9.9.9999".to_owned()));
        let chain = resolver_chain(unknown_build).await;
        // 初始快照带合成单选卡（须在 connect 前注入）。
        chain.ws.set_pending_card(synthetic_user_input_card());
        let app = router(remote_state(
            &chain.conn,
            chain.hub.clone(),
            chain.injector.clone(),
        ));
        let generation = chain.hub.connection().generation;
        let key = ledger_key_prefix("9.9.9.9999");

        // ---- 1) resolver 候选开放：卡形状在场 → single_select 候选可用（无原因码）----
        let session = bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;
        assert_eq!(
            session["pending"][0]["interactionId"], ANSWER_INTERACTION_ID,
            "合成卡必须随真实投影上会话视图：{session}"
        );
        assert_eq!(
            session["capabilities"]["singleSelect"]["enabled"], true,
            "未知 build 上 user_input 卡形状必须开放 single_select 候选：{session}"
        );
        assert!(
            session["capabilities"]["singleSelect"]["reasonCode"].is_null(),
            "候选开放不带原因码（UI 只见可用）：{session}"
        );
        assert_eq!(
            session["capabilities"]["approvalReply"]["enabled"], false,
            "无 permission 形状不得开放审批：{session}"
        );

        // ---- 2) 提交一条真实 Answer：回执 confirmed（宿主撤卡因果终态）----
        // （RED 证据：假体跟进快照不撤卡时，wait_host_cleared 到点未命中 → 回执停在
        // accepted，本断言失败（10s 窗）——「宿主未撤卡不得转正」的可证伪面。）
        let (status, receipt) = post_action(&app, &answer_body(ACTION_ID, generation)).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "候选开放即可真实作答（A 策略）：{receipt}"
        );
        assert_eq!(
            receipt["state"], "confirmed",
            "宿主撤下目标卡后 Answer 必须拿到因果终态 confirmed：{receipt}"
        );
        assert_eq!(
            chain.ws.commands().len(),
            1,
            "恰一条答案命令帧：{:#?}",
            chain.ws.commands()
        );
        let envelope = &chain.ws.commands()[0]["envelope"];
        assert_eq!(envelope["type"], RESOLVE_INTERACTION_TYPE);
        assert_eq!(
            envelope["payload"]["interactionId"], ANSWER_INTERACTION_ID,
            "答案命令必须精确指向宿主卡：{envelope}"
        );
        assert_eq!(
            envelope["payload"]["answer"]["content"]["answers"][ANSWER_QUESTION_TEXT],
            ANSWER_OPTION_VALUE,
            "单选答案以宿主题干为键、回传宿主原值：{envelope}"
        );
        assert_eq!(envelope["clientId"], PROTOCOL_CLIENT_ID);
        assert_eq!(chain.injector.calls(), 0, "官方路径不得回落终端注入");

        // ---- 3) 宿主撤卡 + revision 前进：GET 会话 pending 清空、水位 2 ----
        let cleared = async {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                let (_, body) = get_json(
                    &app,
                    &format!("/m/api/v1/zcode/session?sessionId={SYNTHETIC_TASK_ID}"),
                )
                .await;
                if body["revision"].as_u64() == Some(2)
                    && body["pending"].as_array().is_some_and(|cards| {
                        cards
                            .iter()
                            .all(|card| card["interactionId"] != ANSWER_INTERACTION_ID)
                    })
                {
                    return true;
                }
                if tokio::time::Instant::now() >= deadline {
                    return false;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        assert!(
            cleared.await,
            "作答后宿主必须撤下目标卡且 revision 前进（确认判据的可观察证据）"
        );

        // ---- 4) 确认流转：账本 confirmed（两条生产路径任一，判据词按实际走法）----
        wait_until(|| {
            chain.store.with(|c| {
                c.query_row(
                    "SELECT state FROM zcode_capability_evidence WHERE key LIKE ?1 || '%' AND capability = 'single_select'",
                    rusqlite::params![key],
                    |r| r.get::<_, String>(0),
                )
                .ok()
                .as_deref()
                == Some("confirmed")
            })
        })
        .await;
        assert_eq!(
            capability_ledger_state(&chain.store, &key, "single_select"),
            "confirmed"
        );
        assert!(
            matches!(
                capability_ledger_evidence(&chain.store, &key, "single_select").as_str(),
                "pending_cleared" | "pending_cleared+revision_advanced"
            ),
            "confirmed 判据词必须是两条生产路径之一：{}",
            capability_ledger_evidence(&chain.store, &key, "single_select")
        );

        // ---- 5) 无探针消息：业务请求序列逐条固定 + 静置观察窗仍恰一帧 ----
        let business = upstream_business_requests(&chain.ws.log());
        assert_eq!(
            business,
            vec![
                BOOTSTRAP_REQUEST.to_owned(),
                WORKSPACE_LIST_REQUEST.to_owned(),
                WORKSPACE_BRIDGE_OPEN.to_owned(),
                CONTROLLER_SUBSCRIBE_METHOD.to_owned(),
                WORKSPACE_BRIDGE_OPEN.to_owned(),
                AGENT_HELLO_METHOD.to_owned(),
                AGENT_CLIENT_HELLO_METHOD.to_owned(),
                AGENT_SUBSCRIBE_CONVERSATION_METHOD.to_owned(),
                AGENT_SEND_COMMAND_METHOD.to_owned(),
            ],
            "业务请求序列必须恰为 bind/订阅 + 用户的一条 answer（零探针）：{business:?}"
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(
            chain.ws.commands().len(),
            1,
            "静置期后仍只允许一帧命令信封（零探针、零重发）"
        );
    }

    /// 失败场景：宿主显式 `rejected` ACK → 回执 `rejected`、终态审计、绝不重发。
    ///
    /// 假官方 WS 收回真实 ACK 形状 `{"status":"rejected"}`；生产 `classify_ack` 映射为
    /// `Rejected`，`record_result` 落终态行 + 终态审计。静置观察窗证明无自动重发。
    #[tokio::test]
    async fn rejected_ack_is_terminal_without_resend() {
        let chain = full_chain(send_policy()).await;
        chain.ws.set_ack(AckMode::Rejected);
        let app = router(remote_state(
            &chain.conn,
            chain.hub.clone(),
            chain.injector.clone(),
        ));
        let generation = chain.hub.connection().generation;
        bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;

        let (status, receipt) = post_action(
            &app,
            &send_body("act-rejected-1", generation, "宿主显式拒绝的合成正文"),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "rejected 也是已受理的动作结果：{receipt}"
        );
        assert_eq!(receipt["state"], "rejected");
        assert!(
            receipt["reasonCode"].is_null(),
            "显式拒绝不带原因码：{receipt}"
        );
        assert_eq!(chain.ws.commands().len(), 1, "rejected 后不得自动重发");
        assert_eq!(ledger_state(&chain.store, "act-rejected-1"), "rejected");
        assert_eq!(audit_rows(&chain.store, "zcode_send", "started"), 1);
        assert_eq!(audit_rows(&chain.store, "zcode_send", "rejected"), 1);

        // 静置观察窗：生产没有重发计时器，第一百毫秒也不得出现第二帧。
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(chain.ws.commands().len(), 1, "静置期后仍只允许一帧");
    }

    /// 失败场景：无法解释的 ACK（`{}`）→ 保守 `unknown`，恰一帧、绝不自动重发。
    #[tokio::test]
    async fn malformed_ack_is_unknown_without_resend() {
        let chain = full_chain(send_policy()).await;
        chain.ws.set_ack(AckMode::Malformed);
        let app = router(remote_state(
            &chain.conn,
            chain.hub.clone(),
            chain.injector.clone(),
        ));
        let generation = chain.hub.connection().generation;
        bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;

        let (status, receipt) = post_action(
            &app,
            &send_body("act-malformed-1", generation, "无法解释应答的合成正文"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{receipt}");
        assert_eq!(receipt["state"], "unknown", "无法解释的 ACK 必须保守未知");
        assert_eq!(receipt["reasonCode"], codes::UNKNOWN);
        assert_eq!(chain.ws.commands().len(), 1, "unknown 不得自动重发");
        assert_eq!(ledger_state(&chain.store, "act-malformed-1"), "unknown");
        assert_eq!(audit_rows(&chain.store, "zcode_send", "started"), 1);
        assert_eq!(audit_rows(&chain.store, "zcode_send", "unknown"), 1);

        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(chain.ws.commands().len(), 1, "静置期后仍只允许一帧");
    }

    /// 失败场景：生产默认全关策略下 send → `needs_evidence`（HTTP 409）。
    ///
    /// 能力闸在 bind 之前拒绝：零上游帧、零业务帧（不 bind、不订阅）、零账本行、
    /// 零审计。第二台 Hub 用默认矩阵，生产默认（`ZcodeHub::new`）不受测试策略影响。
    #[tokio::test]
    async fn capability_closed_send_is_needs_evidence_with_zero_side_effects() {
        assert!(
            !CapabilityView::default().send.enabled,
            "生产默认矩阵必须全关"
        );
        let chain = full_chain(send_policy()).await;
        let closed = second_hub(&chain, CapabilityView::default()).await;
        let app = router(remote_state(
            &chain.conn,
            closed.clone(),
            chain.injector.clone(),
        ));
        let generation = closed.connection().generation;
        let before = chain.ws.log();

        let (status, body) = post_action(
            &app,
            &send_body("act-closed-1", generation, "能力关闭时的合成正文"),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "能力闸拒绝必须 409：{body}");
        assert_eq!(body["error"], codes::NEEDS_EVIDENCE);
        assert_eq!(chain.ws.commands().len(), 0, "能力全关零上游帧");
        assert_eq!(
            chain.ws.log(),
            before,
            "能力闸必须在 bind 前拒绝：零订阅/零业务帧"
        );
        assert_eq!(ledger_rows(&chain.store), 0, "未派发不得起账");
        assert_eq!(audit_rows(&chain.store, "zcode_send", "started"), 0);
        assert_eq!(audit_rows(&chain.store, "zcode_send", "accepted"), 0);
    }

    /// 整进程重启：第一次 OAuth + 自动连接后**丢弃**旧 AuthService/Hub，新进程只
    /// 重新构造 AuthService/Hub 并从共享 fake 系统存储恢复 → 第二次 terminal token /
    /// WS 配对；OAuth 交换仍只有第一次那一次（不二次授权）。
    #[tokio::test]
    async fn whole_new_process_state_reuses_vault_without_oauth() {
        let world = PersistentWorld::start().await;
        let (auth, hub) = world.oauth_and_auto_connect(send_policy()).await;
        assert_eq!(world.fake.oauth_exchanges(), 1, "首次 OAuth 交换必须恰一次");
        assert_eq!(
            world.fake.terminal_token_requests(),
            1,
            "首次自动连接现取一次 terminal token"
        );
        assert_eq!(hub.connection().state, ConnectionState::Paired);
        assert_eq!(
            world.vault.stored().expect("授权 JWT 已落 fake 存储").jwt,
            SYNTHETIC_JWT,
            "持久记录必须来自真实授权交换"
        );
        let first_hub_generation = hub.connection().generation;

        // 进程退出：显式断开旧连接（保留账号），再丢弃旧 AuthService/Hub。
        let closed = hub.disconnect().await;
        assert_eq!(closed.state, ConnectionState::Offline);
        drop(hub);
        drop(auth);

        // 新进程：全新的 AuthService（无内存 JWT）+ 全新 Hub，只共享 fake 持久存储。
        let fresh_auth = world.new_auth();
        assert!(
            !fresh_auth.status().authorized,
            "新建 AuthService 不得携带旧进程的内存授权"
        );
        let fresh_hub = world.new_hub(fresh_auth.clone(), send_policy());
        let restored = fresh_hub.restore_authorization().await;
        assert!(restored.authorized, "启动恢复必须从持久存储取回授权");
        fresh_hub.start_auto_connect();
        wait_paired(&fresh_hub).await;

        let oauth_exchanges_after_second_hub = world.fake.oauth_exchanges();
        let terminal_token_requests_after_second_hub = world.fake.terminal_token_requests();
        assert_eq!(
            oauth_exchanges_after_second_hub, 1,
            "恢复路径绝不二次 OAuth"
        );
        assert_eq!(
            terminal_token_requests_after_second_hub, 2,
            "第二次连接必须重新现取 terminal token"
        );
        assert_eq!(
            fresh_hub.connection().state,
            ConnectionState::Paired,
            "新进程必须用恢复的身份重新配对"
        );
        assert!(
            fresh_hub.connection().generation >= first_hub_generation,
            "新 Hub 是独立生命周期"
        );
        assert_eq!(world.vault.save_count(), 1, "全程只允许一次授权落库");
        assert_eq!(world.vault.load_count(), 1, "恢复必须恰好读一次持久记录");
        assert_eq!(
            world.ws.accepted(),
            2,
            "每个进程各建立一条 relay 连接（旧连接已断开）"
        );
    }

    /// 恢复授权后能力矩阵仍按生产默认全关（宿主证据门），send 依旧 409 且零上游帧。
    #[tokio::test]
    async fn default_closed_capabilities_remain_closed_after_restore() {
        let world = PersistentWorld::start().await;
        let (auth, hub) = world
            .oauth_and_auto_connect(CapabilityView::default())
            .await;
        hub.disconnect().await;
        drop(hub);
        drop(auth);

        let (status, _fresh_auth, second_hub) = world.restart(CapabilityView::default()).await;
        assert!(status.authorized, "重启后应已从持久存储恢复授权");
        wait_paired(&second_hub).await;
        let app = router(remote_state(
            &world.conn,
            second_hub.clone(),
            Arc::new(RecordingInjector::default()),
        ));
        let second_session = bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;

        for capability in [
            "send",
            "singleSelect",
            "multiSelect",
            "freeText",
            "interrupt",
            "approvalReply",
            "model",
            "thoughtLevel",
        ] {
            assert_eq!(
                second_session["capabilities"][capability]["enabled"], false,
                "恢复后 {capability} 仍必须默认关闭：{second_session}"
            );
            assert_eq!(
                second_session["capabilities"][capability]["reasonCode"],
                codes::NEEDS_EVIDENCE,
                "默认关闭必须给出 needs_evidence 原因：{second_session}"
            );
        }

        // 证据门：即使已恢复并配对，默认关闭的 send 仍不得下发上游业务命令。
        let generation = second_hub.connection().generation;
        // 只比较**业务请求**白名单（`upstream_business_requests`，见其模块级文档）。
        let upstream_before_send = upstream_business_requests(&world.ws.log());
        let (http_status, body) = post_action(
            &app,
            &send_body(
                "act-restored-closed-1",
                generation,
                "恢复后默认关闭的合成正文",
            ),
        )
        .await;
        assert_eq!(
            http_status,
            StatusCode::CONFLICT,
            "恢复不得放宽能力闸：{body}"
        );
        assert_eq!(body["error"], codes::NEEDS_EVIDENCE);
        assert_eq!(world.ws.commands().len(), 0, "默认关闭时零业务命令帧");
        assert_eq!(
            upstream_business_requests(&world.ws.log()),
            upstream_before_send,
            "能力闸必须在 bind 前拒绝：零新增业务请求（bind/订阅/hello/initialize/命令）"
        );
    }

    /// 业务请求白名单（bind/订阅/hello/initialize/发送命令）：假体日志同时会收到
    /// 生产对每个 RPC 帧的传输层 `rpc-frame-ack`（入站，不是业务请求，也可能在
    /// ready 之后才到），它不在白名单内；白名单本身就是要断言的项。
    fn upstream_business_requests(log: &[String]) -> Vec<String> {
        log.iter()
            .filter(|method| {
                matches!(
                    method.as_str(),
                    BOOTSTRAP_REQUEST
                        | WORKSPACE_LIST_REQUEST
                        | WORKSPACE_BRIDGE_OPEN
                        | AGENT_HELLO_METHOD
                        | AGENT_CLIENT_HELLO_METHOD
                        | CONTROLLER_SUBSCRIBE_METHOD
                        | AGENT_SUBSCRIBE_CONVERSATION_METHOD
                        | AGENT_SEND_COMMAND_METHOD
                )
            })
            .cloned()
            .collect::<Vec<_>>()
    }

    /// 用户断开（持久 auto=false）或忘记授权后重启：新进程零 WS、零 terminal token。
    #[tokio::test]
    async fn paused_or_forgotten_restart_has_zero_upstream() {
        // ---- 1) 用户主动断开：保留凭据，但重启后不得自动连接 ----
        let paused_world = PersistentWorld::start().await;
        let (paused_auth, paused_hub) = paused_world.oauth_and_auto_connect(send_policy()).await;
        let paused_view = paused_hub
            .disconnect_requested()
            .await
            .expect("用户断开必须持久化 auto=false");
        assert_eq!(paused_view.state, ConnectionState::Offline);
        assert_eq!(
            paused_world.vault.stored().map(|record| record.jwt),
            Some(SYNTHETIC_JWT.to_owned()),
            "断开不清账号 JWT"
        );
        drop(paused_hub);
        drop(paused_auth);
        let paused_ws_before_restart = paused_world.ws.accepted();
        let paused_tokens_before_restart = paused_world.fake.terminal_token_requests();

        let (paused_status, _paused_auth, paused_restarted) =
            paused_world.restart(send_policy()).await;
        assert!(
            paused_status.authorized,
            "重启恢复仍应看到已保存的授权（只是不自动连接）"
        );
        wait_until(|| paused_restarted.auto_attempt_count() >= 1).await;
        // 观察窗：给 worker 足够时间证明它**不会**在 gate 失败后仍发起连接。
        tokio::time::sleep(Duration::from_millis(100)).await;
        let paused_restart_ws = paused_world.ws.accepted() - paused_ws_before_restart;
        let paused_restart_tokens =
            paused_world.fake.terminal_token_requests() - paused_tokens_before_restart;
        assert_eq!(paused_restart_ws, 0, "断开关机后重启不得新开 WS");
        assert_eq!(
            paused_restart_tokens, 0,
            "断开关机后重启不得请求 terminal token"
        );

        // ---- 2) 忘记授权：删除持久记录，重启后既不连接也不恢复 ----
        let forgotten_world = PersistentWorld::start().await;
        let (forgotten_auth, forgotten_hub) =
            forgotten_world.oauth_and_auto_connect(send_policy()).await;
        let forgotten_view = forgotten_hub
            .forget_authorization()
            .await
            .expect("忘记授权必须成功");
        assert_eq!(forgotten_view.state, ConnectionState::NeedsAuth);
        assert!(
            forgotten_world.vault.stored().is_none(),
            "忘记必须删除持久记录"
        );
        drop(forgotten_hub);
        drop(forgotten_auth);
        let forgotten_ws_before_restart = forgotten_world.ws.accepted();
        let forgotten_tokens_before_restart = forgotten_world.fake.terminal_token_requests();

        let (forgotten_status, _forgotten_auth, forgotten_restarted) =
            forgotten_world.restart(send_policy()).await;
        assert!(!forgotten_status.authorized, "忘记后重启不得恢复授权");
        wait_until(|| forgotten_restarted.auto_attempt_count() >= 1).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let forgotten_restart_ws = forgotten_world.ws.accepted() - forgotten_ws_before_restart;
        let forgotten_restart_tokens =
            forgotten_world.fake.terminal_token_requests() - forgotten_tokens_before_restart;
        assert_eq!(forgotten_restart_ws, 0, "忘记后重启不得新开 WS");
        assert_eq!(
            forgotten_restart_tokens, 0,
            "忘记后重启不得请求 terminal token"
        );
        assert_eq!(
            forgotten_world.vault.load_count(),
            1,
            "重启只读一次已删除的持久记录，绝不重新保存"
        );
        assert_eq!(
            forgotten_world.vault.save_count(),
            1,
            "忘记后不得有新的授权落库"
        );
    }

    /// 自动连接只负责配对：整条链零业务命令帧、零账本行、零终端注入。
    #[tokio::test]
    async fn auto_connection_only_never_dispatches_messages() {
        let world = PersistentWorld::start().await;
        let (_auth, hub) = world.oauth_and_auto_connect(send_policy()).await;
        assert_eq!(hub.connection().state, ConnectionState::Paired);
        // 观察窗：配对完成后再等一会儿，证明没有任何“自动补发/自动动作”。
        tokio::time::sleep(Duration::from_millis(150)).await;

        let all_business_command_frames = world.ws.commands().len();
        assert_eq!(
            all_business_command_frames, 0,
            "自动连接不得派发任何业务命令帧"
        );
        assert!(
            !world
                .ws
                .log()
                .iter()
                .any(|method| method == AGENT_SEND_COMMAND_METHOD),
            "自动连接日志不得出现 sendConversationCommandV4：{:?}",
            world.ws.log()
        );
        assert_eq!(ledger_rows(&world.store()), 0, "自动连接不得起动作账");
        assert_eq!(audit_rows(&world.store(), "zcode_send", "started"), 0);
        assert_eq!(audit_rows(&world.store(), "zcode_send", "accepted"), 0);
    }
    // 仅在真实后端的第二次刷新入口加闩，其他调用全部透传生产 PartsBackend。
    struct PriorityRefreshGate {
        inner: PartsBackend,
        calls: AtomicUsize,
        armed: std::sync::atomic::AtomicBool,
        hold_stop: bool,
        entered: tokio::sync::Notify,
        release: tokio::sync::Semaphore,
    }

    impl HubBackend for PriorityRefreshGate {
        fn pending_inbound(&self) -> Option<Arc<AtomicUsize>> {
            self.inner.pending_inbound()
        }
        fn authorize<'a>(
            &'a self,
            p: OAuthProvider,
            o: OpenAuthorize,
        ) -> futures::future::BoxFuture<'a, ZResult<()>> {
            self.inner.authorize(p, o)
        }
        fn connect<'a>(
            &'a self,
            r: DeviceRoute,
        ) -> futures::future::BoxFuture<'a, ZResult<super::super::types::ConnectionView>> {
            self.inner.connect(r)
        }
        fn disconnect<'a>(&'a self) -> futures::future::BoxFuture<'a, ()> {
            self.inner.disconnect()
        }
        fn reset<'a>(&'a self, g: u64) -> futures::future::BoxFuture<'a, ()> {
            self.inner.reset(g)
        }
        fn bridge_epoch(&self) -> Option<u64> {
            self.inner.bridge_epoch()
        }
        fn bind_session<'a>(
            &'a self,
            k: &'a TargetKey,
        ) -> futures::future::BoxFuture<'a, ZResult<super::super::types::BoundTarget>> {
            self.inner.bind_session(k)
        }
        fn cached_session_target<'a>(
            &'a self,
            k: &'a TargetKey,
        ) -> futures::future::BoxFuture<'a, ZResult<super::super::types::BoundTarget>> {
            self.inner.cached_session_target(k)
        }
        fn refresh_session_target<'a>(
            &'a self,
            k: &'a TargetKey,
        ) -> futures::future::BoxFuture<'a, ZResult<super::super::types::BoundTarget>> {
            Box::pin(async move {
                if !self.hold_stop
                    && self.armed.load(Ordering::SeqCst)
                    && self.calls.fetch_add(1, Ordering::SeqCst) == 1
                {
                    self.entered.notify_one();
                    let _permit = self.release.acquire().await.unwrap();
                }
                self.inner.refresh_session_target(k).await
            })
        }
        fn session<'a>(
            &'a self,
            t: &'a super::super::types::BoundTarget,
        ) -> futures::future::BoxFuture<'a, ZResult<super::super::types::SessionView>> {
            self.inner.session(t)
        }
        fn bound_workspace_path(&self, s: &str) -> Option<String> {
            self.inner.bound_workspace_path(s)
        }
        fn execute<'a>(
            &'a self,
            c: &'a super::super::types::ActionContext,
            t: &'a super::super::types::BoundTarget,
            a: &'a super::super::types::ControlAction,
        ) -> futures::future::BoxFuture<'a, ZResult<super::super::types::ActionReceipt>> {
            self.inner.execute(c, t, a)
        }
        fn execute_stop_staged<'a>(
            &'a self,
            c: &'a super::super::types::ActionContext,
            t: &'a super::super::types::BoundTarget,
            a: &'a super::super::types::ControlAction,
            q: Option<&'a super::super::local_queue::types::PriorityQueueExpectation>,
            deadline: Option<tokio::time::Instant>,
        ) -> futures::future::BoxFuture<
            'a,
            super::super::command::PreparedResult<super::super::types::ActionReceipt>,
        > {
            Box::pin(async move {
                if self.hold_stop && self.armed.load(Ordering::SeqCst) {
                    self.entered.notify_one();
                    let _permit = self.release.acquire().await.unwrap();
                }
                self.inner.execute_stop_staged(c, t, a, q, deadline).await
            })
        }
        fn execute_prepared<'a>(
            &'a self,
            c: &'a super::super::types::ActionContext,
            t: &'a super::super::types::BoundTarget,
            b: &'a super::super::command::PreparedSend,
            h: Option<&'a super::super::types::HeldQueueChoice>,
            q: Option<&'a super::super::local_queue::types::PriorityQueueExpectation>,
            s: bool,
            deadline: Option<tokio::time::Instant>,
        ) -> futures::future::BoxFuture<
            'a,
            super::super::command::PreparedResult<super::super::types::ActionReceipt>,
        > {
            self.inner.execute_prepared(c, t, b, h, q, s, deadline)
        }
        fn existing_receipt<'a>(
            &'a self,
            c: &'a super::super::types::ActionContext,
            a: &'a super::super::types::ControlAction,
        ) -> futures::future::BoxFuture<'a, ZResult<Option<super::super::types::ActionReceipt>>>
        {
            self.inner.existing_receipt(c, a)
        }
        fn policy(&self) -> CapabilityView {
            self.inner.policy()
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_priority_refresh_after_claim_cannot_write_after_budget() {
        priority_gate_after_claim_cannot_write_after_budget(false).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_priority_stop_after_refresh_cannot_write_after_budget() {
        priority_gate_after_claim_cannot_write_after_budget(true).await;
    }

    async fn priority_gate_after_claim_cannot_write_after_budget(hold_stop: bool) {
        let (_workspace_dir, workspace_path) = temporary_workspace();
        let fake = FakeOfficialHttp::start().await;
        let http = loopback_http();
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let ws = spawn_ws_handshake_with_workspace(listener, &workspace_path);
        let conn = shared_conn();
        seed(&conn);
        let store = DeviceStore::Owned(conn.clone());
        let (parts, events, lag) =
            PartsBackend::production_test(store.clone(), auth, ws.origin.clone());
        let bridge = parts.pump_bridge();
        let backend = Arc::new(PriorityRefreshGate {
            inner: parts,
            calls: AtomicUsize::new(0),
            armed: std::sync::atomic::AtomicBool::new(false),
            hold_stop,
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Semaphore::new(0),
        });
        let mut policy = send_policy();
        policy.interrupt = CapabilityFlag {
            enabled: true,
            reason_code: None,
        };
        let hub = Arc::new(ZcodeHub::with_pump_and_lag(
            store.clone(),
            backend.clone(),
            policy,
            events,
            bridge,
            lag,
        ));
        hub.mark_authorized_for_test();
        hub.connect().await.expect("连接");
        store.with(|c| try_set_setting_conn(c, KEY_ENABLED, "true").unwrap());
        let (queue, _) = hub.install_queue();
        queue.recover().await.unwrap();
        let injector = Arc::new(RecordingInjector::default());
        let app = router(remote_state_with_project(
            &conn,
            hub.clone(),
            injector,
            &workspace_path,
        ));
        bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;
        queue.start();
        ws.begin_running("A-execution");
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if hub.session(&synthetic_target()).await.is_ok_and(|v| {
                    v.control
                        .as_ref()
                        .is_some_and(|c| !c.active_works.is_empty())
                }) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("运行态");
        for text in ["B", "C"] {
            let body = serde_json::json!({"requestId": format!("deadline-{text}"), "sessionId": SYNTHETIC_TASK_ID, "draft": {"text": text, "attachments": []}});
            assert_eq!(post_queue(&app, "enqueue", &body).await.0, StatusCode::OK);
        }
        let path = format!("/m/api/v1/zcode/local-queue?sessionId={SYNTHETIC_TASK_ID}");
        let (_, before) = get_json(&app, &path).await;
        let items = before["items"].as_array().unwrap();
        let ids: Vec<_> = items.iter().map(|i| i["itemId"].clone()).collect();
        let selected = items.iter().find(|i| i["textPreview"] == "C").unwrap();
        let request = serde_json::json!({"requestId":"deadline-priority", "itemId":selected["itemId"], "expectedVersion":selected["itemVersion"], "confirmStop":true, "expectedExecutionId":"A-execution"});
        backend.calls.store(0, Ordering::SeqCst);
        backend.armed.store(true, Ordering::SeqCst);
        let caller_app = app.clone();
        let caller =
            tokio::spawn(async move { post_queue(&caller_app, "prioritize", &request).await });
        tokio::time::timeout(Duration::from_secs(5), backend.entered.notified())
            .await
            .expect("第二次刷新必须到达闩");
        store.with(|c| {
            let claimed: i64 = c.query_row("SELECT stop_claimed FROM zcode_queue_operations WHERE request_id='deadline-priority'", [], |r| r.get(0)).unwrap();
            assert_eq!(claimed, 1, "闩必须位于 stop claim 后");
        });
        let (status, operation) = caller.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{operation}");
        assert!(ws.commands().is_empty(), "预算结束前不得写 stop/send");
        backend.release.add_permits(1);
        let settled = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let state: String = store.with(|c| c.query_row("SELECT operation_state FROM zcode_queue_operations WHERE request_id='deadline-priority'", [], |r| r.get(0)).unwrap());
                if state != "in_flight" || !ws.commands().is_empty() { break state; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await;
        assert!(
            ws.commands().is_empty(),
            "超时后释放刷新不得写 stop/send: {:?}",
            ws.commands()
        );
        let (_, after) = get_json(&app, &path).await;
        let after_ids: Vec<_> = after["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["itemId"].clone())
            .collect();
        assert_eq!(after_ids, ids, "超时后队列必须原位");
        assert!(
            settled.is_ok(),
            "超时后操作必须收口并可恢复，返回值: {operation}"
        );
        queue.shutdown();
    }

    /// Q7：真实 router → 生产队列服务/worker → 生产 Hub/CommandSender → 回环假 wire。
    ///
    /// 不是直接调用 service：B/C 经 `POST /local-queue/enqueue` 持久化，C 经
    /// `POST /local-queue/prioritize` 触发一次 stop + 一次 send；假宿主清掉 A 后，
    /// 生产 stop 终态判据满足，C 成为唯一到达 wire 的正文，B 留队且队列暂停。
    #[tokio::test]
    async fn outbox_http_priority_stop_and_send_cross_production_wire() {
        use crate::services::zcode_control::command::STOP_TYPE;
        let (_workspace_dir, workspace_path) = temporary_workspace();
        let mut policy = send_policy();
        policy.interrupt = CapabilityFlag {
            enabled: true,
            reason_code: None,
        };
        let chain = full_chain_with_workspace(policy, &workspace_path).await;
        chain
            .store
            .with(|c| try_set_setting_conn(c, KEY_ENABLED, "true").unwrap());
        let (queue, _) = chain.hub.install_queue();
        queue.recover().await.expect("queue recovery");
        let app = router(remote_state_with_project(
            &chain.conn,
            chain.hub.clone(),
            chain.injector.clone(),
            &workspace_path,
        ));
        bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;
        queue.start();
        chain.ws.begin_running("A-execution");
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if chain.hub.session(&synthetic_target()).await.is_ok_and(|v| {
                    v.control
                        .as_ref()
                        .is_some_and(|c| !c.active_works.is_empty())
                }) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("synthetic A running");

        let enqueue = |text: &str| {
            serde_json::json!({
                "requestId": format!("http-{text}"),
                "sessionId": SYNTHETIC_TASK_ID,
                "draft": {"text": text, "attachments": []},
            })
        };
        assert_eq!(
            post_queue(&app, "enqueue", &enqueue("B")).await.0,
            StatusCode::OK
        );
        assert_eq!(
            post_queue(&app, "enqueue", &enqueue("C")).await.0,
            StatusCode::OK
        );
        assert!(chain.ws.commands().is_empty(), "忙态入队必须零上游帧");

        let (_, view) = get_json(
            &app,
            &format!("/m/api/v1/zcode/local-queue?sessionId={SYNTHETIC_TASK_ID}"),
        )
        .await;
        let items = view["items"].as_array().expect("队列项数组");
        assert_eq!(items.len(), 2, "B/C 必须立即可见：{view}");
        let c = items
            .iter()
            .find(|item| item["textPreview"] == "C")
            .expect("C 在队列中");
        let c_id = c["itemId"].as_str().expect("C itemId").to_owned();
        let c_version = c["itemVersion"].as_u64().expect("C itemVersion");
        let (status, operation) = post_queue(
            &app,
            "prioritize",
            &serde_json::json!({
                "requestId": "http-priority-C",
                "itemId": c_id,
                "expectedVersion": c_version,
                "confirmStop": true,
                "expectedExecutionId": "A-execution",
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "priority 必须受理：{operation}");
        assert_eq!(
            operation["state"], "completed",
            "stop 终态确认后只派 C，operation 必须 completed：{operation}"
        );

        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if chain.ws.commands().len() >= 2 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("stop + C 应到达假 wire");
        let commands = chain.ws.commands();
        let stops = commands
            .iter()
            .filter(|command| command["envelope"]["type"] == STOP_TYPE)
            .count();
        let sends = commands
            .iter()
            .filter(|command| command["envelope"]["type"] == SEND_TEXT_TYPE)
            .collect::<Vec<_>>();
        assert_eq!(stops, 1, "只允许一次定向 stop：{commands:?}");
        assert_eq!(sends.len(), 1, "只允许发送 C 一条：{commands:?}");
        assert_eq!(sends[0]["envelope"]["payload"]["text"], "C");
        assert_eq!(chain.ws.send_acks().len(), 2, "stop/send 各一次 ACK");

        // 同 requestId 重放（客户端取消/重连后查询）只返回原操作，绝不再停/再发。
        let (replay_status, replay) = post_queue(
            &app,
            "prioritize",
            &serde_json::json!({
                "requestId": "http-priority-C",
                "itemId": c_id,
                "expectedVersion": c_version,
                "confirmStop": true,
                "expectedExecutionId": "A-execution",
            }),
        )
        .await;
        assert_eq!(
            replay_status,
            StatusCode::OK,
            "重放必须取回原操作：{replay}"
        );
        assert_eq!(replay, operation, "重放回执必须逐字段一致");
        assert_eq!(chain.ws.commands().len(), 2, "重放不得产生第二停/第二发");

        let (_, after) = get_json(
            &app,
            &format!("/m/api/v1/zcode/local-queue?sessionId={SYNTHETIC_TASK_ID}"),
        )
        .await;
        assert_eq!(after["autoDrain"], false, "插队后其余项必须暂停");
        assert!(
            after["items"]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item["textPreview"] == "B")),
            "B 必须留队：{after}"
        );
        queue.shutdown();
    }

    /// 已写 stop 的业务 ACK 丢失时，HTTP 重放不得重复 stop 或发送队列项。
    #[tokio::test]
    async fn c01_http_priority_lost_stop_ack_keeps_queue_and_never_replays() {
        let (_workspace_dir, workspace_path) = temporary_workspace();
        let mut policy = send_policy();
        policy.interrupt = CapabilityFlag {
            enabled: true,
            reason_code: None,
        };
        let chain = full_chain_with_workspace(policy, &workspace_path).await;
        chain
            .store
            .with(|c| try_set_setting_conn(c, KEY_ENABLED, "true").unwrap());
        let (queue, _) = chain.hub.install_queue();
        queue.recover().await.expect("queue recovery");
        let app = router(remote_state_with_project(
            &chain.conn,
            chain.hub.clone(),
            chain.injector.clone(),
            &workspace_path,
        ));
        bind_and_wait_ready(&app, SYNTHETIC_TASK_ID).await;
        queue.start();
        chain.ws.begin_running("A-execution");
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if chain.hub.session(&synthetic_target()).await.is_ok_and(|v| {
                    v.control.as_ref().is_some_and(|c| {
                        c.active_works
                            .iter()
                            .any(|w| w.foreground_execution_id.as_deref() == Some("A-execution"))
                    })
                }) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("运行态必须可见");
        for text in ["B", "C"] {
            let body = serde_json::json!({"requestId": format!("lost-ack-{text}"), "sessionId": SYNTHETIC_TASK_ID, "draft": {"text": text, "attachments": []}});
            assert_eq!(post_queue(&app, "enqueue", &body).await.0, StatusCode::OK);
        }
        let path = format!("/m/api/v1/zcode/local-queue?sessionId={SYNTHETIC_TASK_ID}");
        let (_, before) = get_json(&app, &path).await;
        let items = before["items"].as_array().expect("队列项");
        let ids: Vec<_> = items.iter().map(|item| item["itemId"].clone()).collect();
        assert_eq!(ids.len(), 2);
        let c = items
            .iter()
            .find(|item| item["textPreview"] == "C")
            .unwrap();
        let request = serde_json::json!({"requestId":"lost-ack-priority", "itemId":c["itemId"], "expectedVersion":c["itemVersion"], "confirmStop":true, "expectedExecutionId":"A-execution"});
        chain.ws.set_ack(AckMode::Dropped);
        let (status, operation) = post_queue(&app, "prioritize", &request).await;
        assert_eq!(status, StatusCode::OK, "{operation}");
        assert_eq!(operation["state"], "unknown", "{operation}");
        let commands = chain.ws.commands();
        assert_eq!(commands.len(), 1, "只有已写的 stop：{commands:?}");
        assert_eq!(commands[0]["envelope"]["type"], STOP_TYPE);
        let (_, after) = get_json(&app, &path).await;
        let after_ids: Vec<_> = after["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["itemId"].clone())
            .collect();
        assert_eq!(after_ids, ids, "未知结果须保留原队位：{after}");
        let (status, replay) = post_queue(&app, "prioritize", &request).await;
        assert_eq!(status, StatusCode::OK, "{replay}");
        assert_eq!(replay, operation);
        assert_eq!(chain.ws.commands().len(), 1, "相同动作不得重投");
        queue.shutdown();
    }

    /// 未知宿主 pending 使写前资格关闭；宿主随后宣告空数组后可恢复。
    #[tokio::test]
    async fn c01_unknown_pending_blocks_production_writer_until_empty_snapshot() {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let ws = spawn_ws_handshake(listener);
        ws.set_pending_card(serde_json::json!({"interactionId":"unknown-pending", "kind":"futureKind", "payload":{"kind":"futureKind"}}));
        let queue = serde_json::json!({"items":[], "autoDrain":true});
        ws.push_queue(Some(queue.clone()));
        let (events, mut receiver) = mpsc::channel(32);
        let relay = Arc::new(RelayClient::with_endpoint(auth, events, ws.origin.clone()));
        relay
            .connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            })
            .await
            .unwrap();
        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pending = relay.pending_inbound_counter().clone();
        let pump = {
            let bridge = bridge.clone();
            let pending = pending.clone();
            tokio::spawn(async move {
                while let Some(event) = receiver.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        pending.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })
        };
        let target = bridge
            .bind(&TargetKey {
                session_id: SYNTHETIC_TASK_ID.into(),
            })
            .await
            .unwrap();
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|v| v.ready && v.queue.known)
                && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        let send = |id| {
            CommandPort::call_with_queue_expectation(
                bridge.as_ref(),
                &target,
                AGENT_CHANNEL,
                AGENT_SEND_COMMAND_METHOD,
                vec![seq_probe_envelope(id)],
                Duration::from_millis(400),
                &[],
                false,
                WriteEligibility {
                    expected_foreground_execution_id: None,
                    requires_idle_input: true,
                    deadline: None,
                },
            )
        };
        let before = ws.commands().len();
        let (submitted, result) = send("c01-unknown-pending").await.into_parts();
        assert!(
            !submitted && result.is_err(),
            "未知 pending 必须零写：{result:?}"
        );
        assert_eq!(ws.commands().len(), before);
        ws.push_queue(Some(queue));
        wait_until(|| {
            pending.load(Ordering::SeqCst) == 0
                && bridge
                    .peek_view(SYNTHETIC_TASK_ID)
                    .is_some_and(|v| v.ready && v.revision.is_some_and(|r| r > 1))
        })
        .await;
        let (submitted, result) = send("c01-pending-cleared").await.into_parts();
        assert!(
            submitted && result.is_ok(),
            "宿主空数组后写恢复：{result:?}"
        );
        assert_eq!(ws.commands().len(), before + 1);
        pump.abort();
    }

    /// 普通业务写也必须受丢帧屏障保护；作废重绑后可继续写。
    #[tokio::test]
    async fn c01_lag_blocks_ordinary_command_until_rebind() {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let ws = spawn_ws_handshake(listener);
        let (events, mut receiver) = mpsc::channel(32);
        let relay = Arc::new(RelayClient::with_endpoint(auth, events, ws.origin.clone()));
        relay
            .connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            })
            .await
            .unwrap();
        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pending = relay.pending_inbound_counter().clone();
        let pump = {
            let bridge = bridge.clone();
            let pending = pending.clone();
            tokio::spawn(async move {
                while let Some(event) = receiver.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        pending.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })
        };
        let key = TargetKey {
            session_id: SYNTHETIC_TASK_ID.into(),
        };
        let target = bridge.bind(&key).await.unwrap();
        wait_until(|| {
            bridge.peek_view(SYNTHETIC_TASK_ID).is_some_and(|v| v.ready)
                && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        let lag = relay.lag_watcher();
        lag.set();
        let epoch = lag.pending_epoch().unwrap();
        let before = ws.commands().len();
        let refused = CommandPort::call(
            bridge.as_ref(),
            &target,
            AGENT_CHANNEL,
            AGENT_SEND_COMMAND_METHOD,
            vec![seq_probe_envelope("c01-lag-ordinary")],
            Duration::from_millis(400),
        )
        .await;
        assert!(refused.is_err(), "丢帧未作废时普通写必须拒绝：{refused:?}");
        assert_eq!(ws.commands().len(), before, "普通写不得到达宿主");
        bridge.invalidate(target.bridge_generation() + 1).await;
        lag.mark_invalidated(epoch);
        let rebound = bridge.bind(&key).await.expect("作废后应重绑");
        wait_until(|| {
            bridge.peek_view(SYNTHETIC_TASK_ID).is_some_and(|v| v.ready)
                && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        CommandPort::call(
            bridge.as_ref(),
            &rebound,
            AGENT_CHANNEL,
            AGENT_SEND_COMMAND_METHOD,
            vec![seq_probe_envelope("c01-lag-recovered")],
            Duration::from_millis(400),
        )
        .await
        .expect("重绑后普通写恢复");
        assert_eq!(ws.commands().len(), before + 1);
        pump.abort();
    }

    // =======================================================================
    // C01 · 守卫拒绝 → 普通帧 → 下一守卫帧的真实回环序号
    // =======================================================================

    /// 一条带官方 `envelope.commandId` 的合成写命令（不携带真实正文/路径）。
    fn seq_probe_envelope(command_id: &str) -> serde_json::Value {
        serde_json::json!({
            "commandId": command_id,
            "clientId": PROTOCOL_CLIENT_ID,
            "type": SEND_TEXT_TYPE,
            "payload": {"text": "C01-seq-probe"},
        })
    }

    /// C01 / R04：在同一条生产 Bridge/Relay 回环连接上，`守卫拒绝 → 普通 RPC →
    /// 下一守卫帧` 的逐 bridge 物理 `seq` / `messageSeq` 必须连续，且被拒帧的
    /// 应用载荷绝不能到达宿主。
    ///
    /// 拒绝来自真实写前复核：假宿主推了一条入站队列帧、`has_unapplied_inbound`
    /// 为真时，actor 在写 socket 之前拒掉第一帧；随后普通 RPC 与下一守卫帧按
    /// 真实顺序写出。三帧在假体侧应呈现连续 seq，被拒帧不占号。
    #[tokio::test]
    async fn c01_guard_refuse_then_ordinary_then_guard_keeps_wire_seq_continuous() {
        // 与生产同源的 RelayClient + BridgeManager，仅把端点换成本机回环 WS；
        // 事件泵手动驱动，以便在「入站到达但未应用」窗口中触发真实写前复核。
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端");
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("回环 WS 端口应可绑定");
        let ws = spawn_ws_handshake(listener);
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let relay = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        let paired = tokio::time::timeout(
            Duration::from_secs(10),
            relay.connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            }),
        )
        .await
        .expect("connect 未在时限内完成")
        .expect("真实回环 relay 应配对成功");
        assert_eq!(paired.state, ConnectionState::Paired, "桥要求已配对");

        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pump = {
            let bridge = bridge.clone();
            let pending = relay.pending_inbound_counter().clone();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        // 与生产 Hub 事件泵同一配对：应用完成后递减待应用计数。
                        pending.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })
        };

        let target = bridge
            .bind(&TargetKey {
                session_id: SYNTHETIC_TASK_ID.to_owned(),
            })
            .await
            .expect("生产桥应绑定合成会话");
        // bind 完成不代表异步事件泵已应用首份快照；等真实投影落定再验证。
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready)
                && relay.pending_inbound_counter().load(Ordering::SeqCst) == 0
        })
        .await;
        let view = bridge.session(&target).await.expect("首份投影");
        assert!(view.ready, "绑定后必须有可用的投影");

        // 宿主宣告完整、可判定的队列（一条 startNow 项）。守卫期望值可被
        // 同代际投影一致匹配，拒帧的唯一原因就是「入站尚未应用」。
        let complete_queue = serde_json::json!({
            "items": [{
                "queueItemId": "queue-c01-guard",
                "text": "queued",
                "kind": "sendText",
                "order": {"queuePosition": 0},
                "dispatch": {"state": "queued"},
            }],
            "autoDrain": true,
        });
        ws.push_queue(Some(complete_queue));
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|v| v.ready && v.queue.known && v.queue.items.len() == 1)
        })
        .await;

        let expected_ids = vec!["queue-c01-guard".to_owned()];

        // ---- ① 写前拒帧：入站帧已交给事件泵但尚未应用 ----
        // pending_inbound 是真实 RelayClient 的计数；置位后守卫复核命中，
        // actor 在写 socket 前拒绝（生产同一判据，不是注入结算枚举）。
        let pending = relay.pending_inbound_counter();
        pending.store(1, Ordering::SeqCst);
        let refused = CommandPort::call_with_queue_expectation(
            bridge.as_ref(),
            &target,
            AGENT_CHANNEL,
            AGENT_SEND_COMMAND_METHOD,
            vec![seq_probe_envelope("cmd-c01-guard-refused")],
            Duration::from_millis(400),
            &expected_ids,
            false,
            WriteEligibility::default(),
        )
        .await;
        let (_submitted, error) = refused.into_parts();
        assert!(
            error
                .as_ref()
                .expect_err("写前复核必须拒绝")
                .is(codes::NOT_READY),
            "写前复核拒绝以冻结码 not_ready 收口，got {error:?}"
        );
        // 拒帧在 actor 写 socket 前收口：给事件泵一个调度点后再看宿主账本。
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            ws.commands()
                .iter()
                .all(|cmd| cmd["envelope"]["commandId"]
                    != serde_json::json!("cmd-c01-guard-refused")),
            "被拒帧的应用载荷绝不能记录到宿主账本：{:?}",
            ws.commands()
        );

        // 归还真实的入站计数，恢复可写。给事件泵调度点，让它处理可能仍在
        // 途的入站帧后我们再把计数归零（避免与 pump 的 fetch_sub 竞态）。
        tokio::time::sleep(Duration::from_millis(60)).await;
        pending.store(0, Ordering::SeqCst);
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|v| v.ready && v.queue.known)
                && pending.load(Ordering::SeqCst) == 0
        })
        .await;

        // ---- ② 普通 RPC（无队列期待、无守卫参数）----
        let ordinary = CommandPort::call(
            bridge.as_ref(),
            &target,
            AGENT_CHANNEL,
            "c01OrdinaryProbe",
            vec![serde_json::json!({"marker": "ordinary-write"})],
            Duration::from_millis(400),
        )
        .await;
        assert!(ordinary.is_ok(), "普通 RPC 应真实写出，got {ordinary:?}");

        // ---- ③ 下一守卫帧（相同队列身份，允许写出）----
        let next_guard = CommandPort::call_with_queue_expectation(
            bridge.as_ref(),
            &target,
            AGENT_CHANNEL,
            AGENT_SEND_COMMAND_METHOD,
            vec![seq_probe_envelope("cmd-c01-guard-next")],
            Duration::from_millis(400),
            &expected_ids,
            false,
            WriteEligibility::default(),
        )
        .await;
        let (next_submitted, next_error) = next_guard.into_parts();
        assert!(
            next_submitted && next_error.is_ok(),
            "队列身份未变时第二守卫帧应写出，got {next_error:?}"
        );

        wait_until(|| ws.wire_seqs().iter().any(|(_, seq, _)| *seq >= 3)).await;

        // ---- 断言：真实出站序列逐 bridge 严格 1,2,3...（无缺口/重复/倒退）----
        let mut per_bridge: HashMap<String, Vec<(u64, u64)>> = HashMap::new();
        for (bridge_id, seq, message_seq) in ws.wire_seqs() {
            per_bridge
                .entry(bridge_id)
                .or_default()
                .push((seq, message_seq));
        }
        let session_bridge = per_bridge
            .iter()
            .find(|(_, values)| values.iter().any(|(seq, _)| *seq >= 3))
            .map(|(id, _)| id.clone())
            .expect("至少一条会话桥承载三帧以上");
        let values = &per_bridge[&session_bridge];
        for (expected, (seq, message_seq)) in (1u64..).zip(values.iter().copied()) {
            assert_eq!(
                seq, expected,
                "守卫拒帧后的物理 seq 不得有缺口/重复/倒退；真实写出序列={values:?}"
            );
            assert_eq!(
                message_seq, expected,
                "守卫拒帧后的 messageSeq 必须同步连续"
            );
        }
        assert!(
            values.len() >= 3,
            "三帧都应真实写出（拒帧不占号，普通帧+下一守卫帧各一帧）"
        );

        // ---- 断言：拒帧的应用载荷从未到达宿主 ----
        let command_ids: Vec<String> = ws
            .commands()
            .iter()
            .filter_map(|cmd| cmd["envelope"]["commandId"].as_str().map(str::to_owned))
            .collect();
        assert!(
            !command_ids.contains(&"cmd-c01-guard-refused".to_owned()),
            "守卫拒帧的 commandId 不得出现在宿主写命令账本：{command_ids:?}"
        );
        assert!(
            command_ids.contains(&"cmd-c01-guard-next".to_owned()),
            "下一守卫帧必须真实写出：{command_ids:?}"
        );

        pump.abort();
    }

    // =======================================================================
    // C01 · 写前操作资格（stop 目标回合 / send 空闲输入面）
    // =======================================================================

    /// **C01**：`WriteEligibility`（stop 目标回合 / send 空闲输入面）在生产
    /// Bridge/Relay actor **真正写帧前**的最终复核：回合漂移与忙态 send 都必须
    /// 确证零写（`NotSubmitted` / `not_ready`）、零宿主帧、不消耗出站序号；
    /// 随后命中同一回合的 stop 与已确认空闲的 send 各真实写出一帧，整条连接的
    /// 出站 `seq` / `messageSeq` 仍从 1 起严格连续。
    ///
    /// 队列身份在全部四个用例中保持「完整且未变」（负例的拒绝原因只能是操作
    /// 资格，不是队列漂移）；驱动方式与
    /// [`c01_guard_refuse_then_ordinary_then_guard_keeps_wire_seq_continuous`] 同源。
    #[tokio::test]
    async fn c01_guarded_write_eligibility_blocks_turn_drift_and_busy_send() {
        // 与生产同源的 RelayClient + BridgeManager，仅把端点换成本机回环 WS；
        // 事件泵手动驱动，以便在「投影已 ready」的事实上触发真实写前复核。
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端");
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("回环 WS 端口应可绑定");
        let ws = spawn_ws_handshake(listener);
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let relay = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        let paired = tokio::time::timeout(
            Duration::from_secs(10),
            relay.connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            }),
        )
        .await
        .expect("connect 未在时限内完成")
        .expect("真实回环 relay 应配对成功");
        assert_eq!(paired.state, ConnectionState::Paired, "桥要求已配对");

        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pending_inbound = relay.pending_inbound_counter().clone();
        let pump = {
            let bridge = bridge.clone();
            let pending = pending_inbound.clone();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        // 与生产 Hub 事件泵同一配对：应用完成后递减待应用计数。
                        pending.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })
        };

        let target = bridge
            .bind(&TargetKey {
                session_id: SYNTHETIC_TASK_ID.to_owned(),
            })
            .await
            .expect("生产桥应绑定合成会话");
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready)
                && pending_inbound.load(Ordering::SeqCst) == 0
        })
        .await;

        // 宿主宣告一条完整、可判定的队列项（四个用例共用同一队列身份）。
        let complete_queue = || {
            serde_json::json!({
                "items": [{
                    "queueItemId": "queue-c01-eligibility",
                    "text": "eligibility-probe",
                    "kind": "sendText",
                    "order": {"queuePosition": 0},
                    "dispatch": {"state": "queued"},
                }],
                "autoDrain": true,
            })
        };
        let queue_complete = || {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready && view.queue.known && view.queue.items.len() == 1)
        };
        ws.push_queue(Some(complete_queue()));
        wait_until(|| queue_complete() && pending_inbound.load(Ordering::SeqCst) == 0).await;

        // 宿主进入运行态：`begin_running` 的下一水位快照同时宣告空队列，因此
        // 随后**重新宣告完整队列**，让「队列身份一致 + 回合在跑」同时成立——
        // 下面的负例才会精确落在操作资格复核，而不是队列身份复核。
        ws.begin_running("exec-A");
        let running_visible = || {
            bridge.peek_view(SYNTHETIC_TASK_ID).is_some_and(|view| {
                view.ready
                    && view.control.as_ref().is_some_and(|control| {
                        control.active_works.iter().any(|work| {
                            work.kind == "primaryTurn"
                                && work.foreground_execution_id.as_deref() == Some("exec-A")
                        })
                    })
            })
        };
        wait_until(running_visible).await;
        ws.push_queue(Some(complete_queue()));
        wait_until(|| {
            running_visible() && queue_complete() && pending_inbound.load(Ordering::SeqCst) == 0
        })
        .await;

        let expected_ids = vec!["queue-c01-eligibility".to_owned()];
        let frames_before = ws.conn_frames().len();
        let seqs_before = ws.wire_seqs().len();

        // ---- 负例一：stop 目标回合漂移（exec-other 不在 activeWorks）----
        let drifted_stop = CommandPort::call_with_queue_expectation(
            bridge.as_ref(),
            &target,
            AGENT_CHANNEL,
            AGENT_SEND_COMMAND_METHOD,
            vec![seq_probe_envelope("cmd-c01-eligibility-stop-drift")],
            Duration::from_millis(400),
            &expected_ids,
            false,
            WriteEligibility {
                expected_foreground_execution_id: Some("exec-other".into()),
                requires_idle_input: false,
                deadline: None,
            },
        )
        .await;
        let (submitted, error) = drifted_stop.into_parts();
        assert!(
            !submitted,
            "stop 目标回合漂移必须在写帧前确证零写，got {error:?}"
        );
        assert!(
            error
                .as_ref()
                .expect_err("回合漂移必须被写前资格复核拒绝")
                .is(codes::NOT_READY),
            "写前资格复核拒绝以冻结码 not_ready 收口，got {error:?}"
        );
        // 拒帧在 actor 写 socket 前收口：给事件泵/actor 一个调度点后再看宿主账本。
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            ws.conn_frames().len(),
            frames_before,
            "stop 回合漂移不得写出任何帧"
        );
        assert_eq!(
            ws.wire_seqs().len(),
            seqs_before,
            "stop 回合漂移不得消耗出站序号"
        );

        // ---- 负例二：运行中 send（requires_idle_input，activeWorks 非空）----
        let busy_send = CommandPort::call_with_queue_expectation(
            bridge.as_ref(),
            &target,
            AGENT_CHANNEL,
            AGENT_SEND_COMMAND_METHOD,
            vec![seq_probe_envelope("cmd-c01-eligibility-send-busy")],
            Duration::from_millis(400),
            &expected_ids,
            false,
            WriteEligibility {
                expected_foreground_execution_id: None,
                requires_idle_input: true,
                deadline: None,
            },
        )
        .await;
        let (submitted, error) = busy_send.into_parts();
        assert!(!submitted, "忙态 send 必须在写帧前确证零写，got {error:?}");
        assert!(
            error
                .as_ref()
                .expect_err("忙态 send 必须被空闲输入面复核拒绝")
                .is(codes::NOT_READY),
            "忙态 send 以冻结码 not_ready 收口，got {error:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            ws.conn_frames().len(),
            frames_before,
            "忙态 send 不得写出任何帧"
        );
        assert_eq!(
            ws.wire_seqs().len(),
            seqs_before,
            "忙态 send 不得消耗出站序号"
        );

        // ---- 正例一：stop 命中同一前台回合 → 真实写出一帧 ----
        let stop_ok = CommandPort::call_with_queue_expectation(
            bridge.as_ref(),
            &target,
            AGENT_CHANNEL,
            AGENT_SEND_COMMAND_METHOD,
            vec![seq_probe_envelope("cmd-c01-eligibility-stop-ok")],
            Duration::from_millis(400),
            &expected_ids,
            false,
            WriteEligibility {
                expected_foreground_execution_id: Some("exec-A".into()),
                requires_idle_input: false,
                deadline: None,
            },
        )
        .await;
        let (submitted, result) = stop_ok.into_parts();
        assert!(
            submitted && result.is_ok(),
            "同一回合的 stop 应通过写前资格复核并真实写出，got submitted={submitted}, result={result:?}"
        );
        wait_until(|| ws.conn_frames().len() > frames_before).await;
        assert_eq!(
            ws.conn_frames().len(),
            frames_before + 1,
            "命中的 stop 只允许写出一帧"
        );

        // ---- 结束运行态：宿主宣告空闲 + 空队列 ----
        *ws.running.lock().expect("运行态锁") = None;
        ws.push_queue(Some(serde_json::json!({"items": [], "autoDrain": true})));
        wait_until(|| {
            bridge.peek_view(SYNTHETIC_TASK_ID).is_some_and(|view| {
                view.ready
                    && view.queue.known
                    && view.queue.items.is_empty()
                    && view
                        .control
                        .as_ref()
                        .is_some_and(|control| control.active_works.is_empty())
            }) && pending_inbound.load(Ordering::SeqCst) == 0
        })
        .await;

        // ---- 正例二：已确认空闲的 send → 真实写出一帧 ----
        // 队列此时已被宿主宣告为空；不携带队列身份，只考核空闲输入面资格。
        let no_queue: Vec<String> = Vec::new();
        let idle_send = CommandPort::call_with_queue_expectation(
            bridge.as_ref(),
            &target,
            AGENT_CHANNEL,
            AGENT_SEND_COMMAND_METHOD,
            vec![seq_probe_envelope("cmd-c01-eligibility-send-ok")],
            Duration::from_millis(400),
            &no_queue,
            false,
            WriteEligibility {
                expected_foreground_execution_id: None,
                requires_idle_input: true,
                deadline: None,
            },
        )
        .await;
        let (submitted, result) = idle_send.into_parts();
        assert!(
            submitted && result.is_ok(),
            "空闲 send 应通过写前资格复核并真实写出，got submitted={submitted}, result={result:?}"
        );
        wait_until(|| ws.conn_frames().len() >= frames_before + 2).await;
        assert_eq!(
            ws.conn_frames().len(),
            frames_before + 2,
            "空闲 send 只允许写出一帧"
        );

        // ---- 负例的应用载荷从未到达宿主；正例必须真实到达 ----
        let command_ids: Vec<String> = ws
            .commands()
            .iter()
            .filter_map(|cmd| cmd["envelope"]["commandId"].as_str().map(str::to_owned))
            .collect();
        for denied in [
            "cmd-c01-eligibility-stop-drift",
            "cmd-c01-eligibility-send-busy",
        ] {
            assert!(
                !command_ids.contains(&denied.to_owned()),
                "被写前资格复核拒绝的 {denied} 不得出现在宿主写命令账本：{command_ids:?}"
            );
        }
        for allowed in ["cmd-c01-eligibility-stop-ok", "cmd-c01-eligibility-send-ok"] {
            assert!(
                command_ids.contains(&allowed.to_owned()),
                "通过资格复核的 {allowed} 必须真实写出：{command_ids:?}"
            );
        }

        // ---- 全部出站帧按桥从 1 起严格连续（拒帧不占号，无缺口/重复/倒退）----
        let mut per_bridge: HashMap<String, Vec<(u64, u64)>> = HashMap::new();
        for (bridge_id, seq, message_seq) in ws.wire_seqs() {
            per_bridge
                .entry(bridge_id)
                .or_default()
                .push((seq, message_seq));
        }
        assert!(!per_bridge.is_empty(), "至少一条桥应已有出站帧");
        for (bridge_id, values) in &per_bridge {
            for (expected, (seq, message_seq)) in (1u64..).zip(values.iter().copied()) {
                assert_eq!(
                    seq, expected,
                    "桥 {bridge_id} 的物理 seq 必须从 1 起连续；真实写出序列={values:?}"
                );
                assert_eq!(
                    message_seq, expected,
                    "桥 {bridge_id} 的 messageSeq 必须与 seq 同步连续；真实写出序列={values:?}"
                );
            }
        }

        pump.abort();
    }

    // =======================================================================
    // C01 · 普通 RPC / 监听 / 退订的零写不占号
    // =======================================================================

    /// C01 / R04：普通 RPC 在生产 Bridge/Relay 回环上零写（`NOT_READY`，确证
    /// 未写出）时，不得消耗该桥的出站物理序号；同一桥同一连接代际的下一帧必须
    /// 紧接零写前最后一帧的 `seq` / `messageSeq`，不产生缺口。
    ///
    /// **同代际夹具**：用测试专用 relay 包装只让**一条**已编号帧返回 `NOT_READY`
    /// （生产 `may_have_written` 判定的确证零写类），不 `disconnect`、不换
    /// generation、不 invalidate——桥内代际、target 代际与 relay 代际始终是同
    /// 一次连接。因此本用例只考核「零写不占号」，不依赖也不掩盖旧桥跨代写字
    /// （那条路径由 `c01_old_bridge_ordinary_rpc_never_lands_on_new_connection`
    /// 单独考核）。`seq` 由回环假体按实际到达顺序记录，零写帧到不了假体。
    #[tokio::test]
    async fn c01_ordinary_rpc_zero_write_does_not_consume_wire_seq() {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端");
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("回环 WS 端口应可绑定");
        let ws = spawn_ws_handshake(listener);
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let inner = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        // 零写注入器：只让第一条被武装的已编号帧返回 NOT_READY（确证零写）。
        let relay = Arc::new(ZeroWriteRelay {
            inner: inner.clone(),
            armed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            refused_method: Arc::new(Mutex::new(None)),
        });
        let paired = tokio::time::timeout(
            Duration::from_secs(10),
            inner.connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            }),
        )
        .await
        .expect("connect 未在时限内完成")
        .expect("真实回环 relay 应配对成功");
        assert_eq!(paired.state, ConnectionState::Paired, "桥要求已配对");

        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pump = {
            let bridge = bridge.clone();
            let pending = relay.test_inbound_counter();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        pending.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })
        };

        let target = bridge
            .bind(&TargetKey {
                session_id: SYNTHETIC_TASK_ID.to_owned(),
            })
            .await
            .expect("生产桥应绑定合成会话");
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready)
        })
        .await;
        // 基线写：建立本桥的序号水位（bind 自身已写出监听帧）。
        bridge
            .call(&target, AGENT_CHANNEL, "c01ZeroWriteBefore", vec![])
            .await
            .expect("基线普通 RPC 应真实写出");
        let before = ws.wire_seqs();
        let last_seq = before
            .iter()
            .map(|(_, seq, _)| *seq)
            .max()
            .expect("至少一条会话桥已写出帧");
        let session_bridge = before
            .iter()
            .find(|(_, seq, _)| *seq == last_seq)
            .map(|(id, _, _)| id.clone())
            .expect("最后写入的桥身份");
        let before_count = before
            .iter()
            .filter(|(id, _, _)| *id == session_bridge)
            .count();

        // ---- 零写窗：同代际内一条普通 RPC 被 injected NOT_READY ----
        relay.arm();
        let zero = bridge
            .call(&target, AGENT_CHANNEL, "c01ZeroWriteProbe", vec![])
            .await
            .expect_err("注入的普通 RPC 必须零写");
        assert!(
            zero.is(codes::NOT_READY),
            "零写必须是冻结码 not_ready，got {zero:?}"
        );
        assert_eq!(
            ws.wire_seqs().len(),
            before.len(),
            "零写帧绝不能到达宿主账本"
        );
        let refused = relay.refused_method();
        assert_eq!(
            refused.as_deref(),
            Some("c01ZeroWriteProbe"),
            "注入器必须真的拦截到那条普通 RPC（非空断言）"
        );

        // ---- 同代际下一帧必须紧接最后一条已写帧，不因零写跳号 ----
        bridge
            .call(&target, AGENT_CHANNEL, "c01ZeroWriteAfter", vec![])
            .await
            .expect("恢复后普通 RPC 应真实写出");
        wait_until(|| {
            ws.wire_seqs()
                .iter()
                .filter(|(id, _, _)| *id == session_bridge)
                .count()
                > before_count
        })
        .await;
        let values: Vec<(u64, u64)> = ws
            .wire_seqs()
            .iter()
            .filter(|(id, _, _)| *id == session_bridge)
            .map(|(_, seq, message_seq)| (*seq, *message_seq))
            .collect();
        for (expected, (seq, message_seq)) in (1u64..).zip(values.iter().copied()) {
            assert_eq!(
                seq, expected,
                "零写不占号：真实写出序列不得有缺口/重复/倒退，got {values:?}"
            );
            assert_eq!(message_seq, expected, "messageSeq 必须同步连续");
        }
        assert!(
            values.len() > before_count,
            "恢复后应真实写出新帧，got {values:?}"
        );
        pump.abort();
    }

    /// 测试专用 relay 包装：把一个 relay 连接代际内**第一条被武装**的已编号帧
    /// 直接以 `NOT_READY` 拒绝（生产 `may_have_written` 视为确证零写），其余
    /// 帧原样委派生产 [`RelayClient`] 真实写回环 socket。不换代际、不 invalidate。
    struct ZeroWriteRelay {
        inner: Arc<RelayClient>,
        armed: Arc<std::sync::atomic::AtomicBool>,
        refused_method: Arc<Mutex<Option<String>>>,
    }

    impl ZeroWriteRelay {
        fn arm(&self) {
            self.armed.store(true, Ordering::SeqCst);
        }

        fn refused_method(&self) -> Option<String> {
            self.refused_method.lock().expect("零写方法锁").clone()
        }
    }

    impl RelaySink for ZeroWriteRelay {
        fn has_unapplied_inbound(&self) -> bool {
            self.inner.has_unapplied_inbound()
        }

        fn connection_generation(&self) -> Option<u64> {
            RelaySink::connection_generation(self.inner.as_ref())
        }

        fn send_data(
            &self,
            payload: serde_json::Value,
        ) -> futures::future::BoxFuture<'_, ZResult<()>> {
            RelaySink::send_data(self.inner.as_ref(), payload)
        }

        fn send_sequenced_data(
            &self,
            payload: serde_json::Value,
            expected_generation: Option<u64>,
        ) -> futures::future::BoxFuture<'_, (bool, ZResult<()>)> {
            let inner = self.inner.clone();
            let armed = self.armed.clone();
            let refused_method = self.refused_method.clone();
            let method = payload
                .get("dataBase64")
                .and_then(serde_json::Value::as_str)
                .and_then(|data| base64::engine::general_purpose::STANDARD.decode(data).ok())
                .and_then(|bytes| request_head(&bytes).map(|(_, _, _, method)| method));
            Box::pin(async move {
                if armed.swap(false, Ordering::SeqCst) {
                    *refused_method.lock().expect("零写方法锁") = method;
                    // 确证零写：帧未进入 relay 命令队列，不得占号。
                    return (false, Err(ZcodeError::of(codes::NOT_READY)));
                }
                RelaySink::send_sequenced_data(inner.as_ref(), payload, expected_generation).await
            })
        }

        fn enqueue_guarded_data(
            &self,
            expected_generation: Option<u64>,
            payload: serde_json::Value,
            pre_write_recheck: std::sync::Arc<dyn Fn() -> Option<&'static str> + Send + Sync>,
        ) -> ZResult<tokio::sync::oneshot::Receiver<ZResult<()>>> {
            if self.armed.swap(false, Ordering::SeqCst) {
                let method = payload
                    .get("dataBase64")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|data| base64::engine::general_purpose::STANDARD.decode(data).ok())
                    .and_then(|bytes| request_head(&bytes).map(|(_, _, _, method)| method));
                *self.refused_method.lock().expect("零写方法锁") = method;
                let (reply, receiver) = tokio::sync::oneshot::channel();
                let _ = reply.send(Err(ZcodeError::of(codes::NOT_READY)));
                return Ok(receiver);
            }
            self.inner
                .enqueue_guarded_data(expected_generation, payload, pre_write_recheck)
        }
    }

    /// C01 / R04：普通 RPC、监听（bind 期写出）与退订（invalidate 期写出）
    /// 在同一 production Bridge/Relay 回环上共用逐桥出站序号；三种帧的真实
    /// 写出序列必须连续，不因帧类型切换产生缺口、重复或倒退。
    #[tokio::test]
    async fn c01_ordinary_listen_unsubscribe_share_contiguous_wire_seq() {
        let (ws, bridge, pump) = paired_bridge_over_loopback().await;
        let target = bridge
            .bind(&TargetKey {
                session_id: SYNTHETIC_TASK_ID.to_owned(),
            })
            .await
            .expect("绑定应完成");
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready)
        })
        .await;

        // 普通 RPC 写帧。
        bridge
            .call(&target, AGENT_CHANNEL, "c01LifecycleProbe", vec![])
            .await
            .expect("普通 RPC 应写出");
        // 退订帧（读面生命周期帧）由 invalidate 尽力写出。
        bridge.invalidate(target.bridge_generation()).await;
        wait_until(|| !ws.wire_seqs().is_empty()).await;
        pump.abort();

        let mut per_bridge: HashMap<String, Vec<(u64, u64)>> = HashMap::new();
        for (bridge_id, seq, message_seq) in ws.wire_seqs() {
            per_bridge
                .entry(bridge_id)
                .or_default()
                .push((seq, message_seq));
        }
        assert!(
            per_bridge.values().any(|values| values.len() >= 3),
            "bind 的监听帧 + 普通 RPC + invalidate 的退订帧都应真实写出"
        );
        for (bridge_id, values) in per_bridge {
            for (expected, (seq, message_seq)) in (1u64..).zip(values.iter().copied()) {
                assert_eq!(
                    seq, expected,
                    "桥 {bridge_id} 的监听/RPC/退订帧必须共用连续序号，got {values:?}"
                );
                assert_eq!(message_seq, expected, "桥 {bridge_id} messageSeq 连续");
            }
        }
    }

    /// **C01**：同一 relay 回环连接上绑定**两个不同会话**（各自独立会话桥），
    /// 交错发起普通 RPC、守卫 RPC、监听（bind 期）与退订（invalidate 期）：
    /// 每个 bridge 的物理 `seq` / `messageSeq` 必须**各自**从 1 起严格连续——
    /// 序号账本按桥独立，不得被另一桥的写入共享/冲销。
    ///
    /// 事件泵按生产 Hub 同款配对递减 `pending_inbound`（守卫复核要求为 0）；
    /// 队列快照用 `push_queue_for` 按会话定向推进（同一条连接同时订阅两个会话，
    /// 最近订阅语义只覆盖其中一个）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_two_bridges_interleaved_keep_independent_contiguous_wire_seq() {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端");
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("回环 WS 端口应可绑定");
        let ws = spawn_ws_handshake(listener);
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let relay = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        let paired = tokio::time::timeout(
            Duration::from_secs(10),
            relay.connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            }),
        )
        .await
        .expect("connect 未在时限内完成")
        .expect("真实回环 relay 应配对成功");
        assert_eq!(paired.state, ConnectionState::Paired, "桥要求已配对");

        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pending_inbound = relay.pending_inbound_counter().clone();
        let pump = {
            let bridge = bridge.clone();
            let pending = pending_inbound.clone();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        // 与生产 Hub 事件泵同一配对：应用完成后递减待应用计数。
                        pending.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })
        };

        let target_a = bridge
            .bind(&TargetKey {
                session_id: SYNTHETIC_TASK_ID.to_owned(),
            })
            .await
            .expect("会话 A 应绑定成功");
        let target_b = bridge
            .bind(&TargetKey {
                session_id: SYNTHETIC_TASK_ID_B.to_owned(),
            })
            .await
            .expect("会话 B 应绑定成功");
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready)
                && bridge
                    .peek_view(SYNTHETIC_TASK_ID_B)
                    .is_some_and(|view| view.ready)
                && pending_inbound.load(Ordering::SeqCst) == 0
        })
        .await;

        let queue = |id: &str| {
            serde_json::json!({
                "items": [{
                    "queueItemId": id,
                    "text": format!("queued {id}"),
                    "kind": "sendText",
                    "order": {"queuePosition": 0},
                    "dispatch": {"state": "queued"},
                }],
                "autoDrain": true,
            })
        };
        let queue_complete = |session_id: &str, item_id: &str| {
            bridge.peek_view(session_id).is_some_and(|view| {
                view.ready
                    && view.queue.known
                    && view.queue.items.len() == 1
                    && view.queue.items[0].input_id == item_id
            })
        };
        ws.push_queue_for(SYNTHETIC_TASK_ID, Some(queue("queue-e-a")));
        ws.push_queue_for(SYNTHETIC_TASK_ID_B, Some(queue("queue-e-b")));
        wait_until(|| {
            queue_complete(SYNTHETIC_TASK_ID, "queue-e-a")
                && queue_complete(SYNTHETIC_TASK_ID_B, "queue-e-b")
                && pending_inbound.load(Ordering::SeqCst) == 0
        })
        .await;

        // ---- 交错：A 普通 → B 普通 → A 守卫 → B 守卫 ----
        bridge
            .call(&target_a, AGENT_CHANNEL, "c01TwoBridgeOrdinaryA", vec![])
            .await
            .expect("会话 A 的普通 RPC 应写出");
        bridge
            .call(&target_b, AGENT_CHANNEL, "c01TwoBridgeOrdinaryB", vec![])
            .await
            .expect("会话 B 的普通 RPC 应写出");
        let ids_a = vec!["queue-e-a".to_owned()];
        let ids_b = vec!["queue-e-b".to_owned()];
        // 守卫写帧的 writer 复核要求「无未应用入站」；普通 RPC 的 201 应答与
        // 上一笔守卫的 ACK 都走同一入站通道——先等它们真正应用完再发下一笔。
        let settle_inbound = || {
            let pending = pending_inbound.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(80)).await;
                wait_until(|| pending.load(Ordering::SeqCst) == 0).await;
            }
        };
        settle_inbound().await;
        let guarded_a = CommandPort::call_with_queue_expectation(
            bridge.as_ref(),
            &target_a,
            AGENT_CHANNEL,
            AGENT_SEND_COMMAND_METHOD,
            vec![seq_probe_envelope("cmd-c01-two-bridge-guard-a")],
            Duration::from_millis(400),
            &ids_a,
            false,
            WriteEligibility::default(),
        )
        .await;
        let (submitted, result) = guarded_a.into_parts();
        assert!(
            submitted && result.is_ok(),
            "会话 A 的守卫 RPC 应写出，got submitted={submitted}, result={result:?}"
        );
        settle_inbound().await;
        let guarded_b = CommandPort::call_with_queue_expectation(
            bridge.as_ref(),
            &target_b,
            AGENT_CHANNEL,
            AGENT_SEND_COMMAND_METHOD,
            vec![seq_probe_envelope("cmd-c01-two-bridge-guard-b")],
            Duration::from_millis(400),
            &ids_b,
            false,
            WriteEligibility::default(),
        )
        .await;
        let (submitted, result) = guarded_b.into_parts();
        assert!(
            submitted && result.is_ok(),
            "会话 B 的守卫 RPC 应写出，got submitted={submitted}, result={result:?}"
        );

        // ---- 退订（读面生命周期帧）：invalidate 后两桥的退订帧真实写出 ----
        bridge.invalidate(target_a.bridge_generation()).await;
        wait_until(|| {
            let log = ws.log();
            log.iter()
                .any(|method| method == AGENT_UNSUBSCRIBE_CONVERSATION_METHOD)
                && log
                    .iter()
                    .any(|method| method == CONTROLLER_UNSUBSCRIBE_METHOD)
        })
        .await;
        // 退订帧与守卫回执异步落盘：给假体一个调度点后再做全量序号断言。
        tokio::time::sleep(Duration::from_millis(50)).await;

        let log = ws.log();
        for expected in [
            "c01TwoBridgeOrdinaryA",
            "c01TwoBridgeOrdinaryB",
            AGENT_SEND_COMMAND_METHOD,
            AGENT_UNSUBSCRIBE_CONVERSATION_METHOD,
            CONTROLLER_UNSUBSCRIBE_METHOD,
        ] {
            assert!(
                log.iter().any(|method| method == expected),
                "交错序列必须包含 {expected}：{log:?}"
            );
        }
        let command_ids: Vec<String> = ws
            .commands()
            .iter()
            .filter_map(|cmd| cmd["envelope"]["commandId"].as_str().map(str::to_owned))
            .collect();
        for expected in ["cmd-c01-two-bridge-guard-a", "cmd-c01-two-bridge-guard-b"] {
            assert!(
                command_ids.contains(&expected.to_owned()),
                "两个会话桥的守卫帧都必须真实到达宿主：{command_ids:?}"
            );
        }
        assert_eq!(ws.accepted(), 1, "两条会话桥共用同一条 relay 连接");

        // ---- 逐桥序号：各自从 1 起严格连续（互不冲销）----
        let mut per_bridge: HashMap<String, Vec<(u64, u64)>> = HashMap::new();
        for (bridge_id, seq, message_seq) in ws.wire_seqs() {
            per_bridge
                .entry(bridge_id)
                .or_default()
                .push((seq, message_seq));
        }
        assert!(
            per_bridge.len() >= 3,
            "枚举桥 + 两条会话桥都应写出帧，got {per_bridge:?}"
        );
        let multi_frame_bridges = per_bridge
            .values()
            .filter(|values| values.len() >= 2)
            .count();
        assert!(
            multi_frame_bridges >= 2,
            "至少两条会话桥各自写出多帧（普通 + 守卫），got {per_bridge:?}"
        );
        for (bridge_id, values) in &per_bridge {
            assert_eq!(
                values.first().map(|(seq, _)| *seq),
                Some(1),
                "桥 {bridge_id} 的首帧 seq 必须为 1，got {values:?}"
            );
            for (expected, (seq, message_seq)) in (1u64..).zip(values.iter().copied()) {
                assert_eq!(
                    seq, expected,
                    "桥 {bridge_id} 的 seq 必须从 1 起严格连续（不得被另一桥冲销），got {values:?}"
                );
                assert_eq!(
                    message_seq, expected,
                    "桥 {bridge_id} 的 messageSeq 必须与 seq 同步连续，got {values:?}"
                );
            }
        }
        pump.abort();
    }

    // =======================================================================
    // C01 · 调用等待 writer 真实事实（迟到零写不烧号）
    // =======================================================================

    use super::super::types::{RelaySink, ZcodeError};

    /// 测试专用 relay 端口包装：生产 [`RelayClient`] 照常走回环 socket，只在
    /// `has_unapplied_inbound()` 上加一道可释放的同步闸门，让连接 actor 的
    /// 写前复核（生产 `submit_rpc_frame_locked` 的 recheck closure）在闸门处
    /// 阻塞——调用会一直挂起等待该 writer 事实（不再由调用方超时先收口），
    /// 放行后 writer 才给出显式零写结论。其余方法逐一委派给生产实现，
    /// 不替换任何判据。
    struct GatedRelay {
        inner: Arc<RelayClient>,
        gate: Arc<WriterGate>,
    }

    struct WriterGate {
        mutex: std::sync::Mutex<bool>,
        cv: std::sync::Condvar,
        /// 已进入闸门等待的 writer 复核次数（测试用来确认「actor 预检已通过、
        /// 真正卡在 relay writer 复核」）。
        entered: std::sync::atomic::AtomicUsize,
    }

    impl WriterGate {
        fn new() -> Self {
            Self {
                mutex: std::sync::Mutex::new(true),
                cv: std::sync::Condvar::new(),
                entered: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        /// 闸门关闭期间阻塞调用线程，直到 `release()` 放行。
        fn wait_until_released(&self) {
            self.entered
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut open = self.mutex.lock().expect("闸门锁");
            while !*open {
                open = self.cv.wait(open).expect("闸门条件变量");
            }
        }

        fn entered(&self) -> usize {
            self.entered.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn release(&self) {
            *self.mutex.lock().expect("闸门锁") = true;
            self.cv.notify_all();
        }

        fn close(&self) {
            *self.mutex.lock().expect("闸门锁") = false;
        }
    }

    impl RelaySink for GatedRelay {
        fn send_data(
            &self,
            payload: serde_json::Value,
        ) -> futures::future::BoxFuture<'_, ZResult<()>> {
            RelaySink::send_data(self.inner.as_ref(), payload)
        }

        fn send_sequenced_data(
            &self,
            payload: serde_json::Value,
            expected_generation: Option<u64>,
        ) -> futures::future::BoxFuture<'_, (bool, ZResult<()>)> {
            RelaySink::send_sequenced_data(self.inner.as_ref(), payload, expected_generation)
        }

        fn enqueue_guarded_data(
            &self,
            expected_generation: Option<u64>,
            payload: serde_json::Value,
            pre_write_recheck: std::sync::Arc<dyn Fn() -> Option<&'static str> + Send + Sync>,
        ) -> ZResult<tokio::sync::oneshot::Receiver<ZResult<()>>> {
            self.inner
                .enqueue_guarded_data(expected_generation, payload, pre_write_recheck)
        }

        fn skipped_outbound(&self) -> Option<&std::sync::atomic::AtomicUsize> {
            self.inner.skipped_outbound()
        }

        fn was_refused_before_write(&self, envelope_id: &str) -> bool {
            self.inner.was_refused_before_write(envelope_id)
        }

        fn has_unapplied_inbound(&self) -> bool {
            // 生产 recheck closure 在连接 actor 内调用此方法；闸门关闭时它会
            // 阻塞在写 socket 之前，使调用一直挂起等待 writer 事实。
            self.gate.wait_until_released();
            self.inner.has_unapplied_inbound()
        }
    }

    /// 测试专用 relay 端口包装：延迟 `send_sequenced_data` 的结果回执（writer
    /// 事实），使调用在 writer 落定前保持挂起；实际 socket 写入仍走生产
    /// [`RelayClient`] 回环（闸门只扣结果回执，不改变写出事实）。其余方法逐一委派。
    struct DelayedResultRelay {
        inner: Arc<RelayClient>,
        gate: Arc<WriterGate>,
    }

    impl RelaySink for DelayedResultRelay {
        fn has_unapplied_inbound(&self) -> bool {
            self.inner.has_unapplied_inbound()
        }

        fn send_data(
            &self,
            payload: serde_json::Value,
        ) -> futures::future::BoxFuture<'_, ZResult<()>> {
            RelaySink::send_data(self.inner.as_ref(), payload)
        }

        fn send_sequenced_data(
            &self,
            payload: serde_json::Value,
            expected_generation: Option<u64>,
        ) -> futures::future::BoxFuture<'_, (bool, ZResult<()>)> {
            let gate = self.gate.clone();
            let inner = self.inner.clone();
            Box::pin(async move {
                let result =
                    RelaySink::send_sequenced_data(inner.as_ref(), payload, expected_generation)
                        .await;
                // 同步等待闸门：阻塞 tokio worker，直到测试放行结果回执。
                gate.wait_until_released();
                result
            })
        }

        fn enqueue_guarded_data(
            &self,
            expected_generation: Option<u64>,
            payload: serde_json::Value,
            pre_write_recheck: std::sync::Arc<dyn Fn() -> Option<&'static str> + Send + Sync>,
        ) -> ZResult<tokio::sync::oneshot::Receiver<ZResult<()>>> {
            let writer =
                self.inner
                    .enqueue_guarded_data(expected_generation, payload, pre_write_recheck)?;
            let gate = self.gate.clone();
            let (reply, receiver) = tokio::sync::oneshot::channel();
            tokio::spawn(async move {
                let result = writer.await.unwrap_or_else(|_| Err(ZcodeError::offline()));
                gate.wait_until_released();
                let _ = reply.send(result);
            });
            Ok(receiver)
        }
    }

    /// C01 / R04：守卫写帧的调用**等待 actor 的真实 writer 事实**（迟到零写不再
    /// 由调用方超时抢先收口）。闸门阻塞写前复核时调用必须保持未完成；放行后
    /// writer 因入站未应用而显式拒绝零写，调用以 `NotSubmitted` + `not_ready`
    /// 收口，被拒帧不占号——同一 bridge、同一 relay 代际的下一帧
    /// `seq`/`messageSeq` 紧接拒帧前的水位，无缺口、重复或倒退。
    ///
    /// 时序闸门：`GatedRelay::has_unapplied_inbound()` 阻塞连接 actor 的写前
    /// 复核；调用在独立的 tokio 任务里发起（同步 Condvar 必须从测试任务释放，
    /// 不能在同一个 future 里先 await 调用再 release）。整个过程中不换代、
    /// 不 invalidate，确保下一帧与拒帧落在同一 bridge/relay 代际。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_guard_call_waits_writer_fact_and_late_zero_write_keeps_next_seq() {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端");
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("回环 WS 端口应可绑定");
        let ws = spawn_ws_handshake(listener);
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let inner = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        let gate = Arc::new(WriterGate::new());
        let relay = Arc::new(GatedRelay {
            inner: inner.clone(),
            gate: gate.clone(),
        });
        let paired = tokio::time::timeout(
            Duration::from_secs(10),
            inner.connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            }),
        )
        .await
        .expect("connect 未在时限内完成")
        .expect("真实回环 relay 应配对成功");
        assert_eq!(paired.state, ConnectionState::Paired, "桥要求已配对");

        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pump = {
            let bridge = bridge.clone();
            let pending = relay.test_inbound_counter();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        pending.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })
        };

        let target = bridge
            .bind(&TargetKey {
                session_id: SYNTHETIC_TASK_ID.to_owned(),
            })
            .await
            .expect("生产桥应绑定合成会话");
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready)
        })
        .await;

        // 宿主宣告完整队列，供守卫复核的队列身份一致匹配。
        let complete_queue = serde_json::json!({
            "items": [{
                "queueItemId": "queue-c01-gated",
                "text": "queued",
                "kind": "sendText",
                "order": {"queuePosition": 0},
                "dispatch": {"state": "queued"},
            }],
            "autoDrain": true,
        });
        ws.push_queue(Some(complete_queue));
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|v| v.ready && v.queue.known && v.queue.items.len() == 1)
        })
        .await;
        let expected_ids = vec!["queue-c01-gated".to_owned()];

        // 基线写：建立本桥序号水位，并记录拒帧前的帧数与最后序号。
        bridge
            .call(&target, AGENT_CHANNEL, "c01GatedBefore", vec![])
            .await
            .expect("基线普通 RPC 应写出");
        let before = ws.wire_seqs();
        let session_bridge = before
            .iter()
            .find(|(_, seq, _)| *seq == before.iter().map(|(_, s, _)| *s).max().unwrap_or(0))
            .map(|(id, _, _)| id.clone())
            .expect("至少一条会话桥已写出帧");
        let before_count = before
            .iter()
            .filter(|(id, _, _)| *id == session_bridge)
            .count();

        // 显式制造未应用入站；事件泵已正确归还自身计数，不再依赖计数泄漏。
        wait_until(|| inner.pending_inbound_counter().load(Ordering::SeqCst) == 0).await;
        inner.pending_inbound_counter().store(1, Ordering::SeqCst);
        // ---- ① 闸门关闭：调用挂起等待 writer 事实（不是调用方超时）----
        gate.close();
        let call_task = {
            let bridge = bridge.clone();
            let target = target.clone();
            let expected_ids = expected_ids.clone();
            tokio::spawn(async move {
                CommandPort::call_with_queue_expectation(
                    bridge.as_ref(),
                    &target,
                    AGENT_CHANNEL,
                    AGENT_SEND_COMMAND_METHOD,
                    vec![seq_probe_envelope("cmd-c01-gated-refused")],
                    Duration::from_millis(150),
                    &expected_ids,
                    false,
                    WriteEligibility::default(),
                )
                .await
            })
        };
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(
            !call_task.is_finished(),
            "闸门关闭时调用必须挂起等待 writer 事实，不得由调用方超时先收口"
        );
        // 闸门仍关闭：writer 尚未给出结论，宿主账本必须零帧。
        assert_eq!(
            ws.wire_seqs().len(),
            before.len(),
            "writer 事实到达前宿主账本必须零帧"
        );

        // ---- ② 释放闸门：writer 显式拒绝零写；调用等到事实后按 NotSubmitted 收口 ----
        gate.release();
        let refused = tokio::time::timeout(Duration::from_secs(5), call_task)
            .await
            .expect("放行后调用必须在有界时间内收到 writer 事实")
            .expect("调用任务不得 panic");
        let (submitted, error) = refused.into_parts();
        assert!(
            !submitted,
            "writer 显式零写必须映射为 NotSubmitted，got submitted={submitted}, error={error:?}"
        );
        assert!(
            error
                .as_ref()
                .expect_err("writer 零写拒绝必须带冻结错误码")
                .is(codes::NOT_READY),
            "迟到零写仍以 not_ready 收口，got {error:?}"
        );
        // 给连接 actor / 事件泵一个调度点后再看宿主账本。
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            ws.wire_seqs().len(),
            before.len(),
            "writer 显式零写拒绝后宿主账本仍须零帧"
        );
        assert!(
            ws.commands()
                .iter()
                .all(|cmd| cmd["envelope"]["commandId"]
                    != serde_json::json!("cmd-c01-gated-refused")),
            "被拒帧的应用载荷绝不能到达宿主账本"
        );

        // ---- ③ 下一帧（普通 RPC）必须同桥同代、序号连续 ----
        inner.pending_inbound_counter().store(0, Ordering::SeqCst);
        // bridge 未 invalidate：target 的桥代际保持不变（拒帧与下一帧同代）。
        let bridge_generation = target.bridge_generation();
        let _ = bridge
            .call(&target, AGENT_CHANNEL, "c01GatedAfter", vec![])
            .await;
        wait_until(|| {
            ws.wire_seqs()
                .iter()
                .filter(|(id, _, _)| *id == session_bridge)
                .count()
                > before_count
        })
        .await;
        let after: Vec<(u64, u64)> = ws
            .wire_seqs()
            .iter()
            .filter(|(id, _, _)| *id == session_bridge)
            .map(|(_, seq, message_seq)| (*seq, *message_seq))
            .collect();
        for (expected, (seq, message_seq)) in (1u64..).zip(after.iter().copied()) {
            assert_eq!(
                seq, expected,
                "迟到零写不得占号：真实写出序列须连续，got {after:?}"
            );
            assert_eq!(message_seq, expected, "messageSeq 必须同步连续");
        }
        // 代际未变（桥未换代）：所有帧仍归同一 bridge。
        assert!(ws
            .wire_seqs()
            .iter()
            .any(|(id, _, _)| *id == session_bridge));
        assert_eq!(
            target.bridge_generation(),
            bridge_generation,
            "拒帧与下一帧必须同 bridge 代际"
        );
        pump.abort();
    }

    async fn c01_split_controller_guard(case: &str, stop: bool) {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let ws = spawn_ws_handshake(listener);
        ws.c01_dual.store(true, Ordering::SeqCst);
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let relay = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        relay
            .connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            })
            .await
            .unwrap();
        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pending = relay.pending_inbound_counter().clone();
        let applied = Arc::new(AtomicUsize::new(0));
        let pump = {
            let bridge = bridge.clone();
            let pending = pending.clone();
            let applied = applied.clone();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        bridge.on_data(payload).await.expect("入站帧须成功应用");
                        pending.fetch_sub(1, Ordering::SeqCst);
                        applied.fetch_add(1, Ordering::SeqCst);
                    }
                }
            })
        };
        let target = bridge.bind(&synthetic_target()).await.unwrap();
        wait_until(|| {
            bridge.peek_view(SYNTHETIC_TASK_ID).is_some_and(|v| v.ready)
                && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        if stop {
            ws.begin_running("c01-split-exec");
        }
        ws.push_queue(Some(serde_json::json!({"items":[{"queueItemId":"c01-split-queue","text":"queued","kind":"sendText","order":{"queuePosition":0},"dispatch":{"state":"queued"}}],"autoDrain":true})));
        wait_until(|| {
            bridge.peek_view(SYNTHETIC_TASK_ID).is_some_and(|v| {
                v.ready
                    && v.queue.known
                    && v.queue.items.len() == 1
                    && v.control.as_ref().is_some_and(|c| {
                        if stop {
                            c.active_works.len() == 1
                        } else {
                            c.active_works.is_empty()
                        }
                    })
            }) && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        let queue_before = bridge.peek_view(SYNTHETIC_TASK_ID).unwrap().queue.items;
        let rows_before = bridge.task_rows();
        let commands_before = ws.commands().len();
        let frames_before = ws
            .conn_frames()
            .iter()
            .filter(|(_, _, method, _, _)| method.as_deref() == Some(AGENT_SEND_COMMAND_METHOD))
            .count();
        let applied_before = applied.load(Ordering::SeqCst);
        ws.inject_data(serde_json::json!({"c01_split_controller":case}));
        wait_until(|| {
            applied.load(Ordering::SeqCst) > applied_before && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        assert_eq!(bridge.task_rows(), rows_before, "首片不得提前应用索引");
        let invoke = |target: super::super::types::BoundTarget, id: &'static str| {
            let bridge = bridge.clone();
            async move {
                let mut envelope = seq_probe_envelope(id);
                if stop {
                    envelope["type"] = serde_json::json!(STOP_TYPE);
                    envelope["payload"] =
                        serde_json::json!({"expectedForegroundExecutionId":"c01-split-exec"});
                }
                CommandPort::call_with_queue_expectation(
                    bridge.as_ref(),
                    &target,
                    AGENT_CHANNEL,
                    AGENT_SEND_COMMAND_METHOD,
                    vec![envelope],
                    Duration::from_secs(3),
                    &["c01-split-queue".to_owned()],
                    false,
                    WriteEligibility {
                        expected_foreground_execution_id: stop.then(|| "c01-split-exec".to_owned()),
                        requires_idle_input: !stop,
                        deadline: None,
                    },
                )
                .await
                .into_parts()
            }
        };
        let (submitted, result) = invoke(target.clone(), "c01-split-half").await;
        assert!(
            !submitted && result.is_err(),
            "{case} stop={stop}: 首片后必须拒绝写入: {result:?}"
        );
        assert_eq!(ws.commands().len(), commands_before);
        assert_eq!(
            ws.conn_frames()
                .iter()
                .filter(|(_, _, method, _, _)| method.as_deref() == Some(AGENT_SEND_COMMAND_METHOD))
                .count(),
            frames_before
        );
        assert_eq!(
            bridge.peek_view(SYNTHETIC_TASK_ID).unwrap().queue.items,
            queue_before
        );
        let applied_before = applied.load(Ordering::SeqCst);
        ws.inject_data(serde_json::json!({"c01_split_controller":"second"}));
        wait_until(|| {
            applied.load(Ordering::SeqCst) > applied_before && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        assert_eq!(
            bridge.task_rows(),
            if case == "removed" {
                rows_before - 1
            } else {
                rows_before + 1
            }
        );
        let (submitted, result) = invoke(target.clone(), "c01-split-complete").await;
        assert!(
            !submitted && result.is_err(),
            "重组后的索引必须阻止旧目标写入"
        );
        assert_eq!(ws.commands().len(), commands_before);
        assert_eq!(
            bridge.peek_view(SYNTHETIC_TASK_ID).unwrap().queue.items,
            queue_before
        );
        ws.inject_data(serde_json::json!({"c01_controller":if case == "removed" { "restore-a" } else { "restore-b" }}));
        let recovered = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Ok(target) = bridge.bind(&synthetic_target()).await {
                    break target;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("索引恢复后应能重新绑定");
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|v| v.ready && v.queue.known && v.queue.items == queue_before)
                && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        let (submitted, result) = invoke(recovered, "c01-split-recovered").await;
        assert!(
            submitted && result.is_ok(),
            "索引恢复后应允许写入: {result:?}"
        );
        wait_until(|| ws.commands().len() == commands_before + 1).await;
        pump.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_split_controller_removed_blocks_stop() {
        c01_split_controller_guard("removed", true).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_split_controller_removed_blocks_send() {
        c01_split_controller_guard("removed", false).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_split_controller_duplicate_blocks_stop() {
        c01_split_controller_guard("duplicate", true).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_split_controller_duplicate_blocks_send() {
        c01_split_controller_guard("duplicate", false).await;
    }

    async fn c01_workspace_identity_conflict(mode: usize) {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let ws = spawn_ws_handshake(listener);
        ws.c01_dual.store(true, Ordering::SeqCst);
        ws.c01_identity_mode.store(mode, Ordering::SeqCst);
        if mode == 2 {
            *ws.queue_state.lock().unwrap() =
                Some(serde_json::json!({"items":[],"autoDrain":true}));
        }
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let relay = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        relay
            .connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            })
            .await
            .unwrap();
        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pending = relay.pending_inbound_counter().clone();
        let applied = Arc::new(AtomicUsize::new(0));
        let pump = {
            let bridge = bridge.clone();
            let pending = pending.clone();
            let applied = applied.clone();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        pending.fetch_sub(1, Ordering::SeqCst);
                        applied.fetch_add(1, Ordering::SeqCst);
                    }
                }
            })
        };
        let first = tokio::time::timeout(Duration::from_secs(15), bridge.bind(&synthetic_target()))
            .await
            .expect("首次绑定必须完成");
        if mode == 1 || mode == 3 {
            assert!(
                first.is_err(),
                "snapshot 身份与 listing 冲突或属于另一路径，首次绑定必须拒绝: {first:?}"
            );
            assert!(ws.commands().is_empty());
            assert!(
                !ws.conn_frames().iter().any(
                    |(_, _, method, _, _)| method.as_deref() == Some(AGENT_SEND_COMMAND_METHOD)
                ),
                "错误身份不得产生写命令帧"
            );
        } else {
            let target = first.expect("一致身份必须先能绑定");
            assert_eq!(
                target.workspace_identity.as_deref(),
                Some("c01-listing-identity")
            );
            wait_until(|| {
                bridge
                    .peek_view(SYNTHETIC_TASK_ID)
                    .is_some_and(|view| view.ready)
                    && pending.load(Ordering::SeqCst) == 0
            })
            .await;
            ws.c01_hold_snapshot.store(true, Ordering::SeqCst);
            let before = applied.load(Ordering::SeqCst);
            let subscriptions_before = ws
                .log()
                .iter()
                .filter(|method| method.as_str() == CONTROLLER_SUBSCRIBE_METHOD)
                .count();
            ws.inject_data(serde_json::json!({"c01_controller":"identity-conflict"}));
            wait_until(|| {
                applied.load(Ordering::SeqCst) > before && pending.load(Ordering::SeqCst) == 0
            })
            .await;
            for (id, stop) in [("c01-identity-send", false), ("c01-identity-stop", true)] {
                let mut envelope = seq_probe_envelope(id);
                if stop {
                    envelope["type"] = serde_json::json!(STOP_TYPE);
                    envelope["payload"] =
                        serde_json::json!({"expectedForegroundExecutionId":"c01-identity-exec"});
                }
                let (submitted, result) = CommandPort::call_with_queue_expectation(
                    bridge.as_ref(),
                    &target,
                    AGENT_CHANNEL,
                    AGENT_SEND_COMMAND_METHOD,
                    vec![envelope],
                    Duration::from_secs(3),
                    &[],
                    false,
                    WriteEligibility {
                        expected_foreground_execution_id: None,
                        requires_idle_input: false,
                        deadline: None,
                    },
                )
                .await
                .into_parts();
                assert!(
                    !submitted && result.is_err(),
                    "身份冲突后旧目标不得写入 {id}: {result:?}"
                );
            }
            assert!(ws.commands().is_empty());
            assert!(
                !ws.conn_frames().iter().any(
                    |(_, _, method, _, _)| method.as_deref() == Some(AGENT_SEND_COMMAND_METHOD)
                ),
                "身份冲突后 stop/send 均须零帧"
            );
            let rebound =
                tokio::time::timeout(Duration::from_secs(15), bridge.bind(&synthetic_target()))
                    .await;
            assert!(
                !matches!(&rebound, Ok(Ok(_))),
                "扣住恢复快照时不得绑定冲突身份: {rebound:?}"
            );
            ws.c01_hold_snapshot.store(false, Ordering::SeqCst);
            let recovered = tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Ok(target) = bridge.bind(&synthetic_target()).await {
                        break target;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .expect("放行快照后真实重订阅必须恢复");
            assert!(
                ws.log()
                    .iter()
                    .filter(|method| method.as_str() == CONTROLLER_SUBSCRIBE_METHOD)
                    .count()
                    > subscriptions_before,
                "恢复必须经过真实重订阅"
            );
            assert_eq!(
                recovered.workspace_identity.as_deref(),
                Some("c01-listing-identity")
            );
            wait_until(|| {
                bridge.peek_view(SYNTHETIC_TASK_ID).is_some_and(|view| {
                    view.ready && view.queue.known && view.queue.items.is_empty()
                }) && pending.load(Ordering::SeqCst) == 0
            })
            .await;
            let (submitted, result) = CommandPort::call_with_queue_expectation(
                bridge.as_ref(),
                &recovered,
                AGENT_CHANNEL,
                AGENT_SEND_COMMAND_METHOD,
                vec![seq_probe_envelope("c01-identity-recovered")],
                Duration::from_secs(3),
                &[],
                false,
                WriteEligibility {
                    expected_foreground_execution_id: None,
                    requires_idle_input: false,
                    deadline: None,
                },
            )
            .await
            .into_parts();
            assert!(
                submitted && result.is_ok(),
                "恢复后正确身份必须可写: {result:?}"
            );
            wait_until(|| ws.commands().len() == 1).await;
        }
        pump.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_conflicting_snapshot_identity_rejects_first_bind() {
        c01_workspace_identity_conflict(1).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_conflicting_upsert_identity_blocks_binding_and_writes() {
        c01_workspace_identity_conflict(2).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_cross_workspace_key_in_snapshot_rejects_first_bind() {
        c01_workspace_identity_conflict(3).await;
    }

    /// C01 身份兼容回归：listing 显式声明 identity 后，controller 的 snapshot 与
    /// 同一任务 upsert 在「省略 identity」/「显式重复 listing identity」之间交替，
    /// 两者必须被视作同一路由身份：索引保持 ready、拒收计数不增、绑定与写入持续可用。
    ///
    /// `initial_mode = 4` → 首个快照省略身份；`initial_mode = 2` → 首个快照显式同身份。
    /// `steps` 从相反形态开始交替，覆盖两种顺序。
    async fn c01_controller_identity_compat(initial_mode: usize, steps: &[&str]) {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let ws = spawn_ws_handshake(listener);
        ws.c01_dual.store(true, Ordering::SeqCst);
        ws.c01_identity_mode.store(initial_mode, Ordering::SeqCst);
        *ws.queue_state.lock().unwrap() = Some(serde_json::json!({"items":[],"autoDrain":true}));
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let relay = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        relay
            .connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            })
            .await
            .unwrap();
        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pending = relay.pending_inbound_counter().clone();
        let applied = Arc::new(AtomicUsize::new(0));
        let pump = {
            let bridge = bridge.clone();
            let pending = pending.clone();
            let applied = applied.clone();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        pending.fetch_sub(1, Ordering::SeqCst);
                        applied.fetch_add(1, Ordering::SeqCst);
                    }
                }
            })
        };
        let target =
            tokio::time::timeout(Duration::from_secs(15), bridge.bind(&synthetic_target()))
                .await
                .expect("首次绑定必须完成")
                .expect("listing 显式 identity 必须可绑定");
        assert_eq!(
            target.workspace_identity.as_deref(),
            Some("c01-listing-identity")
        );
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready && view.queue.known)
                && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        let rows_before = bridge.task_rows();
        let rejected_before = bridge.task_rows_rejected();
        assert_eq!(rejected_before, 0, "兼容基线不得已有行拒收");
        assert!(rows_before > 0, "兼容基线必须已有真实任务行");

        for op in steps {
            let before = applied.load(Ordering::SeqCst);
            ws.inject_data(serde_json::json!({"c01_controller":op}));
            wait_until(|| {
                applied.load(Ordering::SeqCst) > before && pending.load(Ordering::SeqCst) == 0
            })
            .await;
            assert_eq!(
                bridge.task_rows_rejected(),
                rejected_before,
                "{op}: 省略/显式重复同一 identity 不得增加拒收"
            );
            assert_eq!(
                bridge.task_rows(),
                rows_before,
                "{op}: 同一任务行必须保留（不得被当作冲突丢弃）"
            );
            assert!(
                bridge
                    .peek_view(SYNTHETIC_TASK_ID)
                    .is_some_and(|view| view.ready),
                "{op}: 投影必须保持 ready"
            );
        }

        // cached bind 会重新核对 rows_ready 与行身份：拒收计数若增长这里会失败。
        let rebound =
            tokio::time::timeout(Duration::from_secs(15), bridge.bind(&synthetic_target()))
                .await
                .expect("兼容交替后绑定必须完成")
                .expect("兼容交替后必须继续可绑定");
        assert_eq!(
            rebound.workspace_identity.as_deref(),
            Some("c01-listing-identity")
        );
        let (submitted, result) = CommandPort::call_with_queue_expectation(
            bridge.as_ref(),
            &rebound,
            AGENT_CHANNEL,
            AGENT_SEND_COMMAND_METHOD,
            vec![seq_probe_envelope("c01-identity-compat-write")],
            Duration::from_secs(3),
            &[],
            false,
            WriteEligibility {
                expected_foreground_execution_id: None,
                requires_idle_input: false,
                deadline: None,
            },
        )
        .await
        .into_parts();
        assert!(
            submitted && result.is_ok(),
            "兼容交替后必须继续可写: {result:?}"
        );
        wait_until(|| ws.commands().len() == 1).await;
        pump.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_controller_identity_omitted_snapshot_then_explicit_upsert_stays_ready() {
        // 顺序：省略快照 → 显式同身份 upsert → 显式快照 → 省略 upsert。
        c01_controller_identity_compat(4, &["identity-same", "snapshot-same", "identity-omitted"])
            .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_controller_identity_explicit_snapshot_then_omitted_upsert_stays_ready() {
        // 顺序反转：显式快照 → 省略 upsert → 省略快照 → 显式同身份 upsert。
        c01_controller_identity_compat(
            2,
            &["identity-omitted", "snapshot-omitted", "identity-same"],
        )
        .await;
    }

    /// C01 显式冲突保守拒绝：快照可省略身份，但一旦**显式**给出与 listing 不同的
    /// identity，必须整帧拒收（清空该 workspace 旧行），不得静默归一化成 listing 身份，
    /// 也不得继续绑定/写入。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_controller_identity_explicit_conflict_after_omitted_snapshot_rejects() {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let ws = spawn_ws_handshake(listener);
        ws.c01_dual.store(true, Ordering::SeqCst);
        ws.c01_identity_mode.store(4, Ordering::SeqCst);
        *ws.queue_state.lock().unwrap() = Some(serde_json::json!({"items":[],"autoDrain":true}));
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let relay = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        relay
            .connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            })
            .await
            .unwrap();
        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pending = relay.pending_inbound_counter().clone();
        let applied = Arc::new(AtomicUsize::new(0));
        let pump = {
            let bridge = bridge.clone();
            let pending = pending.clone();
            let applied = applied.clone();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        pending.fetch_sub(1, Ordering::SeqCst);
                        applied.fetch_add(1, Ordering::SeqCst);
                    }
                }
            })
        };
        let target =
            tokio::time::timeout(Duration::from_secs(10), bridge.bind(&synthetic_target()))
                .await
                .expect("首次绑定必须完成")
                .expect("省略快照 + listing identity 必须可绑定");
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready && view.queue.known)
                && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        assert!(bridge.task_rows() > 0);

        let rejected_before = bridge.task_rows_rejected();
        // 扣住恢复快照，观察冲突帧本身的保守拒收（不被自动重订阅掩盖）。
        ws.c01_hold_snapshot.store(true, Ordering::SeqCst);
        let before = applied.load(Ordering::SeqCst);
        ws.inject_data(serde_json::json!({"c01_controller":"identity-conflict"}));
        wait_until(|| {
            applied.load(Ordering::SeqCst) > before && pending.load(Ordering::SeqCst) == 0
        })
        .await;

        // C01a：窗口级索引下，wrong-identity 的 upsert 在每个订阅视图内都是
        // 「同键单行、身份被改写」——视图本身自洽，不构成帧级冲突；判据是
        // 冻结目标不再被当前索引确认：绑定失败 + 写零出站（下方断言）。
        let _ = rejected_before;
        // 恢复快照被扣住：拒绝路径不得在收帧窗内自行恢复绑定。
        let blocked =
            tokio::time::timeout(Duration::from_secs(1), bridge.bind(&synthetic_target())).await;
        assert!(
            !matches!(&blocked, Ok(Ok(_))),
            "显式冲突不得被静默归一化后继续绑定: {blocked:?}"
        );
        let (submitted, result) = CommandPort::call_with_queue_expectation(
            bridge.as_ref(),
            &target,
            AGENT_CHANNEL,
            AGENT_SEND_COMMAND_METHOD,
            vec![seq_probe_envelope("c01-identity-conflict-write")],
            Duration::from_secs(3),
            &[],
            false,
            WriteEligibility {
                expected_foreground_execution_id: None,
                requires_idle_input: false,
                deadline: None,
            },
        )
        .await
        .into_parts();
        assert!(
            !submitted && result.is_err(),
            "显式冲突后旧目标不得写入: {result:?}"
        );
        assert!(ws.commands().is_empty(), "显式冲突后不得产生写命令");
        assert!(
            !ws.conn_frames()
                .iter()
                .any(|(_, _, method, _, _)| method.as_deref() == Some(AGENT_SEND_COMMAND_METHOD)),
            "显式冲突后 stop/send 均须零帧"
        );
        pump.abort();
    }

    // 固定官方 controller.ts @ 3c5b227649371507ddc4eb46ac5133afe6db1cab。
    fn c01_official_row(
        path: &str,
        task: &str,
        source: &str,
        remote: &str,
        identity: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "address":{"sourceServerId":source,"remoteSessionId":remote,"workspacePath":path,"workspaceIdentity":identity,"taskId":task},
            "meta":{"taskId":task,"traceId":"trace-c01","title":"C01","workspacePath":path,"workspaceIdentity":identity,"createdAt":1,"updatedAt":1,"mode":"default"},
            "membership":{"pinned":false,"archived":false,"active":true},
            "sourceAvailability":"online","liveStatus":"idle"
        })
    }

    fn c01_cursor_snapshot_event(subscription: &str) -> serde_json::Value {
        let mut row = c01_official_row(
            SYNTHETIC_WORKSPACE_PATH,
            SYNTHETIC_TASK_ID,
            "local",
            "remote",
            "c01-listing-identity",
        );
        row["address"]
            .as_object_mut()
            .unwrap()
            .remove("sourceServerId");
        row["address"]
            .as_object_mut()
            .unwrap()
            .remove("remoteSessionId");
        serde_json::json!({"wireVersion":V4_WIRE_PROTOCOL_VERSION,"topic":CONTROLLER_TASKS_INDEX_TOPIC,"subscriptionId":subscription,"logEpoch":"epoch-a","fromSeq":0,"toSeq":4,"sentAt":0,"payload":{"kind":"snapshot","snapshot":{"protocolVersion":1,"logEpoch":"epoch-a","tasks":[row]}}})
    }

    async fn c01_cursor_relay(case: &str) {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let ws = spawn_ws_handshake(listener);
        ws.c01_dual.store(true, Ordering::SeqCst);
        ws.c01_identity_mode.store(
            if case == "ack-before-snapshot" {
                21
            } else {
                20
            },
            Ordering::SeqCst,
        );
        *ws.queue_state.lock().unwrap() = Some(serde_json::json!({"items":[],"autoDrain":true}));
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let relay = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        relay
            .connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            })
            .await
            .unwrap();
        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pending = relay.pending_inbound_counter().clone();
        let applied = Arc::new(AtomicUsize::new(0));
        let pump = {
            let bridge = bridge.clone();
            let pending = pending.clone();
            let applied = applied.clone();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        pending.fetch_sub(1, Ordering::SeqCst);
                        applied.fetch_add(1, Ordering::SeqCst);
                    }
                }
            })
        };
        let target = bridge.bind(&synthetic_target()).await.expect("基线绑定");
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|v| v.ready && v.queue.known)
                && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        if case == "ack-before-snapshot" {
            assert!(bridge.task_rows() > 0, "ACK 前快照必须在 ACK 后生效");
            pump.abort();
            return;
        }
        ws.c01_hold_snapshot.store(true, Ordering::SeqCst);
        let row = c01_official_row(
            SYNTHETIC_WORKSPACE_PATH,
            SYNTHETIC_TASK_ID,
            "local",
            "remote",
            "c01-listing-identity",
        );
        let mut row = row;
        row["address"]
            .as_object_mut()
            .unwrap()
            .remove("sourceServerId");
        row["address"]
            .as_object_mut()
            .unwrap()
            .remove("remoteSessionId");
        let snapshot = serde_json::json!({"kind":"snapshot","snapshot":{"protocolVersion":1,"logEpoch":"epoch-a","tasks":[row]}});
        let before = applied.load(Ordering::SeqCst);
        ws.inject_data(serde_json::json!({"c01_cursor_frame":{"epoch":"epoch-a","from":0,"to":4,"payload":snapshot}}));
        wait_until(|| {
            applied.load(Ordering::SeqCst) > before && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        let baseline = bridge
            .bind(&synthetic_target())
            .await
            .expect("合法官方快照后必须可绑定");
        let delta = serde_json::json!({"kind":"deltas","deltas":[]});
        let invalid = match case {
            "physical-gap-old-message" => {
                serde_json::json!({"epoch":"epoch-a","from":4,"to":5,"payload":delta,"physical_gap_old_message":true})
            }
            "gap" => serde_json::json!({"epoch":"epoch-a","from":6,"to":7,"payload":delta}),
            "rewind" => serde_json::json!({"epoch":"epoch-a","from":3,"to":4,"payload":delta}),
            "to-before-from" => {
                serde_json::json!({"epoch":"epoch-a","from":4,"to":3,"payload":delta})
            }
            "epoch" => serde_json::json!({"epoch":"epoch-b","from":4,"to":5,"payload":delta}),
            "snapshot-epoch" => {
                serde_json::json!({"epoch":"epoch-b","from":0,"to":5,"payload":snapshot})
            }
            "snapshot-from" => {
                serde_json::json!({"epoch":"epoch-a","from":1,"to":5,"payload":snapshot})
            }
            "workspace-updated" => serde_json::Value::Null,
            _ => unreachable!(),
        };
        let subscriptions_before = ws
            .log()
            .iter()
            .filter(|m| m.as_str() == CONTROLLER_SUBSCRIBE_METHOD)
            .count();
        let before = applied.load(Ordering::SeqCst);
        if case == "workspace-updated" {
            ws.inject_data(serde_json::json!({"zcode_type":"workspace-list-updated","result":{"activeWorkspaceKey":"c01-listing-identity","workspaces":[{"workspacePath":SYNTHETIC_WORKSPACE_PATH,"workspaceIdentity":"c01-listing-identity","label":"C01","kind":"local"},{"workspacePath":"/tmp/c01-workspace-b","label":"C01 B","kind":"local"}]}}));
        } else {
            ws.inject_data(serde_json::json!({"c01_cursor_frame":invalid}));
        }
        wait_until(|| {
            applied.load(Ordering::SeqCst) > before && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        let (submitted, result) = CommandPort::call_with_queue_expectation(
            bridge.as_ref(),
            &baseline,
            AGENT_CHANNEL,
            AGENT_SEND_COMMAND_METHOD,
            vec![seq_probe_envelope("c01-cursor-blocked")],
            Duration::from_secs(3),
            &[],
            false,
            WriteEligibility {
                expected_foreground_execution_id: None,
                requires_idle_input: false,
                deadline: None,
            },
        )
        .await
        .into_parts();
        assert!(
            !submitted && result.is_err(),
            "{case}: 失效索引的旧绑定不得写入: {result:?}"
        );
        assert!(ws.commands().is_empty(), "{case}: 宿主必须零写");
        assert!(
            !ws.conn_frames()
                .iter()
                .any(|(_, _, method, _, _)| method.as_deref() == Some(AGENT_SEND_COMMAND_METHOD)),
            "{case}: 不得发出物理命令帧"
        );
        let blocked =
            tokio::time::timeout(Duration::from_secs(1), bridge.bind(&synthetic_target())).await;
        assert!(
            !matches!(blocked, Ok(Ok(_))),
            "{case}: 未收到当前订阅新快照前不得恢复"
        );
        let recovery = {
            let bridge = bridge.clone();
            tokio::spawn(async move {
                loop {
                    if let Ok(target) = bridge.bind(&synthetic_target()).await {
                        break target;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            while ws
                .log()
                .iter()
                .filter(|m| m.as_str() == CONTROLLER_SUBSCRIBE_METHOD)
                .count()
                <= subscriptions_before
            {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("必须真实发起新 controller 订阅");
        // 注入分支只向序号晚于失效前的当前订阅发送；假宿主处理完订阅并写出 ACK 后才会处理此注入。
        let recovered = tokio::time::timeout(Duration::from_secs(15), async {
            while !recovery.is_finished() {
                ws.inject_data(serde_json::json!({"c01_cursor_frame":{"epoch":"epoch-a","from":0,"to":4,"payload":snapshot,"after_subscription":subscriptions_before}}));
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            recovery.await.expect("恢复任务必须正常结束")
        }).await.expect("当前订阅的新快照应恢复绑定");
        assert!(
            ws.log()
                .iter()
                .filter(|m| m.as_str() == CONTROLLER_SUBSCRIBE_METHOD)
                .count()
                > subscriptions_before,
            "恢复必须经过新的 controller 订阅"
        );
        let (submitted, result) = CommandPort::call_with_queue_expectation(
            bridge.as_ref(),
            &recovered,
            AGENT_CHANNEL,
            AGENT_SEND_COMMAND_METHOD,
            vec![seq_probe_envelope("c01-cursor-recovered")],
            Duration::from_secs(3),
            &[],
            false,
            WriteEligibility {
                expected_foreground_execution_id: None,
                requires_idle_input: false,
                deadline: None,
            },
        )
        .await
        .into_parts();
        assert!(
            submitted && result.is_ok(),
            "新快照恢复后应可写: {result:?}"
        );
        let _ = target;
        pump.abort();
    }

    macro_rules! c01_cursor_test {
        ($name:ident, $case:literal) => {
            #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
            async fn $name() {
                c01_cursor_relay($case).await;
            }
        };
    }
    c01_cursor_test!(
        c01_cursor_snapshot_before_ack_becomes_ready,
        "ack-before-snapshot"
    );
    c01_cursor_test!(
        c01_cursor_physical_gap_with_old_message_invalidates_index,
        "physical-gap-old-message"
    );
    c01_cursor_test!(c01_cursor_gap_blocks_old_binding, "gap");
    c01_cursor_test!(c01_cursor_rewind_blocks_old_binding, "rewind");
    c01_cursor_test!(
        c01_cursor_to_before_from_blocks_old_binding,
        "to-before-from"
    );
    c01_cursor_test!(c01_cursor_epoch_change_blocks_old_binding, "epoch");
    c01_cursor_test!(
        c01_cursor_snapshot_epoch_mismatch_blocks_old_binding,
        "snapshot-epoch"
    );
    c01_cursor_test!(
        c01_cursor_snapshot_from_nonzero_blocks_old_binding,
        "snapshot-from"
    );
    c01_cursor_test!(
        c01_cursor_workspace_list_updated_blocks_old_binding,
        "workspace-updated"
    );

    async fn c01_global_index_relay(case: &str) {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let ws = spawn_ws_handshake(listener);
        ws.c01_dual.store(true, Ordering::SeqCst);
        ws.c01_identity_mode.store(4, Ordering::SeqCst);
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let relay = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        relay
            .connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            })
            .await
            .unwrap();
        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pending = relay.pending_inbound_counter().clone();
        let applied = Arc::new(AtomicUsize::new(0));
        let pump = {
            let bridge = bridge.clone();
            let pending = pending.clone();
            let applied = applied.clone();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        pending.fetch_sub(1, Ordering::SeqCst);
                        applied.fetch_add(1, Ordering::SeqCst);
                    }
                }
            })
        };
        let missing = TargetKey {
            session_id: "c01-missing-session".into(),
        };
        assert!(bridge.bind(&missing).await.is_err());
        wait_until(|| {
            ws.log()
                .iter()
                .filter(|method| method.as_str() == CONTROLLER_SUBSCRIBE_METHOD)
                .count()
                >= 2
                && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        ws.c01_hold_snapshot.store(true, Ordering::SeqCst);
        let mut a = c01_official_row(
            SYNTHETIC_WORKSPACE_PATH,
            SYNTHETIC_TASK_ID,
            "server-a",
            "remote-a",
            "c01-listing-identity",
        );
        if case == "snapshot" || case == "delta" {
            let address = a["address"].as_object_mut().unwrap();
            address.remove("sourceServerId");
            address.remove("remoteSessionId");
        }
        if case == "delta" {
            a["address"]
                .as_object_mut()
                .unwrap()
                .remove("workspaceIdentity");
            a["meta"]
                .as_object_mut()
                .unwrap()
                .remove("workspaceIdentity");
        }
        let b = if case == "snapshot" || case == "delta" {
            c01_official_row(
                "/tmp/c01-workspace-b",
                SYNTHETIC_TASK_ID_B,
                "server-b",
                "remote-b",
                "identity-b",
            )
        } else {
            c01_official_row(
                SYNTHETIC_WORKSPACE_PATH,
                SYNTHETIC_TASK_ID,
                "server-b",
                "remote-b",
                "c01-listing-identity",
            )
        };
        let payload = if case == "delta" {
            serde_json::json!({"kind":"deltas","deltas":[{"op":"task.upserted","task":a},{"op":"task.upserted","task":b}]})
        } else if case == "unique-remote" {
            serde_json::json!({"kind":"snapshot","snapshot":{"protocolVersion":1,"logEpoch":"c01-global","tasks":[a]}})
        } else {
            serde_json::json!({"kind":"snapshot","snapshot":{"protocolVersion":1,"logEpoch":"c01-global","tasks":[a,b]}})
        };
        let before = applied.load(Ordering::SeqCst);
        ws.inject_data(serde_json::json!({"c01_global_index":payload}));
        wait_until(|| {
            applied.load(Ordering::SeqCst) >= before + 2 && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        if case == "snapshot" || case == "delta" {
            assert!(
                bridge.bind(&synthetic_target()).await.is_ok(),
                "合法跨工作区帧不得使 controller 失效"
            );
        } else if case == "unique-remote" {
            let result = bridge.bind(&synthetic_target()).await;
            assert!(
                matches!(&result, Err(error) if error.is(codes::NOT_READY)),
                "唯一远端来源不得绑定未授权的路由: {result:?}"
            );
        } else {
            if case == "remove" {
                let before = applied.load(Ordering::SeqCst);
                ws.inject_data(serde_json::json!({"c01_global_index":{"kind":"deltas","deltas":[{"op":"task.removed","address":{"sourceServerId":"server-c","remoteSessionId":"remote-c","workspacePath":SYNTHETIC_WORKSPACE_PATH,"workspaceIdentity":"c01-listing-identity","taskId":SYNTHETIC_TASK_ID}}]}}));
                wait_until(|| {
                    applied.load(Ordering::SeqCst) >= before + 2
                        && pending.load(Ordering::SeqCst) == 0
                })
                .await;
            }
            let result = bridge.bind(&synthetic_target()).await;
            assert!(
                matches!(&result, Err(error) if error.is(codes::TARGET_AMBIGUOUS)),
                "不同来源的相同 taskId 必须保持歧义: {result:?}"
            );
        }
        assert!(
            !ws.conn_frames()
                .iter()
                .any(|(_, _, method, _, _)| method.as_deref() == Some(AGENT_SEND_COMMAND_METHOD)),
            "歧义时不得写命令"
        );
        pump.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_global_snapshot_accepts_multiple_workspaces_over_relay() {
        c01_global_index_relay("snapshot").await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_global_delta_accepts_multiple_workspaces_over_relay() {
        c01_global_index_relay("delta").await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_global_same_task_distinct_sources_are_ambiguous_over_relay() {
        c01_global_index_relay("ambiguous").await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_global_remove_uses_full_address_over_relay() {
        c01_global_index_relay("remove").await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_global_unique_remote_source_is_not_bindable_over_relay() {
        c01_global_index_relay("unique-remote").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_removed_with_wrong_identity_must_not_hide_duplicate_task() {
        use super::super::types::codes;
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let ws = spawn_ws_handshake(listener);
        ws.c01_dual.store(true, Ordering::SeqCst);
        ws.c01_identity_mode.store(2, Ordering::SeqCst);
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let relay = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        relay
            .connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            })
            .await
            .unwrap();
        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pending = relay.pending_inbound_counter().clone();
        let applied = Arc::new(AtomicUsize::new(0));
        let pump = {
            let bridge = bridge.clone();
            let pending = pending.clone();
            let applied = applied.clone();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        pending.fetch_sub(1, Ordering::SeqCst);
                        applied.fetch_add(1, Ordering::SeqCst);
                    }
                }
            })
        };
        let missing = TargetKey {
            session_id: "c01-missing-session".to_owned(),
        };
        assert!(
            bridge.bind(&missing).await.is_err(),
            "先建立索引但不绑定待测会话"
        );
        wait_until(|| {
            ws.log()
                .iter()
                .filter(|method| method.as_str() == CONTROLLER_SUBSCRIBE_METHOD)
                .count()
                >= 2
                && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        let before = applied.load(Ordering::SeqCst);
        ws.inject_data(serde_json::json!({"c01_controller":"duplicate"}));
        wait_until(|| {
            applied.load(Ordering::SeqCst) > before && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        let error = bridge
            .bind(&synthetic_target())
            .await
            .expect_err("两工作区同名必须先确认为歧义");
        assert!(
            error.is(codes::TARGET_AMBIGUOUS),
            "初始歧义必须来自重名: {error:?}"
        );
        ws.c01_hold_snapshot.store(true, Ordering::SeqCst);
        let rows_before = bridge.task_rows();
        let before = applied.load(Ordering::SeqCst);
        ws.inject_data(serde_json::json!({"c01_controller":"remove-wrong-identity"}));
        wait_until(|| {
            applied.load(Ordering::SeqCst) > before && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        let result =
            tokio::time::timeout(Duration::from_secs(15), bridge.bind(&synthetic_target())).await;
        if bridge.task_rows() < rows_before {
            assert!(
                matches!(&result, Ok(Err(error)) if error.is(codes::NOT_READY)) || result.is_err(),
                "若清除行则索引必须失效，不能把错误删除当成有效更新: {result:?}"
            );
        } else {
            assert!(
                matches!(&result, Ok(Err(error)) if error.is(codes::TARGET_AMBIGUOUS)),
                "保留重名时必须维持歧义: {result:?}"
            );
        }
        assert!(
            !matches!(&result, Ok(Ok(_))),
            "错误身份删除不得隐藏重名并绑定另一工作区: {result:?}"
        );
        assert!(ws.commands().is_empty());
        assert!(!ws
            .conn_frames()
            .iter()
            .any(|(_, _, method, _, _)| method.as_deref() == Some(AGENT_SEND_COMMAND_METHOD)));
        pump.abort();
    }

    async fn c01_invalid_identity_field(kind: &str, value: serde_json::Value, mode: usize) {
        use super::super::types::codes;
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let ws = spawn_ws_handshake(listener);
        ws.c01_dual.store(true, Ordering::SeqCst);
        ws.c01_identity_mode.store(mode, Ordering::SeqCst);
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let relay = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        relay
            .connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            })
            .await
            .unwrap();
        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pending = relay.pending_inbound_counter().clone();
        let applied = Arc::new(AtomicUsize::new(0));
        let pump = {
            let bridge = bridge.clone();
            let pending = pending.clone();
            let applied = applied.clone();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        pending.fetch_sub(1, Ordering::SeqCst);
                        applied.fetch_add(1, Ordering::SeqCst);
                    }
                }
            })
        };
        if kind != "snapshot" {
            let missing = TargetKey {
                session_id: "c01-missing-session".to_owned(),
            };
            assert!(
                bridge.bind(&missing).await.is_err(),
                "建立索引但不绑定待测会话"
            );
            wait_until(|| {
                ws.log()
                    .iter()
                    .filter(|method| method.as_str() == CONTROLLER_SUBSCRIBE_METHOD)
                    .count()
                    >= 2
                    && pending.load(Ordering::SeqCst) == 0
            })
            .await;
            if kind == "removed" {
                let before = applied.load(Ordering::SeqCst);
                ws.inject_data(serde_json::json!({"c01_controller":"duplicate"}));
                wait_until(|| {
                    applied.load(Ordering::SeqCst) > before && pending.load(Ordering::SeqCst) == 0
                })
                .await;
                let error = bridge
                    .bind(&synthetic_target())
                    .await
                    .expect_err("非法删除前必须先确认为重名");
                assert!(
                    error.is(codes::TARGET_AMBIGUOUS),
                    "重名必须真实存在: {error:?}"
                );
            }
            ws.c01_hold_snapshot.store(true, Ordering::SeqCst);
            let before = applied.load(Ordering::SeqCst);
            ws.inject_data(serde_json::json!({"c01_controller":format!("invalid-identity-{kind}"),"identity":value}));
            wait_until(|| {
                applied.load(Ordering::SeqCst) > before && pending.load(Ordering::SeqCst) == 0
            })
            .await;
        }
        let result =
            tokio::time::timeout(Duration::from_secs(15), bridge.bind(&synthetic_target())).await;
        assert!(
            !matches!(&result, Ok(Ok(_))),
            "{kind} 的显式非法 workspaceIdentity={value} 不得作为缺失身份绑定: {result:?}"
        );
        assert!(ws.commands().is_empty());
        assert!(!ws
            .conn_frames()
            .iter()
            .any(|(_, _, method, _, _)| method.as_deref() == Some(AGENT_SEND_COMMAND_METHOD)));
        pump.abort();
    }

    macro_rules! invalid_identity_test {
        ($name:ident, $kind:literal, $value:expr, $mode:expr) => {
            #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
            async fn $name() {
                c01_invalid_identity_field($kind, $value, $mode).await;
            }
        };
    }
    invalid_identity_test!(
        c01_invalid_identity_snapshot_null,
        "snapshot",
        serde_json::Value::Null,
        10
    );
    invalid_identity_test!(
        c01_invalid_identity_snapshot_number,
        "snapshot",
        serde_json::json!(42),
        11
    );
    invalid_identity_test!(
        c01_invalid_identity_snapshot_object,
        "snapshot",
        serde_json::json!({"unexpected":true}),
        12
    );
    invalid_identity_test!(
        c01_invalid_identity_upsert_null,
        "upsert",
        serde_json::Value::Null,
        0
    );
    invalid_identity_test!(
        c01_invalid_identity_upsert_number,
        "upsert",
        serde_json::json!(42),
        0
    );
    invalid_identity_test!(
        c01_invalid_identity_upsert_object,
        "upsert",
        serde_json::json!({"unexpected":true}),
        0
    );
    invalid_identity_test!(
        c01_invalid_identity_removed_null,
        "removed",
        serde_json::Value::Null,
        0
    );
    invalid_identity_test!(
        c01_invalid_identity_removed_number,
        "removed",
        serde_json::json!(42),
        0
    );
    invalid_identity_test!(
        c01_invalid_identity_removed_object,
        "removed",
        serde_json::json!({"unexpected":true}),
        0
    );

    // 只下发首片，整个 TTL 窗口不补末片或其他入站帧；必须由生产桥主动重订阅。
    async fn c01_silent_missing_fragment_ttl(stop: bool) {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let ws = spawn_ws_handshake(listener);
        ws.c01_dual.store(true, Ordering::SeqCst);
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let relay = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        relay
            .connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            })
            .await
            .unwrap();
        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pending = relay.pending_inbound_counter().clone();
        let applied = Arc::new(AtomicUsize::new(0));
        let pump = {
            let bridge = bridge.clone();
            let pending = pending.clone();
            let applied = applied.clone();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        pending.fetch_sub(1, Ordering::SeqCst);
                        applied.fetch_add(1, Ordering::SeqCst);
                    }
                }
            })
        };
        let target = bridge.bind(&synthetic_target()).await.unwrap();
        wait_until(|| {
            bridge.peek_view(SYNTHETIC_TASK_ID).is_some_and(|v| v.ready)
                && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        if stop {
            ws.begin_running("c01-ttl-exec");
        }
        ws.push_queue(Some(serde_json::json!({"items":[{"queueItemId":"c01-ttl-queue","text":"queued","kind":"sendText","order":{"queuePosition":0},"dispatch":{"state":"queued"}}],"autoDrain":true})));
        wait_until(|| {
            bridge.peek_view(SYNTHETIC_TASK_ID).is_some_and(|v| {
                v.ready
                    && v.queue.known
                    && v.queue.items.len() == 1
                    && v.control.as_ref().is_some_and(|c| {
                        if stop {
                            c.active_works.len() == 1
                        } else {
                            c.active_works.is_empty()
                        }
                    })
            }) && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        let queue_before = bridge.peek_view(SYNTHETIC_TASK_ID).unwrap().queue.items;
        let commands_before = ws.commands().len();
        let command_frames = || {
            ws.conn_frames()
                .iter()
                .filter(|(_, _, method, _, _)| method.as_deref() == Some(AGENT_SEND_COMMAND_METHOD))
                .count()
        };
        let frames_before = command_frames();
        let subscriptions = || {
            ws.log()
                .iter()
                .filter(|method| method.as_str() == CONTROLLER_SUBSCRIBE_METHOD)
                .count()
        };
        let subscriptions_before = subscriptions();
        let applied_before = applied.load(Ordering::SeqCst);
        ws.c01_hold_snapshot.store(true, Ordering::SeqCst);
        ws.inject_data(serde_json::json!({"c01_split_controller":"removed"}));
        wait_until(|| {
            applied.load(Ordering::SeqCst) > applied_before && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        let invoke = |target: super::super::types::BoundTarget, id: &'static str| {
            let bridge = bridge.clone();
            async move {
                let mut envelope = seq_probe_envelope(id);
                if stop {
                    envelope["type"] = serde_json::json!(STOP_TYPE);
                    envelope["payload"] =
                        serde_json::json!({"expectedForegroundExecutionId":"c01-ttl-exec"});
                }
                CommandPort::call_with_queue_expectation(
                    bridge.as_ref(),
                    &target,
                    AGENT_CHANNEL,
                    AGENT_SEND_COMMAND_METHOD,
                    vec![envelope],
                    Duration::from_secs(3),
                    &["c01-ttl-queue".to_owned()],
                    false,
                    WriteEligibility {
                        expected_foreground_execution_id: stop.then(|| "c01-ttl-exec".to_owned()),
                        requires_idle_input: !stop,
                        deadline: None,
                    },
                )
                .await
                .into_parts()
            }
        };
        let (submitted, result) = invoke(target.clone(), "c01-ttl-incomplete").await;
        assert!(
            !submitted && result.is_err(),
            "未完成分片必须阻止旧索引写入: {result:?}"
        );
        assert_eq!(ws.commands().len(), commands_before);
        assert_eq!(command_frames(), frames_before);
        // 不发送第二片或任何探测帧；仅观察真实 controller subscribe RPC。
        tokio::time::sleep(Duration::from_millis(super::super::codec::ASSEMBLY_TTL_MS)).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while subscriptions() <= subscriptions_before {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("静默丢失末片后 TTL 必须主动触发 controller 重订阅");
        let (submitted, result) = invoke(target, "c01-ttl-expired").await;
        assert!(
            !submitted && result.is_err(),
            "TTL 过期后旧目标必须保持失效: {result:?}"
        );
        assert_eq!(ws.commands().len(), commands_before);
        assert_eq!(command_frames(), frames_before);
        ws.c01_hold_snapshot.store(false, Ordering::SeqCst);
        let recovered = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Ok(target) = bridge.bind(&synthetic_target()).await {
                    break target;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("真实重订阅快照必须恢复索引");
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|v| v.ready && v.queue.known && v.queue.items == queue_before)
                && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        let (submitted, result) = invoke(recovered, "c01-ttl-recovered").await;
        assert!(
            submitted && result.is_ok(),
            "重订阅恢复后应允许写入: {result:?}"
        );
        wait_until(|| ws.commands().len() == commands_before + 1).await;
        assert_eq!(command_frames(), frames_before + 1);
        pump.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_silent_missing_fragment_ttl_blocks_stop_and_resubscribes() {
        c01_silent_missing_fragment_ttl(true).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_silent_missing_fragment_ttl_blocks_send_and_resubscribes() {
        c01_silent_missing_fragment_ttl(false).await;
    }

    async fn c01_writer_index_drift(case: &str, stop: bool) {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let ws = spawn_ws_handshake(listener);
        ws.c01_dual.store(true, Ordering::SeqCst);
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let inner = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        let gate = Arc::new(WriterGate::new());
        let relay = Arc::new(GatedRelay {
            inner: inner.clone(),
            gate: gate.clone(),
        });
        inner
            .connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            })
            .await
            .unwrap();
        let bridge = Arc::new(BridgeManager::with_timing(relay, BridgeTiming::default()));
        let pending = inner.pending_inbound_counter().clone();
        let paused = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let resume = Arc::new(tokio::sync::Notify::new());
        let pump = {
            let bridge = bridge.clone();
            let pending = pending.clone();
            let paused = paused.clone();
            let resume = resume.clone();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        while paused.load(Ordering::SeqCst) {
                            resume.notified().await;
                        }
                        let _ = bridge.on_data(payload).await;
                        pending.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })
        };
        let target = bridge
            .bind(&synthetic_target())
            .await
            .expect("完整索引必须允许绑定");
        wait_until(|| {
            bridge.peek_view(SYNTHETIC_TASK_ID).is_some_and(|v| v.ready)
                && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        if stop {
            ws.begin_running("c01-exec");
        }
        ws.push_queue(Some(serde_json::json!({"items":[{"queueItemId":"c01-index-queue","text":"queued","kind":"sendText","order":{"queuePosition":0},"dispatch":{"state":"queued"}}],"autoDrain":true})));
        wait_until(|| {
            bridge.peek_view(SYNTHETIC_TASK_ID).is_some_and(|v| {
                v.ready
                    && v.queue.known
                    && v.queue.items.len() == 1
                    && v.control.as_ref().is_some_and(|c| {
                        if stop {
                            c.active_works.len() == 1
                        } else {
                            c.active_works.is_empty()
                        }
                    })
            }) && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        let before = ws.commands().len();
        let before_wire = ws
            .conn_frames()
            .iter()
            .filter(|(_, _, method, _, _)| method.as_deref() == Some(AGENT_SEND_COMMAND_METHOD))
            .count();
        let rows_before = bridge.task_rows();
        let queue_before = bridge.peek_view(SYNTHETIC_TASK_ID).unwrap().queue.items;
        assert_eq!(queue_before[0].position, Some(0));
        paused.store(true, Ordering::SeqCst);
        if case.starts_with("gap") || case == "unknown-kind" || case.starts_with("malformed-") {
            ws.c01_hold_snapshot.store(true, Ordering::SeqCst);
        }
        if let Some(split_case) = case.strip_prefix("split-") {
            ws.inject_data(serde_json::json!({"c01_split_controller":split_case}));
        } else {
            ws.inject_data(serde_json::json!({"c01_controller":case}));
        }
        // removed/duplicate 向两个 controller 订阅各广播一帧。写闸会阻塞同一个
        // socket actor；只等首帧就关闸时，第二帧可能尚未收取，另一份视图仍保留旧行。
        // 应用泵已暂停，先等两帧均进入待应用队列，才允许 writer 进入最终复核。
        let expected_pending = if matches!(case, "removed" | "duplicate") {
            2
        } else {
            1
        };
        wait_until(|| pending.load(Ordering::SeqCst) >= expected_pending).await;
        gate.close();
        // 即使等待失败或断言提前退出，也不能让连接线程永久阻塞。
        struct ReleaseWriter(Arc<WriterGate>);
        impl Drop for ReleaseWriter {
            fn drop(&mut self) {
                self.0.release();
            }
        }
        let release_writer = ReleaseWriter(gate.clone());
        let entered = gate.entered();
        let call = {
            let bridge = bridge.clone();
            let target = target.clone();
            tokio::spawn(async move {
                let mut envelope = seq_probe_envelope("c01-index-drift");
                if stop {
                    envelope["type"] = serde_json::json!(STOP_TYPE);
                    envelope["payload"] =
                        serde_json::json!({"expectedForegroundExecutionId":"c01-exec"});
                }
                CommandPort::call_with_queue_expectation(
                    bridge.as_ref(),
                    &target,
                    AGENT_CHANNEL,
                    AGENT_SEND_COMMAND_METHOD,
                    vec![envelope],
                    Duration::from_secs(3),
                    &["c01-index-queue".to_owned()],
                    false,
                    WriteEligibility {
                        expected_foreground_execution_id: stop.then(|| "c01-exec".to_owned()),
                        requires_idle_input: !stop,
                        deadline: None,
                    },
                )
                .await
            })
        };
        wait_until(|| gate.entered() > entered).await;
        paused.store(false, Ordering::SeqCst);
        resume.notify_waiters();
        resume.notify_one();
        wait_until(|| pending.load(Ordering::SeqCst) == 0).await;
        assert_eq!(
            bridge.peek_view(SYNTHETIC_TASK_ID).unwrap().queue.items,
            queue_before,
            "控制器漂移不得改变队位"
        );
        let rows_after = bridge.task_rows();
        if case.starts_with("split-") {
            assert_eq!(rows_after, rows_before, "首片必须已应用且尚未重组索引");
        }
        drop(release_writer);
        let (submitted, result) = tokio::time::timeout(Duration::from_secs(5), call)
            .await
            .unwrap()
            .unwrap()
            .into_parts();
        if case == "removed" {
            assert_eq!(rows_after + 1, rows_before, "删除必须已应用");
        }
        if case == "duplicate" {
            assert_eq!(rows_after, rows_before + 1, "重复行必须已应用");
        }
        assert!(
            !submitted,
            "{case} stop={stop}: 索引漂移后最终守卫必须零写: {result:?}"
        );
        assert!(result.is_err());
        assert_eq!(
            ws.commands().len(),
            before,
            "{case} stop={stop}: 宿主不得收到命令"
        );
        assert_eq!(
            ws.conn_frames()
                .iter()
                .filter(|(_, _, method, _, _)| method.as_deref() == Some(AGENT_SEND_COMMAND_METHOD))
                .count(),
            before_wire,
            "被拒命令不得产生物理命令帧"
        );
        if let Some(split_case) = case.strip_prefix("split-") {
            ws.inject_data(serde_json::json!({"c01_split_controller":"second"}));
            wait_until(|| {
                let count = bridge.task_rows();
                pending.load(Ordering::SeqCst) == 0
                    && count
                        == if split_case == "removed" {
                            rows_before - 1
                        } else {
                            rows_before + 1
                        }
            })
            .await;
            ws.inject_data(serde_json::json!({"c01_controller":if split_case == "removed" { "restore-a" } else { "restore-b" }}));
        } else if case.starts_with("gap")
            || case == "unknown-kind"
            || case.starts_with("malformed-")
        {
            ws.c01_hold_snapshot.store(false, Ordering::SeqCst);
        } else {
            ws.inject_data(serde_json::json!({"c01_controller":if case == "removed" { "restore-a" } else { "restore-b" }}));
        }
        let recovered = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Ok(target) = bridge.bind(&synthetic_target()).await {
                    break target;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("索引恢复后应能重新绑定");
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|v| v.ready && v.queue.known && v.queue.items == queue_before)
                && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        let mut envelope = seq_probe_envelope("c01-index-recovered");
        if stop {
            envelope["type"] = serde_json::json!(STOP_TYPE);
            envelope["payload"] = serde_json::json!({"expectedForegroundExecutionId":"c01-exec"});
        }
        let (submitted, result) = CommandPort::call_with_queue_expectation(
            bridge.as_ref(),
            &recovered,
            AGENT_CHANNEL,
            AGENT_SEND_COMMAND_METHOD,
            vec![envelope],
            Duration::from_secs(3),
            &["c01-index-queue".to_owned()],
            false,
            WriteEligibility {
                expected_foreground_execution_id: stop.then(|| "c01-exec".to_owned()),
                requires_idle_input: !stop,
                deadline: None,
            },
        )
        .await
        .into_parts();
        assert!(
            submitted && result.is_ok(),
            "索引恢复后守卫命令应成功: {result:?}"
        );
        assert_eq!(ws.commands().len(), before + 1, "恢复后恰好写出一帧命令");
        pump.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_writer_split_removed_blocks_stop() {
        c01_writer_index_drift("split-removed", true).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_writer_split_removed_blocks_send() {
        c01_writer_index_drift("split-removed", false).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_writer_split_duplicate_blocks_stop() {
        c01_writer_index_drift("split-duplicate", true).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_writer_split_duplicate_blocks_send() {
        c01_writer_index_drift("split-duplicate", false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_writer_index_removed_blocks_stop() {
        c01_writer_index_drift("removed", true).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_writer_index_removed_blocks_send() {
        c01_writer_index_drift("removed", false).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_writer_index_duplicate_blocks_stop() {
        c01_writer_index_drift("duplicate", true).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_writer_index_duplicate_blocks_send() {
        c01_writer_index_drift("duplicate", false).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_writer_index_unknown_a_blocks_stop() {
        c01_writer_index_drift("gap", true).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_writer_index_unknown_a_blocks_send() {
        c01_writer_index_drift("gap", false).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_writer_index_unknown_b_blocks_stop() {
        c01_writer_index_drift("gap-b", true).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_writer_index_unknown_b_blocks_send() {
        c01_writer_index_drift("gap-b", false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_invalid_controller_unknown_kind_blocks_stop() {
        c01_writer_index_drift("unknown-kind", true).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_invalid_controller_unknown_kind_blocks_send() {
        c01_writer_index_drift("unknown-kind", false).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_invalid_controller_malformed_snapshot_blocks_stop() {
        c01_writer_index_drift("malformed-snapshot", true).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_invalid_controller_malformed_snapshot_blocks_send() {
        c01_writer_index_drift("malformed-snapshot", false).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_invalid_controller_malformed_delta_blocks_stop() {
        c01_writer_index_drift("malformed-delta", true).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_invalid_controller_malformed_delta_blocks_send() {
        c01_writer_index_drift("malformed-delta", false).await;
    }

    /// **C01**：写前**操作资格**的最终复核发生在 relay writer（不是 bridge actor
    /// 预检），且入站待应用窗口造成的拒绝不能被冒充成「资格漂移」。
    ///
    /// 时序：泵暂停 → 假宿主推「运行中 + 完整队列」两条快照（relay 已收、投影未
    /// 应用）→ 发起空闲资格守卫调用（actor 预检看到旧空闲投影 → 放行）→ writer
    /// 复核被闸门扣住 → 泵放行，投影更新为运行中（队列身份仍一致）→ 释放闸门：
    /// writer 复核必须因**操作资格**拒绝（`not_ready`），零宿主帧、不占号。
    /// 若拒绝发生在 actor 预检，闸门永远不会被进入；若资格判据没接到 writer，
    /// 该帧会真实写出并占号。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_writer_recheck_rejects_eligibility_drift_after_actor_precheck() {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端");
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("回环 WS 端口应可绑定");
        let ws = spawn_ws_handshake(listener);
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let inner = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        let gate = Arc::new(WriterGate::new());
        let relay = Arc::new(GatedRelay {
            inner: inner.clone(),
            gate: gate.clone(),
        });
        let paired = tokio::time::timeout(
            Duration::from_secs(10),
            inner.connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            }),
        )
        .await
        .expect("connect 未在时限内完成")
        .expect("真实回环 relay 应配对成功");
        assert_eq!(paired.state, ConnectionState::Paired, "桥要求已配对");

        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        // 与生产 Hub 同一配对：应用完成后递减待应用计数。泵可暂停，用来把
        // 「relay 已收到、投影尚未应用」的窗口延长到 writer 复核被扣住期间。
        let pending_inbound = inner.pending_inbound_counter().clone();
        let paused = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let resume = Arc::new(tokio::sync::Notify::new());
        let pump = {
            let bridge = bridge.clone();
            let pending = pending_inbound.clone();
            let paused = paused.clone();
            let resume = resume.clone();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        while paused.load(Ordering::SeqCst) {
                            resume.notified().await;
                        }
                        let _ = bridge.on_data(payload).await;
                        pending.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })
        };

        let target = bridge
            .bind(&TargetKey {
                session_id: SYNTHETIC_TASK_ID.to_owned(),
            })
            .await
            .expect("生产桥应绑定合成会话");
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready)
                && pending_inbound.load(Ordering::SeqCst) == 0
        })
        .await;

        // 宿主的官方队列身份（守卫调用与漂移后的快照共用同一身份）。
        let complete_queue = || {
            serde_json::json!({
                "items": [{
                    "queueItemId": "queue-c01-writer-drift",
                    "text": "queued",
                    "kind": "sendText",
                    "order": {"queuePosition": 0},
                    "dispatch": {"state": "queued"},
                }],
                "autoDrain": true,
            })
        };
        let queue_complete = || {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready && view.queue.known && view.queue.items.len() == 1)
        };
        ws.push_queue(Some(complete_queue()));
        wait_until(|| queue_complete() && pending_inbound.load(Ordering::SeqCst) == 0).await;

        // 基线普通帧：建立本桥序号水位（拒绝与下一帧必须同桥同代）。
        bridge
            .call(&target, AGENT_CHANNEL, "c01WriterDriftBefore", vec![])
            .await
            .expect("基线普通 RPC 应写出");
        wait_until(|| !ws.wire_seqs().is_empty()).await;
        let before = ws.wire_seqs();
        let session_bridge = before
            .iter()
            .map(|(id, seq, _)| (id.clone(), *seq))
            .max_by_key(|(_, seq)| *seq)
            .map(|(id, _)| id)
            .expect("至少一条会话桥已写出帧");
        let before_count = before
            .iter()
            .filter(|(id, _, _)| *id == session_bridge)
            .count();
        let before_len = before.len();
        let expected_ids = vec!["queue-c01-writer-drift".to_owned()];

        // ---- ① 先把「运行中 + 完整队列」两条快照送进 relay，泵暂停不应用 ----
        paused.store(true, Ordering::SeqCst);
        ws.begin_running("exec-A");
        ws.push_queue(Some(complete_queue()));
        wait_until(|| pending_inbound.load(Ordering::SeqCst) >= 2).await;
        // 投影仍是旧的空闲/完整队列：actor 预检会放行这次守卫调用。
        assert!(
            bridge.peek_view(SYNTHETIC_TASK_ID).is_some_and(|view| {
                view.ready
                    && view
                        .control
                        .as_ref()
                        .is_some_and(|control| control.active_works.is_empty())
            }),
            "泵暂停期间投影必须保持旧空闲态（否则本用例退化为 actor 预检拒绝）"
        );

        // ---- ② 闸门关闭：守卫调用必须停在 relay writer 复核 ----
        gate.close();
        let entered_before = gate.entered();
        let call_task = {
            let bridge = bridge.clone();
            let target = target.clone();
            let expected_ids = expected_ids.clone();
            tokio::spawn(async move {
                CommandPort::call_with_queue_expectation(
                    bridge.as_ref(),
                    &target,
                    AGENT_CHANNEL,
                    AGENT_SEND_COMMAND_METHOD,
                    vec![seq_probe_envelope("cmd-c01-writer-drift")],
                    Duration::from_millis(150),
                    &expected_ids,
                    false,
                    WriteEligibility {
                        expected_foreground_execution_id: None,
                        requires_idle_input: true,
                        deadline: None,
                    },
                )
                .await
            })
        };
        wait_until(|| gate.entered() > entered_before).await;
        assert!(
            !call_task.is_finished(),
            "writer 复核被扣住时调用必须挂起（不得由调用方超时先收口）"
        );
        assert_eq!(
            ws.wire_seqs().len(),
            before_len,
            "writer 复核放行前宿主账本必须零新帧"
        );

        // ---- ③ 泵放行：投影更新为运行中（队列身份不变），pending 归零 ----
        paused.store(false, Ordering::SeqCst);
        resume.notify_waiters();
        resume.notify_one();
        let running_visible = || {
            bridge.peek_view(SYNTHETIC_TASK_ID).is_some_and(|view| {
                view.ready
                    && view.control.as_ref().is_some_and(|control| {
                        control.active_works.iter().any(|work| {
                            work.kind == "primaryTurn"
                                && work.foreground_execution_id.as_deref() == Some("exec-A")
                        })
                    })
            })
        };
        wait_until(|| {
            running_visible() && queue_complete() && pending_inbound.load(Ordering::SeqCst) == 0
        })
        .await;

        // ---- ④ 释放闸门：writer 复核必须因操作资格拒绝（零写）----
        gate.release();
        let refused = tokio::time::timeout(Duration::from_secs(5), call_task)
            .await
            .expect("放行后调用必须在有界时间内收到 writer 事实")
            .expect("调用任务不得 panic");
        let (submitted, error) = refused.into_parts();
        assert!(
            !submitted,
            "writer 资格复核拒绝必须映射为 NotSubmitted，got submitted={submitted}, error={error:?}"
        );
        assert_eq!(
            error
                .as_ref()
                .expect_err("资格复核拒绝必须带冻结错误码")
                .code,
            codes::NOT_READY,
            "资格复核拒绝必须以 not_ready 收口"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            ws.wire_seqs().len(),
            before_len,
            "writer 资格复核拒绝后宿主账本必须零新帧"
        );
        assert!(
            ws.commands().iter().all(
                |cmd| cmd["envelope"]["commandId"] != serde_json::json!("cmd-c01-writer-drift")
            ),
            "被拒帧的应用载荷绝不能到达宿主账本"
        );

        // ---- ⑤ 下一帧必须同桥同代、紧接拒帧前水位（拒帧不占号）----
        bridge
            .call(&target, AGENT_CHANNEL, "c01WriterDriftAfter", vec![])
            .await
            .expect("拒绝后的普通 RPC 应真实写出");
        wait_until(|| ws.wire_seqs().len() > before_len).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(
            ws.wire_seqs().len(),
            before_len + 1,
            "拒绝后的下一帧只允许写出一帧"
        );
        let after: Vec<(u64, u64)> = ws
            .wire_seqs()
            .iter()
            .filter(|(id, _, _)| *id == session_bridge)
            .map(|(_, seq, message_seq)| (*seq, *message_seq))
            .collect();
        assert_eq!(after.len(), before_count + 1, "同桥帧数只允许增加下一帧");
        for (expected, (seq, message_seq)) in (1u64..).zip(after.iter().copied()) {
            assert_eq!(
                seq, expected,
                "writer 资格拒绝不得占号：同桥 seq 必须从 1 起连续，got {after:?}"
            );
            assert_eq!(message_seq, expected, "messageSeq 必须同步连续");
        }
        // 原目标仍在场时，第二个活动工作在 actor 初检后、writer 复核前出现。
        // 先让第二份快照到达 relay，暂停事件泵以保证初检仍看到唯一的 A。
        paused.store(true, Ordering::SeqCst);
        *ws.running.lock().expect("运行态锁") = Some("exec-A|exec-B".into());
        ws.push_queue(Some(complete_queue()));
        wait_until(|| pending_inbound.load(Ordering::SeqCst) > 0).await;
        assert!(bridge.peek_view(SYNTHETIC_TASK_ID).is_some_and(|view| {
            view.control
                .as_ref()
                .is_some_and(|control| control.active_works.len() == 1)
        }));
        let before_second = ws.wire_seqs().len();
        gate.close();
        let entered_before = gate.entered();
        let stop_task = {
            let bridge = bridge.clone();
            let target = target.clone();
            let expected_ids = expected_ids.clone();
            tokio::spawn(async move {
                CommandPort::call_with_queue_expectation(
                    bridge.as_ref(),
                    &target,
                    AGENT_CHANNEL,
                    AGENT_SEND_COMMAND_METHOD,
                    vec![seq_probe_envelope("cmd-c01-second-active")],
                    Duration::from_millis(150),
                    &expected_ids,
                    false,
                    WriteEligibility {
                        expected_foreground_execution_id: Some("exec-A".into()),
                        requires_idle_input: false,
                        deadline: None,
                    },
                )
                .await
            })
        };
        wait_until(|| gate.entered() > entered_before).await;
        paused.store(false, Ordering::SeqCst);
        resume.notify_waiters();
        resume.notify_one();
        wait_until(|| {
            bridge.peek_view(SYNTHETIC_TASK_ID).is_some_and(|view| {
                view.control
                    .as_ref()
                    .is_some_and(|control| control.active_works.len() == 2)
            }) && pending_inbound.load(Ordering::SeqCst) == 0
        })
        .await;
        gate.release();
        let (submitted, error) = tokio::time::timeout(Duration::from_secs(5), stop_task)
            .await
            .expect("writer 必须结算")
            .expect("任务不得 panic")
            .into_parts();
        assert!(!submitted, "第二活动工作必须写前拒绝：{error:?}");
        assert_eq!(error.expect_err("必须拒绝").code, codes::NOT_READY);
        assert_eq!(ws.wire_seqs().len(), before_second, "拒绝必须零帧");
        assert!(ws
            .commands()
            .iter()
            .all(|cmd| cmd["envelope"]["commandId"] != "cmd-c01-second-active"));
        bridge
            .call(&target, AGENT_CHANNEL, "c01AfterSecondActive", vec![])
            .await
            .expect("后续桥必须恢复");
        wait_until(|| ws.wire_seqs().len() == before_second + 1).await;
        let seqs: Vec<_> = ws
            .wire_seqs()
            .into_iter()
            .filter(|(id, _, _)| *id == session_bridge)
            .collect();
        for (expected, (_, seq, message_seq)) in (1u64..).zip(seqs) {
            assert_eq!((seq, message_seq), (expected, expected), "拒帧不得占序号");
        }
        pump.abort();
    }

    /// **C01**：真实 relay 命令队列满时，带守卫的写必须**确证零写**（`NotSubmitted`
    /// + 冻结码），不得写成「已写/未知」再占号。
    ///
    /// 夹具：连接 actor 的命令通道容量固定为 8。先用一个 writer 复核把 actor 扣在
    /// 闸门上，再直接向 `enqueue_guarded_data` 填满 8 个槽位；此时 bridge 的守卫
    /// 调用在 relay 入队处 `try_send` 失败（队列满）→ `NotSubmitted(offline)`。
    /// 释放后等填充命令结算，下一帧仍紧接拒帧前水位。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_guarded_enqueue_when_relay_command_queue_full_is_not_submitted() {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端");
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("回环 WS 端口应可绑定");
        let ws = spawn_ws_handshake(listener);
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let inner = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        let gate = Arc::new(WriterGate::new());
        let relay = Arc::new(GatedRelay {
            inner: inner.clone(),
            gate: gate.clone(),
        });
        let paired = tokio::time::timeout(
            Duration::from_secs(10),
            inner.connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            }),
        )
        .await
        .expect("connect 未在时限内完成")
        .expect("真实回环 relay 应配对成功");
        assert_eq!(paired.state, ConnectionState::Paired, "桥要求已配对");

        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pending_inbound = inner.pending_inbound_counter().clone();
        let pump = {
            let bridge = bridge.clone();
            let pending = pending_inbound.clone();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        pending.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })
        };

        let target = bridge
            .bind(&TargetKey {
                session_id: SYNTHETIC_TASK_ID.to_owned(),
            })
            .await
            .expect("生产桥应绑定合成会话");
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready)
                && pending_inbound.load(Ordering::SeqCst) == 0
        })
        .await;

        let complete_queue = serde_json::json!({
            "items": [{
                "queueItemId": "queue-c01-full",
                "text": "queued",
                "kind": "sendText",
                "order": {"queuePosition": 0},
                "dispatch": {"state": "queued"},
            }],
            "autoDrain": true,
        });
        ws.push_queue(Some(complete_queue));
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready && view.queue.known && view.queue.items.len() == 1)
                && pending_inbound.load(Ordering::SeqCst) == 0
        })
        .await;

        // 基线普通帧：建立本桥序号水位。
        bridge
            .call(&target, AGENT_CHANNEL, "c01QueueFullBefore", vec![])
            .await
            .expect("基线普通 RPC 应写出");
        wait_until(|| !ws.wire_seqs().is_empty()).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        wait_until(|| pending_inbound.load(Ordering::SeqCst) == 0).await;
        let before_len = ws.wire_seqs().len();
        let expected_ids = vec!["queue-c01-full".to_owned()];

        // ---- ① 用一条会阻塞的 writer 复核把连接 actor 扣住 ----
        gate.close();
        let entered_before = gate.entered();
        let hold_recheck = {
            // 必须走 GatedRelay 的 `has_unapplied_inbound`（生产 writer 复核同一入口），
            // 它才会在闸门处把连接 actor 扣住。
            let relay = relay.clone();
            std::sync::Arc::new(move || {
                if RelaySink::has_unapplied_inbound(relay.as_ref()) {
                    return Some("inbound_not_applied");
                }
                Some("hold_actor")
            })
        };
        let _hold_rx = RelaySink::enqueue_guarded_data(
            relay.as_ref(),
            None,
            serde_json::json!({"probe": "queue-full-hold"}),
            hold_recheck,
        )
        .expect("扣住 actor 的第一笔必须成功入队");
        wait_until(|| gate.entered() > entered_before).await;

        // ---- ② 填满连接 actor 的命令通道（容量 8；被扣住的那笔已出队） ----
        let mut fill_receivers = Vec::new();
        for index in 0..8 {
            let rx = RelaySink::enqueue_guarded_data(
                relay.as_ref(),
                None,
                serde_json::json!({"probe": format!("queue-full-fill-{index}")}),
                // 填充项只占队列容量；释放后写前拒绝，避免额外回显污染入站计数。
                std::sync::Arc::new(|| Some("queue-fill")),
            )
            .expect("命令通道在 8 个槽位内必须接受填充命令");
            fill_receivers.push(rx);
        }

        // ---- ③ bridge 守卫调用：relay 入队满 → NotSubmitted，不写帧 ----
        let rejected = CommandPort::call_with_queue_expectation(
            bridge.as_ref(),
            &target,
            AGENT_CHANNEL,
            AGENT_SEND_COMMAND_METHOD,
            vec![seq_probe_envelope("cmd-c01-queue-full")],
            Duration::from_millis(150),
            &expected_ids,
            false,
            WriteEligibility::default(),
        )
        .await;
        let (submitted, error) = rejected.into_parts();
        assert!(
            !submitted,
            "relay 命令队列满必须在写出前确证零写，got submitted={submitted}, error={error:?}"
        );
        assert!(
            error
                .as_ref()
                .expect_err("队列满拒绝必须带冻结码")
                .is(codes::OFFLINE),
            "relay 命令队列满按冻结码 offline 收口，got {error:?}"
        );
        assert_eq!(
            ws.wire_seqs().len(),
            before_len,
            "入队失败的守卫帧不得到达宿主"
        );
        assert!(
            ws.commands()
                .iter()
                .all(|cmd| cmd["envelope"]["commandId"] != serde_json::json!("cmd-c01-queue-full")),
            "队列满被拒帧的应用载荷绝不能到达宿主账本"
        );

        // ---- ④ 释放闸门：填充命令结算，下一帧同桥连续 ----
        gate.release();
        for receiver in fill_receivers {
            let _ = tokio::time::timeout(Duration::from_secs(5), receiver).await;
        }
        wait_until(|| pending_inbound.load(Ordering::SeqCst) == 0).await;
        bridge
            .call(&target, AGENT_CHANNEL, "c01QueueFullAfter", vec![])
            .await
            .expect("队列恢复后普通 RPC 应写出");
        wait_until(|| ws.wire_seqs().len() > before_len).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            ws.wire_seqs().len(),
            before_len + 1,
            "队列满拒帧不占号：下一帧只允许写出一帧"
        );
        let mut per_bridge: HashMap<String, Vec<(u64, u64)>> = HashMap::new();
        for (bridge_id, seq, message_seq) in ws.wire_seqs() {
            per_bridge
                .entry(bridge_id)
                .or_default()
                .push((seq, message_seq));
        }
        for (bridge_id, values) in &per_bridge {
            for (expected, (seq, message_seq)) in (1u64..).zip(values.iter().copied()) {
                assert_eq!(
                    seq, expected,
                    "桥 {bridge_id} 的 seq 必须从 1 起连续（队列满拒帧不占号），got {values:?}"
                );
                assert_eq!(
                    message_seq, expected,
                    "桥 {bridge_id} 的 messageSeq 必须同步连续，got {values:?}"
                );
            }
        }
        pump.abort();
    }

    /// C01 / R04：普通写帧的调用同样**等待 actor 的真实 writer 事实**：闸门
    /// 扣住 writer 回执时调用必须保持未完成（不再由调用方超时先收口）；放行后
    /// 调用返回 `Ok`（帧已写出、假宿主 ACK 已在），该帧恰好写出一帧，
    /// 同桥同代的下一帧 `seq`/`messageSeq` 紧接其后。
    ///
    /// 与守卫路径的区别：普通帧无队列复核闸门，writer 事实只有「已写/未知」，
    /// 调用拿到事实后只把剩余预算用于等 ACK；不产生缺口也不回收已占号。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_ordinary_write_waits_writer_fact_and_keeps_next_seq() {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端");
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("回环 WS 端口应可绑定");
        let ws = spawn_ws_handshake(listener);
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let inner = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        // 普通路径闸门：延迟 send_sequenced_data 的结果回执，使调用挂起
        // 等待 writer 事实（socket 写已发生，回执被扣住）。
        let gate = Arc::new(WriterGate::new());
        let relay = Arc::new(DelayedResultRelay {
            inner: inner.clone(),
            gate: gate.clone(),
        });
        tokio::time::timeout(
            Duration::from_secs(10),
            inner.connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            }),
        )
        .await
        .expect("connect 未在时限内完成")
        .expect("真实回环 relay 应配对成功");

        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pump = {
            let bridge = bridge.clone();
            let pending = relay.test_inbound_counter();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        pending.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })
        };
        let target = bridge
            .bind(&TargetKey {
                session_id: SYNTHETIC_TASK_ID.to_owned(),
            })
            .await
            .expect("生产桥应绑定合成会话");
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready)
        })
        .await;

        // 基线写：建立本桥序号水位。
        bridge
            .call(&target, AGENT_CHANNEL, "c01OrdGatedBefore", vec![])
            .await
            .expect("基线普通 RPC 应写出");
        let before = ws.wire_seqs();
        let session_bridge = before
            .iter()
            .find(|(_, seq, _)| *seq == before.iter().map(|(_, s, _)| *s).max().unwrap_or(0))
            .map(|(id, _, _)| id.clone())
            .expect("至少一条会话桥已写出帧");
        let before_count = before
            .iter()
            .filter(|(id, _, _)| *id == session_bridge)
            .count();

        // ---- 闸门关闭：调用挂起等待 writer 事实（不是调用方超时）----
        gate.close();
        let raced_task = {
            let bridge = bridge.clone();
            let target = target.clone();
            tokio::spawn(async move {
                bridge
                    .call_with_timeout(
                        &target,
                        AGENT_CHANNEL,
                        "c01OrdGatedRace",
                        vec![],
                        Duration::from_millis(150),
                    )
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(
            !raced_task.is_finished(),
            "闸门关闭时调用必须挂起等待 writer 事实，不得由调用方超时先收口"
        );
        // writer 的 socket 写已发生（只是结果回执被闸门扣住）：恰好一帧。
        wait_until(|| {
            ws.wire_seqs()
                .iter()
                .filter(|(id, _, _)| *id == session_bridge)
                .count()
                == before_count + 1
        })
        .await;

        // ---- 释放闸门：writer 事实到达（已写），调用返回 Ok ----
        gate.release();
        let raced = tokio::time::timeout(Duration::from_secs(5), raced_task)
            .await
            .expect("放行后调用必须在有界时间内收到 writer 事实")
            .expect("调用任务不得 panic");
        assert!(
            raced.is_ok(),
            "writer 已写出且假宿主 ACK 已在，调用必须成功，got {raced:?}"
        );
        assert_eq!(
            ws.wire_seqs()
                .iter()
                .filter(|(id, _, _)| *id == session_bridge)
                .count(),
            before_count + 1,
            "同一帧不得因 writer 事实迟到被重写"
        );

        // ---- 下一帧必须同桥同代、序号连续 ----
        let _ = bridge
            .call(&target, AGENT_CHANNEL, "c01OrdGatedAfter", vec![])
            .await;
        wait_until(|| {
            ws.wire_seqs()
                .iter()
                .filter(|(id, _, _)| *id == session_bridge)
                .count()
                > before_count + 1
        })
        .await;
        let after: Vec<(u64, u64)> = ws
            .wire_seqs()
            .iter()
            .filter(|(id, _, _)| *id == session_bridge)
            .map(|(_, seq, message_seq)| (*seq, *message_seq))
            .collect();
        for (expected, (seq, message_seq)) in (1u64..).zip(after.iter().copied()) {
            assert_eq!(seq, expected, "writer 事实迟到后序号须连续，got {after:?}");
            assert_eq!(message_seq, expected, "messageSeq 必须同步连续");
        }
        pump.abort();
    }

    // =======================================================================
    // C-2 · 生产 writer 首次接纳边界（受控传输缝挂在真实 WsSink 之前）
    // =======================================================================

    /// 生产同源夹具：真实回环 relay + 生产 `BridgeManager` + 可暂停的生产事件泵。
    ///
    /// 唯一注入物是 [`WriteControl`]（生产恒 `None`）：它只决定 writer 何时
    /// 询真实 sink 的 `poll_ready`，不替换 sink、不替换任何判据。
    ///
    /// 泵可暂停：连接 actor 在等传输闸门时不再读入站帧，因此「等传输期间宿主
    /// 推进」必须先把入站帧读进事件泵（`pending_inbound > 0`），再在闸门内由
    /// 泵应用到投影——这与生产「relay 已收、投影尚未应用」的窗口同形。
    async fn c2_acceptance_chain() -> (
        FakeWsHandshake,
        Arc<RelayClient>,
        Arc<BridgeManager>,
        Arc<WriteControl>,
        Arc<std::sync::atomic::AtomicBool>,
        Arc<tokio::sync::Notify>,
        tokio::task::JoinHandle<()>,
    ) {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端");
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("回环 WS 端口应可绑定");
        let ws = spawn_ws_handshake(listener);
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let relay = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        // 装配/绑定期间的建立帧必须照常写出：闸门初始放行，测试在目标动作前
        // 才 `close()` 冻结它。
        let control = Arc::new(WriteControl::open());
        relay.set_write_control(Some(control.clone()));
        let paired = tokio::time::timeout(
            Duration::from_secs(10),
            relay.connect(DeviceRoute {
                sid: "synthetic-sid".into(),
                mid: Some("synthetic-mid".into()),
                label: None,
            }),
        )
        .await
        .expect("connect 未在时限内完成")
        .expect("真实回环 relay 应配对成功");
        assert_eq!(paired.state, ConnectionState::Paired, "桥要求已配对");

        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pending_inbound = relay.pending_inbound_counter().clone();
        let paused = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let resume = Arc::new(tokio::sync::Notify::new());
        let pump = {
            let bridge = bridge.clone();
            let paused = paused.clone();
            let resume = resume.clone();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        while paused.load(Ordering::SeqCst) {
                            resume.notified().await;
                        }
                        let _ = bridge.on_data(payload).await;
                        pending_inbound.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })
        };
        (ws, relay, bridge, control, paused, resume, pump)
    }

    /// 宿主账本里到达写命令的帧数（按解出的 channel 方法名）。
    fn c2_send_frames(ws: &FakeWsHandshake) -> usize {
        ws.conn_frames()
            .iter()
            .filter(|(_, _, method, _, _)| method.as_deref() == Some(AGENT_SEND_COMMAND_METHOD))
            .count()
    }

    /// 绑定合成会话并等到投影 ready、无待应用入站。
    async fn c2_bind_ready(bridge: &BridgeManager, relay: &RelayClient) -> BoundTarget {
        let pending = relay.pending_inbound_counter().clone();
        let target = bridge
            .bind(&TargetKey {
                session_id: SYNTHETIC_TASK_ID.to_owned(),
            })
            .await
            .expect("生产桥应绑定合成会话");
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready)
                && pending.load(Ordering::SeqCst) == 0
        })
        .await;
        target
    }

    /// **C-2（Stop / 首次接纳）**：生产 writer 冻结在 `poll_ready` 时——
    /// 健康路径放行后恰写一帧；等传输期间回合结束（资格在接纳点失效）则零帧。
    ///
    /// 时序（泵暂停，使 actor 初检仍看到「运行中」）：
    /// 回合终态帧先被 relay 读入事件泵 → writer 冻结 → 泵应用终态、投影转空闲 →
    /// 放行 → writer 复核在 `start_send` 之前拒绝，宿主零帧。
    /// 若资格复核仍在入队时执行（旧位置），第二帧会在回合结束后被写出 → 断言红。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c2_stop_gated_write_healthy_once_then_turn_end_refuses_before_acceptance() {
        let (ws, relay, bridge, control, paused, resume, pump) = c2_acceptance_chain().await;
        let pending = relay.pending_inbound_counter().clone();
        let target = c2_bind_ready(&bridge, &relay).await;

        // 投影里是否有指定执行 id 的唯一前台回合。
        let running = |execution: &str| {
            bridge.peek_view(SYNTHETIC_TASK_ID).is_some_and(|view| {
                view.ready
                    && view.control.as_ref().is_some_and(|control| {
                        control.active_works.iter().any(|work| {
                            work.kind == "primaryTurn"
                                && work.foreground_execution_id.as_deref() == Some(execution)
                        })
                    })
            })
        };

        // 宿主进入运行态：唯一 primaryTurn = exec-A，stop 资格成立。
        ws.begin_running("exec-A");
        wait_until(|| running("exec-A") && pending.load(Ordering::SeqCst) == 0).await;

        let no_queue: Vec<String> = Vec::new();
        // 真实 Stop 动作帧（不是 sendText 探针）：host 侧按 STOP_TYPE 记账。
        let stop = |command_id: &'static str, execution: &'static str| {
            let bridge = bridge.clone();
            let target = target.clone();
            let no_queue = no_queue.clone();
            async move {
                CommandPort::call_with_queue_expectation(
                    bridge.as_ref(),
                    &target,
                    AGENT_CHANNEL,
                    AGENT_SEND_COMMAND_METHOD,
                    vec![serde_json::json!({
                        "commandId": command_id,
                        "clientId": PROTOCOL_CLIENT_ID,
                        "sessionId": SYNTHETIC_TASK_ID,
                        "type": STOP_TYPE,
                        "payload": {"expectedForegroundExecutionId": execution},
                        "issuedAt": 0,
                    })],
                    Duration::from_secs(5),
                    &no_queue,
                    false,
                    WriteEligibility {
                        expected_foreground_execution_id: Some(execution.to_owned()),
                        requires_idle_input: false,
                        deadline: None,
                    },
                )
                .await
            }
        };

        // ---- ① 健康路径（exec-A）：放行后恰写出一帧，回执 Ok ----
        let send_frames_before = c2_send_frames(&ws);
        control.close();
        let healthy = tokio::spawn(stop("cmd-c2-stop-healthy", "exec-A"));
        wait_until(|| control.blocked() >= 1).await;
        assert_eq!(
            c2_send_frames(&ws),
            send_frames_before,
            "放行前不得有动作帧到达宿主"
        );
        control.release();
        let (submitted, result) = tokio::time::timeout(Duration::from_secs(10), healthy)
            .await
            .expect("健康 stop 不得挂死")
            .expect("调用任务不得 panic")
            .into_parts();
        assert!(
            submitted && result.is_ok(),
            "健康 stop 应通过接纳点并真实写出，got submitted={submitted}, result={result:?}"
        );
        wait_until(|| c2_send_frames(&ws) == send_frames_before + 1).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(
            c2_send_frames(&ws),
            send_frames_before + 1,
            "健康路径只允许一帧（不得重投）"
        );
        assert!(
            ws.commands()
                .iter()
                .any(|cmd| cmd["envelope"]["commandId"] == serde_json::json!("cmd-c2-stop-healthy")),
            "健康 stop 的应用载荷必须真实到达宿主"
        );
        // 假宿主对 stop 的真实语义会清掉前台执行：等投影确认空闲、无待应用入站。
        wait_until(|| !running("exec-A") && pending.load(Ordering::SeqCst) == 0).await;

        // ---- ② 新回合 exec-B：等传输期间回合结束，资格在首次接纳点失效 → 零帧 ----
        ws.begin_running("exec-B");
        wait_until(|| running("exec-B") && pending.load(Ordering::SeqCst) == 0).await;
        // 先把终态帧读进事件泵（投影尚未应用），再冻结 writer。
        paused.store(true, Ordering::SeqCst);
        ws.turn_completed("synthetic-input-c2", "completedInterrupted");
        wait_until(|| pending.load(Ordering::SeqCst) > 0).await;
        assert!(
            running("exec-B"),
            "泵暂停期间投影必须仍是运行中（否则本用例退化为 actor 初检拒绝）"
        );

        control.close();
        let blocked_before = control.blocked();
        let refused = tokio::spawn(stop("cmd-c2-stop-after-end", "exec-B"));
        wait_until(|| control.blocked() > blocked_before).await;

        // 泵放行：投影转空闲（回合已结束），writer 仍停在首次接纳前。
        paused.store(false, Ordering::SeqCst);
        resume.notify_waiters();
        resume.notify_one();
        wait_until(|| !running("exec-B") && pending.load(Ordering::SeqCst) == 0).await;
        control.release();

        let (submitted, error) = tokio::time::timeout(Duration::from_secs(10), refused)
            .await
            .expect("拒绝的 stop 不得挂死")
            .expect("调用任务不得 panic")
            .into_parts();
        assert!(
            !submitted,
            "回合结束后 stop 必须在接纳前确证零写，got submitted={submitted}, error={error:?}"
        );
        assert_eq!(
            error.as_ref().expect_err("资格失效必须带冻结错误码").code,
            codes::NOT_READY,
            "接纳点资格复核拒绝以 not_ready 收口"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            c2_send_frames(&ws),
            send_frames_before + 1,
            "被拒 stop 不得写出任何帧（放行后不得补写）"
        );
        assert!(
            ws.commands()
                .iter()
                .all(|cmd| cmd["envelope"]["commandId"]
                    != serde_json::json!("cmd-c2-stop-after-end")),
            "被拒 stop 的应用载荷绝不能到达宿主账本"
        );
        pump.abort();
    }

    /// **C-2（桥失效 / 首次接纳）**：桥在 writer 等传输期间失效（同代
    /// `invalidate`），放行后动作必须零接纳。
    ///
    /// 只统计**写命令方法帧**：`invalidate` 自身的退订帧是读面生命周期帧，
    /// 不属于被冻结的那个动作，不得把两类帧混算。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c2_bridge_invalidate_while_waiting_for_transport_writes_nothing() {
        let (ws, relay, bridge, control, _paused, _resume, pump) = c2_acceptance_chain().await;
        let pending = relay.pending_inbound_counter().clone();
        let target = c2_bind_ready(&bridge, &relay).await;

        // 运行态：stop 资格成立；随后在 writer 等传输期间整桥失效。
        ws.begin_running("exec-A");
        wait_until(|| {
            bridge.peek_view(SYNTHETIC_TASK_ID).is_some_and(|view| {
                view.ready
                    && view.control.as_ref().is_some_and(|control| {
                        control.active_works.iter().any(|work| {
                            work.kind == "primaryTurn"
                                && work.foreground_execution_id.as_deref() == Some("exec-A")
                        })
                    })
            }) && pending.load(Ordering::SeqCst) == 0
        })
        .await;

        let no_queue: Vec<String> = Vec::new();
        let send_frames_before = c2_send_frames(&ws);
        control.close();
        let refused = tokio::spawn({
            let bridge = bridge.clone();
            let target = target.clone();
            async move {
                CommandPort::call_with_queue_expectation(
                    bridge.as_ref(),
                    &target,
                    AGENT_CHANNEL,
                    AGENT_SEND_COMMAND_METHOD,
                    vec![serde_json::json!({
                        "commandId": "cmd-c2-invalidate",
                        "clientId": PROTOCOL_CLIENT_ID,
                        "sessionId": SYNTHETIC_TASK_ID,
                        "type": STOP_TYPE,
                        "payload": {"expectedForegroundExecutionId": "exec-A"},
                        "issuedAt": 0,
                    })],
                    Duration::from_secs(5),
                    &no_queue,
                    false,
                    WriteEligibility {
                        expected_foreground_execution_id: Some("exec-A".into()),
                        requires_idle_input: false,
                        deadline: None,
                    },
                )
                .await
            }
        });
        wait_until(|| control.blocked() >= 1).await;
        assert_eq!(
            c2_send_frames(&ws),
            send_frames_before,
            "writer 等传输期间不得有动作帧到达宿主"
        );

        // 同代 invalidate：所属桥的完整视图作废；writer 放行后必须拒绝。
        bridge.invalidate(target.bridge_generation()).await;
        control.release();

        let (submitted, error) = tokio::time::timeout(Duration::from_secs(10), refused)
            .await
            .expect("被拒调用不得挂死")
            .expect("调用任务不得 panic")
            .into_parts();
        assert!(
            !submitted,
            "桥失效后的动作必须在接纳前确证零写，got submitted={submitted}, error={error:?}"
        );
        assert_eq!(
            error.as_ref().expect_err("桥失效必须带冻结错误码").code,
            codes::NOT_READY,
            "桥失效在接纳点以 not_ready 收口"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            c2_send_frames(&ws),
            send_frames_before,
            "桥失效后动作帧必须零接纳（退订等读面帧不计入）"
        );
        assert!(
            ws.commands()
                .iter()
                .all(|cmd| cmd["envelope"]["commandId"] != serde_json::json!("cmd-c2-invalidate")),
            "桥失效后动作载荷绝不能到达宿主账本"
        );
        pump.abort();
    }

    // -----------------------------------------------------------------------
    // C-2 · 真实 Stop 入口 + 生产 writer 首次接纳（全生产链）
    // -----------------------------------------------------------------------

    fn c2_stop_action(generation: u64, execution: &str) -> ControlAction {
        ControlAction::Stop {
            session_id: SYNTHETIC_TASK_ID.to_owned(),
            generation,
            expected_foreground_execution_id: execution.to_owned(),
        }
    }

    fn c2_ctx(action_id: &str) -> ActionContext {
        ActionContext {
            action_id: action_id.to_owned(),
            device_id: "c2-device".to_owned(),
            device_name: "C2".to_owned(),
        }
    }

    /// 宿主写命令账本里按信封 `type` 计数的帧数（真实动作类型，不是方法名猜测）。
    fn c2_action_frames(ws: &FakeWsHandshake, envelope_type: &str) -> usize {
        ws.commands()
            .iter()
            .filter(|cmd| cmd["envelope"]["type"].as_str() == Some(envelope_type))
            .count()
    }

    fn c2_ledger_state(chain: &Chain, action_id: &str) -> Option<String> {
        chain.store.with(|c| {
            c.query_row(
                "SELECT state FROM zcode_actions WHERE action_id = ?1",
                [action_id],
                |row| row.get(0),
            )
            .ok()
        })
    }

    /// 等投影里的 control 到达「运行中（指定执行 id）」或「已确认空闲」。
    async fn c2_wait_control(chain: &Chain, execution: Option<&str>) {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if chain
                    .hub
                    .session(&synthetic_target())
                    .await
                    .is_ok_and(|view| match execution {
                        Some(execution) => view.control.as_ref().is_some_and(|control| {
                            control.active_works.iter().any(|work| {
                                work.kind == "primaryTurn"
                                    && work.foreground_execution_id.as_deref() == Some(execution)
                            })
                        }),
                        None => view
                            .control
                            .as_ref()
                            .is_some_and(|control| control.active_works.is_empty()),
                    })
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("control 状态未在时限内到达");
    }

    /// **C-2（Blocker 1/2）**：真实手动 Stop 入口（`/zcode/actions` → CommandSender）
    /// 在首次接纳提交的最后复核通过后收到失效请求（invalidate 第一步：原子代次
    /// 先行、真实调用阻塞在桥锁上）→ 零接纳、零帧、账本确定失败。
    ///
    /// 这是「最后复核通过后、start_send 前 invalidate」的定点形态：桥锁在本线程
    /// 存活，失效请求无法改状态，但原子代次先行；提交的最后一道复核必须看见它。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c2_manual_stop_invalidation_at_acceptance_writes_nothing() {
        let mut policy = send_policy();
        policy.interrupt = CapabilityFlag {
            enabled: true,
            reason_code: None,
        };
        let chain = full_chain(policy).await;
        chain.ws.begin_running("exec-A");
        c2_wait_control(&chain, Some("exec-A")).await;
        let generation = chain.hub.connection().generation;

        // 首次接纳提交钩子：第一次资格复核通过后、start_send 前冻住 writer。
        let gate = Arc::new(WriterGate::new());
        gate.close();
        chain.bridge_manager.set_write_qualification_hook(Some({
            let gate = gate.clone();
            Arc::new(move || gate.wait_until_released())
        }));
        let stopped = tokio::spawn({
            let hub = chain.hub.clone();
            async move {
                hub.execute(
                    c2_ctx("c2-stop-invalidate"),
                    c2_stop_action(generation, "exec-A"),
                )
                .await
            }
        });
        wait_until(|| gate.entered() > 0).await;

        // 窗口内失效请求先行（真实 invalidate 会阻塞在本线程持有的桥锁上）。
        chain.bridge_manager.request_invalidation_for_test();
        gate.release();

        let receipt = tokio::time::timeout(Duration::from_secs(10), stopped)
            .await
            .expect("stop 不得挂死")
            .expect("调用任务不得 panic")
            .expect("动作回执仍需返回");
        assert_eq!(
            receipt.state,
            ActionState::SendFailed,
            "资格在首次接纳点失效必须确证零写（不得 accepted/unknown）"
        );
        assert_eq!(receipt.reason_code.as_deref(), Some(codes::NOT_READY));
        assert_eq!(
            c2_action_frames(&chain.ws, STOP_TYPE),
            0,
            "失效请求在场时 Stop 不得写出任何帧"
        );
        assert!(
            chain
                .ws
                .commands()
                .iter()
                .all(|cmd| cmd["envelope"]["commandId"].as_str() != Some("c2-stop-invalidate")),
            "被拒 Stop 的应用载荷绝不能到达宿主账本"
        );
        assert_eq!(
            c2_ledger_state(&chain, "c2-stop-invalidate").as_deref(),
            Some("send_failed"),
            "确证零写必须落成确定失败（不是 unknown）"
        );

        // 真实 invalidate 仍可完成（writer 已释放桥锁），不与应用打架。
        chain.bridge_manager.invalidate(generation).await;
    }

    /// **C-2（Blocker 2）**：回合已结束后的手动 Stop（真实入口）零帧。
    ///
    /// 命令层在写前 fresh control 复核就会拒绝（`stale_pending`），端到端断言
    /// 「回合结束仍能写出 Stop 帧」的缺陷不再存在。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c2_manual_stop_after_turn_end_writes_no_stop_frame() {
        let mut policy = send_policy();
        policy.interrupt = CapabilityFlag {
            enabled: true,
            reason_code: None,
        };
        let chain = full_chain(policy).await;
        chain.ws.begin_running("exec-A");
        c2_wait_control(&chain, Some("exec-A")).await;
        let generation = chain.hub.connection().generation;

        chain
            .ws
            .turn_completed("c2-input-A", "completedInterrupted");
        c2_wait_control(&chain, None).await;

        let error = chain
            .hub
            .execute(
                c2_ctx("c2-stop-after-end"),
                c2_stop_action(generation, "exec-A"),
            )
            .await
            .expect_err("回合结束后 Stop 必须被拒（零帧）");
        assert!(
            error.is(codes::STALE_PENDING) || error.is(codes::STOP_TARGET_CHANGED),
            "期望 stale_pending/stop_target_changed，实际 {error:?}"
        );
        assert_eq!(
            c2_action_frames(&chain.ws, STOP_TYPE),
            0,
            "回合结束后的 Stop 不得写出任何帧"
        );
        assert_eq!(
            c2_ledger_state(&chain, "c2-stop-after-end"),
            None,
            "写前拒绝不得占用动作账本"
        );
    }

    /// **C-2（Blocker 2）**：健康手动 Stop 恰写一帧（携带目标执行 id），
    /// 其后宿主进入新回合（资格失效）→ 后续守卫 Send 零帧。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c2_manual_stop_writes_once_then_send_without_eligibility_writes_nothing() {
        let mut policy = send_policy();
        policy.interrupt = CapabilityFlag {
            enabled: true,
            reason_code: None,
        };
        let chain = full_chain(policy).await;
        chain.ws.begin_running("exec-A");
        c2_wait_control(&chain, Some("exec-A")).await;
        let generation = chain.hub.connection().generation;

        let stopped = tokio::spawn({
            let hub = chain.hub.clone();
            async move {
                hub.execute(
                    c2_ctx("c2-stop-healthy"),
                    c2_stop_action(generation, "exec-A"),
                )
                .await
            }
        });
        wait_until(|| c2_action_frames(&chain.ws, STOP_TYPE) == 1).await;
        // 宿主宣告回合自然结束：停止确认（终态）在窗内成立。
        chain
            .ws
            .turn_completed("c2-input-A", "completedInterrupted");
        let receipt = tokio::time::timeout(Duration::from_secs(10), stopped)
            .await
            .expect("stop 不得挂死")
            .expect("调用任务不得 panic")
            .expect("健康 stop 必须返回回执");
        assert!(
            matches!(
                receipt.state,
                ActionState::Accepted | ActionState::Confirmed
            ),
            "健康 stop 必须被受理/确认，实际 {:?}",
            receipt.state
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            c2_action_frames(&chain.ws, STOP_TYPE),
            1,
            "健康 stop 只允许写出恰好一帧"
        );
        let stop_envelopes = chain
            .ws
            .commands()
            .into_iter()
            .filter(|cmd| cmd["envelope"]["type"].as_str() == Some(STOP_TYPE))
            .collect::<Vec<_>>();
        assert_eq!(
            stop_envelopes[0]["envelope"]["payload"]["expectedForegroundExecutionId"].as_str(),
            Some("exec-A"),
            "Stop 的回合资格必须来自写前 fresh control"
        );

        // 宿主进入新回合：旧回合资格失效；后续守卫 Send（队列服务同款入口，
        // 要求已确认空闲）必须零帧。
        chain.ws.begin_running("exec-B");
        c2_wait_control(&chain, Some("exec-B")).await;
        let target = chain
            .bridge_manager
            .bind(&synthetic_target())
            .await
            .expect("健康索引应可绑定");
        let send_before = c2_action_frames(&chain.ws, SEND_TEXT_TYPE);
        let call = chain
            .bridge_manager
            .call_with_queue_expectation(
                &target,
                AGENT_CHANNEL,
                AGENT_SEND_COMMAND_METHOD,
                vec![serde_json::json!({
                    "commandId": "c2-send-after-stop",
                    "clientId": PROTOCOL_CLIENT_ID,
                    "sessionId": SYNTHETIC_TASK_ID,
                    "type": SEND_TEXT_TYPE,
                    "payload": {"text": "should-not-write"},
                    "issuedAt": 0,
                })],
                Duration::from_secs(5),
                &[],
                false,
                WriteEligibility {
                    expected_foreground_execution_id: None,
                    requires_idle_input: true,
                    deadline: None,
                },
            )
            .await;
        assert!(
            matches!(call, super::super::types::QueueGuardedCall::NotSubmitted(_)),
            "忙态/资格失效的 Send 必须在写前确证零写"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            c2_action_frames(&chain.ws, SEND_TEXT_TYPE),
            send_before,
            "失去资格的后续 Send 不得写出任何帧"
        );
    }

    // =======================================================================
    // C01 · 合法重连时旧 bridge 排队退订不得落入新连接
    // =======================================================================

    /// 测试专用 relay 端口包装：在 `send_sequenced_data` 的**写 socket 之前**
    /// 加一道可释放的**异步**闸门（真实 [`RelayClient`] 负责其余全部判据）。
    /// 用于把旧 bridge 的退订帧确定性地扣在「已进入 bridge actor、尚未写出」
    /// 的窗口：本用例的真实顺序是**先完成合法重连**，随后旧 bridge 的
    /// `invalidate` 才排出退订帧并撞上这道闸门。
    struct PreWriteGateRelay {
        inner: Arc<RelayClient>,
        gate: Arc<AsyncWriteGate>,
        /// 只在武装时拦截第一条 `send_sequenced_data`（旧 bridge 的退订帧）。
        armed: Arc<std::sync::atomic::AtomicBool>,
        /// 被闸门拦下的那条帧解出的方法名（证明确实拦的是退订帧，非空断言）。
        gated_method: Arc<Mutex<Option<String>>>,
        /// 拦截信号（`add_permits(1)`）：测试 await 它即确定「旧帧已到闸门
        /// 并被扣住」，不用 sleep 推断时序。
        intercepted: Arc<tokio::sync::Semaphore>,
    }

    /// 可取消的异步二态闸门：`close()` 后 `wait().await` 让**任务**挂起，
    /// 不阻塞任何 runtime 线程；`open()` 放行。用 `watch` 通道而非 Condvar，
    /// 因此测试在任何时刻 panic 都不会留下一个永久卡死的 OS 线程。
    struct AsyncWriteGate {
        state: tokio::sync::watch::Sender<bool>,
    }

    impl AsyncWriteGate {
        fn new() -> Self {
            // 初值 true = 打开：测试先完成绑定/重连，需要时再 close。
            Self {
                state: tokio::sync::watch::channel(true).0,
            }
        }

        /// 等待闸门打开（异步挂起；发送端释放时保守放行，绝不永久挂起）。
        async fn wait(&self) {
            let mut rx = self.state.subscribe();
            loop {
                if *rx.borrow_and_update() {
                    return;
                }
                if rx.changed().await.is_err() {
                    // 闸门已随测试结束释放：不得把桥 actor 挂死。
                    return;
                }
            }
        }

        // 必须用 `send_replace`：`watch::Sender::send` 在无订阅者时返回 `Err`
        // 且**不更新值**（tokio 1.53 watch.rs:1066），而本闸门正是「先 close、
        // 之后写路径才 subscribe」——用 `send` 会让 close 静默失效。
        fn open(&self) {
            self.state.send_replace(true);
        }

        fn close(&self) {
            self.state.send_replace(false);
        }

        /// 当前闸门值（测试观测）：`false` = 关闭。
        fn is_open(&self) -> bool {
            *self.state.borrow()
        }
    }

    /// 回归：`close()` 必须**在任何订阅者出现之前**就生效。
    ///
    /// `watch::Sender::send` 在 `receiver_count() == 0` 时返回 `Err` 且**不更新
    /// 值**；若用 `send`，测试先 close、后才有写路径 subscribe，闸门实际仍是
    /// 打开状态，整个扣帧断言会静默失效。这里直接断言值本身（不靠时钟序）。
    #[test]
    fn async_write_gate_closes_before_any_subscriber() {
        let gate = AsyncWriteGate::new();
        assert!(gate.is_open(), "初始应打开");
        gate.close();
        assert!(
            !gate.is_open(),
            "close() 在无订阅者时也必须更新闸门值（send_replace 语义）"
        );
        gate.open();
        assert!(gate.is_open(), "open() 在无订阅者时也必须更新闸门值");
    }

    /// 回归：闸门关闭期间，已 subscribe 的等待者必须**保持挂起**（不提前放行），
    /// 只有 `open()` 之后才完成。用 `poll!` 直接观察 future 状态，不依赖任何
    /// 挂钟等待或 sleep 顺序。
    #[tokio::test]
    async fn async_write_gate_blocks_subscriber_until_open() {
        let gate = Arc::new(AsyncWriteGate::new());
        gate.close();
        let mut waiter = std::pin::pin!({
            let gate = gate.clone();
            async move { gate.wait().await }
        });
        // 关闭状态下：future 不得就绪（不应把帧放过去）。用 poll! 直接看
        // future 状态，不依赖挂钟等待。
        assert!(
            futures::poll!(waiter.as_mut()).is_pending(),
            "闸门关闭期间等待者必须保持挂起，不能提前放行"
        );
        assert!(!gate.is_open(), "关闭期间闸门值必须保持 false");
        // 放行后同一 future 必须完成。
        gate.open();
        assert!(
            futures::poll!(waiter.as_mut()).is_ready(),
            "open() 之后等待者必须就绪"
        );
    }

    /// RAII 放行守卫：测试因断言失败/ panic 提前退出时也必定 `open()` 闸门，
    /// 保证桥 actor 的异步等待被唤醒，不会遗留被扣住的写路径。
    struct GateReleaseGuard(Arc<AsyncWriteGate>);

    impl Drop for GateReleaseGuard {
        fn drop(&mut self) {
            self.0.open();
        }
    }

    impl RelaySink for PreWriteGateRelay {
        fn connection_generation(&self) -> Option<u64> {
            RelaySink::connection_generation(self.inner.as_ref())
        }

        fn send_data(
            &self,
            payload: serde_json::Value,
        ) -> futures::future::BoxFuture<'_, ZResult<()>> {
            RelaySink::send_data(self.inner.as_ref(), payload)
        }

        fn send_sequenced_data(
            &self,
            payload: serde_json::Value,
            expected_generation: Option<u64>,
        ) -> futures::future::BoxFuture<'_, (bool, ZResult<()>)> {
            let inner = self.inner.clone();
            let gate = self.gate.clone();
            let armed = self.armed.clone();
            let gated_method = self.gated_method.clone();
            let intercepted = self.intercepted.clone();
            // 写 socket 前先解出方法名（闸门拦下的就是这一条）。
            let method = payload
                .get("dataBase64")
                .and_then(serde_json::Value::as_str)
                .and_then(|data| base64::engine::general_purpose::STANDARD.decode(data).ok())
                .and_then(|bytes| request_head(&bytes).map(|(_, _, _, method)| method));
            Box::pin(async move {
                if armed.swap(false, Ordering::SeqCst) {
                    *gated_method.lock().expect("闸门方法锁") = method;
                    intercepted.add_permits(1);
                    // 异步挂起当前任务（不阻塞 runtime 线程）。
                    gate.wait().await;
                }
                RelaySink::send_sequenced_data(inner.as_ref(), payload, expected_generation).await
            })
        }

        fn enqueue_guarded_data(
            &self,
            expected_generation: Option<u64>,
            payload: serde_json::Value,
            pre_write_recheck: std::sync::Arc<dyn Fn() -> Option<&'static str> + Send + Sync>,
        ) -> ZResult<tokio::sync::oneshot::Receiver<ZResult<()>>> {
            self.inner
                .enqueue_guarded_data(expected_generation, payload, pre_write_recheck)
        }
    }

    /// C01 / R04：**合法重连**（`disconnect` 后 `connect`，relay 代际推进）时，
    /// 旧 bridge 已排队的退订生命周期帧必须在旧连接上收口，绝不能借当前 relay
    /// 活连接落到新连接，也不得占用新连接的序号。
    ///
    /// 判据（假体按连接序号归账的真实出站帧）：
    /// 1. 闸门确实扣住了旧 bridge 的退订帧（`intercepted` 信号，非 sleep 推断）；
    /// 2. 扣住期间新连接零旧帧；
    /// 3. 放行后在新连接上完成一次**真实 bind + 成功 RPC 屏障**，再次观察：
    ///    新连接上不得出现旧 bridge 的退订方法帧，且新连接已有非空帧集；
    /// 4. 新连接上各 bridge 的 `seq`/`messageSeq` 从 1 起严格连续，不被旧帧
    ///    占号或制造缺口。
    ///
    /// 真实顺序：**先完成合法重连**（connection 2 已配对、代际已推进），
    /// 然后 `invalidate` 才为旧 bridge 排出退订帧；该帧在写 socket 前撞上
    /// `PreWriteGateRelay` 的异步闸门被扣住。放行后在新连接上重新 bind 并
    /// 成功 RPC 作为屏障（bridge actor 是 FIFO，连接 2 的 RPC 成功即证明旧
    /// 退订命令已先行结算），再观察旧帧是否越代串到新连接。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn c01_stale_unsubscribe_never_lands_on_new_connection() {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端");
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("回环 WS 端口应可绑定");
        let ws = spawn_ws_handshake(listener);
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let inner = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        let gate = Arc::new(AsyncWriteGate::new());
        let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let gated_method: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let intercepted = Arc::new(tokio::sync::Semaphore::new(0));
        let relay = Arc::new(PreWriteGateRelay {
            inner: inner.clone(),
            gate: gate.clone(),
            armed: armed.clone(),
            gated_method: gated_method.clone(),
            intercepted: intercepted.clone(),
        });
        let route = DeviceRoute {
            sid: "synthetic-sid".into(),
            mid: Some("synthetic-mid".into()),
            label: None,
        };
        let first = tokio::time::timeout(Duration::from_secs(10), inner.connect(route.clone()))
            .await
            .expect("首次 connect 未在时限内完成")
            .expect("真实回环 relay 应配对成功");
        assert_eq!(first.state, ConnectionState::Paired, "首次连接应配对");

        // 单一生产桥管理器：重连不重建它（旧 bridge 仍在 actor 状态里，
        // 退订必须经它自己排队——正是被审视的路径）。
        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pump = {
            let bridge = bridge.clone();
            let pending = relay.test_inbound_counter();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        pending.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })
        };

        let target = bridge
            .bind(&TargetKey {
                session_id: SYNTHETIC_TASK_ID.to_owned(),
            })
            .await
            .expect("生产桥应绑定合成会话");
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready)
        })
        .await;

        let conn1 = ws.conn_frames();
        assert!(
            conn1.iter().all(|(ordinal, _, _, _, _)| *ordinal == 1),
            "绑定完成时只应存在连接 1 的帧"
        );
        let old_bridges: Vec<String> = conn1
            .iter()
            .map(|(_, bridge_id, _, _, _)| bridge_id.clone())
            .collect();
        assert!(!old_bridges.is_empty(), "连接 1 必须已有真实出站帧");

        // ---- ① 合法重连：disconnect 推进代际，再 connect 建立连接 2 ----
        inner.disconnect().await;
        let reconnected =
            tokio::time::timeout(Duration::from_secs(10), inner.connect(route.clone()))
                .await
                .expect("重连未在时限内完成")
                .expect("真实回环 relay 应重连成功");
        assert_eq!(reconnected.state, ConnectionState::Paired, "重连后应配对");
        assert_eq!(ws.accepted(), 2, "应恰好建立两条真实连接");

        // ---- ② 重连已完成；现在关闸 + 武装，再让旧 bridge 的退订经 actor 排队 ----
        // 真实顺序固定为：connection 2 配对（上一步）→ invalidate 排旧退订帧
        // → 该帧在写 socket 前被闸门扣住。
        gate.close();
        // RAII 守卫：任何断言/ panic 提前退出都会 open() 闸门，桥 actor 的异步
        // 等待必被唤醒，不留永久挂起的写路径。
        let _gate_release = GateReleaseGuard(gate.clone());
        armed.store(true, Ordering::SeqCst);
        // invalidate 在锁外 try_send 旧 bridge 的退订命令：该帧已入 actor 队列，
        // 但写 socket 前会先撞上写闸门（armed）。
        bridge.invalidate(reconnected.generation).await;

        // 确定性等待：闸门真正扣住旧退订帧（不是靠 sleep 猜时间）。
        tokio::time::timeout(Duration::from_secs(5), intercepted.acquire())
            .await
            .expect("旧 bridge 退订帧必须到达写闸门并被扣住")
            .expect("拦截信号量不应关闭")
            .forget();
        let intercepted_method = gated_method.lock().expect("闸门方法锁").clone();
        let stale_methods = [
            AGENT_UNSUBSCRIBE_CONVERSATION_METHOD,
            CONTROLLER_UNSUBSCRIBE_METHOD,
        ];
        assert!(
            intercepted_method
                .as_deref()
                .is_some_and(|name| stale_methods.contains(&name)),
            "闸门必须实际扣住一条旧 bridge 退订帧，got {intercepted_method:?}"
        );
        // 扣住期间新连接必须零旧帧（旧帧仍卡在写 socket 前）。
        let blocked = ws.conn_frames();
        assert!(
            blocked.iter().all(|(ordinal, _, _, _, _)| *ordinal == 1),
            "旧退订帧放行前，新连接不得出现任何帧：{blocked:?}"
        );

        // ---- ③ 放行，并在新连接上完成真实 bind + 成功 RPC 屏障 ----
        gate.open();
        // 重连后旧桥已被 invalidate 清空：重新绑定会走完整 bootstrap/枚举/会话桥
        // 流程（connection 2 上的真实出站帧），随后普通 RPC 必须成功写出。
        let new_target = bridge
            .bind(&TargetKey {
                session_id: SYNTHETIC_TASK_ID.to_owned(),
            })
            .await
            .expect("connection 2 上应可重新绑定");
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready)
        })
        .await;
        bridge
            .call(&new_target, AGENT_CHANNEL, "c01AfterReconnect", vec![])
            .await
            .expect("connection 2 上的普通 RPC 必须成功写出");
        assert_ne!(
            new_target.bridge_generation(),
            target.bridge_generation(),
            "重绑必须落在新代际"
        );

        // ---- ④ 屏障后观察：新连接非空、且不得含旧 bridge 退订帧 ----
        let frames = ws.conn_frames();
        let mut per_bridge: HashMap<String, Vec<(u64, u64)>> = HashMap::new();
        for (ordinal, bridge_id, method, seq, message_seq) in &frames {
            assert!(
                !(*ordinal >= 2
                    && method
                        .as_deref()
                        .is_some_and(|name| stale_methods.contains(&name))),
                "旧 bridge 的退订帧绝不能落到新连接：{:?}",
                frames
                    .iter()
                    .filter(|(ordinal, _, method, _, _)| {
                        *ordinal >= 2
                            && method
                                .as_deref()
                                .is_some_and(|name| stale_methods.contains(&name))
                    })
                    .collect::<Vec<_>>()
            );
            if *ordinal >= 2 {
                per_bridge
                    .entry(bridge_id.clone())
                    .or_default()
                    .push((*seq, *message_seq));
            }
        }
        // 非空断言：新连接上确有真实出站帧（屏障生效，绝非空集真空通过）。
        assert!(
            !per_bridge.is_empty(),
            "connection 2 上必须已有真实出站帧（bind + RPC 屏障），frames={frames:?}"
        );
        let new_connection_frame_count: usize = per_bridge.values().map(Vec::len).sum();
        assert!(
            new_connection_frame_count >= 3,
            "connection 2 至少应写出监听/RPC 多帧，got {new_connection_frame_count}"
        );
        // 新连接各 bridge 序号从 1 起严格连续（未被旧帧占号）。
        for (bridge_id, values) in &per_bridge {
            for (expected, (seq, message_seq)) in (1u64..).zip(values.iter().copied()) {
                assert_eq!(
                    seq, expected,
                    "新连接 bridge {bridge_id} 的 seq 必须从 1 严格连续，got {values:?}"
                );
                assert_eq!(
                    message_seq, expected,
                    "新连接 bridge {bridge_id} 的 messageSeq 必须同步连续"
                );
            }
        }
        // 新 bridge 身份必须与旧连接不同（旧桥在换代时已作废）。
        let new_bridges: Vec<&String> = per_bridge.keys().collect();
        assert!(
            new_bridges
                .iter()
                .all(|bridge_id| !old_bridges.contains(bridge_id)),
            "新连接的 bridge 绝不能复用旧桥身份：new={new_bridges:?} old={old_bridges:?}"
        );
        pump.abort();
    }

    // =======================================================================
    // C01 · 重连后旧 bridge 的普通 RPC 不得串到新连接
    // =======================================================================

    /// C01 / R04：**合法重连**（`disconnect` → `connect`，relay 代际推进）后，
    /// 旧 bridge 的普通 RPC（`call`）即便桥内投影仍自认为 ready、target 代际
    /// 也与桥内代际一致，也**不得**借当前 relay 活连接写到新连接。
    ///
    /// 这是普通 RPC 面与已修复的退订面（退订命令携带 `relay_generation`）的
    /// 对照用例：`send_rpc_frame` 目前给 `emit_sequenced_frame` 传
    /// `None` 作为 expected relay 代际，绕过了 relay 侧的代际闸门。
    ///
    /// 判据（假体按连接序号归账的真实出站帧）：
    /// 1. 重连完成后对旧 target 发普通 RPC，新连接（序号 ≥ 2）上不得出现该
    ///    bridge 的任何方法帧（旧 RPC 一次都不能真写）；
    /// 2. 之后在同一 relay 代际重新 bind（新 bridge）并发一次普通 RPC 必须
    ///    成功，且新连接上确有该新 bridge 的真实帧（正例，证明不是「全都没写」）。
    #[tokio::test]
    async fn c01_old_bridge_ordinary_rpc_never_lands_on_new_connection() {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端");
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("回环 WS 端口应可绑定");
        let ws = spawn_ws_handshake(listener);
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let relay = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        let route = DeviceRoute {
            sid: "synthetic-sid".into(),
            mid: Some("synthetic-mid".into()),
            label: None,
        };
        let first = tokio::time::timeout(Duration::from_secs(10), relay.connect(route.clone()))
            .await
            .expect("首次 connect 未在时限内完成")
            .expect("真实回环 relay 应配对成功");
        assert_eq!(first.state, ConnectionState::Paired, "首次连接应配对");

        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pump = {
            let bridge = bridge.clone();
            let pending = relay.test_inbound_counter();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        pending.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })
        };

        let target = bridge
            .bind(&TargetKey {
                session_id: SYNTHETIC_TASK_ID.to_owned(),
            })
            .await
            .expect("连接 1 上应可绑定");
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready)
        })
        .await;
        let old_bridge_frames: Vec<(usize, String)> = ws
            .conn_frames()
            .into_iter()
            .map(|(ordinal, bridge_id, _, _, _)| (ordinal, bridge_id))
            .collect();
        assert!(
            old_bridge_frames.iter().all(|(ordinal, _)| *ordinal == 1),
            "绑定完成时只应存在连接 1 的帧"
        );
        let old_bridges: Vec<String> = old_bridge_frames
            .iter()
            .map(|(_, bridge_id)| bridge_id.clone())
            .collect();
        assert!(!old_bridges.is_empty(), "连接 1 必须已有真实出站帧");

        // ---- ① 合法重连：connection 2 建立，relay 代际推进 ----
        relay.disconnect().await;
        let reconnected =
            tokio::time::timeout(Duration::from_secs(10), relay.connect(route.clone()))
                .await
                .expect("重连未在时限内完成")
                .expect("真实回环 relay 应重连成功");
        assert_eq!(reconnected.state, ConnectionState::Paired, "重连后应配对");
        assert_eq!(ws.accepted(), 2, "应恰好建立两条真实连接");
        assert!(
            reconnected.generation > first.generation,
            "重连必须推进 relay 代际"
        );

        // ---- ② 旧 target 的普通 RPC：不得在新连接上写出 ----
        // 注意：此处**不** invalidate，桥内会话仍在、投影仍 ready、target 代际
        // 与桥内代际一致——只有 relay 代际前进了。这正是最容易被漏掉的窗口。
        let old_call = bridge
            .call_with_timeout(
                &target,
                AGENT_CHANNEL,
                "c01OldBridgeAfterReconnect",
                vec![],
                Duration::from_millis(300),
            )
            .await;
        let new_conn_before_rebind: Vec<_> = ws
            .conn_frames()
            .into_iter()
            .filter(|(ordinal, _, _, _, _)| *ordinal >= 2)
            .collect();
        assert!(
            new_conn_before_rebind.is_empty(),
            "重连后旧 bridge 的普通 RPC 绝不能在连接 2 上写出，got {new_conn_before_rebind:?} (call={old_call:?})"
        );

        // ---- ③ 正例：新代际重新 bind + 普通 RPC 必须真实写出 ----
        // 注意顺序：invalidate 只放在**负例断言之后**。它会清空旧桥/会话并把
        // 桥内代际推进到新投影代际；若提前执行，第二轮 bind 会因旧 cached
        // target 已失效而短路（或返回 stale_generation），负例就失去「旧桥
        // 仍以为自己是 ready」这个前提。
        let old_projection_generation = target.bridge_generation();
        let new_projection_generation = old_projection_generation.wrapping_add(1);
        let new_target = bridge
            .bind(&TargetKey {
                session_id: SYNTHETIC_TASK_ID.to_owned(),
            })
            .await
            .expect("同代际下 bind 应短路复用旧 target");
        assert_eq!(
            new_target.bridge_generation(),
            old_projection_generation,
            "invalidate 之前的 bind 必须复用旧投影代际"
        );
        bridge.invalidate(new_projection_generation).await;
        let new_target = bridge
            .bind(&TargetKey {
                session_id: SYNTHETIC_TASK_ID.to_owned(),
            })
            .await
            .expect("invalidate 后应可重新绑定");
        assert_eq!(
            new_target.bridge_generation(),
            new_projection_generation,
            "重绑必须落在新投影代际"
        );
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready)
        })
        .await;
        bridge
            .call(&new_target, AGENT_CHANNEL, "c01NewBridgeRpc", vec![])
            .await
            .expect("重绑后的普通 RPC 必须成功写出");

        let new_conn: Vec<_> = ws
            .conn_frames()
            .into_iter()
            .filter(|(ordinal, _, _, _, _)| *ordinal >= 2)
            .collect();
        assert!(
            !new_conn.is_empty(),
            "重绑后连接 2 必须已有真实出站帧（正例非空）"
        );
        // 旧 bridge 身份不得出现在连接 2；新帧必须来自新 bridge。
        let new_conn_old_bridge_frames: Vec<_> = new_conn
            .iter()
            .filter(|(_, bridge_id, _, _, _)| old_bridges.contains(bridge_id))
            .collect();
        assert!(
            new_conn_old_bridge_frames.is_empty(),
            "旧 bridge 身份不得出现在连接 2：{new_conn_old_bridge_frames:?}"
        );
        let new_bridge_frames: Vec<_> = new_conn
            .iter()
            .filter(|(_, bridge_id, _, _, _)| !old_bridges.contains(bridge_id))
            .collect();
        assert!(
            !new_bridge_frames.is_empty(),
            "连接 2 必须至少有新 bridge 的真实帧，got {new_conn:?}"
        );
        // 新 bridge 序号从 1 起严格连续。
        let mut per_bridge: HashMap<String, Vec<(u64, u64)>> = HashMap::new();
        for (_, bridge_id, _, seq, message_seq) in &new_conn {
            per_bridge
                .entry(bridge_id.clone())
                .or_default()
                .push((*seq, *message_seq));
        }
        for (bridge_id, values) in &per_bridge {
            for (expected, (seq, message_seq)) in (1u64..).zip(values.iter().copied()) {
                assert_eq!(
                    seq, expected,
                    "新 bridge {bridge_id} seq 须从 1 连续：{values:?}"
                );
                assert_eq!(
                    message_seq, expected,
                    "新 bridge {bridge_id} messageSeq 须同步连续"
                );
            }
        }
        pump.abort();
    }

    // =======================================================================
    // C01 · 重连后旧 bridge 的重订阅 listen 不得串到新连接
    // =======================================================================

    /// C01 / R04：**合法重连**（`disconnect` → `connect`，relay 代际推进）后，
    /// 旧 bridge 因物理缺口进入 `needs_resync`，下一次读触发的**重订阅 listen**
    /// 即便桥内代际与 target 代际仍自洽，也**不得**借当前 relay 活连接写到
    /// 新连接（与普通 RPC / 退订两条路径同一条代际纪律）。
    ///
    /// 判据（假体按连接序号归账的真实出站帧）：
    /// 1. 缺口后的重订阅 listen 绝不出现在新连接（序号 ≥ 2）上；
    /// 2. 正例：在同一新代际上完成 bind 后，新连接的 listen 必须真实写出且
    ///    序号从 1 起连续（证明链路本身没坏，负例不是「全都没写」）。
    ///
    /// 缺口由**假宿主注入合法 wire 帧**造成（缺 `seq`/`messageSeq` 的
    /// `rpc-frame` → 生产 `mark_bridge_unready`），不触碰任何桥内部字段。
    #[tokio::test]
    async fn c01_stale_bridge_listen_never_lands_on_new_connection() {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端");
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("回环 WS 端口应可绑定");
        let ws = spawn_ws_handshake(listener);
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let relay = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        let route = DeviceRoute {
            sid: "synthetic-sid".into(),
            mid: Some("synthetic-mid".into()),
            label: None,
        };
        let first = tokio::time::timeout(Duration::from_secs(10), relay.connect(route.clone()))
            .await
            .expect("首次 connect 未在时限内完成")
            .expect("真实回环 relay 应配对成功");
        assert_eq!(first.state, ConnectionState::Paired, "首次连接应配对");

        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pump = {
            let bridge = bridge.clone();
            let pending = relay.test_inbound_counter();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        pending.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })
        };

        let target = bridge
            .bind(&TargetKey {
                session_id: SYNTHETIC_TASK_ID.to_owned(),
            })
            .await
            .expect("连接 1 上应可绑定");
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready)
        })
        .await;
        let conn1 = ws.conn_frames();
        assert!(
            conn1.iter().all(|(ordinal, _, _, _, _)| *ordinal == 1),
            "绑定完成时只应存在连接 1 的帧"
        );
        let old_bridges: Vec<String> = conn1
            .iter()
            .map(|(_, bridge_id, _, _, _)| bridge_id.clone())
            .collect();
        assert!(!old_bridges.is_empty(), "连接 1 必须已有真实出站帧");

        // ---- ① 合法重连：connection 2 建立，relay 代际推进 ----
        relay.disconnect().await;
        let reconnected =
            tokio::time::timeout(Duration::from_secs(10), relay.connect(route.clone()))
                .await
                .expect("重连未在时限内完成")
                .expect("真实回环 relay 应重连成功");
        assert_eq!(reconnected.state, ConnectionState::Paired, "重连后应配对");
        assert_eq!(ws.accepted(), 2, "应恰好建立两条真实连接");
        assert!(
            reconnected.generation > first.generation,
            "重连必须推进 relay 代际"
        );

        // ---- ② 在旧 bridge 上制造物理缺口 → needs_resync（不触碰桥内部）----
        // 缺 seq/messageSeq 的 rpc-frame 会被生产判为不可重同步 → 该桥所属会话
        // 置为不新鲜，下一次读触发只读重订阅（其中先发 EventListen）。
        let stale_bridge = old_bridges
            .iter()
            .find(|bridge_id| {
                conn1.iter().any(|(_, id, method, _, _)| {
                    id == *bridge_id
                        && method.as_deref() == Some(AGENT_SUBSCRIBE_CONVERSATION_METHOD)
                })
            })
            .cloned()
            .expect("连接 1 上必有会话订阅桥");
        ws.inject_data(serde_json::json!({
            "zcode_type": "rpc-frame",
            "bridgeSessionId": stale_bridge,
            "dataBase64": "",
        }));
        wait_until(|| {
            !bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready)
        })
        .await;

        // ---- ③ 旧 target 触发重订阅：listen 绝不能写到新连接 ----
        let _ = bridge
            .call_with_timeout(
                &target,
                AGENT_CHANNEL,
                "c01StaleListenProbe",
                vec![],
                Duration::from_millis(300),
            )
            .await;
        // 给事件泵/actor 调度点，确保迟到帧已落定。
        tokio::time::sleep(Duration::from_millis(120)).await;
        let listen_method = AGENT_CONVERSATION_FRAME_EVENT;
        let stale_listen_on_new: Vec<_> = ws
            .conn_frames()
            .into_iter()
            .filter(|(ordinal, bridge_id, method, _, _)| {
                *ordinal >= 2
                    && old_bridges.contains(bridge_id)
                    && method.as_deref() == Some(listen_method)
            })
            .collect();
        assert!(
            stale_listen_on_new.is_empty(),
            "旧 bridge 的重订阅 listen 绝不能在连接 2 上写出，got {stale_listen_on_new:?}"
        );

        // ---- ④ 正例：新代际 bind 后，新连接的 listen 必须真实写出 ----
        let old_projection_generation = target.bridge_generation();
        bridge
            .invalidate(old_projection_generation.wrapping_add(1))
            .await;
        let new_target = bridge
            .bind(&TargetKey {
                session_id: SYNTHETIC_TASK_ID.to_owned(),
            })
            .await
            .expect("invalidate 后应可重新绑定");
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready)
        })
        .await;
        assert_ne!(
            new_target.bridge_generation(),
            old_projection_generation,
            "重绑必须落在新投影代际"
        );

        let new_conn: Vec<_> = ws
            .conn_frames()
            .into_iter()
            .filter(|(ordinal, _, _, _, _)| *ordinal >= 2)
            .collect();
        let new_listens: Vec<_> = new_conn
            .iter()
            .filter(|(_, bridge_id, method, _, _)| {
                !old_bridges.contains(bridge_id) && method.as_deref() == Some(listen_method)
            })
            .collect();
        assert!(
            !new_listens.is_empty(),
            "正例：新连接的 listen 必须真实写出，got {new_conn:?}"
        );
        // 新 bridge 的序号从 1 起严格连续（listen 未因旧帧产生缺口）。
        let mut per_bridge: HashMap<String, Vec<(u64, u64)>> = HashMap::new();
        for (_, bridge_id, _, seq, message_seq) in &new_conn {
            per_bridge
                .entry(bridge_id.clone())
                .or_default()
                .push((*seq, *message_seq));
        }
        for (bridge_id, values) in &per_bridge {
            for (expected, (seq, message_seq)) in (1u64..).zip(values.iter().copied()) {
                assert_eq!(
                    seq, expected,
                    "新 bridge {bridge_id} seq 须从 1 连续：{values:?}"
                );
                assert_eq!(
                    message_seq, expected,
                    "新 bridge {bridge_id} messageSeq 须同步连续"
                );
            }
        }
        pump.abort();
    }

    // =======================================================================
    // C01 · 重连后旧 bridge 仍 ready 时，守卫良性 RPC 不得写入新连接
    // =======================================================================

    /// C01 / R04：**合法重连**（`disconnect` → `connect`，relay 代际推进）但
    /// 旧 bridge 的投影仍保持 ready（未 invalidate、无缺口）时，经**守卫路径**
    /// （`call_with_queue_expectation`，带官方队列身份复核）发出的良性 RPC
    /// 也必须零写——不得借当前 relay 活连接落到新连接，也不得占用新连接序号。
    ///
    /// 这是守卫写路径与已修复的普通 RPC / 退订 / listen 三条路径对齐的回归：
    /// `submit_rpc_frame_locked` 现携带桥的 `relay_generation`，relay 侧代际闸门
    /// 必须在 socket 写入前拒绝旧代际帧。守卫的**队列身份复核本身是满足的**
    /// （队列未变、投影 ready），所以唯一能拦住它的就是代际闸门——负例因此
    /// 精确指向代际纪律，而不是被队列复核顺带挡下。
    ///
    /// 判据（假体按连接序号归账的真实出站帧）：
    /// 1. 守卫 RPC 后新连接（序号 ≥ 2）零帧；
    /// 2. 调用方分类必须是 `NotSubmitted`（确证零写），不能冒充「可能已写出」；
    /// 3. 正例：同代际 invalidate + 重绑后的守卫 RPC 必须真实写出到新连接。
    #[tokio::test]
    async fn c01_guarded_rpc_on_ready_old_bridge_never_lands_on_new_connection() {
        let fake = FakeOfficialHttp::start().await;
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端");
        let auth = authorized_service(&fake, &http).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("回环 WS 端口应可绑定");
        let ws = spawn_ws_handshake(listener);
        let (events_tx, mut events_rx) = mpsc::channel(32);
        let relay = Arc::new(RelayClient::with_endpoint(
            auth,
            events_tx,
            ws.origin.clone(),
        ));
        let route = DeviceRoute {
            sid: "synthetic-sid".into(),
            mid: Some("synthetic-mid".into()),
            label: None,
        };
        let first = tokio::time::timeout(Duration::from_secs(10), relay.connect(route.clone()))
            .await
            .expect("首次 connect 未在时限内完成")
            .expect("真实回环 relay 应配对成功");
        assert_eq!(first.state, ConnectionState::Paired, "首次连接应配对");

        let bridge = Arc::new(BridgeManager::with_timing(
            relay.clone(),
            BridgeTiming::default(),
        ));
        let pump = {
            let bridge = bridge.clone();
            // 与生产 Hub 事件泵同一配对：应用完成后递减待应用计数，否则
            // `has_unapplied_inbound()` 恒为真，守卫复核会一直以
            // `inbound_not_applied` 拒写（会让本用例假绿，测不到代际纪律）。
            let pending = relay.pending_inbound_counter().clone();
            tokio::spawn(async move {
                while let Some(event) = events_rx.recv().await {
                    if let RelayEvent::Data(payload) = event {
                        let _ = bridge.on_data(payload).await;
                        pending.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })
        };

        let target = bridge
            .bind(&TargetKey {
                session_id: SYNTHETIC_TASK_ID.to_owned(),
            })
            .await
            .expect("连接 1 上应可绑定");
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready)
        })
        .await;

        // 官方队列身份：守卫期望值必须能一致匹配，否则负例会被队列复核挡下，
        // 而不是被代际闸门挡下（那样就测不到代际纪律）。
        let complete_queue = serde_json::json!({
            "items": [{
                "queueItemId": "queue-c01-guarded-reconnect",
                "text": "queued",
                "kind": "sendText",
                "order": {"queuePosition": 0},
                "dispatch": {"state": "queued"},
            }],
            "autoDrain": true,
        });
        ws.push_queue(Some(complete_queue));
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|v| v.ready && v.queue.known && v.queue.items.len() == 1)
        })
        .await;
        let expected_ids = vec!["queue-c01-guarded-reconnect".to_owned()];
        // 基线守卫写：证明在该夹具下守卫路径本身可真实写出，否则负例可能因
        // 守卫被别的原因挡下而假绿。
        let baseline_guard = CommandPort::call_with_queue_expectation(
            bridge.as_ref(),
            &target,
            AGENT_CHANNEL,
            AGENT_SEND_COMMAND_METHOD,
            vec![seq_probe_envelope("cmd-c01-guarded-reconnect-baseline")],
            Duration::from_millis(400),
            &expected_ids,
            false,
            WriteEligibility::default(),
        )
        .await;
        let (baseline_submitted, baseline_error) = baseline_guard.into_parts();
        assert!(
            baseline_submitted && baseline_error.is_ok(),
            "基线守卫 RPC 必须真实写出（夹具自证），got {baseline_error:?}"
        );

        let conn1 = ws.conn_frames();
        assert!(
            conn1.iter().all(|(ordinal, _, _, _, _)| *ordinal == 1),
            "绑定完成时只应存在连接 1 的帧"
        );
        let old_bridges: Vec<String> = conn1
            .iter()
            .map(|(_, bridge_id, _, _, _)| bridge_id.clone())
            .collect();

        // ---- ① 合法重连：connection 2 建立，relay 代际推进 ----
        relay.disconnect().await;
        let reconnected =
            tokio::time::timeout(Duration::from_secs(10), relay.connect(route.clone()))
                .await
                .expect("重连未在时限内完成")
                .expect("真实回环 relay 应重连成功");
        assert_eq!(reconnected.state, ConnectionState::Paired, "重连后应配对");
        assert_eq!(ws.accepted(), 2, "应恰好建立两条真实连接");
        assert!(
            reconnected.generation > first.generation,
            "重连必须推进 relay 代际"
        );
        // 前提断言：旧 bridge 仍 ready（未 invalidate、无缺口）。
        let ready_view = bridge.peek_view(SYNTHETIC_TASK_ID).expect("旧投影仍在");
        assert!(
            ready_view.ready,
            "本用例前提：重连后旧投影必须仍 ready（否则测的就不是「守卫与代际」的交叉）"
        );

        // ---- ② 守卫良性 RPC：队列身份满足，但代际已过 → 必须零写 ----
        let guarded = CommandPort::call_with_queue_expectation(
            bridge.as_ref(),
            &target,
            AGENT_CHANNEL,
            AGENT_SEND_COMMAND_METHOD,
            vec![seq_probe_envelope("cmd-c01-guarded-reconnect")],
            Duration::from_millis(400),
            &expected_ids,
            false,
            WriteEligibility::default(),
        )
        .await;
        let (submitted, error) = guarded.into_parts();
        assert!(
            !submitted,
            "旧代际守卫帧必须按确证零写（NotSubmitted）结算，got {error:?}"
        );
        let new_conn: Vec<_> = ws
            .conn_frames()
            .into_iter()
            .filter(|(ordinal, _, _, _, _)| *ordinal >= 2)
            .collect();
        assert!(
            new_conn.is_empty(),
            "旧 bridge 的守卫良性 RPC 绝不能在连接 2 上写出，got {new_conn:?} (err={error:?})"
        );

        // ---- ③ 正例：新代际重绑后，守卫 RPC 必须真实写出 ----
        bridge
            .invalidate(target.bridge_generation().wrapping_add(1))
            .await;
        let new_target = bridge
            .bind(&TargetKey {
                session_id: SYNTHETIC_TASK_ID.to_owned(),
            })
            .await
            .expect("invalidate 后应可重新绑定");
        // 重绑后的初始快照未必宣告 queue：先等投影 ready，再显式推一次同一
        // 队列身份，随后等 known（顺序不能颠倒，否则推早于订阅建成会丢）。
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|view| view.ready)
        })
        .await;
        // 新连接重新宣告同一队列身份（重绑后快照可能不带 queue，显式再推一次）。
        ws.push_queue(Some(serde_json::json!({
            "items": [{
                "queueItemId": "queue-c01-guarded-reconnect",
                "text": "queued",
                "kind": "sendText",
                "order": {"queuePosition": 0},
                "dispatch": {"state": "queued"},
            }],
            "autoDrain": true,
        })));
        wait_until(|| {
            bridge
                .peek_view(SYNTHETIC_TASK_ID)
                .is_some_and(|v| v.ready && v.queue.known && v.queue.items.len() == 1)
        })
        .await;
        let positive = CommandPort::call_with_queue_expectation(
            bridge.as_ref(),
            &new_target,
            AGENT_CHANNEL,
            AGENT_SEND_COMMAND_METHOD,
            vec![seq_probe_envelope("cmd-c01-guarded-reconnect-ok")],
            Duration::from_millis(400),
            &expected_ids,
            false,
            WriteEligibility::default(),
        )
        .await;
        let (positive_submitted, positive_error) = positive.into_parts();
        assert!(
            positive_submitted && positive_error.is_ok(),
            "新代际的守卫 RPC 必须真实写出，got {positive_error:?}"
        );
        let new_bridge_frames: Vec<_> = ws
            .conn_frames()
            .into_iter()
            .filter(|(ordinal, bridge_id, _, _, _)| {
                *ordinal >= 2 && !old_bridges.contains(bridge_id)
            })
            .collect();
        assert!(
            !new_bridge_frames.is_empty(),
            "连接 2 必须至少有新 bridge 的真实帧（正例非空）"
        );
        // 新 bridge 的 seq/messageSeq 必须从 1 起连续，未被旧帧占号。
        let mut per_bridge: HashMap<String, Vec<(u64, u64)>> = HashMap::new();
        for (ordinal, bridge_id, _, seq, message_seq) in ws.conn_frames() {
            if ordinal >= 2 && !old_bridges.contains(&bridge_id) {
                per_bridge
                    .entry(bridge_id)
                    .or_default()
                    .push((seq, message_seq));
            }
        }
        for (bridge_id, values) in &per_bridge {
            for (expected, (seq, message_seq)) in (1u64..).zip(values.iter().copied()) {
                assert_eq!(
                    seq, expected,
                    "新 bridge {bridge_id} seq 须从 1 连续：{values:?}"
                );
                assert_eq!(
                    message_seq, expected,
                    "新 bridge {bridge_id} messageSeq 须同步连续"
                );
            }
        }
        pump.abort();
    }
}
