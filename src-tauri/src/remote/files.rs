// 文件安全读取与路径提取（M3 Task 8，C2 后端）
//
// 两条职责：
// - `extract_file_paths`：从会话消息流（复用 content::read_session_messages，八工具
//   统一出口）的 tool-call 条目里提取涉及的文件路径——**泛化实现，不做 per-tool
//   提取器**（控制者裁决 2026-09-15）：递归走 toolArgs JSON 树，收集
//   file_path / path / filename / abs_path（+ Task 9 实测补键 filePath / file，
//   证据见 task-9-report.md）键下的字符串值（须含路径分隔符或 `.扩展名` 才算
//   路径候选），去重保序。对八工具统一生效；各工具真实 toolArgs 形态由
//   extract_chain_* 系列 fixture 测试锁定。
// - `read_file_safe`：文件预览的安全读取内核——canonicalize（含 macOS firmlink
//   前缀折叠）后按敏感目录黑名单拒凭据，只读、统一 20 MiB 内容上限、按扩展名给 MIME。
//   注意：2026-09-18 起**全盘放开**——不再限定会话 cwd（越界拒绝已退役），
//   路径级防线只剩主目录内的敏感黑名单。
//
// Windows 注意：`canonicalize` 返回带 `\\?\`（及 `\\?\UNC\`）前缀的 verbatim 路径，
// 与字面 cwd 直接 starts_with 会因前缀不匹配误判越界——比较前统一剥前缀、统一
// 分隔符；Windows 文件系统大小写不敏感，语义分支下整体转小写（linker::detector
// 的 strip_verbatim_prefix / path_starts_with_ci 同款口径，因彼处私有且属 linker
// 域，此处以内聚小助手复刻，见 path_within_semantics）。
//
// 测试约束（宪法级）：一律 tempdir，绝不触真实 ~/.zcode ~/.claude 等数据目录；
// Windows 语义分支以 `windows: bool` 参数注入，darwin 上也可全分支测试。

use crate::file_identity::{file_identity_key, normalize_key};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::content::SessionMessage;

/// Kimi 计划审批的允许根 = **当前绑定会话自己**的 `agents/main/plans/`（严格小于
/// 整个 `.kimi-code` 数据根）。sessionId → sessionDir 复用 content 层同款索引解析与
/// 越界口径（只允许落在 `sessions/` 之下）；任一步失败 → `None` ⇒ 只读不签发。
#[cfg(target_os = "macos")]
/// Kimi **sessions 数据根**（与 `kimi_session_plans_root` 同一推导链）。
/// 用于「任何落在 sessions 数据区内的路径都只能属于本会话」这条强制边界：
/// 项目目录恰好包含 sessions 根时，project OR 分支不得放行别的会话 plans。
fn kimi_sessions_data_root(home: Option<&str>) -> Option<PathBuf> {
    use crate::monitor::kimi_parser::{
        parse_session_index, resolve_data_root, resolve_session_dir,
    };
    let home = Path::new(home?);
    let (_, kimi_env) = super::content::read_env_homes();
    let root = resolve_data_root(kimi_env.as_deref(), home)?;
    // 触发一次索引解析，确保 root 结构可用（与 plans 根推导同源判据）。
    let _ = parse_session_index(&root);
    let _ = resolve_session_dir;
    Some(if let Ok(rest) = root.sessions.strip_prefix("/var") {
        Path::new("/private/var").join(rest)
    } else if let Ok(rest) = root.sessions.strip_prefix("/tmp") {
        Path::new("/private/tmp").join(rest)
    } else {
        root.sessions.clone()
    })
}

#[cfg(target_os = "macos")]
fn kimi_session_plans_root(home: Option<&str>, session_id: &str) -> Option<PathBuf> {
    use crate::monitor::kimi_parser::{
        parse_session_index, resolve_data_root, resolve_session_dir,
    };
    let home = Path::new(home?);
    // env 单一归口：与 content::read_session_messages 的 Kimi 数据根判定同源，
    // 禁止在本处复制 std::env::var 逻辑（测试路径零真实数据目录接触）。
    let (_, kimi_env) = super::content::read_env_homes();
    let root = resolve_data_root(kimi_env.as_deref(), home)?;
    let entry = parse_session_index(&root)
        .into_iter()
        .find(|entry| entry.session_id == session_id)?;
    let session_dir = resolve_session_dir(&root, &entry.session_dir);
    if !session_dir.starts_with(&root.sessions) {
        return None;
    }
    let plans = session_dir.join("agents").join("main").join("plans");
    Some(if let Ok(rest) = plans.strip_prefix("/var") {
        Path::new("/private/var").join(rest)
    } else if let Ok(rest) = plans.strip_prefix("/tmp") {
        Path::new("/private/tmp").join(rest)
    } else {
        plans
    })
}

/// 计划审批只绑定受信目录中的普通文件，逐级拒绝符号链接。
/// 计划文件路径的**词法规范化与允许域校验**（哈希与屏面/消息路径对齐共用同一口径）。
/// `session_id`：Kimi 会话级计划根推导所需；其他工具忽略。
#[cfg(target_os = "macos")]
pub(crate) fn resolve_plan_file_path(
    tool: &str,
    cwd: &str,
    path: &str,
    home: Option<&str>,
    session_id: Option<&str>,
) -> Result<PathBuf, String> {
    use std::path::Component;
    fn clean(path: &Path) -> bool {
        path.components().all(|part| match part {
            Component::RootDir | Component::CurDir => true,
            Component::Normal(name) => {
                let name = name.to_string_lossy().to_ascii_lowercase();
                name != ".tuvis" && !name.starts_with("tuvis.db")
            }
            _ => false,
        })
    }
    fn collapse_system_alias(path: &Path) -> PathBuf {
        if let Ok(rest) = path.strip_prefix("/var") {
            Path::new("/private/var").join(rest)
        } else if let Ok(rest) = path.strip_prefix("/tmp") {
            Path::new("/private/tmp").join(rest)
        } else {
            path.to_path_buf()
        }
    }
    let raw = Path::new(path);
    let project = collapse_system_alias(Path::new(cwd));
    if path.is_empty()
        || path.ends_with('/')
        || path.ends_with("/.")
        || !project.is_absolute()
        || !clean(&project)
        || !clean(raw)
    {
        return Err("invalid plan path".into());
    }
    let expanded = if let Ok(relative) = raw.strip_prefix("~") {
        Path::new(home.ok_or("home unavailable")?).join(relative)
    } else if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        project.join(raw)
    };
    let expanded = collapse_system_alias(&expanded);
    if !expanded.is_absolute() || !clean(&expanded) {
        return Err("invalid plan path".into());
    }
    let tool_root = home.and_then(|home| match tool {
        "claude" => Some(collapse_system_alias(
            &Path::new(home).join(".claude/plans"),
        )),
        "codex" => Some(collapse_system_alias(&Path::new(home).join(".codex/plans"))),
        // 只放行当前会话自己的 plans 目录；无会话上下文/未建索引 ⇒ 不放行。
        "kimi" => session_id.and_then(|sid| kimi_session_plans_root(Some(home), sid)),
        _ => None,
    });
    // **Kimi sessions 数据区强制边界**（P1，实际目录身份 + 无跟链逐级验证）：
    // 数据根可能经 symlink 指向项目内（KIMI_CODE_HOME 为项目内真实数据根的链接），
    // 此时候选 B 的真实路径不 starts_with 字面 sessions_root，仅靠字面比较会被
    // cwd 分支放行。因此：
    // 1) 用**实际目录身份**（canonical）判断候选是否处于数据区；
    // 2) 处于数据区 → 候选必须字面位于本会话 plans 之下，且**逐级 nofollow**
    //    （任一级 symlink 即拒绝；firmlink 不是 symlink 不受影响）；
    // 3) 数据根/本会话 plans 根不可求或不可证明 → 一律拒绝。
    if tool == "kimi" {
        fn no_symlink_chain(root: &Path, candidate: &Path) -> bool {
            let Ok(rel) = candidate.strip_prefix(root) else {
                return false;
            };
            if rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return false;
            }
            let mut cur = root.to_path_buf();
            for part in rel.components() {
                cur.push(part);
                match std::fs::symlink_metadata(&cur) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return false;
                        }
                    }
                    Err(_) => return cur == candidate,
                }
            }
            true
        }
        let Some(sessions_root) = kimi_sessions_data_root(home) else {
            return Err("plan outside allowed roots".into());
        };
        let Some(own_root) = tool_root.as_ref() else {
            return Err("plan outside allowed roots".into());
        };
        // 实际目录身份（失败 → 无法证明 → 拒绝）。
        let (Ok(canon_sessions), Ok(canon_expanded)) = (
            std::fs::canonicalize(&sessions_root),
            std::fs::canonicalize(&expanded),
        ) else {
            return Err("plan outside allowed roots".into());
        };
        // **APFS firmlink 别名**（P1）：`/System/Volumes/Data/Users/...` 与
        // `/Users/...` 指向同一目录，但 canonical 字符串不同——纯字符串前缀会把
        // 「实际在数据区内」的候选判成区外，从而落到 project 分支被放行。用
        // **祖先目录的 (dev, inode) 链**判数据区：候选的某个祖先与数据根是同一
        // inode 即视为在数据区内。任何一步无法 stat → 无法证明 → 拒绝。
        #[cfg(unix)]
        let inode_inside = {
            use std::os::unix::fs::MetadataExt;
            let identity = |p: &Path| -> Option<(u64, u64)> {
                std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()))
            };
            let Some(root_id) = identity(&sessions_root) else {
                return Err("plan outside allowed roots".into());
            };
            let mut cur = expanded.parent();
            let mut matched = false;
            let mut proven_outside = false;
            while let Some(dir) = cur {
                match identity(dir) {
                    Some(id) if id == root_id => {
                        matched = true;
                        break;
                    }
                    Some(_) => {}
                    None => {
                        // 祖先不可取证 = 无法证明不在数据区 → 拒绝。
                        proven_outside = false;
                        break;
                    }
                }
                proven_outside = dir.parent().is_none();
                cur = dir.parent();
            }
            if !matched && !proven_outside {
                return Err("plan outside allowed roots".into());
            }
            matched
        };
        #[cfg(not(unix))]
        let inode_inside = false;
        if canon_expanded.starts_with(&canon_sessions) || inode_inside {
            // 在数据区内：必须字面属本会话 plans 且全链无 symlink。
            if !expanded.starts_with(own_root) || !no_symlink_chain(own_root, &expanded) {
                return Err("plan outside allowed roots".into());
            }
        } else if expanded.starts_with(own_root) {
            // 不在数据区但声明属本会话 plans（plans 根可能是个 symlink 目录）：
            // 逐级 nofollow 验证，任何 symlink 级都不放行。
            if !no_symlink_chain(own_root, &expanded) {
                return Err("plan outside allowed roots".into());
            }
        }
    }
    if !expanded.starts_with(&project)
        && !tool_root
            .as_ref()
            .is_some_and(|root| clean(root) && expanded.starts_with(root))
    {
        return Err("plan outside allowed roots".into());
    }
    if !expanded
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "md" | "markdown" | "txt"))
    {
        return Err("invalid plan extension".into());
    }
    Ok(expanded)
}

/// 计划文件的**单次受限读**：产出同一份字节的 UTF-8 正文与 SHA-256 摘要，供
/// 「展示正文」与「令牌绑定」共用——禁止两次读之间磁盘改写造成「A 正文 + B 哈希」
/// 混合对（Critical 2）。安全链保持 openat 逐级 O_NOFOLLOW、末段 O_NONBLOCK、
/// nlink==1、读前后 len/mtime/ctime 复核、2 MiB 上限不变；UTF-8 不合法 ⇒ Err（只读）。
#[cfg(target_os = "macos")]
pub(crate) fn read_and_hash_plan_file_bounded(
    tool: &str,
    cwd: &str,
    path: &str,
    home: Option<&str>,
    session_id: Option<&str>,
) -> Result<(String, [u8; 32]), String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::path::Component;

    const LIMIT: u64 = 2 * 1024 * 1024;
    let expanded = resolve_plan_file_path(tool, cwd, path, home, session_id)?;
    let root = std::ffi::CString::new("/").map_err(|_| "invalid root")?;
    // SAFETY: CString 以 NUL 结尾；成功的描述符立即交由 OwnedFd 管理。
    let fd = unsafe {
        libc::open(
            root.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err("cannot open root".into());
    }
    let mut current = unsafe { OwnedFd::from_raw_fd(fd) };
    let parts = expanded
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect::<Vec<_>>();
    if parts.is_empty() {
        return Err("empty plan path".into());
    }
    for (index, part) in parts.iter().enumerate() {
        let name = std::ffi::CString::new(part.as_bytes()).map_err(|_| "invalid path")?;
        let flags = libc::O_RDONLY
            | libc::O_CLOEXEC
            | libc::O_NOFOLLOW
            | if index + 1 == parts.len() {
                libc::O_NONBLOCK
            } else {
                libc::O_DIRECTORY
            };
        // SAFETY: 当前目录描述符有效，name 在调用期间有效；新描述符被 OwnedFd 接管。
        let fd = unsafe { libc::openat(current.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err("cannot safely open plan".into());
        }
        current = unsafe { OwnedFd::from_raw_fd(fd) };
    }
    let file = std::fs::File::from(current);
    let metadata = file.metadata().map_err(|_| "cannot inspect plan")?;
    if !metadata.is_file() || metadata.nlink() != 1 || metadata.len() > LIMIT {
        return Err("invalid plan file".into());
    }
    let mut reader = (&file).take(LIMIT + 1);
    let mut hasher = Sha256::new();
    let mut bytes = Vec::new();
    let mut total = 0u64;
    let mut buffer = [0u8; 8192];
    loop {
        let n = reader.read(&mut buffer).map_err(|_| "cannot read plan")?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > LIMIT {
            return Err("plan too large".into());
        }
        hasher.update(&buffer[..n]);
        bytes.extend_from_slice(&buffer[..n]);
    }
    let after = file.metadata().map_err(|_| "cannot inspect plan")?;
    if metadata.len() != after.len()
        || metadata.mtime() != after.mtime()
        || metadata.mtime_nsec() != after.mtime_nsec()
        || metadata.ctime() != after.ctime()
        || metadata.ctime_nsec() != after.ctime_nsec()
        || after.nlink() != 1
    {
        return Err("plan changed during read".into());
    }
    let content = String::from_utf8(bytes).map_err(|_| "invalid plan utf8")?;
    Ok((content, hasher.finalize().into()))
}

/// 仅摘要的薄壳（files.rs 单元用例沿用既有调用口径）。
#[cfg(all(target_os = "macos", test))]
pub(crate) fn hash_plan_file_bounded(
    tool: &str,
    cwd: &str,
    path: &str,
    home: Option<&str>,
) -> Result<[u8; 32], String> {
    read_and_hash_plan_file_bounded(tool, cwd, path, home, None).map(|(_, hash)| hash)
}

/// 文件路径源函数形态（RemoteState 注入缝的类型别名，生产 = extract_file_paths）
pub type PathSourceFn = dyn Fn(&str, &str, usize) -> (Vec<FileEntry>, bool) + Send + Sync;

/// 可预览文本与图片共用的单文件内容上限：20 MiB。
const MAX_PREVIEW_BYTES: u64 = 20 * 1024 * 1024;
/// 受保护数据根来源；读取失败不能退化为空集合。
pub type ProtectedFileRoots =
    std::sync::Arc<dyn Fn() -> Result<Vec<PathBuf>, String> + Send + Sync>;

/// 递归收集的参数键集合（小写精确匹配）。基础四键 `file_path`/`path`/`filename`/
/// `abs_path` 为控制者裁决；Task 9 按各工具真实 toolArgs 形态探测补两键（证据见
/// task-9-report.md）：`filePath` 驼峰——OpenCode 官方工具 schema（edit/write/read，
/// 本机库无 tool part 样本，文档级证据）；`file`——Kimi 旧版 Read 参数（本机
/// wire.jsonl 实测 3 例绝对路径）。键名单对八工具统一生效，不做 per-tool 分支；
/// 误收风险由 is_path_candidate 候选判定（URL/纯词/换行排除）兜底
const PATH_KEYS: &[&str] = &[
    "file_path",
    "path",
    "filename",
    "abs_path",
    "filePath",
    "file",
];
/// 单个路径候选的长度上限（超长串不是可预览文件，纯防御）
const MAX_PATH_LEN: usize = 4096;

/// 「会话产物」上墙扩展名白名单（2026-10-13 用户裁决：可预览优先）。口径 =
/// mime 表已知扩展（含并入 md 臂的 markdown）+ 补注册 html/htm + 纯文本回落类
/// （txt/log/csv/tsv/xml——mime 表未注册、回落 text/plain，前端仍按纯文本预览）；
/// pdf/xlsx/docx 等二进制交换格式暂不上墙，列为后续可选。仅作用于会话产物池；
/// 工具触达条目不做类型过滤（两表一致性由 tests 内漂移锁守护）
const ARTIFACT_EXT_ALLOWLIST: &[&str] = &[
    "md", "markdown", "txt", "log", "json", "csv", "tsv", "yaml", "yml", "toml", "xml", "html",
    "htm", "rs", "ts", "tsx", "js", "mjs", "cjs", "jsx", "py", "go", "java", "c", "h", "cpp", "cc",
    "hpp", "css", "sh", "png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "ico", "tif", "tiff",
];

/// 产物候选的扩展名白名单判定（纯函数）：末段扩展名（大小写不敏感）命中即放行。
/// URL 自带排除（与 [`is_path_candidate`] 的 `://` 判据同款——白名单是第二道闸，
/// 不依赖调用方先过滤；否则 `https://x.com/a.md` 会因末段 `a.md` 命中而误放行）
fn artifact_ext_allowed(path: &str) -> bool {
    if path.contains("://") {
        return false;
    }
    match last_segment_ext(path) {
        Some((_, ext)) => ARTIFACT_EXT_ALLOWLIST.contains(&ext.to_ascii_lowercase().as_str()),
        None => false,
    }
}

// ============================================================
// 安全读取（read_file_safe）
// ============================================================

/// macOS APFS 数据卷 firmlink 前缀折叠：`/System/Volumes/Data/Users/x` 与
/// `/Users/x` 是同一 inode 的两个字面形态，而 `canonicalize` **不解析 firmlink**
/// （firmlink 非 symlink）——不折叠会被误判为「主目录外」而整段跳过黑名单
/// （2026-09-18 复核实锤：该别名可读 `~/.ssh/known_hosts`，194 字节泄露）。
/// 纯函数、平台中立（非 macOS 上该前缀不出现，调用为恒等变换）。
fn fold_data_volume_alias(p: &Path) -> PathBuf {
    const PREFIX: &str = "/System/Volumes/Data/";
    let s = p.to_string_lossy();
    match s.strip_prefix(PREFIX) {
        Some(rest) => PathBuf::from(format!("/{rest}")),
        None if s == "/System/Volumes/Data" => PathBuf::from("/"),
        None => p.to_path_buf(),
    }
}

/// 会话创建使用的目录段名单。文件预览按 D22 执行。
pub(crate) const SENSITIVE_DIRS: &[&str] = &[
    ".ssh",
    ".aws",
    ".gnupg",
    ".tuvis",
    ".claude",
    ".codex",
    ".kimi-code",
    ".zcode",
    ".dsh",
    ".config",
    ".docker",
    ".kube",
    ".npmrc",
    ".netrc",
    ".git-credentials",
    "AppData", // Windows 应用数据（含浏览器 profile / 凭据库）
    "Library", // macOS 应用支持与凭据（~/Library/Keychains）
               // 黑名单仅作用于**用户主目录范围内**（凭据高价值区）；主目录之外不设
               // 路径级防线（M5 P2-a 全盘放开——系统目录本就低敏，且全路径黑名单会
               // 误伤 AppData 下的临时文件）
];

/// **主目录之外的凭据根**（常见工具数据目录的绝对落点，按段序列匹配）。
///
/// 原规则只在主目录内生效，所以用户把 DSH/Tuvis 数据根放到别的盘（如
/// `D:\tuvis-data`、`/Volumes/x/.dsh`）时，那里的密钥与会话数据对预览**全开**。
/// 裁决要求「定位实际敏感根」——这里按**相对路径的连续段序列**匹配，因而既能
/// 接住任意前缀下的 `.dsh`、`.tuvis`，又不会因为路径绝对形态不同而漏。
///
/// 仍然放行的是普通文件（桌面/下载/临时目录）：它们不含这些段序列。
fn has_credential_root_segment(child: &Path, windows: bool) -> bool {
    const CREDENTIAL_ROOTS: &[&str] = &[
        ".dsh", ".tuvis", ".ssh", ".aws", ".gnupg", ".kube", ".docker",
    ];
    let text = child.to_string_lossy();
    let normalized = if windows {
        text.replace('\\', "/").to_ascii_lowercase()
    } else {
        text.replace('\\', "/")
    };
    let segments: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();
    segments.iter().any(|segment| {
        CREDENTIAL_ROOTS.iter().any(|root| {
            if windows {
                segment.eq_ignore_ascii_case(root)
            } else {
                *segment == *root
            }
        })
    })
}

/// 预览拒绝原因（M5 P2-a：403 细分——原因仅暴露给已过闸设备，便于用户自助排障；
/// 原设计「一律空体 403 防探测」随边界放开退役：PIN + cookie 已是门槛，原因文案
/// 对已认证用户是排障信息而非预言机）
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileRejectReason {
    /// 命中敏感目录黑名单（基准可用时仅主目录内路径参与判定；基准不可用时
    /// 退化为全段匹配——见 `read_file_safe` 的 fail-closed 分支）
    Sensitive,
    /// 超过预览大小上限
    TooLarge,
    /// 路径不存在或为空
    NotFound,
    /// 非常规文件（目录等）
    NotFile,
    /// OS 权限不足（T09 Minor：不得与「不存在」共用 NotFound——两者对用户是不同
    /// 事实：缺文件是路径问题，权限是账户/ACL 问题；混报会让用户去错方向排查）
    PermissionDenied,
    /// 其它读取失败
    Io,
}

impl From<std::io::Error> for FileRejectReason {
    fn from(error: std::io::Error) -> Self {
        match error.kind() {
            std::io::ErrorKind::NotFound => Self::NotFound,
            std::io::ErrorKind::PermissionDenied => Self::PermissionDenied,
            _ => Self::Io,
        }
    }
}

impl FileRejectReason {
    /// 日志用中文明细（reason 字段本身走 snake_case 序列化）
    pub fn message(&self) -> String {
        match self {
            FileRejectReason::Sensitive => "路径命中敏感目录黑名单，不可预览".into(),
            FileRejectReason::TooLarge => "文件超过预览上限（每个文件 20 MiB）".into(),
            FileRejectReason::NotFound => "文件不存在或路径不可解析".into(),
            FileRejectReason::NotFile => "目标不是常规文件".into(),
            FileRejectReason::PermissionDenied => "无权限读取该文件（系统权限不足）".into(),
            FileRejectReason::Io => "文件读取失败".into(),
        }
    }
}

/// 路径/文件系统错误 → 对外拒绝原因（T09 Minor）：按错误类型保留「缺文件 /
/// 权限不足 / 读取失败」三类事实，不再把所有 canonicalize/metadata 错误都映射成
/// NotFound。只改分类，不新增路径准入政策（D22 的全盘只读语义不变）。
fn fs_error_reason(error: &std::io::Error) -> FileRejectReason {
    match error.kind() {
        std::io::ErrorKind::NotFound => FileRejectReason::NotFound,
        std::io::ErrorKind::PermissionDenied => FileRejectReason::PermissionDenied,
        _ => FileRejectReason::Io,
    }
}

/// 安全读取文件（全盘语义）：任意路径可读，仅两道约束——① 只读；② 统一 20 MiB
/// 内容上限。目录级准入（主目录内敏感黑名单 + 产物子路径豁免 + 基准缺失
/// fail-closed 凭据段）已按 2026-11-12 note §三（宪法 D22）**整体取消**：信任
/// 边界统一回到已授权总闸门（PIN + 设备 cookie），读取以 OS 实际权限为准，
/// 不再伪报目录策略拒绝；`SENSITIVE_DIRS` 仍由 `inject/create_path.rs` 的
/// 创建域判定引用（读侧引用已解除，原表值保留）。
/// 返回 (字节, mime)；拒绝一律 Err(FileRejectReason)（file 端点统一 403 并把
/// reason 序列化进响应体）。`path` 支持绝对路径与相对路径（相对者按会话 cwd
/// 解析——部分工具 toolArgs 记录项目内相对路径）。
///
/// `home` 参数保留仅为调用方签名稳定（预览链已不再消费）。
pub fn read_file_safe(
    session_cwd: &str,
    path: &str,
    home: Option<&str>,
) -> Result<(Vec<u8>, String), FileRejectReason> {
    read_file_safe_with_roots(session_cwd, path, home, &[])
}

#[cfg(all(unix, feature = "dsh-test-probes"))]
type FileReadHook = std::sync::Arc<dyn Fn(&str, &Path) + Send + Sync>;

#[cfg(all(unix, feature = "dsh-test-probes"))]
static FILE_READ_HOOK: std::sync::OnceLock<FileReadHook> = std::sync::OnceLock::new();

#[cfg(all(unix, feature = "dsh-test-probes"))]
#[doc(hidden)]
pub fn install_file_read_hook_for_test(hook: FileReadHook) -> Result<(), FileReadHook> {
    FILE_READ_HOOK.set(hook)
}

pub(super) fn protected_attachment_metadata_path(path: &Path, roots: &[PathBuf]) -> bool {
    let path = fold_data_volume_alias(path);
    has_credential_root_segment(&path, cfg!(windows))
        || roots.iter().any(|root| {
            !root.is_absolute()
                || path_within(&path, &fold_data_volume_alias(root))
                || match root.canonicalize() {
                    Ok(root) => path_within(&path, &fold_data_volume_alias(&root)),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        !matches!(std::fs::symlink_metadata(root), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
                    }
                    Err(_) => true,
                }
        })
}

/// 预览授权精确读取：不解引用目标路径（exact），逐级 O_NOFOLLOW 且拒绝多硬链接（nlink!=1）。
pub(crate) fn read_file_exact_preview(
    path: &Path,
    home: Option<&str>,
) -> Result<(Vec<u8>, String), FileRejectReason> {
    let s = path.to_str().ok_or(FileRejectReason::PermissionDenied)?;
    // exact=false 在 read_file_at 中走 canonicalize（父目录已在上层解析），保留暂存区路径与 inode 双保护；
    // 读取后仍额外做 nlink 与句柄检查。
    let out = read_file_at("", s, true, home, None)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if std::fs::metadata(s).map(|m| m.nlink()).unwrap_or(2) != 1 {
            return Err(FileRejectReason::PermissionDenied);
        }
    }
    Ok(out)
}

