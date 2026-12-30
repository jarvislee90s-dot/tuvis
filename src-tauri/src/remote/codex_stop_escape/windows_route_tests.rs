use super::*;
use crate::services::codex_desktop_ipc::{
    adapter::StopIpcFacts,
    capability::{CodexOperation, EffectiveOperations, EvidenceSource},
    reason_code as codes,
};

fn live() -> StopIpcFacts {
    let mut all = EffectiveOperations::unknown();
    let status = all.operations.get_mut(&CodexOperation::Interrupt).unwrap();
    status.allowed = true;
    status.implemented = true;
    status.reason_code = None;
    status.evidence = EvidenceSource::Shipped;
    StopIpcFacts {
        connected: true,
        operation: status.clone(),
        connection_epoch: 7,
        owner_epoch: 7,
        owner_generation: 8,
        write_generation: 2,
        policy_version: 3,
        fresh: true,
        active_turn: Some("t1".into()),
    }
}

fn scope() -> StopScope<'static> {
    StopScope {
        device: "paired",
        host: "stable-host",
        session: "original",
        thread: "original",
    }
}

#[test]
fn stop239_ipc_requires_current_permission_owner_exact_active_and_formal_turn() {
    // No desktop build number or text-send permission is required by this operation.
    let resolve = |facts| {
        resolve_stop_route(scope(), Ok(facts), Some("t1"), false, || {
            panic!("must not consult narrow provider")
        })
    };
    let StopRoute::Ipc(target) = resolve(live()) else {
        panic!("verified IPC lost");
    };
    assert_eq!(target.turn, "t1");
    let mut denied = live();
    denied.operation.allowed = false;
    denied.operation.reason_code = Some(codes::OPERATION_AUTO_ADAPT_OFF.into());
    assert!(
        matches!(resolve(denied), StopRoute::Unavailable(ref reason) if reason==codes::OPERATION_AUTO_ADAPT_OFF)
    );
    let mut stale = live();
    stale.fresh = false;
    let mut epoch = live();
    epoch.owner_epoch += 1;
    let mut none = live();
    none.active_turn = None;
    let mut mismatch = live();
    mismatch.active_turn = Some("t2".into());
    for facts in [stale, epoch, none, mismatch] {
        assert!(matches!(resolve(facts), StopRoute::Unavailable(_)));
    }
    assert!(matches!(resolve_stop_route(scope(), Ok(live()), None,false,
        || panic!("no formal proof is not a reason to switch channels")),StopRoute::Unavailable(ref r) if r=="stop_formal_target_unverified"));
}

#[test]
fn stop239_possible_write_or_policy_denial_never_probes_second_channel() {
    let mut disconnected = live();
    disconnected.connected = false;
    let mut denied = disconnected.clone();
    denied.operation.allowed = false;
    denied.operation.reason_code = Some(codes::OPERATION_AUTO_ADAPT_OFF.into());
    for (facts, may_have_acted) in [
        (Ok(disconnected.clone()), true),
        (Ok(denied), false),
        (Err("stop_device_unapproved"), false),
    ] {
        assert!(matches!(
            resolve_stop_route(scope(), facts, Some("t1"), may_have_acted, || panic!(
                "second native channel must receive zero calls"
            )),
            StopRoute::Unavailable(_)
        ));
    }
    let mut switched = live();
    switched.operation.implemented = false;
    switched.operation.allowed = false;
    switched.operation.evidence = EvidenceSource::None;
    switched.operation.reason_code = Some(codes::OPERATION_NO_EVIDENCE.into());
    switched.active_turn = Some("another-turn".into());
    assert!(matches!(
        resolve_stop_route(scope(), Ok(switched), Some("t1"), false, || panic!(
            "target mismatch must not even probe narrow"
        )),
        StopRoute::Unavailable(_)
    ));
    let mut observations = 0;
    let route = resolve_stop_route(scope(), Ok(disconnected), Some("t1"), false, || {
        observations += 1;
        Err("stop_windows_profile_unverified")
    });
    assert_eq!(observations, 1);
    assert!(matches!(route,StopRoute::Unavailable(ref r) if r=="stop_windows_profile_unverified"));
}
