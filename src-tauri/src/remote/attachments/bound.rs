//! 上传签发期间保留原目录链和文件句柄。只有对象事务成功后才移交所有权。
use super::{anchored::Directories, attachment_dir, sanitize_file_name, target_name};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
};

fn changed() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "attachment identity changed",
    )
}

fn key(file: &File) -> io::Result<[u8; 32]> {
    #[cfg(unix)]
    let (volume, id) = {
        use std::os::unix::fs::MetadataExt;
        let m = file.metadata()?;
        (m.dev(), m.ino())
    };
    #[cfg(windows)]
    let (volume, id) = {
        let (v, i) = super::handle_identity(file)?;
        (u64::from(v), i)
    };
    Ok(Sha256::new()
        .chain_update(volume.to_be_bytes())
        .chain_update(id.to_be_bytes())
        .finalize()
        .into())
}

fn open_root(path: &Path) -> io::Result<File> {
    if !path.is_absolute() || path.canonicalize()? != path {
        return Err(changed());
    }
    #[cfg(windows)]
    return Ok(super::open_project_root(path)?.0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
    }
}
pub(in crate::remote) fn project_key(path: &Path) -> io::Result<[u8; 32]> {
    key(&open_root(path)?)
}

pub(in crate::remote) struct BoundCopy {
    dirs: Directories,
    file: File,
    pub path: PathBuf,
    name: String,
    committed: bool,
}

impl Drop for BoundCopy {
    fn drop(&mut self) {
        if !self.committed && self.dirs.rollback(&self.name, &self.file).is_err() {
            log::warn!("attachment rollback could not confirm ownership");
        }
    }
}

impl BoundCopy {
    pub fn write(
        cwd: &Path,
        workspace: &[u8; 32],
        folder: &str,
        name: &str,
        bytes: &[u8],
        before_publish: impl Fn() -> bool,
    ) -> io::Result<Self> {
        if folder.len() != 68
            || !folder.starts_with("agy-")
            || !folder[4..].bytes().all(|b| b.is_ascii_hexdigit())
            || bytes.len() > super::MAX_ATTACHMENT_BYTES
        {
            return Err(changed());
        }
        let root = open_root(cwd)?;
        if &key(&root)? != workspace {
            return Err(changed());
        }
        let dirs = Directories::from_root(cwd, folder, root)?;
        let mut staged = dirs.stage()?;
        staged.file.write_all(bytes)?;
        let file = staged.file.try_clone()?;
        let base = sanitize_file_name(name);
        for n in 0..=u32::MAX {
            let name = target_name(&base, n);
            if !before_publish() {
                return Err(changed());
            }
            dirs.verify()?;
            match staged.publish(&name) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
                Ok(()) => {
                    drop(staged);
                    let path = attachment_dir(cwd, folder).join(&name);
                    return Ok(Self {
                        dirs,
                        file,
                        path,
                        name,
                        committed: false,
                    });
                }
            }
        }
        Err(changed())
    }
    pub fn verify(&self, bytes: &[u8]) -> io::Result<(String, String)> {
        self.dirs.verify()?;
        let mut file = &self.file;
        file.rewind()?;
        let mut data = Vec::with_capacity(bytes.len());
        file.take(bytes.len() as u64 + 1).read_to_end(&mut data)?;
        if data != bytes {
            return Err(changed());
        }
        let raw = key(&self.file)?;
        self.verify_name()?;
        let mut dirs = Sha256::new();
        for f in self.dirs.handles() {
            dirs.update(key(f)?)
        }
        self.dirs.verify()?;
        Ok((
            raw.iter().map(|b| format!("{b:02x}")).collect(),
            dirs.finalize().iter().map(|b| format!("{b:02x}")).collect(),
        ))
    }
    fn verify_name(&self) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = self.file.metadata()?;
            let named = self.path.symlink_metadata()?;
            if !named.is_file()
                || meta.nlink() != 1
                || (meta.dev(), meta.ino()) != (named.dev(), named.ino())
            {
                return Err(changed());
            }
        }
        self.dirs.verify()
    }
    pub fn still_named(&self) -> bool {
        self.verify_name().is_ok()
    }
    pub fn commit(&mut self) {
        self.committed = true;
    }
    pub fn exclude_warning(&self, cwd: &Path) -> Option<&'static str> {
        if matches!(cwd.join(".git").symlink_metadata(),Err(e) if e.kind()==io::ErrorKind::NotFound)
        {
            return None;
        }
        #[cfg(unix)]
        if self
            .dirs
            .append_git_exclude(super::GIT_EXCLUDE_LINE)
            .is_ok()
        {
            return None;
        }
        Some("git exclude not confirmed")
    }
}

impl BoundCopy {
    // 只读重开，不创建丢失目录。先比对文件与各级目录身份才读取字节。
    pub fn read_digest(
        cwd: &Path,
        workspace: &[u8; 32],
        folder: &str,
        path: &Path,
        file_key: &str,
        dir_key: &str,
        size: usize,
    ) -> io::Result<String> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(changed)?;
        if size > super::MAX_ATTACHMENT_BYTES || attachment_dir(cwd, folder).join(name) != path {
            return Err(changed());
        }
        let root = open_root(cwd)?;
        if key(&root)? != *workspace {
            return Err(changed());
        }
        let (dirs, file) = Directories::reopen(cwd, folder, root, name)?;
        let mut hash = Sha256::new();
        for dir in dirs.handles() {
            hash.update(key(dir)?)
        }
        if hash
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
            != dir_key
            || key(&file)?
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
                != file_key
            || !file.metadata()?.is_file()
        {
            return Err(changed());
        }
        let copy = Self {
            dirs,
            file,
            path: path.into(),
            name: name.into(),
            committed: true,
        };
        copy.verify_name()?;
        let mut digest = Sha256::new();
        let mut reader = (&copy.file).take(size as u64 + 1);
        let mut chunk = [0u8; 16384];
        let mut total = 0;
        loop {
            let n = reader.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            digest.update(&chunk[..n]);
            total += n;
        }
        if total != size {
            return Err(changed());
        }
        copy.verify_name()?;
        Ok(digest
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>())
    }
}
