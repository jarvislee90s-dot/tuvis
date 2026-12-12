//! S5 远程 Web 外观快照：完整字段白名单 + 原主机核验后的原子 KV 持久化。
//! 桌面 `remote_ui_config` 仅作首次初值，网页保存使用独立键，不改桌面写入口。

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

pub const REMOTE_WEB_APPEARANCE_KEY: &str = "remote.web_appearance.v1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemoteAppearance {
    pub theme: String,
    pub text_size: String,
    pub ui_scale: u16,
    pub day_skin: String,
    pub night_skin: String,
    pub font: String,
    pub radius: u8,
    pub accent: String,
    /// 仅保存请求使用；读取和持久化快照都不携带此字段。
    #[serde(default, skip_serializing)]
    pub expected_host_id: String,
}

/// 保存请求允许携带的字段白名单；未知字段名在 JSON 反序列化边界直接拒绝。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RemoteAppearanceField {
    Theme,
    TextSize,
    UiScale,
    DaySkin,
    NightSkin,
    Font,
    Radius,
    Accent,
}

/// PUT 的线协议与持久化快照分离：初读前的请求可声明未知基线和真实编辑字段，
/// 旧请求不带这两个字段，仍按完整快照替换。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemoteAppearanceSaveRequest {
    theme: String,
    text_size: String,
    ui_scale: u16,
    day_skin: String,
    night_skin: String,
    font: String,
    radius: u8,
    accent: String,
    #[serde(default)]
    expected_host_id: String,
    #[serde(default)]
    base_known: Option<bool>,
    #[serde(default)]
    edited_fields: Vec<RemoteAppearanceField>,
}

impl Default for RemoteAppearance {
    fn default() -> Self {
        Self {
            theme: "system".into(),
            text_size: "standard".into(),
            ui_scale: 100,
            day_skin: "lpaper".into(),
            night_skin: "npaper".into(),
            font: "std".into(),
            radius: 12,
            accent: "edge".into(),
            expected_host_id: String::new(),
        }
    }
}

impl RemoteAppearance {
    pub fn validate(&self) -> Result<(), &'static str> {
        let valid = matches!(self.theme.as_str(), "light" | "dark" | "system")
            && matches!(
                self.text_size.as_str(),
                "small" | "compact" | "standard" | "large"
            )
            && matches!(self.ui_scale, 90 | 100 | 110 | 125)
            && matches!(self.day_skin.as_str(), "lpaper" | "lpure" | "lmist")
            && matches!(self.night_skin.as_str(), "npaper" | "npure" | "ndeep")
            && matches!(self.font.as_str(), "std" | "term" | "round" | "serif")
            && matches!(self.radius, 8 | 12 | 18 | 22)
            && matches!(self.accent.as_str(), "edge" | "top" | "tint" | "none");
        if valid {
            Ok(())
        } else {
            Err("REMOTE_APPEARANCE_INVALID")
        }
    }

    pub fn without_identity(mut self) -> Self {
        self.expected_host_id.clear();
        self
    }
}

impl RemoteAppearanceSaveRequest {
    pub fn expected_host_id(&self) -> &str {
        &self.expected_host_id
    }

    pub fn has_unknown_base(&self) -> bool {
        self.base_known == Some(false)
    }

    pub fn snapshot(&self) -> RemoteAppearance {
        RemoteAppearance {
            theme: self.theme.clone(),
            text_size: self.text_size.clone(),
            ui_scale: self.ui_scale,
            day_skin: self.day_skin.clone(),
            night_skin: self.night_skin.clone(),
            font: self.font.clone(),
            radius: self.radius,
            accent: self.accent.clone(),
            expected_host_id: self.expected_host_id.clone(),
        }
    }

    /// 初读前保存只把白名单内的已编辑字段合并进服务端当前完整快照。
    pub fn merge_edited_fields(&self, current: &RemoteAppearance) -> RemoteAppearance {
        let requested = self.snapshot();
        let mut merged = current.clone();
        for field in &self.edited_fields {
            match field {
                RemoteAppearanceField::Theme => merged.theme = requested.theme.clone(),
                RemoteAppearanceField::TextSize => merged.text_size = requested.text_size.clone(),
                RemoteAppearanceField::UiScale => merged.ui_scale = requested.ui_scale,
                RemoteAppearanceField::DaySkin => merged.day_skin = requested.day_skin.clone(),
                RemoteAppearanceField::NightSkin => {
                    merged.night_skin = requested.night_skin.clone()
                }
                RemoteAppearanceField::Font => merged.font = requested.font.clone(),
                RemoteAppearanceField::Radius => merged.radius = requested.radius,
                RemoteAppearanceField::Accent => merged.accent = requested.accent.clone(),
            }
        }
        merged.expected_host_id = requested.expected_host_id;
        merged
    }
}

