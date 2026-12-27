//! 本次官方临时端独占一个 ConPTY 和一个原始进程句柄。无输入接口。
#[path = "windows/console.rs"]
mod console;
#[path = "windows/environment.rs"]
mod environment;
#[path = "windows/native.rs"]
mod native;
#[path = "windows/reap.rs"]
mod reap;
use super::windows_argv;
pub(crate) use native::working_set_for;
use std::{
    io,
    path::Path,
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

type VerdictArc = Arc<Mutex<Option<(Instant, bool)>>>;
type Confirmed = Arc<Mutex<Option<Instant>>>;

struct Ownership {
    process: native::Process,
    registration: Option<crate::adapter::antigravity::launch::DeliveryGuard>,
    permit: Option<super::Permit>,
    confirmed: Confirmed,
    forced: Arc<AtomicBool>,
    verdict: VerdictArc,
    #[cfg(test)]
    observed: Option<mpsc::Sender<()>>,
}

impl Ownership {
    fn poll(&self) -> io::Result<bool> {
        if !self.process.poll()? {
            return Ok(false);
        }
        self.confirmed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(Instant::now);
        Ok(true)
    }

    fn stop_once(&mut self) -> io::Result<()> {
        self.process.stop_once()?;
        self.forced.store(self.process.killed(), Ordering::Release);
        Ok(())
    }

    fn finish(mut self) {
        let at = *self.confirmed.lock().unwrap_or_else(|e| e.into_inner());
        let at = at.expect("original process exit confirmed");
        drop(self.registration.take());
        drop(self.permit.take());
        self.verdict
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert((at, !self.process.killed()));
    }
}

pub(super) struct Prepared {
    native: native::Prepared,
    fallback: mpsc::Sender<Ownership>,
}

impl Prepared {
    pub(super) fn new(cmd: Command) -> io::Result<Self> {
        // 固定路径由上层 VerifiedCli 持有并在创建前复检。此处不执行其他程序或参数形态。
        let program = Path::new(cmd.get_program());
        let args: Vec<_> = cmd.get_args().collect();
        let valid = matches!(args.as_slice(),[_,_,root,prompt] if root.to_str().zip(prompt.to_str())
            .and_then(|(root,prompt)|super::cli_args(root,prompt.strip_prefix("--prompt-interactive=")?))
            .is_some_and(|expected|args.iter().copied().eq(expected.iter().map(std::ffi::OsStr::new))));
        if !valid
            || !program
                .file_name()
                .is_some_and(|s| s.eq_ignore_ascii_case("agy.exe"))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Self::from_native(native::Prepared::new(&cmd)?)
    }

    // 仅测试构建可走本测试映像，不允许借夹具启动其它程序。
    #[cfg(all(test, debug_assertions, feature = "agy-r6-harness"))]
    pub(super) fn fixture(cmd: &Command, other: Option<std::fs::File>) -> io::Result<Self> {
        if Path::new(cmd.get_program()) != std::env::current_exe()? {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut native = native::Prepared::new(cmd)?;
        if let Some(file) = other {
            native.expect_other_image(file);
        }
        Self::from_native(native)
    }

    fn from_native(native: native::Prepared) -> io::Result<Self> {
        // 先保证意外析构也有人持有原句柄。每次创建专用，准备取消或确认退出即结束。
        let (fallback, rx) = mpsc::channel::<Ownership>();
        thread::Builder::new()
            .name("agy-exit".into())
            .spawn(move || {
                let Ok(mut owned) = rx.recv() else {
                    return;
                };
                let _ = owned.stop_once();
                #[cfg(test)]
                if let Some(signal) = owned.observed.take() {
                    let _ = signal.send(());
                }
                while !matches!(owned.poll(), Ok(true)) {
                    // 到期只读观察，不再延长主动回收预算，也不把失权当退出。
                    let late = owned.process.started_at.elapsed() >= Duration::from_secs(30);
                    thread::sleep(Duration::from_millis(if late { 1000 } else { 20 }));
                }
                owned.finish();
            })?;
        Ok(Self { native, fallback })
    }
    pub(super) fn spawn(self) -> io::Result<Client> {
        let process = self.native.spawn()?;
        Ok(Client {
            owned: Some(Ownership {
                process,
                registration: None,
                permit: None,
                confirmed: Default::default(),
                forced: Default::default(),
                verdict: Default::default(),
                #[cfg(test)]
                observed: None,
            }),
            fallback: self.fallback,
        })
    }
}

pub(super) struct Client {
    owned: Option<Ownership>,
    fallback: mpsc::Sender<Ownership>,
}
impl Client {
    fn owned(&self) -> &Ownership {
        self.owned.as_ref().expect("owned until drop")
    }
    fn owned_mut(&mut self) -> &mut Ownership {
        self.owned.as_mut().expect("owned until drop")
    }
    pub(super) fn spawn(cmd: Command) -> io::Result<Self> {
        Prepared::new(cmd)?.spawn()
    }
    pub(super) fn pid(&self) -> u32 {
        self.owned().process.pid
    }
    pub(super) fn born(&self) -> Option<u64> {
        self.owned().process.born()
    }
    pub(super) fn started_at(&self) -> Instant {
        self.owned().process.started_at
    }
    pub(super) fn working_set(&self) -> Option<u64> {
        self.owned().process.working_set()
    }
    pub(super) fn poll(&self) -> io::Result<bool> {
        self.owned().poll()
    }
    pub(super) fn stop_once(&mut self) -> io::Result<()> {
        self.owned_mut().stop_once()
    }
    pub(super) fn register(
        &mut self,
        guard: crate::adapter::antigravity::launch::DeliveryGuard,
        _born: Option<u64>,
        permit: super::Permit,
    ) {
        let owned = self.owned_mut();
        owned.registration = Some(guard);
        owned.permit = Some(permit);
    }
    #[cfg(test)]
    pub(super) fn observe_handoff(&mut self) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::channel();
        self.owned_mut().observed = Some(tx);
        rx
    }
    pub(super) fn confirmed_arc(&self) -> Confirmed {
        self.owned().confirmed.clone()
    }
    pub(super) fn forced_arc(&self) -> Arc<AtomicBool> {
        self.owned().forced.clone()
    }
    pub(super) fn bind_verdict(&mut self, verdict: VerdictArc) {
        self.owned_mut().verdict = verdict;
    }
    pub(super) fn has_exited(&self) -> bool {
        matches!(self.poll(), Ok(true))
    }
    pub(super) fn pump(&self) -> bool {
        !self.has_exited()
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        let Some(owned) = self.owned.take() else {
            return;
        };
        if matches!(owned.poll(), Ok(true)) {
            owned.finish();
        } else if let Err(err) = self.fallback.send(owned) {
            // 监督线程意外消失，无法证明退出时保留全部归属。
            std::mem::forget(err.0);
        }
    }
}
