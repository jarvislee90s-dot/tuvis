//! Windows 历史恢复专用只读服务核验。

use std::path::Path;

use sha2::{Digest, Sha256};

use super::client::NativeClient;
use super::discovery::{bind_session, discover, production_input};
use super::types::{codes, NativeError, ServiceDescriptor};
use super::windows_target::{
    established_service_peer_detailed, process_creation, PeerSelectionOutcome, VerifiedPeer,
};
use crate::session::Session;

const BUILD_SHA256: &str = "fe1f4ea81aae4936aa0c0a8f83c921fe8284aedc50ab23e64c987e2c65b00f1a";

fn unverified() -> NativeError {
    NativeError::new(
        codes::OC_RUNTIME_UNVERIFIED,
        "history restore service could not be verified",
    )
}

pub(crate) fn current_service() -> Result<ServiceDescriptor, NativeError> {
    discover(
        &production_input(),
        &|path| std::fs::read(path).map_err(|_| unverified()),
        &crate::monitor::opencode_observation::production_process_fact,
    )
}

fn same_service(a: &ServiceDescriptor, b: &ServiceDescriptor) -> bool {
    a.runtime == b.runtime
        && a.endpoint == b.endpoint
        && a.version == b.version
        && a.password == b.password
}

/// 历史恢复起窗形态决策（与新建共用同一唯一性门 `production_sole_service_is`）：
/// - 服务唯一性成立（本机服务进程计数恰好包含已登记 PID）⇒ 裸
///   `--session <原 SID>`：TUI 自行读取同一份托管服务登记
///   （`$XDG_STATE_HOME/opencode/service.json`）连接唯一已登记服务，无需知道
///   随机端口，也不接收 `--server`；
/// - 服务未能证明唯一（多服务/零进程/漏读）但登记服务已严格验证 ⇒ 保留既有显式
///   只读 argv `--server <登记端点> --session <原 SID>`，仍只起一窗，不因歧义
///   改走其它形态。
///
/// 本函数只做形态选择，不重复验证：唯一性结论由调用方经新建同一门取得，服务身份
/// 来自 `verify_registered_history`。
pub(crate) fn decide_history_launch(
    session_id: &str,
    endpoint: &str,
    service_conflict: bool,
) -> Vec<String> {
    if service_conflict {
        vec![
            "--server".to_string(),
            endpoint.to_string(),
            "--session".to_string(),
            session_id.to_string(),
        ]
    } else {
        vec!["--session".to_string(), session_id.to_string()]
    }
}

/// 起窗出手前复核：本次读取到的登记代际必须与核对时刻锚定的代际逐字一致。
pub(crate) fn same_verified_generation(verified: u64, expected: u64) -> Result<(), NativeError> {
    if verified == expected {
        Ok(())
    } else {
        Err(unverified())
    }
}

/// 观察与基线使用效果特征 = 实际 argv 直拼形态（与起窗参数同源，两种形态同核）。
pub(crate) fn history_effect(binary: &Path, args: &[String]) -> String {
    format!("{} {}", binary.display(), args.join(" "))
}

pub(crate) fn verify_build_file(path: &Path) -> Result<(), NativeError> {
    let mut file = std::fs::File::open(path).map_err(|_| unverified())?;
    verify_build_handle(&mut file)
}

/// 已验映像及其最终路径；持有映像和各级目录句柄直到进程启动完成。
pub(crate) struct VerifiedBuild {
    pub path: std::path::PathBuf,
    _file: std::fs::File,
    _directories: Vec<std::fs::File>,
}

