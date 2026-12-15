//! 候选构建的隔离启动守卫。
//!
//! Windows UIA 候选使用独立 identifier 和仅 debug 的启动协议。启动器设置
//! `TUVIS_HOME`、`TUVIS_WINDOWS_UIA_CANDIDATE_PORT`、`TUVIS_CODEX_UIA_SEND=1`、
//! `TUVIS_CODEX_UIA_THREADS`，不传命令行参数。根中需有归属标记。守卫是启动
//! 时的隔离检查，不替代服务端鉴权、监听 bind 或启动器的成品指纹检查。
//! Windows 候选防误配置和预存重定向，不防同用户运行时篡改。T6 应记录隔离根
//! 和数据树在候选运行期间未被其他进程替换。
//!
//! 原 macOS 守卫（2026-11-13 用户裁决）使用 identifier [`CANDIDATE_IDENTIFIER`]：`run()` 取得 Tauri
//! Context 后、**任何日志/数据库/资源/Hook/桥接/远程恢复之前**调用
//! [`verify_candidate_startup`]，任一条件不满足即输出 [`EXIT_MESSAGE`] 并立即
//! 退出——防止候选从程序坞直开落到真实 HOME 写真实 `~/.tuvis`（两轮冒烟实录）。
//!
//! 隔离启动条件由 `scripts/run-candidate.sh` 注入：
//! - `TUVIS_CANDIDATE_ROOT`：本次启动的数据根（脚本已做 realpath 与归属标记）；
//! - `TUVIS_CANDIDATE_RUN_ID`：本次运行标识（tmux socket / 运行记录关联）；
//! - `TUVIS_CANDIDATE_APP`：候选 .app 真实路径（核对 current_exe 确在包内）。
//!
//! 已知边界（如实声明）：归一化用 `canonicalize`，要求路径已存在；不存在的路径
//! 按字面前缀与组件检查（不解析链接）。这是启动门禁的最小充分集，不替代
//! `run-candidate.sh` 的体检。

// 原生队列第一阶段候选（T4 冻结夹具）：feature 只允许 debug 证据构建。
// release + 该特性必须编译失败，防止候选能力随发行物外流。
#[cfg(all(not(debug_assertions), feature = "native-queue-phase1-candidate"))]
compile_error!("native-queue-phase1-candidate 仅允许 debug 证据构建（release 构建显式拒绝）");

/// 候选构建的 bundle identifier（与 scripts/tauri.candidate.conf.json 同源）。
pub const CANDIDATE_IDENTIFIER: &str = "com.jarvis.tuvis.candidate";

/// 与 Windows 专用 Tauri 配置及 `-Start` 启动器同源。
pub(crate) const WINDOWS_UIA_IDENTIFIER: &str = "com.jarvis.tuvis.windows-uia-candidate";

/// 不可伪造的原生队列启动许可；只能由候选启动守卫成功或回环宿主测试入口签发。
#[derive(Debug)]
pub(crate) struct NativeQueueStartupPermit {
    _private: (),
}

impl NativeQueueStartupPermit {
    pub(crate) fn issue_from_guard() -> Self {
        Self { _private: () }
    }

    #[cfg(feature = "native-queue-e2e")]
    pub(crate) fn issue_loopback_test_permit() -> Self {
        Self { _private: () }
    }
}
///
/// 与 `scripts/tauri.windows-native-queue-candidate.conf.json` 及启动器
/// `-NativeQueuePhase1` 同源；与 UIA 候选完全独立（不同 identifier、数据根、
/// 端口、Cookie、批准设备文件、feature 与回环自检），不得互相代签。
#[cfg(windows)]
pub(crate) const WINDOWS_NATIVE_QUEUE_IDENTIFIER: &str =
    "com.jarvis.tuvis.windows-native-queue-candidate";

/// **Windows Codex Native Dev 专用形态**的 bundle identifier。
///
/// 与 `scripts/tauri.windows-codex-native-dev.conf.json` 及启动器 `-CodexNativeDev`
/// 同源；与 M1 原生队列候选、UIA 候选、日用实例**三者都不同**——identifier 是
/// 启动形态的第一道身份判据（守卫据此拒绝「用专用配置启动日用 exe」与反向误配）。
#[cfg(windows)]
pub(crate) const WINDOWS_CODEX_NATIVE_DEV_IDENTIFIER: &str =
    "com.jarvis.tuvis.windows-codex-native-dev";

/// **专用 dev 启动许可**（permit）的规范路径。
///
/// **归属裁决**：类型**定义**在 `remote::windows_codex_dev_runtime`（该模块必须保持
/// 零 crate 内引用，理由见那里的模块文档），守卫侧只做**重导出**——这样
/// `crate::candidate_guard::ScopedDevStartupPermit` 与
/// `crate::remote::windows_codex_dev_runtime::ScopedDevStartupPermit` 是**同一个
/// 类型**，不存在两个同名 permit。
///
/// 生产构造者是本模块的 [`verify_windows_codex_native_dev_startup`]；permit 的
/// 字段全私有，唯一构造入口是 `pub(crate)`，请求/环境路径拿不到它。
#[cfg(all(windows, debug_assertions))]
pub(crate) use crate::remote::windows_codex_dev_runtime::ScopedDevStartupPermit;

/// 非脚本启动被拒时向用户展示的消息（stderr + macOS 弹窗尽力呈现）。
pub const EXIT_MESSAGE: &str = "请通过候选启动脚本打开";

/// 隔离启动所需的进程环境（全部可缺省——缺省即验证失败）。
pub struct CandidateStartupEnv {
    pub data_root: Option<String>,
    pub run_id: Option<String>,
    pub app_bundle: Option<String>,
    pub home: Option<std::path::PathBuf>,
    pub xdg_config: Option<std::path::PathBuf>,
    pub xdg_data: Option<std::path::PathBuf>,
    pub xdg_state: Option<std::path::PathBuf>,
}

impl CandidateStartupEnv {
    /// 从进程环境收集（release 数据目录由 HOME 锚定，TUVIS_HOME 单独设不足以
    /// 改变 release 的数据目录——故以 HOME 与 XDG 三件套为准）。
    pub fn from_process_env() -> Self {
        Self {
            data_root: std::env::var("TUVIS_CANDIDATE_ROOT").ok(),
            run_id: std::env::var("TUVIS_CANDIDATE_RUN_ID").ok(),
            app_bundle: std::env::var("TUVIS_CANDIDATE_APP").ok(),
            home: std::env::var_os("HOME").map(std::path::PathBuf::from),
            xdg_config: std::env::var_os("XDG_CONFIG_HOME").map(std::path::PathBuf::from),
            xdg_data: std::env::var_os("XDG_DATA_HOME").map(std::path::PathBuf::from),
            xdg_state: std::env::var_os("XDG_STATE_HOME").map(std::path::PathBuf::from),
        }
    }
}

fn fail(reason: &str) -> Result<(), String> {
    Err(format!("{EXIT_MESSAGE}（{reason}）"))
}

fn canonicalize_existing(path: &std::path::Path) -> Option<std::path::PathBuf> {
    std::fs::canonicalize(path).ok()
}

/// 路径是否落在 `root`（canonicalize 后）之内或与 root 相等。
/// 不存在的路径：按字面归一（去 `.`/`..`）后与前缀比较——不解析链接，
/// 启动门禁按「启动前未创建的路径只能是脚本约定形状」处理。
fn within_root(root: &std::path::Path, path: &std::path::Path) -> bool {
    let root_canon = canonicalize_existing(root);
    let path_canon = canonicalize_existing(path);
    match (root_canon, path_canon) {
        (Some(r), Some(p)) => p.starts_with(&r),
        _ => {
            // 至少一侧不存在：字面归一比较
            let normalize = |p: &std::path::Path| -> std::path::PathBuf {
                let mut out = std::path::PathBuf::new();
                for comp in p.components() {
                    match comp {
                        std::path::Component::CurDir => {}
                        std::path::Component::ParentDir => {
                            out.pop();
                        }
                        other => out.push(other.as_os_str()),
                    }
                }
                out
            };
            normalize(path).starts_with(normalize(root))
        }
    }
}

fn is_safe_run_id(run_id: &str) -> bool {
    !run_id.is_empty()
        && run_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn reject_symlink(path: &std::path::Path, what: &str) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                fail(&format!(
                    "{what} 是符号链接，疑似指向真实目录: {}",
                    path.display()
                ))
            } else {
                Ok(())
            }
        }
        // 不存在 = 本次启动尚未创建，符合启动前形状
        Err(_) => Ok(()),
    }
}

/// 磁盘核验：候选根内的关键对象不得经符号链接指向真实目录；归属标记必须在。
fn verify_paths_on_disk(root: &std::path::Path) -> Result<(), String> {
    let marker = root.join(".tuvis-candidate-owner");
    match std::fs::symlink_metadata(&marker) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => fail("归属标记不是普通文件")?,
        Err(_) => fail("缺少候选归属标记（数据根不是由候选启动脚本创建）")?,
    }
    reject_symlink(&root.join(".tuvis"), "候选 .tuvis 目录")?;
    let db = root.join(".tuvis").join("tuvis.db");
    if let Ok(meta) = std::fs::symlink_metadata(&db) {
        if meta.file_type().is_symlink() {
            fail(&format!("候选数据库是符号链接: {}", db.display()))?;
        }
        if !meta.is_file() {
            fail(&format!("候选数据库不是普通文件: {}", db.display()))?;
        }
    }
    reject_symlink(&root.join(".config"), "候选 .config 目录")?;
    reject_symlink(&root.join(".config").join("opencode"), "OpenCode 配置目录")?;
    Ok(())
}

/// 候选隔离启动核验（见模块文档）。任何失败返回含 [`EXIT_MESSAGE`] 的错误。
pub fn verify_candidate_startup(
    env: &CandidateStartupEnv,
    current_exe: Option<std::path::PathBuf>,
) -> Result<(), String> {
    // ① 数据根：存在、绝对、无 ".."、真实存在
    let Some(data_root) = env.data_root.as_deref() else {
        return fail("缺少 TUVIS_CANDIDATE_ROOT（未经理赔脚本启动）");
    };
    let root = std::path::Path::new(data_root);
    if !root.is_absolute() {
        return fail("数据根不是绝对路径");
    }
    for comp in root.components() {
        if matches!(comp, std::path::Component::ParentDir) {
            return fail("数据根路径含 \"..\" 组件");
        }
    }
    if !root.is_dir() {
        return fail("数据根不存在或不是目录");
    }

    // ② 本次运行标识
    let Some(run_id) = env.run_id.as_deref() else {
        return fail("缺少 TUVIS_CANDIDATE_RUN_ID");
    };
    if !is_safe_run_id(run_id) {
        return fail("运行标识为空或含非法字符");
    }

    // ③ 候选 .app：current_exe 必须真实落在包内（release 实际路径核对）
    let Some(app_bundle) = env.app_bundle.as_deref() else {
        return fail("缺少 TUVIS_CANDIDATE_APP");
    };
    let bundle = std::path::Path::new(app_bundle);
    if !bundle.is_absolute() {
        return fail("候选 .app 路径不是绝对路径");
    }
    let Some(exe) = current_exe else {
        return fail("无法取得当前可执行文件路径");
    };
    let Some(exe_canon) = canonicalize_existing(&exe) else {
        return fail("当前可执行文件路径无法解析");
    };
    let Some(bundle_canon) = canonicalize_existing(bundle) else {
        return fail("候选 .app 路径无法解析");
    };
    if !exe_canon.starts_with(&bundle_canon) {
        return fail(&format!(
            "当前可执行文件 {} 不在候选包 {} 内",
            exe_canon.display(),
            bundle_canon.display()
        ));
    }

    // ④ HOME 必须就是数据根（release 数据目录由 HOME 锚定）
    let Some(home) = env.home.as_ref() else {
        return fail("无法取得 HOME");
    };
    let Some(home_canon) = canonicalize_existing(home) else {
        return fail("HOME 无法解析");
    };
    let Some(root_canon) = canonicalize_existing(root) else {
        return fail("数据根无法解析");
    };
    if home_canon != root_canon {
        return fail(&format!(
            "HOME ({}) 不在隔离数据根 ({}) 内",
            home_canon.display(),
            root_canon.display()
        ));
    }

    // ⑤ OpenCode 配置/数据/状态路径必须都落在数据根内
    for (what, path) in [
        ("XDG_CONFIG_HOME", env.xdg_config.as_ref()),
        ("XDG_DATA_HOME", env.xdg_data.as_ref()),
        ("XDG_STATE_HOME", env.xdg_state.as_ref()),
    ] {
        if let Some(path) = path {
            if !within_root(root, path) {
                return fail(&format!("{what} ({}) 不在隔离数据根内", path.display()));
            }
        }
        // None：回落 home 下标准位置（home == root，等价满足）
    }

    // ⑥ 磁盘核验：无符号链接逃逸 + 归属标记
    verify_paths_on_disk(root)?;

    Ok(())
}

/// 已通过启动守卫的固定端口，仅表示配置已验证，不表示监听存活。
pub fn windows_uia_candidate_port() -> Option<u16> {
    #[cfg(windows)]
    return windows_uia::PORT.get().copied();
    #[cfg(not(windows))]
    None
}

/// 原生队列候选已通过守卫的固定端口（启动器固定 19430）；仅表示配置已验证，
/// 不表示监听存活。
#[cfg(windows)]
#[allow(dead_code)]
pub fn windows_native_queue_candidate_port() -> Option<u16> {
    windows_native_queue::port()
}

