//! Windows 窗口的本机服务归属：仅用建立连接的反向元组定位服务候选。

use std::net::SocketAddr;

#[derive(Clone, Copy)]
struct Connection {
    local: SocketAddr,
    remote: SocketAddr,
    pid: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Peer {
    endpoint: SocketAddr,
    pid: u32,
}

fn select_established_peer(tui_pid: u32, rows: &[Connection]) -> Option<Peer> {
    let loopback = |addr: SocketAddr| addr.port() != 0 && addr.ip().is_loopback();
    let mut selected = None;
    for outgoing in rows.iter().filter(|row| {
        row.pid == tui_pid
            && loopback(row.local)
            && loopback(row.remote)
            && !rows.iter().any(|listen| {
                listen.pid == tui_pid
                    && listen.remote.port() == 0
                    && listen.local.port() == row.local.port()
                    && (listen.local.ip() == row.local.ip() || listen.local.ip().is_unspecified())
            })
    }) {
        for incoming in rows.iter().filter(|row| {
            row.pid != 0
                && row.pid != tui_pid
                && row.local == outgoing.remote
                && row.remote == outgoing.local
        }) {
            let peer = Peer {
                endpoint: incoming.local,
                pid: incoming.pid,
            };
            if selected.is_some_and(|previous| previous != peer) {
                return None;
            }
            selected = Some(peer);
        }
    }
    selected
}

#[path = "windows_tcp_table.rs"]
mod tcp_table;

pub(super) fn established_service_peer(tui_pid: u32) -> Option<(SocketAddr, u32)> {
    let peer = select_established_peer(tui_pid, &tcp_table::established_connections()?)?;
    Some((peer.endpoint, peer.pid))
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum CredentialSource {
    Registered,
    Explicit,
}

/// 启动形态由窗口参数确定，与凭据是否取自登记服务无关。
pub(super) fn windows_launch_form(
    actual: SocketAddr,
    explicit: Option<SocketAddr>,
) -> Option<&'static str> {
    match explicit {
        Some(endpoint) if endpoint == actual => Some(super::windows_admission::LAUNCH_EXPLICIT),
        Some(_) => None,
        None => Some(super::windows_admission::LAUNCH_MANAGED),
    }
}

pub(super) fn credential_source(
    actual: (SocketAddr, u32),
    registered: Option<(SocketAddr, u32)>,
    explicit: Option<SocketAddr>,
) -> Option<CredentialSource> {
    if explicit.is_some_and(|endpoint| endpoint != actual.0) {
        return None;
    }
    match registered {
        Some(identity) if identity == actual => Some(CredentialSource::Registered),
        // 登记端口相同但 PID 不符不是独立服务，而是未验证的换代。
        Some((endpoint, _)) if endpoint == actual.0 => None,
        _ if explicit.is_some() => Some(CredentialSource::Explicit),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct VerifiedPeer {
    pub(super) address: SocketAddr,
    pub(super) pid: u32,
    pub(super) creation: u64,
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
    use windows::Win32::Foundation::{CloseHandle, FILETIME};
    use windows::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let (mut creation, mut exit, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: after a successful open we own the handle and pass four writable FILETIMEs.
    let result = unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let result = GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user);
        let _ = CloseHandle(handle);
        result
    };
    result.ok()?;
    (exit.dwHighDateTime == 0 && exit.dwLowDateTime == 0)
        .then(|| (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime))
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
        use windows::Win32::Foundation::{FILETIME, HANDLE};
        use windows::Win32::System::Threading::{GetProcessId, GetProcessTimes};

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
        (creation != 0 && as_u64(exit) == 0).then_some(creation)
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
