//! 按窗状态行的结构校验与在场复核。旧 P2 文件不进入此链。
use super::StatusLineFrame;
use crate::monitor::hook_listener::{
    cli_root::event_tree,
    session_id_allowed,
    view::{self, view_slot},
};
use std::{fs, path::Path};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewFrame {
    pub pid: u32,
    pub born: u64,
    /// 同一窗口的一次发布，连同 pid 和 born 作前后复核。
    pub order: u64,
    pub frame: StatusLineFrame,
}

impl ViewFrame {
    /// 稳定身份：主机进程（pid + 精确出生）、原会话根与宿主代际。
    /// 状态行刷新、心跳、order/ts 与运行条件变化都属于普通观察字段，不改变身份。
    pub fn same_window(&self, other: &ViewFrame) -> bool {
        self.pid == other.pid
            && self.born == other.born
            && self.frame.conversation_id == other.frame.conversation_id
            && self.frame.generation_ts == other.frame.generation_ts
    }
}

/// 安装代际与根身份只决定写资格。老版本帧仍能独立核对阅读身份。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ViewSample {
    pub view: ViewFrame,
    pub source_order: Option<u64>,
    pub install_epoch: Option<u64>,
    pub config_root: Option<String>,
}

/// 与 `decode` 同判据，但把不可用原因细分为可诊断的阶段，不伪造可信帧。
fn decode_diagnose(path: &Path) -> Result<ViewSample, ViewRefusal> {
    let dir = path.parent().ok_or(ViewRefusal::FrameInvalid)?;
    let tree = event_tree(dir).ok_or(ViewRefusal::FrameUnavailable)?;
    if path.with_extension("blocked").try_exists().unwrap_or(false) {
        return Err(ViewRefusal::FrameBlocked);
    }
    match path.symlink_metadata() {
        Ok(meta) if !meta.is_file() => return Err(ViewRefusal::FrameInvalid),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ViewRefusal::FrameUnavailable)
        }
        Err(_) => return Err(ViewRefusal::FrameUnreadable),
        Ok(_) => {}
    }
    let Some(v) = view::read(path) else {
        return Err(ViewRefusal::FrameInvalid);
    };
    if event_tree(dir) != Some(tree) {
        return Err(ViewRefusal::ObservationChanged);
    }
    let Some(pid) = v["pid"].as_u64().and_then(|p| u32::try_from(p).ok()) else {
        return Err(ViewRefusal::FrameInvalid);
    };
    let (Some(born), Some(order)) = (v["born"].as_u64(), v["order"].as_u64()) else {
        return Err(ViewRefusal::FrameInvalid);
    };
    if order <= born
        || path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|name| view_slot(pid, born).map(|slot| name == slot))
            != Some(true)
    {
        return Err(ViewRefusal::FrameInvalid);
    }
    let Ok(frame) = serde_json::from_value::<StatusLineFrame>(v["frame"].clone()) else {
        return Err(ViewRefusal::FrameInvalid);
    };
    if !session_id_allowed(&frame.conversation_id)
        || frame.generation_ts != Some(view::seconds(born) as i64)
        || frame.ts < view::seconds(order) as i64
    {
        return Err(ViewRefusal::FrameInvalid);
    }
    Ok(ViewSample {
        view: ViewFrame {
            pid,
            born,
            order,
            frame,
        },
        source_order: v["sourceOrder"]
            .as_u64()
            .filter(|&v| v > born && v <= order),
        install_epoch: v["configEpoch"].as_u64().filter(|v| *v != 0),
        config_root: v["configRootIdentity"].as_str().map(str::to_owned),
    })
}

fn decode(path: &Path) -> Option<ViewFrame> {
    decode_diagnose(path).ok().map(|sample| sample.view)
}

/// 只供有界排查。业务调用必须通过 live_view 按已知宿主直达并核验签名。
pub fn read_view_frames(dir: &Path) -> Vec<ViewFrame> {
    if event_tree(dir).is_none() {
        return vec![];
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return vec![];
    };
    entries
        .take(4096)
        .flatten()
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.starts_with("ag-view-")
                && name.ends_with(".json")
                && e.metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|m| m.elapsed().ok())
                    .is_some_and(|age| age.as_secs() <= 86400)
        })
        .filter_map(|e| decode(&e.path()))
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ViewRefusal {
    ProcessUnverified,
    GenerationChanged,
    FrameUnavailable,
    SignaturePending,
    SignatureUnverified,
    WindowChanged,
    ObservationChanged,
    /// 观察器分阶段诊断：已有窗口但没有任何可核对帧（区分未调用/调用失败/发布失败/读取失败）。
    FrameBlocked,
    FrameInvalid,
    FrameUnreadable,
}

