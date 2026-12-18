//! Windows 进程宿主原语：稳固定位、私有管道、句柄清单、Job Object 与监督。
//!
//! 只做传输：创建/回收子进程、读取管道字节、观察退出。业务读取全部在读者
//! 子进程内（R6-2/R6-3）。本文件不写日志、不接触 Tuvis 数据库或监听。
//!
//! 关键约束（任务书 §2、§6、D2）：
//! - 固定 argv、绝对映像路径、无 shell/PATH；打开已执行映像并短持防改名引用
//!   到 `CreateProcessW` 返回；
//! - 子进程先以 `CREATE_SUSPENDED` 创建，挂入 `KILL_ON_JOB_CLOSE` 单进程 Job
//!   后才 `ResumeThread`（先挂 Job 再放行）；
//! - 只继承显式句柄清单：请求/响应/诊断三条私有管道（测试构建再加 ready/resume
//!   两条），其余父进程句柄一律不继承；
//! - 子进程环境只保留 Win32 装载必需值与本次私有启动范围。

use std::ffi::c_void;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, GetFinalPathNameByHandleW, ReadFile, WriteFile,
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Pipes::{CreatePipe, PeekNamedPipe};
use windows::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, QueryFullProcessImageNameW, ResumeThread, TerminateProcess,
    UpdateProcThreadAttribute, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED,
    CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    STARTF_USESTDHANDLES, STARTUPINFOEXW,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32};

use super::protocol::RESERVED_ARG;

const PIPE_BUFFER_BYTES: u32 = 64 * 1024;
const MAX_REQUEST_WRITE_BYTES: usize = 64 * 1024;
const WAIT_SLICE_MS: u32 = 15;

// ============================================================
// Task 1 · 启动范围对位（父端私有启动描述）
// ============================================================
//
// `SCOPE_ENV` 的随机值**只证启动形态**（是父端私有管道启动的，不是按参数直启），
// **不证明 A**：任何同用户代码都能自己造一个随机 scope 启动同 PE。
//
// 因此父端把「启动 guard 认可的 A/roots」放进**仅本次**的环境白名单：
// - `TUVIS_NQ_READER_V1_APPROVED_THREAD`：36 字节小写 UUID（逐字，不 trim/不折大小写）；
// - `TUVIS_NQ_READER_V1_APPROVED_DATA_ROOT`：隔离资料根原始路径；
// - `TUVIS_NQ_READER_V1_APPROVED_CODEX_HOME`：**原始**默认 `.codex` 根路径。
//
// reader 侧在**首个文件打开前**逐字核对请求的 A/roots 与这三个值；不符即拒。
//
// 纪律：
// - 父端**不得**从 HTTP / SQLite 记录 / argv 用户参数 / PATH 取得这三个值——
//   它们只来自启动 guard 认可的启动范围；
// - **原始根路径检查不能因父端 canonicalize 丢失**：父端传的是**原始**（未
//   canonicalize 的）`.codex` 根文本，reader 侧按 Windows 语义归一比较，但
//   **同时**保留原始文本逐字比较（`\\?\` 前缀/短名/大小写差异都不能蒙混）。

/// 父端注入的启动范围：唯一批准线程 A（36 字节小写 UUID）。
pub(crate) const APPROVED_THREAD_ENV: &str = "TUVIS_NQ_READER_V1_APPROVED_THREAD";
/// 父端注入的启动范围：隔离资料根（**原始**路径文本）。
pub(crate) const APPROVED_DATA_ROOT_ENV: &str = "TUVIS_NQ_READER_V1_APPROVED_DATA_ROOT";
/// 父端注入的启动范围：**原始**默认 `.codex` 根路径文本。
pub(crate) const APPROVED_CODEX_HOME_ENV: &str = "TUVIS_NQ_READER_V1_APPROVED_CODEX_HOME";

/// 父端本次启动认可的范围（只在本次子进程的环境白名单里出现）。
///
/// 父端**不**从 HTTP / SQLite 记录 / argv 用户参数 / PATH 取得这些值：调用方
/// 必须把它们来自**启动 guard 认可**的启动范围。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StartupScope {
    /// 唯一批准线程 A（36 字节小写 UUID）。
    pub thread_id: String,
    /// 隔离资料根（**原始**路径文本；不得先 canonicalize 再传）。
    pub data_root: String,
    /// **原始**默认 `.codex` 根路径文本（父端 canonicalize 会吞掉原始路径检查，
    /// 所以这里传原始文本）。
    pub codex_home: String,
}

