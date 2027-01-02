//! #239 专用 Windows Stop。只读采样独立公开；观察与写端不注册为 Tauri 或 HTTP 命令。
//! Windows UIA 没有 expectedTurnId CAS；任一版本若不能证明原控件不会被新回合复用，
//! 不得登记在 production profile。没有原生样本时只有 probe，可运行 ≠ 已证实可写。
#[cfg(feature = "codex-ordinary-native")]
use super::windows_stop::Boundary;
use super::windows_stop::{
    self, Candidate, Control, Denied, Facts, Profile, Scope, Slot, PRODUCTION,
};
use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
#[cfg(feature = "codex-ordinary-native")]
use windows::Win32::UI::Accessibility::{IUIAutomationInvokePattern, UIA_InvokePatternId};
mod identity;
mod tree;
use tree::{Apartment, Filter, Reader};

fn slot() -> &'static Arc<Slot> {
    static SLOT: OnceLock<Arc<Slot>> = OnceLock::new();
    SLOT.get_or_init(Default::default)
}
fn current(
    scope: &Scope,
    p: &Profile,
    reader: &Reader,
    d: Instant,
) -> Result<(tree::Frame, Facts), Denied> {
    // Full snapshot of the verified host's windows, not just the requested HWND.
    // For each window the reviewed active thread/turn namespace must yield positive
    // evidence. A second unknown or matching window is not unique.
    let windows = identity::bound_process_windows(scope, d)?;
    let mut loaded = Vec::with_capacity(windows.len());
    let mut frame = None;
    // Examine other windows first and the bound target last so final target parent
    // proof stays as close to the call boundary as possible.
    let ordered = windows
        .iter()
        .filter(|h| h.hwnd != scope.hwnd)
        .chain(windows.iter().filter(|h| h.hwnd == scope.hwnd));
    for host in ordered {
        let f = reader.frame(host, Filter::Reviewed(scope, p), d)?;
        if f.culture != scope.culture {
            return Err(Denied::Profile);
        }
        loaded.push(windows_stop::WindowWitness {
            hwnd: host.hwnd,
            loaded: Some(f.loaded.witness()?),
        });
        if host.hwnd == scope.hwnd {
            frame = Some(f);
        }
    }
    windows_stop::unique_loaded_window(scope, &loaded)?;
    // A window opened/closed/recreated during traversal invalidates this whole sample.
    if identity::bound_process_windows(scope, d)? != windows {
        return Err(Denied::Target);
    }
    let frame = frame.ok_or(Denied::Target)?;
    // Thread and turn are counted ONLY if found in verified, ordered, active ancestor IDs;
    // the server scope by itself never fabricates that evidence.
    let f = Facts {
        scope: scope.clone(),
        official: true,
        unlocked: true,
        complete: true,
        matches: frame.matches.iter().map(|(p, _)| p.clone()).collect(),
    };
    Ok((frame, f))
}
// T4 owns caller wiring, ticket/ledger and revocation. Neither a mock nor a query flag can
// alter the production profiles. These synchronous facades belong on a blocking caller.
#[allow(dead_code)]
pub(crate) fn observe_stop(scope: Scope, deadline: Instant) -> Result<Candidate, Denied> {
    let p = windows_stop::profile(&scope, PRODUCTION)?;
    slot().run(deadline, Arc::default(), move |_| {
        let _mta = Apartment::enter()?;
        let reader = Reader::new()?;
        let (_, f) = current(&scope, p, &reader, deadline)?;
        windows_stop::freeze(&scope, &f, PRODUCTION)
    })
}
/// Observe a candidate only within the server-bound official Desktop process.
/// Empty production profiles short-circuit before spawning a worker or enumerating windows.
#[cfg(feature = "codex-ordinary-native")]
pub(crate) fn observe_narrow_candidate(
    pid: u32,
    host_id: &str,
    thread: &str,
    turn: &str,
    deadline: Instant,
) -> Result<
    (
        Candidate,
        crate::database::dao::codex_windows_stop_attempt::EvidenceRoute,
    ),
    &'static str,
