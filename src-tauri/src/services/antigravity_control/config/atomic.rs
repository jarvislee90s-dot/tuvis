//! 仅在已验证的 macOS 使用目录句柄相对发布。没有原子能力时拒绝覆盖。
use super::{files, Result, FAILED};
use std::{
    ffi::{CStr, CString},
    fs::{File, Metadata, OpenOptions, Permissions},
    io::{ErrorKind, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::Path,
};

const TARGET: &CStr = c"settings.json";
const FLAGS: i32 = libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;
const STALE: &str = "stale";

fn relative(dir: &File, name: &CStr, flags: i32) -> std::io::Result<File> {
    // SAFETY: 所有名称均为固定或内部生成的单个分量，目录句柄在调用期间有效。
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags | FLAGS, 0o600u32) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: openat 成功返回此处独占的新句柄。
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn id(m: &Metadata) -> (u64, u64) {
    (m.dev(), m.ino())
}
fn meta(f: &File) -> Result<Metadata> {
    f.metadata().map_err(|_| FAILED)
}
fn same(a: &File, b: &File) -> bool {
    matches!((meta(a),meta(b)),(Ok(a),Ok(b)) if id(&a)==id(&b))
}

struct Chain([File; 3]);
impl Chain {
    fn open(home: &Path, create: bool) -> Result<Self> {
        let root = OpenOptions::new()
            .read(true)
            .custom_flags(FLAGS | libc::O_DIRECTORY)
            .open(home)
            .map_err(|_| FAILED)?;
        let child = |dir: &File, name: &CStr| {
            if create {
                // SAFETY: 仅在固定的父句柄下创建一个目录，存在时仍由 openat 复核。
                if unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o700) } != 0
                    && std::io::Error::last_os_error().kind() != ErrorKind::AlreadyExists
                {
                    return Err(FAILED);
                }
            }
            relative(dir, name, libc::O_DIRECTORY | libc::O_RDONLY).map_err(|_| FAILED)
        };
        let gemini = child(&root, c".gemini")?;
        let cli = child(&gemini, c"antigravity-cli")?;
        Ok(Self([root, gemini, cli]))
    }
    fn dir(&self) -> &File {
        &self.0[2]
    }
    fn verify(&self, home: &Path) -> Result<()> {
        let now = Self::open(home, false)?;
        if self.0.iter().zip(&now.0).all(|(a, b)| same(a, b)) {
            Ok(())
        } else {
            Err(STALE)
        }
    }
    fn file(&self, name: &CStr) -> Result<File> {
        relative(self.dir(), name, libc::O_RDONLY).map_err(|_| STALE)
    }
    fn matches(&self, name: &CStr, file: &File, revision: &str) -> bool {
        self.file(name)
            .is_ok_and(|f| same(&f, file) && record(&f).is_ok_and(|(_, r)| r == revision))
    }
    // 不打开交换出的对象，尤其不能跟随并发换入的链接。
    fn slot_identity(
        &self,
        name: &CStr,
    ) -> Option<(libc::dev_t, libc::ino_t, libc::mode_t, i64, i64)> {
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: 成功时内核填满 stat，name 是固定目录下的单个分量。
        let rc = unsafe {
            libc::fstatat(
                self.dir().as_raw_fd(),
                name.as_ptr(),
                st.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if rc != 0 {
            return None;
        }
        let st = unsafe { st.assume_init() };
        Some((
            st.st_dev,
            st.st_ino,
            st.st_mode,
            st.st_ctime,
            st.st_ctime_nsec,
        ))
    }
    fn rename(&self, a: &CStr, b: &CStr, flags: u32) -> Result<()> {
        let fd = self.dir().as_raw_fd();
        // SAFETY: 源、目标均是同一目录句柄下的单个分量，禁止普通 rename 降级。
        if unsafe { libc::renameatx_np(fd, a.as_ptr(), fd, b.as_ptr(), flags) } == 0 {
            Ok(())
        } else {
            Err(STALE)
        }
    }
    fn remove_owned(&self, name: &CStr, file: &File, revision: &str) -> Result<()> {
        // 尚未完整写入的候选从未进入发布步骤，不能要求有完整字节修订。
        let owned = if revision.is_empty() {
            let named = self.file(name)?;
            same(&named, file) && meta(&named)?.nlink() == 1
        } else {
            self.matches(name, file, revision)
        };
        if !owned {
            return Err(STALE);
        }
        // SAFETY: 仅删除已审核的同目录临时槽。
        if unsafe { libc::unlinkat(self.dir().as_raw_fd(), name.as_ptr(), 0) } == 0 {
            Ok(())
        } else {
            Err(FAILED)
        }
    }
}

// 交换会改变 ctime，因此持久代际取设备、inode、修改时间和内容，并核对权限和链接数。
fn stamp(m: &Metadata) -> String {
    format!(
        "{:?}:{}:{}:{}:{}:{}:{}",
        id(m),
        m.mtime(),
        m.mtime_nsec(),
        m.mode(),
        m.uid(),
        m.gid(),
        m.nlink()
    )
}
fn record(file: &File) -> Result<(Vec<u8>, String)> {
    let m = meta(file)?;
    if !m.is_file() || m.nlink() != 1 || m.len() > 4 * 1024 * 1024 {
        return Err(FAILED);
    }
    let mut bytes = Vec::new();
    file.take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| FAILED)?;
    if bytes.len() as u64 != m.len() || stamp(&m) != stamp(&meta(file)?) {
        return Err(STALE);
    }
    let revision =
        files::sha256_hex(format!("{}:{}", stamp(&m), files::sha256_hex(&bytes)).as_bytes());
    Ok((bytes, revision))
}

