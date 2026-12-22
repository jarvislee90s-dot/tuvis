//! Antigravity 全局 MCP 文件保真管理（R08–R09 / R4）。
//!
//! 契约：默认读写 `~/.gemini/config/mcp_config.json` 的 `mcpServers.<name>`；禁用设置
//! `disabled: true`，启用仅移除该键。编辑只合并显式提交字段，保留未修改环境、认证、
//! 工具限制与未知字段；脱敏占位不得写回；损坏 JSON 绝不覆盖。
//! 并发：写入前保存原始配置备份；Unix 路径用原子交换（macOS renamex_np / Linux
//! renameat2 RENAME_EXCHANGE）并在交换后核对被替换旧内容的摘要，检测到并发修改则
//! 交换回去，零覆盖外部更新；回读失败只在当前文件仍属于本次写入时恢复原始字节。
//! 前端返回最小必要 DTO，不透传 oauth/未知字段或环境变量真实值。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub fn config_path(home: &Path) -> PathBuf {
    home.join(".gemini").join("config").join("mcp_config.json")
}

/// 脱敏占位串（UI 回传时必须拒绝写回）。
pub const REDACTED_PLACEHOLDER: &str = "__TU_ANTIGRAVITY_REDACTED__";

pub fn is_redacted_placeholder(value: &Value) -> bool {
    match value {
        Value::String(s) => s == REDACTED_PLACEHOLDER || s.contains("••••"),
        Value::Array(items) => items.iter().any(is_redacted_placeholder),
        Value::Object(map) => map.values().any(is_redacted_placeholder),
        _ => false,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct McpFileRevision {
    pub path_kind: String,
    pub sha256: String,
    pub exists: bool,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in &d {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigPathKind {
    Absent,
    Regular,
}

/// 路径级安全检查：符号链接/非普通文件一律拒绝；仅 NotFound 视为不存在。
fn inspect_config_path(path: &Path) -> Result<ConfigPathKind, String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err("ANTIGRAVITY_MCP_UNSAFE_PATH: config path is a symlink; refusing modify".into())
        }
        Ok(meta) if !meta.is_file() => Err(
            "ANTIGRAVITY_MCP_UNSAFE_PATH: config path is not a regular file; refusing modify"
                .into(),
        ),
        Ok(_) => Ok(ConfigPathKind::Regular),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ConfigPathKind::Absent),
        Err(e) => Err(format!(
            "ANTIGRAVITY_MCP_READ_FAIL: config lstat failed: {e}"
        )),
    }
}

/// 严格读取：不存在返回 None；普通文件返回字节；符号链接/非普通文件/读取错误一律报错。
pub(crate) fn read_config_bytes_strict(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match inspect_config_path(path)? {
        ConfigPathKind::Absent => Ok(None),
        ConfigPathKind::Regular => std::fs::read(path)
            .map(Some)
            .map_err(|e| format!("ANTIGRAVITY_MCP_READ_FAIL: read failed: {e}")),
    }
}

pub fn read_revision_result(path: &Path) -> Result<McpFileRevision, String> {
    match inspect_config_path(path)? {
        ConfigPathKind::Absent => Ok(McpFileRevision {
            path_kind: "global".into(),
            sha256: String::new(),
            exists: false,
        }),
        ConfigPathKind::Regular => {
            let bytes = std::fs::read(path)
                .map_err(|e| format!("ANTIGRAVITY_MCP_READ_FAIL: read failed: {e}"))?;
            Ok(McpFileRevision {
                path_kind: "global".into(),
                sha256: sha256_hex(&bytes),
                exists: true,
            })
        }
    }
}

pub fn read_revision(path: &Path) -> McpFileRevision {
    read_revision_result(path).unwrap_or(McpFileRevision {
        path_kind: "global".into(),
        sha256: String::new(),
        exists: false,
    })
}

