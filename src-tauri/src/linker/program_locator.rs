//! 共用 CLI 程序定位器（claude / codex / kimi / opencode）。
//!
//! 目标：桌面工具管理、移动端新建会话、桌面/移动端历史会话恢复三条链路
//! **共用同一解析结果**——绝对路径入口 + 真实可执行体 + 来源标注，避免
//! 「检测用一套、起窗再按裸名搜一遍」的漂移。
//!
//! ## 解析优先级
//! 1. **桌面显式选择**（设置页手选的绝对路径，DB `cli_program.<tool>`）：
//!    存在且合法即权威；非法一律结构化失败，**不静默回落**（回落会让用户
//!    指认面悄悄换成 PATH 上的任意二进制）。
//! 2. OpenCode 专属历史顺序（保持既有行为）：规范安装位 `~/.opencode/bin`
//!    → 环境变量 `OPENCODE_BINARY` → 有效 PATH → 已知安装位。规范安装位
//!    存在但不可执行 = 安装面破损，同样不回落。
//! 3. 其它工具：有效 PATH 首个命中（保持既有「PATH 优先」行为）→ 已知安装位。
//!
//! ## Windows 有效 PATH
//! 复用 [`crate::linker::detector::effective_path`]：进程 PATH + HKCU/HKLM
//! 注册表 Path 合并（REG_EXPAND_SZ 展开、大小写不敏感去重）。GUI 进程
//! 继承的 PATH 可能残缺，仅看进程环境会误判未安装。
//!
//! ## 安全边界
//! - 起窗只使用本模块返回的 [`ResolvedProgram::launch_entry`]（绝对路径），
//!   终端 runner 不再次按裸名搜索；参数由调用方以固定 argv 形态提供。
//! - 手选/已知路径含换行、`"`、`%` 等无法被 cmd 安全表示的字符 → 明确拒绝
//!   （不转义失败后裸拼）。macOS 侧由既有 `shell_single_quote` 负责引用。
//! - **禁止隐式 cwd 查找**：所有候选都来自显式目录（PATH 项/已知安装位/用户
//!   指认），不读取进程当前目录。
//!
//! ## OpenCode npm 形态
//! Windows npm 全局垫片 `opencode.cmd` 只是安装线索：解析结果必须是
//! `node_modules/@opencode/cli/bin/opencode.exe` 真实二进制，恢复/新建绝不
//! 执行 `.cmd` 包装器。其它 CLI（claude/codex/kimi）继续接受已实证可用的
//! `.cmd` 包装器作为 `launch_entry`，`binary` 如实指向同一包装器（
//! `wrapper = true`），不伪称两者不同。
//!
//! ## 版本
//! 本模块只做路径解析（纯 stat，无子进程、无缓存）。版本探测是独立的有界
//! 操作 [`probe_version`]，失败/超时返回 `None`，调用方必须按「未知」展示，
//! 不得把未知说成已知或未安装。

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// 支持定位的工具（顺序与新建会话白名单一致）。
pub const LOCATOR_TOOLS: &[&str] = &["claude", "codex", "kimi", "opencode"];

/// 解析来源（前端展示与诊断用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ProgramSource {
    /// 桌面设置页显式选择的绝对路径
    ExplicitSetting,
    /// OpenCode 兼容环境变量 OPENCODE_BINARY
    OpencodeBinaryEnv,
    /// 已知安装位（含 Windows npm 目录）
    KnownPath,
    /// 有效 PATH 命中
    Path,
}

impl ProgramSource {
    pub fn as_str(self) -> &'static str {
        match self {
            ProgramSource::ExplicitSetting => "explicitSetting",
            ProgramSource::OpencodeBinaryEnv => "opencodeBinaryEnv",
            ProgramSource::KnownPath => "knownPath",
            ProgramSource::Path => "path",
        }
    }
}

/// 解析结果：`launch_entry` 是交给终端/进程创建的实际入口（绝对路径）；
/// `binary` 是真实可执行体。二者仅在「OpenCode npm .cmd → 实 exe」或
/// 「其它工具接受 .cmd 包装器」时有语义差异：包装器场景 `binary` 如实指向
/// 包装器本身并置 `wrapper = true`（不伪称已解析到内部 node 进程）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedProgram {
    pub tool_id: String,
    pub launch_entry: PathBuf,
    pub binary: PathBuf,
    pub source: ProgramSource,
    /// launch_entry 是否为命令包装器（.cmd/.bat），仅 Windows 其它工具可能为 true
    pub wrapper: bool,
}

/// 解析失败（结构化错误码 + 可读文案；前端直接展示 message）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocatorError {
    pub code: &'static str,
    pub message: String,
}

pub const CLI_UNSUPPORTED: &str = "CLI_UNSUPPORTED";
pub const CLI_OVERRIDE_INVALID: &str = "CLI_OVERRIDE_INVALID";
pub const CLI_NOT_FOUND: &str = "CLI_NOT_FOUND";
pub const CLI_NOT_EXECUTABLE: &str = "CLI_NOT_EXECUTABLE";
/// 程序定位设置不可读/不可写（DB 错误，不等于「未设置」）
pub const CLI_SETTING_UNAVAILABLE: &str = "CLI_SETTING_UNAVAILABLE";

