//! Windows 窗口的本机服务归属：仅采集 OS 事实，判定逻辑统一复用共享 `peer_target`。

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::net::SocketAddr;
use std::path::Path;

pub(super) use super::peer_target::{
    classify_proxy_outgoing, extract_outgoing_loopback, is_loopback_reachable_listener,
    is_opencode_executable_name, matches_listen_endpoint, normalize_addr,
    select_established_peer_with_proxy_exemption, Connection, PeerClass, PeerRejectReason,
    PeerSelectionOutcome, ProxyForwardCheck, VerifiedPeer,
};
#[cfg(test)]
pub(super) use super::peer_target::{
    credential_source, launch_form as windows_launch_form, select_established_peer,
    CredentialSource,
};

#[path = "windows_tcp_table.rs"]
mod tcp_table;

/// `tcp_table::established_connections()` 基于 `TCP_TABLE_OWNER_PID_ALL` 同时返回
/// `MIB_TCP_STATE_ESTAB` 与 `MIB_TCP_STATE_LISTEN`（`LISTEN` 行的 `remote.port() == 0`）。
pub(super) fn established_service_peer_detailed(
    tui_pid: u32,
    registered_peer: Option<(SocketAddr, u32)>,
    explicit_endpoint: Option<SocketAddr>,
) -> PeerSelectionOutcome {
    let Some(tui_creation_before) = process_creation(tui_pid) else {
        return PeerSelectionOutcome::Rejected(PeerRejectReason::GenerationDrifted);
    };
    let Some(rows) = tcp_table::established_connections() else {
        return PeerSelectionOutcome::Rejected(PeerRejectReason::ScanIncomplete);
    };

    let reg_norm = registered_peer.map(|(addr, pid)| (normalize_addr(addr), pid));
    let exp_norm = explicit_endpoint.map(normalize_addr);
    let peer_creations: RefCell<HashMap<u32, u64>> = RefCell::new(HashMap::new());
    let tui_exec_path: OnceCell<Option<String>> = OnceCell::new();
    let tui_exec_len: OnceCell<Option<u64>> = OnceCell::new();
    let tui_sha: OnceCell<Option<String>> = OnceCell::new();

    let get_tui_path = || {
        tui_exec_path
            .get_or_init(|| process_executable_path(tui_pid))
            .as_deref()
    };
    let get_tui_len = || {
        *tui_exec_len.get_or_init(|| {
            get_tui_path()
                .and_then(|path| std::fs::metadata(path).ok())
                .filter(|meta| meta.is_file())
                .map(|meta| meta.len())
        })
    };
    let get_tui_sha = || {
        tui_sha
            .get_or_init(|| get_tui_path().and_then(|path| sha256_file_hex(Path::new(path))))
            .as_deref()
    };

    let outcome = select_established_peer_with_proxy_exemption(
        tui_pid,
        &rows,
        |peer| {
            let Some(creation) = process_creation(peer.pid) else {
                return PeerClass::Unreadable;
            };
            peer_creations.borrow_mut().insert(peer.pid, creation);

            let peer_addr = normalize_addr(peer.endpoint);
            let Some(peer_path) = process_executable_path(peer.pid) else {
                return PeerClass::Unreadable;
            };
            if is_opencode_executable_name(&peer_path) {
                return PeerClass::OpenCodeCandidate;
            }
            if reg_norm
                .is_some_and(|(reg_addr, reg_pid)| reg_pid == peer.pid || reg_addr == peer_addr)
            {
                return PeerClass::OpenCodeCandidate;
            }
            if exp_norm.is_some_and(|exp_addr| exp_addr == peer_addr) {
                return PeerClass::OpenCodeCandidate;
            }
            let Some(peer_sha) = sha256_file_hex(Path::new(&peer_path)) else {
                return PeerClass::Unreadable;
            };
            let Some(expected_sha) = get_tui_sha() else {
                return PeerClass::Unreadable;
            };
            if peer_sha == expected_sha {
                PeerClass::OpenCodeCandidate
            } else {
                PeerClass::NonOpenCodeThirdParty
            }
        },
        |proxy_pid| {
            if let Some(&before) = peer_creations.borrow().get(&proxy_pid) {
                if process_creation(proxy_pid) != Some(before) {
                    return ProxyForwardCheck::ScanIncomplete;
                }
            }
            let Some(fresh_rows) = tcp_table::established_connections() else {
                return ProxyForwardCheck::ScanIncomplete;
            };
            let mut opencode_listen_ports: Vec<SocketAddr> = Vec::new();
            let mut unverified_listen_rows: Vec<SocketAddr> = Vec::new();
            let mut verified_non_opencode_listeners: Vec<SocketAddr> = Vec::new();
            if let Some((reg_addr, _)) = reg_norm {
                opencode_listen_ports.push(reg_addr);
            }
            if let Some(exp_addr) = exp_norm {
                opencode_listen_ports.push(exp_addr);
            }
            for row in rows.iter().chain(fresh_rows.iter()) {
                if row.remote.port() != 0 || !is_loopback_reachable_listener(row.local) {
                    continue;
                }
                let listen_addr = normalize_addr(row.local);
                if reg_norm.is_some_and(|(reg_addr, reg_pid)| {
                    reg_pid == row.pid || matches_listen_endpoint(reg_addr, &[listen_addr])
                }) {
                    opencode_listen_ports.push(listen_addr);
                    continue;
                }
                if exp_norm
                    .is_some_and(|exp_addr| matches_listen_endpoint(exp_addr, &[listen_addr]))
                {
                    opencode_listen_ports.push(listen_addr);
                    continue;
                }
                let Some(path) = process_executable_path(row.pid) else {
                    unverified_listen_rows.push(listen_addr);
                    continue;
                };
                if is_opencode_executable_name(&path) || get_tui_path() == Some(path.as_str()) {
                    opencode_listen_ports.push(listen_addr);
                    continue;
                }
                let Some(expected_len) = get_tui_len() else {
                    unverified_listen_rows.push(listen_addr);
                    continue;
                };
                let Ok(meta) = std::fs::metadata(&path) else {
                    unverified_listen_rows.push(listen_addr);
                    continue;
                };
                if !meta.is_file() {
                    unverified_listen_rows.push(listen_addr);
                    continue;
                }
                if meta.len() != expected_len {
                    verified_non_opencode_listeners.push(listen_addr);
                    continue;
                }
                match (sha256_file_hex(Path::new(&path)), get_tui_sha()) {
                    (Some(listener_sha), Some(expected_sha)) => {
                        if listener_sha == expected_sha {
                            opencode_listen_ports.push(listen_addr);
                        } else {
                            verified_non_opencode_listeners.push(listen_addr);
                        }
                    }
                    _ => unverified_listen_rows.push(listen_addr),
                }
            }
            let proxy_outgoing = extract_outgoing_loopback(proxy_pid, &fresh_rows);
            classify_proxy_outgoing(
                &proxy_outgoing,
                &opencode_listen_ports,
                &unverified_listen_rows,
                &verified_non_opencode_listeners,
            )
        },
    );

    let PeerSelectionOutcome::Unique {
        peer,
        proxy_exempted,
    } = outcome
    else {
        return outcome;
    };

    let Some(peer_before) = peer_creations.borrow().get(&peer.pid).copied() else {
        return PeerSelectionOutcome::Rejected(PeerRejectReason::GenerationDrifted);
    };
    if process_creation(tui_pid) != Some(tui_creation_before)
        || process_creation(peer.pid) != Some(peer_before)
    {
        return PeerSelectionOutcome::Rejected(PeerRejectReason::GenerationDrifted);
    }
    PeerSelectionOutcome::Unique {
        peer,
        proxy_exempted,
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn established_service_peer(tui_pid: u32) -> Option<(SocketAddr, u32)> {
    match established_service_peer_detailed(tui_pid, None, None) {
        PeerSelectionOutcome::Unique { peer, .. } => Some((peer.endpoint, peer.pid)),
        PeerSelectionOutcome::Rejected(_) => None,
    }
}

/// 读取指定 Windows 进程的完整镜像路径（`QueryFullProcessImageNameW`；失败返回 `None`）。
fn process_executable_path(pid: u32) -> Option<String> {
    use windows::core::{HRESULT, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, HANDLE};
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    struct OwnedHandle(HANDLE);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: 句柄由 OpenProcess 成功返回且仅在此处关闭一次。
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    // SAFETY: OpenProcess 成功后立即交由 OwnedHandle 析构关闭。
    let handle =
        OwnedHandle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()? });
    for cap in [1024usize, 4096, 32_768] {
        let mut buffer = vec![0u16; cap];
        let mut len = buffer.len() as u32;
        // SAFETY: buffer 与 len 成对传入，成功时 len 为不含 NUL 的 UTF-16 字符数。
        let res = unsafe {
            QueryFullProcessImageNameW(
                handle.0,
                PROCESS_NAME_WIN32,
                PWSTR(buffer.as_mut_ptr()),
                &mut len,
            )
        };
        match res {
            Ok(()) => {
                let len = len as usize;
                if len == 0 || len > buffer.len() {
                    return None;
                }
                return Some(String::from_utf16_lossy(&buffer[..len]));
            }
            Err(err) if err.code() == HRESULT::from_win32(ERROR_INSUFFICIENT_BUFFER.0) => {
                continue;
            }
            Err(_) => return None,
        }
    }
    None
}

