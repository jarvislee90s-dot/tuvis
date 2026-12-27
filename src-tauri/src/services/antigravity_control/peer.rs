#[cfg(any(target_os = "macos", windows))]
mod service_lock;

pub(crate) use crate::monitor::hook_listener::cli_root::ConfigRoot;

#[cfg(target_os = "macos")]
mod macos;

#[cfg(any(windows, target_os = "macos"))]
mod owners;
#[cfg(any(windows, target_os = "macos"))]
pub(crate) use owners::{delivery_peers, unique_owner};

#[cfg(any(windows, test))]
mod windows;
#[cfg(windows)]
use windows as platform;
#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) async fn resolve(
    _: &crate::monitor::antigravity::statusline::ViewFrame,
    _: &std::path::Path,
) -> Result<Peer, &'static str> {
    Err("peer_unverified")
}

#[cfg(any(windows, target_os = "macos"))]
use crate::services::antigravity_quota::VerifiedCli;
use crate::services::antigravity_remote::service_health::{
    diagnose, Announcement, AuthProbe, Diagnosis, Observation, ServiceProbe, WindowObservation,
};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
#[cfg(any(windows, target_os = "macos"))]
use std::process::Stdio;
#[cfg(any(windows, target_os = "macos"))]
use std::time::Duration;
#[cfg(any(windows, target_os = "macos"))]
use tokio::{io::AsyncReadExt, process::Command};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProcessKey {
    pub pid: u32,
    pub born: u64,
}
#[derive(Clone, Debug)]
pub(crate) struct Peer {
    pub view: ProcessKey,
    pub service: ProcessKey,
    pub binding: PeerBinding,
    pub facts: ContractFacts,
    pub root: String,
    pub cwd: PathBuf,
}

use super::trace::{Outcome, Trace};
use crate::services::antigravity_quota::ProgramStamp;
#[cfg(target_os = "macos")]
use macos as platform;

/// 契约与记录的可读性随观察改变。它们会关闭新的写入资格，但不改变原动作归属。
impl PartialEq for Peer {
    fn eq(&self, other: &Self) -> bool {
        self.view == other.view
            && self.service == other.service
            && self.binding == other.binding
            && self.root == other.root
            && self.cwd == other.cwd
    }
}
impl Eq for Peer {}

#[derive(Clone, Debug, Default)]
pub(crate) struct ContractFacts {
    /// 一次 CodeDirectory 读取失败只影响当前契约，不参与代际或票据身份。
    pub migration_verified: bool,
    pub interactive: Option<bool>,
    pub record: Option<bool>,
    pub current_input: Option<(u64, i64)>,
    /// 仅用于发票与写前复核。原动作的回读归属仍由 Peer 的稳定部分决定。
    pub window: WindowFacts,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct WindowFacts {
    pub install_epoch: Option<u64>,
    pub config_revision: Option<String>,
    pub record_id: Option<String>,
    pub input_order: Option<u64>,
    pub refusal: Option<&'static str>,
}

/// 只参与本次强绑定与票据身份。业务等待的稳定范围不含服务代际。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PeerBinding {
    pub generation: u64,
    pub frame_after: u64,
    pub installed: ProgramStamp,
    pub mapped: ProgramStamp,
    pub addr: SocketAddr,
    pub client_version: semver::Version,
    pub service_version: semver::Version,
    pub config: PathBuf,
    pub config_identity: Option<ConfigRoot>,
    pub service_lock: Option<ProgramStamp>,
    mapped_path: PathBuf,
    #[cfg(target_os = "macos")]
    exec: Option<service_lock::ExecutionPair>,
    // 旧账本工作区键仍使用原编码，实时资格还需核对目录实际对象。
    #[cfg(windows)]
    pub workspace_id: Option<crate::monitor::hook_listener::cli_root::DirectoryId>,
}

#[cfg(any(test, all(windows, debug_assertions, feature = "agy-r6-windows-flow")))]
impl PeerBinding {
    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        Self::fixture_with_stamp(ProgramStamp::default())
    }

    pub(crate) fn fixture_with_stamp(stamp: ProgramStamp) -> Self {
        Self {
            generation: 1,
            frame_after: 0,
            installed: stamp,
            mapped: stamp,
            addr: ([127, 0, 0, 1], 4123).into(),
            client_version: semver::Version::new(1, 6, 1),
            service_version: semver::Version::new(1, 6, 1),
            config: "/fixture".into(),
            config_identity: None,
            service_lock: None,
            mapped_path: PathBuf::new(),
            #[cfg(target_os = "macos")]
            exec: None,
            #[cfg(windows)]
            workspace_id: None,
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) async fn resolve(
    frame: &crate::monitor::antigravity::statusline::ViewFrame,
    cwd: &Path,
) -> Result<Peer, &'static str> {
    let trace = Trace::current();
    let span = trace.begin("A3.04");
    let Some(root) = ConfigRoot::current() else {
        span.end(Outcome::Blocked, "root_changed");
        return Err("root_changed");
    };
    // 签票、登记和启动各次独立执行，不能借另一条请求在途的早期观察。
    let peer = tokio::time::timeout(
        Duration::from_secs(7),
        Box::pin(async {
            let cli = crate::services::antigravity_quota::signed_program()
                .await
                .map_err(|_| "image_unverified")?;
            let version = crate::services::antigravity_quota::cli_version(&cli.path)
                .await
                .map_err(|_| "image_unverified")?;
            let (first, _) = match status(&cli, &version).await {
                Ok(current) => current,
                Err(probe) => {
                    // 服务本身的诊断仍由 status 和桌面健康检查给出。仅在独立负证
                    // 和两个参数类别均明确时，手机提示留在原窗，不暗示重启可修复。
                    if matches!(
                        probe,
                        ServiceProbe::Inactive
                            | ServiceProbe::Malformed
                            | ServiceProbe::Unreachable
                    ) && is_magpie_window(frame)
                        && platform::independent_window(frame, cwd, &cli)
                            .await
                            .is_some()
                        && root.is_current()
                        && is_magpie_window(frame)
                    {
                        return Err("magpie_standalone");
                    }
                    return Err(probe_reason(probe));
                }
            };
            if first.config != root {
                return Err("config_root_unverified");
            }
            let service = ProcessKey {
                pid: first.pid,
                born: first.born,
            };
            #[cfg(target_os = "macos")]
            let exec = service_lock::execution_pair(frame.pid, service.pid);
            let lock = service_lock::observe(&root, &service).await;
            let (mut peer, _) = platform::inspect(frame, cwd, &cli, &first)
                .await
                .map_err(|e| match e {
                    InspectionError::Service(probe) => probe_reason(probe),
                    InspectionError::Disconnected => disconnected_reason(frame),
                    InspectionError::OldFrame | InspectionError::Window => "peer_unverified",
                })?;
            if lock.is_some()
                && lock == service_lock::observe(&root, &peer.service).await
                && still_observed(&first)
            {
                #[cfg(target_os = "macos")]
                {
                    peer.binding.exec = exec.filter(|pair| {
                        service_lock::execution_pair(peer.view.pid, peer.service.pid).as_ref()
                            == Some(pair)
                    });
                    if peer.binding.exec.is_none() {
                        return Ok(peer);
                    }
                }
                peer.binding.service_lock = lock;
            }
            Ok(peer)
        }),
    )
    .await
    .unwrap_or(Err("probe_timeout"));
    match &peer {
        Ok(_) => span.ok(),
        Err(reason) => span.end(Outcome::Blocked, reason),
    }
    peer
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) fn lock_current(peer: &Peer) -> bool {
    service_lock::current(peer)
}

