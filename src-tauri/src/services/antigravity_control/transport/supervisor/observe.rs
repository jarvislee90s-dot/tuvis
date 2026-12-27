//! 备用方只读绑定同一内核进程对象。单次 PID 不可查、超时、管道断开均无权释放。
use super::*;
#[cfg(target_os = "macos")]
pub(super) struct Observer(File, bool);
#[cfg(windows)]
pub(super) struct Observer(std::os::windows::io::OwnedHandle, bool);
impl Observer {
    pub(super) fn new(pid: u32, born: u64) -> Option<Self> {
        if pid == 0 || born == 0 {
            return None;
        }
        #[cfg(target_os = "macos")]
        {
            use std::os::fd::{AsRawFd, FromRawFd};
            let before = view::process(pid)?;
            if before.born != born {
                return None;
            }
            // SAFETY: 新建独有队列，前后按出生和映像核实；不向被观察进程发送任何操作。
            unsafe {
                let fd = libc::kqueue();
                if fd < 0 {
                    return None;
                }
                let file = File::from_raw_fd(fd);
                if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
                    return None;
                }
                let event = libc::kevent {
                    ident: pid as _,
                    filter: libc::EVFILT_PROC,
                    flags: libc::EV_ADD | libc::EV_ONESHOT,
                    fflags: libc::NOTE_EXIT,
                    data: 0,
                    udata: std::ptr::null_mut(),
                };
                if libc::kevent(
                    file.as_raw_fd(),
                    &event,
                    1,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                ) != 0
                    || view::process(pid)? != before
                {
                    return None;
                }
                Some(Self(file, false))
            }
        }
        #[cfg(windows)]
        {
            let handle = view::pin_process(pid)?;
            (view::process_birth(&handle, pid) == Some(born)).then_some(Self(handle, false))
        }
    }
    pub(super) fn exited(&mut self) -> bool {
        if self.1 {
            return true;
        }
        #[cfg(target_os = "macos")]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: 单一注册、只接受 NOTE_EXIT，零等待读取。
            unsafe {
                let mut event: libc::kevent = std::mem::zeroed();
                let zero = libc::timespec {
                    tv_sec: 0,
                    tv_nsec: 0,
                };
                self.1 = libc::kevent(
                    self.0.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    &mut event,
                    1,
                    &zero,
                ) == 1
                    && event.flags & libc::EV_ERROR == 0
                    && event.filter == libc::EVFILT_PROC
                    && event.fflags & libc::NOTE_EXIT != 0;
            }
        }
        #[cfg(windows)]
        {
            use ::windows::Win32::{
                Foundation::{HANDLE, WAIT_OBJECT_0},
                System::Threading::WaitForSingleObject,
            };
            use std::os::windows::io::AsRawHandle;
            self.1 =
                unsafe { WaitForSingleObject(HANDLE(self.0.as_raw_handle()), 0) == WAIT_OBJECT_0 };
        }
        self.1
    }
}
pub(super) fn registration(pid: u32, born: u64) -> Option<launch::DeliveryGuard> {
    if born == 0 || view::process(pid)?.born != born {
        return None;
    }
    launch::spawn_delivery(|| Ok::<_, ()>(((), pid, Some(born))))
        .ok()
        .map(|(_, guard)| guard)
}
pub(super) fn finish(c: &Connection, lease: &Lease) {
    if let Ok(tx) = Transaction::new_unchecked(c, TransactionBehavior::Immediate) {
        if matches!(
            lease.complete(&tx, "exitObserved", None, None, false),
            Ok(true)
        ) {
            let _ = tx.commit();
        }
    }
}
pub(crate) fn restore_observer(lease: Lease, pid: Option<u32>, born: Option<u64>) {
    let known = pid.zip(born);
    let mut observation = known.and_then(|(p, b)| Observer::new(p, b));
    let mut guard = known.and_then(|(p, b)| registration(p, b));
    if observation.is_none() {
        log::warn!("Antigravity 临时客户端缺少独立退出证据，保留原代占位");
    }
    let _ = thread::Builder::new()
        .name("agy-recover-watch".into())
        .spawn(move || {
            let Some(c) = database() else { return };
            loop {
                match ledger::client::current(&c) {
                    Ok(Some((current, pid, born, safe)))
                        if current.generation == lease.generation =>
                    {
                        if safe && lease.reconcile_declined(&c).unwrap_or(false) {
                            break;
                        }
                        if let Some((p, b)) = pid.zip(born) {
                            if observation.is_none() {
                                observation = Observer::new(p, b);
                            }
                            if guard.is_none() {
                                guard = registration(p, b);
                            }
                            if observation.as_mut().is_some_and(Observer::exited) {
                                finish(&c, &lease);
                            }
                        }
                    }
                    Ok(_) => break,
                    Err(_) => {}
                }
                thread::sleep(Duration::from_millis(200));
            }
            drop(guard);
        });
}
