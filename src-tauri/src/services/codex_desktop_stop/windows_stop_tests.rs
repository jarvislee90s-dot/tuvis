use super::*;
use std::sync::{atomic::AtomicUsize, mpsc, Arc};
use std::time::Duration;

fn scope() -> Scope {
    Scope {
        package: "fixture-1".into(),
        culture: 2052,
        host: "host-A".into(),
        pid: 7,
        creation: 11,
        login: (3, 44),
        hwnd: 55,
        thread: "thread-A".into(),
        turn: "turn-1".into(),
    }
}
const PROFILE: Profile = Profile {
    package: "fixture-1",
    culture: 2052,
    button_id: "stop-current",
    button_name: "fixture Stop",
    thread_prefix: "thread/",
    turn_prefix: "turn/",
};
fn facts() -> Facts {
    Facts {
        scope: scope(),
        official: true,
        unlocked: true,
        complete: true,
        matches: vec![vec![vec![3], vec![6], vec![9]]],
    }
}
fn end() -> Instant {
    Instant::now() + Duration::from_secs(3)
}
#[test]
fn stop239_t2_no_profile_or_incomplete_scope_is_never_offered() {
    assert_eq!(profile(&scope(), PRODUCTION), Err(Denied::Profile));
    let mut s = scope();
    s.turn.clear();
    assert!(freeze(&s, &facts(), &[PROFILE]).is_err());
}
#[test]
fn stop239_t2_uniqueness_is_not_a_prefix_or_title() {
    for n in [0, 1, 2] {
        let mut f = facts();
        f.matches.resize(n, vec![vec![1]]);
        assert_eq!(freeze(&scope(), &f, &[PROFILE]).is_ok(), n == 1);
    }
    let mut f = facts();
    f.complete = false;
    assert_eq!(freeze(&scope(), &f, &[PROFILE]), Err(Denied::Incomplete));
}
#[test]
fn stop239_t2_frozen_identity_changes_never_write() {
    let old = freeze(&scope(), &facts(), &[PROFILE]).unwrap();
    for mutate in [
        (|f: &mut Facts| f.official = false) as fn(&mut Facts),
        |f| f.scope.login.1 += 1,
        |f| f.scope.pid += 1,
        |f| f.scope.creation += 1,
        |f| f.scope.hwnd += 1,
        |f| f.scope.thread = "thread-B".into(),
        |f| f.scope.turn = "turn-2".into(),
        |f| f.unlocked = false,
        |f| f.scope.package.push('X'),
        |f| f.scope.culture += 1,
        |f| f.matches[0][0][0] += 1,
        |f| f.matches[0][1][0] += 1,
        |f| f.matches.clear(),
        |f| f.complete = false,
    ] {
        let mut f = facts();
        mutate(&mut f);
        let writes = AtomicUsize::new(0);
        let b = Boundary::default();
        admit(
            &old,
            &f,
            &[PROFILE],
            &b,
            end(),
            || true,
            || {
                writes.fetch_add(1, Ordering::SeqCst);
            },
        );
        assert_eq!(writes.load(Ordering::SeqCst), 0);
    }
}
#[test]
fn stop239_t2_scope_and_exact_control_required() {
    let s = scope();
    let ancestry = ["thread/thread-A", "turn/turn-1"];
    let check = |role, enabled, shown, invocable, id, name, anc: &[&str]| {
        matches_control(
            &s,
            &PROFILE,
            Control {
                button: role,
                enabled,
                visible: shown,
                invocable,
                id,
                name,
                ancestor_ids: anc,
            },
        )
    };
    assert!(check(
        true,
        true,
        true,
        true,
        "stop-current",
        "fixture Stop",
        &ancestry
    ));
    for flags in [
        (false, true, true, true),
        (true, false, true, true),
        (true, true, false, true),
        (true, true, true, false),
    ] {
        assert!(!check(
            flags.0,
            flags.1,
            flags.2,
            flags.3,
            "stop-current",
            "fixture Stop",
            &ancestry
        ));
    }
    assert!(!check(
        true,
        true,
        true,
        true,
        "other",
        "fixture Stop",
        &ancestry
    ));
    assert!(!check(
        true,
        true,
        true,
        true,
        "stop-current",
        "other",
        &ancestry
    ));
    assert!(!check(
        true,
        true,
        true,
        true,
        "stop-current",
        "fixture Stop",
        &["thread/thread-B", "turn/turn-1"]
    ));
    assert!(!check(
        true,
        true,
        true,
        true,
        "stop-current",
        "fixture Stop",
        &["thread/thread-A", "turn/turn-2"]
    ));
}
#[test]
fn stop239_t2_admission_checks_permit_at_boundary_and_writes_once() {
    let f = facts();
    let c = freeze(&scope(), &f, &[PROFILE]).unwrap();
    let b = Boundary::default();
    let writes = AtomicUsize::new(0);
    let call = |fresh| {
        admit(
            &c,
            &f,
            &[PROFILE],
            &b,
            end(),
            || fresh,
            || {
                writes.fetch_add(1, Ordering::SeqCst);
            },
        )
    };
    call(false);
    assert_eq!(writes.load(Ordering::SeqCst), 0);
    call(true);
    call(true);
    assert_eq!(writes.load(Ordering::SeqCst), 1);
}
#[test]
fn stop239_t2_expired_worker_is_not_replaced_or_permitted_to_write_late() {
    let slot = Arc::new(Slot::default());
    let (gate_tx, gate_rx) = mpsc::channel();
    let writes = Arc::new(AtomicUsize::new(0));
    let w = writes.clone();
    let b = Arc::new(Boundary::default());
    let deadline = Instant::now() + Duration::from_millis(250);
    let (entered, entered_rx) = mpsc::channel();
    let slot2 = slot.clone();
    let b2 = b.clone();
    let caller = std::thread::spawn(move || {
        slot2.run(deadline, b2, move |b| {
            entered.send(()).unwrap();
            gate_rx.recv().unwrap();
            if b.start(deadline) {
                w.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        })
    });
    entered_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(caller.join().unwrap(), Err(Denied::Timeout));
    assert_eq!(
        slot.run(end(), Arc::default(), |_| Ok(())),
        Err(Denied::Busy)
    );
    gate_tx.send(()).unwrap();
    wait_finished(&b);
    assert_eq!(writes.load(Ordering::SeqCst), 0);
}
fn wait_finished(b: &Boundary) {
    let d = end();
    while !b.finished() {
        assert!(Instant::now() < d);
        std::thread::yield_now();
    }
}
#[test]
fn stop239_t2_inflight_com_timeout_is_not_proof_of_done() {
    let slot = Arc::new(Slot::default());
    let (gate_tx, gate_rx) = mpsc::channel();
    let (started, rx) = mpsc::channel();
    let b = Arc::new(Boundary::default());
    let b2 = b.clone();
    let caller = std::thread::spawn(move || {
        let d = Instant::now() + Duration::from_millis(250);
        slot.run(d, b2, move |b| {
            assert!(b.start(d));
            started.send(()).unwrap();
            gate_rx.recv().unwrap();
            Ok(())
        })
    });
    rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(caller.join().unwrap(), Err(Denied::Timeout));
    assert!(b.may_have_acted());
    assert!(!b.finished());
    gate_tx.send(()).unwrap();
    wait_finished(&b);
}

#[test]
fn stop239_t2_prefix_match_not_usable_on_node_depth_cycle_or_provider_error() {
    struct WalkFixture {
        matched: usize,
        fail_step: bool,
        cycle: bool,
    }
    impl Topology for WalkFixture {
        type Node = usize;
        fn runtime(&mut self, n: &usize) -> Result<Vec<i32>, Denied> {
            Ok(vec![*n as i32])
        }
        fn child(&mut self, n: &usize) -> Result<Option<usize>, Denied> {
            Ok((*n < 2).then_some(n + 1))
        }
        fn sibling(&mut self, n: &usize) -> Result<Option<usize>, Denied> {
            if self.fail_step {
                return Err(Denied::Incomplete);
            }
            Ok((self.cycle && *n == 1).then_some(1))
        }
        fn enter(&mut self, n: &usize, _: &[Vec<i32>]) -> Result<(), Denied> {
            if *n == 1 {
                self.matched += 1;
            }
            Ok(())
        }
        fn leave(&mut self) {}
    }
    for (depth, nodes, cycle, fail, complete) in [
        (2, 3, false, false, true),
        (1, 3, false, false, false),
        (2, 2, false, false, false),
        (3, 9, true, false, false),
        (2, 3, false, true, false),
    ] {
        let mut f = WalkFixture {
            matched: 0,
            fail_step: fail,
            cycle,
        };
        let r = walk_complete(&mut f, 0, end(), depth, nodes);
        assert_eq!(f.matched, 1);
        assert_eq!(r.is_ok(), complete);
        if !complete {
            assert_eq!(r, Err(Denied::Incomplete));
        }
    }
}

#[test]
fn stop239_t2_unknown_required_ui_properties_never_count_or_admit() {
    let properties = [
        ButtonProperty::Enabled,
        ButtonProperty::Offscreen,
        ButtonProperty::InvokeAvailable,
    ];
    let expected = |p| {
        if p == ButtonProperty::Offscreen {
            0
        } else {
            -1
        }
    };
    assert_eq!(
        required_button_flags(|p, no_default| {
            assert!(no_default);
            Ok(Some(expected(p)))
        }),
        Ok((true, true, true, true))
    );
    for unknown in properties {
        for wrong in [None, Some(1)] {
            assert_eq!(
                required_button_flags(|p, no_default| {
                    assert!(no_default);
                    Ok(if p == unknown {
                        wrong
                    } else {
                        Some(expected(p))
                    })
                }),
                Err(Denied::Incomplete)
            );
        }
    }
    assert_eq!(
        required_button_flags(|p, no_default| {
            assert!(no_default);
            Ok(Some(if p == ButtonProperty::Offscreen {
                -1
            } else {
                expected(p)
            }))
        }),
        Ok((true, true, false, true))
    );
}

#[test]
fn stop239_t2_reports_parent_and_leaf_identity_separately() {
    let old = vec![vec![1], vec![2], vec![3]];
    assert_eq!(compare_element_path(&old, &old), Some((true, true)));
    assert_eq!(
        compare_element_path(&old, &[vec![1], vec![2], vec![4]]),
        Some((false, true))
    );
    assert_eq!(
        compare_element_path(&old, &[vec![1], vec![5], vec![3]]),
        Some((true, false))
    );
    assert_eq!(compare_element_path(&old, &[]), None);
}

fn loaded(thread: &str, turn: &str) -> LoadedWitness {
    LoadedWitness {
        thread: thread.into(),
        turn: turn.into(),
    }
}
#[test]
fn stop239_t2_unique_loaded_window_requires_complete_distinct_binding_before_write() {
    let s = scope();
    let f = facts();
    let c = freeze(&s, &f, &[PROFILE]).unwrap();
    for (second, may) in [
        (Some(loaded(&s.thread, &s.turn)), false),
        (Some(loaded(&s.thread, "turn-other")), false),
        (Some(loaded("thread-B", &s.turn)), false),
        (None, false),
        (Some(loaded("thread-B", "turn-B")), true),
    ] {
        let b = Boundary::default();
        let writes = AtomicUsize::new(0);
        let ws = [
            WindowWitness {
                hwnd: s.hwnd,
                loaded: Some(loaded(&s.thread, &s.turn)),
            },
            WindowWitness {
                hwnd: 99,
                loaded: second,
            },
        ];
        if unique_loaded_window(&s, &ws).is_ok() {
            admit(
                &c,
                &f,
                &[PROFILE],
                &b,
                end(),
                || true,
                || {
                    writes.fetch_add(1, Ordering::SeqCst);
                },
            );
        }
        assert_eq!(writes.load(Ordering::SeqCst), usize::from(may));
    }
    assert!(unique_loaded_window(&s, &[]).is_err());
    assert!(unique_loaded_window(
        &s,
        &[WindowWitness {
            hwnd: s.hwnd,
            loaded: Some(loaded(&s.thread, "wrong"))
        }]
    )
    .is_err());
}

#[test]
fn stop239_t2_loaded_anchors_require_exact_unique_ordered_visible_parent_chain() {
    assert!(LoadedAnchorScan::observes(&PROFILE, "thread/thread-A"));
    assert!(!LoadedAnchorScan::observes(&PROFILE, "history/thread-A"));
    let mut scan = LoadedAnchorScan::default();
    scan.observe(&PROFILE, "thread/thread-A", &[vec![1], vec![2]], true)
        .unwrap();
    scan.observe(&PROFILE, "turn/turn-1", &[vec![1], vec![2], vec![3]], true)
        .unwrap();
    assert_eq!(scan.witness(), Ok(loaded("thread-A", "turn-1")));
    assert!(scan
        .observe(&PROFILE, "thread/thread-B", &[vec![8]], true)
        .is_err());
    let mut scan = LoadedAnchorScan::default();
    assert!(scan
        .observe(&PROFILE, "thread/thread-A", &[vec![1], vec![2]], false)
        .is_err());
    assert!(scan.witness().is_err());
    scan.observe(&PROFILE, "thread/thread-A", &[vec![1], vec![2]], true)
        .unwrap();
    assert!(scan.witness().is_err());
    scan.observe(&PROFILE, "turn/turn-1", &[vec![1], vec![8]], true)
        .unwrap();
    assert!(scan.witness().is_err());
}

#[test]
fn stop239_t2_probe_final_identity_is_unknown_on_lock_or_incomplete_read() {
    assert_eq!(probe_final_identity(&Ok::<(), Denied>(())), Some(true));
    for err in [
        Denied::Locked,
        Denied::Target,
        Denied::Incomplete,
        Denied::Timeout,
    ] {
        assert_eq!(probe_final_identity(&Err::<(), _>(err)), None);
    }
}

#[test]
fn stop239_claimed_invoke_checks_noop_expiry_and_retains_worker_guard() {
    use std::cell::Cell;
    use std::time::{Duration, Instant};
    struct Guard<'a>(&'a Cell<bool>);
    impl Drop for Guard<'_> {
        fn drop(&mut self) {
            self.0.set(true)
        }
    }
    for (authorized, claimed, expired, expected) in [
        (true, true, false, 1),
        (false, true, false, 0),
        (true, false, false, 0),
        (true, true, true, 0),
    ] {
        let ended = Cell::new(false);
        let count = Cell::new(0);
        let guard = claimed.then(|| Guard(&ended));
        invoke_guarded(
            authorized,
            guard,
            if expired {
                Instant::now()
            } else {
                Instant::now() + Duration::from_secs(1)
            },
            || {
                assert!(!ended.get(), "actual provider call must own the boundary");
                count.set(count.get() + 1);
            },
        );
        assert_eq!(count.get(), expected);
        assert_eq!(ended.get(), claimed);
    }
}