impl StartupScope {
    /// 校验三个字段的词法形状（父端发前本地拒绝）。
    pub fn new(
        thread_id: &str,
        data_root: &str,
        codex_home: &str,
    ) -> Option<Self> {
        if !super::protocol::is_lower_uuid(thread_id) {
            return None;
        }
        if !super::protocol::validate_windows_directory_path(data_root)
            || !super::protocol::validate_windows_directory_path(codex_home)
        {
            return None;
        }
        Some(Self {
            thread_id: thread_id.to_string(),
            data_root: data_root.to_string(),
            codex_home: codex_home.to_string(),
        })
    }

    /// 写入本次子进程的环境白名单条目。
    fn env_entries(&self) -> Vec<(String, String)> {
        vec![
            (APPROVED_THREAD_ENV.to_string(), self.thread_id.clone()),
            (APPROVED_DATA_ROOT_ENV.to_string(), self.data_root.clone()),
            (
                APPROVED_CODEX_HOME_ENV.to_string(),
                self.codex_home.clone(),
            ),
        ]
    }
}

/// Windows 路径文本归一（与父端 `normalize_windows_path_text` 同口径）：
/// 统一分隔符、剥 verbatim 前缀（UNC 不剥）、去尾分隔符、转小写。
///
/// **只用于比较**：归一比较之外，reader 侧还必须做**原始文本逐字比较**
/// （父端 canonicalize 不得吞掉原始根路径检查）。
pub(crate) fn normalize_scope_path_text(value: &str) -> String {
    let mut text = value.trim().replace('/', "\\");
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        // `\\?\UNC\...` 不剥前缀（无法与 `\\server\share` 安全对位，fail-closed）。
        if !rest
            .get(..4)
            .is_some_and(|head| head.eq_ignore_ascii_case("UNC\\"))
        {
            text = rest.to_string();
        }
    } else if let Some(rest) = text.strip_prefix(r"\??\") {
        text = rest.to_string();
    }
    while text.len() > 3 && text.ends_with('\\') {
        text.pop();
    }
    text.to_lowercase()
}

/// 读者侧核对启动范围：请求的 A/roots 必须与父端本次注入的启动范围一致。
///
/// 在**首个文件打开前**调用（由 `identity::execute_reader_operation` 的包装层
/// 在进入绑定内核前执行）。不符即按「错 A」拒绝（`InvalidThread` / `InvalidRoots`），
/// 绝不打开任何资料文件。
///
/// 三项检查：
/// 1. `thread_id` **逐字**等于启动范围（不 trim、不折大小写）；
/// 2. `data_root`：**原始文本逐字相等**（父端 canonicalize 不得吞掉原始根路径
///    检查）**且**归一后相等（Windows 语义：`\\?\` 前缀 / 分隔符 / 大小写差异
///    不算不同根）；
/// 3. `codex_home`：同 2（原始文本逐字 + 归一双重比较）。
///
/// 双重比较的纪律：**原始文本不等即拒**（父端若擅自 canonicalize 就会在这里
/// 被抓住），**归一后不等也拒**（同一根的不同写法不算绕过）。
pub(crate) fn check_startup_scope(
    scope: &StartupScope,
    request_thread_id: &str,
    request_roots: &super::protocol::Roots,
) -> Result<(), super::protocol::ReaderError> {
    use super::protocol::{ReaderError, ReaderErrorCode, ReaderStage};
    if request_thread_id != scope.thread_id {
        return Err(ReaderError::new(
            ReaderErrorCode::InvalidThread,
            ReaderStage::Request,
        ));
    }
    let roots_match = |requested: &str, approved: &str| -> bool {
        // 原始文本逐字相等（不做 trim / 不折大小写）+ Windows 归一后相等。
        requested == approved
            && normalize_scope_path_text(requested) == normalize_scope_path_text(approved)
    };
    if !roots_match(&request_roots.data_root, &scope.data_root)
        || !roots_match(&request_roots.codex_home, &scope.codex_home)
    {
        return Err(ReaderError::new(
            ReaderErrorCode::InvalidRoots,
            ReaderStage::Roots,
        ));
    }
    Ok(())
}

/// 失败类别（不外泄 Win32 原串；R6-4 映射为父端 typed 拒绝）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SpawnFailure {
    Executable,
    ExecutableIdentityDrift,
    Pipe,
    AttributeList,
    Environment,
    CreateProcess,
    JobCreate,
    JobAssign,
    ImageIdentity,
    WriteRequest,
    Resume,
}

/// 平台原始句柄别名（Windows 为 `HANDLE`）。
pub(crate) type NativeHandle = HANDLE;

