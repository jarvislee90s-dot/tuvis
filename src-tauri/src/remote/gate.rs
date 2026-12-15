// gate 中间件：/m/api/* 全量过闸（403）——放行名单仅 /pair/pin（换 cookie 的入口）
// （2026-10-06 零豁免：回环豁免已整块删除，鉴权只认设备凭据，不变量 G1）
// cookie 解析手写（不加 cookie 依赖）：mam_device=<hex>
//
// 路径语义（重要，勿按直觉改）：本中间件由 `server.rs` 作为 **nest("/m/api/v1") 的内层 layer**
// 挂载，axum 的 nest 会**剥掉前缀**——这里 `req.uri().path()` 看到的是 `/pair/pin`、
// `/sessions`、`/nope`，而**不是** `/m/api/v1/pair/pin`。放行名单必须用相对路径，写成
// 绝对路径会导致 pair 被 403（无法换 cookie）或未知路径漏放，两种错法都不报编译错。
// （Task 7 追加静态路由不经过本中间件：那些路由注册在 nest 之外的外层 Router。）

use axum::{
    extract::{Request, State},
    http::header,
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::sync::Arc;

use super::server::RemoteState;

/// Host 头归一（纯函数）：小写 + 剥端口（Host 可带端口 `host:9420`，split(':') 取首段）。
/// 隧道域名恒为裸域名无端口；IPv6 字面量 Host（`[::1]:9420`）剥后失真只会更严格
/// （剥不出域名 → 不匹配隧道名单 → 按"非隧道 Host"判定，方向安全）
pub fn normalize_host(host: &str) -> String {
    host.trim()
        .to_ascii_lowercase()
        .split(':')
        .next()
        .unwrap_or("")
        .to_string()
}

/// 配对来源标注（**纯装饰**，不变量 G1 推论③）：按 Host 命中哪条通道的域名名单，
/// 返回 `quick` / `named` / `tailscale`（§C1 固定网址）；未命中一律 `lan`。
///
/// **不得用于任何安全判定**——它读的是请求头（Host），**可被伪造**；这里只为在设备
/// 花名册上给用户一个"从哪条通道进来的"提示，允许不准确。
/// 2026-10-06（设计说明书 §G3）：本函数不再接受来源地址、不再返回 `local`——本机
/// 不是一条通道。历史数据里已存的 `local` 标注前端仍可渲染，但服务端不再产生。
/// **tailscale 分支为何必须存在**（§C1 地图点名的坑）：`.ts.net` 机器域名不在
/// quick/named 名单里，缺这个分支会把 Tailscale 通道的连接误标成「局域网」。
pub fn classify_via(
    host: &str,
    quick_hosts: &[String],
    named_hosts: &[String],
    tailscale_hosts: &[String],
) -> &'static str {
    let h = normalize_host(host);
    if h.is_empty() {
        return "lan";
    }
    if quick_hosts.iter().any(|t| normalize_host(t) == h) {
        "quick"
    } else if named_hosts.iter().any(|t| normalize_host(t) == h) {
        "named"
    } else if tailscale_hosts.iter().any(|t| normalize_host(t) == h) {
        "tailscale"
    } else {
        "lan"
    }
}

/// Cloudflare 系通道的权威来源头（**实测唯一可信**，2026-10-06 经 quick tunnel 回显
/// 全部请求头）：伪造它 → Cloudflare 边缘直接 403，整个请求被拒（比"覆盖"更强）。
/// - `X-Forwarded-For`：真实值被**追加在后**（`伪造值,真实值`），前缀可注入 → 不可裸信；
/// - `True-Client-IP`：**原样透传**，可伪造 → 绝不可采信；
/// - `X-Real-IP`：被边缘丢弃。
pub const CF_AUTHORITATIVE_HEADER: &str = "cf-connecting-ip";

/// 限速信任通道的**声明项**（评审 A-I2 确立的结构性单一声明处）：一条通道 =
/// 通道名 + 该通道**已登记域名** + 该通道**静态声明的权威来源头**。
///
/// 不变量：**未出现在声明表里的通道一律回落全局桶**——这是结构事实而非注释纪律：
/// [`rate_bucket_key`] 只能取声明表里写明的头，取不到（无声明 / Host 不命中 / 头缺失）
/// 即 fail-closed 回落。新通道接入必须显式新增声明**并附实测证据**（如"伪造该头被
/// 边缘拒绝"），注释纪律不再承担这条。
#[derive(Debug, PartialEq, Eq)]
pub struct RateBucketChannel {
    /// 通道名（审计与测试断言用；生产 = `quick` / `named`）
    pub name: &'static str,
    /// 该通道已登记域名（比较前经 [`normalize_host`] 归一）
    pub hosts: Vec<String>,
    /// 该通道的权威来源头（小写头名）
    pub authoritative_header: &'static str,
}

impl RateBucketChannel {
    /// Cloudflare 系通道声明（**唯一构造入口**：权威头在此钉死为实测背书的
    /// [`CF_AUTHORITATIVE_HEADER`]，调用方无法"顺手"换成别的头）
    pub fn cloudflare(name: &'static str, hosts: Vec<String>) -> Self {
        Self {
            name,
            hosts,
            authoritative_header: CF_AUTHORITATIVE_HEADER,
        }
    }

    /// Host 是否命中本通道（归一后比较；空 Host 恒不命中）
    fn matches_host(&self, normalized_host: &str) -> bool {
        !normalized_host.is_empty()
            && self
                .hosts
                .iter()
                .any(|t| normalize_host(t) == normalized_host)
    }
}

