//! #239 专用 Windows Stop。只读采样独立公开；观察与写端不注册为 Tauri 或 HTTP 命令。
//! Windows UIA 没有 expectedTurnId CAS；任一版本若不能证明原控件不会被新回合复用，
//! 不得登记在 production profile。没有原生样本时只有 probe，可运行 ≠ 已证实可写。
use super::windows_stop::{
    self, Boundary, Candidate, Control, Denied, Facts, Profile, Scope, Slot, PRODUCTION,
};
use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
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
/// Non-clonable dispatch authority; T4 supplies a fresh claim check and keeps cancellation /
/// completion state. A cancelled or timed-out permit cannot start a late call.
#[allow(dead_code)]
pub(crate) struct StopPermit {
    bound: Candidate,
    boundary: Arc<Boundary>,
    fresh: Box<dyn FnOnce() -> bool + Send>,
}
#[allow(dead_code)]
impl StopPermit {
    pub(crate) fn from_claim(
        bound: Candidate,
        fresh: impl FnOnce() -> bool + Send + 'static,
    ) -> (Self, Arc<Boundary>) {
        let boundary: Arc<Boundary> = Arc::default();
        (
            Self {
                bound,
                boundary: boundary.clone(),
                fresh: Box::new(fresh),
            },
            boundary,
        )
    }
}
#[allow(dead_code)]
pub(crate) enum Dispatch {
    NotSent(Denied),
    MayHaveActed,
}
#[allow(dead_code)]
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
        windows_stop::admit(&c, &f, PRODUCTION, boundary, deadline, permit.fresh, || {
            // True boundary: no waits/IPC/lookups/retries between atomic admission and COM Invoke.
            // Its HRESULT cannot prove no native action happened, nor prove the turn stopped.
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
