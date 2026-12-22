//! Antigravity 资源管理：作用域、发现与受管复制/恢复边界。
//!
//! P1 中 App 与 CLI 共用 `antigravity` 工具族，但资源作用域分开：
//! - `shared`: `~/.gemini/config/skills`（App 与 CLI 共享）
//! - `cliOnly`: `~/.gemini/antigravity-cli/skills`（仅 CLI）
//! 不提供 `appOnly`（官方未定义 App 专属全局目录），也不接管 `~/.gemini/skills`。
//!
//! 根据用户裁决，macOS 与 Windows 均采用事件触发式受管整包复制（其余未裁决/未支持平台
//! 保持关闭，`skill_write_enabled()` 返回 false）。发现与独立 MCP 文件管理在各平台可用。
//! 任何路径都不来自前端参数，统一由 home/scope 在后端构造。

pub mod actions;
pub mod deploy;
pub mod discovery;
pub mod ownership;
pub mod package;
pub mod preset;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 用户可选的 Antigravity Skill 资源作用域。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Scope {
    Shared,
    CliOnly,
}

impl Scope {
    pub fn dir(self, home: &Path) -> PathBuf {
        home.join(match self {
            Self::Shared => ".gemini/config/skills",
            Self::CliOnly => ".gemini/antigravity-cli/skills",
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::CliOnly => "cliOnly",
        }
    }
}

/// 稳定入口 ID：由「来源标签 + 入口相对路径」派生，不随文件内容改变。
pub fn stable_id(prefix: &str, value: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(prefix.as_bytes());
    h.update(b"\0");
    h.update(value.as_bytes());
    let d = h.finalize();
    let mut out = String::with_capacity(prefix.len() + 1 + 16);
    out.push_str(prefix);
    out.push(':');
    for b in &d[..8] {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// 文件系统安全的稳定目录名片段（Windows 禁用冒号；仅小写 hex）。
pub fn fs_token(prefix: &str, value: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(prefix.as_bytes());
    h.update(b"\0");
    h.update(value.as_bytes());
    let d = h.finalize();
    let mut out = String::with_capacity(prefix.len() + 1 + 16);
    for c in prefix.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    out.push('_');
    for b in &d[..8] {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod fs_token_tests {
    use super::fs_token;
    #[test]
    fn fs_token_has_no_colon_or_invalid() {
        let t = fs_token("agop", "skill-x:1");
        assert!(!t.contains(':'));
        assert!(t
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));
    }
}

/// 文件内容/元数据摘要（只读；不跟随目录链接）。
pub fn file_digest(path: &Path) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            h.update(b"meta\0");
            h.update(meta.len().to_le_bytes());
            if let Ok(modified) = meta.modified() {
                if let Ok(d) = modified.duration_since(std::time::UNIX_EPOCH) {
                    h.update(d.as_secs().to_le_bytes());
                    h.update(d.subsec_nanos().to_le_bytes());
                }
            }
            if meta.file_type().is_symlink() {
                if let Ok(target) = std::fs::read_link(path) {
                    h.update(b"symlink\0");
                    h.update(target.to_string_lossy().as_bytes());
                }
            } else if meta.is_file() {
                if let Ok(bytes) = std::fs::read(path) {
                    h.update(b"file\0");
                    h.update(bytes);
                }
            }
        }
        Err(_) => h.update(b"missing\0"),
    }
    let d = h.finalize();
    let mut out = String::with_capacity(64);
    for b in &d {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// 正式 Skill 写入开关：macOS 与 Windows 均已裁决采用事件触发式受管整包复制并开放，
/// Linux 等未裁决/未支持平台保持关闭。发现与独立全局 MCP 文件管理不受此门影响。
pub fn skill_write_enabled() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

/// 全局 MCP 文件管理在两端都独立可用（与 Skill 写入开关分离）。
pub fn mcp_write_enabled() -> bool {
    true
}

/// 当前平台受管 Skill 交付是否走整包复制（Windows / 验证用复制引擎）。
pub fn uses_managed_copy() -> bool {
    true
}

/// 资源发现条目（入口与实体分开；前端仅提交稳定 ID/作用域/修订）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryRef {
    pub id: String,
    pub label: String,
    pub path: String,
    pub scope: Option<Scope>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub broken: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub origin: String,
    pub scope: Option<Scope>,
    pub managed: bool,
    pub conflict: bool,
    pub revision: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub external_modified: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending_sync: bool,
    /// 有部署记录但目标缺失（不自动重建，只报告）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deploy_missing: bool,
    /// 仓库源缺失或不可读（目标保留，不自动重建）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub source_missing: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub source_unreadable: bool,
    /// 已同步受管，宿主可能需要重载/重启确认。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reload_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub origins: Vec<EntryRef>,
}

/// `list_antigravity_resources` 的返回体。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityResources {
    pub sources: Vec<Source>,
    pub app_installed: bool,
    pub cli_installed: bool,
    pub skill_write: bool,
    pub mcp_write: bool,
}

/// 发现入口：只读扫描；不得创建缺失目录或改写原生文件。
pub fn discover(home: &Path, project: Option<&Path>) -> Result<Vec<Source>, String> {
    discovery::discover(home, project)
}

/// 解析受管部署记录对应的仓库源摘要：兼容 `skill-<name>` 与 Manifest 非 `skill-` 前缀实体 ID。
pub(crate) fn repo_digest_for_extension(
    conn: &rusqlite::Connection,
    home: &Path,
    extension_id: &str,
) -> Option<Result<String, String>> {
    let repo = if let Some(name) = extension_id.strip_prefix("skill-") {
        home.join(".tuvis").join("skills").join(name)
    } else {
        let source_path: Option<String> = conn
            .query_row(
                "SELECT source_path FROM extensions WHERE id = ?1",
                rusqlite::params![extension_id],
                |row| row.get(0),
            )
            .ok();
        match source_path {
            Some(p) if !p.trim().is_empty() => std::path::PathBuf::from(p),
            _ => return None,
        }
    };
    if !repo.exists() {
        None
    } else {
        Some(package::digest_package(&repo))
    }
}

/// 面向 IPC 的资源总表：发现 + 安装识别 + 写入开关 + 当前部署归属装饰。
pub fn list_resources(home: &Path, project: Option<&Path>) -> Result<AntigravityResources, String> {
    let mut sources = discover(home, project)?;
    let install = crate::adapter::antigravity::detect_installations();
    // 受管标记/冲突按本地持久化部署记录与磁盘实际摘要回填；普通重扫只读不重建。
    if let Ok(conn) = crate::database::connection::DB.lock() {
        if let Ok(deployments) = crate::database::dao::antigravity::list_deployments_conn(&conn) {
            for src in &mut sources {
                if src.kind != "skill"
                    || !src.origin.contains("shared")
                        && !src.origin.contains("cliOnly")
                        && !src.origin.contains("cli")
                {
                    continue;
                }
                let target_path = src
                    .origins
                    .iter()
                    .find_map(|o| (!o.path.is_empty()).then_some(o.path.as_str()));
                let Some(path) = target_path else { continue };
                if let Some(rec) = deployments.iter().find(|d| d.target_key == path) {
                    let repo_digest = repo_digest_for_extension(&conn, home, &rec.extension_id);
                    let source_digest = match &repo_digest {
                        Some(Ok(d)) => actions::SourceDigest::Present(d.as_str()),
                        Some(Err(_)) => actions::SourceDigest::Unreadable,
                        None => actions::SourceDigest::Missing,
                    };
                    let st = actions::deployment_state(&conn, home, rec, source_digest);
                    src.managed = true;
                    src.scope = match rec.scope.as_str() {
                        "shared" => Some(Scope::Shared),
                        "cliOnly" => Some(Scope::CliOnly),
                        _ => None,
                    };
                    src.external_modified = st.external_modified;
                    src.pending_sync = st.pending_sync;
                    src.deploy_missing = st.deploy_missing;
                    src.source_missing = st.source_missing;
                    src.source_unreadable = st.source_unreadable;
                    src.reload_required = st.reload_required;
                    if st.conflict {
                        src.conflict = true;
                    }
                }
            }
        }
        let repo_sources = actions::list_repo_sources(home, &conn);
        for rs in repo_sources {
            if !sources.iter().any(|s| s.id == rs.id) {
                sources.push(rs);
            }
        }
    }
    Ok(AntigravityResources {
        sources,
        app_installed: install.app,
        cli_installed: install.cli,
        skill_write: skill_write_enabled(),
        mcp_write: mcp_write_enabled(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_repo_digest_resolves_non_skill_prefix_extension_id() {
        let dir = tempfile::tempdir().unwrap();
        let pkg = dir.path().join("manifest-skill");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(pkg.join("SKILL.md"), "---\nname: manifest-skill\n---\nbody").unwrap();

        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE extensions (id TEXT PRIMARY KEY, source_path TEXT);")
            .unwrap();
        conn.execute(
            "INSERT INTO extensions (id, source_path) VALUES (?1, ?2)",
            rusqlite::params!["ext-manifest-123", pkg.to_string_lossy().to_string()],
        )
        .unwrap();

        let res = repo_digest_for_extension(&conn, dir.path(), "ext-manifest-123");
        assert!(matches!(res, Some(Ok(ref d)) if !d.is_empty()));

        let missing = repo_digest_for_extension(&conn, dir.path(), "ext-nonexistent");
        assert!(missing.is_none());
    }
}
