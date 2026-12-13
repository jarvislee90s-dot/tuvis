use super::*;
use crate::remote::pairing::DeviceStore;
use crate::services::zcode_control::command::PreparedSend;
use crate::services::zcode_control::types::{BoundTarget, TargetKey};

fn accepted_dispatch() -> (SqlLocalQueueStore, QueueActor, TargetKey, BoundTarget) {
    let store = SqlLocalQueueStore::new(DeviceStore::memory());
    let actor = QueueActor {
        device_id: "device".into(),
        device_name: "phone".into(),
    };
    let key = TargetKey {
        session_id: "session".into(),
    };
    let target = BoundTarget {
        session_id: key.session_id.clone(),
        workspace_path: "/synthetic".into(),
        workspace_identity: None,
        workspace_key: "/synthetic".into(),
        generation: 7,
        bridge_generation: Some(3),
        binding_lease: Some("lease-a".into()),
    };
    let command = EnqueueCommand {
        request_id: "request".into(),
        actor: actor.clone(),
        session_id: key.session_id.clone(),
        workspace_path: target.workspace_path.clone(),
        workspace_identity: None,
        draft: QueueDraft {
            text: "hello".into(),
            attachments: vec![],
        },
        prepared: PreparedSend::from_stored("hello".into()).unwrap(),
        edited_from: None,
    };
    store.enqueue(&command, 1).unwrap();
    store.claim_next(&key, &target, 2).unwrap().unwrap();
    store.store.with(|conn| {
        conn.execute("UPDATE zcode_send_queue SET state='accepted', receipt='{\"sendAdmission\":{\"delivery\":\"startNow\"}}' WHERE session_id=?1", [&key.session_id]).unwrap();
    });
    (store, actor, key, target)
}

#[test]
fn persisted_dispatch_remains_readable_as_legacy_two_element_tuple() {
    let (store, _, key, target) = accepted_dispatch();
    let json: String = store.store.with(|conn| {
        conn.query_row(
            "SELECT dispatch_target FROM zcode_send_queue WHERE session_id=?1",
            [&key.session_id],
            |r| r.get(0),
        )
        .unwrap()
    });
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value.as_array().unwrap().len(), 2);
    let (old_target, bridge): (BoundTarget, Option<u64>) = serde_json::from_str(&json).unwrap();
    assert_eq!(old_target.session_id, target.session_id);
    assert_eq!(old_target.workspace_path, target.workspace_path);
    assert_eq!(old_target.workspace_identity, target.workspace_identity);
    assert_eq!(old_target.workspace_key, target.workspace_key);
    assert_eq!(old_target.generation, target.generation);
    assert_eq!(old_target.binding_lease, None);
    assert_eq!(bridge, target.bridge_generation);
}

#[test]
fn persisted_dispatch_matches_same_live_lease() {
    let (store, _, key, target) = accepted_dispatch();
    assert!(store.matches_execution_target(&key, &target).unwrap());
}

#[test]
fn persisted_dispatch_with_different_lease_pauses_as_target_changed() {
    let (store, actor, key, mut target) = accepted_dispatch();
    target.binding_lease = Some("lease-b".into());
    assert!(!store.matches_execution_target(&key, &target).unwrap());
    store
        .mark_changed_execution_target(&key, &target, 3)
        .unwrap();
    let view = store.view(&actor, &key).unwrap();
    assert!(!view.auto_drain);
    assert_eq!(view.pause_reason.as_deref(), Some("target_changed"));
}

