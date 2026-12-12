//! 固定官方 controller.ts @ 3c5b227649371507ddc4eb46ac5133afe6db1cab 的任务行合同。
use super::{parse_task_address, parse_task_row};
use serde_json::{json, Value};

fn official_remote_row() -> Value {
    json!({
        "address": {
            "sourceServerId": "server-a", "remoteSessionId": "remote-a",
            "workspacePath": "/workspace/a", "workspaceIdentity": "identity-a", "taskId": "task-a"
        },
        "meta": {
            "taskId": "task-a", "traceId": "trace-a", "title": "Task A",
            "workspacePath": "/workspace/a", "workspaceIdentity": "identity-a",
            "createdAt": 1, "updatedAt": 1, "mode": "default"
        },
        "membership": {"pinned": false, "archived": false, "active": true},
        "sourceAvailability": "online", "liveStatus": "idle"
    })
}

#[test]
fn official_local_and_remote_rows_are_accepted() {
    let remote = official_remote_row();
    assert!(parse_task_row(&remote).is_some(), "完整远端官方行应被接受");
    let mut local = remote;
    let address = local["address"].as_object_mut().unwrap();
    for key in ["sourceServerId", "remoteSessionId", "workspaceIdentity"] {
        address.remove(key);
    }
    local["meta"]
        .as_object_mut()
        .unwrap()
        .remove("workspaceIdentity");
    assert!(
        parse_task_row(&local).is_some(),
        "无可选身份的本地官方行应被接受"
    );
}

#[test]
fn address_rejects_missing_required_fields() {
    for key in ["workspacePath", "taskId"] {
        let mut address = official_remote_row()["address"].clone();
        address.as_object_mut().unwrap().remove(key);
        assert!(
            parse_task_address(&address).is_none(),
            "缺少 {key} 必须拒绝"
        );
    }
}

#[test]
fn address_rejects_invalid_or_blank_values_for_all_five_fields() {
    for key in [
        "workspacePath",
        "taskId",
        "sourceServerId",
        "remoteSessionId",
        "workspaceIdentity",
    ] {
        for invalid in [json!(null), json!(42), json!(""), json!(" \t\n ")] {
            let mut address = official_remote_row()["address"].clone();
            address[key] = invalid.clone();
            assert!(
                parse_task_address(&address).is_none(),
                "{key}={invalid} 必须拒绝"
            );
        }
    }
}

#[test]
fn address_rejects_unknown_fields() {
    let mut address = official_remote_row()["address"].clone();
    address["unexpected"] = json!("value");
    assert!(
        parse_task_address(&address).is_none(),
        "strict address rejects unknown fields"
    );
}

#[test]
fn remote_session_requires_workspace_identity() {
    let mut address = official_remote_row()["address"].clone();
    address.as_object_mut().unwrap().remove("workspaceIdentity");
    assert!(parse_task_address(&address).is_none());
}

#[test]
fn row_rejects_missing_or_null_required_meta_fields() {
    for key in [
        "taskId",
        "traceId",
        "title",
        "workspacePath",
        "createdAt",
        "updatedAt",
        "mode",
    ] {
        let mut missing = official_remote_row();
        missing["meta"].as_object_mut().unwrap().remove(key);
        assert!(
            parse_task_row(&missing).is_none(),
            "meta 缺少 {key} 必须拒绝"
        );
        let mut null = official_remote_row();
        null["meta"][key] = Value::Null;
        assert!(parse_task_row(&null).is_none(), "meta.{key}=null 必须拒绝");
    }
}

#[test]
fn row_rejects_mismatched_address_and_meta_identity_fields() {
    for key in ["taskId", "workspacePath", "workspaceIdentity"] {
        let mut row = official_remote_row();
        row["meta"][key] = json!("different-value");
        assert!(
            parse_task_row(&row).is_none(),
            "meta.{key} mismatch must be rejected"
        );
    }
}

#[test]
fn row_rejects_identity_present_on_only_one_side() {
    for side in ["address", "meta"] {
        let mut row = official_remote_row();
        // 去掉 remote，单独验证 identity 双边一致。
        row["address"]
            .as_object_mut()
            .unwrap()
            .remove("remoteSessionId");
        row[side]
            .as_object_mut()
            .unwrap()
            .remove("workspaceIdentity");
        assert!(
            parse_task_row(&row).is_none(),
            "仅一侧有 identity 时必须拒绝: {side}"
        );
    }
}