pub(crate) fn hold_verified_build(path: &Path) -> Result<VerifiedBuild, NativeError> {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use std::path::{Component, Prefix};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFinalPathNameByHandleW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_NAME_NORMALIZED,
    };
    const FILE_SHARE_READ: u32 = 1;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    let candidate = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .map_err(|_| unverified())?;
    let mut buffer = vec![0u16; 32768];
    // SAFETY: candidate 持有有效句柄，buffer 在调用期间可写；零标志默认使用 DOS 卷名。
    let length = unsafe {
        GetFinalPathNameByHandleW(
            HANDLE(candidate.as_raw_handle()),
            &mut buffer,
            FILE_NAME_NORMALIZED,
        )
    } as usize;
    if length == 0 || length >= buffer.len() {
        return Err(unverified());
    }
    let final_name = std::path::PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length]));
    let mut components = final_name.components();
    let drive = match components.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::VerbatimDisk(drive) => drive,
            _ => return Err(unverified()),
        },
        _ => return Err(unverified()),
    };
    let rest = components.as_path().to_str().ok_or_else(unverified)?;
    let final_path = std::path::PathBuf::from(format!("{}:{rest}", char::from(drive)));
    if !final_path.is_absolute() {
        return Err(unverified());
    }
    let mut parents: Vec<_> = final_path.ancestors().skip(1).collect();
    parents.reverse();
    let mut directories = Vec::with_capacity(parents.len());
    for parent in parents {
        let directory = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(parent)
            .map_err(|_| unverified())?;
        let metadata = directory.metadata().map_err(|_| unverified())?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(unverified());
        }
        directories.push(directory);
    }
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(&final_path)
        .map_err(|_| unverified())?;
    if file.metadata().map_err(|_| unverified())?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT
        != 0
    {
        return Err(unverified());
    }
    verify_build_handle(&mut file)?;
    Ok(VerifiedBuild {
        path: final_path,
        _file: file,
        _directories: directories,
    })
}