/// 解析输入（全部注入，测试零接触真实 home/PATH/DB）。
#[derive(Debug, Clone, Copy)]
pub struct LocatorInput<'a> {
    pub home: Option<&'a Path>,
    /// 有效 PATH 串（Windows 生产 = detector::effective_path 的合并结果）
    pub path_env: &'a str,
    /// 桌面显式选择（绝对路径）
    pub explicit: Option<&'a Path>,
    /// OpenCode 兼容覆盖点（仅 opencode 消费）
    pub opencode_binary_env: Option<&'a OsStr>,
    /// Windows npm 全局 bin 目录（`%APPDATA%\npm`；非 Windows 为 None）
    pub npm_bin_dir: Option<&'a Path>,
}

/// 单工具解析入口（纯文件系统读取；不 spawn、不缓存）。
pub fn resolve_program(
    tool_id: &str,
    input: &LocatorInput<'_>,
) -> Result<ResolvedProgram, LocatorError> {
    if !LOCATOR_TOOLS.contains(&tool_id) {
        return Err(LocatorError {
            code: CLI_UNSUPPORTED,
            message: diagnostic_detail(
                CLI_UNSUPPORTED,
                format!("CLI_UNSUPPORTED: 工具 {tool_id} 不支持程序定位"),
            ),
        });
    }
    // ① 桌面显式选择：合法即权威，非法明确失败（不回落）
    if let Some(explicit) = input.explicit {
        return resolve_explicit(tool_id, explicit);
    }
    // ② OpenCode 历史顺位：规范安装位 → OPENCODE_BINARY → PATH → 已知安装位
    if tool_id == "opencode" {
        if let Some(home) = input.home {
            let canonical = home.join(".opencode").join("bin");
            match probe_dir_for_tool(tool_id, &canonical) {
                DirProbe::Hit(program) => {
                    return Ok(ResolvedProgram {
                        source: ProgramSource::KnownPath,
                        ..program
                    })
                }
                DirProbe::NotExecutable(path) => {
                    return Err(not_executable(
                        format!(
                            "CLI_NOT_EXECUTABLE: 规范安装位的 opencode 不可执行：{}（权威候选存在但缺执行位——请修复权限；为防版本错配不回落 PATH）",
                            path.display()
                        ),
                    ));
                }
                DirProbe::Miss => {}
            }
        }
        if let Some(raw) = input.opencode_binary_env {
            return resolve_explicit_source(
                tool_id,
                Path::new(raw),
                ProgramSource::OpencodeBinaryEnv,
                "OPENCODE_BINARY",
            );
        }
    }
    // ③ 有效 PATH：逐目录首个命中（不含隐式 cwd）
    for dir in path_dirs(input.path_env) {
        if is_windows_app_execution_alias_dir(&dir) {
            continue;
        }
        if let DirProbe::Hit(program) = probe_dir_for_tool(tool_id, &dir) {
            return Ok(ResolvedProgram {
                source: ProgramSource::Path,
                ..program
            });
        }
    }
    // ④ Windows npm 全局目录（即便未被 PATH 覆盖也作为安装线索）
    if let Some(npm) = input.npm_bin_dir {
        if let DirProbe::Hit(program) = probe_dir_for_tool(tool_id, npm) {
            return Ok(ResolvedProgram {
                source: ProgramSource::KnownPath,
                ..program
            });
        }
    }
    // ⑤ 已知安装位兜底
    if let Some(home) = input.home {
        for dir in known_install_dirs(tool_id, home) {
            if let DirProbe::Hit(program) = probe_dir_for_tool(tool_id, &dir) {
                return Ok(ResolvedProgram {
                    source: ProgramSource::KnownPath,
                    ..program
                });
            }
        }
    }
    Err(LocatorError {
        code: CLI_NOT_FOUND,
        message: diagnostic_detail(CLI_NOT_FOUND, format!(
            "CLI_NOT_FOUND: 未找到 {tool_id} 可执行文件（搜索面：显式选择、PATH、已知安装位）——请安装 {tool_id} 或在设置中指定程序路径"
        )),
    })
}

/// 桌面显式选择解析：必须是绝对路径、存在、可执行；OpenCode 额外拒绝包装器。
fn resolve_explicit(tool_id: &str, selected: &Path) -> Result<ResolvedProgram, LocatorError> {
    resolve_explicit_source(
        tool_id,
        selected,
        ProgramSource::ExplicitSetting,
        "手选路径",
    )
}