#[cfg(any(debug_assertions, test))]
pub(crate) fn should_open_debug_devtools(windows: bool, probe_present: bool) -> bool {
    !windows || !probe_present
}

#[cfg(test)]
#[test]
fn f0_probe_only_suppresses_windows_devtools() {
    assert!(should_open_debug_devtools(false, true));
    assert!(should_open_debug_devtools(false, false));
    assert!(!should_open_debug_devtools(true, true));
    assert!(should_open_debug_devtools(true, false));
}

/// 测试宿主（`uia_candidate_e2e`）第一次写盘前的隔离根校验/创建入口。
#[cfg(windows)]
pub(crate) use windows_uia::ensure_isolated_e2e_root;
/// 守卫阶段预留的候选监听句柄（`server` 在 serve 前取走）。
#[cfg(windows)]
pub(crate) use windows_uia::take_reserved_listener as take_windows_uia_candidate_listener;
#[cfg(windows)]
pub(crate) use windows_uia::verify_windows_uia_startup;
#[cfg(all(windows, test, debug_assertions))]
pub(crate) use windows_uia::verify_windows_uia_startup_with_args;

/// 原生队列守卫阶段预留的监听句柄，由 NQ server 取走。
#[cfg(windows)]
pub(crate) use windows_native_queue::take_reserved_listener as take_windows_native_queue_candidate_listener;
/// 原生队列候选启动守卫（T4 GREEN 在监听前调用）。
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) use windows_native_queue::verify_windows_native_queue_startup;
#[cfg(all(windows, test, debug_assertions))]
#[allow(dead_code)]
pub(crate) use windows_native_queue::verify_windows_native_queue_startup_with_args;
/// 原生队列测试宿主（`native_queue_candidate_e2e`）的隔离根入口。
///
/// 只在 debug 或显式启用 `native-queue-e2e` 时公开；该 bin 自身也以
/// `required-features = ["native-queue-e2e"]` 门控，不进入候选/发行构建。
#[cfg(all(windows, any(debug_assertions, feature = "native-queue-e2e")))]
pub use windows_native_queue::{
    create_isolated_native_queue_e2e_run_root, ensure_isolated_native_queue_e2e_root,
};

/// **Windows Codex Native Dev 专用形态**（M2 Task 5）的启动守卫与产物。
///
/// 与 M1 的 `verify_windows_native_queue_startup` **完全独立**：不同 identifier、
/// 数据根、端口、Cookie、批准文件、feature；不写 M1 的全局 port/locator，不翻转
/// `candidate_enabled()`。
#[cfg(all(windows, debug_assertions))]
#[allow(dead_code, unused_imports)]
pub(crate) use windows_codex_native_dev::verify_windows_codex_native_dev_startup;
/// 生产入口：监听绑定 `listen_ip:19431` 并携带绑定事实签发 permit。
#[cfg(all(windows, debug_assertions))]
#[allow(dead_code, unused_imports)]
pub(crate) use windows_codex_native_dev::verify_windows_codex_native_dev_startup_with_ip;
/// 守卫链已证明的绑定事实（由 `lib.rs` 的范围内前置检查填写）。
#[cfg(all(windows, debug_assertions))]
#[allow(dead_code, unused_imports)]
pub(crate) use windows_codex_native_dev::ScopedDevPreflightFacts;
/// 专用形态的守卫产物（持有独占 lease + 预留 listener）。
#[cfg(all(windows, debug_assertions))]
#[allow(dead_code, unused_imports)]
pub(crate) use windows_codex_native_dev::WindowsCodexNativeDevStartup;
/// 专用形态预留的监听句柄（供专用 listener 取走）。
#[cfg(all(windows, debug_assertions))]
#[allow(dead_code, unused_imports)]
pub(crate) use windows_codex_native_dev::take_reserved_listener as take_windows_codex_native_dev_listener;

#[cfg(windows)]
mod windows_uia {
    use std::ffi::c_void;
    use std::ffi::OsStr;
    use std::fs::{self, Metadata, OpenOptions};
    use std::io::Read;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::path::{Component, Path, PathBuf, Prefix};
    use std::sync::OnceLock;

    use super::WINDOWS_UIA_IDENTIFIER;
    const WINDOWS_UIA_OWNER_MARKER: &str = ".tuvis-windows-uia-candidate-owner";
    const PORT_ENV: &str = "TUVIS_WINDOWS_UIA_CANDIDATE_PORT";
    const REPARSE_POINT: u32 = 0x400;
    pub(super) static PORT: OnceLock<u16> = OnceLock::new();

    fn candidate_requested(port: bool, send: Option<&OsStr>, threads: bool) -> bool {
        port || match send {
            Some(value) => value != "0",
            None => threads,
        }
    }