/// 仅报告同一进程代际的镜像摘要；读取失败或 PID 复用均不提供证据。
pub(super) fn process_executable_sha256(pid: u32) -> Option<String> {
    let creation = process_creation(pid)?;
    let path = process_executable_path(pid)?;
    let digest = sha256_file_hex(Path::new(&path))?;
    (process_creation(pid) == Some(creation)).then_some(digest)
}

/// 流式计算普通文件的 SHA-256（小写 64 位十六进制）。
fn sha256_file_hex(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};

    let mut file = File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut hasher = Sha256::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&chunk[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Some(hex)
}

pub(super) fn established_acceptor(local: SocketAddr, remote: SocketAddr) -> Option<u32> {
    let rows = tcp_table::established_connections()?;
    let mut acceptors = rows
        .iter()
        .filter(|row| row.local == remote && row.remote == local);
    let pid = acceptors.next()?.pid;
    (pid != 0 && acceptors.all(|row| row.pid == pid)).then_some(pid)
}

/// 测试注入的进程创建时刻：只登记「夹具显式构造的 pid → FILETIME」。
/// 生产恒空；查询顺序在真实系统调用之前，未登记的 pid 仍走真实 `GetProcessTimes`，
/// 因此不会让任何需要真实进程的用例变绿。
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
static PROCESS_CREATION_TEST_FIXTURES: std::sync::Mutex<
    Option<std::collections::HashMap<u32, u64>>,
