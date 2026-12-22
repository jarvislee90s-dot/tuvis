use super::types::Manifest;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Mutex, OnceLock,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreEntry {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub version: String,
    pub description: Option<String>,
    pub tags: Option<Vec<String>>,
    pub github_repo: Option<String>,
    pub installed: bool,
    pub featured: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreIndex {
    pub version: String,
    pub updated: String,
    pub entries: Vec<StoreEntry>,
}

fn store_path_at(home: &Path) -> PathBuf {
    home.join(".tuvis/store/index.json")
}

fn store_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

enum IndexMutation {
    Write(StoreIndex),
    Delete,
    NoOp,
}

fn unique_store_temp_name() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(".index.json.tmp.{}.{}.{}", std::process::id(), seq, nanos)
}

fn read_strict_bytes(path: &Path) -> Result<Option<(Vec<u8>, std::fs::Permissions)>, String> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("STORE_INDEX_READ_FAIL: 读取商店索引状态失败: {e}")),
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(
                    "STORE_INDEX_UNSAFE_PATH: store/index.json 不是普通文件，已拒绝修改".into(),
                );
            }
            let bytes = std::fs::read(path)
                .map_err(|e| format!("STORE_INDEX_READ_FAIL: 读取商店索引状态失败: {e}"))?;
            Ok(Some((bytes, meta.permissions())))
        }
    }
}

#[cfg(windows)]
fn atomic_replace_store_file(
    tmp_path: &Path,
    target_path: &Path,
    target_existed: bool,
) -> Result<(), String> {
    if !target_existed {
        return std::fs::rename(tmp_path, target_path)
            .map_err(|e| format!("STORE_INDEX_REPLACE_FAIL: 替换商店索引失败: {e}"));
    }
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{ReplaceFileW, REPLACE_FILE_FLAGS};
    let mut dst_w: Vec<u16> = target_path.as_os_str().encode_wide().collect();
    dst_w.push(0);
    let mut src_w: Vec<u16> = tmp_path.as_os_str().encode_wide().collect();
    src_w.push(0);
    unsafe {
        ReplaceFileW(
            PCWSTR(dst_w.as_ptr()),
            PCWSTR(src_w.as_ptr()),
            PCWSTR::null(),
            REPLACE_FILE_FLAGS(0),
            None,
            None,
        )
    }
    .map_err(|e| format!("STORE_INDEX_REPLACE_FAIL: 替换商店索引失败: {e}"))
}

