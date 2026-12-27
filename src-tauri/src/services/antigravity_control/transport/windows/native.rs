//! 仅供已核准的临时端使用。外层负责核对固定程序与 cli_args，测试目标直接包含本层。
use super::{
    console::{Attributes, Console, StartupPipes},
    environment::{block, wide},
    reap::Stop,
    windows_argv,
};
use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    io,
    mem::size_of,
    os::windows::{
        ffi::OsStringExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    process::Command,
    time::Instant,
};
use windows::{
    core::{PCWSTR, PWSTR},
    Win32::{
        Foundation::{FILETIME, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
        System::{
            ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::*,
        },
    },
};

fn handle(h: &impl AsRawHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

fn birth(h: HANDLE) -> Option<u64> {
    let [mut c, mut e, mut k, mut u] = [FILETIME::default(); 4];
    // SAFETY: 调用方持有原句柄，四个输出指针有效。
    unsafe {
        GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u).ok()?;
    }
    let born = (u64::from(c.dwHighDateTime) << 32) | u64::from(c.dwLowDateTime);
    (born != 0).then_some(born)
}

fn exited(h: HANDLE) -> io::Result<bool> {
    // SAFETY: 调用方持有原句柄，非阻塞观察，不用退出码判断是否仍在运行。
    match unsafe { WaitForSingleObject(h, 0) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        _ => Err(io::Error::last_os_error()),
    }
}

fn working_set(h: HANDLE, born: u64) -> Option<u64> {
    if birth(h) != Some(born) || exited(h).ok()? {
        return None;
    }
    let mut info = PROCESS_MEMORY_COUNTERS::default();
    // SAFETY: 缓冲大小与结构体匹配，前后复核同一句柄的存活。
    unsafe {
        K32GetProcessMemoryInfo(h, &mut info, size_of::<PROCESS_MEMORY_COUNTERS>() as u32)
            .ok()
            .ok()?;
    }
    (!exited(h).ok()?).then_some(info.WorkingSetSize as u64)
}

pub(crate) fn working_set_for(pid: u32, born: u64) -> Option<u64> {
    if pid == 0 || born == 0 {
        return None;
    }
    // SAFETY: 新句柄仅用于复核精确出生与只读采样，从不参与终止。
    let process = unsafe {
        let h = OpenProcess(
            PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_SYNCHRONIZE,
            false,
            pid,
        )
        .ok()?;
        OwnedHandle::from_raw_handle(h.0)
    };
    working_set(handle(&process), born)
}

fn identity(file: &File) -> Option<(u32, u64)> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: 文件句柄在查询中保持打开。
    unsafe {
        GetFileInformationByHandle(handle(file), &mut info).ok()?;
    }
    let id = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    (id != 0 && info.dwVolumeSerialNumber != 0).then_some((info.dwVolumeSerialNumber, id))
}

fn same_image(process: HANDLE, expected: &File) -> bool {
    let mut buf = vec![0u16; 32768];
    let mut n = buf.len() as u32;
    // SAFETY: n 是可写 UTF-16 单元数，映像按原句柄查询。
    if unsafe {
        QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n)
    }
    .is_err()
    {
        return false;
    }
    let path = OsString::from_wide(&buf[..n as usize]);
    let Some(id) = identity(expected) else {
        return false;
    };
    File::open(path).ok().and_then(|f| identity(&f)) == Some(id)
}

pub(super) struct Prepared {
    program: Vec<u16>,
    argv: Vec<u16>,
    cwd: Vec<u16>,
    env: Vec<u16>,
    image: File,
    attrs: Attributes,
    pipes: StartupPipes,
    console: Console,
}
impl Prepared {
    pub(super) fn new(cmd: &Command) -> io::Result<Self> {
        let program = Path::new(cmd.get_program());
        let cwd = cmd.get_current_dir().ok_or(io::ErrorKind::InvalidInput)?;
        if !program.is_absolute() || !cwd.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| {
                a.to_str()
                    .map(str::to_owned)
                    .ok_or(io::ErrorKind::InvalidInput)
            })
            .collect::<Result<_, _>>()?;
        let argv = windows_argv::encode(program, &args)
            .filter(|v| v.len() <= 32767)
            .ok_or(io::ErrorKind::InvalidInput)?;
        let image = OpenOptions::new().read(true).share_mode(1).open(program)?;
        let mut program = wide(program.as_os_str())?;
        program.push(0);
        let mut cwd = wide(cwd.as_os_str())?;
        cwd.push(0);
        let env = block(cmd)?;
        let (console, pipes) = Console::new()?;
        let attrs = Attributes::new(&console)?;
        Ok(Self {
            program,
            argv,
            cwd,
            env,
            image,
            attrs,
            pipes,
            console,
        })
    }

    #[cfg(test)]
    pub(super) fn lifetimes(&self) -> (std::sync::Weak<()>, std::sync::Weak<()>) {
        (
            std::sync::Arc::downgrade(&self.pipes.lifetime),
            self.console.threads.clone(),
        )
    }

    // 仅替换测试预期的文件身份，实际程序、命令行和原生创建路径不变。
    #[cfg(all(test, feature = "agy-r6-harness"))]
    pub(super) fn expect_other_image(&mut self, other: File) {
        self.image = other;
    }

    pub(super) fn spawn(mut self) -> io::Result<Process> {
        let startup = self.attrs.startup();
        let mut info = PROCESS_INFORMATION::default();
        let started_at = Instant::now();
        // SAFETY: 程序、可写 argv、环境块和 cwd 均有结尾零；属性和终端贯穿整个调用。
        // 一旦创建成功，以下没有返回 Err 的路径，身份缺失仍交回原句柄和创建起点。
        let process = unsafe {
            let created = CreateProcessW(
                PCWSTR(self.program.as_ptr()),
                Some(PWSTR(self.argv.as_mut_ptr())),
                None,
                None,
                false,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                Some(self.env.as_ptr().cast()),
                PCWSTR(self.cwd.as_ptr()),
                &startup.StartupInfo,
                &mut info,
            );
            drop(self.pipes);
            created?;
            drop(OwnedHandle::from_raw_handle(info.hThread.0));
            OwnedHandle::from_raw_handle(info.hProcess.0)
        };
        let born = birth(handle(&process));
        let verified = same_image(handle(&process), &self.image);
        Ok(Process {
            process,
            pid: info.dwProcessId,
            started_at,
            born,
            verified,
            stop: Stop::default(),
            _console: self.console,
        })
    }
}

pub(super) struct Process {
    process: OwnedHandle,
    pub(super) pid: u32,
    pub(super) started_at: Instant,
    born: Option<u64>,
    verified: bool,
    stop: Stop,
    _console: Console,
}
impl Process {
    pub(super) fn born(&self) -> Option<u64> {
        self.born.filter(|_| self.verified)
    }
    pub(super) fn poll(&self) -> io::Result<bool> {
        exited(handle(&self.process))
    }
    pub(super) fn working_set(&self) -> Option<u64> {
        working_set(handle(&self.process), self.born()?)
    }
    pub(super) fn killed(&self) -> bool {
        self.stop.killed
    }
    pub(super) fn stop_once(&mut self) -> io::Result<()> {
        let h = handle(&self.process);
        let live = exited(h).map(|done| !done);
        if !super::reap::may_stop(self.born, birth(h), self.verified) {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        self.stop.step(live, self.started_at.elapsed(), || {
            // SAFETY: 唯一目标是 CreateProcessW 返回且精确出生仍匹配的原句柄。
            unsafe {
                TerminateProcess(h, 1)?;
            }
            Ok(())
        })
    }
}
