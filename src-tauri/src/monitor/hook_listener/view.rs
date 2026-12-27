//! helper 与桌面共享原始创建时刻。秒级值只用于对齐已有 P2 卡片。
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub fn view_slot(pid: u32, born: u64) -> Option<String> {
    (pid != 0 && born != 0).then(|| format!("ag-view-{pid}-{born}.json"))
}

pub fn seconds(raw: u64) -> u64 {
    #[cfg(windows)]
    {
        (raw / 10_000_000).saturating_sub(11_644_473_600)
    }
    #[cfg(not(windows))]
    {
        raw / 1_000_000
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Process {
    pub pid: u32,
    pub born: u64,
    pub exe: PathBuf,
    parent: u32,
}

#[cfg(target_os = "macos")]
pub fn process(pid: u32) -> Option<Process> {
    use std::os::unix::ffi::OsStrExt;
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info) as i32;
    let mut path = [0u8; 4096];
    // SAFETY: 两次系统调用均传入对应可写缓冲区及真实容量。
    let got = unsafe {
        libc::proc_pidinfo(
            pid.try_into().ok()?,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    if got != size || info.pbi_pid != pid || info.pbi_start_tvsec == 0 {
        return None;
    }
    let len =
        unsafe { libc::proc_pidpath(pid as i32, path.as_mut_ptr().cast(), path.len() as u32) };
    if len <= 0 {
        return None;
    }
    Some(Process {
        pid,
        born: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
        parent: info.pbi_ppid,
        exe: PathBuf::from(std::ffi::OsStr::from_bytes(&path[..len as usize])),
    })
}

#[cfg(windows)]
pub(crate) fn pin_process(pid: u32) -> Option<std::os::windows::io::OwnedHandle> {
    try_pin_process(pid).ok()
}

#[cfg(windows)]
pub(crate) fn try_pin_process(
    pid: u32,
) -> windows::core::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    };
    // SAFETY: 仅接管 OpenProcess 成功返回的句柄，交由 OwnedHandle 唯一释放。
    unsafe {
        let h = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            pid,
        )?;
        Ok(OwnedHandle::from_raw_handle(h.0))
    }
}

#[cfg(windows)]
pub(crate) fn process_birth(handle: &std::os::windows::io::OwnedHandle, pid: u32) -> Option<u64> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{
        Foundation::{FILETIME, HANDLE, WAIT_TIMEOUT},
        System::Threading::{GetProcessId, GetProcessTimes, WaitForSingleObject},
    };
    let h = HANDLE(handle.as_raw_handle());
    let [mut c, mut e, mut k, mut u] = [FILETIME::default(); 4];
    // SAFETY: 调用期间持有原进程句柄，四项输出均为可写 FILETIME。
    // 运行期间退出时间未定义，只有零等待明确超时才表示该进程仍在场。
    unsafe {
        if pid == 0 || GetProcessId(h) != pid {
            return None;
        }
        GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u).ok()?;
        let born = (u64::from(c.dwHighDateTime) << 32) | u64::from(c.dwLowDateTime);
        live_birth(born, WaitForSingleObject(h, 0) == WAIT_TIMEOUT)
    }
}

#[cfg(windows)]
pub fn process(pid: u32) -> Option<Process> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let handle = pin_process(pid)?;
    let mut sys = System::new();
    let id = Pid::from_u32(pid);
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[id]),
        true,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::Always),
    );
    let p = sys.process(id)?;
    let born = process_birth(&handle, pid)?;
    Some(Process {
        pid,
        born,
        exe: p.exe()?.into(),
        parent: p.parent()?.as_u32(),
    })
}
#[cfg(not(any(target_os = "macos", windows)))]
pub fn process(_: u32) -> Option<Process> {
    None
}

/// 只读本进程的直接父代，不枚举命令行或环境。
#[cfg(any(target_os = "macos", windows))]
pub(crate) fn has_app_parent() -> bool {
    process(std::process::id()).is_some_and(|me| {
        same_image_parent(me.parent, process(me.parent).map(|p| p.born).unwrap_or(0))
    })
}
#[cfg(any(target_os = "macos", windows))]
pub(crate) fn same_image_parent(pid: u32, born: u64) -> bool {
    let Some(me) = process(std::process::id()) else {
        return false;
    };
    me.parent == pid
        && born < me.born
        && process(pid).is_some_and(|p| p.born == born && p.exe == me.exe)
}

