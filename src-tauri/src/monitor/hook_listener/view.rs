//! helper 与桌面共享原始创建时刻。秒级值只用于对齐已有 P2 卡片。
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub fn view_slot(pid: u32, born: u64) -> Option<String> {
    (pid != 0 && born != 0).then(|| format!("ag-view-{pid}-{born}.json"))
}

pub fn seconds(raw: u64) -> u64 {
    #[cfg(windows)]
    {
        (raw / 10_000_000).saturating_sub(11_644_473_600)
    }
    #[cfg(not(windows))]
    {
        raw / 1_000_000
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Process {
    pub pid: u32,
    pub born: u64,
    pub exe: PathBuf,
    parent: u32,
}

#[cfg(target_os = "macos")]
pub fn process(pid: u32) -> Option<Process> {
    use std::os::unix::ffi::OsStrExt;
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info) as i32;
    let mut path = [0u8; 4096];
    // SAFETY: 两次系统调用均传入对应可写缓冲区及真实容量。
    let got = unsafe {
        libc::proc_pidinfo(
            pid.try_into().ok()?,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    if got != size || info.pbi_pid != pid || info.pbi_start_tvsec == 0 {
        return None;
    }
    let len =
        unsafe { libc::proc_pidpath(pid as i32, path.as_mut_ptr().cast(), path.len() as u32) };
    if len <= 0 {
        return None;
    }
    Some(Process {
        pid,
        born: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
        parent: info.pbi_ppid,
        exe: PathBuf::from(std::ffi::OsStr::from_bytes(&path[..len as usize])),
    })
}

#[cfg(windows)]
pub(crate) fn pin_process(pid: u32) -> Option<std::os::windows::io::OwnedHandle> {
    try_pin_process(pid).ok()
}

#[cfg(windows)]
pub(crate) fn try_pin_process(
    pid: u32,
) -> windows::core::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    };
    // SAFETY: 仅接管 OpenProcess 成功返回的句柄，交由 OwnedHandle 唯一释放。
    unsafe {
        let h = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            pid,
        )?;
        Ok(OwnedHandle::from_raw_handle(h.0))
    }
}

#[cfg(windows)]
pub(crate) fn process_birth(handle: &std::os::windows::io::OwnedHandle, pid: u32) -> Option<u64> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{
        Foundation::{FILETIME, HANDLE, WAIT_TIMEOUT},
        System::Threading::{GetProcessId, GetProcessTimes, WaitForSingleObject},
    };
    let h = HANDLE(handle.as_raw_handle());
    let [mut c, mut e, mut k, mut u] = [FILETIME::default(); 4];
    // SAFETY: 调用期间持有原进程句柄，四项输出均为可写 FILETIME。
    // 运行期间退出时间未定义，只有零等待明确超时才表示该进程仍在场。
    unsafe {
        if pid == 0 || GetProcessId(h) != pid {
            return None;
        }
        GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u).ok()?;
        let born = (u64::from(c.dwHighDateTime) << 32) | u64::from(c.dwLowDateTime);
        live_birth(born, WaitForSingleObject(h, 0) == WAIT_TIMEOUT)
    }
}

#[cfg(windows)]
pub fn process(pid: u32) -> Option<Process> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let handle = pin_process(pid)?;
    let mut sys = System::new();
    let id = Pid::from_u32(pid);
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[id]),
        true,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::Always),
    );
    let p = sys.process(id)?;
    let born = process_birth(&handle, pid)?;
    Some(Process {
        pid,
        born,
        exe: p.exe()?.into(),
        parent: p.parent()?.as_u32(),
    })
}
#[cfg(not(any(target_os = "macos", windows)))]
pub fn process(_: u32) -> Option<Process> {
    None
}

fn origin(pid: u32, lookup: impl Fn(u32) -> Option<Process>) -> Option<(Process, u64)> {
    let first = lookup(pid)?;
    let order = first.born;
    let mut chain = vec![first];
    for _ in 0..5 {
        let child = chain.last()?;
        let next = lookup(child.parent)?;
        if next.born >= child.born || next.pid != child.parent {
            return None;
        }
        match next
            .exe
            .file_name()?
            .to_str()?
            .to_ascii_lowercase()
            .as_str()
        {
            "agy" | "agy.exe" => {
                if lookup(next.pid)? != next
                    || chain.iter().any(|p| lookup(p.pid).as_ref() != Some(p))
                {
                    return None;
                }
                return Some((next, order));
            }
            "sh" | "bash" | "zsh" | "dash" | "cmd.exe" | "powershell.exe" | "pwsh.exe" => {
                chain.push(next)
            }
            _ => return None,
        }
    }
    None
}

pub(crate) fn open_regular(path: &Path, create: bool) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(create).create(create);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(file)
}

pub fn read(path: &Path) -> Option<Value> {
    if path.with_extension("blocked").try_exists().ok()? {
        return None;
    }
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > 4096 {
        return None;
    }
    serde_json::from_reader(open_regular(path, false).ok()?.take(4097)).ok()
}