pub fn read_file_safe_with_roots(
    session_cwd: &str,
    path: &str,
    home: Option<&str>,
    _protected_roots: &[PathBuf],
) -> Result<(Vec<u8>, String), FileRejectReason> {
    read_file_at(session_cwd, path, false, home, None)
}

/// 候选 `/file` 专用入口：必须显式提供已验证的候选授权范围与批准会话，
/// 并随同实际打开句柄核验；日用预览请调用 `read_file_safe_with_roots`。
pub fn read_file_safe_candidate(
    session_cwd: &str,
    path: &str,
    home: Option<&str>,
    _protected_roots: &[PathBuf],
    scope: &super::candidate_read_scope::CandidateReadScope,
    session_id: &str,
) -> Result<(Vec<u8>, String), FileRejectReason> {
    if !scope.allows("codex", session_id) {
        return Err(FileRejectReason::PermissionDenied);
    }
    #[cfg(not(unix))]
    {
        let _ = (session_cwd, path, home);
        Err(FileRejectReason::PermissionDenied)
    }
    #[cfg(unix)]
    read_file_at(session_cwd, path, false, home, Some((scope, session_id)))
}

#[cfg(unix)]
pub(super) fn open_verified_dir_identity(path: &Path) -> Result<(PathBuf, u64, u64), String> {
    use std::os::unix::fs::MetadataExt as _;
    let canon = path.canonicalize().map_err(|e| {
        format!(
            "CANDIDATE_READ_SCOPE_INVALID: 目录不可解析 {}: {e}",
            path.display()
        )
    })?;
    let components = snapshot_file_components(&canon).map_err(|e| {
        format!(
            "CANDIDATE_READ_SCOPE_INVALID: 目录组件快照失败 {}: {}",
            canon.display(),
            e.message()
        )
    })?;
    let opened = open_verified_components(&components).map_err(|e| {
        format!(
            "CANDIDATE_READ_SCOPE_INVALID: 目录受控打开失败 {}: {}",
            canon.display(),
            e.message()
        )
    })?;
    let meta = opened.metadata().map_err(|e| {
        format!(
            "CANDIDATE_READ_SCOPE_INVALID: 读取目录身份失败 {}: {e}",
            canon.display()
        )
    })?;
    if !meta.is_dir() {
        return Err(format!(
            "CANDIDATE_READ_SCOPE_INVALID: 路径不是目录: {}",
            canon.display()
        ));
    }
    Ok((canon, meta.dev(), meta.ino()))
}

#[cfg(all(target_os = "macos", debug_assertions))]
pub(super) fn read_fixture_file(path: &str) -> Result<(Vec<u8>, String), FileRejectReason> {
    read_file_at("", path, true, None, None)
}

#[cfg(target_os = "macos")]
fn is_tuvis_codex_staging_path(canon: &Path, home: Option<&str>) -> bool {
    let Some(home) = home else {
        return false;
    };
    let staging = Path::new(home).join(".tuvis").join("codex-staging");
    let folded_canon = fold_data_volume_alias(canon);
    if path_within(&folded_canon, &fold_data_volume_alias(&staging)) {
        return true;
    }
    if let Ok(canon_staging) = staging.canonicalize() {
        if path_within(&folded_canon, &fold_data_volume_alias(&canon_staging)) {
            return true;
        }
    }
    false
}

fn read_file_at(
    session_cwd: &str,
    path: &str,
    exact: bool,
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))] home: Option<&str>,
    #[cfg_attr(not(unix), allow(unused_variables))] candidate: Option<(
        &super::candidate_read_scope::CandidateReadScope,
        &str,
    )>,
) -> Result<(Vec<u8>, String), FileRejectReason> {
    if path.trim().is_empty() {
        return Err(FileRejectReason::NotFound);
    }
    #[cfg(not(unix))]
    if candidate.is_some() {
        return Err(FileRejectReason::PermissionDenied);
    }
    // 候选模式：批准根固定身份与会话绑定项目目录必须在路径解析前就绪；
    // 未绑定或身份不符的项目 cwd 不得作为相对路径基点或授权根。
    #[cfg(unix)]
    let candidate_roots: Option<(u64, u64, Option<&super::candidate_read_scope::VerifiedDir>)> =
        if let Some((scope, session_id)) = candidate {
            if !scope.allows("codex", session_id) {
                return Err(FileRejectReason::PermissionDenied);
            }
            let Some((root_dev, root_ino)) = scope.root_identity else {
                return Err(FileRejectReason::PermissionDenied);
            };
            let verified_project = scope.session_projects.get(session_id).and_then(|proj| {
                let trimmed = session_cwd.trim();
                if trimmed.is_empty() {
                    return None;
                }
                let (_, cwd_dev, cwd_ino) = open_verified_dir_identity(Path::new(trimmed)).ok()?;
                (cwd_dev == proj.dev && cwd_ino == proj.ino).then_some(proj)
            });
            Some((root_dev, root_ino, verified_project))
        } else {
            None
        };
    // 相对路径：候选仅允许以与批准会话绑定的已验证项目目录为基点；
    // 日用全盘语义仍按会话 cwd 解析。
    let mut full = PathBuf::from(path.trim());
    if full.is_relative() {
        #[cfg(unix)]
        if let Some((_, _, verified_project)) = candidate_roots {
            let Some(proj) = verified_project else {
                return Err(FileRejectReason::PermissionDenied);
            };
            full = proj.path.join(full);
        } else {
            let cwd = Path::new(session_cwd).canonicalize()?;
            full = cwd.join(full);
        }
        #[cfg(not(unix))]
        {
            let cwd = Path::new(session_cwd).canonicalize()?;
            full = cwd.join(full);
        }
    }
    // 合成服务只打开调用方已验证的绝对路径。禁止先解引用再取组件快照。
    let canon = if exact { full } else { full.canonicalize()? };
    // P1-UPLOAD：Tuvis 自管暂存区只能经受控 /session-attachment/preview 按
    // (device_id, session_id, attachment_id) 读取，通用 /file 不得绕过核权。
    #[cfg(target_os = "macos")]
    if is_tuvis_codex_staging_path(&canon, home) {
        return Err(FileRejectReason::PermissionDenied);
    }
    #[cfg(unix)]
    let verified_components = snapshot_file_components(&canon)?;
    // 目录准入：D22（2026-11-12 用户裁决，见 MASTER-PLAN §0.2）起**取消**——
    // 通过总闸门认证并绑定的设备视为本人使用，预览不再按项目目录、主目录、
    // 临时目录或敏感目录黑白名单二次拒绝；合法路径解析、普通文件检查、只读
    // 语义与操作系统实际访问控制继续生效。`SENSITIVE_DIRS` 仅供创建域
    // （`inject/create_path.rs`）消费。下文的句柄级组件校验属于**正确性**
    // （防止核验后目录被替换的 TOCTOU），不是对本人追加的授权门槛。
    use std::io::Read;
    #[cfg(all(unix, feature = "dsh-test-probes"))]
    if let Some(hook) = FILE_READ_HOOK.get() {
        hook("before_open", &canon);
    }
    #[cfg(unix)]
    let (file, parent_file) = open_verified_components_with_parent(&verified_components)?;
    #[cfg(not(unix))]
    let file = {
        // Windows 对目录 `File::open` 返回拒绝访问；先按元数据分类，目录必须是
        // not_file 而不是与「不存在」混淆。
        let meta = std::fs::metadata(&canon).map_err(|e| fs_error_reason(&e))?;
        if !meta.is_file() {
            return Err(FileRejectReason::NotFile);
        }
        std::fs::File::open(&canon).map_err(|e| fs_error_reason(&e))?
    };
    #[cfg(unix)]
    let file = file;
    let meta = file.metadata().map_err(|_| FileRejectReason::Io)?;
    // 候选授权绑定到本次 `openat` 实际打开并即将读取的同一个文件对象，
    // 要求批准根与绑定项目目录的活体 `(dev, ino)` 与批准时固定的身份一致，
    // 且拒绝无法证明单一归属的多硬链接对象（nlink != 1）。
    #[cfg(unix)]
    if let Some((scope, _)) = candidate {
        let Some((root_dev, root_ino, verified_project)) = candidate_roots else {
            return Err(FileRejectReason::PermissionDenied);
        };
        if std::os::unix::fs::MetadataExt::nlink(&meta) != 1 {
            return Err(FileRejectReason::PermissionDenied);
        }
        let verified_proj = verified_project.map(|p| (p.path.as_path(), p.dev, p.ino));
        if !object_within_roots(
            &file,
            &parent_file,
            &verified_components,
            (scope.root.as_path(), root_dev, root_ino),
            verified_proj,
        ) {
            return Err(FileRejectReason::PermissionDenied);
        }
    }
    // P1-UPLOAD（Task 5）：暂存对象专用访问边界不只按文字路径判断——同一 inode
    // 的别名（硬链接/外层目录换名）经通用 `/file` 也一律拒绝。比对的是**实际
    // 打开句柄**的 (dev, ino) 与暂存 files 目录内清单，而非请求方给的路径文本。
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt as _;
        if let Some(home) = home {
            match crate::remote::attachments::staging_file_identities(Path::new(home)) {
                // 清单不完整/不可读 = 无法证明不是暂存对象 → 拒绝（fail-closed）
                Err(()) => return Err(FileRejectReason::PermissionDenied),
                Ok(staged) if staged.contains(&(meta.dev(), meta.ino())) => {
                    return Err(FileRejectReason::PermissionDenied)
                }
                Ok(_) => {}
            }
        }
    }
    #[cfg(unix)]
    if exact && std::os::unix::fs::MetadataExt::nlink(&meta) != 1 {
        return Err(FileRejectReason::Sensitive);
    }
    if !meta.is_file() {
        return Err(FileRejectReason::NotFile);
    }
    let ext = canon.extension().and_then(|e| e.to_str()).unwrap_or("");
    let mime = mime_from_ext(ext);
    // 文本与既有图片格式共用同一内容上限；格式只决定响应 MIME，不分容量档。
    if meta.len() > MAX_PREVIEW_BYTES {
        return Err(FileRejectReason::TooLarge);
    }
    #[cfg(all(unix, feature = "dsh-test-probes"))]
    if let Some(hook) = FILE_READ_HOOK.get() {
        hook("before_read", &canon);
    }
    // A5.2/F7（终审 Minor）：stat 与读取之间的**可控变更缝**（仅测试）——
    // 增长用例经此在 stat 通过后、读取前把文件追加到超限，真实覆盖「读取时
    // 有界」分支（而非 stat 可见的超限回归）。HEAD 侧的 `take(max + 1)` 已经
    // 保证读取有界；本缝只负责制造该窗口。
    #[cfg(test)]
    if let Some(mutator) = STAT_READ_MUTATOR.with(|cell| cell.borrow().clone()) {
        mutator(&canon);
        // 变更后重新 stat：仅当仍是常规文件才继续（增长形态）。
        let grown = canon.metadata().map_err(|e| fs_error_reason(&e))?;
        if !grown.is_file() {
            return Err(FileRejectReason::NotFile);
        }
    }
    let mut bytes = Vec::new();
    file.take(MAX_PREVIEW_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| fs_error_reason(&e))?;
    if bytes.len() as u64 > MAX_PREVIEW_BYTES {
        return Err(FileRejectReason::TooLarge);
    }
    Ok((bytes, mime))
}

#[cfg(test)]
type StatReadMutator = std::rc::Rc<dyn Fn(&Path)>;

#[cfg(test)]
thread_local! {
    /// A5.2/F7：stat→read 之间的可控变更缝（None = 直通）。
    static STAT_READ_MUTATOR: std::cell::RefCell<Option<StatReadMutator>> =
        const { std::cell::RefCell::new(None) };
}

/// A5.2/F7（测试缝）：安装 stat→read 之间的文件变更回调；返回清除守卫。
/// 目前由集成用例直接驱动线程局部量；保留此公开安装口供后续用例复用。
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn install_stat_read_mutator(mutator: Option<StatReadMutator>) -> impl Drop {
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            STAT_READ_MUTATOR.with(|cell| *cell.borrow_mut() = None);
        }
    }
    STAT_READ_MUTATOR.with(|cell| *cell.borrow_mut() = mutator);
    Guard
}

/// 已打开文件句柄是否为某个批准目录本身的对象级后代。
/// 复用本次 `openat` 遍历的 `verified_components` 祖先链与父目录 fd，
/// 并通过 `open_verified_components` 打开每个批准根取活体 `(dev, ino)`；
/// 复杂度为路径深度常量级，不做目录树枚举，也不用请求路径文字前缀放行。
#[cfg(unix)]
fn verify_live_root(root: &Path, approved_dev: u64, approved_ino: u64) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let Ok(root_canon) = root.canonicalize() else {
        return false;
    };
    let Ok(components) = snapshot_file_components(&root_canon) else {
        return false;
    };
    let Ok(opened_root) = open_verified_components(&components) else {
        return false;
    };
    let Ok(opened_root_meta) = opened_root.metadata() else {
        return false;
    };
    opened_root_meta.is_dir()
        && opened_root_meta.dev() == approved_dev
        && opened_root_meta.ino() == approved_ino
}

#[cfg(unix)]
fn object_within_roots(
    file: &std::fs::File,
    parent_file: &std::fs::File,
    verified_components: &[(std::ffi::OsString, u64, u64)],
    approved_root: (&Path, u64, u64),
    verified_project: Option<(&Path, u64, u64)>,
) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let Ok(meta) = file.metadata() else {
        return false;
    };
    let Ok(parent_meta) = parent_file.metadata() else {
        return false;
    };
    if !meta.is_file() || !parent_meta.is_dir() {
        return false;
    }
    let Some((_, file_dev, file_ino)) = verified_components.last() else {
        return false;
    };
    if meta.dev() != *file_dev || meta.ino() != *file_ino {
        return false;
    }
    let ancestors = &verified_components[..verified_components.len().saturating_sub(1)];
    let Some((_, parent_dev, parent_ino)) = ancestors.last() else {
        return false;
    };
    if parent_meta.dev() != *parent_dev || parent_meta.ino() != *parent_ino {
        return false;
    }
    // 独立必过条件：批准根活体身份必须与批准时固定的 (dev, ino) 一致，
    // 即使绑定项目根匹配，批准根失效/被替换也一律拒绝。
    let (root_path, root_dev, root_ino) = approved_root;
    if !verify_live_root(root_path, root_dev, root_ino) {
        return false;
    }
    let matches_dir = |dev: u64, ino: u64| {
        (parent_meta.dev() == dev && parent_meta.ino() == ino)
            || ancestors.iter().any(|(_, d, i)| *d == dev && *i == ino)
    };
    if matches_dir(root_dev, root_ino) {
        return true;
    }
    if let Some((proj_path, proj_dev, proj_ino)) = verified_project {
        return verify_live_root(proj_path, proj_dev, proj_ino) && matches_dir(proj_dev, proj_ino);
    }
    false
}

#[cfg(unix)]
fn snapshot_file_components(
    path: &Path,
) -> Result<Vec<(std::ffi::OsString, u64, u64)>, FileRejectReason> {
    use std::os::unix::fs::MetadataExt;
    let mut prefix = PathBuf::from("/");
    let mut result = Vec::new();
    for component in path.components() {
        if let std::path::Component::Normal(name) = component {
            prefix.push(name);
            let meta = std::fs::symlink_metadata(&prefix).map_err(|e| fs_error_reason(&e))?;
            if meta.file_type().is_symlink() {
                return Err(FileRejectReason::Sensitive);
            }
            result.push((name.to_os_string(), meta.dev(), meta.ino()));
        }
    }
    if result.is_empty() {
        return Err(FileRejectReason::NotFile);
    }
    Ok(result)
}

#[cfg(unix)]
fn open_verified_components(
    components: &[(std::ffi::OsString, u64, u64)],
) -> Result<std::fs::File, FileRejectReason> {
    open_verified_components_with_parent(components).map(|(file, _)| file)
}

/// 返回本次 openat 实际打开的末级文件，以及同次遍历持有的父目录 fd。
/// 父 fd 供候选对象级范围核验使用，避免 reopen/路径二次解析。
#[cfg(unix)]
fn open_verified_components_with_parent(
    components: &[(std::ffi::OsString, u64, u64)],
) -> Result<(std::fs::File, std::fs::File), FileRejectReason> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;

    if components.is_empty() {
        return Err(FileRejectReason::NotFile);
    }
    let mut directory = std::fs::File::open("/").map_err(|_| FileRejectReason::Io)?;
    let mut parent = std::fs::File::open("/").map_err(|_| FileRejectReason::Io)?;
    for (index, (name, dev, ino)) in components.iter().enumerate() {
        let name = CString::new(name.as_bytes()).map_err(|_| FileRejectReason::NotFound)?;
        let mut flags = libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;
        if index + 1 < components.len() {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            {
                flags |= libc::O_SEARCH;
            }
            #[cfg(any(target_os = "linux", target_os = "android"))]
            {
                flags |= libc::O_PATH | libc::O_DIRECTORY;
            }
            #[cfg(not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "linux",
                target_os = "android"
            )))]
            {
                flags |= libc::O_RDONLY | libc::O_DIRECTORY;
            }
        } else {
            flags |= libc::O_RDONLY;
        }
        // SAFETY: name is NUL-terminated, directory remains open and a successful fd is owned below.
        let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            let error = std::io::Error::last_os_error();
            return Err(match error.raw_os_error() {
                Some(libc::ELOOP | libc::ENOTDIR) => FileRejectReason::Sensitive,
                _ => fs_error_reason(&error),
            });
        }
        let opened = unsafe { std::fs::File::from_raw_fd(fd) };
        let meta = opened.metadata().map_err(|_| FileRejectReason::Io)?;
        if meta.dev() != *dev || meta.ino() != *ino {
            return Err(FileRejectReason::Sensitive);
        }
        parent = directory;
        directory = opened;
    }
    Ok((directory, parent))
}

/// 路径包含判定（canonicalize 之后的双方）：Windows 语义自动分派
fn path_within(child: &Path, ancestor: &Path) -> bool {
    path_within_semantics(
        &child.to_string_lossy(),
        &ancestor.to_string_lossy(),
        cfg!(windows),
    )
}

/// 路径包含判定内核（字符串级、平台语义可注入——darwin 上可测全分支）：
/// - 剥 Windows verbatim 前缀（`\\?\UNC\` → `\\`、`\\?\` → 空），统一分隔符为 `/`，
///   去尾部分隔符；Windows 语义整体转小写（文件系统大小写不敏感）；
/// - 前缀命中后剩余必须为空或以 `/` 开头（`/ab` 不在 `/a` 之下——分隔符边界）；
/// - 祖先为根（`/`）时任意绝对路径都包含（根即一切）。
fn path_within_semantics(child: &str, ancestor: &str, windows: bool) -> bool {
    let norm = |s: &str| -> String {
        // 剥 verbatim 前缀（UNC 形态还原为 `\\server\share` 常规形态再统一分隔符）
        let s = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{rest}")
        } else if let Some(rest) = s.strip_prefix(r"\\?\") {
            rest.to_string()
        } else {
            s.to_string()
        };
        let mut s = s.replace('\\', "/");
        while s.len() > 1 && s.ends_with('/') {
            s.pop();
        }
        if windows {
            s.to_lowercase()
        } else {
            s
        }
    };
    let c = norm(child);
    let a = norm(ancestor);
    if a.is_empty() {
        return false;
    }
    if a == "/" {
        return c.starts_with('/');
    }
    match c.strip_prefix(&a) {
        Some(rest) => rest.is_empty() || rest.starts_with('/'),
        None => false,
    }
}

/// 按扩展名给 MIME（预览渲染分支依据；未知扩展回落 text/plain——按纯文本
/// 渲染比误标 image/html 安全）
pub(crate) fn mime_from_ext(ext: &str) -> String {
    let lower = ext.to_ascii_lowercase();
    match lower.as_str() {
        // markdown 并入 md 臂（2026-10-13 质量评审 Important 2：白名单收了
        // .markdown，mime 表却只认 md，致 .markdown 产物按纯文本渲染）
        "md" | "markdown" => "text/markdown",
        // html/htm 此前漏注册（会话产物批补；前端 html 沙箱分支按扩展名判定，
        // 不读 mime——注册作用面是预览载荷（GET /m/api/v1/file）的 mime 字段）
        "html" | "htm" => "text/html",
        "rs" => "text/rust",
        "ts" | "tsx" => "text/typescript",
        "js" | "mjs" | "cjs" => "text/javascript",
        "jsx" => "text/jsx",
        "py" => "text/python",
        "go" => "text/go",
        "java" => "text/java",
        "c" | "h" => "text/c",
        "cpp" | "cc" | "hpp" => "text/cpp",
        "css" => "text/css",
        "sh" => "text/shell",
        "toml" => "text/toml",
        "yaml" | "yml" => "text/yaml",
        "json" => "application/json",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "tif" | "tiff" => "image/tiff",
        _ => "text/plain",
    }
    .to_string()
}

// ============================================================
// 路径提取（extract_file_paths）
// ============================================================

/// 生产薄壳：真实 home + env 重定向 → 注入核（zcode_home_with 先例）。
/// env 双参（DSH_HOME / KIMI_CODE_HOME）与 /session-messages 生产薄壳**同一归口**
/// （content::read_env_homes，终审 Important 1）——设了 env 的机器上文件面板与
/// 详情页消息同源，不再静默空表。limit 为追溯档位（默认值由 API 层给）。
/// 提取失败（存储不可读 / 会话不存在）一律返回空表——文件面板是增强能力，
/// 不因提取失败阻塞详情页
pub fn extract_file_paths(
    agent_type: &str,
    session_id: &str,
    limit: usize,
) -> (Vec<FileEntry>, bool) {
    let Some(home) = dirs::home_dir() else {
        return (Vec::new(), false);
    };
    let (dsh_env, kimi_env) = super::content::read_env_homes();
    extract_file_paths_with_env(
        &home,
        dsh_env.as_deref(),
        kimi_env.as_deref(),
        agent_type,
        session_id,
        limit,
    )
}

/// 注入核（测试直调 tempdir home，零真实数据目录接触；env 重定向恒 None）
pub fn extract_file_paths_with(
    home: &Path,
    agent_type: &str,
    session_id: &str,
    limit: usize,
) -> (Vec<FileEntry>, bool) {
    extract_file_paths_with_env(home, None, None, agent_type, session_id, limit)
}

/// env 注入核（终审 Important 1）：与 content::read_session_messages_impl 同款 env
/// 双参——dsh/kimi 数据根重定向可注入（env 值作参，测试锁重定向链路，零真实 env
/// 接触）。生产薄壳不走 None：extract_file_paths 经 content::read_env_homes 读真实值。
///
pub(super) fn dsh_file_views(
    home: &Path,
    dsh_root: &str,
    session_id: &str,
    limit: usize,
) -> (Vec<FileEntry>, bool, Vec<super::content::SessionMedia>) {
    let Ok(page) = super::content::read_session_messages_impl(
        home,
        Some(dsh_root),
        None,
        "dsh",
        session_id,
        limit,
        0,
        false,
    ) else {
        return (Vec::new(), false, Vec::new());
    };
    let mut merger = EntryMerger::new(cfg!(windows));
    merger.absorb_messages(&page.messages);
    merger.merge_artifact_fallback(
        &extract_artifact_candidates(&page.messages),
        page.cwd.as_deref(),
    );
    let mut files = merger.finish();
    filter_artifacts_by_existence(&mut files, page.cwd.as_deref(), &|path| path.exists());
    let mut seen = std::collections::HashSet::new();
    let mut delivered_paths = std::collections::HashSet::new();
    let mut media = Vec::new();
    for item in page
        .messages
        .into_iter()
        .rev()
        .flat_map(|message| message.media)
    {
        if seen.insert(item.ref_id.clone()) {
            if let Some(path) = &item.present_path {
                delivered_paths.insert(crate::file_identity::file_identity_key(
                    path,
                    page.cwd.as_deref(),
                    cfg!(windows),
                ));
            }
            media.push(item);
        }
    }
    files.retain(|file| {
        !delivered_paths.contains(&crate::file_identity::file_identity_key(
            &file.path,
            page.cwd.as_deref(),
            cfg!(windows),
        ))
    });
    (files, page.truncated, media)
}

