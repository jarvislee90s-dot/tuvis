//! 新建会话路径校验及正式提交时的本机目录准备。
//! 黑名单 = 两张表：
//! ① remote::files::SENSITIVE_DIRS（读侧凭据表）——create 域**策略扩展**为全局段匹配
//!    （读侧原语义是「仅主目录内」，见 files.rs 表注释：「黑名单仅作用于**用户主目录
//!    范围内**（凭据高价值区）；主目录之外不设路径级防线」；扩展理由：起 CLI 的目录
//!    与读文件同等敏感——会话工作目录落在凭据目录里同样不可接受）；
//! ② CREATE_SYSTEM_DIRS（create 专属）——系统关键目录，读侧从不需要（低敏）但建会话必须拦。
//!
//! 失败码词表（wire 值，端点层直出）：empty / non_ascii_path / not_local_volume /
//! bad_windows_form / not_absolute / blacklisted。

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// 路径拒绝原因：`code` 为 wire 失败码（移动端按码出文案），`message` 为诊断备注。
#[derive(Debug)]
pub struct PathReject {
    pub code: &'static str,
    pub message: String,
}

/// 系统关键目录（create 专属；windows = 段匹配：大小写折叠 + 分隔符双态归一）。
const CREATE_SYSTEM_DIRS_WIN: &[&str] = &[
    "windows",
    "program files",
    "program files (x86)",
    "programdata",
];

/// 系统关键目录（create 专属；macos = 前缀匹配，须卡段边界——`/usr` 命中 `/usr/bin`
/// 而不误伤 `/Users/...`）。
const CREATE_SYSTEM_DIRS_MAC: &[&str] = &[
    "/system", "/library", "/private", "/bin", "/sbin", "/etc", "/usr",
];

/// 新建会话路径校验（纯函数，只判不建；递归创建在状态机校验段）。
/// `platform` = "windows" | "macos"（仅识别 "windows"，其余值一律走 POSIX 形态判别
/// ——Windows 形态会以 `not_absolute` 拒、不会放行，fail-closed）。
/// **trim 契约（评审 I1）**：判定基于 `trim()` 后形态；调用方（C6 状态机）必须以
/// **同一 trim 后的路径**执行 `create_dir_all` 与起窗 cwd——不得拿原始串落盘，
/// 否则尾随空白会在盘上建出带空格的目录。
pub fn validate(path: &str, platform: &str) -> Result<(), PathReject> {
    let p = path.trim();
    if p.is_empty() {
        return Err(rej("empty", "路径为空"));
    }
    if !p.is_ascii() {
        return Err(rej("non_ascii_path", "v1 路径限纯 ASCII（CJK 路径留后批）"));
    }
    // UNC / 网络路径先拦（`\\` 与 `//` 双形态，平台无关；spec：v1 仅本地卷）
    if p.starts_with(r"\\") || p.starts_with("//") {
        return Err(rej("not_local_volume", "v1 仅本地卷，UNC/网络路径不入本批"));
    }
    if platform == "windows" {
        // 三态判别（验收 SSOT：测试逐条驱动）：
        //   `/` 开头 = POSIX 形态跑在 windows → bad_windows_form；
        //   `X:\` / `X:/` 盘符形态 → 过；
        //   其余（无盘符的相对/裸名）→ not_absolute。
        if p.starts_with('/') {
            return Err(rej(
                "bad_windows_form",
                "POSIX 形态路径不能作 Windows 绝对路径",
            ));
        }
        let b = p.as_bytes();
        let drive = b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && (b[2] == b'\\' || b[2] == b'/');
        if !drive {
            return Err(rej("not_absolute", "Windows 路径须为 X:\\ 盘符绝对形态"));
        }
    } else if !p.starts_with('/') {
        return Err(rej("not_absolute", "macOS 路径须为 / 开头绝对路径"));
    }
    if let Some(hit) = hits_blacklist(p, platform) {
        return Err(rej(
            "blacklisted",
            &format!(
                "路径命中危险目录黑名单（命中段「{}」，{}）",
                hit.segment, hit.table
            ),
        ));
    }
    Ok(())
}

/// Windows 会把目录名尾部的点和空白折叠掉；安全判定与待创建名称必须先采用同一语义。
fn normalize_windows_component(component: &str) -> &str {
    component.trim_end_matches(['.', ' '])
}

fn normalize_missing_component(name: OsString, platform: &str) -> std::io::Result<OsString> {
    if platform != "windows" {
        return Ok(name);
    }
    let text = name.to_string_lossy();
    let normalized = normalize_windows_component(&text);
    if normalized.is_empty() || normalized == "." || normalized == ".." {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("CREATE_PATH_UNVERIFIABLE: 待创建名只有尾部点/空白或相对段：{text}"),
        ));
    }
    Ok(OsString::from(normalized))
}

#[derive(Debug)]
struct ActualTargetPlan {
    anchor: PathBuf,
    /// 逆序保存，创建时从尾部向前消费。
    missing: Vec<OsString>,
}

impl ActualTargetPlan {
    fn path(&self) -> PathBuf {
        let mut path = self.anchor.clone();
        for name in self.missing.iter().rev() {
            path.push(name);
        }
        path
    }
}

/// 在任何创建副作用之前解析实际落点：最深的现存祖先必须能 canonicalize 为目录，
/// 尚不存在的尾段先按 Win32 尾部点/空白语义归一，且只能是普通名称。
fn plan_actual_target(path: &Path, platform: &str) -> std::io::Result<ActualTargetPlan> {
    let mut ancestor = path;
    let mut missing: Vec<OsString> = Vec::new();
    loop {
        match std::fs::symlink_metadata(ancestor) {
            Ok(_) => {
                let anchor = ancestor.canonicalize()?;
                if !anchor.is_dir() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::NotADirectory,
                        format!(
                            "CREATE_PATH_UNVERIFIABLE: 创建目标的现存祖先不是目录：{}",
                            ancestor.display()
                        ),
                    ));
                }
                return Ok(ActualTargetPlan { anchor, missing });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // `file_name` 只接受普通尾段；`..`、裸根和前缀不能作为待创建名称。
                let name = ancestor.file_name().ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!(
                            "CREATE_PATH_UNVERIFIABLE: 待创建路径含无法验证的尾段：{}",
                            ancestor.display()
                        ),
                    )
                })?;
                missing.push(normalize_missing_component(name.to_os_string(), platform)?);
                ancestor = ancestor.parent().ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        format!(
                            "CREATE_PATH_UNVERIFIABLE: 找不到可验证的现存祖先：{}",
                            path.display()
                        ),
                    )
                })?;
            }
            Err(error) => return Err(error),
        }
    }
}

