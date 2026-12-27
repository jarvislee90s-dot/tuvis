//! AG Hook 与旧状态行的单文件发布。只覆盖受管目录中的普通文件，
//! 临时名称可预测也不打开既有对象，失败只清理本次创建的文件。
use super::{cli_root, view};
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

pub(crate) const MAX_BYTES: u64 = 128 * 1024;

fn identity(file: &fs::File) -> io::Result<(u64, u64)> {
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    #[cfg(unix)]
    let (volume, index, links) = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino(), meta.nlink())
    };
    #[cfg(windows)]
    let (volume, index, links) = {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{
                GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
                FILE_ATTRIBUTE_REPARSE_POINT,
            },
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: 文件句柄由 file 持有，输出缓冲区完整分配。
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
            .map_err(io::Error::other)?;
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        (
            u64::from(info.dwVolumeSerialNumber),
            (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
            u64::from(info.nNumberOfLinks),
        )
    };
    if links != 1 || volume == 0 || index == 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok((volume, index))
}

pub(crate) fn publish(tmp: &Path, dst: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = dst.parent().ok_or(io::ErrorKind::InvalidInput)?;
    if tmp.parent() != Some(dir) || bytes.len() as u64 > MAX_BYTES {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    cli_root::ensure_events(dir)?;
    let tree = cli_root::event_tree(dir).ok_or(io::ErrorKind::InvalidData)?;
    match dst.symlink_metadata() {
        Ok(_) => {
            identity(&view::open_regular(dst, false)?)?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    let mut file = fs::File::create_new(tmp)?;
    let id = identity(&file)?;
    let owned = || {
        cli_root::event_tree(dir) == Some(tree)
            && view::open_regular(tmp, false)
                .and_then(|f| identity(&f))
                .ok()
                == Some(id)
    };
    let result = (|| {
        if !owned() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        file.write_all(bytes)?;
        if !owned() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        fs::rename(tmp, dst)
    })();
    if result.is_err() && owned() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_r6_t06_03_fix2_publish() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join(".tuvis/events");
        let sentinel = temp.path().join("outside");
        fs::write(&sentinel, b"untouched").unwrap();
        for name in ["ag-cli-probe", "ag-statusline-probe"] {
            let tmp = dir.join(format!("{name}.tmp"));
            let dst = dir.join(format!("{name}.json"));
            publish(&tmp, &dst, b"original").unwrap();
            for candidate in [&tmp, &dst] {
                if candidate == &dst {
                    fs::remove_file(candidate).unwrap();
                }
                fs::hard_link(&sentinel, candidate).unwrap();
                assert!(publish(&tmp, &dst, b"unexpected").is_err());
                assert_eq!(fs::read(&sentinel).unwrap(), b"untouched");
                fs::remove_file(candidate).unwrap();
                #[cfg(unix)]
                {
                    std::os::unix::fs::symlink(&sentinel, candidate).unwrap();
                    assert!(publish(&tmp, &dst, b"unexpected").is_err());
                    assert_eq!(fs::read(&sentinel).unwrap(), b"untouched");
                    fs::remove_file(candidate).unwrap();
                }
            }
            publish(&tmp, &dst, b"new").unwrap();
            publish(&tmp, &dst, b"replaced").unwrap();
            assert_eq!(fs::read(&dst).unwrap(), b"replaced");
            assert!(!tmp.exists());
        }
    }
}
