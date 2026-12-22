//! 已打开目录下的 Git 排除与发布回滚。
use super::*;

pub(in crate::remote::attachments::anchored) fn open_exclude_append(
    info: &File,
) -> io::Result<File> {
    open_relative(
        info,
        &component("exclude")?,
        libc::O_WRONLY | libc::O_APPEND | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        0,
    )
}

pub(in crate::remote::attachments::anchored) fn append_git_exclude(
    parent: &File,
    path: &Path,
    line: &str,
    verify: impl Fn() -> io::Result<()>,
) -> io::Result<()> {
    use std::io::Read;
    const MAX_EXCLUDE_BYTES: u64 = 1024 * 1024;
    static EXCLUDE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    #[cfg(test)]
    BEFORE_GIT.with(|h| {
        if let Some(f) = h.borrow_mut().take() {
            f()
        }
    });
    let _guard = EXCLUDE_LOCK
        .lock()
        .map_err(|_| io::Error::other("Git exclude lock poisoned"))?;
    verify()?;
    let name = component("exclude")?;
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    let mut file = match open_relative(parent, &name, flags, 0) {
        Err(e) if e.kind() == ErrorKind::NotFound => {
            verify()?;
            open_relative(parent, &name, flags | libc::O_CREAT | libc::O_EXCL, 0o600)?
        }
        result => result?,
    };
    let validate = || {
        verify()?;
        let current = path.symlink_metadata()?;
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.nlink() != 1
            || metadata.len() > MAX_EXCLUDE_BYTES
            || !current.is_file()
            || (current.dev(), current.ino()) != (metadata.dev(), metadata.ino())
        {
            return Err(io::Error::other("Git exclude identity changed"));
        }
        Ok(())
    };
    validate()?;
    let mut existing = Vec::new();
    (&file)
        .take(MAX_EXCLUDE_BYTES + 1)
        .read_to_end(&mut existing)?;
    if existing.len() as u64 > MAX_EXCLUDE_BYTES
        || line != crate::remote::attachments::GIT_EXCLUDE_LINE
    {
        return Err(io::Error::other("unverified Git exclude"));
    }
    validate()?;
    if String::from_utf8_lossy(&existing)
        .lines()
        .any(|s| s.trim() == line)
    {
        return Ok(());
    }
    let held = file.try_clone()?;
    crate::remote::attachments::exclude_unix::append_exclude_rule(
        parent,
        &mut file,
        path,
        &existing,
        || {
            verify()?;
            let live = path.symlink_metadata()?;
            let original = held.metadata()?;
            if !live.is_file() || (live.dev(), live.ino()) != (original.dev(), original.ino()) {
                return Err(io::Error::other("Git exclude replaced"));
            }
            Ok(())
        },
    )
    .map_err(io::Error::other)?;
    verify()
}

// 公开文件名可能在比对后被替换。先独占移动到原受限暂存目录，复核后
// 仅在不可预测的新名字上删除；若移到外来文件，绝不覆盖同时出现的同名项。
pub(in crate::remote::attachments::anchored) fn quarantine(
    parent: &File,
    name: &str,
    file: &File,
    staging: &File,
) -> io::Result<()> {
    check_staging_permissions(staging)?;
    let original = component(name)?;
    let flags = libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let live = open_relative(parent, &original, flags, 0)?;
    if !same_file(&live, file)? {
        return Err(io::Error::other("attachment replaced"));
    }
    #[cfg(test)]
    BEFORE_REMOVE.with(|h| {
        if let Some(f) = h.borrow_mut().take() {
            f()
        }
    });
    let private = format!("{:032x}.rollback", rand::random::<u128>());
    let dest = component(&private)?;
    if !cfg!(any(
        target_vendor = "apple",
        all(target_os = "linux", target_env = "gnu")
    )) {
        return Err(io::Error::other("no exclusive rollback rename"));
    }
    move_exclusive(parent, &original, staging, &dest)?;
    if !open_relative(staging, &dest, flags, 0)
        .and_then(|f| same_file(&f, file))
        .unwrap_or(false)
    {
        #[cfg(test)]
        BEFORE_RESTORE.with(|hook| {
            if let Some(f) = hook.borrow_mut().take() {
                f()
            }
        });
        let _ = move_exclusive(staging, &dest, parent, &original);
        return Err(io::Error::other("attachment changed during rollback"));
    }
    check_staging_permissions(staging)?;
    cleanup(staging, &private, file)
}

#[cfg(test)]
thread_local! {
    static BEFORE_GIT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = Default::default();
    static BEFORE_RESTORE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = Default::default();
    static BEFORE_REMOVE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = Default::default();
}

#[cfg(test)]
#[test]
fn agy_p4_t19_f1_git_replaced() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    let git = root.join(".git");
    std::fs::create_dir_all(git.join("info")).unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/main").unwrap();
    let dirs = super::super::Directories::open(&root, "session").unwrap();
    let moved = root.join("moved");
    let to = moved.clone();
    BEFORE_GIT.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            std::fs::rename(git.join("info"), to).unwrap();
            std::fs::create_dir(git.join("info")).unwrap();
        }))
    });
    assert!(dirs.append_git_exclude(".tuvis-attachments/").is_err());
    assert!(!moved.join("exclude").exists());
}

#[cfg(test)]
#[test]
fn agy_p4_t19_f1_rollback_swapped() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    let dirs = super::super::Directories::open(&root, "session").unwrap();
    let mut staged = dirs.stage().unwrap();
    staged.publish("a").unwrap();
    let path = root.join(".tuvis-attachments/session/a");
    let p = path.clone();
    BEFORE_REMOVE.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            std::fs::rename(&p, p.with_extension("original")).unwrap();
            std::fs::write(p, b"foreign").unwrap();
        }))
    });
    let _ = dirs.rollback("a", &staged.file);
    assert_eq!(std::fs::read(path).unwrap(), b"foreign");
}

#[cfg(test)]
#[test]
fn agy_p4_t19_f1_rollback_restore_conflict() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    let dirs = super::super::Directories::open(&root, "session").unwrap();
    let mut staged = dirs.stage().unwrap();
    staged.publish("a").unwrap();
    let path = root.join(".tuvis-attachments/session/a");
    let p = path.clone();
    BEFORE_REMOVE.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            std::fs::rename(&p, p.with_extension("original")).unwrap();
            std::fs::write(p, b"foreign").unwrap();
        }))
    });
    let p = path.clone();
    BEFORE_RESTORE.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || std::fs::write(p, b"new").unwrap()))
    });
    assert!(dirs.rollback("a", &staged.file).is_err());
    assert_eq!(std::fs::read(path).unwrap(), b"new");
    let saved = std::fs::read_dir(root.join(".tuvis-attachments/.staging"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(std::fs::read(saved.path()).unwrap(), b"foreign");
}

#[cfg(test)]
#[test]
fn agy_p4_t19_f1_staging_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    let dirs = super::super::Directories::open(&root, "session").unwrap();
    let mut staged = dirs.stage().unwrap();
    staged.publish("a").unwrap();
    let staging = root.join(".tuvis-attachments/.staging");
    std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(dirs.rollback("a", &staged.file).is_err());
    assert!(root.join(".tuvis-attachments/session/a").is_file());
}
