//! 桥与 OpenCode MCP 共用的配置事务。其他 CLI 不走这条路径。

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak};

type PathLock = Mutex<()>;
static CONFIG_LOCKS: LazyLock<Mutex<HashMap<PathBuf, Weak<PathLock>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn resolve_target(path: &Path) -> io::Result<PathBuf> {
    match fs::canonicalize(path) {
        Ok(target) => Ok(target),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // 悬空链接不是缺失文件，不得把链接本身替换成普通文件。
            match fs::symlink_metadata(path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
                Ok(_) => return Err(error),
            }
            let Some((parent, name)) = path.parent().zip(path.file_name()) else {
                return Err(error);
            };
            let parent = if parent.as_os_str().is_empty() {
                Path::new(".")
            } else {
                parent
            };
            Ok(resolve_target(parent)?.join(name))
        }
        Err(error) => Err(error),
    }
}

fn read_snapshot(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn conflict(path: &Path) -> String {
    format!(
        "OPENCODE_CONFIG_CONFLICT: 配置已在编辑期间变更 {}",
        path.display()
    )
}

pub(in crate::services) fn edit_config(
    requested: &Path,
    edit: impl FnOnce(&str, Option<&[u8]>) -> Result<String, String>,
) -> Result<(), String> {
    let target = resolve_target(requested)
        .map_err(|e| format!("resolve OpenCode config {}: {e}", requested.display()))?;
    let lock = {
        let mut locks = CONFIG_LOCKS
            .lock()
            .map_err(|_| "OpenCode config lock map poisoned")?;
        locks.retain(|_, lock| lock.strong_count() != 0);
        if let Some(lock) = locks.get(&target).and_then(Weak::upgrade) {
            lock
        } else {
            let lock = Arc::new(Mutex::new(()));
            locks.insert(target.clone(), Arc::downgrade(&lock));
            lock
        }
    };
    let _guard = lock.lock().map_err(|_| "OpenCode config lock poisoned")?;
    let check_target = || {
        if resolve_target(requested)
            .as_ref()
            .is_ok_and(|path| path == &target)
        {
            Ok(())
        } else {
            Err(conflict(requested))
        }
    };
    check_target()?;
    let original = read_snapshot(&target).map_err(|e| format!("read OpenCode config: {e}"))?;
    let original_text = std::str::from_utf8(original.as_deref().unwrap_or_default())
        .map_err(|e| format!("decode OpenCode config: {e}"))?;
    let content = if original_text.trim().is_empty() {
        "{}"
    } else {
        original_text
    };
    let next = edit(content, original.as_deref())?;
    if next == content {
        return Ok(());
    }

    let parent = target.parent().ok_or("OpenCode config has no parent")?;
    fs::create_dir_all(parent).map_err(|e| format!("create OpenCode config directory: {e}"))?;
    let temp = stage_config(parent, &target, original.is_some(), next.as_bytes())?;
    #[cfg(windows)]
    let recovery = original
        .is_some()
        .then(|| RecoveryDir::create(parent))
        .transpose()?;
    #[cfg(all(test, windows))]
    super::tests::before_config_publish();
    // 本进程写者受同一把锁约束。外部编辑器不参与锁：按原始字节（含缺失状态）
    // 复核并拒绝冲突，不把刚读出的新版本合并或覆盖。复核和 OS 调用间不是 CAS。
    check_target()?;
    if read_snapshot(&target)
        .as_ref()
        .map_err(|_| conflict(&target))?
        != &original
    {
        return Err(conflict(&target));
    }

    #[cfg(windows)]
    if let Some(recovery) = recovery {
        replace_config_file(&target, &temp.0, &recovery)
    } else {
        move_file_new(&temp.0, &target).map_err(|e| {
            if target.exists() {
                conflict(&target)
            } else {
                format!("publish OpenCode config: {e}")
            }
        })
    }
    #[cfg(not(windows))]
    if original.is_some() {
        fs::rename(&temp.0, &target).map_err(|e| format!("replace OpenCode config: {e}"))
    } else {
        // hard_link 不覆盖已有名字，避免复核之后外部刚创建的文件被覆盖。
        fs::hard_link(&temp.0, &target).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                conflict(&target)
            } else {
                format!("publish OpenCode config: {e}")
            }
        })
    }
}

fn unique_path(parent: &Path, suffix: &str) -> PathBuf {
    let random: u128 = rand::random();
    parent.join(format!(".tuvis-opencode-{random:032x}.{suffix}"))
}

