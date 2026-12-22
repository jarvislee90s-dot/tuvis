use std::{
    fs::File,
    io::{self, Read},
    os::unix::{io::FromRawFd, process::CommandExt},
    process::{Child, Command},
    time::{Duration, Instant},
};

pub(super) struct Client {
    master: Option<File>,
    child: Child,
    owned: Option<super::ProcessKey>,
    registration: Option<crate::adapter::antigravity::launch::DeliveryGuard>,
    #[cfg(test)]
    faults: Option<Faults>,
}

#[cfg(test)]
struct Faults {
    events: std::sync::mpsc::Sender<&'static str>,
    steps: std::sync::mpsc::Receiver<()>,
    wait: bool,
}
#[cfg(test)]
impl Faults {
    fn pause(&self, event: &'static str) {
        let _ = self.events.send(event);
        let _ = self.steps.recv_timeout(Duration::from_secs(3));
    }
}

impl Client {
    pub(super) fn register(
        &mut self,
        guard: crate::adapter::antigravity::launch::DeliveryGuard,
        born: Option<u64>,
    ) {
        self.owned = born.map(|born| super::ProcessKey {
            pid: self.pid(),
            born,
        });
        self.registration = Some(guard)
    }
    #[cfg(test)]
    pub(super) fn fixture_state(&mut self) -> &'static str {
        match self.child.try_wait() {
            Ok(None) => "running",
            Ok(Some(status)) => match status.code() {
                Some(0) => "exited-success",
                Some(73) => "exited-write-failed",
                Some(_) => "exited-error",
                None => "exited-signal",
            },
            Err(_) => "unknown",
        }
    }

    #[cfg(test)]
    pub(super) fn fail_once(
        &mut self,
        events: std::sync::mpsc::Sender<&'static str>,
        steps: std::sync::mpsc::Receiver<()>,
    ) {
        self.faults = Some(Faults {
            events,
            steps,
            wait: true,
        });
    }
    fn poll(&mut self) -> io::Result<bool> {
        #[cfg(test)]
        if let Some(f) = self.faults.as_mut().filter(|f| f.wait) {
            f.wait = false;
            f.pause("wait");
            return Err(io::ErrorKind::Interrupted.into());
        }
        match &mut self.registration {
            Some(guard) => guard.poll_child(&mut self.child),
            None => self.child.try_wait().map(|s| s.is_some()),
        }
    }
    fn terminate(&mut self) -> io::Result<()> {
        #[cfg(test)]
        if let Some(f) = self.faults.take() {
            f.pause("kill");
            return Err(io::ErrorKind::WouldBlock.into());
        }
        if let Some(owned) = self.owned {
            let current = super::view::process(self.pid()).ok_or(io::ErrorKind::WouldBlock)?;
            if !super::may_reap(
                Some(owned),
                super::ProcessKey {
                    pid: self.pid(),
                    born: current.born,
                },
                false,
            ) {
                return Err(io::ErrorKind::WouldBlock.into());
            }
        }
        // 缺出生值时仅凭刚刚 try_wait 确认仍在且独占的原始 Child 回收。
        // 不从进程表恢复任何对象，ECHILD 在上层直接终止回收。
        self.child.kill()
    }

    pub(super) fn spawn(mut cmd: Command) -> io::Result<Self> {
        let (mut master, mut slave) = (-1, -1);
        // SAFETY: openpty 成功才接管两个全新描述符，不申请设备名称。
        let (master, slave) = unsafe {
            if libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ) != 0
            {
                return Err(io::Error::last_os_error());
            }
            let files = (File::from_raw_fd(master), File::from_raw_fd(slave));
            if libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC) < 0
                || libc::fcntl(slave, libc::F_SETFD, libc::FD_CLOEXEC) < 0
                || libc::fcntl(master, libc::F_SETFL, libc::O_NONBLOCK) < 0
            {
                return Err(io::Error::last_os_error());
            }
            files
        };
        cmd.stdin(slave.try_clone()?)
            .stdout(slave.try_clone()?)
            .stderr(slave);
        // SAFETY: fork 后仅建立独立会话并绑定本次从端，不访问父进程状态。
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY.into(), 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(Self {
            master: Some(master),
            child: cmd.spawn()?,
            registration: None,
            owned: None,
            #[cfg(test)]
            faults: None,
        })
    }
    pub(super) fn pid(&self) -> u32 {
        self.child.id()
    }
    pub(super) fn pump(&mut self) -> bool {
        if !matches!(self.poll(), Ok(false)) {
            return false;
        }
        let mut buf = [0u8; 8192];
        // 每批有上限，持续输出时仍能及时处理取消。
        for _ in 0..32 {
            match self.master.as_mut().unwrap().read(&mut buf) {
                Ok(0) => return false,
                Ok(_) => (),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    break
                }
                Err(_) => return false,
            }
        }
        true
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        drop(self.master.take());
        let deadline = Instant::now()
            + if cfg!(test) {
                Duration::from_millis(120)
            } else {
                Duration::from_secs(4)
            };
        let mut signalled = false;
        // 仅在后台等待。每次发信号前先由原始 Child 确认仍未退出。
        // ECHILD 表示已失去归属，其余等待异常只重试，不据错误猜测 PID。
        loop {
            match self.poll() {
                Ok(true) => return,
                Err(e) if e.raw_os_error() == Some(libc::ECHILD) => return,
                Ok(false) if !signalled && Instant::now() >= deadline => {
                    signalled = self.terminate().is_ok();
                }
                _ => (),
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