/// Cloudflare 两路（临时隧道 / 自有域名）的声明表（**生产唯一构造点**）：本仓库只有
/// 这两条通道被实测背书。tailscale（§C1 第三路）**刻意不进表**——Funnel 没有
/// Cloudflare 边缘，同名头在其上可被任意伪造（旧实现在 api.rs 用特例注释排除它，
/// 现在由「未声明 ⇒ 回落全局桶」结构性承担，特例注释一并删除）。
pub fn cloudflare_rate_channels(quick: Vec<String>, named: Vec<String>) -> Vec<RateBucketChannel> {
    vec![
        RateBucketChannel::cloudflare("quick", quick),
        RateBucketChannel::cloudflare("named", named),
    ]
}

/// 限速信任声明源（`RemoteState` 字段类型）：每次请求现算声明表（快照可变）；
/// 空表 = 无任何通道被信任 → 回环来源一律全局桶（fail-closed）。
pub type RateBucketChannelsSource = dyn Fn() -> Vec<RateBucketChannel> + Send + Sync;

/// 权威来源取值（信任判定的**唯一实现点**，私有）：Host 命中**已声明**通道 **且**
/// 该通道声明的权威头在场、可转 str、trim 后非空 → Some(值)；否则 None（fail-closed）。
///
/// **"Host 命中"能证明什么（如实口径，2026-10-07 修订）**——原注释写"等价于确实经它
/// 进来"，**只对真的过了 Cloudflare 边缘的流量成立**：
/// ① 过边缘的流量：伪造 Host 会被边缘直接 403（2026-10-06 同日实测两次），故对这种流量
///    "Host 命中该通道已登记域名"确实等价于"确实经它进来"（那是**闭源边缘行为**，证据
///    台账已注明"不得作为设计依赖"，本注释同样不把它当保证）；
/// ② **同机转发不受这条保护**：同机反向代理（或任何能触达回环端口的转发）可以**同时**
///    伪造 `Host`（填成登记域名）与 `CF-Connecting-IP`（填成任意值）⇒ 攻击者**自选限速
///    分桶**。"Host 命中"因此**不等于**"经边缘进来"，本函数的结论只在①成立时可靠；
/// ③ 影响**有界且只限分桶**：放行判定只看设备凭据（见本模块 [`gate`] 与不变量 §G1——
///    任何请求头**进不了鉴权**，多一个头也改不了它）；失效的只是限速——每次失败仍记
///    全局桶（`api::pair_pin` ③），于是单个攻击者的可用额度从「每来源 5 次 / 窗口」
///    **退化为**「全局 50 次 / 窗口」（[`crate::remote::pin::MAX_FAILURES`] /
///    `GLOBAL_MAX_FAILURES`，窗口同为 10 分钟）：4 位 PIN 全量 10⁴ 组合的最坏耗时从
///    ≈2×10⁴ 分钟缩到 ≈2×10³ 分钟（同一比值：10 倍）；且单个伪造者能把全局桶填满 ⇒
///    `/pair/pin` 对**所有人**锁 10 分钟（可按窗口循环重放）——配对入口的有界可用性
///    代价，已配对设备的读写不经该桶、不受影响；
/// ④ 为何**不**立刻加固成"回环来源一律不信 Host"：cloudflared / tailscaled 都是**本机
///    进程**，隧道流量到达本地端口时 TCP 对端**恒为回环地址**（2026-10-06 实测；§G5
///    问题陈述同源）——一刀切会让**真隧道流量也全落全局桶**，正好退回本设计要修的
///    "隧道下所有配对尝试共用一个桶、陌生人几次输错就锁住所有人"。故这条 Host 检查
///    本身就是该路径存在的理由；真修法需要**更强的来源证据**（例如让通道在本机侧注入
///    一个只有它知道、别的本机转发者拿不到的共享密钥头——需先核实连接器是否提供该
///    能力，属新的实现面与新的待验项），成本与风险须重新评估后由控制方裁决，**勿顺手改**；
/// ⑤ 威胁模型缓和（为何可接受）：利用②**必须先能触达回环端口**（即已在机器上——那时
///    配对 PIN 就显示在应用里），收益只是"限速分桶自选 + 有界的配对入口 DoS"。
///
/// 为何必须走声明表：权威头**按通道静态声明**，**不得**在运行时按请求内容推断
/// "该信哪个头"。
fn declared_public_source<'a>(
    host: &str,
    headers: &'a axum::http::HeaderMap,
    channels: &[RateBucketChannel],
) -> Option<&'a str> {
    let normalized = normalize_host(host);
    let ch = channels.iter().find(|c| c.matches_host(&normalized))?;
    headers
        .get(ch.authoritative_header)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// 配对限速的**分桶键**推导（纯函数，安全关键）：按来源「可证性」分档，
/// **不可证即 fail-closed**（设计说明书 §G5；信任边界由**声明表**给定，评审 A-I2）。
///
/// 分档规则：
/// 1. 来源**非回环** → 直接用来源地址。真实且不可伪造，覆盖局域网与一切直连来源；
/// 2. 来源**回环**（流量经本机连接器进来）→ 只有**同时**满足「`Host` 命中声明表里某条
///    通道的已登记域名」**且**「该通道声明的权威头在场」时，才用该头；
/// 3. 其余一切情况（含**未声明的通道**、**直连域名 + 同机反代**、声明表为空）→
///    **回落全局桶**。宁可更严，**绝不**回落成"每请求一个新桶"（那等于取消限速）。
///
/// **不得用于放行判定**——它只进限速与审计（不变量 §G1 推论③的同源纪律）。
/// 它可能返回内部哨兵 [`crate::remote::pin::GLOBAL_BUCKET`]，故**不得**写进设备指纹 /
/// 花名册（那是 [`display_origin`] 的职责，评审 A-M3）。
pub fn rate_bucket_key(
    source: std::net::IpAddr,
    host: &str,
    headers: &axum::http::HeaderMap,
    channels: &[RateBucketChannel],
) -> String {
    // 档 1：非回环来源，真实不可伪造
    if !source.is_loopback() {
        return source.to_string();
    }
    // 档 2 / 3：回环来源需 Host 命中已声明通道 + 该通道权威头在场；否则全局桶
    declared_public_source(host, headers, channels)
        .map(str::to_string)
        .unwrap_or_else(|| crate::remote::pin::GLOBAL_BUCKET.to_string())
}