> = std::sync::Mutex::new(None);

/// 仅测试：声明某一 pid 的进程创建时刻。夹具用它表达「同 SID 新终端」「同 pid 复用」
/// 这类可控进程事实，而不是拿 `pid + 1` 当作必然存在的进程。
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
pub fn set_process_creation_for_tests(pid: u32, creation: u64) {
    let mut fixtures = PROCESS_CREATION_TEST_FIXTURES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    fixtures
        .get_or_insert_with(std::collections::HashMap::new)
        .insert(pid, creation);
}

/// 仅测试：清空注入表（夹具 teardown）。
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
pub fn clear_process_creation_for_tests() {
    *PROCESS_CREATION_TEST_FIXTURES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
}

pub(crate) fn process_creation(pid: u32) -> Option<u64> {
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    if let Some(creation) = PROCESS_CREATION_TEST_FIXTURES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .and_then(|fixtures| fixtures.get(&pid).copied())
    {
        return Some(creation);
    }
    checked_process_creation(pid).ok()
}

/// 在同一句柄上取创建时间并做零等待存活检查。活进程的 ExitTime 未定义。
pub(super) fn checked_process_creation(
    pid: u32,
) -> Result<u64, super::platform_target::ProcessAliveState> {
    use super::platform_target::ProcessAliveState::{Absent, ReadFailure};
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE,
    };
    let (mut creation, mut exit, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: 持有查询及同步权限，四个输出指针有效，等待和关闭使用同一句柄。
    let (times, wait) = unsafe {
        let handle = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            pid,
        )
        .map_err(|error| {
            if error.code() == ERROR_INVALID_PARAMETER.to_hresult() {
                Absent
            } else {
                ReadFailure
            }
        })?;
        let times = GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user);
        let wait = WaitForSingleObject(handle, 0);
        let _ = CloseHandle(handle);
        (times, wait)
    };
    let raw = (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
    match wait {
        WAIT_OBJECT_0 => Err(Absent),
        WAIT_TIMEOUT if times.is_ok() && raw != 0 => Ok(raw),
        _ => Err(ReadFailure),
    }
}