struct TemporaryFile(PathBuf);

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_file(&self.0) {
            if error.kind() != io::ErrorKind::NotFound {
                log::warn!(
                    "Cannot clean OpenCode config temp {}: {error}",
                    self.0.display()
                );
            }
        }
    }
}

fn open_private_new(path: &Path) -> Result<File, String> {
    #[cfg(windows)]
    {
        use crate::services::dsh_control::windows_security::create_private_file_handle;
        create_private_file_handle(path).map_err(|e| e.to_string())
    }
    #[cfg(not(windows))]
    {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(path).map_err(|e| e.to_string())
    }
}

fn write_and_sync(file: &mut File, bytes: &[u8]) -> Result<(), String> {
    file.write_all(bytes)
        .map_err(|e| format!("write OpenCode config: {e}"))?;
    file.sync_all()
        .map_err(|e| format!("sync OpenCode config: {e}"))
}

fn stage_config(
    parent: &Path,
    target: &Path,
    exists: bool,
    bytes: &[u8],
) -> Result<TemporaryFile, String> {
    let path = unique_path(parent, "tmp");
    let file = open_private_new(&path)?;
    // 先获得独占创建的所有权，才允许 Drop 清理。file 必须在清理前关闭。
    let temp = TemporaryFile(path);
    let mut file = file;
    verify_new_private_file(&file)?;
    #[cfg(all(test, windows))]
    super::tests::before_temp_write(&file);
    write_and_sync(&mut file, bytes)?;
    #[cfg(unix)]
    if exists {
        let mode = fs::metadata(target)
            .map_err(|e| format!("stat OpenCode config: {e}"))?
            .permissions();
        file.set_permissions(mode)
            .map_err(|e| format!("set OpenCode config permissions: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("sync OpenCode config permissions: {e}"))?;
    }
    #[cfg(not(unix))]
    let _ = (target, exists);
    Ok(temp)
}

fn verify_new_private_file(file: &File) -> Result<(), String> {
    #[cfg(windows)]
    {
        use crate::services::dsh_control::windows_security::verify_private_file_handle;
        verify_private_file_handle(file).map_err(|e| format!("verify private OpenCode file: {e}"))
    }
    #[cfg(not(windows))]
    {
        let _ = file;
        Ok(())
    }
}

/// 测试缝：首份备份「已完整写入临时件、尚未发布」时的注入点。
/// 生产恒 `None`；夹具用它证明发布前失败不会留下最终 `.bak`。
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
type BackupStagedHook = Box<dyn FnOnce() -> Result<(), String> + Send>;
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
pub(super) static BACKUP_STAGED_HOOK: std::sync::Mutex<Option<BackupStagedHook>> =
    std::sync::Mutex::new(None);

#[cfg(any(test, feature = "opencode-coordinator-tests"))]
fn run_backup_staged_hook() -> Result<(), String> {
    let hook = BACKUP_STAGED_HOOK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    match hook {
        Some(hook) => hook(),
        None => Ok(()),
    }
}

#[cfg(not(any(test, feature = "opencode-coordinator-tests")))]
fn run_backup_staged_hook() -> Result<(), String> {
    Ok(())
}

pub(super) fn keep_first_backup(path: &Path, bytes: &[u8]) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.is_file() {
                return Err("OPENCODE_BRIDGE_CONFIG_BACKUP_NOT_PRIVATE: 备份不是普通文件".into());
            }
            #[cfg(windows)]
            {
                use crate::services::dsh_control::windows_security::{
                    reject_reparse, verify_private,
                };
                reject_reparse(path)
                    .and_then(|()| verify_private(path))
                    .map_err(|e| format!("OPENCODE_BRIDGE_CONFIG_BACKUP_NOT_PRIVATE: 无法验证配置备份的访问权限：{e}"))?;
            }
            return Ok(());
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("stat OpenCode config backup: {e}")),
    }
    // **首份长期备份必须无覆盖发布**：先在同目录建受保护的唯一临时件，完整写入
    // 并刷盘，再以无覆盖移动发布到最终 `.bak`。直接写最终名字的话，中途失败或
    // 进程崩溃会在 `.bak` 留下半份成品，而重试又会因名字已存在而放弃。
    let temp = unique_path(path.parent().unwrap_or_else(|| Path::new(".")), "bak");
    let staged = (|| -> Result<(), String> {
        let mut file = open_private_new(&temp)?;
        verify_new_private_file(&file)?;
        write_and_sync(&mut file, bytes)?;
        drop(file);
        // 发布前失败注入点（生产为空操作）：验证此时最终 `.bak` 尚未出现，
        // 失败只留下可清理的临时件。
        run_backup_staged_hook()?;
        #[cfg(windows)]
        {
            move_file_new(&temp, path)
        }
        #[cfg(not(windows))]
        {
            // 非 Windows 无 DACL 概念，但**必须保持无覆盖语义**：`fs::rename` 在
            // POSIX 下会静默覆盖并发创建的目标，与「首备只写一次、重试不得覆盖」
            // 的契约冲突。用 hard link 发布（目标存在即 EEXIST）再删临时件。
            match fs::hard_link(&temp, path) {
                Ok(()) => {
                    let _ = fs::remove_file(&temp);
                    Ok(())
                }
                Err(e) => Err(format!("publish OpenCode config backup: {e}")),
            }
        }
    })();
    if staged.is_err() {
        // 失败只清理自己的临时件；最终 `.bak` 要么是此前完好的首备，要么不存在，
        // 绝不留半份成品，也绝不覆盖已有首备。
        let _ = fs::remove_file(&temp);
    }
    // 这里只保留首次安装读到的原文，发布失败也不删除，重试不得覆盖。
    staged
}