#[cfg(not(windows))]
fn atomic_replace_store_file(
    tmp_path: &Path,
    target_path: &Path,
    _target_existed: bool,
) -> Result<(), String> {
    std::fs::rename(tmp_path, target_path)
        .map_err(|e| format!("STORE_INDEX_REPLACE_FAIL: 替换商店索引失败: {e}"))?;
    if let Some(parent) = target_path.parent() {
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}

fn mutate_store_index_at(
    home: &Path,
    mutator: impl FnOnce(Option<StoreIndex>) -> Result<IndexMutation, String>,
) -> Result<(), String> {
    let _guard = store_lock().lock().unwrap_or_else(|e| e.into_inner());
    let path = store_path_at(home);
    let baseline = read_strict_bytes(&path)?;
    let parsed_opt = match baseline {
        Some((ref bytes, _)) => {
            let idx: StoreIndex = serde_json::from_slice(bytes)
                .map_err(|e| format!("STORE_INDEX_CORRUPT: 无法解析 store/index.json: {e}"))?;
            Some(idx)
        }
        None => None,
    };

    let mutation = mutator(parsed_opt)?;
    let new_index = match mutation {
        IndexMutation::NoOp => return Ok(()),
        IndexMutation::Delete => {
            let current_after = read_strict_bytes(&path)?;
            if current_after.as_ref().map(|(b, _)| b.as_slice())
                != baseline.as_ref().map(|(b, _)| b.as_slice())
            {
                return Err(
                    "STORE_INDEX_CONFLICT: store/index.json 在操作期间被外部修改，已保留外部变更"
                        .into(),
                );
            }
            if baseline.is_some() {
                std::fs::remove_file(&path)
                    .map_err(|e| format!("STORE_INDEX_DELETE_FAIL: 删除商店索引失败: {e}"))?;
                #[cfg(not(windows))]
                if let Some(parent) = path.parent() {
                    if let Ok(dir) = std::fs::File::open(parent) {
                        let _ = dir.sync_all();
                    }
                }
            }
            return Ok(());
        }
        IndexMutation::Write(idx) => idx,
    };

    let parent = path
        .parent()
        .ok_or_else(|| "STORE_INDEX_INVALID_PATH: store/index.json 缺少父目录".to_string())?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;

    let json = serde_json::to_string_pretty(&new_index).map_err(|e| e.to_string())?;
    let json_bytes = json.as_bytes();

    let tmp_name = run_store_hook(StoreHookPoint::OverrideTempName, &path)?
        .unwrap_or_else(unique_store_temp_name);
    let tmp_path = parent.join(tmp_name);

    let mut tmp_file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|e| {
            format!(
                "STORE_INDEX_TEMP_SLOT_BUSY: 无法排他创建临时索引文件 {}: {e}",
                tmp_path.display()
            )
        })?;

    let write_res = (|| -> Result<(), String> {
        let half = json_bytes.len() / 2;
        tmp_file
            .write_all(&json_bytes[..half])
            .map_err(|e| format!("STORE_INDEX_WRITE_FAIL: 写入商店索引失败: {e}"))?;
        run_store_hook(StoreHookPoint::AfterPartialWrite, &tmp_path)?;
        tmp_file
            .write_all(&json_bytes[half..])
            .map_err(|e| format!("STORE_INDEX_WRITE_FAIL: 写入商店索引失败: {e}"))?;
        run_store_hook(StoreHookPoint::BeforeSync, &tmp_path)?;
        tmp_file
            .sync_all()
            .map_err(|e| format!("STORE_INDEX_SYNC_FAIL: 刷盘商店索引失败: {e}"))?;
        drop(tmp_file);
        if let Some((_, ref perms)) = baseline {
            std::fs::set_permissions(&tmp_path, perms.clone())
                .map_err(|e| format!("STORE_INDEX_PERM_FAIL: 同步商店索引权限失败: {e}"))?;
        }
        let current_before_replace = read_strict_bytes(&path)?;
        if current_before_replace.as_ref().map(|(b, _)| b.as_slice())
            != baseline.as_ref().map(|(b, _)| b.as_slice())
        {
            return Err(
                "STORE_INDEX_CONFLICT: store/index.json 在写入期间被外部修改，已保留外部变更"
                    .into(),
            );
        }
        run_store_hook(StoreHookPoint::BeforeReplace, &tmp_path)?;
        atomic_replace_store_file(&tmp_path, &path, baseline.is_some())?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }

    run_store_hook(StoreHookPoint::AfterReplace, &path)?;
    Ok(())
}

pub fn read_index() -> Result<serde_json::Value, String> {
    let idx = read_index_at(&dirs::home_dir().unwrap_or_default())?;
    serde_json::to_value(&idx).map_err(|e| e.to_string())
}

pub(crate) fn read_index_at(home: &Path) -> Result<StoreIndex, String> {
    let path = store_path_at(home);
    let Some((bytes, _)) = read_strict_bytes(&path)? else {
        return Ok(StoreIndex {
            version: "1".into(),
            updated: chrono::Utc::now().to_rfc3339(),
            entries: vec![],
        });
    };
    serde_json::from_slice::<StoreIndex>(&bytes)
        .map_err(|e| format!("STORE_INDEX_CORRUPT: 无法解析 store/index.json: {e}"))
}

pub fn add_entry(manifest: &Manifest) -> Result<(), String> {
    add_entry_at(&dirs::home_dir().unwrap_or_default(), manifest)
}

pub fn add_entry_at(home: &Path, manifest: &Manifest) -> Result<(), String> {
    mutate_store_index_at(home, |existing| {
        let mut index = existing.unwrap_or_else(|| StoreIndex {
            version: "1".into(),
            updated: String::new(),
            entries: vec![],
        });
        let entry = StoreEntry {
            id: manifest.common.id.clone(),
            name: manifest.common.name.clone(),
            kind: format!("{:?}", manifest.common.kind).to_lowercase(),
            version: manifest.common.version.clone(),
            description: manifest.common.description.clone(),
            tags: manifest.common.tags.clone(),
            github_repo: manifest.common.github_repo.clone(),
            installed: true,
            featured: false,
        };
        index.entries.retain(|e| e.id != entry.id);
        index.entries.push(entry);
        index.updated = chrono::Utc::now().to_rfc3339();
        Ok(IndexMutation::Write(index))
    })
}

/// K04：基于预检快照的原子校验写入，防止快照后、写入前同 ID 条目被外部修改而静默覆盖。
pub(crate) fn add_entry_verified_at(
    home: &Path,
    manifest: &Manifest,
    prev_existed: bool,
    prev_entry_json: Option<&str>,
) -> Result<(), String> {
    let prev_entry: Option<StoreEntry> = match prev_entry_json {
        Some(raw) => Some(
            serde_json::from_str(raw)
                .map_err(|e| format!("STORE_INDEX_CORRUPT: 预检旧条目解析失败: {e}"))?,
        ),
        None => None,
    };
    mutate_store_index_at(home, |existing| {
        let mut index = match existing {
            None => {
                if prev_existed {
                    return Err(
                        "STORE_INDEX_CONFLICT: store/index.json missing since snapshot; preserving"
                            .into(),
                    );
                }
                StoreIndex {
                    version: "1".into(),
                    updated: String::new(),
                    entries: vec![],
                }
            }
            Some(idx) => {
                let current = idx.entries.iter().find(|e| e.id == manifest.common.id);
                if current != prev_entry.as_ref() {
                    return Err(format!(
                        "STORE_INDEX_CONFLICT: store/index.json entry {} modified externally since snapshot; preserving",
                        manifest.common.id
                    ));
                }
                idx
            }
        };
        let entry = StoreEntry {
            id: manifest.common.id.clone(),
            name: manifest.common.name.clone(),
            kind: format!("{:?}", manifest.common.kind).to_lowercase(),
            version: manifest.common.version.clone(),
            description: manifest.common.description.clone(),
            tags: manifest.common.tags.clone(),
            github_repo: manifest.common.github_repo.clone(),
            installed: true,
            featured: false,
        };
        index.entries.retain(|e| e.id != entry.id);
        index.entries.push(entry);
        index.updated = chrono::Utc::now().to_rfc3339();
        Ok(IndexMutation::Write(index))
    })
}

/// 读取指定 entry_id 在 store/index.json 中的原始状态：(文件是否原已存在, 原条目 JSON)。
pub(crate) fn snapshot_entry_at(
    home: &Path,
    entry_id: &str,
) -> Result<(bool, Option<String>), String> {
    let path = store_path_at(home);
    let Some((bytes, _)) = read_strict_bytes(&path)? else {
        return Ok((false, None));
    };
    let index: StoreIndex = serde_json::from_slice(&bytes)
        .map_err(|e| format!("STORE_INDEX_CORRUPT: 无法解析 store/index.json: {e}"))?;
    let prev = index
        .entries
        .into_iter()
        .find(|e| e.id == entry_id)
        .map(|e| serde_json::to_string(&e))
        .transpose()
        .map_err(|e| e.to_string())?;
    Ok((true, prev))
}

pub(crate) fn entry_json_from_manifest(manifest: &Manifest) -> Result<String, String> {
    let entry = StoreEntry {
        id: manifest.common.id.clone(),
        name: manifest.common.name.clone(),
        kind: format!("{:?}", manifest.common.kind).to_lowercase(),
        version: manifest.common.version.clone(),
        description: manifest.common.description.clone(),
        tags: manifest.common.tags.clone(),
        github_repo: manifest.common.github_repo.clone(),
        installed: true,
        featured: false,
    };
    serde_json::to_string(&entry).map_err(|e| e.to_string())
}

/// J06 精确条目级验证回滚：
/// 当前 == 旧态 -> 索引不动；
/// 当前 == 本次预期新态 -> 仅恢复该条目，保留其他条目；
/// 其余或无法核实 -> 保留现场并报错冲突。
pub(crate) fn rollback_entry_verified_at(
    home: &Path,
    entry_id: &str,
    prev_existed: bool,
    prev_entry_json: Option<&str>,
    expected_new_entry_json: Option<&str>,
) -> Result<(), String> {
    let expected_new: Option<StoreEntry> = match expected_new_entry_json {
        Some(raw) => Some(
            serde_json::from_str(raw)
                .map_err(|e| format!("STORE_INDEX_CORRUPT: 预期新条目解析失败: {e}"))?,
        ),
        None => None,
    };
    let prev_entry: Option<StoreEntry> = match prev_entry_json {
        Some(raw) => Some(
            serde_json::from_str(raw)
                .map_err(|e| format!("STORE_INDEX_CORRUPT: 回滚旧条目解析失败: {e}"))?,
        ),
        None => None,
    };

    mutate_store_index_at(home, |existing| {
        match existing {
            None => {
                // 索引文件不存在：仅当原本也不存在时认定为“当前 == 旧态（未写入）”
                if !prev_existed {
                    return Ok(IndexMutation::NoOp);
                }
                Err("STORE_INDEX_CONFLICT: store/index.json missing during verified rollback; preserving".into())
            }
            Some(mut index) => {
                let current_entry = index.entries.iter().find(|e| e.id == entry_id).cloned();
                // 1) 当前 == 旧态 -> 索引不动
                if current_entry.as_ref() == prev_entry.as_ref() {
                    return Ok(IndexMutation::NoOp);
                }
                // 2) 当前 == 本次预期新态 -> 仅恢复该条目，保留其他条目
                let Some(ref exp_new) = expected_new else {
                    return Err(format!(
                        "STORE_INDEX_CONFLICT: missing expected new StoreIndex entry for {entry_id}; preserving"
                    ));
                };
                if current_entry.as_ref() == Some(exp_new) {
                    index.entries.retain(|e| e.id != entry_id);
                    if let Some(prev) = prev_entry.clone() {
                        index.entries.push(prev);
                    }
                    if !prev_existed && index.entries.is_empty() {
                        return Ok(IndexMutation::Delete);
                    }
                    index.updated = chrono::Utc::now().to_rfc3339();
                    return Ok(IndexMutation::Write(index));
                }
                // 3) 其余情况（被外部修改成其他版本等） -> 保留现场及日志，报告冲突
                Err(format!(
                    "STORE_INDEX_CONFLICT: store/index.json entry {entry_id} modified externally; preserving"
                ))
            }
        }
    })
}

/// 条目级回滚 store/index.json：不覆盖索引中的其他外部变更条目。
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn rollback_entry_at(
    home: &Path,
    entry_id: &str,
    prev_existed: bool,
    prev_entry_json: Option<&str>,
) -> Result<(), String> {
    mutate_store_index_at(home, |existing| {
        if !prev_existed {
            let Some(mut index) = existing else {
                return Ok(IndexMutation::NoOp);
            };
            index.entries.retain(|e| e.id != entry_id);
            if index.entries.is_empty() {
                return Ok(IndexMutation::Delete);
            }
            index.updated = chrono::Utc::now().to_rfc3339();
            return Ok(IndexMutation::Write(index));
        }

        let Some(mut index) = existing else {
            return Err("STORE_INDEX_MISSING: 回滚时 store/index.json 意外缺失".into());
        };
        index.entries.retain(|e| e.id != entry_id);
        if let Some(raw) = prev_entry_json {
            let prev_entry: StoreEntry = serde_json::from_str(raw)
                .map_err(|e| format!("STORE_INDEX_CORRUPT: 回滚条目解析失败: {e}"))?;
            index.entries.push(prev_entry);
        }
        index.updated = chrono::Utc::now().to_rfc3339();
        Ok(IndexMutation::Write(index))
    })
}

pub fn remove_entry(id: &str) -> Result<(), String> {
    remove_entry_at(&dirs::home_dir().unwrap_or_default(), id)
}

pub fn remove_entry_at(home: &Path, id: &str) -> Result<(), String> {
    mutate_store_index_at(home, |existing| {
        let Some(mut index) = existing else {
            return Ok(IndexMutation::NoOp);
        };
        if let Some(entry) = index.entries.iter_mut().find(|e| e.id == id) {
            entry.installed = false;
        }
        index.updated = chrono::Utc::now().to_rfc3339();
        Ok(IndexMutation::Write(index))
    })
}

/// K04：基于预检快照的原子校验移除，防止快照后、移除前同 ID 条目被外部修改而静默覆盖。
pub(crate) fn remove_entry_verified_at(
    home: &Path,
    id: &str,
    prev_existed: bool,
    prev_entry_json: Option<&str>,
) -> Result<(), String> {
    let prev_entry: Option<StoreEntry> = match prev_entry_json {
        Some(raw) => Some(
            serde_json::from_str(raw)
                .map_err(|e| format!("STORE_INDEX_CORRUPT: 预检旧条目解析失败: {e}"))?,
        ),
        None => None,
    };
    mutate_store_index_at(home, |existing| {
        let Some(mut index) = existing else {
            if prev_existed {
                return Err(
                    "STORE_INDEX_CONFLICT: store/index.json missing since snapshot; preserving"
                        .into(),
                );
            }
            return Ok(IndexMutation::NoOp);
        };
        let current = index.entries.iter().find(|e| e.id == id);
        if current != prev_entry.as_ref() {
            return Err(format!(
                "STORE_INDEX_CONFLICT: store/index.json entry {id} modified externally since snapshot; preserving"
            ));
        }
        if let Some(entry) = index.entries.iter_mut().find(|e| e.id == id) {
            entry.installed = false;
        }
        index.updated = chrono::Utc::now().to_rfc3339();
        Ok(IndexMutation::Write(index))
    })
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoreHookPoint {
    AfterPartialWrite,
    BeforeSync,
    BeforeReplace,
    AfterReplace,
    OverrideTempName,
}

#[cfg(test)]
thread_local! {
    static STORE_HOOK: std::cell::RefCell<Option<Box<dyn FnMut(StoreHookPoint, &Path) -> Result<Option<String>, String>>>> =
        std::cell::RefCell::new(None);
}

#[cfg(test)]
pub(crate) fn set_store_hook_for_test(
    hook: Option<Box<dyn FnMut(StoreHookPoint, &Path) -> Result<Option<String>, String>>>,
) {
    STORE_HOOK.with(|slot| *slot.borrow_mut() = hook);
}

#[cfg(test)]
fn run_store_hook(point: StoreHookPoint, target: &Path) -> Result<Option<String>, String> {
    STORE_HOOK.with(|slot| {
        if let Some(cb) = slot.borrow_mut().as_mut() {
            return cb(point, target);
        }
        Ok(None)
    })
}

#[cfg(not(test))]
#[allow(dead_code)]
enum StoreHookPoint {
    AfterPartialWrite,
    BeforeSync,
    BeforeReplace,
    AfterReplace,
    OverrideTempName,
}

#[cfg(not(test))]
fn run_store_hook(_point: StoreHookPoint, _target: &Path) -> Result<Option<String>, String> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::manifest::types::{Kind, ManifestCommon};

    fn make_manifest(id: &str, version: &str) -> Manifest {
        Manifest {
            common: ManifestCommon {
                id: id.to_string(),
                name: format!("Name {id}"),
                version: version.to_string(),
                kind: Kind::Skill,
                description: Some(format!("Desc {id}")),
                author: None,
                homepage: None,
                icon_url: None,
                tags: Some(vec!["tag1".to_string(), "tag2".to_string()]),
                min_runtime: None,
                github_repo: Some(format!("owner/{id}")),
                permissions: None,
                compatibility: None,
            },
            skill: None,
            mcp: None,
            plugin: None,
        }
    }

    #[test]
    fn agy_r6_j02_write_uses_unique_temp_file_and_preserves_original_on_overwrite_failure() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();

        add_entry_at(home, &make_manifest("a", "1.0.0")).unwrap();
        add_entry_at(home, &make_manifest("b", "1.0.0")).unwrap();

        let path = store_path_at(home);
        let original_bytes = std::fs::read(&path).unwrap();

        // 将正式 index.json 设为只读，模拟覆写失败场景
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms).unwrap();

        let upgrade_res = add_entry_at(home, &make_manifest("a", "2.0.0"));

        // 恢复写权限以便 tempdir 正常清理
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644));
        }

        if upgrade_res.is_err() {
            // 若写入失败，原文件字节必须完整保留，不得被截断或损坏
            let after_bytes = std::fs::read(&path).unwrap();
            assert_eq!(after_bytes, original_bytes);
            let idx = read_index_at(home).unwrap();
            assert_eq!(idx.entries.len(), 2);
            assert_eq!(
                idx.entries.iter().find(|e| e.id == "a").unwrap().version,
                "1.0.0"
            );
            assert_eq!(
                idx.entries.iter().find(|e| e.id == "b").unwrap().version,
                "1.0.0"
            );
        }

        // 源码契约：store.rs 生产代码必须使用同目录唯一临时文件（create_new(true)）+ sync_all 原子替换，
        // 不得直接 std::fs::write(&path, json) 覆盖正式索引文件。
        let src = include_str!("store.rs");
        let prod_src = src.split("#[cfg(test)]").next().unwrap_or(src);
        assert!(
            !prod_src.contains("std::fs::write(&path"),
            "J02 缺陷：store.rs 仍直接调用 std::fs::write(&path, ...)，写入中断会破坏整份 index.json"
        );
        assert!(
            prod_src.contains("create_new(true)") && prod_src.contains("sync_all"),
            "J02 契约：store.rs 必须使用 create_new(true) 唯一临时文件 + sync_all + 原子 rename 写入 index.json"
        );
    }

    #[test]
    fn agy_r6_j02_missing_index_creates_on_add_and_is_idempotent_on_remove() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let path = store_path_at(home);

        assert!(!path.exists());
        remove_entry_at(home, "nonexistent").unwrap();
        assert!(
            !path.exists(),
            "remove_entry_at 对缺失索引应幂等且不新建文件"
        );

        add_entry_at(home, &make_manifest("a", "1.0.0")).unwrap();
        assert!(path.exists());
        let idx = read_index_at(home).unwrap();
        assert_eq!(idx.entries.len(), 1);
        assert_eq!(idx.entries[0].id, "a");
        assert!(idx.entries[0].installed);
    }

    #[test]
    fn agy_r6_j02_corrupt_index_rejected_without_rebuilding_or_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let path = store_path_at(home);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();

        let corrupt_bytes = b"{not-valid-json!!!";
        std::fs::write(&path, corrupt_bytes).unwrap();

        assert!(add_entry_at(home, &make_manifest("a", "1.0.0")).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), corrupt_bytes);

        assert!(remove_entry_at(home, "a").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), corrupt_bytes);

        assert!(rollback_entry_at(home, "a", true, None).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), corrupt_bytes);

        assert!(rollback_entry_at(home, "a", false, None).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), corrupt_bytes);
    }

    #[test]
    fn agy_r6_j02_remove_entry_preserves_other_entries_and_installed_false() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();

        add_entry_at(home, &make_manifest("a", "1.0.0")).unwrap();
        add_entry_at(home, &make_manifest("b", "1.0.0")).unwrap();

        remove_entry_at(home, "a").unwrap();

        let idx = read_index_at(home).unwrap();
        assert_eq!(idx.entries.len(), 2);

        let a = idx.entries.iter().find(|e| e.id == "a").unwrap();
        assert!(!a.installed);
        assert_eq!(a.version, "1.0.0");

        let b = idx.entries.iter().find(|e| e.id == "b").unwrap();
        assert!(b.installed);
        assert_eq!(b.version, "1.0.0");
        assert_eq!(b.description.as_deref(), Some("Desc b"));
        assert_eq!(
            b.tags.as_deref(),
            Some(&["tag1".to_string(), "tag2".to_string()][..])
        );
    }

    #[cfg(unix)]
    #[test]
    fn agy_r6_j02_preserves_existing_file_permissions_on_atomic_replace() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let path = store_path_at(home);

        add_entry_at(home, &make_manifest("a", "1.0.0")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();

        add_entry_at(home, &make_manifest("a", "2.0.0")).unwrap();
        let mode_after_add = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode_after_add, 0o640,
            "更新 index.json 后必须保留原文件权限 0o640"
        );

        remove_entry_at(home, "a").unwrap();
        let mode_after_remove = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode_after_remove, 0o640,
            "移除条目更新 index.json 后必须保留原文件权限 0o640"
        );
    }

    #[test]
    fn agy_r6_j02_rollback_preserves_external_entries() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();

        add_entry_at(home, &make_manifest("a", "1.0.0")).unwrap();
        let (prev_existed, prev_json) = snapshot_entry_at(home, "a").unwrap();
        assert!(prev_existed);
        assert!(prev_json.is_some());

        add_entry_at(home, &make_manifest("a", "2.0.0")).unwrap();
        // 模拟外部并发写入了条目 B
        add_entry_at(home, &make_manifest("b", "1.0.0")).unwrap();

        rollback_entry_at(home, "a", prev_existed, prev_json.as_deref()).unwrap();

        let idx = read_index_at(home).unwrap();
        assert_eq!(idx.entries.len(), 2);
        assert_eq!(
            idx.entries.iter().find(|e| e.id == "a").unwrap().version,
            "1.0.0"
        );
        assert_eq!(
            idx.entries.iter().find(|e| e.id == "b").unwrap().version,
            "1.0.0"
        );
    }

    struct StoreHookReset;
    impl Drop for StoreHookReset {
        fn drop(&mut self) {
            set_store_hook_for_test(None);
        }
    }

    #[test]
    fn agy_r6_j02_fault_injections_partial_write_sync_replace_slot_and_concurrent_edit() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let mf_a1 = make_manifest("a", "1.0.0");
        let mf_b1 = make_manifest("b", "1.0.0");
        let mf_a2 = make_manifest("a", "2.0.0");
        add_entry_at(home, &mf_a1).unwrap();
        add_entry_at(home, &mf_b1).unwrap();

        let idx_path = store_path_at(home);
        let baseline_bytes = std::fs::read(&idx_path).unwrap();

        // 1) 临时文件半写中断：正式文件字节不变，临时文件已清理
        {
            let _reset = StoreHookReset;
            set_store_hook_for_test(Some(Box::new(|pt, _| {
                if pt == StoreHookPoint::AfterPartialWrite {
                    return Err("SIM_PARTIAL_WRITE_FAIL".into());
                }
                Ok(None)
            })));
            let err = add_entry_at(home, &mf_a2).unwrap_err();
            assert!(err.contains("SIM_PARTIAL_WRITE_FAIL"), "{err}");
            assert_eq!(std::fs::read(&idx_path).unwrap(), baseline_bytes);
        }

        // 2) 同步失败：正式文件不变
        {
            let _reset = StoreHookReset;
            set_store_hook_for_test(Some(Box::new(|pt, _| {
                if pt == StoreHookPoint::BeforeSync {
                    return Err("SIM_SYNC_FAIL".into());
                }
                Ok(None)
            })));
            let err = remove_entry_at(home, "a").unwrap_err();
            assert!(err.contains("SIM_SYNC_FAIL"), "{err}");
            assert_eq!(std::fs::read(&idx_path).unwrap(), baseline_bytes);
        }

        // 3) 替换前失败：正式文件不变
        {
            let _reset = StoreHookReset;
            set_store_hook_for_test(Some(Box::new(|pt, _| {
                if pt == StoreHookPoint::BeforeReplace {
                    return Err("SIM_REPLACE_FAIL".into());
                }
                Ok(None)
            })));
            let err = add_entry_at(home, &mf_a2).unwrap_err();
            assert!(err.contains("SIM_REPLACE_FAIL"), "{err}");
            assert_eq!(std::fs::read(&idx_path).unwrap(), baseline_bytes);
        }

        // 4) 槽位被他人临时文件占用：拒绝写入且不得删除他人临时文件
        {
            let occupied_name = ".index.json.tmp.other_proc".to_string();
            let occupied_path = idx_path.parent().unwrap().join(&occupied_name);
            std::fs::write(&occupied_path, "other-proc-temp").unwrap();
            let _reset = StoreHookReset;
            let name_clone = occupied_name.clone();
            set_store_hook_for_test(Some(Box::new(move |pt, _| {
                if pt == StoreHookPoint::OverrideTempName {
                    return Ok(Some(name_clone.clone()));
                }
                Ok(None)
            })));
            let err = add_entry_at(home, &mf_a2).unwrap_err();
            assert!(err.contains("STORE_INDEX_TEMP_SLOT_BUSY"), "{err}");
            assert_eq!(
                std::fs::read_to_string(&occupied_path).unwrap(),
                "other-proc-temp"
            );
            let _ = std::fs::remove_file(&occupied_path);
        }

        // 5) 写入期间另一条目被外部修改：拒绝覆盖并保留外部修改
        {
            let _reset = StoreHookReset;
            let idx_path_clone = idx_path.clone();
            set_store_hook_for_test(Some(Box::new(move |pt, _| {
                if pt == StoreHookPoint::BeforeSync {
                    // 模拟外部进程在此时直接更新正式文件（如新增 c 条目）
                    let mut ext_idx: StoreIndex =
                        serde_json::from_slice(&std::fs::read(&idx_path_clone).unwrap()).unwrap();
                    ext_idx.entries.push(StoreEntry {
                        id: "c".into(),
                        name: "c".into(),
                        kind: "skill".into(),
                        version: "9.9.9".into(),
                        description: None,
                        tags: None,
                        github_repo: None,
                        installed: true,
                        featured: false,
                    });
                    std::fs::write(
                        &idx_path_clone,
                        serde_json::to_string_pretty(&ext_idx).unwrap(),
                    )
                    .unwrap();
                }
                Ok(None)
            })));
            let err = add_entry_at(home, &mf_a2).unwrap_err();
            assert!(err.contains("STORE_INDEX_CONFLICT"), "{err}");
            let cur = read_index_at(home).unwrap();
            assert!(cur
                .entries
                .iter()
                .any(|e| e.id == "c" && e.version == "9.9.9"));
            assert_eq!(
                cur.entries.iter().find(|e| e.id == "a").unwrap().version,
                "1.0.0"
            );
        }

        // 6) 替换后进程退出：正式文件已是完整可解析的新版
        {
            let _reset = StoreHookReset;
            set_store_hook_for_test(Some(Box::new(|pt, _| {
                if pt == StoreHookPoint::AfterReplace {
                    return Err("SIM_AFTER_REPLACE_EXIT".into());
                }
                Ok(None)
            })));
            let err = add_entry_at(home, &mf_a2).unwrap_err();
            assert!(err.contains("SIM_AFTER_REPLACE_EXIT"), "{err}");
            let cur = read_index_at(home).unwrap();
            assert_eq!(
                cur.entries.iter().find(|e| e.id == "a").unwrap().version,
                "2.0.0"
            );
            assert!(cur.entries.iter().any(|e| e.id == "b"));
            assert!(cur.entries.iter().any(|e| e.id == "c"));
        }
    }
}
