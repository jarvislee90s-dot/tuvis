//! 本机、当前用户 SID 限定的双向命名管道。进程及其主映像在握手至应答期间保持原句柄。
use super::{directory_key, Identity};
use std::{
    fs::File,
    mem::size_of,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
};
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows::{
    core::{PCWSTR, PWSTR},
    Win32::{
        Foundation::{LocalFree, FILETIME, HANDLE, HLOCAL, WAIT_TIMEOUT},
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                SDDL_REVISION_1,
            },
            GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
            TOKEN_USER,
        },
        Storage::FileSystem::{
            GetFileType, GetFinalPathNameByHandleW, FILE_SHARE_READ, FILE_TYPE_PIPE, VOLUME_NAME_NT,
        },
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Module32FirstW, MODULEENTRY32W, TH32CS_SNAPMODULE,
            },
            Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId},
            ProcessStatus::K32GetMappedFileNameW,
            Threading::{
                GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken,
                WaitForSingleObject, PROCESS_QUERY_INFORMATION, PROCESS_SYNCHRONIZE,
                PROCESS_VM_READ,
            },
        },
    },
};
pub(super) type Server = NamedPipeServer;
pub(super) type Client = NamedPipeClient;

fn sid(process: HANDLE) -> Option<String> {
    let mut token = HANDLE::default();
    // SAFETY: 成功才接管令牌；按实际字节数分配对齐缓冲，转换器分配的字符串由 LocalFree 释放。
    unsafe {
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        let _token = OwnedHandle::from_raw_handle(token.0);
        let mut size = 0;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut size);
        if !(size_of::<TOKEN_USER>() as u32..=65536).contains(&size) {
            return None;
        }
        let mut body = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
        GetTokenInformation(
            token,
            TokenUser,
            Some(body.as_mut_ptr().cast()),
            size,
            &mut size,
        )
        .ok()?;
        let user = &*body.as_ptr().cast::<TOKEN_USER>();
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text).ok()?;
        let result = text.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        result
    }
}
fn me() -> Option<String> {
    sid(unsafe { GetCurrentProcess() })
}
fn endpoint() -> Option<String> {
    Some(format!(r"\\.\pipe\tuvis-ag-{}-{}", me()?, directory_key()?))
}
fn create(first: bool) -> Option<Server> {
    let name = endpoint()?;
    let sid = me()?;
    let sddl: Vec<u16> = format!("O:{sid}D:P(D;;GA;;;NU)(A;;GA;;;{sid})")
        .encode_utf16()
        .chain([0])
        .collect();
    let mut raw = PSECURITY_DESCRIPTOR::default();
    // SAFETY: 创建完成前保持描述符及 SECURITY_ATTRIBUTES 有效，禁止远程与句柄继承。
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut raw,
            None,
        )
        .ok()?;
        let mut attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: raw.0,
            bInheritHandle: false.into(),
        };
        let pipe = ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(
                name,
                (&mut attrs as *mut SECURITY_ATTRIBUTES).cast(),
            )
            .ok();
        let _ = LocalFree(Some(HLOCAL(raw.0)));
        pipe
    }
}
pub(crate) struct Listener(Server);
impl Listener {
    pub(crate) fn bind() -> Option<Self> {
        Some(Self(create(true)?))
    }
    pub(super) async fn next(&mut self) -> Option<Server> {
        self.0.connect().await.ok()?;
        Some(std::mem::replace(&mut self.0, create(false)?))
    }
}
pub(super) async fn connect() -> Option<Client> {
    ClientOptions::new().open(endpoint()?).ok()
}
pub(super) fn client_pid(stream: &Server) -> Option<u32> {
    let mut pid = 0;
    unsafe { GetNamedPipeClientProcessId(HANDLE(stream.as_raw_handle()), &mut pid) }.ok()?;
    (pid != 0).then_some(pid)
}
pub(super) fn server_pid(stream: &impl AsRawHandle) -> Option<u32> {
    let mut pid = 0;
    unsafe { GetNamedPipeServerProcessId(HANDLE(stream.as_raw_handle()), &mut pid) }.ok()?;
    (pid != 0).then_some(pid)
}
pub(super) fn pipe_input() -> bool {
    unsafe { GetFileType(HANDLE(std::io::stdin().as_raw_handle())) == FILE_TYPE_PIPE }
}
pub(super) fn returns_to(helper: u32, source: u32) -> bool {
    // 只有 helper 持有本次标准输出；禁止桌面端借读对方私有内存查句柄表。
    helper != std::process::id() || server_pid(&std::io::stdout()) == Some(source)
}
pub(super) fn shell(path: &Path) -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetSystemDirectoryW(buf: *mut u16, len: u32) -> u32;
    }
    let mut buf = [0u16; 32768];
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    n > 0
        && n < buf.len()
        && String::from_utf16(&buf[..n])
            .ok()
            .and_then(|s| PathBuf::from(s).join("cmd.exe").canonicalize().ok())
            .is_some_and(|p| p == path)
}

