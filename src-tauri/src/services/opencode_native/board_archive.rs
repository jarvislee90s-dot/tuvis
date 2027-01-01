//! 仅供扫描提交的原窗归档事实。展示刷新、订阅读取均不能签发，也不改变动作与文件目标。
use super::*;
use crate::adapter::opencode::OpenCodeWindows;
use crate::database::dao::archive::{archive_epoch, register_verified};
use crate::monitor::opencode_observation::WindowsOpened;
use std::time::Instant;

// 空会话按 Idle 扫描。仅保留一次交接所需的事实，不延长网络、展示或任何授权。
fn handoff_ttl() -> Duration {
    crate::adapter::cadence::Mode::Idle.interval() + WINDOWS_DISPLAY_PREFETCH_TIMEOUT
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Project {
    id: String,
    directory: String,
    physical: (u64, u64),
}

fn physical(directory: &str) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let path = std::path::Path::new(directory);
    if !path.is_absolute() || path.canonicalize().ok()?.to_str()? != directory {
        return None;
    }
    let m = path.symlink_metadata().ok()?;
    (m.is_dir() && m.ino() != 0).then_some((m.dev(), m.ino()))
}

impl Project {
    fn fields(native: &Value, sid: &str) -> Option<(String, String)> {
        let data = native.get("data")?;
        let id = data.get("projectID")?.as_str()?;
        if data["id"] != sid
            || sid.is_empty()
            || id.is_empty()
            || id.trim() != id
            || id.chars().any(char::is_control)
        {
            return None;
        }
        let directory = data.pointer("/location/directory")?.as_str()?;
        Some((id.into(), directory.into()))
    }

    fn bind((id, directory): (String, String), registered: bool, managed: bool) -> Option<Self> {
        if !registered || !managed {
            return None;
        }
        let physical = physical(&directory)?;
        Some(Self {
            id,
            directory,
            physical,
        })
    }
}

fn credential(descriptor: &ServiceDescriptor) -> String {
    static KEY: std::sync::LazyLock<[u8; 32]> = std::sync::LazyLock::new(rand::random);
    crate::services::opencode_native::binding_key::credential_fingerprint(
        &KEY,
        descriptor.endpoint.as_str(),
        &descriptor.password,
    )
}

// 本机扫描也允许在无监听时工作，但启停、重绑和关闭水位都不得跨过。
#[derive(Clone, Copy, PartialEq, Eq)]
struct Listener([u64; 5]);

