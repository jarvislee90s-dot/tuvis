//! macOS 专用起窗观察。标记只回答“是否本次直接 exec”，不替代原窗或服务核验。
use super::super::{
    binding_gate::LockedWindow,
    macos_process::{process_argv, process_creation, process_executable_path, sha256_file_hex},
    platform_target::{
        established_service_peer_detailed, terminal_presence, PeerSelectionOutcome,
        TerminalPresence,
    },
};
use super::{Launch, NativeHub, ServiceDescriptor};
use crate::inject::create_path::CreateDirectory;
use crate::inject::restore_pending::Confirmed;
use crate::monitor::opencode_observation::{windows_window_key, WindowsOpened};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

/// 只提供进程、观察、TCP 的原始读数。选择目标、程序及登录作用域、收据核销共用生产判据。
pub trait DeliveryFacts: Send + Sync {
    fn creation(&self, pid: u32) -> Option<u64>;
    fn executable(&self, pid: u32) -> Option<PathBuf>;
    fn argv(&self, pid: u32) -> Option<Vec<String>>;
    fn environment(
        &self,
        pid: u32,
        check: &mut dyn FnMut(&Path, &[std::ffi::OsString]) -> bool,
    ) -> bool;
    fn terminal_live(&self, pid: u32, creation: u64) -> bool;
    fn peer(
        &self,
        pid: u32,
        registered: (SocketAddr, u32),
        explicit: Option<SocketAddr>,
    ) -> Option<(SocketAddr, u32)>;
    fn opened(&self, hub: &NativeHub, sid: &str) -> Option<Vec<WindowsOpened>>;
    fn window(
        &self,
        hub: &NativeHub,
        sid: &str,
        pid: u32,
        key: &str,
    ) -> Option<(LockedWindow, u64)>;
}

pub(crate) struct SystemFacts;
impl DeliveryFacts for SystemFacts {
    fn creation(&self, pid: u32) -> Option<u64> {
        process_creation(pid)
    }
    fn executable(&self, pid: u32) -> Option<PathBuf> {
        process_executable_path(pid)
    }
    fn argv(&self, pid: u32) -> Option<Vec<String>> {
        process_argv(pid).ok()
    }
    fn environment(
        &self,
        pid: u32,
        check: &mut dyn FnMut(&Path, &[std::ffi::OsString]) -> bool,
    ) -> bool {
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
        let mut system = System::new();
        let id = Pid::from_u32(pid);
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[id]),
            true,
            ProcessRefreshKind::nothing()
                .with_environ(UpdateKind::Always)
                .with_cwd(UpdateKind::Always),
        );
        system
            .process(id)
            .is_some_and(|p| p.cwd().is_some_and(|dir| check(dir, p.environ())))
    }
    fn terminal_live(&self, pid: u32, creation: u64) -> bool {
        terminal_presence(pid, creation) == TerminalPresence::Live
    }
    fn peer(
        &self,
        pid: u32,
        registered: (SocketAddr, u32),
        explicit: Option<SocketAddr>,
    ) -> Option<(SocketAddr, u32)> {
        match established_service_peer_detailed(pid, Some(registered), explicit) {
            PeerSelectionOutcome::Unique { peer, .. } => Some((peer.endpoint, peer.pid)),
            _ => None,
        }
    }
    fn opened(&self, hub: &NativeHub, sid: &str) -> Option<Vec<WindowsOpened>> {
        hub.delivery_windows(sid)
    }
    fn window(
        &self,
        hub: &NativeHub,
        sid: &str,
        pid: u32,
        key: &str,
    ) -> Option<(LockedWindow, u64)> {
        hub.delivery_window(sid, pid, key)
    }
}

pub(crate) struct Witness {
    pub(crate) location: Option<Arc<super::location::Location>>,
    facts: Arc<dyn DeliveryFacts>,
    launch: Launch,
    argv: Vec<String>,
    service_creation: u64,
    delivery: u128,
    // 第一次看到直接交付的原程序就冻结，不能等到 TCP 可读时才选一次新的 boot。
    first: OnceLock<Confirmed>,
}

// 保留原表达式的短路与单次取值。仅独占实机单测在失败时记阶段。
macro_rules! rejected {
    ($stage:literal, $check:expr) => {{
        let rejected = $check;
        #[cfg(test)]
        if rejected {
            crate::adapter::r3_launch_stage($stage);
        }
        rejected
    }};
}