> {
    use crate::database::dao::codex_windows_stop_attempt::EvidenceRoute;
    if PRODUCTION.is_empty() {
        return Err(reason(Denied::Profile));
    }
    if pid == 0 {
        return Err(reason(Denied::Target));
    }
    let host_id = host_id.to_owned();
    let thread = thread.to_owned();
    let turn = turn.to_owned();
    let result = slot()
        .run(deadline, Arc::default(), move |_| {
            let _mta = Apartment::enter()?;
            let reader = Reader::new()?;
            let windows: Vec<_> = identity::official_windows(deadline)?
                .into_iter()
                .filter(|h| h.pid == pid)
                .collect();
            // Strict bound on window identification. If a future reviewed profile supports
            // several windows it needs its own explicit acceptance before relaxing this.
            let [h] = windows.as_slice() else {
                return Err(Denied::Ambiguous);
            };
            let profiles: Vec<_> = PRODUCTION
                .iter()
                .filter(|p| p.package == h.package)
                .collect();
            let [profile] = profiles.as_slice() else {
                return Err(Denied::Profile);
            };
            let scope = Scope {
                host: host_id,
                pid,
                creation: h.creation,
                login: h.login,
                hwnd: h.hwnd,
                package: h.package.clone(),
                culture: profile.culture,
                thread,
                turn,
            };
            let (_, facts) = current(&scope, profile, &reader, deadline)?;
            windows_stop::freeze(&scope, &facts, PRODUCTION)
        })
        .map_err(reason)?;
    let scope = &result.scope;
    let route = EvidenceRoute::NarrowUiStop {
        pid: scope.pid,
        creation: scope.creation,
        login_session: scope.login.0,
        authentication_id: scope.login.1,
        hwnd: scope.hwnd as u64,
        package: scope.package.clone(),
        culture: scope.culture,
        element_path: result.path.clone(),
    };
    Ok((result, route))
}

#[cfg(feature = "codex-ordinary-native")]
type FreshClaimCheck = dyn FnOnce(&mut dyn FnMut()) -> bool + Send;