pub fn publish(
    dir: &Path,
    pid: u32,
    born: u64,
    order: u64,
    sl: Option<&super::ParsedStatusLine>,
    ts: i64,
) -> io::Result<()> {
    let Some(name) = view_slot(pid, born) else {
        return Ok(());
    };
    if order <= born {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    let dst = dir.join(name);
    let result = (|| -> io::Result<()> {
        let lock = open_regular(&dst.with_extension("lock"), true)?;
        let start = std::time::Instant::now();
        loop {
            match fs2::FileExt::try_lock_exclusive(&lock) {
                Ok(()) => break,
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        && start.elapsed() < std::time::Duration::from_millis(75) =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(2))
                }
                Err(e) => return Err(e),
            }
        }
        // 等锁期间旧代可能已被回收，不能在脱离目录的锁上发布。
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if lock.metadata()?.nlink() == 0 {
                return Err(io::ErrorKind::NotFound.into());
            }
        }
        #[cfg(windows)]
        if !dst.with_extension("lock").try_exists()? {
            return Err(io::ErrorKind::NotFound.into());
        }
        let previous = if dst.try_exists()? {
            read(&dst)
                .filter(|v| v["pid"] == pid && v["born"] == born)
                .and_then(|v| v["order"].as_u64())
                .ok_or(io::ErrorKind::InvalidData)?
        } else {
            0
        };
        if previous > order {
            return Ok(());
        }
        // 同序无法判先后，保留失效水位，禁止迟到帧恢复旧目标。
        let frame = sl.filter(|_| previous < order).map(|sl| {
            let mut frame: Value =
                serde_json::from_str(&super::statusline_body(sl, ts)).unwrap_or(Value::Null);
            frame["generationTs"] = json!(seconds(born));
            frame
        });
        let tmp = dir.join(format!(".ag-view-{}-{order}.tmp", std::process::id()));
        let mut f = fs::File::create_new(&tmp)?;
        let result = (|| {
            f.write_all(
                json!({"pid":pid,"born":born,"order":order,"frame":frame})
                    .to_string()
                    .as_bytes(),
            )?;
            drop(f);
            fs::rename(&tmp, &dst)
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    })();
    if result.is_err() {
        // 争用超时或发布失败时，本代静默降为 P2，不能复用不确定的旧目标。
        let _ = fs::File::create_new(dst.with_extension("blocked"));
    }
    result
}

pub fn observe(dir: &Path, input: &str, sl: Option<&super::ParsedStatusLine>, ts: i64) {
    observe_with(dir, input, sl, ts, std::process::id(), process)
}

fn observe_with(
    dir: &Path,
    input: &str,
    sl: Option<&super::ParsedStatusLine>,
    ts: i64,
    pid: u32,
    lookup: impl Fn(u32) -> Option<Process>,
) {
    let Ok(v) = serde_json::from_str::<Value>(input) else {
        return;
    };
    if ["hook_event_name", "hookEventName", "event", "eventName"]
        .iter()
        .any(|k| v.get(k).is_some())
    {
        return;
    }
    // 明确携带会话标识但缺状态的非 Hook 输入也要写失效水位，不能沿用旧目标。
    if sl.is_none()
        && ![
            "conversation_id",
            "conversationId",
            "agent_state",
            "agentState",
            "status",
            "cycle_mode",
            "cycleMode",
            "task_count",
            "taskCount",
            "subagents",
            "artifact_count",
            "artifactCount",
            "tool_confirmation_pending",
            "toolConfirmationPending",
        ]
        .iter()
        .any(|k| v.get(k).is_some())
    {
        return;
    }
    if let Some((p, order)) = origin(pid, lookup) {
        let _ = publish(dir, p.pid, p.born, order, sl, ts);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn agy_p4_t04_parent_chain_is_rechecked() {
        let lookup = |pid| {
            let (parent, name) = match pid {
                3 => (2, "listener"),
                2 => (1, "sh"),
                1 => (0, "agy"),
                _ => return None,
            };
            Some(Process {
                pid,
                born: pid as u64,
                exe: name.into(),
                parent,
            })
        };
        assert_eq!(origin(3, lookup).unwrap().0.pid, 1);
        assert!(origin(3, |_| None).is_none());
        let called = std::cell::Cell::new(false);
        assert!(origin(3, |pid| {
            let mut p = lookup(pid)?;
            if pid == 2 && called.replace(true) {
                p.parent = 4;
            }
            Some(p)
        })
        .is_none());
        assert!(origin(3, |pid| {
            let mut p = lookup(pid)?;
            if pid == 2 {
                p.born = 4;
            }
            Some(p)
        })
        .is_none());
    }
}

#[cfg(test)]
pub(crate) fn observe_fixture(dir: &Path, input: &str, born: u64, seq: u64) {
    let sl = super::parse_statusline_stdin(input);
    observe_with(dir, input, sl.as_ref(), 11, 13, |pid| match pid {
        13 => Some(Process {
            pid,
            born: born + seq,
            exe: "listener".into(),
            parent: 12,
        }),
        12 => Some(Process {
            pid,
            born,
            exe: "agy".into(),
            parent: 1,
        }),
        _ => None,
    });
}

#[test]
fn agy_p4_t06_wait_result() {
    assert_eq!(live_birth(123, true), Some(123));
    assert_eq!(live_birth(123, false), None);
    assert_eq!(live_birth(0, true), None);
}

#[cfg(any(windows, test))]
fn live_birth(born: u64, wait_timed_out: bool) -> Option<u64> {
    (born != 0 && wait_timed_out).then_some(born)
}