/// 由夹具实持的进程对象绑定角色；不能从裸 PID 或模拟 FILETIME 建立许可。
#[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixtureProcessRole {
    Observer,
    Service,
}

#[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
pub struct FixtureProcessPermit {
    handle: std::os::windows::io::OwnedHandle,
    pid: u32,
    creation: u64,
    role: FixtureProcessRole,
    generation: std::num::NonZeroU64,
}

#[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
impl FixtureProcessPermit {
    pub fn from_handle(
        handle: std::os::windows::io::OwnedHandle,
        pid: u32,
        role: FixtureProcessRole,
        generation: std::num::NonZeroU64,
    ) -> Option<Self> {
        let creation = Self::live_creation(&handle, pid)?;
        Some(Self {
            handle,
            pid,
            creation,
            role,
            generation,
        })
    }

    /// 先匹配本夹具已登记的 PID/角色/代次，再查持有的进程对象，绝不按陌生 PID 打开。
    pub fn verify(
        &self,
        pid: u32,
        role: FixtureProcessRole,
        generation: std::num::NonZeroU64,
    ) -> Option<u64> {
        if (pid, role, generation) != (self.pid, self.role, self.generation) {
            return None;
        }
        Self::live_creation(&self.handle, pid).filter(|creation| *creation == self.creation)
    }

    fn live_creation(handle: &std::os::windows::io::OwnedHandle, pid: u32) -> Option<u64> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::{FILETIME, HANDLE, WAIT_TIMEOUT};
        use windows::Win32::System::Threading::{
            GetProcessId, GetProcessTimes, WaitForSingleObject,
        };

        if pid == 0 {
            return None;
        }
        let handle = HANDLE(handle.as_raw_handle());
        let (mut creation, mut exit, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        // SAFETY: the caller holds the owned handle; all output arguments are writable FILETIMEs.
        unsafe {
            if GetProcessId(handle) != pid {
                return None;
            }
            GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user).ok()?;
        }
        let as_u64 =
            |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
        let creation = as_u64(creation);
        // SAFETY: 上面的 OwnedHandle 在本次只读等待期间仍被借用。
        (creation != 0 && unsafe { WaitForSingleObject(handle, 0) } == WAIT_TIMEOUT)
            .then_some(creation)
    }
}

/// 目录能力来自夹具持有的目录句柄，不接收路径或枚举目录。
#[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
pub struct FixtureObservationBackend {
    root: std::fs::File,
    observer: FixtureProcessPermit,
    service: FixtureProcessPermit,
    observer_port: u16,
    boot: String,
}

#[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
impl FixtureObservationBackend {
    pub fn new(
        root: std::fs::File,
        observer: FixtureProcessPermit,
        service: FixtureProcessPermit,
        observer_port: u16,
        boot: String,
        service_endpoint: SocketAddr,
    ) -> Option<Self> {
        if observer.role != FixtureProcessRole::Observer
            || service.role != FixtureProcessRole::Service
            || observer.pid == service.pid
            || observer_port == 0
            || boot.trim().is_empty()
            || !service_endpoint.ip().is_loopback()
            || service_endpoint.port() == 0
            || observer_port == service_endpoint.port()
        {
            return None;
        }
        observer.verify(observer.pid, observer.role, observer.generation)?;
        service.verify(service.pid, service.role, service.generation)?;
        fixture_file_info(&root, true)?;
        Some(Self {
            root,
            observer,
            service,
            observer_port,
            boot,
        })
    }