/// Non-clonable dispatch authority; T4 supplies a fresh claim check and keeps cancellation /
/// completion state. A cancelled or timed-out permit cannot start a late call.
#[allow(dead_code)]
#[cfg(feature = "codex-ordinary-native")]
pub(crate) struct StopPermit {
    bound: Candidate,
    boundary: Arc<Boundary>,
    durable: Arc<crate::database::dao::codex_windows_stop_attempt::WriteBoundary>,
    fresh: Box<FreshClaimCheck>,
}
#[allow(dead_code)]
#[cfg(feature = "codex-ordinary-native")]
impl StopPermit {
    pub(crate) fn from_claim(
        bound: Candidate,
        durable: Arc<crate::database::dao::codex_windows_stop_attempt::WriteBoundary>,
        fresh: impl FnOnce(&mut dyn FnMut()) -> bool + Send + 'static,
    ) -> (Self, Arc<Boundary>) {
        let boundary: Arc<Boundary> = Arc::default();
        (
            Self {
                bound,
                boundary: boundary.clone(),
                durable,
                fresh: Box::new(fresh),
            },
            boundary,
        )
    }
}
#[allow(dead_code)]
#[cfg(feature = "codex-ordinary-native")]
pub(crate) enum Dispatch {
    NotSent(Denied),
    MayHaveActed,
}
#[allow(dead_code)]
#[cfg(feature = "codex-ordinary-native")]
pub(crate) fn invoke_verified_once(
    c: Candidate,
    permit: StopPermit,
    deadline: Instant,
) -> Dispatch {
    let b = permit.boundary;
    // Even early errors run through Slot/Guard so the durable dispatcher can distinguish
    // worker completion from HTTP timeout. Only this worker has an Invoke entry.
    let observation = slot().run(deadline, b.clone(), move |boundary| {
        if c != permit.bound || boundary.finished() {
            return Err(Denied::Target);
        }
        let p = windows_stop::profile(&c.scope, PRODUCTION)?;
        let _mta = Apartment::enter()?;
        let reader = Reader::new()?;
        let (frame, f) = current(&c.scope, p, &reader, deadline)?;
        if windows_stop::freeze(&c.scope, &f, PRODUCTION)? != c {
            return Err(Denied::Target);
        }
        let [(_, button)] = frame.matches.as_slice() else {
            return Err(Denied::Target);
        };
        let invoke: IUIAutomationInvokePattern =
            unsafe { button.GetCurrentPatternAs(UIA_InvokePatternId) }
                .map_err(|_| Denied::Incomplete)?;
        reader.still_scoped(&frame, &c.scope, p, deadline)?;
        // Linearize both one-use admissions while the caller holds the current
        // authorization/facts gate, then release those locks BEFORE calling COM.
        // No further Windows calls, queueing or awaits between admission and Invoke.
        // The durable guard stays live through the actual blocking call; a hung
        // provider keeps this attempt unknown, never grants a second dispatch.
        let mut entered = None;
        let mut admit_once = || {
            windows_stop::admit(
                &c,
                &f,
                PRODUCTION,
                boundary,
                deadline,
                || true,
                || {
                    entered = permit.durable.try_enter(deadline);
                },
            );
        };
        let permitted = (permit.fresh)(&mut admit_once);
        windows_stop::invoke_guarded(permitted, entered, deadline, || {
            // Native providers cannot provide a CAS over the actual UI event here;
            // only reviewed immutable/non-retargetable profiles may ever reach this.
            let _ = unsafe { invoke.Invoke() };
        });
        if boundary.may_have_acted() {
            Ok(())
        } else {
            Err(Denied::Target)
        }
    });
    if b.may_have_acted() {
        Dispatch::MayHaveActed
    } else {
        Dispatch::NotSent(observation.err().unwrap_or(Denied::Target))
    }
}