/// M3+（用户裁决 2）：limit 直接**透传** read_session_messages_impl——条数窗、
/// 字节窗（512KB×⌈limit/200⌉ 封顶 4MB）与 truncated 全部复用主会话同一套机制，
/// 本层零新增预算代码；返回值第二项即该 truncated（前端据此提示「还有更早文件」）
pub(crate) fn extract_file_paths_with_env(
    home: &Path,
    dsh_env_home: Option<&str>,
    kimi_env_home: Option<&str>,
    agent_type: &str,
    session_id: &str,
    limit: usize,
) -> (Vec<FileEntry>, bool) {
    // 复用 Task 7 的八工具统一出口（数据同源：与详情页读的是同一份消息流），
    // 不另立 per-tool 查询（控制者裁决）；派发核 pub(crate) 同源复用。
    // skip = 0：文件提取永远吃最新窗口（续页游标是详情页协议，与文件面无关）。
    match super::content::read_session_messages_impl(
        home,
        dsh_env_home,
        kimi_env_home,
        agent_type,
        session_id,
        limit,
        0,
        false,
    ) {
        Ok(pg) => {
            let mut merger = EntryMerger::new(cfg!(windows));
            merger.absorb_messages(&pg.messages);
            // M5 B2：zcode 用户附件第二抽取源——part 表 type=file（B1 调研）。
            // 该形态不在统一消息流的文本里（content.rs 只拼 text parts），故走
            // content 层专用查询拿「(窗口序号, 路径或 artifact URI, ts)」，序号与
            // SessionMessage.seq 同刻度（同一窗口查询），合并排序语义一致。
            // 其它工具用户附件已随 user 正文内联标记覆盖（absorb_messages）。
            if agent_type == "zcode" {
                for (seq, r#ref, ts) in
                    super::content::read_zcode_attachment_refs_with(home, session_id, limit)
                {
                    // artifact URI（粘贴截图，无原始路径）→ 解析 artifacts 目录磁盘实体；
                    // 解析不到（实体已清理）→ 降级跳过（不可预览的条目无展示价值）
                    let path = match r#ref.strip_prefix("zcode-artifact://") {
                        Some(tail) => match resolve_zcode_artifact(home, tail) {
                            Some(p) => p,
                            None => continue,
                        },
                        None => r#ref,
                    };
                    merger.merge(&path, seq, ts, FileOrigin::User);
                }
            }
            // #69：codex 用户图片第二抽取源——rollout event_msg 行 local_images
            // （实测 2289/2290 承载车道在 rollout JSONL；map_codex_lines 只收
            // response_item 触及不到，故独立第二源，照 zcode 先例形态）。进
            // User 池（用户带入的图片，语义合身 + 零前端改动；artifact 兜底命中
            // 已存在条目时跳过不覆盖）。必须在 merge_artifact_fallback 之前
            // （:906 调用顺序契约）。底料档：specs/2026-10-18-codex-local-images-file-pool-底料.md
            if agent_type == "codex" {
                for (seq, path, ts) in
                    super::content::read_codex_local_images_refs_with(home, session_id, limit)
                {
                    merger.merge(&path, seq, ts, FileOrigin::User);
                }
                // 2026-10-20 快速接入：APP 生成图落在
                // `~/.codex/generated_images/<session_id>/exec-*.png`，与消息流
                // 不同源（无 seq），排到当前窗口之后；进「会话产物」池，走既有
                // 文件面板 + /session-file 预览，不冒充用户上传。
                let start = pg.messages.len() as i64;
                for (seq, path, ts) in super::content::read_codex_generated_image_refs_with(
                    home, session_id, limit, start,
                ) {
                    merger.merge(&path, seq, ts, FileOrigin::SessionArtifact);
                }
            }
            // 会话产物兜底（2026-10-13）：正文链接/行内反引号路径，命中既有池跳过；
            // 去重键按会话 cwd 绝对化（工具绝对路径 + 正文相对链接不重复上墙）
            merger.merge_artifact_fallback(
                &extract_artifact_candidates(&pg.messages),
                pg.cwd.as_deref(),
            );
            let mut out = merger.finish();
            // 产物条目提取时校验存在；相对路径按会话 cwd 解析（codex rollout 提供）。
            // ⚠️ 不变式：这里的 cwd 与**预览侧**解析同一相对路径用的
            // `session.project_path`（api.rs 的 read_file_safe）必须同源——今天
            // codex CLI 二者都取自 rollout 首行 payload.cwd，故一致；但两处是独立
            // 推导链且 rollout 选取规则不同（本层未排序取首个含 id 者 / monitor 侧取
            // mtime 最新），同一 session id 出现两份 rollout 时会分叉，表现为
            // 「列表可见但点开预览到另一目录同名文件或 403」（静默方向）。
            // 修法候选（未做）：提取期把相对产物解析为绝对路径随条目带出（展示仍原文）。
            filter_artifacts_by_existence(&mut out, pg.cwd.as_deref(), &|p| p.exists());
            (out, pg.truncated)
        }
        // 消息流读不到（APP 会话可能没有 CLI rollout/thread 库）时，生成图仍应
        // 可用：只扫受控目录，不依赖消息条目；失败仍旧空表。
        Err(_) if agent_type == "codex" => {
            let mut merger = EntryMerger::new(cfg!(windows));
            for (seq, path, ts) in
                super::content::read_codex_generated_image_refs_with(home, session_id, limit, 0)
            {
                merger.merge(&path, seq, ts, FileOrigin::SessionArtifact);
            }
            let mut out = merger.finish();
            filter_artifacts_by_existence(&mut out, None, &|p| p.exists());
            (out, false)
        }
        Err(_) => (Vec::new(), false),
    }
}

/// zcode artifact URI（`<session_id>/<tool-result-<uuid>>` 尾段）→ artifacts 目录
/// 磁盘实体路径。实测落盘形态 `~/.zcode/cli/artifacts/<session>/…-<tool-result-uuid>.<ext>`
/// （文件名尾段内嵌 uuid，B1 调研），故按「文件名包含尾段」匹配；多命中取字典序
/// 最小（保证确定性；uuid 全局唯一，碰撞纯理论）。目录不可读 / 无命中 → None
/// （调用方降级跳过）
fn resolve_zcode_artifact(home: &Path, tail: &str) -> Option<String> {
    let (sess, name) = tail.split_once('/')?;
    if sess.is_empty() || name.is_empty() {
        return None;
    }
    let dir = home.join(".zcode").join("cli").join("artifacts").join(sess);
    let mut hit: Option<String> = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let fname = entry.file_name();
        if fname.to_string_lossy().contains(name) {
            let p = entry.path().to_string_lossy().into_owned();
            if hit.as_ref().is_none_or(|h| p < *h) {
                hit = Some(p);
            }
        }
    }
    hit
}

/// 文件来源四池（M5 决策 10 / 线稿来源筛选；第四池见 2026-10-13 用户裁决）：
/// user=用户上传/引用（附件抽取，B1 调研口径）；tool_read=工具只读；
/// tool_write=工具改写；session_artifact=会话产物（只在对话正文露路径）。
/// 同一文件多来源命中取信息量最大者（tool_write > tool_read > user > session_artifact）
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileOrigin {
    /// 会话产物（2026-10-13 用户裁决）：路径出现在对话正文（markdown 链接 /
    /// 行内反引号）且文件真实存在——脚本/命令生成的产物常只在正文里露路径
    /// （tool-call 参数没有它）。rank 最低只兜底：三个既有池命中的文件不改标
    SessionArtifact,
    User,
    ToolRead,
    ToolWrite,
}

impl FileOrigin {
    /// 合并优先级（数值大者胜）：上传后被工具改写 → 显示「工具读写」。
    /// 数值仅内部相对序（serde 走 rename_all，不受影响）；相对序恒为
    /// session_artifact < user < tool_read < tool_write
    fn rank(self) -> u8 {
        match self {
            FileOrigin::SessionArtifact => 0,
            FileOrigin::User => 1,
            FileOrigin::ToolRead => 2,
            FileOrigin::ToolWrite => 3,
        }
    }
}

/// 文件条目（M3+ 文件面板后端富化契约，camelCase 序列化 = 移动端字段名，勿改）
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    /// 文件路径：**最后一次出现**的原始形态（归一化只用于去重比较，用户裁决 7）
    pub path: String,
    /// 与附件共用的路径身份键；旧载荷可缺失，HTTP 文件池按预览 cwd 填充。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_key: Option<String>,
    /// 最后出现条目的 seq（finalize 重排后的数组内序，稳定可排序）
    pub last_seq: i64,
    /// 最后出现条目的时间戳（原生存储无时间戳则为 None，前端显示 `—`）
    pub last_ts: Option<i64>,
    /// 该文件在窗口内出现的次数（hits=1 前端不显示徽标）
    pub hits: usize,
    /// 是否**被改写**过（2026-09-16 用户裁决）：窗口内只要有一次写类工具
    /// （Edit/Write/apply_patch 等）触达即为 true；仅被读类工具（Read/Grep/
    /// Glob/view_image…）触达为 false。前端据此把「仅读过」的文件名渲成
    /// 常规色（仍是超链接，只是视觉上区分「只是看过」与「动过手」）。
    /// M5 B2 起与 origin 同步：modified == (origin == ToolWrite)
    pub modified: bool,
    /// 来源四池（M5 B2 三池 + 2026-10-13 第四池）：
    /// user / tool_read / tool_write / session_artifact（snake_case 序列化）
    pub origin: FileOrigin,
}

/// 读类工具白名单（**小写**比较）：只读取文件、不修改内容。
/// 判定读写的唯一依据是工具名——不在白名单内的（含工具名缺失）一律按
/// 已改写处理（fail-safe：宁可把只读文件标成改写，也不要让真正被改过的
/// 文件看起来「只是读过」）。名单按各工具实测形态收集：
/// claude/codex/workbuddy 的 Read/Grep/Glob/view_image、kimi 的 Read/
/// ReadMediaFile、zcode/opencode/openclaw 的 read 类工具名
const READ_ONLY_TOOLS: &[&str] = &[
    "read",
    "readfile",
    "read_file",
    "readmediafile",
    "read_image",
    "view_image",
    "view",
    "cat",
    "grep",
    "glob",
    "search",
    "find",
    "list",
    "ls",
    "webfetch",
    "fetch",
];

/// 工具名是否为读类（大小写不敏感；None → false = 按已改写处理）
pub(crate) fn is_common_read_only_tool(lower: &str) -> bool {
    READ_ONLY_TOOLS.contains(&lower)
}

fn is_read_only_tool(name: Option<&str>) -> bool {
    match name {
        Some(n) => {
            let lower = n.to_lowercase();
            READ_ONLY_TOOLS.contains(&lower.as_str())
        }
        None => false,
    }
}

/// 从统一消息流提取文件条目（纯函数，M3+ 富化 + M5 B2 来源判定；来源值域四池）：
/// - kind=="tool-call"：toolArgs JSON（PATH_KEYS 递归收集，既有逻辑不变）→
///   按读写白名单定 origin（tool_write / tool_read）；
/// - kind=="user"：正文里的内联附件标记（B1 调研 kimi 实测形态
///   `<image path="X">` / `<file path="X">`，通用扫描对其它工具无害）→ origin=user。
///
/// 本文只产出 user / tool_read / tool_write 三池；第四池 session_artifact（会话产物）
/// 不经消息流抽取，由 `EntryMerger::merge_artifact_fallback` 兜底落池。
///
/// 按归一化键去重，记录最后出现 seq/ts 与 hits，输出按 last_seq 降序（最近出现的在上）。
/// 生产入口（平台语义取编译目标）
pub fn extract_paths_from_messages(msgs: &[SessionMessage]) -> Vec<FileEntry> {
    extract_paths_from_messages_with(msgs, cfg!(windows))
}

/// 平台语义注入核（darwin 上可测全分支）
pub fn extract_paths_from_messages_with(msgs: &[SessionMessage], windows: bool) -> Vec<FileEntry> {
    let mut merger = EntryMerger::new(windows);
    merger.absorb_messages(msgs);
    merger.finish()
}

/// 从**已核验的逐窗消息流**提取文件条目（P3-4b `/session-files` 逐窗分支）。
///
/// 与生产 [`extract_file_paths_with_env`] 的消息流侧同一管线（`EntryMerger` 吸收 +
/// 会话产物兜底 + 产物存在性过滤），只是消息来自调用方已核验的窗口投影，而不是按
/// `agent_type/session_id` 再读一次默认存储——同 SID 双窗绝不经默认库串数据。
/// `cwd` 必须是该窗已验原生 `directory`：相对产物路径按它绝对化，与预览侧同源。
/// 唯一调用方是 `/session-files` 的 Windows 逐窗分支（api.rs），故按目标平台收窄；
/// 其它平台无逐窗投影调用面，Linux 编译单元不再保留死代码。
#[cfg(windows)]
pub(crate) fn extract_file_entries_from_messages(
    msgs: &[SessionMessage],
    cwd: Option<&str>,
) -> Vec<FileEntry> {
    let mut merger = EntryMerger::new(cfg!(windows));
    merger.absorb_messages(msgs);
    merger.merge_artifact_fallback(&extract_artifact_candidates(msgs), cwd);
    let mut out = merger.finish();
    filter_artifacts_by_existence(&mut out, cwd, &|path| path.exists());
    out
}

/// 合并管线状态（M5 B2 重构为结构体）：去重索引 + 条目集 + 平台语义。
/// 消息流抽取与 zcode 附件第二抽取源共用同一实例——跨来源去重/优先级合并
/// 才能全局生效（同一文件被上传又被工具改写 → 单条目 origin=tool_write）
pub(crate) struct EntryMerger {
    index: HashMap<String, usize>,
    out: Vec<FileEntry>,
    windows: bool,
    /// 可选会话工作目录：提供时工具触达路径也按 [`file_identity_key`] 归一化，
    /// 使相对/绝对两形态指向同一文件时只落一行（与产物池同一键口径）。
    cwd: Option<String>,
    /// 可选的只读工具判定覆盖（Antigravity 适配层用；默认使用全局 READ_ONLY_TOOLS）。
    read_only: Option<fn(Option<&str>) -> bool>,
}

impl EntryMerger {
    pub(crate) fn new(windows: bool) -> Self {
        Self {
            index: HashMap::new(),
            out: Vec::new(),
            windows,
            cwd: None,
            read_only: None,
        }
    }

    /// 显式提供只读工具判定（Antigravity 适配层使用，不改变其他工具分类）。
    pub(crate) fn with_read_only(mut self, f: fn(Option<&str>) -> bool) -> Self {
        self.read_only = Some(f);
        self
    }

    /// 显式提供会话 cwd（空串视为未提供）：之后的消息吸收按文件身份键去重。
    pub(crate) fn with_cwd(mut self, cwd: Option<&str>) -> Self {
        self.cwd = cwd
            .map(str::trim)
            .filter(|cwd| !cwd.is_empty())
            .map(str::to_string);
        self
    }

    fn key_for(&self, path: &str) -> String {
        match self.cwd.as_deref() {
            Some(cwd) => file_identity_key(path, Some(cwd), self.windows),
            None => normalize_key(path, self.windows),
        }
    }

    /// 消息流吸收（tool-call 参数路径 + user 正文内联附件标记）
    pub(crate) fn absorb_messages(&mut self, msgs: &[SessionMessage]) {
        for m in msgs {
            match m.kind.as_str() {
                "tool-call" => {
                    let Some(args) = &m.tool_args else { continue };
                    let Ok(v) = serde_json::from_str::<serde_json::Value>(args) else {
                        continue; // 参数损坏 → 跳过该条（防御）
                    };
                    let mut paths: Vec<String> = Vec::new();
                    let mut seen_in_msg: HashSet<String> = HashSet::new();
                    collect_path_values(&v, &mut paths, &mut seen_in_msg);
                    // 同一消息内同一文件多次命中只计一次（一条 tool-call 里重复键不算多次使用）
                    let is_read_only = match self.read_only {
                        Some(f) => f(m.tool_name.as_deref()),
                        None => is_read_only_tool(m.tool_name.as_deref()),
                    };
                    let origin = if is_read_only {
                        FileOrigin::ToolRead
                    } else {
                        FileOrigin::ToolWrite
                    };
                    if self.cwd.is_some() {
                        // 仅 Antigravity 适配层显式提供 cwd 时：同一调用里同一文件的
                        // 不同写法（相对/绝对、分隔符/大小写）只计一次，键与产物池同口径。
                        // 其他工具保持既有按 normalize_key 合并的 hits 语义不变。
                        let mut seen_keys: HashSet<String> = HashSet::new();
                        for path in paths {
                            let key = self.key_for(&path);
                            if !seen_keys.insert(key.clone()) {
                                continue;
                            }
                            self.merge_with_key(&path, key, m.seq, m.ts, origin);
                        }
                    } else {
                        for path in paths {
                            self.merge(&path, m.seq, m.ts, origin);
                        }
                    }
                }
                "user" => {
                    // M5 B2：用户消息内联附件标记（kimi 贴图/引用文件形态）
                    for path in extract_inline_markup_paths(&m.content) {
                        self.merge(&path, m.seq, m.ts, FileOrigin::User);
                    }
                }
                _ => {}
            }
        }
    }

    /// 单路径并入（键注入核）：`merge` 的键由 `normalize_key` 现算；会话产物池需要
    /// 用**按 cwd 绝对化后的键**参与全局去重（同一物理文件不因绝对/相对两形态出
    /// 两行），故把键的推导上提到调用方。展示路径仍保留传入原文（既有契约）
    fn merge_with_key(
        &mut self,
        path: &str,
        key: String,
        seq: i64,
        ts: Option<i64>,
        origin: FileOrigin,
    ) {
        match self.index.get(&key) {
            Some(&i) => {
                let e = &mut self.out[i];
                e.hits += 1;
                e.last_seq = seq;
                e.last_ts = ts;
                e.path = path.to_string(); // 展示保留最后一次出现的原始形态
                if origin.rank() > e.origin.rank() {
                    e.origin = origin;
                }
                // 写优先：写过之后再读也不撤销「已改写」
                e.modified = e.origin == FileOrigin::ToolWrite;
            }
            None => {
                self.index.insert(key, self.out.len());
                self.out.push(FileEntry {
                    path: path.to_string(),
                    file_key: None,
                    last_seq: seq,
                    last_ts: ts,
                    hits: 1,
                    modified: origin == FileOrigin::ToolWrite,
                    origin,
                });
            }
        }
    }

    /// 单路径并入：命中更新 last_seq/ts/hits 与来源优先级（rank 序见
    /// [`FileOrigin::rank`]——tool_write > tool_read > user > session_artifact）；
    /// 未命中建行。modified 与 origin==ToolWrite 同步（字段保留为前端既有消费面）。
    /// 会话产物池不经此函数落池（走 [`Self::merge_artifact_fallback`]）
    pub(crate) fn merge(&mut self, path: &str, seq: i64, ts: Option<i64>, origin: FileOrigin) {
        let key = self.key_for(path);
        self.merge_with_key(path, key, seq, ts, origin);
    }

    /// 会话产物兜底合并：候选命中**调用前已存在**的键（既有三池任一）→ 整体跳过
    /// （不改标 / 不涨 hits / 不挪 lastSeq——「既有三池合并结果零变化」红线）；
    /// 未命中才以 SessionArtifact 落池。**本趟自建的产物条目不受短路影响**：同一
    /// 路径在正文里重复出现时累加 hits、取**最后一次**出现的 seq/ts/形态（2026-10-13
    /// 用户裁决；与 FileEntry 字段契约一致）——故短路集合必须在循环前**一次性快照**，
    /// 而不是边合并边查 index。去重键按会话 cwd 绝对化（见 [`file_identity_key`]），
    /// 且短路集合与候选键**同口径**（见下），故「工具写绝对/相对路径 + 正文写相对
    /// 链接」都只出一行；展示路径仍是正文原文
    ///
    /// **调用顺序契约**：必须在 `absorb_messages`（及 zcode 附件第二抽取源）**之后**
    /// 调用；反序会让相对形态的产物条目与后到的工具条目双行（键口径不同）
    pub(crate) fn merge_artifact_fallback(
        &mut self,
        candidates: &[(String, i64, Option<i64>)],
        cwd: Option<&str>,
    ) {
        // 短路集合必须在循环前一次性快照（本趟自建条目不受短路影响），且**两边同口径**：
        // index 里的原始键（三池条目按 normalize_key 现算）∪ 既有条目展示路径经
        // file_identity_key 重算的键——否则「工具侧相对路径 + 正文相对链接」这类
        // 同形形态会因一边绝对化、一边没绝对化而匹配不上，同一文件出两行
        let mut preexisting: HashSet<String> = self.index.keys().cloned().collect();
        for e in &self.out {
            preexisting.insert(file_identity_key(&e.path, cwd, self.windows));
        }
        for (path, seq, ts) in candidates {
            let key = file_identity_key(path, cwd, self.windows);
            if preexisting.contains(&key) {
                continue;
            }
            self.merge_with_key(path, key, *seq, *ts, FileOrigin::SessionArtifact);
        }
    }

    /// 收官：排序键 = 会话出现序（lastSeq 降序），用户裁决 1；同 seq 保持插入序（稳定）
    pub(crate) fn finish(self) -> Vec<FileEntry> {
        let mut out = self.out;
        out.sort_by_key(|b| std::cmp::Reverse(b.last_seq));
        out
    }
}

/// 「会话产物」条目存在性过滤（2026-10-13 用户裁决：提取时校验存在）：工具触达
/// 条目不校验（既有行为不变）；产物条目——绝对路径直接判定，相对路径按会话 cwd
/// 解析后判定，cwd 不可得（工具未提供）则丢弃（保守：宁可少上墙）。
/// `exists` 注入缝：测试零真实盘接触。
///
/// 原地 `retain` 过滤：保持条目相对顺序（排序由 [`EntryMerger::finish`] 决定，
/// 过滤不得重排）
pub(crate) fn filter_artifacts_by_existence(
    entries: &mut Vec<FileEntry>,
    cwd: Option<&str>,
    exists: &dyn Fn(&std::path::Path) -> bool,
) {
    entries.retain(|e| {
        if e.origin != FileOrigin::SessionArtifact {
            return true;
        }
        let p = std::path::Path::new(e.path.trim());
        if p.is_absolute() {
            return exists(p);
        }
        match cwd {
            Some(c) => exists(&std::path::Path::new(c).join(p)),
            None => false,
        }
    });
}

fn is_local_inline_markup_path(p: &str) -> bool {
    if p.starts_with(r"\\?\") {
        let bytes = p.as_bytes();
        // 仅放行 \\?\C:\... 盘符规范路径；排除 \\?\UNC\...、\\?\GLOBALROOT\... 等
        return bytes.len() >= 7
            && bytes[4].is_ascii_alphabetic()
            && bytes[5] == b':'
            && bytes[6] == b'\\';
    }
    let bytes = p.as_bytes();
    if bytes.len() >= 2 && matches!(bytes[0], b'/' | b'\\') && matches!(bytes[1], b'/' | b'\\') {
        // 排除 \\ / // / /\ / \/ 全部 UNC 与设备命名空间变体
        return false;
    }
    if bytes.first() == Some(&b'\\') {
        // 排除单个 \ 开头的 Windows 根相对路径
        return false;
    }
    if p.starts_with('/') {
        // POSIX 绝对路径：允许目录名含冒号（如 /tmp/project:1/a.txt）
        return true;
    }
    // 其余形态：仅首个路径段前出现冒号时按 URI 判定，Windows 绝对盘符路径（如 C:\... / C:/...）除外
    let first_sep = p.find(['/', '\\']).unwrap_or(p.len());
    if let Some(colon) = p[..first_sep].find(':') {
        return colon == 1 && first_sep == 2 && bytes[0].is_ascii_alphabetic() && bytes.len() > 3;
    }
    true
}

/// kimi 实测内联附件标记（B1 调研）：`<image path="X">` / `<file path="X">` /
/// `src="X"` 变体。双引号属性（实测唯一定界形态）；逐标记扫描、无正则依赖。
/// 通用应用到全部工具的 user 正文——普通文本不含 `<image `/`<file ` 前缀，零误伤面
fn extract_inline_markup_paths(content: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for tag in ["<image ", "<file "] {
        let mut from = 0;
        while let Some(rel) = content[from..].find(tag) {
            let inner_start = from + rel + tag.len();
            let rest = &content[inner_start..];
            let inner_end = rest.find('>').unwrap_or(rest.len());
            let inner = &rest[..inner_end];
            for attr in ["path=\"", "src=\""] {
                if let Some(a) = inner.find(attr) {
                    let v = &inner[a + attr.len()..];
                    if let Some(q) = v.find('"') {
                        let p = v[..q].trim();
                        if !p.is_empty()
                            && is_local_inline_markup_path(p)
                            && is_path_candidate(p)
                            && seen.insert(p.to_string())
                        {
                            out.push(p.to_string());
                        }
                    }
                }
            }
            from = inner_start + inner_end;
        }
    }
    out
}

/// 对话正文里的「会话产物」候选（纯函数，2026-10-13 用户裁决）：assistant/user
/// 正文中 ① markdown 链接 `[文字](路径)` ② 行内反引号 `` `路径` `` 两种定界形态；
/// 三反引号代码围栏内 **不收**——围栏约束对**两种形态都生效**（裁决 1「围栏不收」
/// 无形态限定；围栏是命令与路径样串密集区，误收温床）。候选还须
/// 过 [`is_path_candidate`]（URL/换行/空串排除）与 [`artifact_ext_allowed`]。
/// 相对路径合法（按会话 cwd 解析，存在性校验在 [`filter_artifacts_by_existence`]）。
/// 返回 (path, seq, ts) 按消息出现序；单条消息内去重，跨消息去重归 EntryMerger。
pub(crate) fn extract_artifact_candidates(
    msgs: &[SessionMessage],
) -> Vec<(String, i64, Option<i64>)> {
    let mut out = Vec::new();
    for m in msgs {
        if m.kind != "user" && m.kind != "assistant" {
            continue;
        }
        let mut seen: HashSet<String> = HashSet::new();
        for path in scan_prose_paths(&m.content) {
            if is_path_candidate(&path) && artifact_ext_allowed(&path) && seen.insert(path.clone())
            {
                out.push((path, m.seq, m.ts));
            }
        }
    }
    out
}

/// 三反引号代码围栏覆盖的字节区间（相对 `content` 的偏移，`[start, end)`）：
/// 开启围栏那一行的**行首字节** → 闭合围栏那一行的**行尾字节**（不含行尾换行）；
/// 未闭合围栏则一路到 `content` 末尾（与反引号趟「未闭合则其后全算围栏内」一致）。
/// 已知边界（2026-10-13 用户裁决只提三反引号，不外扩）：`~~~` 波浪围栏与
/// 4 空格缩进代码块**不**计入围栏判定。
///
/// 偏移一律以 `content` 的**绝对字节偏移**推进（`find('\n')` 累加行首下标），
/// 不经 `lines()`——真实漂移源有二：① CRLF 行尾（`lines()` 剥掉 `\r`，按
/// `len() + 1` 累加会逐行少算 1 字节）；② 末行无换行（`lines()` 不多出该行，
/// 却仍按 `+ 1` 计会多算 1 字节）。多字节字符**不**造成错位：`.len()` 本就是
/// 字节长度，且围栏判定只看行首前缀、行区间只由换行符字节（单字节 ASCII）切分，
/// 中文行（如 `# 报告`）照常正确。
fn fence_ranges(content: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut open: Option<usize> = None;
    let mut line_start = 0usize;
    while line_start <= content.len() {
        let line_end = match content[line_start..].find('\n') {
            Some(i) => line_start + i,
            None => content.len(),
        };
        if content[line_start..line_end]
            .trim_start()
            .starts_with("```")
        {
            match open {
                None => open = Some(line_start),
                Some(s) => {
                    out.push((s, line_end));
                    open = None;
                }
            }
        }
        if line_end == content.len() {
            break;
        }
        line_start = line_end + 1; // 跳过 '\n'（单字节）
    }
    if let Some(s) = open {
        out.push((s, content.len()));
    }
    out
}