impl Witness {
    pub(crate) fn baseline(hub: &NativeHub, sid: &str) -> Option<Vec<WindowsOpened>> {
        hub.delivery_facts().opened(hub, sid)
    }

    pub(crate) fn new(
        hub: &NativeHub,
        launch: Launch,
        argv: Vec<String>,
        service: &ServiceDescriptor,
        delivery: u128,
    ) -> Option<Self> {
        let facts = hub.delivery_facts();
        let service_creation = facts.creation(service.runtime.pid)?;
        if launch
            .creation
            .is_some_and(|expected| expected != service_creation)
            || service_creation / 1_000_000 * 1000 != service.runtime.started_at_ms as u64
        {
            return None;
        }
        Some(Self {
            facts,
            launch,
            argv,
            service_creation,
            delivery,
            location: None,
            first: OnceLock::new(),
        })
    }

    pub(crate) fn first_launch(
        &self,
        record: &crate::database::dao::opencode_creates::CreateRecord,
    ) -> Option<crate::inject::restore_pending::FirstLaunch> {
        use crate::inject::restore_pending::FirstLaunch;
        if Some(self.launch.pin()) != record.launch_pin
            || Some(self.launch.program_pin()) != record.program_pin
        {
            return None;
        }
        if self.launch.managed_env.is_some() {
            Some(FirstLaunch::Managed(self.service_creation()))
        } else if record.version == crate::inject::resume::OPENCODE_ANCHORED_VERSION {
            Some(FirstLaunch::Explicit)
        } else {
            None
        }
    }

    pub(crate) fn frozen(&self) -> Option<Confirmed> {
        self.first.get().cloned()
    }

    pub(crate) fn service_creation(&self) -> u64 {
        self.service_creation
    }

    // 读不到只拒本拍。得到明确的不同事实时，永久撤销本次交付，不能被下一次相同读数覆盖。
    fn agrees<T: PartialEq>(&self, observed: Option<T>, expected: &T) -> bool {
        match observed {
            None => false,
            Some(actual) if &actual == expected => true,
            Some(_) => self.reject(),
        }
    }

    fn reject(&self) -> bool {
        if let Some(pin) = &self.location {
            pin.reject();
        }
        false
    }

    pub(crate) fn service_current(&self, service: &ServiceDescriptor) -> bool {
        self.agrees(
            self.facts.creation(service.runtime.pid),
            &self.service_creation,
        )
    }

    fn directory_current(&self, directory: &CreateDirectory) -> bool {
        self.agrees(
            crate::inject::create_path::validate_existing(&directory.path).ok(),
            directory,
        )
    }

    fn registration_current(
        &self,
        hub: &NativeHub,
        service: &ServiceDescriptor,
        directory: &CreateDirectory,
    ) -> bool {
        match hub.verify_create_generation(Path::new(&directory.path), service) {
            Ok(digest) => self.agrees(Some(digest), &self.launch.registration),
            Err(error) if error.code == super::codes::OC_GENERATION_MISMATCH => self.reject(),
            Err(_) => false,
        }
    }