#[cfg(windows)]
fn wide(path: &Path) -> Result<Vec<u16>, String> {
    use std::os::windows::ffi::OsStrExt;
    let mut units: Vec<u16> = path.as_os_str().encode_wide().collect();
    if units.contains(&0) {
        return Err("OPENCODE_BRIDGE_CONFIG_PATH_INVALID: 配置路径含 NUL".to_string());
    }
    units.push(0);
    Ok(units)
}

/// ReplaceFileW 的恢复件是同卷移动的原文件（不是再写一份正文），保留其原 DACL。
/// 选用私有目录隔离该短期名字，绝不复用桥长期备份位置。
#[cfg(windows)]
struct RecoveryDir(PathBuf);

#[cfg(windows)]
impl RecoveryDir {
    fn create(parent: &Path) -> Result<Self, String> {
        use crate::services::dsh_control::windows_security::{
            create_private_dir_exclusive, verify_private,
        };
        let dir = unique_path(parent, "rollback");
        create_private_dir_exclusive(&dir)
            .map_err(|e| format!("create OpenCode config recovery directory: {e}"))?;
        let recovery = Self(dir);
        verify_private(&recovery.0)
            .map_err(|e| format!("verify OpenCode config recovery directory: {e}"))?;
        Ok(recovery)
    }
}

#[cfg(windows)]
impl Drop for RecoveryDir {
    fn drop(&mut self) {
        // 不递归删。部分失败且无法归位时，必须保留原文件供恢复。
        let _ = fs::remove_dir(&self.0);
    }
}

#[cfg(windows)]
fn move_file_new(from: &Path, to: &Path) -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::MoveFileW;
    let from = wide(from)?;
    let to = wide(to)?;
    // MoveFileW 无覆盖选项。仅用于首次发布或恢复原文件，绝非失败后的覆盖回退。
    unsafe { MoveFileW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr())) }.map_err(|e| e.to_string())
}

#[cfg(windows)]
fn replace_config_file(target: &Path, temp: &Path, recovery: &RecoveryDir) -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{ReplaceFileW, REPLACE_FILE_FLAGS};

    let backup = recovery.0.join("original");
    let target_wide = wide(target)?;
    let temp_wide = wide(temp)?;
    let backup_wide = wide(&backup)?;
    let result = unsafe {
        ReplaceFileW(
            PCWSTR(target_wide.as_ptr()),
            PCWSTR(temp_wide.as_ptr()),
            PCWSTR(backup_wide.as_ptr()),
            REPLACE_FILE_FLAGS(0),
            None,
            None,
        )
    };
    match result {
        Ok(()) => {
            if let Err(error) = fs::remove_file(&backup) {
                log::warn!(
                    "Cannot clean OpenCode config recovery file {}: {error}",
                    backup.display()
                );
            }
            Ok(())
        }
        Err(error) => {
            let recovery_note = match fs::symlink_metadata(&backup) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
                Err(e) => format!("; cannot inspect recovery file {}: {e}", backup.display()),
                Ok(_) => match move_file_new(&backup, target) {
                    Ok(()) => String::new(),
                    Err(e) => format!("; original retained at {}: {e}", backup.display()),
                },
            };
            Err(format!(
                "OPENCODE_BRIDGE_CONFIG_REPLACE_FAILED: {}: {error}{recovery_note}",
                target.display()
            ))
        }
    }
}