pub(super) fn read(home: &Path, expected: &Metadata) -> Result<(Vec<u8>, String)> {
    let chain = Chain::open(home, false)?;
    let f = chain.file(TARGET)?;
    if stamp(&meta(&f)?) != stamp(expected) {
        return Err(STALE);
    }
    let result = record(&f)?;
    chain.verify(home)?;
    if !same(&chain.file(TARGET)?, &f) {
        return Err(STALE);
    }
    Ok(result)
}

pub(super) struct Stage {
    chain: Chain,
    name: CString,
    file: File,
    old: Option<File>,
    expected: String,
    pub(super) revision: String,
}

impl Stage {
    pub(super) fn prepare(
        home: &Path,
        expected: &str,
        bytes: &[u8],
        permissions: Option<Permissions>,
    ) -> Result<Self> {
        let chain = Chain::open(home, true)?;
        let old = if permissions.is_some() {
            let f = chain.file(TARGET)?;
            if record(&f)?.1 != expected {
                return Err(STALE);
            }
            Some(f)
        } else {
            None
        };
        let name =
            CString::new(format!(".tuvis-{:032x}", rand::random::<u128>())).map_err(|_| FAILED)?;
        let file = relative(
            chain.dir(),
            &name,
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
        )
        .map_err(|_| FAILED)?;
        let mut stage = Self {
            chain,
            name,
            file,
            old,
            expected: expected.into(),
            revision: String::new(),
        };
        stage.file.write_all(bytes).map_err(|_| FAILED)?;
        if let Some(p) = permissions {
            stage.file.set_permissions(p).map_err(|_| FAILED)?;
        }
        stage.file.sync_all().map_err(|_| FAILED)?;
        let (actual, revision) = record(&stage.chain.file(&stage.name)?)?;
        if actual != bytes {
            return Err(STALE);
        }
        stage.revision = revision;
        Ok(stage)
    }
    pub(super) fn publish(self, home: &Path) -> Result<()> {
        let c = &self.chain;
        #[cfg(test)]
        super::before_publish();
        if !c.matches(&self.name, &self.file, &self.revision) {
            return Err(STALE);
        }
        if let Some(old) = &self.old {
            if !c.matches(TARGET, old, &self.expected) {
                return Err(STALE);
            }
        }
        c.verify(home)?;
        let swap = self.old.is_some();
        #[cfg(test)]
        if let Some(hook) = super::AT_RENAME.with(|slot| slot.take()) {
            hook();
        }
        c.rename(
            &self.name,
            TARGET,
            if swap {
                libc::RENAME_SWAP
            } else {
                libc::RENAME_EXCL
            },
        )?;
        // 编辑器可能恰好在最后一次校验之后原子保存。以交换实际移出的对象为补偿依据。
        let displaced = c.slot_identity(&self.name);
        #[cfg(test)]
        if let Some(hook) = super::AFTER_PUBLISH.with(|slot| slot.take()) {
            hook();
        }
        let ours = || c.matches(TARGET, &self.file, &self.revision);
        let old_ok = self
            .old
            .as_ref()
            .is_none_or(|old| c.matches(&self.name, old, &self.expected));
        if !old_ok || !ours() || c.verify(home).is_err() {
            // 只有目标仍是刚发布的字节且移出槽仍为交换所得对象时才能反向交换。
            if ours() {
                match &self.old {
                    Some(_) if displaced.is_some() && displaced == c.slot_identity(&self.name) => {
                        c.rename(&self.name, TARGET, libc::RENAME_SWAP)?;
                    }
                    None => c.rename(TARGET, &self.name, libc::RENAME_EXCL)?,
                    _ => (),
                }
            }
            return Err(STALE);
        }
        if let Some(old) = &self.old {
            c.remove_owned(&self.name, old, &self.expected)?;
        }
        Ok(())
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        // 不删交换出的旧文件，也不删被替换或编辑过的候选。
        let _ = self
            .chain
            .remove_owned(&self.name, &self.file, &self.revision);
    }
}

#[cfg(test)]
#[test]
fn agy_p4_t03_incomplete_stage() {
    for replace in [true, false] {
        let home = tempfile::tempdir().unwrap();
        let mut stage = Stage::prepare(home.path(), "missing", b"{}", None).unwrap();
        // 模拟首次写入中途出错，尚未得到完整文件修订。
        stage.revision.clear();
        stage.file.set_len(1).unwrap();
        let path = super::statusline_config_path(home.path())
            .parent()
            .unwrap()
            .join(stage.name.to_str().unwrap());
        if replace {
            std::fs::remove_file(&path).unwrap();
            std::fs::write(&path, b"external").unwrap();
        }
        drop(stage);
        if replace {
            assert_eq!(std::fs::read(path).unwrap(), b"external");
        } else {
            assert!(!path.exists());
        }
    }
}