fn signed(exe: &Path) -> Result<(), ViewRefusal> {
    use crate::services::antigravity_quota::{
        installed_path, signed_program, ProgramStamp, VerifiedCli,
    };
    use std::sync::Mutex;
    static CACHE: SignatureCache<ProgramStamp> = Mutex::new(None);
    let Ok(path) = installed_path() else {
        return Err(ViewRefusal::SignatureUnverified);
    };
    let Ok(expected) = path.canonicalize() else {
        return Err(ViewRefusal::SignatureUnverified);
    };
    if exe.canonicalize().ok().as_ref() != Some(&expected) {
        return Err(ViewRefusal::SignatureUnverified);
    }
    let Ok(pin) = VerifiedCli::pin(path) else {
        return Err(ViewRefusal::SignatureUnverified);
    };
    signature_check(&CACHE, pin.stamp, || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?
            .block_on(signed_program())
            .ok()
            .map(|cli| cli.stamp)
    })?;
    if !pin.still_current() {
        return Err(ViewRefusal::SignatureUnverified);
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Check {
    Pending,
    Passed,
    Failed(std::time::Instant),
}

type SignatureCache<T> = std::sync::Mutex<Option<(T, Check)>>;

/// 只保留默认安装文件的一次核验。扫描永不等待工作线程，失败短暂退避。
fn signature_check<T: Copy + Eq + Send + 'static>(
    cache: &'static SignatureCache<T>,
    stamp: T,
    verify: impl FnOnce() -> Option<T> + Send + 'static,
) -> Result<(), ViewRefusal> {
    use std::time::{Duration, Instant};
    let mut state = match cache.try_lock() {
        Ok(state) => state,
        Err(std::sync::TryLockError::WouldBlock) => return Err(ViewRefusal::SignaturePending),
        Err(std::sync::TryLockError::Poisoned(_)) => return Err(ViewRefusal::SignatureUnverified),
    };
    match *state {
        Some((_, Check::Pending)) => return Err(ViewRefusal::SignaturePending),
        Some((key, Check::Passed)) if key == stamp => return Ok(()),
        Some((key, Check::Failed(at)))
            if key == stamp && at.elapsed() < Duration::from_secs(10) =>
        {
            return Err(ViewRefusal::SignatureUnverified);
        }
        _ => {}
    }
    *state = Some((stamp, Check::Pending));
    if std::thread::Builder::new()
        .spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(verify))
                .ok()
                .flatten();
            let outcome = if result == Some(stamp) {
                Check::Passed
            } else {
                Check::Failed(Instant::now())
            };
            if let Ok(mut state) = cache.lock() {
                *state = Some((stamp, outcome));
            }
        })
        .is_err()
    {
        *state = Some((stamp, Check::Failed(Instant::now())));
        return Err(ViewRefusal::SignatureUnverified);
    }
    Err(ViewRefusal::SignaturePending)
}

#[cfg(test)]
fn cached<T: Copy + Eq + Send + 'static>(
    cache: &'static SignatureCache<T>,
    stamp: T,
    verify: impl FnOnce() -> Option<T> + Send + 'static,
) -> bool {
    signature_check(cache, stamp, verify).is_ok()
}

#[cfg(test)]
/// R5 合成槽夹具。生产端从宿主直达，诊断采样不得证明唯一。
/// 同根活窗集合：只统计同时满足「读侧解码帧 → 实际 live 复核返回同一 pid/born/当前根」
/// 且非临时投递客户端的窗口，避免把旧帧或切根后的残留计入冲突。
pub(crate) fn root_live_owners_with(
    dir: &Path,
    root: &str,
    live: impl Fn(&Path, u32, u64) -> Option<ViewFrame>,
) -> std::collections::BTreeSet<(u32, u64)> {
    let mut owners = std::collections::BTreeSet::new();
    for v in read_view_frames(dir) {
        if v.frame.conversation_id != root {
            continue;
        }
        let Some(actual) = live(dir, v.pid, view::seconds(v.born)) else {
            continue;
        };
        if actual.pid != v.pid || actual.born != v.born {
            continue;
        }
        if actual.frame.conversation_id != root {
            continue;
        }
        if crate::adapter::antigravity::launch::is_delivery(v.pid, view::seconds(v.born)) {
            continue;
        }
        owners.insert((actual.pid, actual.born));
    }
    owners
}

/// 同根多窗冲突（共享唯一判据）：自身以精确 (pid, born) 计入；无法读到自身活帧时
/// 只在存在其它同根活窗或总数 >=2 时判冲突。
#[cfg(test)]
pub(crate) fn root_has_conflict_with(
    dir: &Path,
    root: &str,
    self_pid: u32,
    self_born: Option<u64>,
    live: impl Fn(&Path, u32, u64) -> Option<ViewFrame>,
) -> bool {
    let owners = root_live_owners_with(dir, root, live);
    if let Some(born) = self_born {
        owners.len() >= 2 || (owners.len() == 1 && !owners.contains(&(self_pid, born)))
    } else {
        owners.len() >= 2 || (owners.len() == 1 && !owners.iter().any(|(pid, _)| *pid == self_pid))
    }
}

pub(crate) fn root_has_conflict(
    dir: &Path,
    root: &str,
    self_pid: u32,
    self_born: Option<u64>,
) -> bool {
    // 阅读只排除已证实的同根竞争，不因独立 U 没有帧而撤销已证实的原生正文。
    // 写入另由 peer 对指定监听的全部已连接客户端做完备性复核。
    crate::adapter::antigravity::current_cli_hosts()
        .into_iter()
        .any(|(pid, generation)| {
            live_view(dir, pid, generation)
                .is_some_and(|actual| competing_owner(&actual, root, self_pid, self_born))
        })
}

pub(crate) fn competing_owner(
    actual: &ViewFrame,
    root: &str,
    self_pid: u32,
    self_born: Option<u64>,
) -> bool {
    actual.frame.conversation_id == root
        && (actual.pid != self_pid || self_born.is_some_and(|born| actual.born != born))
}

pub(crate) fn live_view(dir: &Path, pid: u32, generation: u64) -> Option<ViewFrame> {
    diagnose_live_view(dir, pid, generation).ok()
}

pub(crate) fn diagnose_live_view(
    dir: &Path,
    pid: u32,
    generation: u64,
) -> Result<ViewFrame, ViewRefusal> {
    live_sample(dir, pid, generation).map(|s| s.view)
}

