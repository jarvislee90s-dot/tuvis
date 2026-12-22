//! 按窗状态行的结构校验与在场复核。旧 P2 文件不进入此链。
use super::StatusLineFrame;
use crate::monitor::hook_listener::{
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

fn decode(path: &Path) -> Option<ViewFrame> {
    let v = view::read(path)?;
    let pid = v["pid"].as_u64()?.try_into().ok()?;
    let born = v["born"].as_u64()?;
    let order = v["order"].as_u64()?;
    if order <= born || path.file_name()?.to_str()? != view_slot(pid, born)? {
        return None;
    }
    let frame: StatusLineFrame = serde_json::from_value(v["frame"].clone()).ok()?;
    if !session_id_allowed(&frame.conversation_id)
        || frame.generation_ts != Some(view::seconds(born) as i64)
        || frame.ts < view::seconds(order) as i64
    {
        return None;
    }
    Some(ViewFrame {
        pid,
        born,
        order,
        frame,
    })
}

/// 只供有界排查。业务调用必须通过 live_view 按已知宿主直达并核验签名。
pub fn read_view_frames(dir: &Path) -> Vec<ViewFrame> {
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

pub(crate) fn live_view(dir: &Path, pid: u32, generation: u64) -> Option<ViewFrame> {
    diagnose_live_view(dir, pid, generation).ok()
}

pub(crate) fn diagnose_live_view(
    dir: &Path,
    pid: u32,
    generation: u64,
) -> Result<ViewFrame, ViewRefusal> {
    if crate::adapter::antigravity::launch::is_delivery(pid, generation) {
        return Err(ViewRefusal::ProcessUnverified);
    }
    checked_view_result(
        dir,
        pid,
        generation,
        || view::process(pid).map(|p| (p.born, p.exe)),
        signed,
    )
}

fn checked_view_result(
    dir: &Path,
    pid: u32,
    generation: u64,
    current: impl Fn() -> Option<(u64, std::path::PathBuf)>,
    verify: impl Fn(&Path) -> Result<(), ViewRefusal>,
) -> Result<ViewFrame, ViewRefusal> {
    let p = current().ok_or(ViewRefusal::ProcessUnverified)?;
    if generation == 0 || view::seconds(p.0) != generation {
        return Err(ViewRefusal::GenerationChanged);
    }
    let path = dir.join(view_slot(pid, p.0).ok_or(ViewRefusal::ProcessUnverified)?);
    // Absent, blocked, unsafe, partial and invalid frames are not distinguishable as proof.
    let before = decode(&path).ok_or(ViewRefusal::FrameUnavailable)?;
    verify(&p.1)?;
    if current().as_ref() != Some(&p) {
        return Err(ViewRefusal::WindowChanged);
    }
    let after = decode(&path).ok_or(ViewRefusal::FrameUnavailable)?;
    if after.frame.conversation_id != before.frame.conversation_id {
        return Err(ViewRefusal::WindowChanged);
    }
    if after != before {
        return Err(ViewRefusal::ObservationChanged);
    }
    Ok(before)
}

#[cfg(test)]
fn checked_view(
    dir: &Path,
    pid: u32,
    generation: u64,
    current: impl Fn() -> Option<(u64, std::path::PathBuf)>,
    verify: impl Fn(&Path) -> bool,
) -> Option<ViewFrame> {
    checked_view_result(dir, pid, generation, current, |exe| {
        verify(exe)
            .then_some(())
            .ok_or(ViewRefusal::SignatureUnverified)
    })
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
    assert!(
        checked_view(dir, 13, 10, current, |_| {
            put(13, 2, "");
            put(13, 3, "root");
            true
        })
        .is_none(),
        "同秒切走再切回必须使首次读取失效"
    );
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
        checked_view_result(dir, 12, 10, current, |_| panic!(
            "missing frame must fail first"
        )),
        Err(ViewRefusal::FrameUnavailable),
    );
    let frame = parse_statusline_stdin(r#"{"conversation_id":"test-root","status":"idle"}"#);
    publish(dir, 12, born, born + 1, frame.as_ref(), 11).unwrap();
    assert_eq!(
        checked_view_result(dir, 12, 10, current, |_| Err(ViewRefusal::SignaturePending)),
        Err(ViewRefusal::SignaturePending),
    );
    assert!(checked_view_result(dir, 12, 10, current, |_| Ok(())).is_ok());
    assert_eq!(
        checked_view_result(dir, 12, 10, current, |_| {
            publish(dir, 12, born, born + 2, frame.as_ref(), 11).unwrap();
            Ok(())
        }),
        Err(ViewRefusal::ObservationChanged),
    );
}
