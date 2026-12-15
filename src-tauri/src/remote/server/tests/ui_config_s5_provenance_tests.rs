// S5 初读竞态：未知基线的 PUT 只能合并真实编辑字段，旧 PUT 仍完整替换。
// 全部使用父模块内存 DeviceStore，不接触真实 HOME/TUVIS_HOME。
use super::*;
use tower::ServiceExt;

async fn put_json(
    state: &Arc<RemoteState>,
    cookie: &str,
    body: &serde_json::Value,
) -> (u16, serde_json::Value) {
    let response = router(state.clone())
        .oneshot(req(
            "PUT",
            "/m/api/v1/ui-config",
            Some(cookie),
            Some(&body.to_string()),
        ))
        .await
        .expect("ui-config PUT");
    let status = response.status().as_u16();
    let raw = body_string(response).await;
    let json = serde_json::from_str(&raw).unwrap_or_else(|error| {
        panic!("status={status}, invalid JSON body={raw:?}: {error}");
    });
    (status, json)
}

fn host_snapshot() -> crate::remote::appearance::RemoteAppearance {
    crate::remote::appearance::RemoteAppearance {
        theme: "dark".into(),
        text_size: "compact".into(),
        ui_scale: 110,
        day_skin: "lmist".into(),
        night_skin: "ndeep".into(),
        font: "serif".into(),
        radius: 22,
        accent: "top".into(),
        expected_host_id: String::new(),
    }
}

#[tokio::test]
async fn ui_config_unknown_base_merge_preserves_untouched_legacy_host_fields() {
    let mut state = test_state();
    Arc::get_mut(&mut state)
        .expect("exclusive test state")
        .ui_config_source = Box::new(|| {
        Some(
            r#"{"daySkin":"lpure","nightSkin":"npure","font":"term","radius":18,"accent":"tint"}"#
                .to_string(),
        )
    });
    let cookie = paired_cookie(&state, "ui-s5-initial-race-legacy");
    // 请求里的其他值故意全部不同于宿主机；只有 textSize 有权进入合并结果。
    let request = serde_json::json!({
        "theme": "dark",
        "textSize": "large",
        "uiScale": 125,
        "daySkin": "lmist",
        "nightSkin": "ndeep",
        "font": "round",
        "radius": 22,
        "accent": "none",
        "expectedHostId": "test-host-stable",
        "baseKnown": false,
        "editedFields": ["textSize"]
    });

    let (status, response) = put_json(&state, &cookie, &request).await;
    assert_eq!(status, 200);
    assert_eq!(
        response,
        serde_json::json!({
            "theme": "system",
            "textSize": "large",
            "uiScale": 100,
            "daySkin": "lpure",
            "nightSkin": "npure",
            "font": "term",
            "radius": 18,
            "accent": "tint",
            "hostId": "test-host-stable"
        })
    );
}

#[tokio::test]
async fn ui_config_unknown_base_merge_uses_current_saved_snapshot_and_only_listed_fields() {
    let state = test_state();
    let current = host_snapshot();
    state.store.with(|conn| {
        crate::remote::appearance::save_atomic(conn, &current).expect("seed current host snapshot")
    });
    let cookie = paired_cookie(&state, "ui-s5-initial-race-saved");
    let request = serde_json::json!({
        "theme": "light",
        "textSize": "large",
        "uiScale": 125,
        "daySkin": "lpure",
        "nightSkin": "npaper",
        "font": "round",
        "radius": 8,
        "accent": "none",
        "expectedHostId": "test-host-stable",
        "baseKnown": false,
        "editedFields": ["daySkin", "radius"]
    });

    let (status, response) = put_json(&state, &cookie, &request).await;
    assert_eq!(status, 200);
    assert_eq!(response["daySkin"], "lpure");
    assert_eq!(response["radius"], 8);
    assert_eq!(response["theme"], "dark");
    assert_eq!(response["textSize"], "compact");
    assert_eq!(response["uiScale"], 110);
    assert_eq!(response["nightSkin"], "ndeep");
    assert_eq!(response["font"], "serif");
    assert_eq!(response["accent"], "top");

    let expected = crate::remote::appearance::RemoteAppearance {
        day_skin: "lpure".into(),
        radius: 8,
        ..current
    };
    assert_eq!(
        state.store.with(crate::remote::appearance::read_saved),
        Some(expected)
    );
}

#[tokio::test]
async fn ui_config_put_without_provenance_retains_full_replace_semantics() {
    let state = test_state();
    state.store.with(|conn| {
        crate::remote::appearance::save_atomic(conn, &host_snapshot()).expect("seed host snapshot")
    });
    let cookie = paired_cookie(&state, "ui-s5-legacy-full-replace");
    let request = serde_json::json!({
        "theme": "light",
        "textSize": "small",
        "uiScale": 90,
        "daySkin": "lpaper",
        "nightSkin": "npure",
        "font": "std",
        "radius": 12,
        "accent": "edge",
        "expectedHostId": "test-host-stable"
    });

    let (status, response) = put_json(&state, &cookie, &request).await;
    assert_eq!(status, 200);
    for (field, value) in request.as_object().expect("request object") {
        if field != "expectedHostId" {
            assert_eq!(response.get(field), Some(value), "field {field}");
        }
    }
    assert!(response.get("baseKnown").is_none());
    assert!(response.get("editedFields").is_none());
}