/// 创建前完整校验并返回后续 mkdir / 起窗共用的实际路径；本函数自身绝不创建目录。
/// Windows 的 canonical verbatim 前缀在校验后剥离，与既有起窗 cwd 口径一致。
pub fn validate_actual_target(path: &str, platform: &str) -> Result<String, PathReject> {
    validate(path, platform)?;
    let plan =
        plan_actual_target(Path::new(path.trim()), platform).map_err(|error| PathReject {
            code: "mkdir_failed",
            message: format!(
                "CREATE_PATH_UNVERIFIABLE: 创建前无法验证实际落点（{}）：{error}",
                path.trim()
            ),
        })?;
    let resolved = plan.path();
    let resolved = resolved.to_string_lossy();
    let resolved = if platform == "windows" {
        resolved.trim_start_matches(r"\\?\").to_owned()
    } else {
        resolved.into_owned()
    };
    validate(&resolved, platform)?;
    Ok(resolved)
}

/// 起窗前继续持有同一个目录的防替换租约，身份与路径必须同时匹配。
#[cfg(windows)]
pub struct VerifiedTargetDir {
    directory: CreateDirectory,
    _lease: DirectoryLease,
}

#[cfg(windows)]
impl VerifiedTargetDir {
    pub fn path(&self) -> &str {
        &self.directory.path
    }
    pub fn verify_before_launch(&self, expected_dir: &str) -> Result<(), PathReject> {
        if !win::same_path(Path::new(self.path()), Path::new(expected_dir))
            || !self.directory.still_current()
        {
            return Err(unresolved());
        }
        Ok(())
    }
}

#[cfg(windows)]
pub fn create_actual_target_guard(path: &str) -> Result<VerifiedTargetDir, PathReject> {
    let path = validate_actual_target(path, "windows")?;
    let (directory, created) = prepare_windows_directory(&path)?;
    let lease = created
        .or_else(|| directory.acquire_lease())
        .ok_or_else(unresolved)?;
    Ok(VerifiedTargetDir {
        directory,
        _lease: lease,
    })
}

#[cfg(windows)]
pub fn create_actual_target(path: &str) -> Result<String, PathReject> {
    Ok(create_actual_target_guard(path)?.path().to_owned())
}

/// Windows 目录的物理身份（卷序列号 + NTFS 文件 id，同一句柄读出）。
/// 0/0 这类不可证明身份一律视为不可用，绝不据此放行。
#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct WindowsDirectoryIdentity {
    volume_serial: u32,
    file_index: u64,
}

/// 原生新建固定首次核验的规范目录及文件系统身份。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct CreateDirectory {
    pub path: String,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(windows)]
    #[serde(default)]
    identity: Option<WindowsDirectoryIdentity>,
}

impl CreateDirectory {
    pub(crate) fn still_current(&self) -> bool {
        validate_existing(&self.path).is_ok_and(|current| current == *self)
    }