/// 展示 / 指纹用的**来源**（评审 A-M3；§G5「来源记录必须能区分公网来源」）：
/// 与 [`rate_bucket_key`] 共用同一套信任判定（单一实现点 [`declared_public_source`]），
/// 但**不可证时回落真实 TCP 对端地址**（回环即 `127.0.0.1`）而非内部哨兵——
/// 写进 `remote_devices.origin_ip` 的值必须是来源地址，**绝不含 NUL 哨兵**。
///
/// 两者**不得混用**：分桶键可以含哨兵（限速内部态），展示来源不行。
/// **本函数值不参与设备指纹**（评审 B 追加项把两个职责分开）：它只进
/// `remote_devices.origin_ip` 展示列（花名册/审计看得到真实来源）；指纹输入由调用方
/// 显式给定——生产配对路径传**原始 TCP 对端**（`persist_device_with_fingerprint` 的
/// `fingerprint_origin`），故"同一浏览器换网络重新配对"是覆盖原行、不新增、不占名额
/// （分离理由见 `pairing::persist_device_with_fingerprint` 文档）。
pub fn display_origin(
    source: std::net::IpAddr,
    host: &str,
    headers: &axum::http::HeaderMap,
    channels: &[RateBucketChannel],
) -> String {
    if !source.is_loopback() {
        return source.to_string();
    }
    declared_public_source(host, headers, channels)
        .map(str::to_string)
        .unwrap_or_else(|| source.to_string())
}

/// 设备 cookie 名（唯一来源：此处解析与 api::pair_pin 下发都引用它，避免两处字面量漂移）
pub const COOKIE_NAME: &str = "mam_device";

/// Cookie 的作用域不包含端口。候选与日用实例禁止读写对方的凭据名。
const WINDOWS_UIA_COOKIE_NAME: &str = "mam_uia_candidate_device";

pub(crate) fn device_cookie_name() -> &'static str {
    // Windows 原生队列候选优先：它与 UIA 候选禁止混开（T4 启动守卫强制），
    // 万一双开也以原生队列的独立凭据名收口，绝不读写 UIA/日用凭据。
    //
    // 普通构建里 NQ 家族不编入（`ProvenAbsent` 要求这是编译事实），故该分支
    // 只在与家族同一谓词下存在；未编入时按 UIA / 日用凭据逐级回落。
    #[cfg(all(
        windows,
        debug_assertions,
        any(
            feature = "native-queue-phase1-candidate",
            feature = "native-queue-reader-tests",
            feature = "native-queue-e2e",
            feature = "windows-codex-dev-scope"
        )
    ))]
    if super::codex_native_queue::candidate_enabled() {
        return super::codex_native_queue::DEVICE_COOKIE_NAME;
    }
    if super::codex_uia_scope::blocks_attachment_upload() {
        WINDOWS_UIA_COOKIE_NAME
    } else {
        COOKIE_NAME
    }
}

/// 从 Cookie 头解析设备 id；无 / 空值 → None
pub fn extract_device(headers: &axum::http::HeaderMap) -> Option<String> {
    let prefix = format!("{}=", device_cookie_name());
    let raw = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(';'))
        .map(str::trim)
        .find_map(|s| s.strip_prefix(prefix.as_str()))?;
    let v = raw.trim();
    (!v.is_empty()).then(|| v.to_string())
}

/// 一次 gate 存储检查的结论（复审 P0「入口绑库」）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum GateStoreOutcome {
    Ok,
    /// 设备行不存在 / 已吊销 / 超过 TTL。
    Invalid,
}

/// NQ 候选下实际打开的 `main` SQLite 与 `TUVIS_HOME` 不一致：服务端误配。
///
/// 统一 `503`（早于 `/pair/pin` 写入、鉴权续期与业务分流，整库零写）；
/// `injectable:false` 让只读看板消费方把它当作「当前不可注入」而非可用空态。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope"
    )
))]
fn wrong_store_response() -> Response {
    super::api::json_no_store(
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
        serde_json::json!({
            "error": crate::remote::codex_native_queue::NQ_DATA_ROOT_NOT_ISOLATED,
            "reasonCode": crate::remote::codex_native_queue::NQ_DATA_ROOT_NOT_ISOLATED,
            "injectable": false,
        }),
    )
}

/// NQ 候选的最前置门：双开冲突 → 隔离根 → 实际打开 `main` 库绑定。
///
/// 由 nest 内 [`gate`] 与 nest 外裸前缀 `/m/api/v1/` 入口共用（第五轮复审 P0：
/// 裸前缀不能停在固定 403，否则错根/错库在唯一入口上失去
/// `503 nq_data_root_not_isolated` 语义）。三条检查全部早于 `/pair/pin` 放行、
/// 路由白名单、Cookie 解析、查询参数与 `device_valid`/`touch_device`：拒绝时
/// 整库零读零写（含 `remote_devices.last_seen_at`）。非 NQ 候选（普通模式 /
/// UIA 候选单独开启）恒 `None`，不改变既有行为。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope"
    )
))]
pub(crate) fn native_queue_preflight(state: &Arc<RemoteState>) -> Option<Response> {
    use crate::remote::codex_native_queue as nq;
    if !nq::candidate_enabled() {
        return None;
    }
    // T1c-1（复审 P0-2）：NQ + UIA 双开是服务端误配故障，最前置统一 503，
    // 整库零写、零 CLI，绝不退回单候选或普通模式。
    if nq::dual_candidate_conflict() {
        return Some(super::api::json_no_store(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({
                "error": nq::NQ_CANDIDATE_CONFLICT,
                "reasonCode": nq::NQ_CANDIDATE_CONFLICT,
            }),
        ));
    }
    // T1d-1（复审 R3-P0）：根隔离失败（缺失 TUVIS_HOME / 日用根 / 重解析点 /
    // UIA 标记或批准文件）必须 fail-closed 为 503，不得压成「候选不适用」。
    let root = match nq::candidate_data_root_isolated() {
        Ok(root) => root,
        Err(_) => return Some(wrong_store_response()),
    };
    // T1 第四轮复审 P0：根合法但**实际打开的 `main` 库**未绑定该根同样是服务端
    // 误配，统一 503（只做一次短 `with` 取只读绑库结论）。
    if !state
        .store
        .with(|conn| nq::conn_store_bound_to_root(conn, &root))
    {
        return Some(wrong_store_response());
    }
    None
}