/// 父端持有的内核句柄 RAII 包装。
pub(crate) struct OwnedHandle(HANDLE);

unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}

impl OwnedHandle {
    pub(crate) fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// 已核验的映像引用：短持期间（无 `FILE_SHARE_DELETE`）阻止改名/替换。
///
/// `handle` 必须活到 `CreateProcessW` 返回之后（本结构由调用方持有跨越
/// `spawn_reader`），否则「打开后核验」与「按路径创建」之间的窗口会重新暴露。
/// `identity` = (卷序列号, 文件索引)，用于与子进程实际映像 `FileId` 对位。
pub(crate) struct PinnedExecutable {
    pub(crate) path: PathBuf,
    pub(crate) identity: (u32, u64),
    /// 保持打开（只读、无 `FILE_SHARE_DELETE`）：pin 生命周期的实体。
    #[allow(dead_code)]
    handle: std::fs::File,
}

impl PinnedExecutable {
    /// 以 pin 句柄的 `FileId` 作为唯一身份依据（路径只用于创建）。
    pub(crate) fn file_id(&self) -> (u32, u64) {
        self.identity
    }
}

/// 打开并核验已执行映像身份，返回最终绝对路径。
pub(crate) fn pin_executable(path: &Path) -> Result<PinnedExecutable, SpawnFailure> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .map_err(|_| SpawnFailure::Executable)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|_| SpawnFailure::Executable)?;
    if info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
        return Err(SpawnFailure::ExecutableIdentityDrift);
    }
    let index = ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64);
    let identity = (info.dwVolumeSerialNumber, index);
    if identity.0 == 0 || identity.1 == 0 {
        return Err(SpawnFailure::Executable);
    }
    let final_path = final_path_by_handle(&file)?;
    let expected = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if normalize_path_text(&final_path) != normalize_path_text(&expected) {
        return Err(SpawnFailure::ExecutableIdentityDrift);
    }
    Ok(PinnedExecutable {
        path: final_path,
        identity,
        handle: file,
    })
}

fn final_path_by_handle(file: &std::fs::File) -> Result<PathBuf, SpawnFailure> {
    let mut buffer = vec![0_u16; 32_768];
    let len = unsafe {
        GetFinalPathNameByHandleW(
            HANDLE(file.as_raw_handle()),
            &mut buffer,
            FILE_NAME_NORMALIZED,
        )
    };
    if len == 0 || len as usize >= buffer.len() {
        return Err(SpawnFailure::Executable);
    }
    Ok(PathBuf::from(String::from_utf16_lossy(
        &buffer[..len as usize],
    )))
}

fn normalize_path_text(path: &Path) -> String {
    let mut text = path.to_string_lossy().replace('/', "\\");
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        text = rest.to_string();
    } else if let Some(rest) = text.strip_prefix(r"\??\") {
        text = rest.to_string();
    }
    while text.len() > 3 && text.ends_with('\\') {
        text.pop();
    }
    text.to_lowercase()
}

/// 测试构建专用：ready/resume 停点与句柄继承探针。
#[derive(Debug, Clone, Copy)]
pub(crate) struct TestPipeSetup {
    pub(crate) ready_resume: bool,
    pub(crate) forbid_handle: Option<u64>,
}

/// 已启动的读者子进程（句柄全部由本结构拥有；Drop 关闭）。
///
/// `job` 与监督线程共享：到点后监督线程可先 `terminate_job`，即使工作线程正卡在
/// `CreateProcessW`/管道 I/O 里也能保证子进程被终止。
pub(crate) struct ReaderProcess {
    process: OwnedHandle,
    job: std::sync::Arc<OwnedHandle>,
    response: OwnedHandle,
    stderr: OwnedHandle,
    /// 测试停点管道（生产候选恒为 None）。
    #[allow(dead_code)]
    ready: Option<OwnedHandle>,
    #[allow(dead_code)]
    resume: Option<OwnedHandle>,
}

impl ReaderProcess {
    pub(crate) fn response_handle(&self) -> HANDLE {
        self.response.raw()
    }

    pub(crate) fn stderr_handle(&self) -> HANDLE {
        self.stderr.raw()
    }

    #[allow(dead_code)]
    pub(crate) fn ready_handle(&self) -> Option<HANDLE> {
        self.ready.as_ref().map(OwnedHandle::raw)
    }

    #[allow(dead_code)]
    pub(crate) fn resume_handle(&self) -> Option<HANDLE> {
        self.resume.as_ref().map(OwnedHandle::raw)
    }