    pub(super) fn direct(
        &self,
        pid: u32,
        creation: u64,
        directory: &CreateDirectory,
        service: &ServiceDescriptor,
    ) -> bool {
        // 同 SID 下其它候选并不属于原交付。只有已经冻结的同一 PID 的正面矛盾才撤权。
        let original = self.first.get().is_some_and(|f| f.window.pid == pid);
        let conflicts = |mismatch: bool| {
            if mismatch && original {
                self.reject();
            }
            mismatch
        };
        let Some(actual) = self.facts.creation(pid) else {
            return false;
        };
        if rejected!("birth", conflicts(actual != creation)) {
            return false;
        }
        let Some(image) = self
            .facts
            .executable(pid)
            .and_then(|path| path.canonicalize().ok())
        else {
            return false;
        };
        if rejected!("image", conflicts(image != self.launch.program)) {
            return false;
        }
        let Some(argv) = self.facts.argv(pid) else {
            return false;
        };
        if rejected!("argv", conflicts(argv != self.argv)) {
            return false;
        }
        #[cfg(test)]
        crate::adapter::r3_launch_stage("argv-current");
        self.facts.environment(pid, &mut |cwd, env| {
            #[cfg(test)]
            crate::adapter::r3_launch_stage("env-readable");
            let Ok(actual) = cwd.canonicalize() else {
                return false;
            };
            if conflicts(
                actual != Path::new(&directory.path)
                    || (self.location.is_some()
                        && cwd.as_os_str() != std::ffi::OsStr::new(&directory.path)),
            ) {
                #[cfg(test)]
                crate::adapter::r3_launch_stage("cwd-mismatch");
                return false;
            }
            if !matches_marker(env, self.delivery, pid) {
                if unique_env(env, "TUVIS_OC_DELIVERY").flatten().is_some() {
                    conflicts(true);
                }
                #[cfg(test)]
                crate::adapter::r3_launch_stage("marker-mismatch");
                return false;
            }
            #[cfg(test)]
            crate::adapter::r3_launch_stage("marker-current");
            match &self.launch.managed_env {
                Some(roots) => {
                    if conflicts(roots.iter().any(|(key, value)| {
                        unique_env(env, key)
                            .flatten()
                            .is_some_and(|actual| actual != value)
                    })) {
                        return false;
                    }
                    super::managed_roots(env, |k| std::env::var_os(k))
                        .as_ref()
                        .ok()
                        == Some(roots)
                }
                None => {
                    ["HOME", "XDG_STATE_HOME", "XDG_CONFIG_HOME"]
                        .iter()
                        .all(|key| unique_env(env, key) == Some(std::env::var(key).ok().as_deref()))
                        && unique_env(env, "OPENCODE_PASSWORD")
                            == Some(Some(service.password.as_str()))
                }
            }
        })
    }

    // 首句的同步回调只做本地复核，原生项目由最后一次逐窗读取提供。
    pub(crate) fn observe(
        &self,
        hub: &NativeHub,
        service: &ServiceDescriptor,
        directory: &CreateDirectory,
        sid: &str,
    ) -> Option<Confirmed> {
        self.local(hub, service, directory, sid).map(|v| v.0)
    }

    // 仅限无锁的观察工作线程。原等待截止还包括本次核对后的全部本地复核。
    pub(crate) fn observe_on_worker(
        &self,
        hub: &NativeHub,
        service: &ServiceDescriptor,
        directory: &CreateDirectory,
        sid: &str,
        deadline: std::time::Instant,
        authorized: &(dyn Fn() -> bool + Send + Sync),
    ) -> Option<Confirmed> {
        if std::time::Instant::now() >= deadline || !authorized() {
            return None;
        }
        let (candidate, missing) = self.local(hub, service, directory, sid)?;
        if std::time::Instant::now() >= deadline || !authorized() {
            return None;
        }
        if !missing {
            return Some(candidate);
        }
        let pin = self.location.as_ref()?;
        let client = super::client_for_hub(hub, service).ok()?;
        self.launch.verify_peer(&client).ok()?;
        let path = format!(
            "/api/session/{}",
            super::super::projection::segment(sid).ok()?
        );
        let handle = tokio::runtime::Handle::try_current().ok()?;
        let checked = handle.block_on(pin.verify_until(
            deadline,
            authorized,
            client.read_json_checked(&path, &[], || {
                if std::time::Instant::now() >= deadline
                    || !authorized()
                    || !pin.current()
                    || !self.service_current(service)
                    || !self.directory_current(directory)
                    || !self.registration_current(hub, service, directory)
                {
                    return Err(super::unverified());
                }
                Ok(())
            }),
        ));
        if !checked {
            return None;
        }
        let (checked, still_missing) = self.local(hub, service, directory, sid)?;
        (still_missing
            && checked == candidate
            && pin.current()
            && authorized()
            && std::time::Instant::now() < deadline)
            .then_some(checked)
    }