/// 家族未编入时的同签名桩（编译期形态，不是运行态判断）。
///
/// 普通 Windows debug/release、非 Windows 里原生队列家族整体不存在，因此
/// **不存在**「候选开启」这回事——恒 `None` 就是精确语义，而不是兜底。
#[cfg(not(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope"
    )
)))]
pub(crate) fn native_queue_preflight(_state: &Arc<RemoteState>) -> Option<Response> {
    None
}

/// 门禁：`/pair/pin` 放行（PIN 即凭据）+ 其余请求必须带有效设备凭据，否则 403。
///
/// **不变量 G1（2026-10-06 零豁免，勿退化）**：任何请求头、来源地址、进程归属
/// **不得参与鉴权判定**。判据只能来自服务端自身状态——**本中间件只查设备表**
/// （配对入口另有服务端侧的速率限制，属 `pin` 模块，不来自请求数据）。
/// 历史上曾有一条「回环 + Host 不在隧道名单 → 免密」的本机豁免：它以**黑名单**
/// 为判据（fail-open），且在 macOS 上没有第二道防线——任何原样透传 Host 的入站
/// 通道都能把它打成免密全读写。该豁免已整块删除；**新增任何通道不需要在此处
/// 新增代码、配置或名单**。
///
/// 路径语义（重要，勿按直觉改）：本中间件由 `server.rs` 作为 **nest("/m/api/v1")
/// 的内层 layer** 挂载，axum 的 nest 会**剥掉前缀**——这里 `req.uri().path()` 看到的是
/// `/pair/pin`、`/sessions`、`/nope`，而**不是** `/m/api/v1/pair/pin`。放行名单必须用
/// 相对路径，写成绝对路径会导致 pair 被 403。
pub async fn gate(State(state): State<Arc<RemoteState>>, req: Request, next: Next) -> Response {
    // 两条 Windows 候选互斥（T4 启动守卫会拒绝双开）。这里若同时开启，原生队列
    // 优先接管候选围栏；旧 UIA 围栏保持原代码路径，只在它单独开启时生效。
    //
    // `native_queue_candidate` 在**编译期**决定是否存在：普通构建里原生队列家族
    // 整体未编入，此时恒 `false`（这是可证明的编译事实，不是运行态探测）。
    #[cfg(all(
        windows,
        debug_assertions,
        any(
            feature = "native-queue-phase1-candidate",
            feature = "native-queue-reader-tests",
            feature = "native-queue-e2e",
            feature = "windows-codex-dev-scope"
        )
    ))]
    let native_queue_candidate = crate::remote::codex_native_queue::candidate_enabled();
    #[cfg(not(all(
        windows,
        debug_assertions,
        any(
            feature = "native-queue-phase1-candidate",
            feature = "native-queue-reader-tests",
            feature = "native-queue-e2e",
            feature = "windows-codex-dev-scope"
        )
    )))]
    let native_queue_candidate = false;
    #[cfg(windows)]
    let candidate =
        crate::remote::codex_uia_scope::blocks_attachment_upload() && !native_queue_candidate;
    // T1c-1（复审 P0-2）/ T1d-1（复审 R3-P0）/ 第五轮复审 P0：NQ 候选的最前置门
    // （双开 → 隔离根 → 实际打开库绑定）与 nest 外的裸前缀 `/m/api/v1/` 入口
    // 共用同一实现；拒绝统一 503、整库零写、零 CLI。
    #[cfg(windows)]
    if let Some(response) = native_queue_preflight(&state) {
        return response;
    }
    // 最小配对状态查询：只读、允许**未批准**的已配对设备通过；设备失效/无凭据
    // 时给结构化 `pairing_invalid`（仍 403），手机可把它与「旧后端无此端点」的
    // 空体 403 区分——普通配对在版本错位时不得因此被误判成吊销。
    // 该路由是新增面，普通模式也使用同一结构化失效体（不改变任何既有路由）。
    let pair_status_route =
        req.method() == axum::http::Method::GET && req.uri().path() == "/pair/status";
    if req.uri().path() == "/pair/pin" && req.method() == axum::http::Method::POST {
        #[cfg(windows)]
        if candidate && crate::remote::codex_uia_scope::candidate_data_root_isolated().is_err() {
            return unauthorized_for(req.uri().path());
        }
        return next.run(req).await; // PIN 即凭据的换 cookie 入口放行
    }
    let path = req.uri().path().to_owned();
    // 状态核对只读，不把后台轮询当成设备续期或在线心跳。
    let read_only_restore_status =
        req.method() == axum::http::Method::GET && path == "/session-open/status";
    // 图2 原请求状态只读核对：同 restore status，不把后台轮询当续期/在线心跳；
    // 设备有效性判定与 403 分诊完全不变。
    let read_only_create_request_status =
        req.method() == axum::http::Method::GET && path == "/session-create/request-status";
    let read_only_status = read_only_restore_status || read_only_create_request_status;
    #[cfg(windows)]
    if native_queue_candidate && !windows_native_queue_route_allowed(req.method(), &path) {
        return unauthorized_for(&path);
    }
    #[cfg(windows)]
    if candidate && !windows_uia_route_allowed(req.method(), &path) {
        return unauthorized_for(&path);
    }
    let Some(device) = extract_device(req.headers()) else {
        if pair_status_route {
            return pairing_invalid_for(&path);
        }
        return unauthorized_for(&path);
    };
    #[cfg(windows)]
    if native_queue_candidate {
        // 只读投影路由（GET /codex/thread*）只放行批准线程 A；agent 也必须是
        // codex（`candidate_scope_allows_session` 已按 NQ 作用域判定）。
        if windows_uia_thread_route(req.uri().path())
            && !windows_uia_thread_query_allowed(req.uri())
        {
            return unauthorized_for(req.uri().path());
        }
        // adapt-status 的查询参数是 camelCase `sessionId`。
        if req.uri().path() == "/codex/adapt-status" {
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct ApprovedAdaptQuery {
                session_id: String,
            }
            let allowed = axum::extract::Query::<ApprovedAdaptQuery>::try_from_uri(req.uri())
                .ok()
                .is_some_and(|axum::extract::Query(query)| {
                    super::api::candidate_scope_allows_session("codex", &query.session_id)
                });
            if !allowed {
                return unauthorized_for(req.uri().path());
            }
        }
    }
    #[cfg(windows)]
    if candidate {
        // 只读投影路由（GET /codex/thread*）只放行 A/B 原线程：请求里的
        // `session_id` 必须同时通过候选读取作用域与 UIA 两条批准线程。
        // 未批准设备/其他线程仍由下方 approved 判定或这里直接拒绝。
        if windows_uia_thread_route(req.uri().path())
            && !windows_uia_thread_query_allowed(req.uri())
        {
            return unauthorized_for(req.uri().path());
        }
        // adapt-status 的查询参数是 camelCase `sessionId`（与 thread 族不同）。
        if req.uri().path() == "/codex/adapt-status" {
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct ApprovedAdaptQuery {
                session_id: String,
            }
            let allowed = axum::extract::Query::<ApprovedAdaptQuery>::try_from_uri(req.uri())
                .ok()
                .is_some_and(|axum::extract::Query(query)| {
                    super::api::candidate_scope_allows_session("codex", &query.session_id)
                });
            if !allowed {
                return unauthorized_for(req.uri().path());
            }
        }
    }
    let now = chrono::Utc::now().timestamp_millis();
    // 候选「已配对、待本机批准」与「设备失效」必须可区分（T1 1.1/T2 2.1）：
    // 先验设备行是否存在且有效，再判本机批准身份。设备失效仍是原空体 403
    // （状态查询路由给结构化 `pairing_invalid`）；有效但未批准的业务路由返回
    // 结构化 403（`uia_device_pending_approval` / `nq_device_pending_approval`），
    // 唯一例外是 GET /pair/status——它只读该设备自身的等待状态，不取业务数据。
    #[cfg(all(
        windows,
        debug_assertions,
        any(
            feature = "native-queue-phase1-candidate",
            feature = "native-queue-reader-tests",
            feature = "native-queue-e2e",
            feature = "windows-codex-dev-scope"
        )
    ))]
    let approved = if native_queue_candidate {
        pair_status_route
            || crate::remote::codex_native_queue::approved_device().as_deref()
                == Some(device.as_str())
    } else {
        !candidate
            || pair_status_route
            || crate::remote::codex_uia_scope::approved_device().as_deref() == Some(device.as_str())
    };
    #[cfg(all(
        windows,
        not(all(
            windows,
            debug_assertions,
            any(
                feature = "native-queue-phase1-candidate",
                feature = "native-queue-reader-tests",
                feature = "native-queue-e2e",
                feature = "windows-codex-dev-scope"
            )
        ))
    ))]
    let approved = !candidate
        || pair_status_route
        || crate::remote::codex_uia_scope::approved_device().as_deref() == Some(device.as_str());
    #[cfg(not(windows))]
    let approved = true;
    // 有效判定与滑动续期合并进**同一个** with 闭包（`with` 持锁不可重入，且两段之间
    // 存在 revoke 插入的 TOCTOU 窗口）。待批准的设备不因业务路由尝试而续期；
    // /pair/status 是合法在线信号，照常续期。
    //
    // NQ 候选的「实际打开的 main 库绑定隔离根」已在最前置分支经**一次**短 `with`
    // 判定并提前 503（库不匹配时连 `last_seen_at` 都不会续期）。
    #[cfg(windows)]
    let defer_touch =
        native_queue_candidate && matches!(path.as_str(), "/session-send" | "/codex/action");
    #[cfg(not(windows))]
    let defer_touch = false;
    // 三态判定（503 统一）：Ok(true)=有效且续期、Ok(false)=确定撤权/无行 → 403、
    // Err(_)=SQLite 锁忙/查询失败 → 503 OC_READ_BUSY，**绝不折成 403**。
    let checked = state.store.with(
        |c| match crate::remote::pairing::device_valid_checked(c, &device, now) {
            Ok(true) => {
                if approved && !defer_touch && !read_only_status {
                    crate::remote::pairing::touch_device(c, &device, now);
                }
                Ok(true)
            }
            Ok(false) => Ok(false),
            Err(error) => Err(error),
        },
    );
    match checked {
        Ok(true) => {
            #[cfg(windows)]
            if !approved {
                return pending_approval_for(&path, native_queue_candidate);
            }
            if !read_only_status {
                crate::remote::note_api_request();
            }
            let dsh_action = path.starts_with("/dsh/action/");
            let mut response = next.run(req).await;
            if dsh_action {
                response.headers_mut().insert(
                    axum::http::header::CACHE_CONTROL,
                    axum::http::HeaderValue::from_static("no-store"),
                );
            }
            response
        }
        Ok(false) => {
            if pair_status_route {
                return pairing_invalid_for(&path);
            }
            unauthorized_for(&path)
        }
        Err(_) => super::api::json_no_store(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({"error":"OC_READ_BUSY"}),
        ),
    }
}