impl Listener {
    fn read(inner: &HubInner) -> Self {
        Self([
            inner.epoch(),
            inner.bridge_listener.load(Ordering::SeqCst),
            inner.http_bound_token.load(Ordering::SeqCst),
            inner.http_bound_active.load(Ordering::SeqCst),
            inner.http_bound_stopped.load(Ordering::SeqCst),
        ])
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Scope {
    generation: WindowsDisplayGeneration,
    credential: String,
    version: String,
    project: Project,
    membership: u128,
    listener: Listener,
    deletion: u64,
    members: Vec<String>,
}

#[derive(Clone)]
pub(super) struct Proof {
    claimed: bool,
    scope: Scope,
    issued: Instant,
}

pub(super) struct Pending {
    read: Read,
    descriptor: ServiceDescriptor,
    generation: WindowsDisplayGeneration,
    epoch: u64,
    project: tokio::task::JoinHandle<Option<Project>>,
}
impl Pending {
    pub(super) async fn publish(
        self,
        inner: &Arc<HubInner>,
        target: &WindowsDisplayPrefetchTarget,
        seq: u64,
    ) {
        let deadline = self.read.deadline;
        let Ok(Some(project)) = self.project.await else {
            return;
        };
        let hub = inner.clone();
        let target = target.clone();
        let key = target.key();
        let Some(proof) = archive_io(deadline, move || {
            self.read.finish(
                &hub,
                &target,
                &self.descriptor,
                &self.generation,
                project,
                || {
                    matches!(windows_explicit_endpoint(target.pid), Ok(None))
                        && platform_target::process_creation(target.pid)
                            == Some(target.process_creation)
                        && hub.windows_descriptor_current(
                            &self.descriptor,
                            target.pid,
                            self.generation.peer,
                        )
                        && platform_target::process_creation(self.generation.runtime.pid)
                            == Some(self.generation.service_creation)
                        && hub.epoch() == self.epoch
                },
            )
        })
        .await
        else {
            return;
        };
        proof.publish_if_current(inner, key, seq, deadline);
    }
}

impl Proof {
    fn publish_if_current(
        self,
        inner: &HubInner,
        key: WindowsDisplayKey,
        seq: u64,
        deadline: Instant,
    ) {
        let Ok(mut cache) = inner.windows_display_metadata.try_lock() else {
            return;
        };
        if let Some(entry) = cache
            .entries
            .get_mut(&key)
            .filter(|e| e.write_seq == seq && e.archive_pending)
        {
            entry.archive_pending = false;
            if Instant::now() < deadline
                && self.current(inner, &key.session_id)
                && self.scope.generation == entry.generation
            {
                entry.archive = Some(self);
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct Batch {
    deletion: u64,
    listener: Listener,
    groups: Arc<HashMap<String, (u128, Vec<String>)>>,
}

impl Batch {
    fn freeze(inner: &HubInner, deletion: u64) -> Self {
        Self {
            deletion,
            listener: Listener::read(inner),
            groups: Arc::new(inner.observation.archive_members()),
        }
    }
}

// 许可随实际阻塞工作释放。调用方超时后只能丢弃返回值，无法向缓存发布。
static IO_SLOTS: tokio::sync::Semaphore =
    tokio::sync::Semaphore::const_new(WINDOWS_DISPLAY_CACHE_CAPACITY);

async fn archive_io<T: Send + 'static>(
    deadline: Instant,
    work: impl FnOnce() -> Option<T> + Send + 'static,
) -> Option<T> {
    let permit = IO_SLOTS.try_acquire().ok()?;
    let handle = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if Instant::now() >= deadline {
            return None;
        }
        let value = work()?;
        (Instant::now() < deadline).then_some(value)
    });
    tokio::time::timeout_at(deadline.into(), handle)
        .await
        .ok()?
        .ok()?
}

pub(super) struct Read {
    listener: Listener,
    membership: u128,
    deletion: u64,
    members: Vec<String>,
    deadline: Instant,
}

impl Read {
    pub(super) fn begin(inner: &HubInner, target: &WindowsDisplayPrefetchTarget) -> Option<Self> {
        let batch = target.archive.as_ref()?;
        let (revision, members) = batch.groups.get(&target.session_id)?;
        let mut read = Self::from_queue(inner, &target.session_id, batch.deletion);
        if read.listener != batch.listener
            || read.membership != *revision
            || !members.contains(&target.identity)
        {
            return None;
        }
        read.deadline = target.archive_deadline;
        read.members = members.clone();
        Some(read)
    }

    fn from_queue(inner: &HubInner, sid: &str, queued: u64) -> Self {
        Self {
            listener: Listener::read(inner),
            deletion: queued,
            membership: inner.observation.membership_revision(sid),
            members: Vec::new(),
            deadline: Instant::now() + WINDOWS_DISPLAY_PREFETCH_TIMEOUT,
        }
    }

    pub(super) fn prepare(
        self,
        native: &Value,
        target: &WindowsDisplayPrefetchTarget,
        descriptor: &ServiceDescriptor,
        generation: &WindowsDisplayGeneration,
        epoch: u64,
    ) -> Option<Pending> {
        if descriptor.explicit || Instant::now() >= self.deadline {
            return None;
        }
        let permit = IO_SLOTS.try_acquire().ok()?;
        let pid = target.pid;
        let sid = target.session_id.clone();
        let fields = Project::fields(native, &sid)?;
        let registered = !descriptor.explicit;
        let deadline = self.deadline;
        let project = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            if Instant::now() >= deadline {
                return None;
            }
            let project = Project::bind(
                fields,
                registered,
                matches!(windows_explicit_endpoint(pid), Ok(None)),
            )?;
            (Instant::now() < deadline).then_some(project)
        });
        Some(Pending {
            read: self,
            project,
            descriptor: descriptor.clone(),
            generation: generation.clone(),
            epoch,
        })
    }

    pub(super) fn finish(
        self,
        inner: &HubInner,
        target: &WindowsDisplayPrefetchTarget,
        descriptor: &ServiceDescriptor,
        generation: &WindowsDisplayGeneration,
        project: Project,
        host_current: impl FnOnce() -> bool,
    ) -> Option<Proof> {
        if !self.members.contains(&target.identity)
            || Instant::now() >= self.deadline
            || physical(&project.directory)? != project.physical
            || !host_current()
            || inner.observation.membership_revision(&target.session_id) != self.membership
            || archive_epoch() != self.deletion
            || self.listener != Listener::read(inner)
            || inner.ensure_live().is_err()
            || Instant::now() >= self.deadline
        {
            return None;
        }
        Some(Proof {
            claimed: false,
            issued: Instant::now(),
            scope: Scope {
                project,
                listener: self.listener,
                membership: self.membership,
                deletion: self.deletion,
                generation: generation.clone(),
                credential: credential(descriptor),
                version: descriptor.version.clone(),
                members: self.members,
            },
        })
    }
}

impl Proof {
    fn current(&self, inner: &HubInner, sid: &str) -> bool {
        self.issued.elapsed() < handoff_ttl()
            && Listener::read(inner) == self.scope.listener
            && inner.ensure_live().is_ok()
            && self.scope.deletion == archive_epoch()
            && inner.observation.try_membership_revision(sid) == Some(self.scope.membership)
    }

    // 与热窗复核共用同一阻塞任务及截止时间，不在缓存锁或 DB 锁下访问文件。
    fn recheck(
        &self,
        inner: &HubInner,
        window: &WindowsOpened,
        peer: VerifiedPeer,
        batch: &Batch,
    ) -> Option<()> {
        let s = &self.scope;
        let d = windows_registered_for_peer(&inner.input, &*inner.process_fact, peer.address)
            .ok()??;
        let (revision, members) = batch.groups.get(&window.session_id)?;
        (*revision == s.membership
            && members == &s.members
            && batch.deletion == s.deletion
            && batch.listener == s.listener
            && s.generation.peer == Some(peer)
            && s.generation.runtime == d.runtime
            && !d.explicit
            && matches!(windows_explicit_endpoint(window.pid), Ok(None))
            && d.version == s.version
            && credential(&d) == s.credential
            && physical(&s.project.directory)? == s.project.physical
            && self.current(inner, &window.session_id))
        .then_some(())
    }
}

struct Member {
    key: WindowsDisplayKey,
    identity: String,
    seq: u64,
    proof: Proof,
}

#[derive(Default)]
pub(crate) struct ArchiveScan {
    deletion: u64,
    source: std::sync::Weak<HubInner>,
    members: Vec<Member>,
}

impl NativeHub {
    pub(crate) fn merge_board_for_archive(
        &self,
        sessions: &mut [Session],
        windows: &mut OpenCodeWindows,
        deletion: u64,
    ) -> ArchiveScan {
        let batch = Batch::freeze(&self.inner, deletion);
        let check = batch.clone();
        self.merge_archive_with(
            sessions,
            windows,
            batch,
            HubInner::board_window_current,
            move |proof, inner, window, peer| proof.recheck(inner, window, peer, &check),
        )
    }