fn resolve_explicit_source(
    tool_id: &str,
    selected: &Path,
    source: ProgramSource,
    label: &str,
) -> Result<ResolvedProgram, LocatorError> {
    if !selected.is_absolute() {
        return Err(override_invalid(format!(
            "CLI_OVERRIDE_INVALID: {label}必须是绝对路径：{}",
            selected.display()
        )));
    }
    if let Some(bad) = unsafe_path_char(selected) {
        return Err(override_invalid(format!(
            "CLI_OVERRIDE_INVALID: {label}包含无法安全传给终端的字符 {bad:?}：{}",
            selected.display()
        )));
    }
    let (launch_entry, wrapper) = normalize_launch_entry(tool_id, selected, label)?;
    Ok(ResolvedProgram {
        tool_id: tool_id.to_string(),
        binary: launch_entry.clone(),
        launch_entry,
        source,
        wrapper,
    })
}

/// 把选中路径规范为实际起窗入口：OpenCode 的 npm `.cmd` 只作线索，改为真实
/// `.exe`；其它工具接受包装器（wrapper = true）。
fn normalize_launch_entry(
    tool_id: &str,
    selected: &Path,
    label: &str,
) -> Result<(PathBuf, bool), LocatorError> {
    let is_wrapper = cfg!(windows)
        && selected
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));
    if cfg!(windows) && !is_safe_launch_entry(tool_id, selected) {
        // OpenCode npm 垫片：只作安装线索，解析到全局包内真实 exe（存在才接受）
        if tool_id == "opencode" && is_wrapper {
            if let Some(parent) = selected.parent() {
                if let Some(exe) = safe_npm_opencode_exe(parent) {
                    return Ok((exe, false));
                }
            }
        }
        return Err(override_invalid(if tool_id == "opencode" {
            format!(
                "CLI_OVERRIDE_INVALID: OpenCode 必须指向真实 opencode.exe，不能指向命令包装器：{}（npm 安装可选 node_modules/@opencode/cli/bin/opencode.exe）",
                selected.display()
            )
        } else {
            format!(
                "CLI_OVERRIDE_INVALID: {label}必须是 .exe/.cmd/.bat/.com 可执行文件：{}",
                selected.display()
            )
        }));
    }
    if !is_executable_file(selected) {
        return Err(not_executable(format!(
            "CLI_NOT_EXECUTABLE: {label}指向的文件不可执行：{}（请修复权限或改指可执行文件）",
            selected.display()
        )));
    }
    Ok((selected.to_path_buf(), is_wrapper))
}

/// 单目录探测结果（区分缺失与存在但不可执行：后者是安装面破损）。
enum DirProbe {
    Miss,
    NotExecutable(PathBuf),
    Hit(ResolvedProgram),
}

/// 在目录内按工具候选名探测。Windows：
/// - opencode：只要 `opencode.exe`；若仅有 `opencode.cmd`，尝试 npm 真实 exe；
/// - 其它工具：`<tool>.exe` → `<tool>.cmd` → `<tool>.bat`。
fn probe_dir_for_tool(tool_id: &str, dir: &Path) -> DirProbe {
    let mut not_exec: Option<PathBuf> = None;
    for name in candidate_names(tool_id) {
        let path = dir.join(name);
        if !path.exists() {
            continue;
        }
        // 路径含 cmd 无法安全表示的字符（% / 引号 / 控制字符）→ 不作为候选
        // （显式选择在入口处已单独报错，这里只静默跳过不可用候选）
        if unsafe_path_char(&path).is_some() {
            continue;
        }
        if !is_safe_launch_entry(tool_id, &path) {
            // 扩展名不在安全白名单（OpenCode 只认真实 .exe）：绝不作起窗入口。
            // 但**存在即破损证据**——`.cmd/.bat` 垫片只是 npm 安装线索（PATH 里
            // 孤立 shim 可跳过），无扩展名的 `opencode` 文件等则记为不可执行，
            // 规范安装位见它必须结构化拒绝（不得误判 Missing 后回落 PATH）。
            if !is_wrapper_path(&path) && not_exec.is_none() {
                not_exec = Some(path);
            }
            continue;
        }
        if is_executable_file(&path) {
            let wrapper = is_wrapper_path(&path);
            return DirProbe::Hit(ResolvedProgram {
                tool_id: tool_id.to_string(),
                launch_entry: path.clone(),
                binary: path,
                source: ProgramSource::Path, // 调用方按来源覆盖
                wrapper,
            });
        }
        if not_exec.is_none() {
            not_exec = Some(path);
        }
    }
    if tool_id == "opencode" && cfg!(windows) {
        // npm 布局：<dir>/opencode.cmd + node_modules/@opencode/cli/bin/opencode.exe
        if dir.join("opencode.cmd").is_file() {
            if let Some(exe) = safe_npm_opencode_exe(dir) {
                return DirProbe::Hit(ResolvedProgram {
                    tool_id: tool_id.to_string(),
                    launch_entry: exe.clone(),
                    binary: exe,
                    source: ProgramSource::Path,
                    wrapper: false,
                });
            }
        }
    }
    match not_exec {
        Some(path) => DirProbe::NotExecutable(path),
        None => DirProbe::Miss,
    }
}

