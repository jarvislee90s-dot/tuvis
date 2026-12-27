//! 只使用用户通过桌面选择器指定的单个文件。仅检查配置来源，不读取插件清单内容。
use super::{quota, Result};
use crate::monitor::hook_listener::view;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

const FILE: &str = "approval_file";
const EXTRA: &str = "approval_plugins";

#[derive(PartialEq, Eq)]
pub(super) struct Frozen {
    file: quota::ProgramStamp,
    directories: Vec<(PathBuf, Directory)>,
    content: [u8; 32],
}

#[cfg(unix)]
type Directory = (u64, u64, std::time::SystemTime);
#[cfg(windows)]
type Directory = crate::monitor::hook_listener::cli_root::DirectoryId;

fn directory(path: &Path) -> Result<Directory> {
    view::check_dir(path, false).map_err(|_| EXTRA)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = path.symlink_metadata().map_err(|_| EXTRA)?;
        Ok((m.dev(), m.ino(), m.created().map_err(|_| EXTRA)?))
    }
    #[cfg(windows)]
    {
        crate::monitor::hook_listener::cli_root::workspace_id(path).ok_or(EXTRA)
    }
}

fn present(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Ok(m) if !m.is_symlink() => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if m.file_attributes() & 0x400 != 0 {
                    return Err(EXTRA);
                }
            }
            Ok(true)
        }
        _ => Err(EXTRA),
    }
}

pub(super) fn single(path: &Path) -> Result<fs::File> {
    let file = view::open_regular(path, false).map_err(|_| FILE)?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: file 在调用期间存活，info 是已分配的输出结构。
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
            .map_err(|_| FILE)?;
        if info.nNumberOfLinks != 1 {
            return Err(FILE);
        }
    }
    Ok(file)
}

pub(super) fn check_global(home: &Path) -> Result<()> {
    for dir in [home, &home.join(".gemini"), &home.join(".gemini/config")] {
        directory(dir)?;
    }
    Ok(())
}

fn scan(home: &Path, file: &Path) -> Result<Vec<(PathBuf, Directory)>> {
    let workspace = file.parent().ok_or(FILE)?;
    let name = file.file_name().and_then(|n| n.to_str()).ok_or(FILE)?;
    if !file.is_absolute()
        || workspace.parent().is_none()
        || name.starts_with('.')
        || name.len() > 128
        || !matches!(
            file.extension().and_then(|e| e.to_str()),
            Some("txt" | "md")
        )
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._- ".contains(&b))
        || file.to_str().is_none_or(|s| {
            s.chars().any(char::is_control) || s.split(['/', '\\']).any(|c| matches!(c, "." | ".."))
        })
    {
        return Err(FILE);
    }
    check_global(home)?;
    let mut directories = vec![];
    for parent in workspace.ancestors().collect::<Vec<_>>().into_iter().rev() {
        directories.push((parent.to_owned(), directory(parent)?));
    }
    if !canonical(file)? {
        return Err(FILE);
    }
    let mut check = |path: PathBuf, global: bool| -> Result<()> {
        if !present(&path)? {
            return Ok(());
        }
        directories.push((path.clone(), directory(&path)?));
        if (!global && present(&path.join("hooks.json"))?) || present(&path.join("plugins.json"))? {
            return Err(EXTRA);
        }
        let plugins = path.join("plugins");
        if present(&plugins)? {
            directories.push((plugins.clone(), directory(&plugins)?));
            if plugins.read_dir().map_err(|_| EXTRA)?.next().is_some() {
                return Err(EXTRA);
            }
        }
        Ok(())
    };
    check(home.join(".gemini/config"), true)?;
    for parent in workspace.ancestors() {
        for dir in [".agents", ".agent", "_agents", "_agent"] {
            check(parent.join(dir), false)?;
        }
        let redirect = parent.join(".gemini");
        if present(&redirect)? {
            directory(&redirect)?;
            if present(&redirect.join("config.json"))? {
                return Err(EXTRA);
            }
        }
        if present(&parent.join(".git"))? || present(&parent.join(".jj"))? {
            break;
        }
    }
    Ok(directories)
}

pub(super) fn current(home: &Path, file: &Path, expected: &Frozen) -> Result<()> {
    if scan(home, file)? != expected.directories
        || quota::program_stamp(&single(file)?)? != expected.file
    {
        return Err(FILE);
    }
    Ok(())
}

pub(super) fn freeze(home: &Path, file: &Path) -> Result<Frozen> {
    let directories = scan(home, file)?;
    let handle = single(file)?;
    let stamp = quota::program_stamp(&handle).map_err(|_| FILE)?;
    let data = view::read_handle(handle, 4 * 1024 * 1024).map_err(|_| FILE)?;
    if data.contains(&0)
        || std::str::from_utf8(&data).is_err()
        || quota::program_stamp(&single(file)?) != Ok(stamp)
        || directories
            .iter()
            .any(|(path, id)| directory(path).as_ref() != Ok(id))
    {
        return Err(FILE);
    }
    Ok(Frozen {
        file: stamp,
        content: Sha256::digest(&data).into(),
        directories,
    })
}

fn canonical(path: &Path) -> Result<bool> {
    let actual = path.canonicalize().map_err(|_| FILE)?;
    #[cfg(windows)]
    {
        let clean = |p: &Path| {
            p.to_str()
                .map(|s| s.strip_prefix(r"\\?\").unwrap_or(s).to_owned())
        };
        return Ok(clean(&actual) == clean(path));
    }
    #[cfg(unix)]
    Ok(actual.as_os_str() == path.as_os_str())
}

pub(super) fn helper() -> Result<(PathBuf, quota::ProgramStamp)> {
    let exe = std::env::current_exe().map_err(|_| FILE)?;
    let parent = exe.parent().ok_or(FILE)?.canonicalize().map_err(|_| FILE)?;
    let path = parent.join(format!(
        "tuvis-agy-approval{}",
        std::env::consts::EXE_SUFFIX
    ));
    let handle = single(&path)?;
    if !canonical(&path)? {
        return Err(FILE);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = handle.metadata().map_err(|_| FILE)?;
        // SAFETY: 无参数，只查询本进程的有效用户。
        if m.mode() & 0o111 == 0 || m.mode() & 0o022 != 0 || m.uid() != unsafe { libc::geteuid() } {
            return Err(FILE);
        }
    }
    Ok((path, quota::program_stamp(&handle).map_err(|_| FILE)?))
}