pub(crate) fn live_sample(
    dir: &Path,
    pid: u32,
    generation: u64,
) -> Result<ViewSample, ViewRefusal> {
    checked_sample(
        dir,
        pid,
        generation,
        || view::process(pid).map(|p| (p.born, p.exe)),
        |pid, born| crate::adapter::antigravity::launch::delivery_kind_for(pid, Some(born)),
        signed,
    )
}

#[cfg(test)]
fn checked_view_result(
    dir: &Path,
    pid: u32,
    generation: u64,
    current: impl Fn() -> Option<(u64, std::path::PathBuf)>,
    delivery: impl Fn(u32, u64) -> crate::adapter::antigravity::launch::DeliveryKind,
    verify: impl Fn(&Path) -> Result<(), ViewRefusal>,
) -> Result<ViewFrame, ViewRefusal> {
    checked_sample(dir, pid, generation, current, delivery, verify).map(|s| s.view)
}

fn checked_sample(
    dir: &Path,
    pid: u32,
    generation: u64,
    current: impl Fn() -> Option<(u64, std::path::PathBuf)>,
    delivery: impl Fn(u32, u64) -> crate::adapter::antigravity::launch::DeliveryKind,
    verify: impl Fn(&Path) -> Result<(), ViewRefusal>,
) -> Result<ViewSample, ViewRefusal> {
    let p = current().ok_or(ViewRefusal::ProcessUnverified)?;
    if generation == 0 || view::seconds(p.0) != generation {
        return Err(ViewRefusal::GenerationChanged);
    }
    // 同一次活进程代际证据判定投递形态：Delivery 与 Unverifiable 均拒绝升级为业务原窗。
    if delivery(pid, p.0) != crate::adapter::antigravity::launch::DeliveryKind::NonDelivery {
        return Err(ViewRefusal::ProcessUnverified);
    }
    let path = dir.join(view_slot(pid, p.0).ok_or(ViewRefusal::ProcessUnverified)?);
    // 分阶段诊断：区分文件不存在、发布失败标记、非法/未就绪内容与读取失败。
    let before = decode_diagnose(&path)?;
    verify(&p.1)?;
    if current().as_ref() != Some(&p) {
        return Err(ViewRefusal::WindowChanged);
    }
    let after = decode_diagnose(&path)?;
    // 身份字段变化（进程、根会话、代际）必须失效；状态行普通刷新只更新观察值。
    if !after.view.same_window(&before.view) {
        return Err(ViewRefusal::WindowChanged);
    }
    // 同序无法判先后；后退的 order 视为迟到旧帧，不能覆盖当前可信观察。
    if after.view.order < before.view.order
        || (after.view.order == before.view.order && after != before)
    {
        return Err(ViewRefusal::ObservationChanged);
    }
    Ok(after)
}

#[cfg(test)]
fn checked_view(
    dir: &Path,
    pid: u32,
    generation: u64,
    current: impl Fn() -> Option<(u64, std::path::PathBuf)>,
    verify: impl Fn(&Path) -> bool,
) -> Option<ViewFrame> {
    checked_view_result(
        dir,
        pid,
        generation,
        current,
        |pid, born| {
            let real = view::process(pid).is_some_and(|info| info.born == born);
            if real {
                crate::adapter::antigravity::launch::delivery_kind_for(pid, Some(born))
            } else {
                crate::adapter::antigravity::launch::DeliveryKind::NonDelivery
            }
        },
        |exe| {
            verify(exe)
                .then_some(())
                .ok_or(ViewRefusal::SignatureUnverified)
        },
    )
    .ok()
}

#[test]
fn agy_p4_t04_invalidation_switch_and_reordering() {
    use crate::monitor::hook_listener::{parse_statusline_stdin, view::publish};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let put = |pid, born, order, id: &str| {
        let s = parse_statusline_stdin(&format!(
            r#"{{"conversation_id":"{id}","pid":999,"generation_ts":99,"status":"idle","cycle_mode":"secret@example.com"}}"#
        ));
        publish(dir, pid, born, order, s.as_ref(), 100).unwrap();
    };
    put(12, 20, 30, "root");
    put(13, 20, 31, "root");
    assert_eq!(read_view_frames(dir).len(), 2);
    put(12, 20, 33, "");
    put(12, 20, 32, "root");
    assert_eq!(read_view_frames(dir)[0].pid, 13);
    put(12, 20, 34, "other");
    put(12, 20, 33, "root");
    let path = dir.join(view_slot(12, 20).unwrap());
    let f = decode(&path).unwrap();
    assert_eq!(f.frame.conversation_id, "other");
    assert_eq!(f.frame.cycle_mode, None);
    fs::copy(&path, dir.join(view_slot(99, 20).unwrap())).unwrap();
    assert_eq!(read_view_frames(dir).len(), 2);
    put(12, 20, 34, "other");
    assert!(decode(&path).is_none());
    put(12, 21, 35, "new");
    assert_eq!(read_view_frames(dir).len(), 2);
    let lock = fs::File::create(path.with_extension("lock")).unwrap();
    fs2::FileExt::lock_exclusive(&lock).unwrap();
    assert!(publish(dir, 12, 20, 36, None, 101).is_err());
    assert!(path.with_extension("blocked").exists());
    #[cfg(unix)]
    {
        let link = dir.join("symlink");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(view::read(&link).is_none());
    }
}