#[test]
fn reopening_dispatch_recovers_original_action_as_unknown_without_redispatch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("queue.sqlite");
    let open = || {
        let conn = rusqlite::Connection::open(&path).unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        SqlLocalQueueStore::new(DeviceStore::Owned(std::sync::Arc::new(
            std::sync::Mutex::new(conn),
        )))
    };
    let key = TargetKey {
        session_id: "session".into(),
    };
    let target = BoundTarget {
        session_id: key.session_id.clone(),
        workspace_path: "/synthetic".into(),
        workspace_identity: None,
        workspace_key: "/synthetic".into(),
        generation: 7,
        bridge_generation: Some(3),
        binding_lease: Some("lease-a".into()),
    };
    let store = open();
    let actor = QueueActor {
        device_id: "device".into(),
        device_name: "phone".into(),
    };
    let command = EnqueueCommand {
        request_id: "request".into(),
        actor: actor.clone(),
        session_id: key.session_id.clone(),
        workspace_path: target.workspace_path.clone(),
        workspace_identity: None,
        draft: QueueDraft {
            text: "hello".into(),
            attachments: vec![],
        },
        prepared: PreparedSend::from_stored("hello".into()).unwrap(),
        edited_from: None,
    };
    let item = store.enqueue(&command, 1).unwrap();
    let claim = store.claim_next(&key, &target, 2).unwrap().unwrap();
    drop(store);
    let store = open();
    let recovered = store.recover(3).unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].dispatch.item_id, item.item_id);
    assert_eq!(recovered[0].dispatch.ctx.action_id, claim.ctx.action_id);
    assert_eq!(recovered[0].dispatch.target, target);
    let state: String = store.store.with(|conn| {
        conn.query_row(
            "SELECT state FROM zcode_send_queue WHERE item_id=?1",
            [&item.item_id],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(state, "unknown");
    assert!(store.claim_next(&key, &target, 4).unwrap().is_none());
}

#[test]
fn restart_unconfirmed_is_not_overwritten_by_target_changed() {
    let (store, actor, key, mut target) = accepted_dispatch();
    store.mark_restart_unconfirmed(3).unwrap();
    target.binding_lease = Some("lease-b".into());
    store
        .mark_changed_execution_target(&key, &target, 4)
        .unwrap();
    let view = store.view(&actor, &key).unwrap();
    assert!(!view.auto_drain);
    assert_eq!(view.pause_reason.as_deref(), Some("unconfirmed"));
    let (restart, changed): (i64, i64) = store.store.with(|conn| conn.query_row(
        "SELECT coalesce(json_extract(receipt,'$._queueRestartUnconfirmed'),0), coalesce(json_extract(receipt,'$._queueTargetUnconfirmed'),0) FROM zcode_send_queue WHERE session_id=?1",
        [&key.session_id], |r| Ok((r.get(0)?, r.get(1)?))
    ).unwrap());
    assert_eq!((restart, changed), (1, 0));
}

#[test]
fn unprovable_target_preserves_restart_unconfirmed_pause() {
    let (store, actor, key, _) = accepted_dispatch();
    store.mark_restart_unconfirmed(3).unwrap();
    store.mark_unprovable_execution_target(&key, 4).unwrap();
    let view = store.view(&actor, &key).unwrap();
    assert!(!view.auto_drain);
    assert_eq!(view.pause_reason.as_deref(), Some("unconfirmed"));
    let (restart, target): (i64, i64) = store.store.with(|conn| conn.query_row(
        "SELECT coalesce(json_extract(receipt,'$._queueRestartUnconfirmed'),0), coalesce(json_extract(receipt,'$._queueTargetUnconfirmed'),0) FROM zcode_send_queue WHERE session_id=?1",
        [&key.session_id], |r| Ok((r.get(0)?, r.get(1)?))
    ).unwrap());
    assert_eq!((restart, target), (1, 0));
}

#[test]
fn legacy_two_element_dispatch_without_lease_does_not_match_live_target() {
    let (store, actor, key, target) = accepted_dispatch();
    let legacy = serde_json::to_string(&(&target, target.bridge_generation)).unwrap();
    store.store.with(|conn| {
        conn.execute(
            "UPDATE zcode_send_queue SET dispatch_target=?1 WHERE session_id=?2",
            rusqlite::params![legacy, key.session_id],
        )
        .unwrap();
    });
    assert!(!store.matches_execution_target(&key, &target).unwrap());
    store
        .mark_changed_execution_target(&key, &target, 3)
        .unwrap();
    let view = store.view(&actor, &key).unwrap();
    assert!(!view.auto_drain);
    assert_eq!(view.pause_reason.as_deref(), Some("target_changed"));
}