    fn windows_uia_build(id: &str, debug: bool, candidate_env: bool) -> Result<bool, &'static str> {
        match (id == WINDOWS_UIA_IDENTIFIER, debug, candidate_env) {
            (true, true, _) => Ok(true),
            (true, false, _) => Err("windows_uia_candidate_requires_debug"),
            (false, _, true) => Err("windows_uia_candidate_wrong_identifier"),
            (false, _, false) => Ok(false),
        }
    }

    fn windows_uia_port_from(raw: Option<&str>) -> Result<u16, &'static str> {
        raw.filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|&n| n != 0 && n != 9420)
            .ok_or("windows_uia_candidate_invalid_port")
    }

    pub(super) fn ordinary(meta: &Metadata) -> bool {
        meta.file_attributes() & REPARSE_POINT == 0
    }

    pub(super) fn path_key(path: &Path) -> PathBuf {
        // canonicalize 已统一卷名和分隔符；Windows 普通目录不区分大小写。
        PathBuf::from(path.to_string_lossy().to_lowercase())
    }

    fn verify_windows_uia_root(root: &Path, daily_home: &Path) -> Result<PathBuf, &'static str> {
        const INVALID: &str = "windows_uia_candidate_unsafe_root";
        if !root.is_absolute()
            || !matches!(root.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
            || root.components().any(|c| c == Component::ParentDir)
        {
            return Err(INVALID);
        }
        // app_data_home 等现有调用还会使用原路径，不能允许原路径经链接或 junction。
        for part in root.ancestors().filter(|p| p.has_root()) {
            let meta = fs::symlink_metadata(part).map_err(|_| INVALID)?;
            if !meta.is_dir() || !ordinary(&meta) {
                return Err(INVALID);
            }
        }
        let root = fs::canonicalize(root).map_err(|_| INVALID)?;
        let daily_home = fs::canonicalize(daily_home).map_err(|_| INVALID)?;
        let daily_data = daily_home.join(".tuvis");
        let resolved_daily_data = match fs::symlink_metadata(&daily_data) {
            Ok(_) => fs::canonicalize(&daily_data).map_err(|_| INVALID)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => daily_data.clone(),
            Err(_) => return Err(INVALID),
        };
        let candidate_key = path_key(&root);
        let overlaps_data = |p: &Path| {
            let key = path_key(p);
            candidate_key.starts_with(&key) || key.starts_with(&candidate_key)
        };
        if path_key(&daily_home).starts_with(&candidate_key)
            || overlaps_data(&daily_data)
            || overlaps_data(&resolved_daily_data)
        {
            return Err(INVALID);
        }

        const MARKER: &str = "windows_uia_candidate_invalid_owner_marker";
        let marker = root.join(WINDOWS_UIA_OWNER_MARKER);
        let meta = fs::symlink_metadata(&marker).map_err(|_| MARKER)?;
        if !ordinary(&meta) || !meta.is_file() {
            return Err(MARKER);
        }
        let mut value = String::new();
        fs::File::open(marker)
            .map_err(|_| MARKER)?
            .take((WINDOWS_UIA_IDENTIFIER.len() + 3) as u64)
            .read_to_string(&mut value)
            .map_err(|_| MARKER)?;
        let value = value
            .strip_suffix("\r\n")
            .or_else(|| value.strip_suffix('\n'))
            .unwrap_or(&value);
        if value != WINDOWS_UIA_IDENTIFIER {
            return Err(MARKER);
        }
        // 数据库、SQLite sidecar、日志与配对库所在树不得指回其它实例。
        let data = root.join(".tuvis");
        match fs::symlink_metadata(&data) {
            Ok(meta) if ordinary(&meta) && meta.is_dir() => verify_data_tree(data)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err(INVALID),
        }
        Ok(root)
    }

    fn verify_data_tree(data: PathBuf) -> Result<(), &'static str> {
        const UNSAFE_DATA: &str = "windows_uia_candidate_unsafe_data_tree";
        for (name, is_dir) in [
            ("logs", true),
            ("tuvis.db", false),
            ("tuvis.db-wal", false),
            ("tuvis.db-shm", false),
            ("tuvis.db-journal", false),
            ("codex-uia-approved-device", false),
            ("logs/mam.log", false),
            ("logs/mam.log.old", false),
        ] {
            match fs::symlink_metadata(data.join(name)) {
                Ok(meta)
                    if ordinary(&meta)
                        && (if is_dir {
                            meta.is_dir()
                        } else {
                            meta.is_file()
                        }) =>
                {
                    ()
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                _ => return Err(UNSAFE_DATA),
            }
        }
        let mut dirs = vec![data];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir).map_err(|_| UNSAFE_DATA)? {
                let path = entry.map_err(|_| UNSAFE_DATA)?.path();
                let meta = fs::symlink_metadata(&path).map_err(|_| UNSAFE_DATA)?;
                if !ordinary(&meta) {
                    return Err(UNSAFE_DATA);
                }
                if meta.is_dir() {
                    dirs.push(path);
                } else if !meta.is_file() || !has_one_link(&path) {
                    return Err(UNSAFE_DATA);
                }
            }
        }
        Ok(())
    }

    /// 测试宿主（`uia_candidate_e2e`）第一次写盘前的隔离根校验/创建。
    ///
    /// 与产品候选守卫的差别（如实声明）：
    /// * 测试宿主只需要「不在日用主目录/日用 `.tuvis` 内、路径组件无联接」；
    ///   它没有候选归属标记，也不接受 `TUVIS_CODEX_UIA_THREADS` 之外的本机批准；
    /// * 不存在时按调用方显式给出的临时根创建（`-CheckOnly` 的合成宿主会建
    ///   `<temp>/tuvis-uia-e2e-*`），已存在时只校验形状，**不**接管目录内容。
    ///
    /// 返回 canonicalize 后的根；任何失败返回 `e2e_root_*` 拒绝码。
    pub(crate) fn ensure_isolated_e2e_root(
        root: &Path,
        daily_home: Option<PathBuf>,
    ) -> Result<PathBuf, &'static str> {
        ensure_isolated_e2e_root_with(root, daily_home, false)
    }

    /// 参数化版本：`reject_uia_root` 为真时额外拒绝落在 UIA 候选根形状
    /// （路径含 `win-uia-candidate` 组件、根内有 UIA 归属标记或 UIA 批准设备
    /// 文件）内的测试根。既有 UIA 测试宿主调用上面的包装（行为不变）。
    pub(super) fn ensure_isolated_e2e_root_with(
        root: &Path,
        daily_home: Option<PathBuf>,
        reject_uia_root: bool,
    ) -> Result<PathBuf, &'static str> {
        const UNSAFE: &str = "e2e_root_unsafe";
        const UIA_OVERLAP: &str = "e2e_root_overlaps_uia";
        if !root.is_absolute()
            || !matches!(root.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
            || root.components().any(|c| c == Component::ParentDir)
        {
            return Err(UNSAFE);
        }
        if reject_uia_root
            && root.components().any(|c| {
                c.as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case("win-uia-candidate")
            })
        {
            return Err(UIA_OVERLAP);
        }
        let daily_home = daily_home.ok_or(UNSAFE)?;
        let daily_home = fs::canonicalize(&daily_home).map_err(|_| UNSAFE)?;
        // 已存在的组件必须是普通目录（拒绝联接/符号链接逃逸）。
        for part in root.ancestors().filter(|p| p.has_root()) {
            match fs::symlink_metadata(part) {
                Ok(meta) if meta.is_dir() && ordinary(&meta) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                _ => return Err(UNSAFE),
            }
        }
        fs::create_dir_all(root).map_err(|_| UNSAFE)?;
        let root = fs::canonicalize(root).map_err(|_| UNSAFE)?;
        if reject_uia_root {
            if fs::symlink_metadata(root.join(WINDOWS_UIA_OWNER_MARKER)).is_ok() {
                return Err(UIA_OVERLAP);
            }
            if fs::symlink_metadata(root.join(".tuvis").join("codex-uia-approved-device")).is_ok() {
                return Err(UIA_OVERLAP);
            }
        }
        let candidate_key = path_key(&root);
        // 测试根不得等于/覆盖日用主目录，也不得与日用 .tuvis 互相包含。
        if path_key(&daily_home).starts_with(&candidate_key) {
            return Err(UNSAFE);
        }
        let daily_data = daily_home.join(".tuvis");
        let resolved_daily_data = match fs::symlink_metadata(&daily_data) {
            Ok(_) => fs::canonicalize(&daily_data).map_err(|_| UNSAFE)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => daily_data.clone(),
            Err(_) => return Err(UNSAFE),
        };
        let overlaps = |p: &Path| {
            let key = path_key(p);
            candidate_key.starts_with(&key) || key.starts_with(&candidate_key)
        };
        if overlaps(&daily_data) || overlaps(&resolved_daily_data) {
            return Err(UNSAFE);
        }
        Ok(root)
    }

    #[repr(C)]
    #[derive(Default)]
    struct FileStandardInfo {
        allocation_size: i64,
        end_of_file: i64,
        number_of_links: u32,
        delete_pending: u8,
        directory: u8,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(attrs: *const c_void, initial_owner: i32, name: *const u16) -> RawHandle;
        fn GetLastError() -> u32;
        fn GetFileInformationByHandleEx(
            handle: RawHandle,
            class: i32,
            info: *mut c_void,
            len: u32,
        ) -> i32;
    }

    pub(super) fn has_one_link(path: &Path) -> bool {
        const FILE_READ_ATTRIBUTES: u32 = 0x80;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const FILE_STANDARD_INFO_CLASS: i32 = 1;
        let Ok(file) = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
        else {
            return false;
        };
        let mut info = FileStandardInfo::default();
        // SAFETY: 句柄在调用期间有效，缓冲区大小和布局与 FILE_STANDARD_INFO 一致。
        let result = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FILE_STANDARD_INFO_CLASS,
                (&mut info as *mut FileStandardInfo).cast(),
                std::mem::size_of::<FileStandardInfo>() as u32,
            )
        };
        result != 0 && info.number_of_links == 1 && info.delete_pending == 0 && info.directory == 0
    }

    pub(super) struct WindowsUiaLease {
        _handle: OwnedHandle,
    }

    impl WindowsUiaLease {
        fn acquire(name: &str) -> Result<Self, &'static str> {
            Self::acquire_with_codes(
                name,
                "windows_uia_candidate_instance_lock_failed",
                "windows_uia_candidate_instance_already_running",
            )
        }

        /// 同一 Win32 互斥体实现，按候选模式返回各自的拒绝码（原生队列复用）。
        pub(super) fn acquire_with_codes(
            name: &str,
            lock_failed: &'static str,
            already_running: &'static str,
        ) -> Result<Self, &'static str> {
            const ALREADY_EXISTS: u32 = 183;
            let name: Vec<_> = name.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: 使用默认安全属性、以 NUL 结尾的 UTF-16 名称，不取得线程所有权。
            let (handle, error) = unsafe {
                let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
                (handle, GetLastError())
            };
            if handle.is_null() {
                return Err(lock_failed);
            }
            // SAFETY: 非空 CreateMutexW 返回独占管理权的句柄，OwnedHandle 负责关闭。
            let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
            if error == ALREADY_EXISTS {
                return Err(already_running);
            }
            Ok(Self { _handle: handle })
        }
    }

    pub(crate) struct WindowsUiaStartup {
        pub root: PathBuf,
        _lease: WindowsUiaLease,
    }

    /// 守卫阶段已绑定、尚未交给服务任务的监听句柄。
    ///
    /// 正式启动顺序（任务 5）：`verify_windows_uia_startup` 在**任何日志/建库/扫描
    /// 之前**调用，因此端口冲突在这里就失败，不会先落 DB 再发现端口被占。句柄一直
    /// 保持到 `server::start_windows_uia_candidate` 取走转成 tokio listener；重复
    /// 取得返回错误，不接管已有实例。
    static RESERVED_LISTENER: std::sync::Mutex<Option<std::net::TcpListener>> =
        std::sync::Mutex::new(None);

    fn reserve_listener(port: u16) -> Result<(), &'static str> {
        let listener =
            std::net::TcpListener::bind(std::net::SocketAddr::from(([0, 0, 0, 0], port)))
                .map_err(|_| "windows_uia_candidate_port_occupied")?;
        listener
            .set_nonblocking(true)
            .map_err(|_| "windows_uia_candidate_port_occupied")?;
        let mut slot = RESERVED_LISTENER.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return Err("windows_uia_candidate_listener_already_reserved");
        }
        *slot = Some(listener);
        Ok(())
    }

    /// 取走守卫阶段预留的监听句柄（`server` 在 serve 前调用）。
    pub(crate) fn take_reserved_listener() -> Option<std::net::TcpListener> {
        RESERVED_LISTENER
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    /// 测试/诊断用：只核对端口是否已被本进程守卫预留。
    #[cfg(test)]
    pub(crate) fn reserved_listener_present() -> bool {
        RESERVED_LISTENER
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    pub(crate) fn verify_windows_uia_startup(
        identifier: &str,
        daily_home: impl FnOnce() -> Option<PathBuf>,
        scope_preflight: impl FnOnce() -> Result<(), &'static str>,
    ) -> Result<Option<WindowsUiaStartup>, &'static str> {
        verify_windows_uia_startup_with_args(
            identifier,
            daily_home,
            scope_preflight,
            std::env::args_os().nth(1).is_some(),
        )
    }

    pub(crate) fn verify_windows_uia_startup_with_args(
        identifier: &str,
        daily_home: impl FnOnce() -> Option<PathBuf>,
        scope_preflight: impl FnOnce() -> Result<(), &'static str>,
        unexpected_args: bool,
    ) -> Result<Option<WindowsUiaStartup>, &'static str> {
        let candidate_env = candidate_requested(
            std::env::var_os(PORT_ENV).is_some(),
            std::env::var_os("TUVIS_CODEX_UIA_SEND").as_deref(),
            std::env::var_os("TUVIS_CODEX_UIA_THREADS").is_some(),
        );
        if !windows_uia_build(identifier, cfg!(debug_assertions), candidate_env)? {
            return Ok(None);
        }
        // 旧 Mac 协议会在 DB 初始化时以此变量写 ready 标记，即使它指向其它根。
        if std::env::var_os("TUVIS_CANDIDATE_ROOT").is_some() {
            return Err("windows_uia_candidate_inherited_legacy_root");
        }
        // 启动器通过环境注入，不允许混入自启、开发探针或其它命令行参数。
        if unexpected_args || std::env::var_os("TUVIS_CODEX_UIA_F0_PROBE").is_some() {
            return Err("windows_uia_candidate_unexpected_launch_parameters");
        }
        let port = windows_uia_port_from(std::env::var(PORT_ENV).ok().as_deref())?;
        let home = daily_home().ok_or("windows_uia_candidate_daily_home_unknown")?;
        let root = std::env::var_os("TUVIS_HOME").ok_or("windows_uia_candidate_missing_root")?;
        // Tauri 单实例插件晚于本应用日志/建库。先锁候选身份，不转发给先到实例。
        let lease =
            WindowsUiaLease::acquire(r"Global\com.jarvis.tuvis.windows-uia-candidate-startup")?;
        let root = verify_windows_uia_root(Path::new(&root), &home)?;
        // 监听句柄先于日志/建库/扫描副作用：端口被占即在此失败，不先落 DB。
        // 句柄保持到 server 开始 serve（同一进程、同一候选实例）。
        reserve_listener(port)?;
        // DB、扫描统计和 T1 已按进程 TUVIS_HOME 解析，日志/panic 使用同一个已校验真路径。
        // 只在 Windows 启动单线程阶段改写本进程环境，不影响父进程或日用实例。
        std::env::set_var("TUVIS_HOME", &root);
        scope_preflight().map_err(|error| {
            // 预约失败时释放句柄，避免卡死后续启动尝试。
            let _ = take_reserved_listener();
            error
        })?;
        PORT.set(port)
            .map_err(|_| "windows_uia_candidate_already_initialized")?;
        Ok(Some(WindowsUiaStartup {
            root,
            _lease: lease,
        }))
    }

    #[cfg(test)]
    mod windows_uia_tests {
        use super::super::CANDIDATE_IDENTIFIER;
        use super::*;
        use std::{fs, path::PathBuf};

        struct Fixture(PathBuf);

        impl Fixture {
            fn new() -> Self {
                static NEXT: std::sync::atomic::AtomicUsize =
                    std::sync::atomic::AtomicUsize::new(0);
                let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let base =
                    std::env::temp_dir().join(format!("tuvis-guard-{}-{seq}", std::process::id()));
                fs::create_dir(&base).unwrap();
                let f = Self(base);
                fs::create_dir_all(f.daily().join(".tuvis")).unwrap();
                fs::create_dir_all(f.root().join(".tuvis/logs")).unwrap();
                fs::write(
                    f.root().join(WINDOWS_UIA_OWNER_MARKER),
                    WINDOWS_UIA_IDENTIFIER,
                )
                .unwrap();
                f
            }

            fn daily(&self) -> PathBuf {
                self.0.join("daily")
            }

            fn root(&self) -> PathBuf {
                self.daily().join("candidate")
            }
        }

        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        #[test]
        fn windows_uia_build_identity_fails_closed_without_affecting_plain_launches() {
            let normal_id = "com.jarvis.tuvis";
            let no_candidate_env = false;
            assert_eq!(
                windows_uia_build(normal_id, true, no_candidate_env),
                Ok(false)
            );
            assert_eq!(
                windows_uia_build(CANDIDATE_IDENTIFIER, true, no_candidate_env),
                Ok(false)
            );
            assert!(windows_uia_build(normal_id, true, true).is_err());
            assert!(windows_uia_build(WINDOWS_UIA_IDENTIFIER, false, true).is_err());
            assert_eq!(
                windows_uia_build(WINDOWS_UIA_IDENTIFIER, true, true),
                Ok(true)
            );
        }

        #[test]
        fn windows_uia_send_zero_is_not_a_candidate_start_request() {
            use std::ffi::OsStr;
            assert!(!candidate_requested(false, Some(OsStr::new("0")), false));
            assert!(!candidate_requested(false, Some(OsStr::new("0")), true));
            assert!(candidate_requested(true, Some(OsStr::new("0")), false));
            assert!(candidate_requested(false, Some(OsStr::new("1")), false));
            assert!(candidate_requested(false, Some(OsStr::new("off?")), false));
        }

        #[test]
        fn windows_uia_static_preflight_accepts_an_owned_root_without_writing() {
            let f = Fixture::new();
            assert_eq!(
                verify_windows_uia_root(&f.root(), &f.daily()).unwrap(),
                fs::canonicalize(f.root()).unwrap()
            );
            assert!(!f.root().join(".tuvis/tuvis.db").exists());
            assert!(!f.root().join(".tuvis/logs/mam.log").exists());
        }

        #[test]
        fn windows_uia_rejection_precedes_day_to_day_initialization() {
            let lib = include_str!("lib.rs");
            let guard = lib
                .find("candidate_guard::verify_windows_uia_startup(")
                .unwrap();
            for anchor in [
                "env_logger::Builder::from_env",
                "database::init();",
                "monitor::hooks::register_all_hooks();",
                "tauri_plugin_single_instance::init",
                "crate::remote::restore_on_launch();",
            ] {
                assert!(guard < lib.find(anchor).unwrap(), "{anchor}");
            }
            let before_log = &lib[guard..lib.find("env_logger::Builder::from_env").unwrap()];
            assert!(before_log.contains("remote::codex_uia_scope::candidate_startup_preflight"));
            assert!(before_log
                .contains(".unwrap_or_else(|error| candidate_guard::exit_as_candidate(error));"));
            let bind = lib
                .find("crate::remote::server::bind_windows_uia_candidate_listener()")
                .unwrap();
            let database = lib.find("database::init();").unwrap();
            let scan = lib.find("crate::adapter::scan_bus::start(").unwrap();
            let serve = lib
                .find("crate::remote::server::serve_windows_uia_candidate_listener(listener)")
                .unwrap();
            let restore = lib.find("crate::remote::restore_on_launch();").unwrap();
            assert!(
                guard < bind
                    && bind < database
                    && database < scan
                    && scan < serve
                    && serve < restore
            );
            assert!(lib[bind..database].contains("candidate_guard::exit_as_candidate(&error)"));
            assert!(lib[serve..restore].contains("windows_uia_candidate_listening_port()"));
            assert!(lib[serve..restore].contains("return Ok(());"));
        }

        #[test]
        fn windows_uia_port_must_be_explicit_and_not_the_daily_default() {
            for raw in [
                None,
                Some(""),
                Some("0"),
                Some("9420"),
                Some("+9421"),
                Some(" 9421"),
                Some("65536"),
            ] {
                assert!(windows_uia_port_from(raw).is_err(), "{raw:?}");
            }
            assert_eq!(windows_uia_port_from(Some("19420")), Ok(19420));
        }

        #[test]
        fn windows_uia_root_requires_owned_distinct_directory() {
            let f = Fixture::new();
            let root = f.root();
            for path in [
                f.daily(),
                f.daily().join(".tuvis"),
                f.0.clone(),
                root.join("missing"),
                PathBuf::from("relative"),
                root.join("../candidate"),
            ] {
                assert!(
                    verify_windows_uia_root(&path, &f.daily()).is_err(),
                    "{path:?}"
                );
            }
            assert!(verify_windows_uia_root(&root, &f.daily()).is_ok());
            fs::write(root.join(WINDOWS_UIA_OWNER_MARKER), "wrong-owner").unwrap();
            assert!(verify_windows_uia_root(&root, &f.daily()).is_err());
            fs::remove_file(root.join(WINDOWS_UIA_OWNER_MARKER)).unwrap();
            assert!(verify_windows_uia_root(&root, &f.daily()).is_err());
        }

        #[test]
        fn windows_uia_root_rejects_hard_linked_database_and_log() {
            let f = Fixture::new();
            let daily_db = f.daily().join(".tuvis/tuvis.db");
            fs::write(&daily_db, "daily").unwrap();
            for path in [
                f.root().join(".tuvis/tuvis.db"),
                f.root().join(".tuvis/logs/mam.log"),
            ] {
                fs::hard_link(&daily_db, &path).unwrap();
                assert!(verify_windows_uia_root(&f.root(), &f.daily()).is_err());
                fs::remove_file(path).unwrap();
            }
            assert_eq!(fs::read_to_string(daily_db).unwrap(), "daily");
        }

        #[test]
        fn windows_uia_root_rejects_junction_to_daily_logs() {
            let f = Fixture::new();
            let daily_logs = f.daily().join(".tuvis").join("logs");
            let candidate_logs = f.root().join(".tuvis").join("logs");
            fs::create_dir(&daily_logs).unwrap();
            fs::remove_dir(&candidate_logs).unwrap();
            let result = std::process::Command::new("cmd.exe")
                .args(["/D", "/C", "mklink", "/J"])
                .args([&candidate_logs, &daily_logs])
                .output()
                .unwrap();
            assert!(result.status.success(), "{:?}", result);
            let rejected = verify_windows_uia_root(&f.root(), &f.daily());
            fs::remove_dir(candidate_logs).unwrap();
            assert!(rejected.is_err());
        }

        #[test]
        fn windows_uia_root_rejects_wrong_database_and_log_object_types() {
            let f = Fixture::new();
            let db = f.root().join(".tuvis/tuvis.db");
            fs::create_dir(&db).unwrap();
            assert!(verify_windows_uia_root(&f.root(), &f.daily()).is_err());
            fs::remove_dir(db).unwrap();
            let logs = f.root().join(".tuvis/logs");
            fs::remove_dir(&logs).unwrap();
            fs::write(&logs, "not a directory").unwrap();
            assert!(verify_windows_uia_root(&f.root(), &f.daily()).is_err());
        }

        #[test]
        fn windows_uia_instance_refuses_a_duplicate_and_releases_its_lease() {
            let name = format!("tuvis-windows-uia-guard-test-{}", std::process::id());
            let guard = WindowsUiaLease::acquire(&name).unwrap();
            assert!(WindowsUiaLease::acquire(&name).is_err());
            drop(guard);
            assert!(WindowsUiaLease::acquire(&name).is_ok());
        }

        #[test]
        fn windows_uia_reserved_listener_refuses_an_occupied_port() {
            // 守卫预留绑定的是 0.0.0.0；本机实测「先占 127.0.0.1:port」不会阻止
            // 通配绑定（specific 与 wildcard 可共存），所以占用句柄也必须绑
            // 通配地址，才是「端口已被占」的真实前置条件。
            let occupied =
                std::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, 0)).unwrap();
            let port = occupied.local_addr().unwrap().port();
            let result = reserve_listener(port);
            if result.is_ok() {
                // 防御：万一平台允许重复绑定，先释放全局槽，不污染其它测试。
                let _ = take_reserved_listener();
            }
            assert_eq!(result, Err("windows_uia_candidate_port_occupied"));
            assert!(!reserved_listener_present());
        }

        #[test]
        fn windows_uia_e2e_root_requires_isolated_plain_directory() {
            let f = Fixture::new();
            let temp_base = f.0.join("e2e");
            std::fs::create_dir_all(&temp_base).unwrap();
            // 普通临时根：接受并创建。
            let accepted = temp_base.join("host-a");
            assert_eq!(
                ensure_isolated_e2e_root(&accepted, Some(f.daily())).unwrap(),
                fs::canonicalize(&accepted).unwrap()
            );
            assert!(accepted.is_dir());
            // 日用主目录与日用 .tuvis 都拒绝。
            assert!(ensure_isolated_e2e_root(&f.daily(), Some(f.daily())).is_err());
            assert!(ensure_isolated_e2e_root(&f.daily().join(".tuvis"), Some(f.daily())).is_err());
            // 相对路径拒绝。
            assert!(
                ensure_isolated_e2e_root(std::path::Path::new("relative"), Some(f.daily()))
                    .is_err()
            );
        }
    }
}