/// Windows 原生队列候选模式放行的 GET/POST 路由（相对 nest 前缀的路径）。
///
/// 与契约 §3.1 精确一致：只允许只读看板/配对状态/原 A 卡投影与 `POST /session-send`
/// （`POST /pair/pin` 在更早的换 cookie 分支已放行）。其余写端点一律 403。
/// `/codex/thread*` 与 `/codex/adapt-status` 的线程参数由调用方收窄到批准线程 A。
#[cfg(windows)]
fn windows_native_queue_route_allowed(method: &axum::http::Method, path: &str) -> bool {
    use axum::http::Method;
    match *method {
        Method::GET => matches!(
            path,
            "/sessions"
                | "/host"
                | "/ui-config"
                | "/channel"
                | "/events"
                | "/session-messages"
                | "/session-send-info"
                | "/pair/status"
                | "/codex/action"
                | "/codex/adapt-status"
                | "/codex/thread"
                | "/codex/thread/messages"
                | "/codex/thread/events"
        ),
        Method::POST => path == "/session-send",
        _ => false,
    }
}

/// UIA 候选模式下放行的 GET/POST 路由（相对 nest 前缀的路径；行为逐字保留）。
#[cfg(windows)]
fn windows_uia_route_allowed(method: &axum::http::Method, path: &str) -> bool {
    use axum::http::Method;
    match *method {
        Method::GET => matches!(
            path,
            "/sessions"
                | "/host"
                | "/ui-config"
                | "/channel"
                | "/events"
                | "/session-messages"
                | "/session-send-info"
                | "/pair/status"
                | "/codex/action"
                | "/codex/adapt-status"
                | "/codex/thread"
                | "/codex/thread/messages"
                | "/codex/thread/events"
        ),
        Method::POST => path == "/session-send",
        _ => false,
    }
}