/// **安全入口过滤（唯一判据，PATH 扫描与显式选择共用）**：Windows 只接纳
/// `.exe/.cmd/.bat/.com`（CreateProcess/cmd 可执行类）；OpenCode 更严格，只认
/// `.exe`（npm `.cmd` 只作安装线索，解析到真实 exe 或被拒绝）。扩展名大小写
/// 不敏感；非 Windows 无扩展名约束（POSIX 以执行位为准）。
fn is_safe_launch_entry(tool_id: &str, path: &Path) -> bool {
    if !cfg!(windows) {
        return true;
    }
    let ext = path.extension().and_then(OsStr::to_str);
    if tool_id == "opencode" {
        return ext.is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
    }
    ext.is_some_and(|ext| {
        ["exe", "cmd", "bat", "com"]
            .iter()
            .any(|allowed| ext.eq_ignore_ascii_case(allowed))
    })
}

fn candidate_names(tool_id: &str) -> &'static [&'static str] {
    if !cfg!(windows) {
        return match tool_id {
            "claude" => &["claude"],
            "codex" => &["codex"],
            "kimi" => &["kimi"],
            "opencode" => &["opencode"],
            _ => &[],
        };
    }
    match tool_id {
        "claude" => &["claude.exe", "claude.cmd", "claude.bat"],
        "codex" => &["codex.exe", "codex.cmd", "codex.bat"],
        "kimi" => &["kimi.exe", "kimi.cmd", "kimi.bat"],
        "opencode" => &["opencode.exe", "opencode"],
        _ => &[],
    }
}

/// 已知安装位（PATH 兜底；顺序稳定）。Windows 仅用户目录形态，Unix 覆盖常见
/// 本地 bin 与各工具自带目录。
fn known_install_dirs(tool_id: &str, home: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![
        home.join(".local").join("bin"),
        home.join(".cargo").join("bin"),
        home.join(".bun").join("bin"),
        home.join(format!(".{tool_id}")).join("bin"),
    ];
    if tool_id == "claude" {
        dirs.push(home.join(".claude").join("local"));
    }
    // 通用包管理器目录（GUI 进程 PATH 常缺；只作为兜底，不影响 PATH 优先顺位）
    #[cfg(target_os = "macos")]
    {
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        dirs.push(PathBuf::from("/usr/local/bin"));
    }
    dirs
}

/// 有效 PATH 目录枚举（Windows ';'、其它 ':'；空段与相对项在 **stat 之前**跳过，
/// 与「不回退隐式 cwd 查找」口径一致——相对 PATH 项会按进程 cwd 解析，正是要堵的
/// 劫持面）。
fn path_dirs(path_env: &str) -> impl Iterator<Item = PathBuf> + '_ {
    // std::env::split_paths 处理平台分隔符与合法引号包裹（Windows `"C: b"`），
    // 与 detector 既有合并规则兼容；空段/相对项一律在 stat 之前跳过。
    std::env::split_paths(path_env)
        .filter(|dir| !dir.as_os_str().is_empty())
        .filter(|dir| dir.is_absolute())
        .collect::<Vec<_>>()
        .into_iter()
}

/// `%APPDATA%\npm\node_modules\@opencode\cli\bin\opencode.exe` 探测。
fn npm_opencode_real_exe(npm_dir: Option<&Path>) -> Option<PathBuf> {
    let dir = npm_dir?;
    let candidate = dir
        .join("node_modules")
        .join("@opencode")
        .join("cli")
        .join("bin")
        .join("opencode.exe");
    Some(candidate)
}

/// npm 全局包内真实 OpenCode exe 的安全候选（**与显式/PATH 同一判据**）：
/// 存在且可执行 + 路径可安全表示（`%`/引号/控制字符拒绝）+ 通过
/// [`is_safe_launch_entry`]（Windows 仅 `.exe`）。任一条不满足 → None，
/// 绝不把「已知 npm 子目录」当特权通道放行。
fn safe_npm_opencode_exe(npm_dir: &Path) -> Option<PathBuf> {
    let exe = npm_opencode_real_exe(Some(npm_dir))?;
    if unsafe_path_char(&exe).is_some() || !is_safe_launch_entry("opencode", &exe) {
        return None;
    }
    is_executable_file(&exe).then_some(exe)
}