    /// 有界等待一次（不承担 deadline 计算）。
    pub(crate) fn wait(&self, milliseconds: u32) -> io::Result<bool> {
        match unsafe { WaitForSingleObject(self.process.raw(), milliseconds) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub(crate) fn exit_code(&self) -> io::Result<u32> {
        let mut code = 0_u32;
        unsafe { GetExitCodeProcess(self.process.raw(), &mut code) }
            .map_err(|_| io::Error::last_os_error())?;
        Ok(code)
    }

    /// 终止整棵 Job（失败回退单进程终止）。不等待。
    pub(crate) fn terminate(&self) {
        terminate_job(&self.job);
    }

    pub(crate) fn close(self) {
        drop(self);
    }
}

/// 终止整棵 Job Object（D2：到点后监督线程可先撤销子进程，即使工作线程卡在
/// `CreateProcessW`/管道 I/O 里）。不等待、不关闭句柄。
pub(crate) fn terminate_job(job: &OwnedHandle) {
    if unsafe { TerminateJobObject(job.raw(), 1) }.is_err() {
        // Job 尚未挂入进程或已终止：无进程可杀，交给工作线程在 Assign 后自查。
    }
}

/// 创建并启动读者子进程；返回时请求帧已写入、子进程已放行。
///
/// `job` 由调用方（监督线程）先建好并共享持有：`CreateProcessW` 成功后立即
/// 挂入该 Job，因此即使本线程后续卡在写/读，监督线程也能先终止整棵 Job。
/// `startup` = 父端**本次**启动认可的范围（唯一批准 A + 隔离资料根 + 原始
/// `.codex` 根）；只进本次子进程的**私有环境白名单**（父端环境不继承）。
pub(crate) fn spawn_reader_in_job(
    executable: &PinnedExecutable,
    job: std::sync::Arc<OwnedHandle>,
    scope: &str,
    startup: Option<&StartupScope>,
    request_frame: &[u8],
    test: Option<TestPipeSetup>,
) -> Result<ReaderProcess, SpawnFailure> {
    if request_frame.len() > MAX_REQUEST_WRITE_BYTES {
        return Err(SpawnFailure::WriteRequest);
    }

    // 三条基础私有管道：请求（stdin）、响应（stdout）、stderr 诊断。
    let (request_read, request_write) = create_pipe()?;
    let (response_read, response_write) = create_pipe()?;
    let (stderr_read, stderr_write) = create_pipe()?;
    // 测试停点管道：ready（子写父读）、resume（父写子读）。
    let (ready_read, ready_write) = if test.is_some_and(|t| t.ready_resume) {
        let (read, write) = create_pipe()?;
        (Some(read), Some(write))
    } else {
        (None, None)
    };
    let (resume_read, resume_write) = if test.is_some_and(|t| t.ready_resume) {
        let (read, write) = create_pipe()?;
        (Some(read), Some(write))
    } else {
        (None, None)
    };
    // 父端持有的端点一律不可继承；子端保持可继承以进入显式句柄清单。
    for handle in [
        Some(&request_write),
        Some(&response_read),
        Some(&stderr_read),
        ready_read.as_ref(),
        resume_write.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        make_non_inheritable(handle.raw()).map_err(|_| SpawnFailure::Pipe)?;
    }
    let mut inherited = vec![request_read.raw(), response_write.raw(), stderr_write.raw()];
    if let Some(handle) = ready_write.as_ref() {
        make_inheritable(handle.raw()).map_err(|_| SpawnFailure::Pipe)?;
        inherited.push(handle.raw());
    }
    if let Some(handle) = resume_read.as_ref() {
        make_inheritable(handle.raw()).map_err(|_| SpawnFailure::Pipe)?;
        inherited.push(handle.raw());
    }
    for handle in [&request_read, &response_write, &stderr_write] {
        make_inheritable(handle.raw()).map_err(|_| SpawnFailure::Pipe)?;
    }

    let attributes = HandleListAttributes::new(&inherited)?;
    let environment = build_environment(
        scope,
        startup,
        test,
        ready_write.as_ref().map(OwnedHandle::raw),
        resume_read.as_ref().map(OwnedHandle::raw),
    )?;
    use std::os::windows::ffi::OsStrExt;
    let mut application_name: Vec<u16> = executable.path.as_os_str().encode_wide().collect();
    application_name.push(0);
    let mut command_line: Vec<u16> = Vec::with_capacity(application_name.len() + 40);
    command_line.push(b'"' as u16);
    command_line.extend_from_slice(&application_name[..application_name.len() - 1]);
    command_line.push(b'"' as u16);
    command_line.push(b' ' as u16);
    command_line.extend(RESERVED_ARG.encode_utf16());
    command_line.push(0);
    let mut current_directory: Vec<u16> = executable
        .path
        .parent()
        .unwrap_or_else(|| Path::new("C:\\"))
        .as_os_str()
        .encode_wide()
        .collect();
    current_directory.push(0);

    let mut startup: STARTUPINFOEXW = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = request_read.raw();
    startup.StartupInfo.hStdOutput = response_write.raw();
    startup.StartupInfo.hStdError = stderr_write.raw();
    startup.lpAttributeList = attributes.list();

    let mut process_info = PROCESS_INFORMATION::default();
    let created = unsafe {
        CreateProcessW(
            PCWSTR(application_name.as_ptr()),
            Some(PWSTR(command_line.as_mut_ptr())),
            None,
            None,
            true,
            CREATE_SUSPENDED
                | CREATE_NO_WINDOW
                | CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT,
            Some(environment.as_ptr() as *const c_void),
            PCWSTR(current_directory.as_ptr()),
            &startup.StartupInfo,
            &mut process_info,
        )
    };
    // 无论成败，父端副本不再需要子端句柄。
    drop(request_read);
    drop(response_write);
    drop(stderr_write);
    drop(ready_write);
    drop(resume_read);
    created.map_err(|_| SpawnFailure::CreateProcess)?;

    let process = OwnedHandle(process_info.hProcess);
    let thread = OwnedHandle(process_info.hThread);
    if unsafe { AssignProcessToJobObject(job.raw(), process.raw()) }.is_err() {
        unsafe {
            let _ = TerminateProcess(process.raw(), 1);
        }
        return Err(SpawnFailure::JobAssign);
    }
    // 映像 pin 生命周期与身份对位：pin 句柄（无 `FILE_SHARE_DELETE`）由调用方
    // 持有到本函数返回之后；这里核对子进程实际映像的 FileId 与 pin 的对象一致，
    // 并复核最终路径。路径文本相同但对象已被替换（rename+recreate）会被 FileId
    // 失配抓住。
    verify_process_image(process.raw(), executable.file_id(), executable.path.as_path())
        .map_err(|_| SpawnFailure::ImageIdentity)?;

    // 先挂 Job（上方已 AssignProcessToJobObject）再放行；放行后子进程会主动读
    // 请求，父端写入不会因匿名管道缓冲小于 32 KiB 帧而死锁。
    if unsafe { ResumeThread(thread.raw()) } == u32::MAX {
        unsafe {
            let _ = TerminateJobObject(job.raw(), 1);
        }
        return Err(SpawnFailure::Resume);
    }
    drop(thread);
    if write_all(request_write.raw(), request_frame).is_err() {
        unsafe {
            let _ = TerminateJobObject(job.raw(), 1);
        }
        return Err(SpawnFailure::WriteRequest);
    }
    drop(request_write);

    Ok(ReaderProcess {
        process,
        job,
        response: response_read,
        stderr: stderr_read,
        ready: ready_read,
        resume: resume_write,
    })
}

/// 建立单进程 Job（`KILL_ON_JOB_CLOSE`）；由监督线程先行创建并与工作线程共享。
pub(crate) fn create_job() -> Result<OwnedHandle, SpawnFailure> {
    let job = unsafe { CreateJobObjectW(None, None) }.map_err(|_| SpawnFailure::JobCreate)?;
    let job = OwnedHandle(job);
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
        | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
    info.BasicLimitInformation.ActiveProcessLimit = 1;
    unsafe {
        SetInformationJobObject(
            job.raw(),
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    }
    .map_err(|_| SpawnFailure::JobCreate)?;
    Ok(job)
}

fn create_pipe() -> Result<(OwnedHandle, OwnedHandle), SpawnFailure> {
    let mut read = HANDLE::default();
    let mut write = HANDLE::default();
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: BOOL::from(true),
    };
    unsafe { CreatePipe(&mut read, &mut write, Some(&attributes), PIPE_BUFFER_BYTES) }
        .map_err(|_| SpawnFailure::Pipe)?;
    Ok((OwnedHandle(read), OwnedHandle(write)))
}

fn make_inheritable(handle: HANDLE) -> io::Result<()> {
    unsafe {
        windows::Win32::Foundation::SetHandleInformation(
            handle,
            windows::Win32::Foundation::HANDLE_FLAG_INHERIT.0,
            windows::Win32::Foundation::HANDLE_FLAG_INHERIT,
        )
    }
    .map_err(|_| io::Error::last_os_error())
}

fn make_non_inheritable(handle: HANDLE) -> io::Result<()> {
    unsafe {
        windows::Win32::Foundation::SetHandleInformation(
            handle,
            windows::Win32::Foundation::HANDLE_FLAG_INHERIT.0,
            windows::Win32::Foundation::HANDLE_FLAGS(0),
        )
    }
    .map_err(|_| io::Error::last_os_error())
}

struct HandleListAttributes {
    // 用 usize 词保证属性列表缓冲区满足指针对齐。
    _buffer: Vec<usize>,
    list: LPPROC_THREAD_ATTRIBUTE_LIST,
}

impl HandleListAttributes {
    fn new(handles: &[HANDLE]) -> Result<Self, SpawnFailure> {
        let mut size = 0_usize;
        let _ = unsafe { InitializeProcThreadAttributeList(None, 1, None, &mut size) };
        if size == 0 {
            return Err(SpawnFailure::AttributeList);
        }
        let word = std::mem::size_of::<usize>();
        let words = size.div_ceil(word);
        let mut buffer = vec![0_usize; words];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(buffer.as_mut_ptr() as *mut c_void);
        unsafe { InitializeProcThreadAttributeList(Some(list), 1, None, &mut size) }
            .map_err(|_| SpawnFailure::AttributeList)?;
        let value = handles.as_ptr() as *const c_void;
        let value_size = handles.len() * std::mem::size_of::<HANDLE>();
        unsafe {
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(value),
                value_size,
                None,
                None,
            )
        }
        .map_err(|_| SpawnFailure::AttributeList)?;
        Ok(Self {
            _buffer: buffer,
            list,
        })
    }

    fn list(&self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.list
    }
}

impl Drop for HandleListAttributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.list) };
    }
}

