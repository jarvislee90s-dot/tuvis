//! 只读 Win32 证据。句柄只在 MTA worker 内使用；不读标题/命令行，不提升权限。
use super::Denied;
use std::time::Instant;
use windows::core::{BOOL, PWSTR};
use windows::Win32::{
    Foundation::{CloseHandle, FILETIME, HANDLE, HWND, LPARAM, WAIT_TIMEOUT},
    Security::{
        GetTokenInformation, TokenSessionId, TokenStatistics, TOKEN_QUERY, TOKEN_STATISTICS,
    },
    Storage::Packaging::Appx::{GetPackageFamilyName, GetPackageFullName},
    System::{
        RemoteDesktop::{
            WTSActive, WTSFreeMemory, WTSQuerySessionInformationW, WTSSessionInfoEx, WTSINFOEXW,
            WTS_SESSIONSTATE_UNLOCK,
        },
        StationsAndDesktops::{
            CloseDesktop, GetProcessWindowStation, GetThreadDesktop, GetUserObjectInformationW,
            OpenInputDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, UOI_NAME,
        },
        Threading::{
            GetCurrentProcess, GetCurrentThreadId, GetProcessTimes, OpenProcess, OpenProcessToken,
            WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        },
    },
    UI::WindowsAndMessaging::{
        EnumWindows, GetAncestor, GetWindowThreadProcessId, IsWindowVisible, GA_ROOT,
    },
};
const FAMILY: &str = "OpenAI.Codex_2p2nqsd0c76g0";
struct Owned(HANDLE);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
fn logon(process: HANDLE) -> Option<(u32, u64)> {
    unsafe {
        let mut t = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut t).ok()?;
        let t = Owned(t);
        let mut bytes = 0;
        let mut s = 0u32;
        let mut v = TOKEN_STATISTICS::default();
        GetTokenInformation(
            t.0,
            TokenStatistics,
            Some((&mut v as *mut TOKEN_STATISTICS).cast()),
            std::mem::size_of_val(&v) as u32,
            &mut bytes,
        )
        .ok()?;
        GetTokenInformation(
            t.0,
            TokenSessionId,
            Some((&mut s as *mut u32).cast()),
            4,
            &mut bytes,
        )
        .ok()?;
        let luid = (u64::from(v.AuthenticationId.HighPart as u32) << 32)
            | u64::from(v.AuthenticationId.LowPart);
        (s != 0 && luid != 0).then_some((s, luid))
    }
}
fn object_is(handle: HANDLE, expected: &str) -> bool {
    let mut buf = [0u16; 256];
    let mut len = 0;
    if unsafe {
        GetUserObjectInformationW(
            handle,
            UOI_NAME,
            Some(buf.as_mut_ptr().cast()),
            512,
            Some(&mut len),
        )
    }
    .is_err()
    {
        return false;
    }
    let n = len as usize / 2;
    (1..=buf.len()).contains(&n)
        && len.is_multiple_of(2)
        && buf[n - 1] == 0
        && String::from_utf16_lossy(&buf[..n - 1]).eq_ignore_ascii_case(expected)
}
fn interactive(session: u32, tid: u32, hwnd: HWND) -> bool {
    struct Member {
        expected: HWND,
        seen: usize,
        found: bool,
    }
    unsafe extern "system" fn member(h: HWND, arg: LPARAM) -> BOOL {
        let state = &mut *(arg.0 as *mut Member);
        state.seen += 1;
        state.found = h == state.expected;
        (!state.found && state.seen < 2048).into()
    }
    unsafe {
        let mut buf = PWSTR::null();
        let mut n = 0;
        if WTSQuerySessionInformationW(None, session, WTSSessionInfoEx, &mut buf, &mut n).is_err()
            || buf.is_null()
        {
            return false;
        }
        let yes = if n as usize >= std::mem::size_of::<WTSINFOEXW>() {
            let i = &*buf.0.cast::<WTSINFOEXW>();
            i.Level == 1 && {
                let s = &i.Data.WTSInfoExLevel1;
                s.SessionId == session
                    && s.SessionState == WTSActive
                    && s.SessionFlags == WTS_SESSIONSTATE_UNLOCK as i32
            }
        } else {
            false
        };
        WTSFreeMemory(buf.0.cast());
        if !yes {
            return false;
        }
        let Ok(station) = GetProcessWindowStation() else {
            return false;
        };
        let Ok(worker) = GetThreadDesktop(GetCurrentThreadId()) else {
            return false;
        };
        let Ok(target) = GetThreadDesktop(tid) else {
            return false;
        };
        let Ok(input) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS)
        else {
            return false;
        };
        let normal = object_is(HANDLE(station.0), "WinSta0")
            && object_is(HANDLE(worker.0), "Default")
            && object_is(HANDLE(target.0), "Default")
            && object_is(HANDLE(input.0), "Default");
        // A desktop named Default in another window station is not sufficient.
        let mut m = Member {
            expected: hwnd,
            seen: 0,
            found: false,
        };
        if normal {
            let _ = windows::Win32::System::StationsAndDesktops::EnumDesktopWindows(
                Some(input),
                Some(member),
                LPARAM(&mut m as *mut Member as isize),
            );
        }
        let _ = CloseDesktop(input);
        normal && m.found
    }
}
#[derive(PartialEq, Eq, Clone)]
pub(super) struct Host {
    pub package: String,
    pub hwnd: usize,
    pub pid: u32,
    pub creation: u64,
    pub login: (u32, u64),
}
pub(super) fn host(hwnd: HWND) -> Result<Host, Denied> {
    unsafe {
        if hwnd.0.is_null()
            || GetAncestor(hwnd, GA_ROOT) != hwnd
            || !IsWindowVisible(hwnd).as_bool()
        {
            return Err(Denied::Target);
        }
        let mut pid = 0;
        let tid = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if tid == 0 || pid == 0 {
            return Err(Denied::Target);
        }
        let h = Owned(
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                pid,
            )
            .map_err(|_| Denied::Target)?,
        );
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        if !GetPackageFamilyName(h.0, &mut len, Some(PWSTR(buf.as_mut_ptr()))).is_ok()
            || unpack(&buf, len).as_deref() != Some(FAMILY)
        {
            return Err(Denied::Target);
        }
        len = buf.len() as u32;
        if !GetPackageFullName(h.0, &mut len, Some(PWSTR(buf.as_mut_ptr()))).is_ok() {
            return Err(Denied::Target);
        }
        let package = unpack(&buf, len).ok_or(Denied::Target)?;
        let (mut created, mut exit, mut kernel, mut user) = Default::default();
        GetProcessTimes(h.0, &mut created, &mut exit, &mut kernel, &mut user)
            .map_err(|_| Denied::Target)?;
        let FILETIME {
            dwLowDateTime: lo,
            dwHighDateTime: hi,
        } = created;
        let creation = (u64::from(hi) << 32) | u64::from(lo);
        let login = logon(h.0).ok_or(Denied::Target)?;
        if logon(GetCurrentProcess()) != Some(login) {
            return Err(Denied::Target);
        }
        if !interactive(login.0, tid, hwnd) {
            return Err(Denied::Locked);
        }
        let mut current = 0;
        if creation == 0
            || WaitForSingleObject(h.0, 0) != WAIT_TIMEOUT
            || GetWindowThreadProcessId(hwnd, Some(&mut current)) != tid
            || current != pid
        {
            return Err(Denied::Target);
        }
        Ok(Host {
            package,
            hwnd: hwnd.0 as usize,
            pid,
            creation,
            login,
        })
    }
}
/// Bounded complete enumeration for the *server-bound process generation*. Never
/// ignore an uninspectable/hidden owned HWND as if it did not load a thread; without
/// reviewed non-conversation exclusions the future profile must decline it.
pub(super) fn bound_process_windows(scope: &super::Scope, d: Instant) -> Result<Vec<Host>, Denied> {
    fn same_process(h: &Host, s: &super::Scope) -> bool {
        h.pid == s.pid && h.creation == s.creation && h.login == s.login && h.package == s.package
    }
    struct Scan<'a> {
        scope: &'a super::Scope,
        d: Instant,
        seen: usize,
        out: Vec<Host>,
        err: Option<Denied>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, arg: LPARAM) -> BOOL {
        let s = &mut *(arg.0 as *mut Scan<'_>);
        s.seen += 1;
        if s.seen > 2048 || Instant::now() >= s.d {
            s.err = Some(Denied::Incomplete);
            return false.into();
        }
        let mut pid = 0;
        if GetWindowThreadProcessId(hwnd, Some(&mut pid)) == 0 || pid == 0 {
            s.err = Some(Denied::Incomplete);
            return false.into();
        }
        if pid != s.scope.pid {
            return true.into();
        }
        if s.out.len() >= 16 {
            s.err = Some(Denied::Incomplete);
            return false.into();
        }
        match host(hwnd) {
            Ok(h) if same_process(&h, s.scope) => s.out.push(h),
            Ok(_) => {
                s.err = Some(Denied::Target);
                return false.into();
            }
            Err(e) => {
                s.err = Some(e);
                return false.into();
            }
        }
        true.into()
    }
    let primary = host(HWND(scope.hwnd as *mut _))?;
    if !same_process(&primary, scope) {
        return Err(Denied::Target);
    }
    let mut s = Scan {
        scope,
        d,
        seen: 0,
        out: Vec::new(),
        err: None,
    };
    let result = unsafe { EnumWindows(Some(cb), LPARAM(&mut s as *mut Scan<'_> as isize)) };
    if let Some(e) = s.err {
        return Err(e);
    }
    result.map_err(|_| Denied::Incomplete)?;
    if Instant::now() >= d {
        return Err(Denied::Timeout);
    }
    s.out.sort_by_key(|h| h.hwnd);
    if s.out.windows(2).any(|w| w[0].hwnd == w[1].hwnd)
        || !s.out.contains(&primary)
        || host(HWND(scope.hwnd as *mut _))? != primary
    {
        return Err(Denied::Target);
    }
    Ok(s.out)
}
fn unpack(buf: &[u16], len: u32) -> Option<String> {
    let v = buf.get(..len as usize)?.strip_suffix(&[0])?;
    String::from_utf16(v).ok()
}
pub(super) fn official_windows(d: Instant) -> Result<Vec<Host>, Denied> {
    struct Scan {
        d: Instant,
        windows: Vec<Host>,
        count: usize,
        err: Option<Denied>,
    }
    unsafe extern "system" fn callback(hwnd: HWND, arg: LPARAM) -> BOOL {
        let s = &mut *(arg.0 as *mut Scan);
        s.count += 1;
        if Instant::now() >= s.d || s.count > 2048 || s.windows.len() >= 16 {
            s.err = Some(Denied::Incomplete);
            return false.into();
        }
        match host(hwnd) {
            Ok(h) => s.windows.push(h),
            Err(Denied::Locked) => {
                s.err = Some(Denied::Locked);
                return false.into();
            }
            _ => {}
        }
        true.into()
    }
    let mut s = Scan {
        d,
        windows: Vec::new(),
        count: 0,
        err: None,
    };
    let r = unsafe { EnumWindows(Some(callback), LPARAM(&mut s as *mut Scan as isize)) };
    if let Some(e) = s.err {
        return Err(e);
    }
    r.map_err(|_| Denied::Incomplete)?;
    Ok(s.windows)
}