fn is_wrapper_path(path: &Path) -> bool {
    cfg!(windows)
        && path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

/// 可执行判定：存在 + 普通文件 + Unix 任一执行位（Windows：存在即可，
/// CreateProcess 语义）。
pub(crate) fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// 路径中无法被 cmd/AppleScript 安全表示的字符：控制字符、`"`、`%`。
/// `&`/`|`/`(` 等由既有 `cmd_payload_raw` 引号机制处理；这里只拒绝
/// 「即使引号内也会展开/无法表示」的字符。Unix 同样拒绝换行/引号。
fn unsafe_path_char(path: &Path) -> Option<char> {
    let text = path.to_string_lossy();
    text.chars().find(|c| {
        c.is_control() || *c == '"' || *c == '\n' || *c == '\r' || (cfg!(windows) && *c == '%')
    })
}

/// WindowsApps App Execution Alias 目录：0 字节 reparse point 不可真实执行，
/// 与 detector::which_in 同判据（小写、去尾 `\`、以 `\microsoft\windowsapps` 结尾）。
fn is_windows_app_execution_alias_dir(path: &Path) -> bool {
    if !cfg!(windows) {
        return false;
    }
    let normalized = path
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    normalized
        .trim_end_matches('\\')
        .ends_with("\\microsoft\\windowsapps")
}

fn diagnostic_detail(code: &str, message: String) -> String {
    let prefix = message
        .strip_prefix(code)
        .and_then(|tail| tail.strip_prefix(": "));
    prefix.map(str::to_owned).unwrap_or(message)
}

fn override_invalid(message: String) -> LocatorError {
    LocatorError {
        code: CLI_OVERRIDE_INVALID,
        message: diagnostic_detail(CLI_OVERRIDE_INVALID, message),
    }
}

fn not_executable(message: String) -> LocatorError {
    LocatorError {
        code: CLI_NOT_EXECUTABLE,
        message: diagnostic_detail(CLI_NOT_EXECUTABLE, message),
    }
}

// ==== 生产装配（DB 显式选择 + 有效 PATH + 已知安装位） ====

/// DB 键：`cli_program.<tool>`（值为绝对路径；缺键 = 自动）。
pub fn setting_key(tool_id: &str) -> String {
    format!("cli_program.{tool_id}")
}

/// 生产解析：读取 DB 显式选择 + Windows 有效 PATH + `%APPDATA%\npm`。
/// 无缓存——每次 stat；显式设置/清除后立即生效（「刷新」语义）。
pub fn resolve_tool_program(tool_id: &str) -> Result<ResolvedProgram, LocatorError> {
    let home = dirs::home_dir();
    // 可失败读取：DB 读取失败 ≠ 缺键。失败必须报错（不能悄悄回落自动解析，
    // 否则用户的显式选择会被一次瞬时 DB 错误静默丢弃）。
    let explicit_raw = crate::database::dao::settings::try_get_setting(&setting_key(tool_id))
        .map_err(|error| LocatorError {
            code: CLI_SETTING_UNAVAILABLE,
            message: diagnostic_detail(
                CLI_SETTING_UNAVAILABLE,
                format!("CLI_SETTING_UNAVAILABLE: 读取程序定位设置失败：{error}"),
            ),
        })?;
    let explicit = explicit_raw
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    let path_env = crate::linker::detector::effective_path();
    let opencode_env = std::env::var_os("OPENCODE_BINARY");
    let npm_bin_dir = npm_global_bin_dir();
    let input = LocatorInput {
        home: home.as_deref(),
        path_env: &path_env,
        explicit: explicit.as_deref(),
        opencode_binary_env: opencode_env.as_deref(),
        npm_bin_dir: npm_bin_dir.as_deref(),
    };
    resolve_program(tool_id, &input)
}

/// 生产解析的布尔摘要（移动端 installedTools / 新建会话工具门的数据源）：
/// 「通用新建会话是否可起」= 能解析出绝对入口。**唯一权威、不与旧 PATH 布尔
/// 做并集**——并集会让旧探测放行后执行器再按裸名二次搜索，正是本次要收口的
/// 漂移面；四家 unresolved 一律受控拒绝（非四家不进入白名单，不受影响）。
/// 版本/功能兼容不在此断言（未知版本不得据此宣称不兼容）。
pub fn is_tool_launchable(tool_id: &str) -> bool {
    resolve_tool_program(tool_id).is_ok()
}

/// `%APPDATA%\npm`（仅 Windows；绝对路径、无 `;`、不可 UTF-8 时忽略）。
fn npm_global_bin_dir() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("npm"))
}

/// 写入/清除桌面显式选择（非法路径拒绝且不落库）。
pub fn set_explicit_program(tool_id: &str, path: Option<&str>) -> Result<(), String> {
    if !LOCATOR_TOOLS.contains(&tool_id) {
        return Err(format!("CLI_UNSUPPORTED: 工具 {tool_id} 不支持程序定位"));
    }
    match path.map(str::trim).filter(|value| !value.is_empty()) {
        None => crate::database::dao::settings::try_delete_setting(&setting_key(tool_id))
            .map_err(|error| format!("CLI_SETTING_UNAVAILABLE: 清除程序定位设置失败：{error}")),
        Some(raw) => {
            // 先解析校验（显式来源），再落库——失败不写脏值
            let selected = PathBuf::from(raw);
            let input = LocatorInput {
                home: None,
                path_env: "",
                explicit: Some(selected.as_path()),
                opencode_binary_env: None,
                npm_bin_dir: None,
            };
            let resolved = resolve_program(tool_id, &input)
                .map_err(|error| format!("{}: {}", error.code, error.message))?;
            crate::database::dao::settings::try_set_setting(
                &setting_key(tool_id),
                &resolved.launch_entry.to_string_lossy(),
            )
            .map_err(|error| format!("CLI_SETTING_UNAVAILABLE: 保存程序定位设置失败：{error}"))
        }
    }
}