/// 只保留 Win32 装载必需值与本次受信启动范围；不继承任意覆盖/插件/数据库环境。
///
/// `startup`（本次启动认可的范围：唯一批准 A + 隔离资料根 + 原始 `.codex` 根）
/// 只进**本次**子进程的环境白名单：reader 在首个文件打开前用它对位请求。
fn build_environment(
    scope: &str,
    startup: Option<&StartupScope>,
    test: Option<TestPipeSetup>,
    ready_handle: Option<HANDLE>,
    resume_handle: Option<HANDLE>,
) -> Result<Vec<u16>, SpawnFailure> {
    let mut entries: Vec<(String, String)> = Vec::new();
    for key in ["SystemRoot", "SystemDrive", "windir"] {
        if let Some(value) = std::env::var_os(key) {
            entries.push((key.to_string(), value.to_string_lossy().into_owned()));
        }
    }
    entries.push((super::protocol::SCOPE_ENV.to_string(), scope.to_string()));
    if let Some(startup) = startup {
        entries.extend(startup.env_entries());
    }
    if let Some(test) = test {
        if test.ready_resume {
            let ready = ready_handle.ok_or(SpawnFailure::Environment)?;
            let resume = resume_handle.ok_or(SpawnFailure::Environment)?;
            entries.push((
                super::protocol::READY_HANDLE_ENV.to_string(),
                (ready.0 as isize).to_string(),
            ));
            entries.push((
                super::protocol::RESUME_HANDLE_ENV.to_string(),
                (resume.0 as isize).to_string(),
            ));
        }
        if let Some(handle) = test.forbid_handle {
            entries.push((
                super::protocol::TEST_FORBID_HANDLE_ENV.to_string(),
                handle.to_string(),
            ));
        }
    }
    entries.sort_by(|left, right| left.0.to_uppercase().cmp(&right.0.to_uppercase()));
    let mut block: Vec<u16> = Vec::new();
    for (key, value) in entries {
        block.extend(key.encode_utf16());
        block.push(b'=' as u16);
        block.extend(value.encode_utf16());
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

/// 子进程映像对位：最终路径必须等于 pin 的最终路径，**且**当前路径对象的
/// `FileId` 必须等于 pin 的对象。
///
/// pin 句柄（无 `FILE_SHARE_DELETE`）在 `CreateProcessW` 返回后仍保持打开
/// （见 [`PinnedExecutable`]），因此本核对期间该路径不可被改名/替换：路径上的
/// 对象就是创建时所打开的对象。只比路径文本（旧实现）不足以排除「同名重建」。
fn verify_process_image(
    process: HANDLE,
    expected_id: (u32, u64),
    expected: &Path,
) -> Result<(), SpawnFailure> {
    let pid = unsafe { windows::Win32::System::Threading::GetProcessId(process) };
    let query = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(handle) => OwnedHandle(handle),
        Err(_) => return Err(SpawnFailure::ImageIdentity),
    };
    let mut buffer = vec![0_u16; 32_768];
    let mut size = buffer.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            query.raw(),
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut size,
        )
    }
    .map_err(|_| SpawnFailure::ImageIdentity)?;
    let image = PathBuf::from(String::from_utf16_lossy(&buffer[..size as usize]));
    if normalize_path_text(&image) != normalize_path_text(expected) {
        return Err(SpawnFailure::ImageIdentity);
    }
    // 子映像路径与 pin 路径一致 + pin 阻止替换 ⇒ 路径对象仍受 pin 约束；再核
    // FileId 与 pin 的对象一致（防御路径别名/硬链接下的误配）。
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .open(expected)
        .map_err(|_| SpawnFailure::ImageIdentity)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|_| SpawnFailure::ImageIdentity)?;
    let index = ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64);
    if (info.dwVolumeSerialNumber, index) != expected_id {
        return Err(SpawnFailure::ImageIdentity);
    }
    Ok(())
}

