//! 技能包摘要与安全拷贝（R05）。只复制普通文件/目录；拒绝缺 SKILL.md、链接、
//! Windows 重解析点、特殊文件与大小写冲突。复制不执行包内代码。

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn collect_sorted(root: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let mut out = Vec::new();
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<(), String> {
        let read = std::fs::read_dir(dir).map_err(|e| {
            format!(
                "ANTIGRAVITY_PACKAGE_READ_FAIL: read dir {}: {e}",
                dir.display()
            )
        })?;
        let mut entries = Vec::new();
        for entry in read {
            let entry = entry.map_err(|e| {
                format!(
                    "ANTIGRAVITY_PACKAGE_READ_FAIL: directory entry failed in {}: {e}",
                    dir.display()
                )
            })?;
            entries.push(entry.path());
        }
        entries.sort();
        for path in entries {
            let meta = std::fs::symlink_metadata(&path).map_err(|e| {
                format!(
                    "ANTIGRAVITY_PACKAGE_STAT_FAIL: stat {}: {e}",
                    path.display()
                )
            })?;
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "ANTIGRAVITY_PACKAGE_SYMLINK: links not allowed in package: {}",
                    path.display()
                ));
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x400 != 0 {
                    return Err(format!(
                        "ANTIGRAVITY_PACKAGE_REPARSE: reparse points not allowed: {}",
                        path.display()
                    ));
                }
            }
            if meta.is_dir() {
                walk(root, &path, out)?;
            } else if meta.is_file() {
                let key = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((key, path));
            } else {
                return Err(format!(
                    "ANTIGRAVITY_PACKAGE_SPECIAL: special files not allowed: {}",
                    path.display()
                ));
            }
        }
        Ok(())
    }
    walk(root, root, &mut out)?;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    // 拒绝仅大小写不同的相对路径（APFS 大小写不敏感会造成覆盖冲突）
    let mut seen = std::collections::BTreeMap::<String, String>::new();
    for (key, _) in &out {
        let lower = key.to_lowercase();
        if let Some(prev) = seen.insert(lower, key.clone()) {
            if prev != *key {
                return Err(format!(
                    "ANTIGRAVITY_PACKAGE_CASECONFLICT: case conflict {prev} vs {key}"
                ));
            }
        }
    }
    Ok(out)
}

/// 整包摘要：要求包含 SKILL.md 的 Skill 目录摘要。
pub fn digest_package(root: &Path) -> Result<String, String> {
    if !root.join("SKILL.md").is_file() {
        return Err(format!(
            "ANTIGRAVITY_PACKAGE_NO_SKILL_MD: missing SKILL.md: {}",
            root.display()
        ));
    }
    digest_directory_tree(root)
}

/// 通用目录树摘要：用于 Plugin、Manifest MCP 目录等非 Skill 资源目录；同样拒绝 symlink/reparse/大小写冲突。
pub fn digest_directory_tree(root: &Path) -> Result<String, String> {
    let root_meta = std::fs::symlink_metadata(root).map_err(|e| {
        format!(
            "ANTIGRAVITY_PACKAGE_MISSING: cannot stat {}: {e}",
            root.display()
        )
    })?;
    if root_meta.file_type().is_symlink() {
        return Err(format!(
            "ANTIGRAVITY_PACKAGE_SYMLINK: package root may not be a link: {}",
            root.display()
        ));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if root_meta.file_attributes() & 0x400 != 0 {
            return Err(format!(
                "ANTIGRAVITY_PACKAGE_REPARSE: package root may not be a reparse point: {}",
                root.display()
            ));
        }
    }
    if !root_meta.is_dir() {
        return Err(format!(
            "ANTIGRAVITY_PACKAGE_MISSING: not a directory: {}",
            root.display()
        ));
    }
    let entries = collect_sorted(root)?;
    let mut h = Sha256::new();
    for (rel, path) in entries {
        let _meta = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        let data = std::fs::read(&path).map_err(|e| e.to_string())?;
        let rel = rel.as_bytes();
        h.update(b"path");
        h.update((rel.len() as u64).to_le_bytes());
        h.update(rel);
        h.update(b"len");
        h.update((data.len() as u64).to_le_bytes());
        h.update(b"data");
        h.update(&data);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            h.update(b"exec");
            let exec = _meta.permissions().mode() & 0o111 != 0;
            h.update([exec as u8]);
        }
    }
    h.update(b"dir");
    // 空目录也应可检测（摘要应包含目录条目）
    fn add_dirs(root: &Path, dir: &Path, h: &mut Sha256) -> Result<(), String> {
        let read = std::fs::read_dir(dir).map_err(|e| {
            format!(
                "ANTIGRAVITY_PACKAGE_READ_FAIL: read dir {}: {e}",
                dir.display()
            )
        })?;
        let mut entries = Vec::new();
        for entry in read {
            entries.push(
                entry
                    .map_err(|e| {
                        format!(
                            "ANTIGRAVITY_PACKAGE_READ_FAIL: directory entry failed in {}: {e}",
                            dir.display()
                        )
                    })?
                    .path(),
            );
        }
        entries.sort();
        for path in entries {
            if path.is_dir() && !path.is_symlink() {
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                let rel = rel.as_bytes();
                h.update(b"dirpath");
                h.update((rel.len() as u64).to_le_bytes());
                h.update(rel);
                add_dirs(root, &path, h)?;
            }
        }
        Ok(())
    }
    add_dirs(root, root, &mut h)?;
    Ok(hex(&h.finalize()))
}

