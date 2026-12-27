//! CLI 只认管理端和受管 helper 共用的本机目录。仅检查约定的目录变量，
//! 拒绝未知覆盖时不访问该值指向的路径，不从请求或命令输出构造可信根。
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct DirectoryId(u64, u64, std::time::SystemTime);

#[cfg(windows)]
impl std::fmt::Debug for DirectoryId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DirectoryId(<redacted>)")
    }
}

#[cfg(windows)]
impl DirectoryId {
    pub(crate) fn workspace_fingerprint(self) -> Option<String> {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(b"tuvis.agy.workspace.v1");
        hash.update(self.0.to_be_bytes());
        hash.update(self.1.to_be_bytes());
        hash.update(
            self.2
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_nanos()
                .to_be_bytes(),
        );
        Some(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }
}

#[cfg(windows)]
pub(crate) fn workspace_id(path: &Path) -> Option<DirectoryId> {
    if !path.is_absolute() {
        return None;
    }
    directory(path)?
}

/// 不存在和不可核实须区分。首次配置前允许缺少目录，绑定在场服务必须全部存在。
fn directory(path: &Path) -> Option<Option<DirectoryId>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(None),
        _ => return None,
    };
    #[cfg(unix)]
    let (volume, id, created) = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino(), meta.created().ok()?)
    };
    #[cfg(windows)]
    let (volume, id, created) = {
        use std::os::windows::{
            fs::{MetadataExt, OpenOptionsExt},
            io::AsRawHandle,
        };
        use windows::Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{
                GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
                FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
                FILE_FLAG_OPEN_REPARSE_POINT,
            },
        };
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return None;
        }
        let file = fs::OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)
            .ok()?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: 句柄在此期间有效，输出结构完整分配，不跟随重解析点。
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.ok()?;
        if info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_DIRECTORY.0)
            != FILE_ATTRIBUTE_DIRECTORY.0
        {
            return None;
        }
        (
            u64::from(info.dwVolumeSerialNumber),
            (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
            file.metadata().ok()?.created().ok()?,
        )
    };
    (volume != 0 && id != 0).then_some(Some(DirectoryId(volume, id, created)))
}

/// 兼容旧状态行和 AG 事件写侧。不能先 create_dir_all 再检查链接。
pub(crate) fn ensure_events(events: &Path) -> std::io::Result<()> {
    if !events.ends_with(".tuvis/events") {
        return fs::create_dir_all(events);
    }
    let base = events.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    let home = base.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    super::view::check_dir(home, false)?;
    super::view::check_dir(base, true)?;
    super::view::check_dir(events, true)
}

/// 从已知 home 顺序检查，不能在核实父目录前访问下一级。兼容显式传入的独立槽目录。
pub(crate) fn event_tree(events: &Path) -> Option<[DirectoryId; 3]> {
    if !events.ends_with(".tuvis/events") {
        return Some([directory(events)??; 3]);
    }
    let base = events.parent()?;
    Some([
        directory(base.parent()?)??,
        directory(base)??,
        directory(events)??,
    ])
}

const OVERRIDES: [&str; 3] = [
    "GEMINI_HOME",
    "ANTIGRAVITY_GEMINI_DIR",
    "ANTIGRAVITY_APP_DATA_DIR",
];

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ConfigRoot {
    home: PathBuf,
    overrides: [bool; 3],
    home_id: DirectoryId,
    gemini_id: Option<DirectoryId>,
    cli_id: Option<DirectoryId>,
    tuvis_id: Option<DirectoryId>,
    events_id: Option<DirectoryId>,
}

impl std::fmt::Debug for ConfigRoot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ConfigRoot(<redacted>)")
    }
}