/// 普通读取只取定根证据。Windows 的资源使用者枚举限已授权的提交和最终复核。
pub(crate) fn verify_write_root(peer: &Peer) -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    return service_lock::verify_write(peer);
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = peer;
        false
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn record_contract(peer: &mut Peer, order: u64) -> Option<bool> {
    let dir = peer.binding.config.as_path();
    let config = peer.binding.config_identity.as_ref()?;
    if !config.is_current() || !config.matches_dir(dir) {
        return None;
    }
    let root = peer.root.as_str();
    use crate::monitor::antigravity::transcript;
    let target = super::receipt::Target {
        dir,
        root,
        form: crate::session::ProcessForm::Cli,
        scope: "",
        view: "",
    };
    let span = Trace::current().begin("A4.01");
    let Some((record_id, text)) = super::receipt::read(&target) else {
        span.end(Outcome::Unknown, "record_untrusted");
        return None;
    };
    span.ok();
    peer.facts.window.record_id = Some(record_id);
    if !config.is_current() {
        return None;
    }
    let steps = Trace::current().begin("A4.02");
    let record = match transcript::normalize_jsonl(
        text.as_bytes(),
        0,
        transcript::RecordScope {
            root,
            form: target.form,
        },
        transcript::ScanLimits::default(),
    ) {
        Ok(record) if !record.partial_tail => {
            steps.ok();
            record
        }
        Ok(_) => {
            steps.end(Outcome::Unknown, "partial_tail");
            return None;
        }
        Err(transcript::RecordError::BudgetExceeded) => {
            steps.end(Outcome::Unknown, "record_untrusted");
            return None;
        }
        Err(_) => {
            steps.end(Outcome::Blocked, "record_untrusted");
            return Some(false);
        }
    };
    let last_input = record
        .steps
        .iter()
        .filter(|step| transcript::step_type(&step.value) == "USER_INPUT")
        .max_by_key(|step| step.index)?;
    let row = &last_input.value;
    if !transcript::completed(row) {
        return None;
    }
    if !transcript::new_completed_inputs(&record, last_input.first_start)
        .is_ok_and(|v| v.len() == 1)
    {
        return Some(false);
    }
    // 秒级摘要不提供输入身份。按平台原始精度比较正式步骤与 helper 出生顺序。
    let created = chrono::DateTime::parse_from_rfc3339(row.get("created_at")?.as_str()?).ok()?;
    let created_raw = platform_order(created.with_timezone(&chrono::Utc))?;
    if created_raw > order
        || record.steps.iter().any(|step| {
            if step.index <= last_input.index {
                return false;
            }
            let status = transcript::text(&step.value, "status").unwrap_or_default();
            let ty = transcript::step_type(&step.value);
            let state = crate::monitor::antigravity::current::classify(status, ty, None);
            state.reason().is_some()
                || state == crate::monitor::antigravity::current::State::Running
                || matches!(ty, "USER_MESSAGE" | "USER_INPUT")
                || (ty == "MESSAGE" && transcript::text(&step.value, "role") == Some("user"))
        })
    {
        return None;
    }
    if peer.binding.client_version != peer.binding.service_version {
        // 异版必须有原窗、本代的正式输入。历史上同文、无时间或旧代都不能迁移证明。
        if created_raw <= peer.binding.frame_after.max(peer.view.born)
            || created_raw > order
            || row.get("source")?.as_str()? != "USER_EXPLICIT"
            || !matches!(
                row.get("status")?.as_str()?,
                "DONE" | "CORTEX_STEP_STATUS_DONE"
            )
            || !matches!(transcript::project_user_input(row), transcript::UserProjection::Wrapped(body) if !body.trim().is_empty())
        {
            return None;
        }
        let reply = record
            .steps
            .iter()
            .filter(|step| {
                step.index > last_input.index
                    && step.first_start > last_input.first_start
                    && matches!(
                        transcript::step_type(&step.value),
                        "PLANNER_RESPONSE" | "ASSISTANT_MESSAGE"
                    )
                    && step
                        .value
                        .get("thought")
                        .and_then(serde_json::Value::as_bool)
                        != Some(true)
            })
            .max_by_key(|step| step.index)?;
        let sent =
            chrono::DateTime::parse_from_rfc3339(reply.value.get("created_at")?.as_str()?).ok()?;
        if !transcript::completed(&reply.value)
            || transcript::visible_text(&reply.value)?.trim().is_empty()
            || sent < created
            || platform_order(sent.with_timezone(&chrono::Utc))? > order
        {
            return None;
        }
    }
    peer.facts.current_input = Some((last_input.index, created.timestamp()));
    peer.facts.window.input_order = Some(created_raw);
    Some(true)
}

