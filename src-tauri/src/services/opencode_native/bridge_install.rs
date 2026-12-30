//! OpenCode 服务插件桥的安装/卸载（B1 可信首次绑定的一次性配置）。
//!
//! 只改 `~/.config/opencode/opencode.json` 的 `plugins` 数组，并写入 Tuvis 私有的
//! `plugin.mjs` 与 `bridge.json`；不改 provider、模型、权限、agent 或用户会话。
//! 安装前保留一份 JSON 备份，卸载只移除 Tuvis 自己的路径。真实执行前由 GUI 显示
//! 影响面并取得用户确认（用户已接受“首次插件/hook 配置”原则）。

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

use super::bridge::BridgePaths;

#[path = "config_file.rs"]
mod config_file;
pub(in crate::services) use config_file::edit_config;

const PLUGIN_SOURCE: &str = include_str!("plugin.mjs");

#[derive(Clone, Debug)]
pub struct BridgeInstall {
    paths: BridgePaths,
    opencode_config: PathBuf,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeInstallStatus {
    pub plugin_path: String,
    pub config_path: String,
    pub plugin_installed: bool,
    pub config_registered: bool,
    pub backup_path: String,
    pub integrity: BridgeIntegrity,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum BridgeIntegrity {
    #[default]
    Missing,
    Partial,
    Current,
    Outdated,
    Conflict,
    Unreadable,
}

impl BridgeInstallStatus {
    pub fn unreadable() -> Self {
        Self {
            integrity: BridgeIntegrity::Unreadable,
            ..Self::default()
        }
    }

    pub fn is_unreadable(&self) -> bool {
        self.integrity == BridgeIntegrity::Unreadable
    }

    pub fn is_current(&self) -> bool {
        self.integrity == BridgeIntegrity::Current
    }

    pub fn is_missing(&self) -> bool {
        self.integrity == BridgeIntegrity::Missing
    }

    pub fn is_managed_registration(&self) -> bool {
        matches!(
            self.integrity,
            BridgeIntegrity::Current | BridgeIntegrity::Outdated
        )
    }
}

fn is_redirected(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

fn read_asset(path: &Path, max_bytes: u64) -> Result<Option<Vec<u8>>, BridgeIntegrity> {
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(BridgeIntegrity::Unreadable),
    };
    if is_redirected(&metadata) || !metadata.is_file() || metadata.len() > max_bytes {
        return Err(BridgeIntegrity::Conflict);
    }
    std::fs::read(path)
        .map(Some)
        .map_err(|_| BridgeIntegrity::Unreadable)
}

fn confirm_asset(path: &Path, limit: u64, before: Option<&[u8]>) -> Result<(), String> {
    let current =
        read_asset(path, limit).map_err(|state| format!("OpenCode bridge asset: {state:?}"))?;
    if current.as_deref() != before {
        return Err(
            "OPENCODE_BRIDGE_ASSET_CONFLICT: plugin asset changed during the operation".into(),
        );
    }
    Ok(())
}

// 先写新 inode，再发布目录项，避免原地修改旧文件或它的硬链接别名。
fn publish_asset(
    path: &Path,
    limit: u64,
    before: Option<&[u8]>,
    bytes: &[u8],
) -> Result<(), String> {
    use std::{
        io::Write,
        sync::atomic::{AtomicU64, Ordering},
    };
    if before == Some(bytes) {
        return confirm_asset(path, limit, before);
    }
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let temp = path.with_file_name(format!(
        ".tuvis-bridge-{}-{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp).map_err(|error| error.to_string())?;
    let written = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    let result = (|| {
        written.map_err(|error| error.to_string())?;
        confirm_asset(path, limit, before)?;
        if before.is_none() {
            // 创建首份资产时不覆盖在检查后出现的文件。
            std::fs::hard_link(&temp, path).map_err(|error| error.to_string())?;
            std::fs::remove_file(&temp).map_err(|error| error.to_string())
        } else {
            std::fs::rename(&temp, path).map_err(|error| error.to_string())
        }
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn asset_hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

// #209 合并版未登记摘要。只认该版的已知字节（LF / CRLF），不按文件名认领。
const LEGACY_BRIDGE_HASHES: [&str; 2] = [
    "c8a622d7d45fc46a8eacad73b55d6514393d92363e991503a0075d39e7a21b04",
    "778d4d92d8c818934060f69bbf419ba2845cdbb3cbe6467d8449f99885a5d6c2",
];

impl BridgeInstall {
    pub fn new(paths: BridgePaths, opencode_config: PathBuf) -> Self {
        Self {
            paths,
            opencode_config,
        }
    }

    /// 生产布局：`~/.tuvis/opencode-bridge` + `$XDG_CONFIG_HOME/opencode/opencode.json`
    /// （缺省 `~/.config/opencode/opencode.json`）。
    pub fn production(home: &Path, xdg_config_home: Option<&Path>) -> Self {
        let config_root = xdg_config_home
            .filter(|path| !path.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| home.join(".config"));
        Self::new(
            BridgePaths::production(home),
            config_root.join("opencode").join("opencode.json"),
        )
    }

    pub fn paths(&self) -> &BridgePaths {
        &self.paths
    }

    pub fn opencode_config(&self) -> &Path {
        &self.opencode_config
    }

    /// 插件在 OpenCode 配置里的条目。双端统一生成标准 file URL（空格、`#`、`%`
    /// 都要被编码）；转换失败直接报错，不退回原始路径拼接——拼接出来的条目会被
    /// OpenCode 当作相对路径或截断到 `#`，属于静默损坏配置。
    fn plugin_entry(&self) -> Result<String, String> {
        url::Url::from_file_path(&self.paths.plugin_dir)
            .map(|url| url.to_string())
            .map_err(|_| {
                "OPENCODE_BRIDGE_PLUGIN_PATH_UNENCODABLE: 插件目录无法转成标准 file URL".to_string()
            })
    }

    /// 兼容识别旧版非 Windows 写入的未编码 `file://<raw_path>` 条目，
    /// 仅在与标准 URL 不同时返回，供 install/uninstall/status 平滑迁移与清理。
    fn legacy_raw_plugin_entry(&self, encoded_entry: &str) -> Option<String> {
        #[cfg(not(windows))]
        {
            let raw = format!("file://{}", self.paths.plugin_dir.to_string_lossy());
            (raw != encoded_entry).then_some(raw)
        }
        #[cfg(windows)]
        {
            let _ = encoded_entry;
            None
        }
    }

    fn backup_path(&self) -> PathBuf {
        self.paths.dir.join("opencode.json.bak")
    }

    fn marker_path(&self) -> PathBuf {
        self.paths.plugin_dir.join(".tuvis-bridge-sha256")
    }

    fn validate_asset_dirs(&self) -> Result<(), BridgeIntegrity> {
        for path in [&self.paths.dir, &self.paths.plugin_dir] {
            match path.symlink_metadata() {
                Ok(metadata) if metadata.is_dir() && !is_redirected(&metadata) => {}
                Ok(_) => return Err(BridgeIntegrity::Conflict),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(BridgeIntegrity::Unreadable),
            }
        }
        Ok(())
    }

    fn read_marker(&self) -> Result<Option<Vec<u8>>, BridgeIntegrity> {
        let marker = read_asset(&self.marker_path(), 64)?;
        if marker.as_ref().is_some_and(|marker| {
            marker.len() != 64
                || !marker
                    .iter()
                    .all(|byte| matches!(*byte, b'0'..=b'9' | b'a'..=b'f'))
        }) {
            return Err(BridgeIntegrity::Conflict);
        }
        Ok(marker)
    }

    fn marker_belongs_to_install(marker: Option<&[u8]>, asset: Option<&[u8]>) -> bool {
        let Some(marker) = marker else {
            return true;
        };
        if asset.is_some_and(|asset| marker == asset_hash(asset).as_bytes()) {
            return true;
        }
        // 安装在发布文件后、更新 marker 前中断时，只认双方都是已知随包资产。
        let known = |digest: &[u8]| {
            digest == asset_hash(PLUGIN_SOURCE.as_bytes()).as_bytes()
                || LEGACY_BRIDGE_HASHES
                    .iter()
                    .any(|hash| digest == hash.as_bytes())
        };
        known(marker) && asset.is_none_or(|asset| known(asset_hash(asset).as_bytes()))
    }

    fn asset_owned(asset: &[u8], marker: Option<&[u8]>) -> bool {
        if asset == PLUGIN_SOURCE.as_bytes() {
            return true;
        }
        let digest = asset_hash(asset);
        LEGACY_BRIDGE_HASHES.contains(&digest.as_str())
            || marker.is_some_and(|marker| marker == digest.as_bytes())
    }

    /// 写入插件与配置。重复调用幂等；不删除用户已有的其它插件，且用 JSONC 无损编辑
    /// 保留注释/尾逗号/原始排版（OpenCode 把该文件当 JSONC）。
    pub fn install(&self) -> Result<BridgeInstallStatus, String> {
        let entry = self.plugin_entry()?;
        self.validate_asset_dirs()
            .map_err(|state| format!("OpenCode bridge directory: {state:?}"))?;
        let asset = read_asset(&self.paths.plugin_file, 1_048_576)
            .map_err(|state| format!("OpenCode bridge asset: {state:?}"))?;
        let marker = self
            .read_marker()
            .map_err(|state| format!("OpenCode bridge marker: {state:?}"))?;
        if !Self::marker_belongs_to_install(marker.as_deref(), asset.as_deref())
            || asset
                .as_ref()
                .is_some_and(|asset| !Self::asset_owned(asset, marker.as_deref()))
        {
            return Err(
                "OPENCODE_BRIDGE_ASSET_CONFLICT: plugin file is not managed by Tuvis".into(),
            );
        }
        #[cfg(windows)]
        {
            use crate::services::dsh_control::windows_security::{
                create_private_dir, verify_private,
            };
            let parent = self.paths.dir.parent().ok_or("bridge dir has no parent")?;
            std::fs::create_dir_all(parent).map_err(|e| format!("bridge parent: {e}"))?;
            for path in [&self.paths.dir, &self.paths.plugin_dir] {
                create_private_dir(path).map_err(|_| "cannot create private bridge directory")?;
                verify_private(path).map_err(|_| "bridge directory is not private")?;
            }
        }
        #[cfg(not(windows))]
        {
            std::fs::create_dir_all(&self.paths.dir).map_err(|e| format!("bridge dir: {e}"))?;
            set_mode(&self.paths.dir, 0o700)?;
            std::fs::create_dir_all(&self.paths.plugin_dir)
                .map_err(|e| format!("bridge plugin dir: {e}"))?;
            set_mode(&self.paths.plugin_dir, 0o700)?;
        }
        let marker_path = self.marker_path();
        let expected = PLUGIN_SOURCE.as_bytes();
        publish_asset(
            &self.paths.plugin_file,
            1_048_576,
            asset.as_deref(),
            expected,
        )?;
        publish_asset(
            &marker_path,
            64,
            marker.as_deref(),
            asset_hash(expected).as_bytes(),
        )?;
        let legacy_entry = self.legacy_raw_plugin_entry(&entry);
        let backup = self.backup_path();
        edit_config(&self.opencode_config, |content, original| {
            let cleaned = match legacy_entry.as_deref() {
                Some(raw) => remove_all_string_array(content, "plugins", raw)?,
                None => content.to_string(),
            };
            let next =
                crate::services::mcp::jsonc::upsert_string_array(&cleaned, "plugins", &entry)?;
            config_file::keep_first_backup(&backup, original.unwrap_or(b"{}"))?;
            Ok(next)
        })?;
        Ok(self.status())
    }

    /// 移除 Tuvis 自己的插件条目（含全部重复的旧版未编码遗留条目），保留其它条目、注释与插件文件（便于复核/重装）。
    pub fn uninstall(&self) -> Result<BridgeInstallStatus, String> {
        let entry = self.plugin_entry()?;
        let legacy_entry = self.legacy_raw_plugin_entry(&entry);
        edit_config(&self.opencode_config, |content, _| {
            let next = remove_all_string_array(content, "plugins", &entry)?;
            match legacy_entry.as_deref() {
                Some(raw) => remove_all_string_array(&next, "plugins", raw),
                None => Ok(next),
            }
        })?;
        Ok(self.status())
    }

    /// 手动卸载才调用。删除的文件必须匹配随包资产或之前登记的摘要；保留备份和外来文件。
    pub fn remove_managed_assets(&self) -> Result<(), String> {
        self.validate_asset_dirs()
            .map_err(|state| format!("OpenCode bridge directory: {state:?}"))?;
        let marker_path = self.marker_path();
        let marker = self
            .read_marker()
            .map_err(|state| format!("OpenCode bridge marker: {state:?}"))?;
        let asset = read_asset(&self.paths.plugin_file, 1_048_576)
            .map_err(|state| format!("OpenCode bridge asset: {state:?}"))?;
        if !Self::marker_belongs_to_install(marker.as_deref(), asset.as_deref()) {
            return Err("OPENCODE_BRIDGE_ASSET_CONFLICT: plugin marker was kept".into());
        }
        if let Some(asset) = asset {
            if !Self::asset_owned(&asset, marker.as_deref()) {
                return Err("OPENCODE_BRIDGE_ASSET_CONFLICT: plugin file was kept".into());
            }
            confirm_asset(&self.paths.plugin_file, 1_048_576, Some(&asset))?;
            std::fs::remove_file(&self.paths.plugin_file).map_err(|error| error.to_string())?;
        }
        if let Some(marker) = marker {
            confirm_asset(&marker_path, 64, Some(&marker))?;
            std::fs::remove_file(&marker_path).map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    pub fn status(&self) -> BridgeInstallStatus {
        use BridgeIntegrity::*;
        let registered = read_config_text(&self.opencode_config).and_then(|text| {
            let entry = self.plugin_entry()?;
            let has_encoded =
                crate::services::mcp::jsonc::string_array_contains(&text, "plugins", &entry)?;
            let has_legacy = match self.legacy_raw_plugin_entry(&entry) {
                Some(raw) => {
                    crate::services::mcp::jsonc::string_array_contains(&text, "plugins", &raw)?
                }
                None => false,
            };
            Ok((has_encoded, has_legacy))
        });
        let asset = self
            .validate_asset_dirs()
            .and_then(|_| read_asset(&self.paths.plugin_file, 1_048_576));
        let marker = if asset.is_ok() {
            self.read_marker()
        } else {
            Ok(None)
        };
        let config_registered = matches!(registered, Ok((true, _)) | Ok((_, true)));
        let integrity = match (&registered, &asset, &marker) {
            (_, Err(state), _) | (_, _, Err(state)) => *state,
            (Err(_), _, _) => Unreadable,
            (_, Ok(asset), Ok(marker))
                if !Self::marker_belongs_to_install(marker.as_deref(), asset.as_deref()) =>
            {
                Conflict
            }
            (Ok((false, false)), Ok(None), Ok(None)) => Missing,
            (_, Ok(None), _) => Partial,
            (_, Ok(Some(bytes)), Ok(marker)) if !Self::asset_owned(bytes, marker.as_deref()) => {
                Conflict
            }
            (Ok((false, false)), Ok(Some(_)), _) => Partial,
            // 仍存在旧版未编码条目（无论是否已与标准 URL 重复）时报告 Outdated，触发迁移清理。
            (Ok((_, true)), Ok(Some(_)), _) => Outdated,
            (Ok((true, false)), Ok(Some(bytes)), _) if bytes == PLUGIN_SOURCE.as_bytes() => Current,
            (Ok((true, false)), Ok(Some(_)), _) => Outdated,
        };
        BridgeInstallStatus {
            plugin_path: self.paths.plugin_file.to_string_lossy().into_owned(),
            config_path: self.opencode_config.to_string_lossy().into_owned(),
            plugin_installed: matches!(asset, Ok(Some(_))),
            config_registered,
            backup_path: self.backup_path().to_string_lossy().into_owned(),
            integrity,
        }
    }
}

fn remove_all_string_array(content: &str, key: &str, value: &str) -> Result<String, String> {
    let mut current = content.to_string();
    while crate::services::mcp::jsonc::string_array_contains(&current, key, value)? {
        let next = crate::services::mcp::jsonc::remove_string_array(&current, key, value)?;
        if next == current {
            break;
        }
        current = next;
    }
    Ok(current)
}

fn read_config_text(path: &Path) -> Result<String, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok("{}".into()),
        Err(error) => return Err(format!("read {}: {error}", path.display())),
    };
    if text.trim().is_empty() {
        Ok("{}".to_string())
    } else {
        Ok(text)
    }
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    /// `config_file::BACKUP_STAGED_HOOK` 是**进程级**注入缝（同一时刻只有一个槽），
    /// 而 `cargo test` 默认并行。任何会安装/改钩子的用例必须串行化，否则一个用例
    /// 装的钩子会被另一个用例 take 走（表现为 "钩子应保持未消费" 或 Disconnected）。
    /// 这是测试隔离约束，不放宽任何断言。
    static INSTALL_TEST_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn install_test_serial() -> std::sync::MutexGuard<'static, ()> {
        INSTALL_TEST_SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn fresh_bridge_is_missing_then_install_is_current() {
        let _serial = install_test_serial();
        let temp = tempfile::tempdir().unwrap();
        let installer = BridgeInstall::new(
            BridgePaths::in_dir(temp.path().join("bridge")),
            temp.path().join("opencode.json"),
        );

        let missing = installer.status();
        assert_eq!(missing.integrity, BridgeIntegrity::Missing);
        assert!(!missing.plugin_installed);
        assert!(!missing.config_registered);

        let current = installer.install().unwrap();
        assert_eq!(current.integrity, BridgeIntegrity::Current);
        assert!(current.plugin_installed);
        assert!(current.config_registered);
        assert_eq!(
            std::fs::read_to_string(installer.marker_path()).unwrap(),
            asset_hash(PLUGIN_SOURCE.as_bytes())
        );
    }

    #[test]
    fn status_is_partial_when_exact_plugin_entry_is_removed() {
        let _serial = install_test_serial();
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("opencode.json");
        let installer = BridgeInstall::new(
            BridgePaths::in_dir(temp.path().join("bridge")),
            config.clone(),
        );
        installer.install().unwrap();
        let similar_entry = format!("{}-other", installer.plugin_entry().unwrap());
        std::fs::write(
            &config,
            serde_json::json!({"plugins": [similar_entry]}).to_string(),
        )
        .unwrap();

        let status = installer.status();
        assert_eq!(status.integrity, BridgeIntegrity::Partial);
        assert!(status.plugin_installed);
        assert!(!status.config_registered);
    }

    #[test]
    fn digest_owned_previous_asset_is_outdated() {
        let _serial = install_test_serial();
        let temp = tempfile::tempdir().unwrap();
        let installer = BridgeInstall::new(
            BridgePaths::in_dir(temp.path().join("bridge")),
            temp.path().join("opencode.json"),
        );
        installer.install().unwrap();
        let previous = b"previous managed plugin";
        std::fs::write(&installer.paths.plugin_file, previous).unwrap();
        std::fs::write(installer.marker_path(), asset_hash(previous)).unwrap();

        assert_eq!(installer.status().integrity, BridgeIntegrity::Outdated);
        assert_eq!(
            installer.install().unwrap().integrity,
            BridgeIntegrity::Current
        );
    }

    #[test]
    fn foreign_asset_conflicts_and_is_preserved_by_install_and_cleanup() {
        let _serial = install_test_serial();
        let temp = tempfile::tempdir().unwrap();
        let installer = BridgeInstall::new(
            BridgePaths::in_dir(temp.path().join("bridge")),
            temp.path().join("opencode.json"),
        );
        installer.install().unwrap();
        let foreign = b"foreign plugin bytes";
        std::fs::write(&installer.paths.plugin_file, foreign).unwrap();
        let marker = std::fs::read(installer.marker_path()).unwrap();

        assert_eq!(installer.status().integrity, BridgeIntegrity::Conflict);
        assert!(installer.install().is_err());
        assert_eq!(
            std::fs::read(&installer.paths.plugin_file).unwrap(),
            foreign
        );
        installer.uninstall().unwrap();
        assert!(installer.remove_managed_assets().is_err());
        assert_eq!(
            std::fs::read(&installer.paths.plugin_file).unwrap(),
            foreign
        );
        assert_eq!(std::fs::read(installer.marker_path()).unwrap(), marker);
    }

    #[test]
    fn malformed_config_reports_unreadable() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("opencode.json");
        std::fs::write(&config, b"{\"plugins\": [").unwrap();
        let installer = BridgeInstall::new(BridgePaths::in_dir(temp.path().join("bridge")), config);

        assert_eq!(installer.status().integrity, BridgeIntegrity::Unreadable);
    }

    #[test]
    fn manual_cleanup_removes_owned_assets_and_preserves_user_config() {
        let _serial = install_test_serial();
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("opencode.json");
        std::fs::write(
            &config,
            br#"{"plugins":["user-plugin"],"provider":{"keep":true}}"#,
        )
        .unwrap();
        let installer = BridgeInstall::new(
            BridgePaths::in_dir(temp.path().join("bridge")),
            config.clone(),
        );
        installer.install().unwrap();
        installer.uninstall().unwrap();
        let config_before_cleanup = std::fs::read(&config).unwrap();

        installer.remove_managed_assets().unwrap();
        assert!(!installer.paths.plugin_file.exists());
        assert!(!installer.marker_path().exists());
        assert_eq!(std::fs::read(&config).unwrap(), config_before_cleanup);
        let value: Value = serde_json::from_slice(&config_before_cleanup).unwrap();
        assert_eq!(value["plugins"], serde_json::json!(["user-plugin"]));
        assert_eq!(value["provider"]["keep"], true);
        assert_eq!(installer.status().integrity, BridgeIntegrity::Missing);
    }

    #[test]
    fn install_merges_plugins_and_uninstall_removes_only_ours() {
        let _serial = install_test_serial();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let config = home.join(".config/opencode/opencode.json");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(
            &config,
            br#"{"plugins":["existing-plugin"],"provider":{"keep":true}}"#,
        )
        .unwrap();
        let installer = BridgeInstall::production(&home, None);
        let status = installer.install().unwrap();
        assert!(status.plugin_installed);
        assert!(status.config_registered);
        let value: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        let plugins = value["plugins"].as_array().unwrap();
        assert_eq!(plugins.len(), 2);
        assert_eq!(plugins[0], "existing-plugin");
        assert_eq!(
            plugins[1].as_str(),
            Some(installer.plugin_entry().unwrap().as_str())
        );
        assert_eq!(value["provider"]["keep"], true);
        let status = installer.uninstall().unwrap();
        assert!(!status.config_registered);
        let value: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(value["plugins"].as_array().unwrap().len(), 1);
        assert_eq!(value["plugins"][0], "existing-plugin");
    }

    #[test]
    fn install_and_uninstall_preserve_jsonc_comments_and_trailing_commas() {
        let _serial = install_test_serial();
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("opencode.json");
        std::fs::write(
            &config,
            "{\n  // keep this comment\n  \"plugins\": [\"existing\",], // trailing\n  \"x\": 1\n}\n",
        )
        .unwrap();
        let installer = BridgeInstall::new(
            BridgePaths::in_dir(temp.path().join("bridge")),
            config.clone(),
        );
        installer.install().unwrap();
        let installed = std::fs::read_to_string(&config).unwrap();
        assert!(installed.contains("// keep this comment"));
        assert!(installed.contains("// trailing"));
        assert!(installed.contains("existing"));
        assert!(installed.contains("plugin"));
        installer.uninstall().unwrap();
        let uninstalled = std::fs::read_to_string(&config).unwrap();
        assert!(uninstalled.contains("// keep this comment"));
        assert!(uninstalled.contains("existing"));
        assert!(!uninstalled.contains("opencode-bridge/plugin"));
    }

    #[test]
    fn install_is_idempotent_and_creates_missing_config() {
        let _serial = install_test_serial();
        let temp = tempfile::tempdir().unwrap();
        let installer = BridgeInstall::new(
            BridgePaths::in_dir(temp.path().join("bridge")),
            temp.path().join("config/opencode.json"),
        );
        installer.install().unwrap();
        let backup = installer.paths.dir.join("opencode.json.bak");
        let first_backup = std::fs::read(&backup).unwrap();
        installer.install().unwrap();
        let value: Value =
            serde_json::from_slice(&std::fs::read(installer.opencode_config()).unwrap()).unwrap();
        assert_eq!(value["plugins"].as_array().unwrap().len(), 1);
        // 重复安装不得把首次安装前的备份覆盖成「已含插件」的中间态。
        assert_eq!(std::fs::read(&backup).unwrap(), first_backup);
    }

    /// Windows 隔离安装夹具：只使用显式临时 home/XDG 根，不读进程环境或真实配置。
    #[cfg(windows)]
    fn isolated_windows_install(
        temp: &tempfile::TempDir,
    ) -> (std::path::PathBuf, std::path::PathBuf, BridgeInstall) {
        let home = temp.path().join("home");
        let xdg = temp.path().join("xdg");
        let config = xdg.join("opencode").join("opencode.json");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, br#"{"plugins":["existing-plugin"]}"#).unwrap();
        (
            home.clone(),
            config,
            BridgeInstall::production(&home, Some(xdg.as_path())),
        )
    }

    /// Windows 隔离验收：安装只使用显式临时 home/XDG 根，不落默认 `~/.config`。
    #[cfg(windows)]
    #[test]
    fn windows_install_is_isolated_to_explicit_temp_home() {
        let _serial = install_test_serial();
        let temp = tempfile::tempdir().unwrap();
        let (home, config, installer) = isolated_windows_install(&temp);

        let status = installer.install().unwrap();
        assert_eq!(
            std::path::Path::new(&status.config_path),
            config.as_path(),
            "explicit XDG root must receive the OpenCode config document"
        );
        assert!(
            std::path::Path::new(&status.plugin_path).starts_with(temp.path()),
            "plugin must stay inside the explicit temp home: {}",
            status.plugin_path
        );
        assert!(
            std::path::Path::new(&status.backup_path).starts_with(temp.path()),
            "backup must stay inside the explicit temp home: {}",
            status.backup_path
        );
        assert!(
            !home.join(".config/opencode/opencode.json").exists(),
            "explicit XDG root must prevent writes to the default config root"
        );
        let value: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(
            value["plugins"]
                .as_array()
                .and_then(|plugins| plugins.last())
                .and_then(Value::as_str),
            Some(installer.plugin_entry().unwrap().as_str()),
            "installed plugin entry must point at the temp-home plugin"
        );

        let status = installer.uninstall().unwrap();
        assert!(!status.config_registered);
        let value: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(value["plugins"], serde_json::json!(["existing-plugin"]));
    }

    /// 产品顺序是 install → start：安装期创建的桥目录必须能被 Windows 桥的
    /// 私有 ACL 校验接管，并能绑定本机命名管道。
    ///
    /// 若安装器只用普通 `create_dir_all` 建桥根，启动会因 DACL 非 protected
    /// 被 `BridgeRuntime::start` 拒绝；本用例是该缺口的 RED 守卫。
    #[cfg(windows)]
    #[tokio::test]
    async fn windows_installed_bridge_starts_from_private_temp_home() {
        use crate::services::opencode_native::{BridgeRuntime, DiscoveryInput};
        use std::sync::Arc;

        let temp = tempfile::tempdir().unwrap();
        let (home, _config, installer) = isolated_windows_install(&temp);
        installer.install().unwrap();

        let paths = BridgePaths::production(&home);
        let runtime = BridgeRuntime::start(
            paths.clone(),
            DiscoveryInput {
                state_file: temp.path().join("opencode-state.json"),
                home: home.clone(),
            },
            Arc::new(|_pid: u32| -> Option<i64> { None }),
        )
        .await
        .expect("installed bridge must start from its private temp home");
        crate::services::dsh_control::windows_security::verify_private(&paths.config)
            .expect("runtime bridge.json must remain private after publication");
        let bridge_config: Value =
            serde_json::from_slice(&std::fs::read(&paths.config).unwrap()).unwrap();
        assert!(
            paths.config.starts_with(temp.path()),
            "bridge config must stay inside the explicit temp home"
        );
        assert!(
            bridge_config
                .get("socket")
                .and_then(Value::as_str)
                .is_some_and(|endpoint| endpoint.starts_with(r"\\.\pipe\")),
            "bridge must bind a local named pipe, got: {bridge_config:?}"
        );
        runtime.shutdown().await;
    }

    #[cfg(windows)]
    fn icacls_dump(path: &Path) -> String {
        let out = std::process::Command::new("icacls")
            .arg(path)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout)
            .replace(&path.display().to_string(), "<F>")
            .trim()
            .to_string()
    }

    /// 合法路径（空格、#、%）必须生成标准 file URL，并由独立解析器还原到同一目录。
    #[cfg(windows)]
    #[test]
    fn windows_plugin_entry_is_standard_file_url_for_special_paths() {
        let _serial = install_test_serial();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("a b#c%d");
        std::fs::create_dir_all(&root).unwrap();
        let installer = BridgeInstall::new(
            BridgePaths::in_dir(root.join("bridge")),
            root.join("opencode.json"),
        );
        let entry = installer.plugin_entry().unwrap();
        assert!(entry.starts_with("file:///"), "{entry}");
        assert!(
            entry.contains("a%20b%23c%25d"),
            "特殊字符必须百分号编码：{entry}"
        );
        assert!(!entry.contains("\\") && !entry.contains(' ') && !entry.contains('#'));
        let back = url::Url::parse(&entry).unwrap().to_file_path().unwrap();
        assert_eq!(back, installer.paths.plugin_dir, "必须还原回原模块目录");
        installer.install().unwrap();
        assert!(installer.status().config_registered);
    }

    #[cfg(windows)]
    type TempWriteHook = Box<dyn FnOnce(&std::fs::File)>;

    #[cfg(windows)]
    thread_local! {
        static TEMP_WRITE: std::cell::RefCell<Option<TempWriteHook>> = Default::default();
        static CONFIG_PUBLISH: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = Default::default();
    }

    #[cfg(windows)]
    pub(super) fn before_temp_write(file: &std::fs::File) {
        if let Some(hook) = TEMP_WRITE.take() {
            hook(file);
        }
    }

    #[cfg(windows)]
    pub(super) fn before_config_publish() {
        if let Some(hook) = CONFIG_PUBLISH.take() {
            hook();
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_temp_config_is_private_before_writing() {
        let _serial = install_test_serial();
        use crate::services::dsh_control::windows_security::verify_private_file_handle;

        let temp = tempfile::tempdir().unwrap();
        let (_, _, installer) = isolated_windows_install(&temp);
        TEMP_WRITE.set(Some(Box::new(|file| {
            assert_eq!(file.metadata().unwrap().len(), 0);
            verify_private_file_handle(file).expect("empty replacement must already be private");
        })));
        installer.install().unwrap();
        assert!(
            TEMP_WRITE.take().is_none(),
            "temp write hook was not reached"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_replace_failure_preserves_original_and_private_first_backup() {
        let _serial = install_test_serial();
        use crate::services::dsh_control::windows_security::verify_private;
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

        let temp = tempfile::tempdir().unwrap();
        let (_, config, installer) = isolated_windows_install(&temp);
        let original = std::fs::read(&config).unwrap();
        let dacl = icacls_dump(&config);
        // 允许读与指纹复核，明确禁止删除/替换原文件。
        let locked = std::fs::OpenOptions::new()
            .read(true)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
            .open(&config)
            .unwrap();
        let error = installer.install().unwrap_err();
        drop(locked);
        assert!(
            error.starts_with("OPENCODE_BRIDGE_CONFIG_REPLACE_FAILED:"),
            "{error}"
        );
        assert_eq!(std::fs::read(&config).unwrap(), original);
        assert_eq!(icacls_dump(&config), dacl);
        assert!(!installer.status().config_registered);
        assert_eq!(
            std::fs::read_dir(config.parent().unwrap()).unwrap().count(),
            1
        );
        assert_eq!(std::fs::read(installer.backup_path()).unwrap(), original);
        verify_private(&installer.backup_path()).expect("first backup is retained and private");

        // 重试前外部更新配置；成功重试不得覆盖首次安装留下的恢复基线。
        std::fs::write(&config, br#"{"external":"edited-before-retry"}"#).unwrap();
        assert!(installer.install().unwrap().config_registered);
        assert_eq!(std::fs::read(installer.backup_path()).unwrap(), original);
    }

    /// Task 6A：首份 `.bak` 的**发布前失败**不得留下半份成品。
    ///
    /// 故障点在「受保护临时件已完整写入、尚未无覆盖发布」处：
    /// - 失败后最终 `.bak` 必须不存在（不能留半份，也不能是空文件）；
    /// - 目录里不得残留本实现的临时件；
    /// - 重试必须产出完整首备，内容等于首次读到的原文；
    /// - 已有首备时，失败/重试都不得覆盖它（内容与权限不变）。
    #[cfg(windows)]
    #[test]
    fn windows_first_backup_failure_before_publish_leaves_no_partial_bak() {
        use crate::services::dsh_control::windows_security::verify_private;
        let _serial = install_test_serial();

        let temp = tempfile::tempdir().unwrap();
        let (_, config, installer) = isolated_windows_install(&temp);
        let original = std::fs::read(&config).unwrap();
        let backup = installer.backup_path();
        assert!(
            !backup.exists(),
            "前置：首装前不得已有备份：{}",
            backup.display()
        );

        // 注入「staging 完成、发布前」的失败。
        *config_file::BACKUP_STAGED_HOOK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Box::new(|| {
            Err("OPENCODE_BRIDGE_CONFIG_BACKUP_STAGE_FAILED: injected".to_string())
        }));
        let error = installer.install().unwrap_err();
        assert!(
            error.contains("BACKUP_STAGE_FAILED"),
            "故障必须来自首备 staging：{error}"
        );
        assert!(
            !backup.exists(),
            "发布前失败不得留下最终 .bak：{}",
            backup.display()
        );
        // 同目录不得残留本实现产生的临时件（配置本身 + 目录条目相等）。
        let entries: Vec<String> = std::fs::read_dir(config.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries.len(), 1, "失败后目录里不得残留临时件：{entries:?}");

        // 重试（钩子已消费）必须产出完整首备。
        assert!(installer.install().unwrap().config_registered);
        assert_eq!(
            std::fs::read(&backup).unwrap(),
            original,
            "重试必须得到完整首备（等于原文）"
        );
        verify_private(&backup).expect("首备必须是私有");

        // 已存在首备后再次失败：不得覆盖它。
        let preserved = std::fs::read(&backup).unwrap();
        let dacl = icacls_dump(&backup);
        *config_file::BACKUP_STAGED_HOOK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Box::new(|| {
            Err("OPENCODE_BRIDGE_CONFIG_BACKUP_STAGE_FAILED: injected-again".to_string())
        }));
        // 已有首备时 `keep_first_backup` 必须**直接返回 Ok**（不重写、不覆盖），
        // 因此这次 install 会成功；钩子不被消费正是预期。这里断言的是「首备没被动过」。
        installer.uninstall().unwrap();
        assert!(
            installer.install().is_ok(),
            "已有首备时安装应继续进行，而不是因备份失败而报错"
        );
        assert!(
            config_file::BACKUP_STAGED_HOOK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_some(),
            "已有首备不得再次进入备份 staging（钩子应保持未消费）"
        );
        assert_eq!(
            std::fs::read(&backup).unwrap(),
            preserved,
            "已有首备不得被覆盖"
        );
        assert_eq!(icacls_dump(&backup), dacl, "已有首备权限不得改变");
        // 清理残留钩子，避免影响同进程后续用例。
        let _ = config_file::BACKUP_STAGED_HOOK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
    }

    #[cfg(windows)]
    #[test]
    fn windows_external_edit_before_publication_is_not_overwritten() {
        let _serial = install_test_serial();
        let temp = tempfile::tempdir().unwrap();
        let (_, config, installer) = isolated_windows_install(&temp);
        let moved = config.clone();
        let external = br#"{"external":true}"#;
        CONFIG_PUBLISH.set(Some(Box::new(move || {
            std::fs::write(moved, external).unwrap()
        })));
        let error = installer.install().unwrap_err();
        assert!(error.starts_with("OPENCODE_CONFIG_CONFLICT:"), "{error}");
        assert_eq!(std::fs::read(&config).unwrap(), external);
        assert_eq!(
            std::fs::read_dir(config.parent().unwrap()).unwrap().count(),
            1
        );
        assert!(!installer.status().config_registered);
    }

    #[cfg(windows)]
    #[test]
    fn windows_install_and_mcp_edit_keep_both_changes_and_jsonc() {
        use crate::services::mcp::{write_mcp_jsonc, McpConfig};
        use std::sync::mpsc;
        use std::time::Duration;
        // 与其它装钩子的用例共用同一串行域（钩子是进程级槽）。
        let _serial = install_test_serial();

        let temp = tempfile::tempdir().unwrap();
        let (_, config, installer) = isolated_windows_install(&temp);
        std::fs::write(
            &config,
            "{\n  // keep this comment\n  \"plugins\": [\"existing\",],\n  \"mcp\": {},\n}\n",
        )
        .unwrap();
        let initial = std::fs::read(&config).unwrap();
        let dacl = icacls_dump(&config);
        let (staged, staged_rx) = mpsc::channel();
        let (publish, publish_rx) = mpsc::channel();
        let install = installer.clone();
        let writer = std::thread::spawn(move || {
            CONFIG_PUBLISH.set(Some(Box::new(move || {
                staged.send(()).unwrap();
                publish_rx.recv_timeout(Duration::from_secs(15)).unwrap();
            })));
            install.install()
        });
        staged_rx.recv_timeout(Duration::from_secs(15)).unwrap();
        // 桥已读旧正文且临时件写完，此时真实路径必须仍是完整的旧文件。
        assert_eq!(std::fs::read(&config).unwrap(), initial);
        let (mcp_started, mcp_started_rx) = mpsc::channel();
        let (mcp_finished, mcp_finished_rx) = mpsc::channel();
        let alias = config
            .parent()
            .unwrap()
            .join("..")
            .join("opencode/opencode.json");
        let mcp = std::thread::spawn(move || {
            mcp_started.send(()).unwrap();
            let result = write_mcp_jsonc(
                &alias,
                &["mcp"],
                "isolated",
                &McpConfig {
                    command: "test-command".into(),
                    args: vec![],
                    env: Default::default(),
                },
            );
            mcp_finished.send(()).unwrap();
            result
        });
        mcp_started_rx
            .recv_timeout(Duration::from_secs(15))
            .unwrap();
        // 不让未加锁的 MCP 编辑偶然晚于桥发布，掩盖旧的丢更新问题。
        let finished_before_publish = mcp_finished_rx.recv_timeout(Duration::from_secs(1)).is_ok();
        publish.send(()).unwrap();
        writer.join().unwrap().unwrap();
        mcp.join().unwrap().unwrap();
        let text = std::fs::read_to_string(&config).unwrap();
        assert!(installer.status().config_registered);
        assert!(text.contains("// keep this comment"));
        let strict = text
            .replace("// keep this comment", "")
            .replace(",]", "]")
            .replace(",\n}", "\n}");
        let parsed: Value = serde_json::from_str(&strict).unwrap();
        assert_eq!(
            parsed["mcp"]["isolated"]["command"][0], "test-command",
            "MCP edit was lost"
        );
        assert!(
            !finished_before_publish,
            "MCP published while bridge held the transaction"
        );
        assert_eq!(icacls_dump(&config), dacl);
    }

    #[cfg(windows)]
    #[test]
    fn windows_plugin_entry_rejects_relative_directory() {
        let _serial = install_test_serial();
        let installer = BridgeInstall::new(
            BridgePaths::in_dir(PathBuf::from("relative-bridge")),
            PathBuf::from("unused.json"),
        );
        assert!(installer
            .plugin_entry()
            .unwrap_err()
            .starts_with("OPENCODE_BRIDGE_PLUGIN_PATH_UNENCODABLE:"));
    }

    /// 装卸不得改变用户已有受限配置文件的 DACL。
    #[cfg(windows)]
    #[test]
    fn windows_install_uninstall_preserve_existing_config_dacl() {
        let _serial = install_test_serial();
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("opencode.json");
        std::fs::write(&config, br#"{"plugins":["keep"]}"#).unwrap();
        let user = std::env::var("USERNAME").unwrap();
        let ok = std::process::Command::new("icacls")
            .arg(&config)
            .args(["/inheritance:r", "/grant:r"])
            .arg(format!("{user}:(R,W,D)"))
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "自建受限 DACL 失败");
        let before = icacls_dump(&config);
        let installer = BridgeInstall::new(
            BridgePaths::in_dir(temp.path().join("bridge")),
            config.clone(),
        );
        installer.install().unwrap();
        assert!(installer.status().config_registered);
        assert_eq!(icacls_dump(&config), before, "安装后 DACL 必须不变");
        installer.uninstall().unwrap();
        assert_eq!(icacls_dump(&config), before, "卸载后 DACL 必须不变");
        let mut entries: Vec<_> = std::fs::read_dir(temp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        entries.sort();
        assert_eq!(entries, ["bridge", "opencode.json"]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn per_op_mac_installer_registers_a_directory_with_index_js() {
        let _serial = install_test_serial();
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(home.join(".config/opencode")).unwrap();
        let installer = BridgeInstall::production(&home, None);
        let status = installer.install().unwrap();
        assert!(status.plugin_installed && status.config_registered);
        let paths = installer.paths();
        let bytes = std::fs::read(installer.opencode_config()).unwrap();
        let cfg: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let entry = cfg["plugins"][0].as_str().unwrap();
        let registered = tauri::Url::parse(entry).unwrap().to_file_path().unwrap();
        assert_eq!(registered, paths.plugin_dir);
        assert_eq!(paths.plugin_file, registered.join("index.js"));
        assert_eq!(
            std::fs::read(&paths.plugin_file).unwrap(),
            PLUGIN_SOURCE.as_bytes()
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn legacy_unencoded_file_entry_is_migrated_and_uninstalled_cleanly() {
        let _serial = install_test_serial();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("dir with spaces#1");
        let bridge_dir = root.join("bridge");
        let config = tmp.path().join("opencode.json");
        let installer = BridgeInstall::new(BridgePaths::in_dir(bridge_dir), config.clone());
        let encoded = installer.plugin_entry().unwrap();
        let legacy_raw = format!("file://{}", installer.paths.plugin_dir.to_string_lossy());
        assert_ne!(encoded, legacy_raw);
        assert!(encoded.contains("dir%20with%20spaces%231"));

        // 1) 仅有旧未编码条目 + 随包插件 -> status 报 Outdated，install 迁移替换无残留。
        std::fs::create_dir_all(&installer.paths.plugin_dir).unwrap();
        std::fs::write(&installer.paths.plugin_file, PLUGIN_SOURCE.as_bytes()).unwrap();
        std::fs::write(
            installer.marker_path(),
            asset_hash(PLUGIN_SOURCE.as_bytes()),
        )
        .unwrap();
        std::fs::write(
            &config,
            serde_json::json!({"plugins": ["keep-user", legacy_raw]}).to_string(),
        )
        .unwrap();

        let before = installer.status();
        assert_eq!(before.integrity, BridgeIntegrity::Outdated);
        assert!(before.config_registered);

        let after = installer.install().unwrap();
        assert_eq!(after.integrity, BridgeIntegrity::Current);
        let parsed: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(parsed["plugins"], serde_json::json!(["keep-user", encoded]));

        // 2) 同时残留旧未编码条目与新编码条目 -> status 报 Outdated，uninstall 一并清理。
        std::fs::write(
            &config,
            serde_json::json!({"plugins": ["keep-user", legacy_raw, encoded]}).to_string(),
        )
        .unwrap();
        assert_eq!(installer.status().integrity, BridgeIntegrity::Outdated);
        installer.uninstall().unwrap();
        let cleaned: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(cleaned["plugins"], serde_json::json!(["keep-user"]));
        assert_eq!(installer.status().integrity, BridgeIntegrity::Partial);

        // 3) 多个重复的旧未编码条目 -> install 与 uninstall 必须全部清净且保留其他插件。
        std::fs::write(
            &config,
            serde_json::json!({"plugins": ["keep-1", legacy_raw, legacy_raw, "keep-2"]})
                .to_string(),
        )
        .unwrap();
        assert_eq!(
            installer.install().unwrap().integrity,
            BridgeIntegrity::Current
        );
        let migrated: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(
            migrated["plugins"],
            serde_json::json!(["keep-1", "keep-2", encoded])
        );

        std::fs::write(
            &config,
            serde_json::json!({"plugins": ["keep-1", legacy_raw, encoded, legacy_raw, "keep-2"]})
                .to_string(),
        )
        .unwrap();
        installer.uninstall().unwrap();
        let wiped: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(wiped["plugins"], serde_json::json!(["keep-1", "keep-2"]));
    }
}