/// 单条正文的两形态扫描（纯字符串）：① markdown 链接逐个 `](` 定界、读到下一个
/// `)`（路径含 `(` 的罕见形态会截断，截断串过不了候选判定，宁缺勿错）；`#` 开头
/// 为页内锚点跳过；② 行内反引号按行扫描，``` 围栏行切换围栏态（围栏内整行跳过），
/// 非围栏行内逐对 `...` 取内容。
///
/// 围栏约束对**两形态都生效**（2026-10-13 用户裁决：裁决 1「围栏不收」无形态限定）：
/// 形态 ① 由 [`fence_ranges`] 的字节区间判定候选起点是否落在围栏内，形态 ② 沿用
/// 行式围栏态。未闭合围栏的两种口径一致（其后全算围栏内）。已知边界：`~~~` 波浪
/// 围栏与 4 空格缩进代码块不在围栏判定内。
fn scan_prose_paths(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    let fences = fence_ranges(content);
    let mut from = 0;
    while let Some(i) = content[from..].find("](") {
        let start = from + i + 2;
        let Some(end_rel) = content[start..].find(')') else {
            break;
        };
        // 候选起点（`](` 的 `]` 处绝对偏移）落在围栏区间内 → 不收
        let in_fence = fences.iter().any(|&(s, e)| from + i >= s && from + i < e);
        let cand = content[start..start + end_rel].trim();
        if !in_fence && !cand.is_empty() && !cand.starts_with('#') {
            out.push(cand.to_string());
        }
        from = start + end_rel;
    }
    let mut fenced = false;
    for line in content.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        let mut rest = line;
        while let Some(a) = rest.find('`') {
            let after = &rest[a + 1..];
            let Some(b) = after.find('`') else {
                break;
            };
            let inner = after[..b].trim();
            if !inner.is_empty() {
                out.push(inner.to_string());
            }
            rest = &after[b + 1..];
        }
    }
    out
}

/// 递归走 JSON 树：对象键命中 PATH_KEYS 时收字符串值，其余结构下钻。
/// `seen` 为**单条消息内**的判重集（跨消息去重由 extract_paths_from_messages_with
/// 按归一化键完成——同一条 tool-call 里同路径重复键不该计成多次使用）
pub(crate) fn collect_path_values(
    v: &serde_json::Value,
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
) {
    match v {
        serde_json::Value::Object(map) => {
            for (k, val) in map {
                if PATH_KEYS.contains(&k.as_str()) {
                    if let Some(s) = val.as_str() {
                        if is_path_candidate(s) && seen.insert(s.to_string()) {
                            out.push(s.to_string());
                        }
                        continue; // 命中键的字符串值已收，不再下钻
                    }
                    // 命中键的非字符串值（对象/数组包裹形态）继续下钻
                }
                collect_path_values(val, out, seen);
            }
        }
        serde_json::Value::Array(items) => {
            for it in items {
                collect_path_values(it, out, seen);
            }
        }
        _ => {}
    }
}

/// Antigravity 工具参数路径键（仅由 Antigravity 适配层使用，不改变通用 PATH_KEYS）。
pub(crate) const ANTIGRAVITY_PATH_KEYS: &[&str] = &["AbsolutePath", "TargetFile", "artifact_path"];

/// Antigravity 只读工具名（小写）；其他工具仍用 READ_ONLY_TOOLS。
pub(crate) fn is_antigravity_read_only_tool(name: Option<&str>) -> bool {
    name.is_some_and(|n| n.eq_ignore_ascii_case("view_file"))
}

fn antigravity_single_file_path(value: &serde_json::Value) -> Option<&str> {
    value.as_str().filter(|s| {
        !s.chars().any(char::is_control)
            && is_local_inline_markup_path(s.trim())
            && is_tool_path_value(s)
    })
}

impl EntryMerger {
    /// 工具投影和文件列表使用同一个身份键。旧字段仅允许指向一个文件，等价写法只保留首项。
    fn antigravity_legacy_target<'a>(&self, args: &'a serde_json::Value) -> Option<&'a str> {
        let mut targets = ANTIGRAVITY_PATH_KEYS
            .iter()
            .chain(PATH_KEYS)
            .filter_map(|key| args.get(*key))
            .filter_map(antigravity_single_file_path);
        let first = targets.next()?;
        targets
            .all(|other| self.key_for(other) == self.key_for(first))
            .then_some(first)
    }

    pub(crate) fn antigravity_tool_paths(
        &self,
        name: &str,
        args: &serde_json::Value,
    ) -> Vec<String> {
        // 命令的正文和返回值不是结构化文件引用。
        if name == "run_command" {
            return Vec::new();
        }
        let official = matches!(name, "read_file" | "write_file" | "edit_file");
        if official
            || matches!(
                name,
                "view_file" | "write_to_file" | "replace_file_content" | "read_image"
            )
        {
            // 只接受参数顶层的正式路径，出现无效 Path 时不借用其他键。
            let path = match (official, args.get("Path")) {
                (true, Some(value)) => antigravity_single_file_path(value),
                _ => self.antigravity_legacy_target(args),
            };
            return path.into_iter().map(str::to_owned).collect();
        }

        let mut paths = Vec::new();
        self.collect_antigravity_targets(args, &mut paths, &mut HashSet::new());
        paths
    }

    /// 只沿结构化文件列表及其数组项下钻，不遍历正文、替换文本、命令结果和元数据。
    fn collect_antigravity_targets(
        &self,
        value: &serde_json::Value,
        out: &mut Vec<String>,
        seen: &mut HashSet<String>,
    ) {
        if let Some(items) = value.as_array() {
            for item in items {
                self.collect_antigravity_targets(item, out, seen);
            }
            return;
        }
        if let Some(path) = self.antigravity_legacy_target(value) {
            if seen.insert(self.key_for(path)) {
                out.push(path.to_owned());
            }
        }
        for key in ["files", "edits"] {
            if let Some(items) = value.get(key).and_then(serde_json::Value::as_array) {
                for item in items {
                    self.collect_antigravity_targets(item, out, seen);
                }
            }
        }
    }
}

pub(crate) fn is_tool_path_value(s: &str) -> bool {
    let s = s.trim();
    is_path_candidate(s)
        && !s.contains(['?', '#', '@'])
        && !s.starts_with("//")
        && !s.to_ascii_lowercase().contains("%3a%2f")
}

/// 路径候选判定（控制者裁决口径）：含路径分隔符**或**带 `.扩展名`；排除空串 /
/// 超长 / 含换行与 NUL / URL（`://`，MCP 参数常见，非本地文件）。
pub(crate) fn is_path_candidate(s: &str) -> bool {
    let s = s.trim();
    if s.is_empty() || s.len() > MAX_PATH_LEN {
        return false;
    }
    if s.contains(['\n', '\r', '\0']) {
        return false;
    }
    if s.contains("://") {
        return false;
    }
    s.contains('/') || s.contains('\\') || has_ext_like(s)
}

/// 末段的 (词干, 扩展名)（按 `/` `\` 切末段后取最后一个 `.`；`.` 前为空不算，
/// 如 `.ssh`）；无 `.` → None。[`has_ext_like`] 与 [`artifact_ext_allowed`] 共用的
/// 切分口径（两处曾各写一份，语义漂移温床）
fn last_segment_ext(s: &str) -> Option<(&str, &str)> {
    let last = s.rsplit(['/', '\\']).next().unwrap_or(s);
    last.rsplit_once('.').filter(|(stem, _)| !stem.is_empty())
}

/// 形如带扩展名的文件名：末段含 `.字母数字后缀`（1-12 位）。
/// 让 "README.md" / "Cargo.toml" 这类裸文件名也算候选（read_file_safe 会按
/// 会话 cwd 解析相对路径）
fn has_ext_like(s: &str) -> bool {
    match last_segment_ext(s) {
        Some((_, ext)) => {
            !ext.is_empty() && ext.len() <= 12 && ext.chars().all(|c| c.is_ascii_alphanumeric())
        }
        None => false,
    }
}