/// 慢观察之后重新打开同根记录。文件身份不随追加变化，回合与输入顺序单独核对。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn record_still_current(peer: &Peer, order: u64) -> bool {
    let mut latest = peer.clone();
    latest.facts = Default::default();
    peer.facts.record == Some(true)
        && record_contract(&mut latest, order) == Some(true)
        && latest.facts.window.record_id == peer.facts.window.record_id
        && latest.facts.current_input == peer.facts.current_input
        && latest.facts.window.input_order == peer.facts.window.input_order
}

impl Peer {
    /// 状态行发布进程的创建时间必须晚于当前服务。按平台原始精度比较，
    /// 重连后即使 TCP 稳定也不能沿用旧服务期间的会话帧。
    pub(crate) fn accepts_order(&self, order: u64) -> bool {
        self.service.born != 0 && order > self.service.born.max(self.binding.frame_after)
    }
}

/// 同对象的并发只读核验合并：重叠请求共享一次在途核验结果，不返回临时繁忙，
/// 也不跨时刻缓存（核验结束即移除，下一次调用重新核实）。最终发送前仍由
/// dispatch 独立复核关键身份与运行条件。
#[cfg(test)]
pub(crate) struct Flights<T> {
    map: std::sync::Arc<
        std::sync::Mutex<
            std::collections::HashMap<String, tokio::sync::watch::Receiver<Option<T>>>,
        >,
    >,
}

#[cfg(test)]
impl<T: Clone + Send + Sync + 'static> Flights<T> {
    pub(crate) fn new() -> Self {
        Self {
            map: std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        }
    }

    /// 同一 `key` 的重叠调用只执行一次 `work`；结果广播给所有等待者。
    /// 任务被取消/panic 时返回 `on_failure`，不缓存失败。
    pub(crate) async fn run(
        &self,
        key: String,
        on_failure: T,
        work: impl std::future::Future<Output = T> + Send + 'static,
    ) -> T {
        let entry = {
            let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
            map.retain(|_, rx| rx.has_changed().is_ok());
            if let Some(rx) = map.get(&key) {
                rx.clone()
            } else {
                let (tx, rx) = tokio::sync::watch::channel(None);
                map.insert(key.clone(), rx.clone());
                let shared = self.map.clone();
                let owned_key = key.clone();
                let trace = Trace::current();
                tokio::spawn(async move {
                    let result = trace.request(work).await;
                    let _ = tx.send(Some(result.clone()));
                    let mut map = shared.lock().unwrap_or_else(|e| e.into_inner());
                    map.remove(&owned_key);
                });
                rx
            }
        };
        let mut rx = entry;
        loop {
            if let Some(value) = rx.borrow().clone() {
                return value;
            }
            if rx.changed().await.is_err() {
                return on_failure;
            }
        }
    }
}

#[cfg(test)]
#[test]
fn agy_p4_t06_filetime() {
    assert!(!same_birth(77, 1_000_000_001, 77, 1_000_000_002));
    assert!(!same_birth(77, 5, 78, 5));
    assert!(same_birth(77, 5, 77, 5));
    assert!(!same_birth(0, 5, 0, 5));
    assert!(!same_birth(77, 0, 77, 0));
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(Clone, PartialEq, Eq)]
struct Status {
    config: ConfigRoot,
    generation: u64,
    frame_after: u64,
    pid: u32,
    born: u64,
    addr: SocketAddr,
    version: semver::Version,
    installed_version: semver::Version,
    mapped_path: PathBuf,
    mapped_stamp: ProgramStamp,
}