// ==== 有界版本探测（诊断信息；失败必须按未知处理） ====

/// 版本探测超时上限（秒）：与既有 approve.rs probe_cli_version 3s 先例对齐。
pub const VERSION_PROBE_TIMEOUT_SECS: u64 = 3;

/// 版本输出解析（纯函数）：首个含数字 token，剥 v/V 前缀后须以数字开头。
pub fn parse_version_output(first_line: &str) -> Option<String> {
    first_line
        .split_whitespace()
        .find(|token| token.chars().any(|c| c.is_ascii_digit()))
        .map(|token| token.trim_start_matches(['v', 'V']).to_string())
        .filter(|value| value.chars().next().is_some_and(|c| c.is_ascii_digit()))
}

/// 有界 `--version` 探测：启动失败/超时/非零退出/输出不可解析 → None。
/// 调用方展示「版本未知」，不得据此宣称未安装或版本错配。
pub fn probe_version(program: &Path) -> Option<String> {
    use std::time::{Duration, Instant};
    use wait_timeout::ChildExt;

    // 有界探测（**无读线程**）：子进程退出后，后代可能仍持着 stdout 写端，任何
    // 阻塞式 read_to_end 都会被永久钉住；线程方案只会把钉死点挪到线程里（每次
    // 刷新泄漏一个）。因此：
    //   1) 进程阶段：wait_timeout 总预算 [`VERSION_PROBE_TIMEOUT_SECS`]，超时杀+收尸；
    //   2) 读取阶段：只做**非阻塞可取消读**——Windows 用 PeekNamedPipe 先查可读
    //      字节数再只读这些字节；Unix 置 O_NONBLOCK 后读，WouldBlock 即让出；
    //   3) 总 deadline（1s）+ 64 KiB 上限：任一触达即停，超出按未知处理。
    // 任一环节失败/超时/不可解析 → None（未知），不得据此宣称不兼容。
    const MAX_BYTES: usize = 64 * 1024;
    const READ_DEADLINE: Duration = Duration::from_secs(1);
    const IDLE_POLL: Duration = Duration::from_millis(10);

    let mut child = std::process::Command::new(program)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let status =
        match child.wait_timeout(std::time::Duration::from_secs(VERSION_PROBE_TIMEOUT_SECS)) {
            Ok(Some(status)) => status,
            // 超时/等待失败：杀 + 收尸（防僵尸），按未知处理
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        };
    if !status.success() {
        return None;
    }
    let mut stdout = child.stdout.take()?;
    let deadline = Instant::now() + READ_DEADLINE;
    let mut raw: Vec<u8> = Vec::new();
    loop {
        if raw.len() >= MAX_BYTES || Instant::now() >= deadline {
            break;
        }
        match read_available_chunk(&mut stdout, MAX_BYTES - raw.len()) {
            Ok(ReadChunk::Data(bytes)) => raw.extend_from_slice(&bytes),
            Ok(ReadChunk::Eof) => break,
            Ok(ReadChunk::Idle) => {
                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(
                    IDLE_POLL.min(deadline.saturating_duration_since(Instant::now())),
                );
            }
            Err(_) => break,
        }
    }
    // 显式关闭读端（子进程已收尸；后代若仍持有写端也只影响它们自己）
    drop(stdout);
    let text = String::from_utf8_lossy(&raw);
    parse_version_output(text.lines().next().unwrap_or(""))
}

/// 非阻塞读结果（[`read_available_chunk`] 的唯一返回形态：三种都是**立即返回**）。
enum ReadChunk {
    /// 本轮读到了这些字节
    Data(Vec<u8>),
    /// 此刻没有可读数据（写端可能仍开着）——调用方按 deadline 决定是否再等
    Idle,
    /// 写端已全部关闭（EOF）或不可再读
    Eof,
}

/// Windows：PeekNamedPipe 查「当前可读字节数」，再只 ReadFile 这些字节——绝不
/// 阻塞在 hold 着写端的后代入上。Peek 失败（含 ERROR_BROKEN_PIPE）按 EOF 收口。
#[cfg(windows)]
fn read_available_chunk(
    pipe: &mut std::process::ChildStdout,
    max: usize,
) -> std::io::Result<ReadChunk> {
    use std::io::Read;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Pipes::PeekNamedPipe;

    let handle = HANDLE(pipe.as_raw_handle());
    let mut avail: u32 = 0;
    // SAFETY: handle 来自本进程持有的 ChildStdout（匿名管道读端），各指针参数
    // 要么为 null 要么指向本栈局部 u32；调用期间句柄不被关闭。
    let peek = unsafe {
        PeekNamedPipe(
            handle,
            None,
            0,
            None,
            Some(std::ptr::from_mut(&mut avail)),
            None,
        )
    };
    if peek.is_err() {
        return Ok(ReadChunk::Eof);
    }
    if avail == 0 {
        return Ok(ReadChunk::Idle);
    }
    let want = (avail as usize).min(max.max(1));
    let mut buf = vec![0u8; want];
    let n = pipe.read(&mut buf)?;
    buf.truncate(n);
    Ok(ReadChunk::Data(buf))
}