/// Windows 官方 Codex App 原生队列第一阶段候选的隔离启动守卫。
///
/// 与 UIA 候选完全独立（契约 §7）：identifier、数据根、归属标记、本机批准设备
/// 文件、固定端口、单实例互斥体、环境变量白名单、Cargo feature 与回环自检
/// 各自成一套；本模块只做启动前隔离检查，不替代服务端鉴权、监听 bind、启动器
/// 成品指纹检查或 T6W1/UIA 报告判定。
///
/// 调用点由 T4 GREEN 补到 `lib.rs` 的监听前（同一位置先于日志/建库/扫描）；
/// 本脚手架只提供可单测的纯函数与守卫入口，不改变现有 UIA 行为。
#[cfg(windows)]
mod windows_native_queue {
    use std::fs;
    use std::io::Read;
    use std::path::{Component, Path, PathBuf, Prefix};
    use std::sync::OnceLock;

    use super::windows_uia::{has_one_link, ordinary, path_key, WindowsUiaLease};
    use super::WINDOWS_NATIVE_QUEUE_IDENTIFIER;

    pub(super) const OWNER_MARKER: &str = ".tuvis-windows-native-queue-candidate-owner";
    const UIA_OWNER_MARKER: &str = ".tuvis-windows-uia-candidate-owner";
    const APPROVED_DEVICE_FILE: &str = "codex-native-queue-approved-device";
    const UIA_APPROVED_DEVICE_FILE: &str = "codex-uia-approved-device";
    const PORT_ENV: &str = "TUVIS_WINDOWS_NATIVE_QUEUE_CANDIDATE_PORT";
    const SEND_ENV: &str = "TUVIS_CODEX_NATIVE_QUEUE_SEND";
    const THREAD_ENV: &str = "TUVIS_CODEX_NATIVE_QUEUE_THREAD";
    const INSTANCE_MUTEX: &str = r"Global\com.jarvis.tuvis.windows-native-queue-candidate-startup";
    /// 允许出现在候选进程环境里的变量白名单（契约 §7.1）。
    const ENV_WHITELIST: [&str; 4] = ["TUVIS_HOME", PORT_ENV, SEND_ENV, THREAD_ENV];
    pub(super) static PORT: OnceLock<u16> = OnceLock::new();

    fn candidate_requested(entries: &[(String, String)]) -> bool {
        entries.iter().any(|(name, value)| {
            name == PORT_ENV || (name == SEND_ENV && value != "0") || name == THREAD_ENV
        })
    }

