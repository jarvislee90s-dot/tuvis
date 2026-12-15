// 远程接入层（M2）：axum 内嵌服务器 + 访问密码配对（M5）+ 移动看板 API
// 范围与红线见 docs/engineering/plans/2026-09-17-m5-access-pin-and-file-pool.md

pub mod api;
#[cfg(test)]
pub mod attachment_fixtures;
pub mod attachments;
pub mod candidate_read_scope;
pub mod codex_adapt;
// Windows Codex App 纯文本新动作路由策略（M2 dev 原生优先）：纯判定，不读 SQLite、
// 不启动 reader、不找 PID。GET/POST 共用同一判定，避免两处各写一套排序。
pub mod codex_app_text_route;
// Windows Codex App 纯文本路由的**唯一生产编排入口**：把纯策略的
// `Need(FactRequest)` 循环接到真实设置/批准/宿主/R6/IPC 事实上，GET 与 POST
// 共用（见模块文档「票据取舍」与「取证缺口」）。
#[cfg(windows)]
pub mod codex_app_text_orchestrator;
#[cfg(target_os = "macos")]
pub mod codex_ax_send;
// Windows UIA 纯文本候选（默认关闭，TUVIS_CODEX_UIA_SEND=1 且调试构建才参与选路）：
// 与 macOS AX 共用账本语义但独立 route（desktop_uia），不伪装成 DesktopAx
pub mod codex_evidence;
pub mod codex_ipc;
pub mod codex_question_skip;
// ============================================================
// Windows 官方 Codex App 原生队列**整族**的唯一编译谓词。
//
// 为什么整族同门：这一族（`codex_native_queue` / `_identity` / `_delivery` /
// `_reader`）内部互相引用，且读者模块的 DTO、trait 是另外三者的输入类型。
// 只要三者中任一被无条件编入而读者缺席，就会得到「cannot find
// `codex_native_queue_reader`」——普通 Windows debug/release 因此无法构建。
//
// 语义上也必须整族同门：M2 的 `ProvenAbsent`（「本构建没有原生发送器」）
// 要求它是**可证明的编译事实**，而不是运行态探测。普通构建里若还编着原生
// 发送器代码，`ProvenAbsent` 就不成立。因此：
// * 普通 Windows debug、全部 Windows release、非 Windows：**整族不编入**；
// * `cfg(test)`（lib 单测）照旧编入，T1/T2 用例不受影响；
// * 四个显式 feature 各自的含义见 `Cargo.toml` 与
//   `docs/engineering/decisions/2026-12-09-codex-native-task4-5-dev-routing-design.md` §2。
//
// 引用这一族的**任何一个调用点都必须使用同一谓词**；散布的 `#[cfg(windows)]`
// 会在普通构建里留下悬空引用（这是 2026-12-09 实测的 75 个编译错误的根因）。
// ============================================================
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        test
    )
))]
pub mod codex_native_queue;
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        test
    )
))]
pub mod codex_native_queue_identity;
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        test
    )
))]
pub mod codex_native_queue_delivery;
// R6-0：Windows 原生队列隔离读者（宿主 + 协议 v1 + 父端监督器）。
// 生产候选宿主复用 `tuvis.exe` 自执行，测试构建用 `native-queue-reader-tests`。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        test
    )
))]
pub mod codex_native_queue_reader;
// 测试读者特性只允许 Windows debug；release 下即使模块被 cfg 排除也必须拒编。
// 文案用英文（编译期诊断非上屏文案；与仓库既有四处英文 compile_error 同型，且不误触
// `scripts/check-error-codes.mjs` 的裸中文错误串棘轮）。
#[cfg(all(feature = "native-queue-reader-tests", not(debug_assertions)))]
compile_error!("native-queue-reader-tests is only allowed in Windows debug test builds");
// ============================================================
// M2 · Windows Codex App dev 文本路由的**编译期**能力边界门
//
// 设计依据：`docs/engineering/decisions/2026-12-09-codex-native-task4-5-dev-routing-design.md`
// §2「什么是正向未装配」——三道边界（`windows-codex-dev-policy` /
// `windows-codex-dev-scope` / `windows-codex-native-dev`）用 Cargo feature 表达，
// 依赖关系由 `Cargo.toml` 的 `depends_on` 表达（scope ⊃ policy，native-dev ⊃ scope）。
//
// **编译门（Windows debug only）**：三者都只在 Windows debug 允许；release 显式
// `compile_error!` 拒绝——与 `native-queue-reader-tests`（本文件 :42-43）、
// `candidate_guard.rs:26-27` 的既有形态同型。
//
// **文案用英文**：编译期诊断不是上屏文案（用户看不到 rustc 的这条），而
// `scripts/check-error-codes.mjs` 的「裸中文错误串棘轮」只针对**上屏**错误串——
// 英文写法与仓库既有四处英文 compile_error（`codex_control/mod.rs`、
// `dsh_control/mod.rs`、`opencode_native/mod.rs`、`zcode_control/mod.rs`）同型，
// 且不会误触那条棘轮。
//
// **为什么必须编译期**：普通构建未编 feature、`candidate_enabled()==false`、
// reader 找不到/超时/崩溃、资料不可证、CLI 探测失败——**任何一项单独出现都不能**
// 生成 `ProvenAbsent`。「本构建没有原生发送器」必须是可证明的事实，而不是「没跑起来」。
// ============================================================
#[cfg(all(feature = "windows-codex-dev-policy", not(all(windows, debug_assertions))))]
compile_error!("windows-codex-dev-policy is only allowed in Windows debug builds");
#[cfg(all(feature = "windows-codex-dev-scope", not(all(windows, debug_assertions))))]
compile_error!("windows-codex-dev-scope is only allowed in Windows debug builds");
#[cfg(all(feature = "windows-codex-native-dev", not(all(windows, debug_assertions))))]
compile_error!("windows-codex-native-dev is only allowed in Windows debug builds");
#[cfg(all(feature = "windows-codex-native-core", not(all(windows, debug_assertions))))]
compile_error!("windows-codex-native-core is only allowed in Windows debug builds");
#[cfg(all(
    feature = "windows-codex-ordinary-native-dev",
    not(all(windows, debug_assertions))
))]
compile_error!("windows-codex-ordinary-native-dev is only allowed in Windows debug builds");
#[cfg(all(windows, feature = "native-queue-e2e", not(test)))]
pub mod native_queue_e2e_host;

/// **编译期能力边界的三个只读标志**（M2 dev 文本路由）。
///
/// 这三个值是**编译事实**，不是运行态探测：
/// - `DEV_POLICY`：本构建编入了 `windows-codex-dev-policy`（普通 Windows dev 显示
///   偏好并关闭该文本新写路径）；
/// - `DEV_SCOPE`：本构建编入了 `windows-codex-dev-scope`（含正式读者及独立 scope）；
/// - `NATIVE_DEV`：本构建编入了 `windows-codex-native-dev`（含原生发送执行器）。
///
/// **它们单独都不足以生成 `ProvenAbsent`**：`ProvenAbsent` 还要求专用守卫已完成、
/// 正式 reader/A 已建立、启动目标是核准的无原生发送器构建、运行态候选开关已启用、
/// 正式资料可证、同包 CLI 探测成功（见
/// `codex_app_text_route::AbsentProofEvidence::all_satisfied`）。
/// 普通构建未编 feature、`candidate_enabled()==false`、reader 失败、资料不可证、
/// CLI 探测失败——都**不能**单独生成它。
///
/// `cfg!(feature = ...)` 是编译期常量，release 分支已被本文件的 `compile_error!`
/// 拒绝（非 Windows debug 编入这三个 feature 直接编译失败）。
pub const WINDOWS_CODEX_DEV_POLICY_COMPILED: bool = cfg!(feature = "windows-codex-dev-policy");
/// 编译时 `windows-codex-dev-scope` 是否为真（独立 scope + 正式读者的能力边界）。
pub const WINDOWS_CODEX_DEV_SCOPE_COMPILED: bool = cfg!(feature = "windows-codex-dev-scope");
/// 编译时 `windows-codex-native-dev` 是否为真（原生发送执行器已编入）。
pub const WINDOWS_CODEX_NATIVE_DEV_COMPILED: bool = cfg!(feature = "windows-codex-native-dev");
/// 编译时共用原生执行内核是否编入（专用与普通 dev 共用，**不**构成正向装配证明）。
///
/// 2026-12-10 拆分：`windows-codex-native-core` / `windows-codex-ordinary-native-dev`
/// 都让内核进入二进制，但两者都不建立 M1 全局运行态、也不装配专用 `ScopedDev`
/// 路由门。`ProvenAbsent` 的严格条件（scope 真 + native-dev 假 + 启动目标核准 +
/// 正式 reader/A 已建立）保持不变；「scope 真、native-dev 假」但编入 core 的构建
/// 必须按 `Unavailable` 处理，不得判正向未装配。
pub const WINDOWS_CODEX_NATIVE_CORE_COMPILED: bool = cfg!(any(
    feature = "windows-codex-native-core",
    feature = "windows-codex-ordinary-native-dev",
    feature = "windows-codex-native-dev"
));
/// 编译时普通 Windows dev 原生运行策略是否编入。
pub const WINDOWS_CODEX_ORDINARY_NATIVE_DEV_COMPILED: bool =
    cfg!(feature = "windows-codex-ordinary-native-dev");

// T1 RED 测试组（真实 gate/router + 临时 SQLite + 真实 PIN cookie）由
// test-engineer 在本文件后续填充；本步只登记模块。
#[cfg(all(test, windows))]
mod codex_native_queue_admission_tests;
// T2 RED/GREEN 测试组（真实 Axum + 临时磁盘 SQLite + 脚本化 CLI executor）。
#[cfg(all(test, windows))]
mod codex_native_queue_delivery_tests;
// P0-1 真子进程证据（Task 5R）：普通 dev 的逐动作 reader scope。
// 与 37 项历史基线分列（不同过滤名），不改既有断言。
#[cfg(all(test, windows, debug_assertions))]
mod ordinary_dev_native_send_reader_process_tests;
#[cfg(test)]
mod codex_uia_chain_tests;
pub mod codex_uia_send;
// Windows UIA 候选的**服务端作用域**：恰好两条批准原线程 + 旁路线来源。
// 与 `candidate_read_scope`（macOS 候选脚本）并列，不复用其 macOS 绑定。
pub mod codex_uia_scope;
pub mod console_capability;
pub mod console_lifecycle;
pub mod console_mount;
pub mod console_upstream;
pub mod content;
pub mod dsh_subagent_source;
// T5 5.4：同候选回环宿主（仅 Windows + `uia-e2e` 测试特性编译）。它复用真实
// 候选 router/静态资源/编排，只替换桌面依赖束；不是候选 exe，不读真实配对库。
#[cfg(all(windows, feature = "uia-e2e"))]
pub mod e2e_host;
pub mod events;
pub mod files;
pub mod gate;
// 三终端语言自适应（2026-10-22）：桌面语言内存源（C-3）+ 配对设备语言手动记账（C-5）
pub mod language;
pub mod named;
pub mod opencode_native;
pub mod pairing;
pub mod pin;
pub mod power;
// 普通 Windows dev 的原生文本发送运行策略（计划 Task 3–4）：按动作持有 reader
// 绑定与有界 offer，不碰 M1 全局单例、不建专用 profile。门与内核族一致。
#[cfg(all(windows, debug_assertions))]
pub mod ordinary_dev_native_send;
pub mod server;
pub mod tailscale;
pub mod tunnel;
pub mod watcher;
// Windows Codex Native Dev 专用运行策略（M2 Task 5）：profile 解析、三态分流、
// 固定端口 19431 / 固定根 / 专用 Cookie，与专用 router-listener 接线点。
// 纯逻辑可跨平台编译，仅 Windows debug 编入。
#[cfg(all(windows, debug_assertions))]
pub mod windows_codex_dev_runtime;
// ZCode 官方控制手机 API（T7.1 B2a）：连接/会话只读投影，注册在既有配对 gate nest 内
pub mod zcode;

pub const KEY_ENABLED: &str = "remote.enabled";
/// **M5 A5 起废弃**：bind 由 chan_lan 派生（bind_from_channels），生产路径不再读取；
/// 仅一次性迁移（read_channels）读它一次，之后废弃不删（用户回滚旧版本仍可读得其语义）
pub const KEY_BIND: &str = "remote.bind";
pub const KEY_PORT: &str = "remote.port";
pub const KEY_PUBLIC_ACK: &str = "remote.public_ack";
/// 本机展示名（P8b）：设置里可覆盖 sysinfo 探测值；空串视为未设置
pub const KEY_HOST_NAME: &str = "remote.host_name";
/// 默认端口（避开 3080=dsh / 1420=vite / 18789=zcode）
pub const DEFAULT_PORT: u16 = 9420;
/// **M5 A5 起废弃**：通道选择被三通道独立开关取代（KEY_CHAN_LAN/QUICK/NAMED）；
/// 仅一次性迁移（read_channels）读它一次，之后废弃不删（回滚旧版本仍可读）
pub const KEY_CHANNEL: &str = "remote.channel";
/// 三通道独立开关（M5 A5）：值口径 = **"1" 开 / "0" 关**——写入侧（toggle 命令与
/// 迁移）恒写显式两值；读取侧 channel_flag_from 只认 "1"，其余（"0"/缺键/乱串）一律关
pub const KEY_CHAN_LAN: &str = "remote.chan_lan";
pub const KEY_CHAN_QUICK: &str = "remote.chan_quick";
pub const KEY_CHAN_NAMED: &str = "remote.chan_named";
/// Tailscale 通道开关（§C1）：值口径沿用 "1"/"0"
pub const KEY_CHAN_TAILSCALE: &str = "remote.chan_tailscale";
/// 自有域名 Tunnel Token（M4 T1b；明文本地存储与设备表同库）
pub const KEY_TUNNEL_TOKEN: &str = "remote.tunnel_token";
/// 设备上限键（spec T2c：默认 10 台可配——M5 A5 用户裁决 3 → 10）
pub const KEY_MAX_DEVICES: &str = "remote.max_devices";
/// M5 P2-c：自有域名地址记忆——last = 最近一次 stderr 解析成功的完整地址
/// （tunnel.rs 摄取点自动写入）；manual = 用户手填的固定地址（设置页，兜底
/// 「域名解析不到」场景）。两者都进豁免/with 的域名名单与状态展示
pub const KEY_NAMED_ADDR_LAST: &str = "remote.named_addr_last";
/// 访问密码键（M5 A2）：4 位数字（validate_pin 唯一口径；A3 端点 / A4 命令消费）
pub const KEY_ACCESS_PIN: &str = "remote.access_pin";

/// **无头注入总开关键（H3）**：默认开（缺键 = 开；2026-10-24 用户裁决 §7.1），
/// 只有显式 "false" 才保留用户关闭；空串/乱串等非法值仍判关。
/// 值口径（写侧恒 "true"/"false" 显式两值，读侧只认 "true"）不随默认变化。
/// 消费方：session-send / session-send-info 的 H3 门（`headless_enabled_conn`）、
/// `remote_status.headlessEnabled` 下发、设置页「无头注入」开关。
pub const KEY_HEADLESS: &str = "remote.headless_enabled";
/// H3 关闭态文案：移动端输入区置灰的原因——send-info 的 reason 原样透出
pub const HEADLESS_DISABLED_REASON: &str = "无头通道未开启，请在电脑端 Tuvis 设置中开启";
/// **兼容发送开关（#172/T8；实验，S1 起**仅剩旧设置 UI 的记录值，不再参与任何门——
/// 设计 §1.4「移除旧开关的冲突接线」：它的 false 不得被当成新「自动适配」的退出
/// 选择）。键与命令保留至 S5 换装设置界面 / S6 同步旧契约。
pub const KEY_COMPAT_SEND: &str = "remote.compat_send_enabled";
/// **自动适配开关（S1 新设置）**：Codex Desktop 自动适配的总开关，**缺省开**。
/// 值口径三态：缺键 = 未显式写过 → 生效值 true；"true"/"false" = 用户显式选择，
/// 一律尊重；乱串 = 视同未写。**不借旧「兼容发送（实验）」开关的缺值/false 当
/// 缺省来源**（2026-10-23 用户裁决）。消费方：未知 build 的可尝试发送门
/// （`codex_ipc` 三处 send 门）、adapter 的自动探测门/审批档门（经
/// `DesktopIpcAdapter::set_auto_adapt_gate` 注入）、`remote_status.codexAutoAdapt*`
/// 下发、`codex_adapt_status` DTO。
pub const KEY_AUTO_ADAPT: &str = "remote.codex_auto_adapt";
/// T08：**首次提示已展示**（移动端轻提示只出现一次；与桌面设置同源，不随 build
/// 重置）。值口径：`"true"` = 已展示；其余/缺键 = 未展示。
pub const KEY_AUTO_ADAPT_HINT_SEEN: &str = "remote.codex_auto_adapt_hint_seen";
/// **Windows Codex App 原线程发送偏好（M2 dev 原生优先）**：缺省 **开**。
///
/// 值口径三态（与 [`KEY_AUTO_ADAPT`] 同形）：缺键 = 未显式写过 → 生效值 `true`；
/// `"true"` / `"false"` = 用户显式选择，一律尊重；乱串 = 视同未写。写侧恒写
/// `"true"` / `"false"` 显式两值。
///
/// **与 [`KEY_AUTO_ADAPT`] 语义正交**：旧「Desktop IPC 自动适配」只负责**探测**
/// （按当前连接与逐项契约检查 IPC 能力），**不据此推断用户同意文本兼容**。
/// 新库、已有库都不做迁移——已有 `remote.codex_auto_adapt` 记录的用户，升级后
/// 本键仍取缺省（开）。
///
/// 消费方：Windows dev 文本路由的原生优先请求（`codex_app_text_route` 的
/// `SettingsSnapshot.native_thread`）、`remote_status.codexWindowsText` 下发。
pub const KEY_CODEX_WINDOWS_NATIVE_THREAD: &str = "remote.codex_windows_native_thread";
/// **Windows Desktop IPC 文本兼容偏好（M2）**：缺省 **关**。
///
/// 值口径三态：缺键 = 未显式写过 → 生效值 `false`；`"true"` / `"false"` = 用户
/// 显式选择，一律尊重；乱串 = 视同未写。写侧恒写 `"true"` / `"false"` 显式两值。
///
/// **与 [`KEY_AUTO_ADAPT`] 语义正交**，**且不把旧自动适配迁移成兼容开**：本键只
/// 表示「允许在**原生明确关闭或已确认未装配**时尝试同实例 IPC 文本兼容路由」，
/// 不控制探测、已有动作查询或其它 IPC 操作。
///
/// 消费方：`codex_app_text_route` 的 `SettingsSnapshot.ipc_text_compat`、
/// `remote_status.codexWindowsText` 下发。
pub const KEY_CODEX_WINDOWS_IPC_TEXT_COMPAT: &str = "remote.codex_windows_ipc_text_compat";
/// 兼容发送前置未满足时的拒绝文案（前端置灰提示同源一句；后端是最终裁决）
pub const COMPAT_SEND_NEEDS_PROBE_MSG: &str =
    "COMPAT_SEND_NEEDS_PROBE: 需先完成只读探测（该 Codex 桌面版本的读链尚未取证）";
/// **无头 watchdog 超时键（H4）**：毫秒，默认 [`DEFAULT_HEADLESS_TIMEOUT_MS`]（600000）。
/// 值口径与其余数值键同：写侧恒十进制字符串、读侧缺键/乱串回默认、越界 clamp
/// （1_000..=3_600_000，数字单点在 `inject::headless`）。
pub const KEY_HEADLESS_TIMEOUT_MS: &str = "remote.headless_timeout_ms";
/// **无头全局并发上限键（H4）**：默认 [`DEFAULT_HEADLESS_CONCURRENCY`]（2），clamp 1..=8。
/// 超额请求**即时如实回执**（本条未执行、未投递），不静默丢也不阻塞死等。
pub const KEY_HEADLESS_CONCURRENCY: &str = "remote.headless_concurrency";
/// watchdog 默认超时（数字单点在 `inject::headless`，此处只做别名导出防两处漂移）
pub const DEFAULT_HEADLESS_TIMEOUT_MS: u64 = crate::inject::headless::DEFAULT_TIMEOUT_MS;
/// 全局并发上限默认值（同上）
pub const DEFAULT_HEADLESS_CONCURRENCY: usize = crate::inject::headless::DEFAULT_CONCURRENCY;

/// 无头超时解析（纯函数）：缺键/乱串 → 默认 600000；越界 → clamp
pub fn headless_timeout_ms_from(v: Option<&str>) -> u64 {
    match v.map(str::trim).and_then(|s| s.parse::<u64>().ok()) {
        Some(n) => crate::inject::headless::clamp_timeout_ms(n),
        None => DEFAULT_HEADLESS_TIMEOUT_MS,
    }
}

/// 无头并发上限解析（纯函数）：缺键/乱串 → 默认 2；越界 → clamp 1..=8
pub fn headless_concurrency_from(v: Option<&str>) -> usize {
    match v.map(str::trim).and_then(|s| s.parse::<usize>().ok()) {
        Some(n) => crate::inject::headless::clamp_concurrency(n),
        None => DEFAULT_HEADLESS_CONCURRENCY,
    }
}

/// 无头超时读取（store 缝版本；runner 启动与状态下发共用）
pub fn headless_timeout_ms_conn(conn: &rusqlite::Connection) -> u64 {
    headless_timeout_ms_from(
        crate::database::dao::settings::get_setting_conn(conn, KEY_HEADLESS_TIMEOUT_MS).as_deref(),
    )
}

/// 无头并发上限读取（store 缝版本；同上）
pub fn headless_concurrency_conn(conn: &rusqlite::Connection) -> usize {
    headless_concurrency_from(
        crate::database::dao::settings::get_setting_conn(conn, KEY_HEADLESS_CONCURRENCY).as_deref(),
    )
}

/// 无头开关解析（纯函数）：**缺键 = 开**（新默认；未配置不是用户关闭）——
/// 显式 `"true"` 为开，显式 `"false"` 保留用户关闭；空串/乱串等非法值仍判关
/// （不认第二真值，也不猜成用户允许）。写侧仍恒写显式两值，不做全表迁移。
pub fn headless_enabled_from(v: Option<&str>) -> bool {
    matches!(v, None | Some("true"))
}

/// 无头开关读取（**store 缝版本**，两个 H3 门共用）：直用调用方 `DeviceStore.with`
/// 短临界区传入的 conn（不自取任何锁，锁内只做这一条 SQL + 纯解析）。
pub fn headless_enabled_conn(conn: &rusqlite::Connection) -> bool {
    headless_enabled_from(
        crate::database::dao::settings::get_setting_conn(conn, KEY_HEADLESS).as_deref(),
    )
}

/// **无头状态下发装配（可测缝）**：从注入的连接读开关 + H4 两项配置并写入 status
/// 载荷——键名与取值口径的唯一落点（H3：开关状态持久化 settings 表并随
/// `remote_status` 下发，**缺键 = 新默认开**；H4：watchdog 超时与并发上限同住，
/// 三件套控件同一数据源）。
pub fn apply_headless_status(st: &mut serde_json::Value, conn: &rusqlite::Connection) {
    st["headlessEnabled"] = serde_json::json!(headless_enabled_conn(conn));
    // H4：缺键也上线默认值（前端三件套控件不出现 undefined）
    st["headlessTimeoutMs"] = serde_json::json!(headless_timeout_ms_conn(conn));
    st["headlessConcurrency"] = serde_json::json!(headless_concurrency_conn(conn));
}

/// 无头开关内核（**可测核**；conn 与审计出口以参数注入）
fn toggle_headless_core(
    conn: &rusqlite::Connection,
    enabled: bool,
    audit: impl FnOnce(&str, &str),
) {
    crate::database::dao::settings::set_setting_conn(
        conn,
        KEY_HEADLESS,
        if enabled { "true" } else { "false" },
    );
    audit("headless_toggled", &format!("headless={enabled}"));
    events::emit_ui(
        "remote-changed",
        serde_json::json!({ "headlessEnabled": enabled }),
    );
}

/// 无头注入总开关翻转（H3：缺键默认开，显式关闭保留；单一总开关，不做每工具分开关）。
#[tauri::command]
pub fn remote_toggle_headless(enabled: bool) -> Result<(), String> {
    pairing::DeviceStore::global().with(|c| toggle_headless_core(c, enabled, events::audit));
    Ok(())
}

/// 兼容发送开关解析（纯函数）：仅 `"true"` 为开——缺键（未设置 = 默认关）/
/// `"false"` / 乱串一律判关（与 `headless_enabled_from` 同口径，不认第二真值）。
/// S1 起该键不再参与任何门（见 [`KEY_COMPAT_SEND`]），仅供旧设置 UI 显示。
pub fn compat_send_enabled_from(v: Option<&str>) -> bool {
    matches!(v, None | Some("true"))
}

/// **自动适配三态解析（纯函数，S1 单点）**：`None` = 未显式写过（缺键/乱串）→
/// 生效值取缺省**开**；`Some(true/false)` = 用户显式选择，一律尊重。
///
/// M2 起**薄包装** [`parse_explicit_bool`]（设计 §1「宜提取私有
/// `parse_explicit_bool` 并保留旧函数作薄包装」）——两个设置共用同一份词法，
/// 避免「同一台机器上两个开关对同一个值给出不同结论」。
pub fn auto_adapt_setting_from(v: Option<&str>) -> Option<bool> {
    parse_explicit_bool(v)
}

/// 自动适配**生效值**读取（store 缝版本）：缺键 = 缺省开。发送门与状态装配共用
/// 这一个读取点（与 adapter 注入门同源同语义）。
pub fn auto_adapt_enabled_conn(conn: &rusqlite::Connection) -> bool {
    auto_adapt_setting_from(
        crate::database::dao::settings::get_setting_conn(conn, KEY_AUTO_ADAPT).as_deref(),
    )
    .unwrap_or(true)
}

/// **自动适配状态下发装配（可测缝）**：设置真值 + 是否显式写过两件事实进 status
/// （设置页初值；完整适配状态 DTO 走 `codex_adapt_status` 命令）。
pub fn apply_codex_auto_adapt_status(st: &mut serde_json::Value, conn: &rusqlite::Connection) {
    let explicit = auto_adapt_setting_from(
        crate::database::dao::settings::get_setting_conn(conn, KEY_AUTO_ADAPT).as_deref(),
    );
    st["codexAutoAdaptEnabled"] = serde_json::json!(explicit.unwrap_or(true));
    st["codexAutoAdaptExplicit"] = serde_json::json!(explicit);
}

/// 自动适配开关翻转内核（**可测核**；conn、审计出口与开启通知以参数注入）：
/// 恒写显式两值（"true"/"false"）——写过后即成为「显式选择」，永远被尊重。
/// **终审 F9**：`enabled=true` 时写完设置即调用 `on_enabled`（生产 = 通知适配器
/// 对已存活连接补触发 schema 按需取证——只写设置不触发的话，关闭态建立的活连接
/// 不会重走连接期探针，必须断开/重启才恢复）；`enabled=false` 不调用。
fn toggle_codex_auto_adapt_core(
    conn: &rusqlite::Connection,
    enabled: bool,
    audit: impl FnOnce(&str, &str),
    notify: impl FnOnce(bool),
) {
    crate::database::dao::settings::set_setting_conn(
        conn,
        KEY_AUTO_ADAPT,
        if enabled { "true" } else { "false" },
    );
    audit("codex_auto_adapt_toggled", &format!("autoAdapt={enabled}"));
    events::emit_ui(
        "remote-changed",
        serde_json::json!({ "codexAutoAdaptEnabled": enabled }),
    );
    // 终审 R4/R6：开/关都通知适配器（重开 = 补触发取证；关闭 = 重发布投影翻转
    // availability）。适配器侧决定各方向的实际动作。
    notify(enabled);
}

/// T08：**共用设置服务**——桌面命令与移动端点都走这里（同一 DB 写入、同一 UI 事件、
/// 同一适配器通知），不出现"只改库不通知"的第二条路径。
pub fn apply_codex_auto_adapt_toggle(conn: &rusqlite::Connection, enabled: bool) -> bool {
    let in_async = tokio::runtime::Handle::try_current().is_ok();
    toggle_codex_auto_adapt_core(conn, enabled, events::audit, |on| {
        if in_async {
            STATE
                .codex_control
                .adapter
                .notify_auto_adapt_changed_async(on);
        } else {
            STATE.codex_control.adapter.notify_auto_adapt_changed(on);
        }
    });
    enabled
}

/// T08：读首次提示事实（缺键/乱串 → 未展示）。
pub fn codex_auto_adapt_hint_seen_conn(conn: &rusqlite::Connection) -> bool {
    crate::database::dao::settings::get_setting_conn(conn, KEY_AUTO_ADAPT_HINT_SEEN)
        .as_deref()
        .map(str::trim)
        == Some("true")
}

/// T08：写首次提示事实（幂等）。
pub fn dismiss_codex_auto_adapt_hint_conn(conn: &rusqlite::Connection) {
    // `set_setting_conn` 恒成功（内部 upsert），返回 ()；失败面由调用方的事务保证。
    crate::database::dao::settings::set_setting_conn(conn, KEY_AUTO_ADAPT_HINT_SEEN, "true");
}

/// 自动适配开关翻转（S1：缺省开；显式选择被尊重；关闭 = 阻止新的未知 build 自动
/// 探测/普通发送/兼容审批决策，已验证 build 与只读收尾核对不受影响，设计 §3.3）。
#[tauri::command]
pub fn remote_toggle_codex_auto_adapt(enabled: bool) -> Result<(), String> {
    pairing::DeviceStore::global().with(|c| {
        toggle_codex_auto_adapt_core(c, enabled, events::audit, |en| {
            // 终审 R4/R6：开启 → 活连接补触发 schema 取证；关闭 → 重发布投影翻转。
            // disabled hub 的 adapter 是 closed 档（无 probe 目标）——通知是安全 no-op。
            STATE.codex_control.adapter.notify_auto_adapt_changed(en);
        })
    });
    Ok(())
}

/// **适配状态 DTO**（S1 登记边界的调用入口）：桌面设置页/详情页读取「可尝试 ×
/// 已取证 × schema 决策词 × 最近失败观测 × 探测事实」的单一来源；S5 直接消费本
/// 命令，不另造第二套 DTO。失败语义：hub 不可用（测试态/装配失败）→ Err 字符串。
#[tauri::command]
pub async fn codex_adapt_status() -> Result<serde_json::Value, String> {
    let hub = STATE.codex_control.clone();
    let explicit = pairing::DeviceStore::global().with(|c| {
        auto_adapt_setting_from(
            crate::database::dao::settings::get_setting_conn(c, KEY_AUTO_ADAPT).as_deref(),
        )
    });
    let status = hub.adapter.adapt_status_cached(explicit).await;
    let mut value = serde_json::to_value(status).map_err(|e| format!("codex_adapt_status: {e}"))?;
    value["desktopObservation"] = serde_json::json!(hub.adapter.desktop_observation(None).await);
    Ok(value)
}

// ============================================================
// M2 dev 文本路由：Windows Codex App 的两个**正交**偏好设置
//
// 设计依据：`docs/engineering/decisions/2026-12-09-codex-native-task4-5-dev-routing-design.md`
// §1「设置契约与所有权」；计划 `docs/engineering/plans/2026-12-09-codex-windows-native-dev-a-to-a.md`
// §2 路由契约。
//
// **与旧「Desktop IPC 自动适配」（`KEY_AUTO_ADAPT`）语义正交**：旧开关只管**探测**
// （按当前连接与逐项契约检查 IPC 能力），**不据此推断用户同意文本兼容**。这里既
// 不读旧键推断新键，也不把旧键迁移成新键的显式值——已有 `remote.codex_auto_adapt`
// 记录的用户升级后两个新键仍取缺省（native 开 / compat 关）。
//
// **三态**：缺键 = 未显式写过 → 生效值取各键缺省；`"true"` / `"false"` = 用户
// 显式选择，一律尊重；乱串 = 视同未写。词法与 `auto_adapt_setting_from` 完全一致
// （先 `trim`，仅小写真值），避免两处分叉。
// ============================================================

/// **三态布尔解析（纯函数，单点）**：先 `trim`，仅小写 `"true"` / `"false"` 为显式
/// 值；缺键、空串、`TRUE`、其它乱串一律 `None`（视同未写）。
///
/// 与 [`auto_adapt_setting_from`] 词法逐字一致——两个设置共用这一份词法，避免
/// 「同一台机器上两个开关对同一个值给出不同结论」。
pub fn parse_explicit_bool(raw: Option<&str>) -> Option<bool> {
    match raw.map(str::trim) {
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => None,
    }
}

/// Windows 文本路由的两个偏好键（**封闭枚举**，不接受任意 KV 键）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsCodexTextPreference {
    /// 优先发到 Windows Codex App 原线程（缺省开）。
    NativeThread,
    /// 允许 Windows Desktop IPC 文本兼容（缺省关）。
    IpcTextCompat,
}

impl WindowsCodexTextPreference {
    /// 稳定的 wire 名（前端与移动端投影共用同一拼写）。
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::NativeThread => "native_thread",
            Self::IpcTextCompat => "ipc_text_compat",
        }
    }

    /// 从 wire 名解析（未知值 → `None`，调用方必须拒绝，不猜）。
    pub fn from_wire_name(name: &str) -> Option<Self> {
        match name {
            "native_thread" => Some(Self::NativeThread),
            "ipc_text_compat" => Some(Self::IpcTextCompat),
            _ => None,
        }
    }

    /// 该键的 settings 键名。
    pub fn settings_key(self) -> &'static str {
        match self {
            Self::NativeThread => KEY_CODEX_WINDOWS_NATIVE_THREAD,
            Self::IpcTextCompat => KEY_CODEX_WINDOWS_IPC_TEXT_COMPAT,
        }
    }

    /// 该键的缺省生效值（缺键 / 乱串时使用）。
    pub fn default_effective(self) -> bool {
        match self {
            Self::NativeThread => true,
            Self::IpcTextCompat => false,
        }
    }
}

/// **设置快照读取失败**（可证缺失 ≠ 缺键）。
///
/// SQL / 连接失败必须**不可证**（`codex_windows_text_settings_unavailable`），
/// 不得冒充「缺键 → 缺省值」——洗成缺省会让一次存储故障看起来像用户的显式选择。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowsCodexTextSettingsUnavailable;

/// 两个偏好的**生效值 + 显式标记**快照（与 `codex_app_text_route::Preference` 同形）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowsCodexTextPreferences {
    pub native_thread: codex_app_text_route::Preference,
    pub ipc_text_compat: codex_app_text_route::Preference,
}

/// 读取两个偏好（**checked read**，同一 Store 连接的短读临界区）。
///
/// 用 `try_get_setting_conn` 而不是 best-effort 的 `get_setting_conn`：SQL/连接失败
/// 是**不可证**，必须与「缺键」区分开（见 [`WindowsCodexTextSettingsUnavailable`]）。
///
/// 返回 `Err` 即不可证——调用方不得用缺省值冒充。
pub fn read_windows_codex_text_settings_conn(
    conn: &rusqlite::Connection,
) -> Result<WindowsCodexTextPreferences, WindowsCodexTextSettingsUnavailable> {
    let native_raw = crate::database::dao::settings::try_get_setting_conn(
        conn,
        KEY_CODEX_WINDOWS_NATIVE_THREAD,
    )
    .map_err(|_| WindowsCodexTextSettingsUnavailable)?;
    let compat_raw = crate::database::dao::settings::try_get_setting_conn(
        conn,
        KEY_CODEX_WINDOWS_IPC_TEXT_COMPAT,
    )
    .map_err(|_| WindowsCodexTextSettingsUnavailable)?;
    Ok(WindowsCodexTextPreferences {
        native_thread: codex_app_text_route::Preference {
            effective: parse_explicit_bool(native_raw.as_deref())
                .unwrap_or(WindowsCodexTextPreference::NativeThread.default_effective()),
            explicit: parse_explicit_bool(native_raw.as_deref()),
        },
        ipc_text_compat: codex_app_text_route::Preference {
            effective: parse_explicit_bool(compat_raw.as_deref())
                .unwrap_or(WindowsCodexTextPreference::IpcTextCompat.default_effective()),
            explicit: parse_explicit_bool(compat_raw.as_deref()),
        },
    })
}

/// 把两个偏好读成**纯策略层**的设置快照（epoch 由调用方给）。
///
/// 不可证时返回 `Err`——策略层据此给 `codex_windows_text_settings_unavailable`，
/// 绝不洗成缺省。
pub fn windows_codex_text_snapshot_conn(
    conn: &rusqlite::Connection,
    epoch: u64,
) -> Result<codex_app_text_route::SettingsSnapshot, WindowsCodexTextSettingsUnavailable> {
    let prefs = read_windows_codex_text_settings_conn(conn)?;
    Ok(codex_app_text_route::SettingsSnapshot::from_explicit(
        epoch,
        prefs.native_thread.explicit,
        prefs.ipc_text_compat.explicit,
    ))
}

/// **Windows 文本偏好的状态下发装配（可测缝）**。
///
/// `remote_status.codexWindowsText` 的唯一装配点：两偏好的 `{effective, explicit}`
/// 两件事实。**不装配任何路由判定**——路由是 GET/POST 时按需证据算出来的，
/// 这里只投影「用户偏好 + 是否显式写过」。
///
/// 读取不可证（SQL 失败）时：`preferences` 缺席并给出 `settingsUnavailable` 标记，
/// **不**伪造缺省值——前端据此呈现「无法读取发送设置」。
pub fn apply_windows_codex_text_status(
    st: &mut serde_json::Value,
    conn: &rusqlite::Connection,
) {
    match read_windows_codex_text_settings_conn(conn) {
        Ok(prefs) => {
            st["codexWindowsText"] = serde_json::json!({
                "preferences": {
                    "nativeThread": {
                        "effective": prefs.native_thread.effective,
                        "explicit": prefs.native_thread.explicit,
                    },
                    "ipcTextCompat": {
                        "effective": prefs.ipc_text_compat.effective,
                        "explicit": prefs.ipc_text_compat.explicit,
                    },
                },
            });
        }
        Err(_) => {
            // 不可证：不给缺省偏好（前端据「无 preferences」如实呈现读取失败）。
            st["codexWindowsText"] = serde_json::json!({
                "settingsUnavailable": true,
            });
        }
    }
}

/// 偏好写入内核（**可测核**；conn 与审计出口以参数注入）。
///
/// 恒写显式两值（`"true"` / `"false"`）——写过后即成为「显式选择」，永远被尊重。
/// 相同显式值是 no-op（不重写、不重发通知）。写失败**必须回传**（`Err`）——
/// 「报成功 = 真的落库」。
///
/// 不触发探测、不改设备批准、不登记/改道任何已登记动作：偏好只影响**冻结前**的新动作。
#[cfg(test)]
pub(crate) fn set_windows_codex_text_preference_core_for_test(
    conn: &rusqlite::Connection,
    pref: WindowsCodexTextPreference,
    enabled: bool,
) -> Result<bool, String> {
    set_windows_codex_text_preference_core(conn, pref, enabled, |_, _| {})
}

fn set_windows_codex_text_preference_core(
    conn: &rusqlite::Connection,
    pref: WindowsCodexTextPreference,
    enabled: bool,
    audit: impl FnOnce(&str, &str),
) -> Result<bool, String> {
    let raw = if enabled { "true" } else { "false" };
    // 同值 no-op：不重写、不通知（避免无谓的 epoch 抖动）。
    let current = crate::database::dao::settings::try_get_setting_conn(conn, pref.settings_key())
        .map_err(|e| format!("CODEX_WINDOWS_TEXT_PREF_READ_FAILED: 读取发送偏好失败: {e}"))?;
    if current.as_deref().map(str::trim) == Some(raw) {
        return Ok(false);
    }
    crate::database::dao::settings::try_set_setting_conn(conn, pref.settings_key(), raw)
        .map_err(|e| format!("CODEX_WINDOWS_TEXT_PREF_WRITE_FAILED: 写入发送偏好失败: {e}"))?;
    audit(
        "codex_windows_text_preference_set",
        &format!("{}={}", pref.wire_name(), enabled),
    );
    events::emit_ui(
        "remote-changed",
        serde_json::json!({
            "codexWindowsTextPreference": pref.wire_name(),
            "codexWindowsTextPreferenceValue": enabled,
        }),
    );
    Ok(true)
}

/// **Windows 文本偏好写入（桌面设置页的唯一写入口）**。
///
/// `kind` 封闭于 `native_thread` / `ipc_text_compat`——**不接受任意 KV 键**，
/// 未知 kind 一律拒绝（不猜、不落库）。
///
/// 写侧恒 `"true"` / `"false"` 显式两值；相同值是 no-op。写失败返回 `Err`，
/// 前端如实提示「未能保存设置」——不假装成功。
#[tauri::command]
pub fn remote_set_windows_codex_text_preference(
    kind: String,
    enabled: bool,
) -> Result<(), String> {
    let pref = WindowsCodexTextPreference::from_wire_name(&kind)
        .ok_or_else(|| format!("CODEX_WINDOWS_TEXT_PREF_UNKNOWN_KIND: 未知的 Windows 文本偏好: {kind}"))?;
    let changed = pairing::DeviceStore::global().with(|c| {
        set_windows_codex_text_preference_core(c, pref, enabled, events::audit)
    })?;
    // P0-3：真实设置成功变化时推进设置 epoch，并撤销**未登记** offer。
    //
    // 只在本进程已装配普通运行许可时推进（专用/M1/发行构建不消费该 epoch）。
    // 已登记动作**不受**偏好变化影响（其核对只走持久证据原路），因此这里只清
    // 内存簿，不改动作行、不改设备批准、不触发探测或投递。
    #[cfg(all(
        windows,
        debug_assertions,
        feature = "windows-codex-ordinary-native-dev"
    ))]
    if changed {
        if let Some(runtime) = crate::remote::ordinary_dev_native_send::runtime() {
            runtime.advance_settings_epoch();
        }
    }
    #[cfg(not(all(
        windows,
        debug_assertions,
        feature = "windows-codex-ordinary-native-dev"
    )))]
    let _ = changed;
    Ok(())
}

/// 兼容发送开关读取（**store 缝版本**）：直用调用方传入的 conn（锁内只做这一条
/// SQL + 纯解析；不自取任何锁）
pub fn compat_send_enabled_conn(conn: &rusqlite::Connection) -> bool {
    compat_send_enabled_from(
        crate::database::dao::settings::get_setting_conn(conn, KEY_COMPAT_SEND).as_deref(),
    )
}

/// 兼容**尝试**放行判据（纯函数，#172/T8；S1 语义原样，S2 正名形参）：**自动适配
/// 开** ∧ **本 build 档位不带写能力（快照）**。已取证档位恒 false（自动适配不放开
/// 也不收紧已判明的证据边界——S0 §3.1 二分）。S2 起该判据只服务「未知 build 的
/// 尝试门与发送记账」，与 headless 无关（Desktop 兜底臂已删）。
pub fn compat_send_allowed(auto_adapt: bool, profile_send_capable: bool) -> bool {
    auto_adapt && !profile_send_capable
}

/// **兼容发送状态下发装配（可测缝）**：从注入的连接读开关 + 写入「读链是否已取证」
/// 的前置判据——设置页「兼容发送（实验）」开关的唯一数据源（缺键 = 新默认开）。
///
/// `compatSendEligible` = 该 build 的读链已取证（shipped 证据或只读探测通过）：
/// false 时前端提示「需先完成只读探测」并禁止从关切到开（偏好本身可随时关闭）。
/// **为什么带这个字段**：remote_status 原本没有任何 Codex 能力字段，前端没有判据
/// 就无法表达资格；这里补一个**只读事实**（不改任何协议语义：send-info 的
/// reasonCode 契约原样不动）。
pub fn apply_compat_send_status(
    st: &mut serde_json::Value,
    conn: &rusqlite::Connection,
    eligible: bool,
) {
    st["compatSendEnabled"] = serde_json::json!(compat_send_enabled_conn(conn));
    st["compatSendEligible"] = serde_json::json!(eligible);
}

/// 兼容发送开关内核（**可测核**；conn 与审计出口以参数注入）
fn toggle_compat_send_core(
    conn: &rusqlite::Connection,
    enabled: bool,
    audit: impl FnOnce(&str, &str),
) {
    crate::database::dao::settings::set_setting_conn(
        conn,
        KEY_COMPAT_SEND,
        if enabled { "true" } else { "false" },
    );
    audit("compat_send_toggled", &format!("compatSend={enabled}"));
    events::emit_ui(
        "remote-changed",
        serde_json::json!({ "compatSendEnabled": enabled }),
    );
}

/// 兼容发送（实验）开关翻转（#172/T8；A1 起缺键默认开，显式关闭保留）。
///
/// **前置门**：用户显式开启（例如关掉后重新打开）时要求「该 build 的读链已取证」
/// （shipped 证据或只读探测通过）——未取证时**拒绝并给出引导文案**（前端同口径
/// 置灰；后端是最终裁决，防绕过 UI 打开）。关闭**永远允许**（用户随时能收回风险）。
/// 缺键默认开不写审计、不伪造用户操作——启动不迁移、不补 toggle 事件。
#[tauri::command]
pub fn remote_toggle_compat_send(enabled: bool) -> Result<(), String> {
    let store = pairing::DeviceStore::global();
    if enabled && !codex_ipc::read_chain_verified(&store) {
        return Err(COMPAT_SEND_NEEDS_PROBE_MSG.to_string());
    }
    store.with(|c| toggle_compat_send_core(c, enabled, events::audit));
    Ok(())
}

/// 无头配置写入内核（**可测核**）：两键 clamp 后落 KV → 审计留痕 → 广播状态变更。
/// 越界值**收进区间再落库**（runner 侧永不拿到 0/超界）。
fn set_headless_limits_core(
    conn: &rusqlite::Connection,
    timeout_ms: u64,
    concurrency: usize,
    audit: impl FnOnce(&str, &str),
) {
    let timeout_ms = crate::inject::headless::clamp_timeout_ms(timeout_ms);
    let concurrency = crate::inject::headless::clamp_concurrency(concurrency);
    crate::database::dao::settings::set_setting_conn(
        conn,
        KEY_HEADLESS_TIMEOUT_MS,
        &timeout_ms.to_string(),
    );
    crate::database::dao::settings::set_setting_conn(
        conn,
        KEY_HEADLESS_CONCURRENCY,
        &concurrency.to_string(),
    );
    // **改设置即生效**：并发上限立刻落到全局名额（超时是回合属性，下一回合读设置）
    crate::inject::headless::apply_limits_to(conn, &crate::inject::headless::runner::global_sem());
    audit(
        "headless_limits_set",
        &format!("timeoutMs={timeout_ms} concurrency={concurrency}"),
    );
    events::emit_ui(
        "remote-changed",
        serde_json::json!({
            "headlessTimeoutMs": timeout_ms,
            "headlessConcurrency": concurrency,
        }),
    );
}

/// 无头配置写入（H4：设置页「无头」子区的超时 + 并发上限两件）。越界值不报错、
/// 按区间 clamp 落库（前端输入框的 min/max 只是提示，后端是唯一口径）。
#[tauri::command]
pub fn remote_set_headless_limits(timeout_ms: u64, concurrency: usize) -> Result<(), String> {
    pairing::DeviceStore::global()
        .with(|c| set_headless_limits_core(c, timeout_ms, concurrency, events::audit));
    Ok(())
}

/// **H4 配置启动装配**（`lib.rs` setup 调用一次）：把设置里的超时/并发落到运行期——
/// 并发上限写进全局名额（`headless::runner::global_sem`），runner 每回合读超时。
pub fn init_headless_limits() {
    pairing::DeviceStore::global().with(|c| {
        let limits = crate::inject::headless::apply_limits_to(
            c,
            &crate::inject::headless::runner::global_sem(),
        );
        log::info!(
            "无头配置装配：watchdog={}ms 并发上限={}",
            limits.timeout_ms,
            limits.concurrency
        );
    });
}

/// 上限解析（纯函数）：None/乱串 → 10（M5 A5 用户裁决：默认 3 → 10；已存值不迁移）；
/// clamp 1..=10 不变
pub fn max_devices_from(v: Option<String>) -> usize {
    v.and_then(|s| s.trim().parse::<usize>().ok())
        .map(|n| n.clamp(1, 10))
        .unwrap_or(10)
}

/// 生产上限源（STATE 构造注入；唯一 KV 读取点）
fn max_devices_from_kv() -> usize {
    max_devices_from(crate::database::dao::settings::get_setting(KEY_MAX_DEVICES))
}

// ============================================================
// spawn 防闪窗（2026-10-08 实测修复）：Windows 下 GUI 进程 spawn 控制台程序
// 会新建一个控制台窗口再销毁（黑框一闪），必须 CREATE_NO_WINDOW 抑制——
// 同 monitor/git.rs 先例。tailscale 通道开着时轮询每 5–60s 一次 CLI 探测
// （status.rs run_cli），漏加就是用户看到的「连环黑色终端弹窗」。
// remote 模块所有 spawn 点统一走这里，调用点不用 #[cfg] 门控（非 Windows no-op）。
// ============================================================

// 非 Windows 构建：NoWindow impl 整体编译裁掉（下方两个 impl 均 #[cfg(windows)]），
// 本常量随 impl 同门裁剪——否则 Linux clippy -D warnings 报「常量未使用」（PR CI 暴露）
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub(crate) trait NoWindow {
    fn no_window(&mut self) -> &mut Self;
}

#[cfg(windows)]
impl NoWindow for std::process::Command {
    fn no_window(&mut self) -> &mut Self {
        use std::os::windows::process::CommandExt as _;
        self.creation_flags(CREATE_NO_WINDOW);
        self
    }
}

#[cfg(windows)]
impl NoWindow for tokio::process::Command {
    fn no_window(&mut self) -> &mut Self {
        self.creation_flags(CREATE_NO_WINDOW);
        self
    }
}

#[cfg(not(windows))]
impl NoWindow for std::process::Command {
    fn no_window(&mut self) -> &mut Self {
        self
    }
}

#[cfg(not(windows))]
impl NoWindow for tokio::process::Command {
    fn no_window(&mut self) -> &mut Self {
        self
    }
}

// ============================================================
// 通道独立开关（M5 A5；§C1 追加 tailscale）：KV + 惰性迁移 + bind 派生
// ============================================================

/// 通道开关集合：lan = 局域网监听（0.0.0.0，天然包含回环）；quick/named =
/// cloudflared 隧道；tailscale = Funnel 固定网址（§C1）。
/// **「本机」不是通道**（零豁免 §C4）：本机访问走局域网卡地址，故这里没有 `local` 开关，
/// `ChannelKind` 也没有 `Local` 变体——别再把它加回来。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChannelFlags {
    pub lan: bool,
    pub quick: bool,
    pub named: bool,
    pub tailscale: bool,
}

/// 通道种类（remote_toggle_channel 的参数值域）；「本机」不是通道，故无对应变体
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChannelKind {
    Lan,
    Quick,
    Named,
    Tailscale,
}

impl ChannelKind {
    /// 解析（纯函数）：仅认四字面量，其余 Err（错误文案回显原值）
    fn parse(v: &str) -> Result<Self, String> {
        match v {
            "lan" => Ok(Self::Lan),
            "quick" => Ok(Self::Quick),
            "named" => Ok(Self::Named),
            "tailscale" => Ok(Self::Tailscale),
            other => Err(format!(
                "REMOTE_BAD_CHANNEL: 通道值非法: {other}（仅 lan/quick/named/tailscale）"
            )),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Lan => "lan",
            Self::Quick => "quick",
            Self::Named => "named",
            Self::Tailscale => "tailscale",
        }
    }

    fn flag(self, f: ChannelFlags) -> bool {
        match self {
            Self::Lan => f.lan,
            Self::Quick => f.quick,
            Self::Named => f.named,
            Self::Tailscale => f.tailscale,
        }
    }
}

/// 开关解析（纯函数）：仅 "1" 为开——写入侧恒写显式两值，读侧把 "0"/缺键/乱串
/// 一律判关（防御性：不认第二真值）
fn channel_flag_from(v: Option<String>) -> bool {
    v.as_deref() == Some("1")
}

/// 迁移映射纯函数（M5 A5 一次性、幂等）：旧键值组合 → 三开关。
/// 映射口径（用户裁决）：`remote.bind` 仅 "0.0.0.0" → lan 开（127.0.0.1/缺失/乱串
/// → 关）；`remote.channel` quick/named → 对应开关开，off/缺失/乱串（parse_channel
/// 返回 None）→ 双关。旧 channel 是单值三选一，双开组合不可能由迁移产生。
/// tailscale 无旧键（§C1 后加）→ 恒 false——迁移只翻译既有语义，不新开通道
fn migrate_channels_from_legacy(bind: Option<&str>, channel: Option<&str>) -> ChannelFlags {
    ChannelFlags {
        lan: bind == Some("0.0.0.0"),
        quick: tunnel::parse_channel(channel) == Some(tunnel::KEY_CHANNEL_VALUE_QUICK),
        named: tunnel::parse_channel(channel) == Some(tunnel::KEY_CHANNEL_VALUE_NAMED),
        tailscale: false,
    }
}

/// 三通道开关读取唯一入口（含一次性惰性迁移，幂等）。
/// **迁移落库点选型：惰性迁移（本函数）而非 database/migration.rs**——schema 迁移层
/// 不应反向依赖 remote 的 KV 语义；惰性迁移把「判定 + 映射 + 落库」收口在唯一读取点，
/// 首次 status / toggle / 启动恢复触达即完成，且天然幂等。
/// 已迁移判定 = 各新键至少其一存在（迁移恒全键写含 "0"，不留半迁移态）；
/// 旧键（KEY_BIND / KEY_CHANNEL）在全代码库仅剩本函数这一处读取，读后**废弃不删**
/// （用户回滚旧版本仍可读得其语义）
fn read_channels() -> ChannelFlags {
    use crate::database::dao::settings;
    let lan = settings::get_setting(KEY_CHAN_LAN);
    let quick = settings::get_setting(KEY_CHAN_QUICK);
    let named = settings::get_setting(KEY_CHAN_NAMED);
    let tailscale = settings::get_setting(KEY_CHAN_TAILSCALE);
    if lan.is_some() || quick.is_some() || named.is_some() || tailscale.is_some() {
        return ChannelFlags {
            lan: channel_flag_from(lan),
            quick: channel_flag_from(quick),
            named: channel_flag_from(named),
            tailscale: channel_flag_from(tailscale),
        };
    }
    let flags = migrate_channels_from_legacy(
        settings::get_setting(KEY_BIND).as_deref(),
        settings::get_setting(KEY_CHANNEL).as_deref(),
    );
    for (key, on) in [
        (KEY_CHAN_LAN, flags.lan),
        (KEY_CHAN_QUICK, flags.quick),
        (KEY_CHAN_NAMED, flags.named),
        (KEY_CHAN_TAILSCALE, flags.tailscale),
    ] {
        settings::set_setting(key, if on { "1" } else { "0" });
    }
    flags
}

/// 通道 KV 写入（生产注入；值口径恒 "1"/"0" 显式两值）
fn write_chan_flag(kind: ChannelKind, on: bool) {
    let key = match kind {
        ChannelKind::Lan => KEY_CHAN_LAN,
        ChannelKind::Quick => KEY_CHAN_QUICK,
        ChannelKind::Named => KEY_CHAN_NAMED,
        ChannelKind::Tailscale => KEY_CHAN_TAILSCALE,
    };
    crate::database::dao::settings::set_setting(key, if on { "1" } else { "0" });
}

/// Tailscale 通道开关位落关（**通道 KV 单写入者纪律不变**：写口仍只有 [`write_chan_flag`]
/// 一处，本函数只是给 tailscale 子模块开的**窄出口**）。
///
/// **为什么需要它（C-1，Critical）**：撤销 tailscale 有两条入口——① 开关命令
/// `remote_toggle_channel`（写 KV 是它的既有职责）；② 向导步 `disable` / `disable_force`
/// （前端撤销确认框路径走这条，**不经**①）。只撤配置不落位的后果见
/// `tailscale::wizard::disable_step_with` 的文档（开关保持 ON / 成因谎报 / **重启恢复
/// 自动重新 `funnel --bg` 把用户刚撤销的公网暴露打开**）。
/// tailscale 子模块够不着私有的 `ChannelKind`，故收口在这一个窄函数里。
pub(crate) fn clear_tailscale_chan_flag() {
    write_chan_flag(ChannelKind::Tailscale, false);
}

/// bind 派生（纯函数，M5 A5）：chan_lan 开 → "0.0.0.0"（对外监听，P7 门随
/// remote_toggle_channel("lan", true) 生效）；关 → "127.0.0.1"。
/// KEY_BIND 旧键废弃后 bind 的唯一来源——0.0.0.0 由局域网开关驱动，不再独立成键
fn bind_from_channels(lan_on: bool) -> &'static str {
    if lan_on {
        "0.0.0.0"
    } else {
        "127.0.0.1"
    }
}

/// 在线口径（spec T2d 自审修正）：活跃 SSE 连接 ∨ 30s 内过闸
pub fn is_online(registry_hit: bool, last_seen_at: i64, now: i64) -> bool {
    registry_hit || now - last_seen_at < 30_000
}

/// 最近一次**已认证** API 请求时刻：进程内持续时间使用 Instant，系统墙钟调整不改变在线 TTL。
static LAST_API_AT: Lazy<Mutex<Option<std::time::Instant>>> = Lazy::new(|| Mutex::new(None));
const API_ONLINE_TTL: std::time::Duration = std::time::Duration::from_secs(60);

/// API 在线边沿内核。锁内判断并续期，锁外只在离线→在线时执行一次唤醒。
fn note_api_request_at(
    last_api_at: &Mutex<Option<std::time::Instant>>,
    sse: bool,
    now: std::time::Instant,
    on_rising_edge: impl FnOnce(),
) -> bool {
    let became_online = {
        let mut last = last_api_at.lock().unwrap_or_else(|e| e.into_inner());
        let now = match *last {
            Some(previous) if previous > now => previous,
            _ => now,
        };
        let was_online = online_from(sse, *last, now);
        *last = Some(now);
        !was_online
    };
    if became_online {
        on_rising_edge();
    }
    became_online
}

/// API 请求心跳（**唯一调用点**：`remote/gate.rs` 过闸成功、转发之前——只记已认证
/// 请求；未认证的端口扫描 / 未知路径不得把扫描节奏升档）。离线→在线时立即请求一次 Action；
/// 后续在线窗口内的请求只续期，不重复补扫。
pub fn note_api_request() {
    note_api_request_at(
        &LAST_API_AT,
        crate::remote::server::any_connection(),
        std::time::Instant::now(),
        || {
            crate::adapter::scan_bus::request_scan(crate::adapter::scan_bus::ScanReason::Action);
        },
    );
}

/// 在线窗口判定（纯函数）：任一 SSE 连接在场，或最近 60s 有已认证 API 请求。
fn online_from(
    sse: bool,
    last_api_at: Option<std::time::Instant>,
    now: std::time::Instant,
) -> bool {
    sse || last_api_at.is_some_and(|last| now.saturating_duration_since(last) < API_ONLINE_TTL)
}

/// 扫描节奏用「远控在线」口径：任一 SSE 连接在场，或最近 60s 有 API 请求。
/// 消费方是扫描总线线程（remote_online）——**刻意不碰 `STATE`**：该单例的惰性初始化会
/// 装配 DeviceStore / CodexControlHub / CreateTaskHub（Windows 上含 sysinfo 枚举 +
/// AppxManifest 读盘），既不该发生在扫描线程上，且初始化一旦 panic 会永久污染 Lazy
/// （此后本函数每次调用都 panic）。SSE 在场判据改读 `server.rs` 的独立原子计数
/// （[`crate::remote::server::any_connection`]），与注册表增删严格配对
pub fn is_online_now() -> bool {
    online_from(
        crate::remote::server::any_connection(),
        *LAST_API_AT.lock().unwrap_or_else(|e| e.into_inner()),
        std::time::Instant::now(),
    )
}

/// 16 字节随机 hex（设备 id 生成器，M5 A3 起 /pair/pin 落行消费）：零参随机形态，
/// 不可位置式（生成器消费后复用会让不同设备撞行）
pub(crate) fn random_hex_16() -> String {
    let mut b = [0u8; 16];
    rand::fill(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// ============================================================
// 生命周期接线（Task 4）：服务器随设置启停 + tauri 命令 + 启动恢复
// ============================================================

use once_cell::sync::Lazy;
use std::sync::Mutex;

/// 服务器任务句柄单例：Some = 已启动（重复开启幂等）。
/// 存 tauri 的 JoinHandle 而非 tokio 的——控制者裁决（2026-09-14）：
/// 裸 `tokio::spawn` 在没有 runtime 上下文的线程上直接 panic（no reactor running），
/// 而本模块的两个调用点（sync 命令 `remote_toggle`、`lib.rs` 的 `.setup()`）都不在
/// runtime 内；`tauri::async_runtime::spawn` 内部先 `enter()` 再 spawn，任意线程可用。
static SERVER_HANDLE: Lazy<Mutex<Option<tauri::async_runtime::JoinHandle<()>>>> =
    Lazy::new(|| Mutex::new(None));

/// C7 配对计数缓存条目：上一轮全进程扫描完成时刻（TTL 判定）+ 运行进程 (工具, 项目) 表。
/// 用命名结构而非嵌套元组：静态量类型过深会触 `clippy::type_complexity`，且字段语义自解释。
#[cfg(windows)]
struct PairingProjectsCache {
    at: std::time::Instant,
    projects: Vec<(String, String)>,
}

/// C7 配对计数缓存（进程级，仅 Windows 有生产实现）：`System::new_all()` 全进程刷新是
/// 重活，而 /sessions 3s 轮询 + SSE 接入都会消费本表，逐请求全刷会持续拖慢远程面。
/// 10s TTL 内复用上一轮结果——配对歧义判据只需「粗粒度一致」，进程表在 10s 内的微变
/// 不影响「同键 ≥2」结论（迟滞上限 10s，如实接受）。放在 STATE 之外：`#[cfg(not(windows))]`
/// 下不定义静态量，不留 dead_code。
#[cfg(windows)]
static PAIRING_PROJECTS_CACHE: Lazy<Mutex<Option<PairingProjectsCache>>> =
    Lazy::new(|| Mutex::new(None));

/// 共享状态单例：服务器任务与 tauri 命令共用同一份 pairing / 会话源 / 设备存储
/// 测试边界：远程层真实使用的 `RemoteState`（生产装配路径，不另建实例）。
///
/// 复审 Ma4：B3「Tauri 与 RemoteState 共用同一 hub」必须有**结构性**断言——
/// 从真实取用点（本函数背后的 `STATE`）取字段，与 `production_hub()` 比指针，
/// 而不是在测试里两次调用同一函数（那样字段没人读也会绿）。
#[cfg(test)]
pub(crate) fn state_for_test() -> std::sync::Arc<server::RemoteState> {
    std::sync::Arc::clone(&STATE)
}

/// 供控制台挂载取设备库（同一进程单例的 store，不新建连接）。
/// `DeviceStore::clone()` 共享同一连接（Global 单位变体 / Owned 共享 Arc），
/// 不产生第二个库——因此这里直接克隆即可。
///
/// `let _ = &*STATE;` 是**刻意的**：它强制 `STATE` 完成惰性初始化。
/// 没有这一句，若控制台挂载先于其他远程路径初始化，读 `STATE.store` 会以
/// 未初始化的静态引用访问——那是不安全前提。这里主动触发一次，保证任何
/// 调用点拿到的都是已经构造好的 store（因此实际不会返回 `None`；
/// `Option` 只是给未来的「设备库不可用」留出显式失败面）。
pub(crate) fn pairing_device_store() -> Option<pairing::DeviceStore> {
    let _ = &*STATE;
    Some(STATE.store.clone())
}

/// T4 4.4：候选宿主启动时把 W4 协调器接到**同一** `RemoteState` 的 ActionStore。
///
/// 只在 `uia-w4-candidate`（Windows debug 候选）编译；不启动 UIA、不触桌面。
/// 非候选进程（未设 `TUVIS_CODEX_UIA_SEND=1` 或作用域非法）会得到
/// `NotCandidate`，调用方仅记日志，不影响启动。
#[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
pub(crate) fn install_uia_w4_coordinator() -> Result<(), &'static str> {
    let _ = &*STATE;
    let store = STATE.codex_control.router.store().clone();
    crate::remote::codex_uia_send::w4::start_local(store).map_err(|error| match error {
        crate::remote::codex_uia_send::w4::StartError::NotCandidate => "uia_w4_not_candidate",
        crate::remote::codex_uia_send::w4::StartError::AlreadyStarted => "uia_w4_already_started",
        crate::remote::codex_uia_send::w4::StartError::WorkerUnavailable => {
            "uia_w4_worker_unavailable"
        }
    })
}

/// NQ 生产候选的 A 专用会话源（Task 1）：只经已建立运行态的定位器返回批准线程 A，
/// 零通用历史扫描、零 B/其它工具正文打开。运行态未建立（普通实例 / Mac AX / UIA）
/// 恒 `None`，调用方逐字沿用既有扫描路径。
pub(crate) fn nq_a_session_source() -> Option<crate::session::SessionsResponse> {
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
    {
        codex_native_queue_identity::established().map(|rt| rt.locator.a_session_source())
    }
    #[cfg(not(all(
        windows,
        debug_assertions,
        any(
            feature = "native-queue-phase1-candidate",
            feature = "native-queue-reader-tests",
            feature = "native-queue-e2e",
            feature = "windows-codex-dev-scope",
            test
        )
    )))]
    {
        None
    }
}

static STATE: Lazy<std::sync::Arc<server::RemoteState>> = Lazy::new(|| {
    std::sync::Arc::new(server::RemoteState {
        // 远程端外观配置读源（2026-10-05 UI 改版）：生产 = settings KV 单行 JSON
        //（桌面外观配置器经 set_setting 命令写入）；未配置 → None → 端点回落默认值
        ui_config_source: Box::new(|| crate::database::get_setting("remote_ui_config")),
        // NQ 候选（Task 1）：A 专用源优先，绝不启动通用历史扫描；普通实例仍读扫描
        // 总线成功快照，候选读取范围生效时按批准会话白名单过滤。
        session_source: Box::new(|| {
            if let Some(resp) = nq_a_session_source() {
                return resp;
            }
            let snap = crate::adapter::scan_bus::current_or_scan();
            scope_filter_sessions(snap)
        }),
        // 动作路径（领票 / 写前复核）同源：NQ 候选直接读 A 专用源，零补扫请求；
        // 普通实例仍保证快照新鲜（龄超 2s 补扫并等待，上限 3s）。
        fresh_session_source: Box::new(|| {
            if let Some(resp) = nq_a_session_source() {
                return resp;
            }
            let snap = crate::adapter::scan_bus::ensure_fresh(
                std::time::Duration::from_secs(2),
                std::time::Duration::from_secs(3),
            );
            if snap.scanned_at.elapsed() > std::time::Duration::from_secs(2) {
                log::warn!(
                    "remote: 动作路径快照补扫超时（龄 {:?}），按 degraded 继续",
                    snap.scanned_at.elapsed()
                );
            }
            scope_filter_sessions(snap.data.clone())
        }),
        // C7 配对不确定信号缝（spec §5）：运行进程 (工具, 项目) 表 = sysinfo 全量
        // 快照 + 桌面跳转门同款收集函数（同一实现单点，桌面门零改动）。非 Windows
        // 无该收集实现（桌面配对不确定门本就仅 Windows 消费）→ 空表 = 不宣称歧义
        // （诚实缺省）。端点层据本表计同键 ≥2 判 pairingAmbiguous/pairingHint。
        // 限频：10s 内复用缓存（见 PAIRING_PROJECTS_CACHE）——首调扫描，之后窗口内
        // 直接克隆上轮结果；窗口外重扫。
        pairing_counter: Box::new(|| {
            #[cfg(windows)]
            {
                let mut g = PAIRING_PROJECTS_CACHE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(cached) = g.as_ref() {
                    if cached.at.elapsed() < std::time::Duration::from_secs(10) {
                        return cached.projects.clone();
                    }
                }
                // 持锁扫描：并发调用在此排队，拿到的仍是同一次扫描结果（不重复全刷）
                let system = sysinfo::System::new_all();
                let projects = crate::commands::session::running_projects_from_processes(&system);
                *g = Some(PairingProjectsCache {
                    at: std::time::Instant::now(),
                    projects: projects.clone(),
                });
                projects
            }
            #[cfg(not(windows))]
            {
                Vec::new()
            }
        }),
        store: pairing::DeviceStore::global(),
        // Codex Desktop IPC 控制面：生产 hub——全局 DeviceStore 上的 ActionStore +
        // AdapterDispatch + 生产 adapter（endpoint/Desktop build 门按本机事实判定；
        // 未识别 build → 能力全关）。调度循环只在 remote 开启时装配。
        codex_control: std::sync::Arc::new(codex_ipc::CodexControlHub::production(
            pairing::DeviceStore::Global,
        )),
        // DSH 远控控制面 hub：与 Tauri `manage` 同一进程级 Arc（T09 验收⑤）。
        dsh_control: crate::services::dsh_control::production_hub(),
        dsh_console_mount: None,
        dsh_console_upstream_source: None,
        dsh_auto_adapt_source: std::sync::Arc::new(
            crate::services::dsh_control::production::dsh_auto_adapt_enabled,
        ),
        // M7 Task 5（方案 A）：注入器生产装配——消费方 flush_one / session-send 直发；
        // Task 6 已接线：api_router 注册 session-send 等路由 + serve() 挂 spawn_flush_loop
        injector: std::sync::Arc::new(crate::inject::engine::RealInjector),
        // R5 一键 resume spawn 缝（Task 11）：生产 = 真 spawn 终端（wt / conhost /
        // macOS AppleScript）；session-open 端点消费
        resume_spawner: std::sync::Arc::new(crate::inject::resume::spawn_terminal),
        // C6 远程新建会话任务簿 + create 域缝束：真物化发现（真实家目录）、真 pid
        // 锚定（30s）、真 PATH 安装探测、真步距睡眠；任务簿内存态
        create_hub: std::sync::Arc::new(server::CreateTaskHub::production()),
        archive_source: Box::new(crate::database::query_archive_all),
        archive_delete: std::sync::Arc::new(crate::database::delete_archive),
        // A1 写入确认缝（M9R Task 5）：生产 = 会话消息读路径查 24 字符尾戳（与
        // /session-messages 数据同源；读失败 = 未命中，诚实口径）。生产装配无法
        // 捕获自身 Arc（与 injector 缝同构），故闭包内直调读路径——确认器「可插拔」
        // 不建 per-tool 确认器，opencode 等 SQLite 家经同一派发天然覆盖。测试态恒
        // true（server.rs / queue.rs 夹具），确认失败用例就地覆盖恒 false。
        confirm_probe: std::sync::Arc::new(|tool: &str, sid: &str, stamp: &str| -> bool {
            crate::remote::content::read_session_messages(
                tool,
                sid,
                crate::inject::confirm::PROBE_MESSAGE_LIMIT,
            )
            .map(|pg| crate::inject::confirm::stamp_hit_in_page(&pg, stamp))
            .unwrap_or(false)
        }),
        // 丁T3 §2.7：对话框在场探针——生产装配直指单点实现
        // `inject::dialog::probe_screen_dialog`（Windows 屏读可见窗口 + 编号选项簇解析；
        // 非 Windows 恒 None = 无法判定 ⇒ 不阻断控制类注入，裁决见
        // `inject::dialog::blocks_control_injection` 文档）。缝收 (sid, pid)：sid 仅为
        // 日志定位（实现按 pid attach 控制台——会话快照是 pid 的唯一来源，端点侧取出传入）。
        dialog_probe: std::sync::Arc::new(
            |sid: &str, pid: u32| -> Option<Vec<crate::inject::dialog::DialogOption>> {
                let opts = crate::inject::dialog::probe_screen_dialog(pid);
                if opts.is_some() {
                    log::debug!("T3 控制类注入守卫：sid={sid} pid={pid} 屏读见编号选项对话框");
                }
                opts
            },
        ),
        // 丁T5：屏读**能力**缝（提交/自由作答阶段机的每段复核要用）。
        // 生产 = `read_screen_window` 的逐行产物；非 Windows / 读屏失败 → `None`
        // （阶段机据此**如实中止**并引导终端——不盲发后续键）。注意缝的是「能力」
        // 而不是「结论」：判据留在内核（`inject::question` 的各 `probe_*`），理由见
        // `remote::server::ScreenProbeFn` 文档。
        screen_probe: std::sync::Arc::new(|sid: &str, pid: u32| -> Option<Vec<String>> {
            #[cfg(windows)]
            {
                match crate::inject::windows_console::read_screen_window(pid) {
                    Ok(lines) => Some(lines),
                    Err(e) => {
                        log::debug!("问答阶段机屏读失败（sid={sid} pid={pid}: {e}）→ 无法核验");
                        None
                    }
                }
            }
            #[cfg(not(windows))]
            {
                // 非 Windows 无屏读 API → 恒 None（阶段机各段会如实中止并引到终端）
                let _ = (sid, pid);
                None
            }
        }),
        // **能力开关表**（2026-10-03 数字直选自适应）：生产单例共享（应用生命周期；
        // 探测一次终身复用，见 inject::capability 模块文档）
        capability_table: crate::inject::capability::new_table(),
        // M3 Task 1：host 载荷同源直调（P8b 读 settings + enabledTools 读 DB，注入缝供测试）
        host_source: Box::new(host_info),
        // M3 Task 7：会话内容同源直调（八工具统一出口 content::read_session_messages，
        // 注入缝供端点测试；生产签名 fn(&str,&str,usize) 与 trait 对象形态一致）。
        // 候选读取范围：scope 生效时只读批准根 + 批准会话，越界/未配置一律拒绝
        //（不回退通用读源）。日用构建 scope 恒不生效，行为不变。
        message_source: Box::new(|agent: &str, sid: &str, limit: usize| {
            scope_read_messages(agent, sid, limit)
        }),
        // M3 Task 8：文件路径源同源直调（files::extract_file_paths 内部复用 content
        // 层读取，注入缝供端点测试）
        path_source: Box::new(files::extract_file_paths),
        // 2026-10-08 子 agent chip（spec §5.2）：四工具 source 直调 monitor::subagents
        // 各 collect（判据/缓存在那层；本缝只做接线）。空表键 = 未知工具空态。
        subagent_source: [
            (
                "claude",
                Box::new(|_a: &str, sid: &str, _i: Option<&str>| {
                    crate::monitor::subagents::claude::collect(sid)
                }) as Box<server::SubagentSourceFn>,
            ),
            (
                "opencode",
                Box::new(|_a: &str, sid: &str, _i: Option<&str>| {
                    crate::monitor::subagents::opencode::collect(sid)
                }) as Box<server::SubagentSourceFn>,
            ),
            (
                "kimi",
                Box::new(|_a: &str, sid: &str, _i: Option<&str>| {
                    crate::monitor::subagents::kimi::collect(sid)
                }) as Box<server::SubagentSourceFn>,
            ),
            (
                "codex",
                Box::new(|_a: &str, sid: &str, _i: Option<&str>| {
                    crate::monitor::subagents::codex::collect(sid)
                }) as Box<server::SubagentSourceFn>,
            ),
            (
                "dsh",
                Box::new(|_a: &str, sid: &str, instance: Option<&str>| {
                    crate::remote::dsh_subagent_source::list_for_instance(sid, instance)
                }) as Box<server::SubagentSourceFn>,
            ),
        ]
        .into_iter()
        .collect(),
        // 2026-10-09 观察台 §三：详情源 claude + dsh（其余工具 supported=false；
        // 转写格式普查后另批补，spec §五）。2026-11-18 销项批：缝签名加 skip
        // 游标——claude 不消费（older_before 恒 None），dsh 消费（子详情续页）。
        subagent_message_source: [
            (
                "claude",
                Box::new(
                    |sid: &str, sub: &str, limit: usize, _skip: usize, _i: Option<&str>| {
                        crate::remote::content::read_claude_subagent_messages(sid, sub, limit)
                    },
                ) as Box<server::SubagentMessageSourceFn>,
            ),
            (
                "dsh",
                Box::new(
                    |parent: &str, sub: &str, limit: usize, skip: usize, instance: Option<&str>| {
                        crate::remote::content::read_dsh_subagent_messages_for_instance(
                            parent, sub, limit, skip, instance,
                        )
                    },
                ) as Box<server::SubagentMessageSourceFn>,
            ),
        ]
        .into_iter()
        .collect(),
        // M3 Task 5：跃迁事件通道与扫描循环同源（watcher::event_sender 与
        // SessionWatcher::start 共用全进程唯一通道；Task 6 的 SSE 只订阅此 tx）
        watcher_tx: watcher::event_sender(),
        // M4 T0a：SSE 连接注册表（吊销/停止即时断连 + Task 7 在线口径数据源）
        sse_registry: std::sync::Arc::new(server::SseRegistry::default()),
        // M4 T2：设备上限源（生产读 KV——max_devices_from_kv 是唯一读取点）
        max_devices_source: Box::new(max_devices_from_kv),
        // M5 A3：/pair/pin 认证端点接线
        pin_limiter: Mutex::new(pin::PinRateLimiter::new()),
        // §G5：全局桶（只拦多来源齐爆，阈值远宽于分来源桶）
        global_pin_limiter: Mutex::new(pin::PinRateLimiter::global()),
        pin_source: Box::new(pin::get_pin),
        // APP 软归档缝（2026-09-20 体验批二）：看板隐藏集合读写同源直调 DAO
        board_hidden_ids: Box::new(crate::database::board_hidden_ids),
        board_hidden_hide: std::sync::Arc::new(crate::database::board_hidden_hide),
        board_hidden_unhide: std::sync::Arc::new(crate::database::board_hidden_unhide),
        // 未读已读缝：与桌面端「叉」（mark_session_read）同源 dao 函数——远程归档
        // 等同远程叉掉（删未读池行 + 已读 tombstone）
        unread_mark_read: std::sync::Arc::new(|tool: &str, sid: &str, instance: Option<&str>| {
            crate::database::dao::unread::mark_read(tool, sid, instance)
        }),
        // CLI 会话硬杀缝（/session-close 与桌面 kill_session 同内核）
        session_close: std::sync::Arc::new(crate::commands::session::kill_pid),
        now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
        // via 判定的隧道域名源（生产 = 三通道快照分拣；M5 A5）。零豁免后 gate 不再
        // 消费隧道域名（豁免判定已随 2026-10-06 §G2 退役），本缝**仅供 via 装饰标注**
        via_hosts_source: Box::new(via_hosts_from_snapshot),
        // §G5 / 评审 A-I2：**限速专用**的信任声明源——与展示侧的 via_hosts_source
        // 彻底分开。只登记 Cloudflare 系两路（权威头 CF-Connecting-IP，实测背书）；
        // 未声明的通道（如 tailscale Funnel）结构性回落全局桶（见 gate::rate_bucket_key）
        rate_bucket_channels_source: Box::new(rate_bucket_channels_from_snapshot),
        // M5 P2-a 追记：敏感黑名单的主目录基准（真实 home；取不到时 read_file_safe
        // 走全段保守匹配分支）。
        // 候选读取范围：scope 生效时恒返回批准根——显式 SQLite 读取与文件预览都
        // 无法指向真实 home。
        home_source: Box::new(scope_home_dir),
        // 三终端语言自适应（C-3）：桌面当前语言内存源（前端经 set_desktop_language
        // 命令推送；STATE 单例持有，推送与 /host 下发同源）
        desktop_language: language::LanguageSource::default(),
        // 任务 8：OpenCode 原生交互中枢——生产惰性容器（`new` 零 IO：不发现服务、
        // 不建连接、不起任务；首次 view/watch 才按需工作）。与 state.store 同一
        // 全局库：路由归属（opencode_native_routes）与旧路径屏障同库同锁。
        opencode_native: std::sync::Arc::new(crate::services::opencode_native::NativeHub::new(
            pairing::DeviceStore::global(),
        )),
    })
});

// =====================================================// ZCode 统一控制 Hub 装配（T7.1 C2b）
// ============================================================

/// 装配内核（可测）：构造**唯一** Hub，先交给远程 HTTP 状态（`/m/api/v1`），
/// 再把同一个 Arc 交回调用方（`lib.rs` 的 `app.manage` = 桌面 IPC）。
/// 构造闭包是唯一测试缝：生产只经 [`install_zcode_hub`]。
fn install_zcode_hub_core(
    build: impl FnOnce() -> std::sync::Arc<crate::services::zcode_control::ZcodeHub>,
    attach_remote: impl FnOnce(std::sync::Arc<crate::services::zcode_control::ZcodeHub>),
) -> std::sync::Arc<crate::services::zcode_control::ZcodeHub> {
    let hub = build();
    attach_remote(hub.clone());
    hub
}

/// 生产装配：构造唯一 Hub 并挂进远程 STATE，返回给 Tauri `manage`。
///
/// **必须在 Tokio runtime 内调用**（`ZcodeHub::new` 会 spawn relay 事件泵与桥
/// 出站 actor）。装配本身零授权/零连接/零浏览器：状态按已保存链接 = `needs_config`
/// 或 `needs_auth`；已记住授权的恢复与自动连接只由 `lib.rs` 在
/// [`start_zcode_auto_connect_after_restore`] 中显式触发。
pub(crate) fn install_zcode_hub() -> std::sync::Arc<crate::services::zcode_control::ZcodeHub> {
    use crate::services::zcode_control::ZcodeHub;

    install_zcode_hub_core(
        || std::sync::Arc::new(ZcodeHub::new(pairing::DeviceStore::global())),
        |hub| STATE.set_zcode_hub(hub),
    )
}

/// 停服/退出断开内核（**仅测试缝**）：生产同步入口自己先 `begin_disconnect`，
/// 再把 `finish_zcode_hub` 交给 runtime；本函数保留给测试一次调用断言「begin +
/// 有界等待」的组合语义（`wait` 只约束等待，超时返回 `false` 且不取消清理）。
///
/// `wake` 必须与生产入口一致：远程停服 = `true`（P2-5 补唤醒，不动
/// `shutting_down`），退出清理 = `false`（静默：先 `begin_shutdown` 单调停机自动
/// 连接 worker，再只释放、不自动重连）。
#[cfg(test)]
async fn disconnect_zcode_hub_core(
    hub: Option<std::sync::Arc<crate::services::zcode_control::ZcodeHub>>,
    wait: std::time::Duration,
    wake: bool,
) -> bool {
    let Some(hub) = hub else {
        return false;
    };
    // 与生产入口同序：退出（wake=false）先单调停机自动连接 worker，再断连接。
    if !wake {
        hub.begin_shutdown();
    }
    // 前半段：同步、不持 connect_lock、不 await——到点前 Hub 必须已经 offline。
    let (_view, guard) = hub.begin_disconnect();
    finish_zcode_hub(hub, guard, wait, wake).await
}

/// 清理 + 有界等待（同步入口与可测内核共用）。
///
/// `wake`：`true` = 远程停服/显式关闭（清位后补唤醒自动连接，P2-5）；
/// `false` = 退出清理（静默清位，绝不新开 relay）。
///
/// `guard` 随 detached 任务移动：任务被取消、runtime 关停或 future 从未被调度时，
/// future 析构会让 [`CloseGuard`](crate::services::zcode_control::hub::CloseGuard)
/// 按 epoch 清位——绝不把 Hub 永久锁在拒绝连接态。
async fn finish_zcode_hub(
    hub: std::sync::Arc<crate::services::zcode_control::ZcodeHub>,
    guard: crate::services::zcode_control::hub::CloseGuard,
    wait: std::time::Duration,
    wake: bool,
) -> bool {
    // 后半段：detached 清理（超时只影响下面的等待，不 abort 本任务）。
    let mut cleanup = tauri::async_runtime::spawn(async move {
        if wake {
            hub.finish_disconnect(guard).await;
        } else {
            hub.finish_disconnect_silent(guard).await;
        }
    });
    match tokio::time::timeout(wait, &mut cleanup).await {
        Ok(Ok(())) => true,
        Ok(Err(error)) => {
            log::warn!("ZCode Hub 关停清理任务异常结束：{error}");
            false
        }
        Err(_) => {
            log::warn!(
                "ZCode Hub 关停未在期限内完成（Hub 已 offline；清理任务继续在后台收尾，不取消）"
            );
            false
        }
    }
}

/// OpenCode 服务插件桥的安装/运行状态（GUI 只读展示 + 一次性安装引导）。
#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeBridgeView {
    pub install: crate::services::opencode_native::BridgeInstallStatus,
    pub bridge: Option<crate::services::opencode_native::BridgeStatus>,
    pub reload_triggered: bool,
    pub reload_error: Option<String>,
}

fn bridge_installer() -> Result<crate::services::opencode_native::BridgeInstall, String> {
    if !opencode_native::native_platform_supported() {
        return Err(opencode_native::OC_PLATFORM_UNVERIFIED_REASON.to_owned());
    }
    let home = dirs::home_dir()
        .ok_or_else(|| "OPENCODE_BRIDGE_HOME_UNAVAILABLE: 无法解析用户目录".to_string())?;
    let xdg = std::env::var_os("XDG_CONFIG_HOME").map(std::path::PathBuf::from);
    Ok(crate::services::opencode_native::BridgeInstall::production(
        &home,
        xdg.as_deref(),
    ))
}

fn opencode_binary(home: &std::path::Path) -> Option<std::path::PathBuf> {
    if let Some(path) = std::env::var_os("OPENCODE_BINARY") {
        let path = std::path::PathBuf::from(path);
        if path.exists() {
            return Some(path);
        }
    }
    let local = home.join(".opencode").join("bin").join("opencode");
    if local.exists() {
        return Some(local);
    }
    None
}

/// 触发 OpenCode 配置 revalidation（`opencode debug config`，只读命令）。
/// OpenCode 2.2.5 的服务插件在 revalidation 时加载；不重启用户服务。
async fn trigger_opencode_reload() -> Result<(), String> {
    let home = dirs::home_dir()
        .ok_or_else(|| "OPENCODE_BRIDGE_HOME_UNAVAILABLE: 无法解析用户目录".to_string())?;
    let bin = opencode_binary(&home)
        .ok_or_else(|| "OPENCODE_BRIDGE_BINARY_MISSING: 未找到 opencode 可执行文件".to_string())?;
    let mut child = tokio::process::Command::new(bin)
        .args(["debug", "config"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .stdin(std::process::Stdio::null())
        .spawn()
        .map_err(|error| {
            format!("OPENCODE_BRIDGE_RELOAD_SPAWN: 启动 opencode debug config 失败: {error}")
        })?;
    match tokio::time::timeout(std::time::Duration::from_secs(10), child.wait()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(status)) => Err(format!(
            "OPENCODE_BRIDGE_RELOAD_FAILED: opencode debug config 退出: {status}"
        )),
        Ok(Err(error)) => Err(format!(
            "OPENCODE_BRIDGE_RELOAD_WAIT: 等待 opencode debug config 失败: {error}"
        )),
        Err(_) => {
            let _ = child.kill().await;
            Err("OPENCODE_BRIDGE_RELOAD_TIMEOUT: opencode debug config 超时".to_string())
        }
    }
}

/// 关停任务上限：兜住后台断开不无限悬住（relay 断开自身另有界）。
const ZCODE_HUB_SHUTDOWN_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// 远程显性关闭的断开口（T7.1 C2b / Fix round 2）：清位后**补唤醒**自动连接
/// （P2-5：关闭窗口内被消费的唤醒不得丢；worker 现查 remote.enabled=false 即放弃）。
///
/// 调用点都在主线程或同步上下文：这里**在调用线程只做同步前半段**
/// （`begin_disconnect`：不 await、不持 connect_lock，立即 Offline 并拿到关闭凭据），
/// 再把清理+有界等待交给 async runtime。即使 runtime 从未调度清理任务，凭据也会随
/// future 析构清位（不锁死 connect）。
pub(crate) fn disconnect_zcode_hub() {
    disconnect_zcode_hub_with(true);
}

/// 退出清理的断开口（`RunEvent::Exit` / 升级前 `on_before_exit`）：**静默**——先
/// `begin_shutdown` 让自动连接 worker 单调停机（取消在途/退避轮），再只释放
/// relay/计时器并清位，绝不唤醒。
///
/// 只去 wake 不够：已在途的握手被取消后 worker 会自行重试，退避中的定时器也会在
/// 关闭窗口清位后到点——两者都无需任何唤醒就能重新 connect。退出时
/// remote.enabled/auto 意图/内存 JWT 可能仍有效，因此必须同时置停机闸。
pub(crate) fn disconnect_zcode_hub_silent() {
    disconnect_zcode_hub_with(false);
}

/// 同步前半段 + 交给 runtime 的公共实现（两个生产入口只差 `wake`；退出先停机）。
fn disconnect_zcode_hub_with(wake: bool) {
    let Some(hub) = STATE.zcode_hub() else {
        return;
    };
    if !wake {
        // 退出：先单调停机自动连接 worker（在途/退避轮），再断连接。
        hub.begin_shutdown();
    }
    let (_view, guard) = hub.begin_disconnect();
    tauri::async_runtime::spawn(finish_zcode_hub(hub, guard, ZCODE_HUB_SHUTDOWN_WAIT, wake));
}

pub async fn opencode_bridge_view() -> OpenCodeBridgeView {
    let (install, install_error) = match bridge_installer() {
        Ok(installer) => (installer.status(), None),
        Err(error) => (
            crate::services::opencode_native::BridgeInstallStatus::default(),
            Some(error),
        ),
    };
    OpenCodeBridgeView {
        install,
        bridge: STATE.opencode_native.bridge_status().await,
        reload_triggered: false,
        reload_error: install_error,
    }
}

pub async fn opencode_bridge_install() -> Result<OpenCodeBridgeView, String> {
    let installer = bridge_installer()?;
    let install = installer.install()?;
    STATE.opencode_native.start_production_bridge().await?;
    let reload = trigger_opencode_reload().await;
    Ok(OpenCodeBridgeView {
        install,
        bridge: STATE.opencode_native.bridge_status().await,
        reload_triggered: reload.is_ok(),
        reload_error: reload.err(),
    })
}

pub async fn opencode_bridge_uninstall() -> Result<OpenCodeBridgeView, String> {
    let installer = bridge_installer()?;
    let install = installer.uninstall()?;
    // 卸载即撤销本进程的 B1 证明：即使服务里的插件还没被 reload 卸掉，写门也已关闭。
    // 同一进程可再次安装：桥会重启并复用 token。
    STATE.opencode_native.stop_bridge().await;
    let reload = trigger_opencode_reload().await;
    Ok(OpenCodeBridgeView {
        install,
        bridge: STATE.opencode_native.bridge_status().await,
        reload_triggered: reload.is_ok(),
        reload_error: reload.err(),
    })
}

pub async fn opencode_bridge_reload() -> Result<OpenCodeBridgeView, String> {
    STATE.opencode_native.start_production_bridge().await?;
    let reload = trigger_opencode_reload().await;
    let installer = bridge_installer()?;
    Ok(OpenCodeBridgeView {
        install: installer.status(),
        bridge: STATE.opencode_native.bridge_status().await,
        reload_triggered: reload.is_ok(),
        reload_error: reload.err(),
    })
}

/// 从看板地址抽域名（纯函数）：快照 url 契约恒为含 /m 的完整地址（board_url 归一），
/// 取 scheme 后、首个 / 前的 host 段，过 gate::normalize_host 归一（小写+剥端口）
fn host_of_board_url(url: &str) -> Option<String> {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    rest.split('/')
        .next()
        .map(gate::normalize_host)
        .filter(|h| !h.is_empty())
}

/// 单通道域名归集（纯函数）：错误通道不宣称（error ⇒ 无存活 cloudflared，快照里的
/// 旧地址不可信）；url → host_of_board_url 归一。via 分通道标注与限速信任声明共用
/// （原"豁免并集"语义已随 2026-10-06 §G2 退役）
fn channel_hosts(c: &tunnel::ChannelStatus) -> Vec<String> {
    if c.error.is_some() {
        return Vec::new();
    }
    c.url
        .as_deref()
        .and_then(host_of_board_url)
        .into_iter()
        .collect()
}

/// 敏感黑名单主目录基准的生产源（提取为具名函数以便接线探针测试）：
/// 端点经 `RemoteState.home_source` 消费它；取不到 home（极端环境）返回 None，
/// `read_file_safe` 随之走全段保守匹配分支（fail-closed）。
fn real_home_dir() -> Option<String> {
    dirs::home_dir().and_then(|h| h.to_str().map(str::to_string))
}

/// 候选读取范围生效时按批准会话白名单过滤扫描快照；Invalid 策略过滤为空
///（fail-closed）；非候选（Absent）原样返回（日用零变化）。
fn scope_filter_sessions(
    mut snapshot: crate::session::SessionsResponse,
) -> crate::session::SessionsResponse {
    match candidate_read_scope::policy() {
        candidate_read_scope::CandidatePolicy::Absent => {}
        candidate_read_scope::CandidatePolicy::Active(scope) => {
            snapshot
                .sessions
                .retain(|s| scope.allows(s.agent_type.tool_id(), &s.id));
            snapshot.total_count = snapshot.sessions.len();
            snapshot.waiting_count = snapshot
                .sessions
                .iter()
                .filter(|s| matches!(s.status, crate::session::SessionStatus::Waiting))
                .count();
        }
        candidate_read_scope::CandidatePolicy::Invalid(_) => {
            snapshot.sessions.clear();
            snapshot.total_count = 0;
            snapshot.waiting_count = 0;
        }
    }
    snapshot
}

/// 读链 home：Active → 批准根；Invalid → None（拒绝）；Absent → 真实 home。
fn scope_home_dir() -> Option<String> {
    match candidate_read_scope::policy() {
        candidate_read_scope::CandidatePolicy::Active(scope) => scope.home_string(),
        candidate_read_scope::CandidatePolicy::Invalid(_) => None,
        candidate_read_scope::CandidatePolicy::Absent => real_home_dir(),
    }
}

/// 正文读链：Active → 批准根 + 批准会话；Invalid → 拒绝；Absent → 生产基线。
fn scope_read_messages(
    agent_type: &str,
    session_id: &str,
    limit: usize,
) -> Result<content::MessagesPage, String> {
    match candidate_read_scope::policy() {
        candidate_read_scope::CandidatePolicy::Active(scope) => {
            if !scope.allows(agent_type, session_id) {
                return Err(format!(
                    "CANDIDATE_READ_SCOPE_DENIED: 会话不在候选批准范围内: {agent_type}/{session_id}"
                ));
            }
            content::read_session_messages_with(&scope.root, agent_type, session_id, limit)
        }
        candidate_read_scope::CandidatePolicy::Invalid(error) => Err(error.clone()),
        candidate_read_scope::CandidatePolicy::Absent => {
            content::read_session_messages(agent_type, session_id, limit)
        }
    }
}

/// 最近一次解析成功的命名地址（P2-c 自动记忆，tunnel.rs 摄取点写入）
fn named_last_addr() -> Option<String> {
    crate::database::dao::settings::get_setting(KEY_NAMED_ADDR_LAST)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 手填/记忆地址的 host 归集（host_of_board_url 归一 + 去重；供 via 名单与限速声明）
fn named_extra_hosts() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for u in [named_last_addr()].into_iter().flatten() {
        if let Some(h) = host_of_board_url(&u) {
            if !out.contains(&h) {
                out.push(h);
            }
        }
    }
    out
}

/// via 判定的分通道域名（生产源）：三通道各自归集（错误通道不宣称——错误通道的
/// 旧域名不得再给新配对设备打通道标签）。**None 哨兵**：名单不可信（错误终态 /
/// 运行中而域名缺失）时返回 None——via 判定侧收到 None 保守标「局域网」，绝不判
/// 「本机」（2026-09-18 实测：名单为空曾把隧道设备标成本机）。零豁免后（2026-10-06
/// §G2）该哨兵不再服务任何安全判定，仅维持 via 装饰的保守回落。
/// tailscale 快照独立于隧道快照（无子进程、CLI 轮询现算），错误态由 channel_hosts
/// 的「错误通道不宣称」自行收空——只丢 tailscale 自己的 via 标注，不牵连隧道两路
fn via_hosts_from_snapshot() -> Option<(Vec<String>, Vec<String>, Vec<String>)> {
    let ts = tailscale::ts_snapshot();
    via_hosts_from_status(&tunnel::snapshot(), &named_extra_hosts(), &ts)
}

/// via 判定内核（纯函数，extras/ts 注入；原豁免名单内核的哨兵判据随 2026-10-06 §G2
/// 内联归并于此，豁免并集语义一并退役，仅 via 保守语义存续）：
/// - 任一隧道通道快照**错误终态** → None（错误通道域名不可信，整体收 None）；
/// - 任一隧道通道**在运行而域名缺失** → None：token 模式自有域名的域名可能解析不到
///   （cloudflared 不打印 https:// 横幅时），名单不可信按保守回落处理；
/// - named 域名未知时：有手填/记忆兜底 → 视为域名已知；
/// - 正常态 → 三通道各自归集（channel_hosts：错误通道不宣称——tailscale 错误只收空
///   自己那一路，不得牵连隧道两路的 via 标注）。
///
/// **extras（记忆/手填地址）只作「域名已知」判据、不并入返回名单**（自 cf9a369 起；
/// 修复轮 2 顺带项②复核后**维持不变**）。后果如实登记：named 运行中缺 url 但有记忆
/// 地址时，该域名本身仍标 `lan`（保守标注）。为什么不并入：
/// ① 返回值同时喂**限速信任表**（[`rate_bucket_channels_from_snapshot`] →
///    `gate::cloudflare_rate_channels`），并入等于把「用户记忆里的域名」升格为
///    「可信通道域名」——限速信任边界不得寄生于展示字段（与评审 A-I2 的分表纪律同向）；
/// ② 记忆值不是任何**现役**证据（隧道可能正服务别的名字，或压根没在伺服），把它标成
///    `named` 是把猜测当事实，与本项目的「不猜纪律」相反；
/// ③ `running && url.is_none()` 本身是异常态，正解是修那条路，不是改标签。
/// 若将来确实要把 extras 并入展示，必须先把展示名单与信任名单**拆成两个函数**再改
///（`rate_bucket_channels_never_declare_remembered_hosts` 锁定当前边界）
fn via_hosts_from_status(
    s: &tunnel::TunnelStatus,
    extra_named: &[String],
    ts: &tunnel::ChannelStatus,
) -> Option<(Vec<String>, Vec<String>, Vec<String>)> {
    if s.quick.error.is_some() || s.named.error.is_some() {
        return None;
    }
    let missing_url_while_running = |c: &tunnel::ChannelStatus| c.running && c.url.is_none();
    if missing_url_while_running(&s.quick) {
        return None;
    }
    if missing_url_while_running(&s.named) && extra_named.is_empty() {
        return None;
    }
    Some((
        channel_hosts(&s.quick),
        channel_hosts(&s.named),
        channel_hosts(ts),
    ))
}

/// 限速信任通道声明（**生产源**，§G5；评审 A-I2）：**限速专用、与展示无关**——
/// 只登记 Cloudflare 系两路（`gate::cloudflare_rate_channels` 把权威头钉死为实测
/// 背书的 `CF-Connecting-IP`）。两条纪律写死在结构里：
/// - **tailscale 第三路刻意不进表**（`Some((_, _, _ts))` 直接丢弃第四值）：Funnel 没有
///   Cloudflare 边缘，同名头在其上可被任意伪造——旧实现靠 api.rs 的特例注释排除它，
///   现在"未声明 ⇒ 回落全局桶"由 [`gate::rate_bucket_key`] 结构性保证；
/// - 名单不可信（via 内核的 None 哨兵 = 错误终态 / 运行中缺 url）→ **零声明**：
///   回环来源一律回落全局桶（fail-closed，比误信一个过时域名更安全）。
///
/// 展示侧 [`via_hosts_from_snapshot`] 与本函数互不影响：新增展示通道不会自动获得
/// 限速信任，必须显式改声明表并附实测证据。
fn rate_bucket_channels_from_snapshot() -> Vec<gate::RateBucketChannel> {
    match via_hosts_from_status(
        &tunnel::snapshot(),
        &named_extra_hosts(),
        &tailscale::ts_snapshot(),
    ) {
        None => Vec::new(),
        Some((quick, named, _ts)) => gate::cloudflare_rate_channels(quick, named),
    }
}

/// 读取绑定地址与端口（薄壳：DB 读取在此外置，解析内核抽为纯函数便于单测）。
/// M5 A5：bind 不再读 KEY_BIND（废弃）——由三通道开关派生（read_channels 含惰性迁移
/// → bind_from_channels）。M2-R3：parse_bind 校验保留作纵深防御（派生值恒合法）
fn bind_and_port() -> Result<(String, u16), String> {
    parse_bind(
        Some(bind_from_channels(read_channels().lan)),
        crate::database::dao::settings::get_setting(KEY_PORT).as_deref(),
    )
}

/// 绑定/端口解析内核（纯函数，不触 DB）：无设置回落 `127.0.0.1:DEFAULT_PORT`；
/// 端口字符串非法（非数字 / 超 u16 范围）回落默认端口。
/// M2-R3：bind 值域校验——空缺回落 127.0.0.1，`localhost` 与任何合法 IP 地址放行，
/// 其余字符串（乱串/带端口的复合串/URL 等）一律 Err，绝不静默透传给绑定与安全门
fn parse_bind(bind: Option<&str>, port: Option<&str>) -> Result<(String, u16), String> {
    let raw = bind.unwrap_or("127.0.0.1");
    validate_bind(raw).map(|bind| {
        let port: u16 = port.and_then(|s| s.parse().ok()).unwrap_or(DEFAULT_PORT);
        (bind.to_string(), port)
    })
}

/// M2-R3 绑定值域校验（纯函数）：空缺 → 127.0.0.1；`localhost` 与合法 IP 地址放行
/// （返回归一化后的 bind）；其余 Err 并回显原值
fn validate_bind(raw: &str) -> Result<&str, String> {
    // None（键缺失）与 Some("")（配置损坏）语义不同：前者回落默认，后者必须报错——
    // 静默把空串当 127.0.0.1 会掩盖写坏设置的真实故障
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("REMOTE_BIND_EMPTY: 远程绑定地址为空（设置键存在但值为空串）".to_string());
    }
    if trimmed.eq_ignore_ascii_case("localhost") || trimmed.parse::<std::net::IpAddr>().is_ok() {
        Ok(trimmed)
    } else {
        Err(format!(
            "REMOTE_BIND_INVALID: 远程绑定地址非法: {raw:?}（仅支持 127.0.0.1 / localhost / ::1 / 合法 IP 地址）"
        ))
    }
}

/// M2-R3 对外判定内核（纯函数）：**白名单反转**——只有「内环可达」的绑定不算对外
/// （127.0.0.0/8 整段、::1、localhost 名单）；其余一切合法地址（0.0.0.0 通配、::
/// 未指定地址、任意具体网卡 IP）一律视为对外、必须过 TLS 确认门。
/// 旧实现只认字面量 "0.0.0.0"，写具体网卡 IP 即绕过 ack 门——正是本函数要堵的口。
/// 输入必须是 parse_bind 校验过的值；防御性兜底：解析失败按对外处理（fail-closed）
fn is_external_bind(bind: &str) -> bool {
    if bind.eq_ignore_ascii_case("localhost") {
        return false;
    }
    match bind.parse::<std::net::IpAddr>() {
        Ok(ip) => !ip.is_loopback(),
        Err(_) => true,
    }
}

/// P7 门特征错误文案（M2-R3 起的既有口径，单点常量化）：前端 TLS Dialog（A6 局域网
/// 开关 Dialog 同判据）据此识别「需先确认 TLS 反代」——文案含 remote_confirm_public
/// 指引。start_server_core 内联门与 ensure_public_ack_if_external 共用，防两处漂移
const PUBLIC_ACK_REQUIRED_MSG: &str =
    "REMOTE_PUBLIC_ACK_REQUIRED: 对外绑定需先确认已配置 TLS 反向代理（remote_confirm_public）";

/// P7 门检查内核（纯函数）：对外绑定 + 未确认 TLS 前置 → Err 特征文案（沿用
/// start_server_core 口径）；内环绑定或已确认 → Ok。remote_toggle_channel("lan", true)
/// 在热重启前先行检查，让错误在改绑动作发生前暴露
fn ensure_public_ack_if_external(bind: &str, ack: Option<String>) -> Result<(), String> {
    if is_external_bind(bind) && !ack.map(|v| v == "true").unwrap_or(false) {
        return Err(PUBLIC_ACK_REQUIRED_MSG.to_string());
    }
    Ok(())
}

/// 句柄存活判定内核（纯函数，不触全局/DB/端口）：只有「句柄存在且其任务仍在运行」
/// 才算存活。任务自行退出（典型：端口被占，`serve` 返回 Err 后任务结束）会留下
/// **已完成**的陈旧句柄——自愈判定：已完成 = 不存在，允许重新 spawn。
fn handle_is_live(h: &Option<tauri::async_runtime::JoinHandle<()>>) -> bool {
    h.as_ref()
        .map(|jh| !jh.inner().is_finished())
        .unwrap_or(false)
}

/// 启动内核（可测核心，外部依赖全部注入）：「查重自愈 → 读设置 → 安全门 → spawn」。
/// 返回是否实际 spawn（false = 幂等跳过）。
/// 自愈动机：服务器任务**自行退出**（典型：9420 端口被占，`serve` 返回 Err，任务内仅
/// 打日志）后 `SERVER_HANDLE` 残留的是**已完成**句柄——若按 `is_some` 视为已启动，
/// 之后的 remote_toggle(true) / restore_on_launch 都会静默返回 Ok 而实际无人监听，
/// remote_status 仍报 enabled=true（SSOT 与现实背离），必须"先关再开"才能恢复。
/// 故把已完成视为不存在：取走陈旧句柄、继续正常 spawn 路径（重开即自愈）；
/// **运行中**的句柄仍幂等跳过（不重复 spawn、不重复绑定）。
fn start_server_core(
    h: &mut Option<tauri::async_runtime::JoinHandle<()>>,
    bind_and_port: impl FnOnce() -> Result<(String, u16), String>,
    public_ack: impl FnOnce() -> Option<String>,
    spawn: impl FnOnce(String, u16) -> tauri::async_runtime::JoinHandle<()>,
) -> Result<bool, String> {
    if handle_is_live(h) {
        return Ok(false); // 运行中：幂等
    }
    // 自愈：取走已完成（或本就为空）的旧句柄
    *h = None;
    // M2-R3：bind 非法（设置被写入乱串）在此即拒绝，不走绑定、不碰安全门
    let (bind, port) = bind_and_port()?;
    // P7 安全门（M2-R3 判定反转）：**除内环白名单外一律视为对外**（is_external_bind），
    // 必须先确认 TLS 前置，否则拒绝对外——旧实现只拦字面量 "0.0.0.0"，写具体网卡
    // IP 即绕过。ack 惰性读取：仅对外绑定时才查 DB
    if is_external_bind(&bind) && !public_ack().map(|v| v == "true").unwrap_or(false) {
        return Err(PUBLIC_ACK_REQUIRED_MSG.to_string());
    }
    *h = Some(spawn(bind, port));
    Ok(true)
}

/// 启动 axum 服务器（幂等：**运行中**的句柄不重复启动）。
/// 薄壳：SERVER_HANDLE 锁贯穿全程（「查重 → 读设置 → 安全门 → spawn」同锁完成，防并发
/// 双开），DB 读取与真实 spawn（绑端口）以闭包注入 start_server_core，使其可零污染单测
fn start_server() -> Result<(), String> {
    let mut h = SERVER_HANDLE.lock().unwrap();
    let spawned = start_server_core(
        &mut h,
        bind_and_port,
        || crate::database::dao::settings::get_setting(KEY_PUBLIC_ACK),
        |bind, port| {
            // 见 SERVER_HANDLE 注释：必须用 tauri::async_runtime::spawn（sync 命令 /
            // setup 线程无 tokio runtime 上下文）；其 JoinHandle 同样支持 abort
            // （stop_server 语义不变）
            tauri::async_runtime::spawn(async move {
                // B1：先启动服务插件桥的认证端；插件未安装/未连接时写门保持关闭。
                // 失败只记日志，不阻塞远程服务与只读能力。
                if let Err(error) = STATE.opencode_native.start_production_bridge().await {
                    log::warn!("OpenCode 服务插件桥启动失败: {error}");
                }
                // 先让 HTTP 监听进入 serve，再并发恢复隧道：隧道探测/cloudflared 输出
                // 可能阻塞数十秒，不能把「本地远程页面是否可用」绑在外部通道上。
                tauri::async_runtime::spawn_blocking(move || restore_enabled_tunnels(port));
                if let Err(e) = server::serve(&bind, port, STATE.clone()).await {
                    log::error!("远程服务器退出: {e}");
                    // serve 失败退出任务时对外通道留着无意义（代理目标已无人监听）：
                    // 隧道双通道停 + tailscale Funnel 停（修复轮 1 Finding 2③——
                    // Funnel 不停则 DESIRED 残留，轮询继续写 running=true，卡面撒谎）
                    tunnel::stop_all();
                    tailscale::stop_all();
                }
            })
        },
    )?;
    if spawned {
        // M4 T3：远程真正开启 → 持电源锁（spec T3：保活跟随远程开关，默认开）；
        // 仅真正 spawn 才持锁（幂等跳过时保活已在持，PowerCore 自身幂等，双保险）
        power::acquire();
    }
    Ok(())
}

/// 停止内核（可测核心，外部依赖全部注入）：abort 服务器任务 → SSE 全断连 →
/// [仅 revoke] 全吊销设备 → [注入的]对外通道停法 → 释放电源锁。
/// **M5 A4 吊销收窄矩阵（调用点 → revoke / 通道停法取值，全量清单，专测锁定语义）**：
///   - `remote_toggle(false)`（显性关闭远程）→ revoke=`false`（`stop_server_explicit_close`）
///     + 对外通道全停（tunnel::stop_all + tailscale::stop_all——修复轮 1 Finding 2①：
///       Funnel 不停则 DESIRED 残留、轮询继续写 running=true 卡面撒谎；重开按各卡状态恢复）。
///
///     **2026-09-18 用户裁决修订**：显性关闭 = 停止对外服务，不再吊销设备——吊销
///     仅剩「重置设备」与「修改访问密码」两个入口（凭当前 PIN 重配对即恢复，
///     设备名保留）；
///   - 热重启（`restart_listener` → `stop_server_hot_restart`，M5 A4 遗留命名化）→
///     revoke=`false` + **对外通道全不动**（隧道句柄独立于监听进程，随通道开关与
///     总开关启停；监听热重启弹掉隧道会让 lan 开关把 quick 临时隧道换址）；
///   - 重置密码（`remote_set_pin` 改值）/ 重置设备（`remote_reset_devices`）→ 不经停机，
///     走 `revoke_all_and_disconnect`（服务器不停）；
///   - 兔维斯 应用退出/重启（lib.rs `RunEvent::Exit`）→ 本就不调 stop_server（只停对外
///     通道 stop_all + 放电源锁，修复轮 1 Finding 2② 追加 tailscale——Funnel 无子进程
///     可 kill_on_drop，进程退出必须显式撤），维持「重启不吊销」现状。
///
/// `revoke=false` = 只停监听，设备记录与 cookie 全部保留——热重启后 cookie 仍过闸。
fn stop_server_core(
    handle: Option<tauri::async_runtime::JoinHandle<()>>,
    revoke: bool,
    disconnect_all: impl FnOnce(),
    revoke_all: impl FnOnce(),
    stop_channels: impl FnOnce(),
    release_power: impl FnOnce(),
) {
    if let Some(h) = handle {
        h.abort();
    }
    // 裁决 19 冻结队列：停服 = 不再**发起新**投递（投递循环随服务同停），pending 冻结
    // 在账、重开续跑。abort 只取消循环 future——在途投递（spawn_blocking 阻塞段）不受
    // 影响，detached 跑完并正常落账（账面自洽）；投递守卫在阻塞闭包内（queue.rs
    // Critical 1 修订）随投递全程占位 → 热重启后的新循环/对账经 INFLIGHT 互斥让位，
    // 停服→热重启无双投。启动对账（P2-5）真正兜底的窗口 = 进程崩溃/强杀的「注入成功
    // 后、落账前」+ stop→start 间隙丢失的跃迁事件。abort_flush_loop 自取
    // FLUSH_LOOP_HANDLE 自己的锁，与 SERVER_HANDLE 不嵌套（两把锁不嵌套纪律保持）
    crate::inject::queue::abort_flush_loop();
    // M4 T0a：停止 = 已建立 SSE 连接即时断开。热重启路径同样断——监听没了连接必死，
    // 显式断开让注册表即刻一致，不依赖任务 abort 的 Drop 时序
    disconnect_all();
    if revoke {
        revoke_all(); // 显性关闭 = 全吊销（收窄后仅此停机分支吊销）
    }
    stop_channels();
    release_power();
}

/// 停止远程服务（吊销与隧道停法参数化）：revoke 语义矩阵见 stop_server_core 注释。
/// M5 A3：旧直通码/审批制的内存态（PairingService token / ApprovalService 队列）已随
/// 模块删除——吊销 = `revoke_all` 一条即足够，已配对设备下次过闸即 403。
/// 锁纪律：**两把锁从不嵌套持有，各自独立短临界区**——SERVER_HANDLE 短锁取走句柄
/// 即释放；store/registry 经 Arc 克隆在锁外的闭包里触达（M5 A5 修正表述：
/// 原注释「registry 永远最后进最先出」与实际顺序不符）。
///
/// R2：显式接收 `state` 与 `handle` 而不是直读全局——生产调用点传 `STATE` 与
/// `SERVER_HANDLE` 取出的句柄；装配层测试用同一函数 + 测试 state 走真实 stop 接线。
fn stop_server_with(
    state: &server::RemoteState,
    handle: Option<tauri::async_runtime::JoinHandle<()>>,
    revoke: bool,
    stop_channels: impl FnOnce(),
) {
    state.opencode_native.stop_outbox();
    let st_reg = state.sse_registry.clone();
    let st_store = state.store.clone();
    stop_server_core(
        handle,
        revoke,
        move || {
            st_reg.disconnect_all();
        },
        move || {
            let _ = st_store.revoke_all_gated(); // 吊销失败仅忽略，不阻断停机
        },
        stop_channels,
        // M4 T3：电源锁随远程关闭释放（caffeinate kill / 执行状态清除 + 磁盘代设还原）
        power::release,
    );
    // Codex Desktop IPC：停掉 hub 调度循环（不订阅/不调度未派发项）。已派发任务
    // （IPC 在途 RPC / detached 兜底回合）不取消——留至落账或 unknown。
    state.codex_control.stop();
    // 任务 8 / R2：OpenCode 原生交互——停远程 = **可恢复的 pause**，不是永久 shutdown。
    // 取消旧上游、关闭旧 watch、作废旧凭据；动作账本、路由归属、设备都留在共享存储，
    // 重开/热重启后 view/watch 重新发现即可恢复（旧在途投影由 hub 的代际检查拦住）。
    state.opencode_native.pause();
    // H09/H12：控制台网关随远程关闭一并停止——否则其会话与上游凭据会脱离
    // 设备授权生命周期继续存活（撤权/关远程后仍可访问）。
    crate::remote::console_lifecycle::revoke_console_access();
}

/// 停止远程服务（通用停机）：revoke 按调用方语义 + 对外通道全停（M5 A5 双隧道
/// stop_all + §C1 tailscale::stop_all——修复轮 1 Finding 2①）
fn stop_server(revoke: bool) {
    let handle = SERVER_HANDLE.lock().unwrap().take();
    stop_server_with(STATE.as_ref(), handle, revoke, || {
        tunnel::stop_all();
        tailscale::stop_all();
    });
}

/// 显性关闭远程的停止路径（remote_toggle(false) 专用）：停止监听 + 隧道全停 +
/// 放电源——**不吊销设备**（2026-09-18 用户裁决修订：吊销触发器收敛为「重置设备」
/// 与「修改访问密码」两个显式动作；开关切换只是停/起服务，重开后已配对设备凭
/// cookie 自动恢复，无需重输密码）。命名函数而非内联闭包：吊销矩阵的每个调用点
/// 在代码里可点名审阅（历史锚点：旧实现误接 revoke=true 曾是裁决内行为，裁决
/// 修订后误接回 true 会让「开关切换掉线」复活——评审时对照本矩阵逐行核对）
fn stop_server_explicit_close() {
    stop_server(false);
    // T7.1 C2b：远程关闭 = 断开唯一控制 Hub（推进代际、关 relay/计时器）。
    // C4：关闭后由 `remote_toggle` 唤醒 worker；它现查 remote.enabled=false 即放弃，
    // 不连接；重新开启远程时才允许按 auto 意图自动恢复。
    disconnect_zcode_hub();
}

/// 热重启的停止路径（restart_listener 专用；M5 A4 遗留命名化——原为 restart_listener
/// 内联闭包 `|| stop_server(false)`）：只停监听——不吊销（设备与 cookie 全保留）
/// 且**不停隧道**（见 stop_server_core 矩阵「热重启」行）。
/// **变异锚点**：误接成 `stop_server(true)` → server.rs
/// hot_restart_without_revoke_keeps_device_cookie_valid 必红；误塞隧道停止（如
/// `tunnel::stop_all`）→ lan 开关弹掉 quick 隧道换址（通道开关独立语义破坏）
fn stop_server_hot_restart() {
    let handle = SERVER_HANDLE.lock().unwrap().take();
    stop_server_with(STATE.as_ref(), handle, false, || {});
}

/// 热重启内核（可测核心）：仅运行中才有「重启」语义——未运行空转（下次
/// remote_toggle(true) / restore_on_launch 自然按新设置启动）；运行中先停
/// （不吊销）再按当前设置重启。start 失败时旧监听已停：保持停机 + Err 原样上抛
/// （口径裁决见 restart_listener 注释）
fn restart_listener_core(
    live: bool,
    stop: impl FnOnce(),
    start: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    if !live {
        return Ok(());
    }
    stop();
    start()
}

/// 改绑定/改端口自动热重启（M5 A4，不吊销）：远程开启状态下，停监听（设备记录与
/// cookie 全保留、**隧道不受扰**）→ 按当前设置重新监听，用户无感、不掉线。
/// 复用既有 stop/start 监听代码路径（stop_server_hot_restart + start_server），
/// 无并行实现。**通用原语**：A5 的 remote_toggle_channel（chan_lan 派生 bind）在其上
/// 接线；不拦通用 set_setting——旧 remote.bind 键已废弃（生产不读），改绑定 = 局域网
/// 开关（前端 A6 收口）。
/// **失败口径（二选一已裁决：保持停机 + 错误上抛，不回落旧 bind/port）**：
/// 回落会让「实际监听地址」与「设置页展示」背离——显示已收窄（如 127.0.0.1）实际
/// 仍对外（或反之）属状态撒谎；且 enabled SSOT 与现实的背离正是 status_enabled
/// 句柄校准 + start 自愈既有机制覆盖的场景，用户解除端口占用后重开一次即恢复。
pub fn restart_listener() -> Result<(), String> {
    // 短锁：只取存活快照立即释放（与 remote_status / remote_toggle_channel 同型）
    let live = handle_is_live(&SERVER_HANDLE.lock().unwrap());
    restart_listener_core(live, stop_server_hot_restart, start_server)
}

/// 逐通道恢复内核（可测核心，M5 A5；§C1 追加 tailscale）：只对开着的对外通道 ensure
/// （lan 的监听恢复由 start_server 承担，不在此列；「本机」不是通道，无动作可言）
fn restore_tunnels_core(flags: ChannelFlags, mut ensure: impl FnMut(ChannelKind)) {
    if flags.quick {
        ensure(ChannelKind::Quick);
    }
    if flags.named {
        ensure(ChannelKind::Named);
    }
    if flags.tailscale {
        ensure(ChannelKind::Tailscale);
    }
}

/// 恢复开着的对外通道（总开关 spawn 路径 / remote_toggle(true) 的单点；通道开关
/// remote_toggle_channel 不经此——它直连各通道单点启停）。
/// 读通道 KV（含惰性迁移），逐通道 ensure（隧道幂等：已存活句柄短路；tailscale
/// 由 DESIRED 期望态 + CLI 幂等开通保证重入无害）
fn restore_enabled_tunnels(port: u16) {
    let flags = read_channels();
    restore_tunnels_core(flags, |k| {
        restore_one_channel(k, port, tailscale::start_channel)
    });
}

/// 恢复单通道（可测内核，B-M2）：隧道两路直连既有单点（失败语义由 tunnel.rs 自管），
/// **tailscale 失败必须写快照**——旧实现 `let _ = tailscale::start_channel(port)` 把守卫
/// 拒绝 / CLI 失败吞掉：开机后卡面只显示「尚未生效」，用户看不出是外来配置占用还是没装
/// CLI，与开关路径（[`remote_toggle_channel`] 的 ts 臂）口径不一致
fn restore_one_channel(
    k: ChannelKind,
    port: u16,
    ts_start: impl FnOnce(u16) -> Result<(), String>,
) {
    match k {
        ChannelKind::Tailscale => {
            if let Err(e) = ts_start(port) {
                record_ts_failure(e);
            }
        }
        _ => tunnel::start_channel(k.as_str(), port),
    }
}

/// tailscale 启停失败写快照（**开关路径与启动恢复的唯一实现**，B-M2）：running 撤下 +
/// error 上墙，卡面据此显示「外来配置占用」/「CLI 失败」等真实原因，而不是笼统的
/// 「尚未生效」。本地宣称的收口由 tailscale::stop_inner / start 入口负责，这里只补错误
fn record_ts_failure(e: String) {
    log::warn!("tailscale 通道启停失败: {e}");
    tailscale::set_ts_snapshot(|c| {
        c.running = false;
        c.error = Some(e);
    });
}

/// 开关内核（可测核心，SSOT 写入与启停以闭包注入）：写 enabled SSOT → 启/停服务器。
/// 开启分支 start 失败时**回滚 SSOT 为 false** 再传 Err：若不回滚，DB 里 enabled 残留
/// true 而服务器实际没起（典型：TLS 安全门拒绝 / 端口被占），重进设置页开关显示 ON
/// 而无人监听——Task 8 验收场景「TLS 门」的状态撒谎。remote_status 的句柄校准只是
/// 展示层兜底，SSOT 本身必须与现实一致。
///
/// `wake`（C4）：开关**成功**后唤醒同一 ZCode Hub 的自动连接 worker；开启时它会按
/// 现查的 auto 意图/授权/链接尝试一次连接，关闭时 worker 现查 `remote.enabled=false`
/// 直接放弃（不连接）。启动失败不得唤醒。
fn toggle_core(
    enabled: bool,
    // FnMut：开启失败时会被调用两次（写 true + 回滚写 false）
    mut set_enabled: impl FnMut(bool),
    start: impl FnOnce() -> Result<(), String>,
    stop: impl FnOnce(),
    wake: impl FnOnce(),
) -> Result<(), String> {
    if enabled {
        set_enabled(true);
        if let Err(e) = start() {
            // 回滚：启动失败不得让 SSOT 残留 true（见函数注释）
            set_enabled(false);
            return Err(e);
        }
        wake();
        Ok(())
    } else {
        set_enabled(false);
        stop();
        wake();
        Ok(())
    }
}

/// C4：唤醒同一 Hub 的自动连接 worker（未装配 = no-op，不新建 Hub/不改通道规则）。
fn wake_zcode_hub_auto_connect() {
    if let Some(hub) = STATE.zcode_hub() {
        hub.wake_auto_connect();
        if let Some(queue) = hub.queue_service() {
            queue.wake_all();
        }
    }
}

/// 队列事件监听（启动后由 `start_zcode_auto_connect_after_restore` 拉起）。
pub(crate) async fn run_queue_listener(
    listener: std::sync::Arc<
        crate::services::zcode_control::local_queue::service::ZcodeQueueService,
    >,
    mut events: tokio::sync::broadcast::Receiver<
        crate::services::zcode_control::types::ControlEvent,
    >,
    initial_paired: bool,
) {
    use crate::services::zcode_control::types::ControlEventKind;
    if initial_paired {
        let activation = listener.clone();
        tokio::spawn(async move {
            activation.on_connected().await;
        });
    }
    loop {
        tokio::select! {
            _ = listener.wait_shutdown() => break,
            event = events.recv() => match event {
                Ok(event) => {
                    if event.kind == ControlEventKind::Session {
                        if let Ok(view) = serde_json::from_value(event.data) { listener.on_session(&view); }
                    } else if event.kind == ControlEventKind::Connection && event.data.get("state").and_then(serde_json::Value::as_str) == Some("paired") { let activation = listener.clone(); tokio::spawn(async move { activation.on_connected().await; }); } else if event.kind != ControlEventKind::LocalQueue { listener.wake_all(); }
                },
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => listener.wake_all(),
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    }
}

/// C4 启动接线（非阻塞）：安装本地队列/恢复队列，然后启动自动连接 worker。
///
/// **不再在启动时无条件读系统保险箱**：凭据恢复由 worker 在
/// 「远程总开关 + 用户自动连接意图 + 已保存官方链接」gate 全部通过后执行；
/// gate 未过时停在 `needs_auth`/`needs_config`，零 Keychain 读取、零连接、零 OAuth。
/// 用户显式 connect 仍可随时触发恢复。
pub(crate) fn start_zcode_auto_connect_after_restore(
    hub: std::sync::Arc<crate::services::zcode_control::ZcodeHub>,
) {
    tauri::async_runtime::spawn(async move {
        let (queue, first) = hub.install_queue();
        if first {
            queue.start_cleanup();
        }
        // 凭据恢复延迟到 auto-connect worker 的 gate 之后（已保存链接 + 远程开启）；
        // 启动时不再无条件读系统保险箱。
        if first {
            let events = hub.subscribe();
            if queue.recover().await.is_ok() {
                queue.start();
                let initial_paired = hub.connection().state
                    == crate::services::zcode_control::types::ConnectionState::Paired;
                tauri::async_runtime::spawn(run_queue_listener(
                    queue.clone(),
                    events,
                    initial_paired,
                ));
            } else {
                log::warn!("zcode local queue recovery failed; dispatch remains stopped");
            }
        }
        hub.start_auto_connect();
    });
}

/// 生产总开关内核（`remote_toggle` 的唯一调用点，可测包装）：成功启停后唤醒
/// **同一** ZCode Hub 的自动连接 worker。唤醒闭包是生产实参
/// [`wake_zcode_hub_auto_connect`]（不是 `|| {}`），由
/// `production_toggle_wakes_state_hub` 经 STATE 槽做可证伪验证。
fn toggle_remote_and_wake(
    enabled: bool,
    set_enabled: impl FnMut(bool),
    start: impl FnOnce() -> Result<(), String>,
    stop: impl FnOnce(),
) -> Result<(), String> {
    toggle_core(
        enabled,
        set_enabled,
        start,
        stop,
        wake_zcode_hub_auto_connect,
    )
}

#[cfg(windows)]
const WINDOWS_UIA_TOGGLE_DISABLED: &str =
    "UIA_CANDIDATE_TOGGLE_DISABLED: The Windows UIA listener is managed by the candidate process. Exit the candidate to stop it.";

/// 候选分流不能以监听存活为门，否则启动中或监听退出后会误入日用服务。
#[cfg(windows)]
fn windows_uia_candidate_mode() -> bool {
    codex_uia_scope::blocks_attachment_upload()
}

/// 开关远程接入（前端设置页 invoke）：写设置 SSOT 后启停服务器（失败回滚见 toggle_core）。
/// M5 A4 吊销收窄：关闭走 stop_server_explicit_close（停服务 + 隧道全停，不吊销——2026-09-18 裁决）；开启分支
/// 不 stop。M5 A5 总开关恢复逻辑：开启成功 → 按各通道 KV 恢复隧道 + PIN 自动生成
/// （关闭 = 全停，重开按各卡状态恢复——用户裁决）
#[tauri::command]
pub fn remote_toggle(enabled: bool) -> Result<(), String> {
    // UIA 候选与原生队列候选各自独立判断：前者与 NQ 家族无关（UIA 作用域
    // 在普通构建里也存在），后者只在 NQ 家族编入时才有代码可询。
    #[cfg(windows)]
    if windows_uia_candidate_mode() {
        return Err(WINDOWS_UIA_TOGGLE_DISABLED.into());
    }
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
    if codex_native_queue::candidate_enabled() {
        return Err(WINDOWS_UIA_TOGGLE_DISABLED.into());
    }
    toggle_remote_and_wake(
        enabled,
        |v| {
            crate::database::dao::settings::set_setting(
                KEY_ENABLED,
                if v { "true" } else { "false" },
            )
        },
        start_server,
        stop_server_explicit_close,
    )?;
    if enabled {
        // 恢复开着的隧道（幂等：start_server spawn 闭包已恢复过一轮，重入切换时
        // 此处兜底——已存活句柄短路）。lan 的监听已由 start_server 按派生 bind 起，
        // 无需额外动作
        let (_, port) = bind_and_port().unwrap_or(("127.0.0.1".into(), DEFAULT_PORT));
        restore_enabled_tunnels(port);
        // PIN 自动生成：未设置才生成写入；已有 PIN 不覆盖（随 remote_status.pin 返回）
        if ensure_pin_auto() {
            events::audit("pin_autogenerated", "master=true");
        }
    }
    // M4 T1c：成功后广播状态变更（Task 8 的 useRemoteEvents 监听 → 状态页即时刷新）
    events::emit_ui("remote-changed", serde_json::json!({ "enabled": enabled }));
    Ok(())
}

/// enabled 展示校准内核（纯函数）：DB 声明开启**且**服务器句柄存活才算启用。
/// 动机（SSOT 与现实校准）：DB enabled=true 只代表用户意图——若启动失败残留或任务
/// 自退后未自愈，实际无人监听，展示必须以现实为准。正常态不受影响：start_server
/// 成功后句柄是长驻 serve 任务（is_finished=false），必然存活
fn status_enabled(db_enabled: bool, handle_alive: bool) -> bool {
    db_enabled && handle_alive
}

/// Windows 候选只发布自己的 LAN 监听和配对信息，不读常规通道配置或隧道快照。
#[cfg(any(windows, test))]
fn windows_uia_candidate_status_payload(
    listening_port: Option<u16>,
    lan_ips: impl FnOnce() -> Vec<String>,
    pairing_settings: impl FnOnce() -> (usize, Option<String>),
) -> serde_json::Value {
    let live = listening_port.is_some();
    let flags = ChannelFlags {
        lan: live,
        ..ChannelFlags::default()
    };
    let lan = listening_port.map_or_else(Vec::new, |port| lan_urls_for("0.0.0.0", lan_ips(), port));
    let (max_devices, pin) = if live {
        pairing_settings()
    } else {
        (max_devices_from(None), None)
    };
    let mut channels = channels_payload(
        live,
        flags,
        listening_port.unwrap_or(0),
        lan,
        &tunnel::TunnelStatus::default(),
        &tunnel::ChannelStatus::default(),
        tailscale::Reachability::Unverified,
    );
    if !live {
        // 仍保留前端要求的 string 形状，但绝不把占位端口发布成配对地址。
        channels["local"]["address"] = serde_json::json!("");
    }
    serde_json::json!({
        "enabled": live,
        "toggleDisabled": true,
        "maxDevices": max_devices,
        "channels": channels,
        "pin": pin,
    })
}

/// 设置页状态展示：enabled / maxDevices / channels（四通道状态）/ pin / host 载荷。
/// M3 Task 1 追加 host（P8a 版本 + P8b 本机名 + P8d enabledTools 数据源）
/// M5 A5 追加 channels（四通道状态）+ pin（当前访问密码）；
/// M5 A8 回归裁决：M3 起的 legacy 键（bind/port/url/lanUrls/channel/tunnelUrl/
/// tunnelError/addresses）经逐键 grep 确认前端零消费（设置页 A6 起唯一数据源是
/// channels），随本任务删除——地址载荷只保留 channels 一条通路，不再双轨漂移
#[tauri::command]
pub fn remote_status() -> serde_json::Value {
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
    if codex_native_queue::candidate_enabled() {
        return windows_uia_candidate_status_payload(
            server::windows_native_queue_candidate_listening_port(),
            local_lan_ips,
            || (max_devices_from_kv(), pin::get_pin()),
        );
    }
    #[cfg(windows)]
    if windows_uia_candidate_mode() {
        return windows_uia_candidate_status_payload(
            server::windows_uia_candidate_listening_port(),
            local_lan_ips,
            // 与候选 HTTP /pair/pin 同进程同库；启动守卫在监听前已核验、初始化隔离根。
            || (max_devices_from_kv(), pin::get_pin()),
        );
    }
    // 展示层：派生 bind + 设置端口（派生值恒合法，unwrap_or 仅端口解析的兜底口径）
    let (bind, port) = bind_and_port().unwrap_or_else(|e| {
        log::warn!("remote_status: 设置里的绑定地址非法，按默认展示: {e}");
        ("127.0.0.1".to_string(), DEFAULT_PORT)
    });
    let db_enabled = crate::database::dao::settings::get_setting(KEY_ENABLED)
        .map(|v| v == "true")
        .unwrap_or(false);
    // 短锁：只取 SERVER_HANDLE 的存活快照立即释放，锁内不碰 DB / pairing（不新增嵌套锁序）
    let handle_alive = handle_is_live(&SERVER_HANDLE.lock().unwrap());
    let enabled = status_enabled(db_enabled, handle_alive);
    // LAN 枚举：喂 channels.lan.addresses（完整可直达 URL 列表）
    let candidates = local_lan_candidates();
    let ips: Vec<String> = candidates.iter().map(|(ip, _)| ip.clone()).collect();
    let lan = lan_urls_for(&bind, ips, port);
    // host 载荷薄装配：可测内核 host_payload（见下），此处只注入真实依赖
    // （空串/空白设置由 display_host_name 内部过滤，见其注释）
    let mut st = host_payload(
        || crate::database::dao::settings::get_setting(KEY_HOST_NAME),
        crate::database::dao::agent_tool::enabled_tool_ids,
        installed_create_tools,
        boot_id(),
    );
    // 原 status 键并入同一返回值（消费方：设置页 RemoteSection + 移动端 /host 直调）
    st["enabled"] = serde_json::json!(enabled);
    // 设备上限（线稿「已接入设备 N / 上限」徽标；KV 可改，未设置默认 10——决策 #17）
    st["maxDevices"] = serde_json::json!(max_devices_from_kv());
    // H3/H4：无头注入总开关 + watchdog 超时 + 并发上限（设置页初值 + 移动端置灰判据；
    // A1 起缺键 = 默认开 / 600000ms / 2）。经可测缝 apply_headless_status
    //（与门同一条读取路径）
    pairing::DeviceStore::global().with(|c| apply_headless_status(&mut st, c));
    // #172/T8：兼容发送（实验）开关 + 「读链已取证」前置判据（设置页置灰的唯一数据源；
    // A1 起缺键 = 默认开；资格字段仍独立为 false）。判定走**只读**路径（账本 +
    // endpoint 解析），不装配控制面、不跑 schema 探针——设置页读一次状态不该有副作用。
    {
        let store = pairing::DeviceStore::global();
        let eligible = codex_ipc::read_chain_verified(&store);
        store.with(|c| apply_compat_send_status(&mut st, c, eligible));
    }
    // S1：自动适配（新设置）设置真值 + 显式标记（设置页初值；完整适配状态 DTO 走
    // `codex_adapt_status` 命令——remote_status 轮询热路径不装配 hub 运行态）。
    pairing::DeviceStore::global().with(|c| apply_codex_auto_adapt_status(&mut st, c));
    // M2：Windows Codex App 纯文本路由的两个**正交**偏好（native 开 / compat 关）。
    // 只投影偏好与「是否显式写过」——**不装配任何路由判定**（路由由 GET/POST 按需
    // 证据算出）。读取不可证时只给 `settingsUnavailable` 标记，不伪造缺省偏好。
    pairing::DeviceStore::global().with(|c| apply_windows_codex_text_status(&mut st, c));
    // M5 A5：通道开关（read_channels 含惰性迁移）+ 隧道双通道快照 + tailscale 快照
    let chans = read_channels();
    let tun = tunnel::snapshot();
    tailscale::observe_port(port);
    let ts = tailscale::ts_snapshot();
    // M5 A5：通道状态（形状契约见 channels_payload 注释）+ 当前访问密码
    // （gate 已保证本载荷只被本机/已过闸前端读到——pin 展示给设置页与看板持有者）
    // Task 7 §C3：第 7 参 = tailscale 校验态（地址三门的第三道门数据源）
    let mut ch = channels_payload(
        enabled,
        chans,
        port,
        lan,
        &tun,
        &ts,
        tailscale::reachability(),
    );
    // Named 通道的公网可用态由独立只读快照提供；remote_status 每 3 秒轮询时不做网络探测。
    let named_probe = named::probe();
    ch["named"]["connected"] = serde_json::json!(named_probe.connected);
    ch["named"]["configKey"] = serde_json::json!(named_probe.config_key);
    ch["named"]["reach"] = serde_json::to_value(&named_probe.reach)
        .unwrap_or_else(|_| serde_json::json!({ "state": "unverified" }));
    ch["named"]["waiting"] = named_probe.waiting.clone();
    ch["named"]["address"] = named::available_address(&named_probe)
        .map_or(serde_json::Value::Null, serde_json::Value::String);
    // 只读内存快照：配置变更即使没有改变运行/可达性枚举，也能通知向导重探。
    ch["tailscale"]["configKey"] = serde_json::json!(tailscale::config_key_snapshot());
    // 与 named 同形状提供 Tailscale 连续等待起点；通道关闭时必须为 null。
    ch["tailscale"]["waiting"] = if chans.tailscale {
        tailscale::waiting_status()
    } else {
        serde_json::Value::Null
    };
    // M5 P2-c：命名地址记忆/手填透出（named 卡片显示优先级：解析地址 > 手填 > 上次）
    ch["named"]["lastAddr"] = serde_json::json!(named_last_addr());
    st["channels"] = ch;
    st["pin"] = serde_json::json!(pin::get_pin());
    st
}

/// 三终端语言自适应（C-3，2026-10-22）：前端推送桌面当前语言（启动 i18n 初始化
/// 完成后 + 每次切换触发，与托盘重建同路）。Rust **只存不判**：值集只认
/// `"zh"` / `"en"`（C-1），其余一律 Err 拒收——绝不在此猜测归流；写入目标是
/// STATE 单例的内存源（`/host` 的 C-4 下发同源读取）。
#[tauri::command]
pub fn set_desktop_language(language: String) -> Result<(), String> {
    match language::UiLanguage::parse(&language) {
        Some(lang) => {
            STATE.desktop_language.set(lang);
            Ok(())
        }
        None => Err(format!(
            // 拒收信息面向开发者（前端 console.error），走英文原文——错误码需配
            // zh/en locale 双键（src/i18n/** 不在本任务可改范围），裸中文串会触发
            // 错误码迁移棘轮（mod.rs 基线 0）
            "set_desktop_language: invalid language value {language:?} (expect \"zh\" or \"en\")"
        )),
    }
}

/// 快照聚合的「首个可用隧道看板地址」（纯函数，quick 优先）：错误通道不宣称——
/// 旧单通道口径 `url.filter(error.is_none())` 的双通道推广。legacy 单地址消费方
/// （托盘 / addresses 表 / tunnelUrl 键）共用；新消费方请直接读 channels 载荷
fn first_available_tunnel_url(tun: &tunnel::TunnelStatus) -> Option<String> {
    tun.quick
        .url
        .clone()
        .filter(|_| tun.quick.error.is_none())
        .or_else(|| tun.named.url.clone().filter(|_| tun.named.error.is_none()))
}

/// 通道状态载荷内核（纯函数，M5 A5；§C1 追加 tailscale 段。A6 设置页卡片与 A7 移动端
/// 消费**同一形状**——本注释即契约）：
/// ```json
/// {
///   "local": { "running": bool, "address": "http://127.0.0.1:{port}/m" },
///   "lan":   { "enabled": bool, "running": bool, "addresses": ["http://{ip}:{port}/m", ...] },
///   "quick": { "enabled": bool, "running": bool, "address": str|null, "error": str|null },
///   "named": { "enabled": bool, "running": bool, "address": str|null, "error": str|null },
///   "tailscale": { "enabled": bool, "running": bool, "address": str|null, "error": str|null,
///                  "reach": { "state": "unverified"|"verifying"|"verified"
///                                    |"record_pending"（另带 republish: bool）
///                                    |"recovering"|"failed"（另带 reason: str） } }
/// }
/// ```
/// enabled = 通道 KV 开关；running = 运行态（local/lan 随监听存活，隧道随句柄存活，
/// tailscale 随轮询现算）；通道 address = 看板完整地址（**错误态或已停不宣称 → null**；
/// 已停门 = 评审 Minor 3 收口：stderr 在途行可落在 stop_channel 快照复位之后，留下
/// url=Some/running=false 的毫秒级陈旧快照，payload 侧以 running 为门保证已停通道绝不
/// 宣称地址——窗口取舍见 tunnel.rs stderr 摄取点注释）；error = 该通道终态错误。
/// lan.addresses 沿 lan_urls_for 口径（仅 0.0.0.0 非空，完整可直达 URL）。
/// （Task 7 §C3）tailscale 段追加 `reach`（可达性态序列化，共**六个**变体：
/// `unverified` / `verifying` / `verified` / `record_pending`{republish} / `recovering` /
/// `failed`{reason}——不再写死数字，避免与枚举漂移），且地址门从双门扩为
/// **三门**：`running && error.is_none() && reach == Verified` 才宣称地址；未验证/在验时
/// 快照本身干净**且本通道已启用**（M-3：未启用/从未配置不得对外宣称"正在生效"）则
/// error = 带预期时长的「记录尚未发布」口径（W-B 分档：首开 5–6 分钟 / 重开 30 秒～1 分钟 /
/// 开机恢复另有「后端重连 1–2 分钟」口径）
/// （[`tailscale::RECORD_PENDING_HINT`]，实测记录发布要 5–6 分钟），Failed 的 reason
/// 直接透出。**I3（2026-10-07 评审）**：`reach` 本身也过 `enabled` 门——未启用一律
/// `{"state":"unverified"}`（否则竞态窗口能把 `recovering` 写进一个刚被关掉的通道，
/// 前端相位机只看 `reach.state` ⇒ 卡面落「恢复中……无需任何操作」）。
/// 其余通道不收校验态——**通道无关（宪法原则 2）**
fn channels_payload(
    listener_alive: bool,
    flags: ChannelFlags,
    port: u16,
    lan_addresses: Vec<String>,
    tun: &tunnel::TunnelStatus,
    ts: &tunnel::ChannelStatus,
    reach: tailscale::Reachability,
) -> serde_json::Value {
    let chan = |c: &tunnel::ChannelStatus, enabled: bool| {
        serde_json::json!({
            "enabled": enabled,
            "running": c.running,
            // 地址双门（error ∧ running）：A6 消费契约——已停通道绝不宣称地址
            "address": c.url.clone().filter(|_| c.error.is_none() && c.running),
            "error": c.error.clone(),
        })
    };
    // tailscale 地址第三道门（§C3）：校验态 Verified 才算可用；未验证/在验/恢复中/
    // 校验失败一律撤下地址，快照本身干净时**如实报成因**（绝不谎报可用）：
    // - 未验证 / 在验 = 「记录尚未发布」这一**正常现象**的窗口（实测首开 5–6 分钟）→
    //   用带预期时长的口径（RECORD_PENDING_HINT），用户才知道"连不上"是正常的；
    // - Recovering = **开机恢复窗口**（W-A 实测：后端重连 1–2 分钟，DNS 记录不撤销、
    //   成因不是域名发布）→ 单独口径（RECOVERING_HINT）——既不能报成故障，
    //   也不能说是"域名生效中"（那句会把 1–2 分钟误报成 5 分钟、还指错成因）；
    // - Failed = 具体故障（拦截页 / 连不通 / DoH 全不可用）→ 直接透出 reason，
    //   一句笼统的「尚未生效」会把可排查的原因抹掉。
    let mut ts_val = chan(ts, flags.tailscale);
    match &reach {
        tailscale::Reachability::Verified => {}
        tailscale::Reachability::Failed { reason } => {
            ts_val["address"] = serde_json::Value::Null;
            if ts_val["error"].is_null() {
                ts_val["error"] = serde_json::json!(reason);
            }
        }
        tailscale::Reachability::Recovering => {
            ts_val["address"] = serde_json::Value::Null;
            // M-3 同款门：只有**开着本通道**时才对外宣称"正在恢复"（未启用/从未配置
            // 不该出现"后端重连中"这种话）
            if flags.tailscale && ts_val["error"].is_null() {
                ts_val["error"] = serde_json::json!(tailscale::RECOVERING_HINT);
            }
        }
        tailscale::Reachability::RecordPending { republish } => {
            ts_val["address"] = serde_json::Value::Null;
            // W-B 分档：重开档（本进程执行过 funnel reset）与首开档**两句话不同**
            // （实测 30–49 秒 vs 5–6 分钟）；门同 M-3——未启用不得对外宣称"发布中"
            if flags.tailscale && ts_val["error"].is_null() {
                ts_val["error"] = serde_json::json!(tailscale::record_pending_hint(*republish));
            }
        }
        tailscale::Reachability::Unverified | tailscale::Reachability::Verifying => {
            ts_val["address"] = serde_json::Value::Null;
            // M-3：只有**开着本通道**时才说「记录尚未发布…」。未启用 / 从未配置（默认态就是
            // Unverified）写这条 error 是**对外契约载荷的谎报**——桌面 UI 恰好被相位机挡掉
            // 看不见，但移动端等任何别的消费者会读到「正在生效（通常 5 分钟）」；
            // 形状契约测试此前只覆盖 Verified 夹具，故这条漏网。
            // **W-B 边界（如实登记）**：还没跑过校验（Unverified）时档位无从判定，只能给
            // 首开档（那句自带"此前开通过 1 分钟内"的下界）；档位要等第一轮校验给出
            // （≤1 个轮询窗，实测 5s 量级）——见 reach::record_pending_hint。
            if flags.tailscale && ts_val["error"].is_null() {
                ts_val["error"] = serde_json::json!(tailscale::RECORD_PENDING_HINT);
            }
        }
    }
    // **I3（2026-10-07 评审）**：`reach` 与 error **同门**——只有 `flags.tailscale`
    // （载荷 `enabled`）为真时才透出全局校验态，未启用一律写 `unverified`。
    // 旧实现无条件写出 `reach`，于是「用户刚关掉通道」的竞态窗口可以把 `recovering`
    // 写进一个已关闭的通道：载荷 `enabled=false ∧ error=null ∧ reach=recovering` ⇒
    // 前端相位机只看 `reach.state` ⇒ 卡面落「状态五·恢复中」并说「配置与地址都不会变，
    // 无需任何操作」——**而通道是他刚关掉的**。未启用写 unverified 是默认态：
    // 不宣称任何"正在生效/正在恢复"的语义（与上面 M-3 对 error 的门同源）。
    ts_val["reach"] = if flags.tailscale {
        serde_json::to_value(&reach)
            .unwrap_or_else(|_| serde_json::json!({ "state": "unverified" }))
    } else {
        serde_json::json!({ "state": "unverified" })
    };
    serde_json::json!({
        "local": {
            "running": listener_alive,
            "address": format!("http://127.0.0.1:{port}/m"),
        },
        "lan": {
            "enabled": flags.lan,
            "running": listener_alive && flags.lan,
            "addresses": lan_addresses,
        },
        "quick": chan(&tun.quick, flags.quick),
        "named": chan(&tun.named, flags.named),
        "tailscale": ts_val,
    })
}

/// 本机展示名（纯函数，注入缝：sysinfo 以闭包注入便于测试）：
/// DB 设置（Some 且**非空白**，配置损坏的空串不得顶替真实主机名）
/// > sysinfo 探测 > "兔维斯" 品牌兜底——双机双子域辨识（P8b）
fn display_host_name(saved: Option<String>, sysinfo: impl FnOnce() -> Option<String>) -> String {
    saved
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .or_else(sysinfo)
        .unwrap_or_else(|| "Tuvis".into())
}

/// 编译目标平台标识（P8）：固定三值，供移动端按平台给提示/图标
fn platform_id() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    }
}

/// host 载荷内核（纯装配，外部依赖全部注入，零 DB 接触可单测）：
///   host: { name, platform, version } + enabledTools（P8d chips 过滤数据源，Task 3 消费）。
/// 返回 serde_json Value 便于 remote_status 原地并入其余 status 键
/// 兔维斯 进程生命周期标识（每次启动重新生成，进程内恒定）：移动端「随进程
/// 消失」的客户端态（消息书签）持久化时打上此标识——兔维斯 重启后客户端读到
/// 不同的 bootId 即自行清空，页面刷新（同一进程）则原样恢复
static BOOT_ID: Lazy<String> = Lazy::new(|| {
    let mut b = [0u8; 8];
    rand::fill(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
});

/// 进程生命周期标识（host 载荷下发；只读借用避免克隆）
fn boot_id() -> &'static str {
    &BOOT_ID
}

fn host_payload(
    saved_name: impl FnOnce() -> Option<String>,
    enabled_tools: impl FnOnce() -> Vec<String>,
    installed_tools: impl FnOnce() -> Vec<String>,
    boot_id: &str,
) -> serde_json::Value {
    let name = display_host_name(saved_name(), sysinfo::System::host_name);
    serde_json::json!({
        // P8a+P8b：品牌版本号 + 本机名称（双机双子域辨识）
        "host": {
            "name": name,
            "platform": platform_id(),
            "version": env!("CARGO_PKG_VERSION"),
            // 进程生命周期标识（书签修复）：移动端「随进程消失」的客户端态
            // （消息书签）据此区分同一进程与「兔维斯 已重启」——重启即清空
            "bootId": boot_id,
        },
        "enabledTools": enabled_tools(),
        // 安装探测（P1-9 补实现，2026-10-03 用户裁决）：spec §2「未安装/未启用置灰
        // （数据源 = enabledTools ∩ 安装探测）」的前端数据源；探测单点 =
        // inject::create::tool_installed（与 session-create 工具门第三道同源）
        "installedTools": installed_tools(),
    })
}

/// /m/api/v1/host 移动端装配（api.rs handler 直调）：host 部分与 remote_status 同源
/// （P8 数据同源红线：禁止复制聚合逻辑），状态键（enabled/bind/…）移动端不需要，不返回
fn host_info() -> serde_json::Value {
    host_payload(
        || crate::database::dao::settings::get_setting(KEY_HOST_NAME),
        crate::database::dao::agent_tool::enabled_tool_ids,
        installed_create_tools,
        boot_id(),
    )
}

/// 新建会话四家的安装探测结果（P1-9 补实现；探测单点 tool_installed 与
/// session-create 工具门第三道同源——两道门不会漂移出不同答案）
fn installed_create_tools() -> Vec<String> {
    crate::inject::create::CREATE_TOOLS
        .iter()
        .filter(|t| crate::inject::create::tool_installed(t))
        .map(|t| t.to_string())
        .collect()
}

// ============================================================
// 设备花名册命令（桌面面板数据源与操作入口；M5 A3 起配对仅 /pair/pin，
// 审批/直通命令已随密码制下线）
// ============================================================

/// 设备花名册装配内核（可测核心，连接与 SSE 注册表判定注入）：DB 有效行（revoked=0，
/// 按 first_paired_at 序）→ 前端载荷。**与远程开关态无关**——关闭远程只停对外服务，
/// 花名册（吊销/重命名管理入口）不随停服清空（Mac 报告七-6「关闭期间面板 0/10 而
/// DB 9 行」的根因在前端关闭态清表，后端口径本就恒为 DB）；online = is_online
///（SSE 注册 ∨ 30s 过闸），关闭态注册表空、无人过闸 → 全行离线即真实状态
fn roster_payload(
    conn: &rusqlite::Connection,
    registry_has: impl Fn(&str) -> bool,
    now: i64,
) -> Vec<serde_json::Value> {
    let rows: Vec<(String, String, String, i64, i64, i64)> = conn
        .prepare("SELECT id, name, via, first_paired_at, last_seen_at, revoked FROM remote_devices ORDER BY first_paired_at")
        // Rows 借用局部 Statement——必须在闭包内收集为 owned 值（E0515）
        .and_then(|mut s| {
            let rows: Vec<(String, String, String, i64, i64, i64)> = s
                .query_map([], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
                })?
                .filter_map(Result::ok)
                .collect();
            Ok(rows)
        })
        .unwrap_or_default();
    rows.iter()
        .filter(|(_, _, _, _, _, revoked)| *revoked == 0)
        .map(|(id, name, via, paired, seen, _)| {
            serde_json::json!({
                "id": id, "name": name, "via": via, "firstPairedAt": paired,
                "lastSeenAt": seen, "online": is_online(registry_has(id), *seen, now),
            })
        })
        .collect()
}

/// 设备花名册（桌面面板数据源与操作入口；M5 A3 起配对仅 /pair/pin，
/// 审批/直通命令已随密码制下线）。装配走 roster_payload 内核——与远程开关态
/// 无关，关闭远程时面板仍列出已配对设备（Mac 报告七-6 定案）。
/// 在线口径 = SSE 注册表 ∨ 30s 过闸；name 直出——配对落库即带设备名。
/// M5 A8：载荷带出 via（配对时刻接入通道，A1 落库列）——桌面花名册 via 徽标数据源
#[tauri::command]
pub fn remote_devices() -> serde_json::Value {
    let now = chrono::Utc::now().timestamp_millis();
    serde_json::json!(STATE
        .store
        .with(|c| roster_payload(c, |id| STATE.sse_registry.has(id), now)))
}

/// 单设备吊销：DB 置位 + SSE 即时断连（Task 1 注册表接线）+ 审计。
/// M5 A3：审批队列清理随审批制下线——旧审批路径已不存在，无「重 poll 复活」面
/// Source/live（合同 §6）：revoke SQL 与 SSE disconnect 之前 begin Device 更新；
/// 撤销结果持有拒绝事实，SQL 失败也保守 Unknown——不能依赖 SSE 稍后断线；
/// 较早鉴权刷新票不能复活设备。
#[tauri::command]
pub fn remote_revoke_device(id: String) -> Result<(), String> {
    let live = STATE.codex_control.question_skip_live();
    let update = live
        .begin_gate_change(
            crate::services::codex_question_skip::live::LiveFactKey::Device(id.clone()),
        )
        .ok();
    let result = STATE.store.revoke_device_gated(&id);
    if let Some(update) = update {
        let observed = match &result {
            Ok(_) => Ok(
                crate::services::codex_question_skip::live::LiveFact::Device {
                    paired: true,
                    revoked: true,
                    control_right: false,
                },
            ),
            Err(_) => Err(crate::services::codex_question_skip::live::LiveRefusal::Unknown),
        };
        let _ = live.finish_gate_change(update, observed);
    }
    result?;
    let n = STATE.sse_registry.disconnect_device(&id);
    // H09：撤设备必须同时作废该设备签发的控制台能力及其活连接——否则旧令牌
    // 在过期前仍可打开/继续使用控制台（能力不依赖设备 cookie，查不到 DB 状态）。
    console_mount::revoke_device(&id);
    events::audit("device_revoked", &format!("id={id} closed_sse={n}"));
    events::emit_ui("remote-roster-changed", serde_json::json!({"id": id}));
    Ok(())
}

/// 吊销全部设备 + SSE 即时断连（M5 A4 单一实现）：`remote_revoke_all_devices` /
/// `remote_reset_devices` / `remote_set_pin`（改值）三入口共用，杜绝「吊销+断连」
/// 逻辑两份漂移。返回 (吊销数, 断连数) 供各入口按自身语义审计。
/// Source/live（合同 §6）：先读花名册取设备 ids、逐台 begin Device 票，再执行
/// revoke_all；SQL 失败也保守 Unknown。
fn revoke_all_and_disconnect() -> Result<(usize, usize), String> {
    use crate::services::codex_question_skip::live::{
        LiveFact as QSLiveFact, LiveFactKey as QSLiveFactKey, LiveRefusal as QSLiveRefusal,
    };
    let device_ids: Vec<String> = STATE
        .store
        .with(|c| {
            let mut stmt = c.prepare("SELECT id FROM remote_devices")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            let mut ids = Vec::new();
            for id in rows {
                ids.push(id?);
            }
            Ok::<Vec<String>, rusqlite::Error>(ids)
        })
        .unwrap_or_default();
    let live = STATE.codex_control.question_skip_live();
    let tickets: Vec<_> = device_ids
        .iter()
        .filter_map(|id| {
            live.begin_gate_change(QSLiveFactKey::Device(id.clone()))
                .ok()
        })
        .collect();
    let result = STATE.store.revoke_all_gated();
    let revoked_ok = result.is_ok();
    for update in tickets {
        let observed = if revoked_ok {
            Ok(QSLiveFact::Device {
                paired: true,
                revoked: true,
                control_right: false,
            })
        } else {
            Err(QSLiveRefusal::Unknown)
        };
        let _ = live.finish_gate_change(update, observed);
    }
    let n = result?;
    let closed = STATE.sse_registry.disconnect_all();
    // H09：全量吊销同样作废所有控制台能力与活连接。
    console_mount::revoke_all();
    Ok((n, closed))
}

/// 全部吊销（不停止服务器——与「停止远程」的差别只在服务存续）。
/// M5 A4：吊销+断连机制与 remote_reset_devices / remote_set_pin（改值）共用
/// revoke_all_and_disconnect 单一实现，本命令只保留既有审计语义
#[tauri::command]
pub fn remote_revoke_all_devices() -> Result<usize, String> {
    let (n, closed) = revoke_all_and_disconnect()?;
    events::audit(
        "devices_revoked_all",
        &format!("count={n} closed_sse={closed}"),
    );
    events::emit_ui("remote-roster-changed", serde_json::json!({}));
    Ok(n)
}

/// 重置设备（M5 A4，线稿「重置设备」按钮的新口径命令）：吊销全部设备 + SSE 断连，
/// **不改 PIN**。与 remote_revoke_all_devices 行为同一实现（见 revoke_all_and_disconnect），
/// 差异只在审计语义走 m5 口径（devices_reset）；A6 落 UI 后旧命令的去留由 A8 回归裁决
#[tauri::command]
pub fn remote_reset_devices() -> Result<(), String> {
    let (n, closed) = revoke_all_and_disconnect()?;
    events::audit("devices_reset", &format!("count={n} closed_sse={closed}"));
    events::emit_ui("remote-roster-changed", serde_json::json!({}));
    Ok(())
}

/// remote_set_pin 的结果（审计与事件由命令薄壳按此分派；内核只管判定与落库/吊销）
#[derive(Debug, PartialEq, Eq)]
enum PinSetOutcome {
    /// 首次设置（此前 pin_not_set）。该状态下 /pair/pin 恒 401（pair_pin ②），
    /// 不可能有已配对设备——首次设置无需也无可吊销
    FirstSet,
    /// 改值：全部设备已吊销 + SSE 已断连（裁决「修改后所有设备需重新输入」）
    Changed { reset: usize, closed: usize },
    /// 与旧值一致（trim 后比较）：幂等，不落库、不吊销
    Unchanged,
}

/// 设置访问密码内核（可测核心，KV 写入与吊销重置全部注入）：
/// validate_pin 校验（A2 口径）→ 与旧值（trim 后）比对分派三态。
/// Changed 分支**先重置后写值**：KV 写入（set_setting）无失败形态而吊销可 Err，
/// 先重置保证任一失败路径状态自洽——失败 = 什么都没发生；成功 = 新值生效且
/// 全设备下线，不存在「新值已生效而旧设备 cookie 仍活」的中间态。
/// 非法 PIN：Err 且 write/reset 均不触（不落 KV）。
/// 存储值统一 trim：与 pair_pin 比对口径（两侧 trim）对齐，杜绝空白噪声值入库
fn set_pin_core(
    new_pin: &str,
    old: Option<String>,
    mut write: impl FnMut(&str),
    reset_devices: impl FnOnce() -> Result<(usize, usize), String>,
) -> Result<PinSetOutcome, String> {
    let new = new_pin.trim();
    if !pin::validate_pin(new) {
        return Err("REMOTE_PASSCODE_INVALID: 访问密码必须为 4 位数字".to_string());
    }
    match old.as_deref().map(str::trim) {
        None => {
            write(new);
            Ok(PinSetOutcome::FirstSet)
        }
        Some(old_trimmed) if old_trimmed == new => Ok(PinSetOutcome::Unchanged),
        Some(_) => {
            let (reset, closed) = reset_devices()?;
            write(new);
            Ok(PinSetOutcome::Changed { reset, closed })
        }
    }
}

/// 设置访问密码（M5 A4）：首次设置只落库；改值 = 全部设备吊销 + SSE 断连
/// （重置密码 = 全部设备下线）；同值幂等不吊销；非法 PIN Err 且不落 KV
#[tauri::command]
pub fn remote_set_pin(pin: String) -> Result<(), String> {
    #[cfg(windows)]
    if windows_uia_candidate_mode() && server::windows_uia_candidate_listening_port().is_none() {
        return Err("UIA_CANDIDATE_LISTENER_UNAVAILABLE".into());
    }
    let old = pin::get_pin();
    let outcome = set_pin_core(&pin, old, pin::set_pin, revoke_all_and_disconnect)?;
    match outcome {
        PinSetOutcome::FirstSet => events::audit("pin_set", "first=true"),
        PinSetOutcome::Changed { reset, closed } => {
            events::audit(
                "pin_changed",
                &format!("reset_devices={reset} closed_sse={closed}"),
            );
            // 花名册即时刷新（与吊销同一既有事件，不新增事件类型；3s 轮询兜底）
            events::emit_ui("remote-roster-changed", serde_json::json!({}));
        }
        PinSetOutcome::Unchanged => {}
    }
    Ok(())
}

/// 设备重命名内核（可测核心，DAO 注入）：trim 后空 → Err（不触 DAO）；DAO 未命中
/// （返回 false）→ Err 404 语义；命中 → Ok。40 字截断收敛在 DAO（A1 自守，与
/// /pair/pin 设备自报名同一口径），本层不重复截断
fn rename_device_core(
    device_id: &str,
    name_raw: &str,
    rename: impl FnOnce(&str) -> Result<bool, String>,
) -> Result<(), String> {
    let name = name_raw.trim();
    if name.is_empty() {
        return Err("REMOTE_DEVICE_NAME_EMPTY: 设备名称不能为空".to_string());
    }
    if rename(name)? {
        Ok(())
    } else {
        Err(format!(
            "REMOTE_DEVICE_NOT_FOUND:{device_id}: 设备不存在: {device_id}"
        ))
    }
}

/// 设备重命名（M5 A4，桌面端保存）：空名拒绝；未命中 404 语义；超 40 字由 DAO 截断
#[tauri::command]
pub fn remote_rename_device(id: String, name: String) -> Result<(), String> {
    let st = STATE.clone();
    let id_in_store = id.clone();
    rename_device_core(&id, &name, move |n| {
        st.store
            .with(|c| pairing::rename_device(c, &id_in_store, n))
    })?;
    events::audit("device_renamed", &format!("id={id}"));
    // 花名册即时刷新（与单设备吊销同一既有事件，不新增事件类型）
    events::emit_ui("remote-roster-changed", serde_json::json!({ "id": id }));
    Ok(())
}

/// TLS 前置确认（P7 安全门）：用户确认已配置 TLS 反向代理后置位，解锁 0.0.0.0 绑定
#[tauri::command]
pub fn remote_confirm_public() -> Result<(), String> {
    crate::database::dao::settings::set_setting(KEY_PUBLIC_ACK, "true");
    Ok(())
}

// ============================================================
// 三通道独立开关命令（M5 A5）：remote_toggle_channel
// ============================================================

/// PIN 自动生成内核（纯函数）：未设置（None）→ 生成写入返回 true；已有 → 不覆盖
/// 返回 false（用户自设/既有 PIN 恒优先——用户裁决「已有 PIN 不覆盖」）
fn ensure_pin_core(
    existing: Option<String>,
    gen: impl FnOnce() -> String,
    write: impl FnOnce(&str),
) -> bool {
    match existing {
        None => {
            write(&gen());
            true
        }
        Some(_) => false,
    }
}

/// PIN 自动生成（总开关开启 / 任一对外通道开启时调用）：返回是否新生成
pub(crate) fn ensure_pin_auto() -> bool {
    ensure_pin_core(pin::get_pin(), pin::generate_pin, pin::set_pin)
}

/// 通道开关内核的注入依赖束（clippy too_many_arguments 规避 + 语义分组）
struct ChannelToggleDeps<P, W, R, T, S> {
    /// P7 ack 读取（生产 = KEY_PUBLIC_ACK KV；测试注入 None / Some("true")）
    public_ack: P,
    /// 通道 KV 写入（生产 = write_chan_flag；测试记录调用序供回滚断言）
    write_flag: W,
    /// 监听热重启（生产 = restart_listener——不吊销不扰隧道；测试记录调用）
    restart: R,
    /// 隧道启停 (kind, on)：on = start_channel ensure / off = stop_channel
    /// （生产直连 tunnel 单点；测试记录调用）
    tunnel: T,
    /// Tailscale 启停 (kind, on)：on = Funnel 开通 / off = 撤销（§C1）。
    /// 生产直连 tailscale 单点；测试记录调用。**与 tunnel 闭包互斥触达**——
    /// 切 Tailscale 绝不触碰隧道（通道独立语义，专测锁定）
    ts: S,
}

/// 通道开关内核（可测核心，M5 A5；§C1 追加 tailscale）：幂等短路 → 写 KV →
/// 总开关开着才联动运行态（lan = P7 门 + 热重启改绑；quick/named = 隧道启停；
/// tailscale = Funnel 起停——**各通道启停仅由本命令与总开关驱动**）。
/// **失败回滚纪律（toggle_core 同款「失败不撒谎」）**：lan on 在门失败 / 重启失败时
/// 回滚 KV 为关再传 Err——不回滚有二患：开关显示开而监听仍 127.0.0.1（状态撒谎）；
/// 用户确认 TLS 后重开会撞上「同向幂等短路」而永不生效。lan off / 隧道 / tailscale
/// 路径无失败形态（失败写各自快照不阻断），不回滚（off 即目标态）。总开关关着时只写
/// KV（运行态由下次 remote_toggle(true) 按 restore_tunnels_core / 派生 bind 恢复）
fn toggle_channel_core(
    kind: ChannelKind,
    on: bool,
    current: ChannelFlags,
    master_live: bool,
    deps: ChannelToggleDeps<
        impl FnOnce() -> Option<String>,
        impl FnMut(ChannelKind, bool),
        impl FnOnce() -> Result<(), String>,
        impl FnMut(ChannelKind, bool),
        impl FnMut(ChannelKind, bool),
    >,
) -> Result<(), String> {
    let ChannelToggleDeps {
        public_ack,
        mut write_flag,
        restart,
        mut tunnel,
        mut ts,
    } = deps;
    if kind.flag(current) == on {
        return Ok(()); // 幂等：重复同向调用 no-op（不写 KV、不触运行态）
    }
    write_flag(kind, on);
    if !master_live {
        return Ok(()); // 总开关关着：只落开关位，恢复交给 remote_toggle(true)
    }
    match (kind, on) {
        (ChannelKind::Lan, true) => {
            // P7 门先行（特征文案与 start_server_core 内联门同源单点）——过门才热重启
            if let Err(e) = ensure_public_ack_if_external(bind_from_channels(true), public_ack()) {
                write_flag(ChannelKind::Lan, false);
                return Err(e);
            }
            restart().inspect_err(|_| {
                write_flag(ChannelKind::Lan, false);
            })?;
            Ok(())
        }
        // lan off：bind 回 127.0.0.1 需热重启；重启失败不回滚（off 即目标态，
        // 「监听已停」由 restart_listener 保持停机口径承担）
        (ChannelKind::Lan, false) => restart(),
        // Tailscale 启停无失败形态（Funnel 起停失败写 tailscale 快照不阻断——
        // 与隧道同口径；守卫拒绝外来配置的错误也在快照里展示）
        (ChannelKind::Tailscale, o) => {
            ts(kind, o);
            Ok(())
        }
        // 隧道启停无失败形态（隧道失败写快照不阻断——spec T1d）
        (k, o) => {
            tunnel(k, o);
            Ok(())
        }
    }
}

/// 通道独立开关（M5 A5 三通道；§C1 追加 tailscale）：channel ∈ "lan" | "quick" |
/// "named" | "tailscale"（本机常驻锁死无命令，前端 A6 只渲染）。幂等（重复同向调用
/// no-op）。
/// **隧道与 Tailscale 启停唯一入口 = 本命令 + 总开关 remote_toggle**（旧
/// remote_set_channel 已删）。
/// lan on：P7 门（未确认 TLS → Err 特征文案，前端弹 Dialog）→ restart_listener 改绑
/// 不吊销。通道开启且 PIN 未设置 → 自动生成（随 remote_status.pin 返回，UI 展示可改）。
/// 失败回滚口径见 toggle_channel_core
#[tauri::command]
pub fn remote_toggle_channel(channel: String, on: bool) -> Result<(), String> {
    #[cfg(windows)]
    if windows_uia_candidate_mode() {
        return Err(WINDOWS_UIA_TOGGLE_DISABLED.into());
    }
    let kind = ChannelKind::parse(&channel)?;
    let current = read_channels();
    // 短锁：只取监听存活快照立即释放（「总开关开着」的运行态判据——DB enabled=true
    // 但句柄已死时按未运行处理，自愈交给下次 remote_toggle / restore_on_launch）
    let master_live = handle_is_live(&SERVER_HANDLE.lock().unwrap());
    toggle_channel_core(
        kind,
        on,
        current,
        master_live,
        ChannelToggleDeps {
            public_ack: || crate::database::dao::settings::get_setting(KEY_PUBLIC_ACK),
            write_flag: write_chan_flag,
            restart: restart_listener,
            tunnel: |k: ChannelKind, o: bool| {
                let (_, port) = bind_and_port().unwrap_or(("127.0.0.1".into(), DEFAULT_PORT));
                if o {
                    tunnel::start_channel(k.as_str(), port);
                } else {
                    tunnel::stop_channel(k.as_str());
                }
            },
            // §C1：Tailscale 走自己的单点（端口与 tunnel 同源——都代理到本机监听端口）。
            // 启停失败不阻断开关（错误写 tailscale 快照供卡片展示——与 tunnel 同口径）；
            // off 的 Err = 守卫拒绝/CLI 失败，同样上墙（本地宣称已由 stop_inner 先收口）
            ts: |_k: ChannelKind, o: bool| {
                let (_, port) = bind_and_port().unwrap_or(("127.0.0.1".into(), DEFAULT_PORT));
                let r = if o {
                    tailscale::start_channel(port)
                } else {
                    tailscale::stop_channel()
                };
                if let Err(e) = r {
                    // 与启动恢复同一实现（B-M2）：写快照的口径只有一处
                    record_ts_failure(e);
                }
            },
        },
    )?;
    if on && ensure_pin_auto() {
        events::audit("pin_autogenerated", &format!("channel={}", kind.as_str()));
    }
    events::emit_ui(
        "remote-changed",
        serde_json::json!({ "channel": kind.as_str(), "on": on }),
    );
    events::audit(
        "channel_toggled",
        &format!("channel={} on={on}", kind.as_str()),
    );
    Ok(())
}

// ============================================================
// §C2：Tailscale 首次配置引导一条龙（向导探测 + 单步触发）
// ============================================================

/// 引导状态探测（向导数据源）：返回当前平台、步骤表、每步完成情况与**卡在哪一步**
/// （blockedReason）。端口与通道同源（都代理到本机监听端口）。载荷形状契约见
/// tailscale::wizard_status 注释
#[tauri::command]
pub fn remote_ts_probe() -> Result<serde_json::Value, String> {
    let (_, port) = bind_and_port().unwrap_or(("127.0.0.1".into(), DEFAULT_PORT));
    Ok(tailscale::wizard_status(port))
}

/// 执行一步（幂等；需要人的步骤只做「触发+回报」，**不代点**——登录只递 AuthURL、
/// 安装只触发系统授权框、批准链接只递出去）。step 值域见 tailscale::run_step。
/// **async + spawn_blocking（Task 7）**：verify 步自 §C3 起含网络探测（≤2×10s 超时）
/// 与自愈退避（5s）——同步命令在 IPC 派发线程上内联执行（tauri on_message 直调），
/// 阻塞会拖住整个 IPC； download 等其余步骤一并受益（此前是同步命令内联跑长下载）。
/// 前端 invoke 形状不变（命令名/参数/返回值均不变）
#[tauri::command]
pub async fn remote_ts_run_step(step: String) -> Result<serde_json::Value, String> {
    let (_, port) = bind_and_port().unwrap_or(("127.0.0.1".into(), DEFAULT_PORT));
    tauri::async_runtime::spawn_blocking(move || tailscale::run_step(&step, port))
        .await
        .map_err(|e| format!("REMOTE_WIZARD_STEP_FAIL: 执行向导步骤失败: {e}"))?
}

// ============================================================
// M4 T4：托盘远程入口（system_tray 消费的展示快照）
// ============================================================

/// 托盘展示纯核（M4 T4）：enabled=false 不给地址（无服务可连）；
/// 隧道开地址优先（T1a 同口径）
pub fn tray_display_from(
    enabled: bool,
    tunnel_url: Option<String>,
    bind_url: String,
) -> (bool, String) {
    if !enabled {
        return (false, String::new());
    }
    (true, tunnel_url.unwrap_or(bind_url))
}

/// 托盘地址优先序（纯核，可测，B-M10）：**已验证的 tailscale 固定地址优先**——它是
/// 永久地址（§C1 输入输出表的「托盘可复制」：重启/换网都不变），比临时隧道地址更值得
/// 给用户复制；**只要不是 `Verified` 就绝不上托盘**——含 `Unverified` / `Verifying` /
/// `RecordPending`（记录尚未发布）/ `Recovering`（恢复窗口）/ `Failed`，判据是
/// `matches!(reach, Verified)`（§C3 要求 2：
/// 不许把一个打不开的地址摆在界面上），回落既有优先序（quick → named → 调用方的绑定
/// 口径地址）。「错误通道不宣称」的既有口径在三路一致（tailscale 侧同样要求 error 为空）
fn tray_url_from(
    tun: &tunnel::TunnelStatus,
    ts: &tunnel::ChannelStatus,
    reach: &tailscale::Reachability,
) -> Option<String> {
    if matches!(reach, tailscale::Reachability::Verified) && ts.running && ts.error.is_none() {
        if let Some(url) = ts.url.clone() {
            return Some(url);
        }
    }
    first_available_tunnel_url(tun)
}

/// 托盘快照（system_tray 消费；与 remote_status 同源不复制聚合——直调各单点）
pub fn tray_display() -> (bool, String) {
    #[cfg(windows)]
    if windows_uia_candidate_mode() {
        return server::windows_uia_candidate_listening_port().map_or_else(
            || (false, String::new()),
            |port| (true, display_url_for("0.0.0.0", port, local_lan_ips())),
        );
    }
    let (bind, port) = bind_and_port().unwrap_or(("127.0.0.1".to_string(), DEFAULT_PORT));
    let enabled = status_enabled(
        crate::database::dao::settings::get_setting(KEY_ENABLED)
            .map(|v| v == "true")
            .unwrap_or(false),
        handle_is_live(&SERVER_HANDLE.lock().unwrap()),
    );
    let tun = tunnel::snapshot();
    tray_display_from(
        enabled,
        // §C1/B-M10：已验证的固定地址优先；未验证回落既有优先序（绝不上托盘）
        tray_url_from(&tun, &tailscale::ts_snapshot(), &tailscale::reachability()),
        display_url_for(&bind, port, local_lan_ips()),
    )
}

/// 局域网地址枚举（0.0.0.0 模式给手机可输入的候选）。
/// Bug 7（M3 验收）：旧实现只做 UDP connect 技巧（`connect` 只决定默认对端、
/// **不发包**）——运行时快照最多 1 个 IP（仅默认路由网卡）、无外网路由瞬间返回
/// 空表 → display_host_for 回落 127.0.0.1（= 验收第 2 条偶发不过的根因），多网卡
/// 机器候选缺失。新实现：UDP 默认路由 IP 优先 + sysinfo 全量 UP 网卡枚举追加，
/// 去重保序（UDP 恒首位——display_host_for 取 first 的语义不变）
fn local_lan_candidates() -> Vec<(String, String)> {
    let udp = std::net::UdpSocket::bind("0.0.0.0:0")
        .ok()
        .and_then(|s| s.connect("8.8.8.8:80").ok().map(|_| s))
        .and_then(|s| s.local_addr().ok())
        .map(|a| a.ip().to_string());
    merge_lan_candidates(udp, enumerated_lan_candidates())
}

/// 候选 IP 表（仅地址，display_host_for / lan_urls_for 的输入形态）
fn local_lan_ips() -> Vec<String> {
    local_lan_candidates()
        .into_iter()
        .map(|(ip, _)| ip)
        .collect()
}

/// sysinfo 全量网卡枚举（Bug 7；2026-09-16 起带网卡名）：仅收非回环 / 非链路
/// 本地 / 非未指定 IPv4。虚拟网卡（WSL / Hyper-V vEthernet）**不排除**——多候选
/// 无害（设置页逐条展示并标注网卡名），主显示 url 仍由 UDP 默认路由首位决定
fn enumerated_lan_candidates() -> Vec<(String, String)> {
    let networks = sysinfo::Networks::new_with_refreshed_list();
    let mut out = Vec::new();
    for (name, data) in networks.list() {
        for net in data.ip_networks() {
            if let std::net::IpAddr::V4(v4) = net.addr {
                if !(v4.is_loopback() || v4.is_link_local() || v4.is_unspecified()) {
                    out.push((v4.to_string(), name.clone()));
                }
            }
        }
    }
    out
}

/// LAN 候选合并内核（纯函数，Bug 7 可测核心）：UDP 默认路由恒首位（网卡名从
/// 枚举表反查，查不到给**空串**——前端按语言本地化为「本机」，后端不硬编码文案）
/// → 枚举候选去重保序追加 → 回环 / 非法 / 非 IPv4 剔除。UDP 探测失败或只探到
/// 回环时由枚举结果兜底——消灭「无外网路由瞬间回落 127.0.0.1」的主场景
fn merge_lan_candidates(
    udp: Option<String>,
    enumerated: Vec<(String, String)>,
) -> Vec<(String, String)> {
    fn valid(ip: &str) -> bool {
        ip.parse::<std::net::Ipv4Addr>()
            .map(|v| !(v.is_loopback() || v.is_link_local() || v.is_unspecified()))
            .unwrap_or(false)
    }
    let mut out: Vec<(String, String)> = Vec::new();
    if let Some(ip) = udp {
        if valid(&ip) {
            // 网卡名反查失败 → 空串（前端本地化兜底），不因缺名丢候选
            let iface = enumerated
                .iter()
                .find(|(e, _)| *e == ip)
                .map(|(_, n)| n.clone())
                .unwrap_or_default();
            out.push((ip, iface));
        }
    }
    for (ip, iface) in enumerated {
        if !valid(&ip) || out.iter().any(|(e, _)| *e == ip) {
            continue;
        }
        out.push((ip, iface));
    }
    out
}

/// 主显示 host 选取内核（纯函数，不触网络）：0.0.0.0 通配绑定时取局域网候选首个
/// （枚举失败回落 127.0.0.1——M2 用户实测 0.0.0.0 地址本身不可拨号），其余绑定原样。
/// remote_status 的 `url` 字段与托盘地址同源共用（P7 v6 修正；旧 remote_issue_token 已删）；
/// 与 lan_urls_for 同为「绑定形态 → 可达地址」口径，风格对齐
fn display_host_for(bind: &str, ips: Vec<String>) -> String {
    if bind == "0.0.0.0" {
        ips.into_iter().next().unwrap_or_else(|| "127.0.0.1".into())
    } else {
        bind.to_string()
    }
}

/// 主显示地址内核（纯函数）：完整可直达 URL（`http://{host}:{port}/m`），
/// host 由 display_host_for 选取（0.0.0.0 → 局域网首个 或 127.0.0.1 兜底）
fn display_url_for(bind: &str, port: u16, ips: Vec<String>) -> String {
    format!("http://{}:{port}/m", display_host_for(bind, ips))
}

/// 局域网候选门控内核（纯函数，不触网络）：仅对外绑定（0.0.0.0）给出候选，
/// loopback / 具体地址绑定恒空——与 start_server 的安全门同一判据。
/// M2-R2：条目为**完整可直达 URL**（`http://{ip}:{port}/m`）而非裸主机名——
/// 设置页展示与复制按钮原样输出该串，裸 IP 手机没法直接用
fn lan_urls_for(bind: &str, ips: Vec<String>, port: u16) -> Vec<String> {
    if bind == "0.0.0.0" {
        ips.into_iter()
            .map(|ip| format!("http://{ip}:{port}/m"))
            .collect()
    } else {
        vec![]
    }
}

/// 应用启动恢复（lib.rs setup 调用）：开机自启（若启用）。失败仅告警不阻断启动
pub fn restore_on_launch() {
    // M4 T3：电源保活崩溃恢复（Windows 磁盘代设原值未还原时写回并清键；其余平台无值即空操作）
    power::restore_on_launch();
    if crate::database::dao::settings::get_setting(KEY_ENABLED)
        .map(|v| v == "true")
        .unwrap_or(false)
    {
        if let Err(e) = start_server() {
            log::warn!("远程服务自启失败: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 远控在线窗口的边界数学（纯函数，零全局态）：SSE 在场恒真；API 心跳的窗口
    /// 是**严格小于** 60s——59_999ms 仍在线，整 60_000ms 已离线（扫描节奏据此降档）
    #[test]
    fn online_from_window_boundaries() {
        let now = std::time::Instant::now();
        assert!(
            online_from(true, None, now),
            "SSE 在场 → 在线（与心跳无关）"
        );
        assert!(
            online_from(
                false,
                Some(now),
                now + std::time::Duration::from_millis(59_999)
            ),
            "心跳 59_999ms 前 → 窗口内"
        );
        assert!(
            !online_from(
                false,
                Some(now),
                now + std::time::Duration::from_millis(60_000)
            ),
            "心跳整 60_000ms 前 → 出窗（严格小于）"
        );
        assert!(!online_from(false, None, now), "从未有已认证请求 → 不在线");
    }

    #[test]
    fn note_api_request_wakes_scan_bus_once_per_online_edge() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::reset_for_test();
        let (tx, rx) = std::sync::mpsc::channel();
        crate::adapter::scan_bus::set_test_tx_for_test(Some(tx));
        let last = std::sync::Mutex::new(None);
        let start = std::time::Instant::now();
        let wakes = std::sync::atomic::AtomicUsize::new(0);
        let request = |at| {
            note_api_request_at(&last, false, at, || {
                wakes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                crate::adapter::scan_bus::request_scan(
                    crate::adapter::scan_bus::ScanReason::Action,
                );
            })
        };

        assert!(request(start), "离线后的首个 REST 请求必须触发上升沿");
        assert!(matches!(
            rx.recv_timeout(std::time::Duration::from_millis(100)),
            Ok(crate::adapter::scan_bus::ScanReason::Action)
        ));
        assert!(
            online_from(
                false,
                *last.lock().unwrap_or_else(|e| e.into_inner()),
                start
            ),
            "Action 唤醒后的在线信号必须立即可被 Scan Bus 读取"
        );
        let mut cadence = crate::adapter::cadence::Cadence::new(std::time::Duration::ZERO);
        let away = crate::adapter::cadence::Signals::default();
        cadence.observe(away, std::time::Duration::ZERO);
        cadence.observe(away, std::time::Duration::from_secs(10));
        assert_eq!(cadence.mode(), crate::adapter::cadence::Mode::Away);
        let online = crate::adapter::cadence::Signals {
            remote_online: online_from(
                false,
                *last.lock().unwrap_or_else(|e| e.into_inner()),
                start,
            ),
            ..away
        };
        assert_eq!(
            cadence.observe(online, std::time::Duration::from_secs(11)),
            Some(crate::adapter::cadence::Mode::Idle),
            "首次 REST 在线信号必须立即把 cadence 升到 Idle"
        );
        assert!(!request(start + std::time::Duration::from_secs(20)));
        assert!(!request(start + std::time::Duration::from_millis(59_999)));
        assert!(rx.try_recv().is_err(), "在线窗口内的连续请求不得重复补扫");
        assert!(request(start + std::time::Duration::from_secs(120)));
        assert!(matches!(
            rx.recv_timeout(std::time::Duration::from_millis(100)),
            Ok(crate::adapter::scan_bus::ScanReason::Action)
        ));
        assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), 2);
        crate::adapter::scan_bus::set_test_tx_for_test(None);
    }

    #[test]
    fn concurrent_api_requests_emit_one_rising_edge() {
        let last = std::sync::Arc::new(std::sync::Mutex::new(None));
        let wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let workers: Vec<_> = (0..2)
            .map(|_| {
                let last = last.clone();
                let wakes = wakes.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    note_api_request_at(&last, false, std::time::Instant::now(), || {
                        wakes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    });
                })
            })
            .collect();
        barrier.wait();
        for worker in workers {
            worker.join().expect("API request worker must not panic");
        }
        assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn api_online_clock_uses_monotonic_instant_not_wall_time() {
        let src = include_str!("mod.rs");
        let start = src.find("pub fn note_api_request()").unwrap();
        let end = src[start..].find("\n}\n").unwrap() + start + 2;
        let note_body = &src[start..end];
        assert!(note_body.contains("note_api_request_at"));
        assert!(note_body.contains("Instant::now()"));
        assert!(note_body.contains("scan_bus::request_scan"));
        assert!(note_body.contains("ScanReason::Action"));
        assert!(!note_body.contains("Utc::now"));

        let start = src.find("pub fn is_online_now()").unwrap();
        let end = src[start..].find("\n}\n").unwrap() + start + 2;
        let online_body = &src[start..end];
        assert!(online_body.contains("LAST_API_AT"));
        assert!(online_body.contains("Instant::now()"));
        assert!(!online_body.contains("Utc::now"));
    }

    #[test]
    fn api_heartbeat_remains_inside_authenticated_gate() {
        let src = include_str!("gate.rs");
        let gate_start = src.find("pub async fn gate(").expect("缺少 remote gate");
        let gate = &src[gate_start..];
        let reject = gate.find("if !ok {").expect("缺少认证拒绝分支");
        let note = gate
            .find("crate::remote::note_api_request();")
            .expect("认证 gate 必须记录 API 心跳");
        let next_run = gate
            .find("next.run(req).await")
            .expect("认证 gate 必须放行请求");
        assert!(reject < note && note < next_run);
    }

    /// 敏感黑名单基准的生产接线探针（M5 P2-a 追记，独立复核暴露的盲区）：
    /// 端点侧有注入缝探针，但生产 `STATE` 的接线本身此前无任何测试压住——
    /// 把本文件的 `home_source` 改回 `|| None` 时全量 807 测试曾零告警全绿
    /// （端点测试自注入真值，无从暴露生产接线错误）。本探针直接读 `STATE`
    /// 的注入缝，堵住该形态。
    ///
    /// 零污染：`STATE` 构造只存函数指针与内存态（`DeviceStore::Global` 是 ZST，
    /// 不打开 DB——DB 仅在 `.with()` 时锁取）；此处只调 `home_source` 一次
    /// （读 `dirs::home_dir()`），不触真实 ~/.tuvis、不绑端口。
    #[test]
    fn production_state_home_source_is_wired_to_real_home() {
        let home = (STATE.home_source)();
        let home = home.expect("生产接线必须给出真实 home（黑名单基准，不可为 None）");
        assert!(
            std::path::Path::new(&home).is_absolute(),
            "黑名单基准必须是绝对路径，实际 {home}"
        );
    }

    #[test]
    fn remote_devices_table_idempotent_and_shaped() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        // 真机调用序：schema::init 建全部表 → migration::migrate 增量迁移（见 database/mod.rs）
        crate::database::schema::init(&conn).unwrap();
        // 迁移两遍（幂等）
        crate::database::migration::migrate(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        let cols: Vec<String> = conn
            .prepare("PRAGMA table_info(remote_devices)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        for c in [
            "id",
            "name",
            "ua",
            "origin_ip",
            // M5 A1：设备指纹（upsert 去重键）与接入通道（ASCII 枚举）
            "fingerprint",
            "via",
            "first_paired_at",
            "last_seen_at",
            "revoked",
        ] {
            assert!(cols.contains(&c.to_string()), "缺列 {c}: {cols:?}");
        }
    }

    /// 设置键取值固定（外部依赖：前端 / 移动端约定，不得随实现漂移）
    #[test]
    fn setting_keys_are_stable() {
        assert_eq!(KEY_ENABLED, "remote.enabled");
        assert_eq!(KEY_BIND, "remote.bind");
        assert_eq!(KEY_PORT, "remote.port");
        assert_eq!(KEY_PUBLIC_ACK, "remote.public_ack");
        assert_eq!(KEY_HOST_NAME, "remote.host_name");
        assert_eq!(DEFAULT_PORT, 9420);
    }

    /// A1（2026-10-24 用户裁决 §7.1）：两个投递偏好「缺键 = 开」——只改缺键默认，
    /// 显式 true/false 与非法值的旧口径不动；两个设置键互相独立，不得彼此替代。
    #[test]
    fn default_flags_preserve_user_choice() {
        for (name, f) in [
            (
                "headless",
                headless_enabled_from as fn(Option<&str>) -> bool,
            ),
            (
                "compat_send",
                compat_send_enabled_from as fn(Option<&str>) -> bool,
            ),
        ] {
            assert!(f(None), "{name}: 缺键 = 新默认开（未配置不是用户关闭）");
            assert!(f(Some("true")), "{name}: 显式 true 仍是开");
            assert!(!f(Some("false")), "{name}: 显式 false 保留用户关闭");
            // 非法值一律保守判关：不猜成用户允许（空串 / 数字 / 大写变体）
            assert!(!f(Some("")), "{name}: 空串是非法值");
            assert!(!f(Some("1")), "{name}: 不认第二真值");
            assert!(!f(Some("TRUE")), "{name}: 大小写变体不收");
        }

        // 同一个内存库：两键各自读取，缺键各取默认；写其中一个不影响另一个。
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let _ = crate::database::schema::init(&conn);
        crate::database::migration::migrate(&conn).unwrap();
        assert!(headless_enabled_conn(&conn), "两键均缺 → 各取默认开");
        assert!(compat_send_enabled_conn(&conn), "两键均缺 → 各取默认开");
        // 缺键读取只是解释默认值，不迁移、不补写、不伪造用户操作。
        let stored: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM settings WHERE key IN (?1, ?2)",
                rusqlite::params![KEY_HEADLESS, KEY_COMPAT_SEND],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored, 0, "缺键不得被补写成显式设置");
        crate::database::dao::settings::set_setting_conn(&conn, KEY_HEADLESS, "false");
        assert!(!headless_enabled_conn(&conn));
        assert!(
            compat_send_enabled_conn(&conn),
            "显式关闭 H3 不得连带关闭兼容发送"
        );
        crate::database::dao::settings::set_setting_conn(&conn, KEY_COMPAT_SEND, "false");
        crate::database::dao::settings::set_setting_conn(&conn, KEY_HEADLESS, "true");
        assert!(headless_enabled_conn(&conn));
        assert!(
            !compat_send_enabled_conn(&conn),
            "显式关闭兼容发送不得被 H3 的开覆盖"
        );
    }

    /// #172/T8：兼容发送开关的取值口径（缺键 = 开；只认 "true"）+ 放行判据
    /// （开关开 ∧ 写能力未取证；已验证 build 恒不受益）。
    #[test]
    fn compat_send_switch_and_gate_semantics() {
        // 缺键 = 新默认开；"false" / 乱串 → 一律关（不认第二真值）
        assert!(compat_send_enabled_from(None));
        assert!(!compat_send_enabled_from(Some("false")));
        assert!(!compat_send_enabled_from(Some("1")));
        assert!(!compat_send_enabled_from(Some("TRUE")));
        assert!(compat_send_enabled_from(Some("true")));
        // 放行判据：开关关 → 恒不；开关开 + 写能力未取证 → 放行；
        // 开关开 + 写能力已取证（shipped build）→ 不放行（它的行为完全不变）
        assert!(!compat_send_allowed(false, false));
        assert!(!compat_send_allowed(false, true));
        assert!(compat_send_allowed(true, false));
        assert!(!compat_send_allowed(true, true));
    }

    /// #172/T8：兼容发送状态装配（设置页的唯一数据源）——A1 起缺键 = 默认开；
    /// 显式 false 保留；前置判据原样下发（不随开关默认值变化）。
    #[test]
    fn compat_send_status_payload_shape() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let mut st = serde_json::json!({});
        apply_compat_send_status(&mut st, &conn, false);
        assert_eq!(st["compatSendEnabled"], serde_json::json!(true));
        assert_eq!(st["compatSendEligible"], serde_json::json!(false));
        // 写侧恒写显式两值；显式 false 不被缺键默认覆盖
        crate::database::dao::settings::set_setting_conn(&conn, KEY_COMPAT_SEND, "false");
        let mut st = serde_json::json!({});
        apply_compat_send_status(&mut st, &conn, false);
        assert_eq!(st["compatSendEnabled"], serde_json::json!(false));
        crate::database::dao::settings::set_setting_conn(&conn, KEY_COMPAT_SEND, "true");
        let mut st = serde_json::json!({});
        apply_compat_send_status(&mut st, &conn, true);
        assert_eq!(st["compatSendEnabled"], serde_json::json!(true));
        assert_eq!(st["compatSendEligible"], serde_json::json!(true));
    }

    /// S1：自动适配（新设置）的**三态**取值口径——缺键/乱串 = 未显式写过（生效值
    /// 缺省**开**）；只有显式 "true"/"false" 被尊重。旧「兼容发送（实验）」键的
    /// 缺值/false 不作为本设置的缺省来源（2026-10-23 用户裁决），故这里是独立键。
    #[test]
    fn auto_adapt_setting_tri_state_defaults_open() {
        assert_eq!(KEY_AUTO_ADAPT, "remote.codex_auto_adapt");
        // 三态解析
        assert_eq!(auto_adapt_setting_from(None), None, "缺键 = 未显式写过");
        assert_eq!(auto_adapt_setting_from(Some(" true ")), Some(true));
        assert_eq!(auto_adapt_setting_from(Some("false")), Some(false));
        assert_eq!(auto_adapt_setting_from(Some("1")), None, "乱串视同未写");
        assert_eq!(auto_adapt_setting_from(Some("TRUE")), None, "只认小写真值");
        assert_eq!(auto_adapt_setting_from(Some("")), None);
        // 生效值：未写 → 开（缺省开的口径单点在 unwrap_or(true)）
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        assert!(
            auto_adapt_enabled_conn(&conn),
            "缺省开：旧实验开关的缺值/false 不迁怒到新设置"
        );
        // 旧「兼容发送（实验）」键对生效值零影响（冲突接线已移除）
        crate::database::dao::settings::set_setting_conn(&conn, KEY_COMPAT_SEND, "false");
        assert!(
            auto_adapt_enabled_conn(&conn),
            "旧开关 false ≠ 新设置的退出选择"
        );
        // 显式选择被尊重
        crate::database::dao::settings::set_setting_conn(&conn, KEY_AUTO_ADAPT, "false");
        assert!(!auto_adapt_enabled_conn(&conn));
        crate::database::dao::settings::set_setting_conn(&conn, KEY_AUTO_ADAPT, "true");
        assert!(auto_adapt_enabled_conn(&conn));
    }

    /// S1：自动适配状态装配（设置页初值）——enabled = 生效值；explicit = 显式标记。
    #[test]
    fn codex_auto_adapt_status_payload_shape() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let mut st = serde_json::json!({});
        apply_codex_auto_adapt_status(&mut st, &conn);
        assert_eq!(
            st["codexAutoAdaptEnabled"],
            serde_json::json!(true),
            "缺省开"
        );
        assert_eq!(st["codexAutoAdaptExplicit"], serde_json::json!(null));
        crate::database::dao::settings::set_setting_conn(&conn, KEY_AUTO_ADAPT, "false");
        let mut st = serde_json::json!({});
        apply_codex_auto_adapt_status(&mut st, &conn);
        assert_eq!(st["codexAutoAdaptEnabled"], serde_json::json!(false));
        assert_eq!(st["codexAutoAdaptExplicit"], serde_json::json!(false));
    }

    /// S1：自动适配翻转内核——恒写显式两值（写过后即成为显式选择，永远被尊重）。
    #[test]
    fn toggle_codex_auto_adapt_writes_explicit_value_and_audits() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let log = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let log2 = log.clone();
        toggle_codex_auto_adapt_core(
            &conn,
            false,
            |action, _| log2.borrow_mut().push(action.to_string()),
            |en| {
                let _ = en;
            },
        );
        assert_eq!(
            crate::database::dao::settings::get_setting_conn(&conn, KEY_AUTO_ADAPT).as_deref(),
            Some("false"),
            "关 = 显式 false（不是删键回缺省）"
        );
        let log3 = log.clone();
        toggle_codex_auto_adapt_core(
            &conn,
            true,
            |action, _| log3.borrow_mut().push(action.to_string()),
            |en| {
                let _ = en;
            },
        );
        assert_eq!(
            crate::database::dao::settings::get_setting_conn(&conn, KEY_AUTO_ADAPT).as_deref(),
            Some("true")
        );
        assert_eq!(log.borrow().len(), 2, "两次翻转都留审计");
    }

    // ============================================================
    // M2：Windows Codex App 纯文本路由的两个正交偏好
    // （过滤器前缀：`codex_windows_text_`）
    // ============================================================

    /// 两个新键的缺省与旧自动适配键**完全正交**：已有 `remote.codex_auto_adapt`
    /// 记录（缺失 / true / false / 乱串）的用户，升级后两个新键仍取缺省
    /// （native 开 / compat 关）——不把旧自动适配迁移成兼容开。
    #[test]
    fn codex_windows_text_defaults_are_independent_of_auto_adapt() {
        assert_eq!(KEY_CODEX_WINDOWS_NATIVE_THREAD, "remote.codex_windows_native_thread");
        assert_eq!(
            KEY_CODEX_WINDOWS_IPC_TEXT_COMPAT,
            "remote.codex_windows_ipc_text_compat"
        );
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();

        // 旧键的四种取值 × 新键一律取缺省。
        for legacy in [None, Some("true"), Some("false"), Some("garbage")] {
            let conn = rusqlite::Connection::open_in_memory().unwrap();
            crate::database::schema::init(&conn).unwrap();
            if let Some(v) = legacy {
                crate::database::dao::settings::set_setting_conn(&conn, KEY_AUTO_ADAPT, v);
            }
            let prefs = read_windows_codex_text_settings_conn(&conn).unwrap();
            assert!(
                prefs.native_thread.effective,
                "原生偏好缺省开（旧自动适配={legacy:?} 不得影响）"
            );
            assert_eq!(prefs.native_thread.explicit, None);
            assert!(
                !prefs.ipc_text_compat.effective,
                "IPC 文本兼容缺省关（旧自动适配={legacy:?} 不得迁移成兼容开）"
            );
            assert_eq!(prefs.ipc_text_compat.explicit, None);
        }
        // 旧「兼容发送（实验）」键同样不得成为新键的缺省来源。
        crate::database::dao::settings::set_setting_conn(&conn, KEY_COMPAT_SEND, "true");
        let prefs = read_windows_codex_text_settings_conn(&conn).unwrap();
        assert!(!prefs.ipc_text_compat.effective);
        assert!(prefs.native_thread.effective);
    }

    /// 三态词法：缺键 / 空串 / `TRUE` / 其它乱串 = 未显式写过；`" true "` 与
    /// `"false"` 是显式选择。词法与旧 `auto_adapt_setting_from` 逐字一致。
    #[test]
    fn codex_windows_text_tri_state_parsing() {
        assert_eq!(parse_explicit_bool(None), None);
        assert_eq!(parse_explicit_bool(Some("")), None);
        assert_eq!(parse_explicit_bool(Some("   ")), None);
        assert_eq!(parse_explicit_bool(Some("TRUE")), None, "只认小写真值");
        assert_eq!(parse_explicit_bool(Some("True")), None);
        assert_eq!(parse_explicit_bool(Some("1")), None, "不认第二真值");
        assert_eq!(parse_explicit_bool(Some("0")), None);
        assert_eq!(parse_explicit_bool(Some("yes")), None);
        assert_eq!(parse_explicit_bool(Some(" true ")), Some(true));
        assert_eq!(parse_explicit_bool(Some("false")), Some(false));
        // 与旧自动适配词法同源：同一输入两个函数给同一结论。
        assert_eq!(parse_explicit_bool(Some(" true ")), auto_adapt_setting_from(Some(" true ")));
        assert_eq!(parse_explicit_bool(Some("TRUE")), auto_adapt_setting_from(Some("TRUE")));
    }

    /// 显式值被尊重；写侧恒写 `"true"` / `"false"` 显式两值（写过后即永久尊重，
    /// 不因回到缺省而被覆盖）。
    #[test]
    fn codex_windows_text_explicit_values_are_respected() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::dao::settings::set_setting_conn(&conn, KEY_CODEX_WINDOWS_NATIVE_THREAD, "false");
        crate::database::dao::settings::set_setting_conn(&conn, KEY_CODEX_WINDOWS_IPC_TEXT_COMPAT, "true");
        let prefs = read_windows_codex_text_settings_conn(&conn).unwrap();
        assert_eq!(prefs.native_thread.explicit, Some(false));
        assert!(!prefs.native_thread.effective);
        assert_eq!(prefs.ipc_text_compat.explicit, Some(true));
        assert!(prefs.ipc_text_compat.effective);
        // 乱串 = 视同未写（回落各自缺省，不是「关」也不是「开」）。
        crate::database::dao::settings::set_setting_conn(&conn, KEY_CODEX_WINDOWS_NATIVE_THREAD, "yes");
        crate::database::dao::settings::set_setting_conn(&conn, KEY_CODEX_WINDOWS_IPC_TEXT_COMPAT, "on");
        let prefs = read_windows_codex_text_settings_conn(&conn).unwrap();
        assert_eq!(prefs.native_thread.explicit, None);
        assert!(prefs.native_thread.effective, "乱串视同未写 → 缺省开");
        assert_eq!(prefs.ipc_text_compat.explicit, None);
        assert!(!prefs.ipc_text_compat.effective, "乱串视同未写 → 缺省关");
    }

    /// 写入内核：恒写显式两值；相同值是 no-op（不重写、不重发通知）；未知 kind
    /// 在命令层被拒（不落库）。
    #[test]
    fn codex_windows_text_preference_write_is_explicit_and_idempotent() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let log = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));

        let log2 = log.clone();
        let changed = set_windows_codex_text_preference_core(
            &conn,
            WindowsCodexTextPreference::NativeThread,
            false,
            |action, _| log2.borrow_mut().push(action.to_string()),
        )
        .unwrap();
        assert!(changed, "首次写入是真变更");
        assert_eq!(
            crate::database::dao::settings::get_setting_conn(&conn, KEY_CODEX_WINDOWS_NATIVE_THREAD)
                .as_deref(),
            Some("false"),
            "关 = 显式 false"
        );

        // 同值 no-op：不重写、不重发通知。
        let log3 = log.clone();
        let changed = set_windows_codex_text_preference_core(
            &conn,
            WindowsCodexTextPreference::NativeThread,
            false,
            |action, _| log3.borrow_mut().push(action.to_string()),
        )
        .unwrap();
        assert!(!changed, "相同显式值是 no-op");
        assert_eq!(log.borrow().len(), 1, "no-op 不重复留审计");

        // 另一个键独立。
        let log4 = log.clone();
        set_windows_codex_text_preference_core(
            &conn,
            WindowsCodexTextPreference::IpcTextCompat,
            true,
            |action, _| log4.borrow_mut().push(action.to_string()),
        )
        .unwrap();
        assert_eq!(
            crate::database::dao::settings::get_setting_conn(&conn, KEY_CODEX_WINDOWS_IPC_TEXT_COMPAT)
                .as_deref(),
            Some("true")
        );

        // 未知 kind 被拒。
        assert_eq!(
            WindowsCodexTextPreference::from_wire_name("remote.codex_auto_adapt"),
            None,
            "不接受任意 KV 键"
        );
        assert_eq!(
            WindowsCodexTextPreference::from_wire_name("native_thread"),
            Some(WindowsCodexTextPreference::NativeThread)
        );
        assert_eq!(
            WindowsCodexTextPreference::from_wire_name("ipc_text_compat"),
            Some(WindowsCodexTextPreference::IpcTextCompat)
        );
    }

    /// 状态装配形状：`remote_status.codexWindowsText.preferences.{nativeThread,
    /// ipcTextCompat}.{effective, explicit}`。
    #[test]
    fn codex_windows_text_status_payload_shape() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let mut st = serde_json::json!({});
        apply_windows_codex_text_status(&mut st, &conn);
        assert_eq!(
            st["codexWindowsText"]["preferences"]["nativeThread"]["effective"],
            serde_json::json!(true),
            "缺省开"
        );
        assert_eq!(
            st["codexWindowsText"]["preferences"]["nativeThread"]["explicit"],
            serde_json::json!(null)
        );
        assert_eq!(
            st["codexWindowsText"]["preferences"]["ipcTextCompat"]["effective"],
            serde_json::json!(false),
            "缺省关"
        );
        assert_eq!(
            st["codexWindowsText"]["preferences"]["ipcTextCompat"]["explicit"],
            serde_json::json!(null)
        );

        crate::database::dao::settings::set_setting_conn(&conn, KEY_CODEX_WINDOWS_IPC_TEXT_COMPAT, "true");
        let mut st = serde_json::json!({});
        apply_windows_codex_text_status(&mut st, &conn);
        assert_eq!(
            st["codexWindowsText"]["preferences"]["ipcTextCompat"]["effective"],
            serde_json::json!(true)
        );
        assert_eq!(
            st["codexWindowsText"]["preferences"]["ipcTextCompat"]["explicit"],
            serde_json::json!(true)
        );
    }

    /// **读取不可证 ≠ 缺键**：无 `settings` 表时 checked read 必须报错，
    /// 不得洗成缺省偏好（缺省伪装成用户的显式选择 = 谎报）。
    #[test]
    fn codex_windows_text_settings_read_failure_is_not_a_missing_key() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        assert!(
            read_windows_codex_text_settings_conn(&conn).is_err(),
            "无 settings 表时读取必须不可证"
        );
        let mut st = serde_json::json!({});
        apply_windows_codex_text_status(&mut st, &conn);
        assert_eq!(
            st["codexWindowsText"]["settingsUnavailable"],
            serde_json::json!(true)
        );
        assert!(
            st["codexWindowsText"].get("preferences").is_none(),
            "不可证时不得伪造缺省偏好"
        );
    }

    /// 设置快照（策略层入口）：不可证时返回 `Err`，绝不洗成缺省。
    #[test]
    fn codex_windows_text_snapshot_reports_unavailable() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        assert!(windows_codex_text_snapshot_conn(&conn, 7).is_err());

        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let snap = windows_codex_text_snapshot_conn(&conn, 7).unwrap();
        assert_eq!(snap.epoch, 7);
        assert!(snap.native_thread.effective);
        assert_eq!(snap.native_thread.explicit, None);
        assert!(!snap.ipc_text_compat.effective);
        assert_eq!(snap.ipc_text_compat.explicit, None);
        assert!(snap.requests_native_priority(), "缺省请求原生优先");
        assert!(!snap.compat_explicitly_on(), "缺省不触发兼容查询");
    }

    /// 终审 F9/R4：翻转内核的**通知**（notify(bool)）——开启与关闭都通知适配器
    ///（重开 = 补触发取证；关闭 = 重发布翻转），适配器侧按方向分支；本单测钉
    ///「core 恰好通知一次、且 enabled 值如实传递」。适配器侧的实际动作由
    /// codex_ipc_remote 的 r4/r6 集成用例钉住。
    #[test]
    fn toggle_core_notifies_adapter_with_true_value() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let notified = std::rc::Rc::new(std::cell::RefCell::new(Vec::<bool>::new()));
        let n1 = notified.clone();
        toggle_codex_auto_adapt_core(&conn, false, |_, _| {}, |en| n1.borrow_mut().push(en));
        let n2 = notified.clone();
        toggle_codex_auto_adapt_core(&conn, true, |_, _| {}, |en| n2.borrow_mut().push(en));
        assert_eq!(
            *notified.borrow(),
            vec![false, true],
            "每次翻转恰好一次通知、enabled 值如实传递"
        );
    }

    /// 三终端语言自适应（C-3）：推送命令的值集闸门——"zh"/"en" 之外一律 Err
    /// （Rust 只存不判）。只测拒收路径：Ok 路径写全局 STATE，单测不触
    /// （内存源推送次序语义由 language::tests 的 LanguageSource 用例覆盖）
    #[test]
    fn set_desktop_language_rejects_values_outside_c1_set() {
        assert!(set_desktop_language("fr".to_string()).is_err());
        assert!(
            set_desktop_language("ZH".to_string()).is_err(),
            "大小写变体不收"
        );
        assert!(set_desktop_language(String::new()).is_err());
        assert!(set_desktop_language("zh-CN".to_string()).is_err());
    }

    // ==== Task 4 生命周期接线：纯逻辑测试 ====
    // 零污染约束：不触真实 ~/.tuvis/tuvis.db、不绑端口、不真正 start_server()。
    // (a)(b) 测的是从 bind_and_port / remote_status 抽出的纯函数内核（DB 读取留在薄壳里）。

    /// (a) bind_and_port 的解析内核：无设置 / 坏端口字符串的回落行为。
    /// M2-R3：bind 值域校验——非法地址字符串一律 Err（端口回落行为保持不变）
    #[test]
    fn parse_bind_falls_back_on_missing_or_bad_port() {
        // 无任何设置 → loopback + 默认端口
        assert_eq!(
            parse_bind(None, None).unwrap(),
            ("127.0.0.1".to_string(), DEFAULT_PORT)
        );
        // 端口非数字 → 回落默认端口
        assert_eq!(
            parse_bind(Some("0.0.0.0"), Some("not-a-port")).unwrap(),
            ("0.0.0.0".to_string(), DEFAULT_PORT)
        );
        // 端口越界（> u16::MAX）→ 同样回落
        assert_eq!(
            parse_bind(Some("0.0.0.0"), Some("99999")).unwrap(),
            ("0.0.0.0".to_string(), DEFAULT_PORT)
        );
        // 合法端口被采用
        assert_eq!(
            parse_bind(Some("127.0.0.1"), Some("9421")).unwrap(),
            ("127.0.0.1".to_string(), 9421)
        );
        // bind 缺失但端口合法：bind 回落、端口采用
        assert_eq!(
            parse_bind(None, Some("8080")).unwrap(),
            ("127.0.0.1".to_string(), 8080)
        );
    }

    /// (a-2) M2-R3：bind 值域校验——解析失败的地址串必须 Err（不得静默透传给绑定/安全门）
    #[test]
    fn parse_bind_rejects_invalid_bind_address() {
        for bad in [
            "not-an-address",
            "999.1.1.1",
            "http://evil",
            "192.168.1.5:9420",
            "",
        ] {
            let r = parse_bind(Some(bad), Some("9420"));
            assert!(r.is_err(), "非法 bind {bad:?} 必须被拒绝");
            assert!(
                r.unwrap_err().contains(bad),
                "错误信息必须回显非法值便于用户定位"
            );
        }
        // 合法形态不误拒：IPv4 / IPv6 / localhost
        for good in [
            "127.0.0.1",
            "0.0.0.0",
            "192.168.1.5",
            "::",
            "::1",
            "fe80::1",
            "localhost",
        ] {
            assert!(
                parse_bind(Some(good), Some("9420")).is_ok(),
                "合法 bind {good:?} 不得被拒绝"
            );
        }
    }

    /// (a-3) M2-R3：对外判定内核——四分支（:: / 具体网卡 IP / 0.0.0.0 / 白名单）
    /// 白名单 = 仅内环可达（127.0.0.1 / localhost / ::1 / 127.0.0.0-8）；其余合法地址
    /// （含未指定地址 :: 与 0.0.0.0、任意网卡 IP）一律视为对外、必须过 ack 门
    #[test]
    fn is_external_bind_four_branches() {
        // 对外三支
        assert!(
            is_external_bind("::"),
            "未指定 IPv6 地址监听全部 v6 接口，属对外"
        );
        assert!(
            is_external_bind("192.168.1.5"),
            "具体网卡 IP 对局域网可达，属对外（旧实现只认 0.0.0.0 字面量，是绕过口）"
        );
        assert!(is_external_bind("0.0.0.0"), "通配绑定属对外");
        // 白名单支：仅内环
        assert!(!is_external_bind("127.0.0.1"));
        assert!(!is_external_bind("localhost"));
        assert!(
            !is_external_bind("::1"),
            "::1 是 IPv6 内环，不可从局域网到达"
        );
        assert!(!is_external_bind("127.0.0.2"), "127.0.0.0/8 整段都是内环");
    }

    /// (b) 局域网候选的门控内核：仅 0.0.0.0（对外）模式给出候选，loopback / 具体地址绑定恒空。
    /// M2-R2：条目是**完整可直达 URL**（http://{ip}:{port}/m），与前端 fixture
    /// （tests/remote/api.test.ts 的 lanUrls 形态）及设置页「展示 + 复制即用」对齐
    #[test]
    fn lan_urls_only_for_wildcard_bind_and_full_url_shape() {
        let ips = vec!["192.168.1.5".to_string(), "10.0.0.2".to_string()];
        assert_eq!(
            lan_urls_for("0.0.0.0", ips.clone(), 9420),
            vec![
                "http://192.168.1.5:9420/m".to_string(),
                "http://10.0.0.2:9420/m".to_string()
            ],
            "0.0.0.0 模式应给出完整可直达 URL（手机复制即用）"
        );
        assert!(
            lan_urls_for("127.0.0.1", ips.clone(), 9420).is_empty(),
            "loopback 模式必须返回空 Vec"
        );
        assert!(
            lan_urls_for("192.168.1.5", ips, 9420).is_empty(),
            "具体地址绑定不属于对外候选场景"
        );
    }

    /// (c-1) toggle 内核的失败回滚（终审修复轮）：开启分支 start 失败（TLS 门拒绝 /
    /// 端口被占）必须把 SSOT 回滚为 false 再原样传出 Err——否则 DB 残留 enabled=true
    /// 而服务器没起，设置页重进显示 ON（状态撒谎）。零污染：SSOT 写入与启停均为
    /// 记录调用的假闭包，不触真实 ~/.tuvis/tuvis.db、不绑端口、不碰 SERVER_HANDLE
    #[test]
    fn toggle_core_rolls_back_ssot_when_start_fails() {
        // C4：成功开启/关闭都要唤醒 ZCode 自动连接 worker；启动失败不得唤醒。
        let mut woke = 0;
        // (1) 开启失败：先写 true，start 报错后回滚 false，Err 原样传出
        let mut log: Vec<&str> = vec![];
        let r = toggle_core(
            true,
            |v| log.push(if v { "set=true" } else { "set=false" }),
            || Err("对外绑定需先确认已配置 TLS 反向代理（remote_confirm_public）".into()),
            || panic!("开启分支不得触发 stop"),
            || woke += 1,
        );
        assert!(r.is_err(), "start 失败必须把 Err 传出去");
        assert_eq!(
            log,
            vec!["set=true", "set=false"],
            "启动失败必须把 SSOT 回滚为 false"
        );
        assert_eq!(woke, 0, "开启失败不得唤醒自动连接");

        // (2) 开启成功：SSOT 保持 true，不回滚
        let mut log: Vec<&str> = vec![];
        let r = toggle_core(
            true,
            |v| log.push(if v { "set=true" } else { "set=false" }),
            || Ok(()),
            || panic!("开启分支不得触发 stop"),
            || woke += 1,
        );
        assert!(r.is_ok());
        assert_eq!(log, vec!["set=true"], "成功路径不得回滚 SSOT");
        assert_eq!(woke, 1, "开启成功必须唤醒 ZCode 自动连接 worker");

        // (3) 关闭：SSOT 写 false + 触发 stop，不触发 start
        let mut log: Vec<&str> = vec![];
        let mut stopped = false;
        let r = toggle_core(
            false,
            |v| log.push(if v { "set=true" } else { "set=false" }),
            || panic!("关闭分支不得触发 start"),
            || stopped = true,
            || woke += 1,
        );
        assert!(r.is_ok());
        assert!(stopped, "关闭必须触发 stop");
        assert_eq!(log, vec!["set=false"], "关闭路径 SSOT 直接写 false");
        assert_eq!(
            woke, 2,
            "关闭同样唤醒 worker（现查 remote.enabled=false 不连接）"
        );
    }

    /// (c-2) remote_status 的 enabled 校准内核（终审修复轮）：DB 声明与句柄存活
    /// 两者缺一不可——DB=true 但句柄死（启动失败残留 / 任务自退）按未启用展示，
    /// SSOT 与现实背离时以现实为准
    #[test]
    fn status_enabled_requires_db_and_live_handle() {
        assert!(status_enabled(true, true), "DB 开 + 句柄活 → 正常 ON");
        assert!(
            !status_enabled(true, false),
            "DB 开但句柄死 → 按未启用展示（SSOT 与现实校准）"
        );
        assert!(!status_enabled(false, true), "DB 关 → OFF，句柄活也不算");
        assert!(!status_enabled(false, false), "DB 关 + 句柄死 → OFF");
    }

    /// (a-佐证) spawn 用法裁决的运行时证据：本测试线程**不进入任何 tokio runtime
    /// 上下文**，与 lib.rs `.setup()` 主线程同境——裸 `tokio::spawn` 在此会 panic
    ///（no reactor running），而 `tauri::async_runtime::spawn`（内部先 enter 再
    /// spawn，tauri async_runtime.rs `Runtime::spawn`）必须正常工作。同时锁定句柄
    /// `abort()` 能力（stop_server 依赖 SERVER_HANDLE 存此类型）。
    /// **终审 R4 更正**：sync tauri 命令线程的 runtime 语境**取决于执行路径**
    ///（Blocking 池内不保证 enter——Gate D 复核指出旧注释「与 sync 命令线程同境/
    /// 必无语境」与实现细节相悖）——因此**任何入口都不得依赖调用线程的 runtime
    /// 语境**，一律用 `tauri::async_runtime::spawn`（见
    /// `DesktopIpcAdapter::notify_auto_adapt_changed`）。
    #[test]
    fn async_runtime_spawn_works_without_runtime_context() {
        let h = tauri::async_runtime::spawn(async { 41 + 1 });
        assert_eq!(
            tauri::async_runtime::block_on(h).unwrap(),
            42,
            "无 runtime 上下文的线程上 spawn 的任务应在 tauri 全局 runtime 上完成"
        );
        // 对已完成任务 abort 是文档化 no-op——无论 abort 与任务完成谁先到，此段都不 panic
        let h2 = tauri::async_runtime::spawn(async {});
        h2.abort();
        let _ = tauri::async_runtime::block_on(h2);
    }

    // ==== M3 Task 2：P7 修正（0.0.0.0 主显示地址改局域网 IP）====
    // 计划里的测试名 url_uses_lan_ip_when_bound_to_all_interfaces 保留，断言落在纯函数
    // display_url_for 上——零污染裁决（延续 Task 1）：brief 原稿直调 remote_status 前
    // set_setting(KEY_BIND, ...) 会写真实 ~/.tuvis/tuvis.db，禁止；display_url_for 是
    // remote_status 装配 url 字段的可测内核（DB/网络读取留在薄壳里）

    /// 计划测试名保留：0.0.0.0 通配绑定时主显示 url 必须落到可拨号的局域网 IP
    /// （M2 用户实测 0.0.0.0 地址本身不可连），四分支全覆盖：
    ///   1. 0.0.0.0 + 有局域网 IP → 取第一个；
    ///   2. 0.0.0.0 + 无局域网 IP（离线/无路由）→ 回落 127.0.0.1；
    ///   3. 具体网卡 IP 绑定 → 原样（本身可达）；
    ///   4. loopback 绑定 → 原样
    #[test]
    fn url_uses_lan_ip_when_bound_to_all_interfaces() {
        // 1) 通配绑定 + 局域网候选命中 → 首个 IP
        assert_eq!(
            display_url_for(
                "0.0.0.0",
                9420,
                vec!["192.168.1.5".into(), "10.0.0.2".into()]
            ),
            "http://192.168.1.5:9420/m",
            "0.0.0.0 主显示地址必须为可拨号的局域网 IP（取首个）"
        );
        // 2) 通配绑定 + 枚举失败 → 回落 loopback（不把 0.0.0.0 拼进 url）
        assert_eq!(
            display_url_for("0.0.0.0", 9420, vec![]),
            "http://127.0.0.1:9420/m",
            "无局域网候选时回落 127.0.0.1"
        );
        // 3) 具体网卡 IP 绑定 → 原样透传
        assert_eq!(
            display_url_for("192.168.1.5", 9420, vec![]),
            "http://192.168.1.5:9420/m"
        );
        // 4) loopback 绑定 → 原样透传
        assert_eq!(
            display_url_for("127.0.0.1", 9420, vec![]),
            "http://127.0.0.1:9420/m"
        );
    }

    /// Bug 7（M3 验收）：LAN 候选合并内核——UDP 默认路由恒首位、去重保序、
    /// 回环剔除、UDP 空时枚举兜底（消灭回落 127.0.0.1 的主场景）。
    /// 2026-09-16 起候选带网卡名（设置页逐条标注）
    #[test]
    fn merge_lan_candidates_orders_dedups_and_falls_back() {
        fn cands(list: &[(&str, &str)]) -> Vec<(String, String)> {
            list.iter()
                .map(|(ip, iface)| (ip.to_string(), iface.to_string()))
                .collect()
        }
        // UDP 优先 + 去重保序（枚举中的同 IP 不重复入列）
        assert_eq!(
            merge_lan_candidates(
                Some("192.168.1.5".into()),
                cands(&[
                    ("192.168.1.5", "WLAN"),
                    ("10.0.0.2", "以太网"),
                    ("172.16.0.3", "虚拟网卡"),
                ])
            ),
            cands(&[
                ("192.168.1.5", "WLAN"),
                ("10.0.0.2", "以太网"),
                ("172.16.0.3", "虚拟网卡"),
            ])
        );
        // 回环 / 非法串 / 非 IPv4 剔除
        assert_eq!(
            merge_lan_candidates(
                Some("127.0.0.1".into()),
                cands(&[
                    ("127.0.0.1", "Loopback"),
                    ("10.0.0.2", "以太网"),
                    ("not-an-ip", "x"),
                    ("::1", "v6"),
                ])
            ),
            cands(&[("10.0.0.2", "以太网")])
        );
        // UDP 探测失败（None）→ 枚举兜底（旧实现此场景恒空表 → 回落 127.0.0.1）
        assert_eq!(
            merge_lan_candidates(None, cands(&[("192.168.1.5", "WLAN")])),
            cands(&[("192.168.1.5", "WLAN")])
        );
        // 双双为空 → 空表（display_host_for 仍回落 127.0.0.1 作最后兜底）
        assert!(merge_lan_candidates(None, vec![]).is_empty());
        // UDP 只探到回环（无外网路由的隔离网段）→ 剔除后由枚举兜底
        assert_eq!(
            merge_lan_candidates(Some("127.0.0.1".into()), cands(&[("10.0.0.9", "以太网")])),
            cands(&[("10.0.0.9", "以太网")])
        );
        // UDP 命中的 IP 不在枚举里（罕见：枚举与探测时序不一致）→ 网卡名留空
        // （前端本地化兜底），不得因缺名丢候选
        assert_eq!(
            merge_lan_candidates(Some("192.168.9.9".into()), cands(&[("10.0.0.2", "以太网")])),
            cands(&[("192.168.9.9", ""), ("10.0.0.2", "以太网")])
        );
    }

    /// (c) 陈旧句柄自愈（评审 Important 修复的行为锁定）：经 `start_server_core` 的
    /// **真实分支**驱动（而非只测谓词——那样把查重还原成 is_some 的变异测不出来）。
    /// 零污染：SERVER_HANDLE / STATE 全局不被触碰——句柄槽是局部变量，设置读取与
    /// spawn 均为注入的假闭包（不读真实 ~/.tuvis/tuvis.db、不绑任何端口）；pending 任务
    /// 用 abort 清理。锁定的行为矩阵（变异锚点：把核心查重还原为 `is_some` 时
    /// case 2 必红）：
    ///   1. 运行中句柄 → 幂等跳过（不 spawn、不读设置）；
    ///   2. 已完成句柄（服务器自退残留）→ 视为不存在：取走旧句柄并重新 spawn（自愈）；
    ///   3. None → 正常 spawn；
    ///   4. 安全门未因抽核移位：0.0.0.0 且未确认 ack → Err 且不 spawn。
    #[test]
    fn start_server_core_self_heals_finished_handle_and_skips_live_one() {
        // ---- case 1: 运行中句柄 → 幂等跳过（假闭包 panic 证明确实未被调用）----
        let live = tauri::async_runtime::spawn(std::future::pending::<()>());
        let mut slot = Some(live);
        let r = start_server_core(
            &mut slot,
            || panic!("幂等跳过不得读取设置"),
            || panic!("幂等跳过不得读取 ack"),
            |_, _| panic!("幂等跳过不得 spawn"),
        );
        assert!(!r.unwrap(), "运行中句柄必须幂等跳过");
        slot.as_ref().unwrap().abort(); // 清理 pending 任务

        // ---- case 2: 已完成句柄 → 自愈（本轮修复的核心分支）----
        // spawn 一个立即返回的空任务，自旋等它真正结束（不能用 block_on——那会消费句柄）
        let done = tauri::async_runtime::spawn(async {});
        let mut waited = 0u32;
        while !done.inner().is_finished() {
            assert!(waited < 5000, "空任务 5s 内未结束，测试环境异常");
            std::thread::sleep(std::time::Duration::from_millis(1));
            waited += 1;
        }
        let mut slot = Some(done);
        let mut spawned = 0usize;
        let r = start_server_core(
            &mut slot,
            || Ok(("127.0.0.1".to_string(), 12345)),
            || None,
            |b, p| {
                spawned += 1;
                assert_eq!((b.as_str(), p), ("127.0.0.1", 12345));
                tauri::async_runtime::spawn(async {}) // 假 spawn：不绑任何端口
            },
        );
        assert!(
            r.unwrap(),
            "已完成句柄必须视为不存在并重新 spawn（自愈），\
             否则服务器自退后重开会静默失效"
        );
        assert_eq!(spawned, 1, "自愈后必须恰好 spawn 一次");
        assert!(slot.is_some(), "新句柄应写回槽位");
        slot.as_ref().unwrap().abort(); // 清理假任务

        // ---- case 3: None → 正常 spawn ----
        let mut slot: Option<tauri::async_runtime::JoinHandle<()>> = None;
        let mut spawned = 0usize;
        let r = start_server_core(
            &mut slot,
            || Ok(("127.0.0.1".to_string(), DEFAULT_PORT)),
            || panic!("loopback 绑定不应读取 ack"),
            |_, _| {
                spawned += 1;
                tauri::async_runtime::spawn(async {})
            },
        );
        assert!(r.unwrap(), "无句柄应正常 spawn");
        assert_eq!(spawned, 1);
        assert!(slot.is_some(), "新句柄应写回槽位");
        slot.as_ref().unwrap().abort();

        // ---- case 4: 安全门未移位（M2-R3 判定反转）：一切对外绑定（含具体网卡 IP
        //      与 ::）未确认 ack → Err 且不 spawn；内环白名单不误拦 ----
        for external in ["0.0.0.0", "192.168.1.5", "::", "fe80::1"] {
            let mut slot: Option<tauri::async_runtime::JoinHandle<()>> = None;
            let bind = external.to_string();
            let r = start_server_core(
                &mut slot,
                || Ok((bind.clone(), DEFAULT_PORT)),
                || None,
                |_, _| panic!("未确认对外（{external}）时不得 spawn"),
            );
            assert!(r.is_err(), "对外绑定 {external} 未确认 TLS 前置必须拒绝");
            assert!(slot.is_none(), "被安全门拒绝时不得留下句柄（{external}）");
        }
    }

    // ==== M4 T2 纯函数：在线口径 + 设备上限解析 ====

    #[test]
    fn online_threshold_30s() {
        assert!(is_online(true, 0, 60_000)); // 活跃 SSE 连接：不看 last_seen
        assert!(is_online(false, 40_000, 60_000)); // 20s 前过闸 → 在线
        assert!(!is_online(false, 20_000, 60_000)); // 40s 前过闸 → 离线
    }

    #[test]
    fn max_devices_default_and_clamp() {
        assert_eq!(max_devices_from(None), 10); // M5 A5 用户裁决：默认 3 → 10
        assert_eq!(max_devices_from(Some("1".into())), 1);
        assert_eq!(max_devices_from(Some("10".into())), 10); // 已存值原样（clamp 内）
        assert_eq!(max_devices_from(Some("99".into())), 10); // clamp 上限
        assert_eq!(max_devices_from(Some("x".into())), 10); // 乱串回落默认（A5 起 = 10）
    }

    // ==== M5 A3 评审修复（Minor 6）+ M5 A5 双通道化：隧道快照 → 域名适配器单测 ====
    // 全局态纪律：via_hosts/tunnel_hosts 适配器读 tunnel::SNAPSHOT 全局——触碰该全局
    // 的用例一律持 tunnel::test_sync::TUNNEL_GLOBALS 互斥锁（与 tunnel.rs 快照测试
    // 共享，默认多线程运行下两文件并发触碰会互踩），且用后还原默认值

    /// host_of_board_url 纯函数边界：scheme + 路径、无 scheme、大写+端口归一、空 host
    #[test]
    fn host_of_board_url_extracts_and_normalizes() {
        assert_eq!(
            host_of_board_url("https://q-test.trycloudflare.com/m"),
            Some("q-test.trycloudflare.com".to_string()),
            "常规形态：scheme + 看板路径 → 域名"
        );
        assert_eq!(
            host_of_board_url("mam.example.com/m"),
            Some("mam.example.com".to_string()),
            "无 scheme（防御：快照契约恒含 scheme，解析不炸即可）"
        );
        assert_eq!(
            host_of_board_url("https://Mam.Example.COM:8443/m"),
            Some("mam.example.com".to_string()),
            "大写 + 带端口 → normalize_host 归一（小写 + 剥端口）"
        );
        assert_eq!(host_of_board_url("https:///m"), None, "空 host → None");
        assert_eq!(host_of_board_url(""), None, "空串 → None");
    }

    /// M5 A5 双通道聚合 + M5 P2-c extras 参数化 + §C1 tailscale 第三路：quick/named/tailscale
    /// 各自归集（域名归一）；错误通道不宣称 + **None 哨兵**（fail-closed——零豁免后哨兵仅供
    /// via 保守回落 lan，不再服务任何豁免判定，2026-10-06 §G2）。走内核 via_hosts_from_status
    /// 注入 extras/ts（空表），不读真实 KV
    #[test]
    fn via_hosts_from_snapshot_aggregates_both_channels_and_fails_closed_on_error() {
        use tunnel::TunnelStatus;
        let _g = tunnel::test_sync::TUNNEL_GLOBALS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // 默认态（通道皆空）：名单为空集但**可信**（无通道运行，Some 非哨兵）
        tunnel::set_snapshot(|s| *s = TunnelStatus::default());
        assert_eq!(
            via_hosts_from_status(&tunnel::snapshot(), &[], &Default::default()),
            Some((Vec::new(), Vec::new(), Vec::new()))
        );
        // 三通道同开：各自归集（quick url 故意大写——归一后入表）
        tunnel::set_snapshot(|s| {
            s.quick = tunnel::ChannelStatus {
                running: true,
                url: Some("https://Q-Test.trycloudflare.com/m".into()),
                error: None,
            };
            s.named = tunnel::ChannelStatus {
                running: true,
                url: Some("https://mam.example.com/m".into()),
                error: None,
            };
        });
        let ts_running = tunnel::ChannelStatus {
            running: true,
            url: Some("https://jarvismac-mini.example-tailnet.ts.net/m".into()),
            error: None,
        };
        assert_eq!(
            via_hosts_from_status(&tunnel::snapshot(), &[], &ts_running),
            Some((
                vec!["q-test.trycloudflare.com".to_string()],
                vec!["mam.example.com".to_string()],
                vec!["jarvismac-mini.example-tailnet.ts.net".to_string()]
            ))
        );
        // 错误通道不宣称 + **哨兵**：任一隧道通道错误 → via 判定收 None
        // （错误/未知态绝不给 via 提供「本机」判定依据，2026-09-18 实测误标根因）
        tunnel::set_snapshot(|s| {
            s.quick.error = Some("cloudflared 启动失败".into());
        });
        assert_eq!(
            via_hosts_from_snapshot(),
            None,
            "名单不可信 → None 哨兵（via 判定侧保守标 lan，绝不判本机）"
        );
        // 还原默认快照（用后即还，不污染其它测试）
        tunnel::set_snapshot(|s| *s = TunnelStatus::default());
        // tailscale 错误只收空**自己那一路**（错误通道不宣称），不牵连隧道两路的
        // via 标注——tailscale 快照独立于隧道快照，互不构成对方「名单不可信」的证据
        let ts_errored = tunnel::ChannelStatus {
            running: false,
            url: None,
            error: Some("tailscale 待登录".into()),
        };
        assert_eq!(
            via_hosts_from_status(&tunnel::snapshot(), &[], &ts_errored),
            Some((Vec::new(), Vec::new(), Vec::new()))
        );
        let ts_active = tunnel::ChannelStatus {
            running: true,
            url: Some("https://x.example-tailnet.ts.net/m".into()),
            error: None,
        };
        assert_eq!(
            via_hosts_from_status(&tunnel::snapshot(), &[], &ts_active),
            Some((
                Vec::new(),
                Vec::new(),
                vec!["x.example-tailnet.ts.net".to_string()]
            ))
        );
    }

    /// §G5 / 评审 A-I2：**限速信任声明源**（生产接线）只登记 Cloudflare 系两路
    /// （权威头 `CF-Connecting-IP`）——tailscale 第三路即使 running 也不进表（Funnel
    /// 无 CF 边缘，同名头可被任意伪造）；名单不可信（via 内核的 None 哨兵）→
    /// **零声明**（回环来源一律全局桶，fail-closed）。
    /// 变异锚点：把 ts 并进声明表、或哨兵态仍给声明，本测试必红。
    #[test]
    fn rate_bucket_channels_declare_only_cloudflare_and_fail_closed_on_sentinel() {
        use tunnel::{ChannelStatus, TunnelStatus};
        let _g = tunnel::test_sync::TUNNEL_GLOBALS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // 哨兵态（任一隧道通道错误）→ 零声明
        tunnel::set_snapshot(|s| {
            s.quick.error = Some("cloudflared 启动失败".into());
        });
        assert_eq!(
            rate_bucket_channels_from_snapshot(),
            Vec::new(),
            "名单不可信 → 零声明（fail-closed）"
        );
        // 正常态（quick/named 在跑）：只声明这两路，且域名归一生效
        tunnel::set_snapshot(|s| {
            *s = TunnelStatus::default();
            s.quick = ChannelStatus {
                running: true,
                url: Some("https://Q-Test.trycloudflare.com/m".into()),
                error: None,
            };
            s.named = ChannelStatus {
                running: true,
                url: Some("https://mam.example.com/m".into()),
                error: None,
            };
        });
        let chans = rate_bucket_channels_from_snapshot();
        // ts 快照读真实静态（本测试不注入它）：只断言"表里绝无 ts 域名 / 非 CF 通道"，
        // 故对测试执行顺序与真实 ts 运行态都不敏感
        assert_eq!(chans.len(), 2, "只有 Cloudflare 两路（tailscale 不在其列）");
        assert_eq!(chans[0].name, "quick");
        assert_eq!(chans[0].hosts, vec!["q-test.trycloudflare.com".to_string()]);
        assert_eq!(chans[1].name, "named");
        assert_eq!(chans[1].hosts, vec!["mam.example.com".to_string()]);
        for c in &chans {
            assert_eq!(
                c.authoritative_header,
                gate::CF_AUTHORITATIVE_HEADER,
                "权威头按通道静态声明（实测背书的那一个）"
            );
            assert!(
                c.hosts.iter().all(|h| !h.ends_with(".ts.net")),
                "tailscale 域名绝不进限速声明表"
            );
        }
        // 还原默认快照（用后即还，不污染其它测试）
        tunnel::set_snapshot(|s| *s = TunnelStatus::default());
    }

    /// A-M7：`via_hosts_from_status` 两条随测试删除而零覆盖的分支（补覆盖）：
    /// ① 隧道通道 **running 而 url 缺失** → None 哨兵（cloudflared 不打印横幅时域名
    ///    解析不到 ⇒ 名单不可信，绝不保守成"空名单但可信"）；
    /// ② **named 无 url 但有记忆/手填地址**（extras 非空）→ 名单仍可信（Some），
    ///    其余两路的 via 标注不被牵连。
    /// 语义如实记录：extras 在现行实现里只作"域名已知"判据、**不并入返回名单**
    /// （channel_hosts 只从快照 url 归集）——这与重构前内核一致（cf9a369 起），
    /// 故"记忆域名本身仍标 lan"是既有行为，不在本批范围。
    /// 变异锚点：删掉 missing_url_while_running 判据 → ①/①b 档红；忽略 extra_named
    /// → ② 档红。
    #[test]
    fn via_hosts_from_status_covers_missing_url_and_named_extras() {
        use tunnel::{ChannelStatus, TunnelStatus};
        let running_no_url = ChannelStatus {
            running: true,
            url: None,
            error: None,
        };
        let ts_running = ChannelStatus {
            running: true,
            url: Some("https://x.example-tailnet.ts.net/m".into()),
            error: None,
        };
        // ① quick 在跑而 url 缺失 → None
        let quick_broken = TunnelStatus {
            quick: running_no_url.clone(),
            named: ChannelStatus::default(),
        };
        assert_eq!(
            via_hosts_from_status(&quick_broken, &[], &ChannelStatus::default()),
            None,
            "quick 运行中而 url 缺失 → 名单不可信（None 哨兵）"
        );
        // ①b named 在跑而 url 缺失且**无**兜底地址 → None
        let named_broken = TunnelStatus {
            quick: ChannelStatus::default(),
            named: running_no_url.clone(),
        };
        assert_eq!(
            via_hosts_from_status(&named_broken, &[], &ChannelStatus::default()),
            None,
            "named 运行中而 url 缺失且无记忆地址兜底 → None"
        );
        // ② 同名场景但**有**记忆/手填地址：域名视为已知 → Some，且 quick/tailscale
        //    两路的标注不被 named 的缺 url 牵连（若整体收 None，则一切回落 lan）
        let quick_ok = TunnelStatus {
            quick: ChannelStatus {
                running: true,
                url: Some("https://Q-Test.trycloudflare.com/m".into()),
                error: None,
            },
            named: running_no_url,
        };
        let extras = vec!["mam.remembered.com".to_string()];
        let (q, n, t) = via_hosts_from_status(&quick_ok, &extras, &ts_running)
            .expect("有兜底地址 ⇒ 名单可信（Some）");
        assert_eq!(
            q,
            vec!["q-test.trycloudflare.com".to_string()],
            "quick 照常归集"
        );
        assert_eq!(
            n,
            Vec::<String>::new(),
            "named 自身无 url ⇒ 该路无域名可宣称（extras 只作判据、不并入名单）"
        );
        // 边界锁定（修复轮 2 顺带项②的裁决）：限速**信任**表绝不消费记忆/手填域名——
        // 展示侧要不要并入 extras 是产品取舍（本批裁决不并入，理由见 via_hosts_from_status
        // 注释），但信任侧必须只认「快照里实际在跑的域名」。变异锚点：把 extras 并入
        // 返回名单（或让信任路径传 extras）→ 下面的断言必红。
        let declared = gate::cloudflare_rate_channels(q.clone(), n.clone());
        assert!(
            declared
                .iter()
                .all(|c| !c.hosts.contains(&"mam.remembered.com".to_string())),
            "记忆域名绝不进限速信任表: {declared:?}"
        );
        assert!(
            declared
                .iter()
                .any(|c| c.hosts.contains(&"q-test.trycloudflare.com".to_string())),
            "实际在跑的域名照常声明（对照，证明断言不是空转）"
        );
        assert_eq!(
            t,
            vec!["x.example-tailnet.ts.net".to_string()],
            "tailscale 第三路照常归集"
        );
        assert_eq!(
            gate::classify_via("x.example-tailnet.ts.net", &q, &n, &t),
            "tailscale",
            "行为可见：extras 兜底保住了其余两路的 via 标注"
        );
        // ②b 非运行态（running=false + url=Some）不触发 url 缺失判据：照常归集
        let idle_with_url = TunnelStatus {
            quick: ChannelStatus::default(),
            named: ChannelStatus {
                running: false,
                url: Some("https://mam.example.com/m".into()),
                error: None,
            },
        };
        assert_eq!(
            via_hosts_from_status(&idle_with_url, &[], &ChannelStatus::default()),
            Some((Vec::new(), vec!["mam.example.com".to_string()], Vec::new())),
            "只有 running 才谈得上「运行中缺 url」"
        );
    }

    /// first_available_tunnel_url（legacy 单地址聚合口径）：quick 优先；错误通道不宣称；
    /// 双皆空 → None
    #[test]
    fn first_available_tunnel_url_prefers_quick_and_skips_errored() {
        use tunnel::{ChannelStatus, TunnelStatus};
        let mk = |u: Option<&str>, e: Option<&str>| ChannelStatus {
            running: false,
            url: u.map(str::to_string),
            error: e.map(str::to_string),
        };
        // 双开 → quick 优先
        let t = TunnelStatus {
            quick: mk(Some("https://q.trycloudflare.com/m"), None),
            named: mk(Some("https://mam.example.com/m"), None),
        };
        assert_eq!(
            first_available_tunnel_url(&t).as_deref(),
            Some("https://q.trycloudflare.com/m")
        );
        // quick 错误 → 回落 named（错误通道不宣称）
        let t = TunnelStatus {
            quick: mk(Some("https://q.trycloudflare.com/m"), Some("挂了")),
            named: mk(Some("https://mam.example.com/m"), None),
        };
        assert_eq!(
            first_available_tunnel_url(&t).as_deref(),
            Some("https://mam.example.com/m")
        );
        // 双皆空 / 双皆错 → None
        assert_eq!(first_available_tunnel_url(&TunnelStatus::default()), None);
        let t = TunnelStatus {
            quick: mk(None, Some("挂了")),
            named: mk(None, Some("也挂了")),
        };
        assert_eq!(first_available_tunnel_url(&t), None);
    }

    // ==== M4 T4 托盘展示纯核 ====

    /// B-M10 **变异锚点**：托盘地址优先序——**已验证的 tailscale 固定地址优先**
    /// （它是永久地址，§C1 输入输出表的「托盘可复制」），否则回落既有优先序；
    /// **未验证的 tailscale 地址绝不上托盘**（§C3 要求 2：不许把打不开的地址摆给用户）。
    /// 变异自证：删掉 reach 门（只要 running+url 就给 ts 地址）→ ②③④档必红。
    #[test]
    fn tray_url_prefers_verified_tailscale_and_never_unverified() {
        use tailscale::Reachability;
        use tunnel::{ChannelStatus, TunnelStatus};
        let ts_ready = ChannelStatus {
            running: true,
            url: Some("https://jarvismac-mini.example-tailnet.ts.net/m".into()),
            error: None,
        };
        let quick = TunnelStatus {
            quick: ChannelStatus {
                running: true,
                url: Some("https://q.trycloudflare.com/m".into()),
                error: None,
            },
            named: ChannelStatus::default(),
        };
        // ① Verified + running + url → 固定地址优先（胜过 quick 的临时地址）
        assert_eq!(
            tray_url_from(&quick, &ts_ready, &Reachability::Verified).as_deref(),
            Some("https://jarvismac-mini.example-tailnet.ts.net/m"),
            "已验证的固定地址是永久地址，优先上托盘"
        );
        // ② 非 Verified（Unverified / Verifying / RecordPending / Recovering / Failed）
        // → **绝不上托盘**，回落既有优先序。M6（2026-10-07 评审）：旧注释只列三态、
        // 旧用例也只压三态，而判据是 `matches!(Verified)`——两个新态一并压上，
        // 让"注释所列 = 用例所压 = 代码判据"三处同集
        for reach in [
            Reachability::Unverified,
            Reachability::Verifying,
            Reachability::RecordPending { republish: false },
            Reachability::RecordPending { republish: true },
            Reachability::Recovering,
            Reachability::Failed {
                reason: "公网解析不到该地址".into(),
            },
        ] {
            assert_eq!(
                tray_url_from(&quick, &ts_ready, &reach).as_deref(),
                Some("https://q.trycloudflare.com/m"),
                "未验证的固定地址不得上托盘（回落隧道地址）"
            );
            assert_eq!(
                tray_url_from(&TunnelStatus::default(), &ts_ready, &reach),
                None,
                "未验证且无其他通道 → 不给地址（绝不谎报可用）"
            );
        }
        // ③ 校验通过但快照不在运行 / 带错误 → 同样不上托盘
        let ts_idle = ChannelStatus {
            running: false,
            ..ts_ready.clone()
        };
        assert_eq!(
            tray_url_from(&quick, &ts_idle, &Reachability::Verified).as_deref(),
            Some("https://q.trycloudflare.com/m"),
            "通道没跑（快照复位）→ 校验态不作数"
        );
        let ts_errored = ChannelStatus {
            running: true,
            url: Some("https://x.example-tailnet.ts.net/m".into()),
            error: Some("读取 Funnel 状态失败".into()),
        };
        assert_eq!(
            tray_url_from(&quick, &ts_errored, &Reachability::Verified).as_deref(),
            Some("https://q.trycloudflare.com/m"),
            "错误通道不宣称（既有口径）"
        );
        // ④ Verified + running 但地址缺失 → 回落（不造空串）
        let ts_no_url = ChannelStatus {
            running: true,
            url: None,
            error: None,
        };
        assert_eq!(
            tray_url_from(
                &TunnelStatus::default(),
                &ts_no_url,
                &Reachability::Verified
            ),
            None
        );
    }

    /// 托盘展示纯核：隧道开（地址有效）→ (true, 隧道地址)；无隧道 → (true,
    /// 绑定口径地址)；enabled=false → (false, 空串)——无服务可连时不给地址
    /// （托盘地址项据此禁用并展示占位「—」）
    #[test]
    fn tray_display_prefers_tunnel_url() {
        // 隧道开 → 隧道地址优先（T1a 同口径）
        assert_eq!(
            tray_display_from(
                true,
                Some("https://mam.example.asia".into()),
                "http://192.168.1.5:9420/m".into()
            ),
            (true, "https://mam.example.asia".into())
        );
        // 开且无隧道 → 绑定口径地址
        assert_eq!(
            tray_display_from(true, None, "http://192.168.1.5:9420/m".into()),
            (true, "http://192.168.1.5:9420/m".into())
        );
        // 关 → 不给地址（enabled=false 时隧道/绑定地址一并丢弃）
        assert_eq!(
            tray_display_from(false, None, "http://127.0.0.1:9420/m".into()),
            (false, String::new())
        );
        // B-M10 组合（未验证的固定地址不得上托盘）：tray_url_from 只认 Verified，
        // 未验证时回落既有优先序——宁可给局域网口径地址，也不给一个打不开的固定地址
        use tailscale::Reachability;
        use tunnel::{ChannelStatus, TunnelStatus};
        let ts_ready = ChannelStatus {
            running: true,
            url: Some("https://jarvismac-mini.example-tailnet.ts.net/m".into()),
            error: None,
        };
        assert_eq!(
            tray_display_from(
                true,
                tray_url_from(
                    &TunnelStatus::default(),
                    &ts_ready,
                    &Reachability::Unverified
                ),
                "http://192.168.1.5:9420/m".into()
            ),
            (true, "http://192.168.1.5:9420/m".into()),
            "未验证的固定地址不得上托盘（回落绑定口径地址）"
        );
        assert_eq!(
            tray_display_from(
                true,
                tray_url_from(&TunnelStatus::default(), &ts_ready, &Reachability::Verified),
                "http://192.168.1.5:9420/m".into()
            ),
            (
                true,
                "https://jarvismac-mini.example-tailnet.ts.net/m".into()
            ),
            "已验证的固定地址优先（永久地址）"
        );
    }

    // ==== M5 A4：吊销收窄（stop_server(revoke) / 热重启 / 设置密码 / 重命名） ====
    // 零污染约束：真实 stop_server / restart_listener 触碰全局 DB、电源锁（Windows
    // 注册表代设）与隧道进程——测试只驱动注入式内核（stop_server_core /
    // restart_listener_core / set_pin_core / rename_device_core）+ 内存库；
    // gate 级 cookie 回归见 server.rs 的 hot_restart_without_revoke_keeps_device_cookie_valid

    /// 内存库连接（真机调用序：schema::init → migration::migrate，见 DeviceStore::memory 注释）
    fn memory_conn() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        conn
    }

    /// 合成测试设备（ua/ip 按 id 派生——upsert 按指纹去重，空值会撞键合并）
    fn synth_device(id: &str, paired_at: i64) -> pairing::NewDevice {
        pairing::NewDevice {
            id: id.into(),
            name: format!("设备-{id}"),
            ua: format!("ua-{id}"),
            origin_ip: format!("ip-{id}"),
            via: "lan".into(),
            paired_at,
        }
    }

    /// 显性关闭语义专测（吊销矩阵 revoke=true 行）：吊销设备 + 断连 + 停隧道 +
    /// 放电源锁，调用序 abort 后依序；abort 分支真实生效（pending 任务随 future
    /// drop 可观测终结——tx 随被取消的任务 drop，rx 端 Disconnected）
    #[test]
    fn stop_server_core_explicit_close_revokes_and_teardowns_in_order() {
        // Important 4：本测真实调 abort_flush_loop 清全局 FLUSH_LOOP_HANDLE 槽——与
        // queue.rs 的 stop_freezes_flush_loop 共用测试串行锁，杜绝并行清槽/验槽假红
        let _serial = crate::inject::queue::LOOP_HANDLE_TEST_LOCK.lock().unwrap();
        let arc = std::sync::Arc::new(std::sync::Mutex::new(memory_conn()));
        let store = pairing::DeviceStore::Owned(arc.clone());
        let now = chrono::Utc::now().timestamp_millis();
        store.with(|c| pairing::persist_device(c, &synth_device("rv", now)).unwrap());
        assert!(store.with(|c| pairing::device_valid(c, "rv", now)));

        let log: std::rc::Rc<std::cell::RefCell<Vec<&'static str>>> = Default::default();
        let ld = log.clone();
        let lt = log.clone();
        let lp = log.clone();
        let store_revoke = store;
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let live = tauri::async_runtime::spawn(async move {
            let _tx = tx; // 任务被 abort 时随 future 一起 drop → rx 端可观测
            std::future::pending::<()>().await;
        });
        stop_server_core(
            Some(live),
            true,
            move || ld.borrow_mut().push("disconnect"),
            move || {
                let _ = store_revoke.with(pairing::revoke_all);
            },
            move || lt.borrow_mut().push("tunnel"),
            move || lp.borrow_mut().push("power"),
        );
        assert_eq!(
            &*log.borrow(),
            &["disconnect", "tunnel", "power"],
            "停止序：abort → 断连 → 吊销 → 停隧道 → 放电源锁（吊销走真实内存库不留日志）"
        );
        // abort 后任务被取消：tx drop → Disconnected（自旋等待调度，上限 5s）
        let mut waited = 0u32;
        loop {
            match rx.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    assert!(waited < 5000, "abort 后 pending 任务 5s 内未终结");
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    waited += 1;
                }
                Ok(v) => panic!("pending 任务不应产出值，实际 {v:?}"),
            }
        }
        // 吊销已在闭包内真实执行：同一内存库上设备已失效（显性关闭 = 全设备下线）
        assert!(
            !pairing::DeviceStore::Owned(arc).with(|c| pairing::device_valid(c, "rv", now)),
            "revoke=true（显性关闭）必须吊销设备"
        );
    }

    /// 吊销矩阵 revoke=false 行：只停机不吊销——设备仍有效（热重启后 cookie 仍过闸
    /// 的核心等价物）；吊销闭包以 panic 证明确实未被调用。真实 store/registry 闭包
    /// 形态见 server.rs 的 gate 级回归
    #[test]
    fn stop_server_core_hot_restart_keeps_devices_valid() {
        // Important 4：同上——真实调 abort_flush_loop 的内核测试持测试串行锁
        let _serial = crate::inject::queue::LOOP_HANDLE_TEST_LOCK.lock().unwrap();
        let arc = std::sync::Arc::new(std::sync::Mutex::new(memory_conn()));
        let store = pairing::DeviceStore::Owned(arc.clone());
        let now = chrono::Utc::now().timestamp_millis();
        store.with(|c| pairing::persist_device(c, &synth_device("keep", now)).unwrap());
        stop_server_core(
            None,
            false,
            || {},
            || panic!("revoke=false（热重启）不得吊销设备"),
            || {},
            || {},
        );
        assert!(
            store.with(|c| pairing::device_valid(c, "keep", now)),
            "revoke=false 后设备必须仍有效（cookie 不掉线）"
        );
    }

    /// 热重启内核：未运行空转（stop/start 均不触，panic 闭包证明）；运行中先停后启
    /// （共享日志锁顺序）
    #[test]
    fn restart_listener_core_gates_on_live_and_stops_before_start() {
        // 未运行：无「重启」语义——下次开启自然按新设置启动
        let r = restart_listener_core(
            false,
            || panic!("未运行不得 stop"),
            || panic!("未运行不得 start"),
        );
        assert!(r.is_ok(), "未运行时热重启空转返回 Ok");

        // 运行中：先 stop（revoke=false 路径）后 start，顺序锁定
        let log: std::rc::Rc<std::cell::RefCell<Vec<&'static str>>> = Default::default();
        let ls = log.clone();
        let lg = log.clone();
        let r = restart_listener_core(
            true,
            move || ls.borrow_mut().push("stop"),
            move || {
                lg.borrow_mut().push("start");
                Ok(())
            },
        );
        assert!(r.is_ok());
        assert_eq!(&*log.borrow(), &["stop", "start"], "先停（不吊销）后启");
    }

    /// 热重启失败口径（二选一裁决：保持停机 + 错误上抛，不回落旧 bind/port）：
    /// start Err 原样传出，stop 恰好执行一次——不静默重试、不回落重启
    #[test]
    fn restart_listener_core_propagates_start_failure_after_single_stop() {
        let stops = std::rc::Rc::new(std::cell::Cell::new(0u32));
        let s = stops.clone();
        let r = restart_listener_core(
            true,
            move || s.set(s.get() + 1),
            || Err("绑定 127.0.0.1:9420 失败: 端口被占".into()),
        );
        assert_eq!(
            r.unwrap_err(),
            "绑定 127.0.0.1:9420 失败: 端口被占",
            "启动失败原样上抛（端口占用等错误透传给调用方展示）"
        );
        assert_eq!(stops.get(), 1, "失败路径 stop 恰好一次（保持停机语义）");
    }

    /// set_pin 内核：非法 PIN → Err 且写值/吊销均不触（不落 KV；panic 闭包证明）
    #[test]
    fn set_pin_core_invalid_pin_touches_nothing() {
        for bad in ["12", "12345", "12a4", "", "   ", "１２３４", " 12 "] {
            let r = set_pin_core(
                bad,
                None,
                |_| panic!("非法 PIN {bad:?} 不得写 KV"),
                || panic!("非法 PIN {bad:?} 不得吊销"),
            );
            assert!(r.is_err(), "非法 PIN {bad:?} 必须拒绝");
        }
    }

    /// set_pin 内核：首次设置（旧值 None）只写值、不吊销——pin_not_set 时 /pair/pin
    /// 恒 401，不可能有已配对设备，无可吊销；写入 trim 后的规范值
    #[test]
    fn set_pin_core_first_set_writes_without_reset() {
        let mut written: Vec<String> = vec![];
        let r = set_pin_core(
            " 5678 ",
            None,
            |p| written.push(p.to_string()),
            || panic!("首次设置不得吊销（无可吊销设备）"),
        );
        assert_eq!(r.unwrap(), PinSetOutcome::FirstSet);
        assert_eq!(
            written,
            vec!["5678"],
            "写入 trim 后的规范值（比对口径无空白噪声）"
        );
    }

    /// set_pin 内核：同值幂等（trim 后比较）——不重写 KV、不吊销设备
    #[test]
    fn set_pin_core_same_value_is_idempotent_noop() {
        let r = set_pin_core(
            "1234",
            Some("1234".into()),
            |_| panic!("同值不得重写 KV"),
            || panic!("同值不得吊销设备"),
        );
        assert_eq!(r.unwrap(), PinSetOutcome::Unchanged);
        // 带空白的同值同样幂等（比对与存储统一 trim）
        let r = set_pin_core(
            " 1234 ",
            Some("1234".into()),
            |_| panic!("同值不得重写 KV"),
            || panic!("同值不得吊销设备"),
        );
        assert_eq!(r.unwrap(), PinSetOutcome::Unchanged);
    }

    /// set_pin 内核：改值 = 先吊销断连（重置密码 = 全部设备下线）后写新值，
    /// 顺序锁定（先重置后写：KV 写无失败形态，不存在「新值已生效而旧 cookie 仍活」
    /// 的中间态）
    #[test]
    fn set_pin_core_changed_resets_all_then_writes() {
        let order: std::rc::Rc<std::cell::RefCell<Vec<&'static str>>> = Default::default();
        let ow = order.clone();
        let or = order.clone();
        let r = set_pin_core(
            "9999",
            Some("1234".into()),
            move |p| {
                ow.borrow_mut()
                    .push(if p == "9999" { "write" } else { "write-bad" })
            },
            move || {
                or.borrow_mut().push("reset");
                Ok((2, 3))
            },
        );
        assert_eq!(
            r.unwrap(),
            PinSetOutcome::Changed {
                reset: 2,
                closed: 3
            },
            "改值回传吊销/断连计数供审计"
        );
        assert_eq!(
            &*order.borrow(),
            &["reset", "write"],
            "先重置后写值（失败路径状态自洽）"
        );
    }

    /// set_pin 内核：改值时重置失败 → Err 上传且不写值（先重置后写的自洽性：
    /// 失败 = 什么都没发生，旧 PIN 与旧设备俱在）
    #[test]
    fn set_pin_core_reset_failure_propagates_without_write() {
        let r = set_pin_core(
            "9999",
            Some("1234".into()),
            |_| panic!("重置失败不得写值"),
            || Err("吊销失败".into()),
        );
        assert_eq!(r.unwrap_err(), "吊销失败");
    }

    /// 重命名内核：空名/纯空白 → Err 且不触 DAO（panic 闭包证明）
    #[test]
    fn rename_device_core_blank_name_rejected_without_dao_call() {
        for bad in ["", "   ", "\t\n"] {
            let r = rename_device_core("d1", bad, |_| panic!("空名 {bad:?} 不得触 DAO"));
            assert!(r.is_err(), "空名 {bad:?} 必须拒绝");
        }
    }

    /// 重命名内核：未命中（DAO false）→ Err 404 语义，文案含设备 id 便于定位
    #[test]
    fn rename_device_core_miss_maps_to_not_found() {
        let r = rename_device_core("no-such", "新名字", |_| Ok(false));
        let e = r.unwrap_err();
        assert!(
            e.contains("设备不存在") && e.contains("no-such"),
            "404 语义文案应含设备 id: {e}"
        );
    }

    /// 重命名内核：命中 → Ok；经真实 DAO（内存库）端到端——50 字截断为 40
    /// （A1 DAO 自守贯穿命令内核，命令层不重复截断）；trim 生效
    #[test]
    fn rename_device_core_success_and_dao_truncation_end_to_end() {
        let conn = memory_conn();
        let now = chrono::Utc::now().timestamp_millis();
        let dev = synth_device("rn", now);
        pairing::persist_device(&conn, &dev).unwrap();
        rename_device_core("rn", &format!("  {}  ", "甲".repeat(50)), |n| {
            pairing::rename_device(&conn, "rn", n)
        })
        .unwrap();
        let stored: String = conn
            .query_row("SELECT name FROM remote_devices WHERE id = 'rn'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(stored, "甲".repeat(40), "DAO 40 字截断贯穿命令内核");
    }

    /// 花名册与远程开关态解耦（Mac 报告七-6 定案锁）：关闭远程（SSE 注册表空、
    /// 无人过闸）时花名册仍返回全部 DB 有效行——吊销/重命名管理是 DB 语义，
    /// 不随停服清空；online 全 false 即真实状态（非隐藏）。revoked 行恒被过滤
    #[test]
    fn roster_payload_lists_paired_devices_even_when_remote_disabled() {
        let conn = memory_conn();
        let now = 1_000_000_000_000i64;
        pairing::persist_device(&conn, &synth_device("d1", now - 60_000)).unwrap();
        pairing::persist_device(&conn, &synth_device("d2", now - 3_600_000)).unwrap();
        // 已吊销历史行：无论开关态都不上板
        pairing::persist_device(&conn, &synth_device("dead", now - 120_000)).unwrap();
        pairing::revoke_device(&conn, "dead").unwrap();
        // 关闭态（注册表空）：花名册仍完整列出 DB 有效行（first_paired_at 升序——
        // d2 配对更早排前）
        let roster = roster_payload(&conn, |_| false, now);
        let ids: Vec<&str> = roster.iter().filter_map(|r| r["id"].as_str()).collect();
        assert_eq!(ids, vec!["d2", "d1"], "关闭态花名册仍返回 DB 有效行");
        // 关闭态注册表空 + last_seen 超 30s 过闸窗 → 全行离线（真实状态，非隐藏）
        assert!(
            roster.iter().all(|r| r["online"].as_bool() == Some(false)),
            "关闭态 online 应全 false: {roster:?}"
        );
        // 对照：在线口径仍活跃——注册表命中的行照常翻真（口径 = SSE ∨ 过闸，
        // 不因「关闭态」这个展示场景被篡改）
        let roster_hit = roster_payload(&conn, |id| id == "d2", now);
        let d2 = roster_hit.iter().find(|r| r["id"] == "d2").unwrap();
        assert_eq!(d2["online"].as_bool(), Some(true), "注册表命中 → online");
    }

    // ==== M5 A5：三通道独立开关（迁移映射 / bind 派生 / toggle 内核 / 恢复 / PIN / 载荷） ====
    // 零污染约束：read_channels / write_chan_flag / 真实命令触全局 DB——测试只驱动
    // 纯函数与注入式内核；tunnel 启停/快照全局的用例持 tunnel::test_sync 锁

    /// 迁移映射纯函数全矩阵：旧 bind/channel 值组合 → 三开关（含缺失/乱值回落）。
    /// 口径：仅 "0.0.0.0" → lan 开；仅 quick/named 字面量 → 对应隧道开；
    /// off/缺失/乱串（parse_channel None）→ 双关；tailscale 无旧键恒关（迁移只翻译
    /// 既有语义，不新开通道）
    #[test]
    fn migrate_channels_from_legacy_full_matrix() {
        let all_off = ChannelFlags::default();
        // bind 维度：0.0.0.0 → lan on；127.0.0.1 / localhost / 乱串 / 缺失 → lan off
        assert_eq!(
            migrate_channels_from_legacy(Some("0.0.0.0"), None),
            ChannelFlags {
                lan: true,
                quick: false,
                named: false,
                tailscale: false
            }
        );
        for b in [
            Some("127.0.0.1"),
            Some("localhost"),
            Some("192.168.1.5"),
            Some(""),
            Some("999.1.1.1"),
            None,
        ] {
            assert_eq!(
                migrate_channels_from_legacy(b, None),
                all_off,
                "bind {b:?} 不得映射出任何开关"
            );
        }
        // channel 维度：quick / named / off / 缺失 / 乱串（大小写敏感拒绝 → None → off）
        assert_eq!(
            migrate_channels_from_legacy(None, Some("quick")),
            ChannelFlags {
                lan: false,
                quick: true,
                named: false,
                tailscale: false
            }
        );
        assert_eq!(
            migrate_channels_from_legacy(None, Some("named")),
            ChannelFlags {
                lan: false,
                quick: false,
                named: true,
                tailscale: false
            }
        );
        for c in [Some("off"), Some(""), Some("QUICK"), Some("tls"), None] {
            assert_eq!(
                migrate_channels_from_legacy(None, c),
                all_off,
                "channel {c:?} 不得映射出任何开关"
            );
        }
        // 组合：双通道同开不可能由单值旧键迁移产生（0.0.0.0 + named 各归各位）
        assert_eq!(
            migrate_channels_from_legacy(Some("0.0.0.0"), Some("named")),
            ChannelFlags {
                lan: true,
                quick: false,
                named: true,
                tailscale: false
            }
        );
    }

    /// 开关解析口径：仅 "1" 为开；"0" / 空串 / 乱串 / 缺键一律关
    #[test]
    fn channel_flag_from_only_one_means_on() {
        assert!(channel_flag_from(Some("1".into())));
        for v in [
            Some("0".to_string()),
            Some("".to_string()),
            Some("true".to_string()),
            None,
        ] {
            assert!(!channel_flag_from(v.clone()), "{v:?} 必须判关");
        }
    }

    /// bind 派生：lan 开 → 0.0.0.0（对外，P7 门在 toggle_channel 生效）；关 → 127.0.0.1
    #[test]
    fn bind_from_channels_derives_wildcard_or_loopback() {
        assert_eq!(bind_from_channels(true), "0.0.0.0");
        assert_eq!(bind_from_channels(false), "127.0.0.1");
    }

    /// 通道命令参数值域：仅认三字面量，其余 Err 且回显原值
    #[test]
    fn channel_kind_parse_rejects_unknown_values() {
        assert_eq!(ChannelKind::parse("lan"), Ok(ChannelKind::Lan));
        assert_eq!(ChannelKind::parse("quick"), Ok(ChannelKind::Quick));
        assert_eq!(ChannelKind::parse("named"), Ok(ChannelKind::Named));
        for bad in ["off", "local", "QUICK", ""] {
            let e = ChannelKind::parse(bad).unwrap_err();
            assert!(e.contains(bad), "错误信息必须回显非法值便于定位: {e}");
        }
    }

    /// §C1 第四通道：Tailscale 变体三件套（parse 字面量 / as_str / flag 取位）齐备
    #[test]
    fn channel_kind_parses_tailscale() {
        assert_eq!(
            ChannelKind::parse("tailscale").unwrap(),
            ChannelKind::Tailscale
        );
        assert_eq!(ChannelKind::Tailscale.as_str(), "tailscale");
        assert!(ChannelKind::Tailscale.flag(ChannelFlags {
            tailscale: true,
            ..Default::default()
        }));
        assert!(!ChannelKind::Tailscale.flag(ChannelFlags::default()));
    }

    /// 通道开关内核：重复同向调用幂等 no-op——写 KV / 重启 / 隧道启停全不触
    /// （panic 闭包证明），总开关开着也一样
    #[test]
    fn toggle_channel_core_same_direction_is_noop() {
        // lan 已开再开（总开关开着）：全不触
        let r = toggle_channel_core(
            ChannelKind::Lan,
            true,
            ChannelFlags {
                lan: true,
                ..Default::default()
            },
            true,
            ChannelToggleDeps {
                public_ack: || panic!("幂等 no-op 不得读 ack"),
                write_flag: |_, _| panic!("幂等 no-op 不得写 KV"),
                restart: || panic!("幂等 no-op 不得重启监听"),
                tunnel: |_, _| panic!("幂等 no-op 不得触隧道"),
                ts: |_, _| panic!("幂等 no-op 不得触 tailscale"),
            },
        );
        assert!(r.is_ok());
        // quick 已关再关（总开关关着）：同样全不触
        let r = toggle_channel_core(
            ChannelKind::Quick,
            false,
            ChannelFlags::default(),
            false,
            ChannelToggleDeps {
                public_ack: || panic!("幂等 no-op 不得读 ack"),
                write_flag: |_, _| panic!("幂等 no-op 不得写 KV"),
                restart: || panic!("幂等 no-op 不得重启监听"),
                tunnel: |_, _| panic!("幂等 no-op 不得触隧道"),
                ts: |_, _| panic!("幂等 no-op 不得触 tailscale"),
            },
        );
        assert!(r.is_ok());
    }

    /// 通道开关内核：lan on 且总开关开着时 P7 门拦停——未确认 TLS → Err 特征文案
    /// （与 start_server_core 同源常量），KV 回滚为关（先写 true 后回滚 false），
    /// 重启不触。ack=Some("false") 同拦（与 start 门同判据）
    #[test]
    fn toggle_channel_core_lan_on_requires_public_ack_and_rolls_back() {
        for ack in [None, Some("false".to_string())] {
            let writes: std::rc::Rc<std::cell::RefCell<Vec<(&'static str, bool)>>> =
                Default::default();
            let lw = writes.clone();
            let r = toggle_channel_core(
                ChannelKind::Lan,
                true,
                ChannelFlags::default(),
                true,
                ChannelToggleDeps {
                    public_ack: move || ack.clone(),
                    write_flag: move |k: ChannelKind, v: bool| {
                        lw.borrow_mut().push((k.as_str(), v))
                    },
                    restart: || panic!("未过 P7 门不得重启监听"),
                    tunnel: |_, _| panic!("lan 开关不得触隧道"),
                    ts: |_, _| panic!("lan 开关不得触 tailscale"),
                },
            );
            let err = r.unwrap_err();
            assert_eq!(
                err, PUBLIC_ACK_REQUIRED_MSG,
                "特征错误码（前端 TLS Dialog 判据）必须逐字一致"
            );
            assert_eq!(
                &*writes.borrow(),
                &[("lan", true), ("lan", false)],
                "门失败必须回滚 KV（否则确认后重开被同向幂等短路吞掉）"
            );
        }
    }

    /// 通道开关内核：lan on 过 P7 门 → 热重启恰好一次（不吊销语义由
    /// restart_listener → stop_server_hot_restart 承担，gate 级回归见 server.rs
    /// hot_restart_without_revoke_keeps_device_cookie_valid）；重启失败 → KV 回滚 +
    /// Err 原样上抛（保持停机不撒谎）
    #[test]
    fn toggle_channel_core_lan_on_restarts_then_rolls_back_on_failure() {
        // 过门成功：写 KV 一次 + 重启一次，Ok
        let writes: std::rc::Rc<std::cell::RefCell<Vec<(&'static str, bool)>>> = Default::default();
        let lw = writes.clone();
        let restarts = std::rc::Rc::new(std::cell::Cell::new(0u32));
        let lr = restarts.clone();
        let r = toggle_channel_core(
            ChannelKind::Lan,
            true,
            ChannelFlags::default(),
            true,
            ChannelToggleDeps {
                public_ack: || Some("true".into()),
                write_flag: move |k: ChannelKind, v: bool| lw.borrow_mut().push((k.as_str(), v)),
                restart: move || {
                    lr.set(lr.get() + 1);
                    Ok(())
                },
                tunnel: |_, _| panic!("lan 开关不得触隧道"),
                ts: |_, _| panic!("lan 开关不得触 tailscale"),
            },
        );
        assert!(r.is_ok());
        assert_eq!(&*writes.borrow(), &[("lan", true)]);
        assert_eq!(restarts.get(), 1, "过门后必须恰好热重启一次");

        // 重启失败（如端口被占）：KV 回滚，Err 原样传出
        let writes: std::rc::Rc<std::cell::RefCell<Vec<(&'static str, bool)>>> = Default::default();
        let lw = writes.clone();
        let r = toggle_channel_core(
            ChannelKind::Lan,
            true,
            ChannelFlags::default(),
            true,
            ChannelToggleDeps {
                public_ack: || Some("true".into()),
                write_flag: move |k: ChannelKind, v: bool| lw.borrow_mut().push((k.as_str(), v)),
                restart: || Err("绑定 0.0.0.0:9420 失败: 端口被占".into()),
                tunnel: |_, _| panic!("lan 开关不得触隧道"),
                ts: |_, _| panic!("lan 开关不得触 tailscale"),
            },
        );
        assert_eq!(r.unwrap_err(), "绑定 0.0.0.0:9420 失败: 端口被占");
        assert_eq!(
            &*writes.borrow(),
            &[("lan", true), ("lan", false)],
            "重启失败必须回滚 KV（失败不撒谎）"
        );
    }

    /// 通道开关内核：lan off 走重启改绑回 127.0.0.1；重启失败**不回滚**（off 即目标态，
    /// 监听已停由 restart_listener 保持停机口径承担），Err 上抛
    #[test]
    fn toggle_channel_core_lan_off_restarts_without_rollback_on_failure() {
        let writes: std::rc::Rc<std::cell::RefCell<Vec<(&'static str, bool)>>> = Default::default();
        let lw = writes.clone();
        let r = toggle_channel_core(
            ChannelKind::Lan,
            false,
            ChannelFlags {
                lan: true,
                ..Default::default()
            },
            true,
            ChannelToggleDeps {
                public_ack: || panic!("lan off 不读 ack 门"),
                write_flag: move |k: ChannelKind, v: bool| lw.borrow_mut().push((k.as_str(), v)),
                restart: || Err("绑定 127.0.0.1:9420 失败: 端口被占".into()),
                tunnel: |_, _| panic!("lan 开关不得触隧道"),
                ts: |_, _| panic!("lan 开关不得触 tailscale"),
            },
        );
        assert!(r.is_err(), "重启失败原样上抛");
        assert_eq!(
            &*writes.borrow(),
            &[("lan", false)],
            "off 是目标态：失败也不回滚成 true"
        );
    }

    /// 通道开关内核：quick/named 启停只触隧道（kind, on 透传），不触重启与 ack 门、
    /// **不触 tailscale 缝**；总开关关着时只写 KV，运行态不触（恢复交给 remote_toggle(true)）
    #[test]
    fn toggle_channel_core_tunnel_lifecycle_gated_on_master() {
        // quick on（总开关开着）→ tunnel(Quick, true)
        let calls: std::rc::Rc<std::cell::RefCell<Vec<(&'static str, bool)>>> = Default::default();
        let lc = calls.clone();
        let r = toggle_channel_core(
            ChannelKind::Quick,
            true,
            ChannelFlags::default(),
            true,
            ChannelToggleDeps {
                public_ack: || panic!("隧道开关不读 ack 门"),
                write_flag: |_, _| {},
                restart: || panic!("隧道开关不得重启监听"),
                tunnel: move |k: ChannelKind, o: bool| {
                    lc.borrow_mut().push((k.as_str(), o));
                },
                ts: |_, _| panic!("隧道开关不得触 tailscale"),
            },
        );
        assert!(r.is_ok());
        assert_eq!(&*calls.borrow(), &[("quick", true)]);

        // named off（总开关开着）→ tunnel(Named, false)
        let calls: std::rc::Rc<std::cell::RefCell<Vec<(&'static str, bool)>>> = Default::default();
        let lc = calls.clone();
        let r = toggle_channel_core(
            ChannelKind::Named,
            false,
            ChannelFlags {
                named: true,
                ..Default::default()
            },
            true,
            ChannelToggleDeps {
                public_ack: || panic!("隧道开关不读 ack 门"),
                write_flag: |_, _| {},
                restart: || panic!("隧道开关不得重启监听"),
                tunnel: move |k: ChannelKind, o: bool| {
                    lc.borrow_mut().push((k.as_str(), o));
                },
                ts: |_, _| panic!("隧道开关不得触 tailscale"),
            },
        );
        assert!(r.is_ok());
        assert_eq!(&*calls.borrow(), &[("named", false)]);

        // 总开关关着：只写 KV，隧道/tailscale/重启/ack 全不触
        let writes: std::rc::Rc<std::cell::RefCell<Vec<(&'static str, bool)>>> = Default::default();
        let lw = writes.clone();
        let r = toggle_channel_core(
            ChannelKind::Quick,
            true,
            ChannelFlags::default(),
            false,
            ChannelToggleDeps {
                public_ack: || panic!("总开关关着不读 ack"),
                write_flag: move |k: ChannelKind, v: bool| lw.borrow_mut().push((k.as_str(), v)),
                restart: || panic!("总开关关着不得重启监听"),
                tunnel: |_, _| panic!("总开关关着不得触隧道"),
                ts: |_, _| panic!("总开关关着不得触 tailscale"),
            },
        );
        assert!(r.is_ok());
        assert_eq!(&*writes.borrow(), &[("quick", true)]);
    }

    /// 通道开关内核（§C1）：tailscale 启停只走 **ts 缝**（kind, on 透传），**绝不触碰
    /// tunnel 闭包**（通道互不干扰——变异锚点：match 里把 Tailscale 落回 `(k, o)` 兜底
    /// 走 tunnel → 本测试必红）。off 同理反向。总开关关着时只写 KV，运行态不触
    #[test]
    fn toggle_channel_core_tailscale_lifecycle_goes_to_ts_seam_not_tunnel() {
        // on（总开关开着）→ ts(Tailscale, true)，tunnel 缝以 panic 证明确实未触
        let calls: std::rc::Rc<std::cell::RefCell<Vec<(&'static str, bool)>>> = Default::default();
        let lc = calls.clone();
        let r = toggle_channel_core(
            ChannelKind::Tailscale,
            true,
            ChannelFlags::default(),
            true,
            ChannelToggleDeps {
                public_ack: || panic!("tailscale 开关不读 ack 门"),
                write_flag: |_, _| {},
                restart: || panic!("tailscale 开关不得重启监听"),
                tunnel: |_, _| panic!("切 tailscale 不得触碰隧道"),
                ts: move |k: ChannelKind, o: bool| {
                    lc.borrow_mut().push((k.as_str(), o));
                },
            },
        );
        assert!(r.is_ok());
        assert_eq!(&*calls.borrow(), &[("tailscale", true)]);

        // off（总开关开着）→ ts(Tailscale, false)，tunnel 缝同样不得触
        let calls: std::rc::Rc<std::cell::RefCell<Vec<(&'static str, bool)>>> = Default::default();
        let lc = calls.clone();
        let r = toggle_channel_core(
            ChannelKind::Tailscale,
            false,
            ChannelFlags {
                tailscale: true,
                ..Default::default()
            },
            true,
            ChannelToggleDeps {
                public_ack: || panic!("tailscale 开关不读 ack 门"),
                write_flag: |_, _| {},
                restart: || panic!("tailscale 开关不得重启监听"),
                tunnel: |_, _| panic!("切 tailscale 不得触碰隧道"),
                ts: move |k: ChannelKind, o: bool| {
                    lc.borrow_mut().push((k.as_str(), o));
                },
            },
        );
        assert!(r.is_ok());
        assert_eq!(&*calls.borrow(), &[("tailscale", false)]);
    }

    /// B-M2 **变异锚点**：启动恢复的 tailscale 失败必须**写快照**（与开关路径同口径）。
    /// 旧实现 `let _ = tailscale::start_channel(port)` 把守卫拒绝 / CLI 失败吞掉：开机后
    /// 卡面只显示「尚未生效」，用户看不出是「外来配置占用」还是「没装 CLI」，与开关路径
    /// 的口径不一致。变异自证：把恢复臂改回 `let _ = ...` → 本测试必红。
    #[test]
    fn restore_records_tailscale_failure_into_snapshot() {
        // TS_SNAPSHOT 是跨模块全局——按 tailscale.rs 的 TEST_LOCK 纪律串行（本测试读写它）
        let _g = crate::remote::tailscale::test_lock();
        crate::remote::tailscale::set_ts_snapshot(|c| {
            c.running = false;
            c.error = None;
        });
        restore_one_channel(ChannelKind::Tailscale, 9420, |_p| {
            Err("检测到非 兔维斯 的 serve 配置".into())
        });
        let s = crate::remote::tailscale::ts_snapshot();
        assert_eq!(
            s.error.as_deref(),
            Some("检测到非 兔维斯 的 serve 配置"),
            "恢复失败必须把原因写进快照（否则卡面只剩「尚未生效」）"
        );
        assert!(!s.running, "失败不得宣称运行");
        // 正路：恢复成功不写错误
        crate::remote::tailscale::set_ts_snapshot(|c| {
            c.running = false;
            c.error = None;
        });
        restore_one_channel(ChannelKind::Tailscale, 9420, |_p| Ok(()));
        assert_eq!(
            crate::remote::tailscale::ts_snapshot().error,
            None,
            "恢复成功不得留下错误态"
        );
    }

    /// 逐通道恢复内核：只对开着的对外通道 ensure（lan 不进恢复——监听由
    /// start_server 按派生 bind 承担；quick/named/tailscale 按各自开关）；
    /// 全关 → 不触任何 ensure
    #[test]
    fn restore_tunnels_core_only_ensures_enabled_channels() {
        let calls: std::rc::Rc<std::cell::RefCell<Vec<&'static str>>> = Default::default();
        let lc = calls.clone();
        restore_tunnels_core(
            ChannelFlags {
                lan: true,
                quick: true,
                named: false,
                tailscale: false,
            },
            move |k| lc.borrow_mut().push(k.as_str()),
        );
        assert_eq!(
            &*calls.borrow(),
            &["quick"],
            "lan 开不得触发通道 ensure；named/tailscale 关不得 ensure"
        );
        // 三开：依序 quick → named → tailscale
        let calls: std::rc::Rc<std::cell::RefCell<Vec<&'static str>>> = Default::default();
        let lc = calls.clone();
        restore_tunnels_core(
            ChannelFlags {
                lan: false,
                quick: true,
                named: true,
                tailscale: true,
            },
            move |k| lc.borrow_mut().push(k.as_str()),
        );
        assert_eq!(
            &*calls.borrow(),
            &["quick", "named", "tailscale"],
            "tailscale 开机恢复与隧道同通道位（漏接 = 重启后固定网址丢失）"
        );
        // 只有 tailscale 开：只 ensure tailscale
        let calls: std::rc::Rc<std::cell::RefCell<Vec<&'static str>>> = Default::default();
        let lc = calls.clone();
        restore_tunnels_core(
            ChannelFlags {
                tailscale: true,
                ..Default::default()
            },
            move |k| lc.borrow_mut().push(k.as_str()),
        );
        assert_eq!(&*calls.borrow(), &["tailscale"]);
        // 全关：panic 闭包证明确实不触
        restore_tunnels_core(ChannelFlags::default(), |_| {
            panic!("全关时不得触发任何通道 ensure")
        });
    }

    /// PIN 自动生成内核：未设置 → 生成写入返回 true；已有 → 不覆盖（写闭包 panic
    /// 证明未被调）返回 false
    #[test]
    fn ensure_pin_core_writes_only_when_missing() {
        // None → 写入生成值
        let mut written: Vec<String> = vec![];
        let generated =
            ensure_pin_core(None, || "4321".to_string(), |p| written.push(p.to_string()));
        assert!(generated, "None 必须生成写入");
        assert_eq!(written, vec!["4321"]);
        // 已有 → 不覆盖
        let generated = ensure_pin_core(
            Some("1234".into()),
            || panic!("已有 PIN 不得覆盖"),
            |_| panic!("已有 PIN 不得写 KV"),
        );
        assert!(!generated);
    }

    /// 通道状态载荷形状（A6/A7 消费契约，见 channels_payload 注释）：
    /// 五键齐全、local 常驻地址、lan 门控地址表、隧道错误态不宣称地址只给 error、
    /// tailscale 段与隧道通道同形（§C1）
    ///
    /// M-3（评审）：**未启用 / 从未配置的 tailscale 段不得写「记录尚未发布…」error**。
    /// 默认态（KV 关 + 快照空 + 校验态 Unverified）下旧实现照样写那条带预期时长的口径，
    /// 对外契约载荷因此**谎报**「正在生效（通常 5 分钟左右）」；桌面 UI 恰好被相位机
    /// （tsPhase）挡掉看不见，但任何其他消费者——含移动端看板——会当真。
    /// 形状契约测试此前只覆盖 `Verified` 夹具，故这条漏网。
    /// 变异：去掉 `flags.tailscale` 门 → ①档必红。
    #[test]
    fn channels_payload_does_not_claim_record_pending_for_a_disabled_channel() {
        use tunnel::ChannelStatus;
        let ts = ChannelStatus::default(); // 从未配置：running=false / url=None / error=None
                                           // ① 通道关（默认态）：不得写任何 error
        let off = channels_payload(
            true,
            ChannelFlags::default(),
            9420,
            vec![],
            &tunnel::TunnelStatus::default(),
            &ts,
            tailscale::Reachability::Unverified,
        );
        assert!(
            off["tailscale"]["error"].is_null(),
            "未启用的通道不得对外宣称「记录尚未发布」: {}",
            off["tailscale"]
        );
        assert!(off["tailscale"]["address"].is_null(), "未启用不得给地址");
        assert_eq!(off["tailscale"]["enabled"], false);
        // **I3（2026-10-07 评审）**：`reach` 也必须过 `flags.tailscale` 门——旧实现无条件
        // 透出全局校验态，于是「用户刚关掉通道」的那一瞬可以把 `recovering` 写给一个
        // 已关闭的通道（前端相位机只认 reach.state，会渲染成「恢复中……无需任何操作」）。
        assert_eq!(
            off["tailscale"]["reach"]["state"], "unverified",
            "未启用的通道不得对外透出 recovering/record_pending 等生效中语义: {}",
            off["tailscale"]
        );
        // ② 通道开着且尚未验过 → 才给带预期时长的口径（A2 实测记录发布 5–6 分钟）
        let on = channels_payload(
            true,
            ChannelFlags {
                tailscale: true,
                ..Default::default()
            },
            9420,
            vec![],
            &tunnel::TunnelStatus::default(),
            &ts,
            tailscale::Reachability::Unverified,
        );
        assert_eq!(
            on["tailscale"]["error"],
            tailscale::RECORD_PENDING_HINT,
            "开着但未验证时才给带预期时长的口径（W-B 首开档 5–6 分钟）"
        );
        assert_eq!(
            on["tailscale"]["reach"]["state"], "unverified",
            "开着时 reach 原样透出: {}",
            on["tailscale"]
        );
    }

    /// **W-A 载荷契约（变异锚点）**：开机恢复窗口（`BackendState=NoState`）的对外语义——
    /// ① `reach.state` = `recovering`（前端据此渲染「恢复中」相位，不落进故障/未运行）；
    /// ② 地址撤下（§C3 三门不因"正在恢复"而放宽）；
    /// ③ error = **后端重连**口径（`RECOVERING_HINT`，实测 1–2 分钟）——**不得**是
    ///    「域名生效中 / 5 分钟」（成因完全不同：重启后 DNS 记录不撤销，不用等发布），
    ///    也**不得**是「Tailscale 未就绪」这类故障口径；
    /// ④ 通道关着时不得对外宣称"正在恢复"（M-3 同款门：未启用/从未配置不该出现这种话）。
    /// 变异：把 channels_payload 的 `Recovering` 臂删掉（并回 Unverified 处理）→ ③ 必红。
    #[test]
    fn channels_payload_reports_boot_recovery_as_recovering_not_pending_record() {
        use tunnel::ChannelStatus;
        let ts = ChannelStatus::default(); // 后端未就绪：running=false / url=None / error=None
        let p = channels_payload(
            true,
            ChannelFlags {
                tailscale: true,
                ..Default::default()
            },
            9420,
            vec![],
            &tunnel::TunnelStatus::default(),
            &ts,
            tailscale::Reachability::Recovering,
        );
        assert_eq!(
            p["tailscale"]["reach"]["state"], "recovering",
            "恢复窗口必须有独立的 recover 语义（否则前端只能落进故障/未运行）: {}",
            p["tailscale"]
        );
        assert!(p["tailscale"]["address"].is_null(), "恢复窗口不得宣称地址");
        assert_eq!(
            p["tailscale"]["error"],
            tailscale::RECOVERING_HINT,
            "恢复窗口的成因是后端重连（不是域名发布）: {}",
            p["tailscale"]
        );
        let hint = tailscale::RECOVERING_HINT;
        assert!(
            hint.contains("1–2 分钟") && hint.contains("重连"),
            "必须点明成因（后端重连）与实测时长（1–2 分钟）: {hint}"
        );
        assert!(
            !hint.contains("5 分钟") && !hint.contains("生效中") && !hint.contains("尚未发布"),
            "不得把开机恢复说成「域名生效中/记录尚未发布」（重启不撤销记录，成因不同）: {hint}"
        );
        // ④ 通道关着：不得宣称"正在恢复"（M-3 同款门 + I3：`reach` 也必须过门）
        let off = channels_payload(
            true,
            ChannelFlags::default(),
            9420,
            vec![],
            &tunnel::TunnelStatus::default(),
            &ts,
            tailscale::Reachability::Recovering,
        );
        assert!(
            off["tailscale"]["error"].is_null(),
            "未启用的通道不得对外宣称「后端正在重连」: {}",
            off["tailscale"]
        );
        assert_eq!(
            off["tailscale"]["reach"]["state"], "unverified",
            "**I3**：未启用时 reach 不得是 recovering（前端相位机只看 reach.state，\
             会把刚关掉的通道渲染成「恢复中……无需任何操作」）: {}",
            off["tailscale"]
        );
    }

    /// **W-B 载荷分档（变异锚点）**：「公网 DNS 记录尚未发布」这一正常窗口有**两档**
    /// 实测时长——首次开通 ≈5–6 分钟、reset 后重开 ≈30–49 秒。载荷必须把档位**带上**
    /// （`reach.state=record_pending` + `reach.republish`，前端据此选 zh/en 文案），
    /// 且两档文案各自点明成因与时长。
    /// 变异：把 RecordPending 臂删掉（并回 Failed/Unverified 处理）→ ①② 必红。
    #[test]
    fn channels_payload_tiers_record_pending_hint_by_republish() {
        use tunnel::ChannelStatus;
        let mk = |republish: bool| {
            channels_payload(
                true,
                ChannelFlags {
                    tailscale: true,
                    ..Default::default()
                },
                9420,
                vec![],
                &tunnel::TunnelStatus::default(),
                &ChannelStatus::default(),
                tailscale::Reachability::RecordPending { republish },
            )
        };
        let first = mk(false);
        assert_eq!(
            first["tailscale"]["reach"]["state"], "record_pending",
            "「记录尚未发布」不是故障（旧实现走 Failed）: {}",
            first["tailscale"]
        );
        assert_eq!(first["tailscale"]["reach"]["republish"], false);
        assert_eq!(
            first["tailscale"]["error"],
            tailscale::RECORD_PENDING_HINT,
            "首次开通档 = 带 5–6 分钟预期时长的口径: {}",
            first["tailscale"]
        );
        assert!(
            first["tailscale"]["address"].is_null(),
            "未验证不得宣称地址"
        );

        let again = mk(true);
        assert_eq!(again["tailscale"]["reach"]["republish"], true);
        assert_eq!(
            again["tailscale"]["error"],
            tailscale::RECORD_REPUBLISH_HINT,
            "重新开通档必须是另一句（30 秒～1 分钟），不得套用 5 分钟: {}",
            again["tailscale"]
        );
        // 通道关着时不得对外宣称"正在重新发布"（M-3 同款门）
        let off = channels_payload(
            true,
            ChannelFlags::default(),
            9420,
            vec![],
            &tunnel::TunnelStatus::default(),
            &ChannelStatus::default(),
            tailscale::Reachability::RecordPending { republish: true },
        );
        assert!(
            off["tailscale"]["error"].is_null(),
            "未启用的通道不得对外宣称发布中: {}",
            off["tailscale"]
        );
        assert_eq!(
            off["tailscale"]["reach"]["state"], "unverified",
            "**I3**：未启用时 reach 不得透出 record_pending（未启用/从未配置不该出现\
             「正在生效」这种话）: {}",
            off["tailscale"]
        );
    }

    /// 通道状态载荷形状（A6/A7 消费契约，见 channels_payload 注释）：
    /// 五键齐全、local 常驻地址、lan 门控地址表、隧道错误态不宣称地址只给 error、
    /// tailscale 段与隧道通道同形（§C1）
    #[test]
    fn channels_payload_shape_contract() {
        use tunnel::{ChannelStatus, TunnelStatus};
        let tun = TunnelStatus {
            quick: ChannelStatus {
                running: true,
                url: Some("https://q.trycloudflare.com/m".into()),
                error: None,
            },
            named: ChannelStatus {
                running: false,
                url: Some("https://stale.example.com/m".into()),
                error: Some("cloudflared 启动失败".into()),
            },
        };
        let ts = ChannelStatus {
            running: true,
            url: Some("https://jarvismac-mini.example-tailnet.ts.net/m".into()),
            error: None,
        };
        let p = channels_payload(
            true,
            ChannelFlags {
                lan: true,
                quick: true,
                named: true,
                tailscale: true,
            },
            9420,
            vec![
                "http://192.168.1.5:9420/m".to_string(),
                "http://10.0.0.2:9420/m".to_string(),
            ],
            &tun,
            &ts,
            // Task 7 §C3： tailscale 地址宣称需校验通过——本组断言地址在场，给 Verified
            tailscale::Reachability::Verified,
        );
        // 五键形状
        for k in ["local", "lan", "quick", "named", "tailscale"] {
            assert!(p.get(k).is_some(), "channels 载荷缺 {k} 键");
        }
        // 本机常驻：running = 监听存活，address = 回环直达
        assert_eq!(p["local"]["running"], true);
        assert_eq!(p["local"]["address"], "http://127.0.0.1:9420/m");
        // 局域网：enabled = 开关，running = 开关 ∧ 监听，addresses = 完整可直达 URL 表
        assert_eq!(p["lan"]["enabled"], true);
        assert_eq!(p["lan"]["running"], true);
        assert_eq!(
            p["lan"]["addresses"],
            serde_json::json!(["http://192.168.1.5:9420/m", "http://10.0.0.2:9420/m"])
        );
        // quick：运行中 + 地址宣称；无 error
        assert_eq!(p["quick"]["enabled"], true);
        assert_eq!(p["quick"]["running"], true);
        assert_eq!(p["quick"]["address"], "https://q.trycloudflare.com/m");
        assert_eq!(p["quick"]["error"], serde_json::Value::Null);
        // named：错误态不宣称地址（stale url 不得出表），只给 error
        assert_eq!(p["named"]["address"], serde_json::Value::Null);
        assert_eq!(p["named"]["error"], "cloudflared 启动失败");
        assert_eq!(p["named"]["running"], false);
        // tailscale（§C1）：与隧道通道同形，四件套齐备；§C3 追加 reach + state
        assert_eq!(p["tailscale"]["enabled"], true);
        assert_eq!(p["tailscale"]["running"], true);
        assert_eq!(
            p["tailscale"]["address"],
            "https://jarvismac-mini.example-tailnet.ts.net/m"
        );
        assert_eq!(p["tailscale"]["error"], serde_json::Value::Null);
        assert_eq!(p["tailscale"]["reach"]["state"], "verified");

        // 监听关着：local/lan running 全 false（本机/局域网随总开关停）
        let p = channels_payload(
            false,
            ChannelFlags {
                lan: true,
                ..Default::default()
            },
            9420,
            vec!["http://192.168.1.5:9420/m".to_string()],
            &TunnelStatus::default(),
            &ChannelStatus::default(),
            // 校验态与「监听关着」场景无关（通道无关）：给 Verified 隔离变量
            tailscale::Reachability::Verified,
        );
        assert_eq!(p["local"]["running"], false);
        assert_eq!(
            p["lan"]["running"], false,
            "lan.running = 监听存活 ∧ 开关，缺一不可"
        );
        assert_eq!(p["lan"]["enabled"], true, "enabled 只看开关位");
        // tailscale 运行态只看自己的快照，不随监听存活翻假（快照由轮询现算）
        assert_eq!(
            p["tailscale"]["enabled"], false,
            "enabled 只看开关位（本组开关全关）"
        );
        assert_eq!(p["tailscale"]["running"], false);
        assert_eq!(
            p["tailscale"]["address"],
            serde_json::Value::Null,
            "默认快照（未运行）不宣称地址"
        );
    }

    /// 评审 Minor 3 专测（A6 消费契约防线）：stop_channel 的快照复位与 stderr
    /// 在途行存在毫秒级竞态窗口——产物是 url=Some/running=false/error=None 的陈旧
    /// 快照，channels_payload 必须以 running 为门收口（已停通道绝不宣称地址）。
    /// 变异锚点：去掉 chan 闭包 address 过滤里的 `&& c.running`，本测试
    /// 「无错误已停通道」分支退化出 address=Some 而红
    #[test]
    fn channels_payload_gates_address_on_running_for_stale_snapshot_window() {
        use tunnel::{ChannelStatus, TunnelStatus};
        let tun = TunnelStatus {
            quick: ChannelStatus {
                running: false,
                url: Some("https://stale.trycloudflare.com/m".into()),
                error: None, // 无错误、无句柄——典型「在途行落在复位之后」的窗口产物
            },
            named: ChannelStatus::default(),
        };
        let p = channels_payload(
            true,
            ChannelFlags {
                quick: true,
                ..Default::default()
            },
            9420,
            vec![],
            &tun,
            &tunnel::ChannelStatus::default(),
            tailscale::Reachability::Verified, // 本测试只盯双门，校验门给放行态隔离变量
        );
        assert_eq!(p["quick"]["running"], false);
        assert_eq!(
            p["quick"]["address"],
            serde_json::Value::Null,
            "running=false 的通道不得宣称地址（陈旧快照窗口收口）"
        );
        assert_eq!(p["quick"]["error"], serde_json::Value::Null);
        // 对照：同一 url 在 running=true 时正常宣称（门不误伤活通道）
        let tun = TunnelStatus {
            quick: ChannelStatus {
                running: true,
                url: Some("https://fresh.trycloudflare.com/m".into()),
                error: None,
            },
            named: ChannelStatus::default(),
        };
        let p = channels_payload(
            true,
            ChannelFlags {
                quick: true,
                ..Default::default()
            },
            9420,
            vec![],
            &tun,
            &tunnel::ChannelStatus::default(),
            tailscale::Reachability::Verified,
        );
        assert_eq!(
            p["quick"]["address"], "https://fresh.trycloudflare.com/m",
            "running=true 的活通道地址宣称不受门影响"
        );
    }

    /// §C3 核心断言（载荷级，Task 7 Step 4）：**未验证通过时，载荷里不得出现可用地址**；
    /// 快照本身干净时 error = 带**预期时长**的「记录尚未发布」口径（W-B 分档，见 channels_payload）
    /// （A2 实测：记录发布要 5–6 分钟，用户在这期间唯一感受是"连不上"，必须告知正常）；
    /// Failed（60s 重验「先通后不通」）同门撤下地址，**reason 直接透出**（可排查的成因
    /// 不得被一句笼统的「尚未生效」抹掉）。对照：Verified 才放行地址。
    /// 注：TS_SNAPSHOT / REACHABILITY 是跨模块全局（归 tailscale.rs 的 TEST_LOCK 管，
    /// mod.rs 测试不持该锁）——快照与校验态按本文件形状契约测试的既有先例**就地构造**
    /// 直传参数，断言面与简报 Step 4 一致，且不给并发测试引入全局竞态
    #[test]
    fn channels_payload_hides_address_until_reachability_verified() {
        use tunnel::{ChannelStatus, TunnelStatus};
        // 快照 running + url 就绪，但可达性仍是 Unverified → address 必须为 None
        let ts = ChannelStatus {
            running: true,
            url: Some("https://a.ts.net/m".into()),
            error: None,
        };
        let p = channels_payload(
            true,
            ChannelFlags {
                tailscale: true,
                ..Default::default()
            },
            9420,
            vec![],
            &TunnelStatus::default(),
            &ts,
            tailscale::Reachability::Unverified,
        );
        assert!(p["tailscale"]["address"].is_null(), "未验证不得报可用地址");
        assert_eq!(
            p["tailscale"]["error"],
            tailscale::RECORD_PENDING_HINT,
            "未验证 = 「记录尚未发布」的正常窗口，文案必须带预期时长（实测约 5 分钟）"
        );
        assert!(
            p["tailscale"]["error"].as_str().unwrap().contains("分钟"),
            "预期时长必须出现在用户可见文案里"
        );
        assert!(
            p["tailscale"]["error"]
                .as_str()
                .unwrap()
                .contains("5–6 分钟"),
            "首开档必须给出实测区间（5–6 分钟；W-B 前写的是「5 分钟」）"
        );
        assert_eq!(p["tailscale"]["reach"]["state"], "unverified");

        // 对照：Verified 才放行地址（三门放行态）
        let p = channels_payload(
            true,
            ChannelFlags {
                tailscale: true,
                ..Default::default()
            },
            9420,
            vec![],
            &TunnelStatus::default(),
            &ts,
            tailscale::Reachability::Verified,
        );
        assert_eq!(p["tailscale"]["address"], "https://a.ts.net/m");
        assert_eq!(p["tailscale"]["error"], serde_json::Value::Null);
        assert_eq!(p["tailscale"]["reach"]["state"], "verified");

        // 先通后不通（60s 重验转 Failed）：地址随之撤下，reason 随 reach 透出
        let p = channels_payload(
            true,
            ChannelFlags {
                tailscale: true,
                ..Default::default()
            },
            9420,
            vec![],
            &TunnelStatus::default(),
            &ts,
            tailscale::Reachability::Failed {
                reason: "公网解析不到该地址".into(),
            },
        );
        assert!(
            p["tailscale"]["address"].is_null(),
            "转 Failed 后地址必须撤下"
        );
        assert_eq!(
            p["tailscale"]["error"], "公网解析不到该地址",
            "Failed 的成因必须直接透出（不再被笼统的「尚未生效」盖住）"
        );
        assert_eq!(p["tailscale"]["reach"]["state"], "failed");
        assert_eq!(p["tailscale"]["reach"]["reason"], "公网解析不到该地址");
    }

    /// 契约守卫（§C1，与 production_state_home_source_is_wired_to_real_home 同纪律）：
    /// 生产装配的 tailscale 快照源必须真的可调用（不是占位闭包）。
    /// 防「端点测试自注入真值 → 掩盖生产漏接」这一类缺陷。
    /// 零污染：ts_snapshot 只克隆静态默认值（不触 CLI、不触网络、不触 ~/.tuvis）
    #[test]
    fn production_tailscale_source_is_wired() {
        // 只断言可调用且不 panic；不绑定真机、不触网络
        let s = crate::remote::tailscale::ts_snapshot();
        let _ = s.running; // 形状可用即可
        let _ = s.url;
        let _ = s.error;
    }
}

// ============================================================
// M3 Task 1：Host 信息（P8a 品牌版本号 + P8b 本机名 + P8d enabledTools 数据源）
// 测试策略（控制者裁决，零污染最高优先）：可测逻辑抽成纯函数 host_payload /
// display_host_name / platform_id，DB 读取（remote.host_name / enabled_tool_ids）
// 以闭包注入——测试不触全局 DB Lazy，remote_status / host_info 只做薄装配不测。
// 计划里的测试名 remote_status_includes_host_info 保留，断言落在纯函数上。
// ============================================================

#[cfg(test)]
mod host_tests {
    use super::*;

    #[test]
    fn windows_uia_candidate_status_uses_only_live_port_and_candidate_pairing() {
        let status = windows_uia_candidate_status_payload(
            Some(48123),
            || vec!["192.0.2.10".into(), "198.51.100.20".into()],
            || (3, Some("7654".into())),
        );
        assert_eq!(status["enabled"], true);
        assert_eq!(status["toggleDisabled"], true);
        assert_eq!(
            status["channels"]["local"]["address"],
            "http://127.0.0.1:48123/m"
        );
        assert_eq!(status["channels"]["lan"]["running"], true);
        assert_eq!(
            status["channels"]["lan"]["addresses"],
            serde_json::json!(["http://192.0.2.10:48123/m", "http://198.51.100.20:48123/m"])
        );
        for channel in ["quick", "named", "tailscale"] {
            assert_eq!(status["channels"][channel]["enabled"], false);
            assert_eq!(status["channels"][channel]["running"], false);
            assert!(status["channels"][channel]["address"].is_null());
        }
        assert_eq!(status["pin"], "7654");
        assert_eq!(status["maxDevices"], 3);
    }

    #[test]
    fn windows_uia_candidate_status_without_listener_does_not_read_pairing_or_publish_addresses() {
        let status = windows_uia_candidate_status_payload(
            None,
            || panic!("stopped candidate must not enumerate LAN addresses"),
            || panic!("stopped candidate must not read a pairing store"),
        );
        assert_eq!(status["enabled"], false);
        assert_eq!(status["toggleDisabled"], true);
        assert_eq!(status["channels"]["local"]["running"], false);
        assert_eq!(status["channels"]["local"]["address"], "");
        assert_eq!(status["channels"]["lan"]["running"], false);
        assert_eq!(
            status["channels"]["lan"]["addresses"],
            serde_json::json!([])
        );
        assert!(status["pin"].is_null());
    }

    /// 计划测试名保留：remote_status 的 host 载荷断言落在纯函数 host_payload 上
    /// （零 DB 接触——remote_status 本体是读 settings DAO 的薄装配，集成路径不测）
    #[test]
    fn remote_status_includes_host_info() {
        let st = host_payload(
            || Some("JARVIS-Win".to_string()),
            || vec!["claude".to_string(), "codex".to_string()],
            || vec!["claude".to_string()],
            "boot-test-1",
        );
        let host = st.get("host").expect("remote_status 应含 host 字段");
        assert!(host.get("name").is_some());
        assert!(host.get("version").is_some());
        assert!(
            host.get("platform").is_some(),
            "platform 字段为移动端约定的固定三值之一"
        );
        assert_eq!(host.get("name").unwrap(), "JARVIS-Win");
        assert_eq!(
            host.get("version").unwrap(),
            env!("CARGO_PKG_VERSION"),
            "版本号必须与 crate 版本一致（P8a）"
        );
        // enabledTools（P8d 数据源）随 host 载荷一并返回，Task 3 chips 过滤直接消费
        assert_eq!(
            st.get("enabledTools").unwrap(),
            &serde_json::json!(["claude", "codex"]),
            "enabledTools 应透传 enabled_tool_ids 的结果（按种子顺序）"
        );
        // installedTools（P1-9 补实现）：安装探测结果随载荷透传（前端置灰数据源）
        assert_eq!(
            st.get("installedTools").unwrap(),
            &serde_json::json!(["claude"]),
            "installedTools 应透传安装探测结果"
        );
        // bootId（书签修复）：随 host 载荷下发，移动端据此守卫「随进程消失」的
        // 客户端态——非空即可（值随机，不锁内容）
        let boot = host.get("bootId").and_then(|b| b.as_str()).unwrap_or("");
        assert!(!boot.is_empty(), "host 载荷必须携带 bootId，实际 {st}");
    }

    /// boot_id 进程内恒定（书签守卫的语义前提：同进程两次读取必须一致）
    #[test]
    fn boot_id_is_stable_within_process() {
        assert_eq!(boot_id(), boot_id());
        assert!(!boot_id().is_empty());
    }

    /// 本机名取值顺序：DB 设置（Some 且非空）> sysinfo > "Tuvis"（P8b 优先级）
    #[test]
    fn display_host_name_prefers_saved_then_sysinfo_then_fallback() {
        // 1) DB 设置非空 → 直接采用
        assert_eq!(
            display_host_name(Some("JARVIS-Win".into()), || panic!(
                "设置命中时不得回落 sysinfo"
            )),
            "JARVIS-Win"
        );
        // 2) DB 未设置 → sysinfo 命中
        assert_eq!(
            display_host_name(None, || Some("mac-studio".into())),
            "mac-studio"
        );
        // 3) 双双未命中 → "Tuvis" 品牌兜底
        assert_eq!(display_host_name(None, || None), "Tuvis");
    }

    /// 空串设置视为未设置（配置损坏不得顶替 sysinfo 真实主机名）
    #[test]
    fn display_host_name_treats_blank_setting_as_unset() {
        assert_eq!(
            display_host_name(Some("".into()), || Some("real-host".into())),
            "real-host",
            "空串设置必须回落 sysinfo（filter 非 empty）"
        );
        assert_eq!(display_host_name(Some("   ".into()), || None), "Tuvis");
    }

    /// platform 判定（P8）：固定三值之一；本机编译目标 darwin → macos
    #[test]
    fn platform_id_is_one_of_three_values() {
        let p = platform_id();
        assert!(
            ["macos", "windows", "linux"].contains(&p),
            "platform 必须是三值之一，实际 {p}"
        );
        // 编译期判定与运行期取值一致性（darwin/arm64 CI 与本机环境）
        if cfg!(target_os = "macos") {
            assert_eq!(p, "macos");
        } else if cfg!(windows) {
            assert_eq!(p, "windows");
        } else {
            assert_eq!(p, "linux");
        }
    }
}

/// T7.1 C2b 装配测试：单 Hub Arc（桌面 managed state ↔ `/m/api/v1`）、启动零
/// 授权/零连接、停服断开。fixture 全部合成（内存 DeviceStore + fake HubBackend），
/// 不触真实账号/DB/网络。
#[cfg(test)]
mod zcode_wiring_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use futures::future::BoxFuture;

    use crate::database::dao::settings::try_set_setting_conn;
    use crate::remote::pairing::DeviceStore;
    use crate::services::zcode_control::{
        codes, set_config, ActionContext, ActionReceipt, AuthProblem, AuthStatus, BoundTarget,
        CapabilityView, ConnectionState, ConnectionView, ControlAction, DeviceRoute, HubBackend,
        OAuthProvider, OpenAuthorize, SessionView, TargetKey, ZResult, ZcodeError, ZcodeHub,
    };

    const URL: &str = "https://zcode.z.ai/remote/v4?sid=synthetic-wire-0001&name=SyntheticWire";

    /// 记录型后端：所有方法只计数（装配/断开断言零授权、零连接）。
    #[derive(Default)]
    struct FakeBackend {
        authorize_calls: AtomicUsize,
        connect_calls: AtomicUsize,
        disconnect_calls: AtomicUsize,
        reset_calls: AtomicUsize,
        /// 模拟 connect 持锁时 disconnect 被挂住（关停有界测试）。
        disconnect_hangs: AtomicBool,
        /// 首次 disconnect 的闸：模拟「清理在超时之后才继续」（默认放行）。
        disconnect_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
        /// 一次性 connect 闸：模拟「自动连接握手已在途」（退出取消在途尝试用）。
        connect_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
        /// C4 启动/唤醒接线：后端是否持有可用授权（默认未授权 = 无 OAuth 记录）。
        authorized: AtomicBool,
        remembered: AtomicBool,
        /// 恢复结果的 problem（如系统保险箱锁定）；`None` = 无问题。
        problem: Mutex<Option<AuthProblem>>,
        restore_calls: AtomicUsize,
    }

    impl FakeBackend {
        fn counters(&self) -> [usize; 4] {
            [
                self.authorize_calls.load(Ordering::SeqCst),
                self.connect_calls.load(Ordering::SeqCst),
                self.disconnect_calls.load(Ordering::SeqCst),
                self.reset_calls.load(Ordering::SeqCst),
            ]
        }
    }

    impl HubBackend for FakeBackend {
        fn authorize<'a>(
            &'a self,
            _provider: OAuthProvider,
            _open: OpenAuthorize,
        ) -> BoxFuture<'a, ZResult<()>> {
            self.authorize_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }

        fn restore_authorization<'a>(&'a self) -> BoxFuture<'a, AuthStatus> {
            self.restore_calls.fetch_add(1, Ordering::SeqCst);
            let status = self.auth_status();
            Box::pin(async move { status })
        }

        fn auth_status(&self) -> AuthStatus {
            AuthStatus {
                authorized: self.authorized.load(Ordering::SeqCst),
                remembered: self.remembered.load(Ordering::SeqCst),
                problem: *self.problem.lock().unwrap(),
                ..AuthStatus::default()
            }
        }

        fn connect<'a>(&'a self, _route: DeviceRoute) -> BoxFuture<'a, ZResult<ConnectionView>> {
            self.connect_calls.fetch_add(1, Ordering::SeqCst);
            let gate = self.connect_gate.lock().unwrap().take();
            Box::pin(async move {
                if let Some(gate) = gate {
                    gate.notified().await;
                }
                Ok(ConnectionView {
                    state: ConnectionState::Paired,
                    generation: 1,
                    reason_code: None,
                    device_label: Some("synthetic-wire".into()),
                })
            })
        }

        fn disconnect<'a>(&'a self) -> BoxFuture<'a, ()> {
            let call = self.disconnect_calls.fetch_add(1, Ordering::SeqCst);
            if self.disconnect_hangs.load(Ordering::SeqCst) {
                return Box::pin(futures::future::pending());
            }
            // 只挂住首次断开（模拟超时后的清理窗口）；第二次断开（锁后收尾）直接放行。
            let gate = if call == 0 {
                self.disconnect_gate.lock().unwrap().take()
            } else {
                None
            };
            Box::pin(async move {
                if let Some(gate) = gate {
                    gate.notified().await;
                }
            })
        }

        fn reset<'a>(&'a self, _generation: u64) -> BoxFuture<'a, ()> {
            self.reset_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {})
        }

        fn bind_session<'a>(&'a self, _key: &'a TargetKey) -> BoxFuture<'a, ZResult<BoundTarget>> {
            Box::pin(async { Err(ZcodeError::of(codes::NO_SESSION)) })
        }

        fn session<'a>(&'a self, _target: &'a BoundTarget) -> BoxFuture<'a, ZResult<SessionView>> {
            Box::pin(async { Err(ZcodeError::of(codes::NOT_READY)) })
        }

        fn execute<'a>(
            &'a self,
            _ctx: &'a ActionContext,
            _target: &'a BoundTarget,
            _action: &'a ControlAction,
        ) -> BoxFuture<'a, ZResult<ActionReceipt>> {
            Box::pin(async { Err(ZcodeError::of(codes::NOT_READY)) })
        }

        fn policy(&self) -> CapabilityView {
            CapabilityView::default()
        }
    }

    /// 内存库 + 合成保存链接（不落真实 ~/.tuvis）。
    fn stored(url: &str) -> DeviceStore {
        let store = DeviceStore::memory();
        store.with(|conn| set_config(conn, url).unwrap());
        store
    }

    fn fake_hub(fake: Arc<FakeBackend>, store: DeviceStore) -> Arc<ZcodeHub> {
        Arc::new(ZcodeHub::with_parts(store, fake, CapabilityView::default()))
    }

    fn noop_open() -> OpenAuthorize {
        Arc::new(|_| Ok(()))
    }

    /// 有界等待（detached 清理跑在 tauri 全局 runtime 上，不忙等也不无限等）。
    async fn wait_until(mut condition: impl FnMut() -> bool, what: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !condition() {
            assert!(
                std::time::Instant::now() < deadline,
                "清理未在 2s 内推进：{what}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    /// 装配只产出**一个** Arc：远程状态（`/m/api/v1`）与桌面 managed state 是同一份。
    #[test]
    fn remote_and_desktop_share_one_hub_arc() {
        let fake = Arc::new(FakeBackend::default());
        let remote_slot: Arc<Mutex<Option<Arc<ZcodeHub>>>> = Arc::new(Mutex::new(None));
        let attach = remote_slot.clone();
        let build_fake = fake.clone();
        let managed = install_zcode_hub_core(
            move || fake_hub(build_fake, stored(URL)),
            move |hub| *attach.lock().unwrap() = Some(hub),
        );

        let guard = remote_slot.lock().unwrap();
        let remote = guard.as_ref().expect("远程 /m/api/v1 必须拿到 Hub");
        assert!(Arc::ptr_eq(&managed, remote), "桌面与手机必须共用同一 Arc");
        assert_eq!(Arc::strong_count(&managed), 2, "全进程只允许一个 Hub 实例");
        assert_eq!(remote.connection().state, ConnectionState::NeedsAuth);
        drop(guard);
        assert_eq!(fake.counters(), [0; 4], "装配不得授权/连接/断开");
    }

    /// C4 新契约：**装配本身**零副作用（已保存链接 → needs_auth、未保存 →
    /// needs_config；两态都零授权、零连接、零事件广播）。启动恢复/自动连接只发生在
    /// `start_zcode_auto_connect_after_restore`（见下方 startup_wiring_* 用例），
    /// 绝不藏在 Hub 构造里。
    #[test]
    fn assembly_does_not_authorize_or_connect() {
        let fake = Arc::new(FakeBackend::default());
        let build_fake = fake.clone();
        let hub = install_zcode_hub_core(move || fake_hub(build_fake, stored(URL)), |_| {});
        assert_eq!(hub.connection().state, ConnectionState::NeedsAuth);
        assert_eq!(fake.counters(), [0; 4]);
        assert!(
            hub.subscribe().try_recv().is_err(),
            "装配不得广播任何连接事件"
        );

        let build_fake = fake.clone();
        let unconfigured =
            install_zcode_hub_core(move || fake_hub(build_fake, DeviceStore::memory()), |_| {});
        assert_eq!(
            unconfigured.connection().state,
            ConnectionState::NeedsConfig
        );
        assert_eq!(fake.counters(), [0; 4], "两态都不得触达后端");
    }

    /// C4 启动接线：先恢复系统存储授权（不打开浏览器），再启动自动连接 worker；
    /// 已记住授权 → 一次恢复、一次连接即 paired，零 OAuth。
    #[tokio::test]
    async fn startup_installs_queue_after_restore_and_shutdown_stops_it() {
        let fake = Arc::new(FakeBackend::default());
        let hub = fake_hub(fake.clone(), DeviceStore::memory());
        start_zcode_auto_connect_after_restore(hub.clone());
        wait_until(|| hub.queue_service().is_some(), "启动必须安装队列服务").await;
        assert_eq!(
            fake.restore_calls.load(Ordering::SeqCst),
            0,
            "未配置链接/远程关闭时启动不得读系统保险箱"
        );
        let service = hub.queue_service().unwrap();
        hub.begin_shutdown();
        assert!(service.is_stopped());
    }
    #[tokio::test]
    async fn startup_wiring_restores_and_auto_connects_once() {
        let fake = Arc::new(FakeBackend::default());
        fake.authorized.store(true, Ordering::SeqCst);
        let store = stored(URL);
        store
            .with(|conn| try_set_setting_conn(conn, KEY_ENABLED, "true"))
            .unwrap();
        let hub = fake_hub(fake.clone(), store);

        start_zcode_auto_connect_after_restore(hub.clone());
        wait_until(
            || hub.connection().state == ConnectionState::Paired,
            "启动接线必须恢复授权并自动连接一次",
        )
        .await;
        assert_eq!(fake.authorize_calls.load(Ordering::SeqCst), 0, "不得 OAuth");
        assert_eq!(fake.connect_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            fake.restore_calls.load(Ordering::SeqCst),
            1,
            "启动助手恢复 + worker 尝试合计只允许读一次系统存储"
        );
    }

    /// C4 启动接线：无 OAuth 记录时只恢复、不连接、不开浏览器（保留旧安全契约）。
    #[tokio::test]
    async fn startup_wiring_without_stored_authorization_never_connects_or_opens_browser() {
        let fake = Arc::new(FakeBackend::default());
        let store = stored(URL);
        store
            .with(|conn| try_set_setting_conn(conn, KEY_ENABLED, "true"))
            .unwrap();
        let hub = fake_hub(fake.clone(), store);

        start_zcode_auto_connect_after_restore(hub.clone());
        wait_until(
            || fake.restore_calls.load(Ordering::SeqCst) >= 1,
            "启动接线必须先恢复授权",
        )
        .await;
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            fake.authorize_calls.load(Ordering::SeqCst),
            0,
            "不得自动 OAuth"
        );
        assert_eq!(
            fake.connect_calls.load(Ordering::SeqCst),
            0,
            "无授权不得连接"
        );
        assert_eq!(hub.connection().state, ConnectionState::NeedsAuth);
    }

    /// P2-7：启动恢复失败（系统保险箱锁定）后 worker 不得再读一次原生存储。
    ///
    /// gate 全开（remote.enabled + auto=true + 链接已保存）：旧实现 worker 会再调一次
    /// `restore_authorization`，restore 次数变 2；启动恢复只允许尝试一次。
    #[tokio::test]
    async fn startup_wiring_locked_restore_is_attempted_only_once() {
        let fake = Arc::new(FakeBackend::default());
        *fake.problem.lock().unwrap() = Some(AuthProblem::LockedOrDenied);
        let store = stored(URL);
        store
            .with(|conn| try_set_setting_conn(conn, KEY_ENABLED, "true"))
            .unwrap();
        let hub = fake_hub(fake.clone(), store);

        start_zcode_auto_connect_after_restore(hub.clone());
        wait_until(
            || hub.auto_attempt_count() >= 1,
            "worker 必须在 gate 全开时跑完首次尝试",
        )
        .await;
        wait_until(
            || hub.auth_status().problem == Some(AuthProblem::LockedOrDenied),
            "首次恢复的锁定问题必须保留在状态里",
        )
        .await;
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            fake.restore_calls.load(Ordering::SeqCst),
            1,
            "锁定失败也只允许尝试一次启动恢复"
        );
        assert_eq!(
            fake.connect_calls.load(Ordering::SeqCst),
            0,
            "锁定未授权不得连接"
        );
        assert_eq!(fake.authorize_calls.load(Ordering::SeqCst), 0, "不得 OAuth");
        assert_eq!(hub.connection().state, ConnectionState::NeedsAuth);
    }

    /// P2-7：启动恢复无凭据（失败）后 worker 打开 gate 也不得二次恢复；零连接零 OAuth。
    #[tokio::test]
    async fn auto_worker_never_reads_native_store_after_startup_restore() {
        let fake = Arc::new(FakeBackend::default());
        let store = stored(URL);
        store
            .with(|conn| try_set_setting_conn(conn, KEY_ENABLED, "true"))
            .unwrap();
        let hub = fake_hub(fake.clone(), store);

        start_zcode_auto_connect_after_restore(hub.clone());
        wait_until(
            || hub.auto_attempt_count() >= 1,
            "gate 全开时 worker 必须跑完首次尝试",
        )
        .await;
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            fake.restore_calls.load(Ordering::SeqCst),
            1,
            "启动恢复只允许尝试一次（worker 不得再读原生存储）"
        );
        assert_eq!(fake.connect_calls.load(Ordering::SeqCst), 0);
        assert_eq!(fake.authorize_calls.load(Ordering::SeqCst), 0);
        assert_eq!(hub.connection().state, ConnectionState::NeedsAuth);
    }

    /// P2-7：显式 connect 是用户点击重试，不受「启动只恢复一次」限制。
    #[tokio::test]
    async fn explicit_connect_still_restores_after_startup_attempt() {
        let fake = Arc::new(FakeBackend::default());
        let store = stored(URL);
        store
            .with(|conn| try_set_setting_conn(conn, KEY_ENABLED, "true"))
            .unwrap();
        let hub = fake_hub(fake.clone(), store);

        start_zcode_auto_connect_after_restore(hub.clone());
        wait_until(
            || fake.restore_calls.load(Ordering::SeqCst) >= 1,
            "启动助手必须先恢复一次",
        )
        .await;
        wait_until(
            || hub.auto_attempt_count() >= 1,
            "worker 必须跑完首次尝试（不得二次恢复）",
        )
        .await;
        assert_eq!(fake.restore_calls.load(Ordering::SeqCst), 1);

        // 用户点击连接：未授权 → 显式重试恢复（仍不打开浏览器/不连接）。
        assert!(hub.connect_requested().await.is_err());
        assert_eq!(
            fake.restore_calls.load(Ordering::SeqCst),
            2,
            "显式 connect 必须能再次触发恢复"
        );
        assert_eq!(fake.authorize_calls.load(Ordering::SeqCst), 0);
        assert_eq!(fake.connect_calls.load(Ordering::SeqCst), 0);
    }

    /// 新契约：未配置链接/远程关闭时，启动不得触碰系统保险箱；worker gate 不通过
    /// 就不恢复，Hub 保持在 needs_auth/needs_config 的安全侧。
    #[tokio::test]
    async fn startup_skips_restore_when_auto_connect_gate_is_closed() {
        let fake = Arc::new(FakeBackend::default());
        fake.authorized.store(true, Ordering::SeqCst);
        fake.remembered.store(true, Ordering::SeqCst);
        let store = stored(URL);
        store
            .with(|conn| {
                try_set_setting_conn(conn, KEY_ENABLED, "false")?;
                try_set_setting_conn(conn, "remote.zcode_auto_connect", "false")
            })
            .unwrap();
        let hub = fake_hub(fake.clone(), store);

        start_zcode_auto_connect_after_restore(hub.clone());
        wait_until(
            || hub.auto_attempt_count() >= 1,
            "worker 必须跑完一次尝试（gate 关闭即停）",
        )
        .await;
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            fake.restore_calls.load(Ordering::SeqCst),
            0,
            "gate 关闭时不得读取系统保险箱"
        );
        assert_eq!(fake.connect_calls.load(Ordering::SeqCst), 0);
        assert_eq!(fake.authorize_calls.load(Ordering::SeqCst), 0);
        assert_eq!(hub.connection().state, ConnectionState::NeedsAuth);
    }

    /// C4 生产唤醒接线可证伪用例：`remote_toggle` 唯一调用 `toggle_remote_and_wake`，
    /// 后者的生产实参是 `wake_zcode_hub_auto_connect`（不是 `|| {}`）。这里经 STATE
    /// 槽放同一个 fake Hub，走**生产包装**分别开启/关闭一次，断言 `auto_attempt_count`
    /// 每次增长（worker 真被唤醒）。把包装里的 wake 换成 `|| {}`，本用例即超时失败。
    #[tokio::test]
    async fn production_toggle_wakes_state_hub() {
        let fake = Arc::new(FakeBackend::default());
        let hub = fake_hub(fake.clone(), stored(URL));
        STATE.set_zcode_hub(hub.clone());
        hub.start_auto_connect();
        wait_until(
            || hub.auto_attempt_count() >= 1,
            "worker 首次尝试（start 自带一次）",
        )
        .await;

        let before_enable = hub.auto_attempt_count();
        toggle_remote_and_wake(true, |_| {}, || Ok(()), || panic!("开启分支不得 stop"))
            .expect("开启包装应成功");
        wait_until(
            || hub.auto_attempt_count() > before_enable,
            "开启成功必须唤醒 STATE 里的同一 Hub（不能是 || {}）",
        )
        .await;

        let before_disable = hub.auto_attempt_count();
        toggle_remote_and_wake(false, |_| {}, || panic!("关闭分支不得 start"), || {})
            .expect("关闭包装应成功");
        wait_until(
            || hub.auto_attempt_count() > before_disable,
            "关闭成功同样必须唤醒 worker（现查 remote.enabled=false 不连接）",
        )
        .await;
        assert_eq!(
            fake.connect_calls.load(Ordering::SeqCst),
            0,
            "remote.enabled 未开：唤醒只做一次 gate 判定，不连接"
        );

        // 清理：把槽换成未启动 worker 的空 Hub，避免其他用例意外唤醒本记录型 fake。
        // （槽按 STATE.sse_registry 身份只增不删，这是唯一可用的复位方式。）
        let inert_fake = Arc::new(FakeBackend::default());
        STATE.set_zcode_hub(fake_hub(inert_fake, DeviceStore::memory()));
    }

    /// 停服 = 显式断开 Hub（关 relay/计时器、状态 offline），**绝不自动重连**；
    /// 未装配时 no-op。
    #[tokio::test]
    async fn remote_stop_disconnects_hub() {
        let fake = Arc::new(FakeBackend::default());
        let hub = fake_hub(fake.clone(), stored(URL));
        hub.authorize(OAuthProvider::Bigmodel, noop_open())
            .await
            .unwrap();
        hub.connect().await.unwrap();
        assert!(hub.connection().is_paired());
        let connects_before = fake.connect_calls.load(Ordering::SeqCst);

        assert!(
            disconnect_zcode_hub_core(Some(hub.clone()), ZCODE_HUB_SHUTDOWN_WAIT, true).await,
            "正常断开应完成"
        );
        assert_eq!(
            fake.disconnect_calls.load(Ordering::SeqCst),
            2,
            "断开 = 先取消在途 + 锁后再关一次"
        );
        assert_eq!(hub.connection().state, ConnectionState::Offline);
        assert!(
            !hub.shutting_down(),
            "远程停服不是退出：不得置单调停机闸（否则重开远程后无法自动恢复）"
        );
        assert_eq!(
            fake.connect_calls.load(Ordering::SeqCst),
            connects_before,
            "停服不得自动重连"
        );
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            hub.connection().state,
            ConnectionState::Offline,
            "无人显式 connect 前必须保持 offline"
        );

        assert!(
            !disconnect_zcode_hub_core(None, ZCODE_HUB_SHUTDOWN_WAIT, true).await,
            "未装配 = no-op"
        );
    }

    /// 终审 scoped Important（exit-only 残留）：静默入口不仅要「不唤醒」，还必须
    /// **单调停机** worker——已在途的自动连接握手被取消后，worker 会自行重试；
    /// 关闭窗口清位后它无需任何唤醒就能再 connect。
    #[tokio::test]
    async fn silent_shutdown_cancels_inflight_auto_attempt() {
        let fake = Arc::new(FakeBackend::default());
        fake.authorized.store(true, Ordering::SeqCst);
        fake.remembered.store(true, Ordering::SeqCst);
        let store = stored(URL);
        store
            .with(|conn| try_set_setting_conn(conn, KEY_ENABLED, "true"))
            .unwrap();
        let hub = fake_hub(fake.clone(), store);
        hub.start_auto_connect();
        wait_until(
            || hub.connection().state == ConnectionState::Paired,
            "前置：自动连接必须已配对",
        )
        .await;
        assert_eq!(fake.connect_calls.load(Ordering::SeqCst), 1);

        // 普通断开会唤醒 worker 立刻开新握手：用闸把它卡在 fake.connect 内
        //（此时它已持 connect_lock，正是退出清理必须取消的在途尝试）。
        let gate = Arc::new(tokio::sync::Notify::new());
        fake.connect_gate.lock().unwrap().replace(gate.clone());
        hub.disconnect().await;
        wait_until(
            || fake.connect_calls.load(Ordering::SeqCst) >= 2,
            "worker 必须已进入在途握手（被闸卡住）",
        )
        .await;

        // 退出静默：begin_shutdown（单调停机）+ begin_disconnect + 静默收尾。
        let silent = {
            let hub = hub.clone();
            tokio::spawn(async move {
                disconnect_zcode_hub_core(Some(hub), ZCODE_HUB_SHUTDOWN_WAIT, false).await
            })
        };
        wait_until(
            || hub.connection().state == ConnectionState::Offline,
            "静默前半段必须立即 offline",
        )
        .await;
        assert!(
            hub.shutting_down(),
            "静默退出必须先置单调停机闸（不能只去 wake）"
        );

        // 放行在途握手：结果作废；worker 不得凭旧轮次再发起 connect。
        gate.notify_one();
        assert!(silent.await.expect("spawn 不应 panic"), "静默关闭应完成");
        assert_eq!(
            fake.connect_calls.load(Ordering::SeqCst),
            2,
            "退出不得再发起新的 connect"
        );
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            fake.connect_calls.load(Ordering::SeqCst),
            2,
            "停机后 worker 绝不自重连"
        );
        assert_eq!(hub.connection().state, ConnectionState::Offline);
    }

    /// 退出路径回归（P2-5 补唤醒不得外溢）：自动连接/远程/链接全开且已配对时，
    /// **静默**入口（`disconnect_zcode_hub_silent`）只唤醒 worker 做停机取消
    ///（`begin_shutdown`），绝不补「可重连」的唤醒——退出只释放，不自动重连。
    ///
    /// 终审补充：停机是**单调**的（`shutting_down` 不撤销）——退出后的显式唤醒同样
    /// 不得重连（进程即将终结，绝不复活连接）。
    #[tokio::test]
    async fn silent_shutdown_does_not_wake_auto_connect() {
        let fake = Arc::new(FakeBackend::default());
        fake.authorized.store(true, Ordering::SeqCst);
        fake.remembered.store(true, Ordering::SeqCst);
        let store = stored(URL);
        store
            .with(|conn| try_set_setting_conn(conn, KEY_ENABLED, "true"))
            .unwrap();
        let hub = fake_hub(fake.clone(), store);
        hub.start_auto_connect();
        wait_until(
            || hub.connection().state == ConnectionState::Paired,
            "前置：自动连接必须已配对",
        )
        .await;
        let connects = fake.connect_calls.load(Ordering::SeqCst);

        // 退出清理内核：begin（同步前半段）+ finish(..., wake=false)。
        assert!(
            disconnect_zcode_hub_core(Some(hub.clone()), ZCODE_HUB_SHUTDOWN_WAIT, false).await,
            "静默断开应完成"
        );
        assert_eq!(hub.connection().state, ConnectionState::Offline);

        // 观察窗：`begin_shutdown` 的唤醒只允许让 worker 跑出一次 Stopped；
        // 若误走「可重连」的唤醒，这里会看到新 connect。
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            fake.connect_calls.load(Ordering::SeqCst),
            connects,
            "退出静默断开后不得自动重连"
        );
        assert_eq!(hub.connection().state, ConnectionState::Offline);
        assert!(hub.shutting_down(), "静默退出必须置单调停机闸");

        // 单调停机：退出后的显式唤醒也不得重连（不复活即将终结的进程连接）。
        hub.wake_auto_connect();
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            fake.connect_calls.load(Ordering::SeqCst),
            connects,
            "停机后即使显式唤醒也不得自动连接"
        );
        assert_eq!(hub.connection().state, ConnectionState::Offline);
    }

    /// 关停任务必须有界：清理被挂住时，内核按上限返回 false，Hub 仍**立即** offline，
    /// 绝不无限悬住（调用线程不等待，后台任务也不许永久占着）。
    #[tokio::test]
    async fn shutdown_disconnect_is_bounded_even_when_disconnect_hangs() {
        let fake = Arc::new(FakeBackend::default());
        fake.disconnect_hangs.store(true, Ordering::SeqCst);
        let hub = fake_hub(fake.clone(), stored(URL));
        hub.authorize(OAuthProvider::Bigmodel, noop_open())
            .await
            .unwrap();

        let started = std::time::Instant::now();
        let completed = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            disconnect_zcode_hub_core(
                Some(hub.clone()),
                std::time::Duration::from_millis(50),
                true,
            ),
        )
        .await
        .expect("关停内核必须在有界时间内返回");
        assert!(!completed, "超时必须有界返回 false");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "超时不得超过上限太多"
        );
        // 同步前半段已落定：即便清理永远挂住，状态也不得以 paired 挂账。
        assert_eq!(hub.connection().state, ConnectionState::Offline);
        wait_until(
            || fake.disconnect_calls.load(Ordering::SeqCst) >= 1,
            "detached 清理必须已发起 backend.disconnect",
        )
        .await;
    }

    /// 超时只放弃**等待**，绝不取消清理：首次 disconnect 被挂住时内核按上限返回
    /// false，此时 Hub 已 Offline；放行后 detached 清理继续（拿到 connect_lock →
    /// 第二次 backend.disconnect），证明没有被 timeout 连根取消。
    #[tokio::test]
    async fn shutdown_timeout_does_not_cancel_cleanup() {
        let fake = Arc::new(FakeBackend::default());
        let gate = Arc::new(tokio::sync::Notify::new());
        fake.disconnect_gate.lock().unwrap().replace(gate.clone());
        let hub = fake_hub(fake.clone(), stored(URL));
        hub.authorize(OAuthProvider::Bigmodel, noop_open())
            .await
            .unwrap();
        hub.connect().await.unwrap();
        assert!(hub.connection().is_paired());

        let completed = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            disconnect_zcode_hub_core(
                Some(hub.clone()),
                std::time::Duration::from_millis(50),
                true,
            ),
        )
        .await
        .expect("关停内核必须在有界时间内返回");
        assert!(!completed, "清理被挂住 ⇒ 有界返回 false");
        // begin 是同步的：超时返回时 Hub 必须已经 Offline（旧实现会等到清理完成）。
        assert_eq!(hub.connection().state, ConnectionState::Offline);
        wait_until(
            || fake.disconnect_calls.load(Ordering::SeqCst) >= 1,
            "detached 清理必须已发起 backend.disconnect",
        )
        .await;

        // 放行首次断开：清理继续跑完（第二次断开证明超时没有取消它）。
        gate.notify_one();
        wait_until(
            || fake.disconnect_calls.load(Ordering::SeqCst) >= 2,
            "超时后清理必须继续到锁后收尾",
        )
        .await;
        assert_eq!(
            hub.connection().state,
            ConnectionState::Offline,
            "清理不得自动重连"
        );
        assert_eq!(
            fake.connect_calls.load(Ordering::SeqCst),
            1,
            "关停不得触发新的后端连接"
        );
        assert_eq!(fake.authorize_calls.load(Ordering::SeqCst), 1); // 前置：仅首次授权

        // 清理收尾后 CloseGuard 已清位：显式 connect 可达且保留 JWT（不重授权）。
        let reconnected = hub.connect().await.expect("closing 已清位，显式重连应成功");
        assert!(reconnected.is_paired());
        assert_eq!(
            fake.connect_calls.load(Ordering::SeqCst),
            2,
            "只有用户显式 connect 才允许再连"
        );
        assert_eq!(
            fake.authorize_calls.load(Ordering::SeqCst),
            1,
            "关停/重连不得重新授权（JWT 保留）"
        );
    }
}

// ==== Task 1（RED → GREEN）：NQ 生产候选真正只读取获准线程 A ====
#[cfg(all(windows, test))]
mod nq_a_only_source_tests {
    use super::*;
    use crate::remote::codex_native_queue_identity as identity;
    use rusqlite::Connection;
    use std::path::PathBuf;

    const THREAD_A: &str = "01a17628-1111-7def-8123-000000000001";
    const THREAD_B: &str = "01a17628-1111-7def-8123-000000000002";
    const B_BODY: &str = "NQ-TASK1-B-BODY-SENTINEL";
    const OTHER_BODY: &str = "NQ-TASK1-OTHER-HISTORY-SENTINEL";

    /// 同时落 A、B 与另一工具历史夹具的真正磁盘隔离根。任何通用扫描一旦发生，
    /// 这些正文都会被打开；A 专用源则完全不碰它们。
    struct NqEnv {
        _lock: std::sync::MutexGuard<'static, ()>,
        root: tempfile::TempDir,
        old: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl NqEnv {
        fn new() -> Self {
            let lock = crate::remote::codex_uia_send::tests::CANDIDATE_ENV_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let root = tempfile::tempdir().expect("隔离根");
            let tuvis = root.path().join(".tuvis");
            std::fs::create_dir(&tuvis).expect(".tuvis");
            let keys = [
                "TUVIS_HOME",
                super::codex_native_queue::ENV_SEND,
                super::codex_native_queue::ENV_THREAD,
                "TUVIS_CODEX_UIA_SEND",
                "TUVIS_CODEX_UIA_THREADS",
                "CODEX_HOME",
            ];
            let old = keys.iter().map(|k| (*k, std::env::var_os(k))).collect();
            std::env::set_var("TUVIS_HOME", root.path());
            std::env::set_var(super::codex_native_queue::ENV_SEND, "1");
            std::env::set_var(super::codex_native_queue::ENV_THREAD, THREAD_A);
            std::env::remove_var("TUVIS_CODEX_UIA_SEND");
            std::env::remove_var("TUVIS_CODEX_UIA_THREADS");
            std::env::remove_var("CODEX_HOME");

            let codex_home = root.path().join(".codex");
            let sessions = codex_home.join("sessions/2026/12/07");
            std::fs::create_dir_all(&sessions).expect("sessions 目录");
            let rollout_a = sessions.join(format!("rollout-a-{THREAD_A}.jsonl"));
            let rollout_b = sessions.join(format!("rollout-b-{THREAD_B}.jsonl"));
            std::fs::write(
                &rollout_a,
                format!(
                    "{}\n{}\n",
                    serde_json::json!({"ordinal":0,"type":"session_meta","payload":{"id":THREAD_A,"originator":"Codex Desktop","cwd":"C:/tmp/a"}}),
                    serde_json::json!({"ordinal":1,"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD_A,"item":{"type":"userMessage","text":"A-BODY"}}})
                ),
            )
            .expect("A rollout");
            std::fs::write(
                &rollout_b,
                format!(
                    "{}\n{}\n",
                    serde_json::json!({"ordinal":0,"type":"session_meta","payload":{"id":THREAD_B,"originator":"Codex Desktop","cwd":"C:/tmp/b"}}),
                    serde_json::json!({"ordinal":1,"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD_B,"item":{"type":"userMessage","text":B_BODY}}})
                ),
            )
            .expect("B rollout");
            let db = Connection::open(codex_home.join("state_5.sqlite")).expect("state db");
            db.execute_batch(
                "CREATE TABLE threads(id TEXT PRIMARY KEY, source TEXT, archived INTEGER, rollout_path TEXT NOT NULL); DELETE FROM threads;",
            )
            .expect("threads 表");
            for (id, path) in [(THREAD_A, &rollout_a), (THREAD_B, &rollout_b)] {
                db.execute(
                    "INSERT INTO threads VALUES(?1,'app',0,?2)",
                    rusqlite::params![id, path.to_string_lossy()],
                )
                .expect("线程行");
            }
            drop(db);
            let other = root.path().join(".dsh/sessions/other.jsonl");
            std::fs::create_dir_all(other.parent().unwrap()).expect("dsh 目录");
            std::fs::write(&other, OTHER_BODY).expect("另一工具历史");

            let locator = identity::NativeQueueAppThreadLocator::resolve_with_roots(
                PathBuf::from(root.path()),
                codex_home,
                THREAD_A,
            )
            .expect("A 定位器");
            identity::install_test_native_queue_runtime(Some(identity::NativeQueueRuntime {
                locator,
                test_only: true,
            }));
            Self {
                _lock: lock,
                root,
                old,
            }
        }
    }

    impl Drop for NqEnv {
        fn drop(&mut self) {
            identity::install_test_native_queue_runtime(None);
            for (key, previous) in &self.old {
                match previous {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
            let _ = &self.root;
        }
    }

    /// 造一份「通用历史扫描产物」——含 B 与另一工具的卡，绝不含 A。
    /// 旧实现把它过滤成 A（或空）后才交前端；新实现必须压根不消费它。
    fn generic_scan_snapshot() -> crate::session::SessionsResponse {
        crate::session::SessionsResponse {
            sessions: [
                (THREAD_B, crate::session::AgentType::Codex),
                ("other-tool-history", crate::session::AgentType::Claude),
            ]
            .into_iter()
            .map(|(id, agent_type)| crate::session::Session {
                id: id.to_string(),
                agent_type,
                project_name: String::new(),
                project_path: String::new(),
                title: None,
                git_branch: None,
                github_url: None,
                status: crate::session::SessionStatus::Idle,
                last_message: Some(format!("{B_BODY}/{OTHER_BODY}")),
                last_message_role: None,
                last_message_subagent_report: false,
                flap_from_subagent_activity: false,
                last_activity_at: String::new(),
                pid: 0,
                cpu_usage: 0.0,
                active_subagent_count: 0,
                form: crate::session::ProcessForm::App,
                jump_supported: false,
                unread: false,
                unread_turned_green_at_ms: None,
                dsh_instance_id: None,
                dsh_subagent: None,
            })
            .collect(),
            total_count: 2,
            waiting_count: 0,
        }
    }

    /// 生产装配入口（STATE）的显示源必须是 A 专用源：通用快照只有 B/另一工具时，
    /// 结果只能是 A 本人；不得把通用扫描结果过滤成 A（那样 B 正文已经被打开）。
    #[test]
    #[ignore = "子进程隔离运行：全局 NQ 运行态不得污染并行用例"]
    fn nq_task1_child_production_state_display_source_is_a_only_not_filtered_generic_scan() {
        let env = NqEnv::new();
        assert!(
            super::codex_native_queue::candidate_enabled(),
            "前置：NQ 测试运行态已建立"
        );
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::reset_for_test();
        crate::adapter::scan_bus::publish_for_test(generic_scan_snapshot);
        let st = state_for_test();
        let display = (st.session_source)();
        assert_eq!(
            display.sessions.len(),
            1,
            "NQ 候选只列批准线程 A，实际：{display:?}"
        );
        assert_eq!(display.sessions[0].id, THREAD_A);
        let json = serde_json::to_string(&display).expect("序列化");
        assert!(!json.contains(THREAD_B), "B 不得出现在 NQ 会话源");
        assert!(!json.contains(B_BODY), "B 正文不得被 NQ 会话源打开");
        assert!(
            !json.contains(OTHER_BODY),
            "另一工具历史不得被 NQ 会话源打开"
        );
        assert_eq!(crate::adapter::scan_bus::scan_total(), 0);
        let _ = env;
    }

    /// 生产装配入口的动作源（领票 / 写前复核）必须是 A 专用源：通用快照只有
    /// B/另一工具时结果仍只能是 A，零通用扫描、零 B/另一工具历史打开。
    /// 不在此处制造过期快照等待——全局 NQ 运行态的在场窗口越短，越不会污染并行用例。
    #[test]
    #[ignore = "子进程隔离运行：全局 NQ 运行态不得污染并行用例"]
    fn nq_task1_child_production_state_action_source_is_a_only_not_filtered_generic_scan() {
        let env = NqEnv::new();
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::reset_for_test();
        crate::adapter::scan_bus::publish_for_test(generic_scan_snapshot);
        let st = state_for_test();
        let action = (st.fresh_session_source)();
        assert_eq!(action.sessions.len(), 1, "动作路径只允许 A");
        assert_eq!(action.sessions[0].id, THREAD_A);
        assert!(!serde_json::to_string(&action).unwrap().contains(B_BODY));
        assert_eq!(crate::adapter::scan_bus::scan_total(), 0);
        let _ = env;
    }

    /// Task 1 总入口（并行安全）：全局 NQ 运行态是进程级单例，若在本进程的
    /// 并行用例里安装会让其它非候选端点误判为候选（403/503）。因此上面 7 条
    /// 真正触碰运行态的用例标记 `#[ignore]`，由本 runner 在**独立子进程**里
    /// 串行重放；生产装配/路由/端点入口全部在子进程内原样执行。
    #[test]
    fn nq_task1_subprocess_runner() {
        let exe = std::env::current_exe().expect("测试进程路径");
        let output = std::process::Command::new(exe)
            .env_remove("TUVIS_CODEX_UIA_SEND")
            .env_remove("TUVIS_CODEX_NATIVE_QUEUE_SEND")
            .args(["--ignored", "nq_task1_child", "--test-threads=1"])
            .output()
            .expect("启动 NQ 子进程");
        assert!(
            output.status.success(),
            "NQ A 专用源子进程用例必须全绿：\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("7 passed") && !stdout.contains("FAILED"),
            "7 条子进程用例必须全部命中：{stdout}"
        );
    }
}