    fn merge_archive_with(
        &self,
        sessions: &mut [Session],
        windows: &mut OpenCodeWindows,
        batch: Batch,
        verify: impl Fn(&HubInner, &WindowsOpened, VerifiedPeer) -> bool + Send + 'static,
        recheck: impl Fn(&Proof, &HubInner, &WindowsOpened, VerifiedPeer) -> Option<()> + Send + 'static,
    ) -> ArchiveScan {
        let start = Instant::now();
        let deadline = start + WINDOWS_DISPLAY_COLD_PREFETCH_BUDGET;
        // 热复核开始前冻结待交接版本，失败只退回该版本的资格。
        let candidates = {
            let cache = self
                .inner
                .windows_display_metadata
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            windows
                .active
                .iter()
                .filter_map(|w| {
                    let key = WindowsDisplayKey::from_opened(&w.opened())?;
                    let entry = cache.entries.get(&key)?;
                    let proof = entry
                        .archive
                        .as_ref()
                        .filter(|p| !p.claimed && p.issued < start)?;
                    Some((
                        key,
                        entry.write_seq,
                        w.opened(),
                        entry.generation.peer?,
                        proof.clone(),
                    ))
                })
                .collect::<Vec<_>>()
        };
        let verified = self.merge_board_display_with(sessions, windows, verify, Some(&batch));
        let (tx, rx) = std::sync::mpsc::channel();
        let mut waiting = HashSet::new();
        let mut ready = Vec::new();
        for (key, seq, window, peer, proof) in candidates {
            if verified.get(&key) == Some(&seq) {
                waiting.insert((key.clone(), seq));
                ready.push((key, seq, window, peer, proof));
            } else {
                self.inner.discard_archive_proof(&key, seq);
            }
        }
        if !ready.is_empty() && Instant::now() < deadline {
            if let Ok(permit) = IO_SLOTS.try_acquire() {
                let inner = self.inner.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    let _permit = permit;
                    for (key, seq, window, peer, proof) in ready {
                        if Instant::now() >= deadline {
                            break;
                        }
                        if recheck(&proof, &inner, &window, peer).is_some()
                            && Instant::now() < deadline
                        {
                            let _ = tx.send((key, seq));
                        }
                    }
                });
            } else {
                drop(tx)
            }
        } else {
            drop(tx)
        }
        let mut checked = HashSet::new();
        while let Ok(item) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            if Instant::now() >= deadline {
                break;
            }
            waiting.remove(&item);
            checked.insert(item);
        }
        for (key, seq) in waiting {
            self.inner.discard_archive_proof(&key, seq);
        }
        let mut scan = self.take_archive(windows, start, &checked);
        scan.deletion = batch.deletion;
        scan
    }

    fn take_archive(
        &self,
        windows: &OpenCodeWindows,
        start: Instant,
        checked: &HashSet<(WindowsDisplayKey, u64)>,
    ) -> ArchiveScan {
        let mut scan = ArchiveScan {
            deletion: 0,
            source: Arc::downgrade(&self.inner),
            members: Vec::new(),
        };
        if windows.unstable {
            return scan;
        }

        let Ok(mut cache) = self.inner.windows_display_metadata.try_lock() else {
            return scan;
        };
        for w in &windows.active {
            let Some(key) = WindowsDisplayKey::from_opened(&w.opened()) else {
                continue;
            };
            let Some(entry) = cache.entries.get(&key) else {
                continue;
            };
            let Some(proof) = entry.archive.as_ref() else {
                continue;
            };
            if proof.claimed
                || entry.identity != w.identity
                || entry.generation != proof.scope.generation
                || !crate::remote::api::candidate_scope_allows_session("opencode", &w.session_id)
                || (proof.issued < start && !checked.contains(&(key.clone(), entry.write_seq)))
            {
                continue;
            }
            scan.members.push(Member {
                key,
                identity: w.identity.clone(),
                seq: entry.write_seq,
                proof: proof.clone(),
            });
        }
        // 同 SID 慢窗尚未交接时，不能消耗另一扇已经完成的原窗事实。
        let complete: HashSet<_> = scan
            .members
            .iter()
            .filter(|m| {
                m.proof.scope.members.iter().all(|id| {
                    scan.members.iter().any(|x| {
                        x.identity == *id
                            && x.key.session_id == m.key.session_id
                            && x.proof.scope == m.proof.scope
                    })
                })
            })
            .map(|m| m.key.clone())
            .collect();
        scan.members.retain(|m| complete.contains(&m.key));
        for member in &scan.members {
            if let Some(proof) = cache
                .entries
                .get_mut(&member.key)
                .and_then(|e| e.archive.as_mut())
            {
                proof.claimed = true;
            }
        }
        scan
    }
}