    /// 起窗边界持锁句柄（Windows）：打开目录并核对「真值路径 + 物理身份」仍等于
    /// 本记录，成功后返回不可伪造的 RAII guard——guard 存活期间该目录不能被
    /// 改名/删除（句柄共享模式不含 FILE_SHARE_DELETE），起窗 cwd 不会被换掉。
    /// 外部只能拿到 guard 本身，无法构造或改写它。
    #[cfg(windows)]
    pub(crate) fn acquire_lease(&self) -> Option<DirectoryLease> {
        let expected = self.identity?;
        let handle =
            win::open_plain_directory(std::path::Path::new(&self.path), win::ACCESS_READ).ok()?;
        let final_path = win::final_path(&handle).ok()?;
        if !win::same_path(std::path::Path::new(&self.path), &final_path) {
            return None;
        }
        let actual = win::identity(&handle).ok()?;
        if actual != expected {
            return None;
        }
        Some(DirectoryLease { _handle: handle })
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn stat_key(&self) -> String {
        format!("{}:{}", self.device, self.inode)
    }
}

/// 起窗边界目录租约（Windows RAII）：由新建句柄直接转交或 [`CreateDirectory::acquire_lease`]
/// 产出；持有期间底层目录句柄不关闭，目录无法被改名/删除。
#[cfg(windows)]
pub(crate) struct DirectoryLease {
    _handle: std::fs::File,
}

/// 原生新建的预览与回读只核对既有目录。原始路径和真实落点均过 D21 校验链。
pub(crate) fn validate_existing(path: &str) -> Result<CreateDirectory, PathReject> {
    validate(path, std::env::consts::OS)?;
    let canonical = std::fs::canonicalize(path.trim()).map_err(|_| unresolved())?;
    #[cfg(windows)]
    let (canonical, identity) = {
        // 同一真实落点先开目录句柄：真值路径、卷根与物理身份都从**已打开的
        // 真实对象**读出，而不是信请求文本或 canonicalize 的文本形态。
        let handle = win::open_for_validation(&canonical).map_err(|_| unresolved())?;
        let final_path = win::final_path(&handle).map_err(|_| unresolved())?;
        // canonicalize 与句柄真值分别可能带/不带 `\\?\`，比较前统一归一。
        if !win::same_path(&canonical, &final_path) {
            return Err(unresolved());
        }
        // 本地卷按**已打开对象**的卷 GUID 判型（不拿请求文本或盘符猜）：
        // 映射网络盘/无固定盘挂载证据的拓扑一律拒绝（fail closed）。
        win::require_local_volume(&handle)?;
        let identity = win::identity(&handle).map_err(|_| unresolved())?;
        (final_path, identity)
    };
    if !canonical.is_dir() {
        return Err(unresolved());
    }
    let directory = canonical
        .to_str()
        .ok_or_else(|| rej("non_ascii_path", "ASCII project paths are required"))?;
    validate(directory, std::env::consts::OS)?;
    if directory != directory.trim() {
        return Err(unresolved());
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let path =
            std::ffi::CString::new(canonical.as_os_str().as_bytes()).map_err(|_| unresolved())?;
        let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: path 以 NUL 结尾，stat 指向可写的 statfs；成功时内核完整初始化。
        if unsafe { libc::statfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
            return Err(unresolved());
        }
        if unsafe { stat.assume_init() }.f_flags & libc::MNT_LOCAL as u32 == 0 {
            return Err(rej("not_local_volume", "Only local volumes are supported"));
        }
    }
    #[cfg(unix)]
    let (device, inode) = {
        use std::os::unix::fs::MetadataExt;
        let metadata = canonical.metadata().map_err(|_| unresolved())?;
        if !metadata.is_dir() {
            return Err(unresolved());
        }
        (metadata.dev(), metadata.ino())
    };
    Ok(CreateDirectory {
        path: directory.to_owned(),
        #[cfg(unix)]
        device,
        #[cfg(unix)]
        inode,
        #[cfg(windows)]
        identity: Some(identity),
    })
}

/// 仅在正式提交中准备合法的缺失目录；不沿符号链接创建新目录。
pub(crate) fn prepare_native_create_directory(path: &str) -> Result<CreateDirectory, PathReject> {
    #[cfg(target_os = "macos")]
    {
        use std::ffi::CString;
        use std::fs::{self, File};
        use std::os::fd::{AsRawFd, FromRawFd};
        use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
        use std::path::{Component, Path, PathBuf};

        let existing_error = match validate_existing(path) {
            Ok(existing) => return Ok(existing),
            Err(error) => error,
        };
        validate(path, std::env::consts::OS)?;
        let requested = Path::new(path.trim());
        // 已有目标（含链接）必须保留原有 D21 拒绝结果，不进入建目录分支。
        if !fs::symlink_metadata(requested)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        {
            return Err(existing_error);
        }
        // 在第一次落盘前确认整个路径不含上级跳转或 NUL。
        let components = requested
            .components()
            .skip(1)
            .map(|part| match part {
                Component::Normal(name) => CString::new(name.as_bytes()).map_err(|_| unresolved()),
                _ => Err(unresolved()),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut parent = File::open("/").map_err(|_| unresolved())?;
        let mut resolved = PathBuf::from("/");
        for part in components {
            let open = || {
                // SAFETY: parent fd 和 NUL 结尾的单个组件在调用期间有效。
                let fd = unsafe {
                    libc::openat(
                        parent.as_raw_fd(),
                        part.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
                if fd < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // SAFETY: fd 成功打开，所有权交给 File。
                Ok(unsafe { File::from_raw_fd(fd) })
            };
            let next = match open() {
                Ok(directory) => directory,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let visible = validate_existing(resolved.to_str().ok_or_else(unresolved)?)?;
                    let opened = parent.metadata().map_err(|_| unresolved())?;
                    if visible.device != opened.dev() || visible.inode != opened.ino() {
                        return Err(unresolved());
                    }
                    // SAFETY: mkdirat 相对已经复核的父目录 fd；part 不是路径或链接。
                    let rc = unsafe { libc::mkdirat(parent.as_raw_fd(), part.as_ptr(), 0o700) };
                    if rc != 0
                        && std::io::Error::last_os_error().kind()
                            != std::io::ErrorKind::AlreadyExists
                    {
                        return Err(unresolved());
                    }
                    open().map_err(|_| unresolved())?
                }
                Err(_) => return Err(unresolved()),
            };
            let name = std::ffi::OsStr::from_bytes(part.as_bytes());
            resolved.push(name);
            parent = next;
        }
        if fs::canonicalize(requested).map_err(|_| unresolved())? != resolved {
            return Err(unresolved());
        }
        let result = validate_existing(path)?;
        let opened = parent.metadata().map_err(|_| unresolved())?;
        if result.device != opened.dev() || result.inode != opened.ino() {
            return Err(unresolved());
        }
        Ok(result)
    }
    #[cfg(windows)]
    {
        prepare_windows_directory(path).map(|(directory, _)| directory)
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    validate_existing(path)
}

#[cfg(windows)]
fn prepare_windows_directory(
    path: &str,
) -> Result<(CreateDirectory, Option<DirectoryLease>), PathReject> {
    // 已有目标（含链接或普通文件）：只做真实落点核验，原样返回 D21 拒绝结果，
    // 不进入建目录分支；也不允许把「先建后验」倒退回来。
    let existing_error = match validate_existing(path) {
        Ok(existing) => return Ok((existing, None)),
        Err(error) => error,
    };
    let requested = path.trim();
    validate(requested, std::env::consts::OS)?;
    // 只有 NotFound 才算「目标缺失」；其它 stat 结果（存在但不可核验、
    // 权限/IO 异常）一律保留原拒绝或 fail closed，不进入创建分支。
    match std::fs::symlink_metadata(requested) {
        Ok(_) => return Err(existing_error),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(unresolved()),
    }
    // 逐段预验 + 定位最近的真实已有祖先：任何一段不合规都在落盘前拒绝。
    let plan = win::plan_missing_path(requested)?;
    // 已有祖先必须以目录句柄锚定，真值路径与物理身份都从同一句柄读出；
    // 之后所有新段都以该句柄为 RootDirectory 相对创建，绝不按裸路径 mkdir。
    let parent = win::open_plain_directory(&plan.anchored, win::ACCESS_TRAVERSE)
        .map_err(|_| unresolved())?;
    let anchored_final = win::final_path(&parent).map_err(|_| unresolved())?;
    if !win::same_path(&plan.anchored, &anchored_final) {
        return Err(unresolved());
    }
    // 已有祖先本身必须是合规的本地真实目录（防 junction/映射卷借祖先换根）。
    // 卷证据取自这个已打开祖先句柄，而不是切盘根猜类型。
    win::require_local_volume(&parent)?;
    let anchored_canonical = win::normalize_dos_path(anchored_final.clone())
        .map_err(|_| rej("not_local_volume", "Only local volumes are supported"))?;
    validate_existing(
        anchored_canonical
            .to_str()
            .ok_or_else(|| rej("non_ascii_path", "ASCII project paths are required"))?,
    )
    .and_then(|visible| {
        let opened = win::identity(&parent).map_err(|_| unresolved())?;
        if visible.identity != Some(opened) {
            return Err(unresolved());
        }
        Ok(visible)
    })?;
    // 逐段相对创建；每段的新句柄必须与「已锚定真实祖先 + 本段」完整落点
    // 一致（大小写/前缀归一后比较），否则拒绝。绝不按裸路径 mkdir。
    let mut rollback = win::CreateGuard::default();
    let mut expected = anchored_final.clone();
    for segment in &plan.missing {
        let wide = win::component(segment)?;
        let base = rollback.created.last().unwrap_or(&parent);
        let child = win::create_child_directory(base, &wide)?;
        rollback.created.push(child);
        let child = rollback.created.last().ok_or_else(unresolved)?;
        win::check_directory(child)?;
        win::require_local_volume(child)?;
        expected.push(segment);
        // 以子句柄的真值路径核对完整落点；不符即拒绝（绝不猜落点）。
        let created_final = win::final_path(child).map_err(|_| unresolved())?;
        if !win::same_path(&expected, &created_final) {
            return Err(unresolved());
        }
        // 身份从同一子句柄读出（0/0 不可证明即拒）；句柄保持到流程结束。
        win::identity(child)?;
    }
    // 末段目录已创建并锚定：以完整路径走一次 validate_existing，拿到与句柄
    // 身份一致的冻结记录；任何不一致都拒绝。
    let result = validate_existing(path)?;
    let opened = win::identity(rollback.created.last().ok_or_else(unresolved)?)?;
    if result.identity != Some(opened) {
        return Err(unresolved());
    }
    // 直接转交已核验的末段句柄，避免先释放再打开的空窗。
    let lease = DirectoryLease {
        _handle: rollback.created.pop().ok_or_else(unresolved)?,
    };
    rollback.created.clear();
    Ok((result, Some(lease)))
}

fn unresolved() -> PathReject {
    rej(
        "directory_unresolved",
        "The canonical project directory is unavailable",
    )
}

/// Windows 锚定文件系统原语（仅 Windows 编译）。
///
/// 设计要点（D21 防御性修复）：
/// - **已有目录**：`validate_existing` 以真实落点（canonical）为准，并从同一
///   目录句柄取 `(卷序列号, 文件 id)` 作冻结身份；
/// - **缺失目录**：先静态预验完整拟建各段，锚定最近的真实已有祖先目录句柄，
///   再以该句柄为 `RootDirectory` 用 `NtCreateFile(FILE_CREATE)` 逐段创建，
///   每段创建后立刻从**新句柄**复核真值路径、目录属性与重解析位；
/// - **本地卷**：不以「存在盘符」签收——`GetFinalPathNameByHandleW` 真值前缀
///   必须为 DOS 盘符形态；映射网络盘/UNC/subst 等会得到 `\\?\UNC\…` 或其它
///   前缀而被拒；卷序列号非 0 才算可证明身份；
/// - 任何一步不可核验即 fail closed（`directory_unresolved`），绝不退回
///   「先 create_dir_all 后校验」。
#[cfg(windows)]
mod win {
    use std::ffi::OsStr;
    use std::mem::size_of;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::{Component, Path, PathBuf};

    use windows::core::{PCWSTR, PWSTR};
    use windows::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows::Wdk::Storage::FileSystem::{
        NtCreateFile, FILE_CREATE, FILE_DIRECTORY_FILE, FILE_OPEN_REPARSE_POINT,
        FILE_SYNCHRONOUS_IO_NONALERT,
    };
    use windows::Win32::Foundation::{HANDLE, OBJ_CASE_INSENSITIVE, UNICODE_STRING};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FileDispositionInfo, GetDriveTypeW, GetFileInformationByHandle,
        GetFinalPathNameByHandleW, GetLogicalDrives, GetVolumeNameForVolumeMountPointW,
        SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ACCESS_RIGHTS,
        FILE_ADD_SUBDIRECTORY, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_DISPOSITION_INFO, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_MODE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
        OPEN_EXISTING, SYNCHRONIZE, VOLUME_NAME_GUID,
    };
    use windows::Win32::System::IO::IO_STATUS_BLOCK;

    use super::{rej, unresolved, PathReject, WindowsDirectoryIdentity};

    /// 只读打开句柄：遍历 + 读属性 + 同步。
    pub(super) const ACCESS_READ: u32 = FILE_TRAVERSE.0 | FILE_READ_ATTRIBUTES.0 | SYNCHRONIZE.0;
    /// 供新段创建用的句柄权限：遍历 + 建子目录 + 读属性 + 同步（不含删除。
    /// 共享模式也不含 FILE_SHARE_DELETE，句柄存活期间目录不能被改名/替换）。
    pub(super) const ACCESS_TRAVERSE: u32 =
        FILE_TRAVERSE.0 | FILE_ADD_SUBDIRECTORY.0 | FILE_READ_ATTRIBUTES.0 | SYNCHRONIZE.0;

    /// 缺失路径的创建计划：真实已有祖先（canonical 形态）+ 逐段待建名称。
    pub(super) struct MissingPlan {
        pub anchored: PathBuf,
        pub missing: Vec<String>,
    }

    fn wide(path: &Path) -> Result<Vec<u16>, PathReject> {
        let mut units: Vec<u16> = path.as_os_str().encode_wide().collect();
        if units.is_empty() || units.contains(&0) {
            return Err(unresolved());
        }
        units.push(0);
        Ok(units)
    }

    /// `GetFinalPathNameByHandleW` 的 `\\?\` / `\??\` 前缀归一为 DOS 盘符形态；
    /// `\\?\UNC\…`（映射/网络）与原样非 DOS 前缀 → 拒绝（not_local_volume）。
    pub(super) fn normalize_dos_path(path: PathBuf) -> Result<PathBuf, PathReject> {
        let text = path.to_string_lossy();
        let rest = if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            // UNC 真身（含映射网络盘解析结果）：v1 仅本地卷。
            let _ = rest;
            return Err(rej("not_local_volume", "Only local volumes are supported"));
        } else if let Some(rest) = text.strip_prefix(r"\\?\") {
            rest
        } else if let Some(rest) = text.strip_prefix(r"\??\") {
            rest
        } else {
            text.as_ref()
        };
        let mut components = Path::new(rest).components();
        let mut drive = None;
        match components.next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                std::path::Prefix::Disk(letter) | std::path::Prefix::VerbatimDisk(letter) => {
                    drive = Some(letter);
                }
                _ => return Err(rej("not_local_volume", "Only local volumes are supported")),
            },
            Some(Component::RootDir) if drive.is_none() => {
                // 无盘符的根（如 `\foo`）：不是本地 DOS 绝对路径。
                return Err(rej("not_local_volume", "Only local volumes are supported"));
            }
            _ => {
                // 归一后仍不是绝对盘符形态。
                return Err(rej("not_local_volume", "Only local volumes are supported"));
            }
        }
        let Some(letter) = drive else {
            return Err(rej("not_local_volume", "Only local volumes are supported"));
        };
        let tail = components.as_path();
        if tail.as_os_str().is_empty() {
            return Ok(PathBuf::from(format!("{}:\\", char::from(letter))));
        }
        Ok(PathBuf::from(format!(
            "{}:{}",
            char::from(letter),
            tail.display()
        )))
    }

    /// 以 `OPEN_EXISTING` 打开既有目录；带 `FILE_FLAG_OPEN_REPARSE_POINT` 保证
    /// 「打开的是该对象本身」而非其链接目标，随后读属性确认它不是重解析点。
    pub(super) fn open_plain_directory(
        path: &Path,
        access: u32,
    ) -> Result<std::fs::File, PathReject> {
        open_with_share(path, access, FILE_SHARE_READ | FILE_SHARE_WRITE)
    }

    // 新建目录的回滚句柄持有 DELETE，复核时须允许该既有权限；起窗租约仍拒绝删除共享。
    pub(super) fn open_for_validation(path: &Path) -> Result<std::fs::File, PathReject> {
        open_with_share(
            path,
            ACCESS_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        )
    }

    fn open_with_share(
        path: &Path,
        access: u32,
        share: FILE_SHARE_MODE,
    ) -> Result<std::fs::File, PathReject> {
        let wide = wide(path)?;
        let handle = unsafe {
            CreateFileW(
                windows::core::PCWSTR(wide.as_ptr()),
                access,
                share,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        }
        .map_err(|_| unresolved())?;
        let file = unsafe { std::fs::File::from_raw_handle(handle.0) };
        let attributes = attributes(&file)?;
        if attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(unresolved());
        }
        if attributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
            return Err(unresolved());
        }
        Ok(file)
    }