/// 保真启停纯核（任务书样例逐字）：只改已有对象的 `disabled` 键。
pub fn set_enabled(cfg: &mut Value, name: &str, enabled: bool) -> Result<(), String> {
    let entry = cfg
        .get_mut("mcpServers")
        .and_then(|m| m.get_mut(name))
        .and_then(Value::as_object_mut)
        .ok_or_else(|| "ANTIGRAVITY_MCP_NOT_FOUND: invalid server".to_string())?;
    if enabled {
        entry.remove("disabled");
    } else {
        entry.insert("disabled".into(), true.into());
    }
    Ok(())
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditPatch {
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Option<Vec<String>>,
    #[serde(default)]
    pub env: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub server_url: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub headers: Option<BTreeMap<String, String>>,
    /// 显式删除的环境变量键（未显式提交则保留原环境）。
    #[serde(default)]
    pub remove_env: Option<Vec<String>>,
    /// 显式删除的请求头键。
    #[serde(default)]
    pub remove_headers: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub enum McpOp {
    Create { name: String, server: EditPatch },
    Edit { name: String, patch: EditPatch },
    Enable { name: String },
    Disable { name: String },
    Remove { name: String },
}

/// 文件级保护：读取 + 解析 + 校验根类型。
pub fn parse_root(content: &str) -> Result<Value, String> {
    if content.starts_with('\u{feff}') {
        return Err("ANTIGRAVITY_MCP_BOM: config has BOM; reported only".into());
    }
    if content.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    let value: Value = serde_json::from_str(content).map_err(|e| {
        format!("ANTIGRAVITY_MCP_PARSE_JSON: parse failed, refusing overwrite: {e}")
    })?;
    if !value.is_object() {
        return Err("ANTIGRAVITY_MCP_ROOT_TYPE: root must be a JSON object".into());
    }
    Ok(value)
}

fn ensure_servers_mut(root: &mut Value) -> Result<&mut Map<String, Value>, String> {
    let obj = root
        .as_object_mut()
        .ok_or_else(|| "ANTIGRAVITY_MCP_ROOT_TYPE: root must be a JSON object".to_string())?;
    let servers = obj
        .entry("mcpServers".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    servers
        .as_object_mut()
        .ok_or_else(|| "ANTIGRAVITY_MCP_SERVERS_TYPE: mcpServers must be an object".to_string())
}

pub(crate) fn validate_server_value(entry: &Value) -> Result<(), String> {
    let obj = entry.as_object().ok_or_else(|| {
        "ANTIGRAVITY_MCP_INVALID_SERVER: server entry must be an object".to_string()
    })?;
    let has_url = obj
        .get("serverUrl")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
        || obj
            .get("url")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
    let has_stdio = obj
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if !has_url && !has_stdio {
        return Err("ANTIGRAVITY_MCP_MISSING_TRANSPORT: command or serverUrl/url required".into());
    }
    if let Some(auth) = obj.get("authProviderType").and_then(Value::as_str) {
        if auth.eq_ignore_ascii_case("oauth") && has_stdio {
            return Err("ANTIGRAVITY_MCP_OAUTH_CONFLICT: stdio server cannot declare oauth".into());
        }
    }
    Ok(())
}

fn validate_transport_only(entry: &Value) -> Result<(), String> {
    let obj = entry.as_object().ok_or_else(|| {
        "ANTIGRAVITY_MCP_INVALID_SERVER: server entry must be an object".to_string()
    })?;
    let has_url = obj
        .get("serverUrl")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
        || obj
            .get("url")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
    let has_stdio = obj
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if !has_url && !has_stdio {
        return Err("ANTIGRAVITY_MCP_MISSING_TRANSPORT: command or serverUrl/url required".into());
    }
    Ok(())
}

/// 编辑只合并显式提交字段；占位符拒绝；未知字段原样保留。
fn merge_patch(entry: &mut Map<String, Value>, patch: &EditPatch) -> Result<(), String> {
    let raw = serde_json::to_value(patch).map_err(|e| e.to_string())?;
    if is_redacted_placeholder(&raw) {
        return Err("ANTIGRAVITY_MCP_REDACTED_WRITEBACK: redacted placeholder rejected".into());
    }
    if let Some(cmd) = &patch.command {
        entry.insert("command".into(), Value::String(cmd.clone()));
    }
    if let Some(args) = &patch.args {
        entry.insert(
            "args".into(),
            Value::Array(args.iter().cloned().map(Value::String).collect()),
        );
    }
    if let Some(remove) = &patch.remove_env {
        if !remove.is_empty() {
            if let Some(obj) = entry.get_mut("env").and_then(Value::as_object_mut) {
                for key in remove {
                    obj.remove(key);
                }
            }
        }
    }
    if let Some(env) = &patch.env {
        let target = entry
            .entry("env".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(obj) = target.as_object_mut() {
            for (k, v) in env {
                obj.insert(k.clone(), Value::String(v.clone()));
            }
        } else {
            return Err("ANTIGRAVITY_MCP_INVALID_SERVER: env is not object".into());
        }
    }
    if let Some(cwd) = &patch.cwd {
        entry.insert("cwd".into(), Value::String(cwd.clone()));
    }
    if let Some(url) = &patch.server_url {
        entry.insert("serverUrl".into(), Value::String(url.clone()));
    }
    if let Some(url) = &patch.url {
        entry.insert("url".into(), Value::String(url.clone()));
    }
    if let Some(remove) = &patch.remove_headers {
        if !remove.is_empty() {
            if let Some(obj) = entry.get_mut("headers").and_then(Value::as_object_mut) {
                for key in remove {
                    obj.remove(key);
                }
            }
        }
    }
    if let Some(headers) = &patch.headers {
        let target = entry
            .entry("headers".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(obj) = target.as_object_mut() {
            for (k, v) in headers {
                obj.insert(k.clone(), Value::String(v.clone()));
            }
        } else {
            return Err("ANTIGRAVITY_MCP_INVALID_SERVER: headers is not object".into());
        }
    }
    Ok(())
}

pub(crate) fn apply_op(root: &mut Value, op: &McpOp) -> Result<(), String> {
    match op {
        McpOp::Create { name, server } => {
            if name.trim().is_empty() || name.contains(['/', '\\', '\0']) {
                return Err("ANTIGRAVITY_MCP_INVALID_NAME: invalid server name".into());
            }
            let servers = ensure_servers_mut(root)?;
            if servers.contains_key(name) {
                return Err(format!(
                    "ANTIGRAVITY_MCP_NAME_TAKEN: name taken, edit existing: {name}"
                ));
            }
            let mut entry = Map::new();
            merge_patch(&mut entry, server)?;
            let value = Value::Object(entry);
            validate_server_value(&value)?;
            servers.insert(name.clone(), value);
            Ok(())
        }
        McpOp::Edit { name, patch } => {
            let entry = ensure_servers_mut(root)?
                .get_mut(name)
                .and_then(Value::as_object_mut)
                .ok_or_else(|| format!("ANTIGRAVITY_MCP_NOT_FOUND: server missing: {name}"))?;
            if validate_transport_only(&Value::Object(entry.clone())).is_err() {
                return Err(
                    "ANTIGRAVITY_MCP_INVALID_SERVER: existing entry invalid; read-only until fixed manually"
                        .into(),
                );
            }
            merge_patch(entry, patch)?;
            validate_transport_only(&Value::Object(entry.clone()))?;
            Ok(())
        }
        McpOp::Enable { name } | McpOp::Disable { name } => {
            let entry = ensure_servers_mut(root)?
                .get(name)
                .ok_or_else(|| format!("ANTIGRAVITY_MCP_NOT_FOUND: server missing: {name}"))?;
            if validate_transport_only(entry).is_err() {
                return Err(
                    "ANTIGRAVITY_MCP_INVALID_SERVER: existing entry invalid; read-only until fixed manually"
                        .into(),
                );
            }
            set_enabled(root, name, matches!(op, McpOp::Enable { .. }))
        }
        McpOp::Remove { name } => {
            let servers = ensure_servers_mut(root)?;
            let entry = servers
                .get(name)
                .ok_or_else(|| format!("ANTIGRAVITY_MCP_NOT_FOUND: server missing: {name}"))?;
            if validate_transport_only(entry).is_err() {
                return Err(
                    "ANTIGRAVITY_MCP_INVALID_SERVER: existing entry invalid; read-only until fixed manually"
                        .into(),
                );
            }
            servers.remove(name);
            Ok(())
        }
    }
}

/// 写入前先保留在受管目录中的可恢复原始配置。
pub fn backup_path_for(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("mcp_config.json");
    path.with_file_name(format!(".{name}.tuvis-backup"))
}

fn lock_for(path: &Path) -> Result<std::fs::File, String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("ANTIGRAVITY_MCP_MKDIR: mkdir failed: {e}"))?;
    let lock_path = parent.join(".tuvis-mcp.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(&lock_path)
        .map_err(|e| format!("ANTIGRAVITY_MCP_LOCK_FAIL: lock open failed: {e}"))?;
    use fs2::FileExt;
    file.lock_exclusive()
        .map_err(|e| format!("ANTIGRAVITY_MCP_LOCK_FAIL: lock failed: {e}"))?;
    Ok(file)
}

fn is_readonly_file(path: &Path) -> Result<bool, String> {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => {
            return Err(format!(
                "ANTIGRAVITY_MCP_READ_FAIL: readonly metadata failed: {e}"
            ))
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o222 == 0 {
            return Ok(true);
        }
    }
    Ok(meta.permissions().readonly())
}

fn atomic_temp_path(path: &Path) -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("mcp_config.json");
    path.with_file_name(format!(".{name}.tuvis-tmp-{}-{nonce}", std::process::id()))
}

#[cfg(target_os = "macos")]
fn atomic_exchange(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let ca =
        CString::new(a.as_os_str().as_bytes()).map_err(|_| std::io::Error::other("nul path"))?;
    let cb =
        CString::new(b.as_os_str().as_bytes()).map_err(|_| std::io::Error::other("nul path"))?;
    let rc = unsafe { libc::renamex_np(ca.as_ptr(), cb.as_ptr(), libc::RENAME_SWAP) };
    if rc == 0 {
        Ok(true)
    } else {
        let e = std::io::Error::last_os_error();
        if matches!(
            e.raw_os_error(),
            Some(libc::EINVAL) | Some(libc::ENOTSUP) | Some(libc::ENOSYS)
        ) {
            Ok(false)
        } else {
            Err(e)
        }
    }
}

#[cfg(target_os = "linux")]
fn atomic_exchange(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let ca =
        CString::new(a.as_os_str().as_bytes()).map_err(|_| std::io::Error::other("nul path"))?;
    let cb =
        CString::new(b.as_os_str().as_bytes()).map_err(|_| std::io::Error::other("nul path"))?;
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            ca.as_ptr(),
            libc::AT_FDCWD,
            cb.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    if rc == 0 {
        Ok(true)
    } else {
        let e = std::io::Error::last_os_error();
        if matches!(
            e.raw_os_error(),
            Some(libc::EINVAL) | Some(libc::ENOTSUP) | Some(libc::ENOSYS)
        ) {
            Ok(false)
        } else {
            Err(e)
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
#[allow(dead_code)]
fn atomic_exchange(_a: &Path, _b: &Path) -> std::io::Result<bool> {
    Ok(false)
}

#[cfg(target_os = "windows")]
fn replace_existing_with_backup(
    target: &Path,
    replacement: &Path,
    old_slot: &Path,
) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{ReplaceFileW, REPLACE_FILE_FLAGS};
    let wide = |path: &Path| -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    };
    let target_w = wide(target);
    let replacement_w = wide(replacement);
    let old_slot_w = wide(old_slot);
    unsafe {
        ReplaceFileW(
            PCWSTR(target_w.as_ptr()),
            PCWSTR(replacement_w.as_ptr()),
            PCWSTR(old_slot_w.as_ptr()),
            REPLACE_FILE_FLAGS(0),
            None,
            None,
        )
    }
    .map_err(|e| std::io::Error::other(e.to_string()))
}

/// 原子替换：目标已有文件时，把被替换的旧内容保留到 `old_slot`（必须不存在）。
/// 返回 Ok(false) 表示平台没有可用的原子交换能力；调用方必须保守拒绝，禁止降级 rename。
fn exchange_with_old_backup(tmp: &Path, target: &Path, old_slot: &Path) -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    {
        match atomic_exchange(tmp, target) {
            Ok(true) => {}
            Ok(false) => {
                return Err("ANTIGRAVITY_MCP_RENAME_FAIL: atomic file exchange unavailable".into())
            }
            Err(e) => return Err(format!("ANTIGRAVITY_MCP_RENAME_FAIL: exchange failed: {e}")),
        }
        if let Err(e) = std::fs::rename(tmp, old_slot) {
            // 尝试把原目标换回去；失败时保留 tmp（旧内容）供人工恢复，绝不删除。
            let restored = atomic_exchange(tmp, target).unwrap_or(false);
            if restored {
                return Err(format!(
                    "ANTIGRAVITY_MCP_RENAME_FAIL: old slot move failed, restored target; replacement preserved at {}: {e}",
                    tmp.display()
                ));
            }
            return Err(format!(
                "ANTIGRAVITY_MCP_RENAME_FAIL: old slot move failed and restore failed; both paths preserved ({} / {}): {e}",
                tmp.display(),
                target.display()
            ));
        }
        Ok(true)
    }
    #[cfg(target_os = "linux")]
    {
        match atomic_exchange(tmp, target) {
            Ok(true) => {}
            Ok(false) => {
                return Err("ANTIGRAVITY_MCP_RENAME_FAIL: atomic file exchange unavailable".into())
            }
            Err(e) => return Err(format!("ANTIGRAVITY_MCP_RENAME_FAIL: exchange failed: {e}")),
        }
        if let Err(e) = std::fs::rename(tmp, old_slot) {
            let restored = atomic_exchange(tmp, target).unwrap_or(false);
            if restored {
                return Err(format!(
                    "ANTIGRAVITY_MCP_RENAME_FAIL: old slot move failed, restored target; replacement preserved at {}: {e}",
                    tmp.display()
                ));
            }
            return Err(format!(
                "ANTIGRAVITY_MCP_RENAME_FAIL: old slot move failed and restore failed; both paths preserved ({} / {}): {e}",
                tmp.display(),
                target.display()
            ));
        }
        Ok(true)
    }
    #[cfg(target_os = "windows")]
    {
        if !target.exists() {
            return Ok(false);
        }
        replace_existing_with_backup(target, tmp, old_slot)
            .map_err(|e| format!("ANTIGRAVITY_MCP_RENAME_FAIL: replace failed: {e}"))?;
        Ok(true)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (tmp, target, old_slot);
        Ok(false)
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static FAIL_NEXT_READBACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn readback_matches(path: &Path, out: &[u8]) -> Result<(), String> {
    #[cfg(test)]
    if FAIL_NEXT_READBACK.with(|f| f.replace(false)) {
        return Err("ANTIGRAVITY_MCP_READBACK: simulated readback failure".into());
    }
    if inspect_config_path(path)? != ConfigPathKind::Regular {
        return Err("ANTIGRAVITY_MCP_READBACK: target is not a regular file".into());
    }
    let after = std::fs::read(path)
        .map_err(|e| format!("ANTIGRAVITY_MCP_READBACK: readback failed: {e}"))?;
    if after != out {
        return Err("ANTIGRAVITY_MCP_READBACK_MISMATCH: readback mismatch".into());
    }
    Ok(())
}

fn write_backup_bytes(
    backup: &Path,
    bytes: &[u8],
    mode: Option<std::fs::Permissions>,
) -> Result<(), String> {
    if let Some(parent) = backup.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = atomic_temp_path(backup);
    if let Err(e) = std::fs::write(&tmp, bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!(
            "ANTIGRAVITY_MCP_WRITE_TMP: backup write failed: {e}"
        ));
    }
    #[cfg(unix)]
    if let Some(mode) = mode {
        if let Err(e) = std::fs::set_permissions(&tmp, mode) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!(
                "ANTIGRAVITY_MCP_WRITE_TMP: backup chmod failed: {e}"
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = mode;
    std::fs::rename(&tmp, backup).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

fn write_tmp_with_mode(
    path: &Path,
    out: &[u8],
    mode: Option<std::fs::Permissions>,
) -> Result<PathBuf, String> {
    let tmp = atomic_temp_path(path);
    if let Err(e) = std::fs::write(&tmp, out) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("ANTIGRAVITY_MCP_WRITE_TMP: write temp failed: {e}"));
    }
    #[cfg(unix)]
    if let Some(mode) = mode {
        if let Err(e) = std::fs::set_permissions(&tmp, mode) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("ANTIGRAVITY_MCP_WRITE_TMP: chmod failed: {e}"));
        }
    }
    #[cfg(not(unix))]
    let _ = mode;
    Ok(tmp)
}

/// 原子创建目标（绝不覆盖并发出现的同名文件），并回读验证。
fn write_new_checked(
    path: &Path,
    out: &[u8],
    mode: Option<std::fs::Permissions>,
) -> Result<(), String> {
    if inspect_config_path(path)? != ConfigPathKind::Absent {
        return Err(
            "ANTIGRAVITY_MCP_STALE_REVISION: target path exists or is unsafe; preserved".into(),
        );
    }
    let tmp = write_tmp_with_mode(path, out, mode.clone())?;
    match std::fs::hard_link(&tmp, path) {
        Ok(()) => {
            let _ = std::fs::remove_file(&tmp);
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let _ = std::fs::remove_file(&tmp);
            return Err("ANTIGRAVITY_MCP_STALE_REVISION: file appeared concurrently".into());
        }
        Err(_) => {
            use std::io::Write;
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
            {
                Ok(mut f) => {
                    if let Err(e) = f.write_all(out).and_then(|_| f.sync_all()) {
                        drop(f);
                        let _ = remove_checked(path, &sha256_hex(out));
                        let _ = std::fs::remove_file(&tmp);
                        return Err(format!("ANTIGRAVITY_MCP_WRITE_TMP: write failed: {e}"));
                    }
                    drop(f);
                    #[cfg(unix)]
                    if let Some(mode) = mode.clone() {
                        if let Err(e) = std::fs::set_permissions(path, mode) {
                            let _ = remove_checked(path, &sha256_hex(out));
                            let _ = std::fs::remove_file(&tmp);
                            return Err(format!("ANTIGRAVITY_MCP_WRITE_TMP: chmod failed: {e}"));
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let _ = std::fs::remove_file(&tmp);
                    return Err("ANTIGRAVITY_MCP_STALE_REVISION: file appeared concurrently".into());
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(format!("ANTIGRAVITY_MCP_RENAME_FAIL: create failed: {e}"));
                }
            }
            let _ = std::fs::remove_file(&tmp);
        }
    }
    if let Err(e) = readback_matches(path, out) {
        let _ = remove_checked(path, &sha256_hex(out));
        return Err(e);
    }
    Ok(())
}

fn move_back_no_overwrite(from: &Path, to: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(to) {
        Ok(_) => {
            return Err(format!(
                "dest occupied; content preserved at {}",
                from.display()
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(format!(
                "dest check failed ({e}); content preserved at {}",
                from.display()
            ));
        }
    }
    std::fs::hard_link(from, to).map_err(|e| {
        format!(
            "non-overwrite restore failed ({e}); content preserved at {}",
            from.display()
        )
    })?;
    let _ = std::fs::remove_file(from);
    Ok(())
}

/// 仅在目标仍是预期内容时原子移走并删除；内容不符时移回原位并保留双方。
fn remove_checked(path: &Path, expected_sha: &str) -> Result<(), String> {
    match inspect_config_path(path)? {
        ConfigPathKind::Absent => return Ok(()),
        ConfigPathKind::Regular => {}
    }
    if is_readonly_file(path)? {
        return Err("ANTIGRAVITY_MCP_READONLY: readonly config, refusing delete".into());
    }
    let old_slot = atomic_temp_path(path);
    if let Err(e) = std::fs::rename(path, &old_slot) {
        if e.kind() == std::io::ErrorKind::NotFound {
            return Ok(());
        }
        return Err(format!(
            "ANTIGRAVITY_MCP_RENAME_FAIL: remove move failed: {e}"
        ));
    }
    if inspect_config_path(&old_slot)
        .map(|k| k != ConfigPathKind::Regular)
        .unwrap_or(true)
    {
        let moved = move_back_no_overwrite(&old_slot, path);
        return Err(format!(
            "ANTIGRAVITY_MCP_UNSAFE_PATH: moved entry is not a regular file; {}",
            match moved {
                Ok(()) => "restored".to_string(),
                Err(e) => e,
            }
        ));
    }
    let actual = match std::fs::read(&old_slot) {
        Ok(b) => sha256_hex(&b),
        Err(e) => {
            let moved = move_back_no_overwrite(&old_slot, path);
            return Err(format!(
                "ANTIGRAVITY_MCP_READBACK: moved content unreadable: {e}; {}",
                moved.err().unwrap_or_else(|| "restored".into())
            ));
        }
    };
    if actual != expected_sha {
        let moved = move_back_no_overwrite(&old_slot, path);
        return Err(format!(
            "ANTIGRAVITY_MCP_STALE_REVISION: content changed before removal; {}",
            match moved {
                Ok(()) => "restored".to_string(),
                Err(e) => e,
            }
        ));
    }
    std::fs::remove_file(&old_slot)
        .map_err(|e| format!("ANTIGRAVITY_MCP_RENAME_FAIL: old slot cleanup failed: {e}"))
}

#[cfg(test)]
thread_local! {
    static BEFORE_COMPENSATE_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    static BEFORE_SECOND_COMPENSATE_SWAP_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    static BEFORE_EXCHANGE_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_before_exchange_hook_for_test(hook: impl FnOnce() + 'static) {
    BEFORE_EXCHANGE_HOOK.with(|h| {
        *h.borrow_mut() = Some(Box::new(hook));
    });
}

#[cfg(test)]
pub(crate) fn set_before_compensate_hook_for_test(hook: impl FnOnce() + 'static) {
    BEFORE_COMPENSATE_HOOK.with(|h| {
        *h.borrow_mut() = Some(Box::new(hook));
    });
}

#[cfg(test)]
pub(crate) fn set_before_second_compensate_swap_hook_for_test(hook: impl FnOnce() + 'static) {
    BEFORE_SECOND_COMPENSATE_SWAP_HOOK.with(|h| {
        *h.borrow_mut() = Some(Box::new(hook));
    });
}

fn manual_recovery_error(target: &Path, preserved: &Path, reason: &str) -> String {
    format!(
        "ANTIGRAVITY_MCP_MANUAL_RECOVERY: target={} | preserved={} | reason={}",
        target.display(),
        preserved.display(),
        reason
    )
}

/// 补偿回滚：把 old_slot 的内容换回目标，并核验被换出的目标内容确属本次写入(`out`)。
/// 若换出的内容不是本次写入（例如外部更新），则尝试将其换回目标并核验第二次换出内容；
/// 若发生连续外部竞争，停止盲目补偿，保留各版本并明确报告冲突与现场。
fn compensate_restore(
    path: &Path,
    old_slot: &Path,
    out: &[u8],
    _label: &str,
) -> Result<(), String> {
    #[cfg(test)]
    if let Some(hook) = BEFORE_COMPENSATE_HOOK.with(|h| h.borrow_mut().take()) {
        hook();
    }
    let expected_old = read_config_bytes_strict(old_slot).ok().flatten();
    let restore_slot = atomic_temp_path(path);
    match exchange_with_old_backup(old_slot, path, &restore_slot) {
        Ok(true) => {
            let displaced = match read_config_bytes_strict(&restore_slot) {
                Ok(Some(b)) => b,
                Ok(None) => {
                    return Err(manual_recovery_error(path, old_slot, "displaced_missing"));
                }
                Err(_) => {
                    return Err(manual_recovery_error(
                        path,
                        &restore_slot,
                        "displaced_unreadable",
                    ));
                }
            };
            if displaced.as_slice() == out {
                let _ = std::fs::remove_file(&restore_slot);
                Ok(())
            } else {
                // 补偿交换换出了非本次写入内容（外部新版本）。尝试将其换回目标并核验第二次换出内容。
                #[cfg(test)]
                if let Some(hook) =
                    BEFORE_SECOND_COMPENSATE_SWAP_HOOK.with(|h| h.borrow_mut().take())
                {
                    hook();
                }
                let preserved_old = atomic_temp_path(path);
                match exchange_with_old_backup(&restore_slot, path, &preserved_old) {
                    Ok(true) => {
                        let second_displaced =
                            read_config_bytes_strict(&preserved_old).ok().flatten();
                        if expected_old.is_some() && second_displaced == expected_old {
                            let _ = std::fs::remove_file(&preserved_old);
                            Err(format!(
                                "ANTIGRAVITY_MCP_STALE_REVISION: concurrent external content restored to {}; previous content discarded",
                                path.display()
                            ))
                        } else {
                            Err(manual_recovery_error(
                                path,
                                &preserved_old,
                                "consecutive_concurrent",
                            ))
                        }
                    }
                    _ => Err(manual_recovery_error(
                        path,
                        &restore_slot,
                        "second_swap_failed",
                    )),
                }
            }
        }
        _ => Err(manual_recovery_error(path, old_slot, "first_swap_failed")),
    }
}

/// 对已有目标做条件原子替换：
/// 1) 原子交换，被替换内容进入 old_slot；
/// 2) 校验 old_slot 摘要等于调用时预期值；不符说明期间外部更新，立即换回并保留外部内容；
/// 3) 回读目标确认等于本次写入字节；失败且仍归本次写入时换回旧内容，否则保留双方。
fn replace_existing_checked(
    path: &Path,
    out: &[u8],
    mode: Option<std::fs::Permissions>,
    expected_old_sha: &str,
) -> Result<(), String> {
    let tmp = write_tmp_with_mode(path, out, mode)?;
    let old_slot = atomic_temp_path(path);
    #[cfg(test)]
    if let Some(hook) = BEFORE_EXCHANGE_HOOK.with(|h| h.borrow_mut().take()) {
        hook();
    }
    match exchange_with_old_backup(&tmp, path, &old_slot) {
        Ok(true) => {}
        Ok(false) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(
                "ANTIGRAVITY_MCP_RENAME_FAIL: atomic exchange unsupported; refusing overwrite"
                    .into(),
            );
        }
        Err(e) => {
            // 未知归属：tmp 可能保存交换后的外部唯一副本，绝不删除。
            return Err(format!(
                "{e}; temporary path preserved at {}",
                tmp.display()
            ));
        }
    }
    let old_is_regular = inspect_config_path(&old_slot)
        .map(|k| k == ConfigPathKind::Regular)
        .unwrap_or(false);
    let previous_ok = old_is_regular
        && match std::fs::read(&old_slot) {
            Ok(b) => sha256_hex(&b) == expected_old_sha,
            Err(_) => false,
        };
    if !previous_ok {
        let current_is_ours = read_config_bytes_strict(path).ok().flatten().as_deref() == Some(out);
        if current_is_ours {
            if let Err(e) = compensate_restore(
                path,
                &old_slot,
                out,
                "ANTIGRAVITY_MCP_STALE_REVISION: concurrent change detected",
            ) {
                return Err(e);
            }
        }
        return Err(
            "ANTIGRAVITY_MCP_STALE_REVISION: changed during swap; old/external content preserved"
                .into(),
        );
    }
    if let Err(e) = readback_matches(path, out) {
        let still_ours = read_config_bytes_strict(path).ok().flatten().as_deref() == Some(out);
        if still_ours {
            if let Err(comp) = compensate_restore(
                path,
                &old_slot,
                out,
                "ANTIGRAVITY_MCP_READBACK: restore after readback failure",
            ) {
                if comp.starts_with("ANTIGRAVITY_MCP_MANUAL_RECOVERY:") {
                    return Err(comp);
                }
                return Err(format!("{e}; {comp}"));
            }
        } else {
            return Err(manual_recovery_error(
                path,
                &old_slot,
                "readback_external_changed",
            ));
        }
        return Err(e);
    }
    let _ = std::fs::remove_file(&old_slot);
    Ok(())
}

/// 无 BOM 写入：先持久化原始备份，再条件原子替换；回读失败按归属恢复或保留冲突现场。
pub fn write_config(
    path: &Path,
    expected: &McpFileRevision,
    op: &McpOp,
) -> Result<McpFileRevision, String> {
    write_config_with_hook(path, expected, op, || {})
}

fn write_config_with_hook(
    path: &Path,
    expected: &McpFileRevision,
    op: &McpOp,
    before_exchange: impl FnOnce(),
) -> Result<McpFileRevision, String> {
    let lock_file = lock_for(path)?;
    let result = write_config_locked(path, expected, op, before_exchange);
    let _ = lock_file.unlock();
    result
}

fn compute_new_bytes(
    path: &Path,
    expected: &McpFileRevision,
    op: &McpOp,
) -> Result<(Vec<u8>, Option<std::fs::Permissions>, Option<Vec<u8>>), String> {
    let current = read_revision_result(path)?;
    if current.exists != expected.exists || current.sha256 != expected.sha256 {
        return Err(
            "ANTIGRAVITY_MCP_STALE_REVISION: externally modified, refusing overwrite".into(),
        );
    }
    let (mut root, original_bytes, mode) = if current.exists {
        let bytes = read_config_bytes_strict(path)?
            .ok_or_else(|| "ANTIGRAVITY_MCP_READ_FAIL: config vanished".to_string())?;
        if is_readonly_file(path)? {
            return Err("ANTIGRAVITY_MCP_READONLY: readonly config, refusing modify".into());
        }
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| "ANTIGRAVITY_MCP_UTF8: non-UTF8 file, refusing modify".to_string())?;
        let root = parse_root(text)?;
        let mode = Some(
            std::fs::metadata(path)
                .map_err(|e| format!("ANTIGRAVITY_MCP_READ_FAIL: metadata failed: {e}"))?
                .permissions(),
        );
        (root, Some(bytes), mode)
    } else {
        (Value::Object(Map::new()), None, None)
    };
    if let Some(servers) = root.get("mcpServers") {
        if !servers.is_object() {
            return Err("ANTIGRAVITY_MCP_SERVERS_TYPE: mcpServers must be an object".into());
        }
    }
    apply_op(&mut root, op)?;
    let pretty = serde_json::to_string_pretty(&root)
        .map_err(|e| format!("ANTIGRAVITY_MCP_SERIALIZE: serialize failed: {e}"))?;
    let out = pretty.into_bytes();
    if out.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Err("ANTIGRAVITY_MCP_BOM: refusing to write BOM file".into());
    }
    Ok((out, mode, original_bytes))
}

/// 只读计算一次写入会生成的新文件字节与对应 revision（供持久化进度/预检绑定写入内容）。
pub(crate) fn preview_write(
    path: &Path,
    expected: &McpFileRevision,
    op: &McpOp,
) -> Result<(Vec<u8>, McpFileRevision), String> {
    let (out, _, _) = compute_new_bytes(path, expected, op)?;
    let rev = McpFileRevision {
        path_kind: "global".into(),
        sha256: sha256_hex(&out),
        exists: true,
    };
    Ok((out, rev))
}

fn write_config_locked(
    path: &Path,
    expected: &McpFileRevision,
    op: &McpOp,
    before_exchange: impl FnOnce(),
) -> Result<McpFileRevision, String> {
    let (out, mode, original_bytes) = compute_new_bytes(path, expected, op)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("ANTIGRAVITY_MCP_MKDIR: mkdir failed: {e}"))?;
    }
    match original_bytes {
        None => {
            write_new_checked(path, &out, mode)?;
            Ok(McpFileRevision {
                path_kind: "global".into(),
                sha256: sha256_hex(&out),
                exists: true,
            })
        }
        Some(original) => {
            let backup = backup_path_for(path);
            // 写前先保留原始字节；若替换失败仍保留原文件与备份。
            write_backup_bytes(&backup, &original, mode.clone())?;
            before_exchange();
            replace_existing_checked(path, &out, mode, &expected.sha256)?;
            Ok(McpFileRevision {
                path_kind: "global".into(),
                sha256: sha256_hex(&out),
                exists: true,
            })
        }
    }
}

/// 保存当前配置文件副本到指定备份路径（不把原始内容写入 DB/日志）。
pub fn snapshot_to_backup(path: &Path, backup_path: &Path) -> Result<Option<String>, String> {
    match inspect_config_path(path)? {
        ConfigPathKind::Absent => Ok(None),
        ConfigPathKind::Regular => {
            let bytes = std::fs::read(path)
                .map_err(|e| format!("ANTIGRAVITY_MCP_READ_FAIL: read failed: {e}"))?;
            if let Some(parent) = backup_path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mode = Some(
                std::fs::metadata(path)
                    .map_err(|e| format!("ANTIGRAVITY_MCP_READ_FAIL: metadata failed: {e}"))?
                    .permissions(),
            );
            write_backup_bytes(backup_path, &bytes, mode)?;
            Ok(Some(sha256_hex(&bytes)))
        }
    }
}

/// 原子创建新的备份槽（绝不覆盖并发出现/已存在的文件）。
pub fn snapshot_to_new_backup(path: &Path, backup_path: &Path) -> Result<Option<String>, String> {
    match inspect_config_path(path)? {
        ConfigPathKind::Absent => Ok(None),
        ConfigPathKind::Regular => {
            let bytes = std::fs::read(path)
                .map_err(|e| format!("ANTIGRAVITY_MCP_READ_FAIL: read failed: {e}"))?;
            if let Some(parent) = backup_path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mode = Some(
                std::fs::metadata(path)
                    .map_err(|e| format!("ANTIGRAVITY_MCP_READ_FAIL: metadata failed: {e}"))?
                    .permissions(),
            );
            write_new_checked(backup_path, &bytes, mode)?;
            Ok(Some(sha256_hex(&bytes)))
        }
    }
}

/// 单次读取并核对存在性与摘要，匹配后才排他写入备份槽；不匹配时零写入，防止遗留未登记备份。
pub fn snapshot_to_backup_checked(
    path: &Path,
    backup_path: &Path,
    expected_exists: bool,
    expected_sha: &str,
) -> Result<Option<String>, String> {
    match inspect_config_path(path)? {
        ConfigPathKind::Absent => {
            if expected_exists {
                Err("ANTIGRAVITY_MCP_STALE_REVISION: MCP removed before backup; preserving".into())
            } else {
                Ok(None)
            }
        }
        ConfigPathKind::Regular => {
            if !expected_exists {
                return Err(
                    "ANTIGRAVITY_MCP_STALE_REVISION: MCP appeared before backup; preserving".into(),
                );
            }
            let bytes = std::fs::read(path)
                .map_err(|e| format!("ANTIGRAVITY_MCP_READ_FAIL: read failed: {e}"))?;
            let actual_sha = sha256_hex(&bytes);
            if actual_sha != expected_sha {
                return Err(
                    "ANTIGRAVITY_MCP_STALE_REVISION: MCP changed before backup write; preserving"
                        .into(),
                );
            }
            if let Some(parent) = backup_path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mode = Some(
                std::fs::metadata(path)
                    .map_err(|e| format!("ANTIGRAVITY_MCP_READ_FAIL: metadata failed: {e}"))?
                    .permissions(),
            );
            write_new_checked(backup_path, &bytes, mode)?;
            Ok(Some(actual_sha))
        }
    }
}

/// 仅在当前文件仍等于 expected_current_sha（None=不存在）时恢复原文件/删除本次新建文件；
/// 外部修改则保留当前文件并返回冲突错误。恢复写入同样使用条件原子替换并校验备份摘要。
pub fn restore_from_snapshot_if_current(
    path: &Path,
    expected_current_sha: Option<&str>,
    backup_path: Option<&Path>,
    expected_original_sha: Option<&str>,
) -> Result<(), String> {
    let lock_file = lock_for(path)?;
    let res = (|| -> Result<(), String> {
        let current_bytes = read_config_bytes_strict(path)?;
        match (expected_current_sha, &current_bytes) {
            (Some(sha), Some(b)) if sha256_hex(b) == sha => {}
            (None, None) => {}
            _ => {
                return Err(
                    "ANTIGRAVITY_MCP_STALE_REVISION: MCP rollback found external modification; preserved"
                        .into(),
                )
            }
        }
        let original_bundle = match (backup_path, expected_original_sha) {
            (Some(bp), Some(expected_sha)) => {
                let bytes = std::fs::read(bp)
                    .map_err(|e| format!("ANTIGRAVITY_MCP_READ_FAIL: backup unreadable: {e}"))?;
                if sha256_hex(&bytes) != expected_sha {
                    return Err(
                        "ANTIGRAVITY_MCP_STALE_REVISION: rollback backup changed or digest mismatch; preserving"
                            .into(),
                    );
                }
                let mode = Some(
                    std::fs::metadata(bp)
                        .map_err(|e| format!("ANTIGRAVITY_MCP_READ_FAIL: metadata failed: {e}"))?
                        .permissions(),
                );
                Some((bytes, mode))
            }
            (None, None) => None,
            _ => return Err(
                "ANTIGRAVITY_DEPLOY_CONFLICT: rollback backup/expected digest contract mismatch"
                    .into(),
            ),
        };
        let verify_restored = |expected_sha: Option<&str>,
                               expected_mode: Option<&std::fs::Permissions>|
         -> Result<(), String> {
            match expected_sha {
                Some(sha) => {
                    if inspect_config_path(path)? != ConfigPathKind::Regular {
                        return Err(
                            "ANTIGRAVITY_MCP_READBACK: restored path is not a regular file".into(),
                        );
                    }
                    let bytes = std::fs::read(path).map_err(|_| {
                        "ANTIGRAVITY_MCP_READBACK: restored file unreadable".to_string()
                    })?;
                    if sha256_hex(&bytes) != sha {
                        return Err("ANTIGRAVITY_MCP_READBACK: restored digest mismatch".into());
                    }
                    #[cfg(unix)]
                    if let Some(mode) = expected_mode {
                        use std::os::unix::fs::PermissionsExt;
                        let actual = std::fs::metadata(path).map_err(|e| {
                            format!("ANTIGRAVITY_MCP_READBACK: readback metadata failed: {e}")
                        })?;
                        if actual.permissions().mode() & 0o7777 != mode.mode() & 0o7777 {
                            return Err(
                                "ANTIGRAVITY_MCP_READBACK: restored permissions mismatch".into()
                            );
                        }
                    }
                    #[cfg(not(unix))]
                    if let Some(mode) = expected_mode {
                        let actual = std::fs::metadata(path).map_err(|e| {
                            format!("ANTIGRAVITY_MCP_READBACK: readback metadata failed: {e}")
                        })?;
                        if actual.permissions().readonly() != mode.readonly() {
                            return Err(
                                "ANTIGRAVITY_MCP_READBACK: restored permissions mismatch".into()
                            );
                        }
                    }
                    #[cfg(not(unix))]
                    let _ = expected_mode;
                    Ok(())
                }
                None => match std::fs::symlink_metadata(path) {
                    Ok(_) => Err(
                        "ANTIGRAVITY_MCP_READBACK: originally absent MCP file still exists".into(),
                    ),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(format!(
                        "ANTIGRAVITY_MCP_READBACK: absence check failed: {e}"
                    )),
                },
            }
        };
        match (original_bundle.as_ref(), current_bytes) {
            (None, None) => Ok(()),
            (None, Some(_)) => {
                if is_readonly_file(path)? {
                    return Err("ANTIGRAVITY_MCP_READONLY: readonly config, refusing delete".into());
                }
                let sha = expected_current_sha.ok_or_else(|| {
                    "ANTIGRAVITY_MCP_STALE_REVISION: missing expected current digest".to_string()
                })?;
                remove_checked(path, sha)?;
                verify_restored(None, None)
            }
            (Some((bytes, mode)), None) => {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                write_new_checked(path, bytes, mode.clone())?;
                verify_restored(expected_original_sha, mode.as_ref())
            }
            (Some((bytes, mode)), Some(current)) => {
                if is_readonly_file(path)? {
                    return Err(
                        "ANTIGRAVITY_MCP_READONLY: readonly config, refusing restore".into(),
                    );
                }
                let old_sha = expected_current_sha
                    .map(str::to_string)
                    .unwrap_or_else(|| sha256_hex(&current));
                let cur_mode = Some(
                    std::fs::metadata(path)
                        .map_err(|e| format!("ANTIGRAVITY_MCP_READ_FAIL: metadata failed: {e}"))?
                        .permissions(),
                );
                replace_existing_checked(path, bytes, mode.clone().or(cur_mode), &old_sha)?;
                verify_restored(expected_original_sha, mode.as_ref())
            }
        }
    })();
    let _ = lock_file.unlock();
    res
}

/// 供前端读取的最小必要脱敏 DTO（不返回 oauth/未知字段/env 真实值）。
pub fn read_snapshot(path: &Path) -> Result<(Value, McpFileRevision), String> {
    match inspect_config_path(path)? {
        ConfigPathKind::Absent => Ok((
            Value::Object(Map::new()),
            McpFileRevision {
                path_kind: "global".into(),
                sha256: String::new(),
                exists: false,
            },
        )),
        ConfigPathKind::Regular => {
            let bytes = std::fs::read(path)
                .map_err(|e| format!("ANTIGRAVITY_MCP_READ_FAIL: read failed: {e}"))?;
            let rev = McpFileRevision {
                path_kind: "global".into(),
                sha256: sha256_hex(&bytes),
                exists: true,
            };
            let text = std::str::from_utf8(&bytes)
                .map_err(|_| "ANTIGRAVITY_MCP_UTF8: config is not UTF-8".to_string())?;
            let root = parse_root(text)?;
            let servers = match root.get("mcpServers") {
                None => Map::new(),
                Some(v) => v.as_object().cloned().ok_or_else(|| {
                    "ANTIGRAVITY_MCP_SERVERS_TYPE: mcpServers must be an object".to_string()
                })?,
            };
            let mut out = Map::new();
            for (name, value) in servers {
                out.insert(name, minimal_server_view(&value));
            }
            Ok((Value::Object(out), rev))
        }
    }
}

fn redacted_keys(value: Option<&Value>) -> Value {
    let mut map = Map::new();
    if let Some(obj) = value.and_then(Value::as_object) {
        for key in obj.keys() {
            map.insert(key.clone(), Value::String(REDACTED_PLACEHOLDER.to_string()));
        }
    }
    Value::Object(map)
}

/// 最小字段 DTO：仅用于展示/编辑；未知字段、认证对象、工具过滤配置、env/headers 真实值、
/// args 与 URL 中的潜在凭据均不回传；无效条目标记为未配置/不可操作。
fn minimal_server_view(value: &Value) -> Value {
    let obj = value.as_object();
    let valid = obj.is_some() && validate_transport_only(value).is_ok();
    let raw_disabled = obj
        .and_then(|o| o.get("disabled"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let has_url = obj
        .and_then(|o| o.get("serverUrl").or_else(|| o.get("url")))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let mut view = Map::new();
    view.insert("valid".into(), Value::Bool(valid));
    view.insert(
        "transport".into(),
        Value::String(
            if !valid {
                "invalid"
            } else if has_url {
                "http"
            } else {
                "stdio"
            }
            .into(),
        ),
    );
    view.insert("configured".into(), Value::Bool(valid));
    view.insert("enabled".into(), Value::Bool(valid && !raw_disabled));
    view.insert("disabled".into(), Value::Bool(!valid || raw_disabled));
    view.insert("connected".into(), Value::Null);
    view.insert("connection".into(), Value::String("unknown".into()));
    let command = obj
        .and_then(|o| o.get("command"))
        .and_then(Value::as_str)
        .map(|s| Value::String(s.to_string()))
        .unwrap_or(Value::Null);
    view.insert("command".into(), command);
    let args = obj
        .and_then(|o| o.get("args"))
        .and_then(Value::as_array)
        .map(|a| {
            Value::Array(
                a.iter()
                    .filter(|v| v.is_string())
                    .map(|_| Value::String(REDACTED_PLACEHOLDER.to_string()))
                    .collect(),
            )
        })
        .unwrap_or_else(|| Value::Array(Vec::new()));
    view.insert("args".into(), args);
    view.insert(
        "cwd".into(),
        obj.and_then(|o| o.get("cwd"))
            .and_then(Value::as_str)
            .map(|s| Value::String(s.to_string()))
            .unwrap_or(Value::Null),
    );
    let server_url = obj.and_then(|o| o.get("serverUrl")).and_then(Value::as_str);
    let url = obj.and_then(|o| o.get("url")).and_then(Value::as_str);
    view.insert(
        "hasServerUrl".into(),
        Value::Bool(server_url.is_some_and(|s| !s.trim().is_empty())),
    );
    view.insert(
        "hasUrl".into(),
        Value::Bool(url.is_some_and(|s| !s.trim().is_empty())),
    );
    view.insert(
        "serverUrl".into(),
        if server_url.is_some_and(|s| !s.trim().is_empty()) {
            Value::String(REDACTED_PLACEHOLDER.into())
        } else {
            Value::Null
        },
    );
    view.insert(
        "url".into(),
        if url.is_some_and(|s| !s.trim().is_empty()) {
            Value::String(REDACTED_PLACEHOLDER.into())
        } else {
            Value::Null
        },
    );
    view.insert("env".into(), redacted_keys(obj.and_then(|o| o.get("env"))));
    view.insert(
        "headers".into(),
        redacted_keys(obj.and_then(|o| o.get("headers"))),
    );
    view.insert(
        "hasOAuth".into(),
        Value::Bool(
            obj.is_some_and(|o| o.get("oauth").is_some() || o.get("authProviderType").is_some()),
        ),
    );
    Value::Object(view)
}

pub fn redacted_servers(home: &Path) -> Result<Value, String> {
    read_snapshot(&config_path(home)).map(|(servers, _)| servers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_mcp_set_enabled_preserves_unknown_fields() {
        let mut cfg = serde_json::json!({
            "mcpServers": {
                "x": {"command": "demo", "disabledTools": ["write"], "future": 42}
            }
        });
        let original = cfg.clone();
        set_enabled(&mut cfg, "x", false).unwrap();
        assert_eq!(cfg["mcpServers"]["x"]["disabled"], true);
        set_enabled(&mut cfg, "x", true).unwrap();
        assert_eq!(cfg, original);
    }

    #[test]
    fn agy_mcp_rejects_invalid_root_and_bom_and_keeps_original() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("mcp_config.json");
        for bad in ["\u{feff}{}", "[1,2]", "{oops", r#"{"mcpServers":[]}"#] {
            std::fs::write(&path, bad).unwrap();
            let before = std::fs::read(&path).unwrap();
            let rev = read_revision(&path);
            let err = write_config(&path, &rev, &McpOp::Disable { name: "x".into() });
            assert!(err.is_err(), "非法文件 {bad:?} 应拒绝写入");
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
    }

    #[cfg(unix)]
    #[test]
    fn agy_mcp_r4_readonly_file_refused_and_preserved() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("mcp_config.json");
        std::fs::write(&path, r#"{"mcpServers":{"x":{"command":"a"}}}"#).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
        let before = std::fs::read(&path).unwrap();
        let rev = read_revision(&path);
        let err = write_config(&path, &rev, &McpOp::Disable { name: "x".into() }).unwrap_err();
        assert!(
            err.contains("READONLY") || err.contains("READ_FAIL"),
            "{err}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644));
    }

    #[cfg(unix)]
    #[test]
    fn agy_mcp_inew3_readonly_restore_refuses_and_preserves_current() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let path = config_path(t.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let original = br#"{"mcpServers":{"a":{"command":"orig"}}}"#;
        std::fs::write(&path, original).unwrap();
        let backup = t.path().join("backup-readonly");
        let orig_sha = snapshot_to_backup(&path, &backup).unwrap().unwrap();
        let current = br#"{"mcpServers":{"a":{"command":"ours"}}}"#;
        std::fs::write(&path, current).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
        let current_sha = sha256_hex(current);
        let err = restore_from_snapshot_if_current(
            &path,
            Some(&current_sha),
            Some(&backup),
            Some(&orig_sha),
        )
        .unwrap_err();
        assert!(err.contains("READONLY"), "{err}");
        assert_eq!(std::fs::read(&path).unwrap(), current.to_vec());
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644));
    }

    #[test]
    fn agy_mcp_r4_external_edit_during_save_is_not_overwritten() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("mcp_config.json");
        std::fs::write(
            &path,
            r#"{"mcpServers":{"a":{"command":"x"},"b":{"command":"y"}}}"#,
        )
        .unwrap();
        let rev = read_revision(&path);
        let op = McpOp::Disable { name: "a".into() };
        // 模拟外部编辑器在交换前修改另一项 MCP：必须检测并保留外部最新内容。
        let err = write_config_with_hook(&path, &rev, &op, || {
            std::fs::write(
                &path,
                r#"{"mcpServers":{"a":{"command":"x"},"b":{"command":"external-new"}}}"#,
            )
            .unwrap();
        })
        .unwrap_err();
        assert!(err.contains("STALE_REVISION"), "{err}");
        let root: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(root["mcpServers"]["b"]["command"], "external-new");
        assert!(root["mcpServers"]["a"].get("disabled").is_none());
    }

    #[test]
    fn agy_mcp_r4_readback_failure_restores_original() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("mcp_config.json");
        let original = br#"{"mcpServers":{"a":{"command":"x","env":{"K":"secret"}}}}"#;
        std::fs::write(&path, original).unwrap();
        let rev = read_revision(&path);
        FAIL_NEXT_READBACK.with(|f| f.set(true));
        let err = write_config(&path, &rev, &McpOp::Disable { name: "a".into() }).unwrap_err();
        assert!(err.contains("READBACK"), "{err}");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            original.to_vec(),
            "回读失败必须恢复原始配置"
        );
        let backup = backup_path_for(&path);
        assert!(backup.exists(), "原始备份必须保留");
    }

    #[test]
    fn agy_mcp_r4_edit_command_preserves_env_auth_unknown_and_dto_minimal() {
        let t = tempfile::tempdir().unwrap();
        let path = config_path(t.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"mcpServers":{"remote":{"command":"old","args":["--a"],"env":{"API_KEY":"topsecret"},"authProviderType":"oauth","oauth":{"token":"oauthsecret"},"disabledTools":["delete_record"],"future":42},"other":{"command":"keep"}}}"#,
        )
        .unwrap();
        let (view, rev) = read_snapshot(&path).unwrap();
        let text = serde_json::to_string(&view).unwrap();
        assert!(!text.contains("topsecret"));
        assert!(!text.contains("oauthsecret"));
        assert!(!text.contains("future"));
        assert!(!text.contains("delete_record"));
        assert_eq!(view["remote"]["env"]["API_KEY"], REDACTED_PLACEHOLDER);
        assert_eq!(view["remote"]["command"], "old");
        assert!(view["remote"].get("authProviderType").is_none());
        assert_eq!(view["remote"]["connected"], Value::Null);
        // 仅修改 command：env、oauth、未知字段和工具限制原样保留
        let patch: EditPatch =
            serde_json::from_value(serde_json::json!({"command":"new"})).unwrap();
        write_config(
            &path,
            &rev,
            &McpOp::Edit {
                name: "remote".into(),
                patch,
            },
        )
        .unwrap();
        let root: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(root["mcpServers"]["remote"]["command"], "new");
        assert_eq!(root["mcpServers"]["remote"]["env"]["API_KEY"], "topsecret");
        assert_eq!(
            root["mcpServers"]["remote"]["oauth"]["token"],
            "oauthsecret"
        );
        assert_eq!(root["mcpServers"]["remote"]["future"], 42);
        assert_eq!(
            root["mcpServers"]["remote"]["disabledTools"][0],
            "delete_record"
        );
        assert_eq!(root["mcpServers"]["other"]["command"], "keep");
        // 脱敏占位不得写回
        let bad: EditPatch = serde_json::from_value(serde_json::json!({
            "env": {"API_KEY": REDACTED_PLACEHOLDER}
        }))
        .unwrap();
        let rev2 = read_revision(&path);
        assert!(write_config(
            &path,
            &rev2,
            &McpOp::Edit {
                name: "remote".into(),
                patch: bad
            }
        )
        .is_err());
    }

    #[test]
    fn agy_mcp_no_file_create_enable_disable_remove_roundtrip() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("mcp_config.json");
        let rev = read_revision(&path);
        let rev = write_config(
            &path,
            &rev,
            &McpOp::Create {
                name: "local".into(),
                server: serde_json::from_value(serde_json::json!({
                    "command": "example-mcp",
                    "args": [],
                    "env": {"API_KEY": "secret"}
                }))
                .unwrap(),
            },
        )
        .unwrap();
        let root: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(root["mcpServers"]["local"]["command"], "example-mcp");
        let rev = write_config(
            &path,
            &rev,
            &McpOp::Disable {
                name: "local".into(),
            },
        )
        .unwrap();
        let root: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(root["mcpServers"]["local"]["disabled"], true);
        let rev = write_config(
            &path,
            &rev,
            &McpOp::Enable {
                name: "local".into(),
            },
        )
        .unwrap();
        let root: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(root["mcpServers"]["local"].get("disabled").is_none());
        write_config(
            &path,
            &rev,
            &McpOp::Remove {
                name: "local".into(),
            },
        )
        .unwrap();
        let root: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(root["mcpServers"].get("local").is_none());
    }

    #[test]
    fn agy_mcp_r4_dto_redacts_args_and_url_and_edit_removes_keys() {
        let t = tempfile::tempdir().unwrap();
        let path = config_path(t.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"mcpServers":{"x":{"command":"old","args":["--token","supersecret"],"env":{"A":"1","B":"2"},"headers":{"H":"3"},"future":42},"remote":{"serverUrl":"https://u:p@example.invalid/mcp?token=abc","headers":{"Authorization":"Bearer xyz"}}}}"#,
        )
        .unwrap();
        let (view, rev) = read_snapshot(&path).unwrap();
        let text = serde_json::to_string(&view).unwrap();
        assert!(!text.contains("supersecret"));
        assert!(!text.contains("example.invalid"));
        assert!(!text.contains("Bearer xyz"));
        assert_eq!(view["x"]["args"][0], REDACTED_PLACEHOLDER);
        assert_eq!(view["remote"]["serverUrl"], REDACTED_PLACEHOLDER);
        assert_eq!(view["remote"]["hasServerUrl"], true);
        assert_eq!(view["x"]["valid"], true);
        // 字段级删除 env/header 键 + 更新显式字段，保留未知字段与未提及键
        let patch: EditPatch = serde_json::from_value(serde_json::json!({
            "command":"new",
            "env":{"A":"10"},
            "removeEnv":["B"],
            "removeHeaders":["H"]
        }))
        .unwrap();
        write_config(
            &path,
            &rev,
            &McpOp::Edit {
                name: "x".into(),
                patch,
            },
        )
        .unwrap();
        let root: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(root["mcpServers"]["x"]["command"], "new");
        assert_eq!(root["mcpServers"]["x"]["env"]["A"], "10");
        assert!(root["mcpServers"]["x"]["env"].get("B").is_none());
        assert!(root["mcpServers"]["x"]["headers"].get("H").is_none());
        assert_eq!(root["mcpServers"]["x"]["future"], 42);
        assert_eq!(
            root["mcpServers"]["remote"]["serverUrl"],
            "https://u:p@example.invalid/mcp?token=abc"
        );
    }

    #[test]
    fn agy_mcp_r4_restore_digest_mismatch_and_invalid_ops_preserve_file() {
        let t = tempfile::tempdir().unwrap();
        let path = config_path(t.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let original = br#"{"mcpServers":{"a":{"command":"x"}}}"#;
        std::fs::write(&path, original).unwrap();
        let backup = t.path().join("backup");
        let orig_sha = snapshot_to_backup(&path, &backup).unwrap().unwrap();
        let current = br#"{"mcpServers":{"a":{"command":"y"}}}"#;
        std::fs::write(&path, current).unwrap();
        let current_sha = sha256_hex(current);
        // 实际恢复前备份内容不匹配预期原始摘要：必须零写入拒绝
        let wrong = sha256_hex(b"wrong");
        let err = restore_from_snapshot_if_current(
            &path,
            Some(&current_sha),
            Some(&backup),
            Some(&wrong),
        )
        .unwrap_err();
        assert!(
            err.contains("STALE_REVISION") || err.contains("CONFLICT"),
            "{err}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), current.to_vec());
        let _ = orig_sha;
        // 非法条目的编辑/启停/删除统一只读拒绝
        std::fs::write(&path, br#"{"mcpServers":{"broken":{"foo":1}}}"#).unwrap();
        let rev = read_revision(&path);
        let before = std::fs::read(&path).unwrap();
        for op in [
            McpOp::Disable {
                name: "broken".into(),
            },
            McpOp::Enable {
                name: "broken".into(),
            },
            McpOp::Remove {
                name: "broken".into(),
            },
            McpOp::Edit {
                name: "broken".into(),
                patch: serde_json::from_value(serde_json::json!({"command":"demo"})).unwrap(),
            },
        ] {
            let err = write_config(&path, &rev, &op).unwrap_err();
            assert!(err.contains("INVALID_SERVER"), "{err}");
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
    }

    #[test]
    fn agy_mcp_r4_invalid_entry_marked_not_configured() {
        let t = tempfile::tempdir().unwrap();
        let path = config_path(t.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"mcpServers":{"broken":{"foo":1}}}"#).unwrap();
        let (view, _) = read_snapshot(&path).unwrap();
        assert_eq!(view["broken"]["valid"], false);
        assert_eq!(view["broken"]["configured"], false);
        assert_eq!(view["broken"]["enabled"], false);
        assert_eq!(view["broken"]["transport"], "invalid");
    }

    #[test]
    fn agy_mcp_r4_stale_revision_rejected() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("mcp_config.json");
        std::fs::write(&path, r#"{"mcpServers":{"a":{"command":"x"}}}"#).unwrap();
        let old = read_revision(&path);
        std::fs::write(&path, r#"{"mcpServers":{"a":{"command":"y"}}}"#).unwrap();
        let err = write_config(&path, &old, &McpOp::Disable { name: "a".into() }).unwrap_err();
        assert!(err.contains("STALE_REVISION"), "{err}");
        let root: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(root["mcpServers"]["a"]["command"], "y");
    }

    #[test]
    fn agy_mcp_http_validate_and_create_conflict() {
        let mut cfg = serde_json::json!({"mcpServers":{"remote":{"serverUrl":"https://x.invalid/mcp","disabledTools":["del"]}}});
        let original = cfg.clone();
        set_enabled(&mut cfg, "remote", false).unwrap();
        set_enabled(&mut cfg, "remote", true).unwrap();
        assert_eq!(cfg, original);
        assert!(validate_server_value(&serde_json::json!({"serverUrl":"https://x"})).is_ok());
        assert!(validate_server_value(&serde_json::json!({"command":"mcp"})).is_ok());
        assert!(validate_server_value(&serde_json::json!({"foo":1})).is_err());
        assert!(validate_server_value(
            &serde_json::json!({"command":"mcp","authProviderType":"oauth"})
        )
        .is_err());
    }
    #[cfg(unix)]
    #[test]
    fn agy_mcp_ma4_symlink_paths_rejected_across_read_write_restore() {
        use std::os::unix::fs::symlink;
        let t = tempfile::tempdir().unwrap();
        let path = config_path(t.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let real = t.path().join("real.json");
        let original = br#"{"mcpServers":{"a":{"command":"orig"}}}"#;
        std::fs::write(&real, original).unwrap();
        symlink(&real, &path).unwrap();
        assert!(read_revision_result(&path)
            .unwrap_err()
            .contains("UNSAFE_PATH"));
        assert!(read_snapshot(&path).unwrap_err().contains("UNSAFE_PATH"));
        let backup = t.path().join("symlink-backup");
        assert!(snapshot_to_backup(&path, &backup)
            .unwrap_err()
            .contains("UNSAFE_PATH"));
        let expected = McpFileRevision {
            path_kind: "global".into(),
            sha256: sha256_hex(original),
            exists: true,
        };
        let err = write_config(&path, &expected, &McpOp::Disable { name: "a".into() }).unwrap_err();
        assert!(err.contains("UNSAFE_PATH"), "{err}");
        assert!(std::fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read(&real).unwrap(), original.to_vec());
        std::fs::remove_file(&path).unwrap();
        // 悬空链接不得被当作不存在
        symlink(t.path().join("missing-target.json"), &path).unwrap();
        assert!(read_revision_result(&path)
            .unwrap_err()
            .contains("UNSAFE_PATH"));
        assert!(snapshot_to_backup(&path, &backup)
            .unwrap_err()
            .contains("UNSAFE_PATH"));
        let err = restore_from_snapshot_if_current(&path, None, None, None).unwrap_err();
        assert!(err.contains("UNSAFE_PATH"), "{err}");
        assert!(std::fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn agy_mcp_f6_consecutive_external_mods_stop_blind_compensation_and_preserve_versions() {
        let t = tempfile::tempdir().unwrap();
        let path = config_path(t.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let v1 = br#"{"mcpServers":{"s":{"command":"v1"}}}"#;
        let out = br#"{"mcpServers":{"s":{"command":"ours"}}}"#;
        let v2 = br#"{"mcpServers":{"s":{"command":"v2"}}}"#;
        let v3 = br#"{"mcpServers":{"s":{"command":"v3-newest"}}}"#;

        let old_slot = atomic_temp_path(&path);
        std::fs::write(&old_slot, v1).unwrap();
        std::fs::write(&path, v2).unwrap();

        let hook_path = path.clone();
        BEFORE_SECOND_COMPENSATE_SWAP_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                // 第一次交换把 v1 放回 path 后、第二次交换前，外部再次写入 v3
                std::fs::write(&hook_path, v3).unwrap();
            }));
        });

        let err = compensate_restore(&path, &old_slot, out, "F6_TEST").unwrap_err();
        assert!(
            err.starts_with("ANTIGRAVITY_MCP_MANUAL_RECOVERY:")
                && err.contains("consecutive_concurrent"),
            "连续竞争应明确报告冲突并停止盲目补偿: {err}"
        );
        // 两个版本（path 上的 v2 与 preserved_old 上的 v3）必须都保留在磁盘上
        assert_eq!(std::fs::read(&path).unwrap(), v2);
        let dir = path.parent().unwrap();
        let temps: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| p != &path)
            .collect();
        assert!(
            temps
                .iter()
                .any(|p| std::fs::read(p).ok().as_deref() == Some(v3.as_slice())),
            "最新外部版本 v3 必须保留在现场: {temps:?}"
        );
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn agy_r3_g08_production_write_consecutive_conflict_returns_manual_recovery_code() {
        let t = tempfile::tempdir().unwrap();
        let path = config_path(t.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let v1 = br#"{"mcpServers":{"s1":{"command":"v1"}}}"#;
        let v1_other = br#"{"mcpServers":{"s1":{"command":"v1-other"}}}"#;
        let v2 = br#"{"mcpServers":{"s1":{"command":"v2"}}}"#;
        let v3 = br#"{"mcpServers":{"s1":{"command":"v3-newest"}}}"#;
        std::fs::write(&path, v1).unwrap();
        let (_, rev) = read_snapshot(&path).unwrap();

        let p_first = path.clone();
        let p_mid = path.clone();
        let p_second = path.clone();
        BEFORE_COMPENSATE_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                // 在第一次补偿交换前外部写入 v2
                std::fs::write(&p_mid, v2).unwrap();
            }));
        });
        BEFORE_SECOND_COMPENSATE_SWAP_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                // 在第二次补偿交换前外部再次写入 v3
                std::fs::write(&p_second, v3).unwrap();
            }));
        });
        let op = McpOp::Edit {
            name: "s1".into(),
            patch: EditPatch {
                command: Some("ours".into()),
                ..Default::default()
            },
        };
        let err = write_config_with_hook(&path, &rev, &op, || {
            // 原子交换前外部先写入 v1_other，触发补偿流程
            std::fs::write(&p_first, v1_other).unwrap();
        })
        .unwrap_err();
        BEFORE_COMPENSATE_HOOK.with(|h| *h.borrow_mut() = None);
        BEFORE_SECOND_COMPENSATE_SWAP_HOOK.with(|h| *h.borrow_mut() = None);

        assert!(
            err.starts_with("ANTIGRAVITY_MCP_MANUAL_RECOVERY:"),
            "must return dedicated manual recovery code, got: {err}"
        );
        assert!(err.contains("target="), "{err}");
        assert!(err.contains("preserved="), "{err}");
        assert!(
            !err.contains("v3-newest"),
            "must not leak MCP content: {err}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), v2);
        let dir = path.parent().unwrap();
        let temps: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| p != &path)
            .collect();
        assert!(
            temps
                .iter()
                .any(|p| std::fs::read(p).ok().as_deref() == Some(v3.as_slice())),
            "v3 must be preserved on disk: {temps:?}"
        );
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn agy_r6_j08_sqlite_write_failure_surfaces_error_and_blocks_blind_swap() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let path = config_path(&home);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();

        let v1 = br#"{"mcpServers":{"s1":{"command":"v1"}}}"#;
        std::fs::write(&path, v1).unwrap();
        let (_, rev) = read_snapshot(&path).unwrap();

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::dao::antigravity::ensure_tables_conn(&conn).unwrap();
        crate::database::dao::agent_tool::ensure_tool_rows_conn(&conn).unwrap();

        // 触发器阻止 INSERT/UPDATE ON antigravity_mcp_manual_recoveries，模拟写库失败
        conn.execute_batch(
            "CREATE TRIGGER agy_r6_j08_block_insert
             BEFORE INSERT ON antigravity_mcp_manual_recoveries
             BEGIN
                 SELECT RAISE(ABORT, 'simulated sqlite write failure');
             END;
             CREATE TRIGGER agy_r6_j08_block_update
             BEFORE UPDATE ON antigravity_mcp_manual_recoveries
             BEGIN
                 SELECT RAISE(ABORT, 'simulated sqlite write failure');
             END;",
        )
        .unwrap();

        let op = McpOp::Edit {
            name: "s1".into(),
            patch: EditPatch {
                command: Some("ours".into()),
                ..Default::default()
            },
        };
        let res = crate::commands::antigravity::change_antigravity_mcp_with(&home, &conn, op, rev);

        // 1) 持久化待核对意图写不成时：写库失败不得被吞掉，必须返回明确错误且零交换
        let err = res.expect_err("写库被触发器阻止时必须返回错误且零交换");
        assert!(
            err.contains("simulated sqlite write failure")
                || err.contains("ANTIGRAVITY_DATABASE_WRITE_FAIL")
                || err.contains("ANTIGRAVITY_DATABASE"),
            "写库失败不得被静默吞掉，必须上浮明确错误: {err}"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            v1,
            "持久化待核对意图写不成时必须零交换，正式文件保持 v1"
        );
    }

    #[test]
    fn agy_mcp_empty_and_whitespace_file_treated_as_empty_and_writable() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("mcp_config.json");

        // 1) 0 字节文件应被视为空对象且支持新建写入
        std::fs::write(&path, b"").unwrap();
        let (servers, rev) = read_snapshot(&path).unwrap();
        assert!(servers.as_object().unwrap().is_empty());
        assert!(rev.exists);
        let next_rev = write_config(
            &path,
            &rev,
            &McpOp::Create {
                name: "s1".into(),
                server: EditPatch {
                    command: Some("npx".into()),
                    ..Default::default()
                },
            },
        )
        .unwrap();
        let (servers_after, _) = read_snapshot(&path).unwrap();
        assert!(servers_after.as_object().unwrap().contains_key("s1"));
        assert!(!next_rev.sha256.is_empty());

        // 2) 纯空白文件同样视为安全空配置并可写入
        std::fs::write(&path, "  \n\t ").unwrap();
        let (servers_ws, rev_ws) = read_snapshot(&path).unwrap();
        assert!(servers_ws.as_object().unwrap().is_empty());
        write_config(
            &path,
            &rev_ws,
            &McpOp::Create {
                name: "s2".into(),
                server: EditPatch {
                    server_url: Some("https://example.invalid/mcp".into()),
                    ..Default::default()
                },
            },
        )
        .unwrap();
        let (servers_ws_after, _) = read_snapshot(&path).unwrap();
        assert!(servers_ws_after.as_object().unwrap().contains_key("s2"));

        // 3) BOM / 非法 JSON / 非对象根仍必须拒绝且零覆盖
        for (raw, code) in [
            ("\u{feff}", "ANTIGRAVITY_MCP_BOM"),
            ("{bad", "ANTIGRAVITY_MCP_PARSE_JSON"),
            ("[]", "ANTIGRAVITY_MCP_ROOT_TYPE"),
        ] {
            std::fs::write(&path, raw.as_bytes()).unwrap();
            let err = read_snapshot(&path).unwrap_err();
            assert!(err.contains(code), "expected {code}, got {err}");
        }
    }
}