fn origin(pid: u32, lookup: impl Fn(u32) -> Option<Process>) -> Option<(Process, u64)> {
    let first = lookup(pid)?;
    let order = first.born;
    let mut chain = vec![first];
    for _ in 0..5 {
        let child = chain.last()?;
        let next = lookup(child.parent)?;
        if next.born >= child.born || next.pid != child.parent {
            return None;
        }
        match next
            .exe
            .file_name()?
            .to_str()?
            .to_ascii_lowercase()
            .as_str()
        {
            "agy" | "agy.exe" => {
                if lookup(next.pid)? != next
                    || chain.iter().any(|p| lookup(p.pid).as_ref() != Some(p))
                {
                    return None;
                }
                return Some((next, order));
            }
            "sh" | "bash" | "zsh" | "dash" | "cmd.exe" | "powershell.exe" | "pwsh.exe" => {
                chain.push(next)
            }
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
impl Process {
    pub(crate) fn fixture(pid: u32, born: u64, exe: &str, parent: u32) -> Self {
        Self {
            pid,
            born,
            exe: exe.into(),
            parent,
        }
    }
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.is_symlink()
}

/// 从已知 home 开始逐层检查，拒绝经过链接或重解析点。
pub(crate) fn check_dir(dir: &Path, create: bool) -> io::Result<()> {
    if create {
        match fs::create_dir(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir() || is_link(&meta) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

pub(crate) fn check_observer_dir(dir: &Path, create: bool) -> io::Result<()> {
    let base = dir.parent().ok_or(io::ErrorKind::InvalidInput)?;
    if let Some(home) = base.parent() {
        check_dir(home, false)?;
    }
    check_dir(base, create)?;
    check_dir(&observer_dir(dir), create)
}

pub(crate) fn read_handle(file: fs::File, limit: u64) -> io::Result<Vec<u8>> {
    let meta = file.metadata()?;
    if meta.len() > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != meta.len() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

pub(crate) fn read_limited(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    read_handle(open_regular(path, false)?, limit)
}

pub(crate) fn atomic_write(path: &Path, body: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension(format!("{}.{}.tmp", std::process::id(), rand_suffix()));
    let mut file = fs::File::create_new(&tmp)?;
    let result = file.write_all(body);
    drop(file);
    let result = result.and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

pub(crate) fn open_regular(path: &Path, create: bool) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(create).create(create);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || is_link(&meta) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    Ok(file)
}

pub fn read(path: &Path) -> Option<Value> {
    let dir = path.parent()?;
    let before = super::cli_root::event_tree(dir)?;
    if path.with_extension("blocked").try_exists().ok()? {
        return None;
    }
    let raw = read_limited(path, 4096).ok()?;
    if super::cli_root::event_tree(dir)? != before {
        return None;
    }
    serde_json::from_slice(&raw).ok()
}

pub fn publish(
    dir: &Path,
    pid: u32,
    born: u64,
    order: u64,
    sl: Option<&super::ParsedStatusLine>,
    ts: i64,
) -> io::Result<bool> {
    publish_inner(dir, pid, born, order, sl, ts, None)
}

fn publish_detail(
    dir: &Path,
    pid: u32,
    born: u64,
    order: u64,
    sl: Option<&super::ParsedStatusLine>,
    ts: i64,
) -> io::Result<bool> {
    publish_inner(
        dir,
        pid,
        born,
        order,
        sl,
        ts,
        Some((super::install_record::current_epoch(dir).unwrap_or(0), None)),
    )
}

pub(super) fn lock_file_for(dst: &std::path::Path) -> io::Result<fs::File> {
    let lock = open_regular(&dst.with_extension("lock"), true)?;
    let start = std::time::Instant::now();
    loop {
        match fs2::FileExt::try_lock_exclusive(&lock) {
            Ok(()) => return Ok(lock),
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    && start.elapsed() < std::time::Duration::from_millis(75) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(2))
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "publish lock timeout",
                ));
            }
            Err(e) => return Err(e),
        }
    }
}

/// 窗口槽文件的一次性受控读取结果（同一句柄完成普通文件/大小/身份校验）。
#[derive(Clone, Debug, Default)]
struct SlotState {
    pub_order: u64,
    source_order: u64,
    frame: Option<Value>,
    config_epoch: Option<u64>,
    config_root_identity: Option<String>,
}

/// 同一句柄校验普通文件、4KiB 上限与 pid/born 后读取槽文件。
fn read_slot_state_unblocked(dst: &std::path::Path, pid: u32, born: u64) -> io::Result<SlotState> {
    use std::io::Read;
    match fs::symlink_metadata(dst) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(SlotState::default()),
        Err(e) => return Err(e),
        Ok(meta) => {
            if !meta.is_file() || meta.len() > 4096 {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
    }
    let file = open_regular(dst, false)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > 4096 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut raw = Vec::with_capacity(meta.len() as usize);
    file.take(4097).read_to_end(&mut raw)?;
    if raw.len() > 4096 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let v: Value =
        serde_json::from_slice(&raw).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
    if v["pid"].as_u64() != Some(u64::from(pid)) || v["born"].as_u64() != Some(born) {
        return Ok(SlotState::default());
    }
    let pub_order = v["order"].as_u64().unwrap_or(0);
    let source_order = v["sourceOrder"].as_u64().unwrap_or(pub_order);
    let frame = v.get("frame").cloned().filter(|f| f.is_object());
    Ok(SlotState {
        pub_order,
        source_order,
        frame,
        config_epoch: v["configEpoch"].as_u64(),
        config_root_identity: v["configRootIdentity"]
            .as_str()
            .filter(|value| value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_owned),
    })
}

/// 在窗口文件锁内读取水位、比较并提交，消除两个 helper 同序互写 `frame:null` 的 TOCTOU。
/// 直调（`monotonic=false`）保持原语义：同序写入失效水位防迟到恢复。
/// 观察器调用（`monotonic=true`）：来源顺序 `source_order` 单调且晚于上次成功写入才写有效帧；
/// 同序或倒退时不破坏已有有效帧（若已有有效帧则原样保留返回 `Ok(false)`，无有效帧时写失效水位）。
fn publish_inner(
    dir: &Path,
    pid: u32,
    born: u64,
    source_order: u64,
    sl: Option<&super::ParsedStatusLine>,
    ts: i64,
    observer: Option<(u64, Option<&super::cli_root::ConfigRoot>)>,
) -> io::Result<bool> {
    let observer_epoch = observer.map(|(epoch, _)| epoch);
    let monotonic = observer.is_some();
    let Some(name) = view_slot(pid, born) else {
        return Ok(false);
    };
    if source_order <= born {
        return Ok(false);
    }
    if let Some(base) = dir.parent() {
        if let Some(root) = base.parent() {
            check_dir(root, false)?;
        }
        check_dir(base, true)?;
    }
    check_dir(dir, true)?;
    let dst = dir.join(name);
    let result = (|| -> io::Result<bool> {
        let lock = lock_file_for(&dst)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if lock.metadata()?.nlink() == 0 {
                return Err(io::ErrorKind::NotFound.into());
            }
        }
        #[cfg(windows)]
        if !dst.with_extension("lock").try_exists()? {
            return Err(io::ErrorKind::NotFound.into());
        }
        if observer
            .and_then(|(_, root)| root)
            .is_some_and(|root| !root.is_current())
        {
            return Ok(false);
        }
        if observer_epoch
            .is_some_and(|epoch| super::install_record::current_epoch(dir).unwrap_or(0) != epoch)
        {
            return Ok(false);
        }
        let slot = read_slot_state_unblocked(&dst, pid, born)?;
        let (prev_pub_order, prev_source_order) = (slot.pub_order, slot.source_order);
        let current_frame = slot.frame;
        let slot_had_frame = current_frame.is_some();
        if monotonic && source_order < prev_source_order {
            // 迟到的来源输入（无论 sl=None 还是旧有效帧）：一律不改写当前槽，返回 false 表示未写入新帧。
            return Ok(false);
        }
        let effective_pub_order = if monotonic {
            prev_pub_order
                .max(prev_source_order)
                .saturating_add(1)
                .max(source_order)
        } else {
            source_order
        };
        if !monotonic && source_order < prev_pub_order {
            return Ok(false);
        }
        let frame: Option<Value> = if monotonic {
            if sl.is_some() {
                if source_order > prev_source_order || current_frame.is_none() {
                    sl.map(|sl| {
                        let mut f: Value = serde_json::from_str(&super::statusline_body(sl, ts))
                            .unwrap_or(Value::Null);
                        f["generationTs"] = json!(seconds(born));
                        f
                    })
                } else {
                    current_frame
                }
            } else if source_order > prev_source_order {
                None
            } else {
                current_frame
            }
        } else if sl.is_some() && prev_pub_order < source_order {
            sl.map(|sl| {
                let mut f: Value =
                    serde_json::from_str(&super::statusline_body(sl, ts)).unwrap_or(Value::Null);
                f["generationTs"] = json!(seconds(born));
                f
            })
        } else {
            None
        };
        let frame_is_object = frame.as_ref().is_some_and(|f| f.is_object());

        let tmp = dir.join(format!(
            ".ag-view-{}-{}.tmp",
            std::process::id(),
            rand_suffix()
        ));
        {
            let mut f = fs::File::create_new(&tmp)?;
            let mut body = json!({"pid":pid,"born":born,"order":effective_pub_order,"sourceOrder":source_order.max(prev_source_order),"frame":frame});
            // 同序保留的帧必须保留原始代际，不能被本次心跳改签。
            let (epoch, root_identity) = if source_order == prev_source_order && slot_had_frame {
                (slot.config_epoch, slot.config_root_identity)
            } else {
                // 只认本次 helper 自身受控目录。在窗口锁内重验，换根时仍可阅读，但不能用于授权。
                let identity = observer
                    .and_then(|(_, root)| root)
                    .filter(|root| root.is_current())
                    .and_then(|root| root.fingerprint());
                (observer_epoch, identity)
            };
            if let Some(identity) = root_identity {
                body["configRootIdentity"] = json!(identity);
            }
            if let Some(epoch) = epoch {
                body["configEpoch"] = json!(epoch);
            }
            let res = f.write_all(body.to_string().as_bytes());
            drop(f);
            if let Err(e) = res {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
            if let Err(e) = fs::rename(&tmp, &dst) {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
        }
        // 只有本次确实提交了有效状态帧才解除阻断；同序无效输入（sl=None）不得清除 .blocked。
        if sl.is_some() && frame_is_object {
            let _ = fs::remove_file(dst.with_extension("blocked"));
        }
        Ok(frame_is_object)
    })();
    if result.is_err() {
        let _ = fs::File::create_new(dst.with_extension("blocked"));
    }
    result
}

fn rand_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(1);
    format!("{:x}", SEQ.fetch_add(1, Ordering::Relaxed))
}

/// 观察记录清理周期（R3 Task 24）：删除 24h 前发布且当前无活进程认领的视图记录，
/// 与看板 24h 新鲜窗同口径；不删除近期记录，避免与并发核验冲突。
pub fn prune_window_stages(dir: &Path, now_ts: i64) -> usize {
    if check_observer_dir(dir, false).is_err() {
        return 0;
    }
    let mut removed = 0;
    if let Ok(entries) = fs::read_dir(observer_dir(dir)) {
        for entry in entries.take(2048).flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !(name.starts_with("ag-window-") && name.ends_with(".json")) {
                continue;
            }
            let stem = name.trim_end_matches(".json").strip_prefix("ag-window-");
            let Some(stem) = stem else { continue };
            let mut parts = stem.split('-');
            let pid = parts.next().and_then(|p| p.parse::<u32>().ok());
            let born = parts.next().and_then(|b| b.parse::<u64>().ok());
            let alive = pid
                .zip(born)
                .and_then(|(p, b)| process(p).map(|pr| pr.born == b))
                .unwrap_or(false);
            if alive {
                continue;
            }
            let age = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| now_ts - d.as_secs() as i64)
                .unwrap_or(0);
            if age > 86400 && fs::remove_file(entry.path()).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

pub fn prune_views(dir: &Path, now_ts: i64) -> usize {
    if super::cli_root::event_tree(dir).is_none() {
        return 0;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.take(4096).flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !(name.starts_with("ag-view-") && name.ends_with(".json")) {
            continue;
        }
        // 仍被存活进程认领的视图记录不清理（进程出生时刻必须匹配）。
        let live = name
            .strip_prefix("ag-view-")
            .and_then(|s| s.strip_suffix(".json"))
            .and_then(|s| s.split_once('-'))
            .and_then(|(pid, born)| Some((pid.parse::<u32>().ok()?, born.parse::<u64>().ok()?)))
            .and_then(|(pid, born)| process(pid).filter(|p| p.born == born));
        if live.is_some() {
            continue;
        }
        let Some(age) = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| now_ts - d.as_secs() as i64)
        else {
            continue;
        };
        if age > 86400 && fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

pub fn observe(dir: &Path, input: &str, sl: Option<&super::ParsedStatusLine>, ts: i64) {
    if dir
        .parent()
        .is_some_and(|base| base.exists() && check_dir(base, false).is_err())
    {
        return;
    }
    let _ = prune_views(dir, ts);
    let _ = prune_window_stages(dir, ts);
    observe_with(dir, input, sl, ts, std::process::id(), process)
}

/// 观察器分阶段诊断（脱敏：仅阶段名与时间，不含正文/参数/路径）。
/// 供桌面后端区分「未调用 / 调用但解析失败 / 归属失败 / 发布失败 / 读取失败」。
/// 阶段文件放在事件目录之外，保持 helper 事件目录「非法输入零落盘」的既有红线，
/// 同时让桌面后端可按同一路径读取脱敏阶段。
pub fn stage_file(dir: &Path) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    dir.to_string_lossy().hash(&mut h);
    let parent = dir.parent().unwrap_or(dir);
    parent
        .join(".tuvis-observer")
        .join(format!("ag-observer-{:016x}.json", h.finish()))
}

pub fn install_record_file(dir: &Path) -> PathBuf {
    observer_file(dir, "ag-install")
}

/// 进程创建原始时间换算为 Unix 毫秒（与 `seconds` 同口径但保留毫秒）。
pub fn born_unix_ms(raw: u64) -> i64 {
    #[cfg(windows)]
    {
        (raw / 10_000) as i64 - 11_644_473_600_000
    }
    #[cfg(not(windows))]
    {
        (raw / 1_000) as i64
    }
}

fn observer_dir(dir: &Path) -> PathBuf {
    dir.parent().unwrap_or(dir).join(".tuvis-observer")
}

fn observer_file(dir: &Path, name: &str) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    dir.to_string_lossy().hash(&mut h);
    observer_dir(dir).join(format!("{name}-{:x}.json", h.finish()))
}

/// 具体窗口（pid+born 已核验归属）的观察器阶段文件路径。
pub fn window_stage_file(dir: &Path, pid: u32, born: u64) -> PathBuf {
    observer_file(dir, &format!("ag-window-{pid}-{born}"))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WindowStage {
    pid: u32,
    born: u64,
    order: u64,
    source_order: u64,
    config_epoch: u64,
    stage: String,
    ts: i64,
}

fn window_stage(dir: &Path, pid: u32, born: u64) -> Option<WindowStage> {
    check_observer_dir(dir, false).ok()?;
    let raw = read_limited(&window_stage_file(dir, pid, born), 4096).ok()?;
    let s: WindowStage = serde_json::from_slice(&raw).ok()?;
    (pid != 0
        && born != 0
        && s.pid == pid
        && s.born == born
        && s.order > born
        && s.source_order == s.order
        && matches!(
            s.stage.as_str(),
            "published"
                | "publish_failed"
                | "publish_lock_timeout"
                | "publish_skipped_stale"
                | "statusline_fields_invalid"
        ))
    .then_some(s)
}

/// 原始读回只用于排查。业务必须一次校验当前安装记录、窗口身份及发布顺序。
pub fn window_stage_generation(dir: &Path, pid: u32, born: u64) -> Option<u64> {
    Some(window_stage(dir, pid, born)?.config_epoch)
}

pub fn read_window_stage(dir: &Path, pid: u32, born: u64) -> Option<String> {
    Some(window_stage(dir, pid, born)?.stage)
}

pub(crate) fn current_window_stage(
    dir: &Path,
    pid: u32,
    born: u64,
    root: &str,
    rec: &super::install_record::InstallRecord,
) -> Option<String> {
    let s = window_stage(dir, pid, born)?;
    let now = super::now_unix();
    if s.config_epoch != rec.epoch
        || s.config_epoch == 0
        || s.ts < seconds(s.order) as i64
        || s.ts > now
        || s.ts < now.saturating_sub(86400)
        || born_unix_ms(s.order) < rec.observed_at_ms()
    {
        return None;
    }
    let slot = dir.join(view_slot(pid, born)?);
    check_dir(dir, false).ok()?;
    if s.stage == "published" {
        let v = read(&slot)?;
        if v["pid"].as_u64()? != u64::from(pid)
            || v["born"].as_u64()? != born
            || v["sourceOrder"].as_u64()? != s.order
            || v["order"].as_u64()? < s.order
            || v["configEpoch"].as_u64()? != s.config_epoch
            || v["frame"]["conversationId"].as_str()? != root
            || v["frame"]["generationTs"].as_u64()? != seconds(born)
        {
            return None;
        }
    } else if read(&slot)
        .and_then(|v| v["sourceOrder"].as_u64())
        .is_some_and(|order| order > s.order)
    {
        return None;
    }
    (super::install_record::current_epoch(dir) == Some(rec.epoch)).then_some(s.stage)
}

fn record_window_stage(
    dir: &Path,
    pid: u32,
    born: u64,
    source_order: u64,
    stage: &str,
    ts: i64,
    config_epoch: u64,
) {
    let dst = window_stage_file(dir, pid, born);
    if check_observer_dir(dir, true).is_err() {
        return;
    }
    let Ok(_guard) = lock_file_for(&dst) else {
        return;
    };
    if super::install_record::current_epoch(dir).unwrap_or(0) != config_epoch
        || window_stage(dir, pid, born).is_some_and(|previous| {
            previous.source_order > source_order
                || (previous.source_order == source_order
                    && previous.stage == "published"
                    && stage != "published")
        })
    {
        return;
    }
    let body = json!({
        "stage":stage,"pid":pid,"born":born,"order":source_order,"sourceOrder":source_order,
        "ts":ts,"configEpoch":config_epoch
    });
    let _ = atomic_write(&dst, body.to_string().as_bytes());
}

pub fn record_stage(dir: &Path, stage: &str, ts: i64) {
    if check_observer_dir(dir, true).is_err() {
        return;
    }
    let body = json!({"stage":stage,"ts":ts});
    let _ = atomic_write(&stage_file(dir), body.to_string().as_bytes());
}

#[cfg(test)]
pub(crate) fn observe_with_stage_for_test(
    dir: &Path,
    input: &str,
    sl: Option<&super::ParsedStatusLine>,
    ts: i64,
    pid: u32,
    lookup: impl Fn(u32) -> Option<Process>,
) {
    observe_with_stage(dir, input, sl, ts, pid, lookup)
}

fn observe_with_stage(
    dir: &Path,
    input: &str,
    sl: Option<&super::ParsedStatusLine>,
    ts: i64,
    pid: u32,
    lookup: impl Fn(u32) -> Option<Process>,
) {
    let install = super::install_record::load(dir);
    let epoch = install.as_ref().map_or(0, |r| r.epoch);
    let initial_root = install
        .as_ref()
        .and_then(|_| super::cli_root::ConfigRoot::before_publication(dir));
    record_stage(dir, "invoked", ts);
    let Ok(v) = serde_json::from_str::<Value>(input) else {
        record_stage(dir, "parse_failed", ts);
        return;
    };
    if ["hook_event_name", "hookEventName", "event", "eventName"]
        .iter()
        .any(|k| v.get(k).is_some())
    {
        record_stage(dir, "hook_payload", ts);
        return;
    }
    let looks_statuslike = [
        "conversation_id",
        "conversationId",
        "agent_state",
        "agentState",
        "status",
        "cycle_mode",
        "cycleMode",
        "task_count",
        "taskCount",
        "subagents",
        "artifact_count",
        "artifactCount",
        "tool_confirmation_pending",
        "toolConfirmationPending",
    ]
    .iter()
    .any(|k| v.get(k).is_some());
    if sl.is_none() && !looks_statuslike {
        record_stage(dir, "parse_failed", ts);
        return;
    }
    let Some((p, raw_order)) = origin(pid, lookup) else {
        record_stage(dir, "origin_failed", ts);
        return;
    };
    // 在归属已核实（拿到精确 pid+born）之后：传入来源序 `raw_order`（listener born），
    // `publish_inner` 在窗口锁内与持久化水位原子比较，保证单调递增且并发安全。
    let order = raw_order;
    // stdin 可能跨升级才写完。旧 helper 不能在新安装代际签发观察。
    #[cfg(not(test))]
    if install.is_some_and(|r| born_unix_ms(order) < r.observed_at_ms()) {
        return;
    }
    // 首次有效观察可能还没有 events。只在已有受管安装、已核实父链后创建。
    let config = initial_root
        .filter(|_| sl.is_some())
        .and_then(|root| root.at_publication(dir));
    let observer = Some((epoch, config.as_ref()));
    if sl.is_none() {
        match publish_inner(dir, p.pid, p.born, order, None, ts, observer) {
            Ok(_) => {
                let persisted_src = read_slot_state_unblocked(
                    &dir.join(view_slot(p.pid, p.born).unwrap()),
                    p.pid,
                    p.born,
                )
                .map(|s| s.source_order)
                .unwrap_or(order);
                // 锁内若因 order < prev_source_order 提前跳过，sourceOrder 保持不变且大于 order。
                let st = if persisted_src > order {
                    "publish_skipped_stale"
                } else {
                    "statusline_fields_invalid"
                };
                record_window_stage(dir, p.pid, p.born, order, st, ts, epoch);
                record_stage(dir, st, ts);
            }
            Err(e) if e.kind() == io::ErrorKind::TimedOut => {
                record_window_stage(dir, p.pid, p.born, order, "publish_lock_timeout", ts, epoch);
                record_stage(dir, "publish_lock_timeout", ts);
            }
            Err(_) => {
                record_window_stage(dir, p.pid, p.born, order, "publish_failed", ts, epoch);
                record_stage(dir, "publish_failed", ts);
            }
        }
        return;
    }
    match publish_inner(dir, p.pid, p.born, order, sl, ts, observer) {
        Ok(_) => {
            let slot_path = dir.join(view_slot(p.pid, p.born).unwrap());
            let slot = read_slot_state_unblocked(&slot_path, p.pid, p.born).ok();
            let has_valid = slot.as_ref().is_some_and(|s| s.frame.is_some());
            let persisted_src = slot.map(|s| s.source_order).unwrap_or(order);
            let st = if has_valid && order >= persisted_src {
                "published"
            } else {
                "publish_skipped_stale"
            };
            record_window_stage(dir, p.pid, p.born, order, st, ts, epoch);
            record_stage(dir, st, ts);
        }
        Err(e) if e.kind() == io::ErrorKind::TimedOut => {
            record_window_stage(dir, p.pid, p.born, order, "publish_lock_timeout", ts, epoch);
            record_stage(dir, "publish_lock_timeout", ts);
        }
        Err(_) => {
            record_window_stage(dir, p.pid, p.born, order, "publish_failed", ts, epoch);
            record_stage(dir, "publish_failed", ts);
        }
    }
}

fn observe_with(
    dir: &Path,
    input: &str,
    sl: Option<&super::ParsedStatusLine>,
    ts: i64,
    pid: u32,
    lookup: impl Fn(u32) -> Option<Process>,
) {
    observe_with_stage(dir, input, sl, ts, pid, lookup);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn agy_p4_t04_parent_chain_is_rechecked() {
        let lookup = |pid| {
            let (parent, name) = match pid {
                3 => (2, "listener"),
                2 => (1, "sh"),
                1 => (0, "agy"),
                _ => return None,
            };
            Some(Process {
                pid,
                born: pid as u64,
                exe: name.into(),
                parent,
            })
        };
        assert_eq!(origin(3, lookup).unwrap().0.pid, 1);
        assert!(origin(3, |_| None).is_none());
        let called = std::cell::Cell::new(false);
        assert!(origin(3, |pid| {
            let mut p = lookup(pid)?;
            if pid == 2 && called.replace(true) {
                p.parent = 4;
            }
            Some(p)
        })
        .is_none());
        assert!(origin(3, |pid| {
            let mut p = lookup(pid)?;
            if pid == 2 {
                p.born = 4;
            }
            Some(p)
        })
        .is_none());
    }
}

#[cfg(test)]
pub(crate) fn observe_fixture(dir: &Path, input: &str, born: u64, seq: u64) {
    let sl = super::parse_statusline_stdin(input);
    observe_with(dir, input, sl.as_ref(), 11, 13, |pid| match pid {
        13 => Some(Process {
            pid,
            born: born + seq,
            exe: "listener".into(),
            parent: 12,
        }),
        12 => Some(Process {
            pid,
            born,
            exe: "agy".into(),
            parent: 1,
        }),
        _ => None,
    });
}

#[test]
fn agy_p4_t06_wait_result() {
    assert_eq!(live_birth(123, true), Some(123));
    assert_eq!(live_birth(123, false), None);
    assert_eq!(live_birth(0, true), None);
}

#[cfg(any(windows, test))]
fn live_birth(born: u64, wait_timed_out: bool) -> Option<u64> {
    (born != 0 && wait_timed_out).then_some(born)
}

#[cfg(test)]
mod tests_r4 {
    use super as view;
    use super::super::parse_statusline_stdin;
    use super::*;
    use serde_json::Value;
    use std::{cell::Cell, fs, path::Path};
    use view::Process;

    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    /// 构造父链 lookup：listener 进程 pid（born = agy_born + listener_offset）→ agy 进程（pid = agy_pid, born = agy_born）。
    /// listener_offset 可变，模拟真实 statusLine 每次调用新起 helper 进程（origin 返回的 order = listener born）。
    fn chain_lookup(
        agy_pid: u32,
        agy_born: u64,
        listener_pid: u32,
        listener_offset: &Cell<u64>,
    ) -> impl Fn(u32) -> Option<Process> + '_ {
        move |pid| match pid {
            p if p == listener_pid => Some(Process::fixture(
                listener_pid,
                agy_born + listener_offset.get(),
                "listener",
                agy_pid,
            )),
            p if p == agy_pid => Some(Process::fixture(agy_pid, agy_born, "agy", 1)),
            _ => None,
        }
    }

    fn slot_value(dir: &Path, pid: u32, born: u64) -> Option<Value> {
        view::read(&dir.join(view::view_slot(pid, born).unwrap()))
    }

    #[test]
    fn agy_r4_window_stage_isolated_between_two_windows_and_unassigned() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("events");
        let born_a = 1_700_000_000_000_000u64;
        let born_b = 1_700_000_100_000_000u64;
        let valid_b = r#"{"conversation_id":"root-b","agent_state":"idle"}"#;
        let sl_b = parse_statusline_stdin(valid_b);
        assert!(sl_b.is_some(), "valid statusline b must parse");

        // 窗口 B 先发布合法状态行。
        let offset_b = Cell::new(5_000_000);
        let lookup_b = chain_lookup(1202, born_b, 1302, &offset_b);
        view::observe_with_stage_for_test(
            &dir,
            valid_b,
            sl_b.as_ref(),
            1_700_000_200,
            1302,
            lookup_b,
        );
        assert_eq!(
            view::read_window_stage(&dir, 1202, born_b).as_deref(),
            Some("published"),
            "window B must record published in its own stage file"
        );
        assert_eq!(
            view::read_window_stage(&dir, 1201, born_a),
            None,
            "window A has not been observed yet"
        );

        // 窗口 A 归属失败（lookup 返回 None）：只记未归属全局阶段，不写任何窗口文件、不覆盖 B。
        let no_lookup = |_pid: u32| None;
        view::observe_with_stage_for_test(
            &dir,
            r#"{"conversation_id":"root-a","agent_state":"idle"}"#,
            parse_statusline_stdin(r#"{"conversation_id":"root-a","agent_state":"idle"}"#).as_ref(),
            1_700_000_201,
            1301,
            no_lookup,
        );
        assert_eq!(
            view::read_window_stage(&dir, 1201, born_a),
            None,
            "unattributable origin failure must not be written to any window stage"
        );
        assert_eq!(
            view::read_window_stage(&dir, 1202, born_b).as_deref(),
            Some("published"),
            "window A origin failure must not overwrite window B published stage"
        );
        assert!(!view::window_stage_file(&dir, 1201, born_a).exists());
        let global_stage: Value = serde_json::from_str(
            &fs::read_to_string(view::stage_file(&dir)).expect("global stage file must exist"),
        )
        .unwrap();
        assert_eq!(
            global_stage["stage"].as_str(),
            Some("origin_failed"),
            "global stage file keeps origin_failed for early failure diagnosis"
        );

        // 窗口 A 后续归属成功并产生合法状态行：A 变为 published，B 仍保持 published 且互不覆盖。
        let offset_a = Cell::new(5_000_000);
        let lookup_a = chain_lookup(1201, born_a, 1301, &offset_a);
        let valid_a = r#"{"conversation_id":"root-a","agent_state":"idle"}"#;
        let sl_a = parse_statusline_stdin(valid_a);
        view::observe_with_stage_for_test(
            &dir,
            valid_a,
            sl_a.as_ref(),
            1_700_000_202,
            1301,
            lookup_a,
        );
        assert_eq!(
            view::read_window_stage(&dir, 1201, born_a).as_deref(),
            Some("published"),
            "window A must record published after valid observation"
        );
        assert_eq!(
            view::read_window_stage(&dir, 1202, born_b).as_deref(),
            Some("published"),
            "window B stage must remain published after window A publishes"
        );
        let a_stage_raw = fs::read_to_string(view::window_stage_file(&dir, 1201, born_a)).unwrap();
        assert!(
            a_stage_raw.contains("\"pid\":1201"),
            "window stage body must carry verified pid: {a_stage_raw}"
        );
        assert!(
        !a_stage_raw.contains("root-a") && !a_stage_raw.contains("listener"),
        "window stage must be redacted (no conversation body or exe/command text): {a_stage_raw}"
    );
        // 窗口归属记录互不覆盖。
        let b_view = slot_value(&dir, 1202, born_b).expect("B view slot must exist");
        assert_eq!(
            b_view["frame"]["conversationId"].as_str(),
            Some("root-b"),
            "B view slot must still hold B conversation"
        );
    }

    #[test]
    fn agy_r4_empty_conversation_or_missing_status_fields_not_published_as_observed() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("events");
        let born = 1_700_000_000_000_000u64;
        let pid = 2201;
        let listener_offset = Cell::new(5_000_000);

        for (label, bad_input) in [
            (
                "empty conversation_id",
                r#"{"conversation_id":"","agent_state":"idle"}"#,
            ),
            (
                "unknown agent_state",
                r#"{"conversation_id":"conv-empty","agent_state":"not-a-state"}"#,
            ),
            ("conversation_id only", r#"{"conversation_id":"conv-only"}"#),
        ] {
            assert!(
                parse_statusline_stdin(bad_input).is_none(),
                "{label}: fixture must not parse into a valid statusline"
            );
            // 每次调用使用新的 listener born（模拟新起 helper 进程，order 递增）。
            let next_offset = listener_offset.get() + 1_000_000;
            listener_offset.set(next_offset);
            let ts = view::seconds(born + next_offset) as i64 + 10;
            let sl = parse_statusline_stdin(bad_input);
            view::observe_with_stage_for_test(
                &dir,
                bad_input,
                sl.as_ref(),
                ts,
                2301,
                chain_lookup(pid, born, 2301, &listener_offset),
            );

            let stage = view::read_window_stage(&dir, pid, born);
            assert_ne!(
                stage.as_deref(),
                Some("published"),
                "{label}: invalid statusline must not be marked published"
            );
            assert_eq!(
                stage.as_deref(),
                Some("statusline_fields_invalid"),
                "{label}: window stage must report statusline_fields_invalid"
            );
            let slot_path = dir.join(view::view_slot(pid, born).unwrap());
            match view::read(&slot_path) {
                None => {}
                Some(v) => assert!(
                    v["frame"].is_null(),
                    "{label}: invalid statusline must not write a valid frame into view slot: {v}"
                ),
            }
        }

        // 随后真正合法的状态行可以恢复 published 且产生可读有效帧。
        let next_offset = listener_offset.get() + 1_000_000;
        listener_offset.set(next_offset);
        let valid = r#"{"conversation_id":"conv-real","agent_state":"idle"}"#;
        let sl = parse_statusline_stdin(valid);
        let ts = view::seconds(born + next_offset) as i64 + 10;
        view::observe_with_stage_for_test(
            &dir,
            valid,
            sl.as_ref(),
            ts,
            2301,
            chain_lookup(pid, born, 2301, &listener_offset),
        );
        assert_eq!(
            view::read_window_stage(&dir, pid, born).as_deref(),
            Some("published"),
            "subsequent valid statusline must recover window stage to published"
        );
        let v = slot_value(&dir, pid, born).expect("view slot must exist after valid publish");
        assert_eq!(
            v["frame"]["conversationId"].as_str(),
            Some("conv-real"),
            "valid statusline after invalid ones must write a non-null frame"
        );
    }

    #[test]
    fn agy_r4_publish_lock_contention_stage_distinct_from_io_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("events");
        let born = 1_700_000_000_000_000u64;
        let pid = 3201;
        fs::create_dir_all(&dir).unwrap();

        let lock_path = dir
            .join(view::view_slot(pid, born).unwrap())
            .with_extension("lock");
        let lock_file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .expect("open lock file");
        fs2::FileExt::lock_exclusive(&lock_file).expect("acquire exclusive lock");

        let valid = r#"{"conversation_id":"conv-lock","agent_state":"idle"}"#;
        let sl = parse_statusline_stdin(valid);
        let offset = Cell::new(5_000_000);
        let ts = view::seconds(born + offset.get()) as i64 + 10;
        view::observe_with_stage_for_test(
            &dir,
            valid,
            sl.as_ref(),
            ts,
            3301,
            chain_lookup(pid, born, 3301, &offset),
        );
        assert_eq!(
            view::read_window_stage(&dir, pid, born).as_deref(),
            Some("publish_lock_timeout"),
            "lock contention timeout must be reported distinctly from published/publish_failed"
        );

        drop(lock_file);
        // 释放锁后新一次调用（新 listener born → 新 order）恢复 published。
        offset.set(6_000_000);
        let ts2 = view::seconds(born + offset.get()) as i64 + 10;
        view::observe_with_stage_for_test(
            &dir,
            valid,
            sl.as_ref(),
            ts2,
            3301,
            chain_lookup(pid, born, 3301, &offset),
        );
        assert_eq!(
            view::read_window_stage(&dir, pid, born).as_deref(),
            Some("published"),
            "after releasing lock a new publish must recover to published"
        );
    }

    #[cfg(all(unix, not(feature = "hook-listener")))]
    #[test]
    fn agy_r4_listener_state_detects_non_executable_file() {
        use crate::services::antigravity_remote::{listener_state, preflight_status};
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("listener");
        fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_ne!(
            listener_state(&path, None),
            "present",
            "non-executable listener (0644) must not be reported as present"
        );
        assert_eq!(
            listener_state(&path, None),
            "notExecutable",
            "non-executable listener (0644) should report notExecutable"
        );
        assert!(
            preflight_status("auto-start", "managed", "notExecutable").is_err(),
            "preflight_status must reject notExecutable listener"
        );

        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            listener_state(&path, None),
            "present",
            "executable listener (0755) must report present"
        );
        assert_eq!(
            preflight_status("auto-start", "managed", "present"),
            Ok(()),
            "preflight_status must accept present listener"
        );
    }

    /// 实测核对「同一窗口第二次心跳是否把有效帧写成 frame:null」与失效水位语义。
    #[test]
    fn agy_r4_heartbeat_refresh_and_stale_order_behavior() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        // 走既有 observe_fixture：seq=1 后 seq=2（listener born 递增 → order 递增）。
        let born = 10_000_000u64;
        view::observe_fixture(
            dir,
            r#"{"conversation_id":"hb-root","agent_state":"idle"}"#,
            born,
            1,
        );
        let first = slot_value(dir, 12, born).expect("first heartbeat slot must exist");
        assert!(
            first["frame"].is_object(),
            "first heartbeat must publish a non-null frame: {first}"
        );
        view::observe_fixture(
            dir,
            r#"{"conversation_id":"hb-root","agent_state":"working"}"#,
            born,
            2,
        );
        let second = slot_value(dir, 12, born).expect("second heartbeat slot must exist");
        assert!(
            second["frame"].is_object(),
            "second heartbeat with increasing order must keep a non-null frame: {second}"
        );
        assert_eq!(second["frame"]["status"].as_str(), Some("working"));

        // 对照：若两次调用 order 完全相同（listener 未重生），同序合法帧不恢复旧目标（既有防重契约）。
        let sl = parse_statusline_stdin(r#"{"conversation_id":"hb-root","agent_state":"idle"}"#);
        let fixed_order = born + 100;
        view::publish(dir, 12, born, fixed_order, sl.as_ref(), 100).unwrap();
        // 先用更大 order 写入失效水位（模拟空会话失效）。
        view::publish(dir, 12, born, fixed_order + 10, None, 101).unwrap();
        view::publish(dir, 12, born, fixed_order + 5, sl.as_ref(), 102).unwrap();
        let stale = slot_value(dir, 12, born).unwrap();
        assert!(
            stale["frame"].is_null(),
            "late older-order frame must not restore invalidated binding: {stale}"
        );

        // 关键根因实证：真实 statusLine 若在同一 listener 进程内被重复观察（或 origin 返回的 order
        // 恒为同一值），第二次合法心跳的 order == previous，会被 previous < order 过滤成 frame:null。
        let tmp2 = tempfile::tempdir().unwrap();
        let dir2 = tmp2.path().join("events");
        let born2 = 1_700_000_000_000_000u64;
        let offset2 = Cell::new(5_000_000); // 固定不变 → origin order 恒为 born2 + 5_000_000
        for status in ["idle", "working"] {
            let raw = format!(r#"{{"conversation_id":"fixed-order","agent_state":"{status}"}}"#);
            let sl2 = parse_statusline_stdin(&raw);
            view::observe_with_stage_for_test(
                &dir2,
                &raw,
                sl2.as_ref(),
                1_700_000_300,
                4401,
                chain_lookup(4201, born2, 4401, &offset2),
            );
        }
        let after_two = slot_value(&dir2, 4201, born2).unwrap();
        assert!(
        after_two["frame"].is_object(),
        "two consecutive valid statusline observations with unchanged order must still yield a readable frame: {after_two}"
    );
    }

    #[test]
    fn agy_r4_three_consecutive_same_source_order_heartbeats_keep_valid_frame() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("events");
        let born = 1_700_000_000_000_000u64;
        let pid = 5201;
        let listener_pid = 5301;
        let offset = Cell::new(5_000_000); // fixed origin raw_order across all three heartbeats
        let slot_path = dir.join(view::view_slot(pid, born).unwrap());

        for (i, state) in ["idle", "working", "reviewing"].into_iter().enumerate() {
            let raw = format!(r#"{{"conversation_id":"conv-same-order","agent_state":"{state}"}}"#);
            let sl = parse_statusline_stdin(&raw);
            assert!(sl.is_some(), "valid statusline {state} must parse");
            let ts = view::seconds(born + offset.get()) as i64 + 10 + i as i64;
            view::observe_with_stage_for_test(
                &dir,
                &raw,
                sl.as_ref(),
                ts,
                listener_pid,
                chain_lookup(pid, born, listener_pid, &offset),
            );

            assert_eq!(
                view::read_window_stage(&dir, pid, born).as_deref(),
                Some("published"),
                "heartbeat #{i} ({state}) with unchanged source order must report published"
            );
            let read_back = view::read(&slot_path).unwrap_or_else(|| {
                panic!("heartbeat #{i} ({state}) slot must be readable via view::read")
            });
            assert!(
                read_back["frame"].is_object(),
                "heartbeat #{i} ({state}) must not turn slot frame into null: {read_back}"
            );
            assert_eq!(
                read_back["frame"]["conversationId"].as_str(),
                Some("conv-same-order"),
                "heartbeat #{i} must keep the conversation binding"
            );
        }
    }

    #[test]
    fn agy_r4_concurrent_same_source_order_publishers_keep_valid_frame() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("events");
        let born = 1_700_000_000_000_000u64;
        let pid = 6201;
        let listener_pid = 6301;
        let fixed_offset = 5_000_000u64; // both helpers report identical listener born (raw_order)
        let order = born + fixed_offset;
        let slot_path = dir.join(view::view_slot(pid, born).unwrap());

        for round in 0..5 {
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            let handles: Vec<_> = ["idle", "working"]
                .into_iter()
                .map(|state| {
                    let dir = dir.clone();
                    let barrier = barrier.clone();
                    std::thread::spawn(move || {
                        let raw =
                            format!(r#"{{"conversation_id":"conv-race","agent_state":"{state}"}}"#);
                        let sl = parse_statusline_stdin(&raw);
                        let lookup = move |p: u32| match p {
                            x if x == listener_pid => {
                                Some(Process::fixture(listener_pid, order, "listener", pid))
                            }
                            x if x == pid => Some(Process::fixture(pid, born, "agy", 1)),
                            _ => None,
                        };
                        barrier.wait();
                        view::observe_with_stage_for_test(
                            &dir,
                            &raw,
                            sl.as_ref(),
                            1_700_000_300,
                            listener_pid,
                            lookup,
                        );
                    })
                })
                .collect();
            for h in handles {
                h.join().expect("publisher thread must not panic");
            }

            assert_eq!(
                view::read_window_stage(&dir, pid, born).as_deref(),
                Some("published"),
                "round {round}: concurrent same-order publishers must leave published stage"
            );
            let read_back = view::read(&slot_path).unwrap_or_else(|| {
                panic!("round {round}: slot must remain readable and unblocked")
            });
            assert!(
            read_back["frame"].is_object(),
            "round {round}: later same-order publisher must not overwrite valid frame with null: {read_back}"
        );
            assert_eq!(
                read_back["frame"]["conversationId"].as_str(),
                Some("conv-race"),
                "round {round}: frame conversationId must stay intact"
            );
        }
    }

    #[test]
    fn agy_r4_existing_valid_slot_recovers_after_lock_timeout_blocked() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("events");
        let born = 1_700_000_000_000_000u64;
        let pid = 7201;
        let listener_pid = 7301;
        fs::create_dir_all(&dir).unwrap();

        let offset = Cell::new(5_000_000);
        let valid_a = r#"{"conversation_id":"conv-recover","agent_state":"idle"}"#;
        let sl_a = parse_statusline_stdin(valid_a);
        let ts1 = view::seconds(born + offset.get()) as i64 + 10;
        view::observe_with_stage_for_test(
            &dir,
            valid_a,
            sl_a.as_ref(),
            ts1,
            listener_pid,
            chain_lookup(pid, born, listener_pid, &offset),
        );
        let slot_path = dir.join(view::view_slot(pid, born).unwrap());
        let first = view::read(&slot_path).expect("initial valid slot must be readable");
        assert!(
            first["frame"].is_object(),
            "initial publish must write a non-null frame: {first}"
        );

        // Hold the window lock to force the second publish to time out and create .blocked.
        let lock_path = slot_path.with_extension("lock");
        let lock_file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .expect("open lock file");
        fs2::FileExt::lock_exclusive(&lock_file).expect("acquire exclusive lock");

        let raw_b = r#"{"conversation_id":"conv-recover","agent_state":"working"}"#;
        let sl_b = parse_statusline_stdin(raw_b);
        offset.set(6_000_000);
        let ts2 = view::seconds(born + offset.get()) as i64 + 10;
        view::observe_with_stage_for_test(
            &dir,
            raw_b,
            sl_b.as_ref(),
            ts2,
            listener_pid,
            chain_lookup(pid, born, listener_pid, &offset),
        );
        assert_eq!(
            view::read_window_stage(&dir, pid, born).as_deref(),
            Some("publish_lock_timeout"),
            "second publish under held lock must report publish_lock_timeout"
        );
        assert!(
            slot_path.with_extension("blocked").exists(),
            "lock timeout must leave a .blocked marker"
        );
        assert!(
            view::read(&slot_path).is_none(),
            ".blocked marker must make view::read return None while locked"
        );

        drop(lock_file);
        offset.set(7_000_000);
        let raw_c = r#"{"conversation_id":"conv-recover","agent_state":"idle"}"#;
        let sl_c = parse_statusline_stdin(raw_c);
        let ts3 = view::seconds(born + offset.get()) as i64 + 10;
        view::observe_with_stage_for_test(
            &dir,
            raw_c,
            sl_c.as_ref(),
            ts3,
            listener_pid,
            chain_lookup(pid, born, listener_pid, &offset),
        );

        assert_eq!(
            view::read_window_stage(&dir, pid, born).as_deref(),
            Some("published"),
            "third valid publish after releasing lock must report published"
        );
        assert!(
            !slot_path.with_extension("blocked").exists(),
            "successful valid publish must remove the stale .blocked marker"
        );
        let recovered = view::read(&slot_path)
            .expect("view::read must return the recovered slot after lock release");
        assert!(
            recovered["frame"].is_object(),
            "recovered slot must contain a non-null frame: {recovered}"
        );
        assert_eq!(
            recovered["frame"]["conversationId"].as_str(),
            Some("conv-recover"),
            "recovered frame must carry the correct conversationId"
        );
    }
}