fn write_all(handle: HANDLE, bytes: &[u8]) -> io::Result<()> {
    let mut offset = 0_usize;
    while offset < bytes.len() {
        let mut written = 0_u32;
        unsafe { WriteFile(handle, Some(&bytes[offset..]), Some(&mut written), None) }
            .map_err(|_| io::Error::last_os_error())?;
        if written == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "reader request pipe closed",
            ));
        }
        offset += written as usize;
    }
    Ok(())
}

/// 当前管道可读字节数；0 表示暂无数据（不区分 EOF）。
///
/// 写端全部关闭后 `PeekNamedPipe` 可能返回 ERROR_BROKEN_PIPE；此状态对调用方
/// 等价于「暂无数据」，残余字节由退出后的 `read_to_eof` 继续读取。
pub(crate) fn available_bytes(handle: HANDLE) -> io::Result<u32> {
    let mut available = 0_u32;
    match unsafe { PeekNamedPipe(handle, None, 0, None, Some(&mut available), None) } {
        Ok(()) => Ok(available),
        Err(error)
            if error.code()
                == windows::core::HRESULT::from_win32(
                    windows::Win32::Foundation::ERROR_BROKEN_PIPE.0,
                ) =>
        {
            Ok(0)
        }
        Err(_) => Err(io::Error::last_os_error()),
    }
}

