use super::GIT_EXCLUDE_LINE;
use std::{os::fd::AsRawFd, path::Path};
/// 在已有 exclude 的**原 inode** 上追加本地排除规则。
///
/// 协议：O_APPEND 新开同一 inode 的写句柄 → 身份复核（与只读基线句柄同 inode、
/// 路径仍指向它、无硬链接）→ `flock(LOCK_EX|LOCK_NB)` 协作锁（只串行兔维斯自身）
/// → 锁内重读比对基线 → **单次** write 追加（前导 LF 保证规则独立成行）→ 写后
/// 复核（内容恰为基线+本次缓冲、身份/链接数不变）。任何一步不符都以错误显式
/// 报告：不截断、不重写、不换文件、不回滚；副作用是否已发生如实交调用方提示。
pub(super) fn append_exclude_rule(
    info: &std::fs::File,
    baseline: &mut std::fs::File,
    exclude_path: &Path,
    baseline_bytes: &[u8],
    verify: impl Fn() -> std::io::Result<()>,
) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let mut append = super::anchored::open_exclude_append(info)
        .map_err(|e| format!("reopen git exclude for append: {e}"))?;
    {
        let base_meta = match baseline.metadata() {
            Ok(meta) => meta,
            Err(error) => return Err(format!("stat git exclude baseline: {error}")),
        };
        let append_meta = match append.metadata() {
            Ok(meta) => meta,
            Err(error) => return Err(format!("stat git exclude append: {error}")),
        };
        if base_meta.dev() != append_meta.dev() || base_meta.ino() != append_meta.ino() {
            return Err("git exclude replaced before append".into());
        }
        let current = match std::fs::symlink_metadata(exclude_path) {
            Ok(meta) => meta,
            Err(error) => return Err(format!("stat git exclude path: {error}")),
        };
        if current.file_type().is_symlink()
            || current.dev() != append_meta.dev()
            || current.ino() != append_meta.ino()
            || append_meta.nlink() != 1
        {
            return Err("git exclude identity changed before append".into());
        }
    }
    let lock_rc = unsafe { libc::flock(append.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if lock_rc != 0 {
        return Err("git exclude busy: another upload is updating it".into());
    }
    let result = (|| -> Result<(), String> {
        use std::io::{Read, Seek, SeekFrom, Write};
        if let Err(error) = baseline.seek(SeekFrom::Start(0)) {
            return Err(format!("rewind git exclude baseline: {error}"));
        }
        let mut fresh = Vec::new();
        if let Err(error) = baseline.take(1_048_577).read_to_end(&mut fresh) {
            return Err(format!("reread git exclude: {error}"));
        }
        if fresh.as_slice() != baseline_bytes {
            return Err("git exclude changed during upload (reread mismatch)".into());
        }
        // 前导 LF 仅在基线非空且不以换行结尾时补：并发追加者留下无尾换行内容
        // 也能保证规则独立成行；基线已有尾换行则紧贴追加，不产生多余空行。
        let mut buffer = Vec::with_capacity(GIT_EXCLUDE_LINE.len() + 2);
        if !baseline_bytes.is_empty() && !baseline_bytes.ends_with(b"\n") {
            buffer.push(b'\n');
        }
        buffer.extend_from_slice(GIT_EXCLUDE_LINE.as_bytes());
        buffer.push(b'\n');
        verify().map_err(|e| format!("git directory changed before append: {e}"))?;
        if append.metadata().map_err(|e| e.to_string())?.nlink() != 1 {
            return Err("git exclude hardlinked before append".into());
        }
        let written = append
            .write(&buffer)
            .map_err(|error| format!("append git exclude: {error}"))?;
        if written != buffer.len() {
            return Err("git exclude partially appended".into());
        }
        // 写后复核：内容恰为基线 + 本次缓冲；身份/链接数仍成立。
        if let Err(error) = baseline.seek(SeekFrom::Start(0)) {
            return Err(format!("rewind git exclude baseline: {error}"));
        }
        let mut after = Vec::new();
        if let Err(error) = baseline.take(1_048_578).read_to_end(&mut after) {
            return Err(format!("verify git exclude: {error}"));
        }
        let mut expected = baseline_bytes.to_vec();
        expected.extend_from_slice(&buffer);
        if after != expected {
            return Err("git exclude changed after append (post-write mismatch)".into());
        }
        let metadata = append
            .metadata()
            .map_err(|error| format!("stat git exclude after append: {error}"))?;
        if metadata.nlink() != 1 {
            return Err("git exclude hardlinked after append".into());
        }
        let current = std::fs::symlink_metadata(exclude_path)
            .map_err(|error| format!("stat git exclude path after append: {error}"))?;
        if current.file_type().is_symlink()
            || current.dev() != metadata.dev()
            || current.ino() != metadata.ino()
        {
            return Err("git exclude path replaced after append".into());
        }
        Ok(())
    })();
    unsafe { libc::flock(append.as_raw_fd(), libc::LOCK_UN) };
    result
}