    fn build_identity(id: &str, debug: bool, candidate_env: bool) -> Result<bool, &'static str> {
        match (id == WINDOWS_NATIVE_QUEUE_IDENTIFIER, debug, candidate_env) {
            (true, true, _) => Ok(true),
            (true, false, _) => Err("windows_native_queue_candidate_requires_debug"),
            (false, _, true) => Err("windows_native_queue_candidate_wrong_identifier"),
            (false, _, false) => Ok(false),
        }
    }

    fn port_from(raw: Option<&str>) -> Result<u16, &'static str> {
        raw.filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse::<u16>().ok())
            // 0 = 随机端口；9420 = 日用默认；19420 = UIA 候选端口。
            .filter(|&n| n != 0 && n != 9420 && n != 19420)
            .ok_or("windows_native_queue_candidate_invalid_port")
    }

    /// 单条小写 UUID（36 位十六进制/连字符，版本位不做额外约束）。
    fn thread_value(value: &str) -> Result<(), &'static str> {
        const INVALID: &str = "windows_native_queue_candidate_thread_invalid";
        let bytes = value.as_bytes();
        if bytes.len() != 36 {
            return Err(INVALID);
        }
        for (index, byte) in bytes.iter().enumerate() {
            if matches!(index, 8 | 13 | 18 | 23) {
                if *byte != b'-' {
                    return Err(INVALID);
                }
            } else if !byte.is_ascii_digit() && !(b'a'..=b'f').contains(byte) {
                return Err(INVALID);
            }
        }
        Ok(())
    }

    /// 环境变量白名单与双候选互斥（纯函数，便于用值表单测）。
    ///
    /// `require_candidate` 为真时（identifier 已是本候选且为 debug）还必须满足
    /// `TUVIS_CODEX_NATIVE_QUEUE_SEND=1` 且线程为单条小写 UUID。
    fn env_verdict(
        entries: &[(String, String)],
        require_candidate: bool,
    ) -> Result<(), &'static str> {
        for (name, _) in entries {
            // 任何 UIA 候选开关/作用域变量在场都视为双候选冲突，整库零写零 CLI。
            if name.starts_with("TUVIS_CODEX_UIA_") || name == "TUVIS_WINDOWS_UIA_CANDIDATE_PORT" {
                return Err("windows_native_queue_candidate_conflict");
            }
            if matches!(
                name.as_str(),
                "TUVIS_CANDIDATE_ROOT" | "TUVIS_CANDIDATE_RUN_ID" | "TUVIS_CANDIDATE_APP"
            ) {
                return Err("windows_native_queue_candidate_inherited_legacy_root");
            }
            if !ENV_WHITELIST.contains(&name.as_str()) {
                return Err("windows_native_queue_candidate_env_not_isolated");
            }
        }
        if !require_candidate {
            return Ok(());
        }
        let send = entries
            .iter()
            .find(|(name, _)| name == SEND_ENV)
            .map(|(_, value)| value.as_str());
        if send != Some("1") {
            return Err("windows_native_queue_candidate_send_not_enabled");
        }
        let thread = entries
            .iter()
            .find(|(name, _)| name == THREAD_ENV)
            .map(|(_, value)| value.as_str())
            .ok_or("windows_native_queue_candidate_thread_missing")?;
        thread_value(thread)
    }

    fn env_entries() -> Vec<(String, String)> {
        std::env::vars_os()
            .filter_map(|(name, value)| {
                let name = name.into_string().ok()?;
                if !name.starts_with("TUVIS_") {
                    return None;
                }
                Some((name, value.to_string_lossy().into_owned()))
            })
            .collect()
    }

    fn verify_native_queue_root(root: &Path, daily_home: &Path) -> Result<PathBuf, &'static str> {
        const INVALID: &str = "windows_native_queue_candidate_unsafe_root";
        const UIA_OVERLAP: &str = "windows_native_queue_candidate_uia_root_overlap";
        if !root.is_absolute()
            || !matches!(root.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
            || root.components().any(|c| c == Component::ParentDir)
        {
            return Err(INVALID);
        }
        // app_data_home 等现有调用还会使用原路径，不能允许原路径经链接或 junction。
        for part in root.ancestors().filter(|p| p.has_root()) {
            let meta = fs::symlink_metadata(part).map_err(|_| INVALID)?;
            if !meta.is_dir() || !ordinary(&meta) {
                return Err(INVALID);
            }
        }
        let root = fs::canonicalize(root).map_err(|_| INVALID)?;
        // UIA 候选根形状（`.../target/win-uia-candidate/...`）或根内 UIA 归属
        // 标记一律拒绝：两个候选不得共用数据根。
        if root.components().any(|c| {
            c.as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case("win-uia-candidate")
        }) {
            return Err(UIA_OVERLAP);
        }
        if fs::symlink_metadata(root.join(UIA_OWNER_MARKER)).is_ok() {
            return Err(UIA_OVERLAP);
        }
        let daily_home = fs::canonicalize(daily_home).map_err(|_| INVALID)?;
        let daily_data = daily_home.join(".tuvis");
        let resolved_daily_data = match fs::symlink_metadata(&daily_data) {
            Ok(_) => fs::canonicalize(&daily_data).map_err(|_| INVALID)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => daily_data.clone(),
            Err(_) => return Err(INVALID),
        };
        let candidate_key = path_key(&root);
        let overlaps_data = |p: &Path| {
            let key = path_key(p);
            candidate_key.starts_with(&key) || key.starts_with(&candidate_key)
        };
        if path_key(&daily_home).starts_with(&candidate_key)
            || overlaps_data(&daily_data)
            || overlaps_data(&resolved_daily_data)
        {
            return Err(INVALID);
        }

        const MARKER: &str = "windows_native_queue_candidate_invalid_owner_marker";
        let marker = root.join(OWNER_MARKER);
        let meta = fs::symlink_metadata(&marker).map_err(|_| MARKER)?;
        if !ordinary(&meta) || !meta.is_file() {
            return Err(MARKER);
        }
        let mut value = String::new();
        fs::File::open(marker)
            .map_err(|_| MARKER)?
            .take((WINDOWS_NATIVE_QUEUE_IDENTIFIER.len() + 3) as u64)
            .read_to_string(&mut value)
            .map_err(|_| MARKER)?;
        let value = value
            .strip_suffix("\r\n")
            .or_else(|| value.strip_suffix('\n'))
            .unwrap_or(&value);
        if value != WINDOWS_NATIVE_QUEUE_IDENTIFIER {
            return Err(MARKER);
        }
        // 数据库、SQLite sidecar、日志与配对库所在树不得指回其它实例。
        let data = root.join(".tuvis");
        match fs::symlink_metadata(&data) {
            Ok(meta) if ordinary(&meta) && meta.is_dir() => verify_native_queue_data_tree(data)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err(INVALID),
        }
        Ok(root)
    }

    fn verify_native_queue_data_tree(data: PathBuf) -> Result<(), &'static str> {
        const UNSAFE_DATA: &str = "windows_native_queue_candidate_unsafe_data_tree";
        const UIA_OVERLAP: &str = "windows_native_queue_candidate_uia_root_overlap";
        // UIA 候选的批准设备文件出现在本候选数据树里 = 同一根被两套候选共用。
        if fs::symlink_metadata(data.join(UIA_APPROVED_DEVICE_FILE)).is_ok() {
            return Err(UIA_OVERLAP);
        }
        for (name, is_dir) in [
            ("logs", true),
            ("tuvis.db", false),
            ("tuvis.db-wal", false),
            ("tuvis.db-shm", false),
            ("tuvis.db-journal", false),
            (APPROVED_DEVICE_FILE, false),
            ("logs/mam.log", false),
            ("logs/mam.log.old", false),
        ] {
            match fs::symlink_metadata(data.join(name)) {
                Ok(meta)
                    if ordinary(&meta)
                        && (if is_dir {
                            meta.is_dir()
                        } else {
                            meta.is_file()
                        }) =>
                {
                    ()
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                _ => return Err(UNSAFE_DATA),
            }
        }
        let mut dirs = vec![data];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir).map_err(|_| UNSAFE_DATA)? {
                let path = entry.map_err(|_| UNSAFE_DATA)?.path();
                let meta = fs::symlink_metadata(&path).map_err(|_| UNSAFE_DATA)?;
                if !ordinary(&meta) {
                    return Err(UNSAFE_DATA);
                }
                if meta.is_dir() {
                    dirs.push(path);
                } else if !meta.is_file() || !has_one_link(&path) {
                    return Err(UNSAFE_DATA);
                }
            }
        }
        Ok(())
    }

    static RESERVED_LISTENER: std::sync::Mutex<Option<std::net::TcpListener>> =
        std::sync::Mutex::new(None);

    fn reserve_listener(port: u16) -> Result<(), &'static str> {
        let listener =
            std::net::TcpListener::bind(std::net::SocketAddr::from(([0, 0, 0, 0], port)))
                .map_err(|_| "windows_native_queue_candidate_port_occupied")?;
        listener
            .set_nonblocking(true)
            .map_err(|_| "windows_native_queue_candidate_port_occupied")?;
        let mut slot = RESERVED_LISTENER.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return Err("windows_native_queue_candidate_listener_already_reserved");
        }
        *slot = Some(listener);
        Ok(())
    }

    pub(crate) fn take_reserved_listener() -> Option<std::net::TcpListener> {
        RESERVED_LISTENER
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    #[cfg(test)]
    fn reserved_listener_present() -> bool {
        RESERVED_LISTENER
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    pub(crate) struct WindowsNativeQueueStartup {
        pub root: PathBuf,
        _lease: WindowsUiaLease,
    }

    pub(crate) fn verify_windows_native_queue_startup(
        identifier: &str,
        daily_home: impl FnOnce() -> Option<PathBuf>,
        scope_preflight: impl FnOnce() -> Result<(), &'static str>,
    ) -> Result<Option<WindowsNativeQueueStartup>, &'static str> {
        verify_windows_native_queue_startup_with_args(
            identifier,
            daily_home,
            scope_preflight,
            std::env::args_os().nth(1).is_some(),
        )
    }

    pub(crate) fn verify_windows_native_queue_startup_with_args(
        identifier: &str,
        daily_home: impl FnOnce() -> Option<PathBuf>,
        scope_preflight: impl FnOnce() -> Result<(), &'static str>,
        unexpected_args: bool,
    ) -> Result<Option<WindowsNativeQueueStartup>, &'static str> {
        let entries = env_entries();
        if !build_identity(
            identifier,
            cfg!(debug_assertions),
            candidate_requested(&entries),
        )? {
            return Ok(None);
        }
        // 启动器通过环境注入，不允许混入自启、开发探针或其它命令行参数。
        if unexpected_args {
            return Err("windows_native_queue_candidate_unexpected_launch_parameters");
        }
        // identifier 已是本候选：必须同时满足白名单、SEND=1 与单条小写 UUID。
        env_verdict(&entries, true)?;
        let port = port_from(std::env::var(PORT_ENV).ok().as_deref())?;
        let home = daily_home().ok_or("windows_native_queue_candidate_daily_home_unknown")?;
        let root =
            std::env::var_os("TUVIS_HOME").ok_or("windows_native_queue_candidate_missing_root")?;
        // Tauri 单实例插件晚于本应用日志/建库。先锁候选身份，不转发给先到实例。
        let lease = WindowsUiaLease::acquire_with_codes(
            INSTANCE_MUTEX,
            "windows_native_queue_candidate_instance_lock_failed",
            "windows_native_queue_candidate_instance_already_running",
        )?;
        let root = verify_native_queue_root(Path::new(&root), &home)?;
        // 监听句柄先于日志/建库/扫描副作用：端口被占即在此失败，不先落 DB。
        reserve_listener(port)?;
        std::env::set_var("TUVIS_HOME", &root);
        scope_preflight().map_err(|error| {
            // 预约失败时释放句柄，避免卡死后续启动尝试。
            let _ = take_reserved_listener();
            error
        })?;
        PORT.set(port)
            .map_err(|_| "windows_native_queue_candidate_already_initialized")?;
        Ok(Some(WindowsNativeQueueStartup {
            root,
            _lease: lease,
        }))
    }

    /// 测试宿主（`native_queue_candidate_e2e`）第一次写盘前的隔离根校验/创建。
    ///
    /// 与 UIA E2E 根规则相同，另拒绝落在 UIA 候选根形状内的路径；不要求候选
    /// 归属标记（测试宿主不接管产品候选数据根）。
    pub fn ensure_isolated_native_queue_e2e_root(        root: &Path,
        daily_home: Option<PathBuf>,
    ) -> Result<PathBuf, &'static str> {
        let root = super::windows_uia::ensure_isolated_e2e_root_with(root, daily_home, true)?;
        if root
            .components()
            .any(|c| c.as_os_str() == "win-native-queue-artifacts")
            || [
                OWNER_MARKER,
                ".tuvis/tuvis.db",
                ".tuvis/codex-native-queue-approved-device",
            ]
            .iter()
            .any(|name| fs::symlink_metadata(root.join(name)).is_ok())
        {
            return Err("e2e_root_overlaps_native_queue");
        }
        Ok(root)
    }

    /// 在已校验的父目录中独占创建本次回环运行的空目录。
    pub fn create_isolated_native_queue_e2e_run_root(
        parent: &Path,
    ) -> Result<PathBuf, &'static str> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        const FAILED: &str = "e2e_run_root_create_failed";
        for _ in 0..16 {
            let seq = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!("run-{}-{seq}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return fs::canonicalize(path).map_err(|_| FAILED),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => return Err(FAILED),
            }
        }
        Err(FAILED)
    }

    /// 已通过启动守卫的固定端口，仅表示配置已验证，不表示监听存活。
    pub(super) fn port() -> Option<u16> {
        PORT.get().copied()
    }

    #[cfg(test)]
    mod windows_native_queue_tests {
        use super::*;
        use std::fs;
        use std::path::PathBuf;

        struct Fixture(PathBuf);

        impl Fixture {
            fn new() -> Self {
                static NEXT: std::sync::atomic::AtomicUsize =
                    std::sync::atomic::AtomicUsize::new(0);
                let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let base = std::env::temp_dir()
                    .join(format!("tuvis-nq-guard-{}-{seq}", std::process::id()));
                let f = Self(base);
                fs::create_dir_all(f.daily().join(".tuvis")).unwrap();
                fs::create_dir_all(f.root().join(".tuvis/logs")).unwrap();
                fs::write(f.root().join(OWNER_MARKER), WINDOWS_NATIVE_QUEUE_IDENTIFIER).unwrap();
                f
            }

            fn daily(&self) -> PathBuf {
                self.0.join("daily")
            }

            fn root(&self) -> PathBuf {
                self.daily().join("candidate")
            }
        }

        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        fn entries(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect()
        }

        const THREAD: &str = "0196a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";

        #[test]
        fn native_queue_candidate_wiring_is_isolated_and_served_before_restore() {
            let source = include_str!("lib.rs");
            let position = |needle: &str| {
                source
                    .find(needle)
                    .unwrap_or_else(|| panic!("missing: {needle}"))
            };
            assert!(
                position("verify_windows_native_queue_startup(")
                    < position("env_logger::Builder::from_env")
            );
            assert!(
                position("bind_windows_native_queue_candidate_listener()")
                    < position("database::init();")
            );
            let serve = position("serve_windows_native_queue_candidate_listener(listener)");
            let restore = position("crate::remote::restore_on_launch();");
            assert!(position("scan_bus::start(") < serve && serve < restore);
            let branch = &source[serve..restore];
            assert!(branch.contains("windows_native_queue_candidate_listening_port()"));
            assert!(branch.contains("return Ok(());"));
            assert!(source.contains("candidate_isolated_root"));
            assert!(source.contains("if !isolated_candidate"));
        }

        #[test]
        fn native_queue_identity_is_independent_from_uia() {
            assert_eq!(
                WINDOWS_NATIVE_QUEUE_IDENTIFIER,
                "com.jarvis.tuvis.windows-native-queue-candidate"
            );
            assert!(!super::super::WINDOWS_UIA_IDENTIFIER.is_empty());
            assert_ne!(
                WINDOWS_NATIVE_QUEUE_IDENTIFIER,
                super::super::WINDOWS_UIA_IDENTIFIER
            );
            assert!(!WINDOWS_NATIVE_QUEUE_IDENTIFIER.contains("windows-uia-candidate"));
        }

        #[test]
        fn native_queue_build_identity_fails_closed_without_affecting_plain_launches() {
            let normal_id = "com.jarvis.tuvis";
            assert_eq!(build_identity(normal_id, true, false), Ok(false));
            assert_eq!(
                build_identity(super::super::CANDIDATE_IDENTIFIER, true, false),
                Ok(false)
            );
            assert!(build_identity(normal_id, true, true).is_err());
            assert!(build_identity(WINDOWS_NATIVE_QUEUE_IDENTIFIER, false, true).is_err());
            assert!(build_identity(WINDOWS_NATIVE_QUEUE_IDENTIFIER, false, false).is_err());
            assert_eq!(
                build_identity(WINDOWS_NATIVE_QUEUE_IDENTIFIER, true, true),
                Ok(true)
            );
        }

        #[test]
        fn native_queue_port_rejects_daily_random_and_uia_ports() {
            for raw in [
                None,
                Some(""),
                Some("0"),
                Some("9420"),
                Some("19420"),
                Some("+19430"),
                Some(" 19430"),
                Some("65536"),
            ] {
                assert!(port_from(raw).is_err(), "{raw:?}");
            }
            assert_eq!(port_from(Some("19430")), Ok(19430));
        }

        #[test]
        fn native_queue_thread_requires_one_lowercase_uuid() {
            assert_eq!(thread_value(THREAD), Ok(()));
            for raw in [
                "",
                "0196A1B2-C3D4-7E5F-8A9B-0C1D2E3F4A5B",
                "0196a1b2c3d47e5f8a9b0c1d2e3f4a5b",
                "0196a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b,0196a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5c",
                "0196a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5",
                " 0196a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b",
            ] {
                assert!(thread_value(raw).is_err(), "{raw:?}");
            }
        }

        #[test]
        fn native_queue_env_whitelist_and_dual_candidate_conflict() {
            let ok = entries(&[
                ("TUVIS_HOME", r"C:\nq\runtime"),
                (PORT_ENV, "19430"),
                (SEND_ENV, "1"),
                (THREAD_ENV, THREAD),
            ]);
            assert_eq!(env_verdict(&ok, true), Ok(()));
            assert_eq!(env_verdict(&ok[..2], false), Ok(()));

            // UIA 任一开关在场 = 双候选冲突（含 A-only 探针与 UIA 端口）。
            for name in [
                "TUVIS_CODEX_UIA_SEND",
                "TUVIS_CODEX_UIA_THREADS",
                "TUVIS_CODEX_UIA_A_ONLY",
                "TUVIS_CODEX_UIA_F0_PROBE",
                "TUVIS_WINDOWS_UIA_CANDIDATE_PORT",
            ] {
                let mut mixed = ok.clone();
                mixed.push((name.to_owned(), "1".to_owned()));
                assert_eq!(
                    env_verdict(&mixed, true),
                    Err("windows_native_queue_candidate_conflict"),
                    "{name}"
                );
            }
            // 其它 TUVIS_* 不在白名单。
            let mut extra = ok.clone();
            extra.push(("TUVIS_DEBUG_PROBE".to_owned(), "1".to_owned()));
            assert_eq!(
                env_verdict(&extra, true),
                Err("windows_native_queue_candidate_env_not_isolated")
            );
            // 旧 Mac 协议变量。
            let legacy = entries(&[("TUVIS_CANDIDATE_ROOT", r"C:\x")]);
            assert_eq!(
                env_verdict(&legacy, true),
                Err("windows_native_queue_candidate_inherited_legacy_root")
            );
            // SEND 必须为精确 "1"；线程必须存在且为单条小写 UUID。
            let send_zero = entries(&[(SEND_ENV, "0"), (THREAD_ENV, THREAD)]);
            assert_eq!(
                env_verdict(&send_zero, true),
                Err("windows_native_queue_candidate_send_not_enabled")
            );
            let no_thread = entries(&[(SEND_ENV, "1")]);
            assert_eq!(
                env_verdict(&no_thread, true),
                Err("windows_native_queue_candidate_thread_missing")
            );
            let bad_thread = entries(&[(SEND_ENV, "1"), (THREAD_ENV, "not-a-uuid")]);
            assert_eq!(
                env_verdict(&bad_thread, true),
                Err("windows_native_queue_candidate_thread_invalid")
            );
        }

        #[test]
        fn native_queue_root_accepts_only_owned_plain_root() {
            let f = Fixture::new();
            assert_eq!(
                verify_native_queue_root(&f.root(), &f.daily()).unwrap(),
                fs::canonicalize(f.root()).unwrap()
            );
            for path in [
                f.daily(),
                f.daily().join(".tuvis"),
                f.0.clone(),
                f.root().join("missing"),
                PathBuf::from("relative"),
                f.root().join("../candidate"),
            ] {
                assert!(
                    verify_native_queue_root(&path, &f.daily()).is_err(),
                    "{path:?}"
                );
            }
            fs::write(f.root().join(OWNER_MARKER), "wrong-owner").unwrap();
            assert!(verify_native_queue_root(&f.root(), &f.daily()).is_err());
            fs::write(f.root().join(OWNER_MARKER), WINDOWS_NATIVE_QUEUE_IDENTIFIER).unwrap();
            assert!(verify_native_queue_root(&f.root(), &f.daily()).is_ok());
        }

        #[test]
        fn native_queue_root_rejects_uia_root_shape_and_markers() {
            let f = Fixture::new();
            // 根内出现 UIA 归属标记。
            let uia_marker = f.root().join(UIA_OWNER_MARKER);
            fs::write(&uia_marker, super::super::WINDOWS_UIA_IDENTIFIER).unwrap();
            assert_eq!(
                verify_native_queue_root(&f.root(), &f.daily()),
                Err("windows_native_queue_candidate_uia_root_overlap")
            );
            fs::remove_file(uia_marker).unwrap();
            // 数据树里出现 UIA 批准设备文件。
            let uia_device = f.root().join(".tuvis").join(UIA_APPROVED_DEVICE_FILE);
            fs::write(&uia_device, "device").unwrap();
            assert_eq!(
                verify_native_queue_root(&f.root(), &f.daily()),
                Err("windows_native_queue_candidate_uia_root_overlap")
            );
            fs::remove_file(uia_device).unwrap();
            // 路径含 win-uia-candidate 组件。
            let uia_root = f.daily().join("win-uia-candidate").join("runtime");
            fs::create_dir_all(uia_root.join(".tuvis/logs")).unwrap();
            fs::write(uia_root.join(OWNER_MARKER), WINDOWS_NATIVE_QUEUE_IDENTIFIER).unwrap();
            assert_eq!(
                verify_native_queue_root(&uia_root, &f.daily()),
                Err("windows_native_queue_candidate_uia_root_overlap")
            );
        }

        #[test]
        fn native_queue_root_rejects_hard_linked_or_swapped_data_objects() {
            let f = Fixture::new();
            let daily_db = f.daily().join(".tuvis/tuvis.db");
            fs::write(&daily_db, "daily").unwrap();
            let candidate_db = f.root().join(".tuvis/tuvis.db");
            fs::hard_link(&daily_db, &candidate_db).unwrap();
            assert_eq!(
                verify_native_queue_root(&f.root(), &f.daily()),
                Err("windows_native_queue_candidate_unsafe_data_tree")
            );
            fs::remove_file(&candidate_db).unwrap();
            // 目录/文件身份交换（tuvis.db 变成目录）同样拒绝。
            fs::create_dir(&candidate_db).unwrap();
            assert_eq!(
                verify_native_queue_root(&f.root(), &f.daily()),
                Err("windows_native_queue_candidate_unsafe_data_tree")
            );
        }

        #[test]
        fn native_queue_instance_refuses_duplicate_and_releases_lease() {
            let name = format!("tuvis-native-queue-guard-test-{}", std::process::id());
            let guard = WindowsUiaLease::acquire_with_codes(
                &name,
                "windows_native_queue_candidate_instance_lock_failed",
                "windows_native_queue_candidate_instance_already_running",
            )
            .unwrap();
            assert_eq!(
                WindowsUiaLease::acquire_with_codes(
                    &name,
                    "windows_native_queue_candidate_instance_lock_failed",
                    "windows_native_queue_candidate_instance_already_running",
                )
                .err(),
                Some("windows_native_queue_candidate_instance_already_running")
            );
            drop(guard);
            assert!(WindowsUiaLease::acquire_with_codes(
                &name,
                "windows_native_queue_candidate_instance_lock_failed",
                "windows_native_queue_candidate_instance_already_running",
            )
            .is_ok());
        }

        #[test]
        fn native_queue_reserved_listener_refuses_an_occupied_port() {
            // 与 UIA 同一条本机语义：占用句柄必须绑通配地址，才能阻止守卫的
            // 0.0.0.0 预留；仅占 127.0.0.1 在较新 Windows 上不构成冲突。
            let occupied =
                std::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, 0)).unwrap();
            let port = occupied.local_addr().unwrap().port();
            let result = reserve_listener(port);
            if result.is_ok() {
                let _ = take_reserved_listener();
            }
            assert_eq!(result, Err("windows_native_queue_candidate_port_occupied"));
            assert!(!reserved_listener_present());
        }

        #[test]
        fn native_queue_e2e_root_rejects_uia_shapes_and_daily_home() {
            let f = Fixture::new();
            let temp_base = f.0.join("e2e");
            std::fs::create_dir_all(&temp_base).unwrap();
            let accepted = temp_base.join("host-a");
            assert_eq!(
                ensure_isolated_native_queue_e2e_root(&accepted, Some(f.daily())).unwrap(),
                fs::canonicalize(&accepted).unwrap()
            );
            assert!(accepted.is_dir());
            // 日用主目录、日用 .tuvis 与 UIA 候选根形状全部拒绝。
            assert!(ensure_isolated_native_queue_e2e_root(&f.daily(), Some(f.daily())).is_err());
            assert!(ensure_isolated_native_queue_e2e_root(
                &f.daily().join(".tuvis"),
                Some(f.daily())
            )
            .is_err());
            let uia_like = temp_base.join("win-uia-candidate").join("host");
            assert_eq!(
                ensure_isolated_native_queue_e2e_root(&uia_like, Some(f.daily())),
                Err("e2e_root_overlaps_uia")
            );
        }

        #[test]
        fn native_queue_e2e_root_rejects_production_candidate_shapes() {
            let f = Fixture::new();
            let base = f.0.join("e2e-production-shapes");
            fs::create_dir_all(&base).unwrap();
            let path_shape = base.join("win-native-queue-artifacts/runtime");
            assert_eq!(
                ensure_isolated_native_queue_e2e_root(&path_shape, Some(f.daily())),
                Err("e2e_root_overlaps_native_queue")
            );
            for (index, marker) in [
                OWNER_MARKER,
                ".tuvis/tuvis.db",
                ".tuvis/codex-native-queue-approved-device",
            ]
            .iter()
            .enumerate()
            {
                let root = base.join(format!("shape-{index}"));
                let file = root.join(marker);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, "fixture").unwrap();
                assert_eq!(
                    ensure_isolated_native_queue_e2e_root(&root, Some(f.daily())),
                    Err("e2e_root_overlaps_native_queue"),
                    "{marker}"
                );
            }
        }

        #[test]
        fn native_queue_e2e_run_root_is_fresh_and_empty() {
            let f = Fixture::new();
            let parent =
                ensure_isolated_native_queue_e2e_root(&f.0.join("e2e-runs"), Some(f.daily()))
                    .unwrap();
            let first = create_isolated_native_queue_e2e_run_root(&parent).unwrap();
            let second = create_isolated_native_queue_e2e_run_root(&parent).unwrap();
            assert_ne!(first, second);
            for root in [first, second] {
                assert!(root.is_absolute() && root.is_dir());
                assert_eq!(fs::read_dir(root).unwrap().count(), 0);
            }
        }

        #[test]
        fn native_queue_candidate_feature_bin_and_guard_are_declared() {
            // 冻结夹具静态回归：feature/bins/守卫入口被删或改名时这里先失败，
            // 不依赖启动器或人工检查。
            let cargo = include_str!("../Cargo.toml");
            assert!(cargo.contains("native-queue-phase1-candidate"));
            assert!(cargo.contains("native-queue-e2e"));
            assert!(cargo.contains("native_queue_candidate_e2e"));
            let guard = include_str!("candidate_guard.rs");
            assert!(guard.contains("verify_windows_native_queue_startup"));
            assert!(guard.contains("WINDOWS_NATIVE_QUEUE_IDENTIFIER"));
            // release 编译期拒绝必须仍在。
            assert!(guard.contains("native-queue-phase1-candidate 仅允许 debug"));
        }
    }
}