#[cfg(any(windows, target_os = "macos"))]
impl Status {
    fn binding(&self, cli: &VerifiedCli) -> Option<PeerBinding> {
        if !self.config.is_current() {
            return None;
        }
        Some(PeerBinding {
            generation: self.generation,
            frame_after: self.frame_after,
            installed: cli.stamp,
            mapped: self.mapped_stamp,
            addr: self.addr,
            client_version: self.installed_version.clone(),
            service_version: self.version.clone(),
            config: self.config.config_dir()?,
            config_identity: Some(self.config.clone()),
            service_lock: None,
            mapped_path: self.mapped_path.clone(),
            #[cfg(target_os = "macos")]
            exec: None,
            #[cfg(windows)]
            workspace_id: None,
        })
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn same_executable(path: &Path, name: &str) -> bool {
    let Some(expected) = path.to_str() else {
        return false;
    };
    #[cfg(windows)]
    return windows::same_executable(expected, name);
    #[cfg(not(windows))]
    return expected == name;
}

#[cfg(all(test, any(windows, target_os = "macos")))]
fn parse_status(raw: &str, path: &Path, version: &semver::Version) -> Option<(u32, SocketAddr)> {
    let result = parse_health_status(raw);
    let ann = result.announcement?;
    (same_executable(path, &ann.executable)
        && ann.version == version.to_string()
        && matches!(result.auth, AuthProbe::Ok | AuthProbe::Unavailable))
    .then_some((ann.pid, result.addr?))
}

#[cfg(any(windows, target_os = "macos"))]
fn platform_order(time: chrono::DateTime<chrono::Utc>) -> Option<u64> {
    #[cfg(windows)]
    return u64::try_from(time.timestamp_nanos_opt()? / 100)
        .ok()?
        .checked_add(116_444_736_000_000_000);
    #[cfg(target_os = "macos")]
    u64::try_from(time.timestamp_micros()).ok()
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(Default)]
struct ServiceHistory {
    latest: u64,
    previous: Option<Status>,
    last_seen: u64,
}

#[cfg(any(windows, target_os = "macos"))]
static HISTORY: std::sync::LazyLock<std::sync::Mutex<ServiceHistory>> =
    std::sync::LazyLock::new(Default::default);

#[cfg(any(windows, target_os = "macos"))]
fn observe_generation(mut next: Status, started: u64) -> Option<Status> {
    let mut history = HISTORY.lock().ok()?;
    let now = platform_order(chrono::Utc::now())?;
    if let Some(last) = &history.previous {
        next.generation = last.generation;
        next.frame_after = last.frame_after;
        if *last != next {
            if started <= history.latest {
                return None;
            }
            next.generation = last.generation.checked_add(1)?;
            // 已存在的进程换端口、映像或回切时，旧帧可能晚于出生，须等变更后的逐窗发布。
            next.frame_after = if next.born > history.last_seen {
                next.born
            } else {
                now.max(history.last_seen)
            };
        }
    }
    history.latest = history.latest.max(started);
    history.last_seen = now.max(history.last_seen);
    history.previous = Some(next.clone());
    Some(next)
}

#[cfg(any(windows, target_os = "macos"))]
fn still_observed(status: &Status) -> bool {
    HISTORY
        .lock()
        .is_ok_and(|h| h.previous.as_ref() == Some(status))
}

#[cfg(any(windows, target_os = "macos"))]
async fn verified_status(
    cli: &VerifiedCli,
    installed_version: &semver::Version,
    out: &HealthStatusOutput,
) -> Option<Status> {
    use crate::monitor::hook_listener::view;
    let config = out.config.as_ref()?;
    let ann = out.announcement.as_ref()?;
    let addr = out.addr?;
    let version = semver::Version::parse(&ann.version).ok()?;
    if !same_executable(&cli.path, &ann.executable) || !cli.still_current() {
        return None;
    }
    let process = view::process(ann.pid)?;
    let previous;
    let image = if version == *installed_version {
        if !same_executable(&cli.path, process.exe.to_str()?) {
            return None;
        }
        cli
    } else {
        if version >= *installed_version {
            return None;
        }
        let path = platform::previous_path(ann.pid, &process.exe, cli).await?;
        previous = crate::services::antigravity_quota::signed_previous(cli, &path).await?;
        &previous
    };
    let (mapping, listener) = tokio::join!(
        platform::mapped(ann.pid, image),
        platform::listener_owned(ann.pid, addr)
    );
    mapping?;
    listener?;
    if view::process(ann.pid)? != process || !image.still_current() || !cli.still_current() {
        return None;
    }
    if !config.is_current() {
        return None;
    }
    observe_generation(
        Status {
            config: config.clone(),
            generation: 1,
            frame_after: process.born,
            pid: ann.pid,
            born: process.born,
            addr,
            version,
            installed_version: installed_version.clone(),
            mapped_path: image.path.clone(),
            mapped_stamp: image.stamp,
        },
        out.sample,
    )
}

#[cfg(any(windows, target_os = "macos"))]
async fn inspect_contract(
    mut peer: Peer,
    cli: &VerifiedCli,
    service_image: &VerifiedCli,
    order: u64,
) -> Option<Peer> {
    peer.facts.migration_verified = peer.binding.client_version == semver::Version::new(1, 6, 4)
        && peer.binding.service_version == semver::Version::new(1, 6, 1)
        && service_image.stamp == peer.binding.mapped
        && crate::services::antigravity_quota::migration_verified(cli, service_image).await;
    peer.facts.interactive = crate::services::antigravity_quota::interactive_contract(cli).await;
    peer.facts.record = record_contract(&mut peer, order);
    (cli.still_current() && service_image.still_current()).then_some(peer)
}

#[cfg(any(windows, target_os = "macos"))]
async fn output(mut cmd: Command) -> Option<String> {
    let mut child = cmd
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut buf = String::new();
    let mut pipe = child.stdout.take()?.take(65537);
    pipe.read_to_string(&mut buf).await.ok()?;
    if buf.len() > 65536 || !child.wait().await.ok()?.success() {
        return None;
    }
    Some(buf)
}

#[cfg(any(windows, target_os = "macos"))]
fn status_command(path: &Path, root: &ConfigRoot) -> Option<Command> {
    if !root.is_current() {
        return None;
    }
    let mut cmd = Command::new(path);
    root.apply(cmd.as_std_mut());
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    if crate::r6_harness::slow_service_probe() {
        cmd.args([
            "--exact",
            "shadow_slow_probe",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ]);
        return Some(cmd);
    }
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    cmd.current_dir(path.parent()?).args(health_status_args());
    Some(cmd)
}

#[cfg(any(windows, target_os = "macos"))]
async fn status(
    cli: &VerifiedCli,
    version: &semver::Version,
) -> Result<(Status, Option<u32>), ServiceProbe> {
    let out = run_health_status(cli).await;
    if out.probe != ServiceProbe::Running {
        return Err(out.probe);
    }
    match out.auth {
        AuthProbe::Timeout => return Err(ServiceProbe::AuthTimeout),
        AuthProbe::Rejected => return Err(ServiceProbe::AuthRejected),
        AuthProbe::Ok | AuthProbe::Unavailable => {}
    }
    let span = Trace::current().begin("A3.02");
    if let Some(identity) = verified_status(cli, version, &out).await {
        span.ok();
        Ok((identity, out.active_turns))
    } else {
        span.end(Outcome::Blocked, "image_unverified");
        Err(ServiceProbe::Malformed)
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn probe_reason(probe: ServiceProbe) -> &'static str {
    match probe {
        ServiceProbe::Changed => "service_changed",
        ServiceProbe::Inactive => "service_not_started",
        ServiceProbe::Starting => "service_starting",
        ServiceProbe::Unreachable => "service_unreachable",
        ServiceProbe::AuthTimeout => "auth_timeout",
        ServiceProbe::AuthRejected => "auth_rejected",
        ServiceProbe::Malformed => "service_unverified",
        ServiceProbe::Running => "peer_unverified",
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn is_magpie_window(frame: &crate::monitor::antigravity::statusline::ViewFrame) -> bool {
    use crate::adapter::antigravity::launch::{connected_launch, Launch};
    matches!(
        connected_launch(frame.pid, frame.born),
        Some(Launch::Settings { magpie: true, .. })
    )
}

#[cfg(any(windows, target_os = "macos"))]
fn disconnected_reason(frame: &crate::monitor::antigravity::statusline::ViewFrame) -> &'static str {
    use crate::adapter::antigravity::launch::{connected_launch, Launch};
    match connected_launch(frame.pid, frame.born) {
        Some(Launch::Settings { magpie: true, .. }) => "magpie_standalone",
        Some(_) => "window_not_connected",
        None => "peer_unverified",
    }
}

#[cfg(any(windows, target_os = "macos"))]
enum InspectionError {
    Window,
    Disconnected,
    OldFrame,
    Service(ServiceProbe),
}

/// 末次探测同时服务于严格绑定和诊断。保留其错误类别，禁止用上一次健康结果覆盖。
#[cfg(any(windows, target_os = "macos"))]
async fn recheck_service(
    cli: &VerifiedCli,
    first: &Status,
) -> Result<Option<u32>, InspectionError> {
    let (second, active) = status(cli, &first.installed_version)
        .await
        .map_err(InspectionError::Service)?;
    let span = Trace::current().begin("A3.03");
    if *first != second {
        span.end(Outcome::Blocked, "service_changed");
        return Err(InspectionError::Service(ServiceProbe::Changed));
    }
    span.ok();
    Ok(active)
}

#[cfg(any(windows, test))]
fn same_birth(pid: u32, born: u64, other_pid: u32, other_born: u64) -> bool {
    pid != 0 && born != 0 && pid == other_pid && born == other_born
}

// ---- R5 Task 02：独立共享服务健康检查（无需窗口状态帧） ----

/// 只读检查使用的官方子命令（必须保持只读：不启动、不停止、不发送）。
pub(crate) fn health_status_args() -> [&'static str; 2] {
    ["server", "status"]
}

#[derive(Clone, Debug)]
pub(crate) struct HealthStatusOutput {
    sample: u64,
    config: Option<ConfigRoot>,
    pub announcement: Option<Announcement>,
    pub probe: ServiceProbe,
    pub addr: Option<SocketAddr>,
    pub auth: AuthProbe,
    pub active_turns: Option<u32>,
}

impl HealthStatusOutput {
    fn failed(probe: ServiceProbe) -> Self {
        let auth = match probe {
            ServiceProbe::AuthTimeout => AuthProbe::Timeout,
            ServiceProbe::AuthRejected => AuthProbe::Rejected,
            _ => AuthProbe::Unavailable,
        };
        Self {
            sample: 0,
            config: None,
            announcement: None,
            probe,
            addr: None,
            auth,
            active_turns: None,
        }
    }
}

/// 宽松解析官方服务公告：保留具体失败原因，不把不匹配折叠成单一错误。
pub(crate) fn parse_health_status(raw: &str) -> HealthStatusOutput {
    let mut fields = std::collections::HashMap::new();
    let mut malformed = false;
    for line in raw.lines().map(str::trim).filter(|s| !s.is_empty()) {
        if let Some((k, v)) = line.split_once(':') {
            if fields
                .insert(k.trim().to_ascii_lowercase(), v.trim())
                .is_some()
            {
                malformed = true;
            }
        } else {
            malformed = true;
        }
    }
    let get = |k: &str| fields.get(&k.to_ascii_lowercase()).copied();
    let auth = match get("Auth").unwrap_or("").to_ascii_lowercase().as_str() {
        "ok" | "valid" | "verified" | "authenticated" => AuthProbe::Ok,
        "timeout" | "timed_out" | "timedout" => AuthProbe::Timeout,
        "rejected" | "denied" | "invalid" | "expired" | "failed" => AuthProbe::Rejected,
        _ if get("Auth").is_some() => return HealthStatusOutput::failed(ServiceProbe::Malformed),
        _ => AuthProbe::Unavailable,
    };
    if malformed {
        return HealthStatusOutput {
            sample: 0,
            config: None,
            announcement: None,
            probe: ServiceProbe::Malformed,
            addr: None,
            auth,
            active_turns: None,
        };
    }
    match get("Status").map(|s| s.to_ascii_lowercase()) {
        Some(s) if matches!(s.as_str(), "inactive" | "stopped") => {
            return HealthStatusOutput {
                sample: 0,
                config: None,
                announcement: None,
                probe: ServiceProbe::Inactive,
                addr: None,
                auth,
                active_turns: None,
            }
        }
        Some(s) if matches!(s.as_str(), "starting" | "initializing") => {
            return HealthStatusOutput {
                sample: 0,
                config: None,
                announcement: None,
                probe: ServiceProbe::Starting,
                addr: None,
                auth,
                active_turns: None,
            }
        }
        Some(s) if s == "running" => {}
        _ => return HealthStatusOutput::failed(ServiceProbe::Malformed),
    }
    if fields
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("transport") && *v != "tcp")
    {
        return HealthStatusOutput::failed(ServiceProbe::Malformed);
    }
    if get("Mode") != Some("local") {
        return HealthStatusOutput::failed(ServiceProbe::Malformed);
    }
    let Some(version) = get("Version").filter(|v| semver::Version::parse(v).is_ok()) else {
        return HealthStatusOutput::failed(ServiceProbe::Malformed);
    };
    let Some(executable) = get("Executable").filter(|v| !v.is_empty()) else {
        return HealthStatusOutput::failed(ServiceProbe::Malformed);
    };
    let Some(pid) = get("PID")
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|p| *p > 0)
    else {
        return HealthStatusOutput::failed(ServiceProbe::Malformed);
    };
    let Some(addr) = get("Address")
        .and_then(|v| v.strip_prefix("http://"))
        .and_then(|v| v.parse::<SocketAddr>().ok())
        .filter(|a| a.ip().is_loopback() && a.port() != 0)
    else {
        return HealthStatusOutput::failed(ServiceProbe::Malformed);
    };
    HealthStatusOutput {
        sample: 0,
        config: None,
        announcement: Some(Announcement {
            version: version.to_string(),
            executable: executable.to_string(),
            pid,
            status: "running".into(),
            mode: "local".into(),
        }),
        probe: ServiceProbe::Running,
        addr: Some(addr),
        auth,
        active_turns: get("Active turns").and_then(|v| v.parse::<u32>().ok()),
    }
}

/// 把官方检查命令的失败输出映射为可区分的原因（认证超时 ≠ 明确认证拒绝）。
pub(crate) fn classify_failure_text(raw: &str, timed_out: bool) -> (ServiceProbe, AuthProbe) {
    let text = raw.to_ascii_lowercase();
    if (text.contains("auth") || text.contains("token") || text.contains("credential"))
        && (text.contains("rejected")
            || text.contains("denied")
            || text.contains("invalid")
            || text.contains("expired")
            || text.contains("forbidden")
            || text.contains("unauthorized"))
    {
        return (ServiceProbe::AuthRejected, AuthProbe::Rejected);
    }
    if text.contains("could not verify shared cli server auth") {
        // 2026-12-25 现场（E01）：该提示对应认证超时现象。
        return (ServiceProbe::AuthTimeout, AuthProbe::Timeout);
    }
    if text.contains("auth")
        && (timed_out
            || text.contains("timed out")
            || text.contains("deadline")
            || text.contains("timeout"))
    {
        return (ServiceProbe::AuthTimeout, AuthProbe::Timeout);
    }
    if text.contains("inactive")
        || text.contains("not running")
        || text.contains("no shared")
        || text.contains("not started")
    {
        return (ServiceProbe::Inactive, AuthProbe::Unavailable);
    }
    (ServiceProbe::Unreachable, AuthProbe::Unavailable)
}

#[derive(Clone, Debug)]
pub(crate) struct ServiceHealth {
    pub bound: Option<Peer>,
    pub observation: Observation,
    pub diagnosis: Diagnosis,
    pub recovery: crate::services::antigravity_remote::service_health::RecoveryContext,
    pub official_help_verified: bool,
}

fn registered_action_count() -> Option<u32> {
    let conn = crate::database::connection::DB.try_lock().ok()?;
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM agy_actions", [], |r| r.get(0))
        .ok()?;
    u32::try_from(n).ok()
}

// 这里只附带当前明确授权的诊断信息。服务健康不等待配置派生，也不据此签发资格。
fn authorization_enabled() -> bool {
    let Ok(conn) = crate::database::connection::DB.try_lock() else {
        return false;
    };
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    let _held = crate::r6_harness::held("settings.auth.db");
    crate::services::antigravity_cli_setup::read_dev_grant(&conn).is_some_and(|g| g.enabled)
        && crate::services::antigravity_cli_setup::takeover_enabled_for_grant(&conn)
}

#[cfg(any(windows, target_os = "macos"))]
async fn run_health_status(cli: &VerifiedCli) -> HealthStatusOutput {
    let span = Trace::current().begin("A3.01");
    static START: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let sample = START.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // 将状态公告与查询开始时的目录对象一起交给身份检查。只保留解析后的字段。
    let Some(config) = ConfigRoot::current() else {
        span.end(Outcome::Blocked, "root_changed");
        return HealthStatusOutput::failed(ServiceProbe::Changed);
    };
    let mut result = read_health_status(cli, &config).await;
    if !config.is_current() {
        span.end(Outcome::Blocked, "root_changed");
        return HealthStatusOutput::failed(ServiceProbe::Changed);
    }
    result.config = Some(config);
    result.sample = sample;
    match result.probe {
        ServiceProbe::Unreachable | ServiceProbe::AuthTimeout => {
            span.end(Outcome::Unknown, "probe_timeout")
        }
        ServiceProbe::Running if matches!(result.auth, AuthProbe::Ok | AuthProbe::Unavailable) => {
            span.ok()
        }
        _ => span.end(Outcome::Blocked, "peer_unverified"),
    }
    result
}

#[cfg(any(windows, target_os = "macos"))]
async fn read_health_status(cli: &VerifiedCli, config: &ConfigRoot) -> HealthStatusOutput {
    if !cli.still_current() {
        return HealthStatusOutput::failed(ServiceProbe::Unreachable);
    }
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    if let Some(raw) = crate::r6_harness::announcement() {
        if raw.is_empty() {
            return HealthStatusOutput::failed(ServiceProbe::Unreachable);
        }
        return parse_health_status(&raw);
    }
    let Some(mut cmd) = status_command(&cli.path, config) else {
        return HealthStatusOutput::failed(ServiceProbe::Unreachable);
    };
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let Ok(child) = cmd.spawn() else {
        return HealthStatusOutput::failed(ServiceProbe::Unreachable);
    };
    match tokio::time::timeout(Duration::from_secs(2), child.wait_with_output()).await {
        Err(_) => HealthStatusOutput::failed(ServiceProbe::Unreachable),
        Ok(Err(_)) => HealthStatusOutput::failed(ServiceProbe::Unreachable),
        Ok(Ok(out)) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            if out.status.success() {
                let raw = if stdout.trim().is_empty() {
                    stderr.as_ref()
                } else {
                    stdout.as_ref()
                };
                let parsed = parse_health_status(raw);
                if !stdout.trim().is_empty() {
                    let (probe, _) = classify_failure_text(&stderr, false);
                    if matches!(
                        probe,
                        ServiceProbe::AuthRejected | ServiceProbe::AuthTimeout
                    ) {
                        return HealthStatusOutput::failed(probe);
                    }
                }
                parsed
            } else {
                let mut parsed = if stdout.trim().is_empty() {
                    HealthStatusOutput::failed(ServiceProbe::Malformed)
                } else {
                    parse_health_status(&stdout)
                };
                let combined = format!("{stdout}\n{stderr}");
                let (probe, auth) = classify_failure_text(&combined, false);
                if !matches!(
                    parsed.probe,
                    ServiceProbe::Inactive | ServiceProbe::Starting
                ) {
                    parsed = HealthStatusOutput {
                        sample: 0,
                        config: None,
                        announcement: None,
                        probe,
                        addr: None,
                        auth,
                        active_turns: None,
                    };
                }
                parsed
            }
        }
    }
}

/// 无窗口身份记录也可独立调用的共享服务健康检查（只读）。
pub(crate) async fn check_service_health() -> ServiceHealth {
    bounded_health(WindowObservation::Unknown, None, None).await
}

/// 带原窗口观察的共享服务健康检查：服务健康与该窗口是否连接分别给出。
pub(crate) async fn check_service_health_for_window(
    frame: &crate::monitor::antigravity::statusline::ViewFrame,
    cwd: &Path,
) -> ServiceHealth {
    bounded_health(WindowObservation::Connected, Some(frame), Some(cwd)).await
}

async fn bounded_health(
    window: WindowObservation,
    frame: Option<&crate::monitor::antigravity::statusline::ViewFrame>,
    cwd: Option<&Path>,
) -> ServiceHealth {
    tokio::time::timeout(
        std::time::Duration::from_secs(7),
        Box::pin(check_service_health_observed(window, frame, cwd)),
    )
    .await
    .unwrap_or_else(|_| unavailable(window, ServiceProbe::Unreachable))
}

#[cfg(any(windows, target_os = "macos"))]
async fn check_service_health_observed(
    window: WindowObservation,
    frame: Option<&crate::monitor::antigravity::statusline::ViewFrame>,
    cwd: Option<&Path>,
) -> ServiceHealth {
    use crate::services::antigravity_remote::service_health::RecoveryContext;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(1);
    static LAST: std::sync::Mutex<(u64, Option<Status>)> = std::sync::Mutex::new((0, None));
    let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let Some(config) = ConfigRoot::current() else {
        return unavailable(window, ServiceProbe::Changed);
    };
    let installed = crate::services::antigravity_quota::signed_program()
        .await
        .ok();
    let installed_version = match &installed {
        Some(cli) => crate::services::antigravity_quota::cli_version(&cli.path)
            .await
            .ok()
            .map(|v| v.to_string()),
        None => None,
    };
    let status_out = match &installed {
        Some(cli) => run_health_status(cli).await,
        None => HealthStatusOutput::failed(ServiceProbe::Malformed),
    };
    if !config.is_current() {
        return unavailable(window, ServiceProbe::Changed);
    }
    let mut obs = Observation {
        announcement: status_out.announcement.clone(),
        installed_version,
        installed_path: installed
            .as_ref()
            .map(|c| c.path.to_string_lossy().into_owned()),
        service_pid: None,
        service_born: None,
        service_exe: None,
        service_exe_matches_installed: None,
        client_connected: None,
        auth_probe: status_out.auth,
        service_probe: status_out.probe,
        window,
        registered_actions: registered_action_count(),
        authorization_enabled: authorization_enabled(),
    };
    let mut recovery = RecoveryContext {
        active_turns: status_out.active_turns,
        ..Default::default()
    };
    let mut identity = None;
    let mut bound = None;
    let mut official_help_verified = false;
    if let (Some(cli), Some(version)) = (
        installed.as_ref(),
        obs.installed_version
            .as_ref()
            .and_then(|v| semver::Version::parse(v).ok()),
    ) {
        if let Some(ann) = status_out.announcement.as_ref() {
            let span = Trace::current().begin("A3.02");
            identity = verified_status(cli, &version, &status_out).await;
            if let Some(status) = identity.as_ref() {
                span.ok();
                obs.service_pid = Some(status.pid);
                obs.service_born = Some(status.born);
                obs.service_exe = Some(status.mapped_path.to_string_lossy().into_owned());
                obs.service_exe_matches_installed = Some(status.mapped_stamp == cli.stamp);
                recovery.current_service = Some((status.pid, status.born));
                if let (Some(frame), Some(cwd)) = (frame, cwd) {
                    if matches!(status_out.auth, AuthProbe::Ok | AuthProbe::Unavailable) {
                        let span = Trace::current().begin("A3.04");
                        match platform::inspect(frame, cwd, cli, status).await {
                            Ok((peer, active_turns)) => {
                                recovery.active_turns = active_turns;
                                recovery.window_rejoined = true;
                                obs.client_connected = Some(true);
                                bound = Some(peer);
                                span.ok();
                            }
                            Err(InspectionError::OldFrame) => {
                                obs.client_connected = Some(true);
                                recovery.old_frame_only = true;
                                span.end(Outcome::Blocked, "peer_unverified")
                            }
                            Err(InspectionError::Disconnected) => {
                                obs.client_connected = Some(false);
                                span.end(Outcome::Blocked, disconnected_reason(frame))
                            }
                            Err(InspectionError::Window) => {
                                span.end(Outcome::Blocked, "peer_unverified")
                            }
                            Err(InspectionError::Service(reason)) => {
                                let changed = reason == ServiceProbe::Changed;
                                span.end(
                                    Outcome::Blocked,
                                    if changed {
                                        "service_changed"
                                    } else {
                                        "peer_unverified"
                                    },
                                );
                                // 丢弃初次公告及连接数据，只保留已采集的独立账本和授权状态。
                                let mut failed = failed_health(
                                    window,
                                    reason,
                                    obs.registered_actions,
                                    obs.authorization_enabled,
                                );
                                failed.recovery.previous_service = Some((status.pid, status.born));
                                failed.recovery.generation_changed = changed;
                                return failed;
                            }
                        }
                    }
                }
                recovery.other_connected_clients = platform::established_clients(
                    status.pid,
                    status.addr,
                    frame
                        .filter(|_| recovery.window_rejoined || recovery.old_frame_only)
                        .map(|f| f.pid),
                )
                .await;
                if frame.is_none() {
                    obs.client_connected = recovery.other_connected_clients.map(|n| n > 0);
                }
                if version == semver::Version::new(1, 6, 4) && cfg!(target_os = "macos") {
                    official_help_verified =
                        crate::services::antigravity_quota::recovery_help(cli).await;
                }
            } else {
                span.end(Outcome::Blocked, "image_unverified");
                // 公告版本与实装不一致但无法验证旧映像时只保留“需核实”，不授予任何兼容结论。
                if same_executable(&cli.path, &ann.executable)
                    && ann.version != version.to_string()
                    && platform::mapped(ann.pid, cli).await.is_some()
                {
                    if let Some(p) = crate::monitor::hook_listener::view::process(ann.pid) {
                        obs.service_pid = Some(p.pid);
                        obs.service_born = Some(p.born);
                        obs.service_exe = Some(p.exe.to_string_lossy().into_owned());
                        obs.service_exe_matches_installed = Some(true);
                    }
                }
            }
        }
    }
    // 仅为桌面恢复提示保存上次可信身份；晚完成的探测不能倒写新代际。
    let previous_image_verified = identity
        .as_ref()
        .is_some_and(|st| st.version != st.installed_version);
    let generation = Trace::current().begin("A3.03");
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        recovery.previous_service = last.1.as_ref().map(|st| (st.pid, st.born));
        recovery.generation_changed = last.1.is_some() && last.1 != identity;
        if seq > last.0 {
            last.0 = seq;
            if identity.is_some() || status_out.probe == ServiceProbe::Inactive {
                last.1 = identity;
            }
        }
    }
    if recovery.generation_changed {
        generation.end(Outcome::Blocked, "service_changed");
    } else {
        generation.ok();
    }
    let mut diagnosis = if previous_image_verified {
        crate::services::antigravity_remote::service_health::diagnose_mapped(&obs, true)
    } else {
        diagnose(&obs)
    };
    // 真实连接可以先于本代有效帧。只有完成原窗核验才可报告重连成功。
    if frame.is_some() {
        diagnosis.connected &= recovery.window_rejoined;
    }
    ServiceHealth {
        bound,
        observation: obs,
        diagnosis,
        recovery,
        official_help_verified,
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
async fn check_service_health_observed(
    window: WindowObservation,
    _frame: Option<&crate::monitor::antigravity::statusline::ViewFrame>,
    _cwd: Option<&Path>,
) -> ServiceHealth {
    unavailable(window, ServiceProbe::Malformed)
}

fn unavailable(window: WindowObservation, probe: ServiceProbe) -> ServiceHealth {
    failed_health(
        window,
        probe,
        registered_action_count(),
        authorization_enabled(),
    )
}

fn failed_health(
    window: WindowObservation,
    probe: ServiceProbe,
    registered_actions: Option<u32>,
    authorization_enabled: bool,
) -> ServiceHealth {
    let obs = Observation {
        announcement: None,
        installed_version: None,
        installed_path: None,
        service_pid: None,
        service_born: None,
        service_exe: None,
        service_exe_matches_installed: None,
        client_connected: None,
        auth_probe: HealthStatusOutput::failed(probe).auth,
        service_probe: probe,
        window,
        registered_actions,
        authorization_enabled,
    };
    let diagnosis = diagnose(&obs);
    ServiceHealth {
        bound: None,
        observation: obs,
        diagnosis,
        recovery: Default::default(),
        official_help_verified: false,
    }
}

#[cfg(all(test, any(windows, target_os = "macos")))]
#[test]
fn agy_p4_t06_transport() {
    let raw="Status: running\nPID: 40\nAddress: http://127.0.0.1:4100\nMode: local\nVersion: 2.0.0\nExecutable: /test/agy\n";
    let check =
        |text: &str| parse_status(text, Path::new("/test/agy"), &semver::Version::new(2, 0, 0));
    assert!(check(raw).is_some());
    assert!(check(&raw.replace("http://", "pipe://")).is_none());
    assert!(check(&format!("{raw}Transport: pipe\n")).is_none());
    assert!(check(&raw.replace("127.0.0.1", "192.0.2.1")).is_none());
}

#[cfg(all(test, target_os = "macos"))]
mod root_tests;
#[cfg(all(test, target_os = "macos"))]
pub(crate) use root_tests::ledger_fixture;