// ============================================================
// 测试（Task 8 Step 1）：一律 tempdir / 合成数据，零真实数据目录接触。
// Windows 语义以参数注入，darwin 上全分支可测。
// ============================================================
#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::content::SessionMessage;

    /// content.rs 的构造器是私有的——测试本地直接按字段构造（字段全 pub，勿改生产可见性）
    fn tool_call(args: &str) -> SessionMessage {
        SessionMessage {
            seq: 1,
            role: "assistant".into(),
            kind: "tool-call".into(),
            content: "调用 Write".into(),
            ts: Some(1),
            tool_name: Some("Write".into()),
            tool_args: Some(args.into()),
            collapsed: true,
            event_id: None,
            media: Vec::new(),
            blocks: Vec::new(),
        }
    }

    fn text_msg(kind: &str, content: &str) -> SessionMessage {
        SessionMessage {
            seq: 0,
            role: if kind == "user" { "user" } else { "assistant" }.into(),
            kind: kind.into(),
            content: content.into(),
            ts: Some(1),
            tool_name: None,
            tool_args: None,
            collapsed: kind == "thinking",
            event_id: None,
            media: Vec::new(),
            blocks: Vec::new(),
        }
    }

    #[cfg(target_os = "macos")]
    fn plan_hash_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("project");
        let plans = tmp.path().join(".claude/plans");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&plans).unwrap();
        (tmp, cwd, plans)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn plan_hash_changes_when_same_path_content_changes() {
        let (tmp, cwd, plans) = plan_hash_fixture();
        let path = plans.join("plan.md");
        std::fs::write(&path, "first").unwrap();
        let first = hash_plan_file_bounded(
            "claude",
            cwd.to_str().unwrap(),
            path.to_str().unwrap(),
            Some(tmp.path().to_str().unwrap()),
        )
        .unwrap();
        std::fs::write(&path, "other").unwrap();
        let second = hash_plan_file_bounded(
            "claude",
            cwd.to_str().unwrap(),
            path.to_str().unwrap(),
            Some(tmp.path().to_str().unwrap()),
        )
        .unwrap();
        assert_ne!(first, second);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn plan_hash_rejects_parent_components_even_when_they_resolve_inside_domain() {
        let (tmp, cwd, plans) = plan_hash_fixture();
        std::fs::create_dir(plans.join("nested")).unwrap();
        std::fs::write(plans.join("plan.md"), "plan").unwrap();
        let path = plans.join("nested/../plan.md");
        assert!(hash_plan_file_bounded(
            "claude",
            cwd.to_str().unwrap(),
            path.to_str().unwrap(),
            Some(tmp.path().to_str().unwrap())
        )
        .is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn plan_hash_rejects_tuvis_path_inside_allowed_domain() {
        let (tmp, cwd, plans) = plan_hash_fixture();
        let path = plans.join(".tuvis/plan.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "plan").unwrap();
        assert!(hash_plan_file_bounded(
            "claude",
            cwd.to_str().unwrap(),
            path.to_str().unwrap(),
            Some(tmp.path().to_str().unwrap())
        )
        .is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn plan_hash_rejects_outside_domain_file() {
        let (tmp, cwd, _) = plan_hash_fixture();
        let path = tmp.path().join("other/plan.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "plan").unwrap();
        assert!(hash_plan_file_bounded(
            "claude",
            cwd.to_str().unwrap(),
            path.to_str().unwrap(),
            Some(tmp.path().to_str().unwrap())
        )
        .is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn plan_hash_rejects_final_symlink() {
        let (tmp, cwd, plans) = plan_hash_fixture();
        let target = plans.join("target.md");
        std::fs::write(&target, "plan").unwrap();
        let link = plans.join("link.md");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(hash_plan_file_bounded(
            "claude",
            cwd.to_str().unwrap(),
            link.to_str().unwrap(),
            Some(tmp.path().to_str().unwrap())
        )
        .is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn plan_hash_rejects_intermediate_symlink() {
        let (tmp, cwd, plans) = plan_hash_fixture();
        let target = plans.join("real");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("plan.md"), "plan").unwrap();
        let link = plans.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(hash_plan_file_bounded(
            "claude",
            cwd.to_str().unwrap(),
            link.join("plan.md").to_str().unwrap(),
            Some(tmp.path().to_str().unwrap())
        )
        .is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn plan_hash_rejects_hard_link() {
        let (tmp, cwd, plans) = plan_hash_fixture();
        let target = plans.join("target.md");
        let link = plans.join("link.md");
        std::fs::write(&target, "plan").unwrap();
        std::fs::hard_link(&target, &link).unwrap();
        assert!(hash_plan_file_bounded(
            "claude",
            cwd.to_str().unwrap(),
            link.to_str().unwrap(),
            Some(tmp.path().to_str().unwrap())
        )
        .is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn plan_hash_rejects_directory() {
        let (tmp, cwd, plans) = plan_hash_fixture();
        let path = plans.join("dir.md");
        std::fs::create_dir(&path).unwrap();
        assert!(hash_plan_file_bounded(
            "claude",
            cwd.to_str().unwrap(),
            path.to_str().unwrap(),
            Some(tmp.path().to_str().unwrap())
        )
        .is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn plan_hash_accepts_exactly_two_mib() {
        let (tmp, cwd, plans) = plan_hash_fixture();
        let path = plans.join("limit.md");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(2 * 1024 * 1024)
            .unwrap();
        assert!(hash_plan_file_bounded(
            "claude",
            cwd.to_str().unwrap(),
            path.to_str().unwrap(),
            Some(tmp.path().to_str().unwrap())
        )
        .is_ok());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn plan_hash_rejects_two_mib_plus_one_byte() {
        let (tmp, cwd, plans) = plan_hash_fixture();
        let path = plans.join("over-limit.md");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(2 * 1024 * 1024 + 1)
            .unwrap();
        assert!(hash_plan_file_bounded(
            "claude",
            cwd.to_str().unwrap(),
            path.to_str().unwrap(),
            Some(tmp.path().to_str().unwrap())
        )
        .is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn plan_hash_rejects_oversized_file() {
        let (tmp, cwd, plans) = plan_hash_fixture();
        let path = plans.join("large.md");
        // 稀疏文件避免分配大块内存；具体上限尚未提供。
        std::fs::File::create(&path)
            .unwrap()
            .set_len(1024 * 1024 * 1024)
            .unwrap();
        assert!(hash_plan_file_bounded(
            "claude",
            cwd.to_str().unwrap(),
            path.to_str().unwrap(),
            Some(tmp.path().to_str().unwrap())
        )
        .is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn plan_hash_rejects_fifo_without_blocking() {
        use std::os::unix::ffi::OsStrExt;
        use std::sync::mpsc;
        use std::time::Duration;

        let (tmp, cwd, plans) = plan_hash_fixture();
        let fifo = plans.join("fifo.md");
        let name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let rejected = hash_plan_file_bounded(
                "claude",
                cwd.to_str().unwrap(),
                fifo.to_str().unwrap(),
                Some(tmp.path().to_str().unwrap()),
            )
            .is_err();
            let _ = tx.send(rejected);
        });
        assert!(rx
            .recv_timeout(Duration::from_secs(2))
            .expect("FIFO 摘要调用发生阻塞"));
    }

    // ==== read_file_safe ====

    #[test]
    fn read_file_safe_allows_file_inside_cwd() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("hello.txt");
        std::fs::write(&f, "hello mam").unwrap();
        let (bytes, mime) = read_file_safe(
            tmp.path().to_str().unwrap(),
            f.to_str().unwrap(),
            Some(tmp.path().to_str().unwrap()),
        )
        .unwrap();
        assert_eq!(bytes, b"hello mam");
        assert_eq!(mime, "text/plain");
    }

    #[test]
    fn read_file_safe_resolves_relative_path_against_cwd() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("src")).unwrap();
        std::fs::write(tmp.path().join("src").join("m.rs"), "fn main() {}").unwrap();
        let (bytes, mime) = read_file_safe(
            tmp.path().to_str().unwrap(),
            "src/m.rs",
            Some(tmp.path().to_str().unwrap()),
        )
        .unwrap();
        assert_eq!(bytes, b"fn main() {}");
        assert_eq!(mime, "text/rust");
    }

    #[test]
    fn read_file_safe_rejects_missing_and_dir() {
        // M5 P2-a 全盘语义：cwd 外真实文件**放行**（见 allows_outside_project 测试）；
        // 本测试聚焦「不存在 / 目录 / 空参」三类结构性拒绝
        let outer = tempfile::tempdir().unwrap();
        let proj = outer.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let cwd = proj.to_str().unwrap();
        // (1) 不存在（../ 相对形态与绝对形态一致：NotFound）
        let r = read_file_safe(cwd, "../nope.txt", None);
        assert_eq!(r.unwrap_err(), FileRejectReason::NotFound);
        // (2) 目录（canonicalize 成功但非常规文件）
        let r = read_file_safe(cwd, ".", Some(cwd));
        assert_eq!(r.unwrap_err(), FileRejectReason::NotFile);
        // (3) 空参
        assert_eq!(
            read_file_safe(cwd, "  ", Some(cwd)).unwrap_err(),
            FileRejectReason::NotFound
        );
    }

    #[test]
    fn read_file_safe_reports_invalid_target_as_io() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().to_str().unwrap();
        assert_eq!(
            read_file_safe(cwd, "invalid\0target.txt", None).unwrap_err(),
            FileRejectReason::Io
        );
    }

    #[test]
    fn read_file_safe_reports_invalid_cwd_as_io() {
        assert_eq!(
            read_file_safe("invalid\0cwd", "hello.txt", None).unwrap_err(),
            FileRejectReason::Io
        );
    }

    #[test]
    fn read_file_safe_reports_missing_cwd_as_not_found() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing-cwd");
        assert_eq!(
            read_file_safe(missing.to_str().unwrap(), "hello.txt", None).unwrap_err(),
            FileRejectReason::NotFound
        );
    }

    #[test]
    fn read_file_safe_reports_removal_after_stat_as_not_found() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("removed.txt");
        std::fs::write(&file, b"preview").unwrap();
        let _guard = install_stat_read_mutator(Some(std::rc::Rc::new(|path| {
            std::fs::remove_file(path).unwrap();
        })));
        assert_eq!(
            read_file_safe(tmp.path().to_str().unwrap(), file.to_str().unwrap(), None).unwrap_err(),
            FileRejectReason::NotFound
        );
    }

    #[test]
    fn permission_denied_io_error_serializes_as_permission_denied() {
        let error = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let reason = FileRejectReason::from(error);
        assert_eq!(serde_json::to_value(reason).unwrap(), "permission_denied");
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "需要临时目录所在卷支持 Windows ACL"]
    fn read_file_safe_reports_windows_acl_read_denial() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().to_str().unwrap();
        let file = tmp.path().join("denied.txt");
        std::fs::write(&file, b"preview").unwrap();
        // 仅拒绝此文件的读取数据权限；保留 ACL 修改权限以便恢复。
        let deny = std::process::Command::new("icacls.exe")
            .arg(&file)
            .args(["/deny", "*S-1-1-0:(RD)"])
            .status()
            .unwrap();
        let reads = std::panic::catch_unwind(|| {
            let os_result = std::fs::File::open(&file).map(|_| ());
            let preview_result = read_file_safe(cwd, "denied.txt", None);
            (os_result, preview_result)
        });
        let restore = std::process::Command::new("icacls.exe")
            .arg(&file)
            .args(["/remove:d", "*S-1-1-0"])
            .status()
            .unwrap();
        assert!(deny.success(), "设置临时文件 ACL 失败");
        assert!(restore.success(), "恢复临时文件 ACL 失败");
        assert_eq!(std::fs::read(&file).unwrap(), b"preview");
        tmp.close().unwrap();
        let (os_result, preview_result) = match reads {
            Ok(results) => results,
            Err(panic) => std::panic::resume_unwind(panic),
        };
        assert_eq!(
            os_result.unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            serde_json::to_value(preview_result.unwrap_err()).unwrap(),
            "permission_denied"
        );
    }

    /// T09 Minor：OS 错误按类型映射——权限不足不得冒充「不存在」。
    #[test]
    fn fs_error_reason_keeps_not_found_permission_and_io_distinct() {
        use std::io::{Error, ErrorKind};
        assert_eq!(
            fs_error_reason(&Error::from(ErrorKind::NotFound)),
            FileRejectReason::NotFound
        );
        assert_eq!(
            fs_error_reason(&Error::from(ErrorKind::PermissionDenied)),
            FileRejectReason::PermissionDenied
        );
        assert_eq!(
            fs_error_reason(&Error::from(ErrorKind::Other)),
            FileRejectReason::Io
        );
        // 对外原因码：permission_denied 与 not_found 可区分（前端据此给不同文案）
        assert_eq!(
            serde_json::to_string(&FileRejectReason::PermissionDenied).unwrap(),
            "\"permission_denied\""
        );
    }

    /// T09 Minor 真机分支：目录不可遍历时 canonicalize 报权限不足，而不是「不存在」。
    /// root 会绕过权限位（此时 result 为 Ok），故仅在环境确实拒绝时断言原因码。
    #[cfg(unix)]
    #[test]
    fn read_file_safe_reports_permission_denied_for_inaccessible_directory() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("locked");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("secret.txt"), "x").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        let result = read_file_safe(tmp.path().to_str().unwrap(), "locked/secret.txt", None);
        // 恢复权限（tempdir Drop 需要遍历/删除）
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        if let Err(reason) = result {
            assert_eq!(reason, FileRejectReason::PermissionDenied);
        }
    }

    /// 文本、常见图片与 TIFF 共用 20 MiB：limit−1 / limit 可完整读取，limit+1 拒绝。
    #[test]
    fn read_file_safe_enforces_unified_20_mib_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().to_str().unwrap();
        for (name, expected_mime) in [
            ("big.txt", "text/plain"),
            ("pic.png", "image/png"),
            ("scan.tiff", "image/tiff"),
            ("scan.tif", "image/tiff"),
        ] {
            let path = tmp.path().join(name);
            for size in [MAX_PREVIEW_BYTES - 1, MAX_PREVIEW_BYTES] {
                std::fs::write(&path, vec![b'a'; size as usize]).unwrap();
                let (bytes, mime) = read_file_safe(cwd, path.to_str().unwrap(), Some(cwd)).unwrap();
                assert_eq!(
                    bytes.len(),
                    size as usize,
                    "{name} 的 {size} 字节必须完整可读"
                );
                assert_eq!(mime, expected_mime, "{name} 的 MIME 不得漂移");
            }
            std::fs::write(&path, vec![b'a'; MAX_PREVIEW_BYTES as usize + 1]).unwrap();
            assert_eq!(
                read_file_safe(cwd, path.to_str().unwrap(), Some(cwd)).unwrap_err(),
                FileRejectReason::TooLarge,
                "{name} 超过上限一字节必须拒绝"
            );
        }
    }

    /// A5.2（F7）增长场景：小文件创建 → 复制引用 → 追加至超限 → read_file_safe
    /// → TooLarge 且无字节返回（无空成功）。有界读取（File::take(max+1)）下
    /// stat 后增长在读侧被截断探测（超过 max+1 即 TooLarge，无需外部时序缝）。
    #[test]
    fn read_file_safe_rejects_growth_beyond_cap_after_stat() {
        // A5.2（终审 Minor）：经 stat→read 定序缝的真实「读取时增长」覆盖——
        // 调用前文件恰在上限内（stat 可见通过），缝内在读取前追加超限，
        // 断言有界读取在读侧截断探测为 TooLarge 且无字节返回。
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().to_str().unwrap();
        let txt = tmp.path().join("grow.txt");
        std::fs::write(&txt, vec![b'a'; MAX_PREVIEW_BYTES as usize]).unwrap();
        {
            let grown = txt.clone();
            let _guard = install_stat_read_mutator(Some(std::rc::Rc::new(move |_| {
                let bigger: Vec<u8> = vec![b'a'; MAX_PREVIEW_BYTES as usize + 1];
                let _ = std::fs::write(&grown, bigger);
            })));
            match read_file_safe(cwd, txt.to_str().unwrap(), Some(cwd)) {
                Err(FileRejectReason::TooLarge) => {}
                Err(other) => panic!("stat 后增长超限必须 TooLarge，实际 {other:?}"),
                Ok((bytes, _)) => panic!(
                    "stat 后增长超限必须拒绝且无字节返回，实际返回 {} 字节",
                    bytes.len()
                ),
            }
        }
        // 图片也走同一 20 MiB 上限（缝内追加）。
        let png = tmp.path().join("grow.png");
        std::fs::write(&png, vec![0u8; MAX_PREVIEW_BYTES as usize]).unwrap();
        {
            let grown = png.clone();
            let _guard = install_stat_read_mutator(Some(std::rc::Rc::new(move |_| {
                let bigger: Vec<u8> = vec![0u8; MAX_PREVIEW_BYTES as usize + 1];
                let _ = std::fs::write(&grown, bigger);
            })));
            match read_file_safe(cwd, png.to_str().unwrap(), Some(cwd)) {
                Err(FileRejectReason::TooLarge) => {}
                Err(other) => panic!("图片 stat 后增长超限必须 TooLarge，实际 {other:?}"),
                Ok((bytes, _)) => panic!(
                    "图片 stat 后增长超限必须拒绝且无字节返回，实际返回 {} 字节",
                    bytes.len()
                ),
            }
        }
    }

    /// A5.2（F7）：实际读取硬上限合同。
    /// 合同点 = stat 后增长超限明确拒绝（读后 bytes.len() > max → TooLarge）；
    /// 可观察面 = 当前实现 stat 与 `fs::read` 为相邻 syscall 且无注入缝（外部
    /// 时序不可控），故本用例钉住可达面（恰上限完整可读 / stat 可见超限明确
    /// 拒绝 TooLarge / 非空文件无空成功）；stat 后增长的注入形态留待实现侧
    /// 补缝（读后上限校验）后以同形样本转 RED→GREEN。
    /// 既有回归面（不重写断言，仅名称核对）：`read_file_safe_enforces_unified_20_mib_limit`
    /// （统一上限三点样本）、`read_file_safe_allows_outside_project_and_home`
    /// （原限制目录隔离已取消、普通文件可读）；认证/响应头（CSP/nosniff/
    /// no-store）/HTML iframe 沙箱/D21 创建路径保护由 codex_ipc_remote 集成面
    /// 既有用例覆盖（file 端点统一 403 + reason 序列化）。
    #[test]
    fn read_file_safe_f7_hard_cap_contract() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().to_str().unwrap();
        // 恰上限：可读且读取字节数 == stat 尺寸（实际读取有限）。
        let txt = tmp.path().join("exact.txt");
        std::fs::write(&txt, vec![b'a'; MAX_PREVIEW_BYTES as usize]).unwrap();
        let (bytes, _) = read_file_safe(cwd, txt.to_str().unwrap(), Some(cwd)).unwrap();
        assert_eq!(bytes.len(), MAX_PREVIEW_BYTES as usize, "恰上限完整可读");
        assert!(!bytes.is_empty(), "非空文件无空成功");
        // 上限 + 1（stat 可见）：明确 TooLarge（非 Io/NotFound 误报）。
        std::fs::write(&txt, vec![b'a'; MAX_PREVIEW_BYTES as usize + 1]).unwrap();
        assert_eq!(
            read_file_safe(cwd, txt.to_str().unwrap(), Some(cwd)).unwrap_err(),
            FileRejectReason::TooLarge,
            "stat 可见超限明确拒绝（TooLarge）"
        );
        // 图片同样为 20 MiB 恰上限 / +1。
        let png = tmp.path().join("exact.png");
        std::fs::write(&png, vec![0u8; MAX_PREVIEW_BYTES as usize]).unwrap();
        let (bytes, mime) = read_file_safe(cwd, png.to_str().unwrap(), Some(cwd)).unwrap();
        assert_eq!(bytes.len(), MAX_PREVIEW_BYTES as usize);
        assert_eq!(mime, "image/png");
        std::fs::write(&png, vec![0u8; MAX_PREVIEW_BYTES as usize + 1]).unwrap();
        assert_eq!(
            read_file_safe(cwd, png.to_str().unwrap(), Some(cwd)).unwrap_err(),
            FileRejectReason::TooLarge
        );
    }

    /// 全盘放开（2026-09-18 用户裁决）：项目外 / 主目录外的文件**放行**——
    /// 经常需要查看/参考项目目录外文件（微信目录附件等实测场景）；
    /// 访问门槛 = PIN + 设备 cookie，路径级防线收敛为敏感目录黑名单
    #[test]
    fn read_file_safe_allows_outside_project_and_home() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let proj = home.join("Desktop").join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let dl = home.join("Downloads");
        std::fs::create_dir_all(&dl).unwrap();
        let pic = dl.join("trip-share.png");
        std::fs::write(&pic, b"\x89PNG").unwrap();
        let cwd = proj.to_str().unwrap();

        // 主目录内、项目目录外（Downloads）→ 放行
        let (bytes, mime) =
            read_file_safe(cwd, pic.to_str().unwrap(), Some(home.to_str().unwrap()))
                .unwrap_or_else(|e| panic!("主目录内文件必须放行: {e:?}"));
        assert_eq!(bytes, b"\x89PNG");
        assert_eq!(mime, "image/png");

        // 反斜杠形态路径（Windows 会话里 toolArgs 记录的形态）同样放行。
        // 仅 Windows 跑：Linux 下反斜杠是合法文件名字符，此检查不适用
        if cfg!(windows) {
            let win_style = pic.to_string_lossy().replace('/', "\\");
            assert!(
                read_file_safe(cwd, &win_style, Some(home.to_str().unwrap())).is_ok(),
                "反斜杠路径必须与正斜杠同判"
            );
        }

        // 主目录之外（同级另一棵树的文件）→ **同样放行**（全盘语义）
        let outside = tmp.path().join("outside.txt");
        std::fs::write(&outside, "x").unwrap();
        let (bytes, _) =
            read_file_safe(cwd, outside.to_str().unwrap(), Some(home.to_str().unwrap()))
                .unwrap_or_else(|e| panic!("全盘语义下主目录外文件必须放行: {e:?}"));
        assert_eq!(bytes, b"x");
        // home=None ⇒ 基准不可用 → 全段保守匹配分支：outside.txt 不含敏感段，
        // 故仍可读（全盘语义不变；黑名单对含敏感段路径照拒——见
        // sensitive_check_still_applies_when_home_base_unusable）
        let r = read_file_safe(cwd, outside.to_str().unwrap(), None);
        assert!(r.is_ok(), "home=None 不再构成边界（全盘语义）");
    }

    /// MASTER-PLAN §0.2〔D22〕：预览不再按目录或凭据名称限制普通文件。
    #[test]
    fn read_file_safe_allows_sensitive_dirs_inside_home_after_d22() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let project = home.join("Desktop/proj");
        std::fs::create_dir_all(&project).unwrap();
        let cwd = project.to_str().unwrap();
        let home = home.to_str().unwrap();
        for dir in [
            ".ssh",
            ".aws",
            ".gnupg",
            ".tuvis",
            ".claude",
            ".codex",
            ".kimi-code",
            ".zcode",
            ".dsh",
            ".config",
            ".docker",
            ".kube",
            ".npmrc",
            ".ssh2",
        ] {
            let dir = Path::new(home).join(dir);
            std::fs::create_dir(&dir).unwrap();
            let file = dir.join("id_rsa");
            std::fs::write(&file, b"fixture").unwrap();
            assert_eq!(
                read_file_safe(cwd, file.to_str().unwrap(), Some(home))
                    .unwrap()
                    .0,
                b"fixture"
            );
            assert_eq!(
                read_file_safe(cwd, dir.to_str().unwrap(), Some(home)).unwrap_err(),
                FileRejectReason::NotFile
            );
        }
    }

    /// MASTER-PLAN §0.2〔D22〕：预览不再按目录或凭据名称限制普通文件。
    #[test]
    fn read_file_safe_allows_files_without_usable_home_after_d22() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".ssh")).unwrap();
        std::fs::write(tmp.path().join(".ssh/id_rsa"), b"fixture").unwrap();
        std::fs::write(tmp.path().join("notes.txt"), b"fixture").unwrap();
        let missing_home = tmp.path().join("missing-home");
        let cwd = tmp.path().to_str().unwrap();
        for home in [None, Some(missing_home.to_str().unwrap())] {
            for path in [".ssh/id_rsa", "notes.txt"] {
                assert_eq!(read_file_safe(cwd, path, home).unwrap().0, b"fixture");
            }
            assert_eq!(
                read_file_safe(cwd, ".ssh/missing", home).unwrap_err(),
                FileRejectReason::NotFound
            );
        }
    }

    /// MASTER-PLAN §0.2〔D22〕：预览不再按目录或凭据名称限制普通文件。
    #[cfg(target_os = "macos")]
    #[test]
    fn firmlink_alias_previews_regular_files_after_d22() {
        let tmp = tempfile::tempdir().unwrap();
        // 先解析 /var 符号链接，再构造实际存在的 APFS Data 卷别名。
        let home = tmp.path().canonicalize().unwrap();
        std::fs::create_dir(home.join(".ssh")).unwrap();
        let home = home.to_str().unwrap();
        let alias = |tail: &str| format!("/System/Volumes/Data{home}/{tail}");
        for path in [".ssh/id_rsa", "ok.txt"] {
            std::fs::write(Path::new(home).join(path), b"fixture").unwrap();
            assert!(Path::new(&alias(path)).is_file());
            assert_eq!(
                read_file_safe(home, &alias(path), Some(home)).unwrap().0,
                b"fixture"
            );
        }
        assert_eq!(
            read_file_safe(home, &alias(".ssh"), Some(home)).unwrap_err(),
            FileRejectReason::NotFile
        );
    }

    /// firmlink 前缀折叠纯函数锁（跨平台——CI 只有 ubuntu 跑 `cargo test`，
    /// `#[cfg(target_os = "macos")]` 的端到端锁在 CI 永不执行，2026-09-18 复核
    /// Important）：别名形态折叠、恒等形态原样、挂载点本身归根。
    #[test]
    fn fold_data_volume_alias_folds_prefix_and_keeps_others() {
        // 别名形态 → 折叠为主目录字面
        assert_eq!(
            fold_data_volume_alias(Path::new("/System/Volumes/Data/Users/u/.ssh/id_rsa")),
            Path::new("/Users/u/.ssh/id_rsa")
        );
        // 恒等：非前缀路径原样返回
        assert_eq!(
            fold_data_volume_alias(Path::new("/Users/u/.ssh/id_rsa")),
            Path::new("/Users/u/.ssh/id_rsa")
        );
        // 挂载点本身 → 根
        assert_eq!(
            fold_data_volume_alias(Path::new("/System/Volumes/Data")),
            Path::new("/")
        );
    }

    /// Codex 生成图可从文件池打开，读取沿用 D22。
    #[test]
    fn codex_generated_images_appear_in_file_pool_and_are_previewable() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let dir = home.join(".codex/generated_images").join("thread-uuid");
        std::fs::create_dir_all(&dir).unwrap();
        let img = dir.join("exec-abc.png");
        // 最小 PNG 头即可：列表只校验存在，预览按 mime 嗅探
        std::fs::write(&img, b"\x89PNG\r\n\x1a\n").unwrap();

        let (files, truncated) =
            extract_file_paths_with_env(home, None, None, "codex", "thread-uuid", 200);
        assert!(!truncated);
        let hit = files
            .iter()
            .find(|f| f.path.ends_with("exec-abc.png"))
            .unwrap_or_else(|| panic!("生成图必须进文件池：{files:?}"));
        assert_eq!(hit.origin, FileOrigin::SessionArtifact, "不能冒充用户上传");

        let (bytes, mime) = read_file_safe(
            tmp.path().to_str().unwrap(),
            hit.path.as_str(),
            Some(home.to_str().unwrap()),
        )
        .expect("生成的 PNG 可按 D22 预览");
        assert_eq!(mime, "image/png");
        assert_eq!(bytes, b"\x89PNG\r\n\x1a\n");
    }

    /// MASTER-PLAN §0.2〔D22〕：预览不再按目录或凭据名称限制普通文件。
    #[test]
    fn plan_subtrees_need_no_preview_exemption_after_d22() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().to_str().unwrap();
        for relative in [
            ".claude/plans/plan.md",
            ".claude/plans-x/plan.md",
            ".codex/plans/nested/plan.md",
            ".codex/generated_images/thread/image.png",
            ".codex/generated_images-x/thread/image.png",
            ".kimi-code/sessions/workdir/session/agents/main/plans/plan.md",
            ".kimi-code/x/y/agents/main/plans/plan.md",
            ".kimi-code/sessions/workdir/agents/main/plans/plan.md",
            ".config/agents/main/plans/report.md",
            "notes.md",
        ] {
            let path = tmp.path().join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"fixture").unwrap();
            assert_eq!(
                read_file_safe(home, relative, Some(home)).unwrap().0,
                b"fixture"
            );
        }
        assert_eq!(
            read_file_safe(home, ".claude/plans", Some(home)).unwrap_err(),
            FileRejectReason::NotFile
        );
    }

    /// MASTER-PLAN §0.2〔D22〕：预览不再按目录或凭据名称限制普通文件。
    #[test]
    fn env_files_and_examples_are_readable_after_d22() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().to_str().unwrap();
        for name in [".env.example", "env.example", ".env", ".env.local"] {
            std::fs::write(tmp.path().join(name), b"fixture").unwrap();
            assert_eq!(
                read_file_safe(home, name, Some(home)).unwrap().0,
                b"fixture"
            );
        }
        assert_eq!(
            read_file_safe(home, ".env.missing", Some(home)).unwrap_err(),
            FileRejectReason::NotFound
        );
    }

    #[test]
    fn mime_from_ext_covers_brief_list_and_falls_back() {
        assert_eq!(mime_from_ext("md"), "text/markdown");
        // 2026-10-13 质量评审 Important 2：白名单收了 .markdown，mime 表却只认 md，
        // 导致 .markdown 产物回落 text/plain（前端 showMarkdown 读载荷 mime 字段）
        assert_eq!(mime_from_ext("markdown"), "text/markdown");
        assert_eq!(mime_from_ext("rs"), "text/rust");
        assert_eq!(mime_from_ext("ts"), "text/typescript");
        assert_eq!(mime_from_ext("tsx"), "text/typescript");
        assert_eq!(mime_from_ext("js"), "text/javascript");
        assert_eq!(mime_from_ext("py"), "text/python");
        assert_eq!(mime_from_ext("png"), "image/png");
        assert_eq!(mime_from_ext("jpg"), "image/jpeg");
        assert_eq!(mime_from_ext("gif"), "image/gif");
        assert_eq!(mime_from_ext("svg"), "image/svg+xml");
        assert_eq!(mime_from_ext("json"), "application/json");
        // Task 8 评审 Minor①：yaml/yml 从 toml 拆出，不再误标 text/toml
        assert_eq!(mime_from_ext("toml"), "text/toml");
        assert_eq!(mime_from_ext("yaml"), "text/yaml");
        assert_eq!(mime_from_ext("yml"), "text/yaml");
        // 会话产物批（2026-10-13）：html/htm 此前在 mime 表漏注册（事实），本轮补上
        // text/html。前端 html 沙箱分支按**扩展名**判定（FilePreview.tsx 的 segKind），
        // 不读 mime；注册的实际作用面是预览载荷（GET /m/api/v1/file，JSON
        // {content, mime, size}）的 mime 字段与前端测试夹具口径
        assert_eq!(mime_from_ext("html"), "text/html");
        assert_eq!(mime_from_ext("htm"), "text/html");
        assert_eq!(mime_from_ext(""), "text/plain");
        assert_eq!(mime_from_ext("unknownxyz"), "text/plain");
        // 大写扩展名（IMG.PNG 实测形态）不误判为文本
        assert_eq!(mime_from_ext("PNG"), "image/png");
        assert_eq!(mime_from_ext("tif"), "image/tiff");
        assert_eq!(mime_from_ext("TIFF"), "image/tiff");
    }

    /// 产物扩展名白名单（纯函数）：可预览类放行、二进制交换格式与无扩展名拒绝、
    /// 大小写不敏感（Windows 实测形态 .MD）
    #[test]
    fn artifact_ext_allowlist_filters_previewable_kinds_only() {
        assert!(artifact_ext_allowed("C:/u/report.md"));
        assert!(artifact_ext_allowed("C:/u/chart.svg"));
        assert!(artifact_ext_allowed("C:/u/data.csv"));
        assert!(artifact_ext_allowed("C:/u/page.HTML"), "大小写不敏感");
        assert!(
            !artifact_ext_allowed("C:/u/report.pdf"),
            "二进制交换格式暂不上"
        );
        assert!(!artifact_ext_allowed("C:/u/archive.xlsx"));
        assert!(!artifact_ext_allowed("C:/u/noext"), "无扩展名不是产物候选");
        assert!(
            !artifact_ext_allowed("https://x.com/a.md"),
            "URL 候选由 is_path_candidate 排除，白名单双保险"
        );
        // Windows 原生分隔符形态：本批黄金案例（报告产物）就是反斜杠路径，
        // rsplit 双分隔符分支此前零断言
        assert!(
            artifact_ext_allowed(r"C:\Users\u\Desktop\报告.md"),
            "Windows 原生分隔符形态"
        );
        assert!(artifact_ext_allowed("C:/u/mod.mjs"));
        assert!(artifact_ext_allowed("C:/u/main.cc"));
        assert!(artifact_ext_allowed("C:/u/lib.hpp"));

        // 漂移锁：mime 表已知扩展必须全部在白名单内（两表同文件却各自手写，
        // 靠人眼维护必然漂移——评审 Important 1 的根因）
        for ext in [
            "md", "markdown", "html", "htm", "rs", "ts", "tsx", "js", "mjs", "cjs", "jsx", "py",
            "go", "java", "c", "h", "cpp", "cc", "hpp", "css", "sh", "toml", "yaml", "yml", "json",
            "png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "ico",
        ] {
            assert!(
                artifact_ext_allowed(&format!("C:/u/x.{ext}")),
                "mime 表扩展名 {ext} 未进白名单（漂移）"
            );
        }
    }

    // ==== path_within_semantics（Windows 语义注入，darwin 全分支可测）====

    #[test]
    fn path_within_unix_semantics_with_boundary() {
        assert!(path_within_semantics("/a/b/c", "/a/b", false));
        assert!(
            path_within_semantics("/a/b", "/a/b", false),
            "自身包含自身（目录拒绝由 is_file 兜）"
        );
        assert!(
            path_within_semantics("/a/x", "/", false),
            "根包含一切绝对路径"
        );
        // 分隔符边界：/ab 不在 /a 之下
        assert!(!path_within_semantics("/ab", "/a", false));
        assert!(!path_within_semantics("/a/b", "/a/c", false));
        assert!(
            !path_within_semantics("/a/b", "", false),
            "空祖先不含任何路径"
        );
        // 相对路径形态不误判（canonicalize 后不会出现，防御性只判字面）
        assert!(!path_within_semantics("a/b", "/a", false));
    }

    #[test]
    fn path_within_windows_semantics_strips_verbatim_and_case_insensitive() {
        // verbatim 前缀剥离 + 大小写不敏感（canonicalize 恒返 \\?\ 形态 vs 字面 cwd）
        assert!(path_within_semantics(
            r"\\?\C:\proj\src\m.rs",
            r"C:\proj",
            true
        ));
        assert!(path_within_semantics(
            r"C:\proj\src\m.rs",
            r"\\?\C:\PROJ",
            true
        ));
        // UNC 形态还原
        assert!(path_within_semantics(
            r"\\?\UNC\server\share\x.txt",
            r"\\server\share",
            true
        ));
        // 边界：C:\proj2 不在 C:\proj 之下
        assert!(!path_within_semantics(r"\\?\C:\proj2\a", r"C:\proj", true));
        assert!(!path_within_semantics(r"\\?\D:\proj\a", r"C:\proj", true));
        // 尾部分隔符的祖先
        assert!(path_within_semantics(r"\\?\C:\proj\a", r"C:\proj\", true));
    }

    // ==== extract_paths_from_messages ====

    #[test]
    fn extract_collects_known_keys_recursively_and_dedups_in_order() {
        let msgs = vec![
            text_msg("user", "帮我改"),
            tool_call(r#"{"file_path":"/tmp/proj/src/a.rs","content":"x"}"#),
            tool_call(r#"{"command":"cat","path":"/tmp/proj/src/a.rs"}"#), // 同路径去重
            tool_call(
                r#"{"edits":[{"filename":"/tmp/proj/src/b.rs"},{"path":{"file_path":"/tmp/proj/lib/c.py"}}]}"#,
            ),
            tool_call(r#"{"abs_path":"/tmp/proj/README.md"}"#),
            text_msg("assistant", "done"), // 非 tool-call 忽略
        ];
        // 全部同 seq（tool_call 夹具默认 seq=1）→ 稳定排序下保持插入序
        assert_eq!(
            paths_of(&extract_paths_from_messages(&msgs)),
            vec![
                "/tmp/proj/src/a.rs".to_string(),
                "/tmp/proj/src/b.rs".to_string(),
                "/tmp/proj/lib/c.py".to_string(),
                "/tmp/proj/README.md".to_string(),
            ],
            "命中键递归收集 + 去重（按最后出现序稳定）"
        );
    }

    #[test]
    fn extract_skips_non_path_values() {
        let msgs = vec![
            // 命中键但值不是路径候选：URL / 纯词 / 换行串 / 空
            tool_call(r#"{"path":"https://example.com/x.rs"}"#),
            tool_call(r#"{"path":"main"}"#),
            tool_call(r#"{"path":"line1\nline2.rs"}"#),
            tool_call(r#"{"path":""}"#),
            tool_call(r#"{"path":42}"#),
            tool_call(r#"{"cmd":"ls -la /etc"}"#), // 非命中键不下手
            tool_call("not-json"),                 // 参数损坏
            tool_call(r#"{}"#),                    // 无参数对象
        ];
        // "main" 无分隔符无扩展名 → 排除；其余全部排除 → 空表
        assert!(extract_paths_from_messages(&msgs).is_empty());
    }

    /// T1 计划一等消息（kind="plan"）：落 `absorb_messages` 的 `_ => {}` 兜底分支——
    /// 不进文件面板、不 panic。计划 markdown 正文里即使出现路径样串（改计划常引用
    /// 待改文件）也不得误收——计划不是文件操作；同流 tool-call 照常提取（行为面无
    /// 回归的对照：旧 ExitPlanMode tool-call 的 plan 参数本就抽不出路径，见
    /// PATH_KEYS 无 plan 键）
    #[test]
    fn plan_messages_neither_panic_nor_produce_file_entries() {
        let plan = SessionMessage {
            seq: 2,
            role: "assistant".into(),
            kind: "plan".into(),
            content: "# 计划\n\n- 修改 /tmp/proj/src/plan-target.rs\n- 新建 /tmp/proj/new.rs"
                .into(),
            ts: Some(1),
            tool_name: Some("ExitPlanMode".into()),
            tool_args: None,
            collapsed: false,
            event_id: None,
            media: Vec::new(),
            blocks: Vec::new(),
        };
        // 纯 plan 流：无条目、不 panic
        assert!(extract_paths_from_messages(std::slice::from_ref(&plan)).is_empty());
        // 混合流：tool-call 照常提取，plan 不干扰（顺序、条数不受影响）
        let msgs = vec![tool_call(r#"{"file_path":"/tmp/proj/src/a.rs"}"#), plan];
        assert_eq!(
            paths_of(&extract_paths_from_messages(&msgs)),
            vec!["/tmp/proj/src/a.rs".to_string()]
        );
    }

    #[test]
    fn extract_accepts_relative_paths_and_bare_filenames_with_ext() {
        let msgs = vec![
            tool_call(r#"{"file_path":"src/lib/util.ts"}"#),
            tool_call(r#"{"path":"Cargo.toml"}"#),
        ];
        assert_eq!(
            paths_of(&extract_paths_from_messages(&msgs)),
            vec!["src/lib/util.ts".to_string(), "Cargo.toml".to_string()],
            "相对路径与裸扩展名文件名都是候选（端点侧按 cwd 解析相对路径）"
        );
    }

    /// FileEntry 列表 → 路径列表（既有用例断言适配助手）
    fn paths_of(entries: &[FileEntry]) -> Vec<String> {
        entries.iter().map(|e| e.path.clone()).collect()
    }

    // ==== extract_paths_from_messages（M3+ 文件面板：FileEntry 富化）====

    /// M3+ 文件面板：出现序/hits/最后原始形态
    /// - 同一文件 3 次（seq 2/7/9）→ hits=3、last_seq=9、path=最后一次的原始形态；
    /// - 多文件按 last_seq 降序（最近出现的文件在上）
    #[test]
    fn extract_entries_track_hits_last_seq_and_last_shape() {
        let mut msgs: Vec<SessionMessage> = Vec::new();
        let mut push = |seq: i64, args: &str| {
            let mut m = tool_call(args);
            m.seq = seq;
            m.ts = Some(seq * 100);
            msgs.push(m);
        };
        push(2, r#"{"path":"/p/a.rs"}"#);
        push(4, r#"{"path":"/p/b.md"}"#);
        push(7, r#"{"file_path":"/p/a.rs"}"#);
        push(9, r#"{"abs_path":"/p/a.rs","other":"x"}"#);

        let entries = extract_paths_from_messages(&msgs);
        assert_eq!(
            entries.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
            vec!["/p/a.rs", "/p/b.md"],
            "按 last_seq 降序（a 最后出现于 9，b 于 4）"
        );
        let a = &entries[0];
        assert_eq!(a.hits, 3, "同一文件三次出现");
        assert_eq!(a.last_seq, 9, "取最后出现的 seq");
        assert_eq!(a.last_ts, Some(900), "取最后出现的 ts");
        let b = &entries[1];
        assert_eq!(b.hits, 1);
        assert_eq!(b.last_seq, 4);
        assert_eq!(b.last_ts, Some(400));
    }

    /// M3+ 文件面板（2026-09-16 用户裁决）：区分「已改写」与「仅读过」。
    /// 判定依据 = 触达该文件的工具名是否属于读类白名单；只要有一次
    /// 写类工具（Edit/Write/apply_patch…）触达即 modified=true。
    /// 前端据此把仅读过的文件名渲成常规色（仍是超链接）
    #[test]
    fn extract_entries_track_modified_vs_readonly() {
        // (1) 仅 Read → modified=false（tool_call 夹具默认名是 Write，须显式改）
        let mut read_msg = tool_call(r#"{"file_path":"/p/read.rs"}"#);
        read_msg.tool_name = Some("Read".into());
        let read_only = vec![read_msg];
        let entries = extract_paths_from_messages(&read_only);
        assert_eq!(entries.len(), 1);
        assert!(!entries[0].modified, "只有 Read 触达的文件应标为未改写");

        // (2) Edit → modified=true
        let mut edit = tool_call(r#"{"file_path":"/p/edited.rs"}"#);
        edit.tool_name = Some("Edit".into());
        let entries = extract_paths_from_messages(&[edit]);
        assert!(entries[0].modified, "Edit 触达的文件应标为已改写");

        // (3) 先读后写 → modified=true（写优先，只要写过就算改写）
        let mut r = tool_call(r#"{"file_path":"/p/both.rs"}"#);
        r.seq = 1;
        r.tool_name = Some("Read".into());
        let mut w = tool_call(r#"{"file_path":"/p/both.rs"}"#);
        w.seq = 2;
        w.tool_name = Some("Write".into());
        let entries = extract_paths_from_messages(&[r, w]);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].modified, "先读后写应判为已改写");
        // 反过来（先写后读）仍是已改写——读过不撤销写过的结论
        let mut r2 = tool_call(r#"{"file_path":"/p/both2.rs"}"#);
        r2.seq = 1;
        r2.tool_name = Some("Read".into());
        let mut w2 = tool_call(r#"{"file_path":"/p/both2.rs"}"#);
        w2.seq = 2;
        w2.tool_name = Some("Write".into());
        let mut r3 = tool_call(r#"{"file_path":"/p/both2.rs"}"#);
        r3.seq = 3;
        r3.tool_name = Some("Read".into());
        assert!(
            extract_paths_from_messages(&[r2, w2, r3])[0].modified,
            "写过之后的读不撤销已改写标记"
        );

        // (4) 工具名缺失（未知形态）→ 保守判为已改写？不——按读类白名单判定，
        //     不在白名单内即视为可能改写（fail-safe：宁可标成改写也不误导用户
        //     以为「只是读过」的安全文件其实是改过的）
        let mut unknown = tool_call(r#"{"file_path":"/p/unknown.rs"}"#);
        unknown.tool_name = None;
        assert!(
            extract_paths_from_messages(&[unknown])[0].modified,
            "工具名缺失时按已改写处理（保守）"
        );

        // (5) 读类白名单：Read / Grep / Glob / view_image / ReadMediaFile 等
        for read_tool in ["Read", "Grep", "Glob", "view_image", "ReadMediaFile"] {
            let mut m = tool_call(r#"{"file_path":"/p/x.rs"}"#);
            m.tool_name = Some(read_tool.to_string());
            assert!(
                !extract_paths_from_messages(&[m])[0].modified,
                "{read_tool} 属读类工具，不得标为已改写"
            );
        }
    }

    /// MASTER-PLAN §0.2〔D22〕：预览不再按目录或凭据名称限制普通文件。
    #[test]
    fn read_file_safe_resolves_relative_paths_from_home_after_d22() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().to_str().unwrap();
        for relative in [".ssh/id_rsa", "Downloads/trip.png"] {
            let path = tmp.path().join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"fixture").unwrap();
            assert_eq!(
                read_file_safe(home, relative, Some(home)).unwrap().0,
                b"fixture"
            );
        }
        assert_eq!(
            read_file_safe(home, ".ssh/missing", Some(home)).unwrap_err(),
            FileRejectReason::NotFound
        );
    }

    /// FileEntry 新增 modified 的 camelCase 序列化契约 + M5 B2 origin snake_case
    /// （2026-10-13 扩为**四池线缆值全锁**）
    #[test]
    fn file_entry_serializes_modified_flag() {
        let e = FileEntry {
            path: "/p/a.rs".into(),
            file_key: None,
            last_seq: 1,
            last_ts: None,
            hits: 1,
            modified: true,
            origin: FileOrigin::ToolWrite,
        };
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v.get("modified").and_then(|b| b.as_bool()), Some(true));
        assert_eq!(
            v.get("origin").and_then(|s| s.as_str()),
            Some("tool_write"),
            "origin 序列化为 snake_case（移动端来源筛选值域）"
        );
        // 第四池线缆契约锁（2026-10-13 最终评审批次）：前端 originLabel / 来源筛选档
        // 按 snake_case 值对接——改名会让徽标静默显示裸 key、筛选档直接筛空。
        // 与 mime 表「漂移回归锁」同类风险，本批此前只锁了后者
        for (origin, wire) in [
            (FileOrigin::User, "user"),
            (FileOrigin::ToolRead, "tool_read"),
            (FileOrigin::ToolWrite, "tool_write"),
            (FileOrigin::SessionArtifact, "session_artifact"),
        ] {
            assert_eq!(
                serde_json::to_value(origin).unwrap(),
                serde_json::json!(wire),
                "FileOrigin 线缆值改了？前端筛选档与徽标文案必须同批更新"
            );
        }
    }

    /// M3+ 归一化比较键去重：`\`→`/`；Windows 语义（参数注入）再小写。
    /// 展示保留**最后一次出现**的原始形态（用户裁决 7）
    #[test]
    fn extract_dedups_via_normalized_key_and_keeps_last_shape() {
        let mut m1 = tool_call(r#"{"path":"C:\\A\\b.md"}"#);
        m1.seq = 1;
        let mut m2 = tool_call(r#"{"path":"C:/a/b.md"}"#);
        m2.seq = 2;
        let msgs = vec![m1, m2];

        // windows=true：反斜杠/大小写归一 → 一行，hits=2，形态取最后一次
        let win = extract_paths_from_messages_with(&msgs, true);
        assert_eq!(win.len(), 1, "Windows 语义下两种形态归一为一个文件");
        assert_eq!(win[0].hits, 2);
        assert_eq!(win[0].path, "C:/a/b.md", "保留最后一次出现的原始形态");

        // windows=false（macOS/Linux）：大小写敏感 → 两行
        let unix = extract_paths_from_messages_with(&msgs, false);
        assert_eq!(unix.len(), 2, "大小写敏感平台不得归一小写差异");
    }

    /// M3+ 归一化键纯函数：分隔符统一 + 平台大小写语义
    #[test]
    fn normalize_key_unifies_separators_and_platform_case() {
        assert_eq!(normalize_key(r"C:\A\b.md", true), "c:/a/b.md");
        assert_eq!(normalize_key("C:/a/b.md", true), "c:/a/b.md");
        assert_eq!(
            normalize_key(r"C:\A\b.md", true),
            normalize_key("C:/a/b.md", true),
            "同一文件两种形态必须同键"
        );
        assert_eq!(normalize_key(r"C:\A\b.md", false), "C:/A/b.md");
        assert_ne!(
            normalize_key("C:/a/b.md", false),
            normalize_key("C:/A/b.md", false),
            "非 Windows 语义大小写敏感"
        );
        // 尾部分隔符与空串（防御）
        assert_eq!(normalize_key("", true), "");
    }

    /// 共享身份按目录和完整文件名区分；缺失文件同样只做词法处理。
    #[test]
    fn shared_file_identity_keeps_distinct_files_apart_without_disk_lookup() {
        let key = crate::file_identity::file_identity_key;
        let cwd = if cfg!(windows) {
            "C:/never-exists/project"
        } else {
            "/never-exists/project"
        };
        let expected = format!("{cwd}/out/report.md");
        assert_eq!(key("./out/report.md", Some(cwd), false), expected);
        assert_eq!(key(&expected, Some("/other"), false), expected);
        assert_ne!(
            key("out/report.md", Some(cwd), false),
            key("elsewhere/report.md", Some(cwd), false)
        );
        assert_ne!(
            key("out/report.md", Some(cwd), false),
            key("out/other.md", Some(cwd), false)
        );
        assert_eq!(key("./out/report.md", None, false), "out/report.md");
        assert_ne!(key("out/../out/report.md", Some(cwd), false), expected);
    }

    /// M3+ lastTs 可为 None（原生存储无时间戳条目）——不得 panic
    #[test]
    fn extract_entries_tolerate_missing_timestamp() {
        let mut m = tool_call(r#"{"path":"/p/n.ts"}"#);
        m.ts = None;
        let entries = extract_paths_from_messages(&[m]);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].last_ts, None);
    }

    /// camelCase 序列化契约（移动端字段名，勿漂移）：lastSeq/lastTs + origin
    #[test]
    fn file_entry_serializes_camel_case() {
        let e = FileEntry {
            path: "/p/a.rs".into(),
            file_key: None,
            last_seq: 7,
            last_ts: Some(700),
            hits: 2,
            modified: false,
            origin: FileOrigin::ToolRead,
        };
        let v = serde_json::to_value(&e).unwrap();
        assert!(v.get("path").is_some());
        assert!(v.get("lastSeq").is_some(), "lastSeq 字段（camelCase）");
        assert!(v.get("lastTs").is_some(), "lastTs 字段（camelCase）");
        assert!(v.get("hits").is_some());
        assert_eq!(v.get("origin").and_then(|s| s.as_str()), Some("tool_read"));
    }

    // ==== M5 B2：来源池（user / tool_read / tool_write；第四池
    // session_artifact 见下方 B3 分节）====

    /// 工具读写 → origin 推导：写类工具 ToolWrite+modified、读类工具 ToolRead
    #[test]
    fn tool_call_origin_derivation_read_vs_write() {
        let mut write = tool_call(r#"{"path":"/p/w.txt"}"#);
        write.tool_name = Some("Write".into());
        let mut read = tool_call(r#"{"path":"/p/r.txt"}"#);
        read.tool_name = Some("Read".into());
        let entries = extract_paths_from_messages(&[write, read]);
        let w = entries.iter().find(|e| e.path == "/p/w.txt").unwrap();
        let r = entries.iter().find(|e| e.path == "/p/r.txt").unwrap();
        assert_eq!(w.origin, FileOrigin::ToolWrite);
        assert!(w.modified);
        assert_eq!(r.origin, FileOrigin::ToolRead);
        assert!(!r.modified);
    }

    /// kimi 内联标记（B1 黄金夹具形态）→ user 来源；blobref 不入池
    #[test]
    fn user_inline_markup_extracts_user_origin() {
        let m = text_msg(
            "user",
            "先看 <image path=\"C:/fixt/demo/brand-a.png\"> 与 <file path=\"C:/fixt/demo/report-draft.md\">",
        );
        let entries = extract_paths_from_messages(&[m]);
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().all(|e| e.origin == FileOrigin::User));
        assert!(entries.iter().any(|e| e.path == "C:/fixt/demo/brand-a.png"));
        // blobref / 无路径标记不出条目
        let blob = text_msg("user", "<image src=\"blobref:image/png;abc\"></image>");
        assert!(
            extract_paths_from_messages(&[blob]).is_empty(),
            "blobref 内容寻址不可预览，不入池"
        );
    }

    /// 会话产物候选扫描（黄金案例合成等价形态）：① markdown 链接与行内反引号
    /// 两种定界形态都收（assistant 与 user 正文同权）；② 三反引号围栏内不收；
    /// ③ URL/锚点/白名单外扩展排除；④ tool-call 消息不参与（其路径走既有六键面）
    #[test]
    fn artifact_candidates_scan_links_inline_backticks_and_skip_fences() {
        // ① markdown 链接（绝对路径）
        let link = text_msg(
            "assistant",
            "文件在 [报告](C:/Users/u/Desktop/公司/报告.md) 里。",
        );
        // ② 行内反引号
        let tick = text_msg(
            "assistant",
            "在这里：`C:/Users/u/Desktop/公司/报告.md` 打开即可。",
        );
        // 围栏内路径样串不收（反引号与 markdown 链接**两形态都受围栏约束**，
        // 2026-10-13 用户裁决：裁决 1「围栏不收」无形态限定）
        let fenced = text_msg(
            "assistant",
            "命令如下：\n```bash\ncat /tmp/proj/leak.md\n`/tmp/proj/fenced-leak.md`\n[示例](docs/fenced-leak.md)\n```\n产物在 `out/summary.json`。",
        );
        // CRLF + 末行无换行（评审 Important 1 的回归牙齿）：Windows 实测正文常为
        // CRLF；围栏区间判定按字节偏移实现，若未来重构回 lines() 式逐行偏移累加
        // （offset 不含 \r 所致错位——18376e45 更正过的漂移源），本用例必红
        let fenced_crlf = text_msg(
            "assistant",
            "命令如下：\r\n```bash\r\n[示例](docs/crlf-leak.md)\r\n```",
        );
        // URL 与锚点排除
        let url = text_msg(
            "assistant",
            "见 [文档](https://example.com/a.md) 与 [章节](#intro)",
        );
        // 白名单外扩展
        let pdf = text_msg("assistant", "报告在 [原件](C:/u/原件.pdf)");
        // user 正文同权
        let user = text_msg("user", "结果在 [输出](./out/data.json)");
        // tool-call 消息不参与
        let tool = tool_call(r#"{"cmd":"cat /tmp/proj/leak.md"}"#);

        let paths = |msgs: &[SessionMessage]| -> Vec<String> {
            extract_artifact_candidates(msgs)
                .into_iter()
                .map(|(p, _, _)| p)
                .collect()
        };
        assert_eq!(
            paths(std::slice::from_ref(&link)),
            vec!["C:/Users/u/Desktop/公司/报告.md".to_string()]
        );
        assert_eq!(
            paths(std::slice::from_ref(&tick)),
            vec!["C:/Users/u/Desktop/公司/报告.md".to_string()]
        );
        assert_eq!(
            paths(std::slice::from_ref(&fenced)),
            vec!["out/summary.json".to_string()],
            "围栏内不收（两形态）；围栏外行内反引号照收"
        );
        assert!(
            paths(std::slice::from_ref(&fenced_crlf)).is_empty(),
            "CRLF 行尾 + 末行无换行的闭合围栏：围栏内链接同样不收（评审 Important 1 牙齿）"
        );
        assert!(
            paths(std::slice::from_ref(&url)).is_empty(),
            "URL 与锚点排除"
        );
        assert!(
            paths(std::slice::from_ref(&pdf)).is_empty(),
            "白名单外扩展排除"
        );
        assert_eq!(
            paths(std::slice::from_ref(&user)),
            vec!["./out/data.json".to_string()],
            "user 正文同权（cwd 相对路径）"
        );
        assert!(
            paths(std::slice::from_ref(&tool)).is_empty(),
            "tool-call 不参与"
        );
    }

    /// 候选闸门牙齿（2026-10-13 评审补强）：① 内层含换行的链接只被
    /// `is_path_candidate` 拦下（既有用例里该判据被 `artifact_ext_allowed`
    /// 的 URL 双保险遮蔽，删掉调用仍绿）；② 单条消息内同路径两形态只记一次
    /// （`seen` 去重分支此前零覆盖）
    #[test]
    fn artifact_candidates_reject_inner_newline_and_dedup_within_message() {
        let wrapped = text_msg("assistant", "见 [x](dir\nname.md) 说明");
        let dup = text_msg("assistant", "[报告](a/b.md) 与 `a/b.md` 是同一文件");
        let paths = |msgs: &[SessionMessage]| -> Vec<String> {
            extract_artifact_candidates(msgs)
                .into_iter()
                .map(|(p, _, _)| p)
                .collect()
        };
        assert!(
            paths(std::slice::from_ref(&wrapped)).is_empty(),
            "内层含换行的链接被 is_path_candidate 拦下"
        );
        assert_eq!(
            paths(std::slice::from_ref(&dup)),
            vec!["a/b.md".to_string()],
            "单条消息内同路径两形态只记一次"
        );
    }

    // ==== M5 B3：会话产物兜底合并（第四池，2026-10-13 用户裁决）====

    /// 兜底合并（2026-10-13 用户裁决）：正文候选命中既有池的键 → **整体跳过**
    /// （不改标、不涨 hits、不挪 lastSeq——既有三池合并结果零变化）；
    /// 未命中的落 SessionArtifact（rank 最低，modified=false）
    #[test]
    fn merge_artifact_fallback_skips_existing_keys_and_fills_new_ones() {
        let mut merger = EntryMerger::new(false);
        // 既有池：工具写 + 用户上传
        merger.absorb_messages(&[tool_call(r#"{"file_path":"/p/edited.rs"}"#), {
            let mut m = text_msg("user", "上传了 `<file path=\"/p/upload.png\">`");
            m.content = "<file path=\"/p/upload.png\">".into();
            m
        }]);
        // 既有条目快照（hits / lastSeq / origin 三者全锁）
        let snap = |m: &EntryMerger| -> Vec<(String, usize, i64, FileOrigin)> {
            m.out
                .iter()
                .map(|e| (e.path.clone(), e.hits, e.last_seq, e.origin))
                .collect()
        };
        let before = snap(&merger);
        // 正文候选：两个既有文件（工具写 + 用户上传，都要跳过）+ 一个纯正文路径（落新池）
        // cwd=None（本轮新增第二参）：夹具全为绝对形态，绝对化与否键相同
        merger.merge_artifact_fallback(
            &[
                ("/p/upload.png".to_string(), 9, Some(900)),
                ("/p/edited.rs".to_string(), 9, Some(900)),
                ("/p/generated-report.md".to_string(), 9, Some(900)),
            ],
            None,
        );
        // 既有条目零变化：只比对**合并前就存在**的条目（兜底合并会追加新条目，
        // 直接整体比较会因长度不等而假红）
        let after: Vec<(String, usize, i64, FileOrigin)> = snap(&merger)
            .into_iter()
            .filter(|(p, ..)| before.iter().any(|(bp, ..)| bp == p))
            .collect();
        assert_eq!(
            before, after,
            "命中既有键的候选整体跳过（hits 不涨、lastSeq 不挪、origin 不改）"
        );
        assert_eq!(
            merger.out.len(),
            before.len() + 1,
            "只有未命中既有池的候选落新池（不重复建行）"
        );
        let edited = merger
            .out
            .iter()
            .find(|e| e.path == "/p/edited.rs")
            .unwrap();
        assert_eq!(edited.origin, FileOrigin::ToolWrite, "工具亲手写过不改标");
        // user 池命中同样整体跳过（hits 不涨——与 tool_write 池同一红线）
        assert_eq!(
            merger
                .out
                .iter()
                .find(|e| e.path == "/p/upload.png")
                .unwrap()
                .hits,
            1,
            "user 池命中不改 hits"
        );
        // 新路径落会话产物池
        let artifact = merger
            .out
            .iter()
            .find(|e| e.path == "/p/generated-report.md")
            .unwrap();
        assert_eq!(artifact.origin, FileOrigin::SessionArtifact);
        assert_eq!(artifact.last_seq, 9);
        assert!(!artifact.modified, "产物条目不是工具改写");
        // 空候选批次零副作用（防御：无候选不得 panic / 不得动 out）
        merger.merge_artifact_fallback(&[], None);
        assert_eq!(merger.out.len(), before.len() + 1, "空候选批次零副作用");
    }

    /// 产物池自身的重复语义（2026-10-13 用户裁决）：同一路径在正文里重复提及
    /// → 只建一行、hits 累加、lastSeq/ts 取**最后一次**出现（与 FileEntry 字段
    /// 契约一致）；「调用前已存在的键」短路不受此影响
    #[test]
    fn merge_artifact_fallback_duplicate_candidates_take_last_occurrence() {
        let mut merger = EntryMerger::new(false);
        merger.merge_artifact_fallback(
            &[
                ("/p/dup.md".to_string(), 3, Some(300)),
                ("/p/dup.md".to_string(), 9, Some(900)),
            ],
            None,
        );
        assert_eq!(merger.out.len(), 1, "同路径只建一行");
        assert_eq!(merger.out[0].hits, 2);
        assert_eq!(merger.out[0].last_seq, 9, "取最后一次出现的 seq");
        assert_eq!(merger.out[0].last_ts, Some(900));
        assert_eq!(merger.out[0].origin, FileOrigin::SessionArtifact);
        assert!(!merger.out[0].modified);
    }

    /// 来源优先级锁定（2026-10-13 评审补强）：产物池先落行后，工具/用户池再次
    /// 命中同一路径必须**改标为更高优先级的池**——本用例锁 rank 取值为最小
    /// （`merge` 用严格 `>` 比较，SessionArtifact 的 rank 必须是 0，否则本条即红）
    #[test]
    fn session_artifact_rank_is_lowest_than_existing_pools() {
        let mut merger = EntryMerger::new(false);
        merger.merge_artifact_fallback(&[("/p/up.md".to_string(), 1, Some(100))], None);
        // user 正文内联附件标记命中同一路径
        let mut m = text_msg("user", "");
        m.content = "<file path=\"/p/up.md\">".into();
        m.seq = 5;
        merger.absorb_messages(&[m]);
        let e = merger.out.iter().find(|e| e.path == "/p/up.md").unwrap();
        assert_eq!(e.origin, FileOrigin::User, "更高优先级的池命中要改标");
        assert_eq!(e.hits, 2, "跨池命中累加 hits");
        assert_eq!(e.last_seq, 5);
    }

    /// 顺序补强（2026-10-13 评审）：**先** user 池建行、**后**兜底同路径候选 →
    /// 既有键短路（origin 保持 User、hits 仍为 1、lastSeq 不被挪到候选 seq）。
    /// 与上一用例（产物先落行 → 既有池改标）构成两个方向，锁死短路只认「调用前」集合
    #[test]
    fn merge_artifact_fallback_keeps_user_entry_created_before_it() {
        let mut merger = EntryMerger::new(false);
        let mut m = text_msg("user", "");
        m.content = "<file path=\"/p/up.md\">".into();
        m.seq = 3;
        merger.absorb_messages(&[m]);
        merger.merge_artifact_fallback(&[("/p/up.md".to_string(), 9, Some(900))], None);
        assert_eq!(merger.out.len(), 1, "同路径不重复建行");
        let e = &merger.out[0];
        assert_eq!(e.origin, FileOrigin::User, "既有池命中不改标");
        assert_eq!(e.hits, 1, "既有键短路：兜底候选不涨 hits");
        assert_eq!(e.last_seq, 3, "既有键短路：lastSeq 不被挪到候选 seq");
    }

    /// 同一物理文件不因「绝对/相对」两形态出两行（2026-10-13 用户裁决）：
    /// ① 工具触达（绝对路径）已存在 → 正文相对链接候选整体跳过（既有池零变化）；
    /// ② 产物池内相对 + 绝对两形态只落一行，展示用最后一次出现的原文形态；
    /// ③ cwd 不可得时无法绝对化对齐 → 仍是两行（保守口径，不猜不误合）；
    /// ④⑤ `.` 段词法归一缺口（2026-10-13 补齐）：正文 `./out/x.md` 这种常见形态
    /// 与工具侧绝对路径／与无前缀相对形态必须同键（字面拼接绝对化会留下 `.` 段 → 仍两行）；
    /// ⑥⑦ **键口径回归**（2026-10-13 复审）：工具侧本身写**相对**路径时，短路集合
    /// （取自 index 原始键，由 `normalize_key` 现算、从不绝对化）与候选键（绝对化）
    /// 不同口径 → 同一字符串出两行。相对工具路径是受支持形态（见
    /// `extract_accepts_relative_paths_and_bare_filenames_with_ext`），故必须两侧对齐
    #[test]
    fn merge_artifact_fallback_dedups_relative_and_absolute_forms() {
        let cwd = if cfg!(windows) { "C:/w" } else { "/w" };
        let abs = if cfg!(windows) {
            "C:/w/out/report.md"
        } else {
            "/w/out/report.md"
        };
        // ① 工具参数写绝对路径（ToolWrite），正文用相对链接
        let mut merger = EntryMerger::new(false);
        merger.absorb_messages(&[tool_call(&format!(r#"{{"file_path":"{abs}"}}"#))]);
        merger.merge_artifact_fallback(&[("out/report.md".to_string(), 9, Some(900))], Some(cwd));
        assert_eq!(merger.out.len(), 1, "同一物理文件不得出两行");
        assert_eq!(
            merger.out[0].origin,
            FileOrigin::ToolWrite,
            "工具触达不改标"
        );
        assert_eq!(merger.out[0].path, abs, "展示保留工具侧原文");
        // ② 产物池内相对 + 绝对两形态
        let mut merger = EntryMerger::new(false);
        merger.merge_artifact_fallback(
            &[
                ("out/report.md".to_string(), 3, Some(300)),
                (abs.to_string(), 9, Some(900)),
            ],
            Some(cwd),
        );
        assert_eq!(merger.out.len(), 1, "产物池内同物理文件只落一行");
        assert_eq!(merger.out[0].hits, 2);
        assert_eq!(merger.out[0].last_seq, 9, "取最后一次出现的 seq");
        assert_eq!(merger.out[0].path, abs, "展示用最后一次出现的原文形态");
        // ③ cwd 不可得：两种形态各自成行（本批保守口径，仅记录现状）。
        // 注：这是 **merger 级**契约，不等于面板行为——真实链路里相对形态的产物条目
        // 会被 `filter_artifacts_by_existence` 丢弃（相对路径 + cwd 不可得 → 丢），
        // 故面板实为一行。勿把本条读成端到端结果
        let mut merger = EntryMerger::new(false);
        merger.merge_artifact_fallback(
            &[
                ("out/report.md".to_string(), 3, Some(300)),
                (abs.to_string(), 9, Some(900)),
            ],
            None,
        );
        assert_eq!(merger.out.len(), 2, "cwd 不可得时不猜（保守）");
        // ④ 工具侧绝对路径 + 正文 `./` 相对链接（计划自身夹具形态）
        let mut merger = EntryMerger::new(false);
        merger.absorb_messages(&[tool_call(&format!(r#"{{"file_path":"{abs}"}}"#))]);
        merger.merge_artifact_fallback(&[("./out/report.md".to_string(), 9, Some(900))], Some(cwd));
        assert_eq!(merger.out.len(), 1, "`./` 前缀必须归一（正文常见形态）");
        assert_eq!(
            merger.out[0].origin,
            FileOrigin::ToolWrite,
            "工具触达不改标"
        );
        assert_eq!(
            merger.out[0].path, abs,
            "展示保留工具侧原文（相对形态不上墙）"
        );
        // ⑤ 产物池内 `./out/x.md` 与 `out/x.md` 两形态：一行、hits 2、展示取最后一次原文形态
        let mut merger = EntryMerger::new(false);
        merger.merge_artifact_fallback(
            &[
                ("out/report.md".to_string(), 3, Some(300)),
                ("./out/report.md".to_string(), 9, Some(900)),
            ],
            Some(cwd),
        );
        assert_eq!(merger.out.len(), 1, "产物池内 `./` 形态同一文件只落一行");
        assert_eq!(merger.out[0].hits, 2);
        assert_eq!(merger.out[0].last_seq, 9, "取最后一次出现的 seq");
        assert_eq!(
            merger.out[0].path, "./out/report.md",
            "展示取最后一次出现的原文形态（不被词法键改写）"
        );
        // ⑥ 工具侧**相对**路径 + 正文相对链接：同形必须只出一行（键口径两侧对齐）
        let mut merger = EntryMerger::new(false);
        merger.absorb_messages(&[tool_call(r#"{"file_path":"out/report.md"}"#)]);
        merger.merge_artifact_fallback(&[("out/report.md".to_string(), 9, Some(900))], Some(cwd));
        assert_eq!(merger.out.len(), 1, "工具相对路径 + 正文相对链接不得出两行");
        assert_eq!(
            merger.out[0].origin,
            FileOrigin::ToolWrite,
            "工具触达不改标"
        );
        assert_eq!(merger.out[0].hits, 1, "既有条目不得被正文提及干扰 hits");
        // 既有条目零变化（相对形态路径上的直接证据）：展示形态 / lastSeq / ts 均不得
        // 被候选挪动（`tool_call` 构造器 seq=1、ts=Some(1)）——短路是「整体跳过」
        assert_eq!(
            merger.out[0].path, "out/report.md",
            "既有条目展示形态零变化"
        );
        assert_eq!(merger.out[0].last_seq, 1, "既有条目 lastSeq 不得被候选挪动");
        assert_eq!(merger.out[0].last_ts, Some(1), "既有条目 ts 不得被候选挪动");
        // ⑦ 工具侧 `./` 形态 + 正文 `./` 形态
        let mut merger = EntryMerger::new(false);
        merger.absorb_messages(&[tool_call(r#"{"file_path":"./out/report.md"}"#)]);
        merger.merge_artifact_fallback(&[("./out/report.md".to_string(), 9, Some(900))], Some(cwd));
        assert_eq!(
            merger.out.len(),
            1,
            "工具 `./` 形态 + 正文 `./` 形态不得出两行"
        );
        assert_eq!(merger.out[0].hits, 1);
        assert_eq!(
            merger.out[0].origin,
            FileOrigin::ToolWrite,
            "工具触达不改标"
        );
        assert_eq!(
            merger.out[0].path, "./out/report.md",
            "既有条目展示形态零变化（不被 `./` 词法键改写）"
        );
        assert_eq!(merger.out[0].last_seq, 1, "既有条目 lastSeq 不得被候选挪动");
    }

    /// `.` 段词法归一（2026-10-13 补齐）：`./out/x.md` 与 `out/x.md`、与工具侧
    /// 绝对路径必须是同一个键；`..` 段不解析（保守边界，不触盘）。
    /// 注：std 的 `components()` 只归一**非行首**的 `.` 段（`./a/b` 比 `a/b` 多一个
    /// CurDir 组件，`Path::new(".").components()` 也非空）——行首 CurDir 需显式滤掉，
    /// 见 `file_identity_key` 实现注释；本用例锁死该口径
    #[test]
    fn file_identity_key_drops_dot_segments_but_keeps_parent_dir() {
        let cwd = if cfg!(windows) { "C:/w" } else { "/w" };
        let abs = if cfg!(windows) {
            "C:/w/out/report.md"
        } else {
            "/w/out/report.md"
        };
        assert_eq!(
            file_identity_key("./out/report.md", Some(cwd), false),
            file_identity_key(abs, Some(cwd), false),
            "`./` 前缀必须归一（正文常见形态，与工具侧绝对路径同键）"
        );
        assert_eq!(
            file_identity_key("out/report.md", Some(cwd), false),
            file_identity_key("./out/report.md", Some(cwd), false),
            "有 cwd 时 `./x` 与 `x` 同键"
        );
        assert_eq!(
            file_identity_key("out/report.md", None, false),
            "out/report.md",
            "cwd 不可得 → 退回原文归一化键（不猜）"
        );
        assert_eq!(
            file_identity_key("./out/report.md", None, false),
            file_identity_key("out/report.md", None, false),
            "无 cwd 时 `./` 前缀同样归一（行首 CurDir 显式丢弃）"
        );
        assert_eq!(
            file_identity_key("./out/./report.md", Some(cwd), false),
            file_identity_key("out//report.md", Some(cwd), false),
            "中间 `.` 段与重复分隔符一并归一"
        );
        assert_ne!(
            file_identity_key("out/../out/report.md", Some(cwd), false),
            file_identity_key("out/report.md", Some(cwd), false),
            "`..` 段不解析（词法规范化保守边界，不猜）"
        );
        // Windows 语义（生产 cfg!(windows)=true）：小写归一 + 分隔符归一。
        // ⚠ `Path::is_absolute` 是**宿主平台**语义——`C:/…` 只在 Windows 上判绝对，
        // Linux 上会按相对拼进 cwd（键多出一段）→ 该断言必须按宿主门控
        //（与追记「MSYS 风格路径按相对解析」的残留边界同源，CI Linux 首跑抓获）
        if cfg!(windows) {
            assert_eq!(
                file_identity_key("C:/W/Out/Report.MD", Some("C:/w"), true),
                "c:/w/out/report.md",
                "Windows 语义下大小写/分隔符/盘符风格归一"
            );
        }
        // 空键守卫：词法规范化后无组件的退化输入（空串 / 只由 `.` 构成）各留各的
        // 原文键，不塌缩成同一个空键（生产候选过不了 `is_path_candidate` +
        // `artifact_ext_allowed`，到不了这里；此为纵深防御）
        assert_eq!(
            file_identity_key(".", None, false),
            ".",
            "退化输入 `.` 单点：退回原文键，不产出空键"
        );
        assert_eq!(
            file_identity_key("", None, false),
            "",
            "空串退回原文键（空键仅此一态，不与 `.` 误合）"
        );
        assert_ne!(
            file_identity_key("", None, false),
            file_identity_key(".", None, false),
            "两个不同的退化原文形态不得误合"
        );
    }

    /// 同一文件多来源：上传（user）后被工具改写（tool_write）→ 取信息量最大者
    #[test]
    fn merged_origin_takes_highest_priority() {
        let user = text_msg("user", "<image path=\"/p/both.png\"></image>");
        let mut write = tool_call(r#"{"path":"/p/both.png"}"#);
        write.seq = 3;
        // 反序喂入（先工具后用户）也一样：user 不得降级 tool_write
        let entries = extract_paths_from_messages(&[user, write]);
        assert_eq!(entries.len(), 1, "归一键去重 → 单条目");
        assert_eq!(entries[0].origin, FileOrigin::ToolWrite);
        assert!(entries[0].modified);
        assert_eq!(entries[0].hits, 2);
    }

    // ==== Task 5：会话产物存在性过滤 + 总接线（2026-10-13 用户裁决）====

    /// 会话产物存在性过滤（2026-10-13 用户裁决）：工具触达条目不校验；产物条目
    /// 绝对路径直接 stat、相对路径按 cwd 解析、cwd 不可得则丢弃（保守）。
    /// `exists` 注入缝：零真实盘接触
    #[test]
    fn filter_artifacts_by_existence_keeps_tool_entries_and_resolves_cwd_relative() {
        // Windows 的绝对路径必须有盘符前缀（`/p/x` 在 Windows 上 is_absolute()==false），
        // 夹具按平台取根，保证两平台语义一致；`exists` 按 `/` 归一化比较分隔符
        // （PathBuf::join 在 Windows 上插 `\`）
        let (root, cwd) = if cfg!(windows) {
            ("C:/p", "C:/w")
        } else {
            ("/p", "/w")
        };
        let mk = |path: &str, origin: FileOrigin| FileEntry {
            path: path.into(),
            file_key: None,
            last_seq: 1,
            last_ts: None,
            hits: 1,
            modified: origin == FileOrigin::ToolWrite,
            origin,
        };
        let edited = format!("{root}/edited.rs");
        let live = format!("{root}/live.md");
        let gone = format!("{root}/gone.md");
        let joined = format!("{cwd}/out/data.json");
        let mut entries = vec![
            mk(&edited, FileOrigin::ToolWrite), // 工具触达：不校验（假路径也留）
            mk(&live, FileOrigin::SessionArtifact), // 绝对路径：exists=true 留
            mk(&gone, FileOrigin::SessionArtifact), // 绝对路径：exists=false 丢
            mk("out/data.json", FileOrigin::SessionArtifact), // 相对路径：cwd 拼接后 exists
            mk("out/lost.json", FileOrigin::SessionArtifact), // 相对路径：不存在丢
        ];
        // 闭包按值捕获比较串（后续断言仍要用 live，故比较串先行克隆）
        let (live_cmp, joined_cmp) = (live.clone(), joined.clone());
        let exists = move |p: &std::path::Path| {
            let s = p.to_string_lossy().replace('\\', "/");
            s == live_cmp || s == joined_cmp
        };
        filter_artifacts_by_existence(&mut entries, Some(cwd), &exists);
        let kept: Vec<String> = entries.iter().map(|e| e.path.clone()).collect();
        assert_eq!(
            kept,
            vec![edited, live.clone(), "out/data.json".to_string()],
            "工具触达不校验；产物按绝对/cwd 相对判定；不存在的产物丢弃（且相对顺序不变）"
        );
        // cwd 不可得：相对产物全丢，其余不变
        let mut entries = vec![
            mk(&live, FileOrigin::SessionArtifact),
            mk("out/data.json", FileOrigin::SessionArtifact),
        ];
        filter_artifacts_by_existence(&mut entries, None, &|_| true);
        let kept: Vec<String> = entries.iter().map(|e| e.path.clone()).collect();
        assert_eq!(kept, vec![live], "cwd 不可得 → 相对产物保守丢弃");
    }

    /// 端到端牙齿（2026-10-13 评审共同建议）：存在性过滤是「正文候选兜底」的唯一
    /// 防线——本用例走**真实提取链路**（codex rollout fixture → content 层统一出口
    /// → 提取 → 兜底合并 → 过滤），夹具形态对齐 extract_chain_codex_*。
    /// 生产路径不注入 exists（真实 `Path::exists()`），故用 tempdir 里真实
    /// 创建/不创建文件区分两态。断言：正文提及但不存在的路径不入池；
    /// 真实存在的相对路径按 rollout 首行 cwd 解析后以 session_artifact 入池
    #[test]
    fn extract_file_paths_filters_artifacts_by_existence_end_to_end() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("proj");
        std::fs::create_dir_all(cwd.join("out")).unwrap();
        std::fs::write(cwd.join("out").join("report.md"), "# 报告").unwrap();
        let dir = tmp.path().join(".codex/sessions/2026/10/13");
        std::fs::create_dir_all(&dir).unwrap();
        let rollout = dir.join(format!("rollout-2026-10-13T00-00-00-{T9_UUID}.jsonl"));
        // 首行 session_meta.payload.cwd = tempdir 内的真实目录（相对产物解析基准）；
        // json! 序列化，Windows 反斜杠由 serde 转义
        let meta = serde_json::json!({
            "timestamp": "2026-10-13T00:00:00.000Z",
            "type": "session_meta",
            "payload": { "id": T9_UUID, "cwd": cwd.to_string_lossy() },
        });
        let user = r#"{"timestamp":"2026-10-13T00:00:05.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"把报告写出来"}]}}"#;
        // assistant 正文两形态齐出：markdown 链接（真实存在的产物）+ 行内反引号（幽灵路径）
        let assistant = r#"{"timestamp":"2026-10-13T00:00:10.000Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"已生成 [报告](out/report.md)；另有 `docs/ghost.md` 未生成"}]}}"#;
        std::fs::write(&rollout, format!("{meta}\n{user}\n{assistant}\n")).unwrap();

        let entries = extract_file_paths_with(tmp.path(), "codex", T9_UUID, 200).0;
        assert_eq!(entries.len(), 1, "恰一条：存在的产物入池，幽灵路径被丢");
        let e = &entries[0];
        assert_eq!(e.path, "out/report.md", "相对路径按 cwd 解析后判定存在");
        assert_eq!(e.origin, FileOrigin::SessionArtifact);
        assert!(!e.modified, "会话产物不是工具改写");
        assert!(
            entries.iter().all(|e| e.path != "docs/ghost.md"),
            "正文提及但不存在 → 不入池（唯一防线端到端牙齿）"
        );
    }

    /// 端到端牙齿（2026-10-13 会话产物去重缺陷）：真实链路上「工具参数写**绝对
    /// 路径** + 正文写**相对链接**」指同一物理文件时只出一行（修复前 count=2：
    /// 绝对键与相对键匹配不上 → 一行 tool_write + 一行 session_artifact）。
    /// 夹具形态对齐上一条端到端用例；工具侧来源与绝对原文必须在展示里存活。
    /// 正文形态取 **`./` 前缀**（计划自身夹具与真实手写习惯的常见形态）——字面拼接
    /// 绝对化会留下 `.` 段使键对不上，故本用例同时是词法归一的端到端牙齿
    #[test]
    fn extract_file_paths_dedups_absolute_tool_path_and_relative_prose_link_end_to_end() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("proj");
        std::fs::create_dir_all(cwd.join("out")).unwrap();
        let report = cwd.join("out").join("report.md");
        std::fs::write(&report, "# 报告").unwrap();
        let dir = tmp.path().join(".codex/sessions/2026/10/13");
        std::fs::create_dir_all(&dir).unwrap();
        let rollout = dir.join(format!("rollout-2026-10-13T00-00-00-{T9_UUID}.jsonl"));
        let meta = serde_json::json!({
            "timestamp": "2026-10-13T00:00:00.000Z",
            "type": "session_meta",
            "payload": { "id": T9_UUID, "cwd": cwd.to_string_lossy() },
        });
        // 工具参数：绝对路径（tempdir 内真实创建，Windows 反斜杠由 serde 转义）
        let call = serde_json::json!({
            "timestamp": "2026-10-13T00:00:05.000Z",
            "type": "response_item",
            "payload": {
                "type": "function_call",
                "name": "Write",
                "arguments": serde_json::json!({ "file_path": report.to_string_lossy() })
                    .to_string(),
            },
        });
        // 正文：相对链接指同一物理文件（展示形态与工具侧不同，键必须能对上）；
        // `./` 前缀是真实手写常见形态——词法归一后键才与工具侧绝对路径相等
        let assistant = r#"{"timestamp":"2026-10-13T00:00:10.000Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"已写到 [报告](./out/report.md)"}]}}"#;
        std::fs::write(&rollout, format!("{meta}\n{call}\n{assistant}\n")).unwrap();

        let entries = extract_file_paths_with(tmp.path(), "codex", T9_UUID, 200).0;
        assert_eq!(
            entries.len(),
            1,
            "同一物理文件不得出两行（工具绝对路径 + 正文相对链接）：{entries:?}"
        );
        let e = &entries[0];
        assert_eq!(e.origin, FileOrigin::ToolWrite, "工具侧来源不改标");
        assert_eq!(
            e.path,
            report.to_string_lossy(),
            "展示保留工具侧绝对原文（相对形态不上墙）"
        );
    }

    // ==== #69：codex 用户图片附件（rollout event_msg local_images → User 池）====

    /// 端到端牙齿（#69）：codex rollout event_msg 行 local_images → User 池条目
    /// （照 zcode 先例形态）。tempdir home 造 rollout + 真实存在的图片；URI 与
    /// 不存在条目不入池；path/lastSeq/lastTs/origin/hits 全字段锁——seq 取窗口
    /// 行序（event_msg 不在 pg.messages 条目集内，行序是单调代理）
    #[test]
    fn codex_local_images_enter_user_pool_end_to_end() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("proj");
        std::fs::create_dir_all(&cwd).unwrap();
        let shot_a = cwd.join("user-shot-a.png");
        let shot_b = cwd.join("user-shot-b.png");
        std::fs::write(&shot_a, b"a").unwrap();
        std::fs::write(&shot_b, b"b").unwrap();
        let dir = tmp.path().join(".codex/sessions/2026/10/18");
        std::fs::create_dir_all(&dir).unwrap();
        let rollout = dir.join(format!("rollout-2026-10-18T00-00-00-{T9_UUID}.jsonl"));
        let meta = serde_json::json!({
            "timestamp": "2026-10-18T00:00:00.000Z",
            "type": "session_meta",
            "payload": { "id": T9_UUID, "cwd": cwd.to_string_lossy() },
        });
        // 纯文本 user 行（无内联附件标记）：User 池条目只能来自 local_images 第二源
        let user = serde_json::json!({
            "timestamp": "2026-10-18T00:00:01.000Z",
            "type": "response_item",
            "payload": { "type": "message", "role": "user",
                "content": [{ "type": "input_text", "text": "帮我看这两张截图" }] },
        });
        let ev = serde_json::json!({
            "timestamp": "2026-10-18T00:00:05.000Z",
            "type": "event_msg",
            "payload": {
                "type": "user_images",
                "local_images": [
                    shot_a.to_string_lossy(),             // 字符串条目（存在）→ 收
                    { "path": shot_b.to_string_lossy() }, // 对象 path 条目（存在）→ 收
                    "https://x/y.png",                    // URI → 跳过
                    cwd.join("ghost.png").to_string_lossy(), // 不存在 → 跳过
                ],
            },
        });
        std::fs::write(&rollout, format!("{meta}\n{user}\n{ev}\n")).unwrap();

        let (entries, truncated) =
            extract_file_paths_with_env(tmp.path(), None, None, "codex", T9_UUID, 200);
        assert!(!truncated);
        assert_eq!(
            entries.len(),
            2,
            "恰两条 User 附件（URI/不存在不入池）：{entries:?}"
        );
        let ts = chrono::DateTime::parse_from_rfc3339("2026-10-18T00:00:05.000Z")
            .unwrap()
            .timestamp_millis();
        for e in &entries {
            assert_eq!(e.origin, FileOrigin::User, "local_images 附件属用户池");
            assert_eq!(
                e.last_seq, 1,
                "seq=event_msg 前已映射消息条目数（与消息刻度同标尺，评审 I-1）"
            );
            assert_eq!(e.last_ts, Some(ts), "ts 取 event_msg 行 timestamp");
            assert_eq!(e.hits, 1);
            assert!(!e.modified, "用户附件不是工具改写");
        }
        let paths: Vec<String> = entries.iter().map(|e| e.path.clone()).collect();
        assert!(paths.contains(&shot_a.to_string_lossy().into_owned()));
        assert!(paths.contains(&shot_b.to_string_lossy().into_owned()));
    }

    /// 顺序契约 + 兜底不覆盖锁（#69；先例 merge_artifact_fallback_skips_existing_
    /// keys_and_fills_new_ones :2334）：同一路径既是 local_images 又是 assistant
    /// 正文 markdown 链接 → 单条 User。codex 臂在 merge_artifact_fallback 之前
    /// （调用顺序契约），故兜底命中既有键整体跳过（hits 不涨 / lastSeq 不挪 /
    /// origin 不落 session_artifact）——若臂被挪到兜底之后，本测试以 hits=2 变红
    #[test]
    fn codex_local_images_wins_over_artifact_fallback_single_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("proj");
        std::fs::create_dir_all(&cwd).unwrap();
        let shot = cwd.join("shot.png");
        std::fs::write(&shot, b"x").unwrap();
        let dir = tmp.path().join(".codex/sessions/2026/10/18");
        std::fs::create_dir_all(&dir).unwrap();
        let rollout = dir.join(format!("rollout-2026-10-18T00-00-00-{T9_UUID}.jsonl"));
        let meta = serde_json::json!({
            "timestamp": "2026-10-18T00:00:00.000Z",
            "type": "session_meta",
            "payload": { "id": T9_UUID, "cwd": cwd.to_string_lossy() },
        });
        let user = serde_json::json!({
            "timestamp": "2026-10-18T00:00:01.000Z",
            "type": "response_item",
            "payload": { "type": "message", "role": "user",
                "content": [{ "type": "input_text", "text": "看这张" }] },
        });
        // 窗口第 2 行：local_images 命中（User 池先落行）
        let ev = serde_json::json!({
            "timestamp": "2026-10-18T00:00:05.000Z",
            "type": "event_msg",
            "payload": { "local_images": [shot.to_string_lossy()] },
        });
        // 窗口第 3 行：assistant 正文 markdown 链接指向**同一物理文件**（兜底候选）
        let assistant = serde_json::json!({
            "timestamp": "2026-10-18T00:00:06.000Z",
            "type": "response_item",
            "payload": { "type": "message", "role": "assistant",
                "content": [{ "type": "output_text",
                    "text": format!("用户截图见 ![原图]({})", shot.to_string_lossy()) }] },
        });
        std::fs::write(&rollout, format!("{meta}\n{user}\n{ev}\n{assistant}\n")).unwrap();

        let entries = extract_file_paths_with_env(tmp.path(), None, None, "codex", T9_UUID, 200).0;
        assert_eq!(
            entries.len(),
            1,
            "同一物理文件只出一行（User 池 + 兜底候选不双行）：{entries:?}"
        );
        let e = &entries[0];
        assert_eq!(e.path, shot.to_string_lossy(), "展示保留绝对原文");
        assert_eq!(e.origin, FileOrigin::User, "User 池条目不被兜底改标");
        assert_eq!(
            e.hits, 1,
            "兜底命中既有键整体跳过（hits 不涨——臂挪到兜底之后则此处=2 变红）"
        );
        assert_eq!(
            e.last_seq, 1,
            "lastSeq 保持 local_images 的消息刻度 seq（不被兜底挪走）"
        );
        let ts = chrono::DateTime::parse_from_rfc3339("2026-10-18T00:00:05.000Z")
            .unwrap()
            .timestamp_millis();
        assert_eq!(e.last_ts, Some(ts), "lastTs 保持 event_msg 行 timestamp");
        assert!(!e.modified);
    }

    /// 同 id 双 rollout（#69 底料档 ⚠ 既有登记问题沿用提取侧口径，不扩面修）：
    /// 场景一——恰一份文件名内嵌 id → 快路径**确定性**命中该份（与 readdir 序
    /// 无关），另一份的同 id 兜底文件不读；场景二——两份文件名都不含 id → 全量
    /// 首行兜底命中其中之一。files.iter().find 依赖 collect_rollout_files 的
    /// readdir 序（平台差异如实申报）：场景二只锁「单文件口径、不跨文件混叠」，
    /// 不锁具体命中哪份
    #[test]
    fn codex_same_id_dual_rollouts_single_file_no_mixing() {
        // ---- 场景一：快路径确定性（唯一含 id 的文件名胜出）----
        let tmp = tempfile::tempdir().unwrap();
        let shot_a = tmp.path().join("a.png");
        let shot_b = tmp.path().join("b.png");
        std::fs::write(&shot_a, b"a").unwrap();
        std::fs::write(&shot_b, b"b").unwrap();
        let meta_line = |ts: &str| {
            serde_json::json!({
                "timestamp": ts,
                "type": "session_meta",
                "payload": { "id": T9_UUID, "cwd": "/w" },
            })
            .to_string()
        };
        let ev_line = |ts: &str, img: &std::path::Path| {
            serde_json::json!({
                "timestamp": ts,
                "type": "event_msg",
                "payload": { "local_images": [img.to_string_lossy()] },
            })
            .to_string()
        };
        let d_new = tmp.path().join(".codex/sessions/2026/10/18");
        let d_old = tmp.path().join(".codex/sessions/2026/10/17");
        std::fs::create_dir_all(&d_new).unwrap();
        std::fs::create_dir_all(&d_old).unwrap();
        // 文件名内嵌 id（快路径命中）→ local_images 指向 a.png
        std::fs::write(
            d_new.join(format!("rollout-2026-10-18T00-00-00-{T9_UUID}.jsonl")),
            format!(
                "{}\n{}\n",
                meta_line("2026-10-18T00:00:00.000Z"),
                ev_line("2026-10-18T00:00:01.000Z", &shot_a)
            ),
        )
        .unwrap();
        // 同 id 但文件名未含（旧形态，兜底候选）→ local_images 指向 b.png
        std::fs::write(
            d_old.join("rollout-2026-10-17T00-00-00-legacy.jsonl"),
            format!(
                "{}\n{}\n",
                meta_line("2026-10-17T00:00:00.000Z"),
                ev_line("2026-10-17T00:00:01.000Z", &shot_b)
            ),
        )
        .unwrap();
        let entries = extract_file_paths_with_env(tmp.path(), None, None, "codex", T9_UUID, 200).0;
        let paths: Vec<String> = entries.iter().map(|e| e.path.clone()).collect();
        assert_eq!(
            paths,
            vec![shot_a.to_string_lossy().into_owned()],
            "快路径文件确定性命中（readdir 序无关），兜底同 id 文件不读"
        );

        // ---- 场景二：均不含 id → 兜底命中其中之一（readdir 序平台差异，不锁具体份）----
        let tmp2 = tempfile::tempdir().unwrap();
        let shot_c = tmp2.path().join("c.png");
        let shot_d = tmp2.path().join("d.png");
        std::fs::write(&shot_c, b"c").unwrap();
        std::fs::write(&shot_d, b"d").unwrap();
        let dir2 = tmp2.path().join(".codex/sessions/2026/10/18");
        std::fs::create_dir_all(&dir2).unwrap();
        for (name, img) in [
            ("rollout-alpha.jsonl", &shot_c),
            ("rollout-beta.jsonl", &shot_d),
        ] {
            std::fs::write(
                dir2.join(name),
                format!(
                    "{}\n{}\n",
                    meta_line("2026-10-18T00:00:00.000Z"),
                    ev_line("2026-10-18T00:00:01.000Z", img)
                ),
            )
            .unwrap();
        }
        let entries = extract_file_paths_with_env(tmp2.path(), None, None, "codex", T9_UUID, 200).0;
        assert_eq!(
            entries.len(),
            1,
            "同 id 双 rollout 单文件口径：只读定位到的一份，不跨文件混叠：{entries:?}"
        );
        let hit = entries[0].path.clone();
        assert!(
            hit == shot_c.to_string_lossy() || hit == shot_d.to_string_lossy(),
            "命中其中之一（具体哪份取决于 readdir 序，平台差异不锁）：{hit:?}"
        );
        assert_eq!(entries[0].origin, FileOrigin::User);
    }

    /// kimi 黄金夹具全链：wire 行 → map_kimi_lines → 抽取 → user 来源条目
    #[test]
    fn kimi_golden_fixture_full_chain_user_attachments() {
        let lines = crate::remote::attachment_fixtures::kimi_fixture_lines();
        let msgs = super::super::content::map_kimi_lines(&lines);
        let entries = extract_paths_from_messages(&msgs);
        let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
        assert!(
            paths.contains(&"C:/fixt/demo/brand-a.png"),
            "用户消息内联 <image path> 必须出条目：{paths:?}"
        );
        assert!(
            paths.contains(&"C:/fixt/demo/report-draft.md"),
            "用户输入内联 <file path> 必须出条目"
        );
        assert!(
            entries.iter().all(|e| e.origin == FileOrigin::User),
            "内联标记全部来自用户消息 → user 来源"
        );
        assert!(
            !paths
                .iter()
                .any(|p| p.contains("blobref") || p.contains("chart-b.png")),
            "工具读取（tool.result blobref）不属用户附件来源"
        );
    }

    /// zcode 黄金夹具全链：tmp sqlite 种入 → 注入核抽取 → source.path 与
    /// artifact 磁盘实体双条目，origin=user
    #[test]
    fn zcode_golden_fixture_full_chain_user_attachments() {
        let tmp = tempfile::tempdir().unwrap();
        let (source_path, artifact) =
            crate::remote::attachment_fixtures::seed_zcode_attachment_db(tmp.path()).unwrap();
        let (entries, truncated) = extract_file_paths_with(
            tmp.path(),
            "zcode",
            crate::remote::attachment_fixtures::ZCODE_SESSION_ID,
            200,
        );
        assert!(!truncated);
        let by_path = |p: &str| entries.iter().find(|e| e.path == p);
        let src = by_path(&source_path).expect("source.path 型附件必须入池");
        assert_eq!(src.origin, FileOrigin::User);
        let art =
            by_path(&artifact.to_string_lossy()).expect("artifact URI 必须解析到磁盘实体并入池");
        assert_eq!(art.origin, FileOrigin::User);
        assert_eq!(entries.len(), 2, "恰两附件：本地路径型 + artifact 型");
    }

    /// artifact 实体缺失（artifacts 目录被清理）→ 降级跳过，不出死链接条目
    #[test]
    fn zcode_artifact_missing_entity_degrades_to_skip() {
        let tmp = tempfile::tempdir().unwrap();
        let (source_path, artifact) =
            crate::remote::attachment_fixtures::seed_zcode_attachment_db(tmp.path()).unwrap();
        std::fs::remove_file(&artifact).unwrap();
        let (entries, _) = extract_file_paths_with(
            tmp.path(),
            "zcode",
            crate::remote::attachment_fixtures::ZCODE_SESSION_ID,
            200,
        );
        assert_eq!(entries.len(), 1, "仅剩 source.path 型附件");
        assert_eq!(entries[0].path, source_path);
    }

    /// artifact URI 解析纯函数：尾段匹配 + 多命中取字典序最小 + 越界会话空尾段拒绝
    #[test]
    fn resolve_zcode_artifact_matches_tail_and_prefers_deterministic() {
        let tmp = tempfile::tempdir().unwrap();
        // 真实目录布局：<home>/.zcode/cli/artifacts/<session>/…
        let sess = tmp.path().join(".zcode/cli/artifacts/sess_x");
        std::fs::create_dir_all(&sess).unwrap();
        std::fs::write(sess.join("prompt-a-tool-result-u1.png"), b"x").unwrap();
        std::fs::write(sess.join("prompt-b-tool-result-u1.png"), b"x").unwrap();
        let hit = resolve_zcode_artifact(tmp.path(), "sess_x/tool-result-u1").unwrap();
        assert!(
            hit.ends_with("prompt-a-tool-result-u1.png"),
            "字典序最小：{hit}"
        );
        assert!(resolve_zcode_artifact(tmp.path(), "sess_x/tool-result-missing").is_none());
        assert!(
            resolve_zcode_artifact(tmp.path(), "sess_x").is_none(),
            "无尾段拒绝"
        );
    }

    /// limit 透传：更大 limit 取到更早的工具调用（窗口机制零新增，透传既有管线）
    #[test]
    fn extract_with_env_passes_limit_through() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".claude/projects/-tmp-proj");
        std::fs::create_dir_all(&dir).unwrap();
        // 早期行（首条）+ 大量后续行：小 limit 取不到首条，大 limit 取得到
        let mut lines = vec![
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t0","name":"Write","input":{"file_path":"/tmp/proj/early.rs"}}]}}"#.to_string(),
        ];
        for i in 0..60 {
            lines.push(format!(
                r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"t{i}","name":"Write","input":{{"file_path":"/tmp/proj/late{i}.rs"}}}}]}}}}"#
            ));
        }
        std::fs::write(
            dir.join("1f2e3d4c-5b6a-4948-8276-9a0b8c7d6e5f.jsonl"),
            format!("{}\n", lines.join("\n")),
        )
        .unwrap();
        let sid = "1f2e3d4c-5b6a-4948-8276-9a0b8c7d6e5f";

        // limit=1：窗口只覆盖尾条消息（其工具调用出条目，早期文件不在窗内）
        let (small, _) = extract_file_paths_with_env(tmp.path(), None, None, "claude", sid, 1);
        assert!(
            small.iter().all(|e| !e.path.ends_with("early.rs")),
            "limit=1 只覆盖尾条（早期工具调用不在窗内），实得 {small:?}"
        );
        assert!(
            small.iter().any(|e| e.path.ends_with("late59.rs")),
            "尾条消息的文件必须在窗内，实得 {small:?}"
        );
        // limit=200：窗口覆盖全量 → 首条也可见
        let (big, _) = extract_file_paths_with_env(tmp.path(), None, None, "claude", sid, 200);
        assert!(
            big.iter().any(|e| e.path.ends_with("early.rs")),
            "放大 limit 后早期文件必须可见（窗口透传生效）"
        );
    }

    // ==== Task 9：七工具提取链路 fixture（真实 toolArgs 形态口径，逐工具探测证据
    // 见 task-9-report.md）。全链路 = tempdir home → content 层统一出口 → 泛化提取。
    // claude 已有 extract_file_paths_with_reads_through_content_layer（Task 8 实机验证）。====

    const T9_UUID: &str = "1f2e3d4c-5b6a-4948-8276-9a0b8c7d6e5f";

    /// ZCode tmp sqlite（message + part 表，content.rs 测试同款 schema）
    fn t9_zcode_db(home: &Path) -> rusqlite::Connection {
        let db = home.join(".zcode/cli/db/db.sqlite");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE message (
                id TEXT PRIMARY KEY, session_id TEXT, sequence INTEGER,
                time_created INTEGER, data TEXT
             );
             CREATE TABLE part (
                id TEXT PRIMARY KEY, message_id TEXT, sequence INTEGER, data TEXT
             );",
        )
        .unwrap();
        conn
    }

    /// 实测形态（本机 ~/.zcode 真实库，4646+758+3370 命中）：Edit/Write/Read 的
    /// state.input 用 file_path 键；Bash 的 command 键不是路径参数——不得误收
    #[test]
    fn extract_chain_zcode_tool_part_input_file_path() {
        let tmp = tempfile::tempdir().unwrap();
        let conn = t9_zcode_db(tmp.path());
        conn.execute(
            "INSERT INTO message VALUES ('m1', 'sess-t9', 1, 100, '{\"role\":\"assistant\",\"semantics\":{\"kind\":\"assistant\"}}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('p1', 'm1', 1, '{\"type\":\"tool\",\"tool\":\"Edit\",\"state\":{\"input\":{\"file_path\":\"/tmp/proj/src/main.rs\",\"old_string\":\"a\",\"new_string\":\"b\"}}}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('p2', 'm1', 2, '{\"type\":\"tool\",\"tool\":\"Bash\",\"state\":{\"input\":{\"command\":\"cat /etc/hostname\"}}}')",
            [],
        )
        .unwrap();
        assert_eq!(
            paths_of(&extract_file_paths_with(tmp.path(), "zcode", "sess-t9", 200).0),
            vec!["/tmp/proj/src/main.rs".to_string()],
            "zcode state.input.file_path 收集；bash command 不收"
        );
    }

    /// 实测形态（本机 ~/.codex 真实 rollout 抽样 40 份）：view_image 的 arguments.path
    /// 是唯一成规模的文件路径键；apply_patch 的 command 是补丁全文（路径只是嵌在
    /// 补丁字符串里，不是路径参数键）——嵌在串内的路径不得被误收
    #[test]
    fn extract_chain_codex_rollout_function_call_arguments() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".codex/sessions/2026/09/15");
        std::fs::create_dir_all(&dir).unwrap();
        let rollout = dir.join(format!("rollout-2026-09-15T00-00-00-{T9_UUID}.jsonl"));
        let meta = format!(
            r#"{{"timestamp":"2026-09-15T00:00:00.000Z","type":"session_meta","payload":{{"id":"{T9_UUID}","cwd":"/tmp/proj"}}}}"#
        );
        let view_image = r#"{"timestamp":"2026-09-15T00:00:10.000Z","type":"response_item","payload":{"type":"function_call","name":"view_image","arguments":"{\"path\":\"/tmp/shots/page1.png\"}"}}"#;
        let apply_patch = r#"{"timestamp":"2026-09-15T00:00:20.000Z","type":"response_item","payload":{"type":"function_call","name":"apply_patch","arguments":"{\"command\":\"*** Add File: /tmp/proj/embedded.rs\"}"}}"#;
        std::fs::write(&rollout, format!("{meta}\n{view_image}\n{apply_patch}\n")).unwrap();
        assert_eq!(
            paths_of(&extract_file_paths_with(tmp.path(), "codex", T9_UUID, 200).0),
            vec!["/tmp/shots/page1.png".to_string()],
            "codex arguments.path 收集；补丁串内嵌路径不收"
        );
    }

    /// dsh tmp home zstd 代际（content.rs 测试同款 header/events 编码）。
    /// 实测形态（本机 ~/.dsh 21 份代际日志）：read/write/edit/read_image 的
    /// arguments.file_path；present 的 files[].path（数组嵌套递归）；bash 的
    /// command 是命令串——不得误收
    #[test]
    fn extract_chain_dsh_tool_call_arguments() {
        let tmp = tempfile::tempdir().unwrap();
        let header = r#"{"type":"session","version":3,"id":"session-t9","cwd":"/tmp/proj","createdAt":1000,"isSeeded":false}"#;
        let events = concat!(
            r#"{"type":"tool/call","seq":10,"time":1112,"data":{"name":"edit","callId":"c1","arguments":"{\"file_path\":\"/tmp/proj/src/a.rs\",\"old_string\":\"x\",\"new_string\":\"y\"}"}}"#,
            "\n",
            r#"{"type":"tool/call","seq":11,"time":1113,"data":{"name":"bash","callId":"c2","arguments":"{\"command\":\"ls /etc\"}"}}"#,
            "\n",
            r#"{"type":"tool/call","seq":12,"time":1114,"data":{"name":"present","callId":"c3","arguments":"{\"files\":[{\"path\":\"/tmp/proj/docs/report.md\",\"description\":\"d\"}]}"}}"#,
            "\n",
        );
        let frame = zstd::stream::encode_all(format!("{header}\n{events}").as_bytes(), 3).unwrap();
        let sess = tmp.path().join(".dsh/sessions/--proj--/escaped~dir");
        std::fs::create_dir_all(&sess).unwrap();
        std::fs::write(sess.join("session.v3.jsonl.zstd"), &frame).unwrap();
        assert_eq!(
            paths_of(&extract_file_paths_with(tmp.path(), "dsh", "session-t9", 200).0),
            vec![
                // lastSeq 降序：report.md 出现于 seq 12、a.rs 于 seq 10（用户裁决 1）
                "/tmp/proj/docs/report.md".to_string(),
                "/tmp/proj/src/a.rs".to_string(),
            ],
            "dsh arguments.file_path 收集 + files[].path 嵌套收集；bash command 不收"
        );
    }

    /// Kimi tmp home（session_index 定位 + wire.jsonl）。实测形态（本机
    /// ~/.kimi-code 35 份 wire）：Read/Edit/Write/Grep 的 args.path；另有旧版
    /// Read 用 args.file（3 实测绝对路径样本）——file 键须在收集名单内
    #[test]
    fn extract_chain_kimi_wire_tool_call_args() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join(".kimi-code");
        let session_dir = home
            .join("sessions/wd_t9")
            .join(format!("session_{T9_UUID}"));
        std::fs::create_dir_all(session_dir.join("agents/main")).unwrap();
        let lines = concat!(
            r#"{"type":"context.append_loop_event","event":{"type":"tool.call","toolCallId":"c1","name":"Edit","args":{"path":"/tmp/proj/src/m.rs","old_string":"a","new_string":"b"}},"time":100}"#,
            "\n",
            r#"{"type":"context.append_loop_event","event":{"type":"tool.call","toolCallId":"c2","name":"Read","args":{"file":"/tmp/proj/README.md","offset":10,"limit":80}},"time":200}"#,
            "\n",
            r#"{"type":"context.append_loop_event","event":{"type":"tool.call","toolCallId":"c3","name":"Bash","args":{"command":"ls /tmp"}},"time":300}"#,
            "\n",
        );
        std::fs::write(session_dir.join("agents/main/wire.jsonl"), lines).unwrap();
        let index = serde_json::json!({
            "sessionId": T9_UUID,
            "sessionDir": session_dir.to_string_lossy(),
            "workDir": "/tmp/proj",
        })
        .to_string();
        std::fs::write(home.join("session_index.jsonl"), format!("{index}\n")).unwrap();
        assert_eq!(
            paths_of(&extract_file_paths_with(tmp.path(), "kimi", T9_UUID, 200).0),
            vec![
                // lastSeq 降序：README.md 行后于 m.rs 行（用户裁决 1）
                "/tmp/proj/README.md".to_string(),
                "/tmp/proj/src/m.rs".to_string(),
            ],
            "kimi args.path 与旧版 args.file 均收集；bash command 不收"
        );
    }

    /// WorkBuddy tmp home（projects 扫描定位）。实测形态（本机 ~/.workbuddy）：
    /// OpenAI 风格 function_call 的 arguments.file_path（Read/Write/Edit）
    #[test]
    fn extract_chain_workbuddy_function_call_arguments() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".workbuddy/projects/-tmp-proj");
        std::fs::create_dir_all(&dir).unwrap();
        let lines = concat!(
            r#"{"type":"message","role":"user","content":[{"type":"text","text":"改一下"}]}"#,
            "\n",
            r#"{"type":"function_call","name":"Edit","arguments":"{\"file_path\":\"/tmp/proj/src/wb.rs\",\"old_string\":\"a\",\"new_string\":\"b\"}"}"#,
            "\n",
            r#"{"type":"function_call","name":"Bash","arguments":"{\"command\":\"cat /etc/hosts\"}"}"#,
            "\n",
        );
        std::fs::write(dir.join(format!("{T9_UUID}.jsonl")), lines).unwrap();
        assert_eq!(
            paths_of(&extract_file_paths_with(tmp.path(), "workbuddy", T9_UUID, 200).0),
            vec!["/tmp/proj/src/wb.rs".to_string()],
            "workbuddy arguments.file_path 收集；bash command 不收"
        );
    }

    /// OpenCode tmp sqlite。本机库无 tool part 样本（实测只有 text/patch）——
    /// 形态按官方文档合成：edit/write/read 的 state.input 用 filePath 驼峰键
    /// （opencode.ai/docs/tools 与 issue #729 交叉确认），须在收集名单内
    #[test]
    fn extract_chain_opencode_tool_part_state_input() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join(".local/share/opencode/opencode.db");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part (message_id TEXT, data TEXT, time_created INTEGER);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('m1', ?1, 100, '{\"role\":\"assistant\"}')",
            ["sess-t9-oc"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('m1', '{\"type\":\"tool\",\"tool\":\"edit\",\"state\":{\"input\":{\"filePath\":\"/tmp/proj/src/oc.ts\",\"oldString\":\"a\",\"newString\":\"b\"}}}', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('m1', '{\"type\":\"tool\",\"tool\":\"bash\",\"state\":{\"input\":{\"command\":\"ls\"}}}', 2)",
            [],
        )
        .unwrap();
        assert_eq!(
            paths_of(&extract_file_paths_with(tmp.path(), "opencode", "sess-t9-oc", 200).0),
            vec!["/tmp/proj/src/oc.ts".to_string()],
            "opencode state.input.filePath（驼峰）收集；bash command 不收"
        );
    }

    /// OpenClaw tmp sqlite（acp_replay_events）。协议形态（sessionUpdate/rawInput）
    /// 为 2026-09-15 实机探测确认，但本机库无 tool_call 事件样本、rawInput 内的
    /// 路径键名无实测依据——合成用 file_path 锁「replay → toolArgs → 提取」链路，
    /// 真实键名若不同，泛化名单（path/file/filePath 等）大概率兜住（低置信度备案）
    #[test]
    fn extract_chain_openclaw_acp_tool_call_raw_input() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join(".openclaw/state/openclaw.sqlite");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE acp_replay_events (
                session_id TEXT NOT NULL, seq INTEGER NOT NULL, at INTEGER NOT NULL,
                session_key TEXT NOT NULL, run_id TEXT, update_json TEXT NOT NULL,
                PRIMARY KEY (session_id, seq)
             );",
        )
        .unwrap();
        let ins = |seq: i64, update: &str| {
            conn.execute(
                "INSERT INTO acp_replay_events (session_id, seq, at, session_key, update_json) VALUES ('s-t9', ?1, ?2, 'k', ?3)",
                rusqlite::params![seq, seq * 100, update],
            )
            .unwrap();
        };
        ins(
            1,
            r#"{"sessionUpdate":"tool_call","toolCallId":"c1","title":"write","rawInput":{"file_path":"/tmp/proj/src/oclaw.rs","content":"x"}}"#,
        );
        ins(
            2,
            r#"{"sessionUpdate":"tool_call","toolCallId":"c2","title":"bash","rawInput":{"command":"ls /tmp"}}"#,
        );
        assert_eq!(
            paths_of(&extract_file_paths_with(tmp.path(), "openclaw", "s-t9", 200).0),
            vec!["/tmp/proj/src/oclaw.rs".to_string()],
            "openclaw rawInput 经 ACP 映射后收集；bash command 不收"
        );
    }

    /// 计划测试名保留：注入核全链路（tempdir home 的 claude fixture → 统一出口 → 提取）。
    /// Task 9 已按同款为其余七工具补 fixture（上方 extract_chain_* 系列）。
    #[test]
    fn extract_file_paths_with_reads_through_content_layer() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp
            .path()
            .join(".claude")
            .join("projects")
            .join("-tmp-proj");
        std::fs::create_dir_all(&proj).unwrap();
        let sid = "0f1e2d3c-4b5a-4948-8276-9a0b8c7d6e5f";
        let line = r#"{"type":"assistant","timestamp":"2026-09-15T00:00:00Z","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Write","input":{"file_path":"/tmp/proj/src/main.rs","content":"fn main(){}"}}]}}"#;
        std::fs::write(proj.join(format!("{sid}.jsonl")), format!("{line}\n")).unwrap();
        assert_eq!(
            paths_of(&extract_file_paths_with(tmp.path(), "claude", sid, 200).0),
            vec!["/tmp/proj/src/main.rs".to_string()],
            "全链路：content 层读取 → tool-call 参数提取"
        );
        // 会话不存在 → 空表（不 Err，文件面板是增强能力）
        assert!(
            extract_file_paths_with(tmp.path(), "claude", "missing", 200)
                .0
                .is_empty()
        );
    }

    /// 终审 Important 1：/session-files 与 /session-messages 数据同源——DSH_HOME /
    /// KIMI_CODE_HOME 数据源重定向必须同样作用到文件面板提取。env 值以**参数**注入
    /// （dsh_env_home_redirects_data_root 同款模式，测试零真实 env 接触）。旧实现恒走
    /// None env（read_session_messages_with）——设了 env 的机器上详情页消息正常、
    /// 文件面板静默空表，本测试在旧实现下必红
    #[test]
    fn extract_file_paths_env_redirect_reaches_file_panel() {
        // ---- dsh：会话数据只在 DSH_HOME 根下（home 下无任何 dsh 数据）----
        let tmp = tempfile::tempdir().unwrap();
        let dsh_env_dir = tempfile::tempdir().unwrap();
        let header = r#"{"type":"session","version":3,"id":"session-env","cwd":"/tmp/proj","createdAt":1000,"isSeeded":false}"#;
        let events = r#"{"type":"tool/call","seq":10,"time":1112,"data":{"name":"edit","callId":"c1","arguments":"{\"file_path\":\"/tmp/proj/src/env.rs\",\"old_string\":\"x\",\"new_string\":\"y\"}"}}"#;
        let frame =
            zstd::stream::encode_all(format!("{header}\n{events}\n").as_bytes(), 3).unwrap();
        let sess = dsh_env_dir.path().join("sessions/--proj--/escaped~dir");
        std::fs::create_dir_all(&sess).unwrap();
        std::fs::write(sess.join("session.v3.jsonl.zstd"), &frame).unwrap();

        let dsh_env = dsh_env_dir.path().to_str().unwrap().to_string();
        assert_eq!(
            paths_of(
                &extract_file_paths_with_env(
                    tmp.path(),
                    Some(dsh_env.as_str()),
                    None,
                    "dsh",
                    "session-env",
                    200,
                )
                .0
            ),
            vec!["/tmp/proj/src/env.rs".to_string()],
            "DSH_HOME 重定向必须作用到文件面板提取（与详情页消息同源）"
        );
        // env 未设形态（None）→ 回落 home/.dsh → 无数据 → 空表
        assert!(
            extract_file_paths_with_env(tmp.path(), None, None, "dsh", "session-env", 200)
                .0
                .is_empty()
        );

        // ---- kimi：会话数据只在 KIMI_CODE_HOME 根下 ----
        let kimi_env_dir = tempfile::tempdir().unwrap();
        let session_dir = kimi_env_dir
            .path()
            .join("sessions/wd_env")
            .join(format!("session_{T9_UUID}"));
        std::fs::create_dir_all(session_dir.join("agents/main")).unwrap();
        let wire = concat!(
            r#"{"type":"context.append_loop_event","event":{"type":"tool.call","toolCallId":"c1","name":"Edit","args":{"path":"/tmp/proj/src/kimi-env.rs","old_string":"a","new_string":"b"}},"time":100}"#,
            "\n",
        );
        std::fs::write(session_dir.join("agents/main/wire.jsonl"), wire).unwrap();
        let index = serde_json::json!({
            "sessionId": T9_UUID,
            "sessionDir": session_dir.to_string_lossy(),
            "workDir": "/tmp/proj",
        })
        .to_string();
        std::fs::write(
            kimi_env_dir.path().join("session_index.jsonl"),
            format!("{index}\n"),
        )
        .unwrap();

        let kimi_env = kimi_env_dir.path().to_str().unwrap().to_string();
        assert_eq!(
            paths_of(
                &extract_file_paths_with_env(
                    tmp.path(),
                    None,
                    Some(kimi_env.as_str()),
                    "kimi",
                    T9_UUID,
                    200
                )
                .0
            ),
            vec!["/tmp/proj/src/kimi-env.rs".to_string()],
            "KIMI_CODE_HOME 重定向必须作用到文件面板提取（与详情页消息同源）"
        );
        assert!(
            extract_file_paths_with_env(tmp.path(), None, None, "kimi", T9_UUID, 200)
                .0
                .is_empty(),
            "env 未设形态回落 ~/.kimi-code → 无数据 → 空表"
        );
    }
    /// MASTER-PLAN §0.2〔D22〕：预览不再按目录或凭据名称限制普通文件。
    #[test]
    fn credential_named_and_ordinary_files_are_readable_after_d22() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let cwd = tmp.path().to_str().unwrap();
        let home = home.to_str().unwrap();
        for relative in [
            "home/work/myproj/.env",
            "home/work/myproj/.env.production",
            "home/work/myproj/deploy.pem",
            "home/work/myproj/server.key",
            "home/work/myproj/id_ed25519",
            "other-volume/.dsh/authorization.key",
            "other-volume/.tuvis/tuvis.db",
            "home/Desktop/notes.md",
            "home/Downloads/report.txt",
            "elsewhere/screenshot.png",
            "home/work/myproj/env.example",
            "home/work/myproj/credentials-notes.md",
        ] {
            let path = tmp.path().join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"fixture").unwrap();
            assert_eq!(
                read_file_safe(cwd, path.to_str().unwrap(), Some(home))
                    .unwrap()
                    .0,
                b"fixture"
            );
        }
        for (relative, limit) in [
            ("other-volume/.dsh/oversize.txt", MAX_PREVIEW_BYTES),
            ("other-volume/.dsh/oversize.png", MAX_PREVIEW_BYTES),
        ] {
            let path = tmp.path().join(relative);
            std::fs::File::create(&path)
                .unwrap()
                .set_len(limit + 1)
                .unwrap();
            assert_eq!(
                read_file_safe(cwd, relative, Some(home)).unwrap_err(),
                FileRejectReason::TooLarge
            );
        }
    }
}

#[test]
fn agy_p4_t20_f1_preview() {
    for path in [
        r"/tmp/project:1/a.txt",
        r"\\?\C:\project\a.txt",
        r"C:\project\a.txt",
        r"C:/project/a.txt",
    ] {
        assert_eq!(
            extract_inline_markup_paths(&format!(r#"<file path="{path}">"#)),
            [path]
        );
    }
    for path in [
        r"blobref:abc.txt",
        r"https://example.invalid/name",
        r"\\?\UNC\name\file",
        r"\\.\pipe\file",
        r"\\server\share\p.txt",
        r"//server/share/file",
        r"/\server\share\p.txt",
        r"\/server/share/p.txt",
        r"\project\a.txt",
        r"C:foo",
        r"C:foo/a.txt",
        r"C:foo\a.txt",
        r"x:abc.txt",
        r"\\?\GLOBALROOT\Device\a",
    ] {
        assert!(
            extract_inline_markup_paths(&format!(r#"<file path="{path}">"#)).is_empty(),
            "unexpectedly allowed: {path}"
        );
    }
}
