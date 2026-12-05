//! 新建会话路径校验纯核（spec §2）。只判不建；创建（create_dir_all）在状态机校验段执行。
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

/// Windows 专用：以父目录句柄为根逐段打开/创建，绝不把预检后的字符串再交给
/// `create_dir_all`。`FILE_OPEN_REPARSE_POINT` + 属性复核拒绝替换进来的 junction；
/// 创建失败的回滚同样按句柄执行，不依赖可被替换的路径字符串。
#[cfg(windows)]
mod windows_create {
    use super::{plan_actual_target, validate, PathReject};
    use std::ffi::{c_void, OsString};
    use std::path::Path;

    type Handle = isize;
    type NtStatus = i32;

    const FILE_OPEN: u32 = 1;
    const FILE_OPEN_IF: u32 = 3;
    const FILE_CREATED: usize = 2;
    const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
    const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0000_0020;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    const FILE_LIST_DIRECTORY: u32 = 0x0000_0001;
    const FILE_ADD_FILE: u32 = 0x0000_0002;
    const FILE_READ_ATTRIBUTES: u32 = 0x0000_0080;
    const DELETE: u32 = 0x0001_0000;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const OBJ_DONT_PARSE: u32 = 0x0000_0200;
    const FILE_DISPOSITION_INFORMATION: u32 = 13;
    const DESIRED_ACCESS: u32 =
        FILE_LIST_DIRECTORY | FILE_ADD_FILE | FILE_READ_ATTRIBUTES | DELETE | SYNCHRONIZE;
    const ANCHOR_READ_ACCESS: u32 = FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    const CREATE_OPTIONS: u32 =
        FILE_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_REPARSE_POINT;

    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *mut u16,
    }

    #[repr(C)]
    struct ObjectAttributes {
        length: u32,
        root_directory: Handle,
        object_name: *mut UnicodeString,
        attributes: u32,
        security_descriptor: *mut c_void,
        security_quality_of_service: *mut c_void,
    }

    #[repr(C)]
    union IoStatusValue {
        status: NtStatus,
        pointer: *mut c_void,
    }

    #[repr(C)]
    struct IoStatusBlock {
        value: IoStatusValue,
        information: usize,
    }

    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    struct ByHandleFileInformation {
        attributes: u32,
        creation_time: FileTime,
        last_access_time: FileTime,
        last_write_time: FileTime,
        volume_serial: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        index_high: u32,
        index_low: u32,
    }

    #[repr(C)]
    struct FileDispositionInformation {
        delete_file: u8,
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtCreateFile(
            file_handle: *mut Handle,
            desired_access: u32,
            object_attributes: *mut ObjectAttributes,
            io_status_block: *mut IoStatusBlock,
            allocation_size: *mut i64,
            file_attributes: u32,
            share_access: u32,
            create_disposition: u32,
            create_options: u32,
            ea_buffer: *mut c_void,
            ea_length: u32,
        ) -> NtStatus;
        fn NtSetInformationFile(
            file_handle: Handle,
            io_status_block: *mut IoStatusBlock,
            file_information: *mut c_void,
            length: u32,
            file_information_class: u32,
        ) -> NtStatus;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFinalPathNameByHandleW(
            file: Handle,
            file_path: *mut u16,
            file_path_size: u32,
            flags: u32,
        ) -> u32;
        fn GetFileInformationByHandle(
            file: Handle,
            file_information: *mut ByHandleFileInformation,
        ) -> i32;
        fn CloseHandle(object: Handle) -> i32;
    }

    fn reject(context: &str, error: impl std::fmt::Display) -> PathReject {
        PathReject {
            code: "mkdir_failed",
            message: format!("CREATE_PATH_UNVERIFIABLE: {context}: {error}"),
        }
    }

    fn wide(value: &str) -> std::io::Result<Vec<u16>> {
        let mut wide: Vec<u16> = value.encode_utf16().collect();
        if wide.contains(&0) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "path contains NUL",
            ));
        }
        wide.push(0);
        Ok(wide)
    }

    fn nt_name(path: &Path) -> std::io::Result<Vec<u16>> {
        let text = path.to_string_lossy();
        let plain = text.strip_prefix(r"\\?\").unwrap_or(&text);
        wide(&format!(r"\??\{plain}"))
    }

    fn final_path(handle: Handle) -> std::io::Result<String> {
        let mut capacity = 512usize;
        loop {
            let mut buffer = vec![0u16; capacity];
            // SAFETY: buffer 指向 `capacity` 个可写 u16；handle 由本模块持有且存活。
            let length = unsafe {
                GetFinalPathNameByHandleW(handle, buffer.as_mut_ptr(), capacity as u32, 0)
            } as usize;
            if length == 0 {
                return Err(std::io::Error::last_os_error());
            }
            if length < capacity {
                buffer.truncate(length);
                return Ok(String::from_utf16_lossy(&buffer));
            }
            capacity = capacity.checked_mul(2).ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::OutOfMemory, "handle path is too long")
            })?;
        }
    }

    fn validate_handle(handle: Handle) -> Result<String, PathReject> {
        let mut information = ByHandleFileInformation {
            attributes: 0,
            creation_time: FileTime { low: 0, high: 0 },
            last_access_time: FileTime { low: 0, high: 0 },
            last_write_time: FileTime { low: 0, high: 0 },
            volume_serial: 0,
            size_high: 0,
            size_low: 0,
            links: 0,
            index_high: 0,
            index_low: 0,
        };
        // SAFETY: information 是可写的固定大小输出结构，handle 在本调用期间存活。
        if unsafe { GetFileInformationByHandle(handle, &mut information) } == 0 {
            return Err(reject(
                "read directory handle attributes failed",
                std::io::Error::last_os_error(),
            ));
        }
        if information.attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
            return Err(reject(
                "target is not a directory",
                "handle is not a directory",
            ));
        }
        if information.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(reject(
                "reparse point encountered in creation chain",
                "FILE_ATTRIBUTE_REPARSE_POINT",
            ));
        }
        let path =
            final_path(handle).map_err(|error| reject("read handle final path failed", error))?;
        let path = path.trim_start_matches(r"\\?\").to_owned();
        validate(&path, "windows")?;
        Ok(path)
    }

    struct Entry {
        handle: Handle,
        created: bool,
        path: String,
    }

    #[derive(Default)]
    struct CreateGuard {
        entries: Vec<Entry>,
        disarmed: bool,
    }

    impl CreateGuard {
        fn open(
            &mut self,
            root: Handle,
            name: Vec<u16>,
            disposition: u32,
            may_create: bool,
            desired_access: u32,
        ) -> Result<usize, PathReject> {
            let mut name = name;
            let length = name
                .len()
                .checked_sub(1)
                .and_then(|chars| chars.checked_mul(2))
                .and_then(|bytes| u16::try_from(bytes).ok())
                .ok_or_else(|| reject("object name is too long", "UNICODE_STRING overflow"))?;
            let mut unicode = UnicodeString {
                length,
                maximum_length: length,
                buffer: name.as_mut_ptr(),
            };
            let mut attributes = ObjectAttributes {
                length: std::mem::size_of::<ObjectAttributes>() as u32,
                root_directory: root,
                object_name: &mut unicode,
                attributes: OBJ_DONT_PARSE,
                security_descriptor: std::ptr::null_mut(),
                security_quality_of_service: std::ptr::null_mut(),
            };
            let mut handle = 0;
            // SAFETY: io_status 使用零初始化 POD；所有指针在本次同步调用内有效。
            let mut io_status: IoStatusBlock = unsafe { std::mem::zeroed() };
            // SAFETY: 参数布局与 NtCreateFile 一致，name/attributes/io_status 均保持存活。
            let status = unsafe {
                NtCreateFile(
                    &mut handle,
                    desired_access,
                    &mut attributes,
                    &mut io_status,
                    std::ptr::null_mut(),
                    FILE_ATTRIBUTE_NORMAL,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    disposition,
                    CREATE_OPTIONS,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if status < 0 {
                if handle != 0 {
                    // SAFETY: 这是 NT 调用返回的独立句柄。
                    unsafe { CloseHandle(handle) };
                }
                return Err(reject(
                    "parent-relative open/create failed",
                    format!("NTSTATUS 0x{status:08x}"),
                ));
            }
            let index = self.entries.len();
            self.entries.push(Entry {
                handle,
                created: may_create && io_status.information == FILE_CREATED,
                path: String::new(),
            });
            let path = validate_handle(handle)?;
            self.entries[index].path = path;
            Ok(index)
        }

        fn close_all(&mut self, delete_created: bool) -> Result<(), PathReject> {
            let mut cleanup_error = None;
            for entry in self.entries.drain(..).rev() {
                if delete_created && entry.created {
                    let mut disposition = FileDispositionInformation { delete_file: 1 };
                    // SAFETY: io_status 使用零初始化 POD，disposition 指向固定大小输入结构。
                    let mut io_status: IoStatusBlock = unsafe { std::mem::zeroed() };
                    // SAFETY: 只对本次实际创建的目录句柄设置 delete-on-close。
                    let status = unsafe {
                        NtSetInformationFile(
                            entry.handle,
                            &mut io_status,
                            &mut disposition as *mut _ as *mut c_void,
                            std::mem::size_of::<FileDispositionInformation>() as u32,
                            FILE_DISPOSITION_INFORMATION,
                        )
                    };
                    if status < 0 && cleanup_error.is_none() {
                        cleanup_error = Some(format!(
                            "rollback {} failed: NTSTATUS 0x{status:08x}",
                            entry.path
                        ));
                    }
                }
                // SAFETY: 每个 entry 只在这里消费一次，关闭失败不改变安全结论。
                unsafe { CloseHandle(entry.handle) };
            }
            if let Some(error) = cleanup_error {
                Err(reject("creation rollback incomplete", error))
            } else {
                Ok(())
            }
        }
    }

    impl Drop for CreateGuard {
        fn drop(&mut self) {
            if !self.disarmed {
                let _ = self.close_all(true);
            } else {
                let _ = self.close_all(false);
            }
        }
    }

    /// 已通过逐段句柄校验并持续持有目标目录句柄的守卫（打开时不含 `FILE_SHARE_DELETE`，
    /// 阻止在创建到起窗的异步窗口期被删除或重命名替换）。
    pub struct VerifiedTargetDir {
        handle: Handle,
        path: String,
    }

    // SAFETY: Windows 内核目录 HANDLE 无线程亲和性，仅在验证与 Drop 时使用且独占所有权。
    unsafe impl Send for VerifiedTargetDir {}

    impl VerifiedTargetDir {
        pub fn path(&self) -> &str {
            &self.path
        }

        /// 起窗前最后一次句柄级身份复核：确认句柄仍指向合规非 reparse 目录且规范路径与预期一致。
        pub fn verify_before_launch(&self, expected_dir: &str) -> Result<(), PathReject> {
            let current = validate_handle(self.handle)?;
            if !current.eq_ignore_ascii_case(&self.path)
                || !current.eq_ignore_ascii_case(expected_dir)
            {
                return Err(reject(
                    "target directory identity changed before launch",
                    format!("expected={expected_dir}, current={current}"),
                ));
            }
            Ok(())
        }
    }

    impl Drop for VerifiedTargetDir {
        fn drop(&mut self) {
            if self.handle != 0 {
                // SAFETY: VerifiedTargetDir 独占该句柄，仅在 Drop 时关闭一次。
                unsafe { CloseHandle(self.handle) };
                self.handle = 0;
            }
        }
    }

    pub fn create_guard(path: &str) -> Result<VerifiedTargetDir, PathReject> {
        let plan = plan_actual_target(Path::new(path), "windows")
            .map_err(|error| reject("actual target preflight failed", error))?;
        let mut guard = CreateGuard::default();
        let result = (|| {
            let anchor = nt_name(&plan.anchor)
                .map_err(|error| reject("convert anchor path failed", error))?;
            let anchor_access = if plan.missing.is_empty() {
                ANCHOR_READ_ACCESS
            } else {
                ANCHOR_READ_ACCESS | FILE_ADD_FILE
            };
            guard.open(0, anchor, FILE_OPEN, false, anchor_access)?;
            for name in plan.missing.iter().rev() {
                let name: OsString = name.clone();
                let name = wide(&name.to_string_lossy())
                    .map_err(|error| reject("convert directory name failed", error))?;
                let parent = guard.entries.last().map(|entry| entry.handle).unwrap_or(0);
                guard.open(parent, name, FILE_OPEN_IF, true, DESIRED_ACCESS)?;
            }
            guard
                .entries
                .pop()
                .ok_or_else(|| reject("created target is empty", "no opened target"))
        })();
        match result {
            Ok(target) => {
                guard.disarmed = true;
                guard.close_all(false)?;
                Ok(VerifiedTargetDir {
                    handle: target.handle,
                    path: target.path,
                })
            }
            Err(error) => {
                if let Err(cleanup) = guard.close_all(true) {
                    return Err(PathReject {
                        code: "mkdir_failed",
                        message: format!("{}；{}", error.message, cleanup.message),
                    });
                }
                Err(error)
            }
        }
    }
}

#[cfg(windows)]
pub use windows_create::VerifiedTargetDir;

/// Windows 正式创建入口（带目录句柄守卫）：父目录句柄锚定 + 逐段创建 + 保留目标目录句柄直至起窗完成。
#[cfg(windows)]
pub fn create_actual_target_guard(path: &str) -> Result<VerifiedTargetDir, PathReject> {
    validate(path, "windows")?;
    windows_create::create_guard(path)
}

/// Windows 正式创建入口：父目录句柄锚定 + 逐段创建 + 失败按句柄回滚。
#[cfg(windows)]
pub fn create_actual_target(path: &str) -> Result<String, PathReject> {
    Ok(create_actual_target_guard(path)?.path().to_owned())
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