/// 验证源包：除摘要校验外也检查符号链接/特殊文件/大小写冲突（摘要自身已拒绝）。
pub fn validate_source(root: &Path) -> Result<String, String> {
    digest_package(root)
}

/// 计算普通单文件的确定性 SHA-256 摘要（拒绝符号链接或非文件）。
pub fn digest_single_file(path: &Path) -> Result<String, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| {
        format!(
            "ANTIGRAVITY_PACKAGE_MISSING: stat file {}: {e}",
            path.display()
        )
    })?;
    if meta.file_type().is_symlink() {
        return Err(format!(
            "ANTIGRAVITY_PACKAGE_REPARSE: file may not be a symlink: {}",
            path.display()
        ));
    }
    if !meta.is_file() {
        return Err(format!(
            "ANTIGRAVITY_PACKAGE_MISSING: not a regular file: {}",
            path.display()
        ));
    }
    let data = std::fs::read(path).map_err(|e| {
        format!(
            "ANTIGRAVITY_PACKAGE_READ_FAIL: read file {}: {e}",
            path.display()
        )
    })?;
    let mut h = Sha256::new();
    h.update(b"file");
    h.update((data.len() as u64).to_le_bytes());
    h.update(&data);
    Ok(hex(&h.finalize()))
}

/// 复制普通整包到空目标（逐文件复制，不跟随链接）；目标必须不存在或为空。
/// 任何中途失败/摘要不符都把本次创建的目标目录隔离为隐藏冲突副本，不递归删除。
pub fn copy_package(source: &Path, target: &Path) -> Result<(), String> {
    if target.exists() || target.is_symlink() {
        return Err(format!(
            "ANTIGRAVITY_COPY_TARGET_TAKEN: copy target exists: {}",
            target.display()
        ));
    }
    let result = (|| -> Result<(), String> {
        let entries = collect_sorted(source)?;
        std::fs::create_dir_all(target).map_err(|e| {
            format!(
                "ANTIGRAVITY_COPY_MKDIR_FAIL: mkdir {}: {e}",
                target.display()
            )
        })?;
        for (rel, path) in entries {
            let dest = target.join(&rel);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let _meta = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
            std::fs::copy(&path, &dest).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(
                    &dest,
                    std::fs::Permissions::from_mode(_meta.permissions().mode()),
                )
                .map_err(|e| e.to_string())?;
            }
        }
        // 空目录也保留
        fn copy_dirs(src: &Path, dst: &Path) -> Result<(), String> {
            let read = std::fs::read_dir(src).map_err(|e| {
                format!(
                    "ANTIGRAVITY_PACKAGE_READ_FAIL: read dir {}: {e}",
                    src.display()
                )
            })?;
            for p in read {
                let p = p
                    .map_err(|e| {
                        format!(
                            "ANTIGRAVITY_PACKAGE_READ_FAIL: directory entry failed in {}: {e}",
                            src.display()
                        )
                    })?
                    .path();
                if p.is_dir() && !p.is_symlink() {
                    let rel = p.strip_prefix(src).unwrap_or(&p);
                    std::fs::create_dir_all(dst.join(rel)).map_err(|e| e.to_string())?;
                    copy_dirs(&p, &dst.join(rel))?;
                }
            }
            Ok(())
        }
        copy_dirs(source, target)?;
        let a = digest_package(source)?;
        let b = digest_package(target)?;
        if a != b {
            return Err(
                "ANTIGRAVITY_COPY_DIGEST_MISMATCH: digest mismatch after copy".to_string(),
            );
        }
        Ok(())
    })();
    if let Err(e) = result {
        if target.exists() || target.is_symlink() {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let name = target
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("copy");
            let quarantine = target.with_file_name(format!(
                ".{name}.tuvis-copy-failed-{}-{nanos}",
                std::process::id()
            ));
            if std::fs::rename(target, &quarantine).is_err() {
                return Err(format!(
                    "{e}; partial copy preserved at {}",
                    target.display()
                ));
            }
            return Err(format!(
                "{e}; partial copy preserved at {}",
                quarantine.display()
            ));
        }
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_deploy_digest_changes_with_reference_content() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("source");
        std::fs::create_dir_all(src.join("references")).unwrap();
        std::fs::write(src.join("SKILL.md"), "# Demo").unwrap();
        let data = src.join("references/probe.txt");
        std::fs::write(&data, "A1").unwrap();
        let before = digest_package(&src).unwrap();
        std::fs::write(data, "A2").unwrap();
        assert_ne!(before, digest_package(&src).unwrap());
    }

    #[test]
    fn agy_deploy_rejects_missing_skill_and_links() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("source");
        std::fs::create_dir_all(&src).unwrap();
        assert!(digest_package(&src).is_err());
        std::fs::write(src.join("SKILL.md"), "# Demo").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(src.join("SKILL.md"), src.join("link")).unwrap();
            assert!(digest_package(&src).unwrap_err().contains("SYMLINK"));
        }
    }

    #[test]
    fn agy_deploy_copy_is_byte_identical_and_no_link_follow() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("source");
        std::fs::create_dir_all(src.join("references")).unwrap();
        std::fs::write(src.join("SKILL.md"), "# Demo").unwrap();
        std::fs::write(src.join("references/probe.txt"), "A1").unwrap();
        let dest = t.path().join("dest");
        copy_package(&src, &dest).unwrap();
        assert_eq!(
            digest_package(&src).unwrap(),
            digest_package(&dest).unwrap()
        );
    }
}