/// Local-only, read-only observation hints. Exact equality is probative ONLY as a sample,
/// never creates a profile or a Stop ticket; label / anchors are not returned or logged.
#[derive(Clone, Default)]
pub struct ProbeHints {
    pub stop_label: String,
    pub control_id: String,
    pub thread_anchor: String,
    pub turn_anchor: String,
}
#[derive(Default)]
pub struct ReadOnlyProbe {
    previous: Vec<PrivateSample>,
}
struct PrivateSample {
    host: identity::Host,
    unique: Option<tree::Path>,
    semantic: Option<tree::Path>,
}
#[derive(Debug)]
pub struct ProbeRow {
    pub package_build: String,
    pub culture: i32,
    pub preflight_same_login_and_unlocked: bool,
    pub same_login_and_unlocked: Option<bool>,
    pub complete: bool,
    pub nodes: usize,
    pub button_count: usize,
    pub visible_invocable: usize,
    pub matched_semantic: usize,
    pub thread_anchor_matches: usize,
    pub turn_anchor_matches: usize,
    pub both_on_candidate_chain: usize,
    pub eligible_controls: usize,
    pub same_host_window_as_previous: bool,
    pub same_eligible_control_as_previous: Option<bool>,
    pub same_named_button_runtime_id_as_previous: Option<bool>,
    pub same_named_button_parent_chain_as_previous: Option<bool>,
    pub elapsed_ms: u128,
    pub result: &'static str,
}
fn reason(r: Denied) -> &'static str {
    match r {
        Denied::Target => "host_window_or_renderer_unverified",
        Denied::Locked => "interactive_desktop_not_verified",
        Denied::Profile => "profile_unverified",
        Denied::Busy => "probe_worker_busy",
        Denied::Timeout => "probe_deadline",
        Denied::Incomplete => "incomplete_tree",
        Denied::NotFound => "no_match",
        Denied::Ambiguous => "ambiguous",
        Denied::Provider => "provider_unavailable",
    }
}
impl ReadOnlyProbe {
    /// May be run repeatedly during owner-operated window/thread/turn changes. Previous
    /// identities live in memory only; output contains equalities, not IDs or chat content.
    pub fn sample(&mut self, hints: ProbeHints) -> Result<Vec<ProbeRow>, &'static str> {
        if [
            &hints.stop_label,
            &hints.control_id,
            &hints.thread_anchor,
            &hints.turn_anchor,
        ]
        .iter()
        .any(|h| h.len() > 512)
            || (!hints.thread_anchor.is_empty() && hints.thread_anchor == hints.turn_anchor)
        {
            return Err("invalid_equality_hints");
        }
        let previous = std::mem::take(&mut self.previous);
        let d = Instant::now() + Duration::from_secs(10);
        let (rows, next) = slot()
            .run(d, Arc::default(), move |_| {
                let _mta = Apartment::enter()?;
                let reader = Reader::new()?;
                let mut rows = Vec::new();
                let mut next = Vec::new();
                for host in identity::official_windows(d)? {
                    let prev = previous.iter().find(|s| s.host == host);
                    let start = Instant::now();
                    let f = reader.frame(
                        &host,
                        Filter::Local {
                            label: &hints.stop_label,
                            id: &hints.control_id,
                            thread_anchor: &hints.thread_anchor,
                            turn_anchor: &hints.turn_anchor,
                        },
                        d,
                    );
                    let mut row = ProbeRow {
                        package_build: host.package.clone(),
                        culture: 0,
                        preflight_same_login_and_unlocked: true,
                        same_login_and_unlocked: windows_stop::probe_final_identity(&f),
                        complete: false,
                        nodes: 0,
                        button_count: 0,
                        visible_invocable: 0,
                        matched_semantic: 0,
                        thread_anchor_matches: 0,
                        turn_anchor_matches: 0,
                        both_on_candidate_chain: 0,
                        eligible_controls: 0,
                        same_host_window_as_previous: prev.is_some(),
                        same_eligible_control_as_previous: None,
                        same_named_button_runtime_id_as_previous: None,
                        same_named_button_parent_chain_as_previous: None,
                        elapsed_ms: start.elapsed().as_millis(),
                        result: "incomplete_tree",
                    };
                    let mut unique = None;
                    let mut semantic = None;
                    match f {
                        Ok(f) => {
                            row.culture = f.culture;
                            row.complete = true;
                            row.nodes = f.visited;
                            row.button_count = f.buttons;
                            row.visible_invocable = f.visible_invocable;
                            row.matched_semantic = f.semantic;
                            if let [path] = f.semantic_paths.as_slice() {
                                semantic = Some(path.clone());
                            }
                            if let Some((before, now)) = prev
                                .and_then(|s| s.semantic.as_ref())
                                .zip(semantic.as_ref())
                            {
                                if let Some((leaf, parents)) =
                                    windows_stop::compare_element_path(before, now)
                                {
                                    row.same_named_button_runtime_id_as_previous = Some(leaf);
                                    row.same_named_button_parent_chain_as_previous = Some(parents);
                                }
                            }
                            row.thread_anchor_matches = f.thread_seen;
                            row.turn_anchor_matches = f.turn_seen;
                            row.both_on_candidate_chain = f.both_ancestors;
                            row.eligible_controls = f.matches.len();
                            if let [(path, _)] = f.matches.as_slice() {
                                unique = Some(path.clone());
                            }
                            row.same_eligible_control_as_previous = prev
                                .and_then(|s| s.unique.as_ref())
                                .zip(unique.as_ref())
                                .map(|(p, c)| p == c);
                            row.result = if unique.is_some() {
                                "operator_equality_only_not_verified"
                            } else {
                                "active_thread_turn_control_binding_unverified"
                            };
                        }
                        Err(e) => row.result = reason(e),
                    }
                    next.push(PrivateSample {
                        host,
                        unique,
                        semantic,
                    });
                    rows.push(row);
                }
                Ok((rows, next))
            })
            .map_err(reason)?;
        self.previous = next;
        Ok(rows)
    }
}