fn verify_build_handle(file: &mut std::fs::File) -> Result<(), NativeError> {
    let mut hash = Sha256::new();
    use std::io::Read;
    let mut buffer = [0u8; 8192];
    loop {
        let count = file.read(&mut buffer).map_err(|_| unverified())?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    let digest: String = hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if digest != BUILD_SHA256 {
        return Err(unverified());
    }
    Ok(())
}

fn verify_service_build(descriptor: &ServiceDescriptor, creation: u64) -> Result<(), NativeError> {
    if descriptor.version != "2.4.3" || process_creation(descriptor.runtime.pid) != Some(creation) {
        return Err(unverified());
    }
    let image = crate::window::launch_track::process_image(descriptor.runtime.pid)
        .ok_or_else(unverified)?;
    verify_build_file(Path::new(&image))?;
    if process_creation(descriptor.runtime.pid) != Some(creation) {
        return Err(unverified());
    }
    Ok(())
}

/// 在与登记进程双向 TCP 归属绑定的连接上只读原会话。
pub(crate) async fn verify_registered_history(
    session: &Session,
    descriptor: &ServiceDescriptor,
) -> Result<u64, NativeError> {
    let before = current_service()?;
    if !same_service(&before, descriptor) {
        return Err(unverified());
    }
    let creation = process_creation(descriptor.runtime.pid).ok_or_else(unverified)?;
    verify_service_build(descriptor, creation)?;
    let host = descriptor.endpoint.host_str().ok_or_else(unverified)?;
    let ip = if host.eq_ignore_ascii_case("localhost") {
        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
    } else {
        host.trim_matches(['[', ']'])
            .parse()
            .map_err(|_| unverified())?
    };
    let address = std::net::SocketAddr::new(ip, descriptor.endpoint.port().ok_or_else(unverified)?);
    let peer = VerifiedPeer {
        address,
        pid: descriptor.runtime.pid,
        creation,
    };
    let client = NativeClient::new_windows_at(descriptor.clone(), peer)?;
    let info = client.read_json("/api/info", &[]).await?;
    let path = format!("/api/session/{}", super::projection::segment(&session.id)?);
    let native = client.read_json(&path, &[]).await?;
    bind_session(session, descriptor, &info, &native)?;
    let after = current_service()?;
    if !same_service(&after, descriptor)
        || process_creation(descriptor.runtime.pid) != Some(creation)
    {
        return Err(unverified());
    }
    Ok(creation)
}

/// 核对目标 TUI 与登记服务的内核双向 TCP 元组。
pub(crate) fn history_window_peer(
    pid: u32,
    descriptor: &ServiceDescriptor,
    service_creation: u64,
) -> bool {
    let registered_peer = descriptor.endpoint.host_str().and_then(|host| {
        let ip = if host.eq_ignore_ascii_case("localhost") {
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
        } else {
            host.trim_matches(['[', ']']).parse().ok()?
        };
        let port = descriptor.endpoint.port()?;
        Some((std::net::SocketAddr::new(ip, port), descriptor.runtime.pid))
    });
    let PeerSelectionOutcome::Unique { peer: selected, .. } =
        established_service_peer_detailed(pid, registered_peer, None)
    else {
        return false;
    };
    let (address, owner) = (selected.endpoint, selected.pid);
    let host_matches = descriptor.endpoint.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost") && address.ip().is_loopback()
            || host.trim_matches(['[', ']']).parse::<std::net::IpAddr>() == Ok(address.ip())
    });
    owner == descriptor.runtime.pid
        && host_matches
        && descriptor.endpoint.port() == Some(address.port())
        && process_creation(owner) == Some(service_creation)
        && current_service().is_ok_and(|current| same_service(&current, descriptor))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 裸形态：托管服务唯一时起窗参数只有 `--session <原 SID>`，绝不带
    /// `--server`（spec 2026-12-09「历史恢复」：不得修改显式形态的写准入，也不得
    /// 新增恢复专用投递通道；裸形态由 TUI 自行读取同一份托管服务登记选服）。
    #[test]
    fn bare_history_args_carry_session_and_never_server() {
        let args = decide_history_launch("ses_bare_1", "http://127.0.0.1:28894", false);
        assert_eq!(
            args,
            vec!["--session".to_string(), "ses_bare_1".to_string()]
        );
        assert!(
            !args.iter().any(|arg| arg == "--server"),
            "唯一托管服务时 argv 不得携带 --server：{args:?}"
        );
    }

    /// 服务未能证明唯一（多服务/零进程/漏读）但登记服务已严格验证 ⇒ 保留既有
    /// 显式只读 argv，仍只起一窗；唯一性只在形态选择处消费，不在其它地方另造
    /// 第二份验证。
    #[test]
    fn ambiguous_managed_keeps_explicit_readonly_args() {
        let args = decide_history_launch("ses_bare_2", "http://127.0.0.1:28894", true);
        assert_eq!(
            args,
            vec![
                "--server".to_string(),
                "http://127.0.0.1:28894".to_string(),
                "--session".to_string(),
                "ses_bare_2".to_string(),
            ],
            "歧义时保留既有显式只读形态"
        );
    }

    /// 出手前代际复核：核对时刻锚定的创建代际与当前登记服务不等即拒绝（裸形态
    /// 依赖登记文件自选服务，换代后旧锚不得继续出手）。
    #[test]
    fn history_launch_requires_same_verified_generation() {
        assert!(same_verified_generation(42, 42).is_ok());
        let mismatch = same_verified_generation(43, 42).expect_err("换代必须拒绝");
        assert_eq!(mismatch.code, codes::OC_RUNTIME_UNVERIFIED);
    }

    /// 效果特征与起窗 argv 同源（两种形态同核）：观察/基线按实际命令行特征匹配，
    /// 不得与起窗参数分叉（分叉即死窗假阴性或误判为未交付）。
    #[test]
    fn history_effect_matches_selected_argv_form() {
        let bare = decide_history_launch("ses_bare_3", "http://127.0.0.1:28894", false);
        let bare_effect = history_effect(Path::new(r"C:\tools\opencode.exe"), &bare);
        assert!(
            !bare_effect.contains("--server"),
            "裸形态效果特征不得含 --server：{bare_effect}"
        );
        assert!(bare_effect.ends_with("--session ses_bare_3"));
        assert!(bare_effect.starts_with(r"C:\tools\opencode.exe"));

        let explicit = decide_history_launch("ses_bare_3", "http://127.0.0.1:28894", true);
        let explicit_effect = history_effect(Path::new(r"C:\tools\opencode.exe"), &explicit);
        assert!(
            explicit_effect.contains("--server http://127.0.0.1:28894"),
            "显式形态效果特征必须与 argv 同源：{explicit_effect}"
        );
    }
}