    fn local(
        &self,
        hub: &NativeHub,
        service: &ServiceDescriptor,
        directory: &CreateDirectory,
        sid: &str,
    ) -> Option<(Confirmed, bool)> {
        let membership = hub.delivery_membership(sid);
        let opened = self.facts.opened(hub, sid)?;
        #[cfg(test)]
        crate::adapter::r3_launch_stage(match opened.as_slice() {
            [] => "no-opened-row",
            [row] => match row.directory.as_deref() {
                None => "row-directory-missing",
                Some(dir) if dir == directory.path => "row-directory-matched",
                Some(_) => "row-directory-conflict",
            },
            _ => "multiple-opened-rows",
        });
        let row = unique_direct(&opened, |w| {
            self.direct(w.pid, w.process_creation, directory, service)
        })?;
        #[cfg(test)]
        crate::adapter::r3_launch_stage("unique-direct");
        let (window, creation) = self.facts.window(hub, sid, row.pid, &row.identity)?;
        if membership != hub.delivery_membership(sid) {
            // 第一次发布与取样交错，等下一拍取得成套证据，不能把旧修订写给新窗。
            return None;
        }
        let candidate = freeze(&self.first, row, window, creation).or_else(|| {
            if let Some(pin) = &self.location {
                pin.reject();
            }
            None
        })?;
        #[cfg(test)]
        crate::adapter::r3_launch_stage("window-frozen");
        let missing = row.directory.is_none();
        if self
            .location
            .as_ref()
            .is_some_and(|pin| !pin.same_membership(membership))
        {
            return None;
        }
        if !route_matches(
            row.directory.as_deref(),
            &directory.path,
            sid,
            self.service_creation,
            self.launch.managed_env.is_some(),
            self.location.as_deref(),
        ) || !self.directory_current(directory)
            || !self.facts.terminal_live(row.pid, creation)
            || !self.service_current(service)
            || !self.agrees(self.launch.entry.canonicalize().ok(), &self.launch.program)
            || !self.agrees(sha256_file_hex(&self.launch.program), &self.launch.digest)
            || !self.registration_current(hub, service, directory)
        {
            return None;
        }
        #[cfg(test)]
        crate::adapter::r3_launch_stage("directory-service-image-current");
        let endpoint = std::net::SocketAddr::new(
            service
                .endpoint
                .host_str()?
                .trim_matches(['[', ']'])
                .parse()
                .ok()?,
            service.endpoint.port()?,
        );
        if !endpoint.ip().is_loopback() {
            return None;
        }
        let explicit = self.launch.managed_env.is_none().then_some(endpoint);
        let expected_peer = (endpoint, service.runtime.pid);
        if !self.agrees(
            self.facts.peer(row.pid, expected_peer, explicit),
            &expected_peer,
        ) || !self.service_current(service)
            || !self.direct(row.pid, creation, directory, service)
            || !self.facts.terminal_live(row.pid, creation)
            || !self.directory_current(directory)
            || !self.registration_current(hub, service, directory)
            || self.facts.opened(hub, sid)? != opened
            || self.facts.window(hub, sid, row.pid, &row.identity)?
                != (candidate.window.clone(), creation)
        {
            return None;
        }
        #[cfg(test)]
        crate::adapter::r3_launch_stage("tcp-and-final-checks-current");
        if self
            .location
            .as_ref()
            .is_some_and(|pin| !pin.same_membership(hub.delivery_membership(sid)))
        {
            return None;
        }
        Some((candidate, missing))
    }
}

fn route_matches(
    route: Option<&str>,
    directory: &str,
    sid: &str,
    creation: u64,
    managed: bool,
    pin: Option<&super::location::Location>,
) -> bool {
    if let Some(pin) = pin {
        if !managed
            || !pin.same_target(sid, directory, creation)
            || route.is_some_and(|dir| dir != directory)
        {
            return pin.reject();
        }
        true
    } else {
        route == Some(directory)
    }
}

fn freeze(
    first: &OnceLock<Confirmed>,
    row: &WindowsOpened,
    window: LockedWindow,
    creation: u64,
) -> Option<Confirmed> {
    if window.pid != row.pid
        || creation == 0
        || creation != row.process_creation
        || window.boot.as_deref().is_none_or(str::is_empty)
        || window.boot != row.boot
        || windows_window_key(&window, creation) != row.identity
    {
        return None;
    }
    let candidate = Confirmed {
        window,
        key: row.identity.clone(),
    };
    (first.get_or_init(|| candidate.clone()) == &candidate).then_some(candidate)
}

