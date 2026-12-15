// axum 组装：/m 静态（rust-embed，Task 7 已装配）+ /m/api/v1/* + gate
//
// 结构契约（评审 Important 1 修复后，勿退化）：
// - API 一律走 `nest("/m/api/v1", api_router)`；gate 是**内层 layer**，覆盖该 nest 下
//   现在与将来注册的所有路由（含内层 fallback）——结构性生效，不依赖 `Router::layer`
//   的「只包裹此前注册的路由」这一顺序陷阱（评审判定的未来绕过：在已 layer 的 Router 上
//   后加 `.fallback()` 会替换掉被 gate 包裹的默认 fallback，未知 API 路径随之裸奔）；
// - 内层 fallback 直接 403：`/m/api/v1/*` 的未知路径不留裸路径，Task 7 追加的顶层
//   静态 fallback 追不进来；
// - 外层 Router 只负责静态侧：Task 7 在其上追加 `.route("/m", ...)` 与顶层
//   fallback（/m/* 静态资产由该 fallback 的路径分流伺服，没有独立的 /m/assets/*
//   路由），均**不应**经过 gate（配对页必须无 cookie 可加载）；
// - 内层 gate 看到的 path 已被 nest 剥掉前缀（`/pair` 而非 `/m/api/v1/pair`），
//   放行名单必须写相对路径，详见 gate.rs。

use axum::{
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use std::sync::{Arc, Mutex};

use super::api;

// ============================================================
// /m 静态伺服（Task 7）：rust-embed 嵌入 dist-mobile 构建产物
// ============================================================

/// rust-embed 嵌入 `../dist-mobile/`（相对 src-tauri/，即仓库根的移动端产物目录）。
/// 构建顺序铁律：release 下产物在**编译期**打进二进制，debug 下 `get()` 每次**从磁盘直读**
/// （crate 默认行为，便于 tauri:dev 迭代移动端产物而免重编 Rust）——
/// 因此任何 `cargo check/test/build` 之前必须先 `pnpm build:mobile`，否则入口 404。
#[derive(rust_embed::RustEmbed)]
#[folder = "../dist-mobile/"]
// dist-mobile/.gitkeep 是入库占位文件（构建时由 publicDir 拷贝自动恢复，非伺服资产）：
// exclude 防止它被 rust-embed 嵌进二进制 / 被静态伺服（include-exclude feature 即为此开启）
#[exclude = ".gitkeep"]
struct MobileAssets;

/// SPA 入口文件。控制者裁决（2026-09-14）：`vite build` 对 `mobile.html` 入口产出的就是
/// `dist-mobile/mobile.html`（`rollupOptions.input` 键名改不了 HTML 输出名，Task 5 实测）——
/// 简报原稿的 `serve_asset("index.html")` 会 404，故 /m 与各处回落统一伺服 mobile.html
const MOBILE_ENTRY: &str = "mobile.html";

/// §C3 可达性探针的 **兔维斯 特征头**（B-I6）：看板入口响应写入，tailscale 探针读取。
/// 为什么需要它：探针原口径「拿到任意 HTTP 响应即算通」挡不住 TUN / 透明重定向式 MITM
/// ——用户把自签 CA 装进系统信任库后 TLS 仍"成功"，拦截页被读成「已验证」（§C3 残余风险）。
/// 写入点唯一（本文件的 `entry_response`），读取点唯一（`tailscale::probe_http`），
/// 值与本常量同处定义，改一处必然牵动另一处（`board_entry_carries_reach_marker_for_tailscale_probe`
/// 在服务侧锁死其在场）。
/// **诚实边界**：这不是鉴权也不是密码学证明——知道特征值的 MITM 仍可伪造；它的定位是
/// 「廉价判据」：把「任意响应」收紧为「带 兔维斯 特征」，挡掉最常见的透明错误页
pub(crate) const MAM_REACH_HEADER: &str = "x-tuvis-reach";
/// 特征头的值（版本化 token：语义变更时同步改，两侧由编译期常量约束）
pub(crate) const MAM_REACH_VALUE: &str = "board-1";

/// 入口 HTML 响应（/m 精确命中与 /m/* 未命中回落共用）。
/// 抽成非 async 纯函数的原因：若 serve_asset 未命中分支直接 `mobile_index().await`，
/// 会构成相互递归的 async fn（编译不过；且 dist-mobile 未构建时无限循环）。
/// 产物缺失（未跑 pnpm build:mobile）→ 404 显式失败，不挂死
fn entry_response() -> Response {
    match MobileAssets::get(MOBILE_ENTRY) {
        Some(f) => (
            [
                (axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8"),
                // §C3（B-I6）：兔维斯 特征头——tailscale 可达性探针据此判定「是 兔维斯 答的」。
                // 只在**真的伺服了看板入口**时写：产物缺失（404 分支）不带特征
                (
                    axum::http::HeaderName::from_static(MAM_REACH_HEADER),
                    MAM_REACH_VALUE,
                ),
            ],
            f.data,
        )
            .into_response(),
        None => (
            axum::http::StatusCode::NOT_FOUND,
            "mobile assets missing (run `pnpm build:mobile` first)",
        )
            .into_response(),
    }
}

/// 按扩展名给 MIME：简报清单（js/css/png/json/html）+ 补充（svg=manifest/图标可能引用；
/// webmanifest=若产物出现 PWA manifest 的 .webmanifest 形态）。
/// 未知扩展回落 `application/octet-stream`（选型：二进制下载语义，而非简报默认的
/// text/html——把任意未知内容误标成 HTML 会放大注入面）
fn mime_for(path: &str) -> &'static str {
    match path.rsplit('.').next() {
        Some("js") => "text/javascript",
        Some("css") => "text/css",
        Some("png") => "image/png",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("webmanifest") => "application/manifest+json",
        Some("html") => "text/html; charset=utf-8",
        _ => "application/octet-stream",
    }
}

async fn serve_asset(path: &str) -> Response {
    match MobileAssets::get(path) {
        Some(f) => ([(axum::http::header::CONTENT_TYPE, mime_for(path))], f.data).into_response(),
        // SPA 兜底（控制者裁决 1）：/m/<path> 未命中回落入口 HTML——移动端单页 hash 路由，
        // 刷新/直达任意路径都必须能拿到壳页面
        None => entry_response(),
    }
}

/// 顶层静态 fallback 的路径分流（控制者裁决 2，勿退化）：
/// - 非 `/m` 前缀 → 404（根路径与移动看板无关，不给静态兜底）；
/// - `/m/` 尾斜杠与 `/m`（理论上被 route 收口，防御性兜底）→ 入口 HTML；
/// - `/m/api` 裸前缀与 `/m/api/*`（含未知版本前缀如 `/m/api/v2/*`）→ 403：这是
///   「所有 `/m/api/*` 过 gate（403）」安全不变量的**字面收口**（终审 2026-09-14）——
///   这些路径不匹配 nest 的 catch-all（matchit `{*rest}` 要求至少一个非空段，且裸
///   前缀 `/m/api` 连尾斜杠都没有），否则会落到下方 `serve_asset` 的 SPA 回落返回
///   200 入口 HTML，字面违反不变量。`/m/api/v1/` 精确变体另有 router() 上的显式
///   收口条（结构层保证，见其注释）；
/// - `/m/<path>` → `serve_asset(path)`，未命中回落入口 HTML。
///
/// 注意：`/m/api/v1/<已知或未知子路径>` 永远到不了这里——nest 内层 fallback 先 403
/// （结构隔离，见 router()/api_router 注释与 task7_static_routes_* 测试）
async fn static_fallback(uri: axum::http::Uri) -> Response {
    let path = uri.path();
    if path == "/m" || path == "/m/" {
        return entry_response();
    }
    // 「所有 /m/api/* 过 gate」的字面收口：裸前缀 / 尾斜杠 / 未知版本前缀一律 403
    // （须在 serve_asset 的 SPA 回落之前判定，否则 200 静态内容顶替 gate）
    if path == "/m/api" || path.starts_with("/m/api/") {
        return axum::http::StatusCode::FORBIDDEN.into_response();
    }
    match path.strip_prefix("/m/") {
        Some(rest) => serve_asset(rest).await,
        None => (axum::http::StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

/// `/m/api/v1/`（裸前缀 + 尾斜杠）入口：nest catch-all 不匹配它，故显式收口。
///
/// 普通模式与 UIA 候选保持固定 403（零写、零库读）。NQ 候选下先复用 `gate`
/// 的**同一**最前置门（双开冲突 → 隔离根 → 实际打开库绑定）：错根/错库与其它
/// `/m/api/v1/*` 路由一致返回 `503 nq_data_root_not_isolated`；合法根 + 正确库
/// 时仍是无凭据 403（不引入 Cookie 放行，未授权语义不变）。第五轮复审 P0。
async fn bare_api_prefix_entry(
    axum::extract::State(_state): axum::extract::State<Arc<RemoteState>>,
) -> Response {
    #[cfg(windows)]
    if let Some(response) = super::gate::native_queue_preflight(&_state) {
        return response;
    }
    axum::http::StatusCode::FORBIDDEN.into_response()
}

/// /m 入口（配对页/看板壳）。产物文件是 mobile.html（见 MOBILE_ENTRY 注释）
async fn mobile_index() -> Response {
    entry_response()
}

/// 活跃连接句柄表（clippy::type_complexity 门禁适配：复杂类型抽别名，语义同原稿内联形）
type DeviceConns = std::collections::HashMap<String, Vec<(u64, tokio::sync::oneshot::Sender<()>)>>;
type DshConsoleUpstreamSource = dyn Fn(
        &str,
    ) -> Result<
        crate::remote::console_upstream::ConsoleUpstream,
        crate::services::dsh_control::error::DshError,
    > + Send
    + Sync;

/// 活跃 SSE 连接计数（Task 4 评审修订）：扫描线程的「远控在线」口径只需一个全局布尔，
/// **不得**为它解引用 `remote::STATE`——那会在扫描线程上首次触发 DeviceStore /
/// CodexControlHub / CreateTaskHub 的惰性装配（Windows 上 `CodexControlHub::production`
/// 还要做一次 sysinfo 枚举 + AppxManifest 读盘），且 STATE 初始化若 panic 会把 Lazy
/// 永久污染，让在线判定此后每次调用都 panic。计数与 [`SseRegistry`] 的增删**一一对应**
/// （register +1；仅实际移除的条目 -1），故恒不小于 0。
static SSE_CONNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// 是否存在任一活跃 SSE 连接（纯原子读：不加锁、不触任何 Lazy）。
/// 在线口径的消费方见 `remote::is_online_now`（扫描线程每个档位读一次）
pub fn any_connection() -> bool {
    SSE_CONNS.load(std::sync::atomic::Ordering::SeqCst) > 0
}

/// 计数递减（**防下溢**）：只对真实移除的条数调用；即便将来出现配对失衡，
/// `saturating_sub` 也只会把计数压在 0——回绕成巨值会让在线口径永久为真、节奏永不降档
fn release_connections(n: usize) {
    if n == 0 {
        return;
    }
    // 与连接预算采用同一 CAS 模式，兼容尚未提供 try_update 的 Rust 版本。
    let mut current = SSE_CONNS.load(std::sync::atomic::Ordering::SeqCst);
    loop {
        match SSE_CONNS.compare_exchange(
            current,
            current.saturating_sub(n),
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        ) {
            Ok(_) => return,
            Err(observed) => current = observed,
        }
    }
}

/// SSE 连接注册表（M4 T0a）：device_id → 活跃连接句柄表。
/// 断连语义：吊销/停止时对目标设备的全部连接发 oneshot 关闭信号，
/// SSE 流的 `take_until` 收到信号即终止 → axum 关闭该 HTTP 连接；
/// 自然断开（客户端关页）由 [`SseConnGuard`] 的 Drop 反注册
/// （R6 起 CleanupStream 只持有守卫，不再自带 Drop 反注册）。
/// 锁粒度：单 Mutex 短临界区（register/unregister/disconnect 均无 IO），
/// 不与 store/pairing 锁嵌套（锁序红线：registry 永远最后进最先出）。
#[derive(Default)]
pub struct SseRegistry {
    inner: std::sync::Mutex<DeviceConns>,
    next_id: std::sync::atomic::AtomicU64,
}

impl SseRegistry {
    /// 注册一条连接：返回 (连接 id, 关闭信号接收端)。
    /// 返回的 Receiver 在 disconnect_device/disconnect_all 或 Sender 被 drop 时给出信号
    pub fn register(&self, device: &str) -> (u64, tokio::sync::oneshot::Receiver<()>) {
        let id = self
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (tx, rx) = tokio::sync::oneshot::channel();
        {
            // 插入条目与在线计数 +1 必须在**同一临界区**内完成：若先释放注册表锁再计数，
            // 并发的 disconnect_*（或紧随其后的自然断开）可能在计数还是 0 时就递减
            // （saturating 到 0），随后本次 +1 把计数留在 1 而注册表里已无对应条目，
            // unregister 无从修复 → any_connection() 永久为真、节奏永不降档。
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.entry(device.to_string()).or_default().push((id, tx));
            // 在线计数 +1（与下表条目严格配对；读侧 server::any_connection）
            SSE_CONNS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        (id, rx)
    }

    /// 自然断开反注册（幂等：未知 id 静默忽略）。
    /// 写法适配（clippy::option_map_unit_fn 门禁）：原稿 `.map(|v| …)` 改 `if let`，语义不变。
    /// **只有真的摘掉了一条**才递减在线计数（重复 Drop / 未知 id 不得多减）
    pub fn unregister(&self, device: &str, id: u64) {
        // 摘除与计数递减同持一把锁：先减后放锁会给并发 register 留下「条目已无、计数未减」的窗口
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let removed = match guard.get_mut(device) {
            Some(v) => {
                let before = v.len();
                v.retain(|(i, _)| *i != id);
                before - v.len()
            }
            None => 0,
        };
        release_connections(removed);
    }

    /// 断开指定设备的全部连接，返回断开数
    pub fn disconnect_device(&self, device: &str) -> usize {
        // 移除与计数递减同持一把锁（避免释放锁后、减计数前与 register 交错的计数漂移）
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let removed = guard
            .remove(device)
            .map(|v| {
                // 编译适配（oneshot::Sender::send 消费 self，不能按引用迭代 send）：
                // 先取长度，再按值迭代逐个 send
                let n = v.len();
                for (_, tx) in v {
                    let _ = tx.send(());
                }
                n
            })
            .unwrap_or(0);
        release_connections(removed);
        removed
    }

    /// 断开全部设备连接（停止远程 / 全部吊销），返回断开数
    pub fn disconnect_all(&self) -> usize {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let n: usize = map.values().map(Vec::len).sum();
        // 编译适配（send 消费 Sender，需持所有权迭代）：drain 等价于原稿的
        // 「逐个 send 后 map.clear()」
        for (_, v) in map.drain() {
            for (_, tx) in v {
                let _ = tx.send(());
            }
        }
        // drain 与计数递减同持一把锁（guard 在本行之后才随函数返回释放）
        release_connections(n);
        n
    }

    /// 该设备是否存在活跃连接（Task 7 花名册在线口径数据源）
    pub fn has(&self, device: &str) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(device)
            .is_some_and(|v| !v.is_empty())
    }
}

/// 自然断开清理包装：axum drop SSE 流时反注册注册表项（不留陈旧句柄泄漏）。
/// R6：反注册语义下沉到 [`SseConnGuard`]（Drop 即反注册），本包装只负责持有守卫。
pub(crate) struct CleanupStream<S> {
    pub(crate) inner: S,
    /// Drop 即反注册；正常建流后由本流持有，连接结束才释放
    pub(crate) _conn: SseConnGuard,
}
impl<S: futures::Stream> futures::Stream for CleanupStream<S> {
    type Item = S::Item;
    fn poll_next(
        // 编译适配（unused_mut，-D warnings 门禁）：map_unchecked_mut 按值消费 self，
        // 绑定无需 mut
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        // Safety: 无 Unpin 约束需求经字段投影转发（inner 已被 take_until 包装为 Unpin 流链）
        unsafe { self.map_unchecked_mut(|s| &mut s.inner).poll_next(cx) }
    }
}

/// SSE 连接守卫（R6）：register 即持有，Drop 即反注册。
///
/// 在事件 handler 中应于 `watcher_tx.subscribe()` 之后、快照 await **之前**创建：
/// - 握手期客户端断开 → handler future 被 drop → 守卫 Drop → 反注册（不泄漏计数）；
/// - 快照等待期间 disconnect_all/吊销 → 守卫已在注册表里，能收到关闭信号（无吊销窗口）；
/// - 正常建流后守卫移入 [`CleanupStream`]，连接生命周期结束才反注册。
pub(crate) struct SseConnGuard {
    registry: std::sync::Arc<SseRegistry>,
    device: String,
    id: u64,
}

impl SseConnGuard {
    /// 注册一条连接：返回 (守卫, 关闭信号接收端)
    pub(crate) fn register(
        registry: &std::sync::Arc<SseRegistry>,
        device: &str,
    ) -> (Self, tokio::sync::oneshot::Receiver<()>) {
        let (id, close_rx) = registry.register(device);
        (
            Self {
                registry: registry.clone(),
                device: device.to_string(),
                id,
            },
            close_rx,
        )
    }
}

impl Drop for SseConnGuard {
    fn drop(&mut self) {
        self.registry.unregister(&self.device, self.id);
    }
}

/// via 判定域名源接缝类型（clippy type_complexity 收敛别名）：三路 = (quick, named,
/// tailscale)（§C1 追加第三路）
pub type ViaHostsSource = dyn Fn() -> Option<(Vec<String>, Vec<String>, Vec<String>)> + Send + Sync;

/// A1 写入确认探针缝类型（M9R Task 5，clippy type_complexity 收敛别名，对齐
/// [`ViaHostsSource`] 先例）：参数 = (tool, session_id, stamp)。
pub type ConfirmProbeFn = dyn Fn(&str, &str, &str) -> bool + Send + Sync;

/// 归档删除缝类型（spec §6.1，clippy type_complexity 收敛别名，对齐
/// [`ConfirmProbeFn`] 先例）：参数 = None（全删）| Some(session_id)。
pub type ArchiveDeleteFn = dyn Fn(Option<&str>) -> usize + Send + Sync;

/// 未读已读缝类型（体验批二修订，clippy type_complexity 收敛别名，对齐
/// [`ArchiveDeleteFn`] 先例）：参数 = (tool_id, session_id)，与桌面端「叉」
/// 共用 dao::unread::mark_read。
pub type UnreadMarkReadFn = dyn Fn(&str, &str, Option<&str>) + Send + Sync;

/// C7 配对计数缝类型（spec §5，clippy type_complexity 收敛别名，对齐
/// [`ConfirmProbeFn`] 先例）：返回运行进程的 (工具, 项目) 表——端点层计同键
/// 出现次数判「配对不确定」（≥2）。生产 = sysinfo 快照 +
/// `commands::session::running_projects_from_processes`（与桌面跳转门同一实现、
/// 同一口径）；测试注入固定假表（sysinfo 真扫描在单测里造不出 ≥2 同键进程，
/// 故必须缝出）。
pub type PairingCounterFn = dyn Fn() -> Vec<(String, String)> + Send + Sync;

/// 对话框在场探针缝类型（丁T3 §2.7，对齐 [`ConfirmProbeFn`] 先例）：
/// 参数 = (session_id, pid)；返回 `Some(选项表)` = 屏读确认**编号选项对话框在场**。
///
/// **语义与 [`crate::inject::dialog::blocks_control_injection`] 同源**：`None` 表示
/// 「无法判定或确实无对话框」（两义同收敛，能力缺失不阻断——裁决见该函数文档）。
///
/// **为什么需要这条缝**：屏读是 Windows 专有 FFI 能力（`read_screen_window` 需要真实
/// conhost 与目标 pid），端点测试进程没有可 attach 的控制台 → 真实实现在 CI 上恒 `None`
/// → 「在场即拒」这条红线**没有任何自动化证据**。缝把「屏读结果」变成可注入的输入，
/// 使两种形态都能在门禁里断言：在场（假体返回真机屏幕原文解析出的选项表）→ 拒绝且
/// 零投递零审计；不在场（假体返回 None）→ 照常投递。
///
/// 生产装配 = [`crate::inject::dialog::probe_screen_dialog`] 的同一实现（单点，
/// 见 `remote/mod.rs`）。
pub type DialogProbeFn =
    dyn Fn(&str, u32) -> Option<Vec<crate::inject::dialog::DialogOption>> + Send + Sync;

/// **可见窗口屏读**探针缝类型（丁T5）：参数 = (session_id, pid)；返回**逐行屏幕文本**
/// （`read_screen_window` 的产物形态；`None` = 读不到屏/平台无屏读能力）。
///
/// # 为什么需要第二条缝（与 [`DialogProbeFn`] 的关系）
///
/// [`DialogProbeFn`] 把「屏读 + 编号选项簇解析」的**结论**（是否在场）缝出来，够用
/// 于「在场即拒」那种**单一布尔判据**。而丁T5 的提交/自由作答阶段机要在**多次读屏
/// 之间**推进状态（提交行 → Review 屏 → 终态；定位 → 文本 → 终态），且每段的判据
/// 各不相同（各自的锚文本）——若仍只缝「结论」，端点的轮询就得为每一段复制一遍
/// 解析逻辑，那正是「同一判据两处实现」的老路。
///
/// 故本缝缝的是**能力**（读一屏）而不是结论：判据留在内核
/// （`inject::question` 的各 `probe_*`），端点只提供「怎么读」与「读的节奏」。
/// 测试用脚本化屏序列注入，则整条编排（分段、复核、中止）在门禁里可断言，
/// 而不是只有真机能覆盖。
/// 首参语义（评审 Minor 澄清）：**调用方自选标识**，生产实现只打进日志、不参与
/// 路由——问答阶段机链传 `tool`（codex/claude…），mode/权限链传 `sid`。两条链
/// 各自一致即可；统一成单一语义需要牵动两链全部调用点，收益仅为日志观感（登记
/// 为后续顺手项，不做签名变更）。
pub type ScreenProbeFn = dyn Fn(&str, u32) -> Option<Vec<String>> + Send + Sync;

/// 物化发现缝类型（C6，主会话裁决：做成缝——单测免真实 FS/家目录）：参数 =
/// (tool, since, 目标目录)；返回候选 session id 列表（最新在前，调用方 confirm 终判）。
/// 生产 = `create_discover::discover_new_session` + 真实家目录 root（闭包内
/// `create_store_root` 推导）；测试注入 tempdir/脚本化假体。
pub type CreateDiscoverFn = dyn Fn(&str, std::time::SystemTime, &str) -> Vec<String> + Send + Sync;

/// TUI pid 锚定缝类型（C6）：参数 = (tool, 目标目录)。生产 =
/// `create::find_tui_pid`（30s 轮询，真实 sysinfo 扫描）；测试注入即时
/// Ok(pid)/Err 假体——真实轮询含 1.2s 步距睡眠，不缝则全链端点测试必烧 30s。
pub type CreatePidFindFn = dyn Fn(&str, &std::path::Path) -> Result<u32, String> + Send + Sync;

/// 远程新建会话任务共享态（C6）：**内存态，不持久化**——兔维斯 重启即丢任务，
/// status 端点 404 引导重试（spec §3）。
#[derive(Debug, Clone)]
pub struct CreateTaskShared {
    /// 当前相（opening_terminal / dialog_handling / injecting_first /
    /// waiting_materialize / done / failed——终态 done|failed 不占单飞额度）
    pub phase: String,
    /// 补充说明（失败回执中文现场 / Done 附带 codex hooks 信任提示）
    pub detail: Option<String>,
    /// 物化成功的会话 id（成功终态才有）
    pub session_id: Option<String>,
    /// 起窗后锚定的 TUI pid
    pub spawned_pid: Option<u32>,
}

/// 远程新建会话任务簿 + create 域缝束（C6）。
///
/// **布局说明（计划字面为 `create_tasks: Arc<Mutex<HashMap<u64, CreateTaskShared>>>`、
/// 自增 id 计数器、create_discoverer 缝；此处束为单字段 `Arc<CreateTaskHub>`）**：
/// RemoteState 既有 20+ 处结构字面量测试夹具（server.rs/queue.rs），逐字段追加会把
/// 每处撑成 4-6 行——束成单字段让既有夹具一行适配；内部 `tasks`（Mutex<HashMap>）、
/// `next_id`（AtomicU64，计划授权的计数器形态）、`discoverer`（裁决缝）与计划语义
/// 一一对应，pid_finder / tool_probe / pacer 为计划测试契约（零真实 FS / 零真实
/// 睡眠 / 确定性工具门）所要求的配套缝，见各字段文档。任务簿仅内存态。
pub struct CreateTaskHub {
    /// 任务账本：task_id → 共享态（锁自愈取锁——毒锁不连坐）
    pub tasks: std::sync::Mutex<std::collections::HashMap<u64, CreateTaskShared>>,
    /// 任务 id 自增（fetch_add + 1，从 1 起）
    pub next_id: std::sync::atomic::AtomicU64,
    /// 物化发现缝（生产 = discover_new_session + 真实家目录；测试 = tempdir/脚本假体）
    pub discoverer: Box<CreateDiscoverFn>,
    /// TUI pid 锚定缝（生产 = find_tui_pid 30s；测试 = 即时假体）
    pub pid_finder: Box<CreatePidFindFn>,
    /// 工具安装探测缝（C6 工具门第三道）：生产 = `create::tool_installed`（PATH
    /// 扫描 + OnceLock）；测试注入真假体——OnceLock 进程级缓存使真探测在无该工具
    /// 的机器上恒 false，「合法 → 200」用例将不确定，故缝出（C6 报告登记）
    pub tool_probe: Box<dyn Fn(&str) -> bool + Send + Sync>,
    /// 步距睡眠缝（C6 pacing 承载点）：生产 = `std::thread::sleep`；测试 no-op。
    /// 屏读步距 / 键间隔 / 物化轮询步距全部经它——内核与管线零真实睡眠（
    /// `SCREEN_POLL_STEP_MS` 的消费契约由本缝 + 管线闭包兑现，C6 报告登记）
    pub pacer: Box<dyn Fn(u64) + Send + Sync>,
    /// 证据落档目录缝（§4.4 补实现，2026-10-03 用户裁决）：生产 = `~/.tuvis/
    /// create-evidence/`；测试 = None（禁用——缝测试驱动 unrecognized_screen 失败
    /// 臂也不写真实 ~/.tuvis，零污染红线）。None 时管线跳过落档（不阻塞失败回执）
    pub evidence_dir: Box<dyn Fn() -> Option<std::path::PathBuf> + Send + Sync>,
}

impl CreateTaskHub {
    /// 生产装配（remote::mod.rs STATE 消费）
    pub fn production() -> Self {
        Self {
            tasks: std::sync::Mutex::new(std::collections::HashMap::new()),
            next_id: std::sync::atomic::AtomicU64::new(0),
            discoverer: Box::new(|tool, since, dir| {
                let Some(home) = dirs::home_dir() else {
                    return Vec::new();
                };
                let Some(root) = crate::inject::create_discover::create_store_root(tool, &home)
                else {
                    return Vec::new();
                };
                crate::inject::create_discover::discover_new_session(tool, &root, since, dir)
            }),
            pid_finder: Box::new(|tool, dir| {
                crate::inject::create::find_tui_pid(tool, dir, std::time::Duration::from_secs(30))
            }),
            tool_probe: Box::new(crate::inject::create::tool_installed),
            pacer: Box::new(|ms| std::thread::sleep(std::time::Duration::from_millis(ms))),
            evidence_dir: Box::new(|| {
                dirs::home_dir().map(|h| h.join(".tuvis").join("create-evidence"))
            }),
        }
    }

    /// 测试装配：安装探测恒 true、pid 锚定即时 Ok(4242)、发现空表、步距 no-op。
    /// 全链端点测试缺省缝——「合法 → 200 / 409 单飞 / 终态复建 / 审计三类行」
    /// 瞬时闭环（零真实 FS、零真实睡眠）。**测试支撑面**（doc(hidden)，对齐
    /// `inject::e2e_support` 先例）：集成测试（tests/，无 cfg(test)）与 lib 内测
    /// 共用；生产装配一律 [`production`]。
    #[doc(hidden)]
    pub fn stub() -> Self {
        Self::stub_with(Box::new(|_, _, _| Vec::new()))
    }

    /// 测试装配变体：自定义物化发现缝（其余同 [`stub`]）。
    #[doc(hidden)]
    pub fn stub_with(discoverer: Box<CreateDiscoverFn>) -> Self {
        Self {
            tasks: std::sync::Mutex::new(std::collections::HashMap::new()),
            next_id: std::sync::atomic::AtomicU64::new(0),
            discoverer,
            pid_finder: Box::new(|_, _| Ok(4242)),
            tool_probe: Box::new(|_| true),
            pacer: Box::new(|_| {}),
            evidence_dir: Box::new(|| None),
        }
    }

    /// 单飞占位（原子）：无在飞任务时登记新任务并返回 id；有在飞（phase ≠
    /// done/failed）→ None。终态任务保留在账本（可查、不占额度）。
    pub fn reserve(&self) -> Option<u64> {
        let mut m = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        if m.values().any(|t| t.phase != "done" && t.phase != "failed") {
            return None;
        }
        let id = self
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        m.insert(
            id,
            CreateTaskShared {
                phase: "opening_terminal".to_string(),
                detail: None,
                session_id: None,
                spawned_pid: None,
            },
        );
        Some(id)
    }

    /// 逐段更新任务态（缺失 id 静默忽略——任务簿只增不删，理论不可达）
    pub fn update(&self, id: u64, f: impl FnOnce(&mut CreateTaskShared)) {
        let mut m = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = m.get_mut(&id) {
            f(t);
        }
    }

    /// 快照读（status 端点载荷源）
    pub fn snapshot(&self, id: u64) -> Option<CreateTaskShared> {
        self.tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .cloned()
    }
}

/// 子 agent 运行源注入缝（spec §5.2，评审定的「每工具一个 source」模式）：
/// 键 = agent_type；闭包参数 (agent_type, session_id)——与 message_source 的
/// (tool, sid, …) 形态同构（键已是工具名，首参供通用假源复用，实现可忽略）。
/// 生产 = 四工具 monitor::subagents::{claude,opencode,kimi,codex}::collect；
/// 测试注入假源（零真实磁盘/DB）。**端点契约冻结**：kimi/opencode 校准只改
/// 各自 source 实现，不动端点与载荷。
pub type SubagentSourceFn =
    dyn Fn(&str, &str, Option<&str>) -> Vec<crate::monitor::subagents::SubagentView> + Send + Sync;

/// 子 agent 详情源注入缝（观察台 §三）：键 = agent_type；闭包 (session_id,
/// subagent_id, limit, skip, instance) → MessagesPage。生产 = claude + dsh；
/// 未装配 → 端点回 supported:false（其余工具转写格式未普查，spec §三.6 如实
/// 申报——清单照常）。`skip` = 受限续页游标（2026-11-18 销项批：子详情面
/// 接入 `before` 起始索引游标，与根会话读取面同一口径；不消费游标的工具
/// 照旧忽略该参，older_before 恒 None → 响应键恒缺席）。
pub type SubagentMessageSourceFn = dyn Fn(
        &str,
        &str,
        usize,
        usize,
        Option<&str>,
    ) -> Result<crate::remote::content::MessagesPage, String>
    + Send
    + Sync;

pub struct RemoteState {
    /// 会话数据源（P8 同源）：生产 = scan_bus::current_or_scan（读共享快照）；
    /// 测试注入。**显示路径**用本缝（不触发补扫，陈旧上限 = 扫描档位）
    pub session_source: Box<dyn Fn() -> crate::session::SessionsResponse + Send + Sync>,
    /// 动作路径专用：保证快照新鲜（显示路径仍用 session_source 读旧快照）。
    /// 生产 = scan_bus::ensure_fresh（龄超 2s 补扫并等待，上限 3s；超时降级用现有
    /// 快照并告警）。发送/中断/问答/恢复/会话定位等**会写终端**的端点和注入队列
    /// 只消费本缝——绝不拿陈旧快照定位会话后动手
    pub fresh_session_source: Box<dyn Fn() -> crate::session::SessionsResponse + Send + Sync>,
    /// C7 配对不确定信号缝（spec §5）：运行进程的 (工具, 项目) 表——/sessions 打标
    /// `pairingAmbiguous`、session-send 成功回执附 `pairingHint`（**只提示不拦截**）。
    /// 生产 = sysinfo 全量快照 + 桌面跳转门同款 `running_projects_from_processes`
    /// （单一实现，桌面门零改动）；测试注入固定假表。
    pub pairing_counter: Box<PairingCounterFn>,
    /// 看板隐藏集合读源（APP 软归档，2026-09-20 体验批二）：生产 =
    /// database::board_hidden_ids；测试注入固定集合（零真实 ~/.tuvis 接触）
    pub board_hidden_ids: Box<dyn Fn() -> Vec<String> + Send + Sync>,
    /// 隐藏写缝（hide）：生产 = database::board_hidden_hide；测试记录型假体
    pub board_hidden_hide: std::sync::Arc<dyn Fn(&str) -> usize + Send + Sync>,
    /// 解除隐藏写缝（unhide）：生产 = database::board_hidden_unhide；
    /// 测试记录型假体
    pub board_hidden_unhide: std::sync::Arc<dyn Fn(&str) -> usize + Send + Sync>,
    /// 未读已读缝（体验批二修订，与桌面端「叉」同源）：生产 =
    /// dao::unread::mark_read（删未读池行 + 已读 tombstone）；测试记录型假体
    pub unread_mark_read: std::sync::Arc<UnreadMarkReadFn>,
    /// CLI 会话硬杀缝（/session-close）：生产 = commands::session::kill_pid；
    /// 测试记录型假体（零真杀进程）
    pub session_close: std::sync::Arc<dyn Fn(u32) -> Result<(), String> + Send + Sync>,
    /// 设备存储注入缝：生产 `DeviceStore::global()`；测试 `DeviceStore::memory()`（零接触真实 ~/.tuvis）
    pub store: super::pairing::DeviceStore,
    /// host 载荷注入缝（M3 Task 1）：生产 = remote::host_info()；测试注入假 json（零 DB）
    pub host_source: Box<dyn Fn() -> serde_json::Value + Send + Sync>,
    /// 会话内容源注入缝（M3 Task 7）：生产 = content::read_session_messages（八工具
    /// 统一出口）；测试注入假源（零接触真实 ~/.zcode ~/.dsh 等数据目录）
    pub message_source: Box<super::content::MessageSourceFn>,
    /// 文件路径源注入缝（M3 Task 8）：生产 = files::extract_file_paths（复用
    /// content 层读取的泛化提取）；测试注入假源（返回固定路径表）
    pub path_source: Box<super::files::PathSourceFn>,
    /// 跃迁事件通道（M3 Task 5）：生产 = watcher::event_sender()（全进程同一通道，
    /// 与 SessionWatcher::start 的循环共享）；测试注入新建空通道即可。
    /// **订阅端消费即去重完成**（铁律 4）：事件只含边沿（见 watcher::diff_transitions）
    pub watcher_tx: tokio::sync::broadcast::Sender<super::watcher::TransitionEvent>,
    /// SSE 连接注册表（M4 T0a）：吊销/停止即时断连 + 在线口径数据源
    pub sse_registry: std::sync::Arc<SseRegistry>,
    /// 设备上限注入缝（M4 T2c）：生产 = 读 remote.max_devices KV；测试注入常量
    /// （零 DAO 接触——端点测试不触碰真实 ~/.tuvis）
    pub max_devices_source: Box<dyn Fn() -> usize + Send + Sync>,
    /// per-IP 限速状态机（M5 A3）：POST /pair/pin 锁内查改；内存态重启即清
    pub pin_limiter: std::sync::Mutex<crate::remote::pin::PinRateLimiter>,
    /// 全局限速桶（§G5）：只拦"多来源一起爆破"，阈值远宽于分来源桶——
    /// 单个捣乱者填不满它，因此伤不到别人。
    /// **该断言依赖滑动窗口记账**（评审 A-I1 修复）：计数 = 最近一个锁定窗口内的失败数，
    /// 窗口外的旧记录在判断前丢弃；单调累计的旧实现下单个来源约 100 分钟即可填满阈值，
    /// 那时"填不满"为假，"伤不到别人"随之不成立。改动本桶前先读 `pin::FAILURE_WINDOW_MS`
    pub global_pin_limiter: std::sync::Mutex<crate::remote::pin::PinRateLimiter>,
    /// PIN 源注入缝（M5 A3）：生产 = pin::get_pin（全局 KV）；测试注入固定值（零 DB）
    pub pin_source: Box<dyn Fn() -> Option<String> + Send + Sync>,
    /// 时钟注入缝（M5 A3）：生产 = chrono 毫秒；测试注入可推进原子量——限速锁定
    /// 到期测试用它推进时间（与 pairing 时代 state_with_clock 同目的，零 sleep）
    /// 业务时钟。用 `Arc` 而非 `Box`：冻结事务要把它**共享**给阻塞闭包（可克隆），
    /// 让事务内的实时读数与请求同一来源——包括注入时钟在事务执行期间的跳变。
    pub now_source: std::sync::Arc<dyn Fn() -> i64 + Send + Sync>,
    /// via 分通道域名注入缝（M5 A3，/pair/pin 配对时刻消费）：生产 = snapshot 按
    /// mode 分拣 quick/named/tailscale 域名；测试注入固定域名。**纯展示**（via 为
    /// 装饰标注，零豁免后不再参与任何安全判定，2026-10-06 §G2）——**限速不得消费本缝**
    /// （那是下面 rate_bucket_channels_source 的职责，评审 A-I2）
    pub via_hosts_source: Box<ViaHostsSource>,
    /// **限速专用**的信任通道声明源（§G5；评审 A-I2）：每次请求现算「通道 → 已登记
    /// 域名 + 权威来源头」声明表；`gate::rate_bucket_key` 只信表里声明的通道，未声明的
    /// （如 tailscale Funnel）与一切不可证来源一律回落全局桶。空表 = 零信任（fail-closed）。
    /// **与 via_hosts_source 分离**：限速的信任边界不得寄生于展示字段
    pub rate_bucket_channels_source: Box<crate::remote::gate::RateBucketChannelsSource>,
    /// 注入器缝（M7 Task 5 方案 A 提前缝合）：生产 = RealInjector（macOS 三通道执行层；
    /// Windows 占位，Task 15 补真实现）；测试可替换 FakeInjector。
    /// 消费方：inject::queue::flush_one（flush 投递）+ session-send 直发（Task 6 已接线：
    /// 路由注册 / serve 挂 flush 循环 / 审计写口共用）——channel 名（审计）也取自本缝
    pub injector: std::sync::Arc<dyn crate::inject::engine::Injector>,
    /// R5 一键 resume 终端 spawn 缝（Task 11）：生产 = inject::resume::spawn_terminal
    /// （真开窗）；测试注入记录型假 spawner（零真开窗）。消费方：session-open 端点
    /// （inject::resume::open_session_terminal_with 的 spawner 参数）
    pub resume_spawner: std::sync::Arc<crate::inject::resume::SpawnFn>,
    /// 归档读源注入缝（spec §6.1）：生产 = database::query_archive_all（全量行，
    /// 窗口/排除在端点内做）；测试注入固定行集（零真实 ~/.tuvis 接触）
    pub archive_source: Box<dyn Fn() -> Vec<crate::database::SessionArchiveRow> + Send + Sync>,
    /// 归档删除缝：生产 = database::delete_archive；测试记录型假体返回计数
    pub archive_delete: std::sync::Arc<ArchiveDeleteFn>,
    /// A1 写入确认缝（M9R Task 5）：参数 = (tool, session_id, stamp)。生产 =
    /// 会话消息读路径查 24 字符尾戳（与 /session-messages 数据同源；读失败 =
    /// 未命中，诚实口径）；测试恒 true（确认失败用例就地覆盖恒 false）。
    /// 消费方：inject::confirm（flush_one 直发/插队确认轮询全经本缝，queue 测试
    /// 零接触真实文件）——与 injector 缝同模式（生产装配无法捕获自身 Arc，
    /// 故闭包内直调读路径）。
    pub confirm_probe: std::sync::Arc<ConfirmProbeFn>,
    /// 对话框在场探针缝（丁T3 §2.7）：参数 = (session_id, pid)。生产 =
    /// `inject::dialog::probe_screen_dialog`（Windows 屏读可见窗口 + 编号选项簇解析；
    /// 非 Windows 恒 None）；测试注入假体（在场/不在场两形态可断言，零真实窗口）。
    /// 消费方：`remote::api::session_mode_switch` 的控制类注入守卫（见
    /// [`DialogProbeFn`] 的缝理由与 [`crate::inject::dialog::blocks_control_injection`]
    /// 的裁决）。**注意 pid 也从参数传入**：端点侧已从会话快照取到，不让假体去猜。
    pub dialog_probe: std::sync::Arc<DialogProbeFn>,
    /// **可见窗口屏读**能力缝（丁T5）：参数 = (session_id, pid)，返回逐行屏幕文本。
    /// 生产 = `inject::windows_console::read_screen_window`（Windows）；非 Windows 恒
    /// None（无屏读 → 阶段机如实中止并引导终端，见 `inject::question` 各段的中止文案）。
    /// 消费方：`remote::api::session_question_answer` 的提交/自由作答阶段机（缝的形态
    /// 理由见 [`ScreenProbeFn`] 文档）。**测试注入脚本化屏序列**——否则
    /// 「每段屏读复核」这条控制流只有实机能覆盖（本批已多次栽在这上面）。
    pub screen_probe: std::sync::Arc<ScreenProbeFn>,
    /// **注入能力开关表**（2026-10-03 数字直选自适应）：per-state 持有——端点测试
    /// 各自独立表避免并行探测写回互相污染；生产装配共享同一 Arc（全局一份）
    pub capability_table: crate::inject::capability::Table,
    /// 远程新建会话任务簿 + create 域缝束（C6）：任务账本（内存态）、物化发现缝、
    /// pid 锚定缝、工具安装探测缝、步距睡眠缝。布局说明与各缝语义见
    /// [`CreateTaskHub`] 文档；测试装配 `CreateTaskHub::stub()`。
    pub create_hub: std::sync::Arc<CreateTaskHub>,
    /// 敏感黑名单主目录基准注入缝（M5 P2-a 追记）：生产 = `dirs::home_dir()`；
    /// 测试注入 tempdir home（零接触真实主目录）。**端点必须消费它**——
    /// 3d22e2e 曾传 None 使 ~/.ssh 等黑名单整段失效（单元测试全绿而生产裸奔）
    pub home_source: Box<dyn Fn() -> Option<String> + Send + Sync>,
    /// 远程端外观配置读源（2026-10-05 UI 改版，spec §6.2）：生产 =
    /// `database::get_setting("remote_ui_config")`（settings KV 单行 JSON：
    /// daySkin/nightSkin/font/radius/accent）；测试 = `|| None`（端点回落默认值，
    /// ui-config 专用用例就地覆盖）。**只读缝**——写走桌面 tauri 命令 set_setting
    /// 直写 KV，不经 axum（移动端只 GET，改外观是桌面端职责）
    pub ui_config_source: Box<dyn Fn() -> Option<String> + Send + Sync>,
    /// 子 agent 运行源注入缝（spec §5.2）：见 [`SubagentSourceFn`] 文档。
    /// 空表 = 一切工具空态（测试缺省；未知 agent_type 同形）
    pub subagent_source: std::collections::HashMap<&'static str, Box<SubagentSourceFn>>,
    /// 子 agent 详情源注入缝（观察台 §三）：见 [`SubagentMessageSourceFn`] 文档。
    /// 空表 = 一切工具 supported:false（测试缺省）
    pub subagent_message_source:
        std::collections::HashMap<&'static str, Box<SubagentMessageSourceFn>>,
    /// **Codex Desktop IPC 控制面字段束**：router（持久动作账本 + FIFO + 安全路由）+
    /// DesktopIpcAdapter（投影/写入）+ 事件与生命周期。测试 fixture 一律
    /// [`crate::remote::codex_ipc::CodexControlHub::disabled_arc`]（一切能力关闭、恒
    /// CompatOnly/拒绝、不装配调度循环）；生产 = `remote/mod.rs` STATE 的
    /// [`crate::remote::codex_ipc::CodexControlHub::production`]。
    pub codex_control: std::sync::Arc<super::codex_ipc::CodexControlHub>,
    /// **DSH 远控控制面 hub**（T09）：与 Tauri `manage` 同一进程级 Arc
    /// （`services::dsh_control::production_hub()`）；未接线的业务入口仍显式
    /// `DSH_UNSUPPORTED`。测试注入 `disabled_arc()`。
    pub dsh_control: std::sync::Arc<crate::services::dsh_control::DshControlHub>,
    /// 控制台挂载注入槽（`None` = 生产用 `console_mount::production()` 单例）。
    ///
    /// 测试必须能指向**自己的** mount 实例：否则 `/m/api/v1/dsh-console-redeem`
    /// 会打进程单例、与测试里登记的票据毫无关系（我第一版就掉进这个坑——变异
    /// 删掉设备比对测试仍绿，因为请求根本没到那个 mount）。
    pub dsh_console_mount: Option<std::sync::Arc<crate::remote::console_mount::ConsoleMount>>,
    /// 控制台上游解析注入槽（`None` = 生产走真实活体核验；测试注入合成上游）。
    pub dsh_console_upstream_source: Option<std::sync::Arc<DshConsoleUpstreamSource>>,
    /// P1-2/B2（第三轮复审）：DSH 自动适配开关源注入缝——生产 =
    /// `dsh_control::production::dsh_auto_adapt_enabled`（全局影子库同一键）；
    /// 测试注入独立 AtomicBool 闭包（用例间零共享，竞态根治）。
    pub dsh_auto_adapt_source: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    /// **桌面当前语言内存源**（三终端语言自适应 C-3，2026-10-22）：真值来自前端
    /// 推送（tauri 命令 `set_desktop_language`，启动初始化后 + 每次切换触发），
    /// Rust **只存不判**；消费方 = `api::host` 的 C-4 下发。`None` = 未知态
    /// （未推送），下发如实给 null。Clone 共享内部态；测试各自独立实例防互踩
    /// （capability_table 同款纪律）。
    pub desktop_language: super::language::LanguageSource,
    /// **OpenCode 原生交互中枢**（任务 8）：只读投影 + 动作账本 + 旧路径写屏障
    /// （每会话 read/write permit）。生产 = `remote/mod.rs` STATE 的
    /// `NativeHub::new(DeviceStore::global())`（惰性容器——首次 view 才发现服务）；
    /// 测试夹具 = `NativeHub::new(DeviceStore::memory())`（禁用默认）或
    /// `with_sources` 注入临时登记文件。停远程时经 `stop_server_with` pause
    /// （关闭原生 watch）。
    pub opencode_native: std::sync::Arc<crate::services::opencode_native::NativeHub>,
}

/// API 子路由：业务端点 + /pair/pin + 内层 fallback（未知 API 路径直接 403）+ gate 内层 layer。
/// 注意：gate 在 `with_state` 之前 `layer`，故它包裹的是**本子路由已注册的全部端点与 fallback**；
/// 之后 Task 7 从外部追加的静态路由不在本子路由内，天然不过闸（结构隔离，非顺序巧合）。
pub type CandidatePolicySource =
    Arc<dyn Fn() -> super::candidate_read_scope::CandidatePolicy + Send + Sync>;

pub type RawFileSessionSource =
    Arc<dyn Fn() -> Option<crate::adapter::scan_bus::RawFileSessionIdentity> + Send + Sync>;

/// `/events` 的装配来源。
///
/// 生产恒为 [`EventsMount::Production`]。`uia-e2e` 测试宿主改用
/// [`EventsMount::Synthetic`]：首帧与跃迁都来自注入的合成源，**不调用**
/// `scan_bus::ensure_fresh`，因此不会触发真实会话扫描；断流重试与轮询仍走同一
/// gate 与 `/sessions` 读面。
pub(crate) enum EventsMount {
    Production,
    /// 测试宿主显式选择不挂 `/events`（手机端按既有降级路径轮询）。
    #[allow(dead_code)]
    Disabled,
    #[cfg(all(windows, any(feature = "uia-e2e", feature = "native-queue-e2e")))]
    Synthetic(SyntheticEventsSource),
}

/// 合成事件源：快照帧与跃迁订阅都由测试宿主注入。
///
/// `snapshot` 返回**完整**快照帧（已含 version），因此本层不再读 scan_bus。
#[cfg(all(windows, any(feature = "uia-e2e", feature = "native-queue-e2e")))]
#[derive(Clone)]
pub(crate) struct SyntheticEventsSource {
    snapshot: Arc<dyn Fn() -> serde_json::Value + Send + Sync>,
    transitions: Arc<
        dyn Fn() -> tokio::sync::broadcast::Receiver<super::watcher::TransitionEvent> + Send + Sync,
    >,
    /// `uia-e2e` 负例装配专用：在合成范围过滤**之外**再套一层显式帧判据。
    /// 生产实时事件保护（`api::events` 的形态门）不经此字段，语义不变；
    /// 缺省 `None` 时既有合成调用方零行为变化（只多一次恒真判断）。
    frame_filter: Option<Arc<dyn Fn(&super::watcher::TransitionEvent) -> bool + Send + Sync>>,
}

#[cfg(all(windows, any(feature = "uia-e2e", feature = "native-queue-e2e")))]
impl SyntheticEventsSource {
    pub(crate) fn new(
        snapshot: impl Fn() -> serde_json::Value + Send + Sync + 'static,
        transitions: impl Fn() -> tokio::sync::broadcast::Receiver<super::watcher::TransitionEvent>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            snapshot: Arc::new(snapshot),
            transitions: Arc::new(transitions),
            frame_filter: None,
        }
    }

    /// 测试装配：给合成 `/events` 再加一层显式帧判据（返回 `false` 即零帧）。
    /// 只由 `uia-e2e` 负例装配调用；既有调用方不设置即保持原语义。
    #[allow(dead_code)]
    pub(crate) fn with_frame_filter(
        mut self,
        filter: impl Fn(&super::watcher::TransitionEvent) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.frame_filter = Some(Arc::new(filter));
        self
    }

    /// 供路由挂载：把源打包进 handler（axum handler 只能有无状态参数，源经闭包捕获）。
    pub(crate) fn events_handler(self) -> axum::routing::MethodRouter<Arc<RemoteState>> {
        let source = self;
        axum::routing::get(
            move |axum::extract::State(st): axum::extract::State<Arc<RemoteState>>,
                  headers: axum::http::HeaderMap| {
                let source = source.clone();
                async move { synthetic_events(st, headers, source).await }
            },
        )
    }
}

/// 合成 `/events` 处理器：与生产端点同一 gate/连接注册形状，只替换快照与跃迁
/// 来源；不调用 `scan_bus`，不触发真实会话扫描。
#[cfg(all(windows, any(feature = "uia-e2e", feature = "native-queue-e2e")))]
async fn synthetic_events(
    st: Arc<RemoteState>,
    headers: axum::http::HeaderMap,
    source: SyntheticEventsSource,
) -> Response {
    use futures::StreamExt as _;
    // 先订阅、后取快照（与生产端点同一顺序纪律）。
    let rx = (source.transitions)();
    let device = super::gate::extract_device(&headers).unwrap_or_default();
    let (conn_guard, close_rx) = SseConnGuard::register(&st.sse_registry, &device);
    let snapshot_json = serde_json::to_string(&(source.snapshot)())
        .unwrap_or_else(|_| "{\"sessions\":[],\"totalCount\":0,\"waitingCount\":0}".to_string());
    // 负例装配的附加帧判据（缺省 None = 恒真）：克隆进流闭包，帧必须**真正
    // 流经**本项目合成范围过滤后仍被接受才可能到达浏览器。
    let frame_filter = source.frame_filter.clone();
    let initial = futures::stream::once(async move {
        Ok(axum::response::sse::Event::default()
            .event("snapshot")
            .data(snapshot_json))
    });
    let transitions = tokio_stream::wrappers::BroadcastStream::new(rx).filter_map(move |msg| {
        let frame_filter = frame_filter.clone();
        async move {
            // 合成源只转发批准范围内的 A/B 会话（合成数据不越界）。这里**不**套用
            // `codex_uia_scope::blocks_attachment_upload()`：该保护针对生产端无法
            // 区分 CLI/App 的事件（附件上传等入口），保留在 `api::events`；测试宿主
            // 转发的是进程内已批准的合成 Codex App 来源，候选 scope 开启正是运行
            // 条件（若叠加该保护会把整批合成 transition 滤空）。
            let e = msg.ok()?;
            if !api::candidate_scope_allows_session(&e.agent_type, &e.session_id) {
                return None;
            }
            if let Some(filter) = frame_filter.as_deref() {
                if !filter(&e) {
                    return None;
                }
            }
            serde_json::to_string(&e).ok().map(|data| {
                Ok(axum::response::sse::Event::default()
                    .event("transition")
                    .data(data))
            })
        }
    });
    type SseStream = std::pin::Pin<
        Box<
            dyn futures::Stream<Item = Result<axum::response::sse::Event, std::convert::Infallible>>
                + Send,
        >,
    >;
    let inner: SseStream = Box::pin(initial.chain(transitions).take_until(close_rx));
    let cleaned = CleanupStream {
        inner,
        _conn: conn_guard,
    };
    axum::response::Sse::new(cleaned)
        .keep_alive(axum::response::sse::KeepAlive::default())
        .into_response()
}

/// API 子路由装配内核。
///
/// `mount` 决定 `/events` 的来源：
/// * [`EventsMount::Production`]：生产 `api::events`（首帧走 `scan_bus::ensure_fresh`）；
/// * [`EventsMount::Disabled`]：不挂 `/events`（手机端按既有降级路径轮询 `/sessions`）；
/// * [`EventsMount::Synthetic`]：仅 `uia-e2e` 测试宿主——首帧取注入的合成快照，
///   之后只转发注入的合成跃迁，**绝不**调用 `scan_bus`，因此不触发真实会话扫描。
fn api_router_with_events(
    state: Arc<RemoteState>,
    roots: super::files::ProtectedFileRoots,
    policy_source: CandidatePolicySource,
    raw_sessions_source: RawFileSessionSource,
    mount: EventsMount,
) -> Router<Arc<RemoteState>> {
    let api = Router::new()
        .route("/sessions", get(api::sessions))
        .route("/host", get(api::host))
        // T09：DSH 动作只读查询（hub 在远程层的真实消费点）
        .route("/dsh/action/{action_id}", get(api::dsh_action))
        .route(
            "/dsh/current-turn",
            get(api::dsh_current_turn).post(api::dsh_stop_current),
        )
        // T03：原生问答——只读题组查询与整组作答提交（同一门禁 + 设备鉴权）
        .route(
            "/dsh/session-settings",
            get(api::dsh_session_settings).post(api::dsh_change_session_settings),
        )
        .route("/dsh/questions", get(api::dsh_questions))
        .route("/dsh/questions/answer", post(api::dsh_question_answer))
        // T-live：实时问答 waterfall——待答查询与 `$events/result` 回执。
        // 与上面两条投影（continued 补答）路径互斥，别混用（见 question_events 模块文档）
        .route("/dsh/questions/live", get(api::dsh_live_questions))
        .route(
            "/dsh/questions/live/answer",
            post(api::dsh_live_question_answer),
        )
        // /device-language（三终端语言自适应 C-5，2026-10-22）：远程端手动语言
        // 切换写账（仅已配对会话可调——本子路由整体过 gate，全局约束 4）
        .route("/device-language", post(api::device_language))
        // /ui-config（2026-10-05 UI 改版）：远程端外观配置下发（settings KV 只读缝；
        // PIN 门禁内层 gate 结构性覆盖——新端点不需要各自鉴权代码）
        .route("/ui-config", get(api::ui_config))
        // /official-control（A4）：ZCode 官方远控链接配置只读下发（settings KV，
        // 读取即复验）。PIN 门禁内层 gate 结构性覆盖；移动端无写接口——
        // 保存只走桌面端 Tauri 命令（设计 §4.2「首版桌面编辑」）
        .route("/official-control", get(api::official_control))
        // ZCode 官方控制只读投影（T7.1 B2a）：连接视图 + 单会话投影。GET 不触发
        // OAuth/连接；会话绑定只认服务端快照 + 手机提交的原始 sessionId。PIN 门禁
        // 内层 gate 结构性覆盖——未配对在 handler 之前 403。
        .route("/zcode/connection", get(super::zcode::connection))
        .route("/zcode/session", get(super::zcode::session))
        .route("/zcode/local-queue", get(super::zcode::local_queue))
        .route(
            "/zcode/local-queue/enqueue",
            post(super::zcode::local_queue_enqueue),
        )
        .route(
            "/zcode/local-queue/edit",
            post(super::zcode::local_queue_edit),
        )
        .route(
            "/zcode/local-queue/edit/finish",
            post(super::zcode::local_queue_finish_edit),
        )
        .route(
            "/zcode/local-queue/retract",
            post(super::zcode::local_queue_retract),
        )
        .route(
            "/zcode/local-queue/prioritize",
            post(super::zcode::local_queue_prioritize),
        )
        .route(
            "/zcode/local-queue/resume",
            post(super::zcode::local_queue_resume),
        )
        .route(
            "/zcode/local-queue/stop",
            post(super::zcode::local_queue_stop),
        )
        .route(
            "/zcode/local-queue/operations",
            get(super::zcode::local_queue_operation),
        )
        .route(
            "/zcode/local-queue/recovery",
            get(super::zcode::local_queue_recovery),
        )
        .route(
            "/zcode/local-queue/recovery/ack",
            post(super::zcode::local_queue_recovery_ack),
        )
        .route(
            "/zcode/local-queue/edits",
            get(super::zcode::local_queue_edit_snapshot),
        )
        // ZCode 官方控制写动作（T7.1 B2b）：`{actionId, action}` → ActionReceipt。
        // 设备身份只取 cookie/DB（请求体多字段即 400 `invalid_action`）；回执一律
        // no-store，accepted/confirmed/noop/unknown 均 200 并按 state 区分。
        .route("/zcode/actions", post(super::zcode::actions))
        // ZCode 手机「断开并抢回」（T8）：conflict 终态的一次性 disconnect→connect。
        // 空请求体；成功 200 ConnectionView（与 connection 同款 DTO，无凭据字段），
        // 失败冻结码 `{error}`。PIN 门禁内层 gate 结构性覆盖——未配对在 handler
        // 之前 403。
        .route("/zcode/takeover", post(super::zcode::takeover))
        // ZCode 控制事件流（T7.1 B3）：SSE 首帧连接+会话状态，随后转发连接/本会话
        // 事件；lag 只发 resync（客户端重 GET），设备吊销/停服经 SseRegistry 即时断流。
        // PIN 门禁内层 gate 结构性覆盖——未配对在 handler 之前 403。
        .route("/zcode/events", get(super::zcode::events))
        // /channel（§C5，Task 10）：通道能力**装饰**端点（走哪条通道/带宽受限 +
        // 实测速率）。读 Host 推断、可被伪造、允许不准、**永不得进安全判定**
        // （不变量 §G1 推论③，见 api::channel_info 注释）；gate 由本子路由的
        // 内层 layer 结构性覆盖
        .route("/channel", get(api::channel_info));
    // /events（M3 Task 6）：SSE 长连接，gate 由本子路由的 layer 结构性覆盖
    // （与其余端点同一内层 gate，不需要额外 middleware）。测试宿主按需省略或
    // 换合成源（见 [`EventsMount`]）。
    let api = match mount {
        EventsMount::Production => api.route("/events", get(api::events)),
        EventsMount::Disabled => api,
        #[cfg(all(windows, any(feature = "uia-e2e", feature = "native-queue-e2e")))]
        EventsMount::Synthetic(source) => api.route("/events", get(source.events_handler())),
    };
    api
        // /session-messages（M3 Task 7）：单会话内容读取（C2 后端，八工具统一出口）
        .route("/session-messages", get(api::session_messages))
        // /session-files（M3 Task 8）：会话涉及的文件路径表（链接化数据源）
        .route("/session-files", get(api::session_files))
        // /session-subagents（2026-10-08 子 agent chip，spec §5.2）：会话运行中子
        // agent 视图（四工具 source 注入缝；PIN 门禁内层 gate 结构性覆盖——新端点
        // 不需要各自鉴权代码；空态唯一权威）
        .route("/session-subagents", get(api::session_subagents))
        // H09/H11：控制台入口（设备 + 会话归属 + 实例核验 → 同源能力路径）。
        // 与 `/console/<capability>/` 挂载配套：入口只发**相对 URL**，由浏览器按
        // 当前渠道 origin 解析（四渠道共用，不硬编码地址）。
        .route("/dsh-console-entry", get(api::dsh_console_entry))
        .route(
            "/dsh-console-redeem",
            axum::routing::post(api::dsh_console_redeem),
        )
        // /session-subagent-messages（2026-10-09 观察台 §三）：子 agent 执行过程
        // 详情（claude 复用消息映射；其余工具 supported=false 如实申报）
        .route(
            "/session-subagent-messages",
            get(api::session_subagent_messages),
        )
        // /file（M3 Task 8）：会话 cwd 内安全文件读取（预览）
        .route(
            "/file",
            get(api::read_file).layer(axum::Extension(roots.clone())),
        )
        .route(
            "/dsh/media",
            get(api::dsh_media).layer(axum::Extension(roots.clone())),
        )
        // M7 Task 6：注入三端点（PIN 门禁内层 gate 结构性覆盖——新端点不需要各自
        // 鉴权代码；session-send 直发/入队 + send-info 可用性 + queue 视图/插队/撤回）
        .route("/session-send", post(api::session_send))
        .route("/session-send-info", get(api::session_send_info))
        .route("/session-queue", get(api::session_queue))
        .route("/session-queue/jump", post(api::session_queue_jump))
        .route("/session-queue/retract", post(api::session_queue_retract))
        // Codex Desktop IPC 远程控制：原生投影 / SSE / 动作查询 / 队列查看撤回 /
        // 原生审批与阻塞问答应答。**全部走既有 gated nest**——PIN 门禁内层 gate
        // 结构性覆盖，新端点不需要各自鉴权代码；所有响应 no-store。
        // B3：题卡跳过四路（计划 wire 合同：prefix /m/api/v1/codex/question-skip）。
        // 路由层 no-store 中间件覆盖 405/JSON 提取拒绝等非 handler 面（E8）。
        .route(
            "/codex/question-skip/pair-preview",
            post(super::codex_question_skip::pair_preview).layer(axum::middleware::from_fn(
                super::codex_question_skip::force_no_store,
            )),
        )
        .route(
            "/codex/question-skip/pair-confirm",
            post(super::codex_question_skip::pair_confirm).layer(axum::middleware::from_fn(
                super::codex_question_skip::force_no_store,
            )),
        )
        .route(
            "/codex/question-skip/skip",
            post(super::codex_question_skip::skip).layer(axum::middleware::from_fn(
                super::codex_question_skip::force_no_store,
            )),
        )
        .route(
            "/codex/question-skip/restore",
            post(super::codex_question_skip::restore).layer(axum::middleware::from_fn(
                super::codex_question_skip::force_no_store,
            )),
        )
        .route("/codex/thread", get(super::codex_ipc::thread_state))
        // 同代只读历史分页（计划任务 4）：镜像已取得的 canonical 历史里读取更早消息；
        // 只读、无写动作，门禁由本子路由内层 layer 结构性覆盖
        .route(
            "/codex/thread/messages",
            get(super::codex_ipc::thread_messages),
        )
        .route("/codex/thread/events", get(super::codex_ipc::thread_events))
        .route("/codex/action", get(super::codex_ipc::action_status))
        .route("/codex/action/verify", get(super::codex_ipc::action_verify))
        .route(
            "/codex/action/manual-resume",
            post(super::codex_ipc::action_manual_resume),
        )
        .route("/codex/queue", get(super::codex_ipc::queue_view))
        .route("/codex/queue/edit", post(super::codex_ipc::queue_edit))
        .route(
            "/codex/queue/retract",
            post(super::codex_ipc::queue_retract),
        )
        // 人工解除「无出口保守屏障」（桌面端核对后）：只解除对应屏障，不重发原动作
        .route(
            "/codex/queue/force-continue",
            post(super::codex_ipc::queue_force_continue),
        )
        // S2：打断后队列持久暂停的唯一恢复出口（用户显式「继续发送」）
        .route("/codex/queue/resume", post(super::codex_ipc::queue_resume))
        // T06：已入队消息的显式优先处理闭环（确认停止 → 一次性越队授权恰好一帧；
        // 旧队列保持暂停，不接受正文副本）
        .route(
            "/codex/queue/prioritize",
            post(super::codex_ipc::queue_prioritize),
        )
        // 原生审批/阻塞问答应答（绑定 thread + requestId + current owner）
        .route(
            "/codex/pending-response",
            post(super::codex_ipc::pending_response),
        )
        // F08/T08：移动端适配详情（只读）与开关（与桌面设置同源）
        .route(
            "/codex/adapt-status",
            get(super::codex_adapt::codex_adapt_status),
        )
        .route(
            "/codex/adapt-settings",
            post(super::codex_adapt::codex_adapt_settings),
        )
        // F03：异步 Question 的空闲**正式答题**（独立动作类别；不进普通消息 FIFO）
        .route("/codex/async-answer", post(super::codex_ipc::async_answer))
        .route(
            "/codex/async-answer-group",
            post(super::codex_ipc::async_answer_group),
        )
        // 打断桌面当前回合（破坏性：打断后回合未完成的工作丢失）。回合终态到达时
        // 屏障释放、待发队列接力——「远程点掉那个卡」的闭环。
        .route(
            "/codex/turn/interrupt",
            post(super::codex_ipc::interrupt_turn),
        )
        // M8 Task 11：审批端点（红卡一键批准/拒绝——选项可用性 + 按键应答；PIN 门禁
        // 内层 gate 结构性覆盖，新端点不需要各自鉴权代码）
        .route(
            "/session-approve-options",
            get(api::session_approve_options),
        )
        .route("/session-approve", post(api::session_approve))
        .route("/session-plan-feedback", post(api::session_plan_feedback))
        // 批次乙 T8：问答端点（AskUserQuestion 问答卡——可用性/题目结构 + 应答注入
        // 序列；PIN 门禁内层 gate 结构性覆盖，新端点不需要各自鉴权代码）
        .route("/session-question", get(api::session_question))
        .route(
            "/session-question/answer",
            post(api::session_question_answer),
        )
        // 批次丙 T6：模式端点（当前档屏读 + 切档注入；PIN 门禁内层 gate 结构性
        // 覆盖，新端点不需要各自鉴权代码）
        .route("/session-mode", get(api::session_mode))
        .route("/session-mode/switch", post(api::session_mode_switch))
        // 2026-09-23 用户方案：codex 权限组的「终端菜单单选题」——open/pick 两动作
        // （POST）+ 纯屏读重同步（GET，零注入）
        .route("/session-mode/menu", post(api::session_mode_menu))
        .route("/session-mode/menu", get(api::session_mode_menu_read))
        // 2026-09-20：移动端附件上传（落盘会话工作目录 .tuvis-attachments/<会话>/，
        // 路径随消息内联标记注入；PIN 门禁内层 gate 结构性覆盖；20MB 显式上限——
        // H07 D1：上限在 handler 内以限长读取（axum::body::to_bytes）单点收口，
        // 超限响应契约 JSON 413 体（{"error":"too_large"}）；不挂 DefaultBodyLimit
        // 层——框架兜底的通用 413 体不可辨错误码，且会把 handler 的结构化拒绝
        // 挡成不可达）
        .route(
            "/session-attachment",
            post(api::session_attachment).layer(axum::Extension(roots)),
        )
        .merge({
            #[cfg(target_os = "macos")]
            {
                Router::new().route(
                    "/session-attachment/preview",
                    get(api::session_attachment_preview),
                )
            }
            #[cfg(not(target_os = "macos"))]
            {
                Router::new()
            }
        })
        // M6R–M9R Task 11：一键 resume 端点（R5，PIN 门禁内层 gate 结构性覆盖，
        // 新端点不需要各自鉴权代码；spawn 缝注入使测试零真开窗）
        .route("/session-open", post(api::session_open))
        // C6 远程新建会话（spec §3/§5）：起窗 + 弹窗处置 + 首句注入 + 物化确认的
        // 异步任务三端点（PIN 门禁内层 gate 结构性覆盖，新端点不需要各自鉴权代码；
        // 任务簿内存态 + 全局单飞 + 审计三类行 create|dialog|send）
        .route("/session-create", post(api::session_create))
        .route("/session-create/status", get(api::session_create_status))
        .route("/create-projects", get(api::create_projects))
        // 历史会话区（spec 2026-09-20-mobile-archive-history §6.1）：懒加载列表 + 手动管理
        .route(
            "/sessions-archived",
            get(api::sessions_archived).delete(api::sessions_archived_delete),
        )
        // 看板关闭/软归档（2026-09-20 体验批二）：CLI 硬杀 + APP 软归档/移回，
        // 同在 nest 内结构性继承 PIN gate
        .route("/session-close", post(api::session_close))
        .route("/session-hide", post(api::session_hide))
        .route("/session-unhide", post(api::session_unhide))
        // M5 A3：访问密码端点——密码制唯一换 cookie 入口（gate 放行名单同步收口为
        // /pair/pin 精确相等；旧 /pair 直通与 /pair/* 审批路由已删除，未知路径落
        // 内层 fallback 403）
        .route("/pair/pin", post(api::pair_pin))
        // T1 1.1：已配对设备自身的最小状态查询——候选里唯一允许**未批准**设备
        // 通过 gate 的路径（只回 approved/hostId，零业务数据；手机据此区分
        // 「待本机批准」与「设备失效」）。
        .route("/pair/status", get(api::pair_status))
        // 任务 8：OpenCode 原生交互候选路由（view/events/actions/verify）——与既有
        // 端点同一 api_router、同一配对门内层 gate（结构性覆盖，无需各自鉴权代码）。
        // 生产门禁在 handler 内（macOS + 验证开关 + 唯一绑定 + 契约可读）。
        .merge(super::opencode_native::routes())
        // 内层 fallback：nest 前缀下的未知/多余路径不得裸奔——没有它，
        // `/m/api/v1/nope` 会落到外层 fallback（Task 7 的静态兜底 → 200 静态内容），
        // 绕开"所有 /m/api/* 过 gate（403）"这条安全不变量（评审实测确认）
        .fallback(|| async { axum::http::StatusCode::FORBIDDEN })
        .layer(axum::Extension(policy_source))
        .layer(axum::Extension(raw_sessions_source))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            super::gate::gate,
        ))
}

/// 组装路由：gate 需读 RemoteState（store 注入）——用 from_fn_with_state 而非 from_fn。
/// API 结构化嵌套（Important 1）：`nest` 使 gate 只作用于 `/m/api/v1/*` 且覆盖其全子树；
/// 未知 API 路径由内层 fallback 403 收口，外层（Task 7 静态资源）永不可见 API 路径。
pub fn router(state: Arc<RemoteState>) -> Router {
    router_with_file_roots(state, Arc::new(|| Ok(Vec::new())))
}

pub fn router_with_file_roots(
    state: Arc<RemoteState>,
    roots: super::files::ProtectedFileRoots,
) -> Router {
    router_with_candidate_scope(
        state,
        roots,
        Arc::new(|| super::candidate_read_scope::policy().clone()),
        Arc::new(|| None),
    )
}

pub fn router_with_candidate_scope(
    state: Arc<RemoteState>,
    roots: super::files::ProtectedFileRoots,
    policy_source: CandidatePolicySource,
    raw_sessions_source: RawFileSessionSource,
) -> Router {
    router_with_candidate_scope_events(
        state,
        roots,
        policy_source,
        raw_sessions_source,
        EventsMount::Production,
    )
}

fn router_with_candidate_scope_events(
    state: Arc<RemoteState>,
    roots: super::files::ProtectedFileRoots,
    policy_source: CandidatePolicySource,
    raw_sessions_source: RawFileSessionSource,
    mount: EventsMount,
) -> Router {
    Router::new()
        .nest(
            "/m/api/v1",
            api_router_with_events(
                state.clone(),
                roots,
                policy_source,
                raw_sessions_source,
                mount,
            ),
        )
        // 裸前缀带尾斜杠 `/m/api/v1/` 实测**不**匹配 nest 的 catch-all（matchit 的 `{*rest}`
        // 要求至少一个非空段，也不做尾斜杠归一化），会落到外层静态 fallback → 200。
        // 与"所有 /m/api/* 过 gate（403）"冲突，故显式收口（any：方法无关）。
        // 第五轮复审 P0：普通/UIA 模式仍固定 403；NQ 候选先进 `gate` 同源前置门，
        // 错根/错库返回 `503 nq_data_root_not_isolated`（合法根+正确库仍 403）。
        // 终审修复轮保留了此条（未并入 static_fallback）：它挂在 router() 上，对**任意**
        // 外层 fallback 装配（含测试/未来变体的自定义 fallback）结构性生效，不依赖
        // static_fallback 分流的实现自觉；其余 /m/api 变体（裸前缀 / 尾斜杠 / 未知版本）
        // 由 static_fallback 的字面收口兜住
        .route("/m/api/v1/", axum::routing::any(bare_api_prefix_entry))
        .with_state(state)
}

/// T5 5.4 同候选回环宿主的装配：与 `start_windows_uia_candidate` 的实际监听
/// 形态逐字相同（`router()` + `/m` + 顶层静态 fallback，不挂同源控制台子树），
/// 唯一差别是 `/events` 的源：测试宿主不读真实 home，不能走
/// `scan_bus::ensure_fresh`。`synthetic_events` 为 `Some` 时挂合成 `/events`
/// （快照/跃迁都由调用方注入）；为 `None` 时省略该端点，手机端按既有降级路径
/// 在两次失败后改走 `/sessions` 轮询。两者都不触发真实会话扫描。
///
/// 仅 `uia-e2e` 测试进程编译；不影响候选/发行默认路径。
#[cfg(all(windows, any(feature = "uia-e2e", feature = "native-queue-e2e")))]
pub(crate) fn e2e_candidate_router(
    state: Arc<RemoteState>,
    synthetic_events: Option<SyntheticEventsSource>,
) -> Router {
    let mount = match synthetic_events {
        Some(source) => EventsMount::Synthetic(source),
        None => EventsMount::Disabled,
    };
    router_with_candidate_scope_events(
        state,
        Arc::new(|| Ok(Vec::new())),
        Arc::new(|| super::candidate_read_scope::policy().clone()),
        Arc::new(|| None),
        mount,
    )
    .route("/m", get(mobile_index))
    .fallback(static_fallback)
}

/// 候选回环自检专用 router：只装配与生产同源的移动入口 `/m` 与顶层静态
/// fallback（含 `/m/api/*` 403 收口），不挂 `RemoteState`、API nest、gate 或
/// 事件源。回环自检只核对嵌入的 `dist-mobile` 资产逐字节一致，不能因为测试
/// 而触发真实会话扫描、配对库/codex 状态惰性装配或其他副作用。
///
/// 仅 `candidate-selfcheck` 测试特性编译（默认关闭，不进入候选/发行特性组）；
/// 由 `tests/candidate_loopback_selfcheck.rs` 在临时回环端口 serve。
#[cfg(feature = "candidate-selfcheck")]
#[doc(hidden)]
pub fn candidate_selfcheck_app() -> Router {
    Router::new()
        .route("/m", get(mobile_index))
        .fallback(static_fallback)
}

fn production_file_roots() -> Result<Vec<std::path::PathBuf>, String> {
    use crate::services::dsh_control::{instances, production};
    let env = production::production_env();
    let state_dir = production::resolve_state_dir(
        &production::DshEnvSnapshot {
            dsh_state_dir: env.dsh_state_dir.clone(),
        },
        &env.tuvis_home,
    );
    let mut roots = vec![env.tuvis_home.clone(), state_dir, env.home.clone()];
    let registry = production::production_registry().map_err(|error| error.code.to_owned())?;
    for instance in registry
        .registered_all()
        .map_err(|error| error.code.to_owned())?
    {
        let profile = &instance.profile_dir;
        if !profile.is_absolute() {
            return Err("invalid registered DSH profile".into());
        }
        // 物理落点恒保护（复审 P1）：登记保存的 profile 可能是链接的物理
        // 落点，不可由其名字反推 home；目录不存在的根不产生包含命中，无副作用。
        roots.push(profile.clone());
        // 已登记 home（复审 P1）：绝对且存在即保护——外链物理 profile 被移走
        // 后，登记 home（内含会话/配置）不再失去保护。登记值失效方向的错误
        // 只会过保护（多封一棵树），不会漏保护。
        if let Some(home) = instance.dsh_home.as_ref() {
            if home.is_absolute() && home.is_dir() {
                roots.push(home.clone());
            }
        }
        match std::fs::canonicalize(profile) {
            Ok(physical) => {
                // 物理落点在场：补入**已证明**的实际 dsh_home（登记值自洽，或
                // 经可信绑定账本唯一恢复）。证据不足的旧登记不猜测、不补根。
                match instances::resolve_registered_home(Some(env.as_ref()), &instance, &physical) {
                    instances::RegisteredHomeResolution::Proven(home) => roots.push(home),
                    instances::RegisteredHomeResolution::Unproven(_) => {}
                }
            }
            Err(_) => {
                // 物理落点已移走：凭绑定账本记录的原始逻辑 profile 入口保守
                // 保护推导出的 home（home 存在才补；宁过保护不漏保护）。
                if let Some(rows) = crate::services::dsh_control::auth::bound_rows_for(
                    env.as_ref(),
                    &instance.instance_id,
                ) {
                    for (_, entry) in rows {
                        if let Some(home) =
                            instances::logical_home_of_profile_entry(std::path::Path::new(&entry))
                        {
                            if home.is_dir() {
                                roots.push(home);
                            }
                        }
                    }
                }
            }
        }
    }
    // 物理落点 / 登记值 / 账本恢复可能指向同一目录：字面去重。
    roots.sort();
    roots.dedup();
    Ok(roots)
}

/// 生产装配：`router()`（gate 结构不变量）+ /m 静态入口 + 顶层静态 fallback。
/// 结构契约（评审裁决 2，勿退化）：静态侧**只**以「在 `router()` 返回的 Router 上追加
/// `.route("/m", ...)` 与顶层 `.fallback(...)`」的形态存在——**绝对不要**改成 catch-all
/// 路由（`/m/{*path}`）或在外层注册 `/m/api/v1/...`：catch-all 会先于 nest 内层 403
/// fallback 命中，让未知 API 路径 200 裸奔
/// （task7_static_routes_do_not_uncover_unknown_api_paths 复刻的正是本函数的追加动作）
pub fn router_with_static(state: Arc<RemoteState>) -> Router {
    let mount = state
        .dsh_console_mount
        .clone()
        .unwrap_or_else(|| Arc::clone(super::console_mount::production()));
    router_with_candidate_scope(
        state,
        Arc::new(production_file_roots),
        Arc::new(|| super::candidate_read_scope::policy().clone()),
        Arc::new(|| Some(crate::adapter::scan_bus::current_or_scan_raw_identity())),
    )
    .route("/m", get(mobile_index))
    // H09：控制台同源挂载。**独立子树**，不经过 `/m/api/v1` 的 gate，也不认
    // `mam_device` cookie——授权只由 `/console/<capability>/` 的路径令牌承担，
    // 且所有响应强制 opaque sandbox CSP（见 `console_mount` 模块文档）。
    .merge(super::console_mount::router(mount))
    .fallback(static_fallback)
}

/// 合成 Mac 交测进程只挂可审计的入口：不启动生产 watcher、派发器和旧 IPC，
/// 不将生产全盘预览或 SSE 挂到这个进程。发布构建不含此装配。
#[cfg(all(target_os = "macos", debug_assertions))]
#[doc(hidden)]
pub fn mac_p1_fixture_router(
    state: Arc<RemoteState>,
    advance: Arc<dyn Fn() -> std::io::Result<()> + Send + Sync>,
) -> Router {
    use axum::routing::{get, post};
    let api = Router::new()
        .route("/pair/pin", post(api::pair_pin))
        .route("/sessions", get(api::sessions))
        .route("/host", get(api::host))
        .route("/ui-config", get(api::ui_config))
        .route("/channel", get(api::channel_info))
        .route("/session-messages", get(api::session_messages))
        .route("/session-send-info", get(api::session_send_info))
        .route(
            "/codex/adapt-status",
            get(super::codex_adapt::codex_adapt_status),
        )
        .route("/session-attachment", post(mac_p1_fixture_upload))
        .route(
            "/session-attachment/preview",
            get(api::session_attachment_preview),
        )
        .route("/file", get(mac_p1_fixture_file))
        .route(
            "/fixture/advance",
            post(move || async move {
                match tokio::task::spawn_blocking(move || advance()).await {
                    Ok(Ok(())) => axum::http::StatusCode::NO_CONTENT,
                    _ => axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                }
            }),
        )
        .fallback(|| async { axum::http::StatusCode::FORBIDDEN })
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            super::gate::gate,
        ));
    Router::new()
        .nest("/m/api/v1", api)
        .route("/m", get(mobile_index))
        .fallback(static_fallback)
        .route("/m/p1-fixture", get(|| async {
            axum::response::Html(r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8"><title>Mac P1 合成夹具</title><h1>Mac P1 合成夹具</h1><p>先在此浏览器打开 <a href="/m/">Tuvis 配对页</a> 完成配对。</p><button id="advance">给合成 A 增加一条落盘回复</button><p id="status" role="status"></p><script>document.getElementById('advance').onclick=async()=>{const r=await fetch('/m/api/v1/fixture/advance',{method:'POST'});document.getElementById('status').textContent=r.ok?'合成 A 已更新。在手机刷新 A。':'更新失败，请先完成配对。'}</script></html>"#)
        }))
        .layer(axum::middleware::from_fn(mac_p1_fixture_cookie))
        .with_state(state)
}

/// 浏览器 cookie 不按端口隔离。用独立名字与生产门禁/配对处理器适配，不读写日用凭据。
#[cfg(all(target_os = "macos", debug_assertions))]
async fn mac_p1_fixture_cookie(
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    use axum::http::{header, HeaderValue};
    const FIXTURE: &str = "tuvis_mac_p1_device";
    let value = req
        .headers()
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|cookie| cookie.trim().split_once('='))
        .find_map(|(name, value)| (name == FIXTURE).then_some(value))
        .and_then(|value| {
            HeaderValue::from_str(&format!("{}={value}", super::gate::COOKIE_NAME)).ok()
        });
    req.headers_mut().remove(header::COOKIE);
    if let Some(value) = value {
        req.headers_mut().insert(header::COOKIE, value);
    }
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    let renamed = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| {
            let (name, rest) = value.to_str().ok()?.split_once('=')?;
            if name != super::gate::COOKIE_NAME {
                return None;
            }
            HeaderValue::from_str(&format!("{FIXTURE}={rest}")).ok()
        })
        .collect::<Vec<_>>();
    headers.remove(header::SET_COOKIE);
    for value in renamed {
        headers.append(header::SET_COOKIE, value);
    }
    response
}

#[cfg(all(target_os = "macos", debug_assertions))]
async fn mac_p1_fixture_upload(
    axum::extract::State(state): axum::extract::State<Arc<RemoteState>>,
    headers: axum::http::HeaderMap,
    raw: axum::extract::RawQuery,
    query: axum::extract::Query<std::collections::HashMap<String, String>>,
    body: axum::body::Body,
) -> Response {
    if query.get("interaction_route").map(String::as_str) != Some("codex_desktop_staging") {
        return axum::http::StatusCode::FORBIDDEN.into_response();
    }
    api::session_attachment(axum::extract::State(state), None, headers, raw, query, body).await
}

#[cfg(all(target_os = "macos", debug_assertions))]
async fn mac_p1_fixture_file(
    axum::extract::State(state): axum::extract::State<Arc<RemoteState>>,
    query: axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Result<Response, axum::http::StatusCode> {
    use axum::http::StatusCode;
    let sid = query.get("session_id").ok_or(StatusCode::BAD_REQUEST)?;
    let path = std::path::Path::new(query.get("path").ok_or(StatusCode::BAD_REQUEST)?);
    let session = (state.session_source)()
        .sessions
        .into_iter()
        .find(|session| &session.id == sid)
        .ok_or(StatusCode::NOT_FOUND)?;
    let base = super::attachments::attachment_dir(std::path::Path::new(&session.project_path), sid);
    let name = path
        .strip_prefix(&base)
        .ok()
        .and_then(|name| {
            let mut parts = name.components();
            match (parts.next(), parts.next()) {
                (Some(std::path::Component::Normal(name)), None) => Some(name.to_owned()),
                _ => None,
            }
        })
        .ok_or(StatusCode::FORBIDDEN)?;
    let exact = base.join(name);
    let outcome = tokio::task::spawn_blocking(move || {
        match super::files::read_fixture_file(exact.to_str().unwrap_or_default()) {
            Ok((bytes, mime)) => api::FileReadOutcome::Found(bytes, mime),
            Err(error) => api::FileReadOutcome::Rejected(error),
        }
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    api::file_read_response(outcome)
}

#[cfg(windows)]
static WINDOWS_UIA_LISTENER: std::sync::Mutex<Option<(u16, tokio::task::JoinHandle<()>)>> =
    std::sync::Mutex::new(None);

/// 实际绑定且服务任务仍在运行；不能用配置的端口冒充已启动。
#[cfg(windows)]
pub fn windows_uia_candidate_listening_port() -> Option<u16> {
    let mut slot = WINDOWS_UIA_LISTENER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if slot.as_ref().is_some_and(|(_, task)| task.is_finished()) {
        *slot = None;
    }
    slot.as_ref().map(|(port, _)| *port)
}

/// 未实际监听完成的候选监听器（已 `bind`、尚未 spawn serve）。
///
/// 正式启动顺序要求：**先取得并保有监听句柄**，再做 DB/扫描等启动副作用；
/// 因此这里把 `TcpListener` 从 `start_windows_uia_candidate` 拆出来，由启动器
/// 先调用 [`bind_windows_uia_candidate_listener`] 取得本类型，确认无端口冲突后
/// 才继续初始化，最后交给 [`serve_windows_uia_candidate_listener`] spawn。
#[cfg(windows)]
pub(crate) struct WindowsUiaCandidateListener {
    listener: Option<tokio::net::TcpListener>,
    port: u16,
}

#[cfg(windows)]
impl WindowsUiaCandidateListener {
    pub(crate) fn port(&self) -> u16 {
        self.port
    }
}

/// 只做端口抢占与句柄保有：优先取守卫阶段已预留的监听句柄（同一候选进程），
/// 没有预留时按配置端口自行绑定。失败即冲突/权限错误。
///
/// 预检与实际绑定之间仍有窗口，所以冲突判定以**本函数**为准；冲突时不碰
/// 现有实例、不写 DB、不启动扫描。
#[cfg(windows)]
pub async fn bind_windows_uia_candidate_listener() -> Result<WindowsUiaCandidateListener, String> {
    let port = crate::candidate_guard::windows_uia_candidate_port()
        .ok_or_else(|| "UIA_CANDIDATE_STARTUP_NOT_VERIFIED".to_string())?;
    super::codex_uia_scope::candidate_data_root_isolated().map_err(str::to_string)?;
    let listener = match crate::candidate_guard::take_windows_uia_candidate_listener() {
        Some(reserved) => reserved,
        None => std::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, port))
            .map_err(|e| format!("UIA_CANDIDATE_BIND_FAIL:{port}:{e}"))?,
    };
    let listener = tokio::net::TcpListener::from_std(listener)
        .map_err(|e| format!("UIA_CANDIDATE_BIND_FAIL:{port}:{e}"))?;
    Ok(WindowsUiaCandidateListener {
        listener: Some(listener),
        port,
    })
}

/// 用已保有的监听句柄 serve；这是启动副作用链的**最后一步**。重复调用或
/// 句柄已被取走返回错误（不接管已有实例）。
#[cfg(windows)]
pub fn serve_windows_uia_candidate_listener(
    mut reserved: WindowsUiaCandidateListener,
) -> Result<(), String> {
    let listener = reserved
        .listener
        .take()
        .ok_or_else(|| "UIA_CANDIDATE_LISTEN_ALREADY_STARTED".to_string())?;
    let port = reserved.port;
    let state = super::STATE.clone();
    // 不挂同源控制台子树；只允许移动页面及其静态资源，API 另经方法/路径围栏。
    let app = router(state)
        .route("/m", get(mobile_index))
        .fallback(static_fallback);
    super::watcher::SessionWatcher::start();
    let task = tokio::spawn(async move {
        if let Err(error) = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        {
            log::error!("UIA_CANDIDATE_SERVE_FAIL:{error}");
        }
    });
    *WINDOWS_UIA_LISTENER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some((port, task));
    log::info!("UIA_CANDIDATE_LISTENING:{port}");
    Ok(())
}

/// 单函数封装（向后兼容既有调用方）：先绑定，再 serve。返回 Ok 表示固定端口
/// 已实际绑定；DB/扫描等副作用由调用方在 bind 之后、serve 之前自行完成。
#[cfg(windows)]
pub async fn start_windows_uia_candidate() -> Result<(), String> {
    let reserved = bind_windows_uia_candidate_listener().await?;
    serve_windows_uia_candidate_listener(reserved)
}

#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
static WINDOWS_NATIVE_QUEUE_LISTENER: std::sync::Mutex<Option<(u16, tokio::task::JoinHandle<()>)>> =
    std::sync::Mutex::new(None);

#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
pub fn windows_native_queue_candidate_listening_port() -> Option<u16> {
    let mut slot = WINDOWS_NATIVE_QUEUE_LISTENER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if slot.as_ref().is_some_and(|(_, task)| task.is_finished()) {
        *slot = None;
    }
    slot.as_ref().map(|(port, _)| *port)
}

/// **原生队列整族编译谓词 P**（与 `remote/mod.rs` 顶部注释逐字一致）：
/// 本模块里引用 `codex_native_queue` / `_identity` / `_delivery` / `_reader`
/// 的每个调用点都使用同一谓词（裸 `#[cfg(windows)]` 会在普通构建留下悬空引用）。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
pub(crate) struct WindowsNativeQueueCandidateListener {
    listener: Option<tokio::net::TcpListener>,
    port: u16,
}

#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
pub(crate) async fn bind_windows_native_queue_candidate_listener(
) -> Result<WindowsNativeQueueCandidateListener, String> {
    let port = crate::candidate_guard::windows_native_queue_candidate_port()
        .ok_or_else(|| "NQ_CANDIDATE_STARTUP_NOT_VERIFIED".to_string())?;
    let listener = crate::candidate_guard::take_windows_native_queue_candidate_listener()
        .ok_or_else(|| "NQ_CANDIDATE_RESERVED_LISTENER_MISSING".to_string())?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("NQ_CANDIDATE_BIND_FAIL:{port}:{e}"))?;
    let listener = tokio::net::TcpListener::from_std(listener)
        .map_err(|e| format!("NQ_CANDIDATE_BIND_FAIL:{port}:{e}"))?;
    Ok(WindowsNativeQueueCandidateListener {
        listener: Some(listener),
        port,
    })
}

#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
fn recover_native_queue_on_startup(state: &RemoteState) -> Result<(), String> {
    if crate::remote::codex_native_queue::candidate_enabled() {
        let now = (state.now_source)();
        match state.store.with(|conn| {
            crate::remote::codex_native_queue_delivery::recover_native_queue_actions(conn, now)
        }) {
            Ok(0) => {}
            Ok(converged) => log::warn!("NQ_RECOVERED_INTERRUPTED:{converged}"),
            Err(error) => return Err(format!("NQ_RECOVERY_FAILED:{error}")),
        }
    }
    Ok(())
}

#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
pub(crate) fn serve_windows_native_queue_candidate_listener(
    mut reserved: WindowsNativeQueueCandidateListener,
) -> Result<(), String> {
    let listener = reserved
        .listener
        .take()
        .ok_or_else(|| "NQ_CANDIDATE_LISTEN_ALREADY_STARTED".to_string())?;
    let port = reserved.port;
    let state = super::STATE.clone();
    recover_native_queue_on_startup(&state)?;
    let app = router(state)
        .route("/m", get(mobile_index))
        .fallback(static_fallback);
    // Task 1：NQ 生产候选只读 A 专用会话源，不启动轮询 scan_bus 共享快照的
    // SessionWatcher（那会把 B/其它工具的跃迁广播给候选设备）。普通/UIA 路径不变。
    if super::codex_native_queue_identity::established().is_none() {
        super::watcher::SessionWatcher::start();
    }
    let task = tokio::spawn(async move {
        if let Err(error) = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        {
            log::error!("NQ_CANDIDATE_SERVE_FAIL:{error}");
        }
    });
    *WINDOWS_NATIVE_QUEUE_LISTENER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some((port, task));
    log::info!("NQ_CANDIDATE_LISTENING:{port}");
    Ok(())
}

// =============================================================================
// M2 Task 5 · Windows Codex Native Dev 专用 router / listener
// =============================================================================
//
// **与普通 `router()` / `serve()` 完全隔离**：
// * 专用实例**不 `STATE.clone()`**——它自己持有独立 Store、独立 A 源、独立 epoch；
// * 专用 router **不翻转** `candidate_enabled()`，普通 `remote::STATE` 行为零变化；
// * 专用 scope wrapper **不借** `gate::device_cookie_name()` 的全局分支认领 Cookie
//   ——它用**显式参数**（`mam_nq_dev_device`）解析设备凭据；
// * 未挂/不允许的路由**结构性关闭**（文件/附件、问答/审批、终端、控制台、后台
//   worker、任意文件静态，含 API 裸前缀/未知版本），**绝不**把未命中请求降到
//   普通 router。
//
// 专用 router 复用连接总闸门的**会话校验 / 认证 / 吊销 / 同源 / 请求校验**，
// 但命名空间、库、批准与 A 源**全部经参数传入**。

/// 专用形态的服务束实现：持有专用独立 Store、A 专用源与专用 router 装配。
///
/// **不借全局 DB**：专用 Store 是 `DeviceStore::Owned`，落在
/// `<runtime>/.tuvis/tuvis.db`（专用根下的独立库）。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
pub(crate) struct ScopedDevServices {
    /// 专用独立 Store（**不是** `remote::STATE.store`）。
    store: super::pairing::DeviceStore,
    /// 专用 router 的状态（独立 RemoteState：独立 store + A 专用源）。
    state: Arc<RemoteState>,
    /// 专用设备 Cookie 名（`mam_nq_dev_device`）。
    device_cookie_name: &'static str,
    /// 本机批准设备（未批准时 `None`）。
    approved_device: Option<String>,
    /// 批准 A。
    approved_thread_id: String,
    /// 专用 scope 标识（票据/代际绑定用）。
    scope_id: String,
    /// 专用 listener 的预留句柄（由守卫阶段取得）。
    listener: Mutex<Option<tokio::net::TcpListener>>,
    /// 专用监听端口（固定 19431）。
    port: u16,
}

/// 专用独立 Store 的构造：**先只读预检，再允许建表/迁移**（缺口 5）。
///
/// 顺序（不可颠倒）：
/// 1. 库文件必须**已存在**（专用根下批准/配对先发生，库不可能由本函数凭空创建）；
/// 2. **只读**打开（`SQLITE_OPEN_READ_ONLY` + 只读 URI），核：
///    * `PRAGMA database_list` 的 `main` 库路径 = 本策略的 `<root>\.tuvis\tuvis.db`；
///    * 文件身份 `(volume, file index)` 与守卫 permit 携带的一致；
///    * 库内根绑定（`conn_store_bound_to_root`）成立。
/// 3. 预检通过后才以读写方式打开，按 **schema → migration** 顺序建表（调用序与
///    `database::init()` 一致；顺序颠倒会报 "no such table: extensions"）。
///
/// 因此任何身份/根核验失败都发生在**第一次写**之前：拒绝路径不产生已迁移的
/// 半成品库（库文件与 schema 保持调用前形态）。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
fn open_scoped_dev_store(
    db_path: &std::path::Path,
    approved_root: &std::path::Path,
    expected_file_identity: Option<(u64, u64)>,
) -> Result<super::pairing::DeviceStore, String> {
    if !db_path.is_file() {
        return Err("codex_native_dev_store_missing".to_string());
    }
    preflight_scoped_dev_store(db_path, approved_root, expected_file_identity)?;
    let conn = rusqlite::Connection::open(db_path)
        .map_err(|error| format!("codex_native_dev_store_open_failed:{error}"))?;
    crate::database::schema::init(&conn)
        .map_err(|error| format!("codex_native_dev_store_schema_failed:{error}"))?;
    crate::database::migration::migrate(&conn)
        .map_err(|error| format!("codex_native_dev_store_migrate_failed:{error}"))?;
    Ok(super::pairing::DeviceStore::Owned(Arc::new(Mutex::new(conn))))
}

/// 专用库的**只读**身份与根绑定预检（缺口 5 的第一阶段）。
///
/// 只读打开时 SQLite 不会创建文件、不会改写 schema；任何一项不匹配都直接 `Err`，
/// 调用方在**建表/迁移之前**终止。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
fn preflight_scoped_dev_store(
    db_path: &std::path::Path,
    approved_root: &std::path::Path,
    expected_file_identity: Option<(u64, u64)>,
) -> Result<(), String> {
    // 磁盘身份：与守卫 permit 携带的身份逐项比对（拒绝换库/同名替换/换卷）。
    let Some(expected) = expected_file_identity else {
        return Err("codex_native_dev_store_identity_missing".to_string());
    };
    if scoped_dev_file_identity(db_path).as_ref() != Some(&expected) {
        return Err("codex_native_dev_store_identity_mismatch".to_string());
    }
    let flags =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = rusqlite::Connection::open_with_flags(db_path, flags)
        .map_err(|error| format!("codex_native_dev_store_readonly_open_failed:{error}"))?;
    if !crate::remote::codex_native_queue::conn_store_bound_to_root(&conn, approved_root) {
        return Err("codex_native_dev_store_root_mismatch".to_string());
    }
    Ok(())
}

/// 专用 DB 文件的磁盘身份 `(volume serial, file index)`（只读句柄）。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
fn scoped_dev_file_identity(path: &std::path::Path) -> Option<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };

    let file = std::fs::File::open(path).ok()?;
    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file` 持有有效句柄；GetFileInformationByHandle 只填充输出结构。
    unsafe {
        GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut information).ok()?;
    }
    let volume = information.dwVolumeSerialNumber as u64;
    let index = ((information.nFileIndexHigh as u64) << 32) | information.nFileIndexLow as u64;
    (volume != 0 && index != 0).then_some((volume, index))
}

/// 构造专用独立 `RemoteState`。
///
/// **纪律**（设计 §5）：
/// * `store` = 专用独立库；
/// * `session_source` / `fresh_session_source` = **A 专用源**（只返回批准的 A，
///   零通用历史扫描、零补扫）；
/// * `message_source` = A 专用正式消息读源；
/// * `codex_control` = 专用独立 hub（同样用专用 Store）；
/// * `dsh_control` = **禁用** hub（专用形态不挂 DSH 远控面）；
/// * `injector` / `resume_spawner` = 不可用（专用形态不发终端注入、不开窗）；
/// * `path_source` / `archive_*` / `board_*` / `unread_*` = 空源（专用形态不读
///   文件、不归档、不动看板）；
/// * `home_source` = 专用根（**不是**用户真实 home）。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
fn scoped_dev_remote_state(
    store: super::pairing::DeviceStore,
    a_locator: Arc<crate::remote::codex_native_queue_identity::NativeQueueAppThreadLocator>,
    approved_thread_id: String,
    runtime_root: std::path::PathBuf,
) -> Arc<RemoteState> {
    let a_for_sessions = a_locator.clone();
    let a_for_fresh = a_locator.clone();
    // ---- 缺口 2：专用正式消息源**只走隔离读者**，绝不回落父端开库 ----
    //
    // 读者端口是**线程局部**注入缝（`cfg(test)`）——必须在进入 `spawn_blocking`
    // 之前捕获并随闭包持有。捕获失败 ⇒ 源直接 `Err`（不回落
    // `a_locator.read_formal_messages`，那会由父端打开 history 库，违反 reader 边界）。
    let message_locator = a_locator.clone();
    let message_reader_port = {
        #[cfg(windows)]
        {
            crate::remote::codex_native_queue_identity::capture_reader_port()
        }
        #[cfg(not(windows))]
        {
            None
        }
    };
    let approved_for_messages = approved_thread_id.clone();
    // `pin_source` 是 Box<dyn Fn>，会独占捕获一个 store 克隆；不能把字段列表里
    // 后续还要用的 `store` 直接 move 进去。
    let pin_store = store.clone();
    let home_for_scope = runtime_root.to_string_lossy().into_owned();
    Arc::new(RemoteState {
        // A 专用会话源：只返回批准的 A，零通用扫描、零补扫请求。
        session_source: Box::new(move || a_for_sessions.a_session_source()),
        fresh_session_source: Box::new(move || a_for_fresh.a_session_source()),
        pairing_counter: Box::new(|| Vec::new()),
        board_hidden_ids: Box::new(Vec::new),
        board_hidden_hide: Arc::new(|_| 0),
        board_hidden_unhide: Arc::new(|_| 0),
        // 专用形态不改未读池：缝签名返回 `()`，不是 `Result`。
        unread_mark_read: Arc::new(|_, _, _| ()),
        session_close: Arc::new(|_| Err("codex_native_dev_session_close_disabled".into())),
        store: store.clone(),
        host_source: Box::new(|| serde_json::json!({})),
        // A 专用正式消息源：只读 A，别的会话一律拒绝；**正文只来自隔离读者**
        // （`ReadMessagesA`）。端口缺席/调用失败一律 `Err`——不得回落到通用历史，
        // 不得让父端打开 history 库。
        message_source: Box::new(move |tool: &str, sid: &str, limit: usize| {
            if tool != "codex" || sid != approved_for_messages {
                return Err("codex_native_dev_thread_not_approved".into());
            }
            let Some(client) = message_reader_port.as_ref() else {
                return Err("codex_native_dev_reader_port_unavailable".into());
            };
            message_locator
                .read_messages_via_reader_with(client, limit)
                .map_err(|error| {
                    // 只投影既有稳定 reason code，不泄漏会话/路径/正文。
                    format!(
                        "codex_native_dev_reader_failed:{}",
                        error.locator_error().reason_code()
                    )
                })
        }),
        // 专用形态关闭文件路径读取：按 `PathSourceFn` 的三参签名返回空表 + 未截断。
        path_source: Box::new(|_, _, _| (Vec::new(), false)),
        watcher_tx: super::watcher::event_sender(),
        sse_registry: Arc::new(SseRegistry::default()),
        max_devices_source: Box::new(|| 1),
        pin_limiter: Mutex::new(crate::remote::pin::PinRateLimiter::new()),
        global_pin_limiter: Mutex::new(crate::remote::pin::PinRateLimiter::global()),
        // PIN 源读**专用库**（不读日用全局库）。
        pin_source: Box::new(move || {
            pin_store.with(|conn| {
                crate::database::dao::settings::get_setting_conn(conn, "remote.access_pin")
            })
        }),
        now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
        via_hosts_source: Box::new(|| None),
        rate_bucket_channels_source: Box::new(Default::default),
        // 专用形态**不发终端注入、不开窗**：注入器与 resume 缝全部关闭。
        injector: Arc::new(crate::inject::engine::RealInjector),
        resume_spawner: Arc::new(|_| Err("codex_native_dev_resume_disabled".into())),
        archive_source: Box::new(Vec::new),
        // 专用形态不动归档：缝签名直接返回删除计数 `usize`。
        archive_delete: Arc::new(|_| 0),
        confirm_probe: Arc::new(|_, _, _| false),
        dialog_probe: Arc::new(|_, _| None),
        screen_probe: Arc::new(|_, _| None),
        capability_table: crate::inject::capability::new_table(),
        create_hub: Arc::new(CreateTaskHub::stub()),
        // 读取范围基准 = 专用根（**不是**用户真实 home）。
        home_source: Box::new(move || Some(home_for_scope.clone())),
        ui_config_source: Box::new(|| None),
        subagent_source: std::collections::HashMap::new(),
        subagent_message_source: std::collections::HashMap::new(),
        // 专用独立 hub：动作账本与设备表同在专用库。
        codex_control: Arc::new(super::codex_ipc::CodexControlHub::production(store.clone())),
        // DSH 远控面在专用形态**整体关闭**。
        dsh_control: crate::services::dsh_control::DshControlHub::disabled_arc(),
        dsh_console_mount: None,
        dsh_console_upstream_source: None,
        dsh_auto_adapt_source: Arc::new(|| false),
        desktop_language: super::language::LanguageSource::default(),
        opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(store)),
    })
}

/// 专用形态把**已核验的专用设备身份**交给下游 handler 的唯一出口（缺口 3）。
///
/// 下游 `device_identity` 只认 `gate::device_cookie_name()`（专用进程里 = 日用规范
/// 名），并不知道专用 Cookie 名。这里在**通过专用库 + 专用批准**核验后，把请求的
/// Cookie 头**整体替换**成单一规范名凭据：
/// * 客户端带来的任何规范名 Cookie 一律丢弃（防走私：不能同时用 `mam_device`
///   冒充另一设备）；
/// * 下游拿到的设备就是本机批准设备，且 `state.store` 是专用库——不可能回看普通
///   配对库。
///
/// 失败（构造头失败）→ 403，不继续。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
fn scoped_dev_canonicalize_identity(
    req: &mut axum::extract::Request,
    device: &str,
) -> Result<(), Response> {
    use axum::http::{header, HeaderValue};
    let canonical = super::gate::device_cookie_name();
    let value = format!("{canonical}={device}");
    let Ok(value) = HeaderValue::from_str(&value) else {
        return Err(axum::http::StatusCode::FORBIDDEN.into_response());
    };
    let headers = req.headers_mut();
    headers.remove(header::COOKIE);
    headers.insert(header::COOKIE, value);
    Ok(())
}

/// 专用形态的**设备凭据解析**（**不借** `gate::device_cookie_name()` 的全局分支）。
///
/// 只认专用 Cookie 名 `mam_nq_dev_device`；日用 `mam_device` 与 M1
/// `mam_nq_candidate_device` 都**不**认领（端口不隔离 Cookie 名，必须显式区分）。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
fn scoped_dev_extract_device(
    headers: &axum::http::HeaderMap,
    cookie_name: &str,
) -> Option<String> {
    use axum::http::header;
    let prefix = format!("{cookie_name}=");
    let raw = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .map(str::trim)
        .find_map(|value| value.strip_prefix(prefix.as_str()))?;
    let value = raw.trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// 专用形态的**连接总闸门**：会话校验、认证、吊销与批准判定。
///
/// 与普通 `gate` 同纪律（不变量 G1：请求头/来源地址/进程归属**不得**参与鉴权判定），
/// 但**判据全部来自专用库与专用批准文件**：
/// * `/pair/pin` 是换凭据入口（PIN 即凭据），放行；
/// * `/pair/status` 允许**未批准**的已配对设备通过（只回它自己的等待状态）；
/// * 其余端点要求：设备行存在 + 未吊销 + 未过期 **且** 该设备**就是**本机批准
///   的设备；
/// * 线程参数必须**逐字等于**批准的 A。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
async fn scoped_dev_gate(
    axum::extract::State(state): axum::extract::State<Arc<RemoteState>>,
    axum::Extension(scope): axum::Extension<Arc<ScopedDevScope>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let path = req.uri().path().to_string();
    let method = req.method().clone();
    let pair_pin_route = path == "/pair/pin" && method == axum::http::Method::POST;
    let pair_status_route = path == "/pair/status" && method == axum::http::Method::GET;
    if pair_pin_route {
        return next.run(req).await;
    }
    let Some(device) = scoped_dev_extract_device(req.headers(), scope.device_cookie_name) else {
        return if pair_status_route {
            api::json_no_store(
                axum::http::StatusCode::FORBIDDEN,
                serde_json::json!({ "error": "pairing_invalid" }),
            )
        } else {
            axum::http::StatusCode::FORBIDDEN.into_response()
        };
    };
    let now = chrono::Utc::now().timestamp_millis();
    let approved = scope.approved_device.as_deref() == Some(device.as_str());
    // 有效判定与滑动续期合并进**同一个** with 闭包（`with` 持锁不可重入）。
    let outcome = state.store.with(|conn| {
        let valid = super::pairing::device_valid(conn, &device, now);
        if valid && approved && !pair_status_route {
            super::pairing::touch_device(conn, &device, now);
        }
        valid
    });
    if !outcome {
        return if pair_status_route {
            api::json_no_store(
                axum::http::StatusCode::FORBIDDEN,
                serde_json::json!({ "error": "pairing_invalid" }),
            )
        } else {
            axum::http::StatusCode::FORBIDDEN.into_response()
        };
    }
    if !approved && !pair_status_route {
        // 已配对、待本机批准：结构化 403（不含 A、会话数据或票据）。
        return api::json_no_store(
            axum::http::StatusCode::FORBIDDEN,
            serde_json::json!({ "error": "codex_native_dev_device_pending_approval" }),
        );
    }
    // ---- 缺口 3：专用 Cookie 必须对应「专用批准设备 + 专用 scope」----
    //
    // 走到这里的请求已同时满足：专用 Cookie 名命中、专用库里该设备行有效；
    // 非 pair/status 还要求它与本机批准文件逐字一致。下面把请求凭据**规范成
    // 专用进程的规范 Cookie 名**，让下游 handler（`device_identity` /
    // `pair_status`）只看到这一个已核验设备：
    // * 下游读的是 `state.store`（专用库），不可能回看普通配对库；
    // * 客户端自带的规范名 Cookie 被整体丢弃，无法走私第二身份。
    let mut req = req;
    if let Err(response) = scoped_dev_canonicalize_identity(&mut req, &device) {
        return response;
    }
    // 线程族端点的 `session_id` 必须**逐字等于**批准的 A（不猜、不放宽）。
    if matches!(
        path.as_str(),
        "/codex/thread" | "/codex/thread/messages" | "/codex/thread/events"
    ) {
        #[derive(serde::Deserialize)]
        struct ThreadSessionQuery {
            session_id: Option<String>,
        }
        let requested = axum::extract::Query::<ThreadSessionQuery>::try_from_uri(req.uri())
            .ok()
            .and_then(|axum::extract::Query(query)| query.session_id)
            .map(|value| value.trim().to_string());
        if requested.as_deref() != Some(scope.approved_thread_id.as_str()) {
            return axum::http::StatusCode::FORBIDDEN.into_response();
        }
    }
    next.run(req).await
}

/// 专用 `/pair/status`：只回**本设备自身**的配对状态。
///
/// 与普通 `api::pair_status` 的差别：批准判定只来自**专用 scope**（批准文件 +
/// 专用库），绝不回看普通配对库，也不受普通 `candidate_enabled()` 分支影响。
/// gate 已把 Cookie 规范成唯一设备名，这里只做只读判定。
///
/// 门控必须与 `ScopedDevScope` 定义逐字一致：该 handler 的类型签名引用
/// `Arc<ScopedDevScope>`，类型未编入时本函数也必须一起消失，否则普通
/// Windows debug/release 会因悬空类型而无法构建。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
async fn scoped_dev_pair_status(
    axum::extract::State(state): axum::extract::State<Arc<RemoteState>>,
    axum::Extension(scope): axum::Extension<Arc<ScopedDevScope>>,
    headers: axum::http::HeaderMap,
) -> Response {
    let Some(device) = super::gate::extract_device(&headers) else {
        return api::json_no_store(
            axum::http::StatusCode::FORBIDDEN,
            serde_json::json!({ "error": "forbidden" }),
        );
    };
    let now = chrono::Utc::now().timestamp_millis();
    if !state.store.with(|conn| super::pairing::device_valid(conn, &device, now)) {
        return api::json_no_store(
            axum::http::StatusCode::FORBIDDEN,
            serde_json::json!({ "error": "pairing_invalid" }),
        );
    }
    let approved = scope.approved_device.as_deref() == Some(device.as_str());
    api::json_no_store(
        axum::http::StatusCode::OK,
        serde_json::json!({
            "paired": true,
            "approved": approved,
            "hostId": super::codex_uia_scope::HOST_ID,
            "candidateMode": "codex_native_dev",
        }),
    )
}

/// 专用形态的**正式历史只读**端点（`GET /m/api/v1/session-messages`）。
///
/// ## 为什么不能复用共享 handler
///
/// 共享 `api::session_messages` 在 App 形态下会经 `read_session_messages_core_for_form`
/// → `candidate_read_scope` / `st.home_source` 打开「隔离运行根」下的历史库。专用
/// 实例**不设全局 `candidate_enabled()`**（专用与 M1 隔离是设计），那条路径于是既
/// 找不到库（404），也绕过了已在 `scoped_dev_remote_state` 里装好的 reader-only
/// `message_source`——后者才是专用形态唯一允许的正文来源（`ReadMessagesA`）。
///
/// ## 安全边界（不放宽）
///
/// * 设备鉴权已由 `scoped_dev_gate` 前置完成（批准设备 + 专用 Store），这里只复核
///   会话资格：`agent_type == "codex"` 且 `session_id` 逐字等于批准线程 A。
/// * 拒绝显式选择父端 SQLite 读源（`codex_saved_source=thread_history`）与
///   `instanceId`：专用形态不允许父端开库。
/// * 读者失败**只返回失败**，不回退父端开库、rollout 或普通 router。
///
/// 门控必须与 `ScopedDevScope` 定义**逐字一致**：本 handler 的类型签名引用
/// `Arc<ScopedDevScope>`，类型未编入时本函数也必须一起消失（2026-12-10 实测
/// `--features hook-listener,windows-codex-dev-policy` 单编即因缺此门失败）。
/// 注意：这里**不得**加入普通 dev 的两个新特性——`ScopedDevScope` 只在专用门内
/// 存在，普通构建编入本函数会重新引入悬空类型。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
async fn scoped_dev_session_messages(
    axum::extract::State(state): axum::extract::State<Arc<RemoteState>>,
    axum::Extension(scope): axum::Extension<Arc<ScopedDevScope>>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    use axum::response::IntoResponse;
    let bad_request = || {
        api::json_no_store(
            axum::http::StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "bad_request" }),
        )
    };
    let Some(agent) = params
        .get("agent_type")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    else {
        return bad_request();
    };
    let Some(session_id) = params
        .get("session_id")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    else {
        return bad_request();
    };
    let limit = params
        .get("limit")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(200)
        .clamp(1, 1000);

    // 只接受批准线程 A 的 codex 正式源。
    if agent != "codex" || session_id != scope.approved_thread_id {
        return api::json_no_store(
            axum::http::StatusCode::FORBIDDEN,
            serde_json::json!({ "error": "forbidden" }),
        );
    }
    // 专用形态禁止父端开库：显式 SQLite 读源与实例选择一律拒绝。
    if params
        .get("codex_saved_source")
        .is_some_and(|value| value == "thread_history")
        || params.contains_key("instanceId")
    {
        return api::json_no_store(
            axum::http::StatusCode::FORBIDDEN,
            serde_json::json!({ "error": "forbidden" }),
        );
    }

    // reader-only 读源：`spawn_blocking` 内同步调用隔离读者（预算在读者侧）。
    // 失败只投影稳定 reason code，不泄漏会话/路径/正文，也不回退其它读源。
    let state_for_read = state.clone();
    let agent_owned = agent.to_owned();
    let sid_owned = session_id.to_owned();
    let read = tokio::task::spawn_blocking(move || {
        api::read_session_messages_core(&state_for_read, &agent_owned, &sid_owned, limit)
    })
    .await;
    let page = match read {
        Ok(Ok(page)) => page,
        Ok(Err(reason)) => {
            // 只记脱敏 reason code 到日志（不含会话/路径/正文）；对外维持既有
            // `history_unavailable`，不把兜底定位错误变成新契约。
            log::warn!("专用 dev 正式历史读取失败: reason={reason}");
            return api::json_no_store(
                axum::http::StatusCode::NOT_FOUND,
                serde_json::json!({ "error": "history_unavailable" }),
            );
        }
        Err(_) => {
            log::error!("专用 dev 正式历史读取任务异常: reason=codex_app_read_task_failed");
            return api::json_no_store(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({ "error": "read_task_failed" }),
            );
        }
    };

    // 响应形状与共享 handler 一致（`messages`/`truncated` + 可选
    // `codexSavedSource`/`olderBefore`），并保留 `no-store`。
    let mut payload = serde_json::json!({
        "messages": page.messages,
        "truncated": page.truncated,
    });
    if let Some(source) = page.codex_saved_source {
        payload["codexSavedSource"] = serde_json::json!(source);
    }
    if let Some(cursor) = page.older_before {
        payload["olderBefore"] = serde_json::json!(cursor);
    }
    (
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        axum::Json(payload),
    )
        .into_response()
}

/// 专用形态的**Cookie 名重写**中间件（缺口 3 的另一半）。
///
/// `api::pair_pin` 下发凭据时统一用 `gate::device_cookie_name()`（专用进程里是
/// 日用规范名）。专用 listener 必须只下发**专用** Cookie 名
/// `mam_nq_dev_device`，否则手机拿到的凭据名与专用 gate 的解析名不一致。
///
/// 这里只做响应头的名字替换，不改值/路径/属性；同时把上游可能残留的规范名
/// `Set-Cookie` 一并改写，避免同一响应出现两种名字。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
async fn scoped_dev_cookie_name_rewrite(
    axum::Extension(scope): axum::Extension<Arc<ScopedDevScope>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    use axum::http::header;
    let canonical = super::gate::device_cookie_name();
    let dedicated = scope.device_cookie_name;
    let mut response = next.run(req).await;
    if canonical == dedicated {
        return response;
    }
    let prefix = format!("{canonical}=");
    let replacement = format!("{dedicated}=");
    let values: Vec<axum::http::HeaderValue> = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .map(|value| {
            let rewritten = value
                .strip_prefix(prefix.as_str())
                .map(|rest| format!("{replacement}{rest}"))
                .unwrap_or_else(|| value.to_string());
            axum::http::HeaderValue::from_str(&rewritten)
        })
        .collect::<Result<Vec<_>, _>>()
        .unwrap_or_default();
    if !values.is_empty() {
        response.headers_mut().remove(header::SET_COOKIE);
        for value in values {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    response
}

/// 专用形态的**作用域上下文**（命名空间、库、批准与 A 源全部**经参数**传入）。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
pub(crate) struct ScopedDevScope {
    /// 专用设备 Cookie 名。
    pub device_cookie_name: &'static str,
    /// 本机批准设备。
    pub approved_device: Option<String>,
    /// 批准 A。
    pub approved_thread_id: String,
    /// 专用 scope 标识（票据/代际绑定用）。
    pub scope_id: String,
}

/// 专用形态的**结构性关闭** fallback。
///
/// 命中它的请求一律 403（**不**回落普通 router，**不**返回静态内容）。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
async fn scoped_dev_closed() -> Response {
    axum::http::StatusCode::FORBIDDEN.into_response()
}

/// 专用形态的**顶层 fallback**：只放行 `/m` 入口与白名单静态资源，其余结构性关闭。
///
/// 与普通 `static_fallback` 的差别：普通形态会把 `/m/<未知路径>` 回落成入口 HTML
/// （SPA 壳），专用形态**不做**该回落（未知路径一律关闭），且 API 裸前缀与未知
/// 版本一律 403。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
async fn scoped_dev_static_fallback(uri: axum::http::Uri) -> Response {
    use crate::remote::windows_codex_dev_runtime as dev;
    let path = uri.path();
    match dev::dev_top_route_verdict(path) {
        dev::DevTopRouteVerdict::Entry => mobile_index().await,
        dev::DevTopRouteVerdict::StaticAsset => match path.strip_prefix("/m/") {
            Some(rest) => serve_asset(rest).await,
            None => axum::http::StatusCode::NOT_FOUND.into_response(),
        },
        dev::DevTopRouteVerdict::StructurallyClosed => {
            // API 裸前缀与未知版本在此收口（绝不落到静态面）。
            if path == "/m/api" || path.starts_with("/m/api/") {
                return axum::http::StatusCode::FORBIDDEN.into_response();
            }
            axum::http::StatusCode::NOT_FOUND.into_response()
        }
    }
}

#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
impl ScopedDevServices {
    /// 组装专用 router：最小 `/m` 面 + 结构性关闭。
    fn build_router(&self) -> Result<Router, String> {
        use crate::remote::windows_codex_dev_runtime as dev;
        let scope = Arc::new(ScopedDevScope {
            device_cookie_name: self.device_cookie_name,
            approved_device: self.approved_device.clone(),
            approved_thread_id: self.approved_thread_id.clone(),
            scope_id: self.scope_id.clone(),
        });
        // 专用 API 子路由：只挂**允许表**内的端点。
        // 未挂的文件/附件、问答/审批、终端、控制台、后台 worker 路由**结构性缺席**。
        let api = Router::new()
            .route("/pair/pin", axum::routing::post(api::pair_pin))
            // 专用 `/pair/status`：批准判定只来自专用 scope（不回看普通配对库）。
            .route("/pair/status", axum::routing::get(scoped_dev_pair_status))
            .route("/host", axum::routing::get(api::host))
            .route("/channel", axum::routing::get(api::channel_info))
            .route("/ui-config", axum::routing::get(api::ui_config))
            .route("/sessions", axum::routing::get(api::sessions))
            // 专用消息路由：**只走 reader-only `message_source`**（`ReadMessagesA`）。
            // 共享 `api::session_messages` 对 App 形态会经 `candidate_read_scope` /
            // `home_source` 打开隔离运行根下的历史——专用实例不设全局
            // `candidate_enabled()`，那条路径既找不到库、也绕过隔离读者。
            .route(
                "/session-messages",
                axum::routing::get(scoped_dev_session_messages),
            )
            .route("/session-send-info", axum::routing::get(api::session_send_info))
            .route("/session-send", axum::routing::post(api::session_send))
            .route("/codex/thread", axum::routing::get(super::codex_ipc::thread_state))
            .route(
                "/codex/thread/events",
                axum::routing::get(super::codex_ipc::thread_events),
            )
            .route("/codex/action", axum::routing::get(super::codex_ipc::action_status))
            // 内层 fallback：未知 API 路径结构性关闭（**不**裸奔 200）。
            .fallback(scoped_dev_closed)
            .layer(axum::middleware::from_fn_with_state(
                self.state.clone(),
                scoped_dev_gate,
            ))
            .layer(axum::middleware::from_fn(
                scoped_dev_cookie_name_rewrite,
            ))
            .layer(axum::Extension(scope))
            .with_state(self.state.clone());
        let _ = dev::DEV_ALLOWED_API_ROUTES;
        Ok(Router::new()
            .nest("/m/api/v1", api)
            // API 裸前缀（含尾斜杠）显式收口。
            .route("/m/api/v1/", axum::routing::any(scoped_dev_closed))
            .route("/m", axum::routing::get(mobile_index))
            .fallback(scoped_dev_static_fallback)
            .with_state(self.state.clone()))
    }

    /// **启动恢复**：用**专用 Store** 同步完成持久动作恢复（原 `server.rs` 的
    /// `recover_native_queue_actions` 语义）。
    ///
    /// **失败即关闭预留 listener、拒发布 ready、不接受任何业务请求**（缺口 4）：
    /// * 恢复失败时把已预约的监听句柄**取走并 drop**（释放保留句柄），使已绑定
    ///   socket 不会有任何待连接请求被处理；
    /// * 同时清空实际监听状态槽，`windows_codex_native_dev_listening_port()` 保持
    ///   `None`——启动链的 ready 断言随后必然失败并终止进程。
    fn recover_pending_actions(&self) -> Result<(), String> {
        let now = chrono::Utc::now().timestamp_millis();
        match self.store.with(|conn| {
            crate::remote::codex_native_queue_delivery::recover_native_queue_actions(conn, now)
        }) {
            Ok(0) => Ok(()),
            Ok(converged) => {
                log::warn!("CODEX_NATIVE_DEV_RECOVERED_INTERRUPTED:{converged}");
                Ok(())
            }
            Err(error) => {
                log::error!("CODEX_NATIVE_DEV_RECOVERY_FAILED:{error}");
                // 恢复失败：**释放保留句柄**（不发布 ready、不接受任何业务请求）。
                let mut slot = self.listener.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(listener) = slot.take() {
                    drop(listener);
                }
                drop(slot);
                // ready 状态：恢复尚未通过之前绝不允许出现 Some（显式清空 + 记录
                // 未就绪代际，双重保证 `windows_codex_native_dev_listening_port()`
                // 不会返回端口）。
                *WINDOWS_CODEX_NATIVE_DEV_LISTENER
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = None;
                Err(format!("CODEX_NATIVE_DEV_RECOVERY_FAILED:{error}"))
            }
        }
    }

    /// 用已保有的监听句柄 serve（**最后一步**）。
    fn serve_listener(&self) -> Result<(), String> {
        let listener = {
            let mut slot = self.listener.lock().unwrap_or_else(|e| e.into_inner());
            slot.take()
        }
        .ok_or_else(|| "CODEX_NATIVE_DEV_LISTEN_ALREADY_STARTED".to_string())?;
        // 缺口 1 的最后一道：实际 socket 端口必须仍是 19431。
        let bound = listener
            .local_addr()
            .map_err(|error| format!("CODEX_NATIVE_DEV_LISTEN_ADDR_UNVERIFIED:{error}"))?;
        if bound.port() != self.port || bound.port() != dev_port_check() {
            return Err("CODEX_NATIVE_DEV_LISTEN_ADDR_MISMATCH".to_string());
        }
        let app = self.build_router()?;
        let task = tokio::spawn(async move {
            if let Err(error) = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            {
                log::error!("CODEX_NATIVE_DEV_SERVE_FAIL:{error}");
            }
        });
        // ready 只在**监听任务已 spawn** 之后发布（恢复失败不可能走到这里）。
        *WINDOWS_CODEX_NATIVE_DEV_LISTENER
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((bound, task));
        // 同时登记本次专用启动的**批准事实**，供路由编排层对位。
        //
        // 为什么需要：编排层的 `detect_runtime` 原先只能从 `session.id` 推
        // `approved_thread`，再拿它与 `session.id` 比较——同义反复、永远相等，
        // 等于没有校验「请求的线程就是本机批准的那个 A」。这里把 permit 链
        // 认可的 `approved_thread_id` / `scope_id` 暴露为只读登记，让编排层能
        // 用真实批准 A 对位（`ScopedDevServices` 的字段本就来自 `ScopedDevPolicy`，
        // 而 policy 的 `approved_thread_id` 由 `ScopedDevStartupPermit` 复核过）。
        *WINDOWS_CODEX_NATIVE_DEV_APPROVED_ACCOUNT
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((
            self.approved_thread_id.clone(),
            self.scope_id.clone(),
        ));
        log::info!("CODEX_NATIVE_DEV_LISTENING:{bound}");
        Ok(())
    }
}

/// 本次专用启动的批准事实：`(approved_thread_id, scope_id)`。
///
/// 由 `ScopedDevServices::serve_listener` 在监听就绪时写入；进程退出即消失。
/// 只读消费方是路由编排层（`codex_app_text_orchestrator::detect_runtime`），
/// 用来把「请求的线程」对位到「本机批准的原线程 A」。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
static WINDOWS_CODEX_NATIVE_DEV_APPROVED_ACCOUNT: Mutex<Option<(String, String)>> = Mutex::new(None);

/// 读取本次专用启动的批准事实（批准 A + scope id）。未就绪 = `None`。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
pub fn windows_codex_native_dev_approved_account() -> Option<(String, String)> {
    WINDOWS_CODEX_NATIVE_DEV_APPROVED_ACCOUNT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// 固定端口（与 `windows_codex_dev_runtime::FIXED_LISTEN_PORT` 同值；此处只用于
/// 兜底断言，不改端口选择逻辑）。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
fn dev_port_check() -> u16 {
    crate::remote::windows_codex_dev_runtime::FIXED_LISTEN_PORT
}

/// 专用 listener 的实际监听状态（**已绑定地址** + serve 任务）。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
static WINDOWS_CODEX_NATIVE_DEV_LISTENER: Mutex<
    Option<(std::net::SocketAddr, tokio::task::JoinHandle<()>)>,
> = Mutex::new(None);

/// 专用形态实际监听完成的端口（**不能用配置的端口冒充已启动**）。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
pub fn windows_codex_native_dev_listening_port() -> Option<u16> {
    windows_codex_native_dev_listening_addr().map(|addr| addr.port())
}

/// 专用形态实际监听完成的**绑定地址**（ready 断言的权威源）。
///
/// serve 任务已退出 ⇒ 立即清空并返回 `None`；恢复失败路径也会显式清空。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
pub fn windows_codex_native_dev_listening_addr() -> Option<std::net::SocketAddr> {
    let mut slot = WINDOWS_CODEX_NATIVE_DEV_LISTENER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if slot.as_ref().is_some_and(|(_, task)| task.is_finished()) {
        *slot = None;
    }
    slot.as_ref().map(|(addr, _)| *addr)
}

/// **专用形态的服务束实现**（`ScopedDevRuntimeServices`）。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
impl super::windows_codex_dev_runtime::ScopedDevRuntimeServices for ScopedDevServices {
    fn build_router(
        self: std::sync::Arc<Self>,
    ) -> Result<axum::Router, super::windows_codex_dev_runtime::DevRuntimeError> {
        // 必须显式走 inherent 方法：`self.build_router()` 会优先命中这里同名的
        // trait 方法（receiver 就是 Arc<Self>），造成自递归直到栈溢出。
        ScopedDevServices::build_router(self.as_ref())
            .map_err(|_| super::windows_codex_dev_runtime::DevRuntimeError::ListenFailed)
    }

    fn recover_pending_actions(
        &self,
    ) -> Result<(), super::windows_codex_dev_runtime::DevRuntimeError> {
        ScopedDevServices::recover_pending_actions(self)
            .map_err(|_| super::windows_codex_dev_runtime::DevRuntimeError::RecoveryFailed)
    }

    fn serve_listener(
        self: std::sync::Arc<Self>,
    ) -> Result<(), super::windows_codex_dev_runtime::DevRuntimeError> {
        // 同上：显式指向 inherent 方法，避免 trait 转发自递归。
        ScopedDevServices::serve_listener(self.as_ref())
            .map_err(|_| super::windows_codex_dev_runtime::DevRuntimeError::ListenFailed)
    }
}

/// **专用 dev 的生产装配**：构造专用独立 Store、A 专用源与专用服务束。
///
/// **不借全局 DB**：专用 Store 落在 `<runtime>/.tuvis/tuvis.db`。
/// **不 `STATE.clone()`**：专用 `RemoteState` 是独立构造的。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
pub(crate) fn assemble_scoped_dev_services(
    policy: &super::windows_codex_dev_runtime::ScopedDevPolicy,
    a_locator: Arc<crate::remote::codex_native_queue_identity::NativeQueueAppThreadLocator>,
    listener: std::net::TcpListener,
) -> Result<
    std::sync::Arc<dyn super::windows_codex_dev_runtime::ScopedDevRuntimeServices>,
    String,
> {
    // 统一使用**规范根**：`conn_store_bound_to_root` 的生产分支要求 `PRAGMA
    // database_list` 的 main 库规范化后逐字等于 `<root>\.tuvis\tuvis.db`，
    // 未规范化的守卫文本会因 `\\?\` 前缀差异误拒。
    let canonical_root = std::fs::canonicalize(policy.runtime_root())
        .map_err(|error| format!("codex_native_dev_store_root_canonicalize_failed:{error}"))?;
    let store = open_scoped_dev_store(
        policy.db_path(),
        &canonical_root,
        policy.db_file_identity(),
    )?;
    // 专用形态**不借** M1 的 `approved_device_for_store`（它读 M1 批准文件且受
    // `candidate_enabled()` 门控）：批准设备来自**守卫 permit 的绑定事实**，并在
    // 装配阶段用实际打开的专用库再核一次「设备行有效 + 库绑定本根」。两者任一
    // 不成立 ⇒ `None`（router 对所有非 pair/status 请求一律 403）。
    let now = chrono::Utc::now().timestamp_millis();
    let approved_device = store
        .with(|conn| {
            crate::remote::codex_native_queue::conn_store_bound_to_root(conn, &canonical_root)
                && super::pairing::device_valid(conn, policy.approved_device_id(), now)
                && policy.approved_device_file().is_file()
        })
        .then(|| policy.approved_device_id().to_owned());
    let approved_thread_id = policy.approved_thread_id().to_owned();
    let scope_id = format!(
        "codex-native-dev:{}",
        policy.approved_thread_id()
    );
    let state = scoped_dev_remote_state(
        store.clone(),
        a_locator,
        approved_thread_id.clone(),
        policy.runtime_root().to_path_buf(),
    );
    listener
        .set_nonblocking(true)
        .map_err(|error| format!("CODEX_NATIVE_DEV_LISTEN_NONBLOCK_FAILED:{error}"))?;
    let listener = tokio::net::TcpListener::from_std(listener)
        .map_err(|error| format!("CODEX_NATIVE_DEV_LISTEN_CONVERT_FAILED:{error}"))?;
    Ok(std::sync::Arc::new(ScopedDevServices {
        store,
        state,
        device_cookie_name: policy.device_cookie_name(),
        approved_device,
        approved_thread_id,
        scope_id,
        listener: Mutex::new(Some(listener)),
        port: policy.listen_addr().port(),
    }))
}

pub async fn serve(bind: &str, port: u16, state: Arc<RemoteState>) -> Result<(), String> {
    #[cfg(windows)]
    if super::codex_uia_scope::blocks_attachment_upload() {
        return Err("UIA_CANDIDATE_REQUIRES_DEDICATED_LISTENER".into());
    }
    #[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
    if std::env::var(super::codex_native_queue::ENV_SEND).as_deref() == Ok("1")
        || super::codex_native_queue_identity::established().is_some()
    {
        return Err("NQ_CANDIDATE_REQUIRES_DEDICATED_LISTENER".into());
    }
    // ---- P0-5：普通 Windows dev 的**就绪前保守恢复** ----
    //
    // 在 `axum::serve` 之前、原生资格放行之前，对普通运行态做一次只读恢复：
    // * 只按持久事实把中断动作收敛到「可核对 / 未知」，**不派出**任何新动作；
    // * 恢复失败则**不发布**普通原生资格（`mark_ready` 不置位 ⇒ GET 一律拒绝），
    //   已登记动作的未决屏障原样保留（未知不洗成未发送、不重试）。
    #[cfg(all(
        windows,
        debug_assertions,
        any(
            feature = "windows-codex-ordinary-native-dev",
            feature = "windows-codex-native-core",
            test
        )
    ))]
    {
        // **仅普通运行态已装配时**才进恢复门：未装配（M1/专用 dev/非普通实例）
        // 不进本门，也不改全局恢复状态。
        if super::ordinary_dev_native_send::assembled() {
            // 新监听 = 新会话：先重置为「未恢复」，恢复成功才置 Ready。
            // 否则上一轮监听留下的 Ready 会让本次请求在恢复完成前就被放行。
            super::ordinary_dev_native_send::mark_recovering();
            let recovered = state.store.with(|conn| {
                super::codex_native_queue_delivery::recover_native_queue_actions(
                    conn,
                    (state.now_source)(),
                )
            });
            match recovered {
                Ok(_) => super::ordinary_dev_native_send::mark_recovered_ready(),
                Err(_) => {
                    // 恢复失败：明确保持未就绪（不发资格、不清屏障、不重派）。
                    log::error!("普通 dev 原生队列恢复失败：保持未就绪，不发布原生资格");
                    super::ordinary_dev_native_send::mark_recovery_failed();
                }
            }
        }
    }
    let listener = tokio::net::TcpListener::bind((bind, port))
        .await
        .map_err(|e| format!("RSERVER_BIND_FAIL: 绑定 {bind}:{port} 失败: {e}"))?;
    // M3 Task 5：事件桥在**绑定成功后**启动（幂等——全局 Once 保证扫描循环全进程只
    // spawn 一次）。放在 bind 之后：端口被占等启动失败不遗留 2s 会话扫描（扫描是重活，
    // 单飞与节奏见 adapter::scan_bus）；watcher 生命周期随进程结束，
    // stop_server 不显式停止（关闭远程后循环仍扫描，为已有取舍）
    // 重活（会话扫描、Codex 调度恢复、outbox 消费者）在监听绑定后另起任务装配：
    // 真实账本/大量历史可能让初始化阻塞数十秒，不能把 HTTP 可用性绑在它后面。
    let setup_state = state.clone();
    tokio::spawn(async move {
        super::watcher::SessionWatcher::start();
        crate::inject::queue::spawn_flush_loop(setup_state.clone());
        setup_state.codex_control.start(setup_state.clone());
        let weak = Arc::downgrade(&setup_state);
        setup_state.opencode_native.start_outbox(Arc::new(move || {
            weak.upgrade()
                .map(|st| (st.session_source)().sessions)
                .unwrap_or_default()
        }));
    });
    axum::serve(
        listener,
        router_with_static(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
    .map_err(|e| format!("serve: {e}"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    // M4 T0a（编译硬阻断补 import，先例同上）：SSE 流逐帧消费需要 StreamExt::next
    use futures::StreamExt as _;

    /// 测试装配用的完整 RemoteState（内存设备库，零接触真实 ~/.tuvis）。
    ///
    /// `pub(crate)`：配对状态路由的候选/普通回归（`remote::api` 内嵌测试）复用同一
    /// 装配，避免第二份字段漂移。仅测试构建可见。
    pub(crate) fn test_state() -> Arc<RemoteState> {
        Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: vec![],
                total_count: 7,
                waiting_count: 0,
            }),
            fresh_session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: vec![],
                total_count: 7,
                waiting_count: 0,
            }),
            store: crate::remote::pairing::DeviceStore::memory(), // 内存库——测试不碰真实 ~/.tuvis
            // M7 Task 5：注入器缝——本组测试不触 flush 路径，用生产占位
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            // R5 一键 resume spawn 缝（Task 11）：本组测试不触 session-open，注 no-op 桩
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            // C6：create 缝束缺省 stub（任务簿+发现/pid/工具探测/步距缝），仅
            // session-create 用例就地覆盖
            create_hub: create_hub_stub(),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            // A1 写入确认缝（M9R Task 5）：测试恒命中（首轮即中，零延迟零等待）
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            // 丁T3：本组测试的对话框在场探针缺省「无法判定」（None）——控制类注入
            // 照常投递；「在场即拒」的用例就地建 state 覆盖为假体（见 mode_switch_* 用例）
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": { "name": "test-host", "platform": "macos", "version": "0.0.0-test" },
                    "enabledTools": ["claude"]
                })
            }),
            // M3 Task 7：本组测试不触 /session-messages，注入恒 Err 的桩
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            // 本组测试不触 /session-files /file：注入恒空的路径源
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            // M3 Task 5：测试用空事件通道（不启动 watcher——零后台扫描）
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            // M4 T0a（brief 指定）：本任务新增字段，测试用空注册表即可
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            // M5 A3 新字段：限速器全新；PIN 恒 "1234"；时钟真实毫秒；无展示通道域名、
            // 无限速信任声明（声明表为空 ⇒ 一切回环来源回落全局桶）
            // ——零豁免后 gate 只看设备凭据，既有"无 cookie → 403"断言不受 Host 影响
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: std::sync::Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            desktop_language: Default::default(),
            // 任务 8：OpenCode 原生交互中枢——测试禁用默认（惰性容器，零 IO；本组用例不触原生路由）
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
        })
    }

    /// R2 / F2 生产装配层回归：真实 `stop_server_with` + `start_server_core` 接线
    /// 复用同一个 `NativeHub`（生产 STATE 单例形态），停→开之后 view/watch 仍可恢复。
    /// 临时目录 + 回环最小假 peer + 内存设备库；SERVER_HANDLE/STATE 全局不被触碰。
    /// 唯一进程级共享是 flush-loop 句柄：用 `LOOP_HANDLE_TEST_LOCK` 与其它用例串行，
    /// 因此必须跨 await 持 std guard（clippy 明确 allow，不能改成 async mutex——
    /// 别的测试也按 std 锁取它）。
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn production_stop_start_restores_the_shared_native_hub() {
        use crate::services::opencode_native::types::DiscoveryInput;
        use crate::services::opencode_native::NativeHub;

        const PEER_PID: u32 = 4321;
        const STARTED_AT_MS: i64 = 1_700_000_000_000;
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let project = project.canonicalize().unwrap();
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind 假 peer");
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let urls = endpoint.clone();
        let directory = project.to_string_lossy().into_owned();
        let app = axum::Router::new()
            .route(
                "/openapi.json",
                axum::routing::get(|| async {
                    axum::Json(serde_json::json!({ "openapi": "3.1.0", "paths": {} }))
                }),
            )
            .route(
                "/api/info",
                axum::routing::get(move || {
                    let urls = urls.clone();
                    async move {
                        axum::Json(serde_json::json!({
                            "version": "2.0.22",
                            "pid": PEER_PID,
                            "urls": [urls],
                        }))
                    }
                }),
            )
            .route(
                "/api/session/{id}",
                axum::routing::get(
                    move |axum::extract::Path(id): axum::extract::Path<String>| {
                        let directory = directory.clone();
                        async move {
                            axum::Json(serde_json::json!({
                                "id": id,
                                "location": { "directory": directory },
                            }))
                        }
                    },
                ),
            );
        let peer = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let state_file = tmp.path().join("state/opencode/service.json");
        std::fs::create_dir_all(state_file.parent().unwrap()).unwrap();
        std::fs::write(
            &state_file,
            format!(
                r#"{{"id":"svc-r2","version":"2.0.22","url":"{endpoint}","pid":{PEER_PID},"password":"pw-r2"}}"#
            ),
        )
        .unwrap();

        let mut state = test_state();
        let hub = Arc::new(NativeHub::with_coordinator_sources(
            crate::remote::pairing::DeviceStore::memory(),
            DiscoveryInput {
                state_file,
                home: tmp.path().to_path_buf(),
            },
            Arc::new(|pid: u32| (pid == PEER_PID).then_some(STARTED_AT_MS)),
        ));
        // test_state 返回唯一 Arc；替换成可注入发现的同一 hub——此后所有请求都走它，
        // 与生产 STATE 单例跨停/开复用同一个 hub 的形态一致。
        Arc::get_mut(&mut state)
            .expect("test_state 必须唯一")
            .opencode_native = hub.clone();

        let session = crate::session::Session {
            dsh_instance_id: None,
            dsh_subagent: None,
            id: "ses-native".into(),
            agent_type: crate::session::AgentType::OpenCode,
            project_name: "project".into(),
            project_path: project.to_string_lossy().into_owned(),
            title: None,
            git_branch: None,
            github_url: None,
            status: crate::session::SessionStatus::Idle,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: "2026-10-30T00:00:00Z".into(),
            pid: 1,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: crate::session::ProcessForm::Cli,
            jump_supported: false,
            unread: false,
            unread_turned_green_at_ms: None,
        };

        // 真实 stop_server_with 会 abort 进程级 FLUSH_LOOP_HANDLE：与其它操作
        // flush-loop 的测试共用同一把串行锁（inject/queue.rs 的纪律），避免跨测试竞态。
        let _serial = crate::inject::queue::LOOP_HANDLE_TEST_LOCK.lock().unwrap();
        let first = hub.view(&session).await.expect("停之前投影必须成功");
        assert_eq!(first.revision, 1);
        let mut watch = hub.watch(&session.id);

        // 同一个停机入口也要清除 DSH 生产挂载及进程内的上游凭据。
        use crate::remote::{
            console_capability::ConsoleCapability, console_lifecycle, console_mount,
        };
        let mount = console_mount::production();
        let instance = "fixture-stop-restart";
        let authority = "127.0.0.1:1";
        let token = crate::remote::random_hex_16();
        console_lifecycle::install_upstream_credentials(
            instance,
            "api=fixture".into(),
            "browser=fixture".into(),
            1,
            authority,
        )
        .unwrap();
        mount
            .register(ConsoleCapability {
                token: token.clone(),
                device_id: "fixture-device".into(),
                instance_id: instance.into(),
                authority: authority.into(),
                epoch: 1,
                bootstrap: false,
                expires_at_ms: mount.now() + 60_000,
            })
            .unwrap();
        assert!(mount.has_capability_for_test(&token));
        assert!(console_lifecycle::upstream_browser_cookie_for(instance, 1, authority).is_some());

        crate::remote::stop_server_with(state.as_ref(), None, false, || {});
        assert!(!mount.has_capability_for_test(&token));
        assert!(console_lifecycle::upstream_browser_cookie_for(instance, 1, authority).is_none());
        tokio::time::timeout(std::time::Duration::from_secs(5), watch.changed())
            .await
            .expect("生产停机必须在时限内关闭旧 watch")
            .expect_err("生产停机后旧 watch 必须关闭");

        // 生产启动内核：真实分支（查重 → bind → 安全门 → spawn），spawn 用假任务。
        let mut slot = None;
        let mut spawned = 0usize;
        let started = crate::remote::start_server_core(
            &mut slot,
            || Ok(("127.0.0.1".to_string(), 0)),
            || None,
            |_, _| {
                spawned += 1;
                tauri::async_runtime::spawn(async {})
            },
        )
        .expect("start_server_core 必须成功");
        assert!(started && spawned == 1, "停→开必须重新 spawn");
        slot.as_ref().unwrap().abort();

        let reopened = hub
            .view(&session)
            .await
            .expect("停→开后同一个 hub 必须恢复 view");
        assert_eq!(reopened.revision, 1, "新监听代际重新计数");
        let fresh = hub.watch(&session.id);
        assert_eq!(
            *fresh.borrow(),
            reopened.revision,
            "重开后的 watch 必须能订阅到当前修订（内容未变不产生新事件）"
        );
        let third = hub.view(&session).await.expect("新监听第二次投影");
        assert_eq!(third.revision, 1, "纯读取且内容未变不得推进修订");

        peer.abort();
    }

    async fn body_string(b: axum::http::Response<Body>) -> String {
        String::from_utf8(b.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
    }

    /// C6：create 缝束缺省测试装配（安装探测恒真 / pid 锚定即时 Ok(4242) / 物化
    /// 发现空表 / 步距 no-op——零真实 FS 零真实睡眠）。session-create 端点用例
    /// 按需以 `CreateTaskHub::stub_with` / 结构字面量覆盖各缝。
    fn create_hub_stub() -> std::sync::Arc<CreateTaskHub> {
        std::sync::Arc::new(CreateTaskHub::stub())
    }

    #[tokio::test]
    async fn gate_403_matrix_and_pin_pair_flow() {
        let app = crate::remote::server::router(test_state());
        // 1) 无 cookie 访问 sessions → 403（请求无 Host 头：Host 早已不参与放行——
        //    零豁免后无论 Host 是什么、来源是不是回环都 403，不变量 G1）
        let r = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/m/api/v1/sessions")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), 403);
        // 2) PIN 错 → 401 invalid_pin（非 403：配对入口的错误语义是可鉴别的 401+计数）
        let r = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/m/api/v1/pair/pin")
                    .header("content-type", "application/json")
                    // pair_pin 提取 ConnectInfo（来源 IP 入限速与指纹）——oneshot 请求侧自补
                    .extension(axum::extract::ConnectInfo(
                        "127.0.0.1:12345".parse::<std::net::SocketAddr>().unwrap(),
                    ))
                    .body(Body::from(r#"{"pin":"9999"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), 401);
        // 3) PIN 正确 → 200 + Set-Cookie mam_device
        let r = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/m/api/v1/pair/pin")
                    .header("content-type", "application/json")
                    .extension(axum::extract::ConnectInfo(
                        "127.0.0.1:12345".parse::<std::net::SocketAddr>().unwrap(),
                    ))
                    .body(Body::from(r#"{"pin":"1234"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let cookie = r
            .headers()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        // 五属性全断言（评审 Important 3）：device id 为 32 位 hex；属性完整串比对——
        // 此前只查 3 项，删掉 Max-Age 或改成 Max-Age=1 全套测试仍绿（180 天不变量失守）。
        // 期望值由 DEVICE_TTL_MS 推导，不写魔法数字；顺序与实现一致（属性顺序即响应语义）
        let device = cookie
            .split("mam_device=")
            .nth(1)
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        assert!(
            device.len() == 32 && device.chars().all(|c| c.is_ascii_hexdigit()),
            "device_id 应为 32 位 hex，实际 {device:?}"
        );
        assert_eq!(
            cookie,
            format!(
                "mam_device={device}; Path=/m; HttpOnly; SameSite=Lax; Max-Age={}",
                crate::remote::pairing::DEVICE_TTL_MS / 1000
            ),
            "cookie 必须同时具备 mam_device=hex / Path=/m / HttpOnly / SameSite=Lax / Max-Age=180d"
        );
        // 4) 带 cookie 访问 sessions → 200，数据来自注入源（total_count=7）
        let r = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/m/api/v1/sessions")
                    .header("cookie", format!("mam_device={device}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        // M2-R2 顺手项：会话数据不得被中间层缓存（设备门禁下的私有数据）
        assert_eq!(
            r.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store"),
            "sessions 响应必须带 Cache-Control: no-store"
        );
        assert!(body_string(r).await.contains("\"totalCount\":7"));
        // 5) PIN 重放再配对 → 仍 200（与旧一次性 token 语义相反：访问密码常驻，
        //    同指纹重绑命中旧行——不新增设备）
        let r = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/m/api/v1/pair/pin")
                    .header("content-type", "application/json")
                    .extension(axum::extract::ConnectInfo(
                        "127.0.0.1:12345".parse::<std::net::SocketAddr>().unwrap(),
                    ))
                    .body(Body::from(r#"{"pin":"1234"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "PIN 非一次性——重放可再次配对");
    }

    // ==== 追加测试（简报单个之外；理由：锁定简报未覆盖但已裁决的契约） ====

    /// 构造请求的收敛助手（cookie / body 可选）
    fn req(
        method: &str,
        uri: &str,
        cookie: Option<&str>,
        body: Option<&str>,
    ) -> axum::http::Request<Body> {
        let mut b = axum::http::Request::builder().method(method).uri(uri);
        if body.is_some() {
            b = b.header("content-type", "application/json");
        }
        if let Some(c) = cookie {
            b = b.header("cookie", c);
        }
        // M5 A1 评审修复随记：api::pair 现以 ConnectInfo 取来源 IP 入指纹——
        // oneshot 不注入该 extension，测试请求侧自补（与 post_json 同一适配）
        b = b.extension(axum::extract::ConnectInfo(
            "127.0.0.1:12345".parse::<std::net::SocketAddr>().unwrap(),
        ));
        b.body(match body {
            Some(s) => Body::from(s.to_string()),
            None => Body::empty(),
        })
        .unwrap()
    }

    /// 响应快照：(状态码, 响应体, 是否带 Set-Cookie)——用于比对拒绝三态是否可区分
    async fn snapshot(r: axum::http::Response<Body>) -> (u16, String, bool) {
        let status = r.status().as_u16();
        let has_cookie = r.headers().contains_key("set-cookie");
        (status, body_string(r).await, has_cookie)
    }

    // ==== 2026-10-05 UI 改版：/m/api/v1/ui-config（外观配置下发，spec §6.2）====

    /// 注册一台活跃设备并返回其 gate cookie（paired_at = now，TTL 窗口内即过闸）
    fn paired_cookie(state: &Arc<RemoteState>, id: &str) -> String {
        let now = chrono::Utc::now().timestamp_millis();
        let dev = crate::remote::pairing::NewDevice {
            id: id.into(),
            name: String::new(),
            ua: format!("ua-{id}"),
            origin_ip: format!("ip-{id}"),
            via: String::new(),
            paired_at: now,
        };
        state
            .store
            .with(|c| crate::remote::pairing::persist_device(c, &dev).unwrap());
        format!("mam_device={id}")
    }

    #[tokio::test]
    async fn ui_config_returns_defaults_when_unset() {
        // test_state 的 ui_config_source = || None：KV 未配置 → 回落默认值
        let state = test_state();
        let cookie = paired_cookie(&state, "ui-dev-1");
        let r = router(state)
            .oneshot(req("GET", "/m/api/v1/ui-config", Some(&cookie), None))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["daySkin"], "lpaper");
        assert_eq!(v["nightSkin"], "npaper");
        assert_eq!(v["font"], "std");
        assert_eq!(v["radius"], 12);
        assert_eq!(v["accent"], "edge");
    }

    #[tokio::test]
    async fn ui_config_returns_saved_value() {
        let mut state = test_state();
        // 就地覆盖读缝：桌面外观配置器保存过的自定义配置（KV 里的 JSON 原样透传）
        if let Some(s) = Arc::get_mut(&mut state) {
            s.ui_config_source = Box::new(|| {
                Some(
                    r#"{"daySkin":"lpure","nightSkin":"npure","font":"term","radius":18,"accent":"tint"}"#
                        .to_string(),
                )
            });
        }
        let cookie = paired_cookie(&state, "ui-dev-2");
        let r = router(state)
            .oneshot(req("GET", "/m/api/v1/ui-config", Some(&cookie), None))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["daySkin"], "lpure");
        assert_eq!(v["nightSkin"], "npure");
        assert_eq!(v["font"], "term");
        assert_eq!(v["radius"], 18);
        assert_eq!(v["accent"], "tint");
    }

    /// gate 的滑动 TTL：超窗设备拒绝、活跃设备过闸即刷新 last_seen
    #[tokio::test]
    async fn gate_refreshes_last_seen_and_rejects_stale_device() {
        let state = test_state();
        let now = chrono::Utc::now().timestamp_millis();
        // M5 A1 upsert 按指纹（sha256(ua|ip)）去重：ua/ip 全空的设备会互相撞键合并成一行，
        // 故按 id 派生合成值保证 stale/fresh 两行并存（与真机"不同设备"语义一致）
        let dev = |id: &str, paired_at: i64| crate::remote::pairing::NewDevice {
            id: id.into(),
            name: String::new(),
            ua: format!("ua-{id}"),
            origin_ip: format!("ip-{id}"),
            via: String::new(),
            paired_at,
        };
        state.store.with(|c| {
            crate::remote::pairing::persist_device(
                c,
                &dev("stale", now - crate::remote::pairing::DEVICE_TTL_MS - 1),
            )
            .unwrap();
            crate::remote::pairing::persist_device(c, &dev("fresh", now - 5_000)).unwrap();
        });
        let app = router(state.clone());

        // 超窗（last_seen 早于 TTL 窗口）→ 403
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/sessions",
                Some("mam_device=stale"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 403);

        // 活跃 → 200，且 gate 把 last_seen_at 推到当前时刻（滑动续期）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/sessions",
                Some("mam_device=fresh"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let seen = state.store.with(|c| {
            c.query_row(
                "SELECT last_seen_at FROM remote_devices WHERE id = 'fresh'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        });
        assert!(seen > now - 5_000, "gate 应刷新 last_seen_at，实际 {seen}");
    }

    /// gate 拒绝不可区分性（评审 Important 4）："无 cookie"与"cookie 无效（未配对 id）"
    /// 必须给出**完全一致**的响应——状态码、响应体、以及无 Set-Cookie 等额外头。
    /// 若变异为"两种失败写入不同响应体/附带头"，即构成设备有效性预言机——本测试锁死该不变量
    #[tokio::test]
    async fn gate_rejections_are_indistinguishable() {
        let state = test_state();
        let app = router(state);
        // (a) 无 cookie
        let no_cookie = snapshot(
            app.clone()
                .oneshot(req("GET", "/m/api/v1/sessions", None, None))
                .await
                .unwrap(),
        )
        .await;
        // (b) cookie 无效：形如设备 id 但从未配对
        let unknown_device = snapshot(
            app.clone()
                .oneshot(req(
                    "GET",
                    "/m/api/v1/sessions",
                    Some("mam_device=0123456789abcdef0123456789abcdef"),
                    None,
                ))
                .await
                .unwrap(),
        )
        .await;
        // (c) cookie 存在但值为空 —— 同属"无效凭据"
        let empty_value = snapshot(
            app.clone()
                .oneshot(req("GET", "/m/api/v1/sessions", Some("mam_device="), None))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(
            no_cookie, unknown_device,
            "无 cookie 与无效 cookie 响应不可区分"
        );
        assert_eq!(
            unknown_device, empty_value,
            "空值 cookie 与无效 cookie 响应不可区分"
        );
        assert_eq!(
            no_cookie,
            (403, String::new(), false),
            "gate 拒绝一律 403 空体无 cookie，不得给有效性预言机"
        );
    }

    /// 结构契约锁定 + 绕过回归实测（评审 Important 1 核心验收）：
    /// 在 `router()` 返回值上**复刻 Task 7 的追加动作**——`.route("/m", ...)`（配对页）
    /// 与顶层 `.fallback(...)`（静态资源兜底）——然后确认：
    /// - 未知 API 路径 `/m/api/v1/nope` 无 cookie 仍 **403**（修复前：被后加 fallback 替换掉
    ///   被 gate 包裹的默认 fallback → 200 静态内容，门禁整体绕过）；
    /// - `/m`、`/m/assets/x.js`（模拟静态）无 cookie 可访问（配对页必须能加载）。
    #[tokio::test]
    async fn task7_static_routes_do_not_uncover_unknown_api_paths() {
        // 模拟 Task 7：静态路由 + 顶层静态 fallback 追加在 router() 之后
        let app = router(test_state())
            .route("/m", get(|| async { "pair-page" }))
            .fallback(|| async { "static-fallback" });

        // (1) 未知 API 路径：内层 fallback 403，绝不被顶层静态兜底接管
        for uri in [
            "/m/api/v1/nope",       // 未知子路径
            "/m/api/v1/",           // 裸前缀带尾斜杠（nest catch-all 不匹配，显式 403 收口）
            "/m/api/v1/sessions/x", // 已知端点下的多余段
        ] {
            let r = app
                .clone()
                .oneshot(req("GET", uri, None, None))
                .await
                .unwrap();
            assert_eq!(
                r.status(),
                403,
                "追加静态 fallback 后 {uri} 仍须过 gate 且不被静态兜底接管"
            );
        }

        // (2) 配对页本身不受 gate 约束（无 cookie 可加载）
        let r = app
            .clone()
            .oneshot(req("GET", "/m", None, None))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(body_string(r).await, "pair-page");

        // (3) 静态资产同理放行
        let r = app
            .clone()
            .oneshot(req("GET", "/m/assets/x.js", None, None))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(body_string(r).await, "static-fallback");

        // (4) 已知 API 路径（sessions）无 cookie 仍 403——gate 未被结构变更放宽
        let r = app
            .oneshot(req("GET", "/m/api/v1/sessions", None, None))
            .await
            .unwrap();
        assert_eq!(r.status(), 403);
    }

    /// 追加静态路由后 pair/pin 仍可换 cookie（放行名单随 nest 剥前缀改为相对
    /// `/pair/pin` 的回归锁定——若名单仍写绝对路径，此测试 403 失败）
    #[tokio::test]
    async fn pair_still_reachable_after_task7_static_appended() {
        let app = router(test_state())
            .route("/m", get(|| async { "pair-page" }))
            .fallback(|| async { "static" });
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/pair/pin",
                None,
                Some(r#"{"pin":"1234"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            200,
            "nest 内层 gate 的相对放行名单必须保住 pair/pin"
        );
        assert!(r.headers().get("set-cookie").is_some());
    }

    // ==== Task 7 静态伺服（router_with_static 真装配；rust-embed debug 态从磁盘直读
    // dist-mobile，零接触真实 ~/.tuvis；产物 hash 文件名动态取，不硬编码） ====

    /// 嵌入清单里 assets/ 下第一个 .js 产物（vite hash 文件名随构建漂移，禁止硬编码）
    fn first_js_asset() -> String {
        MobileAssets::iter()
            .find(|p| p.starts_with("assets/") && p.ends_with(".js"))
            .expect("dist-mobile 缺少 js 产物：先跑 pnpm build:mobile 再 cargo test")
            .to_string()
    }

    fn header<'a>(r: &'a axum::http::Response<Body>, name: &str) -> &'a str {
        r.headers()
            .get(name)
            .expect("响应缺少头")
            .to_str()
            .expect("头值非可见 ASCII")
    }

    /// §C3（B-I6）**变异锚点**：看板入口响应必须带 兔维斯 特征头——tailscale 可达性探针
    /// 据此把「拿到任意 HTTP 响应即算通」收紧为「兔维斯 自己的服务答的」，挡掉 TUN / 透明
    /// 重定向式 MITM 返回的拦截页（自签 CA 在系统信任库时 TLS 仍"成功"）。
    /// 删掉 entry_response 的特征头 → 本测试必红（生产里探针会把一切都判成 Failed）。
    #[tokio::test]
    async fn board_entry_carries_reach_marker_for_tailscale_probe() {
        let app = router_with_static(test_state());
        let r = app.oneshot(req("GET", "/m", None, None)).await.unwrap();
        assert_eq!(r.status(), 200, "前置：入口 HTML 可伺服");
        assert_eq!(
            header(&r, MAM_REACH_HEADER),
            MAM_REACH_VALUE,
            "兔维斯 特征头是 §C3 探针判据的唯一数据源，不得缺失"
        );
    }

    /// 静态伺服全矩阵（含安全不变量回归）：入口 / manifest / 真实产物 MIME /
    /// SPA 回落 / 非 /m 前缀 404 / 未知 API 路径仍 403 / 尾斜杠变体
    #[tokio::test]
    async fn static_serving_matrix() {
        let app = router_with_static(test_state());

        // (1) /m 精确 → 200 入口 HTML（mobile.html 产物：doctype + 移动端标题，防串台桌面 index）
        let r = app
            .clone()
            .oneshot(req("GET", "/m", None, None))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(header(&r, "content-type"), "text/html; charset=utf-8");
        let body = body_string(r).await.to_lowercase();
        assert!(
            body.contains("<!doctype html>"),
            "/m 应返回入口 HTML，实际 {body:?}"
        );
        // 锚「远程」而非具体品牌词：移动端标题现为「Tuvis 远程」（df5a7fec 品牌切换），
        // 桌面 index 标题「Tuvis」不含「远程」——防串台判据不依赖品牌字样，下次微调不脆断
        assert!(
            body.contains("远程"),
            "入口应是 mobile.html 产物（含移动端标题）"
        );

        // (2) PWA manifest → 200 + application/json（df5a7fec 品牌切换已把
        // manifest-mam.json 改名 manifest.json，测试 URL 随产物对齐）
        let r = app
            .clone()
            .oneshot(req("GET", "/m/manifest.json", None, None))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(header(&r, "content-type"), "application/json");

        // (3) 真实 js 产物 → 200 + text/javascript
        let asset = first_js_asset();
        let r = app
            .clone()
            .oneshot(req("GET", &format!("/m/{asset}"), None, None))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "嵌入产物 {asset} 应可伺服");
        assert_eq!(header(&r, "content-type"), "text/javascript");

        // (3b) N02：**实际下发的 JS** 必须含当前源码的新版 DSH 标识——只改 tsx
        // 而不重建 dist-mobile 时这条会红（旧产物冒充新版正是线上事故形态）。
        // 判据取源码里唯一的两个字符串常量：`dshRetryScope`（F02 设备作用域重试
        // 锚）与 `dshCloseWaitingHint`（关闭未收敛提示键）；二者在 2026-11-21 的
        // 旧产物里均为 0 次。
        let js = body_string(
            app.clone()
                .oneshot(req("GET", &format!("/m/{asset}"), None, None))
                .await
                .unwrap(),
        )
        .await;
        for marker in ["dshRetryScope", "dshCloseWaitingHint"] {
            assert!(
                js.contains(marker),
                "下发的 /m JS 缺少新版标识 {marker}——dist-mobile 是旧产物，请先 pnpm build:mobile（N02）"
            );
        }

        // (4) 未知 /m/* 路径 → SPA 兜底回落入口 HTML（200，非 404）
        let r = app
            .clone()
            .oneshot(req("GET", "/m/nope.js", None, None))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert!(body_string(r)
            .await
            .to_lowercase()
            .contains("<!doctype html>"));

        // (5) 非 /m 前缀 → 404（根路径不给静态兜底）
        let r = app
            .clone()
            .oneshot(req("GET", "/favicon.ico", None, None))
            .await
            .unwrap();
        assert_eq!(r.status(), 404);

        // (6) 未知 API 路径 → 仍 403：真装配下 nest 内层 fallback 不被外层静态兜底顶掉
        let r = app
            .clone()
            .oneshot(req("GET", "/m/api/v1/nope", None, None))
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "静态装配不得让未知 API 路径裸奔");

        // (7) 尾斜杠变体 /m/ → 200 入口（route("/m") 不匹配，由 fallback 分流收口）
        let r = app
            .clone()
            .oneshot(req("GET", "/m/", None, None))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert!(body_string(r)
            .await
            .to_lowercase()
            .contains("<!doctype html>"));

        // (8) /m/api 裸前缀三变体 → 403（终审修复轮：「所有 /m/api/* 过 gate」的字面
        // 收口）。修复前 /m/api 与 /m/api/ 不匹配任何 route，落到 SPA 回返 200 入口
        // HTML，字面违反安全不变量；/m/api/v2/* 锁定未来版本前缀同样收口
        for uri in ["/m/api", "/m/api/", "/m/api/v2/anything"] {
            let r = app
                .clone()
                .oneshot(req("GET", uri, None, None))
                .await
                .unwrap();
            assert_eq!(r.status(), 403, "{uri} 必须被 /m/api 字面收口为 403");
            assert!(
                !body_string(r)
                    .await
                    .to_lowercase()
                    .contains("<!doctype html>"),
                "{uri} 不得回落静态入口 HTML"
            );
        }
    }

    /// PNG 产物（icon-mobile.png）MIME 与 200：manifest icons 引用的唯一非 js/css 资产
    #[tokio::test]
    async fn png_asset_served_with_image_mime() {
        let app = router_with_static(test_state());
        let png = MobileAssets::iter()
            .find(|p| p.ends_with(".png"))
            .expect("dist-mobile 缺少 png 产物：先跑 pnpm build:mobile");
        let r = app
            .oneshot(req("GET", &format!("/m/{png}"), None, None))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(header(&r, "content-type"), "image/png");
    }

    /// 阻塞源不得卡住 async runtime（评审 Important 2）：注入一个**同步 sleep 300ms** 的
    /// session_source，另起一个轻量 async 任务测量其在扫描期间的调度延迟。
    /// 修复前（handler 里直调同步源）：扫描占满单线程 runtime → 轻量任务被推迟约 300ms；
    /// 修复后（spawn_blocking）：轻量任务应在数十 ms 内完成。
    /// 阈值取宽松的 150ms（CI 抖动容忍），仍能区分 300ms 级的阻塞
    #[tokio::test]
    async fn sessions_scan_does_not_stall_async_runtime() {
        // 重建 state 以注入阻塞源（其余注入缝与 test_state 一致：内存库、预发行 token）
        let state = Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new(|| {
                std::thread::sleep(std::time::Duration::from_millis(300));
                crate::session::SessionsResponse {
                    sessions: vec![],
                    total_count: 42,
                    waiting_count: 0,
                }
            }),
            fresh_session_source: Box::new(|| {
                std::thread::sleep(std::time::Duration::from_millis(300));
                crate::session::SessionsResponse {
                    sessions: vec![],
                    total_count: 42,
                    waiting_count: 0,
                }
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            // M7 Task 5：注入器缝——端点测试不触 flush 路径，用生产占位（Windows 为 Err 桩）
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            // R5 一键 resume spawn 缝（Task 11）：本组测试不触 session-open，注 no-op 桩
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            // C6：create 缝束缺省 stub（任务簿+发现/pid/工具探测/步距缝），仅
            // session-create 用例就地覆盖
            create_hub: create_hub_stub(),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            // A1 写入确认缝（M9R Task 5）：测试恒命中（首轮即中，零延迟零等待）
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            // 丁T3：本组测试的对话框在场探针缺省「无法判定」（None）——控制类注入
            // 照常投递；「在场即拒」的用例就地建 state 覆盖为假体（见 mode_switch_* 用例）
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| serde_json::Value::Null), // 本测试不触 /host
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            // 本组测试不触 /session-files /file：注入恒空的路径源
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0, // M3 Task 5：空事件通道
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            // M4 T0a：本组测试不触 SSE 断连，空注册表即可
            sse_registry: Arc::new(SseRegistry::default()),
            // M4 T2（brief 指定）：审批队列固定生成器（code 恒 "0000"——本组测试不触
            // /pair/* 则不被消费）；上限注入常量 3 = 默认上限（零 DAO 接触）
            max_devices_source: Box::new(|| 3),
            // M5 A3 新字段：同 test_state 口径（限速器全新 / PIN "1234" / 真实时钟 / 无隧道域名）
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: std::sync::Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            desktop_language: Default::default(),
            // 任务 8：OpenCode 原生交互中枢——测试禁用默认（惰性容器，零 IO；本组用例不触原生路由）
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
        });
        // 预置有效设备，令 gate 放行（否则不会走到 session_source，测试失去意义）
        let now = chrono::Utc::now().timestamp_millis();
        state.store.with(|c| {
            crate::remote::pairing::persist_device(
                c,
                &crate::remote::pairing::NewDevice {
                    id: "rt".into(),
                    name: String::new(),
                    ua: String::new(),
                    origin_ip: String::new(),
                    via: String::new(),
                    paired_at: now,
                },
            )
            .unwrap();
        });
        let app = router(state);
        let start = std::time::Instant::now();
        let scan = tokio::spawn({
            let app = app.clone();
            async move {
                app.oneshot(req(
                    "GET",
                    "/m/api/v1/sessions",
                    Some("mam_device=rt"),
                    None,
                ))
                .await
                .unwrap()
            }
        });
        // 与扫描并发的最轻任务：若同步扫描占了 runtime，它要等扫描结束才能跑
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        let light_elapsed = start.elapsed();
        let r = scan.await.unwrap();
        assert_eq!(r.status(), 200);
        assert!(body_string(r).await.contains("\"totalCount\":42"));
        assert!(
            light_elapsed < std::time::Duration::from_millis(150),
            "阻塞扫描期间轻量任务被推迟了 {light_elapsed:?}——session_source 未走 spawn_blocking"
        );
    }

    // ==== M3 Task 6：GET /m/api/v1/events（SSE 实时通道，C1 后半） ====
    // 零污染：会话源自 Task 6 起改为 scan_bus 共享快照（不再读注入缝），故用
    // [`seed_scan_bus_snapshot`] 预发布假快照；事件源经注入的空 broadcast 通道。
    // SSE 是长连接流式响应：**不能用 body_string（collect 会等流结束、永久挂起）**，
    // 只逐帧读（BodyExt::frame），够断言首帧快照与增量帧即可，读完即 drop（连接关闭）。

    /// 读 SSE 流的下一帧文本（不等待流结束；帧缺失/非数据帧即断言失败）
    async fn next_frame(body: &mut Body) -> String {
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

    /// 预发布 scan_bus 共享快照（SSE 测试专用）：Task 6 起 /events 首帧走
    /// `scan_bus::ensure_fresh`（不再直调 `session_source` 注入缝），测试无法再经
    /// state 注入内容——预发布同一份快照即可①钉住首帧内容（totalCount=7）并验证
    /// `version` 字段在场，②避免用例触发真实机器扫描（零 ~/.tuvis 接触、首帧无需等补扫）。
    /// **调用方必须已持 `scan_bus::test_guard()`**：seed 写的是 scan_bus 进程级
    /// `LAST`/`VERSION`，与 `scan_bus::tests` 的 `reset_for_test` 并发会互相插队
    /// （reset 落在 seed 与 ensure_fresh 之间 → 用例落到真实补扫；seed 抬版本 →
    /// 打断 reset 侧的精确版本断言）。本函数不自行加锁（否则持锁调用方死锁）。
    fn seed_scan_bus_snapshot() {
        crate::adapter::scan_bus::publish_for_test(|| crate::session::SessionsResponse {
            sessions: vec![],
            total_count: 7,
            waiting_count: 0,
        });
    }

    /// 预置有效设备（SSE 测试专用：复用 state_with_clock 的注入缝，零接触真实设备表）。
    /// M5 A1：ua/ip 按 id 派生——upsert 按指纹去重，全空值会在同库多次预置时撞键合并
    fn persist_device(state: &Arc<RemoteState>, id: &str) {
        let now = chrono::Utc::now().timestamp_millis();
        state.store.with(|c| {
            crate::remote::pairing::persist_device(
                c,
                &crate::remote::pairing::NewDevice {
                    id: id.into(),
                    name: String::new(),
                    ua: format!("ua-{id}"),
                    origin_ip: format!("ip-{id}"),
                    via: String::new(),
                    paired_at: now,
                },
            )
            .unwrap();
        });
    }

    /// gate 覆盖（控制者①）：/events 与其余 /m/api/v1/* 同一门禁——无 cookie 必须 403，
    /// 不得因为「SSE 是长连接」而漏过内层 layer
    #[tokio::test]
    async fn sse_events_is_gated() {
        let state = test_state();
        let app = router(state);
        let r = app
            .oneshot(req("GET", "/m/api/v1/events", None, None))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            403,
            "/events 必须过 gate（设备失效与未配对同 403 语义）"
        );
    }

    /// SSE 端点主链（控制者③）：认证后 200 + text/event-stream + 首帧 `event: snapshot`
    /// 携带全量会话（预发布 scan_bus 快照 totalCount=7 ⇒ 数据同源）与 `version`
    /// （客户端对账用），随后 watcher_tx 上的事件以 `event: transition` + camelCase
    /// JSON 送达（wire 契约端到端锁定）
    #[tokio::test]
    // 刻意持「串行票据」跨 await（与 remote/tunnel.rs 测试同一先例）：本用例读写
    // scan_bus 进程级 LAST/VERSION，必须与 scan_bus::tests 的 reset 互斥；tokio::test
    // 是单线程 runtime，await 期间无任何路径重入 TEST_LOCK（生产代码不认识测试锁，
    // ensure_fresh 落 scan_once 也不取它），不存在死锁。
    #[allow(clippy::await_holding_lock)]
    async fn sse_events_streams_snapshot_then_transitions() {
        // 持 scan_bus 全局测试锁覆盖「种子 → 首帧断言」全程：否则 scan_bus::tests 的
        // reset_for_test 可能插在 seed 与 ensure_fresh 之间（首帧落到真实 scan_once、
        // 触碰真实 ~/.tuvis），或本用例的 seed 抬高版本打断对方的精确版本断言。
        let _guard = crate::adapter::scan_bus::test_guard();
        let state = test_state();
        seed_scan_bus_snapshot();
        persist_device(&state, "ev");
        let app = router(state.clone());
        let r = app
            .oneshot(req("GET", "/m/api/v1/events", Some("mam_device=ev"), None))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(
            header(&r, "content-type"),
            "text/event-stream",
            "SSE 响应必须声明 text/event-stream（浏览器据此走 EventSource 解析）"
        );
        assert_eq!(
            header(&r, "cache-control"),
            "no-cache",
            "SSE 是设备门禁下的私有实时流，禁止中间层缓存"
        );

        let mut body = r.into_body();
        // 首帧：全量快照（event: snapshot + SessionsResponse JSON，数据来自 scan_bus
        // 共享快照，见 seed_scan_bus_snapshot）+ 扫描总线发布版本 version
        let first = next_frame(&mut body).await;
        assert!(
            first.starts_with("event: snapshot\n"),
            "首帧必须是 snapshot 事件，实际 {first:?}"
        );
        assert!(
            first.contains("\"totalCount\":7"),
            "首帧快照必须来自 scan_bus 共享快照（预发布 totalCount=7），实际 {first:?}"
        );
        assert!(
            first.contains("\"version\":"),
            "首帧快照必须携带 version（扫描总线发布版本，客户端对账/纠偏用），实际 {first:?}"
        );

        // 增量帧：watcher_tx 发一条跃迁 → transition 帧 + camelCase 键（前端按
        // ev.sessionId / ev.agentType / ev.projectName 读取；snake_case 会静默 undefined）
        state
            .watcher_tx
            .send(crate::remote::watcher::TransitionEvent {
                session_id: "s1".into(),
                agent_type: "claude".into(),
                from: "idle".into(),
                to: "processing".into(),
                project_name: "proj".into(),
                last_message: Some("hello".into()),
                flap_from_subagent_activity: false,
                dsh_instance_id: None,
                ts: 42,
            })
            .unwrap();
        let second = next_frame(&mut body).await;
        assert!(
            second.starts_with("event: transition\n"),
            "增量帧必须是 transition 事件，实际 {second:?}"
        );
        for key in ["\"sessionId\":\"s1\"", "\"to\":\"processing\"", "\"ts\":42"] {
            assert!(
                second.contains(key),
                "transition 帧缺少 {key}（camelCase wire 契约），实际 {second:?}"
            );
        }
        assert!(
            !second.contains("session_id"),
            "transition 帧不得出现 snake_case 键，实际 {second:?}"
        );
    }

    /// R6：快照等待期间连接已注册（早注册 + RAII），吊销/停服必须能关断本连接。
    /// 旧实现快照完成后才注册，等待窗口内 disconnect_all 对本连接无效。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn sse_disconnect_during_snapshot_wait_closes_stream() {
        let _sse = SSE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::reset_for_test();
        // 慢快照：无缓存 + 在飞占位（handler 内 ensure_fresh 等满 5s 上限）
        crate::adapter::scan_bus::set_in_flight_for_test(true);
        // 与握手用例同款：注入扫描通道，慢快照不依赖在飞位的并行状态
        let (_tx, _rx) = std::sync::mpsc::channel();
        crate::adapter::scan_bus::set_test_tx_for_test(Some(_tx));
        let state = test_state();
        persist_device(&state, "ev-hold");
        let app = router(state.clone());
        let handle = tokio::spawn(async move {
            app.oneshot(req(
                "GET",
                "/m/api/v1/events",
                Some("mam_device=ev-hold"),
                None,
            ))
            .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            any_connection(),
            "快照等待期间连接应已注册（否则吊销/停服对该连接无效）"
        );
        assert_eq!(
            state.sse_registry.disconnect_device("ev-hold"),
            1,
            "吊销必须能命中等待中的连接"
        );
        assert!(!any_connection(), "吊销后连接计数应立即归零");
        let disconnected_at = std::time::Instant::now();
        let resp = tokio::time::timeout(std::time::Duration::from_secs(8), handle)
            .await
            .expect("handler 超时")
            .expect("handler panic")
            .expect("oneshot 失败");
        assert!(
            disconnected_at.elapsed() < std::time::Duration::from_secs(2),
            "R9：吊销必须在快照等待中被中断（实际 {:?}；未 select 时会等满 5s 补扫上限）",
            disconnected_at.elapsed()
        );
        let mut body = resp.into_body();
        let frame = tokio::time::timeout(std::time::Duration::from_secs(2), body.frame())
            .await
            .expect("吊销后流未在 2s 内结束");
        assert!(
            frame.is_none(),
            "吊销信号已到，SSE 流必须立即结束（不得再出快照帧）"
        );
        crate::adapter::scan_bus::set_in_flight_for_test(false);
        crate::adapter::scan_bus::set_test_tx_for_test(None);
    }

    // ---- SseRegistry 单元（M4 T0a）----

    /// Fix 3 测试互斥：`any_connection()` 读的是进程级计数，注册表单元用例与 SSE
    /// 握手用例必须串行——否则断言窗口内会看到对方注册/反注册造成的计数抖动。
    static SSE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn sse_registry_register_then_disconnect_device() {
        let _sse = SSE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let reg = SseRegistry::default();
        let (id1, mut rx1) = reg.register("dev-a");
        let (_id2, rx2) = reg.register("dev-a");
        let (_id3, _rx3) = reg.register("dev-b");
        assert!(reg.has("dev-a") && reg.has("dev-b"));
        // 断 dev-a：两条连接全断，dev-b 不受影响
        assert_eq!(reg.disconnect_device("dev-a"), 2);
        assert!(rx1.try_recv().is_ok());
        drop(rx2); // 第二条 receiver 被 send 唤醒后丢弃即可（Sender 已 send）
        assert!(!reg.has("dev-a") && reg.has("dev-b"));
        // 自然断开清理：unregister 幂等
        reg.unregister("dev-a", id1);
        reg.unregister("dev-a", id1); // 不 panic
        assert_eq!(reg.disconnect_all(), 1); // 只剩 dev-b
    }

    #[test]
    fn sse_registry_sender_dropped_when_entry_replaced_by_disconnect() {
        let _sse = SSE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let reg = SseRegistry::default();
        // 编译适配（E0596）：try_recv 需 &mut self，原稿 rx 未加 mut
        let (_id, mut rx) = reg.register("dev");
        reg.disconnect_device("dev");
        // 断连后 Sender 已移除；receiver 侧已收到信号
        // 断言写法适配（clippy::redundant_pattern_matching 门禁）：matches! → is_ok()，语义不变
        assert!(rx.try_recv().is_ok());
    }

    // ---- 吊销即时断流集成（SSE 流随 disconnect 终止）----

    #[tokio::test]
    // 同上：跨 await 持测试锁是本用例的隔离手段，非死锁风险（单线程 runtime，
    // 无重入 TEST_LOCK 的路径）
    #[allow(clippy::await_holding_lock)]
    async fn sse_stream_ends_when_device_disconnected() {
        // 同 sse_events_streams_snapshot_then_transitions：种子/首帧期间持 scan_bus
        // 全局测试锁，禁止 scan_bus::tests 的 reset 并发插队（首帧不得落真实补扫）
        let _guard = crate::adapter::scan_bus::test_guard();
        let state = test_state();
        // 预发布共享快照：首帧不必等真实补扫（本用例 2s 首帧超时 < ensure_fresh 3s 等待上限）
        seed_scan_bus_snapshot();
        // 直通配对拿有效 cookie（复用既有 pair 流程的简化版：直接 persist 一个设备）
        state.store.with(|c| {
            let _ = crate::remote::pairing::persist_device(
                c,
                &crate::remote::pairing::NewDevice {
                    id: "dev-sse".into(),
                    name: String::new(),
                    ua: String::new(),
                    origin_ip: String::new(),
                    via: String::new(),
                    // 偏离简报原稿一处（测试语义硬阻断）：原稿 paired_at: 0——persist 以
                    // paired_at 充当 last_seen_at，gate 按真实时钟做滑动 TTL 判定，
                    // 0 必被 403 拒绝。改为当前时刻，语义等价于「刚配对的活跃设备」
                    // （既有 persist_device 测试助手同一取值先例）
                    paired_at: chrono::Utc::now().timestamp_millis(),
                },
            );
        });
        let app = super::router_with_static(state.clone());
        let resp = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/m/api/v1/events")
                    .header("cookie", "mam_device=dev-sse")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let mut stream = resp.into_body().into_data_stream();
        // 读到首帧（snapshot）证明流已建立
        let first = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
            .await
            .expect("首帧超时")
            .unwrap();
        assert!(first.is_ok());
        // 吊销 → 流必须结束（next 返回 None）
        assert_eq!(state.sse_registry.disconnect_device("dev-sse"), 1);
        let end = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
            .await
            .expect("断连后流未在 2s 内结束");
        assert!(end.is_none());
    }

    /// Fix 3/R6 回归：**握手期断开**（快照未就绪时客户端已走）不得泄漏连接计数。
    /// R6 起用 `SseConnGuard` 在快照 await 之前注册、Drop 即反注册；handler future
    /// 在慢快照等待期被丢弃时守卫随之释放。此处用「在飞占位 + 注入扫描通道」制造
    /// 确定性的慢快照，100ms 后丢弃 handler future 模拟连接关闭，断言计数 2s 内归零。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn sse_handshake_aborted_before_snapshot_does_not_leak_connection() {
        let _sse = SSE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::reset_for_test();
        crate::adapter::scan_bus::set_in_flight_for_test(true);
        // 同时注入扫描通道：ensure_fresh 走「等待补扫」路径（3s 上限），
        // 不依赖在飞位是否被并行用例清掉——前提窗口确定性成立
        let (_tx, _rx) = std::sync::mpsc::channel();
        crate::adapter::scan_bus::set_test_tx_for_test(Some(_tx));
        let state = test_state();
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("cookie", "mam_device=ev-slow".parse().unwrap());
        let fut = crate::remote::api::events(axum::extract::State(state), headers);
        // 前提：快照必须仍处于未就绪（在飞等待中），否则本用例测不到握手窗口
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), fut)
                .await
                .is_err(),
            "前提：快照应仍在等待中（在飞占位未被提前释放）"
        );
        // 2s 内计数回到 0（容忍其他测试的瞬时连接，最多重试 2s）
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while any_connection() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(
            !any_connection(),
            "握手期断开不得泄漏 SSE 连接计数（注册必须后置于快照完成）"
        );
        // 收尾：先发布快照再释放在飞位——后台仍在等待的 spawn_blocking 会直接拿到
        // 该快照，不会落到真实扫描（零 ~/.tuvis 接触）
        seed_scan_bus_snapshot();
        crate::adapter::scan_bus::set_in_flight_for_test(false);
        crate::adapter::scan_bus::set_test_tx_for_test(None);
    }

    // ==== M5 A4：吊销收窄（gate 级回归） ====

    /// M5 A4 吊销收窄回归：热重启半程（stop revoke=false）后设备 cookie 仍过闸
    /// （「改绑定/改端口热重启不掉线」），显性关闭（revoke=true）后同 cookie 403。
    /// 真实 stop_server 触碰全局 DB / 电源锁 / 隧道进程（零污染红线禁测）——此处以
    /// stop_server_core 注入与生产 stop_server 完全同形的 store/registry 闭包，
    /// 等价锁定「revoke 取值 → 设备有效性」这一收窄语义核心（重启后的监听生效半边
    /// 由 serve/start 既有路径承担，gate 与设备表不受重启影响的判据即本测试）
    #[tokio::test]
    async fn hot_restart_without_revoke_keeps_device_cookie_valid() {
        let state = test_state();
        persist_device(&state, "hn");
        let app = router(state.clone());
        // 初始：cookie 过闸
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/sessions",
                Some("mam_device=hn"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);

        // 热重启半程：停监听不吊销（闭包与生产 stop_server(false) 同形）
        let st_reg = state.clone();
        let st_store = state.clone();
        crate::remote::stop_server_core(
            None,
            false,
            move || {
                st_reg.sse_registry.disconnect_all();
            },
            move || {
                let _ = st_store.store.with(crate::remote::pairing::revoke_all);
            },
            || {},
            || {},
        );
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/sessions",
                Some("mam_device=hn"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            200,
            "revoke=false（热重启）后 cookie 必须仍过闸（设备不掉线）"
        );

        // 显性关闭：吊销 → 同一 cookie 403（收窄前后对照）
        let st_reg = state.clone();
        let st_store = state.clone();
        crate::remote::stop_server_core(
            None,
            true,
            move || {
                st_reg.sse_registry.disconnect_all();
            },
            move || {
                let _ = st_store.store.with(crate::remote::pairing::revoke_all);
            },
            || {},
            || {},
        );
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/sessions",
                Some("mam_device=hn"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "revoke=true（显性关闭）后设备全吊销");
    }

    // ==== M3 Task 1：GET /m/api/v1/host（P8a/P8b 页头数据源） ====
    // 零污染：host 载荷经 host_source 注入缝供给（假 json），不触 settings DAO / 全局 DB。

    /// /host 端点矩阵：无 cookie 403（与 sessions 同一 gate，设备失效语义一致）；
    /// 有效设备 200 返回注入载荷 + Cache-Control: no-store（host 同属门禁下私有数据）
    #[tokio::test]
    async fn host_endpoint_is_gated_and_returns_injected_payload() {
        // 重建 state：host_source 注入假载荷（与 sessions_scan_* 重建 state 的先例一致）
        let state = Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: vec![],
                total_count: 0,
                waiting_count: 0,
            }),
            fresh_session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: vec![],
                total_count: 0,
                waiting_count: 0,
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            // M7 Task 5：注入器缝——端点测试不触 flush 路径，用生产占位（Windows 为 Err 桩）
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            // R5 一键 resume spawn 缝（Task 11）：本组测试不触 session-open，注 no-op 桩
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            // C6：create 缝束缺省 stub（任务簿+发现/pid/工具探测/步距缝），仅
            // session-create 用例就地覆盖
            create_hub: create_hub_stub(),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            // A1 写入确认缝（M9R Task 5）：测试恒命中（首轮即中，零延迟零等待）
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            // 丁T3：本组测试的对话框在场探针缺省「无法判定」（None）——控制类注入
            // 照常投递；「在场即拒」的用例就地建 state 覆盖为假体（见 mode_switch_* 用例）
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": { "name": "jarvis-win", "platform": "windows", "version": "9.9.9-test" },
                    "enabledTools": ["claude", "zcode"]
                })
            }),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            // 本组测试不触 /session-files /file：注入恒空的路径源
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0, // M3 Task 5：空事件通道
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            // M4 T0a：本组测试不触 SSE 断连，空注册表即可
            sse_registry: Arc::new(SseRegistry::default()),
            // M4 T2（brief 指定）：审批队列固定生成器（code 恒 "0000"——本组测试不触
            // /pair/* 则不被消费）；上限注入常量 3 = 默认上限（零 DAO 接触）
            max_devices_source: Box::new(|| 3),
            // M5 A3 新字段：同 test_state 口径（限速器全新 / PIN "1234" / 真实时钟 / 无隧道域名）
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: std::sync::Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            desktop_language: Default::default(),
            // 任务 8：OpenCode 原生交互中枢——测试禁用默认（惰性容器，零 IO；本组用例不触原生路由）
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
        });
        let app = router(state.clone());
        let now = chrono::Utc::now().timestamp_millis();
        state.store.with(|c| {
            crate::remote::pairing::persist_device(
                c,
                &crate::remote::pairing::NewDevice {
                    id: "hd".into(),
                    name: String::new(),
                    ua: String::new(),
                    origin_ip: String::new(),
                    via: String::new(),
                    paired_at: now,
                },
            )
            .unwrap();
        });

        // (1) 无 cookie → 403（gate 全量覆盖新端点，与 sessions 语义一致）
        let r = app
            .clone()
            .oneshot(req("GET", "/m/api/v1/host", None, None))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            403,
            "/host 必须过 gate（设备失效同 sessions 的 403 语义）"
        );

        // (2) 有效设备 → 200 + 注入载荷原样透传
        let r = app
            .clone()
            .oneshot(req("GET", "/m/api/v1/host", Some("mam_device=hd"), None))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"name\":\"jarvis-win\"") && body.contains("\"version\":\"9.9.9-test\""),
            "host 载荷应原样透传，实际 {body}"
        );
        assert!(
            body.contains("\"enabledTools\""),
            "enabledTools 数据源随载荷返回"
        );
    }

    // ==== 三终端语言自适应（2026-10-22）：C-4 连接下发 + C-5 记账端点 ====

    /// 测试设备落库（内存库配对身份——语言账本键与配对身份同源的结构前提）
    fn persist_language_test_device(state: &Arc<RemoteState>, id: &str) {
        state.store.with(|c| {
            crate::remote::pairing::persist_device(
                c,
                &crate::remote::pairing::NewDevice {
                    id: id.into(),
                    name: String::new(),
                    ua: "ua-lang".into(),
                    origin_ip: "127.0.0.1".into(),
                    via: "lan".into(),
                    paired_at: chrono::Utc::now().timestamp_millis(),
                },
            )
            .unwrap();
        });
    }

    /// C-4：已配对连接响应（GET /host）携带 `desktopLanguage`（C-3 内存源当前值）
    /// 与 `manualLanguage`（**该设备**的手动记录）；且下发是纯读——C-5 ⑤：连接下发
    /// **绝不产生任何记账写入**（自动跟随结果绝不落账，设备记录不被桌面语言覆盖）
    #[tokio::test]
    async fn host_paired_response_carries_language_fields_without_writing_ledger() {
        let state = test_state();
        // LanguageSource 是 Clone 的共享句柄：直接经 Arc 解引用推送当前语言
        state
            .desktop_language
            .set(crate::remote::language::UiLanguage::Zh);
        persist_language_test_device(&state, "hd");
        // 预置 hd 的手动记录 = en（该手机曾手动选英文）
        state.store.with(|c| {
            crate::remote::language::set_manual_language(
                c,
                "hd",
                crate::remote::language::UiLanguage::En,
                1000,
            )
            .unwrap();
        });

        let app = crate::remote::server::router(state.clone());
        let r = app
            .oneshot(req("GET", "/m/api/v1/host", Some("mam_device=hd"), None))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"desktopLanguage\":\"zh\""),
            "desktopLanguage 随 C-3 内存源下发，实际 {body}"
        );
        assert!(
            body.contains("\"manualLanguage\":\"en\""),
            "manualLanguage 按设备记录下发（手动优先于桌面语言），实际 {body}"
        );

        // C-5 ⑤：GET 之后账本零变化（行数不变、记录未被改写成桌面语言）
        let rows: i64 = state.store.with(|c| {
            c.query_row("SELECT COUNT(*) FROM remote_device_language", [], |x| {
                x.get(0)
            })
            .unwrap()
        });
        assert_eq!(rows, 1, "连接下发绝不写账（自动结果不入账本）");
        let still = state
            .store
            .with(|c| crate::remote::language::manual_language(c, "hd"));
        assert_eq!(
            still,
            Some(crate::remote::language::UiLanguage::En),
            "下发不覆盖设备手动记录（§1.5 独立计算）"
        );
    }

    /// C-4 未知态：前端尚未推送（内存源未知）与设备无手动记录（新设备）→ 两字段
    /// 如实 null——Rust 只存不判，绝不自行补值（移动端决策链负责兜底，M2）
    #[tokio::test]
    async fn host_language_fields_stay_null_when_unknown_or_unrecorded() {
        let state = test_state(); // desktop_language 保持未知（未推送）
        persist_language_test_device(&state, "hd");
        let app = crate::remote::server::router(state);
        let r = app
            .oneshot(req("GET", "/m/api/v1/host", Some("mam_device=hd"), None))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"desktopLanguage\":null"),
            "未推送 = null（不自行判定），实际 {body}"
        );
        assert!(
            body.contains("\"manualLanguage\":null"),
            "无记录 = null（C-5 ①），实际 {body}"
        );
    }

    /// 全局约束 4 / L1：未配对（无 cookie）与设备失效（已吊销）的响应**不含**
    /// C-4 两字段——语言下发只走已配对通道，配对页拿不到桌面语言
    #[tokio::test]
    async fn unpaired_and_revoked_host_responses_omit_language_fields() {
        let state = test_state();
        state
            .desktop_language
            .set(crate::remote::language::UiLanguage::En);
        persist_language_test_device(&state, "hd");
        let app = crate::remote::server::router(state.clone());

        // ① 无 cookie（未配对）→ 403 且不含语言字段
        let r = app
            .clone()
            .oneshot(req("GET", "/m/api/v1/host", None, None))
            .await
            .unwrap();
        assert_eq!(r.status(), 403);
        let body = body_string(r).await;
        assert!(
            !body.contains("desktopLanguage") && !body.contains("manualLanguage"),
            "未配对响应不得携带 C-4 两字段，实际 {body}"
        );

        // ② 已吊销设备 cookie → 403 同样不含（gate 拒绝，端点根本不执行）
        state
            .store
            .with(|c| crate::remote::pairing::revoke_device(c, "hd").unwrap());
        let r = app
            .oneshot(req("GET", "/m/api/v1/host", Some("mam_device=hd"), None))
            .await
            .unwrap();
        assert_eq!(r.status(), 403);
        let body = body_string(r).await;
        assert!(
            !body.contains("desktopLanguage") && !body.contains("manualLanguage"),
            "过不了闸的响应不得携带 C-4 两字段，实际 {body}"
        );
    }

    /// C-5 写端点矩阵（POST /device-language）：未配对 403 且不落账 → 值集外 400
    /// 且不落账 → 手动写 zh → 200 返回最新记录 `{manual:true,language:"zh"}` →
    /// 再写 en 覆盖（U14 最后一次手动为准）→ 账本读侧与响应逐次一致且不新增行
    #[tokio::test]
    async fn device_language_endpoint_write_matrix() {
        let state = test_state();
        persist_language_test_device(&state, "hd");
        let app = crate::remote::server::router(state.clone());

        // ① 未配对（无 cookie）→ 403（写接口仅已配对会话可调，全局约束 4）
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/device-language",
                None,
                Some(r#"{"language":"zh"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 403);
        assert!(
            state
                .store
                .with(|c| crate::remote::language::manual_language(c, "hd"))
                .is_none(),
            "403 路径绝不落账"
        );

        // ② 值集外（"fr"）→ 400 且不落账（Rust 不判语言，非法即拒）
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/device-language",
                Some("mam_device=hd"),
                Some(r#"{"language":"fr"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        assert!(
            state
                .store
                .with(|c| crate::remote::language::manual_language(c, "hd"))
                .is_none(),
            "非法值不落账"
        );

        // ③ 手动写 zh → 200 + 最新记录 {manual:true, language:"zh"}，账本可读回
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/device-language",
                Some("mam_device=hd"),
                Some(r#"{"language":"zh"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"manual\":true") && body.contains("\"language\":\"zh\""),
            "响应返回该设备最新记录，实际 {body}"
        );
        assert_eq!(
            state
                .store
                .with(|c| crate::remote::language::manual_language(c, "hd")),
            Some(crate::remote::language::UiLanguage::Zh)
        );

        // ④ 再写 en → 覆盖（最后一次手动为准，U14），响应与账本同步、不新增行
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/device-language",
                Some("mam_device=hd"),
                Some(r#"{"language":"en"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"manual\":true") && body.contains("\"language\":\"en\""),
            "覆盖后响应返回最新记录，实际 {body}"
        );
        assert_eq!(
            state
                .store
                .with(|c| crate::remote::language::manual_language(c, "hd")),
            Some(crate::remote::language::UiLanguage::En)
        );
        let rows: i64 = state.store.with(|c| {
            c.query_row("SELECT COUNT(*) FROM remote_device_language", [], |x| {
                x.get(0)
            })
            .unwrap()
        });
        assert_eq!(rows, 1, "同设备反复切换只占一行（覆盖不新增）");
    }

    /// §6.4-3 / L2 路由级钉死：配对 → 该设备写手动记录 → 同一浏览器重配
    /// （指纹 upsert 复用同一设备 id）→ 记录清零（读作无记录，回到跟随桌面语言，
    /// 连接下发如实 null）。配对行为本身（身份签发/名额语义）零改动——全局约束 12。
    #[tokio::test]
    async fn repairing_same_device_clears_language_ledger_record() {
        let (state, _t) = a3_state(Some("1234"), 10, &[], &[], &[], false);
        let app = router(state.clone());

        // ① 首次配对（同浏览器 = 同 UA + 同来源 → 同指纹）
        let r = app
            .clone()
            .oneshot(pin_post(
                "203.0.113.7:53001",
                None,
                Some("ua-repair"),
                r#"{"pin":"1234","name":"我的手机"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let id1 = cookie_device_id(&r);
        // 预置该设备的手动语言记录 = en（曾手动选英文），另设他设备记录作对照组
        state.store.with(|c| {
            crate::remote::language::set_manual_language(
                c,
                &id1,
                crate::remote::language::UiLanguage::En,
                1000,
            )
            .unwrap();
            crate::remote::language::set_manual_language(
                c,
                "other-device",
                crate::remote::language::UiLanguage::Zh,
                1000,
            )
            .unwrap();
        });

        // ② 同一浏览器重配（同 UA + 同来源）→ 指纹命中旧行，复用同一设备 id
        //（正是「记录会穿越重配幸存」的路径——本测试的变异锚点）
        let r = app
            .clone()
            .oneshot(pin_post(
                "203.0.113.7:53001",
                None,
                Some("ua-repair"),
                r#"{"pin":"1234","name":"我的手机"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let id2 = cookie_device_id(&r);
        assert_eq!(
            id2, id1,
            "upsert 命中必须复用同一设备 id（评审 B 语义，cookie 下发依赖它）"
        );

        // ③ 重配完成 → 该设备手动记录清零；按键级隔离，他设备记录不受影响
        assert_eq!(
            state
                .store
                .with(|c| crate::remote::language::manual_language(c, &id1)),
            None,
            "重新配对 = 记录清零，回到自动跟随（§6.4-3 / L2）"
        );
        assert_eq!(
            state
                .store
                .with(|c| crate::remote::language::manual_language(c, "other-device")),
            Some(crate::remote::language::UiLanguage::Zh),
            "清零只作用于重配设备，他设备记录不动"
        );
    }

    /// /session-messages（M3 Task 7）端点矩阵：gate 403 → 缺参 400 → 注入源 200
    /// （载荷 camelCase 且 no-store）→ 读取失败 404（错误细节不外泄）。
    /// 零污染：message_source 注入假源，不触任何真实工具数据目录
    #[tokio::test]
    async fn session_messages_endpoint_is_gated_and_shaped() {
        let captured: Arc<std::sync::Mutex<Vec<(String, String, usize)>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let cap = captured.clone();
        let state = Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: vec![],
                total_count: 0,
                waiting_count: 0,
            }),
            fresh_session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: vec![],
                total_count: 0,
                waiting_count: 0,
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            // M7 Task 5：注入器缝——端点测试不触 flush 路径，用生产占位（Windows 为 Err 桩）
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            // R5 一键 resume spawn 缝（Task 11）：本组测试不触 session-open，注 no-op 桩
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            // C6：create 缝束缺省 stub（任务簿+发现/pid/工具探测/步距缝），仅
            // session-create 用例就地覆盖
            create_hub: create_hub_stub(),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            // A1 写入确认缝（M9R Task 5）：测试恒命中（首轮即中，零延迟零等待）
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            // 丁T3：本组测试的对话框在场探针缺省「无法判定」（None）——控制类注入
            // 照常投递；「在场即拒」的用例就地建 state 覆盖为假体（见 mode_switch_* 用例）
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| serde_json::Value::Null),
            message_source: Box::new(move |agent: &str, sid: &str, limit: usize| {
                cap.lock()
                    .unwrap()
                    .push((agent.to_string(), sid.to_string(), limit));
                if sid == "sess_hit" {
                    Ok(crate::remote::content::MessagesPage {
                        messages: vec![
                            crate::remote::content::SessionMessage {
                                seq: 0,
                                role: "user".into(),
                                kind: "user".into(),
                                content: "你好".into(),
                                ts: Some(1000),
                                tool_name: None,
                                tool_args: None,
                                collapsed: false,
                                media: Vec::new(),
                                blocks: Vec::new(),
                            },
                            crate::remote::content::SessionMessage {
                                seq: 1,
                                role: "assistant".into(),
                                kind: "tool-call".into(),
                                content: "调用 Bash".into(),
                                ts: Some(1001),
                                tool_name: Some("Bash".into()),
                                tool_args: Some(r#"{"cmd":"ls"}"#.into()),
                                collapsed: true,
                                media: Vec::new(),
                                blocks: Vec::new(),
                            },
                        ],
                        truncated: false,
                        cwd: None,
                        older_before: None,
                        codex_saved_source: None,
                        dsh_model_summary: None,
                    })
                } else {
                    Err("内部路径细节不应出现在响应里".to_string())
                }
            }),
            // 本测试不触 /session-files：注入恒空的路径源
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            // M4 T0a：本组测试不触 SSE 断连，空注册表即可
            sse_registry: Arc::new(SseRegistry::default()),
            // M4 T2（brief 指定）：审批队列固定生成器（code 恒 "0000"——本组测试不触
            // /pair/* 则不被消费）；上限注入常量 3 = 默认上限（零 DAO 接触）
            max_devices_source: Box::new(|| 3),
            // M5 A3 新字段：同 test_state 口径（限速器全新 / PIN "1234" / 真实时钟 / 无隧道域名）
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: std::sync::Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            desktop_language: Default::default(),
            // 任务 8：OpenCode 原生交互中枢——测试禁用默认（惰性容器，零 IO；本组用例不触原生路由）
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
        });
        let app = router(state.clone());
        let now = chrono::Utc::now().timestamp_millis();
        state.store.with(|c| {
            crate::remote::pairing::persist_device(
                c,
                &crate::remote::pairing::NewDevice {
                    id: "cm".into(),
                    name: String::new(),
                    ua: String::new(),
                    origin_ip: String::new(),
                    via: String::new(),
                    paired_at: now,
                },
            )
            .unwrap();
        });

        // (1) 无 cookie → 403（nest 内层 gate 结构性覆盖新路由）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-messages?agent_type=zcode&session_id=sess_hit",
                None,
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "新端点必须过 gate");

        // (2) 缺 agent_type / 缺 session_id / 空白 session_id → 400
        for uri in [
            "/m/api/v1/session-messages?session_id=sess_hit",
            "/m/api/v1/session-messages?agent_type=zcode",
            "/m/api/v1/session-messages?agent_type=zcode&session_id=%20%20",
        ] {
            let r = app
                .clone()
                .oneshot(req("GET", uri, Some("mam_device=cm"), None))
                .await
                .unwrap();
            assert_eq!(r.status(), 400, "缺参必须 400：{uri}");
        }

        // (3) 命中 → 200 + camelCase 载荷 + no-store；参数正确传入注入源（limit 默认 200）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-messages?agent_type=zcode&session_id=sess_hit",
                Some("mam_device=cm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(
            r.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store"),
            "会话正文是门禁下私有数据，禁止中间层缓存"
        );
        let body = body_string(r).await;
        assert!(
            body.contains("\"messages\"") && body.contains("\"toolName\":\"Bash\""),
            "载荷必须 camelCase（toolName/toolArgs/collapsed），实际 {body}"
        );
        // Bug 1 修复（M3 验收）：载荷携带 truncated（头部截断标记），移动端据此决定
        // 是否提供「加载更早消息」
        assert!(
            body.contains("\"truncated\":false"),
            "载荷必须含 truncated 字段，实际 {body}"
        );
        assert!(body.contains("\"toolArgs\"") && body.contains("\"collapsed\":true"));
        assert_eq!(
            captured.lock().unwrap().first().cloned(),
            Some(("zcode".to_string(), "sess_hit".to_string(), 200)),
            "handler 应把 agent_type/session_id/默认 limit 传给内容源"
        );

        // (4) 读取失败 → 404 空语义；limit 查询参数透传
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-messages?agent_type=claude&session_id=sess_miss&limit=50",
                Some("mam_device=cm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 404, "读取失败必须 404");
        let body = body_string(r).await;
        assert!(!body.contains("内部路径细节"), "错误细节只进日志不外泄");
        assert_eq!(
            captured.lock().unwrap().last().cloned(),
            Some(("claude".to_string(), "sess_miss".to_string(), 50)),
            "limit 查询参数应透传"
        );
    }

    /// A06 fix（2026-11-15 审查 Important-1）路由层键缺席契约：`olderBefore`
    /// 只允许在真实存在续页游标时出现在 HTTP 载荷——非 DSH 面（不支持续页）
    /// 与 DSH 最旧页（已到头）都必须**键缺席**（`null` 也算在场：按键存在性
    /// 判断续页支持的消费端会把 null 当作错误信号）。组装点在手写 json!，
    /// 本用例钉住真实路由层而非仅 MessagesPage 序列化。
    #[tokio::test]
    async fn session_messages_omit_older_before_key_when_unsupported_or_oldest() {
        // (a) 非 DSH 面：假 message_source 恒 older_before=None → 键缺席
        let state = Arc::new(RemoteState {
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: vec![],
                total_count: 0,
                waiting_count: 0,
            }),
            fresh_session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: vec![],
                total_count: 0,
                waiting_count: 0,
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            create_hub: create_hub_stub(),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| serde_json::Value::Null),
            message_source: Box::new(|_agent: &str, sid: &str, _limit: usize| {
                if sid == "sess_hit" {
                    Ok(crate::remote::content::MessagesPage {
                        messages: vec![crate::remote::content::SessionMessage {
                            seq: 0,
                            role: "user".into(),
                            kind: "user".into(),
                            content: "你好".into(),
                            ts: Some(1000),
                            tool_name: None,
                            tool_args: None,
                            collapsed: false,
                            media: Vec::new(),
                            blocks: Vec::new(),
                        }],
                        truncated: false,
                        cwd: None,
                        older_before: None,
                        codex_saved_source: None,
                        dsh_model_summary: None,
                    })
                } else {
                    Err("内部路径细节不应出现在响应里".to_string())
                }
            }),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            pairing_counter: Box::new(Vec::new),
            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: std::sync::Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            desktop_language: Default::default(),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
        });
        {
            let st = state.clone();
            st.store.with(|c| {
                crate::remote::pairing::persist_device(
                    c,
                    &crate::remote::pairing::NewDevice {
                        id: "cm".into(),
                        name: String::new(),
                        ua: String::new(),
                        origin_ip: String::new(),
                        via: String::new(),
                        paired_at: chrono::Utc::now().timestamp_millis(),
                    },
                )
                .unwrap();
            });
        }
        let r = router(state.clone())
            .oneshot(req(
                "GET",
                "/m/api/v1/session-messages?agent_type=zcode&session_id=sess_hit",
                Some("mam_device=cm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(
            v.get("olderBefore").is_none(),
            "非 DSH 面不得出现 olderBefore 键（null 也算在场）: {body}"
        );

        // (b) DSH 面：真实整读路径走到底（truncated=false 的最旧页）→ 键缺席。
        // 归属核验经 resolver 缝直通隔离 home（非本用例变量）。
        let dir = tempfile::tempdir().unwrap();
        let dsh_root = dir.path().to_path_buf();
        let header = r#"{"type":"session","version":3,"id":"session-pg","cwd":"/tmp/p","createdAt":1000,"isSeeded":false}"#;
        let mut events = String::new();
        for i in 0..5 {
            events.push_str(&format!(
                r#"{{"type":"user/message","seq":{i},"time":{i},"data":{{"content":[{{"type":"text","text":"m{i}"}}],"source":{{"kind":"user"}}}}}}
"#
            ));
        }
        let frame = zstd::stream::encode_all(format!("{header}\n{events}").as_bytes(), 3).unwrap();
        let sess = dsh_root.join("sessions").join("--proj--").join("pg");
        std::fs::create_dir_all(&sess).unwrap();
        std::fs::write(sess.join("session.v3.jsonl.zstd"), &frame).unwrap();

        let hub = crate::services::dsh_control::DshControlHub::disabled_arc();
        let resolver_root = dsh_root.clone();
        hub.set_readonly_root_resolver(Arc::new(move |_id: &str, _sid: &str| {
            Ok(resolver_root.clone())
        }));
        let dsh_state = Arc::new(RemoteState {
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
            fresh_session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: vec![{
                    let mut s = inj_sess(
                        "session-pg",
                        crate::session::AgentType::Dsh,
                        7,
                        crate::session::SessionStatus::Finished,
                    );
                    s.dsh_instance_id = Some("inst-pg".into());
                    s
                }],
                total_count: 1,
                waiting_count: 0,
            }),
            session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: vec![],
                total_count: 0,
                waiting_count: 0,
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            create_hub: create_hub_stub(),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| serde_json::Value::Null),
            message_source: Box::new(|_, _, _| Err("DSH 分支不经该缝".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            pairing_counter: Box::new(Vec::new),
            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: hub,
            dsh_auto_adapt_source: std::sync::Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            desktop_language: Default::default(),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
        });
        {
            let st = dsh_state.clone();
            st.store.with(|c| {
                crate::remote::pairing::persist_device(
                    c,
                    &crate::remote::pairing::NewDevice {
                        id: "cm".into(),
                        name: String::new(),
                        ua: String::new(),
                        origin_ip: String::new(),
                        via: String::new(),
                        paired_at: chrono::Utc::now().timestamp_millis(),
                    },
                )
                .unwrap();
            });
        }
        let app = router(dsh_state);
        // 尾窗首页（5 条取 2 → 截断，游标在场）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-messages?agent_type=dsh&session_id=session-pg&instanceId=inst-pg&limit=2",
                Some("mam_device=cm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["truncated"], serde_json::json!(true), "{body}");
        let mut cursor = v["olderBefore"].as_i64().expect("截断首页必须携带游标");
        // 沿游标推进到最旧页：中间页带键，末页 truncated=false 且键缺席
        for _ in 0..8 {
            let r = app
                .clone()
                .oneshot(req(
                    "GET",
                    &format!(
                        "/m/api/v1/session-messages?agent_type=dsh&session_id=session-pg&instanceId=inst-pg&limit=2&before={cursor}"
                    ),
                    Some("mam_device=cm"),
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 200);
            let body = body_string(r).await;
            let v: serde_json::Value = serde_json::from_str(&body).unwrap();
            if v["truncated"] == serde_json::json!(false) {
                assert!(
                    v.get("olderBefore").is_none(),
                    "DSH 最旧页不得出现 olderBefore 键（null 也算在场）: {body}"
                );
                return;
            }
            cursor = v["olderBefore"]
                .as_i64()
                .expect("truncated 页必须携带游标（键缺席即失败）");
        }
        panic!("游标未在 8 跳内收敛到最旧页");
    }

    // ==== M3 Task 8：GET /m/api/v1/file + /session-files（安全文件读取与路径提取） ====
    // 零污染：session_source 注入 tempdir 项目目录的会话，被读文件均为 tempdir 内
    // 现造文件；path_source 注入固定路径表——不触任何真实数据目录

    /// file / session-files 端点矩阵：gate 403 → 缺参 400 → 会话不存在 404 →
    /// cwd 内文本 200（JSON 载荷 + no-store）→ 图片 200（二进制 + Content-Type）→
    /// 文件不存在、目录、超限和 I/O 错误各返回 403 与对应原因码。
    #[tokio::test]
    async fn file_endpoints_are_gated_and_safe() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().to_str().unwrap().to_string();
        std::fs::write(tmp.path().join("hello.txt"), "hello mam").unwrap();
        std::fs::write(tmp.path().join("pic.png"), [0x89u8, b'P', b'N', b'G']).unwrap();
        std::fs::write(tmp.path().join("big.txt"), vec![b'a'; 500 * 1024 + 1]).unwrap();
        let session = crate::session::Session {
            id: "sess_file".into(),
            agent_type: crate::session::AgentType::Claude,
            project_name: "proj".into(),
            project_path: cwd.clone(),
            title: None,
            git_branch: None,
            github_url: None,
            status: crate::session::SessionStatus::Idle,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: "2026-09-15T00:00:00Z".into(),
            pid: 1,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: crate::session::ProcessForm::Cli,
            jump_supported: false,
            unread: false,
            unread_turned_green_at_ms: None,
            dsh_instance_id: None,
            dsh_subagent: None,
        };
        let state = Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new({
                let session = session.clone();
                move || crate::session::SessionsResponse {
                    sessions: vec![session.clone()],
                    total_count: 1,
                    waiting_count: 0,
                }
            }),
            fresh_session_source: Box::new(move || crate::session::SessionsResponse {
                sessions: vec![session.clone()],
                total_count: 1,
                waiting_count: 0,
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            // M7 Task 5：注入器缝——端点测试不触 flush 路径，用生产占位（Windows 为 Err 桩）
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            // R5 一键 resume spawn 缝（Task 11）：本组测试不触 session-open，注 no-op 桩
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            // C6：create 缝束缺省 stub（任务簿+发现/pid/工具探测/步距缝），仅
            // session-create 用例就地覆盖
            create_hub: create_hub_stub(),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            // A1 写入确认缝（M9R Task 5）：测试恒命中（首轮即中，零延迟零等待）
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            // 丁T3：本组测试的对话框在场探针缺省「无法判定」（None）——控制类注入
            // 照常投递；「在场即拒」的用例就地建 state 覆盖为假体（见 mode_switch_* 用例）
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| serde_json::Value::Null),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| {
                (
                    vec![crate::remote::files::FileEntry {
                        path: "src/main.rs".to_string(),
                        file_key: None,
                        last_seq: 1,
                        last_ts: None,
                        hits: 1,
                        modified: false,
                        origin: crate::remote::files::FileOrigin::ToolRead,
                    }],
                    false,
                )
            }),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            // M4 T0a：本组测试不触 SSE 断连，空注册表即可
            sse_registry: Arc::new(SseRegistry::default()),
            // M4 T2（brief 指定）：审批队列固定生成器（code 恒 "0000"——本组测试不触
            // /pair/* 则不被消费）；上限注入常量 3 = 默认上限（零 DAO 接触）
            max_devices_source: Box::new(|| 3),
            // M5 A3 新字段：同 test_state 口径（限速器全新 / PIN "1234" / 真实时钟 / 无隧道域名）
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: std::sync::Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            desktop_language: Default::default(),
            // 任务 8：OpenCode 原生交互中枢——测试禁用默认（惰性容器，零 IO；本组用例不触原生路由）
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
        });
        let app = router(state.clone());
        persist_device(&state, "fe");

        // (1) gate：无 cookie 访问 file / session-files → 403（nest 内层 gate 结构性覆盖）
        for uri in [
            "/m/api/v1/file?session_id=sess_file&path=hello.txt",
            "/m/api/v1/session-files?agent_type=claude&session_id=sess_file",
        ] {
            let r = app
                .clone()
                .oneshot(req("GET", uri, None, None))
                .await
                .unwrap();
            assert_eq!(r.status(), 403, "新端点必须过 gate：{uri}");
        }

        // (2) 缺参 / 空白参数 → 400
        for uri in [
            "/m/api/v1/file?path=hello.txt",
            "/m/api/v1/file?session_id=sess_file",
            "/m/api/v1/file?session_id=sess_file&path=",
            "/m/api/v1/file?session_id=sess_file&path=%20",
            "/m/api/v1/file?session_id=%20&path=hello.txt",
        ] {
            let r = app
                .clone()
                .oneshot(req("GET", uri, Some("mam_device=fe"), None))
                .await
                .unwrap();
            assert_eq!(r.status(), 400, "缺参必须 400：{uri}");
        }

        // (3) 会话不在快照中 → 404
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/file?session_id=sess_miss&path=hello.txt",
                Some("mam_device=fe"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 404, "session_id 不在快照必须 404");

        // (4) cwd 内文本 → 200 JSON {content, mime, size} + no-store（相对路径形态）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/file?session_id=sess_file&path=hello.txt",
                Some("mam_device=fe"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(
            r.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store"),
            "门禁下的私有文件内容禁止中间层缓存"
        );
        let body = body_string(r).await;
        assert!(
            body.contains("\"content\":\"hello mam\"")
                && body.contains("\"mime\":\"text/plain\"")
                && body.contains("\"size\":9"),
            "文本载荷形状 content/mime/size 三键，实际 {body}"
        );

        // (5) 图片 → 200 二进制 + Content-Type: image/png（绝对路径形态 + 含空格文件名
        //     的 URL 编码变体一并覆盖查询串解码）
        std::fs::write(tmp.path().join("with space.png"), [0x89u8, b'P']).unwrap();
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                &format!(
                    "/m/api/v1/file?session_id=sess_file&path={}",
                    uri_encode(&tmp.path().join("with space.png").to_string_lossy())
                ),
                Some("mam_device=fe"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "含空格的绝对路径（URL 编码）应可读取");
        assert_eq!(header(&r, "content-type"), "image/png");
        // 终审 Important 2：所有图片二进制响应必须带嗅探防护双头——SVG 以顶层文档
        // 加载时可执行内嵌脚本（同源脚本可 fetch 会话数据，SameSite=Lax 不防同源），
        // CSP 断脚本/取资源 + nosniff 防 MIME 嗅探误判（png 与 svg 同一分支，双头断言一致）
        assert_eq!(header(&r, "content-security-policy"), "default-src 'none'");
        assert_eq!(header(&r, "x-content-type-options"), "nosniff");
        let bytes = r.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(bytes.as_ref(), &[0x89, b'P'], "图片走二进制直传");

        // (5b) SVG 直出（终审 Important 2 的直接场景）：image/svg+xml 同样带
        //      CSP + nosniff 双头——内容可含脚本的图片 mime 是防护重点
        std::fs::write(
            tmp.path().join("icon.svg"),
            "<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>",
        )
        .unwrap();
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/file?session_id=sess_file&path=icon.svg",
                Some("mam_device=fe"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "cwd 内 svg 应可读取");
        assert_eq!(header(&r, "content-type"), "image/svg+xml");
        assert_eq!(
            header(&r, "content-security-policy"),
            "default-src 'none'",
            "SVG 直出必须断一切脚本与子资源"
        );
        assert_eq!(header(&r, "x-content-type-options"), "nosniff");

        // (6–7) 已认证请求的文件读取失败 → 403 + 结构化原因码。
        for (path, reason) in [
            ("nope.txt", "not_found"),
            (".", "not_file"),
            ("big.txt", "too_large"),
            ("invalid%00name.txt", "io"),
        ] {
            let r = app
                .clone()
                .oneshot(req(
                    "GET",
                    &format!("/m/api/v1/file?session_id=sess_file&path={path}"),
                    Some("mam_device=fe"),
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 403, "{path} 必须返回 403");
            let body: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
            assert_eq!(body["error"], reason, "{path} 必须返回对应的原因码");
        }

        // (8) /session-files：缺参 400 → 命中 200 {files:[...]} + no-store
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-files?session_id=sess_file",
                Some("mam_device=fe"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-files?agent_type=claude&session_id=sess_file",
                Some("mam_device=fe"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(
            r.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store"),
            "文件路径表是门禁下私有数据，禁止中间层缓存"
        );
        // M3+ 富化形状：结构化条目（camelCase）+ truncated
        let files_body = body_string(r).await;
        assert!(
            files_body.contains("\"path\":\"src/main.rs\"")
                && files_body.contains("\"lastSeq\":1")
                && files_body.contains("\"hits\":1")
                && files_body.contains("\"truncated\":false"),
            "session-files 应透传注入路径源的结构化条目，实际 {files_body}"
        );
        let files_json: serde_json::Value = serde_json::from_str(&files_body).unwrap();
        // fileKey = 三池比较键（file_identity_key）：统一分隔符 + Windows 语义折叠
        // 大小写——期望键必须经同一归一化函数产出，否则 Windows 上恒红（展示 path
        // 字段原样保留，比较键不是展示路径）。cwd 传 None 是安全的：join 后已是
        // 绝对路径，与生产「cwd + 相对路径」的产物逐字符一致。
        let expected_key = crate::file_identity::file_identity_key(
            &tmp.path().join("src/main.rs").to_string_lossy(),
            None,
            cfg!(windows),
        );
        assert_eq!(
            files_json["files"][0]["fileKey"], expected_key,
            "文件池身份键须按预览端点使用的会话 cwd 解析，且不存在的文件也有键（三池归一化口径）"
        );
    }

    /// D22（2026-11-12 note §三）端点级回归锁（原 M5 P2-a 敏感黑名单端到端锁的
    /// F7.03 口径更新）：/file 端点必须**消费** home_source 并把它传进
    /// read_file_safe——3d22e2e 曾把端点调用改传 None（当时 = 主目录内黑名单
    /// 整段失效）；D22 后读侧不再用 home 做目录判定，但接线不能漂移（缝保留，
    /// 参数必须照传，即使读侧暂不消费）。探针 = 调用标记（照
    /// session_messages_endpoint_is_gated_and_shaped 的捕获注入先例），端点漏接
    /// home_source 时 hit 恒 false，断言直接变红。
    /// 行为口径（照 files.rs sensitive_paths_readable_even_when_home_base_unusable
    /// / sensitive_dirs_preview_like_any_other_file_after_d22）：主目录内凭据等
    /// 敏感段路径 → 200 可读（OS 权限为准），不再伪报目录策略拒绝。
    #[tokio::test]
    async fn file_endpoint_reads_sensitive_paths_inside_home_after_d22() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let proj = home.join("Desktop").join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let ok_file = proj.join("ok.txt");
        std::fs::write(&ok_file, "fine").unwrap();
        let secret = home.join(".ssh").join("id_rsa");
        std::fs::create_dir_all(secret.parent().unwrap()).unwrap();
        std::fs::write(&secret, "PRIVATE").unwrap();
        let home_s = home.to_str().unwrap().to_string();

        let session = crate::session::Session {
            id: "sess_home".into(),
            agent_type: crate::session::AgentType::Claude,
            project_name: "proj".into(),
            project_path: proj.to_str().unwrap().to_string(),
            title: None,
            git_branch: None,
            github_url: None,
            status: crate::session::SessionStatus::Idle,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: "2026-09-15T00:00:00Z".into(),
            pid: 1,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: crate::session::ProcessForm::Cli,
            jump_supported: false,
            unread: false,
            unread_turned_green_at_ms: None,
            dsh_instance_id: None,
            dsh_subagent: None,
        };
        let hit = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let h = hit.clone();
        let state = Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new({
                let session = session.clone();
                move || crate::session::SessionsResponse {
                    sessions: vec![session.clone()],
                    total_count: 1,
                    waiting_count: 0,
                }
            }),
            fresh_session_source: Box::new(move || crate::session::SessionsResponse {
                sessions: vec![session.clone()],
                total_count: 1,
                waiting_count: 0,
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            // R5 一键 resume spawn 缝（Task 11）：本组测试不触 session-open，注 no-op 桩
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            // C6：create 缝束缺省 stub（任务簿+发现/pid/工具探测/步距缝），仅
            // session-create 用例就地覆盖
            create_hub: create_hub_stub(),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            // A1 写入确认缝（M9R Task 5）：测试恒命中（首轮即中，零延迟零等待）
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            // 丁T3：本组测试的对话框在场探针缺省「无法判定」（None）——控制类注入
            // 照常投递；「在场即拒」的用例就地建 state 覆盖为假体（见 mode_switch_* 用例）
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| serde_json::Value::Null),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            // 探针 + 注入 tmpdir home（零接触真实主目录）
            home_source: Box::new(move || {
                h.store(true, std::sync::atomic::Ordering::SeqCst);
                Some(home_s.clone())
            }),
            // C7：配对计数缝缺省空表（本用例不触配对打标）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: std::sync::Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            desktop_language: Default::default(),
            // 任务 8：OpenCode 原生交互中枢——测试禁用默认（惰性容器，零 IO；本组用例不触原生路由）
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
        });
        let app = router(state.clone());
        persist_device(&state, "fe");

        // (1) 主目录内凭据 → 200 可读（D22：准入已取消，OS 权限为准）+ no-store +
        // 内容原样回读；探针 hit 断言保持——接线漂移仍是本锁的第一拦截线
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                &format!(
                    "/m/api/v1/file?session_id=sess_home&path={}",
                    uri_encode(&secret.to_string_lossy())
                ),
                Some("mam_device=fe"),
                None,
            ))
            .await
            .unwrap();
        assert!(
            hit.load(std::sync::atomic::Ordering::SeqCst),
            "/file 必须消费 home_source 并照传 read_file_safe（漏接 = 接线漂移，3d22e2e 回归形态）"
        );
        assert_eq!(
            r.status(),
            200,
            "D22 后主目录内凭据不再按目录策略拒绝，须可预览（OS 权限为准）"
        );
        assert_eq!(
            r.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store"),
            "门禁下的私有文件内容禁止中间层缓存"
        );
        let b = body_string(r).await;
        assert!(b.contains("PRIVATE"), "200 体必须原样回读凭据内容: {b}");

        // (2) 主目录内普通文件 → 200（与 (1) 同口径；回归不变量保持）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                &format!(
                    "/m/api/v1/file?session_id=sess_home&path={}",
                    uri_encode(&ok_file.to_string_lossy())
                ),
                Some("mam_device=fe"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "主目录内普通文件必须放行");

        // (3) D22 不再按目录名拒绝本人预览；home 接线由 (1) 的 hit 探针验证。
        let outside_secret = tmp.path().join("outside").join(".ssh").join("id_rsa");
        std::fs::create_dir_all(outside_secret.parent().unwrap()).unwrap();
        std::fs::write(&outside_secret, "PRIVATE").unwrap();
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                &format!(
                    "/m/api/v1/file?session_id=sess_home&path={}",
                    uri_encode(&outside_secret.to_string_lossy())
                ),
                Some("mam_device=fe"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "D22 后主目录外凭据根按本人预览放行");

        // (4) D22 同样保留主目录外普通文件的预览。
        let outside_plain = tmp.path().join("outside").join("notes.md");
        std::fs::write(&outside_plain, "# ok\n").unwrap();
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                &format!(
                    "/m/api/v1/file?session_id=sess_home&path={}",
                    uri_encode(&outside_plain.to_string_lossy())
                ),
                Some("mam_device=fe"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "D22 后主目录外普通文件仍可预览");

        // D22：同一预览路由不再按文件名或目录名区分普通文件。
        for relative in [
            "Desktop/readme.md",
            "Downloads/readme.md",
            "Desktop/.env.example",
            "Desktop/env.example",
            "Desktop/.env",
            "Desktop/.env.local",
            ".claude/plans/plan.md",
            ".claude/plans-x/plan.md",
            ".codex/plans/plan.md",
            ".codex/generated_images/thread/image.png",
            ".codex/generated_images-x/thread/image.png",
            ".kimi-code/sessions/workdir/session/agents/main/plans/plan.md",
            ".kimi-code/x/y/agents/main/plans/plan.md",
            ".config/agents/main/plans/report.md",
        ] {
            let path = home.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"fixture").unwrap();
            let response = app
                .clone()
                .oneshot(req(
                    "GET",
                    &format!(
                        "/m/api/v1/file?session_id=sess_home&path={}",
                        uri_encode(&path.to_string_lossy())
                    ),
                    Some("mam_device=fe"),
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), 200, "{relative}");
        }
    }

    /// 查询参数值的最小 URL 编码（测试助手：空格 → %20；其余字符测试数据不含）
    fn uri_encode(s: &str) -> String {
        s.replace(' ', "%20")
    }

    /// 从 Set-Cookie 取设备 id（`mam_device=<id>; Path=/m; ...`）
    fn cookie_device_id(resp: &axum::http::Response<Body>) -> String {
        let v = resp
            .headers()
            .get("set-cookie")
            .expect("应携带 Set-Cookie")
            .to_str()
            .unwrap()
            .to_string();
        v.split(';')
            .next()
            .unwrap()
            .strip_prefix("mam_device=")
            .unwrap()
            .to_string()
    }

    // ==== M5 A3：/pair/pin 端点（密码制配对）+ 零豁免矩阵 ====
    // 安全是本任务的存在意义：穿透测试锁定「回环/隧道流量都借不到放行豁免」——
    // 2026-10-06 起鉴权只有一条规则（有效设备凭据），见 gate 模块头。

    /// A3 专用 state：PIN 源 / 设备上限 / via 域名（tunnel_error=true → None 哨兵）/
    /// **限速声明表**（与生产同构：只声明 quick/named 两路 CF 通道）/ 可推进时钟全注入
    /// （零 DB 零真实隧道）。ts_hosts = tailscale 机器域名名单（§C1，**纯装饰 via 用**；
    /// **不进限速声明表**——Funnel 无 Cloudflare 边缘，同名头可伪造，见
    /// `gate::cloudflare_rate_channels`）。
    /// 返回时钟句柄供限速到期测试推进（state_with_clock 同目的，零 sleep）
    fn a3_state(
        pin: Option<&str>,
        max_devices: usize,
        quick_hosts: &[&str],
        named_hosts: &[&str],
        ts_hosts: &[&str],
        tunnel_error: bool,
    ) -> (Arc<RemoteState>, Arc<std::sync::atomic::AtomicI64>) {
        let t = Arc::new(std::sync::atomic::AtomicI64::new(1_000_000));
        let now = t.clone();
        let quick: Vec<String> = quick_hosts.iter().map(|s| s.to_string()).collect();
        let named: Vec<String> = named_hosts.iter().map(|s| s.to_string()).collect();
        let ts: Vec<String> = ts_hosts.iter().map(|s| s.to_string()).collect();
        let pin_owned: Option<String> = pin.map(|s| s.to_string());
        // 限速声明源（§G5 / 评审 A-I2）：与生产**同构**——只声明 Cloudflare 两路
        // （权威头由 gate::cloudflare_rate_channels 钉死）；ts 名单刻意不进表，
        // 这样"未声明通道 → 全局桶"在端点级也可断言。tunnel_error ⇒ 零声明（fail-closed）。
        // 顺序在 via_source 之前：后者 move 掉 quick/named，本闭包先克隆一份
        let rate_channels: Box<crate::remote::gate::RateBucketChannelsSource> = if tunnel_error {
            Box::new(Vec::new)
        } else {
            let (q, n) = (quick.clone(), named.clone());
            Box::new(move || crate::remote::gate::cloudflare_rate_channels(q.clone(), n.clone()))
        };
        // via 域名源：tunnel_error=true 模拟快照错误终态 → None 哨兵（原 gate 豁免
        // 判定随 2026-10-06 §G2 退役，None 哨兵仅供 via 保守回落 lan）
        let via_source: Box<ViaHostsSource> = if tunnel_error {
            Box::new(|| None)
        } else {
            Box::new(move || Some((quick.clone(), named.clone(), ts.clone())))
        };
        (
            Arc::new(RemoteState {
                ui_config_source: Box::new(|| None),
                subagent_source: std::collections::HashMap::new(),
                subagent_message_source: std::collections::HashMap::new(),
                capability_table: crate::inject::capability::new_table(),
                session_source: Box::new(|| crate::session::SessionsResponse {
                    sessions: vec![],
                    total_count: 7,
                    waiting_count: 0,
                }),
                fresh_session_source: Box::new(|| crate::session::SessionsResponse {
                    sessions: vec![],
                    total_count: 7,
                    waiting_count: 0,
                }),
                store: crate::remote::pairing::DeviceStore::memory(),
                // M7 Task 5：注入器缝——端点测试不触 flush 路径，用生产占位（Windows 为 Err 桩）
                injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
                // R5 一键 resume spawn 缝（Task 11）：本组测试不触 session-open，注 no-op 桩
                resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
                // C6：create 缝束缺省 stub（任务簿+发现/pid/工具探测/步距缝），仅
                // session-create 用例就地覆盖
                create_hub: create_hub_stub(),
                archive_source: Box::new(Vec::new),
                archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
                // A1 写入确认缝（M9R Task 5）：测试恒命中（首轮即中，零延迟零等待）
                confirm_probe: std::sync::Arc::new(|_, _, _| true),
                // 丁T3：本组测试的对话框在场探针缺省「无法判定」（None）——控制类注入
                // 照常投递；「在场即拒」的用例就地建 state 覆盖为假体（见 mode_switch_* 用例）
                dialog_probe: std::sync::Arc::new(|_, _| None),
                screen_probe: std::sync::Arc::new(|_, _| None),
                host_source: Box::new(|| serde_json::Value::Null),
                message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
                path_source: Box::new(|_, _, _| (Vec::new(), false)),
                watcher_tx: tokio::sync::broadcast::channel(64).0,
                board_hidden_ids: Box::new(Vec::new),
                board_hidden_hide: std::sync::Arc::new(|_| 0usize),
                board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
                unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
                session_close: std::sync::Arc::new(|_| Ok(())),
                sse_registry: Arc::new(SseRegistry::default()),
                max_devices_source: Box::new(move || max_devices),
                pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
                global_pin_limiter: std::sync::Mutex::new(
                    crate::remote::pin::PinRateLimiter::global(),
                ),
                pin_source: Box::new(move || pin_owned.clone()),
                now_source: std::sync::Arc::new(move || now.load(std::sync::atomic::Ordering::SeqCst)),
                via_hosts_source: via_source,
                rate_bucket_channels_source: rate_channels,
                home_source: Box::new(|| None),
                // C7：配对计数缝缺省空表（A3 用例不触配对打标）
                pairing_counter: Box::new(Vec::new),

                codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
                dsh_control: crate::services::dsh_control::disabled_arc(),
                dsh_auto_adapt_source: std::sync::Arc::new(
                    crate::services::dsh_control::production::dsh_auto_adapt_enabled,
                ),
                desktop_language: Default::default(),
                // 任务 8：OpenCode 原生交互中枢——测试禁用默认（惰性容器，零 IO；本组用例不触原生路由）
                opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                    crate::remote::pairing::DeviceStore::memory(),
                )),
                dsh_console_mount: None,
                dsh_console_upstream_source: None,
            }),
            t,
        )
    }

    /// A3 自由请求构造：来源地址 / Host 头 / UA / cookie / JSON body 全可指定。
    /// host 不给 = 请求**不带 Host 头**（axum oneshot 不会自动补——正好锁定"空 Host fail closed"）
    #[allow(clippy::too_many_arguments)]
    fn http_req(
        method: &str,
        uri: &str,
        addr: &str,
        host: Option<&str>,
        ua: Option<&str>,
        cookie: Option<&str>,
        body: Option<&str>,
    ) -> axum::http::Request<Body> {
        let mut b = axum::http::Request::builder().method(method).uri(uri);
        if body.is_some() {
            b = b.header("content-type", "application/json");
        }
        if let Some(h) = host {
            b = b.header("host", h);
        }
        if let Some(u) = ua {
            b = b.header("user-agent", u);
        }
        if let Some(c) = cookie {
            b = b.header("cookie", c);
        }
        // axum oneshot 不注入 ConnectInfo extension——请求侧自补（post_json 同一适配）
        b = b.extension(axum::extract::ConnectInfo(
            addr.parse::<std::net::SocketAddr>().unwrap(),
        ));
        b.body(match body {
            Some(s) => Body::from(s.to_string()),
            None => Body::empty(),
        })
        .unwrap()
    }

    /// POST /pair/pin 收敛助手（无 cookie——配对入口本就无凭据）
    fn pin_post(
        addr: &str,
        host: Option<&str>,
        ua: Option<&str>,
        body: &str,
    ) -> axum::http::Request<Body> {
        http_req(
            "POST",
            "/m/api/v1/pair/pin",
            addr,
            host,
            ua,
            None,
            Some(body),
        )
    }

    /// 带自定义来源头的 POST /pair/pin（§G5 分桶测试用）
    fn pin_post_with(
        addr: &str,
        host: Option<&str>,
        extra: Option<(&str, &str)>,
        body: &str,
    ) -> axum::http::Request<Body> {
        let mut b = http_req(
            "POST",
            "/m/api/v1/pair/pin",
            addr,
            host,
            None,
            None,
            Some(body),
        );
        if let Some((k, v)) = extra {
            b.headers_mut().insert(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                axum::http::HeaderValue::from_str(v).unwrap(),
            );
        }
        b
    }

    /// 零豁免矩阵（安全关键，本 Task 的变异锚点）：
    /// **回环来源 + 任意 Host + 无 cookie → 一律 403。**
    /// 变异自证：谁把「回环 + Host 不在隧道名单 → 免密」加回来，本测试必红。
    /// 覆盖：本地形态 Host / 隧道域名 Host / 伪造回环 Host / 空 Host / 用户自有域名 Host。
    #[tokio::test]
    async fn gate_never_exempts_loopback_regardless_of_host() {
        let (state, _t) = a3_state(
            Some("1234"),
            3,
            &["mam-test.trycloudflare.com"],
            &[],
            &[],
            false,
        );
        let app = router(state);

        for host in [
            Some("localhost:9420"),             // 本地形态
            Some("127.0.0.1:9420"),             // 伪造回环形态（历史漏洞入口）
            Some("mam-test.trycloudflare.com"), // 隧道域名
            Some("mam.example.com"),            // 用户自有域名（直连反代形态）
            Some("evil.example.com"),           // 完全外部域名
            None,                               // 空 Host
        ] {
            let r = app
                .clone()
                .oneshot(http_req(
                    "GET",
                    "/m/api/v1/sessions",
                    "127.0.0.1:40000",
                    host,
                    None,
                    None,
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(
                r.status(),
                403,
                "回环来源 + Host={host:?} + 无凭据必须 403（不变量 G1：请求头不得影响放行）"
            );
        }
    }

    /// 配对入口仍是唯一例外：`/pair/pin` 无凭据可达（否则无法换取凭据）。
    /// 与上一条配对使用，锁死「放行名单只有一个」这个边界。
    #[tokio::test]
    async fn gate_still_allows_pair_pin_only() {
        let (state, _t) = a3_state(Some("1234"), 3, &[], &[], &[], false);
        let app = router(state);

        // /pair/pin 无凭据可达（PIN 即凭据）——非 403 即可（本测试只断言不被门禁拦）
        let r = app
            .clone()
            .oneshot(pin_post(
                "127.0.0.1:40100",
                Some("localhost:9420"),
                None,
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_ne!(r.status(), 403, "/pair/pin 是换凭据入口，不得被门禁拦");

        // 其余端点无凭据一律 403
        let r = app
            .oneshot(http_req(
                "GET",
                "/m/api/v1/host",
                "127.0.0.1:40101",
                Some("localhost:9420"),
                None,
                None,
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "非配对端点无凭据必须 403");
    }

    /// 【2026-10-06 spike 探针 → 修复后的回归锚点】直连域名 + **同机反向代理**场景。
    ///
    /// 直连域名模式的接线是「兔维斯 绑端口供用户反向代理」（一期 spec §P7）。当用户的反代
    /// （nginx / Caddy）与 兔维斯 **同机**运行时，它是从**回环**把公网流量转发进来的，
    /// 而 `Host` 是用户自有域名——该域名**不在** quick/named 隧道名单里。
    /// 豁免判据第 ③ 步是**黑名单**（"不在名单"即算本地），于是这批公网流量会被
    /// **误判为本机**而免密放行。
    ///
    /// 本测试断言**修复后的正确行为**：回环来源 + 自有域名 Host + 无 cookie → 403。
    /// 修复前本测试为**红**（实测见 2026-10-06 spike 报告）。
    #[tokio::test]
    async fn gate_local_exempt_must_not_cover_same_host_reverse_proxy() {
        let (state, _t) = a3_state(
            Some("1234"),
            3,
            &["mam-test.trycloudflare.com"],
            &[],
            &[],
            false,
        );
        let app = router(state);

        // 三种用户域名形态：裸域名 / 带端口 / 与 tunnel.rs 夹具同形态的真实自有域名域名
        // 先收齐全部状态再断言——失败时一次拿到三种形态的完整事实（而非首个 panic 即止）
        let mut observed: Vec<(&str, u16)> = Vec::new();
        for host in [
            "mam.example.com",
            "mam.example.com:443",
            "mam-win.bondtoolbox.asia",
        ] {
            let r = app
                .clone()
                .oneshot(http_req(
                    "GET",
                    "/m/api/v1/sessions",
                    "127.0.0.1:41000",
                    Some(host),
                    None,
                    None,
                    None,
                ))
                .await
                .unwrap();
            observed.push((host, r.status().as_u16()));
        }
        assert!(
            observed.iter().all(|(_, s)| *s == 403),
            "同机反代（回环 + 自有域名 Host）不得免密，实测状态：{observed:?}"
        );
    }

    /// 快照不可信 → via 保守回落 lan（2026-10-06 §G2 重写：原「快照错误关豁免」
    /// 随豁免判定一并退役——其「无 cookie → 403」面由
    /// `gate_never_exempts_loopback_regardless_of_host` 锁定，「有效 cookie → 200」
    /// 由配对/会话各流测试覆盖）。名单哨兵 None 时配对照常成功（配对只认 PIN），
    /// 但 via 不得借用不可信名单打通道标签——即使 Host 是标准 quick 域名也标 lan
    /// （2026-09-18 实测误标根因的守护锚点）。
    /// 变异锚点：把 None 当空名单（fail-open 标注）或映射回本机 → 本测试必红
    #[tokio::test]
    async fn pair_via_falls_back_to_lan_when_tunnel_snapshot_degraded() {
        let (state, _t) = a3_state(
            Some("1234"),
            3,
            &["mam-test.trycloudflare.com"],
            &[],
            &[],
            true,
        );
        let app = router(state.clone());

        let r = app
            .clone()
            .oneshot(pin_post(
                "203.0.113.7:52000",
                Some("mam-test.trycloudflare.com"),
                Some("ua-degraded"),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "快照错误不阻断配对（配对只认 PIN）");
        let id = cookie_device_id(&r);
        let via: String = state.store.with(|c| {
            c.query_row("SELECT via FROM remote_devices WHERE id = ?1", [&id], |r| {
                r.get(0)
            })
            .unwrap()
        });
        assert_eq!(
            via, "lan",
            "名单不可信（None 哨兵）→ via 保守标 lan，绝不判隧道通道/本机"
        );
    }

    /// §C5 /channel 装饰端点（Task 10）：受门禁保护 + via 按 Host 推断 + limited
    /// 与实测速率如实下发。装饰纪律（不变量 §G1 推论③）锁面：本端点**只读不改**、
    /// 不触碰限速器/设备表——变异锚点是「有人拿 via 进安全判定」，本测试以
    /// 「配对流不受 /channel 调用影响」作行为侧守护（安全判定唯一依据仍是 cookie）。
    #[tokio::test]
    async fn channel_endpoint_gated_and_reports_via_limited_and_measured_rates() {
        let (state, _t) = a3_state(
            Some("1234"),
            3,
            &["mam-test.trycloudflare.com"],
            &["mam.example.com"],
            &["jarvismac-mini.example-tailnet.ts.net"],
            false,
        );
        let app = router(state.clone());

        // ① 无 cookie → 403（/channel 在 nest 内受 gate 结构性覆盖，与其他端点同款；
        //    装饰端点也不裸奔）
        let r = app
            .clone()
            .oneshot(http_req(
                "GET",
                "/m/api/v1/channel",
                "203.0.113.7:54000",
                Some("mam-test.trycloudflare.com"),
                None,
                None,
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "装饰端点同样受门禁保护（无凭据 403）");

        // ② 配对拿有效 cookie（经 quick 域名）
        let r = app
            .clone()
            .oneshot(pin_post(
                "203.0.113.7:54001",
                Some("mam-test.trycloudflare.com"),
                Some("ua-channel"),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let cookie = format!("mam_device={}", cookie_device_id(&r));

        // ③ Host=quick 域名 → via=quick + limited=true + 实测速率原样下发
        let r = app
            .clone()
            .oneshot(http_req(
                "GET",
                "/m/api/v1/channel",
                "203.0.113.7:54002",
                Some("mam-test.trycloudflare.com"),
                None,
                Some(&cookie),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(
            r.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store"),
            "通道可达性会变化，必须 no-store"
        );
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["via"], "quick", "Host==quick 域名 → via=quick");
        assert_eq!(v["limited"], true, "隧道通道 → limited=true");
        assert_eq!(
            v["est_mbps_down"], 1.8,
            "下行实测速率照抄（客户端实收口径，勿改服务端发出量口径）"
        );
        assert_eq!(v["est_mbps_up"], 0.8, "上行实测速率照抄（服务端实收口径）");

        // ④ Host=局域网地址 → via=lan + limited=false
        let r = app
            .clone()
            .oneshot(http_req(
                "GET",
                "/m/api/v1/channel",
                "192.168.1.9:54003",
                Some("192.168.1.9:9420"),
                None,
                Some(&cookie),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["via"], "lan", "非隧道 Host → via=lan");
        assert_eq!(v["limited"], false, "局域网直连不受限");

        // ⑤ Host=tailscale 机器域名 → via=tailscale（§C1 四值分类在装饰端点同款生效）
        let r = app
            .clone()
            .oneshot(http_req(
                "GET",
                "/m/api/v1/channel",
                "203.0.113.8:54004",
                Some("jarvismac-mini.example-tailnet.ts.net"),
                None,
                Some(&cookie),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["via"], "tailscale", "机器域名命中 → via=tailscale");
        assert_eq!(v["limited"], true);
    }

    /// §C5 /channel：名单哨兵 None（快照错误态）→ via 保守回落 lan（与 /pair/pin
    /// 同款口径，见 pair_via_falls_back_to_lan_when_tunnel_snapshot_degraded）——
    /// 即使 Host 是标准 quick 域名也不得借不可信名单打隧道标签
    #[tokio::test]
    async fn channel_via_falls_back_to_lan_when_tunnel_snapshot_degraded() {
        let (state, _t) = a3_state(
            Some("1234"),
            3,
            &["mam-test.trycloudflare.com"],
            &[],
            &[],
            true, // tunnel_error → via_hosts_source 恒 None
        );
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(pin_post(
                "203.0.113.7:54005",
                Some("mam-test.trycloudflare.com"),
                Some("ua-channel-degraded"),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let cookie = format!("mam_device={}", cookie_device_id(&r));
        let r = app
            .oneshot(http_req(
                "GET",
                "/m/api/v1/channel",
                "203.0.113.7:54006",
                Some("mam-test.trycloudflare.com"),
                None,
                Some(&cookie),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["via"], "lan",
            "名单不可信（None 哨兵）→ via 保守标 lan，不借不可信名单打隧道标签"
        );
        assert_eq!(v["limited"], false);
    }

    /// §C1 接线：Host 命中 tailscale 机器域名 → via=tailscale（Task 5 给 classify_via
    /// 加的第四分支——漏接时 Tailscale 通道的设备在花名册上会被误标 lan 且无来源徽标）。
    /// 配套断言（§G5 纪律）：伪造 CF-Connecting-IP 在 Tailscale Host 上**不得**被采信
    /// （Funnel 没有 Cloudflare 边缘替我们拒伪造头）——tailscale 不在限速声明表里，
    /// "未声明 ⇒ 不开桶"的行为断言见 `pair_pin_undeclared_channel_never_opens_a_bucket`；
    /// 本测试锁**落库来源**：真实对端地址，既不是伪造头也不是内部哨兵（评审 A-M3）
    #[tokio::test]
    async fn pair_via_tailscale_host_is_labeled_tailscale_and_cf_header_not_trusted() {
        let (state, _t) = a3_state(
            Some("1234"),
            3,
            &[],
            &[],
            &["jarvismac-mini.example-tailnet.ts.net"],
            false,
        );
        let app = router(state.clone());

        // via 装饰标注：机器域名 → tailscale
        let r = app
            .clone()
            .oneshot(pin_post(
                "203.0.113.9:53000",
                Some("jarvismac-mini.example-tailnet.ts.net"),
                Some("ua-ts"),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            200,
            "PIN 正确必须 200（via 是纯装饰，不影响配对）"
        );
        let id = cookie_device_id(&r);
        let via: String = state.store.with(|c| {
            c.query_row("SELECT via FROM remote_devices WHERE id = ?1", [&id], |r| {
                r.get(0)
            })
            .unwrap()
        });
        assert_eq!(
            via, "tailscale",
            "Host==机器域名 → via=tailscale（不得误标 lan）"
        );

        // 落库来源（§G5 + 评审 A-M3）：同 Host + 回环来源 + 伪造 CF-Connecting-IP →
        // 伪造头**不得**被采信（tailscale 无 CF 边缘背书，不在声明表里）。旧断言曾读
        // `origin_ip == GLOBAL_BUCKET`——那是把内部哨兵当来源落库的 bug（含 NUL、
        // 且不是来源地址）；正确行为 = 回落**真实 TCP 对端** 127.0.0.1
        let r = app
            .oneshot(pin_post_with(
                "127.0.0.1:53001",
                Some("jarvismac-mini.example-tailnet.ts.net"),
                Some(("cf-connecting-ip", "9.9.9.9")),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let origin_ip: String = state.store.with(|c| {
            c.query_row(
                "SELECT origin_ip FROM remote_devices WHERE id = ?1",
                [cookie_device_id(&r)],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(
            origin_ip, "127.0.0.1",
            "伪造的 CF 头不得成为落库来源——回落到真实 TCP 对端"
        );
        assert_ne!(
            origin_ip,
            crate::remote::pin::GLOBAL_BUCKET,
            "内部哨兵（含 NUL）不得外泄进 remote_devices.origin_ip（评审 A-M3）"
        );
        assert!(!origin_ip.contains('\u{0}'), "数据列绝不含 NUL");
    }

    /// 配对流（矩阵 4）：PIN 对 → 200 + Set-Cookie（携带 upsert 返回 id）+ 落行；
    /// via 按 Host 三分支装饰标注（quick 域名 → quick / named 域名 → named / 其余 →
    /// lan，**不再有 local 分支**——本机不是通道，2026-10-06 零豁免）；两台不同
    /// UA/IP 设备 → 各自一行；同 UA+IP 重绑 → 同行 id（cookie 刷新）——A1 upsert
    /// 语义在新端点上存活
    #[tokio::test]
    async fn pin_pair_flow_via_three_branches_two_devices_and_rejoin() {
        let (state, _t) = a3_state(
            Some("1234"),
            10,
            &["mam-test.trycloudflare.com"],
            &["mam.example.com"],
            &[],
            false,
        );
        let app = router_with_static(state.clone());

        // 设备 A：经 quick 隧道域名 → via=quick；cookie 五属性全断言（评审 Important 3 既有口径）
        let r = app
            .clone()
            .oneshot(pin_post(
                "203.0.113.7:51000",
                Some("mam-test.trycloudflare.com"),
                Some("ua-A"),
                r#"{"pin":"1234","name":"我的手机"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "PIN 正确必须 200");
        let cookie = r
            .headers()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let id_a = cookie
            .split("mam_device=")
            .nth(1)
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        assert!(
            id_a.len() == 32 && id_a.chars().all(|c| c.is_ascii_hexdigit()),
            "device id 应为 32 位 hex，实际 {id_a:?}"
        );
        assert_eq!(
            cookie,
            format!(
                "mam_device={id_a}; Path=/m; HttpOnly; SameSite=Lax; Max-Age={}",
                crate::remote::pairing::DEVICE_TTL_MS / 1000
            ),
            "cookie 必须同时具备 mam_device=hex / Path=/m / HttpOnly / SameSite=Lax / Max-Age=180d"
        );
        let row_a: (String, String, String, String) = state.store.with(|c| {
            c.query_row(
                "SELECT via, name, ua, origin_ip FROM remote_devices WHERE id = ?1",
                [&id_a],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap()
        });
        assert_eq!(row_a.0, "quick", "Host==quick 域名 → via=quick");
        assert_eq!(row_a.1, "我的手机", "自报名落库");
        assert_eq!(row_a.2, "ua-A", "真实 UA 落库");
        assert_eq!(row_a.3, "203.0.113.7", "ConnectInfo 来源 IP 落库");

        // 设备 B：局域网直连（非回环 + 本地 Host）→ via=lan；缺 name → 默认名
        let r = app
            .clone()
            .oneshot(pin_post(
                "10.0.0.8:51001",
                Some("192.168.1.9:9420"),
                Some("ua-B"),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let id_b = cookie_device_id(&r);
        let row_b: (String, String) = state.store.with(|c| {
            c.query_row(
                "SELECT via, name FROM remote_devices WHERE id = ?1",
                [&id_b],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        });
        assert_eq!(row_b.0, "lan", "非隧道 Host 的非回环来源 → via=lan");
        assert_eq!(row_b.1, "新设备", "缺省名回落默认名");

        // 设备 C：经 named 域名 → via=named
        let r = app
            .clone()
            .oneshot(pin_post(
                "198.51.100.3:51002",
                Some("mam.example.com:443"),
                Some("ua-C"),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let id_c = cookie_device_id(&r);
        let via_c: String = state.store.with(|c| {
            c.query_row(
                "SELECT via FROM remote_devices WHERE id = ?1",
                [&id_c],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(via_c, "named", "Host==named 域名（带端口归一）→ via=named");

        // 设备 D：本机回环 + 本地 Host → via=lan（2026-10-06 零豁免：本机不是通道，
        // 服务端不再产生 local 标注）
        let r = app
            .clone()
            .oneshot(pin_post(
                "127.0.0.1:51003",
                Some("localhost:9420"),
                Some("ua-D"),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let id_d = cookie_device_id(&r);
        let via_d: String = state.store.with(|c| {
            c.query_row(
                "SELECT via FROM remote_devices WHERE id = ?1",
                [&id_d],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(
            via_d, "lan",
            "回环 + 非隧道 Host → via=lan（不再有 local 分支）"
        );

        // 四台设备 = 四行（UA/IP 互异，指纹各不同）
        let rows: i64 = state.store.with(|c| {
            c.query_row("SELECT COUNT(*) FROM remote_devices", [], |r| r.get(0))
                .unwrap()
        });
        assert_eq!(rows, 4, "四台不同 UA/IP 设备必须四行");

        // 设备 A 同 UA + 同来源 IP 重绑 → upsert 命中同行 id（cookie 刷新指向旧行），不新增
        let r = app
            .oneshot(pin_post(
                "203.0.113.7:51000",
                Some("mam-test.trycloudflare.com"),
                Some("ua-A"),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(
            cookie_device_id(&r),
            id_a,
            "同指纹重绑 Set-Cookie 必须携带旧行 id"
        );
        let rows: i64 = state.store.with(|c| {
            c.query_row("SELECT COUNT(*) FROM remote_devices", [], |r| r.get(0))
                .unwrap()
        });
        assert_eq!(rows, 4, "重绑不新增行");
    }

    /// 限速矩阵（矩阵 5）：连错 4 次 → 401 且 remaining 递减（4,3,2,1）；第 5 次错 → 401
    /// （remaining 0）；第 6 次请求（即使 PIN 对）→ 429 + retryAfter=600；时钟推进过锁期
    /// （now_source 注入缝）→ 正确 PIN 配对成功
    #[tokio::test]
    async fn pin_rate_limit_locks_after_five_failures_then_expires() {
        let (state, t) = a3_state(Some("1234"), 3, &[], &[], &[], false);
        let app = router(state.clone());
        for want in [4, 3, 2, 1] {
            let r = app
                .clone()
                .oneshot(pin_post(
                    "10.9.9.9:6000",
                    Some("192.168.1.9:9420"),
                    Some("ua-x"),
                    r#"{"pin":"0000"}"#,
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 401, "第 {} 次错应 401", 5 - want);
            let body = axum::body::to_bytes(r.into_body(), 4096).await.unwrap();
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["error"], "invalid_pin");
            assert_eq!(v["remaining"], want, "remaining 应递减为 {want}");
        }
        // 第 5 次错 → 401（remaining 0——次数披露到此为止，此后一律 429）
        let r = app
            .clone()
            .oneshot(pin_post(
                "10.9.9.9:6000",
                Some("192.168.1.9:9420"),
                Some("ua-x"),
                r#"{"pin":"0000"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 401, "第 5 次错仍是 401 invalid_pin");
        let body = axum::body::to_bytes(r.into_body(), 4096).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["remaining"], 0, "第 5 次失败后剩余 0");

        // 第 6 次：即使 PIN 正确 → 429 + retryAfter（锁内正确 PIN 也拒）
        let r = app
            .clone()
            .oneshot(pin_post(
                "10.9.9.9:6000",
                Some("192.168.1.9:9420"),
                Some("ua-x"),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 429, "锁定期内正确 PIN 也必须 429");
        assert!(
            r.headers().get("set-cookie").is_none(),
            "429 不得下发任何凭证"
        );
        let body = axum::body::to_bytes(r.into_body(), 4096).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["retryAfter"], 600, "整锁 10 分钟 → retryAfter 600 秒");

        // 时钟推进过锁期（600_001ms）→ 正确 PIN 配对成功（配对产物落行可验证）
        t.fetch_add(600_001, std::sync::atomic::Ordering::SeqCst);
        let r = app
            .oneshot(pin_post(
                "10.9.9.9:6000",
                Some("192.168.1.9:9420"),
                Some("ua-x"),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "锁定到期后正确 PIN 可配对");
        let id = cookie_device_id(&r);
        let n: i64 = state.store.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM remote_devices WHERE id = ?1",
                [&id],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(n, 1, "成功配对应落一行设备记录");
    }

    /// §G5 端点级验收 1：回环 + 隧道域名 + 权威头存在 → 按权威头分桶，
    /// 不同 CF-Connecting-IP 互不影响（捣乱者只填自己的桶）。
    #[tokio::test]
    async fn pair_pin_buckets_by_cf_connecting_ip_when_tunneled() {
        let (state, _t) = a3_state(
            Some("1234"),
            3,
            &["mam-test.trycloudflare.com"],
            &[],
            &[],
            false,
        );
        let app = router(state);

        // 捣乱者（1.2.3.4）连错 5 次
        for _ in 0..5 {
            let r = app
                .clone()
                .oneshot(pin_post_with(
                    "127.0.0.1:40200",
                    Some("mam-test.trycloudflare.com"),
                    Some(("cf-connecting-ip", "1.2.3.4")),
                    r#"{"pin":"0000"}"#,
                ))
                .await
                .unwrap();
            assert_ne!(r.status(), 200, "错误 PIN 不得成功");
        }
        // 捣乱者被锁
        let r = app
            .clone()
            .oneshot(pin_post_with(
                "127.0.0.1:40201",
                Some("mam-test.trycloudflare.com"),
                Some(("cf-connecting-ip", "1.2.3.4")),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 429, "捣乱者自己的桶应已锁");
        // **本人不受影响**：换一个来源（5.6.7.8）用正确 PIN 仍可配对
        let r = app
            .oneshot(pin_post_with(
                "127.0.0.1:40202",
                Some("mam-test.trycloudflare.com"),
                Some(("cf-connecting-ip", "5.6.7.8")),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "他人的桶不得影响本人（§G5 核心断言）");
    }

    /// §G5 端点级验收 2：回环 + **非隧道 Host**（直连反代形态）→ 回落全局桶，
    /// 即不同 CF-Connecting-IP 也共用一个桶（fail-closed 的有意选择）。
    #[tokio::test]
    async fn pair_pin_falls_back_to_global_bucket_for_non_tunnel_host() {
        let (state, _t) = a3_state(
            Some("1234"),
            3,
            &["mam-test.trycloudflare.com"],
            &[],
            &[],
            false,
        );
        let app = router(state);

        for _ in 0..5 {
            let _ = app
                .clone()
                .oneshot(pin_post_with(
                    "127.0.0.1:40300",
                    Some("mam.example.com"),
                    Some(("cf-connecting-ip", "1.2.3.4")),
                    r#"{"pin":"0000"}"#,
                ))
                .await
                .unwrap();
        }
        // 换个来源、正确 PIN——仍被锁（因为落的是同一个全局桶）
        let r = app
            .oneshot(pin_post_with(
                "127.0.0.1:40301",
                Some("mam.example.com"),
                Some(("cf-connecting-ip", "5.6.7.8")),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 429, "非隧道 Host 回落全局桶（fail-closed）");
    }

    /// 评审 A-M4：把**全局桶**直接预置为 Locked，断言「隧道 Host + 权威头」（其分桶键
    /// 是 1.2.3.4，即**另一个分来源桶**）的请求也 429——这才真正隔离出全局桶。
    /// 原用例（上一条）全部请求来自 127.0.0.1，"按回环对端分桶"的实现同样会 429，
    /// 抓不住"回落成了按回环对端分桶"。
    #[tokio::test]
    async fn pair_pin_global_bucket_blocks_clean_source_buckets_too() {
        let (state, t) = a3_state(
            Some("1234"),
            3,
            &["mam-test.trycloudflare.com"],
            &[],
            &[],
            false,
        );
        let app = router(state.clone());
        let now = t.load(std::sync::atomic::Ordering::SeqCst);
        // 预置全局桶：恰满阈值即锁（走 state 的注入时钟，零 sleep）
        {
            let mut g = state.global_pin_limiter.lock().unwrap();
            for _ in 0..crate::remote::pin::GLOBAL_MAX_FAILURES {
                g.record_failure(crate::remote::pin::GLOBAL_BUCKET, now);
            }
        }
        // 隔离性前置：该 CF 来源自己的桶**没锁**——429 不可能是分来源桶给的
        assert_eq!(
            state.pin_limiter.lock().unwrap().check("1.2.3.4", now),
            crate::remote::pin::RateDecision::Allowed,
            "前置：1.2.3.4 的分来源桶干净"
        );
        let r = app
            .clone()
            .oneshot(pin_post_with(
                "127.0.0.1:40400",
                Some("mam-test.trycloudflare.com"),
                Some(("cf-connecting-ip", "1.2.3.4")),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            429,
            "全局桶锁定 → 已声明通道 + 干净来源桶 + 正确 PIN 也拒（429 只能来自全局桶）"
        );
        let body = axum::body::to_bytes(r.into_body(), 4096).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["retryAfter"], 600, "全局桶锁定期 = LOCK_MS（600 秒）");
        // 局域网来源（自己那一路桶，且是"合法新设备配对"的恢复路径）同样被挡——
        // 这正是评审 A-I1 要消除的伤害面
        let r = app
            .oneshot(pin_post(
                "192.168.1.50:40401",
                Some("192.168.1.9:9420"),
                Some("ua-lan"),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            429,
            "全局闸锁定时所有人（含局域网合法新设备）都被挡"
        );
    }

    /// 评审 A-I2 端点级：**未声明的通道**（tailscale Funnel）上伪造权威头不得开桶——
    /// 5 次失败只记进全局桶（阈值 50，远未触顶）；随后在**已声明**通道（quick）上用
    /// 同一个伪造头值 9.9.9.9 正确 PIN → 200。变异锚点：把 tailscale 并进声明表，
    /// 那 5 次失败就会锁掉 9.9.9.9 这个桶 → 末断言红（旧实现靠 api.rs 的特例注释排除
    /// ts，现在由"未声明 ⇒ 回落全局桶"结构性承担）。
    #[tokio::test]
    async fn pair_pin_undeclared_channel_never_opens_a_bucket() {
        let (state, _t) = a3_state(
            Some("1234"),
            3,
            &["mam-test.trycloudflare.com"],
            &[],
            &["jarvismac-mini.example-tailnet.ts.net"],
            false,
        );
        let app = router(state);
        for _ in 0..5 {
            let r = app
                .clone()
                .oneshot(pin_post_with(
                    "127.0.0.1:40500",
                    Some("jarvismac-mini.example-tailnet.ts.net"),
                    Some(("cf-connecting-ip", "9.9.9.9")),
                    r#"{"pin":"0000"}"#,
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 401, "未声明通道上的失败照常 401（记进全局桶）");
        }
        let r = app
            .oneshot(pin_post_with(
                "127.0.0.1:40501",
                Some("mam-test.trycloudflare.com"),
                Some(("cf-connecting-ip", "9.9.9.9")),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            200,
            "未声明通道不得为伪造头值开桶（否则 9.9.9.9 桶已被上面 5 次锁掉 → 这里必 429）"
        );
    }

    /// 评审 A-M3 端点级：落库来源（origin_ip）与限速分桶键**分离**——origin_ip 恒为
    /// 真实来源：① 可证隧道流量 → 权威头值（§G5 要求来源记录能区分公网来源）；
    /// ② 不可证（此处：回环 + 非隧道 Host）→ 真实 TCP 对端 127.0.0.1，**绝不是内部哨兵**
    /// （GLOBAL_BUCKET 含 NUL）。变异锚点：把分桶键当 origin_ip 传回
    /// （persist_and_cookie(&key)）→ ② 档必红。
    #[tokio::test]
    async fn pair_pin_records_real_origin_not_the_rate_key_sentinel() {
        let (state, _t) = a3_state(
            Some("1234"),
            10,
            &["mam-test.trycloudflare.com"],
            &[],
            &[],
            false,
        );
        let app = router(state.clone());
        let read_origin = |id: &str| -> String {
            state.store.with(|c| {
                c.query_row(
                    "SELECT origin_ip FROM remote_devices WHERE id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .unwrap()
            })
        };
        // ② 不可证：回环 + 非隧道 Host（直连域名 + 同机反代形态）→ 真实对端地址
        let r = app
            .clone()
            .oneshot(pin_post(
                "127.0.0.1:40700",
                Some("mam.example.com"),
                Some("ua-unprovable"),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let origin = read_origin(&cookie_device_id(&r));
        assert_eq!(
            origin, "127.0.0.1",
            "不可证来源 → 真实 TCP 对端（不是哨兵、不是伪造头）"
        );
        assert_ne!(
            origin,
            crate::remote::pin::GLOBAL_BUCKET,
            "内部哨兵不得落进 remote_devices.origin_ip"
        );
        assert!(!origin.contains('\u{0}'), "数据列绝不含 NUL");
        // ① 可证：回环 + 已声明通道 + 权威头 → 权威头值（来源记录区分度，§G5）
        let r = app
            .oneshot(pin_post_with(
                "127.0.0.1:40701",
                Some("mam-test.trycloudflare.com"),
                Some(("cf-connecting-ip", "198.51.100.44")),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(
            read_origin(&cookie_device_id(&r)),
            "198.51.100.44",
            "可证公网来源落库（花名册/审计来源可用）"
        );
    }

    /// 评审 B 追加项**变异锚点**（端点级）：设备指纹用**归一化来源**（原始 TCP 对端
    /// `addr.ip()`），展示列 `origin_ip` 仍存真实公网出口 IP（§G5 保留）。同一浏览器
    /// （同 UA + 同 TCP 对端）换网络重配（不同 CF-Connecting-IP）必须**覆盖原行、不新增**
    /// ——否则一部手机在家 WiFi/蜂窝/换地方各建一行，默认上限 3 直接占满，之后连笔记本
    /// 都配不上（正是本功能的目标场景：户外连接）。
    /// 变异自证：`persist_and_cookie` 的指纹输入换回 display_origin（传 origin）→
    /// 设备数变 2、id 不等，本测试必红。
    #[tokio::test]
    async fn pair_pin_fingerprint_uses_peer_so_re_network_reuses_the_row() {
        let (state, _t) = a3_state(
            Some("1234"),
            10,
            &["mam-test.trycloudflare.com"],
            &[],
            &[],
            false,
        );
        let app = router(state.clone());
        let count = || -> i64 {
            state.store.with(|c| {
                c.query_row("SELECT COUNT(*) FROM remote_devices", [], |r| r.get(0))
                    .unwrap()
            })
        };
        // 第一次：家 WiFi 出口 → CF 边缘 → 本机（TCP 对端恒 127.0.0.1）
        let r = app
            .clone()
            .oneshot(pin_post_with(
                "127.0.0.1:40710",
                Some("mam-test.trycloudflare.com"),
                Some(("cf-connecting-ip", "198.51.100.44")),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let id1 = cookie_device_id(&r);
        assert_eq!(count(), 1);
        // 第二次：同一浏览器换到蜂窝（出口 IP 变了，TCP 对端与 UA 未变）
        let r = app
            .clone()
            .oneshot(pin_post_with(
                "127.0.0.1:40711",
                Some("mam-test.trycloudflare.com"),
                Some(("cf-connecting-ip", "203.0.113.7")),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let id2 = cookie_device_id(&r);
        assert_eq!(
            id1, id2,
            "换网络重配必须命中同一行（指纹输入 = 原始 TCP 对端，不是出口 IP）"
        );
        assert_eq!(
            count(),
            1,
            "换网络重配不得新增设备行（名额不被一部手机占满）"
        );
        let origin: String = state.store.with(|c| {
            c.query_row(
                "SELECT origin_ip FROM remote_devices WHERE id = ?1",
                [&id1],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(
            origin, "203.0.113.7",
            "展示列仍更新为最新真实公网来源（§G5 要求保留）"
        );
    }

    /// 上限门（矩阵 6）：满员（max=1，已配一台）→ 第二台 PIN 对也拒——沿用既有直通
    /// 上限语义（403 + {"error":"cap_full"}）；门在 PIN 正确**之后**判定（先验 PIN 再谈
    /// 名额）；腾位后同 PIN 可配
    #[tokio::test]
    async fn pin_pair_rejected_when_device_cap_full() {
        let (state, _t) = a3_state(Some("1234"), 1, &[], &[], &[], false);
        let app = router(state.clone());
        // 第一台占满名额
        let r = app
            .clone()
            .oneshot(pin_post(
                "10.0.0.1:7000",
                Some("192.168.1.9:9420"),
                Some("ua-1"),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "前置：第一台配对成功");
        let id1 = cookie_device_id(&r);
        // 第二台：PIN 正确但满员 → 403 cap_full
        let r = app
            .clone()
            .oneshot(pin_post(
                "10.0.0.2:7001",
                Some("192.168.1.9:9420"),
                Some("ua-2"),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 403);
        let body = axum::body::to_bytes(r.into_body(), 4096).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["error"], "cap_full", "上限语义沿用仓库既有 cap_full 契约");
        // 腾位后同 PIN 可配
        state
            .store
            .with(|c| crate::remote::pairing::revoke_device(c, &id1).unwrap());
        let r = app
            .oneshot(pin_post(
                "10.0.0.2:7001",
                Some("192.168.1.9:9420"),
                Some("ua-2"),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "腾位后同 PIN 应可配对");
    }

    /// pin_not_set（矩阵 7）：KV 空 → 401 {"error":"pin_not_set"}，**不计失败**——
    /// 连发 5 次错误 PIN 也不进入锁定（无密可对；A5 开通道时自动生成，本任务只留语义）。
    /// pin 源用可变槽位：切到 Some 后正确 PIN 立即可配，证明 5 次未计失败
    #[tokio::test]
    async fn pin_not_set_is_unauthorized_and_records_no_failure() {
        let pin_slot: Arc<std::sync::Mutex<Option<String>>> = Arc::new(std::sync::Mutex::new(None));
        let slot = pin_slot.clone();
        let (state, _t) = {
            let t = Arc::new(std::sync::atomic::AtomicI64::new(1_000_000));
            let now = t.clone();
            (
                Arc::new(RemoteState {
                    ui_config_source: Box::new(|| None),
                    subagent_source: std::collections::HashMap::new(),
                    subagent_message_source: std::collections::HashMap::new(),
                    capability_table: crate::inject::capability::new_table(),
                    session_source: Box::new(|| crate::session::SessionsResponse {
                        sessions: vec![],
                        total_count: 0,
                        waiting_count: 0,
                    }),
                    fresh_session_source: Box::new(|| crate::session::SessionsResponse {
                        sessions: vec![],
                        total_count: 0,
                        waiting_count: 0,
                    }),
                    store: crate::remote::pairing::DeviceStore::memory(),
                    // M7 Task 5：注入器缝——端点测试不触 flush 路径，用生产占位（Windows 为 Err 桩）
                    injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
                    // R5 一键 resume spawn 缝（Task 11）：本组测试不触 session-open，注 no-op 桩
                    resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| {
                        Ok(())
                    }),
                    // C6：create 缝束缺省 stub（仅 session-create 用例就地覆盖）
                    create_hub: create_hub_stub(),
                    archive_source: Box::new(Vec::new),
                    archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
                    // A1 写入确认缝（M9R Task 5）：测试恒命中（首轮即中，零延迟零等待）
                    confirm_probe: std::sync::Arc::new(|_, _, _| true),
                    // 丁T3：本组测试的对话框在场探针缺省「无法判定」（None）——控制类注入
                    // 照常投递；「在场即拒」的用例就地建 state 覆盖为假体（见 mode_switch_* 用例）
                    dialog_probe: std::sync::Arc::new(|_, _| None),
                    screen_probe: std::sync::Arc::new(|_, _| None),
                    host_source: Box::new(|| serde_json::Value::Null),
                    message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
                    path_source: Box::new(|_, _, _| (Vec::new(), false)),
                    watcher_tx: tokio::sync::broadcast::channel(64).0,
                    board_hidden_ids: Box::new(Vec::new),
                    board_hidden_hide: std::sync::Arc::new(|_| 0usize),
                    board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
                    unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
                    session_close: std::sync::Arc::new(|_| Ok(())),
                    sse_registry: Arc::new(SseRegistry::default()),
                    max_devices_source: Box::new(|| 3),
                    pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
                    global_pin_limiter: std::sync::Mutex::new(
                        crate::remote::pin::PinRateLimiter::global(),
                    ),
                    pin_source: Box::new(move || slot.lock().unwrap().clone()),
                    now_source: std::sync::Arc::new(move || now.load(std::sync::atomic::Ordering::SeqCst)),
                    via_hosts_source: Box::new(|| None),
                    rate_bucket_channels_source: Box::new(Vec::new),
                    home_source: Box::new(|| None),
                    // C7：配对计数缝缺省空表（限速用例不触配对打标）
                    pairing_counter: Box::new(Vec::new),

                    codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
                    dsh_control: crate::services::dsh_control::disabled_arc(),
                    dsh_auto_adapt_source: std::sync::Arc::new(
                        crate::services::dsh_control::production::dsh_auto_adapt_enabled,
                    ),
                    desktop_language: Default::default(),
                    // 任务 8：OpenCode 原生交互中枢——测试禁用默认（惰性容器，零 IO；本组用例不触原生路由）
                    opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                        crate::remote::pairing::DeviceStore::memory(),
                    )),
                    dsh_console_mount: None,
                    dsh_console_upstream_source: None,
                }),
                t,
            )
        };
        let app = router(state);
        for _ in 0..5 {
            let r = app
                .clone()
                .oneshot(pin_post(
                    "10.8.8.8:6100",
                    Some("192.168.1.9:9420"),
                    Some("ua-y"),
                    r#"{"pin":"0000"}"#,
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 401);
            let body = axum::body::to_bytes(r.into_body(), 4096).await.unwrap();
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["error"], "pin_not_set", "未设置 PIN 必须 pin_not_set");
        }
        // 切 PIN 源后正确 PIN 立即可配——若 pin_not_set 被计失败，5 次早已锁定 429
        *pin_slot.lock().unwrap() = Some("1234".to_string());
        let r = app
            .oneshot(pin_post(
                "10.8.8.8:6100",
                Some("192.168.1.9:9420"),
                Some("ua-y"),
                r#"{"pin":"1234"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "pin_not_set 不计失败——5 次后不得锁定");
    }

    /// 名单收口（矩阵 8）：旧 /pair 直通端点与审批三端点全部死亡——POST 一律 403
    /// （旧路由删除后落内层 fallback；gate 放行名单不再含 /pair*）；/pair/pin/extra
    /// 多余段同样 403（名单精确相等，不是 /pair 前缀）
    #[tokio::test]
    async fn legacy_pair_endpoints_are_closed() {
        let (state, _t) = a3_state(Some("1234"), 3, &[], &[], &[], false);
        let app = router(state);
        for (uri, body) in [
            ("/m/api/v1/pair", r#"{"pin":"1234"}"#),
            ("/m/api/v1/pair/request", r#"{"name":"x"}"#),
            ("/m/api/v1/pair/poll", r#"{"requestId":"r"}"#),
            (
                "/m/api/v1/pair/confirm",
                r#"{"requestId":"r","code":"1234"}"#,
            ),
            ("/m/api/v1/pair/pin/extra", r#"{"pin":"1234"}"#),
        ] {
            let r = app
                .clone()
                .oneshot(http_req(
                    "POST",
                    uri,
                    "10.0.0.9:8000",
                    Some("192.168.1.9:9420"),
                    Some("ua"),
                    None,
                    Some(body),
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 403, "{uri} 必须死亡（旧端点下线 + 名单收口）");
        }
    }

    // ==== M7 Task 6：session-send / send-info / queue 端点（PIN 门禁内 + 注入器缝）====
    // 零污染：DB 依赖全部经 RemoteState.store = DeviceStore::memory()（Task 6 缝演进：
    // flush_one / 队列 DAO / 审计全走 st.store——生产 Global 语义不变，测试内存库）；
    // 会话快照走注入源；注入器用 FakeInjector。不触真实 ~/.tuvis。

    /// 注入器假体（记录 locate_and_inject 调用）；fail=Some 时恒 Err（直发失败回执用）。
    /// Task 11：补 key_calls 记录 locate_and_send_key 调用（审批按键注入路径）。
    /// F2：补 key_spec_calls 记录 locate_and_send_key_spec 收到的族规格（trait 默认实现
    /// 只透传不记录——覆写以断言「审批路径族传递」；键位经委托旧方法照旧入 key_calls，
    /// 既有键位断言不受影响，fail 语义同源）
    /// 注入器桩（记录派发，不真注入）。
    ///
    /// **零投递断言的盲区（复评 M3，如实申报，本轮不改）**：本桩覆写了
    /// [`crate::inject::engine::Injector`] 的 `locate_and_inject` /
    /// `locate_and_send_key` / `locate_and_send_key_spec` 三条（有记录），但**未覆写**
    /// 默认方法 `locate_and_inject_draft_spec`（草稿注入）与
    /// `locate_and_send_backspaces_spec`（批量退格）——`inject/engine.rs` 的默认实现
    /// 恒返回 `Err` 且**不记录**。故凡「零投递」断言（含止血门用例）覆盖的只有前三条；
    /// 若将来有路径经这两条默认方法被误触达，用例拿到的是 Err 而非「记录非空」，
    /// **不会被判红**（属断言面缺口，不是行为已正确）。收口办法：在桩里补这两个方法
    /// 并把调用推进同一份记录表（本轮不动：会改变既有用例的 Err 语义面，属独立改动）。
    struct FakeInjector {
        calls: std::sync::Mutex<Vec<(u32, String)>>,
        key_calls: std::sync::Mutex<Vec<(u32, String)>>,
        key_spec_calls: std::sync::Mutex<Vec<(u32, String, crate::inject::families::TuiFamily)>>,
        fail: Option<&'static str>,
    }

    impl FakeInjector {
        fn ok() -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                calls: std::sync::Mutex::new(Vec::new()),
                key_calls: std::sync::Mutex::new(Vec::new()),
                key_spec_calls: std::sync::Mutex::new(Vec::new()),
                fail: None,
            })
        }
        fn failing(reason: &'static str) -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                calls: std::sync::Mutex::new(Vec::new()),
                key_calls: std::sync::Mutex::new(Vec::new()),
                key_spec_calls: std::sync::Mutex::new(Vec::new()),
                fail: Some(reason),
            })
        }
        fn recorded(&self) -> Vec<(u32, String)> {
            self.calls.lock().unwrap().clone()
        }
        fn recorded_keys(&self) -> Vec<(u32, String)> {
            self.key_calls.lock().unwrap().clone()
        }
        fn recorded_key_specs(&self) -> Vec<(u32, String, crate::inject::families::TuiFamily)> {
            self.key_spec_calls.lock().unwrap().clone()
        }
    }

    impl crate::inject::engine::Injector for FakeInjector {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn locate_and_inject(&self, pid: u32, text: &str) -> Result<(), String> {
            self.calls.lock().unwrap().push((pid, text.to_string()));
            match self.fail {
                Some(e) => Err(e.to_string()),
                None => Ok(()),
            }
        }
        fn locate_and_send_key_inner(&self, pid: u32, key: &str) -> Result<(), String> {
            self.key_calls.lock().unwrap().push((pid, key.to_string()));
            match self.fail {
                Some(e) => Err(e.to_string()),
                None => Ok(()),
            }
        }
        fn locate_and_send_key_spec(
            &self,
            pid: u32,
            key: &str,
            spec: &crate::inject::families::FamilySpec,
        ) -> Result<(), String> {
            self.key_spec_calls
                .lock()
                .unwrap()
                .push((pid, key.to_string(), spec.family));
            self.locate_and_send_key(pid, key)
        }
    }

    /// 会话夹具（字段形状对齐 file_endpoints_* 既有构造）
    fn inj_sess(
        id: &str,
        agent_type: crate::session::AgentType,
        pid: u32,
        status: crate::session::SessionStatus,
    ) -> crate::session::Session {
        crate::session::Session {
            id: id.into(),
            agent_type,
            project_name: "proj".into(),
            project_path: "/tmp/proj".into(),
            title: None,
            git_branch: None,
            github_url: None,
            status,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: "2026-09-18T00:00:00Z".into(),
            pid,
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

    /// Task 6 专用 state：夹具与 `inject_state_with_probe`（Windows-only）同一套，确认缝缺省
    /// 恒命中（首轮即中，零延迟零等待）+ 指定注入器
    fn inject_state(
        injector: std::sync::Arc<dyn crate::inject::engine::Injector>,
    ) -> Arc<RemoteState> {
        inject_state_full(
            injector,
            std::sync::Arc::new(|_, _, _| true),
            std::sync::Arc::new(|_, _| None),
        )
    }

    /// 对话框在场探针可注入的 state（丁T3 模式切换守卫用例）：其余缝缺省（确认恒
    /// 命中、无对话框）。
    fn inject_state_with_dialog(
        injector: std::sync::Arc<dyn crate::inject::engine::Injector>,
        dialog_probe: std::sync::Arc<crate::remote::server::DialogProbeFn>,
    ) -> Arc<RemoteState> {
        inject_state_full(injector, std::sync::Arc::new(|_, _, _| true), dialog_probe)
    }

    /// inject_state 变体：confirm_probe 可注入（D7/T3 直发未确认端点测试用——
    /// probe 恒 false + Windows 屏读假 pid 无滞留草稿 → Submitted 中性回执）。
    ///
    /// Task 6 专用夹具会话（sess_a Waiting / sess_b Processing / sess_c workbuddy
    /// 黑盒 / sess_d zcode headless / sess_e Waiting 供失败回执测试与直发测试错开会话 /
    /// sess_f Processing 备用 / sess_i Waiting 独占——busy 直发测试专用 / sess_t3
    /// Waiting 独占——D7/T3 直发未确认端点测试专用）+ 指定注入器；其余缝与
    /// test_state 同口径（内存库，零接触真实 ~/.tuvis）。
    /// **守卫 id 立规（复检裁决，全测试集适用）**：①守卫持到测尾（或长窗口占用）的
    /// 测试必须占**全测试集唯一** id；②两个夹具不得共享同一 id 字符串——INFLIGHT
    /// 按裸 id 字符串全局占用，跨夹具撞 id 即跨夹具串键（sess_h 曾被本夹具 busy
    /// 测试与 approve_state 的 approve_sends_key 双方使用，实测 2/30 假红；本夹具侧
    /// 已改名 sess_i 让 sess_h 归 approve 族独占；sess_t3 同规——T3 端点测试 ~5s
    /// 轮询窗内守卫全程占用，撞 id 会把对方挤成 queued 假红）
    ///
    /// **平台门控（2026-10-07 存量债清理）**：本夹具的**唯一**消费方是
    /// `#[cfg(windows)]` 的 `send_reports_submitted_when_stamp_missed_no_stuck_draft`
    /// ——它依赖 Windows 屏读（假 pid 无滞留草稿 → submitted 中性回执）这条
    /// 非 Windows 平台不存在的能力。非 Windows 上没有消费方 ⇒ 会被
    /// `cargo clippy --all-targets -- -D warnings` 判 dead_code（实测 macOS 红 1 条）。
    /// 因此把门控**加在夹具本身**（而不是无理由 `#[allow(dead_code)]`）：
    /// 与消费方同 cfg，Windows 上门控开启、夹具照旧被使用，其余平台则不编译。
    #[cfg(windows)]
    fn inject_state_with_probe(
        injector: std::sync::Arc<dyn crate::inject::engine::Injector>,
        confirm_probe: std::sync::Arc<crate::remote::server::ConfirmProbeFn>,
    ) -> Arc<RemoteState> {
        inject_state_full(injector, confirm_probe, std::sync::Arc::new(|_, _| None))
    }

    /// 全参数建造器（丁T3 起三缝可分）：确认探针 + 对话框在场探针。
    fn inject_state_full(
        injector: std::sync::Arc<dyn crate::inject::engine::Injector>,
        confirm_probe: std::sync::Arc<crate::remote::server::ConfirmProbeFn>,
        dialog_probe: std::sync::Arc<crate::remote::server::DialogProbeFn>,
    ) -> Arc<RemoteState> {
        let sessions = vec![
            inj_sess(
                "sess_a",
                crate::session::AgentType::Claude,
                11,
                crate::session::SessionStatus::Waiting,
            ),
            inj_sess(
                "sess_b",
                crate::session::AgentType::Claude,
                12,
                crate::session::SessionStatus::Processing,
            ),
            inj_sess(
                "sess_c",
                crate::session::AgentType::WorkBuddy,
                13,
                crate::session::SessionStatus::Idle,
            ),
            inj_sess(
                "sess_d",
                crate::session::AgentType::ZCode,
                14,
                crate::session::SessionStatus::Waiting,
            ),
            inj_sess(
                "sess_e",
                crate::session::AgentType::Claude,
                15,
                crate::session::SessionStatus::Waiting,
            ),
            inj_sess(
                "sess_f",
                crate::session::AgentType::Claude,
                16,
                crate::session::SessionStatus::Processing,
            ),
            inj_sess(
                "sess_i",
                crate::session::AgentType::Claude,
                19,
                crate::session::SessionStatus::Waiting,
            ),
            {
                // D7/T3 直发未确认端点测试独占（守卫 id 立规，见本函数 doc）
                inj_sess(
                    "sess_t3",
                    crate::session::AgentType::Claude,
                    25,
                    crate::session::SessionStatus::Waiting,
                )
            },
            {
                // 签名开关测试独占（守卫 id 立规，2026-10-05）：send_composes_signature_
                // when_setting_on 专用 Waiting 会话（pid 26）
                inj_sess(
                    "sess_sig",
                    crate::session::AgentType::Claude,
                    26,
                    crate::session::SessionStatus::Waiting,
                )
            },
        ];
        Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new({
                let sessions = sessions.clone();
                move || crate::session::SessionsResponse {
                    sessions: sessions.clone(),
                    total_count: sessions.len(),
                    waiting_count: 0,
                }
            }),
            fresh_session_source: Box::new(move || crate::session::SessionsResponse {
                sessions: sessions.clone(),
                total_count: sessions.len(),
                waiting_count: 0,
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector,
            // R5 一键 resume spawn 缝（Task 11）：本夹具不触 session-open，注 no-op 桩
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            // C6：create 缝束缺省 stub（任务簿+发现/pid/工具探测/步距缝），仅
            // session-create 用例就地覆盖
            create_hub: create_hub_stub(),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            // A1 写入确认缝（M9R Task 5）：参数化（inject_state 缺省恒命中）
            confirm_probe,
            // 丁T3：对话框在场探针（同参数化）——缺省 None = 无法判定 ⇒ 控制类注入
            // 照常投递；「在场即拒」用例经 inject_state_with_dialog 注入假体
            dialog_probe,
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| serde_json::Value::Null),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: std::sync::Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            desktop_language: Default::default(),
            // 任务 8：OpenCode 原生交互中枢——测试禁用默认（惰性容器，零 IO；本组用例不触原生路由）
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
        })
    }

    /// 预置带花名的有效设备（丁T3 裁2 起 `[mobile <名>]` 是**尾**签名；审计设备名
    /// 列同源）
    fn persist_named_device(state: &Arc<RemoteState>, id: &str, name: &str) {
        let now = chrono::Utc::now().timestamp_millis();
        state.store.with(|c| {
            crate::remote::pairing::persist_device(
                c,
                &crate::remote::pairing::NewDevice {
                    id: id.into(),
                    name: name.into(),
                    ua: format!("ua-{id}"),
                    origin_ip: format!("ip-{id}"),
                    via: String::new(),
                    paired_at: now,
                },
            )
            .unwrap();
        });
    }

    // ==== M8 Task 11：session-approve-options / session-approve 端点 ====
    // 零污染：设备表/队列/审计/KV 全走 RemoteState.store = DeviceStore::memory()；
    // 会话快照与注入器走注入缝；approve 映射 KV 经 store 缝读取（生产 Global=全局库
    // 同语义、测试 memory 自建库，缺省键回默认表），定制映射由各测试在内存库 seed。
    // 不触真实 ~/.tuvis。

    /// Task 11 专用 state：会话夹具与 inject_state 同一套（sess_a Waiting / **sess_t5m**
    /// Processing——原 id 叫 sess_b，但它与 `inject_state` 的 sess_b **撞了裸 id**
    /// 且本族的 `approve_endpoints_honor_wait_mark` 会真投递：INFLIGHT 按裸 id 全局
    /// 占用 → 并行跑时两条测试互抢守卫，`queue_jump_and_retract` 因此偶发假红
    /// （丁T5 的变异验证轮复现：单跑恒绿、并行 3/3 红）。按「守卫 id 立规」② 改名
    /// 独占。 / sess_d zcode Waiting 无映射 / sess_e-f 备用），但 sess_a 可携带
    /// last_message 供 detect 命中（inj_sess 夹具的 last_message 恒 None——approve_state
    /// 局部变体按需补设）；另加 sess_g（Waiting，独占 id）：in-flight 守卫按 session_id
    /// 全局占用，审批 POST 测试错开 id 防并行挤占（Task 6 夹具同规）。sess_h（Waiting，
    /// 独占 id，与 sess_a 同携命中 last_message）：approve_sends_key 独占——复检终修后
    /// sess_h 全测试集唯一归本族（inject_state 侧已改名 sess_i）。sess_j（Waiting，
    /// 独占 id）：audit_action_vocab 独占（Task 7 P3c 审计动作词表）。sess_p（Waiting
    /// claude，独占 id）：approve 忙让位回归独占（F1，守卫持到测尾）。sess_q（Waiting
    /// codex，独占 id）：审批族规格传递断言独占（F2）——p/q 为全测试集未占用字母
    /// （sess_m-sess_o 已归 open_state 族）。其余缝与
    /// inject_state 同口径（内存库，零接触真实 ~/.tuvis）。
    /// **守卫 id 立规（复检裁决，全测试集适用）**：①守卫持到测尾的测试必须占**全测试集
    /// 唯一** id；②两个夹具不得共享同一 id 字符串——INFLIGHT 按裸 id 字符串全局占用，
    /// 跨夹具撞 id 即跨夹具串键（详见 inject_state doc）
    fn approve_state(
        injector: std::sync::Arc<dyn crate::inject::engine::Injector>,
        sess_a_last: Option<&str>,
    ) -> Arc<RemoteState> {
        approve_state_with_dialog(
            injector,
            sess_a_last,
            std::sync::Arc::new(|_, _| None),
            None,
        )
    }

    /// 丁T3 F4-2：approve_state + 可注入对话框探针（审批侧 `read_dialog_options` 经
    /// 该缝取屏读结论——补上 T5 的 dialog 分支在门禁内的自动化证据：真实屏读需要
    /// conhost，CI 恒 None 时那两条断言只在有窗口的机器上才走得到）。
    #[allow(clippy::too_many_arguments)]
    fn approve_state_with_dialog(
        injector: std::sync::Arc<dyn crate::inject::engine::Injector>,
        sess_a_last: Option<&str>,
        dialog_probe: std::sync::Arc<crate::remote::server::DialogProbeFn>,
        // 2026-10-04 审批卡不出修复：可选的消息尾页桩——Some(page) 时 message_source
        // 返回它（驱动 claude 计划预期态/plan 聚合判据）；None 保持既有 Err 桩
        // （既有用例零感知）
        tail_page: Option<Vec<crate::remote::content::SessionMessage>>,
    ) -> Arc<RemoteState> {
        let sessions = vec![
            {
                let mut s = inj_sess(
                    "sess_a",
                    crate::session::AgentType::Claude,
                    11,
                    crate::session::SessionStatus::Waiting,
                );
                s.last_message = sess_a_last.map(str::to_string);
                s
            },
            inj_sess(
                "sess_t5m",
                crate::session::AgentType::Claude,
                12,
                crate::session::SessionStatus::Processing,
            ),
            inj_sess(
                "sess_c",
                crate::session::AgentType::WorkBuddy,
                13,
                crate::session::SessionStatus::Idle,
            ),
            inj_sess(
                "sess_d",
                crate::session::AgentType::ZCode,
                14,
                crate::session::SessionStatus::Waiting,
            ),
            inj_sess(
                "sess_e",
                crate::session::AgentType::Claude,
                15,
                crate::session::SessionStatus::Waiting,
            ),
            inj_sess(
                "sess_f",
                crate::session::AgentType::Claude,
                16,
                crate::session::SessionStatus::Processing,
            ),
            inj_sess(
                "sess_g",
                crate::session::AgentType::Claude,
                17,
                crate::session::SessionStatus::Waiting,
            ),
            {
                // Important 3：approve_sends_key 独占会话——last_message 与 sess_a 同源
                // 命中串（detect 依赖），pid 独立（18）供按键注入断言
                let mut s = inj_sess(
                    "sess_h",
                    crate::session::AgentType::Claude,
                    18,
                    crate::session::SessionStatus::Waiting,
                );
                s.last_message = sess_a_last.map(str::to_string);
                s
            },
            // Task 7 audit_action_vocab 独占会话（Waiting claude；全测试集唯一 id——
            // 守卫 id 立规；POST 不走 detect，无需 last_message）
            inj_sess(
                "sess_j",
                crate::session::AgentType::Claude,
                20,
                crate::session::SessionStatus::Waiting,
            ),
            {
                // M9R Task 10 probe_pending_strict_policy 独占会话（Waiting codex，
                // last_message 恒为 codex 补丁审批框标题原文——证明 detect 命中下严格档
                // 仍压为不可批）；全测试集唯一 id（守卫 id 立规）
                let mut s = inj_sess(
                    "sess_k",
                    crate::session::AgentType::Codex,
                    21,
                    crate::session::SessionStatus::Waiting,
                );
                s.last_message = Some("Would you like to make the following edits?".to_string());
                s
            },
            {
                // M9R 质量评审补锁 probe_pending_hint_even_on_detect_miss 独占会话
                // （Waiting codex，last_message 与任何 marker 无关——证明 detect 未命中
                // 下严格档 hint 仍下发，短路序定格）；全测试集唯一 id（守卫 id 立规）
                let mut s = inj_sess(
                    "sess_l",
                    crate::session::AgentType::Codex,
                    22,
                    crate::session::SessionStatus::Waiting,
                );
                s.last_message = Some("无关文本".to_string());
                s
            },
            {
                // F1 approve 忙让位测试独占会话（Waiting claude，全测试集唯一 id——守卫
                // id 立规：本测守卫持到测尾；sess_p 为全测试集未占用字母，open_state
                // 夹具的 sess_m/sess_n 已被 session-open 族占用，避开）；last_message
                // 与 sess_a 同源（POST 审批不消费 detect，保持夹具一致性而已）
                let mut s = inj_sess(
                    "sess_p",
                    crate::session::AgentType::Claude,
                    23,
                    crate::session::SessionStatus::Waiting,
                );
                s.last_message = sess_a_last.map(str::to_string);
                s
            },
            // F2 审批族规格测试独占会话（Waiting codex，全测试集唯一 id，避让 open_state
            // 既有 sess_m-sess_o）：POST 审批只查 Waiting+映射+选项（不消费 detect），
            // last_message 留 None 即可——缺省 KV 回默认表，codex 映射（verified 0.154.0）
            // 非严格档，approve="y" 可出键
            inj_sess(
                "sess_q",
                crate::session::AgentType::Codex,
                24,
                crate::session::SessionStatus::Waiting,
            ),
        ];
        Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new({
                let sessions = sessions.clone();
                move || crate::session::SessionsResponse {
                    sessions: sessions.clone(),
                    total_count: sessions.len(),
                    waiting_count: 0,
                }
            }),
            fresh_session_source: Box::new(move || crate::session::SessionsResponse {
                sessions: sessions.clone(),
                total_count: sessions.len(),
                waiting_count: 0,
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector,
            // R5 一键 resume spawn 缝（Task 11）：本夹具不触 session-open，注 no-op 桩
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            // C6：create 缝束缺省 stub（任务簿+发现/pid/工具探测/步距缝），仅
            // session-create 用例就地覆盖
            create_hub: create_hub_stub(),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            // A1 写入确认缝（M9R Task 5）：测试恒命中（首轮即中，零延迟零等待）
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            // 丁T3 F4-2：对话框探针参数化（缺省「无法判定」；dialog 分支用例经
            // approve_state_with_dialog 注入**真机屏幕原文**假体）
            dialog_probe,
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| serde_json::Value::Null),
            message_source: Box::new(move |_, _, _| match &tail_page {
                Some(p) => Ok(crate::remote::content::MessagesPage {
                    messages: p.clone(),
                    truncated: false,
                    cwd: None,
                    older_before: None,
                    codex_saved_source: None,
                    dsh_model_summary: None,
                }),
                None => Err("测试桩：未注入内容源".to_string()),
            }),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: std::sync::Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            desktop_language: Default::default(),
            // 任务 8：OpenCode 原生交互中枢——测试禁用默认（惰性容器，零 IO；本组用例不触原生路由）
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
        })
    }

    /// **签名开关开**（2026-10-05 用户裁决的另一半）：settings KV
    /// `remote_message_signature=on` → compose 产物带尾部 `[mobile 测试设备]` 签名。
    /// 经 store.with 走本测自己的内存库（零污染；开关读取单点的接线验证）。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn send_composes_signature_when_setting_on() {
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        state.store.with(|conn| {
            crate::database::dao::settings::set_setting_conn(conn, "remote_message_signature", "on")
        });
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_sig","text":"带签名的一句话"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert!(
            fake.recorded()
                .iter()
                .any(|(_, t)| t.ends_with(" [mobile 测试设备]")),
            "开关开 → 注入文本带尾部设备签名：{:?}",
            fake.recorded()
        );
    }

    /// 直发可输入态（Waiting）：200 delivered + 注入器收到 compose 产物（裁决 6 归一）
    /// + 审计 action=send result=ok channel=fake + 队列无 pending 残留
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn send_delivers_when_input_ready() {
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_a","text":"你好\n继续"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(
            r.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store"),
            "发送回执是门禁下私有数据，禁止中间层缓存"
        );
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"delivered\""),
            "可输入态直发应 delivered：{body}"
        );
        // 注入器收到 (pid=11, "你好\n继续")——真实换行归一为字面 \n（裁决 6）。
        // 签名默认关（2026-10-05 用户裁决，KV 未设 = off）→ 裸正文；开关开的形态
        // 由 send_composes_signature_when_setting_on 专测覆盖
        assert_eq!(
            fake.recorded(),
            vec![(11u32, "你好\\n继续".to_string())],
            "直发必须携带归一正文（签名默认关=裸注入）"
        );
        // 审计：最新一条 action=send result=ok channel=fake
        //（flush_one 落账并行写的 action=flush 审计紧随其后——Task 6 最小演进：直发终态
        // 由端点另行落 send 审计，flush 落账审计保持 Task 5 原样）
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].action, "send");
        assert_eq!(audits[0].result, "ok");
        assert_eq!(audits[0].channel, "fake");
        assert_eq!(audits[0].session_id, "sess_a");
        assert_eq!(audits[0].device_name, "测试设备");
        // 队列无残留（直发行 mark_sent 退出 pending）
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-queue?session_id=sess_a",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert!(
            body_string(r).await.contains("\"items\":[]"),
            "直发后队列不得有 pending 残留"
        );
    }

    // ==== C7：配对不确定信号（spec §5）——端点层打标 + 投递回执提示，不拦截 ====
    // 与表单黄字（C6 hasActiveSession/activeTools = ≥1 活跃会话）是两个分层信号：
    // 本组锁「同工具同项目 ≥2 运行进程」的 pairingAmbiguous / pairingHint。

    /// C7 夹具：test_state 就地换 session_source / pairing_counter（Arc::get_mut
    /// 先例见 archive_api_tests::archive_state——比整份 RemoteState 字面量轻 30+ 行）。
    /// 其余缝与 test_state 同口径（内存库、空事件通道、确认恒命中等）。
    fn pairing_state(
        sessions: Vec<crate::session::Session>,
        processes: Vec<(String, String)>,
    ) -> Arc<RemoteState> {
        let mut st = test_state();
        let s = Arc::get_mut(&mut st).expect("test_state 独占引用");
        s.session_source = Box::new({
            let sessions = sessions.clone();
            move || crate::session::SessionsResponse {
                sessions: sessions.clone(),
                total_count: sessions.len(),
                waiting_count: 0,
            }
        });
        // 动作路径同源（Task 4）：镜像 session_source 的数据
        s.fresh_session_source = Box::new(move || crate::session::SessionsResponse {
            sessions: sessions.clone(),
            total_count: sessions.len(),
            waiting_count: 0,
        });
        s.pairing_counter = Box::new(move || processes.clone());
        st
    }

    /// C7 断言 1（/sessions 打标）：fake 快照两条同工具同项目会话 + 进程计数 ≥2 →
    /// 两会话 `pairingAmbiguous=true`；单会话（进程计数 1 < 2 阈值）→ false。
    /// 假表混入工具/项目大小写与尾分隔符变体，锁 (tool, project) 归一与桌面门同口径；
    /// 另加异工具会话证明打标按会话键逐条判定（非同工具连坐）。
    #[tokio::test]
    async fn sessions_flags_pairing_ambiguous_per_session() {
        // ① 两条同工具同项目（claude/proj）+ 进程表两条同键（大小写/尾分隔符变体）
        let st = pairing_state(
            vec![
                inj_sess(
                    "c7_a",
                    crate::session::AgentType::Claude,
                    31,
                    crate::session::SessionStatus::Idle,
                ),
                inj_sess(
                    "c7_b",
                    crate::session::AgentType::Claude,
                    32,
                    crate::session::SessionStatus::Idle,
                ),
            ],
            vec![
                ("Claude".into(), "PROJ".into()),
                ("claude".into(), "proj\\".into()),
            ],
        );
        persist_device(&st, "c7");
        let r = router(st)
            .oneshot(req(
                "GET",
                "/m/api/v1/sessions",
                Some("mam_device=c7"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        let arr = v["sessions"].as_array().unwrap();
        assert_eq!(arr.len(), 2);
        for s in arr {
            assert_eq!(
                s["pairingAmbiguous"], true,
                "同工具同项目 ≥2 运行进程 → 该键会话全部打标：{s}"
            );
        }
        // ② 单会话 + 进程表仅一条同键（1 < 2）→ false（字段仍恒在场）
        let st = pairing_state(
            vec![inj_sess(
                "c7_c",
                crate::session::AgentType::Claude,
                33,
                crate::session::SessionStatus::Idle,
            )],
            vec![("claude".into(), "proj".into())],
        );
        persist_device(&st, "c7");
        let r = router(st)
            .oneshot(req(
                "GET",
                "/m/api/v1/sessions",
                Some("mam_device=c7"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["sessions"][0]["pairingAmbiguous"], false,
            "单进程不构成配对不确定（阈值严格 ≥2）"
        );
        // ③ 异工具不连坐：进程表只歧义 claude/proj，codex/proj 会话恒 false
        let st = pairing_state(
            vec![
                inj_sess(
                    "c7_d",
                    crate::session::AgentType::Codex,
                    34,
                    crate::session::SessionStatus::Idle,
                ),
                inj_sess(
                    "c7_e",
                    crate::session::AgentType::Claude,
                    35,
                    crate::session::SessionStatus::Idle,
                ),
            ],
            vec![
                ("claude".into(), "proj".into()),
                ("claude".into(), "proj".into()),
            ],
        );
        persist_device(&st, "c7");
        let r = router(st)
            .oneshot(req(
                "GET",
                "/m/api/v1/sessions",
                Some("mam_device=c7"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["sessions"][0]["pairingAmbiguous"], false, "异工具不连坐");
        assert_eq!(v["sessions"][1]["pairingAmbiguous"], true, "同键会话打标");
    }

    /// C7 断言 2（session-send 回执提示）：命中同工具同项目 ≥2 运行进程 → delivered
    /// 回执附 `pairingHint=true` 且**投递照常**（不拦截，status 语义不变）；未命中
    /// （同键进程 1 条）→ delivered + `pairingHint=false`（恒在场 = 无提示）。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn session_send_receipt_carries_pairing_hint_without_blocking() {
        // ① 命中：同键进程 2 条 → delivered + pairingHint=true + 注入器确实收到
        let fake = FakeInjector::ok();
        let mut st = pairing_state(
            vec![inj_sess(
                "c7_send",
                crate::session::AgentType::Claude,
                41,
                crate::session::SessionStatus::Waiting,
            )],
            vec![
                ("claude".into(), "proj".into()),
                ("claude".into(), "proj".into()),
            ],
        );
        Arc::get_mut(&mut st).unwrap().injector = fake.clone();
        persist_device(&st, "c7");
        let r = router(st)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=c7"),
                Some(r#"{"sessionId":"c7_send","text":"你好"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["status"], "delivered", "提示不改变投递语义（不拦截）");
        assert_eq!(v["pairingHint"], true, "命中配对不确定 → 回执附提示");
        assert_eq!(fake.recorded().len(), 1, "不拦截：注入照常发生");
        // ② 未命中：同键进程仅 1 条 → delivered + pairingHint=false
        let fake2 = FakeInjector::ok();
        let mut st2 = pairing_state(
            vec![inj_sess(
                "c7_send2",
                crate::session::AgentType::Claude,
                42,
                crate::session::SessionStatus::Waiting,
            )],
            vec![("claude".into(), "proj".into())],
        );
        Arc::get_mut(&mut st2).unwrap().injector = fake2.clone();
        persist_device(&st2, "c7");
        let r = router(st2)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=c7"),
                Some(r#"{"sessionId":"c7_send2","text":"你好"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["status"], "delivered");
        assert_eq!(
            v["pairingHint"], false,
            "未命中 = 无提示（字段恒在场 false）"
        );
        assert_eq!(fake2.recorded().len(), 1, "未命中同样照常投递");
    }

    /// 运行中（Processing 黄态）：200 queued + itemId/position + 审计 action=queue +
    /// 注入器不被调用 + GET session-queue 可见该项（content 为 compose 产物）
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn send_queues_when_running() {
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_b","text":"排队消息"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["status"], "queued");
        let item_id = v["itemId"].as_i64().expect("queued 回执必须带 itemId");
        assert!(item_id > 0, "itemId 应为入队行 id");
        assert_eq!(v["position"], 1, "首条排队 position=1");
        assert!(
            fake.recorded().is_empty(),
            "运行中会话不得直发（等 agent 交回输入框）"
        );
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].action, "queue");
        assert_eq!(audits[0].result, "ok");
        // GET session-queue 可见该项（content = 入队时 compose 完成的最终文本）
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-queue?session_id=sess_b",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(
            r.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let body = body_string(r).await;
        assert!(
            body.contains(&format!("\"id\":{item_id}"))
                && body.contains("排队消息")
                && body.contains("\"position\":1")
                && body.contains("\"enqueuedAt\":"),
            "排队视图应含 id/content/enqueuedAt/position，实际 {body}"
        );
    }

    /// D6 修改重发只入队：可输入态（Waiting）+ queueOnly=true → 回执 queued（不直发），
    /// 注入器不被调用；审计 action=queue（与「运行中留队」同口径，无 send/failed 直发
    /// 审计）；条目在 GET session-queue 可见（flush 循环转闲按序自动放行——与普通
    /// 队列项同权）
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn send_queue_only_skips_direct_delivery() {
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_a","text":"修改后重发","queueOnly":true}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["status"], "queued", "queueOnly=true 可输入态也不得直发");
        let item_id = v["itemId"].as_i64().expect("queued 回执必须带 itemId");
        assert_eq!(v["position"], 1, "首条排队 position=1");
        assert!(
            fake.recorded().is_empty(),
            "queueOnly=true 必须跳过直发尝试（防「文件说闲、TUI 实忙」窗口变相插队）"
        );
        // 审计：落 ⑦ 留队臂，action=queue 与「运行中留队」同口径
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].action, "queue");
        assert_eq!(audits[0].result, "ok");
        // 条目在队列可见（不携带 queueOnly 标志，等 flush 循环自动放行）
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-queue?session_id=sess_a",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains(&format!("\"id\":{item_id}")) && body.contains("修改后重发"),
            "queueOnly 条目应留在队列等自动放行：{body}"
        );
    }

    /// D6 防回归对照：queueOnly 显式 false（与缺省同义）→ 可输入态直发行为不变
    /// （200 delivered + 注入器收到 compose 产物），既有调用面零漂移
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn send_queue_only_false_keeps_direct_delivery() {
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_a","text":"普通发送","queueOnly":false}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert!(
            body_string(r).await.contains("\"status\":\"delivered\""),
            "queueOnly=false 可输入态照旧直发"
        );
        assert_eq!(
            fake.recorded(),
            vec![(11u32, "普通发送".to_string())],
            "queueOnly=false 直发行为不得漂移"
        );
    }

    // ===== 丁T3 裁2：斜杠命令裸注入 + 审计 action=slash（问题 8）=====

    /// **斜杠命令直发（可输入态）**：注入文本必须**裸**（无签名——问题 8 实锤：
    /// 前缀会毁掉 `/permissons`；后缀同样破坏命令与参数），审计 action=**slash**
    /// 且 device_name 在账（裁2：终端不留痕，溯源只此一处）。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn slash_message_bare_injects_and_audits_slash() {
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_a","text":"/permissions"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(body.contains("\"status\":\"delivered\""), "{body}");
        assert_eq!(
            fake.recorded(),
            vec![(11u32, "/permissions".to_string())],
            "斜杠命令必须裸注入（不加签名——签名会破坏命令解析）"
        );
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        // 端点行（action=slash）在前，flush 落账行（机制记录 action=flush）紧随其后
        assert_eq!(
            audits[0].action, "slash",
            "端点审计 action=slash（裁2 词表新增）"
        );
        assert_eq!(audits[0].result, "ok");
        assert_eq!(
            audits[0].device_name, "测试设备",
            "slash 的溯源靠设备名在账"
        );
        assert_eq!(audits[0].session_id, "sess_a");
        assert_eq!(
            audits[0].summary, "/permissions",
            "摘要即裸命令原文（无签名可读）"
        );
        // 机制行保持既有词表（投递路径判据不因 slash 消失——见 audit_action_for 注）
        assert_eq!(audits[1].action, "flush");
    }

    /// **斜杠命令走队列（运行中会话）**：同样裸注入入队（队列存的就是 compose 产物）
    /// + 端点审计 action=slash（不是 queue——用户动作是发命令，投递机制另记）。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn slash_message_queued_keeps_bare_form_and_slash_action() {
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                // sess_b = Processing（留队臂）
                Some(r#"{"sessionId":"sess_b","text":"/plan"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["status"], "queued");
        assert!(fake.recorded().is_empty(), "留队臂不投递");
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].action, "slash", "留队臂的端点审计同样记 slash");
        // 队内内容 = 裸命令（flush 放行时直接照发，不会再加工）
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-queue?session_id=sess_b",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let body = body_string(r).await;
        assert!(
            body.contains("\"content\":\"/plan\""),
            "队列条目必须是裸命令（flush 直接照发）：{body}"
        );
        assert!(
            !body.contains("[mobile"),
            "斜杠命令的队列条目不得带签名：{body}"
        );
    }

    /// D6：queueOnly=true 且会话 running（Processing 黄态）→ 照常入队（与普通入队
    /// 同路径同回执同审计），注入器不被调用
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn send_queue_only_when_running_queues_normally() {
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_b","text":"运行中也入队","queueOnly":true}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["status"], "queued");
        assert_eq!(v["position"], 1, "与普通入队同回执形态");
        assert!(fake.recorded().is_empty(), "运行中本就不直发");
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].action, "queue");
        assert_eq!(audits[0].result, "ok");
    }

    /// 拒绝矩阵：workbuddy → 403 blackbox；zcode → 409 official_control_required
    /// （T7.1：官方控制接口是唯一写通道，有意兼容拒绝；均不入队）；
    /// 未知会话 → 404 no_session；空/全空白 text 与超长（MAX_SEND_CHARS+1）→ 400
    #[tokio::test]
    async fn send_rejects_not_injectable_and_missing() {
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // workbuddy 黑盒 → 403 not_injectable + reasonCode=blackbox（原因写在报错处，
        // 仅已过闸设备可见——M5 P2-a 同口径）
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_c","text":"hi"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 403);
        let body = body_string(r).await;
        assert!(
            body.contains("not_injectable") && body.contains("blackbox"),
            "403 体必须带 not_injectable + reasonCode：{body}"
        );
        // zcode 走官方控制接口（T7.1：M11 无头门退役）→ 409 official_control_required
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_d","text":"hi"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 409);
        assert!(body_string(r).await.contains("official_control_required"));
        // 不存在的会话 → 404 no_session（W1：定位失败不入队）
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"nope","text":"hi"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 404);
        assert!(body_string(r).await.contains("no_session"));
        // 空 / 全空白 text → 400 bad_request
        for payload in [
            r#"{"sessionId":"sess_a","text":""}"#,
            r#"{"sessionId":"sess_a","text":"   "}"#,
        ] {
            let r = app
                .clone()
                .oneshot(req(
                    "POST",
                    "/m/api/v1/session-send",
                    Some("mam_device=mm"),
                    Some(payload),
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 400, "{payload}");
            assert!(body_string(r).await.contains("bad_request"));
        }
        // 超长（MAX_SEND_CHARS + 1 chars）→ 400
        let payload = serde_json::json!({
            "sessionId": "sess_a",
            "text": "字".repeat(crate::remote::api::MAX_SEND_CHARS + 1),
        })
        .to_string();
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(&payload),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400, "超长正文必须 400");
        // 全程无任何投递、无任何入队
        assert!(fake.recorded().is_empty());
        let pending = state
            .store
            .with(|c| crate::database::dao::inject_queue::pending_for_session_conn(c, "sess_c"));
        assert!(pending.is_empty(), "拒绝路径不得入队");
    }

    /// guard-busy 回归锁：直发遇 in-flight 占用 → 按 queued 回执（让位，不双投）。
    /// 守卫持到测尾——占全测试集唯一 id sess_i（复检终修：曾用 sess_h 与 approve_state
    /// 夹具的 approve_sends_key 跨夹具撞 id 串键实测 2/30 假红；立规见 inject_state doc）
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn send_input_ready_busy_inflight_falls_back_to_queue() {
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let _busy = crate::inject::queue::try_acquire_inflight("sess_i").unwrap();
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_i","text":"你好"}"#),
            ))
            .await
            .unwrap();
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"queued\""),
            "in-flight 占用时直发应让位排队：{body}"
        );
        assert_eq!(fake.recorded().len(), 0, "占用期间不得注入");
    }

    /// guard-busy 回归锁（F1 新语义）：jump 遇 in-flight 占用 → 200 queued{itemId,position}
    /// （**裁决变化**：旧忙时回 failed「投递进行中」提示重试，现改 queued——条目保持
    /// pending 语义即排队，让位给进行中的那次投递；移动端 handleJump 对非 delivered 走
    /// reconcileQueued 对账，queued 直认恢复排队视图，无 failed 交互依赖）。守卫持到
    /// 测尾——sess_f 为 inject_state 夹具内 jump 忙测试专用 id
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn queue_jump_busy_inflight_falls_back_to_queue() {
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // 先入队一条（sess_f Processing）
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_f","text":"第一条"}"#),
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        let id = v["itemId"].as_i64().unwrap();
        let _busy = crate::inject::queue::try_acquire_inflight("sess_f").unwrap();
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-queue/jump",
                Some("mam_device=mm"),
                Some(&format!(r#"{{"sessionId":"sess_f","itemId":{id}}}"#)),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            v["status"], "queued",
            "in-flight 占用时 jump 应让位排队回执 queued：{body}"
        );
        assert_eq!(v["itemId"], id, "queued 回执必须携带点名条目 id");
        assert_eq!(v["position"], 1, "唯一 pending 条目队位 1");
        assert_eq!(fake.recorded().len(), 0, "占用期间不得注入");
        // 忙让位不落审计：账内恰一条审计 = 入队时 send 端点的 queue|ok（端点契约），
        // 不得出现 jump/fail——jump 审计只出自 settle（busy 让位未执行 flush_given）
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(
            audits.len(),
            1,
            "忙让位不落审计（仅入队时的 queue|ok 一条）"
        );
        assert_eq!(audits[0].action, "queue");
        assert_eq!(audits[0].result, "ok");
    }

    /// 插队 + 撤回：黄态入队两条 → jump 第二条 delivered（插队语义：黄态照发，注入器
    /// 收到第二条 compose 产物）+ 审计 action=jump → retract 第一条 ok:true → queue 空
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn queue_jump_and_retract() {
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // 入队两条（sess_b Processing 黄态）
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_b","text":"第一条"}"#),
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        let id1 = v["itemId"].as_i64().unwrap();
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_b","text":"第二条"}"#),
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        let id2 = v["itemId"].as_i64().unwrap();
        assert_eq!(v["position"], 2, "第二条排位 2");

        // jump 第二条 → delivered（插队语义：黄态照发）
        let payload = serde_json::json!({ "sessionId": "sess_b", "itemId": id2 }).to_string();
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-queue/jump",
                Some("mam_device=mm"),
                Some(&payload),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert!(body_string(r).await.contains("\"status\":\"delivered\""));
        // 注入器收到的是插队目标（第二条）的 compose 产物
        assert_eq!(
            fake.recorded(),
            vec![(12u32, "第二条".to_string())],
            "插队必须照发目标条目（运行中 TUI 把消息放进自身输入缓冲）"
        );
        // 审计 action=jump（settle 落账写入；此刻 retract 尚未发生，最新一条即 jump）
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].action, "jump");
        assert_eq!(audits[0].result, "ok");

        // retract 第一条 → ok:true
        let payload = serde_json::json!({ "sessionId": "sess_b", "itemId": id1 }).to_string();
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-queue/retract",
                Some("mam_device=mm"),
                Some(&payload),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert!(body_string(r).await.contains("\"ok\":true"));
        // 队列空（第一条被撤、第二条已发）
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-queue?session_id=sess_b",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert!(
            body_string(r).await.contains("\"items\":[]"),
            "撤回 + 插队发完后队列应为空"
        );
    }

    /// P1-4 端点精确映射（jump Suspended 分支）：点名快照中不存在的会话的 pending 项 →
    /// flush_given 挂起（红·中断不投递，W2）→ 200 queued + itemId/position（行保持
    /// pending 等会话回来，由 flush 循环/对账接力——Suspended 亦按排队回执）
    #[tokio::test]
    async fn queue_jump_suspended_returns_queued() {
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // 直接入队一个快照外会话的 pending 项（session-send 对快照外会话 404 no_session
        // 拦在入队前，故走 DAO 缝构造——同一内存库，零接触真实 ~/.tuvis）
        let ghost_id = state.store.with(|c| {
            crate::database::dao::inject_queue::enqueue_conn(
                c,
                "sess_ghost",
                "claude",
                "mm",
                "测试设备",
                "幽灵消息",
                1000,
            )
        });
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-queue/jump",
                Some("mam_device=mm"),
                Some(&format!(
                    r#"{{"sessionId":"sess_ghost","itemId":{ghost_id}}}"#
                )),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["status"], "queued",
            "Suspended 必须按 queued 回执（行保持 pending，不谎报 delivered）"
        );
        assert_eq!(v["itemId"], ghost_id, "queued 回执携带点名条目 id");
        assert_eq!(
            v["position"], 1,
            "唯一 pending 项 position=1（回查实时队列）"
        );
        assert!(
            fake.recorded().is_empty(),
            "会话消失不得注入（pid 无从定位）"
        );
        // 行保持 pending：GET session-queue 仍可见该项
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-queue?session_id=sess_ghost",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert!(
            body_string(r).await.contains("幽灵消息"),
            "挂起行必须保持 pending（等会话回来由 flush 循环/对账接力）"
        );
    }

    /// P2-6 撤回与投递共守卫：该会话 in-flight 占用时 retract → 200 failed +
    /// 「投递进行中，请稍后重试」短回执。守卫必须取在 pending 前查**之前**
    /// （照 jump 先例）——本测用无 pending 行的会话：若守卫位置错误（后查），响应会是
    /// 404 not_found 而非 failed，测试即红
    #[tokio::test]
    async fn queue_retract_busy_inflight_returns_failed() {
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // 独占会话 id（sess_r 不在夹具快照、无 pending 行）——in-flight 守卫按
        // session_id 全局占用，错开防止与并行测试互相挤占
        let _busy = crate::inject::queue::try_acquire_inflight("sess_r").unwrap();
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-queue/retract",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_r","itemId":1}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"failed\"")
                && body.contains("RAPI_DELIVERY_BUSY: 投递进行中，请稍后重试"),
            "in-flight 占用时撤回应 200 failed 短回执：{body}"
        );
        assert_eq!(fake.recorded().len(), 0, "占用期间不得注入");
    }

    /// 直发注入失败：注入器恒 Err → 200 {"status":"failed","error":…}（W4 可重试回执）
    /// + 审计 action=send result=failed:… + 队列无残留（W1：失败行 mark_failed 退出 pending）
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn send_reports_inject_failure() {
        let fake = FakeInjector::failing("定位终端失败：pid 不存在");
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_e","text":"失败回执"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "注入失败以 200 failed 回执表达（非 5xx）");
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"failed\"") && body.contains("定位终端失败：pid 不存在"),
            "失败回执必须携带注入器错误原文：{body}"
        );
        assert_eq!(
            fake.recorded().len(),
            1,
            "失败发生在投递阶段（注入器已被调用）"
        );
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].action, "send");
        assert!(
            audits[0].result.starts_with("failed:"),
            "失败审计 result=failed:<原因>，实际 {}",
            audits[0].result
        );
        let pending = state
            .store
            .with(|c| crate::database::dao::inject_queue::pending_for_session_conn(c, "sess_e"));
        assert!(
            pending.is_empty(),
            "失败行必须退出 pending（W1：定位失败不入队重试）"
        );
    }

    /// D7/T3 端点分诊（Windows）：注入 Ok + 戳未中 + 屏读（假 pid）无滞留草稿 →
    /// 200 {"status":"submitted"}（中性回执，不冒充 delivered 也不冒充 failed——
    /// 验收问题 #5：failed 文案会诱导重试 = 双发）+ 审计 action=send
    /// result=unconfirmed 与确认送达 ok 区分（flush_one 落账并行写的 flush 审计
    /// 同为 unconfirmed）+ 行 mark_sent 退出 pending（队列无残留，flush 循环不
    /// 重投 = 防双发）。probe 恒 false 时直发确认走满族规格轮询窗（claude 快族
    /// 5s，端点无超时缝），本例为全测试集唯一 5s 级用例（申报：套件「无 5s 级
    /// 慢测」纪律的已知例外，见 T3 报告）；会话用全测试集唯一 id sess_t3——
    /// ~5s 轮询期间 in-flight 守卫全程占用（守卫按裸 id 全局串键，守卫 id 立规）
    #[cfg(windows)]
    #[tokio::test]
    async fn send_reports_submitted_when_stamp_missed_no_stuck_draft() {
        let fake = FakeInjector::ok();
        let state = inject_state_with_probe(fake.clone(), std::sync::Arc::new(|_, _, _| false));
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_t3","text":"中性回执"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(
            r.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store"),
            "submitted 回执同为门禁下私有数据，禁止中间层缓存"
        );
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"submitted\""),
            "未确认但已投递 → 中性 submitted 回执：{body}"
        );
        assert_eq!(
            fake.recorded().len(),
            1,
            "前提自证：注入确实发生（分诊发生在注入成功之后）"
        );
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(
            audits.len(),
            2,
            "端点 send 终态审计 + flush_one 落账 flush 审计"
        );
        assert_eq!(audits[0].action, "send");
        assert_eq!(
            audits[0].result, "unconfirmed",
            "端点 send 审计单列 unconfirmed（不冒充 ok 也不冒充 failed:e）"
        );
        assert_eq!(audits[1].action, "flush");
        assert_eq!(audits[1].result, "unconfirmed");
        let pending = state
            .store
            .with(|c| crate::database::dao::inject_queue::pending_for_session_conn(c, "sess_t3"));
        assert!(
            pending.is_empty(),
            "Submitted 行已 mark_sent 消费，队列无残留（flush 循环不重投 = 防双发）"
        );
    }

    /// send-info 可用性矩阵：可注入会话 → injectable=true + channels/visibility
    /// （channels 随本机平台——routing platform = std::env::consts::OS，macOS 三通道 /
    /// windows 单通道，断言按编译平台取期望）；workbuddy → injectable=false + blackbox；
    /// 另锁定缺参 400 与未知会话 404 no_session
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn send_info_matrix() {
        let state = inject_state(FakeInjector::ok());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-send-info?session_id=sess_a",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(
            r.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["injectable"], true);
        let channels: Vec<&str> = v["channels"]
            .as_array()
            .expect("channels 应为数组")
            .iter()
            .map(|c| c.as_str().expect("channel 应为字符串"))
            .collect();
        let want: &[&str] = if cfg!(target_os = "macos") {
            &["tmux", "iterm2", "terminal_app"]
        } else if cfg!(windows) {
            &["windows_console"]
        } else {
            &[]
        };
        assert_eq!(
            channels, want,
            "channels 应为 wire 小写字符串数组（本机平台）"
        );
        assert_eq!(v["visibility"], "realtime");
        // workbuddy 黑盒 → injectable=false + reasonCode=blackbox + reason 文案
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-send-info?session_id=sess_c",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["injectable"], false);
        assert_eq!(v["reasonCode"], "blackbox");
        assert!(v["reason"].is_string(), "不可注入必须带 reason 文案");
        // 缺参 → 400；未知会话 → 404 no_session
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-send-info",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-send-info?session_id=nope",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 404);
        assert!(body_string(r).await.contains("no_session"));
    }

    /// 审批默认表 marker 命中句（DEFAULT_MAPPINGS_JSON claude.prompt_markers 含
    /// "do you want to proceed"——M9R 评审 F3/D4 收紧后句式）
    const APPROVE_HIT_MSG: &str = "Do you want to proceed?";

    /// opencode 多选题载荷（GET 快照用例；引号直接写——raw string 内不需转义）
    const PAYLOAD_OC_MULTI: &str = r#"{"questions":[{"header":"优化重点","multiSelect":true,"question":"你希望这次优化重点放在哪些方面？","options":[{"label":"画面美感与细节"},{"label":"性能与兼容性"}]}]}"#;

    /// 审批选项（可批）：sess_a Waiting + last_message 命中 → 200 available=true +
    /// options 恰为 允许/拒绝 两项（**无 key 字段**——键位不外泄给 UI）+
    /// reason=null（非严格档不可批形态不下发降级文案，前端按自隐处理）+
    /// verifiedWith=2.1.251（M8R Task 10 取证回填；drift 按 verified/current 同源重算，
    /// 本机 claude 探测命中同版则 false）
    #[tokio::test]
    async fn approve_options_available() {
        let fake = FakeInjector::ok();
        let state = approve_state(fake.clone(), Some(APPROVE_HIT_MSG));
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // 无 cookie → 403（nest 内层 gate 结构性覆盖新端点）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_a",
                None,
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "审批选项端点必须过 gate");
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_a",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(
            r.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store"),
            "审批可用性是门禁下私有数据，禁止中间层缓存"
        );
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], true);
        let options = v["options"].as_array().expect("options 应为数组");
        assert_eq!(options.len(), 2);
        assert_eq!(options[0]["id"], "approve");
        assert_eq!(options[0]["label"], "允许");
        assert_eq!(options[1]["id"], "reject");
        assert_eq!(options[1]["label"], "拒绝");
        for o in options {
            assert!(
                o.get("key").is_none(),
                "选项载荷不得携带 key（键位不外泄给 UI）：{o}"
            );
        }
        // Task 13 取证回填后：claude verified_with = "2.1.251"（Windows 本机实测）。
        // currentVersion 来自真实 spawn 探测（机器相关：灰1 后裸名直 spawn 失败回退
        // cmd /c 垫片，再失败才 null → "unknown"）——drift 断言按同源纯函数重算期望，
        // 保持 hermetic；codex 保持 probe-pending 的恒漂移断言见 inject::approve::tests
        let current = v["currentVersion"].as_str();
        let expect_drift =
            crate::inject::approve::is_version_drift("2.1.251", current.unwrap_or("unknown"));
        assert_eq!(v["verifiedWith"], "2.1.251");
        assert_eq!(v["drift"], expect_drift, "drift 与 verified/current 一致");
        assert!(
            fake.recorded_keys().is_empty(),
            "查询选项端点不得触发任何按键注入"
        );
    }

    /// 审批选项（不可批）：非 Waiting（sess_t5m Processing）→ available=false；
    /// Waiting 但 last_message 与 marker 无关 → available=false；last_message=None
    /// （sess_e 夹具原样）→ available=false（None 不命中）
    #[tokio::test]
    async fn approve_options_not_waiting_or_no_hit() {
        let state_a_hit = approve_state(FakeInjector::ok(), Some(APPROVE_HIT_MSG));
        persist_named_device(&state_a_hit, "mm", "测试设备");
        let app = router(state_a_hit);
        // sess_t5m Processing → available=false（Waiting 判定先于映射解析）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_t5m",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], false, "非 Waiting 不得可批");
        assert!(v["options"].as_array().unwrap().is_empty());
        // sess_a Waiting 但 last_message 与任何 marker 无关 → available=false
        let state_a_miss = approve_state(FakeInjector::ok(), Some("无关"));
        persist_named_device(&state_a_miss, "mm", "测试设备");
        let app_miss = router(state_a_miss);
        let r = app_miss
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_a",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], false, "marker 未命中不得可批");
        assert!(v["options"].as_array().unwrap().is_empty());
        // last_message=None（sess_e）→ available=false（detect 对 None 不命中）
        let r = app_miss
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_e",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], false, "无 last_message 不得可批");
    }

    /// 审批选项（无映射）：sess_d zcode（Waiting）工具无映射 → available=false
    #[tokio::test]
    async fn approve_options_no_mapping() {
        let state = approve_state(FakeInjector::ok(), Some(APPROVE_HIT_MSG));
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state);
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_d",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], false, "工具无映射不得可批");
        assert!(v["options"].as_array().unwrap().is_empty());
    }

    /// T4 红卡接铃铛：等待标记路径——sess_t5m（Processing claude、无 last_message，
    /// 旧判定下必 available=false）seed 审批等待标记 → GET available=true 且选项齐
    /// （键位零泄漏）；POST approve 越过 409 not_waiting 直达键位分发（键位 "1"）。
    /// 标记经 store.with 播种（内存库，零接触真实 ~/.tuvis）；state 实例按测试隔离
    #[tokio::test]
    async fn approve_endpoints_honor_wait_mark() {
        let fake = FakeInjector::ok();
        let state = approve_state(fake.clone(), Some(APPROVE_HIT_MSG));
        persist_named_device(&state, "mm", "测试设备");
        state.store.with(|conn| {
            crate::database::dao::approval_wait::mark(conn, "claude", "sess_t5m", 1_000, "测试标记")
        });
        let app = router(state.clone());
        // GET：Processing + 标记 → available=true（跳过 detect）+ 键位零泄漏
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_t5m",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], true, "标记存在即 available（跳过 detect）");
        let options = v["options"].as_array().expect("标记路径应出全选项");
        assert_eq!(options.len(), 2, "标记路径跳过 marker detect 直接出全选项");
        for o in options {
            assert!(o.get("key").is_none(), "键位不外泄");
        }
        // POST：Processing + 标记 → 越过 409 not_waiting，键位照常分发
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_t5m","optionId":"approve"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "标记路径越过 409 not_waiting");
        assert!(
            fake.recorded_keys().iter().any(|k| k.1 == "1"),
            "批准键位应经注入器分发：{:?}",
            fake.recorded_keys()
        );
    }

    /// T4 回归锁：无标记 + 非 Waiting → 409 not_waiting 守卫保持（标记不扩大放行面）
    #[tokio::test]
    async fn approve_without_mark_still_409_on_processing() {
        let fake = FakeInjector::ok();
        let state = approve_state(fake.clone(), Some(APPROVE_HIT_MSG));
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_t5m","optionId":"approve"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 409, "无标记 Processing 仍 409 not_waiting");
    }

    /// 审批应答（批准）：sess_h optionId=approve → 200 key_sent + FakeInjector 收到
    /// (pid=18, "1")（**无 [mobile] 前缀**——按键非文本）+ 审计 action=approve result=ok。
    /// 独占会话 sess_h——契约行为不变（按键映射/无前缀/审计）；sess_h 全测试集唯一归
    /// 本族（inject_state 侧 busy 测试已改用 sess_i，复检终修，立规见两夹具 doc）
    #[tokio::test]
    async fn approve_sends_key() {
        let fake = FakeInjector::ok();
        let state = approve_state(fake.clone(), Some(APPROVE_HIT_MSG));
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_h","optionId":"approve"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(
            r.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store"),
            "审批回执是门禁下私有数据，禁止中间层缓存"
        );
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"key_sent\""),
            "批准应回执 key_sent：{body}"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(18u32, "1".to_string())],
            "按键注入必须带映射键位且无 [mobile] 前缀"
        );
        assert!(fake.recorded().is_empty(), "审批走按键通道，不走文本注入");
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].action, "approve");
        assert_eq!(audits[0].result, "ok");
        assert_eq!(audits[0].channel, "fake");
        assert_eq!(audits[0].session_id, "sess_h");
    }

    /// 审批应答（拒绝）：optionId=reject → 200 key_sent + FakeInjector 收到 (pid=17, "esc")
    /// + 审计 action=reject。用独占会话 sess_g：in-flight 守卫按 session_id 全局占用，
    /// 与 approve_sends_key（sess_a，契约指定）错开，防并行测试互抢守卫（Task 6 夹具同规）
    #[tokio::test]
    async fn approve_reject_audits_reject() {
        let fake = FakeInjector::ok();
        let state = approve_state(fake.clone(), Some(APPROVE_HIT_MSG));
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_g","optionId":"reject"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"key_sent\""),
            "拒绝应回执 key_sent：{body}"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(17u32, "esc".to_string())],
            "拒绝键位 esc 必须来自映射表"
        );
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].action, "reject", "拒绝审计 action=reject");
        assert_eq!(audits[0].result, "ok");
        assert_eq!(audits[0].session_id, "sess_g");
    }

    /// 审防 guard 矩阵：非法 optionId → 404 no_mapping；非 Waiting（sess_b）→ 409
    /// not_waiting；不存在会话 → 404 no_session；缺参 → 400 bad_request
    #[tokio::test]
    async fn approve_guards() {
        let fake = FakeInjector::ok();
        let state = approve_state(fake.clone(), Some(APPROVE_HIT_MSG));
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // 非法 optionId（映射表中无此项）→ 404 no_mapping（降级提示走普通发送）
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_a","optionId":"bogus"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 404);
        assert!(body_string(r).await.contains("no_mapping"));
        // 非 Waiting（sess_t5m Processing）→ 409 not_waiting
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_t5m","optionId":"approve"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 409);
        assert!(body_string(r).await.contains("not_waiting"));
        // 不存在会话 → 404 no_session
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"nope","optionId":"approve"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 404);
        assert!(body_string(r).await.contains("no_session"));
        // 缺参（空 sessionId / 空 optionId）→ 400 bad_request
        for payload in [
            r#"{"sessionId":"","optionId":"approve"}"#,
            r#"{"sessionId":"sess_a","optionId":"  "}"#,
        ] {
            let r = app
                .clone()
                .oneshot(req(
                    "POST",
                    "/m/api/v1/session-approve",
                    Some("mam_device=mm"),
                    Some(payload),
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 400, "{payload}");
            assert!(body_string(r).await.contains("bad_request"));
        }
        // 全程无任何投递
        assert!(fake.recorded_keys().is_empty());
    }

    /// guard-busy 回归锁（F1）：approve 遇 in-flight 占用 → 200 failed{「投递进行中，
    /// 请稍后重试」} 且零按键出手。守卫取在 spawn_blocking 闭包内（断连双投洞封闭）——
    /// 手动占位模拟「detached 旧投递进行中」，新触发必须让位。审计口径：忙让位无投递
    /// 发生不落审计（与 retract/jump 忙让位同口径）。独占会话 sess_p（守卫持到测尾，
    /// 全测试集唯一 id 立规）
    #[tokio::test]
    async fn approve_busy_inflight_returns_failed_without_key() {
        let fake = FakeInjector::ok();
        let state = approve_state(fake.clone(), Some(APPROVE_HIT_MSG));
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let _busy = crate::inject::queue::try_acquire_inflight("sess_p").unwrap();
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_p","optionId":"approve"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"failed\"")
                && body.contains("RAPI_DELIVERY_BUSY: 投递进行中，请稍后重试"),
            "in-flight 占用时 approve 应 200 failed 让位：{body}"
        );
        assert!(
            fake.recorded_keys().is_empty() && fake.recorded_key_specs().is_empty(),
            "占用期间不得出手任何按键（零注入）"
        );
        // 忙让位不落审计（无投递发生——retract/jump 忙让位同口径）
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert!(audits.is_empty(), "忙让位不落审计");
    }

    /// F2 审批族规格（服务端断言「审批路径族传递」）：codex 会话审批按键必须携带 B 族
    /// 规格（TuiFamily::Crossterm）送达注入器——构造层 key_records_for_family_dispatch
    /// （windows_console.rs，Task 3）已断言 codex 方向键按族走 VK 形态（vk=0x26），本测
    /// 锁端点侧族参数真实下传：缺族时 KV 自定义方向键会按 A 族默认形态（vk=0 字符流）
    /// 被 crossterm 静默吞。FakeInjector 覆写 locate_and_send_key_spec 记录收到的族；
    /// 键位经委托照旧入 key_calls（无 [mobile] 前缀契约一并回归）。独占会话 sess_q
    /// （默认表 codex 映射 verified 0.154.0 非严格档，approve="y"）
    #[tokio::test]
    async fn approve_passes_family_spec_to_injector() {
        let fake = FakeInjector::ok();
        let state = approve_state(fake.clone(), Some(APPROVE_HIT_MSG));
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_q","optionId":"approve"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"key_sent\""),
            "codex 审批应回执 key_sent：{body}"
        );
        assert_eq!(
            fake.recorded_key_specs(),
            vec![(
                24u32,
                "y".to_string(),
                crate::inject::families::TuiFamily::Crossterm
            )],
            "审批按键必须携带 codex 的 B 族（Crossterm）规格送达注入器"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(24u32, "y".to_string())],
            "键位经 spec 覆写委托照旧记录（无 [mobile] 前缀）"
        );
        assert!(fake.recorded().is_empty(), "审批走按键通道，不走文本注入");
    }

    // ==== 批次乙 T8：session-question / session-question/answer 端点 ====
    // 零污染：标记（question/approval）/审计/KV 全走 RemoteState.store = memory()；
    // 会话快照与注入器走注入缝；通道 B 消息走 message_source 注入缝。不触真实 ~/.tuvis。
    // **守卫 id 立规（approve_state 同款）**：每个 POST 用例独占会话 id（sess_u..
    // sess_aj 为全测试集未占用段——approve/inject/open 三族夹具已占 sess_a..sess_q /
    // sess_i / sess_t3 / sess_att）。

    /// 探测档案 §3 单选真实夹具（缩录；questions JSON 原样）
    const Q_SINGLE_PAYLOAD: &str = r#"{"questions":[{"header":"Next step","multiSelect":false,"options":[{"description":"Explain how AskUserQuestion works.","label":"Tool demo"},{"description":"Start a coding or file task in this directory.","label":"Start a task"},{"description":"You have no further request for now.","label":"Nothing yet"}],"question":"This is a demo question — what would you like to do next?"}]}"#;

    /// 探测档案 §3 多选真实夹具（缩录）
    const Q_MULTI_PAYLOAD: &str = r#"{"questions":[{"header":"Favorite fruits","multiSelect":true,"options":[{"description":"A sweet, crisp fruit.","label":"Apple"},{"description":"A soft, tropical fruit.","label":"Banana"},{"description":"A juicy summer fruit.","label":"Peach"}],"question":"Which fruits are your favorites? (Select all that apply)"}]}"#;

    /// 多问题数组夹具（questions.length=2——只读形态，注入面由端点拒绝）
    const Q_TWO_QUESTIONS_PAYLOAD: &str = r#"{"questions":[{"header":"A","question":"First?","options":[{"label":"a1"},{"label":"a2"}]},{"header":"B","question":"Second?","options":[{"label":"b1"},{"label":"b2"}]}]}"#;

    /// 多题·首题多选夹具（2026-09-24 claude 多题接入用例：多题交互 + 首题
    /// multiSelect——与 `screen_fixtures::multi_option_focus*`（3 选项）同屏形态）
    const Q_TWO_Q_MULTI_FIRST_PAYLOAD: &str = r#"{"questions":[{"header":"Favorite fruits","multiSelect":true,"question":"Which fruits are your favorites?","options":[{"label":"Apple"},{"label":"Banana"},{"label":"Peach"}]},{"header":"Next step","question":"What next?","options":[{"label":"Go"},{"label":"Stop"}]}]}"#;

    /// 丁T2：kimi 映射表条目在默认表里的取证版本号（`kimi --version` 本机实测
    /// 2.0.2；该版本正是 R1-1 探测与 wire 形态取证的版本）——断言用，防默认表被误改
    const KIMI_NEVER_TESTED: &str = "2.0.2";

    /// 丁T2：kimi 问答形态载荷（本机 wire 实测缩录：`interaction.request(kind=question)`
    /// 的 request.questions 与 AUQ tool.call args 同形——后者才是消息流里的载体）
    const KIMI_Q_PAYLOAD: &str = r#"{"questions":[{"question":"Which output folder should the build use?","header":"Output dir","options":[{"label":"dist","description":"d"},{"label":"out","description":"o"}],"multiSelect":false}]}"#;

    /// 丁T2：kimi **多问题**载荷（本机 wire 实录 3 题缩录为 2 题——多题只读锁的夹具；
    /// kimi 的 answers map 按**题干文本**键控，故题干是稳定回读点）
    const KIMI_TWO_Q_PAYLOAD: &str = r#"{"questions":[{"question":"是否确认执行？","header":"清空确认","options":[{"label":"确认","description":"删除后重下"},{"label":"不清空","description":"直接下载"}]},{"question":"日期边界如何理解？","header":"日期边界","options":[{"label":"≥2026-07-01","description":"含7月"},{"label":"仅8月","description":"不含7月"}],"multiSelect":false}]}"#;

    /// 通道 B 的 AUQ tool-call 消息条目（content.rs SessionMessage 直构）
    fn auq_tool_call(seq: i64, args: &str) -> crate::remote::content::SessionMessage {
        crate::remote::content::SessionMessage {
            seq,
            role: "assistant".into(),
            kind: "tool-call".into(),
            content: "AskUserQuestion".into(),
            ts: None,
            tool_name: Some("AskUserQuestion".into()),
            tool_args: Some(args.into()),
            collapsed: true,
            media: Vec::new(),
            blocks: Vec::new(),
        }
    }

    /// 通道 B 的 tool-result 消息条目（答完判据的反例形态）
    fn tool_result_msg(seq: i64, content: &str) -> crate::remote::content::SessionMessage {
        crate::remote::content::SessionMessage {
            seq,
            role: "assistant".into(),
            kind: "tool-result".into(),
            content: content.into(),
            ts: None,
            tool_name: None,
            tool_args: None,
            collapsed: true,
            media: Vec::new(),
            blocks: Vec::new(),
        }
    }

    fn user_msg(seq: i64) -> crate::remote::content::SessionMessage {
        crate::remote::content::SessionMessage {
            seq,
            role: "user".into(),
            kind: "user".into(),
            content: "继续".into(),
            ts: None,
            tool_name: None,
            tool_args: None,
            collapsed: false,
            media: Vec::new(),
            blocks: Vec::new(),
        }
    }

    /// T8 专用 state：会话夹具 + 问题/审批标记由各测试经 store.with 播种（内存库）。
    /// 全部 claude；id 语义见各测试。通道 B 缺省为 Err 桩（不触消息源）。
    fn question_state(
        injector: std::sync::Arc<dyn crate::inject::engine::Injector>,
    ) -> Arc<RemoteState> {
        question_state_with_msgs(
            injector,
            Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
        )
    }

    /// question_state 变体：message_source 可注入（通道 B 用例）。
    /// 会话清单：sess_u（Waiting，标记夹具 GET）/ sess_v-w-x-y（POST select/toggle/
    /// submit/cancel 各自独占）/ sess_z（busy 独占）/ sess_aa（多问题 409）/
    /// sess_ab（标记载荷损坏 → 回落通道 B）/ sess_ac（bad_index 400）/
    /// sess_ad（仅审批标记——隔离反差用）/ sess_ae（问题标记 + detect 命中文案——
    /// 问题标记压审批卡的最强隔离形态）/ sess_af（无标记——no_question 409）/
    /// sess_qadv / sess_qsub（阶段机 advance / 已在 Review submit **各自独占**——
    /// 守卫 id 立规：投递类用例不得共用裸 id）/
    /// sess_ai / sess_aj（Processing 无标记——通道 B 可用/已答反例）/
    /// sess_ak（**阶段机中途投递失败**：首错即停 + `failed:<e>` 审计独占——原为
    /// 批次乙「submit 首错即停」用例的夹具，本批重构时该用例被误删（复评 Important-2），
    /// 丁T5 复评已补回同语义覆盖并继续用本夹具）
    fn question_state_with_msgs(
        injector: std::sync::Arc<dyn crate::inject::engine::Injector>,
        message_source: Box<crate::remote::content::MessageSourceFn>,
    ) -> Arc<RemoteState> {
        question_state_full(injector, message_source, std::sync::Arc::new(|_, _| None))
    }

    /// question_state 第三变体（丁T5）：`screen_probe` 缝可注入（阶段机用例的脚本化
    /// 屏序列）。其余与会话清单同 [`question_state_with_msgs`]。
    fn question_state_full(
        injector: std::sync::Arc<dyn crate::inject::engine::Injector>,
        message_source: Box<crate::remote::content::MessageSourceFn>,
        screen_probe: std::sync::Arc<crate::remote::server::ScreenProbeFn>,
    ) -> Arc<RemoteState> {
        let sess = |id: &str, pid: u32, status: crate::session::SessionStatus| {
            inj_sess(id, crate::session::AgentType::Claude, pid, status)
        };
        let sessions = vec![
            sess("sess_u", 31, crate::session::SessionStatus::Waiting),
            sess("sess_v", 32, crate::session::SessionStatus::Waiting),
            sess("sess_w", 33, crate::session::SessionStatus::Waiting),
            sess("sess_x", 34, crate::session::SessionStatus::Waiting),
            sess("sess_y", 35, crate::session::SessionStatus::Waiting),
            sess("sess_z", 36, crate::session::SessionStatus::Waiting),
            sess("sess_aa", 37, crate::session::SessionStatus::Waiting),
            sess("sess_ab", 38, crate::session::SessionStatus::Waiting),
            {
                // opencode toggle 翻转校验独占会话（守卫 id 立规，2026-10-05）
                inj_sess(
                    "sess_ocflip",
                    crate::session::AgentType::OpenCode,
                    48,
                    crate::session::SessionStatus::Waiting,
                )
            },
            {
                // opencode 切题到达验证独占会话 ×2（守卫 id 立规，2026-10-05）
                inj_sess(
                    "sess_ocadv",
                    crate::session::AgentType::OpenCode,
                    49,
                    crate::session::SessionStatus::Waiting,
                )
            },
            {
                inj_sess(
                    "sess_ocadv2",
                    crate::session::AgentType::OpenCode,
                    50,
                    crate::session::SessionStatus::Waiting,
                )
            },
            sess("sess_ac", 39, crate::session::SessionStatus::Waiting),
            sess("sess_ad", 40, crate::session::SessionStatus::Waiting),
            // 守卫 id 立规补正（2026-10-07 存量红清理）：**问题投递**类用例各自独占 id。
            // 原「stage 机 advance」与「已在 Review submit」两条用例都借 sess_ad，而
            // INFLIGHT 守卫按**裸 id 字符串全局占用**（见 inject_state_with_probe 文档）
            // ⇒ 二者并行跑必有一条吃「投递进行中，请稍后重试」（实测并行 3/3 红、
            // 串行 3/3 绿）；sess_ad 归还给它的既定主人「仅审批标记——隔离反差用」。
            sess("sess_qadv", 26, crate::session::SessionStatus::Waiting),
            sess("sess_qsub", 27, crate::session::SessionStatus::Waiting),
            {
                // 最强隔离形态：问题标记 + last_message 恰为审批 marker 命中句——
                // 证明问题标记压审批卡不依赖 detect 未达
                let mut s = sess("sess_ae", 41, crate::session::SessionStatus::Waiting);
                s.last_message = Some(APPROVE_HIT_MSG.to_string());
                s
            },
            sess("sess_af", 42, crate::session::SessionStatus::Waiting),
            sess("sess_ai", 44, crate::session::SessionStatus::Processing),
            sess("sess_aj", 45, crate::session::SessionStatus::Processing),
            // 复评 Minor 1：submit 首错即停 + failed 审计独占会话（守卫 id 立规）
            sess("sess_ak", 46, crate::session::SessionStatus::Waiting),
            // 丁T1 回归锁独占会话（全测试集唯一 id，守卫 id 立规）：问题待决的**语义红**
            // ——状态链（codex request_user_input 配对 / opencode question 部件）推出
            // Waiting，但**没有**任何等待标记（这是本批新引入的形态）。last_message 为
            // 真实问答文本（2026-09-21 rollout 实录形态），**不含**任何审批 marker——
            // 锁「审批卡不得借红灯误出」
            {
                let mut s = inj_sess(
                    "sess_al",
                    crate::session::AgentType::Codex,
                    47,
                    crate::session::SessionStatus::Waiting,
                );
                s.last_message = Some("构建产物放在哪个目录？".to_string());
                s
            },
            {
                let mut s = inj_sess(
                    "sess_am",
                    crate::session::AgentType::OpenCode,
                    48,
                    crate::session::SessionStatus::Waiting,
                );
                s.last_message = Some("Which folder should hold build output?".to_string());
                s
            },
            // 2026-10-05 推广批 T8：kimi 能力位契约独占会话（multiFreeText=false——
            // 多选形态未定案，探测批 K）
            {
                let mut s = inj_sess(
                    "sess_ao",
                    crate::session::AgentType::Kimi,
                    49,
                    crate::session::SessionStatus::Waiting,
                );
                s.last_message = Some("Which fruits do you like?".to_string());
                s
            },
            // 2026-10-05 推广批 T9：sess_ad 守卫竞争根治——advance/submit 两测试
            // 迁到全测试集未占用的 sess_av/sess_aw（守卫 id 立规；pid 断言同步 53/54）
            sess("sess_av", 53, crate::session::SessionStatus::Waiting),
            sess("sess_aw", 54, crate::session::SessionStatus::Waiting),
            // 2026-10-05 推广批 T9：sess_ad 守卫竞争根治——advance/submit/审批标记
            // 三测试各得独占会话（守卫 id 立规；并行 POST 互抢 INFLIGHT 致偶发
            // 「投递进行中」假红，连续多轮全量命中后按立规根治；pid 顺延 50-52）
            // 丁T1 复评 F-2 独占会话（全测试集唯一 id）：**最强对照形态**——问题待决
            // 的语义红 + last_message **恰为审批 marker 命中句**（模型把问题写成审批
            // 措辞的自然形态）。这正是 F-2 要拦的场景：detect 纯文本命中会误出审批卡，
            // 唯一的拦截来自「尾部存在待决问答」判定（question_pending_red_* 用例）
            {
                let mut s = inj_sess(
                    "sess_an",
                    crate::session::AgentType::Codex,
                    49,
                    crate::session::SessionStatus::Waiting,
                );
                // codex 默认映射 marker 之一（DEFAULT_MAPPINGS_JSON）
                s.last_message = Some("Would you like to run the following command?".to_string());
                s
            },
            {
                let mut s = inj_sess(
                    "sess_ao",
                    crate::session::AgentType::OpenCode,
                    50,
                    crate::session::SessionStatus::Waiting,
                );
                s.last_message = Some("Would you like to run the following command?".to_string());
                s
            },
            // 丁T1 复评 F-3 独占会话（全测试集唯一 id）：走**真实 opencode reader**
            // （tempdir 内的 opencode.db）验证销卡信号——sess_ap 待决（应 available=true）、
            // sess_aq 已答（completed，应 available=false）。**必须是 OpenCode 类型**：
            // message_source 按 tool_id 派发到 opencode reader
            inj_sess(
                "sess_ap",
                crate::session::AgentType::OpenCode,
                51,
                crate::session::SessionStatus::Waiting,
            ),
            inj_sess(
                "sess_aq",
                crate::session::AgentType::OpenCode,
                52,
                crate::session::SessionStatus::Waiting,
            ),
            // 丁T1 复评 F2-2 独占会话（全测试集唯一 id）：**claude 假阳性反锁**——
            // 尾部有「AUQ 形态 tool-call 无 result」（评审实测的 claude 真实形态：
            // 0c41365d-… 的 AUQ 被纯文本作答、tool_result 永不落盘）+ last_message
            // 命中 claude 审批 marker。claude 有钩子问答标记通道，故**不叠加**尾部
            // 判据 → 审批必须照常可用（不被静默压制）
            {
                let mut s = inj_sess(
                    "sess_ar",
                    crate::session::AgentType::Claude,
                    53,
                    crate::session::SessionStatus::Waiting,
                );
                // claude 默认映射 marker 之一（DEFAULT_MAPPINGS_JSON）
                s.last_message = Some("Do you want to proceed?".to_string());
                s
            },
            // 2026-09-24 多题闸门改写独占会话（全测试集唯一 id，守卫 id 立规）：
            // **zcode**（不在多题交互族）——`question_answer_multi_questions_refused`
            // 的拒出手载体（claude 已于本日接入多题交互，原载体身份让位）
            inj_sess(
                "sess_bq",
                crate::session::AgentType::ZCode,
                60,
                crate::session::SessionStatus::Waiting,
            ),
            // ===== 丁T2 计划双卡族（问题 3/4）：sess_as..sess_ax =====
            // 全测试集唯一 id（守卫 id 立规）。**kimi** 四例（sess_au..sess_ax）与
            // **codex** 两例（sess_as/sess_at）：计划预期态是 codex/kimi 的计划确认
            // 类对话框专属门（见 remote/api.rs 的 plan_dialog_family）。
            //
            // sess_as：codex **Processing**（实机计划提案后 codex 不落 Waiting）+
            // 尾部计划提案 → 门放宽到预期态（问题 4 主用例）
            inj_sess(
                "sess_as",
                crate::session::AgentType::Codex,
                54,
                crate::session::SessionStatus::Processing,
            ),
            // sess_at：codex 同形但计划之后已有用户消息 → 预期态清除（反向锁）
            inj_sess(
                "sess_at",
                crate::session::AgentType::Codex,
                55,
                crate::session::SessionStatus::Processing,
            ),
            // sess_au：kimi 计划审批（Waiting——wire interaction.request 的红灯）→
            // 审批卡主用例；sess_av：kimi 计划后已有工具事件 → 预期态清除
            inj_sess(
                "sess_au",
                crate::session::AgentType::Kimi,
                56,
                crate::session::SessionStatus::Waiting,
            ),
            inj_sess(
                "sess_av",
                crate::session::AgentType::Kimi,
                57,
                crate::session::SessionStatus::Processing,
            ),
            // sess_aw：kimi 审批在场（尾部计划提案）→ 问答卡必须不可用（互斥主用例）
            // sess_ax：kimi 计划后已有工具事件（审批窗口关闭）→ 问答必须照常可用（反向锁）
            inj_sess(
                "sess_aw",
                crate::session::AgentType::Kimi,
                58,
                crate::session::SessionStatus::Waiting,
            ),
            inj_sess(
                "sess_ax",
                crate::session::AgentType::Kimi,
                59,
                crate::session::SessionStatus::Waiting,
            ),
            // 丁T2 多题只读扩面（sess_ay/sess_az）：codex 与 kimi 的多问题待决
            // （message_source 按 sid 分派，见 multi_question_readonly_covers_*）
            inj_sess(
                "sess_ay",
                crate::session::AgentType::Codex,
                60,
                crate::session::SessionStatus::Waiting,
            ),
            inj_sess(
                "sess_az",
                crate::session::AgentType::Kimi,
                61,
                crate::session::SessionStatus::Waiting,
            ),
            // 丁T2 kimi 降级态（sess_ba）：Waiting + 审批标记但**无计划预期态**
            // （带标记的 Write/command 审批）→ available=false + 提示条（无键可发）
            inj_sess(
                "sess_ba",
                crate::session::AgentType::Kimi,
                62,
                crate::session::SessionStatus::Waiting,
            ),
            // ===== 丁T2 复评修复族（F3-2/F3-3/F3-5）：sess_bb..sess_bf =====
            // 全测试集唯一 id（守卫 id 立规）。
            // sess_bb：codex **Idle**（真机计划提案后的状态）+ 尾部计划提案 → POST 门
            //   必须与 GET 同口径放行（F3-2 主用例）
            inj_sess(
                "sess_bb",
                crate::session::AgentType::Codex,
                63,
                crate::session::SessionStatus::Idle,
            ),
            // sess_bc：codex Idle + 尾部**非**计划（用户消息在前）→ POST 必须 409
            //   （反向锁：门放宽不得变成「Idle 即放行」）
            inj_sess(
                "sess_bc",
                crate::session::AgentType::Codex,
                64,
                crate::session::SessionStatus::Idle,
            ),
            // sess_bd：claude Waiting + 尾部计划（ExitPlanMode 升格产物）→ 审批卡必须
            //   带 plan 正文（F3-3 回归锁——ed1a868 起静默失效的修复）
            inj_sess(
                "sess_bd",
                crate::session::AgentType::Claude,
                65,
                crate::session::SessionStatus::Waiting,
            ),
            // sess_be：kimi Waiting + 尾部计划 → 审批卡 `plan` 必须 **null**（F3-4 收口）
            inj_sess(
                "sess_be",
                crate::session::AgentType::Kimi,
                66,
                crate::session::SessionStatus::Waiting,
            ),
            // sess_bf：kimi Waiting + 尾部**只有孤立 plan-file**（无正文卡）→ 问答卡
            //   必须**仍可用**（F3-5 反锁：孤立文件卡不得压掉问答卡）
            inj_sess(
                "sess_bf",
                crate::session::AgentType::Kimi,
                67,
                crate::session::SessionStatus::Waiting,
            ),
            // sess_bg：codex Idle + 尾部计划提案 —— **N1 用例独占**（守卫 id 立规：
            //   N1 的 POST 遍历会成功投递吗？不会——预期态一律 404，不出手；但为
            //   避免与 F3-2 用例共享 id 时 in-flight 守卫串键，仍占唯一 id）
            inj_sess(
                "sess_bg",
                crate::session::AgentType::Codex,
                68,
                crate::session::SessionStatus::Idle,
            ),
            // sess_bh：claude Waiting（标记路径）—— **N1 反向锁独占**（该用例会真投递，
            //   必须独占 id：INFLIGHT 按裸 id 字符串全局占用，跨用例撞 id 即串键）
            inj_sess(
                "sess_bh",
                crate::session::AgentType::Claude,
                69,
                crate::session::SessionStatus::Waiting,
            ),
            // ===== N3 短路序计数族（sess_bi..sess_bk）=====
            // sess_bi：codex **Waiting** + 计划族 → 门由状态满足（零读页臂）
            inj_sess(
                "sess_bi",
                crate::session::AgentType::Codex,
                70,
                crate::session::SessionStatus::Waiting,
            ),
            // sess_bj：codex **Idle** + 审批标记（由用例播种）→ 门由标记满足（零读页臂）
            inj_sess(
                "sess_bj",
                crate::session::AgentType::Codex,
                71,
                crate::session::SessionStatus::Idle,
            ),
            // sess_bk：**claude** Idle + 尾部计划 → 族收窄（零读页臂，T1 零额外 IO 口径）
            inj_sess(
                "sess_bk",
                crate::session::AgentType::Claude,
                72,
                crate::session::SessionStatus::Idle,
            ),
            // ===== 丁T5 阶段机族（sess_t5a..sess_t5h）=====
            // **守卫 id 立规**：阶段机用例会真投递，INFLIGHT 按裸 id 全局占用——
            // 每个 POST 用例必须独占一个 id（与批次丙 sess_u..sess_bk 全段互异）。
            // 全 claude Waiting（阶段机只对 claude 放行）。
            sess("sess_t5a", 84, crate::session::SessionStatus::Waiting),
            sess("sess_t5b", 85, crate::session::SessionStatus::Waiting),
            sess("sess_t5c", 86, crate::session::SessionStatus::Waiting),
            sess("sess_t5d", 87, crate::session::SessionStatus::Waiting),
            sess("sess_t5e", 88, crate::session::SessionStatus::Waiting),
            sess("sess_t5f", 89, crate::session::SessionStatus::Waiting),
            sess("sess_t5g", 90, crate::session::SessionStatus::Waiting),
            sess("sess_t5h", 91, crate::session::SessionStatus::Waiting),
            // 工具面用例（非 claude 的拒绝路径不走阶段机，但同样要独占 id）
            inj_sess(
                "sess_t5i",
                crate::session::AgentType::Codex,
                92,
                crate::session::SessionStatus::Waiting,
            ),
            inj_sess(
                "sess_t5j",
                crate::session::AgentType::OpenCode,
                93,
                crate::session::SessionStatus::Waiting,
            ),
            inj_sess(
                "sess_t5k",
                crate::session::AgentType::Kimi,
                94,
                crate::session::SessionStatus::Waiting,
            ),
        ];
        Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new({
                let sessions = sessions.clone();
                move || crate::session::SessionsResponse {
                    sessions: sessions.clone(),
                    total_count: sessions.len(),
                    waiting_count: 0,
                }
            }),
            fresh_session_source: Box::new(move || crate::session::SessionsResponse {
                sessions: sessions.clone(),
                total_count: sessions.len(),
                waiting_count: 0,
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector,
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            // C6：create 缝束缺省 stub（任务簿+发现/pid/工具探测/步距缝），仅
            // session-create 用例就地覆盖
            create_hub: create_hub_stub(),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            // 丁T3：本组测试的对话框在场探针缺省「无法判定」（None）——控制类注入
            // 照常投递；「在场即拒」的用例就地建 state 覆盖为假体（见 mode_switch_* 用例）
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe,
            host_source: Box::new(|| serde_json::Value::Null),
            message_source,
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: std::sync::Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            desktop_language: Default::default(),
            // 任务 8：OpenCode 原生交互中枢——测试禁用默认（惰性容器，零 IO；本组用例不触原生路由）
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
        })
    }

    /// 问答可用性（通道 A 标记路径）：sess_u 播种问题标记（探测档案单选夹具）→
    /// 200 available=true + source="mark" + questions 结构（header/question/
    /// multiSelect/options[{label,description}]）+ **无 key 字段**（键位不外泄给 UI）+
    /// gate：无 cookie → 403。
    #[tokio::test]
    async fn question_options_available_via_mark() {
        let fake = FakeInjector::ok();
        let state = question_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        state.store.with(|conn| {
            crate::database::dao::question_wait::mark(
                conn,
                "claude",
                "sess_u",
                1_000,
                "等待回答",
                Some(Q_SINGLE_PAYLOAD),
            )
        });
        let app = router(state.clone());
        // 无 cookie → 403（nest 内层 gate 结构性覆盖新端点）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=sess_u",
                None,
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "问答端点必须过 gate");
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=sess_u",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(
            r.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store"),
            "问答可用性是门禁下私有数据，禁止中间层缓存"
        );
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], true);
        assert_eq!(v["source"], "mark");
        let qs = v["questions"].as_array().expect("questions 应为数组");
        assert_eq!(qs.len(), 1, "探测档案单选夹具 = 单问题");
        assert_eq!(qs[0]["header"], "Next step");
        assert_eq!(
            qs[0]["question"],
            "This is a demo question — what would you like to do next?"
        );
        assert_eq!(qs[0]["multiSelect"], false);
        let opts = qs[0]["options"].as_array().unwrap();
        assert_eq!(opts.len(), 3);
        assert_eq!(opts[0]["label"], "Tool demo");
        assert_eq!(opts[0]["description"], "Explain how AskUserQuestion works.");
        assert_eq!(opts[2]["label"], "Nothing yet");
        assert!(
            fake.recorded_keys().is_empty() && fake.recorded().is_empty(),
            "查询端点不得触发任何注入"
        );
    }

    /// 问答应答（单选 select）：sess_v → 200 key_sent + FakeInjector 收到 (pid=32, "2")
    /// 恰一键（**无回车无 Esc**——探测 K1/K2：数字直接提交，后补 Esc 中断模型回合）+
    /// 审计 action=answer result=ok content=select#2。
    #[tokio::test]
    async fn question_answer_select_sends_digit() {
        // 2026-10-03：select 走前置焦点守卫编排（ClaudeSelect）→ 需要屏读缝——
        // stage_rig 脚本屏（焦点在选项行 → 守卫不触发，键序与旧断言一致）
        let (state, fake, _script) = stage_rig(
            vec![
                screen_fixtures::multi_option_focus(),
                screen_fixtures::multi_option_focus(),
            ],
            false,
        );
        state.store.with(|conn| {
            crate::database::dao::question_wait::mark(
                conn,
                "claude",
                "sess_v",
                1_000,
                "等待回答",
                Some(Q_SINGLE_PAYLOAD),
            )
        });
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_v","action":"select","index":1}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(
            r.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store"),
            "问答应答回执是门禁下私有数据，禁止中间层缓存"
        );
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"key_sent\""),
            "单选 select 应回执 key_sent：{body}"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(32u32, "2".to_string())],
            "select#2 = 单个数字键（无回车无 Esc，探测 K1/K2 定案）：{:?}",
            fake.recorded_keys()
        );
        assert!(fake.recorded().is_empty(), "问答走按键通道，不走文本注入");
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits.len(), 1);
        assert_eq!(
            audits[0].action, "answer",
            "问答审计 action=answer（词表追加）"
        );
        assert_eq!(audits[0].result, "ok");
        assert_eq!(audits[0].channel, "fake");
        assert_eq!(audits[0].session_id, "sess_v");
        assert_eq!(
            audits[0].summary, "select#2::select",
            "摘要 = 动作#UI编号（从 1 起）"
        );
    }

    /// **2026-09-24 改写**（原「toggle = 单数字」锁被用户实机推翻——claude 2.1.278
    /// 多选屏数字无反应）：toggle 走闭环切勾阶段机（屏读定位 → 空格 → 屏读校验翻转）。
    /// 切勾闭环（**2026-10-03 数字直选自适应**）：Unknown 首探 → 数字 "1" → 屏读
    /// 核验翻转成功 → 记 Supported。断言：键序 = `["1"]`（数字直发，零走位零空格）；
    /// 回执 key_sent + done + checked:true + verified:true + stage toggle-row。
    /// 还原动作：把 toggle 编排的数字探测段删掉 → 键序断言先红（出现 "space"）。
    #[tokio::test]
    async fn question_answer_toggle_sends_digit() {
        let (state, fake, _script) = stage_rig(
            vec![
                screen_fixtures::multi_option_focus(),
                screen_fixtures::multi_option_focus_checked(),
            ],
            false,
        );
        mark_question(&state, "claude", "sess_w", Q_MULTI_PAYLOAD);
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_w","action":"toggle","index":0}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"key_sent\"")
                && body.contains("\"done\":true")
                && body.contains("\"checked\":true")
                && body.contains("\"verified\":true")
                && body.contains("\"stage\":\"toggle-row\""),
            "切勾闭环回执 = key_sent + done + checked + verified + stage：{body}"
        );
        // **屏读快照**（2026-10-03 屏读为准）：回执带切勾后整屏快照——TS 行内容
        // 随回执回传（夹具 TS 行 = "4. [ ] Type something" → freeTextPresent:true）
        assert!(
            body.contains("\"screen\":{") && body.contains("\"freeTextPresent\":true"),
            "回执必须携带屏读快照：{body}"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(33u32, "1".to_string())],
            "toggle#1 = 数字直发（探测翻转成功 → Supported）：{:?}",
            fake.recorded_keys()
        );
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].action, "answer");
        assert_eq!(audits[0].summary, "toggle#1::toggle-row");
        assert_eq!(audits[0].result, "ok");
    }

    /// 切勾中止（端点级）：空格发出但勾选态未翻转（版本不消费该形态）——两屏相同。
    /// 断言：回执 failed + aborted + stage toggle-row + 点名「翻转」；审计
    /// `aborted:toggle-row`。还原动作：把核验段删掉 → 键序断言仍过但回执变 key_sent
    /// （谎报成功）→ 第一句断言先红。
    #[tokio::test]
    async fn question_toggle_aborts_when_flip_not_seen() {
        let (state, fake, _script) = stage_rig(
            vec![
                screen_fixtures::multi_option_focus(),
                screen_fixtures::multi_option_focus(),
            ],
            false,
        );
        // 能力预置 Unsupported（per-state 表；评审实施修正）：数字探测不参与，
        // 本用例专测「空格翻转未见过 → 中止」的走位路径
        let ver = crate::inject::approve::cached_cli_version("claude").unwrap_or_default();
        crate::inject::capability::set_digit_toggle_in(
            &state.capability_table,
            "claude",
            &ver, // 与调用侧同源 key（cached_cli_version）
            crate::inject::capability::DigitToggle::Unsupported,
        );
        mark_question(&state, "claude", "sess_af", Q_MULTI_PAYLOAD);
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_af","action":"toggle","index":0}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"failed\"")
                && body.contains("\"aborted\":true")
                && body.contains("\"stage\":\"toggle-row\"")
                && body.contains("翻转"),
            "未翻转必须中止且报清原因：{body}"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(42u32, "space".to_string())],
            "只发过空格（Unsupported 预置 = 零探测；无后续键）：{:?}",
            fake.recorded_keys()
        );
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].result, "aborted:toggle-row");
    }

    // ==== 丁T5：提交与自由作答的**阶段机端点用例** ====
    //
    // 阶段机要「每段屏读复核」，而真实屏读需要 conhost（CI 恒 None）→ 经
    // `RemoteState.screen_probe` 缝注入**脚本化屏序列**：每一屏都是**真机屏幕原文**
    // （2026-09-21 探测档案 `C-s8-*` / `C-s7-*` 逐字），序列按「按键会重绘」的时序
    // 推进。于是「段推进 / 段中止 / 回执三态」全部在门禁里可断言。
    //
    // **推进纪律**：屏序列由**假注入器**推（每次 `locate_and_send_key_spec` /
    // `locate_and_inject_spec` 调用推一格）——这模拟生产的时序（按键 → TUI 重绘），
    // 而屏读缝本身**只读当前屏**（不推进）。两者分开才能在测试里表达「按键被吞」
    // （发了键但屏不变）这类形态：那时把两次注入映射到同一屏即可。
    mod stage_screen {
        use std::sync::{Arc, Mutex};

        /// 屏序列 + 推进计数（按键推一格）。`Arc` 便于注入到假注入器与屏读缝两处。
        pub struct Script {
            pub screens: Vec<Vec<String>>,
            pub pos: Mutex<usize>,
        }

        impl Script {
            pub fn new(screens: Vec<Vec<String>>) -> Arc<Self> {
                Arc::new(Self {
                    screens,
                    pos: Mutex::new(0),
                })
            }
            /// 当前屏（不推进）；序列为空 → None（= 读不到屏）
            pub fn current(&self) -> Option<Vec<String>> {
                let p = *self.pos.lock().unwrap();
                self.screens
                    .get(p.min(self.screens.len().saturating_sub(1)))
                    .cloned()
            }
            /// 按键 → TUI 重绘（推一格；到末屏则停——生产侧「屏不再变」）
            pub fn advance(&self) {
                let mut p = self.pos.lock().unwrap();
                if *p + 1 < self.screens.len() {
                    *p += 1;
                }
            }
            /// 屏读缝：只读当前屏（`None` = 读不到屏）
            pub fn probe(self: &Arc<Self>) -> Arc<crate::remote::server::ScreenProbeFn> {
                let me = self.clone();
                Arc::new(move |_sid: &str, _pid: u32| me.current())
            }
        }
    }

    /// 推屏的假注入器（在既有 [`FakeInjector`] 的记账之外，把每次注入映射成一次重绘）。
    /// 直接复用 `FakeInjector` + 一个 `Script`：本包装只做「转发 + 推进」。
    struct AdvancingInjector {
        inner: Arc<FakeInjector>,
        script: Arc<stage_screen::Script>,
        /// 失败开关（透传给内层；本包装只需知道「是否推进」——失败时不推进，因为
        /// 没送到终端就不会重绘）
        failing: bool,
    }

    impl crate::inject::engine::Injector for AdvancingInjector {
        fn name(&self) -> &'static str {
            self.inner.name()
        }
        fn locate_and_inject(&self, pid: u32, text: &str) -> Result<(), String> {
            let r = self.inner.locate_and_inject(pid, text);
            if r.is_ok() && !self.failing {
                self.script.advance();
            }
            r
        }
        fn locate_and_send_key_inner(&self, pid: u32, key: &str) -> Result<(), String> {
            let r = self.inner.locate_and_send_key(pid, key);
            if r.is_ok() && !self.failing {
                self.script.advance();
            }
            r
        }
        fn locate_and_send_key_spec(
            &self,
            pid: u32,
            key: &str,
            spec: &crate::inject::families::FamilySpec,
        ) -> Result<(), String> {
            let r = self.inner.locate_and_send_key_spec(pid, key, spec);
            if r.is_ok() && !self.failing {
                self.script.advance();
            }
            r
        }
        fn locate_and_inject_spec(
            &self,
            pid: u32,
            text: &str,
            spec: &crate::inject::families::FamilySpec,
        ) -> Result<(), String> {
            let r = self.inner.locate_and_inject_spec(pid, text, spec);
            if r.is_ok() && !self.failing {
                self.script.advance();
            }
            r
        }
    }

    /// 阶段机用例的 state：`question_state_full` + 脚本化屏读缝（会话清单同）。
    fn question_state_scripted(
        injector: Arc<dyn crate::inject::engine::Injector>,
        script: Arc<stage_screen::Script>,
    ) -> Arc<RemoteState> {
        question_state_full(
            injector,
            Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            script.probe(),
        )
    }

    /// 阶段机用例的真机屏幕夹具（探测档案 2026-09-21 原文，逐字；与
    /// `inject::question::tests` 的同名夹具同源——两处都是「一份原文两处引用」，
    /// 端点侧需要独立可用的副本，否则测试模块间要提权互引）。
    mod screen_fixtures {
        fn lines(v: &[&str]) -> Vec<String> {
            v.iter().map(|s| s.to_string()).collect()
        }
        /// `C-s8-cursor-submit-20260921-015844.png`（焦点在 Submit 行）
        pub fn submit_focused() -> Vec<String> {
            lines(&[
                " ← ☒ Favorite fruits  ✔Submit  →",
                "",
                " Which fruits are your favorites? (Select all that apply)",
                "",
                " 1. [✓] Apple",
                " A sweet, crisp fruit available in many varieties.",
                " 2. [ ] Banana",
                " A soft, tropical fruit rich in potassium.",
                " 3. [ ] Peach",
                " A juicy summer fruit with a stone pit.",
                " 4. [ ] Type something",
                " ❯   Submit",
                " 5. Chat about this",
                "",
                " Enter to select · ↑/ to navigate · Esc to cancel",
            ])
        }
        /// `C-s8-submitted-20260921-015906.png`（Review 确认屏）
        pub fn review() -> Vec<String> {
            lines(&[
                " ← ☒ Favorite fruits  ✔Submit  →",
                "",
                " Review your answers",
                "",
                " ● Which fruits are your favorites? (Select all that apply)",
                " → Banana, Apple",
                "",
                " Ready to submit your answers?",
                "",
                " 1. Submit answers",
                " 2. Cancel",
            ])
        }
        /// `C-s8-final-20260921-015941.png`（终态）
        pub fn answered() -> Vec<String> {
            lines(&[
                " ● User answered Claude's questions:)",
                " L  • Which fruits are your favorites? (Select all that apply) → Banana, Apple",
                "",
                " Thought for 2s (ctrl+o to expand)",
            ])
        }
        /// `C-s8-digit1-checked-20260921-015738.png` 形态（焦点在首选项行、未勾）
        pub fn multi_option_focus() -> Vec<String> {
            lines(&[
                " ← ☒ Favorite fruits  ✔Submit  →",
                "",
                " Which fruits are your favorites? (Select all that apply)",
                "",
                " ❯ 1. [ ] Apple",
                " A sweet, crisp fruit available in many varieties.",
                " 2. [ ] Banana",
                " A soft, tropical fruit rich in potassium.",
                " 3. [ ] Peach",
                " A juicy summer fruit with a stone pit.",
                " 4. [ ] Type something",
                "    Submit",
                " 5. Chat about this",
                "",
                " Enter to select · ↑/ to navigate · Esc to cancel",
            ])
        }
        /// 同屏但首项已勾（空格生效后的重绘形态）
        pub fn multi_option_focus_checked() -> Vec<String> {
            lines(&[
                " ← ☒ Favorite fruits  ✔Submit  →",
                "",
                " Which fruits are your favorites? (Select all that apply)",
                "",
                " ❯ 1. [✓] Apple",
                " A sweet, crisp fruit available in many varieties.",
                " 2. [ ] Banana",
                " A soft, tropical fruit rich in potassium.",
                " 3. [ ] Peach",
                " A juicy summer fruit with a stone pit.",
                " 4. [ ] Type something",
                "    Submit",
                " 5. Chat about this",
                "",
                " Enter to select · ↑/ to navigate · Esc to cancel",
            ])
        }
        /// 普通输出屏（无任何阶段锚）
        pub fn plain() -> Vec<String> {
            lines(&["  some output", " > "])
        }
        /// `C-s7-q-ui-20260921-015440.png`（单选自由作答屏）
        pub fn free_row() -> Vec<String> {
            lines(&[
                " ☐ Preferred drink",
                "",
                " Which drink do you prefer?",
                "",
                " 1. Coffee",
                " 2. Tea",
                " 3. Type something.",
                "",
                " 4. Chat about this",
            ])
        }
        /// 焦点已落在自由作答行（`C-s7-text-in-input-*` 形态）
        pub fn free_row_focused() -> Vec<String> {
            lines(&[
                " ☐ Preferred drink",
                "",
                " Which drink do you prefer?",
                "",
                " 1. Coffee",
                " 2. Tea",
                " ❯ 3. Type something.",
                "",
                " 4. Chat about this",
            ])
        }
    }

    /// 阶段机用例的**装配**：脚本屏序列 + 推屏假注入器 + 注入缝的 state + 已配对设备。
    /// 返回 `(state, fake, script)`——`fake` 用于断言「实际发了哪些键/哪些文本」。
    fn stage_rig(
        screens: Vec<Vec<String>>,
        failing: bool,
    ) -> (
        Arc<RemoteState>,
        Arc<FakeInjector>,
        Arc<stage_screen::Script>,
    ) {
        let script = stage_screen::Script::new(screens);
        let inner = if failing {
            FakeInjector::failing("注入通道拒绝")
        } else {
            FakeInjector::ok()
        };
        let adv = Arc::new(AdvancingInjector {
            inner: inner.clone(),
            script: script.clone(),
            failing,
        });
        let state = question_state_scripted(adv, script.clone());
        persist_named_device(&state, "mm", "测试设备");
        (state, inner, script)
    }

    /// 播种问题标记（阶段机用例的公共前置；`sid` 由各用例独占——守卫 id 立规）。
    fn mark_question(state: &Arc<RemoteState>, tool: &str, sid: &str, payload: &str) {
        state.store.with(|conn| {
            crate::database::dao::question_wait::mark(
                conn,
                tool,
                sid,
                1_000,
                "等待回答",
                Some(payload),
            )
        });
    }

    /// **丁T5 端到端①（多选提交 happy path）**：提交屏（焦点已在 Submit 行）→ 回车 →
    /// Review 屏 → 抄屏上编号 '1' → 终态屏。
    ///
    /// 断言：键序 = `[enter, "1"]`（**零 down**——焦点本就在提交行）；回执带
    /// `done:true` + `verified:true`（屏读确认了终态）；审计摘要 = `submit::receipt`
    /// （段名进摘要）。还原动作：把 `run_submit_stages` 换回批次丙的盲发序列
    /// （down×4 + enter + '1'）→ 第一句键序断言先红。
    #[tokio::test]
    async fn question_submit_stage_machine_happy_path() {
        let (state, fake, _script) = stage_rig(
            vec![
                screen_fixtures::submit_focused(),
                screen_fixtures::review(),
                screen_fixtures::answered(),
            ],
            false,
        );
        mark_question(&state, "claude", "sess_t5a", Q_MULTI_PAYLOAD);
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_t5a","action":"submit"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"key_sent\"")
                && body.contains("\"done\":true")
                && body.contains("\"verified\":true"),
            "闭环走完的回执 = key_sent + done + verified=true：{body}"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(84u32, "enter".to_string()), (84u32, "1".to_string())],
            "键序 = [enter, '1']（焦点已在 Submit 行 → 零走位；确认键抄自 Review 屏）：{:?}",
            fake.recorded_keys()
        );
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].action, "answer");
        assert_eq!(
            audits[0].summary, "submit::receipt",
            "审计摘要带段名（走完的段 = receipt）"
        );
        assert_eq!(audits[0].result, "ok");
    }

    /// **丁T5 端到端②（提交路径中止：未见 Review 屏）**——问题 7 的正解。
    ///
    /// 脚本：提交屏 → 回车后屏不变（Review 屏未出现，轮询窗尽）。断言：发了 enter、
    /// **没发任何数字**；回执 `status:"failed"` + `aborted:true` + `stage:"review"`
    /// + 中文 error（用户可读）；审计 result = `aborted:review`。
    /// 还原动作：把 Review 段改回「不等屏读直接发 '1'」→ 第二句键序断言先红。
    #[tokio::test]
    async fn question_submit_stage_machine_aborts_when_review_absent() {
        // 两屏都是提交屏：回车推进到第二屏（还是提交屏）→ Review 轮询窗尽
        let (state, fake, _script) = stage_rig(
            vec![
                screen_fixtures::submit_focused(),
                screen_fixtures::submit_focused(),
            ],
            false,
        );
        mark_question(&state, "claude", "sess_t5b", Q_MULTI_PAYLOAD);
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_t5b","action":"submit"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "中止走 200 failed 槽（可重试语义）");
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"failed\"")
                && body.contains("\"aborted\":true")
                && body.contains("\"stage\":\"review\""),
            "中止回执须可程序分诊到段（failed+aborted+stage）：{body}"
        );
        assert!(
            body.contains("Review 确认屏"),
            "error 文案须点名缺什么（用户可读）：{body}"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(85u32, "enter".to_string())],
            "**绝不发确认数字**（Review 屏不在场）：{:?}",
            fake.recorded_keys()
        );
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].action, "answer");
        assert_eq!(audits[0].summary, "submit::review", "段名进审计摘要");
        assert_eq!(audits[0].result, "aborted:review");
    }

    /// **丁T5 端到端③（走位失败中止）**：屏上只有提交屏但**焦点在选项行**（每次 ↓
    /// 后屏不变 = 终端吞键）→ 走位上限耗尽 → 中止且**不发回车**。
    ///
    /// 断言：键全是 `down`（一个不落都是走位键）、**没有 enter**；`stage:"submit-row"`。
    /// 还原动作：删掉走位复核（发满就回车）→ 第二句断言先红。
    #[tokio::test]
    async fn question_submit_stage_machine_aborts_when_walk_stalls() {
        // 焦点永在选项行（屏不推进 → 每次读都是同一屏）
        let mut stuck = screen_fixtures::submit_focused();
        for l in stuck.iter_mut() {
            if l.contains("❯   Submit") {
                *l = "    Submit".to_string(); // 提交行在场但无焦点标记
            }
            if l.contains("1. [✓] Apple") {
                *l = format!(" ❯{l}");
            }
        }
        let (state, fake, _script) = stage_rig(vec![stuck], false);
        mark_question(&state, "claude", "sess_t5c", Q_MULTI_PAYLOAD);
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_t5c","action":"submit"}"#),
            ))
            .await
            .unwrap();
        let body = body_string(r).await;
        assert!(
            body.contains("\"stage\":\"submit-row\"") && body.contains("\"aborted\":true"),
            "走位失败的中止段 = submit-row：{body}"
        );
        let keys = fake.recorded_keys();
        assert!(
            !keys.iter().any(|(_, k)| k == "enter"),
            "走位未到位 ⇒ **绝不发回车**：{keys:?}"
        );
        assert!(
            keys.iter().all(|(_, k)| k == "down") && !keys.is_empty(),
            "只发过走位键（且确实发过——上限 3+2=5 次）：{keys:?}"
        );
    }

    /// **丁T5 端到端④（终态回执未见 → 不谎报完成）**：闭环走完（提交屏 → Review →
    /// 确认已发），但终态屏读窗内只有普通输出 → `verified:false`（**仍是 key_sent +
    /// done**——键确实发出去了，事实是「投递完成、未见回执」）。
    ///
    /// 还原动作：把 `StageDone` 的 verified 改成恒 true → 第一句断言先红。
    #[tokio::test]
    async fn question_submit_stage_machine_receipt_unseen_not_lied() {
        let (state, fake, _script) = stage_rig(
            vec![
                screen_fixtures::submit_focused(),
                screen_fixtures::review(),
                screen_fixtures::plain(),
            ],
            false,
        );
        mark_question(&state, "claude", "sess_t5d", Q_MULTI_PAYLOAD);
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_t5d","action":"submit"}"#),
            ))
            .await
            .unwrap();
        let body = body_string(r).await;
        assert!(
            body.contains("\"done\":true") && body.contains("\"verified\":false"),
            "闭环走完但未见终态回执 = done:true + verified:false（不谎报）：{body}"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(87u32, "enter".to_string()), (87u32, "1".to_string())]
        );
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(
            audits[0].result, "ok:receipt-unseen",
            "审计如实记「已投递但未核验到回执」"
        );
    }

    /// **丁T5 复评 F6-2（恢复既有覆盖）：阶段机中途投递失败 = 「投递失败」而非「中止」**。
    ///
    /// 覆盖两条既有断言（父提交 `b92a658` 的
    /// `question_answer_submit_first_error_stops_sequence_and_audits_failed` 锁的是
    /// 同一件事，本批重构时被误删——复评 Important-2）：
    /// ① **首错即停**：走位段第一个 `down` 就 Err → **后续键一个都不再投**；
    /// ② 回执/审计语义：`status:"failed"` **不带** `aborted`（投递失败 ≠ 阶段判据中止），
    ///    审计 `failed:<e>` 前缀口径逐字同批次丙。
    ///
    /// 用 `stage_rig(..., failing=true)`——该参数此前从未被传过 `true`（复评指出为
    /// 死参数），本用例是它唯一的消费者。
    /// 还原动作：把 `StageAbortKind::Delivery` 并回 `Screen`（回执变
    /// `aborted:true`）→ 第二句断言先红；去掉首错即停（继续投后续键）→ 第一句先红。
    #[tokio::test]
    async fn question_submit_stage_machine_delivery_failure_stops_and_audits_failed() {
        // 提交屏（焦点在选项行）→ 需要一个 down 才到位 → 第一个 down 即失败
        let mut stuck = screen_fixtures::submit_focused();
        for l in stuck.iter_mut() {
            if l.contains("❯   Submit") {
                *l = "    Submit".to_string();
            }
            if l.contains("1. [✓] Apple") {
                *l = format!(" ❯{l}");
            }
        }
        let (state, fake, _script) = stage_rig(vec![stuck], true); // failing=true
        state.store.with(|conn| {
            crate::database::dao::question_wait::mark(
                conn,
                "claude",
                "sess_ak",
                1_000,
                "等待回答",
                Some(Q_MULTI_PAYLOAD),
            )
        });
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_ak","action":"submit"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "投递失败走 200 failed 槽（可重试）");
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"failed\"") && body.contains("注入通道拒绝"),
            "投递失败须 200 failed 并透传错误文案：{body}"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(46u32, "down".to_string())],
            "**首错即停**：走位第一个 down 即 Err，恰一条、后续键不再出手：{:?}",
            fake.recorded_keys()
        );
        assert!(
            !body.contains("\"aborted\""),
            "投递失败**不得**报成阶段中止（aborted 是「屏上形态不符」的语义，两者用户动作不同）：{body}"
        );
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].action, "answer");
        assert_eq!(
            audits[0].result, "failed:INJECT_DELIVERY_FAIL: 方向键 down 投递失败（注入通道拒绝）",
            "审计 result = failed:错误文案（与批次丙同前缀口径；2026-09-24 走位方向感知后文案带键名）"
        );
        assert_eq!(audits[0].summary, "submit", "投递失败不追加段名");
        assert_eq!(audits[0].session_id, "sess_ak");
    }

    /// **丁T5 端到端⑤（读屏不可用 → 零投递中止）**：`screen_probe` 恒 `None`
    /// （非 Windows / 屏读失败）→ 第 1 段就中止，**零按键**。这是安全面：读不到屏
    /// 就绝不猜着发键。
    /// 还原动作：把第 1 段的屏读检查删掉（默认形态成立）→ 本用例先红（会发 enter）。
    #[tokio::test]
    async fn question_submit_stage_machine_aborts_with_zero_keys_when_screen_unavailable() {
        let (state, fake, _script) = stage_rig(vec![], false); // 空序列 → 恒 None
        mark_question(&state, "claude", "sess_t5e", Q_MULTI_PAYLOAD);
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_t5e","action":"submit"}"#),
            ))
            .await
            .unwrap();
        let body = body_string(r).await;
        assert!(
            body.contains("\"aborted\":true") && body.contains("\"stage\":\"submit-row\""),
            "读不到屏的中止段 = submit-row：{body}"
        );
        assert!(
            fake.recorded_keys().is_empty() && fake.recorded().is_empty(),
            "读不到屏 ⇒ 零投递（一个键都不猜）：keys={:?} texts={:?}",
            fake.recorded_keys(),
            fake.recorded()
        );
    }

    /// **丁T5 端到端⑥（自由作答 happy path，裁3 安全面）**：单选屏 → 定位 `Type
    /// something`（屏上编号 3）→ 文本（**字符通道**）→ 回车 → 终态。
    ///
    /// 断言：键通道 = `['3', 'enter']`（**无 Esc 无第二数字**）；文本通道恰好一次且
    /// 内容 = 用户文本、**不带** `[mobile]` 签名；回执 `done:true` +
    /// `verified:true`；审计摘要 = `freeText::free-text`（**不含正文**）。
    /// 还原动作：把文本改走 `locate_and_send_key_spec`（键通道）→ 第二句断言先红。
    #[tokio::test]
    async fn question_free_text_stage_happy_path_sends_text_via_text_channel() {
        let (state, fake, _script) = stage_rig(
            vec![
                screen_fixtures::free_row(),
                screen_fixtures::free_row_focused(),
                screen_fixtures::free_row_focused(),
                screen_fixtures::answered(),
            ],
            false,
        );
        mark_question(&state, "claude", "sess_t5f", Q_SINGLE_PAYLOAD);
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_t5f","action":"freeText","text":"green tea please"}"#),
            ))
            .await
            .unwrap();
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"key_sent\"")
                && body.contains("\"done\":true")
                && body.contains("\"verified\":true"),
            "自由作答闭环回执：{body}"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(89u32, "3".to_string()), (89u32, "enter".to_string())],
            "键通道 = [定位数字(屏上编号 3), 提交回车]——**无 Esc 无第二数字**：{:?}",
            fake.recorded_keys()
        );
        assert_eq!(
            fake.recorded(),
            vec![(89u32, "green tea please".to_string())],
            "文本恰一次、走字符通道、**不带 [mobile] 签名**：{:?}",
            fake.recorded()
        );
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].action, "answer");
        assert_eq!(audits[0].summary, "freeText::free-text");
        assert!(
            !audits[0].summary.contains("green"),
            "审计摘要**不得承载用户正文**：{}",
            audits[0].summary
        );
    }

    /// **丁T5 端到端⑦（自由作答文本归一）**：换行/控制字符经 `normalize_newlines`
    /// 后的形态进字符通道（**不含裸换行 / 控制字符**——注入通道安全面）。
    /// 还原动作：把归一那行删掉（直接投原文）→ 断言先红（文本里会出现裸换行）。
    #[tokio::test]
    async fn question_free_text_text_is_normalized_before_injection() {
        let (state, fake, _script) = stage_rig(
            vec![
                screen_fixtures::free_row(),
                screen_fixtures::free_row_focused(),
                screen_fixtures::free_row_focused(),
                screen_fixtures::answered(),
            ],
            false,
        );
        mark_question(&state, "claude", "sess_t5g", Q_SINGLE_PAYLOAD);
        let app = router(state.clone());
        // JSON 里的 \n 是**真换行**（JSON 转义），\u001b 是真 ESC
        let payload =
            r#"{"sessionId":"sess_t5g","action":"freeText","text":"第一行\n第二行\u001b[31m"}"#;
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(payload),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let texts = fake.recorded();
        assert_eq!(texts.len(), 1, "文本恰一次：{texts:?}");
        let sent = &texts[0].1;
        assert!(
            sent.contains("第一行\\n第二行") && sent.ends_with("[31m"),
            "换行 → 字面 \\n、ESC 剥除（归一）：{sent:?}"
        );
        assert!(
            !sent.chars().any(|c| (c as u32) <= 0x1F),
            "注入文本零 C0 残留（通道安全面）：{sent:?}"
        );
        assert!(
            !sent.contains("[mobile"),
            "作答文本**不带** mobile 签名（签名是消息语义，作答不是消息）：{sent:?}"
        );
    }

    /// **丁T5 端到端⑧（自由作答的空文本 → 400）**：入口参数校验拦下（比 200 failed
    /// 更准确——「参数就不对」）。
    /// 还原动作：删掉 handler 的 freeText 空文本检查 → 本用例先红（变成 200）。
    #[tokio::test]
    async fn question_free_text_empty_text_is_bad_request() {
        let (state, fake, _script) = stage_rig(vec![screen_fixtures::free_row()], false);
        mark_question(&state, "claude", "sess_t5h", Q_SINGLE_PAYLOAD);
        let app = router(state.clone());
        for payload in [
            r#"{"sessionId":"sess_t5h","action":"freeText"}"#,
            r#"{"sessionId":"sess_t5h","action":"freeText","text":"   "}"#,
            r#"{"sessionId":"sess_t5h","action":"freeText","text":"\n\t"}"#,
        ] {
            let r = app
                .clone()
                .oneshot(req(
                    "POST",
                    "/m/api/v1/session-question/answer",
                    Some("mam_device=mm"),
                    Some(payload),
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 400, "空/纯空白文本 → 400：{payload}");
        }
        assert!(
            fake.recorded_keys().is_empty() && fake.recorded().is_empty(),
            "400 路径零投递零审计"
        );
    }

    /// 单工具 state（阶段机工具面用例共用）：会话清单仅一条 + 脚本屏读缝。
    fn single_tool_scripted_state(
        tool: crate::session::AgentType,
        sid: &str,
        pid: u32,
        screens: Vec<Vec<String>>,
    ) -> (
        Arc<RemoteState>,
        Arc<FakeInjector>,
        Arc<stage_screen::Script>,
    ) {
        let script = stage_screen::Script::new(screens);
        let inner = FakeInjector::ok();
        let adv = Arc::new(AdvancingInjector {
            inner: inner.clone(),
            script: script.clone(),
            failing: false,
        });
        let session = inj_sess(sid, tool, pid, crate::session::SessionStatus::Waiting);
        let state = Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new({
                let session = session.clone();
                move || crate::session::SessionsResponse {
                    sessions: vec![session.clone()],
                    total_count: 1,
                    waiting_count: 0,
                }
            }),
            fresh_session_source: Box::new(move || crate::session::SessionsResponse {
                sessions: vec![session.clone()],
                total_count: 1,
                waiting_count: 0,
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector: adv,
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            // C6：create 缝束缺省 stub（任务簿+发现/pid/工具探测/步距缝），仅
            // session-create 用例就地覆盖
            create_hub: create_hub_stub(),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: script.probe(),
            host_source: Box::new(|| serde_json::Value::Null),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: std::sync::Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            desktop_language: Default::default(),
            // 任务 8：OpenCode 原生交互中枢——测试禁用默认（惰性容器，零 IO；本组用例不触原生路由）
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
        });
        persist_named_device(&state, "mm", "测试设备");
        (state, inner, script)
    }

    /// **丁T5 端到端⑨（自由作答的工具面）→ 批次戊 E4/E5/E6 更新**：kimi（Other 行）
    /// /codex（Tab 备注）/opencode（own answer）均已升格走各自阶段机。本用例改钉
    /// opencode freeText 的**阶段机中止**：喂无 opencode 锚的屏（claude free_row 形态）
    /// → 第 1 段定位不到 own answer 行 → 200 failed{aborted:true}（零投递）。
    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn question_free_text_refused_for_unverified_tools() {
        for (tool, tool_id, sid, pid) in [(
            crate::session::AgentType::OpenCode,
            "opencode",
            "sess_t5j",
            93u32,
        )] {
            let (state, inner, _s) =
                single_tool_scripted_state(tool, sid, pid, vec![screen_fixtures::free_row()]);
            mark_question(&state, tool_id, sid, Q_SINGLE_PAYLOAD);
            // 本用例验证旧屏读/注入契约，明确选择兼容策略。
            crate::services::opencode_native::policy::write_policy(
                &state.store,
                crate::services::opencode_native::policy::OpenCodeInteractionPolicy::LegacyCompatible,
            )
            .unwrap();
            let app = router(state.clone());
            let r = app
                .oneshot(req(
                    "POST",
                    "/m/api/v1/session-question/answer",
                    Some("mam_device=mm"),
                    Some(&format!(
                        r#"{{"sessionId":"{sid}","action":"freeText","text":"hi"}}"#
                    )),
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 200, "opencode freeText 走阶段机（非 409）");
            let body = body_string(r).await;
            assert!(
                body.contains("aborted"),
                "无 own answer 锚 → 阶段机中止：{body}"
            );
            assert!(
                inner.recorded_keys().is_empty() && inner.recorded().is_empty(),
                "第 1 段定位即中止 → 零投递"
            );
        }
    }

    /// **多选题自由作答全链（2026-10-02 活体取证后升格）**：claude 多选 freeText
    /// 走 `run_multi_select_free_text_stages`——焦点阶梯走位到 Type something 行
    ///（方向键，多选屏数字无效）→ 字符通道打字 → 屏读核验「文字入行 + 勾选保持」→
    /// **零后续键**（回车会取消勾选——活体取证）。
    /// 还原动作（变异）：编排补发 enter → 键序断言先红。
    #[tokio::test]
    async fn question_claude_multi_select_free_text_inline_edits() {
        let (state, inner, _s) = single_tool_scripted_state(
            crate::session::AgentType::Claude,
            "sess_t5mft",
            95u32,
            vec![
                crate::inject::question::live_fixtures::q1_multi(), // 首段 + 走位 read（焦点选项1）
                crate::inject::question::live_fixtures::q1_focus_at(1),
                crate::inject::question::live_fixtures::q1_focus_at(2),
                crate::inject::question::live_fixtures::q1_focus_at(3),
                crate::inject::question::live_fixtures::q1_focus_at(4), // 焦点到 FreeText 行
                crate::inject::question::live_fixtures::q1_typed_at("hi", true, 37), // 打字后（注入推进一屏）
            ],
        );
        mark_question(&state, "claude", "sess_t5mft", Q_MULTI_PAYLOAD);
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_t5mft","action":"freeText","text":"hi","questionIndex":0}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "claude 多选自由作答放行（2026-10-02）");
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"key_sent\"") && body.contains("\"stage\":\"free-text\""),
            "走完全链的回执：{body}"
        );
        // 键序 = down×4（走位）+ 文本（字符通道）；**无 enter**（回车会取消勾选）
        assert_eq!(
            inner.recorded_keys(),
            vec![
                (95u32, "down".to_string()),
                (95u32, "down".to_string()),
                (95u32, "down".to_string()),
                (95u32, "down".to_string()),
            ],
            "键序 = down×4（走位到 Type something 行）：{:?}",
            inner.recorded_keys()
        );
        assert_eq!(
            inner.recorded(),
            vec![(95u32, "hi".to_string())],
            "文本走字符通道"
        );
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        // 多选自由作答不做终态回执核验（receipt_seen=None）→ 审计如实记不可验证
        assert_eq!(audits[0].result, "ok:receipt-unverifiable");
    }

    /// **多选自由作答·编辑覆盖**（2026-10-02）：overwrite=true 时已有内容行先退格
    /// 清空（按屏读长度迭代）再打新字 + 勾选兜底。断言键序 = down×4 + backspace×3 +
    /// text + space（**无 enter**——回车会取消勾选）。
    #[tokio::test]
    async fn question_claude_multi_select_free_text_overwrite_edits() {
        let (state, inner, _s) = single_tool_scripted_state(
            crate::session::AgentType::Claude,
            "sess_t5mfo",
            95u32,
            vec![
                crate::inject::question::live_fixtures::q1_typed_at("旧内容", true, 29),
                crate::inject::question::live_fixtures::q1_typed_at("旧内容", true, 31),
                crate::inject::question::live_fixtures::q1_typed_at("旧内容", true, 33),
                crate::inject::question::live_fixtures::q1_typed_at("旧内容", true, 35),
                crate::inject::question::live_fixtures::q1_typed_at("旧内容", true, 37),
                // right×3（推到行尾，屏不变）——2026-10-03 行首光标 bug 修复
                crate::inject::question::live_fixtures::q1_typed_at("旧内容", true, 37),
                crate::inject::question::live_fixtures::q1_typed_at("旧内容", true, 37),
                crate::inject::question::live_fixtures::q1_typed_at("旧内容", true, 37),
                crate::inject::question::live_fixtures::q1_typed_at("旧", true, 37),
                crate::inject::question::live_fixtures::q1_typed_at("旧", true, 37),
                crate::inject::question::live_fixtures::q1_typed_at("Type something", false, 37),
                crate::inject::question::live_fixtures::q1_typed_at("新内容", false, 37),
                crate::inject::question::live_fixtures::q1_typed_at("新内容", true, 37),
            ],
        );
        mark_question(&state, "claude", "sess_t5mfo", Q_MULTI_PAYLOAD);
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(
                    r#"{"sessionId":"sess_t5mfo","action":"freeText","text":"新内容","questionIndex":0,"overwrite":true}"#,
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"key_sent\""),
            "编辑覆盖全链：{body}"
        );
        assert_eq!(
            inner.recorded_keys(),
            vec![
                (95u32, "down".to_string()),
                (95u32, "down".to_string()),
                (95u32, "down".to_string()),
                (95u32, "down".to_string()),
                (95u32, "right".to_string()),
                (95u32, "right".to_string()),
                (95u32, "right".to_string()),
                (95u32, "backspace".to_string()),
                (95u32, "backspace".to_string()),
                (95u32, "backspace".to_string()),
                (95u32, "space".to_string()),
            ],
            "键序 = down×4 + right×3 + backspace×3 + space：{:?}",
            inner.recorded_keys()
        );
        assert_eq!(inner.recorded(), vec![(95u32, "新内容".to_string())]);
    }

    /// **清空请求端到端**（2026-10-03 回归锁）：空文本 + overwrite=true → 走清空
    /// 模式（right×3 + backspace×3 恢复占位，**零打字零数字**）→ 200 key_sent。
    /// 还原动作（变异）：删掉 handler 的 overwrite 放行 → 400、本用例先红。
    #[tokio::test]
    async fn question_free_text_clear_request_passes_handler() {
        let (state, inner, _s) = single_tool_scripted_state(
            crate::session::AgentType::Claude,
            "sess_t5mfc",
            95u32,
            vec![
                crate::inject::question::live_fixtures::q1_typed_at("旧内容", true, 29),
                crate::inject::question::live_fixtures::q1_typed_at("旧内容", true, 31),
                crate::inject::question::live_fixtures::q1_typed_at("旧内容", true, 33),
                crate::inject::question::live_fixtures::q1_typed_at("旧内容", true, 35),
                crate::inject::question::live_fixtures::q1_typed_at("旧内容", true, 37),
                crate::inject::question::live_fixtures::q1_typed_at("旧内容", true, 37),
                crate::inject::question::live_fixtures::q1_typed_at("旧内容", true, 37),
                crate::inject::question::live_fixtures::q1_typed_at("旧内容", true, 37),
                crate::inject::question::live_fixtures::q1_typed_at("旧", true, 37),
                crate::inject::question::live_fixtures::q1_typed_at("旧", true, 37),
                crate::inject::question::live_fixtures::q1_typed_at("Type something", false, 37),
            ],
        );
        mark_question(&state, "claude", "sess_t5mfc", Q_MULTI_PAYLOAD);
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(
                    r#"{"sessionId":"sess_t5mfc","action":"freeText","text":"","questionIndex":0,"overwrite":true}"#,
                ),
            ))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            200,
            "清空请求必须过 handler 放行：{}",
            body_string(r).await
        );
        let keys: Vec<(u32, String)> = inner
            .recorded_keys()
            .iter()
            .filter(|(_, k)| k == "right" || k == "backspace")
            .cloned()
            .collect();
        assert_eq!(
            keys,
            vec![
                (95u32, "right".to_string()),
                (95u32, "right".to_string()),
                (95u32, "right".to_string()),
                (95u32, "backspace".to_string()),
                (95u32, "backspace".to_string()),
                (95u32, "backspace".to_string()),
            ],
            "键序 = right×3 + backspace×3（零打字）：{keys:?}"
        );
    }

    /// **kimi 多选自由作答维持拒绝**（2026-10-02 放行面仅 claude——kimi 多选形态
    /// 未取证）：409 tool_readonly + 零投递。
    #[tokio::test]
    async fn question_free_text_still_refused_on_kimi_multi_select() {
        let (state, inner, _s) = single_tool_scripted_state(
            crate::session::AgentType::Kimi,
            "sess_t5mftk",
            95u32,
            vec![screen_fixtures::free_row()],
        );
        mark_question(&state, "kimi", "sess_t5mftk", Q_MULTI_PAYLOAD);
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_t5mftk","action":"freeText","text":"hi"}"#),
            ))
            .await
            .unwrap();
        // 2026-10-06 语义变更：multiFreeText 点亮 + 门同面放行——freeText 走
        // KimiFreeText 阶段机（Other 计数位直达；本测试假体屏读 Other 行不在场
        // → 阶段机第 1 段如实中止 = 零投递，「未验不出手」由屏读把守）
        assert_eq!(r.status(), 200, "门与旗标同面（不再 409 一刀切）");
        assert!(
            inner.recorded_keys().is_empty() && inner.recorded().is_empty(),
            "假体屏读无 Other 行 → 阶段机第 1 段如实中止、零投递"
        );
    }

    /// **丁T5 端到端⑩（多选提交的工具面）→ 批次戊 E4 更新**：kimi 多选提交升格为
    /// **阶段机**（run_kimi_submit_stages：Review 在场判读 → tab → Review 汇总屏 →
    /// 屏上编号确认）。喂 claude 形态屏（无 kimi 锚）时阶段机在 review 段中止——
    /// 回执 200 failed{aborted:true, stage:review}，已发键恰为 ["tab"]（Review 不在
    /// 场的第一步），不发确认键。
    #[tokio::test]
    async fn question_submit_kimi_goes_through_stage_machine() {
        let (state, inner, _s) = single_tool_scripted_state(
            crate::session::AgentType::Kimi,
            "sess_t5k",
            94u32,
            vec![screen_fixtures::submit_focused()],
        );
        mark_question(&state, "kimi", "sess_t5k", Q_MULTI_PAYLOAD);
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_t5k","action":"submit"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "kimi 提交走阶段机（非 409 只读）");
        let body = body_string(r).await;
        assert!(
            body.contains("aborted"),
            "屏无 kimi 锚 → 阶段机中止：{body}"
        );
        assert!(body.contains("review"), "中止段 = review：{body}");
        assert_eq!(
            inner.recorded_keys(),
            vec![(94u32, "tab".to_string())],
            "Review 不在场 → 先发 tab，之后中止（不发确认键）：{:?}",
            inner.recorded_keys()
        );
    }

    /// 问答应答（取消）：sess_y → 200 key_sent + (pid=35, "esc") 恰一键（探测 K3：
    /// Esc=取消/拒绝整个问题）+ 审计 answer。
    #[tokio::test]
    async fn question_answer_cancel_sends_esc() {
        let fake = FakeInjector::ok();
        let state = question_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        state.store.with(|conn| {
            crate::database::dao::question_wait::mark(
                conn,
                "claude",
                "sess_y",
                1_000,
                "等待回答",
                Some(Q_SINGLE_PAYLOAD),
            )
        });
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_y","action":"cancel"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert!(body_string(r).await.contains("\"status\":\"key_sent\""));
        assert_eq!(
            fake.recorded_keys(),
            vec![(35u32, "esc".to_string())],
            "cancel = 单键 esc（探测 K3）：{:?}",
            fake.recorded_keys()
        );
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].action, "answer");
        assert_eq!(audits[0].summary, "cancel");
    }

    /// 问答应答（取消，codex）：sess_cli_qcx（form=Cli——APP 形态会被止血门
    /// `app_form_pending` 拦，见 `question_answer_rejects_codex_app_form_with_409`）
    /// → 200 key_sent + (pid=75, "esc") 恰一键 + 审计 answer/cancel/ok。
    ///
    /// **#80（2026-10-18 裁决放开）**：codex cancel 原为 409 tool_readonly
    /// （Q_UNVERIFIED_CODEX 键序拒绝）——放开后 esc=中断整个回合（破坏性语义由
    /// 前端按钮文案警示，见 mobile.question.cancelInterrupt）。端点链路：门
    /// `action_supported` 兜底臂 → 键序 `answer_key_sequence_for` → SingleKey
    /// 投递（屏读缝缺省 None：备注守卫/前后读屏均走盲发兜底，不误报）。
    #[tokio::test]
    async fn question_answer_cancel_codex_cli_sends_esc() {
        let fake = FakeInjector::ok();
        let state = codex_form_state(
            fake.clone(),
            crate::session::ProcessForm::Cli,
            &[("sess_cli_qcx", 75)],
        );
        state.store.with(|conn| {
            crate::database::dao::question_wait::mark(
                conn,
                "codex",
                "sess_cli_qcx",
                1_000,
                "等待回答",
                Some(Q_SINGLE_PAYLOAD),
            )
        });
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_cli_qcx","action":"cancel"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            200,
            "#80 放开：codex CLI cancel 不再 409 tool_readonly"
        );
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"key_sent\""),
            "cancel 单键成功回执：{body}"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(75u32, "esc".to_string())],
            "codex cancel = 单键 esc（恰一键，无多余导航/确认键）：{:?}",
            fake.recorded_keys()
        );
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].action, "answer");
        assert_eq!(audits[0].summary, "cancel");
        assert_eq!(audits[0].result, "ok", "key_sent 成功臂审计 result=ok");
    }

    /// guard-busy 回归（F1 同款）：问答应答遇 in-flight 占用 → 200 failed{「投递进行中，
    /// 请稍后重试」} + 零注入 + 不落审计。sess_z 独占（守卫持到测尾，守卫 id 立规）。
    #[tokio::test]
    async fn question_answer_busy_inflight_returns_failed_without_key() {
        let fake = FakeInjector::ok();
        let state = question_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        state.store.with(|conn| {
            crate::database::dao::question_wait::mark(
                conn,
                "claude",
                "sess_z",
                1_000,
                "等待回答",
                Some(Q_SINGLE_PAYLOAD),
            )
        });
        let app = router(state.clone());
        let _busy = crate::inject::queue::try_acquire_inflight("sess_z").unwrap();
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_z","action":"select","index":0}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"failed\"")
                && body.contains("RAPI_DELIVERY_BUSY: 投递进行中，请稍后重试"),
            "in-flight 占用时问答应 200 failed 让位：{body}"
        );
        assert!(
            fake.recorded_keys().is_empty() && fake.recorded().is_empty(),
            "占用期间不得出手任何键（零注入）"
        );
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert!(audits.is_empty(), "忙让位不落审计");
    }

    /// 多问题只读（「结论不超证据」——探测档案：questions.length>1 翻页键序未测）：
    /// sess_aa → 409 multi_questions + 零注入。GET 照常 available=true（前端按只读
    /// 卡渲染，见 QuestionCard vitest）。
    ///
    /// **丁T2 扩面**：多题只读对 **codex / kimi 同样生效**（任务书「确认这条对 kimi 也
    /// 生效即可」）——本用例在 claude 之外补两家：端点侧的 `questions.len() != 1` 判据
    /// 在**工具分发之前**（`answer_key_sequence_for` 之前），故与键序档无关；本锁把它
    /// 钉住，防未来某家升格档位时误放行多题注入。逐题注入列入下批（需实机定导航序）。
    #[tokio::test]
    async fn multi_question_readonly_covers_codex_and_kimi() {
        let fake = FakeInjector::ok();
        let state = question_state_with_msgs(
            fake.clone(),
            Box::new(|_, sid: &str, _| match sid {
                // codex：待决多题 tool-call（其后无 tool-result）
                "sess_ay" => Ok(crate::remote::content::MessagesPage {
                    messages: vec![auq_tool_call(0, Q_TWO_QUESTIONS_PAYLOAD)],
                    truncated: false,
                    cwd: None,
                    older_before: None,
                    codex_saved_source: None,
                    dsh_model_summary: None,
                }),
                // kimi：同形（本机 wire 的 3 问题实录缩录为 2 题）
                "sess_az" => Ok(crate::remote::content::MessagesPage {
                    messages: vec![auq_tool_call(0, KIMI_TWO_Q_PAYLOAD)],
                    truncated: false,
                    cwd: None,
                    older_before: None,
                    codex_saved_source: None,
                    dsh_model_summary: None,
                }),
                _ => Err("无消息".to_string()),
            }),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // GET：两家多题 GET 照常可用（数据源不变）
        for sid in ["sess_ay", "sess_az"] {
            let r = app
                .clone()
                .oneshot(req(
                    "GET",
                    &format!("/m/api/v1/session-question?session_id={sid}"),
                    Some("mam_device=mm"),
                    None,
                ))
                .await
                .unwrap();
            let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
            assert_eq!(v["available"], true, "{sid}：多题 GET 照常可用");
            assert_eq!(v["questions"].as_array().unwrap().len(), 2);
        }
        // **批次戊 E4 更新**：kimi 多题升格为**交互**（K-5 数字直选+自动推进+Review
        // 汇总屏）——select 走 DigitAdvance 单数字键（**禁尾 Enter**，A3），200 key_sent。
        // **2026-10-09 codex 升格**：单选 select 走 CodexSelect 阶段机（数字=选中+
        // 推进原子、双投核验——旧盲发数字档退役），advance 走 CodexAdvance（h/l 底料
        // 定案）。测试缝 screen_probe=None → 入口闸「读不到屏」**零键中止**：200
        // 回执 failed+aborted（不出手纪律），不落任何键。
        // claude 多题只读由 question_answer_multi_questions_refused 继续钉住。
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_az","action":"select","index":0}"#),
            ))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            200,
            "kimi 多题 select：交互放行（DigitAdvance）"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(61u32, "1".to_string())],
            "kimi 多题 select = 单个数字（无尾随 Enter——A3 禁令锁）：{:?}",
            fake.recorded_keys()
        );
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_ay","action":"select","index":0}"#),
            ))
            .await
            .unwrap();
        // codex（2026-10-09 升格后）：select 走 CodexSelect 阶段机——测试缝读不到屏，
        // 入口闸**零键中止**（200 failed+aborted；盲发数字档已退役），且不得碰 kimi
        // 已发的那个数字（断言零注入增量）
        assert_eq!(
            r.status(),
            200,
            "codex select：阶段机入口闸中止也是 200（failed+aborted 语义）"
        );
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"failed\"") && body.contains("\"aborted\":true"),
            "codex select 零键中止 = failed+aborted（不出手纪律）：{body}"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(61u32, "1".to_string())],
            "kimi 多题 DigitAdvance 恰一键；codex 阶段机中止零注入"
        );
    }

    /// 多问题只读（claude 侧既有回归锁，丁T2 保留原样）
    #[tokio::test]
    async fn question_answer_multi_questions_refused() {
        let fake = FakeInjector::ok();
        let state = question_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        // 2026-09-24 改写：claude 已接入多题交互（toggle/advance/submit 阶段机），
        // 拒出手的载体换成**不在交互族**的 zcode——闸门语义不变（族外多题只读）
        state.store.with(|conn| {
            crate::database::dao::question_wait::mark(
                conn,
                "zcode",
                "sess_bq",
                1_000,
                "等待回答",
                Some(Q_TWO_QUESTIONS_PAYLOAD),
            )
        });
        let app = router(state.clone());
        // GET：available=true（只读展示的数据源）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=sess_bq",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], true);
        assert_eq!(v["questions"].as_array().unwrap().len(), 2);
        // POST：拒绝出手
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_bq","action":"select","index":0}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 409);
        assert!(body_string(r).await.contains("multi_questions"));
        assert!(fake.recorded_keys().is_empty(), "多问题零注入");
    }

    /// **能力位契约逐工具断言**（2026-10-05 推广批 T8/F6）：GET 载荷的
    /// `multiFreeText` / `screen` 按取证状态给值——**codex `freeText` 单题旗标已
    /// 点亮（2026-10-10 notes 链复活，0.162.1 四取样复验全通），multiFreeText /
    /// freeTextOverwrite 维持 false**（多题 notes 面未复采，本用例锁的就是这两个
    /// 多题面旗标）；kimi 多选关（Other 无编号，单选走旗标同面）；快照失败保守 None。
    /// **codex 旗标面 2026-10-09 扩充**：多题载荷 → advance=true + navBoth=true
    /// （0.160.0 h/l 双向环形）；单题载荷 → advance=false（无切题面）但 navBoth
    /// 仍 true（旗标与题数解耦，前端按 advance 分流渲染）。wire 的 `screen` 断言
    /// 在 `question_get_carries_codex_screen_snapshot`（本用例屏读探针无夹具 → null）。
    #[tokio::test]
    async fn question_capability_flags_by_tool() {
        let fake = FakeInjector::ok();
        let state = question_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let payload = r#"{"questions":[{"header":"h","multiSelect":true,"question":"q?","options":[{"label":"a"},{"label":"b"}]}]}"#;
        for (tool, sid) in [("codex", "sess_al"), ("kimi", "sess_ao")] {
            state.store.with(|conn| {
                crate::database::dao::question_wait::mark(
                    conn,
                    tool,
                    sid,
                    1_000,
                    "等待回答",
                    Some(payload),
                )
            });
        }
        let app = router(state.clone());
        // (sid, multiFreeText, freeTextOverwrite)：覆盖写入/清空能力位逐工具断言
        // ——opencode=多选回删语义实证；kimi=2.1.1 定案 K7 重进带旧文本 + 退格可清
        // （清空面因「空回车 no-op」定案如实前置拒——前端收到失败回执引导终端操作）；
        // **codex 2026-10-09 取证回填双双关闭**：notes 链（含 Tab 清空备注的覆盖
        // 语义）不落卷，multiFreeText/freeTextOverwrite 同面收口
        for (sid, expect_mft, expect_ovw) in [("sess_al", false, false), ("sess_an", false, false)]
        {
            let r = app
                .clone()
                .oneshot(req(
                    "GET",
                    &format!("/m/api/v1/session-question?session_id={sid}"),
                    Some("mam_device=mm"),
                    None,
                ))
                .await
                .unwrap();
            let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
            assert_eq!(
                v["multiFreeText"], expect_mft,
                "{sid} multiFreeText 按取证状态"
            );
            assert_eq!(
                v["freeTextOverwrite"], expect_ovw,
                "{sid} freeTextOverwrite 按取证状态"
            );
            assert_eq!(
                v["screen"],
                serde_json::Value::Null,
                "{sid} 快照解析器留位 → null（前端维持本地状态）"
            );
        }
        // **codex 旗标面（2026-10-09，单题载荷）**：advance=false（单题无切题面）
        // + navBoth=true（h/l 双向环形旗标与题数解耦）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=sess_al",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["advance"], false,
            "codex 单题卡 advance=false（无切题面）"
        );
        assert_eq!(
            v["navBoth"], true,
            "codex navBoth=true（h/l 双向环形——切题无方向限制）"
        );
    }

    /// **codex 多题载荷旗标**（2026-10-09，0.160.0 h/l 切题底料定案）：多题 codex
    /// 会话 GET → advance=true + navBoth=true——前端渲染 ◀/▶ 双钮（navBoth 分流）
    /// 且切题动作放行（advance 门）。与 [`question_capability_flags_by_tool`] 的
    /// 单题 false 断言配对，锁住「旗标乘题数门」的两端。
    #[tokio::test]
    async fn question_codex_multi_question_flags() {
        let fake = FakeInjector::ok();
        let state = question_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let payload = r#"{"questions":[{"header":"h1","multiSelect":false,"question":"q1?","options":[{"label":"a"}]},{"header":"h2","multiSelect":true,"question":"q2?","options":[{"label":"b"}]}]}"#;
        state.store.with(|conn| {
            crate::database::dao::question_wait::mark(
                conn,
                "codex",
                "sess_al",
                1_000,
                "等待回答",
                Some(payload),
            )
        });
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=sess_al",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], true);
        assert_eq!(v["questions"].as_array().unwrap().len(), 2);
        assert_eq!(
            v["advance"], true,
            "codex 多题卡 advance=true（h/l 切题已取证）"
        );
        assert_eq!(
            v["navBoth"], true,
            "codex 多题卡 navBoth=true（h/l 双向环形）"
        );
    }

    /// **opencode 屏读快照**（2026-10-05 推广批 F3）：opencode 会话 + 屏读探针返回
    /// 题页夹具（用户实测屏面形态）→ GET 载荷带 `screen.checked`（勾选态按屏上序）
    /// + `multiFreeText=true` 旗标；Confirm 页形态 → `screen.review=true`。
    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn question_get_carries_opencode_screen_snapshot() {
        let fake = FakeInjector::ok();
        let oc_page = vec![
            "OC | 优化重点: 你想加的动效".to_string(),
            "你希望这次优化重点放在哪些方面？（可多选）".to_string(),
            "1. [ ] 画面美感与细节".to_string(),
            "2. [v] 性能与兼容性".to_string(),
            "6. [ ] Type your own answer".to_string(),
            "⇆ tab  ↑↓ select  enter toggle  esc dismiss".to_string(),
        ];
        let probe_page = oc_page.clone();
        let state = question_state_full(
            fake.clone(),
            Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            std::sync::Arc::new(move |tool: &str, _pid: u32| -> Option<Vec<String>> {
                if tool == "opencode" {
                    Some(probe_page.clone())
                } else {
                    None
                }
            }),
        );
        persist_named_device(&state, "mm", "测试设备");
        let payload1 = PAYLOAD_OC_MULTI.to_string();
        state.store.with(|conn| {
            crate::database::dao::question_wait::mark(
                conn,
                "opencode",
                "sess_am",
                1_000,
                "等待回答",
                Some(payload1.as_str()),
            )
        });
        // 本用例验证旧屏读/注入契约，明确选择兼容策略。
        crate::services::opencode_native::policy::write_policy(
            &state.store,
            crate::services::opencode_native::policy::OpenCodeInteractionPolicy::LegacyCompatible,
        )
        .unwrap();
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=sess_am",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], true);
        assert_eq!(v["multiFreeText"], true, "opencode 多选自由作答能力位");
        let screen = &v["screen"];
        assert!(screen.is_object(), "题页必须回快照：{v}");
        assert_eq!(
            screen["checked"],
            serde_json::json!([false, true, false]),
            "勾选态按屏上序"
        );
        assert_eq!(screen["freeTextPresent"], true);
        assert_eq!(
            screen["freeText"],
            serde_json::Value::Null,
            "鲜态无已存文本"
        );

        // Confirm 页形态 → review:true（前端直接进确认卡）
        let probe_confirm = vec![
            "Questions".to_string(),
            "⇆ tab  enter submit  esc dismiss".to_string(),
        ];
        let state2 = question_state_full(
            fake,
            Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            std::sync::Arc::new(move |tool: &str, _pid: u32| -> Option<Vec<String>> {
                if tool == "opencode" {
                    Some(probe_confirm.clone())
                } else {
                    None
                }
            }),
        );
        persist_named_device(&state2, "mm", "测试设备");
        let payload2 = PAYLOAD_OC_MULTI.to_string();
        state2.store.with(|conn| {
            crate::database::dao::question_wait::mark(
                conn,
                "opencode",
                "sess_am",
                1_000,
                "等待回答",
                Some(payload2.as_str()),
            )
        });
        crate::services::opencode_native::policy::write_policy(
            &state2.store,
            crate::services::opencode_native::policy::OpenCodeInteractionPolicy::LegacyCompatible,
        )
        .unwrap();
        let app2 = router(state2);
        let r2 = app2
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=sess_am",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v2: serde_json::Value = serde_json::from_str(&body_string(r2).await).unwrap();
        assert_eq!(v2["screen"]["review"], true, "Confirm 页 → review 快照");
    }

    /// **codex 屏读快照**（2026-10-09，0.160.0 活体取证）：codex 会话 + 屏读探针
    /// 返回题页夹具（题号头 + footer 锚配对形态）→ GET 载荷带
    /// `screen.questionIdx/questionTotal/unanswered/isLast/options/focused`（camelCase
    /// 七键 wire 形状，与 [`CodexQuestionSnapshot`] 序列化一致——题号直读对位契约）。
    /// 夹具用 `live_fixtures::codex_s1_q2`（活体逐字取证，禁手抄改写——
    /// 屏读纪律四闸门之一）。
    #[tokio::test]
    async fn question_get_carries_codex_screen_snapshot() {
        let fake = FakeInjector::ok();
        let probe_page = crate::inject::question::live_fixtures::codex_s1_q2();
        let state = question_state_full(
            fake.clone(),
            Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            std::sync::Arc::new(move |tool: &str, _pid: u32| -> Option<Vec<String>> {
                if tool == "codex" {
                    Some(probe_page.clone())
                } else {
                    None
                }
            }),
        );
        persist_named_device(&state, "mm", "测试设备");
        // 载荷两题，第 2 题题干/选项与夹具屏面对齐（fixture = S1 Q2 屏）
        let payload = r#"{"questions":[{"header":"h1","multiSelect":false,"question":"Which DB?","options":[{"label":"Postgres"},{"label":"SQLite"},{"label":"None of the above"}]},{"header":"h2","multiSelect":false,"question":"Which cache?","options":[{"label":"Redis"},{"label":"Memcached"},{"label":"None needed"},{"label":"None of the above"}]}]}"#;
        state.store.with(|conn| {
            crate::database::dao::question_wait::mark(
                conn,
                "codex",
                "sess_al",
                1_000,
                "等待回答",
                Some(payload),
            )
        });
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=sess_al",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], true);
        let screen = &v["screen"];
        assert!(screen.is_object(), "codex 题页必须回快照：{v}");
        // camelCase 七键形状锁（CodexQuestionSnapshot 直接 serde 序列化——
        // 不经 snapshot_to_json，独立类型独立形状）
        assert_eq!(screen["questionIdx"], 1, "题号直读（0 起）——对位主键");
        assert_eq!(screen["questionTotal"], 2);
        assert_eq!(screen["unanswered"], 1, "计数段 (1 unanswered) 直读");
        assert_eq!(screen["isLast"], true);
        assert_eq!(
            screen["options"],
            serde_json::json!(["Redis", "Memcached", "None needed", "None of the above"]),
            "选项 label 剥焦点标记/编号/(Recommended) 尾缀与描述列"
        );
        assert_eq!(screen["focused"], 0, "› 焦点行读得到 → Some(0)");
        assert_eq!(
            screen["heading"],
            serde_json::json!("Which cache?"),
            "题干也在快照里（题号对位为主、heading 供显示）"
        );
    }

    /// **claude 多题接入**（2026-09-24）：GET 旗标（multiQuestion=true + advance=true）
    /// + 多题 toggle 走闭环切勾阶段机（脚本：焦点在首选项 → 空格后已勾）。
    /// 还原动作：把 GET 闸门里的 claude 摘掉 → 前两句断言先红。
    #[tokio::test]
    async fn question_claude_multi_question_flags_and_toggle() {
        let (state, fake, _script) = stage_rig(
            vec![
                screen_fixtures::multi_option_focus(),
                screen_fixtures::multi_option_focus_checked(),
            ],
            false,
        );
        // 两题载荷（第 1 题多选——Q_TWO_QUESTIONS_PAYLOAD 的形态）
        mark_question(&state, "claude", "sess_aa", Q_TWO_Q_MULTI_FIRST_PAYLOAD);
        // Q_TWO_QUESTIONS_PAYLOAD 是 2 题；脚本屏是 3 选项多选屏——toggle#0 对得上
        // 屏上编号 1 行（切勾机按屏上编号定位，与载荷题号无关）
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=sess_aa",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["multiQuestion"], true, "claude 多题 GET 放行交互旗标");
        assert_eq!(v["advance"], true, "claude 多题下发切题能力旗标");
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_aa","action":"toggle","index":0,"questionIndex":0}"#),
            ))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            200,
            "claude 多题 toggle 走切勾阶段机（不再 409）"
        );
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"key_sent\"") && body.contains("\"checked\":true"),
            "切勾回执带屏读真值：{body}"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(37u32, "1".to_string())],
            "键序 = [数字]（探测翻转成功 → Supported，2026-10-03）：{:?}",
            fake.recorded_keys()
        );
    }

    /// claude 多题切题（2026-10-02 ←/→ 双向导航，走位+回车退役）：多选子题发 `→`
    /// → 下一题屏（题干区变化）。断言键序 = ["right"]、回执 `advanced:true` +
    /// `direction:"next"` echo。
    /// 还原动作（变异）：导航分支改回走位+回车 → 键序断言先红。
    #[tokio::test]
    async fn question_claude_advance_walks_to_next_row() {
        let (state, fake, _script) = stage_rig(
            vec![
                crate::inject::question::live_fixtures::q1_multi(),
                crate::inject::question::live_fixtures::q2_single(),
            ],
            false,
        );
        mark_question(&state, "claude", "sess_ab", Q_TWO_Q_MULTI_FIRST_PAYLOAD);
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_ab","action":"advance","direction":"next"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"key_sent\"")
                && body.contains("\"advanced\":true")
                && body.contains("\"direction\":\"next\""),
            "切题回执 advanced:true + direction echo：{body}"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(38u32, "right".to_string())],
            "键序 = [→]（←/→ 通用导航，零走位）：{:?}",
            fake.recorded_keys()
        );
    }

    /// claude 多题切题·**上一题**（2026-10-02）：Review 确认屏发 `←` 退回上一题页
    ///（活体取证步骤 2 复刻）——「返回上一题修改」按钮的后端全链。
    #[tokio::test]
    async fn question_claude_advance_prev_from_review_returns() {
        let (state, fake, _script) = stage_rig(
            vec![
                crate::inject::question::live_fixtures::review_unanswered(),
                crate::inject::question::live_fixtures::q2_single(),
            ],
            false,
        );
        mark_question(&state, "claude", "sess_af", Q_TWO_Q_MULTI_FIRST_PAYLOAD);
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_af","action":"advance","direction":"prev"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"key_sent\"")
                && body.contains("\"advanced\":true")
                && body.contains("\"direction\":\"prev\""),
            "prev 从 Review 退回：{body}"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(42u32, "left".to_string())],
            "键序 = [←]：{:?}",
            fake.recorded_keys()
        );
    }

    /// claude 多题切题·已在 Review 屏（2026-09-24）：零按键、`advanced:false`
    /// （「返回题目」在 claude 上不可达——← 未实测，显式报告不发键乱试）。
    #[tokio::test]
    async fn question_claude_advance_on_review_is_zero_key() {
        let (state, fake, _script) = stage_rig(vec![screen_fixtures::review()], false);
        mark_question(&state, "claude", "sess_ac", Q_TWO_Q_MULTI_FIRST_PAYLOAD);
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_ac","action":"advance","direction":"next"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"advanced\":false"),
            "已在 Review 屏 → 零按键 advanced:false：{body}"
        );
        assert!(
            fake.recorded_keys().is_empty(),
            "不发任何键：{:?}",
            fake.recorded_keys()
        );
    }

    /// claude 多题切题·**单选子题**（2026-10-02 活体批次）：单选子题没有独立
    /// 推进行 → `→` 切题；末题 `→` 直达 Review 屏（活体取证步骤 1 的端点级复刻，
    /// 屏面 = live_fixtures 逐字黄金夹具）。
    /// 还原动作（变异）：单选分支改回「无推进行即中止」→ 本用例先红。
    #[tokio::test]
    async fn question_claude_advance_single_select_sends_right() {
        let (state, fake, _script) = stage_rig(
            vec![
                crate::inject::question::live_fixtures::q2_single(),
                crate::inject::question::live_fixtures::review_unanswered(),
            ],
            false,
        );
        // 守卫 id 立规：本用例独占 sess_qadv（原借 sess_ad 与 submit 用例并行串键）
        mark_question(&state, "claude", "sess_qadv", Q_TWO_Q_MULTI_FIRST_PAYLOAD);
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_qadv","action":"advance","direction":"next"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"key_sent\"") && body.contains("\"advanced\":true"),
            "单选子题 → 直达 Review → advanced:true：{body}"
        );
        let recorded = fake.recorded_keys();
        let keys: Vec<&str> = recorded.iter().map(|(_, k)| k.as_str()).collect();
        assert_eq!(keys, vec!["right"], "键序 = [→]：{keys:?}");
    }

    /// claude 多选切勾落在**单选子题屏**（卡片与终端脱钩的实机形态）→ 身份闸
    /// 中止（stage=toggle-row、零键）——旧行块解析在这里恒 0 行，误报「读不到问答屏」。
    #[tokio::test]
    async fn question_claude_toggle_identity_abort_on_live_single_select() {
        let (state, fake, _script) = stage_rig(
            vec![crate::inject::question::live_fixtures::q2_single()],
            false,
        );
        mark_question(&state, "claude", "sess_ae", Q_TWO_Q_MULTI_FIRST_PAYLOAD);
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_ae","action":"toggle","index":0,"questionIndex":0}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "中止走 200 failed 槽");
        let body = body_string(r).await;
        assert!(
            body.contains("\"failed\"") && body.contains("\"aborted\":true"),
            "身份闸中止：{body}"
        );
        assert!(
            body.contains("手机卡片不一致"),
            "中止文案点名身份核验：{body}"
        );
        assert!(
            fake.recorded_keys().is_empty(),
            "零按键：{:?}",
            fake.recorded_keys()
        );
    }

    /// claude 多题提交·已在 Review 屏（2026-09-24 第 1.5 段）：直接取屏上编号确认
    /// （零走位零回车）——多题流末题 Next 已把终端带到确认屏的形态。
    #[tokio::test]
    async fn question_claude_submit_already_on_review_confirms_directly() {
        let (state, fake, _script) = stage_rig(
            vec![screen_fixtures::review(), screen_fixtures::answered()],
            false,
        );
        // 守卫 id 立规：本用例独占 sess_qsub（原借 sess_ad 与 advance 用例并行串键）
        mark_question(&state, "claude", "sess_qsub", Q_TWO_Q_MULTI_FIRST_PAYLOAD);
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_qsub","action":"submit"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let mut body = body_string(r).await;
        // INFLIGHT 守卫按裸 id 全局占用（守卫 id 立规注）：并行测试偶尔让位 →
        // 「投递进行中」是良性可重试态（2026-10-05 起连续全量命中的已知 flaky
        // 根治——仅测试侧重试，生产语义零改动）
        if body.contains("RAPI_DELIVERY_BUSY: 投递进行中") {
            let r = app
                .clone()
                .oneshot(req(
                    "POST",
                    "/m/api/v1/session-question/answer",
                    Some("mam_device=mm"),
                    Some(r#"{"sessionId":"sess_qsub","action":"submit"}"#),
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 200);
            body = body_string(r).await;
        }
        assert!(
            body.contains("\"status\":\"key_sent\"") && body.contains("\"verified\":true"),
            "已在 Review 屏 → 直接确认并核验终态：{body}"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(27u32, "1".to_string())],
            "键序 = ['1']（抄屏上编号；零走位零回车）：{:?}",
            fake.recorded_keys()
        );
    }

    /// **opencode toggle 后置翻转校验**（2026-10-05 屏读标准补齐）：数字发出后
    /// 读屏核对目标行勾选翻转 → 回执 checked=Some(true)/verified=true。
    /// 屏剧本：f0（目标行未勾）→ 守卫探针翻+还原 → 数字落（目标行勾上）。
    /// 守卫 id 立规：sess_ocflip 独占。
    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn opencode_toggle_flip_verified_by_screen() {
        let page = |mark: &str| {
            vec![
                format!("1. {mark} alpha"),
                "2. [ ] bravo".to_string(),
                "3. [ ] charlie".to_string(),
                "4. [ ] delta".to_string(),
                "5. [ ] echo".to_string(),
                "6. [ ] Type your own answer".to_string(),
                "⇆ tab  ↑↓ select  enter toggle  esc dismiss".to_string(),
            ]
        };
        let (state, _fake, _script) = stage_rig(
            vec![page("[ ]"), page("[✓]"), page("[ ]"), page("[✓]")],
            false,
        );
        mark_question(
            &state,
            "opencode",
            "sess_ocflip",
            r#"{"questions":[{"header":"h","multiSelect":true,"question":"q?","options":[{"label":"a"},{"label":"b"},{"label":"c"},{"label":"d"},{"label":"e"},{"label":"f"}]}]}"#,
        );
        // 本用例验证旧屏读/注入契约，明确选择兼容策略。
        crate::services::opencode_native::policy::write_policy(
            &state.store,
            crate::services::opencode_native::policy::OpenCodeInteractionPolicy::LegacyCompatible,
        )
        .unwrap();
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_ocflip","action":"toggle","index":0}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"checked\":true") && body.contains("\"verified\":true"),
            "翻转校验必须实证回传：{body}"
        );
    }

    /// **opencode 切题到达验证**（2026-10-05 屏读标准补齐）：tab 前后各读一屏——
    /// ① 屏变化 = 到达 → AdvanceDone（advanced:true + 到达后快照）；
    /// ② 屏相同 = tab 未生效 → Failed「tab 未生效」可重试。
    /// 守卫 id 立规：sess_ocadv / sess_ocadv2 独占。
    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn opencode_advance_arrival_verified_by_screen() {
        let q1_page = vec![
            "优化重点".to_string(),
            "你希望这次优化重点放在哪些方面？（可多选）".to_string(),
            "1. [ ] 画面美感与细节".to_string(),
            "2. [ ] 交互动效".to_string(),
            "⇆ tab  ↑↓ select  enter toggle  esc dismiss".to_string(),
        ];
        let q2_page = vec![
            "想加的动效".to_string(),
            "如果加动效，你希望加哪些？".to_string(),
            "1. [ ] 角色动态".to_string(),
            "2. [ ] 海面与云动效".to_string(),
            "⇆ tab  ↑↓ select  enter toggle  esc dismiss".to_string(),
        ];
        // ① tab 生效：pre=q1 页 → post=q2 页（屏变化）
        let (state, _fake, _script) = stage_rig(vec![q1_page.clone(), q2_page.clone()], false);
        mark_question(
            &state,
            "opencode",
            "sess_ocadv",
            r#"{"questions":[{"header":"优化重点","multiSelect":true,"question":"你希望这次优化重点放在哪些方面？","options":[{"label":"画面美感与细节"},{"label":"交互动效"}]},{"header":"想加的动效","multiSelect":true,"question":"如果加动效，你希望加哪些？","options":[{"label":"角色动态"},{"label":"海面与云动效"}]}]}"#,
        );
        // 本用例验证旧屏读/注入契约，明确选择兼容策略。
        crate::services::opencode_native::policy::write_policy(
            &state.store,
            crate::services::opencode_native::policy::OpenCodeInteractionPolicy::LegacyCompatible,
        )
        .unwrap();
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_ocadv","action":"advance","direction":"next"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"advanced\":true") && body.contains("想加的动效"),
            "到达验证必须回传 advanced+到达后快照：{body}"
        );

        // ② tab 未生效：前后屏相同 → Failed
        let (state2, _fake2, _script2) = stage_rig(vec![q1_page.clone(), q1_page], false);
        mark_question(
            &state2,
            "opencode",
            "sess_ocadv2",
            r#"{"questions":[{"header":"优化重点","multiSelect":true,"question":"你希望这次优化重点放在哪些方面？","options":[{"label":"画面美感与细节"},{"label":"交互动效"}]}]}"#,
        );
        crate::services::opencode_native::policy::write_policy(
            &state2.store,
            crate::services::opencode_native::policy::OpenCodeInteractionPolicy::LegacyCompatible,
        )
        .unwrap();
        let app2 = router(state2.clone());
        let r2 = app2
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_ocadv2","action":"advance","direction":"next"}"#),
            ))
            .await
            .unwrap();
        let body2 = body_string(r2).await;
        assert!(body2.contains("tab 未生效"), "{body2}");
    }

    /// guard 矩阵：缺 index / 域外 action / 空 sessionId → 400 bad_request；越界
    /// index 与单选 submit → 400 bad_index；无标记会话与不存在会话 → 409 no_question；
    /// 全程零注入。
    #[tokio::test]
    async fn question_answer_guards() {
        let fake = FakeInjector::ok();
        let state = question_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        state.store.with(|conn| {
            crate::database::dao::question_wait::mark(
                conn,
                "claude",
                "sess_ac",
                1_000,
                "等待回答",
                Some(Q_SINGLE_PAYLOAD),
            )
        });
        let app = router(state.clone());
        // select 缺 index → 400
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_ac","action":"select"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        assert!(body_string(r).await.contains("bad_request"));
        // 域外 action → 400
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_ac","action":"bogus","index":0}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        // 空 sessionId → 400
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"","action":"cancel"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        // 越界 index（单选 3 选项取 #99）→ 400 bad_index
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_ac","action":"select","index":99}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        assert!(body_string(r).await.contains("bad_index"));
        // submit 用在单选题 → 400 bad_index（单选无独立提交步）
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_ac","action":"submit"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        assert!(body_string(r).await.contains("bad_index"));
        // 无标记会话（sess_af）→ 409 no_question
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_af","action":"cancel"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 409);
        assert!(body_string(r).await.contains("no_question"));
        // 不存在会话 → 409 no_question（同形收敛，不给存在性预言机）
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"nope","action":"cancel"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 409);
        assert!(body_string(r).await.contains("no_question"));
        assert!(fake.recorded_keys().is_empty(), "校验失败全程零注入");
    }

    /// 硬约束①（方向一）：**审批标记不得触发问答卡**——sess_ad 仅播审批标记 →
    /// 问答 GET available=false、POST answer 409 no_question、零注入；同一会话
    /// 审批 GET 照常 available（既有审批行为零回归）。
    #[tokio::test]
    async fn question_endpoints_blocked_by_approval_mark() {
        let fake = FakeInjector::ok();
        let state = question_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        state.store.with(|conn| {
            crate::database::dao::approval_wait::mark(conn, "claude", "sess_ad", 1_000, "等待审批")
        });
        let app = router(state.clone());
        // 问答 GET：不可用
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=sess_ad",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["available"], false,
            "审批标记在场时问答卡不可用（硬约束①）"
        );
        // 问答 POST：409 no_question + 零注入
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_ad","action":"cancel"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 409);
        assert!(body_string(r).await.contains("no_question"));
        assert!(fake.recorded_keys().is_empty());
        // 同会话审批 GET：available=true（审批行为零回归——标记路径跳过 detect）
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_ad",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], true, "审批标记路径零回归");
    }

    /// 硬约束①（方向二）：**问题标记不得触发审批红卡**——sess_ae 播问题标记且
    /// last_message 恰为审批 marker 命中句（最强隔离形态：不依赖 detect 未达）→
    /// 审批 GET available=false、审批 POST 409 not_waiting、零审批键；问答 GET
    /// 照常 available（问答行为零回归）。
    #[tokio::test]
    async fn question_mark_never_triggers_approve_card() {
        let fake = FakeInjector::ok();
        let state = question_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        state.store.with(|conn| {
            crate::database::dao::question_wait::mark(
                conn,
                "claude",
                "sess_ae",
                1_000,
                "等待回答",
                Some(Q_SINGLE_PAYLOAD),
            )
        });
        let app = router(state.clone());
        // 审批 GET：available=false（问题标记显式排除——Waiting 门会被叠加层满足，
        // 必须由问题标记检查拦下）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_ae",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["available"], false,
            "问题标记在场时审批卡不可用（硬约束①；detect 命中被显式压过）"
        );
        assert!(v["options"].as_array().unwrap().is_empty());
        // 审批 POST：409 not_waiting + 零审批键
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_ae","optionId":"approve"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 409);
        assert!(body_string(r).await.contains("not_waiting"));
        assert!(fake.recorded_keys().is_empty(), "审批键零出手");
        // 问答 GET：available=true（问答行为零回归）
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=sess_ae",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], true);
    }

    /// **丁T1 回归锁（本批引入的新矛盾，任务书硬要求）**：codex / opencode 的问题
    /// 待决被状态链推出**语义红 Waiting** 之后，审批卡**不得**借机误出。
    ///
    /// 与既有 `question_mark_never_triggers_approve_card`（问题**标记** + detect 命中
    /// 的隔离）互补：本用例是**无标记 + detect 未命中**形态（问题标记只有 claude
    /// 钩子路径会写，codex/opencode 无钩子通道）——会话靠状态链的语义红满足 approve 的
    /// Waiting 门，此时拦截来自 detect 门（问题文本不含审批 marker → hit=false）。
    /// 锁住的正是「新红灯不会把审批卡带出来」这条边。
    ///
    /// **detect 命中形态另有用例**：`question_pending_red_beats_approval_marker_text`
    /// （丁T1 复评 F-2，模型把问题写成审批措辞时 detect 会命中，靠尾部待决问答判定拦）。
    ///
    /// 断言（GET = 卡的数据源，**「approve 不可用」的判定面**）：available=false
    /// （detect miss）+ options 空 + reason null（自隐契约，与严格档提示条区分）。
    ///
    /// **POST 面如实申报**：`session-approve` POST **不走 detect**（既有契约——
    /// 客户端只 POST 它从 GET 拿到的 option id，GET 已把 detect 门走过；见
    /// `audit_action_vocab`「POST 不走 detect，无需 last_message」与 F2 用例）。
    /// 因此 POST 对本用例的两会话仍会按映射出键（codex 有默认映射）——这是 **T1 之前
    /// 就存在**的契约面，不在本任务改动范围内（改它会让既有端点契约测试全红）。
    /// 用户可见面已由 GET 的 available=false 关死：前端 ApproveCard 只在 available=true
    /// 时渲染按钮，无按钮即无 POST 入口。残余面（旁路客户端直接 POST）记录在案。
    #[tokio::test]
    async fn question_pending_red_never_triggers_approve_card() {
        let fake = FakeInjector::ok();
        let state = question_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        // 本用例验证旧屏读/注入契约，明确选择兼容策略。
        #[cfg(not(target_os = "macos"))]
        crate::services::opencode_native::policy::write_policy(
            &state.store,
            crate::services::opencode_native::policy::OpenCodeInteractionPolicy::LegacyCompatible,
        )
        .unwrap();
        let app = router(state.clone());
        for sid in ["sess_al", "sess_am"] {
            // 审批 GET：不可用（问题文本不含审批 marker → detect miss）
            let r = app
                .clone()
                .oneshot(req(
                    "GET",
                    &format!("/m/api/v1/session-approve-options?session_id={sid}"),
                    Some("mam_device=mm"),
                    None,
                ))
                .await
                .unwrap();
            #[cfg(target_os = "macos")]
            if sid == "sess_am" {
                assert_eq!(r.status(), 409);
                let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
                assert_eq!(v["reasonCode"], "OC_LEGACY_DISABLED");
                continue;
            }
            assert_eq!(r.status(), 200);
            let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
            assert_eq!(
                v["available"], false,
                "{sid}：问答待决的语义红不得触发审批卡（detect 门必须护住）"
            );
            assert!(
                v["options"].as_array().unwrap().is_empty(),
                "{sid}：不可用一律不下发选项"
            );
            assert_eq!(
                v["reason"],
                serde_json::Value::Null,
                "{sid}：非严格档不可批不得带 reason（ApproveCard 自隐契约）"
            );
        }
        assert!(fake.recorded_keys().is_empty(), "本用例不触任何注入路径");
        // 问答 GET：照常可用（问答行为零回归）
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=sess_u",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
    }

    /// **丁T1 复评 F-2 主用例**：「问答在场 → 审批不可用」在 **detect 会命中**时也必须
    /// 成立（最严形态，评审 I-3）。
    ///
    /// 场景：模型把问题写成审批措辞（"Would you like to run the following command?"，
    /// 完全自然的问法）——`detect` 是**纯文本子串**命中，此时 `hit` 本会为 true，
    /// 审批卡借语义红误出。拦截只能来自「尾部存在待决问答」判定
    /// （`pending_question_tail_index`，与问答端点同一份判据）。
    ///
    /// 夹具构造：message_source 对 sess_an / sess_ao 返回「问答形态 tool-call 且其后
    /// 无 tool-result」的消息页（= 待决问答在场）。
    /// 断言：GET available=false + options 空 + reason null（与 detect-miss 形态同收敛，
    /// 不给存在性预言机）；问答 GET 照常 available=true（问答零回归）。
    #[tokio::test]
    async fn question_pending_red_beats_approval_marker_text() {
        let fake = FakeInjector::ok();
        // 待决问答页（AUQ 形态 tool-call，其后无 tool-result）
        let page = crate::remote::content::MessagesPage {
            messages: vec![user_msg(0), auq_tool_call(1, Q_SINGLE_PAYLOAD)],
            truncated: false,
            cwd: None,
            older_before: None,
            codex_saved_source: None,
            dsh_model_summary: None,
        };
        let state = question_state_with_msgs(
            fake.clone(),
            Box::new(move |_, sid: &str, _| {
                if sid == "sess_an" || sid == "sess_ao" {
                    Ok(page.clone())
                } else {
                    Err("无消息".to_string())
                }
            }),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        for sid in ["sess_an", "sess_ao"] {
            // 审批 GET：detect 本会命中（last_message 是 codex marker 原文），但尾部
            // 待决问答 → 硬约束①（无标记分支）压为不可用
            let r = app
                .clone()
                .oneshot(req(
                    "GET",
                    &format!("/m/api/v1/session-approve-options?session_id={sid}"),
                    Some("mam_device=mm"),
                    None,
                ))
                .await
                .unwrap();
            if cfg!(target_os = "macos") && sid == "sess_ao" {
                assert_eq!(r.status(), 409);
                assert!(body_string(r).await.contains("OC_LEGACY_DISABLED"));
                continue;
            }
            assert_eq!(r.status(), 200);
            let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
            assert_eq!(
                v["available"], false,
                "{sid}：尾部待决问答在场时审批必须不可用（即使 last_message 命中审批 marker）"
            );
            assert!(
                v["options"].as_array().unwrap().is_empty(),
                "{sid}：不可用一律不下发选项"
            );
            assert_eq!(
                v["reason"],
                serde_json::Value::Null,
                "{sid}：硬约束① 的不可用不给 reason（与严格档提示条区分）"
            );
            // 问答 GET：照常可用（问答行为零回归；同一份判据在两处口径一致）
            let r = app
                .clone()
                .oneshot(req(
                    "GET",
                    &format!("/m/api/v1/session-question?session_id={sid}"),
                    Some("mam_device=mm"),
                    None,
                ))
                .await
                .unwrap();
            let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
            assert_eq!(v["available"], true, "{sid}：问答照常可用");
            assert_eq!(v["source"], "scan", "{sid}：通道 B 识别口径");
        }
        assert!(fake.recorded_keys().is_empty(), "本用例不触任何注入路径");
    }

    /// F-2 反向锁（防收窄过头）：**已答**的问答（tool-call 后随 tool-result）不再算
    /// 「问答在场」——此时 detect 命中的真审批会话必须照常可用（否则新判定会把真
    /// 审批卡压死）。夹具复用 sess_an 但消息页换成「tool-call + tool-result」。
    #[tokio::test]
    async fn answered_question_tail_does_not_block_approve() {
        let fake = FakeInjector::ok();
        let page = crate::remote::content::MessagesPage {
            messages: vec![
                auq_tool_call(0, Q_SINGLE_PAYLOAD),
                tool_result_msg(1, "Your questions have been answered: \"q\"=\"Tool demo\"."),
            ],
            truncated: false,
            cwd: None,
            older_before: None,
            codex_saved_source: None,
            dsh_model_summary: None,
        };
        let state = question_state_with_msgs(
            fake.clone(),
            Box::new(move |_, sid: &str, _| {
                if sid == "sess_an" {
                    Ok(page.clone())
                } else {
                    Err("无消息".to_string())
                }
            }),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // sess_an：Waiting + last_message 命中 codex marker + 已答问答尾部 → 审批照常可用
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_an",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["available"], true,
            "已答问答不再构成「问答在场」——真审批会话照常可用（零回归）"
        );
        assert!(
            !v["options"].as_array().unwrap().is_empty(),
            "可批时下发选项"
        );
        // 问答 GET：已答 → 不可用（问答端点既有口径零回归）
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=sess_an",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], false, "已答 → 问答不可用（既有口径）");
    }

    /// **丁T1 复评 F2-2 反锁**：新门按工具收窄——claude **不**受尾部判据压制。
    ///
    /// 场景（评审 Important-2 的假阳性形态，取自真实库 `0c41365d-…`）：claude 的
    /// AUQ 被用户用**纯文本**作答，`tool_result` 永不落盘 → 消息尾部看起来像
    /// 「待决问答」，实则早已不在场。若新门对 claude 也生效，其后落在 40 条窗口内的
    /// **真审批**会被静默压成 `available=false, reason=null`（前端自隐：用户既看不到
    /// 按钮也看不到提示）——本用例锁住「claude 不受该门影响」。
    ///
    /// 夹具：sess_ar（claude，Waiting）+ last_message = claude 审批 marker 原文 +
    /// message_source 返回「AUQ tool-call 无 tool-result」的尾部。
    /// 断言：审批 GET **available=true**（照常出选项），问答 GET 仍走既有通道 B。
    #[tokio::test]
    async fn claude_tail_question_does_not_suppress_approve() {
        let fake = FakeInjector::ok();
        let page = crate::remote::content::MessagesPage {
            messages: vec![auq_tool_call(0, Q_SINGLE_PAYLOAD)],
            truncated: false,
            cwd: None,
            older_before: None,
            codex_saved_source: None,
            dsh_model_summary: None,
        };
        let state = question_state_with_msgs(
            fake.clone(),
            Box::new(move |_, sid: &str, _| {
                if sid == "sess_ar" {
                    Ok(page.clone())
                } else {
                    Err("无消息".to_string())
                }
            }),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_ar",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["available"], true,
            "claude 走既有 question_marked 隔离路径：尾部 AUQ 形态（纯文本作答、无 result）\
             不得把真审批压成不可用（F2-2 收窄）"
        );
        assert!(
            !v["options"].as_array().unwrap().is_empty(),
            "claude 可批时必须下发选项（不被静默压制）"
        );
    }

    /// 通道 B（兜底）：sess_ai（Processing、无标记）message_source 注入「user 消息 +
    /// 已落盘 AUQ tool-call（无 tool-result）」→ GET available=true source="scan" +
    /// questions 可解析；POST select → (pid=44, "1") 出键。
    #[tokio::test]
    async fn question_channel_b_scan_available_and_answerable() {
        let fake = FakeInjector::ok();
        let page = crate::remote::content::MessagesPage {
            messages: vec![user_msg(0), auq_tool_call(1, Q_SINGLE_PAYLOAD)],
            truncated: false,
            cwd: None,
            older_before: None,
            codex_saved_source: None,
            dsh_model_summary: None,
        };
        // 2026-10-03：select 走焦点守卫编排 → 需要屏读缝（焦点在选项行 → 守卫不触发）
        let probe_screen = screen_fixtures::multi_option_focus();
        let state = question_state_full(
            fake.clone(),
            Box::new(move |_, sid: &str, _| {
                if sid == "sess_ai" {
                    Ok(page.clone())
                } else {
                    Err("无消息".to_string())
                }
            }),
            std::sync::Arc::new(move |_, _| Some(probe_screen.clone())),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=sess_ai",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], true, "未答 AUQ tool-call 在场 → 可用");
        assert_eq!(v["source"], "scan", "通道 B 识别口径");
        assert_eq!(v["questions"][0]["header"], "Next step");
        // POST select：通道 B 会话照常出手
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_ai","action":"select","index":0}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert!(body_string(r).await.contains("\"status\":\"key_sent\""));
        assert_eq!(
            fake.recorded_keys(),
            vec![(44u32, "1".to_string())],
            "通道 B select 出键：{:?}",
            fake.recorded_keys()
        );
    }

    /// 通道 B 答完判据（可行口径）：tool-call 之后任何 tool-result 在场 → 不再可用。
    /// sess_aj 消息 = AUQ tool-call + tool_result → GET available=false、POST 409。
    #[tokio::test]
    async fn question_channel_b_not_available_after_tool_result() {
        let fake = FakeInjector::ok();
        let page = crate::remote::content::MessagesPage {
            messages: vec![
                auq_tool_call(0, Q_SINGLE_PAYLOAD),
                tool_result_msg(1, "Your questions have been answered: \"q\"=\"Tool demo\"."),
            ],
            truncated: false,
            cwd: None,
            older_before: None,
            codex_saved_source: None,
            dsh_model_summary: None,
        };
        let state = question_state_with_msgs(
            fake.clone(),
            Box::new(move |_, sid: &str, _| {
                if sid == "sess_aj" {
                    Ok(page.clone())
                } else {
                    Err("无消息".to_string())
                }
            }),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=sess_aj",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["available"], false,
            "tool_result 在场 = 已答，不再可用（可行口径：任何后随 tool-result 即判答完）"
        );
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_aj","action":"cancel"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 409);
        assert!(body_string(r).await.contains("no_question"));
        assert!(fake.recorded_keys().is_empty());
    }

    // ==== 丁T2：计划双卡 / 计划待确认 / kimi 审批互斥（问题 3/4/10/12）====
    // 夹具族：在 question_state_with_msgs 的会话清单上再加 sess_as..sess_ax（全测试集
    // 唯一 id，守卫 id 立规）。message_source 按 sid 分派返回各用例的消息页。

    /// 计划类消息条目（`kind="plan"`——claude/codex/kimi 三家的正文卡在消息层同构）
    fn plan_msg(seq: i64, content: &str) -> crate::remote::content::SessionMessage {
        crate::remote::content::SessionMessage {
            seq,
            role: "assistant".into(),
            kind: "plan".into(),
            content: content.into(),
            ts: None,
            tool_name: None,
            tool_args: None,
            collapsed: false,
            media: Vec::new(),
            blocks: Vec::new(),
        }
    }

    /// 计划文件卡条目（`kind="plan-file"`，content=路径）
    fn plan_file_msg(seq: i64, path: &str) -> crate::remote::content::SessionMessage {
        crate::remote::content::SessionMessage {
            seq,
            role: "assistant".into(),
            kind: "plan-file".into(),
            content: path.into(),
            ts: None,
            tool_name: None,
            tool_args: None,
            collapsed: false,
            media: Vec::new(),
            blocks: Vec::new(),
        }
    }

    /// codex 实机消息尾（17:19 rollout 缩录）：<proposed_plan> 升格而成的 plan 卡之后
    /// **无用户消息、无工具事件** = 计划待确认预期态在场。
    fn codex_plan_pending_page() -> crate::remote::content::MessagesPage {
        crate::remote::content::MessagesPage {
            messages: vec![
                user_msg(0),
                plan_msg(1, "# 《末班车》情感救赎版改写方案\n\n## Summary\n改写重点…"),
            ],
            truncated: false,
            cwd: None,
            older_before: None,
            codex_saved_source: None,
            dsh_model_summary: None,
        }
    }

    /// 计划之后有用户消息（"Implement the plan." 实机形态）→ 预期态清除
    fn codex_plan_consumed_page() -> crate::remote::content::MessagesPage {
        crate::remote::content::MessagesPage {
            messages: vec![user_msg(0), plan_msg(1, "# 计划"), user_msg(2), user_msg(3)],
            truncated: false,
            cwd: None,
            older_before: None,
            codex_saved_source: None,
            dsh_model_summary: None,
        }
    }

    /// 计划之后有工具事件（kimi 批准后 wire 立即落 ExitPlanMode 的 tool.call/result）
    fn plan_then_tool_event_page() -> crate::remote::content::MessagesPage {
        crate::remote::content::MessagesPage {
            messages: vec![
                user_msg(0),
                plan_msg(1, "# 计划"),
                plan_file_msg(2, "C:/u/.kimi-code/sessions/s/agents/main/plans/a.md"),
                crate::remote::content::SessionMessage {
                    seq: 3,
                    role: "assistant".into(),
                    kind: "tool-call".into(),
                    content: "ExitPlanMode".into(),
                    ts: None,
                    tool_name: Some("ExitPlanMode".into()),
                    tool_args: Some("{}".into()),
                    collapsed: true,
                    media: Vec::new(),
                    blocks: Vec::new(),
                },
                tool_result_msg(4, "Exited plan mode."),
            ],
            truncated: false,
            cwd: None,
            older_before: None,
            codex_saved_source: None,
            dsh_model_summary: None,
        }
    }

    /// codex 计划待确认全链（问题 4）：**非 Waiting**（Processing，实机 codex 不落红）
    /// + 尾部计划提案 → 审批端点门放宽到「计划预期态」：
    /// - GET available=true、`planPending=true`、options 空（y/esc 是补丁审批键位，对
    ///   计划框未取证——不得下发）、plan 正文聚合（T8 机制，前端渲染计划全文）；
    /// - 计划之后有用户消息 → 预期态消失 → available=false（任务书「下一个用户消息
    ///   注入即清除」，无新存储）。
    #[tokio::test]
    async fn codex_plan_pending_opens_approve_gate() {
        let fake = FakeInjector::ok();
        let state = question_state_with_msgs(
            fake.clone(),
            Box::new(|_, sid: &str, _| match sid {
                "sess_as" => Ok(codex_plan_pending_page()),
                "sess_at" => Ok(codex_plan_consumed_page()),
                _ => Err("无消息".to_string()),
            }),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // sess_as：Processing + 尾部计划提案 → 门放宽
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_as",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["available"], true,
            "计划预期态必须打开审批端点门（否则详情页无从「检查终端对话框」）"
        );
        assert_eq!(
            v["planPending"], true,
            "预期态随载荷下发（前端提示条的数据源）"
        );
        assert!(
            v["options"].as_array().unwrap().is_empty(),
            "计划框未读到屏读选项时不得下发映射表键位（y/esc 是补丁审批键，未取证）"
        );
        assert_eq!(
            v["plan"]["content"], "# 《末班车》情感救赎版改写方案\n\n## Summary\n改写重点…",
            "计划正文聚合（T8 机制——点检查前用户先看到计划全文）"
        );
        assert_eq!(v["plan"]["isFile"], false);
        // sess_at：计划之后有用户消息 → 预期态清除
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_at",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["available"], false,
            "计划后已有用户消息（Implement the plan.）→ 预期态清除（无新存储，尾部派生）"
        );
        assert_eq!(v["planPending"], false);
        assert!(fake.recorded_keys().is_empty(), "本用例不触任何注入路径");
    }

    /// kimi 计划审批卡（问题 3 主体）：
    /// - Waiting（实机 `interaction.request → Waiting` 红灯）+ 尾部 plan 卡（正文+文件卡）
    ///   → 门过、`planPending=true`；
    /// - **Windows 屏读拿到选项时**走 `dialog:<n>` N 选项（NavigateConfirm 键序）；
    /// - **屏读不到选项时**（CI / 非 Windows / 对话框未绘制）→ kimi 专属两态收敛：
    ///   **有计划预期态 → `available=true` + 零 options + `planPending=true`**（前端
    ///   「计划待确认」条 +「检查终端对话框」按钮——与 codex 同形态）；
    ///   无预期态（带标记的 Write/command 审批）→ `available=false` + reason 提示条。
    ///   **两态都绝不下发映射表键位**（R1-1 证伪 kimi 数字通道，默认表 options 恒空）。
    /// - **计划之后有工具事件**（批准后 wire 落 ExitPlanMode tool.call/result）→ 预期态
    ///   清除 → available=false（否则批准后卡片一直挂着）。
    ///
    /// 屏读依赖真实窗口（本测试进程无 conhost 目标）——故分支断言「屏读命中 vs 未命中」
    /// 两种合法形态，两者都必须满足「零映射键」这条硬约束。
    #[tokio::test]
    async fn kimi_plan_approval_card_never_emits_mapping_keys() {
        let fake = FakeInjector::ok();
        let state = question_state_with_msgs(
            fake.clone(),
            Box::new(|_, sid: &str, _| match sid {
                "sess_au" => Ok(crate::remote::content::MessagesPage {
                    messages: vec![
                        user_msg(0),
                        plan_msg(1, "# Plan: Create hi.txt\n\n## Goal\nCreate `hi.txt`."),
                        plan_file_msg(
                            2,
                            "C:/u/.kimi-code/sessions/wd_x/session_y/agents/main/plans/p.md",
                        ),
                    ],
                    truncated: false,
                    cwd: None,
                    older_before: None,
                    codex_saved_source: None,
                    dsh_model_summary: None,
                }),
                "sess_av" => Ok(plan_then_tool_event_page()),
                _ => Err("无消息".to_string()),
            }),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_au",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["verifiedWith"], KIMI_NEVER_TESTED,
            "kimi 映射已入表（版本随实机）"
        );
        assert_eq!(v["planPending"], true, "尾部署名计划 ⇒ 预期态在场");
        // F3-4：**kimi 审批卡一律不带 plan 正文**（任务书成文要求，两种形态都成立）
        assert_eq!(
            v["plan"],
            serde_json::Value::Null,
            "kimi 审批卡不得下发 plan 正文（F3-4；正文归 §2.2 的 kimi 正文卡）"
        );
        let options = v["options"].as_array().unwrap();
        if v["dialog"] == true {
            // 形态一：屏读命中（有真实窗口的机器）——选项全是 dialog:<n>
            assert!(!options.is_empty(), "dialog 模式下选项非空");
            for o in options {
                assert!(
                    o["id"].as_str().unwrap().starts_with("dialog:"),
                    "选项只能来自屏读（dialog:<n>）：{o}"
                );
            }
        } else {
            // 形态二：屏读未命中（CI / 非 Windows / 对话框未绘制）——「计划待确认」条：
            // available=true（这是**可操作**的卡：点检查重试）+ 零 options（无键可发）。
            // available=false + reason 是**无计划预期态**的降级
            // （见 kimi_approval_without_plan_falls_back_to_hint），两态在此分界。
            assert!(
                options.is_empty(),
                "kimi 屏读失败不得下发任何映射键位（R1-1 数字通道不可依赖）"
            );
            assert!(
                v["reason"].is_null(),
                "计划待确认条不走严格档 reason 通道（reason 是 available=false 的）"
            );
        }
        // sess_av：计划之后有工具事件 → 预期态清除（批准后卡片不得挂死）
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_av",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["planPending"], false,
            "计划之后已有工具事件（批准后 wire 落 ExitPlanMode 回执）→ 预期态清除"
        );
        assert!(fake.recorded_keys().is_empty(), "本用例不触任何注入路径");
    }

    /// kimi 审批的**另一态**：命中审批但**无计划预期态**（带标记的 Write/command 审批
    /// ——R1-3 实测 kimi 有 `▶ Write this file?` 四选项工具批准框）→ 屏读不到选项时
    /// 不给「计划待确认」条（那不是计划），走**降级提示条**（available=false + reason）：
    /// 无键可发（R1-1），指引去终端（§2.8）。
    ///
    /// 夹具：sess_ba = kimi Waiting + **审批等待标记**（走标记路径跳过 detect）+ 消息页
    /// 无计划（历史工具事件）→ 预期态不成立。
    #[tokio::test]
    async fn kimi_approval_without_plan_falls_back_to_hint() {
        let fake = FakeInjector::ok();
        let state = question_state_with_msgs(
            fake.clone(),
            Box::new(|_, sid: &str, _| match sid {
                // 无计划类消息（纯工具往返）→ 预期态不成立
                "sess_ba" => Ok(crate::remote::content::MessagesPage {
                    messages: vec![
                        user_msg(0),
                        crate::remote::content::SessionMessage {
                            seq: 1,
                            role: "assistant".into(),
                            kind: "tool-call".into(),
                            content: "Write".into(),
                            ts: None,
                            tool_name: Some("Write".into()),
                            tool_args: Some(r#"{"path":"hi.txt"}"#.into()),
                            collapsed: true,
                            media: Vec::new(),
                            blocks: Vec::new(),
                        },
                    ],
                    truncated: false,
                    cwd: None,
                    older_before: None,
                    codex_saved_source: None,
                    dsh_model_summary: None,
                }),
                _ => Err("无消息".to_string()),
            }),
        );
        persist_named_device(&state, "mm", "测试设备");
        state.store.with(|conn| {
            crate::database::dao::approval_wait::mark(conn, "kimi", "sess_ba", 1_000, "工具审批")
        });
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_ba",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        if v["available"] == true {
            // 屏读命中（真实窗口机器）：dialog 选项齐即可（本用例只锁「无计划不误导」）
            assert_eq!(v["dialog"], true);
            assert_eq!(v["planPending"], false, "无计划消息 → 预期态不成立");
            assert!(v["plan"].is_null(), "无计划消息 → 不下发 plan 主体");
        } else {
            assert_eq!(
                v["planPending"], false,
                "无计划预期态 → 不得渲染「计划待确认」条（那不是计划）"
            );
            assert!(
                v["reason"].as_str().is_some_and(|s| !s.is_empty()),
                "无计划预期态的降级必须给中文提示条（available=false + reason）"
            );
            assert!(
                v["options"].as_array().unwrap().is_empty(),
                "无键可发（R1-1）——提示条形态零选项"
            );
        }
        assert!(fake.recorded_keys().is_empty());
    }

    // ==== 丁T2 复评修复（F3-2/F3-3/F3-4/F3-5）====

    /// **F3-2（Critical）**：`POST /session-approve` 的门必须与 GET **同口径**——
    /// codex 计划待确认的真机状态是 **Idle + 无标记**，只放宽 GET 会让卡片挂上后
    /// **点 N 选项必回 409 not_waiting**（用户点了等于没点）。
    ///
    /// 夹具：sess_bb = codex **Idle** + 尾部计划提案（真机形态）。
    /// 断言：GET available=true + planPending；POST `dialog:1` 直达投递（200 key_sent
    /// + 注入器收到 VK 数字 '1'——本测试进程无真实窗口，屏读恒失败，故用**映射表键位
    /// 不可用**的 codex 计划形态……见下注）。
    ///
    /// **注（为什么断言「投递被尝试」而非具体键）**：计划框的真实交互依赖屏读
    /// （Windows 可见窗口），CI 无窗口 → `dialog_options=None` → 选项为空；故本用例
    /// 断言的是 **POST 越过了 not_waiting 门**（错误码不再是 not_waiting，而是走到
    /// 映射/选项层），这才是 F3-2 的缺陷面。键序列投递的成功路径由既有
    /// `approve_sends_key`（Waiting 会话）与 `dialog:<n>` 用例覆盖。
    #[tokio::test]
    async fn codex_plan_pending_opens_approve_post_gate() {
        let fake = FakeInjector::ok();
        let state = question_state_with_msgs(
            fake.clone(),
            Box::new(|_, sid: &str, _| match sid {
                "sess_bb" => Ok(codex_plan_pending_page()),
                "sess_bc" => Ok(codex_plan_consumed_page()),
                _ => Err("无消息".to_string()),
            }),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // 前置：GET 可用（与既有 codex 用例一致）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_bb",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], true, "GET 门（既有）");
        // **F3-2 核心断言 + N1 收口**：POST 映射表 id → 必须**越过 not_waiting 门**
        // （否则 F3-2 未修），但被 N1 拒为 no_mapping（404）——两个错误码的差异正是
        // 「门已放宽 ∧ 输入面已收窄」的判据：not_waiting 来自门之前，no_mapping 来自
        // 门之后。**零注入**是 N1 的核心（修前该组合注入 `y`）。
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_bb","optionId":"approve"}"#),
            ))
            .await
            .unwrap();
        let status = r.status();
        let body = body_string(r).await;
        assert!(
            !body.contains("not_waiting"),
            "F3-2：计划预期态下 POST 必须越过 not_waiting 门（实得 {body}）"
        );
        assert_eq!(
            status, 404,
            "N1：越过门后映射表 id 必须被拒（no_mapping；修前是 200 key_sent + 注入 y）：{body}"
        );
        assert!(body.contains("no_mapping"), "{body}");
        assert!(
            fake.recorded_keys().is_empty(),
            "N1：计划预期态下映射键位零注入（修前实测注入 (63,\"y\")）：{:?}",
            fake.recorded_keys()
        );
        // 反向锁：尾无计划（计划已被用户消息消费）→ POST 照旧 409 not_waiting
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_bc","optionId":"approve"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            409,
            "反向锁：codex 的 Idle 本身不等于放行——尾部无可确认计划时 POST 仍须 409"
        );
        assert!(body_string(r).await.contains("not_waiting"));
        assert!(
            fake.recorded_keys().is_empty(),
            "反向锁：全用例零注入（409 与 404 两条路径都不出手）"
        );
    }

    /// **N1（复审 Important）**：计划预期态下 POST **只放行 `dialog:<n>`**。
    ///
    /// 端点上两种拒绝都收敛成 `no_mapping`，故本用例锁的是**「映射 id 被拒 + 零注入」**
    /// 这一半（可观测面）；另一半「`dialog:<n>` 仍被接受」由纯函数单测
    /// `plan_pending_post_accepts_dialog_options_only` 锁住——**CI 无法观测 dialog 的
    /// 通过路径**（屏读依赖真实可见窗口：非 Windows 恒 None，Windows 上假 pid 的
    /// AttachConsole 必失败），如实申报。
    ///
    /// 对照面（kimi 同锁）：kimi 的计划审批同样在预期态下——其映射表 options 本就为空，
    /// 但 KV 定制可能给出非空表，故 N1 的收敛点在 kimi 上同样成立（本用例用 codex，
    /// 因为它的默认表**有** `approve="y"`，正是插桩实测命中的键）。
    #[tokio::test]
    async fn plan_pending_post_rejects_mapped_option_ids() {
        let fake = FakeInjector::ok();
        let state = question_state_with_msgs(
            fake.clone(),
            Box::new(|_, sid: &str, _| match sid {
                "sess_bg" => Ok(codex_plan_pending_page()),
                _ => Err("无消息".to_string()),
            }),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // 逐一遍历默认表全部 id + 若干域外 id：预期态下一律 no_mapping + 零注入
        for option_id in [
            "approve",
            "reject",
            "bogus",
            "y",
            "esc",
            "dialog",
            "dialogx:1",
        ] {
            let r = app
                .clone()
                .oneshot(req(
                    "POST",
                    "/m/api/v1/session-approve",
                    Some("mam_device=mm"),
                    Some(&format!(
                        r#"{{"sessionId":"sess_bg","optionId":"{option_id}"}}"#
                    )),
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 404, "{option_id}：预期态必须拒为 no_mapping");
            assert!(body_string(r).await.contains("no_mapping"), "{option_id}");
        }
        assert!(
            fake.recorded_keys().is_empty(),
            "N1：预期态下任何映射 id 都零注入：{:?}",
            fake.recorded_keys()
        );
    }

    /// **N1 反向锁**：`Waiting` 态的**既有映射键路径零回归**——同一端点、同一会话族，
    /// 状态换成 Waiting（或带审批标记）时映射表 id 照常投递。
    ///
    /// 用 sess_bh（claude Waiting + 审批标记）——它的映射表
    /// `approve="1"` 是 M8R 实证键位，POST 必须 200 key_sent 且注入 `1`。
    #[tokio::test]
    async fn waiting_state_post_still_delivers_mapped_keys() {
        let fake = FakeInjector::ok();
        let state = question_state_with_msgs(
            fake.clone(),
            Box::new(|_, sid: &str, _| match sid {
                "sess_bh" => Ok(crate::remote::content::MessagesPage {
                    messages: vec![user_msg(0), plan_msg(1, "# 执行计划")],
                    truncated: false,
                    cwd: None,
                    older_before: None,
                    codex_saved_source: None,
                    dsh_model_summary: None,
                }),
                _ => Err("无消息".to_string()),
            }),
        );
        persist_named_device(&state, "mm", "测试设备");
        state.store.with(|conn| {
            crate::database::dao::approval_wait::mark(conn, "claude", "sess_bh", 1_000, "计划批准")
        });
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_bh","optionId":"approve"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert!(body_string(r).await.contains("key_sent"));
        assert_eq!(
            fake.recorded_keys(),
            vec![(69u32, "1".to_string())],
            "N1 反向锁：非预期态（标记路径）的映射键位路径零回归"
        );
    }

    /// **N3（复审 Minor）**：F3-2 的**短路序/零 IO 口径**必须有回归锁——复审实测
    /// 「删掉 `&& !marked && status != Waiting` 两个守卫（变成无条件读页）」时**全套 lib
    /// 仍全绿**，即成本口径无保护（代码与注释都对，但将来有人调 `&&` 顺序不会红）。
    ///
    /// 修法：用**计数 message_source** 断言读页次数——这是本条口径唯一可观测的面。
    /// 五个场景覆盖全部短路臂与唯一的价值臂：
    /// - **Waiting ∧ 计划族**（sess_bi：codex Waiting）→ 门由状态满足 → **零读页**；
    /// - **标记态 ∧ 计划族**（sess_bj：codex Idle + 审批标记）→ 门由标记满足 → **零读页**；
    /// - **非计划族**（sess_bk：claude Idle + 尾部计划）→ 族收窄 → **零读页**；
    /// - **计划族 ∧ Idle ∧ 无标记 ∧ 尾部有计划**（sess_bb）→ 读**恰好一次**（价值臂）；
    /// - **计划族 ∧ Idle ∧ 无标记 ∧ 尾部无计划**（sess_bc）→ 读恰好一次后判 false
    ///   → 409（确认「读一次就够」）。
    ///
    /// **计数语义**：计数 `message_source` 的**调用次数**（不是成功次数）——桩返回 Err
    /// 也计数（`ok()` 的失败路径同样是一次调用尝试）。用 Err 桩让用例不依赖消息内容，
    /// 把断言收敛到「读没读」这一个自由度；需要「尾部有计划」的两例才给真页。
    #[tokio::test]
    async fn post_plan_pending_read_page_only_when_needed() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc as StdArc;

        let fake = FakeInjector::ok();
        let calls = StdArc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let state = question_state_with_msgs(
            fake.clone(),
            Box::new(move |_, sid: &str, _| {
                counter.fetch_add(1, Ordering::SeqCst);
                // 只有「尾部有计划」的两个 id 给真页，其余给 Err（Err = 判据不成立）
                match sid {
                    "sess_bb" => Ok(codex_plan_pending_page()),
                    "sess_bc" => Ok(codex_plan_consumed_page()),
                    _ => Err("计数桩：不提供内容".to_string()),
                }
            }),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());

        // ① Waiting ∧ 计划族（codex）→ 状态门满足，`||` 短路在读页之前
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_bi","optionId":"approve"}"#),
            ))
            .await
            .unwrap();
        let s1 = r.status();
        assert_ne!(s1, 404, "Waiting 态映射存在 → 不该 no_mapping");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "N3：Waiting 态满足门 → 零读页（`status != Waiting` 守卫）"
        );

        // ② 标记态 ∧ 计划族（codex Idle + 审批标记）→ 门由标记满足
        state.store.with(|conn| {
            crate::database::dao::approval_wait::mark(conn, "codex", "sess_bj", 1_000, "工具审批")
        });
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_bj","optionId":"approve"}"#),
            ))
            .await
            .unwrap();
        assert_ne!(r.status(), 409, "标记态不该 409 not_waiting");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "N3：标记态满足门 → 零读页（`!marked` 守卫）"
        );

        // ③ 非计划族（claude Idle + 尾部计划）→ 族收窄，**恒不读页**
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_bk","optionId":"approve"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 409, "非计划族 + 非 Waiting → 既有 409 口径");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "N3：非计划族工具恒不读页（`plan_dialog_family` 守卫——claude 零额外 IO）"
        );

        // ④ **价值臂**：计划族 ∧ Idle ∧ 无标记 ∧ 尾部有计划 → 读**恰好一次**并放行
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_bb","optionId":"approve"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            404,
            "预期态下映射 id 被 N1 拒（此处只验读页次数）"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "N3 价值臂：唯一需要读页的形态 → 恰好一次（F3-2 的用武之地）"
        );

        // ⑤ 计划族 ∧ Idle ∧ 无标记 ∧ 尾部无计划 → 读一次后判 false → 409（不重读）
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_bc","optionId":"approve"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 409);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "N3：尾部无计划的计划族会话 → 读一次即判 false（不重读）"
        );
    }

    /// **丁T2 互斥（无标记路径）**：kimi 的审批在场 → 问答卡不可用（硬约束① 扩到
    /// kimi 新卡）。
    ///
    /// **可达态说明（为什么不构造「计划 + 待决 AUQ」）**：kimi 的交互是**阻塞式**——
    /// 问答未答完时模型不可能提出计划，故「尾部计划提案 ∧ 尾部待决 AUQ」在真实 wire
    /// 里不可达（真实序列：AUQ tool.call → interaction.request → resolved → tool.result；
    /// 计划审批序列：Write plan → interaction.request(plan_review) → resolved →
    /// ExitPlanMode）。**真实可达的错位双卡**来自**陈旧问答标记**：kimi 的
    /// `question_wait_marks` 行靠清除事件删除，兔维斯 未运行/清除事件丢失时会残留
    /// （`tuvis.db` 现状即 `question_wait_marks` 表空、kimi 无标记通道的实证背景）——
    /// 此时**批准在等计划确认、问答卡却按陈旧标记冒出来**，正是本门要拦的形态。
    ///
    /// 夹具：kimi 会话 + 播种问答标记（通道 A）+ 尾部计划提案（预期态）→ 问答必须
    /// 不可用、审批照常可用；反向锁：尾部计划之后有工具事件（审批窗口已关）→ 问答
    /// 照常可用（陈旧标记仍走既有通道 A —— 本门**不**扩大压制面）。
    #[tokio::test]
    async fn kimi_plan_pending_blocks_question_card() {
        let fake = FakeInjector::ok();
        let state = question_state_with_msgs(
            fake.clone(),
            Box::new(|_, sid: &str, _| match sid {
                // 审批在场：尾部是计划提案（其前可能有历史工具事件，不影响判据）
                "sess_aw" => Ok(crate::remote::content::MessagesPage {
                    messages: vec![
                        user_msg(0),
                        plan_msg(1, "# 上一版计划"),
                        tool_result_msg(2, "Wrote 400 bytes to …/plans/a.md"),
                        plan_msg(3, "# 新版计划（审批中）"),
                    ],
                    truncated: false,
                    cwd: None,
                    older_before: None,
                    codex_saved_source: None,
                    dsh_model_summary: None,
                }),
                // 审批已关：计划之后有工具事件（ExitPlanMode 回执）→ 预期态清除
                "sess_ax" => Ok(plan_then_tool_event_page()),
                _ => Err("无消息".to_string()),
            }),
        );
        persist_named_device(&state, "mm", "测试设备");
        // 陈旧问答标记（通道 A 形态）：两会话都播——sess_aw 应被预期态门拦下，
        // sess_ax 应照常出卡（反向锁：不扩大压制面）
        for sid in ["sess_aw", "sess_ax"] {
            state.store.with(|conn| {
                crate::database::dao::question_wait::mark(
                    conn,
                    "kimi",
                    sid,
                    1_000,
                    "等待回答",
                    Some(KIMI_Q_PAYLOAD),
                )
            });
        }
        let app = router(state.clone());
        // sess_aw：kimi 审批在场（尾部计划）→ 问答不可用（陈旧标记被压）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=sess_aw",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["available"], false,
            "kimi 审批在场（尾部计划提案）→ 问答卡不可用（硬约束① 扩面，无标记路径）"
        );
        assert!(v["questions"].as_array().unwrap().is_empty());
        // 问答 POST 同源拒绝（双卡错位的注入面同样关死）
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_aw","action":"select","index":0}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 409);
        assert!(body_string(r).await.contains("no_question"));
        assert!(fake.recorded_keys().is_empty(), "问答键零出手");
        // **审批侧不在本用例断言（如实申报）**：播种的陈旧问答标记会先撞上既有
        // 硬约束①（`question_marked → 审批不可用`，批次乙 T8 的隔离规则），故本夹具下
        // 审批也判不可用。**该优先级未动**（本轮不改批次丙的隔离裁决）——代价是
        // 「陈旧标记 + 计划待确认」时两张卡都不出；受益面是「真问答在场时审批卡绝不
        // 误出」的安全面保持原样。审批侧可用性由
        // `kimi_plan_approval_card_never_emits_mapping_keys`（无标记形态）覆盖。
        //
        // sess_ax 反向锁：审批窗口已关 → 问答照常可用（陈旧标记走既有通道 A）
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=sess_ax",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["available"], true,
            "审批窗口已关（计划后有工具事件）→ 问答照常可用（门不扩大压制面）"
        );
        assert_eq!(v["source"], "mark");
    }

    /// **丁T1 复评 F-3 端到端**：opencode 的问答销卡信号——走**真实 reader**
    /// （`read_opencode_messages_impl` + tempdir 内的 opencode.db），不复刻 reader 产物。
    ///
    /// 根因回顾：opencode reader 原先只产 tool-call 不产 tool-result → 问答端点的
    /// 「其后无 tool-result」判据恒真 → **已答完的问题仍 available=true，卡片不消失**。
    /// 修法：reader 对问答类部件的终态（completed/error）补一条 tool-result。
    ///
    /// 夹具（2026-09-21 本机 part 表实测形态）：sess_ap = running（待决）、
    /// sess_aq = completed + metadata.answers（已答）。message_source 经
    /// `read_session_messages_impl` 指向 tempdir home（零接触真实 ~/.local）。
    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn opencode_question_availability_follows_part_status() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join(".local/share/opencode/opencode.db");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part (message_id TEXT, session_id TEXT, data TEXT, time_created INTEGER);",
        )
        .unwrap();
        let q_input = r#"{"questions":[{"header":"Build output folder","question":"Which folder?","options":[{"label":"dist","description":"d"},{"label":"out","description":"o"}]}]}"#;
        for (ses, mid, status, extra) in [
            ("sess_ap", "m_ap", "running", String::new()),
            (
                "sess_aq",
                "m_aq",
                "completed",
                r#","metadata":{"answers":[["out"]],"truncated":false},"output":"{\"answers\":[[\"out\"]]}""#
                    .to_string(),
            ),
        ] {
            conn.execute(
                "INSERT INTO message (id, session_id, time_created, data) VALUES (?1, ?2, 100, '{\"role\":\"assistant\"}')",
                rusqlite::params![mid, ses],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO part (message_id, session_id, data, time_created) VALUES (?1, ?2, ?3, 1783326720870)",
                rusqlite::params![
                    mid,
                    ses,
                    format!(
                        r#"{{"type":"tool","tool":"question","state":{{"status":"{status}","input":{q_input}{extra}}}}}"#
                    )
                ],
            )
            .unwrap();
        }
        drop(conn);

        // 会话夹具：question_state 已含 sess_ap/aq（Waiting），此处把 pid 对上；
        // message_source 走真实 reader（home = tempdir）
        let home = tmp.path().to_path_buf();
        let fake = FakeInjector::ok();
        let state = question_state_with_msgs(
            fake.clone(),
            Box::new(move |tool: &str, sid: &str, limit: usize| {
                crate::remote::content::read_session_messages_impl(
                    &home, None, None, tool, sid, limit, 0,
                )
            }),
        );
        persist_named_device(&state, "mm", "测试设备");
        // 本用例验证旧屏读/注入契约，明确选择兼容策略。
        crate::services::opencode_native::policy::write_policy(
            &state.store,
            crate::services::opencode_native::policy::OpenCodeInteractionPolicy::LegacyCompatible,
        )
        .unwrap();
        let app = router(state.clone());

        // 待决（running）→ available=true（卡该出，且不得被自己误销）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=sess_ap",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["available"], true,
            "待决的 opencode 问答必须可用（待决窗口内不得被误销）"
        );
        assert_eq!(v["source"], "scan");

        // 已答（completed + answers）→ available=false（销卡信号生效）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=sess_aq",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["available"], false,
            "已答的 opencode 问答必须不可用（F-3：reader 补的 tool-result 销卡信号）"
        );
        // 已答 → 审批侧也不被问答压制（硬约束① 的反向：已答不再构成「问答在场」）
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_aq",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        // opencode 不在默认映射表 → 无映射 → available=false（但不是被问答压的）；
        // 关键断言是它不 panic 且路径可达（映射缺失与问答隔离是两根轴）
        assert_eq!(v["reason"], serde_json::Value::Null);
        assert!(fake.recorded_keys().is_empty(), "本用例不触注入");
    }
    #[tokio::test]
    async fn question_mark_bad_payload_falls_through() {
        let fake = FakeInjector::ok();
        let state = question_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        state.store.with(|conn| {
            crate::database::dao::question_wait::mark(
                conn,
                "claude",
                "sess_ab",
                1_000,
                "等待回答",
                Some("not-json"),
            )
        });
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=sess_ab",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["available"], false,
            "标记载荷损坏且通道 B 未命中 → 不可用（不误报）"
        );
    }

    /// P3 审计动作词表（Task 7 P3c）：KV 定制映射含域外 id=other 的选项 → POST
    /// session-approve 照发键位（x）→ 审计 action 收敛为 "key"（W5 词表 send|queue|
    /// flush|jump|retract|approve|reject|fail|key|open——open 已随 Task 11 一键
    /// resume 兑现，批次乙 T8 再追加 answer（问答端点，锁定见 question_answer_* 族），
    /// 批次丙 T6 追加 mode，**丁T3 追加 slash**（裁2 斜杠命令裸注入的溯源动作，
    /// 锁定见 `slash_message_bare_injects_and_audits_slash` / `slash_message_queued_keeps_bare_form_and_slash_action` 两用例）——
    /// 之外的域外 id 不得原样进审计
    /// action 列——key 是本次新增的收敛动作）且不 panic；域外 warn 在实现侧 log，
    /// 测试不断言日志。
    /// KV 经内存库 seed（DeviceStore 缝，零接触真实 ~/.tuvis）；sess_j 全测试集唯一
    /// id（守卫 id 立规）。前端 AuditLogSection「action 原样小写展示」契约不受影响。
    #[tokio::test]
    async fn audit_action_vocab() {
        let fake = FakeInjector::ok();
        let state = approve_state(fake.clone(), Some(APPROVE_HIT_MSG));
        // 定制映射 seed 进本测试自己的内存库（其他测试的 memory 库互不可见，零互染）
        state.store.with(|c| {
            crate::database::dao::settings::set_setting_conn(
                c,
                crate::inject::approve::KV_KEY,
                r#"[{"tool":"claude","verified_with":"2.1.251",
  "prompt_markers":["do you want to proceed"],
  "options":[{"id":"approve","label":"允许","key":"1"},
             {"id":"reject","label":"拒绝","key":"esc"},
             {"id":"other","label":"其他","key":"x"}]}]"#,
            )
        });
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_j","optionId":"other"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"key_sent\""),
            "域外 id 命中定制映射照发键位：{body}"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(20u32, "x".to_string())],
            "域外 id 选项的键位照映射投递"
        );
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].action, "key", "域外 id 审计 action 收敛为 key");
        assert_eq!(audits[0].result, "ok");
        assert_eq!(audits[0].session_id, "sess_j");
    }

    /// 严格档（M9R Task 10 裁决：未取证不出键，probe-pending 恒判漂移）：KV seed
    /// verified_with="probe-pending" 的 codex 定制映射（复用 Task 7 audit_action_vocab 的
    /// store.with 内存库 seed 模式，零接触真实 ~/.tuvis）→
    /// - GET session-approve-options：available=false + options 空 + reason=「键位待实测确认，
    ///   请用普通发送」（前端 ApproveCard 契约：available=false 且带 reason → 只渲染提示条）
    ///   ——即使 sess_k 处 Waiting 且 last_message 命中 marker；
    /// - POST session-approve：404 no_mapping（未取证=映射缺失，降级走普通发送），键位
    ///   永不出手。
    /// sess_k 全测试集唯一 id（守卫 id 立规）。
    #[tokio::test]
    async fn probe_pending_strict_policy() {
        let fake = FakeInjector::ok();
        let state = approve_state(fake.clone(), Some(APPROVE_HIT_MSG));
        // probe-pending 定制映射 seed 进本测试自己的内存库（其他测试的 memory 库互不可见）
        state.store.with(|c| {
            crate::database::dao::settings::set_setting_conn(
                c,
                crate::inject::approve::KV_KEY,
                r#"[{"tool":"codex","verified_with":"probe-pending",
  "prompt_markers":["would you like to make the following"],
  "options":[{"id":"approve","label":"允许","key":"y"},
             {"id":"reject","label":"拒绝","key":"esc"}]}]"#,
            )
        });
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // GET：Waiting + detect 命中（sess_k last_message 即 codex 弹框标题原文）仍压为不可批
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_k",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], false, "probe-pending 严格档恒不可批");
        assert!(
            v["options"].as_array().unwrap().is_empty(),
            "严格档不下发选项（键位与选项均不出键）"
        );
        assert_eq!(
            v["reason"], "键位待实测确认，请用普通发送",
            "严格档必须下发降级原因（前端提示条渲染契约）"
        );
        assert_eq!(v["verifiedWith"], "probe-pending");
        assert_eq!(v["drift"], true, "probe-pending 恒判漂移");
        // POST：404 no_mapping（未取证=映射缺失），零按键投递
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_k","optionId":"approve"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 404);
        assert!(body_string(r).await.contains("no_mapping"));
        assert!(fake.recorded_keys().is_empty(), "严格档不得有任何按键投递");
    }

    /// 质量评审补锁：非严格不可批三形态（非 Waiting / detect 未命中 / 无映射）的
    /// reason 恒为 null——锁定前端 ApproveCard 契约「available=false 且无 reason →
    /// 卡自隐」（reason 只属严格档 probe-pending 语义，不得挪作普通不可批提示）。
    #[tokio::test]
    async fn non_strict_unavailable_reason_is_null() {
        let state_hit = approve_state(FakeInjector::ok(), Some(APPROVE_HIT_MSG));
        persist_named_device(&state_hit, "mm", "测试设备");
        let app_hit = router(state_hit);
        // 非 Waiting（sess_b Processing）→ reason null
        let r = app_hit
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_b",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], false);
        assert_eq!(
            v["reason"],
            serde_json::Value::Null,
            "非 Waiting 不得带 reason（自隐契约）"
        );
        // 无映射（sess_d zcode）→ reason null
        let r = app_hit
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_d",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], false);
        assert_eq!(
            v["reason"],
            serde_json::Value::Null,
            "无映射不得带 reason（自隐契约）"
        );
        // detect 未命中（state_miss：sess_a last_message="无关"）与无 last_message
        // （sess_e 夹具原样恒 None）→ reason null
        let state_miss = approve_state(FakeInjector::ok(), Some("无关"));
        persist_named_device(&state_miss, "mm", "测试设备");
        let app_miss = router(state_miss);
        for sid in ["sess_a", "sess_e"] {
            let r = app_miss
                .clone()
                .oneshot(req(
                    "GET",
                    &format!("/m/api/v1/session-approve-options?session_id={sid}"),
                    Some("mam_device=mm"),
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 200, "{sid}");
            let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
            assert_eq!(v["available"], false, "{sid}");
            assert_eq!(
                v["reason"],
                serde_json::Value::Null,
                "{sid} 不可批不得带 reason（自隐契约）"
            );
        }
    }

    /// 质量评审补锁（现实现选定行为定格）：严格档 hint 与 detect 命中无关——probe-pending
    /// 映射 + last_message 与任何 marker 无关（sess_l）仍下发 reason。提示条语义=键位
    /// 取证状态（未取证），非「审批中」判定；防后人把严格档短路「修」到 detect 之后
    /// （那会让 detect-miss 的真审批会话完全无提示）。
    #[tokio::test]
    async fn probe_pending_hint_even_on_detect_miss() {
        let fake = FakeInjector::ok();
        let state = approve_state(fake.clone(), Some(APPROVE_HIT_MSG));
        // probe-pending 定制映射 seed 进本测试自己的内存库（与其他测试零互染）
        state.store.with(|c| {
            crate::database::dao::settings::set_setting_conn(
                c,
                crate::inject::approve::KV_KEY,
                r#"[{"tool":"codex","verified_with":"probe-pending",
  "prompt_markers":["would you like to make the following"],
  "options":[{"id":"approve","label":"允许","key":"y"}]}]"#,
            )
        });
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state);
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_l",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], false);
        assert!(
            v["options"].as_array().unwrap().is_empty(),
            "detect 未命中选项恒空"
        );
        assert_eq!(
            v["reason"], "键位待实测确认，请用普通发送",
            "detect 未命中严格档 hint 仍下发（短路序定格）"
        );
        assert!(fake.recorded_keys().is_empty(), "查询端点零按键投递");
    }

    // ==== M6R–M9R Task 11：session-open 端点（R5 一键 resume）====
    // 零污染 + 零真开窗：spawn 缝（RemoteState.resume_spawner）注入记录型假
    // spawner；会话快照/设备表/审计全走注入缝与内存库，不触真实 ~/.tuvis。

    /// Task 11 记录型假 spawner：克隆记录 SpawnSpec 不真开窗（R5 硬约束：
    /// spawner 缝使端点测试不真开窗；Windows 实开窗验证归用户手工/后续验收）
    struct RecordingSpawner(
        std::sync::Arc<std::sync::Mutex<Vec<crate::inject::resume::SpawnSpec>>>,
    );

    impl RecordingSpawner {
        fn new() -> Self {
            Self(std::sync::Arc::new(std::sync::Mutex::new(Vec::new())))
        }
        fn seam(&self) -> std::sync::Arc<crate::inject::resume::SpawnFn> {
            let log = self.0.clone();
            std::sync::Arc::new(move |spec: &crate::inject::resume::SpawnSpec| {
                log.lock().unwrap().push(spec.clone());
                Ok(())
            })
        }
        /// 评审 I3：恒败 spawner（照常记录后报 Err）——驱动 200-failed 分支测试
        fn seam_failing(
            &self,
            err: &'static str,
        ) -> std::sync::Arc<crate::inject::resume::SpawnFn> {
            let log = self.0.clone();
            std::sync::Arc::new(move |spec: &crate::inject::resume::SpawnSpec| {
                log.lock().unwrap().push(spec.clone());
                Err(err.to_string())
            })
        }
        fn recorded(&self) -> Vec<crate::inject::resume::SpawnSpec> {
            self.0.lock().unwrap().clone()
        }
    }

    /// macOS 端点路径固定接生产效果回查探针（open_session_terminal_with →
    /// open_macos_with → macos_effect_probe：轮询进程表 3s 找 resume 特征子串，
    /// resume_effect_in_snapshot 按 cmd 拼接串 contains 命中）。spawner 假体 Ok
    /// 后若探针未命中，双通道按「死窗」级联 failed——既有
    /// session_open_endpoint_opens_and_audits 预存失败即此根因（task-3-report）。
    /// 故出手时顺手种一个 argv 携 resume 特征的暗桩进程（`sh -c "sleep 5 # 特征"`，
    /// 首轮/次轮采样即命中；5s > 3s 回查窗自灭，非终端窗口——「零真开窗」约束
    /// 不破，~/.tuvis 零污染）。非 macOS 平台无回查探针，运行时 no-op。
    /// 共享作用域（原 nested 于 session_open_archive_fallback_tests，常红修复
    /// 时上提）：opens_and_audits 与归档回退两类 session-open 测试同用。
    fn spawn_effect_decoy(resume_cmd: &str) {
        if !cfg!(target_os = "macos") {
            return;
        }
        // F4 修正（活体实测）：旧形态 `sleep 5 # {sig}` 会被 /bin/sh **exec 替换**
        // （单简单命令优化 → 进程 argv 变为 `sleep 5`，特征从进程表消失——效果回查
        // 恒假阴性；此前测试「时过时不过」实为外层 shell 命令行偶含特征串的污染，
        // 2026-11-17 F4 轮以 ps 实拍定案）。改用 M7 隔离活体已验证的复合命令形态
        // （`sleep N & wait # sig`：复合命令不可 exec 优化，sh fork+wait 存活，
        // 原始 argv（含特征）全程在进程表——resume.rs live 测试注释同款结论）。
        let _ = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("sleep 5 & wait # {resume_cmd}"))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }

    /// Task 11 专用 state：会话夹具独占 id（守卫 id 立规的防串键纪律同源）——
    /// sess_m（claude Waiting 正常 cwd）/ sess_n（claude Waiting 空白 cwd）/
    /// sess_o（workbuddy Idle，未入 resume 命令表）；spawner 注入记录型假体。
    /// 其余缝与 inject_state 同口径（内存库，零接触真实 ~/.tuvis）。
    fn open_state(spawner: std::sync::Arc<crate::inject::resume::SpawnFn>) -> Arc<RemoteState> {
        open_state_with_home(spawner, None)
    }

    /// T3 带 home 注入的 state 变体：home_source 消费注入值——信任归一用例注入
    /// tempdir home（携假 ~/.claude.json，零接触真实主目录）；None = 既有用例
    /// 直跳过归一。调用方持 TempDir 存活于测试作用域即可（state 只存路径串）。
    fn open_state_with_home(
        spawner: std::sync::Arc<crate::inject::resume::SpawnFn>,
        home: Option<std::path::PathBuf>,
    ) -> Arc<RemoteState> {
        let mut sess_m = inj_sess(
            "sess_m",
            crate::session::AgentType::Claude,
            30,
            crate::session::SessionStatus::Waiting,
        );
        sess_m.project_path = "/tmp/proj-m".into();
        let mut sess_n = inj_sess(
            "sess_n",
            crate::session::AgentType::Claude,
            31,
            crate::session::SessionStatus::Waiting,
        );
        sess_n.project_path = "  ".into();
        let sess_o = inj_sess(
            "sess_o",
            crate::session::AgentType::WorkBuddy,
            32,
            crate::session::SessionStatus::Idle,
        );
        let sessions = vec![sess_m, sess_n, sess_o];
        Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new({
                let sessions = sessions.clone();
                move || crate::session::SessionsResponse {
                    sessions: sessions.clone(),
                    total_count: sessions.len(),
                    waiting_count: 0,
                }
            }),
            fresh_session_source: Box::new(move || crate::session::SessionsResponse {
                sessions: sessions.clone(),
                total_count: sessions.len(),
                waiting_count: 0,
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            resume_spawner: spawner,
            // C6：create 缝束缺省 stub（仅 session-create 用例就地覆盖）
            create_hub: create_hub_stub(),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            // 丁T3：本组测试的对话框在场探针缺省「无法判定」（None）——控制类注入
            // 照常投递；「在场即拒」的用例就地建 state 覆盖为假体（见 mode_switch_* 用例）
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| serde_json::Value::Null),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            // T3：home_source 消费注入值（信任归一用例 = tempdir home；None = 跳过）
            home_source: Box::new(move || home.as_ref().map(|p| p.to_string_lossy().to_string())),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: std::sync::Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            desktop_language: Default::default(),
            // 任务 8：OpenCode 原生交互中枢——测试禁用默认（惰性容器，零 IO；本组用例不触原生路由）
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
        })
    }

    /// 一键 resume 出手：200 opening + no-store + spawner 收到命令表产物 +
    /// 审计 action=open result=ok；无 cookie → 403（PIN gate 照旧覆盖）
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn session_open_endpoint_opens_and_audits() {
        let spawner_rec = RecordingSpawner::new();
        let state = open_state(spawner_rec.seam());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // 无 cookie → 403（nest 内层 gate 结构性覆盖新端点）
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open",
                None,
                Some(r#"{"sessionId":"sess_m"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "session-open 必须过 PIN 门禁");
        // 有 cookie → 200 opening + no-store。出手前种 argv 携特征的暗桩进程：
        // 生产效果回查探针（macos_effect_probe）要在进程表里找到 resume 特征才判
        // opening——无窗测试环境不种桩必级联 failed（本测试原常红根因之一，见
        // spawn_effect_decoy 注）。非 macOS 平台 no-op。
        spawn_effect_decoy("claude --resume sess_m");
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_m"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(
            r.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store"),
            "打开回执是门禁下私有写路径，禁止中间层缓存"
        );
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"opening\""),
            "一键 resume 应回执 opening：{body}"
        );
        // spawner 恰被调用一次，携带命令表产物（wt/conhost 分支的平台差异不断言）
        let recorded = spawner_rec.recorded();
        assert_eq!(recorded.len(), 1, "spawner 恰被调用一次");
        match &recorded[0] {
            crate::inject::resume::SpawnSpec::Windows { args, cwd, .. } => {
                assert!(
                    args.iter().any(|a| a == "claude --resume sess_m"),
                    "spawn 计划必须携带 claude 的 resume 命令：{:?}",
                    recorded[0]
                );
                // 评审 I1：cwd 进 spec（conhost 分支的 current_dir 消费点）
                assert_eq!(cwd, "/tmp/proj-m", "spawn 计划必须携带项目目录");
            }
            crate::inject::resume::SpawnSpec::MacosApplescript { script, .. } => {
                // 平台对等：macOS 断言脚本载荷（cwd + resume 命令，对齐
                // dead_session_opens_from_archive 的 macOS 断言先例），Windows 臂原样。
                // 原此处 panic!（「Windows 运行时不得派发 AppleScript 变体」）在 macOS
                // 运行时必炸——本测试常红第二层根因，同批清除。
                assert!(
                    script.contains("/tmp/proj-m") && script.contains("claude --resume sess_m"),
                    "spawn 计划必须携带项目目录与 claude resume 命令：{script}"
                );
            }
        }
        // 审计 action=open（Task 7 预留兑现）result=ok
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].action, "open");
        assert_eq!(audits[0].result, "ok");
        assert_eq!(audits[0].session_id, "sess_m");
        assert_eq!(audits[0].device_name, "测试设备");
        assert_eq!(audits[0].agent_type, "claude");
    }

    /// 无 cwd：404 no_cwd + spawner 不出手 + 不写审计（校验失败不落账口径）
    #[tokio::test]
    async fn session_open_endpoint_no_cwd() {
        let spawner_rec = RecordingSpawner::new();
        let state = open_state(spawner_rec.seam());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_n"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 404);
        assert_eq!(body_string(r).await, "{\"error\":\"no_cwd\"}");
        assert!(spawner_rec.recorded().is_empty(), "无 cwd 不得出手 spawn");
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert!(audits.is_empty(), "校验失败不写审计");
    }

    /// GB fix round 1（GR1 GB-1）：**带前缀哨兵形态 → 404 免审计**。G2 目录核对
    /// （restore_pending ④）产出 `"session_directory_unresolved: 中文…"` 带前缀
    /// Err；修复前分诊臂用裸哨兵 `==` 恒 miss = 死码 → 落通用 Failed 臂（写审计
    /// + 200 failed），违背「校验失败不写审计」+ 404 契约。断言恢复：404 + 回执
    /// 归一裸哨兵码 + 零出手 + 零审计行。夹具 = 不存在的 project_path（确定性
    /// 触发目录核对失败，零机器状态依赖）。
    #[tokio::test]
    async fn session_open_endpoint_prefixed_g2_sentinel_maps_404_without_audit() {
        let spawner_rec = RecordingSpawner::new();
        let state = open_state_oc_with_path(
            spawner_rec.seam(),
            "sess_gb_prefixed_404",
            "/tmp/gb-no-such-project-dir-for-sure",
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_gb_prefixed_404"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 404, "带前缀 G2 哨兵必须映射 404（校验失败）");
        assert_eq!(
            body_string(r).await,
            "{\"error\":\"session_directory_unresolved\"}",
            "回执归一为裸哨兵码（客户端契约面与旧哨兵同形，不带中文前缀）"
        );
        assert!(
            spawner_rec.recorded().is_empty(),
            "校验失败零出手（spawner 未被调用）"
        );
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert!(audits.is_empty(), "校验失败不写审计（GB-1 断言恢复）");
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn session_open_unverified_opencode_does_not_spawn() {
        let spawner = RecordingSpawner::new();
        let project = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let state = open_state_oc_with_path(
            spawner.seam(),
            "sess-unverified-history",
            project.path().to_str().unwrap(),
        );
        persist_named_device(&state, "mm", "测试设备");
        let response = router(state)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess-unverified-history"}"#),
            ))
            .await
            .unwrap();
        let body = body_string(response).await;
        assert!(body.contains("failed"), "{body}");
        assert!(spawner.recorded().is_empty());
    }

    /// T3 未信任预检（远程/手机回执面）：命中 ~/.claude.json projects 条款但全部
    /// 未信任 → 200 opening 回执附 `trustPromptExpected:true`（会话页提示条消费）；
    /// 全 false 无可复用 casing → spawn cwd 保持原样。tempdir 假 home（假
    /// ~/.claude.json），零接触真实主目录。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn session_open_endpoint_trust_prompt_expected_when_untrusted() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join(".claude.json"),
            r#"{"projects":{"/tmp/proj-m":{"hasTrustDialogAccepted":false}}}"#,
        )
        .unwrap();
        let spawner_rec = RecordingSpawner::new();
        let state = open_state_with_home(spawner_rec.seam(), Some(home.path().to_path_buf()));
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // macOS 生产效果回查探针需要 argv 暗桩（opens_and_audits 同口径）；非 macOS no-op
        spawn_effect_decoy("claude --resume sess_m");
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_m"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"opening\""),
            "照常 opening：{body}"
        );
        assert!(
            body.contains("\"trustPromptExpected\":true"),
            "命中未信任条款必须附预检字段（会话页提示条）：{body}"
        );
        // 全 false：无可复用 casing，spawn cwd 原样（平台分臂断言同 opens_and_audits）
        let recorded = spawner_rec.recorded();
        assert_eq!(recorded.len(), 1, "spawner 恰被调用一次");
        match &recorded[0] {
            crate::inject::resume::SpawnSpec::Windows { cwd, .. } => {
                assert_eq!(cwd, "/tmp/proj-m", "全 false 不得改写 cwd");
            }
            crate::inject::resume::SpawnSpec::MacosApplescript { script, .. } => {
                assert!(
                    script.contains("/tmp/proj-m"),
                    "全 false 不得改写 cwd：{script}"
                );
            }
        }
    }

    /// T3 归一端到端（远程路径，实证形态）：双 casing 条款一真一假并存 → spawn
    /// cwd **静默**复用真条款精确 casing（claude 查信任即命中、不弹窗），回执
    /// **不带** trustPromptExpected（已信任不得误报提醒）
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn session_open_endpoint_reuses_trusted_casing_silently() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join(".claude.json"),
            r#"{"projects":{"/tmp/proj-m":{"hasTrustDialogAccepted":false},"/TMP/PROJ-M":{"hasTrustDialogAccepted":true}}}"#,
        )
        .unwrap();
        let spawner_rec = RecordingSpawner::new();
        let state = open_state_with_home(spawner_rec.seam(), Some(home.path().to_path_buf()));
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        spawn_effect_decoy("claude --resume sess_m");
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_m"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            !body.contains("trustPromptExpected"),
            "复用真条款（已信任）不得误报预检提醒：{body}"
        );
        // spawn cwd = 真条款逐字 casing（平台分臂断言同 opens_and_audits）
        let recorded = spawner_rec.recorded();
        assert_eq!(recorded.len(), 1, "spawner 恰被调用一次");
        match &recorded[0] {
            crate::inject::resume::SpawnSpec::Windows { cwd, .. } => {
                assert_eq!(cwd, "/TMP/PROJ-M", "spawn cwd 必须是真条款的精确 casing");
            }
            crate::inject::resume::SpawnSpec::MacosApplescript { script, .. } => {
                assert!(
                    script.contains("/TMP/PROJ-M"),
                    "spawn 载荷必须携带真条款精确 casing：{script}"
                );
            }
        }
    }

    /// 无映射（workbuddy 未入命令表）：404 no_resume_command + spawner 不出手
    #[tokio::test]
    async fn session_open_endpoint_no_resume_command() {
        let spawner_rec = RecordingSpawner::new();
        let state = open_state(spawner_rec.seam());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_o"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 404);
        assert_eq!(body_string(r).await, "{\"error\":\"no_resume_command\"}");
        assert!(
            spawner_rec.recorded().is_empty(),
            "未查证工具绝不出手 spawn"
        );
    }

    /// 会话不在快照：404 no_session；缺参：400（与 session-send 同口径）
    #[tokio::test]
    async fn session_open_endpoint_no_session_and_bad_request() {
        let spawner_rec = RecordingSpawner::new();
        let state = open_state(spawner_rec.seam());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_zzz"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 404);
        assert_eq!(body_string(r).await, "{\"error\":\"no_session\"}");
        // 缺参 → 400
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":""}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        assert!(spawner_rec.recorded().is_empty());
    }

    // ==== F4 项 4A：session-open pending 状态机（待确认态端点契约）====

    /// F4 pending 端点测试串行闸：三个用例共享进程级全局（pending 注册表 + 观察覆盖
    /// + 预算覆盖）——并行执行时 reset/覆盖会互踩（实测竞态），tokio Mutex 串行化。
    static F4_PENDING_SERIALIZER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// F4 专用 state：opencode 会话夹具独占 id（sess_f4_oc_*，防串键纪律同源）。
    /// prepare 链走真实环境（M7 真机锚同款门控：本机无规范安装位/版本≠登记时跳过
    /// ——注入式核心测试已锁状态机全部分支，端点面锁 HTTP 契约）。
    fn open_state_oc(
        spawner: std::sync::Arc<crate::inject::resume::SpawnFn>,
        sid: &str,
    ) -> Arc<RemoteState> {
        // G2 起窗前目录核对（realpath + is_dir）：夹具目录必须真实存在——幂等创建
        // （F4 轮同路径先例；/tmp 下测试夹具，零接触真实项目目录）
        std::fs::create_dir_all("/tmp/f4-oc-proj").expect("创建夹具项目目录");
        open_state_oc_with_path(spawner, sid, "/tmp/f4-oc-proj")
    }

    /// open_state_oc 的 cwd 注入变体（GB fix round 1）：目录核对失败面测试用——
    /// 传不存在路径即可在 restore_pending ④ 前置核对处产出**带前缀哨兵**
    /// `"session_directory_unresolved: …"`（零机器状态依赖，确定性触发）。
    fn open_state_oc_with_path(
        spawner: std::sync::Arc<crate::inject::resume::SpawnFn>,
        sid: &str,
        project_path: &str,
    ) -> Arc<RemoteState> {
        let mut sess = inj_sess(
            sid,
            crate::session::AgentType::OpenCode,
            40,
            crate::session::SessionStatus::Waiting,
        );
        sess.project_path = project_path.into();
        let sessions = vec![sess];
        Arc::new(RemoteState {
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new({
                let sessions = sessions.clone();
                move || crate::session::SessionsResponse {
                    sessions: sessions.clone(),
                    total_count: sessions.len(),
                    waiting_count: 0,
                }
            }),
            fresh_session_source: Box::new(move || crate::session::SessionsResponse {
                sessions: sessions.clone(),
                total_count: sessions.len(),
                waiting_count: 0,
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            resume_spawner: spawner,
            create_hub: create_hub_stub(),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| serde_json::Value::Null),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            pairing_counter: Box::new(Vec::new),
            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            desktop_language: Default::default(),
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
        })
    }

    /// 环境门控 + 出手暗桩（M7 真机锚 / spawn_effect_decoy 同款）：opencode 的
    /// 生产 prepare 链（规范二进制解析 + 版本门 + 登记发现分支）须在本机可解析，
    /// 且 macOS 出手后效果回查需 argv 携特征的暗桩进程命中（无桩双通道按死窗
    /// 级联 failed，pending 永不建立）。返回效果特征串；环境不满足 → None（跳过）。
    fn opencode_pending_decoy(sid: &str) -> Option<String> {
        let prepared = crate::inject::resume::prepare_opencode_resume(sid).ok()?;
        let sig = prepared.payload.windows_payload;
        spawn_effect_decoy(&sig);
        Some(sig)
    }

    /// RED→GREEN（brief 4A.4①端点面）：pending 未核销时第二次恢复请求被拒——
    /// 200 pending + `OC_RESTORE_PENDING` 明确码，spawner 恰一次（零重复开窗）；
    /// 首请求审计诚实落 `pending:` 前缀（不记 ok——账实一致），复请求零审计。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    #[cfg(not(target_os = "macos"))]
    async fn session_open_endpoint_opencode_pending_refuses_second_request() {
        let _serial = F4_PENDING_SERIALIZER.lock().await;
        let sid = "sess_f4_oc_r1";
        crate::inject::restore_pending::reset_for_tests();
        if opencode_pending_decoy(sid).is_none() {
            eprintln!("跳过：本机 opencode 恢复链预备门不可解析（无规范安装位/版本≠登记）");
            crate::inject::restore_pending::reset_for_tests();
            return;
        }
        crate::inject::restore_pending::set_observe_budget_for_tests(
            std::time::Duration::from_millis(50),
        );
        // 观察恒未就绪（窗口观察未核）→ 待确认态保留
        crate::inject::restore_pending::set_observer_for_tests(
            sid,
            std::sync::Arc::new(|_: &_| Vec::new()),
        );
        let spawner_rec = RecordingSpawner::new();
        let state = open_state_oc(spawner_rec.seam(), sid);
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let body = req_body(&app, sid, false).await;
        assert!(
            body.contains("\"status\":\"pending\"") && body.contains("OC_RESTORE_PENDING"),
            "观察未就绪必须回执 pending + 明确码（不冒充成功）：{body}"
        );
        assert_eq!(spawner_rec.recorded().len(), 1, "首请求恰一次出手");
        // 复请求：pending 未核销 → 零出手、同形 pending 回执
        let body2 = req_body(&app, sid, false).await;
        assert!(
            body2.contains("\"status\":\"pending\"") && body2.contains("OC_RESTORE_PENDING"),
            "复请求幂等返回 pending：{body2}"
        );
        assert_eq!(
            spawner_rec.recorded().len(),
            1,
            "pending 未核销：第二次恢复请求被拒（不再开窗）"
        );
        // 审计：首请求 pending 留痕；复请求（零出手零状态变化）不新增审计行
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits.len(), 1, "复请求零出手不落账：{audits:?}");
        assert_eq!(audits[0].result, "pending:OC_RESTORE_PENDING");
        crate::inject::restore_pending::reset_for_tests();
    }

    /// brief 4A.4②端点面：复请求先复查观察——就绪（窗口真开了）→ 200 opening
    /// 核销，**spawner 恰一次**（确认流转零重复开窗）。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    #[cfg(not(target_os = "macos"))]
    async fn session_open_endpoint_opencode_recheck_confirms_without_new_window() {
        let _serial = F4_PENDING_SERIALIZER.lock().await;
        let sid = "sess_f4_oc_r2";
        crate::inject::restore_pending::reset_for_tests();
        if opencode_pending_decoy(sid).is_none() {
            eprintln!("跳过：本机 opencode 恢复链预备门不可解析");
            crate::inject::restore_pending::reset_for_tests();
            return;
        }
        crate::inject::restore_pending::set_observe_budget_for_tests(
            std::time::Duration::from_millis(50),
        );
        crate::inject::restore_pending::set_observer_for_tests(
            sid,
            std::sync::Arc::new(|_: &_| Vec::new()),
        );
        let spawner_rec = RecordingSpawner::new();
        let state = open_state_oc(spawner_rec.seam(), sid);
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let body = req_body(&app, sid, false).await;
        assert!(
            body.contains("\"status\":\"pending\""),
            "首请求 pending：{body}"
        );
        // 观察此刻就绪（真实窗口已开）→ 复请求核销。I3 起：观察器返回候选窗口集，
        // 核销还要求窗口 ∉ 起窗前基线——注入一扇假 pid 候选（不在任何真实基线内，
        // 等价「本次新起窗口」）。
        crate::inject::restore_pending::set_observer_for_tests(
            sid,
            std::sync::Arc::new(|_: &_| {
                vec![crate::inject::restore_pending::ObservedWindow {
                    pid: 424_242,
                    cmd: "recheck-confirm --session sess_f4_oc_r2".to_string(),
                }]
            }),
        );
        let body2 = req_body(&app, sid, false).await;
        assert!(
            body2.contains("\"status\":\"opening\""),
            "复查命中必须核销回执 opening：{body2}"
        );
        assert_eq!(
            spawner_rec.recorded().len(),
            1,
            "复查核销零出手——绝不自动再开第二个窗口"
        );
        crate::inject::restore_pending::reset_for_tests();
    }

    /// brief 4A.4③端点面：显式放弃（abandon:true）→ 200 abandoned 清 pending；
    /// 此后新请求重新出手（放弃后允许重新恢复）。观察恒未就绪的失败面不假成功。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    #[cfg(not(target_os = "macos"))]
    async fn session_open_endpoint_opencode_abandon_clears_pending() {
        let _serial = F4_PENDING_SERIALIZER.lock().await;
        let sid = "sess_f4_oc_r3";
        crate::inject::restore_pending::reset_for_tests();
        if opencode_pending_decoy(sid).is_none() {
            eprintln!("跳过：本机 opencode 恢复链预备门不可解析");
            crate::inject::restore_pending::reset_for_tests();
            return;
        }
        crate::inject::restore_pending::set_observe_budget_for_tests(
            std::time::Duration::from_millis(50),
        );
        crate::inject::restore_pending::set_observer_for_tests(
            sid,
            std::sync::Arc::new(|_: &_| Vec::new()),
        );
        let spawner_rec = RecordingSpawner::new();
        let state = open_state_oc(spawner_rec.seam(), sid);
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let body = req_body(&app, sid, false).await;
        assert!(
            body.contains("\"status\":\"pending\""),
            "首请求 pending：{body}"
        );
        // 显式放弃
        let body2 = req_body(&app, sid, true).await;
        assert!(
            body2.contains("\"status\":\"abandoned\""),
            "显式放弃回执 abandoned：{body2}"
        );
        assert_eq!(spawner_rec.recorded().len(), 1, "放弃路径零出手");
        // 放弃后新请求：重新出手（fresh dispatch）
        let body3 = req_body(&app, sid, false).await;
        assert!(
            body3.contains("\"status\":\"pending\""),
            "放弃后新请求重新出手（观察仍未就绪 → pending）：{body3}"
        );
        assert_eq!(spawner_rec.recorded().len(), 2, "放弃后允许重新恢复");
        crate::inject::restore_pending::reset_for_tests();
    }

    /// 端点测试辅助：POST session-open 并返回响应体字符串。
    async fn req_body(app: &axum::Router, sid: &str, abandon: bool) -> String {
        let payload = if abandon {
            format!(r#"{{"sessionId":"{sid}","abandon":true}}"#)
        } else {
            format!(r#"{{"sessionId":"{sid}"}}"#)
        };
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open",
                Some("mam_device=mm"),
                Some(payload.as_str()),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "session-open 契约 200 语义分诊");
        body_string(r).await
    }

    /// 评审 I3：spawn 出手失败 → 200 {"status":"failed","error"}（HTTP 200 恒定，
    /// 语义在 body——session-approve 同口径）+ 审计 action=open result=failed: 前缀。
    /// spawner 恒败（本机 wt/conhost 两分支皆败——降级链收口后的终态）
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn session_open_endpoint_spawn_failure_reports_failed() {
        let spawner_rec = RecordingSpawner::new();
        let state = open_state(spawner_rec.seam_failing("终端启动失败（模拟）"));
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_m"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            200,
            "失败回执走 200 语义分诊（session-approve 同口径）"
        );
        assert_eq!(
            r.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store"),
            "失败回执同为门禁下私有写路径，禁止中间层缓存"
        );
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"failed\"") && body.contains("终端启动失败（模拟）"),
            "失败回执必须携带 status=failed 与后端错误文案：{body}"
        );
        // 出手了才谈失败：spawner 被调用（wt 在场时降级链两次、不在场一次——只断言非空）
        assert!(!spawner_rec.recorded().is_empty(), "失败回执前提是确有出手");
        // 审计 action=open result=failed: 前缀（出手失败照实落账）
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].action, "open");
        assert!(
            audits[0].result.starts_with("failed:"),
            "出手失败审计必须是 failed: 前缀：{}",
            audits[0].result
        );
        assert_eq!(audits[0].session_id, "sess_m");
    }

    /// M2（Mac 验收 D-5 根因①）：macOS osascript TCC 失败形态回执——缝注入假
    /// spawner 直接返回 [`classify_resume_error`] 的产物（分类函数本身跨平台单测
    /// 覆盖；端点在此只验回执契约）：200 failed 携带「自动化授权」指引 + 审计
    /// action=open result=failed: 前缀——账实一致，不再「open ok 但无窗」。
    /// 注：本测试在 Windows 上跑走 Windows 分支（open_session_terminal_with 按
    /// std::env::consts::OS 分派），但端点回执契约跨平台同形，与 OS 分派正交。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn session_open_endpoint_macos_tcc_guidance_reports_failed() {
        let spawner_rec = RecordingSpawner::new();
        let state = open_state(spawner_rec.seam_failing(crate::inject::resume::MACOS_TCC_GUIDANCE));
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_m"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            200,
            "失败回执走 200 语义分诊（session-approve 同口径）"
        );
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"failed\"") && body.contains("自动化授权"),
            "失败回执必须携带 status=failed 与 TCC 授权指引：{body}"
        );
        assert!(!spawner_rec.recorded().is_empty(), "失败回执前提是确有出手");
        // 审计 action=open result=failed: 前缀且指引在账（出手失败照实落账）
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].action, "open");
        assert!(
            audits[0].result.starts_with("failed:") && audits[0].result.contains("自动化授权"),
            "审计必须 failed: 前缀且携带授权指引：{}",
            audits[0].result
        );
    }

    // ==== 历史会话区（spec 2026-09-20-mobile-archive-history §6.1）====
    mod archive_api_tests {
        use super::*;
        use crate::database::SessionArchiveRow;

        fn arch_row(id: &str, tool: &str, proj: &str, seen_secs_ago: i64) -> SessionArchiveRow {
            let seen = (chrono::Utc::now() - chrono::Duration::seconds(seen_secs_ago)).to_rfc3339();
            SessionArchiveRow {
                session_id: id.into(),
                dsh_instance_id: None,
                agent_type: tool.into(),
                project_path: format!("/tmp/{proj}"),
                project_name: proj.into(),
                title: Some("标题".into()),
                last_status: "idle".into(),
                first_seen: seen.clone(),
                last_seen: seen,
                updated_at: String::new(),
            }
        }

        fn archive_state(rows: Vec<SessionArchiveRow>) -> axum::Router {
            // test_state() 返回 Arc<RemoteState>（引用计数 1、无他持）——Arc::get_mut
            // 就地换缝（比整份 RemoteState 字面量轻 30+ 行；本文件既有测试均为全字面量
            // 构造，此处引入 get_mut 模式属新写法，注释留痕）
            let mut st = test_state();
            let s = std::sync::Arc::get_mut(&mut st).expect("test_state 独占引用");
            s.archive_source = Box::new(move || rows.clone());
            s.archive_delete = std::sync::Arc::new(|_| 0);
            // 简报原始形态无凭据——新路由结构性在 PIN gate 之后（nest 内层），
            // 与全文件先例一致：persist_device 播种 + req 带 cookie 过闸（评审追记）
            persist_device(&st, "arch");
            crate::remote::server::router(st)
        }

        #[cfg(unix)]
        mod dsh_off_history {
            use super::*;
            use crate::database::dao::archive::{query_archive_all_conn, register_sessions_conn};
            use crate::remote::pairing::{self, DeviceStore};
            use crate::services::dsh_control::{
                auth,
                instances::{HostKind, InstanceRegistry},
                model::{
                    DshEnvironment, DshListener, DshProcess, DshProcessSource,
                    TestUnobservableEnvironments,
                },
                production::{CliRunner, FsFileSource, SystemClock},
            };
            use axum::http::StatusCode;
            use std::path::{Path, PathBuf};

            const SESSION_ID: &str = "session-archived-dsh";
            const DEVICE_ID: &str = "dsh-history-test-device";
            const COOKIE: &str = "mam_device=dsh-history-test-device";
            const ORIGINAL_TEXT: &str = "archived transcript from original Desktop";
            const OTHER_TEXT: &str = "same session ID in another Desktop home";
            const TRANSCRIPT_URI: &str =
                "/m/api/v1/session-messages?agent_type=dsh&session_id=session-archived-dsh&history=1";

            struct NoProcesses;

            impl DshProcessSource for NoProcesses {
                fn list_processes(&self) -> Vec<DshProcess> {
                    Vec::new()
                }

                fn listening_sockets(&self) -> Vec<DshListener> {
                    Vec::new()
                }
            }

            struct Fixture {
                _root: tempfile::TempDir,
                env: Arc<DshEnvironment>,
                registry_path: PathBuf,
                device_db: PathBuf,
                original_profile: PathBuf,
                original_id: String,
                other_id: String,
            }

            impl Fixture {
                fn new() -> Self {
                    let root = tempfile::tempdir().unwrap();
                    let dir = root.path().canonicalize().unwrap();
                    let home = dir.join("original-home");
                    let other_home = dir.join("other-home");
                    let profile = dir.join("original-profile");
                    std::fs::create_dir_all(&profile).unwrap();
                    std::fs::create_dir_all(home.join("profiles")).unwrap();
                    std::os::unix::fs::symlink(&profile, home.join("profiles/desktop")).unwrap();
                    std::fs::create_dir_all(other_home.join("profiles/desktop")).unwrap();
                    Self::write_transcript(&home, ORIGINAL_TEXT);
                    Self::write_transcript(&other_home, OTHER_TEXT);
                    let env = Arc::new(DshEnvironment {
                        home: dir.join("user-home"),
                        tuvis_home: dir.join("tuvis"),
                        dsh_state_dir: Some(dir.join("dsh-state")),
                        processes: Arc::new(NoProcesses),
                        files: Arc::new(FsFileSource),
                        runner: Arc::new(CliRunner),
                        clock: Arc::new(SystemClock),
                        environments: Arc::new(TestUnobservableEnvironments),
                    });
                    let registry_path = dir.join("instances.json");
                    let registry =
                        InstanceRegistry::open_with_env(&registry_path, Some(env.clone())).unwrap();
                    let original_id = Self::register_retired(&registry, &env, &home);
                    let other_id = Self::register_retired(&registry, &env, &other_home);
                    registry.select(&original_id).unwrap();
                    let device_db = dir.join("tuvis.sqlite");
                    let db = rusqlite::Connection::open(&device_db).unwrap();
                    crate::database::schema::init(&db).unwrap();
                    crate::database::migration::migrate(&db).unwrap();
                    let mut session = inj_sess(
                        SESSION_ID,
                        crate::session::AgentType::Dsh,
                        42,
                        crate::session::SessionStatus::Idle,
                    );
                    session.dsh_instance_id = Some(original_id.clone());
                    session.project_path = "/fixture/project".into();
                    assert_eq!(register_sessions_conn(&db, &[session]), 1);
                    pairing::persist_device(
                        &db,
                        &pairing::NewDevice {
                            id: DEVICE_ID.into(),
                            name: "test device".into(),
                            ua: "test browser".into(),
                            origin_ip: "127.0.0.1".into(),
                            via: "lan".into(),
                            paired_at: chrono::Utc::now().timestamp_millis(),
                        },
                    )
                    .unwrap();
                    Self {
                        _root: root,
                        env,
                        registry_path,
                        device_db,
                        original_profile: home.join("profiles/desktop"),
                        original_id,
                        other_id,
                    }
                }

                fn write_transcript(home: &Path, text: &str) {
                    let session = home.join("sessions/project").join(SESSION_ID);
                    std::fs::create_dir_all(&session).unwrap();
                    let header = serde_json::json!({"type":"session", "version":3, "id":SESSION_ID, "cwd":"/fixture/project"});
                    let message = serde_json::json!({
                        "type": "user/message", "seq": 1, "time": 1112,
                        "data": {"content": [{"type": "text", "text": text}], "source": {"kind": "user"}}
                    });
                    std::fs::write(
                        session.join("session.v3.jsonl"),
                        format!("{header}\n{message}\n"),
                    )
                    .unwrap();
                }

                fn register_retired(
                    registry: &InstanceRegistry,
                    env: &DshEnvironment,
                    home: &Path,
                ) -> String {
                    let entry = home.join("profiles/desktop");
                    let key = format!("synthetic origin for {}", home.display());
                    registry
                        .register_candidate_with_home(HostKind::Desktop, &entry, Some(home))
                        .unwrap();
                    let instance = registry
                        .register(HostKind::Desktop, &entry, &auth::key_digest(key.as_bytes()))
                        .unwrap();
                    let state = auth::instance_state_dir(env, &instance.instance_id).unwrap();
                    std::fs::create_dir_all(&state).unwrap();
                    let ledger = serde_json::json!({"bindings":[{
                        "bindingId":"fixture", "publicKeySpki":"",
                        "revokedKeySpki":auth::b64url_encode(key.as_bytes()),
                        "executable":"/fixture/dsh", "pid":1, "startedAtMs":100,
                        "profileDir":entry, "createdAtMs":101, "state":"revoked"
                    }]});
                    std::fs::write(
                        state.join("bindings.json"),
                        serde_json::to_vec(&ledger).unwrap(),
                    )
                    .unwrap();
                    registry
                        .retire_identity_fingerprint(&instance.instance_id)
                        .unwrap();
                    instance.instance_id
                }

                fn restart(&self) -> axum::Router {
                    let registry = InstanceRegistry::open_with_env(
                        &self.registry_path,
                        Some(self.env.clone()),
                    )
                    .unwrap();
                    let mut state = test_state();
                    let st = Arc::get_mut(&mut state).unwrap();
                    st.store = DeviceStore::Owned(Arc::new(std::sync::Mutex::new(
                        rusqlite::Connection::open(&self.device_db).unwrap(),
                    )));
                    let archive_store = st.store.clone();
                    st.archive_source =
                        Box::new(move || archive_store.with(query_archive_all_conn));
                    st.dsh_control
                        .set_readonly_root_resolver(Arc::new(move |id, sid| {
                            registry.resolve_readonly_root(id, sid)
                        }));
                    router(state)
                }
            }

            async fn get(app: &axum::Router, uri: &str) -> axum::response::Response {
                app.clone()
                    .oneshot(req("GET", uri, Some(COOKIE), None))
                    .await
                    .unwrap()
            }

            fn scoped_transcript(instance_id: &str) -> String {
                format!("{TRANSCRIPT_URI}&instanceId={instance_id}")
            }

            #[tokio::test]
            async fn paired_device_reads_original_dsh_transcript_from_history_after_off_restart() {
                let fixture = Fixture::new();
                let app = fixture.restart();
                let history = get(&app, "/m/api/v1/sessions-archived").await;
                assert_eq!(history.status(), StatusCode::OK, "重启后原设备配对仍有效");
                let history: serde_json::Value =
                    serde_json::from_str(&body_string(history).await).unwrap();
                let row = &history["archived"][0];
                assert_eq!(row["sessionId"], SESSION_ID);
                assert_eq!(
                    row["instanceId"], fixture.original_id,
                    "历史条目必须携带原实例归属"
                );
                let uri = scoped_transcript(row["instanceId"].as_str().unwrap());
                let response = get(&app, &uri).await;
                assert_eq!(response.status(), StatusCode::OK);
                let body = body_string(response).await;
                assert!(body.contains(ORIGINAL_TEXT), "回应应包含原始转写：{body}");
                assert!(!body.contains(OTHER_TEXT));
            }

            #[tokio::test]
            async fn dsh_history_refuses_same_session_id_in_another_instance() {
                let fixture = Fixture::new();
                let app = fixture.restart();
                assert_eq!(
                    get(&app, &scoped_transcript(&fixture.original_id))
                        .await
                        .status(),
                    StatusCode::OK
                );
                let registry = InstanceRegistry::open_with_env(
                    &fixture.registry_path,
                    Some(fixture.env.clone()),
                )
                .unwrap();
                registry.select(&fixture.other_id).unwrap();
                assert!(registry
                    .resolve_readonly_root(&fixture.other_id, SESSION_ID)
                    .is_ok());
                let restarted = fixture.restart();
                let uri = scoped_transcript(&fixture.other_id);
                for route in [&uri, &uri.replace("&history=1", "")] {
                    assert_eq!(get(&restarted, route).await.status(), StatusCode::FORBIDDEN);
                }
            }

            #[tokio::test]
            async fn dsh_history_refuses_a_changed_home() {
                let fixture = Fixture::new();
                let app = fixture.restart();
                let uri = scoped_transcript(&fixture.original_id);
                assert_eq!(get(&app, &uri).await.status(), StatusCode::OK);
                let other_profile = fixture._root.path().join("other-home/profiles/desktop");
                std::fs::remove_file(&fixture.original_profile).unwrap();
                std::os::unix::fs::symlink(other_profile, &fixture.original_profile).unwrap();
                assert_eq!(
                    get(&fixture.restart(), &uri).await.status(),
                    StatusCode::FORBIDDEN
                );
            }

            #[tokio::test]
            async fn dsh_history_refuses_the_same_cookie_after_device_revocation() {
                let fixture = Fixture::new();
                let uri = scoped_transcript(&fixture.original_id);
                assert_eq!(get(&fixture.restart(), &uri).await.status(), StatusCode::OK);
                let db = rusqlite::Connection::open(&fixture.device_db).unwrap();
                pairing::revoke_device(&db, DEVICE_ID).unwrap();
                assert_eq!(
                    get(&fixture.restart(), &uri).await.status(),
                    StatusCode::FORBIDDEN
                );
            }
        }

        #[tokio::test]
        async fn days_window_and_order() {
            let app = archive_state(vec![
                arch_row("fresh", "codex", "a", 3600),     // 1h 前 → 1 天窗内
                arch_row("old2d", "kimi", "b", 2 * 86400), // 2 天前 → 仅 3/7 天窗
            ]);
            let r = app
                .clone()
                .oneshot(req(
                    "GET",
                    "/m/api/v1/sessions-archived?days=1",
                    Some("mam_device=arch"),
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 200);
            let body = axum::body::to_bytes(r.into_body(), usize::MAX)
                .await
                .unwrap();
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            let arr = v["archived"].as_array().unwrap();
            assert_eq!(arr.len(), 1);
            assert_eq!(arr[0]["sessionId"], "fresh");
            let projects = v["projects"].as_array().unwrap();
            assert_eq!(projects, &[serde_json::Value::from("a")]); // 窗口内项目聚合
        }

        #[tokio::test]
        async fn days_invalid_clamped_to_one() {
            let app = archive_state(vec![arch_row("old2d", "kimi", "b", 2 * 86400)]);
            let r = app
                .oneshot(req(
                    "GET",
                    "/m/api/v1/sessions-archived?days=999",
                    Some("mam_device=arch"),
                    None,
                ))
                .await
                .unwrap();
            let body = axum::body::to_bytes(r.into_body(), usize::MAX)
                .await
                .unwrap();
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["archived"].as_array().unwrap().len(), 0); // 夹到 1 天 → 排除
        }

        #[tokio::test]
        async fn live_session_excluded_from_archive() {
            let rows = vec![
                arch_row("live-1", "codex", "a", 60),
                arch_row("dead-1", "kimi", "b", 120),
            ];
            let mut st = test_state();
            let s = std::sync::Arc::get_mut(&mut st).expect("test_state 独占引用");
            s.archive_source = Box::new(move || rows.clone());
            s.archive_delete = std::sync::Arc::new(|_| 0);
            // 活板快照注入：session_source 类型 = Box<dyn Fn() -> SessionsResponse>
            // （server.rs:242）；inj_sess 四参夹具（server.rs:2760，id/agent_type/pid/status）
            s.session_source = Box::new(|| crate::session::SessionsResponse {
                sessions: vec![inj_sess(
                    "live-1",
                    crate::session::AgentType::Codex,
                    1,
                    crate::session::SessionStatus::Waiting,
                )],
                total_count: 1,
                waiting_count: 0,
            });
            // 动作路径同源（Task 4）：镜像 session_source 的数据
            s.fresh_session_source = Box::new(|| crate::session::SessionsResponse {
                sessions: vec![inj_sess(
                    "live-1",
                    crate::session::AgentType::Codex,
                    1,
                    crate::session::SessionStatus::Waiting,
                )],
                total_count: 1,
                waiting_count: 0,
            });
            persist_device(&st, "arch");
            let app = crate::remote::server::router(st);
            let r = app
                .oneshot(req(
                    "GET",
                    "/m/api/v1/sessions-archived",
                    Some("mam_device=arch"),
                    None,
                ))
                .await
                .unwrap();
            let body = axum::body::to_bytes(r.into_body(), usize::MAX)
                .await
                .unwrap();
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            let arr = v["archived"].as_array().unwrap();
            assert_eq!(arr.len(), 1);
            assert_eq!(arr[0]["sessionId"], "dead-1");
        }

        #[tokio::test]
        async fn delete_requires_param() {
            let app = archive_state(vec![]);
            let r = app
                .oneshot(req(
                    "DELETE",
                    "/m/api/v1/sessions-archived",
                    Some("mam_device=arch"),
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 400);
        }

        /// DELETE 参数→缝映射（终审 Important：破坏性端点成功路径零自动化覆盖）——
        /// 记录型假体（Arc<Mutex<Vec>> 收参 + 固定返回 7）锁定三件事：①`?session_id=s9`
        /// → 缝收到 `Some("s9")`；②`?all=1` → 收到 `None`；③**双参同在**
        /// （`?all=1&session_id=s9`）→ 仍收到 `None`（all 优先语义，防「target 映射
        /// 写反」一行回归）。响应形态 `{"ok":true,"deleted":<假体返回值>}` 一并断言。
        /// 换缝沿用本模块 Arc::get_mut 先例；过闸沿用 persist_device + cookie 先例。
        #[tokio::test]
        async fn delete_param_mapping_and_all_precedence() {
            let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Option<String>>::new()));
            let c2 = calls.clone();
            let mut st = test_state();
            let s = std::sync::Arc::get_mut(&mut st).expect("test_state 独占引用");
            s.archive_delete = std::sync::Arc::new(move |target: Option<&str>| {
                c2.lock()
                    .expect("测试单线程持锁")
                    .push(target.map(|t| t.to_string()));
                7 // 固定返回计数：响应 deleted 字段断言其来源是缝返回值
            });
            persist_device(&st, "arch");
            let app = crate::remote::server::router(st);

            // ① 单 session_id → Some("s9")
            let r = app
                .clone()
                .oneshot(req(
                    "DELETE",
                    "/m/api/v1/sessions-archived?session_id=s9",
                    Some("mam_device=arch"),
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 200);
            let body = axum::body::to_bytes(r.into_body(), usize::MAX)
                .await
                .unwrap();
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["ok"], true);
            assert_eq!(v["deleted"], 7);

            // ② all=1 → None
            let r = app
                .clone()
                .oneshot(req(
                    "DELETE",
                    "/m/api/v1/sessions-archived?all=1",
                    Some("mam_device=arch"),
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 200);
            let body = axum::body::to_bytes(r.into_body(), usize::MAX)
                .await
                .unwrap();
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["ok"], true);
            assert_eq!(v["deleted"], 7);

            // ③ 双参同在 → 仍 None（all 优先）
            let r = app
                .oneshot(req(
                    "DELETE",
                    "/m/api/v1/sessions-archived?all=1&session_id=s9",
                    Some("mam_device=arch"),
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 200);
            let body = axum::body::to_bytes(r.into_body(), usize::MAX)
                .await
                .unwrap();
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["ok"], true);
            assert_eq!(v["deleted"], 7);

            let got = calls.lock().expect("测试单线程持锁");
            assert_eq!(got.len(), 3);
            assert_eq!(got[0].as_deref(), Some("s9"));
            assert_eq!(got[1], None);
            assert_eq!(got[2], None);
        }
    }

    // ==== 看板关闭/软归档（2026-09-20 体验批二）====
    mod board_close_hide_tests {
        use super::*;

        fn block_on_scan_test(future: impl std::future::Future<Output = ()>) {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("test runtime")
                .block_on(future);
        }

        /// 固定活快照 + 过闸凭据的测试 state（缝默认假体，按需 Arc::get_mut 覆盖）
        fn state_with_sessions(sessions: Vec<crate::session::Session>) -> Arc<RemoteState> {
            let mut st = test_state();
            let s = std::sync::Arc::get_mut(&mut st).expect("test_state 独占引用");
            s.session_source = Box::new({
                let sessions = sessions.clone();
                move || crate::session::SessionsResponse {
                    total_count: sessions.len(),
                    waiting_count: 0,
                    sessions: sessions.clone(),
                }
            });
            // 动作路径同源（Task 4）：镜像 session_source 的数据
            s.fresh_session_source = Box::new(move || crate::session::SessionsResponse {
                total_count: sessions.len(),
                waiting_count: 0,
                sessions: sessions.clone(),
            });
            persist_device(&st, "bh");
            st
        }

        /// App 形态会话夹具（inj_sess 默认 Cli，覆盖 form）
        fn app_session(id: &str, status: crate::session::SessionStatus) -> crate::session::Session {
            let mut s = inj_sess(id, crate::session::AgentType::Codex, 42, status);
            s.form = crate::session::ProcessForm::App;
            s
        }

        #[tokio::test]
        async fn sessions_hidden_green_is_filtered_and_counts_recomputed() {
            let sessions = vec![
                inj_sess(
                    "live-1",
                    crate::session::AgentType::Codex,
                    1,
                    crate::session::SessionStatus::Waiting,
                ),
                app_session("hidden-1", crate::session::SessionStatus::Idle),
            ];
            let mut st = state_with_sessions(sessions);
            {
                let s = std::sync::Arc::get_mut(&mut st).expect("独占");
                s.board_hidden_ids = Box::new(|| vec!["hidden-1".into()]);
            }
            let app = router(st);
            let r = app
                .oneshot(req(
                    "GET",
                    "/m/api/v1/sessions",
                    Some("mam_device=bh"),
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 200);
            let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
            let arr = v["sessions"].as_array().unwrap();
            assert_eq!(arr.len(), 1, "绿态隐藏会话应被剔除");
            assert_eq!(arr[0]["id"], "live-1");
            assert_eq!(v["totalCount"], 1, "counts 按过滤后重算");
            assert_eq!(v["waitingCount"], 1);
        }

        #[tokio::test]
        async fn sessions_hidden_active_stays_hidden_and_no_unhide() {
            let sessions = vec![app_session(
                "busy-1",
                crate::session::SessionStatus::Processing,
            )];
            let mut st = state_with_sessions(sessions);
            let unhidden = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
            let u2 = unhidden.clone();
            {
                let s = std::sync::Arc::get_mut(&mut st).expect("独占");
                s.board_hidden_ids = Box::new(|| vec!["busy-1".into()]);
                s.board_hidden_unhide = std::sync::Arc::new(move |id| {
                    u2.lock().unwrap().push(id.to_string());
                    1
                });
            }
            let app = router(st);
            let r = app
                .oneshot(req(
                    "GET",
                    "/m/api/v1/sessions",
                    Some("mam_device=bh"),
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 200);
            let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
            // 叉语义（体验批二修订）：非绿隐藏会话也保持剔除——初版「非绿∨未读
            // 即回归」被 W4 持久未读（转绿插行、24h 才过期）击穿，已废弃
            assert_eq!(v["sessions"].as_array().unwrap().len(), 0);
            assert_eq!(v["totalCount"], 0);
            assert!(
                unhidden.lock().unwrap().is_empty(),
                "无自动回归：解除隐藏缝不得被调用"
            );
        }

        #[tokio::test]
        async fn archived_includes_hidden_alive_first() {
            let sessions = vec![app_session(
                "alive-hidden",
                crate::session::SessionStatus::Idle,
            )];
            let mut st = test_state();
            {
                let s = std::sync::Arc::get_mut(&mut st).expect("独占");
                s.session_source = Box::new({
                    let sessions = sessions.clone();
                    move || crate::session::SessionsResponse {
                        total_count: 1,
                        waiting_count: 0,
                        sessions: sessions.clone(),
                    }
                });
                // 动作路径同源（Task 4）：镜像 session_source 的数据
                s.fresh_session_source = Box::new(move || crate::session::SessionsResponse {
                    total_count: 1,
                    waiting_count: 0,
                    sessions: sessions.clone(),
                });
                s.board_hidden_ids = Box::new(|| vec!["alive-hidden".into()]);
                let seen = (chrono::Utc::now() - chrono::Duration::seconds(3600)).to_rfc3339();
                s.archive_source = Box::new(move || {
                    vec![crate::database::SessionArchiveRow {
                        session_id: "dead-old".into(),
                        dsh_instance_id: None,
                        agent_type: "kimi".into(),
                        project_path: "/tmp/d".into(),
                        project_name: "dead-proj".into(),
                        title: None,
                        last_status: "idle".into(),
                        first_seen: seen.clone(),
                        last_seen: seen.clone(),
                        updated_at: String::new(),
                    }]
                });
                persist_device(&st, "bh");
            }
            let app = router(st);
            let r = app
                .oneshot(req(
                    "GET",
                    "/m/api/v1/sessions-archived?days=7",
                    Some("mam_device=bh"),
                    None,
                ))
                .await
                .unwrap();
            let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
            let arr = v["archived"].as_array().unwrap();
            assert_eq!(arr.len(), 2);
            assert_eq!(arr[0]["sessionId"], "alive-hidden", "hiddenAlive 排最前");
            assert_eq!(arr[0]["hiddenAlive"], true);
            assert_eq!(arr[1]["sessionId"], "dead-old");
            assert_eq!(arr[1]["hiddenAlive"], false);
        }

        #[tokio::test]
        async fn close_kills_cli_session_and_audits() {
            let sessions = vec![inj_sess(
                "cli-1",
                crate::session::AgentType::Claude,
                4242,
                crate::session::SessionStatus::Processing,
            )];
            let mut state = state_with_sessions(sessions);
            let killed = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u32>::new()));
            let k2 = killed.clone();
            {
                let s = std::sync::Arc::get_mut(&mut state).expect("独占");
                s.session_close = std::sync::Arc::new(move |pid| {
                    k2.lock().unwrap().push(pid);
                    Ok(())
                });
            }
            let app = router(state.clone());
            let r = app
                .oneshot(req(
                    "POST",
                    "/m/api/v1/session-close",
                    Some("mam_device=bh"),
                    Some(r#"{"sessionId":"cli-1"}"#),
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 200);
            assert_eq!(
                killed.lock().unwrap().as_slice(),
                [4242u32],
                "pid 取自活快照"
            );
            let audits = state
                .store
                .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
            assert_eq!(audits[0].action, "close");
            assert_eq!(audits[0].result, "ok");
            assert_eq!(audits[0].channel, "process");
            assert_eq!(audits[0].session_id, "cli-1");
        }

        async fn assert_opencode_close_does_not_kill(sessions: &[(&str, u32)]) {
            let mut state = state_with_sessions(
                sessions
                    .iter()
                    .map(|&(id, pid)| {
                        inj_sess(
                            id,
                            crate::session::AgentType::OpenCode,
                            pid,
                            crate::session::SessionStatus::Processing,
                        )
                    })
                    .collect(),
            );
            let killed = Arc::new(std::sync::Mutex::new(Vec::<u32>::new()));
            let calls = killed.clone();
            Arc::get_mut(&mut state).expect("独占").session_close = Arc::new(move |pid| {
                calls.lock().unwrap().push(pid);
                Ok(())
            });
            let response = router(state)
                .oneshot(req(
                    "POST",
                    "/m/api/v1/session-close",
                    Some("mam_device=bh"),
                    Some(r#"{"sessionId":"opencode-target"}"#),
                ))
                .await
                .unwrap();
            let calls = killed.lock().unwrap();
            assert!(
                calls.is_empty(),
                "OpenCode 关闭不得调用 OS kill，实际 PID: {calls:?}，HTTP: {}",
                response.status()
            );
        }

        #[tokio::test]
        #[cfg_attr(
            not(target_os = "macos"),
            ignore = "requires macOS OpenCode ownership or process semantics"
        )]
        async fn close_does_not_kill_opencode_without_trusted_binding() {
            assert_opencode_close_does_not_kill(&[("opencode-target", 4242)]).await;
        }

        #[tokio::test]
        #[cfg_attr(
            not(target_os = "macos"),
            ignore = "requires macOS OpenCode ownership or process semantics"
        )]
        async fn close_does_not_kill_opencode_with_shared_pid() {
            assert_opencode_close_does_not_kill(&[
                ("opencode-target", 4242),
                ("opencode-peer", 4242),
            ])
            .await;
        }

        #[tokio::test]
        #[cfg_attr(
            not(target_os = "macos"),
            ignore = "requires macOS OpenCode ownership or process semantics"
        )]
        async fn close_does_not_kill_opencode_with_ambiguous_session_id() {
            assert_opencode_close_does_not_kill(&[
                ("opencode-target", 4242),
                ("opencode-target", 4243),
            ])
            .await;
        }

        #[tokio::test]
        async fn close_rejects_app_form() {
            let sessions = vec![app_session("app-1", crate::session::SessionStatus::Idle)];
            let state = state_with_sessions(sessions);
            let app = router(state);
            let r = app
                .oneshot(req(
                    "POST",
                    "/m/api/v1/session-close",
                    Some("mam_device=bh"),
                    Some(r#"{"sessionId":"app-1"}"#),
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 400, "App 形态杀不得（软归档走 /session-hide）");
        }

        #[tokio::test]
        async fn close_unknown_session_404() {
            let mut state = state_with_sessions(Vec::new());
            let killed = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u32>::new()));
            let k2 = killed.clone();
            {
                let s = std::sync::Arc::get_mut(&mut state).expect("独占");
                s.session_close = std::sync::Arc::new(move |pid| {
                    k2.lock().unwrap().push(pid);
                    Ok(())
                });
            }
            let app = router(state);
            let r = app
                .oneshot(req(
                    "POST",
                    "/m/api/v1/session-close",
                    Some("mam_device=bh"),
                    Some(r#"{"sessionId":"ghost"}"#),
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 404);
            assert!(killed.lock().unwrap().is_empty(), "未命中不出手");
        }

        #[test]
        fn hide_app_session_marks_read_and_hides_any_status() {
            let _scan_guard = crate::adapter::scan_bus::test_guard();
            block_on_scan_test(async {
                let sessions = vec![
                    app_session("app-g", crate::session::SessionStatus::Idle),
                    app_session("app-y", crate::session::SessionStatus::Processing),
                ];
                let mut state = state_with_sessions(sessions);
                let hid = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
                let h2 = hid.clone();
                let reads = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(
                    String,
                    String,
                    Option<String>,
                )>::new()));
                let r2 = reads.clone();
                {
                    let s = std::sync::Arc::get_mut(&mut state).expect("独占");
                    s.board_hidden_hide = std::sync::Arc::new(move |id| {
                        h2.lock().unwrap().push(id.to_string());
                        1
                    });
                    s.unread_mark_read =
                        std::sync::Arc::new(move |tool: &str, id: &str, instance: Option<&str>| {
                            r2.lock().unwrap().push((
                                tool.to_string(),
                                id.to_string(),
                                instance.map(|s| s.to_string()),
                            ));
                        });
                }
                let app = router(state);
                for sid in ["app-g", "app-y"] {
                    let body = format!(r#"{{"sessionId":"{sid}"}}"#);
                    let r = app
                        .clone()
                        .oneshot(req(
                            "POST",
                            "/m/api/v1/session-hide",
                            Some("mam_device=bh"),
                            Some(&body),
                        ))
                        .await
                        .unwrap();
                    assert_eq!(r.status(), 200, "{sid} 任意状态可归档（叉不挑颜色）");
                }
                assert_eq!(
                    hid.lock().unwrap().as_slice(),
                    ["app-g".to_string(), "app-y".to_string()]
                );
                // 与桌面端「叉」同源：mark_read 删未读池行（tool, session_id）
                assert_eq!(
                    reads.lock().unwrap().as_slice(),
                    [
                        ("codex".to_string(), "app-g".to_string(), None::<String>),
                        ("codex".to_string(), "app-y".to_string(), None::<String>)
                    ]
                );
            });
        }

        #[tokio::test]
        async fn hide_rejects_cli() {
            let sessions = vec![inj_sess(
                "cli-g",
                crate::session::AgentType::Claude,
                3,
                crate::session::SessionStatus::Idle,
            )];
            let state = state_with_sessions(sessions);
            let app = router(state);
            let r = app
                .oneshot(req(
                    "POST",
                    "/m/api/v1/session-hide",
                    Some("mam_device=bh"),
                    Some(r#"{"sessionId":"cli-g"}"#),
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 400, "CLI 会话走 /session-close，不得软归档");
        }

        #[test]
        fn unhide_calls_seam_idempotent() {
            let _scan_guard = crate::adapter::scan_bus::test_guard();
            block_on_scan_test(async {
                let mut state = state_with_sessions(Vec::new());
                let unhid = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
                let u2 = unhid.clone();
                {
                    let s = std::sync::Arc::get_mut(&mut state).expect("独占");
                    s.board_hidden_unhide = std::sync::Arc::new(move |id| {
                        u2.lock().unwrap().push(id.to_string());
                        1
                    });
                }
                let app = router(state);
                let r = app
                    .oneshot(req(
                        "POST",
                        "/m/api/v1/session-unhide",
                        Some("mam_device=bh"),
                        Some(r#"{"sessionId":"any-1"}"#),
                    ))
                    .await
                    .unwrap();
                assert_eq!(r.status(), 200);
                assert_eq!(unhid.lock().unwrap().as_slice(), ["any-1".to_string()]);
            });
        }

        #[test]
        fn hide_and_unhide_request_action_after_database_writes() {
            let _scan_guard = crate::adapter::scan_bus::test_guard();
            block_on_scan_test(async {
                crate::adapter::scan_bus::reset_for_test();
                let (tx, rx) = std::sync::mpsc::channel();
                crate::adapter::scan_bus::set_test_tx_for_test(Some(tx.clone()));

                let mut state = state_with_sessions(vec![app_session(
                    "app-action",
                    crate::session::SessionStatus::Idle,
                )]);
                let writes = std::sync::Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));
                let read_writes = writes.clone();
                let hide_writes = writes.clone();
                {
                    let state = std::sync::Arc::get_mut(&mut state).expect("独占");
                    state.unread_mark_read = std::sync::Arc::new(move |_, _, _| {
                        read_writes.lock().unwrap().push("read");
                    });
                    state.board_hidden_hide = std::sync::Arc::new(move |_| {
                        hide_writes.lock().unwrap().push("hide");
                        1
                    });
                }
                let app = router(state);
                let online = app
                    .clone()
                    .oneshot(req(
                        "GET",
                        "/m/api/v1/sessions",
                        Some("mam_device=bh"),
                        None,
                    ))
                    .await
                    .unwrap();
                assert_eq!(online.status(), 200);
                // GET 只用于把认证 API 在线窗口预热；它自己的 rising-edge Action 不属于
                // hide 写后通知，清掉后再检查该路由的写后 Action。
                while rx.try_recv().is_ok() {}

                let response = app
                    .oneshot(req(
                        "POST",
                        "/m/api/v1/session-hide",
                        Some("mam_device=bh"),
                        Some(r#"{"sessionId":"app-action"}"#),
                    ))
                    .await
                    .unwrap();
                assert_eq!(response.status(), 200);
                let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(payload, serde_json::json!({ "ok": true }));
                assert_eq!(writes.lock().unwrap().as_slice(), ["read", "hide"]);
                assert!(matches!(
                    rx.recv_timeout(std::time::Duration::from_secs(1)),
                    Ok(crate::adapter::scan_bus::ScanReason::Action)
                ));
                assert!(rx.try_recv().is_err(), "hide 只排一条 Action");

                let mut state = state_with_sessions(Vec::new());
                let unhide_writes =
                    std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
                let record = unhide_writes.clone();
                {
                    let state = std::sync::Arc::get_mut(&mut state).expect("独占");
                    state.board_hidden_unhide = std::sync::Arc::new(move |id| {
                        record.lock().unwrap().push(id.to_string());
                        1
                    });
                }
                let response = router(state)
                    .oneshot(req(
                        "POST",
                        "/m/api/v1/session-unhide",
                        Some("mam_device=bh"),
                        Some(r#"{"sessionId":"app-action"}"#),
                    ))
                    .await
                    .unwrap();
                assert_eq!(response.status(), 200);
                let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(payload, serde_json::json!({ "ok": true, "removed": 1 }));
                assert_eq!(unhide_writes.lock().unwrap().as_slice(), ["app-action"]);
                assert!(matches!(
                    rx.recv_timeout(std::time::Duration::from_secs(1)),
                    Ok(crate::adapter::scan_bus::ScanReason::Action)
                ));
                assert!(rx.try_recv().is_err(), "unhide 只排一条 Action");

                let mut state = state_with_sessions(Vec::new());
                {
                    let state = std::sync::Arc::get_mut(&mut state).expect("独占");
                    state.board_hidden_unhide = std::sync::Arc::new(|_| 0);
                }
                let response = router(state)
                    .oneshot(req(
                        "POST",
                        "/m/api/v1/session-unhide",
                        Some("mam_device=bh"),
                        Some(r#"{"sessionId":"already-visible"}"#),
                    ))
                    .await
                    .unwrap();
                assert_eq!(response.status(), 200, "removed=0 仍保持幂等成功");
                assert!(rx.try_recv().is_err(), "无实际写入时不额外排扫描");
                crate::adapter::scan_bus::set_test_tx_for_test(None);
            });
        }
    }

    // ==== Task 4：session-open 归档回退（spec 2026-09-20-mobile-archive-history §6.2）====
    mod session_open_archive_fallback_tests {
        use super::*;
        use crate::database::SessionArchiveRow;

        /// 归档回退测试 state：活快照保持 test_state 默认（空会话集）——只换归档缝
        /// 与 spawn 缝。Arc::get_mut 就地换缝先例见 archive_api_tests::archive_state；
        /// 新路由结构性在 PIN gate 之后（nest 内层）：persist_device 播种 + req 带
        /// cookie 过闸（全文件先例；简报原始形态无凭据，同 Task 3 简报偏差修复 3）
        fn fallback_state(
            rows: Vec<SessionArchiveRow>,
            spawner: std::sync::Arc<crate::inject::resume::SpawnFn>,
        ) -> axum::Router {
            let mut st = test_state();
            let s = std::sync::Arc::get_mut(&mut st).expect("test_state 独占引用");
            s.archive_source = Box::new(move || rows.clone());
            s.resume_spawner = spawner;
            persist_device(&st, "arch");
            crate::remote::server::router(st)
        }

        /// 归档回退主路径：活快照未命中 + 登记表命中 → 构造 Session 走既有 resume
        /// 链——spawner 收到的载荷必须携带归档行 cwd（/tmp/proj-dead）与 resume 命令
        /// （codex resume dead-9，命令表 codex 条目产物），回执 200 opening，出手恰
        /// 一次（id 取自登记行而非远端输入的口径由实现侧保证：载荷命令里的是登记行
        /// session_id，若实现误回显远端输入，本测试输入与登记行同 id 无法区分——
        /// 双未命中 404 用例 + 实现注释守此口径）。
        /// 注：本测试在 Windows 上跑走 Windows 分支（open_session_terminal_with 按
        /// std::env::consts::OS 分派；macos_tcc 先例 :4614 同注），载荷断言按 cfg
        /// 分诊：macOS 断言 MacosApplescript 脚本全文、Windows 断言 SpawnSpec::Windows
        /// 的 cwd/args 字段——两分支断言语义同构（cwd + resume 命令落点），跨平台
        /// 均可编译（cfg! 运行时布尔，两分支全平台参与编译）。
        #[tokio::test]
        #[cfg_attr(
            not(any(windows, target_os = "macos")),
            ignore = "归档回退 resume 走注入/开窗链（platform 门）：仅 Windows/macOS"
        )]
        async fn dead_session_opens_from_archive() {
            let row = SessionArchiveRow {
                session_id: "dead-9".into(),
                dsh_instance_id: None,
                agent_type: "codex".into(),
                project_path: "/tmp/proj-dead".into(),
                project_name: "proj-dead".into(),
                title: None,
                last_status: "idle".into(),
                first_seen: String::new(),
                last_seen: chrono::Utc::now().to_rfc3339(),
                updated_at: String::new(),
            };
            let fired = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let f2 = fired.clone();
            let spawner: std::sync::Arc<crate::inject::resume::SpawnFn> =
                std::sync::Arc::new(move |spec: &crate::inject::resume::SpawnSpec| {
                    f2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if cfg!(windows) {
                        // Windows 分支：cwd 字段 = 归档行项目目录，args 携 resume 命令
                        // （wt 分支 `-d cwd cmd /k <resume>` / conhost 分支 `cmd /k`）
                        let crate::inject::resume::SpawnSpec::Windows { cwd, args, .. } = spec
                        else {
                            return Err("Windows 应收 Windows spec".into());
                        };
                        if cwd == "/tmp/proj-dead"
                            && args.iter().any(|a| a.contains("codex resume dead-9"))
                        {
                            Ok(())
                        } else {
                            Err(format!("payload 不含归档 cwd/resume 命令: {cwd} {args:?}"))
                        }
                    } else {
                        // macOS 分支：断言 AppleScript 脚本全文携带归档 cwd/resume 命令
                        let crate::inject::resume::SpawnSpec::MacosApplescript { script, .. } =
                            spec
                        else {
                            return Err("macOS 应收 MacosApplescript spec".into());
                        };
                        if !(script.contains("/tmp/proj-dead")
                            && script.contains("codex resume dead-9"))
                        {
                            return Err(format!("payload 不含归档 cwd/resume 命令: {script}"));
                        }
                        // 效果回查要真命中：种 argv 携特征的暗桩（见外层 spawn_effect_decoy 注）
                        super::spawn_effect_decoy("codex resume dead-9");
                        Ok(())
                    }
                });
            let app = fallback_state(vec![row], spawner);
            let r = app
                .oneshot(req(
                    "POST",
                    "/m/api/v1/session-open",
                    Some("mam_device=arch"),
                    Some(r#"{"sessionId":"dead-9"}"#),
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 200);
            let body = axum::body::to_bytes(r.into_body(), usize::MAX)
                .await
                .unwrap();
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["status"], "opening");
            assert_eq!(fired.load(std::sync::atomic::Ordering::SeqCst), 1);
        }

        /// 双未命中：活快照空 + 登记表空 → 既有 404 no_session 契约不破（归档回退
        /// 不得放宽未知 id 的拒绝口径）
        #[tokio::test]
        async fn neither_live_nor_archive_still_404() {
            let spawner: std::sync::Arc<crate::inject::resume::SpawnFn> =
                std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(()));
            let app = fallback_state(Vec::new(), spawner);
            let r = app
                .oneshot(req(
                    "POST",
                    "/m/api/v1/session-open",
                    Some("mam_device=arch"),
                    Some(r#"{"sessionId":"ghost"}"#),
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 404);
        }
    }
    // ==== 移动端附件上传（2026-09-20）：落盘 <会话 cwd>/.tuvis-attachments/<会话>/ ====

    /// 附件端点测试状态：单会话、project_path 指向 tempdir（零真实目录污染）
    fn attach_state(project_path: std::path::PathBuf, empty_cwd: bool) -> Arc<RemoteState> {
        let mut session = inj_sess(
            "sess_att",
            crate::session::AgentType::Claude,
            21,
            crate::session::SessionStatus::Processing,
        );
        session.project_path = if empty_cwd {
            String::new()
        } else {
            project_path.to_string_lossy().into_owned()
        };
        Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new({
                let session = session.clone();
                move || crate::session::SessionsResponse {
                    sessions: vec![session.clone()],
                    total_count: 1,
                    waiting_count: 0,
                }
            }),
            fresh_session_source: Box::new(move || crate::session::SessionsResponse {
                sessions: vec![session.clone()],
                total_count: 1,
                waiting_count: 0,
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            // C6：create 缝束缺省 stub（任务簿+发现/pid/工具探测/步距缝），仅
            // session-create 用例就地覆盖
            create_hub: create_hub_stub(),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            // 丁T3：本组测试的对话框在场探针缺省「无法判定」（None）——控制类注入
            // 照常投递；「在场即拒」的用例就地建 state 覆盖为假体（见 mode_switch_* 用例）
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": { "name": "t", "platform": "macos", "version": "0.0.0-test" },
                    "enabledTools": ["claude"]
                })
            }),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: std::sync::Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            desktop_language: Default::default(),
            // 任务 8：OpenCode 原生交互中枢——测试禁用默认（惰性容器，零 IO；本组用例不触原生路由）
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
        })
    }

    fn attach_req(uri: &str, cookie: Option<&str>, body: Body) -> axum::http::Request<Body> {
        let mut b = axum::http::Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/octet-stream");
        if let Some(c) = cookie {
            b = b.header("cookie", c);
        }
        b.body(body).unwrap()
    }

    /// 附件 E2E 的项目目录：唯一性来自 `test_support`（pid + 进程内原子序号），
    /// **不再**用 `as_nanos()`——旧写法同一微秒内撞名，与同进程并行跑的
    /// `remote::attachments` 族互相 `remove_dir_all`（存量 flake 同根因，
    /// 见 `test_support` 模块文档）。
    fn attach_tempdir() -> crate::test_support::TestDir {
        let d = crate::test_support::temp_dir("mam-attach-e2e");
        std::fs::create_dir_all(d.join(".git").join("info")).unwrap();
        d
    }

    fn attachment_write_gate(
        project: &std::path::Path,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
        tokio::sync::oneshot::Receiver<()>,
    ) {
        let (entered, entered_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        let (finished, finished_rx) = tokio::sync::oneshot::channel();
        crate::remote::api::attachment_test_hook::install(
            project.to_string_lossy().into_owned(),
            crate::remote::api::attachment_test_hook::Hook {
                entered,
                release: release_rx,
                finished,
            },
        );
        (entered_rx, release, finished_rx)
    }

    #[tokio::test]
    async fn attachment_revoked_while_write_waits_is_rejected_without_side_effects() {
        let project = attach_tempdir();
        let home = crate::test_support::temp_dir("attachment-revoke-home");
        let mut state = attach_state(project.path().to_path_buf(), false);
        let home_path = home.path().to_path_buf();
        Arc::get_mut(&mut state).unwrap().home_source =
            Box::new(move || Some(home_path.to_string_lossy().into_owned()));
        persist_named_device(&state, "mm", "测试设备");
        let (entered, release, finished) = attachment_write_gate(project.path());
        let request = tokio::spawn(router(state.clone()).oneshot(attach_req(
            "/m/api/v1/session-attachment?session_id=sess_att&name=a.txt",
            Some("mam_device=mm"),
            Body::from("payload"),
        )));
        tokio::time::timeout(std::time::Duration::from_secs(10), entered)
            .await
            .unwrap()
            .unwrap();
        state
            .store
            .with(|c| crate::remote::pairing::revoke_device(c, "mm").unwrap());
        release.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), finished)
            .await
            .unwrap()
            .unwrap();
        let response = request.await.unwrap().unwrap();
        let audits: i64 = state.store.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM write_audit WHERE action='attachment'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(
            response.status(),
            axum::http::StatusCode::FORBIDDEN,
            "写前撤销须拒绝"
        );
        assert!(!project.join(".tuvis-attachments").exists());
        assert!(!project.join(".git/info/exclude").exists());
        assert!(crate::remote::attachments::read_index(&home).is_empty());
        assert_eq!(audits, 0);
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn attachment_http_cancellation_keeps_permits_and_finishes_accounting() {
        use crate::services::opencode_native::policy::{self, OpenCodeInteractionPolicy};
        let project = attach_tempdir();
        let home = crate::test_support::temp_dir("attachment-cancel-home");
        let mut state = attach_state(project.path().to_path_buf(), false);
        let mut session = (state.fresh_session_source)().sessions.remove(0);
        session.agent_type = crate::session::AgentType::OpenCode;
        let state_mut = Arc::get_mut(&mut state).unwrap();
        state_mut.fresh_session_source = Box::new(move || crate::session::SessionsResponse {
            sessions: vec![session.clone()],
            total_count: 1,
            waiting_count: 0,
        });
        let home_path = home.path().to_path_buf();
        state_mut.home_source = Box::new(move || Some(home_path.to_string_lossy().into_owned()));
        policy::write_policy(&state.store, OpenCodeInteractionPolicy::LegacyCompatible).unwrap();
        persist_named_device(&state, "mm", "测试设备");
        let (entered, release, finished) = attachment_write_gate(project.path());
        let request = tokio::spawn(router(state.clone()).oneshot(attach_req(
            "/m/api/v1/session-attachment?session_id=sess_att&name=a.txt",
            Some("mam_device=mm"),
            Body::from("payload"),
        )));
        tokio::time::timeout(std::time::Duration::from_secs(10), entered)
            .await
            .unwrap()
            .unwrap();
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        let lock = state.opencode_native.legacy_lock("sess_att");
        assert!(lock.try_write().is_err(), "取消后写任务仍持路由许可");
        assert!(
            policy::write_policy(&state.store, OpenCodeInteractionPolicy::NativeOnly).is_err(),
            "取消后写任务仍持策略许可"
        );
        release.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), finished)
            .await
            .unwrap()
            .unwrap();
        let _completed = tokio::time::timeout(std::time::Duration::from_secs(10), lock.write())
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(project.join(".tuvis-attachments/sess_att/a.txt")).unwrap(),
            b"payload"
        );
        let entries = crate::remote::attachments::read_index(&home);
        let audits: i64 = state.store.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM write_audit WHERE action='attachment' AND result='ok'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(
            (entries.len(), audits),
            (1, 1),
            "落盘后的索引与审计必须完整"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn attachment_write_failure_is_recorded_in_audit() {
        use std::os::unix::fs::symlink;
        let project = attach_tempdir();
        let external = crate::test_support::temp_dir("attachment-failure-external");
        symlink(external.path(), project.join(".tuvis-attachments")).unwrap();
        let state = attach_state(project.path().to_path_buf(), false);
        persist_named_device(&state, "mm", "测试设备");
        let response = router(state.clone())
            .oneshot(attach_req(
                "/m/api/v1/session-attachment?session_id=sess_att&name=a.txt",
                Some("mam_device=mm"),
                Body::from("payload"),
            ))
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            axum::http::StatusCode::INTERNAL_SERVER_ERROR
        );
        let failures: i64 = state.store.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM write_audit WHERE action='attachment' AND result != 'ok'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(failures, 1, "写入失败必须留下审计记录");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn attachment_late_exclude_identity_failure_returns_warning_and_indexes_saved_file() {
        let project = attach_tempdir();
        let home = crate::test_support::temp_dir("attachment-late-warning-home");
        let external = crate::test_support::temp_dir("attachment-late-warning-external");
        let exclude = project.join(".git/info/exclude");
        std::fs::write(&exclude, b"original\n").unwrap();
        let sentinel = external.join("sentinel");
        crate::remote::attachments::tests::register_upload_exclude_hardlink(
            project.path(),
            sentinel.clone(),
        );
        let mut state = attach_state(project.path().to_path_buf(), false);
        let home_path = home.path().to_path_buf();
        Arc::get_mut(&mut state).unwrap().home_source =
            Box::new(move || Some(home_path.to_string_lossy().into_owned()));
        persist_named_device(&state, "mm", "测试设备");
        let response = router(state)
            .oneshot(attach_req(
                "/m/api/v1/session-attachment?session_id=sess_att&name=a.txt",
                Some("mam_device=mm"),
                Body::from("payload"),
            ))
            .await
            .unwrap();
        let status = response.status();
        let body = body_string(response).await;
        assert_eq!(status, 200, "已落盘附件必须成功返回：{body}");
        let receipt: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(receipt["excludeWarning"].as_str().is_some());
        let path = receipt["path"].as_str().unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"payload");
        let entries = crate::remote::attachments::read_index(&home);
        assert_eq!(entries.len(), 1, "重试之前已保存文件必须入索引");
        assert_eq!(entries[0].path, path);
        assert_eq!(std::fs::read(sentinel).unwrap(), b"original\n");
    }

    // 暂停钩子和选中实例镜像均为进程级状态，复用实例边界测试锁，防止相互串扰。
    use crate::services::dsh_control::production::tests::TEST_BOUNDARY_SERIAL as ATTACHMENT_TEST_LOCK;

    #[tokio::test]
    async fn attachment_rejects_dsh_child_and_unowned_session() {
        let project = attach_tempdir();
        for child in [true, false] {
            let mut state = attach_state(project.path().to_path_buf(), false);
            let mut session = inj_sess(
                "sess_att",
                crate::session::AgentType::Dsh,
                21,
                crate::session::SessionStatus::Processing,
            );
            session.project_path = project.path().to_string_lossy().into_owned();
            session.dsh_subagent = Some(child);
            session.dsh_instance_id = None;
            Arc::get_mut(&mut state).unwrap().fresh_session_source =
                Box::new(move || crate::session::SessionsResponse {
                    sessions: vec![session.clone()],
                    total_count: 1,
                    waiting_count: 0,
                });
            persist_named_device(&state, "mm", "测试设备");
            let r = router(state)
                .oneshot(attach_req(
                    "/m/api/v1/session-attachment?session_id=sess_att&name=a.txt",
                    Some("mam_device=mm"),
                    Body::from("test"),
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 403, "child={child}");
            let body: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
            let expected = if child {
                "DSH_SUBAGENT_READONLY"
            } else {
                "DSH_SESSION_OWNERSHIP_UNPROVEN"
            };
            assert_eq!(body["reasonCode"], expected);
            assert!(!project.join(".tuvis-attachments").exists());
            assert!(!project.join(".git/info/exclude").exists());
        }
    }

    /// A06 写入口锁（2026-11-15 补证批）：发送面 DSH 子会话必须 403
    /// `subagent_read_only`（门在 dsh_send_via_hub 首行，先于 hub 接线核对）。
    /// 与附件面同款锁；真实行为锁定，无生产改动。
    #[tokio::test]
    async fn send_rejects_dsh_child_session() {
        let proj = attach_tempdir();
        let mut state = attach_state(proj.path().to_path_buf(), false);
        let mut session = inj_sess(
            "sess_att",
            crate::session::AgentType::Dsh,
            21,
            crate::session::SessionStatus::Processing,
        );
        session.project_path = proj.path().to_string_lossy().into_owned();
        session.dsh_subagent = Some(true);
        session.dsh_instance_id = Some("inst-child".into());
        Arc::get_mut(&mut state).unwrap().fresh_session_source =
            Box::new(move || crate::session::SessionsResponse {
                sessions: vec![session.clone()],
                total_count: 1,
                waiting_count: 0,
            });
        persist_named_device(&state, "mm", "测试设备");
        let r = router(state)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_att","text":"子会话写尝试","actionId":"act-child-1"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "子会话发送必须拒绝");
        let body = body_string(r).await;
        assert!(
            body.contains("subagent_read_only"),
            "拒绝必须携带子会话只读错误码: {body}"
        );
    }

    /// A06 写入口锁（2026-11-15 补证批）：控制台入口面此前只靠「子 Agent 不出卡」
    /// 的扫描侧结构保证（scanner 契约有测），端点本身没有与发送/附件同款的
    /// 子会话执行门。补齐同款门：dsh_subagent=Some(true) → 403 subagent_read_only
    /// （先于开关门与票据签发）。
    #[tokio::test]
    async fn console_entry_rejects_dsh_child_session() {
        let proj = attach_tempdir();
        let mut state = attach_dsh_state(proj.path().to_path_buf(), Arc::new(|_: &str| Ok(())));
        {
            let s = Arc::get_mut(&mut state).unwrap();
            s.fresh_session_source = {
                let mut session = inj_sess(
                    "sess_att",
                    crate::session::AgentType::Dsh,
                    21,
                    crate::session::SessionStatus::Processing,
                );
                session.project_path = proj.path().to_string_lossy().into_owned();
                session.dsh_subagent = Some(true);
                session.dsh_instance_id = Some("inst-gate".into());
                let session = session;
                Box::new(move || crate::session::SessionsResponse {
                    sessions: vec![session.clone()],
                    total_count: 1,
                    waiting_count: 0,
                })
            };
            let mut mount = crate::remote::console_mount::ConsoleMount::new();
            mount.device_valid = Box::new(|_| true);
            s.dsh_console_mount = Some(Arc::new(mount));
            s.dsh_console_upstream_source = Some(Arc::new(|instance_id: &str| {
                Ok(crate::remote::console_upstream::ConsoleUpstream {
                    instance_id: instance_id.to_string(),
                    authority: "127.0.0.1:9".into(),
                    epoch: 3,
                })
            }));
        }
        persist_named_device(&state, "mm", "测试设备");
        let r = router(state)
            .oneshot(req(
                "GET",
                "/m/api/v1/dsh-console-entry?session_id=sess_att&instanceId=inst-gate",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "子会话控制台入口必须拒绝（写面对称）");
        let body = body_string(r).await;
        assert!(
            body.contains("subagent_read_only"),
            "拒绝必须携带子会话只读错误码: {body}"
        );
    }

    #[tokio::test]
    async fn attachment_upload_lands_in_project_dir_and_excludes_from_git() {
        let proj = attach_tempdir();
        // 单一 state 实例：设备注册与 router 必须同源（DeviceStore::memory 每个实例独立，
        // 分开构造会让注册的设备在 app 里不存在 → 403 假阴性）
        let state = attach_state(proj.path().to_path_buf(), false);
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .oneshot(attach_req(
                "/m/api/v1/session-attachment?session_id=sess_att&name=shot.png",
                Some("mam_device=mm"),
                Body::from(b"\x89PNG fake".as_slice()),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("\"path\"") && body.contains("\"size\":9"),
            "{body}"
        );
        // 落盘 = <cwd>/.tuvis-attachments/<session>/，**文件名保真**（5dc540a 用户
        // 裁决：移除纳秒+内容哈希前缀，保留原始名——文件池按名搜索、agent 识名
        // 依赖原名；仅同名才追加 (1)(2) 序号。本断言系 5dc540a 漏改，F4 订正）
        let dir = proj.join(".tuvis-attachments").join("sess_att");
        let entries: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
        assert_eq!(entries.len(), 1);
        let name = entries[0]
            .as_ref()
            .unwrap()
            .file_name()
            .to_string_lossy()
            .into_owned();
        assert_eq!(name, "shot.png", "原始文件名保真，无前缀污染");
        // git 本地排除：首份写入即幂等追加；二次上传不重复
        let exclude =
            std::fs::read_to_string(proj.join(".git").join("info").join("exclude")).unwrap();
        assert_eq!(exclude.matches(".tuvis-attachments/").count(), 1);
        // 二次上传：同一 state（设备注册仍有效），router 可重建
        let app = router(state.clone());
        let r = app
            .oneshot(attach_req(
                "/m/api/v1/session-attachment?session_id=sess_att&name=second.txt",
                Some("mam_device=mm"),
                Body::from("two"),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let exclude =
            std::fs::read_to_string(proj.join(".git").join("info").join("exclude")).unwrap();
        assert_eq!(exclude.matches(".tuvis-attachments/").count(), 1, "幂等");
    }

    #[tokio::test]
    async fn attachment_gate_and_error_contracts() {
        // 403：无设备 cookie（门禁防御）
        let proj = attach_tempdir();
        let state = attach_state(proj.path().to_path_buf(), false);
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .oneshot(attach_req(
                "/m/api/v1/session-attachment?session_id=sess_att&name=a.png",
                None,
                Body::from("x"),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 403);
        assert!(body_string(r).await.contains("\"error\":\"forbidden\""));
        // 404 no_session：未知会话
        let r = router(state.clone())
            .oneshot(attach_req(
                "/m/api/v1/session-attachment?session_id=nope&name=a.png",
                Some("mam_device=mm"),
                Body::from("x"),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 404);
        assert!(body_string(r).await.contains("no_session"));
        // 404 no_cwd：会话无项目目录（与 resume 同源口径）；empty-cwd state 需另注册设备
        let empty_state = attach_state(proj.path().to_path_buf(), true);
        persist_named_device(&empty_state, "mm", "测试设备");
        let r = router(empty_state)
            .oneshot(attach_req(
                "/m/api/v1/session-attachment?session_id=sess_att&name=a.png",
                Some("mam_device=mm"),
                Body::from("x"),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 404);
        assert!(body_string(r).await.contains("no_cwd"));
        // 413 too_large：超 20MB；H07 D1 回归——超限响应必须是**契约 JSON 错误体**
        // {"error":"too_large"}（可辨错误码），不是 axum 通用 413 裸体；复用已注册设备的 state
        let big = vec![0u8; crate::remote::attachments::MAX_ATTACHMENT_BYTES + 1];
        let r = router(state.clone())
            .oneshot(attach_req(
                "/m/api/v1/session-attachment?session_id=sess_att&name=a.bin",
                Some("mam_device=mm"),
                Body::from(big),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 413);
        let body = body_string(r).await;
        let parsed: serde_json::Value =
            serde_json::from_str(&body).expect("超限 413 必须返回 JSON 契约体");
        assert_eq!(
            parsed.get("error").and_then(|e| e.as_str()),
            Some("too_large"),
            "413 体必须带可辨错误码 too_large: {body}"
        );
    }

    // ===== P1-1 开关执行门（附件写盘 + 控制台准入；生产执行点的拒绝面）=====

    /// DSH 附件用例基座：attach_state 换 DSH 会话 + 注入带 host/会话解析与开关门
    /// 的 hub（`resolve_owned_session` 可过、仅门可判）。`gate` = 附件/控制台共用的
    /// 执行门注入（Err = 模拟开关关闭）。
    fn attach_dsh_state(
        project: std::path::PathBuf,
        gate: crate::services::dsh_control::SwitchExecutionGate,
    ) -> Arc<RemoteState> {
        attach_dsh_state_with_instance(project, gate, "inst-gate")
    }

    /// 代次边界用例（销项复审 P1-3）变体：自定义实例 id——关闭旗标/实例代次是
    /// **进程级全局静态**，本族用例各用独立实例 id，避免与并行用例（及族内
    /// 用例互间）在共享 "inst-gate" 上串扰。
    fn attach_dsh_state_with_instance(
        project: std::path::PathBuf,
        gate: crate::services::dsh_control::SwitchExecutionGate,
        instance: &str,
    ) -> Arc<RemoteState> {
        attach_dsh_state_with_resolver(project, gate, instance, Arc::new(attachment_test_target))
    }

    fn attachment_test_target(
        instance_id: &str,
        session_id: &str,
    ) -> Result<
        crate::services::dsh_control::model::Target,
        crate::services::dsh_control::error::DshError,
    > {
        Ok(crate::services::dsh_control::model::Target {
            host_id: instance_id.to_string(),
            epoch: 3,
            session_id: session_id.to_string(),
        })
    }

    fn attach_dsh_state_with_resolver(
        project: std::path::PathBuf,
        gate: crate::services::dsh_control::SwitchExecutionGate,
        instance: &str,
        resolver: crate::services::dsh_control::SessionResolver,
    ) -> Arc<RemoteState> {
        let proj = project.clone();
        let mut session = inj_sess(
            "sess_att",
            crate::session::AgentType::Dsh,
            21,
            crate::session::SessionStatus::Processing,
        );
        session.project_path = proj.to_string_lossy().into_owned();
        session.dsh_instance_id = Some(instance.to_owned());
        let state = attach_state(project, false);
        let mut state = Arc::try_unwrap(state).ok().expect("state 独占");
        state.fresh_session_source = Box::new(move || crate::session::SessionsResponse {
            sessions: vec![session.clone()],
            total_count: 1,
            waiting_count: 0,
        });
        // hub：host/会话解析可过（归属核验非本用例变量），开关门注入。
        // hub 的 sqlite 落在夹具项目目录内（生命周期与夹具同寿）。
        let db_path = proj.join("hub-gate.db");
        {
            let conn = rusqlite::Connection::open(&db_path).expect("建库");
            crate::database::schema::init(&conn).unwrap();
        }
        struct UnusedNative;
        impl crate::services::dsh_control::actions::NativeDispatch for UnusedNative {
            fn send_message<'a>(
                &'a self,
                _target: &'a crate::services::dsh_control::model::Target,
                _payload: &'a crate::services::dsh_control::model::SendPayload,
                _action_id: &'a str,
            ) -> futures::future::BoxFuture<
                'a,
                Result<
                    crate::services::dsh_control::actions::NativeSendOutcome,
                    crate::services::dsh_control::error::DshError,
                >,
            > {
                Box::pin(async move {
                    Err(crate::services::dsh_control::error::DshError::new(
                        crate::services::dsh_control::error::codes::UNSUPPORTED,
                        "not used in gate tests",
                    ))
                })
            }
        }
        let host = crate::services::dsh_control::model::LocalHost {
            host_id: instance.to_owned(),
            platform: "macos".into(),
            profile_dir: Default::default(),
            executable: Default::default(),
            pid: 42,
            started_at_ms: 1,
            epoch: 3,
            authority: "127.0.0.1:9".into(),
            package_sha256: String::new(),
        };
        let probe: crate::services::dsh_control::actions::HostProbe =
            Arc::new(move || Ok(host.clone()));
        let hub = crate::services::dsh_control::DshControlHub::with_native(
            crate::services::dsh_control::DshDb::Owned(Arc::new(std::sync::Mutex::new(
                rusqlite::Connection::open(&db_path).expect("连接"),
            ))),
            Arc::new(UnusedNative),
            probe,
            Some(resolver),
        );
        hub.set_switch_gate(Some(gate));
        hub.open_write_gate();
        state.dsh_control = hub;
        Arc::new(state)
    }

    enum AttachmentLifecycleCycle {
        CloseReopen,
        SelectAwayAndBack,
    }

    #[tokio::test]
    async fn f01_explicit_upload_from_before_close_reopen_is_rejected() {
        assert_f01_attachment_lifecycle(true, AttachmentLifecycleCycle::CloseReopen).await;
    }

    #[tokio::test]
    async fn f01_compat_upload_from_before_close_reopen_is_rejected() {
        assert_f01_attachment_lifecycle(false, AttachmentLifecycleCycle::CloseReopen).await;
    }

    #[tokio::test]
    async fn f01_explicit_upload_from_before_selection_roundtrip_is_rejected() {
        assert_f01_attachment_lifecycle(true, AttachmentLifecycleCycle::SelectAwayAndBack).await;
    }

    #[tokio::test]
    async fn f01_compat_upload_from_before_selection_roundtrip_is_rejected() {
        assert_f01_attachment_lifecycle(false, AttachmentLifecycleCycle::SelectAwayAndBack).await;
    }

    async fn assert_f01_attachment_lifecycle(explicit: bool, cycle: AttachmentLifecycleCycle) {
        use crate::services::dsh_control::{error::codes, production};
        use std::time::Duration;

        const TIMEOUT: Duration = Duration::from_secs(5);
        const A: &str = "inst-f01-a";
        const B: &str = "inst-f01-b";
        const ORIGINAL_EXCLUDE: &[u8] = b"# fixture\nlocal-cache/\n";
        const FRESH: &[u8] = b"fresh attachment fixture";

        let _serial = ATTACHMENT_TEST_LOCK.lock().await;
        struct RestoreSelection(Option<String>);
        impl Drop for RestoreSelection {
            fn drop(&mut self) {
                production::set_selected_mirror(self.0.as_deref());
            }
        }
        let _restore = RestoreSelection(production::selected_mirror());
        production::set_selected_mirror(Some(A));
        let initial_generation = production::instance_generation(A);
        let project = attach_tempdir();
        let exclude = project.join(".git/info/exclude");
        std::fs::write(&exclude, ORIGINAL_EXCLUDE).unwrap();

        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let barrier = std::sync::Mutex::new(Some((entered_tx, release_rx)));
        let pause_once = move || {
            let waiting = barrier.lock().unwrap().take();
            if let Some((entered, release)) = waiting {
                if entered.send(()).is_ok() {
                    // 断言失败时发送端析构也会解锁，避免挂住测试进程。
                    let _ = release.recv_timeout(TIMEOUT);
                }
            }
        };
        let state = match cycle {
            AttachmentLifecycleCycle::CloseReopen => {
                let state = attach_dsh_state_with_instance(
                    project.path().to_path_buf(),
                    Arc::new(|_| Ok(())),
                    A,
                );
                let mut state = Arc::try_unwrap(state).ok().expect("state 独占");
                let scan = state.fresh_session_source;
                state.fresh_session_source = Box::new(move || {
                    let snapshot = scan();
                    pause_once();
                    snapshot
                });
                Arc::new(state)
            }
            AttachmentLifecycleCycle::SelectAwayAndBack => attach_dsh_state_with_resolver(
                project.path().to_path_buf(),
                Arc::new(|_| Ok(())),
                A,
                Arc::new(move |instance, session| {
                    let target = attachment_test_target(instance, session);
                    pause_once();
                    target
                }),
            ),
        };
        persist_named_device(&state, "mm", "测试设备");
        let request = move |name: &str, bytes: &'static [u8]| {
            let mut uri = format!("/m/api/v1/session-attachment?session_id=sess_att&name={name}");
            if explicit {
                uri.push_str(&format!("&instanceId={A}"));
            }
            attach_req(&uri, Some("mam_device=mm"), Body::from(bytes))
        };
        let app = router(state);
        let pending = tokio::spawn(app.clone().oneshot(request("old.txt", b"old fixture")));
        tokio::time::timeout(TIMEOUT, entered_rx)
            .await
            .expect("旧请求须到达扫描或核验屏障")
            .unwrap();
        let expected_reason = match cycle {
            AttachmentLifecycleCycle::CloseReopen => {
                let epoch = production::mark_closing(A);
                let reopened = production::clear_closing_and_advance(A, epoch);
                if !reopened {
                    production::clear_closing_if(A, epoch);
                }
                assert!(reopened, "夹具须完成重开");
                codes::SWITCH_OFF
            }
            AttachmentLifecycleCycle::SelectAwayAndBack => {
                production::record_instance_selection(Some(A), B);
                assert_eq!(production::selected_mirror().as_deref(), Some(B));
                production::record_instance_selection(Some(B), A);
                codes::INSTANCE_SWITCHED
            }
        };
        assert_eq!(production::selected_mirror().as_deref(), Some(A));
        assert!(!production::is_closing(A));
        assert!(production::instance_generation(A) > initial_generation);
        release_tx.send(()).expect("夹具须等到周期完成才继续");

        let old = tokio::time::timeout(TIMEOUT, pending)
            .await
            .expect("旧请求须结束")
            .unwrap()
            .unwrap();
        let old_status = old.status();
        let old_body = body_string(old).await;
        let root = project.join(".tuvis-attachments");
        let formal_count = attachment_entry_count(&root.join("sess_att"));
        let staging_count = attachment_entry_count(&root.join(".staging"));
        let unchanged_exclude = std::fs::read(&exclude).unwrap() == ORIGINAL_EXCLUDE;

        // 先保存拒绝路径的副作用，再单独跑正例；后者允许正常追加 Git exclude。
        let fresh = tokio::time::timeout(TIMEOUT, app.oneshot(request("fresh.txt", FRESH)))
            .await
            .expect("新请求须结束")
            .unwrap();
        assert_eq!(fresh.status(), 200, "新请求须正常受理");
        assert_eq!(
            std::fs::read(root.join("sess_att/fresh.txt")).unwrap(),
            FRESH
        );

        let reason = serde_json::from_str::<serde_json::Value>(&old_body).unwrap();
        assert!(
            matches!(old_status.as_u16(), 403 | 409)
                && (reason["reasonCode"] == expected_reason
                    || reason["reasonCode"] == codes::SWITCH_OFF)
                && formal_count == 0
                && staging_count == 0
                && unchanged_exclude,
            "旧请求须拒绝且不改磁盘：status={old_status}, reason={reason}, \
             formal={formal_count}, staging={staging_count}, exclude_unchanged={unchanged_exclude}"
        );
    }

    /// 写任务进入发布点后「关闭首步旗标」落地，仍不得发布文件或遗留临时物
    /// （销项复审 P1 关闭面：关闭先发生 → 本次上传在创建正式文件之前被拒，
    /// 409 instance_closing）；无关闭对照照常落盘（文件名字节一致）。
    #[tokio::test(flavor = "multi_thread")]
    async fn close_before_publish_no_file_no_temp() {
        use crate::services::dsh_control::error::codes;

        let _serial = ATTACHMENT_TEST_LOCK.lock().await;
        let proj = attach_tempdir();
        let root = std::fs::canonicalize(proj.path()).unwrap();
        let state = attach_dsh_state(proj.path().to_path_buf(), Arc::new(|_| Ok(())));
        persist_named_device(&state, "mm", "测试设备");
        // 全局面清理守卫：断言失败也清旗标与暂停钩子，不毒化同进程其他用例。
        // P1-2 起旗标带纪元：清理按 mark_closing 返回的纪元条件清除（纪元槽在
        // 测试体标记时回填；断言失败时槽空 = 尚未标记，无需清）。
        let closing_epoch: Arc<std::sync::Mutex<Option<usize>>> = Default::default();
        struct Cleanup(Arc<std::sync::Mutex<Option<usize>>>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(epoch) = *self.0.lock().unwrap() {
                    crate::services::dsh_control::production::clear_closing_if("inst-gate", epoch);
                }
                *crate::remote::attachments::TEST_BEFORE_ATTACHMENT_PUBLISH
                    .lock()
                    .unwrap() = None;
            }
        }
        let _cleanup = Cleanup(Arc::clone(&closing_epoch));
        // 对照（无关闭、无暂停钩子）：照常落盘，文件名与字节一致。
        let ok = router(Arc::clone(&state))
            .oneshot(attach_req(
                "/m/api/v1/session-attachment?session_id=sess_att&instanceId=inst-gate&name=control.txt",
                Some("mam_device=mm"),
                Body::from("对照字节".as_bytes().to_vec()),
            ))
            .await
            .unwrap();
        assert_eq!(ok.status(), 200, "无关闭对照必须照常落盘");
        let control = proj
            .path()
            .join(".tuvis-attachments")
            .join("sess_att")
            .join("control.txt");
        assert_eq!(
            std::fs::read(&control).unwrap(),
            "对照字节".as_bytes(),
            "对照文件名字节一致"
        );
        // 竞态：写任务停在发布点 → 关闭首步旗标落地 → 释放 → 409，零正式文件。
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let entered_tx = std::sync::Mutex::new(Some(entered_tx));
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = std::sync::Mutex::new(release_rx);
        *crate::remote::attachments::TEST_BEFORE_ATTACHMENT_PUBLISH
            .lock()
            .unwrap() = Some((
            root,
            Arc::new(move || {
                if let Some(tx) = entered_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                let _ = release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(5));
            }),
        ));
        let state_for_upload = Arc::clone(&state);
        let upload = tokio::spawn(async move {
            router(state_for_upload)
                .oneshot(attach_req(
                    "/m/api/v1/session-attachment?session_id=sess_att&instanceId=inst-gate&name=race.txt",
                    Some("mam_device=mm"), Body::from("竞态字节"),
                ))
                .await
                .unwrap()
        });
        let entered = tokio::time::timeout(std::time::Duration::from_secs(3), entered_rx).await;
        let epoch = crate::services::dsh_control::production::mark_closing("inst-gate");
        *closing_epoch.lock().unwrap() = Some(epoch);
        let _ = release_tx.send(());
        let response = tokio::time::timeout(std::time::Duration::from_secs(5), upload).await;
        assert!(matches!(entered, Ok(Ok(()))), "写任务必须到达发布屏障");
        let response = response.expect("上传须结束").unwrap();
        let status = response.status();
        let body = body_string(response).await;
        let entries = std::fs::read_dir(proj.path().join(".tuvis-attachments").join("sess_att"))
            .map(|it| it.count())
            .unwrap_or(0);
        assert_eq!(entries, 1, "发布点拒绝不得创建正式文件（目录内仅对照文件）");
        assert!(
            status == 409 && body.contains("instance_closing") && body.contains(codes::SWITCH_OFF),
            "关闭面发布点拒绝须 409 instance_closing + 机器码: status={status}, body={body}"
        );
    }

    // ===== P1-3 附件上传原子代次边界（销项复审）：受理捕获实例代次，发布点比对 =====
    //
    // 关闭三层检查是无状态布尔 is_closing——最后检查通过后 create_new 前关闭仍可
    // 落地（①）；关闭+重开（旗标清除）后排队旧上传按**新开关状态**继续写（②）。
    // 修法：受理时捕获 `instance_generation(id)`，发布点比对「受理代次 == 当前
    // 代次」，失配 → `StaleUploadGeneration`（409 + 机器码同族）。代次推进点 =
    // mark_closing（关闭）与 enable/重开（重开），与旗标同锁域（原子边界）。
    //
    // 测试用生产原语（mark_closing / clear_closing_if）驱动生命周期终态——与既有
    // 关闭面用例同一惯例（静态全局直接驱动 + 守卫清理）；enable 真实路径的代次
    // 推进另在 switch_tests 用 Fixture 驱动锁定。

    /// RED a：受理在先（入口捕获代次），关闭在发布点前落地 → 旧上传拒绝
    /// （409 instance_closing 关闭面），零正式文件零残留。
    #[tokio::test(flavor = "multi_thread")]
    async fn upload_refused_when_close_lands_at_publish_zero_file() {
        use crate::services::dsh_control::error::codes;

        let _serial = ATTACHMENT_TEST_LOCK.lock().await;
        const INSTANCE: &str = "inst-stale-a";
        let proj = attach_tempdir();
        let root = std::fs::canonicalize(proj.path()).unwrap();
        let state = attach_dsh_state_with_instance(
            proj.path().to_path_buf(),
            Arc::new(|_| Ok(())),
            INSTANCE,
        );
        persist_named_device(&state, "mm", "测试设备");
        // 全局面清理守卫：断言失败也清旗标与暂停钩子，不毒化同进程其他用例。
        let closing_epoch: Arc<std::sync::Mutex<Option<usize>>> = Default::default();
        struct Cleanup(Arc<std::sync::Mutex<Option<usize>>>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(epoch) = *self.0.lock().unwrap() {
                    crate::services::dsh_control::production::clear_closing_if(INSTANCE, epoch);
                }
                *crate::remote::attachments::TEST_BEFORE_ATTACHMENT_PUBLISH
                    .lock()
                    .unwrap() = None;
            }
        }
        let _cleanup = Cleanup(Arc::clone(&closing_epoch));
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let entered_tx = std::sync::Mutex::new(Some(entered_tx));
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = std::sync::Mutex::new(release_rx);
        *crate::remote::attachments::TEST_BEFORE_ATTACHMENT_PUBLISH
            .lock()
            .unwrap() = Some((
            root,
            Arc::new(move || {
                if let Some(tx) = entered_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                let _ = release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(5));
            }),
        ));
        let state_for_upload = Arc::clone(&state);
        let upload = tokio::spawn(async move {
            router(state_for_upload)
                .oneshot(attach_req(
                    &format!("/m/api/v1/session-attachment?session_id=sess_att&instanceId={INSTANCE}&name=race.txt"),
                    Some("mam_device=mm"), Body::from("旧上传字节"),
                ))
                .await
                .unwrap()
        });
        // 受理完成（入口捕获代次）且写任务已停在发布点，然后关闭落地。
        let entered = tokio::time::timeout(std::time::Duration::from_secs(3), entered_rx).await;
        assert!(
            matches!(entered, Ok(Ok(()))),
            "写任务必须到达发布屏障（受理在先）"
        );
        let epoch = crate::services::dsh_control::production::mark_closing(INSTANCE);
        *closing_epoch.lock().unwrap() = Some(epoch);
        let _ = release_tx.send(());
        let response = tokio::time::timeout(std::time::Duration::from_secs(5), upload).await;
        let response = response.expect("上传须结束").unwrap();
        let status = response.status();
        let body = body_string(response).await;
        let entries = std::fs::read_dir(proj.path().join(".tuvis-attachments").join("sess_att"))
            .map(|it| it.count())
            .unwrap_or(0);
        assert_eq!(entries, 0, "关闭落地后的旧上传零正式文件零残留");
        assert!(
            status == 409 && body.contains("instance_closing") && body.contains(codes::SWITCH_OFF),
            "关闭面拒绝须 409 instance_closing + 机器码: status={status}, body={body}"
        );
    }

    /// 销项审查发现 1（P1）：发布点复核（publish_check）与文件创建**无共同临界
    /// 区**——比对通过后、create_new 完成之间关闭仍可落地，旧实现直接创建文件
    /// 不再复核（本用例 RED：文件留存）。写任务停在创建前屏障（此时发布点复核
    /// **已通过**），关闭在此落地 → 释放 → 文件被创建；修法 = 创建前 + 创建后
    /// 各一次 is_closing 复核，后检删除刚创建的文件并拒绝（409 + 正式目录无
    /// 文件——「文件创建后被清理」）。
    #[tokio::test(flavor = "multi_thread")]
    async fn attachment_publish_then_close_cleanup() {
        use crate::services::dsh_control::error::codes;

        let _serial = ATTACHMENT_TEST_LOCK.lock().await;
        const INSTANCE: &str = "inst-pub-close";
        let proj = attach_tempdir();
        let root = std::fs::canonicalize(proj.path()).unwrap();
        let state = attach_dsh_state_with_instance(
            proj.path().to_path_buf(),
            Arc::new(|_| Ok(())),
            INSTANCE,
        );
        persist_named_device(&state, "mm", "测试设备");
        // 全局面清理守卫：断言失败也清旗标与暂停钩子，不毒化同进程其他用例。
        let closing_epoch: Arc<std::sync::Mutex<Option<usize>>> = Default::default();
        struct Cleanup(Arc<std::sync::Mutex<Option<usize>>>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(epoch) = *self.0.lock().unwrap() {
                    crate::services::dsh_control::production::clear_closing_if(INSTANCE, epoch);
                }
                *crate::remote::attachments::TEST_BEFORE_ATTACHMENT_COMMIT
                    .lock()
                    .unwrap() = None;
            }
        }
        let _cleanup = Cleanup(Arc::clone(&closing_epoch));
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let entered_tx = std::sync::Mutex::new(Some(entered_tx));
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = std::sync::Mutex::new(release_rx);
        *crate::remote::attachments::TEST_BEFORE_ATTACHMENT_COMMIT
            .lock()
            .unwrap() = Some((
            root,
            Arc::new(move || {
                if let Some(tx) = entered_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                let _ = release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(5));
            }),
        ));
        let state_for_upload = Arc::clone(&state);
        let upload = tokio::spawn(async move {
            router(state_for_upload)
                .oneshot(attach_req(
                    &format!("/m/api/v1/session-attachment?session_id=sess_att&instanceId={INSTANCE}&name=race.txt"),
                    Some("mam_device=mm"), Body::from("发布通过后关闭落地字节"),
                ))
                .await
                .unwrap()
        });
        // 写任务已越过发布点复核（比对通过），停在正式文件创建前。
        let entered = tokio::time::timeout(std::time::Duration::from_secs(3), entered_rx).await;
        assert!(
            matches!(entered, Ok(Ok(()))),
            "写任务必须到达创建前屏障（发布点复核已通过）"
        );
        // 关闭在此落地（旗标 + 代次推进）——精确覆盖「比对通过 → 创建完成」竞态窗。
        let epoch = crate::services::dsh_control::production::mark_closing(INSTANCE);
        *closing_epoch.lock().unwrap() = Some(epoch);
        let _ = release_tx.send(());
        let response = tokio::time::timeout(std::time::Duration::from_secs(5), upload).await;
        let response = response.expect("上传须结束").unwrap();
        let status = response.status();
        let body = body_string(response).await;
        assert_attachment_dirs_empty(proj.path());
        assert!(
            status == 409 && body.contains("instance_closing") && body.contains(codes::SWITCH_OFF),
            "创建后关闭拒绝须 409 instance_closing + 机器码: status={status}, body={body}"
        );
    }

    /// 预检后经历关闭重开，旧上传拒绝，新代次上传正常发布。
    #[tokio::test(flavor = "multi_thread")]
    async fn attachment_publish_close_reopen_cycle_rejected() {
        use crate::services::dsh_control::error::codes;

        let _serial = ATTACHMENT_TEST_LOCK.lock().await;
        const INSTANCE: &str = "inst-pub-close-reopen";
        let proj = attach_tempdir();
        let root = std::fs::canonicalize(proj.path()).unwrap();
        let state = attach_dsh_state_with_instance(
            proj.path().to_path_buf(),
            Arc::new(|_| Ok(())),
            INSTANCE,
        );
        persist_named_device(&state, "mm", "测试设备");
        // 全局面清理守卫：断言失败也清旗标与暂停钩子，不毒化同进程其他用例
        // （本用例旗标在屏障内已随重开退场，clear_closing_if 按纪元失配 no-op）。
        let closing_epoch: Arc<std::sync::Mutex<Option<usize>>> = Default::default();
        struct Cleanup(Arc<std::sync::Mutex<Option<usize>>>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(epoch) = *self.0.lock().unwrap() {
                    crate::services::dsh_control::production::clear_closing_if(INSTANCE, epoch);
                }
                *crate::remote::attachments::TEST_BEFORE_ATTACHMENT_COMMIT
                    .lock()
                    .unwrap() = None;
            }
        }
        let _cleanup = Cleanup(Arc::clone(&closing_epoch));
        let gen_before = crate::services::dsh_control::production::instance_generation(INSTANCE);
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let entered_tx = std::sync::Mutex::new(Some(entered_tx));
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = std::sync::Mutex::new(release_rx);
        *crate::remote::attachments::TEST_BEFORE_ATTACHMENT_COMMIT
            .lock()
            .unwrap() = Some((
            root,
            Arc::new(move || {
                if let Some(tx) = entered_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                let _ = release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(5));
            }),
        ));
        let state_for_upload = Arc::clone(&state);
        let upload = tokio::spawn(async move {
            router(state_for_upload)
                .oneshot(attach_req(
                    &format!("/m/api/v1/session-attachment?session_id=sess_att&instanceId={INSTANCE}&name=race-reopen.txt"),
                    Some("mam_device=mm"), Body::from("关闭重开周期内到达的旧上传字节"),
                ))
                .await
                .unwrap()
        });
        // 写任务已越过发布点复核（比对通过），停在正式文件创建前。
        let entered = tokio::time::timeout(std::time::Duration::from_secs(3), entered_rx).await;
        assert!(
            matches!(entered, Ok(Ok(()))),
            "写任务必须到达创建前屏障（发布点复核已通过）"
        );
        // **完整关闭+重开周期**在屏障内落地：mark_closing（旗标 + 代次 +1）→
        // enable 复合清旗+推进（代次再 +1）——旗标退场、代次共推进两次。
        let epoch = crate::services::dsh_control::production::mark_closing(INSTANCE);
        *closing_epoch.lock().unwrap() = Some(epoch);
        assert!(
            crate::services::dsh_control::production::clear_closing_and_advance(INSTANCE, epoch),
            "前提：重开复合清除按观察纪元成功"
        );
        assert!(
            !crate::services::dsh_control::production::is_closing(INSTANCE),
            "前提：重开后旗标必须退场（旧实现的后检在此放行）"
        );
        let _ = release_tx.send(());
        let response = tokio::time::timeout(std::time::Duration::from_secs(5), upload).await;
        let response = response.expect("上传须结束").unwrap();
        let status = response.status();
        let body = body_string(response).await;
        assert_eq!(
            crate::services::dsh_control::production::instance_generation(INSTANCE),
            gen_before + 2,
            "周期必须恰好推进两次代次（mark_closing +1、复合清除+推进 +1）"
        );
        assert_attachment_dirs_empty(proj.path());
        assert!(
            status == 409
                && body.contains("stale_upload_generation")
                && body.contains(codes::SWITCH_OFF),
            "重开周期拒绝须 409 stale_upload_generation + 机器码: status={status}, body={body}"
        );
        // 清除单次屏障，新请求重新捕获受理代次。
        *crate::remote::attachments::TEST_BEFORE_ATTACHMENT_COMMIT
            .lock()
            .unwrap() = None;
        let fresh = b"bytes accepted after reopen";
        let response = publish_test_upload(state, INSTANCE, "race-reopen.txt", fresh).await;
        assert_eq!(response.status(), 200);
        let files: Vec<_> = std::fs::read_dir(proj.path().join(".tuvis-attachments/sess_att"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(files.len(), 1);
        assert_eq!(std::fs::read(&files[0]).unwrap(), fresh);
        assert_eq!(
            attachment_entry_count(&proj.path().join(".tuvis-attachments/.staging")),
            0
        );
    }

    fn attachment_entry_count(dir: &std::path::Path) -> usize {
        match std::fs::read_dir(dir) {
            Ok(entries) => entries.count(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
            Err(error) => panic!("读取附件目录 {} 失败: {error}", dir.display()),
        }
    }

    fn assert_attachment_dirs_empty(project: &std::path::Path) {
        let root = project.join(".tuvis-attachments");
        assert_eq!(
            attachment_entry_count(&root.join("sess_att")),
            0,
            "正式目录"
        );
        assert_eq!(
            attachment_entry_count(&root.join(".staging")),
            0,
            "暂存目录"
        );
    }

    async fn publish_test_upload(
        state: Arc<RemoteState>,
        instance: &str,
        name: &str,
        bytes: &'static [u8],
    ) -> axum::response::Response {
        router(state)
            .oneshot(attach_req(
                &format!("/m/api/v1/session-attachment?session_id=sess_att&instanceId={instance}&name={name}"),
                Some("mam_device=mm"),
                Body::from(bytes),
            ))
            .await
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn attachment_publish_pause_close_never_appears_staging_cleaned() {
        assert_attachment_commit_refused("inst-pub-pause-close", true, "instance_closing").await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn attachment_publish_refused_after_instance_switch() {
        assert_attachment_commit_refused("A", false, "stale_upload_generation").await;
    }

    async fn assert_attachment_commit_refused(instance: &'static str, close: bool, error: &str) {
        use crate::services::dsh_control::{error::codes, production};

        let _serial = ATTACHMENT_TEST_LOCK.lock().await;
        let proj = attach_tempdir();
        let state = attach_dsh_state_with_instance(
            proj.path().to_path_buf(),
            Arc::new(|_| Ok(())),
            instance,
        );
        persist_named_device(&state, "mm", "测试设备");
        struct Cleanup(&'static str, Option<usize>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(epoch) = self.1 {
                    production::clear_closing_if(self.0, epoch);
                }
                *crate::remote::attachments::TEST_BEFORE_ATTACHMENT_COMMIT
                    .lock()
                    .unwrap() = None;
            }
        }
        let mut cleanup = Cleanup(instance, None);
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let entered_tx = std::sync::Mutex::new(Some(entered_tx));
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = std::sync::Mutex::new(release_rx);
        *crate::remote::attachments::TEST_BEFORE_ATTACHMENT_COMMIT
            .lock()
            .unwrap() = Some((
            std::fs::canonicalize(proj.path()).unwrap(),
            Arc::new(move || {
                if let Some(tx) = entered_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                let _ = release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(5));
            }),
        ));
        let upload = tokio::spawn(publish_test_upload(
            state,
            instance,
            "paused.txt",
            b"staged bytes",
        ));
        tokio::time::timeout(std::time::Duration::from_secs(3), entered_rx)
            .await
            .expect("上传须到达提交屏障")
            .unwrap();
        let root = proj.path().join(".tuvis-attachments");
        assert_eq!(attachment_entry_count(&root.join("sess_att")), 0);
        assert_eq!(attachment_entry_count(&root.join(".staging")), 1);
        if close {
            cleanup.1 = Some(production::mark_closing(instance));
        } else {
            production::advance_instance_generation(instance);
        }
        release_tx.send(()).unwrap();
        let response = tokio::time::timeout(std::time::Duration::from_secs(5), upload)
            .await
            .expect("上传须结束")
            .unwrap();
        let status = response.status();
        let body = body_string(response).await;
        assert!(
            status == 409 && body.contains(error) && body.contains(codes::SWITCH_OFF),
            "status={status}, body={body}"
        );
        assert_attachment_dirs_empty(proj.path());
        assert!(!proj.join(".git/info/exclude").exists());
    }

    #[test]
    fn attachment_cancel_before_commit_never_publishes_and_cleans_staging() {
        const INSTANCE: &str = "inst-pub-cancel";
        const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

        let _serial = ATTACHMENT_TEST_LOCK.blocking_lock();
        let proj = attach_tempdir();
        let state = attach_dsh_state_with_instance(
            proj.path().to_path_buf(),
            Arc::new(|_| Ok(())),
            INSTANCE,
        );
        persist_named_device(&state, "mm", "测试设备");
        let exclude = proj.join(".git/info/exclude");
        let original_exclude = b"# existing patterns\nlocal-cache/\n";
        std::fs::write(&exclude, original_exclude).unwrap();

        struct ClearCommitHook;
        impl Drop for ClearCommitHook {
            fn drop(&mut self) {
                *crate::remote::attachments::TEST_BEFORE_ATTACHMENT_COMMIT
                    .lock()
                    .unwrap() = None;
            }
        }
        let _clear_hook = ClearCommitHook;
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let entered_tx = std::sync::Mutex::new(Some(entered_tx));
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = std::sync::Mutex::new(release_rx);
        *crate::remote::attachments::TEST_BEFORE_ATTACHMENT_COMMIT
            .lock()
            .unwrap() = Some((
            std::fs::canonicalize(proj.path()).unwrap(),
            Arc::new(move || {
                if let Some(tx) = entered_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(TIMEOUT + TIMEOUT)
                    .expect("须在请求取消后放行 worker");
            }),
        ));

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let root = &proj.path().join(".tuvis-attachments");
        runtime.block_on(async move {
            let upload = tokio::spawn(publish_test_upload(
                state,
                INSTANCE,
                "cancelled.txt",
                b"staged bytes",
            ));
            tokio::time::timeout(TIMEOUT, entered_rx)
                .await
                .expect("上传须到达提交屏障")
                .unwrap();
            assert_eq!(attachment_entry_count(&root.join("sess_att")), 0);
            assert_eq!(attachment_entry_count(&root.join(".staging")), 1);

            upload.abort();
            let error = tokio::time::timeout(TIMEOUT, upload)
                .await
                .expect("请求任务须结束")
                .expect_err("上传请求须在放行前取消");
            assert!(error.is_cancelled());
            release_tx.send(()).unwrap();
        });
        // 请求已经取消，但关闭专用 runtime 仍会等待阻塞 worker 退出。
        drop(runtime);

        assert_eq!(
            attachment_entry_count(&root.join(".staging")),
            0,
            "暂存目录"
        );
        assert_eq!(
            attachment_entry_count(&root.join("sess_att")),
            0,
            "请求取消后不得发布正式附件"
        );
        assert_eq!(std::fs::read(exclude).unwrap(), original_exclude);
    }

    #[tokio::test]
    async fn attachment_publish_normal_upload_bytes_and_dedup() {
        let _serial = ATTACHMENT_TEST_LOCK.lock().await;
        const INSTANCE: &str = "inst-pub-dedup";
        let proj = attach_tempdir();
        let state = attach_dsh_state_with_instance(
            proj.path().to_path_buf(),
            Arc::new(|_| Ok(())),
            INSTANCE,
        );
        persist_named_device(&state, "mm", "测试设备");
        let dir = proj.path().join(".tuvis-attachments/sess_att");
        let first = b"first\0\xff";
        let second = b"second\0\xfe";
        let response = publish_test_upload(Arc::clone(&state), INSTANCE, "same.txt", first).await;
        assert_eq!(response.status(), 200);
        assert_eq!(std::fs::read(dir.join("same.txt")).unwrap(), first);
        let response = publish_test_upload(state, INSTANCE, "same.txt", second).await;
        assert_eq!(response.status(), 200);
        assert_eq!(attachment_entry_count(&dir), 2);
        assert_eq!(std::fs::read(dir.join("same.txt")).unwrap(), first);
        assert_eq!(std::fs::read(dir.join("same (1).txt")).unwrap(), second);
        assert_eq!(
            attachment_entry_count(&proj.path().join(".tuvis-attachments/.staging")),
            0
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn attachment_publish_ownership_failure_no_final_no_staging() {
        let _serial = ATTACHMENT_TEST_LOCK.lock().await;
        const INSTANCE: &str = "inst-pub-symlink";
        let proj = attach_tempdir();
        let root = proj.path().join(".tuvis-attachments");
        let target = proj.path().join("symlink-target");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, root.join("sess_att")).unwrap();
        let state = attach_dsh_state_with_instance(
            proj.path().to_path_buf(),
            Arc::new(|_| Ok(())),
            INSTANCE,
        );
        persist_named_device(&state, "mm", "测试设备");
        let response = publish_test_upload(state, INSTANCE, "refused.txt", b"refused bytes").await;
        assert_eq!(response.status(), 500);
        let body: serde_json::Value = serde_json::from_str(&body_string(response).await).unwrap();
        assert_eq!(body["error"], "io");
        assert_attachment_dirs_empty(proj.path());
        assert!(!proj.join(".git/info/exclude").exists());
    }

    /// 销项审查发现 2（P2）：enable 清旗与推进代次必须是**同锁复合操作**
    /// （`clear_closing_and_advance`）——复合完成后受理的上传捕获推进后代次，
    /// 发布点比对相等 → 照常落盘。两步分开锁的旧实现存在「已清旗、未推进」
    /// 窗口：其间受理的上传会被 enable 推进**误拒** stale_upload_generation。
    /// 该竞态窗口单线程无法确定性复现，原子语义另在
    /// `production::tests::clear_closing_and_advance_is_atomic` 单元锁定；本用例
    /// 锁定复合完成后的流转：非 macOS 上传成功，macOS 到达平台拒绝。
    #[tokio::test]
    async fn enable_clear_advance_atomic_no_false_rejection() {
        // 本用例直接驱动 DSH 进程级代次/关闭旗标全局量（instance_generation /
        // mark_closing / clear_closing_and_advance），与其它附件用例共享同一全局
        // 面——必须持串行门，否则并行下会读到别的用例留下的旗标而误判 409。
        let _serial = ATTACHMENT_TEST_LOCK.lock().await;
        use crate::services::dsh_control::production;
        const INSTANCE: &str = "inst-clear-adv-e2e";
        let proj = attach_tempdir();
        let state = attach_dsh_state_with_instance(
            proj.path().to_path_buf(),
            Arc::new(|_| Ok(())),
            INSTANCE,
        );
        persist_named_device(&state, "mm", "测试设备");
        // 关闭落地（代次 g0→g0+1、旗标在场），随后 enable 的复合清旗+推进。
        let gen_before = production::instance_generation(INSTANCE);
        let epoch = production::mark_closing(INSTANCE);
        assert!(production::is_closing(INSTANCE), "前提：关闭旗标在场");
        // P2 修法：清旗与推进同锁原子——返回 true = 本次 enable 完成关闭+重开
        // 完整周期的后半程（旗标退场 + 代次恰好再推进 +1）。
        assert!(
            production::clear_closing_and_advance(INSTANCE, epoch),
            "复合清除+推进必须按观察纪元成功"
        );
        assert!(!production::is_closing(INSTANCE), "复合调用后旗标必须退场");
        assert_eq!(
            production::instance_generation(INSTANCE),
            gen_before + 2,
            "复合调用后代次必须恰好推进两次（mark_closing +1、复合 +1）"
        );
        // 复合完成后，新上传通过关闭检查，再按平台拒绝或进入发布流程。
        let r = router(state)
            .oneshot(attach_req(
                &format!("/m/api/v1/session-attachment?session_id=sess_att&instanceId={INSTANCE}&name=after-enable.txt"),
                Some("mam_device=mm"),
                Body::from("重开后的新受理字节"),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "复合完成后的新受理必须照常落盘（无误拒）");
        let uploaded = proj
            .path()
            .join(".tuvis-attachments")
            .join("sess_att")
            .join("after-enable.txt");
        assert_eq!(
            std::fs::read(&uploaded).unwrap(),
            "重开后的新受理字节".as_bytes()
        );
    }

    /// RED b（本轮真红）：受理代次 g0 → 关闭（g1）→ **重开完整周期**（旗标清除、
    /// is_closing=false、开关门放行）→ 排队旧上传到达发布点**仍须拒绝**——
    /// 旧上传不得按新开关状态写盘（409 stale_upload_generation + 机器码同族）。
    /// 旧实现发布点只查 is_closing 布尔 → 重开后旧上传照写（本用例 RED）。
    #[tokio::test(flavor = "multi_thread")]
    async fn stale_upload_refused_after_close_then_reopen_cycle() {
        use crate::services::dsh_control::error::codes;

        let _serial = ATTACHMENT_TEST_LOCK.lock().await;
        const INSTANCE: &str = "inst-stale-b";
        let proj = attach_tempdir();
        let root = std::fs::canonicalize(proj.path()).unwrap();
        let state = attach_dsh_state_with_instance(
            proj.path().to_path_buf(),
            Arc::new(|_| Ok(())),
            INSTANCE,
        );
        persist_named_device(&state, "mm", "测试设备");
        let closing_epoch: Arc<std::sync::Mutex<Option<usize>>> = Default::default();
        struct Cleanup(Arc<std::sync::Mutex<Option<usize>>>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(epoch) = *self.0.lock().unwrap() {
                    crate::services::dsh_control::production::clear_closing_if(INSTANCE, epoch);
                }
                *crate::remote::attachments::TEST_BEFORE_ATTACHMENT_PUBLISH
                    .lock()
                    .unwrap() = None;
            }
        }
        let _cleanup = Cleanup(Arc::clone(&closing_epoch));
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let entered_tx = std::sync::Mutex::new(Some(entered_tx));
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = std::sync::Mutex::new(release_rx);
        *crate::remote::attachments::TEST_BEFORE_ATTACHMENT_PUBLISH
            .lock()
            .unwrap() = Some((
            root,
            Arc::new(move || {
                if let Some(tx) = entered_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                let _ = release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(5));
            }),
        ));
        let state_for_upload = Arc::clone(&state);
        let upload = tokio::spawn(async move {
            router(state_for_upload)
                .oneshot(attach_req(
                    &format!("/m/api/v1/session-attachment?session_id=sess_att&instanceId={INSTANCE}&name=race.txt"),
                    Some("mam_device=mm"), Body::from("跨周期旧上传字节"),
                ))
                .await
                .unwrap()
        });
        let entered = tokio::time::timeout(std::time::Duration::from_secs(3), entered_rx).await;
        assert!(
            matches!(entered, Ok(Ok(()))),
            "写任务必须到达发布屏障（受理在先）"
        );
        // 关闭落地（代次推进），随后重开完成：旗标按本关闭纪元条件清除——
        // 生产 enable 在此同时再推进一次代次（真实路径由 switch_tests 锁定）；
        // 本用例断言的是**生命周期终态**（is_closing=false、门放行）下的拒绝。
        let epoch = crate::services::dsh_control::production::mark_closing(INSTANCE);
        *closing_epoch.lock().unwrap() = Some(epoch);
        assert!(
            crate::services::dsh_control::production::clear_closing_if(INSTANCE, epoch),
            "重开清旗必须按本关闭纪元成功"
        );
        assert!(
            !crate::services::dsh_control::production::is_closing(INSTANCE),
            "重开后旗标必须已退场（新开关状态在场）"
        );
        let _ = release_tx.send(());
        let response = tokio::time::timeout(std::time::Duration::from_secs(5), upload).await;
        let response = response.expect("上传须结束").unwrap();
        let status = response.status();
        let body = body_string(response).await;
        let entries = std::fs::read_dir(proj.path().join(".tuvis-attachments").join("sess_att"))
            .map(|it| it.count())
            .unwrap_or(0);
        assert_eq!(entries, 0, "旧上传不得按新开关状态写盘（零正式文件）");
        assert!(
            status == 409
                && body.contains("stale_upload_generation")
                && body.contains(codes::SWITCH_OFF),
            "代次失配拒绝须 409 stale_upload_generation + 机器码同族: status={status}, body={body}"
        );
    }

    /// RED c（正例锚）：关闭+重开完整周期后，**新受理**的上传捕获新代次 →
    /// 发布点比对相等 → 照常落盘（无误伤）。
    #[tokio::test(flavor = "multi_thread")]
    async fn fresh_upload_after_reopen_cycle_uploads_normally() {
        let _serial = ATTACHMENT_TEST_LOCK.lock().await;
        const INSTANCE: &str = "inst-stale-c";
        let proj = attach_tempdir();
        let state = attach_dsh_state_with_instance(
            proj.path().to_path_buf(),
            Arc::new(|_| Ok(())),
            INSTANCE,
        );
        persist_named_device(&state, "mm", "测试设备");
        // 完整周期先行（生产原语驱动；终态 = 旗标退场，代次已推进）。
        let epoch = crate::services::dsh_control::production::mark_closing(INSTANCE);
        assert!(crate::services::dsh_control::production::clear_closing_if(
            INSTANCE, epoch
        ));
        assert!(!crate::services::dsh_control::production::is_closing(
            INSTANCE
        ));
        // 新受理（无暂停）：发布点比对相等 → 200 落盘。
        let r = router(state)
            .oneshot(attach_req(
                &format!("/m/api/v1/session-attachment?session_id=sess_att&instanceId={INSTANCE}&name=fresh.txt"),
                Some("mam_device=mm"),
                Body::from("新受理字节"),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "重开后的新受理必须照常落盘");
        let uploaded = proj
            .path()
            .join(".tuvis-attachments")
            .join("sess_att")
            .join("fresh.txt");
        assert_eq!(std::fs::read(&uploaded).unwrap(), "新受理字节".as_bytes());
    }

    /// RED d：无 dsh_instance_id 的既有非实例路径零回归——代次门只作用于实例
    /// 作用域（Claude 会话上传照常 200 落盘）。
    #[tokio::test]
    async fn non_instance_upload_unaffected_by_generation_gate() {
        let proj = attach_tempdir();
        let state = attach_state(proj.path().to_path_buf(), false);
        persist_named_device(&state, "mm", "测试设备");
        let r = router(state)
            .oneshot(attach_req(
                "/m/api/v1/session-attachment?session_id=sess_att&name=plain.txt",
                Some("mam_device=mm"),
                Body::from("非实例字节"),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "非实例路径必须零回归");
        let uploaded = proj
            .path()
            .join(".tuvis-attachments")
            .join("sess_att")
            .join("plain.txt");
        assert_eq!(std::fs::read(&uploaded).unwrap(), "非实例字节".as_bytes());
    }

    /// 写任务进入发布点后开关门关闭，仍不得发布文件或遗留临时物。
    #[tokio::test(flavor = "multi_thread")]
    async fn attachment_gate_closes_before_publish_no_file_no_temp() {
        use crate::services::dsh_control::error::{codes, DshError};
        use std::sync::atomic::{AtomicBool, Ordering};

        let _serial = ATTACHMENT_TEST_LOCK.lock().await;
        let proj = attach_tempdir();
        let root = std::fs::canonicalize(proj.path()).unwrap();
        let enabled = Arc::new(AtomicBool::new(true));
        let gate_state = Arc::clone(&enabled);
        let state = attach_dsh_state(
            proj.path().to_path_buf(),
            Arc::new(move |_| {
                if gate_state.load(Ordering::SeqCst) {
                    Ok(())
                } else {
                    Err(DshError::new(codes::SWITCH_OFF, "closing"))
                }
            }),
        );
        persist_named_device(&state, "mm", "测试设备");
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let entered_tx = std::sync::Mutex::new(Some(entered_tx));
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = std::sync::Mutex::new(release_rx);
        *crate::remote::attachments::TEST_BEFORE_ATTACHMENT_PUBLISH
            .lock()
            .unwrap() = Some((
            root,
            Arc::new(move || {
                if let Some(tx) = entered_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                let _ = release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(5));
            }),
        ));
        let upload = tokio::spawn(async move {
            router(state).oneshot(attach_req(
                "/m/api/v1/session-attachment?session_id=sess_att&instanceId=inst-gate&name=race.txt",
                Some("mam_device=mm"), Body::from("附件字节"),
            )).await.unwrap()
        });
        let entered = tokio::time::timeout(std::time::Duration::from_secs(3), entered_rx).await;
        enabled.store(false, Ordering::SeqCst);
        let _ = release_tx.send(());
        let response = tokio::time::timeout(std::time::Duration::from_secs(5), upload).await;
        *crate::remote::attachments::TEST_BEFORE_ATTACHMENT_PUBLISH
            .lock()
            .unwrap() = None;
        assert!(matches!(entered, Ok(Ok(()))), "写任务必须到达发布屏障");
        let response = response.expect("上传须结束").unwrap();
        let status = response.status();
        let body = body_string(response).await;
        let dir = proj.path().join(".tuvis-attachments").join("sess_att");
        let entries = std::fs::read_dir(dir).map(|it| it.count()).unwrap_or(0);
        assert!(
            status == 403 && body.contains(codes::SWITCH_OFF) && entries == 0,
            "关闭后须带机器码拒绝且无文件残留: status={status}, entries={entries}, body={body}"
        );
    }

    /// P1-1（回归 d/附件侧）：开关执行门拒绝 → 附件写盘入口拒绝（403 + reasonCode
    /// `DSH_SWITCH_OFF`），磁盘零写入；门放行后须正常落盘。
    #[tokio::test]
    async fn attachment_refused_when_switch_gate_refuses() {
        let _serial = ATTACHMENT_TEST_LOCK.lock().await;
        let proj = attach_tempdir();
        let state = attach_dsh_state(
            proj.path().to_path_buf(),
            Arc::new(|_: &str| {
                Err(crate::services::dsh_control::error::DshError::new(
                    crate::services::dsh_control::error::codes::SWITCH_OFF,
                    "remote-control switch is off",
                ))
            }),
        );
        persist_named_device(&state, "mm", "测试设备");
        let r = router(state.clone())
            .oneshot(attach_req(
                "/m/api/v1/session-attachment?session_id=sess_att&instanceId=inst-gate&name=a.txt",
                Some("mam_device=mm"),
                Body::from("test"),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "开关关闭：附件写盘必须被拒绝");
        let body = body_string(r).await;
        assert!(
            body.contains("DSH_SWITCH_OFF"),
            "拒绝必须携带开关错误码: {body}"
        );
        assert!(
            !proj.path().join(".tuvis-attachments").exists(),
            "拒绝路径必须零写盘"
        );

        assert!(!proj.join(".git/info/exclude").exists());

        // 门放行后必须正常落盘。
        let proj2 = attach_tempdir();
        let state = attach_dsh_state(proj2.path().to_path_buf(), Arc::new(|_: &str| Ok(())));
        persist_named_device(&state, "mm", "测试设备");
        let r = router(state)
            .oneshot(attach_req(
                "/m/api/v1/session-attachment?session_id=sess_att&instanceId=inst-gate&name=a.txt",
                Some("mam_device=mm"),
                Body::from("test"),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "门放行必须照常落盘");
        let uploaded = proj2
            .path()
            .join(".tuvis-attachments")
            .join("sess_att")
            .join("a.txt");
        assert_eq!(
            std::fs::read(uploaded).unwrap(),
            b"test",
            "名称与字节保持一致"
        );
    }

    #[tokio::test]
    async fn close_disables_new_sends_attachments_console_while_response_held() {
        use crate::services::dsh_control::{
            actions::PeerChannel,
            error::codes,
            model::{AuthorizedPeer, Target},
            production,
            transport::UnaryFailure,
        };
        use std::time::Duration;

        let posts = Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = posts.clone();
        let arrived = Arc::new(tokio::sync::Notify::new());
        let arrival = arrived.clone();
        let host = axum::Router::new()
            .route(
                "/api/remote.mux",
                axum::routing::get(|ws: axum::extract::ws::WebSocketUpgrade| async {
                    ws.on_upgrade(
                        |mut socket| async move { while socket.recv().await.is_some() {} },
                    )
                }),
            )
            .route(
                "/api/{*path}",
                axum::routing::post(move |axum::Json(body): axum::Json<serde_json::Value>| {
                    let captured = captured.clone();
                    let arrival = arrival.clone();
                    async move {
                        captured.lock().unwrap().push(body["rpcId"].clone());
                        arrival.notify_one();
                        std::future::pending::<axum::http::StatusCode>().await
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let authority = listener.local_addr().unwrap().to_string();
        let server = tokio::spawn(async move { axum::serve(listener, host).await.unwrap() });
        let _serial = production::tests::TEST_BOUNDARY_SERIAL.lock().await;
        struct RestoreSelection(Option<String>);
        impl Drop for RestoreSelection {
            fn drop(&mut self) {
                production::set_selected_mirror(self.0.as_deref());
            }
        }
        let _selection = RestoreSelection(production::selected_mirror());
        let instance = "inst-console-closing";
        production::set_selected_mirror(Some(instance));
        let proj = attach_tempdir();
        let state = attach_dsh_state_with_instance(
            proj.path().to_path_buf(),
            Arc::new(|_| Ok(())),
            instance,
        );
        persist_named_device(&state, "mm", "测试设备");
        let target = Target {
            host_id: instance.into(),
            epoch: 5,
            session_id: "sess_att".into(),
        };
        let channel = || {
            PeerChannel::from_static_peer(AuthorizedPeer::with_authority(
                instance,
                b"fixture=cookie".to_vec(),
                &authority,
                5,
            ))
        };
        let first = tokio::spawn({
            let held = channel();
            let target = target.clone();
            async move {
                held.request_classified(
                    "held",
                    "session/prompt",
                    &serde_json::json!({}),
                    Some(&target),
                )
                .await
            }
        });
        tokio::time::timeout(Duration::from_secs(5), arrived.notified())
            .await
            .unwrap();
        let epoch = production::mark_closing(instance);
        let refused_channel = channel();
        let refused = tokio::time::timeout(
            Duration::from_secs(1),
            refused_channel.request_classified(
                "refused",
                "session/prompt",
                &serde_json::json!({}),
                Some(&target),
            ),
        )
        .await;
        let attachment =
            publish_test_upload(state.clone(), instance, "closed.txt", b"refused").await;
        let response = router(state)
            .oneshot(req(
                "GET",
                "/m/api/v1/dsh-console-entry?session_id=sess_att&instanceId=inst-console-closing",
                Some("mam_device=mm"),
                None,
            ))
            .await;
        let still_held = !first.is_finished();
        assert!(production::clear_closing_if(instance, epoch));
        assert!(still_held, "入口必须在首个 HTTP 响应超时前拒绝");
        assert_eq!(refused.unwrap().unwrap_err().code, codes::SWITCH_OFF);
        let attachment_status = attachment.status();
        let attached: serde_json::Value =
            serde_json::from_str(&body_string(attachment).await).unwrap();
        assert_eq!(attachment_status, 409, "{attached}");
        assert_eq!(attached["error"], "instance_closing");
        assert_eq!(attached["reasonCode"], "DSH_SWITCH_OFF");
        assert!(!proj.join(".git/info/exclude").exists());
        assert_attachment_dirs_empty(proj.path());
        let first = tokio::time::timeout(Duration::from_secs(12), first)
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(first, Ok(Err(UnaryFailure::DeliveryUnknown(_)))),
            "首个请求须以投递未知收口: {first:?}"
        );
        assert_eq!(*posts.lock().unwrap(), vec![serde_json::json!("held")]);
        server.abort();
        let response = response.unwrap();
        assert_eq!(response.status(), 409);
        let body: serde_json::Value = serde_json::from_str(&body_string(response).await).unwrap();
        assert_eq!(body["error"], "instance_closing");
        assert_eq!(body["reasonCode"], "DSH_SWITCH_OFF");
    }

    /// P1-1（回归 d/控制台侧）：开关执行门拒绝 → 控制台入口不签发票据（503 +
    /// `DSH_SWITCH_OFF`）；门放行 → 照常签发（无误伤对照）。
    #[tokio::test]
    async fn console_entry_refused_when_switch_gate_refuses() {
        let proj = attach_tempdir();
        let mut state = attach_dsh_state(
            proj.path().to_path_buf(),
            Arc::new(|_: &str| {
                Err(crate::services::dsh_control::error::DshError::new(
                    crate::services::dsh_control::error::codes::SWITCH_OFF,
                    "remote-control switch is off",
                ))
            }),
        );
        persist_named_device(&state, "mm", "测试设备");
        {
            let s = Arc::get_mut(&mut state).unwrap();
            let mut mount = crate::remote::console_mount::ConsoleMount::new();
            // 设备库校验默认拒绝（fail-closed）——本用例聚焦开关门，放行设备面。
            mount.device_valid = Box::new(|_| true);
            s.dsh_console_mount = Some(Arc::new(mount));
            s.dsh_console_upstream_source = Some(Arc::new(|instance_id: &str| {
                Ok(crate::remote::console_upstream::ConsoleUpstream {
                    instance_id: instance_id.to_string(),
                    authority: "127.0.0.1:9".into(),
                    epoch: 3,
                })
            }));
        }
        let r = router(state.clone())
            .oneshot(req(
                "GET",
                "/m/api/v1/dsh-console-entry?session_id=sess_att&instanceId=inst-gate",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 503, "开关关闭：控制台准入必须拒绝");
        let body = body_string(r).await;
        assert!(
            body.contains("DSH_SWITCH_OFF"),
            "拒绝必须携带开关错误码: {body}"
        );

        // 无误伤对照：门放行 → 照常签发一次性票据。
        let proj2 = attach_tempdir();
        let mut state = attach_dsh_state(proj2.path().to_path_buf(), Arc::new(|_: &str| Ok(())));
        persist_named_device(&state, "mm", "测试设备");
        {
            let s = Arc::get_mut(&mut state).unwrap();
            let mut mount = crate::remote::console_mount::ConsoleMount::new();
            mount.device_valid = Box::new(|_| true);
            // register_if_current 要求当代凭据副本在场（签发面契约）。
            mount
                .install_browser_credential(
                    "inst-gate",
                    3,
                    "127.0.0.1:9",
                    "browser=test".into(),
                    crate::services::dsh_control::transport::PeerGate::new(),
                )
                .unwrap();
            s.dsh_console_mount = Some(Arc::new(mount));
            s.dsh_console_upstream_source = Some(Arc::new(|instance_id: &str| {
                Ok(crate::remote::console_upstream::ConsoleUpstream {
                    instance_id: instance_id.to_string(),
                    authority: "127.0.0.1:9".into(),
                    epoch: 3,
                })
            }));
        }
        let r = router(state)
            .oneshot(req(
                "GET",
                "/m/api/v1/dsh-console-entry?session_id=sess_att&instanceId=inst-gate",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "门放行必须照常签发票据");
        let body = body_string(r).await;
        assert!(body.contains("ticket"), "应答必须含一次性票据: {body}");
    }

    // ===== 丁T3 接入①：模式切换的对话框在场守卫（§2.7 裁8/9，问题 5）=====
    //
    // 端点守卫的落点是「投递前屏读」——真实屏读需要 conhost 目标（CI 不可观测），
    // 故经 `RemoteState.dialog_probe` 缝注入假体：在场形态用**真机屏幕原文**解析出的
    // 选项表（`inject::dialog` 夹具同源，来自 2026-09-21 探测档案 screen-t5-*），
    // 不在场/不可判定形态返回 None。四个用例把两路（shift+tab / slash）与三种探针
    // 形态都钉住。

    /// codex 计划批准框的**真机屏幕原文**（`screen-t5-codex-implement-before.txt`
    /// 行 24–29）→ 解析成选项表（在场假体的载荷）。解析失败即断言红——夹具不合法
    /// 时用例必须失败而不是静默放行。
    fn real_dialog_fixture() -> Vec<crate::inject::dialog::DialogOption> {
        let lines: Vec<String> = [
            "  Implement this plan?",
            "",
            "› 1. Yes, implement this plan          Switch to Default and start coding.",
            "  2. Yes, clear context and implement  Fresh thread. Context: 2% used.",
            "  3. No, stay in Plan mode             Continue planning with the model.",
            "",
            "  Press enter to confirm or esc to go back",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        crate::inject::dialog::parse_dialog_options(&lines)
            .expect("夹具必须是真机屏幕原文（能解析出编号选项簇）")
    }

    /// **Key 路（shift+tab）在场即拒**：claude 会话 + 假体报在场 → 409
    /// `blocked_by_dialog` + 中文回执；**零注入**（injector 两个记录表全空）+
    /// **零审计**（账只记真发生过的事）。
    #[tokio::test]
    async fn mode_switch_key_path_blocked_when_dialog_present() {
        let fake = FakeInjector::ok();
        let opts = real_dialog_fixture();
        let state = inject_state_with_dialog(
            fake.clone(),
            std::sync::Arc::new(move |_, _| Some(opts.clone())),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-mode/switch",
                Some("mam_device=mm"),
                // sess_a = claude Waiting（shift+tab 路）
                Some(r#"{"sessionId":"sess_a","target":"plan"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            409,
            "对话框在场 → 控制类注入必须被拒（409 与 no_mechanism 同用 CONFLICT）"
        );
        let body = body_string(r).await;
        assert!(
            body.contains("\"error\":\"blocked_by_dialog\""),
            "拒绝码须可程序分诊：{body}"
        );
        assert!(
            body.contains("终端有待决对话框，请先处理"),
            "中文回执须直给用户可读语义：{body}"
        );
        assert!(
            fake.recorded_keys().is_empty(),
            "拒绝必须零注入（shift+tab 未投递）：{:?}",
            fake.recorded_keys()
        );
        assert!(fake.recorded().is_empty(), "拒绝路径不得有任何文本注入");
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert!(
            audits.is_empty(),
            "拒绝必须零审计（校验失败不落账，与 approve/question 同口径）：{audits:?}"
        );
    }

    /// **Text 路（斜杠命令）同受此门**：codex 会话 + 假体报在场 → 同样 409 且零注入。
    /// 这条是「两路都在投递之前」的锁——若守卫被误挪到 Key 分支内，本用例即变红。
    #[tokio::test]
    async fn mode_switch_slash_path_blocked_when_dialog_present() {
        let fake = FakeInjector::ok();
        let opts = real_dialog_fixture();
        let state = inject_state_with_dialog(
            fake.clone(),
            std::sync::Arc::new(move |_, _| Some(opts.clone())),
        );
        persist_named_device(&state, "mm", "测试设备");
        // sess_q = codex Waiting（approve 族夹具已有；本组用 inject_state 的会话清单，
        // 故此处换用 sess_d：zcode → no_mechanism，不行；改走「会话快照里加 codex」）
        // ——为保持夹具单一来源，本用例直接复用 inject_state 的 sess_a 会话但**改工具**
        // 不可行（夹具是不可变的），故显式建造一个 codex 会话的 state。
        let codex_sess = inj_sess(
            "sess_t3b",
            crate::session::AgentType::Codex,
            71,
            crate::session::SessionStatus::Waiting,
        );
        let state2 = Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: {
                let s = codex_sess.clone();
                Box::new(move || crate::session::SessionsResponse {
                    sessions: vec![s.clone()],
                    total_count: 1,
                    waiting_count: 0,
                })
            },
            fresh_session_source: {
                let s = codex_sess.clone();
                Box::new(move || crate::session::SessionsResponse {
                    sessions: vec![s.clone()],
                    total_count: 1,
                    waiting_count: 0,
                })
            },
            store: crate::remote::pairing::DeviceStore::memory(),
            injector: fake.clone(),
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            // C6：create 缝束缺省 stub（任务簿+发现/pid/工具探测/步距缝），仅
            // session-create 用例就地覆盖
            create_hub: create_hub_stub(),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            dialog_probe: {
                let opts = real_dialog_fixture();
                std::sync::Arc::new(move |_, _| Some(opts.clone()))
            },
            // 本用例只验控制类注入守卫（对话框在场即拒）——问答阶段机的屏读缝
            // 缺省「读不到屏」（该用例不走问答路径）
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| serde_json::Value::Null),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: std::sync::Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            desktop_language: Default::default(),
            // 任务 8：OpenCode 原生交互中枢——测试禁用默认（惰性容器，零 IO；本组用例不触原生路由）
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
        });
        persist_named_device(&state2, "mm", "测试设备");
        let app = router(state2.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-mode/switch",
                Some("mam_device=mm"),
                // codex 的目标档 = 斜杠命令路（/plan）
                Some(r#"{"sessionId":"sess_t3b","target":"plan"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 409, "斜杠命令路同受对话框在场门");
        let body = body_string(r).await;
        assert!(body.contains("\"error\":\"blocked_by_dialog\""), "{body}");
        assert!(
            fake.recorded().is_empty() && fake.recorded_keys().is_empty(),
            "斜杠命令必须零注入（文本与回车都不发）：{:?}/{:?}",
            fake.recorded(),
            fake.recorded_keys()
        );
        let audits = state2
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert!(audits.is_empty(), "零审计：{audits:?}");
    }

    /// **不在场正常投递**（回归锁：守卫不得把正常路径也拒掉）：假体返回 None →
    /// 既有行为原样（claude shift+tab 入 key_calls + 审计 action=mode result=ok）。
    /// 独占会话 `sess_t3c`（守卫 id 立规：INFLIGHT 按裸 id 全局占用，真投递的用例
    /// 必须各占唯一 id，否则并行跑会互相挤成「投递进行中」假红）。
    #[tokio::test]
    async fn mode_switch_proceeds_when_dialog_absent() {
        let fake = FakeInjector::ok();
        let (state, sid) = mode_guard_state(
            fake.clone(),
            "sess_t3c",
            crate::session::AgentType::Claude,
            72,
            std::sync::Arc::new(|_, _| None),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-mode/switch",
                Some("mam_device=mm"),
                Some(&format!(r#"{{"sessionId":"{sid}","target":"plan"}}"#)),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "无对话框 → 照常投递");
        let body = body_string(r).await;
        assert!(body.contains("\"status\":\"key_sent\""), "{body}");
        // 丁T3：如实标注「本次是否真的检测过」——None ≠ 在场，回执不得暗示已检查
        assert!(
            body.contains("\"dialogChecked\":false"),
            "探针不可用时须如实标注未检测：{body}"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(72u32, "shift+tab".to_string())],
            "shift+tab 键照常投递"
        );
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].action, "mode", "正常路径审计不变");
        assert_eq!(audits[0].result, "ok");
    }

    /// **在场检测成功 → 回执标注 dialogChecked:true**（与上一用例的 false 成对锁：
    /// 该字段必须真实反映探针是否给出结论，而不是恒 true/false 的装饰）。独占会话
    /// `sess_t3d`（守卫 id 立规，同上）。
    #[tokio::test]
    async fn mode_switch_reports_dialog_checked_when_probe_answered() {
        let fake = FakeInjector::ok();
        // 假体返回**空表**（构造上不可达——解析器下界 ≥2——但恰好用来表达「探针给出了
        // 答案（Some）且判不在场」这一格：blocks_control_injection(Some(&[])) == false）
        let (state, sid) = mode_guard_state(
            fake.clone(),
            "sess_t3d",
            crate::session::AgentType::Claude,
            73,
            std::sync::Arc::new(|_, _| Some(vec![])),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-mode/switch",
                Some("mam_device=mm"),
                Some(&format!(r#"{{"sessionId":"{sid}","target":"plan"}}"#)),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(body.contains("\"dialogChecked\":true"), "{body}");
        assert_eq!(fake.recorded_keys(), vec![(73u32, "shift+tab".to_string())]);
    }

    // ===== 丁T3 F4-2：审批侧 dialog_probe 缝的两格自动化证据 =====
    //
    // 缺口（评审核实）：`read_dialog_options` 改经缝之后，`kimi_plan_approval_card_
    // never_emits_mapping_keys` 的 `v["dialog"]==true` 分支**只在有真实窗口的机器上
    // 才走得到**（CI 恒走 else）——缝的意义正是让屏读可测，故必须用假体把两格都钉住：
    // ① 缝给真机选项表 → GET 下发 `dialog:<n>` + `dialog=true`（T5 主路径）；
    // ② 缝给 None → 降级二元卡 + `degradedHint`（R1-3 防重警示，安全面）。
    // 两格都是真断言（键位不外泄 / 降级文案原文），不是「不 panic」。

    /// F4-2 格①：缝返回**真机屏幕原文**解析出的选项表（`real_dialog_fixture` =
    /// codex `Implement this plan?` 框，`screen-t5-codex-implement-before.txt` 行 24–29）
    /// → GET `/session-approve-options` 必须走 dialog 分支：`dialog=true` + 选项 id
    /// 全为 `dialog:<n>` + label 是屏上原文。
    #[tokio::test]
    async fn approve_dialog_branch_emits_dialog_options_via_probe() {
        let fake = FakeInjector::ok();
        let opts = real_dialog_fixture();
        let expected: Vec<(u32, String)> =
            opts.iter().map(|o| (o.number, o.label.clone())).collect();
        let state = approve_state_with_dialog(
            fake.clone(),
            Some(APPROVE_HIT_MSG),
            std::sync::Arc::new(move |_, _| Some(opts.clone())),
            None,
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_a",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], true);
        assert_eq!(v["dialog"], true, "缝给选项表 ⇒ dialog 分支必须成立");
        let options = v["options"].as_array().expect("options 应为数组");
        assert_eq!(
            options.len(),
            expected.len(),
            "选项数必须等于屏读解析出的编号项数"
        );
        for (o, (num, label)) in options.iter().zip(expected.iter()) {
            assert_eq!(
                o["id"].as_str().unwrap(),
                format!("dialog:{num}"),
                "dialog 分支的 id 形态（点按注入该数字）：{o}"
            );
            assert_eq!(
                o["label"].as_str().unwrap(),
                label.as_str(),
                "label 必须是屏上原文（T5 目标：把真实选项文本交给用户）：{o}"
            );
        }
        // 降级警示**不得**在 dialog 分支出现（R1-3 的警示条件是「命中审批但没读到
        // 对话框」——读到就不是降级态）
        assert_eq!(
            v["degradedHint"],
            serde_json::Value::Null,
            "读到选项时不叠加降级警示"
        );
    }

    /// 2026-10-04 计划批准卡：缝返回 **claude 计划批准框**选项表（带账本
    /// FEEDBACK_OPTION 锚的 "Tell Claude what to change"）→ GET 载荷必须下发
    /// `planDialog=true` + `feedbackOption="dialog:3"`（前端把该选项渲染为
    /// 「告诉 Claude 要改什么」反馈入口的依据）。
    #[tokio::test]
    async fn approve_dialog_plan_payload_flags_feedback_option() {
        let fake = FakeInjector::ok();
        let opts = vec![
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
        ];
        let state = approve_state_with_dialog(
            fake.clone(),
            Some(APPROVE_HIT_MSG),
            std::sync::Arc::new(move |_, _| Some(opts.clone())),
            None,
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_a",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["dialog"], true);
        assert_eq!(v["planDialog"], true, "带反馈锚的对话框 = 计划批准框");
        assert_eq!(
            v["feedbackOption"], "dialog:3",
            "反馈选项 id = 账本锚命中的屏上编号"
        );
    }

    /// 反向锁：缝给**非计划框**的普通对话框选项（无 FEEDBACK_OPTION 锚）→
    /// `planDialog=false` + `feedbackOption=null`（普通审批卡的渲染不受影响）。
    #[tokio::test]
    async fn approve_dialog_non_plan_payload_has_no_feedback_flags() {
        let fake = FakeInjector::ok();
        let opts = vec![
            crate::inject::dialog::DialogOption {
                number: 1,
                label: "允许".into(),
                highlighted: false,
            },
            crate::inject::dialog::DialogOption {
                number: 2,
                label: "拒绝".into(),
                highlighted: false,
            },
        ];
        let state = approve_state_with_dialog(
            fake.clone(),
            Some(APPROVE_HIT_MSG),
            std::sync::Arc::new(move |_, _| Some(opts.clone())),
            None,
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_a",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["dialog"], true);
        assert_eq!(v["planDialog"], false);
        assert_eq!(v["feedbackOption"], serde_json::Value::Null);
    }

    /// 2026-10-04 审批卡不出修复：**claude 计划预期态 → 屏读出 1/2/3**。
    /// 实况取证（用户会话 bb92857b）：钩子标记 0 行、last_message 中文 prose
    /// （detect 恒 miss）、原生对话框标题不落 JSONL——三信号全灭致卡自隐。
    /// 修法后：尾部计划挂起（message_source 桩给 kind="plan" 尾页）即视为等审批
    /// → 屏读命中计划批准框 → available=true + dialog 选项 + planDialog/feedbackOption。
    #[tokio::test]
    async fn approve_card_appears_via_claude_plan_pending_with_dialog() {
        let fake = FakeInjector::ok();
        let opts = vec![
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
        ];
        // last_message = 中文计划 prose（detect 不命中——实况形态）；标记表空
        let state = approve_state_with_dialog(
            fake.clone(),
            Some("我已经读完了《末班车》的全部版本。下面问你两道多选题，来确定优化方向："),
            std::sync::Arc::new(move |_, _| Some(opts.clone())),
            Some(vec![
                crate::remote::content::SessionMessage {
                    seq: 0,
                    role: "assistant".into(),
                    kind: "user".into(),
                    content: "继续优化计划".into(),
                    ts: Some(1000),
                    tool_name: None,
                    tool_args: None,
                    collapsed: false,
                    media: Vec::new(),
                    blocks: Vec::new(),
                },
                crate::remote::content::SessionMessage {
                    seq: 1,
                    role: "assistant".into(),
                    kind: "plan".into(),
                    content: "# 计划：创建 a.txt".into(),
                    ts: Some(2000),
                    tool_name: Some("ExitPlanMode".into()),
                    tool_args: None,
                    collapsed: false,
                    media: Vec::new(),
                    blocks: Vec::new(),
                },
            ]),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_a",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["available"], true,
            "计划预期态 = 等审批（修复前 false，卡自隐）"
        );
        assert_eq!(v["dialog"], true, "屏读命中计划批准框");
        assert_eq!(v["planDialog"], true);
        assert_eq!(v["feedbackOption"], "dialog:3");
        assert!(v["plan"].is_object(), "计划正文随卡聚合");
        let options = v["options"].as_array().unwrap();
        assert_eq!(options.len(), 3, "1/2/3 三个选项（用户诉求的选项卡）");
    }

    /// 反向档：计划预期态在场但**对话框没读到**（未绘制/非 Windows）→ 不给二元键
    /// （「允许='1'」对计划框是无效键，R1 实证），落「计划待确认」形态
    /// （available=true + planPending=true + 空 options + 计划正文）。
    #[tokio::test]
    async fn approve_card_claude_plan_pending_without_dialog_shows_pending_bar() {
        let fake = FakeInjector::ok();
        let state = approve_state_with_dialog(
            fake.clone(),
            Some("我已经读完了《末班车》的全部版本。"),
            std::sync::Arc::new(|_, _| None),
            Some(vec![crate::remote::content::SessionMessage {
                seq: 0,
                role: "assistant".into(),
                kind: "plan".into(),
                content: "# 计划：创建 a.txt".into(),
                ts: Some(2000),
                tool_name: Some("ExitPlanMode".into()),
                tool_args: None,
                collapsed: false,
                media: Vec::new(),
                blocks: Vec::new(),
            }]),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_a",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], true);
        assert_eq!(v["planPending"], true);
        assert_eq!(v["dialog"], false);
        assert_eq!(
            v["degradedHint"],
            serde_json::Value::Null,
            "计划待确认形态不叠加二元错位警示"
        );
        let options = v["options"].as_array().unwrap();
        assert!(options.is_empty(), "零按钮——不给可能错位的二元键");
        assert!(v["plan"].is_object());
    }

    /// F4-2 格②：缝返回 `None`（CI/非 Windows/对话框未绘制）→ 降级二元卡 +
    /// `degradedHint`（R1-3 防重警示：二元键可能错位命中非预期选项）。
    /// 与格①成对：同一夹具、同一会话，只换探针结论。
    #[tokio::test]
    async fn approve_dialog_branch_degrades_with_hint_via_probe() {
        let fake = FakeInjector::ok();
        let state = approve_state_with_dialog(
            fake.clone(),
            Some(APPROVE_HIT_MSG),
            std::sync::Arc::new(|_, _| None),
            None,
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_a",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["available"], true, "命中审批（映射存在且 detect 命中）");
        assert_eq!(v["dialog"], false, "缝给 None ⇒ 降级二元卡");
        let options = v["options"].as_array().unwrap();
        assert_eq!(options.len(), 2, "降级 = 映射表二元项（允许/拒绝）");
        assert!(
            options
                .iter()
                .all(|o| !o["id"].as_str().unwrap().starts_with("dialog:")),
            "降级路径不得夹带 dialog:<n>"
        );
        assert_eq!(
            v["degradedHint"],
            "未读到终端对话框选项——终端可能正显示多选项，二元键可能错位，建议到终端确认",
            "R1-3 防重警示必须下发（前端二元卡脚注）"
        );
    }

    /// 单会话 + 可注入对话框探针的 state（丁T3 模式守卫用例专用建造器：会话 id/工具/
    /// pid 与探针全部参数化——守卫 id 立规要求真投递用例各占唯一会话 id）。
    fn mode_guard_state(
        injector: std::sync::Arc<dyn crate::inject::engine::Injector>,
        sid: &str,
        tool: crate::session::AgentType,
        pid: u32,
        dialog_probe: std::sync::Arc<crate::remote::server::DialogProbeFn>,
    ) -> (Arc<RemoteState>, String) {
        let session = inj_sess(sid, tool, pid, crate::session::SessionStatus::Waiting);
        let sid_out = session.id.clone();
        let state = Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new({
                let session = session.clone();
                move || crate::session::SessionsResponse {
                    sessions: vec![session.clone()],
                    total_count: 1,
                    waiting_count: 0,
                }
            }),
            fresh_session_source: Box::new(move || crate::session::SessionsResponse {
                sessions: vec![session.clone()],
                total_count: 1,
                waiting_count: 0,
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector,
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            // C6：create 缝束缺省 stub（任务簿+发现/pid/工具探测/步距缝），仅
            // session-create 用例就地覆盖
            create_hub: create_hub_stub(),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            dialog_probe,
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| serde_json::Value::Null),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: std::sync::Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            desktop_language: Default::default(),
            // 任务 8：OpenCode 原生交互中枢——测试禁用默认（惰性容器，零 IO；本组用例不触原生路由）
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
        });
        (state, sid_out)
    }

    /// 丁T4 建造器：单会话 + **指定会话状态**（codex 运行中门用）+ 缺省探针。
    /// 与 [`mode_guard_state`] 同构，多一个 status 参数（其余缝同口径）。
    fn mode_state_with_status(
        sid: &str,
        tool: crate::session::AgentType,
        pid: u32,
        status: crate::session::SessionStatus,
    ) -> (Arc<RemoteState>, String) {
        let session = inj_sess(sid, tool, pid, status);
        let sid_out = session.id.clone();
        let state = Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new({
                let session = session.clone();
                move || crate::session::SessionsResponse {
                    sessions: vec![session.clone()],
                    total_count: 1,
                    waiting_count: 0,
                }
            }),
            fresh_session_source: Box::new(move || crate::session::SessionsResponse {
                sessions: vec![session.clone()],
                total_count: 1,
                waiting_count: 0,
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector: FakeInjector::ok(),
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            // C6：create 缝束缺省 stub（任务簿+发现/pid/工具探测/步距缝），仅
            // session-create 用例就地覆盖
            create_hub: create_hub_stub(),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| serde_json::Value::Null),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: std::sync::Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            desktop_language: Default::default(),
            // 任务 8：OpenCode 原生交互中枢——测试禁用默认（惰性容器，零 IO；本组用例不触原生路由）
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
        });
        (state, sid_out)
    }

    /// 丁T4 建造器：单会话（指定状态）+ **指定注入器**（两段式投递用例用）。
    fn mode_state_with_injector(
        injector: std::sync::Arc<dyn crate::inject::engine::Injector>,
        sid: &str,
        tool: crate::session::AgentType,
        pid: u32,
        status: crate::session::SessionStatus,
        dialog_probe: std::sync::Arc<crate::remote::server::DialogProbeFn>,
    ) -> (Arc<RemoteState>, String) {
        mode_state_with_screen(
            injector,
            sid,
            tool,
            pid,
            status,
            dialog_probe,
            // 缺省无屏读（CI/非 Windows 与既有用例的既有行为；D20 的屏读轮询窗需要
            // 它的用例走 mode_state_with_screen 显式注入脚本化屏序列）
            std::sync::Arc::new(|_, _| None),
        )
    }

    /// D20 建造器：在 [`mode_state_with_injector`] 之上多一个**屏读能力缝**
    /// （`RemoteState.screen_probe`）——回读轮询的脚本化屏序列从这里进。
    ///
    /// 为什么必须缝上：D20 之后**模式回读是一个轮询循环**（读几拍、命中即停、窗尽取
    /// 最后一次判定），它是本批的新判据；不缝屏读，这条控制流就只有真机能覆盖
    /// （本批已两次栽在这上面）。
    #[allow(clippy::too_many_arguments)] // 7 个（建造器的每个缝都要显式传；不再加）
    fn mode_state_with_screen(
        injector: std::sync::Arc<dyn crate::inject::engine::Injector>,
        sid: &str,
        tool: crate::session::AgentType,
        pid: u32,
        status: crate::session::SessionStatus,
        dialog_probe: std::sync::Arc<crate::remote::server::DialogProbeFn>,
        screen_probe: std::sync::Arc<crate::remote::server::ScreenProbeFn>,
    ) -> (Arc<RemoteState>, String) {
        let session = inj_sess(sid, tool, pid, status);
        let sid_out = session.id.clone();
        let state = Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new({
                let session = session.clone();
                move || crate::session::SessionsResponse {
                    sessions: vec![session.clone()],
                    total_count: 1,
                    waiting_count: 0,
                }
            }),
            fresh_session_source: Box::new(move || crate::session::SessionsResponse {
                sessions: vec![session.clone()],
                total_count: 1,
                waiting_count: 0,
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector,
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            // C6：create 缝束缺省 stub（任务簿+发现/pid/工具探测/步距缝），仅
            // session-create 用例就地覆盖
            create_hub: create_hub_stub(),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            dialog_probe,
            screen_probe,
            host_source: Box::new(|| serde_json::Value::Null),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: std::sync::Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            desktop_language: Default::default(),
            // 任务 8：OpenCode 原生交互中枢——测试禁用默认（惰性容器，零 IO；本组用例不触原生路由）
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
        });
        (state, sid_out)
    }

    /// D20：脚本化屏读缝（第 i 次读返回 `screens[i]`；用尽后**重复最后一屏**——
    /// 与 `inject::mode::tests::run_readback_script` 同语义：模拟「屏不再变」）。
    /// `None` 元素 = 那一拍读不到屏（读屏失败/平台无屏读）。
    fn scripted_screen_probe(
        screens: Vec<Option<Vec<String>>>,
    ) -> std::sync::Arc<crate::remote::server::ScreenProbeFn> {
        let pos = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        std::sync::Arc::new(move |_sid: &str, _pid: u32| {
            let i = pos.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let idx = i.min(screens.len().saturating_sub(1));
            screens.get(idx).and_then(|s| s.clone())
        })
    }

    fn screen_lines(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    // ===== 丁T4：模式栏二维结构 / 回读全开 / 组切换 / 运行中门 =====
    //
    // 本组用例的共同前提：**CI/非 Windows 下屏读恒 None** → GET 的 `current` 为 null。
    // 这对本组无碍：T4 的新面是**结构表与组路由**（纯表 + 请求面），屏读词表本身由
    // `inject::mode` 的单测覆盖（夹具 = T6 探测档案的真机屏幕原文逐字快照）。

    /// GET /session-mode 下发**结构表与两组**（裁5 的接口面）：codex 两组；模式组
    /// readback=true；权限组 2026-10-09 起回读源 = 最新事件行（readback=true），
    /// 屏读缝恒 None → 回落记忆、无记忆仍 current=null。裁7 的退役档也在载荷里
    /// （`legacy`）——**前端不渲染为按钮**，由 `tests/mobile/ModeBar.test.tsx` 锁住。
    #[tokio::test]
    async fn session_mode_reports_two_axis_structure_for_codex() {
        let (state, sid) = mode_state_with_status(
            "sess_t4_get_codex",
            crate::session::AgentType::Codex,
            81,
            crate::session::SessionStatus::Waiting,
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state);
        let r = app
            .oneshot(req(
                "GET",
                &format!("/m/api/v1/session-mode?session_id={sid}"),
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["tool"], "codex");
        assert_eq!(v["structure"], "twoAxis");
        let groups = v["groups"].as_array().expect("groups 必须是数组");
        assert_eq!(groups.len(), 2, "二维家出两组（裁5）");
        assert_eq!(groups[0]["id"], "mode");
        assert_eq!(groups[1]["id"], "permission");
        // 权限组：2026-10-09 起回读源 = 最新事件行（readback=true）——本测试屏读缝
        // 恒 None（事件行不在屏/滚出）→ current=null 并回落记忆通道（无记忆仍 null，
        // 「屏读→记忆→未知」三级如实，spec §3.3）
        assert_eq!(groups[1]["readback"], true);
        assert!(groups[1]["current"].is_null());
        assert_eq!(groups[0]["readback"], true);
        // 档位：模式组 [操作(可选), 计划(可选)] = shift+tab toggle；权限组 [只读, 默认, 完全信任]
        assert_eq!(groups[0]["layout"], "toggle", "codex 模式组=单钮 toggle");
        assert_eq!(
            groups[1]["layout"], "picker",
            "codex 权限组=单选面板（2026-09-23 用户方案：读回终端菜单选项供用户点选）"
        );
        let mode_tiers = groups[0]["tiers"].as_array().unwrap();
        assert_eq!(mode_tiers[0]["mode"], "default");
        assert_eq!(mode_tiers[0]["label"], "操作");
        assert_eq!(mode_tiers[0]["selectable"], true);
        assert!(
            mode_tiers[0]["reason"].is_null(),
            "可选档不带 reason（如实回执的反面是不乱贴标签）"
        );
        assert_eq!(mode_tiers[1]["mode"], "plan");
        assert_eq!(mode_tiers[1]["selectable"], true);
        let perm_tiers = groups[1]["tiers"].as_array().unwrap();
        assert_eq!(
            perm_tiers.len(),
            4,
            "2026-09-23 起四档（含自动审批=Approve for me）"
        );
        assert_eq!(
            perm_tiers
                .iter()
                .map(|t| t["label"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["只读", "默认", "自动审批", "完全信任"]
        );
        // 裁7：退役档在 legacy 里如实登记，**不在 tiers 里**
        let legacy = groups[1]["legacy"]
            .as_array()
            .expect("codex 权限组带 legacy");
        assert_eq!(legacy.len(), 2);
        assert_eq!(legacy[0]["label"], "untrusted");
        assert_eq!(legacy[1]["label"], "on-failure");
        assert!(
            !perm_tiers
                .iter()
                .any(|t| matches!(t["mode"].as_str(), Some("untrusted") | Some("on-failure"))),
            "退役档不得作为可选档出现在 tiers 里（裁7）"
        );
        // 旧前端兼容视图仍在（顶层 current/switchKind）
        assert_eq!(v["switchKind"], "slashCommand");
        assert!(v["current"].is_null());
    }

    /// GET：权限组 current 来自「**上次切换**」记忆（2026-09-23 codex 模式切换改造
    /// 的显示面）——verified 切换写入 `PERMISSION_TIER_MEMORY` 后，GET 把它回放为
    /// 权限组的 current/currentLabel；无记录的会话权限组仍恒 null（模式未知，如实）。
    #[tokio::test]
    async fn session_mode_reports_permission_tier_from_memory() {
        let (state, sid) = mode_state_with_status(
            "sess_mc_get_mem",
            crate::session::AgentType::Codex,
            92,
            crate::session::SessionStatus::Waiting,
        );
        persist_named_device(&state, "mm", "测试设备");
        // 无记录：权限组恒 null（不假装知道）
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "GET",
                &format!("/m/api/v1/session-mode?session_id={sid}"),
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert!(v["groups"][1]["current"].is_null(), "无记忆 → 模式未知");
        // 终审 P1-2：来源随载荷下发——都无 = "null"（前端不标注「上次切换」）
        assert_eq!(v["groups"][1]["currentSource"], "null", "{v}");

        // 记忆后：GET 回放为 current/currentLabel（模拟一次 verified=true 的切换）
        crate::remote::api::remember_permission_tier(&state.store, &sid, "readOnly");
        let app = router(state);
        let r = app
            .oneshot(req(
                "GET",
                &format!("/m/api/v1/session-mode?session_id={sid}"),
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["groups"][1]["current"], "readOnly");
        assert_eq!(v["groups"][1]["currentLabel"], "只读");
        // 终审 P1-2：屏读缝 None（无屏）→ 记忆回落 → 来源 = "memory"
        // （前端「上次切换」标注的唯一判据）
        assert_eq!(v["groups"][1]["currentSource"], "memory", "{v}");
    }

    /// GET（终审 P1-2）：权限组屏读命中时 current 来源 = **"screen"**——
    /// codex 权限轴唯一屏读源 = 最新回执行（`parse_axis_from_screen`）；回执行在屏
    /// 时即使有记忆也以屏为准（屏读 → 记忆 → null 三级回落，spec §3.3），来源如实
    /// 随载荷下发。
    #[tokio::test]
    async fn session_mode_permission_current_source_screen_when_receipt_on_screen() {
        let fake = FakeInjector::ok();
        let probe = scripted_screen_probe(vec![Some(screen_lines(&[
            "  普通输出",
            "• Permission selection requested: Read Only",
            "› Ask Codex to do anything",
        ]))]);
        let (state, sid) = mode_state_with_screen(
            fake,
            "sess_fr1_perm_src",
            crate::session::AgentType::Codex,
            94,
            crate::session::SessionStatus::Waiting,
            std::sync::Arc::new(|_, _| None),
            probe,
        );
        persist_named_device(&state, "mm", "测试设备");
        // 记忆里是旧档（readOnly 之外再种一个 bypass）——屏读命中时**以屏为准**
        crate::remote::api::remember_permission_tier(&state.store, &sid, "bypass");
        let r = router(state)
            .oneshot(req(
                "GET",
                &format!("/m/api/v1/session-mode?session_id={sid}"),
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["groups"][1]["current"], "readOnly",
            "屏读命中（最新回执行）优先于记忆：{v}"
        );
        assert_eq!(v["groups"][1]["currentSource"], "screen", "{v}");
    }

    /// 终审 P0-1 回归锁：switch 端点的**权限档记忆写入**。
    ///
    /// 回归史：T4 重构把回执段拆成两臂后，Pending 臂（kimi 两段式 / codex 数字直达
    /// 等非闭环路）提前 return，丢掉了旧公共尾的 `remember_permission_tier` 写入
    /// （kimi 权限切换 verified 后 GET 无「上次切换」可回放）；唯一残存写入点在
    /// codex toggle 臂内、被 `group == Permission` 守卫恒 false（死码，toggle 臂只在
    /// group==Mode 时进入）。
    ///
    /// 为什么不是纯端点测试：菜单路投递要真 conhost 屏读（`menu_stages` 内的
    /// `read_screen_lines` 不走 screen_probe 缝），端点级单测驱动不到
    /// 「verified=true」——正向写入判定抽
    /// [`remember_permission_tier_if_verified`] 单点锁判定表，「写入 → GET 回放」
    /// 链走端点（不是直接种 PERMISSION_TIER_MEMORY——既有 GET 回落测试直接种数据，
    /// 掩盖了本回归）；端点级另锁「失败不写」（见下一个测试）。
    #[tokio::test]
    async fn session_mode_verified_permission_writes_memory_and_get_replays() {
        let (state, sid) = mode_state_with_status(
            "sess_fr1_perm_mem",
            crate::session::AgentType::Codex,
            93,
            crate::session::SessionStatus::Waiting,
        );
        persist_named_device(&state, "mm", "测试设备");
        // 判定表：verified=false × 权限组 → 不写（不假成功）
        crate::remote::api::remember_permission_tier_if_verified(
            false,
            crate::inject::mode::ModeGroupId::Permission,
            &state.store,
            &sid,
            crate::inject::mode::MamMode::Bypass,
        );
        assert!(
            crate::remote::api::recall_permission_tier(&state.store, &sid).is_none(),
            "verified=false 不得写权限档记忆"
        );
        // 判定表：verified=true × 模式组 → 不写（Mode 组不是 Permission 组，spec §3.1）
        crate::remote::api::remember_permission_tier_if_verified(
            true,
            crate::inject::mode::ModeGroupId::Mode,
            &state.store,
            &sid,
            crate::inject::mode::MamMode::Plan,
        );
        assert!(
            crate::remote::api::recall_permission_tier(&state.store, &sid).is_none(),
            "Mode 组零写入"
        );
        // 判定表：verified=true × 权限组 → 写；GET 端点回放「上次切换」（写入→回放链）
        crate::remote::api::remember_permission_tier_if_verified(
            true,
            crate::inject::mode::ModeGroupId::Permission,
            &state.store,
            &sid,
            crate::inject::mode::MamMode::Bypass,
        );
        let app = router(state);
        let r = app
            .oneshot(req(
                "GET",
                &format!("/m/api/v1/session-mode?session_id={sid}"),
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["groups"][1]["current"], "bypass", "GET 回放记忆档：{v}");
        assert_eq!(v["groups"][1]["currentLabel"], "完全信任", "{v}");
    }

    /// 终审 P0-1 配套：switch 端点**失败路零记忆写入**（不假成功的负向面）——
    /// kimi 权限组 Bypass 两段式在假体（无真 conhost）必然失败（同
    /// `..._kimi_permission_bypass_is_menu_two_stage_not_blind_confirm` 的形态），
    /// 回执 failed 后「上次切换」必须仍为空。还原动作（变异）：把写入从
    /// verified 判定里摘出来（失败也写）→ 本测试先红。
    #[tokio::test]
    async fn session_mode_switch_failed_permission_does_not_write_memory() {
        let fake = FakeInjector::ok();
        let (state, sid) = mode_state_with_injector(
            fake.clone(),
            "sess_fr1_perm_fail",
            crate::session::AgentType::Kimi,
            98,
            crate::session::SessionStatus::Idle,
            std::sync::Arc::new(|_, _| None),
        );
        persist_named_device(&state, "mm", "测试设备");
        let r = router(state.clone())
            .oneshot(req(
                "POST",
                "/m/api/v1/session-mode/switch",
                Some("mam_device=mm"),
                Some(&format!(
                    r#"{{"sessionId":"{sid}","target":"bypass","group":"permission"}}"#
                )),
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["status"], "failed", "假体下菜单路必然如实失败：{v}");
        assert!(
            crate::remote::api::recall_permission_tier(&state.store, &sid).is_none(),
            "failed 切换不得写权限档记忆：{v}"
        );
    }

    /// 终审 P0-1：picker Done 的权限档记忆**回填**判定（抽
    /// [`remember_permission_tier_from_screen`] 单点——pick 端点同样要真 conhost
    /// 读缝，端点级驱动不了 Done）。反查 = 屏面自底向上**最新可解析**回执行
    /// （0.160.0 词形）；0.154 旧锚行不进解析 → 不写（不猜档）。
    #[test]
    fn picker_done_backfill_takes_newest_parseable_event_line() {
        let store = crate::remote::pairing::DeviceStore::memory();
        // 底部 6 行窗：旧行（Read Only）在上、最新行（Full Access）在下 → 取最新
        let screen = screen_lines(&[
            "  普通输出",
            "• Permission selection requested: Read Only",
            "• Permission selection requested: Full Access",
        ]);
        crate::remote::api::remember_permission_tier_from_screen(
            &store,
            "sess_fr1_pick_done",
            &screen,
        );
        assert_eq!(
            crate::remote::api::recall_permission_tier(&store, "sess_fr1_pick_done"),
            Some(crate::inject::mode::MamMode::Bypass),
            "自底向上取最新回执行（不是首条）"
        );
        // 无回执行 / 认不出的档 → 不写（既有记忆不被冲掉）
        crate::remote::api::remember_permission_tier_from_screen(
            &store,
            "sess_fr1_pick_done",
            &screen_lines(&["  普通输出", "Update Model Permissions"]),
        );
        assert_eq!(
            crate::remote::api::recall_permission_tier(&store, "sess_fr1_pick_done"),
            Some(crate::inject::mode::MamMode::Bypass),
            "屏面无可解析回执行 → 保持既有记忆"
        );
        // 0.154 旧锚行（`permissions updated to`）不进事件行解析 → 不写（不猜档）
        crate::remote::api::remember_permission_tier_from_screen(
            &store,
            "sess_fr1_pick_done_old",
            &screen_lines(&["• Permissions updated to Full Access"]),
        );
        assert!(
            crate::remote::api::recall_permission_tier(&store, "sess_fr1_pick_done_old").is_none(),
            "0.154 旧锚行不在反查判据内 → 如实无记忆"
        );
    }

    /// GET：kimi 两组 + **权限组的屏显标签是工具自己的词**（§2.6 kimi 列）
    #[tokio::test]
    async fn session_mode_reports_kimi_permission_labels() {
        let (state, sid) = mode_state_with_status(
            "sess_t4_get_kimi",
            crate::session::AgentType::Kimi,
            82,
            crate::session::SessionStatus::Idle,
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state);
        let r = app
            .oneshot(req(
                "GET",
                &format!("/m/api/v1/session-mode?session_id={sid}"),
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["structure"], "twoAxis");
        let perm = &v["groups"][1];
        assert_eq!(perm["id"], "permission");
        assert_eq!(perm["label"], "权限");
        assert_eq!(
            perm["tiers"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["label"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["总是询问", "按需询问", "永不询问"],
            "kimi 权限组屏显标签 = 该工具自己的词（不是 兔维斯 通用名）"
        );
        // 三档全部可选（「总是询问」走两段式；另两档有直达变体）
        assert!(perm["tiers"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["selectable"] == true));
        assert!(perm["legacy"].as_array().unwrap().is_empty());
    }

    /// GET：单轴家（opencode）只有一组，且档位标签已按裁6 术语对齐
    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn session_mode_reports_single_axis_for_opencode() {
        let (state, sid) = mode_state_with_status(
            "sess_t4_get_oc",
            crate::session::AgentType::OpenCode,
            83,
            crate::session::SessionStatus::Idle,
        );
        persist_named_device(&state, "mm", "测试设备");
        // 本用例验证旧屏读/注入契约，明确选择兼容策略。
        crate::services::opencode_native::policy::write_policy(
            &state.store,
            crate::services::opencode_native::policy::OpenCodeInteractionPolicy::LegacyCompatible,
        )
        .unwrap();
        let app = router(state);
        let r = app
            .oneshot(req(
                "GET",
                &format!("/m/api/v1/session-mode?session_id={sid}"),
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["structure"], "singleAxis");
        assert_eq!(v["groups"].as_array().unwrap().len(), 1);
        assert_eq!(v["groups"][0]["step"], true, "shift+tab 一步一档");
        assert_eq!(
            v["groups"][0]["tiers"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["label"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["默认", "计划"],
            "裁6：Build 改显「默认」"
        );
    }

    /// GET：未实测工具 → structure="none" + 空 groups（前端不渲染）
    #[tokio::test]
    async fn session_mode_reports_none_for_untested_tool() {
        let (state, sid) = mode_state_with_status(
            "sess_t4_get_wb",
            crate::session::AgentType::WorkBuddy,
            84,
            crate::session::SessionStatus::Idle,
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state);
        let r = app
            .oneshot(req(
                "GET",
                &format!("/m/api/v1/session-mode?session_id={sid}"),
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["structure"], "none");
        assert!(v["groups"].as_array().unwrap().is_empty());
        assert_eq!(v["switchKind"], "unsupported");
    }

    /// POST：**codex 模式组 shift+tab toggle**（2026-09-23 用户实测裁决；2026-10-10
    /// 用户指令改版——**零投递闸移除**）——显式 `group:"mode"` + `target:"plan"|"default"`
    /// → 无论 target 是什么**都只投递一次 `shift+tab` 键**（无斜杠命令、无额外回车；
    /// target 不再作前读闸，仅在前读不可判时作核验预期兜底）；核验预期 = **终端前读
    /// 真值的翻转**（本测前读 = Default → 预期 Plan），落点由**基线差分核验**
    /// （T4-F3：前读 → 发键 → 内容集差分轮询，`MODE_SWITCH_VERIFY_POLL_TOTAL_MS` 窗）
    /// 在投递闭包内闭环——屏序列用假缝脚本化（前读=Default 夹具、核验拍出现**新**
    /// Plan 事件行 → 命中）。两个 target 各打一轮 = 「卡面 target 过期也必然动作」
    /// 的新语义锁（实机日志 11:13-15 六次零投递正是旧「前读==target 零投递」闸的
    /// 根因——本测改写后该分支不复存在）。CI 无屏读 → 前读**零投递**如实拒
    /// （spec §3.1「读不到屏 → 如实拒」分支，由
    /// `..._no_screen_refuses_zero_delivery` 单独锁）。
    #[tokio::test]
    async fn session_mode_switch_codex_mode_group_sends_shift_tab() {
        // 屏脚本（槽序 = 读序）：① lookup 的 before 快照（既有纪律）→ ② toggle
        // 内核的 read_pre → ③ 核验拍。pre 屏 = Default 态（底 3 行 = 模型行+快捷键
        // 行+composer，` · ` 缺席推断 Default；事件行在 composer 区之上——真实
        // 终端形态，不进状态栏窗）；after 屏 = 状态栏翻到 Plan（模型行尾 Plan mode
        // 短语）+ **新** Plan 事件行（内容集差分双证据）。
        let pre = screen_lines(&[
            "  普通输出",
            "• Model changed to deepseek-v4.1-flash high for Default mode.",
            "  deepseek-v4.1-flash high · ~\\proj",
            "  ← for agents · ? for shortcuts",
            "› Ask Codex to do anything",
        ]);
        let after = screen_lines(&[
            "  普通输出",
            "• Model changed to glm-5.3-flash max for Plan mode.",
            "• Model changed to deepseek-v4.1-flash high for Default mode.",
            "  deepseek-v4.1-flash high · ~\\proj                    Plan mode",
            "  ← for agents · ? for shortcuts",
            "› Ask Codex to do anything",
        ]);
        // 两个 target 都必然发键（新语义）：target=plan（卡面与终端一致）与
        // target=default（卡面过期——旧实现这里会零投递，现在照发 shift+tab，
        // 预期 = 前读翻转 Plan，不受 target 影响）。
        for target in ["plan", "default"] {
            let fake = FakeInjector::ok();
            let probe = scripted_screen_probe(vec![
                Some(pre.clone()),
                Some(pre.clone()),
                Some(after.clone()),
            ]);
            let (state, sid) = mode_state_with_screen(
                fake.clone(),
                "sess_mc_mode_toggle",
                crate::session::AgentType::Codex,
                91,
                crate::session::SessionStatus::Waiting,
                std::sync::Arc::new(|_, _| None),
                probe,
            );
            persist_named_device(&state, "mm", "测试设备");
            let app = router(state.clone());
            let r = app
                .oneshot(req(
                    "POST",
                    "/m/api/v1/session-mode/switch",
                    Some("mam_device=mm"),
                    Some(&format!(
                        r#"{{"sessionId":"{sid}","target":"{target}","group":"mode"}}"#
                    )),
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 200);
            let body = body_string(r).await;
            let v: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert!(
                fake.recorded().is_empty(),
                "模式组 shift+tab 不投递任何文本：{body}"
            );
            assert_eq!(
                fake.recorded_keys(),
                vec![(91u32, "shift+tab".to_string())],
                "target={target} 也无条件发一次 shift+tab（零投递闸已移除）：{body}"
            );
            assert_eq!(
                v["verified"], true,
                "预期=前读翻转（Plan）且新事件行命中 → verified：{body}"
            );
            assert_eq!(
                v["observed"], "plan",
                "observed = 末拍屏读档（m-6 新字段）：{body}"
            );
            // 审计照记（action=mode；新语义无 zero-key 标注态）
            let audits = state
                .store
                .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
            assert_eq!(audits[0].action, "mode", "{body}");
            assert!(
                audits[0].summary.contains("切换模式至"),
                "审计摘要 = 切换动作本身：{:?}",
                audits[0].summary
            );
        }
    }

    /// POST：codex 模式组 **CI 无屏读 → 前读闸零投递如实拒**（spec §3.1 第一分支）：
    /// 无屏读探针 → Err「读不到屏」→ status=failed、零键零文本、审计如实记录失败。
    /// 还原动作（变异）：把前读闸删掉（读不到屏也盲发 shift+tab）→ 本测试先红。
    #[tokio::test]
    async fn session_mode_switch_codex_mode_group_no_screen_refuses_zero_delivery() {
        let fake = FakeInjector::ok();
        let (state, sid) = mode_state_with_injector(
            fake.clone(),
            "sess_mc_toggle_noscreen",
            crate::session::AgentType::Codex,
            911,
            crate::session::SessionStatus::Waiting,
            std::sync::Arc::new(|_, _| None),
        );
        persist_named_device(&state, "mm", "测试设备");
        let r = router(state)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-mode/switch",
                Some("mam_device=mm"),
                Some(&format!(
                    r#"{{"sessionId":"{sid}","target":"plan","group":"mode"}}"#
                )),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            fake.recorded().is_empty() && fake.recorded_keys().is_empty(),
            "读不到屏零投递（不盲发）：{body}"
        );
        assert!(
            body.contains("\"status\":\"failed\"") && body.contains("读不到屏"),
            "如实拒：{body}"
        );
    }

    /// POST：**显式 group 路由**（丁T4 新增字段）——codex 权限组「完全信任」→ 走
    /// `/permissions` 两段式的**第一段**（文本 + tab——提交键 2026-10-10 3787fa7d
    /// 用户实测指令 enter→tab；第二段无真屏读 → 中止并如实回执）
    /// 平台门控（2026-10-07 存量债清理）：本测断言的是「两段式的**第一段照常投递**」，
    /// 而第一段之后的菜单定位/导航**必须屏读**，屏读是 **Windows 能力**——
    /// `remote/api.rs::menu_stages` 在 `not(windows)` 下按设计恒回
    /// Err「本平台无屏读，权限菜单无法定位」（如实回执，不盲发）。故该行为在非 Windows
    /// 上**不可能发生**，属平台不适用而非行为回归；门控取严 = 原注入平台门
    /// （inject/routing.rs：仅 Windows/macOS 可注入）∩ 屏读能力（仅 Windows）。
    #[tokio::test]
    #[cfg_attr(
        not(windows),
        ignore = "屏读是 Windows 能力：非 Windows 下 menu_stages 恒回 Err「本平台无屏读，权限菜单无法定位」，第一段投递不可发生（平台不适用）"
    )]
    async fn session_mode_switch_routes_explicit_permission_group() {
        let fake = FakeInjector::ok();
        let (state, sid) = mode_state_with_injector(
            fake.clone(),
            "sess_t4_perm",
            crate::session::AgentType::Codex,
            85,
            crate::session::SessionStatus::Waiting,
            std::sync::Arc::new(|_, _| None),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state);
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-mode/switch",
                Some("mam_device=mm"),
                Some(&format!(
                    r#"{{"sessionId":"{sid}","target":"bypass","group":"permission"}}"#
                )),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        // 第一段已投递：`/permissions` 文本 + tab 键
        assert_eq!(
            fake.recorded(),
            vec![(85u32, "/permissions".to_string())],
            "两段式的第一段必须投递开启命令：{body}"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(85u32, "tab".to_string())],
            "斜杠命令提交键 = tab（3787fa7d 用户实测指令 enter→tab）"
        );
        // 第二段（CI 无屏读）→ 中止 + 如实回执（**不是**「已切换」）
        assert!(
            body.contains("\"status\":\"failed\""),
            "第二段读不到菜单必须如实失败：{body}"
        );
        assert!(
            body.contains("请人工核对终端"),
            "失败文案要讲清「命令已发、档位未切」：{body}"
        );
    }

    /// POST：**旧客户端不带 group** —— codex 的 `default` 由后端推断到模式组
    /// （2026-09-23 起 Default 两组都可选 → 歧义消解与 kimi 同规：取模式组，
    /// shift+tab toggle；见 `resolve_group` 文档与 `group_inference_rules`）。
    /// T4-F3 后模式组 Key 路 = codex toggle 闭环（前读闸需要屏读）——屏脚本：
    /// 前读 = Plan 态（`Plan mode` 短语在状态栏窗）≠ 目标 default → 发键 → 核验拍
    /// 状态栏翻 Default（` · ` 形态）→ verified（本测关注组推断与投递本身）。
    #[tokio::test]
    async fn session_mode_switch_infers_group_for_legacy_client() {
        let fake = FakeInjector::ok();
        // 前读屏 = Plan 态（底 3 行窗内模型行尾带 Plan mode 短语）；核验拍 = 状态栏
        // 翻 Default（` · ` 形态、无模式字样 → 缺席推断）。槽序：① before 快照
        // ② read_pre ③ 核验拍（命中即停）。
        let pre = screen_lines(&[
            "  普通输出",
            "• Model changed to deepseek-v4.1-flash high for Default mode.",
            "  deepseek-v4.1-flash high · ~\\proj                    Plan mode",
            "  ← for agents · ? for shortcuts",
            "› Ask Codex to do anything",
        ]);
        let after = screen_lines(&[
            "  普通输出",
            "• Model changed to deepseek-v4.1-flash high for Default mode.",
            "  deepseek-v4.1-flash high · ~\\proj",
            "  ← for agents · ? for shortcuts",
            "› Ask Codex to do anything",
        ]);
        let probe = scripted_screen_probe(vec![Some(pre.clone()), Some(pre), Some(after)]);
        let (state, sid) = mode_state_with_screen(
            fake.clone(),
            "sess_t4_infer",
            crate::session::AgentType::Codex,
            86,
            crate::session::SessionStatus::Waiting,
            std::sync::Arc::new(|_, _| None),
            probe,
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-mode/switch",
                Some("mam_device=mm"),
                Some(&format!(r#"{{"sessionId":"{sid}","target":"default"}}"#)),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        // 推断到模式组 → shift+tab 被投递（Key 路，无斜杠命令）
        assert!(fake.recorded().is_empty(), "{body}");
        assert_eq!(
            fake.recorded_keys(),
            vec![(86u32, "shift+tab".to_string())],
            "{body}"
        );
        // 审计摘要含**组名**（二维工具的组是语义的一部分）
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].action, "mode");
        assert!(
            audits[0].summary.contains("模式"),
            "二维家审计摘要要带组名（否则分不清是模式组还是权限组的默认）：{:?}",
            audits[0].summary
        );
    }

    /// POST：**退役档不可选**（裁7 的输入面）——POST `untrusted` → 400（零注入零审计）
    #[tokio::test]
    async fn session_mode_switch_rejects_legacy_enum() {
        let fake = FakeInjector::ok();
        let (state, sid) = mode_state_with_injector(
            fake.clone(),
            "sess_t4_legacy",
            crate::session::AgentType::Codex,
            87,
            crate::session::SessionStatus::Waiting,
            std::sync::Arc::new(|_, _| None),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        for target in ["untrusted", "on-failure"] {
            let r = app
                .clone()
                .oneshot(req(
                    "POST",
                    "/m/api/v1/session-mode/switch",
                    Some("mam_device=mm"),
                    Some(&format!(r#"{{"sessionId":"{sid}","target":"{target}"}}"#)),
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 400, "退役档不得作为可选档（裁7）：{target}");
        }
        assert!(fake.recorded().is_empty(), "拒绝路径零注入");
        assert!(fake.recorded_keys().is_empty());
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert!(audits.is_empty(), "拒绝路径零审计：{audits:?}");
    }

    /// POST：**组里没有的档** → 409 no_mechanism（kimi 模式组没有只读档）
    #[tokio::test]
    async fn session_mode_switch_rejects_tier_outside_group() {
        let fake = FakeInjector::ok();
        let (state, sid) = mode_state_with_injector(
            fake.clone(),
            "sess_t4_outgroup",
            crate::session::AgentType::Kimi,
            88,
            crate::session::SessionStatus::Waiting,
            std::sync::Arc::new(|_, _| None),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state);
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-mode/switch",
                Some("mam_device=mm"),
                Some(&format!(
                    r#"{{"sessionId":"{sid}","target":"readOnly","group":"mode"}}"#
                )),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 409);
        let body = body_string(r).await;
        assert!(body.contains("\"error\":\"no_mechanism\""), "{body}");
        assert!(fake.recorded().is_empty() && fake.recorded_keys().is_empty());
    }

    /// **codex `/plan` 运行中不可用 → 如实回执**（§2.6 表末）：会话 Processing →
    /// 200 failed + 中文说明，**零注入零审计**（codex 自己也会拒，兔维斯 提前拦）。
    /// 还原动作：删掉 `codex_plan_busy` 那道门 → 本断言先红（会变成投递 `/plan`）。
    #[tokio::test]
    async fn session_mode_switch_reports_codex_plan_busy() {
        let fake = FakeInjector::ok();
        let (state, sid) = mode_state_with_injector(
            fake.clone(),
            "sess_t4_busy",
            crate::session::AgentType::Codex,
            89,
            crate::session::SessionStatus::Processing,
            std::sync::Arc::new(|_, _| None),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-mode/switch",
                Some("mam_device=mm"),
                Some(&format!(r#"{{"sessionId":"{sid}","target":"plan"}}"#)),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(body.contains("\"status\":\"failed\""), "{body}");
        assert!(
            body.contains("运行中不接受模式切换"),
            "回执要讲清「为什么没切」（如实，不是静默失败）：{body}"
        );
        assert!(
            fake.recorded().is_empty() && fake.recorded_keys().is_empty(),
            "运行中门必须在投递之前：{:?}/{:?}",
            fake.recorded(),
            fake.recorded_keys()
        );
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert!(
            audits.is_empty(),
            "零投递零审计（与忙让位同口径）：{audits:?}"
        );
    }

    /// codex 运行中门**只管 Plan 档**：同一 Processing 会话切权限组 → 照常出手
    /// （权限菜单的可用性与回合状态无关；未实测有同类限制 → 不扩张）。
    /// 平台门控（2026-10-07 存量债清理）：本测断言「运行中门只拦 Plan 档 → 权限组
    /// 照常出手」，而权限组出手 = 走两段式的第一段，第二段的菜单定位**必须屏读**
    /// （Windows 能力）——非 Windows 下 `menu_stages` 恒回 Err「本平台无屏读」，
    /// 记录里不会有 `/permissions`。属平台不适用而非行为回归。
    #[tokio::test]
    #[cfg_attr(
        not(windows),
        ignore = "屏读是 Windows 能力：非 Windows 下 menu_stages 恒回 Err「本平台无屏读，权限菜单无法定位」，权限组出手不可发生（平台不适用）"
    )]
    async fn session_mode_switch_codex_busy_only_blocks_plan() {
        let fake = FakeInjector::ok();
        let (state, sid) = mode_state_with_injector(
            fake.clone(),
            "sess_t4_busy_perm",
            crate::session::AgentType::Codex,
            90,
            crate::session::SessionStatus::Processing,
            std::sync::Arc::new(|_, _| None),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state);
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-mode/switch",
                Some("mam_device=mm"),
                Some(&format!(
                    r#"{{"sessionId":"{sid}","target":"bypass","group":"permission"}}"#
                )),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(
            fake.recorded(),
            vec![(90u32, "/permissions".to_string())],
            "运行中门只拦 Plan 档（权限组照常出手）"
        );
    }

    /// **两段式的第二段不重入守卫**（丁T4 的核心设计点）：第一段之前的守卫恰好调用
    /// **一次**，第一段照常投递——若第二段重入守卫，屏上刚打开的菜单会被判成
    /// 「待决对话框」→ 409 blocked_by_dialog（自相矛盾：权限档永远切不了）。
    ///
    /// **本用例能证明什么**：探针只在**第一段之前**被调用一次（守卫位）→ 断「调用
    /// 次数恰好 1」+「第一段照常投递」。若有人在第二段前再插一次探针，计数变 2 → 先红。
    /// 平台门控（2026-10-07 存量债清理）：本测断言「第一段照常投递 + 守卫恰好调用一次」，
    /// 而投递第一段的**前提**是菜单路径可行——菜单定位/导航必须屏读（Windows 能力），
    /// 非 Windows 下 `menu_stages` 恒回 Err「本平台无屏读，权限菜单无法定位」，
    /// 记录为空 ⇒ 断言不可满足。属平台不适用而非行为回归。
    #[tokio::test]
    #[cfg_attr(
        not(windows),
        ignore = "屏读是 Windows 能力：非 Windows 下 menu_stages 恒回 Err「本平台无屏读，权限菜单无法定位」，第一段投递不可发生（平台不适用）"
    )]
    async fn session_mode_switch_menu_guard_runs_once_before_first_stage() {
        let fake = FakeInjector::ok();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_probe = calls.clone();
        let (state, sid) = mode_state_with_injector(
            fake.clone(),
            "sess_t4_guard_once",
            crate::session::AgentType::Codex,
            91,
            crate::session::SessionStatus::Waiting,
            std::sync::Arc::new(move |_, _| {
                // 第一次（也是唯一一次）报**不在场**：用户点按钮时终端上没有别人的
                // 对话框；第一段之后出现的菜单**不经过探针**（这正是设计点）
                calls_probe.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                None
            }),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state);
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-mode/switch",
                Some("mam_device=mm"),
                Some(&format!(
                    r#"{{"sessionId":"{sid}","target":"readOnly","group":"permission"}}"#
                )),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "第一段不得被自己的菜单拦下");
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "守卫在位恰好调用一次（每请求一道门；第二段不重入）"
        );
        assert_eq!(
            fake.recorded(),
            vec![(91u32, "/permissions".to_string())],
            "第一段照常投递"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(91u32, "tab".to_string())],
            "提交键 = tab（3787fa7d enter→tab）"
        );
    }

    /// **第一段之前有真对话框 → 仍被守卫拒**（回归锁：守卫位置不得因为两段式改造
    /// 而漂移）。用真机屏幕原文（codex `Implement this plan?`）作在场假体。
    #[tokio::test]
    async fn session_mode_switch_menu_blocked_when_foreign_dialog_present() {
        let fake = FakeInjector::ok();
        let opts = real_dialog_fixture();
        let (state, sid) = mode_state_with_injector(
            fake.clone(),
            "sess_t4_menu_blocked",
            crate::session::AgentType::Codex,
            92,
            crate::session::SessionStatus::Waiting,
            std::sync::Arc::new(move |_, _| Some(opts.clone())),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-mode/switch",
                Some("mam_device=mm"),
                Some(&format!(
                    r#"{{"sessionId":"{sid}","target":"bypass","group":"permission"}}"#
                )),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 409, "两段式也要过第一段前的那道守卫");
        let body = body_string(r).await;
        assert!(body.contains("\"error\":\"blocked_by_dialog\""), "{body}");
        assert!(
            fake.recorded().is_empty() && fake.recorded_keys().is_empty(),
            "拒绝 = 零注入（含第一段的开启命令）"
        );
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert!(audits.is_empty(), "零审计：{audits:?}");
    }

    // ===== D20：模式回读的**动态轮询**（宪法 §5.(c) 第 8 条 / 计划 §2.9）=====
    //
    // 本组用例把**端点侧**的回读路径（含缝接线与回执合成）钉在门禁里：内核的轮询语义
    // 由 `inject::mode::tests::readback_poll_*` 覆盖，这里补的是「端点用不用它、用对
    // 没有、回执怎么念」。屏序列经 `RemoteState.screen_probe` 缝注入（零 conhost）。

    /// **用户实机观察①的回归锁（端点侧）**：claude 切档后**第一拍读到旧档**、后续拍读到
    /// 目标档 → 回执必须是 `verified=true`（而不是旧实现的「回读与预期不符」）。
    ///
    /// 夹具用 claude 真机底栏原文（T6 探测档案逐字）。会话切档前是**默认档**
    /// （`manual mode on`），目标 = `plan` → 机制是 shift+tab 一步，按实测环序
    /// `[AcceptEdits, Plan, Bypass, Default]` 推算应到档 = **接受编辑**
    /// （`⏵⏵ accept edits on`）——故重绘后的那一拍必须是这一条，才叫「命中」。
    ///
    /// 还原动作（变异①）：把端点改回「单次读」（不调 `poll_mode_readback`，只读一次屏）
    /// → 本测试先红（`verified` 会是 false、hint 会是「与预期不符」）。
    #[tokio::test]
    async fn session_mode_switch_readback_polls_until_target_mode_appears() {
        let fake = FakeInjector::ok();
        let stale = screen_lines(&["  ⏸ manual mode on · ? for shortuts ·←for agents"]);
        let fresh = screen_lines(&["  ⏵⏵ accept edits on (shift+tab to cycle) · ← for agents"]);
        // 屏序列：① 切档前的 before（注入前的单次快照，D20(c) 例外）读到默认档；
        // ② 投递后第一拍仍是旧档（重绘未及——观察① 的形态）；③ 第二拍拍到目标档
        let probe = scripted_screen_probe(vec![Some(stale.clone()), Some(stale), Some(fresh)]);
        let (state, sid) = mode_state_with_screen(
            fake.clone(),
            "sess_d20_readback_poll",
            crate::session::AgentType::Claude,
            93,
            crate::session::SessionStatus::Idle,
            std::sync::Arc::new(|_, _| None),
            probe,
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state);
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-mode/switch",
                Some("mam_device=mm"),
                Some(&format!(r#"{{"sessionId":"{sid}","target":"plan"}}"#)),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(fake.recorded_keys(), vec![(93u32, "shift+tab".to_string())]);
        assert_eq!(
            v["verified"], true,
            "第一拍旧档、第二拍目标档 → 必须确认成功（观察①的修复形态）：{v}"
        );
        assert!(v["hint"].is_null(), "命中态不得带 hint（不假装失败）：{v}");
        assert_eq!(
            v["current"], "acceptEdits",
            "回执的 current 取**最后一拍**读数：{v}"
        );
    }

    /// **窗尽如实区分三态（端点侧文案）**：同一条端点、同样的投递，屏上「一直是旧档」
    /// （不符）与「一直读不到屏」（未及确认）必须给出**两句不同的话**——D20(b) 明令
    /// 不得退化成统一的「失败」。
    ///
    /// 还原动作（变异②）：把 `mode_verify_receipt` 的 `Mismatch` / `Unverifiable` 两支
    /// 合并成同一句 hint → 本测试的 `assert_ne!` 与两处关键词断言先红。
    #[tokio::test]
    async fn session_mode_switch_readback_window_end_keeps_three_states_distinct() {
        let fake = FakeInjector::ok();
        let stale = screen_lines(&["  ⏸ manual mode on · ? for shortuts ·←for agents"]);

        // ① 窗内一直是旧档 → 「不符」：必须报出预期/实际两边（预期 = 环序推算的 AcceptEdits）
        let probe = scripted_screen_probe(vec![Some(stale.clone())]); // 用尽后重复 = 屏不变
        let (state, sid) = mode_state_with_screen(
            fake.clone(),
            "sess_d20_mismatch",
            crate::session::AgentType::Claude,
            94,
            crate::session::SessionStatus::Idle,
            std::sync::Arc::new(|_, _| None),
            probe,
        );
        persist_named_device(&state, "mm", "测试设备");
        let r = router(state)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-mode/switch",
                Some("mam_device=mm"),
                Some(&format!(r#"{{"sessionId":"{sid}","target":"plan"}}"#)),
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["verified"], false);
        let mismatch_hint = v["hint"].as_str().unwrap().to_string();
        assert!(
            mismatch_hint.contains("预期「接受编辑」") && mismatch_hint.contains("实际「默认」"),
            "「不符」要把两边都报出来（预期 = 按实测环序推算的应到档）：{mismatch_hint}"
        );
        assert_eq!(
            v["current"], "default",
            "窗尽时的 current = 最后一拍读到的档（不是 null）：{v}"
        );

        // ② 窗内始终读不到屏 → 「未及确认」：另一句话，且 current 必须是 null
        let probe = scripted_screen_probe(vec![None]);
        let (state2, sid2) = mode_state_with_screen(
            fake.clone(),
            "sess_d20_unverifiable",
            crate::session::AgentType::Claude,
            95,
            crate::session::SessionStatus::Idle,
            std::sync::Arc::new(|_, _| None),
            probe,
        );
        persist_named_device(&state2, "mm", "测试设备");
        let r = router(state2)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-mode/switch",
                Some("mam_device=mm"),
                Some(&format!(r#"{{"sessionId":"{sid2}","target":"plan"}}"#)),
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["verified"], false);
        let unverifiable_hint = v["hint"].as_str().unwrap().to_string();
        assert!(
            unverifiable_hint.contains("无法自动确认"),
            "「未及确认」说的是「读不到」（另一句话）：{unverifiable_hint}"
        );
        assert!(
            !unverifiable_hint.contains("与预期不符"),
            "读不到 **不是**「不符」（D20(b)：两态不得混同）：{unverifiable_hint}"
        );
        assert!(
            v["current"].is_null(),
            "一格都没读到 → current 必须为 null（不给过期值）：{v}"
        );
        assert_ne!(
            mismatch_hint, unverifiable_hint,
            "两种超时的回执文案必须不同（D20(b)）"
        );
    }

    /// **命中即停、窗尽有界**（端点侧的量）：屏序列第 2 拍即读到目标档 → 缝的读数**恰好
    /// 3 次**（① before 快照 1 次 + 回读 2 拍），而不是把 15 拍的窗睡满。
    ///
    /// 这条同时钉住 D20(a) 的「禁止用固定睡眠替代轮询」在**端点侧**也成立：若有人把
    /// 轮询换回「睡满窗再读一次」，读数次数会退化到 1（且本断言先红）。
    #[tokio::test]
    async fn session_mode_switch_readback_stops_at_first_hit_within_window() {
        let fake = FakeInjector::ok();
        let stale = screen_lines(&["  ⏸ manual mode on · ? for shortuts ·←for agents"]);
        let fresh = screen_lines(&["  ⏵⏵ accept edits on (shift+tab to cycle) · ← for agents"]);
        let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reads_for_probe = reads.clone();
        let pos = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let probe: std::sync::Arc<crate::remote::server::ScreenProbeFn> =
            std::sync::Arc::new(move |_sid: &str, _pid: u32| {
                reads_for_probe.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let i = pos.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // 0 = before 快照（旧档）；1 = 回读首拍（仍是旧档，重绘未及）；
                // 2 起 = 目标档（命中 → 停止轮询，不再读）
                if i <= 1 {
                    Some(stale.clone())
                } else {
                    Some(fresh.clone())
                }
            });
        let (state, sid) = mode_state_with_screen(
            fake.clone(),
            "sess_d20_readback_stop",
            crate::session::AgentType::Claude,
            96,
            crate::session::SessionStatus::Idle,
            std::sync::Arc::new(|_, _| None),
            probe,
        );
        persist_named_device(&state, "mm", "测试设备");
        let r = router(state)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-mode/switch",
                Some("mam_device=mm"),
                Some(&format!(r#"{{"sessionId":"{sid}","target":"plan"}}"#)),
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["verified"], true, "{v}");
        assert_eq!(
            reads.load(std::sync::atomic::Ordering::SeqCst),
            3,
            "① before 快照 + ② 回读两拍（第二拍命中即停）——窗共 15 拍，不许睡满"
        );
    }

    /// **kimi 权限组全两段式**（2026-10-06 探针会话 2.1.1 定案）：`/auto`（Bypass，
    /// `/yolo` 同理）的第一段 = **文本 + 提交回车①**——2.1.1 实测：键入文本只出行内
    /// 自动补全，回车①执行命令后完整菜单才打开并停留；确认回车②由闭环导航发（屏读
    /// 确认高亮才发）。历史备注：曾误诊「回车消费 picker」改为纯文本首段（5744e45），
    /// 探针证实纯文本态菜单永不出现——已回退，本测试钉回退后的正确形态。
    ///
    /// 假体环境屏读不可用（菜单轮询的真 conhost 读失败）→ 恰好钉住**不盲发红线**：
    /// 注入动作 = `/auto` 文本 + 命令提交回车①，**到此为止**——无导航键、无第二次
    /// 确认回车；回执 `status=failed` 且说明「命令已发送」请人工核对。屏读探针读数
    /// = **1**（before 快照；投递未成功 → 回读段不启动）。
    ///
    /// 还原动作：把 kimi 第一段改回纯文本（不带回车）→ 本测试先红（keys 变空）。
    #[tokio::test]
    async fn session_mode_switch_kimi_permission_bypass_is_menu_two_stage_not_blind_confirm() {
        let fake = FakeInjector::ok();
        let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reads_for_probe = reads.clone();
        let probe: std::sync::Arc<crate::remote::server::ScreenProbeFn> =
            std::sync::Arc::new(move |_sid: &str, _pid: u32| {
                reads_for_probe.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // 屏读可用，但该组没有任何东西构成回读判据
                Some(screen_lines(&[" GLM-5.3-Flash thinking: high  C:\\proj"]))
            });
        let (state, sid) = mode_state_with_screen(
            fake.clone(),
            "sess_d20_no_readback",
            crate::session::AgentType::Kimi,
            97,
            crate::session::SessionStatus::Idle,
            std::sync::Arc::new(|_, _| None),
            probe,
        );
        persist_named_device(&state, "mm", "测试设备");
        let r = router(state)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-mode/switch",
                Some("mam_device=mm"),
                Some(&format!(
                    r#"{{"sessionId":"{sid}","target":"bypass","group":"permission"}}"#
                )),
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            fake.recorded(), // `/auto` 现在是 kimi 权限组 Bypass 的**开菜单命令**（全两段式）
            vec![(97u32, "/auto".to_string())],
            "kimi 权限组 Bypass = /auto 开菜单并预选：{v}"
        );
        // 屏读不可用 → 菜单轮询如实失败：除命令提交回车①外**零按键**（无导航键、
        // 无第二次确认回车——「不盲发」红线在端点级钉住）
        let keys: Vec<String> = fake
            .recorded_key_specs()
            .into_iter()
            .map(|(_, k, _)| k)
            .collect();
        assert_eq!(keys, vec!["enter".to_string()], "只有命令提交回车①：{v}");
        assert_eq!(
            v["status"].as_str(),
            Some("failed"),
            "菜单无法定位 = 如实失败（不假装成功）：{v}"
        );
        assert!(
            v["error"]
                .as_str()
                .unwrap_or_default()
                .contains("命令已发送"),
            "失败回执说明命令已投递、请人工核对终端：{v}"
        );
        assert_eq!(
            reads.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "before 快照 1 次；投递未成功 → 回读段不启动（旧 Text 路径的 2 次不再适用）：{v}"
        );
    }

    // ============================================================
    // C6 远程新建会话端点（spec §3/§5）：POST /session-create 三校验链 + 全局单飞
    // + 黄字信号 + status 快照 + create-projects 聚合 + 审计三类行。
    // 零污染：DB 依赖全走 DeviceStore::memory()（审计/设备/KV）；会话与归档走注入源；
    // create 缝束（发现/pid/工具探测/步距）全假体——全链端到端在单测内闭环，
    // 零真实 FS（mkdir 目标用 tempdir）、零真实睡眠、零真实 spawn。
    // ============================================================

    /// C6 专用 state：create 缝束 / 注入器 / 屏序 / host / 快照 / 归档六点可注入，
    /// 其余缝与 test_state 同口径（内存库，零接触真实 ~/.tuvis）。
    /// 屏序假体：按调用序弹出（耗尽后恒 None = 读屏失败轮）；弹屏次序驱动
    /// run_pipeline 走「处置 → idle → 注入首句 → waiting_materialize」。
    fn create_state(
        hub: std::sync::Arc<CreateTaskHub>,
        injector: std::sync::Arc<dyn crate::inject::engine::Injector>,
        screens: Vec<Vec<String>>,
        host: serde_json::Value,
        sessions: Vec<crate::session::Session>,
        archive: Vec<crate::database::SessionArchiveRow>,
    ) -> Arc<RemoteState> {
        let queue: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<Vec<String>>>> =
            std::sync::Arc::new(std::sync::Mutex::new(screens.into()));
        let q = queue.clone();
        Arc::new(RemoteState {
            session_source: Box::new({
                let sessions = sessions.clone();
                move || crate::session::SessionsResponse {
                    sessions: sessions.clone(),
                    total_count: sessions.len(),
                    waiting_count: 0,
                }
            }),
            fresh_session_source: Box::new(move || crate::session::SessionsResponse {
                sessions: sessions.clone(),
                total_count: sessions.len(),
                waiting_count: 0,
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector,
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            create_hub: hub,
            capability_table: crate::inject::capability::new_table(),
            archive_source: Box::new(move || archive.clone()),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(move |_, _| q.lock().unwrap().pop_front()),
            host_source: Box::new(move || host.clone()),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            // 配对限速通道来源缝（#119 取代 tunnel_hosts_source；空表 = fail-closed）
            rate_bucket_channels_source: Box::new(Vec::new),
            via_hosts_source: Box::new(|| None),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: std::sync::Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            desktop_language: Default::default(),
            // 任务 8：OpenCode 原生交互中枢——测试禁用默认（惰性容器，零 IO；本组用例不触原生路由）
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
        })
    }

    /// 缺省 host 载荷（enabledTools 含 claude——合法用例的工具门放行形态）
    fn create_host_default() -> serde_json::Value {
        serde_json::json!({
            "host": { "name": "test-host", "platform": "windows", "version": "0.0.0-test" },
            "enabledTools": ["claude"]
        })
    }

    /// 轮询至任务终态（测试侧协调；假缝下瞬时到达——3s 超时 = 管线卡死即断言失败）
    fn wait_terminal(hub: &CreateTaskHub, id: u64) -> CreateTaskShared {
        for _ in 0..600 {
            if let Some(t) = hub.snapshot(id) {
                if t.phase == "done" || t.phase == "failed" {
                    return t;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("任务 {id} 未在 3s 内到达终态");
    }

    /// 审计行过滤助手
    fn audit_rows_of(state: &Arc<RemoteState>) -> Vec<crate::database::dao::write_audit::AuditRow> {
        state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 100))
    }

    /// ① 校验链：非 ASCII 路径 400（reasonCode=non_ascii_path）+ trim 契约（合法
    /// 路径带首尾空白 → 校验按 trim 形态通过，create_dir_all 落在 trim 后路径）
    #[tokio::test]
    async fn create_rejects_non_ascii_path_and_honors_trim() {
        let state = create_state(
            std::sync::Arc::new(CreateTaskHub::stub()),
            std::sync::Arc::new(crate::inject::engine::RealInjector),
            vec![],
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c6a", "手机C6a");
        let app = router(state.clone());

        // CJK 路径 → 400 non_ascii_path（v1 纯 ASCII 同规）
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c6a"),
                Some(
                    &serde_json::json!({"tool": "claude", "projectPath": r"E:\项目\demo"})
                        .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["error"], "bad_request");
        assert_eq!(v["reasonCode"], "non_ascii_path", "{v}");

        // trim 契约（评审 I1）：首尾空白合法路径 → 通过校验且 mkdir 用 trim 后串。
        // 落盘点选构建 target 下唯一子目录——tempdir 位于 %TEMP%（AppData 段）会被
        // create_path::validate 的凭据黑名单**正确拒绝**（AppData ∈ SENSITIVE_DIRS），
        // 本用例要的是合法路径
        let unique = format!(
            "c6-trim-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let target = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(&unique);
        assert!(!target.exists(), "前置：目标目录尚未创建");
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c6a"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": format!("  {}  ", target.display())
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "首尾空白不得改变校验结论");
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert!(v["taskId"].is_u64(), "{v}");
        assert_eq!(v["hasActiveSession"], false);
        assert!(
            target.exists(),
            "create_dir_all 必须落在 trim 后路径（盘上不得出现带空格目录）"
        );
        // 注：不再探测 "name "/" name" 变体——Win32 路径层本就会剥尾部空白，
        // 该探测在 Windows 上恒解析回同一目录，无判别力（C6 报告登记）
        let _ = std::fs::remove_dir_all(&target);
    }

    /// ①d P1-2 canonicalize 真值复核（评审 2026-10-03）：junction 隐藏段名——
    /// 用户路径本身无任何命中段（第一道 validate 放行），mkdir 后取真值路径命中
    /// 系统目录表 → 400 blacklisted + reason 回显命中段。8.3 短名（C:\PROGRA~1）
    /// 同为 canonicalize 解真值机制覆盖，junction 免管理员权限可在测试环境构造，
    /// 故以 junction 为代表锚。仅 Windows（复核逻辑 cfg windows；mklink /J 亦然）
    #[cfg(windows)]
    #[tokio::test]
    async fn create_rejects_junction_into_blocked_target() {
        let state = create_state(
            std::sync::Arc::new(CreateTaskHub::stub()),
            std::sync::Arc::new(crate::inject::engine::RealInjector),
            vec![],
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-p12", "手机P12");
        let app = router(state.clone());

        // 测试自建目录树：<base>\Windows（段名撞系统目录表，仅为复核判据载体，
        // 非真系统目录）+ junction <base>\lnk → 该目录；用户路径 <base>\lnk 无命中段。
        // 前置清场：上次中断残留的半建目录会让 mklink /J 拒绝访问（实测 flaky 根因）
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "p12-junction-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        let _ = std::fs::remove_dir_all(&base);
        let blocked_name_dir = base.join("Windows");
        std::fs::create_dir_all(&blocked_name_dir).unwrap();
        let lnk = base.join("lnk");
        // mklink 是 cmd 内建命令：整串单参数会被 MSVCRT 引号转义打坏（实跑
        // 「目录名语法不正确」），分体传参由 Command 逐参引号包裹
        let mk = std::process::Command::new("cmd")
            .arg("/c")
            .arg("mklink")
            .arg("/J")
            .arg(&lnk)
            .arg(&blocked_name_dir)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(
            mk.status.success(),
            "mklink /J 失败：{}{}",
            String::from_utf8_lossy(&mk.stdout),
            String::from_utf8_lossy(&mk.stderr)
        );

        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-p12"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": lnk.display().to_string()
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400, "junction 真值命中黑名单必须拒绝");
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["reasonCode"], "blacklisted", "{v}");
        assert!(
            v["reason"].as_str().is_some_and(|r| r.contains("windows")),
            "复核命中段须回显（定位详情直达消费方，修复批 I1 同口径）：{v}"
        );

        // 清场：先删联接点（remove_dir 只摘链接不递归目标），再删整树
        let _ = std::fs::remove_dir(&lnk);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// ①c 黑名单拒绝的定位详情可达消费方（修复批 I1）：400 body 须带 reason
    /// （命中段 + 所属表），不能只在 create_path 单测里成立。跨平台：.ssh 段
    /// 双形态（凭据表，读侧同源表全局段匹配）
    #[tokio::test]
    async fn create_blacklisted_carries_reason_detail() {
        let state = create_state(
            std::sync::Arc::new(CreateTaskHub::stub()),
            std::sync::Arc::new(crate::inject::engine::RealInjector),
            vec![],
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c6i1", "手机C6i1");
        let app = router(state.clone());
        let bad_path = if cfg!(windows) {
            r"D:\keys\.ssh\k".to_string()
        } else {
            "/tmp/x/.ssh/k".to_string()
        };
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c6i1"),
                Some(&serde_json::json!({"tool": "claude", "projectPath": bad_path}).to_string()),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["error"], "bad_request");
        assert_eq!(v["reasonCode"], "blacklisted", "{v}");
        let reason = v["reason"].as_str().unwrap_or_default();
        assert!(reason.contains(".ssh"), "reason 应含命中段：{v}");
        assert!(reason.contains("凭据表"), "reason 应含所属表名：{v}");
    }

    /// ①b 首句入参封顶（C6 评审 I1）：firstMessage 超 MAX_SEND_CHARS → 400
    /// （与 /session-send 同标尺；防无界注入文本进 compose/终端）
    #[tokio::test]
    async fn create_rejects_oversized_first_message() {
        let state = create_state(
            std::sync::Arc::new(CreateTaskHub::stub()),
            std::sync::Arc::new(crate::inject::engine::RealInjector),
            vec![],
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c6f", "手机C6f");
        let app = router(state.clone());
        // 落盘点：路径合法（tempdir_in 于 CARGO_MANIFEST_DIR）——让 400 只能来自封顶
        let td = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let oversized = "x".repeat(crate::remote::api::MAX_SEND_CHARS + 1);
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c6f"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": td.path().join("proj").to_string_lossy(),
                        "firstMessage": oversized
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400, "超长首句必须 400");
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["error"], "bad_request", "{v}");

        // 超长路径 → 400 reasonCode=path_too_long（评审修复⑥，移动端分診可辨）
        let oversized_path = format!(
            "E:\\long\\{}",
            "x".repeat(crate::remote::api::MAX_SEND_CHARS)
        );
        let r2 = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c6f"),
                Some(
                    &serde_json::json!({ "tool": "claude", "projectPath": oversized_path })
                        .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r2.status(), 400, "超长路径必须 400");
        let v2: serde_json::Value = serde_json::from_str(&body_string(r2).await).unwrap();
        assert_eq!(v2["reasonCode"], "path_too_long", "{v2}");
    }

    /// ② 工具门三道：白名单外 / enabledTools 关 / 安装探测 false → 400
    /// reasonCode=tool_unavailable
    #[tokio::test]
    async fn create_tool_gate_requires_whitelist_enabled_and_installed() {
        // enabledTools 关（host_source 同源数据源）
        let host_off = serde_json::json!({
            "host": { "name": "t", "platform": "windows", "version": "0" },
            "enabledTools": []
        });
        let state = create_state(
            std::sync::Arc::new(CreateTaskHub::stub()),
            std::sync::Arc::new(crate::inject::engine::RealInjector),
            vec![],
            host_off,
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c6b", "手机C6b");
        let app = router(state);
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c6b"),
                Some(r#"{"tool":"claude","projectPath":"E:\\gate\\proj"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["reasonCode"], "tool_unavailable", "{v}");

        // 安装探测 false（缝注入——OnceLock 真探测在无该工具机器上会恒 false，
        // 端点契约必须确定，故探测缝可覆写，C6 报告登记）
        let mut hub = CreateTaskHub::stub();
        hub.tool_probe = Box::new(|_| false);
        let state2 = create_state(
            std::sync::Arc::new(hub),
            std::sync::Arc::new(crate::inject::engine::RealInjector),
            vec![],
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state2, "dev-c6b2", "手机C6b2");
        let r = router(state2)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c6b2"),
                Some(r#"{"tool":"claude","projectPath":"E:\\gate\\proj"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400, "enabledTools 开而未安装仍须拒");
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["reasonCode"], "tool_unavailable", "{v}");

        // 白名单外（workbuddy 不在 create 四家表）
        let host_wb = serde_json::json!({
            "host": { "name": "t", "platform": "windows", "version": "0" },
            "enabledTools": ["workbuddy"]
        });
        let state3 = create_state(
            std::sync::Arc::new(CreateTaskHub::stub()),
            std::sync::Arc::new(crate::inject::engine::RealInjector),
            vec![],
            host_wb,
            vec![],
            vec![],
        );
        persist_named_device(&state3, "dev-c6b3", "手机C6b3");
        let r = router(state3)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c6b3"),
                Some(r#"{"tool":"workbuddy","projectPath":"E:\\gate\\proj"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400, "白名单外工具不入 create 域");
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["reasonCode"], "tool_unavailable", "{v}");
    }

    /// ③ 全局单飞：合法 → 200 {taskId}；任务在飞（非终态，物化轮询被停）第二个
    /// 请求 → 409 conflict；终态（failed）后可再建 → 新 taskId。
    /// 顺带锁 status 在飞快照 phase=waiting_materialize（④ 在飞臂）。
    #[tokio::test]
    async fn create_single_flight_conflict_and_recreate_after_terminal() {
        // 发现缝：首轮进入即发信号并停（任务停在 waiting_materialize 在飞），
        // 释放后返回空表 → 15 轮 × no-op 步距 → materialize_timeout 终态。
        // Sender/Receiver 非 Sync（CreateDiscoverFn 要求 Sync）——Mutex 包装
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let entered_tx = std::sync::Mutex::new(entered_tx);
        let release_rx = std::sync::Mutex::new(release_rx);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c2 = calls.clone();
        let disc: Box<CreateDiscoverFn> = Box::new(move |_t, _s, _d| {
            if c2.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                let _ = entered_tx.lock().unwrap().send(());
                // 释放前停在发现轮（in-flight 保持）；超时兜底放行防测试泄漏悬挂线程
                let _ = release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(10));
            }
            Vec::new()
        });
        let state = create_state(
            std::sync::Arc::new(CreateTaskHub::stub_with(disc)),
            FakeInjector::ok(),
            // 屏序：直接 idle 两轮（双读确认，C8 定案 → 注入首句 → waiting_materialize）
            vec![
                vec!["manual mode on · ? for shortcuts".into()],
                vec!["manual mode on · ? for shortcuts".into()],
            ],
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c6c", "手机C6c");
        let app = router(state.clone());
        let hub = state.create_hub.clone();
        // 落盘点（C6 评审 I2）：tempdir_in 于 CARGO_MANIFEST_DIR——自动唯一+自动清理
        // （%TEMP% 在 AppData 段会被 SENSITIVE_DIRS 正确拒绝，不能用作合法路径）
        let td = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let dir = td.path().join("proj").to_string_lossy().to_string();
        let dir_other = td.path().join("other").to_string_lossy().to_string();
        let payload =
            |p: &str| serde_json::json!({ "tool": "claude", "projectPath": p }).to_string();

        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c6c"),
                Some(&payload(&dir)),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["taskId"], 1, "任务 id 自 1 起自增：{v}");
        assert_eq!(v["hasActiveSession"], false);

        // 管线进入物化轮询（在飞）后第二个请求 → 409 conflict
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("管线未进入物化轮询");
        assert_eq!(
            hub.snapshot(1).map(|t| t.phase).as_deref(),
            Some("waiting_materialize"),
            "在飞相 = waiting_materialize（④ 在飞臂一并锁定）"
        );
        let r2 = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c6c"),
                Some(&payload(&dir_other)),
            ))
            .await
            .unwrap();
        assert_eq!(r2.status(), 409);
        let v2: serde_json::Value = serde_json::from_str(&body_string(r2).await).unwrap();
        assert_eq!(v2["error"], "conflict", "{v2}");

        // 释放 → 15 轮空发现 → materialize_timeout（终态可查，不占单飞额度）
        let _ = release_tx.send(());
        let t = wait_terminal(&hub, 1);
        assert_eq!(t.phase, "failed");
        assert!(t.detail.as_deref().unwrap_or_default().contains("物化超时"));

        let r3 = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c6c"),
                Some(&payload(&dir)),
            ))
            .await
            .unwrap();
        assert_eq!(r3.status(), 200, "终态任务不占单飞额度——可再建");
        let v3: serde_json::Value = serde_json::from_str(&body_string(r3).await).unwrap();
        assert_eq!(v3["taskId"], 2, "新任务拿到下一个 id：{v3}");
        wait_terminal(&hub, 2);
    }

    /// ④ status 端点：未知 taskId → 404；终态快照 {phase, sessionId, spawnedPid}
    /// 完整；done 后可再建（与 ③ 的终态不占单飞合并断言）。
    #[tokio::test]
    async fn create_status_endpoint_unknown_404_and_done_snapshot() {
        let state = create_state(
            std::sync::Arc::new(CreateTaskHub::stub_with(Box::new(|_, _, _| {
                vec!["sid-c6-ok".to_string()]
            }))),
            FakeInjector::ok(),
            // 屏序：信任框（处置 down,enter）→ idle 双读确认 → 注入首句 → waiting_materialize
            vec![
                vec![
                    "Quick safety check: Is this a project you created or one you trust?".into(),
                    "❯ No, exit".into(),
                ],
                vec!["manual mode on · ? for shortcuts".into()],
                vec!["manual mode on · ? for shortcuts".into()],
            ],
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c6d", "手机C6d");
        let app = router(state.clone());
        let hub = state.create_hub.clone();

        // 未知 taskId → 404（含畸形值）
        for q in ["?taskId=999", "?taskId=abc", ""] {
            let r = app
                .clone()
                .oneshot(req(
                    "GET",
                    &format!("/m/api/v1/session-create/status{q}"),
                    Some("mam_device=dev-c6d"),
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 404, "未知/畸形 taskId 一律 404：{q}");
        }

        // 落盘点（C6 评审 I2）：tempdir_in 自动唯一+自动清理
        let td = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let dir = td.path().join("proj").to_string_lossy().to_string();
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c6d"),
                Some(&serde_json::json!({ "tool": "claude", "projectPath": dir }).to_string()),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["taskId"], 1);
        let t = wait_terminal(&hub, 1);
        assert_eq!(t.phase, "done");

        // 终态快照：sessionId = 物化回读、spawnedPid = 锚定假体 4242
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-create/status?taskId=1",
                Some("mam_device=dev-c6d"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["phase"], "done", "{v}");
        assert_eq!(v["sessionId"], "sid-c6-ok", "{v}");
        assert_eq!(v["spawnedPid"], 4242, "pid 锚定缝假体值透出：{v}");
    }

    /// ⑤ 审计三类行（内存库可查，设备名 = 发起设备 cookie 名）：
    /// 成功链 = dialog（场景+键序）+ send（首句原文）+ create（ok, session_id=物化者）；
    /// 失败链 = create（failed:<code>, session_id=""），无 dialog/send 行。
    #[tokio::test]
    async fn create_audit_rows_success_and_failure() {
        // ---- 成功链 ----
        let state = create_state(
            std::sync::Arc::new(CreateTaskHub::stub_with(Box::new(|_, _, _| {
                vec!["sid-audit-1".to_string()]
            }))),
            FakeInjector::ok(),
            vec![
                vec![
                    "Quick safety check: Is this a project you created or one you trust?".into(),
                    "❯ No, exit".into(),
                ],
                vec!["Quick safety check".into()],
                vec!["manual mode on · ? for shortcuts".into()],
                // idle 双读确认（C8 定案）
                vec!["manual mode on · ? for shortcuts".into()],
            ],
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c6e", "手机C6e");
        let app = router(state.clone());
        // 落盘点（C6 评审 I2）：tempdir_in 自动唯一+自动清理，路径随平台无盘符依赖
        let td = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let dir = td.path().join("proj").to_string_lossy().to_string();
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c6e"),
                Some(&serde_json::json!({ "tool": "claude", "projectPath": dir }).to_string()),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        wait_terminal(state.create_hub.as_ref(), 1);

        let rows = audit_rows_of(&state);
        let by_action = |a: &str| {
            rows.iter()
                .filter(|r| r.action == a)
                .cloned()
                .collect::<Vec<_>>()
        };
        // dialog 行：summary = 场景+键序（claude 信任框红线键序），result ok，物化前 sid=""
        let dialogs = by_action("dialog");
        assert_eq!(dialogs.len(), 1, "恰好一条 dialog 行：{rows:?}");
        assert_eq!(dialogs[0].summary, "create_trust: down,enter", "{rows:?}");
        assert_eq!(dialogs[0].result, "ok");
        assert_eq!(dialogs[0].session_id, "", "物化前 dialog 行 sid 为空");
        assert_eq!(dialogs[0].device_name, "手机C6e");
        assert_eq!(dialogs[0].agent_type, "claude");
        // send 行：content = composed 原文（默认探针 hi；签名默认关=裸正文，2026-10-05），sid=""
        let sends = by_action("send");
        assert_eq!(sends.len(), 1, "恰好一条 send 行（首句）：{rows:?}");
        assert_eq!(sends[0].summary, "hi", "{rows:?}");
        assert_eq!(sends[0].result, "ok");
        assert_eq!(sends[0].session_id, "");
        assert_eq!(sends[0].device_name, "手机C6e");
        // create 行：ok + 物化 session_id + 目录+tool 摘要（不写首句原文）。
        // 摘要经 audit 摘要上限截断（Linux runner 的 tempdir 路径超限会带 … 尾）
        // ——期望值用同一 summarize 算，环境路径长短不改变结论
        let creates = by_action("create");
        assert_eq!(creates.len(), 1, "恰好一条 create 行：{rows:?}");
        assert_eq!(creates[0].result, "ok");
        assert_eq!(creates[0].session_id, "sid-audit-1");
        assert_eq!(
            creates[0].summary,
            crate::inject::normalize::summarize(
                &format!("create claude @ {}", dir),
                crate::inject::normalize::AUDIT_SUMMARY_CHARS
            ),
            "{rows:?}"
        );
        assert!(
            !creates[0].summary.contains("hi"),
            "create 行不得写首句原文：{rows:?}"
        );

        // ---- 失败链（未识别屏 → failed:unrecognized_screen，现场保留）----
        let state2 = create_state(
            std::sync::Arc::new(CreateTaskHub::stub()),
            FakeInjector::ok(),
            (0..16)
                .map(|_| vec!["某种未识别界面".to_string()])
                .collect(),
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state2, "dev-c6e2", "手机C6e2");
        // 落盘点（C6 评审 I2）：tempdir_in 自动唯一+自动清理
        let td2 = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let dir2 = td2.path().join("fail").to_string_lossy().to_string();
        let r = router(state2.clone())
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c6e2"),
                Some(&serde_json::json!({ "tool": "claude", "projectPath": dir2 }).to_string()),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let t = wait_terminal(state2.create_hub.as_ref(), 1);
        assert_eq!(t.phase, "failed");
        assert!(
            t.detail
                .as_deref()
                .unwrap_or_default()
                .contains("终端窗口保留供查看现场"),
            "失败不自动清场——detail 注明现场保留：{:?}",
            t.detail
        );
        let rows2 = audit_rows_of(&state2);
        let creates2: Vec<_> = rows2.iter().filter(|r| r.action == "create").collect();
        assert_eq!(creates2.len(), 1, "{rows2:?}");
        assert_eq!(
            creates2[0].result, "failed:unrecognized_screen",
            "{rows2:?}"
        );
        assert_eq!(creates2[0].session_id, "", "失败/物化前 create 行 sid 为空");
        assert!(
            !rows2.iter().any(|r| r.action == "dialog"),
            "未识别失败无 dialog 行：{rows2:?}"
        );
        assert!(
            !rows2.iter().any(|r| r.action == "send"),
            "失败链无 send 行（首句未注入）：{rows2:?}"
        );
    }

    /// ⑥ create-projects：archive 三条（7 天内 / 8 天前 / 非 ASCII）+ 快照活跃一条
    /// → 只含 7 天内与活跃项；同目录去重（快照尾斜杠形态 ∪ archive）、lastActiveAt
    /// 取新、tools 并集、activeTools 仅快照、lastActiveAt 降序。
    #[tokio::test]
    async fn create_projects_window_dedupe_and_sort() {
        let now = chrono::Utc::now();
        let iso =
            |d: chrono::Duration| (now - d).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        // 夹具路径按运行平台取合法形态（M1 过滤器按 std::env::consts::OS 校验——
        // posix 形态路径在 windows 上会以 bad_windows_form 被正确滤除，夹具须与
        // 平台一致才能测到窗口/去重语义本身）
        let pa: &str = if cfg!(windows) {
            r"E:\proj\pa"
        } else {
            "/tmp/pa"
        };
        let pb: &str = if cfg!(windows) {
            r"E:\proj\pb"
        } else {
            "/tmp/pb"
        };
        let pc: &str = if cfg!(windows) {
            r"E:\proj\pc"
        } else {
            "/tmp/pc"
        };
        let pz: &str = if cfg!(windows) {
            r"E:\proj\pz"
        } else {
            "/tmp/pz"
        };
        let archive = vec![
            crate::database::SessionArchiveRow {
                session_id: "a1".into(),
                dsh_instance_id: None,
                agent_type: "claude".into(),
                project_path: pa.into(),
                project_name: "pa".into(),
                title: None,
                last_status: "finished".into(),
                first_seen: iso(chrono::Duration::days(6)),
                last_seen: iso(chrono::Duration::days(2)),
                updated_at: iso(chrono::Duration::days(2)),
            },
            // 8 天前 → 出窗
            crate::database::SessionArchiveRow {
                session_id: "a2".into(),
                dsh_instance_id: None,
                agent_type: "codex".into(),
                project_path: pb.into(),
                project_name: "pb".into(),
                title: None,
                last_status: "finished".into(),
                first_seen: iso(chrono::Duration::days(9)),
                last_seen: iso(chrono::Duration::days(8)),
                updated_at: iso(chrono::Duration::days(8)),
            },
            // 非 ASCII 路径 → 过滤（v1 同规）
            crate::database::SessionArchiveRow {
                session_id: "a3".into(),
                dsh_instance_id: None,
                agent_type: "claude".into(),
                project_path: "E:\\项目".into(),
                project_name: "cjk".into(),
                title: None,
                last_status: "finished".into(),
                first_seen: iso(chrono::Duration::days(1)),
                last_seen: iso(chrono::Duration::days(1)),
                updated_at: iso(chrono::Duration::days(1)),
            },
            // 同目录另一工具（tools 并集来源）
            crate::database::SessionArchiveRow {
                session_id: "a5".into(),
                dsh_instance_id: None,
                agent_type: "codex".into(),
                project_path: pa.into(),
                project_name: "pa".into(),
                title: None,
                last_status: "finished".into(),
                first_seen: iso(chrono::Duration::days(6)),
                last_seen: iso(chrono::Duration::days(2)),
                updated_at: iso(chrono::Duration::days(2)),
            },
            // 次新目录（排序第二位）
            crate::database::SessionArchiveRow {
                session_id: "a4".into(),
                dsh_instance_id: None,
                agent_type: "kimi".into(),
                project_path: pc.into(),
                project_name: "pc".into(),
                title: None,
                last_status: "finished".into(),
                first_seen: iso(chrono::Duration::days(4)),
                last_seen: iso(chrono::Duration::days(3)),
                updated_at: iso(chrono::Duration::days(3)),
            },
        ];
        let mut live = inj_sess(
            "live-1",
            crate::session::AgentType::Claude,
            42,
            crate::session::SessionStatus::Waiting,
        );
        live.project_path = format!("{pa}/"); // 尾斜杠形态——归一后与 archive 同目录
        live.last_activity_at = iso(chrono::Duration::hours(1));

        let state = create_state(
            std::sync::Arc::new(CreateTaskHub::stub()),
            std::sync::Arc::new(crate::inject::engine::RealInjector),
            vec![],
            create_host_default(),
            vec![live],
            archive,
        );
        persist_named_device(&state, "dev-c6f", "手机C6f");
        let r = router(state)
            .oneshot(req(
                "GET",
                "/m/api/v1/create-projects",
                Some("mam_device=dev-c6f"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        let projects = v["projects"].as_array().expect("projects 数组");
        assert_eq!(
            projects.len(),
            2,
            "只含 7 天内与活跃项（pb 出窗、CJK 过滤）：{v}"
        );
        // 第一位 = pa：lastActiveAt 取新（快照 1h 前 > archive 2 天前）
        let pa_json = &projects[0];
        assert_eq!(pa_json["path"], pa, "去重展示形态取快照优先: {v}");
        assert_eq!(
            pa_json["lastActiveAt"],
            iso(chrono::Duration::hours(1)),
            "lastActiveAt = 最近活跃: {v}"
        );
        assert_eq!(
            pa_json["tools"],
            serde_json::json!(["claude", "codex"]),
            "tools = 快照 ∪ archive 工具并集: {v}"
        );
        assert_eq!(
            pa_json["activeTools"],
            serde_json::json!(["claude"]),
            "activeTools = 快照中该路径有活跃会话的工具: {v}"
        );
        // 第二位 = pc（3 天前归档，无活跃）
        let pc_json = &projects[1];
        assert_eq!(pc_json["path"], pc);
        assert_eq!(pc_json["tools"], serde_json::json!(["kimi"]));
        assert_eq!(pc_json["activeTools"], serde_json::json!([]));
        // days 窗生效：显式 days=1 → 只剩活跃快照项
        // （换新 state 避免与上一请求的断言耦合）
        let state2 = create_state(
            std::sync::Arc::new(CreateTaskHub::stub()),
            std::sync::Arc::new(crate::inject::engine::RealInjector),
            vec![],
            create_host_default(),
            vec![],
            vec![crate::database::SessionArchiveRow {
                session_id: "a9".into(),
                dsh_instance_id: None,
                agent_type: "claude".into(),
                project_path: pz.into(),
                project_name: "pz".into(),
                title: None,
                last_status: "finished".into(),
                first_seen: iso(chrono::Duration::days(2)),
                last_seen: iso(chrono::Duration::days(2)),
                updated_at: iso(chrono::Duration::days(2)),
            }],
        );
        persist_named_device(&state2, "dev-c6f2", "手机C6f2");
        let r = router(state2)
            .oneshot(req(
                "GET",
                "/m/api/v1/create-projects?days=1",
                Some("mam_device=dev-c6f2"),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["projects"].as_array().map(Vec::len),
            Some(0),
            "2 天前归档不出 1 天窗：{v}"
        );
    }

    // ==== 2026-10-08 子 agent 运行 chip：GET /m/api/v1/session-subagents（spec §5.2）====

    /// 假源装配：复制 test_state() 完整字面量（逐字段同值），仅 subagent_source
    /// 换成假源（仓内先例：inject/queue.rs 的 state()、server.rs 各用例组持有字面量）。
    /// claude 假源返回两条**故意倒序**的视图——端点必须按 spawnTs 升序输出、None 排尾。
    fn state_with_subagent_fakes() -> Arc<RemoteState> {
        let mut fakes: std::collections::HashMap<&'static str, Box<SubagentSourceFn>> =
            std::collections::HashMap::new();
        fakes.insert(
            "claude",
            Box::new(|_: &str, sid: &str, _i: Option<&str>| {
                vec![
                    crate::monitor::subagents::SubagentView {
                        id: format!("late-{sid}"),
                        name: "Plan".into(),
                        description: Some("设计新建会话两改动实现方案".into()),
                        spawn_ts: Some("2026-10-08T09:00:00.000+00:00".into()),
                        tokens: crate::monitor::subagents::TokenUsage {
                            input: 5124,
                            cache_read: 56448,
                            cache_creation: 0,
                            output: 9312,
                        },
                        status: crate::monitor::subagents::SubagentStatus::Running,
                        end_ts: None,
                    },
                    crate::monitor::subagents::SubagentView {
                        id: format!("early-{sid}"),
                        name: "Explore".into(),
                        description: None,
                        spawn_ts: None, // spawn 竞态：无时长
                        tokens: crate::monitor::subagents::TokenUsage::default(),
                        status: crate::monitor::subagents::SubagentStatus::Idle,
                        end_ts: Some("2026-10-08T08:59:00.000+00:00".into()),
                    },
                ]
            }),
        );
        Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: fakes,
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: vec![],
                total_count: 7,
                waiting_count: 0,
            }),
            fresh_session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: vec![],
                total_count: 7,
                waiting_count: 0,
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            create_hub: create_hub_stub(),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": { "name": "test-host", "platform": "macos", "version": "0.0.0-test" },
                    "enabledTools": ["claude"]
                })
            }),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: std::sync::Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            desktop_language: Default::default(),
            // 任务 8：OpenCode 原生交互中枢——测试禁用默认（惰性容器，零 IO；本组用例不触原生路由）
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
        })
    }

    /// 端点契约矩阵（spec §5.2/§7）：缺参 400 / 空白 400 / 未知工具空态 / 假源
    /// camelCase 载荷 / no-store 头 / spawnTs 升序（None 排尾）/ 无 cookie 403
    /// （gate 结构性覆盖）
    #[tokio::test]
    async fn session_subagents_contract_matrix() {
        let st = state_with_subagent_fakes();
        let app = crate::remote::server::router(st.clone());
        // 直插设备表返回 cookie，不走 /pair/pin（零 PIN 依赖）
        let cookie = paired_cookie(&st, "sub-chips-1");
        // ① 缺 agent_type → 400
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-subagents?session_id=s1",
                Some(&cookie),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        // ② 缺 session_id → 400
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-subagents?agent_type=claude",
                Some(&cookie),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        // ③ 空白参（%20）→ 400
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-subagents?agent_type=%20&session_id=s1",
                Some(&cookie),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        // ④ 未知工具 → 200 空态（端点是空态唯一权威）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-subagents?agent_type=zzz&session_id=s1",
                Some(&cookie),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(body_string(r).await, r#"{"subagents":[]}"#);
        // ⑤ 假源：camelCase 载荷 + spawnTs 升序（None 排尾）+ 四桶 + no-store
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-subagents?agent_type=claude&session_id=s1",
                Some(&cookie),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(
            r.headers().get("cache-control").unwrap(),
            "no-store",
            "门禁下私有数据禁中间层缓存"
        );
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        let arr = v["subagents"].as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["id"], "late-s1", "spawnTs 升序：有时戳在前");
        assert_eq!(arr[0]["name"], "Plan");
        assert_eq!(arr[0]["tokens"]["cacheRead"], 56448);
        assert_eq!(arr[0]["description"], "设计新建会话两改动实现方案");
        assert_eq!(arr[1]["id"], "early-s1", "无 spawnTs 排尾");
        assert_eq!(arr[1]["spawnTs"], serde_json::Value::Null);
        // ⑤b（观察台 §二）：全量名单——idle 也返回；status 小写单词；endTs camelCase
        assert_eq!(arr[0]["status"], "running", "活跃条目照常返回");
        assert_eq!(arr[0]["endTs"], serde_json::Value::Null);
        assert_eq!(
            arr[1]["status"], "idle",
            "终态条目不再被端点过滤（全量名单）"
        );
        assert_eq!(arr[1]["endTs"], "2026-10-08T08:59:00.000+00:00");
        // ⑥ 无 cookie → 403（gate 结构性覆盖）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-subagents?agent_type=claude&session_id=s1",
                None,
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 403);
    }

    // ==== 2026-10-09 观察台 T4：GET /m/api/v1/session-subagent-messages ====

    /// 假源装配（观察台 §三）：复制 state_with_subagent_fakes 完整字面量（逐字段
    /// 同值），subagent_source 置空缺省、subagent_message_source 换成入参假源
    /// （仓内「每用例组持有字面量」惯例同款）。
    fn state_with_subagent_msg_fakes(
        fakes: std::collections::HashMap<&'static str, Box<SubagentMessageSourceFn>>,
    ) -> Arc<RemoteState> {
        Arc::new(RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: fakes,
            capability_table: crate::inject::capability::new_table(),
            session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: vec![],
                total_count: 7,
                waiting_count: 0,
            }),
            fresh_session_source: Box::new(|| crate::session::SessionsResponse {
                sessions: vec![],
                total_count: 7,
                waiting_count: 0,
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            create_hub: create_hub_stub(),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": { "name": "test-host", "platform": "macos", "version": "0.0.0-test" },
                    "enabledTools": ["claude"]
                })
            }),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control: crate::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: std::sync::Arc::new(
                crate::services::dsh_control::production::dsh_auto_adapt_enabled,
            ),
            desktop_language: Default::default(),
            // 任务 8：OpenCode 原生交互中枢——测试禁用默认（惰性容器，零 IO；本组用例不触原生路由）
            opencode_native: Arc::new(crate::services::opencode_native::NativeHub::new(
                crate::remote::pairing::DeviceStore::memory(),
            )),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
        })
    }

    /// GET /session-subagent-messages 契约矩阵（观察台 §三）：缺参 400 / 穿越 400 /
    /// 未装配工具 supported:false / claude 假源消息形状 / no-store / 无 cookie 403
    #[tokio::test]
    async fn session_subagent_messages_contract_matrix() {
        let mut fakes: std::collections::HashMap<&'static str, Box<SubagentMessageSourceFn>> =
            std::collections::HashMap::new();
        fakes.insert(
            "claude",
            Box::new(
                |_sid: &str, _sub: &str, _limit: usize, _skip: usize, _i: Option<&str>| {
                    Ok(crate::remote::content::MessagesPage {
                        messages: vec![crate::remote::content::SessionMessage {
                            seq: 0,
                            role: "user".into(),
                            kind: "user".into(),
                            content: "设计新方案".into(),
                            ts: Some(1760000000000),
                            tool_name: None,
                            tool_args: None,
                            collapsed: false,
                            media: Vec::new(),
                            blocks: Vec::new(),
                        }],
                        truncated: false,
                        cwd: None,
                        older_before: None,
                        codex_saved_source: None,
                        dsh_model_summary: None,
                    })
                },
            ),
        );
        let st = state_with_subagent_msg_fakes(fakes);
        let app = crate::remote::server::router(st.clone());
        let cookie = paired_cookie(&st, "sub-det-1");
        // ① 缺 subagent_id → 400
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-subagent-messages?agent_type=claude&session_id=s1",
                Some(&cookie),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        // ② subagent_id 穿越 → 400（该 id 直接拼 subagents/agent-<id>.jsonl 文件名）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-subagent-messages?agent_type=claude&session_id=s1&subagent_id=..%2F..%2Fsecret",
                Some(&cookie),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        // ③ 未装配工具（opencode）→ 200 supported:false 空表（「暂不支持」是正常态）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-subagent-messages?agent_type=opencode&session_id=s1&subagent_id=x",
                Some(&cookie),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["supported"], false);
        assert_eq!(v["messages"].as_array().map(Vec::len), Some(0));
        // ④ claude 假源：消息形状 + supported:true + no-store
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-subagent-messages?agent_type=claude&session_id=s1&subagent_id=a1",
                Some(&cookie),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(r.headers().get("cache-control").unwrap(), "no-store");
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["supported"], true);
        assert_eq!(v["messages"][0]["kind"], "user");
        assert_eq!(v["messages"][0]["content"], "设计新方案");
        // ⑤ 无 cookie → 403（gate 结构性覆盖）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-subagent-messages?agent_type=claude&session_id=s1&subagent_id=a1",
                None,
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 403);
    }

    /// 子详情续页游标契约（2026-11-18 销项批，A06）：端点把 `before` 起始索引
    /// 透传进 SubagentMessageSourceFn 的 skip 位；`olderBefore` 键**仅真实存在
    /// 续页游标时在场**（与 session-messages 同一 Important-1 纪律：None 键
    /// 缺席，非游标面/最旧页不得出现 null）。假源持有 1001 条窗口，独立实现
    /// 起始索引窗口——本测锁定「端点 → 缝」的传参与键契约，窗口语义本身由
    /// content.rs / dsh_subagent_test.rs（真实读取面）锁定。
    #[tokio::test]
    async fn session_subagent_messages_cursor_matrix() {
        const TOTAL: usize = 1001;
        let seen: std::sync::Arc<std::sync::Mutex<Vec<usize>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut fakes: std::collections::HashMap<&'static str, Box<SubagentMessageSourceFn>> =
            std::collections::HashMap::new();
        let skips = seen.clone();
        fakes.insert(
            "dsh",
            Box::new(
                move |_sid: &str, _sub: &str, limit: usize, skip: usize, _i: Option<&str>| {
                    skips.lock().unwrap().push(skip);
                    // 起始索引窗口：[skip−limit, skip) ∩ [0, TOTAL)（与生产读取面同式）
                    let end = if skip == 0 { TOTAL } else { skip.min(TOTAL) };
                    let start = end.saturating_sub(limit);
                    let truncated = start > 0;
                    let messages = (start..end)
                        .map(|i| crate::remote::content::SessionMessage {
                            seq: (i - start) as i64,
                            role: "user".into(),
                            kind: "user".into(),
                            content: format!("m{i}"),
                            ts: None,
                            tool_name: None,
                            tool_args: None,
                            collapsed: false,
                            media: Vec::new(),
                            blocks: Vec::new(),
                        })
                        .collect::<Vec<_>>();
                    Ok(crate::remote::content::MessagesPage {
                        messages,
                        truncated,
                        cwd: None,
                        older_before: if truncated {
                            i64::try_from(start).ok()
                        } else {
                            None
                        },
                        codex_saved_source: None,
                        dsh_model_summary: None,
                    })
                },
            ) as Box<SubagentMessageSourceFn>,
        );
        // 非 DSH 面：truncated=true 但 older_before 恒 None → 键必须缺席
        fakes.insert(
            "claude",
            Box::new(
                |_sid: &str, _sub: &str, limit: usize, _skip: usize, _i: Option<&str>| {
                    Ok(crate::remote::content::MessagesPage {
                        messages: (0..limit)
                            .map(|i| crate::remote::content::SessionMessage {
                                seq: i as i64,
                                role: "user".into(),
                                kind: "user".into(),
                                content: format!("c{i}"),
                                ts: None,
                                tool_name: None,
                                tool_args: None,
                                collapsed: false,
                                media: Vec::new(),
                                blocks: Vec::new(),
                            })
                            .collect::<Vec<_>>(),
                        truncated: true,
                        cwd: None,
                        older_before: None,
                        codex_saved_source: None,
                        dsh_model_summary: None,
                    })
                },
            ) as Box<SubagentMessageSourceFn>,
        );
        let st = state_with_subagent_msg_fakes(fakes);
        let app = crate::remote::server::router(st.clone());
        let cookie = paired_cookie(&st, "sub-det-cur");
        let base = |query: &str| {
            format!("/m/api/v1/session-subagent-messages?agent_type=dsh&session_id=s1&subagent_id=a1&limit=1000{query}")
        };
        // ① 首页（无 before）：skip 透传 0、吃满 1000、truncated、游标在场
        let r = app
            .clone()
            .oneshot(req("GET", &base(""), Some(&cookie), None))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["messages"].as_array().map(Vec::len), Some(1000));
        assert_eq!(v["truncated"], serde_json::json!(true));
        assert_eq!(
            v["olderBefore"],
            serde_json::json!(1),
            "游标 = 本页最旧消息起始索引（1001 取尾 1000 → 1）"
        );
        // ② 续页（before=1）：skip 透传 1、余量 1 条、键缺席（到头即停）
        let r = app
            .clone()
            .oneshot(req("GET", &base("&before=1"), Some(&cookie), None))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["messages"].as_array().map(Vec::len), Some(1));
        assert_eq!(v["truncated"], serde_json::json!(false));
        assert!(
            v.get("olderBefore").is_none(),
            "最旧页不得出现 olderBefore 键（null 也算在场）"
        );
        // ③ 非数字 before → 静默缺省 0（与 session-messages 同款语义）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                &base("&before=not-a-number"),
                Some(&cookie),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        // ④ claude（游标不消费面）：truncated=true 但键缺席（null 泄漏即失败）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-subagent-messages?agent_type=claude&session_id=s1&subagent_id=a1&limit=2",
                Some(&cookie),
                None,
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["truncated"], serde_json::json!(true));
        assert!(
            v.get("olderBefore").is_none(),
            "非游标面不得出现 olderBefore 键: {}",
            v
        );
        // 传参核对：首页 0 → 续页 1 → 非数字 0
        let skips = seen.lock().unwrap();
        assert_eq!(skips.as_slice(), &[0, 1, 0], "before 必须逐请求透传进缝");
    }

    // ==== Task 3（2026-10-12 P0）：codex APP 止血门——三写入口 409 app_form_pending ====
    //
    // 根因：codex APP（ChatGPT 桌面 GUI）**无控制台**，模式/权限/问答写动作仍走 CLI
    // 终端键序通道 = 错误通道（真机实证 AttachConsole 0x80070006、屏读「零投递」、
    // 问答 aborted:select）。止血门 = 协议臂落地前的明确拒绝，判据单点 =
    // `api::codex_app_form`（tool=codex ∧ form=App）。**GET 类端点不受门**（读侧
    // 正常，用例 get_mode_and_menu_read_not_gated_for_app_form 钉住）；**CLI 形态
    // 零变化**（用例 codex_cli_mode_and_question_pass_through_unchanged 钉住）。

    /// 止血门夹具：N 个 codex 会话（指定进程形态）+ 缺省缝（无对话框/无屏读——与
    /// [`mode_guard_state`] 同口径）。`inj_sess` 缺省 Cli，形态在此覆写（守卫 id
    /// 立规：投递类用例各占唯一会话 id）。
    fn codex_form_state(
        injector: std::sync::Arc<dyn crate::inject::engine::Injector>,
        form: crate::session::ProcessForm,
        id_pid: &[(&str, u32)],
    ) -> Arc<RemoteState> {
        debug_assert!(
            !id_pid.is_empty(),
            "codex_form_state 需要至少一个会话（首项用于建造 state）"
        );
        let sessions: Vec<crate::session::Session> = id_pid
            .iter()
            .map(|&(sid, pid)| {
                let mut s = inj_sess(
                    sid,
                    crate::session::AgentType::Codex,
                    pid,
                    crate::session::SessionStatus::Waiting,
                );
                s.form = form;
                s
            })
            .collect();
        let (mut state, _) = mode_guard_state(
            injector,
            id_pid[0].0,
            crate::session::AgentType::Codex,
            id_pid[0].1,
            std::sync::Arc::new(|_, _| None),
        );
        let st = std::sync::Arc::get_mut(&mut state).expect("建造器返回独占引用");
        st.session_source = Box::new({
            let sessions = sessions.clone();
            move || crate::session::SessionsResponse {
                total_count: sessions.len(),
                waiting_count: 0,
                sessions: sessions.clone(),
            }
        });
        // 动作路径同源（Task 4）：镜像 session_source 的数据
        st.fresh_session_source = Box::new(move || crate::session::SessionsResponse {
            total_count: sessions.len(),
            waiting_count: 0,
            sessions: sessions.clone(),
        });
        state
    }

    /// ① 切档入口（session-mode/switch）：codex APP 会话 → 409 `app_form_pending` +
    /// reason 引导 + **零注入**（门在屏读与注入之前——键序对 APP 是错误通道）
    #[tokio::test]
    async fn mode_switch_rejects_codex_app_form_with_409() {
        let fake = FakeInjector::ok();
        let state = codex_form_state(
            fake.clone(),
            crate::session::ProcessForm::App,
            &[("sess_app_sw", 61)],
        );
        persist_named_device(&state, "mm", "测试设备");
        let r = router(state)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-mode/switch",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_app_sw","target":"plan","group":"mode"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 409);
        let body = body_string(r).await;
        assert!(body.contains("\"error\":\"app_form_pending\""), "{body}");
        assert!(
            body.contains("请在 APP 内操作"),
            "reason 走既有错误载荷形态（引导文案在场）：{body}"
        );
        assert!(
            fake.recorded().is_empty() && fake.recorded_keys().is_empty(),
            "止血门零注入（键序不进 APP 的错误通道）：{body}"
        );
    }

    /// ② 菜单入口（session-mode/menu，open 与 pick 两动作同门）：codex APP → 409
    /// `app_form_pending` + 零注入（门先于靶向守卫探测——APP 无屏可读）
    #[tokio::test]
    async fn mode_menu_rejects_codex_app_form_with_409() {
        let fake = FakeInjector::ok();
        let state = codex_form_state(
            fake.clone(),
            crate::session::ProcessForm::App,
            &[("sess_app_mn", 62)],
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state);
        for (payload, tag) in [
            (r#"{"sessionId":"sess_app_mn","action":"open"}"#, "open"),
            (
                r#"{"sessionId":"sess_app_mn","action":"pick","number":1}"#,
                "pick",
            ),
        ] {
            let r = app
                .clone()
                .oneshot(req(
                    "POST",
                    "/m/api/v1/session-mode/menu",
                    Some("mam_device=mm"),
                    Some(payload),
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 409, "{tag}");
            let body = body_string(r).await;
            assert!(
                body.contains("\"error\":\"app_form_pending\""),
                "{tag}: {body}"
            );
            assert!(body.contains("请在 APP 内操作"), "{tag}: {body}");
        }
        assert!(
            fake.recorded().is_empty() && fake.recorded_keys().is_empty(),
            "两动作均零注入"
        );
    }

    /// ③ 问答作答入口（session-question/answer）：问答在场 ∧ codex APP → 409
    /// `app_form_pending` + 零键序零文本（门在键序构造与阶段机之前）。
    ///
    /// **在场通道的申报（复评 M9）**：本用例的问答在场走**通道 A**（
    /// `question_wait::mark` + 载荷），而 codex APP 真机的问答在场是**通道 B**
    /// （消息尾部/屏读形态）。门位在一切通道判定与屏读**之前**（判据只看
    /// `form = App ∧ tool = codex`），故两通道的拒绝结论同源；但「零投递」的**证据面**
    /// 只覆盖通道 A——通道 B 下「门先于通道探测」这一条由门位的代码顺序与本用例的
    /// dialog 探针计数（见 `approve_rejects_codex_app_form_with_409`）间接保证，
    /// 未在通道 B 上单独取证。
    #[tokio::test]
    async fn question_answer_rejects_codex_app_form_with_409() {
        let fake = FakeInjector::ok();
        let state = codex_form_state(
            fake.clone(),
            crate::session::ProcessForm::App,
            &[("sess_app_qa", 63)],
        );
        state.store.with(|conn| {
            crate::database::dao::question_wait::mark(
                conn,
                "codex",
                "sess_app_qa",
                1_000,
                "等待回答",
                Some(Q_SINGLE_PAYLOAD),
            )
        });
        persist_named_device(&state, "mm", "测试设备");
        let r = router(state)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_app_qa","action":"select","index":0}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 409);
        let body = body_string(r).await;
        assert!(body.contains("\"error\":\"app_form_pending\""), "{body}");
        assert!(body.contains("请在 APP 内操作"), "{body}");
        assert!(
            fake.recorded().is_empty() && fake.recorded_keys().is_empty(),
            "零键序零文本（协议臂未落地前不出手）：{body}"
        );
    }

    /// ④ 审批入口（session-approve）：codex APP → 409 `app_form_pending` + **零注入 +
    /// 零屏读**。兄弟写路径同根因（codex 默认审批映射 approve→"y"/reject→"esc" 走
    /// **映射表直发键**，不读屏；见 api.rs 的 `approve_audit_action` 与门位注释）——
    /// 两 action 各一条：`dialog:N`（会走 dialog 选项解析 = 屏读路径）与 `approve`
    /// （走映射表 = 不读屏直接发键）。dialog 探针计数 0 即钉住「门在一切屏读与注入之前」
    /// （门若被挪到 dialog 解析之后，本断言立刻红）。
    #[tokio::test]
    async fn approve_rejects_codex_app_form_with_409() {
        let fake = FakeInjector::ok();
        let mut state = codex_form_state(
            fake.clone(),
            crate::session::ProcessForm::App,
            &[("sess_app_ap", 64)],
        );
        let probe_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = probe_calls.clone();
        std::sync::Arc::get_mut(&mut state)
            .expect("codex_form_state 返回独占引用")
            .dialog_probe = std::sync::Arc::new(move |_, _| {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            None
        });
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        for (oid, tag) in [
            ("dialog:1", "dialog 选项（屏读解析路径）"),
            ("approve", "映射键位（不读屏直发键）"),
        ] {
            let r = app
                .clone()
                .oneshot(req(
                    "POST",
                    "/m/api/v1/session-approve",
                    Some("mam_device=mm"),
                    Some(&format!(
                        r#"{{"sessionId":"sess_app_ap","optionId":"{oid}"}}"#
                    )),
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 409, "{tag}");
            let body = body_string(r).await;
            assert!(
                body.contains("\"error\":\"app_form_pending\""),
                "{tag}: {body}"
            );
            assert!(body.contains("请在 APP 内操作"), "{tag}: {body}");
        }
        assert_eq!(
            probe_calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "门先于屏读（dialog 探针零调用——APP 无屏可读，读屏还要先 attach 控制台）"
        );
        assert!(
            fake.recorded().is_empty()
                && fake.recorded_keys().is_empty()
                && fake.recorded_key_specs().is_empty(),
            "零投递（键序不进 APP 的错误通道；草稿注入/批量退格两条默认方法不在本桩的记录面，见 FakeInjector 盲区申报）"
        );
    }

    /// CLI 形态直通（「CLI 版固化」）：三入口对 form=Cli 的 codex 会话**零变化**——
    /// 不出现 `app_form_pending`，走既有 CLI 面。固化件的完整行为由既有用例钉死，
    /// 此处只断言「门不在 CLI 形态上」（不钉注入数——零投递闸移除后 CLI 直通面
    /// 的投递行为由既有用例管辖）。
    #[tokio::test]
    async fn codex_cli_mode_and_question_pass_through_unchanged() {
        let fake = FakeInjector::ok();
        let state = codex_form_state(
            fake.clone(),
            crate::session::ProcessForm::Cli,
            &[
                ("sess_cli_sw", 71),
                ("sess_cli_mn", 72),
                ("sess_cli_qa", 73),
            ],
        );
        state.store.with(|conn| {
            crate::database::dao::question_wait::mark(
                conn,
                "codex",
                "sess_cli_qa",
                1_000,
                "等待回答",
                Some(Q_SINGLE_PAYLOAD),
            )
        });
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state);
        // ① 切档：既有 CLI 面（M2：status 200 + 无 app_form_pending 标记）
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-mode/switch",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_cli_sw","target":"plan","group":"mode"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "CLI 直通（切档）：既有 CLI 面照常服务");
        let body = body_string(r).await;
        assert!(
            !body.contains("app_form_pending"),
            "CLI 直通（切档）：{body}"
        );
        // ② 菜单 open：非 409 门（既有失败面）
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-mode/menu",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_cli_mn","action":"open"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            200,
            "CLI 直通（菜单 open）：既有 CLI 面照常服务"
        );
        let body = body_string(r).await;
        assert!(
            !body.contains("app_form_pending"),
            "CLI 直通（菜单 open）：{body}"
        );
        // ③ 问答 select：既有 CLI 面（无 app_form_pending 标记即可）
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-question/answer",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_cli_qa","action":"select","index":0}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "CLI 直通（问答）：既有 CLI 面照常服务");
        let body = body_string(r).await;
        assert!(
            !body.contains("app_form_pending"),
            "CLI 直通（问答）：{body}"
        );
        // M2（复评补正）：**正向断言**——「响应里没有 app_form_pending」**不等于**
        // 「路还通」（别的校验码把 CLI 也一并拦下时，上面三条照样绿：负向断言只证
        // 「不是这道门」，不证「门后还有路」）。此处钉「FakeInjector 真被投递过至少
        // 一次」＝门外的投递路径确实通着（三入口各自的完整行为仍由各自用例管辖）。
        assert!(
            !fake.recorded_keys().is_empty() || !fake.recorded().is_empty(),
            "CLI 形态真投递（键序/文本至少一条落到注入器）：keys={:?} text={:?}",
            fake.recorded_keys(),
            fake.recorded()
        );
    }

    /// 兄弟路径（session-approve）的 CLI 形态直通：codex CLI 会话**零变化**——
    /// 200 key_sent + 映射键位照发（approve→"y"，`DEFAULT_MAPPINGS_JSON` 0.154.0
    /// 实机取证档；不是 409 也不是零投递）。I2 的负向用例
    /// `approve_rejects_codex_app_form_with_409` 与本节各钉一侧（门只拦 APP）。
    #[tokio::test]
    async fn approve_cli_codex_passes_through_unchanged() {
        let fake = FakeInjector::ok();
        let state = codex_form_state(
            fake.clone(),
            crate::session::ProcessForm::Cli,
            &[("sess_cli_ap", 74)],
        );
        persist_named_device(&state, "mm", "测试设备");
        let r = router(state)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_cli_ap","optionId":"approve"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "CLI 直通（审批）：既有 CLI 面照常服务");
        let body = body_string(r).await;
        assert!(
            !body.contains("app_form_pending"),
            "CLI 直通（审批）：{body}"
        );
        assert!(body.contains("\"status\":\"key_sent\""), "{body}");
        assert!(
            fake.recorded_keys().iter().any(|(_, k)| k == "y"),
            "codex 审批映射照发（approve→y）：{:?}",
            fake.recorded_keys()
        );
    }

    /// 审计如实：**四个写入口**（三写入口 + I2 并入的 `/session-approve`）的 409 各落
    /// 一行审计——action 沿用既有词（mode/mode/answer/approve）、
    /// result=`refused:app_form_pending`、行携带 session_id（「开发中」状态对账本可查）。
    #[tokio::test]
    async fn codex_app_rejections_are_audited() {
        let state = codex_form_state(
            FakeInjector::ok(),
            crate::session::ProcessForm::App,
            &[
                ("sess_aud_sw", 81),
                ("sess_aud_mn", 82),
                ("sess_aud_qa", 83),
                ("sess_aud_ap", 84),
            ],
        );
        state.store.with(|conn| {
            crate::database::dao::question_wait::mark(
                conn,
                "codex",
                "sess_aud_qa",
                1_000,
                "等待回答",
                Some(Q_SINGLE_PAYLOAD),
            )
        });
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let posts = [
            (
                "/m/api/v1/session-mode/switch",
                r#"{"sessionId":"sess_aud_sw","target":"plan","group":"mode"}"#,
            ),
            (
                "/m/api/v1/session-mode/menu",
                r#"{"sessionId":"sess_aud_mn","action":"open"}"#,
            ),
            (
                "/m/api/v1/session-question/answer",
                r#"{"sessionId":"sess_aud_qa","action":"select","index":0}"#,
            ),
            // I2：审批写路径（同根因兄弟入口）——action 走与成功臂同一个纯函数
            // approve_audit_action：approve → "approve"
            (
                "/m/api/v1/session-approve",
                r#"{"sessionId":"sess_aud_ap","optionId":"approve"}"#,
            ),
        ];
        for (uri, payload) in posts {
            let r = app
                .clone()
                .oneshot(req("POST", uri, Some("mam_device=mm"), Some(payload)))
                .await
                .unwrap();
            assert_eq!(r.status(), 409, "{uri}");
        }
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits.len(), 4, "四个写入口各落一行审计");
        // recent_conn 最新在前：投递序 sw(mode)→mn(mode)→qa(answer)→ap(approve)
        assert_eq!(audits[3].action, "mode", "切档审计 action 沿用既有词");
        assert_eq!(audits[2].action, "mode", "菜单审计 action 沿用既有词");
        assert_eq!(audits[1].action, "answer", "问答审计 action 沿用既有词");
        assert_eq!(audits[0].action, "approve", "审批审计 action 沿用既有词");
        for a in &audits {
            assert_eq!(a.result, "refused:app_form_pending", "result 标拒绝码");
            assert_eq!(a.agent_type, "codex");
        }
        assert_eq!(audits[3].session_id, "sess_aud_sw", "行携带 session_id");
        assert_eq!(audits[2].session_id, "sess_aud_mn", "行携带 session_id");
        assert_eq!(audits[1].session_id, "sess_aud_qa", "行携带 session_id");
        assert_eq!(audits[0].session_id, "sess_aud_ap", "行携带 session_id");
        // 内容列与成功臂同形：审批臂 content = optionId（拒绝行也记原始协议标识，
        // 落库进 summary 列——与既有成功行的写法一致）
        assert!(
            audits[0].summary.contains("approve"),
            "审批拒绝行 content=optionId：{}",
            audits[0].summary
        );
        // M4：模式拒绝行的摘要走与成功行**同一个** mode_audit_content——组词「模式」
        // + 档屏显标签「计划」（账本逐字对账口径；两臂各写一份格式化即在此红）
        assert_eq!(
            audits[3].summary, "切换模式至 计划",
            "拒绝行摘要与成功行同一格式化"
        );
        // M-a：菜单拒绝行（action=open）的摘要同样走 menu_audit_content——与 open 成功臂
        // 逐字同源（三处各写一份格式化即在此红）
        assert_eq!(
            audits[2].summary, "打开权限菜单（终端菜单单选）",
            "菜单拒绝行摘要与 open 成功臂同一格式化"
        );
    }

    /// GET 类端点不受门（「读侧不动」）：APP 会话的 GET /session-mode（结构+当前档）
    /// 与 GET /session-mode/menu（菜单读回）照常服务——止血门只拦写入口，读侧不是
    /// 409 也不是 `app_form_pending`。
    #[tokio::test]
    async fn get_mode_and_menu_read_not_gated_for_app_form() {
        let state = codex_form_state(
            FakeInjector::ok(),
            crate::session::ProcessForm::App,
            &[("sess_app_get", 91)],
        );
        // 带问答标记：GET /session-question 走真实载荷路径（available:true），
        // 不只是空载荷的 200——读侧对 APP 会话完整服务
        state.store.with(|conn| {
            crate::database::dao::question_wait::mark(
                conn,
                "codex",
                "sess_app_get",
                1_000,
                "等待回答",
                Some(Q_SINGLE_PAYLOAD),
            )
        });
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state);
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-mode?session_id=sess_app_get",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "GET /session-mode 读侧正常");
        let body = body_string(r).await;
        assert!(!body.contains("app_form_pending"), "{body}");
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-mode/menu?session_id=sess_app_get",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "GET /session-mode/menu 读侧正常");
        let body = body_string(r).await;
        assert!(!body.contains("app_form_pending"), "{body}");
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-question?session_id=sess_app_get",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "GET /session-question 读侧正常");
        let body = body_string(r).await;
        assert!(!body.contains("app_form_pending"), "{body}");
        assert!(
            body.contains("\"available\":true"),
            "问答载荷照常下发（读侧完整链路不受门）：{body}"
        );
    }

    // ==== 任务 5：测试宿主的合成 /events ====
    //
    // 只在 `uia-e2e` 特性下编译：合成源类型本身就是测试宿主专用。
    // 断言三件事：① /events 首帧带注入的合成快照；② emit 之后能收到
    // transition 帧；③ 断开连接后 /sessions 轮询仍能读回同一合成卡（原卡读回）。
    // 全程不调用 scan_bus（`ensure_fresh`），不触发真实会话扫描。

    #[cfg(all(windows, feature = "uia-e2e"))]
    fn synthetic_events_state() -> (
        Arc<RemoteState>,
        tokio::sync::broadcast::Sender<super::super::watcher::TransitionEvent>,
    ) {
        let state = crate::remote::e2e_host::synthetic_test_state();
        let (tx, _) = tokio::sync::broadcast::channel(64);
        (state, tx)
    }

    /// 激活 Windows UIA 候选作用域（恰好两条合成线程），供合成 `/events` 的
    /// Active scope 回归使用。与 `codex_uia_send` 测试共用同一把进程级环境锁，
    /// 避免并行用例看到对方的批准名单；Drop 时先还原环境、再释放锁。
    #[cfg(all(windows, feature = "uia-e2e"))]
    struct UiaScopeEnv {
        _lock: std::sync::MutexGuard<'static, ()>,
        root: tempfile::TempDir,
        previous_home: Option<std::ffi::OsString>,
        previous_send: Option<std::ffi::OsString>,
        previous_threads: Option<std::ffi::OsString>,
    }

    #[cfg(all(windows, feature = "uia-e2e"))]
    impl UiaScopeEnv {
        fn enabled(device: &str) -> Self {
            let lock = crate::remote::codex_uia_send::tests::CANDIDATE_ENV_LOCK
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let root = tempfile::tempdir().expect("创建隔离数据根");
            let tuvis = root.path().join(".tuvis");
            std::fs::create_dir(&tuvis).expect("创建候选数据目录");
            std::fs::write(tuvis.join("codex-uia-approved-device"), device)
                .expect("写本机批准设备");
            let previous_home = std::env::var_os("TUVIS_HOME");
            let previous_send = std::env::var_os("TUVIS_CODEX_UIA_SEND");
            let previous_threads = std::env::var_os("TUVIS_CODEX_UIA_THREADS");
            std::env::set_var("TUVIS_HOME", root.path());
            std::env::set_var("TUVIS_CODEX_UIA_SEND", "1");
            std::env::set_var(
                "TUVIS_CODEX_UIA_THREADS",
                format!(
                    "{},{}",
                    crate::remote::e2e_host::THREAD_A,
                    crate::remote::e2e_host::THREAD_B
                ),
            );
            Self {
                _lock: lock,
                root,
                previous_home,
                previous_send,
                previous_threads,
            }
        }
    }

    #[cfg(all(windows, feature = "uia-e2e"))]
    impl Drop for UiaScopeEnv {
        fn drop(&mut self) {
            for (key, previous) in [
                ("TUVIS_HOME", &self.previous_home),
                ("TUVIS_CODEX_UIA_SEND", &self.previous_send),
                ("TUVIS_CODEX_UIA_THREADS", &self.previous_threads),
            ] {
                match previous {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
            let _ = &self.root;
        }
    }

    /// 根因回归（Active UIA scope）：`blocks_attachment_upload()` 在候选开启时恒
    /// true，旧实现把整批合成 transition 一起滤掉。合成源只按候选会话范围过滤，
    /// 因此 Active 下首帧快照仍在、批准线程 A 的 transition 仍到达，范围外线程
    /// （即便已进入同一广播通道）零帧。
    #[cfg(all(windows, feature = "uia-e2e"))]
    #[tokio::test]
    async fn synthetic_events_active_uia_scope_forwards_approved_transition_only() {
        let env = UiaScopeEnv::enabled("ev");
        assert!(
            super::super::codex_uia_scope::blocks_attachment_upload(),
            "前置：候选 scope 已激活（旧实现正是被这条保护整批滤空）"
        );
        let (state, transitions) = synthetic_events_state();
        persist_named_device(&state, "ev", "测试设备");
        let source = SyntheticEventsSource::new(
            || {
                serde_json::json!({
                    "sessions": [{
                        "id": crate::remote::e2e_host::THREAD_A,
                        "agentType": "codex",
                        "projectName": "E2E Thread A",
                        "projectPath": "C:\\tmp\\tuvis-e2e-thread-a",
                        "status": "idle",
                        "lastActivityAt": "2026-12-03T00:00:00Z",
                        "pid": 1,
                        "cpuUsage": 0.0,
                        "activeSubagentCount": 0,
                        "form": "app",
                        "jumpSupported": false,
                        "unread": false
                    }],
                    "totalCount": 1,
                    "waitingCount": 0,
                    "version": 11
                })
            },
            {
                let transitions = transitions.clone();
                move || transitions.subscribe()
            },
        );
        let app = e2e_candidate_router(state, Some(source));
        // Active scope 下 gate 只认候选 cookie 名与本机批准设备。
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/events",
                Some("mam_uia_candidate_device=ev"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let mut body = r.into_body();
        let first = next_frame(&mut body).await;
        assert!(
            first.starts_with("event: snapshot\n")
                && first.contains("\"totalCount\":1")
                && first.contains("\"version\":11"),
            "Active scope 下首帧仍必须是合成快照: {first:?}"
        );
        // 范围外线程先入广播：若过滤失效，它会抢在 A 之前成为下一帧。
        transitions
            .send(super::super::watcher::TransitionEvent {
                session_id: "0e2e0000-0000-4000-8000-0000000000c3".into(),
                agent_type: "codex".into(),
                from: "idle".into(),
                to: "processing".into(),
                project_name: "Out Of Scope".into(),
                last_message: None,
                flap_from_subagent_activity: false,
                dsh_instance_id: None,
                ts: 2,
            })
            .unwrap();
        transitions
            .send(super::super::watcher::TransitionEvent {
                session_id: crate::remote::e2e_host::THREAD_A.into(),
                agent_type: "codex".into(),
                from: "idle".into(),
                to: "processing".into(),
                project_name: "E2E Thread A".into(),
                last_message: None,
                flap_from_subagent_activity: false,
                dsh_instance_id: None,
                ts: 3,
            })
            .unwrap();
        let second = tokio::time::timeout(std::time::Duration::from_secs(5), next_frame(&mut body))
            .await
            .expect("Active scope 下合成 transition 未在时限内到达（根因回归）");
        assert!(
            second.starts_with("event: transition\n"),
            "第二条必须是合成跃迁: {second:?}"
        );
        assert!(
            second.contains(&format!(
                "\"sessionId\":\"{}\"",
                crate::remote::e2e_host::THREAD_A
            )) && second.contains("\"agentType\":\"codex\"")
                && second.contains("\"to\":\"processing\""),
            "批准线程 A 的 transition 必须转发（sessionId/agentType 同帧）: {second:?}"
        );
        assert!(
            !second.contains("0e2e0000-0000-4000-8000-0000000000c3"),
            "范围外线程必须零帧（不能抢在 A 之前到达）: {second:?}"
        );
        drop(env);
    }

    #[cfg(all(windows, feature = "uia-e2e"))]
    #[tokio::test]
    async fn synthetic_events_serves_snapshot_then_transition_and_session_poll() {
        // 与 Active scope 回归串行：同一进程环境变量不能同时处于两套名单。
        let _env_lock = crate::remote::codex_uia_send::tests::CANDIDATE_ENV_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let (state, transitions) = synthetic_events_state();
        persist_named_device(&state, "ev", "测试设备");
        let source = SyntheticEventsSource::new(
            || {
                serde_json::json!({
                    "sessions": [{
                        "id": "0e2e0000-0000-4000-8000-0000000000a1",
                        "agentType": "codex",
                        "projectName": "E2E Thread A",
                        "projectPath": "C:\\tmp\\tuvis-e2e-thread-a",
                        "status": "idle",
                        "lastActivityAt": "2026-12-03T00:00:00Z",
                        "pid": 1,
                        "cpuUsage": 0.0,
                        "activeSubagentCount": 0,
                        "form": "app",
                        "jumpSupported": false,
                        "unread": false
                    }],
                    "totalCount": 1,
                    "waitingCount": 0,
                    "version": 7
                })
            },
            {
                let transitions = transitions.clone();
                move || transitions.subscribe()
            },
        );
        let app = e2e_candidate_router(state.clone(), Some(source));
        let r = app
            .clone()
            .oneshot(req("GET", "/m/api/v1/events", Some("mam_device=ev"), None))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(header(&r, "content-type"), "text/event-stream");
        let mut body = r.into_body();
        let first = next_frame(&mut body).await;
        assert!(
            first.starts_with("event: snapshot\n"),
            "首帧必须是合成快照: {first:?}"
        );
        assert!(
            first.contains("\"totalCount\":1") && first.contains("\"version\":7"),
            "首帧必须是注入的合成快照（不读 scan_bus）: {first:?}"
        );
        // emit 一条合成跃迁 → 收到 transition 帧。
        transitions
            .send(super::super::watcher::TransitionEvent {
                session_id: "0e2e0000-0000-4000-8000-0000000000a1".into(),
                agent_type: "codex".into(),
                from: "idle".into(),
                to: "processing".into(),
                project_name: "E2E Thread A".into(),
                last_message: None,
                flap_from_subagent_activity: false,
                dsh_instance_id: None,
                ts: 1,
            })
            .unwrap();
        let second = tokio::time::timeout(std::time::Duration::from_secs(5), next_frame(&mut body))
            .await
            .expect("合成 transition 未在时限内到达");
        assert!(
            second.starts_with("event: transition\n"),
            "第二条必须是合成跃迁: {second:?}"
        );
        assert!(
            second.contains("\"to\":\"processing\""),
            "跃迁载荷来自注入事件: {second:?}"
        );
        // 断开 SSE（drop body）后，同一合成卡经 /sessions 轮询仍能读回。
        drop(body);
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/sessions",
                Some("mam_device=ev"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(
            body.contains("E2E Thread A") && body.contains("0e2e0000-0000-4000-8000-0000000000a1"),
            "断开后轮询必须读到原卡: {body}"
        );
        let r = app.oneshot(req(
            "GET",
            "/m/api/v1/session-messages?agent_type=codex&session_id=0e2e0000-0000-4000-8000-0000000000a1",
            Some("mam_device=ev"),
            None,
        )).await.unwrap();
        assert_eq!(r.status(), 200);
        let messages = body_string(r).await;
        assert!(
            messages.contains("E2E A 问一") && messages.contains("E2E A 答二"),
            "必须读回原卡正式消息: {messages}"
        );
    }
}

/// 普通 Windows dev 原生投递整链（真 router + 真实临时账本 + 替身执行边界）。
///
/// 计划 `docs/engineering/plans/2026-12-10-codex-ordinary-dev-native-send.md`
/// Task 2 RED 起；模块内容自身再带 `windows/debug_assertions` 门。
#[cfg(all(test, windows, debug_assertions))]
#[path = "server/ordinary_dev_native_send_tests.rs"]
mod ordinary_dev_native_send_tests;

/// 普通形态证据装载与契约形状（2026-12-13 审查缺陷红灯组；独立模块，不触旧夹具文件）。
#[cfg(all(test, windows, debug_assertions))]
#[path = "server/ordinary_dev_native_send_evidence_tests.rs"]
mod ordinary_dev_native_send_evidence_tests;

/// 普通形态对账与过期票审查缺陷红灯组（2026-12-13 任务三；独立模块，不触旧夹具文件）。
#[cfg(all(test, windows, debug_assertions))]
#[path = "server/ordinary_dev_native_send_reconcile_tests.rs"]
mod ordinary_dev_native_send_reconcile_tests;

#[cfg(test)]
mod candidate_selfcheck_tests {
    use super::*;
    use sha2::{Digest, Sha256};

    // 断言失败时也关闭监听，避免异步任务继续持有端口。
    struct ServerTask(tokio::task::JoinHandle<()>);
    impl Drop for ServerTask {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    async fn check_asset(
        client: &reqwest::Client,
        base: &str,
        url: &str,
        path: &str,
        mobile: &serde_json::Map<String, serde_json::Value>,
        content_type: &str,
    ) -> Vec<u8> {
        let expected = mobile
            .get(path)
            .and_then(|value| value.as_str())
            .unwrap_or_else(|| panic!("manifest mobile 缺少 SHA-256: {path}"));
        let response = client
            .get(format!("{base}{url}"))
            .send()
            .await
            .expect("HTTP 请求失败");
        assert_eq!(response.status(), reqwest::StatusCode::OK, "{url}");
        let actual_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_owned();
        assert!(
            actual_type.contains(content_type),
            "{url} Content-Type={actual_type}"
        );
        let bytes = response.bytes().await.expect("读取 HTTP 正文失败").to_vec();
        assert!(!bytes.is_empty(), "{url} 返回空正文");
        let digest: String = Sha256::digest(&bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        println!(
            "SELF_CHECK_URL={base}{url} BYTES={} SHA256={digest}",
            bytes.len()
        );
        assert_eq!(
            digest,
            expected.to_ascii_lowercase(),
            "{url} SHA-256 不匹配 {path}"
        );
        bytes
    }

    #[tokio::test]
    #[ignore = "packaging selfcheck: run explicitly with TUVIS_UIA_CANDIDATE_MANIFEST"]
    async fn candidate_loopback_assets_match_manifest() {
        let manifest_path = std::env::var_os("TUVIS_UIA_CANDIDATE_MANIFEST")
            .expect("必须设置 TUVIS_UIA_CANDIDATE_MANIFEST 指向 artifact.json");
        let manifest: serde_json::Value = serde_json::from_slice(
            &std::fs::read(manifest_path).expect("无法读取候选 artifact.json"),
        )
        .expect("候选 artifact.json 不是有效 JSON");
        let mobile = manifest
            .get("mobile")
            .and_then(|value| value.as_object())
            .expect("候选 artifact.json 缺少 mobile 文件表");
        println!(
            "SELF_CHECK_BUILD_ID={} PROPOSED_PORT={}",
            manifest["buildId"], manifest["proposedPort"]
        );

        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("无法绑定回环临时端口");
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = router(tests::test_state())
            .route("/m", get(mobile_index))
            .fallback(static_fallback);
        let _server = ServerTask(tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .expect("回环服务失败");
        }));
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let html = check_asset(&client, &base, "/m", "mobile.html", mobile, "text/html").await;
        let html_text = std::str::from_utf8(&html).expect("mobile.html 不是 UTF-8");
        let references: Vec<&str> = html_text
            .split(['\"', '\''])
            .filter(|part| part.starts_with("/m/assets/"))
            .collect();
        let js = references
            .iter()
            .copied()
            .find(|url| url.ends_with(".js"))
            .expect("mobile.html 缺少 /m/assets/ 入口 JS 引用");
        let js_body = check_asset(&client, &base, js, &js[3..], mobile, "javascript").await;
        assert_ne!(html, js_body, "入口 JS 返回了 HTML fallback");
        let css = references
            .iter()
            .copied()
            .find(|url| url.ends_with(".css"))
            .expect("mobile.html 缺少 /m/assets/ CSS 引用");
        let css_body = check_asset(&client, &base, css, &css[3..], mobile, "text/css").await;
        assert_ne!(html, css_body, "CSS 返回了 HTML fallback");
    }
}

// ==== Task 1：普通监听拒绝 NQ 的现有防护不得回退 ====
#[cfg(all(windows, test))]
mod nq_task1_listener_tests {
    use super::*;

    const THREAD_A: &str = "01a17628-1111-7def-8123-000000000001";

    #[test]
    #[ignore = "子进程隔离运行：全局 NQ 运行态不得污染并行用例"]
    fn nq_task1_child_plain_listener_still_rejects_established_nq_runtime() {
        let _lock = crate::remote::codex_uia_send::tests::CANDIDATE_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let root = tempfile::tempdir().expect("隔离根");
        // 子进程从父测试进程继承环境：先清掉 UIA 开关，否则 serve() 会先命中
        // UIA 专用监听拒绝分支，测不到本用例要锁的 NQ 防护。
        let old_uia = std::env::var_os("TUVIS_CODEX_UIA_SEND");
        let old_uia_threads = std::env::var_os("TUVIS_CODEX_UIA_THREADS");
        std::env::remove_var("TUVIS_CODEX_UIA_SEND");
        std::env::remove_var("TUVIS_CODEX_UIA_THREADS");
        crate::remote::codex_native_queue_admission_tests::install_test_runtime(
            root.path().to_path_buf(),
            root.path(),
            THREAD_A,
        );
        let result = futures::executor::block_on(serve(
            "127.0.0.1",
            0,
            crate::remote::server::tests::test_state(),
        ));
        assert_eq!(
            result,
            Err("NQ_CANDIDATE_REQUIRES_DEDICATED_LISTENER".to_string()),
            "普通监听仍必须在绑定端口前拒绝 NQ"
        );
        super::super::codex_native_queue_identity::install_test_native_queue_runtime(None);
        match old_uia {
            Some(v) => std::env::set_var("TUVIS_CODEX_UIA_SEND", v),
            None => std::env::remove_var("TUVIS_CODEX_UIA_SEND"),
        }
        match old_uia_threads {
            Some(v) => std::env::set_var("TUVIS_CODEX_UIA_THREADS", v),
            None => std::env::remove_var("TUVIS_CODEX_UIA_THREADS"),
        }
    }

    /// 源码级锁：NQ 专用 listener 不启动通用 SessionWatcher；普通/UIA 路径不变。
    #[test]
    #[ignore = "子进程隔离运行：全局 NQ 运行态不得污染并行用例"]
    fn nq_task1_child_nq_candidate_listener_skips_generic_session_watcher() {
        let src = include_str!("server.rs");
        let nq_listener = src
            .find("fn serve_windows_native_queue_candidate_listener(")
            .expect("NQ 专用监听装配必须存在");
        let section = &src[nq_listener..nq_listener + 1_200];
        assert!(
            section.contains("codex_native_queue_identity::established().is_none()"),
            "NQ 监听必须先完成 A 源分流再决定是否启动 watcher"
        );
        assert!(
            section.contains("SessionWatcher::start()"),
            "普通路径的 watcher 装配必须保留"
        );
        assert!(
            src.contains("NQ_CANDIDATE_REQUIRES_DEDICATED_LISTENER"),
            "普通监听拒绝 NQ 的防护不得回退"
        );
    }

    // =====================================================================
    // M2 Task 5 · 专用 dev 缺口回归（缺口 2/3/4/5）
    // =====================================================================

    /// 缺口 2：专用 message_source **只走读者端口**。
    ///
    /// 端口缺席 ⇒ `Err`；且**不得**回落到父端 `read_formal_messages`（那会打开
    /// history 库）。这里用 `OPENED_FILES`/`CONTENT_QUERIED_FILES` 账本证明
    /// 「零库打开、零正文查询」。
    #[cfg(all(
        windows,
        debug_assertions,
        any(
            feature = "native-queue-phase1-candidate",
            feature = "native-queue-reader-tests",
            feature = "native-queue-e2e",
            feature = "windows-codex-dev-scope",
            test
        )
    ))]
    #[test]
    fn scoped_dev_message_source_requires_reader_port_and_never_opens_history() {
        use crate::remote::codex_native_queue_identity as identity;
        use crate::remote::codex_native_queue_reader::reader_client::install_test_reader_client;

        let thread = "3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5a60";
        let root = std::env::temp_dir().join(format!("tuvis-dev-msg-{}", std::process::id()));
        let codex_home = root.join(".codex");
        std::fs::create_dir_all(&codex_home).unwrap();
        let history = codex_home.join("thread_history_1.sqlite");
        std::fs::write(&history, b"").unwrap();
        let locator = crate::remote::codex_native_queue_identity::NativeQueueAppThreadLocator {
            data_root: root.clone(),
            codex_home: codex_home.clone(),
            thread_id: thread.to_string(),
            state_db: codex_home.join("state_5.sqlite"),
            history_db: history.clone(),
            rollout: None,
            state_id: (1, 1),
            history_id: None,
            rollout_id: None,
            source: String::new(),
            originator: None,
            session_meta_id: String::new(),
            session_meta_source: None,
        };
        // 本线程不注入读者端口 ⇒ `capture_reader_port()` 返回 None。
        install_test_reader_client(None);
        identity::reset_opened_files();
        identity::reset_content_queried_files();

        let state = scoped_dev_remote_state(
            crate::remote::pairing::DeviceStore::memory(),
            std::sync::Arc::new(locator),
            thread.to_string(),
            root.clone(),
        );
        // 错 A：直接拒绝，且零库打开。
        let wrong_thread = (state.message_source)("codex", "not-approved", 10);
        assert!(wrong_thread.is_err(), "非批准 A 必须拒绝");
        // 正确 A 但端口缺席：必须 Err，绝不回落到父端开库。
        let missing_port = (state.message_source)("codex", thread, 10);
        assert_eq!(
            missing_port.err().as_deref(),
            Some("codex_native_dev_reader_port_unavailable"),
            "端口缺席必须 Err 且明确拒绝（不回落父端读法）"
        );
        assert!(
            identity::opened_files().is_empty(),
            "端口缺席时不得打开任何资料文件：{:?}",
            identity::opened_files()
        );
        assert!(
            identity::content_queried_files().is_empty(),
            "端口缺席时不得做任何正文/SQLite 查询：{:?}",
            identity::content_queried_files()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 缺口 3：专用 gate 的 Cookie 身份**只认专用批准设备 + 专用库**。
    ///
    /// * 专用 Cookie 名 + 未批准设备 ⇒ 403 `codex_native_dev_device_pending_approval`；
    /// * 普通 `mam_device` Cookie（就算设备行有效）⇒ 403（不认领）；
    /// * 批准设备 ⇒ 通过。
    #[cfg(all(
        windows,
        debug_assertions,
        any(
            feature = "native-queue-phase1-candidate",
            feature = "native-queue-reader-tests",
            feature = "native-queue-e2e",
            feature = "windows-codex-dev-scope",
            test
        )
    ))]
    #[tokio::test]
    async fn scoped_dev_gate_only_accepts_dedicated_approved_device() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;

        let now = chrono::Utc::now().timestamp_millis();
        let store = crate::remote::pairing::DeviceStore::memory();
        for (id, ip) in [("approved-1", "10.0.0.1"), ("other-1", "10.0.0.2")] {
            store.with(|conn| {
                let device = crate::remote::pairing::NewDevice {
                    id: id.to_string(),
                    name: id.to_string(),
                    ua: format!("ua-{id}"),
                    origin_ip: ip.to_string(),
                    via: "lan".to_string(),
                    paired_at: now,
                };
                crate::remote::pairing::persist_device(conn, &device).unwrap();
            });
        }
        // 专用 state：独立 Store + A 专用源（本用例只走 /ping，不触发读源）。
        let root = std::env::temp_dir().join(format!("tuvis-dev-gate-{}", std::process::id()));
        let codex_home = root.join(".codex");
        std::fs::create_dir_all(&codex_home).unwrap();
        let locator =
            crate::remote::codex_native_queue_identity::NativeQueueAppThreadLocator {
                data_root: root.clone(),
                codex_home: codex_home.clone(),
                thread_id: "3f1c2a9b-8d4e-4c5e-9a6b-1e2d3c4b5a60".to_string(),
                state_db: codex_home.join("state_5.sqlite"),
                history_db: codex_home.join("thread_history_1.sqlite"),
                rollout: None,
                state_id: (1, 1),
                history_id: None,
                rollout_id: None,
                source: String::new(),
                originator: None,
                session_meta_id: String::new(),
                session_meta_source: None,
            };
        let state = scoped_dev_remote_state(
            store,
            std::sync::Arc::new(locator),
            "3f1c2a9b-8d4e-4c5e-9a6b-1e2d3c4b5a60".to_string(),
            root.clone(),
        );
        let scope = Arc::new(ScopedDevScope {
            device_cookie_name: "mam_nq_dev_device",
            approved_device: Some("approved-1".to_string()),
            approved_thread_id: "3f1c2a9b-8d4e-4c5e-9a6b-1e2d3c4b5a60".to_string(),
            scope_id: "scope".to_string(),
        });
        let router = Router::new()
            .route("/ping", axum::routing::get(|| async { "ok" }))
            .fallback(scoped_dev_closed)
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                scoped_dev_gate,
            ))
            .layer(axum::Extension(scope))
            .with_state(state.clone());

        // ① 普通 Cookie（设备行有效）⇒ 不认领 ⇒ 403。
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/ping")
                    .header("cookie", "mam_device=approved-1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "普通 Cookie 不得认领");

        // ② 专用 Cookie + 未批准设备 ⇒ 403 待批准。
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/ping")
                    .header("cookie", "mam_nq_dev_device=other-1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = http_body_util::BodyExt::collect(response.into_body())
            .await
            .unwrap()
            .to_bytes();
        assert!(
            String::from_utf8_lossy(&body).contains("codex_native_dev_device_pending_approval"),
            "未批准设备必须得到结构化待批准拒绝"
        );

        // ③ 专用 Cookie + 批准设备 + 走私普通 Cookie ⇒ 通过（走私身份被丢弃）。
        let response = router
            .oneshot(
                Request::builder()
                    .uri("/ping")
                    .header("cookie", "mam_nq_dev_device=approved-1; mam_device=other-1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 缺口 3（规范名映射）：专用 gate 通过后，下游 `device_identity` 只看到
    /// 批准设备；走私的普通 Cookie 不生效。
    #[cfg(all(
        windows,
        debug_assertions,
        any(
            feature = "native-queue-phase1-candidate",
            feature = "native-queue-reader-tests",
            feature = "native-queue-e2e",
            feature = "windows-codex-dev-scope",
            test
        )
    ))]
    #[test]
    fn scoped_dev_canonicalize_identity_drops_smuggled_cookie() {
        let mut req = axum::extract::Request::builder()
            .uri("/ping")
            .header("cookie", "mam_nq_dev_device=approved-1; mam_device=other-1")
            .body(axum::body::Body::empty())
            .unwrap();
        scoped_dev_canonicalize_identity(&mut req, "approved-1").unwrap();
        let cookies: Vec<&str> = req
            .headers()
            .get_all(axum::http::header::COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .collect();
        assert_eq!(cookies, vec!["mam_device=approved-1"], "只保留一个规范凭据");
        let headers = req.headers().clone();
        assert_eq!(
            crate::remote::gate::extract_device(&headers).as_deref(),
            Some("approved-1")
        );
    }

    /// 缺口 4：恢复失败必须**不发布 ready**（listening_addr 保持 None），
    /// 且预留 listener 被释放。
    #[cfg(all(
        windows,
        debug_assertions,
        any(
            feature = "native-queue-phase1-candidate",
            feature = "native-queue-reader-tests",
            feature = "native-queue-e2e",
            feature = "windows-codex-dev-scope",
            test
        )
    ))]
    #[tokio::test]
    async fn scoped_dev_recovery_failure_blocks_ready_and_releases_listener() {
        // 专用 Store 的库缺 codex 表 ⇒ recover 必然失败。
        let root = std::env::temp_dir().join(format!("tuvis-dev-recover-{}", std::process::id()));
        std::fs::create_dir_all(root.join(".tuvis")).unwrap();
        let db = root.join(".tuvis").join("tuvis.db");
        drop(rusqlite::Connection::open(&db).unwrap()); // 空库：无 codex_native_queue_actions 表
        let store = crate::remote::pairing::DeviceStore::Owned(Arc::new(Mutex::new(
            rusqlite::Connection::open(&db).unwrap(),
        )));
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        let services = ScopedDevServices {
            store,
            state: tests::test_state(),
            device_cookie_name: crate::remote::windows_codex_dev_runtime::DEVICE_COOKIE_NAME,
            approved_device: None,
            approved_thread_id: "3f1c2a9b-8d4e-4c5e-9a6b-1e2d3c4b5a60".to_string(),
            scope_id: "scope".to_string(),
            listener: Mutex::new(Some(listener)),
            port: 19431,
        };
        *WINDOWS_CODEX_NATIVE_DEV_LISTENER
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        let recovered = services.recover_pending_actions();
        assert!(recovered.is_err(), "缺表的专用库必须恢复失败");
        assert!(
            services
                .listener
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none(),
            "恢复失败必须释放预留 listener"
        );
        assert_eq!(
            windows_codex_native_dev_listening_addr(),
            None,
            "恢复失败不得发布 ready（listening_addr 必须为 None）"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 缺口 5：Store 预检**先于任何建表/迁移**。
    ///
    /// * DB 文件不存在 ⇒ 拒绝且**不创建**文件（旧实现会 create_dir_all + open 建库）；
    /// * 文件身份与 permit 不符 ⇒ 拒绝，且库 schema 保持原样（无 settings 表）。
    #[cfg(all(
        windows,
        debug_assertions,
        any(
            feature = "native-queue-phase1-candidate",
            feature = "native-queue-reader-tests",
            feature = "native-queue-e2e",
            feature = "windows-codex-dev-scope",
            test
        )
    ))]
    #[test]
    fn scoped_dev_store_preflight_precedes_schema_creation() {
        let root = std::env::temp_dir().join(format!("tuvis-dev-store-{}", std::process::id()));
        let state_dir = root.join(".tuvis");
        std::fs::create_dir_all(&state_dir).unwrap();
        let db = state_dir.join("tuvis.db");
        // ① 文件不存在 ⇒ 拒绝，且不创建文件。
        let missing = open_scoped_dev_store(&db, &root, Some((1, 1)));
        assert_eq!(missing.err().as_deref(), Some("codex_native_dev_store_missing"));
        assert!(!db.exists(), "预检失败不得凭空创建库文件");

        // ② 建立一个**空库**（无任何业务表），用错误身份调用 ⇒ 拒绝，且库不被建表。
        drop(rusqlite::Connection::open(&db).unwrap());
        let err = open_scoped_dev_store(&db, &root, Some((999, 999))).err();
        assert_eq!(err.as_deref(), Some("codex_native_dev_store_identity_mismatch"));
        let conn = rusqlite::Connection::open(&db).unwrap();
        let has_settings: bool = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='settings'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| count > 0)
            .unwrap();
        assert!(!has_settings, "身份不符的失败路径不得留下已迁移的库");

        // ③ 身份正确但库在**另一个根**下（未绑定专用根）⇒ 拒绝，且不建表。
        let other_root =
            std::env::temp_dir().join(format!("tuvis-dev-store-other-{}", std::process::id()));
        std::fs::create_dir_all(other_root.join(".tuvis")).unwrap();
        let foreign_db = other_root.join(".tuvis").join("tuvis.db");
        drop(rusqlite::Connection::open(&foreign_db).unwrap());
        let foreign_identity = scoped_dev_file_identity(&foreign_db).expect("磁盘库必须有身份");
        let err = open_scoped_dev_store(&foreign_db, &root, Some(foreign_identity)).err();
        assert_eq!(err.as_deref(), Some("codex_native_dev_store_root_mismatch"));
        let foreign_conn = rusqlite::Connection::open(&foreign_db).unwrap();
        let foreign_has_settings: bool = foreign_conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='settings'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| count > 0)
            .unwrap();
        assert!(!foreign_has_settings, "根不符的失败路径不得留下已迁移的库");
        drop(conn);
        drop(foreign_conn);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&other_root);
    }

}
