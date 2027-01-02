//! 仅使用当前测试进程的微秒代际和专属普通文件。模拟原窗、TCP 读数及首次发布交错。
use super::*;
use crate::{
    remote::pairing::DeviceStore,
    services::opencode_native::{lifecycle::location::Location, types::DiscoveryInput},
};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
const SID: &str = "ses_d1f1_physical";
struct Facts {
    program: PathBuf,
    project: PathBuf,
    argv: Vec<String>,
    roots: Vec<(String, String)>,
    peer: AtomicUsize,
    direct_fault: AtomicUsize,
    opened: AtomicUsize,
    interleave: std::sync::atomic::AtomicBool,
}
impl DeliveryFacts for Facts {
    fn creation(&self, pid: u32) -> Option<u64> {
        if pid == 151 || pid == 152 {
            Some(2_000_011)
        } else {
            process_creation(pid)
        }
    }
    fn executable(&self, _: u32) -> Option<PathBuf> {
        match self.direct_fault.load(SeqCst) {
            1 => Some(self.project.clone()),
            4 => None,
            _ => Some(self.program.clone()),
        }
    }
    fn argv(&self, _: u32) -> Option<Vec<String>> {
        if self.direct_fault.load(SeqCst) == 2 {
            return Some(vec!["other".into()]);
        }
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
            .map(|(k, v)| format!("{k}={v}").into())
            .collect();
        env.push(format!("TUVIS_OC_DELIVERY={:032x}:{pid}", 71).into());
        if self.direct_fault.load(SeqCst) == 3 {
            return check(self.project.parent().unwrap(), &env);
        }
        check(&self.project, &env)
    }
    fn terminal_live(&self, _: u32, _: u64) -> bool {
        true
    }
    fn peer(
        &self,
        _: u32,
        r: (SocketAddr, u32),
        _: Option<SocketAddr>,
    ) -> Option<(SocketAddr, u32)> {
        match self.peer.load(SeqCst) {
            1 => Some((r.0, r.1 + 1)),
            2 => None,
            _ => Some(r),
        }
    }
    fn opened(&self, hub: &NativeHub, sid: &str) -> Option<Vec<WindowsOpened>> {
        self.opened.fetch_add(1, SeqCst);
        if self.interleave.swap(false, SeqCst) {
            let store = crate::monitor::opencode_observation::production_store();
            assert!(store.invalidate_native_scope(sid, hub.delivery_membership(sid), || true));
        }
        let (w, creation) = self.window(hub, sid, 151, "")?;
        Some(vec![WindowsOpened {
            pid: w.pid,
            session_id: sid.into(),
            directory: Some(self.project.to_string_lossy().into()),
            identity: windows_window_key(&w, creation),
            process_creation: creation,
            boot: w.boot,
        }])
    }
    fn window(&self, _: &NativeHub, _: &str, pid: u32, _: &str) -> Option<(LockedWindow, u64)> {
        Some((
            LockedWindow {
                pid,
                started_at_ms: 2000,
                boot: Some("fixture".into()),
            },
            self.creation(pid)?,
        ))
    }
}
fn scenario(test: impl FnOnce(&NativeHub, &ServiceDescriptor, &CreateDirectory, &Witness, &Facts)) {
    let _guard = crate::monitor::opencode_observation::window_scope_test_lock();
    let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let root = temp.path().canonicalize().unwrap();
    let project = root.join("p");
    std::fs::create_dir(&project).unwrap();
    let dir = crate::inject::create_path::validate_existing(project.to_str().unwrap()).unwrap();
    let program = root.join("image");
    std::fs::write(&program, b"image-A").unwrap();
    let state_file = root.join("service.json");
    let pid = std::process::id();
    std::fs::write(&state_file,json!({"id":"fixture","url":"http://127.0.0.1:41863","pid":pid,"password":"fixture","version":"2.6.6"}).to_string()).unwrap();
    let hub = NativeHub::with_sources(
        DeviceStore::memory(),
        DiscoveryInput {
            home: root,
            state_file,
        },
        Arc::new(|pid| process_creation(pid).map(|us| (us / 1_000_000 * 1000) as i64)),
        Some(Arc::new(|_| false)),
        None,
    );
    let service = hub.discover_create_service(&project).unwrap();
    let creation = process_creation(pid).unwrap();
    let roots = [
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "TMPDIR",
    ]
    .into_iter()
    .filter_map(|k| Some((k.to_owned(), std::env::var(k).ok()?)))
    .collect::<Vec<_>>();
    let launch = Launch {
        entry: program.clone(),
        program: program.clone(),
        digest: sha256_file_hex(&program).unwrap(),
        creation: Some(creation),
        managed_env: Some(roots.clone()),
        registration: hub.verify_create_generation(&project, &service).unwrap(),
    };
    let argv = vec![
        program.to_string_lossy().into(),
        "--session".to_string(),
        SID.to_string(),
    ];
    let facts = Arc::new(Facts {
        program,
        project,
        roots,
        argv: argv.clone(),
        peer: AtomicUsize::new(0),
        direct_fault: AtomicUsize::new(0),
        opened: AtomicUsize::new(0),
        interleave: false.into(),
    });
    let mut w = Witness::new(&hub, launch, argv, &service, 71).unwrap();
    w.facts = facts.clone();
    w.location = Some(Arc::new(
        Location::from_record(
            &json!({"data":{"id":SID,"projectID":"project","location":{"directory":dir.path}}}),
            SID,
            &dir.path,
            None,
            creation,
        )
        .unwrap(),
    ));
    test(&hub, &service, &dir, &w, &facts)
}
#[test]
fn r3_d1f1_deadline_precedes_all_probes() {
    scenario(|hub, service, dir, w, f| {
        assert!(w
            .observe_on_worker(hub, service, dir, SID, std::time::Instant::now(), &|| true)
            .is_none());
        assert_eq!(f.opened.load(SeqCst), 0);
    })
}
#[test]
fn r3_d1f1_first_publish_interleave_retries_stable_sample() {
    scenario(|hub, service, dir, w, f| {
        f.interleave.store(true, SeqCst);
        assert!(w.observe(hub, service, dir, SID).is_none());
        assert!(w.frozen().is_none());
        assert!(w.observe(hub, service, dir, SID).is_some());
    })
}
#[test]
fn r3_d1f1_unavailable_peer_is_not_an_alternate_peer() {
    scenario(|hub, service, dir, w, f| {
        let observe = || w.observe(hub, service, dir, SID);
        assert!(observe().is_some());
        f.peer.store(2, SeqCst);
        assert!(observe().is_none());
        f.peer.store(0, SeqCst);
        assert!(observe().is_some());
    })
}
macro_rules! conflict {
    ($name:ident,$kind:literal) => {
        #[test]
        fn $name() {
            scenario(|hub, service, dir, w, f| {
                let observe = || w.observe(hub, service, dir, SID);
                assert!(observe().is_some());
                let path = hub.registration_file();
                let data = std::fs::read(path).unwrap();
                let backup = f.project.with_file_name("original");
                match $kind {
                    "registration" => {
                        std::fs::write(path, [data.as_slice(), b" "].concat()).unwrap()
                    }
                    "program" => std::fs::write(&f.program, b"image-B").unwrap(),
                    "directory" => {
                        std::fs::rename(&f.project, &backup).unwrap();
                        std::fs::create_dir(&f.project).unwrap();
                    }
                    _ => f.peer.store(1, SeqCst),
                }
                assert!(observe().is_none());
                match $kind {
                    "registration" => std::fs::write(path, data).unwrap(),
                    "program" => std::fs::write(&f.program, b"image-A").unwrap(),
                    "directory" => {
                        std::fs::remove_dir(&f.project).unwrap();
                        std::fs::rename(&backup, &f.project).unwrap();
                    }
                    _ => f.peer.store(0, SeqCst),
                }
                assert!(observe().is_none(), "old receipt revived after {}", $kind);
            })
        }
    };
}
conflict!(r3_d1f1_registration_aba, "registration");
conflict!(r3_d1f1_program_aba, "program");
conflict!(r3_d1f1_directory_aba, "directory");
conflict!(r3_d1f1_tcp_aba, "peer");

#[test]
fn r3_d1f1_direct_only_original_conflicts_revoke() {
    for fault in [1, 2, 3, 4] {
        scenario(|hub, service, dir, w, f| {
            assert!(w.observe(hub, service, dir, SID).is_some());
            f.direct_fault.store(fault, SeqCst);
            assert!(!w.direct(152, 2_000_011, dir, service));
            assert!(w.location.as_ref().unwrap().current());
            assert!(w.observe(hub, service, dir, SID).is_none());
            f.direct_fault.store(0, SeqCst);
            assert_eq!(
                w.observe(hub, service, dir, SID).is_some(),
                fault == 4,
                "fault {fault}"
            );
        });
    }
}