/// 是否需要把请求里的 `session_id` 收窄到候选批准的两条原线程。
#[cfg(windows)]
fn windows_uia_thread_route(path: &str) -> bool {
    matches!(
        path,
        "/codex/thread" | "/codex/thread/messages" | "/codex/thread/events"
    )
}

/// thread 族的查询参数是 snake_case `session_id`（历史分页还带 history_token /
/// before_id / limit——这里只取 session_id，其余字段忽略）。
#[cfg(windows)]
fn windows_uia_thread_query_allowed(uri: &axum::http::Uri) -> bool {
    #[derive(serde::Deserialize)]
    struct ThreadSessionQuery {
        session_id: Option<String>,
    }
    let session_id = axum::extract::Query::<ThreadSessionQuery>::try_from_uri(uri)
        .ok()
        .and_then(|axum::extract::Query(query)| query.session_id)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    session_id
        .is_some_and(|session_id| super::api::candidate_scope_allows_session("codex", &session_id))
}

/// 候选「已配对待本机批准」的结构化拒绝：只暴露该设备自身的等待状态与宿主标识，
/// 不含 A/B、会话数据或票据。普通未授权仍走 [`unauthorized`] 的空体 403。
#[cfg(windows)]
fn pending_approval_for(path: &str, native_queue_candidate: bool) -> Response {
    #[cfg(all(
        windows,
        debug_assertions,
        any(
            feature = "native-queue-phase1-candidate",
            feature = "native-queue-reader-tests",
            feature = "native-queue-e2e",
            feature = "windows-codex-dev-scope"
        )
    ))]
    let (error, host_id) = if native_queue_candidate {
        (
            crate::remote::codex_native_queue::NQ_DEVICE_PENDING_APPROVAL,
            crate::remote::codex_native_queue::HOST_ID,
        )
    } else {
        (
            "uia_device_pending_approval",
            super::codex_uia_scope::HOST_ID,
        )
    };
    // 家族未编入时 `native_queue_candidate` 恒 false；这里不再引用 NQ 常量。
    #[cfg(not(all(
        windows,
        debug_assertions,
        any(
            feature = "native-queue-phase1-candidate",
            feature = "native-queue-reader-tests",
            feature = "native-queue-e2e",
            feature = "windows-codex-dev-scope"
        )
    )))]
    let (error, host_id) = {
        let _ = native_queue_candidate;
        ("uia_device_pending_approval", super::codex_uia_scope::HOST_ID)
    };
    let mut response = super::api::json_no_store(
        axum::http::StatusCode::FORBIDDEN,
        serde_json::json!({
            "error": error,
            "hostId": host_id,
        }),
    );
    if path.starts_with("/dsh/action/") {
        response.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        );
    }
    response
}

/// 状态查询路由的设备失效拒绝：403 + 通用 `pairing_invalid`（不区分未配对/
/// 未知/已吊销，不泄露设备是否存在）。与业务面 gate 的空体 403 分开——手机只有
/// 收到本响应才清除配对状态；旧后端对未知路径的空体 403 会被判为「不支持」。
fn pairing_invalid_for(path: &str) -> Response {
    let mut response = super::api::json_no_store(
        axum::http::StatusCode::FORBIDDEN,
        serde_json::json!({ "error": "pairing_invalid" }),
    );
    if path.starts_with("/dsh/action/") {
        response.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        );
    }
    response
}

fn unauthorized_for(path: &str) -> Response {
    if path == "/session-attachment" {
        return super::api::json_no_store(
            axum::http::StatusCode::FORBIDDEN,
            serde_json::json!({"error":"forbidden"}),
        );
    }
    let mut response = unauthorized();
    if path.starts_with("/dsh/action/") {
        response.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        );
    }
    response
}