/// 读取已保存快照；缺键、非法 JSON 或字段漂移都返回 None，由调用方回退产品默认。
pub fn read_saved(conn: &Connection) -> Option<RemoteAppearance> {
    let raw = crate::database::dao::settings::try_get_setting_conn(conn, REMOTE_WEB_APPEARANCE_KEY)
        .ok()
        .flatten()?;
    let snapshot = serde_json::from_str::<RemoteAppearance>(&raw).ok()?;
    snapshot.validate().ok()?;
    Some(snapshot.without_identity())
}

/// 单条 INSERT OR REPLACE 原子持久化；同一连接立即读回，失败不得报已保存。
pub fn save_atomic(
    conn: &Connection,
    snapshot: &RemoteAppearance,
) -> Result<RemoteAppearance, String> {
    snapshot.validate().map_err(str::to_owned)?;
    let clean = snapshot.clone().without_identity();
    let raw = serde_json::to_string(&clean)
        .map_err(|e| format!("REMOTE_APPEARANCE_ENCODE: 外观快照序列化失败：{e}"))?;
    crate::database::dao::settings::try_set_setting_conn(conn, REMOTE_WEB_APPEARANCE_KEY, &raw)
        .map_err(|e| format!("REMOTE_APPEARANCE_WRITE: 外观快照写入失败：{e}"))?;
    let stored =
        crate::database::dao::settings::try_get_setting_conn(conn, REMOTE_WEB_APPEARANCE_KEY)
            .map_err(|e| format!("REMOTE_APPEARANCE_READBACK: 外观快照读回失败：{e}"))?
            .ok_or_else(|| "REMOTE_APPEARANCE_READBACK: 外观快照读回后不存在".to_owned())?;
    let decoded = serde_json::from_str::<RemoteAppearance>(&stored)
        .map_err(|e| format!("REMOTE_APPEARANCE_READBACK: 外观快照读回失败：{e}"))?
        .without_identity();
    if decoded != clean {
        return Err("REMOTE_APPEARANCE_READBACK: 外观快照读回不一致".into());
    }
    Ok(decoded)
}

/// 旧桌面五字段配置只补初值；主题/倍率仍使用远程默认。
pub fn from_legacy(value: &serde_json::Value) -> RemoteAppearance {
    let mut snapshot = RemoteAppearance::default();
    if let Some(object) = value.as_object() {
        for (key, target) in [
            ("daySkin", &mut snapshot.day_skin),
            ("nightSkin", &mut snapshot.night_skin),
            ("font", &mut snapshot.font),
            ("accent", &mut snapshot.accent),
        ] {
            if let Some(value) = object.get(key).and_then(serde_json::Value::as_str) {
                *target = value.to_owned();
            }
        }
        if let Some(radius) = object.get("radius").and_then(serde_json::Value::as_u64) {
            snapshot.radius = radius as u8;
        }
    }
    if snapshot.validate().is_err() {
        RemoteAppearance::default()
    } else {
        snapshot
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        conn
    }

    #[test]
    fn complete_snapshot_roundtrip_is_atomic_and_excludes_identity() {
        let conn = memory();
        let snapshot = RemoteAppearance {
            theme: "dark".into(),
            text_size: "large".into(),
            ui_scale: 125,
            day_skin: "lmist".into(),
            night_skin: "ndeep".into(),
            font: "round".into(),
            radius: 22,
            accent: "tint".into(),
            expected_host_id: "host-a".into(),
        };
        let saved = save_atomic(&conn, &snapshot).unwrap();
        assert_eq!(saved.expected_host_id, "");
        assert_eq!(read_saved(&conn), Some(saved));
        let raw =
            crate::database::dao::settings::try_get_setting_conn(&conn, REMOTE_WEB_APPEARANCE_KEY)
                .unwrap()
                .unwrap();
        assert!(!raw.contains("expectedHostId"));
        assert!(raw.contains("\"textSize\":\"large\""));
        assert!(raw.contains("\"uiScale\":125"));
    }

    #[test]
    fn invalid_complete_snapshot_is_rejected_without_replacing_saved_value() {
        let conn = memory();
        let original = RemoteAppearance::default();
        save_atomic(&conn, &original).unwrap();
        let invalid = RemoteAppearance {
            ui_scale: 101,
            theme: "dark".into(),
            ..original.clone()
        };
        assert!(save_atomic(&conn, &invalid).is_err());
        assert_eq!(read_saved(&conn), Some(original));
    }

    #[test]
    fn legacy_skin_values_seed_defaults_without_browser_preferences() {
        let snapshot = from_legacy(&serde_json::json!({
            "daySkin": "lpure", "nightSkin": "npure", "font": "serif", "radius": 18, "accent": "top"
        }));
        assert_eq!(snapshot.day_skin, "lpure");
        assert_eq!(snapshot.night_skin, "npure");
        assert_eq!(snapshot.theme, "system");
        assert_eq!(snapshot.text_size, "standard");
        assert_eq!(snapshot.ui_scale, 100);
    }
}
