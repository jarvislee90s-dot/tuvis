//! AG 看板和回读共用的旧 Hook / 状态行读取。绑定一次扫描取得的目录对象，
//! 只接受无链接的单层普通文件，读取失败或超限不解析前缀。
use crate::monitor::{
    hook_listener::{
        cli_root::{event_tree, DirectoryId},
        legacy_events::MAX_BYTES,
        view,
    },
    jsonl::open_nofollow_under,
};
use std::{fs, io, path::Path};

pub(crate) struct EventDirectory<'a> {
    dir: &'a Path,
    identity: [DirectoryId; 3],
}

impl<'a> EventDirectory<'a> {
    pub(crate) fn open(dir: &'a Path) -> Option<Self> {
        Some(Self {
            dir,
            identity: event_tree(dir)?,
        })
    }

    pub(crate) fn current(&self) -> bool {
        event_tree(self.dir) == Some(self.identity)
    }

    pub(crate) fn entries(&self) -> io::Result<fs::ReadDir> {
        if !self.current() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        fs::read_dir(self.dir)
    }

    pub(crate) fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.read_limited(path, MAX_BYTES)
    }

    pub(crate) fn read_limited(&self, path: &Path, limit: u64) -> io::Result<Vec<u8>> {
        if path.parent() != Some(self.dir) || !self.current() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let anchor = if self.dir.ends_with(".tuvis/events") {
            self.dir
                .parent()
                .and_then(Path::parent)
                .ok_or(io::ErrorKind::InvalidInput)?
        } else {
            self.dir
        };
        let file = open_nofollow_under(anchor, path)?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if file.metadata()?.file_attributes() & 0x400 != 0 {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        let raw = view::read_handle(file, limit.min(MAX_BYTES))?;
        if !self.current() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(raw)
    }
}
