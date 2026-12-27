//! 对应官方共享 CLI 的 daemon/cli-server.lock。只检查打开者和文件身份，
//! 不读取锁内容或相邻的发现文件，不尝试取锁、释放锁或重启服务。
use super::{ConfigRoot, Peer, ProcessKey, ProgramStamp};
use crate::monitor::{hook_listener::view, jsonl::open_nofollow_under};
use crate::services::antigravity_quota::program_stamp;
use std::path::{Path, PathBuf};

fn snapshot(root: &ConfigRoot) -> Option<(PathBuf, ProgramStamp)> {
    if !root.is_current() {
        return None;
    }
    let dir = root.config_dir()?;
    let path = dir.join("daemon/cli-server.lock");
    let file = open_nofollow_under(&dir, &path).ok()?;
    let stamp = program_stamp(&file).ok()?;
    (root.matches_dir(&dir) && path.canonicalize().ok()? == path).then_some((path, stamp))
}

#[cfg(target_os = "macos")]
pub(super) type ExecutionPair =
    [crate::services::dsh_control::process_environment::NativeGeneration; 2];

/// 仅调用内核进程身份查询，不取环境。pid_version 变化表示同一 PID 已 exec 新映像。
#[cfg(target_os = "macos")]
pub(super) fn execution_pair(window: u32, service: u32) -> Option<ExecutionPair> {
    use crate::services::dsh_control::process_environment::{
        MacOsProcessEnvironmentReader, ProcessEnvironmentReader,
    };
    let reader = MacOsProcessEnvironmentReader::default();
    let generation = |pid| reader.identity_now(pid).ok()??.native_generation;
    Some([generation(window)?, generation(service)?])
}

fn live(key: &ProcessKey) -> bool {
    #[cfg(target_os = "macos")]
    let born = view::process(key.pid).map(|p| p.born);
    #[cfg(windows)]
    let born = view::pin_process(key.pid).and_then(|handle| view::process_birth(&handle, key.pid));
    key.born != 0 && born == Some(key.born)
}

pub(super) async fn observe(root: &ConfigRoot, service: &ProcessKey) -> Option<ProgramStamp> {
    let before = snapshot(root)?;
    if !live(service) {
        return None;
    }
    #[cfg(target_os = "macos")]
    if !holder(&before.0, service).await {
        return None;
    }
    (snapshot(root)? == before && live(service)).then_some(before.1)
}

pub(super) fn current(peer: &Peer) -> bool {
    let Some(root) = &peer.binding.config_identity else {
        return false;
    };
    if !snapshot(root).is_some_and(|(_, stamp)| Some(stamp) == peer.binding.service_lock) {
        return false;
    }
    // 复用门外已验签、已核实映射的文件身份。这里不再调 lsof、RM 或枚举进程。
    if !crate::services::antigravity_quota::VerifiedCli::pin(peer.binding.mapped_path.clone())
        .is_ok_and(|image| image.stamp == peer.binding.mapped)
    {
        return false;
    }
    #[cfg(target_os = "macos")]
    if peer.binding.exec.is_none()
        || execution_pair(peer.view.pid, peer.service.pid) != peer.binding.exec
        || super::macos::workspace(peer.view.pid, &peer.cwd).is_none()
    {
        return false;
    }
    live(&peer.view) && live(&peer.service)
}

pub(super) fn verify_write(peer: &Peer) -> bool {
    if !current(peer) {
        return false;
    }
    #[cfg(windows)]
    {
        let Some(root) = &peer.binding.config_identity else {
            return false;
        };
        let Some((path, stamp)) = snapshot(root) else {
            return false;
        };
        if peer.binding.service_lock != Some(stamp) || !holder(&path, &peer.service) {
            return false;
        }
    }
    current(peer)
}

#[cfg(target_os = "macos")]
async fn holder(path: &Path, service: &ProcessKey) -> bool {
    // lsof 的路径条件按文件对象匹配。只请求进程号、数值描述符和 inode。
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = path.symlink_metadata() else {
        return false;
    };
    let mut cmd = tokio::process::Command::new("/usr/sbin/lsof");
    cmd.args(["-nP", "-a", "-p", &service.pid.to_string(), "-Fpfi"])
        .arg(path);
    let Some(raw) = super::output(cmd).await else {
        return false;
    };
    let mut lines = raw.lines();
    if lines.next() != Some(format!("p{}", service.pid).as_str()) {
        return false;
    }
    let mut descriptor = false;
    let mut matched = false;
    for line in lines {
        if let Some(fd) = line.strip_prefix('f') {
            descriptor = fd.parse::<u32>().is_ok();
        } else if let Some(inode) = line.strip_prefix('i') {
            if !descriptor || inode.parse::<u64>().ok() != Some(meta.ino()) {
                return false;
            }
            matched = true;
            descriptor = false;
        } else {
            return false;
        }
    }
    matched
}

#[cfg(windows)]
fn holder(path: &Path, service: &ProcessKey) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        core::{PCWSTR, PWSTR},
        Win32::{
            Foundation::ERROR_SUCCESS,
            System::RestartManager::{
                RmEndSession, RmGetList, RmRegisterResources, RmStartSession, CCH_RM_SESSION_KEY,
                RM_PROCESS_INFO,
            },
        },
    };
    struct Session(u32);
    impl Drop for Session {
        fn drop(&mut self) {
            // SAFETY: 只结束本次成功创建的资源查询会话，不操纵被查询进程。
            unsafe {
                let _ = RmEndSession(self.0);
            }
        }
    }
    let mut handle = 0;
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut info = [RM_PROCESS_INFO::default(); 8];
    let mut needed = 0;
    let mut count = info.len() as u32;
    let mut reasons = 0;
    // SAFETY: 路径和会话键以 NUL 结尾且在调用期间有效；计数受固定缓冲区限制。
    // 没有使用者、集合过大或同时存在其他使用者均无法证明唯一归属。
    unsafe {
        if RmStartSession(&mut handle, None, PWSTR(key.as_mut_ptr())) != ERROR_SUCCESS {
            return false;
        }
        let session = Session(handle);
        if RmRegisterResources(session.0, Some(&[PCWSTR(name.as_ptr())]), None, None)
            != ERROR_SUCCESS
            || RmGetList(
                session.0,
                &mut needed,
                &mut count,
                Some(info.as_mut_ptr()),
                &mut reasons,
            ) != ERROR_SUCCESS
            || count != 1
        {
            return false;
        }
    }
    let process = info[0].Process;
    let t = process.ProcessStartTime;
    process.dwProcessId == service.pid
        && (u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)) == service.born
}