impl ConfigRoot {
    pub(crate) fn current() -> Option<Self> {
        // Unix 的 dirs 在 HOME 缺失时会查系统账户。先拒绝缺失，防止隔离实例回落。
        #[cfg(unix)]
        let home = PathBuf::from(env::var_os("HOME")?);
        #[cfg(windows)]
        let home = PathBuf::from(env::var_os("USERPROFILE")?);
        if !home.is_absolute()
            || dirs::home_dir()?.as_path() != home
            || ["HOME", "USERPROFILE", "CFFIXED_USER_HOME"]
                .iter()
                .any(|key| env::var_os(key).is_some_and(|value| Path::new(&value) != home))
        {
            return None;
        }
        let gemini = home.join(".gemini");
        let cli = gemini.join("antigravity-cli");
        let mut overrides = [false; 3];
        for (i, key) in OVERRIDES.iter().enumerate() {
            if let Some(value) = env::var_os(key) {
                if Path::new(&value) != if i == 2 { &cli } else { &gemini } {
                    return None;
                }
                overrides[i] = true;
            }
        }
        let home_id = directory(&home)??;
        let gemini_id = directory(&gemini)?;
        let cli_id = if gemini_id.is_some() {
            directory(&cli)?
        } else {
            None
        };
        let base = home.join(".tuvis");
        let tuvis_id = directory(&base)?;
        let events_id = if tuvis_id.is_some() {
            directory(&base.join("events"))?
        } else {
            None
        };
        Some(Self {
            tuvis_id,
            events_id,
            home,
            overrides,
            home_id,
            gemini_id,
            cli_id,
        })
    }

    pub(super) fn before_publication(events: &Path) -> Option<Self> {
        let home = dirs::home_dir()?;
        if events != home.join(".tuvis/events") || events != super::default_events_dir() {
            return None;
        }
        let root = Self::current()?;
        root.cli_id?;
        root.tuvis_id?;
        Some(root)
    }

    pub(crate) fn for_observer(events: &Path) -> Option<Self> {
        let root = Self::before_publication(events)?;
        (event_tree(events)? == [root.home_id, root.tuvis_id?, root.events_id?]).then_some(root)
    }

    /// 首次合法发布可以补建 events。已有目录或任何上级发生替换时禁止补签。
    pub(super) fn at_publication(mut self, events: &Path) -> Option<Self> {
        if self.events_id.is_none() {
            ensure_events(events).ok()?;
            self.events_id = directory(events)?;
        }
        (Self::for_observer(events)? == self).then_some(self)
    }

    /// helper 只发布配置和事件目录对象的摘要，不发布路径和环境。默认与同根显式覆盖等价。
    pub(crate) fn fingerprint(&self) -> Option<String> {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(b"tuvis.agy.config-root.v2");
        for DirectoryId(volume, id, created) in [
            self.home_id,
            self.gemini_id?,
            self.cli_id?,
            self.tuvis_id?,
            self.events_id?,
        ] {
            hash.update(volume.to_be_bytes());
            hash.update(id.to_be_bytes());
            hash.update(
                created
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()?
                    .as_nanos()
                    .to_be_bytes(),
            );
        }
        Some(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }

    pub(crate) fn config_dir(&self) -> Option<PathBuf> {
        self.cli_id?;
        let path = self
            .home
            .join(".gemini/antigravity-cli")
            .canonicalize()
            .ok()?;
        (directory(&path)? == self.cli_id).then_some(path)
    }

    pub(crate) fn matches_dir(&self, path: &Path) -> bool {
        self.cli_id.is_some() && directory(path) == Some(self.cli_id)
    }

    pub(crate) fn is_current(&self) -> bool {
        Self::current().as_ref() == Some(self)
    }

    /// 由同一快照显式构造三项配置覆盖。仅在原来未覆盖时移除对应键。
    pub(crate) fn apply(&self, cmd: &mut Command) {
        cmd.env("HOME", &self.home);
        #[cfg(windows)]
        cmd.env("USERPROFILE", &self.home);
        let gemini = self.home.join(".gemini");
        for (i, key) in OVERRIDES.iter().enumerate() {
            if self.overrides[i] {
                cmd.env(
                    key,
                    if i == 2 {
                        gemini.join("antigravity-cli")
                    } else {
                        gemini.clone()
                    },
                );
            } else {
                cmd.env_remove(key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_r6_t06_03_directory_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("workspace");
        fs::create_dir(&path).unwrap();
        let first = directory(&path).unwrap().unwrap();
        let different_volume = DirectoryId(first.0 ^ 1, first.1, first.2);
        assert!(different_volume != first);
        fs::rename(&path, tmp.path().join("original")).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(directory(&path).unwrap().unwrap() != first);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&path, tmp.path().join("alias")).unwrap();
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd.exe")
            .current_dir(tmp.path())
            .args(["/d", "/c", "mklink", "/J", "alias", "workspace"])
            .output()
            .unwrap()
            .status
            .success());
        assert!(directory(&tmp.path().join("alias")).is_none());
    }
}