pub(super) struct Pin {
    _process: OwnedHandle,
    _file: File,
    base: usize,
}
impl PartialEq for Pin {
    fn eq(&self, other: &Self) -> bool {
        self.base == other.base
    }
}
impl Eq for Pin {}
pub(super) fn identify(pid: u32) -> Option<Identity> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    if pid == 0 {
        return None;
    }
    // SAFETY: 两个原始句柄只在系统调用成功后接管，均在本次取证期间保持。
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_SYNCHRONIZE,
            false,
            pid,
        )
    }
    .ok()?;
    let process = unsafe { OwnedHandle::from_raw_handle(handle.0) };
    if sid(handle)? != me()? {
        return None;
    }
    let mut sys = System::new();
    let id = Pid::from_u32(pid);
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[id]),
        true,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::Always),
    );
    let p = sys.process(id)?;
    let exe = p.exe()?.canonicalize().ok()?;
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(&exe)
        .ok()?;
    let mut module = MODULEENTRY32W {
        dwSize: size_of::<MODULEENTRY32W>() as u32,
        ..Default::default()
    };
    let [mut c, mut e, mut k, mut u] = [FILETIME::default(); 4];
    let mut disk = vec![0u16; 32768];
    let mut mapped = vec![0u16; 32768];
    // SAFETY: 主映像快照提供基址，比较内核映射路径与禁删禁写文件的 NT 最终路径。
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, pid).ok()?;
        let _snap = OwnedHandle::from_raw_handle(snap.0);
        Module32FirstW(snap, &mut module).ok()?;
        if module.th32ProcessID != pid || module.modBaseAddr.is_null() {
            return None;
        }
        let n = GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut disk, VOLUME_NAME_NT)
            as usize;
        let m = K32GetMappedFileNameW(handle, module.modBaseAddr.cast(), &mut mapped) as usize;
        if n == 0 || n != m || n >= disk.len() || disk[..n] != mapped[..m] {
            return None;
        }
        GetProcessTimes(handle, &mut c, &mut e, &mut k, &mut u).ok()?;
        if WaitForSingleObject(handle, 0) != WAIT_TIMEOUT {
            return None;
        }
    }
    let born = (u64::from(c.dwHighDateTime) << 32) | u64::from(c.dwLowDateTime);
    (born != 0).then_some(Identity {
        pid,
        born,
        parent: p.parent()?.as_u32(),
        exe,
        stamp: Pin {
            _process: process,
            _file: file,
            base: module.modBaseAddr as usize,
        },
    })
}
pub(super) fn write_output(bytes: &[u8]) -> Option<()> {
    use windows::Win32::Storage::FileSystem::WriteFile;
    let mut n = 0;
    // SAFETY: 本进程同步标准输出管道，写入长度取自活切片，不保留异步引用。
    unsafe {
        WriteFile(
            HANDLE(std::io::stdout().as_raw_handle()),
            Some(bytes),
            Some(&mut n),
            None,
        )
    }
    .ok()?;
    (n as usize == bytes.len()).then_some(())
}