fn unique_env<'a>(env: &'a [std::ffi::OsString], key: &str) -> Option<Option<&'a str>> {
    let mut values = env.iter().filter_map(|item| {
        let bytes = item
            .as_encoded_bytes()
            .strip_prefix(key.as_bytes())?
            .strip_prefix(b"=")?;
        Some(std::str::from_utf8(bytes))
    });
    let value = values.next().transpose().ok()?;
    values.next().is_none().then_some(value)
}

fn matches_marker(env: &[std::ffi::OsString], delivery: u128, pid: u32) -> bool {
    unique_env(env, "TUVIS_OC_DELIVERY") == Some(Some(format!("{delivery:032x}:{pid}").as_str()))
}

fn unique_direct(
    opened: &[WindowsOpened],
    mut matches: impl FnMut(&WindowsOpened) -> bool,
) -> Option<&WindowsOpened> {
    let mut direct = opened.iter().filter(|w| matches(w));
    let first = direct.next()?;
    direct.next().is_none().then_some(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r3_location_only_managed_exact_pin_can_supplement_absence() {
        use super::super::location::Location;
        let data = serde_json::json!({"data":{"id":"ses_o","projectID":"p","location":{"directory":"/a"}}});
        let pin = || Location::from_record(&data, "ses_o", "/a", None, 7).unwrap();
        let ok = pin();
        assert!(route_matches(None, "/a", "ses_o", 7, true, Some(&ok)));
        assert!(!route_matches(None, "/a", "ses_o", 7, false, Some(&pin())));
        assert!(!route_matches(None, "/a", "ses_o", 7, true, None));
        assert!(!route_matches(
            None,
            "/a",
            "ses_else",
            7,
            true,
            Some(&pin())
        ));
        assert!(!route_matches(None, "/a", "ses_o", 8, true, Some(&pin())));
        for bad in ["", "relative", "/a/", "/x", "/./a"] {
            let old = pin();
            assert!(!route_matches(
                Some(bad),
                "/a",
                "ses_o",
                7,
                true,
                Some(&old)
            ));
            assert!(!route_matches(None, "/a", "ses_o", 7, true, Some(&old)));
        }
        assert!(route_matches(Some("/a"), "/a", "ses_o", 7, false, None));
    }
    fn sample(pid: u32, boot: &str, creation: u64) -> (WindowsOpened, LockedWindow) {
        let window = LockedWindow {
            pid,
            started_at_ms: 1234000,
            boot: Some(boot.into()),
        };
        (
            WindowsOpened {
                session_id: "ses_history".into(),
                directory: Some("/test".into()),
                identity: windows_window_key(&window, creation),
                pid,
                process_creation: creation,
                boot: window.boot.clone(),
            },
            window,
        )
    }

    #[test]
    fn r3_create_restore_delivery_identity_never_follows_boot_or_microsecond_reuse() {
        let first = OnceLock::new();
        let (row, window) = sample(7, "first", 1234000011);
        let original = freeze(&first, &row, window.clone(), row.process_creation).unwrap();
        for (pid, boot, creation) in [
            (7, "next", 1234000011),
            (7, "first", 1234000012),
            (9, "first", 1234000011),
        ] {
            let (other, changed) = sample(pid, boot, creation);
            assert!(freeze(&first, &other, changed, creation).is_none());
        }
        assert_eq!(
            freeze(&first, &row, window, row.process_creation),
            Some(original)
        );
    }

    #[test]
    fn r3_create_restore_unique_direct_owner_excludes_unrelated_and_inherited_processes() {
        let opened = [
            sample(1, "old", 11).0,
            sample(12, "owner", 12).0,
            sample(13, "other", 13).0,
        ];
        let env = [format!("TUVIS_OC_DELIVERY={:032x}:12", 7).into()];
        assert_eq!(
            unique_direct(&opened, |row| matches_marker(&env, 7, row.pid))
                .unwrap()
                .pid,
            12
        );
        assert!(unique_direct(&opened, |row| matches_marker(&env, 9, row.pid)).is_none());
        assert!(unique_direct(&opened, |row| row.pid > 1).is_none());
        assert!(!matches_marker(&[env[0].clone(), env[0].clone()], 7, 12));
    }
}

/// 仅复用 T10a 隔离程序和登记。系统窗口、交付环境和 TCP 读数来自本测试。
#[cfg(all(test, target_arch = "aarch64"))]
pub(super) fn first_fixture(
    hub: &NativeHub,
    service: &ServiceDescriptor,
    directory: &CreateDirectory,
    launch: Launch,
    sid: &str,
    competing: Arc<std::sync::atomic::AtomicBool>,
) -> Witness {
    struct Facts {
        directory: PathBuf,
        program: PathBuf,
        argv: Vec<String>,
        roots: Vec<(String, String)>,
        competing: Arc<std::sync::atomic::AtomicBool>,
    }
    impl DeliveryFacts for Facts {
        fn creation(&self, pid: u32) -> Option<u64> {
            if pid == 151 || pid == 152 {
                Some(2_000_023)
            } else {
                process_creation(pid)
            }
        }
        fn executable(&self, _: u32) -> Option<PathBuf> {
            Some(self.program.clone())
        }
        fn argv(&self, _: u32) -> Option<Vec<String>> {
            Some(self.argv.clone())
        }
        fn environment(
            &self,
            pid: u32,
            check: &mut dyn FnMut(&Path, &[std::ffi::OsString]) -> bool,
        ) -> bool {
            let mut env: Vec<_> = self
                .roots
                .iter()
                .map(|(k, v)| std::ffi::OsString::from(format!("{k}={v}")))
                .collect();
            env.push(format!("TUVIS_OC_DELIVERY={:032x}:{pid}", 71).into());
            check(&self.directory, &env)
        }
        fn terminal_live(&self, _: u32, _: u64) -> bool {
            true
        }
        fn peer(
            &self,
            _: u32,
            r: (SocketAddr, u32),
            e: Option<SocketAddr>,
        ) -> Option<(SocketAddr, u32)> {
            assert!(e.is_none());
            Some(r)
        }
        fn opened(&self, hub: &NativeHub, sid: &str) -> Option<Vec<WindowsOpened>> {
            let last = 151 + u32::from(self.competing.load(std::sync::atomic::Ordering::SeqCst));
            Some(
                (151..=last)
                    .map(|pid| {
                        let (w, creation) = self.window(hub, sid, pid, "").unwrap();
                        WindowsOpened {
                            pid,
                            session_id: sid.into(),
                            directory: Some(self.directory.to_string_lossy().into()),
                            identity: windows_window_key(&w, creation),
                            process_creation: creation,
                            boot: w.boot,
                        }
                    })
                    .collect(),
            )
        }
        fn window(&self, _: &NativeHub, _: &str, pid: u32, _: &str) -> Option<(LockedWindow, u64)> {
            Some((
                LockedWindow {
                    pid,
                    started_at_ms: 2000,
                    boot: Some("first".into()),
                },
                self.creation(pid)?,
            ))
        }
    }
    let argv = vec![
        launch.program.to_string_lossy().into_owned(),
        "--session".into(),
        sid.into(),
    ];
    let facts = Facts {
        directory: directory.path.clone().into(),
        program: launch.program.clone(),
        argv: argv.clone(),
        roots: launch.managed_env.clone().unwrap(),
        competing,
    };
    let mut witness = Witness::new(hub, launch, argv, service, 71).unwrap();
    witness.facts = Arc::new(facts);
    witness
}

#[cfg(test)]
pub(crate) fn queue_delivery_fixture(
    hub: &NativeHub,
    service: &ServiceDescriptor,
    record: &mut crate::database::dao::opencode_creates::CreateRecord,
    window: LockedWindow,
    on_observe: Arc<dyn Fn(&NativeHub) + Send + Sync>,
) -> Witness {
    struct Facts {
        window: LockedWindow,
        service: ServiceDescriptor,
        program: PathBuf,
        argv: Vec<String>,
        directory: PathBuf,
        on_observe: Arc<dyn Fn(&NativeHub) + Send + Sync>,
        roots: Option<Vec<(String, String)>>,
    }
    impl DeliveryFacts for Facts {
        fn creation(&self, pid: u32) -> Option<u64> {
            if self.roots.is_some() {
                return process_creation(pid);
            }
            let start = if pid == self.window.pid {
                self.window.started_at_ms
            } else if pid == self.service.runtime.pid {
                self.service.runtime.started_at_ms
            } else {
                return None;
            };
            Some(start as u64 * 1000 + 12)
        }
        fn executable(&self, _: u32) -> Option<PathBuf> {
            Some(self.program.clone())
        }
        fn argv(&self, _: u32) -> Option<Vec<String>> {
            Some(self.argv.clone())
        }
        fn environment(
            &self,
            pid: u32,
            check: &mut dyn FnMut(&Path, &[std::ffi::OsString]) -> bool,
        ) -> bool {
            if let Some(roots) = &self.roots {
                let mut env: Vec<_> = roots
                    .iter()
                    .map(|(k, v)| format!("{k}={v}").into())
                    .collect();
                env.push(format!("TUVIS_OC_DELIVERY={:032x}:{pid}", 73).into());
                return check(&self.directory, &env);
            }
            let mut env: Vec<_> = ["HOME", "XDG_STATE_HOME", "XDG_CONFIG_HOME"]
                .iter()
                .filter_map(|k| std::env::var(k).ok().map(|v| format!("{k}={v}").into()))
                .collect();
            env.push(format!("TUVIS_OC_DELIVERY={:032x}:{pid}", 73).into());
            env.push(format!("OPENCODE_PASSWORD={}", self.service.password).into());
            check(&self.directory, &env)
        }
        fn terminal_live(&self, _: u32, _: u64) -> bool {
            true
        }
        fn peer(
            &self,
            _: u32,
            r: (SocketAddr, u32),
            explicit: Option<SocketAddr>,
        ) -> Option<(SocketAddr, u32)> {
            (explicit == self.roots.is_none().then_some(r.0)).then_some(r)
        }
        fn opened(&self, hub: &NativeHub, sid: &str) -> Option<Vec<WindowsOpened>> {
            (self.on_observe)(hub);
            let w = &self.window;
            let creation = self.creation(w.pid)?;
            Some(vec![WindowsOpened {
                pid: w.pid,
                session_id: sid.into(),
                directory: Some(self.directory.to_string_lossy().into()),
                identity: windows_window_key(w, creation),
                process_creation: creation,
                boot: w.boot.clone(),
            }])
        }
        fn window(&self, _: &NativeHub, _: &str, pid: u32, _: &str) -> Option<(LockedWindow, u64)> {
            Some((self.window.clone(), self.creation(pid)?))
        }
    }
    let directory = PathBuf::from(&record.project.path);
    let program = directory.join("synthetic-opencode");
    std::fs::write(&program, b"non-executable fixture").unwrap();
    let managed = service.version == "2.6.6";
    let roots = managed.then(|| {
        [
            "HOME",
            "XDG_CONFIG_HOME",
            "XDG_STATE_HOME",
            "XDG_DATA_HOME",
            "XDG_CACHE_HOME",
            "TMPDIR",
        ]
        .into_iter()
        .filter_map(|k| Some((k.to_owned(), std::env::var(k).ok()?)))
        .collect::<Vec<_>>()
    });
    let launch = Launch {
        entry: program.clone(),
        program: program.clone(),
        digest: sha256_file_hex(&program).unwrap(),
        managed_env: roots.clone(),
        creation: managed.then(|| process_creation(service.runtime.pid).unwrap()),
        registration: hub.verify_create_generation(&directory, service).unwrap(),
    };
    let mut argv = vec![
        program.to_string_lossy().into_owned(),
        "--server".into(),
        service.endpoint.to_string(),
        "--session".into(),
        record.session_id.clone().unwrap(),
    ];
    if managed {
        argv.drain(1..3);
    }
    record.program_pin = Some(launch.program_pin());
    record.launch_pin = Some(launch.pin());
    let facts = Facts {
        window,
        service: service.clone(),
        program,
        argv: argv.clone(),
        directory,
        on_observe,
        roots,
    };
    Witness {
        service_creation: facts.creation(service.runtime.pid).unwrap(),
        facts: Arc::new(facts),
        launch,
        argv,
        delivery: 73,
        location:managed.then(||{
            let sid=record.session_id.as_deref().unwrap();
            let corr=record.correlation_key.as_deref().unwrap();
            Arc::new(super::location::Location::from_record(&serde_json::json!({"data":{"id":sid,"projectID":"prj-scope","location":{"directory":record.project.path},"metadata":{"tuvisCreateRequest":corr}}}),sid,&record.project.path,Some(corr),process_creation(service.runtime.pid).unwrap()).unwrap())
        }),
        first: OnceLock::new(),
    }
}

#[cfg(test)]
mod identity_tests;