/// 读取一次当前可读数据（最多 `max` 字节）；`available==0` 时返回空 Vec。
pub(crate) fn read_available(handle: HANDLE, max: usize) -> io::Result<Vec<u8>> {
    if max == 0 {
        return Ok(Vec::new());
    }
    let available = available_bytes(handle)? as usize;
    if available == 0 {
        return Ok(Vec::new());
    }
    let to_read = available.min(max);
    let mut buffer = vec![0_u8; to_read];
    let mut read = 0_u32;
    unsafe { ReadFile(handle, Some(&mut buffer), Some(&mut read), None) }
        .map_err(|_| io::Error::last_os_error())?;
    buffer.truncate(read as usize);
    Ok(buffer)
}

/// 单次 `ReadFile` 结果的分类（纯逻辑，可单测；不触碰句柄）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PipeReadEnd {
    /// 读到数据（`read` 字节数由调用方另行持有）。
    Data,
    /// 成功读到 0 字节：确定的 EOF。
    CleanEof,
    /// `ERROR_BROKEN_PIPE` / `ERROR_PIPE_NOT_CONNECTED`：写端已关闭，等价 EOF。
    PipeClosed,
    /// 其他任何错误：**不是 EOF**，调用方必须拒绝整次结果。
    Failed,
}

/// 分类一次 `ReadFile` 结果。
///
/// `error` 是 Win32 调用返回的 `HRESULT`（`HRESULT::from_win32(code)` 形态）：
/// 只有 `read == 0`（确定 EOF）与 `ERROR_BROKEN_PIPE`（匿名管道写端全部关闭）
/// 视为关闭；其余任何错误一律 `Failed`——截断响应绝不能被当成正常帧结束。
pub(crate) fn classify_pipe_read(
    read: u32,
    error: Option<windows::core::HRESULT>,
) -> PipeReadEnd {
    match error {
        Some(error)
            if error
                == windows::core::HRESULT::from_win32(
                    windows::Win32::Foundation::ERROR_BROKEN_PIPE.0,
                ) =>
        {
            PipeReadEnd::PipeClosed
        }
        Some(_) => PipeReadEnd::Failed,
        None if read == 0 => PipeReadEnd::CleanEof,
        None => PipeReadEnd::Data,
    }
}