/// Unix：置 O_NONBLOCK 后读；WouldBlock = 本轮空闲，EOF/BrokenPipe = 结束。
/// 非阻塞标志幂等设置（fcntl 失败时按 EOF 收口，宁可未知不阻塞）。
#[cfg(unix)]
fn read_available_chunk(
    pipe: &mut std::process::ChildStdout,
    max: usize,
) -> std::io::Result<ReadChunk> {
    use std::io::Read;
    use std::os::unix::io::AsRawFd;

    let fd = pipe.as_raw_fd();
    // SAFETY: fd 属于本进程持有的 ChildStdout 读端；F_GETFL/F_SETFL 只改本 fd
    // 的状态标志，不触碰内存布局或所有权。
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags >= 0 {
        // SAFETY: 同上；O_NONBLOCK 为合法标志位，返回值忽略（失败时下面的 read
        // 可能阻塞——因此失败按 EOF 收口，见下）
        let set = unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
        if set < 0 {
            return Ok(ReadChunk::Eof);
        }
    } else {
        return Ok(ReadChunk::Eof);
    }
    let mut buf = vec![0u8; max.max(1)];
    match pipe.read(&mut buf) {
        Ok(0) => Ok(ReadChunk::Eof),
        Ok(n) => {
            buf.truncate(n);
            Ok(ReadChunk::Data(buf))
        }
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(ReadChunk::Idle),
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(ReadChunk::Eof),
        Err(_) => Ok(ReadChunk::Eof),
    }
}