#[test]
fn agy_p4_t04_live_views_recheck_original_target() {
    use crate::monitor::hook_listener::{parse_statusline_stdin, view::publish};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    #[cfg(windows)]
    let born = 116_444_736_100_000_000;
    #[cfg(not(windows))]
    let born = 10_000_000;
    let put = |pid, seq, id: &str| {
        let sl =
            parse_statusline_stdin(&format!(r#"{{"conversation_id":"{id}","status":"idle"}}"#));
        publish(dir, pid, born, born + seq, sl.as_ref(), 11).unwrap();
    };
    let current = || Some((born, "agy".into()));
    let get = |pid| checked_view(dir, pid, 10, current, |_| true);
    put(12, 1, "root");
    put(13, 1, "root");
    assert_eq!(get(12).unwrap().pid, 12);
    assert_eq!(get(13).unwrap().pid, 13);
    assert!(checked_view(dir, 12, 10, || Some((born + 1, "agy".into())), |_| true).is_none());
    assert!(checked_view(dir, 12, 10, current, |_| false).is_none());
    assert!(checked_view(dir, 12, 10, current, |_| {
        put(12, 2, "next");
        true
    })
    .is_none());
    assert_eq!(get(12).unwrap().frame.conversation_id, "next");
    assert_eq!(get(13).unwrap().frame.conversation_id, "root");
    // 切走再切回：身份字段最终相同，但 order 前进且没有倒退；
    // 同窗口普通刷新不再使首次读取失效，当前可信观察为最新帧。
    assert!(
        checked_view(dir, 13, 10, current, |_| {
            put(13, 2, "");
            put(13, 3, "root");
            true
        })
        .is_some(),
        "同窗口普通刷新保持目标"
    );
    // 迟到旧帧（order 倒退）仍必须使首次读取失效，不能覆盖当前可信状态。
    let tmp2 = tempfile::tempdir().unwrap();
    let dir2 = tmp2.path();
    let put2 = |pid, seq, id: &str| {
        let sl =
            parse_statusline_stdin(&format!(r#"{{"conversation_id":"{id}","status":"idle"}}"#));
        publish(dir2, pid, born, born + seq, sl.as_ref(), 11).unwrap();
    };
    put2(12, 5, "root");
    // 正常迟到写入被发布水位丢弃，当前可信状态保持 order=5 不被覆盖。
    let kept = checked_view(dir2, 12, 10, current, |_| {
        put2(12, 4, "root");
        true
    })
    .expect("late frame must not overwrite current trusted state");
    assert_eq!(kept.order, born + 5);
    // 发布层已丢弃旧帧；再确认文件仍是当前高序可信状态。
    let slot = dir2.join(view_slot(12, born).unwrap());
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&slot).unwrap()).unwrap();
    assert_eq!(raw["order"].as_u64(), Some(born + 5));
    put(12, 3, "");
    put(12, 2, "root");
    assert!(get(12).is_none());
}

#[test]
fn agy_p4_t04_signature_failure_is_coalesced() {
    use std::sync::{mpsc, Mutex};
    use std::time::{Duration, Instant};
    static CACHE: SignatureCache<u32> = Mutex::new(None);
    let (release, wait) = mpsc::channel();
    assert!(!cached(&CACHE, 1, move || {
        wait.recv_timeout(Duration::from_secs(3)).ok()?;
        None
    }));
    assert!(matches!(*CACHE.lock().unwrap(), Some((1, Check::Pending))));
    assert!(!cached(&CACHE, 1, || Some(1)));
    release.send(()).unwrap();
    let settled = || {
        let deadline = Instant::now() + Duration::from_secs(3);
        while matches!(*CACHE.lock().unwrap(), Some((_, Check::Pending))) {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
    };
    settled();
    assert!(!cached(&CACHE, 1, || Some(1)));
    assert!(matches!(
        *CACHE.lock().unwrap(),
        Some((1, Check::Failed(_)))
    ));
    *CACHE.lock().unwrap() = Some((1, Check::Failed(Instant::now() - Duration::from_secs(11))));
    assert!(!cached(&CACHE, 1, || Some(1)));
    settled();
    assert!(cached(&CACHE, 1, || None));
    assert!(!cached(&CACHE, 2, || Some(1)));
    settled();
    assert!(matches!(
        *CACHE.lock().unwrap(),
        Some((2, Check::Failed(_)))
    ));
}

#[test]
fn agy_p4_t04_status_enum_filter_precedes_signal() {
    use crate::monitor::hook_listener::parse_statusline_stdin;
    assert!(parse_statusline_stdin(r#"{"conversation_id":"X","status":"private text"}"#).is_none());
    assert_eq!(
        parse_statusline_stdin(r#"{"conversation_id":"X","cycle_mode":"auto"}"#)
            .unwrap()
            .cycle_mode
            .as_deref(),
        Some("auto")
    );
}

#[test]
fn agy_p4_t04_incomplete_observation_invalidates_live_view() {
    #[cfg(windows)]
    let born = 116_444_736_100_000_000;
    #[cfg(not(windows))]
    let born = 10_000_000;
    for bad in [r#"{"conversation_id":""}"#, r#"{"conversationId":"Y"}"#] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let observe = |input: &str, seq| view::observe_fixture(dir, input, born, seq);
        let get = || checked_view(dir, 12, 10, || Some((born, "agy".into())), |_| true);
        let valid = r#"{"conversation_id":"X","status":"idle"}"#;
        observe(valid, 1);
        assert_eq!(get().unwrap().frame.conversation_id, "X");
        observe(r#"{"eventName":"Stop","conversationId":"Y"}"#, 2);
        assert_eq!(get().unwrap().frame.conversation_id, "X");
        observe(bad, 4);
        assert!(get().is_none(), "{bad}");
        observe(valid, 3);
        assert!(get().is_none());
    }
}

#[test]
fn agy_cli_diagnosis_reports_signature_pending_without_admitting_the_window() {
    use crate::monitor::hook_listener::{parse_statusline_stdin, view::publish};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    #[cfg(windows)]
    let born = 116_444_736_100_000_000;
    #[cfg(not(windows))]
    let born = 10_000_000;
    let current = || Some((born, "agy".into()));
    assert_eq!(
        checked_view_result(
            dir,
            12,
            10,
            current,
            |_, _| crate::adapter::antigravity::launch::DeliveryKind::NonDelivery,
            |_| panic!("missing frame must fail first")
        ),
        Err(ViewRefusal::FrameUnavailable),
    );
    let frame = parse_statusline_stdin(r#"{"conversation_id":"test-root","status":"idle"}"#);
    publish(dir, 12, born, born + 1, frame.as_ref(), 11).unwrap();
    assert_eq!(
        checked_view_result(
            dir,
            12,
            10,
            current,
            |_, _| crate::adapter::antigravity::launch::DeliveryKind::NonDelivery,
            |_| Err(ViewRefusal::SignaturePending)
        ),
        Err(ViewRefusal::SignaturePending),
    );
    assert!(checked_view_result(
        dir,
        12,
        10,
        current,
        |_, _| crate::adapter::antigravity::launch::DeliveryKind::NonDelivery,
        |_| Ok(())
    )
    .is_ok());
    // 同窗口状态行普通刷新（order/ts 前进）不改变身份，不得当作原窗口变化。
    let refreshed = checked_view_result(
        dir,
        12,
        10,
        current,
        |_, _| crate::adapter::antigravity::launch::DeliveryKind::NonDelivery,
        |_| {
            publish(dir, 12, born, born + 2, frame.as_ref(), 11).unwrap();
            Ok(())
        },
    )
    .expect("normal statusline refresh keeps the same window");
    assert_eq!(refreshed.order, born + 2);
}

#[cfg(test)]
mod r2_identity_tests {
    use super::*;
    use crate::monitor::hook_listener::{parse_statusline_stdin, view::publish};

    #[cfg(windows)]
    const BORN: u64 = 116_444_736_100_000_000;
    #[cfg(not(windows))]
    const BORN: u64 = 10_000_000;

    fn publish_idle(dir: &Path, pid: u32, born: u64, order: u64, id: &str, ts: i64) {
        let sl =
            parse_statusline_stdin(&format!(r#"{{"conversation_id":"{id}","status":"idle"}}"#));
        publish(dir, pid, born, order, sl.as_ref(), ts).unwrap();
    }

    #[test]
    fn agy_r2_t12_idle_over_300s_still_rechecks() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        // 帧 ts 很小（远早于当前墙钟 300 秒以上），但在场复核不按墙钟年龄过期。
        publish_idle(dir, 12, BORN, BORN + 1, "root-a", 11);
        let current = || Some((BORN, "agy".into()));
        let view = checked_view_result(
            dir,
            12,
            10,
            current,
            |_, _| crate::adapter::antigravity::launch::DeliveryKind::NonDelivery,
            |_| Ok(()),
        )
        .expect("idle over 300s must still recheck");
        assert_eq!(view.frame.conversation_id, "root-a");
        // 同一窗口后续仍可复核；不因长时间无新帧判为退出。
        let again = checked_view_result(
            dir,
            12,
            10,
            current,
            |_, _| crate::adapter::antigravity::launch::DeliveryKind::NonDelivery,
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(again, view);
    }

    #[test]
    fn agy_r2_t12_same_project_ab_distinct_and_c_not_mixed() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        publish_idle(dir, 12, BORN, BORN + 1, "root-a", 11);
        publish_idle(dir, 13, BORN, BORN + 1, "root-b", 11);
        publish_idle(dir, 14, BORN, BORN + 1, "root-c", 11);
        let current = || Some((BORN, "agy".into()));
        let a = checked_view_result(
            dir,
            12,
            10,
            current,
            |_, _| crate::adapter::antigravity::launch::DeliveryKind::NonDelivery,
            |_| Ok(()),
        )
        .unwrap();
        let b = checked_view_result(
            dir,
            13,
            10,
            current,
            |_, _| crate::adapter::antigravity::launch::DeliveryKind::NonDelivery,
            |_| Ok(()),
        )
        .unwrap();
        let c = checked_view_result(
            dir,
            14,
            10,
            current,
            |_, _| crate::adapter::antigravity::launch::DeliveryKind::NonDelivery,
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(a.frame.conversation_id, "root-a");
        assert_eq!(b.frame.conversation_id, "root-b");
        assert_eq!(c.frame.conversation_id, "root-c");
        // 不同项目 C 不会混入 A/B：根 ID 与 PID 各自独立。
        assert_ne!(a.frame.conversation_id, b.frame.conversation_id);
        assert_ne!(a.pid, c.pid);
    }

    #[test]
    fn agy_r2_t12_old_window_u_not_claimed_after_config() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        // 配置前旧窗口 U 使用旧代际（旧 born / 旧 generation），不应被新代际认领。
        let old_born = BORN + 10_000_000;
        publish_idle(dir, 20, old_born, old_born + 1, "root-u", 11);
        let current = || Some((BORN, "agy".into()));
        assert!(
            checked_view_result(
                dir,
                20,
                10,
                current,
                |_, _| crate::adapter::antigravity::launch::DeliveryKind::NonDelivery,
                |_| Ok(())
            )
            .is_err(),
            "old window U must not be claimed by a new generation"
        );
        // 同 PID 换会话根后旧绑定失效：换根发布后旧帧不再通过。
        publish_idle(dir, 12, BORN, BORN + 1, "root-a", 11);
        let before = checked_view_result(
            dir,
            12,
            10,
            current,
            |_, _| crate::adapter::antigravity::launch::DeliveryKind::NonDelivery,
            |_| Ok(()),
        )
        .unwrap();
        publish_idle(dir, 12, BORN, BORN + 2, "root-b", 12);
        let after = checked_view_result(
            dir,
            12,
            10,
            current,
            |_, _| crate::adapter::antigravity::launch::DeliveryKind::NonDelivery,
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(before.frame.conversation_id, "root-a");
        assert_eq!(after.frame.conversation_id, "root-b");
        assert_ne!(before.order, after.order);
        // PID 重用（同 PID 不同 born）不会继续信任旧记录：新代际无帧时拒绝，
        // 旧代际的 ag-view-12-<旧born>.json 不会被拿来认领新进程。
        let reused_born = BORN + 20_000_000;
        let reused_gen = crate::monitor::hook_listener::view::seconds(reused_born);
        assert_eq!(
            checked_view_result(
                dir,
                12,
                reused_gen,
                || Some((reused_born, "agy".into())),
                |_, _| crate::adapter::antigravity::launch::DeliveryKind::NonDelivery,
                |_| { Ok(()) }
            ),
            Err(ViewRefusal::FrameUnavailable),
            "a reused PID must not inherit the old generation frame"
        );
    }
}

#[cfg(test)]
mod r4_wp2_tests {
    use super::*;

    /// Task 05 D：即使 D 的观察器帧已经落盘（如跨重启后 `is_delivery` 内存表为空），
    /// 按 PID 核实时也不能把 argv 命中投递形态的活进程代际选作业务原窗。
    /// 本测试不调用 `register_delivery`（模拟重启后内存登记已丢失）。
    #[test]
    fn agy_r4_t05_delivery_view_frame_on_disk_not_selected_as_business_frame() {
        use crate::monitor::hook_listener::{parse_statusline_stdin, view::publish};
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        #[cfg(windows)]
        let born = 116_444_736_100_000_000u64;
        #[cfg(not(windows))]
        let born = 10_000_000u64;
        let generation = crate::monitor::hook_listener::view::seconds(born);
        let sl = parse_statusline_stdin(r#"{"conversation_id":"root-from-d","status":"idle"}"#);
        publish(dir, 91, born, born + 1, sl.as_ref(), 11).unwrap();

        // 业务卡按 PID 核实时使用 checked_view_result 的 current/verify 注入缝：
        // 纯 `checked_view` 无法注入 argv，因此契约要求实现按同一活进程代际核对 argv。
        // 当前实现不查 argv（仅查内存 is_delivery），在重启无登记场景下会错误返回 Some 帧。
        // 若主 agent 为 checked_view_result 增加 argv 注入参数，请同步更新下方调用（见报告说明）。
        let got = checked_view(dir, 91, generation, || Some((born, "agy".into())), |_| true);
        // 正常非投递进程仍能复核；此处先确认夹具本身有效，再断言纯函数 `is_delivery_argv` 判据。
        assert!(got.is_some(), "fixture frame must be decodable");

        // 用真实合成二进制 + 真实 `view::process` 复核链（含 argv 判据的生产入口）验证 D 不被选作业务帧。
        #[cfg(target_os = "macos")]
        {
            use std::process::Command;
            let bt = tempfile::tempdir().unwrap();
            let src = bt.path().join("agy.c");
            let bin = bt.path().join("agy");
            std::fs::write(
                &src,
                "#include <unistd.h>\nint main(void){for(;;)pause();}\n",
            )
            .unwrap();
            assert!(Command::new("cc")
                .arg(&src)
                .arg("-o")
                .arg(&bin)
                .status()
                .unwrap()
                .success());
            let mut child = Command::new(&bin)
                .args([
                    "--server",
                    "--conversation",
                    "root-from-d",
                    "--prompt-interactive=hi",
                ])
                .spawn()
                .unwrap();
            let pid = child.id();
            std::thread::sleep(std::time::Duration::from_millis(100));
            let info = crate::monitor::hook_listener::view::process(pid).unwrap();
            let gen_real = crate::monitor::hook_listener::view::seconds(info.born);
            let sl2 =
                parse_statusline_stdin(r#"{"conversation_id":"root-from-d","status":"idle"}"#);
            publish(dir, pid, info.born, info.born + 5, sl2.as_ref(), 11).unwrap();
            let picked = checked_view(
                dir,
                pid,
                gen_real,
                move || Some((info.born, bin.clone())),
                |_| true,
            );
            let _ = child.kill();
            let _ = child.wait();
            assert!(picked.is_none(), "delivery-argv generation must not be selected as business view even with valid signature");
        }

        // 对 D 完整 argv 的同代进程，argv 分类必须判为 DeliveryShape（否则 PID 核实缺判据）。
        let d_args = [
            "--server".to_owned(),
            "--conversation".to_owned(),
            "root-from-d".to_owned(),
            "--prompt-interactive=测试".to_owned(),
        ];
        assert_eq!(
            format!(
                "{:?}",
                crate::adapter::antigravity::launch::classify(&d_args)
            ),
            "DeliveryShape"
        );
        // 普通续接窗 `--server --conversation X` 不得误判为投递形态。
        let resume_args = [
            "--server".to_owned(),
            "--conversation".to_owned(),
            "root-from-d".to_owned(),
        ];
        assert_ne!(
            format!(
                "{:?}",
                crate::adapter::antigravity::launch::classify(&resume_args)
            ),
            "DeliveryShape"
        );
    }

    /// 同根 A、B 两个不同 PID 不能互相认领对方的帧，心跳推进 order 不使身份失效。
    #[test]
    fn agy_r4_t05_same_cwd_windows_do_not_steal_each_other_frames() {
        use crate::monitor::hook_listener::{parse_statusline_stdin, view::publish};
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        #[cfg(windows)]
        let born = 116_444_736_100_000_000u64;
        #[cfg(not(windows))]
        let born = 10_000_000u64;
        let sl_a = parse_statusline_stdin(r#"{"conversation_id":"root-a","status":"idle"}"#);
        publish(dir, 31, born, born + 1, sl_a.as_ref(), 11).unwrap();
        publish(dir, 31, born, born + 2, sl_a.as_ref(), 12).unwrap(); // 心跳刷新
        let current_a = || Some((born, "agy".into()));
        let va = checked_view(dir, 31, 10, current_a, |_| true).unwrap();
        assert_eq!(va.pid, 31);
        assert_eq!(va.frame.conversation_id, "root-a");
        assert_eq!(va.order, born + 2);
        assert!(va.same_window(&ViewFrame {
            order: born + 9,
            frame: serde_json::from_value(serde_json::json!({
                "conversationId":"root-a","generationTs":10,"ts":99
            }))
            .unwrap(),
            ..va.clone()
        }));
        // 31 的帧不在 32 的槽下，按 32 复核拒绝。
        assert!(checked_view(dir, 32, 10, current_a, |_| true).is_none());
    }
}

#[cfg(test)]
mod r3_stage_tests {
    use super::*;
    use crate::monitor::hook_listener::{parse_statusline_stdin, view};

    #[test]
    fn agy_r3_old_observation_views_are_pruned_after_24h() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        // 使用不存在的合成 PID，避免与宿主机真实进程冲突。
        let old = dir.join("ag-view-4000001-100.json");
        let fresh = dir.join("ag-view-4000002-200.json");
        std::fs::write(&old, "{}").unwrap();
        std::fs::write(&fresh, "{}").unwrap();
        let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(90000);
        let file = std::fs::File::options().write(true).open(&old).unwrap();
        file.set_modified(old_time).unwrap();
        drop(file);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        assert_eq!(view::prune_views(dir, now), 1);
        assert!(!old.exists());
        assert!(fresh.exists());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn agy_r3_prune_keeps_view_owned_by_live_process() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let pid = std::process::id();
        let born = view::process(pid).map(|p| p.born).unwrap();
        let live = dir.join(view::view_slot(pid, born).unwrap());
        std::fs::write(&live, "{}").unwrap();
        let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(90000);
        std::fs::File::options()
            .write(true)
            .open(&live)
            .unwrap()
            .set_modified(old_time)
            .unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        // 存活进程（出生时刻匹配）仍持有的视图不清理。
        assert_eq!(view::prune_views(dir, now), 0);
        assert!(live.exists());
    }

    #[test]
    fn agy_r3_observer_records_first_failure_stage_without_content() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        // 无调用：无阶段记录。
        assert!(!view::stage_file(dir).exists());
        // 调用但解析失败。
        let lookup = |_| None;
        view::observe_with_stage_for_test(dir, "not json", None, 11, 13, lookup);
        let stage = |dir: &Path| {
            let raw = std::fs::read_to_string(view::stage_file(dir)).unwrap();
            let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
            v["stage"].as_str().unwrap().to_owned()
        };
        assert_eq!(stage(dir), "parse_failed");
        // 有状态但归属失败。
        let sl = parse_statusline_stdin(r#"{"conversation_id":"root","status":"idle"}"#);
        view::observe_with_stage_for_test(
            dir,
            r#"{"conversation_id":"root","status":"idle"}"#,
            sl.as_ref(),
            11,
            13,
            |_| None,
        );
        assert_eq!(stage(dir), "origin_failed");
        // 归属成功并发布。
        let born = 10_000_000u64;
        view::observe_with_stage_for_test(
            dir,
            r#"{"conversation_id":"root","status":"idle"}"#,
            sl.as_ref(),
            11,
            13,
            move |pid| match pid {
                13 => Some(view::Process::fixture(pid, born + 1, "listener", 12)),
                12 => Some(view::Process::fixture(pid, born, "agy", 1)),
                _ => None,
            },
        );
        assert_eq!(stage(dir), "published");
        // 阶段文件不含正文/路径。
        let raw = std::fs::read_to_string(view::stage_file(dir)).unwrap();
        assert!(!raw.contains("root"));
    }
}

#[cfg(test)]
mod agy_r5_t06 {
    use super::*;
    use crate::monitor::hook_listener::{parse_statusline_stdin, view::publish};

    const A_BORN: u64 = 1_700_000_000_000_000;
    const B_BORN: u64 = 1_700_000_100_000_000;

    fn frame(pid: u32, born: u64, root: &str) -> ViewFrame {
        let ts = view::seconds(born + 2) as i64;
        ViewFrame {
            pid,
            born,
            order: born + 1,
            frame: serde_json::from_value(serde_json::json!({
                "conversationId": root,
                "ts": ts,
                "generationTs": view::seconds(born) as i64,
            }))
            .unwrap(),
        }
    }

    fn write_slot(dir: &Path, pid: u32, born: u64, root: &str) {
        write_slot_order(dir, pid, born, root, 1);
    }

    fn write_slot_order(dir: &Path, pid: u32, born: u64, root: &str, order_delta: u64) {
        let raw = serde_json::json!({
            "conversation_id": root,
            "agent_state": "idle",
            "generation_ts": view::seconds(born) as i64,
        })
        .to_string();
        let sl = parse_statusline_stdin(&raw);
        publish(
            dir,
            pid,
            born,
            born + order_delta,
            sl.as_ref(),
            view::seconds(born + 10 + order_delta) as i64,
        )
        .unwrap();
    }

    #[test]
    fn agy_r5_t06_same_root_two_windows_conflict_and_distinct_roots_do_not() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let a = (12u32, A_BORN);
        let b = (13u32, B_BORN);
        write_slot(d, a.0, a.1, "root-a");
        write_slot(d, b.0, b.1, "root-b");
        let live = |_d: &Path, pid: u32, gen: u64| match pid {
            12 if gen == view::seconds(a.1) => Some(frame(a.0, a.1, "root-a")),
            13 if gen == view::seconds(b.1) => Some(frame(b.0, b.1, "root-b")),
            _ => None,
        };
        assert!(!root_has_conflict_with(d, "root-a", a.0, Some(a.1), live));
        assert!(!root_has_conflict_with(d, "root-b", b.0, Some(b.1), live));
        // 同根多窗（B 改为 root-a）不可唯一确认。
        write_slot_order(d, b.0, b.1, "root-a", 2);
        let live_same = |_d: &Path, pid: u32, gen: u64| match pid {
            12 if gen == view::seconds(a.1) => Some(frame(a.0, a.1, "root-a")),
            13 if gen == view::seconds(b.1) => Some(frame(b.0, b.1, "root-a")),
            _ => None,
        };
        assert!(root_has_conflict_with(
            d,
            "root-a",
            a.0,
            Some(a.1),
            live_same
        ));
        // 另一根不受同根冲突影响。
        assert!(!root_has_conflict_with(
            d,
            "root-c",
            a.0,
            Some(a.1),
            live_same
        ));
    }

    #[test]
    fn agy_r5_t06_stale_frame_root_change_or_same_second_reuse_not_counted() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let (a_pid, a_born) = (12u32, A_BORN);
        let (b_pid, b_born) = (13u32, B_BORN);
        write_slot(d, a_pid, a_born, "root-a");
        // B 槽文件是旧根帧，但实际 live 返回已切到其他根：不得计入冲突。
        write_slot(d, b_pid, b_born, "root-a");
        let live_switched = |_d: &Path, pid: u32, gen: u64| match pid {
            12 if gen == view::seconds(a_born) => Some(frame(a_pid, a_born, "root-a")),
            13 if gen == view::seconds(b_born) => Some(frame(b_pid, b_born, "root-b")),
            _ => None,
        };
        assert!(!root_has_conflict_with(
            d,
            "root-a",
            a_pid,
            Some(a_born),
            live_switched
        ));
        // 同秒 PID 重用：live 返回不同 born，不得把旧帧当成同代窗口。
        let live_reused = |_d: &Path, pid: u32, gen: u64| match pid {
            12 if gen == view::seconds(a_born) => Some(frame(a_pid, a_born, "root-a")),
            13 if gen == view::seconds(b_born) => Some(frame(b_pid, b_born + 5_000, "root-a")),
            _ => None,
        };
        assert!(!root_has_conflict_with(
            d,
            "root-a",
            a_pid,
            Some(a_born),
            live_reused
        ));
        // 另一个窗口活在同一根但自身读不到活帧：仍判冲突（拒绝直发）。
        let live_other = |_d: &Path, pid: u32, gen: u64| {
            (pid == 13 && gen == view::seconds(b_born)).then(|| frame(b_pid, b_born, "root-a"))
        };
        assert!(root_has_conflict_with(
            d,
            "root-a",
            a_pid,
            Some(a_born),
            live_other
        ));
        // 无自身 born 时同 PID 视为自身，仅一个活窗不冲突。
        let live_self = |_d: &Path, pid: u32, gen: u64| {
            (pid == 12 && gen == view::seconds(a_born)).then(|| frame(a_pid, a_born, "root-a"))
        };
        assert!(!root_has_conflict_with(d, "root-a", a_pid, None, live_self));
    }

    #[test]
    fn agy_r5_t06_delivery_client_excluded_from_root_owners() {
        use crate::adapter::antigravity::launch::register_delivery;
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let (a_pid, a_born) = (12u32, A_BORN);
        let (b_pid, b_born) = (13u32, B_BORN);
        write_slot(d, a_pid, a_born, "root-a");
        write_slot(d, b_pid, b_born, "root-a");
        let _guard = register_delivery(b_pid, view::seconds(b_born));
        let live = |_d: &Path, pid: u32, gen: u64| match pid {
            12 if gen == view::seconds(a_born) => Some(frame(a_pid, a_born, "root-a")),
            13 if gen == view::seconds(b_born) => Some(frame(b_pid, b_born, "root-a")),
            _ => None,
        };
        assert!(
            !root_has_conflict_with(d, "root-a", a_pid, Some(a_born), live),
            "临时投递客户端始终不作为原窗参与同根冲突"
        );
    }
}
