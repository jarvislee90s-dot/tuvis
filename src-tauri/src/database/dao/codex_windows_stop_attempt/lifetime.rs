//! 重启后只允许证明原写进程已结束，不能复原其单次派发凭证。
//! 不把权限不足、OpenProcess 失败或 PID 不同于当前进程当作原进程已死。
use super::{Attempt, Dispatcher, Finished, Owner};
use windows::core::HRESULT;
use windows::Win32::{
    Foundation::{CloseHandle, ERROR_NO_MORE_FILES, FILETIME, HANDLE, WAIT_OBJECT_0},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        },
        Threading::{
            GetCurrentProcess, GetProcessTimes, OpenProcess, WaitForSingleObject,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        },
    },
};
struct Owned(HANDLE);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
fn creation(h: HANDLE) -> Option<u64> {
    let (mut c, mut e, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: h is an open process handle, all four FILETIME outputs live for the call.
    unsafe { GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u).ok()? };
    let id = (u64::from(c.dwHighDateTime) << 32) | u64::from(c.dwLowDateTime);
    (id != 0).then_some(id)
}
impl Dispatcher {
    pub(crate) fn for_current(permit_generation: u64) -> Option<Self> {
        // GetCurrentProcess returns a pseudo handle which must not be closed.
        let owner = Self {
            pid: std::process::id(),
            process_created: creation(unsafe { GetCurrentProcess() })?,
            boot_id: crate::remote::boot_id().to_owned(),
            permit_generation,
        };
        owner.valid().then_some(owner)
    }
    pub(crate) fn is_this_process(&self) -> bool {
        Self::for_current(self.permit_generation).as_ref() == Some(self)
    }
}
fn definitely_absent(pid: u32) -> bool {
    // SAFETY: snapshot handle remains owned throughout enumeration; only documented EOF
    // after a successful first entry proves absence. Unreadable enumeration is unknown.
    unsafe {
        let Ok(h) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return false;
        };
        let h = Owned(h);
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(h.0, &mut entry).is_err() {
            return false;
        }
        loop {
            if entry.th32ProcessID == pid {
                return false;
            }
            if let Err(e) = Process32NextW(h.0, &mut entry) {
                return e.code() == HRESULT::from_win32(ERROR_NO_MORE_FILES.0);
            }
        }
    }
}
impl Attempt {
    /// 在 DB/queue 锁外对原派发进程观测；同进程但 worker 挂住不能出具此证。
    pub(crate) fn prove_dispatcher_exited(&self) -> Option<Finished> {
        let d = &self.frozen.dispatcher;
        if self.dispatch_done || !d.valid() {
            return None;
        }
        // SAFETY: request only query/wait rights. A reused PID or signaled exact handle
        // cannot revert to the captured generation. Never open or kill a foreign writer.
        let gone = unsafe {
            match OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                d.pid,
            ) {
                Ok(h) => {
                    let h = Owned(h);
                    let c = creation(h.0)?;
                    c != d.process_created || WaitForSingleObject(h.0, 0) == WAIT_OBJECT_0
                }
                Err(_) => definitely_absent(d.pid),
            }
        };
        gone.then(|| Finished(Owner::from_record(self)))
    }
}