/// 统一拒绝响应：403 且响应体为空——不泄露"未配对 / 设备失效"的区分。
/// E8（B3 计划）：auth gate 拒绝面同样 no-store——gate 在 nest 层早退，
/// route 级 no-store layer 不经过此处，必须在响应上显式加盖（R4
/// e8_auth_failures_carry_no_store 缺陷修复：gated 端点 403 曾可被中间层缓存）。
fn unauthorized() -> Response {
    (
        axum::http::StatusCode::FORBIDDEN,
        [(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        )],
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::IpAddr;

    /// Host 归一：小写 + 剥端口；空白 trim
    #[test]
    fn normalize_host_lowercases_and_strips_port() {
        assert_eq!(normalize_host("Mam.Example.COM:9420"), "mam.example.com");
        assert_eq!(normalize_host("mam.example.com"), "mam.example.com");
        assert_eq!(normalize_host("  LocalHost:80 "), "localhost");
        assert_eq!(normalize_host(""), "");
    }

    /// via 四分支（装饰字段，§C1 起四值）：quick 命中 → quick；named 命中 → named；
    /// tailscale 机器域名命中 → tailscale；其余（含空 Host）→ lan。
    /// **不再有 local 分支**（本机不是通道，2026-10-06 §G3）。
    #[test]
    fn classify_via_four_branches() {
        let quick = vec!["q-test.trycloudflare.com".to_string()];
        let named = vec!["mam.example.com".to_string()];
        let ts = vec!["JarvisMac-Mini.example-tailnet.ts.net".to_string()];
        assert_eq!(
            classify_via("q-test.trycloudflare.com", &quick, &named, &ts),
            "quick"
        );
        assert_eq!(
            classify_via("mam.example.com:443", &quick, &named, &ts),
            "named",
            "带端口归一后匹配"
        );
        assert_eq!(
            classify_via("jarvismac-mini.example-tailnet.ts.net", &quick, &named, &ts),
            "tailscale",
            "机器域名命中第四分支（大小写归一后匹配）"
        );
        assert_eq!(
            classify_via("其他机器.example-tailnet.ts.net", &quick, &named, &ts),
            "lan",
            "同尾网的其他机器不在名单 → lan（只认登记过的本机名）"
        );
        assert_eq!(classify_via("192.168.1.9:9420", &quick, &named, &ts), "lan");
        assert_eq!(
            classify_via("", &quick, &named, &ts),
            "lan",
            "空 Host → lan"
        );
        assert_eq!(
            classify_via("localhost:9420", &quick, &named, &ts),
            "lan",
            "本机形态不再是 local"
        );
    }

    /// 请求头夹具
    fn headers(pairs: &[(&str, &str)]) -> axum::http::HeaderMap {
        let mut h = axum::http::HeaderMap::new();
        for (k, v) in pairs {
            h.insert(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                axum::http::HeaderValue::from_str(v).unwrap(),
            );
        }
        h
    }

    /// 声明表夹具：走**生产同一构造点** `cloudflare_rate_channels`（防"测试声明的"
    /// 与"生产声明的"漂移）
    fn cf_channels(quick: &[&str], named: &[&str]) -> Vec<RateBucketChannel> {
        cloudflare_rate_channels(
            quick.iter().map(|s| s.to_string()).collect(),
            named.iter().map(|s| s.to_string()).collect(),
        )
    }

    /// 分桶键真值表（安全关键，逐档锁定）：**声明表驱动的信任边界**（§G5，评审 A-I2）。
    /// 实测依据（2026-10-06，经 quick tunnel 回显全部请求头）：伪造 `CF-Connecting-IP`
    /// → 边缘 403；`X-Forwarded-For` 真实值被追加在后；`True-Client-IP` 原样透传
    /// （可伪造）；`X-Real-IP` 被边缘丢弃。
    #[test]
    fn rate_bucket_key_truth_table() {
        use crate::remote::pin::GLOBAL_BUCKET;
        let ts_host = "jarvismac-mini.example-tailnet.ts.net";
        let channels = cf_channels(&["mam-test.trycloudflare.com"], &["mam.example.com"]);
        let lb: IpAddr = "127.0.0.1".parse().unwrap();
        let lan: IpAddr = "192.168.1.9".parse().unwrap();
        let cf = headers(&[("cf-connecting-ip", "1.2.3.4")]);

        // ① 非回环 → 一律来源地址（真实不可伪造），与头、与声明表无关
        assert_eq!(
            rate_bucket_key(lan, "mam-test.trycloudflare.com", &cf, &channels),
            "192.168.1.9"
        );
        assert_eq!(
            rate_bucket_key(lan, "evil.example.com", &cf, &[]),
            "192.168.1.9",
            "非回环连空声明表都不影响（来源地址本身可证）"
        );
        // ② 回环 + 已声明通道 + 该通道声明的权威头 → 头值（quick / named 两路等价）
        assert_eq!(
            rate_bucket_key(lb, "mam-test.trycloudflare.com", &cf, &channels),
            "1.2.3.4"
        );
        assert_eq!(
            rate_bucket_key(lb, "mam.example.com:443", &cf, &channels),
            "1.2.3.4",
            "带端口归一后命中 named 声明"
        );
        // ③ **未声明的通道**（tailscale Funnel：无 CF 边缘背书，同名头可被任意伪造）
        //    → 全局桶。变异锚点：把 tailscale 并进声明表、或改成"Host 不在名单也信头"，
        //    本档必红（2026-10-06 实测：Funnel 上同名头可任意伪造）。
        assert_eq!(
            rate_bucket_key(lb, ts_host, &cf, &channels),
            GLOBAL_BUCKET,
            "未声明通道一律回落全局桶（结构性事实，不靠注释纪律）"
        );
        // ④ 声明命中但权威头缺失 / 空白 → 全局桶（fail-closed）
        assert_eq!(
            rate_bucket_key(lb, "mam-test.trycloudflare.com", &headers(&[]), &channels),
            GLOBAL_BUCKET
        );
        assert_eq!(
            rate_bucket_key(
                lb,
                "mam-test.trycloudflare.com",
                &headers(&[("cf-connecting-ip", "   ")]),
                &channels
            ),
            GLOBAL_BUCKET,
            "空白头不采信"
        );
        // ⑤ 空声明表（快照不可信 / 未接线）→ 全局桶
        assert_eq!(
            rate_bucket_key(lb, "mam-test.trycloudflare.com", &cf, &[]),
            GLOBAL_BUCKET
        );
        // ⑥ Host 不命中任何声明（含空 Host）→ 全局桶（直连域名 + 同机反代即此类）
        assert_eq!(
            rate_bucket_key(lb, "evil.example.com", &cf, &channels),
            GLOBAL_BUCKET
        );
        assert_eq!(rate_bucket_key(lb, "", &cf, &channels), GLOBAL_BUCKET);
        // ⑦ **绝不**采信可伪造的 True-Client-IP、**绝不**裸信 X-Forwarded-For：
        //    声明表里没有它们 → 全局桶（勿"顺手支持一下"）
        let bad = headers(&[
            ("true-client-ip", "9.9.9.9"),
            ("x-forwarded-for", "5.6.7.8"),
        ]);
        assert_eq!(
            rate_bucket_key(lb, "mam-test.trycloudflare.com", &bad, &channels),
            GLOBAL_BUCKET
        );
        // ⑧ 声明驱动（不是硬编码 cf-connecting-ip）：通道声明谁，才信谁——
        //    证明"权威头按通道静态声明"这一结构真的生效
        let custom = vec![RateBucketChannel {
            name: "custom",
            hosts: vec!["mam.internal".to_string()],
            authoritative_header: "x-forwarded-for",
        }];
        assert_eq!(
            rate_bucket_key(lb, "mam.internal", &bad, &custom),
            "5.6.7.8",
            "通道声明的权威头才被取用"
        );
    }

    /// 生产声明表（`cloudflare_rate_channels`）恒为 quick / named 两路、权威头恒为实测
    /// 背书的 `CF-Connecting-IP`——**这就是"通道→权威头"的唯一声明处**（评审 A-I2）：
    /// 新通道接入必须显式改这里并附实测证据，未改即**结构性**回落全局桶。
    #[test]
    fn cloudflare_rate_channels_declare_only_measured_channels() {
        let chans = cf_channels(&["q.trycloudflare.com"], &["mam.example.com"]);
        assert_eq!(
            chans.len(),
            2,
            "只有 Cloudflare 系两路进表（tailscale 不在其列）"
        );
        assert_eq!(chans[0].name, "quick");
        assert_eq!(chans[0].hosts, vec!["q.trycloudflare.com".to_string()]);
        assert_eq!(chans[1].name, "named");
        for c in &chans {
            assert_eq!(c.authoritative_header, CF_AUTHORITATIVE_HEADER);
        }
        assert_eq!(
            CF_AUTHORITATIVE_HEADER, "cf-connecting-ip",
            "实测唯一可信：伪造即被 Cloudflare 边缘 403"
        );
        // 域名清单为空也仍是两路声明（空名单 ⇒ 不命中任何 Host，fail-closed）
        assert_eq!(cf_channels(&[], &[]).len(), 2);
    }

    /// 展示/指纹来源（评审 A-M3）：与分桶键**分开推导**——可证 → 权威头值
    /// （§G5 要求"来源记录能区分公网来源"）；不可证 → **真实 TCP 对端地址**。
    /// **永不含内部哨兵**（GLOBAL_BUCKET 含 NUL，写进 remote_devices.origin_ip 是内部
    /// 状态外泄；它也不是来源地址）。
    #[test]
    fn display_origin_never_leaks_the_global_sentinel() {
        use crate::remote::pin::GLOBAL_BUCKET;
        let channels = cf_channels(&["mam-test.trycloudflare.com"], &[]);
        let lb: IpAddr = "127.0.0.1".parse().unwrap();
        let lan: IpAddr = "192.168.1.9".parse().unwrap();
        let cf = headers(&[("cf-connecting-ip", "1.2.3.4")]);
        // 可证（回环 + 已声明通道 + 权威头）→ 权威头值：来源记录恢复区分度（§G5）
        assert_eq!(
            display_origin(lb, "mam-test.trycloudflare.com", &cf, &channels),
            "1.2.3.4"
        );
        // 非回环 → 对端地址（真实不可伪造，不看头）
        assert_eq!(
            display_origin(lan, "mam-test.trycloudflare.com", &cf, &channels),
            "192.168.1.9"
        );
        // 不可证三形态 → 真实对端地址，且与分桶键（哨兵）**不同值**
        for (host, hs, why) in [
            ("mam-test.trycloudflare.com", headers(&[]), "权威头缺失"),
            ("evil.example.com", cf.clone(), "Host 不命中声明"),
            (
                "jarvismac-mini.example-tailnet.ts.net",
                cf.clone(),
                "未声明通道",
            ),
        ] {
            let bucket = rate_bucket_key(lb, host, &hs, &channels);
            let shown = display_origin(lb, host, &hs, &channels);
            assert_eq!(bucket, GLOBAL_BUCKET, "{why}：分桶键回落全局桶");
            assert_eq!(shown, "127.0.0.1", "{why}：展示来源 = 真实对端地址");
            assert_ne!(shown, GLOBAL_BUCKET, "{why}：展示来源不得是内部哨兵");
            assert!(!shown.contains('\u{0}'), "{why}：展示来源绝不含 NUL");
        }
    }
}