    pub(super) fn registration(
        &self,
        pid: u32,
        generation: std::num::NonZeroU64,
    ) -> Option<crate::monitor::opencode_observation::Registration> {
        use std::io::Read as _;

        let started = self.observer_creation(pid, generation)?;
        let service_creation = self.service_creation()?;
        fixture_file_info(&self.root, true)?;
        // 名称只从已许可的 PID 生成。每次只打开一个子分量，并持有父目录到读取结束。
        let tuvis = fixture_open_child(&self.root, ".tuvis", true)?;
        let observers = fixture_open_child(&tuvis, "opencode-tui", true)?;
        let file = fixture_open_child(&observers, &format!("{pid}.json"), false)?;
        let filetime = |t: windows::Win32::Foundation::FILETIME| {
            (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
        };
        if filetime(fixture_file_info(&file, false)?.ftLastWriteTime) < started {
            return None;
        }
        let mut bytes = Vec::new();
        (&file).take(4097).read_to_end(&mut bytes).ok()?;
        if bytes.len() > 4096
            || self.observer_creation(pid, generation)? != started
            || self.service_creation()? != service_creation
        {
            return None;
        }
        fixture_file_info(&file, false)?;
        let reg = crate::monitor::opencode_observation::parse_registration(&bytes)?;
        (reg.pid == pid && reg.port == self.observer_port && reg.boot == self.boot).then_some(reg)
    }

    fn service_creation(&self) -> Option<u64> {
        self.service.verify(
            self.service.pid,
            FixtureProcessRole::Service,
            self.service.generation,
        )
    }

    fn observer_creation(&self, pid: u32, generation: std::num::NonZeroU64) -> Option<u64> {
        self.observer
            .verify(pid, FixtureProcessRole::Observer, generation)
    }
}

#[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
fn fixture_file_info(
    file: &std::fs::File,
    directory: bool,
) -> Option<windows::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, GetFileType, BY_HANDLE_FILE_INFORMATION,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_TYPE_DISK,
    };
    let handle = HANDLE(file.as_raw_handle());
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the caller retains the live file handle and info is writable.
    unsafe {
        if GetFileType(handle) != FILE_TYPE_DISK {
            return None;
        }
        GetFileInformationByHandle(handle, &mut info).ok()?;
    }
    (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
        && (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0) == directory
        && (directory || info.nNumberOfLinks == 1))
        .then_some(info)
}

#[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
fn fixture_open_child(
    parent: &std::fs::File,
    name: &str,
    directory: bool,
) -> Option<std::fs::File> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows::core::PWSTR;
    use windows::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows::Wdk::Storage::FileSystem::{
        NtCreateFile, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN,
        FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
    };
    use windows::Win32::Foundation::{HANDLE, OBJECT_ATTRIBUTE_FLAGS, UNICODE_STRING};
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_NORMAL, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FILE_TRAVERSE, SYNCHRONIZE,
    };
    use windows::Win32::System::IO::IO_STATUS_BLOCK;

    if name.is_empty()
        || name == "."
        || name == ".."
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return None;
    }
    let mut wide: Vec<u16> = name.encode_utf16().collect();
    let len = u16::try_from(wide.len().checked_mul(2)?).ok()?;
    let mut object_name = UNICODE_STRING {
        Length: len,
        MaximumLength: len,
        Buffer: PWSTR(wide.as_mut_ptr()),
    };
    let attrs = OBJECT_ATTRIBUTES {
        Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: HANDLE(parent.as_raw_handle()),
        ObjectName: &mut object_name,
        // OBJ_DONT_REPARSE (Windows OBJECT_ATTRIBUTES): fail on any encountered reparse.
        Attributes: OBJECT_ATTRIBUTE_FLAGS(0x0000_1000),
        ..Default::default()
    };
    let (kind, access, share) = if directory {
        (
            FILE_DIRECTORY_FILE,
            FILE_TRAVERSE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
        )
    } else {
        (FILE_NON_DIRECTORY_FILE, FILE_READ_DATA, FILE_SHARE_READ)
    };
    let mut result = HANDLE::default();
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: all pointers and the live parent handle outlive the synchronous open. No creation,
    // delete sharing or reparse traversal. Immediately wrap the owned result and verify its type.
    let rc = unsafe {
        NtCreateFile(
            &mut result,
            access | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            &attrs,
            &mut status,
            None,
            FILE_ATTRIBUTE_NORMAL,
            share,
            FILE_OPEN,
            kind | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            None,
            0,
        )
    };
    if !rc.is_ok() {
        return None;
    }
    let file = unsafe { std::fs::File::from_raw_handle(result.0) };
    fixture_file_info(&file, directory)?;
    Some(file)
}

#[cfg(test)]
#[path = "windows_target_tests.rs"]
mod windows_target_tests;