// =============================================================================
// Windows Codex Native Dev 专用形态（M2 Task 5 · 设计 §5「运行态与恢复」）
// =============================================================================
//
// **与 M1 原生队列候选完全隔离**：不同 identifier、不同数据根、不同端口、
// 不同 Cookie、不同批准文件、不同 feature。M1 的 `verify_windows_native_queue_startup`
// **包装行为逐字保留**；本模块只**复用参数化后的低层校验内核**。
//
// 低层内核参数化（不同 identifier / 根标记 / 互斥 / 端口预约 / 环境类型）后，
// 两套候选共用同一套「拒绝纪律」：环境白名单 → 意外参数 → 独占 lease → 隔离根 →
// 端口预约 → 范围内前置检查。**参数不同，结论不同**——绝不互相代签。
//
// 本模块**不写** M1 的全局 port/locator（`PORT` OnceLock 与
// `codex_native_queue_identity::establish` 全局单例都不碰）。

#[cfg(all(windows, debug_assertions))]
mod windows_codex_native_dev {
    use std::fs;
    use std::path::{Component, Path, PathBuf, Prefix};
    use std::sync::Mutex;

    use super::windows_uia::{ordinary, path_key, WindowsUiaLease};
    use super::{ScopedDevStartupPermit, WINDOWS_CODEX_NATIVE_DEV_IDENTIFIER};
    use crate::remote::windows_codex_dev_runtime::BuildAssembly;

    /// 专用形态的归属标记（放在**运行根**内，内容 = 专用 identifier）。
    pub(super) const OWNER_MARKER: &str = ".tuvis-windows-codex-native-dev-owner";
    /// 专用形态的固定端口（与 `windows_codex_dev_runtime::FIXED_LISTEN_PORT` 同值；
    /// 守卫侧另有一份常量是**有意的**：守卫不依赖策略模块，避免循环依赖）。
    pub(super) const FIXED_PORT: u16 = 19431;
    /// 专用形态的环境变量白名单：只允许专用根。
    const ENV_WHITELIST: [&str; 1] = ["TUVIS_HOME"];
    /// 专用形态的实例互斥体名（与 M1/UIA 都不同）。
    const INSTANCE_MUTEX: &str = r"Global\com.jarvis.tuvis.windows-codex-native-dev-startup";
    /// 专用形态的**运行时根标记目录名**（`%LOCALAPPDATA%\Tuvis\CodexNativeDev\runtime`）。
    pub(super) const RUNTIME_DIR_NAME: &str = "runtime";
    /// 专用形态的专用目录名（`%LOCALAPPDATA%\Tuvis\CodexNativeDev`）。
    pub(super) const DEV_DIR_NAME: &str = "CodexNativeDev";
    /// `%LOCALAPPDATA%` 下的父目录名。
    const DEV_PARENT_NAME: &str = "Tuvis";

    /// 专用形态启动守卫的产物：持有**独占 lease** 与**预留 listener**。
    ///
    /// **不写 M1 的全局 port/locator**：M1 的 `PORT` OnceLock 与
    /// `codex_native_queue_identity::establish` 全局单例都不碰——专用形态的
    /// 监听句柄只经本类型传到专用 listener。
    pub(crate) struct WindowsCodexNativeDevStartup {
        /// 专用运行根（canonical 化后）。
        pub root: PathBuf,
        /// 已预约的监听句柄（端口固定 19431，地址 = `listenIp:19431`）。
        listener: Option<std::net::TcpListener>,
        /// 请求不可构造的启动许可：证明全部守卫步骤已通过（含绑定事实）。
        pub(crate) permit: ScopedDevStartupPermit,
        /// 预留给专用 listener 的监听地址（实际 `local_addr()`，已断言等于期望）。
        pub(crate) listen_addr: std::net::SocketAddr,
        /// 独占实例 lease（持有到进程结束）。
        _lease: WindowsUiaLease,
    }

    impl WindowsCodexNativeDevStartup {
        /// 取走已预留的监听句柄（供专用 listener 转成 tokio listener）。
        pub(crate) fn take_listener(&mut self) -> Option<std::net::TcpListener> {
            self.listener.take()
        }

        /// 固定端口（仅表示**已预约**，不表示监听存活）。
        pub(crate) fn port(&self) -> u16 {
            FIXED_PORT
        }
    }

    /// 专用形态的预留 listener 槽（进程内唯一）。
    static RESERVED_LISTENER: Mutex<Option<std::net::TcpListener>> = Mutex::new(None);

