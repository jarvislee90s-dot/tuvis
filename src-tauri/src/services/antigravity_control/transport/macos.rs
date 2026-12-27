use std::{
    fs::File,
    io::{self, Read},
    os::unix::{io::FromRawFd, process::CommandExt},
    process::{Child, Command},
    time::{Duration, Instant},
};

pub(super) struct Prepared {
    master: File,
    cmd: Command,
}
pub(super) struct Client {
    started_at: Instant,
    stop_requested: bool,
    verified_image: Option<(
        std::path::PathBuf,
        crate::services::antigravity_quota::ProgramStamp,
    )>,
    master: Option<File>,
    child: Child,
    owned: Option<super::ProcessKey>,
    registration: Option<crate::adapter::antigravity::launch::DeliveryGuard>,
    permit: Option<super::Permit>,
    confirmed_exit: std::sync::Arc<std::sync::Mutex<Option<std::time::Instant>>>,
    forced: std::sync::Arc<std::sync::atomic::AtomicBool>,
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
    #[cfg(test)]
    pub(super) fn register(
        &mut self,
        guard: crate::adapter::antigravity::launch::DeliveryGuard,
        born: Option<u64>,
        permit: super::Permit,
    ) {
        self.owned = born.map(|born| super::ProcessKey {
            pid: self.pid(),
            born,
        });
        self.registration = Some(guard);
        self.permit = Some(permit);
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
    pub(super) fn poll(&mut self) -> io::Result<bool> {
        #[cfg(test)]
        if let Some(f) = self.faults.as_mut().filter(|f| f.wait) {
            f.wait = false;
            f.pause("wait");
            return Err(io::ErrorKind::Interrupted.into());
        }
        let exited = match self.child.try_wait() {
            Ok(Some(_)) => {
                if let Ok(mut slot) = self.confirmed_exit.lock() {
                    if slot.is_none() {
                        *slot = Some(std::time::Instant::now());
                    }
                }
                true
            }
            Ok(None) => false,
            Err(e) if e.raw_os_error() == Some(libc::ECHILD) => {
                // R5 C1：ECHILD 表示失去等待归属，不是退出证据；不得据此记录已退出。
                return Err(e);
            }
            Err(e) => return Err(e),
        };
        if exited {
            if let Some(guard) = self.registration.as_mut() {
                let _ = guard.poll_child(&mut self.child);
            }
            return Ok(true);
        }
        // 仍在运行：通过登记守卫核对/迁移 PID 出生登记。
        if let Some(guard) = self.registration.as_mut() {
            guard.poll_child(&mut self.child)?;
        }
        Ok(false)
    }
    fn terminate(&mut self) -> io::Result<()> {
        #[cfg(test)]
        if let Some(f) = self.faults.take() {
            f.pause("kill");
            return Err(io::ErrorKind::WouldBlock.into());
        }
        if let Some(owned) = self.owned {
            let current = super::view::process(self.pid()).ok_or(io::ErrorKind::WouldBlock)?;
            if let Some((path, stamp)) = &self.verified_image {
                if current.exe != *path
                    || !crate::services::antigravity_quota::VerifiedCli::pin(path.clone())
                        .is_ok_and(|cli| cli.stamp == *stamp)
                {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
            }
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
        self.stop_requested = true;
        let result = self.child.kill();
        if result.is_ok() {
            self.forced
                .store(true, std::sync::atomic::Ordering::Release);
        }
        result
    }

    #[cfg(test)]
    pub(super) fn spawn(cmd: Command) -> io::Result<Self> {
        Prepared::new(cmd)?.spawn()
    }
    pub(super) fn started_at(&self) -> Instant {
        self.started_at
    }
    pub(super) fn verified_birth(&mut self, cli: &super::VerifiedCli) -> Option<u64> {
        let process = super::view::process(self.pid())?;
        if process.exe != cli.path || !cli.still_current() {
            return None;
        }
        self.verified_image = Some((cli.path.clone(), cli.stamp));
        Some(process.born)
    }
    pub(super) fn stop_once(&mut self) -> io::Result<()> {
        if self.stop_requested
            || self.started_at.elapsed() >= Duration::from_secs(30)
            || self.poll()?
        {
            return Ok(());
        }
        self.terminate()
    }
    pub(super) fn bind_birth(&mut self, born: Option<u64>) {
        self.owned = born.map(|born| super::ProcessKey {
            pid: self.pid(),
            born,
        });
    }
}
impl Prepared {
    pub(super) fn new(mut cmd: Command) -> io::Result<Self> {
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
        Ok(Self { master, cmd })
    }
    pub(super) fn spawn(self) -> io::Result<Client> {
        let Self { master, mut cmd } = self;
        let started_at = Instant::now();
        Ok(Client {
            master: Some(master),
            started_at,
            stop_requested: false,
            verified_image: None,
            child: cmd.spawn()?,
            registration: None,
            permit: None,
            owned: None,
            confirmed_exit: std::sync::Arc::new(std::sync::Mutex::new(None)),
            forced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            #[cfg(test)]
            faults: None,
        })
    }
}
impl Client {
    pub(super) fn pid(&self) -> u32 {
        self.child.id()
    }
    /// 由原始子进程句柄确认已退出（try_wait 成功返回状态），不依赖 PTY EOF/读错误。
    /// 直接使用 Child::try_wait，不把登记清理的 ECHILD 折叠当作已取得退出状态。
    #[cfg(test)]
    pub(super) fn confirmed_arc(
        &self,
    ) -> std::sync::Arc<std::sync::Mutex<Option<std::time::Instant>>> {
        self.confirmed_exit.clone()
    }

    pub(super) fn confirmed_exit(&self) -> Option<std::time::Instant> {
        self.confirmed_exit.lock().ok().and_then(|g| *g)
    }
    pub(super) fn forced_arc(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        self.forced.clone()
    }

    #[cfg(test)]
    pub(super) fn has_exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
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
        let deadline = self.started_at
            + if cfg!(test) {
                Duration::from_millis(120)
            } else {
                Duration::from_secs(4)
            };
        let mut signalled = self.stop_requested;
        // 仅在后台等待。每次发信号前先由原始 Child 确认仍未退出。
        // ECHILD/失去等待归属：保留登记与 Permit 交由后台按精确出生核实，绝不提前归还许可。
        loop {
            match self.poll() {
                Ok(true) => return,
                Err(e) if e.raw_os_error() == Some(libc::ECHILD) => {
                    self.park_orphan();
                    return;
                }
                Ok(false) if !signalled && Instant::now() >= deadline => {
                    let _ = self.stop_once();
                    signalled = self.stop_requested;
                }
                _ => (),
            }
            if Instant::now() >= self.started_at + Duration::from_secs(30) {
                // 主动终止后长时间仍未取得退出结论：交由后台精确核实，不无限持有线程。
                self.park_orphan();
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Client {
    fn park_orphan(&mut self) {
        let permit = self.permit.take();
        let registration = self.registration.take();
        let pid = self.child.id();
        let born = self.owned.map(|k| k.born).unwrap_or(0);
        if let Some(permit) = permit {
            super::park_lost_ownership(permit, registration, pid, born);
        }
    }
}