/// 子进程退出后读到 EOF 的排空结果。
pub(crate) struct PipeDrain {
    /// 保留的前 `max` 字节。
    pub(crate) bytes: Vec<u8>,
    /// 实际读到的总字节数（含被丢弃部分）。
    pub(crate) total_bytes: u64,
    /// 是否确认读到 EOF。
    pub(crate) eof: bool,
}

/// 子进程退出后读到 EOF（管道所有写端已关闭时 `ReadFile` 立即返回 0）。
/// 超过 `max` 的字节被丢弃但继续排空。
///
/// 错误语义：只有 `read == 0`（确定 EOF）与 `ERROR_BROKEN_PIPE`/
/// `ERROR_PIPE_NOT_CONNECTED`（写端关闭）视为 EOF；**其他任何错误都返回
/// `Err`**，由调用方拒绝整次结果——绝不把截断响应当成正常帧结束。
pub(crate) fn read_to_eof(handle: HANDLE, max: usize) -> io::Result<PipeDrain> {
    let mut collected = Vec::new();
    let mut total = 0_u64;
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let mut read = 0_u32;
        let error = match unsafe { ReadFile(handle, Some(&mut buffer), Some(&mut read), None) } {
            Ok(()) => None,
            Err(error) => Some(error.code()),
        };
        match classify_pipe_read(read, error) {
            PipeReadEnd::Data => {}
            PipeReadEnd::CleanEof | PipeReadEnd::PipeClosed => {
                return Ok(PipeDrain {
                    bytes: collected,
                    total_bytes: total,
                    eof: true,
                });
            }
            PipeReadEnd::Failed => return Err(io::Error::last_os_error()),
        }
        total += u64::from(read);
        let remaining = max.saturating_sub(collected.len());
        if remaining > 0 {
            let take = (read as usize).min(remaining);
            collected.extend_from_slice(&buffer[..take]);
        }
    }
}

/// 向父端测试管道写一段字节（仅测试停点使用）。
#[cfg(feature = "native-queue-reader-tests")]
pub(crate) fn write_all_handle(handle: HANDLE, bytes: &[u8]) -> io::Result<()> {
    write_all(handle, bytes)
}

/// 固定等待片，供父端监督循环使用（不承担 deadline）。
pub(crate) fn wait_slice_millis() -> u32 {
    WAIT_SLICE_MS
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 管道读结束分类：只有「成功读 0 字节」与两种写端关闭错误是 EOF；其他
    /// 任何 Win32 错误都必须落在 `Failed`，不得被当成正常帧结束。
    #[test]
    fn pipe_read_classification_only_treats_closed_pipe_and_zero_as_eof() {
        let from_win32 = windows::core::HRESULT::from_win32;
        // 成功读 0 字节 = 确定 EOF。
        assert_eq!(classify_pipe_read(0, None), PipeReadEnd::CleanEof);
        // 成功读到数据：继续读。
        assert_eq!(classify_pipe_read(17, None), PipeReadEnd::Data);
        // 写端全部关闭：等价 EOF。
        assert_eq!(
            classify_pipe_read(
                0,
                Some(from_win32(windows::Win32::Foundation::ERROR_BROKEN_PIPE.0))
            ),
            PipeReadEnd::PipeClosed
        );
        // 命名管道专用错误不是本协议的关闭语义（匿名管道不会出现），
        // 保守按失败拒绝。
        assert_eq!(
            classify_pipe_read(
                0,
                Some(from_win32(
                    windows::Win32::Foundation::ERROR_PIPE_NOT_CONNECTED.0
                ))
            ),
            PipeReadEnd::Failed
        );
        // 其他错误（含「有部分数据但读失败」的形态）一律不是 EOF：
        // 截断响应必须被拒绝，不能当成正常帧结束。
        for code in [
            windows::Win32::Foundation::ERROR_ACCESS_DENIED.0,
            windows::Win32::Foundation::ERROR_INVALID_HANDLE.0,
            windows::Win32::Foundation::ERROR_OPERATION_ABORTED.0,
            windows::Win32::Foundation::ERROR_NOT_ENOUGH_MEMORY.0,
            windows::Win32::Foundation::ERROR_IO_PENDING.0,
            0,
            1,
        ] {
            assert_eq!(
                classify_pipe_read(0, Some(from_win32(code))),
                PipeReadEnd::Failed,
                "error code {code} must not be treated as EOF"
            );
            assert_eq!(
                classify_pipe_read(4096, Some(from_win32(code))),
                PipeReadEnd::Failed,
                "error code {code} with partial data must not be treated as EOF"
            );
        }
    }
}