    /// 专用形态的**环境洁净度**判据：只允许专用根，且**显式拒绝**其它候选开关、
    /// 隧道与探测启动参数、日用/其它候选覆盖。
    ///
    /// 与 M1 的 `env_verdict` 同形但**名单完全不同**——M1 允许
    /// `TUVIS_CODEX_NATIVE_QUEUE_SEND`/`_THREAD`，专用形态**不允许**（A 来自
    /// profile 文件，不来自环境）；反过来 M1 **不允许** `TUVIS_HOME` 之外的专用
    /// 变量名，专用形态只允许 `TUVIS_HOME`。
    fn env_verdict(entries: &[(String, String)], require_candidate: bool) -> Result<(), &'static str> {
        for (name, _) in entries {
            // 其它候选的开关/端口/作用域变量在场 = 形态互斥冲突，整链零启动。
            if name.starts_with("TUVIS_CODEX_UIA_")
                || name == "TUVIS_WINDOWS_UIA_CANDIDATE_PORT"
                || name == "TUVIS_CODEX_NATIVE_QUEUE_SEND"
                || name == "TUVIS_CODEX_NATIVE_QUEUE_THREAD"
                || name == "TUVIS_WINDOWS_NATIVE_QUEUE_CANDIDATE_PORT"
            {
                return Err("windows_codex_native_dev_conflict");
            }
            // 旧 Mac 候选协议：专用形态不接管旧根。
            if matches!(
                name.as_str(),
                "TUVIS_CANDIDATE_ROOT" | "TUVIS_CANDIDATE_RUN_ID" | "TUVIS_CANDIDATE_APP"
            ) {
                return Err("windows_codex_native_dev_inherited_legacy_root");
            }
            // 隧道与探测启动参数：专用形态不继承。
            if matches!(
                name.as_str(),
                "TUVIS_DSH_STATE_DIR"
                    | "TUVIS_DEBUG_PROBE"
                    | "TUVIS_NQ_E2E_PORT"
                    | "TUVIS_UIA_E2E_PORT"
                    | "TUVIS_CODEX_UIA_F0_PROBE"
            ) {
                return Err("windows_codex_native_dev_inherited_probe_env");
            }
            if !ENV_WHITELIST.contains(&name.as_str()) {
                return Err("windows_codex_native_dev_env_not_isolated");
            }
        }
        if !require_candidate {
            return Ok(());
        }
        Ok(())
    }

    /// 专用形态的**形态身份**判据：identifier 必须是专用 identifier，且必须 debug 构建。
    ///
    /// `candidate_env` 为真（父进程带了候选环境变量）但 identifier 不对 ⇒ 误配，
    /// **不是**「没有请求专用」——fail-closed。
    fn build_identity(id: &str, debug: bool, candidate_env: bool) -> Result<bool, &'static str> {
        match (id == WINDOWS_CODEX_NATIVE_DEV_IDENTIFIER, debug, candidate_env) {
            (true, true, _) => Ok(true),
            (true, false, _) => Err("windows_codex_native_dev_requires_debug"),
            (false, _, true) => Err("windows_codex_native_dev_wrong_identifier"),
            (false, _, false) => Ok(false),
        }
    }

    /// 守卫链已证明的**绑定事实**（由 `lib.rs` 的范围内前置检查填写）。
    ///
    /// 只有这些事实齐全，守卫才签发可被 `ScopedDevPolicy::new` 接受的 permit；
    /// 任何一项缺失/不一致都由策略侧再拒一次（纵深防御）。
    pub(crate) struct ScopedDevPreflightFacts {
        /// 本机批准设备 ID（专用批准文件内容，且专用库里该设备有效）。
        pub approved_device_id: String,
        /// 批准 A（profile 的固定线程；必须是单条小写 UUID）。
        pub approved_thread_id: String,
        /// 正式读者 `ResolveApprovedA` 成功。
        pub reader_resolve_verified: bool,
        /// 正式读者 `VerifyBoundA` 成功。
        pub reader_verify_bound_verified: bool,
    }

    impl ScopedDevPreflightFacts {
        /// 「未证明」占位：旧签名包装使用；由此签出的 permit 会被策略侧拒绝。
        fn unproven() -> Self {
            Self {
                approved_device_id: String::new(),
                approved_thread_id: String::new(),
                reader_resolve_verified: false,
                reader_verify_bound_verified: false,
            }
        }
    }

    /// 单条小写 UUID（与 `windows_codex_dev_runtime::is_lowercase_uuid` 同口径；
    /// 守卫侧独立实现是有意的：守卫不依赖策略模块，避免循环依赖）。
    fn is_lower_uuid_text(value: &str) -> bool {
        let bytes = value.as_bytes();
        if bytes.len() != 36 {
            return false;
        }
        bytes.iter().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                *byte == b'-'
            } else {
                byte.is_ascii_digit() || matches!(byte, b'a'..=b'f')
            }
        })
    }

    /// 守卫侧绑定事实复核（第一道闸）：四项事实必须同时成立。
    ///
    /// 单独抽出为纯函数：它不读环境/磁盘，可在测试里逐项断言；生产链在
    /// `scope_preflight` 成功后调用，失败即释放预留句柄、不签发 permit。
    fn binding_facts_ok(facts: &ScopedDevPreflightFacts) -> bool {
        facts.reader_resolve_verified
            && facts.reader_verify_bound_verified
            && is_lower_uuid_text(&facts.approved_thread_id)
            && !facts.approved_device_id.is_empty()
            && facts
                .approved_device_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    }
    /// 专用 DB 文件的磁盘身份 `(volume serial, file index)`。
    ///
    /// 守卫在批准与正式读者通过后、签发 permit 之前取得；策略装配再用它拒绝
    /// 「换库/同名替换」。取不到即拒绝（不签空身份 permit）。
    fn file_identity(path: &Path) -> Option<(u64, u64)> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        };

        let file = std::fs::File::open(path).ok()?;
        let mut information = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: `file` 持有有效句柄；GetFileInformationByHandle 只填充输出结构，
        // 不改变文件内容或句柄状态。
        unsafe {
            GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut information).ok()?;
        }
        let volume = information.dwVolumeSerialNumber as u64;
        let index = ((information.nFileIndexHigh as u64) << 32) | information.nFileIndexLow as u64;
        (volume != 0 && index != 0).then_some((volume, index))
    }

    /// 专用运行根的形状核验：必须是 `%LOCALAPPDATA%\Tuvis\CodexNativeDev\runtime`
    /// 派生出的**普通目录**，且**不与日用主目录/日用 `.tuvis` 重叠**。
    ///
    /// 归属标记（`OWNER_MARKER`）由**启动器**在准备阶段写入并核对内容 =
    /// 专用 identifier；守卫在此复核（标记错内容 = 根不是本形态专用根）。
    fn verify_dev_root(root: &Path, daily_home: &Path) -> Result<PathBuf, &'static str> {
        const INVALID: &str = "windows_codex_native_dev_unsafe_root";
        if !root.is_absolute()
            || !matches!(
                root.components().next(),
                Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            )
            || root.components().any(|c| c == Component::ParentDir)
        {
            return Err(INVALID);
        }
        // 祖先目录不得是联接/符号链接（避免经 junction 逃逸到别的树）。
        for part in root.ancestors().filter(|p| p.has_root()) {
            let meta = fs::symlink_metadata(part).map_err(|_| INVALID)?;
            if !meta.is_dir() || !ordinary(&meta) {
                return Err(INVALID);
            }
        }
        let root = fs::canonicalize(root).map_err(|_| INVALID)?;
        // 形状核验：最后两段必须是 `CodexNativeDev/runtime`（**固定派生**，不跟随
        // 当前目录、不接受任意路径注入）。
        let segments: Vec<String> = root
            .components()
            .filter_map(|c| match c {
                std::path::Component::Normal(name) => Some(name.to_string_lossy().to_lowercase()),
                _ => None,
            })
            .collect();
        if segments.len() < 2 {
            return Err(INVALID);
        }
        let tail = &segments[segments.len() - 2..];
        if tail[0] != DEV_DIR_NAME.to_lowercase() || tail[1] != RUNTIME_DIR_NAME.to_lowercase() {
            return Err(INVALID);
        }
        // 不得与日用主目录或日用 `.tuvis` 重叠。
        let daily_home = fs::canonicalize(daily_home).map_err(|_| INVALID)?;
        let daily_data = daily_home.join(".tuvis");
        let resolved_daily_data = match fs::symlink_metadata(&daily_data) {
            Ok(_) => fs::canonicalize(&daily_data).map_err(|_| INVALID)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => daily_data.clone(),
            Err(_) => return Err(INVALID),
        };
        let candidate_key = path_key(&root);
        let overlaps_data = |p: &Path| {
            let key = path_key(p);
            candidate_key.starts_with(&key) || key.starts_with(&candidate_key)
        };
        if path_key(&daily_home).starts_with(&candidate_key)
            || overlaps_data(&daily_data)
            || overlaps_data(&resolved_daily_data)
        {
            return Err(INVALID);
        }
        // 归属标记：必须是普通文件，内容逐字等于专用 identifier。
        const MARKER: &str = "windows_codex_native_dev_invalid_owner_marker";
        let marker = root.join(OWNER_MARKER);
        let meta = fs::symlink_metadata(&marker).map_err(|_| MARKER)?;
        if !ordinary(&meta) || !meta.is_file() {
            return Err(MARKER);
        }
        let mut value = String::new();
        {
            use std::io::Read;
            fs::File::open(&marker)
                .map_err(|_| MARKER)?
                .take((WINDOWS_CODEX_NATIVE_DEV_IDENTIFIER.len() + 3) as u64)
                .read_to_string(&mut value)
                .map_err(|_| MARKER)?;
        }
        let value = value
            .strip_suffix("\r\n")
            .or_else(|| value.strip_suffix('\n'))
            .unwrap_or(&value);
        if value != WINDOWS_CODEX_NATIVE_DEV_IDENTIFIER {
            return Err(MARKER);
        }
        Ok(root)
    }

    /// 专用形态的端口预约：**固定 19431** 且**绑定 profile 指定的 listenIp**。
    ///
    /// 缺口 1（最高优先）：此前绑定 `0.0.0.0:19431`（全接口），与 profile 的
    /// `listenIp` 声明和 `ensure_listen_ip_allowed`（只允许回环/RFC1918）冲突，
    /// 也违反「手机侧只应看到可信 LAN 地址」。现在：
    /// * 监听 IP 只接受 profile 已核验的 `listenIp`（回环/RFC1918；`0.0.0.0` 被拒）；
    /// * 端口固定 19431；
    /// * 预约后断言 `local_addr() == ip:19431`，不匹配即释放句柄并拒绝。
    ///
    /// 冲突即失败（不杀、不接管、不换端口）。
    fn reserve_listener(ip: std::net::Ipv4Addr) -> Result<std::net::SocketAddr, &'static str> {
        if ip.is_unspecified() || !(ip.is_loopback() || ip.is_private()) {
            return Err("windows_codex_native_dev_listen_ip_not_allowed");
        }
        let expected = std::net::SocketAddr::from((ip, FIXED_PORT));
        let listener = std::net::TcpListener::bind(expected)
            .map_err(|_| "windows_codex_native_dev_port_occupied")?;
        listener
            .set_nonblocking(true)
            .map_err(|_| "windows_codex_native_dev_port_occupied")?;
        // 实际监听地址断言：`0.0.0.0` 的 `local_addr()` 就是 `0.0.0.0`，绝不会被
        // 操作系统解析成 profile 的 LAN 地址——不匹配即证明绑定错地址。
        let actual = listener
            .local_addr()
            .map_err(|_| "windows_codex_native_dev_listen_addr_unverified")?;
        if actual != expected {
            return Err("windows_codex_native_dev_listen_addr_mismatch");
        }
        let mut slot = RESERVED_LISTENER.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return Err("windows_codex_native_dev_listener_already_reserved");
        }
        *slot = Some(listener);
        Ok(actual)
    }

    /// 取走预留的监听句柄（供专用 listener 使用）。
    pub(crate) fn take_reserved_listener() -> Option<std::net::TcpListener> {
        RESERVED_LISTENER
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    /// **专用 dev 启动守卫**（M2 Task 5）· 兼容旧签名（不带 listenIp）。
    ///
    /// 新代码应使用 [`verify_windows_codex_native_dev_startup_with_ip`]：监听必须
    /// 绑定 profile 的 `listenIp`。本包装只用于「监听/根形状」类测试，监听地址固定
    /// 回环；它产出的 permit 缺绑定事实，`ScopedDevPolicy::new` 会拒绝（fail-closed）。
    #[allow(dead_code)]
    pub(crate) fn verify_windows_codex_native_dev_startup(
        identifier: &str,
        daily_home: impl FnOnce() -> Option<PathBuf>,
        scope_preflight: impl FnOnce() -> Result<(), &'static str>,
    ) -> Result<Option<WindowsCodexNativeDevStartup>, &'static str> {
        verify_windows_codex_native_dev_startup_with_ip(
            identifier,
            daily_home,
            || scope_preflight().map(|()| ScopedDevPreflightFacts::unproven()),
            std::net::Ipv4Addr::LOCALHOST,
            std::env::args_os().nth(1).is_some(),
        )
    }

    /// **专用 dev 启动守卫**（生产入口）：监听绑定 `listen_ip:19431`，并携带
    /// 守卫链已证明的绑定事实签发 permit。
    ///
    /// 顺序（**任何失败都在日志/建库/扫描/监听之前**）：
    /// 1. 形态身份（identifier + debug）；不是专用形态 ⇒ `Ok(None)`（普通实例零变化）；
    /// 2. 意外命令行参数 ⇒ 拒绝（启动器不传参数）；
    /// 3. 环境白名单与互斥（专用形态只允许 `TUVIS_HOME`）；
    /// 4. 独占实例 lease（防双开）；
    /// 5. 专用运行根形状 + 归属标记 + 与日用根不重叠；
    /// 6. **固定端口 19431 绑定 `profile.listenIp`**（冲突即失败；绑定后断言实际
    ///    监听地址 == 期望地址）；
    /// 7. 范围内前置检查（profile 声明、批准、R6 正式读者），返回绑定事实；
    /// 8. 专用 DB 文件身份（`(volume, file index)`）—— 取不到即拒绝签发 permit。
    ///
    /// 返回值持有**独占 lease** 与**预留 listener**；**不写** M1 的全局
    /// `PORT`/locator，也不翻转 `candidate_enabled()`。
    pub(crate) fn verify_windows_codex_native_dev_startup_with_ip(
        identifier: &str,
        daily_home: impl FnOnce() -> Option<PathBuf>,
        scope_preflight: impl FnOnce() -> Result<ScopedDevPreflightFacts, &'static str>,
        listen_ip: std::net::Ipv4Addr,
        unexpected_args: bool,
    ) -> Result<Option<WindowsCodexNativeDevStartup>, &'static str> {
        let entries: Vec<(String, String)> = std::env::vars_os()
            .filter_map(|(name, value)| {
                let name = name.into_string().ok()?;
                if !name.starts_with("TUVIS_") {
                    return None;
                }
                Some((name, value.to_string_lossy().into_owned()))
            })
            .collect();
        let candidate_env = entries.iter().any(|(name, _)| name == "TUVIS_HOME");
        if !build_identity(identifier, cfg!(debug_assertions), candidate_env)? {
            return Ok(None);
        }
        // 启动器不传命令行参数；混入自启/探针参数一律拒绝。
        if unexpected_args {
            return Err("windows_codex_native_dev_unexpected_launch_parameters");
        }
        env_verdict(&entries, true)?;
        let home = daily_home().ok_or("windows_codex_native_dev_daily_home_unknown")?;
        let root = std::env::var_os("TUVIS_HOME")
            .ok_or("windows_codex_native_dev_missing_root")?;
        // 独占 lease：防双开（两个专用实例不得共用同一端口与同一根）。
        let lease = WindowsUiaLease::acquire_with_codes(
            INSTANCE_MUTEX,
            "windows_codex_native_dev_instance_lock_failed",
            "windows_codex_native_dev_instance_already_running",
        )?;
        let root = verify_dev_root(Path::new(&root), &home)?;
        // 监听句柄先于日志/建库/扫描副作用：**绑定 profile 指定的 listenIp**（缺口 1），
        // 端口固定；实际地址断言不通过即在此失败。
        let listen_addr = reserve_listener(listen_ip)?;
        let facts = scope_preflight().map_err(|error| {
            // 前置检查失败时释放句柄，避免卡死后续启动尝试。
            let _ = take_reserved_listener();
            error
        })?;
        // ---- 绑定事实复核（守卫侧第一道；策略侧 ScopedDevPolicy::new 再核一次）----
        if !binding_facts_ok(&facts) {
            let _ = take_reserved_listener();
            return Err("windows_codex_native_dev_binding_facts_unproven");
        }
        // 专用 DB 文件身份：守卫链已通过批准（读库成功）后才取；取不到即拒绝。
        let db_path = root.join(".tuvis").join("tuvis.db");
        let Some(db_file_identity) = file_identity(&db_path) else {
            let _ = take_reserved_listener();
            return Err("windows_codex_native_dev_db_identity_unverified");
        };
        let listener = take_reserved_listener();
        // 只有全部守卫步骤通过后才能签发 permit；构建装配是编译期事实，
        // 不接受请求/环境/路径注入。完整 `windows-codex-native-dev` 才给 NativeDev。
        let assembly = if cfg!(feature = "windows-codex-native-dev") {
            BuildAssembly::NativeDev
        } else {
            BuildAssembly::ScopedWithoutNativeSender
        };
        Ok(Some(WindowsCodexNativeDevStartup {
            root,
            listener,
            permit: ScopedDevStartupPermit::from_verified_binding(
                assembly,
                root_for_permit(&db_path),
                Some(db_file_identity),
                facts.approved_device_id,
                facts.approved_thread_id,
                listen_addr,
                facts.reader_resolve_verified,
                facts.reader_verify_bound_verified,
            ),
            listen_addr,
            _lease: lease,
        }))
    }

    /// 由 DB 路径反推规范运行根（`<root>/.tuvis/tuvis.db` → `<root>`）。
    fn root_for_permit(db_path: &Path) -> PathBuf {
        db_path
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_default()
    }

    #[cfg(test)]
    mod windows_codex_native_dev_tests {
        use super::*;

        fn entries(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect()
        }

        #[test]
        fn dedicated_identity_is_independent_from_m1_and_uia() {
            assert_eq!(
                WINDOWS_CODEX_NATIVE_DEV_IDENTIFIER,
                "com.jarvis.tuvis.windows-codex-native-dev"
            );
            assert_ne!(
                WINDOWS_CODEX_NATIVE_DEV_IDENTIFIER,
                super::super::WINDOWS_NATIVE_QUEUE_IDENTIFIER
            );
            assert_ne!(
                WINDOWS_CODEX_NATIVE_DEV_IDENTIFIER,
                super::super::WINDOWS_UIA_IDENTIFIER
            );
            assert_ne!(
                WINDOWS_CODEX_NATIVE_DEV_IDENTIFIER,
                super::super::CANDIDATE_IDENTIFIER
            );
        }

        #[test]
        fn dedicated_build_identity_fails_closed_without_affecting_plain_launches() {
            let normal_id = "com.jarvis.tuvis";
            assert_eq!(build_identity(normal_id, true, false), Ok(false));
            assert_eq!(build_identity(normal_id, true, true), Err("windows_codex_native_dev_wrong_identifier"));
            assert_eq!(
                build_identity(WINDOWS_CODEX_NATIVE_DEV_IDENTIFIER, false, false),
                Err("windows_codex_native_dev_requires_debug")
            );
            assert_eq!(
                build_identity(WINDOWS_CODEX_NATIVE_DEV_IDENTIFIER, true, false),
                Ok(true)
            );
        }

        #[test]
        fn dedicated_env_whitelist_rejects_other_candidate_and_probe_switches() {
            let ok = entries(&[("TUVIS_HOME", r"C:\Users\dev\AppData\Local\Tuvis\CodexNativeDev\runtime")]);
            assert_eq!(env_verdict(&ok, true), Ok(()));

            for name in [
                "TUVIS_CODEX_UIA_SEND",
                "TUVIS_CODEX_UIA_THREADS",
                "TUVIS_WINDOWS_UIA_CANDIDATE_PORT",
                "TUVIS_CODEX_NATIVE_QUEUE_SEND",
                "TUVIS_CODEX_NATIVE_QUEUE_THREAD",
                "TUVIS_WINDOWS_NATIVE_QUEUE_CANDIDATE_PORT",
            ] {
                let mut mixed = ok.clone();
                mixed.push((name.to_owned(), "1".to_owned()));
                assert_eq!(
                    env_verdict(&mixed, true),
                    Err("windows_codex_native_dev_conflict"),
                    "{name}"
                );
            }
            // 旧 Mac 协议根。
            let legacy = entries(&[("TUVIS_CANDIDATE_ROOT", r"C:\x")]);
            assert_eq!(
                env_verdict(&legacy, true),
                Err("windows_codex_native_dev_inherited_legacy_root")
            );
            // 隧道/探测启动参数。
            let probe = entries(&[("TUVIS_DSH_STATE_DIR", r"C:\x")]);
            assert_eq!(
                env_verdict(&probe, true),
                Err("windows_codex_native_dev_inherited_probe_env")
            );
            // 其它 TUVIS_* 不在白名单。
            let extra = entries(&[("TUVIS_DEBUG_PROBE", "1")]);
            assert_eq!(
                env_verdict(&extra, true),
                Err("windows_codex_native_dev_env_not_isolated")
            );
        }

        #[test]
        fn dedicated_root_requires_fixed_shape_and_owner_marker() {
            let base = std::env::temp_dir().join(format!("tuvis-dev-guard-{}", std::process::id()));
            let daily = base.join("daily");
            fs::create_dir_all(daily.join(".tuvis")).unwrap();
            let root = base
                .join("Tuvis")
                .join("CodexNativeDev")
                .join("runtime");
            fs::create_dir_all(&root).unwrap();
            // 归属标记缺失 ⇒ 拒绝。
            assert!(verify_dev_root(&root, &daily).is_err());
            fs::write(root.join(OWNER_MARKER), WINDOWS_CODEX_NATIVE_DEV_IDENTIFIER).unwrap();
            assert_eq!(
                verify_dev_root(&root, &daily).unwrap(),
                fs::canonicalize(&root).unwrap()
            );
            // 标记内容错 ⇒ 拒绝。
            fs::write(root.join(OWNER_MARKER), "wrong-owner").unwrap();
            assert_eq!(
                verify_dev_root(&root, &daily),
                Err("windows_codex_native_dev_invalid_owner_marker")
            );
            // 形状不对（不是 CodexNativeDev/runtime）⇒ 拒绝。
            fs::write(root.join(OWNER_MARKER), WINDOWS_CODEX_NATIVE_DEV_IDENTIFIER).unwrap();
            let other = base.join("other").join("runtime");
            fs::create_dir_all(&other).unwrap();
            fs::write(other.join(OWNER_MARKER), WINDOWS_CODEX_NATIVE_DEV_IDENTIFIER).unwrap();
            assert_eq!(
                verify_dev_root(&other, &daily),
                Err("windows_codex_native_dev_unsafe_root")
            );
            let _ = fs::remove_dir_all(&base);
        }

        #[test]
        fn dedicated_reserved_listener_binds_profile_listen_ip_only() {
            // 缺口 1 回归：绑定地址必须来自 profile.listenIp，且实际 local_addr 必须
            // 逐字等于 `listenIp:19431`。这里用回环（恒属本机，不受网卡表影响）。
            if RESERVED_LISTENER
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
            {
                // 端口已被占用或其它用例残留：该环境无法证明绑定（不是产品缺陷）。
                return;
            }
            let loopback = std::net::Ipv4Addr::LOCALHOST;
            let Ok(actual) = reserve_listener(loopback) else {
                // 19431 已被其它进程占用：跳过（不换端口，抢占不属于本测试职责）。
                return;
            };
            assert_eq!(
                actual,
                std::net::SocketAddr::from((loopback, FIXED_PORT)),
                "预留 listener 必须绑定 profile.listenIp:19431"
            );
            let taken = take_reserved_listener().expect("句柄必须可取出");
            assert_eq!(
                taken.local_addr().unwrap(),
                std::net::SocketAddr::from((loopback, FIXED_PORT)),
                "实际监听地址必须 == profile.listenIp:19431"
            );
        }

        #[test]
        fn dedicated_listener_rejects_unspecified_and_public_ip() {
            // 0.0.0.0（全接口）与公网地址都必须在 bind 之前被拒——绝不绑 0.0.0.0。
            for ip in ["0.0.0.0", "8.8.8.8"] {
                let ip: std::net::Ipv4Addr = ip.parse().unwrap();
                assert_eq!(
                    reserve_listener(ip),
                    Err("windows_codex_native_dev_listen_ip_not_allowed")
                );
            }
            assert!(
                RESERVED_LISTENER
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_none(),
                "被拒的绑定不得留下预留句柄"
            );
        }

        #[test]
        fn dedicated_binding_facts_require_reader_approval_and_uuid_thread() {
            // 守卫侧绑定事实复核（缺口 6 第一道）：四项事实必须同时成立。
            let thread = "3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5a60";
            let proven = |resolve: bool, verify: bool, device: &str, thread_id: &str| {
                binding_facts_ok(&ScopedDevPreflightFacts {
                    approved_device_id: device.to_string(),
                    approved_thread_id: thread_id.to_string(),
                    reader_resolve_verified: resolve,
                    reader_verify_bound_verified: verify,
                })
            };
            assert!(proven(true, true, "dev-1", thread), "全部证成应通过");
            // 读者 Resolve / VerifyBoundA 任一未证 ⇒ 拒绝。
            assert!(!proven(false, true, "dev-1", thread));
            assert!(!proven(true, false, "dev-1", thread));
            assert!(!proven(false, false, "dev-1", thread));
            // 设备 ID 空或含非法字符 ⇒ 拒绝。
            assert!(!proven(true, true, "", thread));
            assert!(!proven(true, true, "dev 1", thread));
            // A 不是单条小写 UUID ⇒ 拒绝。
            assert!(!proven(true, true, "dev-1", "NOT-A-UUID"));
            assert!(!proven(
                true,
                true,
                "dev-1",
                "3F1C2A9B-8D4E-4C5F-9A6B-1E2D3C4B5A60"
            ));
        }
    }
}

/// 守卫失败的标准出口：stderr + macOS 弹窗尽力呈现 + 立即退出。
/// 弹窗用 `osascript`（无新增依赖；headless/无 osascript 时静默降级为 stderr）。
pub fn exit_as_candidate(error: &str) -> ! {
    eprintln!("{error}");
    #[cfg(target_os = "macos")]
    {
        let script = format!(
            "display dialog \"{}\\n\\n{}\" with title \"Tuvis 候选\" buttons {{\"好\"}} default button 1",
            EXIT_MESSAGE,
            error.replace(['"', '\\'], "")
        );
        let _ = std::process::Command::new("osascript")
            .arg("-e")
            .arg(script)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    std::process::exit(1);
}