/// 其它平台：无可靠的非阻塞管道取证手段 → 明确按 EOF（= 版本未知）收口，
/// 不做任何可能阻塞的读取。
#[cfg(not(any(windows, unix)))]
fn read_available_chunk(
    _pipe: &mut std::process::ChildStdout,
    _max: usize,
) -> std::io::Result<ReadChunk> {
    Ok(ReadChunk::Eof)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 平台可执行文件名：Windows 生产候选是 `.exe`（`candidate_names`），Unix
    /// 无扩展名。夹具必须与目标平台候选名一致，否则 Windows 上「PATH 命中」
    /// 类用例会因名字对不上而假阴性。
    fn exe_name(tool: &str) -> String {
        if cfg!(windows) {
            format!("{tool}.exe")
        } else {
            tool.to_string()
        }
    }

    /// PATH 串构造：分隔符交给标准库（Windows `;`、Unix `:`），不手写分号。
    fn joined_path(dirs: &[&Path]) -> String {
        std::env::join_paths(dirs.iter().map(|dir| dir.as_os_str()))
            .unwrap()
            .to_string_lossy()
            .to_string()
    }

    fn write_stub(dir: &Path, name: &str, _executable: bool) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, "stub").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if _executable { 0o755 } else { 0o644 };
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        path
    }

    fn input<'a>(
        home: &'a Path,
        path_env: &'a str,
        explicit: Option<&'a Path>,
    ) -> LocatorInput<'a> {
        LocatorInput {
            home: Some(home),
            path_env,
            explicit,
            opencode_binary_env: None,
            npm_bin_dir: None,
        }
    }

    #[test]
    fn explicit_absolute_wins_over_path() {
        let home = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        // 显式选择是用户指认的真实可执行体：Windows 需 .exe 后缀，名字与
        // 候选名（claude）解耦。
        let chosen = write_stub(bin.path(), &exe_name("my-claude"), true);
        let path_dir = tempfile::tempdir().unwrap();
        write_stub(path_dir.path(), &exe_name("claude"), true);
        let path_env = joined_path(&[path_dir.path()]);
        let resolved =
            resolve_program("claude", &input(home.path(), &path_env, Some(&chosen))).unwrap();
        assert_eq!(resolved.launch_entry, chosen);
        assert_eq!(resolved.source, ProgramSource::ExplicitSetting);
    }

    #[test]
    fn explicit_relative_is_rejected_without_fallback() {
        let home = tempfile::tempdir().unwrap();
        let path_dir = tempfile::tempdir().unwrap();
        write_stub(path_dir.path(), &exe_name("claude"), true);
        let path_env = joined_path(&[path_dir.path()]);
        let err = resolve_program(
            "claude",
            &input(home.path(), &path_env, Some(Path::new("relative/claude"))),
        )
        .unwrap_err();
        assert_eq!(err.code, CLI_OVERRIDE_INVALID);
        assert!(err.message.contains("绝对路径"), "{}", err.message);
    }

    #[test]
    fn explicit_missing_is_rejected_without_fallback() {
        let home = tempfile::tempdir().unwrap();
        let path_dir = tempfile::tempdir().unwrap();
        write_stub(path_dir.path(), &exe_name("claude"), true);
        let path_env = joined_path(&[path_dir.path()]);
        let missing = home.path().join("nope").join(exe_name("claude"));
        let err =
            resolve_program("claude", &input(home.path(), &path_env, Some(&missing))).unwrap_err();
        assert_eq!(err.code, CLI_NOT_EXECUTABLE);
        assert!(err.message.contains("不回落") || err.message.contains("不可执行"));
    }

    #[test]
    fn path_scan_hits_first_dir_and_no_cwd_lookup() {
        let home = tempfile::tempdir().unwrap();
        let d1 = tempfile::tempdir().unwrap();
        let d2 = tempfile::tempdir().unwrap();
        let hit = write_stub(d1.path(), &exe_name("codex"), true);
        write_stub(d2.path(), &exe_name("codex"), true);
        let path_env = joined_path(&[d1.path(), d2.path()]);
        let resolved = resolve_program("codex", &input(home.path(), &path_env, None)).unwrap();
        assert_eq!(resolved.launch_entry, hit);
        assert_eq!(resolved.source, ProgramSource::Path);
    }

    #[test]
    fn opencode_canonical_beats_env_and_path() {
        let home = tempfile::tempdir().unwrap();
        let canonical = write_stub(
            &home.path().join(".opencode").join("bin"),
            &exe_name("opencode"),
            true,
        );
        let env_dir = tempfile::tempdir().unwrap();
        let env_bin = write_stub(env_dir.path(), &exe_name("env-opencode"), true);
        let path_dir = tempfile::tempdir().unwrap();
        write_stub(path_dir.path(), &exe_name("opencode"), true);
        let path_env = joined_path(&[path_dir.path()]);
        let mut i = input(home.path(), &path_env, None);
        i.opencode_binary_env = Some(env_bin.as_os_str());
        let resolved = resolve_program("opencode", &i).unwrap();
        assert_eq!(resolved.launch_entry, canonical);
    }

    #[test]
    fn opencode_env_after_canonical_missing() {
        let home = tempfile::tempdir().unwrap();
        let env_dir = tempfile::tempdir().unwrap();
        let env_bin = write_stub(env_dir.path(), &exe_name("env-opencode"), true);
        let path_dir = tempfile::tempdir().unwrap();
        write_stub(path_dir.path(), &exe_name("opencode"), true);
        let path_env = joined_path(&[path_dir.path()]);
        let mut i = input(home.path(), &path_env, None);
        i.opencode_binary_env = Some(env_bin.as_os_str());
        let resolved = resolve_program("opencode", &i).unwrap();
        assert_eq!(resolved.launch_entry, env_bin);
        assert_eq!(resolved.source, ProgramSource::OpencodeBinaryEnv);
    }

    #[test]
    fn opencode_rejects_cmd_wrapper_explicitly() {
        if !cfg!(windows) {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let npm = tempfile::tempdir().unwrap();
        let shim = write_stub(npm.path(), "opencode.cmd", true);
        let err = resolve_program("opencode", &input(home.path(), "", Some(&shim))).unwrap_err();
        assert_eq!(err.code, CLI_OVERRIDE_INVALID);
        assert!(err.message.contains("opencode.exe"), "{}", err.message);
    }

    #[test]
    fn opencode_cmd_with_npm_layout_resolves_real_exe() {
        if !cfg!(windows) {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let npm = tempfile::tempdir().unwrap();
        let shim = write_stub(npm.path(), "opencode.cmd", true);
        let exe = write_stub(
            &npm.path().join("node_modules/@opencode/cli/bin"),
            "opencode.exe",
            true,
        );
        let resolved = resolve_program("opencode", &input(home.path(), "", Some(&shim))).unwrap();
        assert_eq!(resolved.launch_entry, exe);
        assert!(!resolved.wrapper);
    }

    #[test]
    fn claude_wrapper_accepted_on_windows() {
        if !cfg!(windows) {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let npm = tempfile::tempdir().unwrap();
        let shim = write_stub(npm.path(), "claude.cmd", true);
        let resolved = resolve_program("claude", &input(home.path(), "", Some(&shim))).unwrap();
        assert_eq!(resolved.launch_entry, shim);
        assert!(resolved.wrapper);
    }

    #[test]
    fn unsafe_path_char_is_rejected() {
        if cfg!(windows) {
            let home = tempfile::tempdir().unwrap();
            let dir = tempfile::tempdir().unwrap();
            let weird = write_stub(dir.path(), "claude%.cmd", true);
            let err = resolve_program("claude", &input(home.path(), "", Some(&weird))).unwrap_err();
            assert_eq!(err.code, CLI_OVERRIDE_INVALID);
            assert!(err.message.contains('%'));
        }
    }

    #[test]
    fn version_parse_strips_v_prefix() {
        assert_eq!(
            parse_version_output("opencode v2.4.3").as_deref(),
            Some("2.4.3")
        );
        assert_eq!(
            parse_version_output("claude 2.1.251").as_deref(),
            Some("2.1.251")
        );
        assert_eq!(parse_version_output("dev"), None);
        assert_eq!(parse_version_output(""), None);
    }
}
