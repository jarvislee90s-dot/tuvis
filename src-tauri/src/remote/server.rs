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
use std::sync::Arc;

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

/// /m 入口（配对页/看板壳）。产物文件是 mobile.html（见 MOBILE_ENTRY 注释）
async fn mobile_index() -> Response {
    entry_response()
}

/// 活跃连接句柄表（clippy::type_complexity 门禁适配：复杂类型抽别名，语义同原稿内联形）
type DeviceConns = std::collections::HashMap<String, Vec<(u64, tokio::sync::oneshot::Sender<()>)>>;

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
/// [`ConfirmProbeFn`] 先例）：参数 = None（全删）| Some(身份条件)。
///
/// **I6（2026-12-02）**：参数从裸 `session_id` 收宽为
/// [`crate::database::ArchiveDeleteTarget`]——删除必须复现用户看到且仍匹配的身份
/// （session_id + agent_type + 可选 project_path）。核验与删除在 DAO 内是同一
/// 语句；`agent_type` 可被 `register_sessions_conn` 原地 UPDATE 改变，裸 id 删除
/// 会误删「已被另一工具替换的新行」。
pub type ArchiveDeleteFn =
    dyn Fn(Option<&crate::database::ArchiveDeleteTarget>) -> usize + Send + Sync;

/// 未读已读缝类型（体验批二修订，clippy type_complexity 收敛别名，对齐
/// [`ArchiveDeleteFn`] 先例）：参数 = (tool_id, session_id)，与桌面端「叉」
/// 共用 dao::unread::mark_read。
pub type UnreadMarkReadFn = dyn Fn(&str, &str) + Send + Sync;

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

/// **C05 / R08**：起窗前「该 (tool, dir) 下已存在的会话 id」快照缝。
///
/// 用途：物化归属排除「本次创建开始之前就已经存在」的旧会话。旧实现只靠
/// 「目录 + mtime>since + 首句尾戳」，同目录的旧会话 A 只要在请求开始后有
/// mtime 更新（例如它仍在运行、继续写日志），就会被误认成本次物化结果。
///
/// `Err(reason)` = 已存在但读不出来（fail-closed：调用方不得进入 `done` 判定）；
/// `Ok(empty)` = 该目录/库尚不存在（新装工具的正常情形，不是错误）。
pub type CreateBaselineFn =
    dyn Fn(&str, &str) -> Result<std::collections::HashSet<String>, String> + Send + Sync;

/// **C-8**：锚定结果 = pid + 本次 launch 与目标进程之间**已复核的关联来源**。
/// `launch_attribution = None` 表示只是找到了一个候选（目录/最新 PID/同名等），
/// **不是**归属证明——管线必须在发任何键/正文之前 fail-closed。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatePidAnchor {
    pub pid: u32,
    /// 已证实的关联来源（当前生产唯一取值 = `launch_marker_env`）。
    pub launch_attribution: Option<&'static str>,
}

/// TUI pid 锚定缝类型（C6/C-8）：参数 = (tool, 目标目录, **本次 launch 唯一标记**)。
/// 生产 = `create::find_tui_pid_attributed`（30s 轮询，且只在目标进程环境复核到同一
/// 标记时才认定归属）；测试注入即时 Ok(pid)/Err 假体——真实轮询含 1.2s 步距睡眠，
/// 不缝则全链端点测试必烧 30s。
///
/// **C-8**：缝签名带 launch 标记是刻意的——任何实现都只能拿到「本次启动的标记」，
/// 没有标记就无法证明归属；旧的无标记 `find_tui_pid` 只保留给实机探针/兼容调用，
/// 不接入生产管线。
pub type CreatePidFindFn =
    dyn Fn(&str, &std::path::Path, &str) -> Result<CreatePidAnchor, String> + Send + Sync;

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
    /// R08：数字 taskId 只是游标，必须同时匹配原请求与工具才可被查询认领。
    pub request_id: Option<String>,
    pub tool: Option<String>,
    pub project_path: Option<String>,
    /// **C-8**：已证实的启动归属来源（当前唯一来源 = `launch_marker_env`：目标
    /// 进程环境复核到本次 launch 唯一标记）。`None` = 未能证明归属——必须如实
    /// 呈现为「待核对」，不得当作成功或自动跳转依据。
    pub launch_attribution: Option<String>,
    /// true = 可能已起窗/写首句但结果未被权威确认，禁止普通重试。
    pub uncertain: bool,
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
/// C05：启动实例 → 宿主会话的已证实归属缝类型（生产恒 None；测试可注入）。
type CreateLaunchAttributionFn = dyn Fn(&str, &str, &str) -> Option<String> + Send + Sync;

pub struct CreateTaskHub {
    /// 任务账本：task_id → 共享态（锁自愈取锁——毒锁不连坐）
    pub tasks: std::sync::Mutex<std::collections::HashMap<u64, CreateTaskShared>>,
    /// 任务 id 自增（fetch_add + 1，从 1 起）
    pub next_id: std::sync::atomic::AtomicU64,
    /// 物化发现缝（生产 = discover_new_session + 真实家目录；测试 = tempdir/脚本假体）
    pub discoverer: Box<CreateDiscoverFn>,
    /// **C05 / R08**：起窗前既有会话快照（生产 = 真实数据根扫描；测试缺省空集）
    pub baseline_sessions: Box<CreateBaselineFn>,
    /// **C05**：启动实例 → 宿主会话的**已证实归属**缝。
    ///
    /// 生产在真实启动令牌机制落地前恒 `None`（目录/首句/唯一候选只作线索，
    /// 不作绑定）；测试注入 `request_id → sid` 假体以覆盖「已证实正例」。
    pub launch_attribution: Box<CreateLaunchAttributionFn>,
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
            baseline_sessions: Box::new(|tool, dir| {
                let Some(home) = dirs::home_dir() else {
                    return Err("home_dir_unavailable".to_string());
                };
                // C-7：生产基线唯一入口——严格完整性（坏库/坏行/不可读子目录 →
                // Err → 调用方零起窗、零处置键、零正文），不再经容错发现器把
                // 读失败吞成空集。
                crate::inject::create_discover::snapshot_existing_session_ids_for_home(
                    tool, &home, dir,
                )
            }),
            // 真实启动归属 = 本次 spawn 写入目标进程环境的唯一标记（C-8）：
            // 目录/最新 PID/同名/同首句都不充分，只有标记复核通过才算证明。
            // 读不到环境（权限/平台）→ 超时未证明，调用方不注入。
            //
            // **C05 SID 归属未交付（2026-12-04 T07 审计）**：这里的返回值是
            // 「启动实例 → 宿主会话 SID」的**完成臂**归属证明。当前生产没有任何
            // 可在现行契约内验证 SID 归属的通道（`discover_new_session(tool, root,
            // since, dir)` 不带 pid，目录 + 尾戳 + 唯一候选都只是线索），因此
            // 恒 `None`：物化候选一律停在「待核对」，**自动完成未交付**，安全
            // 降级（零处置键/零正文之外不冒充成功）是本轮可验收口径。不得用
            // 猜测规则、首句令牌或通用强制 Hook 补位；将来要有可验证的 SID 归属
            // 证据源时才替换本闭包。
            launch_attribution: Box::new(|_, _, _| None),
            pid_finder: Box::new(|tool, dir, launch_marker| {
                crate::inject::create::find_tui_pid_attributed(
                    tool,
                    dir,
                    std::time::Duration::from_secs(30),
                    launch_marker,
                )
                .map(|pid| CreatePidAnchor {
                    pid,
                    launch_attribution: Some(crate::inject::create::LAUNCH_ATTRIBUTION_MARKER_ENV),
                })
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
            // 测试缺省：空基线（既有用例的发现缝自带完整候选集）。
            baseline_sessions: Box::new(|_, _| Ok(std::collections::HashSet::new())),
            // 测试缺省：无已验证归属（需要「已证实正例」的用例自行覆盖）。
            launch_attribution: Box::new(|_, _, _| None),
            // 测试桩模拟「带 launch 标记的成功锚定」（生产路径的同形产物）。
            // **这不证明生产实现有归因**——生产覆盖见 `production()` 与报告；
            // 需要「未证明 → 不注入」的用例自行把本桩覆写为 None。
            pid_finder: Box::new(|_, _, _| {
                Ok(CreatePidAnchor {
                    pid: 4242,
                    launch_attribution: Some(crate::inject::create::LAUNCH_ATTRIBUTION_MARKER_ENV),
                })
            }),
            tool_probe: Box::new(|_| true),
            pacer: Box::new(|_| {}),
            evidence_dir: Box::new(|| None),
        }
    }

    /// 单飞占位（原子）：无在飞任务时登记新任务并返回 id；有在飞（phase ≠
    /// done/failed）→ None。终态任务保留在账本（可查、不占额度）。
    pub fn reserve(&self) -> Option<u64> {
        self.reserve_for(None, None, None)
    }

    /// 带原请求身份的单飞占位；旧测试/旧客户端经 [`reserve`] 保持原调用面。
    pub fn reserve_for(
        &self,
        request_id: Option<String>,
        tool: Option<String>,
        project_path: Option<String>,
    ) -> Option<u64> {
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
                request_id,
                tool,
                project_path,
                launch_attribution: None,
                uncertain: false,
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
    dyn Fn(&str, &str) -> Vec<crate::monitor::subagents::SubagentView> + Send + Sync;

/// 子 agent 详情源注入缝（观察台 §三）：键 = agent_type；闭包 (session_id,
/// subagent_id, limit) → MessagesPage。生产仅 claude；未装配 → 端点回
/// supported:false（其余工具转写格式未普查，spec §三.6 如实申报——清单照常）。
pub type SubagentMessageSourceFn =
    dyn Fn(&str, &str, usize) -> Result<crate::remote::content::MessagesPage, String> + Send + Sync;

/// 动作路径快照读注入缝（R03 修复轮 3 / Blocker 1）：**一次调用**返回数据与全部
/// 决策元数据（[`crate::adapter::scan_bus::FreshSnapshot`]）。生产实现 = 一次
/// `scan_bus::ensure_fresh(2s, 3s)`；测试注入假源（零真实扫描）。
///
/// 为什么不能拆成两个缝（数据一个、健康度一个）：那样两次读取可能拿到**不同**的
/// 快照（超时降级 vs 已发布的健康快照），降级门就会被健康快照骗过——这正是修复轮 2
/// 的缺陷形态。
pub type FreshSessionSnapshotFn = dyn Fn() -> crate::adapter::scan_bus::FreshSnapshot + Send + Sync;

pub struct RemoteState {
    /// 会话数据源（P8 同源）：生产 = scan_bus::current_or_scan（读共享快照）；
    /// 测试注入。**显示路径**用本缝（不触发补扫，陈旧上限 = 扫描档位）
    pub session_source: Box<dyn Fn() -> crate::session::SessionsResponse + Send + Sync>,
    /// 动作路径专用：保证快照新鲜（显示路径仍用 session_source 读旧快照）。
    /// 生产 = scan_bus::ensure_fresh（龄超 2s 补扫并等待，上限 3s；超时降级用现有
    /// 快照并告警）。发送/中断/问答/恢复/会话定位等**会写终端**的端点和注入队列
    /// 只消费本缝——绝不拿陈旧快照定位会话后动手。
    ///
    /// **R03 修复轮 3（Blocker 1）**：一次调用同时给出 `data / epoch / degraded /
    /// scanned_at`（[`FreshSessionSnapshotFn`]）。自动接力的降级门必须从**这一份**
    /// 判，不得再读 `scan_bus::snapshot()`（那是另一份已发布快照，超时降级时多半
    /// 是健康的 → 门形同虚设）。`fresh_session_source()` 方法在它之上取 `.data`，
    /// 给所有只关心会话数据的既有消费方。
    pub fresh_session_snapshot: Box<FreshSessionSnapshotFn>,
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
    /// **确认链严格读源缝**（B2.3 复审 Critical 1）：与 `message_source` 同参数，
    /// 但**读失败必须返回 Err**（生产 = `content::read_session_messages_strict`）——
    /// 确认链不得复用展示层的「I/O 错误吞成空页」降级，否则读失败会被当成
    /// 「没有新消息」甚至据此确认。展示层继续用 `message_source`。
    pub confirm_source: Box<super::content::MessageSourceFn>,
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
    pub now_source: Box<dyn Fn() -> i64 + Send + Sync>,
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
    /// **桌面当前语言内存源**（三终端语言自适应 C-3，2026-10-22）：真值来自前端
    /// 推送（tauri 命令 `set_desktop_language`，启动初始化后 + 每次切换触发），
    /// Rust **只存不判**；消费方 = `api::host` 的 C-4 下发。`None` = 未知态
    /// （未推送），下发如实给 null。Clone 共享内部态；测试各自独立实例防互踩
    /// （capability_table 同款纪律）。
    pub desktop_language: super::language::LanguageSource,
}

impl RemoteState {
    /// 动作路径的**会话数据**读（既有消费方通用入口）：内部调一次
    /// `fresh_session_snapshot` 并取 `.data`。
    ///
    /// **纪律（R03 修复轮 3 / Blocker 1）**：需要健康度/纪元的调用方（注入队列自动
    /// 接力的降级门）**必须直接调 `fresh_session_snapshot` 拿同一份**，不得用本方法
    /// 取数据后再去读 `scan_bus::snapshot()`——那是另一份快照，超时降级时会被健康
    /// 快照掩盖。
    pub fn fresh_session_source(&self) -> crate::session::SessionsResponse {
        (self.fresh_session_snapshot)().data
    }
}

/// API 子路由：业务端点 + /pair/pin + 内层 fallback（未知 API 路径直接 403）+ gate 内层 layer。
/// 注意：gate 在 `with_state` 之前 `layer`，故它包裹的是**本子路由已注册的全部端点与 fallback**；
/// 之后 Task 7 从外部追加的静态路由不在本子路由内，天然不过闸（结构隔离，非顺序巧合）。
fn api_router(state: Arc<RemoteState>) -> Router<Arc<RemoteState>> {
    Router::new()
        .route("/sessions", get(api::sessions))
        .route("/host", get(api::host))
        // /device-language（三终端语言自适应 C-5，2026-10-22）：远程端手动语言
        // 切换写账（仅已配对会话可调——本子路由整体过 gate，全局约束 4）
        .route("/device-language", post(api::device_language))
        // /ui-config（2026-10-05 UI 改版）：远程端外观配置下发（settings KV 只读缝；
        // PIN 门禁内层 gate 结构性覆盖——新端点不需要各自鉴权代码）
        .route("/ui-config", get(api::ui_config).put(api::save_ui_config))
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
        // C07：原 ID 只读核对（GET，纯读，无派发/无桥/无续期）。
        .route(
            "/zcode/local-queue/operations/guarded",
            get(super::zcode::guarded_original_enqueue),
        )
        .route(
            "/zcode/actions/verify/guarded",
            get(super::zcode::guarded_original_action),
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
        .route("/channel", get(api::channel_info))
        // /events（M3 Task 6）：SSE 长连接，gate 由本子路由的 layer 结构性覆盖
        // （与其余端点同一内层 gate，不需要额外 middleware）
        .route("/events", get(api::events))
        // /session-messages（M3 Task 7）：单会话内容读取（C2 后端，八工具统一出口）
        .route("/session-messages", get(api::session_messages))
        .route(
            "/session-messages/guarded",
            get(api::guarded_session_messages),
        )
        // /session-files（M3 Task 8）：会话涉及的文件路径表（链接化数据源）
        .route("/session-files", get(api::session_files))
        .route("/session-files/guarded", get(api::guarded_session_files))
        // /session-subagents（2026-10-08 子 agent chip，spec §5.2）：会话运行中子
        // agent 视图（四工具 source 注入缝；PIN 门禁内层 gate 结构性覆盖——新端点
        // 不需要各自鉴权代码；空态唯一权威）
        .route("/session-subagents", get(api::session_subagents))
        // /session-subagent-messages（2026-10-09 观察台 §三）：子 agent 执行过程
        // 详情（claude 复用消息映射；其余工具 supported=false 如实申报）
        .route(
            "/session-subagent-messages",
            get(api::session_subagent_messages),
        )
        // /file（M3 Task 8）：会话 cwd 内安全文件读取（预览）
        .route("/file", get(api::read_file))
        // M7 Task 6：注入三端点（PIN 门禁内层 gate 结构性覆盖——新端点不需要各自
        // 鉴权代码；session-send 直发/入队 + send-info 可用性 + queue 视图/插队/撤回）
        .route("/session-send", post(api::session_send))
        .route("/session-send/guarded", post(api::session_send))
        .route("/session-send-info", get(api::session_send_info))
        .route("/session-queue", get(api::session_queue))
        .route("/session-queue/guarded", get(api::guarded_session_queue))
        .route("/session-queue/jump", post(api::session_queue_jump))
        .route("/session-queue/retract", post(api::session_queue_retract))
        .route("/session-queue/jump/guarded", post(api::session_queue_jump))
        .route(
            "/session-queue/retract/guarded",
            post(api::session_queue_retract),
        )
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
        // axum 默认 2MB；超限时 handler 先按 Content-Length 预检给结构化 413）
        .route(
            "/session-attachment",
            post(api::session_attachment).layer(axum::extract::DefaultBodyLimit::max(
                crate::remote::attachments::MAX_ATTACHMENT_BYTES,
            )),
        )
        // M6R–M9R Task 11：一键 resume 端点（R5，PIN 门禁内层 gate 结构性覆盖，
        // 新端点不需要各自鉴权代码；spawn 缝注入使测试零真开窗）
        .route("/session-open", post(api::session_open))
        .route("/session-open/guarded", post(api::session_open))
        // C6 远程新建会话（spec §3/§5）：起窗 + 弹窗处置 + 首句注入 + 物化确认的
        // 异步任务三端点（PIN 门禁内层 gate 结构性覆盖，新端点不需要各自鉴权代码；
        // 任务簿内存态 + 全局单飞 + 审计三类行 create|dialog|send）
        .route("/session-create", post(api::session_create))
        .route("/session-create/guarded", post(api::session_create))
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
        .route("/session-close/guarded", post(api::session_close))
        .route("/session-hide/guarded", post(api::session_hide))
        .route("/session-unhide/guarded", post(api::session_unhide))
        .route(
            "/sessions-archived/guarded",
            axum::routing::delete(api::sessions_archived_delete),
        )
        // M5 A3：访问密码端点——密码制唯一换 cookie 入口（gate 放行名单同步收口为
        // /pair/pin 精确相等；旧 /pair 直通与 /pair/* 审批路由已删除，未知路径落
        // 内层 fallback 403）
        .route("/pair/pin", post(api::pair_pin))
        // 内层 fallback：nest 前缀下的未知/多余路径不得裸奔——没有它，
        // `/m/api/v1/nope` 会落到外层 fallback（Task 7 的静态兜底 → 200 静态内容），
        // 绕开"所有 /m/api/* 过 gate（403）"这条安全不变量（评审实测确认）
        .fallback(|| async { axum::http::StatusCode::FORBIDDEN })
        .layer(middleware::from_fn_with_state(
            state.clone(),
            super::gate::gate,
        ))
}

/// 组装路由：gate 需读 RemoteState（store 注入）——用 from_fn_with_state 而非 from_fn。
/// API 结构化嵌套（Important 1）：`nest` 使 gate 只作用于 `/m/api/v1/*` 且覆盖其全子树；
/// 未知 API 路径由内层 fallback 403 收口，外层（Task 7 静态资源）永不可见 API 路径。
pub fn router(state: Arc<RemoteState>) -> Router {
    Router::new()
        .nest("/m/api/v1", api_router(state.clone()))
        // 裸前缀带尾斜杠 `/m/api/v1/` 实测**不**匹配 nest 的 catch-all（matchit 的 `{*rest}`
        // 要求至少一个非空段，也不做尾斜杠归一化），会落到外层静态 fallback → 200。
        // 与"所有 /m/api/* 过 gate（403）"冲突，故显式 403 收口（any：方法无关一律 403）。
        // 终审修复轮保留了此条（未并入 static_fallback）：它挂在 router() 上，对**任意**
        // 外层 fallback 装配（含测试/未来变体的自定义 fallback）结构性生效，不依赖
        // static_fallback 分流的实现自觉；其余 /m/api 变体（裸前缀 / 尾斜杠 / 未知版本）
        // 由 static_fallback 的字面收口兜住
        .route(
            "/m/api/v1/",
            axum::routing::any(|| async { axum::http::StatusCode::FORBIDDEN }),
        )
        .with_state(state)
}

/// 生产装配：`router()`（gate 结构不变量）+ /m 静态入口 + 顶层静态 fallback。
/// 结构契约（评审裁决 2，勿退化）：静态侧**只**以「在 `router()` 返回的 Router 上追加
/// `.route("/m", ...)` 与顶层 `.fallback(...)`」的形态存在——**绝对不要**改成 catch-all
/// 路由（`/m/{*path}`）或在外层注册 `/m/api/v1/...`：catch-all 会先于 nest 内层 403
/// fallback 命中，让未知 API 路径 200 裸奔
/// （task7_static_routes_do_not_uncover_unknown_api_paths 复刻的正是本函数的追加动作）
pub fn router_with_static(state: Arc<RemoteState>) -> Router {
    router(state)
        .route("/m", get(mobile_index))
        .fallback(static_fallback)
}

pub async fn serve(bind: &str, port: u16, state: Arc<RemoteState>) -> Result<(), String> {
    let listener = tokio::net::TcpListener::bind((bind, port))
        .await
        .map_err(|e| format!("RSERVER_BIND_FAIL: 绑定 {bind}:{port} 失败: {e}"))?;
    // M3 Task 5：事件桥在**绑定成功后**启动（幂等——全局 Once 保证扫描循环全进程只
    // spawn 一次）。放在 bind 之后：端口被占等启动失败不遗留 2s 会话扫描（扫描是重活，
    // 单飞与节奏见 adapter::scan_bus）；watcher 生命周期随进程结束，
    // stop_server 不显式停止（关闭远程后循环仍扫描，为已有取舍）
    super::watcher::SessionWatcher::start();
    // M7 Task 6：注入 flush 循环接线（Task 5 交付的循环体在此合入编译）——订阅同一
    // watcher 跃迁通道（broadcast 多订阅端各自独立游标，与 SSE 消费互不影响），
    // 会话回到可输入态时逐条投递该会话的待发队列；与 session-send 直发共用
    // in-flight 守卫（同会话并发双投防护）
    crate::inject::queue::spawn_flush_loop(state.clone());
    // Codex Desktop IPC：装配调度循环（启动恢复 + 周期对账 + 事件接力）。
    // disabled hub（测试夹具）短路；stop（remote 关闭/热重启）后不再订阅/调度。
    state.codex_control.start(state.clone());
    // M5 A3：来源 IP 记录——into_make_service_with_connect_info 注入 ConnectInfo
    // extension。**消费方只有 pair_pin**（限速分桶键 + 落库来源），且**不参与放行判定**
    // （不变量 G1：来源地址/请求头/进程归属不得影响鉴权；原 gate 本机豁免已整块删除，
    // gate 不再消费它）。oneshot 测试在请求侧自补同一 extension。
    axum::serve(
        listener,
        router_with_static(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
    .map_err(|e| format!("serve: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    // M4 T0a（编译硬阻断补 import，先例同上）：SSE 流逐帧消费需要 StreamExt::next
    use futures::StreamExt as _;

    // C04 / R05：`/session-hide` 的 expectedHostId 主机门隔离用例（独立文件，
    // 与既有 hide/unhide 用例解耦；只读父模块的测试夹具，零生产路径改动）。
    #[path = "session_hide_host_guard_tests.rs"]
    mod session_hide_host_guard_tests;

    // C04 / R05：历史归档单删/清空的 expectedHostId 主机门隔离用例（独立文件；
    // 只锁「拒绝先于 archive_delete 副作用」与正确主机正例，不改生产路径）。
    #[path = "session_archive_delete_host_guard_tests.rs"]
    mod session_archive_delete_host_guard_tests;

    // S5 初读前保存：字段来源合并与旧完整替换契约的隔离回归。
    #[path = "ui_config_s5_provenance_tests.rs"]
    mod ui_config_s5_provenance_tests;

    fn test_state() -> Arc<RemoteState> {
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
            fresh_session_snapshot: Box::new(move || {
                crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                    sessions: vec![],
                    total_count: 7,
                    waiting_count: 0,
                })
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
            archive_delete: std::sync::Arc::new(
                |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
            ),
            // A1 写入确认缝（M9R Task 5）：测试恒命中（首轮即中，零延迟零等待）
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            // 丁T3：本组测试的对话框在场探针缺省「无法判定」（None）——控制类注入
            // 照常投递；「在场即拒」的用例就地建 state 覆盖为假体（见 mode_switch_* 用例）
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": { "hostId": "test-host-stable", "name": "test-host", "platform": "macos", "version": "0.0.0-test" },
                    "enabledTools": ["claude"]
                })
            }),
            // M3 Task 7：本组测试不触 /session-messages，注入恒 Err 的桩
            confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            // 本组测试不触 /session-files /file：注入恒空的路径源
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            // M3 Task 5：测试用空事件通道（不启动 watcher——零后台扫描）
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _| ()),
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
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            desktop_language: Default::default(),
        })
    }

    async fn body_string(b: axum::http::Response<Body>) -> String {
        String::from_utf8(b.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
    }

    /// 测试查询串的 UTF-8 percent-encoding（不新增 crate 依赖）。
    fn query_encode_for_test(value: &str) -> String {
        let mut encoded = String::new();
        for byte in value.bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
                encoded.push(char::from(byte));
            } else {
                encoded.push_str(&format!("%{byte:02X}"));
            }
        }
        encoded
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

    /// 夹具主机的稳定 hostId（`inject_state_full` / `open_state` / `create_state` 的
    /// `host_source` 默认值）。C04 起确认类写端点缺字段一律 fail-closed，故受保护
    /// 端点的测试请求默认补齐该字段；测试显式提供（含 `""`/错误 id）绝不覆盖。
    const TEST_HOST_ID: &str = "test-host-stable";

    /// **C04 / C-6 + C-1**：给需要工具身份的**读/上传**端点补查询串身份
    /// （`agent_type`；附件另补 `expected_host_id`）。只作用于本函数的夹具。
    fn with_fixture_query_identity(method: &str, uri: &str) -> String {
        let Some((path, query)) = uri.split_once('?') else {
            return uri.to_string();
        };
        let needs_tool = path.ends_with("/session-queue")
            || path.ends_with("/session-queue/guarded")
            || path.ends_with("/session-attachment")
            || (method == "GET" && path.ends_with("/codex/thread"))
            || (method == "GET" && path.ends_with("/codex/thread/messages"))
            || (method == "GET" && path.ends_with("/codex/thread/events"));
        if !needs_tool {
            return uri.to_string();
        }
        let mut params: Vec<(String, String)> = query
            .split('&')
            .filter(|pair| !pair.is_empty())
            .map(|pair| {
                let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                (k.to_string(), v.to_string())
            })
            .collect();
        if !params.iter().any(|(k, _)| k == "agent_type") {
            let sid = params
                .iter()
                .find(|(k, _)| k == "session_id")
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            let tool = if path.contains("/codex/thread") {
                "codex"
            } else {
                fixture_tool_for_session(sid)
            };
            params.push(("agent_type".to_string(), tool.to_string()));
        }
        if path.ends_with("/session-attachment")
            && !params.iter().any(|(k, _)| k == "expected_host_id")
        {
            params.push(("expected_host_id".to_string(), TEST_HOST_ID.to_string()));
        }
        let joined = params
            .into_iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        format!("{path}?{joined}")
    }

    /// **C04 / C-6** 夹具会话 → 工具映射（与 `inject_state_full` 的会话表同源）：
    /// 发送/队列点名端点的测试请求据此补齐 `agentType`；未列出的 id 按 claude
    /// （夹具里的多数会话工具）。
    fn fixture_tool_for_session(session_id: &str) -> &'static str {
        match session_id {
            "sess_b" | "sess_f" => "claude",
            "sess_d" => "zcode",
            "sess_c" => "workbuddy",
            other if other.starts_with("sess_c04_codex") => "codex",
            _ => "claude",
        }
    }

    /// 受保护写端点：C04 起 `confirmed_host_guard` 在**任何副作用之前**核对
    /// `expectedHostId`（缺字段 / 空串 / 不匹配一律 409 host_changed）。
    fn is_confirm_guarded_write(uri: &str) -> bool {
        let path = uri.split('?').next().unwrap_or(uri);
        path.ends_with("/session-send")
            || path.ends_with("/session-queue/jump")
            || path.ends_with("/session-queue/retract")
            || path.ends_with("/session-open")
            || path.ends_with("/session-open/guarded")
            || path.ends_with("/session-create")
            || path.ends_with("/session-hide")
            || path.ends_with("/session-hide/guarded")
            || path.ends_with("/session-close")
            || path.ends_with("/session-close/guarded")
            || path.ends_with("/session-unhide")
            || path.ends_with("/session-unhide/guarded")
    }

    /// 构造请求的收敛助手（cookie / body 可选）。
    ///
    /// 受保护写端点会按夹具主机补齐 `expectedHostId`；`entry().or_insert_with()`
    /// 只补缺字段——测试显式写入的值（尤其 `""`、错误 id）原样保留。
    fn req(
        method: &str,
        uri: &str,
        cookie: Option<&str>,
        body: Option<&str>,
    ) -> axum::http::Request<Body> {
        req_impl(method, uri, cookie, body, true)
    }

    /// 裸请求构造（**不**补齐 `expectedHostId`）：C04 fail-closed 负例专用——
    /// 必须让请求体真的缺字段，不能用 `req()` 的夹具注入掩盖。
    fn req_raw(
        method: &str,
        uri: &str,
        cookie: Option<&str>,
        body: Option<&str>,
    ) -> axum::http::Request<Body> {
        req_impl(method, uri, cookie, body, false)
    }

    fn req_impl(
        method: &str,
        uri: &str,
        cookie: Option<&str>,
        body: Option<&str>,
        inject_confirm_host: bool,
    ) -> axum::http::Request<Body> {
        // **C04 / C-6 + C-1**：读列表（/session-queue）、附件上传（/session-attachment）
        // 与受保护队列读同样要求工具身份。夹具按会话 id 约定工具补齐查询串；
        // 显式传入的值原样保留（失败关闭负例见 c04 独立文件）。
        let uri_owned = if inject_confirm_host {
            with_fixture_query_identity(method, uri)
        } else {
            uri.to_string()
        };
        let uri = uri_owned.as_str();
        let bound_body = body.map(|raw| {
            if !inject_confirm_host || !is_confirm_guarded_write(uri) {
                return raw.to_string();
            }
            let Ok(mut value) = serde_json::from_str::<serde_json::Value>(raw) else {
                return raw.to_string();
            };
            let Some(object) = value.as_object_mut() else {
                return raw.to_string();
            };
            object
                .entry("expectedHostId".to_string())
                .or_insert_with(|| serde_json::json!(TEST_HOST_ID));
            if uri.ends_with("/session-create") {
                static NEXT_REQUEST_ID: std::sync::atomic::AtomicU64 =
                    std::sync::atomic::AtomicU64::new(1);
                let request_id = NEXT_REQUEST_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                object.entry("requestId".to_string()).or_insert_with(|| {
                    serde_json::json!(format!("test-create-request-{request_id}"))
                });
            }
            // **C04 / C-6**：通用发送与队列点名操作在会话 id 之外还要求工具身份
            // （同 id 不同工具不得混写）。夹具按会话 id 约定工具（见 inject_state_full
            // 的会话表）；显式写入的值原样保留。
            if (uri
                .split('?')
                .next()
                .unwrap_or(uri)
                .ends_with("/session-send")
                || uri.ends_with("/session-queue/jump")
                || uri.ends_with("/session-queue/retract"))
                && !object.contains_key("agentType")
            {
                let session_id = object
                    .get("sessionId")
                    .and_then(|value| value.as_str())
                    .unwrap_or("");
                let agent_type = fixture_tool_for_session(session_id);
                object.insert("agentType".to_string(), serde_json::json!(agent_type));
            }
            if uri.ends_with("/session-open") || uri.ends_with("/session-open/guarded") {
                let session_id = object
                    .get("sessionId")
                    .and_then(|value| value.as_str())
                    .unwrap_or("");
                let agent_type = match session_id {
                    "sess_o" => "workbuddy",
                    "dead-9" => "codex",
                    _ => "claude",
                };
                object
                    .entry("agentType".to_string())
                    .or_insert_with(|| serde_json::json!(agent_type));
            }
            value.to_string()
        });
        let mut b = axum::http::Request::builder().method(method).uri(uri);
        if bound_body.is_some() {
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
        b.body(match bound_body {
            Some(s) => Body::from(s),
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
        assert_eq!(v["theme"], "system");
        assert_eq!(v["textSize"], "standard");
        assert_eq!(v["uiScale"], 100);
        assert_eq!(v["hostId"], "test-host-stable");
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
        assert_eq!(v["theme"], "system");
        assert_eq!(v["textSize"], "standard");
        assert_eq!(v["uiScale"], 100);
    }

    #[tokio::test]
    async fn ui_config_put_persists_complete_snapshot_for_original_host() {
        let state = test_state();
        let cookie = paired_cookie(&state, "ui-dev-save");
        let body = r#"{
            "theme":"dark","textSize":"large","uiScale":125,
            "daySkin":"lmist","nightSkin":"ndeep","font":"round","radius":22,"accent":"tint",
            "expectedHostId":"test-host-stable"
        }"#;
        let saved = router(state.clone())
            .oneshot(req("PUT", "/m/api/v1/ui-config", Some(&cookie), Some(body)))
            .await
            .unwrap();
        assert_eq!(saved.status(), 200);
        let saved_json: serde_json::Value =
            serde_json::from_str(&body_string(saved).await).unwrap();
        assert_eq!(saved_json["hostId"], "test-host-stable");
        assert_eq!(saved_json["textSize"], "large");
        assert!(saved_json.get("expectedHostId").is_none());

        let read = router(state)
            .oneshot(req("GET", "/m/api/v1/ui-config", Some(&cookie), None))
            .await
            .unwrap();
        let read_json: serde_json::Value = serde_json::from_str(&body_string(read).await).unwrap();
        assert_eq!(read_json, saved_json);
    }

    #[tokio::test]
    async fn ui_config_put_rejects_wrong_host_invalid_values_and_unpaired_device() {
        let state = test_state();
        let cookie = paired_cookie(&state, "ui-dev-reject");
        let wrong_host = r#"{
            "theme":"dark","textSize":"large","uiScale":125,
            "daySkin":"lmist","nightSkin":"ndeep","font":"round","radius":22,"accent":"tint",
            "expectedHostId":"another-host"
        }"#;
        let wrong = router(state.clone())
            .oneshot(req(
                "PUT",
                "/m/api/v1/ui-config",
                Some(&cookie),
                Some(wrong_host),
            ))
            .await
            .unwrap();
        assert_eq!(wrong.status(), 409);

        let invalid = wrong_host
            .replace("\"uiScale\":125", "\"uiScale\":101")
            .replace("another-host", "test-host-stable");
        let invalid = router(state.clone())
            .oneshot(req(
                "PUT",
                "/m/api/v1/ui-config",
                Some(&cookie),
                Some(&invalid),
            ))
            .await
            .unwrap();
        assert_eq!(invalid.status(), 400);

        let unpaired = router(state.clone())
            .oneshot(req("PUT", "/m/api/v1/ui-config", None, Some(wrong_host)))
            .await
            .unwrap();
        assert_eq!(unpaired.status(), 403);
        assert!(state
            .store
            .with(super::super::appearance::read_saved)
            .is_none());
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
            fresh_session_snapshot: Box::new(move || {
                crate::adapter::scan_bus::FreshSnapshot::from({
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    crate::session::SessionsResponse {
                        sessions: vec![],
                        total_count: 42,
                        waiting_count: 0,
                    }
                })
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
            archive_delete: std::sync::Arc::new(
                |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
            ),
            // A1 写入确认缝（M9R Task 5）：测试恒命中（首轮即中，零延迟零等待）
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            // 丁T3：本组测试的对话框在场探针缺省「无法判定」（None）——控制类注入
            // 照常投递；「在场即拒」的用例就地建 state 覆盖为假体（见 mode_switch_* 用例）
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            // 测试夹具默认下发稳定 hostId：C04/R05 之后，确认类端点会拿它
            // 与请求携带的 `expectedHostId` 比对（缺字段/空串同样 409；测试请求经
            // `req()` 自动补齐夹具 hostId）。
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": {
                        "hostId": "test-host-stable",
                        "name": "test-host",
                        "platform": "macos",
                        "version": "0.0.0-test",
                    }
                })
            }), // 本测试不触 /host
            confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            // 本组测试不触 /session-files /file：注入恒空的路径源
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0, // M3 Task 5：空事件通道
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _| ()),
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
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            desktop_language: Default::default(),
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
                ts: 42,
                scan_epoch: 3,
                source_pid: 0,
            })
            .unwrap();
        let second = next_frame(&mut body).await;
        assert!(
            second.starts_with("event: transition\n"),
            "增量帧必须是 transition 事件，实际 {second:?}"
        );
        for key in [
            "\"sessionId\":\"s1\"",
            "\"to\":\"processing\"",
            "\"ts\":42",
            "\"scanEpoch\":3",
        ] {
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
            fresh_session_snapshot: Box::new(move || {
                crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                    sessions: vec![],
                    total_count: 0,
                    waiting_count: 0,
                })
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
            archive_delete: std::sync::Arc::new(
                |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
            ),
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
            confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            // 本组测试不触 /session-files /file：注入恒空的路径源
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0, // M3 Task 5：空事件通道
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _| ()),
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
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            desktop_language: Default::default(),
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
            fresh_session_snapshot: Box::new(move || {
                crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                    sessions: vec![],
                    total_count: 0,
                    waiting_count: 0,
                })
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
            archive_delete: std::sync::Arc::new(
                |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
            ),
            // A1 写入确认缝（M9R Task 5）：测试恒命中（首轮即中，零延迟零等待）
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            // 丁T3：本组测试的对话框在场探针缺省「无法判定」（None）——控制类注入
            // 照常投递；「在场即拒」的用例就地建 state 覆盖为假体（见 mode_switch_* 用例）
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            // 测试夹具默认下发稳定 hostId：C04/R05 之后，确认类端点会拿它
            // 与请求携带的 `expectedHostId` 比对（缺字段/空串同样 409；测试请求经
            // `req()` 自动补齐夹具 hostId）。
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": {
                        "hostId": "test-host-stable",
                        "name": "test-host",
                        "platform": "macos",
                        "version": "0.0.0-test",
                    }
                })
            }),
            confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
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
                            },
                        ],
                        truncated: false,
                        cwd: None,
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
            unread_mark_read: std::sync::Arc::new(|_, _| ()),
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
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            desktop_language: Default::default(),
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
                "/m/api/v1/session-messages?agent_type=dsh&session_id=sess_miss&limit=50",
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
            Some(("dsh".to_string(), "sess_miss".to_string(), 50)),
            "limit 查询参数应透传"
        );
    }

    // ==== M3 Task 8：GET /m/api/v1/file + /session-files（安全文件读取与路径提取） ====
    // 零污染：session_source 注入 tempdir 项目目录的会话，被读文件均为 tempdir 内
    // 现造文件；path_source 注入固定路径表——不触任何真实数据目录

    #[tokio::test]
    async fn file_missing_parameters_return_reason_codes() {
        let state = test_state();
        persist_device(&state, "fe");
        let app = router(state);
        for (uri, reason) in [
            ("/m/api/v1/file?path=hello.txt&expected_host_id=test-host-stable&agent_type=claude", "missing_session_id"),
            ("/m/api/v1/file?session_id=sess_file&expected_host_id=test-host-stable&agent_type=claude", "missing_path"),
            ("/m/api/v1/file?session_id=sess_file&path=hello.txt&agent_type=claude", "missing_expected_host_id"),
            ("/m/api/v1/file?session_id=sess_file&path=hello.txt&expected_host_id=test-host-stable", "missing_agent_type"),
        ] {
            let response = app.clone().oneshot(req("GET", uri, Some("mam_device=fe"), None)).await.unwrap();
            assert_eq!(response.status(), 400, "{reason}");
            let cache_control = response.headers().get("cache-control").cloned();
            let body = body_string(response).await;
            let json: serde_json::Value = serde_json::from_str(&body).unwrap_or(serde_json::Value::Null);
            assert_eq!(json, serde_json::json!({"error": "bad_request", "reasonCode": reason}), "{reason}");
            assert_eq!(cache_control.as_ref().and_then(|v| v.to_str().ok()), Some("no-store"));
        }
    }

    #[tokio::test]
    async fn file_wrong_host_returns_conflict_before_session_lookup() {
        let mut state = test_state();
        Arc::get_mut(&mut state).unwrap().session_source =
            Box::new(|| panic!("主机不匹配时不得读取会话快照"));
        persist_device(&state, "fe");
        let response = router(state)
            .oneshot(req("GET", "/m/api/v1/file?session_id=sess_file&path=hello.txt&expected_host_id=wrong-host-B&agent_type=claude", Some("mam_device=fe"), None))
            .await.unwrap();
        assert_eq!(response.status(), 409);
        assert_eq!(header(&response, "cache-control"), "no-store");
        let body = body_string(response).await;
        let json: serde_json::Value = serde_json::from_str(&body).unwrap();
        // T09：409 同时带机器码 reasonCode（前端按两字段任一识别 host_changed）
        assert_eq!(
            json,
            serde_json::json!({"error": "host_changed", "reasonCode": "host_changed"})
        );
    }

    /// T09 Major 1：**服务器自己**拿不出 hostId 时不得报 host_changed（那会让前端
    /// 把「身份暂不可验证」误判成已证换主机并永久失效预览）。503 host_unverified
    /// 与客户端缺参（400）语义分开，且在任何会话读取之前拒绝。
    #[tokio::test]
    async fn file_unverifiable_server_host_is_not_reported_as_host_changed() {
        let mut state = test_state();
        {
            let state_mut = Arc::get_mut(&mut state).unwrap();
            state_mut.host_source = Box::new(|| serde_json::json!({ "host": {} }));
            state_mut.session_source = Box::new(|| panic!("服务器身份不可验证时不得读取会话快照"));
        }
        persist_device(&state, "fe");
        // (1) 客户端有目标身份、服务器验证不了自己 → 503 host_unverified
        let response = router(state.clone())
            .oneshot(req("GET", "/m/api/v1/file?session_id=sess_file&path=hello.txt&expected_host_id=test-host-stable&agent_type=claude", Some("mam_device=fe"), None))
            .await
            .unwrap();
        assert_eq!(response.status(), 503);
        assert_eq!(header(&response, "cache-control"), "no-store");
        let body = body_string(response).await;
        let json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"error": "host_unverified", "reasonCode": "host_unverified"})
        );
        // (2) 客户端自己也缺身份 → 仍是可识别的 400（先补本地身份，不落到 503）
        let response = router(state)
            .oneshot(req(
                "GET",
                "/m/api/v1/file?session_id=sess_file&path=hello.txt&agent_type=claude",
                Some("mam_device=fe"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), 400);
        let body = body_string(response).await;
        let json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"error": "bad_request", "reasonCode": "missing_expected_host_id"})
        );
    }

    /// file / session-files 端点矩阵：gate 403 → 缺参 400 → 会话不存在 404 →
    /// cwd 内文本 200（JSON 载荷 + no-store）→ 图片 200（二进制 + Content-Type）→
    /// 越界 403 → 超限 403（与越界不可区分，探测面最小化，进度台账 #12）
    #[tokio::test]
    async fn file_endpoints_are_gated_and_safe() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().to_str().unwrap().to_string();
        std::fs::write(tmp.path().join("hello.txt"), "hello mam").unwrap();
        std::fs::write(tmp.path().join("pic.png"), [0x89u8, b'P', b'N', b'G']).unwrap();
        std::fs::write(tmp.path().join("big.txt"), vec![b'a'; 20 * 1024 * 1024 + 1]).unwrap();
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
            turn_termination: crate::session::TurnTermination::Unknown,
            unread_turned_green_at_ms: None,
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
            fresh_session_snapshot: Box::new(move || {
                crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                    sessions: vec![session.clone()],
                    total_count: 1,
                    waiting_count: 0,
                })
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
            archive_delete: std::sync::Arc::new(
                |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
            ),
            // A1 写入确认缝（M9R Task 5）：测试恒命中（首轮即中，零延迟零等待）
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            // 丁T3：本组测试的对话框在场探针缺省「无法判定」（None）——控制类注入
            // 照常投递；「在场即拒」的用例就地建 state 覆盖为假体（见 mode_switch_* 用例）
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            // 测试夹具默认下发稳定 hostId：C04/R05 之后，确认类端点会拿它
            // 与请求携带的 `expectedHostId` 比对（缺字段/空串同样 409；测试请求经
            // `req()` 自动补齐夹具 hostId）。
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": {
                        "hostId": "test-host-stable",
                        "name": "test-host",
                        "platform": "macos",
                        "version": "0.0.0-test",
                    }
                })
            }),
            confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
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
            unread_mark_read: std::sync::Arc::new(|_, _| ()),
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
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            desktop_language: Default::default(),
        });
        let app = router(state.clone());
        persist_device(&state, "fe");

        // (1) gate：无 cookie 访问 file / session-files → 403（nest 内层 gate 结构性覆盖）
        for uri in [
            "/m/api/v1/file?expected_host_id=test-host-stable&agent_type=claude&session_id=sess_file&path=hello.txt",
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
            "/m/api/v1/file?expected_host_id=test-host-stable&agent_type=claude&session_id=sess_file",
            "/m/api/v1/file?expected_host_id=test-host-stable&agent_type=claude&session_id=%20&path=hello.txt",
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
                "/m/api/v1/file?expected_host_id=test-host-stable&agent_type=claude&session_id=sess_miss&path=hello.txt",
                Some("mam_device=fe"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 404, "session_id 不在快照必须 404");
        let body = body_string(r).await;
        assert!(body.contains("live_session_required"));

        // Unix 下通过真实权限位、总闸与 handler 验证权限拒绝。
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let locked = tmp.path().join("locked.txt");
            std::fs::write(&locked, "secret").unwrap();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o0)).unwrap();
            let probe = std::fs::File::open(&locked).unwrap_err();
            assert_eq!(probe.kind(), std::io::ErrorKind::PermissionDenied);
            let r = app.clone().oneshot(req(
                "GET",
                "/m/api/v1/file?expected_host_id=test-host-stable&agent_type=claude&session_id=sess_file&path=locked.txt",
                Some("mam_device=fe"), None,
            )).await.unwrap();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(r.status(), 403);
            let body = body_string(r).await;
            assert!(body.contains("permission_denied"), "{body}");
        }

        // (4) cwd 内文本 → 200 JSON {content, mime, size} + no-store（相对路径形态）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/file?expected_host_id=test-host-stable&agent_type=claude&session_id=sess_file&path=hello.txt",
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
                    "/m/api/v1/file?expected_host_id=test-host-stable&agent_type=claude&session_id=sess_file&path={}",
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
                "/m/api/v1/file?expected_host_id=test-host-stable&agent_type=claude&session_id=sess_file&path=icon.svg",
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

        // (6) 不存在（两平台都不存在的人造路径——勿用 /etc/passwd 之类真实系统
        // 路径：Linux CI 上它真实存在，全盘放开语义下 200 是正确行为而非失败）
        // → 403 + 原因码 not_found（M5 P2-a：原因写在报错处，仅已过闸设备可见）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/file?expected_host_id=test-host-stable&agent_type=claude&session_id=sess_file&path=/no-such-mam-fixture/nope.txt",
                Some("mam_device=fe"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "不存在必须 403");
        let b = body_string(r).await;
        assert!(b.contains("not_found"), "403 体必须带原因码 not_found: {b}");

        // (7) 超限 → 403 + 原因码 too_large（与 (6) 可区分——M5 P2-a 裁决：
        // 原因写在报错处，替代旧「空体不可区分」口径）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/file?expected_host_id=test-host-stable&agent_type=claude&session_id=sess_file&path=big.txt",
                Some("mam_device=fe"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "超限必须 403");
        let b = body_string(r).await;
        assert!(b.contains("too_large"), "403 体必须带原因码 too_large: {b}");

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
            turn_termination: crate::session::TurnTermination::Unknown,
            unread_turned_green_at_ms: None,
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
            fresh_session_snapshot: Box::new(move || {
                crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                    sessions: vec![session.clone()],
                    total_count: 1,
                    waiting_count: 0,
                })
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            // R5 一键 resume spawn 缝（Task 11）：本组测试不触 session-open，注 no-op 桩
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            // C6：create 缝束缺省 stub（任务簿+发现/pid/工具探测/步距缝），仅
            // session-create 用例就地覆盖
            create_hub: create_hub_stub(),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(
                |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
            ),
            // A1 写入确认缝（M9R Task 5）：测试恒命中（首轮即中，零延迟零等待）
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            // 丁T3：本组测试的对话框在场探针缺省「无法判定」（None）——控制类注入
            // 照常投递；「在场即拒」的用例就地建 state 覆盖为假体（见 mode_switch_* 用例）
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            // 测试夹具默认下发稳定 hostId：C04/R05 之后，确认类端点会拿它
            // 与请求携带的 `expectedHostId` 比对（缺字段/空串同样 409；测试请求经
            // `req()` 自动补齐夹具 hostId）。
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": {
                        "hostId": "test-host-stable",
                        "name": "test-host",
                        "platform": "macos",
                        "version": "0.0.0-test",
                    }
                })
            }),
            confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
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
            desktop_language: Default::default(),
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
                    "/m/api/v1/file?expected_host_id=test-host-stable&agent_type=claude&session_id=sess_home&path={}",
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
                    "/m/api/v1/file?expected_host_id=test-host-stable&agent_type=claude&session_id=sess_home&path={}",
                    uri_encode(&ok_file.to_string_lossy())
                ),
                Some("mam_device=fe"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "主目录内普通文件必须放行");

        // (3) 主目录**外**含敏感段名的路径必须放行（回归不变量保持）。
        // 注：D22 后 read_file_safe 不再用 home 做目录判定，本条不再构成
        // 「基准被真正消费」的区分度判据（接线判据由探针 hit 断言独担），
        // 但「主目录外不设路径级防线」（2026-09-18 裁决）仍是行为锁。
        let outside_secret = tmp.path().join("outside").join(".ssh").join("id_rsa");
        std::fs::create_dir_all(outside_secret.parent().unwrap()).unwrap();
        std::fs::write(&outside_secret, "PRIVATE").unwrap();
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                &format!(
                    "/m/api/v1/file?expected_host_id=test-host-stable&agent_type=claude&session_id=sess_home&path={}",
                    uri_encode(&outside_secret.to_string_lossy())
                ),
                Some("mam_device=fe"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            200,
            "主目录外路径不设路径级防线（2026-09-18 裁决；D22 后全盘同口径）"
        );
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
                fresh_session_snapshot: Box::new(move || {
                    crate::adapter::scan_bus::FreshSnapshot::from(
                        crate::session::SessionsResponse {
                            sessions: vec![],
                            total_count: 7,
                            waiting_count: 0,
                        },
                    )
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
                archive_delete: std::sync::Arc::new(
                    |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
                ),
                // A1 写入确认缝（M9R Task 5）：测试恒命中（首轮即中，零延迟零等待）
                confirm_probe: std::sync::Arc::new(|_, _, _| true),
                // 丁T3：本组测试的对话框在场探针缺省「无法判定」（None）——控制类注入
                // 照常投递；「在场即拒」的用例就地建 state 覆盖为假体（见 mode_switch_* 用例）
                dialog_probe: std::sync::Arc::new(|_, _| None),
                screen_probe: std::sync::Arc::new(|_, _| None),
                // 测试夹具默认下发稳定 hostId：C04/R05 之后，确认类端点会拿它
                // 与请求携带的 `expectedHostId` 比对（缺字段/空串同样 409；测试请求经
                // `req()` 自动补齐夹具 hostId）。
                host_source: Box::new(|| {
                    serde_json::json!({
                        "host": {
                            "hostId": "test-host-stable",
                            "name": "test-host",
                            "platform": "macos",
                            "version": "0.0.0-test",
                        }
                    })
                }),
                confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
                message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
                path_source: Box::new(|_, _, _| (Vec::new(), false)),
                watcher_tx: tokio::sync::broadcast::channel(64).0,
                board_hidden_ids: Box::new(Vec::new),
                board_hidden_hide: std::sync::Arc::new(|_| 0usize),
                board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
                unread_mark_read: std::sync::Arc::new(|_, _| ()),
                session_close: std::sync::Arc::new(|_| Ok(())),
                sse_registry: Arc::new(SseRegistry::default()),
                max_devices_source: Box::new(move || max_devices),
                pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
                global_pin_limiter: std::sync::Mutex::new(
                    crate::remote::pin::PinRateLimiter::global(),
                ),
                pin_source: Box::new(move || pin_owned.clone()),
                now_source: Box::new(move || now.load(std::sync::atomic::Ordering::SeqCst)),
                via_hosts_source: via_source,
                rate_bucket_channels_source: rate_channels,
                home_source: Box::new(|| None),
                // C7：配对计数缝缺省空表（A3 用例不触配对打标）
                pairing_counter: Box::new(Vec::new),

                codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
                desktop_language: Default::default(),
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
                    fresh_session_snapshot: Box::new(move || {
                        crate::adapter::scan_bus::FreshSnapshot::from(
                            crate::session::SessionsResponse {
                                sessions: vec![],
                                total_count: 0,
                                waiting_count: 0,
                            },
                        )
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
                    archive_delete: std::sync::Arc::new(
                        |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
                    ),
                    // A1 写入确认缝（M9R Task 5）：测试恒命中（首轮即中，零延迟零等待）
                    confirm_probe: std::sync::Arc::new(|_, _, _| true),
                    // 丁T3：本组测试的对话框在场探针缺省「无法判定」（None）——控制类注入
                    // 照常投递；「在场即拒」的用例就地建 state 覆盖为假体（见 mode_switch_* 用例）
                    dialog_probe: std::sync::Arc::new(|_, _| None),
                    screen_probe: std::sync::Arc::new(|_, _| None),
                    // 测试夹具默认下发稳定 hostId：C04/R05 之后，确认类端点会拿它
                    // 与请求携带的 `expectedHostId` 比对（缺字段/空串同样 409；测试请求经
                    // `req()` 自动补齐夹具 hostId）。
                    host_source: Box::new(|| {
                        serde_json::json!({
                            "host": {
                                "hostId": "test-host-stable",
                                "name": "test-host",
                                "platform": "macos",
                                "version": "0.0.0-test",
                            }
                        })
                    }),
                    confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
                    message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
                    path_source: Box::new(|_, _, _| (Vec::new(), false)),
                    watcher_tx: tokio::sync::broadcast::channel(64).0,
                    board_hidden_ids: Box::new(Vec::new),
                    board_hidden_hide: std::sync::Arc::new(|_| 0usize),
                    board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
                    unread_mark_read: std::sync::Arc::new(|_, _| ()),
                    session_close: std::sync::Arc::new(|_| Ok(())),
                    sse_registry: Arc::new(SseRegistry::default()),
                    max_devices_source: Box::new(|| 3),
                    pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
                    global_pin_limiter: std::sync::Mutex::new(
                        crate::remote::pin::PinRateLimiter::global(),
                    ),
                    pin_source: Box::new(move || slot.lock().unwrap().clone()),
                    now_source: Box::new(move || now.load(std::sync::atomic::Ordering::SeqCst)),
                    via_hosts_source: Box::new(|| None),
                    rate_bucket_channels_source: Box::new(Vec::new),
                    home_source: Box::new(|| None),
                    // C7：配对计数缝缺省空表（限速用例不触配对打标）
                    pairing_counter: Box::new(Vec::new),

                    codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
                    desktop_language: Default::default(),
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
            turn_termination: crate::session::TurnTermination::Unknown,
            unread_turned_green_at_ms: None,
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
            std::sync::Arc::new(|_, _| None),
            crate::remote::pairing::DeviceStore::memory(),
        )
    }

    /// store 可注入的 state（F03 repair round 3 双写失败端点用例）：与会话夹具同形，
    /// 但注入自定义连接（可用 trigger 阻止 held/failed UPDATE）。
    fn inject_state_with_store(
        injector: std::sync::Arc<dyn crate::inject::engine::Injector>,
        store: crate::remote::pairing::DeviceStore,
    ) -> Arc<RemoteState> {
        inject_state_full(
            injector,
            std::sync::Arc::new(|_, _, _| true),
            std::sync::Arc::new(|_, _| None),
            std::sync::Arc::new(|_, _| None),
            store,
        )
    }

    /// 屏读探针可注入的 state（F03 repair②/③ 端点用例）：其余缝缺省（确认恒命中、
    /// 无对话框、无屏读）。`screen_probe` 恒 Some 即可让 claude 运行中插队通过
    /// 「有停止判据」前置检查，进而验证 `interruptConfirmed` 门。
    #[allow(dead_code)]
    fn inject_state_with_screen(
        injector: std::sync::Arc<dyn crate::inject::engine::Injector>,
        screen_probe: std::sync::Arc<crate::remote::server::ScreenProbeFn>,
    ) -> Arc<RemoteState> {
        inject_state_full(
            injector,
            std::sync::Arc::new(|_, _, _| true),
            std::sync::Arc::new(|_, _| None),
            screen_probe,
            crate::remote::pairing::DeviceStore::memory(),
        )
    }

    /// 对话框在场探针可注入的 state（丁T3 模式切换守卫用例）：其余缝缺省（确认恒
    /// 命中、无对话框）。
    fn inject_state_with_dialog(
        injector: std::sync::Arc<dyn crate::inject::engine::Injector>,
        dialog_probe: std::sync::Arc<crate::remote::server::DialogProbeFn>,
    ) -> Arc<RemoteState> {
        inject_state_full(
            injector,
            std::sync::Arc::new(|_, _, _| true),
            dialog_probe.clone(),
            dialog_probe_as_synthetic_screen(dialog_probe),
            crate::remote::pairing::DeviceStore::memory(),
        )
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
        inject_state_full(
            injector,
            confirm_probe,
            std::sync::Arc::new(|_, _| None),
            std::sync::Arc::new(|_, _| None),
            crate::remote::pairing::DeviceStore::memory(),
        )
    }

    /// 全参数建造器（丁T3 起缝可分）：确认探针 + 对话框在场探针 + 屏读探针。
    fn inject_state_full(
        injector: std::sync::Arc<dyn crate::inject::engine::Injector>,
        confirm_probe: std::sync::Arc<crate::remote::server::ConfirmProbeFn>,
        dialog_probe: std::sync::Arc<crate::remote::server::DialogProbeFn>,
        screen_probe: std::sync::Arc<crate::remote::server::ScreenProbeFn>,
        store: crate::remote::pairing::DeviceStore,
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
            {
                // F03 队列插队端点测试独占（守卫 id 立规）：queue_jump_and_retract 的
                // 可输入态直达投递会话（pid 27）——运行中插队另用 sess_b（Held 用例）
                inj_sess(
                    "sess_qj",
                    crate::session::AgentType::Claude,
                    27,
                    crate::session::SessionStatus::Waiting,
                )
            },
            {
                // F03 held 行端点测试独占（守卫 id 立规）：列表/撤回/显式重试（pid 28）
                inj_sess(
                    "sess_held",
                    crate::session::AgentType::Claude,
                    28,
                    crate::session::SessionStatus::Waiting,
                )
            },
            {
                // F03 round 5：旧 held 重试 + mark_sent 失败回归独占（pid 30）
                inj_sess(
                    "sess_sentretry",
                    crate::session::AgentType::Claude,
                    30,
                    crate::session::SessionStatus::Waiting,
                )
            },
            {
                // R01 修复轮 5（守卫 id 立规）：/session-send 各分支端点测试各自独占。
                // `INFLIGHT` 是**进程级按裸 session_id** 占用，多个 send_* 测试共用
                // sess_a 会在并行套件里互相挤成 Deferred（实测 8 次仅 2 次全绿）。
                // sess_send_ok：直发成功臂（pid 41，Waiting 可输入）
                inj_sess(
                    "sess_send_ok",
                    crate::session::AgentType::Claude,
                    41,
                    crate::session::SessionStatus::Waiting,
                )
            },
            {
                // reserve 持久化失败臂（pid 42）
                inj_sess(
                    "sess_reserve_fail",
                    crate::session::AgentType::Claude,
                    42,
                    crate::session::SessionStatus::Waiting,
                )
            },
            {
                // 「更早的 B 在队」臂（pid 43）
                inj_sess(
                    "sess_queued_earlier",
                    crate::session::AgentType::Claude,
                    43,
                    crate::session::SessionStatus::Waiting,
                )
            },
            {
                // reserve+held 双写失败臂（pid 44）
                inj_sess(
                    "sess_bothfail",
                    crate::session::AgentType::Claude,
                    44,
                    crate::session::SessionStatus::Waiting,
                )
            },
            {
                // 「更早的 B 成功/失败」两臂各自独占（pid 45/46）：INFLIGHT 按裸
                // session_id 占用，共用一个 id 会在并行套件里互相挤成 Deferred
                inj_sess(
                    "sess_queued_success",
                    crate::session::AgentType::Claude,
                    45,
                    crate::session::SessionStatus::Waiting,
                )
            },
            {
                inj_sess(
                    "sess_queued_failed",
                    crate::session::AgentType::Claude,
                    46,
                    crate::session::SessionStatus::Waiting,
                )
            },
            {
                // failed 落库失败臂独占（pid 47）：此前与 sess_reserve_fail 共用，
                // INFLIGHT 按裸 session_id 占用，并行套件里仍是串键隐患
                inj_sess(
                    "sess_failpersist",
                    crate::session::AgentType::Claude,
                    47,
                    crate::session::SessionStatus::Waiting,
                )
            },
            {
                // sent 落账失败臂独占（pid 48）：正文写入成功但 sent_at 被阻断
                inj_sess(
                    "sess_sentfail",
                    crate::session::AgentType::Claude,
                    48,
                    crate::session::SessionStatus::Waiting,
                )
            },
            {
                // R02（守卫 id 立规）：/session-queue/jump 三码 unavailable 各自独占。
                // 与 send_* 同规——INFLIGHT 按裸 session_id 进程级占用，共用 sess_a
                // 会在并行套件里互相挤成 queued 假红。
                // jump 时 sent 落账失败（pid 49）：正文写入成功但 sent_at 被阻断
                inj_sess(
                    "sess_jump_sentfail",
                    crate::session::AgentType::Claude,
                    49,
                    crate::session::SessionStatus::Waiting,
                )
            },
            {
                // jump 时 failed 落库失败（pid 50）：注入失败 + failed_reason 被阻断
                inj_sess(
                    "sess_jump_failpersist",
                    crate::session::AgentType::Claude,
                    50,
                    crate::session::SessionStatus::Waiting,
                )
            },
            {
                // R02 入场清理（守卫 id 立规）：queueOnly=false 直发对照专用（pid 51）
                inj_sess(
                    "sess_qonly_false",
                    crate::session::AgentType::Claude,
                    51,
                    crate::session::SessionStatus::Waiting,
                )
            },
            {
                // R02 入场清理（守卫 id 立规）：斜杠命令裸注入专用（pid 52）
                inj_sess(
                    "sess_slash_bare",
                    crate::session::AgentType::Claude,
                    52,
                    crate::session::SessionStatus::Waiting,
                )
            },
            {
                // R02 修复轮次 2（守卫 id 立规）：屏障提交失败端点用例独占（pid 53）。
                // 不得复用 sess_send_ok——INFLIGHT 按裸 session_id 进程级占用。
                inj_sess(
                    "sess_r02_sendfail",
                    crate::session::AgentType::Claude,
                    53,
                    crate::session::SessionStatus::Waiting,
                )
            },
            {
                // R02 修复轮次 2：jump 屏障提交失败端点用例独占（pid 54）
                inj_sess(
                    "sess_r02_jumpfail",
                    crate::session::AgentType::Claude,
                    54,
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
            fresh_session_snapshot: Box::new(move || {
                crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                    sessions: sessions.clone(),
                    total_count: sessions.len(),
                    waiting_count: 0,
                })
            }),
            store,
            injector,
            // R5 一键 resume spawn 缝（Task 11）：本夹具不触 session-open，注 no-op 桩
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            // C6：create 缝束缺省 stub（任务簿+发现/pid/工具探测/步距缝），仅
            // session-create 用例就地覆盖
            create_hub: create_hub_stub(),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(
                |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
            ),
            // A1 写入确认缝（M9R Task 5）：参数化（inject_state 缺省恒命中）
            confirm_probe,
            // 丁T3：对话框在场探针（同参数化）——缺省 None = 无法判定 ⇒ 控制类注入
            // 照常投递；「在场即拒」用例经 inject_state_with_dialog 注入假体
            dialog_probe,
            // F03 repair②：屏读探针亦参数化（缺省 None = 无停止判据；端点用例经
            // inject_state_with_screen 注入假屏读验证 interruptConfirmed 门）
            screen_probe,
            // 测试夹具默认下发稳定 hostId：C04/R05 之后，确认类端点会拿它
            // 与请求携带的 `expectedHostId` 比对（缺字段/空串同样 409；测试请求经
            // `req()` 自动补齐夹具 hostId）。
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": {
                        "hostId": "test-host-stable",
                        "name": "test-host",
                        "platform": "macos",
                        "version": "0.0.0-test",
                    }
                })
            }),
            confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            desktop_language: Default::default(),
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
    fn dialog_probe_as_synthetic_screen(
        dialog_probe: std::sync::Arc<crate::remote::server::DialogProbeFn>,
    ) -> std::sync::Arc<crate::remote::server::ScreenProbeFn> {
        std::sync::Arc::new(move |sid, pid| {
            let options = dialog_probe(sid, pid)?;
            if options.is_empty() {
                return Some(vec!["normal screen".into()]);
            }
            let mut lines = vec!["Would you like to proceed?".to_string()];
            lines.extend(options.iter().map(|option| {
                format!(
                    "{}{}. {}",
                    if option.highlighted { "❯ " } else { "  " },
                    option.number,
                    option.label
                )
            }));
            lines.push("Esc to cancel".to_string());
            Some(lines)
        })
    }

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
            inj_sess(
                "sess_approve_macos_round1",
                crate::session::AgentType::Claude,
                2810,
                crate::session::SessionStatus::Waiting,
            ),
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
            fresh_session_snapshot: Box::new(move || {
                crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                    sessions: sessions.clone(),
                    total_count: sessions.len(),
                    waiting_count: 0,
                })
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector,
            // R5 一键 resume spawn 缝（Task 11）：本夹具不触 session-open，注 no-op 桩
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            // C6：create 缝束缺省 stub（任务簿+发现/pid/工具探测/步距缝），仅
            // session-create 用例就地覆盖
            create_hub: create_hub_stub(),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(
                |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
            ),
            // A1 写入确认缝（M9R Task 5）：测试恒命中（首轮即中，零延迟零等待）
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            // 丁T3 F4-2：对话框探针参数化（缺省「无法判定」；dialog 分支用例经
            // approve_state_with_dialog 注入**真机屏幕原文**假体）
            dialog_probe: dialog_probe.clone(),
            screen_probe: dialog_probe_as_synthetic_screen(dialog_probe),
            // 测试夹具默认下发稳定 hostId：C04/R05 之后，确认类端点会拿它
            // 与请求携带的 `expectedHostId` 比对（缺字段/空串同样 409；测试请求经
            // `req()` 自动补齐夹具 hostId）。
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": {
                        "hostId": "test-host-stable",
                        "name": "test-host",
                        "platform": "macos",
                        "version": "0.0.0-test",
                    }
                })
            }),
            confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
            message_source: Box::new(move |_, _, _| match &tail_page {
                Some(p) => Ok(crate::remote::content::MessagesPage {
                    messages: p.clone(),
                    truncated: false,
                    cwd: None,
                }),
                None => Err("测试桩：未注入内容源".to_string()),
            }),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            desktop_language: Default::default(),
        })
    }

    /// **C04 / R05**：`session-send` 带 `expectedHostId` 时必须与当前主机一致。
    ///
    /// 同 origin 换了主机以后，旧页面手里的在途确认不得在新主机上执行
    /// （在**任何**副作用之前 409）。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn c04_session_send_rejects_foreign_host_before_any_side_effect() {
        let fake = FakeInjector::ok();
        // 夹具已下发稳定 `test-host-stable`（见 `inject_state_full` 的 host_source）。
        let state = inject_state(fake.clone());
        persist_named_device(&state, "c04-dev", "手机C04");
        let app = router(state);

        // 外来主机：409 host_changed（先于会话查找与注入）。
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=c04-dev"),
                Some(
                    r#"{"sessionId":"sess_c04","text":"旧页面的确认","expectedHostId":"other-host"}"#,
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 409, "外来主机必须 409");
        assert!(fake.recorded().is_empty(), "外来主机的确认不得产生任何注入");

        // 同主机：主机门放行（后续 404/200 取决于夹具会话，均可接受）。
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=c04-dev"),
                Some(
                    r#"{"sessionId":"sess_c04","text":"同主机的确认","expectedHostId":"test-host-stable"}"#,
                ),
            ))
            .await
            .unwrap();
        assert_ne!(r.status(), 409, "同主机不得被主机门拒绝");
    }

    /// **C04 / R05（旧语义作废）**：`session-send` 缺 `expectedHostId` 同样
    /// fail-closed——409 host_changed 且零副作用（不入队、不审计、不注入）。
    /// 用 `req_raw` 裸构造请求，确保请求体真的缺字段（`req()` 会补夹具 hostId）。
    #[tokio::test]
    async fn c04_session_send_without_host_id_fails_closed_without_side_effects() {
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        // 夹具主机身份已知（host_source 有稳定 id）——409 只因请求缺字段，
        // 不是「宿主没有身份」的退化路径。
        assert_eq!(
            (state.host_source)()["host"]["hostId"],
            TEST_HOST_ID,
            "夹具主机身份必须已知"
        );
        persist_named_device(&state, "c04-legacy", "手机C04旧");
        let audits_before = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 100));
        let app = router(state.clone());
        let r = app
            .oneshot(req_raw(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=c04-legacy"),
                Some(r#"{"sessionId":"sess_c04_legacy","text":"旧客户端"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 409, "缺 expectedHostId 必须 fail-closed");
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
        assert_eq!(v["error"], "host_changed", "{body}");
        assert_eq!(v["reasonCode"], "host_changed", "{body}");
        // 零副作用：无注入/按键、队列无行、审计无新增
        assert!(
            fake.recorded().is_empty() && fake.recorded_key_specs().is_empty(),
            "缺主机身份的确认不得产生任何注入/按键"
        );
        let queued = state.store.with(|c| {
            crate::database::dao::inject_queue::visible_for_session_conn(c, "sess_c04_legacy")
        });
        assert!(queued.is_empty(), "缺主机身份不得入队：{queued:?}");
        let audits_after = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 100));
        assert_eq!(audits_after, audits_before, "缺主机身份不得写审计");
    }

    /// C04 队列写端点负例的 409 回执断言（状态码 + error/reasonCode 双字段）。
    fn assert_host_changed_receipt(status: u16, body: &str, expected_host_id: &str) {
        assert_eq!(status, 409, "必须 fail-closed：{body}");
        let v: serde_json::Value = serde_json::from_str(body).expect("合法 JSON");
        assert_eq!(v["error"], "host_changed", "{body}");
        assert_eq!(v["reasonCode"], "host_changed", "{body}");
        assert_eq!(v["expectedHostId"], expected_host_id, "{body}");
    }

    /// C04 队列负例夹具：直接入队两条（jump/retract 各一，唯一会话 id），
    /// 返回 (state, jump 行 id, retract 行 id)。DAO 直入零审计。
    fn c04_queue_gate_state(fake: std::sync::Arc<FakeInjector>) -> (Arc<RemoteState>, i64, i64) {
        let state = inject_state(fake);
        persist_named_device(&state, "c04-queue", "手机C04队列");
        let (jump_id, retract_id) = state.store.with(|c| {
            (
                crate::database::dao::inject_queue::enqueue_conn(
                    c,
                    "sess_c04_gate_jump",
                    "claude",
                    "c04-queue",
                    "手机C04队列",
                    "待插队",
                    1000,
                ),
                crate::database::dao::inject_queue::enqueue_conn(
                    c,
                    "sess_c04_gate_retract",
                    "claude",
                    "c04-queue",
                    "手机C04队列",
                    "待撤回",
                    1001,
                ),
            )
        });
        (state, jump_id, retract_id)
    }

    /// C04 队列负例的零副作用断言：目标行原样在队（字段逐一相等）、审计零新增、
    /// 注入器零调用。会话源另行由调用方用计数缝断言未被扫到。
    fn assert_c04_queue_untouched(
        state: &Arc<RemoteState>,
        fake: &FakeInjector,
        session_id: &str,
        before: &crate::database::dao::inject_queue::QueueRow,
        audits_before: &[crate::database::dao::write_audit::AuditRow],
    ) {
        let after = state
            .store
            .with(|c| crate::database::dao::inject_queue::get_conn(c, before.id));
        assert_eq!(
            after.as_ref(),
            Some(before),
            "409 后队列行必须原样在队（字段未变）"
        );
        let visible = state
            .store
            .with(|c| crate::database::dao::inject_queue::visible_for_session_conn(c, session_id));
        assert_eq!(visible, vec![before.clone()], "行必须仍可见于队列");
        let audits_after = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 100));
        assert_eq!(audits_after, audits_before, "409 不得写审计");
        assert!(
            fake.recorded().is_empty() && fake.recorded_key_specs().is_empty(),
            "409 不得产生任何注入/按键"
        );
    }

    /// **C04 负例①**：`session-queue/jump` 与 `/retract` 缺 `expectedHostId`
    /// → 409 host_changed 且零副作用（行原样在队、审计不增、注入不触达、会话源
    /// 零扫描）。
    #[tokio::test]
    async fn c04_queue_mutations_without_host_id_fail_closed_without_side_effects() {
        let fake = FakeInjector::ok();
        let (mut state, jump_id, retract_id) = c04_queue_gate_state(fake.clone());
        // 会话源计数缝：主机门必须在会话扫描/投递写路径之前短路
        let scans = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let scans_seam = scans.clone();
        Arc::get_mut(&mut state).expect("独占 state").session_source = Box::new(move || {
            scans_seam.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            crate::session::SessionsResponse {
                sessions: Vec::new(),
                total_count: 0,
                waiting_count: 0,
            }
        });
        let jump_before = state
            .store
            .with(|c| crate::database::dao::inject_queue::get_conn(c, jump_id))
            .expect("jump 行在队");
        let retract_before = state
            .store
            .with(|c| crate::database::dao::inject_queue::get_conn(c, retract_id))
            .expect("retract 行在队");
        let audits_before = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 100));
        let app = router(state.clone());

        // ① jump 缺 hostId
        let r = app
            .clone()
            .oneshot(req_raw(
                "POST",
                "/m/api/v1/session-queue/jump",
                Some("mam_device=c04-queue"),
                Some(
                    &serde_json::json!({ "sessionId": "sess_c04_gate_jump", "itemId": jump_id })
                        .to_string(),
                ),
            ))
            .await
            .unwrap();
        let status = r.status().as_u16();
        let body = body_string(r).await;
        assert_host_changed_receipt(status, &body, "");
        assert_c04_queue_untouched(
            &state,
            &fake,
            "sess_c04_gate_jump",
            &jump_before,
            &audits_before,
        );

        // ② retract 缺 hostId
        let r = app
            .oneshot(req_raw(
                "POST",
                "/m/api/v1/session-queue/retract",
                Some("mam_device=c04-queue"),
                Some(
                    &serde_json::json!({ "sessionId": "sess_c04_gate_retract", "itemId": retract_id })
                        .to_string(),
                ),
            ))
            .await
            .unwrap();
        let status = r.status().as_u16();
        let body = body_string(r).await;
        assert_host_changed_receipt(status, &body, "");
        assert_c04_queue_untouched(
            &state,
            &fake,
            "sess_c04_gate_retract",
            &retract_before,
            &audits_before,
        );

        assert_eq!(
            scans.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "主机门必须在会话源扫描/投递写路径之前短路"
        );
    }

    /// **C04 负例②**：`session-queue/jump` 与 `/retract` 带**错误** `expectedHostId`
    /// → 同样 409 且零副作用（显式值不被 `req()` 覆盖；本测用裸构造把它们原样送达）。
    #[tokio::test]
    async fn c04_queue_mutations_with_foreign_host_id_fail_closed_without_side_effects() {
        let fake = FakeInjector::ok();
        let (mut state, jump_id, retract_id) = c04_queue_gate_state(fake.clone());
        let scans = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let scans_seam = scans.clone();
        Arc::get_mut(&mut state).expect("独占 state").session_source = Box::new(move || {
            scans_seam.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            crate::session::SessionsResponse {
                sessions: Vec::new(),
                total_count: 0,
                waiting_count: 0,
            }
        });
        let jump_before = state
            .store
            .with(|c| crate::database::dao::inject_queue::get_conn(c, jump_id))
            .expect("jump 行在队");
        let retract_before = state
            .store
            .with(|c| crate::database::dao::inject_queue::get_conn(c, retract_id))
            .expect("retract 行在队");
        let audits_before = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 100));
        let app = router(state.clone());

        // ① jump 带外来主机 id
        let r = app
            .clone()
            .oneshot(req_raw(
                "POST",
                "/m/api/v1/session-queue/jump",
                Some("mam_device=c04-queue"),
                Some(
                    &serde_json::json!({
                        "sessionId": "sess_c04_gate_jump",
                        "itemId": jump_id,
                        "expectedHostId": "other-host"
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        let status = r.status().as_u16();
        let body = body_string(r).await;
        assert_host_changed_receipt(status, &body, "other-host");
        assert_c04_queue_untouched(
            &state,
            &fake,
            "sess_c04_gate_jump",
            &jump_before,
            &audits_before,
        );

        // ② retract 带外来主机 id
        let r = app
            .oneshot(req_raw(
                "POST",
                "/m/api/v1/session-queue/retract",
                Some("mam_device=c04-queue"),
                Some(
                    &serde_json::json!({
                        "sessionId": "sess_c04_gate_retract",
                        "itemId": retract_id,
                        "expectedHostId": "other-host"
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        let status = r.status().as_u16();
        let body = body_string(r).await;
        assert_host_changed_receipt(status, &body, "other-host");
        assert_c04_queue_untouched(
            &state,
            &fake,
            "sess_c04_gate_retract",
            &retract_before,
            &audits_before,
        );

        assert_eq!(
            scans.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "主机门必须在会话源扫描/投递写路径之前短路"
        );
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
        // R01 修复轮 5：独占会话（INFLIGHT 按裸 session_id 进程级占用）
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_send_ok","text":"你好\n继续"}"#),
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
            vec![(41u32, "你好\\n继续".to_string())],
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
        assert_eq!(audits[0].session_id, "sess_send_ok");
        assert_eq!(audits[0].device_name, "测试设备");
        // 队列无残留（直发行 mark_sent 退出 pending）
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-queue?session_id=sess_send_ok",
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
        s.fresh_session_snapshot = Box::new(move || {
            crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                sessions: sessions.clone(),
                total_count: sessions.len(),
                waiting_count: 0,
            })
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
    ///
    /// **R02 入场清理（守卫 id 立规）**：原用 `sess_a`（与 `send_delivers_when_input_ready`
    /// 等并行用例共享）→ INFLIGHT 按裸 session_id 进程级占用，并行套件互相挤成
    /// queued 假红。改为独占会话 `sess_qonly_false`（pid 51）。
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
                Some(r#"{"sessionId":"sess_qonly_false","text":"普通发送","queueOnly":false}"#),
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
            vec![(51u32, "普通发送".to_string())],
            "queueOnly=false 直发行为不得漂移"
        );
    }

    // ===== 丁T3 裁2：斜杠命令裸注入 + 审计 action=slash（问题 8）=====

    /// **斜杠命令直发（可输入态）**：注入文本必须**裸**（无签名——问题 8 实锤：
    /// 前缀会毁掉 `/permissons`；后缀同样破坏命令与参数），审计 action=**slash**
    /// 且 device_name 在账（裁2：终端不留痕，溯源只此一处）。
    ///
    /// **R02 入场清理（守卫 id 立规）**：原用 `sess_a`（与 queueOnly=false 对照等
    /// 并行用例共享）→ INFLIGHT 按裸 session_id 进程级占用，并行套件互相挤成
    /// queued 假红。改为独占会话 `sess_slash_bare`（pid 52）。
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
                Some(r#"{"sessionId":"sess_slash_bare","text":"/permissions"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        assert!(body.contains("\"status\":\"delivered\""), "{body}");
        assert_eq!(
            fake.recorded(),
            vec![(52u32, "/permissions".to_string())],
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
        assert_eq!(audits[0].session_id, "sess_slash_bare");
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

    /// 插队 + 撤回（F03 后口径）：可输入态会话（sess_qj）→ jump 第二条 delivered
    /// （无回合可打断，直达语义不变）+ 审计 action=jump → retract 第一条 ok:true →
    /// queue 空。**运行中插队的未证实停止回执**另由
    /// `queue_jump_running_unconfirmed_returns_unavailable` 钉住。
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
        // 直接入队两条（sess_qj Waiting：可输入态直达；session-send 对可输入态会
        // 走直发而不入队，故按 DAO 缝构造——同一内存库，零接触真实 ~/.tuvis）
        let (id1, id2) = state.store.with(|c| {
            (
                crate::database::dao::inject_queue::enqueue_conn(
                    c,
                    "sess_qj",
                    "claude",
                    "mm",
                    "测试设备",
                    "第一条",
                    1000,
                ),
                crate::database::dao::inject_queue::enqueue_conn(
                    c,
                    "sess_qj",
                    "claude",
                    "mm",
                    "测试设备",
                    "第二条",
                    1001,
                ),
            )
        });
        let position2 = state.store.with(|c| {
            crate::database::dao::inject_queue::pending_for_session_conn(c, "sess_qj")
                .iter()
                .position(|i| i.id == id2)
                .map(|p| p as i64 + 1)
                .unwrap_or(0)
        });
        assert_eq!(position2, 2, "第二条排位 2");

        // jump 第二条 → delivered（可输入态直达语义）
        let payload = serde_json::json!({ "sessionId": "sess_qj", "itemId": id2 }).to_string();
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
            vec![(27u32, "第二条".to_string())],
            "可输入态插队必须照发目标条目"
        );
        // 审计 action=jump（settle 落账写入；此刻 retract 尚未发生，最新一条即 jump）
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits[0].action, "jump");
        assert_eq!(audits[0].result, "ok");

        // retract 第一条 → ok:true
        let payload = serde_json::json!({ "sessionId": "sess_qj", "itemId": id1 }).to_string();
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
                "/m/api/v1/session-queue?session_id=sess_qj",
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

    /// **R01 修复轮 1（Important 2）：直发 reserve 失败 → `/session-send` 回
    /// `unavailable{itemId,position,reason:"reserve_persist_failed"}`，不是 queued。**
    /// 回 queued 会让前端乐观造一条 pending 行、显示「待发送」并可被重试，
    /// 与后端「正文零写入 + 行已 held」的实际状态不符。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn send_reports_unavailable_when_reserve_persist_fails() {
        let fake = FakeInjector::ok();
        let store = crate::remote::pairing::DeviceStore::memory();
        // 只阻止「写入占位」，不阻止 Held 结算清占位
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER block_reserve
                     BEFORE UPDATE OF dispatch_reserved_at ON inject_queue
                     WHEN NEW.dispatch_reserved_at IS NOT NULL
                     BEGIN SELECT RAISE(ABORT, 'reserve blocked'); END;",
                )
            })
            .unwrap();
        let state = inject_state_with_store(fake.clone(), store.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());

        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_reserve_fail","text":"占位失败不得入队"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
        assert_eq!(
            v["status"], "unavailable",
            "reserve 失败必须可辨识，不得并入 queued：{body}"
        );
        assert_eq!(
            v["reason"],
            crate::inject::queue::HELD_REASON_RESERVE_PERSIST_FAILED,
            "{body}"
        );
        assert!(v["itemId"].as_i64().is_some_and(|id| id > 0), "{body}");
        assert!(fake.recorded().is_empty(), "零正文");

        // 行仍在队列且是 held（未被隐藏、也无恢复重试语义）
        let items = state.store.with(|c| {
            crate::database::dao::inject_queue::visible_for_session_conn(c, "sess_reserve_fail")
        });
        assert_eq!(items.len(), 1, "行必须保留可见：{body}");
        assert_eq!(
            items[0].held_reason.as_deref(),
            Some(crate::inject::queue::HELD_REASON_RESERVE_PERSIST_FAILED)
        );
        assert_eq!(items[0].dispatch_reserved_at, None);
        assert!(
            items[0].failed_reason.is_none(),
            "hold 成功时不得降级成 failed（否则行被隐藏成终态）"
        );

        // 列表投影也必须是 held + 该原因
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-queue?session_id=sess_reserve_fail",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let body = body_string(r).await;
        assert!(body.contains("\"state\":\"held\""), "{body}");
        assert!(
            body.contains(crate::inject::queue::HELD_REASON_RESERVE_PERSIST_FAILED),
            "{body}"
        );
        // Minor（修复轮 5）：位次必须是 1（唯一行）
        assert!(body.contains("\"position\":1"), "held 行位次：{body}");
    }

    /// **R01 修复轮 4（Important 1）：reserve+held 双写失败 → `/session-send` 回
    /// `unavailable{itemId,position,reason:"held_persist_failed"}`。**
    ///
    /// 这类失败的成因是存储故障（占位与 held 都写不进），行仍留在库里可见；若按
    /// 普通 failed 回执（无 itemId），前端既不知道拉哪一条也不会显示它，列表本来为空
    /// 时用户永远看不到那条可撤回/编辑的行。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn send_reports_unavailable_when_reserve_and_held_both_fail() {
        let fake = FakeInjector::ok();
        let store = crate::remote::pairing::DeviceStore::memory();
        // 同时阻断占位写入与 held 写入；**放行** failed（验证「不藏成 failed」）
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER block_reserve
                     BEFORE UPDATE OF dispatch_reserved_at ON inject_queue
                     WHEN NEW.dispatch_reserved_at IS NOT NULL
                     BEGIN SELECT RAISE(ABORT, 'reserve blocked'); END;
                     CREATE TRIGGER block_held
                     BEFORE UPDATE OF held_reason ON inject_queue
                     WHEN NEW.held_reason IS NOT NULL
                     BEGIN SELECT RAISE(ABORT, 'held blocked'); END;",
                )
            })
            .unwrap();
        let state = inject_state_with_store(fake.clone(), store.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());

        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_bothfail","text":"双写失败也不得隐藏"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
        assert_eq!(
            v["status"], "unavailable",
            "双写失败必须回带 itemId 的可用回执，不得只回 failed{{error}}：{body}"
        );
        assert_eq!(
            v["reason"],
            crate::inject::queue::HELD_REASON_HELD_PERSIST_FAILED,
            "{body}"
        );
        let item_id = v["itemId"].as_i64().expect("必须带 itemId");
        assert!(item_id > 0);
        assert!(fake.recorded().is_empty(), "正文零注入");

        // 行仍可见（未被藏成 failed 终态），reason 由进程内 forced-held 提供
        let items = state.store.with(|c| {
            crate::database::dao::inject_queue::visible_for_session_conn(c, "sess_bothfail")
        });
        assert_eq!(items.len(), 1, "行必须仍可见：{body}");
        assert_eq!(items[0].id, item_id);
        assert!(
            items[0].failed_reason.is_none(),
            "不得把从未发送的行标成 failed 终态"
        );
        assert!(
            crate::inject::queue::is_forced_held_item(&state, item_id),
            "进程内 forced-held 必须兜底阻止自动重领"
        );

        // 列表投影：held + held_persist_failed
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-queue?session_id=sess_bothfail",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let body = body_string(r).await;
        assert!(body.contains("\"state\":\"held\""), "{body}");
        assert!(
            body.contains(crate::inject::queue::HELD_REASON_HELD_PERSIST_FAILED),
            "{body}"
        );
        assert!(body.contains("\"position\":1"), "held 行位次：{body}");
    }

    /// **R01 修复轮 5（Important 2）：已有 B + 发送 C，B **注入成功** → C 必须回
    /// queued（不得把 B 的 delivered 套给 C），且不得写以 C 为内容的 send 成功审计。**
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn send_returns_queued_when_success_belongs_to_earlier_item() {
        let fake = FakeInjector::ok();
        let store = crate::remote::pairing::DeviceStore::memory();
        let state = inject_state_with_store(fake.clone(), store.clone());
        persist_named_device(&state, "mm", "测试设备");
        // 独占会话（INFLIGHT 按裸 session_id 进程级占用）：B 先入队
        let b_id = state.store.with(|c| {
            crate::database::dao::inject_queue::enqueue_conn(
                c,
                "sess_queued_success",
                "claude",
                "d",
                "dev",
                "B 旧条目",
                1000,
            )
        });
        let app = router(state.clone());

        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_queued_success","text":"C 新消息"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
        assert_eq!(
            v["status"], "queued",
            "B 被投递成功，但 C 只是入队——不得把 B 的 delivered 套给 C：{body}"
        );
        let c_id = v["itemId"].as_i64().expect("queued 必须带新条目 id");
        assert_ne!(c_id, b_id, "回执的 itemId 必须是刚入队的 C");
        // Minor（修复轮 6）：C 的实时位次（B 已 consumed 退出 visible → C 为 1）
        assert_eq!(v["position"], 1, "C 的实时位次：{body}");
        assert!(v["position"].as_i64().is_some_and(|p| p >= 1), "{body}");
        // B 恰出站一次（正文为 B 的内容）
        assert_eq!(
            fake.recorded().len(),
            1,
            "只有 B 被投递一次：{:?}",
            fake.recorded()
        );
        assert_eq!(fake.recorded()[0].1, "B 旧条目", "出站正文必须是 B 而非 C");
        // C 仍在队列（未被消费）
        let rows = state.store.with(|c| {
            crate::database::dao::inject_queue::visible_for_session_conn(c, "sess_queued_success")
        });
        let c_row = rows.iter().find(|r| r.id == c_id).expect("C 仍在队列");
        assert_eq!(c_row.sent_at, None, "C 不得被标成已发送");
        assert_eq!(c_row.failed_reason, None);
        // **不得**以 C 的内容写 send 成功审计
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 20));
        assert!(
            !audits
                .iter()
                .any(|a| a.action == "send" && a.summary.contains("C 新消息")),
            "不得以 C 的内容写 send 审计（B 的结果不能记到 C 头上）：{audits:?}"
        );
    }

    /// **R01 修复轮 5（Important 2）：已有 B + 发送 C，B **注入失败** → C 必须回
    /// queued（不得把 B 的 failed 套给 C，否则会诱导用户重发一条从未被尝试的消息）。**
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn send_returns_queued_when_failure_belongs_to_earlier_item() {
        let fake = FakeInjector::failing("定位终端失败：模拟 B 失败");
        let store = crate::remote::pairing::DeviceStore::memory();
        let state = inject_state_with_store(fake.clone(), store.clone());
        persist_named_device(&state, "mm", "测试设备");
        let b_id = state.store.with(|c| {
            crate::database::dao::inject_queue::enqueue_conn(
                c,
                "sess_queued_failed",
                "claude",
                "d",
                "dev",
                "B 旧条目",
                1000,
            )
        });
        let app = router(state.clone());

        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_queued_failed","text":"C 新消息"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
        assert_eq!(
            v["status"], "queued",
            "B 失败不等于 C 失败——C 只是入队，必须回 queued 而非 failed：{body}"
        );
        let c_id = v["itemId"].as_i64().expect("queued 必须带新条目 id");
        assert_ne!(c_id, b_id);
        // Minor（修复轮 6）：B 恰出站 1 次（正文是 B 的内容，且失败在注入器内部），
        // 且 C 一次都没有被尝试
        assert_eq!(
            fake.recorded(),
            vec![(46u32, "B 旧条目".to_string())],
            "只有 B 出站一次（内容为 B），C 不得被尝试：{:?}",
            fake.recorded()
        );
        // Minor（修复轮 6）：位次断言——C 是该会话唯一可见行（B 已 failed 退出 visible）
        assert_eq!(v["position"], 1, "C 的实时位次：{body}");
        // C 仍在队列（B 的失败已消耗 B 自己）
        let rows = state.store.with(|c| {
            crate::database::dao::inject_queue::visible_for_session_conn(c, "sess_queued_failed")
        });
        let c_row = rows.iter().find(|r| r.id == c_id).expect("C 仍在队列");
        assert_eq!(c_row.failed_reason, None, "C 不得被标成失败");
        assert_eq!(c_row.sent_at, None);
        // 不得以 C 的内容写 send failed 审计
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 20));
        assert!(
            !audits
                .iter()
                .any(|a| a.action == "send" && a.result.starts_with("failed")),
            "不得以 C 的内容写 send failed 审计：{audits:?}"
        );
    }

    /// **R01 修复轮 5（Important 4）：failed 落库失败 → unavailable{failed_persist_failed}
    /// 带 itemId（否则前端不轮询、行永不出现）。**
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn send_reports_unavailable_when_failed_persist_fails() {
        let fake = FakeInjector::failing("定位终端失败：模拟");
        let store = crate::remote::pairing::DeviceStore::memory();
        // 阻断 failed_reason 写入（行既不能变 failed，也不会变 sent）
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER block_failed
                     BEFORE UPDATE OF failed_reason ON inject_queue
                     WHEN NEW.failed_reason IS NOT NULL
                     BEGIN SELECT RAISE(ABORT, 'failed blocked'); END;",
                )
            })
            .unwrap();
        let state = inject_state_with_store(fake.clone(), store.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());

        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_failpersist","text":"失败落库也失败"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
        assert_eq!(
            v["status"], "unavailable",
            "失败状态落库失败必须回带 itemId 的 unavailable（否则前端不轮询）：{body}"
        );
        assert_eq!(
            v["reason"],
            crate::inject::queue::REASON_FAILED_PERSIST_FAILED
        );
        assert!(v["itemId"].as_i64().is_some_and(|id| id > 0), "{body}");
        assert!(v["position"].as_i64().is_some_and(|p| p >= 1), "{body}");
        // 行仍在库里（未被藏成 failed）
        let rows = state.store.with(|c| {
            crate::database::dao::inject_queue::visible_for_session_conn(c, "sess_failpersist")
        });
        assert_eq!(rows.len(), 1, "行必须仍可见：{body}");
        assert_eq!(rows[0].failed_reason, None);
        assert_eq!(rows[0].sent_at, None);
    }

    /// **R01 修复轮 6（Important 2）：正文写入成功但 `sent_at` 落账失败 →
    /// `/session-send` 回 `unavailable{itemId,position,reason:"sent_persist_failed"}`。**
    ///
    /// 缺陷形态：`persist_sent_state` 的 `QUEUE_SENT_PERSIST_FAIL` 经 `flush_one_full`
    /// 的统一上抛变成 `Failed(e)`，而端点原先只按 HELD/FAILED 两个前缀分流——
    /// 它落到通用 failed 臂（无 itemId、前端提示可重试、不轮询），于是**正文已经
    /// 写进终端**的那一行对用户完全不可见，还可能被诱导重发。
    ///
    /// 断言链：正文恰 1 次 → 回执带 itemId/position/reason → 行 recovery=Some 且
    /// sent_at=None → 再 jump 零新增正文（可能已发送，不得重投）。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn send_reports_unavailable_when_sent_persist_fails() {
        let fake = FakeInjector::ok();
        let store = crate::remote::pairing::DeviceStore::memory();
        // 阻断 sent_at 写入（正文写入与 recovery 落库都放行）
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER block_sent
                     BEFORE UPDATE OF sent_at ON inject_queue
                     WHEN NEW.sent_at IS NOT NULL
                     BEGIN SELECT RAISE(ABORT, 'sent blocked'); END;",
                )
            })
            .unwrap();
        let state = inject_state_with_store(fake.clone(), store.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());

        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_sentfail","text":"正文已写出"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
        assert_eq!(
            v["status"], "unavailable",
            "sent 落账失败必须回带 itemId 的 unavailable（否则行对用户不可见）：{body}"
        );
        assert_eq!(
            v["reason"],
            crate::inject::queue::HELD_REASON_SENT_PERSIST_FAILED,
            "{body}"
        );
        assert!(v["itemId"].as_i64().is_some_and(|id| id > 0), "{body}");
        // Minor（修复轮 6）：position 必须是 1（行仍在 visible 的首位）
        assert_eq!(v["position"], 1, "recovery 行位次：{body}");
        // 正文恰 1 次（sent_at 被阻断不影响已写入的事实）
        assert_eq!(
            fake.recorded(),
            vec![(48u32, "正文已写出".to_string())],
            "正文必须恰写入一次"
        );

        // 行：recovery 已持久化、sent_at 仍未写
        let item_id = v["itemId"].as_i64().unwrap();
        let row = state
            .store
            .with(|c| crate::database::dao::inject_queue::get_conn(c, item_id))
            .expect("行保留");
        assert_eq!(
            row.recovery_reason.as_deref(),
            Some(crate::inject::queue::RECOVERY_REASON_SENT_PERSIST_FAILED),
            "mark_sent 失败必须持久化 recovery（跨重启唯一证据）"
        );
        assert_eq!(row.sent_at, None, "sent_at 不得写入");
        assert_eq!(row.failed_reason, None, "落账失败不得伪装成 failed");

        // 再 jump → 零新增正文（可能已发送，普通重试一律被挡）
        let payload =
            serde_json::json!({ "sessionId": "sess_sentfail", "itemId": item_id }).to_string();
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-queue/jump",
                Some("mam_device=mm"),
                Some(&payload),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["status"], "unavailable", "{body}");
        assert_eq!(
            v["reason"],
            crate::inject::queue::HELD_REASON_SENT_PERSIST_FAILED
        );
        assert_eq!(
            fake.recorded(),
            vec![(48u32, "正文已写出".to_string())],
            "再次 jump 必须零新增正文"
        );
    }

    /// **R01 修复轮 2（Important 2）：已有 B 在队且 B 占位失败时，发送 C 必须回
    /// queued（C 只是正常排队），不得把 B 的 unavailable 套在 C 上。**
    ///
    /// 形态：`/session-send` 先入队 C，再尝试直发——但领的是**队首 B**。若把结果
    /// 无条件套给 C，前端会把 C 标成不可用/待人工处理，而 C 其实好好排在队尾。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn send_returns_queued_when_held_attempt_belongs_to_earlier_item() {
        let fake = FakeInjector::ok();
        let store = crate::remote::pairing::DeviceStore::memory();
        // 只阻止「写入占位」：让队首 B 的 reserve 失败
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER block_reserve
                     BEFORE UPDATE OF dispatch_reserved_at ON inject_queue
                     WHEN NEW.dispatch_reserved_at IS NOT NULL
                     BEGIN SELECT RAISE(ABORT, 'reserve blocked'); END;",
                )
            })
            .unwrap();
        let state = inject_state_with_store(fake.clone(), store.clone());
        persist_named_device(&state, "mm", "测试设备");
        // 先在队里放一条 B（独占会话，直发会尝试它）
        let b_id = state.store.with(|c| {
            crate::database::dao::inject_queue::enqueue_conn(
                c,
                "sess_queued_earlier",
                "claude",
                "d",
                "dev",
                "B 旧条目",
                1000,
            )
        });
        let app = router(state.clone());

        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_queued_earlier","text":"C 新消息"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
        assert_eq!(
            v["status"], "queued",
            "尝试的是更早的 B → 新条目 C 只是排队，必须回 queued：{body}"
        );
        let c_id = v["itemId"].as_i64().expect("queued 必须带新条目 id");
        assert_ne!(c_id, b_id, "回执的 itemId 必须是刚入队的 C");
        // Minor（修复轮 6）：C 在 visible 列表里的实时位次（B 仍被保留 → C 排第 2）
        assert_eq!(v["position"], 2, "B（held）+ C → C 位次为 2：{body}");

        // B 被保留（held），C 仍是普通 pending
        let rows = state.store.with(|c| {
            crate::database::dao::inject_queue::visible_for_session_conn(c, "sess_queued_earlier")
        });
        let b = rows.iter().find(|r| r.id == b_id).expect("B 可见");
        assert_eq!(
            b.held_reason.as_deref(),
            Some(crate::inject::queue::HELD_REASON_RESERVE_PERSIST_FAILED),
            "B 是被保留的那条"
        );
        let c_row = rows.iter().find(|r| r.id == c_id).expect("C 可见");
        assert_eq!(c_row.held_reason, None, "C 不得被标成保留");
        assert_eq!(c_row.dispatch_reserved_at, None);
        assert_eq!(c_row.failed_reason, None, "C 不得被标成失败");
        let pending = state.store.with(|c| {
            crate::database::dao::inject_queue::pending_for_session_conn(c, "sess_queued_earlier")
        });
        assert_eq!(pending.len(), 1, "C 是唯一可自动派发的行（B 已 held）");
        assert_eq!(pending[0].id, c_id);
    }

    /// **R01 修复轮 1（Important 3）：reserved 投影必须压过旧 held_reason。**
    /// 显式重试会先占位、行上常仍带上一轮的 held 原因；若 held 优先投影，前端会
    /// 把「正在派发」显示成「可显式重试的保留行」，再点一次就是双投。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn session_queue_projects_reserved_over_stale_held_reason() {
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        state.store.with(|c| {
            use crate::database::dao::inject_queue;
            let id = inject_queue::enqueue_conn(
                c,
                "sess_r01pri",
                "claude",
                "d",
                "dev",
                "占位覆盖旧 held",
                1000,
            );
            inject_queue::mark_held_conn(
                c,
                id,
                crate::inject::queue::HELD_REASON_STOP_UNCONFIRMED,
                None,
            )
            .unwrap();
            // 显式重试认领：held 清空 + 占位写入
            assert!(inject_queue::claim_dispatch_reserved_from_held_conn(
                c,
                id,
                crate::inject::queue::HELD_REASON_STOP_UNCONFIRMED,
                1500,
            )
            .unwrap()
            .is_some());
        });
        // 再手工把旧 held 写回（模拟「占位仍在、旧 held 未清」的历史形态——
        // 早期版本先清 held 再占位，中间态可能留下这种组合）
        state.store.with(|c| {
            c.execute(
                "UPDATE inject_queue SET held_reason = 'stop_unconfirmed' WHERE session_id='sess_r01pri'",
                [],
            )
            .unwrap();
        });

        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-queue?session_id=sess_r01pri",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let body = body_string(r).await;
        assert!(
            body.contains("\"state\":\"reserved\""),
            "reserved 必须压过旧 held_reason：{body}"
        );
        assert!(
            body.contains(crate::inject::queue::RESERVED_REASON_DISPATCH_RESERVED),
            "{body}"
        );
        assert!(
            !body.contains("\"state\":\"held\""),
            "不得投影成 held：{body}"
        );
    }

    /// **R01 端点投影：`/session-queue` 必须把 recovery 行投影为 `unknown` + reason，
    /// reserved 行投影为 `reserved`；两者都不得出现在 pending（自动路径不可见）。**
    ///
    /// 这是跨重启语义的唯一用户可见面：不做的话行虽在库里，但 UI 显示「待发送」，
    /// 用户会以为还能自动发（实际会被静默挡住）。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn session_queue_projects_reserved_and_recovery_states() {
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // 三条行：reserved / recovery / 正常 pending
        let (reserved_id, recovery_id, pending_id) = state.store.with(|c| {
            use crate::database::dao::inject_queue;
            let reserved =
                inject_queue::enqueue_conn(c, "sess_r01view", "claude", "d", "dev", "占位中", 1000);
            assert!(
                inject_queue::claim_dispatch_reserved_conn(c, reserved, 1500)
                    .unwrap()
                    .is_some()
            );
            let recovery = inject_queue::enqueue_conn(
                c,
                "sess_r01view",
                "claude",
                "d",
                "dev",
                "可能已发送",
                1001,
            );
            assert!(inject_queue::mark_recovery_conn(
                c,
                recovery,
                crate::inject::queue::RECOVERY_REASON_SENT_PERSIST_FAILED,
                None,
            )
            .unwrap());
            let pending = inject_queue::enqueue_conn(
                c,
                "sess_r01view",
                "claude",
                "d",
                "dev",
                "正常待发",
                1002,
            );
            (reserved, recovery, pending)
        });

        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-queue?session_id=sess_r01view",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
        let items = v["items"].as_array().expect("items 数组");
        assert_eq!(items.len(), 3, "三条行都必须可见：{body}");
        let by_id = |id: i64| {
            items
                .iter()
                .find(|i| i["id"].as_i64() == Some(id))
                .unwrap_or_else(|| panic!("缺 id={id}: {body}"))
        };
        assert_eq!(by_id(reserved_id)["state"], "reserved", "{body}");
        assert_eq!(
            by_id(reserved_id)["reason"],
            crate::inject::queue::RESERVED_REASON_DISPATCH_RESERVED
        );
        assert_eq!(by_id(recovery_id)["state"], "unknown", "{body}");
        assert_eq!(
            by_id(recovery_id)["reason"],
            crate::inject::queue::RECOVERY_REASON_SENT_PERSIST_FAILED
        );
        assert_eq!(by_id(pending_id)["state"], "pending", "{body}");
        assert!(
            by_id(pending_id).get("reason").is_none(),
            "pending 行不带 reason：{body}"
        );
        // 自动路径完全不可见（reserved/recovery 不在 pending 谓词内）
        let pending_rows = state.store.with(|c| {
            crate::database::dao::inject_queue::pending_for_session_conn(c, "sess_r01view")
        });
        assert_eq!(pending_rows.len(), 1);
        assert_eq!(pending_rows[0].id, pending_id);
        // 普通 jump 对 recovery 行零正文返回 unavailable{sent_persist_failed}
        let payload =
            serde_json::json!({ "sessionId": "sess_r01view", "itemId": recovery_id }).to_string();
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
        let body = body_string(r).await;
        let jv: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(jv["status"], "unavailable", "{body}");
        assert_eq!(
            jv["reason"],
            crate::inject::queue::HELD_REASON_SENT_PERSIST_FAILED
        );
        assert!(fake.recorded().is_empty(), "recovery 行零正文");
    }

    /// **R01 端点投影：reserved 行普通 jump 让位（零正文，unavailable + reason）。**
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn session_queue_jump_on_reserved_row_yields_without_text() {
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let id = state.store.with(|c| {
            use crate::database::dao::inject_queue;
            let id = inject_queue::enqueue_conn(
                c,
                "sess_r01res",
                "claude",
                "d",
                "dev",
                "占位中不得重投",
                1000,
            );
            assert!(inject_queue::claim_dispatch_reserved_conn(c, id, 1500)
                .unwrap()
                .is_some());
            id
        });
        let payload = serde_json::json!({ "sessionId": "sess_r01res", "itemId": id }).to_string();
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
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["status"], "unavailable", "{body}");
        assert_eq!(
            v["reason"],
            crate::inject::queue::RESERVED_REASON_DISPATCH_RESERVED
        );
        assert!(
            fake.recorded().is_empty(),
            "reserved 行普通 jump 必须零正文"
        );
        assert!(fake.recorded_key_specs().is_empty(), "零按键");
        // 占位未被清（不能因为被拒绝就解除别人的占位）
        let row = state
            .store
            .with(|c| crate::database::dao::inject_queue::get_conn(c, id))
            .expect("行保留");
        assert!(row.dispatch_reserved_at.is_some(), "让位不得解除既有占位");
        // 撤回仍可用
        let payload = serde_json::json!({ "sessionId": "sess_r01res", "itemId": id }).to_string();
        let r = app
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
    }

    /// **R02：`/session-queue/jump` 的 sent 落账失败必须回带 itemId 的
    /// `unavailable{sent_persist_failed}`**（与 `/session-send` 同口径）。
    ///
    /// 缺陷形态：jump 路径的 `persist_sent_state` 失败经 `settle` 上抛成
    /// `Failed(QUEUE_SENT_PERSIST_FAIL…)`，端点原样落到通用 failed 臂（无 itemId、
    /// 前端提示可重试且不轮询）——而正文**已经写进终端**，用户既看不到那一行也拿
    /// 不到「可能已发送，勿重发」的警示。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn r02_jump_on_sent_persist_failure_returns_unavailable() {
        let fake = FakeInjector::ok();
        let store = crate::remote::pairing::DeviceStore::memory();
        // 阻断 sent_at 写入（正文写入与 recovery 落库都放行）
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER block_sent
                     BEFORE UPDATE OF sent_at ON inject_queue
                     WHEN NEW.sent_at IS NOT NULL
                     BEGIN SELECT RAISE(ABORT, 'sent blocked'); END;",
                )
            })
            .unwrap();
        let state = inject_state_with_store(fake.clone(), store.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let id = store.with(|c| {
            crate::database::dao::inject_queue::enqueue_conn(
                c,
                "sess_jump_sentfail",
                "claude",
                "d",
                "dev",
                "插队正文已写出",
                1000,
            )
        });
        let payload =
            serde_json::json!({ "sessionId": "sess_jump_sentfail", "itemId": id }).to_string();
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-queue/jump",
                Some("mam_device=mm"),
                Some(&payload),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
        assert_eq!(
            v["status"], "unavailable",
            "jump 的 sent 落账失败必须回带 itemId 的 unavailable：{body}"
        );
        assert_eq!(
            v["reason"],
            crate::inject::queue::HELD_REASON_SENT_PERSIST_FAILED,
            "{body}"
        );
        assert_eq!(v["itemId"], id, "回执必须指向被尝试的条目：{body}");
        assert_eq!(v["position"], 1, "recovery 行实时位次：{body}");
        assert_eq!(
            fake.recorded(),
            vec![(49u32, "插队正文已写出".to_string())],
            "正文恰好写入一次"
        );
        // 行：recovery 已持久化、sent_at 未写（跨重启唯一证据）
        let row = store
            .with(|c| crate::database::dao::inject_queue::get_conn(c, id))
            .expect("行保留");
        assert_eq!(
            row.recovery_reason.as_deref(),
            Some(crate::inject::queue::RECOVERY_REASON_SENT_PERSIST_FAILED)
        );
        assert_eq!(row.sent_at, None);
    }

    /// **R02：`/session-queue/jump` 的 failed 落库失败必须回带 itemId 的
    /// `unavailable{failed_persist_failed}`**（与 `/session-send` 同口径）。
    ///
    /// 缺陷形态：注入失败 → `mark_failed` 也写不进库（`QUEUE_FAILED_PERSIST_FAIL`）→
    /// 行既没变 failed 也没变 sent，仍是 reserved/pending。端点若回通用 failed
    /// （无 itemId、不轮询），行就永远不出现，用户无法撤回/编辑。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn r02_jump_on_failed_persist_failure_returns_unavailable() {
        let fake = FakeInjector::failing("定位终端失败：模拟");
        let store = crate::remote::pairing::DeviceStore::memory();
        // 阻断 failed_reason 写入（行既不能变 failed，也不会变 sent）
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER block_failed
                     BEFORE UPDATE OF failed_reason ON inject_queue
                     WHEN NEW.failed_reason IS NOT NULL
                     BEGIN SELECT RAISE(ABORT, 'failed blocked'); END;",
                )
            })
            .unwrap();
        let state = inject_state_with_store(fake.clone(), store.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let id = store.with(|c| {
            crate::database::dao::inject_queue::enqueue_conn(
                c,
                "sess_jump_failpersist",
                "claude",
                "d",
                "dev",
                "插队失败落库也失败",
                1000,
            )
        });
        let payload =
            serde_json::json!({ "sessionId": "sess_jump_failpersist", "itemId": id }).to_string();
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-queue/jump",
                Some("mam_device=mm"),
                Some(&payload),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
        assert_eq!(
            v["status"], "unavailable",
            "jump 的 failed 落库失败必须回带 itemId 的 unavailable：{body}"
        );
        assert_eq!(
            v["reason"],
            crate::inject::queue::REASON_FAILED_PERSIST_FAILED,
            "{body}"
        );
        assert_eq!(v["itemId"], id, "{body}");
        assert_eq!(v["position"], 1, "{body}");
        // 行仍在库里可见（未被藏成 failed）
        let row = store
            .with(|c| crate::database::dao::inject_queue::get_conn(c, id))
            .expect("行保留");
        assert_eq!(row.failed_reason, None);
        assert_eq!(row.sent_at, None);
    }

    /// **R02：撤回被屏障保护的条目时，屏障行必须随之消失**（屏障失去对象）；
    /// 且不得误删指向其它 item 的屏障。
    #[tokio::test]
    async fn r02_retract_clears_barrier_for_retracted_item() {
        use crate::database::dao::inject_relay_barrier;
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let id = state.store.with(|c| {
            crate::database::dao::inject_queue::enqueue_conn(
                c,
                "sess_retract_bar",
                "claude",
                "d",
                "dev",
                "被屏障保护的行",
                1000,
            )
        });
        // 屏障指向该条目
        state.store.with(|c| {
            inject_relay_barrier::upsert_barrier_conn(
                c,
                "sess_retract_bar",
                id,
                inject_relay_barrier::PHASE_AWAITING_TURN_START,
                10,
                "claude",
                "boot-A",
                inject_relay_barrier::COMMITTED_CONFIRMED,
                4242,
                1000,
            )
            .unwrap()
        });
        // 另一个会话的屏障（指向别的 item）不得受影响
        state.store.with(|c| {
            inject_relay_barrier::upsert_barrier_conn(
                c,
                "sess_other_bar",
                9999,
                inject_relay_barrier::PHASE_AWAITING_TERMINAL,
                10,
                "claude",
                "boot-A",
                inject_relay_barrier::COMMITTED_CONFIRMED,
                4242,
                1000,
            )
            .unwrap()
        });
        let payload =
            serde_json::json!({ "sessionId": "sess_retract_bar", "itemId": id }).to_string();
        let r = app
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
        assert!(
            state
                .store
                .with(|c| inject_relay_barrier::get_barrier_conn(c, "sess_retract_bar"))
                .is_none(),
            "被撤回条目的屏障必须删除（屏障失去对象）"
        );
        assert!(
            state
                .store
                .with(|c| inject_relay_barrier::get_barrier_conn(c, "sess_other_bar"))
                .is_some(),
            "其它会话的屏障不得被误删"
        );
        // R02 修复轮次 1：撤回 = 删行 + 删屏障同一事务
        assert!(
            state
                .store
                .with(|c| crate::database::dao::inject_queue::get_conn(c, id))
                .is_none(),
            "撤回后队列行必须消失"
        );
    }

    /// **R02 修复轮次 1：`/session-send` 的 barrier 提交失败 → `unavailable`
    /// `{barrier_persist_failed}`**（正文已写入、行保留占位）。
    ///
    /// 用 trigger 阻断屏障表的 **UPDATE**：显式路径的占位预写（`INSERT`）通过，正文
    /// 写入成功后的提交（upsert → `UPDATE`）失败 → `HeldReserved`。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn r02_send_reports_unavailable_when_barrier_commit_fails() {
        let fake = FakeInjector::ok();
        let store = crate::remote::pairing::DeviceStore::memory();
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER block_barrier_update
                     BEFORE UPDATE ON inject_relay_barriers
                     BEGIN SELECT RAISE(ABORT, 'barrier update blocked'); END;",
                )
            })
            .unwrap();
        let state = inject_state_with_store(fake.clone(), store.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_r02_sendfail","text":"屏障提交会失败"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
        assert_eq!(
            v["status"], "unavailable",
            "屏障提交失败必须回可地址化 unavailable：{body}"
        );
        assert_eq!(
            v["reason"],
            crate::inject::queue::HELD_REASON_BARRIER_PERSIST_FAILED,
            "{body}"
        );
        assert!(v["itemId"].as_i64().is_some_and(|id| id > 0), "{body}");
        assert!(
            v["position"].as_i64().is_some_and(|p| p >= 1),
            "行仍可见（保留占位）：{body}"
        );
        assert_eq!(
            fake.recorded(),
            vec![(53u32, "屏障提交会失败".to_string())],
            "正文必须恰写入一次（越界：复用 sess_send_ok 会让并行套件串键）"
        );
        // 行：占位保留、sent/failed 均未写
        let item_id = v["itemId"].as_i64().unwrap();
        let row = store
            .with(|c| crate::database::dao::inject_queue::get_conn(c, item_id))
            .expect("行保留");
        assert!(row.dispatch_reserved_at.is_some(), "占位必须保留");
        assert_eq!(row.sent_at, None);
        assert_eq!(row.failed_reason, None);
    }

    /// **R02 修复轮次 1：`/session-queue/jump` 的 barrier 提交失败 → `unavailable`
    /// `{barrier_persist_failed}`**（同口径）。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn r02_jump_reports_unavailable_when_barrier_commit_fails() {
        let fake = FakeInjector::ok();
        let store = crate::remote::pairing::DeviceStore::memory();
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER block_barrier_update
                     BEFORE UPDATE ON inject_relay_barriers
                     BEGIN SELECT RAISE(ABORT, 'barrier update blocked'); END;",
                )
            })
            .unwrap();
        let state = inject_state_with_store(fake.clone(), store.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let id = store.with(|c| {
            crate::database::dao::inject_queue::enqueue_conn(
                c,
                "sess_r02_jumpfail",
                "claude",
                "d",
                "dev",
                "插队屏障提交会失败",
                1000,
            )
        });
        let payload =
            serde_json::json!({ "sessionId": "sess_r02_jumpfail", "itemId": id }).to_string();
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-queue/jump",
                Some("mam_device=mm"),
                Some(&payload),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
        assert_eq!(v["status"], "unavailable", "{body}");
        assert_eq!(
            v["reason"],
            crate::inject::queue::HELD_REASON_BARRIER_PERSIST_FAILED,
            "{body}"
        );
        assert_eq!(v["itemId"], id, "{body}");
        assert_eq!(
            fake.recorded(),
            vec![(54u32, "插队屏障提交会失败".to_string())],
            "正文恰一次（独占会话，避免与其他 jump 用例串键）"
        );
        let row = store
            .with(|c| crate::database::dao::inject_queue::get_conn(c, id))
            .unwrap();
        assert!(row.dispatch_reserved_at.is_some());
        assert_eq!(row.sent_at, None);
    }

    /// `{status:"unavailable", itemId, position, reason:"stop_unverifiable"}`；
    /// **正文零注入**、行 held（GET session-queue 仍可见且 state=held）、审计只有
    /// deferred 痕迹（不是 failed/ok）。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn queue_jump_running_without_screen_returns_stop_unverifiable() {
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // 运行中入队（session-send 对黄态只入队，不直发）
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_b","text":"运行中插队"}"#),
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        let id = v["itemId"].as_i64().unwrap();
        assert_eq!(v["status"], "queued");

        let payload = serde_json::json!({ "sessionId": "sess_b", "itemId": id }).to_string();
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
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            v["status"], "unavailable",
            "未证实回合已停 → unavailable（不是 failed/queued/delivered）：{body}"
        );
        assert_eq!(v["itemId"], id);
        assert_eq!(v["position"], 1, "行 held，实时位次 1");
        assert_eq!(
            v["reason"],
            crate::inject::queue::HELD_REASON_STOP_UNVERIFIABLE,
            "无停止判据必须在 Esc 之前收口（原因码供前端 i18n）"
        );
        assert!(
            fake.recorded().is_empty(),
            "正文必须零注入（实际 {:?}）",
            fake.recorded()
        );
        assert!(
            fake.recorded_key_specs().is_empty(),
            "无停止判据不得先按 Esc（实际 {:?}）",
            fake.recorded_key_specs()
        );

        // 行 held 且可见：GET session-queue 必须带 state=held + reason
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-queue?session_id=sess_b",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let body = body_string(r).await;
        assert!(body.contains("运行中插队"), "held 行必须可见：{body}");
        assert!(
            body.contains("\"state\":\"held\""),
            "必须返回 held 状态：{body}"
        );
        assert!(
            body.contains(crate::inject::queue::HELD_REASON_STOP_UNVERIFIABLE),
            "必须返回 held 原因：{body}"
        );

        // 审计：Held 只写 deferred 痕迹；不得冒充 ok/failed
        let audits = state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits.len(), 2, "入队 queue|ok + Held deferred 各一条");
        assert_eq!(audits[0].action, "jump");
        assert_eq!(
            audits[0].result,
            format!(
                "deferred:{}",
                crate::inject::queue::HELD_REASON_STOP_UNVERIFIABLE
            )
        );
        assert_eq!(audits[1].action, "queue");
        assert_eq!(audits[1].result, "ok");
    }

    /// **F03 repair③ 端点锁**：屏读可用（有停止判据）但请求未带
    /// `interruptConfirmed:true` → 200 unavailable{interrupt_not_confirmed}，
    /// **零按键**。覆盖详情页状态漂移时后端不得偷偷打断。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn queue_jump_running_requires_interrupt_confirmation() {
        let fake = FakeInjector::ok();
        // 有屏读能力（预检查通过），但不会走到等停（未确认先收口）
        let state = inject_state_with_screen(
            fake.clone(),
            std::sync::Arc::new(|_, _| Some(vec!["  idle composer".to_string()])),
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_b","text":"运行中未确认"}"#),
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        let id = v["itemId"].as_i64().unwrap();

        // 缺 interruptConfirmed（默认 false）
        let payload = serde_json::json!({ "sessionId": "sess_b", "itemId": id }).to_string();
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
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["status"], "unavailable", "{body}");
        assert_eq!(
            v["reason"],
            crate::inject::queue::HELD_REASON_INTERRUPT_NOT_CONFIRMED
        );
        assert!(
            fake.recorded_key_specs().is_empty(),
            "未确认不得按 Esc（实际 {:?}）",
            fake.recorded_key_specs()
        );
        assert!(fake.recorded().is_empty(), "正文零注入");

        // 显式 false 同口径（防「只认缺省」实现）
        let payload = serde_json::json!({
            "sessionId": "sess_b",
            "itemId": id,
            "interruptConfirmed": false,
        })
        .to_string();
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-queue/jump",
                Some("mam_device=mm"),
                Some(&payload),
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(
            v["reason"],
            crate::inject::queue::HELD_REASON_INTERRUPT_NOT_CONFIRMED
        );
        assert!(fake.recorded_key_specs().is_empty());
    }

    /// **F03 repair round 3 端点锁 + R02 回执契约更新**：held 与 failed 两次 UPDATE
    /// 都失败 → 端点必须回**可地址化**的 `unavailable{itemId,position,
    /// reason:"held_persist_failed"}`（R02：三个落账失败码统一按 `/session-send`
    /// 口径回 unavailable，旧口径的 `failed{error}` 让前端不轮询、行永远不出现），
    /// item 进入进程内强制 held；列表按 held 呈现；sweep/reconcile 不领取；
    /// 显式 retract 可清。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn queue_held_double_persist_failure_forces_held_and_retract_clears() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn);
        crate::database::migration::migrate(&conn).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER block_held
             BEFORE UPDATE OF held_reason ON inject_queue
             BEGIN SELECT RAISE(ABORT, 'held blocked'); END;
             CREATE TRIGGER block_failed
             BEFORE UPDATE OF failed_reason ON inject_queue
             BEGIN SELECT RAISE(ABORT, 'failed blocked'); END;",
        )
        .unwrap();
        let store = crate::remote::pairing::DeviceStore::Owned(std::sync::Arc::new(
            std::sync::Mutex::new(conn),
        ));
        let fake = FakeInjector::ok();
        let state = inject_state_with_store(fake.clone(), store);
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // 运行中入队（session-send 黄态只入队）
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-send",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_b","text":"双写失败保留"}"#),
            ))
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["status"], "queued", "FIRST session-send 回执：{v}");
        let id = v["itemId"].as_i64().unwrap();

        // 运行中 claude + 无屏读 → Held(stop_unverifiable)；settle 写 held 失败、
        // 降级写 failed 也失败 → 强制 held + 明确错误
        let payload = serde_json::json!({
            "sessionId": "sess_b",
            "itemId": id,
            "interruptConfirmed": true,
        })
        .to_string();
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
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
        assert_eq!(
            v["status"], "unavailable",
            "双写失败必须回可地址化 unavailable（R02 口径）：{body}"
        );
        assert_eq!(
            v["reason"],
            crate::inject::queue::HELD_REASON_HELD_PERSIST_FAILED,
            "reason 必须为 held_persist_failed：{body}"
        );
        assert_eq!(v["itemId"], id, "回执必须指向被尝试的条目：{body}");
        assert!(
            fake.recorded().is_empty() && fake.recorded_key_specs().is_empty(),
            "零正文/零按键"
        );
        assert!(
            crate::inject::queue::is_forced_held_item(&state, id),
            "DB 双写失败后必须进入进程内强制 held"
        );

        // 列表仍按 held 呈现（state=held + held_persist_failed）
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-queue?session_id=sess_b",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let body = body_string(r).await;
        assert!(body.contains("\"state\":\"held\""), "{body}");
        assert!(body.contains("held_persist_failed"), "{body}");

        // sweep / reconcile 不得领取
        crate::inject::queue::sweep_if_pending(&state);
        crate::inject::queue::reconcile_once(&state);
        assert!(
            fake.recorded().is_empty(),
            "强制 held 行不得被自动路径重新领取：{:?}",
            fake.recorded()
        );
        assert!(crate::inject::queue::is_forced_held_item(&state, id));

        // 显式 retract 可清
        let payload = serde_json::json!({ "sessionId": "sess_b", "itemId": id }).to_string();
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
        assert!(
            !crate::inject::queue::is_forced_held_item(&state, id),
            "显式撤回必须清除强制 held"
        );
    }

    /// 与上方 HTTP 全链用例共享同一故障形态，但直接持久化队首，避开仅负责
    /// `/session-send` 的 routing 平台门。真实 jump / 列表 / sweep / reconcile /
    /// retract 均经 HTTP 或生产队列入口执行，Linux 也必须实际跑完这些断言。
    #[tokio::test]
    async fn queue_held_double_persist_failure_jump_and_retract_linux_executable() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn);
        crate::database::migration::migrate(&conn).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER block_held
             BEFORE UPDATE OF held_reason ON inject_queue
             BEGIN SELECT RAISE(ABORT, 'held blocked'); END;
             CREATE TRIGGER block_failed
             BEFORE UPDATE OF failed_reason ON inject_queue
             BEGIN SELECT RAISE(ABORT, 'failed blocked'); END;",
        )
        .unwrap();
        let store = crate::remote::pairing::DeviceStore::Owned(std::sync::Arc::new(
            std::sync::Mutex::new(conn),
        ));
        let fake = FakeInjector::ok();
        let state = inject_state_with_store(fake.clone(), store);
        persist_named_device(&state, "mm", "测试设备");
        let id = state.store.with(|c| {
            crate::database::dao::inject_queue::enqueue_conn(
                c,
                "sess_b",
                "claude",
                "mm",
                "测试设备",
                "双写失败保留",
                1,
            )
        });
        assert!(id > 0);
        let app = router(state.clone());
        let payload = serde_json::json!({
            "sessionId": "sess_b",
            "itemId": id,
            "interruptConfirmed": true,
        })
        .to_string();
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
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
        assert_eq!(
            v["status"], "unavailable",
            "双写失败必须回可地址化 unavailable（R02 口径）：{body}"
        );
        assert_eq!(
            v["reason"],
            crate::inject::queue::HELD_REASON_HELD_PERSIST_FAILED,
            "reason 必须为 held_persist_failed：{body}"
        );
        assert_eq!(v["itemId"], id, "回执必须指向被尝试的条目：{body}");
        assert!(
            fake.recorded().is_empty() && fake.recorded_key_specs().is_empty(),
            "零正文/零按键"
        );
        assert!(
            crate::inject::queue::is_forced_held_item(&state, id),
            "DB 双写失败后必须进入进程内强制 held"
        );

        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-queue?session_id=sess_b",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let body = body_string(r).await;
        assert!(body.contains("\"state\":\"held\""), "{body}");
        assert!(body.contains("held_persist_failed"), "{body}");

        crate::inject::queue::sweep_if_pending(&state);
        crate::inject::queue::reconcile_once(&state);
        assert!(
            fake.recorded().is_empty(),
            "强制 held 行不得被自动路径重新领取：{:?}",
            fake.recorded()
        );
        assert!(crate::inject::queue::is_forced_held_item(&state, id));

        let payload = serde_json::json!({ "sessionId": "sess_b", "itemId": id }).to_string();
        let r = app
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
        assert!(
            !crate::inject::queue::is_forced_held_item(&state, id),
            "显式撤回必须清除强制 held"
        );
    }

    /// **F03 repair round 5 / R01 修复轮 6 端点回归（docstring 按新语义同步）**：
    ///
    /// 流程：已有持久 held（`stop_unconfirmed`）→ 显式重试正文写入一次 → mark_sent
    /// 失败 → `/session-queue` 必须投影 `sent_persist_failed`，再次 jump 零正文返回
    /// `unavailable{sent_persist_failed}`；编辑/撤回仍可用。
    ///
    /// **落库后的真实行形态（不是旧口径）**：显式重试走
    /// `claim_dispatch_reserved_from_held_conn`——认领在**同一条 UPDATE** 里把
    /// `held_reason` 原子转成本次占位，所以 mark_sent 失败后行上是：
    /// - `held_reason = None`（旧 `stop_unconfirmed` 已被认领消费，不得残留——
    ///   残留会让投影与前端把「可能已发送」误显示成「可重试的旧原因」）；
    /// - `dispatch_reserved_at = Some(..)`（保留占位时间戳作「确已开始派发」的审计
    ///   证据；唯一的占位清空者是 mark_sent 成功）；
    /// - `recovery_reason = Some("sent_persist_failed")`（跨重启的唯一证据）；
    /// - `sent_at = None` / `failed_reason = None`（落账失败既不伪装送达也不伪装失败）。
    ///
    /// 投影优先级 `unknown(recovery) > reserved > held` 保证结果落在 `unknown` +
    /// `sent_persist_failed`，而不是 `reserved` 或旧 held。
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn queue_old_held_retry_sent_persist_failure_overrides_stale_reason() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn);
        crate::database::migration::migrate(&conn).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER block_sent
             BEFORE UPDATE OF sent_at ON inject_queue
             BEGIN SELECT RAISE(ABORT, 'sent blocked'); END;",
        )
        .unwrap();
        let store = crate::remote::pairing::DeviceStore::Owned(std::sync::Arc::new(
            std::sync::Mutex::new(conn),
        ));
        let fake = FakeInjector::ok();
        let state = inject_state_with_store(fake.clone(), store);
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // 已有持久 held（stop_unconfirmed）
        let id = state.store.with(|c| {
            let id = crate::database::dao::inject_queue::enqueue_conn(
                c,
                "sess_sentretry",
                "claude",
                "mm",
                "测试设备",
                "旧 held 重试正文",
                1000,
            );
            crate::database::dao::inject_queue::mark_held_conn(
                c,
                id,
                crate::inject::queue::HELD_REASON_STOP_UNCONFIRMED,
                None,
            )
            .unwrap();
            id
        });
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-queue?session_id=sess_sentretry",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let body = body_string(r).await;
        assert!(
            body.contains(crate::inject::queue::HELD_REASON_STOP_UNCONFIRMED),
            "{body}"
        );

        // 显式重试：正文写入一次，mark_sent 失败
        let payload = serde_json::json!({
            "sessionId": "sess_sentretry",
            "itemId": id,
            "interruptConfirmed": true,
        })
        .to_string();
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
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
        assert_eq!(
            v["status"], "unavailable",
            "sent 落账失败必须回带 itemId 的 unavailable（R02 口径）：{body}"
        );
        assert_eq!(
            v["reason"],
            crate::inject::queue::HELD_REASON_SENT_PERSIST_FAILED,
            "{body}"
        );
        assert_eq!(v["itemId"], id, "回执必须指向被尝试的条目：{body}");
        assert_eq!(
            fake.recorded(),
            vec![(30u32, "旧 held 重试正文".to_string())],
            "正文写入恰一次"
        );
        let row = state
            .store
            .with(|c| crate::database::dao::inject_queue::get_conn(c, id))
            .expect("行保留");
        // **R01 新语义（修复轮 5 更新）**：显式重试走
        // `claim_dispatch_reserved_from_held_conn`——认领时把旧 held 原子转成
        // 「本次占位」，所以 mark_sent 失败后行上不再是旧 held_reason，而是
        // 「占位 + recovery」。三者都要断言（不是放宽，而是按实际状态收紧）：
        // 旧 held 已清、本次占位在、recovery 已落、sent_at 未写。
        assert_eq!(
            row.held_reason, None,
            "认领已把旧 held_reason 转成占位（不得残留）"
        );
        assert!(
            row.dispatch_reserved_at.is_some(),
            "recovery 行保留占位时间戳作「确已开始派发」的审计证据"
        );
        assert_eq!(
            row.recovery_reason.as_deref(),
            Some(crate::inject::queue::RECOVERY_REASON_SENT_PERSIST_FAILED),
            "mark_sent 失败必须持久化 recovery（重启后唯一证据）"
        );
        assert_eq!(row.sent_at, None);
        assert_eq!(row.failed_reason, None, "落账失败不得伪装成 failed");

        // 列表投影必须覆盖旧 held_reason，显示 sent_persist_failed。
        // **R01 起状态是 `unknown`**（正文可能已写入、结果待核对），不再是 held——
        // held 语义专指「正文确定未写入」，混用会让前端误以为可以重试。
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-queue?session_id=sess_sentretry",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let body = body_string(r).await;
        assert!(body.contains("\"state\":\"unknown\""), "{body}");
        assert!(
            body.contains(crate::inject::queue::HELD_REASON_SENT_PERSIST_FAILED),
            "列表必须优先投影 sent_persist_failed：{body}"
        );
        assert!(
            !body.contains(crate::inject::queue::HELD_REASON_STOP_UNCONFIRMED),
            "不得再显示旧 held_reason：{body}"
        );

        // 再次普通 jump → 零正文 Held(sent_persist_failed)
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
        let body = body_string(r).await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["status"], "unavailable", "{body}");
        assert_eq!(
            v["reason"],
            crate::inject::queue::HELD_REASON_SENT_PERSIST_FAILED
        );
        assert_eq!(
            fake.recorded(),
            vec![(30u32, "旧 held 重试正文".to_string())],
            "再次 jump 必须零新增正文"
        );

        // 撤回仍可用并清强制 held
        let payload =
            serde_json::json!({ "sessionId": "sess_sentretry", "itemId": id }).to_string();
        let r = app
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
        assert!(!crate::inject::queue::is_forced_held_item(&state, id));
    }

    /// **F03 repair round 2② 端点锁**：显式重试 held 行遇 in-flight 忙（Deferred）→
    /// 回 queued、held 保持；不得在入口先清 held（否则守卫释放后会被自动领取）。
    #[tokio::test]
    async fn queue_held_jump_busy_keeps_held() {
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // 独占 id（不在夹具/其他用例），守卫持到测尾
        let id = state.store.with(|c| {
            let id = crate::database::dao::inject_queue::enqueue_conn(
                c,
                "sess_heldbusy",
                "claude",
                "mm",
                "测试设备",
                "忙时保留行",
                1000,
            );
            crate::database::dao::inject_queue::mark_held_conn(
                c,
                id,
                crate::inject::queue::HELD_REASON_STOP_UNCONFIRMED,
                None,
            )
            .unwrap();
            id
        });
        let _busy = crate::inject::queue::try_acquire_inflight("sess_heldbusy").unwrap();
        let payload = serde_json::json!({
            "sessionId": "sess_heldbusy",
            "itemId": id,
            "interruptConfirmed": true,
        })
        .to_string();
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
        let body = body_string(r).await;
        assert!(body.contains("\"status\":\"queued\""), "{body}");
        assert!(fake.recorded().is_empty(), "守卫忙不得注入");
        // held 仍在（GET 列表可见 state=held + 原因）
        let r = app
            .oneshot(req(
                "GET",
                "/m/api/v1/session-queue?session_id=sess_heldbusy",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let body = body_string(r).await;
        assert!(body.contains("\"state\":\"held\""), "{body}");
        assert!(
            body.contains(crate::inject::queue::HELD_REASON_STOP_UNCONFIRMED),
            "Deferred 早退不得清 held：{body}"
        );
    }

    /// **F03 repair⑤ 端点锁**：held 行在 `/session-queue` 可见（state+reason）、
    /// 可撤回；显式 jump 重试会清 held 并只发一次。
    #[tokio::test]
    async fn queue_held_row_list_retract_and_explicit_retry() {
        let fake = FakeInjector::ok();
        let state = inject_state(fake.clone());
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // 直接造 held 行（可输入态 sess_held；零真实目录）
        let id = state.store.with(|c| {
            let id = crate::database::dao::inject_queue::enqueue_conn(
                c,
                "sess_held",
                "claude",
                "mm",
                "测试设备",
                "保留待处理",
                1000,
            );
            crate::database::dao::inject_queue::mark_held_conn(
                c,
                id,
                crate::inject::queue::HELD_REASON_STOP_UNVERIFIABLE,
                None,
            )
            .unwrap();
            id
        });
        // GET：held 可见 + state/reason
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-queue?session_id=sess_held",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let body = body_string(r).await;
        assert!(body.contains("保留待处理"), "{body}");
        assert!(body.contains("\"state\":\"held\""), "{body}");
        assert!(
            body.contains(crate::inject::queue::HELD_REASON_STOP_UNVERIFIABLE),
            "{body}"
        );

        // 显式 jump 重试：interruptConfirmed=true（可输入态本不要求，但客户端会传）
        let payload = serde_json::json!({
            "sessionId": "sess_held",
            "itemId": id,
            "interruptConfirmed": true,
        })
        .to_string();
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
        let body = body_string(r).await;
        assert!(
            body.contains("\"status\":\"delivered\""),
            "显式重试 held 行应直达送达：{body}"
        );
        assert_eq!(
            fake.recorded(),
            vec![(28u32, "保留待处理".to_string())],
            "只发一次"
        );
        let row = state
            .store
            .with(|c| crate::database::dao::inject_queue::get_conn(c, id))
            .expect("行保留");
        assert!(row.sent_at.is_some(), "送达后 mark_sent");
        assert_eq!(row.held_reason, None, "显式重试清 held");

        // 另造一条 held 行验证撤回
        let id2 = state.store.with(|c| {
            let id = crate::database::dao::inject_queue::enqueue_conn(
                c,
                "sess_held",
                "claude",
                "mm",
                "测试设备",
                "保留可撤回",
                1001,
            );
            crate::database::dao::inject_queue::mark_held_conn(
                c,
                id,
                crate::inject::queue::HELD_REASON_TARGET_CHANGED,
                None,
            )
            .unwrap();
            id
        });
        let payload = serde_json::json!({ "sessionId": "sess_held", "itemId": id2 }).to_string();
        let r = app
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
        assert!(
            state
                .store
                .with(|c| crate::database::dao::inject_queue::get_conn(c, id2))
                .is_none(),
            "held 行必须可撤回"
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
        if cfg!(target_os = "macos") {
            assert!(options.is_empty(), "无屏读时只读");
        } else {
            assert_eq!(options.len(), 2);
            assert_eq!(options[0]["id"], "approve");
            assert_eq!(options[0]["label"], "允许");
            assert_eq!(options[1]["id"], "reject");
            assert_eq!(options[1]["label"], "拒绝");
        }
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
        assert_eq!(
            options.len(),
            if cfg!(target_os = "macos") { 0 } else { 2 },
            "标记可显示审批；macOS 无屏读时保持只读"
        );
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
        if cfg!(target_os = "macos") {
            assert_eq!(r.status(), 404, "无屏读时拒绝映射键");
            assert!(fake.recorded_keys().is_empty());
            return;
        }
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

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn macos_approval_receipt_requires_readable_screen_and_no_fallback_keys() {
        let no_screen_fake = FakeInjector::ok();
        let no_screen_state = approve_state(no_screen_fake.clone(), Some(APPROVE_HIT_MSG));
        persist_named_device(&no_screen_state, "mm", "测试设备");
        let denied = router(no_screen_state)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_approve_macos_round1","optionId":"dialog:1"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(denied.status(), 404);
        assert!(no_screen_fake.recorded_keys().is_empty());
        let list_fake = FakeInjector::ok();
        let mut list_state = approve_state(list_fake.clone(), Some(APPROVE_HIT_MSG));
        Arc::get_mut(&mut list_state).unwrap().screen_probe = std::sync::Arc::new(|_, _| {
            Some(vec!["1. ordinary item".into(), "2. another item".into()])
        });
        persist_named_device(&list_state, "mm", "测试设备");
        let list_app = router(list_state);
        let list_response = list_app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-approve-options?session_id=sess_a",
                Some("mam_device=mm"),
                None,
            ))
            .await
            .unwrap();
        let list_body: serde_json::Value =
            serde_json::from_str(&body_string(list_response).await).unwrap();
        assert!(list_body["options"].as_array().unwrap().is_empty());
        let list_denied = list_app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_approve_macos_round1","optionId":"dialog:1"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(list_denied.status(), 404);
        assert!(list_fake.recorded_keys().is_empty());
        for outcome in ["unavailable", "gone", "present"] {
            let fake = FakeInjector::ok();
            let mut state = approve_state(fake.clone(), Some(APPROVE_HIT_MSG));
            let reads = std::sync::atomic::AtomicUsize::new(0);
            Arc::get_mut(&mut state).unwrap().screen_probe = std::sync::Arc::new(move |_, _| {
                let call = reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let dialog = || {
                    vec![
                        "Would you like to proceed?".into(),
                        "❯ 1. Yes".into(),
                        "  2. No".into(),
                        "Esc to cancel".into(),
                    ]
                };
                if call == 0 {
                    return Some(dialog());
                }
                match outcome {
                    "gone" => Some(vec!["normal screen".into()]),
                    "present" => Some(dialog()),
                    _ => None,
                }
            });
            persist_named_device(&state, "mm", "测试设备");
            let response = router(state)
                .oneshot(req(
                    "POST",
                    "/m/api/v1/session-approve",
                    Some("mam_device=mm"),
                    Some(r#"{"sessionId":"sess_approve_macos_round1","optionId":"dialog:1"}"#),
                ))
                .await
                .unwrap();
            let body: serde_json::Value =
                serde_json::from_str(&body_string(response).await).unwrap();
            assert_eq!(
                body["status"],
                if outcome == "gone" {
                    "key_sent"
                } else {
                    "failed"
                },
                "{outcome}"
            );
            assert_eq!(
                fake.recorded_keys(),
                vec![(2810u32, "1".to_string())],
                "{outcome}"
            );
        }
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
        if cfg!(target_os = "macos") {
            assert_eq!(r.status(), 404, "无屏读时拒绝映射键");
            assert!(fake.recorded_keys().is_empty());
            return;
        }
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
        if cfg!(target_os = "macos") {
            assert_eq!(r.status(), 404, "无屏读时拒绝映射键");
            assert!(fake.recorded_keys().is_empty());
            return;
        }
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
        let mut state = approve_state(fake.clone(), Some(APPROVE_HIT_MSG));
        if cfg!(target_os = "macos") {
            Arc::get_mut(&mut state).unwrap().screen_probe = std::sync::Arc::new(|_, _| {
                Some(vec![
                    "Would you like to proceed?".into(),
                    "❯ 1. Yes".into(),
                    "2. No".into(),
                    "Esc to cancel".into(),
                ])
            });
        }
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let _busy = crate::inject::queue::try_acquire_inflight("sess_p").unwrap();
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(if cfg!(target_os = "macos") {
                    r#"{"sessionId":"sess_p","optionId":"dialog:1"}"#
                } else {
                    r#"{"sessionId":"sess_p","optionId":"approve"}"#
                }),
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
        let mut state = approve_state(fake.clone(), Some(APPROVE_HIT_MSG));
        if cfg!(target_os = "macos") {
            let reads = std::sync::atomic::AtomicUsize::new(0);
            Arc::get_mut(&mut state).unwrap().screen_probe = std::sync::Arc::new(move |_, _| {
                if reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    Some(vec![
                        "Would you like to proceed?".into(),
                        "❯ 1. Yes".into(),
                        "2. No".into(),
                        "Esc to cancel".into(),
                    ])
                } else {
                    Some(vec!["normal screen".into()])
                }
            });
        }
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(if cfg!(target_os = "macos") {
                    r#"{"sessionId":"sess_q","optionId":"dialog:1"}"#
                } else {
                    r#"{"sessionId":"sess_q","optionId":"approve"}"#
                }),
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
                if cfg!(target_os = "macos") { "1" } else { "y" }.to_string(),
                crate::inject::families::TuiFamily::Crossterm
            )],
            "审批按键必须携带 codex 的 B 族（Crossterm）规格送达注入器"
        );
        assert_eq!(
            fake.recorded_keys(),
            vec![(
                24u32,
                if cfg!(target_os = "macos") { "1" } else { "y" }.to_string()
            )],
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
            fresh_session_snapshot: Box::new(move || {
                crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                    sessions: sessions.clone(),
                    total_count: sessions.len(),
                    waiting_count: 0,
                })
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
            // 测试夹具默认下发稳定 hostId：C04/R05 之后，确认类端点会拿它
            // 与请求携带的 `expectedHostId` 比对（缺字段/空串同样 409；测试请求经
            // `req()` 自动补齐夹具 hostId）。
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": {
                        "hostId": "test-host-stable",
                        "name": "test-host",
                        "platform": "macos",
                        "version": "0.0.0-test",
                    }
                })
            }),
            confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
            message_source,
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(
                |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
            ),
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            desktop_language: Default::default(),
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
            fresh_session_snapshot: Box::new(move || {
                crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                    sessions: vec![session.clone()],
                    total_count: 1,
                    waiting_count: 0,
                })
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
            // 测试夹具默认下发稳定 hostId：C04/R05 之后，确认类端点会拿它
            // 与请求携带的 `expectedHostId` 比对（缺字段/空串同样 409；测试请求经
            // `req()` 自动补齐夹具 hostId）。
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": {
                        "hostId": "test-host-stable",
                        "name": "test-host",
                        "platform": "macos",
                        "version": "0.0.0-test",
                    }
                })
            }),
            confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(
                |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
            ),
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            desktop_language: Default::default(),
        });
        persist_named_device(&state, "mm", "测试设备");
        (state, inner, script)
    }

    /// **丁T5 端到端⑨（自由作答的工具面）→ 批次戊 E4/E5/E6 更新**：kimi（Other 行）
    /// /codex（Tab 备注）/opencode（own answer）均已升格走各自阶段机。本用例改钉
    /// opencode freeText 的**阶段机中止**：喂无 opencode 锚的屏（claude free_row 形态）
    /// → 第 1 段定位不到 own answer 行 → 200 failed{aborted:true}（零投递）。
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
                }),
                // kimi：同形（本机 wire 的 3 问题实录缩录为 2 题）
                "sess_az" => Ok(crate::remote::content::MessagesPage {
                    messages: vec![auq_tool_call(0, KIMI_TWO_Q_PAYLOAD)],
                    truncated: false,
                    cwd: None,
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
        };
        let mut state = question_state_with_msgs(
            fake.clone(),
            Box::new(move |_, sid: &str, _| {
                if sid == "sess_an" {
                    Ok(page.clone())
                } else {
                    Err("无消息".to_string())
                }
            }),
        );
        Arc::get_mut(&mut state).unwrap().screen_probe = std::sync::Arc::new(|_, _| {
            Some(vec![
                "Would you like to proceed?".into(),
                "❯ 1. Yes".into(),
                "2. No".into(),
                "Esc to cancel".into(),
            ])
        });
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
        };
        let mut state = question_state_with_msgs(
            fake.clone(),
            Box::new(move |_, sid: &str, _| {
                if sid == "sess_ar" {
                    Ok(page.clone())
                } else {
                    Err("无消息".to_string())
                }
            }),
        );
        Arc::get_mut(&mut state).unwrap().screen_probe = std::sync::Arc::new(|_, _| {
            Some(vec![
                "Would you like to proceed?".into(),
                "❯ 1. Yes".into(),
                "2. No".into(),
                "Esc to cancel".into(),
            ])
        });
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
        }
    }

    /// 计划之后有用户消息（"Implement the plan." 实机形态）→ 预期态清除
    fn codex_plan_consumed_page() -> crate::remote::content::MessagesPage {
        crate::remote::content::MessagesPage {
            messages: vec![user_msg(0), plan_msg(1, "# 计划"), user_msg(2), user_msg(3)],
            truncated: false,
            cwd: None,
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
                },
                tool_result_msg(4, "Exited plan mode."),
            ],
            truncated: false,
            cwd: None,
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
                        },
                    ],
                    truncated: false,
                    cwd: None,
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
        let mut state = question_state_with_msgs(
            fake.clone(),
            Box::new(|_, sid: &str, _| match sid {
                "sess_bh" => Ok(crate::remote::content::MessagesPage {
                    messages: vec![user_msg(0), plan_msg(1, "# 执行计划")],
                    truncated: false,
                    cwd: None,
                }),
                _ => Err("无消息".to_string()),
            }),
        );
        if cfg!(target_os = "macos") {
            let reads = std::sync::atomic::AtomicUsize::new(0);
            Arc::get_mut(&mut state).unwrap().screen_probe = std::sync::Arc::new(move |_, _| {
                if reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    Some(vec![
                        "Would you like to proceed?".into(),
                        "❯ 1. Yes".into(),
                        "2. No".into(),
                        "Esc to cancel".into(),
                    ])
                } else {
                    Some(vec!["normal screen".into()])
                }
            });
        }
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
                Some(if cfg!(target_os = "macos") {
                    r#"{"sessionId":"sess_bh","optionId":"dialog:1"}"#
                } else {
                    r#"{"sessionId":"sess_bh","optionId":"approve"}"#
                }),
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
        if cfg!(target_os = "macos") {
            assert_eq!(s1, 404, "无屏读时拒绝映射键");
        } else {
            assert_ne!(s1, 404, "Waiting 态映射存在 → 不该 no_mapping");
        }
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
                    &home, None, None, tool, sid, limit, false,
                )
            }),
        );
        persist_named_device(&state, "mm", "测试设备");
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
        if cfg!(target_os = "macos") {
            assert_eq!(r.status(), 404, "无屏读时拒绝自定义映射键");
            assert!(fake.recorded_keys().is_empty());
            return;
        }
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

    /// macOS 效果回查读取进程命令行。用 shell 内建 read 持有特征，直到守卫
    /// 离开作用域；不能用 `sleep 5`，shell 可能 exec sleep 而丢失特征，且固定
    /// 寿命在并行负载下可能先于探针结束。非 macOS 不启动进程。
    struct EffectDecoy(Option<std::process::Child>);

    impl Drop for EffectDecoy {
        fn drop(&mut self) {
            if let Some(child) = &mut self.0 {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    fn spawn_effect_decoy(resume_cmd: &str) -> EffectDecoy {
        if !cfg!(target_os = "macos") {
            return EffectDecoy(None);
        }
        let child = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("read -r _ # {resume_cmd}"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("启动效果回查暗桩失败");
        EffectDecoy(Some(child))
    }

    /// 每次调用生成独立标识，避免并行测试或不同测试进程的效果回查串命中。
    fn unique_open_session_id() -> String {
        format!("tuvis-test-{:032x}", rand::random::<u128>())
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
        open_state_with_session_id(spawner, home, "sess_m")
    }

    fn open_state_with_session_id(
        spawner: std::sync::Arc<crate::inject::resume::SpawnFn>,
        home: Option<std::path::PathBuf>,
        session_id: &str,
    ) -> Arc<RemoteState> {
        let mut sess_m = inj_sess(
            session_id,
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
            fresh_session_snapshot: Box::new(move || {
                crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                    sessions: sessions.clone(),
                    total_count: sessions.len(),
                    waiting_count: 0,
                })
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            resume_spawner: spawner,
            // C6：create 缝束缺省 stub（仅 session-create 用例就地覆盖）
            create_hub: create_hub_stub(),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(
                |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
            ),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            // 丁T3：本组测试的对话框在场探针缺省「无法判定」（None）——控制类注入
            // 照常投递；「在场即拒」的用例就地建 state 覆盖为假体（见 mode_switch_* 用例）
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": { "hostId": "test-host-stable", "name": "test-host", "platform": "linux" },
                    "enabledTools": ["claude", "codex", "workbuddy"]
                })
            }),
            confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            // T3：home_source 消费注入值（信任归一用例 = tempdir home；None = 跳过）
            home_source: Box::new(move || home.as_ref().map(|p| p.to_string_lossy().to_string())),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            desktop_language: Default::default(),
        })
    }

    /// R05：恢复动作同样先核对真实 hostId，错误主机不得调用恢复 spawner。
    #[tokio::test]
    async fn r05_open_rejects_confirmed_host_mismatch_before_spawn() {
        let spawner_rec = RecordingSpawner::new();
        let mut state = open_state(spawner_rec.seam());
        std::sync::Arc::get_mut(&mut state)
            .expect("独占 state")
            .host_source = Box::new(|| {
            serde_json::json!({
                "host": { "hostId": "host-b-stable", "name": "same-name", "platform": "linux" },
                "enabledTools": ["claude"]
            })
        });
        persist_named_device(&state, "dev-r05-open", "手机R05");
        let response = router(state)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open/guarded",
                Some("mam_device=dev-r05-open"),
                Some(
                    &serde_json::json!({
                        "sessionId": "sess_m",
                        "expectedHostId": "host-a-stable",
                        "agentType": "claude"
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), 409);
        assert!(
            spawner_rec.recorded().is_empty(),
            "host 不匹配时恢复 spawn 必须为零"
        );
    }

    #[tokio::test]
    async fn r05_open_missing_host_or_tool_identity_fails_closed_before_spawn() {
        let spawner_rec = RecordingSpawner::new();
        let mut missing_host = open_state(spawner_rec.seam());
        std::sync::Arc::get_mut(&mut missing_host)
            .expect("独占 state")
            .host_source = Box::new(|| serde_json::Value::Null);
        persist_named_device(&missing_host, "dev-r05-missing-host", "手机R05");
        let response = router(missing_host)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open/guarded",
                Some("mam_device=dev-r05-missing-host"),
                Some(r#"{"sessionId":"sess_m","expectedHostId":"","agentType":""}"#),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), 409);

        let valid_host = open_state(spawner_rec.seam());
        persist_named_device(&valid_host, "dev-r05-missing-tool", "手机R05");
        let response = router(valid_host)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open/guarded",
                Some("mam_device=dev-r05-missing-tool"),
                Some(
                    r#"{"sessionId":"sess_m","expectedHostId":"test-host-stable","agentType":""}"#,
                ),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), 400);
        assert!(spawner_rec.recorded().is_empty());
    }

    /// 一键 resume 出手：200 opening + no-store + spawner 收到命令表产物 +
    /// 审计 action=open result=ok；无 cookie → 403（PIN gate 照旧覆盖）
    #[tokio::test]
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        ignore = "注入平台门（inject/routing.rs）：仅 Windows/macOS 可注入，本测走注入链"
    )]
    async fn session_open_endpoint_opens_and_audits() {
        let session_id = unique_open_session_id();
        let resume_cmd = format!("claude --resume {session_id}");
        let request = serde_json::json!({
            "sessionId": session_id,
            "expectedHostId": "test-host-stable",
            "agentType": "claude"
        })
        .to_string();
        let spawner_rec = RecordingSpawner::new();
        let state = open_state_with_session_id(spawner_rec.seam(), None, &session_id);
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // 无 cookie → 403（nest 内层 gate 结构性覆盖新端点）
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open/guarded",
                None,
                Some(&request),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "session-open 必须过 PIN 门禁");
        // 有 cookie → 200 opening + no-store。暗桩在请求完成前保持存活，供
        // macOS 效果回查从进程表找到 resume 特征；非 macOS 平台 no-op。
        let _decoy = spawn_effect_decoy(&resume_cmd);
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open/guarded",
                Some("mam_device=mm"),
                Some(&request),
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
                    args.iter().any(|a| a == &resume_cmd),
                    "spawn 计划必须携带 claude 的 resume 命令：{:?}",
                    recorded[0]
                );
                // 评审 I1：cwd 进 spec（conhost 分支的 current_dir 消费点）
                assert_eq!(cwd, "/tmp/proj-m", "spawn 计划必须携带项目目录");
            }
            crate::inject::resume::SpawnSpec::MacosApplescript { script } => {
                // 平台对等：macOS 断言脚本载荷（cwd + resume 命令，对齐
                // dead_session_opens_from_archive 的 macOS 断言先例），Windows 臂原样。
                // 原此处 panic!（「Windows 运行时不得派发 AppleScript 变体」）在 macOS
                // 运行时必炸——本测试常红第二层根因，同批清除。
                assert!(
                    script.contains("/tmp/proj-m") && script.contains(&resume_cmd),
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
        assert_eq!(audits[0].session_id, session_id);
        assert_eq!(audits[0].device_name, "测试设备");
        assert_eq!(audits[0].agent_type, "claude");
    }

    /// 另一会话的暗桩不能让当前会话的真实效果回查误报成功。
    #[tokio::test]
    #[cfg(target_os = "macos")]
    async fn session_open_endpoint_does_not_match_another_sessions_decoy() {
        let session_id = unique_open_session_id();
        let other_session_id = unique_open_session_id();
        let _other_decoy = spawn_effect_decoy(&format!("claude --resume {other_session_id}"));
        // 通过相同端点走生产效果探针，先证明暗桩对自身 ID 可见。
        let control_spawner = RecordingSpawner::new();
        let control_state =
            open_state_with_session_id(control_spawner.seam(), None, &other_session_id);
        persist_named_device(&control_state, "mm", "测试设备");
        let control_request = serde_json::json!({
            "sessionId": other_session_id,
            "expectedHostId": "test-host-stable",
            "agentType": "claude"
        })
        .to_string();
        let control = router(control_state)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open/guarded",
                Some("mam_device=mm"),
                Some(&control_request),
            ))
            .await
            .unwrap();
        assert_eq!(control.status(), 200);
        let control_body = body_string(control).await;
        assert!(
            control_body.contains("\"status\":\"opening\""),
            "{control_body}"
        );
        assert_eq!(control_spawner.recorded().len(), 1);

        let spawner_rec = RecordingSpawner::new();
        let state = open_state_with_session_id(spawner_rec.seam(), None, &session_id);
        persist_named_device(&state, "mm", "测试设备");
        let request = serde_json::json!({
            "sessionId": session_id,
            "expectedHostId": "test-host-stable",
            "agentType": "claude"
        })
        .to_string();
        let response = router(state)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open/guarded",
                Some("mam_device=mm"),
                Some(&request),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let body = body_string(response).await;
        let result: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(result["status"], "failed", "{body}");
        assert_eq!(spawner_rec.recorded().len(), 2);
        let error = result["error"].as_str().expect("失败回执必须携带错误原因");
        assert!(error.contains("RESUME_ALL_CHANNELS_FAIL"), "{error}");
        assert!(error.contains("Terminal.app 出手后回查未命中"), "{error}");
        assert!(error.contains("iTerm2 出手后回查未命中"), "{error}");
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
                "/m/api/v1/session-open/guarded",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_n","expectedHostId":"test-host-stable","agentType":"claude"}"#),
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
        let session_id = unique_open_session_id();
        let resume_cmd = format!("claude --resume {session_id}");
        let request = serde_json::json!({
            "sessionId": session_id,
            "expectedHostId": "test-host-stable",
            "agentType": "claude"
        })
        .to_string();
        let state = open_state_with_session_id(
            spawner_rec.seam(),
            Some(home.path().to_path_buf()),
            &session_id,
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        // macOS 生产效果回查探针需要 argv 暗桩（opens_and_audits 同口径）；非 macOS no-op
        let _decoy = spawn_effect_decoy(&resume_cmd);
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open/guarded",
                Some("mam_device=mm"),
                Some(&request),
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
            crate::inject::resume::SpawnSpec::MacosApplescript { script } => {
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
        let session_id = unique_open_session_id();
        let resume_cmd = format!("claude --resume {session_id}");
        let request = serde_json::json!({
            "sessionId": session_id,
            "expectedHostId": "test-host-stable",
            "agentType": "claude"
        })
        .to_string();
        let state = open_state_with_session_id(
            spawner_rec.seam(),
            Some(home.path().to_path_buf()),
            &session_id,
        );
        persist_named_device(&state, "mm", "测试设备");
        let app = router(state.clone());
        let _decoy = spawn_effect_decoy(&resume_cmd);
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open/guarded",
                Some("mam_device=mm"),
                Some(&request),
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
            crate::inject::resume::SpawnSpec::MacosApplescript { script } => {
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
                "/m/api/v1/session-open/guarded",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_o","expectedHostId":"test-host-stable","agentType":"workbuddy"}"#),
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
                "/m/api/v1/session-open/guarded",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_zzz","expectedHostId":"test-host-stable","agentType":"claude"}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 404);
        assert_eq!(body_string(r).await, "{\"error\":\"no_session\"}");
        // 缺参 → 400
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-open/guarded",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":""}"#),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        assert!(spawner_rec.recorded().is_empty());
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
                "/m/api/v1/session-open/guarded",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_m","expectedHostId":"test-host-stable","agentType":"claude"}"#),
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
                "/m/api/v1/session-open/guarded",
                Some("mam_device=mm"),
                Some(r#"{"sessionId":"sess_m","expectedHostId":"test-host-stable","agentType":"claude"}"#),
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

            // C04：列表也必须带可信主机身份，前端消费前与已配对 hostId 对齐。
            assert_eq!(v["hostId"], TEST_HOST_ID);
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
            s.fresh_session_snapshot = Box::new(move || {
                crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                    sessions: vec![inj_sess(
                        "live-1",
                        crate::session::AgentType::Codex,
                        1,
                        crate::session::SessionStatus::Waiting,
                    )],
                    total_count: 1,
                    waiting_count: 0,
                })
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
            // C04：主机门先于目标参数校验；本用例只锁「无 session_id/all」→ 400，
            // 故携带夹具真实 hostId 让请求到达目标参数分支。缺失/错误主机负例见
            // session_archive_delete_host_guard_tests（独立文件）。
            let r = app
                .oneshot(req(
                    "DELETE",
                    &format!("/m/api/v1/sessions-archived/guarded?expectedHostId={TEST_HOST_ID}"),
                    Some("mam_device=arch"),
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 400);
        }

        /// DELETE 参数→缝映射（终审 Important：破坏性端点成功路径零自动化覆盖）——
        /// 记录型假体（Arc<Mutex<Vec>> 收参 + 固定返回 7）锁定四件事：
        /// ①`?session_id=s9`（+ 身份条件 agent_type=codex）→ 缝收到 `Some((s9, codex, 无目录))`；
        /// ②`?all=1&agent_type=all`（**显式全库令牌**）→ 收到 `None`；
        /// ③`?all=1&agent_type=codex`（具体工具批量）→ 收到 `Some((空ID, codex, None))`，
        /// **绝不传 `None`**——否则会跨工具清空全库（I6 缺陷，2026-12-03 修复）；
        /// ④`?all=1&session_id=s9`（冲突范围）→ **400 `conflicting_scope` 且缝零调用**
        /// （旧行为"all 优先静默放行"已废除）。响应形态
        /// `{"ok":true,"deleted":<假体返回值>}` 一并断言。
        /// 换缝沿用本模块 Arc::get_mut 先例；过闸沿用 persist_device + cookie 先例。
        /// C04：请求都携带夹具真实 hostId——主机门负例由独立文件覆盖，本用例
        /// 只锁参数映射，不重复混入主机语义。
        /// **I6（2026-12-02）**：单删与批量都必须带 `agent_type`（身份条件）；
        /// 缺身份 → 400 `identity_required` 且缝零调用（负例见 c04 独立文件）。
        /// **T01（2026-12-04）**：单删还必须带 `expected_last_seen`（用户确认的行
        /// 版本，随 target 透传到删除缝）；批量清空不绑定版本。缺版本 → 400
        /// `version_required`（负例见 `tests/c04_tool_scoped_targets.rs`）。
        #[tokio::test]
        async fn delete_param_mapping_and_all_precedence() {
            let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::<
                Option<(String, String, Option<String>, Option<String>)>,
            >::new()));
            let c2 = calls.clone();
            let mut st = test_state();
            let s = std::sync::Arc::get_mut(&mut st).expect("test_state 独占引用");
            s.archive_delete = std::sync::Arc::new(
                move |target: Option<&crate::database::ArchiveDeleteTarget>| {
                    c2.lock().expect("测试单线程持锁").push(target.map(|t| {
                        (
                            t.session_id.clone(),
                            t.agent_type.clone(),
                            t.project_path.clone(),
                            t.expected_last_seen.clone(),
                        )
                    }));
                    7 // 固定返回计数：响应 deleted 字段断言其来源是缝返回值
                },
            );
            persist_device(&st, "arch");
            let app = crate::remote::server::router(st);

            // ① 单 session_id（+ 工具身份 + 用户确认版本）→ Some("s9")
            let r = app
                .clone()
                .oneshot(req(
                    "DELETE",
                    &format!(
                        "/m/api/v1/sessions-archived/guarded?session_id=s9&expectedHostId={TEST_HOST_ID}&agent_type=codex&expected_last_seen=2026-12-01T00%3A00%3A00Z"
                    ),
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
                    &format!(
                        "/m/api/v1/sessions-archived/guarded?all=1&expectedHostId={TEST_HOST_ID}&agent_type=codex"
                    ),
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

            // ③ 双参同在 → 400，删除缝零调用
            let r = app
                .oneshot(req(
                    "DELETE",
                    &format!(
                        "/m/api/v1/sessions-archived/guarded?all=1&session_id=s9&expectedHostId={TEST_HOST_ID}&agent_type=codex"
                    ),
                    Some("mam_device=arch"),
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), 400);
            let body = axum::body::to_bytes(r.into_body(), usize::MAX)
                .await
                .unwrap();
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["error"], "conflicting_scope");

            let got = calls.lock().expect("测试单线程持锁");
            assert_eq!(got.len(), 2);
            assert_eq!(
                got[0].as_ref(),
                Some(&(
                    "s9".to_string(),
                    "codex".to_string(),
                    None,
                    Some("2026-12-01T00:00:00Z".to_string())
                )),
                "单删必须把身份条件与用户确认版本带给删除缝"
            );
            assert_eq!(
                got[1],
                Some((String::new(), "codex".to_string(), None, None))
            );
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
            s.fresh_session_snapshot = Box::new(move || {
                crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                    total_count: sessions.len(),
                    waiting_count: 0,
                    sessions: sessions.clone(),
                })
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
                s.fresh_session_snapshot = Box::new(move || {
                    crate::adapter::scan_bus::FreshSnapshot::from(
                        crate::session::SessionsResponse {
                            total_count: 1,
                            waiting_count: 0,
                            sessions: sessions.clone(),
                        },
                    )
                });
                s.board_hidden_ids = Box::new(|| vec!["alive-hidden".into()]);
                let seen = (chrono::Utc::now() - chrono::Duration::seconds(3600)).to_rfc3339();
                s.archive_source = Box::new(move || {
                    vec![crate::database::SessionArchiveRow {
                        session_id: "dead-old".into(),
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
                    "/m/api/v1/session-close/guarded",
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

        #[tokio::test]
        async fn close_rejects_app_form() {
            let sessions = vec![app_session("app-1", crate::session::SessionStatus::Idle)];
            let state = state_with_sessions(sessions);
            let app = router(state);
            let r = app
                .oneshot(req(
                    "POST",
                    "/m/api/v1/session-close/guarded",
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
                    "/m/api/v1/session-close/guarded",
                    Some("mam_device=bh"),
                    Some(r#"{"sessionId":"ghost","expectedHostId":"test-host-stable","agentType":"codex"}"#),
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
                let reads =
                    std::sync::Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
                let r2 = reads.clone();
                {
                    let s = std::sync::Arc::get_mut(&mut state).expect("独占");
                    s.board_hidden_hide = std::sync::Arc::new(move |id| {
                        h2.lock().unwrap().push(id.to_string());
                        1
                    });
                    s.unread_mark_read = std::sync::Arc::new(move |tool, id| {
                        r2.lock().unwrap().push((tool.to_string(), id.to_string()));
                    });
                }
                let app = router(state);
                for sid in ["app-g", "app-y"] {
                    let body = format!(r#"{{"sessionId":"{sid}"}}"#);
                    let r = app
                        .clone()
                        .oneshot(req(
                            "POST",
                            "/m/api/v1/session-hide/guarded",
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
                        ("codex".to_string(), "app-g".to_string()),
                        ("codex".to_string(), "app-y".to_string())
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
                    "/m/api/v1/session-hide/guarded",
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
                        "/m/api/v1/session-unhide/guarded",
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
                    state.unread_mark_read = std::sync::Arc::new(move |_, _| {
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
                        "/m/api/v1/session-hide/guarded",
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
                        "/m/api/v1/session-unhide/guarded",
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
                        "/m/api/v1/session-unhide/guarded",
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
        /// （codex resume 加独立会话 ID，命令表 codex 条目产物），回执 200 opening，出手恰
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
            let session_id = unique_open_session_id();
            let resume_cmd = format!("codex resume {session_id}");
            let request = serde_json::json!({
                "sessionId": session_id,
                "expectedHostId": "test-host-stable",
                "agentType": "codex"
            })
            .to_string();
            let row = SessionArchiveRow {
                session_id: session_id.clone(),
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
            let expected_cmd = resume_cmd.clone();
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
                        if cwd == "/tmp/proj-dead" && args.iter().any(|a| a.contains(&expected_cmd))
                        {
                            Ok(())
                        } else {
                            Err(format!("payload 不含归档 cwd/resume 命令: {cwd} {args:?}"))
                        }
                    } else {
                        // macOS 分支：断言 AppleScript 脚本全文携带归档 cwd/resume 命令
                        let crate::inject::resume::SpawnSpec::MacosApplescript { script } = spec
                        else {
                            return Err("macOS 应收 MacosApplescript spec".into());
                        };
                        if !(script.contains("/tmp/proj-dead") && script.contains(&expected_cmd)) {
                            return Err(format!("payload 不含归档 cwd/resume 命令: {script}"));
                        }
                        Ok(())
                    }
                });
            let _decoy = super::spawn_effect_decoy(&resume_cmd);
            let app = fallback_state(vec![row], spawner);
            let r = app
                .oneshot(req(
                    "POST",
                    "/m/api/v1/session-open/guarded",
                    Some("mam_device=arch"),
                    Some(&request),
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
                    "/m/api/v1/session-open/guarded",
                    Some("mam_device=arch"),
                    Some(r#"{"sessionId":"ghost","expectedHostId":"test-host-stable","agentType":"codex"}"#),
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
            fresh_session_snapshot: Box::new(move || {
                crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                    sessions: vec![session.clone()],
                    total_count: 1,
                    waiting_count: 0,
                })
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
            // C04 / C-1：附件上传是跨宿主写——门要求宿主身份在场；夹具给稳定 hostId
            // （与 `TEST_HOST_ID` 同源），与其它端点夹具一致。
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": {
                        "hostId": crate::remote::server::tests::TEST_HOST_ID,
                        "name": "t",
                        "platform": "macos",
                        "version": "0.0.0-test"
                    },
                    "enabledTools": ["claude"]
                })
            }),
            confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(
                |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
            ),
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            desktop_language: Default::default(),
        })
    }

    fn attach_req(uri: &str, cookie: Option<&str>, body: Body) -> axum::http::Request<Body> {
        // C04 / C-1：上传是跨宿主写——门要求宿主 + 工具身份在场。夹具补齐
        // （缺身份 / 错工具的反例见 c04 独立文件）。
        let uri = with_fixture_query_identity("POST", uri);
        let mut b = axum::http::Request::builder()
            .method("POST")
            .uri(uri.as_str())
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
    async fn attachment_upload_uses_raw_20_mib_boundary_for_every_file_kind() {
        let proj = attach_tempdir();
        let state = attach_state(proj.path().to_path_buf(), false);
        persist_named_device(&state, "mm", "测试设备");
        for name in ["plain.txt", "image.png", "scan.tiff", "missing-mime.bin"] {
            for size in [
                crate::remote::attachments::MAX_ATTACHMENT_BYTES - 1,
                crate::remote::attachments::MAX_ATTACHMENT_BYTES,
            ] {
                let uri =
                    format!("/m/api/v1/session-attachment?session_id=sess_att&name={size}-{name}");
                let response = router(state.clone())
                    .oneshot(attach_req(
                        &uri,
                        Some("mam_device=mm"),
                        Body::from(vec![0u8; size]),
                    ))
                    .await
                    .unwrap();
                assert_eq!(response.status(), 200, "{name} 的 {size} 字节必须接受");
            }
            let uri = format!("/m/api/v1/session-attachment?session_id=sess_att&name=over-{name}");
            let response = router(state.clone())
                .oneshot(attach_req(
                    &uri,
                    Some("mam_device=mm"),
                    Body::from(vec![
                        0u8;
                        crate::remote::attachments::MAX_ATTACHMENT_BYTES + 1
                    ]),
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), 413, "{name} 超过一字节必须拒绝");
        }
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
        // 413 too_large：超 20MB（DefaultBodyLimit 硬兜底）；复用已注册设备的 state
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
            fresh_session_snapshot: {
                let s = codex_sess.clone();
                Box::new(move || {
                    crate::adapter::scan_bus::FreshSnapshot::from(
                        crate::session::SessionsResponse {
                            sessions: vec![s.clone()],
                            total_count: 1,
                            waiting_count: 0,
                        },
                    )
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
            // macOS 守卫以屏读帧为权威源。
            screen_probe: dialog_probe_as_synthetic_screen(std::sync::Arc::new(|_, _| {
                Some(real_dialog_fixture())
            })),
            // 测试夹具默认下发稳定 hostId：C04/R05 之后，确认类端点会拿它
            // 与请求携带的 `expectedHostId` 比对（缺字段/空串同样 409；测试请求经
            // `req()` 自动补齐夹具 hostId）。
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": {
                        "hostId": "test-host-stable",
                        "name": "test-host",
                        "platform": "macos",
                        "version": "0.0.0-test",
                    }
                })
            }),
            confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(
                |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
            ),
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            desktop_language: Default::default(),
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
        assert!(
            body.contains(if cfg!(target_os = "macos") {
                "\"dialogChecked\":false"
            } else {
                "\"dialogChecked\":true"
            }),
            "{body}"
        );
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
                highlighted: true,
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
        assert_eq!(
            options.len(),
            if cfg!(target_os = "macos") { 0 } else { 2 },
            "macOS 无屏读时只读，其余平台沿用映射表"
        );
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
            fresh_session_snapshot: Box::new(move || {
                crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                    sessions: vec![session.clone()],
                    total_count: 1,
                    waiting_count: 0,
                })
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector,
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            // C6：create 缝束缺省 stub（任务簿+发现/pid/工具探测/步距缝），仅
            // session-create 用例就地覆盖
            create_hub: create_hub_stub(),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            dialog_probe: dialog_probe.clone(),
            screen_probe: dialog_probe_as_synthetic_screen(dialog_probe),
            // 测试夹具默认下发稳定 hostId：C04/R05 之后，确认类端点会拿它
            // 与请求携带的 `expectedHostId` 比对（缺字段/空串同样 409；测试请求经
            // `req()` 自动补齐夹具 hostId）。
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": {
                        "hostId": "test-host-stable",
                        "name": "test-host",
                        "platform": "macos",
                        "version": "0.0.0-test",
                    }
                })
            }),
            confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(
                |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
            ),
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            desktop_language: Default::default(),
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
            fresh_session_snapshot: Box::new(move || {
                crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                    sessions: vec![session.clone()],
                    total_count: 1,
                    waiting_count: 0,
                })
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
            // 测试夹具默认下发稳定 hostId：C04/R05 之后，确认类端点会拿它
            // 与请求携带的 `expectedHostId` 比对（缺字段/空串同样 409；测试请求经
            // `req()` 自动补齐夹具 hostId）。
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": {
                        "hostId": "test-host-stable",
                        "name": "test-host",
                        "platform": "macos",
                        "version": "0.0.0-test",
                    }
                })
            }),
            confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(
                |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
            ),
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            desktop_language: Default::default(),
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
            dialog_probe.clone(),
            // 对话框假体要同时提供屏读帧，以覆盖 macOS 守卫。
            dialog_probe_as_synthetic_screen(dialog_probe),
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
            fresh_session_snapshot: Box::new(move || {
                crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                    sessions: vec![session.clone()],
                    total_count: 1,
                    waiting_count: 0,
                })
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
            // 测试夹具默认下发稳定 hostId：C04/R05 之后，确认类端点会拿它
            // 与请求携带的 `expectedHostId` 比对（缺字段/空串同样 409；测试请求经
            // `req()` 自动补齐夹具 hostId）。
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": {
                        "hostId": "test-host-stable",
                        "name": "test-host",
                        "platform": "macos",
                        "version": "0.0.0-test",
                    }
                })
            }),
            confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(
                |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
            ),
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（既有用例零影响；配对打标/提示用例就地覆盖）
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            desktop_language: Default::default(),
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
    #[tokio::test]
    async fn session_mode_reports_single_axis_for_opencode() {
        let (state, sid) = mode_state_with_status(
            "sess_t4_get_oc",
            crate::session::AgentType::OpenCode,
            83,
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
            let probe = scripted_screen_probe(if cfg!(target_os = "macos") {
                vec![
                    Some(pre.clone()),
                    Some(pre.clone()),
                    Some(pre.clone()),
                    Some(after.clone()),
                ]
            } else {
                vec![Some(pre.clone()), Some(pre.clone()), Some(after.clone())]
            });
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
        let stale = screen_lines(&[
            "────────────────────────",
            ">",
            "  ⏸ manual mode on · ? for shortuts ·←for agents",
        ]);
        let fresh = screen_lines(&[
            "────────────────────────",
            ">",
            "  ⏵⏵ accept edits on (shift+tab to cycle) · ← for agents",
        ]);
        // 屏序列：① 切档前的 before（注入前的单次快照，D20(c) 例外）读到默认档；
        // ② 投递后第一拍仍是旧档（重绘未及——观察① 的形态）；③ 第二拍拍到目标档
        let probe = scripted_screen_probe(if cfg!(target_os = "macos") {
            vec![
                Some(stale.clone()),
                Some(stale.clone()),
                Some(stale),
                Some(fresh),
            ]
        } else {
            vec![Some(stale.clone()), Some(stale), Some(fresh)]
        });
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
        let stale = screen_lines(&[
            "────────────────────────",
            ">",
            "  ⏸ manual mode on · ? for shortuts ·←for agents",
        ]);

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
        let stale = screen_lines(&[
            "────────────────────────",
            ">",
            "  ⏸ manual mode on · ? for shortuts ·←for agents",
        ]);
        let fresh = screen_lines(&[
            "────────────────────────",
            ">",
            "  ⏵⏵ accept edits on (shift+tab to cycle) · ← for agents",
        ]);
        let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reads_for_probe = reads.clone();
        let pos = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let probe: std::sync::Arc<crate::remote::server::ScreenProbeFn> =
            std::sync::Arc::new(move |_sid: &str, _pid: u32| {
                reads_for_probe.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let i = pos.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // 0 = before 快照（旧档）；1 = 回读首拍（仍是旧档，重绘未及）；
                // 2 起 = 目标档（命中 → 停止轮询，不再读）
                if i <= if cfg!(target_os = "macos") { 2 } else { 1 } {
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
            if cfg!(target_os = "macos") { 4 } else { 3 },
            "before 快照、macOS 对话框守卫及回读两拍（第二拍命中即停）"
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
            if cfg!(target_os = "macos") { 2 } else { 1 },
            "before 快照与 macOS 对话框守卫；投递未成功则回读段不启动：{v}"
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
        create_state_with_spawner(
            hub,
            injector,
            screens,
            host,
            sessions,
            archive,
            std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
        )
    }

    /// 可注入起窗缝的 state 构造（C-7 基线回归用）：其余字段与 [`create_state`]
    /// 完全同形——「零起窗」断言需要观察真实生产管线的 spawn 调用次数。
    fn create_state_with_spawner(
        hub: std::sync::Arc<CreateTaskHub>,
        injector: std::sync::Arc<dyn crate::inject::engine::Injector>,
        screens: Vec<Vec<String>>,
        host: serde_json::Value,
        sessions: Vec<crate::session::Session>,
        archive: Vec<crate::database::SessionArchiveRow>,
        resume_spawner: std::sync::Arc<crate::inject::resume::SpawnFn>,
    ) -> Arc<RemoteState> {
        let mut host = host;
        if let Some(host_object) = host.get_mut("host").and_then(|value| value.as_object_mut()) {
            host_object
                .entry("hostId".to_string())
                .or_insert_with(|| serde_json::json!("test-host-stable"));
        }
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
            fresh_session_snapshot: Box::new(move || {
                crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                    sessions: sessions.clone(),
                    total_count: sessions.len(),
                    waiting_count: 0,
                })
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector,
            resume_spawner,
            create_hub: hub,
            capability_table: crate::inject::capability::new_table(),
            archive_source: Box::new(move || archive.clone()),
            archive_delete: std::sync::Arc::new(
                |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
            ),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(move |_, _| q.lock().unwrap().pop_front()),
            host_source: Box::new(move || host.clone()),
            confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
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
            desktop_language: Default::default(),
        })
    }

    /// 缺省 host 载荷（enabledTools 含 claude——合法用例的工具门放行形态）
    fn create_host_default() -> serde_json::Value {
        serde_json::json!({
            "host": { "hostId": "test-host-stable", "name": "test-host", "platform": "windows", "version": "0.0.0-test" },
            "enabledTools": ["claude"]
        })
    }

    /// 轮询至任务终态（测试侧协调；假缝下瞬时到达——3s 超时 = 管线卡死即断言失败）
    fn wait_terminal(hub: &CreateTaskHub, id: u64) -> CreateTaskShared {
        wait_terminal_within(hub, id, 600)
    }

    /// 可调等待轮数的终态等待（每轮 5ms）。端到端多段管线用例用更长窗口。
    fn wait_terminal_within(hub: &CreateTaskHub, id: u64, rounds: u32) -> CreateTaskShared {
        for _ in 0..rounds {
            if let Some(t) = hub.snapshot(id) {
                if t.phase == "done" || t.phase == "failed" {
                    return t;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("任务 {id} 未在 {}s 内到达终态", rounds as f64 * 0.005);
    }

    /// 审计行过滤助手
    fn audit_rows_of(state: &Arc<RemoteState>) -> Vec<crate::database::dao::write_audit::AuditRow> {
        state
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 100))
    }

    /// 轮询审计行至谓词满足：管线先发布内存相位、后落审计/落账，终态可见与
    /// 审计行入库之间有极短窗口——直接读会竞态假红。
    fn wait_audit_rows_until(
        state: &Arc<RemoteState>,
        pred: impl Fn(&[crate::database::dao::write_audit::AuditRow]) -> bool,
    ) -> Vec<crate::database::dao::write_audit::AuditRow> {
        for _ in 0..600 {
            let rows = audit_rows_of(state);
            if pred(&rows) {
                return rows;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("审计行未在 3s 内满足断言条件");
    }

    /// 读取持久化的创建请求记录（C05 断言 done/failed/uncertain 落账用）。
    fn persisted_create_request(
        state: &Arc<RemoteState>,
        request_id: &str,
    ) -> Option<serde_json::Value> {
        state
            .store
            .with(|conn| {
                crate::database::dao::settings::try_get_setting_conn(
                    conn,
                    &format!("remote.create_request.{request_id}"),
                )
                .ok()
                .flatten()
            })
            .and_then(|raw| serde_json::from_str(&raw).ok())
    }

    /// C05 通用屏序：claude 信任框处置（down,enter）→ idle 双读确认 → 注入首句。
    fn create_claude_ready_screens() -> Vec<Vec<String>> {
        vec![
            vec![
                "Quick safety check: Is this a project you created or one you trust?".into(),
                "❯ No, exit".into(),
            ],
            vec!["Quick safety check".into()],
            vec!["manual mode on · ? for shortcuts".into()],
            vec!["manual mode on · ? for shortcuts".into()],
        ]
    }

    /// R05：A 的核对确认到达实际 B 时，必须在 mkdir / spawn / 首句之前拒绝。
    #[tokio::test]
    async fn r05_create_rejects_confirmed_host_mismatch_before_side_effects() {
        let state = create_state(
            std::sync::Arc::new(CreateTaskHub::stub()),
            std::sync::Arc::new(crate::inject::engine::RealInjector),
            vec![],
            serde_json::json!({
                "host": { "hostId": "host-b-stable", "name": "same-name", "platform": "linux" },
                "enabledTools": ["claude"]
            }),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-r05-create", "手机R05");
        let target = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("r05-host-mismatch-must-not-exist");
        let _ = std::fs::remove_dir_all(&target);
        let response = router(state)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-r05-create"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": target.display().to_string(),
                        "expectedHostId": "host-a-stable"
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), 409);
        assert!(!target.exists(), "host 不匹配时 mkdir 必须为零");
    }

    /// R08：持久 requestId 才拥有原创建；重启复用数字 taskId 不得再 spawn 或误认领。
    #[tokio::test]
    async fn r08_create_request_id_survives_restart_without_duplicate_side_effects() {
        let spawned = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let spawn_count = spawned.clone();
        let hub = std::sync::Arc::new({
            // C05：完成态必须由已证实归属触发；本用例断言重启后持久账仍认原 sid。
            let mut hub =
                CreateTaskHub::stub_with(Box::new(|_, _, _| vec!["sess-r08-original".to_string()]));
            hub.launch_attribution = Box::new(|_, _, _| Some("sess-r08-original".to_string()));
            hub
        });
        let host = serde_json::json!({
            "host": { "hostId": "host-r08-stable", "name": "host", "platform": "linux" },
            "enabledTools": ["claude"]
        });
        let mut state = create_state(
            hub,
            FakeInjector::ok(),
            vec![
                vec!["manual mode on · ? for shortcuts".to_string()],
                vec!["manual mode on · ? for shortcuts".to_string()],
            ],
            host.clone(),
            vec![],
            vec![],
        );
        std::sync::Arc::get_mut(&mut state)
            .expect("独占 state")
            .resume_spawner = std::sync::Arc::new(move |_: &crate::inject::resume::SpawnSpec| {
            spawn_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        });
        persist_named_device(&state, "dev-r08", "手机R08");
        let target = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("r08-original-request");
        let body = serde_json::json!({
            "tool": "claude",
            "projectPath": target.display().to_string(),
            "firstMessage": "hello-r08",
            "expectedHostId": "host-r08-stable",
            "requestId": "req-r08-original"
        })
        .to_string();
        let first = router(state.clone())
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-r08"),
                Some(&body),
            ))
            .await
            .unwrap();
        assert_eq!(first.status(), 200);
        let accepted: serde_json::Value = serde_json::from_str(&body_string(first).await).unwrap();
        assert_eq!(accepted["requestId"], "req-r08-original");
        wait_terminal(state.create_hub.as_ref(), 1);
        assert_eq!(spawned.load(std::sync::atomic::Ordering::SeqCst), 1);

        let mut restarted = create_state(
            std::sync::Arc::new(CreateTaskHub::stub()),
            std::sync::Arc::new(crate::inject::engine::RealInjector),
            vec![],
            host,
            vec![],
            vec![],
        );
        let restart_spawn_count = spawned.clone();
        let restarted_mut = std::sync::Arc::get_mut(&mut restarted).expect("独占 restarted");
        restarted_mut.store = state.store.clone();
        restarted_mut.resume_spawner =
            std::sync::Arc::new(move |_: &crate::inject::resume::SpawnSpec| {
                restart_spawn_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            });
        let replay = router(restarted.clone())
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-r08"),
                Some(&body),
            ))
            .await
            .unwrap();
        assert_eq!(replay.status(), 200);
        let replayed: serde_json::Value = serde_json::from_str(&body_string(replay).await).unwrap();
        assert_eq!(replayed["requestId"], "req-r08-original");
        assert_eq!(replayed["taskId"], accepted["taskId"]);
        assert_eq!(spawned.load(std::sync::atomic::Ordering::SeqCst), 1);

        // 宿主重启后复用数字 1 给另一请求；原 requestId 仍只能读原账本。
        assert_eq!(
            restarted.create_hub.reserve_for(
                Some("req-r08-new-owner".into()),
                Some("codex".into()),
                Some("/tmp/new-owner".into())
            ),
            Some(1)
        );
        let status = router(restarted.clone())
            .oneshot(req(
                "GET",
                &format!(
                    "/m/api/v1/session-create/status?requestId=req-r08-original&expectedHostId=host-r08-stable&tool=claude&projectPath={}",
                    query_encode_for_test(target.to_string_lossy().as_ref())
                ),
                Some("mam_device=dev-r08"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(status.status(), 200);
        let status: serde_json::Value = serde_json::from_str(&body_string(status).await).unwrap();
        assert_eq!(status["requestId"], "req-r08-original");
        assert_eq!(status["sessionId"], "sess-r08-original");

        let wrong_tool = router(restarted.clone())
            .oneshot(req(
                "GET",
                &format!(
                    "/m/api/v1/session-create/status?requestId=req-r08-original&expectedHostId=host-r08-stable&tool=codex&projectPath={}",
                    query_encode_for_test(target.to_string_lossy().as_ref())
                ),
                Some("mam_device=dev-r08"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(wrong_tool.status(), 404, "同 requestId 错工具不得认领");
        let wrong_path = router(restarted.clone())
            .oneshot(req(
                "GET",
                "/m/api/v1/session-create/status?requestId=req-r08-original&expectedHostId=host-r08-stable&tool=claude&projectPath=%2Ftmp%2Fother",
                Some("mam_device=dev-r08"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(wrong_path.status(), 404, "同 requestId 错目录不得认领");
        let wrong_host = router(restarted)
            .oneshot(req(
                "GET",
                &format!(
                    "/m/api/v1/session-create/status?requestId=req-r08-original&expectedHostId=host-other&tool=claude&projectPath={}",
                    query_encode_for_test(target.to_string_lossy().as_ref())
                ),
                Some("mam_device=dev-r08"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(wrong_host.status(), 409, "同 requestId 错主机不得认领");
        let _ = std::fs::remove_dir_all(&target);
    }

    #[tokio::test]
    async fn r08_concurrent_replay_reserves_and_persists_once() {
        let hub = std::sync::Arc::new(CreateTaskHub::stub_with(Box::new(|_, _, _| {
            vec!["sess-r08-concurrent".to_string()]
        })));
        let spawned = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let spawn_count = spawned.clone();
        let mut state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            vec![
                vec!["manual mode on · ? for shortcuts".to_string()],
                vec!["manual mode on · ? for shortcuts".to_string()],
            ],
            serde_json::json!({
                "host": { "hostId": "host-r08-stable", "name": "host", "platform": "linux" },
                "enabledTools": ["claude"]
            }),
            vec![],
            vec![],
        );
        let entered = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let entered_scan = entered.clone();
        let release = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let release_scan = release.clone();
        let state_mut = std::sync::Arc::get_mut(&mut state).expect("独占 state");
        state_mut.fresh_session_snapshot = Box::new(move || {
            if entered_scan.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                while !release_scan.load(std::sync::atomic::Ordering::SeqCst) {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
            crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                sessions: vec![],
                total_count: 0,
                waiting_count: 0,
            })
        });
        state_mut.resume_spawner =
            std::sync::Arc::new(move |_: &crate::inject::resume::SpawnSpec| {
                spawn_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            });
        persist_named_device(&state, "dev-r08-concurrent", "手机R08");
        let target = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("r08-concurrent-request");
        let body = serde_json::json!({
            "tool": "claude",
            "projectPath": target.display().to_string(),
            "expectedHostId": "host-r08-stable",
            "requestId": "req-r08-concurrent"
        })
        .to_string();
        let first = tokio::spawn(router(state.clone()).oneshot(req(
            "POST",
            "/m/api/v1/session-create",
            Some("mam_device=dev-r08-concurrent"),
            Some(&body),
        )));
        for _ in 0..100 {
            if entered.load(std::sync::atomic::Ordering::SeqCst) == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(entered.load(std::sync::atomic::Ordering::SeqCst), 1);
        let second = tokio::spawn(router(state.clone()).oneshot(req(
            "POST",
            "/m/api/v1/session-create",
            Some("mam_device=dev-r08-concurrent"),
            Some(&body),
        )));
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert_eq!(
            entered.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "第二请求不得越过原请求查账/占位临界区"
        );
        release.store(true, std::sync::atomic::Ordering::SeqCst);
        let first = first.await.unwrap().unwrap();
        let second = second.await.unwrap().unwrap();
        assert_eq!(first.status(), 200);
        assert_eq!(second.status(), 200);
        let first: serde_json::Value = serde_json::from_str(&body_string(first).await).unwrap();
        let second: serde_json::Value = serde_json::from_str(&body_string(second).await).unwrap();
        assert_eq!(first["taskId"], second["taskId"]);
        assert_eq!(first["requestId"], "req-r08-concurrent");
        wait_terminal(hub.as_ref(), 1);
        assert_eq!(spawned.load(std::sync::atomic::Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&target);
    }

    #[tokio::test]
    async fn r08_panic_after_spawn_is_persistent_unknown_and_replay_does_not_respawn() {
        let spawned = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut hub = CreateTaskHub::stub();
        hub.pid_finder = Box::new(|_, _, _| panic!("R08 forced panic after terminal spawn"));
        let hub = std::sync::Arc::new(hub);
        let host = serde_json::json!({
            "host": { "hostId": "host-r08-stable", "name": "host", "platform": "linux" },
            "enabledTools": ["claude"]
        });
        let mut state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            vec![],
            host.clone(),
            vec![],
            vec![],
        );
        let spawn_count = spawned.clone();
        std::sync::Arc::get_mut(&mut state)
            .expect("独占 state")
            .resume_spawner = std::sync::Arc::new(move |_: &crate::inject::resume::SpawnSpec| {
            spawn_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        });
        persist_named_device(&state, "dev-r08-panic", "手机R08");
        let td = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let dir = td.path().join("panic").to_string_lossy().to_string();
        let body = serde_json::json!({
            "tool": "claude",
            "projectPath": dir,
            "firstMessage": "panic-must-not-retry",
            "expectedHostId": "host-r08-stable",
            "requestId": "req-r08-panic"
        })
        .to_string();
        let accepted = router(state.clone())
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-r08-panic"),
                Some(&body),
            ))
            .await
            .unwrap();
        assert_eq!(accepted.status(), 200);
        let accepted: serde_json::Value =
            serde_json::from_str(&body_string(accepted).await).unwrap();

        // 等 Tokio watcher 接收 JoinError；同步 wait_terminal 会挡住 current_thread 调度。
        let mut task = None;
        for _ in 0..300 {
            if let Some(current) = hub.snapshot(1).filter(|task| task.phase == "failed") {
                task = Some(current);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let task = task.expect("panic watcher 必须收口原任务");
        assert!(task.uncertain, "已 spawn 后 panic 只能结果待核对");
        assert!(task
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("结果待核对"));
        assert_eq!(spawned.load(std::sync::atomic::Ordering::SeqCst), 1);

        let status_query = format!(
            "/m/api/v1/session-create/status?requestId=req-r08-panic&expectedHostId=host-r08-stable&tool=claude&projectPath={}",
            query_encode_for_test(&dir)
        );
        let status = router(state.clone())
            .oneshot(req(
                "GET",
                &status_query,
                Some("mam_device=dev-r08-panic"),
                None,
            ))
            .await
            .unwrap();
        let status: serde_json::Value = serde_json::from_str(&body_string(status).await).unwrap();
        assert_eq!(status["phase"], "failed");
        assert_eq!(status["uncertain"], true, "{status}");

        // **账本直读（封住假绿缺口）**：上面的 GET 投影会把**任意未结算旧行**
        // 投影成 failed/uncertain/「结果待核对」——删掉 panic 兜底的
        // `persist_create_request` 调用，GET 断言仍全绿。因此这里直接读原始
        // 记录，断言兜底**确实写库**，且 detail 是 panic 专属文案
        //（「创建管线异常中止」只由兜底分支产生，投影不会产生该文案）。
        let raw = state
            .store
            .with(|conn| {
                crate::database::dao::settings::try_get_setting_conn(
                    conn,
                    "remote.create_request.req-r08-panic",
                )
            })
            .expect("读取持久记录不得失败")
            .expect("panic 兜底必须已把受理记录落库（不能只有内存态）");
        let ledger: serde_json::Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("panic 兜底落账记录必须是合法 JSON（原始串 {raw:?}）：{e}"));
        assert!(
            ledger["detail"]
                .as_str()
                .unwrap_or_default()
                .contains("创建管线异常中止"),
            "持久记录 detail 必须是 panic 兜底专属文案（投影不会产生）：{ledger}"
        );
        assert_eq!(
            ledger["phase"], "failed",
            "panic 兜底必须把持久记录推进为 failed：{ledger}"
        );

        // 同一持久库、空内存任务簿模拟重启：不得靠旧内存相位才看到 unknown。
        let mut restarted = create_state(
            std::sync::Arc::new(CreateTaskHub::stub()),
            std::sync::Arc::new(crate::inject::engine::RealInjector),
            vec![],
            host,
            vec![],
            vec![],
        );
        let spawn_count = spawned.clone();
        let restarted_mut = std::sync::Arc::get_mut(&mut restarted).expect("独占 restarted");
        restarted_mut.store = state.store.clone();
        restarted_mut.resume_spawner =
            std::sync::Arc::new(move |_: &crate::inject::resume::SpawnSpec| {
                spawn_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            });
        let persisted = router(restarted.clone())
            .oneshot(req(
                "GET",
                &status_query,
                Some("mam_device=dev-r08-panic"),
                None,
            ))
            .await
            .unwrap();
        let persisted: serde_json::Value =
            serde_json::from_str(&body_string(persisted).await).unwrap();
        assert_eq!(persisted["phase"], "failed");
        assert_eq!(persisted["uncertain"], true, "{persisted}");
        assert!(persisted["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("结果待核对"));

        // 客户端拿到 unknown 后不得普通重试；即便原请求因响应丢失而重放，也只能回原账。
        let replay = router(restarted)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-r08-panic"),
                Some(&body),
            ))
            .await
            .unwrap();
        assert_eq!(replay.status(), 200);
        let replayed: serde_json::Value = serde_json::from_str(&body_string(replay).await).unwrap();
        assert_eq!(replayed["requestId"], accepted["requestId"]);
        assert_eq!(replayed["taskId"], accepted["taskId"]);
        assert_eq!(
            spawned.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "panic 后原请求重放不得再次 spawn"
        );
    }

    #[tokio::test]
    async fn r08_restarted_nonterminal_request_is_unknown_not_reused_live_task() {
        let hub = std::sync::Arc::new(CreateTaskHub::stub());
        let state = create_state(
            hub.clone(),
            std::sync::Arc::new(crate::inject::engine::RealInjector),
            vec![],
            serde_json::json!({
                "host": { "hostId": "host-r08-stable", "name": "host", "platform": "linux" },
                "enabledTools": ["claude"]
            }),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-r08-restart", "手机R08");
        state.store.with(|conn| {
            crate::database::dao::settings::try_set_setting_conn(
                conn,
                "remote.create_request.req-r08-restart",
                &serde_json::json!({
                    "request_id": "req-r08-restart",
                    "task_id": 1,
                    "host_id": "host-r08-stable",
                    "tool": "claude",
                    "project_path": "/tmp/original",
                    "first_message": "hi",
                    "has_active_session": false,
                    "phase": "waiting_materialize",
                    "detail": null,
                    "session_id": null,
                    "spawned_pid": 4242
                })
                .to_string(),
            )
            .unwrap()
        });
        assert_eq!(
            hub.reserve_for(
                Some("req-new-owner".into()),
                Some("claude".into()),
                Some("/tmp/new-owner".into())
            ),
            Some(1)
        );
        hub.update(1, |task| {
            task.phase = "done".into();
            task.session_id = Some("sess-different-owner".into());
        });
        let response = router(state.clone())
            .oneshot(req(
                "GET",
                "/m/api/v1/session-create/status?requestId=req-r08-restart&expectedHostId=host-r08-stable&tool=claude&projectPath=%2Ftmp%2Foriginal",
                Some("mam_device=dev-r08-restart"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let body: serde_json::Value = serde_json::from_str(&body_string(response).await).unwrap();
        assert_eq!(body["phase"], "failed");
        assert_eq!(body["uncertain"], true);
        assert_eq!(body["sessionId"], serde_json::Value::Null);
        assert!(
            body["detail"]
                .as_str()
                .unwrap_or_default()
                .contains("结果待核对"),
            "重启后原任务只能如实变成结果待核对：{body}"
        );
        state.store.with(|conn| {
            let raw = crate::database::dao::settings::try_get_setting_conn(
                conn,
                "remote.create_request.req-r08-restart",
            )
            .unwrap()
            .unwrap();
            let stored: serde_json::Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(
                stored["phase"], "waiting_materialize",
                "GET must not overwrite durable pipeline progress"
            );
        });
        let numeric = router(state)
            .oneshot(req(
                "GET",
                "/m/api/v1/session-create/status?taskId=1",
                Some("mam_device=dev-r08-restart"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(numeric.status(), 404, "数字同号新任务不得被旧客户端认领");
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
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": r"E:\项目\demo",
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c6a-non-ascii"
                    })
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
                        "projectPath": format!("  {}  ", target.display()),
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c6a-trim"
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

    /// F4：junction 隐藏段名 + 尚不存在的子目录。实际落点必须在第一次 mkdir 前
    /// 命中系统目录表并拒绝；不得留下子目录、任务、起窗或首句注入。8.3 短名
    /// 与 junction 共用 canonical 解真值机制。仅 Windows（mklink /J 亦然）。
    #[cfg(windows)]
    #[tokio::test]
    async fn create_rejects_junction_into_blocked_target() {
        let hub = std::sync::Arc::new(CreateTaskHub::stub());
        let injector = FakeInjector::ok();
        let injector_trait: std::sync::Arc<dyn crate::inject::engine::Injector> = injector.clone();
        let spawned = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let spawn_count = spawned.clone();
        let state = create_state_with_spawner(
            hub.clone(),
            injector_trait,
            vec![],
            create_host_default(),
            vec![],
            vec![],
            std::sync::Arc::new(move |_: &crate::inject::resume::SpawnSpec| {
                spawn_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }),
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

        let requested = lnk.join("new-child-must-not-exist");
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-p12"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": requested.display().to_string(),
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-p12-junction"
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
        assert!(
            !requested.exists(),
            "第一次 mkdir 前就必须拒绝，目录副作用为零"
        );
        assert!(hub.snapshot(1).is_none(), "不得登记创建任务");
        assert_eq!(
            spawned.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "零起窗"
        );
        assert!(injector.recorded().is_empty(), "零首句文本注入");
        assert!(injector.recorded_keys().is_empty(), "零按键注入");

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
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": bad_path,
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c6i1-blacklisted"
                    })
                    .to_string(),
                ),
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
                        "firstMessage": oversized,
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c6f-first-message"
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
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": oversized_path,
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c6f-long-path"
                    })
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
            "host": { "hostId": "test-host-stable", "name": "t", "platform": "windows", "version": "0" },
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
                Some(
                    r#"{"tool":"claude","projectPath":"E:\\gate\\proj","expectedHostId":"test-host-stable","requestId":"req-c6b-disabled"}"#,
                ),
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
                Some(
                    r#"{"tool":"claude","projectPath":"E:\\gate\\proj","expectedHostId":"test-host-stable","requestId":"req-c6b-not-installed"}"#,
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400, "enabledTools 开而未安装仍须拒");
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["reasonCode"], "tool_unavailable", "{v}");

        // 白名单外（workbuddy 不在 create 四家表）
        let host_wb = serde_json::json!({
            "host": { "hostId": "test-host-stable", "name": "t", "platform": "windows", "version": "0" },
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
                Some(
                    r#"{"tool":"workbuddy","projectPath":"E:\\gate\\proj","expectedHostId":"test-host-stable","requestId":"req-c6b-not-whitelisted"}"#,
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 400, "白名单外工具不入 create 域");
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["reasonCode"], "tool_unavailable", "{v}");
    }

    /// **C05 / R08**：同目录旧会话 A 即使 mtime 新鲜、首句同文，也不得被写成 `done(A)`。
    ///
    /// 基线（起窗前已存在的会话集合）必须把它排除，最终落「待核对」而不是 `done`。
    #[tokio::test]
    async fn c05_baseline_session_with_same_stamp_is_not_done() {
        // 物化阶段需要真实存在的目标目录（管线会 cd 过去并起窗）。
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("c05-baseline");
        std::fs::create_dir_all(&dir).unwrap();
        let dir_json = dir.display().to_string();
        let mut hub = CreateTaskHub::stub_with(Box::new(|_, _, _| {
            // 发现缝每轮都返回旧会话 A（同目录、首句同文、mtime 新鲜）。
            vec!["sid-old-a".to_string()]
        }));
        // 起窗前的基线里已经有 A。
        hub.baseline_sessions = Box::new(|_, _| {
            let mut seen = std::collections::HashSet::new();
            seen.insert("sid-old-a".to_string());
            Ok(seen)
        });
        let hub = std::sync::Arc::new(hub);
        let state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            vec![
                vec![
                    "Quick safety check: Is this a project you created or one you trust?".into(),
                    "❯ No, exit".into(),
                ],
                vec!["Quick safety check".into()],
                vec!["manual mode on · ? for shortcuts".into()],
                vec!["manual mode on · ? for shortcuts".into()],
            ],
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c05-base", "手机C05");
        let app = router(state);
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-base"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir_json,
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c05-base",
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        let id = v["taskId"].as_u64().expect("taskId");
        let t = wait_terminal(&hub, id);
        assert_ne!(
            t.session_id.as_deref(),
            Some("sid-old-a"),
            "基线内的旧会话绝不能被认成本次物化结果"
        );
        assert_eq!(t.phase, "failed", "无其他候选 → 待核对收口");
        assert!(
            t.uncertain,
            "必须标记 uncertain（不是 done）；实际 detail={:?}",
            t.detail
        );
    }

    /// **C05 / R08**：同一轮出现多个命中尾戳的新候选时不得盲选，必须落待核对。
    #[tokio::test]
    async fn c05_ambiguous_candidates_are_not_done() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("c05-ambiguous");
        std::fs::create_dir_all(&dir).unwrap();
        let dir_json = dir.display().to_string();
        let mut hub = CreateTaskHub::stub_with(Box::new(|_, _, _| {
            vec!["sid-new-1".to_string(), "sid-new-2".to_string()]
        }));
        // 空基线：两个都是「新的」，因此唯一性门必须生效。
        hub.baseline_sessions = Box::new(|_, _| Ok(std::collections::HashSet::new()));
        let hub = std::sync::Arc::new(hub);
        let state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            vec![
                vec![
                    "Quick safety check: Is this a project you created or one you trust?".into(),
                    "❯ No, exit".into(),
                ],
                vec!["Quick safety check".into()],
                vec!["manual mode on · ? for shortcuts".into()],
                vec!["manual mode on · ? for shortcuts".into()],
            ],
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c05-amb", "手机C05歧义");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-amb"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir_json,
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c05-amb",
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        let id = v["taskId"].as_u64().expect("taskId");
        let t = wait_terminal(&hub, id);
        assert_eq!(t.phase, "failed", "多候选歧义必须落待核对");
        assert!(t.session_id.is_none(), "歧义时绝不得写 session_id");
        assert!(t.uncertain, "必须标记 uncertain");
        assert!(
            t.detail
                .as_deref()
                .is_some_and(|d| d.contains("2 个疑似会话") && d.contains("无法证明")),
            "必须如实提示疑似数量与「无法证明归属」：{:?}",
            t.detail
        );
        // 新失败码 materialize_unverified 落审计（create ok 不得出现）。
        let rows = wait_audit_rows_until(&state, |rows| rows.iter().any(|r| r.action == "create"));
        let create = rows
            .iter()
            .find(|r| r.action == "create")
            .expect("必须落 create 审计行");
        assert_eq!(
            create.result, "uncertain:materialize_unverified",
            "多候选无归属必须收口 materialize_unverified：{rows:?}"
        );
        assert_eq!(create.session_id, "", "未验证候选不得写 session_id");
        assert!(
            rows.iter()
                .all(|r| !(r.action == "create" && r.result == "ok")),
            "不得出现 create ok 行：{rows:?}"
        );
    }

    /// **C05（计划 §C05 反例 1）**：`baseline_sessions` 返回 Err = 无基线证据，
    /// 必须 fail-closed——不起窗、不注入首句、不写 done；请求落 failed+uncertain，
    /// 审计落 `zero_write:baseline_unavailable` 且无 create ok 行。
    #[tokio::test]
    async fn c05_baseline_unavailable_fails_closed_before_spawn_and_inject() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("c05-baseline-unavailable");
        std::fs::create_dir_all(&dir).unwrap();
        let dir_json = dir.display().to_string();
        let fake = FakeInjector::ok();
        let spawns = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut hub =
            CreateTaskHub::stub_with(Box::new(|_, _, _| vec!["sid-must-not-be-used".to_string()]));
        // 基线读取失败：无法区分「空基线」与「读取不完整」，必须保守收口。
        hub.baseline_sessions = Box::new(|_, _| Err("baseline_probe_failed".to_string()));
        let hub = std::sync::Arc::new(hub);
        let mut state = create_state(
            hub.clone(),
            fake.clone(),
            vec![],
            create_host_default(),
            vec![],
            vec![],
        );
        let spawn_count = spawns.clone();
        std::sync::Arc::get_mut(&mut state)
            .expect("独占 state")
            .resume_spawner = std::sync::Arc::new(move |_: &crate::inject::resume::SpawnSpec| {
            spawn_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        });
        persist_named_device(&state, "dev-c05-base-err", "手机C05基线");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-base-err"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir_json,
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c05-base-err",
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "受理与管线失败分离：失败在管线内收口");
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        let id = v["taskId"].as_u64().expect("taskId");
        let t = wait_terminal(&hub, id);
        assert_eq!(t.phase, "failed", "基线不可得不得继续管线");
        assert!(t.uncertain, "结果必须待核对");
        assert!(t.session_id.is_none(), "不得写 session_id");
        assert!(
            t.detail
                .as_deref()
                .is_some_and(|d| d.contains("无法读取起窗前已有会话")),
            "detail 必须反映基线不可读：{:?}",
            t.detail
        );
        assert_eq!(
            spawns.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "基线不可得不得起窗"
        );
        assert!(
            fake.recorded().is_empty(),
            "注入器正文零调用：{:?}",
            fake.recorded()
        );
        assert!(
            fake.recorded_keys().is_empty(),
            "注入器按键零调用：{:?}",
            fake.recorded_keys()
        );
        assert!(
            fake.recorded_key_specs().is_empty(),
            "注入器族键零调用：{:?}",
            fake.recorded_key_specs()
        );
        // 审计：唯一一条 create 行即失败码；create ok 行不得出现。
        let rows = wait_audit_rows_until(&state, |rows| rows.iter().any(|r| r.action == "create"));
        let creates: Vec<_> = rows.iter().filter(|r| r.action == "create").collect();
        assert_eq!(creates.len(), 1, "恰好一条 create 审计行：{rows:?}");
        assert_eq!(
            creates[0].result, "zero_write:baseline_unavailable",
            "{rows:?}"
        );
        assert_eq!(creates[0].session_id, "", "失败行不得写 session_id");
        assert!(
            rows.iter()
                .all(|r| !(r.action == "create" && r.result == "ok")),
            "不得出现 create ok 行：{rows:?}"
        );
        // 持久记录：受理时的 opening_terminal 必须被失败终态覆盖。
        let record = persisted_create_request(&state, "req-c05-base-err")
            .expect("受理时已落账，失败必须更新同一记录");
        assert_eq!(record["phase"], "failed", "{record}");
        assert_eq!(record["uncertain"], true, "{record}");
        assert!(record["session_id"].is_null(), "{record}");
        assert_eq!(record["project_path"], dir_json, "{record}");
    }

    /// **C-7 Blocker 回归（生产基线入口 × 损坏 OpenCode 库）**：不使用
    /// `baseline_sessions` 假 Err，而是让 Hub 的基线闭包调用**真实生产入口**
    /// `snapshot_existing_session_ids_for_home`，指向隔离 home 下的损坏库。
    ///
    /// 断言：零起窗、零处置键、零正文、无 done；审计记 `zero_write:baseline_unavailable`，
    /// detail 不再引导「重试」（基线不可读时重试同样不可证明）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn c05_production_baseline_corrupt_opencode_blocks_before_spawn() {
        const REQUEST_ID: &str = "req-c05-real-base-opencode";
        let home = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let oc_root = home.path().join(".local").join("share").join("opencode");
        std::fs::create_dir_all(&oc_root).expect("opencode root");
        // 可读根 + 在场但不可判读的 SQLite 库（损坏库形态）。
        std::fs::write(oc_root.join("opencode.db"), b"not a sqlite database").expect("corrupt db");

        let mut hub = CreateTaskHub::stub();
        let baseline_home = home.path().to_path_buf();
        hub.baseline_sessions = Box::new(move |tool, dir| {
            crate::inject::create_discover::snapshot_existing_session_ids_for_home(
                tool,
                &baseline_home,
                dir,
            )
        });
        let hub = std::sync::Arc::new(hub);
        let fake = FakeInjector::ok();
        let spawns = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let spawn_count = spawns.clone();
        let state = create_state_with_spawner(
            hub.clone(),
            fake.clone(),
            vec![],
            serde_json::json!({
                "host": {
                    "hostId": "test-host-stable",
                    "name": "test-host",
                    "platform": "windows",
                    "version": "0.0.0-test"
                },
                "enabledTools": ["opencode"]
            }),
            vec![],
            vec![],
            std::sync::Arc::new(move |_: &crate::inject::resume::SpawnSpec| {
                spawn_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }),
        );
        persist_named_device(&state, "dev-c05-real-base", "手机C05真基线");
        let td = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let dir = td.path().join("real-base-oc").to_string_lossy().to_string();
        let r = router(state.clone())
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-real-base"),
                Some(
                    &serde_json::json!({
                        "tool": "opencode",
                        "projectPath": dir,
                        "expectedHostId": "test-host-stable",
                        "requestId": REQUEST_ID,
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "受理与管线失败分离");
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        let id = v["taskId"].as_u64().expect("taskId");
        let t = wait_terminal(&hub, id);
        assert_eq!(t.phase, "failed", "坏库不得继续管线：{:?}", t.detail);
        assert!(t.uncertain, "结果未知必须待核对：{:?}", t.detail);
        assert!(t.session_id.is_none(), "不得写 session_id / 不得跳转");
        let detail = t.detail.clone().unwrap_or_default();
        assert!(
            detail.contains("无法读取起窗前已有会话"),
            "detail 必须反映基线不可读：{detail}"
        );
        assert!(
            !detail.contains("请重试"),
            "基线不可读不得写「请重试」（重试同样不可证明）：{detail}"
        );
        assert_eq!(
            spawns.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "基线不可证明时不得起窗"
        );
        assert!(fake.recorded().is_empty(), "零正文：{:?}", fake.recorded());
        assert!(
            fake.recorded_keys().is_empty(),
            "零处置键：{:?}",
            fake.recorded_keys()
        );
        assert!(
            fake.recorded_key_specs().is_empty(),
            "零族键：{:?}",
            fake.recorded_key_specs()
        );
        let rows = wait_audit_rows_until(&state, |rows| rows.iter().any(|r| r.action == "create"));
        let creates: Vec<_> = rows.iter().filter(|r| r.action == "create").collect();
        assert_eq!(creates.len(), 1, "恰好一条 create 审计行：{rows:?}");
        assert_eq!(
            creates[0].result, "zero_write:baseline_unavailable",
            "确定零写必须记 zero_write 前缀：{rows:?}"
        );
        assert!(
            rows.iter()
                .all(|r| !(r.action == "create" && r.result == "ok")),
            "不得出现 create ok 行：{rows:?}"
        );
        let record =
            persisted_create_request(&state, REQUEST_ID).expect("受理记录必须保留（只推进不重建）");
        assert_eq!(record["phase"], "failed", "{record}");
        assert_eq!(record["uncertain"], true, "{record}");
    }

    /// **C-7 Blocker 回归（生产基线入口 × 可读根下不可读子目录）**：隔离 home 的
    /// claude 根可读，但工具专用的 `projects` 子路径不是可枚举目录（确定性
    /// ENOTDIR 形态等价于权限不可读）→ 生产基线入口必须 Err，管线零起窗/零注入。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn c05_production_baseline_unreadable_subdir_blocks_before_spawn() {
        const REQUEST_ID: &str = "req-c05-real-base-subdir";
        let home = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let claude_root = home.path().join(".claude");
        std::fs::create_dir_all(&claude_root).expect("claude root");
        // `projects` 应为目录，这里放普通文件 → read_dir 必然失败。
        std::fs::write(claude_root.join("projects"), b"not a directory").expect("probe file");

        let mut hub = CreateTaskHub::stub();
        let baseline_home = home.path().to_path_buf();
        hub.baseline_sessions = Box::new(move |tool, dir| {
            crate::inject::create_discover::snapshot_existing_session_ids_for_home(
                tool,
                &baseline_home,
                dir,
            )
        });
        let hub = std::sync::Arc::new(hub);
        let fake = FakeInjector::ok();
        let spawns = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let spawn_count = spawns.clone();
        let state = create_state_with_spawner(
            hub.clone(),
            fake.clone(),
            vec![],
            create_host_default(),
            vec![],
            vec![],
            std::sync::Arc::new(move |_: &crate::inject::resume::SpawnSpec| {
                spawn_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }),
        );
        persist_named_device(&state, "dev-c05-real-subdir", "手机C05真子目录");
        let td = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let dir = td
            .path()
            .join("real-base-subdir")
            .to_string_lossy()
            .to_string();
        let r = router(state.clone())
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-real-subdir"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir,
                        "expectedHostId": "test-host-stable",
                        "requestId": REQUEST_ID,
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "受理与管线失败分离");
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        let id = v["taskId"].as_u64().expect("taskId");
        let t = wait_terminal(&hub, id);
        assert_eq!(
            t.phase, "failed",
            "不可读子目录不得继续管线：{:?}",
            t.detail
        );
        assert!(t.uncertain, "结果未知必须待核对：{:?}", t.detail);
        assert!(t.session_id.is_none(), "不得写 session_id / 不得跳转");
        assert_eq!(
            spawns.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "基线不可证明时不得起窗"
        );
        assert!(fake.recorded().is_empty(), "零正文：{:?}", fake.recorded());
        assert!(
            fake.recorded_keys().is_empty(),
            "零处置键：{:?}",
            fake.recorded_keys()
        );
        let rows = wait_audit_rows_until(&state, |rows| rows.iter().any(|r| r.action == "create"));
        let creates: Vec<_> = rows.iter().filter(|r| r.action == "create").collect();
        assert_eq!(creates.len(), 1, "恰好一条 create 审计行：{rows:?}");
        assert_eq!(
            creates[0].result, "zero_write:baseline_unavailable",
            "确定零写必须记 zero_write 前缀：{rows:?}"
        );
    }

    /// **C-7 Major 回归（panic 兜底 × Missing = 零 UPDATE）**：管线 panic 前删除
    /// 原请求记录；兜底回读得到 `Missing` 时**不得发起任何 UPDATE**（旧快照会覆盖
    /// 「回读缺行后、UPDATE 前」出现的同键新行）。
    ///
    /// 观测点 = `persist_gate`（`persist_create_request` 真实 UPDATE 之前）：
    /// 修复后闸不得命中。若命中（缺陷存在），立即放行并让断言给出清晰红因。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn c05_panic_fallback_missing_record_does_not_persist() {
        const REQUEST_ID: &str = "req-c05-panic-missing";
        let hub = std::sync::Arc::new(CreateTaskHub::stub());
        let mut state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            vec![],
            create_host_default(),
            vec![],
            vec![],
        );
        let store = state.store.clone();
        let delete_store = store.clone();
        std::sync::Arc::get_mut(&mut state)
            .expect("独占 state")
            .resume_spawner = std::sync::Arc::new(move |_: &crate::inject::resume::SpawnSpec| {
            // 受理记录已落库：起窗时删掉它（模拟外部清理/删后重建的窗口），随后 panic。
            delete_store
                .with(|conn| {
                    conn.execute(
                        "DELETE FROM settings WHERE key = ?1",
                        rusqlite::params![format!("remote.create_request.{REQUEST_ID}")],
                    )
                })
                .expect("测试删除原记录必须成功");
            panic!("测试注入的管线 panic（缺行）");
        });
        let gate = super::api::persist_gate::install(REQUEST_ID);
        persist_named_device(&state, "dev-c05-panic-missing", "手机C05兜底缺行");
        let td = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let dir = td
            .path()
            .join("panic-missing")
            .to_string_lossy()
            .to_string();
        let r = router(state.clone())
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-panic-missing"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir,
                        "firstMessage": "panic-missing",
                        "expectedHostId": "test-host-stable",
                        "requestId": REQUEST_ID
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "受理回执不等待管线结果");
        let blocked = gate
            .wait_arrived(std::time::Duration::from_millis(400))
            .is_ok();
        if blocked {
            gate.release();
        }
        let t = wait_terminal_within(&hub, 1, 1_200);
        assert_eq!(t.phase, "failed");
        assert!(t.uncertain, "panic 兜底必须待核对（结果未知）");
        assert!(
            !blocked,
            "panic 兜底在 Missing 分支仍发起 UPDATE（persist_gate 命中）——缺行时旧快照会覆盖同键新行"
        );
        assert_eq!(gate.hits(), 0, "panic 兜底 Missing 分支必须零 UPDATE 尝试");
        let raw = store
            .with(|conn| {
                crate::database::dao::settings::try_get_setting_conn(
                    conn,
                    &format!("remote.create_request.{REQUEST_ID}"),
                )
            })
            .expect("读取持久记录不得失败");
        assert_eq!(raw, None, "缺行分支不得凭空重建原记录：{raw:?}");
        // 兜底结束后写入的同键新行（例如并发受理的新请求）不得被任何迟到写覆盖。
        const SENTINEL: &str = "{\"sentinel\":\"panic-missing-same-key-row\"}";
        store
            .with(|conn| {
                crate::database::dao::settings::try_insert_setting_conn(
                    conn,
                    &format!("remote.create_request.{REQUEST_ID}"),
                    SENTINEL,
                )
            })
            .expect("写入同键新行必须成功");
        std::thread::sleep(std::time::Duration::from_millis(50));
        let after = store
            .with(|conn| {
                crate::database::dao::settings::try_get_setting_conn(
                    conn,
                    &format!("remote.create_request.{REQUEST_ID}"),
                )
            })
            .expect("读取同键新行不得失败");
        assert_eq!(
            after.as_deref(),
            Some(SENTINEL),
            "同键新行必须原样保留（不得被迟到 UPDATE 覆盖）"
        );
    }

    /// **C-7 Major 回归（归属落账 × Missing = 零 UPDATE）**：起窗时删除原请求
    /// 记录；归属证据落账回读得到 `Missing` 时不得 UPDATE（同键新行原样保留）。
    ///
    /// 与 panic 用例同一观测点：`persist_gate` 命中 = 仍发起了 UPDATE。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn c05_attribution_missing_record_does_not_persist() {
        const REQUEST_ID: &str = "req-c05-attr-missing";
        let hub = std::sync::Arc::new(CreateTaskHub::stub());
        let mut state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            create_claude_ready_screens(),
            create_host_default(),
            vec![],
            vec![],
        );
        let store = state.store.clone();
        let delete_store = store.clone();
        std::sync::Arc::get_mut(&mut state)
            .expect("独占 state")
            .resume_spawner = std::sync::Arc::new(move |_: &crate::inject::resume::SpawnSpec| {
            delete_store
                .with(|conn| {
                    conn.execute(
                        "DELETE FROM settings WHERE key = ?1",
                        rusqlite::params![format!("remote.create_request.{REQUEST_ID}")],
                    )
                })
                .expect("测试删除原记录必须成功");
            Ok(())
        });
        let gate = super::api::persist_gate::install(REQUEST_ID);
        persist_named_device(&state, "dev-c05-attr-missing", "手机C05归属缺行");
        let td = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let dir = td.path().join("attr-missing").to_string_lossy().to_string();
        let r = router(state.clone())
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-attr-missing"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir,
                        "firstMessage": "attr-missing",
                        "expectedHostId": "test-host-stable",
                        "requestId": REQUEST_ID
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "受理回执不等待管线结果");
        let blocked = gate
            .wait_arrived(std::time::Duration::from_millis(400))
            .is_ok();
        if blocked {
            // 缺陷存在：在 UPDATE 之前放进同键新行，放行后断言它不被覆盖。
            store
                .with(|conn| {
                    crate::database::dao::settings::try_insert_setting_conn(
                        conn,
                        &format!("remote.create_request.{REQUEST_ID}"),
                        "{\"sentinel\":\"attr-missing-same-key-row\"}",
                    )
                })
                .expect("写入同键新行必须成功");
            gate.release();
        }
        let t = wait_terminal_within(&hub, 1, 2_000);
        assert_eq!(t.phase, "failed");
        assert!(t.uncertain, "归属缺行只能待核对：{:?}", t.detail);
        assert!(
            !blocked,
            "归属落账在 Missing 分支仍发起 UPDATE（persist_gate 命中）——缺行时旧快照会覆盖同键新行"
        );
        assert_eq!(gate.hits(), 0, "归属落账 Missing 分支必须零 UPDATE 尝试");
        let raw = store
            .with(|conn| {
                crate::database::dao::settings::try_get_setting_conn(
                    conn,
                    &format!("remote.create_request.{REQUEST_ID}"),
                )
            })
            .expect("读取持久记录不得失败");
        assert_eq!(raw, None, "缺行分支不得凭空重建原记录：{raw:?}");
        const SENTINEL: &str = "{\"sentinel\":\"attr-missing-late-same-key-row\"}";
        store
            .with(|conn| {
                crate::database::dao::settings::try_insert_setting_conn(
                    conn,
                    &format!("remote.create_request.{REQUEST_ID}"),
                    SENTINEL,
                )
            })
            .expect("写入同键新行必须成功");
        std::thread::sleep(std::time::Duration::from_millis(50));
        let after = store
            .with(|conn| {
                crate::database::dao::settings::try_get_setting_conn(
                    conn,
                    &format!("remote.create_request.{REQUEST_ID}"),
                )
            })
            .expect("读取同键新行不得失败");
        assert_eq!(
            after.as_deref(),
            Some(SENTINEL),
            "同键新行必须原样保留（不得被迟到 UPDATE 覆盖）"
        );
    }

    /// **C-7 Major 回归（状态 GET：持久 done 是独立判据）**：内存任务簿自称
    /// `done`，但持久记录仍是非终态 → 不得返回可导航的成功态（旧实现用内存态
    /// 覆盖持久字段后只看 SID/归属非空）。
    #[tokio::test]
    async fn c05_status_done_from_memory_only_is_pending() {
        const REQUEST_ID: &str = "req-c05-status-mem-done";
        let hub = std::sync::Arc::new(CreateTaskHub::stub());
        let state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            vec![],
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c05-status-mem", "手机C05状态内存");
        let project_path = "/tmp/c05-status-mem-done";
        // 持久记录：受理时的非终态（无 SID、无归属）。
        state.store.with(|conn| {
            crate::database::dao::settings::try_set_setting_conn(
                conn,
                &format!("remote.create_request.{REQUEST_ID}"),
                &serde_json::json!({
                    "request_id": REQUEST_ID,
                    "task_id": 1,
                    "host_id": "test-host-stable",
                    "tool": "claude",
                    "project_path": project_path,
                    "first_message": "hi",
                    "has_active_session": false,
                    "phase": "opening_terminal",
                    "detail": null,
                    "session_id": null,
                    "spawned_pid": null,
                    "uncertain": false
                })
                .to_string(),
            )
            .unwrap();
        });
        // 内存任务簿自称 done（含 SID/归属）——旧实现会据此返回可导航 done。
        let id = hub
            .reserve_for(
                Some(REQUEST_ID.to_string()),
                Some("claude".to_string()),
                Some(project_path.to_string()),
            )
            .expect("占位");
        assert_eq!(id, 1, "测试按 task_id=1 预置持久记录");
        hub.update(id, |t| {
            t.phase = "done".to_string();
            t.session_id = Some("sid-memory-only".to_string());
            t.launch_attribution = Some("launch_marker_env".to_string());
        });
        let r = router(state)
            .oneshot(req(
                "GET",
                &format!(
                    "/m/api/v1/session-create/status?requestId={REQUEST_ID}&expectedHostId=test-host-stable&tool=claude&projectPath={}",
                    query_encode_for_test(project_path)
                ),
                Some("mam_device=dev-c05-status-mem"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["phase"], "failed", "内存 done 不得替代持久 done：{v}");
        assert_eq!(v["uncertain"], true, "{v}");
        assert!(v["sessionId"].is_null(), "待核对不得带可导航 SID：{v}");
        assert!(
            v["detail"]
                .as_str()
                .is_some_and(|d| d.contains("CREATE_DONE_UNPROVEN")),
            "降级原因必须可判读：{v}"
        );
    }

    /// **C-7 Major 回归（状态 GET：无归属的持久 done 降级为待核对）**。
    #[tokio::test]
    async fn c05_status_persisted_done_requires_attribution() {
        const REQUEST_ID: &str = "req-c05-status-no-attr";
        let state = create_state(
            std::sync::Arc::new(CreateTaskHub::stub()),
            FakeInjector::ok(),
            vec![],
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c05-status-attr", "手机C05状态归属");
        let project_path = "/tmp/c05-status-no-attr";
        state.store.with(|conn| {
            crate::database::dao::settings::try_set_setting_conn(
                conn,
                &format!("remote.create_request.{REQUEST_ID}"),
                &serde_json::json!({
                    "request_id": REQUEST_ID,
                    "task_id": 9,
                    "host_id": "test-host-stable",
                    "tool": "claude",
                    "project_path": project_path,
                    "first_message": "hi",
                    "has_active_session": false,
                    "phase": "done",
                    "detail": null,
                    "session_id": "sid-without-attr",
                    "spawned_pid": 42,
                    "uncertain": false
                })
                .to_string(),
            )
            .unwrap();
        });
        let r = router(state)
            .oneshot(req(
                "GET",
                &format!(
                    "/m/api/v1/session-create/status?requestId={REQUEST_ID}&expectedHostId=test-host-stable&tool=claude&projectPath={}",
                    query_encode_for_test(project_path)
                ),
                Some("mam_device=dev-c05-status-attr"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["phase"], "failed", "缺归属的 done 必须降级：{v}");
        assert_eq!(v["uncertain"], true, "{v}");
        assert!(v["sessionId"].is_null(), "{v}");
        assert!(v["launchAttribution"].is_null(), "{v}");
    }

    /// **C-7 正例回归（状态 GET：持久 done + 可信归属 = done）**：降级判据不得
    /// 把合法记录一并误杀（否则用户永远拿不到自动跳转）。
    #[tokio::test]
    async fn c05_status_persisted_done_with_attribution_is_done() {
        const REQUEST_ID: &str = "req-c05-status-proven";
        let state = create_state(
            std::sync::Arc::new(CreateTaskHub::stub()),
            FakeInjector::ok(),
            vec![],
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c05-status-proven", "手机C05状态正例");
        let project_path = "/tmp/c05-status-proven";
        state.store.with(|conn| {
            crate::database::dao::settings::try_set_setting_conn(
                conn,
                &format!("remote.create_request.{REQUEST_ID}"),
                &serde_json::json!({
                    "request_id": REQUEST_ID,
                    "task_id": 11,
                    "host_id": "test-host-stable",
                    "tool": "claude",
                    "project_path": project_path,
                    "first_message": "hi",
                    "has_active_session": false,
                    "phase": "done",
                    "detail": null,
                    "session_id": "sid-proven",
                    "spawned_pid": 42,
                    "uncertain": false,
                    "launch_attribution": "launch_marker_env"
                })
                .to_string(),
            )
            .unwrap();
        });
        let r = router(state)
            .oneshot(req(
                "GET",
                &format!(
                    "/m/api/v1/session-create/status?requestId={REQUEST_ID}&expectedHostId=test-host-stable&tool=claude&projectPath={}",
                    query_encode_for_test(project_path)
                ),
                Some("mam_device=dev-c05-status-proven"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["phase"], "done", "{v}");
        assert_eq!(v["sessionId"], "sid-proven", "{v}");
        assert_eq!(v["launchAttribution"], "launch_marker_env", "{v}");
        assert_eq!(v["uncertain"], false, "{v}");
    }

    /// **C05（计划 §C05 反例 2）**：同目录旧会话 A 即便在「非基线候选 + 首句尾戳
    /// 命中」里，只要没有已证实归属，就只能 materialize_unverified——不写 done、
    /// sessionId 为空（前端无导航）。
    #[tokio::test]
    async fn c05_unverified_candidate_is_not_done() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("c05-unverified");
        std::fs::create_dir_all(&dir).unwrap();
        let dir_json = dir.display().to_string();
        let mut hub = CreateTaskHub::stub_with(Box::new(|_, _, _| vec!["sid-old-a".to_string()]));
        // 空基线（旧会话未被基线捕获）：A 是「命中尾戳的新候选」，仍只是疑似。
        hub.baseline_sessions = Box::new(|_, _| Ok(std::collections::HashSet::new()));
        let hub = std::sync::Arc::new(hub);
        let state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            create_claude_ready_screens(),
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c05-unverified", "手机C05疑似");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-unverified"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir_json,
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c05-unverified",
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        let id = v["taskId"].as_u64().expect("taskId");
        let t = wait_terminal(&hub, id);
        assert_eq!(t.phase, "failed", "无已证实归属不得 done");
        assert!(t.uncertain, "疑似候选必须待核对");
        assert!(t.session_id.is_none(), "未验证候选不得写 session_id");
        assert!(
            t.detail
                .as_deref()
                .is_some_and(|d| d.contains("sid-old-a") && d.contains("无法证明")),
            "detail 必须点出疑似 sid 与无法证明：{:?}",
            t.detail
        );
        let rows = wait_audit_rows_until(&state, |rows| rows.iter().any(|r| r.action == "create"));
        let create = rows
            .iter()
            .find(|r| r.action == "create")
            .expect("必须落 create 审计行");
        assert_eq!(
            create.result, "uncertain:materialize_unverified",
            "{rows:?}"
        );
        assert_eq!(create.session_id, "");
        assert!(
            rows.iter()
                .all(|r| !(r.action == "create" && r.result == "ok")),
            "不得出现 create ok 行：{rows:?}"
        );
    }

    /// **C05（计划 §C05 反例 4 正例）**：`launch_attribution` 返回的 sid 命中
    /// 候选集合时，才允许 done：内存终态、持久记录、审计行三处一致。
    #[tokio::test]
    async fn c05_launch_attribution_verified_candidate_is_done() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("c05-verified");
        std::fs::create_dir_all(&dir).unwrap();
        let dir_json = dir.display().to_string();
        let attributed =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::<(String, String, String)>::new()));
        let seen = attributed.clone();
        let mut hub =
            CreateTaskHub::stub_with(Box::new(|_, _, _| vec!["sid-verified".to_string()]));
        hub.launch_attribution = Box::new(move |request_id, tool, target_dir| {
            seen.lock().unwrap().push((
                request_id.to_string(),
                tool.to_string(),
                target_dir.to_string(),
            ));
            Some("sid-verified".to_string())
        });
        let hub = std::sync::Arc::new(hub);
        let state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            create_claude_ready_screens(),
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c05-verified", "手机C05正例");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-verified"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir_json,
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c05-verified",
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        // C05：受理回执同时回传原提交串与宿主实际目录（本平台无 canonical 差异）。
        assert_eq!(v["projectPath"], dir_json, "{v}");
        assert_eq!(
            v["hostPath"], dir_json,
            "受理响应 hostPath 必须是实际目录：{v}"
        );
        let id = v["taskId"].as_u64().expect("taskId");
        let t = wait_terminal(&hub, id);
        assert_eq!(t.phase, "done", "已证实归属才可 done");
        assert_eq!(t.session_id.as_deref(), Some("sid-verified"));
        assert!(!t.uncertain, "已证实完成不是待核对");
        let calls = attributed.lock().unwrap().clone();
        assert!(
            calls.iter().any(
                |(request_id, tool, target)| request_id == "req-c05-verified"
                    && tool == "claude"
                    && target == &dir_json
            ),
            "归属缝必须收到 requestId/tool/目录：{calls:?}"
        );
        let record =
            persisted_create_request(&state, "req-c05-verified").expect("完成态必须落持久记录");
        assert_eq!(record["phase"], "done", "{record}");
        assert_eq!(record["session_id"], "sid-verified", "{record}");
        assert_eq!(record["spawned_pid"], 4242, "{record}");
        assert_eq!(record["uncertain"], false, "{record}");
        let rows = wait_audit_rows_until(&state, |rows| rows.iter().any(|r| r.action == "create"));
        let create = rows
            .iter()
            .find(|r| r.action == "create")
            .expect("必须落 create 审计行");
        assert_eq!(create.result, "ok", "{rows:?}");
        assert_eq!(create.session_id, "sid-verified", "{rows:?}");
    }

    /// **C05（计划 §C05 反例 5）**：归属缝返回的 sid 不在命中候选集合里（例如
    /// 被基线排除的旧 sid）时不得 done，按 unverified 收口。
    #[tokio::test]
    async fn c05_attribution_outside_matched_candidates_is_unverified() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("c05-attribution-miss");
        std::fs::create_dir_all(&dir).unwrap();
        let dir_json = dir.display().to_string();
        let mut hub = CreateTaskHub::stub_with(Box::new(|_, _, _| {
            vec!["sid-old".to_string(), "sid-new".to_string()]
        }));
        hub.baseline_sessions = Box::new(|_, _| {
            let mut seen = std::collections::HashSet::new();
            seen.insert("sid-old".to_string());
            Ok(seen)
        });
        // 归属返回旧 sid（已被基线排除、不在 matched）→ 完成判定必须落空。
        hub.launch_attribution = Box::new(|_, _, _| Some("sid-old".to_string()));
        let hub = std::sync::Arc::new(hub);
        let state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            create_claude_ready_screens(),
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c05-attr-miss", "手机C05归属不命中");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-attr-miss"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir_json,
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c05-attr-miss",
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        let id = v["taskId"].as_u64().expect("taskId");
        let t = wait_terminal(&hub, id);
        assert_eq!(t.phase, "failed", "归属不在命中候选不得 done");
        assert!(t.uncertain);
        assert!(t.session_id.is_none());
        assert!(
            t.detail
                .as_deref()
                .is_some_and(|d| d.contains("sid-new") && d.contains("无法证明")),
            "detail 应点出真正命中的疑似 sid（sid-new）：{:?}",
            t.detail
        );
        let rows = wait_audit_rows_until(&state, |rows| rows.iter().any(|r| r.action == "create"));
        let create = rows
            .iter()
            .find(|r| r.action == "create")
            .expect("必须落 create 审计行");
        assert_eq!(
            create.result, "uncertain:materialize_unverified",
            "{rows:?}"
        );
        assert!(
            rows.iter()
                .all(|r| !(r.action == "create" && r.result == "ok")),
            "不得出现 create ok 行：{rows:?}"
        );
    }

    /// **C05（完成态落账）**：done 必须先落账成功再发布。持久化故障时任务收口
    /// `create_persist_failed` + uncertain，内存不得 done、不得写 sessionId；
    /// 原请求持久记录绝不出现 done。
    #[tokio::test]
    async fn c05_done_persist_failure_never_publishes_done() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("c05-done-persist-fail");
        std::fs::create_dir_all(&dir).unwrap();
        let dir_json = dir.display().to_string();
        // 发现缝首轮阻塞：待测试装好写入故障触发器后再放行到完成路径。
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let entered_tx = std::sync::Mutex::new(entered_tx);
        let release_rx = std::sync::Mutex::new(release_rx);
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let call_count = calls.clone();
        let mut hub = CreateTaskHub::stub_with(Box::new(move |_t, _s, _d| {
            if call_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                let _ = entered_tx.lock().unwrap().send(());
                let _ = release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(10));
            }
            vec!["sid-persist-fail".to_string()]
        }));
        hub.launch_attribution = Box::new(|_, _, _| Some("sid-persist-fail".to_string()));
        let hub = std::sync::Arc::new(hub);
        let state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            create_claude_ready_screens(),
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c05-persist", "手机C05落账");
        let app = router(state.clone());
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-persist"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir_json,
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c05-persist-done",
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "受理时首次落账成功");
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("管线未进入物化轮询");
        // 只阻断 create_request 键的后续**更新**（受理初态已唯一插入）：完成态落账
        // 必失败。C-7 起持久化改为 UPDATE-only（禁止 REPLACE 覆盖重建），触发点
        // 相应挂在 UPDATE 上——挂在 INSERT 上会测不到管线写路径。
        state.store.with(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER block_create_request_done
                 BEFORE UPDATE ON settings
                 WHEN NEW.key LIKE 'remote.create_request.%'
                 BEGIN SELECT RAISE(ABORT, 'create request persist blocked'); END;",
            )
            .unwrap();
        });
        // **顺序铁律探针**：先由测试线程占住 DeviceStore 连接锁，再放行发现缝。
        // 管线此时只能停在「完成态落账」这一步——若实现先发布 done 再落账，
        // 这里会看到 done；正确实现必须仍是 waiting_materialize（落账未成功）。
        let (lock_held_tx, lock_held_rx) = std::sync::mpsc::channel::<()>();
        let (unlock_tx, unlock_rx) = std::sync::mpsc::channel::<()>();
        let holder_store = state.store.clone();
        let holder = std::thread::spawn(move || {
            holder_store.with(|_| {
                let _ = lock_held_tx.send(());
                let _ = unlock_rx.recv_timeout(std::time::Duration::from_secs(10));
            });
        });
        lock_held_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("测试线程未能占住存储锁");
        let _ = release_tx.send(());
        // 管线在锁外的前置步骤（filter/confirm/attribution）均为同步瞬时调用。
        std::thread::sleep(std::time::Duration::from_millis(100));
        let mid = hub.snapshot(1).expect("任务必须在账本中");
        assert_ne!(
            mid.phase, "done",
            "落账未成功前不得先发布 done：{}",
            mid.phase
        );
        assert!(
            mid.session_id.is_none(),
            "落账未成功前不得写 sessionId：{:?}",
            mid.session_id
        );
        let _ = unlock_tx.send(());
        holder.join().unwrap();
        let t = wait_terminal(&hub, 1);
        assert_eq!(t.phase, "failed", "落账失败不得发布 done");
        assert!(t.uncertain, "落账失败只能待核对");
        assert!(t.session_id.is_none(), "不得写 sessionId / 不得跳转");
        assert!(
            t.detail
                .as_deref()
                .is_some_and(|d| d.contains("落账失败") && d.contains("待核对")),
            "detail 必须反映落账失败待核对：{:?}",
            t.detail
        );
        let rows = wait_audit_rows_until(&state, |rows| rows.iter().any(|r| r.action == "create"));
        let create = rows
            .iter()
            .find(|r| r.action == "create")
            .expect("必须落 create 审计行");
        assert_eq!(create.result, "uncertain:create_persist_failed", "{rows:?}");
        assert_eq!(create.session_id, "");
        assert!(
            rows.iter()
                .all(|r| !(r.action == "create" && r.result == "ok")),
            "不得出现 create ok 行：{rows:?}"
        );
        // 原请求持久记录：done 落账被阻断 → 绝不出现 done/session_id。
        let record = persisted_create_request(&state, "req-c05-persist-done")
            .expect("受理初态必须仍在持久账中");
        assert_ne!(record["phase"], "done", "{record}");
        assert!(record["session_id"].is_null(), "{record}");
        // status 投影内存终态：failed + uncertain + 无 sessionId。
        let status = app
            .oneshot(req(
                "GET",
                &format!(
                    "/m/api/v1/session-create/status?requestId=req-c05-persist-done&expectedHostId=test-host-stable&tool=claude&projectPath={}",
                    query_encode_for_test(&dir_json)
                ),
                Some("mam_device=dev-c05-persist"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(status.status(), 200);
        let status: serde_json::Value = serde_json::from_str(&body_string(status).await).unwrap();
        assert_eq!(status["phase"], "failed", "{status}");
        assert_eq!(status["uncertain"], true, "{status}");
        assert!(status["sessionId"].is_null(), "{status}");
    }

    /// 注入器：按键全部成功、**只有文本注入失败**——用于把管线推到
    /// `injecting_first` 再失败（`FakeInjector::failing` 会连按键一起失败，
    /// 走不到该阶段）。
    struct TextRejectInjector;

    impl crate::inject::engine::Injector for TextRejectInjector {
        fn name(&self) -> &'static str {
            "text-reject"
        }
        fn locate_and_inject(&self, _pid: u32, _text: &str) -> Result<(), String> {
            Err("注入通道拒绝（文本）".to_string())
        }
        fn locate_and_send_key_inner(&self, _pid: u32, _key: &str) -> Result<(), String> {
            Ok(())
        }
    }

    struct ZeroWriteInjector;

    impl crate::inject::engine::Injector for ZeroWriteInjector {
        fn locate_and_inject(&self, _: u32, _: &str) -> Result<(), String> {
            Err("before first write".into())
        }
        fn locate_and_send_key_inner(&self, _: u32, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn locate_and_inject_spec_with_evidence(
            &self,
            _: u32,
            _: &str,
            _: &crate::inject::families::FamilySpec,
        ) -> Result<(), crate::inject::engine::InjectFailure> {
            Err(crate::inject::engine::InjectFailure {
                message: "before first write".into(),
                fact: crate::inject::engine::InjectWriteFact::NotWritten,
            })
        }
    }

    /// **C05 注入阶段失败 = 待核对（不是确定未启动）**：`inject_failed` 发生在首句
    /// 注入动作期间——正文可能已进 composer，之后终端/用户仍可能让会话落盘。
    /// 这类失败必须 uncertain（前端只给「返回看板查看」，不给普通重试），且不得
    /// 写 done/sessionId。
    #[tokio::test]
    async fn c05_may_have_written_failure_is_uncertain_not_retryable() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("c05-inject-failed");
        std::fs::create_dir_all(&dir).unwrap();
        let dir_json = dir.display().to_string();
        // 注入文本通道拒绝：内核在 idle 门走到 send_text → inject_failed。
        let no_text: std::sync::Arc<dyn crate::inject::engine::Injector> =
            std::sync::Arc::new(TextRejectInjector);
        let hub = std::sync::Arc::new(CreateTaskHub::stub_with(Box::new(|_, _, _| {
            // 即使目录里出现了同首句候选，无已证实归属也不得 done。
            vec!["sid-should-not-bind".to_string()]
        })));
        let state = create_state(
            hub.clone(),
            no_text,
            create_claude_ready_screens(),
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c05-inject-fail", "手机C05注入失败");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-inject-fail"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir_json,
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c05-inject-fail",
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "受理与管线失败分离");
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        let id = v["taskId"].as_u64().expect("taskId");
        let t = wait_terminal(&hub, id);
        assert_eq!(t.phase, "failed", "注入失败不得 done");
        assert!(
            t.uncertain,
            "注入阶段失败可能已写入正文，必须是待核对：{:?}",
            t.detail
        );
        assert!(t.session_id.is_none(), "不得写 session_id / 不得跳转");
        let record =
            persisted_create_request(&state, "req-c05-inject-fail").expect("原请求持久记录保留");
        assert_eq!(record["uncertain"], true, "{record}");
        assert_ne!(record["phase"], "done", "{record}");
        let rows = wait_audit_rows_until(&state, |rows| rows.iter().any(|r| r.action == "create"));
        assert!(
            rows.iter()
                .all(|r| !(r.action == "create" && r.result == "ok")),
            "不得出现 create ok 行：{rows:?}"
        );
        // **C-7**：可能已写 → 审计记 `uncertain:`，不得冒充确定失败。
        let create = rows
            .iter()
            .find(|r| r.action == "create")
            .expect("必须落 create 审计行");
        assert_eq!(
            create.result, "uncertain:inject_failed",
            "可能已写必须记 uncertain 前缀：{rows:?}"
        );
    }

    #[tokio::test]
    async fn c05_zero_write_failure_is_retryable() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("c05-inject-failed");
        std::fs::create_dir_all(&dir).unwrap();
        let dir_json = dir.display().to_string();
        let no_text: std::sync::Arc<dyn crate::inject::engine::Injector> =
            std::sync::Arc::new(ZeroWriteInjector);
        let hub = std::sync::Arc::new(CreateTaskHub::stub_with(Box::new(|_, _, _| {
            // 即使目录里出现了同首句候选，无已证实归属也不得 done。
            vec!["sid-should-not-bind".to_string()]
        })));
        let state = create_state(
            hub.clone(),
            no_text,
            create_claude_ready_screens(),
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c05-inject-fail", "手机C05注入失败");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-inject-fail"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir_json,
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c05-inject-fail",
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "受理与管线失败分离");
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        let id = v["taskId"].as_u64().expect("taskId");
        let t = wait_terminal(&hub, id);
        assert_eq!(t.phase, "failed", "注入失败不得 done");
        assert!(!t.uncertain, "确证零写入必须允许重试：{:?}", t.detail);
        assert!(t.session_id.is_none(), "不得写 session_id / 不得跳转");
        let record =
            persisted_create_request(&state, "req-c05-inject-fail").expect("原请求持久记录保留");
        assert_eq!(record["uncertain"], false, "{record}");
        assert_ne!(record["phase"], "done", "{record}");
        let rows = wait_audit_rows_until(&state, |rows| rows.iter().any(|r| r.action == "create"));
        assert!(
            rows.iter()
                .all(|r| !(r.action == "create" && r.result == "ok")),
            "不得出现 create ok 行：{rows:?}"
        );
        // **C-7**：执行层确证未写 → 审计记 `zero_write:`（可安全重试的依据）。
        let create = rows
            .iter()
            .find(|r| r.action == "create")
            .expect("必须落 create 审计行");
        assert_eq!(
            create.result, "zero_write:inject_failed",
            "确证零写必须记 zero_write 前缀：{rows:?}"
        );
    }

    /// **C05 双路径契约**：`projectPath` 永远是原提交串，`hostPath` 是宿主实际
    /// 目录；status 同时回传两者，身份核对仍只认 `projectPath`；旧记录缺
    /// `host_path` 时反序列化为 None（响应 hostPath=null）。
    #[tokio::test]
    async fn c05_create_status_reports_submitted_and_host_paths() {
        let state = create_state(
            std::sync::Arc::new(CreateTaskHub::stub()),
            std::sync::Arc::new(crate::inject::engine::RealInjector),
            vec![],
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c05-dual", "手机C05双路径");
        let submitted = "/tmp/c05-submitted-path";
        let host_path = "/tmp/c05-host-path";
        let legacy_submitted = "/tmp/c05-legacy-submitted";
        state.store.with(|conn| {
            crate::database::dao::settings::try_set_setting_conn(
                conn,
                "remote.create_request.req-c05-dual",
                &serde_json::json!({
                    "request_id": "req-c05-dual",
                    "task_id": 7,
                    "host_id": "test-host-stable",
                    "tool": "claude",
                    "project_path": submitted,
                    "host_path": host_path,
                    "first_message": "hi",
                    "has_active_session": false,
                    "phase": "failed",
                    "detail": "历史失败",
                    "session_id": null,
                    "spawned_pid": null,
                    "uncertain": true
                })
                .to_string(),
            )
            .unwrap();
            // 旧版本记录：无 host_path 字段（serde default → None）。
            crate::database::dao::settings::try_set_setting_conn(
                conn,
                "remote.create_request.req-c05-legacy",
                &serde_json::json!({
                    "request_id": "req-c05-legacy",
                    "task_id": 8,
                    "host_id": "test-host-stable",
                    "tool": "claude",
                    "project_path": legacy_submitted,
                    "first_message": "hi",
                    "has_active_session": false,
                    "phase": "failed",
                    "detail": "历史失败",
                    "session_id": null,
                    "spawned_pid": null,
                    "uncertain": true
                })
                .to_string(),
            )
            .unwrap();
        });
        let app = router(state);
        // status：两条路径同时回传（身份核对用 projectPath 原提交串）。
        let r = app
            .clone()
            .oneshot(req(
                "GET",
                &format!(
                    "/m/api/v1/session-create/status?requestId=req-c05-dual&expectedHostId=test-host-stable&tool=claude&projectPath={}",
                    query_encode_for_test(submitted)
                ),
                Some("mam_device=dev-c05-dual"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["projectPath"], submitted, "{v}");
        assert_eq!(v["hostPath"], host_path, "{v}");
        // 用 hostPath 冒充 projectPath 就不算原请求 → 404。
        let host_as_identity = app
            .clone()
            .oneshot(req(
                "GET",
                &format!(
                    "/m/api/v1/session-create/status?requestId=req-c05-dual&expectedHostId=test-host-stable&tool=claude&projectPath={}",
                    query_encode_for_test(host_path)
                ),
                Some("mam_device=dev-c05-dual"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(
            host_as_identity.status(),
            404,
            "身份核对必须仍用 projectPath，hostPath 不能冒充"
        );
        // 旧记录缺 host_path → 反序列化 None，响应 hostPath=null。
        let legacy = app
            .clone()
            .oneshot(req(
                "GET",
                &format!(
                    "/m/api/v1/session-create/status?requestId=req-c05-legacy&expectedHostId=test-host-stable&tool=claude&projectPath={}",
                    query_encode_for_test(legacy_submitted)
                ),
                Some("mam_device=dev-c05-dual"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(legacy.status(), 200);
        let legacy: serde_json::Value = serde_json::from_str(&body_string(legacy).await).unwrap();
        assert_eq!(legacy["projectPath"], legacy_submitted, "{legacy}");
        assert!(
            legacy["hostPath"].is_null(),
            "旧记录缺 host_path 必须反序列化为 None：{legacy}"
        );
        // 同请求重放（受理回账臂）同时回传原提交串与宿主实际路径。
        let replay = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-dual"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": submitted,
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c05-dual"
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(replay.status(), 200);
        let replay: serde_json::Value = serde_json::from_str(&body_string(replay).await).unwrap();
        assert_eq!(replay["projectPath"], submitted, "{replay}");
        assert_eq!(replay["hostPath"], host_path, "{replay}");
        // 旧记录重放：回账响应 hostPath=null（缺 host_path → None）。
        let legacy_replay = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-dual"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": legacy_submitted,
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c05-legacy"
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(legacy_replay.status(), 200);
        let legacy_replay: serde_json::Value =
            serde_json::from_str(&body_string(legacy_replay).await).unwrap();
        assert_eq!(legacy_replay["projectPath"], legacy_submitted);
        assert!(
            legacy_replay["hostPath"].is_null(),
            "旧记录受理回账 hostPath 必须为 null：{legacy_replay}"
        );
        // requestId 为空：当前生产在受理前即拒绝（无可观测的 hostPath 字段）。
        // 断言确定性 400，而不是伪造一个不存在的受理响应。`req_raw` 不补
        // requestId（req 的夹具注入会补一个生成 id，掩盖空身份分支）。
        let no_request_id = app
            .oneshot(req_raw(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-dual"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": submitted,
                        "expectedHostId": "test-host-stable",
                        "requestId": ""
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(no_request_id.status(), 400);
        let no_request_id: serde_json::Value =
            serde_json::from_str(&body_string(no_request_id).await).unwrap();
        assert_eq!(
            no_request_id["reasonCode"], "request_identity_required",
            "{no_request_id}"
        );
    }

    /// **C-7 反例（必验 2）**：原请求记录损坏（坏 JSON）且库可写——同 requestId
    /// 再 POST 绝不能起第二窗口/重发首句；状态 GET 必须 503 request_unreadable
    /// 而不是 404 no_task（404 会引导前端重新发起）。
    #[tokio::test]
    async fn c05_corrupt_create_request_is_unreadable_not_missing() {
        let hub = std::sync::Arc::new(CreateTaskHub::stub());
        let mut state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            create_claude_ready_screens(),
            create_host_default(),
            vec![],
            vec![],
        );
        let spawns = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let spawn_count = spawns.clone();
        std::sync::Arc::get_mut(&mut state)
            .expect("独占 state")
            .resume_spawner = std::sync::Arc::new(move |_: &crate::inject::resume::SpawnSpec| {
            spawn_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        });
        persist_named_device(&state, "dev-c05-corrupt", "手机C05损坏");
        // 已结束记录损坏：键存在但 JSON 不可解析（同 ID 再 POST 的场景）。
        state.store.with(|conn| {
            crate::database::dao::settings::try_set_setting_conn(
                conn,
                "remote.create_request.req-c05-corrupt",
                "{not valid json",
            )
            .unwrap();
        });
        let app = router(state.clone());
        let body = serde_json::json!({
            "tool": "claude",
            "projectPath": "/tmp/c05-corrupt",
            "expectedHostId": "test-host-stable",
            "requestId": "req-c05-corrupt"
        })
        .to_string();
        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-corrupt"),
                Some(&body),
            ))
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            503,
            "坏记录必须按不可读拒绝，不得当缺行重新创建"
        );
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["error"], "request_unreadable", "{v}");
        assert_eq!(
            spawns.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "不可读时绝不得起窗（第二窗口）"
        );
        assert!(
            hub.snapshot(1).is_none(),
            "不可读时不得占用单飞额度/登记任务：{:?}",
            hub.snapshot(1)
        );
        // 原记录保持原样（不得被覆盖重建）。
        let raw = state.store.with(|conn| {
            crate::database::dao::settings::try_get_setting_conn(
                conn,
                "remote.create_request.req-c05-corrupt",
            )
            .unwrap()
        });
        assert_eq!(raw.as_deref(), Some("{not valid json"), "原记录不得被改写");
        // 状态 GET：503 request_unreadable，不是 404。
        let status = app
            .clone()
            .oneshot(req(
                "GET",
                &format!(
                    "/m/api/v1/session-create/status?requestId=req-c05-corrupt&expectedHostId=test-host-stable&tool=claude&projectPath={}",
                    query_encode_for_test("/tmp/c05-corrupt")
                ),
                Some("mam_device=dev-c05-corrupt"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(status.status(), 503, "读失败 → 503 而非 404");
        let status: serde_json::Value = serde_json::from_str(&body_string(status).await).unwrap();
        assert_eq!(status["error"], "request_unreadable", "{status}");
        assert_eq!(spawns.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    /// **C-7 反例（必验 1/3）**：已结束记录完好且库可写——同 ID 再 POST 幂等回执
    /// 原 taskId，零起窗、零注入；不同指纹 → request_conflict 且同样零副作用。
    #[tokio::test]
    async fn c05_completed_record_replay_is_idempotent_without_side_effects() {
        let hub = std::sync::Arc::new(CreateTaskHub::stub());
        let mut state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            create_claude_ready_screens(),
            create_host_default(),
            vec![],
            vec![],
        );
        let spawns = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let spawn_count = spawns.clone();
        std::sync::Arc::get_mut(&mut state)
            .expect("独占 state")
            .resume_spawner = std::sync::Arc::new(move |_: &crate::inject::resume::SpawnSpec| {
            spawn_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        });
        persist_named_device(&state, "dev-c05-replay", "手机C05回放");
        state.store.with(|conn| {
            crate::database::dao::settings::try_set_setting_conn(
                conn,
                "remote.create_request.req-c05-replay",
                &serde_json::json!({
                    "request_id": "req-c05-replay",
                    "task_id": 41,
                    "host_id": "test-host-stable",
                    "tool": "claude",
                    "project_path": "/tmp/c05-replay",
                    "host_path": "/tmp/c05-replay",
                    "first_message": "hi",
                    "has_active_session": false,
                    "phase": "done",
                    "detail": null,
                    "session_id": "sid-replay",
                    "spawned_pid": 1234,
                    "uncertain": false,
                    "launch_attribution": "launch_marker_env"
                })
                .to_string(),
            )
            .unwrap();
        });
        let app = router(state.clone());
        let body = serde_json::json!({
            "tool": "claude",
            "projectPath": "/tmp/c05-replay",
            "expectedHostId": "test-host-stable",
            "requestId": "req-c05-replay"
        })
        .to_string();
        let replay = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-replay"),
                Some(&body),
            ))
            .await
            .unwrap();
        assert_eq!(replay.status(), 200, "同指纹重放按原记录回执");
        let replay: serde_json::Value = serde_json::from_str(&body_string(replay).await).unwrap();
        assert_eq!(replay["taskId"], 41, "{replay}");
        // 不同指纹（同 requestId）→ request_conflict，同样零副作用。
        let conflicting = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-replay"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": "/tmp/c05-other-path",
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c05-replay"
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(conflicting.status(), 409);
        let conflicting: serde_json::Value =
            serde_json::from_str(&body_string(conflicting).await).unwrap();
        assert_eq!(conflicting["error"], "request_conflict", "{conflicting}");
        assert_eq!(
            spawns.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "幂等回放与冲突拒绝都不许起窗"
        );
        // 原记录仍是最初那一份（未被覆盖重建）。
        let record = persisted_create_request(&state, "req-c05-replay").expect("原记录仍在");
        assert_eq!(record["session_id"], "sid-replay", "{record}");
        assert_eq!(record["spawned_pid"], 1234, "{record}");
    }

    /// **C-7 / C-8 正例（必验 4/5）**：已证归属的创建一次、首句一次；正常完成后
    /// 状态回执带 `launchAttribution = launch_marker_env`，`done` 可导航。
    #[tokio::test]
    async fn c05_verified_launch_reports_attribution_and_injects_once() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("c05-verified-attribution");
        std::fs::create_dir_all(&dir).unwrap();
        let dir_json = dir.display().to_string();
        let fake = FakeInjector::ok();
        let mut hub =
            CreateTaskHub::stub_with(Box::new(|_, _, _| vec!["sid-attributed".to_string()]));
        hub.launch_attribution = Box::new(|_, _, _| Some("sid-attributed".to_string()));
        let hub = std::sync::Arc::new(hub);
        let state = create_state(
            hub.clone(),
            fake.clone(),
            create_claude_ready_screens(),
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c05-attr-ok", "手机C05归属正例");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-attr-ok"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir_json,
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c05-attr-ok"
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let t = wait_terminal(&hub, 1);
        assert_eq!(t.phase, "done");
        assert_eq!(t.session_id.as_deref(), Some("sid-attributed"));
        assert_eq!(
            t.launch_attribution.as_deref(),
            Some("launch_marker_env"),
            "首键前已证归属必须如实呈现"
        );
        // 首句只注入一次（假注入器记录全部文本调用）。
        let texts = fake.recorded();
        assert_eq!(texts.len(), 1, "首句只发一次：{texts:?}");
        // 持久记录同步带归属来源。
        let record =
            persisted_create_request(&state, "req-c05-attr-ok").expect("完成态必须落持久记录");
        assert_eq!(
            record["launch_attribution"], "launch_marker_env",
            "{record}"
        );
    }

    /// **归属证据落账 × 已落账终态（数据完整性）**：归属证据块写的是**非终态字段**
    /// （launch_attribution/spawned_pid）。若此刻持久记录已是 `done`（含真实
    /// session_id），拿受理快照直接覆写会把终态相位降级回 `opening_terminal` 并
    /// 抹掉真实 session_id——前端会因此跳到错误会话或丢失结果。写前必须回读，
    /// 终态（done/failed）一律跳过落账。
    ///
    /// 夹具：`pid_finder` 是管线中归属落账之前的同步停点——闭包内把受理记录预置
    /// 为 done + 真实 session_id，再返回已证归属锚点。随后的第一个 pacer 步距
    /// （dialog 屏读前）必然发生在归属证据块之后：在那里抓拍持久记录，即本块
    /// 写点的直接产物。物化发现缝返回空表：管线以 materialize_timeout 收口，
    /// 失败臂回读已落账终态并按 `already_done` 采纳，不改写记录。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn c05_attribution_persist_does_not_downgrade_terminal_record() {
        const REQUEST_ID: &str = "req-c05-attr-done";
        // create_state 内部自建内存库：先建 state 拿到 store，再把带 store 的 hub
        // 换进 state。DeviceStore 是 Clone 的 Owned(Arc<Mutex<Connection>>)，闭包
        // 与测试侧共享同一连接。
        let mut state = create_state(
            std::sync::Arc::new(CreateTaskHub::stub()),
            FakeInjector::ok(),
            create_claude_ready_screens(),
            create_host_default(),
            vec![],
            vec![],
        );
        let store = state.store.clone();
        // 归属证据块之后的首个 pacer 步距抓拍点：armed 由 pid_finder 置位（它是
        // 归属落账之前的同步停点），pacer 首次在置位后被调用即本块写入刚完成。
        let armed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observed: std::sync::Arc<std::sync::Mutex<Option<String>>> =
            std::sync::Arc::new(std::sync::Mutex::new(None));
        let plant_store = store.clone();
        let plant_armed = armed.clone();
        let pacer_store = store.clone();
        let pacer_armed = armed.clone();
        let pacer_observed = observed.clone();
        let mut hub = CreateTaskHub::stub();
        hub.launch_attribution = Box::new(|_, _, _| Some("sid-attributed".to_string()));
        hub.pid_finder = Box::new(move |_, _, _| {
            // 归属落账之前的停点：把受理记录推成已落账 done 终态（含真实 sid）。
            plant_store.with(|conn| {
                let key = format!("remote.create_request.{REQUEST_ID}");
                let raw = crate::database::dao::settings::try_get_setting_conn(conn, &key)
                    .expect("读取受理记录不得失败")
                    .expect("受理记录必须先于 pid_finder 落库");
                let mut value: serde_json::Value =
                    serde_json::from_str(&raw).expect("受理记录必须是合法 JSON");
                value["phase"] = serde_json::json!("done");
                value["detail"] = serde_json::Value::Null;
                value["session_id"] = serde_json::json!("real-sid-keep-me");
                value["spawned_pid"] = serde_json::json!(4321);
                value["uncertain"] = serde_json::json!(false);
                conn.execute(
                    "UPDATE settings SET value = ?2 WHERE key = ?1",
                    rusqlite::params![key, serde_json::to_string(&value).unwrap()],
                )
                .expect("测试预置的 done 记录必须写入成功");
            });
            plant_armed.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(CreatePidAnchor {
                pid: 4242,
                launch_attribution: Some(crate::inject::create::LAUNCH_ATTRIBUTION_MARKER_ENV),
            })
        });
        hub.pacer = Box::new(move |_| {
            // 只抓首个「归属落账之后」的瞬间，后续轮次不再覆盖。
            if pacer_armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
                let raw = pacer_store.with(|conn| {
                    crate::database::dao::settings::try_get_setting_conn(
                        conn,
                        &format!("remote.create_request.{REQUEST_ID}"),
                    )
                    .expect("读取持久记录不得失败")
                    .expect("原请求记录必须存在")
                });
                *pacer_observed.lock().unwrap_or_else(|e| e.into_inner()) = Some(raw);
            }
        });
        let hub = std::sync::Arc::new(hub);
        std::sync::Arc::get_mut(&mut state)
            .expect("独占 state")
            .create_hub = hub.clone();
        persist_named_device(&state, "dev-c05-attr-done", "手机C05归属终态保护");
        let td = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let dir = td.path().join("attr-done").to_string_lossy().to_string();
        let r = router(state.clone())
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-attr-done"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir,
                        "firstMessage": "attr-done",
                        "expectedHostId": "test-host-stable",
                        "requestId": REQUEST_ID
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "受理回执不等待管线结果");
        // 同步点：管线收口（物化发现缝为空 → materialize_timeout）。pacer 抓拍
        // 发生在此前，收口后读取即为归属证据块写点的直接产物。
        let t = wait_terminal_within(&hub, 1, 2_000);
        // 核心断言：归属证据块写完那一刻，记录不得被降级为 opening_terminal。
        let at_write = observed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .expect("pacer 未在归属落账后触发——夹具失效");
        let at_write: serde_json::Value = serde_json::from_str(&at_write)
            .unwrap_or_else(|e| panic!("归属落账后记录必须仍是合法 JSON：{e}"));
        assert_eq!(
            at_write["session_id"], "real-sid-keep-me",
            "归属证据落账抹掉了真实 session_id：{at_write}"
        );
        assert_eq!(
            at_write["phase"], "done",
            "归属证据落账把已落账终态降级了（受理快照写回 opening_terminal）：{at_write}"
        );
        assert_eq!(
            t.phase, "done",
            "内存态必须采纳已落账的 done 终态，不得发布失败"
        );
        assert_eq!(t.session_id.as_deref(), Some("real-sid-keep-me"));
        // 核心断言（二）：管线收口后持久记录同样不得被改写。
        let raw = store
            .with(|conn| {
                crate::database::dao::settings::try_get_setting_conn(
                    conn,
                    &format!("remote.create_request.{REQUEST_ID}"),
                )
            })
            .expect("读取持久记录不得失败")
            .expect("原请求记录必须存在");
        let record: serde_json::Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("持久记录必须是合法 JSON（原始串 {raw:?}）：{e}"));
        assert_eq!(
            record["phase"], "done",
            "管线收口后终态被改写（应为 done）：{record}"
        );
        assert_eq!(
            record["session_id"], "real-sid-keep-me",
            "管线收口后真实 session_id 丢失：{record}"
        );
    }

    /// **归属证据落账 × Unreadable（数据完整性）**：归属证据块回读原记录不可读
    /// （`db_read_failed` 瞬时读错或 `record_corrupt` 真损坏）时，不得拿受理快照
    /// 覆盖原记录（契约：`Unreadable` 不得覆盖原记录）。跳过落账不得阻塞管线：
    /// 内存态仍须推进到终态并保留已证归属。
    ///
    /// 夹具：`pid_finder` 闭包内把记录改成不可解析串，随后返回已证归属锚点——
    /// 归属证据块回读必得 `Unreadable`。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn c05_attribution_persist_skips_unreadable_record() {
        const REQUEST_ID: &str = "req-c05-attr-unreadable";
        const CORRUPT: &str = "{corrupt-attr";
        let mut state = create_state(
            std::sync::Arc::new(CreateTaskHub::stub()),
            FakeInjector::ok(),
            create_claude_ready_screens(),
            create_host_default(),
            vec![],
            vec![],
        );
        let store = state.store.clone();
        let corrupt_store = store.clone();
        let mut hub = CreateTaskHub::stub();
        hub.launch_attribution = Box::new(|_, _, _| Some("sid-attributed".to_string()));
        hub.pid_finder = Box::new(move |_, _, _| {
            // 归属落账之前的停点：把受理记录改成不可解析串。
            corrupt_store.with(|conn| {
                conn.execute(
                    "UPDATE settings SET value = ?2 WHERE key = ?1",
                    rusqlite::params![format!("remote.create_request.{REQUEST_ID}"), CORRUPT],
                )
                .expect("测试注入的损坏写必须成功");
            });
            Ok(CreatePidAnchor {
                pid: 4242,
                launch_attribution: Some(crate::inject::create::LAUNCH_ATTRIBUTION_MARKER_ENV),
            })
        });
        let hub = std::sync::Arc::new(hub);
        std::sync::Arc::get_mut(&mut state)
            .expect("独占 state")
            .create_hub = hub.clone();
        persist_named_device(&state, "dev-c05-attr-unreadable", "手机C05归属不可读");
        let td = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let dir = td
            .path()
            .join("attr-unreadable")
            .to_string_lossy()
            .to_string();
        let r = router(state.clone())
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-attr-unreadable"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir,
                        "firstMessage": "attr-unreadable",
                        "expectedHostId": "test-host-stable",
                        "requestId": REQUEST_ID
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "受理回执不等待管线结果");
        // 跳过着账不得阻塞管线：内存态仍必须推进（final failed + 已证归属）。
        let t = wait_terminal_within(&hub, 1, 2_000);
        assert_ne!(
            t.phase, "opening_terminal",
            "归属证据落账跳过不得把管线卡在 opening_terminal"
        );
        assert_eq!(
            t.launch_attribution.as_deref(),
            Some(crate::inject::create::LAUNCH_ATTRIBUTION_MARKER_ENV),
            "已证归属必须保留在内存态"
        );
        // 核心断言：不可读记录逐字节保持原样（不得被受理快照覆盖）。
        let raw = store
            .with(|conn| {
                crate::database::dao::settings::try_get_setting_conn(
                    conn,
                    &format!("remote.create_request.{REQUEST_ID}"),
                )
            })
            .expect("读取持久记录不得失败");
        assert_eq!(
            raw.as_deref(),
            Some(CORRUPT),
            "归属证据落账覆盖了不可读的原请求记录——瞬时读错时记录可能完好甚至已是 \
             done，覆盖即数据损坏；原记录必须保持原样"
        );
    }

    /// **C-8 反例（必验 4）**：锚定成功但**归属未证明**（pid_finder 返回
    /// `launch_attribution = None`）——零处置键、零正文、不写 done；原请求保留
    /// 待核对，`launch_attribution` 如实为 None。
    #[tokio::test]
    async fn c05_unproven_attribution_sends_no_keys_or_text() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("c05-unproven-attribution");
        std::fs::create_dir_all(&dir).unwrap();
        let dir_json = dir.display().to_string();
        let fake = FakeInjector::ok();
        let mut hub = CreateTaskHub::stub_with(Box::new(|_, _, _| vec!["sid-x".to_string()]));
        // 找到了候选 pid，但没有任何可核实的关联 → 未证明。
        hub.pid_finder = Box::new(|_, _, _| {
            Ok(CreatePidAnchor {
                pid: 9999,
                launch_attribution: None,
            })
        });
        let hub = std::sync::Arc::new(hub);
        let state = create_state(
            hub.clone(),
            fake.clone(),
            create_claude_ready_screens(),
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c05-attr-unproven", "手机C05未证明");
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-attr-unproven"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir_json,
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c05-attr-unproven"
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        // C-8：spawn → pid_finder → attribution fail-closed 需要比常规 3s 更长的窗口
        // （`wait_terminal` 的 600×5ms 对这条多段管线的端到端用例偏紧）。
        let t = wait_terminal_within(&hub, 1, 1_200);
        assert_eq!(t.phase, "failed", "归属未证明不得 done");
        assert!(t.uncertain, "归属未证明必须待核对");
        assert!(t.session_id.is_none());
        assert!(
            t.launch_attribution.is_none(),
            "launch_attribution 必须如实为 None：{:?}",
            t.launch_attribution
        );
        assert_eq!(
            t.spawned_pid,
            Some(9999),
            "已起窗/已见候选 pid 的事实要保留（供人工核对现场）"
        );
        assert!(
            fake.recorded_keys().is_empty(),
            "零处置键：{:?}",
            fake.recorded_keys()
        );
        assert!(fake.recorded().is_empty(), "零正文：{:?}", fake.recorded());
        let record =
            persisted_create_request(&state, "req-c05-attr-unproven").expect("原请求必须保留");
        assert_eq!(record["phase"], "failed", "{record}");
        assert_eq!(record["uncertain"], true, "{record}");
        assert!(record["launch_attribution"].is_null(), "{record}");
        let rows = wait_audit_rows_until(&state, |rows| rows.iter().any(|r| r.action == "create"));
        let create = rows
            .iter()
            .find(|r| r.action == "create")
            .expect("必须落 create 审计行");
        assert_eq!(create.result, "zero_write:attribution_unproven", "{rows:?}");
        assert!(
            rows.iter()
                .all(|r| r.action != "dialog" && r.action != "send"),
            "零处置键/零正文必须体现为无 dialog/send 审计行：{rows:?}"
        );
    }

    /// **发布顺序回归（TDD 红→绿）**：失败终态必须**先落账、后发布内存态**——
    /// 与成功路径同一条纪律（见 `api.rs` 完成臂注释「先持久化成功，再发布 done」）。
    ///
    /// 缺陷形态（已定位）：`fail_create_task` 原先先 `create_hub.update` 把内存态跳到
    /// `failed`，再 `load + persist` 落账；两者之间有一个真实窗口（一次 DB 往返 +
    /// 序列化）。`wait_terminal_within` 每 5ms 轮询 hub，一旦看到 `failed` 立即读库，
    /// 恰落在窗口内 → 全量并发时必失败、单跑通过（测试放大了产品缺陷）。
    ///
    /// **同步点修正（评审指出旧版盲区）**：旧版用「测试持有内存库连接锁」造窗口，
    /// 但管线最先卡在 `load_create_request` 的读锁上，而不是真正的 UPDATE 上——
    /// 若有人只把发布挪到「回读之后、UPDATE 之前」（用户可见缺陷与原始版本完全
    /// 相同），锁窗内根本看不到发布，旧测试仍会通过。现改用
    /// `api::persist_gate`：闸门装在 `persist_create_request` 内、`serde_json::
    /// to_string` 之后、`st.store.with(...)` 之前，到达即代表「回读已完成、真实
    /// UPDATE 尚未执行」。
    ///
    /// 用例流程（不靠加长等待、不靠时序裕量）：
    /// 1. 装闸（key = 本请求 id）——其它 create 用例并行调用 `persist_create_request`
    ///    时 key 不符立即返回，零影响；
    /// 2. POST → 200，`arrived` 到达 = 管线已停在真实 UPDATE 之前；
    /// 3. **到达瞬间断言**：内存态不得已是 `failed`/`done`——持久写还没发生，
    ///    正确实现绝不应当已发布终态（否则即「发布先于落账」，RED）；
    /// 4. 放闸后收口：内存/持久双终态、`uncertain`、真实失败原因 detail；
    /// 5. `hits == 1` + TEMP 触发器 `updates == 1`：失败终态只写一次持久记录。
    #[tokio::test]
    async fn c05_failure_persists_terminal_state_before_publishing_memory_phase() {
        const REQUEST_ID: &str = "req-c05-fail-order";
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("c05-fail-order");
        std::fs::create_dir_all(&dir).unwrap();
        let dir_json = dir.display().to_string();
        let fake = FakeInjector::ok();
        let mut hub = CreateTaskHub::stub_with(Box::new(|_, _, _| vec!["sid-x".to_string()]));
        // 锚定成功但归属未证明：必然走 fail_create_task（与 C-8 反例同一入口）。
        hub.pid_finder = Box::new(|_, _, _| {
            Ok(CreatePidAnchor {
                pid: 9999,
                launch_attribution: None,
            })
        });
        let hub = std::sync::Arc::new(hub);
        let state = create_state(
            hub.clone(),
            fake.clone(),
            create_claude_ready_screens(),
            create_host_default(),
            vec![],
            vec![],
        );
        persist_named_device(&state, "dev-c05-fail-order", "手机C05发布顺序");
        // 只写一次的证据（一）：给本请求行挂 TEMP 统计触发器（仅存在于本测试
        // 自建内存库）——计的是**真实 UPDATE 落库次数**（settings.value 行）。
        state.store.with(|conn| {
            conn.execute_batch(
                "CREATE TEMP TABLE create_request_updates (n INTEGER NOT NULL);
                 INSERT INTO create_request_updates (n) VALUES (0);
                 CREATE TEMP TRIGGER count_create_request_update
                 AFTER UPDATE OF value ON settings
                 WHEN NEW.key = 'remote.create_request.req-c05-fail-order'
                 BEGIN
                     UPDATE create_request_updates SET n = n + 1;
                 END;",
            )
            .unwrap();
        });
        // 只写一次的证据（二）：闸门命中次数（persist_create_request 进入真实
        // UPDATE 之前的次数）。触发计数证明「落库次数」，命中计数证明「落账调用
        // 次数」——两者都为 1 才排除「少写一次」与「补写一次」两种偏差。
        // 装闸须在 POST 之前：管线是 detached 的，装晚了会错过停点。
        let gate = super::api::persist_gate::install(REQUEST_ID);
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-fail-order"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir_json,
                        "expectedHostId": "test-host-stable",
                        "requestId": REQUEST_ID
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        // 管线已走到「回读完成、真实 UPDATE 尚未执行」这一刻。
        gate.wait_arrived(std::time::Duration::from_secs(30))
            .expect("管线未到达 persist_create_request 写前闸门（30s 超时）");
        // **关键断言**：持久写尚未发生时，内存态不得已是终态。
        // 若此处看到 failed/done，说明发布先于落账——进程恰好在此窗口内被杀/
        // 重启，重启收口只能给出通用「主机重启后…」文案，真实原因随之丢失。
        let at_gate = hub.snapshot(1).expect("任务 1 必须存在");
        assert!(
            at_gate.phase != "failed" && at_gate.phase != "done",
            "发布顺序缺陷：持久写入前内存态已发布终态（phase={}）——发布先于落账；\
             此窗口内进程被杀/重启，用户会看到假「启动中」，真实原因会退化成通用重启文案",
            at_gate.phase
        );
        gate.release();
        // 放闸后收口：内存终态与真实失败原因。
        let t = wait_terminal_within(&hub, 1, 1_200);
        assert_eq!(t.phase, "failed");
        assert!(t.uncertain, "归属未证明必须待核对");
        assert_eq!(t.spawned_pid, Some(9999));
        assert!(t.launch_attribution.is_none());
        assert!(fake.recorded_keys().is_empty(), "零处置键");
        assert!(fake.recorded().is_empty(), "零正文");
        let record = persisted_create_request(&state, REQUEST_ID).expect("原请求必须保留");
        assert_eq!(record["phase"], "failed", "{record}");
        assert_eq!(record["uncertain"], true, "{record}");
        assert!(record["launch_attribution"].is_null(), "{record}");
        assert!(
            record["detail"]
                .as_str()
                .unwrap_or("")
                .contains("CREATE_ATTRIBUTION_UNPROVEN"),
            "持久态必须保留真实失败原因（attribution_unproven），而不是重启后的通用文案：{record}"
        );
        let updates: i64 = state.store.with(|conn| {
            conn.query_row("SELECT n FROM create_request_updates", [], |row| row.get(0))
                .unwrap()
        });
        assert_eq!(updates, 1, "失败终态只允许推进一次持久记录（不多写）");
        // 落账调用次数同为 1：排除「调了两次 persist（一次落库成功一次补写）」。
        assert_eq!(
            gate.hits(),
            1,
            "persist_create_request 只允许被本请求命中一次（失败终态只写一次）"
        );
    }

    /// **panic 兜底 × Unreadable（数据损坏级回归）**：管线 panic 后回读原请求
    /// 记录若不可读，兜底**不得**用受理时的旧快照改写该记录。
    ///
    /// 为什么这是真缺陷：panic 兜底只在 `handle.await.is_err()`（管线闭包已
    /// unwind）时进入。`done` 在该路径上**可达**——管线可能已
    /// `persist_create_request(done)` 却还没发布内存 `done` 就 panic，此时内存
    /// 仍非终态（不走 `reached_terminal` 早退）；若回读因 DB 瞬时错误/部分损坏
    /// 返回 `Unreadable`，拿受理快照改写成 `failed` 落库，就把**已成功记录写成
    /// 失败**。`CreateRequestRead` 文档的不变式明写：`Unreadable` 不得覆盖原记录。
    ///
    /// 夹具：spawner 闭包内先把该请求键的 JSON 破坏（内存库真实 UPDATE），再
    /// panic。`spawn_blocking` 内的 panic 被 tokio 捕获为 `JoinError`（不杀测试
    /// 进程），这正是本夹具能成立的前提——兜底分支因此收到「管线已 panic」。
    ///
    /// 断言核心：键值必须仍是测试写入的损坏串（未被任何持久写覆盖），且不能被
    /// 解析成含 `phase: failed` 的合法 JSON；同时内存态必须收口为
    /// `failed + uncertain`（单飞额度已释放，不永久占位）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn c05_panic_fallback_never_overwrites_unreadable_record() {
        const REQUEST_ID: &str = "req-c05-panic-unreadable";
        // 测试写入的损坏串：故意不是合法 JSON（模拟 DB 瞬时错误/部分损坏的形态）。
        const CORRUPT: &str = "{corrupt-c05-panic-unreadable";
        let hub = std::sync::Arc::new(CreateTaskHub::stub());
        let mut state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            vec![],
            create_host_default(),
            vec![],
            vec![],
        );
        // 先 clone 存储句柄（Owned(Arc<Mutex<Connection>>) 共享同一内存库），供
        // spawner 闭包在 panic 前破坏持久记录。
        let store = state.store.clone();
        let corrupt_store = store.clone();
        std::sync::Arc::get_mut(&mut state)
            .expect("独占 state")
            .resume_spawner = std::sync::Arc::new(move |_: &crate::inject::resume::SpawnSpec| {
            // 记录已在 reserve_create_request 落库（phase=opening_terminal）；
            // 把它改成不可解析的坏 JSON，再让管线 panic——模拟「已落账但回读
            // 不可读」的最坏组合。
            corrupt_store.with(|conn| {
                conn.execute(
                    "UPDATE settings SET value = ?2 WHERE key = ?1",
                    rusqlite::params![format!("remote.create_request.{REQUEST_ID}"), CORRUPT],
                )
                .expect("测试注入的损坏写必须成功");
            });
            panic!("测试注入的管线 panic");
        });
        persist_named_device(&state, "dev-c05-panic-unreadable", "手机C05兜底不可读");
        let td = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let dir = td
            .path()
            .join("panic-unreadable")
            .to_string_lossy()
            .to_string();
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-panic-unreadable"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir,
                        "firstMessage": "panic-unreadable",
                        "expectedHostId": "test-host-stable",
                        "requestId": REQUEST_ID
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "受理回执不等待管线结果");
        // 兜底收口：内存态 failed + uncertain（单飞额度释放）。
        let t = wait_terminal_within(&hub, 1, 1_200);
        assert_eq!(t.phase, "failed");
        assert!(t.uncertain, "panic 兜底必须待核对（结果未知）");
        // **核心断言**：不可读记录不得被覆盖。
        let raw = store
            .with(|conn| {
                crate::database::dao::settings::try_get_setting_conn(
                    conn,
                    &format!("remote.create_request.{REQUEST_ID}"),
                )
            })
            .expect("读取持久记录不得失败");
        assert_eq!(
            raw.as_deref(),
            Some(CORRUPT),
            "panic 兜底覆盖了不可读的原请求记录——覆盖不可读记录会把可能已落账的\
             成功结果（done 可达）写成失败，属数据损坏级缺陷；原记录必须保持原样"
        );
        let parsed = serde_json::from_str::<serde_json::Value>(raw.as_deref().unwrap_or(""));
        assert!(
            parsed.is_err(),
            "不可读记录不得被改写成合法 JSON（尤其含 phase=failed 的失败账）：{raw:?}"
        );
        assert!(
            !raw.as_deref()
                .unwrap_or("")
                .contains("\"phase\":\"failed\""),
            "覆盖不可读记录会把可能已落账的成功结果写成失败（出现 failed 终态账）：{raw:?}"
        );
        // 单飞额度已释放：任务簿里不得残留非终态任务。
        let remaining_non_terminal: Vec<u64> = hub
            .tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, task)| task.phase != "done" && task.phase != "failed")
            .map(|(id, _)| *id)
            .collect();
        assert!(
            remaining_non_terminal.is_empty(),
            "兜底发布后不得残留非终态任务（会永久占用单飞额度）：{remaining_non_terminal:?}"
        );
    }

    /// **panic 兜底 × 可读记录（「该写时要写」互补回归）**：与
    /// `c05_panic_fallback_never_overwrites_unreadable_record` 互补——那条用例
    /// 只锁「不可读 → 不写」，本用例锁「可读 → **必须写**」。
    ///
    /// 缺口实证：若把 panic 兜底里的 `persist_create_request(&watch_st, &settled)`
    /// 整段删掉，旧用例三条断言（记录保持损坏 / 内存 failed / 无非终态残留）
    /// 仍然全绿——「panic 兜底确实会落账」这个行为无人守护。本用例就是为它
    /// 补的守护：记录在 panic 前保持可读（phase=opening_terminal），兜底必须把
    /// 它推进为 `failed + uncertain` 的合法 JSON，且 detail 是用户可以照着做
    /// 的原文文案（不是重启后的通用「主机重启后…」）。
    ///
    /// 夹具：spawner 闭包内**不破坏记录**，直接 panic——`spawn_blocking` 把
    /// panic 捕获为 `JoinError`（不杀测试进程），兜底分支因此收到「管线已 panic」。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn c05_panic_fallback_persists_failed_on_readable_record() {
        const REQUEST_ID: &str = "req-c05-panic-readable";
        // 与 `api.rs` 兜底分支内的 DETAIL 常量同文（该常量是局部 const，测试
        // 无法直接引用；逐字相等是行为契约的一部分——文案变了这里必须同步）。
        const DETAIL: &str = "创建管线异常中止，结果待核对——请返回看板手动核对";
        let hub = std::sync::Arc::new(CreateTaskHub::stub());
        let mut state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            vec![],
            create_host_default(),
            vec![],
            vec![],
        );
        // spawner 即 panic：管线在确认受理（领域记录已落库）之后、任何终态写入
        // 之前 unwind。不破坏记录——兜底回读应得到可读的 opening_terminal。
        std::sync::Arc::get_mut(&mut state)
            .expect("独占 state")
            .resume_spawner = std::sync::Arc::new(move |_: &crate::inject::resume::SpawnSpec| {
            panic!("测试注入的管线 panic");
        });
        persist_named_device(&state, "dev-c05-panic-readable", "手机C05兜底可读");
        let td = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let dir = td
            .path()
            .join("panic-readable")
            .to_string_lossy()
            .to_string();
        let app = router(state.clone());
        let r = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-panic-readable"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir,
                        "firstMessage": "panic-readable",
                        "expectedHostId": "test-host-stable",
                        "requestId": REQUEST_ID
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "受理回执不等待管线结果");
        // 兜底收口：内存态 failed + uncertain（单飞额度释放）。
        let t = wait_terminal_within(&hub, 1, 1_200);
        assert_eq!(t.phase, "failed");
        assert!(t.uncertain, "panic 兜底必须待核对（结果未知）");
        // 核心断言（「该写时要写」）：回读可读记录，必须已被兜底推进为失败终态。
        // 读原始串而非 `persisted_create_request`（后者把解析失败折叠成 None，
        // 无法区分「没写」与「写坏了」）。
        let raw = state
            .store
            .with(|conn| {
                crate::database::dao::settings::try_get_setting_conn(
                    conn,
                    &format!("remote.create_request.{REQUEST_ID}"),
                )
            })
            .expect("读取持久记录不得失败")
            .expect("原请求记录必须存在（受理阶段已落库）");
        // ⑥ 落账成功而非被跳过：原始串必须是合法 JSON 且可按记录形态反序列化。
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap_or_else(|e| {
            panic!("panic 兜底未落账：记录不是合法 JSON（原始串 {raw:?}）：{e}")
        });
        assert_eq!(
            parsed.get("request_id").and_then(|v| v.as_str()),
            Some(REQUEST_ID),
            "落账记录必须是本请求：{raw}"
        );
        // ⑤ 持久态三字段：phase/uncertain/detail 与兜底文案。
        assert_eq!(
            parsed.get("phase").and_then(|v| v.as_str()),
            Some("failed"),
            "panic 兜底必须把可读记录推进为 failed：{raw}"
        );
        assert_eq!(
            parsed.get("uncertain").and_then(|v| v.as_bool()),
            Some(true),
            "panic 兜底必须落 uncertain=true（结果未知，禁止普通重试）：{raw}"
        );
        assert_eq!(
            parsed.get("detail").and_then(|v| v.as_str()),
            Some(DETAIL),
            "持久态 detail 必须是兜底原文文案（重启后用户仍能看到可执行指引）：{raw}"
        );
        // ⑦ 内存态与持久态一致（同一收口结论，不是两套账）。
        assert_eq!(
            parsed.get("phase").and_then(|v| v.as_str()),
            Some(t.phase.as_str()),
            "内存态与持久态 phase 必须一致：内存 {} / 持久 {raw}",
            t.phase
        );
    }

    /// **失败臂 × 持久记录已是 done（数据损坏级回归）**：`fail_create_task` 在落账
    /// 前回读原记录若发现已是 `done`，不得把真实成功改写成失败。
    ///
    /// 为什么 `done` 在失败路径上也可见：`persist_create_request(done)` 可能返回
    /// `Err` 而**实际已写入**——SQLite 外部 `AFTER UPDATE` 触发器的 `RAISE(FAIL)`
    /// 语义会保留报错前已执行的修改；未来也可能出现其它写者。此时用失败态覆盖
    /// 就是数据损坏。
    ///
    /// 夹具：`resume_spawner` 在起窗时（pid 锚定之前）模拟外部写者把持久记录推进
    /// 成功终态，随后 `pid_finder` 返回归属未证明 → 管线必然调用
    /// `fail_create_task`。期望：持久记录保持 done，内存采纳该终态，create 审计
    /// 行仍然落库（失败尝试同样要留痕，但结果记为
    /// `superseded_by_persisted_done attempted=<code>`，不声称终态为失败）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn c05_fail_arm_does_not_downgrade_persisted_done() {
        const REQUEST_ID: &str = "req-c05-fail-done";
        let mut hub = CreateTaskHub::stub();
        // 锚定失败（归属未证明）：管线进入 fail_create_task。
        hub.pid_finder =
            Box::new(|_, _, _| Err("CREATE_ATTRIBUTION_UNPROVEN: 测试强制归属未证明".to_string()));
        let hub = std::sync::Arc::new(hub);
        let mut state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            vec![],
            create_host_default(),
            vec![],
            vec![],
        );
        let store = state.store.clone();
        std::sync::Arc::get_mut(&mut state)
            .expect("独占 state")
            .resume_spawner = std::sync::Arc::new(move |_: &crate::inject::resume::SpawnSpec| {
            // 受理记录已在 reserve_create_request 落库；把它推进为 done 终态
            // （保留其余字段，模拟「成功已落账但失败臂仍被触发」）。
            let key = format!("remote.create_request.{REQUEST_ID}");
            store.with(|conn| {
                let raw = crate::database::dao::settings::try_get_setting_conn(conn, &key)
                    .expect("读取受理记录不得失败")
                    .expect("受理记录必须已落库");
                let mut value: serde_json::Value =
                    serde_json::from_str(&raw).expect("受理记录必须是合法 JSON");
                value["phase"] = serde_json::json!("done");
                value["detail"] = serde_json::Value::Null;
                value["session_id"] = serde_json::json!("sid-external-done");
                value["uncertain"] = serde_json::json!(false);
                conn.execute(
                    "UPDATE settings SET value = ?2 WHERE key = ?1",
                    rusqlite::params![key, serde_json::to_string(&value).unwrap()],
                )
                .expect("测试注入的外部落账必须成功");
            });
            Ok(())
        });
        persist_named_device(&state, "dev-c05-fail-done", "手机C05失败臂终态保护");
        let td = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let dir = td.path().join("fail-done").to_string_lossy().to_string();
        let r = router(state.clone())
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-fail-done"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir,
                        "firstMessage": "fail-done",
                        "expectedHostId": "test-host-stable",
                        "requestId": REQUEST_ID
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "受理回执不等待管线结果");
        // 内存态必须采纳已落账的 done 终态，不得发布失败。
        let t = wait_terminal_within(&hub, 1, 1_200);
        assert_eq!(
            t.phase, "done",
            "持久终态已是 done：fail_create_task 不得把真实成功改写成失败"
        );
        assert_eq!(t.session_id.as_deref(), Some("sid-external-done"));
        assert!(!t.uncertain, "已落账的成功终态不是待核对");
        // 原始记录不得被失败态覆盖。
        let raw = state
            .store
            .with(|conn| {
                crate::database::dao::settings::try_get_setting_conn(
                    conn,
                    &format!("remote.create_request.{REQUEST_ID}"),
                )
            })
            .expect("读取持久记录不得失败")
            .expect("原请求记录必须存在");
        let record: serde_json::Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("持久记录必须是合法 JSON（原始串 {raw:?}）：{e}"));
        assert_eq!(
            record["phase"], "done",
            "fail_create_task 覆盖了已落账的成功终态：{record}"
        );
        assert_eq!(
            record["session_id"], "sid-external-done",
            "失败覆盖会抹掉真实 session_id：{record}"
        );
        // 审计职责不因终态归属而消失：create 审计行仍必须落库（记录本次失败尝试）。
        // **修复 4**：采纳成功终态时结果不得写成 `failed:<code>`（内存 done / 审计
        // failed 的矛盾），改为 `superseded_by_persisted_done attempted=<code>`。
        let rows = wait_audit_rows_until(&state, |rows| rows.iter().any(|r| r.action == "create"));
        let create = rows
            .iter()
            .find(|r| r.action == "create")
            .expect("必须保留 create 审计行（本函数对审计的职责）");
        assert_eq!(
            create.result, "superseded_by_persisted_done attempted=attribution_unproven",
            "{rows:?}"
        );
    }

    /// **失败臂 × Unreadable（数据完整性优先）**：回读原记录不可读时（`db_read_failed`
    /// 瞬时读错或 `record_corrupt` 真损坏），失败臂不得拿受理快照写 `failed`
    /// 覆盖原记录——瞬时读错时记录可能完好、甚至已是 `done`。代价：持久态可能
    /// 停在 `opening_terminal`，重启后 GET 走通用「主机重启后…」文案（数据完整性
    /// 优先于文案精度的可接受降级）。
    ///
    /// 夹具：`resume_spawner` 在起窗前把原记录破坏为不可解析串，随后 `pid_finder`
    /// 返回归属未证明 → 管线进入 `fail_create_task`，回读必得 `Unreadable`。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn c05_fail_arm_never_overwrites_unreadable_record() {
        const REQUEST_ID: &str = "req-c05-fail-unreadable";
        const CORRUPT: &str = "{corrupt-c05-fail-unreadable";
        let mut hub = CreateTaskHub::stub();
        hub.pid_finder =
            Box::new(|_, _, _| Err("CREATE_ATTRIBUTION_UNPROVEN: 测试强制归属未证明".to_string()));
        let hub = std::sync::Arc::new(hub);
        let mut state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            vec![],
            create_host_default(),
            vec![],
            vec![],
        );
        let store = state.store.clone();
        let corrupt_store = store.clone();
        std::sync::Arc::get_mut(&mut state)
            .expect("独占 state")
            .resume_spawner = std::sync::Arc::new(move |_: &crate::inject::resume::SpawnSpec| {
            corrupt_store.with(|conn| {
                conn.execute(
                    "UPDATE settings SET value = ?2 WHERE key = ?1",
                    rusqlite::params![format!("remote.create_request.{REQUEST_ID}"), CORRUPT],
                )
                .expect("测试注入的损坏写必须成功");
            });
            Ok(())
        });
        persist_named_device(&state, "dev-c05-fail-unreadable", "手机C05失败臂不可读");
        let td = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let dir = td
            .path()
            .join("fail-unreadable")
            .to_string_lossy()
            .to_string();
        let r = router(state.clone())
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-fail-unreadable"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir,
                        "firstMessage": "fail-unreadable",
                        "expectedHostId": "test-host-stable",
                        "requestId": REQUEST_ID
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "受理回执不等待管线结果");
        // 内存仍必须收口为 failed + uncertain（单飞额度释放），但不得写库。
        let t = wait_terminal_within(&hub, 1, 1_200);
        assert_eq!(t.phase, "failed");
        assert!(t.uncertain, "归属未证明必须待核对");
        // 核心断言：不可读记录不得被任何持久写覆盖。
        let raw = store
            .with(|conn| {
                crate::database::dao::settings::try_get_setting_conn(
                    conn,
                    &format!("remote.create_request.{REQUEST_ID}"),
                )
            })
            .expect("读取持久记录不得失败");
        assert_eq!(
            raw.as_deref(),
            Some(CORRUPT),
            "失败臂覆盖了不可读的原请求记录——瞬时读错时记录可能完好甚至已是 \
             done，覆盖即数据损坏；原记录必须保持原样"
        );
        // 审计行仍必须写（失败尝试留痕）。
        let rows = wait_audit_rows_until(&state, |rows| rows.iter().any(|r| r.action == "create"));
        let create = rows
            .iter()
            .find(|r| r.action == "create")
            .expect("必须保留 create 审计行");
        assert_eq!(create.result, "zero_write:attribution_unproven", "{rows:?}");
        // 单飞额度已释放：不得残留非终态任务。
        let remaining_non_terminal: Vec<u64> = hub
            .tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, task)| task.phase != "done" && task.phase != "failed")
            .map(|(id, _)| *id)
            .collect();
        assert!(
            remaining_non_terminal.is_empty(),
            "收口后不得残留非终态任务（会永久占用单飞额度）：{remaining_non_terminal:?}"
        );
    }

    /// **完成臂 × Unreadable（不盲目宣称成功）**：完成臂回读原记录不可读时不得用
    /// `record.clone()`（受理快照：`spawned_pid: None`、`launch_attribution: None`）
    /// 写 `done`——那会抹掉真实 `session_id`/归属，而 `done` 决定前端能否导航，
    /// 错误 session_id 会跳到错误会话。无法可靠落账 → 不宣称成功，按待核对收口
    /// （与 persist 失败同一处置）。
    ///
    /// 夹具：物化轮询的 `confirm_probe`（完成判定前最后一次回调）把原记录破坏为
    /// 不可解析串；此后完成臂回读必得 `Unreadable`。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn c05_done_arm_unreadable_record_is_unknown_not_done() {
        const REQUEST_ID: &str = "req-c05-done-unreadable";
        const CORRUPT: &str = "{corrupt-c05-done-unreadable";
        let mut hub = CreateTaskHub::stub_with(Box::new(|_, _, _| vec!["sid-x".to_string()]));
        hub.launch_attribution = Box::new(|_, _, _| Some("sid-x".to_string()));
        let hub = std::sync::Arc::new(hub);
        let mut state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            create_claude_ready_screens(),
            create_host_default(),
            vec![],
            vec![],
        );
        let store = state.store.clone();
        let corrupt_store = store.clone();
        let corrupted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let corrupted_flag = corrupted.clone();
        std::sync::Arc::get_mut(&mut state)
            .expect("独占 state")
            .confirm_probe = std::sync::Arc::new(move |_, _, _| {
            // 只在首次命中时破坏记录：此时归属已落账，完成臂回读将不可读。
            if !corrupted_flag.swap(true, std::sync::atomic::Ordering::SeqCst) {
                corrupt_store.with(|conn| {
                    conn.execute(
                        "UPDATE settings SET value = ?2 WHERE key = ?1",
                        rusqlite::params![format!("remote.create_request.{REQUEST_ID}"), CORRUPT],
                    )
                    .expect("测试注入的损坏写必须成功");
                });
            }
            true
        });
        persist_named_device(&state, "dev-c05-done-unreadable", "手机C05完成臂不可读");
        let td = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let dir = td
            .path()
            .join("done-unreadable")
            .to_string_lossy()
            .to_string();
        let r = router(state.clone())
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-done-unreadable"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir,
                        "firstMessage": "done-unreadable",
                        "expectedHostId": "test-host-stable",
                        "requestId": REQUEST_ID
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "受理回执不等待管线结果");
        let t = wait_terminal_within(&hub, 1, 2_000);
        assert_eq!(
            t.phase, "failed",
            "完成臂在落账不可靠时不得宣称 done（不得发布可导航成功态）"
        );
        assert!(t.uncertain, "结果未知必须待核对");
        assert!(t.session_id.is_none(), "不得发布 session_id / 不得跳转");
        assert!(
            t.detail
                .as_deref()
                .unwrap_or_default()
                .contains("CREATE_PERSIST_FAILED"),
            "detail 必须按待核对收口：{:?}",
            t.detail
        );
        // 核心断言：不可读记录不得被改成 done（写库即覆盖真实 session_id 风险）。
        let raw = store
            .with(|conn| {
                crate::database::dao::settings::try_get_setting_conn(
                    conn,
                    &format!("remote.create_request.{REQUEST_ID}"),
                )
            })
            .expect("读取持久记录不得失败");
        assert_eq!(
            raw.as_deref(),
            Some(CORRUPT),
            "完成臂覆盖了不可读的原请求记录——受理快照会抹掉真实 session_id/归属，\
             写 done 即可能让前端跳到错误会话；原记录必须保持原样"
        );
        // 审计：不得出现 create ok 行。
        let rows = wait_audit_rows_until(&state, |rows| rows.iter().any(|r| r.action == "create"));
        assert!(
            rows.iter()
                .all(|r| !(r.action == "create" && r.result == "ok")),
            "不得出现 create ok 行：{rows:?}"
        );
        assert!(
            rows.iter()
                .any(|r| r.action == "create" && r.result == "uncertain:create_persist_failed"),
            "必须落 create 失败审计行：{rows:?}"
        );
    }

    /// **修复 1 回归（Blocker）：瞬时读错恢复后不得写 failed**。
    ///
    /// 缺陷链路：完成臂读到 `Unreadable` → 拒绝写 `done` → 转 `fail_create_task`；
    /// 收口函数内部**再读一次**，若这次瞬时读错已恢复（读到 `opening_terminal`），
    /// 旧实现就写 `failed` 落库——而此刻管线已持有 `verified = Some(sid)`（本次创建
    /// 确实成功）的证据。把已知成功记成失败，用户看到失败提示后会重开新请求 →
    /// 第二个窗口 + 重复首句。
    ///
    /// 夹具（确定性两次读）：`confirm_probe` 首次命中时**先备份**原记录再破坏 JSON；
    /// `load_gate` 在完成臂那次不可读读完之后、返回调用方之前停住，测试把记录恢复
    /// 为备份的合法串再放行——失败收口的第二次读因此读到 `Loaded(opening_terminal)`。
    ///
    /// 核心断言：持久记录的 phase **不是** `failed`（保持恢复后的 `opening_terminal`）；
    /// 内存态收口为待核对（`failed + uncertain`，单飞额度释放）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn c05_done_arm_unreadable_recovery_does_not_write_failed() {
        const REQUEST_ID: &str = "req-c05-done-unreadable-recovery";
        const CORRUPT: &str = "{corrupt-c05-done-unreadable-recovery";
        let mut hub = CreateTaskHub::stub_with(Box::new(|_, _, _| vec!["sid-x".to_string()]));
        hub.launch_attribution = Box::new(|_, _, _| Some("sid-x".to_string()));
        let hub = std::sync::Arc::new(hub);
        let mut state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            create_claude_ready_screens(),
            create_host_default(),
            vec![],
            vec![],
        );
        let store = state.store.clone();
        let probe_store = store.clone();
        // 备份的原始合法记录（受理 + 归属落账后的形态，phase=opening_terminal）。
        let backup = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
        let backup_in_probe = backup.clone();
        let corrupted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let corrupted_flag = corrupted.clone();
        std::sync::Arc::get_mut(&mut state)
            .expect("独占 state")
            .confirm_probe = std::sync::Arc::new(move |_, _, _| {
            // 只在首次命中时备份+破坏：此时归属已落账，完成臂回读将不可读。
            if !corrupted_flag.swap(true, std::sync::atomic::Ordering::SeqCst) {
                probe_store.with(|conn| {
                    let key = format!("remote.create_request.{REQUEST_ID}");
                    let raw = crate::database::dao::settings::try_get_setting_conn(conn, &key)
                        .expect("读取受理记录不得失败")
                        .expect("受理记录必须已落库");
                    *backup_in_probe.lock().unwrap_or_else(|e| e.into_inner()) = Some(raw);
                    conn.execute(
                        "UPDATE settings SET value = ?2 WHERE key = ?1",
                        rusqlite::params![key, CORRUPT],
                    )
                    .expect("测试注入的损坏写必须成功");
                });
            }
            true
        });
        // 闸门须在 POST 之前装：管线是 detached 的，装晚了会错过停点。
        let load_gate = super::api::load_gate::install(REQUEST_ID);
        persist_named_device(
            &state,
            "dev-c05-done-unreadable-recovery",
            "手机C05完成臂读错恢复",
        );
        let td = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let dir = td
            .path()
            .join("done-unreadable-recovery")
            .to_string_lossy()
            .to_string();
        let r = router(state.clone())
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-done-unreadable-recovery"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir,
                        "firstMessage": "done-unreadable-recovery",
                        "expectedHostId": "test-host-stable",
                        "requestId": REQUEST_ID
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "受理回执不等待管线结果");
        // 完成臂第一次读得 Unreadable，管线停在本闸内。
        load_gate
            .wait_arrived(std::time::Duration::from_secs(30))
            .expect("完成臂未在 30s 内读到不可读记录（load_gate 未命中）");
        // 闸内把记录恢复为备份的合法串——模拟「瞬时读错已恢复」。
        let restored = backup
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .expect("confirm_probe 必须已备份原记录");
        store.with(|conn| {
            conn.execute(
                "UPDATE settings SET value = ?2 WHERE key = ?1",
                rusqlite::params![format!("remote.create_request.{REQUEST_ID}"), restored],
            )
            .expect("测试恢复记录必须成功");
        });
        load_gate.release();
        // 内存态收口：failed + uncertain（单飞额度释放，不得卡在非终态）。
        let t = wait_terminal_within(&hub, 1, 2_000);
        assert_eq!(t.phase, "failed", "结果未知必须收口为待核对失败态");
        assert!(t.uncertain, "结果未知必须待核对");
        // **核心断言**：失败收口的第二次回读已恢复可读，仍不得写 failed。
        let raw = store
            .with(|conn| {
                crate::database::dao::settings::try_get_setting_conn(
                    conn,
                    &format!("remote.create_request.{REQUEST_ID}"),
                )
            })
            .expect("读取持久记录不得失败")
            .expect("恢复后的原记录必须存在");
        let parsed: serde_json::Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("持久记录必须是合法 JSON（原始串 {raw:?}）：{e}"));
        assert_ne!(
            parsed["phase"], "failed",
            "瞬时读错恢复后不得凭空写 failed——此刻管线已持有 verified 证据，写 failed \
             等于把已知成功记成失败，用户会重开新请求造成第二个窗口 + 重复首句：{parsed}"
        );
        assert_eq!(
            parsed["phase"], "opening_terminal",
            "原记录必须保持恢复后的原值（未被失败收口改写）：{parsed}"
        );
        assert_eq!(
            parsed["uncertain"], false,
            "原记录不得被标成待核对（内存态才是本次收口结论）：{parsed}"
        );
    }

    /// **修复 3 + 修复 4 回归（Major）**：`fail_create_task` 采纳已落账 `done` 终态时
    /// 必须带齐归属证据。
    ///
    /// 缺陷：采纳分支只复制 phase/detail/session_id/uncertain，漏 `launch_attribution`
    /// 与 `spawned_pid`。状态 GET（`api.rs` `session_create_status`）会用 hub 的这两个
    /// 字段覆盖持久值——采纳后 hub 里是 None，一条有效 `done` 因此被判
    /// `CREATE_DONE_UNPROVEN` 降级为待核对，用户失去跳转入口。
    ///
    /// 审计（修复 4）：采纳成功终态时不得再落 `failed:<code>` 行（内存 done / 审计
    /// failed 的矛盾）；本用例同时断言落 `superseded_by_persisted_done...` 形式。
    ///
    /// 夹具：`resume_spawner` 在起窗时把受理记录推进为 done（带归属与 pid），
    /// 随后 `pid_finder` 返回归属未证明 → 管线进入 `fail_create_task` 采纳路径。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn c05_terminal_adoption_preserves_attribution() {
        const REQUEST_ID: &str = "req-c05-adopt-attribution";
        let mut hub = CreateTaskHub::stub();
        // 锚定失败（归属未证明）：管线进入 fail_create_task 的 done 采纳路径。
        hub.pid_finder =
            Box::new(|_, _, _| Err("CREATE_ATTRIBUTION_UNPROVEN: 测试强制归属未证明".to_string()));
        let hub = std::sync::Arc::new(hub);
        let mut state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            vec![],
            create_host_default(),
            vec![],
            vec![],
        );
        let store = state.store.clone();
        std::sync::Arc::get_mut(&mut state)
            .expect("独占 state")
            .resume_spawner = std::sync::Arc::new(move |_: &crate::inject::resume::SpawnSpec| {
            // 受理记录已在 reserve_create_request 落库；推进为带归属证据的 done。
            let key = format!("remote.create_request.{REQUEST_ID}");
            store.with(|conn| {
                let raw = crate::database::dao::settings::try_get_setting_conn(conn, &key)
                    .expect("读取受理记录不得失败")
                    .expect("受理记录必须已落库");
                let mut value: serde_json::Value =
                    serde_json::from_str(&raw).expect("受理记录必须是合法 JSON");
                value["phase"] = serde_json::json!("done");
                value["detail"] = serde_json::Value::Null;
                value["session_id"] = serde_json::json!("sid-adopted-done");
                value["uncertain"] = serde_json::json!(false);
                value["launch_attribution"] =
                    serde_json::json!(crate::inject::create::LAUNCH_ATTRIBUTION_MARKER_ENV);
                value["spawned_pid"] = serde_json::json!(4242);
                conn.execute(
                    "UPDATE settings SET value = ?2 WHERE key = ?1",
                    rusqlite::params![key, serde_json::to_string(&value).unwrap()],
                )
                .expect("测试注入的外部落账必须成功");
            });
            Ok(())
        });
        persist_named_device(&state, "dev-c05-adopt-attribution", "手机C05采纳归属");
        let td = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let dir = td
            .path()
            .join("adopt-attribution")
            .to_string_lossy()
            .to_string();
        let r = router(state.clone())
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-adopt-attribution"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir,
                        "firstMessage": "adopt-attribution",
                        "expectedHostId": "test-host-stable",
                        "requestId": REQUEST_ID
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "受理回执不等待管线结果");
        let t = wait_terminal_within(&hub, 1, 1_200);
        assert_eq!(t.phase, "done", "持久终态已是 done：必须采纳而不是发布失败");
        assert_eq!(t.session_id.as_deref(), Some("sid-adopted-done"));
        // **核心断言（修复 3）**：归属证据必须一并采纳，否则状态 GET 会用 None
        // 覆盖持久值把有效 done 降级为 CREATE_DONE_UNPROVEN 待核对。
        assert_eq!(
            t.launch_attribution.as_deref(),
            Some(crate::inject::create::LAUNCH_ATTRIBUTION_MARKER_ENV),
            "采纳 done 终态时丢失了 launch_attribution：{:?}",
            t.launch_attribution
        );
        assert_eq!(
            t.spawned_pid,
            Some(4242),
            "采纳 done 终态时丢失了 spawned_pid：{:?}",
            t.spawned_pid
        );
        assert!(!t.uncertain, "已落账的成功终态不是待核对");
        // **修复 4**：审计是流水、终态是结论——本次失败尝试必须留痕，但不得
        // 声称任务终态为失败（内存与持久都已是 done）。
        let rows = wait_audit_rows_until(&state, |rows| rows.iter().any(|r| r.action == "create"));
        assert!(
            rows.iter().all(|r| {
                !(r.action == "create"
                    && (r.result.starts_with("failed:")
                        || r.result.starts_with("uncertain:")
                        || r.result.starts_with("zero_write:")))
            }),
            "采纳成功终态后不得再落失败前缀审计行（内存 done / 审计 failed|uncertain|zero_write 矛盾）：{rows:?}"
        );
        assert!(
            rows.iter()
                .any(|r| r.action == "create"
                    && r.result.starts_with("superseded_by_persisted_done")),
            "本次失败尝试必须留痕（superseded_by_persisted_done 形式）：{rows:?}"
        );
    }

    /// **修复 3 第二个采纳点（panic 兜底）回归**：管线 panic 后回读到已落账的
    /// `done` 终态时，采纳分支同样必须带齐归属证据。
    ///
    /// 缺陷同 `fail_create_task` 采纳分支：只复制 phase/detail/session_id/uncertain，
    /// 漏 `launch_attribution` 与 `spawned_pid` → 状态 GET 以内存态 `None` 覆盖持久
    /// 值，把有效 `done` 判成 `CREATE_DONE_UNPROVEN` 待核对，用户失去跳转入口。
    ///
    /// 夹具：`resume_spawner` 把受理记录推进为带归属证据的 done 后 panic——
    /// `spawn_blocking` 捕获为 `JoinError`，兜底分支回读到该 done 并采纳。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn c05_panic_fallback_adoption_preserves_attribution() {
        const REQUEST_ID: &str = "req-c05-panic-adopt-attribution";
        let hub = std::sync::Arc::new(CreateTaskHub::stub());
        let mut state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            vec![],
            create_host_default(),
            vec![],
            vec![],
        );
        let store = state.store.clone();
        std::sync::Arc::get_mut(&mut state)
            .expect("独占 state")
            .resume_spawner = std::sync::Arc::new(move |_: &crate::inject::resume::SpawnSpec| {
            // 受理记录已在 reserve_create_request 落库；推进为带归属证据的 done
            // （模拟「成功已落账、内存 done 尚未发布」的 panic 时点）。
            let key = format!("remote.create_request.{REQUEST_ID}");
            store.with(|conn| {
                let raw = crate::database::dao::settings::try_get_setting_conn(conn, &key)
                    .expect("读取受理记录不得失败")
                    .expect("受理记录必须已落库");
                let mut value: serde_json::Value =
                    serde_json::from_str(&raw).expect("受理记录必须是合法 JSON");
                value["phase"] = serde_json::json!("done");
                value["detail"] = serde_json::Value::Null;
                value["session_id"] = serde_json::json!("sid-panic-adopted-done");
                value["uncertain"] = serde_json::json!(false);
                value["launch_attribution"] =
                    serde_json::json!(crate::inject::create::LAUNCH_ATTRIBUTION_MARKER_ENV);
                value["spawned_pid"] = serde_json::json!(4242);
                conn.execute(
                    "UPDATE settings SET value = ?2 WHERE key = ?1",
                    rusqlite::params![key, serde_json::to_string(&value).unwrap()],
                )
                .expect("测试注入的外部落账必须成功");
            });
            panic!("测试注入的管线 panic");
        });
        persist_named_device(
            &state,
            "dev-c05-panic-adopt-attribution",
            "手机C05兜底采纳归属",
        );
        let td = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let dir = td
            .path()
            .join("panic-adopt-attribution")
            .to_string_lossy()
            .to_string();
        let r = router(state.clone())
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-panic-adopt-attribution"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir,
                        "firstMessage": "panic-adopt-attribution",
                        "expectedHostId": "test-host-stable",
                        "requestId": REQUEST_ID
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "受理回执不等待管线结果");
        let t = wait_terminal_within(&hub, 1, 1_200);
        assert_eq!(
            t.phase, "done",
            "回读到已落账 done：兜底必须采纳而不是发布失败"
        );
        assert_eq!(t.session_id.as_deref(), Some("sid-panic-adopted-done"));
        // **核心断言（修复 3）**：panic 兜底采纳分支也必须带齐归属证据。
        assert_eq!(
            t.launch_attribution.as_deref(),
            Some(crate::inject::create::LAUNCH_ATTRIBUTION_MARKER_ENV),
            "panic 兜底采纳 done 终态时丢失了 launch_attribution：{:?}",
            t.launch_attribution
        );
        assert_eq!(
            t.spawned_pid,
            Some(4242),
            "panic 兜底采纳 done 终态时丢失了 spawned_pid：{:?}",
            t.spawned_pid
        );
        assert!(!t.uncertain, "已落账的成功终态不是待核对");
    }

    /// **完成臂 × Missing（补充回归）**：记录在归属落账后被人为删除（删后重建的
    /// 窗口）时，完成臂同样不得凭空写 done。旧实现靠 `persist_create_request`
    /// 的「原记录缺失」错误兜底，本用例锁住显式分支后行为不变：失败收口、
    /// 不造出任何 done 记录。注：该场景修复前已是 fail-closed（persist 必然
    /// 报缺行），故不视为本轮 RED，只作行为锁。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn c05_done_arm_missing_record_is_unknown_not_done() {
        const REQUEST_ID: &str = "req-c05-done-missing";
        let mut hub = CreateTaskHub::stub_with(Box::new(|_, _, _| vec!["sid-x".to_string()]));
        hub.launch_attribution = Box::new(|_, _, _| Some("sid-x".to_string()));
        let hub = std::sync::Arc::new(hub);
        let mut state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            create_claude_ready_screens(),
            create_host_default(),
            vec![],
            vec![],
        );
        let store = state.store.clone();
        let delete_store = store.clone();
        let deleted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let deleted_flag = deleted.clone();
        std::sync::Arc::get_mut(&mut state)
            .expect("独占 state")
            .confirm_probe = std::sync::Arc::new(move |_, _, _| {
            if !deleted_flag.swap(true, std::sync::atomic::Ordering::SeqCst) {
                delete_store.with(|conn| {
                    conn.execute(
                        "DELETE FROM settings WHERE key = ?1",
                        rusqlite::params![format!("remote.create_request.{REQUEST_ID}")],
                    )
                    .expect("测试删除原记录必须成功");
                });
            }
            true
        });
        persist_named_device(&state, "dev-c05-done-missing", "手机C05完成臂缺行");
        // **修复 2 回归**：`persist_create_request` 是 UPDATE-only，缺行分支若仍
        // 尝试写入，只会多一次无效 SQL + 一条误导性 error 日志；更关键的是
        // 「回读到缺行后、UPDATE 前若有同键新行出现」会被旧快照覆盖。用
        // `fail_persist_probe` 数失败收口是否发起写入：修复后必须为 0。
        let probe = super::api::fail_persist_probe::install(REQUEST_ID);
        let td = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let dir = td.path().join("done-missing").to_string_lossy().to_string();
        let r = router(state.clone())
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-done-missing"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir,
                        "firstMessage": "done-missing",
                        "expectedHostId": "test-host-stable",
                        "requestId": REQUEST_ID
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "受理回执不等待管线结果");
        let t = wait_terminal_within(&hub, 1, 2_000);
        assert_eq!(t.phase, "failed", "缺行时完成臂不得宣称 done");
        assert!(t.uncertain, "结果未知必须待核对");
        assert!(t.session_id.is_none(), "不得发布 session_id");
        let raw = store
            .with(|conn| {
                crate::database::dao::settings::try_get_setting_conn(
                    conn,
                    &format!("remote.create_request.{REQUEST_ID}"),
                )
            })
            .expect("读取持久记录不得失败");
        assert_eq!(
            raw, None,
            "完成臂不得凭空重建原记录（persist 只更新、不插入）：{raw:?}"
        );
        // **修复 2 核心断言**：缺行分支不得发起任何写入尝试。
        assert_eq!(
            probe.hits(),
            0,
            "缺行分支仍尝试了持久写（persist UPDATE-only 必失败；且回读缺行→UPDATE 前 \
             若有同键新行出现，旧快照会覆盖新行）"
        );
        let rows = wait_audit_rows_until(&state, |rows| rows.iter().any(|r| r.action == "create"));
        assert!(
            rows.iter()
                .all(|r| !(r.action == "create" && r.result == "ok")),
            "不得出现 create ok 行：{rows:?}"
        );
    }

    /// **修复 2 定向回归（Allow 路径 × 缺行）**：失败收口在 `Allow` 策略下回读到
    /// `Missing` 时不得发起持久写。
    ///
    /// 为什么必须单独一条：上面的完成臂缺行用例传的是 `Forbid`（修复 1），写入
    /// 已被策略短路，`Missing` 分支自身是否尝试写无从观察。本用例走**常规失败臂**
    /// （`Allow`）：`pid_finder` 返回归属未证明、`resume_spawner` 删除原记录 →
    /// `fail_create_task` 回读必得 `Missing`。
    ///
    /// 断言：`fail_persist_probe.hits() == 0`（一次写入尝试都没有），记录仍为 None。
    /// 修复前该计数为 1（UPDATE-only 缺行必然失败，多一次无效 SQL + 误导性日志，
    /// 且与「同键新行刚出现」的窗口竞态会用旧快照覆盖新行）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn c05_fail_arm_missing_record_does_not_persist() {
        const REQUEST_ID: &str = "req-c05-fail-missing";
        let mut hub = CreateTaskHub::stub();
        hub.pid_finder =
            Box::new(|_, _, _| Err("CREATE_ATTRIBUTION_UNPROVEN: 测试强制归属未证明".to_string()));
        let hub = std::sync::Arc::new(hub);
        let mut state = create_state(
            hub.clone(),
            FakeInjector::ok(),
            vec![],
            create_host_default(),
            vec![],
            vec![],
        );
        let store = state.store.clone();
        std::sync::Arc::get_mut(&mut state)
            .expect("独占 state")
            .resume_spawner = std::sync::Arc::new(move |_: &crate::inject::resume::SpawnSpec| {
            // 受理记录已在 reserve_create_request 落库；起窗时删掉它——模拟
            // 「回读到缺行」的窗口（删后重建/外部清理）。
            store
                .with(|conn| {
                    conn.execute(
                        "DELETE FROM settings WHERE key = ?1",
                        rusqlite::params![format!("remote.create_request.{REQUEST_ID}")],
                    )
                })
                .expect("测试删除原记录必须成功");
            Ok(())
        });
        // 探针须在 POST 之前装：管线是 detached 的，装晚了会错过观测。
        let probe = super::api::fail_persist_probe::install(REQUEST_ID);
        persist_named_device(&state, "dev-c05-fail-missing", "手机C05失败臂缺行");
        let td = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir_in");
        let dir = td.path().join("fail-missing").to_string_lossy().to_string();
        let r = router(state.clone())
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c05-fail-missing"),
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir,
                        "firstMessage": "fail-missing",
                        "expectedHostId": "test-host-stable",
                        "requestId": REQUEST_ID
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "受理回执不等待管线结果");
        // 内存态照常收口（策略只控持久写，不控内存态与审计）。
        let t = wait_terminal_within(&hub, 1, 1_200);
        assert_eq!(t.phase, "failed", "缺行时失败收口仍须发布失败态");
        assert!(t.uncertain, "归属未证明必须待核对");
        // **核心断言（修复 2）**：缺行分支不得发起任何持久写尝试。
        assert_eq!(
            probe.hits(),
            0,
            "缺行分支仍尝试了持久写（persist UPDATE-only 必失败；且回读缺行→UPDATE 前 \
             若有同键新行出现，旧快照会覆盖新行）"
        );
        let raw = state
            .store
            .with(|conn| {
                crate::database::dao::settings::try_get_setting_conn(
                    conn,
                    &format!("remote.create_request.{REQUEST_ID}"),
                )
            })
            .expect("读取持久记录不得失败");
        assert_eq!(raw, None, "缺行分支不得凭空重建原记录：{raw:?}");
        // 审计仍须留痕（审计是流水，不因持久写被跳过而消失）。
        let rows = wait_audit_rows_until(&state, |rows| rows.iter().any(|r| r.action == "create"));
        assert!(
            rows.iter()
                .any(|r| r.action == "create"
                    && r.result.starts_with("zero_write:attribution_unproven")),
            "失败尝试必须留痕：{rows:?}"
        );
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
        let payload = |p: &str, request_id: &str| {
            serde_json::json!({
                "tool": "claude",
                "projectPath": p,
                "expectedHostId": "test-host-stable",
                "requestId": request_id
            })
            .to_string()
        };

        let r = app
            .clone()
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c6c"),
                Some(&payload(&dir, "req-c6c-first")),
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
                Some(&payload(&dir_other, "req-c6c-second")),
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
        assert!(t.uncertain, "物化超时可能已写首句，只能结果待核对");
        assert!(t.detail.as_deref().unwrap_or_default().contains("物化超时"));

        let r3 = app
            .oneshot(req(
                "POST",
                "/m/api/v1/session-create",
                Some("mam_device=dev-c6c"),
                Some(&payload(&dir, "req-c6c-third")),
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
        // C05：目录 + 首句尾戳只是线索；完成态必须由已证实归属触发——本用例
        // 关心 status 端点快照，注入「已证实 sid = 唯一命中候选」的正例归属。
        let mut hub = CreateTaskHub::stub_with(Box::new(|_, _, _| vec!["sid-c6-ok".to_string()]));
        hub.launch_attribution = Box::new(|_, _, _| Some("sid-c6-ok".to_string()));
        let state = create_state(
            std::sync::Arc::new(hub),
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
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir,
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c6d-status"
                    })
                    .to_string(),
                ),
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["taskId"], 1);
        let t = wait_terminal(&hub, 1);
        assert_eq!(t.phase, "done");

        // 纯数字 taskId 不再是合法查询身份，即使当前内存中确有该任务。
        let numeric = app
            .clone()
            .oneshot(req(
                "GET",
                "/m/api/v1/session-create/status?taskId=1",
                Some("mam_device=dev-c6d"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(numeric.status(), 404);

        // 全绑定终态快照：requestId + host + tool + projectPath。
        let request_id = v["requestId"].as_str().expect("受理必须返回原 requestId");
        let r = app
            .oneshot(req(
                "GET",
                &format!(
                    "/m/api/v1/session-create/status?requestId={request_id}&expectedHostId=test-host-stable&tool=claude&projectPath={}",
                    query_encode_for_test(&dir)
                ),
                Some("mam_device=dev-c6d"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let snapshot: serde_json::Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(snapshot["phase"], "done", "{snapshot}");
        assert_eq!(snapshot["sessionId"], "sid-c6-ok", "{snapshot}");
        assert_eq!(
            snapshot["spawnedPid"], 4242,
            "pid 锚定缝假体值透出：{snapshot}"
        );
        assert_eq!(snapshot["projectPath"], dir, "{snapshot}");
        assert_eq!(snapshot["uncertain"], false, "{snapshot}");
    }

    /// ⑤ 审计三类行（内存库可查，设备名 = 发起设备 cookie 名）：
    /// 成功链 = dialog（场景+键序）+ send（首句原文）+ create（ok, session_id=物化者）；
    /// 失败链 = create（`zero_write:<code>`/`uncertain:<code>`, session_id=""），无 dialog/send 行。
    #[tokio::test]
    async fn create_audit_rows_success_and_failure() {
        // ---- 成功链 ----
        // C05：成功链必须有已证实归属（启发式唯一候选不再自动 done）。
        let mut hub = CreateTaskHub::stub_with(Box::new(|_, _, _| vec!["sid-audit-1".to_string()]));
        hub.launch_attribution = Box::new(|_, _, _| Some("sid-audit-1".to_string()));
        let state = create_state(
            std::sync::Arc::new(hub),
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
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir,
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c6e-success"
                    })
                    .to_string(),
                ),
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

        // ---- 失败链（未识别屏 → zero_write:unrecognized_screen，现场保留）----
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
                Some(
                    &serde_json::json!({
                        "tool": "claude",
                        "projectPath": dir2,
                        "expectedHostId": "test-host-stable",
                        "requestId": "req-c6e-failure"
                    })
                    .to_string(),
                ),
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
            creates2[0].result, "zero_write:unrecognized_screen",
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
            Box::new(|_: &str, sid: &str| {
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
            fresh_session_snapshot: Box::new(move || {
                crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                    sessions: vec![],
                    total_count: 7,
                    waiting_count: 0,
                })
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            create_hub: create_hub_stub(),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(
                |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
            ),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": { "hostId": "test-host-stable", "name": "test-host", "platform": "macos", "version": "0.0.0-test" },
                    "enabledTools": ["claude"]
                })
            }),
            confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            desktop_language: Default::default(),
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
            fresh_session_snapshot: Box::new(move || {
                crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                    sessions: vec![],
                    total_count: 7,
                    waiting_count: 0,
                })
            }),
            store: crate::remote::pairing::DeviceStore::memory(),
            injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            create_hub: create_hub_stub(),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(
                |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
            ),
            confirm_probe: std::sync::Arc::new(|_, _, _| true),
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            host_source: Box::new(|| {
                serde_json::json!({
                    "host": { "hostId": "test-host-stable", "name": "test-host", "platform": "macos", "version": "0.0.0-test" },
                    "enabledTools": ["claude"]
                })
            }),
            confirm_source: Box::new(|_, _, _| Err("测试桩：未注入严格确认源".to_string())),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            pairing_counter: Box::new(Vec::new),

            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            desktop_language: Default::default(),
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
            Box::new(|_sid: &str, _sub: &str, _limit: usize| {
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
                    }],
                    truncated: false,
                    cwd: None,
                })
            }),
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
        st.fresh_session_snapshot = Box::new(move || {
            crate::adapter::scan_bus::FreshSnapshot::from(crate::session::SessionsResponse {
                total_count: sessions.len(),
                waiting_count: 0,
                sessions: sessions.clone(),
            })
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
        let mut state = codex_form_state(
            fake.clone(),
            crate::session::ProcessForm::Cli,
            &[("sess_cli_ap", 74)],
        );
        if cfg!(target_os = "macos") {
            let reads = std::sync::atomic::AtomicUsize::new(0);
            Arc::get_mut(&mut state).unwrap().screen_probe = std::sync::Arc::new(move |_, _| {
                if reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    Some(vec![
                        "Would you like to proceed?".into(),
                        "❯ 1. Yes".into(),
                        "2. No".into(),
                        "Esc to cancel".into(),
                    ])
                } else {
                    Some(vec!["normal screen".into()])
                }
            });
        }
        persist_named_device(&state, "mm", "测试设备");
        let r = router(state)
            .oneshot(req(
                "POST",
                "/m/api/v1/session-approve",
                Some("mam_device=mm"),
                Some(if cfg!(target_os = "macos") {
                    r#"{"sessionId":"sess_cli_ap","optionId":"dialog:1"}"#
                } else {
                    r#"{"sessionId":"sess_cli_ap","optionId":"approve"}"#
                }),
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
            fake.recorded_keys()
                .iter()
                .any(|(_, k)| k == if cfg!(target_os = "macos") { "1" } else { "y" }),
            "codex 审批发出屏上选项或已验证映射键：{:?}",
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
}