    fn attributes(file: &std::fs::File) -> Result<u32, PathReject> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
            .map_err(|_| unresolved())?;
        Ok(info.dwFileAttributes)
    }

    /// 句柄真值路径（`FILE_NAME_NORMALIZED` + 去 `\\?\`），必须是 DOS 盘符形态。
    pub(super) fn final_path(file: &std::fs::File) -> Result<PathBuf, PathReject> {
        let mut buffer = vec![0u16; 32768];
        let length = unsafe {
            GetFinalPathNameByHandleW(
                HANDLE(file.as_raw_handle()),
                &mut buffer,
                FILE_NAME_NORMALIZED,
            )
        } as usize;
        if length == 0 || length >= buffer.len() {
            return Err(unresolved());
        }
        let path = PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length]));
        normalize_dos_path(path)
    }

    /// 目录的物理身份（卷序列号 + 文件 id）；0/0 视为不可证明。
    pub(super) fn identity(file: &std::fs::File) -> Result<WindowsDirectoryIdentity, PathReject> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
            .map_err(|_| unresolved())?;
        if info.dwVolumeSerialNumber == 0 || (info.nFileIndexHigh == 0 && info.nFileIndexLow == 0) {
            return Err(unresolved());
        }
        Ok(WindowsDirectoryIdentity {
            volume_serial: info.dwVolumeSerialNumber,
            file_index: ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64,
        })
    }

    /// 句柄实际所在卷的挂载 GUID（`GetFinalPathNameByHandleW(VOLUME_NAME_GUID)`，
    /// 返回形如 `\\?\Volume{...}\子目录\…`）。这是「该句柄打开的对象究竟在哪个
    /// 卷上」的证据：切 DOS 盘根再用 `GetDriveTypeW` 只回答「这个盘符是什么类型」，
    /// 不证明目录的真实挂载卷（subst/卷挂载点/symlink 盘都可让盘符与实际卷错位）。
    /// 只接受以 `\\?\Volume{…}` 开头的形态并截出该前缀；UNC（网络）等一律拒绝。
    pub(super) fn volume_root_guid(file: &std::fs::File) -> Result<String, PathReject> {
        let mut buffer = vec![0u16; 32768];
        let length = unsafe {
            GetFinalPathNameByHandleW(
                HANDLE(file.as_raw_handle()),
                &mut buffer,
                // FILE_NAME_NORMALIZED = 0，故组合值等于 VOLUME_NAME_GUID；windows
                // 0.62.2 的 GETFINALPATHNAMEBYHANDLE_FLAGS 未实现 BitOr，直接传单值。
                VOLUME_NAME_GUID,
            )
        } as usize;
        if length == 0 || length >= buffer.len() {
            return Err(rej("not_local_volume", "Only local volumes are supported"));
        }
        let text = String::from_utf16_lossy(&buffer[..length]).to_ascii_uppercase();
        const PREFIX: &str = r"\\?\VOLUME{";
        if !text.starts_with(PREFIX) {
            return Err(rej("not_local_volume", "Only local volumes are supported"));
        }
        // 截到闭合 `}`：`\\?\Volume{guid}\a\b` → `\\?\Volume{guid}`。
        let Some(end) = text[PREFIX.len()..].find('}') else {
            return Err(rej("not_local_volume", "Only local volumes are supported"));
        };
        Ok(text[..PREFIX.len() + end + 1].to_owned())
    }

    /// 该卷 GUID 是否对应本机一个**固定盘** DOS 盘符：逐盘符（A–Z）取卷挂载
    /// 点 GUID 与句柄卷 GUID 比对，且该盘符 `GetDriveTypeW` 必须是 DRIVE_FIXED。
    /// 这回答的是「句柄真实所在卷挂载成了哪个盘」——而不是拿请求文本的盘根
    /// 猜类型（subst/卷挂载点会把盘符与实际卷错位）。比对不到任何固定盘挂载
    /// 点即视为缺少证据，拒绝。
    fn volume_guid_is_mounted_fixed(guid: &str) -> bool {
        const DRIVE_FIXED: u32 = 3;
        let mask = unsafe { GetLogicalDrives() };
        for letter in b'A'..=b'Z' {
            let bit = 1_u32 << (letter - b'A');
            if mask & bit == 0 {
                continue;
            }
            let root = format!("{}:\\", letter as char);
            let mut root_units: Vec<u16> = root.encode_utf16().collect();
            root_units.push(0);
            if unsafe { GetDriveTypeW(PCWSTR(root_units.as_ptr())) } != DRIVE_FIXED {
                continue;
            }
            let mut volume = vec![0u16; 1024];
            if unsafe {
                GetVolumeNameForVolumeMountPointW(PCWSTR(root_units.as_ptr()), &mut volume)
            }
            .is_err()
            {
                continue;
            }
            let text = String::from_utf16_lossy(&volume[..]);
            let text = text.trim_end_matches('\0').trim_end_matches('\\');
            if text.eq_ignore_ascii_case(guid) {
                return true;
            }
        }
        false
    }

    /// 已打开目录必须位于可证明的本地固定卷：句柄卷 GUID 可读 + 该 GUID 挂载在
    /// 本机固定盘上。缺一即 `not_local_volume`（fail closed）。
    pub(super) fn require_local_volume(file: &std::fs::File) -> Result<(), PathReject> {
        let guid = volume_root_guid(file)?;
        if volume_guid_is_mounted_fixed(&guid) {
            Ok(())
        } else {
            Err(rej("not_local_volume", "Only local volumes are supported"))
        }
    }

    /// 路径相等判定：统一 `\\?\` / `\??\` 前缀、分隔符、大小写与尾部分隔符
    /// （NTFS 默认不区分大小写）。canonicalize 与句柄真值可能分别带/不带
    /// verbatim 前缀，比较前必须先归一，否则同一目录会被判成两个。
    pub(super) fn same_path(left: &Path, right: &Path) -> bool {
        fn comparable(path: &Path) -> String {
            let text = path.to_string_lossy();
            let stripped = text
                .strip_prefix(r"\\?\")
                .or_else(|| text.strip_prefix(r"\??\"))
                .unwrap_or(text.as_ref());
            stripped
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_ascii_lowercase()
        }
        comparable(left) == comparable(right)
    }

    /// 单个新建段的名称预验：拒绝 `.`/`..`、分隔符、冒号、NUL、任意控制字符
    /// （< 0x20 与 DEL）、Windows 禁用字符 `< > " | ? *`、尾点/尾空格（Windows
    /// 会静默剥离，造出与请求不一致的真实段名）与设备保留名。
    pub(super) fn component(name: &str) -> Result<Vec<u16>, PathReject> {
        if name.is_empty()
            || name == "."
            || name == ".."
            || name.chars().any(|ch| {
                ch.is_control()
                    || matches!(ch, '\\' | '/' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
            })
            || name.ends_with('.')
            || name.ends_with(' ')
        {
            return Err(rej(
                "mkdir_failed",
                "Windows project path segment is not creatable",
            ));
        }
        let stem = name.split('.').next().unwrap_or(name).trim_end();
        const RESERVED: &[&str] = &[
            "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7",
            "com8", "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
        ];
        if RESERVED.iter().any(|r| stem.eq_ignore_ascii_case(r)) {
            return Err(rej(
                "mkdir_failed",
                "Windows project path segment is reserved",
            ));
        }
        let units: Vec<u16> = name.encode_utf16().collect();
        if units.len() > 255 {
            return Err(rej(
                "mkdir_failed",
                "Windows project path segment is too long",
            ));
        }
        Ok(units)
    }

    /// 预验请求路径并定位最近的真实已有祖先（返回 canonical 形态的祖先与
    /// 从它之后缺失的各段；段名取自请求串，仅名称、不含分隔符）。
    pub(super) fn plan_missing_path(requested: &str) -> Result<MissingPlan, PathReject> {
        let path = Path::new(requested);
        let mut prefix: Option<PathBuf> = None;
        let mut tail: Vec<String> = Vec::new();
        for part in path.components() {
            match part {
                Component::Prefix(p) => {
                    prefix = Some(PathBuf::from(p.as_os_str()));
                }
                Component::RootDir => {
                    let mut root = prefix.clone().ok_or_else(unresolved)?;
                    root.push("\\");
                    prefix = Some(root);
                }
                Component::Normal(name) => {
                    let name = name
                        .to_str()
                        .ok_or_else(|| rej("non_ascii_path", "ASCII project paths are required"))?;
                    component(name)?;
                    tail.push(name.to_owned());
                }
                // `.\X` 已被 validate 的绝对形态要求排除；`..` 一律拒绝。
                _ => return Err(rej("mkdir_failed", "Windows project path is not creatable")),
            }
        }
        let root = prefix.ok_or_else(unresolved)?;
        // 从末段向前找最近的真实已有对象：每次 stat（symlink_metadata）只看该
        // 对象自身，不跟随重解析点（存在即交给 open_plain_directory 拒绝）。
        let mut probe = root.clone();
        for name in &tail {
            probe.push(name);
        }
        let mut missing: Vec<String> = Vec::new();
        loop {
            match std::fs::symlink_metadata(&probe) {
                Ok(_) => break,
                // 只有 NotFound 才算「该段缺失」，其余错误一律 fail closed
                // （权限/IO 异常不得被误当成缺失去建目录）。
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(unresolved()),
            }
            let Some(name) = probe.file_name().and_then(OsStr::to_str) else {
                return Err(unresolved());
            };
            missing.push(name.to_owned());
            if !probe.pop() {
                return Err(unresolved());
            }
        }
        missing.reverse();
        if missing.is_empty() {
            // 目标已存在（上方 validate_existing 已失败），说明是非法既有对象。
            return Err(unresolved());
        }
        // 已有祖先必须是 canonical 可解析的目录（jurisdiction 真值也在这里取得）。
        let anchored = std::fs::canonicalize(&probe).map_err(|_| unresolved())?;
        if !std::fs::symlink_metadata(&anchored)
            .map_err(|_| unresolved())?
            .is_dir()
        {
            return Err(rej("mkdir_failed", "Parent path is not a directory"));
        }
        Ok(MissingPlan { anchored, missing })
    }

    /// 以已锚定的父目录句柄为 `RootDirectory` 相对创建一个子目录
    /// （`FILE_CREATE`：已存在竞态下二取其一，随后立刻由调用方复核身份）。
    pub(super) fn create_child_directory(
        parent: &std::fs::File,
        name_wide: &[u16],
    ) -> Result<std::fs::File, PathReject> {
        let mut name = name_wide.to_vec();
        let length = (name.len() * size_of::<u16>()) as u16;
        let mut object_name = UNICODE_STRING {
            Length: length,
            MaximumLength: length,
            Buffer: PWSTR(name.as_mut_ptr()),
        };
        let attrs = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: HANDLE(parent.as_raw_handle()),
            ObjectName: &mut object_name,
            Attributes: OBJ_CASE_INSENSITIVE,
            ..Default::default()
        };
        let mut handle = HANDLE::default();
        let mut status = IO_STATUS_BLOCK::default();
        // SAFETY: 相对名称/属性记录在调用期间有效；成功返回自持句柄。共享模式
        // 不含 FILE_SHARE_DELETE：句柄存活期间该目录不能被改名/删除。
        let result = unsafe {
            NtCreateFile(
                &mut handle,
                FILE_ACCESS_RIGHTS(ACCESS_TRAVERSE | DELETE.0),
                &attrs,
                &mut status,
                None,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                FILE_CREATE,
                FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
                None,
                0,
            )
        };
        if result.is_err() {
            return Err(unresolved());
        }
        let file = unsafe { std::fs::File::from_raw_handle(handle.0) };
        Ok(file)
    }

    pub(super) fn check_directory(file: &std::fs::File) -> Result<(), PathReject> {
        let attrs = attributes(file)?;
        if attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 || attrs & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
            return Err(unresolved());
        }
        Ok(())
    }

    // FILE_CREATE 只取得本次新建的对象。遇并发同名创建直接失败，绝不回滚他人的目录。
    #[derive(Default)]
    pub(super) struct CreateGuard {
        pub(super) created: Vec<std::fs::File>,
    }
    impl Drop for CreateGuard {
        fn drop(&mut self) {
            while let Some(file) = self.created.pop() {
                let info = FILE_DISPOSITION_INFO { DeleteFile: true };
                // SAFETY: 目录句柄仍归本守卫所有，结构体在同步调用期间有效。
                if let Err(error) = unsafe {
                    SetFileInformationByHandle(
                        HANDLE(file.as_raw_handle()),
                        FileDispositionInfo,
                        std::ptr::from_ref(&info).cast(),
                        size_of::<FILE_DISPOSITION_INFO>() as u32,
                    )
                } {
                    log::error!("目录创建回滚失败: {error}");
                }
            }
        }
    }
}

/// 黑名单命中详情（评审修复③）：命中的段名 + 所属表（凭据表/系统目录表）——
/// 用于 PathReject.message 回显，排障时直接定位命中来源。
struct BlacklistHit {
    segment: String,
    table: &'static str,
}

/// 黑名单双表命中判定（纯函数）：① 凭据表（SENSITIVE_DIRS）全局段匹配；② create
/// 专属系统目录表（按平台语义）。归一 = 小写折叠 + `/`→`\`，段匹配与平台无关。
/// 命中 → Some((命中段, 所属表))；未命中 → None。
fn hits_blacklist(p: &str, platform: &str) -> Option<BlacklistHit> {
    let seg_norm = if platform == "windows" {
        p.split(['\\', '/'])
            .map(normalize_windows_component)
            .collect::<Vec<_>>()
            .join("\\")
            .to_ascii_lowercase()
    } else {
        p.to_ascii_lowercase().replace('/', "\\")
    };
    for d in crate::remote::files::SENSITIVE_DIRS {
        let d = d.to_ascii_lowercase().replace('/', "\\");
        if seg_contains(&seg_norm, &d) {
            return Some(BlacklistHit {
                segment: d,
                table: "凭据表",
            });
        }
    }
    if platform == "windows" {
        for d in CREATE_SYSTEM_DIRS_WIN {
            let d = d.to_ascii_lowercase();
            if seg_contains(&seg_norm, &d) {
                return Some(BlacklistHit {
                    segment: d,
                    table: "系统目录表",
                });
            }
        }
    } else {
        let posix = seg_norm.replace('\\', "/");
        for pfx in CREATE_SYSTEM_DIRS_MAC {
            if posix == *pfx || posix.starts_with(&format!("{pfx}/")) {
                return Some(BlacklistHit {
                    segment: (*pfx).to_string(),
                    table: "系统目录表",
                });
            }
        }
    }
    None
}

/// 段精确命中：`\d\` 出现或 `\d` 收尾（`.ssh2` 这类前缀相似目录不误伤）。
fn seg_contains(haystack_norm: &str, needle: &str) -> bool {
    haystack_norm.contains(&format!("\\{needle}\\"))
        || haystack_norm.ends_with(&format!("\\{needle}"))
}

fn rej(code: &'static str, msg: &str) -> PathReject {
    PathReject {
        code,
        message: msg.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn existing_local_temp_directory_has_stable_drive_path() {
        let cwd = std::env::current_dir().unwrap();
        let temp = tempfile::tempdir_in(cwd).unwrap();
        let directory = validate_existing(temp.path().to_str().unwrap()).unwrap();
        assert!(!directory.path.starts_with(r"\\?\"));
        assert!(directory.still_current());
    }

    #[test]
    fn rejects_empty_relative_nonascii_unc() {
        assert_eq!(validate("", "windows").err().unwrap().code, "empty");
        assert_eq!(
            validate(r"relative\path", "windows").err().unwrap().code,
            "not_absolute"
        );
        assert_eq!(
            validate(r"E:\项目\demo", "windows").err().unwrap().code,
            "non_ascii_path"
        );
        assert_eq!(
            validate("/项目/demo", "macos").err().unwrap().code,
            "non_ascii_path"
        );
        assert_eq!(
            validate(r"\\server\share\p", "windows").err().unwrap().code,
            "not_local_volume"
        );
        assert_eq!(
            validate("//server/share", "macos").err().unwrap().code,
            "not_local_volume"
        );
    }
    #[test]
    fn windows_requires_drive_form_macos_requires_slash() {
        assert_eq!(
            validate(r"/tmp/x", "windows").err().unwrap().code,
            "bad_windows_form"
        );
        assert!(validate(r"C:\Users\u\proj", "windows").is_ok());
        assert!(validate("/Users/u/proj", "macos").is_ok());
    }
    #[test]
    fn credential_blacklist_hits_globally() {
        // SENSITIVE_DIRS（读侧表）在 create 域升级为全局段匹配（策略扩展，文件头声明）
        assert_eq!(
            validate(r"D:\keys\.ssh\k", "windows").err().unwrap().code,
            "blacklisted"
        );
        assert_eq!(
            validate("/Users/u/.claude/x", "macos").err().unwrap().code,
            "blacklisted"
        );
    }
    #[test]
    fn system_dirs_blocked_via_create_table() {
        // 系统关键目录：SENSITIVE_DIRS 不含，须由 CREATE_SYSTEM_DIRS 拦
        assert_eq!(
            validate(r"C:\Windows\System32\x", "windows")
                .err()
                .unwrap()
                .code,
            "blacklisted"
        );
        assert_eq!(
            validate(r"C:\Program Files\app", "windows")
                .err()
                .unwrap()
                .code,
            "blacklisted"
        );
        assert_eq!(
            validate("/System/Volumes", "macos").err().unwrap().code,
            "blacklisted"
        );
        assert_eq!(
            validate("/usr/bin", "macos").err().unwrap().code,
            "blacklisted"
        );
        // 普通路径不误伤（用户目录名撞系统段的情况不在 v1 处理面，如实登记）
        assert!(validate(r"D:\work\proj", "windows").is_ok());
        assert!(validate("/Users/u/work/proj", "macos").is_ok());
    }
    #[test]
    fn windows_trailing_dot_and_space_aliases_cannot_bypass_blacklist() {
        for path in [
            r"D:\work\Windows.\child",
            r"D:\work\Windows \child",
            r"D:\work\Windows. \child",
            r"D:\work\.ssh.\child",
            r"D:\work\.ssh \child",
            r"D:\work\.ssh. \child",
        ] {
            assert_eq!(
                validate(path, "windows").err().map(|error| error.code),
                Some("blacklisted"),
                "Win32 尾部点/空白别名必须按真实目录名拒绝：{path}"
            );
        }
    }

    #[test]
    fn missing_windows_components_use_win32_trailing_semantics() {
        assert_eq!(
            normalize_missing_component(OsString::from("project. "), "windows").unwrap(),
            OsString::from("project")
        );
        assert_eq!(
            normalize_missing_component(OsString::from("project. "), "macos").unwrap(),
            OsString::from("project. ")
        );
        assert!(normalize_missing_component(OsString::from("..."), "windows").is_err());
        assert!(normalize_missing_component(OsString::from("   "), "windows").is_err());
    }

    #[test]
    fn segment_boundary_and_case_fold_locks() {
        // 敏感目录作为路径**末段**（ends_with 半支）与 mac 前缀**精确相等**支（评审 M1）
        assert_eq!(
            validate(r"C:\Users\u\.ssh", "windows").err().unwrap().code,
            "blacklisted"
        );
        assert_eq!(
            validate(r"C:\Windows", "windows").err().unwrap().code,
            "blacklisted"
        );
        assert_eq!(validate("/etc", "macos").err().unwrap().code, "blacklisted");
        // 前缀相似目录不误伤（模块 doc 明写承诺，create 侧补锁，评审 M2）
        assert!(validate(r"D:\work\.ssh2\k", "windows").is_ok());
        // 小写盘符合法（评审 M3）
        assert!(validate(r"c:\Users\u\proj", "windows").is_ok());
        // 大小写折叠：凭据段大小写变体照拦
        assert_eq!(
            validate(r"D:\KEYS\.SSH\id", "windows").err().unwrap().code,
            "blacklisted"
        );
        // macos 相对路径 → not_absolute
        assert_eq!(
            validate("relative/path", "macos").err().unwrap().code,
            "not_absolute"
        );
        // trim 契约（评审 I1）：判定基于 trim 后形态——首尾空白不改变判定结果
        assert!(validate("  /Users/u/proj  ", "macos").is_ok());
    }
    #[test]
    fn blacklisted_message_echoes_segment_and_table() {
        // 评审修复③：message 回显命中段名与所属表——凭据表 / 系统目录表两源各锁一例
        let cred = validate(r"D:\keys\.ssh\k", "windows").err().unwrap();
        assert_eq!(cred.code, "blacklisted");
        assert!(
            cred.message.contains(".ssh") && cred.message.contains("凭据表"),
            "凭据表命中回显：{}",
            cred.message
        );
        let sys = validate(r"C:\Windows\System32\x", "windows").err().unwrap();
        assert_eq!(sys.code, "blacklisted");
        assert!(
            sys.message.contains("windows") && sys.message.contains("系统目录表"),
            "系统目录表命中回显：{}",
            sys.message
        );
        let mac = validate("/usr/bin", "macos").err().unwrap();
        assert!(
            mac.message.contains("/usr") && mac.message.contains("系统目录表"),
            "mac 前缀命中回显：{}",
            mac.message
        );
    }

    fn sandbox() -> tempfile::TempDir {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        std::fs::create_dir_all(&root).unwrap();
        tempfile::tempdir_in(root).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn actual_target_preflight_is_side_effect_free_and_preserves_compliant_path() {
        let tmp = sandbox();
        let target = tmp.path().join("new-project").join("nested");
        let target_text = target.to_string_lossy().into_owned();
        let resolved = validate_actual_target(&target_text, "macos").unwrap();
        assert!(!target.exists(), "先验解析本身不得创建目录");
        assert!(Path::new(&resolved).ends_with("new-project/nested"));
        std::fs::create_dir_all(&resolved).unwrap();
        assert!(target.is_dir(), "合规路径通过先验后仍可正常创建");
    }

    #[cfg(unix)]
    #[test]
    fn actual_target_preflight_rejects_symlinked_blocked_target_before_creation() {
        use std::os::unix::fs::symlink;
        let tmp = sandbox();
        let blocked = tmp.path().join(".ssh");
        std::fs::create_dir(&blocked).unwrap();
        let link = tmp.path().join("harmless-looking-link");
        symlink(&blocked, &link).unwrap();
        let child = link.join("must-not-be-created");
        let error = validate_actual_target(&child.to_string_lossy(), "macos").unwrap_err();
        assert_eq!(error.code, "blacklisted");
        assert!(
            !child.exists(),
            "不合格实际落点必须在任何创建副作用之前拒绝"
        );
    }

    #[cfg(unix)]
    #[test]
    fn actual_target_preflight_rejects_parent_components_in_missing_tail() {
        let tmp = sandbox();
        let target = tmp.path().join("missing").join("..").join("escaped");
        let error = validate_actual_target(&target.to_string_lossy(), "macos").unwrap_err();
        assert_eq!(error.code, "mkdir_failed");
        assert!(!tmp.path().join("escaped").exists());
    }

    #[cfg(windows)]
    #[test]
    fn windows_uncommitted_nested_directories_roll_back_in_reverse_order() {
        let tmp = sandbox();
        let parent = win::open_plain_directory(tmp.path(), win::ACCESS_TRAVERSE).unwrap();
        let mut rollback = win::CreateGuard::default();
        for name in ["uncommitted", "nested"] {
            let base = rollback.created.last().unwrap_or(&parent);
            let child = win::create_child_directory(base, &win::component(name).unwrap()).unwrap();
            rollback.created.push(child);
        }
        let target = tmp.path().join("uncommitted");
        assert!(target.join("nested").is_dir());
        drop(rollback);
        assert!(!target.exists());
        assert!(tmp.path().is_dir());
    }

    #[cfg(windows)]
    #[test]
    fn windows_new_directory_transfers_creation_handle_to_launch_guard() {
        let tmp = sandbox();
        let target = tmp.path().join("safe-project").join("nested");
        let guard = create_actual_target_guard(&target.to_string_lossy()).unwrap();
        guard.verify_before_launch(guard.path()).unwrap();
        // 不能只证明禁止替换。持有租约时子进程仍须能以目标目录为工作目录。
        let output = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "cd"])
            .current_dir(guard.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let cwd = String::from_utf8(output.stdout).unwrap();
        assert!(
            win::same_path(Path::new(cwd.trim()), Path::new(guard.path())),
            "{cwd}"
        );
        // 新建句柄保留 DELETE 权限，第二个拒绝共享删除的租约无法同时打开。
        assert!(guard.directory.acquire_lease().is_none());
        assert!(std::fs::remove_dir(&target).is_err());
        drop(guard);
        std::fs::remove_dir(target).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_anchored_create_preserves_compliant_path_and_normalizes_components() {
        let tmp = sandbox();
        let target = tmp.path().join("safe-project. ").join("nested.");
        let resolved = create_actual_target(&target.to_string_lossy()).unwrap();
        assert!(Path::new(&resolved).ends_with("safe-project/nested"));
        assert!(tmp.path().join("safe-project").join("nested").is_dir());

        for blocked in [".ssh.", "Windows."] {
            let child = tmp.path().join(blocked).join("must-not-exist");
            assert!(create_actual_target(&child.to_string_lossy()).is_err());
            assert!(!child.exists());
        }
    }
}