impl ArchiveScan {
    pub(crate) fn register(self, sessions: &[Session], windows: &OpenCodeWindows) {
        let state = crate::remote::native_state();
        let hub = &state.opencode_native;
        let epoch = self.deletion;
        let verified = self.verified(hub, sessions, windows);
        register_verified(sessions, &verified, epoch, |sid| {
            // 只检查内存代际与写序，锁竞争立即跳过。前面的普通登记可能已花费一个扫描周期。
            let Ok(cache) = hub.inner.windows_display_metadata.try_lock() else {
                return false;
            };
            self.members
                .iter()
                .filter(|m| m.key.session_id == sid)
                .all(|m| {
                    m.proof.current(&hub.inner, sid)
                        && cache
                            .entries
                            .get(&m.key)
                            .is_some_and(|e| e.write_seq == m.seq && e.archive.is_some())
                })
        });
    }

    fn verified<'a>(
        &'a self,
        hub: &NativeHub,
        sessions: &[Session],
        windows: &OpenCodeWindows,
    ) -> Vec<(&'a str, u32, &'a str)> {
        let mut verified = Vec::new();
        if !windows.unstable && self.source.ptr_eq(&Arc::downgrade(&hub.inner)) {
            if let Ok(cache) = hub.inner.windows_display_metadata.try_lock() {
                let mut seen = HashSet::new();
                for member in &self.members {
                    let sid = member.key.session_id.as_str();
                    if seen.insert(sid)
                        && self.agrees(member, sessions, windows, &cache, &hub.inner)
                    {
                        verified.push((
                            sid,
                            member.key.pid,
                            member.proof.scope.project.directory.as_str(),
                        ));
                    }
                }
            }
        }
        verified
    }

    fn agrees(
        &self,
        first: &Member,
        sessions: &[Session],
        windows: &OpenCodeWindows,
        cache: &WindowsDisplayMetadataCache,
        inner: &HubInner,
    ) -> bool {
        let sid = &first.key.session_id;
        let scope = &first.proof.scope;
        let count = scope.members.len();
        count > 0
            && windows
                .active
                .iter()
                .filter(|w| &w.session_id == sid)
                .count()
                == count
            && sessions
                .iter()
                .filter(|s| s.agent_type == crate::session::AgentType::OpenCode && &s.id == sid)
                .count()
                == count
            && scope.members.iter().all(|identity| {
                let Some(m) = self
                    .members
                    .iter()
                    .find(|m| &m.identity == identity && &m.key.session_id == sid)
                else {
                    return false;
                };
                m.proof.scope == *scope
                    && m.proof.current(inner, sid)
                    && cache.entries.get(&m.key).is_some_and(|e| {
                        e.write_seq == m.seq && e.identity == m.identity && e.archive.is_some()
                    })
                    && windows.active.iter().any(|w| {
                        w.identity == m.identity
                            && w.session_id == *sid
                            && w.pid == m.key.pid
                            && w.process_creation == m.key.process_creation
                            && w.boot == m.key.boot
                            && w.directory
                                .as_ref()
                                .is_none_or(|d| d == &scope.project.directory)
                    })
                    && sessions.iter().any(|s| {
                        s.agent_type == crate::session::AgentType::OpenCode
                            && s.id == *sid
                            && s.pid == m.key.pid
                            && s.project_path.is_empty()
                    })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::scan_bus;
    use serde_json::json;

    #[test]
    fn r3_archive_native_location_requires_exact_record_and_physical_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let dir = root.join("project");
        std::fs::create_dir(&dir).unwrap();
        let native = json!({"data":{"id":"s","projectID":"p","location":{"directory":dir}}});
        let p = Project::bind(Project::fields(&native, "s").unwrap(), true, true).unwrap();
        assert!(Project::fields(&native, "other").is_none());
        for id in [json!(""), json!(" p"), Value::Null] {
            let mut bad = native.clone();
            bad["data"]["projectID"] = id;
            assert!(Project::fields(&bad, "s").is_none());
        }
        let link = root.join("alias");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(physical(link.to_str().unwrap()).is_none());
        assert!(physical("project").is_none());
        std::fs::rename(&dir, root.join("old")).unwrap();
        std::fs::create_dir(&dir).unwrap();
        assert_ne!(physical(&p.directory), Some(p.physical));
    }

    #[test]
    fn r3_archive_explicit_even_with_registered_credentials_has_no_project() {
        let tmp = tempfile::tempdir().unwrap();
        let native = json!({"data":{"id":"s","projectID":"p","location":{"directory":tmp.path().canonicalize().unwrap()}}});
        let fields = Project::fields(&native, "s").unwrap();
        assert!(Project::bind(fields.clone(), true, false).is_none());
        assert!(Project::bind(fields.clone(), true, true).is_some());
        assert!(Project::bind(fields, false, true).is_none());
    }

    fn seed(hub: &NativeHub, windows: &OpenCodeWindows) -> HashSet<(WindowsDisplayKey, u64)> {
        stage(hub, windows)
            .into_iter()
            .map(|(key, seq, proof)| {
                proof.publish_if_current(
                    &hub.inner,
                    key.clone(),
                    seq,
                    Instant::now() + WINDOWS_DISPLAY_PREFETCH_TIMEOUT,
                );
                (key, seq)
            })
            .collect()
    }

    fn stage(hub: &NativeHub, windows: &OpenCodeWindows) -> Vec<(WindowsDisplayKey, u64, Proof)> {
        let mut staged = Vec::new();
        for w in &windows.active {
            let key = WindowsDisplayKey::from_opened(&w.opened()).unwrap();
            let mut start = hub.inner.windows_display_prefetch_start(&key);
            start.archive_pending = true;
            let generation = WindowsDisplayGeneration {
                runtime: RuntimeKey {
                    service_id: "svc".into(),
                    pid: 5,
                    started_at_ms: 99,
                },
                peer: Some(VerifiedPeer {
                    pid: 5,
                    address: "127.0.0.1:4444".parse().unwrap(),
                    creation: 101,
                }),
                service_creation: 101,
            };
            let proof = Proof {
                claimed: false,
                issued: Instant::now(),
                scope: Scope {
                    generation: generation.clone(),
                    credential: "credential".into(),
                    version: "v".into(),
                    project: Project {
                        id: "p".into(),
                        directory: "/project".into(),
                        physical: (1, 2),
                    },
                    membership: hub.inner.observation.membership_revision(&w.session_id),
                    listener: Listener::read(&hub.inner),
                    deletion: archive_epoch(),
                    members: windows.active.iter().map(|w| w.identity.clone()).collect(),
                },
            };
            let meta = board_display_metadata(
                &json!({"data":{"id":"s","projectID":"p"}}),
                "s",
                "/project",
                None,
            );
            hub.inner.remember_prefetched_windows_display_metadata(
                key.clone(),
                w.identity.clone(),
                generation,
                meta,
                &start,
            );
            let seq = hub.inner.windows_display_metadata.lock().unwrap().entries[&key].write_seq;
            staged.push((key, seq, proof));
        }
        staged
    }

    fn pending_peer_failure(during: bool) {
        let _guard = scan_bus::test_guard();
        scan_bus::reset_for_test();
        let frame = scan_bus::publish_window_fixture(&[(71, "a", "s")]);
        let hub = display_hub_for_prefetch_tests();
        let mut windows = frame.opencode_windows.clone();
        let mut sessions = frame.data.sessions.clone();
        let (key, seq, mut proof) = stage(&hub, &windows).pop().unwrap();
        let (release, held) = std::sync::mpsc::channel();
        let (sent, wait) = std::sync::mpsc::channel();
        let inner = hub.inner.clone();
        let deadline = Instant::now() + WINDOWS_DISPLAY_PREFETCH_TIMEOUT;
        let task = std::thread::spawn(move || {
            held.recv_timeout(Duration::from_secs(2)).unwrap();
            proof.issued = Instant::now();
            proof.publish_if_current(&inner, key, seq, deadline);
            let _ = sent.send(());
        });
        let signal = release.clone();
        let batch = Batch::freeze(&hub.inner, archive_epoch());
        let failed = hub.merge_archive_with(
            &mut sessions,
            &mut windows,
            batch.clone(),
            move |_, _, _| {
                if during {
                    signal.send(()).unwrap();
                    wait.recv_timeout(Duration::from_secs(1)).unwrap();
                }
                false
            },
            |_, _, _, _| panic!("unverified peer"),
        );
        if !during {
            release.send(()).unwrap();
        }
        task.join().unwrap();
        let restored = hub.merge_archive_with(
            &mut sessions,
            &mut windows,
            batch.clone(),
            |_, _, _| true,
            |_, _, _, _| Some(()),
        );
        let db = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&db).unwrap();
        let register = |scan: &ArchiveScan| {
            crate::database::dao::archive::register_current_conn(
                &db,
                &frame.data.sessions,
                &scan.verified(&hub, &frame.data.sessions, &frame.opencode_windows),
                scan.deletion,
                |_| true,
            )
        };
        assert_eq!(
            register(&failed),
            0,
            "failed hot check accepted pending proof"
        );
        assert_eq!(
            register(&restored),
            0,
            "previously rejected write sequence revived"
        );
        assert!(crate::database::dao::archive::query_archive_all_conn(&db).is_empty());
        seed(&hub, &windows);
        let fresh = hub.merge_archive_with(
            &mut sessions,
            &mut windows,
            batch,
            |_, _, _| true,
            |_, _, _, _| Some(()),
        );
        assert_eq!(register(&fresh), 1);
    }

    #[test]
    fn r3_archive_fix2_failure_after_publication_in_same_scan() {
        pending_peer_failure(true);
    }

    #[test]
    fn r3_archive_fix2_pending_completion_after_peer_failure() {
        pending_peer_failure(false);
    }

    #[test]
    fn r3_archive_one_shot_next_scan_rejects_replay_dead_hub_and_full_view() {
        let _guard = scan_bus::test_guard();
        scan_bus::reset_for_test();
        let frame = scan_bus::publish_window_fixture(&[(71, "b", "s")]);
        let hub = display_hub_for_prefetch_tests();
        let windows = &frame.opencode_windows;
        let sessions = &frame.data.sessions;
        // 冷读越过整批 300ms 才完成，原批次不等待。下一拍已是空会话的 Idle 节拍。
        let checked = seed(&hub, windows);
        {
            let mut cache = hub.inner.windows_display_metadata.lock().unwrap();
            for entry in cache.entries.values_mut() {
                entry.archive.as_mut().unwrap().issued -=
                    crate::adapter::cadence::Mode::Idle.interval();
            }
        }
        let now = Instant::now();
        let empty = HashSet::new();
        assert!(hub.take_archive(windows, now, &empty).members.is_empty());
        let mut scan = hub.take_archive(windows, now, &checked);
        assert!(hub.take_archive(windows, now, &checked).members.is_empty());
        assert_eq!(
            scan.verified(&hub, sessions, windows),
            [("s", 71, "/project")]
        );
        assert!(scan
            .verified(&display_hub_for_prefetch_tests(), sessions, windows)
            .is_empty());
        assert!(scan.verified(&hub, &[], windows).is_empty());
        assert!(sessions[0].project_path.is_empty());
        let issued = scan.members[0].proof.issued;
        scan.members[0].proof.issued = Instant::now() - handoff_ttl();
        assert!(scan.verified(&hub, sessions, windows).is_empty());
        scan.members[0].proof.issued = issued;
        {
            let _busy = hub.inner.windows_display_metadata.lock().unwrap();
            assert!(scan.verified(&hub, sessions, windows).is_empty());
        }
        let m = &scan.members[0];
        let meta = board_display_metadata(
            &json!({"data":{"id":"s","projectID":"p"}}),
            "s",
            "/project",
            None,
        );
        hub.inner.remember_windows_display_metadata(
            m.key.clone(),
            m.identity.clone(),
            m.proof.scope.generation.clone(),
            meta,
        );
        assert!(scan.verified(&hub, sessions, windows).is_empty());
        assert!(hub.take_archive(windows, now, &checked).members.is_empty());
    }

    #[test]
    fn r3_archive_all_same_sid_members_or_no_registration() {
        let _guard = scan_bus::test_guard();
        scan_bus::reset_for_test();
        let frame = scan_bus::publish_window_fixture(&[(71, "a", "s"), (72, "b", "s")]);
        let hub = display_hub_for_prefetch_tests();
        let windows = &frame.opencode_windows;
        let sessions = &frame.data.sessions;
        let start = Instant::now();
        seed(&hub, windows);
        let mut scan = hub.take_archive(windows, start, &HashSet::new());
        assert_eq!(scan.verified(&hub, sessions, windows).len(), 1);
        let mut mixed = sessions.clone();
        mixed[1].project_path = "/other".into();
        assert!(scan.verified(&hub, &mixed, windows).is_empty());
        let orig = scan.members[1].proof.clone();
        for change in 0..11 {
            let p = &mut scan.members[1].proof;
            *p = orig.clone();
            match change {
                0 => p.scope.project.id.push('2'),
                1 => p.scope.project.directory.push('2'),
                2 => p.scope.project.physical.1 += 1,
                3 => p.scope.generation.service_creation += 1,
                4 => p
                    .scope
                    .generation
                    .peer
                    .as_mut()
                    .unwrap()
                    .address
                    .set_port(1),
                5 => p.scope.generation.runtime.pid += 1,
                6 => p.scope.credential.clear(),
                7 => p.scope.listener.0[2] += 1,
                8 => p.scope.membership += 1,
                9 => p.scope.deletion += 1,
                _ => p.issued -= handoff_ttl(),
            }
            assert!(
                scan.verified(&hub, sessions, windows).is_empty(),
                "{change}"
            );
        }
        scan.members.pop();
        assert!(scan.verified(&hub, sessions, windows).is_empty());
    }

    #[test]
    fn r3_archive_failed_read_and_listener_rollover_retire_claims() {
        let _guard = scan_bus::test_guard();
        scan_bus::reset_for_test();
        let frame = scan_bus::publish_window_fixture(&[(71, "b", "s")]);
        let hub = NativeHub::build(
            DeviceStore::memory(),
            DiscoveryInput {
                state_file: "unused".into(),
                home: "unused".into(),
            },
            Arc::new(|_| None),
            None,
            None,
            Arc::default(),
        );
        let windows = &frame.opencode_windows;
        let sessions = &frame.data.sessions;
        for failure in [true, false] {
            let start = Instant::now();
            seed(&hub, windows);
            let scan = hub.take_archive(windows, start, &HashSet::new());
            assert_eq!(scan.verified(&hub, sessions, windows).len(), 1);
            let m = &scan.members[0];
            if failure {
                let read = hub.inner.windows_display_prefetch_start(&m.key);
                hub.inner.handle_display_failure(
                    &m.key,
                    &read,
                    WindowsDisplayReadError::unresolved(read_busy()),
                );
            } else {
                hub.inner.http_bound_stopped.fetch_add(1, Ordering::SeqCst);
            }
            assert!(scan.verified(&hub, sessions, windows).is_empty());
        }
    }

    #[test]
    fn r3_archive_fix1_delete_before_queued_read_never_refills() {
        use crate::database::dao::archive::{
            delete_archive_conn, query_archive_all_conn, ArchiveDeleteTarget,
        };
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let hub = display_hub_for_prefetch_tests();
        let rows = [crate::services::opencode_native::actions::session_card(
            "s", "",
        )];
        let verified = [("s", 0, "/project")];
        let register = |epoch| {
            crate::database::dao::archive::register_current_conn(
                &conn,
                &rows,
                &verified,
                epoch,
                |_| true,
            )
        };
        let window = WindowsOpened {
            session_id: "s".into(),
            directory: None,
            identity: "w".into(),
            pid: 7,
            process_creation: 100,
            boot: Some("b".into()),
        };
        let queue = || {
            let mut batch = Batch::freeze(&hub.inner, archive_epoch());
            Arc::make_mut(&mut batch.groups).insert(
                "s".into(),
                (
                    hub.inner.observation.membership_revision("s"),
                    vec!["w".into()],
                ),
            );
            let mut cache = WindowsDisplayMetadataCache::default();
            let (_, _, mut target) = cache
                .queue_due_targets(std::slice::from_ref(&window))
                .pop()
                .unwrap();
            target.archive = Some(batch);
            target
        };
        assert_eq!(register(archive_epoch()), 1);
        for clear in [false, true] {
            let old = query_archive_all_conn(&conn).pop().unwrap();
            let queued = queue();
            let target = ArchiveDeleteTarget {
                agent_type: "opencode".into(),
                session_id: "s".into(),
                instance_key: None,
                project_path: Some(old.project_path),
                expected_last_seen: Some(old.last_seen),
            };
            assert_eq!(delete_archive_conn(&conn, (!clear).then_some(&target)), 1);
            let stale = Read::begin(&hub.inner, &queued).unwrap();
            assert_eq!(
                register(stale.deletion),
                0,
                "queued read was assigned the post-delete epoch"
            );
            assert!(query_archive_all_conn(&conn).is_empty());
            let fresh = Read::begin(&hub.inner, &queue()).unwrap();
            assert_eq!(register(fresh.deletion), 1);
        }
    }

    #[tokio::test]
    async fn r3_archive_fix1_blocked_terminal_check_never_signs_after_timeout() {
        let deadline = Instant::now() + WINDOWS_DISPLAY_PREFETCH_TIMEOUT;
        let completed = tokio::time::timeout_at(
            deadline.into(),
            archive_io(deadline, || {
                std::thread::sleep(WINDOWS_DISPLAY_PREFETCH_TIMEOUT + Duration::from_millis(50));
                Some(())
            }),
        )
        .await
        .ok()
        .flatten();
        assert!(
            completed.is_none(),
            "blocking verification crossed the network deadline"
        );
    }

    #[tokio::test]
    async fn r3_archive_fix1_no_per_window_full_file_views() {
        use crate::monitor::opencode_observation::scope_counts::FILE_VIEWS;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let hub = NativeHub::build(
            DeviceStore::memory(),
            DiscoveryInput {
                state_file: dir.join("unused"),
                home: dir.clone(),
            },
            Arc::new(|_| None),
            None,
            None,
            Arc::default(),
        );
        let mut batch = Batch::freeze(&hub.inner, archive_epoch());
        Arc::make_mut(&mut batch.groups).insert(
            "s".into(),
            (
                hub.inner.observation.membership_revision("s"),
                vec!["a".into(), "b".into()],
            ),
        );
        let native = json!({"data":{"id":"s","projectID":"p","location":{"directory":dir}}});
        let mut calls = Vec::new();
        for (pid, identity, mutate) in [(71, "a", false), (72, "b", false), (71, "a", true)] {
            let target = WindowsDisplayPrefetchTarget {
                archive: Some(batch.clone()),
                archive_deadline: Instant::now() + WINDOWS_DISPLAY_PREFETCH_TIMEOUT,
                session_id: "s".into(),
                identity: identity.into(),
                pid,
                process_creation: 10,
                boot: "b".into(),
                directory: None,
            };
            let read = Read::begin(&hub.inner, &target).unwrap();
            let project =
                Project::bind(Project::fields(&native, "s").unwrap(), true, true).unwrap();
            let inner = hub.inner.clone();
            let descriptor = ServiceDescriptor {
                runtime: RuntimeKey {
                    service_id: "svc".into(),
                    pid: 5,
                    started_at_ms: 99,
                },
                endpoint: "http://127.0.0.1:4444".parse().unwrap(),
                password: String::new(),
                version: "v".into(),
                explicit: false,
            };
            let generation = WindowsDisplayGeneration {
                runtime: descriptor.runtime.clone(),
                service_creation: 101,
                peer: Some(VerifiedPeer {
                    pid: 5,
                    address: "127.0.0.1:4444".parse().unwrap(),
                    creation: 101,
                }),
            };
            let count = archive_io(read.deadline, move || {
                let before = FILE_VIEWS.with(|n| n.get());
                let mut verified = false;
                let proof =
                    read.finish(&inner, &target, &descriptor, &generation, project, || {
                        verified = true;
                        if mutate {
                            // 空隔离观察源，故意多走一次全组核验，验证线程内计数能识别该回归。
                            let _ = inner
                                .observation
                                .windows_write_set_checked(&inner.input.home, "s");
                        }
                        true
                    })?;
                assert!(verified && proof.scope.members.len() == 2 && proof.current(&inner, "s"));
                Some(FILE_VIEWS.with(|n| n.get()) - before)
            })
            .await
            .expect("valid member must reach successful terminal verification");
            calls.push(count);
        }
        assert_eq!(calls, [0, 0, 1]);
    }

    #[test]
    fn r3_archive_fix1_hot_directory_aba_needs_a_new_read() {
        let _guard = scan_bus::test_guard();
        scan_bus::reset_for_test();
        let frame = scan_bus::publish_window_fixture(&[(71, "a", "s")]);
        let hub = display_hub_for_prefetch_tests();
        hub.set_windows_display_prefetch_test_response_for_tests(Duration::ZERO, None, "idle");
        let mut windows = frame.opencode_windows.clone();
        let mut sessions = frame.data.sessions.clone();
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let dir = root.join("project");
        std::fs::create_dir(&dir).unwrap();
        let original = physical(dir.to_str().unwrap()).unwrap();
        let install = || {
            seed(&hub, &frame.opencode_windows);
            let mut cache = hub.inner.windows_display_metadata.lock().unwrap();
            let project = &mut cache
                .entries
                .values_mut()
                .next()
                .unwrap()
                .archive
                .as_mut()
                .unwrap()
                .scope
                .project;
            project.directory = dir.to_str().unwrap().into();
            project.physical = original;
        };
        install();
        let mut scan = || {
            hub.merge_archive_with(
                &mut sessions,
                &mut windows,
                Batch::freeze(&hub.inner, archive_epoch()),
                |_, _, _| true,
                |proof, _, _, _| {
                    let p = &proof.scope.project;
                    (physical(&p.directory)? == p.physical).then_some(())
                },
            )
        };
        std::fs::rename(&dir, root.join("original")).unwrap();
        std::fs::create_dir(&dir).unwrap();
        assert!(scan().members.is_empty());
        std::fs::remove_dir(&dir).unwrap();
        std::fs::rename(root.join("original"), &dir).unwrap();
        assert!(
            scan().members.is_empty(),
            "old evidence revived after directory ABA"
        );
        install();
        let recovered = scan();
        assert_eq!(recovered.verified(&hub, &sessions, &windows).len(), 1);
        assert_eq!(hub.windows_display_prefetch_test_hits_for_tests(), 0);
        hub.clear_windows_display_prefetch_test_response_for_tests();
    }

    #[test]
    fn r3_archive_fix1_peer_failure_and_late_negative_do_not_revoke_replacement() {
        let _guard = scan_bus::test_guard();
        scan_bus::reset_for_test();
        let frame = scan_bus::publish_window_fixture(&[(71, "a", "s")]);
        let hub = display_hub_for_prefetch_tests();
        let mut windows = frame.opencode_windows.clone();
        let mut sessions = frame.data.sessions.clone();
        let batch = Batch::freeze(&hub.inner, archive_epoch());
        seed(&hub, &windows);
        let rejected = hub.merge_archive_with(
            &mut sessions,
            &mut windows,
            batch.clone(),
            |_, _, _| false,
            |_, _, _, _| panic!("unverified original peer"),
        );
        assert!(rejected.members.is_empty());
        let restored = hub.merge_archive_with(
            &mut sessions,
            &mut windows,
            batch.clone(),
            |_, _, _| true,
            |_, _, _, _| Some(()),
        );
        assert!(restored.members.is_empty());
        let old = seed(&hub, &windows);
        let changed = windows.clone();
        let source = hub.inner.clone();
        let scan = hub.merge_archive_with(
            &mut sessions,
            &mut windows,
            batch,
            |_, _, _| true,
            move |_, _, _, _| {
                let replacement = NativeHub {
                    inner: source.clone(),
                };
                seed(&replacement, &changed);
                None
            },
        );
        assert_eq!(scan.members.len(), 1);
        let m = &scan.members[0];
        assert!(!old.contains(&(m.key.clone(), m.seq)));
        assert_eq!(scan.verified(&hub, &sessions, &windows).len(), 1);
    }

    #[test]
    fn r3_archive_fix1_slow_archive_does_not_starve_either_hot_title() {
        let _guard = scan_bus::test_guard();
        scan_bus::reset_for_test();
        let frame = scan_bus::publish_window_fixture(&[(71, "a", "s"), (72, "b", "s")]);
        let hub = display_hub_for_prefetch_tests();
        let mut windows = frame.opencode_windows.clone();
        let mut sessions = frame.data.sessions.clone();
        seed(&hub, &windows);
        for e in hub
            .inner
            .windows_display_metadata
            .lock()
            .unwrap()
            .entries
            .values_mut()
        {
            e.metadata.title = Some("hot".into());
        }
        let now = Instant::now();
        let scan = hub.merge_archive_with(
            &mut sessions,
            &mut windows,
            Batch::freeze(&hub.inner, archive_epoch()),
            |_, _, _| true,
            |_, _, _, _| {
                std::thread::sleep(Duration::from_millis(650));
                Some(())
            },
        );
        assert!(now.elapsed() < Duration::from_millis(550));
        assert!(scan.members.is_empty());
        assert_eq!(
            sessions
                .iter()
                .filter(|s| s.title.as_deref() == Some("hot"))
                .count(),
            2
        );
    }

    #[test]
    fn r3_archive_slow_failed_display_does_not_block_or_issue_evidence() {
        let _serial = crate::services::opencode_native::windows_projection_test_serial_for_tests();
        let _guard = scan_bus::test_guard();
        scan_bus::reset_for_test();
        let frame = scan_bus::publish_window_fixture(&[(71, "a", "s")]);
        let hub = display_hub_for_prefetch_tests();
        hub.set_windows_display_prefetch_test_response_for_tests(
            Duration::from_millis(650),
            Some("title".into()),
            "idle",
        );
        let mut windows = frame.opencode_windows.clone();
        let mut sessions = frame.data.sessions.clone();
        let start = Instant::now();
        let scan = hub.merge_board_for_archive(&mut sessions, &mut windows, archive_epoch());
        assert!(start.elapsed() < Duration::from_millis(550));
        assert!(scan.members.is_empty());
        assert_eq!(hub.windows_display_prefetch_test_hits_for_tests(), 1);
        hub.clear_windows_display_prefetch_test_response_for_tests();
    }
}
